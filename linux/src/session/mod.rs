// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Session layer: contention-matrix state, frozen JSON snapshots and pure
//! inbound state transitions. [`coordinator`] drives the transport/audio I/O.
//!
//! Ownership invariants:
//! - `Inner::audio_owner` is the decoder epoch: bumped on every `start_stream` and
//!   every owned `stop_stream`, so a stale start/stop/timer path never matches it.
//! - `Inner::session_audio` is the epoch started by the session currently holding
//!   `state`. `None` while a reserved start has not yet reached the wire.
//! - Every `0x17` / `0x0d` start/stop frame sequence runs under the coordinator's
//!   async `wire_op_lock`, so a stop is never sent before the start it cancels.

pub mod coordinator;
mod native;
mod virtual_mic;
#[cfg(test)]
mod race_tests;
#[cfg(test)]
mod tests;

pub use coordinator::SessionCoordinator;

use crate::protocol::messages::{NATIVE_TYPE_EXIT, NATIVE_TYPE_NEXT_ROUND, NATIVE_TYPE_WAKE};
use crate::types::{now_unix_ms, AudioStatus, BridgeError, RemoteMessage};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Native assistant event history cap (matches upstream).
pub const MAX_NATIVE_EVENTS: usize = 64;

/// Session contention state (see the frozen contention matrix).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Idle,
    NativeWakeReady(String),
    VirtualMic(String),
    NativeCapturing(String),
    Stopping,
}

type AcceptResult = Result<i64, BridgeError>;

#[derive(Default)]
struct VirtualMicData {
    sid: Option<String>,
    start_sent: bool,
    pending: Option<(String, oneshot::Sender<AcceptResult>)>,
    audio_packets: u64,
    last_audio_at: Option<Instant>,
    error: Option<String>,
}

#[derive(Default)]
struct NativeData {
    active: bool,
    wake_id: Option<String>,
    wake: Map<String, Value>,
    capture_id: Option<String>,
    start_sent: bool,
    audio_packets: u64,
    audio_bytes: u64,
    decoded_seconds: f64,
    error: Option<String>,
    events: VecDeque<Value>,
    sequence: u64,
    last_advanced_sid: Option<String>,
}

#[derive(Default)]
struct Inner {
    state: SessionState,
    vm: VirtualMicData,
    native: NativeData,
    timer: Option<JoinHandle<()>>,
    audio_owner: u64,
    session_audio: Option<u64>,
}

fn json_str<'a>(msg: &'a RemoteMessage, key: &str) -> Option<&'a str> {
    msg.json.as_ref().and_then(|j| j.get(key)).and_then(Value::as_str)
}

impl Inner {
    /// Detaches (timer firing itself) or aborts (explicit stop) the auto-stop timer.
    fn clear_timer(&mut self, from_timer: bool) {
        if let Some(handle) = self.timer.take() {
            if !from_timer {
                handle.abort();
            }
        }
    }

    fn cancel_pending(&mut self, err: BridgeError) {
        if let Some((_, tx)) = self.vm.pending.take() {
            let _ = tx.send(Err(err));
        }
    }

    fn idle_or_wake(&self) -> SessionState {
        match (&self.native.wake_id, self.native.active) {
            (Some(id), true) => SessionState::NativeWakeReady(id.clone()),
            _ => SessionState::Idle,
        }
    }

    /// Ends a native capture locally (no `rc:2`); returns true if audio must stop.
    fn end_native_capture(&mut self) -> bool {
        if matches!(self.state, SessionState::NativeCapturing(_)) {
            self.state = SessionState::Idle;
            self.native.start_sent = false;
            self.clear_timer(false);
            return true;
        }
        false
    }

    /// True while a virtual-mic session (running or closing) owns the shared mic.
    fn vm_holds_mic(&self) -> bool {
        match self.state {
            SessionState::VirtualMic(_) => true,
            SessionState::Stopping => self.vm.sid.is_some(),
            _ => false,
        }
    }

    /// Drops the Crown wake so neither the snapshot nor `next_round` can revive it.
    fn invalidate_wake(&mut self) {
        let n = &mut self.native;
        (n.active, n.wake_id, n.wake, n.last_advanced_sid) = (false, None, Map::new(), None);
    }

    /// Moves to `NativeWakeReady(id)` unless a virtual-mic or closing session holds the lock.
    fn offer_wake(&mut self, id: &str) {
        if !matches!(self.state, SessionState::VirtualMic(_) | SessionState::Stopping) {
            self.state = SessionState::NativeWakeReady(id.to_string());
        }
    }

    /// Resets to `Idle`; the caller force-stops the decoder.
    fn connection_lost(&mut self, reason: &str) {
        self.state = SessionState::Idle;
        let err = BridgeError::service_unavailable(format!("glasses connection lost: {reason}"));
        self.cancel_pending(err);
        self.clear_timer(false);
        self.vm.sid = None;
        self.vm.start_sent = false;
        self.native.start_sent = false;
        self.native.capture_id = None;
        self.invalidate_wake();
    }

    /// Glasses `0x17 type=2` start result for the pending sid.
    fn resolve_prompt_start(&mut self, msg: &RemoteMessage) {
        let sid = json_str(msg, "sid");
        if matches!(&self.vm.pending, Some((s, _)) if Some(s.as_str()) == sid) {
            let code = msg.json.as_ref().and_then(|j| j.get("code")).and_then(Value::as_i64);
            if let Some((_, tx)) = self.vm.pending.take() {
                let _ = tx.send(Ok(code.unwrap_or(-1)));
            }
        }
    }

    /// Glasses `0x17 type=3` exit; returns true if the audio engine must stop.
    fn remote_prompt_exit(&mut self, msg: &RemoteMessage) -> bool {
        let sid = json_str(msg, "sid");
        match &self.state {
            SessionState::VirtualMic(s) if sid.is_none_or(|x| x == s) => {
                self.state = SessionState::Idle;
                self.vm.sid = None;
                self.vm.start_sent = false;
                self.clear_timer(false);
                self.cancel_pending(BridgeError::conflict("glasses closed the prompt"));
                true
            }
            _ => false,
        }
    }

    /// Applies `0x0d` wake / exit / next_round. `None` = ignored, else whether audio must stop.
    fn apply_native_event(&mut self, msg_type: u64, msg: &RemoteMessage) -> Option<bool> {
        let stop_audio;
        let kind = match msg_type {
            NATIVE_TYPE_WAKE => {
                stop_audio = self.end_native_capture();
                let id = uuid::Uuid::new_v4().to_string();
                let wake = msg.json.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
                let can_activate = !self.vm_holds_mic();
                let n = &mut self.native;
                (n.active, n.wake_id, n.wake, n.error) = (can_activate, Some(id.clone()), wake, None);
                (n.audio_packets, n.audio_bytes, n.decoded_seconds) = (0, 0, 0.0);
                n.last_advanced_sid = None;
                if can_activate {
                    self.offer_wake(&id);
                }
                "wake"
            }
            NATIVE_TYPE_EXIT => {
                stop_audio = self.end_native_capture();
                self.native.active = false;
                if matches!(self.state, SessionState::NativeWakeReady(_)) {
                    self.state = SessionState::Idle;
                }
                "exit"
            }
            NATIVE_TYPE_NEXT_ROUND => {
                if !self.native.active {
                    return None;
                }
                if let Some(sid) = json_str(msg, "sid").filter(|s| !s.is_empty()) {
                    if self.native.last_advanced_sid.as_deref() == Some(sid) {
                        return None;
                    }
                    self.native.last_advanced_sid = Some(sid.to_string());
                }
                stop_audio = self.end_native_capture();
                let id = uuid::Uuid::new_v4().to_string();
                self.native.wake_id = Some(id.clone());
                self.offer_wake(&id);
                "next_round"
            }
            _ => return None,
        };
        let received_ms = if msg.received_at_ms == 0 { now_unix_ms() } else { msg.received_at_ms };
        let n = &mut self.native;
        n.sequence += 1;
        n.events.push_back(json!({
            "sequence": n.sequence,
            "kind": kind,
            "wakeID": n.wake_id,
            "receivedAt": received_ms as f64 / 1000.0,
            "body": msg.json,
        }));
        while n.events.len() > MAX_NATIVE_EVENTS {
            n.events.pop_front();
        }
        Some(stop_audio)
    }

    /// `GET /v1/assistant/native` (frozen schema, `NativeAssistantController.swift:91-95`).
    fn native_json(&self) -> Value {
        let n = &self.native;
        json!({
            "active": n.active,
            "capturing": matches!(self.state, SessionState::NativeCapturing(_)),
            "wakeID": n.wake_id,
            "wake": n.wake,
            "captureID": n.capture_id,
            "audioPackets": n.audio_packets,
            "audioBytes": n.audio_bytes,
            "decodedSeconds": n.decoded_seconds,
            "error": n.error,
            "events": n.events,
            "sequence": n.sequence,
            "officialCloudEnabled": false,
        })
    }

    /// `GET /v1/virtual-mic` (frozen schema, `SpeechController.swift:505-531` subset).
    fn virtual_mic_json(&self, audio: AudioStatus, connected: bool) -> Value {
        let vm = &self.vm;
        let running = matches!(self.state, SessionState::VirtualMic(_));
        let stale = vm.last_audio_at.is_none_or(|t| t.elapsed() > Duration::from_secs(10));
        let audio_state = match () {
            _ if !running => "stopped",
            _ if !connected => "disconnected",
            _ if vm.audio_packets == 0 || vm.error.is_some() || stale => "waiting",
            _ => "receiving",
        };
        let channels = serde_json::to_value(&audio.channels).unwrap_or_else(|_| json!([]));
        let (decoded, errors, rms, audio_error) = if running {
            (audio.decoded_seconds, audio.decode_errors, audio.audio_rms, audio.error)
        } else if vm.audio_packets > 0 {
            (audio.decoded_seconds, audio.decode_errors, 0.0, None)
        } else {
            (0.0, 0, 0.0, None)
        };
        json!({
            "running": running,
            "audioState": audio_state,
            "source": "glasses",
            "engine": "virtual-microphone",
            "stopping": self.state == SessionState::Stopping && vm.sid.is_some(),
            "sid": vm.sid,
            "audioPackets": vm.audio_packets,
            "decodedSeconds": decoded,
            "decodeErrors": errors,
            "audioRMS": rms,
            "recording": Value::Null,
            "virtualMicrophone": channels.get(0).cloned().unwrap_or(Value::Null),
            "virtualMicrophones": channels,
            "error": vm.error.clone().or(audio_error),
        })
    }
}
