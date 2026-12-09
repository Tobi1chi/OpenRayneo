// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Lock-free SPSC PCM ring between the Opus decode path and the PipeWire RT callback.
//!
//! Semantics mirror `MicrophonePCMQueue` in `Sources/OpenRayneoBridge/VirtualMicrophone.swift`:
//! at most 12,000 buffered samples (250 ms @ 48 kHz, oldest dropped on burst), playback primes
//! once 40 ms (1,920 samples) or one render block is queued, and underruns render zeros.
//!
//! The producer can never pop from an `rtrb` ring, so "drop oldest" and "clear" are expressed as
//! an absolute `floor` sample index published through atomics; the consumer discards everything
//! below it in O(1). When the consumer stalls long enough for the raw ring to fill, the producer
//! publishes its rolling 250 ms window through a wait-free triple buffer instead; the consumer
//! adopts it, drops the superseded raw backlog, and resumes from the raw ring where the window
//! ends. The RT side never locks or allocates.

use super::snapshot::{snapshot_pair, SnapshotReader, SnapshotWriter};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// PipeWire node sample rate.
pub const SAMPLE_RATE: u32 = 48_000;
/// Maximum buffered latency (250 ms @ 48 kHz); older samples are dropped on burst.
pub const RING_MAX_SAMPLES: usize = 12_000;
/// Samples required before playback starts (40 ms @ 48 kHz).
pub const RING_PRIME_SAMPLES: usize = 1_920;
/// Raw `rtrb` capacity: headroom so stale samples awaiting discard never block fresh writes.
const RAW_CAPACITY: usize = RING_MAX_SAMPLES * 4;

#[derive(Debug, Default)]
struct RingShared {
    /// Total samples accepted by the producer (absolute index space).
    written: AtomicU64,
    /// Absolute index of the next sample the consumer will render.
    read: AtomicU64,
    /// Absolute sample index below which queued samples are stale.
    floor: AtomicU64,
    /// Bumped by `clear()`; the consumer resets its prime state when it changes.
    generation: AtomicU64,
    dropped: AtomicU64,
    underrun: AtomicU64,
}

impl RingShared {
    fn buffered(&self) -> usize {
        let written = self.written.load(Ordering::Acquire);
        let start = self
            .read
            .load(Ordering::Acquire)
            .max(self.floor.load(Ordering::Acquire));
        written.saturating_sub(start) as usize
    }

    fn stats(&self) -> AudioRingStats {
        AudioRingStats {
            buffered_samples: self.buffered(),
            dropped_frames: self.dropped.load(Ordering::Relaxed),
            underrun_frames: self.underrun.load(Ordering::Relaxed),
        }
    }
}

/// Lock-free snapshot of one ring's counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioRingStats {
    pub buffered_samples: usize,
    pub dropped_frames: u64,
    pub underrun_frames: u64,
}

impl AudioRingStats {
    pub fn buffered_seconds(&self) -> f64 {
        self.buffered_samples as f64 / SAMPLE_RATE as f64
    }
}

/// Decode-side writer (non-RT thread).
pub struct AudioRingProducer {
    inner: Producer<f32>,
    shared: Arc<RingShared>,
    snapshots: SnapshotWriter,
    /// Circular copy of the newest `RING_MAX_SAMPLES` accepted samples.
    window: Box<[f32; RING_MAX_SAMPLES]>,
    window_head: usize,
    written: u64,
    /// Samples pushed into the raw `rtrb` ring.
    pushed: u64,
}

/// PipeWire RT-side reader.
pub struct AudioRingConsumer {
    inner: Consumer<f32>,
    shared: Arc<RingShared>,
    snapshots: SnapshotReader,
    read: u64,
    /// Raw items consumed (rendered or discarded).
    popped: u64,
    /// Raw items superseded by an adopted snapshot and not yet discarded.
    stale_raw: u64,
    /// Cursor into the adopted snapshot; `snap_pos == snap_len` once it is exhausted.
    snap_pos: usize,
    snap_len: usize,
    generation: u64,
    primed: bool,
}

/// Create a connected producer/consumer pair. All buffers are allocated here, once.
pub fn audio_ring_pair() -> (AudioRingProducer, AudioRingConsumer) {
    let (producer, consumer) = RingBuffer::<f32>::new(RAW_CAPACITY);
    let (snap_tx, snap_rx) = snapshot_pair();
    let shared = Arc::new(RingShared::default());
    (
        AudioRingProducer {
            inner: producer,
            shared: shared.clone(),
            snapshots: snap_tx,
            window: vec![0.0f32; RING_MAX_SAMPLES]
                .into_boxed_slice()
                .try_into()
                .expect("window length"),
            window_head: 0,
            written: 0,
            pushed: 0,
        },
        AudioRingConsumer {
            inner: consumer,
            shared,
            snapshots: snap_rx,
            read: 0,
            popped: 0,
            stale_raw: 0,
            snap_pos: 0,
            snap_len: 0,
            generation: 0,
            primed: false,
        },
    )
}

impl AudioRingProducer {
    /// Queue mono samples, keeping at most `RING_MAX_SAMPLES` of the newest audio.
    /// Returns the number of samples accepted (always the newest `min(len, 12_000)`).
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let n = samples.len();
        if n == 0 {
            return 0;
        }
        let kept = n.min(RING_MAX_SAMPLES);
        let block = &samples[n - kept..];
        let mut dropped = (n - kept) as u64;
        let start = self
            .shared
            .read
            .load(Ordering::Acquire)
            .max(self.shared.floor.load(Ordering::Acquire));
        self.remember(block);
        self.written += kept as u64;
        if self.inner.slots() >= kept {
            self.inner
                .push_entire_slice(block)
                .expect("slots checked above");
            self.pushed += kept as u64;
        } else {
            // Consumer stalled (node idle): hand over the newest 250 ms wait-free instead.
            self.publish_window();
        }
        self.shared.written.store(self.written, Ordering::Release);
        let new_floor = self.written.saturating_sub(RING_MAX_SAMPLES as u64);
        if new_floor > start {
            self.shared.floor.fetch_max(new_floor, Ordering::AcqRel);
            dropped += new_floor - start;
        }
        if dropped > 0 {
            self.shared.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
        kept
    }

    /// Append `block` (at most `RING_MAX_SAMPLES`) to the circular window.
    fn remember(&mut self, block: &[f32]) {
        let head = self.window_head;
        let first = (RING_MAX_SAMPLES - head).min(block.len());
        self.window[head..head + first].copy_from_slice(&block[..first]);
        self.window[..block.len() - first].copy_from_slice(&block[first..]);
        self.window_head = (head + block.len()) % RING_MAX_SAMPLES;
    }

    /// Publish the window, oldest first, as the newest snapshot.
    fn publish_window(&mut self) {
        let (window, head, end, mark) = (&self.window, self.window_head, self.written, self.pushed);
        self.snapshots.publish(|snap| {
            let len = end.min(RING_MAX_SAMPLES as u64) as usize;
            let first = (head + RING_MAX_SAMPLES - len) % RING_MAX_SAMPLES;
            let tail = (RING_MAX_SAMPLES - first).min(len);
            snap.samples[..tail].copy_from_slice(&window[first..first + tail]);
            snap.samples[tail..len].copy_from_slice(&window[..len - tail]);
            snap.len = len;
            snap.end = end;
            snap.mark = mark;
        });
    }

    /// Discard everything queued so far and require a fresh 40 ms prime (lock-free).
    pub fn clear(&self) {
        self.shared.floor.fetch_max(self.written, Ordering::AcqRel);
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn stats(&self) -> AudioRingStats {
        self.shared.stats()
    }
}

impl AudioRingConsumer {
    /// Fill `out` with queued samples, zero-filling on underrun or before priming.
    /// Returns the number of real (non-zero-filled) samples rendered. RT-safe: wait-free,
    /// lock-free, allocation-free.
    pub fn render(&mut self, out: &mut [f32]) -> usize {
        // Count raw items before checking for a snapshot: a snapshot is published before any raw
        // item pushed after it, so every counted item is either pre-snapshot or the snapshot is seen.
        let mut raw = self.inner.slots();
        if let Some(snap) = self.snapshots.take_latest() {
            let start = snap.start();
            self.stale_raw = snap.mark.saturating_sub(self.popped);
            self.read = self.read.clamp(start, snap.end);
            self.snap_pos = (self.read - start) as usize;
            self.snap_len = snap.len;
        }
        let stale = (self.stale_raw as usize).min(raw);
        self.discard_raw(stale);
        self.stale_raw -= stale as u64;
        raw -= stale;

        // Loaded after raw/snapshot adoption so any `clear()` preceding them resets priming and
        // advances `floor` over everything queued before the clear.
        let generation = self.shared.generation.load(Ordering::Acquire);
        if generation != self.generation {
            self.generation = generation;
            self.primed = false;
        }
        let floor = self.shared.floor.load(Ordering::Acquire);
        if floor > self.read {
            let behind = floor - self.read;
            let from_snap = (self.snap_len - self.snap_pos).min(behind as usize);
            self.snap_pos += from_snap;
            let from_raw = (behind as usize - from_snap).min(raw);
            self.discard_raw(from_raw);
            raw -= from_raw;
            self.read += (from_snap + from_raw) as u64;
        }

        let snap_left = self.snap_len - self.snap_pos;
        let queued = snap_left + raw;
        let frames = out.len();
        if !self.primed && queued >= RING_PRIME_SAMPLES.max(frames) {
            self.primed = true;
        }
        let available = if self.primed { queued.min(frames) } else { 0 };
        let from_snap = available.min(snap_left);
        if from_snap > 0 {
            let pos = self.snap_pos;
            out[..from_snap]
                .copy_from_slice(&self.snapshots.current().samples[pos..pos + from_snap]);
            self.snap_pos += from_snap;
        }
        let (filled, _) = self.inner.pop_partial_slice(&mut out[from_snap..available]);
        let from_raw = filled.len();
        self.popped += from_raw as u64;
        let rendered = from_snap + from_raw;
        out[rendered..].fill(0.0);
        self.read += rendered as u64;
        self.shared.read.store(self.read, Ordering::Release);
        if frames > rendered {
            self.shared
                .underrun
                .fetch_add((frames - rendered) as u64, Ordering::Relaxed);
        }
        if queued == rendered {
            self.primed = false;
        }
        rendered
    }

    /// Drop `n` counted raw items in O(1).
    fn discard_raw(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.inner
            .read_chunk(n)
            .expect("discard within counted slots")
            .commit_all();
        self.popped += n as u64;
    }

    pub fn stats(&self) -> AudioRingStats {
        self.shared.stats()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ramp(start: usize, len: usize) -> Vec<f32> {
        (start..start + len).map(|i| i as f32).collect()
    }

    #[test]
    fn ring_prime_40ms_and_underrun_zeros() {
        let (mut tx, mut rx) = audio_ring_pair();
        let mut out = vec![9.0f32; 480];

        // Below the 40 ms prime: zeros, every frame counted as underrun.
        assert_eq!(
            tx.push(&ramp(1, RING_PRIME_SAMPLES - 1)),
            RING_PRIME_SAMPLES - 1
        );
        assert_eq!(rx.render(&mut out), 0);
        assert!(out.iter().all(|s| *s == 0.0));
        assert_eq!(rx.stats().underrun_frames, 480);

        // Crossing 1,920 samples primes playback in FIFO order.
        tx.push(&ramp(RING_PRIME_SAMPLES, 1));
        assert_eq!(tx.stats().buffered_samples, RING_PRIME_SAMPLES);
        assert_eq!(rx.render(&mut out), 480);
        assert_eq!(out, ramp(1, 480));

        // Primed playback keeps draining below the prime threshold.
        let mut big = vec![0.0f32; 1_000];
        assert_eq!(rx.render(&mut big), 1_000);
        assert_eq!(big[0], 481.0);

        // Partial underrun: 440 real samples then zero fill, then prime resets.
        let mut tail = vec![7.0f32; 480];
        assert_eq!(rx.render(&mut tail), 440);
        assert_eq!(tail[439], 1_920.0);
        assert!(tail[440..].iter().all(|s| *s == 0.0));
        assert_eq!(rx.stats().underrun_frames, 480 + 40);
        assert_eq!(rx.stats().buffered_samples, 0);

        // Prime is required again after draining to empty.
        tx.push(&ramp(1, 500));
        assert_eq!(rx.render(&mut out), 0);
        assert!(out.iter().all(|s| *s == 0.0));

        // A render block larger than the prime needs at least one full block.
        let (mut tx2, mut rx2) = audio_ring_pair();
        let mut block = vec![0.0f32; 4_096];
        tx2.push(&ramp(1, 3_000));
        assert_eq!(rx2.render(&mut block), 0);
        tx2.push(&ramp(3_001, 1_096));
        assert_eq!(rx2.render(&mut block), 4_096);
        assert_eq!(block, ramp(1, 4_096));
    }

    #[test]
    fn ring_burst_cap_250ms_drops_oldest() {
        let (mut tx, mut rx) = audio_ring_pair();

        // Burst of many packets: only the newest 12,000 samples survive.
        for i in 0..20 {
            tx.push(&ramp(i * 1_000, 1_000));
        }
        let stats = tx.stats();
        assert_eq!(stats.buffered_samples, RING_MAX_SAMPLES);
        assert_eq!(stats.dropped_frames, 8_000);
        assert!((stats.buffered_seconds() - 0.25).abs() < 1e-9);

        let mut out = vec![0.0f32; RING_MAX_SAMPLES];
        assert_eq!(rx.render(&mut out), RING_MAX_SAMPLES);
        assert_eq!(out, ramp(8_000, RING_MAX_SAMPLES));
        assert_eq!(rx.stats().buffered_samples, 0);

        // A single oversized block keeps only its newest 12,000 samples.
        assert_eq!(tx.push(&ramp(100_000, 15_000)), RING_MAX_SAMPLES);
        assert_eq!(tx.stats().dropped_frames, 8_000 + 3_000);
        assert_eq!(rx.render(&mut out), RING_MAX_SAMPLES);
        assert_eq!(out[0], 103_000.0);
        assert_eq!(out[RING_MAX_SAMPLES - 1], 114_999.0);

        // Stalled consumer past the raw capacity: the newest 250 ms still survive verbatim.
        let (mut tx3, mut rx3) = audio_ring_pair();
        for i in 0..60 {
            assert_eq!(tx3.push(&ramp(i * 1_000, 1_000)), 1_000);
        }
        assert_eq!(tx3.stats().buffered_samples, RING_MAX_SAMPLES);
        assert_eq!(tx3.stats().dropped_frames, 48_000);
        assert_eq!(rx3.render(&mut out), RING_MAX_SAMPLES);
        assert_eq!(out, ramp(48_000, RING_MAX_SAMPLES));
        assert_eq!(rx3.stats().buffered_samples, 0);
    }

    #[test]
    fn ring_stalled_consumer_60k_keeps_latest_12k_then_resumes_contiguously() {
        let (mut tx, mut rx) = audio_ring_pair();
        // 60,000 samples with no render at all: 48,000 fill the raw ring, 12,000 overflow it.
        for i in 0..60 {
            tx.push(&ramp(i * 1_000, 1_000));
        }
        let stats = tx.stats();
        assert_eq!(stats.buffered_samples, RING_MAX_SAMPLES);
        assert_eq!(stats.dropped_frames, 60_000 - RING_MAX_SAMPLES as u64);

        // First render starts at sample 48,000 (oldest dropped), never at the stale backlog.
        let mut head = vec![0.0f32; 4_000];
        assert_eq!(rx.render(&mut head), 4_000);
        assert_eq!(head, ramp(48_000, 4_000));
        assert_eq!(rx.stats().buffered_samples, 8_000);

        // The raw ring is free again: new audio queues behind the rest of the window.
        assert_eq!(tx.push(&ramp(60_000, 1_000)), 1_000);
        let mut rest = vec![0.0f32; 9_000];
        assert_eq!(rx.render(&mut rest), 9_000);
        assert_eq!(rest, ramp(52_000, 9_000));
        assert_eq!(rx.stats().buffered_samples, 0);
        assert_eq!(rx.stats().dropped_frames, 48_000);

        // A second stall after partial consumption again keeps exactly the newest 12,000.
        for i in 0..50 {
            tx.push(&ramp(61_000 + i * 1_000, 1_000));
        }
        assert_eq!(tx.stats().buffered_samples, RING_MAX_SAMPLES);
        assert_eq!(tx.stats().dropped_frames, 48_000 + 38_000);
        let mut window = vec![0.0f32; RING_MAX_SAMPLES];
        assert_eq!(rx.render(&mut window), RING_MAX_SAMPLES);
        assert_eq!(window, ramp(99_000, RING_MAX_SAMPLES));
        tx.push(&ramp(111_000, 2_000));
        let mut tail = vec![0.0f32; 2_000];
        assert_eq!(rx.render(&mut tail), 2_000);
        assert_eq!(tail, ramp(111_000, 2_000));

        // `clear()` also discards a published window; fresh audio re-primes from its own start.
        for i in 0..60 {
            tx.push(&ramp(200_000 + i * 1_000, 1_000));
        }
        tx.clear();
        let mut block = vec![1.0f32; 1_024];
        assert_eq!(rx.render(&mut block), 0);
        assert!(block.iter().all(|s| *s == 0.0));
        // `clear()` while full + partial push below prime + second push crossing prime.
        for i in 0..60 {
            tx.push(&ramp(300_000 + i * 1_000, 1_000));
        }
        tx.clear();
        tx.push(&ramp(400_000, 1_000));
        assert_eq!(rx.render(&mut block), 0);
        assert!(block.iter().all(|s| *s == 0.0));
        tx.push(&ramp(401_000, 1_000));
        assert_eq!(rx.render(&mut block), 1_024);
        assert_eq!(block, ramp(400_000, 1_024));
    }

    #[test]
    fn ring_lock_free_clear_resets_prime() {
        let (mut tx, mut rx) = audio_ring_pair();
        tx.push(&ramp(1, 5_000));
        let mut out = vec![0.0f32; 480];
        assert_eq!(rx.render(&mut out), 480);

        tx.clear();
        assert_eq!(tx.stats().buffered_samples, 0);
        assert_eq!(rx.stats().buffered_samples, 0);

        // Fresh audio after clear must re-prime before any sample is rendered.
        tx.push(&ramp(10_001, 1_000));
        assert_eq!(rx.render(&mut out), 0);
        assert!(out.iter().all(|s| *s == 0.0));
        tx.push(&ramp(11_001, 1_000));
        assert_eq!(rx.render(&mut out), 480);
        assert_eq!(out, ramp(10_001, 480));

        // Clear while the consumer has not observed earlier data at all.
        tx.clear();
        tx.clear();
        tx.push(&ramp(20_001, 2_000));
        assert_eq!(rx.render(&mut out), 480);
        assert_eq!(out[0], 20_001.0);
    }

    #[test]
    fn ring_threads_preserve_fifo_order() {
        let (mut tx, mut rx) = audio_ring_pair();
        let writer = std::thread::spawn(move || {
            for i in 0..200 {
                while tx.stats().buffered_samples > RING_MAX_SAMPLES - 960 {
                    std::thread::yield_now();
                }
                tx.push(&ramp(i * 960, 960));
            }
            tx
        });
        let mut last = -1.0f32;
        let mut seen = 0usize;
        let mut out = vec![0.0f32; 256];
        while seen < 200 * 960 - RING_PRIME_SAMPLES {
            let n = rx.render(&mut out);
            for s in &out[..n] {
                assert!(*s > last, "out of order: {s} after {last}");
                last = *s;
            }
            seen += n;
            if n == 0 {
                std::thread::yield_now();
            }
        }
        let tx = writer.join().expect("writer thread");
        assert_eq!(tx.stats().dropped_frames, 0);
    }

    #[test]
    fn ring_threads_stalling_consumer_never_replays_or_reorders() {
        let (mut tx, mut rx) = audio_ring_pair();
        const TOTAL: usize = 600 * 960;
        let writer = std::thread::spawn(move || {
            for i in 0..600 {
                tx.push(&ramp(i * 960, 960));
                if i.is_multiple_of(8) {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            }
            tx
        });
        let mut last = -1.0f32;
        let mut out = vec![0.0f32; 256];
        let mut rounds = 0usize;
        while !writer.is_finished() || rx.stats().buffered_samples >= RING_PRIME_SAMPLES {
            let n = rx.render(&mut out);
            for s in &out[..n] {
                assert!(*s > last, "replayed or reordered: {s} after {last}");
                last = *s;
            }
            rounds += 1;
            if rounds.is_multiple_of(64) {
                // Stall long enough for the raw ring to overflow into the snapshot path.
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        let tx = writer.join().expect("writer thread");
        assert!(last >= (TOTAL - RING_MAX_SAMPLES) as f32, "last {last}");
        assert!(tx.stats().buffered_samples < RING_PRIME_SAMPLES);
    }
}
