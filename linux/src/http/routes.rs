// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! v1 route table (frozen HTTP JSON contract). `Host` is checked first (`403`),
//! `/health` is unauthenticated, everything else needs the bearer (`401`).

use super::auth::{is_allowed_host_header, is_valid_bearer_header};
use super::server::Request;
use crate::session::SessionCoordinator;
use crate::types::{BridgeError, TransportDiagnostics};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// `{"error": message}`.
pub fn error_body(message: &str) -> Value {
    json!({ "error": message })
}

/// Routes one request to `(status, JSON body)`.
pub async fn route(coordinator: &Arc<SessionCoordinator>, token: &str, request: &Request) -> (u16, Value) {
    if !is_allowed_host_header(request.header("host")) {
        return (403, error_body("forbidden host header"));
    }
    if request.method == "GET" && request.path == "/health" {
        let d = coordinator.diagnostics();
        let body = json!({
            "ok": true,
            "bleReady": d.ble_ready,
            "rfcommConnected": d.rfcomm_connected,
            "dataChannelReady": d.data_channel_ready,
            "transport": d.transport,
        });
        return (200, body);
    }
    if !is_valid_bearer_header(request.header("authorization"), token) {
        return (401, error_body("missing or invalid bearer token"));
    }
    match dispatch(coordinator, request).await {
        Ok(response) => response,
        Err(err) => (err.status, error_body(&err.message)),
    }
}

fn diagnostics_json(d: TransportDiagnostics) -> Value {
    serde_json::to_value(d).unwrap_or_else(|_| json!({}))
}

fn json_object(body: &[u8]) -> Result<Map<String, Value>, BridgeError> {
    if body.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Ok(Map::new()),
        Err(e) => Err(BridgeError::bad_request(format!("invalid JSON body: {e}"))),
    }
}

fn optional_int(body: &Map<String, Value>, key: &str) -> Result<Option<i64>, BridgeError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| BridgeError::bad_request(format!("{key} must be an integer"))),
    }
}

fn optional_str<'a>(body: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, BridgeError> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(BridgeError::bad_request(format!("{key} must be a string"))),
    }
}

async fn dispatch(c: &Arc<SessionCoordinator>, request: &Request) -> Result<(u16, Value), BridgeError> {
    let body = json_object(&request.body)?;
    let response = match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/v1/device") => {
            let mut device = diagnostics_json(c.diagnostics());
            device["nativeAssistant"] = c.native_snapshot();
            (200, device)
        }
        ("POST", "/v1/device/connect") => (200, diagnostics_json(c.connect().await?)),
        ("POST", "/v1/device/pairing/prepare") => (200, diagnostics_json(c.prepare_pairing().await?)),
        ("POST", "/v1/device/recover-data-channel") => {
            (202, diagnostics_json(c.recover_data_channel().await))
        }
        ("POST", "/v1/device/recovery/suspend") => (200, diagnostics_json(c.suspend_recovery().await)),
        ("POST", "/v1/device/handoff") => (200, diagnostics_json(c.handoff().await)),
        ("POST", "/v1/notifications") => {
            let field = |key: &str| body.get(key).and_then(Value::as_str);
            let (Some(title), Some(text)) = (field("title"), field("body")) else {
                return Err(BridgeError::bad_request("title and body are required"));
            };
            c.post_notification(title, text, &body).await?;
            (202, json!({ "ok": true, "sent": "notification" }))
        }
        ("GET", "/v1/virtual-mic") => (200, c.virtual_mic_status()),
        ("GET", "/v1/virtual-mic/devices") => (200, json!({ "devices": c.audio_devices() })),
        ("POST", "/v1/virtual-mic/start") => {
            let (duration, language, sid) = (
                optional_int(&body, "duration")?,
                optional_str(&body, "language")?,
                optional_str(&body, "sid")?,
            );
            (200, c.start_virtual_mic(duration, language, sid).await?)
        }
        ("POST", "/v1/virtual-mic/stop") | ("POST", "/v1/prompts/stop") => {
            (200, c.stop_virtual_mic(optional_str(&body, "sid")?).await?)
        }
        ("POST", "/v1/prompts/start") => {
            if body.get("microphone_enabled") != Some(&Value::Bool(true)) {
                return Err(BridgeError::bad_request("microphone_enabled must be true"));
            }
            let (duration, language, sid) = (
                optional_int(&body, "duration")?,
                optional_str(&body, "language")?,
                optional_str(&body, "sid")?,
            );
            let mut status = c.start_virtual_mic(duration, language, sid).await?;
            status["accepted"] = json!(true);
            (200, status)
        }
        ("GET", "/v1/assistant/native") => (200, c.native_snapshot()),
        ("POST", "/v1/assistant/native/start") => {
            let wake_id = body.get("wakeID").and_then(Value::as_str);
            (200, c.start_native(wake_id, optional_int(&body, "duration")?).await?)
        }
        ("POST", "/v1/assistant/native/stop") => {
            (200, c.stop_native(optional_str(&body, "wakeID")?).await?)
        }
        _ => return Err(BridgeError::not_found("route not found")),
    };
    Ok(response)
}
