// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Session coordinator: owns the business sequence counter (`0x4000..`), the
//! session contention matrix, `0x17` virtual-mic and `0x0d` native-assistant
//! I/O, and routes inbound Opus audio into the [`AudioEngine`].
//!
//! Parity targets: `BridgeController.postNotification`, `SpeechController.start`
//! and `NativeAssistantController`. The transport owns `55AA` ACKs and
//! reconnection; this coordinator never sends ACKs and never calls `connect()`
//! in response to `ConnectionLost`. Virtual-mic and native session flows live in
//! the sibling `virtual_mic` and `native` modules.

use super::{json_str, Inner};
use crate::protocol::messages::{
    build_native_assistant_control_frame, build_notification_frame, build_prompt_exit_frame,
    PROMPT_TYPE_AUDIO, PROMPT_TYPE_EXIT, PROMPT_TYPE_RESULT,
};
use crate::protocol::{PROTO_NATIVE_ASSISTANT, PROTO_PROMPT};
use crate::types::{
    now_unix_ms, AudioEngine, AudioMode, BridgeError, GlassesTransport, InboundEvent,
    RemoteMessage, TransportDiagnostics, VirtualAudioDeviceInfo,
};
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;

pub use super::SessionState;

/// First business sequence number (transport owns `0x0000..`).
pub const SEQUENCE_START: u16 = 0x4000;
/// Last business sequence before wrapping (transport uses `0x78xx` for cmd 31).
pub const SEQUENCE_END: u16 = 0x77FF;
/// `0x0d type=9` assistant state envelope (`{rc:1}` = listening).
pub const NATIVE_TYPE_STATE: u64 = 9;
const DEFAULT_APP_ID: &str = "com.openrayneo.bridge";
const DEFAULT_APP_NAME: &str = "OpenRayneo Bridge";

/// Owns business sequencing, contention, and inbound `0x17` / `0x0d` routing.
pub struct SessionCoordinator {
    pub(super) transport: Arc<dyn GlassesTransport>,
    pub(super) audio: Arc<dyn AudioEngine>,
    pub(super) prompt_accept_timeout: Duration,
    pub(super) duration_unit: Duration,
    sequence: AtomicU16,
    inner: Mutex<Inner>,
    /// Serializes session start/stop frame sequences. Held only across the brief
    /// `send_frame` calls, never across the `0x17 type=2` accept wait.
    pub(super) wire_op_lock: tokio::sync::Mutex<()>,
}

impl SessionCoordinator {
    pub fn new(
        transport: Arc<dyn GlassesTransport>,
        audio: Arc<dyn AudioEngine>,
        prompt_accept_timeout: Duration,
    ) -> Self {
        Self {
            transport,
            audio,
            prompt_accept_timeout,
            duration_unit: Duration::from_secs(1),
            sequence: AtomicU16::new(SEQUENCE_START),
            inner: Mutex::new(Inner::default()),
            wire_op_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Same as [`Self::new`] with the upstream 5 s `0x17 type=2` accept timeout.
    pub fn with_default_timeout(
        transport: Arc<dyn GlassesTransport>,
        audio: Arc<dyn AudioEngine>,
    ) -> Self {
        Self::new(transport, audio, Duration::from_secs(5))
    }

    /// Test hook: scales `duration` seconds so auto-stop is observable quickly.
    #[cfg(test)]
    pub(crate) fn with_duration_unit(mut self, unit: Duration) -> Self {
        self.duration_unit = unit;
        self
    }

    /// Test hook: holds the wire lock to park start/stop flows deterministically.
    #[cfg(test)]
    pub(crate) async fn hold_wire_ops(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.wire_op_lock.lock().await
    }

    /// Subscribes immediately (no missed events) and drives [`Self::handle_inbound`].
    pub fn spawn_inbound_loop(self: &Arc<Self>) -> JoinHandle<()> {
        let mut rx = self.transport.subscribe_inbound();
        let me = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => me.handle_inbound(event),
                    Err(RecvError::Lagged(n)) => tracing::warn!("inbound loop lagged {n} events"),
                    Err(RecvError::Closed) => break,
                }
            }
        })
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn next_sequence(&self) -> u16 {
        let mut current = self.sequence.load(Ordering::SeqCst);
        loop {
            let next = if current >= SEQUENCE_END { SEQUENCE_START } else { current + 1 };
            match self.sequence.compare_exchange_weak(current, next, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return current,
                Err(actual) => current = actual,
            }
        }
    }

    pub(super) fn require_connected(&self) -> Result<(), BridgeError> {
        if self.transport.diagnostics().data_channel_ready {
            Ok(())
        } else {
            Err(BridgeError::service_unavailable("glasses data channel is not ready"))
        }
    }

    pub(super) async fn send_native(&self, msg_type: u64, rc: i64) -> Result<(), BridgeError> {
        let body = json!({ "rc": rc });
        let frame = build_native_assistant_control_frame(self.next_sequence(), msg_type, &body)?;
        self.transport.send_frame(frame).await
    }

    pub(super) async fn send_prompt_exit(&self, sid: &str) -> Result<(), BridgeError> {
        let frame = build_prompt_exit_frame(self.next_sequence(), sid)?;
        self.transport.send_frame(frame).await
    }

    /// Starts the decoder for the session holding `state`; returns its owner epoch.
    pub(super) fn start_audio(&self, inner: &mut Inner, mode: AudioMode) -> Result<u64, BridgeError> {
        let next_owner = inner.audio_owner + 1;
        self.audio.start_stream(mode, next_owner)?;
        inner.audio_owner = next_owner;
        inner.session_audio = Some(next_owner);
        Ok(next_owner)
    }

    /// Stops the decoder only while `owner` still owns it (stale holders are no-ops).
    pub(super) fn release_audio(&self, inner: &mut Inner, owner: u64) {
        if inner.session_audio == Some(owner) {
            inner.session_audio = None;
        }
        if inner.audio_owner == owner {
            self.audio.stop_stream(Some(owner));
            inner.audio_owner += 1;
        }
    }

    /// Releases the decoder started by the session that just left `state`.
    pub(super) fn release_session_audio(&self, inner: &mut Inner) {
        if let Some(owner) = inner.session_audio.take() {
            self.release_audio(inner, owner);
        }
    }

    /// Unconditional stop (link loss / shutdown); invalidates every holder.
    fn force_stop_audio(&self, inner: &mut Inner) {
        inner.session_audio = None;
        self.audio.stop_stream(None);
        inner.audio_owner += 1;
    }

    /// Current contention state.
    pub fn state(&self) -> SessionState {
        self.lock().state.clone()
    }

    pub fn diagnostics(&self) -> TransportDiagnostics {
        self.transport.diagnostics()
    }

    pub async fn connect(&self) -> Result<TransportDiagnostics, BridgeError> {
        self.transport.connect().await
    }

    pub async fn prepare_pairing(&self) -> Result<TransportDiagnostics, BridgeError> {
        self.transport.prepare_pairing().await
    }

    pub async fn recover_data_channel(&self) -> TransportDiagnostics {
        self.transport.interrupt_data_channel().await;
        self.transport.diagnostics()
    }

    pub async fn suspend_recovery(&self) -> TransportDiagnostics {
        self.transport.suspend_recovery().await;
        self.transport.diagnostics()
    }

    /// Gracefully ends any active audio session, suspends recovery, and drops the BLE link
    /// so another host (e.g. macOS) can connect immediately.
    pub async fn handoff(&self) -> TransportDiagnostics {
        let _ = self.stop_virtual_mic(None).await;
        let _ = self.stop_native(None).await;
        self.transport.handoff_disconnect().await;
        self.transport.diagnostics()
    }

    pub fn audio_devices(&self) -> Vec<VirtualAudioDeviceInfo> {
        self.audio.devices()
    }

    /// `0x15` HUD notification; allowed in every connected state (non-exclusive).
    pub async fn post_notification(
        &self,
        title: &str,
        body: &str,
        source: &Map<String, Value>,
    ) -> Result<(), BridgeError> {
        self.require_connected()?;
        let now = now_unix_ms().to_string();
        let text = |key: &str, default: &str| {
            source.get(key).and_then(Value::as_str).unwrap_or(default).to_string()
        };
        let payload = json!({
            "notificationUID": text("notificationUID", &now),
            "appId": text("appId", DEFAULT_APP_ID),
            "appName": text("appName", DEFAULT_APP_NAME),
            "title": title,
            "subtitle": source.get("subtitle").and_then(Value::as_str),
            "content": body,
            "timestamp": text("timestamp", &now),
            "category": source.get("category").and_then(Value::as_i64).unwrap_or(0),
            "reply": false,
            "type": 1,
        });
        let frame = build_notification_frame(self.next_sequence(), &payload)?;
        self.transport.send_frame(frame).await
    }

    /// Stops any active session and the audio engine (daemon shutdown).
    pub async fn shutdown(&self) {
        let _ = self.stop_virtual_mic(None).await;
        let _ = self.stop_native(None).await;
        let mut inner = self.lock();
        self.force_stop_audio(&mut inner);
    }

    /// Applies one transport event. `55AA` ACK frames are ignored.
    pub fn handle_inbound(&self, event: InboundEvent) {
        match event {
            InboundEvent::ConnectionLost { reason } => self.connection_lost(&reason),
            InboundEvent::RemoteMessage(msg) if msg.is_ack => {}
            InboundEvent::RemoteMessage(msg) => match msg.protocol_id {
                PROTO_PROMPT => self.handle_prompt(&msg),
                PROTO_NATIVE_ASSISTANT => self.handle_native(&msg),
                _ => {}
            },
        }
    }

    fn connection_lost(&self, reason: &str) {
        let mut inner = self.lock();
        inner.connection_lost(reason);
        self.force_stop_audio(&mut inner);
    }

    fn handle_prompt(&self, msg: &RemoteMessage) {
        match msg.message_type {
            Some(PROMPT_TYPE_RESULT) => self.lock().resolve_prompt_start(msg),
            Some(PROMPT_TYPE_AUDIO) => {
                let Some(data) = msg.audio_data.as_deref() else { return };
                let owner = {
                    let inner = self.lock();
                    let SessionState::VirtualMic(ref active_sid) = inner.state else { return };
                    if json_str(msg, "sid") != Some(active_sid.as_str()) {
                        return;
                    }
                    let Some(owner) = inner.session_audio else { return };
                    owner
                };
                match self.audio.push_opus_packet(owner, data) {
                    Ok(()) => {
                        let mut inner = self.lock();
                        if inner.session_audio == Some(owner)
                            && matches!(inner.state, SessionState::VirtualMic(_))
                        {
                            inner.vm.audio_packets += 1;
                            inner.vm.last_audio_at = Some(Instant::now());
                        }
                    }
                    Err(err) => {
                        tracing::debug!("virtual mic packet rejected: {err}");
                    }
                }
            }
            Some(PROMPT_TYPE_EXIT) => {
                let mut inner = self.lock();
                if inner.remote_prompt_exit(msg) {
                    self.release_session_audio(&mut inner);
                }
            }
            _ => {}
        }
    }
}
