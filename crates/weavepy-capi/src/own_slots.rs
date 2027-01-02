//! What C asks of an extension's object, answered by the extension: the slot
//! of its type, called as it stands.
//!
//! CPython's `PyObject_GetItem` and the like come down to a call of the
//! type's slot. Here a type's struct may also hold functions of the bridge
//! (a class made in Python has them, and a type takes those of a built-in
//! base), which ask the interpreter; and a class may have had a method stored
//! on it, which C's struct doesn't show. So a slot counts only where the
//! class's special method is known to be the wrapper of that same function:
//! see `Interpreter::c_slot_is`. Everything else takes the interpreter's way,
//! which each caller here goes on with for a `None`.

use std::ffi::c_void;
use std::os::raw::c_int;

use weavepy_vm::types::CSlot;

use crate::object::{PyObject, PySsizeT};

type Binary = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject;
type Unary = unsafe extern "C" fn(*mut PyObject) -> *mut PyObject;
type Length = unsafe extern "C" fn(*mut PyObject) -> PySsizeT;
type Inquiry = unsafe extern "C" fn(*mut PyObject) -> c_int;
type Contains = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> c_int;
type Store = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int;

/// The struct of the type of `o`, if its objects may be an extension's: one
/// look at the type, which turns away built-in values and most instances of
/// classes made in Python.
#[inline(always)]
unsafe fn full<'a>(o: *mut PyObject) -> Option<&'a crate::layout::PyTypeObjectFull> {
    let ty = unsafe { (*o).ob_type };
    if crate::types::known_flags(ty) & crate::types::tyflag::INLINE == 0 {
        return None;
    }
    Some(unsafe { &*ty.cast::<crate::layout::PyTypeObjectFull>() })
}

/// Whether `slot`, which the struct of `o`'s type holds, is the extension's
/// function for `which`.
#[inline(always)]
unsafe fn is_own(o: *mut PyObject, which: CSlot, slot: *mut c_void) -> bool {
    if slot.is_null() {
        return false;
    }
    let Some(cls) = (unsafe { crate::types::bridge_ref((*o).ob_type) }) else {
        return false;
    };
    weavepy_vm::Interpreter::c_slot_is(cls, which, slot as usize, || unsafe {
        crate::object::clone_object(o)
    })
}

/// `o[key]`: a new reference, or null with the exception set.
///
/// # Safety
/// As of all of these: live objects, under the GIL.
#[inline]
pub(crate) unsafe fn get_item(o: *mut PyObject, key: *mut PyObject) -> Option<*mut PyObject> {
    let m = unsafe { full(o)?.tp_as_mapping.as_ref() }?;
    if !unsafe { is_own(o, CSlot::GetItem, m.mp_subscript) } {
        return None;
    }
    // SAFETY: `mp_subscript` is a `binaryfunc`.
    let f: Binary = unsafe { std::mem::transmute(m.mp_subscript) };
    Some(unsafe { f(o, key) })
}

/// `o[key] = value`: 0, or -1 with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn set_item(
    o: *mut PyObject,
    key: *mut PyObject,
    value: *mut PyObject,
) -> Option<c_int> {
    let m = unsafe { full(o)?.tp_as_mapping.as_ref() }?;
    if !unsafe { is_own(o, CSlot::SetItem, m.mp_ass_subscript) } {
        return None;
    }
    // SAFETY: `mp_ass_subscript` is an `objobjargproc`.
    let f: Store = unsafe { std::mem::transmute(m.mp_ass_subscript) };
    Some(unsafe { f(o, key, value) })
}

/// `key in o`: 1, 0, or -1 with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn contains(o: *mut PyObject, key: *mut PyObject) -> Option<c_int> {
    let m = unsafe { full(o)?.tp_as_sequence.as_ref() }?;
    if !unsafe { is_own(o, CSlot::Contains, m.sq_contains) } {
        return None;
    }
    // SAFETY: `sq_contains` is an `objobjproc`.
    let f: Contains = unsafe { std::mem::transmute(m.sq_contains) };
    Some(unsafe { f(o, key) })
}

/// `len(o)`, or -1 with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn length(o: *mut PyObject) -> Option<PySsizeT> {
    let ty = unsafe { full(o) }?;
    let seq = unsafe { ty.tp_as_sequence.as_ref() }.map_or(std::ptr::null_mut(), |m| m.sq_length);
    let map = unsafe { ty.tp_as_mapping.as_ref() }.map_or(std::ptr::null_mut(), |m| m.mp_length);
    let slot = if unsafe { is_own(o, CSlot::Len, map) } {
        map
    } else if unsafe { is_own(o, CSlot::Len, seq) } {
        seq
    } else {
        return None;
    };
    // SAFETY: both are `lenfunc`s.
    let f: Length = unsafe { std::mem::transmute(slot) };
    Some(unsafe { f(o) })
}

/// `iter(o)`: a new reference, or null with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn iter(o: *mut PyObject) -> Option<*mut PyObject> {
    let slot = unsafe { full(o) }?.tp_iter;
    if !unsafe { is_own(o, CSlot::Iter, slot) } {
        return None;
    }
    // SAFETY: `tp_iter` is a `getiterfunc`.
    let f: Unary = unsafe { std::mem::transmute(slot) };
    let it = unsafe { f(o) };
    if !it.is_null() && it != o && unsafe { crate::wave4::PyIter_Check(it) } == 0 {
        let name = unsafe { crate::object::clone_object(it) }.type_name_owned();
        unsafe { crate::object::Py_DecRef(it) };
        crate::errors::set_type_error(format!("iter() returned non-iterator of type '{name}'"));
        return Some(std::ptr::null_mut());
    }
    Some(it)
}

/// The truth of `o` by its `nb_bool`, or -1 with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn truth(o: *mut PyObject) -> Option<c_int> {
    let m = unsafe { full(o)?.tp_as_number.as_ref() }?;
    if !unsafe { is_own(o, CSlot::Bool, m.nb_bool) } {
        return None;
    }
    // SAFETY: `nb_bool` is an `inquiry`.
    let f: Inquiry = unsafe { std::mem::transmute(m.nb_bool) };
    Some(unsafe { f(o) })
}

/// `hash(o)`, or -1 with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn hash(o: *mut PyObject) -> Option<PySsizeT> {
    let slot = unsafe { full(o) }?.tp_hash;
    if !unsafe { is_own(o, CSlot::Hash, slot) } {
        return None;
    }
    // SAFETY: `tp_hash` is a `hashfunc`.
    let f: Length = unsafe { std::mem::transmute(slot) };
    Some(unsafe { f(o) })
}

/// `str(o)`, or `repr(o)` for `CSlot::Repr`, where the slot answers with a
/// `str`: a new reference, or null with the exception set.
///
/// # Safety
/// See [`get_item`].
pub(crate) unsafe fn text(o: *mut PyObject, which: CSlot) -> Option<*mut PyObject> {
    let ty = unsafe { full(o) }?;
    let slot = if matches!(which, CSlot::Str) {
        ty.tp_str
    } else {
        ty.tp_repr
    };
    if !unsafe { is_own(o, which, slot) } {
        return None;
    }
    // SAFETY: both are `reprfunc`s.
    let f: Unary = unsafe { std::mem::transmute(slot) };
    let r = unsafe { f(o) };
    if !r.is_null()
        && unsafe { (*(*r).ob_type).tp_flags } & crate::layout::tpflags::UNICODE_SUBCLASS == 0
    {
        let name = unsafe { crate::object::clone_object(r) }.type_name_owned();
        unsafe { crate::object::Py_DecRef(r) };
        let method = if matches!(which, CSlot::Str) {
            "__str__"
        } else {
            "__repr__"
        };
        crate::errors::set_type_error(format!("{method} returned non-string (type {name})"));
        return Some(std::ptr::null_mut());
    }
    Some(r)
}

/// What the slot of `o`'s type for `which`, one of a number's with one
/// operand, gives: a new reference, or null with the exception set.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn number(o: *mut PyObject, which: CSlot) -> Option<*mut PyObject> {
    use crate::layout::tpflags::LONG_SUBCLASS;
    use weavepy_compiler::UnaryKind;
    let m = unsafe { full(o)?.tp_as_number.as_ref() }?;
    let slot = match which {
        CSlot::Int => m.nb_int,
        CSlot::Index => m.nb_index,
        CSlot::Float => m.nb_float,
        CSlot::Abs => m.nb_absolute,
        CSlot::Unary(UnaryKind::Neg) => m.nb_negative,
        CSlot::Unary(UnaryKind::Pos) => m.nb_positive,
        CSlot::Unary(UnaryKind::Invert) => m.nb_invert,
        _ => return None,
    };
    if !unsafe { is_own(o, which, slot) } {
        return None;
    }
    // SAFETY: each is a `unaryfunc`.
    let f: Unary = unsafe { std::mem::transmute(slot) };
    let r = unsafe { f(o) };
    if r.is_null() || !matches!(which, CSlot::Int | CSlot::Index) {
        return Some(r);
    }
    let ty = unsafe { (*r).ob_type };
    if std::ptr::eq(ty, crate::types::PyLong_Type.as_ptr())
        || unsafe { (*ty).tp_flags } & LONG_SUBCLASS != 0
    {
        return Some(r);
    }
    let name = unsafe { crate::object::clone_object(r) }.type_name_owned();
    unsafe { crate::object::Py_DecRef(r) };
    let method = if matches!(which, CSlot::Int) {
        "__int__"
    } else {
        "__index__"
    };
    crate::errors::set_type_error(format!("{method} returned non-int (type {name})"));
    Some(std::ptr::null_mut())
}

/// Whether the number slot `slot` of `o`'s type, for the operator `op`, is
/// the extension's own.
///
/// # Safety
/// See [`get_item`].
#[inline]
pub(crate) unsafe fn has_operator(
    o: *mut PyObject,
    op: weavepy_compiler::BinOpKind,
    slot: *mut c_void,
) -> bool {
    unsafe { full(o) }.is_some() && unsafe { is_own(o, CSlot::Binary(op), slot) }
}
