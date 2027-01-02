//! The locks that C code makes: `PyThread_type_lock` and `PyMutex`.
//!
//! The GIL keeps only the threads apart that hold it. An extension takes a
//! lock of its own for what it does without the GIL (`Py_BEGIN_ALLOW_THREADS`
//! around a long computation, say), so these locks have to lock.

#![allow(clippy::missing_safety_doc)]

use core::ffi::{c_int, c_longlong, c_void};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// CPython's `PyLockStatus`.
const PY_LOCK_FAILURE: c_int = 0;
const PY_LOCK_ACQUIRED: c_int = 1;

/// The most that a wait is asked for: a thousand years for a `Duration` would
/// overflow an `Instant` on some systems.
const LONGEST_WAIT: Duration = Duration::from_hours(24 * 365);

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for `cv` to be signalled, until `end` if there is one; `None` once
/// that has passed.
fn wait<'a, T>(
    cv: &Condvar,
    guard: MutexGuard<'a, T>,
    end: Option<Instant>,
) -> Option<MutexGuard<'a, T>> {
    let Some(end) = end else {
        return Some(cv.wait(guard).unwrap_or_else(PoisonError::into_inner));
    };
    let left = end.checked_duration_since(Instant::now())?;
    if left.is_zero() {
        return None;
    }
    let (guard, _) = cv
        .wait_timeout(guard, left)
        .unwrap_or_else(PoisonError::into_inner);
    Some(guard)
}

// ---------------------------------------------------------------------------
// PyThread_type_lock
// ---------------------------------------------------------------------------

/// A lock that any thread may release, whichever took it: CPython's is a
/// semaphore.
struct ThreadLock {
    taken: Mutex<bool>,
    freed: Condvar,
}

impl ThreadLock {
    /// Takes the lock, waiting for as long as `wait_for` says (`None`:
    /// for good).
    fn acquire(&self, wait_for: Option<Duration>) -> bool {
        let mut taken = locked(&self.taken);
        if !*taken {
            *taken = true;
            return true;
        }
        if wait_for == Some(Duration::ZERO) {
            return false;
        }
        let end = wait_for.map(|d| Instant::now() + d.min(LONGEST_WAIT));
        while *taken {
            match wait(&self.freed, taken, end) {
                Some(guard) => taken = guard,
                None => return false,
            }
        }
        *taken = true;
        true
    }

    fn release(&self) {
        *locked(&self.taken) = false;
        self.freed.notify_one();
    }
}

/// `PyThread_allocate_lock()`: a new lock, which nothing holds.
#[no_mangle]
pub extern "C" fn PyThread_allocate_lock() -> *mut c_void {
    Box::into_raw(Box::new(ThreadLock {
        taken: Mutex::new(false),
        freed: Condvar::new(),
    }))
    .cast()
}

#[no_mangle]
pub unsafe extern "C" fn PyThread_free_lock(lock: *mut c_void) {
    if !lock.is_null() {
        // SAFETY: a lock of `PyThread_allocate_lock`'s, which the caller is
        // done with.
        drop(unsafe { Box::from_raw(lock.cast::<ThreadLock>()) });
    }
}

/// `PyThread_acquire_lock(lock, waitflag)`: 1 if the caller has the lock now.
/// Without `waitflag` it doesn't wait for it. (As in CPython, a caller that
/// has the GIL keeps it while it waits.)
#[no_mangle]
pub unsafe extern "C" fn PyThread_acquire_lock(lock: *mut c_void, waitflag: c_int) -> c_int {
    let wait_for = if waitflag == 0 {
        Some(Duration::ZERO)
    } else {
        None
    };
    // SAFETY: the caller's lock.
    c_int::from(unsafe { &*lock.cast::<ThreadLock>() }.acquire(wait_for))
}

/// `PyThread_acquire_lock_timed(lock, microseconds, intr_flag)`: waits at most
/// so long, or for good if that's negative.
#[no_mangle]
pub unsafe extern "C" fn PyThread_acquire_lock_timed(
    lock: *mut c_void,
    microseconds: c_longlong,
    _intr_flag: c_int,
) -> c_int {
    let wait_for = u64::try_from(microseconds).ok().map(Duration::from_micros);
    // SAFETY: the caller's lock.
    if unsafe { &*lock.cast::<ThreadLock>() }.acquire(wait_for) {
        PY_LOCK_ACQUIRED
    } else {
        PY_LOCK_FAILURE
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyThread_release_lock(lock: *mut c_void) {
    // SAFETY: the caller's lock.
    unsafe { &*lock.cast::<ThreadLock>() }.release();
}

// ---------------------------------------------------------------------------
// PyMutex
// ---------------------------------------------------------------------------

/// The bits of a `PyMutex`, which the inline functions of `cpython/lock.h`
/// read and write, too: whether it's locked, and whether a thread waits for
/// it. An uncontended lock never comes here but from other languages than C.
const LOCKED: u8 = 1;
const WAITED_FOR: u8 = 2;

/// Where threads wait for a `PyMutex` of any address: that few do makes one
/// place enough.
static PARKED: Mutex<()> = Mutex::new(());
static UNPARK: Condvar = Condvar::new();

fn take(bits: &AtomicU8) -> bool {
    bits.compare_exchange(0, LOCKED, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
}

/// Waits for the mutex, until `end` if there is one.
fn park_for(bits: &AtomicU8, end: Option<Instant>) -> bool {
    let mut guard = locked(&PARKED);
    loop {
        let now = bits.load(Ordering::Relaxed);
        if now & LOCKED == 0 {
            if bits
                .compare_exchange_weak(now, now | LOCKED, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return true;
            }
            continue;
        }
        // (Set by a compare and exchange: were the holder to let go in
        // between, its unlocking wouldn't see that anyone waits.)
        if now & WAITED_FOR == 0
            && bits
                .compare_exchange_weak(now, now | WAITED_FOR, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            continue;
        }
        match wait(&UNPARK, guard, end) {
            Some(g) => guard = g,
            None => return false,
        }
    }
}

/// `PyMutex_Lock(m)`. A thread that has to wait lets go of the GIL meanwhile.
#[no_mangle]
pub unsafe extern "C" fn PyMutex_Lock(m: *mut c_void) {
    // SAFETY: the caller's mutex, a byte.
    let bits = unsafe { &*m.cast::<AtomicU8>() };
    if !take(bits) {
        crate::lifecycle::without_gil(|| park_for(bits, None));
    }
}

/// `PyMutex_Unlock(m)`.
#[no_mangle]
pub unsafe extern "C" fn PyMutex_Unlock(m: *mut c_void) {
    // SAFETY: the caller's mutex, a byte.
    let bits = unsafe { &*m.cast::<AtomicU8>() };
    if bits
        .compare_exchange(LOCKED, 0, Ordering::Release, Ordering::Relaxed)
        .is_ok()
    {
        return;
    }
    let _guard = locked(&PARKED);
    bits.store(0, Ordering::Release);
    UNPARK.notify_all();
}

/// `PyMutex_IsLocked(m)`.
#[no_mangle]
pub unsafe extern "C" fn PyMutex_IsLocked(m: *mut c_void) -> c_int {
    // SAFETY: the caller's mutex, a byte.
    let bits = unsafe { &*m.cast::<AtomicU8>() };
    c_int::from(bits.load(Ordering::Acquire) & LOCKED != 0)
}

/// `_PyMutex_LockTimed(m, timeout, flags)`: waits at most so many nanoseconds,
/// not at all for 0, and for good if that's negative. mypyc's `librt` calls
/// it.
#[no_mangle]
pub unsafe extern "C" fn _PyMutex_LockTimed(m: *mut c_void, timeout: i64, _flags: c_int) -> c_int {
    // SAFETY: the caller's mutex, a byte.
    let bits = unsafe { &*m.cast::<AtomicU8>() };
    if take(bits) {
        return PY_LOCK_ACQUIRED;
    }
    if timeout == 0 {
        return PY_LOCK_FAILURE;
    }
    let end = u64::try_from(timeout)
        .ok()
        .map(|ns| Instant::now() + Duration::from_nanos(ns).min(LONGEST_WAIT));
    if crate::lifecycle::without_gil(|| park_for(bits, end)) {
        PY_LOCK_ACQUIRED
    } else {
        PY_LOCK_FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn a_thread_lock_keeps_others_out() {
        unsafe {
            let lock = PyThread_allocate_lock();
            assert_eq!(PyThread_acquire_lock(lock, 1), 1);
            assert_eq!(PyThread_acquire_lock(lock, 0), 0);
            assert_eq!(PyThread_acquire_lock_timed(lock, 2_000, 0), 0);
            let at = lock as usize;
            let other = std::thread::spawn(move || PyThread_acquire_lock(at as *mut c_void, 1));
            std::thread::sleep(Duration::from_millis(5));
            PyThread_release_lock(lock);
            assert_eq!(other.join().unwrap(), 1);
            assert_eq!(PyThread_acquire_lock(lock, 0), 0);
            PyThread_release_lock(lock);
            PyThread_free_lock(lock);
        }
    }

    #[test]
    fn a_mutex_counts_right() {
        struct Shared(AtomicU8, std::cell::UnsafeCell<u64>);
        // SAFETY: the mutex guards the cell.
        unsafe impl Sync for Shared {}
        let shared = Shared(AtomicU8::new(0), std::cell::UnsafeCell::new(0));
        let m = || ptr::from_ref(&shared.0).cast_mut().cast::<c_void>();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    let shared = &shared;
                    let m = ptr::from_ref(&shared.0).cast_mut().cast::<c_void>();
                    for _ in 0..5_000 {
                        unsafe {
                            PyMutex_Lock(m);
                            *shared.1.get() += 1;
                            PyMutex_Unlock(m);
                        }
                    }
                });
            }
        });
        assert_eq!(unsafe { *shared.1.get() }, 20_000);
        unsafe {
            assert_eq!(PyMutex_IsLocked(m()), 0);
            PyMutex_Lock(m());
            assert_eq!(PyMutex_IsLocked(m()), 1);
            assert_eq!(_PyMutex_LockTimed(m(), 0, 0), PY_LOCK_FAILURE);
            assert_eq!(_PyMutex_LockTimed(m(), 1_000_000, 0), PY_LOCK_FAILURE);
            PyMutex_Unlock(m());
        }
    }
}
