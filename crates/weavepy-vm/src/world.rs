//! Threads without the interpreter's lock standing still for another.
//!
//! A collection finds garbage by counting: what nothing outside a set of
//! objects refers to. Under the GIL no reference moves meanwhile. Without it
//! (see [`crate::gil::second_thread_comes`]) one that a thread takes out of a
//! list between two of the collector's looks would be counted nowhere, and
//! the object cleared while in use. So the collector stops the world first,
//! as CPython's free-threaded build does: each other thread either is away
//! from the interpreter (where the GIL would have been given up: blocked, in
//! a system call, or in C code that called `PyEval_SaveThread`) and can't
//! come back in, or waits at its next safe point, where it has no object
//! half way through a change.
//!
//! Every thread that touches objects holds a guard of the GIL's, which
//! without the GIL has no lock: [`enter`] and [`leave`] are called as the
//! first of a thread's guards is taken and the last given up. Each thread
//! has a [`Seat`], whose state only it changes, so that coming and going cost
//! no more than an update of memory no other thread writes.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// The thread is away from the interpreter.
const AWAY: u32 = 0;
/// The thread may be touching objects.
const IN: u32 = 1;

/// Where a thread says whether it's in. Seats are never freed: a thread that
/// ends leaves its own for one that starts.
struct Seat {
    state: AtomicU32,
    taken: AtomicBool,
    next: *const Self,
}

// SAFETY: the link is written once, before the seat is published.
unsafe impl Sync for Seat {}

/// The last seat made, and through it all others.
static SEATS: AtomicPtr<Seat> = AtomicPtr::new(std::ptr::null_mut());

/// The [`crate::sync::current_cell_id`] of the thread for which the others
/// stand still, or are about to; `0`: none.
static STOPPER: AtomicU32 = AtomicU32::new(0);

/// Whether the threads that stand still also let go of what they remember
/// (see [`crate::free_loop::forget`]), for a collection a program asked for.
static FORGET: AtomicBool = AtomicBool::new(false);

/// What the threads that stand still sleep at, with how often the world was
/// started again. (A `fork(2)` child makes
/// another: the threads that slept at this one never leave it there.)
struct Bell {
    starts: parking_lot::Mutex<u64>,
    started: parking_lot::Condvar,
}

static BELL: AtomicPtr<Bell> = AtomicPtr::new(std::ptr::null_mut());

fn new_bell() -> *mut Bell {
    Box::into_raw(Box::new(Bell {
        starts: parking_lot::Mutex::new(0),
        started: parking_lot::Condvar::new(),
    }))
}

fn bell() -> &'static Bell {
    let mut at = BELL.load(Ordering::SeqCst);
    if at.is_null() {
        let new = new_bell();
        at = match BELL.compare_exchange(at, new, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => new,
            Err(first) => {
                // SAFETY: nobody else has seen it.
                drop(unsafe { Box::from_raw(new) });
                first
            }
        };
    }
    // SAFETY: never freed once published.
    unsafe { &*at }
}

/// How long a collection that is due waits for the other threads to stand
/// still: one of them may be in a long operation, for which the next
/// collection will do as well.
pub(crate) const A_WHILE: Duration = Duration::from_millis(50);

/// How long one that a program asked for waits.
pub(crate) const LONG: Duration = Duration::from_secs(10);

/// What a thread knows of its own seat. (No destructor: a thread's others
/// take the GIL.)
struct Mine {
    seat: Cell<*const Seat>,
    /// How many guards of the GIL's the thread holds.
    guards: Cell<u32>,
    /// The thread is ending: it keeps no seat between two stays.
    ending: Cell<bool>,
}

std::thread_local! {
    static MINE: Mine = const {
        Mine {
            seat: Cell::new(std::ptr::null()),
            guards: Cell::new(0),
            ending: Cell::new(false),
        }
    };
    static LAST: Last = const { Last };
}

/// Gives the thread's seat up as the thread ends.
struct Last;

impl Drop for Last {
    fn drop(&mut self) {
        MINE.with(|m| {
            m.ending.set(true);
            if m.guards.get() == 0 {
                m.give_up();
            }
        });
    }
}

impl Mine {
    /// The thread's seat, taken now if it has none.
    #[inline]
    fn seat(&self) -> &'static Seat {
        let p = self.seat.get();
        if p.is_null() {
            return self.take_seat();
        }
        // SAFETY: seats are never freed.
        unsafe { &*p }
    }

    #[cold]
    fn take_seat(&self) -> &'static Seat {
        if !self.ending.get() {
            let _ = LAST.try_with(|_| ());
        }
        let mut p = SEATS.load(Ordering::Acquire).cast_const();
        while !p.is_null() {
            // SAFETY: seats are never freed.
            let seat = unsafe { &*p };
            if !seat.taken.swap(true, Ordering::AcqRel) {
                self.seat.set(p);
                return seat;
            }
            p = seat.next;
        }
        let mut head = SEATS.load(Ordering::Acquire);
        let seat = Box::leak(Box::new(Seat {
            state: AtomicU32::new(AWAY),
            taken: AtomicBool::new(true),
            next: head,
        }));
        loop {
            seat.next = head;
            match SEATS.compare_exchange(head, seat, Ordering::SeqCst, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => head = now,
            }
        }
        self.seat.set(seat);
        seat
    }

    /// Leave the seat for another thread.
    fn give_up(&self) {
        let p = self.seat.replace(std::ptr::null());
        if !p.is_null() {
            // SAFETY: seats are never freed.
            let seat = unsafe { &*p };
            seat.state.store(AWAY, Ordering::Release);
            seat.taken.store(false, Ordering::Release);
        }
    }
}

/// Whether threads may ever run without the GIL, and so say where they are.
#[inline(always)]
fn watched() -> bool {
    crate::gil::free_threading_requested()
}

/// The calling thread took a guard of the GIL's. With its first it is in,
/// and waits here while another thread has the world stopped.
#[inline]
pub(crate) fn enter() {
    MINE.with(|m| {
        let n = m.guards.get();
        m.guards.set(n + 1);
        if n == 0 && watched() {
            come_in(m.seat());
        }
    });
}

/// The calling thread gave a guard of the GIL's up: with its last it's away.
#[inline]
pub(crate) fn leave() {
    MINE.with(|m| {
        let n = m.guards.get().saturating_sub(1);
        m.guards.set(n);
        if n == 0 && watched() {
            m.seat().state.store(AWAY, Ordering::Release);
            if m.ending.get() {
                m.give_up();
            }
        }
    });
}

/// Run `f` with the calling thread away, whatever guards it holds.
pub(crate) fn away<R>(f: impl FnOnce() -> R) -> R {
    let n = MINE.with(|m| m.guards.replace(u32::from(m.guards.get() > 0)));
    if n > 0 {
        leave();
    }
    let result = f();
    if n > 0 {
        enter();
        MINE.with(|m| m.guards.set(n));
    }
    result
}

fn come_in(seat: &Seat) {
    loop {
        // (Each of the two writes one word and then reads the other's: at
        // least one of them sees what the other wrote.)
        seat.state.store(IN, Ordering::SeqCst);
        let stopper = STOPPER.load(Ordering::SeqCst);
        if stopper == 0 || stopper == crate::sync::current_cell_id() {
            return;
        }
        seat.state.store(AWAY, Ordering::SeqCst);
        wait_for_start();
    }
}

/// Wait until no thread has the world stopped.
#[cold]
fn wait_for_start() {
    let over = || STOPPER.load(Ordering::SeqCst) == 0;
    for _ in 0..200 {
        if over() {
            return;
        }
        std::hint::spin_loop();
    }
    let bell = bell();
    let mut starts = bell.starts.lock();
    while !over() {
        // (Timed, should the one that starts the world be gone: see
        // [`reinit_after_fork_in_child`].)
        bell.started.wait_for(&mut starts, Duration::from_millis(5));
    }
}

/// Threads run without the GIL from here on: the calling thread, which may
/// hold guards it took before, says that it's in.
pub(crate) fn threads_run_free() {
    MINE.with(|m| {
        if m.guards.get() > 0 {
            m.seat().state.store(IN, Ordering::SeqCst);
        }
    });
}

/// A safe point of the calling thread's: it waits here if another has the
/// world stopped, or is about to. Not with a cell borrowed: the other could
/// want it.
#[cold]
pub(crate) fn stand_still() {
    let stopper = STOPPER.load(Ordering::SeqCst);
    if stopper == 0 || stopper == crate::sync::current_cell_id() || crate::sync::cell_guards_live()
    {
        return;
    }
    if FORGET.load(Ordering::SeqCst) {
        crate::free_loop::forget();
    }
    // (As before the GIL is given up: the other may look at the frames.)
    crate::builtins::sync_frame_spine();
    wait_here();
}

fn wait_here() {
    MINE.with(|m| {
        if m.guards.get() == 0 {
            return;
        }
        let seat = m.seat();
        seat.state.store(AWAY, Ordering::SeqCst);
        wait_for_start();
        come_in(seat);
    });
}

/// Whether the calling thread has the world stopped.
#[inline]
pub(crate) fn stopped_here() -> bool {
    let stopper = STOPPER.load(Ordering::Relaxed);
    stopper != 0 && stopper == crate::sync::current_cell_id()
}

/// The world standing still, until this is dropped.
#[must_use]
pub(crate) struct Stopped {
    /// Whether dropping this starts it (not where there are no threads to
    /// stop, or where the calling thread had stopped them already).
    starts: bool,
}

impl Drop for Stopped {
    fn drop(&mut self) {
        if self.starts {
            start();
        }
    }
}

fn start() {
    crate::hot_gates::clear(crate::hot_gates::STOP_THREADS);
    STOPPER.store(0, Ordering::SeqCst);
    let bell = bell();
    *bell.starts.lock() += 1;
    bell.started.notify_all();
}

/// Have every other thread stand still. The calling thread is at a safe
/// point (between two operations of the VM's, as where the GIL could be given
/// up). `None`: one of them didn't get to a safe point within `patience`,
/// and they all go on.
pub(crate) fn stop(patience: Duration) -> Option<Stopped> {
    if !crate::gil::free_threading_enabled() || stopped_here() {
        return Some(Stopped { starts: false });
    }
    let me = crate::sync::current_cell_id();
    let mut began = None;
    let mut late = || began.get_or_insert_with(Instant::now).elapsed() > patience;
    while STOPPER
        .compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        // (Another thread stops it, for which this one stands still.)
        if crate::sync::cell_guards_live() {
            return None;
        }
        wait_here();
        if late() {
            return None;
        }
    }
    FORGET.store(patience > A_WHILE, Ordering::SeqCst);
    crate::hot_gates::set(crate::hot_gates::STOP_THREADS);
    let stopped = Stopped { starts: true };
    let mine = MINE.with(|m| m.seat.get());
    let mut p = SEATS.load(Ordering::SeqCst).cast_const();
    while !p.is_null() {
        // SAFETY: seats are never freed.
        let seat = unsafe { &*p };
        let mut spins = 0u32;
        while p != mine && seat.state.load(Ordering::SeqCst) == IN {
            spins += 1;
            if spins < 2000 {
                std::hint::spin_loop();
                continue;
            }
            // (Which starts them again.)
            if late() {
                return None;
            }
            crate::sync::give_way();
        }
        p = seat.next;
    }
    Some(stopped)
}

/// Only the calling thread is left, in a `fork(2)` child.
/// It holds `forgotten` guards less than it took.
pub(crate) fn reinit_after_fork_in_child(forgotten: usize) {
    let mine = MINE.with(|m| {
        let left = m.guards.get().saturating_sub(forgotten as u32);
        m.guards.set(left);
        m.seat.get()
    });
    let mut p = SEATS.load(Ordering::SeqCst).cast_const();
    while !p.is_null() {
        // SAFETY: seats are never freed.
        let seat = unsafe { &*p };
        if p != mine {
            seat.state.store(AWAY, Ordering::SeqCst);
            seat.taken.store(false, Ordering::SeqCst);
        }
        p = seat.next;
    }
    crate::hot_gates::clear(crate::hot_gates::STOP_THREADS);
    STOPPER.store(0, Ordering::SeqCst);
    BELL.store(new_bell(), Ordering::SeqCst);
}
