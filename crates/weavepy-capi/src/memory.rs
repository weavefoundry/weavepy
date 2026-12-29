//! `PyMem_*` and `PyObject_Malloc/Free`.
//!
//! Extensions allocate scratch buffers via these helpers; we route
//! straight through the **system allocator** (`malloc`/`free`), exactly
//! like CPython built with `PYTHONMALLOC=malloc` (and matching release
//! pymalloc's observable contract, whose `address_in_range` check makes
//! `PyObject_Free` accept any malloc-family pointer).
//!
//! Faithfulness matters more than it looks: wheels *mix* allocators
//! across module boundaries. pandas' Cython code `Py_DECREF`s objects
//! whose `tp_dealloc` funnels into `PyObject_Free`, numpy hands
//! `PyDataMem_NEW` (plain `malloc`) buffers to code that releases them
//! with `PyMem_Free`, and khash headers pair `PyMem_Malloc` with plain
//! `free`. A private header-prefixed allocator (WeavePy's previous
//! scheme) corrupts the heap on every such crossing — reading a garbage
//! "size" at `p - 8` and, when `p` happens to sit at the start of an
//! mmap'd region, faulting outright (SIGBUS in pandas'
//! `get_indexer_non_unique` under `test_loc.py`). The system allocator
//! needs no size bookkeeping, so any pointer from any malloc-family
//! source is freeable everywhere.

use std::cell::Cell;

extern "C" {
    fn malloc(size: usize) -> *mut std::ffi::c_void;
    fn calloc(nelem: usize, elsize: usize) -> *mut std::ffi::c_void;
    fn realloc(p: *mut std::ffi::c_void, size: usize) -> *mut std::ffi::c_void;
    fn free(p: *mut std::ffi::c_void);
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_Malloc(n: usize) -> *mut std::ffi::c_void {
    // CPython guarantees a unique, freeable pointer for n == 0.
    unsafe { malloc(n.max(1)) }
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_Calloc(nelem: usize, elsize: usize) -> *mut std::ffi::c_void {
    // calloc(0, x) may return NULL on some platforms; normalise like CPython.
    let (n, e) = if nelem == 0 || elsize == 0 {
        (1, 1)
    } else {
        (nelem, elsize)
    };
    unsafe { calloc(n, e) }
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_Realloc(
    p: *mut std::ffi::c_void,
    n: usize,
) -> *mut std::ffi::c_void {
    unsafe { realloc(p, n.max(1)) }
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_Free(p: *mut std::ffi::c_void) {
    if p.is_null() {
        return;
    }
    unsafe { free(p) };
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_RawMalloc(n: usize) -> *mut std::ffi::c_void {
    unsafe { PyMem_Malloc(n) }
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_RawCalloc(nelem: usize, elsize: usize) -> *mut std::ffi::c_void {
    unsafe { PyMem_Calloc(nelem, elsize) }
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_RawRealloc(
    p: *mut std::ffi::c_void,
    n: usize,
) -> *mut std::ffi::c_void {
    unsafe { PyMem_Realloc(p, n) }
}

#[no_mangle]
pub unsafe extern "C" fn PyMem_RawFree(p: *mut std::ffi::c_void) {
    unsafe { PyMem_Free(p) };
}

/// The largest block [`Spares`] keeps, in words.
const SPARE_WORDS: usize = 32;
/// How many words the blocks of a size that it keeps have in all: enough for
/// the numbers of a list of some hundred, which die together.
const SPARES_EACH: usize = 4096;

/// Blocks that dead objects of extensions leave for the next ones, as the
/// interpreter's own allocator does for CPython: a program that computes
/// with an array library's numbers makes and drops one at every operation.
/// They're all `malloc`'s, so whatever takes one may `free` it.
struct Spares {
    /// The object whose `tp_dealloc` runs, which no table of the bridge has,
    /// and the words its type says it takes at least.
    dying: Cell<(usize, usize)>,
    /// By size in words: the first block, which holds the next one's
    /// address, and how many there are.
    lists: [Cell<(usize, u16)>; SPARE_WORDS + 1],
}

impl Drop for Spares {
    fn drop(&mut self) {
        for list in &self.lists {
            let (mut at, _) = list.replace((0, u16::MAX));
            while at != 0 {
                // SAFETY: a block kept by `keep_spare`, its first word the
                // next one's address.
                unsafe {
                    let next = (at as *const usize).read();
                    free(at as *mut std::ffi::c_void);
                    at = next;
                }
            }
        }
    }
}

thread_local! {
    static SPARES: Spares = const {
        Spares {
            dying: Cell::new((0, 0)),
            lists: [const { Cell::new((0, 0)) }; SPARE_WORDS + 1],
        }
    };
}

/// Run `dealloc` of `p`, an extension's own object: the block it gives back
/// with `PyObject_Free` is known to be no object of the bridge's, and how
/// large it is at least.
///
/// # Safety
/// `p` must be live, of a type whose `tp_dealloc` is `dealloc`, and no
/// object or body of the bridge's.
pub(crate) unsafe fn dealloc_own(
    p: *mut crate::object::PyObject,
    dealloc: unsafe extern "C" fn(*mut crate::object::PyObject),
) {
    let ty = unsafe { (*p).ob_type };
    let size = unsafe { (*ty).tp_basicsize }.max(0) as usize;
    let finalizes = !unsafe { (*ty).tp_finalize }.is_null();
    // (An object that owns others may drop them on its way, each of which
    // takes the note: the outer one's is put back.)
    let before = SPARES.try_with(|s| s.dying.replace((p as usize, size / 8)));
    unsafe { dealloc(p) };
    if let Ok(before) = before {
        let _ = SPARES.try_with(|s| s.dying.set(before));
    }
    if finalizes {
        crate::instance::forget_finalized(p);
    }
}

/// Whether the `tp_dealloc` of `p`, an extension's own object, runs: a call
/// of a built-in type's by it, or in its stead by inheritance, is to free the
/// block.
pub(crate) fn is_dying(p: *mut crate::object::PyObject) -> bool {
    SPARES
        .try_with(|s| s.dying.get().0 == p as usize)
        .unwrap_or(false)
}

/// The end of a built-in type's `tp_dealloc` for `p`, whose block an
/// extension allocated: its type's `tp_free`.
///
/// # Safety
/// `p` must be live, and done with.
pub(crate) unsafe fn free_by_type(p: *mut crate::object::PyObject) {
    let ty = unsafe { (*p).ob_type }.cast::<crate::layout::PyTypeObjectFull>();
    unsafe { (*ty).tp_free.unwrap_or(PyObject_Free)(p.cast()) };
}

/// Whether `p` is the object whose `tp_dealloc` runs (see [`dealloc_own`]):
/// its block is kept for another, or freed.
#[inline]
unsafe fn keep_spare(p: *mut std::ffi::c_void) -> bool {
    SPARES
        .try_with(|s| {
            let (dying, words) = s.dying.get();
            if dying != p as usize {
                return false;
            }
            s.dying.set((0, 0));
            if let Some(list) = s.lists.get(words).filter(|_| words >= 2) {
                let (first, n) = list.get();
                if usize::from(n) * words < SPARES_EACH {
                    // SAFETY: the block is the caller's to free, and two
                    // words long at least.
                    unsafe { p.cast::<usize>().write(first) };
                    list.set((p as usize, n + 1));
                    return true;
                }
            }
            unsafe { free(p) };
            true
        })
        .unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "C" fn PyObject_Malloc(n: usize) -> *mut std::ffi::c_void {
    let words = n.div_ceil(8);
    if words <= SPARE_WORDS {
        let spare = SPARES.try_with(|s| {
            let list = &s.lists[words];
            let (first, n) = list.get();
            if first != 0 {
                // SAFETY: a block kept by `keep_spare`.
                list.set((unsafe { (first as *const usize).read() }, n - 1));
            }
            first
        });
        if let Ok(at @ 1..) = spare {
            return at as *mut std::ffi::c_void;
        }
    }
    unsafe { PyMem_Malloc(n) }
}

#[no_mangle]
pub unsafe extern "C" fn PyObject_Calloc(nelem: usize, elsize: usize) -> *mut std::ffi::c_void {
    unsafe { PyMem_Calloc(nelem, elsize) }
}

#[no_mangle]
pub unsafe extern "C" fn PyObject_Realloc(
    p: *mut std::ffi::c_void,
    n: usize,
) -> *mut std::ffi::c_void {
    unsafe { PyMem_Realloc(p, n) }
}

#[no_mangle]
pub unsafe extern "C" fn PyObject_Free(p: *mut std::ffi::c_void) {
    // RFC 0045 (wave 3): a faithful inline *instance body* is owned by its
    // native instance, not by C's allocator. A stock `tp_dealloc` that
    // ends with `tp_free(self)` / `PyObject_Free(self)` must be absorbed —
    // the block is reclaimed when the owning instance is collected, and
    // freeing it here (it was minted through Rust's allocator with a
    // negative-offset prefix) would corrupt the heap. The check is strict
    // (mirror magic + `Weak` back-ref), so it never mistakes a genuine
    // `PyObject_Free` scratch buffer for one.
    if p.is_null() || unsafe { keep_spare(p) } {
        return;
    }
    if crate::instance::note_body_free_consented(p as usize) {
        return;
    }
    // (Asked first: `p` may be any block at all, and only one of WeavePy's
    // own is known to begin as an object does. A Cython array frees its
    // shape and strides this way, and the word where an object has its type
    // is a stride there.)
    if !crate::object::is_weavepy_owned(p as *mut crate::object::PyObject) {
        unsafe { PyMem_Free(p) };
        return;
    }
    if unsafe { crate::mirror::is_instance_body(p as *mut crate::object::PyObject) } {
        return;
    }
    // A WeavePy-minted *object* (box or mirror) must never reach the raw
    // system `free` — boxes are `Box`-allocated with a Rust layout and
    // mirrors carry the negative-offset prefix. A stock `tp_dealloc`
    // chain (`_Py_Dealloc` → extension dealloc → `tp_free` == this
    // function) can land one here; route it through the owning release
    // path instead.
    unsafe { crate::object::free_owned_storage(p as *mut crate::object::PyObject) };
}

// `Py_AtExit` lives in `crate::embed` since RFC 0075: registered
// callbacks run LIFO inside the real `Py_FinalizeEx`.
