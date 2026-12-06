// Copyright 2026 OpenRayneo Contributors
// SPDX-License-Identifier: Apache-2.0

//! Wait-free triple buffer carrying the newest 250 ms window from a stalled ring producer to the
//! PipeWire RT consumer.
//!
//! Three snapshot slots are allocated once. The writer owns `back`, the reader owns `front`, and
//! `state` holds the `middle` index plus a FRESH bit. Publishing and taking are a single atomic
//! `swap` each: no locks, no allocation, no retry loops.

use super::ring::RING_MAX_SAMPLES;
use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

const INDEX_MASK: u8 = 0b011;
const FRESH: u8 = 0b100;

/// The newest audio window at the moment the producer published it.
pub(super) struct Snapshot {
    /// Oldest-first samples; only `..len` is valid.
    pub samples: Box<[f32; RING_MAX_SAMPLES]>,
    pub len: usize,
    /// Absolute index one past the last sample in `samples[..len]`.
    pub end: u64,
    /// Producer's raw-ring push count at publication; every earlier raw item is superseded.
    pub mark: u64,
}

impl Snapshot {
    fn new() -> Self {
        Self {
            samples: vec![0.0f32; RING_MAX_SAMPLES]
                .into_boxed_slice()
                .try_into()
                .expect("snapshot slot length"),
            len: 0,
            end: 0,
            mark: 0,
        }
    }

    /// Absolute index of `samples[0]`.
    pub fn start(&self) -> u64 {
        self.end - self.len as u64
    }
}

struct TripleBuffer {
    slots: [UnsafeCell<Snapshot>; 3],
    state: AtomicU8,
}

// SAFETY: `back`, the middle index in `state`, and `front` always form a permutation of {0,1,2}.
// A slot is only dereferenced by the side owning its index (writer: `back`, reader: `front`), and
// ownership moves through `state.swap(AcqRel)`, which orders every slot write before its read.
unsafe impl Sync for TripleBuffer {}

/// Producer side (decode thread).
pub(super) struct SnapshotWriter {
    shared: Arc<TripleBuffer>,
    back: u8,
}

/// Consumer side (PipeWire RT thread).
pub(super) struct SnapshotReader {
    shared: Arc<TripleBuffer>,
    front: u8,
}

/// Allocate the three snapshot slots once.
pub(super) fn snapshot_pair() -> (SnapshotWriter, SnapshotReader) {
    let shared = Arc::new(TripleBuffer {
        slots: [
            UnsafeCell::new(Snapshot::new()),
            UnsafeCell::new(Snapshot::new()),
            UnsafeCell::new(Snapshot::new()),
        ],
        state: AtomicU8::new(1),
    });
    (
        SnapshotWriter {
            shared: shared.clone(),
            back: 0,
        },
        SnapshotReader { shared, front: 2 },
    )
}

impl SnapshotWriter {
    /// Fill the back slot and publish it as the newest snapshot (wait-free).
    pub fn publish(&mut self, fill: impl FnOnce(&mut Snapshot)) {
        // SAFETY: the writer exclusively owns slot `back` (see `TripleBuffer` invariant).
        fill(unsafe { &mut *self.shared.slots[self.back as usize].get() });
        let previous = self.shared.state.swap(self.back | FRESH, Ordering::AcqRel);
        self.back = previous & INDEX_MASK;
    }
}

impl SnapshotReader {
    /// Adopt the most recently published snapshot, if one arrived since the last take.
    pub fn take_latest(&mut self) -> Option<&Snapshot> {
        if self.shared.state.load(Ordering::Acquire) & FRESH == 0 {
            return None;
        }
        let previous = self.shared.state.swap(self.front, Ordering::AcqRel);
        self.front = previous & INDEX_MASK;
        Some(self.current())
    }

    /// The snapshot adopted by the last successful `take_latest`.
    pub fn current(&self) -> &Snapshot {
        // SAFETY: the reader exclusively owns slot `front` (see `TripleBuffer` invariant).
        unsafe { &*self.shared.slots[self.front as usize].get() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_triple_buffer_hands_over_latest_only() {
        let (mut tx, mut rx) = snapshot_pair();
        assert!(rx.take_latest().is_none());
        for end in [10u64, 20, 30] {
            tx.publish(|s| {
                s.samples[0] = end as f32;
                s.len = 1;
                s.end = end;
                s.mark = end * 2;
            });
        }
        let snap = rx.take_latest().expect("published");
        assert_eq!(
            (snap.samples[0], snap.len, snap.end, snap.mark),
            (30.0, 1, 30, 60)
        );
        assert_eq!(snap.start(), 29);
        assert!(rx.take_latest().is_none());
        assert_eq!(rx.current().end, 30);

        // Writer keeps cycling slots while the reader holds `front`.
        for end in 31..40u64 {
            tx.publish(|s| {
                s.len = 0;
                s.end = end;
            });
            assert_eq!(rx.current().end, 30);
        }
        assert_eq!(rx.take_latest().expect("fresh").end, 39);
    }
}
