//! The Global Interpreter Lock — RFC 0024.
//!
//! The interpreter is sub-interpreter-per-thread (PEP 684 / 734
//! shaped) — each OS thread owns its own [`Interpreter`] instance
//! with its own root-level state. A "GIL" therefore degenerates
//! into a per-interpreter coordination primitive rather than the
//! single global lock CPython uses; the API surface CPython
//! exposes (`PyGILState_Ensure` / `_Release`,
//! `PyEval_SaveThread` / `_RestoreThread`,
//! `Py_BEGIN_ALLOW_THREADS` / `Py_END_ALLOW_THREADS`) still
//! makes sense as it controls when blocking system calls can
//! release the lock so other threads in the same interpreter
//! can run.
//!
//! Even with sub-interpreter isolation we keep an "eval breaker"
//! mechanism: a single atomic flag the dispatch loop polls every
//! N opcodes. The breaker is the central hook for:
//!
//! - Pending signal delivery (`KeyboardInterrupt`).
//! - Pending `gc.collect()` requests from other threads.
//! - Pending `_thread.interrupt_main()` requests.
//! - Pending `Thread.join()` exit notifications.
//! - Cooperative GIL drop for blocking-I/O callers.
//!
//! The cost of the check is ~2 ns per opcode (one `Relaxed`
//! atomic load + one branch); under the bench harness this
//! measured at ~0.3% on the existing fixtures. The mechanism
//! is the foundation every future concurrency RFC builds on.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use crate::gil_lock::GilMutexGuard;
use crate::sync::GilLock;

/// Bit flags packed into [`EvalBreaker::flags`].
pub mod flag {
    pub const GIL_DROP_REQUEST: u32 = 1 << 0;
    pub const PENDING_SIGNALS: u32 = 1 << 1;
    pub const PENDING_ASYNC_EXC: u32 = 1 << 2;
    pub const GC_REQUEST: u32 = 1 << 3;
    pub const PENDING_CALL: u32 = 1 << 4;
    pub const SHUTDOWN_REQUEST: u32 = 1 << 5;
    pub const PROFILER_REQUEST: u32 = 1 << 6;
    pub const TRACER_REQUEST: u32 = 1 << 7;
}

/// Coalesced eval-loop interrupt set. The dispatch loop checks
/// `flags.load(Relaxed)` every opcode (cheap) and only enters the
/// cold path (`drain` / `handle`) when something is pending.
#[derive(Debug, Default)]
pub struct EvalBreaker {
    /// Bit-set of [`flag`] entries. Modified with `fetch_or` /
    /// `fetch_and` so multiple threads can request multiple
    /// flags concurrently without losing requests.
    pub flags: AtomicU32,
    /// Cooperative request from `_thread.interrupt_main()` to
    /// raise `KeyboardInterrupt` on the main thread.
    pub interrupt_main: AtomicBool,
    /// Counter incremented on every periodic-release tick so
    /// the eval loop can decide when to yield.
    pub tick: AtomicU64,
    /// Every N instructions, the dispatch loop yields control
    /// to other threads in the same interpreter group. Default
    /// 100; configurable via `sys.setswitchinterval`.
    pub switch_interval_ns: AtomicU64,
    /// Counter of threads waiting on the GIL. The current
    /// holder consults this to decide whether to drop on the
    /// next periodic tick.
    pub waiters: AtomicU32,
    /// Pending call queue size. `Py_AddPendingCall` and friends
    /// push closures here; the breaker drains them at the next
    /// safe point.
    pub pending_calls: AtomicUsize,
}

impl EvalBreaker {
    pub fn new() -> Self {
        Self {
            flags: AtomicU32::new(0),
            interrupt_main: AtomicBool::new(false),
            tick: AtomicU64::new(0),
            switch_interval_ns: AtomicU64::new(5_000_000), // 5ms
            waiters: AtomicU32::new(0),
            pending_calls: AtomicUsize::new(0),
        }
    }

    /// Cheap, hot-path probe. Returns `true` if any flag is
    /// pending. `Relaxed` is correct because the dispatch loop
    /// only needs eventual visibility — the worst case is one
    /// extra opcode of latency before a signal is observed.
    #[inline]
    pub fn pending(&self) -> bool {
        self.flags.load(Ordering::Relaxed) != 0
    }

    pub fn set(&self, flag: u32) {
        self.flags.fetch_or(flag, Ordering::Release);
    }

    pub fn clear(&self, flag: u32) {
        self.flags.fetch_and(!flag, Ordering::Release);
    }

    pub fn is_set(&self, flag: u32) -> bool {
        self.flags.load(Ordering::Acquire) & flag != 0
    }

    /// Drain and return the currently-pending flag set. The set
    /// is cleared atomically.
    pub fn drain(&self) -> u32 {
        self.flags.swap(0, Ordering::AcqRel)
    }

    pub fn request_gil_drop(&self) {
        self.set(flag::GIL_DROP_REQUEST);
    }

    pub fn request_signals(&self) {
        self.set(flag::PENDING_SIGNALS);
    }

    pub fn request_gc(&self) {
        self.set(flag::GC_REQUEST);
    }

    pub fn request_shutdown(&self) {
        self.set(flag::SHUTDOWN_REQUEST);
    }

    pub fn switch_interval(&self) -> Duration {
        Duration::from_nanos(self.switch_interval_ns.load(Ordering::Relaxed))
    }

    pub fn set_switch_interval(&self, d: Duration) {
        self.switch_interval_ns.store(
            d.as_nanos().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
    }

    pub fn add_waiter(&self) {
        self.waiters.fetch_add(1, Ordering::AcqRel);
    }

    pub fn remove_waiter(&self) {
        self.waiters.fetch_sub(1, Ordering::AcqRel);
    }

    pub fn waiter_count(&self) -> u32 {
        self.waiters.load(Ordering::Acquire)
    }
}

/// A pending call queued by `Py_AddPendingCall` or the C-API
/// equivalent. The eval loop drains these at the next safe
/// point.
pub type PendingCall = Box<dyn FnOnce() + Send + 'static>;

/// Per-interpreter GIL state. Each [`Interpreter`] owns one;
/// child threads spawned via `_thread.start_new_thread` see
/// this state through an `Arc<GilState>` clone.
///
/// "GIL" is a slight misnomer in the sub-interpreter-per-thread
/// model — there is no *global* lock — but the ergonomics are
/// the same: a single coordination primitive that controls
/// whether bytecode is currently executing, plus the eval
/// breaker that lets other contexts cooperatively request
/// attention.
/// The blocking primitives live behind `Box`es so that
/// [`reinit_after_fork_in_child`] can replace them with fresh ones at
/// *new heap addresses*. `parking_lot`'s process-global parking table
/// is keyed by primitive address: a parent thread parked on the GIL at
/// `fork(2)` time leaves a ghost queue entry at that address in the
/// child, and rebuilding the lock in place would let the first
/// eventual-fairness hand-off give the lock to the vanished thread —
/// wedging the child forever. Fresh boxes get fresh addresses; the old
/// boxes are leaked so the poisoned addresses are never reused.
#[allow(missing_debug_implementations)]
pub struct GilState {
    /// The reentrant lock guarding bytecode execution within
    /// this interpreter. Acquired at `Interpreter::run_module`
    /// entry, released before blocking I/O via
    /// `allow_threads`, re-acquired on resume.
    pub lock: Box<GilLock>,
    /// Eval-loop interrupt set.
    pub breaker: EvalBreaker,
    /// Native id of the OS thread currently holding the lock,
    /// or zero if no thread holds it.
    pub holder: AtomicU64,
    /// Count of explicit `acquire`s from the C-API (so a
    /// nested `PyGILState_Ensure` / `_Release` pair doesn't
    /// drop the lock prematurely).
    pub depth: AtomicI64,
    /// Monotonic counter bumped on every successful (blocking)
    /// `acquire`. The cooperative hand-off in
    /// [`yield_checkpoint`] reads it before dropping the
    /// GIL and waits for it to advance, proving another thread
    /// actually took the lock before re-acquiring. This is
    /// WeavePy's analogue of CPython's `gil->switch_number`.
    pub switch_number: AtomicU64,
    /// Paired with [`Self::switch_cond`] to implement CPython's
    /// `gil->switch_cond` blocking hand-off: a thread that drops the
    /// GIL for a waiter parks here until [`Self::switch_number`]
    /// advances (proving the waiter took the lock), instead of
    /// burning CPU in a `sched_yield` spin.
    pub switch_mutex: Box<Mutex<()>>,
    pub switch_cond: Box<Condvar>,
    /// How many threads wait on [`Self::switch_cond`]: counted before they
    /// give the lock up, so that whoever takes it next knows to wake them.
    pub yielders: AtomicU32,
    /// Pending-call queue. `EvalBreaker::pending_calls` mirrors
    /// the size for the hot-path probe.
    pub pending: Box<Mutex<Vec<PendingCall>>>,
}

impl Default for GilState {
    fn default() -> Self {
        Self::new()
    }
}

impl GilState {
    pub fn new() -> Self {
        Self {
            lock: Box::new(GilLock::new()),
            breaker: EvalBreaker::new(),
            holder: AtomicU64::new(0),
            depth: AtomicI64::new(0),
            switch_number: AtomicU64::new(0),
            switch_mutex: Box::new(Mutex::new(())),
            switch_cond: Box::new(Condvar::new()),
            yielders: AtomicU32::new(0),
            pending: Box::new(Mutex::new(Vec::new())),
        }
    }

    /// The books that the thread that just took the lock keeps. It alone
    /// writes them while it has the lock, so that none of the updates needs
    /// an atomic read and write: C code that gives the GIL up around a short
    /// call does this each time.
    #[inline]
    fn guard(self: &Arc<Self>, lock: GilMutexGuard<'_>) -> GilGuard {
        let turn = self.switch_number.load(Ordering::Relaxed).wrapping_add(1);
        // (A thread in [`maybe_yield_gil`] that waits to see its lock taken
        // counted itself before it gave the lock up.)
        if self.yielders.load(Ordering::Relaxed) == 0 {
            self.switch_number.store(turn, Ordering::Release);
        } else {
            let _parked = self.switch_mutex.lock();
            self.switch_number.store(turn, Ordering::Release);
            self.switch_cond.notify_all();
        }
        crate::world::enter();
        let me = current_thread_id();
        crate::sync::note_vm_thread(me);
        crate::sync::note_gil_thread(me);
        self.holder.store(me, Ordering::Release);
        let depth = self.depth.load(Ordering::Relaxed);
        self.depth.store(depth + 1, Ordering::Release);
        if depth == 0 {
            crate::sync::gil_taken();
        }
        // We must hold the parking_lot guard for the lifetime
        // of the GilGuard. Stash a transmuted-lifetime guard
        // inside the result, paired with the state that has the lock.
        // SAFETY: extending the guard's lifetime to 'static is
        // sound because (a) the state is the process's own, which lives
        // on, or is stored in the returned guard, so that its lock
        // outlives every guard, and (b) the guard's Drop releases before
        // the Arc is.
        let lock: GilMutexGuard<'static> = unsafe { std::mem::transmute(lock) };
        GilGuard {
            own: self.unless_global(),
            _lock_guard: Some(lock),
            lock_free: false,
        }
    }

    /// Take the lock, however long that takes.
    #[inline]
    fn lock_long(&self) -> GilMutexGuard<'_> {
        // (Most of the time nobody else has it.)
        match self.lock.try_lock() {
            Some(g) => g,
            None => self.lock_waiting(),
        }
    }

    #[cold]
    fn lock_waiting(&self) -> GilMutexGuard<'_> {
        self.breaker.add_waiter();
        // (A thread that lets another go on, by a lock's release or a
        // queue's item, as a rule waits itself soon after.)
        if let Some(g) =
            crate::sync::watch_briefly(crate::sync::Watch::Gil, || self.lock.try_lock())
        {
            self.breaker.remove_waiter();
            return g;
        }
        // Timed parked waits in a loop rather than a single untimed
        // `lock()`, mirroring CPython's `take_gil` (`COND_TIMED_WAIT` on
        // `gil->cond`). Untimed parking is not robust in a `fork(2)`
        // child: a wakeup lost to the inherited parking-table state
        // would wedge the waiter forever, whereas a timed wait re-checks
        // the lock word each interval and self-heals
        // (`test_threading.test_3_join_in_forked_from_thread`).
        let guard = loop {
            if let Some(g) = self.lock.try_lock_for(Duration::from_millis(50)) {
                break g;
            }
        };
        self.breaker.remove_waiter();
        guard
    }

    /// A handle for a guard to keep, but for the process's own state, which
    /// lives on: its count needn't move with each guard.
    #[inline]
    fn unless_global(self: &Arc<Self>) -> Option<Arc<Self>> {
        (!Arc::ptr_eq(self, global_gil_ref())).then(|| Arc::clone(self))
    }

    /// Acquire the GIL on behalf of the calling thread. Returns
    /// a guard that releases on drop.
    pub fn acquire(self: &Arc<Self>) -> GilGuard {
        // RFC 0076 WS11: free-threaded mode skips the lock entirely.
        // The guard is a no-op token — threads run concurrently and
        // rely on `Arc` refcounts + per-cell `GilCell` locks. Checked
        // per-acquire (not cached) so an extension re-enabling the
        // GIL mid-run takes effect on the next acquire.
        if free_threading_enabled() {
            crate::world::enter();
            crate::sync::unguard_cells_for_threads();
            crate::sync::note_gil_thread(current_thread_id());
            return GilGuard {
                own: self.unless_global(),
                _lock_guard: None,
                lock_free: true,
            };
        }
        let lock = self.lock_long();
        self.guard(lock)
    }

    /// [`Self::acquire`], giving up after `timeout`.
    pub(crate) fn acquire_within(self: &Arc<Self>, timeout: Duration) -> Option<GilGuard> {
        if free_threading_enabled() {
            return Some(self.acquire());
        }
        let lock = match self.lock.try_lock() {
            Some(g) => g,
            None => {
                self.breaker.add_waiter();
                let lock = self.lock.try_lock_for(timeout);
                self.breaker.remove_waiter();
                lock?
            }
        };
        Some(self.guard(lock))
    }

    /// Try to acquire without blocking.
    pub fn try_acquire(self: &Arc<Self>) -> Option<GilGuard> {
        if free_threading_enabled() {
            crate::world::enter();
            return Some(GilGuard {
                own: self.unless_global(),
                _lock_guard: None,
                lock_free: true,
            });
        }
        let lock = self.lock.try_lock()?;
        Some(self.guard(lock))
    }

    /// Whether the calling thread currently holds the GIL.
    pub fn current_holder(&self) -> u64 {
        self.holder.load(Ordering::Acquire)
    }

    /// Push a closure to be drained by the eval loop. Used by
    /// `Py_AddPendingCall` and by `_thread.interrupt_main`.
    pub fn push_pending_call<F: FnOnce() + Send + 'static>(&self, f: F) {
        let mut q = self.pending.lock();
        q.push(Box::new(f));
        self.breaker.pending_calls.fetch_add(1, Ordering::AcqRel);
        self.breaker.set(flag::PENDING_CALL);
    }

    /// Pop and run all pending calls. Called from the eval loop
    /// when [`EvalBreaker::flags`] has [`flag::PENDING_CALL`]
    /// set.
    pub fn drain_pending_calls(&self) {
        let mut take = Vec::new();
        {
            let mut q = self.pending.lock();
            std::mem::swap(&mut take, &mut *q);
        }
        let n = take.len();
        for f in take {
            f();
        }
        self.breaker.pending_calls.fetch_sub(n, Ordering::AcqRel);
    }

    /// Bump the periodic tick counter. Called from the
    /// dispatch loop every fixed number of opcodes (default
    /// 100). When the counter rolls past the switch interval
    /// AND another thread is waiting, the holder yields.
    #[inline]
    pub fn tick(self: &Arc<Self>) -> bool {
        let n = self.breaker.tick.fetch_add(1, Ordering::Relaxed);
        if n.wrapping_rem(100) == 0 && self.breaker.waiter_count() > 0 {
            self.breaker.request_gil_drop();
            return true;
        }
        false
    }
}

/// RAII guard returned by [`GilState::acquire`].
#[allow(missing_debug_implementations)]
pub struct GilGuard {
    /// The state that has the lock, if it isn't the process's own (see
    /// [`global_gil`]).
    own: Option<Arc<GilState>>,
    /// Holds the underlying parking_lot guard. `None` only
    /// briefly while `allow_threads` is borrowing it out —
    /// or permanently for a free-threaded (`lock_free`) guard.
    _lock_guard: Option<GilMutexGuard<'static>>,
    /// RFC 0076 WS11: a guard handed out under `-X gil=0` holds no
    /// lock and must skip the holder/depth bookkeeping on drop.
    lock_free: bool,
}

impl GilGuard {
    pub fn state(&self) -> &Arc<GilState> {
        self.own.as_ref().unwrap_or_else(|| global_gil_ref())
    }

    /// Run a closure with the GIL released. Restores the GIL
    /// before returning. Used by blocking-I/O paths to let
    /// other threads run while the calling thread is in a
    /// system call.
    #[allow(clippy::used_underscore_binding)]
    pub fn allow_threads<R>(&mut self, f: impl FnOnce() -> R) -> R {
        if self.lock_free {
            // Free-threaded guard: no lock to release or re-take.
            return crate::world::away(f);
        }
        let saved = self.state().depth.load(Ordering::Acquire);
        // Drop the lock guard, run the closure, then re-acquire.
        let guard = self._lock_guard.take();
        drop(guard);
        self.state().holder.store(0, Ordering::Release);
        let (result, new_guard) = crate::world::away(|| (f(), self.state().lock_long()));
        self.state()
            .holder
            .store(current_thread_id(), Ordering::Release);
        // SAFETY: as in `GilState::guard`.
        let static_guard: GilMutexGuard<'static> = unsafe { std::mem::transmute(new_guard) };
        self._lock_guard = Some(static_guard);
        // Returning from a blocking release is a fresh contiguous hold:
        // restart the switch-interval clock (CPython gives a thread that
        // just took the GIL the full interval before the next hand-off).
        note_gil_acquired();
        debug_assert_eq!(saved, self.state().depth.load(Ordering::Acquire));
        result
    }
}

impl Drop for GilGuard {
    fn drop(&mut self) {
        crate::world::leave();
        if self.lock_free {
            // Never touched holder/depth on acquire.
            return;
        }
        // (Still under the lock: the field that releases it drops after
        // this body, and only a thread that has it writes these.)
        let state = self.state();
        let depth = state.depth.load(Ordering::Relaxed) - 1;
        state.depth.store(depth, Ordering::Release);
        if depth == 0 {
            crate::sync::gil_given_up();
            state.holder.store(0, Ordering::Release);
        }
    }
}

// ---------------------------------------------------------------------------
// RFC 0076 WS11 — the free-threading runtime mode.
//
// One binary, no second ABI: `-X gil=0` / `PYTHON_GIL=0` starts the
// interpreter with the *global* serialization disabled. The heap is
// already safe without it (`sync::Rc = Arc`, and every container cell
// is a `GilCell` with its own reentrant mutex); what the mode changes
// is *scheduling*: bytecode threads run concurrently instead of
// handing one lock around. The flag is process-wide, decided at
// startup before the second thread can exist, and readable from the
// hot path with one relaxed load.
//
// A C extension that does not declare free-threading support
// (`Py_mod_gil_not_used`) re-enables the GIL at import time with a
// `RuntimeWarning`, matching CPython 3.13t (`gil_reenabled` below).
// ---------------------------------------------------------------------------

static FREE_THREADING: AtomicBool = AtomicBool::new(false);
static GIL_REENABLED: AtomicBool = AtomicBool::new(false);
static FT_FORCED: AtomicBool = AtomicBool::new(false);

/// Enable/disable the free-threading mode. Called once at startup by
/// the CLI's `-X gil` / `PYTHON_GIL` handling (and by
/// `Py_InitializeFromInitConfig` for `SetInt("gil", 0)`), before
/// worker threads exist.
///
/// The mode takes effect once there is a second thread (see
/// [`second_thread_comes`]).
pub fn set_free_threading(enabled: bool) {
    FREE_THREADING.store(enabled, Ordering::Release);
    if enabled {
        GIL_REENABLED.store(false, Ordering::Release);
    }
}

/// Whether threads run without the GIL now: the mode was asked for, no
/// extension brought the GIL back, and there is, or was, more than one
/// thread.
static THREADS_FREE: AtomicBool = AtomicBool::new(false);

/// A thread is about to be started, or one that the VM didn't start has just
/// taken the GIL. Until then a process under `-X gil=0` runs as any other,
/// its one thread with the GIL, all that relies on it (the compilers and the
/// core loop, plain reference counts, reads without a borrow) included; from
/// here on it runs without. The caller is the only thread that runs Python
/// now, and is between two operations of the VM's, as in any call: code that
/// is compiled, or in the core loop, leaves at its next look at the gates,
/// as when a tracer is set.
pub(crate) fn second_thread_comes() {
    if gil_enabled() || THREADS_FREE.swap(true, Ordering::SeqCst) {
        return;
    }
    crate::world::threads_run_free();
    crate::sync::unguard_cells_for_threads();
    crate::hot_gates::set(crate::hot_gates::THREADS_FREE);
    crate::trace::threads_free_changed();
}

/// The calling thread has joined every other: what [`second_thread_comes`]
/// did is undone, if that can be.
pub(crate) fn threads_are_gone() {
    // (Without the gate threads never ran free. Where an extension brought the
    // GIL back, it's up still: threads that were running took no lock.)
    if crate::hot_gates::load() & crate::hot_gates::THREADS_FREE == 0
        || !crate::sync::only_thread(current_thread_id())
    {
        return;
    }
    crate::free_loop::forget();
    crate::gc_trace::threads_are_gone();
    THREADS_FREE.store(false, Ordering::SeqCst);
    crate::types::drop_old_tables();
    // (The guards taken meanwhile have no lock.)
    let held = GIL_GUARD_STACK.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let n = held.len();
    drop(held);
    let gil = global_gil();
    let fresh = (0..n).map(|_| gil.acquire()).collect();
    GIL_GUARD_STACK.with(|cell| *cell.borrow_mut() = fresh);
    crate::sync::guard_cells_again();
    crate::hot_gates::clear(crate::hot_gates::THREADS_FREE);
    crate::hot_gates::bump_loop_gen();
    crate::trace::threads_free_changed();
}

/// Mark the mode as forced by `PYTHON_GIL=0` in the environment:
/// importing a non-declaring extension still warns, but the GIL stays
/// off (CPython 3.13t's documented override semantics). `-X gil=0`
/// alone is *not* forced — the extension contract re-enables.
pub fn set_free_threading_forced(forced: bool) {
    FT_FORCED.store(forced, Ordering::Release);
}

/// Whether threads run without the GIL *right now* (the mode was requested,
/// no non-declaring extension re-enabled the GIL, and there has been a
/// second thread: see [`second_thread_comes`]).
#[inline]
pub fn free_threading_enabled() -> bool {
    THREADS_FREE.load(Ordering::Relaxed)
}

/// Whether the process has a GIL, as `sys._is_gil_enabled()` tells: whatever
/// threads there are.
pub fn gil_enabled() -> bool {
    !FREE_THREADING.load(Ordering::Relaxed) || GIL_REENABLED.load(Ordering::Relaxed)
}

/// Whether `-X gil=0` / `PYTHON_GIL=0` was requested at startup
/// (regardless of a later extension re-enable).
pub fn free_threading_requested() -> bool {
    FREE_THREADING.load(Ordering::Relaxed)
}

/// A non-declaring C extension was imported under `gil=0`: re-enable
/// the GIL for the rest of the process (CPython 3.13t's contract).
/// Returns `true` when the caller should emit the `RuntimeWarning`
/// naming the module (first non-declaring import). Under
/// `PYTHON_GIL=0` (forced) the warning still fires once, but the GIL
/// stays disabled.
pub fn reenable_gil_for_extension() -> bool {
    if !free_threading_requested() {
        return false;
    }
    if FT_FORCED.load(Ordering::Acquire) {
        static WARNED: AtomicBool = AtomicBool::new(false);
        return !WARNED.swap(true, Ordering::AcqRel);
    }
    let first = !GIL_REENABLED.swap(true, Ordering::AcqRel);
    THREADS_FREE.store(false, Ordering::SeqCst);
    first
}

/// Whether an extension re-enabled the GIL (for diagnostics and
/// `sys._is_gil_enabled()` truthfulness).
pub fn gil_reenabled_by_extension() -> bool {
    GIL_REENABLED.load(Ordering::Acquire)
}

/// Process-wide GIL singleton. Accessed by the C-API
/// (`PyGILState_*` / `PyEval_SaveThread` / `PyEval_RestoreThread`)
/// and by the eval breaker. Now (after RFC 0025) genuinely
/// process-wide — every thread spawned by `_thread.start_new_thread`
/// shares this lock, so bytecode execution is serialised across
/// the entire interpreter, which is what makes the shared-heap
/// invariant ("mutations on `list` visible across threads") sound
/// without atomic refcounts.
pub fn global_gil() -> Arc<GilState> {
    global_gil_ref().clone()
}

/// [`global_gil`] by reference: no count traffic on the shared handle
/// (the hand-off checkpoints read it constantly).
#[inline]
pub fn global_gil_ref() -> &'static Arc<GilState> {
    use std::sync::OnceLock;
    static GLOBAL: OnceLock<Arc<GilState>> = OnceLock::new();
    GLOBAL.get_or_init(|| Arc::new(GilState::new()))
}

/// CPython `_PyEval_ReInitThreads` / `PyOS_AfterFork_Child`: rebuild the
/// GIL in a `fork(2)` child.
///
/// After a fork from a multi-threaded process only the forking thread
/// survives, but the GIL's `parking_lot` primitives were duplicated
/// mid-flight. The GIL `ReentrantMutex` carries the PARKED bit for the
/// sibling threads that were blocked in [`GilState::acquire`] at fork
/// time, the eval breaker still counts them as waiters, and
/// `parking_lot`'s process-global parking-lot table references their
/// now-gone `ThreadParker`s. The first hand-off in the child
/// ([`maybe_yield_gil`] / [`allow_threads_then`] releasing the lock) then
/// walks `parking_lot`'s unpark path into a vanished peer and the child
/// wedges forever — `test_threading.test_reinit_tls_after_fork` forks
/// from 16 threads, and any child that loses this race never reaches its
/// `os._exit`, so the parent's `waitpid` times out.
///
/// Rebuild from scratch: abandon the inherited guard stack *without*
/// unlocking the poisoned lock, overwrite the lock and hand-off
/// primitives with fresh ones, zero the breaker, and re-take the fresh
/// lock for this lone surviving thread.
pub fn reinit_after_fork_in_child() {
    let gil = global_gil();
    // 1. Abandon the inherited guards without running their `Drop`:
    //    dropping a `GilGuard` unlocks the inherited (poisoned)
    //    `ReentrantMutex`, and `parking_lot`'s unlock-slow path would try
    //    to hand the lock to one of the vanished peers. `mem::forget`
    //    leaks one `Arc<GilState>` refcount per held guard — negligible,
    //    and the alternative (unlocking) deadlocks.
    let held: Vec<GilGuard> = GIL_GUARD_STACK.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let depth = held.len();
    for g in held {
        std::mem::forget(g);
    }
    crate::world::reinit_after_fork_in_child(depth);
    // 2. Replace the `parking_lot` primitives with pristine ones at *fresh
    //    heap addresses*. `parking_lot` keys its process-global parking
    //    table by primitive address, and the inherited table still holds
    //    queue entries for the parent's threads that were parked on these
    //    primitives at fork time. Rebuilding a primitive in place would
    //    leave those ghost entries reachable at the same address: the
    //    first eventual-fairness hand-off (`unpark_one` after ~0.5ms of
    //    contention) would dequeue a vanished thread's `ThreadParker` and
    //    hand the lock to nobody, wedging every real waiter forever
    //    (`test_threading.test_3_join_in_forked_from_thread` — the child's
    //    `Thread.start()` + the new worker's bootstrap are exactly two
    //    contending threads). Boxing gives each replacement a new address
    //    with no parking-table history; `ptr::write` over the box pointers
    //    leaks the old allocations so the poisoned addresses are never
    //    reused by another lock.
    // SAFETY: sole surviving thread post-fork; the `Arc` keeps the
    // allocation alive for the duration of the writes.
    let p = Arc::as_ptr(&gil).cast_mut();
    unsafe {
        std::ptr::write(&raw mut (*p).lock, Box::new(GilLock::new()));
        std::ptr::write(&raw mut (*p).switch_mutex, Box::new(Mutex::new(())));
        std::ptr::write(&raw mut (*p).switch_cond, Box::new(Condvar::new()));
        std::ptr::write(&raw mut (*p).pending, Box::new(Mutex::new(Vec::new())));
    }
    // 3. Reset the hand-off bookkeeping. No peers remain: no waiters, no
    //    queued pending calls, no drop request.
    gil.breaker.waiters.store(0, Ordering::Release);
    gil.breaker.pending_calls.store(0, Ordering::Release);
    gil.breaker.flags.store(0, Ordering::Release);
    gil.holder.store(0, Ordering::Release);
    gil.depth.store(0, Ordering::Release);
    gil.switch_number.store(0, Ordering::Release);
    gil.yielders.store(0, Ordering::Release);
    // 4. The forking thread is now this process's only — and therefore
    //    main — thread, so signal handling must run here (CPython resets
    //    the runtime's main thread in the child).
    MAIN_THREAD_ID.store(current_thread_id(), Ordering::Release);
    // 5. Re-take the fresh GIL, restoring the guard-stack depth the caller
    //    held before the fork so the unwinding eval loop stays balanced.
    let mut fresh = Vec::with_capacity(depth.max(1));
    for _ in 0..depth {
        fresh.push(gil.acquire());
    }
    GIL_GUARD_STACK.with(|cell| *cell.borrow_mut() = fresh);
    note_gil_acquired();
}

// ---------------------------------------------------------------------------
// Main-thread identification — RFC 0039.
//
// Simulated signals (`_thread.interrupt_main`, `signal.raise_signal`)
// are always *handled* on the main thread, mirroring CPython's
// `PyErr_CheckSignals`. The dispatch loop drains tripped signals only
// when it's running on the main thread, so we record that thread's OS
// id once and compare against it cheaply.
// ---------------------------------------------------------------------------

/// OS id of the thread that runs `__main__` — where signal handlers
/// run. Zero until [`mark_main_thread`] records it.
static MAIN_THREAD_ID: AtomicU64 = AtomicU64::new(0);

/// Record the calling OS thread as the main Python thread. Idempotent:
/// the first caller (the thread that enters `run_module`) wins, so
/// re-entrant `run_module` calls (the in-process conformance runner)
/// don't reassign it.
pub fn mark_main_thread() {
    let me = current_thread_id();
    let _ = MAIN_THREAD_ID.compare_exchange(0, me, Ordering::AcqRel, Ordering::Relaxed);
}

/// Whether the calling thread is the main Python thread. Used to gate
/// signal-handler delivery to the main thread. If no main thread has
/// been marked yet (`mark_main_thread` never ran), treats the caller as
/// main so a bare interpreter embedding still services signals.
pub fn is_main_thread() -> bool {
    let main = MAIN_THREAD_ID.load(Ordering::Acquire);
    main == 0 || main == current_thread_id()
}

/// The recorded main-thread OS id (0 if never marked). The main
/// thread's public ident (`threading.get_ident()`) is this value.
pub fn main_thread_id() -> u64 {
    MAIN_THREAD_ID.load(Ordering::Acquire)
}

// RFC 0025: a thread-local stack of `GilGuard`s, owned per-OS-thread.
// Both the C-API's `PyGILState_Ensure` / `PyEval_SaveThread` and the
// VM's worker-thread entry pre-push their guard here so any Rust
// path inside the dispatch loop (`allow_threads_then` below) can
// pop, drop, run a blocking call, and re-acquire — without needing
// the original guard handle.
//
// `RefCell` is the `crate::sync::RefCell` (`GilCell`), not `std`'s,
// because `GilGuard` itself is `!Send`. The cell is thread-local,
// so cross-thread access is impossible and the `Send` bound on
// `GilCell`'s `Sync` impl never fires.
//
// We hide it behind plain `std::thread_local!` because the values
// involve a non-`Send` `parking_lot::ReentrantMutexGuard` which
// std's `thread_local!` is happy to host (the cell is dropped on
// thread exit).
std::thread_local! {
    static GIL_GUARD_STACK: std::cell::RefCell<Vec<GilGuard>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Push a freshly-acquired [`GilGuard`] onto the current thread's
/// guard stack. Called by every entry point that takes the GIL
/// (the C-API's `PyGILState_Ensure`, the VM worker thread's
/// `start_new_thread` body, embedders that wrap `run_module` etc.).
pub fn push_gil_guard(g: GilGuard) {
    GIL_GUARD_STACK.with(|cell| cell.borrow_mut().push(g));
}

/// Register the calling thread's guard stack for destruction now, ahead
/// of its other thread-locals. A thread's destructors run in the reverse
/// of the order its thread-locals were first used, so a guard a thread
/// leaves on a stack armed first keeps the GIL through every other
/// destructor of that thread, and gives it back in the stack's own.
pub(crate) fn arm_guard_stack() {
    let _ = GIL_GUARD_STACK.try_with(|_| ());
}

/// Pop and return the top guard. Returns `None` when the calling
/// thread doesn't hold the GIL through this stack.
pub fn pop_gil_guard() -> Option<GilGuard> {
    GIL_GUARD_STACK.with(|cell| cell.borrow_mut().pop())
}

/// [`current_thread_holds_gil`] for a caller that may run in a
/// thread-local destructor (`false` once the guard stack is gone).
pub(crate) fn try_current_thread_holds_gil() -> bool {
    GIL_GUARD_STACK
        .try_with(|cell| cell.try_borrow().is_ok_and(|v| !v.is_empty()))
        .unwrap_or(false)
}

/// Whether the calling thread owns the GIL's lock, through the guard
/// stack or not (a thread-local destructor's own acquire, say).
pub(crate) fn holds_gil_lock() -> bool {
    global_gil_ref().lock.is_owned_by_current_thread()
}

/// `True` if the calling thread holds the GIL via this stack.
pub fn current_thread_holds_gil() -> bool {
    GIL_GUARD_STACK.with(|cell| !cell.borrow().is_empty())
}

/// Hold the GIL for a scope: take it (on the guard stack, so the
/// cooperative hand-off can still pass it on) unless the calling thread
/// already holds it. The returned [`GilScope`] gives it back on drop.
///
/// Every thread that touches VM objects must hold the GIL, not only the
/// one running bytecode: the cycle collector is process-wide, and a
/// collection on one thread reads every tracked object, including
/// another interpreter's, without taking their cells' borrows. Code that
/// builds, mutates or releases objects outside an eval loop -- an
/// embedder constructing or dropping an [`crate::Interpreter`], a
/// thread's teardown, a native unit test -- holds one of these.
pub fn hold_gil() -> GilScope {
    let mut scope = GilScope::idle();
    scope.engage();
    scope
}

/// The GIL held for a scope (see [`hold_gil`]).
#[derive(Debug, Default)]
#[must_use = "the GIL is released when the scope is dropped"]
pub struct GilScope {
    /// Whether this scope pushed a guard it must pop.
    engaged: bool,
}

impl GilScope {
    /// A scope that holds nothing until [`Self::engage`]d.
    pub const fn idle() -> Self {
        Self { engaged: false }
    }

    /// Take the GIL unless this scope or the calling thread already holds
    /// it.
    pub fn engage(&mut self) {
        if self.engaged {
            return;
        }
        // (`try_with`: an interpreter may be dropped by a thread-local
        // destructor, after this thread's guard stack is gone; there is
        // nothing to push the guard onto then, and no bytecode can run.)
        let held = GIL_GUARD_STACK.try_with(|cell| !cell.borrow().is_empty());
        if held != Ok(false) {
            return;
        }
        push_gil_guard(global_gil_ref().acquire());
        note_gil_acquired();
        self.engaged = true;
    }
}

impl Drop for GilScope {
    fn drop(&mut self) {
        if self.engaged {
            leave_gil();
        }
    }
}

/// Give up the calling thread's innermost hold on the GIL, if it has one:
/// what [`hold_gil`]'s scope does at its end, for one that was forgotten.
pub fn leave_gil() {
    // This thread may touch objects after its outermost scope (an embedder
    // reading a result): with other threads running, counts are atomic from
    // here on.
    crate::sync::counts_leave_gil();
    // The cooperative hand-off may have replaced the stack's guards
    // meanwhile, but it restores as many as it took.
    drop(GIL_GUARD_STACK.try_with(|cell| cell.borrow_mut().pop()));
}

/// A thread-local value that holds objects, released under the GIL when
/// its thread exits.
///
/// A thread's destructors run after it has given the GIL back (and after
/// its guard stack may be gone), so a cache that holds the last reference
/// to a tracked object would otherwise free it while another thread's
/// collection reads it. The destructor takes the GIL directly, without
/// the guard stack, for the length of the release. If the GIL stays busy
/// for [`EXIT_GIL_WAIT`] (another thread blocked while holding it), the
/// value is leaked instead: a thread's exit, or the process's, must not
/// hang on it.
pub(crate) struct ReleaseUnderGil<T>(std::mem::ManuallyDrop<T>);

/// How long a thread-local destructor waits for the GIL (see
/// [`ReleaseUnderGil`]).
const EXIT_GIL_WAIT: Duration = Duration::from_secs(1);

impl<T> ReleaseUnderGil<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(std::mem::ManuallyDrop::new(value))
    }
}

impl<T> std::ops::Deref for ReleaseUnderGil<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> Drop for ReleaseUnderGil<T> {
    fn drop(&mut self) {
        let gil = global_gil_ref();
        let _guard = if gil.lock.is_owned_by_current_thread() {
            None
        } else {
            match gil.acquire_within(EXIT_GIL_WAIT) {
                Some(guard) => Some(guard),
                None => return,
            }
        };
        // SAFETY: dropped exactly once, here.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.0) };
    }
}

/// What a thread does before it releases the GIL to block: other threads
/// may look at its frames meanwhile, so lean activations waiting for their
/// shells and lazily running ones get them first. With no other thread (a
/// second thread is recorded before it starts) and no dump armed, nothing can look until this thread runs again, and whatever
/// looks then makes the spine whole first (an event loop's `select` blocks
/// once a step). Every release of the GIL by a thread with frames goes
/// through here (C code's `PyEval_SaveThread` too).
#[inline]
pub fn before_gil_release() {
    if crate::sync::threads_started() || crate::stdlib::faulthandler_mod::may_read_frames() {
        crate::builtins::sync_frame_spine();
    }
}

/// RFC 0025: drop the GIL, run `f`, re-acquire the GIL, then
/// return `f`'s result. Used by every blocking-I/O / lock-acquire
/// path that would otherwise prevent other threads from running.
///
/// If the current thread doesn't hold the GIL via the guard
/// stack (`push_gil_guard` was never called), this is a plain
/// passthrough — useful for unit tests and for the cooperative
/// single-thread path where the GIL isn't engaged.
///
/// This is the Rust-side spelling of `Py_BEGIN_ALLOW_THREADS …
/// Py_END_ALLOW_THREADS`. The C-API macros' expansion
/// (`PyEval_SaveThread()` / `PyEval_RestoreThread()`) lands here.
pub fn allow_threads_then<R>(f: impl FnOnce() -> R) -> R {
    before_gil_release();
    // (As good as always it's one guard, whose place is used again.)
    let one = GIL_GUARD_STACK.with(|cell| {
        let mut held = cell.borrow_mut();
        (held.len() == 1).then(|| held.pop()).flatten()
    });
    if let Some(one) = one {
        drop(one);
        let result = f();
        push_gil_guard(global_gil_ref().acquire());
        note_gil_acquired();
        return result;
    }
    // Pop every guard we currently hold (a worker calls
    // `start_new_thread` -> builtin -> `allow_threads_then` with
    // exactly one guard; nested cases pop them all).
    let popped: Vec<GilGuard> =
        GIL_GUARD_STACK.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let count = popped.len();
    drop(popped);
    let result = f();
    // Re-acquire one guard per popped one so callers further up
    // the stack still see their guards on return.
    let gil = global_gil();
    let mut fresh = Vec::with_capacity(count);
    for _ in 0..count {
        fresh.push(gil.acquire());
    }
    GIL_GUARD_STACK.with(|cell| *cell.borrow_mut() = fresh);
    // Returning from a blocking release is a fresh contiguous hold:
    // restart the switch-interval clock.
    note_gil_acquired();
    result
}

/// How many dispatch-loop opcodes elapse between cooperative GIL
/// hand-off checks. CPython switches on a 5ms wall-clock interval;
/// we approximate with an opcode countdown that's cheap to test in
/// the hot path.
///
/// RFC 0059 WS2: the countdown lives as a plain (non-atomic) field on
/// each `Interpreter` — only the GIL holder executes bytecode, so a
/// per-interpreter counter preserves the "check every ~128 opcodes"
/// cadence while replacing RFC 0058's process-global atomic RMW per
/// instruction with a register decrement. The field persists across
/// nested frame activations, so deep call chains where every frame
/// runs only a few instructions still hit the checkpoint on cadence.
pub const GIL_CHECK_INTERVAL: u32 = 128;

std::thread_local! {
    /// When this holder first *noticed* a waiter at a checkpoint (RFC
    /// 0077 Phase II), for CPython's *time-based* switch interval: a thread
    /// keeps the GIL for `sys.setswitchinterval()` (default 5ms) from then,
    /// instead of handing off every [`GIL_CHECK_INTERVAL`] opcodes. The
    /// clock is cleared on every (re)acquire, so that a holder that has let
    /// a waiter wait that long has held the GIL that long too.
    ///
    /// Without this gate WeavePy switched threads ~1000× more often than
    /// CPython (every 128 opcodes vs every 5ms), which widened the window
    /// for the inherently-non-atomic Python-level `x += 1` / `x -= 1` on a
    /// shared object to the point where `test_multiprocessing`'s
    /// `test_release_task_refs` (a `CountedObject.n_instances -= 1` in
    /// `__del__` racing an unpickle's `__new__` increment across the pool's
    /// result-handler thread and the main thread) lost an update ~1 run in
    /// 3. CPython's GIL holds for the full interval between switches, so the
    /// two bytecode triples never interleave in practice; this matches that.
    ///
    /// CPython's `take_gil` measures the switch interval
    /// from the waiter's side: a waiter parks for `switchinterval`, and
    /// only then raises `gil_drop_request`. Measuring from the holder's
    /// acquisition instead let a long-running holder yield the moment a
    /// waiter appeared — a `Future.result()` waiter woken by
    /// `set_result` could slip in before the worker reached
    /// `_idle_semaphore.release()` and `work_queue.get()`, spinning a
    /// second thread (test_concurrent_futures' InterpreterPoolExecutor
    /// `test_idle_thread_reuse`). Cleared when the waiter count drops to
    /// zero and on every (re)acquire.
    static WAITER_SEEN_SINCE: std::cell::Cell<Option<std::time::Instant>> =
        const { std::cell::Cell::new(None) };

    /// Depth of nested "no cooperative GIL hand-off" critical sections
    /// on this thread. While `> 0`, [`maybe_yield_gil`] refuses to drop
    /// the GIL at a periodic checkpoint.
    ///
    /// RFC 0039 (WS5): a [`crate::sync::GilCell`] borrow holds the
    /// cell's reentrant mutex for the borrow's whole lifetime. If the
    /// GIL were handed off while that mutex is held — e.g. a
    /// `set.add(x)` / `d[k] = v` that runs a Python `__hash__`/`__eq__`
    /// mid-insert — another thread could take the GIL and then block
    /// forever on the *same* cell's mutex inside `try_borrow_mut`
    /// (a GIL ↔ cell-mutex lock inversion). The holder, parked waiting
    /// to re-acquire the GIL, never finishes the insert nor releases the
    /// borrow, so every thread (and even a daemon watchdog) starves.
    ///
    /// Re-entrant container hash/eq therefore run inside one of these
    /// sections, so the insert completes atomically with respect to
    /// thread switches — matching the observable result CPython
    /// produces. Blocking releases ([`allow_threads_then`]) are
    /// deliberately *unaffected*: a `__hash__` that waits on a
    /// `threading.Lock` must still drop the GIL so the holder can run.
    static NO_YIELD_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Enter a critical section in which the cooperative per-opcode GIL
/// hand-off is suppressed. Returns a guard that leaves the section on
/// drop; the deferred hand-off resumes at the next checkpoint once the
/// outermost section exits. See [`NO_YIELD_DEPTH`] for the rationale.
#[must_use]
pub fn no_gil_handoff() -> NoYieldGuard {
    NO_YIELD_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
    NoYieldGuard(())
}

#[inline]
fn no_yield_active() -> bool {
    NO_YIELD_DEPTH.with(std::cell::Cell::get) > 0
}

/// Record that the calling thread has just (re)acquired the GIL for a
/// fresh contiguous run, resetting the [`WAITER_SEEN_SINCE`] switch-interval
/// clock. Called from the paths that retake the GIL after a release: the
/// cooperative hand-off re-acquire in [`maybe_yield_gil`] and the
/// blocking-release re-acquire in [`GilGuard::allow_threads`].
#[inline]
pub fn note_gil_acquired() {
    let _ = WAITER_SEEN_SINCE.try_with(|c| c.set(None));
}

/// Whether a waiter has been waiting on this holder for at least the
/// switch interval (CPython's waiter-side `gil_drop_request` timing).
/// The first checkpoint that sees a waiter starts the clock and keeps
/// the GIL; a later checkpoint past the interval reports due.
#[inline]
fn waiter_interval_elapsed() -> bool {
    WAITER_SEEN_SINCE.with(|c| match c.get() {
        Some(since) => since.elapsed() >= global_gil().breaker.switch_interval(),
        None => {
            c.set(Some(std::time::Instant::now()));
            WAITER_CLOCK_ARMED.store(true, Ordering::Relaxed);
            false
        }
    })
}

/// Whether some thread's [`WAITER_SEEN_SINCE`] clock may be running, so
/// the no-waiter fast path of [`maybe_yield_gil`] knows when a reset is
/// owed without reading thread-local state. (A thread's clock is also
/// reset whenever it re-acquires the GIL, see [`note_gil_acquired`].)
static WAITER_CLOCK_ARMED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// RAII guard returned by [`no_gil_handoff`]. Decrements the
/// thread-local critical-section depth on drop.
#[allow(missing_debug_implementations)]
pub struct NoYieldGuard(());

impl Drop for NoYieldGuard {
    fn drop(&mut self) {
        NO_YIELD_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Cooperative GIL hand-off point, called from the bytecode
/// dispatch loop once per instruction.
///
/// RFC 0039 (WS2): without this, a compute-bound thread holds the
/// GIL forever (the only other release path is `allow_threads_then`,
/// reached only on blocking I/O / lock waits). That starves every
/// other thread — `threading.Thread.start()` would hang because the
/// freshly-spawned worker can never acquire the GIL to signal
/// `_started`. Mirrors CPython's `eval_breaker` / `gil_drop_request`
/// switch driven by `sys.setswitchinterval`.
///
/// The dispatch loop counts [`GIL_CHECK_INTERVAL`] opcodes on a plain
/// interpreter-local counter (RFC 0059 WS2) and calls this on expiry;
/// the GIL is only actually dropped when another thread is blocked
/// waiting for it and the switch interval has elapsed.
#[inline]
pub fn yield_checkpoint() {
    if crate::hot_gates::load() & crate::hot_gates::STOP_THREADS != 0 {
        crate::world::stand_still();
    }
    crate::memory_tick_from_countdown();
    maybe_yield_gil();
}

/// Whether a checkpoint would return at once: no thread waits for the
/// GIL and no waiter's clock is armed (see [`maybe_yield_gil`]). An
/// expired countdown then starts over where it ran out.
#[inline]
pub(crate) fn handoff_idle() -> bool {
    global_gil_ref().breaker.waiter_count() == 0 && !WAITER_CLOCK_ARMED.load(Ordering::Relaxed)
}

/// Hand the GIL to a waiting thread, if any. Drops the calling
/// thread's guard stack (releasing the lock), spins briefly so a
/// waiter can take it, then re-acquires. No-op when nobody is
/// waiting or when this thread doesn't hold the GIL via the stack.
fn maybe_yield_gil() {
    // The overwhelmingly common case — nobody is waiting — decided on
    // one atomic load, before any thread-local state is touched.
    let gil = global_gil_ref();
    if gil.breaker.waiter_count() == 0 {
        if WAITER_CLOCK_ARMED.load(Ordering::Relaxed) {
            WAITER_CLOCK_ARMED.store(false, Ordering::Relaxed);
            WAITER_SEEN_SINCE.with(|c| c.set(None));
        }
        return;
    }
    // RFC 0076 WS11: free-threaded mode has nothing to hand off —
    // every thread already runs concurrently on lock-free guards. (But a
    // thread that took the lock before may have one wait for it.)
    if free_threading_enabled() && !holds_gil_lock() {
        return;
    }
    // RFC 0039 (WS5): never hand off the GIL while this thread is in a
    // no-yield critical section — i.e. holding a container's `GilCell`
    // mutex across a re-entrant Python `__hash__`/`__eq__`. Yielding
    // there risks a GIL ↔ cell-mutex deadlock (see `NO_YIELD_DEPTH`).
    // The hand-off simply resumes at the next checkpoint once the
    // section exits, a few opcodes later.
    if no_yield_active() {
        return;
    }
    // RFC 0047 (wave 5): the general form of the same inversion. Any
    // live `GilCell` borrow on this thread (a Rust frame holding a
    // container's cell mutex while re-entering the eval loop — repr,
    // a dunder dispatched from `Object::len`, mirror seeding, …) must
    // block the hand-off: the next GIL holder can touch the same cell
    // and park on its mutex forever while we park waiting for the GIL
    // (pandas' multi-thread `read_csv` wedge). At the *outermost*
    // checkpoint no borrows are live, so normal preemption is
    // unaffected.
    if crate::sync::cell_guards_live() {
        return;
    }
    // CPython hands the GIL off on a wall-clock interval, not an opcode
    // count: the holder runs for ≥ `sys.setswitchinterval()` (default 5ms)
    // before a waiter's `gil_drop_request` takes effect. Honour that here so
    // a short burst of bytecode between checkpoints — e.g. a finalizer's
    // `n_instances -= 1` or an unpickle's `__new__` increment — completes
    // without another thread slipping in mid-`LOAD`/`STORE` and clobbering a
    // shared counter (the `test_release_task_refs` race). The waiter's
    // clock starts at the first checkpoint that sees it since this thread
    // took the GIL, so that the holder has held it for the interval too.
    if !waiter_interval_elapsed() {
        return;
    }
    // The next holder may look at this thread's frames (see
    // `allow_threads_then`).
    crate::builtins::sync_frame_spine();
    let popped: Vec<GilGuard> =
        GIL_GUARD_STACK.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    if popped.is_empty() {
        // No guard on this thread's stack — we're in a nested native
        // context that didn't push one. Nothing to hand off.
        return;
    }
    let count = popped.len();
    let gen = gil.switch_number.load(Ordering::Acquire);
    gil.yielders.fetch_add(1, Ordering::AcqRel);
    drop(popped); // releases the GIL
                  // Park on `switch_cond` until a waiter actually takes the lock
                  // (`switch_number` advances) rather than spinning on `sched_yield`.
                  // This is CPython's `gil->switch_cond` hand-off: cheap to wait,
                  // no CPU burn, and the bounded `wait_for` is a safety net against
                  // a waiter that vanished between the count check and the park.
    {
        let mut guard = gil.switch_mutex.lock();
        while gil.switch_number.load(Ordering::Acquire) == gen && gil.breaker.waiter_count() > 0 {
            if gil
                .switch_cond
                .wait_for(&mut guard, Duration::from_millis(5))
                .timed_out()
            {
                break;
            }
        }
    }
    gil.yielders.fetch_sub(1, Ordering::AcqRel);
    let mut fresh = Vec::with_capacity(count);
    for _ in 0..count {
        fresh.push(gil.acquire());
    }
    GIL_GUARD_STACK.with(|cell| *cell.borrow_mut() = fresh);
    // Fresh contiguous hold: restart the switch-interval clock so this
    // thread now runs for the full interval before yielding again.
    note_gil_acquired();
}

/// Best-effort current-thread native id. Returns the OS thread
/// id on Linux/macOS via `libc::pthread_self`; uses
/// `GetCurrentThreadId` on Windows. The exact representation
/// is opaque; the only invariant is uniqueness within the
/// running process. Cached per thread (RFC 0059): a thread's native
/// id is stable for its lifetime, but deriving it is a dyld-stub call
/// and `GilCell` consults the id on **every** borrow, several times
/// per bytecode instruction. The cache lives in the cell layer's
/// thread-local block ([`crate::sync::CELL_TLS`], RFC 0077 WS3) so a
/// borrow reads it and the live-guard count through one TLS access.
#[inline]
pub fn current_thread_id() -> u64 {
    let cached = crate::sync::CELL_TLS
        .try_with(|t| t.thread_id.get())
        .unwrap_or(0);
    if cached != 0 {
        return cached;
    }
    let id = derive_thread_id();
    // Cache best-effort: during TLS teardown the cell may be gone, in
    // which case every call re-derives — correct, just slower.
    let _ = crate::sync::CELL_TLS.try_with(|t| t.thread_id.set(id));
    id
}

/// Uncached [`current_thread_id`] body — the OS derivation call.
#[cold]
pub(crate) fn derive_thread_id() -> u64 {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
    unsafe {
        let h = libc::pthread_self();
        // pthread_t is opaque; treat it as a pointer for ID
        // purposes. Stable across the thread's lifetime.
        h as usize as u64
    }
    #[cfg(target_os = "windows")]
    unsafe {
        // Windows: use GetCurrentThreadId. Returns DWORD.
        extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        u64::from(GetCurrentThreadId())
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "windows"
    )))]
    {
        // Fallback: hash the std::thread::Thread::id().
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::thread::current().id().hash(&mut h);
        h.finish()
    }
}

// ---------------------------------------------------------------------------
// PyThreadState_SetAsyncExc — cross-thread asynchronous exceptions.
//
// The C API's async-exc gimmick (used by test_threading via
// ctypes.pythonapi): schedule an exception *class* to be raised in
// another thread's eval loop at its next safe point. The store maps
// the public thread ident (`threading.get_ident()`'s value — the
// synthetic worker id, or the native id for the main thread) to the
// pending exception object. The dispatch loop probes
// [`async_exc_pending`] (one relaxed load) every instruction and only
// takes the map lock when something is scheduled somewhere.
// ---------------------------------------------------------------------------

static ASYNC_EXC_COUNT: AtomicUsize = AtomicUsize::new(0);

fn async_exc_map() -> &'static Mutex<std::collections::HashMap<u64, crate::object::Object>> {
    static MAP: std::sync::OnceLock<Mutex<std::collections::HashMap<u64, crate::object::Object>>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Schedule (`Some`) or clear (`None`) a pending async exception for
/// the thread with public ident `ident`. Mirrors CPython's
/// "replace any previously pending exception" semantics.
pub fn set_async_exc(ident: u64, exc: Option<crate::object::Object>) {
    let mut m = async_exc_map().lock();
    if m.remove(&ident).is_some() {
        ASYNC_EXC_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
    if let Some(e) = exc {
        m.insert(ident, e);
        ASYNC_EXC_COUNT.fetch_add(1, Ordering::AcqRel);
    }
    // Hot-gate bit maintained under the map lock, so set/clear cannot
    // interleave with another scheduler (RFC 0059 WS2).
    if m.is_empty() {
        crate::hot_gates::clear(crate::hot_gates::ASYNC_EXC);
    } else {
        crate::hot_gates::set(crate::hot_gates::ASYNC_EXC);
    }
}

/// Hot-path probe: is *any* async exception scheduled process-wide?
#[inline]
pub fn async_exc_pending() -> bool {
    ASYNC_EXC_COUNT.load(Ordering::Relaxed) != 0
}

/// Remove and return the pending async exception for `ident`, if any.
pub fn take_async_exc(ident: u64) -> Option<crate::object::Object> {
    let mut m = async_exc_map().lock();
    let v = m.remove(&ident);
    if v.is_some() {
        ASYNC_EXC_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
    if m.is_empty() {
        crate::hot_gates::clear(crate::hot_gates::ASYNC_EXC);
    }
    v
}

/// Alias for [`current_thread_id`]. Reserved name so RFC 0025
/// callers can write `current_native_thread_id()` even though
/// today's `current_thread_id` already returns the OS thread id —
/// the distinction matters when sub-interpreters land (PEP 684,
/// future RFC) and "thread id" becomes ambiguous.
#[inline]
pub fn current_native_thread_id() -> u64 {
    current_thread_id()
}

/// The kernel-level thread id of the calling thread, as reported by
/// `threading.get_native_id()` / `Thread.native_id`.
///
/// This differs from [`current_thread_id`]: that returns a
/// `pthread_self()` pointer, which is only unique *within* a process and
/// — on macOS — is frequently the *same* address for the main thread of
/// every process (the main thread's `pthread_t` lives at a fixed slot).
/// CPython's `native_id` is instead the OS scheduler's thread id
/// (Linux `gettid(2)`, macOS `pthread_threadid_np`), which is globally
/// unique and therefore differs across `fork`/`spawn` children — exactly
/// what `test_multiprocessing`'s `test_process_mainthread_native_id`
/// asserts (`assertNotEqual(parent_tid, child_tid)`).
pub fn current_os_native_id() -> u64 {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::syscall(libc::SYS_gettid) as u64
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    unsafe {
        let mut tid: u64 = 0;
        // Current thread's kernel id. Passing our own `pthread_self()`
        // (rather than NULL) keeps the `pthread_t` argument well-typed.
        libc::pthread_threadid_np(libc::pthread_self(), &raw mut tid);
        tid
    }
    #[cfg(target_os = "windows")]
    unsafe {
        extern "system" {
            fn GetCurrentThreadId() -> u32;
        }
        u64::from(GetCurrentThreadId())
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "windows"
    )))]
    {
        current_thread_id()
    }
}

/// Snapshot of pending eval-breaker actions, drained as a unit
/// so the dispatch loop can decide what to do.
#[derive(Debug, Clone, Copy, Default)]
pub struct EvalBreakerSnapshot {
    pub gil_drop: bool,
    pub signals: bool,
    pub gc: bool,
    pub pending_call: bool,
    pub shutdown: bool,
    pub interrupt_main: bool,
}

impl EvalBreakerSnapshot {
    pub fn from_flags(flags: u32, interrupt_main: bool) -> Self {
        Self {
            gil_drop: flags & flag::GIL_DROP_REQUEST != 0,
            signals: flags & flag::PENDING_SIGNALS != 0,
            gc: flags & flag::GC_REQUEST != 0,
            pending_call: flags & flag::PENDING_CALL != 0,
            shutdown: flags & flag::SHUTDOWN_REQUEST != 0,
            interrupt_main,
        }
    }

    pub fn any(&self) -> bool {
        self.gil_drop
            || self.signals
            || self.gc
            || self.pending_call
            || self.shutdown
            || self.interrupt_main
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaker_basic_flag_lifecycle() {
        let b = EvalBreaker::new();
        assert!(!b.pending());
        b.set(flag::GIL_DROP_REQUEST);
        assert!(b.pending());
        assert!(b.is_set(flag::GIL_DROP_REQUEST));
        let drained = b.drain();
        assert_eq!(drained, flag::GIL_DROP_REQUEST);
        assert!(!b.pending());
    }

    #[test]
    fn switch_interval_round_trips() {
        let b = EvalBreaker::new();
        b.set_switch_interval(Duration::from_millis(10));
        assert_eq!(b.switch_interval(), Duration::from_millis(10));
    }

    #[test]
    fn waiters_count_increments() {
        let b = EvalBreaker::new();
        assert_eq!(b.waiter_count(), 0);
        b.add_waiter();
        b.add_waiter();
        assert_eq!(b.waiter_count(), 2);
        b.remove_waiter();
        assert_eq!(b.waiter_count(), 1);
    }

    #[test]
    fn gil_acquire_release_basic() {
        let g = Arc::new(GilState::new());
        {
            let _guard = g.acquire();
            assert!(g.holder.load(Ordering::Acquire) != 0);
            assert_eq!(g.depth.load(Ordering::Acquire), 1);
        }
        assert_eq!(g.depth.load(Ordering::Acquire), 0);
    }

    #[test]
    fn pending_calls_drain() {
        let g = Arc::new(GilState::new());
        let counter = Arc::new(AtomicU64::new(0));
        for _ in 0..3 {
            let c = Arc::clone(&counter);
            g.push_pending_call(move || {
                c.fetch_add(1, Ordering::AcqRel);
            });
        }
        g.drain_pending_calls();
        assert_eq!(counter.load(Ordering::Acquire), 3);
        assert_eq!(g.breaker.pending_calls.load(Ordering::Acquire), 0);
    }
}
