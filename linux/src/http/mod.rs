// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Hardened localhost HTTP/1.1 bridge (`127.0.0.1` only).

pub mod auth;
pub mod routes;
pub mod server;

/// Local trait fakes so HTTP bridge tests run without BlueZ or PipeWire.
#[cfg(test)]
pub(crate) mod test_support {
    use crate::protocol::codec::decode_data_frame;
    use crate::types::*;
    use async_trait::async_trait;
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::sync::{broadcast, Semaphore};

    pub(crate) struct TestTransport {
        pub tx: broadcast::Sender<InboundEvent>,
        ready: AtomicBool,
        frames: Mutex<Vec<Vec<u8>>>,
        fail_protocol: Mutex<Option<u8>>,
        fail_after_gate: AtomicBool,
        gate: Mutex<Option<(u8, Arc<Semaphore>)>>,
        pub connects: AtomicU64,
        pub interrupts: AtomicU64,
        pub suspends: AtomicU64,
        pub handoffs: AtomicU64,
        suspended: AtomicBool,
    }

    impl TestTransport {
        pub fn new(ready: bool) -> Arc<Self> {
            Arc::new(Self {
                tx: broadcast::channel(64).0,
                ready: AtomicBool::new(ready),
                frames: Mutex::new(Vec::new()),
                fail_protocol: Mutex::new(None),
                fail_after_gate: AtomicBool::new(false),
                gate: Mutex::new(None),
                connects: AtomicU64::new(0),
                interrupts: AtomicU64::new(0),
                suspends: AtomicU64::new(0),
                handoffs: AtomicU64::new(0),
                suspended: AtomicBool::new(false),
            })
        }
        pub fn set_ready(&self, ready: bool) {
            self.ready.store(ready, Ordering::SeqCst);
        }
        pub fn fail_protocol(&self, proto: Option<u8>) {
            *self.fail_protocol.lock().unwrap() = proto;
        }
        /// Frames of `proto` are recorded, then block until the semaphore gets permits.
        pub fn gate_protocol(&self, proto: u8) -> Arc<Semaphore> {
            let sem = Arc::new(Semaphore::new(0));
            *self.gate.lock().unwrap() = Some((proto, sem.clone()));
            sem
        }
        pub fn clear_gate(&self) {
            *self.gate.lock().unwrap() = None;
        }
        pub fn fail_next_gated(&self) {
            self.fail_after_gate.store(true, Ordering::SeqCst);
        }
        pub fn raw_frames(&self) -> Vec<Vec<u8>> {
            self.frames.lock().unwrap().clone()
        }
        pub fn frames(&self) -> Vec<RemoteMessage> {
            self.raw_frames().iter().map(|f| decode_data_frame(f).expect("valid frame")).collect()
        }
        pub fn clear(&self) {
            self.frames.lock().unwrap().clear();
        }
        pub async fn wait_frame(&self, proto: u8, msg_type: u64) -> RemoteMessage {
            for _ in 0..400 {
                let found = self.frames().into_iter().find(|m| {
                    m.protocol_id == proto && m.message_type == Some(msg_type)
                });
                if let Some(m) = found {
                    return m;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("frame {proto:#x} type {msg_type} never sent");
        }
    }

    #[async_trait]
    impl GlassesTransport for TestTransport {
        async fn connect(&self) -> Result<TransportDiagnostics, BridgeError> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            Ok(self.diagnostics())
        }
        async fn prepare_pairing(&self) -> Result<TransportDiagnostics, BridgeError> {
            Ok(self.diagnostics())
        }
        async fn send_frame(&self, frame: Vec<u8>) -> Result<(), BridgeError> {
            let proto = frame[7];
            if *self.fail_protocol.lock().unwrap() == Some(proto) {
                return Err(BridgeError::new(502, "injected send failure"));
            }
            self.frames.lock().unwrap().push(frame);
            let gate = self.gate.lock().unwrap().clone();
            if let Some((gated, sem)) = gate {
                if gated == proto {
                    sem.acquire().await.unwrap().forget();
                    if self.fail_after_gate.swap(false, Ordering::SeqCst) {
                        return Err(BridgeError::new(502, "injected gated send failure"));
                    }
                }
            }
            Ok(())
        }
        fn subscribe_inbound(&self) -> broadcast::Receiver<InboundEvent> {
            self.tx.subscribe()
        }
        async fn interrupt_data_channel(&self) {
            self.interrupts.fetch_add(1, Ordering::SeqCst);
        }
        async fn suspend_recovery(&self) {
            self.suspends.fetch_add(1, Ordering::SeqCst);
            self.suspended.store(true, Ordering::SeqCst);
        }
        async fn handoff_disconnect(&self) {
            self.handoffs.fetch_add(1, Ordering::SeqCst);
            self.suspended.store(true, Ordering::SeqCst);
            self.ready.store(false, Ordering::SeqCst);
            let _ = self.tx.send(InboundEvent::ConnectionLost {
                reason: "Disconnected for handoff".into(),
            });
        }
        fn diagnostics(&self) -> TransportDiagnostics {
            let ready = self.ready.load(Ordering::SeqCst);
            TransportDiagnostics {
                ble_ready: ready,
                data_channel_ready: ready,
                recovery_suspended: self.suspended.load(Ordering::SeqCst),
                ..TransportDiagnostics::default()
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct TestAudio {
        pub mode: Mutex<Option<AudioMode>>,
        pub owner: Mutex<Option<u64>>,
        pub packets: Mutex<Vec<Vec<u8>>>,
        pub stops: AtomicU64,
        pub fail_start: Mutex<Option<BridgeError>>,
        /// One-shot blocking hook fired right before `push_opus_packet` acquires `owner`
        /// (models a thread paused between `coordinator.lock()` and `audio.push_opus_packet`).
        pub push_barrier: Mutex<Option<(std::sync::mpsc::SyncSender<()>, std::sync::mpsc::Receiver<()>)>>,
    }

    impl TestAudio {
        pub fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
        pub fn mode(&self) -> Option<AudioMode> {
            *self.mode.lock().unwrap()
        }
        pub fn stops(&self) -> u64 {
            self.stops.load(Ordering::SeqCst)
        }
        pub fn packets(&self) -> Vec<Vec<u8>> {
            self.packets.lock().unwrap().clone()
        }
        pub fn clear_packets(&self) {
            self.packets.lock().unwrap().clear();
        }
        /// Pause the next `push_opus_packet` call until the returned sender is signalled.
        pub fn pause_next_push(
            &self,
        ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::SyncSender<()>) {
            let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
            let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
            *self.push_barrier.lock().unwrap() = Some((entered_tx, release_rx));
            (entered_rx, release_tx)
        }
    }

    impl AudioEngine for TestAudio {
        fn start_stream(&self, mode: AudioMode, owner: u64) -> Result<AudioStatus, BridgeError> {
            if let Some(err) = self.fail_start.lock().unwrap().take() {
                return Err(err);
            }
            *self.mode.lock().unwrap() = Some(mode);
            *self.owner.lock().unwrap() = Some(owner);
            Ok(self.status())
        }
        fn push_opus_packet(&self, owner: u64, opus: &[u8]) -> Result<(), BridgeError> {
            if let Some((entered_tx, release_rx)) = self.push_barrier.lock().unwrap().take() {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            }
            let current = *self.owner.lock().unwrap();
            if self.mode().is_none() {
                return Err(BridgeError::conflict("audio stream is not running"));
            }
            if current != Some(owner) {
                return Err(BridgeError::conflict("stale audio stream owner"));
            }
            self.packets.lock().unwrap().push(opus.to_vec());
            Ok(())
        }
        fn stop_stream(&self, expected_owner: Option<u64>) {
            let mut owner = self.owner.lock().unwrap();
            if expected_owner.is_some_and(|expected| *owner != Some(expected)) {
                return;
            }
            self.stops.fetch_add(1, Ordering::SeqCst);
            *owner = None;
            *self.mode.lock().unwrap() = None;
        }
        fn devices(&self) -> Vec<VirtualAudioDeviceInfo> {
            vec![VirtualAudioDeviceInfo {
                uid: "openrayneo.channel1".into(),
                name: "OpenRayneo Glasses Mic".into(),
                input_channels: 1,
                output_channels: 0,
            }]
        }
        fn status(&self) -> AudioStatus {
            let mode = self.mode();
            AudioStatus {
                running: mode.is_some(),
                mode,
                decoded_seconds: self.packets.lock().unwrap().len() as f64 * 0.02,
                ..AudioStatus::default()
            }
        }
    }

    pub(crate) fn inbound(
        proto: u8,
        msg_type: u64,
        json: Option<Value>,
        audio: Option<Vec<u8>>,
    ) -> InboundEvent {
        InboundEvent::RemoteMessage(RemoteMessage {
            is_ack: false,
            protocol_id: proto,
            sequence: 7,
            flags: 1,
            received_at_ms: 1_700_000_000_000,
            raw_payload: Vec::new(),
            version: Some(1),
            message_type: Some(msg_type),
            json,
            audio_data: audio,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::server::{bind_and_serve, ServerHandle};
    use crate::protocol::{PROTO_NATIVE_ASSISTANT as NA, PROTO_PROMPT as PR};
    use super::test_support::{inbound, TestAudio, TestTransport};
    use crate::session::SessionCoordinator;
    use serde_json::{json, Value};
    use std::net::SocketAddr;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    const TOKEN: &str = "test-token-0123456789";

    async fn serve() -> (ServerHandle, Arc<SessionCoordinator>, Arc<TestTransport>, Arc<TestAudio>) {
        let t = TestTransport::new(true);
        let a = TestAudio::new();
        let c = Arc::new(SessionCoordinator::new(t.clone(), a.clone(), Duration::from_millis(1500)));
        let addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let server = bind_and_serve(addr, c.clone(), TOKEN.to_string()).await.unwrap();
        (server, c, t, a)
    }

    async fn raw(addr: SocketAddr, bytes: &[u8]) -> (u16, Value, String) {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.unwrap();
        let text = String::from_utf8(out).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("response head");
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap(), head.to_string())
    }

    fn request(method: &str, path: &str, auth: Option<&str>, body: Option<Value>) -> Vec<u8> {
        let mut text = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:8765\r\n");
        if let Some(token) = auth {
            text.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        text.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        text.into_bytes()
    }

    async fn call(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let (status, json, _) = raw(addr, &request(method, path, Some(TOKEN), body)).await;
        (status, json)
    }

    /// Issues a start request and accepts the glasses `0x17 type=2` for its sid.
    async fn accepted_start(addr: SocketAddr, c: &Arc<SessionCoordinator>, t: &TestTransport, path: &str, body: Value) -> (u16, Value) {
        t.clear();
        let task = tokio::spawn({
            let path = path.to_string();
            async move { call(addr, "POST", &path, Some(body)).await }
        });
        let sid = t.wait_frame(PR, 1).await.json.unwrap()["sid"].clone();
        c.handle_inbound(inbound(PR, 2, Some(json!({"sid": sid, "code": 1})), None));
        task.await.unwrap()
    }

    #[tokio::test]
    async fn host_guard_403_and_bearer_401_over_loopback() {
        let (server, ..) = serve().await;
        let addr = server.addr;
        let evil = b"GET /health HTTP/1.1\r\nHost: attacker.example:8765\r\n\r\n";
        let (status, body, _) = raw(addr, evil).await;
        assert_eq!((status, body), (403, json!({"error": "forbidden host header"})));
        let evil = format!("GET /v1/device HTTP/1.1\r\nHost: evil.com\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
        assert_eq!(raw(addr, evil.as_bytes()).await.0, 403);
        assert_eq!(raw(addr, &request("GET", "/v1/device", None, None)).await.0, 401);
        assert_eq!(raw(addr, &request("GET", "/v1/device", Some("test-token-012345678"), None)).await.0, 401);
        assert_eq!(raw(addr, &request("GET", "/v1/device", Some("wrong"), None)).await.0, 401);
        let no_host = format!("GET /v1/device HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n");
        assert_eq!(raw(addr, no_host.as_bytes()).await.0, 200);
        let (status, body, head) = raw(addr, b"GET /health HTTP/1.1\r\nHost: [::1]:8765\r\n\r\n").await;
        assert_eq!(status, 200);
        assert_eq!(body, json!({"ok": true, "bleReady": true, "rfcommConnected": false, "dataChannelReady": true, "transport": "ble"}));
        assert!(head.contains("Connection: close") && head.contains("Content-Type: application/json"));
        server.shutdown.send(()).unwrap();
        server.task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn body_413_headers_431_chunked_501_and_unknown_404() {
        let (server, ..) = serve().await;
        let addr = server.addr;
        let big = format!("POST /v1/notifications HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1000001\r\n\r\n{}", "a".repeat(4096));
        let (status, body, _) = raw(addr, big.as_bytes()).await;
        assert_eq!((status, body), (413, json!({"error": "request body too large"})));
        let mut headers = b"GET /health HTTP/1.1\r\nX-Pad: ".to_vec();
        headers.extend(std::iter::repeat_n(b'p', 40_000));
        assert_eq!(raw(addr, &headers).await.0, 431);
        let chunked = b"POST /v1/notifications HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert_eq!(raw(addr, chunked).await.0, 501);
        assert_eq!(call(addr, "GET", "/v1/nope", None).await, (404, json!({"error": "route not found"})));
        assert_eq!(call(addr, "DELETE", "/v1/device", None).await.0, 404);
        let bad_json = format!("POST /v1/notifications HTTP/1.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Length: 3\r\n\r\n{{x}}");
        assert_eq!(raw(addr, bad_json.as_bytes()).await.0, 400);
    }

    #[tokio::test]
    async fn sixteen_connection_slots_then_503_and_recovery() {
        let (server, ..) = serve().await;
        let addr = server.addr;
        let mut held = Vec::new();
        for _ in 0..16 {
            held.push(TcpStream::connect(addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (status, body, _) = raw(addr, b"GET /health HTTP/1.1\r\n\r\n").await;
        assert_eq!((status, body), (503, json!({"error": "server busy"})));
        drop(held);
        let mut recovered = false;
        for _ in 0..100 {
            if raw(addr, b"GET /health HTTP/1.1\r\n\r\n").await.0 == 200 {
                recovered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(recovered, "slots must be released after clients close");
    }

    #[tokio::test]
    async fn excess_connections_are_bounded_without_drain_and_duplicate_headers_400() {
        let (server, ..) = serve().await;
        let addr = server.addr;

        let dup_host = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: evil.com\r\n\r\n";
        assert_eq!(raw(addr, dup_host).await.0, 400);
        let dup_cl = b"POST /v1/notifications HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(raw(addr, dup_cl).await.0, 400);

        let mut held = Vec::new();
        for _ in 0..16 {
            held.push(TcpStream::connect(addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(80)).await;

        // Rejected 503 closes immediately without a 500ms lingering drain.
        let started = std::time::Instant::now();
        let mut s = TcpStream::connect(addr).await.unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(350), "503 must not linger-drain");
        assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 503 "));

        // Burst exceeding active + reject slots completes promptly with 503 or immediate drop.
        let mut tasks = Vec::new();
        for _ in 0..40 {
            tasks.push(tokio::spawn(async move {
                let Ok(mut stream) = TcpStream::connect(addr).await else {
                    return true;
                };
                let mut buf = Vec::new();
                let res = tokio::time::timeout(Duration::from_secs(1), stream.read_to_end(&mut buf)).await;
                match res {
                    Ok(Ok(_)) => buf.is_empty() || String::from_utf8_lossy(&buf).starts_with("HTTP/1.1 503 "),
                    Ok(Err(_)) => true, // peer dropped socket when reject_slots full
                    Err(_) => false,
                }
            }));
        }
        for t in tasks {
            assert!(t.await.unwrap(), "excess connection must get 503 or prompt close");
        }

        drop(held);
        let mut recovered = false;
        for _ in 0..100 {
            if raw(addr, b"GET /health HTTP/1.1\r\n\r\n").await.0 == 200 {
                recovered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(recovered, "server must recover after excess burst");
    }

    #[tokio::test]
    async fn device_notification_and_disconnected_routes() {
        let (server, c, t, _a) = serve().await;
        let addr = server.addr;
        let (status, device) = call(addr, "GET", "/v1/device", None).await;
        assert_eq!((status, device["dataChannelReady"].clone()), (200, json!(true)));
        for key in ["bleReady", "rfcommConnected", "transport", "connectionGeneration", "recoverySuspended", "ble", "lastError"] {
            assert!(device.get(key).is_some(), "{key}");
        }
        assert_eq!(device["nativeAssistant"]["officialCloudEnabled"], json!(false));
        assert_eq!(call(addr, "POST", "/v1/device/connect", None).await.0, 200);
        assert_eq!(call(addr, "POST", "/v1/device/pairing/prepare", None).await.0, 200);
        let (status, diag) = call(addr, "POST", "/v1/device/recover-data-channel", None).await;
        assert_eq!((status, diag["ble"]["phase"].clone()), (202, json!("idle")));
        assert_eq!(call(addr, "POST", "/v1/device/recovery/suspend", None).await.0, 200);
        // suspend_recovery does NOT drop the active link; handoff suspends AND disconnects.
        assert_eq!(call(addr, "GET", "/v1/device", None).await.1["dataChannelReady"], json!(true));
        let (status, handoff_diag) = call(addr, "POST", "/v1/device/handoff", None).await;
        assert_eq!(
            (status, handoff_diag["dataChannelReady"].clone(), handoff_diag["recoverySuspended"].clone()),
            (200, json!(false), json!(true))
        );
        t.set_ready(true);
        let counts = (
            t.connects.load(Ordering::SeqCst),
            t.interrupts.load(Ordering::SeqCst),
            t.suspends.load(Ordering::SeqCst),
            t.handoffs.load(Ordering::SeqCst),
        );
        assert_eq!(counts, (1, 1, 1, 1));
        assert_eq!(call(addr, "POST", "/v1/notifications", Some(json!({"title": "x"}))).await.0, 400);
        assert_eq!(call(addr, "POST", "/v1/notifications", Some(json!({"title": 1, "body": "b"}))).await.0, 400);
        let note = json!({"title": "Build", "body": "done", "appName": "CI", "subtitle": "s"});
        assert_eq!(call(addr, "POST", "/v1/notifications", Some(note)).await, (202, json!({"ok": true, "sent": "notification"})));
        let sent = t.frames().pop().unwrap().json.unwrap();
        assert_eq!((sent["appName"].clone(), sent["content"].clone()), (json!("CI"), json!("done")));
        c.handle_inbound(inbound(NA, 1, Some(json!({"rc": 1})), None));
        let id = c.native_snapshot()["wakeID"].clone();
        t.set_ready(false);
        assert_eq!(call(addr, "POST", "/v1/notifications", Some(json!({"title": "a", "body": "b"}))).await.0, 503);
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/start", Some(json!({}))).await.0, 503);
        assert_eq!(call(addr, "POST", "/v1/prompts/start", Some(json!({"microphone_enabled": true}))).await.0, 503);
        assert_eq!(call(addr, "POST", "/v1/assistant/native/start", Some(json!({"wakeID": id}))).await.0, 503);
        let (status, health, _) = raw(addr, b"GET /health HTTP/1.1\r\n\r\n").await;
        assert_eq!((status, health["dataChannelReady"].clone()), (200, json!(false)));
    }

    #[tokio::test]
    async fn virtual_mic_and_prompt_routes_follow_contract() {
        let (server, c, t, a) = serve().await;
        let addr = server.addr;
        let (status, devices) = call(addr, "GET", "/v1/virtual-mic/devices", None).await;
        assert_eq!((status, devices["devices"][0]["inputChannels"].clone()), (200, json!(1)));
        assert_eq!(devices["devices"][0]["outputChannels"], json!(0));
        let (status, vm) = call(addr, "GET", "/v1/virtual-mic", None).await;
        assert_eq!((status, vm["running"].clone(), vm["audioState"].clone()), (200, json!(false), json!("stopped")));
        for key in ["source", "engine", "stopping", "sid", "audioPackets", "decodedSeconds", "decodeErrors", "audioRMS", "recording", "virtualMicrophone", "virtualMicrophones", "error"] {
            assert!(vm.get(key).is_some(), "{key}");
        }
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/start?duration=5", None).await.0, 400);
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/start", Some(json!({"duration": "x"}))).await.0, 400);
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/start", Some(json!({"sid": "   "}))).await.0, 400);
        let (status, vm) = accepted_start(addr, &c, &t, "/v1/virtual-mic/start", json!({"language": "ja-JP", "sid": "client-sid-1"})).await;
        assert_eq!((status, vm["running"].clone(), vm["engine"].clone(), vm["sid"].clone()), (200, json!(true), json!("virtual-microphone"), json!("client-sid-1")));
        assert_eq!(t.wait_frame(PR, 1).await.json.unwrap()["settings"]["target_language"], "ja-JP");
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/start", Some(json!({}))).await.0, 409);
        assert_eq!(call(addr, "POST", "/v1/prompts/start", Some(json!({"microphone_enabled": true}))).await.0, 409);
        // Stale/mismatched sid on stop is rejected with 409 without stopping the active session.
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/stop", Some(json!({"sid": "wrong-sid"}))).await.0, 409);
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/stop", Some(json!({"sid": ""}))).await.0, 400);
        assert_eq!(call(addr, "GET", "/v1/virtual-mic", None).await.1["running"], json!(true));
        let (status, vm) = call(addr, "POST", "/v1/virtual-mic/stop", Some(json!({"sid": "client-sid-1"}))).await;
        assert_eq!((status, vm["running"].clone(), vm["sid"].clone()), (200, json!(false), Value::Null));
        // Stale sid once idle is rejected with 409; legacy unscoped stop stays idempotent 200.
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/stop", Some(json!({"sid": "client-sid-1"}))).await.0, 409);
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/stop", None).await.0, 200);
        assert_eq!(call(addr, "POST", "/v1/prompts/start", Some(json!({}))).await.0, 400);
        assert_eq!(call(addr, "POST", "/v1/prompts/start", Some(json!({"microphone_enabled": "yes"}))).await.0, 400);
        let (status, vm) = accepted_start(addr, &c, &t, "/v1/prompts/start", json!({"microphone_enabled": true, "duration": 60})).await;
        assert_eq!((status, vm["accepted"].clone(), vm["running"].clone()), (200, json!(true), json!(true)));
        let prompt_sid = vm["sid"].as_str().unwrap().to_string();
        assert_eq!(call(addr, "POST", "/v1/prompts/stop", Some(json!({"sid": "stale-prompt"}))).await.0, 409);
        let (status, vm) = call(addr, "POST", "/v1/prompts/stop", Some(json!({"sid": prompt_sid}))).await;
        assert_eq!((status, vm["running"].clone()), (200, json!(false)));
        assert_eq!(a.stops(), 2);
    }

    #[tokio::test]
    async fn virtual_mic_route_timeout_returns_504() {
        let t = TestTransport::new(true);
        let c = Arc::new(SessionCoordinator::new(t.clone(), TestAudio::new(), Duration::from_millis(50)));
        let server = bind_and_serve("127.0.0.1:0".parse().unwrap(), c, TOKEN.into()).await.unwrap();
        let (status, body) = call(server.addr, "POST", "/v1/virtual-mic/start", Some(json!({}))).await;
        assert_eq!(status, 504);
        assert!(body["error"].is_string());
        t.wait_frame(PR, 3).await;
    }

    #[tokio::test]
    async fn native_assistant_routes_follow_contract() {
        let (server, c, t, a) = serve().await;
        let addr = server.addr;
        let (status, snap) = call(addr, "GET", "/v1/assistant/native", None).await;
        assert_eq!((status, snap["active"].clone(), snap["officialCloudEnabled"].clone()), (200, json!(false), json!(false)));
        for key in ["capturing", "wakeID", "wake", "captureID", "audioPackets", "audioBytes", "decodedSeconds", "error", "events", "sequence"] {
            assert!(snap.get(key).is_some(), "{key}");
        }
        assert_eq!(call(addr, "POST", "/v1/assistant/native/start", Some(json!({"wakeID": "x"}))).await.0, 409);
        c.handle_inbound(inbound(NA, 1, Some(json!({"rc": 2, "linkType": 1})), None));
        let (_, snap) = call(addr, "GET", "/v1/assistant/native", None).await;
        let id = snap["wakeID"].as_str().unwrap().to_string();
        assert_eq!((snap["sequence"].clone(), snap["events"][0]["kind"].clone()), (json!(1), json!("wake")));
        assert_eq!(call(addr, "POST", "/v1/assistant/native/start", Some(json!({"wakeID": id, "duration": 5}))).await.0, 400);
        let path = format!("/v1/assistant/native/start?wakeID={id}&duration=30");
        let (status, snap) = call(addr, "POST", &path, None).await;
        assert_eq!((status, snap["capturing"].clone(), snap["captureID"].clone()), (200, json!(true), json!(id)));
        assert_eq!(a.mode(), Some(crate::types::AudioMode::Mono48k));
        assert_eq!(call(addr, "POST", "/v1/virtual-mic/start", Some(json!({}))).await.0, 409);
        assert_eq!(call(addr, "POST", "/v1/assistant/native/start", Some(json!({"wakeID": id}))).await.0, 409);
        c.handle_inbound(inbound(NA, 3, None, Some(vec![1, 2, 3])));
        assert_eq!(call(addr, "POST", "/v1/assistant/native/stop", Some(json!({"wakeID": "stale"}))).await.0, 409);
        let (status, snap) = call(addr, "POST", "/v1/assistant/native/stop", Some(json!({"wakeID": id}))).await;
        assert_eq!((status, snap["capturing"].clone(), snap["audioPackets"].clone()), (200, json!(false), json!(1)));
        assert_eq!(t.frames().pop().unwrap().json, Some(json!({"rc": 2})));
        assert_eq!(call(addr, "POST", "/v1/assistant/native/stop", Some(json!({}))).await.0, 200);
    }
}
