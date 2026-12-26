//! RFC 0047 (wave 5): the CPython 3.13 C-API leaf tail that
//! **Cython-generated** extensions (and pandas, which is ~70% Cython)
//! link but that waves 1-4 had not yet exported.
//!
//! These were found the same way wave 4 found numpy's tail: diff the
//! undefined `Py*`/`_Py*` symbols of a Cython-generated
//! `*.cpython-313-*.so` (`nm -u`) against the symbols the host binary
//! already exports. Cython's `Cython/Utility/*.c` runtime leans on a
//! characteristic cluster of helpers — the "optional attribute" probes
//! (`PyObject_GetOptionalAttr*`), the fast method-call path
//! (`_PyObject_GetMethod` + `PyObject_CallMethodOneArg`), the interned
//! string fast-compare (`PyUnicode_EqualToUTF8*`), the presized-dict
//! constructor (`_PyDict_NewPresized`), the in-body `__dict__` pointer
//! (`_PyObject_GetDictPtr`), and the relative-import entry
//! (`PyImport_ImportModuleLevelObject`).
//!
//! Every function here is a thin delegator onto the wave-1/2/3 surface
//! (`crate::abstract_`, `crate::containers`, `crate::numbers`,
//! `crate::strings`, `crate::module`) or a sound no-op under WeavePy's
//! object model. None introduces new behaviour; they exist so a stock
//! Cython `.so` *links and runs*.

#![allow(clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_ulong, c_void};
use std::collections::HashMap;
use std::ptr;

use weavepy_vm::object::Object;
use weavepy_vm::shared_value::SharedStr;
use weavepy_vm::types::TypeObject;

use crate::object::PyObject;
use crate::types::PyTypeObject;

// ---------------------------------------------------------------------------
// Instance `__dict__` access
// ---------------------------------------------------------------------------

/// `_PyObject_GetDictPtr(obj)` — pointer to the in-body `__dict__` slot.
///
/// WeavePy keeps an instance's `__dict__` in a managed Rust cell, not at a
/// fixed `tp_dictoffset` inside the object body, so there is no in-body
/// `PyObject **dictptr` to hand back. CPython itself returns NULL for any
/// type with `tp_dictoffset == 0`, and every caller — Cython's
/// `__Pyx_GetAttr` / `__Pyx_PyObject_GetAttrStr`, CPython's own
/// `_PyObject_GenericGetAttrWithDict` — treats NULL as "no fast dict" and
/// falls back to `tp_getattro` / `PyObject_GenericGetAttr`, which WeavePy
/// services correctly. (A faithful in-body `tp_dictoffset` dict is a
/// documented wave-5 Non-goal.)
#[no_mangle]
pub extern "C" fn _PyObject_GetDictPtr(_obj: *mut PyObject) -> *mut *mut PyObject {
    ptr::null_mut()
}

// ---------------------------------------------------------------------------
// Optional attribute / item probes (CPython 3.13 additions)
// ---------------------------------------------------------------------------

/// Shared tail for the `*Optional*` probes: a present value is handed back
/// (1); on failure only the probe's designated "absent" exception
/// (`AttributeError` / `KeyError`) is suppressed and reported as 0 — any
/// other pending exception propagates as -1 with the error left pending
/// (RFC 0069 WS5; see `errors::optional_probe_failure`).
unsafe fn optional_result(
    v: *mut PyObject,
    result: *mut *mut PyObject,
    suppressed: &weavepy_vm::sync::Rc<weavepy_vm::types::TypeObject>,
) -> c_int {
    if !v.is_null() {
        if !result.is_null() {
            unsafe { *result = v };
        } else {
            unsafe { crate::object::Py_DecRef(v) };
        }
        return 1;
    }
    if !result.is_null() {
        unsafe { *result = ptr::null_mut() };
    }
    crate::errors::optional_probe_failure(suppressed)
}

#[no_mangle]
pub unsafe extern "C" fn PyObject_GetOptionalAttrString(
    obj: *mut PyObject,
    name: *const c_char,
    result: *mut *mut PyObject,
) -> c_int {
    let (found, v) = match unsafe { crate::abstract_::probe_attr_text(obj, name) } {
        crate::abstract_::Probe::Found(v) => (1, v),
        crate::abstract_::Probe::Missing => (0, ptr::null_mut()),
        crate::abstract_::Probe::Raised => (-1, ptr::null_mut()),
        crate::abstract_::Probe::Unknown => (2, ptr::null_mut()),
    };
    if found != 2 {
        if !result.is_null() {
            unsafe { *result = v };
        } else if !v.is_null() {
            unsafe { crate::object::Py_DecRef(v) };
        }
        return found;
    }
    let v = unsafe { crate::abstract_::PyObject_GetAttrString(obj, name) };
    unsafe {
        optional_result(
            v,
            result,
            &weavepy_vm::builtin_types::builtin_types().attribute_error,
        )
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyMapping_GetOptionalItem(
    obj: *mut PyObject,
    key: *mut PyObject,
    result: *mut *mut PyObject,
) -> c_int {
    let v = unsafe { crate::abstract_::PyObject_GetItem(obj, key) };
    unsafe {
        optional_result(
            v,
            result,
            &weavepy_vm::builtin_types::builtin_types().key_error,
        )
    }
}

/// `PyMapping_HasKeyWithError(o, key)` (3.13): `1` or `0`, or `-1` with the
/// exception set where the lookup raises anything but `KeyError`.
#[no_mangle]
pub unsafe extern "C" fn PyMapping_HasKeyWithError(o: *mut PyObject, key: *mut PyObject) -> c_int {
    let mut found = std::ptr::null_mut();
    let r = unsafe { PyMapping_GetOptionalItem(o, key, &mut found) };
    if !found.is_null() {
        unsafe { crate::object::Py_DecRef(found) };
    }
    r
}

/// [`PyMapping_HasKeyWithError`] by a C string.
#[no_mangle]
pub unsafe extern "C" fn PyMapping_HasKeyStringWithError(
    o: *mut PyObject,
    key: *const c_char,
) -> c_int {
    let mut found = std::ptr::null_mut();
    let r = unsafe { PyMapping_GetOptionalItemString(o, key, &mut found) };
    if !found.is_null() {
        unsafe { crate::object::Py_DecRef(found) };
    }
    r
}

/// `PyObject_HasAttrStringWithError(o, name)` (3.13): `PyObject_HasAttrString`
/// with `-1`, the exception set, where the lookup raises anything but
/// `AttributeError`.
#[no_mangle]
pub unsafe extern "C" fn PyObject_HasAttrStringWithError(
    o: *mut PyObject,
    name: *const c_char,
) -> c_int {
    let mut found = std::ptr::null_mut();
    let r = unsafe { PyObject_GetOptionalAttrString(o, name, &mut found) };
    if !found.is_null() {
        unsafe { crate::object::Py_DecRef(found) };
    }
    r
}

#[no_mangle]
pub unsafe extern "C" fn PyMapping_GetOptionalItemString(
    obj: *mut PyObject,
    key: *const c_char,
    result: *mut *mut PyObject,
) -> c_int {
    let v = unsafe { crate::abstract_::PyMapping_GetItemString(obj, key) };
    unsafe {
        optional_result(
            v,
            result,
            &weavepy_vm::builtin_types::builtin_types().key_error,
        )
    }
}

// ---------------------------------------------------------------------------
// Fast method call path
// ---------------------------------------------------------------------------

/// `_PyObject_GetMethod(obj, name, *method)` — the fast method-load path.
///
/// CPython returns 1 when `name` resolves to an *unbound* method on the
/// type (so the caller invokes it with `obj` as the first argument) and 0
/// when it is an ordinary (already-bound) attribute. WeavePy resolves the
/// attribute through the VM's binding protocol, which yields a value that
/// is *already* callable with the user arguments — so the universally
/// correct answer is 0 ("bound"): `*method` is the bound attribute and the
/// caller invokes `(*method)(args...)`. Cython's `__Pyx_PyObject_GetMethod`
/// handles both return values, so this is sound (it just never takes the
/// micro-optimised unbound branch).
#[no_mangle]
pub unsafe extern "C" fn _PyObject_GetMethod(
    obj: *mut PyObject,
    name: *mut PyObject,
    method: *mut *mut PyObject,
) -> c_int {
    let v = unsafe { crate::abstract_::PyObject_GetAttr(obj, name) };
    if !method.is_null() {
        unsafe { *method = v };
    } else if !v.is_null() {
        unsafe { crate::object::Py_DecRef(v) };
    }
    0
}

/// `PyObject_CallMethodOneArg(self, name, arg)` — `self.name(arg)`.
#[no_mangle]
pub unsafe extern "C" fn PyObject_CallMethodOneArg(
    self_: *mut PyObject,
    name: *mut PyObject,
    arg: *mut PyObject,
) -> *mut PyObject {
    let meth = unsafe { crate::abstract_::PyObject_GetAttr(self_, name) };
    if meth.is_null() {
        return ptr::null_mut();
    }
    let r = unsafe { crate::abstract_::PyObject_CallOneArg(meth, arg) };
    unsafe { crate::object::Py_DecRef(meth) };
    r
}

// ---------------------------------------------------------------------------
// Dict / number tail
// ---------------------------------------------------------------------------

/// `_PyDict_NewPresized(minused)` — a private hint-sized constructor.
/// WeavePy's dict grows on demand, so the presize hint is informational.
#[no_mangle]
pub unsafe extern "C" fn _PyDict_NewPresized(_minused: isize) -> *mut PyObject {
    unsafe { crate::containers::PyDict_New() }
}

/// `PyLong_AsInt(obj)` — the 3.13 public spelling of the bounds-checked
/// `int` conversion Cython reaches for (`__Pyx_PyInt_As_int`).
#[no_mangle]
pub unsafe extern "C" fn PyLong_AsInt(obj: *mut PyObject) -> c_int {
    let mut overflow = 0;
    let v = unsafe { crate::numbers::PyLong_AsLongAndOverflow(obj, &raw mut overflow) };
    // (`v` is 64 bits wide on every platform, unlike C's `long`.)
    if overflow != 0 || c_int::try_from(v).is_err() {
        crate::errors::set_overflow_error("Python int too large to convert to C int");
        return -1;
    }
    v as c_int
}

// ---------------------------------------------------------------------------
// Import tail
// ---------------------------------------------------------------------------

/// `PyImport_ImportModuleLevelObject(name, globals, locals, fromlist, level)`
/// — the entry point behind Cython's `__Pyx_Import` and CPython's `import`
/// statement.
///
/// It's the VM's own, so what is imported, which errors are passed on, and
/// what comes back are the statement's.
#[no_mangle]
pub unsafe extern "C" fn PyImport_ImportModuleLevelObject(
    name: *mut PyObject,
    globals: *mut PyObject,
    _locals: *mut PyObject,
    fromlist: *mut PyObject,
    level: c_int,
) -> *mut PyObject {
    crate::interp::ensure_initialised();
    if name.is_null() {
        crate::errors::set_value_error("Empty module name");
        return ptr::null_mut();
    }
    let name = match unsafe { crate::object::clone_object(name) } {
        Object::Str(s) => s,
        _ => {
            crate::errors::set_type_error("module name must be a string");
            return ptr::null_mut();
        }
    };
    let Ok(level) = u32::try_from(level) else {
        crate::errors::set_value_error("level must be >= 0");
        return ptr::null_mut();
    };
    let globals = if globals.is_null() {
        None
    } else {
        match unsafe { crate::object::clone_object(globals) } {
            Object::Dict(d) => Some(d),
            Object::Module(m) => Some(m.dict.clone()),
            _ if level == 0 => None,
            _ => {
                crate::errors::set_type_error("globals must be a dict");
                return ptr::null_mut();
            }
        }
    };
    if globals.is_none() && level > 0 {
        crate::errors::set_key_error(Object::from_static("'__name__' not in globals"));
        return ptr::null_mut();
    }
    let globals = globals.unwrap_or_default();
    let fromlist = if fromlist.is_null() {
        Object::None
    } else {
        unsafe { crate::object::clone_object(fromlist) }
    };
    match crate::interp::with_interp_mut(|i| i.import_level(&name, &fromlist, level, &globals)) {
        Some(Ok(module)) => crate::object::into_owned(module),
        Some(Err(err)) => {
            crate::module::install_runtime_error(err);
            ptr::null_mut()
        }
        None => {
            crate::errors::set_runtime_error("import: no active interpreter");
            ptr::null_mut()
        }
    }
}

/// `PyImport_ImportModuleLevel(name, globals, locals, fromlist, level)` —
/// the `const char *name` spelling of the same entry point. mypyc-compiled
/// wheels (charset_normalizer's `md`/`cd` speedups) call this one from
/// their module init; on macOS the extension links with
/// `-undefined dynamic_lookup`, so a missing export doesn't fail `dlopen`
/// — the first call jumps to NULL and the process dies with SIGSEGV.
#[no_mangle]
pub unsafe extern "C" fn PyImport_ImportModuleLevel(
    name: *const c_char,
    globals: *mut PyObject,
    locals: *mut PyObject,
    fromlist: *mut PyObject,
    level: c_int,
) -> *mut PyObject {
    let name_obj = unsafe { crate::strings::PyUnicode_FromString(name) };
    if name_obj.is_null() {
        return ptr::null_mut();
    }
    let module =
        unsafe { PyImport_ImportModuleLevelObject(name_obj, globals, locals, fromlist, level) };
    unsafe { crate::object::Py_DecRef(name_obj) };
    module
}

// ---------------------------------------------------------------------------
// Type MRO lookup
// ---------------------------------------------------------------------------

/// Dedup cache for [`_PyType_Lookup`] results, keyed by
/// `(type pointer, attribute name)`. CPython's `_PyType_Lookup` returns a
/// *borrowed* reference owned by the type's (immortal) MRO cache, so callers
/// `Py_INCREF`/`Py_DECREF` around their use and never free the base
/// reference. WeavePy has no such C-level descriptor table, so we mint one
/// box per `(type, name)` and keep it here: that both honours the borrowed
/// contract (no per-call leak on the method-call fast path that calls this)
/// and gives the pointer identity stability `__Pyx_setup_reduce` compares on.
/// Entries live for the process (types are immortal), and one that a store
/// on the class has overtaken is replaced when it's next asked for.
///
/// `last` is ahead of `known`: the answers given last, each for as long as
/// its class's attribute version stands.
struct TypeLookups {
    last: Vec<Option<LastLookup>>,
    known: Option<HashMap<(usize, String), usize>>,
}

struct LastLookup {
    ty: usize,
    version: u64,
    name: SharedStr,
    /// Null for a name that no class of the type's MRO has.
    found: usize,
}

const LAST_LOOKUPS: usize = 512;

static TYPE_LOOKUPS: crate::lock::GilMutex<TypeLookups> = crate::lock::GilMutex::new(TypeLookups {
    last: Vec::new(),
    known: None,
});

/// The place in [`TypeLookups::last`] of `name` on the type at `ty`.
#[inline]
fn last_lookup_at(ty: usize, name: &[u8]) -> usize {
    let n = name.len();
    let (a, b, c) = match n {
        0 => (0, 0, 0),
        _ => (name[n / 2], name[n - 1], name[n / 4]),
    };
    let mix = (ty >> 4)
        ^ (ty >> 13)
        ^ (n * 37)
        ^ (usize::from(a) << 1)
        ^ (usize::from(b) << 4)
        ^ (usize::from(c) << 2);
    mix % LAST_LOOKUPS
}

/// `_PyType_Lookup(type, name)` — walk `type`'s MRO for `name`, returning the
/// raw descriptor (no `__get__` binding) as a borrowed reference, or NULL
/// (no error set) when absent. Delegates to the VM's `TypeObject::lookup`,
/// which is the faithful MRO walk.
#[no_mangle]
pub unsafe extern "C" fn _PyType_Lookup(
    tp: *mut PyTypeObject,
    name: *mut PyObject,
) -> *mut PyObject {
    if tp.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    let name = unsafe { crate::peek::Arg::new(name) };
    let Object::Str(name) = &*name else {
        return ptr::null_mut();
    };
    let own;
    let class = match unsafe { crate::types::bridge_ref(tp) } {
        Some(class) => class,
        None => match unsafe { crate::object::clone_object(tp as *mut PyObject) } {
            Object::Type(t) => {
                own = t;
                &own
            }
            _ => return ptr::null_mut(),
        },
    };
    unsafe { type_lookup(tp, class, name) }
}

/// [`_PyType_Lookup`] on `class`, the VM's of the type at `tp`.
///
/// # Safety
/// `tp` must be live.
pub(crate) unsafe fn type_lookup(
    tp: *mut PyTypeObject,
    class: &TypeObject,
    name: &SharedStr,
) -> *mut PyObject {
    // (What's kept may be a plain value, so a store on the class has to
    // move the version.)
    let version = class.attr_version.get();
    let at = last_lookup_at(tp as usize, name.as_bytes());
    if let Ok(t) = TYPE_LOOKUPS.lock() {
        if let Some(Some(l)) = t.last.get(at) {
            if l.ty == tp as usize
                && l.version == version
                && (version != 0 || class.flags.is_builtin)
                && l.name.as_bytes() == name.as_bytes()
            {
                return l.found as *mut PyObject;
            }
        }
    }
    unsafe { type_lookup_miss(tp, class, name, version, at) }
}

/// [`_PyType_Lookup`] of a name that [`TypeLookups::last`] doesn't have.
#[inline(never)]
unsafe fn type_lookup_miss(
    tp: *mut PyTypeObject,
    class: &TypeObject,
    name: &SharedStr,
    version: u64,
    at: usize,
) -> *mut PyObject {
    let found = class.lookup(name);
    if env_flag!("WEAVEPY_TRACE_TYPELOOKUP") {
        eprintln!(
            "[TYPELOOKUP] {}.{name}: variant={}",
            class.name,
            found.as_ref().map_or("(none)", Object::type_name)
        );
    }
    let p = match found {
        None => ptr::null_mut(),
        Some(descr) => {
            let key = (tp as usize, name.to_string());
            let before = TYPE_LOOKUPS
                .lock()
                .ok()
                .and_then(|t| t.known.as_ref()?.get(&key).copied());
            // (The same pointer for as long as the class holds the same
            // object. One that C may still read stays alive.)
            match before {
                Some(p)
                    if unsafe { crate::object::clone_object(p as *mut PyObject) }
                        .is_same(&descr) =>
                {
                    p as *mut PyObject
                }
                _ => {
                    let p = crate::object::into_owned(descr);
                    if let Ok(mut t) = TYPE_LOOKUPS.lock() {
                        t.known
                            .get_or_insert_with(HashMap::new)
                            .insert(key, p as usize);
                    }
                    p
                }
            }
        }
    };
    if let Ok(mut t) = TYPE_LOOKUPS.lock() {
        if t.last.is_empty() {
            t.last.resize_with(LAST_LOOKUPS, || None);
        }
        t.last[at] = Some(LastLookup {
            ty: tp as usize,
            version,
            name: name.clone(),
            found: p as usize,
        });
    }
    p
}

// ---------------------------------------------------------------------------
// Argument validation
// ---------------------------------------------------------------------------

/// `PyArg_ValidateKeywordArguments(kwds)` — assert every key in the keyword
/// dict is a string (1 on success, 0 with a `TypeError` otherwise). Cython
/// guards `tp_init` with this.
#[no_mangle]
pub unsafe extern "C" fn PyArg_ValidateKeywordArguments(kwds: *mut PyObject) -> c_int {
    if kwds.is_null() {
        return 1;
    }
    match unsafe { crate::object::clone_object(kwds) } {
        Object::Dict(d) => {
            for key in d.borrow().keys() {
                if !matches!(key.0, Object::Str(_)) {
                    crate::errors::set_type_error("keywords must be strings");
                    return 0;
                }
            }
            1
        }
        _ => {
            crate::errors::set_type_error("keyword arguments must be a dict");
            0
        }
    }
}

// ---------------------------------------------------------------------------
// GC / managed-dict tail — sound no-ops under WeavePy's object model.
//
// WeavePy's cycle collector is driven from the VM side (RFC 0044), and an
// instance's `__dict__` lives in a managed Rust cell, not an in-body
// `tp_dictoffset` slot. The CPython entry points Cython emits for these
// concepts therefore have nothing to do here; each is a sound no-op.
// ---------------------------------------------------------------------------

type Visitproc = unsafe extern "C" fn(*mut PyObject, *mut c_void) -> c_int;

/// `PyObject_VisitManagedDict(obj, visit, arg)` — GC traversal of an
/// object's managed dict. WeavePy's GC traces the dict natively, so the
/// C-level traversal visits nothing.
#[no_mangle]
pub unsafe extern "C" fn PyObject_VisitManagedDict(
    _obj: *mut PyObject,
    _visit: Option<Visitproc>,
    _arg: *mut c_void,
) -> c_int {
    0
}

/// `PyObject_ClearManagedDict(obj)` — clear an object's managed dict.
/// WeavePy owns the dict's lifetime on the VM side; nothing to clear here.
#[no_mangle]
pub unsafe extern "C" fn PyObject_ClearManagedDict(_obj: *mut PyObject) {}

/// `PyObject_GC_IsFinalized(obj)`: whether `obj`'s finalizer has run.
#[no_mangle]
pub unsafe extern "C" fn PyObject_GC_IsFinalized(obj: *mut PyObject) -> c_int {
    c_int::from(crate::instance::is_finalized(obj))
}

/// `PyObject_CallFinalizer(obj)`: run the type's `tp_finalize`, once.
#[no_mangle]
pub unsafe extern "C" fn PyObject_CallFinalizer(obj: *mut PyObject) {
    unsafe { crate::instance::finalize(obj) };
}

/// `PyObject_CallFinalizerFromDealloc(obj)`: run `obj`'s finalizer from its
/// `tp_dealloc`, returning -1 if that has given the object to someone, and
/// the `tp_dealloc` has to leave it be.
#[no_mangle]
pub unsafe extern "C" fn PyObject_CallFinalizerFromDealloc(obj: *mut PyObject) -> c_int {
    if unsafe { crate::instance::finalize_dying(obj) } {
        0
    } else {
        -1
    }
}

// ---------------------------------------------------------------------------
// Version data symbol
// ---------------------------------------------------------------------------

/// `Py_Version` — the runtime `PY_VERSION_HEX` as a data symbol (3.11+).
/// Cython's `__Pyx_check_binary_version` masks `Py_Version & ~0xFFUL` and
/// compares it against the compile-time hex; WeavePy targets CPython
/// 3.13.0, so we publish `0x030d00f0` (3.13.0 final).
#[no_mangle]
pub static Py_Version: c_ulong = weavepy_version::HEX as c_ulong;
