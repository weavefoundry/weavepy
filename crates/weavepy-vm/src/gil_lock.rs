//! The lock under the GIL.
//!
//! `parking_lot`'s own mutex, but for how a thread that finds it taken goes
//! to sleep: at once. `parking_lot` asks the system up to seven times to run
//! another thread first (`sched_yield`), for locks that are held for a
//! moment. The GIL is held for milliseconds, and on a busy machine each of
//! those calls can last a time slice: 10 ms on macOS, where the caller's
//! priority drops for as long. A thread waiting for the GIL was away for
//! that time after the GIL had come free, with nobody running.
//!
//! What stays as it is: the state's two bits, the queue
//! (`parking_lot_core`'s, which a `fork` leaves alone at a new address), and
//! the lock's hand-over to the first in line about twice a millisecond,
//! which keeps a thread that takes the lock over and over from starving the
//! others.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use parking_lot::lock_api::{self, GuardNoSend, RawMutex, RawMutexTimed};
use parking_lot_core::{ParkResult, UnparkResult, UnparkToken, DEFAULT_PARK_TOKEN};

/// A thread has the lock.
const LOCKED: u8 = 0b01;
/// Threads sleep for it (or are about to).
const PARKED: u8 = 0b10;

/// The woken thread takes its chance like any other.
const NORMAL: UnparkToken = UnparkToken(0);
/// The woken thread has the lock.
const HANDED: UnparkToken = UnparkToken(1);

/// See the module docs.
#[derive(Debug)]
pub struct RawGilLock(AtomicU8);

/// The GIL's lock, which its thread may take again.
pub type GilMutex = lock_api::ReentrantMutex<RawGilLock, parking_lot::RawThreadId, ()>;
/// A guard of [`GilMutex`]'s.
pub type GilMutexGuard<'a> =
    lock_api::ReentrantMutexGuard<'a, RawGilLock, parking_lot::RawThreadId, ()>;

// SAFETY: `lock` and its like return `true` (or at all) only to the thread
// that set `LOCKED`, or that was handed the lock with the bit still set, and
// only `unlock` clears it.
unsafe impl RawMutex for RawGilLock {
    #[allow(clippy::declare_interior_mutable_const)] // (The trait's own.)
    const INIT: Self = Self(AtomicU8::new(0));

    type GuardMarker = GuardNoSend;

    #[inline]
    fn lock(&self) {
        if !self.take_free() {
            self.lock_slow(None);
        }
    }

    #[inline]
    fn try_lock(&self) -> bool {
        let mut state = self.0.load(Ordering::Relaxed);
        while state & LOCKED == 0 {
            match self.0.compare_exchange_weak(
                state,
                state | LOCKED,
                Ordering::Acquire,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => state = now,
            }
        }
        false
    }

    #[inline]
    unsafe fn unlock(&self) {
        if self
            .0
            .compare_exchange(LOCKED, 0, Ordering::Release, Ordering::Relaxed)
            .is_err()
        {
            self.unlock_slow();
        }
    }

    #[inline]
    fn is_locked(&self) -> bool {
        self.0.load(Ordering::Relaxed) & LOCKED != 0
    }
}

// SAFETY: as `RawMutex`'s.
unsafe impl RawMutexTimed for RawGilLock {
    type Duration = Duration;
    type Instant = Instant;

    #[inline]
    fn try_lock_for(&self, timeout: Duration) -> bool {
        self.take_free() || self.lock_slow(Instant::now().checked_add(timeout))
    }

    #[inline]
    fn try_lock_until(&self, timeout: Instant) -> bool {
        self.take_free() || self.lock_slow(Some(timeout))
    }
}

impl RawGilLock {
    /// Take the lock if it's free and nobody sleeps for it.
    #[inline]
    fn take_free(&self) -> bool {
        self.0
            .compare_exchange(0, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Sleep until the lock comes free and take it: `true`, or `false` past
    /// `deadline`.
    #[cold]
    fn lock_slow(&self, deadline: Option<Instant>) -> bool {
        loop {
            // (A lock that's free is anyone's, even with a queue for it.)
            if self.try_lock() {
                return true;
            }
            let state = self.0.load(Ordering::Relaxed);
            if state & LOCKED == 0 {
                continue;
            }
            if state & PARKED == 0
                && self
                    .0
                    .compare_exchange(state, state | PARKED, Ordering::Relaxed, Ordering::Relaxed)
                    .is_err()
            {
                continue;
            }
            // SAFETY: the address is this lock's own, used as a key by
            // nothing else, and none of the closures panics or parks.
            let woken = unsafe {
                parking_lot_core::park(
                    self.key(),
                    || self.0.load(Ordering::Relaxed) == LOCKED | PARKED,
                    || {},
                    |_, was_last| {
                        if was_last {
                            self.0.fetch_and(!PARKED, Ordering::Relaxed);
                        }
                    },
                    DEFAULT_PARK_TOKEN,
                    deadline,
                )
            };
            match woken {
                ParkResult::Unparked(HANDED) => return true,
                ParkResult::Unparked(_) | ParkResult::Invalid => {}
                ParkResult::TimedOut => return false,
            }
        }
    }

    /// Give the lock up with threads asleep for it: the first of them wakes.
    #[cold]
    fn unlock_slow(&self) {
        let woke = |r: UnparkResult| {
            let queue = if r.have_more_threads { PARKED } else { 0 };
            if r.unparked_threads != 0 && r.be_fair {
                self.0.store(LOCKED | queue, Ordering::Relaxed);
                return HANDED;
            }
            self.0.store(queue, Ordering::Release);
            NORMAL
        };
        // SAFETY: as `lock_slow`'s.
        unsafe {
            parking_lot_core::unpark_one(self.key(), woke);
        }
    }

    fn key(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn one_thread_at_a_time() {
        let lock = Arc::new(GilMutex::new(()));
        let inside = Arc::new(AtomicU8::new(0));
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let (lock, inside) = (Arc::clone(&lock), Arc::clone(&inside));
                std::thread::spawn(move || {
                    for turn in 0..2_000 {
                        let held = if (turn + i) % 3 == 0 {
                            loop {
                                if let Some(g) = lock.try_lock_for(Duration::from_micros(50)) {
                                    break g;
                                }
                            }
                        } else {
                            lock.lock()
                        };
                        let again = lock.lock();
                        assert_eq!(inside.fetch_add(1, Ordering::Relaxed), 0);
                        std::hint::spin_loop();
                        assert_eq!(inside.fetch_sub(1, Ordering::Relaxed), 1);
                        drop(again);
                        drop(held);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert!(!lock.is_locked());
    }

    #[test]
    fn a_wait_ends_on_time_and_leaves_no_queue() {
        let lock = Arc::new(GilMutex::new(()));
        let held = lock.lock();
        let other = Arc::clone(&lock);
        let start = Instant::now();
        let got =
            std::thread::spawn(move || other.try_lock_for(Duration::from_millis(20)).is_some())
                .join()
                .unwrap();
        assert!(!got && start.elapsed() >= Duration::from_millis(20));
        drop(held);
        // SAFETY: nobody uses the lock's raw form but this read.
        assert_eq!(unsafe { lock.raw() }.0.load(Ordering::Relaxed), 0);
    }
}
