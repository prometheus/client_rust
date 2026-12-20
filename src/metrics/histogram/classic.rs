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
    lock: RwLock<()>,
    sum: AtomicU64,
    buckets: Vec<(f64, AtomicU64)>,
    pub(super) created: Mutex<Option<SystemTime>>,
}

impl Classic {
    pub(super) fn new(bounds: impl Iterator<Item = f64>) -> Self {
        Self {
            lock: RwLock::new(()),
            sum: AtomicU64::new(0),
            buckets: bounds.map(|bound| (bound, AtomicU64::new(0))).collect(),
            created: Mutex::new(None),
        }
    }

    pub(super) fn observe(&self, value: f64) -> usize {
        // Preserve the first matching bound, including for unsorted input.
        // NaN and +Inf both belong to the implicit final bucket.
        let index = self
            .buckets
            .iter()
            .position(|(bound, _)| value <= *bound)
            .unwrap_or(self.buckets.len() - 1);
        let count = &self.buckets[index].1;
        if let Some(_guard) = self.lock.try_write() {
            count.store(count.load(Relaxed).wrapping_add(1), Relaxed);
            self.sum.store((self.sum() + value).to_bits(), Relaxed);
        } else {
            let _guard = self.lock.read();
            count.fetch_add(1, Relaxed);
            self.sum.inc_by(value);
        }
        index
    }

    pub(super) fn sum(&self) -> f64 {
        f64::from_bits(self.sum.load(Relaxed))
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(super) fn count(&self) -> u64 {
        let _guard = self.lock.write();
        self.buckets
            .iter()
            .fold(0u64, |count, (_, n)| count.wrapping_add(n.load(Relaxed)))
    }

    pub(super) fn snapshot(&self) -> HistogramSnapshot {
        let mut buckets = Vec::with_capacity(self.buckets.len());
        let _guard = self.lock.write();
        let mut count = 0u64;
        for (bound, bucket) in &self.buckets {
            let n = bucket.load(Relaxed);
            count = count.wrapping_add(n);
            buckets.push((*bound, n));
        }
        HistogramSnapshot {
            sum: self.sum(),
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
