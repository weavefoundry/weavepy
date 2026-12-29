//! The C copies of constant tuples and slices.
//!
//! `a[1, 2]` and `a[2:5]` hand C the same constant each time, and C is done
//! with its copy when the call is over. So the copy of a tuple or a slice
//! that something besides the call holds is kept, with a reference of this
//! table's own, and the constant's next crossing hands out the same pointer,
//! as CPython's would be.
//!
//! Only one whose items are all immortal on C's side (`None`, a bool, a
//! small int, or a slice of those) is kept, so nothing that a program could
//! see die lives longer for it.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use weavepy_vm::object::Object;
use weavepy_vm::sync::Rc;

use crate::mirror::prefix_of;
use crate::object::PyObject;

const SLOTS: usize = 64;
/// The longest tuple that is kept.
const LONGEST: usize = 8;

/// The address of the constant in each slot, and its copy's.
static KEYS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];
static COPIES: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];

/// Built-in functions that C read from a module, each with a reference.
static FUNCTIONS: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];

/// Keep `p`, a built-in function that C has just read from a module: code
/// that calls `next(it)` in a loop reads it each time, and lets go of it.
/// (The module has the function; only its struct lasts for this.)
#[inline]
pub(crate) fn keep_function(p: *mut PyObject) {
    let slot = &FUNCTIONS[slot_of(p as usize)];
    if slot.load(Relaxed) == p as usize || weavepy_vm::gil::free_threading_enabled() {
        return;
    }
    // SAFETY: the caller's reference keeps `p`; the slot had one to the other.
    unsafe {
        crate::object::Py_IncRef(p);
        let had = slot.swap(p as usize, Relaxed) as *mut PyObject;
        crate::object::Py_DecRef(had);
    }
}

/// The address of the tuple or the slice `obj`, which names it here.
#[inline]
pub(crate) fn key_of(obj: &Object) -> Option<usize> {
    match obj {
        Object::Tuple(t) => Some(weavepy_vm::object::SharedTuple::as_ptr(t).cast::<u8>() as usize),
        Object::Slice(s) => Some(Rc::as_ptr(s) as usize),
        _ => None,
    }
}

#[inline]
fn slot_of(key: usize) -> usize {
    ((key >> 4) ^ (key >> 10)) % SLOTS
}

/// The kept copy of the constant at `key`, with a reference for the caller.
#[inline]
pub(crate) fn find(key: usize) -> Option<*mut PyObject> {
    let slot = slot_of(key);
    if KEYS[slot].load(Relaxed) != key {
        return None;
    }
    let p = COPIES[slot].load(Relaxed) as *mut PyObject;
    // SAFETY: the table's reference keeps the copy, and that the constant,
    // whose address is no other's meanwhile. (C may have put another value
    // behind a copy it thinks its own.)
    unsafe {
        if key_of(&(*prefix_of(p)).obj) != Some(key) {
            return None;
        }
        // (The empty tuple's never changes: another would make it mortal.)
        if !crate::object::is_immortal_refcnt((*p).ob_refcnt) {
            (*p).ob_refcnt += 1;
        }
    }
    Some(p)
}

/// Whether the copy of `obj` is worth keeping: something else holds it, and
/// its items outlive it anyway. It has more than `more_than` references.
pub(crate) fn lasts(obj: &Object, more_than: usize) -> bool {
    let immortal = |o: &Object| crate::mirror::immortal_box(o).is_some();
    let plain = |s: &weavepy_vm::object::PySlice| {
        immortal(&s.start) && immortal(&s.stop) && immortal(&s.step)
    };
    let held = match obj {
        Object::Tuple(t) => {
            t.len() <= LONGEST
                && weavepy_vm::object::SharedTuple::strong_count(t) > more_than
                && t.iter().all(|o| match o {
                    Object::Slice(s) => plain(s),
                    o => immortal(o),
                })
        }
        Object::Slice(s) => Rc::strong_count(s) > more_than && plain(s),
        _ => false,
    };
    held && !weavepy_vm::gil::free_threading_enabled()
}

/// The pointer that C gets of `obj`, the result of a call: a constant that
/// a function returns isn't C's alone, to write in, as a new tuple would be.
pub(crate) fn result_out(obj: Object) -> *mut PyObject {
    // (The result itself is one reference.)
    let Some(key) = key_of(&obj).filter(|_| lasts(&obj, 1)) else {
        // (A list that the function made and let go of.)
        if matches!(obj, Object::List(_)) {
            if let Some(p) = crate::bare::of_alone(&obj) {
                return p;
            }
        }
        return crate::object::into_owned(obj);
    };
    find(key).unwrap_or_else(|| {
        let p = crate::object::into_owned(obj);
        keep(key, p);
        p
    })
}

/// Keep `p`, the copy of the constant at `key`, in the place of another.
#[cold]
#[inline(never)]
pub(crate) fn keep(key: usize, p: *mut PyObject) {
    let slot = slot_of(key);
    unsafe { crate::object::Py_IncRef(p) };
    KEYS[slot].store(key, Relaxed);
    let old = COPIES[slot].swap(p as usize, Relaxed);
    if old != 0 {
        unsafe { crate::object::Py_DecRef(old as *mut PyObject) };
    }
}
