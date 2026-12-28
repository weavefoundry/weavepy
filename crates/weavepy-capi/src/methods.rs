//! The mirrors of bound methods, which are used again.
//!
//! Every `with` block and every method that Cython code reads as a value makes
//! one, calls it, and lets go of it. As [`crate::dicts`] does for
//! dictionaries, the block is kept for the next method.

use weavepy_vm::object::{BoundMethod, Object};
use weavepy_vm::sync::Rc;

use crate::layout::PyMethodObject;
use crate::mirror::{self, prefix_of};
use crate::object::{PyObject, Py_DecRef};
use crate::stock::Stock;
use crate::types;

const BODY: usize = std::mem::size_of::<PyMethodObject>();
/// How many blocks wait for their next method.
const SPARES_KEPT: usize = 64;

static SPARES: Stock<SPARES_KEPT> = Stock::new();

/// The mirror of `bound`, with a reference for the caller, whose function and
/// receiver C knows as `func` and `this`: a reference to each goes to the
/// mirror.
pub(crate) fn mint(
    bound: Rc<BoundMethod>,
    func: *mut PyObject,
    this: *mut PyObject,
) -> *mut PyObject {
    let p = match SPARES.pop() {
        Some(p) => p,
        None => mirror::alloc_bare(BODY, types::PyMethod_Type.as_ptr()),
    };
    // SAFETY: a block of ours that nothing refers to; its prefix is as it was
    // made, and holds nothing to drop.
    unsafe {
        (*p).ob_refcnt = 1;
        let mo = p.cast::<PyMethodObject>();
        (*mo).im_func = func;
        (*mo).im_self = this;
        let pre = prefix_of(p);
        std::ptr::write(&raw mut (*pre).obj, Object::BoundMethod(bound));
        crate::idents::note(&(*pre).obj, p);
    }
    p
}

/// The mirror of `bound`, which has one or gets one, with a reference for the
/// caller.
pub(crate) fn out(bound: Rc<BoundMethod>) -> *mut PyObject {
    let bound = Object::BoundMethod(bound);
    if let Some(p) = crate::idents::again(&bound) {
        return p;
    }
    let Object::BoundMethod(bound) = bound else {
        unreachable!()
    };
    let func = crate::object::into_owned(bound.function.clone());
    let this = crate::object::into_owned(bound.receiver.clone());
    mint(bound, func, this)
}

/// Let go of `p`, the mirror of a method, which C has no reference to, and
/// keep its block for another one. False, with nothing done, if it has to be
/// freed.
///
/// # Safety
/// `p` must be a `method` of the bridge's, and not be used afterwards if this
/// returns true.
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    let pre = unsafe { &mut *prefix_of(p) };
    let mo = unsafe { &mut *p.cast::<PyMethodObject>() };
    if pre.alloc_size != mirror::PREFIX_SIZE + BODY
        || pre.inst.is_some()
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
        || !pre.aux_ptr.is_null()
        || pre.scalar_pinned
        || pre.plain_pinned
        || !matches!(pre.obj, Object::BoundMethod(_))
        || !mo.im_weakreflist.is_null()
        || !mo.vectorcall.is_null()
        || !SPARES.has_room()
    {
        return false;
    }
    let obj = std::mem::replace(&mut pre.obj, Object::None);
    crate::idents::forget(&obj, p);
    pre.plain = None;
    let func = std::mem::replace(&mut mo.im_func, std::ptr::null_mut());
    let this = std::mem::replace(&mut mo.im_self, std::ptr::null_mut());
    drop(obj);
    unsafe {
        if !func.is_null() {
            Py_DecRef(func);
        }
        if !this.is_null() {
            Py_DecRef(this);
        }
    }
    // (Kept only now: the receiver may have taken others along.)
    if !SPARES.push(p) {
        unsafe { mirror::free_mirror(p) };
    }
    true
}
