// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Glasses transports: the BlueZ pure-BLE GATT [`BleTransport`] (LE kick,
//! `0x10` auth, auto-ACK/`0x06`, automatic recovery) and the in-memory
//! [`FakeTransport`] used by session and integration tests.

pub mod ble;
pub mod fake;
pub mod gatt;
pub mod le_kick;
pub mod recovery;

pub use self::fake::FakeTransport;

use self::ble::run_notify_loop;
use self::gatt::{bt_err, Established};
use self::recovery::{drive_recovery, RecoverySupervisor};
use crate::types::{
    BleDiagnostics, BleTransportConfig, BridgeError, GlassesTransport, InboundEvent,
    TransportDiagnostics, TransportKind,
};
use async_trait::async_trait;
use futures::future::BoxFuture;
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, Notify};
use tokio::task::JoinHandle;

const INBOUND_CAPACITY: usize = 256;

/// Marks the BLE data channel ready and bumps the connection generation.
fn mark_ready(diag: &mut TransportDiagnostics, mut ble: BleDiagnostics) {
    ble.ready = true;
    ble.phase = "ready".into();
    ble.last_error = None;
    diag.ble = ble;
    diag.ble_ready = true;
    diag.data_channel_ready = true;
    diag.rfcomm_connected = false;
    diag.transport = TransportKind::Ble;
    diag.connection_generation += 1;
    diag.last_error = None;
}

/// Clears every readiness flag after a link loss (generation is kept).
fn mark_lost(diag: &mut TransportDiagnostics, reason: &str) {
    diag.ble_ready = false;
    diag.data_channel_ready = false;
    diag.rfcomm_connected = false;
    diag.ble.ready = false;
    diag.ble.phase = "disconnected".into();
    diag.last_error = Some(reason.to_string());
}

/// Why `connect_link` runs: an explicit `connect()` (clears suspension
/// itself), an automatic recovery attempt (aborts if suspended), or pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectMode {
    Explicit,
    Recovery,
    Pairing,
}

/// One automatic reconnect attempt (`connect_link(Recovery)` in production).
type RecoveryAttempt =
    Arc<dyn Fn(Arc<Inner>) -> BoxFuture<'static, Result<(), BridgeError>> + Send + Sync>;

struct ActiveLink {
    sink: Arc<dyn ble::FrameSink>,
    reader: JoinHandle<()>,
    generation: u64,
}

struct Inner {
    config: BleTransportConfig,
    tx: broadcast::Sender<InboundEvent>,
    diag: Mutex<TransportDiagnostics>,
    active: Mutex<Option<ActiveLink>>,
    supervisor: Mutex<RecoverySupervisor>,
    cancel: Notify,
    connect_lock: tokio::sync::Mutex<()>,
    /// One BlueZ D-Bus session reused by every (re)connect attempt.
    session: tokio::sync::OnceCell<bluer::Session>,
    recovery_attempt: RecoveryAttempt,
}

impl Inner {
    fn snapshot(&self) -> TransportDiagnostics {
        let mut diag = self.diag.lock().unwrap().clone();
        diag.recovery_suspended = self.supervisor.lock().unwrap().is_suspended();
        diag
    }

    fn set_phase(&self, phase: &str) {
        self.diag.lock().unwrap().ble.phase = phase.to_string();
    }

    fn record_error(&self, err: &BridgeError) {
        let mut diag = self.diag.lock().unwrap();
        diag.ble.phase = "failed".into();
        diag.ble.last_error = Some(err.message.clone());
        diag.last_error = Some(err.message.clone());
    }

    fn is_suspended(&self) -> bool {
        self.supervisor.lock().unwrap().is_suspended()
    }

    /// Installs an authenticated link (marks ready, forwards handshake frames,
    /// spawns the notify reader). A recovery attempt that finds recovery
    /// suspended is rejected and its link released instead.
    async fn install(
        self: &Arc<Self>,
        est: Established,
        mode: ConnectMode,
    ) -> Result<TransportDiagnostics, BridgeError> {
        let link = est.link.clone();
        if let Some(diag) = self.try_install(est, mode) {
            return Ok(diag);
        }
        link.release().await;
        self.set_phase("recoverySuspended");
        tracing::info!("recovery suspended mid-attempt; reconnected link released");
        Err(BridgeError::service_unavailable(
            "Recovery suspended before the reconnected link was installed",
        ))
    }

    /// Lock order: supervisor → active → diag. Holding the supervisor makes
    /// the suspension check, link install, and `on_connected` atomic w.r.t.
    /// `suspend_recovery()`.
    fn try_install(
        self: &Arc<Self>,
        est: Established,
        mode: ConnectMode,
    ) -> Option<TransportDiagnostics> {
        let mut supervisor = self.supervisor.lock().unwrap();
        if mode == ConnectMode::Recovery && supervisor.is_suspended() {
            return None;
        }
        let mut active = self.active.lock().unwrap();
        let (generation, snapshot) = {
            let mut diag = self.diag.lock().unwrap();
            mark_ready(&mut diag, est.ble);
            let mut snap = diag.clone();
            snap.recovery_suspended = supervisor.is_suspended();
            (diag.connection_generation, snap)
        };
        for message in est.early_inbound {
            let _ = self.tx.send(InboundEvent::RemoteMessage(message));
        }
        let inner = self.clone();
        let reader_sink = est.link.clone();
        let tx = self.tx.clone();
        let (notify, link_down, processor) = (est.notify, est.link_down, est.processor);
        let reader = tokio::spawn(async move {
            let reason = run_notify_loop(notify, link_down, processor, reader_sink, tx).await;
            inner.on_link_lost(generation, reason);
        });
        *active = Some(ActiveLink {
            sink: est.link,
            reader,
            generation,
        });
        supervisor.on_connected();
        drop(active);
        drop(supervisor);
        Some(snapshot)
    }

    /// Detaches the active link without emitting events (stale readers become no-ops).
    fn take_active(&self) -> Option<ActiveLink> {
        self.active.lock().unwrap().take()
    }

    fn emit_lost_and_recover(self: &Arc<Self>, reason: String) {
        tracing::warn!(%reason, "BLE data link lost");
        let _ = self.tx.send(InboundEvent::ConnectionLost { reason });
        self.spawn_recovery();
    }

    /// Detaches the active link, marks it lost, and broadcasts `ConnectionLost`
    /// while still holding `active` so a concurrent replacement connect cannot
    /// reorder its `early_inbound` ahead of generation N's loss event.
    fn detach_for_interrupt(&self, reason: &str) -> Option<ActiveLink> {
        let mut active = self.active.lock().unwrap();
        let link = active.take()?;
        {
            let mut diag = self.diag.lock().unwrap();
            if diag.connection_generation == link.generation {
                mark_lost(&mut diag, reason);
            }
        }
        tracing::warn!(generation = link.generation, %reason, "BLE data link interrupted");
        let _ = self.tx.send(InboundEvent::ConnectionLost {
            reason: reason.to_string(),
        });
        Some(link)
    }

    fn on_link_lost(self: &Arc<Self>, generation: u64, reason: String) {
        {
            let mut active = self.active.lock().unwrap();
            match active.as_ref() {
                Some(link) if link.generation == generation => *active = None,
                _ => return,
            }
            let mut diag = self.diag.lock().unwrap();
            if diag.connection_generation != generation {
                return;
            }
            mark_lost(&mut diag, &reason);
        }
        self.emit_lost_and_recover(reason);
    }

    fn spawn_recovery(self: &Arc<Self>) {
        let inner = self.clone();
        tokio::spawn(async move {
            let attempt = inner.clone();
            let outcome = drive_recovery(&inner.supervisor, &inner.cancel, move || {
                (attempt.recovery_attempt)(attempt.clone())
            })
            .await;
            tracing::info!(?outcome, "BLE recovery finished");
        });
    }

    /// Boxed so the reader → recovery → connect cycle has a nameable type.
    fn connect_link(
        self: Arc<Self>,
        mode: ConnectMode,
    ) -> BoxFuture<'static, Result<TransportDiagnostics, BridgeError>> {
        Box::pin(async move {
            let pairing = mode == ConnectMode::Pairing;
            let _guard = self.connect_lock.lock().await;
            if mode == ConnectMode::Recovery && self.is_suspended() {
                return Err(BridgeError::service_unavailable("Recovery suspended"));
            }
            if !pairing && self.active.lock().unwrap().is_some() {
                return Ok(self.snapshot());
            }
            if let Some(old) = self.take_active() {
                old.reader.abort();
                old.sink.release().await;
                self.lose_without_recovery("Link released for pairing preparation");
            }
            let pair_value = if pairing {
                1
            } else {
                self.config.pair_value_override.unwrap_or(2)
            };
            let phase = |p: &str| self.set_phase(p);
            let session = self.session.get_or_try_init(|| async {
                bluer::Session::new()
                    .await
                    .map_err(bt_err("BlueZ D-Bus session"))
            });
            let is_suspended = || self.is_suspended();
            let abort = (mode == ConnectMode::Recovery)
                .then_some((&self.cancel, &is_suspended as &(dyn Fn() -> bool + Sync)));
            let attempt = async {
                gatt::establish(session.await?, &self.config, pair_value, &phase, abort).await
            };
            let established = match attempt.await {
                Ok(established) => established,
                Err(err) => {
                    if mode == ConnectMode::Recovery && self.is_suspended() {
                        self.set_phase("recoverySuspended");
                    } else {
                        self.record_error(&err);
                    }
                    return Err(err);
                }
            };
            if pairing {
                established.link.release().await;
                let mut diag = self.diag.lock().unwrap();
                diag.ble = established.ble;
                diag.ble.phase = "pairingPrepared".into();
                drop(diag);
                return Ok(self.snapshot());
            }
            if mode == ConnectMode::Recovery && self.is_suspended() {
                established.link.release().await;
                self.set_phase("recoverySuspended");
                return Err(BridgeError::service_unavailable(
                    "Recovery suspended before foreground sync",
                ));
            }
            let foreground = established.processor.foreground_frame()?;
            if let Err(err) = established.link.write_frame(&foreground).await {
                established.link.release().await;
                self.record_error(&err);
                return Err(err);
            }
            self.install(established, mode).await
        })
    }

    fn lose_without_recovery(&self, reason: &str) {
        mark_lost(&mut self.diag.lock().unwrap(), reason);
        let _ = self.tx.send(InboundEvent::ConnectionLost {
            reason: reason.to_string(),
        });
    }
}

/// BlueZ pure-BLE GATT transport with automatic recovery after the first
/// successful `connect()` (unless `suspend_recovery()` is called).
pub struct BleTransport {
    inner: Arc<Inner>,
}

impl BleTransport {
    pub fn new(config: BleTransportConfig) -> Self {
        Self::with_recovery_attempt(
            config,
            Arc::new(|inner: Arc<Inner>| {
                Box::pin(async move { inner.connect_link(ConnectMode::Recovery).await.map(|_| ()) })
            }),
        )
    }

    fn with_recovery_attempt(
        config: BleTransportConfig,
        recovery_attempt: RecoveryAttempt,
    ) -> Self {
        let (tx, _) = broadcast::channel(INBOUND_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                config,
                tx,
                diag: Mutex::new(TransportDiagnostics::default()),
                active: Mutex::new(None),
                supervisor: Mutex::new(RecoverySupervisor::default()),
                cancel: Notify::new(),
                connect_lock: tokio::sync::Mutex::new(()),
                session: tokio::sync::OnceCell::new(),
                recovery_attempt,
            }),
        }
    }
}

#[async_trait]
impl GlassesTransport for BleTransport {
    async fn connect(&self) -> Result<TransportDiagnostics, BridgeError> {
        self.inner.supervisor.lock().unwrap().resume_explicit();
        self.inner.cancel.notify_waiters();
        let diag = self
            .inner
            .clone()
            .connect_link(ConnectMode::Explicit)
            .await?;
        self.inner.supervisor.lock().unwrap().on_connected();
        Ok(diag)
    }

    async fn prepare_pairing(&self) -> Result<TransportDiagnostics, BridgeError> {
        self.inner.clone().connect_link(ConnectMode::Pairing).await
    }

    async fn send_frame(&self, frame: Vec<u8>) -> Result<(), BridgeError> {
        let sink = self
            .inner
            .active
            .lock()
            .unwrap()
            .as_ref()
            .map(|a| a.sink.clone());
        let sink =
            sink.ok_or_else(|| BridgeError::service_unavailable("BLE data channel is not ready"))?;
        sink.write_frame(&frame).await
    }

    fn subscribe_inbound(&self) -> broadcast::Receiver<InboundEvent> {
        self.inner.tx.subscribe()
    }

    /// Drops the active link (recovery follows), or — with no link — starts a
    /// one-shot recovery burst, even before the first successful connect.
    /// The 60s steady-state retry stays gated on `has_ever_connected`.
    async fn interrupt_data_channel(&self) {
        match self
            .inner
            .detach_for_interrupt("Data channel interrupted for recovery")
        {
            Some(link) => {
                link.reader.abort();
                link.sink.release().await;
                let still_down = {
                    let active = self.inner.active.lock().unwrap();
                    let diag = self.inner.diag.lock().unwrap();
                    active.is_none() && diag.connection_generation == link.generation
                };
                if still_down {
                    self.inner.spawn_recovery();
                }
            }
            None if !self.inner.is_suspended() => self.inner.spawn_recovery(),
            None => {}
        }
    }

    async fn suspend_recovery(&self) {
        self.inner.supervisor.lock().unwrap().suspend();
        self.inner.cancel.notify_waiters();
    }

    async fn handoff_disconnect(&self) {
        // Lock order: supervisor -> active -> diag (matches try_install).
        let link = {
            let mut supervisor = self.inner.supervisor.lock().unwrap();
            supervisor.suspend();
            self.inner.cancel.notify_waiters();
            let mut active = self.inner.active.lock().unwrap();
            let taken = active.take();
            {
                let mut diag = self.inner.diag.lock().unwrap();
                if let Some(ref l) = taken {
                    if diag.connection_generation == l.generation {
                        mark_lost(&mut diag, "Disconnected for handoff");
                    }
                } else {
                    diag.ble.phase = "recoverySuspended".into();
                }
            }
            if taken.is_some() {
                let _ = self.inner.tx.send(InboundEvent::ConnectionLost {
                    reason: "Disconnected for handoff".to_string(),
                });
            }
            taken
        };
        if let Some(link) = link {
            link.reader.abort();
            link.sink.release().await;
        }
    }

    fn diagnostics(&self) -> TransportDiagnostics {
        self.inner.snapshot()
    }
}

#[cfg(test)]
pub(crate) mod tests;
