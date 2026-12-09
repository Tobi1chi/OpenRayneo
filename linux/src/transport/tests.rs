// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! `BleTransport` link-lifecycle tests on in-memory links (no BlueZ).

use super::ble::{BleAuthContext, BleProtocolProcessor, ByteStream, FrameSink};
use super::recovery::{RecoveryDecision, RecoveryPolicy};
use super::*;
use crate::protocol::codec::{build_ack_frame, build_frame, DATA_MAGIC};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Default)]
pub(crate) struct RecordingSink {
    pub frames: Mutex<Vec<Vec<u8>>>,
    pub released: AtomicBool,
}

#[async_trait]
impl FrameSink for RecordingSink {
    async fn write_frame(&self, frame: &[u8]) -> Result<(), BridgeError> {
        self.frames.lock().unwrap().push(frame.to_vec());
        Ok(())
    }
    async fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
    }
}

pub(crate) fn test_processor() -> BleProtocolProcessor {
    BleProtocolProcessor::new(BleAuthContext {
        local_device_id: [1; 6],
        classic_mac: [2; 6],
        hostname: "h".into(),
        platform_tag: 2,
        vendor: "Linux".into(),
        pair_value: 2,
    })
}

/// An authenticated in-memory link, as `gatt::establish` would return it.
fn fake_established(sink: Arc<dyn FrameSink>, notify: ByteStream) -> Established {
    Established {
        link: sink,
        processor: test_processor(),
        notify,
        link_down: Box::pin(futures::stream::pending()),
        early_inbound: Vec::new(),
        ble: BleDiagnostics::default(),
    }
}

/// Installs an in-memory link on a real `BleTransport`; returns the notify feeder.
pub(crate) fn install_fake_link(
    t: &BleTransport,
    sink: Arc<dyn FrameSink>,
) -> mpsc::UnboundedSender<Vec<u8>> {
    let (feed, rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let notify: ByteStream = Box::pin(futures::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|chunk| (chunk, rx))
    }));
    t.inner
        .try_install(fake_established(sink, notify), ConnectMode::Explicit)
        .expect("explicit install");
    feed
}

pub(crate) async fn next_event(rx: &mut broadcast::Receiver<InboundEvent>) -> InboundEvent {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn wait_until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

fn fast_policy() -> RecoveryPolicy {
    RecoveryPolicy {
        attempts: 3,
        backoff: vec![Duration::from_millis(5), Duration::from_millis(10)],
        budget: Duration::from_secs(5),
        steady_interval: Duration::from_millis(20),
    }
}

#[tokio::test]
async fn connection_lost_event_resets_ready_flags() {
    let t = BleTransport::new(BleTransportConfig::default());
    let mut rx = t.subscribe_inbound();
    t.suspend_recovery().await; // keep the test hermetic: no live reconnect
    t.inner.supervisor.lock().unwrap().on_connected();
    let sink = Arc::new(RecordingSink::default());
    let feed = install_fake_link(&t, sink.clone());
    let d = t.diagnostics();
    assert!(d.ble_ready && d.data_channel_ready && d.ble.ready && !d.rfcomm_connected);
    assert_eq!(
        (d.transport, d.connection_generation, d.recovery_suspended),
        (TransportKind::Ble, 1, true)
    );

    t.send_frame(vec![0xaa, 0x55]).await.unwrap();
    feed.send(build_frame(0x15, 3, &[0x08, 0x01], DATA_MAGIC, 1).unwrap())
        .unwrap();
    match next_event(&mut rx).await {
        InboundEvent::RemoteMessage(m) => assert_eq!((m.protocol_id, m.sequence), (0x15, 3)),
        other => panic!("unexpected {other:?}"),
    }
    assert_eq!(
        *sink.frames.lock().unwrap(),
        vec![vec![0xaa, 0x55], build_ack_frame(0x15, 3)]
    );

    drop(feed); // notify stream closes -> link lost
    match next_event(&mut rx).await {
        InboundEvent::ConnectionLost { reason } => {
            assert!(reason.contains("notify stream closed"))
        }
        other => panic!("unexpected {other:?}"),
    }
    let d = t.diagnostics();
    assert!(!d.ble_ready && !d.data_channel_ready && !d.ble.ready && !d.rfcomm_connected);
    assert_eq!(d.connection_generation, 1);
    assert_eq!(d.ble.phase, "disconnected");
    assert!(d.last_error.unwrap().contains("notify stream closed"));
    assert!(t.inner.supervisor.lock().unwrap().has_ever_connected());
    assert_eq!(t.send_frame(vec![1]).await.unwrap_err().status, 503);
}

#[tokio::test]
async fn recovery_suspended_mid_attempt_does_not_install_link() {
    let sinks: Arc<Mutex<Vec<Arc<RecordingSink>>>> = Arc::default();
    let entered = Arc::new(Notify::new());
    let gate = Arc::new(Notify::new());
    let (created, e2, g2) = (sinks.clone(), entered.clone(), gate.clone());
    let t = Arc::new(BleTransport::with_recovery_attempt(
        BleTransportConfig::default(),
        Arc::new(move |inner: Arc<Inner>| {
            let sink = Arc::new(RecordingSink::default());
            created.lock().unwrap().push(sink.clone());
            let (entered, gate) = (e2.clone(), g2.clone());
            Box::pin(async move {
                // Pause mid-discovery/auth while the caller suspends recovery.
                entered.notify_one();
                gate.notified().await;
                let mut est = fake_established(sink, Box::pin(futures::stream::pending()));
                est.early_inbound.push(
                    crate::protocol::codec::decode_data_frame(
                        &build_frame(0x0d, 1, &[0x10, 0x01], DATA_MAGIC, 0).unwrap(),
                    )
                    .unwrap(),
                );
                inner.install(est, ConnectMode::Recovery).await.map(|_| ())
            })
        }),
    ));
    let mut rx = t.subscribe_inbound();
    let runner = t.clone();
    let recovery = tokio::spawn(async move {
        let inner = runner.inner.clone();
        drive_recovery(&runner.inner.supervisor, &runner.inner.cancel, move || {
            (inner.recovery_attempt)(inner.clone())
        })
        .await
    });

    entered.notified().await;
    t.suspend_recovery().await;
    gate.notify_one();
    assert_eq!(recovery.await.unwrap(), RecoveryDecision::Suspended);

    let sinks = sinks.lock().unwrap().clone();
    assert_eq!(sinks.len(), 1, "exactly one attempt ran");
    assert!(
        sinks[0].released.load(Ordering::SeqCst),
        "new link released"
    );
    assert!(t.inner.active.lock().unwrap().is_none());
    assert!(
        !t.inner.supervisor.lock().unwrap().has_ever_connected(),
        "suspended attempt must not record recovery success"
    );
    let d = t.diagnostics();
    assert!(!d.data_channel_ready && !d.ble_ready && d.recovery_suspended);
    assert_eq!(d.connection_generation, 0);
    assert_eq!(d.ble.phase, "recoverySuspended");
    assert!(rx.try_recv().is_err(), "no events from a rejected link");
    assert_eq!(t.send_frame(vec![1]).await.unwrap_err().status, 503);

    // A recovery attempt that starts after suspension never reaches BlueZ.
    let err = t.inner.clone().connect_link(ConnectMode::Recovery).await;
    assert_eq!(err.unwrap_err().message, "Recovery suspended");

    // Explicit connect clears suspension and installs normally.
    t.inner.supervisor.lock().unwrap().resume_explicit();
    let explicit_sink = Arc::new(RecordingSink::default());
    let _feed = install_fake_link(&t, explicit_sink);
    let d = t.diagnostics();
    assert!(d.data_channel_ready && !d.recovery_suspended && d.connection_generation == 1);
}

/// A sink whose disconnect blocks until the test opens `gate`.
#[derive(Default)]
struct GatedSink {
    entered: Notify,
    gate: Notify,
}

#[async_trait]
impl FrameSink for GatedSink {
    async fn write_frame(&self, _frame: &[u8]) -> Result<(), BridgeError> {
        Ok(())
    }
    async fn release(&self) {
        self.entered.notify_one();
        self.gate.notified().await;
    }
}

#[tokio::test]
async fn stale_interrupt_does_not_mark_replacement_link_lost() {
    let recovery_calls = Arc::new(AtomicU32::new(0));
    let calls = recovery_calls.clone();
    let t = Arc::new(BleTransport::with_recovery_attempt(
        BleTransportConfig::default(),
        Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(BridgeError::service_unavailable("unexpected recovery")) })
        }),
    ));
    let mut rx = t.subscribe_inbound();
    let gated = Arc::new(GatedSink::default());
    let _old_feed = install_fake_link(&t, gated.clone());
    assert_eq!(t.diagnostics().connection_generation, 1);

    let interrupter = t.clone();
    let interrupt = tokio::spawn(async move { interrupter.interrupt_data_channel().await });
    gated.entered.notified().await; // generation 1 detached; disconnect in flight
    assert!(
        matches!(rx.try_recv(), Ok(InboundEvent::ConnectionLost { .. })),
        "generation 1 must emit ConnectionLost before replacement installs"
    );
    let replacement = Arc::new(RecordingSink::default());
    let _new_feed = install_fake_link(&t, replacement.clone()); // concurrent connect
    gated.gate.notify_one();
    interrupt.await.unwrap();

    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        recovery_calls.load(Ordering::SeqCst),
        0,
        "stale interrupt must not trigger recovery over generation 2"
    );
    let d = t.diagnostics();
    assert!(d.data_channel_ready && d.ble_ready && d.ble.ready);
    assert_eq!(d.connection_generation, 2);
    assert_eq!((d.last_error, d.ble.phase.as_str()), (None, "ready"));
    assert!(rx.try_recv().is_err(), "no ConnectionLost for generation 2");
    t.send_frame(vec![7]).await.unwrap();
    assert_eq!(*replacement.frames.lock().unwrap(), vec![vec![7]]);
}

#[tokio::test]
async fn recover_data_channel_before_first_connect_runs_one_burst() {
    let calls = Arc::new(AtomicU32::new(0));
    let succeed_from = Arc::new(AtomicU32::new(u32::MAX));
    let (c, s) = (calls.clone(), succeed_from.clone());
    let t = BleTransport::with_recovery_attempt(
        BleTransportConfig::default(),
        Arc::new(move |inner: Arc<Inner>| {
            let n = c.fetch_add(1, Ordering::SeqCst) + 1;
            let unfolded = n >= s.load(Ordering::SeqCst);
            Box::pin(async move {
                if !unfolded {
                    return Err(BridgeError::service_unavailable("glasses folded"));
                }
                let sink = Arc::new(RecordingSink::default());
                let est = fake_established(sink, Box::pin(futures::stream::pending()));
                inner.install(est, ConnectMode::Recovery).await.map(|_| ())
            })
        }),
    );
    *t.inner.supervisor.lock().unwrap() = RecoverySupervisor::new(fast_policy());
    let ever = || t.inner.supervisor.lock().unwrap().has_ever_connected();
    assert!(!ever());

    // Suspended: recover is a no-op.
    t.suspend_recovery().await;
    t.interrupt_data_channel().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    t.inner.supervisor.lock().unwrap().resume_explicit();

    // Folded at startup: recover runs one 3-attempt burst, then no 60s retry.
    t.interrupt_data_channel().await;
    wait_until("burst", || calls.load(Ordering::SeqCst) == 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await; // > steady interval
    assert_eq!(calls.load(Ordering::SeqCst), 3, "no steady-state retry");
    assert!(!t.diagnostics().data_channel_ready && !ever());

    // Unfolded: the next recover establishes the first connection.
    succeed_from.store(5, Ordering::SeqCst);
    t.interrupt_data_channel().await;
    wait_until("first connection", ever).await;
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    let d = t.diagnostics();
    assert!(d.data_channel_ready && d.ble_ready);
    assert_eq!(d.connection_generation, 1);
}

#[tokio::test]
async fn handoff_disconnect_suspends_recovery_and_releases_active_ble_link() {
    let calls = Arc::new(AtomicU32::new(0));
    let c = calls.clone();
    let t = BleTransport::with_recovery_attempt(
        BleTransportConfig::default(),
        Arc::new(move |_| {
            c.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(BridgeError::service_unavailable("unexpected recovery")) })
        }),
    );
    *t.inner.supervisor.lock().unwrap() = RecoverySupervisor::new(fast_policy());
    let mut rx = t.subscribe_inbound();
    let sink = Arc::new(RecordingSink::default());
    let _feed = install_fake_link(&t, sink.clone());
    assert!(t.diagnostics().data_channel_ready);

    // suspend_recovery keeps the existing link alive (existing semantics unchanged).
    t.suspend_recovery().await;
    assert!(t.diagnostics().data_channel_ready && t.diagnostics().recovery_suspended);
    assert!(!sink.released.load(Ordering::SeqCst));

    // handoff_disconnect suspends recovery AND releases the BLE link without spawning recovery.
    t.handoff_disconnect().await;
    assert!(sink.released.load(Ordering::SeqCst));
    assert!(matches!(
        next_event(&mut rx).await,
        InboundEvent::ConnectionLost { ref reason } if reason.contains("handoff")
    ));
    let d = t.diagnostics();
    assert!(!d.data_channel_ready && !d.ble_ready && d.recovery_suspended);
    assert_eq!(t.send_frame(vec![1]).await.unwrap_err().status, 503);

    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0, "handoff must never spawn auto-recovery");
}
