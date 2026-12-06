// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Runtime `dlopen` of the system `libopus.so.0` and direct 48 kHz 1ch/2ch float decoding.
//!
//! No custom resampler: both `0x17` (2-channel) and `0x0d` (1-channel) packets are decoded by
//! libopus straight to 48,000 Hz, matching the hardware-verified `rayneo_smoke.py` wrapper.

use crate::types::BridgeError;
use libloading::Library;
use std::ffi::{c_int, c_void};
use std::sync::Arc;

/// Decoder output rate.
pub const OPUS_SAMPLE_RATE: i32 = 48_000;
/// Largest Opus packet duration (120 ms @ 48 kHz) in frames per channel.
pub const OPUS_MAX_FRAMES: usize = 5_760;
/// Environment override for the libopus shared object path.
pub const OPUS_LIBRARY_ENV: &str = "OPENRAYNEO_OPUS_LIBRARY";
const DEFAULT_CANDIDATES: [&str; 3] = [
    "libopus.so.0",
    "/usr/lib/x86_64-linux-gnu/libopus.so.0",
    "libopus.so",
];

type DecoderCreateFn = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut c_void;
type DecodeFloatFn =
    unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut f32, c_int, c_int) -> c_int;
type DecoderDestroyFn = unsafe extern "C" fn(*mut c_void);
type PacketNbChannelsFn = unsafe extern "C" fn(*const u8) -> c_int;

/// Loaded libopus with resolved decoder entry points. Function pointers stay valid because the
/// `Library` handle lives in the same struct.
pub struct OpusLibrary {
    decoder_create: DecoderCreateFn,
    decode_float: DecodeFloatFn,
    decoder_destroy: DecoderDestroyFn,
    packet_get_nb_channels: PacketNbChannelsFn,
    path: String,
    _lib: Library,
}

impl OpusLibrary {
    /// Load libopus. Search order: explicit `path`, `$OPENRAYNEO_OPUS_LIBRARY`, `libopus.so.0`,
    /// `/usr/lib/x86_64-linux-gnu/libopus.so.0`, `libopus.so`.
    pub fn load(path: Option<&str>) -> Result<Arc<Self>, BridgeError> {
        let env = std::env::var(OPUS_LIBRARY_ENV)
            .ok()
            .filter(|v| !v.is_empty());
        let mut candidates: Vec<String> = Vec::new();
        candidates.extend(path.filter(|p| !p.is_empty()).map(str::to_string));
        candidates.extend(env);
        candidates.extend(DEFAULT_CANDIDATES.iter().map(|c| c.to_string()));
        let mut failures = Vec::new();
        for candidate in candidates {
            // SAFETY: loading libopus runs no initialisation code with preconditions.
            match unsafe { Library::new(&candidate) } {
                Ok(lib) => return Self::resolve(lib, candidate).map(Arc::new),
                Err(err) => failures.push(format!("{candidate}: {err}")),
            }
        }
        Err(BridgeError::service_unavailable(format!(
            "Could not load libopus ({})",
            failures.join("; ")
        )))
    }

    fn resolve(lib: Library, path: String) -> Result<Self, BridgeError> {
        // SAFETY: the symbol types match the libopus 1.x C ABI (opus.h).
        unsafe {
            Ok(Self {
                decoder_create: symbol(&lib, &path, b"opus_decoder_create\0")?,
                decode_float: symbol(&lib, &path, b"opus_decode_float\0")?,
                decoder_destroy: symbol(&lib, &path, b"opus_decoder_destroy\0")?,
                packet_get_nb_channels: symbol(&lib, &path, b"opus_packet_get_nb_channels\0")?,
                path,
                _lib: lib,
            })
        }
    }

    /// Path or soname the library was loaded from.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Channel count encoded in an Opus packet's TOC byte (`opus_packet_get_nb_channels`).
    pub fn packet_channels(&self, packet: &[u8]) -> Result<u8, BridgeError> {
        if packet.is_empty() {
            return Err(BridgeError::bad_request("empty Opus packet"));
        }
        // SAFETY: the packet is non-empty; libopus reads only the TOC byte.
        let channels = unsafe { (self.packet_get_nb_channels)(packet.as_ptr()) };
        if channels <= 0 {
            return Err(BridgeError::bad_request(format!(
                "opus_packet_get_nb_channels failed: code={channels}"
            )));
        }
        Ok(channels as u8)
    }
}

unsafe fn symbol<T: Copy>(lib: &Library, path: &str, name: &[u8]) -> Result<T, BridgeError> {
    lib.get::<T>(name).map(|sym| *sym).map_err(|err| {
        let printable = String::from_utf8_lossy(&name[..name.len() - 1]);
        BridgeError::service_unavailable(format!("{path} is missing {printable}: {err}"))
    })
}

/// A libopus decoder producing 48 kHz float PCM for 1 or 2 channels.
pub struct OpusDecoder48k {
    lib: Arc<OpusLibrary>,
    decoder: *mut c_void,
    channels: usize,
    interleaved: Vec<f32>,
}

// SAFETY: the decoder state is exclusively owned and only touched through `&mut self`.
unsafe impl Send for OpusDecoder48k {}

impl OpusDecoder48k {
    /// Create a decoder (`opus_decoder_create(48000, channels)`), `channels` in `1..=2`.
    pub fn new(lib: Arc<OpusLibrary>, channels: u8) -> Result<Self, BridgeError> {
        if !(1..=2).contains(&channels) {
            return Err(BridgeError::bad_request(format!(
                "Opus decoder channels must be 1 or 2, got {channels}"
            )));
        }
        let mut err: c_int = 0;
        // SAFETY: valid rate/channel arguments and a live out-pointer.
        let decoder =
            unsafe { (lib.decoder_create)(OPUS_SAMPLE_RATE, channels as c_int, &mut err) };
        if decoder.is_null() || err != 0 {
            return Err(BridgeError::internal(format!(
                "opus_decoder_create(48000, {channels}) failed: err={err}"
            )));
        }
        Ok(Self {
            lib,
            decoder,
            channels: channels as usize,
            interleaved: vec![0.0; OPUS_MAX_FRAMES * channels as usize],
        })
    }

    /// Load libopus (see [`OpusLibrary::load`]) and create a decoder in one step.
    pub fn open(channels: u8, library_path: Option<&str>) -> Result<Self, BridgeError> {
        Self::new(OpusLibrary::load(library_path)?, channels)
    }

    pub fn channels(&self) -> u8 {
        self.channels as u8
    }

    pub fn packet_channels(&self, packet: &[u8]) -> Result<u8, BridgeError> {
        self.lib.packet_channels(packet)
    }

    /// Decode one packet into per-channel 48 kHz `f32` PCM (`result[channel][frame]`).
    pub fn decode_deinterleaved_f32(
        &mut self,
        packet: &[u8],
    ) -> Result<Vec<Vec<f32>>, BridgeError> {
        if packet.is_empty() {
            return Err(BridgeError::bad_request("empty Opus packet"));
        }
        let len = i32::try_from(packet.len())
            .map_err(|_| BridgeError::bad_request("Opus packet too large"))?;
        // SAFETY: `interleaved` holds OPUS_MAX_FRAMES * channels floats, matching frame_size.
        let frames = unsafe {
            (self.lib.decode_float)(
                self.decoder,
                packet.as_ptr(),
                len,
                self.interleaved.as_mut_ptr(),
                OPUS_MAX_FRAMES as c_int,
                0,
            )
        };
        if frames < 0 {
            return Err(BridgeError::bad_request(format!(
                "opus_decode_float failed: code={frames}"
            )));
        }
        let frames = frames as usize;
        let ch = self.channels;
        Ok((0..ch)
            .map(|c| (0..frames).map(|i| self.interleaved[i * ch + c]).collect())
            .collect())
    }
}

impl Drop for OpusDecoder48k {
    fn drop(&mut self) {
        // SAFETY: `decoder` came from opus_decoder_create and is destroyed exactly once.
        unsafe { (self.lib.decoder_destroy)(self.decoder) };
    }
}

/// Root-mean-square of a PCM block (0.0 for empty input).
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let acc: f64 = samples.iter().map(|s| (*s as f64) * (*s as f64)).sum();
    (acc / samples.len() as f64).sqrt() as f32
}

/// Test-only libopus encoder used to produce real packets for decode roundtrips.
#[cfg(test)]
pub(crate) mod test_encoder {
    use super::*;

    type EncoderCreateFn = unsafe extern "C" fn(i32, c_int, c_int, *mut c_int) -> *mut c_void;
    type EncodeFn = unsafe extern "C" fn(*mut c_void, *const i16, c_int, *mut u8, i32) -> i32;
    type EncoderDestroyFn = unsafe extern "C" fn(*mut c_void);
    const OPUS_APPLICATION_AUDIO: c_int = 2049;
    /// 20 ms @ 48 kHz.
    pub const FRAME: usize = 960;

    pub struct TestOpusEncoder {
        encoder: *mut c_void,
        encode: EncodeFn,
        destroy: EncoderDestroyFn,
        channels: usize,
        _lib: Library,
    }

    impl TestOpusEncoder {
        pub fn new(channels: u8) -> Self {
            // SAFETY: system libopus with C ABI types from opus.h.
            unsafe {
                let lib = Library::new("libopus.so.0").expect("system libopus.so.0");
                let create: EncoderCreateFn = *lib.get(b"opus_encoder_create\0").expect("create");
                let encode: EncodeFn = *lib.get(b"opus_encode\0").expect("encode");
                let destroy: EncoderDestroyFn =
                    *lib.get(b"opus_encoder_destroy\0").expect("destroy");
                let mut err: c_int = 0;
                let encoder = create(
                    OPUS_SAMPLE_RATE,
                    channels as c_int,
                    OPUS_APPLICATION_AUDIO,
                    &mut err,
                );
                assert!(
                    !encoder.is_null() && err == 0,
                    "opus_encoder_create err={err}"
                );
                Self {
                    encoder,
                    encode,
                    destroy,
                    channels: channels as usize,
                    _lib: lib,
                }
            }
        }

        /// Encode one 20 ms frame of interleaved 16-bit PCM.
        pub fn encode(&mut self, interleaved: &[i16]) -> Vec<u8> {
            assert_eq!(interleaved.len(), FRAME * self.channels);
            let mut out = vec![0u8; 4_000];
            // SAFETY: buffers sized for one frame and the declared max packet size.
            let n = unsafe {
                (self.encode)(
                    self.encoder,
                    interleaved.as_ptr(),
                    FRAME as c_int,
                    out.as_mut_ptr(),
                    4_000,
                )
            };
            assert!(n > 0, "opus_encode failed: {n}");
            out.truncate(n as usize);
            out
        }
    }

    impl Drop for TestOpusEncoder {
        fn drop(&mut self) {
            // SAFETY: encoder created by opus_encoder_create, destroyed once.
            unsafe { (self.destroy)(self.encoder) };
        }
    }

    /// One 20 ms frame per channel spec: `Some(hz)` = 0.5-amplitude sine, `None` = silence.
    pub fn sine_frame(index: usize, tones: &[Option<f32>]) -> Vec<i16> {
        let ch = tones.len();
        let mut pcm = vec![0i16; FRAME * ch];
        for i in 0..FRAME {
            let t = (index * FRAME + i) as f32 / OPUS_SAMPLE_RATE as f32;
            for (c, tone) in tones.iter().enumerate() {
                if let Some(hz) = tone {
                    let v = 0.5 * (2.0 * std::f32::consts::PI * hz * t).sin();
                    pcm[i * ch + c] = (v * 32_767.0) as i16;
                }
            }
        }
        pcm
    }
}

#[cfg(test)]
mod tests {
    use super::test_encoder::{sine_frame, TestOpusEncoder, FRAME};
    use super::*;

    /// Encode `frames` packets and return per-channel decoded PCM after a 5-frame warmup.
    fn roundtrip(tones: &[Option<f32>], frames: usize) -> (Vec<Vec<f32>>, Vec<u8>) {
        let ch = tones.len() as u8;
        let mut enc = TestOpusEncoder::new(ch);
        let mut dec = OpusDecoder48k::open(ch, None).expect("decoder");
        assert_eq!(dec.channels(), ch);
        let mut out = vec![Vec::new(); tones.len()];
        let mut last = Vec::new();
        for i in 0..frames {
            let pkt = enc.encode(&sine_frame(i, tones));
            let pcm = dec.decode_deinterleaved_f32(&pkt).expect("decode");
            assert_eq!(pcm.len(), tones.len());
            for (c, chan) in pcm.into_iter().enumerate() {
                assert_eq!(chan.len(), FRAME);
                if i >= 5 {
                    out[c].extend(chan);
                }
            }
            last = pkt;
        }
        (out, last)
    }

    #[test]
    fn opus_48k_stereo_encode_decode_deinterleave_and_isolation() {
        // Left tone, right silent.
        let (pcm, pkt) = roundtrip(&[Some(440.0), None], 25);
        let lib = OpusLibrary::load(None).expect("libopus");
        assert_eq!(lib.packet_channels(&pkt).unwrap(), 2);
        let (l, r) = (rms(&pcm[0]), rms(&pcm[1]));
        assert!(l > 0.25 && l < 0.45, "left rms {l}");
        assert!(r < 0.02, "right leaked rms {r}");

        // Right tone, left silent: deinterleaving is not swapped.
        let (pcm, _) = roundtrip(&[None, Some(1_000.0)], 25);
        let (l, r) = (rms(&pcm[0]), rms(&pcm[1]));
        assert!(r > 0.25 && r < 0.45, "right rms {r}");
        assert!(l < 0.02, "left leaked rms {l}");

        // Different tones per channel keep their own zero-crossing rate.
        let (pcm, _) = roundtrip(&[Some(300.0), Some(3_000.0)], 25);
        let crossings = |s: &[f32]| {
            s.windows(2)
                .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
                .count()
        };
        let seconds = pcm[0].len() as f32 / 48_000.0;
        let (zl, zr) = (
            crossings(&pcm[0]) as f32 / seconds,
            crossings(&pcm[1]) as f32 / seconds,
        );
        assert!((zl - 600.0).abs() < 60.0, "left crossings/s {zl}");
        assert!((zr - 6_000.0).abs() < 600.0, "right crossings/s {zr}");
    }

    #[test]
    fn opus_48k_mono_encode_decode_and_packet_channels() {
        let (pcm, pkt) = roundtrip(&[Some(440.0)], 20);
        assert_eq!(pcm.len(), 1);
        assert_eq!(pcm[0].len(), 15 * FRAME);
        let level = rms(&pcm[0]);
        assert!(level > 0.25 && level < 0.45, "mono rms {level}");

        let dec = OpusDecoder48k::open(1, None).unwrap();
        assert_eq!(dec.packet_channels(&pkt).unwrap(), 1);

        // A 2-channel decoder upmixes mono packets to both channels (0x17 tolerance).
        let mut stereo = OpusDecoder48k::open(2, None).unwrap();
        let both = stereo.decode_deinterleaved_f32(&pkt).unwrap();
        assert_eq!(both.len(), 2);
        assert_eq!(both[0].len(), FRAME);
        assert_eq!(both[0], both[1]);
    }

    #[test]
    fn opus_rejects_bad_packets_channels_and_library_paths() {
        let mut dec = OpusDecoder48k::open(2, None).unwrap();
        assert_eq!(dec.decode_deinterleaved_f32(&[]).unwrap_err().status, 400);
        // Code-3 packet declaring zero frames is invalid.
        assert_eq!(
            dec.decode_deinterleaved_f32(&[0x03, 0x00])
                .unwrap_err()
                .status,
            400
        );
        assert_eq!(dec.packet_channels(&[]).unwrap_err().status, 400);
        let lib = OpusLibrary::load(None).unwrap();
        assert_eq!(
            OpusDecoder48k::new(lib.clone(), 3).err().unwrap().status,
            400
        );
        assert_eq!(
            OpusDecoder48k::new(lib.clone(), 0).err().unwrap().status,
            400
        );
        // Explicit path wins when valid; a bogus explicit path falls back to system sonames.
        let explicit = OpusLibrary::load(Some("/usr/lib/x86_64-linux-gnu/libopus.so.0"));
        if let Ok(explicit) = explicit {
            assert_eq!(explicit.path(), "/usr/lib/x86_64-linux-gnu/libopus.so.0");
        }
        let fallback = OpusLibrary::load(Some("/nonexistent/libopus.so.0")).unwrap();
        assert_ne!(fallback.path(), "/nonexistent/libopus.so.0");
    }
}
