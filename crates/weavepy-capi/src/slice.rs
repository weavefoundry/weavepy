//! `PySlice_*` — slice object machinery.
//!
//! Three families:
//! * Constructors and predicates ([`PySlice_New`], [`PySlice_Check`]).
//! * Component accessors ([`PySlice_Unpack`]) — the modern surface.
//! * Adjustment helpers ([`PySlice_AdjustIndices`],
//!   [`PySlice_GetIndices`], [`PySlice_GetIndicesEx`]) — the legacy
//!   numpy / scipy surface that downstream extensions rely on to
//!   translate a (start, stop, step) triple into an iteration count
//!   bounded by the source-sequence length.

use num_traits::ToPrimitive;
use std::os::raw::c_int;
use weavepy_vm::sync::Rc;

use weavepy_vm::object::{Object, PySlice};

use crate::object::PyObject;

type PySsizeT = isize;

#[no_mangle]
pub unsafe extern "C" fn PySlice_New(
    start: *mut PyObject,
    stop: *mut PyObject,
    step: *mut PyObject,
) -> *mut PyObject {
    let load = |p: *mut PyObject| {
        if p.is_null() {
            Object::None
        } else {
            unsafe { crate::object::clone_object(p) }
        }
    };
    let s = PySlice {
        start: load(start),
        stop: load(stop),
        step: load(step),
    };
    crate::object::into_owned(Object::Slice(Rc::new(s)))
}

#[no_mangle]
pub unsafe extern "C" fn PySlice_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(unsafe { crate::object::clone_object(o) }, Object::Slice(_)).into()
}

/// Decode a slice object into (start, stop, step) signed offsets,
/// returning -1 on failure. Mirrors CPython 3.6+ `PySlice_Unpack`.
#[no_mangle]
pub unsafe extern "C" fn PySlice_Unpack(
    slice: *mut PyObject,
    start: *mut PySsizeT,
    stop: *mut PySsizeT,
    step: *mut PySsizeT,
) -> c_int {
    if slice.is_null() || start.is_null() || stop.is_null() || step.is_null() {
        return -1;
    }
    let slice = unsafe { crate::peek::Arg::new(slice) };
    let Object::Slice(s) = &*slice else {
        crate::errors::set_type_error("PySlice_Unpack: expected a slice");
        return -1;
    };
    // CPython caps a negative step at `-PY_SSIZE_T_MAX` (not MIN) so
    // `-step` can never overflow (PySlice_Unpack, sliceobject.c).
    let step_v = match component(&s.step, 1) {
        Some(0) => {
            crate::errors::set_value_error("slice step cannot be zero");
            return -1;
        }
        Some(v) => v.max(-PySsizeT::MAX),
        None => return -1,
    };
    let (first, last) = if step_v < 0 {
        (PySsizeT::MAX, PySsizeT::MIN)
    } else {
        (0, PySsizeT::MAX)
    };
    let Some(start_v) = component(&s.start, first) else {
        return -1;
    };
    let Some(stop_v) = component(&s.stop, last) else {
        return -1;
    };
    unsafe {
        *start = start_v;
        *stop = stop_v;
        *step = step_v;
    }
    0
}

/// `big` as an offset: CPython clamps one out of range to `PY_SSIZE_T_MIN` or
/// `MAX` rather than raise (`_PyEval_SliceIndex` goes through
/// `PyNumber_AsSsize_t(v, NULL)`): `e[3::sys.maxsize << 64]` is a slice of
/// every sequence.
fn clamped(big: &num_bigint::BigInt) -> PySsizeT {
    big.to_isize()
        .unwrap_or(if big.sign() == num_bigint::Sign::Minus {
            PySsizeT::MIN
        } else {
            PySsizeT::MAX
        })
}

/// The offset that `o`, part of a slice, gives, `default` for `None`: an
/// integer's, or that of anything with an `__index__`. `None` with an
/// exception set: the one that `__index__` raised, or the one message that
/// there is for what isn't an integer at all.
#[inline]
fn component(o: &Object, default: PySsizeT) -> Option<PySsizeT> {
    match o {
        Object::None => Some(default),
        Object::Int(i) => Some(*i as PySsizeT),
        Object::Long(big) => Some(clamped(big)),
        Object::Bool(b) => Some(PySsizeT::from(*b)),
        // (An extension's own number, such as `np.int64`: no reference is
        // needed besides the slice's.)
        Object::Foreign(soul) => unsafe { by_index(soul.ptr as *mut PyObject) },
        other => {
            let p = crate::object::into_owned(other.clone());
            let v = unsafe { by_index(p) };
            unsafe { crate::object::Py_DecRef(p) };
            v
        }
    }
}

/// [`component`] of what its `__index__` answers.
unsafe fn by_index(p: *mut PyObject) -> Option<PySsizeT> {
    if p.is_null() {
        return None;
    }
    let idx = unsafe { crate::abstract_::PyNumber_Index(p) };
    if idx.is_null() {
        let mut ty = std::ptr::null_mut();
        let mut value = std::ptr::null_mut();
        let mut tb = std::ptr::null_mut();
        unsafe { crate::errors::PyErr_Fetch(&raw mut ty, &raw mut value, &raw mut tb) };
        if unsafe { crate::wave4::PyIndex_Check(p) } != 0 {
            unsafe { crate::errors::PyErr_Restore(ty, value, tb) };
            return None;
        }
        for part in [ty, value, tb] {
            if !part.is_null() {
                unsafe { crate::object::Py_DecRef(part) };
            }
        }
        crate::errors::set_type_error(
            "slice indices must be integers or None or have an __index__ method",
        );
        return None;
    }
    let v = match &*unsafe { crate::peek::Arg::new(idx) } {
        Object::Int(i) => *i as PySsizeT,
        Object::Long(big) => clamped(big),
        Object::Bool(b) => PySsizeT::from(*b),
        _ => 0,
    };
    unsafe { crate::object::Py_DecRef(idx) };
    Some(v)
}

/// Clamp `(start, stop, step)` to the bounds set by `length` and
/// return the resulting iteration count. CPython publishes this
/// as a static inline helper but numpy's `_multiarray_umath`
/// relies on the symbol existing as a real function.
#[no_mangle]
pub unsafe extern "C" fn PySlice_AdjustIndices(
    length: PySsizeT,
    start: *mut PySsizeT,
    stop: *mut PySsizeT,
    step: PySsizeT,
) -> PySsizeT {
    if start.is_null() || stop.is_null() {
        return 0;
    }
    let mut s = unsafe { *start };
    let mut e = unsafe { *stop };
    if step == 0 {
        return 0;
    }
    if s < 0 {
        s += length;
        if s < 0 {
            s = if step < 0 { -1 } else { 0 };
        }
    } else if s >= length {
        s = if step < 0 { length - 1 } else { length };
    }
    if e < 0 {
        e += length;
        if e < 0 {
            e = if step < 0 { -1 } else { 0 };
        }
    } else if e >= length {
        e = if step < 0 { length - 1 } else { length };
    }
    unsafe {
        *start = s;
        *stop = e;
    }
    if step < 0 {
        if e < s {
            (s - e - 1) / (-step) + 1
        } else {
            0
        }
    } else if s < e {
        (e - s - 1) / step + 1
    } else {
        0
    }
}

/// Combined "unpack + adjust" surface. Returns the iteration count
/// (>= 0) on success, -1 on failure with a Python exception set.
#[no_mangle]
pub unsafe extern "C" fn PySlice_GetIndicesEx(
    slice: *mut PyObject,
    length: PySsizeT,
    start: *mut PySsizeT,
    stop: *mut PySsizeT,
    step: *mut PySsizeT,
    slicelength: *mut PySsizeT,
) -> c_int {
    if unsafe { PySlice_Unpack(slice, start, stop, step) } < 0 {
        return -1;
    }
    let n = unsafe { PySlice_AdjustIndices(length, start, stop, *step) };
    if !slicelength.is_null() {
        unsafe { *slicelength = n };
    }
    0
}

/// Legacy form that pre-dates the unpack/adjust split. Same as
/// `PySlice_GetIndicesEx` minus the length-clamping step.
#[no_mangle]
pub unsafe extern "C" fn PySlice_GetIndices(
    slice: *mut PyObject,
    length: PySsizeT,
    start: *mut PySsizeT,
    stop: *mut PySsizeT,
    step: *mut PySsizeT,
) -> c_int {
    let mut slicelen: PySsizeT = 0;
    unsafe { PySlice_GetIndicesEx(slice, length, start, stop, step, &raw mut slicelen) }
}

/// Clamped slice-component conversion shared by [`_PyEval_SliceIndex`] /
/// [`_PyEval_SliceIndexNotNone`]: CPython converts through
/// `PyNumber_AsSsize_t(v, NULL)`, which clamps out-of-range integers to
/// `PY_SSIZE_T_MIN`/`MAX` instead of raising.
unsafe fn slice_component_to_ssize(v: *mut PyObject, pi: *mut PySsizeT) -> c_int {
    let v = unsafe { crate::peek::Arg::new(v) };
    match component(&v, 0) {
        Some(x) => {
            unsafe { *pi = x };
            1
        }
        None => 0,
    }
}

/// CPython's `_PyEval_SliceIndex` (`Python/ceval.c`): extract one slice
/// component into a `Py_ssize_t`, leaving `*pi` untouched for `None`.
/// Returns 1 on success, 0 with an exception set on failure. Private,
/// but a documented part of the stable-in-practice extension surface:
/// lxml's `python.pxd` cimports it and `_isFullSlice`/`_findChildSlice`
/// call it for every explicit-step child slice — the missing symbol
/// lazily bound to NULL, so `del root[::-1]` jumped to address zero
/// (RFC 0075 WS9, lxml selftest lane, test_delslice_step_negative).
#[no_mangle]
pub unsafe extern "C" fn _PyEval_SliceIndex(v: *mut PyObject, pi: *mut PySsizeT) -> c_int {
    if v.is_null() || pi.is_null() {
        return 1;
    }
    if matches!(unsafe { crate::object::clone_object(v) }, Object::None) {
        return 1;
    }
    unsafe { slice_component_to_ssize(v, pi) }
}

/// CPython's `_PyEval_SliceIndexNotNone` (`Python/ceval.c`): same as
/// [`_PyEval_SliceIndex`] but `None` is a TypeError (used for
/// `__getslice__`-era components that must be present).
#[no_mangle]
pub unsafe extern "C" fn _PyEval_SliceIndexNotNone(v: *mut PyObject, pi: *mut PySsizeT) -> c_int {
    if v.is_null() || pi.is_null() {
        return 0;
    }
    if matches!(unsafe { crate::object::clone_object(v) }, Object::None) {
        crate::errors::set_type_error("slice indices must be integers or have an __index__ method");
        return 0;
    }
    unsafe { slice_component_to_ssize(v, pi) }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_LastResort() {
    // Placeholder export so tooling that scans for `_WeavePy_*`
    // symbols sees at least one even if the rest are stripped.
}
