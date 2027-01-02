//! Thread-safe synchronisation primitives + workspace-wide
//! interior-mutability layer — RFCs 0024 and 0025.
//!
//! After RFC 0025 the entire VM heap is `Arc`-rooted: every
//! `Object` variant, every `TypeObject`, every `CodeObject` reaches
//! across threads through the aliases defined here. Existing call
//! sites compile unchanged after swapping
//! `use std::rc::Rc;` / `use std::cell::{Cell, RefCell};` for
//! `use crate::sync::{Rc, Cell, RefCell};`.
//!
//! Types exported by this module (the RFC 0025 surface):
//!
//! - [`Rc`] — type alias for [`std::sync::Arc`]. `Arc::ptr_eq` /
//!   `Arc::clone` / `Arc::as_ptr` / `Arc::strong_count` /
//!   `Arc::try_unwrap` / `Arc::get_mut` / `Arc::downgrade` all
//!   work unchanged.
//! - [`Weak`] — type alias for [`std::sync::Weak`].
//! - [`GilCell`] — interior-mutability primitive whose surface
//!   matches [`std::cell::RefCell`] (and the [`std::cell::Cell`]
//!   methods for `T: Copy`), but is `Send + Sync` when `T: Send`.
//!   Backed by a `parking_lot::ReentrantMutex` so the codebase's
//!   pervasive nested-borrow patterns keep working.
//! - [`RefCell`] aliases [`GilCell`] for borrowed data. [`Cell`] holds
//!   copyable values in compact atomic storage without borrow guards.
//!
//! The RFC 0024 surface (real lock / event / barrier primitives
//! that back `threading.Lock` etc.) lives below the new aliases.

pub use crate::lazy_arc::{LazyArc, OnceBox};

use std::cell::UnsafeCell;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::gil_lock::{GilMutex, GilMutexGuard};

// ---------------------------------------------------------------------------
// RFC 0025 — drop-in replacements for `std::rc::Rc`, `std::rc::Weak`,
// `std::cell::RefCell`, `std::cell::Cell`.
// ---------------------------------------------------------------------------

/// Drop-in replacement for [`std::rc::Rc`] and [`std::rc::Weak`], backed
/// by [`std::sync::Arc`] with biased counting (see [`crate::rc`]).
pub use crate::rc::{Rc, Weak};

/// An interior-mutability cell that's `Send + Sync` (when the
/// payload is `Send`) and supports both the `RefCell` and `Cell`
/// surfaces. Backed by a [`parking_lot::ReentrantMutex`] so nested
/// borrows on the same thread (extremely common in the
/// dispatcher's descriptor / metaclass / dunder paths) don't
/// deadlock. A `RefCell`-style borrow counter on top of the mutex
/// preserves the "no concurrent shared-and-mutable borrow"
/// invariant.
///
/// Cross-thread synchronisation is the mutex's job — a
/// `borrow()`/`borrow_mut()` on thread A blocks any `borrow()` or
/// `borrow_mut()` on thread B until A drops its guard. Within a
/// single thread the mutex is reentrant, so nested `borrow()`
/// calls succeed; `borrow_mut()` while any borrow is live still
/// panics (mirroring `std::cell::RefCell`).
pub struct GilCell<T: ?Sized> {
    /// CPython-shaped borrow counter:
    ///
    /// - `0` — unborrowed.
    /// - `>0` — that many shared borrows are live.
    /// - `< 0` — a mutable borrow is live (always exactly `-1`).
    ///
    /// Atomic because `GilCell` is `Sync`; the owner lock below makes
    /// cross-thread access exclusive, but within a single OS thread
    /// the lock is reentrant — the counter prevents undefined
    /// behaviour on nested `borrow_mut()`.
    /// 32-bit, like `owner` below, so the two share one word: `GilCell`
    /// is embedded by value in every instance, list, dict and set,
    /// where each word of header is a word per object on the heap.
    ///
    /// [`WATCHED`] is added to it while the cell is watched: more readers
    /// than there are, to whoever only asks whether it may read or write.
    borrow: AtomicI32,
    /// The cross-thread reentrant lock, hand-rolled for the hot path.
    /// `0` means unowned; otherwise it holds the owning thread's
    /// [`CellTls::cell_id`]. The uncontended borrow — the only case
    /// bytecode execution under the GIL ever sees — is one relaxed load
    /// (same-thread reentry) or one compare-exchange (fresh acquire),
    /// versus the `parking_lot::ReentrantMutex` + thread-local
    /// bookkeeping this replaced, which dominated interpreter profiles
    /// (RFC 0047 wave 5: every `Cell::get` on an object field paid ~10×
    /// the cost of the field read itself).
    ///
    /// The lock keeps no recursion depth: whoever took it fresh releases
    /// it, which is the guard that brings the borrow counter back to
    /// zero, or a [`Self::get`] / [`Self::set`] that found it unowned. A
    /// reentrant acquire leaves it to the outer holder.
    owner: AtomicU32,
    /// The guarded payload. Access is gated by holding the owner
    /// lock; the borrow counter rules out aliasing `&mut T` within a
    /// thread. Last field so `T: ?Sized` cells stay layout-legal.
    data: UnsafeCell<T>,
}

// The borrow counter and the lock word share one word of header.
const _: () = assert!(std::mem::size_of::<GilCell<u64>>() == 16);

// SAFETY: `GilCell<T>` is `Send` whenever `T: Send` — moving a cell
// across threads is fine because we move the payload too.
// `GilCell<T>` is `Sync` whenever `T: Send` because the
// `ReentrantMutex` guarantees that only one thread accesses the
// `UnsafeCell` at a time and the borrow counter prevents the same
// thread from creating aliasing `&mut T`. Together those rule out
// the data race / aliasing UB that a bare `UnsafeCell<T>` would
// otherwise produce.
unsafe impl<T: ?Sized + Send> Send for GilCell<T> {}
unsafe impl<T: ?Sized + Send> Sync for GilCell<T> {}

/// `RefCell<T>` is the workspace's name for [`GilCell`] when the
/// caller previously imported `std::cell::RefCell`.
pub type RefCell<T> = GilCell<T>;

/// A thread-safe cell for copyable object metadata.
///
/// Loads acquire and stores release. Values must fit a native atomic;
/// construction checks this at compile time. No operation runs callbacks
/// or exposes a reference to the payload, so it needs
/// no reentrant owner lock or live-borrow bookkeeping. Data that must be
/// borrowed still uses [`RefCell`]. The cell occupies only its payload's
/// space, avoiding a separate lock in every object flag.
///
/// Larger or insufficiently aligned values must use [`GilCell`], whose
/// owner lock supports recovery after `fork()`. Crossbeam's global-lock
/// fallback cannot recover a lock held by a thread absent in the child.
#[repr(transparent)]
pub struct Cell<T: Copy>(crossbeam_utils::atomic::AtomicCell<T>);

impl<T: Copy> Cell<T> {
    pub const fn new(value: T) -> Self {
        const {
            assert!(
                crossbeam_utils::atomic::AtomicCell::<T>::is_lock_free(),
                "use GilCell for metadata without native atomic support"
            );
        }
        Self(crossbeam_utils::atomic::AtomicCell::new(value))
    }

    #[inline]
    pub fn get(&self) -> T {
        self.0.load()
    }

    #[inline]
    pub fn set(&self, value: T) {
        self.0.store(value);
    }

    #[inline]
    pub fn replace(&self, value: T) -> T {
        self.0.swap(value)
    }

    /// Set the value if it is `old`: whether it was.
    #[inline]
    pub(crate) fn replace_if(&self, old: T, value: T) -> bool
    where
        T: Eq,
    {
        self.0.compare_exchange(old, value).is_ok()
    }

    pub fn into_inner(self) -> T {
        self.0.into_inner()
    }

    pub fn take(&self) -> T
    where
        T: Default,
    {
        self.0.take()
    }
}

impl<T: Copy + Default> Default for Cell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: Copy> From<T> for Cell<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: Copy> Clone for Cell<T> {
    fn clone(&self) -> Self {
        Self::new(self.get())
    }
}

impl<T: Copy + fmt::Debug> fmt::Debug for Cell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Cell").field(&self.get()).finish()
    }
}

/// An initially empty cache for a normalized Python hash.
///
/// Python reserves `-1` for errors and maps a successful hash of `-1`
/// to `-2`. That leaves one native atomic word for both the value and
/// the empty state, with acquiring reads and releasing writes. Stores
/// normalize their input so an initialized cache never becomes empty.
#[repr(transparent)]
pub struct CachedHash {
    value: Cell<i64>,
}

impl CachedHash {
    const fn normalize(value: i64) -> i64 {
        if value == -1 {
            -2
        } else {
            value
        }
    }

    pub const fn new(value: Option<i64>) -> Self {
        Self {
            value: Cell::new(match value {
                Some(value) => Self::normalize(value),
                None => -1,
            }),
        }
    }

    #[inline]
    pub fn get(&self) -> Option<i64> {
        let value = self.value.get();
        (value != -1).then_some(value)
    }

    #[inline]
    pub fn store(&self, value: i64) {
        self.value.set(Self::normalize(value));
    }

    /// Forget the hash: whatever holds this starts over.
    #[inline]
    pub(crate) fn clear(&self) {
        self.value.set(-1);
    }
}

impl Default for CachedHash {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Clone for CachedHash {
    fn clone(&self) -> Self {
        Self::new(self.get())
    }
}

impl fmt::Debug for CachedHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CachedHash").field(&self.get()).finish()
    }
}

/// A plain `std::cell::RefCell` for state that one interpreter owns
/// outright and never publishes to another thread: the frame, stack,
/// scratch, and shell free-lists (RFC 0077 WS3). Those are touched on
/// every Python call, and a [`GilCell`] borrow there bought nothing
/// but a thread-id lookup and two atomic RMWs. `ThreadCell` is `Send`
/// (a worker thread takes its interpreter by move) and, like the
/// `std` cell, not `Sync`: the compiler refuses the day one is shared.
pub type ThreadCell<T> = std::cell::RefCell<T>;

std::thread_local! {
    /// Number of live [`GilCell`] borrow guards ([`Ref`]/[`RefMut`]) on
    /// this thread. Guards are `!Send` (they wrap a
    /// `ReentrantMutexGuard`), so acquire and release always happen on
    /// the same thread and a plain thread-local counter is exact.
    ///
    /// RFC 0047 (wave 5): consulted by `gil::maybe_yield_gil` to refuse a
    /// cooperative GIL hand-off while *any* cell borrow is live. Handing
    /// off mid-borrow is the GIL ↔ cell-mutex inversion previously only
    /// guarded piecemeal (`no_gil_handoff` around container hash/eq): the
    /// new holder blocks on this thread's cell mutex while this thread
    /// parks waiting for the GIL back — observed as a wedge in pandas'
    /// multi-thread `read_csv` (a container `repr` re-entering Python
    /// yielded the GIL with the container's borrow held; a sibling's
    /// `len()` on the same container then deadlocked the process).
    ///
    /// RFC 0077 (WS3): shares one thread-local block with the cached
    /// native thread id. On macOS every distinct `thread_local!` costs
    /// a `_tlv_get_addr` call, and a borrow used to pay two (the id for
    /// the lock word, then this counter); the acquire path now takes
    /// one, reading both fields through a single reference.
    pub(crate) static CELL_TLS: CellTls = const {
        CellTls {
            thread_id: std::cell::Cell::new(0),
            cell_id: std::cell::Cell::new(0),
            live_guards: std::cell::Cell::new(0),
            parked_guards: std::cell::Cell::new(0),
        }
    };
}

/// The next [`CellTls::cell_id`] to hand out. Ids count up from 1 and are
/// never reused, so no two threads ever share one; a process that has
/// started [`CELL_ID_HASHED`] threads takes hashed ids from then on.
static NEXT_CELL_ID: AtomicU32 = AtomicU32::new(1);

/// The bit that marks a hashed cell id (see [`NEXT_CELL_ID`]).
const CELL_ID_HASHED: u32 = 1 << 31;

/// The calling thread's [`CellTls::cell_id`].
#[inline]
pub(crate) fn current_cell_id() -> u32 {
    CELL_TLS
        .try_with(CellTls::cell_id)
        .unwrap_or_else(|_| hashed_cell_id())
}

/// A cell id derived from the thread's identity, outside the counted range.
fn hashed_cell_id() -> u32 {
    let id = crate::gil::derive_thread_id();
    ((id ^ (id >> 32)) as u32) | CELL_ID_HASHED
}

/// The per-thread state [`GilCell`] consults on every borrow.
pub(crate) struct CellTls {
    /// Cached [`crate::gil::current_thread_id`]; `0` until derived (never
    /// a valid id: pthread ids are pointers, Windows ids are non-zero for
    /// live threads, and the hash fallback re-derives on collision).
    pub(crate) thread_id: std::cell::Cell<u64>,
    /// This thread's id in [`GilCell`]'s lock word: a 32-bit number
    /// unique to the thread (see [`NEXT_CELL_ID`]), `0` until assigned.
    cell_id: std::cell::Cell<u32>,
    /// Live [`Ref`]/[`RefMut`] guards on this thread.
    live_guards: std::cell::Cell<usize>,
    /// This thread's lock-free guards while it is without the GIL (see
    /// [`gil_given_up`]).
    parked_guards: std::cell::Cell<usize>,
}

impl CellTls {
    #[inline]
    fn thread_id(&self) -> u64 {
        let id = self.thread_id.get();
        if id != 0 {
            id
        } else {
            let id = crate::gil::derive_thread_id();
            self.thread_id.set(id);
            id
        }
    }

    #[inline]
    fn cell_id(&self) -> u32 {
        let id = self.cell_id.get();
        if id != 0 {
            id
        } else {
            self.assign_cell_id()
        }
    }

    #[cold]
    fn assign_cell_id(&self) -> u32 {
        let n = NEXT_CELL_ID.fetch_add(1, Ordering::Relaxed);
        let id = if n != 0 && n < CELL_ID_HASHED {
            n
        } else {
            // Out of counted ids: pin the counter so it never wraps back
            // into ids live threads hold.
            NEXT_CELL_ID.store(CELL_ID_HASHED, Ordering::Relaxed);
            hashed_cell_id()
        };
        self.cell_id.set(id);
        id
    }
}

/// Whether a borrow must take the cell's lock word: some thread may
/// touch a cell without the GIL (free-threading, a thread the VM didn't
/// start, a watcher, a thread outside its outermost GIL scope beside
/// others; see [`gil_orders_counts`]). Until then a borrow skips the lock
/// word: no compare-exchange to take it, no release store to drop it.
/// With one thread nothing else reaches a cell. With several under the
/// GIL, the GIL orders every borrow and release, and the borrow counter
/// alone keeps a shared and an exclusive borrow apart, across threads as
/// within one (a thread can hold a borrow across a blocking call; the
/// lock word made another thread's borrow of that cell spin with the GIL
/// held, where the counter makes it fail like a nested borrow). Set by
/// [`share_all`], under the GIL or before a second thread exists; a guard
/// remembers whether it took the lock, so a flip while one is live still
/// releases correctly.
static CELLS_SHARED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
fn cells_shared() -> bool {
    CELLS_SHARED.load(Ordering::Relaxed)
}

/// Cells may be reached by a thread that does **not** hold the GIL:
/// free-threading, or a watchdog that reads interpreter state from
/// outside it (`faulthandler.dump_traceback_later`).
///
/// Deliberately distinct from [`CELLS_SHARED`]. A second *Python* thread
/// revokes the borrow bias, because two threads then take borrows of the
/// same cell — but the GIL still serialises them, so a guardless read
/// between two native operations (see [`GilCell::peek`]) cannot race and
/// stays available. Conflating the two cost tier-2 every attribute read
/// in any program that ever started a thread: `peek` returned `None`,
/// each read deopted, and the compiled code retired on its deopt budget.
static CELLS_UNGUARDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn cells_unguarded() -> bool {
    CELLS_UNGUARDED.load(Ordering::Relaxed)
}

/// A `GilCell` holding one object (a closure cell): its borrow counter's
/// and value's byte offsets, for compiled code.
pub(crate) fn object_cell_offsets() -> (usize, usize) {
    type Cell = GilCell<crate::object::Object>;
    (
        std::mem::offset_of!(Cell, borrow),
        std::mem::offset_of!(Cell, data),
    )
}

/// A list's `GilCell` (around its vector): its borrow counter's and
/// vector's byte offsets, for compiled code.
pub(crate) fn list_cell_offsets() -> (usize, usize) {
    cell_offsets::<Vec<crate::object::Object>>()
}

/// Where a `GilCell<T>`'s borrow counter and its value sit in it.
pub(crate) fn cell_offsets<T>() -> (usize, usize) {
    type Cell<T> = GilCell<T>;
    (
        std::mem::offset_of!(Cell<T>, borrow),
        std::mem::offset_of!(Cell<T>, data),
    )
}

/// The flag [`GilCell::peek`] tests, for native code that peeks (a byte:
/// nonzero once cells are shared between threads).
pub(crate) fn cells_unguarded_flag() -> *const bool {
    CELLS_UNGUARDED.as_ptr()
}

/// The flags a plain in-line release must find all clear (see
/// [`crate::plain_release_gate`]), side by side so that compiled code
/// tests them with one 32-bit load.
#[repr(C, align(4))]
pub(crate) struct ReleaseGates {
    pub(crate) rc_shared: std::sync::atomic::AtomicBool,
    pub(crate) dicts_watched: std::sync::atomic::AtomicBool,
    pub(crate) funcs_watched: std::sync::atomic::AtomicBool,
    pub(crate) reftrace_print: std::sync::atomic::AtomicBool,
}

pub(crate) static RELEASE_GATES: ReleaseGates = ReleaseGates {
    rc_shared: std::sync::atomic::AtomicBool::new(false),
    dicts_watched: std::sync::atomic::AtomicBool::new(false),
    funcs_watched: std::sync::atomic::AtomicBool::new(false),
    reftrace_print: std::sync::atomic::AtomicBool::new(false),
};

/// The four [`RELEASE_GATES`] flags read with one 32-bit load, as compiled
/// code reads them (see [`crate::plain_release_gate`]): zero when a shared
/// value's release is a plain decrement.
#[inline(always)]
pub(crate) fn release_gates() -> u32 {
    // SAFETY: `ReleaseGates` is four `AtomicBool`s, 4-aligned (`repr(C)`):
    // its bytes are a valid `u32`. A plain read, as `bias_held`'s (which
    // says why that's sound): the observers' flags are set between
    // operations, by the thread that then observes.
    unsafe { std::ptr::from_ref(&RELEASE_GATES).cast::<u32>().read() }
}

/// The word [`release_gates`] reads, for native code that reads it in line.
pub(crate) fn release_gates_ptr() -> *const u32 {
    std::ptr::from_ref(&RELEASE_GATES).cast::<u32>()
}

/// The [`release_gates`] bits of the release observers alone (every flag
/// but the reference-count bias's `rc_shared`).
pub(crate) const RELEASE_OBSERVER_GATES: u32 = u32::from_ne_bytes([0, 0xff, 0xff, 0xff]);

/// Whether reference counts must be updated atomically: set once a thread
/// may touch a count without the GIL (see [`gil_orders_counts`], and
/// [`crate::rc`]). Cleared again only by [`restore_bias`].
static RC_SHARED: &std::sync::atomic::AtomicBool = &RELEASE_GATES.rc_shared;

/// The flag [`bias_held`] reads (native code that takes references in
/// line reads it too).
pub(crate) fn rc_shared_flag() -> &'static std::sync::atomic::AtomicBool {
    RC_SHARED
}

/// True while reference counts are updated with plain loads and stores:
/// one thread owns every count, or the GIL orders every update (see
/// [`crate::rc`]).
#[cfg_attr(debug_assertions, allow(dead_code))]
#[inline(always)]
pub(crate) fn bias_held() -> bool {
    // A plain read (one compare with memory, where a relaxed load is a load,
    // a test and an address computation): the flag is set by a thread that
    // holds the GIL (or before a second thread exists), and every other
    // thread's GIL acquire orders the change before its next read. Nothing
    // can hold the value across a GIL release, which is a synchronizing
    // call.
    // SAFETY: a `bool` in a live static (see above for the ordering).
    !unsafe { RC_SHARED.as_ptr().read() }
}

/// Whether a thread other than the first runs VM code, or was spawned to:
/// set with the first worker's spawn or a second thread's first GIL
/// acquire, cleared by [`restore_bias`]. Another thread can then look at
/// this one's frames and mutate what it reads whenever it gives up the
/// GIL, whether or not reference counts are atomic (see
/// [`gil_orders_counts`]).
static VM_THREADS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether more than one thread runs VM code (see [`VM_THREADS`]).
#[inline]
pub(crate) fn threads_started() -> bool {
    VM_THREADS.load(Ordering::Relaxed)
}

/// Whether the GIL alone orders reference-count updates, so that counts
/// stay plain with several threads: every thread that touches an object
/// holds the GIL while it does, and a hand-off of the GIL orders one
/// thread's updates before the next one's.
///
/// That holds for the threads the VM starts and for the first thread
/// while it stays inside the VM (see [`counts_leave_gil`]). It doesn't
/// with free-threading, with a watcher that reads state from outside the
/// GIL, or after a thread the VM didn't start appeared, whose discipline
/// is its own; counts are atomic then, as they are on Windows (whose
/// blocking paths haven't been checked against the rule) and under
/// `WEAVEPY_ATOMIC_COUNTS=1`. Cell borrows follow the same rule (see
/// [`CELLS_SHARED`]). Once counts are atomic the answer stays no until
/// [`restore_bias`].
fn gil_orders_counts() -> bool {
    static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // (Not in a debug or test build: the unit-test binary's threads run
    // interpreters with no GIL between them.)
    *ALLOWED.get_or_init(|| {
        !cfg!(any(windows, debug_assertions, test))
            && std::env::var_os("WEAVEPY_ATOMIC_COUNTS").is_none_or(|v| v == "0")
    }) && !RC_SHARED.load(Ordering::SeqCst)
        && !CELLS_UNGUARDED.load(Ordering::SeqCst)
        && !FOREIGN_SEEN.load(Ordering::SeqCst)
        && crate::gil::gil_enabled()
}

/// Make reference counting atomic before spawning a thread that may touch
/// objects without the GIL. Cell borrows keep their bias until the thread
/// registers: the spawner may hold a lock-free guard now, and it can't
/// hand the GIL to the new thread until that guard is released.
pub(crate) fn revoke_bias_for_spawn() {
    VM_THREADS.store(true, Ordering::SeqCst);
    RC_SHARED.store(true, Ordering::SeqCst);
}

/// Before spawning a worker that takes the GIL ahead of its first touch
/// of an object, and keeps it through its last: counts stay plain when
/// the spawner holds the GIL too (see [`gil_orders_counts`]).
pub(crate) fn note_worker_spawn(spawner_holds_gil: bool) {
    VM_THREADS.store(true, Ordering::SeqCst);
    if !spawner_holds_gil || !gil_orders_counts() {
        RC_SHARED.store(true, Ordering::SeqCst);
    }
}

/// The calling thread, holding the GIL, is about to give it up outside a
/// blocking call's bracket (its outermost scope ends) and may touch
/// objects afterwards: an embedder reading a result, the command line
/// reporting an exception. With other threads running, counts are atomic
/// and borrows locked from here on. Every other thread is parked outside
/// the VM or in a blocking call now, and takes the GIL, which orders
/// these stores, before its next update.
pub(crate) fn counts_leave_gil() {
    if VM_THREADS.load(Ordering::Relaxed)
        && !(RC_SHARED.load(Ordering::Relaxed) && CELLS_SHARED.load(Ordering::Relaxed))
    {
        share_all();
    }
}

/// The calling thread is about to give up the GIL for real (its last
/// guard goes): [`SOLE_GUARDS`] counts the GIL holder's lock-free
/// guards, so the ones this thread still holds (a borrow kept across a
/// blocking call) leave the count with it and come back in
/// [`gil_taken`]. Left in, they'd make every other thread refuse the
/// cooperative hand-off (see [`cell_guards_live`]) until this one ran
/// again, which it couldn't.
#[inline]
pub(crate) fn gil_given_up() {
    let n = SOLE_GUARDS.load(Ordering::Relaxed);
    if n != 0 {
        park_sole_guards(n);
    }
}

#[cold]
fn park_sole_guards(n: usize) {
    let _ = CELL_TLS.try_with(|t| {
        // (A debug or test build's threads run without a GIL between
        // them, and only the first takes lock-free guards: the count is
        // that thread's alone.)
        if cfg!(any(debug_assertions, test)) && FIRST.load(Ordering::Relaxed) != t.thread_id() {
            return;
        }
        t.parked_guards.set(t.parked_guards.get() + n);
        SOLE_GUARDS.store(0, Ordering::Release);
        PARKED_GUARDS.fetch_add(n, Ordering::SeqCst);
    });
}

/// Lock-free guards held by threads that are without the GIL (see
/// [`gil_given_up`]): blocked in a call with a borrow live, or waiting to
/// take the GIL back after one.
static PARKED_GUARDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How long [`retry_past_parked`] waits when the caller holds borrows of
/// its own, so that its failure may be a nested borrow and not another
/// thread's.
const PARKED_WAIT_UNSURE: Duration = Duration::from_millis(2);

/// `attempt` again, for as long as it fails and a borrow held by a
/// thread blocked without the GIL may be why: the GIL goes to that
/// thread between tries, so that it can finish and release. `None` once
/// no other thread holds a borrow (the failure is this thread's own
/// nested borrow, the caller's to handle as before), and at once in any
/// mode but GIL-ordered lock-free borrows.
///
/// For a caller at a point where other threads may run: it holds no
/// guardless view of any cell, as around any blocking call. (CPython
/// lets the second thread's operation through at once; here it waits
/// for the first's, as it would for a per-object lock. With the lock
/// word, it spun for that thread with the GIL held, a deadlock.)
pub(crate) fn retry_past_parked<T>(mut attempt: impl FnMut() -> Option<T>) -> Option<T> {
    if cells_shared() || PARKED_GUARDS.load(Ordering::Relaxed) == 0 {
        return None;
    }
    if !crate::gil::try_current_thread_holds_gil() {
        return None;
    }
    // With no borrow of its own the caller can only have met another
    // thread's, and waits it out.
    let unsure = SOLE_GUARDS.load(Ordering::Relaxed) != 0;
    let start = Instant::now();
    let mut pause = Duration::from_micros(20);
    loop {
        crate::gil::allow_threads_then(|| std::thread::sleep(pause));
        pause = (pause * 2).min(Duration::from_millis(2));
        if let Some(v) = attempt() {
            return Some(v);
        }
        if cells_shared()
            || PARKED_GUARDS.load(Ordering::Relaxed) == 0
            || (unsure && start.elapsed() >= PARKED_WAIT_UNSURE)
        {
            return None;
        }
    }
}

/// The calling thread has just taken the GIL for real (see
/// [`gil_given_up`]).
#[inline]
pub(crate) fn gil_taken() {
    let _ = CELL_TLS.try_with(|t| {
        let n = t.parked_guards.get();
        if n != 0 {
            t.parked_guards.set(0);
            SOLE_GUARDS.store(SOLE_GUARDS.load(Ordering::Relaxed) + n, Ordering::Release);
            PARKED_GUARDS.fetch_sub(n, Ordering::SeqCst);
        }
    });
}

/// The first thread to run VM code (see [`note_vm_thread`]).
static FIRST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Live borrow guards taken lock-free (while [`CELLS_SHARED`] was clear)
/// by the thread that holds the GIL: a thread's own leave the count while
/// it is without the GIL (see [`gil_given_up`]). Plain updates, ordered by
/// the GIL; [`share_all`] may read the count from a thread that has none,
/// so its drain and the re-check in the borrow fast paths are
/// sequentially consistent and can't miss each other.
static SOLE_GUARDS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The `tls` tag of a guard counted in [`SOLE_GUARDS`].
const SOLE_TAG: *const CellTls = std::ptr::dangling();

/// True while the calling thread may borrow without taking the lock
/// word: the bias has not been revoked.
///
/// This is one relaxed load, and it is sound because of an invariant the
/// VM already keeps: a thread touches objects only while it holds the
/// GIL, and the GIL acquire path registers it ([`note_vm_thread`] in
/// `gil.rs`). So a second thread revokes the bias before it can reach a
/// cell, and its acquire/release of the GIL orders the flag store before
/// the first thread's next borrow. The threads that legitimately touch
/// objects *without* the GIL -- free-threading, the faulthandler
/// watchdog -- announce themselves through [`mark_cells_shared`].
///
/// Reading the calling thread's identity here instead (a thread-local
/// load per borrow) would steer an unregistered thread to the locked
/// path, but it costs more than it protects: pyaes read 1.4x-1.6x its
/// branch point on x86 with it, and an unregistered thread is a
/// contract violation whatever the borrow path does. That check runs in
/// debug builds only, where it turns a violation into a panic in the
/// test job rather than silent memory corruption in a release.
#[inline]
fn biased_here() -> bool {
    if cells_shared() {
        return false;
    }
    // Debug and test builds keep the identity check as a *steer*: the
    // unit-test binary (optimized or not) runs many VM threads at once
    // with no GIL between them (every test is its own interpreter), so the
    // invariant above does not hold there, and only the first registered
    // thread may take the lock-free path. (Without it, two threads' plain
    // updates of `SOLE_GUARDS` can lose one, and the next thread to
    // register spins in `share_all` forever, holding the GIL.) A release
    // build has one VM thread under the GIL and pays nothing.
    #[cfg(any(debug_assertions, test))]
    {
        let first = FIRST.load(Ordering::Relaxed);
        first != 0 && CELL_TLS.try_with(|t| t.thread_id.get()).unwrap_or(0) == first
    }
    #[cfg(not(any(debug_assertions, test)))]
    {
        true
    }
}

/// Publish a lock-free guard and re-check that the bias still holds.
/// Both accesses are `SeqCst`, so this and [`share_all`] linearise:
/// whichever runs second observes the other's write, and a borrow is
/// therefore never held lock-free once a revoker has moved on.
#[inline]
fn publish_sole_guard() {
    // Only the biased thread writes this count, so a plain store is its
    // whole cost. It needs no barrier: a revoker that can race this
    // thread is one that touches cells without the GIL, which is outside
    // the contract `biased_here` documents -- and for the backstop in
    // `try_borrow_locked` that catches such a thread anyway, `share_all`
    // runs a barrier on *every* thread first, which makes this store
    // visible to its drain.
    let n = SOLE_GUARDS.load(Ordering::Relaxed);
    SOLE_GUARDS.store(n + 1, Ordering::Relaxed);
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

/// Whether [`heavy_barrier`] can make *every* thread execute a full
/// memory barrier: `membarrier(2)` on Linux, `FlushProcessWriteBuffers`
/// on Windows. Set once, by the first revocation (the only caller of the
/// barrier), only after the platform facility is confirmed to work.
///
/// (Not at start-up: Linux registers a process that already has more
/// than one thread, as the interpreter's large-stack thread makes it, by
/// waiting out an RCU grace period, which took 10 to 20 ms of every
/// start. A program that never shares cells never registers.)
///
/// This is what keeps the biased borrow path free of barriers: the
/// ordering the revocation handshake needs is paid by the revoker, at
/// most once per process, instead of by every borrow in the VM. (With a
/// per-borrow fence the bench gate read pyaes at 1.43x merge-base on
/// x86, where the fence is a full `mfence`.)
static ASYMMETRIC_BARRIER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Try to enable [`heavy_barrier`]. Linux needs the process registered
/// for expedited private membarriers first (kernel 4.14+); Windows has
/// the facility unconditionally; other platforms keep the per-borrow
/// fence.
fn enable_asymmetric_barrier() {
    #[cfg(target_os = "linux")]
    {
        const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED: libc::c_int = 1 << 4;
        // SAFETY: a plain syscall with no pointer arguments.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_membarrier,
                MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED,
                0 as libc::c_int,
            )
        };
        if rc == 0 {
            ASYMMETRIC_BARRIER.store(true, Ordering::SeqCst);
        }
    }
    #[cfg(target_os = "windows")]
    {
        ASYMMETRIC_BARRIER.store(true, Ordering::SeqCst);
    }
}

/// A full memory barrier on every thread of the process, when
/// [`ASYMMETRIC_BARRIER`] is set; otherwise a barrier on this thread
/// only, which suffices because every other thread then fences itself.
fn heavy_barrier() {
    if !ASYMMETRIC_BARRIER.load(Ordering::SeqCst) {
        std::sync::atomic::fence(Ordering::SeqCst);
        return;
    }
    #[cfg(target_os = "linux")]
    {
        const MEMBARRIER_CMD_PRIVATE_EXPEDITED: libc::c_int = 1 << 3;
        // SAFETY: a plain syscall with no pointer arguments. Registration
        // succeeded (that is the only way the flag is set), so this
        // cannot fail with EPERM; on any other outcome fall back to a
        // local fence *and* keep the flag, because readers may already be
        // relying on it -- the fence below then orders this side, and the
        // spin in `share_all` still waits for every published guard.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_membarrier,
                MEMBARRIER_CMD_PRIVATE_EXPEDITED,
                0 as libc::c_int,
            )
        };
        if rc != 0 {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
    }
    #[cfg(target_os = "windows")]
    {
        extern "system" {
            fn FlushProcessWriteBuffers();
        }
        // SAFETY: no arguments, no preconditions; documented for exactly
        // this use (a one-sided barrier across all threads).
        unsafe { FlushProcessWriteBuffers() };
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        std::sync::atomic::fence(Ordering::SeqCst);
    }
}

/// Drop a guard published by [`publish_sole_guard`]. Callers undo their
/// borrow-counter claim *before* this, so that a revoker which observes
/// the count at zero also observes every undone claim.
#[inline]
fn retract_sole_guard() {
    // Release: a revoker that observes the count reach zero also
    // observes the borrow counter this guard restored.
    let n = SOLE_GUARDS.load(Ordering::Relaxed);
    SOLE_GUARDS.store(n.saturating_sub(1), Ordering::Release);
}

/// A second thread runs VM code. Under the GIL nothing else changes:
/// counts stay plain and borrows lock-free (see [`gil_orders_counts`]).
#[cold]
fn second_thread(thread_id: u64) {
    if !VM_THREADS.load(Ordering::Relaxed) {
        if std::env::var_os("WEAVEPY_CELLS_TRACE").is_some() {
            eprintln!(
                "[cells] thread {thread_id:#x} joins {:#x}",
                FIRST.load(Ordering::Relaxed)
            );
        }
        VM_THREADS.store(true, Ordering::SeqCst);
    }
    if !gil_orders_counts() {
        share_all();
    }
}

/// Make counts atomic and take every cell off the lock-free path: some
/// thread will touch objects without the GIL. Only the thread that
/// performs the transition drains, so a thread that already sees cells
/// shared, including one backing out of its own fast path, never waits
/// on a guard it is itself holding.
fn share_all() {
    VM_THREADS.store(true, Ordering::SeqCst);
    RC_SHARED.store(true, Ordering::SeqCst);
    if CELLS_SHARED.swap(true, Ordering::SeqCst) {
        return;
    }
    if std::env::var_os("WEAVEPY_CELLS_TRACE").is_some() {
        eprintln!("[cells] shared: borrows take the lock word from here on");
    }
    // After this every thread has executed a full barrier: a borrow that
    // read the flag as clear did so before it, and its guard store --
    // program-ordered before that read and compiler-fenced -- is therefore
    // visible to the drain below. (The facility is registered here, the
    // first time a barrier is due.)
    enable_asymmetric_barrier();
    heavy_barrier();
    // A caller that holds the GIL has nothing to wait for: the counted
    // guards are its own (every other thread's left the count when it
    // gave the GIL up), and none of them can go while it waits here.
    // (Waiting was a hang whenever one was live: a thread registering
    // beside a main thread blocked in a call with a borrow held.)
    if crate::gil::holds_gil_lock() {
        return;
    }
    // Without the GIL (free-threading starting up, a thread that runs
    // the VM with no GIL at all) the drain is what makes the transition
    // safe. With cells touched outside the GIL it waits for good; while
    // the GIL guards every cell a count that stays up can only be a lost
    // update, and past a bound the caller goes on.
    let bounded = !CELLS_UNGUARDED.load(Ordering::SeqCst) && !crate::gil::free_threading_enabled();
    let start = std::time::Instant::now();
    let mut spins = 0u32;
    while SOLE_GUARDS.load(Ordering::SeqCst) > 0 {
        std::hint::spin_loop();
        spins = spins.wrapping_add(1);
        if bounded && spins.is_multiple_of(1024) && start.elapsed() >= DRAIN_BOUND {
            if std::env::var_os("WEAVEPY_CELLS_TRACE").is_some() {
                eprintln!(
                    "[cells] drain gave up after {:?}: {} guard(s) outstanding",
                    start.elapsed(),
                    SOLE_GUARDS.load(Ordering::SeqCst)
                );
            }
            break;
        }
    }
}

/// How long [`share_all`] waits for lock-free guards while the GIL guards
/// every cell.
const DRAIN_BOUND: std::time::Duration = std::time::Duration::from_millis(50);

/// Record that `thread_id` is about to run VM code. Called from the GIL
/// acquire path (and free-threading start-up); the first thread to
/// register is the only one until a second appears (see
/// [`second_thread`]).
#[inline]
pub fn note_vm_thread(thread_id: u64) {
    if CELLS_SHARED.load(Ordering::Relaxed) {
        return;
    }
    let first = FIRST.load(Ordering::Relaxed);
    if first == thread_id {
        return;
    }
    if first == 0 {
        match FIRST.compare_exchange(0, thread_id, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return,
            Err(first) if first == thread_id => return,
            Err(_) => {}
        }
    }
    second_thread(thread_id);
}

/// Set once a thread the VM didn't start (a C thread entering through
/// `PyGILState_Ensure`, say) takes the GIL: nothing says when it's gone, so
/// the bias is never restored (see [`restore_bias`]).
static FOREIGN_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

std::thread_local! {
    /// Whether this thread is known to the VM: the first to register, or a
    /// worker it started (see [`note_vm_worker`]). Checked at its first
    /// GIL acquire ([`note_gil_thread`]).
    static KNOWN_THREAD: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Mark the calling thread as a worker the VM started, before it first
/// takes the GIL.
pub(crate) fn note_vm_worker() {
    KNOWN_THREAD.with(|k| k.set(1));
}

/// Called with the GIL just taken (after [`note_vm_thread`]): a thread
/// that is neither the first to register nor a worker the VM started is
/// foreign (see [`FOREIGN_SEEN`]).
#[inline]
pub(crate) fn note_gil_thread(thread_id: u64) {
    // (The first thread is known, and stays the first.)
    if FIRST.load(Ordering::Relaxed) == thread_id {
        return;
    }
    let _ = KNOWN_THREAD.try_with(|k| {
        if k.get() == 0 {
            k.set(1);
            if FIRST.load(Ordering::Acquire) != thread_id {
                // (Under the GIL just taken: counts are atomic and
                // borrows locked before this thread, whose discipline
                // is its own, touches an object.)
                FOREIGN_SEEN.store(true, Ordering::SeqCst);
                share_all();
                crate::gil::second_thread_comes();
            }
        }
    });
}

/// Back to one thread: the caller, `thread_id`, has joined every worker's
/// OS thread, so nothing else can touch an object until a new thread
/// registers or is spawned. Counts go back to plain and borrows to
/// lock-free if they had left (a spawn made without the GIL, a thread
/// that left its outermost scope beside workers). Declined (`false`)
/// after a foreign thread or a thread that touches objects without the
/// GIL appeared, or while this thread holds a cell borrow taken on the
/// locked path.
pub(crate) fn restore_bias(thread_id: u64) -> bool {
    if !VM_THREADS.load(Ordering::SeqCst)
        || CELLS_UNGUARDED.load(Ordering::SeqCst)
        || FOREIGN_SEEN.load(Ordering::SeqCst)
        || FIRST.load(Ordering::SeqCst) != thread_id
    {
        return false;
    }
    if CELLS_SHARED.load(Ordering::SeqCst)
        && (cell_guards_live() || SOLE_GUARDS.load(Ordering::SeqCst) != 0)
    {
        return false;
    }
    if std::env::var_os("WEAVEPY_CELLS_TRACE").is_some() {
        eprintln!("[cells] thread {thread_id:#x} is the only one again");
    }
    CELLS_SHARED.store(false, Ordering::SeqCst);
    RC_SHARED.store(false, Ordering::SeqCst);
    VM_THREADS.store(false, Ordering::SeqCst);
    true
}

/// Every cell is shared from now on (free-threading, a foreign thread
/// that may touch objects without the GIL).
/// Test hook: revoke the borrow bias -- every thread takes the locked
/// path from now on -- *without* declaring that cells are touched
/// outside the GIL. The unit-test binary is one process, and
/// [`mark_cells_shared`]'s second effect (see [`CELLS_UNGUARDED`]) would
/// switch off guardless reads for every test that runs after, which the
/// tier-2 attribute tests would then report as deopts.
#[cfg(test)]
pub(crate) fn revoke_bias_for_test() {
    share_all();
}

pub fn mark_cells_shared() {
    UNGUARDED_FOR_GOOD.store(true, Ordering::SeqCst);
    unguard_cells_for_threads();
}

/// Whether a thread that isn't Python's looks at cells without the GIL (see
/// [`mark_cells_shared`]).
static UNGUARDED_FOR_GOOD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// [`mark_cells_shared`] for as long as Python's threads run without the GIL
/// (see [`crate::gil::second_thread_comes`]).
pub(crate) fn unguard_cells_for_threads() {
    if CELLS_UNGUARDED.load(Ordering::Relaxed) && CELLS_SHARED.load(Ordering::Relaxed) {
        return;
    }
    // Ordered before the revocation: a thread that observes the bias
    // gone must also observe that guardless reads are off. (With the
    // flag set, the revocation makes counts atomic too.)
    CELLS_UNGUARDED.store(true, Ordering::SeqCst);
    share_all();
}

/// Whether `thread_id`, the calling thread, which has joined every worker, is
/// the only one that can touch an object, and has no borrow.
pub(crate) fn only_thread(thread_id: u64) -> bool {
    !UNGUARDED_FOR_GOOD.load(Ordering::SeqCst)
        && !FOREIGN_SEEN.load(Ordering::SeqCst)
        && FIRST.load(Ordering::SeqCst) == thread_id
        && !cell_guards_live()
        && SOLE_GUARDS.load(Ordering::SeqCst) == 0
}

/// [`unguard_cells_for_threads`] undone, for the one thread that is left.
pub(crate) fn guard_cells_again() {
    CELLS_UNGUARDED.store(false, Ordering::SeqCst);
}

// `try_with`, not `with`, throughout: guards can be dropped from TLS
// destructors at thread teardown, where the counter cell itself may
// already be gone — the count is then irrelevant, so a no-op is right.
#[inline]
fn note_cell_guard_released(tls: *const CellTls) {
    if tls.is_null() {
        return;
    }
    // SAFETY: the pointer was taken from this thread's live TLS block
    // when the guard was created; guards are `!Send`, so this runs on
    // the same thread, and the block outlives every guard created from
    // it (a guard dropped from a TLS destructor took a null pointer).
    let t = unsafe { &*tls };
    t.live_guards.set(t.live_guards.get().saturating_sub(1));
}

/// True iff the calling thread holds at least one live [`GilCell`]
/// borrow guard. The GIL hand-off checkpoint refuses to yield while
/// this is true (see [`CELL_TLS`]).
#[inline]
pub fn cell_guards_live() -> bool {
    // (The count is the GIL holder's, so the caller's; in a debug or test
    // build, whose threads run without a GIL between them, the first
    // thread's.)
    if SOLE_GUARDS.load(Ordering::Relaxed) > 0
        && (cfg!(not(any(debug_assertions, test)))
            || FIRST.load(Ordering::Relaxed) == crate::gil::current_thread_id())
    {
        return true;
    }
    CELL_TLS
        .try_with(|t| t.live_guards.get() > 0)
        .unwrap_or(false)
}

/// Error returned by [`GilCell::try_borrow`] when the cell is
/// already mutably borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowError;

impl fmt::Display for BorrowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("already mutably borrowed")
    }
}

impl std::error::Error for BorrowError {}

/// Error returned by [`GilCell::try_borrow_mut`] when the cell is
/// already borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowMutError;

impl fmt::Display for BorrowMutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("already borrowed")
    }
}

impl std::error::Error for BorrowMutError {}

impl<T> GilCell<T> {
    /// Where the borrow counter (an `i32`: negative while mutably
    /// borrowed) and the payload sit, for native code that peeks.
    pub(crate) const BORROW_OFFSET: usize = std::mem::offset_of!(Self, borrow);
    pub(crate) const DATA_OFFSET: usize = std::mem::offset_of!(Self, data);

    /// Build a cell holding `value`. `const`-callable so the
    /// codebase's existing `thread_local!{ static FOO: RefCell<…> =
    /// const { RefCell::new(None) }; }` patterns keep working.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self {
            borrow: AtomicI32::new(0),
            owner: AtomicU32::new(0),
            data: UnsafeCell::new(value),
        }
    }

    /// Move out the cell's payload, consuming the cell.
    pub fn into_inner(self) -> T {
        // The lock carries no payload; the data cell's `into_inner`
        // extracts the value.
        self.data.into_inner()
    }

    /// Reinitialise the cell's lock in a `fork(2)` child, preserving the
    /// payload. `parking_lot::ReentrantMutex` is not fork-safe: a sibling
    /// thread that vanished in the fork may have held `inner` (or left
    /// `borrow` non-zero), so the inherited lock would wedge the child's next
    /// `borrow()` forever. Rebuild the mutex around the *existing* payload —
    /// the exact analogue of CPython reinitialising a `pthread_mutex` in
    /// `PyOS_AfterFork_Child`. `into_inner` extracts the payload by value
    /// without taking the (possibly poisoned) lock, so this never blocks.
    ///
    /// Retained for callers that proactively reset specific cells in the fork
    /// child (e.g. the cycle collector's `GcState`). Equivalent to the lazy
    /// recovery [`borrow`](Self::borrow) now performs on demand, but eager.
    ///
    /// # Safety
    ///
    /// `this` must point at a live `GilCell<T>` on the lone surviving
    /// thread of a fork child, where nothing else can be touching the cell — so
    /// the in-place rebuild cannot race, and the payload, last mutated under
    /// the GIL the forking thread now holds, is in a consistent state.
    pub unsafe fn reinit_lock_after_fork(this: *mut Self) {
        unsafe { (*this).rebuild_lock() }
    }
}

/// What a watched cell's borrow counter has on top of its readers (see
/// [`GilCell::watch`]).
const WATCHED: i32 = 1 << 30;

/// The borrow counter of a watched cell whose value is
/// [away](GilCell::send_away): below zero, as if it were being written to,
/// for whoever only asks whether it may read or write.
const AWAY: i32 = i32::MIN;

/// What brings the value of the cell at an address up to date, which was
/// [away](GilCell::send_away).
static BRING_BACK: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

/// What does so for every cell whose value may be out of date.
static BRING_ALL_BACK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Have `one` called with the address of each cell whose value is away and is
/// asked for, and `all` when every such value is to be brought up to date.
/// `one` ends that first ([`GilCell::end_away`]), so that it can have the cell
/// itself, and runs no Python code.
pub fn register_away(one: fn(usize), all: fn()) {
    let _ = BRING_BACK.set(one);
    let _ = BRING_ALL_BACK.set(all);
}

/// Bring every value that is away up to date.
pub(crate) fn bring_all_back() {
    if let Some(all) = BRING_ALL_BACK.get() {
        all();
    }
}

/// Whether a watched cell was borrowed to be written to.
static WATCHED_WRITTEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The cells that were, for whoever asks with [`take_written_cells`], and how
/// many: more than there are places for if not all of them are known.
static WRITTEN_CELLS: [AtomicUsize; WRITTEN_KEPT] = [const { AtomicUsize::new(0) }; WRITTEN_KEPT];
static WRITTEN_COUNT: AtomicUsize = AtomicUsize::new(0);

/// How many written cells are told apart.
pub const WRITTEN_KEPT: usize = 64;

/// Whether a watched cell was borrowed mutably since
/// [`take_watched_written`] was last called.
#[inline]
pub fn watched_written() -> bool {
    WATCHED_WRITTEN.load(Ordering::Relaxed)
}

/// [`watched_written`], answered once.
#[inline]
pub fn take_watched_written() -> bool {
    WATCHED_WRITTEN.swap(false, Ordering::Relaxed)
}

/// Whether [`take_written_cells`] has anything to say.
#[inline]
pub fn any_written_cells() -> bool {
    WRITTEN_COUNT.load(Ordering::Relaxed) != 0
}

/// The addresses of the watched cells that were borrowed mutably since this
/// was last called, of which [`watched_written`] goes on telling: how many of
/// `cells` they fill, or `None` if any of all the cells may have been.
#[inline]
pub fn take_written_cells(cells: &mut [usize; WRITTEN_KEPT]) -> Option<usize> {
    if WRITTEN_COUNT.load(Ordering::Relaxed) == 0 {
        return Some(0);
    }
    let n = WRITTEN_COUNT.swap(0, Ordering::Relaxed);
    if n > WRITTEN_KEPT {
        return None;
    }
    for (to, cell) in cells.iter_mut().zip(&WRITTEN_CELLS[..n]) {
        *to = cell.load(Ordering::Relaxed);
    }
    Some(n)
}

/// Have [`watched_written`] say yes, and [`take_written_cells`] that any may
/// have been.
#[inline]
pub fn note_watched_written() {
    WRITTEN_COUNT.store(WRITTEN_KEPT + 1, Ordering::Relaxed);
    say_watched_written();
}

/// Have [`watched_written`] say yes: the caller knows which cells those are.
#[inline]
pub fn say_watched_written() {
    WATCHED_WRITTEN.store(true, Ordering::Relaxed);
}

/// The watched cell at `cell` is about to be written to.
#[inline]
fn note_written_cell(cell: usize) {
    let n = WRITTEN_COUNT.fetch_add(1, Ordering::Relaxed);
    if let Some(place) = WRITTEN_CELLS.get(n) {
        place.store(cell, Ordering::Relaxed);
    }
    say_watched_written();
}

impl<T: ?Sized> GilCell<T> {
    /// Watch the cell: the next mutable borrow of it, which ends the watch,
    /// sets [`watched_written`]. `false` if it can't be watched now.
    ///
    /// Whoever keeps a copy of a value and has to know whether the value
    /// changed asks one flag, then, and not each value. (Everything that may
    /// write in the value finds that the counter isn't zero, compiled code
    /// included, and comes to [`Self::claim_watched`].)
    #[inline]
    pub fn watch(&self) -> bool {
        let borrow = self.borrow.load(Ordering::Relaxed);
        if cells_unguarded() || borrow < 0 {
            return borrow == AWAY;
        }
        self.borrow.store(borrow | WATCHED, Ordering::Relaxed);
        true
    }

    /// Have the value of the cell, a watched one, be away: someone else may
    /// change the copy they have, which counts from then on. The next borrow
    /// or view of it of any kind asks for the value first (see
    /// [`register_away`]). `false`, with nothing done, if the cell isn't
    /// watched, or is borrowed.
    ///
    /// Whoever hands out copies of many values needn't compare all of them
    /// when they are done with, then, but only those that are asked for.
    /// (Compiled code finds the counter below zero, as while the cell is
    /// written to, and leaves the access to the functions here.)
    #[inline]
    pub fn send_away(&self) -> bool {
        match self.borrow.load(Ordering::Relaxed) {
            AWAY => true,
            WATCHED if !cells_unguarded() => {
                self.borrow.store(AWAY, Ordering::Relaxed);
                true
            }
            _ => false,
        }
    }

    /// Whether the value is [away](Self::send_away).
    #[inline]
    pub fn is_away(&self) -> bool {
        self.borrow.load(Ordering::Relaxed) == AWAY
    }

    /// Have the value be there again, and watched, whatever it is: whether it
    /// was [away](Self::send_away).
    #[inline]
    pub fn end_away(&self) -> bool {
        let was = self.is_away();
        if was {
            self.borrow.store(WATCHED, Ordering::Relaxed);
        }
        was
    }

    /// Bring the value up to date if it's [away](Self::send_away), given the
    /// counter, which is below zero: whether it was.
    #[cold]
    #[inline(never)]
    fn bring_back(&self) -> bool {
        if !self.is_away() {
            return false;
        }
        if let Some(bring) = BRING_BACK.get() {
            bring(std::ptr::from_ref(self).cast::<()>() as usize);
        }
        // (It is by now, unless nobody knows of it any more.)
        self.end_away();
        true
    }

    /// A view of the value as it is here, [away](Self::send_away) or not.
    ///
    /// # Safety
    ///
    /// As [`Self::peek`]'s.
    #[inline]
    pub unsafe fn peek_as_it_is(&self) -> Option<&T> {
        if self.is_away() {
            // SAFETY: nothing borrows a cell whose value is away.
            return Some(unsafe { &*self.data.get() });
        }
        // SAFETY: the caller's contract.
        unsafe { self.peek() }
    }

    /// Whether the cell is watched, and wasn't written to since.
    #[inline]
    pub fn is_watched(&self) -> bool {
        let borrow = self.borrow.load(Ordering::Relaxed);
        borrow > 0 && borrow & WATCHED != 0 || borrow == AWAY
    }

    /// End the watch, with nothing noted: whether the cell was watched. For
    /// whoever keeps the copy, and is about to write in both.
    #[inline]
    pub fn unwatch(&self) -> bool {
        let borrow = self.borrow.load(Ordering::Relaxed);
        if borrow != WATCHED && borrow != AWAY {
            return false;
        }
        self.borrow.store(0, Ordering::Relaxed);
        true
    }

    /// Whether the counter, `borrow`, isn't zero only because the cell is
    /// watched. If so it no longer is.
    #[cold]
    fn claim_watched(&self, borrow: i32) -> bool {
        if borrow == AWAY {
            return self.bring_back() && {
                let borrow = self.borrow.load(Ordering::Relaxed);
                borrow == 0 || self.claim_watched(borrow)
            };
        }
        if borrow != WATCHED {
            return false;
        }
        note_written_cell(std::ptr::from_ref(self).cast::<()>() as usize);
        self.borrow.store(0, Ordering::Relaxed);
        true
    }

    /// Acquire the cross-thread reentrant lock; `true` if this call took
    /// it (and so must release it), `false` on a same-thread reentry.
    ///
    /// The two hot cases are branch-one: *fresh acquire* (owner is 0 —
    /// one compare-exchange) and *same-thread reentry* (owner is us —
    /// one relaxed load). Cross-thread contention and `fork(2)` recovery
    /// live in the cold path.
    #[inline]
    fn lock_acquire(&self) -> bool {
        self.lock_acquire_as(current_cell_id())
    }

    /// [`Self::lock_acquire`] with the caller's cell id in hand.
    #[inline]
    fn lock_acquire_as(&self, me: u32) -> bool {
        // (Waiting however long, it has the lock.)
        self.lock_or_none(me, false).unwrap_or(false)
    }

    /// [`Self::lock_acquire_as`] for a borrow that may fail. `None` while the
    /// calling thread has the world stopped and a thread that stands still
    /// has the lock.
    #[inline(always)]
    fn lock_or_none(&self, me: u32, may_fail: bool) -> Option<bool> {
        // Same-thread reentry: the owner field can only equal `me` if
        // this thread stored it, so the relaxed load is authoritative.
        if self.owner.load(Ordering::Relaxed) == me {
            return Some(false);
        }
        if self
            .owner
            .compare_exchange(0, me, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return Some(true);
        }
        self.lock_contended(me, may_fail).then_some(true)
    }

    /// Contended / fork-recovery acquire.
    ///
    /// Under the GIL only the GIL holder ever borrows a `GilCell`, so
    /// genuine cross-thread contention is rare and short (a C-API
    /// thread poking a shared container). Spin briefly, then yield.
    ///
    /// `fork(2)` recovery: the child keeps just the forking thread, yet
    /// inherits every lock word exactly as it stood in the parent —
    /// including cells a sibling thread (now vanished) was mid-borrow
    /// on. That owner can never release, so a contended lock in a
    /// process with exactly **one** live OS thread cannot have a living
    /// owner — steal it and reset the borrow counter. With two or more
    /// live threads the contention is genuine; keep waiting.
    ///
    /// `false`: see [`Self::lock_or_none`].
    #[cold]
    fn lock_contended(&self, me: u32, may_fail: bool) -> bool {
        let mut spins = 0u32;
        loop {
            if self
                .owner
                .compare_exchange_weak(0, me, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return true;
            }
            spins += 1;
            if spins < 64 {
                std::hint::spin_loop();
            } else {
                if may_fail && crate::world::stopped_here() {
                    return false;
                }
                if spins.is_multiple_of(64)
                    && crate::stdlib::os_process::count_os_threads() == Some(1)
                {
                    // Fork orphan: no living owner. Steal.
                    note_watched_written();
                    self.borrow.store(0, Ordering::Release);
                    self.owner.store(me, Ordering::Release);
                    return true;
                }
                give_way();
            }
        }
    }

    /// Release the lock, which the caller took fresh (see
    /// [`Self::owner`]).
    #[inline]
    fn lock_release(&self) {
        self.owner.store(0, Ordering::Release);
    }

    /// A guard of [`Self::try_borrow_locked`]'s or its `mut` twin's ends,
    /// `last` of this thread's on the cell: out of line, as they are.
    #[inline(never)]
    fn end_locked(&self, last: bool, tls: *const CellTls) {
        if last {
            self.lock_release();
        }
        note_cell_guard_released(tls);
    }

    /// Replace the cross-thread lock state with a pristine one, leaving the
    /// payload untouched. Resets the borrow counter too, since an orphaned
    /// lock may have been left mid-borrow.
    ///
    /// SAFETY: the caller must guarantee no other thread can be touching this
    /// cell for the duration of the call (the lone surviving thread of a
    /// `fork(2)` child satisfies this).
    unsafe fn rebuild_lock(&self) {
        note_watched_written();
        self.borrow.store(0, Ordering::Release);
        self.owner.store(0, Ordering::Release);
    }

    /// Borrow the cell immutably. Multiple immutable borrows can
    /// coexist on the same thread. Panics if a mutable borrow is
    /// already live (matches `std::cell::RefCell::borrow`).
    #[track_caller]
    pub fn borrow(&self) -> Ref<'_, T> {
        self.try_borrow()
            .expect("GilCell::borrow: cell is mutably borrowed")
    }

    /// Borrow the cell mutably. Panics if any borrow is already
    /// live (matches `std::cell::RefCell::borrow_mut`).
    #[track_caller]
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        self.try_borrow_mut()
            .expect("GilCell::borrow_mut: cell is already borrowed")
    }

    /// Non-panicking variant of [`borrow`](Self::borrow). Returns
    /// [`BorrowError`] if a mutable borrow is live.
    #[inline]
    pub fn try_borrow(&self) -> Result<Ref<'_, T>, BorrowError> {
        if biased_here() {
            // Publish the guard *before* claiming the counter, so a
            // revoker's drain (see `share_all`) covers the claim.
            publish_sole_guard();
            if self.borrow_shared(false) {
                // SAFETY: the counter is `>= 1`, so no `&mut T` to the
                // data exists, and this is the biased thread (see
                // `biased_here`), so no other thread is inside the cell.
                let value: &T = unsafe { &*self.data.get() };
                return Ok(Ref {
                    cell: self,
                    value,
                    tls: SOLE_TAG,
                    _not_send: std::marker::PhantomData,
                });
            }
            retract_sole_guard();
            return Err(BorrowError);
        }
        self.try_borrow_locked()
    }

    /// [`Self::try_borrow`] once cells are shared: out of line, so the
    /// thread-local address it needs is never hoisted into a caller's
    /// hot loop.
    #[cold]
    #[inline(never)]
    fn try_borrow_locked(&self) -> Result<Ref<'_, T>, BorrowError> {
        let mut fresh = false;
        // One thread-local access covers the lock word's owner id and
        // the live-guard count. If the block is already torn down (a
        // guard taken from a TLS destructor) fall back to the uncached
        // id and skip the count, which is irrelevant by then.
        let (ok, tls) = CELL_TLS
            .try_with(|t| {
                // Every thread that borrows through the lock registers
                // here, so the bias is only ever held while its owner
                // really is the one thread touching cells — a raw
                // thread, a pool worker or a C-API caller revokes it
                // before it can reach the data.
                note_vm_thread(t.thread_id());
                let Some(f) = self.lock_or_none(t.cell_id(), true) else {
                    return (false, std::ptr::null());
                };
                fresh = f;
                if self.borrow_shared(fresh) {
                    t.live_guards.set(t.live_guards.get() + 1);
                    (true, std::ptr::from_ref(t))
                } else {
                    (false, std::ptr::null())
                }
            })
            .unwrap_or_else(|_| {
                fresh = self.lock_acquire();
                (self.borrow_shared(fresh), std::ptr::null())
            });
        if !ok {
            return Err(BorrowError);
        }
        // SAFETY: we hold the reentrant lock (so no other thread
        // can race) and the borrow counter is `>= 1` (so no `&mut T`
        // to the data exists). The raw dereference yields a shared
        // reference valid for as long as the guard (and thus the
        // lock) is held.
        let value: &T = unsafe { &*self.data.get() };
        Ok(Ref {
            cell: self,
            value,
            tls,
            _not_send: std::marker::PhantomData,
        })
    }

    /// Bump the borrow counter under the held lock. If we observed a
    /// negative value (a mutable borrow is live on this thread — the
    /// reentrant lock let us in), unwind, release the lock if this
    /// attempt took it (`fresh`), and report failure.
    #[inline]
    fn borrow_shared(&self, fresh: bool) -> bool {
        // A real read-modify-write, on both the locked and the biased
        // path. The lock word serializes the locked path against itself,
        // but the biased thread borrows without it, so a plain
        // load/store pair here would let the two lose each other's
        // updates and hand out a `&mut T` alongside a live `&T`.
        let mut prev = self.borrow.load(Ordering::Relaxed);
        if prev < 0 && self.bring_back() {
            prev = self.borrow.load(Ordering::Relaxed);
        }
        if prev < 0 || prev == i32::MAX {
            if fresh {
                self.lock_release();
            }
            return false;
        }
        self.borrow.store(prev + 1, Ordering::Relaxed);
        true
    }

    /// Claim the exclusive borrow under the held lock: only succeeds if
    /// the counter is exactly zero (no shared borrow and no nested
    /// mutable borrow); releases the lock if this attempt took it
    /// (`fresh`) and reports failure otherwise.
    #[inline]
    fn borrow_exclusive(&self, fresh: bool) -> bool {
        let borrow = self.borrow.load(Ordering::Relaxed);
        if borrow != 0 && !self.claim_watched(borrow) {
            if fresh {
                self.lock_release();
            }
            return false;
        }
        self.borrow.store(-1, Ordering::Relaxed);
        true
    }

    /// Non-panicking variant of [`borrow_mut`](Self::borrow_mut).
    /// Returns [`BorrowMutError`] if any borrow is live.
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_, T>, BorrowMutError> {
        if biased_here() {
            // Guard first, then claim — see `try_borrow`.
            publish_sole_guard();
            if !self.borrow_exclusive(false) {
                retract_sole_guard();
                return Err(BorrowMutError);
            }
            // SAFETY: as in `try_borrow_mut_locked`; the exclusive count
            // is ours and the bias still held after publishing.
            let value: &mut T = unsafe { &mut *self.data.get() };
            return Ok(RefMut {
                cell: self,
                value,
                tls: SOLE_TAG,
                _not_send: std::marker::PhantomData,
            });
        }
        self.try_borrow_mut_locked()
    }

    /// [`Self::try_borrow_mut`] once cells are shared (see
    /// [`Self::try_borrow_locked`]).
    #[cold]
    #[inline(never)]
    fn try_borrow_mut_locked(&self) -> Result<RefMut<'_, T>, BorrowMutError> {
        let mut fresh = false;
        let (ok, tls) = CELL_TLS
            .try_with(|t| {
                // Registers the caller — see `try_borrow_locked`.
                note_vm_thread(t.thread_id());
                let Some(f) = self.lock_or_none(t.cell_id(), true) else {
                    return (false, std::ptr::null());
                };
                fresh = f;
                if self.borrow_exclusive(fresh) {
                    t.live_guards.set(t.live_guards.get() + 1);
                    (true, std::ptr::from_ref(t))
                } else {
                    (false, std::ptr::null())
                }
            })
            .unwrap_or_else(|_| {
                fresh = self.lock_acquire();
                (self.borrow_exclusive(fresh), std::ptr::null())
            });
        if !ok {
            return Err(BorrowMutError);
        }
        // SAFETY: reentrant lock held; borrow counter is `-1` so
        // no other `&T` or `&mut T` to the data exists. Safe to
        // hand out an exclusive `&mut T` for the lock's lifetime.
        let value: &mut T = unsafe { &mut *self.data.get() };
        Ok(RefMut {
            cell: self,
            value,
            tls,
            _not_send: std::marker::PhantomData,
        })
    }

    /// Exclusive access through an exclusive reference: no lock, no
    /// borrow bookkeeping (matches `std::cell::RefCell::get_mut`).
    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }

    /// Returns a raw pointer to the inner data. Doesn't claim any
    /// borrow; the caller is responsible for ensuring the pointer
    /// isn't dereferenced concurrently with another borrow.
    /// A shared view that registers no guard: `None` while the cell is
    /// exclusively borrowed or cells are shared across threads.
    ///
    /// # Safety
    ///
    /// The reference must be dropped before anything that could borrow
    /// this cell mutably runs (no Python code, no nested `borrow_mut`):
    /// a read-only peek between two instructions.
    #[inline]
    pub unsafe fn peek(&self) -> Option<&T> {
        if cells_unguarded() || self.borrow.load(Ordering::Relaxed) < 0 && !self.bring_back() {
            return None;
        }
        // SAFETY: no exclusive borrow is live (checked above) and the
        // caller keeps this view from outliving any code that could take
        // one.
        Some(unsafe { &*self.data.get() })
    }

    /// [`Self::peek`]'s exclusive form: the value, without a guard, when
    /// cells are unshared and no borrow at all is live.
    ///
    /// # Safety
    ///
    /// The caller keeps the reference from outliving any code that could
    /// borrow this cell (nothing between the check and the last use may
    /// run code that reaches it).
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn peek_mut(&self) -> Option<&mut T> {
        if cells_unguarded() {
            return None;
        }
        // SAFETY: just tested; the rest is the caller's.
        unsafe { self.peek_guarded_mut() }
    }

    /// [`Self::peek`] for a caller that has tested [`cells_unguarded`]
    /// itself, once for a run of reads between which nothing can change it.
    ///
    /// # Safety
    ///
    /// As [`Self::peek`], with `cells_unguarded` false.
    #[inline(always)]
    pub(crate) unsafe fn peek_guarded(&self) -> Option<&T> {
        if self.borrow.load(Ordering::Relaxed) < 0 && !self.bring_back() {
            return None;
        }
        // SAFETY: as in `peek`.
        Some(unsafe { &*self.data.get() })
    }

    /// [`Self::peek_mut`], as [`Self::peek_guarded`].
    ///
    /// # Safety
    ///
    /// As [`Self::peek_mut`], with `cells_unguarded` false.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub(crate) unsafe fn peek_guarded_mut(&self) -> Option<&mut T> {
        let borrow = self.borrow.load(Ordering::Relaxed);
        if borrow != 0 && !self.claim_watched(borrow) {
            return None;
        }
        // SAFETY: no borrow is live (checked above) and the caller keeps
        // this view from outliving any code that could take one.
        Some(unsafe { &mut *self.data.get() })
    }

    pub fn as_ptr(&self) -> *mut T {
        self.data.get()
    }
}

impl<T> GilCell<T> {
    /// Replace the inner value with `new`, returning the old one.
    pub fn replace(&self, new: T) -> T {
        std::mem::replace(&mut *self.borrow_mut(), new)
    }

    /// Apply `f` to the current value, then store its return into
    /// the cell. Returns the previous value.
    pub fn replace_with<F>(&self, f: F) -> T
    where
        F: FnOnce(&mut T) -> T,
    {
        let mut guard = self.borrow_mut();
        let new = f(&mut guard);
        std::mem::replace(&mut *guard, new)
    }

    /// Swap the contents of two cells. The cells may be the same
    /// (no-op).
    pub fn swap(&self, other: &Self) {
        if std::ptr::eq(self, other) {
            return;
        }
        let mut a = self.borrow_mut();
        let mut b = other.borrow_mut();
        std::mem::swap(&mut *a, &mut *b);
    }

    /// Move the value out, leaving `Default::default()` in its
    /// place.
    pub fn take(&self) -> T
    where
        T: Default,
    {
        std::mem::take(&mut *self.borrow_mut())
    }
}

impl<T: Copy> GilCell<T> {
    /// Get the inner value (copying it). Equivalent to
    /// `*self.borrow()` but skips guard construction and the
    /// [`CELL_TLS`] live-guard bookkeeping (RFC 0058 WS2): a `Copy`
    /// read cannot re-enter Python, so no GIL hand-off can occur
    /// while the lock is held — the yield-refusal counter exists
    /// only for guards that outlive a re-entrant call. `Cell::get`
    /// on object fields is the single hottest operation in the
    /// interpreter, and the two thread-local touches per access
    /// dominated its cost.
    #[track_caller]
    pub fn get(&self) -> T {
        // RFC 0065 (WS2): the documented fast path, restored. Debug
        // builds keep the checked `borrow()` route so misuse (a `get`
        // racing a live same-thread `borrow_mut`) still surfaces as a
        // panic under `cargo test`; release builds read the payload
        // directly under the owner lock — no borrow-counter RMWs, no
        // guard construction, no `CELL_TLS` thread-local
        // touches.
        #[cfg(debug_assertions)]
        {
            *self.borrow()
        }
        #[cfg(not(debug_assertions))]
        {
            let fresh = self.lock_acquire();
            // SAFETY: the owner lock is held, so no other thread can
            // touch the payload; a `T: Copy` read cannot re-enter
            // Python, so no GIL hand-off (and thus no cross-thread
            // mutation) can occur while the lock is held. A same-thread
            // outstanding `&mut T` cannot exist mid-`get` because the
            // interpreter never suspends between a `borrow_mut` and its
            // guard drop without going through a call boundary, and
            // `Copy` cells are never borrowed across call boundaries.
            let v = unsafe { *self.data.get() };
            if fresh {
                self.lock_release();
            }
            v
        }
    }

    /// Replace the inner value with `value`. Equivalent to
    /// `*self.borrow_mut() = value` minus the guard machinery — see
    /// [`Self::get`] for why that's sound.
    #[track_caller]
    pub fn set(&self, value: T) {
        // RFC 0065 (WS2): symmetric fast path; see `get`.
        #[cfg(debug_assertions)]
        {
            *self.borrow_mut() = value;
        }
        #[cfg(not(debug_assertions))]
        {
            let fresh = self.lock_acquire();
            // SAFETY: as in `get`; the write is a plain `Copy` store
            // under the owner lock.
            unsafe { *self.data.get() = value };
            if fresh {
                self.lock_release();
            }
        }
    }
}

impl<T: Default> Default for GilCell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for GilCell<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: Clone> Clone for GilCell<T> {
    fn clone(&self) -> Self {
        Self::new(self.borrow().clone())
    }
}

impl<T: fmt::Debug> fmt::Debug for GilCell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.try_borrow() {
            Ok(borrow) => f.debug_tuple("GilCell").field(&*borrow).finish(),
            Err(_) => f.debug_tuple("GilCell").field(&"<borrowed>").finish(),
        }
    }
}

impl<T: PartialEq> PartialEq for GilCell<T> {
    fn eq(&self, other: &Self) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        *self.borrow() == *other.borrow()
    }
}

impl<T: Eq> Eq for GilCell<T> {}

impl<T: PartialOrd> PartialOrd for GilCell<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        self.borrow().partial_cmp(&*other.borrow())
    }
}

impl<T: Ord> Ord for GilCell<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.borrow().cmp(&*other.borrow())
    }
}

impl<T: Hash> Hash for GilCell<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.borrow().hash(state);
    }
}

/// RAII guard returned by [`GilCell::borrow`]. Releases the borrow
/// counter and the cell's reentrant lock on drop.
///
/// `!Send` (via the `PhantomData<*mut ()>` marker): the lock's
/// release must run on the acquiring thread because the lock word
/// names the owning thread.
pub struct Ref<'a, T: ?Sized + 'a> {
    cell: &'a GilCell<T>,
    value: &'a T,
    /// This thread's [`CELL_TLS`] block (null when unavailable), for
    /// the live-guard count at release without a second lookup; or
    /// [`SOLE_TAG`] where the cell's lock word wasn't taken (see
    /// [`CELLS_SHARED`]). (No flag beside it says so: a guard of whole
    /// words moves with none of the stalls of reading back a byte just
    /// written as part of a word.)
    tls: *const CellTls,
    _not_send: std::marker::PhantomData<*mut ()>,
}

impl<T: ?Sized> Deref for Ref<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for Ref<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.value, f)
    }
}

impl<T: ?Sized + fmt::Display> fmt::Display for Ref<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.value, f)
    }
}

impl<T: ?Sized> Drop for Ref<'_, T> {
    fn drop(&mut self) {
        // Plain, like the claim: the guard published in `try_borrow`
        // keeps any revoker out until `note_cell_guard_released` below
        // retires it.
        let count = self.cell.borrow.load(Ordering::Relaxed);
        self.cell.borrow.store(count - 1, Ordering::Relaxed);
        // The last of this thread's guards on the cell releases the lock
        // (all of them hold it, so they are all this thread's).
        if self.tls == SOLE_TAG {
            retract_sole_guard();
        } else {
            self.cell.end_locked(count & !WATCHED == 1, self.tls);
        }
    }
}

/// RAII guard returned by [`GilCell::borrow_mut`]. Resets the
/// borrow counter and releases the cell's reentrant lock on drop.
/// `!Send` for the same reason as [`Ref`].
pub struct RefMut<'a, T: ?Sized + 'a> {
    cell: &'a GilCell<T>,
    value: &'a mut T,
    tls: *const CellTls,
    _not_send: std::marker::PhantomData<*mut ()>,
}

impl<T: ?Sized> Deref for RefMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.value
    }
}

impl<T: ?Sized> DerefMut for RefMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.value
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RefMut<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.value, f)
    }
}

impl<T: ?Sized> Drop for RefMut<'_, T> {
    fn drop(&mut self) {
        // From -1 back to 0 — there's only ever one outstanding
        // mutable borrow at a time, and no other guard holds the lock.
        self.cell.borrow.store(0, Ordering::Relaxed);
        if self.tls == SOLE_TAG {
            retract_sole_guard();
        } else {
            self.cell.end_locked(true, self.tls);
        }
    }
}

// ---------------------------------------------------------------------------
// RFC 0024 — real cross-thread synchronisation primitives.
// ---------------------------------------------------------------------------

/// Let whoever has the lock go on. (`sched_yield` lasts a whole time slice on
/// a busy Mac, 10 ms, for which the caller's priority drops.)
pub(crate) fn give_way() {
    if cfg!(target_vendor = "apple") {
        std::thread::sleep(Duration::from_micros(20));
    } else {
        std::thread::yield_now();
    }
}

/// How long a waiter watches for a lock to come free before it sleeps: about
/// what falling asleep and being woken take. (Two threads that hand work to
/// each other through a queue, an event, or an executor wait no longer than
/// this for each other, and never sleep then.)
fn watch_time() -> Duration {
    static TIME: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *TIME.get_or_init(|| {
        // (With one processor the thread that would free the lock can't run
        // meanwhile.)
        let alone = std::thread::available_parallelism().map_or(true, |n| n.get() < 2);
        Duration::from_micros(if alone { 0 } else { 20 })
    })
}

/// What a thread waits for: another's release of a lock, or the GIL.
#[derive(Clone, Copy)]
pub(crate) enum Watch {
    Lock,
    Gil,
}

/// What `take` gave within [`watch_time`], asked again and again. The caller
/// doesn't hold the GIL. A thread that has watched for the same in vain lately
/// does so only now and then.
pub(crate) fn watch_briefly<T>(what: Watch, take: impl Fn() -> Option<T>) -> Option<T> {
    /// How many threads watch at once: one that waits for work, and one that
    /// has it and waits for the GIL. (More would take the processors from the
    /// thread that they all wait for.)
    const WATCHERS: u32 = 2;
    /// After this many vain watches in a row, only one in as many follows.
    const VAIN: u8 = 8;
    static WATCHING: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        /// For each kind, how many waits have gone by since a watch was of
        /// use.
        static WAITS: [std::cell::Cell<u8>; 2] =
            const { [std::cell::Cell::new(0), std::cell::Cell::new(0)] };
    }
    struct Watching;
    impl Drop for Watching {
        fn drop(&mut self) {
            WATCHING.fetch_sub(1, Ordering::Relaxed);
        }
    }

    let time = watch_time();
    if time.is_zero() {
        return None;
    }
    let waits = WAITS.with(|w| {
        let w = &w[what as usize];
        let waits = w.get();
        // (Past `VAIN`, round and round behind it.)
        w.set(if waits == 2 * VAIN - 1 {
            VAIN
        } else {
            waits + 1
        });
        waits
    });
    if waits > VAIN {
        return None;
    }
    let others = WATCHING.fetch_add(1, Ordering::Relaxed);
    let _watching = Watching;
    if others >= WATCHERS {
        return None;
    }
    let start = Instant::now();
    loop {
        for _ in 0..4 {
            let got = take();
            if got.is_some() {
                WAITS.with(|w| w[what as usize].set(0));
                return got;
            }
            for _ in 0..8 {
                std::hint::spin_loop();
            }
        }
        if start.elapsed() >= time {
            return None;
        }
    }
}

/// A real cross-thread mutex with CPython `_thread.LockType`
/// semantics. `acquire(blocking=True, timeout=-1)` blocks until
/// the lock is available; `acquire(blocking=False)` returns
/// immediately. `release()` unlocks; calling release on an
/// unlocked lock raises `RuntimeError` upstream.
///
/// The lock is *not* reentrant — see [`RealRLock`] for that. The
/// owner thread id is tracked so cross-thread releases can be
/// detected and surfaced as `RuntimeError("release unlocked
/// lock")` per CPython.
#[derive(Debug)]
pub struct RealLock {
    state: Mutex<LockState>,
    /// Where those wait who only want to know that the lock came free.
    cv: Condvar,
    /// Where the starving wait (see [`Turns::starving`]).
    turn: Condvar,
}

#[derive(Debug, Default)]
struct LockState {
    held: bool,
    owner: Option<u64>,
    turns: Turns,
}

/// Whose turn it is at a lock that threads wait for.
#[derive(Debug, Default)]
struct Turns {
    /// Threads blocked in [`RealLock::acquire`],
    /// [`RealLock::acquire_timeout`], or [`RealLock::take_turn`]: waiters
    /// past their turn (see `thread_real::acquire_contended`), whom a
    /// release hands the lock.
    starving: u32,
    /// Released while a waiter was starving: free, and kept for one of
    /// them. [`RealLock::try_acquire`] fails meanwhile, so the releasing
    /// thread can't take the lock back before the waiter it woke has run
    /// (it did every time once that thread's code got fast enough, and a
    /// waiter's acquire took a third of a second).
    reserved: bool,
    /// When a release last kept the lock for a waiter.
    handed: Option<Instant>,
}

/// How long a lock goes without another hand-over after one. Threads that
/// hand a lock over have to switch at every use of it, which costs far more
/// than what they do with it: fifty that all wait for a queue's lock took
/// turns at each item for as long as there were items.
const HANDOFF_EVERY: Duration = Duration::from_millis(5);

impl Turns {
    /// The lock has come free: whether anybody starves for it. It's kept for
    /// one of those now and then only; else whoever comes first gets it.
    fn release(&mut self) -> bool {
        self.reserved = false;
        if self.starving == 0 {
            return false;
        }
        let now = Instant::now();
        if self.handed.is_none_or(|at| now - at >= HANDOFF_EVERY) {
            self.reserved = true;
            self.handed = Some(now);
        }
        true
    }
}

impl Default for RealLock {
    fn default() -> Self {
        Self::new()
    }
}

impl RealLock {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(LockState::default()),
            cv: Condvar::new(),
            turn: Condvar::new(),
        }
    }

    /// Try once without blocking. Returns `true` if acquired.
    pub fn try_acquire(&self, owner: u64) -> bool {
        let mut state = self.state.lock();
        if state.held || state.turns.reserved {
            false
        } else {
            state.held = true;
            state.owner = Some(owner);
            true
        }
    }

    /// Acquire, blocking forever if necessary. A release while this
    /// waits keeps the lock for it (see [`Turns::reserved`]).
    pub fn acquire(&self, owner: u64) {
        let mut state = self.state.lock();
        state.turns.starving += 1;
        while state.held {
            self.turn.wait(&mut state);
        }
        state.turns.starving -= 1;
        state.turns.reserved = false;
        state.held = true;
        state.owner = Some(owner);
    }

    /// Acquire, blocking until the deadline. Returns `true` if
    /// acquired in time.
    pub fn acquire_timeout(&self, owner: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock();
        state.turns.starving += 1;
        while state.held {
            let now = Instant::now();
            let gone = now >= deadline
                || (self.turn.wait_for(&mut state, deadline - now).timed_out() && state.held);
            if gone {
                state.turns.starving -= 1;
                return false;
            }
        }
        state.turns.starving -= 1;
        state.turns.reserved = false;
        state.held = true;
        state.owner = Some(owner);
        true
    }

    /// Wait, past one's turn and without the GIL, until a release keeps the
    /// lock for this thread, which takes it: `true`. `false` once the lock
    /// is free for anyone, whom the caller joins with the GIL in hand, or
    /// after `timeout`.
    pub fn take_turn(&self, owner: u64, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut state = self.state.lock();
        state.turns.starving += 1;
        while state.held {
            let late = match deadline {
                None => {
                    self.turn.wait(&mut state);
                    false
                }
                Some(dl) => self.turn.wait_until(&mut state, dl).timed_out(),
            };
            if late {
                break;
            }
        }
        state.turns.starving -= 1;
        if state.held || !state.turns.reserved {
            return false;
        }
        state.turns.reserved = false;
        state.held = true;
        state.owner = Some(owner);
        true
    }

    /// Block until the lock is free (without taking it) or `timeout`
    /// runs out: the GIL-released half of a contended acquire (see
    /// `thread_real::acquire_contended`).
    pub fn wait_free(&self, timeout: Option<Duration>) {
        let free = || {
            let state = self.state.try_lock()?;
            (!state.held && !state.turns.reserved).then_some(())
        };
        if watch_briefly(Watch::Lock, free).is_some() {
            return;
        }
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut state = self.state.lock();
        while state.held || state.turns.reserved {
            match deadline {
                None => self.cv.wait(&mut state),
                Some(dl) => {
                    if self.cv.wait_until(&mut state, dl).timed_out() {
                        return;
                    }
                }
            }
        }
    }

    /// Release the lock. Returns `Ok(())` on success, `Err` if
    /// the lock isn't held. With a waiter starving, the lock is kept
    /// for it (see [`Turns::reserved`]).
    pub fn release(&self) -> Result<(), &'static str> {
        let mut state = self.state.lock();
        if !state.held {
            return Err("release unlocked lock");
        }
        state.held = false;
        state.owner = None;
        let starving = state.turns.release();
        drop(state);
        // (Of those that starve, the first in line.)
        let line = if starving { &self.turn } else { &self.cv };
        line.notify_one();
        Ok(())
    }

    pub fn is_locked(&self) -> bool {
        let state = self.state.lock();
        state.held || state.turns.reserved
    }

    /// Forcibly return the lock to the fresh, unlocked state, ignoring any
    /// current holder. This backs `_thread.lock._at_fork_reinit()`: after a
    /// `fork()` the child inherits the lock's *memory* but none of the other
    /// threads, so a lock left `held` by a now-defunct thread would deadlock
    /// forever. CPython reinitialises the underlying mutex here
    /// (`pthread_mutex_init`); we do the exact equivalent below.
    ///
    /// We must NOT take `self.state.lock()` or call `self.cv.notify_all()` to
    /// do this: `parking_lot`'s primitives are not `fork`-safe. A sibling
    /// thread that vanished in the `fork(2)` may have held the inner `state`
    /// mutex, or been parked in `cv.wait` — leaving a stale waiter entry (and
    /// possibly a *held bucket lock*) in `parking_lot`'s process-global
    /// parking-lot hash table. Locking `state` would then block on a holder
    /// that no longer exists, and `notify_all` would walk the poisoned bucket;
    /// either wedges the child forever (`test_threading.test_reinit_tls_after_fork`
    /// forks from 16 threads — ~10% of children lost this race). Reinitialising
    /// the primitives in place sidesteps the global table entirely: a fresh
    /// `Condvar` has no registered waiters, and a fresh `Mutex` is unlocked, so
    /// neither touches a bucket on its fast path.
    ///
    /// SAFETY: `_at_fork_reinit` only runs from the `after_in_child` fork
    /// handlers, where this process has exactly one (the forking) thread, so
    /// nothing can race this in-place write. `ptr::write` deliberately skips
    /// dropping the old — possibly locked — primitives (dropping a locked
    /// `parking_lot` mutex is a no-op anyway, but the inherited parked state
    /// must not be touched).
    pub fn force_reset(&self) {
        unsafe {
            let p = std::ptr::from_ref(self).cast_mut();
            std::ptr::write(
                std::ptr::addr_of_mut!((*p).state),
                Mutex::new(LockState::default()),
            );
            std::ptr::write(std::ptr::addr_of_mut!((*p).cv), Condvar::new());
            std::ptr::write(std::ptr::addr_of_mut!((*p).turn), Condvar::new());
        }
    }
}

/// A real cross-thread reentrant mutex with CPython
/// `_thread.RLock` semantics. Multiple `acquire()`s from the
/// same OS thread succeed without blocking; release counts
/// down to zero before the lock actually becomes free.
#[derive(Debug)]
pub struct RealRLock {
    state: Mutex<RLockState>,
    cv: Condvar,
    turn: Condvar,
}

#[derive(Debug, Default)]
struct RLockState {
    owner: Option<u64>,
    depth: usize,
    turns: Turns,
}

impl Default for RealRLock {
    fn default() -> Self {
        Self::new()
    }
}

impl RealRLock {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(RLockState::default()),
            cv: Condvar::new(),
            turn: Condvar::new(),
        }
    }

    pub fn try_acquire(&self, owner: u64) -> bool {
        let mut state = self.state.lock();
        match state.owner {
            Some(o) if o == owner => {
                state.depth += 1;
                true
            }
            None if !state.turns.reserved => {
                state.owner = Some(owner);
                state.depth = 1;
                true
            }
            _ => false,
        }
    }

    pub fn acquire(&self, owner: u64) {
        let mut state = self.state.lock();
        if state.owner == Some(owner) {
            state.depth += 1;
            return;
        }
        state.turns.starving += 1;
        while state.owner.is_some() {
            self.turn.wait(&mut state);
        }
        state.turns.starving -= 1;
        state.turns.reserved = false;
        state.owner = Some(owner);
        state.depth = 1;
    }

    pub fn acquire_timeout(&self, owner: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock();
        if state.owner == Some(owner) {
            state.depth += 1;
            return true;
        }
        state.turns.starving += 1;
        while state.owner.is_some() {
            let now = Instant::now();
            let gone = now >= deadline
                || (self.turn.wait_for(&mut state, deadline - now).timed_out()
                    && state.owner.is_some());
            if gone {
                state.turns.starving -= 1;
                return false;
            }
        }
        state.turns.starving -= 1;
        state.turns.reserved = false;
        state.owner = Some(owner);
        state.depth = 1;
        true
    }

    /// [`RealLock::take_turn`], for an `owner` that doesn't have the lock.
    pub fn take_turn(&self, owner: u64, timeout: Option<Duration>) -> bool {
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut state = self.state.lock();
        state.turns.starving += 1;
        while state.owner.is_some() {
            let late = match deadline {
                None => {
                    self.turn.wait(&mut state);
                    false
                }
                Some(dl) => self.turn.wait_until(&mut state, dl).timed_out(),
            };
            if late {
                break;
            }
        }
        state.turns.starving -= 1;
        if state.owner.is_some() || !state.turns.reserved {
            return false;
        }
        state.turns.reserved = false;
        state.owner = Some(owner);
        state.depth = 1;
        true
    }

    /// Block until `owner` could take the lock (it is free, or already
    /// `owner`'s) without taking it, or until `timeout` runs out (see
    /// [`RealLock::wait_free`]).
    pub fn wait_free(&self, owner: u64, timeout: Option<Duration>) {
        let free = || {
            let state = self.state.try_lock()?;
            let free = state.owner.map_or(!state.turns.reserved, |o| o == owner);
            free.then_some(())
        };
        if watch_briefly(Watch::Lock, free).is_some() {
            return;
        }
        let deadline = timeout.map(|d| Instant::now() + d);
        let mut state = self.state.lock();
        while state.owner.is_some_and(|o| o != owner)
            || (state.owner.is_none() && state.turns.reserved)
        {
            match deadline {
                None => self.cv.wait(&mut state),
                Some(dl) => {
                    if self.cv.wait_until(&mut state, dl).timed_out() {
                        return;
                    }
                }
            }
        }
    }

    /// Release. Returns the resulting depth (0 means fully released).
    pub fn release(&self, owner: u64) -> Result<usize, &'static str> {
        let mut state = self.state.lock();
        match state.owner {
            Some(o) if o == owner => {
                state.depth -= 1;
                if state.depth == 0 {
                    state.owner = None;
                    let starving = state.turns.release();
                    drop(state);
                    let line = if starving { &self.turn } else { &self.cv };
                    line.notify_one();
                    Ok(0)
                } else {
                    Ok(state.depth)
                }
            }
            Some(_) => Err("cannot release foreign lock"),
            None => Err("cannot release un-acquired lock"),
        }
    }

    pub fn is_owned_by(&self, owner: u64) -> bool {
        self.state.lock().owner == Some(owner)
    }

    pub fn depth(&self) -> usize {
        self.state.lock().depth
    }

    /// `(owner thread id or 0, recursion depth)` in one snapshot — what
    /// 3.14's `RLock.__repr__` prints (`owner=… count=…`).
    pub fn owner_and_depth(&self) -> (u64, usize) {
        let state = self.state.lock();
        (state.owner.unwrap_or(0), state.depth)
    }

    /// Forcibly drop all ownership/recursion state, backing
    /// `_thread.RLock._at_fork_reinit()`. See [`RealLock::force_reset`] for the
    /// full rationale: `parking_lot` is not `fork`-safe, so we reinitialise the
    /// inner `Mutex`/`Condvar` in place (CPython's `pthread_mutex_init`) rather
    /// than locking/notifying the inherited — possibly poisoned — primitives.
    ///
    /// SAFETY: runs only on the lone surviving thread of a `fork(2)` child, so
    /// nothing can race this write; `ptr::write` skips dropping the old state.
    pub fn force_reset(&self) {
        unsafe {
            let p = std::ptr::from_ref(self).cast_mut();
            std::ptr::write(
                std::ptr::addr_of_mut!((*p).state),
                Mutex::new(RLockState::default()),
            );
            std::ptr::write(std::ptr::addr_of_mut!((*p).cv), Condvar::new());
            std::ptr::write(std::ptr::addr_of_mut!((*p).turn), Condvar::new());
        }
    }
}

/// A real cross-thread `threading.Event`. `set()` flips a
/// boolean; `clear()` flips it back; `wait(timeout=None)` blocks
/// until set or until the timeout expires. Backed by `Condvar`
/// so wakeups are immediate.
#[derive(Debug)]
pub struct RealEvent {
    state: Mutex<bool>,
    cv: Condvar,
}

impl Default for RealEvent {
    fn default() -> Self {
        Self::new()
    }
}

impl RealEvent {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    pub fn is_set(&self) -> bool {
        *self.state.lock()
    }

    pub fn set(&self) {
        let mut state = self.state.lock();
        *state = true;
        drop(state);
        self.cv.notify_all();
    }

    pub fn clear(&self) {
        *self.state.lock() = false;
    }

    /// Block until set. Always returns `true`.
    pub fn wait(&self) -> bool {
        let mut state = self.state.lock();
        while !*state {
            self.cv.wait(&mut state);
        }
        true
    }

    /// Block until set or until `timeout` elapses. Returns
    /// the flag's value at the time of return.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock();
        while !*state {
            let now = Instant::now();
            if now >= deadline {
                return *state;
            }
            self.cv.wait_for(&mut state, deadline - now);
        }
        *state
    }
}

/// Real `threading.Semaphore`. A counter that `acquire`
/// decrements (blocking when zero) and `release` increments.
#[derive(Debug)]
pub struct RealSemaphore {
    state: Mutex<usize>,
    cv: Condvar,
}

impl RealSemaphore {
    pub fn new(initial: usize) -> Self {
        Self {
            state: Mutex::new(initial),
            cv: Condvar::new(),
        }
    }

    pub fn try_acquire(&self) -> bool {
        let mut count = self.state.lock();
        if *count == 0 {
            false
        } else {
            *count -= 1;
            true
        }
    }

    pub fn acquire(&self) {
        let mut count = self.state.lock();
        while *count == 0 {
            self.cv.wait(&mut count);
        }
        *count -= 1;
    }

    pub fn acquire_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut count = self.state.lock();
        while *count == 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            self.cv.wait_for(&mut count, deadline - now);
        }
        *count -= 1;
        true
    }

    pub fn release(&self, n: usize) {
        let mut count = self.state.lock();
        *count = count.saturating_add(n);
        drop(count);
        self.cv.notify_all();
    }

    pub fn current(&self) -> usize {
        *self.state.lock()
    }
}

/// Real `threading.Condition`. A `Mutex` + `Condvar` pair.
/// `wait()` releases the mutex, blocks until notified, and
/// re-acquires; `notify`/`notify_all` wake one or all waiters.
#[derive(Debug)]
pub struct RealCondition {
    /// The protected boolean is just a tick counter — Python
    /// callers track their own predicate state, we just need
    /// somewhere for `wait()` to release-and-reacquire.
    state: Mutex<u64>,
    cv: Condvar,
}

impl Default for RealCondition {
    fn default() -> Self {
        Self::new()
    }
}

impl RealCondition {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    pub fn wait(&self) {
        let mut tick = self.state.lock();
        let start = *tick;
        while *tick == start {
            self.cv.wait(&mut tick);
        }
    }

    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut tick = self.state.lock();
        let start = *tick;
        while *tick == start {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let result = self.cv.wait_for(&mut tick, deadline - now);
            if result.timed_out() {
                return *tick != start;
            }
        }
        true
    }

    pub fn notify(&self, n: usize) {
        let mut tick = self.state.lock();
        *tick = tick.wrapping_add(1);
        drop(tick);
        for _ in 0..n {
            self.cv.notify_one();
        }
    }

    pub fn notify_all(&self) {
        let mut tick = self.state.lock();
        *tick = tick.wrapping_add(1);
        drop(tick);
        self.cv.notify_all();
    }
}

/// Real `threading.Barrier`. `wait()` blocks until `parties`
/// threads have called it, then releases all of them.
#[derive(Debug)]
pub struct RealBarrier {
    parties: usize,
    state: Mutex<BarrierState>,
    cv: Condvar,
}

#[derive(Debug)]
struct BarrierState {
    waiting: usize,
    generation: u64,
    broken: bool,
}

impl RealBarrier {
    pub fn new(parties: usize) -> Self {
        Self {
            parties: parties.max(1),
            state: Mutex::new(BarrierState {
                waiting: 0,
                generation: 0,
                broken: false,
            }),
            cv: Condvar::new(),
        }
    }

    /// Wait at the barrier. Returns `Some(index)` (0..parties)
    /// if released normally; `None` if the barrier was broken.
    pub fn wait(&self, timeout: Option<Duration>) -> Option<usize> {
        let mut state = self.state.lock();
        if state.broken {
            return None;
        }
        let my_gen = state.generation;
        state.waiting += 1;
        let my_index = state.waiting - 1;
        if state.waiting == self.parties {
            state.generation = state.generation.wrapping_add(1);
            state.waiting = 0;
            drop(state);
            self.cv.notify_all();
            return Some(my_index);
        }
        if let Some(t) = timeout {
            let deadline = Instant::now() + t;
            while state.generation == my_gen && !state.broken {
                let now = Instant::now();
                if now >= deadline {
                    state.broken = true;
                    drop(state);
                    self.cv.notify_all();
                    return None;
                }
                self.cv.wait_for(&mut state, deadline - now);
            }
        } else {
            while state.generation == my_gen && !state.broken {
                self.cv.wait(&mut state);
            }
        }
        if state.broken {
            None
        } else {
            Some(my_index)
        }
    }

    pub fn reset(&self) {
        let mut state = self.state.lock();
        state.waiting = 0;
        state.generation = state.generation.wrapping_add(1);
        state.broken = false;
        drop(state);
        self.cv.notify_all();
    }

    pub fn abort(&self) {
        let mut state = self.state.lock();
        state.broken = true;
        drop(state);
        self.cv.notify_all();
    }

    pub fn n_waiting(&self) -> usize {
        self.state.lock().waiting
    }

    pub fn parties(&self) -> usize {
        self.parties
    }

    pub fn broken(&self) -> bool {
        self.state.lock().broken
    }
}

/// A reentrant guard for the GIL. A re-entrant mutex is necessary
/// because the eval loop may call back into Rust functions that
/// themselves want to assert "the GIL is held"; using a non-
/// reentrant mutex would deadlock the second nested acquisition.
#[derive(Debug)]
pub struct GilLock(GilMutex);

impl Default for GilLock {
    fn default() -> Self {
        Self::new()
    }
}

impl GilLock {
    pub fn new() -> Self {
        Self(GilMutex::new(()))
    }

    pub fn lock(&self) -> GilMutexGuard<'_> {
        self.0.lock()
    }

    pub fn try_lock(&self) -> Option<GilMutexGuard<'_>> {
        self.0.try_lock()
    }

    /// Whether the calling thread holds the lock.
    pub fn is_owned_by_current_thread(&self) -> bool {
        self.0.is_owned_by_current_thread()
    }

    pub fn try_lock_for(&self, timeout: std::time::Duration) -> Option<GilMutexGuard<'_>> {
        self.0.try_lock_for(timeout)
    }
}

/// A typed Arc alias for the threading primitives. Each `Object`
/// variant that wraps one of these uses this alias so the
/// "this is a thread-shareable handle" contract is visible at
/// the type level.
pub type Shared<T> = Arc<T>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn copy_cells_are_compact() {
        assert_eq!(std::mem::size_of::<Cell<bool>>(), 1);
        assert_eq!(std::mem::size_of::<Cell<u64>>(), 8);
    }

    #[test]
    fn cached_hash_preserves_python_hash_boundaries() {
        assert_eq!(std::mem::size_of::<CachedHash>(), 8);
        let cache = CachedHash::new(None);
        assert_eq!(cache.get(), None);
        assert_eq!(cache.clone().get(), None);
        for (value, expected) in [
            (0, 0),
            (-1, -2),
            (-2, -2),
            (1, 1),
            (i64::MIN, i64::MIN),
            (i64::MAX, i64::MAX),
        ] {
            cache.store(value);
            assert_eq!(cache.get(), Some(expected));
            let cloned = cache.clone();
            cache.store(value.wrapping_add(1));
            assert_eq!(cloned.get(), Some(expected));
            assert_eq!(CachedHash::new(Some(value)).get(), Some(expected));
        }
    }

    #[test]
    fn cached_hash_publication_and_updates_do_not_tear() {
        let cache = CachedHash::new(None);
        let barrier = std::sync::Barrier::new(5);
        let values = [i64::MIN, i64::MAX, -1, 0x1234_5678_7654_3210];
        let expected = [i64::MIN, i64::MAX, -2, 0x1234_5678_7654_3210];
        thread::scope(|scope| {
            for value in values {
                let cache = &cache;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..10_000 {
                        cache.store(value);
                    }
                });
            }
            barrier.wait();
            let mut published = false;
            for _ in 0..10_000 {
                match cache.get() {
                    Some(value) => {
                        assert!(expected.contains(&value));
                        published = true;
                    }
                    None => assert!(!published),
                }
            }
        });
        assert!(expected.contains(&cache.get().expect("writers published a hash")));
    }

    #[test]
    fn copy_cell_publishes_prior_writes() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let ready = Cell::new(false);
        let value = AtomicUsize::new(0);
        thread::scope(|scope| {
            scope.spawn(|| {
                value.store(42, Ordering::Relaxed);
                ready.set(true);
            });
            while !ready.get() {
                thread::yield_now();
            }
            assert_eq!(value.load(Ordering::Relaxed), 42);
        });
    }

    #[test]
    fn copy_cell_replacements_do_not_tear() {
        let cell = Cell::new(0_u64);
        let barrier = std::sync::Barrier::new(5);
        thread::scope(|scope| {
            for writer in 1_u64..=4 {
                let cell = &cell;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for _ in 0..10_000 {
                        let previous = cell.replace(writer << 32 | writer);
                        assert_eq!(previous >> 32, previous & 0xffff_ffff);
                    }
                });
            }
            barrier.wait();
            for _ in 0..10_000 {
                let observed = cell.get();
                assert_eq!(observed >> 32, observed & 0xffff_ffff);
            }
        });
    }

    // ----- GilCell tests (RFC 0025) -----

    #[test]
    fn gilcell_borrow_returns_inner() {
        let c = GilCell::new(42);
        assert_eq!(*c.borrow(), 42);
    }

    #[test]
    fn gilcell_borrow_mut_mutates() {
        let c = GilCell::new(1);
        *c.borrow_mut() = 7;
        assert_eq!(*c.borrow(), 7);
    }

    #[test]
    fn gilcell_multi_shared_borrows() {
        let c = GilCell::new(String::from("hello"));
        let a = c.borrow();
        let b = c.borrow();
        assert_eq!(&*a, &*b);
    }

    #[test]
    fn gilcell_mut_borrow_blocks_shared() {
        let c = GilCell::new(0_i32);
        let _m = c.borrow_mut();
        assert!(c.try_borrow().is_err());
    }

    #[test]
    fn gilcell_shared_borrow_blocks_mut() {
        let c = GilCell::new(0_i32);
        let _r = c.borrow();
        assert!(c.try_borrow_mut().is_err());
    }

    #[test]
    fn gilcell_release_re_enables() {
        let c = GilCell::new(0_i32);
        {
            let mut m = c.borrow_mut();
            *m = 9;
        }
        assert_eq!(c.get(), 9);
    }

    #[test]
    fn a_watched_cell_tells_of_the_first_write() {
        // (Another test may set the flag meanwhile, but none clears it.)
        let c = GilCell::new(vec![1]);
        if !c.watch() {
            return;
        }
        {
            let (a, b) = (c.borrow(), c.borrow());
            assert_eq!((a.len(), b.len()), (1, 1));
            assert!(c.is_watched() && c.try_borrow_mut().is_err());
        }
        // SAFETY: nothing borrows it meanwhile.
        assert_eq!(unsafe { c.peek() }.map(Vec::len), Some(1));
        assert!(c.is_watched());
        c.borrow_mut().push(2);
        assert!(watched_written() && !c.is_watched());
        assert!(c.watch());
        // SAFETY: as above.
        unsafe { c.peek_mut() }.expect("borrowed by nobody").push(3);
        assert!(!c.is_watched());
        assert_eq!(c.borrow().len(), 3);
        let held = c.borrow_mut();
        assert!(!c.watch() && !c.is_watched());
        drop(held);
    }

    #[test]
    fn a_value_that_is_away_is_asked_for() {
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn one(_: usize) {
            ASKED.fetch_add(1, Ordering::Relaxed);
        }
        register_away(one, || ());
        let asked = || ASKED.swap(0, Ordering::Relaxed);
        let c = GilCell::new(vec![1]);
        assert!(!c.send_away() && !c.is_away());
        if !c.watch() {
            // (Another test has shared the cells.)
            return;
        }
        {
            let _held = c.borrow();
            assert!(!c.send_away());
        }
        for read in [true, false] {
            assert!(c.send_away() && c.send_away() && c.is_away() && c.is_watched());
            assert_eq!(asked(), 0);
            // SAFETY: nothing else has the cell.
            assert_eq!(unsafe { c.peek_as_it_is() }, Some(&vec![1]));
            assert!(c.is_away());
            if read {
                assert_eq!(*c.borrow(), [1]);
                assert!(c.is_watched());
            } else {
                *c.borrow_mut() = vec![1];
                assert!(!c.is_watched() && c.watch());
            }
            assert_eq!(asked(), 1);
        }
        assert!(c.send_away());
        // SAFETY: as above.
        assert!(unsafe { c.peek() }.is_some() && asked() == 1 && !c.is_away());
        assert!(c.send_away());
        // SAFETY: as above.
        assert!(unsafe { c.peek_mut() }.is_some() && asked() == 1 && !c.is_watched());
        assert!(c.watch() && c.send_away() && c.end_away() && !c.end_away());
        assert!(c.send_away() && c.unwatch() && !c.is_watched() && asked() == 0);
    }

    #[test]
    fn gilcell_replace_returns_old() {
        let c = GilCell::new(1);
        let old = c.replace(2);
        assert_eq!(old, 1);
        assert_eq!(c.get(), 2);
    }

    #[test]
    fn gilcell_take_resets_to_default() {
        let c: GilCell<Vec<i32>> = GilCell::new(vec![1, 2, 3]);
        let v = c.take();
        assert_eq!(v, vec![1, 2, 3]);
        assert!(c.borrow().is_empty());
    }

    #[test]
    fn gilcell_swap_exchanges() {
        let a = GilCell::new(1);
        let b = GilCell::new(2);
        a.swap(&b);
        assert_eq!(a.get(), 2);
        assert_eq!(b.get(), 1);
    }

    #[test]
    fn gilcell_is_send_sync() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}
        assert_send::<GilCell<i32>>();
        assert_sync::<GilCell<i32>>();
        assert_send::<Rc<GilCell<String>>>();
        assert_sync::<Rc<GilCell<String>>>();
    }

    #[test]
    fn gilcell_cross_thread_mutation() {
        // The classic "list captured by worker mutates parent's
        // view" assertion that RFC 0025 promises.
        let shared = Rc::new(GilCell::new(Vec::<i32>::new()));
        let s2 = Rc::clone(&shared);
        let handle = thread::spawn(move || {
            for i in 0..5 {
                s2.borrow_mut().push(i);
            }
        });
        handle.join().unwrap();
        assert_eq!(*shared.borrow(), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn gilcell_contended_borrows_publish_consistent_state() {
        // Eight raw threads and no GIL: the contract is that threads
        // which touch cells without holding the GIL announce themselves
        // first (see `biased_here`). This is the cross-thread primitive's
        // stress test, so it exercises the locked path on purpose. (The
        // bias alone is revoked: these threads share nothing with any
        // `peek` reader in the process.)
        revoke_bias_for_test();
        let shared = Rc::new(GilCell::new((0_u64, 0_u64)));
        let start = Arc::new(std::sync::Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let shared = shared.clone();
                let start = start.clone();
                thread::spawn(move || {
                    start.wait();
                    for _ in 0..2_000 {
                        {
                            let a = shared.borrow();
                            let b = shared.borrow();
                            assert_eq!(a.0, b.1);
                            assert!(shared.try_borrow_mut().is_err());
                        }
                        let mut pair = shared.borrow_mut();
                        assert!(shared.try_borrow().is_err());
                        assert!(shared.try_borrow_mut().is_err());
                        pair.0 += 1;
                        pair.1 += 1;
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(*shared.borrow(), (16_000, 16_000));
    }

    #[test]
    fn gilcell_clone_deep_copies() {
        let a = GilCell::new(vec![1, 2, 3]);
        let b = a.clone();
        b.borrow_mut().push(4);
        assert_eq!(*a.borrow(), vec![1, 2, 3]);
        assert_eq!(*b.borrow(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn gilcell_reentrant_shared_borrow_on_same_thread() {
        let c = GilCell::new(7_i32);
        let a = c.borrow();
        let b = c.borrow();
        assert_eq!(*a, 7);
        assert_eq!(*b, 7);
    }

    #[test]
    #[should_panic(expected = "GilCell::borrow_mut")]
    fn gilcell_nested_borrow_mut_panics() {
        let c = GilCell::new(0_i32);
        let _a = c.borrow_mut();
        let _b = c.borrow_mut();
    }

    // ----- RealLock / RealRLock / RealEvent / RealSemaphore /
    // RealBarrier tests (RFC 0024) -----

    #[test]
    fn lock_basic_acquire_release() {
        let l = RealLock::new();
        assert!(!l.is_locked());
        assert!(l.try_acquire(1));
        assert!(l.is_locked());
        assert!(!l.try_acquire(2));
        l.release().unwrap();
        assert!(!l.is_locked());
    }

    #[test]
    fn rlock_reentrant() {
        let l = RealRLock::new();
        assert!(l.try_acquire(1));
        assert!(l.try_acquire(1));
        assert_eq!(l.depth(), 2);
        assert_eq!(l.release(1).unwrap(), 1);
        assert_eq!(l.release(1).unwrap(), 0);
    }

    #[test]
    fn event_signal_across_threads() {
        let e = Arc::new(RealEvent::new());
        let e2 = Arc::clone(&e);
        let handle = thread::spawn(move || e2.wait());
        thread::sleep(Duration::from_millis(20));
        e.set();
        assert!(handle.join().unwrap());
    }

    #[test]
    fn semaphore_blocks_at_zero() {
        let s = RealSemaphore::new(2);
        assert!(s.try_acquire());
        assert!(s.try_acquire());
        assert!(!s.try_acquire());
        s.release(1);
        assert!(s.try_acquire());
    }

    #[test]
    fn barrier_releases_all_parties() {
        let b = Arc::new(RealBarrier::new(3));
        let mut handles = Vec::new();
        for _ in 0..3 {
            let b2 = Arc::clone(&b);
            handles.push(thread::spawn(move || b2.wait(None)));
        }
        for h in handles {
            assert!(h.join().unwrap().is_some());
        }
    }
}
