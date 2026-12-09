// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Deterministic regression tests for session wire ordering, audio-owner
//! epochs, and invalidated-wake cleanup.

use super::tests::{harness, start_vm, wake};
use super::*;
use crate::http::test_support::inbound;
use crate::protocol::{PROTO_NATIVE_ASSISTANT as NA, PROTO_PROMPT as PR};
use crate::types::{AudioMode, InboundEvent};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::oneshot;

#[tokio::test]
async fn concurrent_stop_during_virtual_mic_start_orders_exit_after_start() {
    let (c, t, a) = harness(1000);
    let gate = t.gate_protocol(PR);
    let start = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(None, None, None).await }
    });
    let start_frame = t.wait_frame(PR, 1).await;
    let sid = start_frame.json.unwrap()["sid"].as_str().unwrap().to_string();

    let stop = tokio::spawn({
        let c = c.clone();
        async move { c.stop_virtual_mic(None).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    let mid_frames: Vec<_> = t.frames().into_iter().filter(|m| m.protocol_id == PR).collect();
    assert_eq!(mid_frames.len(), 1, "type=3 must wait until type=1 finishes");
    assert_eq!(mid_frames[0].message_type, Some(1));

    t.clear_gate();
    gate.add_permits(2);
    let start_err = start.await.unwrap().unwrap_err();
    let stop_status = stop.await.unwrap().unwrap();

    assert_eq!(start_err.status, 409);
    assert_eq!((stop_status["running"].clone(), stop_status["sid"].clone()), (json!(false), Value::Null));
    let pr_frames: Vec<_> = t.frames().into_iter().filter(|m| m.protocol_id == PR).collect();
    assert_eq!(pr_frames.len(), 2);
    assert_eq!((pr_frames[0].message_type, pr_frames[1].message_type), (Some(1), Some(3)));
    assert_eq!(pr_frames[1].json.as_ref().unwrap()["sid"], json!(sid));
    assert_eq!((c.state(), a.mode(), a.stops()), (SessionState::Idle, None, 1));
}

#[tokio::test]
async fn virtual_mic_start_cancelled_before_wire_lock_never_sends_type1() {
    let (c, t, a) = harness(1000);
    let wire_guard = c.hold_wire_ops().await;
    let start = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(None, None, None).await }
    });
    for _ in 0..200 {
        if matches!(c.state(), SessionState::VirtualMic(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(matches!(c.state(), SessionState::VirtualMic(_)));
    c.handle_inbound(InboundEvent::ConnectionLost { reason: "dropped".into() });
    drop(wire_guard);

    assert_eq!(start.await.unwrap().unwrap_err().status, 503);
    assert!(t.frames().is_empty(), "cancelled start must not send 0x17 type=1");
    assert_eq!((c.state(), a.mode()), (SessionState::Idle, None));

    // Also exercise stop winning wire_op_lock while a start is reserved (`start_sent == false`).
    let (tx, rx) = oneshot::channel();
    {
        let mut inner = c.lock();
        inner.state = SessionState::VirtualMic("pre-wire-sid".into());
        inner.vm = VirtualMicData {
            sid: Some("pre-wire-sid".into()),
            start_sent: false,
            pending: Some(("pre-wire-sid".into(), tx)),
            ..VirtualMicData::default()
        };
    }
    let st = c.stop_virtual_mic(None).await.unwrap();
    assert_eq!((st["running"].clone(), st["sid"].clone()), (json!(false), Value::Null));
    assert_eq!(rx.await.unwrap().unwrap_err().status, 409);
    assert!(t.frames().is_empty(), "pre-wire stop must not emit stray type=3");
    assert_eq!(c.state(), SessionState::Idle);
}

#[tokio::test]
async fn stale_native_start_failure_never_stops_superseding_capture() {
    let (c, t, a) = harness(1000);
    let id1 = wake(&c, 1);
    let gate = t.gate_protocol(NA);
    let start1 = tokio::spawn({
        let c = c.clone();
        let id1 = id1.clone();
        async move { c.start_native(Some(&id1), Some(10)).await }
    });
    t.wait_frame(NA, 2).await;

    // Superseding Crown wake ends id1's capture locally and opens id2.
    let id2 = wake(&c, 1);
    assert_eq!((c.state(), a.stops()), (SessionState::NativeWakeReady(id2.clone()), 1));

    t.fail_next_gated();
    t.clear_gate();
    let start2 = tokio::spawn({
        let c = c.clone();
        let id2 = id2.clone();
        async move { c.start_native(Some(&id2), Some(60)).await }
    });
    for _ in 0..200 {
        if c.state() == SessionState::NativeCapturing(id2.clone()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(c.state(), SessionState::NativeCapturing(id2.clone()));

    // Unblock stale start1 so its send fails with 502 while id2 takes over.
    gate.add_permits(1);
    assert_eq!(start1.await.unwrap().unwrap_err().status, 502);
    let snap2 = start2.await.unwrap().unwrap();

    assert_eq!((snap2["capturing"].clone(), snap2["captureID"].clone()), (json!(true), json!(id2)));
    assert_eq!(c.state(), SessionState::NativeCapturing(id2.clone()));
    assert_eq!((a.mode(), a.stops()), (Some(AudioMode::Mono48k), 1));
    let rc2_sent = t.frames().into_iter().any(|m| {
        m.protocol_id == NA
            && m.message_type == Some(2)
            && m.json.as_ref().and_then(|j| j.get("rc")) == Some(&json!(2))
    });
    assert!(!rc2_sent, "superseded start1 must not send rc:2 over id2");

    // Stale native auto-stop timer from an earlier round must never stop a newer capture.
    c.stop_native(Some(&id2)).await.unwrap();
    let id3 = wake(&c, 1);
    c.start_native(Some(&id3), Some(10)).await.unwrap();
    let id4 = wake(&c, 1);
    c.start_native(Some(&id4), Some(60)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(c.state(), SessionState::NativeCapturing(id4.clone()));
    assert_eq!(a.mode(), Some(AudioMode::Mono48k));
    assert_eq!(c.native_snapshot()["captureID"], json!(id4));
}

#[tokio::test]
async fn stale_virtual_mic_stop_never_stops_newer_decoder_or_clears_newer_sid() {
    let (c, t, a) = harness(1000);
    let sid1 = start_vm(&c, &t).await;
    let gate = t.gate_protocol(PR);
    let stop1 = tokio::spawn({
        let c = c.clone();
        async move { c.stop_virtual_mic(None).await }
    });
    t.wait_frame(PR, 3).await;
    assert_eq!(c.state(), SessionState::Stopping);

    // Link drops while stop1's exit frame is still in flight; new session reserves sid2.
    c.handle_inbound(InboundEvent::ConnectionLost { reason: "reconnect".into() });
    assert_eq!((c.state(), a.stops()), (SessionState::Idle, 1));
    t.clear();
    t.clear_gate();

    let start2 = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(Some(60), None, None).await }
    });
    for _ in 0..200 {
        if matches!(c.state(), SessionState::VirtualMic(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(matches!(c.state(), SessionState::VirtualMic(_)));

    // Unblock stale stop1; it must NOT clear sid2 or stop sid2's decoder.
    gate.add_permits(1);
    stop1.await.unwrap().unwrap();

    let start2_frame = t.wait_frame(PR, 1).await;
    let sid2 = start2_frame.json.unwrap()["sid"].as_str().unwrap().to_string();
    assert_ne!(sid1, sid2);
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": sid2, "code": 1})), None));
    let st2 = start2.await.unwrap().unwrap();

    assert_eq!((st2["running"].clone(), st2["sid"].clone()), (json!(true), json!(sid2)));
    assert_eq!(c.virtual_mic_status()["sid"], json!(sid2));
    assert_eq!((c.state(), a.mode(), a.stops()), (SessionState::VirtualMic(sid2), Some(AudioMode::Dual48k), 1));

    // Stale virtual-mic auto-stop timer must not stop a superseding virtual-mic session.
    c.stop_virtual_mic(None).await.unwrap();
    t.clear();
    let short_start = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(Some(10), None, None).await }
    });
    let short_sid = t.wait_frame(PR, 1).await.json.unwrap()["sid"].as_str().unwrap().to_string();
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": short_sid, "code": 1})), None));
    short_start.await.unwrap().unwrap();
    c.stop_virtual_mic(None).await.unwrap();
    t.clear();
    let long_sid = start_vm(&c, &t).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(c.state(), SessionState::VirtualMic(long_sid.clone()));
    assert_eq!((a.mode(), c.virtual_mic_status()["sid"].clone()), (Some(AudioMode::Dual48k), json!(long_sid)));
}

#[tokio::test]
async fn virtual_mic_superseding_wake_clears_native_snapshot_and_rejects_next_round() {
    let (c, t, _a) = harness(1000);
    let old_wake = wake(&c, 1);
    let before = c.native_snapshot();
    assert_eq!((before["active"].clone(), before["wakeID"].clone()), (json!(true), json!(old_wake)));
    assert_eq!((before["wake"]["rc"].clone(), before["sequence"].clone()), (json!(1), json!(1)));

    start_vm(&c, &t).await;
    let during = c.native_snapshot();
    assert_eq!(during["active"], json!(false));
    assert_eq!(during["wakeID"], Value::Null);
    assert_eq!(during["wake"], json!({}));

    // `0x0d type=11` during virtual-mic must be ignored.
    c.handle_inbound(inbound(NA, 11, Some(json!({"sid": "r-during"})), None));
    assert_eq!(c.native_snapshot()["sequence"], json!(1));

    c.stop_virtual_mic(None).await.unwrap();
    assert_eq!(c.state(), SessionState::Idle);
    let after = c.native_snapshot();
    assert_eq!(after["active"], json!(false));
    assert_eq!(after["wakeID"], Value::Null);
    assert_eq!(after["wake"], json!({}));

    // `0x0d type=11` after virtual-mic must NOT resurrect the invalidated wake.
    c.handle_inbound(inbound(NA, 11, Some(json!({"sid": "r-after"})), None));
    assert_eq!(c.state(), SessionState::Idle);
    let after_nr = c.native_snapshot();
    assert_eq!((after_nr["active"].clone(), after_nr["wakeID"].clone()), (json!(false), Value::Null));
    assert_eq!(after_nr["sequence"], json!(1));
    assert_eq!(c.start_native(Some(&old_wake), None).await.unwrap_err().status, 409);

    // A fresh Crown wake after virtual-mic stops still works normally.
    let fresh = wake(&c, 1);
    assert_eq!(c.state(), SessionState::NativeWakeReady(fresh.clone()));
    c.start_native(Some(&fresh), None).await.unwrap();
}

#[tokio::test]
async fn accept_right_before_stop_never_wedges_in_stopping() {
    let (c, t, a) = harness(1000);
    let start = tokio::spawn({
        let c = c.clone();
        async move { c.start_virtual_mic(None, None, None).await }
    });
    let sid = t.wait_frame(PR, 1).await.json.unwrap()["sid"].as_str().unwrap().to_string();

    // Gate the outbound exit frame so stop sits in `Stopping` while the accepted start wakes up.
    let exit_gate = t.gate_protocol(PR);
    c.handle_inbound(inbound(PR, 2, Some(json!({"sid": sid, "code": 1})), None));
    let stop = tokio::spawn({
        let c = c.clone();
        async move { c.stop_virtual_mic(None).await }
    });
    t.wait_frame(PR, 3).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    t.clear_gate();
    exit_gate.add_permits(2);

    let _ = start.await.unwrap();
    let st = stop.await.unwrap().unwrap();
    assert_eq!(c.state(), SessionState::Idle, "bridge must never wedge in Stopping");
    assert_eq!((st["running"].clone(), st["sid"].clone()), (json!(false), Value::Null));
    assert_eq!(a.mode(), None);

    // Subsequent start must succeed cleanly without 409 conflict.
    t.clear();
    let next_sid = start_vm(&c, &t).await;
    assert_eq!(c.state(), SessionState::VirtualMic(next_sid));
}

#[tokio::test]
async fn delayed_audio_packet_across_stop_start_never_enters_new_session() {
    let (c, t, a) = harness(1000);
    let sid1 = start_vm(&c, &t).await;

    // Pause a sid1 audio packet right between releasing coordinator lock and pushing into AudioEngine.
    let (entered_rx, release_tx) = a.pause_next_push();
    let delayed_vm = std::thread::spawn({
        let c = c.clone();
        let sid1 = sid1.clone();
        move || {
            c.handle_inbound(inbound(
                PR,
                4,
                Some(json!({"sid": sid1})),
                Some(vec![0x11, 0x22]),
            ));
        }
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).expect("packet reached push");

    // While sid1's packet is parked, stop sid1 and start sid2.
    c.stop_virtual_mic(Some(&sid1)).await.unwrap();
    t.clear();
    a.clear_packets();
    let sid2 = start_vm(&c, &t).await;
    assert_ne!(sid1, sid2);

    // Unblock sid1's delayed packet: stale owner epoch must reject it cleanly.
    release_tx.send(()).unwrap();
    delayed_vm.join().unwrap();
    assert!(a.packets().is_empty(), "delayed sid1 packet must not enter sid2 decoder");
    assert_eq!(c.virtual_mic_status()["audioPackets"], json!(0));

    // A late sid1 packet arriving after sid2 started is also rejected by sid check.
    c.handle_inbound(inbound(PR, 4, Some(json!({"sid": sid1})), Some(vec![0x33])));
    assert!(a.packets().is_empty());

    // Valid sid2 packet still flows normally.
    c.handle_inbound(inbound(PR, 4, Some(json!({"sid": sid2})), Some(vec![0x44])));
    assert_eq!(a.packets(), vec![vec![0x44]]);
    assert_eq!(c.virtual_mic_status()["audioPackets"], json!(1));

    // Same cross-session race for 0x0d native audio -> new 0x17 virtual mic.
    c.stop_virtual_mic(Some(&sid2)).await.unwrap();
    t.clear();
    a.clear_packets();
    let w1 = wake(&c, 1);
    c.start_native(Some(&w1), Some(60)).await.unwrap();
    let (entered_rx, release_tx) = a.pause_next_push();
    let delayed_native = std::thread::spawn({
        let c = c.clone();
        move || {
            c.handle_inbound(inbound(NA, 3, None, Some(vec![0x55, 0x66])));
        }
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).expect("native packet reached push");

    c.stop_native(Some(&w1)).await.unwrap();
    t.clear();
    a.clear_packets();
    let sid3 = start_vm(&c, &t).await;

    release_tx.send(()).unwrap();
    delayed_native.join().unwrap();
    assert!(a.packets().is_empty(), "delayed native packet must not enter virtual-mic decoder");
    assert_eq!(c.virtual_mic_status()["audioPackets"], json!(0));
    assert_eq!(c.state(), SessionState::VirtualMic(sid3));
}
