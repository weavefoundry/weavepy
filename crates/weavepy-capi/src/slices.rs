//! The mirrors of slices, which are used again.
//!
//! `a[1:n, ::2]` gives NumPy two of them, for the time of one call. As
//! [`crate::methods`] does for methods, the block is kept for the next slice.

use weavepy_vm::object::{Object, PySlice};
use weavepy_vm::sync::Rc;

use crate::layout::PySliceObject;
use crate::mirror::{self, prefix_of};
use crate::object::{PyObject, Py_DecRef};
use crate::stock::Stock;
use crate::types;

const BODY: usize = std::mem::size_of::<PySliceObject>();
/// How many blocks wait for their next slice.
const SPARES_KEPT: usize = 32;

static SPARES: Stock<SPARES_KEPT> = Stock::new();

/// The mirror of `slice`, with a reference for the caller.
pub(crate) fn out(slice: Rc<PySlice>) -> *mut PyObject {
    let field = |o: &Object| match o {
        Object::None => crate::singletons::none_ptr(),
        // (An extension's own number is itself.)
        Object::Foreign(soul) if soul.ptr != 0 => {
            let p = soul.ptr as *mut PyObject;
            unsafe { crate::object::Py_IncRef(p) };
            p
        }
        _ => crate::object::into_owned(o.clone()),
    };
    let (start, stop, step) = (field(&slice.start), field(&slice.stop), field(&slice.step));
    let p = match SPARES.pop() {
        Some(p) => p,
        None => mirror::alloc_bare(BODY, types::PySlice_Type.as_ptr()),
    };
    // SAFETY: a block of ours that nothing refers to; its prefix is as it was
    // made, and holds nothing to drop.
    unsafe {
        (*p).ob_refcnt = 1;
        let so = p.cast::<PySliceObject>();
        (*so).start = start;
        (*so).stop = stop;
        (*so).step = step;
        std::ptr::write(&raw mut (*prefix_of(p)).obj, Object::Slice(slice));
    }
    p
}

/// Let go of `p`, the mirror of a slice, which C has no reference to, and
/// keep its block for another one. False, with nothing done, if it has to be
/// freed.
///
/// # Safety
/// `p` must be a `slice` of the bridge's, and not be used afterwards if this
/// returns true.
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    let pre = unsafe { &mut *prefix_of(p) };
    let so = unsafe { &mut *p.cast::<PySliceObject>() };
    if pre.body_size != BODY
        || pre.inst.is_some()
        || !pre.link.is_null()
        || pre.scalar_pinned
        || !matches!(pre.obj, Object::Slice(_))
        || !SPARES.has_room()
    {
        return false;
    }
    let obj = std::mem::replace(&mut pre.obj, Object::None);
    crate::idents::forget(&obj, p);
    let none = std::ptr::null_mut();
    let fields = [
        std::mem::replace(&mut so.start, none),
        std::mem::replace(&mut so.stop, none),
        std::mem::replace(&mut so.step, none),
    ];
    drop(obj);
    for field in fields {
        if !field.is_null() {
            unsafe { Py_DecRef(field) };
        }
    }
    // (Kept only now: the fields may have taken others along.)
    if !SPARES.push(p) {
        unsafe { mirror::free_mirror(p) };
    }
    true
}
