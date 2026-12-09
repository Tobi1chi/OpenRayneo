// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Opus decode + PipeWire virtual microphone engine.
//!
//! `PipeWireAudioEngine::new` creates the persistent `openrayneo.channel1` (and optional
//! `openrayneo.channel2`) `Audio/Source` nodes immediately. `start_stream` only selects the
//! decoder: `Dual48k` (0x17, 2ch -> Ch1 + Ch2) or `Mono48k` (0x0d, 1ch -> Ch1). Decoded PCM
//! reaches the PipeWire RT callbacks exclusively through lock-free `rtrb` rings.

mod fake;
pub mod opus;
pub mod pipewire_source;
pub mod ring;
mod snapshot;

pub use fake::FakeAudioEngine;

use crate::types::{
    AudioEngine, AudioMode, AudioStatus, BridgeError, PipeWireAudioConfig, VirtualAudioDeviceInfo,
    VirtualMicChannelStatus,
};
use opus::{rms, OpusDecoder48k, OpusLibrary};
use pipewire_source::{spawn_pipewire_sources, OutputFactory, SourceChannel, SourceOutput};
use ring::{audio_ring_pair, AudioRingProducer, SAMPLE_RATE};
use std::sync::{Arc, Mutex, MutexGuard};

pub const CHANNEL1_UID: &str = "openrayneo.channel1";
pub const CHANNEL1_NAME: &str = "OpenRayneo iO Ch1 (Bone Conduction)";
pub const CHANNEL2_UID: &str = "openrayneo.channel2";
pub const CHANNEL2_NAME: &str = "OpenRayneo iO Ch2 (Ambient)";

fn channel_specs(enable_ch2: bool) -> Vec<(&'static str, &'static str)> {
    let mut specs = vec![(CHANNEL1_UID, CHANNEL1_NAME)];
    if enable_ch2 {
        specs.push((CHANNEL2_UID, CHANNEL2_NAME));
    }
    specs
}

fn device_info(specs: &[(&'static str, &'static str)]) -> Vec<VirtualAudioDeviceInfo> {
    specs
        .iter()
        .map(|(uid, name)| VirtualAudioDeviceInfo {
            uid: uid.to_string(),
            name: name.to_string(),
            input_channels: 1,
            output_channels: 0,
        })
        .collect()
}

/// Decode-side half of one virtual microphone channel.
struct ChannelSlot {
    uid: &'static str,
    name: &'static str,
    producer: AudioRingProducer,
    rms: f32,
}

/// Fresh ring pairs: producers stay with the engine, consumers go to the output backend.
fn ring_channels(specs: &[(&'static str, &'static str)]) -> (Vec<ChannelSlot>, Vec<SourceChannel>) {
    specs
        .iter()
        .map(|&(uid, name)| {
            let (producer, consumer) = audio_ring_pair();
            (
                ChannelSlot {
                    uid,
                    name,
                    producer,
                    rms: 0.0,
                },
                SourceChannel {
                    uid,
                    name,
                    consumer,
                },
            )
        })
        .unzip()
}

/// Output backend: live, or down after a failure until the next `start_stream` respawns it.
enum Backend {
    Live(Box<dyn SourceOutput>),
    Down(String),
}

struct EngineState {
    mode: Option<AudioMode>,
    owner: Option<u64>,
    decoder: Option<OpusDecoder48k>,
    audio_packets: u64,
    decoded_frames: u64,
    decode_errors: u64,
    audio_rms: f32,
    channels: Vec<ChannelSlot>,
}

impl EngineState {
    fn clear_rings(&mut self) {
        for slot in &mut self.channels {
            slot.producer.clear();
            slot.rms = 0.0;
        }
        self.audio_rms = 0.0;
    }
}

/// Real engine: libopus decode -> `rtrb` rings -> persistent PipeWire `Audio/Source` nodes.
pub struct PipeWireAudioEngine {
    opus: Arc<OpusLibrary>,
    state: Mutex<EngineState>,
    output: Mutex<Backend>,
    output_factory: OutputFactory,
}

impl PipeWireAudioEngine {
    /// Load libopus and create the persistent PipeWire nodes on a dedicated thread.
    pub fn new(config: PipeWireAudioConfig) -> Result<Self, BridgeError> {
        Self::with_output(
            config,
            Box::new(|channels| {
                Ok(Box::new(spawn_pipewire_sources(channels)?) as Box<dyn SourceOutput>)
            }),
        )
    }

    /// Build the engine around any output backend that takes ownership of the ring consumers.
    /// `factory` is invoked again whenever a failed backend must be respawned.
    pub(crate) fn with_output(
        config: PipeWireAudioConfig,
        factory: OutputFactory,
    ) -> Result<Self, BridgeError> {
        let opus = OpusLibrary::load(config.opus_library_path.as_deref())?;
        let (slots, sources) = ring_channels(&channel_specs(config.enable_ch2));
        let output = factory(sources)?;
        Ok(Self {
            opus,
            state: Mutex::new(EngineState {
                mode: None,
                owner: None,
                decoder: None,
                audio_packets: 0,
                decoded_frames: 0,
                decode_errors: 0,
                audio_rms: 0.0,
                channels: slots,
            }),
            output: Mutex::new(Backend::Live(output)),
            output_factory: factory,
        })
    }

    fn lock(&self) -> MutexGuard<'_, EngineState> {
        self.state.lock().expect("audio engine state lock")
    }

    fn snapshot(&self, st: &EngineState, backend_error: Option<String>) -> AudioStatus {
        let running = st.mode.is_some();
        let channels = st
            .channels
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let stats = slot.producer.stats();
                let routed = i == 0 || st.mode == Some(AudioMode::Dual48k);
                VirtualMicChannelStatus {
                    device_uid: slot.uid.to_string(),
                    device_name: slot.name.to_string(),
                    channel: (i + 1) as u8,
                    sample_rate: SAMPLE_RATE,
                    running: running && routed && backend_error.is_none(),
                    buffered_seconds: stats.buffered_seconds(),
                    dropped_frames: stats.dropped_frames,
                    underrun_frames: stats.underrun_frames,
                    rms: slot.rms,
                    error: backend_error.clone(),
                }
            })
            .collect();
        AudioStatus {
            running,
            mode: st.mode,
            sample_rate: SAMPLE_RATE,
            audio_packets: st.audio_packets,
            decoded_seconds: st.decoded_frames as f64 / SAMPLE_RATE as f64,
            decode_errors: st.decode_errors,
            audio_rms: st.audio_rms,
            channels,
            error: backend_error,
        }
    }

    fn backend_error(&self) -> Option<String> {
        match &*self.output.lock().expect("audio output lock") {
            Backend::Live(output) => output.error(),
            Backend::Down(err) => Some(err.clone()),
        }
    }

    /// Respawn the PipeWire backend with fresh rings if it failed (e.g. the daemon restarted).
    /// A failed respawn leaves the backend down, so the next call retries.
    fn ensure_output(&self) -> Result<(), BridgeError> {
        let mut backend = self.output.lock().expect("audio output lock");
        let failure = match &*backend {
            Backend::Live(output) => match output.error() {
                None => return Ok(()),
                Some(err) => err,
            },
            Backend::Down(err) => err.clone(),
        };
        // Drop the dead output (quits and joins its loop thread) before registering new nodes.
        *backend = Backend::Down(failure);
        let specs: Vec<_> = self
            .lock()
            .channels
            .iter()
            .map(|s| (s.uid, s.name))
            .collect();
        let (slots, sources) = ring_channels(&specs);
        match (self.output_factory)(sources) {
            Ok(output) => {
                self.lock().channels = slots;
                *backend = Backend::Live(output);
                Ok(())
            }
            Err(err) => {
                *backend = Backend::Down(err.message.clone());
                Err(BridgeError::service_unavailable(err.message))
            }
        }
    }
}

impl AudioEngine for PipeWireAudioEngine {
    fn start_stream(&self, mode: AudioMode, owner: u64) -> Result<AudioStatus, BridgeError> {
        self.ensure_output()?;
        let channels = match mode {
            AudioMode::Dual48k => 2,
            AudioMode::Mono48k => 1,
        };
        let decoder = OpusDecoder48k::new(self.opus.clone(), channels)?;
        let mut st = self.lock();
        st.clear_rings();
        st.mode = Some(mode);
        st.owner = Some(owner);
        st.decoder = Some(decoder);
        st.audio_packets = 0;
        st.decoded_frames = 0;
        st.decode_errors = 0;
        Ok(self.snapshot(&st, None))
    }

    fn push_opus_packet(&self, owner: u64, opus: &[u8]) -> Result<(), BridgeError> {
        let mut guard = self.lock();
        let st = &mut *guard;
        let (Some(mode), Some(decoder)) = (st.mode, st.decoder.as_mut()) else {
            return Err(BridgeError::conflict("audio stream is not running"));
        };
        if st.owner != Some(owner) {
            return Err(BridgeError::conflict("stale audio stream owner"));
        }
        let pcm = match decoder.decode_deinterleaved_f32(opus) {
            Ok(pcm) => pcm,
            Err(err) => {
                st.decode_errors += 1;
                return Err(err);
            }
        };
        let routes = match mode {
            AudioMode::Dual48k => pcm.len().min(st.channels.len()),
            AudioMode::Mono48k => 1,
        };
        for (slot, samples) in st.channels.iter_mut().zip(pcm.iter()).take(routes) {
            slot.producer.push(samples);
            slot.rms = rms(samples);
        }
        st.audio_rms = rms(&pcm[0]);
        st.audio_packets += 1;
        st.decoded_frames += pcm[0].len() as u64;
        Ok(())
    }

    fn stop_stream(&self, expected_owner: Option<u64>) {
        let mut st = self.lock();
        if expected_owner.is_some_and(|owner| st.owner != Some(owner)) {
            return;
        }
        st.mode = None;
        st.owner = None;
        st.decoder = None;
        st.clear_rings();
    }

    fn devices(&self) -> Vec<VirtualAudioDeviceInfo> {
        let st = self.lock();
        let specs: Vec<_> = st.channels.iter().map(|s| (s.uid, s.name)).collect();
        device_info(&specs)
    }

    fn status(&self) -> AudioStatus {
        let backend_error = self.backend_error();
        let st = self.lock();
        self.snapshot(&st, backend_error)
    }
}

#[cfg(test)]
mod tests {
    use super::opus::test_encoder::{sine_frame, TestOpusEncoder, FRAME};
    use super::pipewire_source::capture::{factory, render_bytes, CaptureFaults, CapturedChannels};
    use super::*;

    fn engine(enable_ch2: bool) -> (PipeWireAudioEngine, CapturedChannels, CaptureFaults) {
        let sink: CapturedChannels = Arc::new(Mutex::new(Vec::new()));
        let faults = CaptureFaults::default();
        let config = PipeWireAudioConfig {
            enable_ch2,
            opus_library_path: None,
        };
        let engine =
            PipeWireAudioEngine::with_output(config, factory(sink.clone(), faults.clone()))
                .expect("engine");
        (engine, sink, faults)
    }

    #[test]
    fn engine_pipeline_dual48k_routes_ch1_ch2_and_updates_status() {
        let (engine, sink, _) = engine(true);
        let devices = engine.devices();
        assert_eq!(devices.len(), 2);
        assert_eq!(
            (devices[0].uid.as_str(), devices[0].name.as_str()),
            (CHANNEL1_UID, CHANNEL1_NAME)
        );
        assert_eq!(
            (devices[1].uid.as_str(), devices[1].name.as_str()),
            (CHANNEL2_UID, CHANNEL2_NAME)
        );
        assert_eq!(
            sink.lock().unwrap().len(),
            2,
            "nodes exist before start_stream"
        );
        assert!(!engine.status().running);

        let started = engine.start_stream(AudioMode::Dual48k, 1).expect("start");
        assert!(started.running);
        assert_eq!(started.mode, Some(AudioMode::Dual48k));
        assert_eq!(started.channels.len(), 2);

        // Ch1 (bone conduction) carries a tone, Ch2 (ambient) is silent.
        let mut enc = TestOpusEncoder::new(2);
        for i in 0..12 {
            let pkt = enc.encode(&sine_frame(i, &[Some(440.0), None]));
            engine.push_opus_packet(1, &pkt).expect("push");
        }
        let status = engine.status();
        assert_eq!(status.audio_packets, 12);
        assert_eq!(status.decode_errors, 0);
        assert!((status.decoded_seconds - 0.24).abs() < 1e-9);
        assert!(status.audio_rms > 0.25, "audio rms {}", status.audio_rms);
        let (ch1, ch2) = (&status.channels[0], &status.channels[1]);
        assert_eq!((ch1.device_uid.as_str(), ch1.channel), (CHANNEL1_UID, 1));
        assert_eq!((ch2.device_uid.as_str(), ch2.channel), (CHANNEL2_UID, 2));
        assert!(ch1.running && ch2.running);
        assert!((ch1.buffered_seconds - 0.24).abs() < 1e-9);
        assert!((ch2.buffered_seconds - 0.24).abs() < 1e-9);
        assert!(
            ch1.rms > 0.25 && ch2.rms < 0.02,
            "rms {} {}",
            ch1.rms,
            ch2.rms
        );

        let pcm1 = render_bytes(&sink, 0, 12 * FRAME);
        let pcm2 = render_bytes(&sink, 1, 12 * FRAME);
        assert!(rms(&pcm1[6 * FRAME..]) > 0.25);
        assert!(rms(&pcm2[6 * FRAME..]) < 0.02);
        assert_eq!(engine.status().channels[0].buffered_seconds, 0.0);

        // Underrun renders zeros and is counted per channel.
        assert!(render_bytes(&sink, 0, 480).iter().all(|s| *s == 0.0));
        assert_eq!(engine.status().channels[0].underrun_frames, 480);

        // Undecodable packet: counted, surfaced as 400, stream keeps running.
        assert_eq!(
            engine.push_opus_packet(1, &[0x03, 0x00]).unwrap_err().status,
            400
        );
        let status = engine.status();
        assert_eq!((status.decode_errors, status.audio_packets), (1, 12));
        assert!(status.running);

        // A 0.5 s burst is capped at 250 ms per channel, dropping the oldest audio.
        for i in 0..25 {
            engine
                .push_opus_packet(1, &enc.encode(&sine_frame(i, &[Some(440.0), None])))
                .unwrap();
        }
        let ch1 = &engine.status().channels[0];
        assert!((ch1.buffered_seconds - 0.25).abs() < 1e-9);
        assert_eq!(ch1.dropped_frames, (25 * FRAME - 12_000) as u64);
    }

    #[test]
    fn engine_pipeline_mono48k_routes_ch1_and_stop_clears() {
        let (engine, sink, _) = engine(true);
        engine.start_stream(AudioMode::Mono48k, 1).expect("start");
        let mut enc = TestOpusEncoder::new(1);
        for i in 0..10 {
            engine
                .push_opus_packet(1, &enc.encode(&sine_frame(i, &[Some(440.0)])))
                .expect("push");
        }
        let status = engine.status();
        assert_eq!(status.mode, Some(AudioMode::Mono48k));
        assert_eq!(status.audio_packets, 10);
        assert!((status.decoded_seconds - 0.2).abs() < 1e-9);
        assert!(status.channels[0].running && !status.channels[1].running);
        assert!((status.channels[0].buffered_seconds - 0.2).abs() < 1e-9);
        assert_eq!(status.channels[1].buffered_seconds, 0.0);

        let pcm1 = render_bytes(&sink, 0, 5 * FRAME);
        assert!(rms(&pcm1[3 * FRAME..]) > 0.25);
        assert!(render_bytes(&sink, 1, FRAME).iter().all(|s| *s == 0.0));

        // Stale owner stop is ignored while owner 1 is active.
        engine.stop_stream(Some(99));
        assert!(engine.status().running);

        engine.stop_stream(Some(1));
        let stopped = engine.status();
        assert!(!stopped.running);
        assert_eq!(stopped.mode, None);
        assert!(stopped
            .channels
            .iter()
            .all(|c| !c.running && c.buffered_seconds == 0.0));
        assert!(render_bytes(&sink, 0, FRAME).iter().all(|s| *s == 0.0));
        assert_eq!(
            engine
                .push_opus_packet(1, &enc.encode(&sine_frame(0, &[Some(440.0)])))
                .unwrap_err()
                .status,
            409
        );
        engine.stop_stream(None);

        // Restart with owner 2 resets counters and rejects stale owner 1 packets without decoding.
        let restarted = engine.start_stream(AudioMode::Dual48k, 2).unwrap();
        assert_eq!((restarted.audio_packets, restarted.decode_errors), (0, 0));
        assert_eq!(restarted.decoded_seconds, 0.0);
        assert_eq!(
            engine
                .push_opus_packet(1, &enc.encode(&sine_frame(0, &[Some(440.0)])))
                .unwrap_err()
                .status,
            409
        );
        let after_stale = engine.status();
        assert_eq!((after_stale.audio_packets, after_stale.decode_errors), (0, 0));
        assert_eq!(after_stale.channels[0].buffered_seconds, 0.0);
    }

    #[test]
    fn engine_ch2_disabled_exposes_single_node() {
        let (engine, sink, _) = engine(false);
        assert_eq!(engine.devices().len(), 1);
        assert_eq!(sink.lock().unwrap().len(), 1);
        assert_eq!(
            engine
                .push_opus_packet(1, &[0xF8, 0xFF, 0xFE])
                .unwrap_err()
                .status,
            409
        );
        engine.start_stream(AudioMode::Dual48k, 1).unwrap();
        let mut enc = TestOpusEncoder::new(2);
        engine
            .push_opus_packet(1, &enc.encode(&sine_frame(0, &[Some(440.0), Some(880.0)])))
            .unwrap();
        let status = engine.status();
        assert_eq!(status.channels.len(), 1);
        assert_eq!(status.channels[0].device_name, CHANNEL1_NAME);
        assert!((status.channels[0].buffered_seconds - 0.02).abs() < 1e-9);
    }

    #[test]
    fn engine_recovers_after_pipewire_core_error() {
        let (engine, sink, faults) = engine(true);
        engine.start_stream(AudioMode::Mono48k, 1).expect("start");
        let mut enc = TestOpusEncoder::new(1);
        let push = |owner: u64, n: u64| {
            let mut enc = TestOpusEncoder::new(1);
            for i in 0..n {
                engine
                    .push_opus_packet(owner, &enc.encode(&sine_frame(i as usize, &[Some(440.0)])))
                    .expect("push");
            }
        };
        let _ = &mut enc;
        push(1, 5);

        // PipeWire daemon restarts: the core-error callback fires on the live output.
        faults.lock().unwrap().core_error = Some("PipeWire core error id=0 res=-32".into());
        let status = engine.status();
        assert!(status.error.is_some());
        assert!(status.channels.iter().all(|c| !c.running));
        engine.stop_stream(Some(1));

        let counts = || {
            let f = faults.lock().unwrap();
            (f.spawns, f.drops)
        };
        // PipeWire still down: dead output was torn down, start returns 503, and backend stays retryable.
        faults.lock().unwrap().fail_next_spawn = Some("connect to PipeWire daemon: refused".into());
        let err = engine.start_stream(AudioMode::Mono48k, 2).unwrap_err();
        assert_eq!(err.status, 503);
        assert!(engine.status().error.unwrap().contains("refused"));
        assert_eq!(counts(), (1, 1));

        // PipeWire is back: start rebuilds rings and nodes, and audio reaches the new consumers.
        let started = engine
            .start_stream(AudioMode::Mono48k, 3)
            .expect("recovered start");
        assert!(started.running && started.error.is_none());
        assert_eq!(counts(), (2, 1));
        assert_eq!(sink.lock().unwrap().len(), 2);
        push(3, 10);
        let status = engine.status();
        assert!(status.error.is_none() && status.channels[0].running);
        assert!((status.channels[0].buffered_seconds - 0.2).abs() < 1e-9);
        let pcm = render_bytes(&sink, 0, 10 * FRAME);
        assert!(rms(&pcm[5 * FRAME..]) > 0.25);
        assert_eq!(engine.status().channels[0].buffered_seconds, 0.0);

        // A healthy backend is not respawned by later starts.
        engine.stop_stream(Some(3));
        engine.start_stream(AudioMode::Dual48k, 4).expect("restart");
        assert_eq!(faults.lock().unwrap().spawns, 2);
    }
}
