// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! In-memory `AudioEngine` for session/HTTP/integration tests (no libopus, no PipeWire).

use super::{channel_specs, device_info};
use crate::types::{AudioEngine, AudioMode, AudioStatus, BridgeError, VirtualAudioDeviceInfo};
use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
struct FakeState {
    fail_next_start: Option<BridgeError>,
    packets: Vec<Vec<u8>>,
    mode: Option<AudioMode>,
    owner: Option<u64>,
    stop_count: u64,
}

/// In-memory `AudioEngine` for session/HTTP/integration tests (no libopus, no PipeWire).
#[derive(Default)]
pub struct FakeAudioEngine {
    state: Mutex<FakeState>,
}

impl FakeAudioEngine {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().expect("fake audio state lock")
    }

    /// Make the next `start_stream` call fail with `err` (one-shot); `None` disarms.
    pub fn set_fail_next_start(&self, err: Option<BridgeError>) {
        self.lock().fail_next_start = err;
    }

    /// Packets accepted by `push_opus_packet` while a stream was active.
    pub fn pushed_packets(&self) -> Vec<Vec<u8>> {
        self.lock().packets.clone()
    }

    pub fn active_mode(&self) -> Option<AudioMode> {
        self.lock().mode
    }

    /// Number of `stop_stream` calls (including idempotent ones).
    pub fn stop_count(&self) -> u64 {
        self.lock().stop_count
    }

    fn snapshot(st: &FakeState) -> AudioStatus {
        AudioStatus {
            running: st.mode.is_some(),
            mode: st.mode,
            audio_packets: st.packets.len() as u64,
            ..AudioStatus::default()
        }
    }
}

impl AudioEngine for FakeAudioEngine {
    fn start_stream(&self, mode: AudioMode, owner: u64) -> Result<AudioStatus, BridgeError> {
        let mut st = self.lock();
        if let Some(err) = st.fail_next_start.take() {
            return Err(err);
        }
        st.mode = Some(mode);
        st.owner = Some(owner);
        Ok(Self::snapshot(&st))
    }

    fn push_opus_packet(&self, owner: u64, opus: &[u8]) -> Result<(), BridgeError> {
        let mut st = self.lock();
        if st.mode.is_none() {
            return Err(BridgeError::conflict("audio stream is not running"));
        }
        if st.owner != Some(owner) {
            return Err(BridgeError::conflict("stale audio stream owner"));
        }
        st.packets.push(opus.to_vec());
        Ok(())
    }

    fn stop_stream(&self, expected_owner: Option<u64>) {
        let mut st = self.lock();
        if expected_owner.is_some_and(|owner| st.owner != Some(owner)) {
            return;
        }
        st.mode = None;
        st.owner = None;
        st.stop_count += 1;
    }

    fn devices(&self) -> Vec<VirtualAudioDeviceInfo> {
        device_info(&channel_specs(true))
    }

    fn status(&self) -> AudioStatus {
        Self::snapshot(&self.lock())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_audio_engine_records_packets_and_fault_injection() {
        let fake = FakeAudioEngine::new();
        assert_eq!(fake.active_mode(), None);
        assert_eq!(fake.devices().len(), 2);
        assert_eq!(fake.push_opus_packet(1, &[1]).unwrap_err().status, 409);

        fake.set_fail_next_start(Some(BridgeError::service_unavailable("no pipewire")));
        assert_eq!(
            fake.start_stream(AudioMode::Dual48k, 1).unwrap_err().status,
            503
        );
        assert_eq!(fake.active_mode(), None);

        let status = fake
            .start_stream(AudioMode::Mono48k, 1)
            .expect("fault is one-shot");
        assert!(status.running);
        assert_eq!(fake.active_mode(), Some(AudioMode::Mono48k));
        fake.push_opus_packet(1, &[1, 2, 3]).unwrap();
        fake.push_opus_packet(1, &[4]).unwrap();
        assert_eq!(fake.push_opus_packet(99, &[9]).unwrap_err().status, 409);
        assert_eq!(fake.pushed_packets(), vec![vec![1, 2, 3], vec![4]]);
        assert_eq!(fake.status().audio_packets, 2);

        fake.stop_stream(Some(99));
        assert_eq!(fake.active_mode(), Some(AudioMode::Mono48k));
        fake.stop_stream(Some(1));
        fake.stop_stream(None);
        assert_eq!(fake.stop_count(), 2);
        assert_eq!(fake.active_mode(), None);
        assert!(!fake.status().running);

        fake.set_fail_next_start(Some(BridgeError::conflict("busy")));
        fake.set_fail_next_start(None);
        assert!(fake.start_stream(AudioMode::Dual48k, 2).is_ok());
    }
}
