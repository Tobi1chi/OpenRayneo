// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! In-memory [`FakeTransport`] used by session, HTTP and integration tests.

use super::{mark_lost, mark_ready, INBOUND_CAPACITY};
use crate::types::{
    BleDiagnostics, BridgeError, GlassesTransport, InboundEvent, RemoteMessage,
    TransportDiagnostics,
};
use async_trait::async_trait;
use std::sync::Mutex;
use tokio::sync::broadcast;

#[derive(Default)]
struct FakeState {
    diag: TransportDiagnostics,
    fail_connect: Option<BridgeError>,
    sent: Vec<Vec<u8>>,
}

/// In-memory `GlassesTransport` with fault injection and frame capture.
pub struct FakeTransport {
    tx: broadcast::Sender<InboundEvent>,
    state: Mutex<FakeState>,
}

impl Default for FakeTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeTransport {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(INBOUND_CAPACITY);
        Self {
            tx,
            state: Mutex::new(FakeState::default()),
        }
    }

    /// Forces readiness; `true` behaves like a successful connect.
    pub fn set_connected(&self, ready: bool) {
        let mut state = self.state.lock().unwrap();
        if ready {
            mark_ready(&mut state.diag, BleDiagnostics::default());
        } else {
            mark_lost(&mut state.diag, "disconnected");
            state.diag.last_error = None;
        }
    }

    pub fn set_fail_connect(&self, err: Option<BridgeError>) {
        self.state.lock().unwrap().fail_connect = err;
    }

    pub fn emit_inbound(&self, msg: RemoteMessage) {
        let _ = self.tx.send(InboundEvent::RemoteMessage(msg));
    }

    /// Resets readiness and broadcasts `ConnectionLost`, like a BLE drop.
    pub fn emit_connection_lost(&self, reason: impl Into<String>) {
        let reason = reason.into();
        mark_lost(&mut self.state.lock().unwrap().diag, &reason);
        let _ = self.tx.send(InboundEvent::ConnectionLost { reason });
    }

    pub fn sent_frames(&self) -> Vec<Vec<u8>> {
        self.state.lock().unwrap().sent.clone()
    }

    pub fn clear_sent_frames(&self) {
        self.state.lock().unwrap().sent.clear();
    }
}

#[async_trait]
impl GlassesTransport for FakeTransport {
    async fn connect(&self) -> Result<TransportDiagnostics, BridgeError> {
        let mut state = self.state.lock().unwrap();
        if let Some(err) = state.fail_connect.clone() {
            state.diag.last_error = Some(err.message.clone());
            return Err(err);
        }
        state.diag.recovery_suspended = false;
        if !state.diag.data_channel_ready {
            mark_ready(&mut state.diag, BleDiagnostics::default());
        }
        Ok(state.diag.clone())
    }

    async fn prepare_pairing(&self) -> Result<TransportDiagnostics, BridgeError> {
        let mut state = self.state.lock().unwrap();
        if let Some(err) = state.fail_connect.clone() {
            return Err(err);
        }
        state.diag.ble.phase = "pairingPrepared".into();
        state.diag.ble.last_sent_pair_value = Some(1);
        Ok(state.diag.clone())
    }

    async fn send_frame(&self, frame: Vec<u8>) -> Result<(), BridgeError> {
        let mut state = self.state.lock().unwrap();
        if !state.diag.data_channel_ready {
            return Err(BridgeError::service_unavailable(
                "BLE data channel is not ready",
            ));
        }
        state.sent.push(frame);
        Ok(())
    }

    fn subscribe_inbound(&self) -> broadcast::Receiver<InboundEvent> {
        self.tx.subscribe()
    }

    async fn interrupt_data_channel(&self) {
        self.emit_connection_lost("Data channel interrupted for recovery");
    }

    async fn suspend_recovery(&self) {
        self.state.lock().unwrap().diag.recovery_suspended = true;
    }

    async fn handoff_disconnect(&self) {
        let was_connected = {
            let mut state = self.state.lock().unwrap();
            state.diag.recovery_suspended = true;
            state.diag.data_channel_ready
        };
        if was_connected {
            self.emit_connection_lost("Disconnected for handoff");
        } else {
            self.state.lock().unwrap().diag.ble.phase = "recoverySuspended".into();
        }
    }

    fn diagnostics(&self) -> TransportDiagnostics {
        self.state.lock().unwrap().diag.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::codec::{build_frame, DATA_MAGIC};
    use crate::transport::tests::next_event;
    use crate::types::TransportKind;

    fn sample_message() -> RemoteMessage {
        crate::protocol::codec::decode_data_frame(
            &build_frame(0x0d, 1, &[0x10, 0x01], DATA_MAGIC, 0).unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn fake_transport_contract_helpers() {
        let fake = FakeTransport::new();
        let mut rx = fake.subscribe_inbound();
        assert!(!fake.diagnostics().data_channel_ready);
        assert_eq!(fake.send_frame(vec![1]).await.unwrap_err().status, 503);

        fake.set_fail_connect(Some(BridgeError::service_unavailable("no glasses")));
        assert_eq!(fake.connect().await.unwrap_err().message, "no glasses");
        assert!(fake.prepare_pairing().await.is_err());
        fake.set_fail_connect(None);
        let d = fake.connect().await.unwrap();
        assert!(d.ble_ready && d.data_channel_ready && d.transport == TransportKind::Ble);
        assert_eq!(d.connection_generation, 1);

        fake.send_frame(vec![1, 2]).await.unwrap();
        fake.send_frame(vec![3]).await.unwrap();
        assert_eq!(fake.sent_frames(), vec![vec![1, 2], vec![3]]);
        fake.clear_sent_frames();
        assert!(fake.sent_frames().is_empty());

        fake.emit_inbound(sample_message());
        assert!(
            matches!(next_event(&mut rx).await, InboundEvent::RemoteMessage(m) if m.protocol_id == 0x0d)
        );
        fake.emit_connection_lost("link dropped");
        match next_event(&mut rx).await {
            InboundEvent::ConnectionLost { reason } => assert_eq!(reason, "link dropped"),
            other => panic!("unexpected {other:?}"),
        }
        let d = fake.diagnostics();
        assert!(!d.ble_ready && !d.data_channel_ready);
        assert_eq!(d.last_error.as_deref(), Some("link dropped"));

        fake.set_connected(true);
        assert_eq!(fake.diagnostics().connection_generation, 2);
        fake.suspend_recovery().await;
        assert!(fake.diagnostics().recovery_suspended);
        fake.interrupt_data_channel().await;
        assert!(matches!(
            next_event(&mut rx).await,
            InboundEvent::ConnectionLost { .. }
        ));
        fake.set_connected(false);
        assert!(!fake.diagnostics().ble_ready);
        assert!(!fake.connect().await.unwrap().recovery_suspended);
    }
}
