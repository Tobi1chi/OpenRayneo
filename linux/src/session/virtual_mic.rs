// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! `0x17` virtual-microphone start/stop lifecycle on [`SessionCoordinator`].

use super::coordinator::SessionCoordinator;
use super::{AcceptResult, Inner, SessionState, VirtualMicData};
use crate::protocol::messages::build_prompt_start_frame;
use crate::types::{AudioMode, BridgeError};
use serde_json::Value;
use std::sync::{Arc, Weak};
use tokio::sync::oneshot;

fn cancelled_start_error(mut rx: oneshot::Receiver<AcceptResult>) -> BridgeError {
    match rx.try_recv() {
        Ok(Err(err)) => err,
        _ => BridgeError::service_unavailable("prompt start cancelled"),
    }
}

fn validate_sid(raw: &str) -> Result<String, BridgeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(BridgeError::bad_request(
            "sid must be a non-empty string without control characters (max 128 chars)",
        ));
    }
    Ok(trimmed.to_string())
}

impl SessionCoordinator {
    /// `0x17` virtual-mic start; waits for glasses `type=2` (`code=1`, same sid).
    pub async fn start_virtual_mic(
        self: &Arc<Self>,
        duration: Option<i64>,
        language: Option<&str>,
        requested_sid: Option<&str>,
    ) -> Result<Value, BridgeError> {
        self.require_connected()?;
        let sid = match requested_sid {
            Some(raw) => validate_sid(raw)?,
            None => uuid::Uuid::new_v4().to_string(),
        };
        let (tx, rx) = oneshot::channel();
        let duration = {
            let mut inner = self.lock();
            if !matches!(inner.state, SessionState::Idle | SessionState::NativeWakeReady(_)) {
                return Err(BridgeError::conflict(
                    "An audio session is running or its page is still closing",
                ));
            }
            let duration = duration.unwrap_or(3_600);
            if !(10..=21_600).contains(&duration) {
                return Err(BridgeError::bad_request(
                    "duration must be between 10 and 21600 seconds",
                ));
            }
            if matches!(inner.state, SessionState::NativeWakeReady(_)) {
                inner.invalidate_wake();
            }
            inner.state = SessionState::VirtualMic(sid.clone());
            inner.vm = VirtualMicData {
                sid: Some(sid.clone()),
                start_sent: false,
                pending: Some((sid.clone(), tx)),
                ..VirtualMicData::default()
            };
            duration
        };

        let language = language.unwrap_or("en-US");
        let frame = match build_prompt_start_frame(self.next_sequence(), &sid, language) {
            Ok(frame) => frame,
            Err(err) => {
                let mut inner = self.lock();
                if inner.state == SessionState::VirtualMic(sid.clone()) && !inner.vm.start_sent {
                    inner.state = SessionState::Idle;
                    inner.vm.pending = None;
                    inner.vm.sid = None;
                    inner.vm.error = Some(err.message.clone());
                }
                return Err(err);
            }
        };

        // Serialize `0x17 type=1` against `0x17 type=3`; release BEFORE awaiting `type=2`.
        let owner_id = {
            let _wire_guard = self.wire_op_lock.lock().await;
            let owner_id = {
                let mut inner = self.lock();
                if inner.state != SessionState::VirtualMic(sid.clone()) {
                    return Err(cancelled_start_error(rx));
                }
                match self.start_audio(&mut inner, AudioMode::Dual48k) {
                    Ok(owner) => {
                        inner.vm.start_sent = true;
                        owner
                    }
                    Err(err) => {
                        inner.state = SessionState::Idle;
                        inner.vm.pending = None;
                        inner.vm.sid = None;
                        inner.vm.error = Some(err.message.clone());
                        return Err(err);
                    }
                }
            };
            if let Err(err) = self.transport.send_frame(frame).await {
                self.abort_virtual_mic_locked(&sid, owner_id, &err.message).await;
                return Err(err);
            }
            owner_id
        };

        match tokio::time::timeout(self.prompt_accept_timeout, rx).await {
            Ok(Ok(Ok(1))) => {}
            Ok(Ok(Ok(code))) => {
                let err =
                    BridgeError::new(502, format!("glasses rejected live prompt (code {code})"));
                self.abort_virtual_mic_start(&sid, owner_id, &err.message).await;
                return Err(err);
            }
            Ok(Ok(Err(err))) => return Err(err),
            Ok(Err(_)) => return Err(BridgeError::service_unavailable("prompt start cancelled")),
            Err(_) => {
                let err = BridgeError::gateway_timeout(format!(
                    "glasses did not accept the live prompt within {} ms",
                    self.prompt_accept_timeout.as_millis()
                ));
                self.abort_virtual_mic_start(&sid, owner_id, &err.message).await;
                return Err(err);
            }
        }

        {
            let mut inner = self.lock();
            if inner.state != SessionState::VirtualMic(sid.clone())
                || inner.audio_owner != owner_id
            {
                if !(inner.state == SessionState::Stopping
                    && inner.vm.sid.as_deref() == Some(sid.as_str()))
                {
                    self.release_audio(&mut inner, owner_id);
                }
                return Err(BridgeError::service_unavailable("virtual microphone session ended"));
            }
            let weak = Arc::downgrade(self);
            let delay = self.duration_unit * duration as u32;
            let expected = sid.clone();
            inner.clear_timer(false);
            inner.timer = Some(tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                if let Some(me) = Weak::upgrade(&weak) {
                    let _ = me.stop_virtual_mic_inner(Some(&expected), Some(owner_id), true).await;
                }
            }));
        }
        Ok(self.virtual_mic_status())
    }

    async fn abort_virtual_mic_start(&self, sid: &str, owner_id: u64, reason: &str) {
        let _wire_guard = self.wire_op_lock.lock().await;
        self.abort_virtual_mic_locked(sid, owner_id, reason).await;
    }

    /// Rejection / timeout / send-failure cleanup while holding `wire_op_lock`.
    async fn abort_virtual_mic_locked(&self, sid: &str, owner_id: u64, reason: &str) {
        let should_exit = {
            let mut inner = self.lock();
            if inner.state != SessionState::VirtualMic(sid.to_string())
                || inner.audio_owner != owner_id
            {
                return;
            }
            inner.vm.error = Some(reason.to_string());
            inner.state = SessionState::Stopping;
            inner.vm.pending = None;
            inner.clear_timer(false);
            true
        };
        if should_exit {
            if let Err(err) = self.send_prompt_exit(sid).await {
                tracing::warn!("prompt cleanup exit failed: {err}");
            }
            let mut inner = self.lock();
            self.finish_virtual_mic_stop(&mut inner, sid, Some(owner_id), None);
        }
    }

    fn finish_virtual_mic_stop(
        &self,
        inner: &mut Inner,
        sid: &str,
        owner_id: Option<u64>,
        send_err: Option<BridgeError>,
    ) {
        if let Some(owner) = owner_id {
            self.release_audio(inner, owner);
        }
        if inner.state == SessionState::Stopping && inner.vm.sid.as_deref() == Some(sid) {
            if let Some(err) = send_err {
                inner.vm.error = Some(err.message);
            }
            inner.state = SessionState::Idle;
            inner.vm.sid = None;
            inner.vm.start_sent = false;
        }
    }

    /// `0x17` stop: `Stopping` → exit frame → audio stop → `Idle`.
    ///
    /// When `expected_sid` is `None`, behaves as an idempotent legacy stop.
    /// When `expected_sid` is `Some(sid)`, stops only if `sid` matches the active
    /// virtual-mic session and rejects stale or mismatched SIDs with `409`.
    pub async fn stop_virtual_mic(&self, expected_sid: Option<&str>) -> Result<Value, BridgeError> {
        let validated = match expected_sid {
            Some(raw) => Some(validate_sid(raw)?),
            None => None,
        };
        self.stop_virtual_mic_inner(validated.as_deref(), None, false).await
    }

    async fn stop_virtual_mic_inner(
        &self,
        expected: Option<&str>,
        expected_owner: Option<u64>,
        from_timer: bool,
    ) -> Result<Value, BridgeError> {
        let _wire_guard = self.wire_op_lock.lock().await;
        let stop_target = {
            let mut inner = self.lock();
            match inner.state.clone() {
                SessionState::VirtualMic(sid) => {
                    if expected.is_some_and(|e| e != sid) {
                        if from_timer {
                            None
                        } else {
                            return Err(BridgeError::conflict(
                                "virtual microphone session sid does not match active session",
                            ));
                        }
                    } else if expected_owner.is_some_and(|o| inner.session_audio != Some(o)) {
                        None
                    } else {
                        inner.clear_timer(from_timer);
                        inner.cancel_pending(BridgeError::conflict("virtual microphone stopped"));
                        if !inner.vm.start_sent {
                            inner.state = SessionState::Idle;
                            inner.vm.sid = None;
                            None
                        } else {
                            let owner_id = inner.session_audio;
                            inner.state = SessionState::Stopping;
                            Some((sid, owner_id))
                        }
                    }
                }
                _ => {
                    if expected.is_some() && !from_timer {
                        return Err(BridgeError::conflict(
                            "virtual microphone session sid does not match active session",
                        ));
                    }
                    None
                }
            }
        };
        if let Some((sid, owner_id)) = stop_target {
            let send_err = self.send_prompt_exit(&sid).await.err();
            let mut inner = self.lock();
            self.finish_virtual_mic_stop(&mut inner, &sid, owner_id, send_err);
        }
        Ok(self.virtual_mic_status())
    }

    /// `GET /v1/virtual-mic` snapshot (frozen schema).
    pub fn virtual_mic_status(&self) -> Value {
        let audio = self.audio.status();
        let connected = self.transport.diagnostics().data_channel_ready;
        self.lock().virtual_mic_json(audio, connected)
    }
}
