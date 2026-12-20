//! Classic buckets have immutable bounds and never reset. Each observation
//! contributes to exactly one bucket, so snapshots can derive the total count.

use super::HistogramSnapshot;
use crate::metrics::counter::Atomic;
use parking_lot::{Mutex, RwLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::SystemTime;

#[derive(Debug)]
#[repr(C, align(16))]
pub(super) struct Classic {
    state: RwLock<State>,
    bounds: Box<[f64]>,
    pub(super) created: Mutex<Option<SystemTime>>,
}

#[derive(Debug)]
#[repr(C)]
struct State {
    sum: AtomicU64,
    counts: Box<[AtomicU64]>,
}

impl Classic {
    pub(super) fn new(bounds: impl Iterator<Item = f64>) -> Self {
        let bounds: Box<[_]> = bounds.collect();
        let counts = (0..bounds.len()).map(|_| AtomicU64::new(0)).collect();
        Self {
            state: RwLock::new(State {
                sum: AtomicU64::new(0),
                counts,
            }),
            bounds,
            created: Mutex::new(None),
        }
    }

    pub(super) fn observe(&self, value: f64) -> usize {
        // Preserve the first matching bound, including for unsorted input.
        // NaN and +Inf both belong to the implicit final bucket.
        let index = self
            .bounds
            .iter()
            .position(|bound| value <= *bound)
            .unwrap_or(self.bounds.len() - 1);
        if let Some(mut state) = self.state.try_write() {
            let count = state.counts[index].get_mut();
            *count = count.wrapping_add(1);
            let sum = state.sum.get_mut();
            *sum = (f64::from_bits(*sum) + value).to_bits();
        } else {
            let state = self.state.read();
            state.counts[index].fetch_add(1, Relaxed);
            state.sum.inc_by(value);
        }
        index
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn sum(&self) -> f64 {
        f64::from_bits(self.state.read().sum.load(Relaxed))
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn count(&self) -> u64 {
        self.state
            .write()
            .counts
            .iter_mut()
            .fold(0u64, |count, n| count.wrapping_add(*n.get_mut()))
    }

    pub(super) fn snapshot(&self) -> HistogramSnapshot {
        let mut buckets = Vec::with_capacity(self.bounds.len());
        let mut state = self.state.write();
        let mut count = 0u64;
        for (&bound, bucket) in self.bounds.iter().zip(state.counts.iter_mut()) {
            let n = *bucket.get_mut();
            count = count.wrapping_add(n);
            buckets.push((bound, n));
        }
        HistogramSnapshot {
            sum: f64::from_bits(*state.sum.get_mut()),
            count,
            buckets,
            native: None,
            created: *self.created.lock(),
        }
    }
}

#[test]
fn snapshots_include_whole_observations() {
    let h = Classic::new([1., f64::INFINITY].into_iter());
    std::thread::scope(|scope| {
        for value in [1., 2., 1., 2.] {
            let h = &h;
            scope.spawn(move || {
                for _ in 0..10000 {
                    h.observe(value);
                }
            });
        }
        for _ in 0..1000 {
            let s = h.snapshot();
            let a = s.buckets[0].1;
            let b = s.buckets[1].1;
            assert_eq!(s.count, a + b);
            assert_eq!(s.sum, (a + b * 2) as f64);
        }
    });
    assert_eq!(h.count(), 40000);
}
