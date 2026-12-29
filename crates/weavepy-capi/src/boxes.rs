//! The boxes that the VM's functions, generators, and iterators cross to C
//! in.
//!
//! A function goes to C as a callback, and is let go of when the call is
//! over; `for x in xs` in C makes an iterator, steps it, and lets go of it.
//! Their box is kept for the next object of the kind (see
//! [`crate::stock::Stock`]), registered as ours all along.

use weavepy_vm::object::Object;

use crate::object::{ExcFields, PayloadCell, PyObject, PyObjectBox};
use crate::stock::Stock;
use crate::types;

const SPARES_KEPT: usize = 64;
static SPARES: Stock<SPARES_KEPT> = Stock::new();

/// Whether `obj` crosses in one of these: it has no block or pointer of its
/// own on the C side.
#[inline]
pub(crate) fn takes(obj: &Object) -> bool {
    matches!(
        obj,
        Object::Function(_)
            | Object::Iter(_)
            | Object::LazyIter(_)
            | Object::Generator(_)
            | Object::Frame(_)
    )
}

/// Whether `ty` is the type of what [`takes`] says yes to.
#[inline]
pub(crate) fn is_type(ty: *mut types::PyTypeObject) -> bool {
    std::ptr::eq(ty, types::PyFunction_Type.as_ptr())
        || std::ptr::eq(ty, types::PySeqIter_Type.as_ptr())
        || std::ptr::eq(ty, types::PyGen_Type.as_ptr())
        || std::ptr::eq(ty, crate::code_obj::frame_type_ptr())
}

/// The box of `obj`, which [`takes`] says yes to, with a reference of the
/// caller's.
pub(crate) fn out(obj: Object) -> *mut PyObject {
    if let Some(p) = crate::idents::again(&obj) {
        return p;
    }
    let ty = match &obj {
        Object::Function(_) => types::PyFunction_Type.as_ptr(),
        Object::Generator(_) => types::PyGen_Type.as_ptr(),
        Object::Frame(_) => crate::code_obj::frame_type_ptr(),
        _ => types::PySeqIter_Type.as_ptr(),
    };
    if let Some(p) = SPARES.pop() {
        // SAFETY: a box that `release` put by, which nothing refers to: it
        // holds `None` and empty fields.
        unsafe {
            (*p).ob_refcnt = 1;
            (*p).ob_type = ty;
            crate::idents::note(&obj, p);
            (*p.cast::<PyObjectBox>()).payload.obj = obj;
        }
        return p;
    }
    let boxed = Box::new(PyObjectBox {
        head: PyObject {
            ob_refcnt: 1,
            ob_type: ty,
        },
        exc: ExcFields::default(),
        payload: PayloadCell::from_object(obj),
    });
    let p = Box::into_raw(boxed).cast::<PyObject>();
    crate::object::register_minted(p);
    crate::idents::note(unsafe { &(*p.cast::<PyObjectBox>()).payload.obj }, p);
    p
}

/// Let go of `p`, which C has no reference to, if there's room for its box:
/// false, with nothing done, if there isn't, or if it's no such box.
///
/// # Safety
/// `p` must be an object of ours that [`is_type`] says yes to, its count
/// zero, and not be used afterwards if this returns true.
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    let bx = unsafe { &mut *p.cast::<PyObjectBox>() };
    if !takes(&bx.payload.obj)
        || bx.payload.destructor.is_some()
        || !bx.payload.user_data.is_null()
        || !SPARES.has_room()
    {
        return false;
    }
    let obj = std::mem::replace(&mut bx.payload.obj, Object::None);
    if !SPARES.push(p) {
        bx.payload.obj = obj;
        return false;
    }
    crate::idents::forget(&obj, p);
    // (As `free_box` has it: what a generator holds goes when C is done.)
    if weavepy_vm::vm_singletons::cext_call_active() {
        weavepy_vm::vm_singletons::queue_cext_dropped(&obj);
    }
    // (Last: what goes with it may run code, which may take the box.)
    drop(obj);
    true
}
