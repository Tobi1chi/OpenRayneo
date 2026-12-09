// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! `0x0d` native-assistant capture lifecycle and inbound routing on [`SessionCoordinator`].

use super::coordinator::{SessionCoordinator, NATIVE_TYPE_STATE};
use super::SessionState;
use crate::protocol::messages::{NATIVE_TYPE_AUDIO, NATIVE_TYPE_CONTROL};
use crate::types::{AudioMode, BridgeError, RemoteMessage};
use serde_json::Value;
use std::sync::{Arc, Weak};

impl SessionCoordinator {
    /// `POST /v1/assistant/native/start`: requires `NativeWakeReady(wakeID)` and `rc` 1..=6.
    pub async fn start_native(
        self: &Arc<Self>,
        wake_id: Option<&str>,
        duration: Option<i64>,
    ) -> Result<Value, BridgeError> {
        self.require_connected()?;
        let (id, duration) = {
            let mut inner = self.lock();
            let id = match (&inner.state, wake_id) {
                (SessionState::NativeWakeReady(id), Some(w)) if id == w => id.clone(),
                _ => {
                    return Err(BridgeError::conflict(
                        "Wake the glasses first and use the current wakeID",
                    ))
                }
            };
            let rc = inner.native.wake.get("rc").and_then(Value::as_i64).unwrap_or(0);
            if !(1..=6).contains(&rc) {
                return Err(BridgeError::conflict(
                    "Shared-audio wake is managed by another feature; end it first",
                ));
            }
            let duration = duration.unwrap_or(60);
            if !(10..=600).contains(&duration) {
                return Err(BridgeError::bad_request(
                    "duration must be between 10 and 600 seconds",
                ));
            }
            inner.state = SessionState::NativeCapturing(id.clone());
            inner.native.capture_id = Some(id.clone());
            inner.native.start_sent = false;
            inner.native.error = None;
            (id, duration)
        };

        let _wire_guard = self.wire_op_lock.lock().await;
        let owner_id = {
            let mut inner = self.lock();
            if inner.state != SessionState::NativeCapturing(id.clone()) {
                return Err(BridgeError::service_unavailable("native capture ended before start"));
            }
            match self.start_audio(&mut inner, AudioMode::Mono48k) {
                Ok(owner) => {
                    inner.native.start_sent = true;
                    owner
                }
                Err(err) => {
                    inner.native.error = Some(err.message.clone());
                    if inner.native.capture_id.as_deref() == Some(id.as_str()) {
                        inner.native.capture_id = None;
                    }
                    inner.state = inner.idle_or_wake();
                    return Err(err);
                }
            }
        };

        let mut control_sent = false;
        let sent = match self.send_native(NATIVE_TYPE_CONTROL, 1).await {
            Ok(()) => {
                control_sent = true;
                self.send_native(NATIVE_TYPE_STATE, 1).await
            }
            Err(err) => Err(err),
        };
        if let Err(err) = sent {
            let still_owner = {
                let inner = self.lock();
                inner.audio_owner == owner_id
                    && inner.state == SessionState::NativeCapturing(id.clone())
            };
            if still_owner && control_sent {
                if let Err(stop_err) = self.send_native(NATIVE_TYPE_CONTROL, 2).await {
                    tracing::warn!("native cleanup rc:2 failed: {stop_err}");
                }
            }
            let mut inner = self.lock();
            if inner.audio_owner == owner_id {
                self.release_audio(&mut inner, owner_id);
                inner.native.error = Some(err.message.clone());
                inner.native.start_sent = false;
                if inner.native.capture_id.as_deref() == Some(id.as_str()) {
                    inner.native.capture_id = None;
                }
                if inner.state == SessionState::NativeCapturing(id.clone()) {
                    inner.state = inner.idle_or_wake();
                }
            }
            return Err(err);
        }

        {
            let mut inner = self.lock();
            if inner.state != SessionState::NativeCapturing(id.clone())
                || inner.audio_owner != owner_id
            {
                self.release_audio(&mut inner, owner_id);
                return Err(BridgeError::service_unavailable("native capture ended before start"));
            }
            let weak = Arc::downgrade(self);
            let delay = self.duration_unit * duration as u32;
            let expected = id.clone();
            inner.clear_timer(false);
            inner.timer = Some(tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                if let Some(me) = Weak::upgrade(&weak) {
                    let _ = me.stop_native_inner(Some(&expected), Some(owner_id), true).await;
                }
            }));
        }
        Ok(self.native_snapshot())
    }

    /// `POST /v1/assistant/native/stop`: `rc:2`, audio stop, back to wake-ready.
    pub async fn stop_native(&self, wake_id: Option<&str>) -> Result<Value, BridgeError> {
        self.stop_native_inner(wake_id, None, false).await
    }

    async fn stop_native_inner(
        &self,
        wake_id: Option<&str>,
        expected_owner: Option<u64>,
        from_timer: bool,
    ) -> Result<Value, BridgeError> {
        let _wire_guard = self.wire_op_lock.lock().await;
        let stop_target = {
            let mut inner = self.lock();
            match inner.state.clone() {
                SessionState::NativeCapturing(cid) => {
                    if wake_id.is_some_and(|w| w != cid) {
                        return Err(BridgeError::conflict("Native assistant round has changed"));
                    }
                    if expected_owner.is_some_and(|o| inner.session_audio != Some(o)) {
                        return Ok(inner.native_json());
                    }
                    inner.clear_timer(from_timer);
                    if !inner.native.start_sent {
                        if inner.native.capture_id.as_deref() == Some(cid.as_str()) {
                            inner.native.capture_id = None;
                        }
                        inner.state = inner.idle_or_wake();
                        return Ok(inner.native_json());
                    }
                    let owner_id = inner.session_audio;
                    inner.state = SessionState::Stopping;
                    Some((cid, owner_id))
                }
                _ => None,
            }
        };
        if let Some((cid, owner_id)) = stop_target {
            let send_err = self.send_native(NATIVE_TYPE_CONTROL, 2).await.err();
            let mut inner = self.lock();
            if let Some(owner) = owner_id {
                if inner.audio_owner == owner {
                    if let Some(err) = send_err {
                        inner.native.error = Some(err.message);
                    }
                    self.release_audio(&mut inner, owner);
                    inner.native.start_sent = false;
                    if inner.native.capture_id.as_deref() == Some(cid.as_str()) {
                        inner.native.capture_id = None;
                    }
                    if inner.state == SessionState::Stopping {
                        inner.state = inner.idle_or_wake();
                    }
                }
            } else if inner.state == SessionState::Stopping {
                inner.native.start_sent = false;
                if inner.native.capture_id.as_deref() == Some(cid.as_str()) {
                    inner.native.capture_id = None;
                }
                inner.state = inner.idle_or_wake();
            }
        }
        Ok(self.native_snapshot())
    }

    /// `GET /v1/assistant/native` snapshot (frozen schema).
    pub fn native_snapshot(&self) -> Value {
        self.lock().native_json()
    }

    pub(super) fn handle_native(&self, msg: &RemoteMessage) {
        let Some(msg_type) = msg.message_type.filter(|t| *t < 161) else { return };
        if msg_type == NATIVE_TYPE_AUDIO {
            return self.handle_native_audio(msg);
        }
        let mut inner = self.lock();
        if inner.apply_native_event(msg_type, msg) == Some(true) {
            self.release_session_audio(&mut inner);
        }
    }

    fn handle_native_audio(&self, msg: &RemoteMessage) {
        let Some(data) = msg.audio_data.as_deref() else { return };
        let owner = {
            let inner = self.lock();
            if !matches!(inner.state, SessionState::NativeCapturing(_)) {
                return;
            }
            let Some(owner) = inner.session_audio else { return };
            owner
        };
        let pushed = self.audio.push_opus_packet(owner, data);
        let decoded = self.audio.status().decoded_seconds;
        let mut inner = self.lock();
        if inner.session_audio != Some(owner)
            || !matches!(inner.state, SessionState::NativeCapturing(_))
        {
            return;
        }
        let n = &mut inner.native;
        match pushed {
            Ok(()) => {
                n.audio_packets += 1;
                n.audio_bytes += data.len() as u64;
                n.decoded_seconds = decoded;
            }
            Err(err) => {
                n.error = Some(err.message);
            }
        }
    }
}
