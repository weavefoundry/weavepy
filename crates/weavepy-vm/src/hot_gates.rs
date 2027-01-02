//! The unified eval-breaker word — RFC 0059 WS2.
//!
//! The dispatch loop used to probe six independent "is any deferred
//! work pending?" gates before every instruction: parked `__del__`
//! finalizers, C-extension drop queues, deferred `ResourceWarning`s,
//! cross-thread async exceptions, tripped signals, and the
//! interpreter-finalizing flag — each "just one relaxed atomic load",
//! collectively a measurable slice of dispatch (the RFC 0059 profile).
//! CPython folds the same requests into a single `eval_breaker` word;
//! this module is that word.
//!
//! # Discipline
//!
//! Every subsystem keeps its existing precise gate (counter / flag /
//! queue) as the source of truth; the bit here is a *scheduling hint*:
//!
//! - **A spurious set bit is always safe.** The dispatch loop re-checks
//!   the subsystem's precise gate before doing work, so a stale bit
//!   costs one cold probe, never correctness.
//! - **A cleared bit while work is pending is never allowed.** Queue
//!   producers enqueue *first*, then set the bit. Queue consumers use
//!   clear-drain-recheck: clear the bit, drain, then re-set if the
//!   precise gate is still hot (covering a push that raced the drain).
//!   Level-style flags (async-exc, finalizing) are maintained on state
//!   transitions under their owners' existing synchronization.
//!
//! `Relaxed` ordering throughout: the loop only needs eventual
//! visibility (worst case, a few instructions of latency — the same
//! contract the granular gates had), and every consumer performs an
//! `Acquire` read of the precise gate before touching queue payloads.

use std::sync::atomic::{AtomicU64, Ordering};

/// Parked `__del__` requests exist on some thread's queue
/// (`vm_singletons::PENDING_FINALIZERS`).
pub const PENDING_FINALIZERS: u32 = 1 << 0;
/// C-extension drop queues are non-empty (`PENDING_CEXT_DROPS`).
pub const PENDING_CEXT: u32 = 1 << 1;
/// Deferred destructor `ResourceWarning`s are queued.
pub const RESOURCE_WARNINGS: u32 = 1 << 2;
/// A `PyThreadState_SetAsyncExc` exception is scheduled somewhere.
pub const ASYNC_EXC: u32 = 1 << 3;
/// A signal tripped and handlers are due on the main thread.
pub const SIGNALS: u32 = 1 << 4;
/// `Py_Finalize` has begun: spawned daemon workers must unwind.
pub const FINALIZING: u32 = 1 << 5;
/// Python-level pending calls (`Py_AddPendingCall` /
/// `_PyEval_AddPendingCall`) are queued — RFC 0068 WS3
/// (`vm_singletons::push_pending_py_call`).
pub const PENDING_PYCALLS: u32 = 1 << 6;
/// RFC 0068 WS3 — cross-interpreter `pending_identify` probes
/// (test_capi.test_misc TestPendingCalls.test_isolated_subinterpreter):
/// armed while a `_testinternalcapi.pending_identify` waiter is queued.
pub const PENDING_IDENTIFY: u32 = 1 << 7;
/// The young generation reached its collection threshold: the next safe
/// point runs the automatic collection (`gc_trace::maybe_auto_collect`),
/// whichever allocation site tracked the object that crossed it.
pub const GC_DUE: u32 = 1 << 8;
/// Threads run without the GIL (see `gil::second_thread_comes`): no work,
/// but compiled code and the core loop, which rely on it, must not run. Up
/// for as long as they do.
pub const THREADS_FREE: u32 = 1 << 9;
/// A thread wants every other to stand still at its next safe point (see
/// [`crate::world::stop`]).
pub const STOP_THREADS: u32 = 1 << 10;

/// The word itself and, above it, the observer epoch: one value, the loop
/// *generation* (RFC 0065 WS1). Process-global, like the granular gates the
/// word fuses (all of them were process-wide statics; per-thread queues keep
/// their thread-local precision behind the shared hint).
///
/// The dispatch loop caches a snapshot of its prologue's inputs keyed by the
/// generation: while that is unchanged *and* the snapshot says "quiet" (no
/// pending work, no observers), the loop runs one relaxed load + compare per
/// instruction instead of the full ten-plus-probe prologue. The inputs are
/// the gates, in the low half, and what [`bump_loop_gen`]'s callers change
/// (observer registration), which moves the epoch in the high half.
///
/// So the generation that a gate's rise changed comes back with its fall: an
/// activation that called something which queued a finalizer, and ran it, is
/// as quiet as before. (A counter that both moved left every activation then
/// on the stack out of date, its return and its callers' the slow way.)
///
/// `Relaxed` suffices: cross-thread visibility rides the GIL hand-off, whose
/// lock is a full barrier (the granular gates' existing contract). A bump
/// that changes nothing is always safe (one cold re-snapshot); a missed bump
/// is never allowed, which each caller guarantees by bumping inside the same
/// critical section that publishes its state change.
static LOOP_GEN: AtomicU64 = AtomicU64::new(EPOCH);

/// One observer epoch.
const EPOCH: u64 = 1 << 32;

/// One relaxed load — the dispatch loop's entire pending-work probe.
#[inline]
pub fn load() -> u32 {
    loop_gen() as u32
}

/// [`load`], but for [`THREADS_FREE`]: is any work pending?
#[inline]
pub fn pending() -> u32 {
    load() & !THREADS_FREE
}

/// The current loop generation (RFC 0065 WS1).
#[inline]
pub fn loop_gen() -> u64 {
    LOOP_GEN.load(Ordering::Relaxed)
}

/// The loop generation's address, for native code that compares it at
/// its back edges.
#[cfg(feature = "jit")]
pub(crate) fn loop_gen_ptr() -> *const u64 {
    LOOP_GEN.as_ptr()
}

/// The gate word's address, for native code that reads it in line where
/// it would call [`load`].
#[cfg(feature = "jit")]
pub(crate) fn hot_ptr() -> *const u32 {
    let word = LOOP_GEN.as_ptr().cast::<u32>().cast_const();
    word.wrapping_add(usize::from(cfg!(target_endian = "big")))
}

/// Invalidate every dispatch loop's cached prologue snapshot
/// (RFC 0065 WS1). Cheap (one relaxed RMW); call from any mutation
/// site whose state the loop prologue consults, other than a gate's.
#[inline]
pub fn bump_loop_gen() {
    LOOP_GEN.fetch_add(EPOCH, Ordering::Relaxed);
}

/// Raise `bits`. Producers call this *after* publishing the work the
/// bit advertises.
#[inline]
pub fn set(bits: u32) {
    LOOP_GEN.fetch_or(u64::from(bits), Ordering::Relaxed);
}

/// Lower `bits`. Consumers call this *before* draining, then re-`set`
/// if the precise gate is still hot (clear-drain-recheck).
///
/// No unit test mutates this word: it is process-global and the crate's
/// tests run concurrently — behavior is covered end-to-end by the VM
/// finalizer/signal/async-exc suites.
#[inline]
pub fn clear(bits: u32) {
    LOOP_GEN.fetch_and(!u64::from(bits), Ordering::Relaxed);
}

/// RFC 0077 (WS2): once-read debug/bisection environment flags for
/// paths hot enough that a `getenv` per call showed up in the census
/// (`__findenv_locked` on `list_ops`). Each is read on first use and
/// cached for the process lifetime, which is also how CPython treats
/// its `PYTHON*` variables.
pub mod env_flags {
    macro_rules! once_flag {
        ($(#[$m:meta])* $name:ident, $var:literal) => {
            $(#[$m])*
            #[inline]
            pub fn $name() -> bool {
                static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                *FLAG.get_or_init(|| std::env::var_os($var).is_some())
            }
        };
    }
    once_flag!(
        /// `WEAVEPY_NO_QUIET`: pin the dispatch loop to its full prologue.
        no_quiet,
        "WEAVEPY_NO_QUIET"
    );
    once_flag!(
        /// `WEAVEPY_NO_QUICK`: leave the core loop's quick companion out
        /// (bisection aid).
        no_quick,
        "WEAVEPY_NO_QUICK"
    );
    once_flag!(
        /// `WEAVEPY_NO_BURST`: disable the leaf burst (bisection aid).
        no_burst,
        "WEAVEPY_NO_BURST"
    );
    once_flag!(
        /// `WP_DBG_SAMPLE`: periodic frame-entry sampling to stderr.
        dbg_sample,
        "WP_DBG_SAMPLE"
    );
    once_flag!(
        /// `WP_REAP_DBG`: reap-cascade debugging.
        reap_dbg,
        "WP_REAP_DBG"
    );
    once_flag!(
        /// `WEAVEPY_CMP_BT`: backtrace on unsupported comparisons.
        cmp_bt,
        "WEAVEPY_CMP_BT"
    );
    once_flag!(
        /// `WEAVEPY_LEN_DBG`: `len()` fallback debugging.
        len_dbg,
        "WEAVEPY_LEN_DBG"
    );
    once_flag!(
        /// `WEAVEPY_TRACE_INIT`: builtin-kwargs rejection tracing.
        trace_init,
        "WEAVEPY_TRACE_INIT"
    );
    once_flag!(
        /// `WEAVEPY_JIT_TRACE`: tier-2 compile/deopt tracing.
        jit_trace,
        "WEAVEPY_JIT_TRACE"
    );
    once_flag!(
        /// `WEAVEPY_NO_PAIRS`: disable the core loop's fused local pairs
        /// (bisection aid).
        no_pairs,
        "WEAVEPY_NO_PAIRS"
    );

    /// `WEAVEPY_TE_BT=<needle>`: backtrace every `TypeError` whose
    /// message contains the needle.
    pub fn te_bt() -> Option<&'static str> {
        static NEEDLE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        NEEDLE
            .get_or_init(|| {
                std::env::var_os("WEAVEPY_TE_BT").map(|v| v.to_string_lossy().into_owned())
            })
            .as_deref()
    }
}
