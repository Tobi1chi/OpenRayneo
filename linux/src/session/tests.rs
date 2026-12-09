// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::http::test_support::{inbound, TestAudio, TestTransport};
use crate::protocol::{PROTO_NATIVE_ASSISTANT as NA, PROTO_NOTIFICATION, PROTO_PROMPT as PR};
use crate::types::InboundEvent;
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;

pub(super) type Harness = (Arc<SessionCoordinator>, Arc<TestTransport>, Arc<TestAudio>);

pub(super) fn harness(timeout_ms: u64) -> Harness {
    let t = TestTransport::new(true);
    let a = TestAudio::new();
    let c = SessionCoordinator::new(t.clone(), a.clone(), Duration::from_millis(timeout_ms))
        .with_duration_unit(Duration::from_millis(10));
    (Arc::new(c), t, a)
}

pub(super) async fn start_vm(c: &Arc<SessionCoordinator>, t: &TestTransport) -> String {
    let task = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(None, None, None).await }
    });
    let start = t.wait_frame(PR, 1).await;
    let sid = start.json.unwrap()["sid"].as_str().unwrap().to_string();
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": "other", "code": 1})), None));
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": sid, "code": 1})), None));
    let status = task.await.unwrap().unwrap();
    assert_eq!((status["running"].clone(), status["sid"].clone()), (json!(true), json!(sid)));
    sid
}

pub(super) fn wake(c: &SessionCoordinator, rc: i64) -> String {
    c.handle_inbound(inbound(NA, 1, Some(json!({"rc": rc, "mode": 1})), None));
    c.native_snapshot()["wakeID"].as_str().unwrap().to_string()
}

async fn notify(c: &SessionCoordinator) -> Result<(), crate::types::BridgeError> {
    c.post_notification("T", "B", &Map::new()).await
}

#[tokio::test]
async fn business_sequence_starts_at_0x4000_and_never_acks() {
    let (c, t, _a) = harness(100);
    c.handle_inbound(inbound(NA, 1, Some(json!({"rc": 1})), None));
    c.handle_inbound(inbound(PR, 4, None, Some(vec![1])));
    notify(&c).await.unwrap();
    notify(&c).await.unwrap();
    let frames = t.frames();
    assert_eq!((frames[0].sequence, frames[1].sequence), (0x4000, 0x4001));
    assert!(t.raw_frames().iter().all(|f| f[0] == 0xAA && f[1] == 0x55));
    assert!(frames.iter().all(|m| !m.is_ack && m.flags == 0));
}

#[tokio::test]
async fn inbound_loop_applies_transport_events() {
    let (c, t, _a) = harness(100);
    let handle = c.spawn_inbound_loop();
    t.tx.send(inbound(NA, 1, Some(json!({"rc": 1})), None)).unwrap();
    for _ in 0..200 {
        if c.native_snapshot()["sequence"] == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(matches!(c.state(), SessionState::NativeWakeReady(_)));
    handle.abort();
}

#[tokio::test]
async fn notification_allowed_in_all_connected_states_with_upstream_defaults() {
    let (c, t, _a) = harness(500);
    notify(&c).await.unwrap();
    let id = wake(&c, 1);
    assert_eq!(c.state(), SessionState::NativeWakeReady(id.clone()));
    notify(&c).await.unwrap();
    c.start_native(Some(&id), None).await.unwrap();
    notify(&c).await.unwrap();
    c.stop_native(None).await.unwrap();
    start_vm(&c, &t).await;
    notify(&c).await.unwrap();
    let gate = t.gate_protocol(PR);
    let stop = tokio::spawn({
        let c = c.clone();
        async move { c.stop_virtual_mic(None).await }
    });
    t.wait_frame(PR, 3).await;
    assert_eq!(c.state(), SessionState::Stopping);
    assert_eq!(c.virtual_mic_status()["stopping"], json!(true));
    notify(&c).await.unwrap();
    gate.add_permits(1);
    stop.await.unwrap().unwrap();
    let notes: Vec<_> =
        t.frames().into_iter().filter(|m| m.protocol_id == PROTO_NOTIFICATION).collect();
    assert_eq!(notes.len(), 5);
    let body = notes[0].json.clone().unwrap();
    assert_eq!(
        (notes[0].message_type, body["appId"].clone()),
        (Some(2), json!("com.openrayneo.bridge"))
    );
    assert_eq!(body["appName"], "OpenRayneo Bridge");
    assert_eq!((body["title"].clone(), body["content"].clone()), (json!("T"), json!("B")));
    assert_eq!((body["subtitle"].clone(), body["category"].clone()), (Value::Null, json!(0)));
    assert_eq!((body["reply"].clone(), body["type"].clone()), (json!(false), json!(1)));
    assert!(body["notificationUID"].as_str().unwrap().parse::<u64>().is_ok());
    assert!(body["timestamp"].as_str().unwrap().parse::<u64>().is_ok());
    let mut src = Map::new();
    src.insert("appId".into(), json!("x.y"));
    src.insert("subtitle".into(), json!("s"));
    src.insert("category".into(), json!(4));
    src.insert("notificationUID".into(), json!("u1"));
    c.post_notification("T", "B", &src).await.unwrap();
    let body = t.frames().last().unwrap().json.clone().unwrap();
    assert_eq!((body["appId"].clone(), body["subtitle"].clone()), (json!("x.y"), json!("s")));
    assert_eq!((body["category"].clone(), body["notificationUID"].clone()), (json!(4), json!("u1")));
}

#[tokio::test]
async fn disconnected_returns_503_for_all_session_starts() {
    let (c, t, a) = harness(100);
    let id = wake(&c, 1);
    t.set_ready(false);
    assert_eq!(notify(&c).await.unwrap_err().status, 503);
    assert_eq!(c.start_virtual_mic(None, None, None).await.unwrap_err().status, 503);
    assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 503);
    assert!(t.raw_frames().is_empty());
    assert_eq!(a.mode(), None);
}

#[tokio::test]
async fn virtual_mic_start_accepts_matching_sid_and_streams_audio() {
    let (c, t, a) = harness(1000);
    let sid = start_vm(&c, &t).await;
    assert_eq!(c.state(), SessionState::VirtualMic(sid.clone()));
    assert_eq!(a.mode(), Some(crate::types::AudioMode::Dual48k));
    let start = t.wait_frame(PR, 1).await.json.unwrap();
    assert_eq!(start["settings"]["source_language"], "en-US");
    // Missing or mismatched sid on 0x17 audio packets must be dropped.
    c.handle_inbound(inbound(PR, 4, None, Some(vec![0xaa, 1])));
    c.handle_inbound(inbound(PR, 4, Some(json!({"sid": "stale-sid"})), Some(vec![0xbb, 2])));
    assert!(a.packets().is_empty(), "unmatched 0x17 audio must be dropped");
    c.handle_inbound(inbound(PR, 4, Some(json!({"sid": sid})), Some(vec![0xfc, 1, 2])));
    assert_eq!(a.packets(), vec![vec![0xfc, 1, 2]]);
    let st = c.virtual_mic_status();
    assert_eq!(
        (st["audioPackets"].clone(), st["audioState"].clone()),
        (json!(1), json!("receiving"))
    );
    let ch_json = serde_json::to_value(crate::types::VirtualMicChannelStatus {
        device_uid: "openrayneo.channel1".into(),
        device_name: "Ch1".into(),
        channel: 1,
        sample_rate: 48_000,
        running: true,
        buffered_seconds: 0.0,
        dropped_frames: 0,
        underrun_frames: 0,
        rms: 0.0,
        error: None,
    })
    .unwrap();
    assert_eq!(ch_json["deviceUID"], json!("openrayneo.channel1"));
    c.handle_inbound(inbound(PR, 3, Some(json!({"sid": "someone-else"})), None));
    assert_eq!(c.state(), SessionState::VirtualMic(sid.clone()));
    c.handle_inbound(inbound(PR, 3, Some(json!({"sid": sid})), None));
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 1));
    let stopped = c.virtual_mic_status();
    assert_eq!(stopped["audioPackets"], json!(1));
    assert!(stopped["decodedSeconds"].as_f64().unwrap() > 0.0);
    c.handle_inbound(inbound(PR, 4, None, Some(vec![9])));
    assert_eq!(a.packets().len(), 1, "audio after exit is dropped");
}

#[tokio::test]
async fn virtual_mic_timeout_returns_504_and_sends_exit_frame() {
    let (c, t, a) = harness(60);
    let err = c.start_virtual_mic(Some(30), Some("zh-CN"), None).await.unwrap_err();
    assert_eq!(err.status, 504);
    let sid = t.wait_frame(PR, 1).await.json.unwrap()["sid"].clone();
    assert_eq!(t.wait_frame(PR, 3).await.json.unwrap()["sid"], sid);
    assert_eq!((c.state(), a.stops(), a.mode()), (SessionState::Idle, 1, None));
    let st = c.virtual_mic_status();
    assert_eq!((st["running"].clone(), st["sid"].clone()), (json!(false), Value::Null));
}

#[tokio::test]
async fn virtual_mic_rejected_code_returns_502_and_cleans_up() {
    let (c, t, a) = harness(1000);
    let task = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(None, None, None).await }
    });
    let sid = t.wait_frame(PR, 1).await.json.unwrap()["sid"].clone();
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": sid, "code": 3})), None));
    assert_eq!(task.await.unwrap().unwrap_err().status, 502);
    t.wait_frame(PR, 3).await;
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 1));
}

#[tokio::test]
async fn virtual_mic_conflicts_and_duration_validation() {
    let (c, t, a) = harness(1000);
    assert_eq!(c.start_virtual_mic(Some(9), None, None).await.unwrap_err().status, 400);
    assert_eq!(c.start_virtual_mic(Some(21_601), None, None).await.unwrap_err().status, 400);
    assert_eq!(c.state(), SessionState::Idle);
    start_vm(&c, &t).await;
    assert_eq!(c.start_virtual_mic(None, None, None).await.unwrap_err().status, 409);
    c.stop_virtual_mic(None).await.unwrap();
    let id = wake(&c, 2);
    c.start_native(Some(&id), None).await.unwrap();
    assert_eq!(c.start_virtual_mic(None, None, None).await.unwrap_err().status, 409);
    let gate = t.gate_protocol(NA);
    let stop = tokio::spawn({
        let c = c.clone();
        async move { c.stop_native(None).await }
    });
    for _ in 0..200 {
        if c.state() == SessionState::Stopping {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(c.state(), SessionState::Stopping);
    assert_eq!(c.start_virtual_mic(None, None, None).await.unwrap_err().status, 409);
    assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 409);
    gate.add_permits(1);
    stop.await.unwrap().unwrap();
    assert_eq!(c.state(), SessionState::NativeWakeReady(id));
    assert_eq!(a.mode(), None);
}

#[tokio::test]
async fn virtual_mic_from_wake_ready_invalidates_wake() {
    let (c, t, _a) = harness(1000);
    let id = wake(&c, 1);
    start_vm(&c, &t).await;
    assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 409);
    let id2 = wake(&c, 1);
    assert!(matches!(c.state(), SessionState::VirtualMic(_)), "wake must not hijack vmic");
    assert_eq!(c.start_native(Some(&id2), None).await.unwrap_err().status, 409);
    c.stop_virtual_mic(None).await.unwrap();
    assert_eq!(c.state(), SessionState::Idle);
}

#[tokio::test]
async fn virtual_mic_stop_is_idempotent_and_auto_stops_after_duration() {
    let (c, t, a) = harness(1000);
    let st = c.stop_virtual_mic(None).await.unwrap();
    assert_eq!((st["running"].clone(), a.stops()), (json!(false), 0));
    assert!(t.raw_frames().is_empty());
    let sid = start_vm(&c, &t).await;
    // Mismatched sid is rejected with 409 without interrupting the running session.
    assert_eq!(c.stop_virtual_mic(Some("stale-sid")).await.unwrap_err().status, 409);
    assert_eq!(c.state(), SessionState::VirtualMic(sid.clone()));
    let st = c.stop_virtual_mic(Some(&sid)).await.unwrap();
    assert_eq!((st["running"].clone(), st["stopping"].clone()), (json!(false), json!(false)));
    assert_eq!(t.wait_frame(PR, 3).await.json.unwrap()["sid"], json!(sid));
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 1));
    // Stale sid once stopped is rejected with 409; unscoped stop remains idempotent.
    assert_eq!(c.stop_virtual_mic(Some(&sid)).await.unwrap_err().status, 409);
    assert_eq!(c.stop_virtual_mic(None).await.unwrap()["running"], json!(false));
    t.clear();
    let task = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(Some(10), None, None).await }
    });
    let sid = t.wait_frame(PR, 1).await.json.unwrap()["sid"].clone();
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": sid, "code": 1})), None));
    task.await.unwrap().unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(t.wait_frame(PR, 3).await.json.unwrap()["sid"], sid);
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 2));
}

#[tokio::test]
async fn handoff_stops_active_session_before_releasing_ble_link() {
    let (c, t, a) = harness(1000);
    let sid = start_vm(&c, &t).await;
    t.clear();
    let diag = c.handoff().await;
    assert!(!diag.data_channel_ready && !diag.ble_ready && diag.recovery_suspended);
    assert_eq!(t.handoffs.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(t.wait_frame(PR, 3).await.json.unwrap()["sid"], json!(sid));
    assert_eq!((c.state(), a.mode(), a.stops()), (SessionState::Idle, None, 1));
}

#[tokio::test]
async fn connection_lost_resets_idle_stops_audio_and_clears_waiters() {
    let (c, t, a) = harness(2000);
    let task = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(None, None, None).await }
    });
    t.wait_frame(PR, 1).await;
    c.handle_inbound(InboundEvent::ConnectionLost { reason: "link".into() });
    assert_eq!(task.await.unwrap().unwrap_err().status, 503);
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 1));
    t.clear();
    start_vm(&c, &t).await;
    c.handle_inbound(InboundEvent::ConnectionLost { reason: "link".into() });
    assert_eq!((c.state(), a.stops(), a.mode()), (SessionState::Idle, 2, None));
    let id = wake(&c, 1);
    c.start_native(Some(&id), None).await.unwrap();
    c.handle_inbound(InboundEvent::ConnectionLost { reason: "link".into() });
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 3));
    let snap = c.native_snapshot();
    assert_eq!((snap["active"].clone(), snap["capturing"].clone()), (json!(false), json!(false)));
    assert_eq!(t.connects.load(std::sync::atomic::Ordering::SeqCst), 0, "never reconnects");
}

#[tokio::test]
async fn native_wake_exit_next_round_track_events_and_sequence() {
    let (c, _t, _a) = harness(100);
    c.handle_inbound(inbound(NA, 11, None, None));
    assert_eq!(c.native_snapshot()["sequence"], 0, "next_round ignored while inactive");
    let id = wake(&c, 3);
    let snap = c.native_snapshot();
    assert_eq!((snap["active"].clone(), snap["wake"]["rc"].clone()), (json!(true), json!(3)));
    assert_eq!(snap["events"][0]["kind"], "wake");
    assert_eq!(snap["events"][0]["wakeID"], json!(id));
    assert_eq!(snap["events"][0]["receivedAt"], json!(1_700_000_000.0));
    c.handle_inbound(inbound(NA, 11, Some(json!({"sid": "r1"})), None));
    c.handle_inbound(inbound(NA, 11, Some(json!({"sid": "r1"})), None));
    let snap = c.native_snapshot();
    let id2 = snap["wakeID"].as_str().unwrap().to_string();
    assert_ne!(id, id2);
    assert_eq!(
        (snap["sequence"].clone(), snap["events"][1]["kind"].clone()),
        (json!(2), json!("next_round"))
    );
    assert_eq!(c.state(), SessionState::NativeWakeReady(id2));
    c.handle_inbound(inbound(NA, 8, None, None));
    c.handle_inbound(inbound(NA, 161, Some(json!({"rc": 1})), None));
    let snap = c.native_snapshot();
    assert_eq!((snap["active"].clone(), snap["sequence"].clone()), (json!(false), json!(3)));
    assert_eq!((snap["events"][2]["kind"].clone(), c.state()), (json!("exit"), SessionState::Idle));
    for _ in 0..70 {
        c.handle_inbound(inbound(NA, 1, Some(json!({"rc": 1})), None));
    }
    let snap = c.native_snapshot();
    assert_eq!(snap["events"].as_array().unwrap().len(), MAX_NATIVE_EVENTS);
    assert_eq!(
        (snap["sequence"].clone(), snap["events"][63]["sequence"].clone()),
        (json!(73), json!(73))
    );
}

#[tokio::test]
async fn native_start_guards_wake_id_rc_and_duration() {
    let (c, t, a) = harness(100);
    assert_eq!(c.start_native(Some("nope"), None).await.unwrap_err().status, 409);
    for rc in [0, 7] {
        let id = wake(&c, rc);
        assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 409);
    }
    let id = wake(&c, 6);
    assert_eq!(c.start_native(Some("stale"), None).await.unwrap_err().status, 409);
    assert_eq!(c.start_native(None, None).await.unwrap_err().status, 409);
    assert_eq!(c.start_native(Some(&id), Some(9)).await.unwrap_err().status, 400);
    assert_eq!(c.start_native(Some(&id), Some(601)).await.unwrap_err().status, 400);
    assert!(t.raw_frames().is_empty());
    assert_eq!(a.mode(), None);
    c.start_native(Some(&id), Some(600)).await.unwrap();
    assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 409);
    assert_eq!(c.start_virtual_mic(None, None, None).await.unwrap_err().status, 409);
}

#[tokio::test]
async fn native_start_sends_rc1_and_type9_then_forwards_audio_and_stops() {
    let (c, t, a) = harness(100);
    let id = wake(&c, 1);
    c.handle_inbound(inbound(NA, 3, None, Some(vec![5, 5])));
    assert!(a.packets().is_empty(), "audio before capture is dropped");
    let snap = c.start_native(Some(&id), None).await.unwrap();
    assert_eq!((snap["capturing"].clone(), snap["captureID"].clone()), (json!(true), json!(id)));
    assert_eq!(a.mode(), Some(crate::types::AudioMode::Mono48k));
    let frames = t.frames();
    assert_eq!((frames[0].message_type, frames[0].json.clone()), (Some(2), Some(json!({"rc": 1}))));
    assert_eq!((frames[1].message_type, frames[1].json.clone()), (Some(9), Some(json!({"rc": 1}))));
    c.handle_inbound(inbound(NA, 3, None, Some(vec![1, 2, 3])));
    c.handle_inbound(inbound(NA, 3, None, Some(vec![4])));
    let snap = c.native_snapshot();
    assert_eq!((snap["audioPackets"].clone(), snap["audioBytes"].clone()), (json!(2), json!(4)));
    assert_eq!(snap["decodedSeconds"], json!(0.04));
    assert_eq!(a.packets().len(), 2);
    assert_eq!(c.stop_native(Some("other")).await.unwrap_err().status, 409);
    let snap = c.stop_native(Some(&id)).await.unwrap();
    assert_eq!(snap["capturing"], json!(false));
    let last = t.frames().pop().unwrap();
    assert_eq!((last.message_type, last.json), (Some(2), Some(json!({"rc": 2}))));
    assert_eq!((c.state(), a.stops()), (SessionState::NativeWakeReady(id.clone()), 1));
    assert!(c.stop_native(Some("whatever")).await.is_ok(), "idle stop is idempotent");
    c.start_native(Some(&id), Some(10)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!((c.state(), a.stops()), (SessionState::NativeWakeReady(id), 2));
}

#[tokio::test]
async fn native_start_send_failure_cleans_up_and_inbound_exit_ends_capture() {
    let (c, t, a) = harness(100);
    let id = wake(&c, 1);
    a.fail_start.lock().unwrap().replace(crate::types::BridgeError::service_unavailable("pw"));
    assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 503);
    assert_eq!(c.state(), SessionState::NativeWakeReady(id.clone()));
    t.fail_protocol(Some(NA));
    assert_eq!(c.start_native(Some(&id), None).await.unwrap_err().status, 502);
    assert_eq!((c.state(), a.stops(), a.mode()), (SessionState::NativeWakeReady(id.clone()), 1, None));
    assert!(c.native_snapshot()["error"].is_string());
    t.fail_protocol(None);
    c.start_native(Some(&id), None).await.unwrap();
    let id2 = wake(&c, 1);
    assert_eq!((c.state(), a.stops()), (SessionState::NativeWakeReady(id2.clone()), 2));
    c.start_native(Some(&id2), None).await.unwrap();
    c.handle_inbound(inbound(NA, 8, None, None));
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 3));
}
