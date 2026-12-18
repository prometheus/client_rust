//! Observations can run alone or concurrently. A sampler closes admission
//! before waiting for observations to drain, so a busy series can be scraped.

use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use parking_lot::{Condvar, Mutex};

// Each shared reservation contributes SHARED until its guard drops. A
// reservation can briefly coexist with EXCLUSIVE or SCRAPE during rollback.
const EXCLUSIVE: usize = 1;
const SHARED: usize = 2;
const WAITING: usize = 1 << (usize::BITS - 1);
const SCRAPE: usize = WAITING >> 1;
const ACTIVE: usize = SCRAPE - 1;
const BLOCKED: usize = EXCLUSIVE | SCRAPE;

#[derive(Debug, Default)]
pub(super) struct Lock {
    state: AtomicUsize,
}

pub(super) struct Guard<'a> {
    lock: &'a Lock,
    mode: usize,
}

impl Guard<'_> {
    pub(super) fn exclusive(&self) -> bool {
        self.mode == EXCLUSIVE
    }
}

impl Drop for Guard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        // Only clear the whole word when no sampler or waiter has set a flag.
        if self.exclusive()
            && self
                .lock
                .state
                .compare_exchange(EXCLUSIVE, 0, Release, Relaxed)
                .is_ok()
        {
            return;
        }

        // All state changes are RMWs. An acquiring sampler sees the releases
        // of every observer in the group when the last observer leaves.
        let previous = self.lock.state.fetch_sub(self.mode, Release);
        // A rejected reservation may still be rolling back when EXCLUSIVE
        // or SCRAPE clears. Wake observers then, even if the count is nonzero.
        if previous & WAITING != 0 && (self.mode != SHARED || (previous - SHARED) & ACTIVE == 0) {
            self.lock.wake();
        }
    }
}

impl Lock {
    #[inline(always)]
    pub(super) fn observe(&self) -> Guard<'_> {
        let state = match self
            .state
            .compare_exchange_weak(0, EXCLUSIVE, Acquire, Relaxed)
        {
            Ok(_) => {
                return Guard {
                    lock: self,
                    mode: EXCLUSIVE,
                }
            }
            Err(state) => state,
        };

        std::hint::spin_loop();
        if state & BLOCKED != 0 {
            self.wait(BLOCKED);
        }
        loop {
            if let Some(guard) = self.try_shared() {
                return guard;
            }
            self.wait(BLOCKED);
        }
    }

    #[inline(always)]
    fn try_shared(&self) -> Option<Guard<'_>> {
        // The returned state decides admission. An exclusive observer or a
        // sampler may have won the race since the last check. In that case
        // dropping the reservation must wake a sampler if we were last out.
        let state = self.state.fetch_add(SHARED, Acquire);
        let guard = Guard {
            lock: self,
            mode: SHARED,
        };
        (state & BLOCKED == 0).then_some(guard)
    }

    #[inline(always)]
    pub(super) fn sample(&self) -> Guard<'_> {
        loop {
            let state = self.state.fetch_or(SCRAPE, Acquire);
            if state & SCRAPE == 0 {
                if state & ACTIVE != 0 {
                    self.wait(ACTIVE);
                }
                return Guard {
                    lock: self,
                    mode: SCRAPE,
                };
            }
            self.wait(SCRAPE);
        }
    }

    // Share parking space across histograms. Collisions only cause extra
    // wakeups, since every waiter rechecks its own state under the mutex.
    fn queue(&self) -> &'static (Mutex<()>, Condvar) {
        static QUEUES: [(Mutex<()>, Condvar); 64] =
            [const { (Mutex::new(()), Condvar::new()) }; 64];
        let index = std::ptr::from_ref(self).addr() / size_of::<Self>();
        &QUEUES[index % QUEUES.len()]
    }

    #[cold]
    fn wait(&self, mask: usize) {
        // Give active observations time to drain before parking the sampler.
        for _ in 0..512 {
            if self.state.load(Acquire) & mask == 0 {
                return;
            }
            std::hint::spin_loop();
        }

        let (mutex, ready) = self.queue();
        let mut guard = mutex.lock();
        // Register only while blocked. A releaser seeing WAITING takes
        // the same mutex before notifying, closing the check-to-sleep gap.
        while self
            .state
            .try_update(Acquire, Acquire, |state| {
                (state & mask != 0).then_some(state | WAITING)
            })
            .is_ok()
        {
            ready.wait(&mut guard);
        }
    }

    #[cold]
    fn wake(&self) {
        let (mutex, ready) = self.queue();
        let _guard = mutex.lock();
        self.state.fetch_and(!WAITING, Relaxed);
        ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::thread;

    use super::*;

    #[test]
    fn shared_reservations_respect_exclusive_observers_and_scrapes() {
        let lock = Lock::default();
        let observer = lock.observe();
        assert!(observer.exclusive());
        assert!(lock.try_shared().is_none());
        assert_eq!(lock.state.load(Relaxed), EXCLUSIVE);
        drop(observer);

        let sample = lock.sample();
        assert!(lock.try_shared().is_none());
        assert_eq!(lock.state.load(Relaxed), SCRAPE);
        drop(sample);

        let first = lock.try_shared().unwrap();
        let second = lock.try_shared().unwrap();
        assert_eq!(lock.state.load(Relaxed), 2 * SHARED);
        drop((first, second));
        assert_eq!(lock.state.load(Relaxed), 0);
    }

    #[test]
    fn releasing_a_blocker_wakes_waiters_before_rollback() {
        let lock = Lock::default();
        for mode in [EXCLUSIVE, SCRAPE] {
            // Pause a rejected reservation between fetch_add and guard drop.
            lock.state.store(mode | WAITING | SHARED, Relaxed);
            drop(Guard { lock: &lock, mode });
            assert_eq!(lock.state.load(Relaxed), SHARED);
            drop(Guard {
                lock: &lock,
                mode: SHARED,
            });
            assert_eq!(lock.state.load(Relaxed), 0);
        }
    }

    #[test]
    fn pending_sample_precedes_a_waiting_observer() {
        let lock = Lock::default();
        let sampled = AtomicBool::new(false);
        thread::scope(|scope| {
            let first = lock.observe();
            scope.spawn(|| {
                let _sample = lock.sample();
                sampled.store(true, Relaxed);
            });
            // Keep the first observation active until the sampler has registered.
            while lock.state.load(Relaxed) & WAITING == 0 {
                thread::yield_now();
            }
            scope.spawn(|| {
                let _next = lock.observe();
                assert!(sampled.load(Relaxed));
            });
            drop(first);
        });
        assert_eq!(lock.state.load(Relaxed), 0);
    }
}
