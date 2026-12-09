// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

/// Current wall-clock time as Unix epoch milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Unified HTTP-mapped error used across protocol, transport, audio, session, and HTTP layers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeError {
    pub status: u16,
    pub message: String,
}

impl BridgeError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(401, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(403, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::new(408, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(413, message)
    }

    pub fn headers_too_large(message: impl Into<String>) -> Self {
        Self::new(431, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }

    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(503, message)
    }

    pub fn gateway_timeout(message: impl Into<String>) -> Self {
        Self::new(504, message)
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BridgeError({}): {}", self.status, self.message)
    }
}

impl std::error::Error for BridgeError {}

/// Decoded inbound `AA55` business frame or `55AA` transport acknowledgement.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMessage {
    pub is_ack: bool,
    pub protocol_id: u8,
    pub sequence: u16,
    pub flags: u8,
    pub received_at_ms: u64,
    pub raw_payload: Vec<u8>,
    pub version: Option<u64>,
    pub message_type: Option<u64>,
    pub json: Option<serde_json::Value>,
    pub audio_data: Option<Vec<u8>>,
}

impl RemoteMessage {
    /// True if the peer requested a transport-level `55AA` acknowledgement (flags bit 0).
    pub fn needs_ack(&self) -> bool {
        !self.is_ack && (self.flags & 1) != 0
    }
}

/// Events broadcast from a `GlassesTransport` to session subscribers.
#[derive(Debug, Clone)]
pub enum InboundEvent {
    RemoteMessage(RemoteMessage),
    ConnectionLost { reason: String },
}

/// Active business transport medium reported by `/health` and `/v1/device`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    Ble,
    Rfcomm,
}

/// Detailed BLE GATT readiness and pairing diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BleDiagnostics {
    pub phase: String,
    pub ready: bool,
    pub ble_address: Option<String>,
    pub classic_address: Option<String>,
    pub identity_source: Option<String>,
    pub reported_bond_state: Option<u8>,
    pub last_sent_pair_value: Option<u8>,
    pub write_chunk_size: usize,
    pub last_received_pairing_command: Option<u8>,
    pub last_error: Option<String>,
}

impl Default for BleDiagnostics {
    fn default() -> Self {
        Self {
            phase: "idle".to_string(),
            ready: false,
            ble_address: None,
            classic_address: None,
            identity_source: None,
            reported_bond_state: None,
            last_sent_pair_value: None,
            write_chunk_size: 20,
            last_received_pairing_command: None,
            last_error: None,
        }
    }
}

/// Aggregate transport diagnostics exposed on `/health` and `/v1/device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransportDiagnostics {
    pub ble_ready: bool,
    pub rfcomm_connected: bool,
    pub data_channel_ready: bool,
    pub transport: TransportKind,
    pub connection_generation: u64,
    pub recovery_suspended: bool,
    pub ble: BleDiagnostics,
    pub last_error: Option<String>,
}

impl Default for TransportDiagnostics {
    fn default() -> Self {
        Self {
            ble_ready: false,
            rfcomm_connected: false,
            data_channel_ready: false,
            transport: TransportKind::Ble,
            connection_generation: 0,
            recovery_suspended: false,
            ble: BleDiagnostics::default(),
            last_error: None,
        }
    }
}

/// Configuration for the real BlueZ pure-BLE GATT transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BleTransportConfig {
    pub mac_filter: Option<String>,
    pub adapter_name: Option<String>,
    pub vendor: String,
    pub platform_tag: u8,
    pub pair_value_override: Option<u8>,
    pub connect_timeout_secs: u64,
    pub le_kick_timeout_secs: u64,
}

impl Default for BleTransportConfig {
    fn default() -> Self {
        Self {
            mac_filter: None,
            adapter_name: None,
            vendor: "Linux".to_string(),
            platform_tag: 2,
            pair_value_override: None,
            connect_timeout_secs: 20,
            le_kick_timeout_secs: 8,
        }
    }
}

/// Async transport abstraction implemented by BlueZ pure-BLE GATT transport and `FakeTransport`.
#[async_trait]
pub trait GlassesTransport: Send + Sync {
    async fn connect(&self) -> Result<TransportDiagnostics, BridgeError>;
    async fn prepare_pairing(&self) -> Result<TransportDiagnostics, BridgeError>;
    async fn send_frame(&self, frame: Vec<u8>) -> Result<(), BridgeError>;
    fn subscribe_inbound(&self) -> broadcast::Receiver<InboundEvent>;
    async fn interrupt_data_channel(&self);
    async fn suspend_recovery(&self);
    /// Suspends background recovery and releases any active BLE link for host handoff.
    async fn handoff_disconnect(&self);
    fn diagnostics(&self) -> TransportDiagnostics;
}

/// Active audio decoding and PipeWire routing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AudioMode {
    /// `0x17` live prompt / virtual mic: 48 kHz 2-channel Opus (Ch1 bone-conduction + Ch2 ambient).
    Dual48k,
    /// `0x0d` native assistant: 48 kHz 1-channel Opus (Ch1).
    Mono48k,
}

/// Configuration for the PipeWire virtual microphone engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeWireAudioConfig {
    pub enable_ch2: bool,
    pub opus_library_path: Option<String>,
}

impl Default for PipeWireAudioConfig {
    fn default() -> Self {
        Self {
            enable_ch2: true,
            opus_library_path: None,
        }
    }
}

/// Virtual microphone node descriptor returned by `GET /v1/virtual-mic/devices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualAudioDeviceInfo {
    pub uid: String,
    pub name: String,
    pub input_channels: u32,
    pub output_channels: u32,
}

/// Per-channel runtime status reported inside `AudioStatus` and `GET /v1/virtual-mic`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualMicChannelStatus {
    #[serde(rename = "deviceUID")]
    pub device_uid: String,
    pub device_name: String,
    pub channel: u8,
    pub sample_rate: u32,
    pub running: bool,
    pub buffered_seconds: f64,
    pub dropped_frames: u64,
    pub underrun_frames: u64,
    pub rms: f32,
    pub error: Option<String>,
}

/// Aggregate status of the Opus decoder and virtual microphone outputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStatus {
    pub running: bool,
    pub mode: Option<AudioMode>,
    pub sample_rate: u32,
    pub audio_packets: u64,
    pub decoded_seconds: f64,
    pub decode_errors: u64,
    pub audio_rms: f32,
    pub channels: Vec<VirtualMicChannelStatus>,
    pub error: Option<String>,
}

impl Default for AudioStatus {
    fn default() -> Self {
        Self {
            running: false,
            mode: None,
            sample_rate: 48_000,
            audio_packets: 0,
            decoded_seconds: 0.0,
            decode_errors: 0,
            audio_rms: 0.0,
            channels: Vec::new(),
            error: None,
        }
    }
}

/// Audio decoding & virtual microphone output engine implemented by `PipeWireAudioEngine` and `FakeAudioEngine`.
pub trait AudioEngine: Send + Sync {
    fn start_stream(&self, mode: AudioMode, owner: u64) -> Result<AudioStatus, BridgeError>;
    fn push_opus_packet(&self, owner: u64, opus: &[u8]) -> Result<(), BridgeError>;
    fn stop_stream(&self, expected_owner: Option<u64>);
    fn devices(&self) -> Vec<VirtualAudioDeviceInfo>;
    fn status(&self) -> AudioStatus;
}
