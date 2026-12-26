//! Argument parsing — the non-variadic core that the C shim
//! ([`varargs.c`](../varargs.c)) calls into.
//!
//! `PyArg_ParseTuple` and friends are variadic; receiving varargs
//! in stable Rust is non-trivial, so we split the work:
//!
//! 1. The C shim parses the format string with a `va_list`, peels
//!    off each format unit, and calls the corresponding non-variadic
//!    Rust helper (`_WeavePy_Arg_Long`, `_WeavePy_Arg_Double`, etc.)
//!    with the destination pointer.
//! 2. The Rust helpers extract the value from the corresponding
//!    `PyObject *` slot and write it through the destination
//!    pointer, returning 0 on success or a negative number to
//!    signal a parse failure.

use crate::lock::GilMutex;
use std::os::raw::{c_char, c_int};
use std::ptr;

use num_traits::ToPrimitive;
use weavepy_vm::object::Object;

use crate::object::PyObject;

/// The items of `args`, a tuple of ours, as C stores them. They are
/// references the tuple owns, so one read from it is valid for as long as
/// the tuple is.
///
/// # Safety
/// `args` must be a live object, which isn't written to while the slice is
/// in use.
unsafe fn tuple_slots<'a>(args: *mut PyObject) -> Option<&'a [*mut PyObject]> {
    if unsafe { (*args).ob_type } != crate::types::PyTuple_Type.as_ptr()
        || !crate::object::is_weavepy_owned(args)
    {
        return None;
    }
    let n = unsafe { (*(args as *const crate::layout::PyVarObject)).ob_size }.max(0) as usize;
    let to = args as *const crate::layout::PyTupleObject;
    let base = unsafe { ptr::addr_of!((*to).ob_item) } as *const *mut PyObject;
    Some(unsafe { std::slice::from_raw_parts(base, n) })
}

/// Inspect a tuple `args` at index `i`. Returns null if out of
/// bounds (callers report a TypeError).
fn item_at(args: *mut PyObject, i: i32) -> *mut PyObject {
    if args.is_null() {
        return ptr::null_mut();
    }
    if let Some(items) = unsafe { tuple_slots(args) } {
        let item = items.get(i as usize).copied().unwrap_or(ptr::null_mut());
        if !item.is_null() {
            unsafe { crate::object::Py_IncRef(item) };
        }
        return item;
    }
    let obj = unsafe { crate::object::clone_object(args) };
    let item = match obj {
        Object::Tuple(items) => items.get(i as usize).cloned(),
        Object::List(rc) => rc.borrow().get(i as usize).cloned(),
        _ => None,
    };
    item.map_or(ptr::null_mut(), crate::object::into_owned)
}

/// Length of a tuple/list. -1 on type error.
fn args_len(args: *mut PyObject) -> i32 {
    if args.is_null() {
        return 0;
    }
    if let Some(items) = unsafe { tuple_slots(args) } {
        return items.len() as i32;
    }
    match unsafe { crate::object::clone_object(args) } {
        Object::Tuple(items) => items.len() as i32,
        Object::List(rc) => rc.borrow().len() as i32,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Length(args: *mut PyObject) -> c_int {
    args_len(args)
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Item(args: *mut PyObject, i: c_int) -> *mut PyObject {
    item_at(args, i)
}

/// Read a long-ish int from `arg` and write it through `dest`.
/// Returns 0 on success, -1 on type error.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Long(arg: *mut PyObject, dest: *mut i64) -> c_int {
    if arg.is_null() || dest.is_null() {
        return -1;
    }
    match unsafe { crate::object::clone_object(arg) } {
        Object::Int(i) => {
            unsafe { *dest = i };
            0
        }
        Object::Bool(b) => {
            unsafe { *dest = i64::from(b) };
            0
        }
        Object::Long(big) => match big.to_i64() {
            Some(v) => {
                unsafe { *dest = v };
                0
            }
            None => {
                crate::errors::set_overflow_error("Python int too large for C long");
                -1
            }
        },
        // CPython's integer format codes ('i'/'l'/'n'/'L'...) run the arg
        // through `PyLong_As*`, which coerces via `__index__` — so a numpy
        // integer scalar passed positionally is accepted. Mirror that.
        _ => match unsafe { crate::numbers::index_to_builtin_int(arg) } {
            Some(Object::Int(i)) => {
                unsafe { *dest = i };
                0
            }
            Some(Object::Bool(b)) => {
                unsafe { *dest = i64::from(b) };
                0
            }
            Some(Object::Long(big)) => match big.to_i64() {
                Some(v) => {
                    unsafe { *dest = v };
                    0
                }
                None => {
                    crate::errors::set_overflow_error("Python int too large for C long");
                    -1
                }
            },
            _ => -1,
        },
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Int(arg: *mut PyObject, dest: *mut c_int) -> c_int {
    let mut v: i64 = 0;
    if unsafe { _WeavePy_Arg_Long(arg, &raw mut v) } != 0 {
        return -1;
    }
    if !(c_int::MIN as i64..=c_int::MAX as i64).contains(&v) {
        crate::errors::set_overflow_error("int out of range");
        return -1;
    }
    unsafe { *dest = v as c_int };
    0
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Double(arg: *mut PyObject, dest: *mut f64) -> c_int {
    if arg.is_null() || dest.is_null() {
        return -1;
    }
    match unsafe { crate::object::clone_object(arg) } {
        Object::Float(f) => {
            unsafe { *dest = f };
            0
        }
        Object::Int(i) => {
            unsafe { *dest = i as f64 };
            0
        }
        Object::Long(big) => match crate::numbers::checked_big_to_double(&big) {
            Some(f) => {
                unsafe { *dest = f };
                0
            }
            None => -1,
        },
        Object::Bool(b) => {
            unsafe { *dest = f64::from(b as i32) };
            0
        }
        // CPython's 'd'/'f' format codes run the argument through
        // `PyFloat_AsDouble`, which honours the `nb_float`/`__float__`
        // (then `__index__`) protocol. Route the fallback through it so a
        // numpy `float64` scalar or a `float` subclass passed positionally
        // converts here exactly as under CPython instead of being rejected
        // outright — the "corr"/"quantile" style Cython paths in pandas
        // hand numpy floats straight to `PyArg_ParseTuple(…"d"…)`.
        _ => {
            let v = unsafe { crate::numbers::PyFloat_AsDouble(arg) };
            if v == -1.0 && crate::errors::pending().is_some() {
                return -1;
            }
            unsafe { *dest = v };
            0
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_String(
    arg: *mut PyObject,
    dest: *mut *const c_char,
) -> c_int {
    if arg.is_null() || dest.is_null() {
        return -1;
    }
    let p = unsafe { crate::strings::PyUnicode_AsUTF8(arg) };
    if p.is_null() {
        return -1;
    }
    unsafe { *dest = p };
    0
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_StringAndSize(
    arg: *mut PyObject,
    dest: *mut *const c_char,
    dest_len: *mut isize,
) -> c_int {
    if arg.is_null() || dest.is_null() {
        return -1;
    }
    // CPython's `s#` accepts a str (UTF-8, true byte length — embedded
    // NULs included) *or* any read-only bytes-like object; a rejected
    // argument raises the buffer protocol's canonical TypeError. pandas'
    // ujson `ujson_loads(None)` asserts that exact message.
    match unsafe { crate::object::clone_object(arg) } {
        Object::Str(_) => {
            let mut sz: isize = 0;
            let p = unsafe { crate::strings::PyUnicode_AsUTF8AndSize(arg, &raw mut sz) };
            if p.is_null() {
                return -1;
            }
            unsafe {
                *dest = p;
                *dest_len = sz;
            }
            0
        }
        Object::Bytes(b) => {
            let mut bytes: Vec<u8> = b.to_vec();
            bytes.push(0);
            let leaked: Box<[u8]> = bytes.into_boxed_slice();
            let n = leaked.len() - 1;
            unsafe {
                *dest = Box::leak(leaked).as_ptr() as *const c_char;
                *dest_len = n as isize;
            }
            0
        }
        Object::ByteArray(b) => {
            let mut bytes: Vec<u8> = b.borrow().to_vec();
            bytes.push(0);
            let leaked: Box<[u8]> = bytes.into_boxed_slice();
            let n = leaked.len() - 1;
            unsafe {
                *dest = Box::leak(leaked).as_ptr() as *const c_char;
                *dest_len = n as isize;
            }
            0
        }
        other => {
            crate::errors::set_type_error(format!(
                "a bytes-like object is required, not '{}'",
                other.type_name()
            ));
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Object(
    arg: *mut PyObject,
    dest: *mut *mut PyObject,
) -> c_int {
    if arg.is_null() || dest.is_null() {
        return -1;
    }
    // CPython's `O` conversion stores a **borrowed** reference — no
    // incref. The borrow's lifetime is guaranteed by the tether the
    // parse loop attaches to the fetched item (see
    // [`_WeavePy_Arg_Tether`]): the item stays alive until the args
    // tuple / kwargs dict it came from is released after the C call,
    // exactly CPython's contract. The old unconditional `Py_IncRef`
    // here leaked one C reference per `O` unit parsed — every VM
    // object that ever crossed `PyArg_ParseTuple` was pinned immortal
    // (its identity box never hit refcount zero), which inflated
    // `sys.getrefcount` and broke pandas' CoW refcount probes.
    unsafe {
        *dest = arg;
    }
    0
}

/// Number of live tethered references across all owners. Lets the free
/// paths skip the map lookup entirely when nothing is tethered.
static TETHER_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// owner pointer → references owned *by* that owner's C lifetime.
/// See [`_WeavePy_Arg_Tether`].
static TETHERED: GilMutex<Tethers> = GilMutex::new(Tethers {
    few: Vec::new(),
    many: None,
});

/// How many references [`Tethers::few`] has at most.
const FEW: usize = 24;

struct Tethers {
    /// The owner and the reference, in order: what the calls under way have.
    few: Vec<(usize, usize)>,
    /// Those that came when there was no more room.
    many: Option<weavepy_vm::fasthash::FxHashMap<usize, Vec<usize>>>,
}

impl Tethers {
    fn add(&mut self, owner: usize, arg: usize) {
        if self.few.len() < FEW {
            self.few.push((owner, arg));
            return;
        }
        self.many
            .get_or_insert_with(Default::default)
            .entry(owner)
            .or_default()
            .push(arg);
    }

    /// The next reference to release for `owner`.
    fn take(&mut self, owner: usize) -> Option<usize> {
        if let Some(i) = self.few.iter().position(|&(of, _)| of == owner) {
            return Some(self.few.remove(i).1);
        }
        let many = self.many.as_mut()?;
        let rest = many.get_mut(&owner)?;
        let arg = rest.pop();
        if rest.is_empty() {
            many.remove(&owner);
            if many.is_empty() {
                self.many = None;
            }
        }
        arg
    }
}

/// Transfer ownership of one reference on `arg` to `owner`'s C lifetime
/// (RFC 0047, wave 5). The parse loop fetches each argument with a new
/// reference (`_WeavePy_Arg_Item` mints/increfs a box); a format unit
/// like `O` then stores the pointer *borrowed*, per CPython. CPython's
/// borrow is backed by the args tuple, which owns its items for the
/// whole call; our fetched box may be a *fresh* mint the tuple mirror
/// does not own, so dropping the fetch reference immediately could free
/// the box while the extension still holds the borrowed pointer.
/// Tethering parks that reference on the owner (the args tuple, kwargs
/// dict, or a group's sequence element) and releases it when the
/// owner's own C reference count reaches zero — the exact lifetime
/// CPython gives the borrow.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Tether(owner: *mut PyObject, arg: *mut PyObject) {
    if arg.is_null() {
        return;
    }
    if owner.is_null() {
        // No owner to pin the borrow to: keep the old behaviour of
        // releasing the fetch reference immediately.
        unsafe { crate::object::Py_DecRef(arg) };
        return;
    }
    // A tuple's own item needs no other reference.
    if unsafe { tuple_slots(owner) }.is_some_and(|items| items.contains(&arg)) {
        unsafe { crate::object::Py_DecRef(arg) };
        return;
    }
    let Ok(mut guard) = TETHERED.lock() else {
        return;
    };
    guard.add(owner as usize, arg as usize);
    TETHER_COUNT.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Release every reference tethered to `owner` (called by the box and
/// mirror free paths). The entries are moved out before any decref runs
/// — a decref can recurse into a free path, which would otherwise
/// deadlock on the mutex.
#[inline]
pub(crate) fn drop_tethered(owner: *mut PyObject) {
    if TETHER_COUNT.load(std::sync::atomic::Ordering::Acquire) != 0 {
        drop_tethered_slow(owner);
    }
}

fn drop_tethered_slow(owner: *mut PyObject) {
    loop {
        let taken = match TETHERED.lock() {
            Ok(mut t) => t.take(owner as usize),
            Err(_) => None,
        };
        let Some(p) = taken else {
            return;
        };
        TETHER_COUNT.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        unsafe { crate::object::Py_DecRef(p as *mut PyObject) };
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Bool(arg: *mut PyObject, dest: *mut c_int) -> c_int {
    if arg.is_null() || dest.is_null() {
        return -1;
    }
    let v = unsafe { crate::abstract_::PyObject_IsTrue(arg) };
    if v < 0 {
        return -1;
    }
    unsafe { *dest = v };
    0
}

/// Lookup `kwargs[key]` (returning a new reference) or NULL when
/// either `kwargs` is NULL or the key is absent. Used by the
/// kw-aware C shim to bind named arguments.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Kwargs_Pop(
    kwargs: *mut PyObject,
    key: *const c_char,
) -> *mut PyObject {
    if kwargs.is_null() || key.is_null() {
        return ptr::null_mut();
    }
    let Ok(key) = unsafe { std::ffi::CStr::from_ptr(key) }.to_str() else {
        return ptr::null_mut();
    };
    let result = match &*unsafe { crate::peek::Arg::new(kwargs) } {
        Object::Dict(d) => d.borrow().get(&weavepy_vm::object::StrKey(key)).cloned(),
        _ => None,
    };
    result.map_or(ptr::null_mut(), crate::object::into_owned)
}

/// The items of `args`, which stay as long as `args` does, or NULL when they
/// aren't there to be read (`_WeavePy_Arg_Item` finds them then).
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Slots(args: *mut PyObject) -> *const *mut PyObject {
    if args.is_null() {
        return ptr::null();
    }
    unsafe { tuple_slots(args) }.map_or(ptr::null(), <[*mut PyObject]>::as_ptr)
}

/// Look every keyword of `kwargs` up in the `n` names of `kwlist`: `found`
/// gets, for each name, what `kwargs` has under it, or NULL. The references
/// are `kwargs`' own, as those tethered to it are. Answers 0, with `found`
/// as it was, if `kwargs` isn't a dictionary of ours.
///
/// # Safety
/// `kwlist` must have `n` names, and `found` room for as many.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Kwargs_Match(
    kwargs: *mut PyObject,
    kwlist: *const *const c_char,
    n: c_int,
    found: *mut *mut PyObject,
) -> c_int {
    let kw = unsafe { crate::peek::Arg::new(kwargs) };
    let Object::Dict(d) = &*kw else {
        return 0;
    };
    let n = n as usize;
    // SAFETY: the caller's arrays.
    let names = unsafe { std::slice::from_raw_parts(kwlist, n) };
    let found = unsafe { std::slice::from_raw_parts_mut(found, n) };
    found.fill(ptr::null_mut());
    // (Calls mostly give their keywords in the order that the names have.)
    let mut next = 0;
    for (key, value) in d.borrow().iter() {
        let Object::Str(key) = &key.0 else {
            continue;
        };
        let key = key.as_bytes();
        let at = (next..n).chain(0..next).find(|&i| {
            // SAFETY: a name, which ends in a NUL.
            unsafe { is_text(names[i], key) }
        });
        // (An empty name is that of an argument with no keyword.)
        let Some(at) = at.filter(|_| !key.is_empty()) else {
            continue;
        };
        found[at] = match crate::mirror::immortal_box(value) {
            Some(p) => p,
            None => {
                let p = crate::object::into_owned(value.clone());
                unsafe { _WeavePy_Arg_Tether(kwargs, p) };
                p
            }
        };
        next = at + 1;
    }
    1
}

/// Whether the C string `text` is `key`.
///
/// # Safety
/// `text` must be a string that ends in a NUL.
#[inline]
unsafe fn is_text(text: *const c_char, key: &[u8]) -> bool {
    let text = text.cast::<u8>();
    for (i, &c) in key.iter().enumerate() {
        // SAFETY: what is before it is no NUL, being equal to `key`'s: a NUL
        // in `key` itself ends the walk, as `text`'s own is no more read past.
        let t = unsafe { *text.add(i) };
        if t != c || t == 0 {
            return false;
        }
    }
    unsafe { *text.add(key.len()) == 0 }
}

/// Count how many kwargs are still present (used for error
/// reporting when extra keywords arrive).
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Kwargs_Len(kwargs: *mut PyObject) -> c_int {
    if kwargs.is_null() {
        return 0;
    }
    match &*unsafe { crate::peek::Arg::new(kwargs) } {
        Object::Dict(d) => d.borrow().len() as c_int,
        _ => 0,
    }
}

thread_local! {
    /// The key that `_WeavePy_Kwargs_KeyAt` gave last.
    static LAST_KEY: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Iterate `kwargs` and return the i'th key as a borrowed C string.
/// Returns NULL when the index is out of range or when the key isn't
/// a string. Used by the C shim to detect "unexpected keyword
/// argument"; the text lasts until the thread's next call.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Kwargs_KeyAt(kwargs: *mut PyObject, i: c_int) -> *const c_char {
    if kwargs.is_null() {
        return ptr::null();
    }
    match unsafe { crate::object::clone_object(kwargs) } {
        Object::Dict(d) => {
            let borrowed = d.borrow();
            let entry = borrowed.iter().nth(i as usize);
            match entry {
                Some((k, _)) => match &k.0 {
                    Object::Str(s) => LAST_KEY.with(|last| {
                        let mut last = last.borrow_mut();
                        last.clear();
                        last.extend_from_slice(s.as_bytes());
                        last.push(0);
                        last.as_ptr().cast::<c_char>()
                    }),
                    _ => ptr::null(),
                },
                None => ptr::null(),
            }
        }
        _ => ptr::null(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Arg_Buffer(
    arg: *mut PyObject,
    buffer: *mut *mut c_char,
    length: *mut isize,
) -> c_int {
    if arg.is_null() {
        return -1;
    }
    match unsafe { crate::object::clone_object(arg) } {
        Object::Bytes(b) => {
            let mut bytes: Vec<u8> = b.to_vec();
            bytes.push(0);
            let leaked: Box<[u8]> = bytes.into_boxed_slice();
            let ptr_ = leaked.as_ptr() as *mut c_char;
            let len = leaked.len() - 1;
            std::mem::forget(leaked);
            unsafe {
                *buffer = ptr_;
                if !length.is_null() {
                    *length = len as isize;
                }
            }
            0
        }
        _ => {
            crate::errors::set_type_error("a bytes-like object is required");
            -1
        }
    }
}

// `PyArg_VaParse` is provided by the C shim; the Rust side
// declares the symbol so other Rust code can refer to it without a
// `#[link]` cycle.
extern "C" {
    pub fn PyArg_ParseTuple(args: *mut PyObject, fmt: *const c_char, ...) -> c_int;
    pub fn PyArg_ParseTupleAndKeywords(
        args: *mut PyObject,
        kwargs: *mut PyObject,
        fmt: *const c_char,
        kwlist: *mut *mut c_char,
        ...
    ) -> c_int;
    pub fn PyArg_VaParse(
        args: *mut PyObject,
        fmt: *const c_char,
        va: *mut std::ffi::c_void,
    ) -> c_int;
    pub fn PyArg_VaParseTupleAndKeywords(
        args: *mut PyObject,
        kwargs: *mut PyObject,
        fmt: *const c_char,
        kwlist: *mut *mut c_char,
        va: *mut std::ffi::c_void,
    ) -> c_int;
    pub fn PyArg_Parse(args: *mut PyObject, fmt: *const c_char, ...) -> c_int;
    pub fn PyArg_UnpackTuple(
        args: *mut PyObject,
        name: *const c_char,
        min_count: isize,
        max_count: isize,
        ...
    ) -> c_int;
    pub fn Py_BuildValue(fmt: *const c_char, ...) -> *mut PyObject;
    pub fn Py_VaBuildValue(fmt: *const c_char, va: *mut std::ffi::c_void) -> *mut PyObject;
    pub fn PyUnicode_FromFormat(fmt: *const c_char, ...) -> *mut PyObject;
    pub fn PyUnicode_FromFormatV(fmt: *const c_char, va: *mut std::ffi::c_void) -> *mut PyObject;
    pub fn PyErr_Format(ty: *mut PyObject, fmt: *const c_char, ...) -> *mut PyObject;
    pub fn PyErr_FormatV(
        ty: *mut PyObject,
        fmt: *const c_char,
        va: *mut std::ffi::c_void,
    ) -> *mut PyObject;
    pub fn PyObject_CallFunction(callable: *mut PyObject, fmt: *const c_char, ...)
        -> *mut PyObject;
    pub fn PyObject_CallMethod(
        target: *mut PyObject,
        name: *const c_char,
        fmt: *const c_char,
        ...
    ) -> *mut PyObject;
    pub fn PyObject_CallMethodObjArgs(
        target: *mut PyObject,
        name: *mut PyObject,
        ...
    ) -> *mut PyObject;
    pub fn PyObject_CallFunctionObjArgs(callable: *mut PyObject, ...) -> *mut PyObject;
    pub fn PyTuple_Pack(n: isize, ...) -> *mut PyObject;
}

// ---------- helpers used by the shim's Py_BuildValue ----------

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_None() -> *mut PyObject {
    unsafe { crate::object::Py_IncRef(crate::singletons::none_ptr()) };
    crate::singletons::none_ptr()
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_FromI64(v: i64) -> *mut PyObject {
    crate::object::into_owned(Object::Int(v))
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_FromU64(v: u64) -> *mut PyObject {
    if v <= i64::MAX as u64 {
        crate::object::into_owned(Object::Int(v as i64))
    } else {
        crate::object::into_owned(Object::Long(weavepy_vm::sync::Rc::new(
            num_bigint::BigInt::from(v),
        )))
    }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_FromDouble(v: f64) -> *mut PyObject {
    crate::object::into_owned(Object::Float(v))
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_FromString(s: *const c_char) -> *mut PyObject {
    if s.is_null() {
        unsafe { crate::object::Py_IncRef(crate::singletons::none_ptr()) };
        return crate::singletons::none_ptr();
    }
    unsafe { crate::strings::PyUnicode_FromString(s) }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_FromStringAndSize(
    s: *const c_char,
    n: isize,
) -> *mut PyObject {
    unsafe { crate::strings::PyUnicode_FromStringAndSize(s, n) }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_FromBytesAndSize(
    s: *const c_char,
    n: isize,
) -> *mut PyObject {
    unsafe { crate::strings::PyBytes_FromStringAndSize(s, n) }
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_TupleFromArray(
    n: isize,
    items: *const *mut PyObject,
) -> *mut PyObject {
    if n < 0 {
        return ptr::null_mut();
    }
    if (1..=crate::bare::FEW as isize).contains(&n) {
        // (The references go into the tuple.)
        let (t, slots) = crate::bare::unfilled(n as usize);
        for i in 0..n as usize {
            unsafe {
                let mut item = *items.add(i);
                if item.is_null() {
                    item = crate::singletons::none_ptr();
                    crate::object::Py_IncRef(item);
                }
                *slots.add(i) = item;
            }
        }
        return t;
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let p = unsafe { *items.add(i as usize) };
        let obj = if p.is_null() {
            Object::None
        } else {
            unsafe { crate::object::clone_object(p) }
        };
        if !p.is_null() {
            // The shim hands us references it has already
            // incremented; we balance them out here so the
            // resulting tuple ends with the canonical refcount.
            unsafe { crate::object::Py_DecRef(p) };
        }
        out.push(obj);
    }
    crate::object::into_owned(Object::new_tuple(out))
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_ListFromArray(
    n: isize,
    items: *const *mut PyObject,
) -> *mut PyObject {
    if n < 0 {
        return ptr::null_mut();
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let p = unsafe { *items.add(i as usize) };
        let obj = if p.is_null() {
            Object::None
        } else {
            unsafe { crate::object::clone_object(p) }
        };
        if !p.is_null() {
            unsafe { crate::object::Py_DecRef(p) };
        }
        out.push(obj);
    }
    crate::object::into_owned(Object::new_list(out))
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Build_DictFromArrays(
    n: isize,
    keys: *const *mut PyObject,
    values: *const *mut PyObject,
) -> *mut PyObject {
    if n < 0 {
        return ptr::null_mut();
    }
    let dict = crate::object::into_owned(Object::new_dict());
    for i in 0..n {
        let k = unsafe { *keys.add(i as usize) };
        let v = unsafe { *values.add(i as usize) };
        unsafe {
            crate::containers::PyDict_SetItem(dict, k, v);
            crate::object::Py_DecRef(k);
            crate::object::Py_DecRef(v);
        }
    }
    dict
}

#[no_mangle]
pub unsafe extern "C" fn _WeavePy_Format_Set(ty: *mut PyObject, msg: *const c_char, len: isize) {
    let s = if msg.is_null() {
        String::new()
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(msg as *const u8, len.max(0) as usize) };
        if unsafe { crate::errors::raise_kept(ty, Some(bytes)) } {
            return;
        }
        String::from_utf8_lossy(bytes).into_owned()
    };
    let cls = if ty.is_null() {
        Some(
            weavepy_vm::builtin_types::builtin_types()
                .runtime_error
                .clone(),
        )
    } else {
        match unsafe { crate::object::clone_object(ty) } {
            Object::Type(t) => Some(t),
            Object::Instance(inst) => Some(inst.cls()),
            _ => None,
        }
    };
    // CPython's `_PyErr_SetObject` rejects a non-exception class with
    // SystemError (test_capi.test_exceptions test_format:
    // `PyErr_Format(list, ...)`); passing it through would raise a
    // bare `list` "exception" and corrupt the pending-error channel.
    if let Some(t) = &cls {
        if !t.is_subclass_of(&weavepy_vm::builtin_types::builtin_types().base_exception) {
            let msg = format!(
                "_PyErr_SetObject: exception {} is not a BaseException subclass",
                t.name
            );
            crate::errors::set_pending(
                Some(
                    weavepy_vm::builtin_types::builtin_types()
                        .system_error
                        .clone(),
                ),
                Object::from_str(msg),
            );
            return;
        }
    }
    crate::errors::set_pending(cls, Object::from_str(s));
}
