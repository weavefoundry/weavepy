//! The process allocator: mimalloc, entered through its plain allocation
//! functions whenever they already satisfy the requested alignment.
//!
//! Every mimalloc block is at least word aligned, and every block of 16
//! bytes or more is 16-byte aligned (`MI_MAX_ALIGN_SIZE`), so a layout
//! aligned to that much needs no aligned entry point. The aligned entry points
//! take their fast path only when the size class's free list happens to
//! offer a suitably aligned block, and otherwise fall to a generic path
//! that may over-allocate. Rust asks for alignment on every allocation,
//! so going through them would put every allocation on that path.

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::{c_int, c_long, c_void};

use libmimalloc_sys::{
    mi_free, mi_malloc, mi_malloc_aligned, mi_realloc, mi_realloc_aligned, mi_zalloc,
    mi_zalloc_aligned,
};

/// The largest alignment every mimalloc block already has.
const WORD_ALIGN: usize = std::mem::size_of::<usize>();

/// mimalloc's `MI_MAX_ALIGN_SIZE`: the alignment of every block at least
/// this large.
const MAX_ALIGN: usize = 16;

/// Whether the plain entry points already satisfy `align` for `size`.
#[inline(always)]
fn plain(size: usize, align: usize) -> bool {
    align <= WORD_ALIGN || (align <= MAX_ALIGN && size >= align)
}

/// mimalloc as the global allocator (see the module docs).
pub(crate) struct Mimalloc;

// SAFETY: every block comes from mimalloc with at least the layout's
// alignment (word-aligned blocks, or the aligned entry points for larger
// alignments), and every block is released or resized through mimalloc.
unsafe impl GlobalAlloc for Mimalloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        #[cfg(target_vendor = "apple")]
        if layout.size() > large::MIN {
            // SAFETY: the caller's contract.
            return unsafe { large::alloc(layout, false) };
        }
        // SAFETY: plain FFI allocation calls.
        unsafe { mi_alloc(layout) }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        #[cfg(target_vendor = "apple")]
        if layout.size() > large::MIN {
            // SAFETY: the caller's contract.
            return unsafe { large::alloc(layout, true) };
        }
        // SAFETY: plain FFI allocation calls.
        unsafe { mi_alloc_zeroed(layout) }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        #[cfg(target_vendor = "apple")]
        if layout.size() > large::MIN {
            // SAFETY: the caller's contract.
            return unsafe { large::free(ptr) };
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = layout;
        // SAFETY: `ptr` came from this allocator (the caller's contract).
        unsafe { mi_free(ptr.cast::<c_void>()) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        #[cfg(unix)]
        if new_size > AHEAD_MIN && layout.align() <= MAX_ALIGN {
            if new_size > layout.size() {
                // SAFETY: the caller's contract.
                return unsafe { self.grow_large(ptr, layout, new_size) };
            }
            // (mimalloc compares with the whole block, which may have room
            // ahead, and would copy.)
            if new_size >= layout.size() / 2 {
                return ptr;
            }
        }
        // SAFETY: `ptr` came from this allocator with `layout`.
        let p: *mut u8 = unsafe {
            if plain(new_size, layout.align()) {
                mi_realloc(ptr.cast::<c_void>(), new_size).cast()
            } else {
                mi_realloc_aligned(ptr.cast::<c_void>(), new_size, layout.align()).cast()
            }
        };
        p
    }
}

/// The size past which a block that grows is given room to grow further
/// (see [`Mimalloc::grow_large`]).
#[cfg(unix)]
const AHEAD_MIN: usize = 2 << 20;

#[cfg(unix)]
impl Mimalloc {
    /// [`GlobalAlloc::realloc`] of a block that grows to `new_size`, which
    /// is past [`AHEAD_MIN`]: in place where the block has the room, else in
    /// a new block of four times the size (for a big one, at most 256 MB
    /// more). Pages that are never touched take no memory, and a list, a
    /// dictionary's entries, or a buffer that grows by doubling otherwise
    /// copies all it holds each time, to memory that the system hands out
    /// page by page: a dictionary of three million ints spent a third of its
    /// time on that. (Not on Windows, where memory counts as used once it's
    /// set aside.)
    ///
    /// # Safety
    ///
    /// As [`GlobalAlloc::realloc`]'s.
    #[cold]
    #[inline(never)]
    unsafe fn grow_large(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // On macOS, blocks up to this size are kept when they're freed (see
        // `large`): all growing ones have this size there, so that the next
        // takes the last one's memory.
        const KEPT: usize = 32 << 20;
        // SAFETY: `ptr` is a live block of this allocator.
        if unsafe { mi_usable_size(ptr.cast::<c_void>().cast_const()) } >= new_size {
            return ptr;
        }
        let ahead = if new_size <= KEPT {
            if cfg!(target_vendor = "apple") {
                KEPT
            } else {
                (new_size * 4).min(KEPT)
            }
        } else {
            new_size.saturating_add((new_size.saturating_mul(3)).min(256 << 20))
        };
        // SAFETY: a fresh block of at least `new_size` bytes (the larger
        // request is given up where the system refuses it), which takes the
        // old one's contents.
        unsafe {
            let with = |size| Layout::from_size_align_unchecked(size, layout.align());
            let mut p = self.alloc(with(ahead));
            if p.is_null() {
                p = self.alloc(with(new_size));
                if p.is_null() {
                    return p;
                }
            }
            std::ptr::copy_nonoverlapping(ptr, p, layout.size());
            self.dealloc(ptr, layout);
            p
        }
    }
}

/// A block for `layout` from mimalloc's plain or aligned entry point.
///
/// # Safety
///
/// As [`GlobalAlloc::alloc`]'s.
#[inline(always)]
unsafe fn mi_alloc(layout: Layout) -> *mut u8 {
    // SAFETY: plain FFI allocation calls.
    unsafe {
        if plain(layout.size(), layout.align()) {
            mi_malloc(layout.size()).cast()
        } else {
            mi_malloc_aligned(layout.size(), layout.align()).cast()
        }
    }
}

/// [`mi_alloc`], zeroed.
///
/// # Safety
///
/// As [`GlobalAlloc::alloc_zeroed`]'s.
#[inline(always)]
unsafe fn mi_alloc_zeroed(layout: Layout) -> *mut u8 {
    // SAFETY: as in `mi_alloc`.
    unsafe {
        if plain(layout.size(), layout.align()) {
            mi_zalloc(layout.size()).cast()
        } else {
            mi_zalloc_aligned(layout.size(), layout.align()).cast()
        }
    }
}

/// Freed blocks too large for mimalloc's arenas, kept a while for reuse.
///
/// mimalloc maps a block over [`ARENA_MAX_OBJECT_KIB`] from the OS and
/// unmaps it when it's freed, so a program that builds and drops such a
/// buffer over and over (`b"x" * 4_000_000`, a whole-file read, `[0] *
/// 1_000_000`) faulted every page of it in again each time: five to eight
/// times CPython's time, whose allocator keeps freed large blocks for
/// reuse as this does. A few blocks stay, each taken by an allocation of
/// about its size, and [`trim`] frees any idle past the purge delay, so
/// a block nothing reuses leaves the resident set soon after.
#[cfg(target_vendor = "apple")]
mod large {
    use super::{mi_free, mi_usable_size};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Blocks above this many bytes are mapped from the OS.
    pub(super) const MIN: usize = super::ARENA_MAX_OBJECT_KIB as usize * 1024;
    /// The largest block kept, and the most kept in all.
    const MAX: usize = 32 << 20;
    const TOTAL: usize = 64 << 20;
    const SLOTS: usize = 4;

    struct Cache {
        /// (block, usable size, when it was kept in microseconds).
        slots: [(usize, usize, u64); SLOTS],
    }

    static LOCK: AtomicBool = AtomicBool::new(false);
    static mut CACHE: Cache = Cache {
        slots: [(0, 0, 0); SLOTS],
    };

    /// The cache under its spin lock (held for a few instructions).
    fn with<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
        while LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        // SAFETY: the lock gives exclusive access.
        let r = f(unsafe { &mut *std::ptr::addr_of_mut!(CACHE) });
        LOCK.store(false, Ordering::Release);
        r
    }

    /// Microseconds on a monotonic clock that doesn't allocate.
    fn now() -> u64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: a plain clock read into a local.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) };
        ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000
    }

    /// [`super::Mimalloc`]'s allocation of more than [`MIN`] bytes: a kept
    /// block of about the size (zeroed if asked), else mimalloc's. Out of
    /// line, so the small allocations' path stays a compare and a jump.
    ///
    /// # Safety
    ///
    /// As [`std::alloc::GlobalAlloc::alloc`]'s.
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn alloc(layout: std::alloc::Layout, zeroed: bool) -> *mut u8 {
        if layout.align() <= super::MAX_ALIGN {
            if let Some(p) = take(layout.size()) {
                if zeroed {
                    // (Zeroing resident pages costs a fraction of faulting
                    // in fresh ones.)
                    // SAFETY: the block holds at least `layout.size()` bytes.
                    unsafe { std::ptr::write_bytes(p, 0, layout.size()) };
                }
                return p;
            }
        }
        // SAFETY: the caller's contract.
        unsafe {
            if zeroed {
                super::mi_alloc_zeroed(layout)
            } else {
                super::mi_alloc(layout)
            }
        }
    }

    /// [`super::Mimalloc`]'s release of a block of more than [`MIN`] bytes:
    /// kept if there's room, else freed.
    ///
    /// # Safety
    ///
    /// `ptr` is a live block of this allocator.
    #[cold]
    #[inline(never)]
    pub(super) unsafe fn free(ptr: *mut u8) {
        if !keep(ptr) {
            // SAFETY: the caller's contract.
            unsafe { mi_free(ptr.cast::<c_void>()) };
        }
    }

    /// A kept block of at least `size` bytes, and not much more.
    fn take(size: usize) -> Option<*mut u8> {
        if size > MAX {
            return None;
        }
        with(|c| {
            let i = c.slots.iter().position(|&(p, usable, _)| {
                p != 0 && usable >= size && usable - size <= size / 4
            })?;
            let p = c.slots[i].0;
            c.slots[i] = (0, 0, 0);
            Some(p as *mut u8)
        })
    }

    /// Keep the freed block `ptr` if there's room: `false` to free it.
    fn keep(ptr: *mut u8) -> bool {
        // SAFETY: `ptr` is a live mimalloc block being freed.
        let usable = unsafe { mi_usable_size(ptr.cast::<c_void>().cast_const()) };
        if usable > MAX {
            return false;
        }
        let at = now();
        with(|c| {
            let held: usize = c.slots.iter().map(|s| s.1).sum();
            match c.slots.iter().position(|&(p, _, _)| p == 0) {
                Some(i) if held + usable <= TOTAL => {
                    c.slots[i] = (ptr as usize, usable, at);
                    true
                }
                _ => false,
            }
        })
    }

    /// Free the kept blocks idle for longer than `idle_micros`.
    pub(super) fn trim(idle_micros: u64) {
        let at = now();
        let mut old = [0usize; SLOTS];
        with(|c| {
            for (slot, out) in c.slots.iter_mut().zip(old.iter_mut()) {
                if slot.0 != 0 && at.saturating_sub(slot.2) > idle_micros {
                    *out = slot.0;
                    *slot = (0, 0, 0);
                }
            }
        });
        for p in old.into_iter().filter(|&p| p != 0) {
            // SAFETY: a block this cache owned.
            unsafe { mi_free(p as *mut c_void) };
        }
    }
}

/// Free the large blocks kept for reuse that have sat idle past the purge
/// delay (see [`large`]): from the runtime's memory ticks.
pub(crate) fn trim_large_blocks() {
    #[cfg(target_vendor = "apple")]
    large::trim(
        if PURGE_DELAY_OURS.load(std::sync::atomic::Ordering::Relaxed) {
            PURGE_DELAY_MS as u64 * 1000
        } else {
            LARGE_PURGE_DELAY_MS as u64 * 1000
        },
    );
}

extern "C" {
    fn mi_option_set(option: c_int, value: c_long);
    #[cfg(unix)]
    fn mi_usable_size(p: *const c_void) -> usize;
    fn mi_collect(force: bool);
    #[cfg(unix)]
    #[allow(clippy::too_many_arguments)]
    fn mi_manage_memory(
        start: *mut c_void,
        size: libc::size_t,
        is_committed: bool,
        is_pinned: bool,
        is_zero: bool,
        numa_node: c_int,
        exclusive: bool,
        commit_fun: Option<CommitFn>,
        commit_fun_arg: *mut c_void,
        arena_id: *mut *mut c_void,
    ) -> bool;
}

/// mimalloc 3's `mi_option_purge_delay` (its position in `mi_option_t`).
#[cfg(target_vendor = "apple")]
const MI_OPTION_PURGE_DELAY: c_int = 15;

/// How long a free range of an arena stays resident on macOS, in
/// milliseconds, unless the environment sets `MIMALLOC_PURGE_DELAY`.
///
/// mimalloc's default of a second is about a whole run of a short program, so
/// a heap that repeatedly grows and shrinks (`async_tree`, `float_points`)
/// peaks as if it never freed anything: it re-used ranges less readily than it
/// took fresh ones.
#[cfg(target_vendor = "apple")]
const PURGE_DELAY_MS: c_long = 50;

/// The resident set size past which a free range of an arena stays resident
/// for [`LARGE_PURGE_DELAY_MS`] instead (see [`note_resident`]).
#[cfg(target_vendor = "apple")]
const LARGE_HEAP: usize = 32 << 20;

/// How long a free range stays resident once the process is large: a
/// program that builds and drops tens of megabytes at a time takes longer
/// than [`PURGE_DELAY_MS`] over each round, so every round's memory was
/// purged and faulted back in, page by page, for the next (`async_tree`: a
/// third more page faults, and 7% more cycles). The few megabytes a short
/// delay saves are a small part of such a process.
#[cfg(target_vendor = "apple")]
const LARGE_PURGE_DELAY_MS: c_long = 500;

/// Whether [`configure`] set the purge delay (the environment didn't).
#[cfg(target_vendor = "apple")]
static PURGE_DELAY_OURS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The process's resident set is `resident` bytes, `files` of them backed
/// by files, `at` microseconds into its life and after `imports` import
/// events (a JIT compile counts as one). On macOS, past [`LARGE_HEAP`], the arenas keep their free ranges
/// resident longer from here on; on Linux, a heap that is large or growing
/// fast takes huge pages from here on (see [`lean_verdict`]).
pub(crate) fn note_resident(resident: usize, files: usize, at: u64, imports: usize) {
    #[cfg(target_vendor = "apple")]
    if resident >= LARGE_HEAP && PURGE_DELAY_OURS.swap(false, std::sync::atomic::Ordering::Relaxed)
    {
        // SAFETY: only stores the value.
        unsafe { mi_option_set(MI_OPTION_PURGE_DELAY, LARGE_PURGE_DELAY_MS) };
    }
    #[cfg(target_os = "linux")]
    lean_look(resident.saturating_sub(files), at, imports);
    let _ = (resident, files, at, imports);
}

/// mimalloc 3's `mi_option_arena_reserve` (its position in `mi_option_t`).
const MI_OPTION_ARENA_RESERVE: c_int = 23;

/// mimalloc 3's `mi_option_page_full_retain` (its position in
/// `mi_option_t`).
const MI_OPTION_PAGE_FULL_RETAIN: c_int = 36;

/// How many full pages of a small size class stay in that class's queue of
/// pages to allocate from, unless the environment sets
/// `MIMALLOC_PAGE_FULL_RETAIN`.
///
/// mimalloc keeps a page that empties only when it's the only page in its
/// queue; otherwise it frees it. With its default of two full pages kept in
/// the queue, the page a burst of short-lived objects spills into is never
/// alone there: each time the burst's objects die it's freed, and the next
/// burst sets up a fresh one, over and over. Whether a workload's bursts
/// cross a page boundary depends on where its long-lived objects happen to
/// sit, so the cost came and went with the environment's size: `nqueens`
/// set up 127,000 pages instead of 141 at one environment size in about
/// twenty on macOS, and every warm iteration took 160 ms instead of 95.
/// Full pages moved out of the queue leave the emptied page alone in it,
/// kept for the next burst.
const PAGE_FULL_RETAIN: c_long = 0;

/// The size of each arena mimalloc reserves, in KiB, unless the
/// environment sets `MIMALLOC_ARENA_RESERVE`.
///
/// mimalloc's default reserves one 1 GiB arena, and in an arena that
/// large the pages it hands out after a burst of frees are often fresh
/// ones rather than the ones just freed, which stay resident: a program
/// that repeatedly builds and drops a large structure peaked about 9 MB
/// higher (the generator tree benchmark, 46 MB against 37 MB). Arenas of
/// 64 MiB keep reuse tight. (Later arenas still grow geometrically, so a
/// large heap doesn't need many.)
const ARENA_RESERVE_KIB: c_long = 64 * 1024;

/// mimalloc 3's `mi_option_arena_max_object_size` (its position in
/// `mi_option_t`).
#[cfg(not(target_os = "linux"))]
const MI_OPTION_ARENA_MAX_OBJECT_SIZE: c_int = 45;

/// The largest page or object mimalloc places in its arenas, in KiB,
/// unless the environment sets `MIMALLOC_ARENA_MAX_OBJECT_SIZE`: larger
/// ones (the 4 MiB pages that hold blocks of 84 to 512 KiB, and objects
/// over 2 MiB) are mapped from the OS and unmapped when freed.
///
/// An arena places a 4 MiB page only in a fully free, aligned 4 MiB range.
/// Once small pages are scattered through the arena, freed ranges rarely
/// qualify, so each new such page (a compile's register-allocator tables,
/// a growing list's buffer) took never-touched space while the ranges
/// freed before stayed resident: a program that rebuilds a large list of
/// objects (`float_points`) peaked at 59 MB against a 30 MB heap. Mapped
/// from the OS, a freed page leaves the resident set at once: peak RSS
/// fell about 2.7% over the workload suite (`float_points` 20%, `go` 6%), though
/// `async_tree`, which keeps many such pages partly used, rose 10%.
///
/// Not on Linux: there mimalloc's arenas are backed by transparent huge
/// pages (`madvise` mode, the distributions' default), but memory mapped
/// for one object isn't, so a large buffer faults in 4 KiB at a time: a
/// program growing and dropping large deques took eight times the page
/// faults and ran 6% to 25% slower (the bench gate's `deque_ops`).
#[cfg(not(target_os = "linux"))]
const ARENA_MAX_OBJECT_KIB: c_long = 2 * 1024;

/// The size of the first arena on Linux (see [`reserve_lean_arena`]): four
/// of mimalloc's 32 MiB chunks, as it keeps its small, medium and large
/// pages in chunks of their own.
#[cfg(target_os = "linux")]
const LEAN_ARENA: libc::size_t = 128 << 20;

/// The start of the first arena on Linux that never takes huge pages: about
/// what the small objects of a small program come to.
#[cfg(target_os = "linux")]
const LEAN_ARENA_SMALL: libc::size_t = 16 << 20;

/// The anonymous resident memory at which the rest of the first arena on
/// Linux takes huge pages (see [`lean_verdict`]). A program that gets there
/// slowly has many kinds of objects, few of each, in as many places: with
/// this at 16 MiB, pytest over 400 tests peaked at 111 MB, not 85, and was
/// 2% faster.
#[cfg(any(target_os = "linux", test))]
const LEAN_HEAP: usize = 48 << 20;

/// Growth that counts as fast for [`lean_verdict`]: this much anonymous
/// resident memory, at no less than this much every [`LEAN_WINDOW`]
/// microseconds, with no import or JIT compile in between.
#[cfg(any(target_os = "linux", test))]
const LEAN_BURST: usize = 2 << 20;
#[cfg(any(target_os = "linux", test))]
const LEAN_WINDOW: u64 = 6_000;

/// The first arena on Linux while it is without huge pages: its start (zero
/// once it has them, or if there is none) and its size.
#[cfg(target_os = "linux")]
static LEAN_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(target_os = "linux")]
static LEAN_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Where [`lean_look`] measures growth from: when (in microseconds), at
/// what anonymous resident size, and after how many import events.
#[cfg(target_os = "linux")]
static LEAN_FROM: [std::sync::atomic::AtomicU64; 3] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(u64::MAX),
];

/// Give mimalloc a first arena on Linux that starts without transparent huge
/// pages, unless the environment sets `MIMALLOC_ALLOW_THP`.
///
/// mimalloc advises huge pages for its arenas, and the kernel then backs
/// the first touch of each aligned 2 MiB range with a whole page, though
/// the heap uses a fraction of it. Without them a small program's peak
/// halves (`deltablue` 62 to 33 MB, `str_methods` 50 to 25 MB, `startup` 30
/// to 20 MB) at the same speed. Large heaps do gain from huge pages (a
/// program growing large deques ran 11% slower without them, with ten
/// times the page faults), and they get them: once the heap is large or
/// growing fast (see [`lean_verdict`]) the arena past its first
/// [`LEAN_ARENA_SMALL`] bytes is advised for them, and the arenas mimalloc
/// reserves once this one is full have its usual advice.
///
/// The arena is lean by what the process holds, and not only by address:
/// mimalloc gives every size class of blocks from 84 to 512 KiB a 4 MiB
/// page of its own, at an aligned and wholly free range, so the ten such
/// blocks a short library program allocates (the files it imports, a
/// cache's table) each landed past the small objects, in memory with huge
/// pages: 12 MB resident for 1.4 MB of data, most of it freed again. (The
/// JIT worker used to purge every free range after each compile, which
/// broke those huge pages up as a side effect; see
/// [`collect_thread_heap`].)
///
/// `madvise` applies to this mapping alone, where `prctl`'s
/// `PR_SET_THP_DISABLE`, which is how mimalloc's `allow_thp` option turns
/// them off, would be inherited by every child process.
#[cfg(target_os = "linux")]
fn reserve_lean_arena() {
    // (One slice more, as mimalloc aligns the start to its 64 KiB slices.)
    let size = LEAN_ARENA + (64 << 10);
    // SAFETY: an anonymous mapping of our own, handed over to mimalloc for
    // the rest of the process; `getenv` with a NUL-terminated name.
    unsafe {
        if !libc::getenv(c"MIMALLOC_ALLOW_THP".as_ptr()).is_null() {
            return;
        }
        let start = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
            -1,
            0,
        );
        if start == libc::MAP_FAILED {
            return;
        }
        libc::madvise(start, size, libc::MADV_NOHUGEPAGE);
        if manage_first_arena(start, size) {
            LEAN_LEN.store(size, std::sync::atomic::Ordering::Relaxed);
            LEAN_AT.store(start as usize, std::sync::atomic::Ordering::Release);
        } else {
            libc::munmap(start, size);
        }
    }
}

/// One look at the process for [`lean_look`]: when (microseconds into its
/// life), its anonymous resident memory, and its count of import events.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LeanPoint {
    at: u64,
    anon: usize,
    imports: u64,
}

/// What [`lean_look`] does after a look.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeanVerdict {
    /// The heap is one huge pages pay for.
    HugePages,
    /// Measure growth from this look on.
    Restart,
    /// Keep measuring from where growth is measured from.
    Wait,
}

/// Whether the heap at `now`, with growth measured from `from`, is one huge
/// pages pay for: it has reached [`LEAN_HEAP`], or has grown by
/// [`LEAN_BURST`] at [`LEAN_BURST`] a [`LEAN_WINDOW`] or faster with no
/// import or JIT compile in between.
///
/// A program building a large structure takes a page fault for every 4 KiB
/// of it without them, and such a heap is dense, so a huge page wastes
/// little. A small program's heap is sparse and grows slowly (a megabyte
/// every ten milliseconds while its code warms up, where the bench gate's
/// `float_math` and `deque_ops` grow five times as fast), except through
/// its imports, which every program runs and which are not counted, and
/// its JIT compiles, which are not counted either. A compile's working
/// memory comes and goes in a burst, on the JIT's worker thread (whose
/// heap pages are its own) as often as not: `deltablue`'s first compiles
/// read as fast growth in two runs of three, and the huge pages they then
/// got took its peak from 29 to 36 MB.
#[cfg(any(target_os = "linux", test))]
fn lean_verdict(from: LeanPoint, now: LeanPoint) -> LeanVerdict {
    if now.anon >= LEAN_HEAP {
        return LeanVerdict::HugePages;
    }
    if from.imports != now.imports || now.anon < from.anon || now.at < from.at {
        return LeanVerdict::Restart;
    }
    let (grown, since) = (now.anon - from.anon, now.at - from.at);
    // (The rate as a product, so a look long after the last one counts for
    // what it averaged.)
    if grown >= LEAN_BURST
        && grown as u128 * u128::from(LEAN_WINDOW) >= LEAN_BURST as u128 * u128::from(since)
    {
        LeanVerdict::HugePages
    } else if since > LEAN_WINDOW {
        LeanVerdict::Restart
    } else {
        LeanVerdict::Wait
    }
}

/// Advise huge pages for the first arena on Linux, past its first
/// [`LEAN_ARENA_SMALL`] bytes, once [`lean_verdict`] says the heap is one
/// they pay for: `anon` is the process's anonymous resident memory, `at`
/// microseconds into its life and after `imports` import events.
#[cfg(target_os = "linux")]
fn lean_look(anon: usize, at: u64, imports: usize) {
    use std::sync::atomic::Ordering::{AcqRel, Relaxed};
    if LEAN_AT.load(Relaxed) == 0 {
        return;
    }
    let from = LeanPoint {
        at: LEAN_FROM[0].load(Relaxed),
        anon: LEAN_FROM[1].load(Relaxed) as usize,
        imports: LEAN_FROM[2].load(Relaxed),
    };
    let now = LeanPoint {
        at,
        anon,
        imports: imports as u64,
    };
    match lean_verdict(from, now) {
        LeanVerdict::Wait => {}
        LeanVerdict::Restart => {
            LEAN_FROM[0].store(now.at, Relaxed);
            LEAN_FROM[1].store(now.anon as u64, Relaxed);
            LEAN_FROM[2].store(now.imports, Relaxed);
        }
        LeanVerdict::HugePages => {
            let start = LEAN_AT.swap(0, AcqRel);
            let len = LEAN_LEN.load(Relaxed);
            if start != 0 && len > LEAN_ARENA_SMALL {
                // SAFETY: advice on part of the mapping `reserve_lean_arena`
                // made.
                unsafe {
                    libc::madvise(
                        (start + LEAN_ARENA_SMALL) as *mut c_void,
                        len - LEAN_ARENA_SMALL,
                        libc::MADV_HUGEPAGE,
                    );
                }
            }
        }
    }
}

/// The size of the first arena on macOS, which is what mimalloc reserves by
/// default here.
#[cfg(target_vendor = "apple")]
const FIRST_ARENA: libc::size_t = ARENA_RESERVE_KIB as libc::size_t * 1024;

/// mimalloc's tag for its mappings (`mi_option_os_tag`), as `vm_stat` and
/// `vmmap` show it.
#[cfg(target_vendor = "apple")]
const OS_TAG: libc::c_int = 100 << 24;

/// Give mimalloc a first arena on macOS (see [`commit_arena_range`]).
#[cfg(target_vendor = "apple")]
fn reserve_first_arena() {
    // (One slice more, as mimalloc aligns the start to its 64 KiB slices.)
    let size = FIRST_ARENA + (64 << 10);
    // SAFETY: an anonymous mapping of our own, handed over to mimalloc for
    // the rest of the process.
    unsafe {
        let start = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            OS_TAG,
            0,
        );
        if start == libc::MAP_FAILED {
            return;
        }
        if !manage_first_arena(start, size) {
            libc::munmap(start, size);
        }
    }
}

/// Hand `start..start + size` to mimalloc as the interpreter's first arena.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
unsafe fn manage_first_arena(start: *mut c_void, size: usize) -> bool {
    // SAFETY: the caller's mapping, handed over for the rest of the process.
    unsafe {
        mi_manage_memory(
            start,
            size,
            true,
            false,
            true,
            -1,
            false,
            Some(commit_arena_range),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    }
}

/// Commit or decommit a range of an arena of ours.
///
/// mimalloc decommits with `madvise(MADV_FREE_REUSABLE)` on macOS. That takes
/// the pages off the process's footprint, but they stay resident until the
/// system needs them, so a purged page still counts in the resident set.
/// Mapping fresh pages over the range releases the old ones at once, as
/// Linux's `MADV_DONTNEED` does.
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
unsafe extern "C" fn commit_arena_range(
    commit: bool,
    start: *mut c_void,
    size: usize,
    is_zero: *mut bool,
    _arg: *mut c_void,
) -> bool {
    if commit {
        // Nothing to do, as decommitted ranges stay mapped; and a committed
        // range isn't known to be zero.
        if !is_zero.is_null() {
            // SAFETY: mimalloc passes a valid pointer, or null.
            unsafe { *is_zero = false };
        }
        return true;
    }
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: mimalloc owns the range and has no live blocks in it.
        let p = unsafe {
            libc::mmap(
                start,
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                OS_TAG,
                0,
            )
        };
        // (If the mapping failed the range keeps its pages, and stays usable:
        // report it as not decommitted.)
        p == start
    }
    #[cfg(target_os = "linux")]
    // SAFETY: as above.
    unsafe {
        libc::madvise(start, size, libc::MADV_DONTNEED) == 0
    }
}

/// mimalloc's arena commit hook.
#[cfg(unix)]
type CommitFn = unsafe extern "C" fn(bool, *mut c_void, usize, *mut bool, *mut c_void) -> bool;

/// Configure the allocator before its first allocation (mimalloc reads an
/// option when it first needs it; the first arena is reserved by the first
/// allocation). Runs from the executable's initializer list, before
/// `main`, so it must not allocate.
pub extern "C" fn configure() {
    // SAFETY: `getenv` with a NUL-terminated name; no other thread runs
    // yet. `mi_option_set` only stores the value.
    unsafe {
        if libc::getenv(c"MIMALLOC_ARENA_RESERVE".as_ptr()).is_null() {
            mi_option_set(MI_OPTION_ARENA_RESERVE, ARENA_RESERVE_KIB);
        }
        if libc::getenv(c"MIMALLOC_PAGE_FULL_RETAIN".as_ptr()).is_null() {
            mi_option_set(MI_OPTION_PAGE_FULL_RETAIN, PAGE_FULL_RETAIN);
        }
        #[cfg(not(target_os = "linux"))]
        if libc::getenv(c"MIMALLOC_ARENA_MAX_OBJECT_SIZE".as_ptr()).is_null() {
            mi_option_set(MI_OPTION_ARENA_MAX_OBJECT_SIZE, ARENA_MAX_OBJECT_KIB);
        }
        #[cfg(target_vendor = "apple")]
        if libc::getenv(c"MIMALLOC_PURGE_DELAY".as_ptr()).is_null() {
            mi_option_set(MI_OPTION_PURGE_DELAY, PURGE_DELAY_MS);
            PURGE_DELAY_OURS.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(target_os = "linux")]
    reserve_lean_arena();
    #[cfg(target_vendor = "apple")]
    reserve_first_arena();
    weavepy_vm::set_jit_worker_idle_hook(collect_thread_heap);
}

/// Hand the calling thread's free pages back (the JIT worker's, between
/// compiles): another thread's allocations can then take them. The compiles
/// are also code the process has just finished running (see `memory`).
///
/// Right after a compile (`settled` false) the pages go back to their
/// arenas and stay resident for the purge delay, as any freed page does. A
/// forced collection also purges every free range of every arena at once,
/// the interpreter's thread's among them, and code warms up in bursts: with
/// one after each compile, the next compile, a few milliseconds later,
/// faulted its scratch memory in again page by page, and so did whatever
/// the program had just freed (31 MiB purged over a 13 ms `pathlib` run
/// that compiled fifteen functions, and 600 page faults for it; the eight
/// short library runs took 3.6% less time without). Once the worker has
/// had nothing to do for a while (`settled`), the burst is over and the
/// memory goes back to the system.
///
/// (On Linux those purges had a side effect a small program's peak relied
/// on: each one broke up the huge pages its sparse heap had been given.
/// See [`reserve_lean_arena`] for what keeps the peak down instead.)
extern "C" fn collect_thread_heap(settled: bool) {
    // SAFETY: collects the calling thread's own heap.
    unsafe { mi_collect(settled) };
    crate::memory::tick();
}

#[cfg(test)]
mod tests {
    use super::{lean_verdict, LeanPoint, LeanVerdict, LEAN_BURST, LEAN_HEAP, LEAN_WINDOW};

    const MIB: usize = 1 << 20;

    fn point(at_ms: u64, anon: usize, imports: u64) -> LeanPoint {
        LeanPoint {
            at: at_ms * 1000,
            anon,
            imports,
        }
    }

    #[test]
    fn a_large_heap_takes_huge_pages() {
        let from = point(10, 4 * MIB, 40);
        assert_eq!(
            lean_verdict(from, point(500, LEAN_HEAP, 90)),
            LeanVerdict::HugePages
        );
        assert_eq!(
            lean_verdict(from, point(500, LEAN_HEAP - 1, 40)),
            LeanVerdict::Restart
        );
    }

    #[test]
    fn fast_growth_takes_huge_pages() {
        let from = point(10, 4 * MIB, 40);
        // Two megabytes in four milliseconds.
        assert_eq!(
            lean_verdict(from, point(14, 4 * MIB + LEAN_BURST, 40)),
            LeanVerdict::HugePages
        );
        // A look that comes late counts for the rate it averaged: six
        // megabytes over eight milliseconds.
        assert_eq!(
            lean_verdict(from, point(18, 10 * MIB, 40)),
            LeanVerdict::HugePages
        );
        // Not yet a burst's worth.
        assert_eq!(
            lean_verdict(from, point(12, 5 * MIB, 40)),
            LeanVerdict::Wait
        );
    }

    #[test]
    fn slow_growth_and_imports_stay_lean() {
        let from = point(10, 4 * MIB, 40);
        // Code warming up: a megabyte every ten milliseconds.
        assert_eq!(
            lean_verdict(from, point(30, 6 * MIB, 40)),
            LeanVerdict::Restart
        );
        // The same two megabytes with an import in between.
        assert_eq!(
            lean_verdict(from, point(14, 6 * MIB, 41)),
            LeanVerdict::Restart
        );
        // A heap that shrank is measured afresh.
        assert_eq!(
            lean_verdict(from, point(12, 3 * MIB, 40)),
            LeanVerdict::Restart
        );
        // Within the window, below the rate: keep measuring.
        let window_ms = LEAN_WINDOW / 1000;
        assert_eq!(
            lean_verdict(from, point(10 + window_ms, 4 * MIB + LEAN_BURST - 1, 40)),
            LeanVerdict::Wait
        );
    }
}
