//! `PyModule_Create2`, `PyMethodDef`, and the bridge that turns a
//! C function pointer into a [`weavepy_vm::object::BuiltinFn`].

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use weavepy_vm::sync::Rc;
use weavepy_vm::sync::RefCell;

use weavepy_vm::error::{type_error, RuntimeError};
use weavepy_vm::object::{BuiltinFn, DictData, DictKey, MethodWrapper, Object, PyModule};

use crate::instance::Lent;
use crate::object::PyObject;

// Method calling-convention flags. Mirror the Python.h header.
pub const METH_VARARGS: c_int = 0x0001;
pub const METH_KEYWORDS: c_int = 0x0002;
pub const METH_NOARGS: c_int = 0x0004;
pub const METH_O: c_int = 0x0008;
pub const METH_CLASS: c_int = 0x0010;
pub const METH_STATIC: c_int = 0x0020;
pub const METH_COEXIST: c_int = 0x0040;
pub const METH_FASTCALL: c_int = 0x0080;
pub const METH_METHOD: c_int = 0x0200;

/// Layout matches `PyMethodDef` in the header.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct PyMethodDef {
    pub ml_name: *const c_char,
    pub ml_meth: Option<unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject>,
    pub ml_flags: c_int,
    pub ml_doc: *const c_char,
}

unsafe impl Send for PyMethodDef {}
unsafe impl Sync for PyMethodDef {}

/// Layout matches `PyModuleDef` in the header.
#[repr(C)]
pub struct PyModuleDef {
    pub m_base: PyModuleDef_Base,
    pub m_name: *const c_char,
    pub m_doc: *const c_char,
    pub m_size: isize,
    pub m_methods: *mut PyMethodDef,
    pub m_slots: *mut PyModuleDef_Slot,
    pub m_traverse: *mut std::ffi::c_void,
    pub m_clear: *mut std::ffi::c_void,
    pub m_free: *mut std::ffi::c_void,
}

#[repr(C)]
pub struct PyModuleDef_Base {
    pub ob_base: PyObject,
    pub m_init: Option<unsafe extern "C" fn() -> *mut PyObject>,
    pub m_index: isize,
    pub m_copy: *mut PyObject,
}

#[repr(C)]
pub struct PyModuleDef_Slot {
    pub slot: c_int,
    pub value: *mut std::ffi::c_void,
}

/// Decoded `PyMethodDef` entry, used internally when building a
/// type's method dict from a `Py_tp_methods` slot.
#[derive(Clone)]
pub struct MethodEntry {
    pub name: String,
    pub doc: Option<String>,
    pub func: Option<unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject>,
    pub flags: c_int,
    /// Address of the C `PyMethodDef` entry this was harvested from
    /// (0 when synthesized). Retained so `__doc__`/`__text_signature__`
    /// re-read `ml_doc` *live*: numpy's `add_docstring` writes method
    /// docs into the static def table after harvest (RFC 0075 WS8).
    pub def_addr: usize,
}

impl MethodEntry {
    /// Bind this method as a module-level function: CPython builds
    /// these with `m_self = module` (`_add_methods_to_object`), and
    /// stateful extensions read their per-module state straight off
    /// that self (zope.interface's `implementedBy` does
    /// `PyModule_GetState(self)->…` unchecked — handing it `None`
    /// is a segfault). The captured strong `Rc` makes a
    /// module → dict → builtin → module cycle, which is fine: modules
    /// are process-immortal (they sit in `sys.modules`).
    pub fn bind(&self, module: Object) -> Object {
        let obj = wrap_c_function(
            self.name.clone(),
            self.func,
            self.flags,
            Some(module.clone()),
        );
        // CPython's `_add_methods_to_object` stamps `m_module` with the
        // module's `__name__`, and `builtin_function.__module__` serves
        // it — which is what lets pickle find the function by reference
        // (`numpy._core.multiarray._reconstruct`). Without this the
        // mirror answered the `"builtins"` fallback and every
        // pickle-by-qualified-name of a C module function failed
        // ("not found as builtins._reconstruct" — the scipy.fft
        // multiprocess cluster, RFC 0076 WS2).
        if let Object::Module(m) = &module {
            if m.name != "builtins" {
                weavepy_vm::descr_registry::register_module(&obj, intern_module_name(&m.name));
            }
        }
        weavepy_vm::descr_registry::set_builtin_self(&obj, module.clone());
        self.register_live_doc(&obj, Some(module));
        obj
    }

    /// Wire the harvested `PyMethodDef` entry behind `obj` (RFC 0075
    /// WS8): attach the live `ml_doc` reader so `__doc__` /
    /// `__text_signature__` re-read the C field, and pin the def in the
    /// mirror extras so a minted `PyCFunctionObject`'s `m_ml` points at
    /// the *real* def — numpy's `add_docstring` writes docs through
    /// `f->m_ml->ml_doc`, and the write must land in the table the
    /// reader consults, not in a zeroed inline dummy that dies with the
    /// mirror.
    fn register_live_doc(&self, obj: &Object, self_obj: Option<Object>) {
        if self.def_addr != 0 {
            weavepy_vm::descr_registry::register_live_c_doc(obj, self.def_addr, read_ml_doc);
            note_method_def(obj, self.def_addr, self_obj);
        }
    }

    /// Bind this method as an unbound class member: invocations
    /// through an instance will pass the instance as the first
    /// argument. The wrapper extracts the receiver from `args[0]`
    /// and routes it to the C function's `self` parameter, leaving
    /// only the trailing user-supplied args in the tuple.
    ///
    /// `defining_class` is the late-bound C type pointer for
    /// `METH_METHOD` (`PyCMethod`) entries — the heap type's pointer is
    /// stored into the shared cell once the type box exists (see
    /// `assemble_type_dict`'s callers).
    pub fn bind_unbound(
        &self,
        defining_class: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Object {
        // RFC 0076 WS5 — `METH_CLASS` / `METH_STATIC` entries are not
        // instance methods. CPython's `type_add_method` wraps them in
        // classmethod/staticmethod descriptors; mirror that with the
        // VM's own wrappers so `T.m()` works without an instance
        // (polars' PyO3 `#[classmethod]` constructors —
        // `PyOptFlags.default()` — hit this at import).
        if (self.flags & METH_CLASS) != 0 {
            // The ClassMethod descriptor binds the *class* as args[0],
            // which the method bridge routes to the C `self` — exactly
            // `PyDescr_NewClassMethod`'s calling convention.
            let obj =
                wrap_c_method_function(self.name.clone(), self.func, self.flags, defining_class);
            self.register_live_doc(&obj, Some(Object::None));
            return Object::ClassMethod(MethodWrapper::new(obj));
        }
        if (self.flags & METH_STATIC) != 0 {
            // CPython builds `PyCFunction_NewEx(ml, NULL, NULL)` inside
            // a staticmethod: no receiver ever reaches the C function.
            let obj = wrap_c_function(self.name.clone(), self.func, self.flags, None);
            self.register_live_doc(&obj, Some(Object::None));
            return Object::StaticMethod(MethodWrapper::new(obj));
        }
        let obj = wrap_c_method_function(self.name.clone(), self.func, self.flags, defining_class);
        // `m_self` stays `None` — an unbound descriptor has no receiver
        // (the mirror already advertised the `None` singleton).
        self.register_live_doc(&obj, Some(Object::None));
        obj
    }
}

/// Intern a module name as `&'static str` for the descr registry's
/// `__module__` attribution. One leak per *distinct* module name (not
/// per function): extension modules bind dozens to hundreds of
/// functions each, all sharing the module's name.
fn intern_module_name(name: &str) -> &'static str {
    static INTERNED: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashSet<&'static str>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let mut set = INTERNED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = set.get(name) {
        return s;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

/// [`weavepy_vm::descr_registry::LiveDocReader`] over a harvested
/// `PyMethodDef` entry: whatever `ml_doc` points at *now* (the
/// extension may have rewritten it since harvest).
unsafe fn read_ml_doc(def_addr: usize) -> Option<&'static CStr> {
    let doc = unsafe { (*(def_addr as *const PyMethodDef)).ml_doc };
    if doc.is_null() {
        return None;
    }
    Some(unsafe { CStr::from_ptr(doc) })
}

/// Walk a null-terminated `PyMethodDef` array, decoding entries.
///
/// SAFETY: `defs` must point at a `PyMethodDef[]` whose final
/// entry has `ml_name == NULL`. The function returns owned
/// [`MethodEntry`]s that hold the C string by reference; callers
/// must keep the underlying memory alive (which is fine for
/// extension modules — the array lives in the extension's
/// `.rodata`).
pub unsafe fn collect_methods(mut defs: *mut PyMethodDef) -> Vec<MethodEntry> {
    let mut out = Vec::new();
    if defs.is_null() {
        return out;
    }
    loop {
        let entry = unsafe { *defs };
        if entry.ml_name.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr(entry.ml_name) }
            .to_string_lossy()
            .into_owned();
        let doc = if entry.ml_doc.is_null() {
            None
        } else {
            Some(
                unsafe { CStr::from_ptr(entry.ml_doc) }
                    .to_string_lossy()
                    .into_owned(),
            )
        };
        out.push(MethodEntry {
            name,
            doc,
            func: entry.ml_meth,
            flags: entry.ml_flags,
            def_addr: defs as usize,
        });
        defs = unsafe { defs.add(1) };
    }
    out
}

/// The arguments of a call as C reads them: each a pointer the callee
/// borrows, released when the call is over. The positional arguments come
/// first, then the values of the keyword arguments, `kwnames` (null with
/// none) naming the latter in order.
pub(crate) struct ArgVector<'a> {
    /// The positional arguments, and which of the first of them are
    /// [`Lent`] unpinned.
    args: &'a [Object],
    unpinned: u64,
    /// Which of the first pointers are immortal, with nothing to release.
    immortal: u64,
    few: [*mut PyObject; ArgVector::FEW],
    many: Vec<*mut PyObject>,
    len: usize,
    kwnames: *mut PyObject,
}

impl<'a> ArgVector<'a> {
    const FEW: usize = 8;

    pub(crate) fn new(args: &'a [Object], kwargs: &[(String, Object)]) -> Self {
        let len = args.len() + kwargs.len();
        let mut v = ArgVector {
            args,
            unpinned: 0,
            immortal: 0,
            few: [ptr::null_mut(); ArgVector::FEW],
            many: if len > ArgVector::FEW {
                vec![ptr::null_mut(); len]
            } else {
                Vec::new()
            },
            len,
            kwnames: if kwargs.is_empty() {
                ptr::null_mut()
            } else {
                keyword_names(kwargs)
            },
        };
        // RFC 0047 (wave 5): argument scalars mint through the canonical
        // pin cache — the callee may store a pointer borrowed (pandas'
        // khash keys); see `mirror::ScalarPinKey`.
        let _pin = crate::mirror::enter_arg_pin();
        let slots = if len > ArgVector::FEW {
            &mut v.many[..]
        } else {
            &mut v.few[..len]
        };
        let values = args.iter().chain(kwargs.iter().map(|(_, value)| value));
        for (i, (slot, value)) in slots.iter_mut().zip(values).enumerate() {
            *slot = match value {
                Object::None | Object::Bool(_) if i < 64 => {
                    v.immortal |= 1 << i;
                    match value {
                        Object::Bool(true) => crate::singletons::true_ptr(),
                        Object::Bool(_) => crate::singletons::false_ptr(),
                        _ => crate::singletons::none_ptr(),
                    }
                }
                Object::Instance(_) if i < args.len().min(64) => {
                    let (p, unpinned) = Lent::new(value).into_raw();
                    v.unpinned |= u64::from(unpinned) << i;
                    p
                }
                Object::Foreign(soul) if soul.ptr != 0 => {
                    let p = soul.ptr as *mut PyObject;
                    unsafe { crate::object::Py_IncRef(p) };
                    p
                }
                _ => crate::object::into_owned(value.clone()),
            };
        }
        v
    }

    pub(crate) fn kwnames(&self) -> *mut PyObject {
        self.kwnames
    }

    pub(crate) fn as_slice(&self) -> &[*mut PyObject] {
        if self.len > ArgVector::FEW {
            &self.many
        } else {
            &self.few[..self.len]
        }
    }
}

impl Drop for ArgVector<'_> {
    fn drop(&mut self) {
        for (i, &a) in self.as_slice().iter().enumerate() {
            if i < 64 && self.immortal >> i & 1 != 0 {
                continue;
            }
            if self.unpinned != 0 && i < 64 && self.unpinned >> i & 1 != 0 {
                Lent::give_back(a, &self.args[i]);
            } else {
                unsafe { crate::object::Py_DecRef(a) };
            }
        }
        if !self.kwnames.is_null() {
            unsafe { crate::object::Py_DecRef(self.kwnames) };
        }
    }
}

/// [`ArgVector`] of at most `MOST` positional arguments, in place.
pub(crate) struct FewArgs<'a, const MOST: usize = 8> {
    args: &'a [Object],
    /// Which of the pointers have a reference of the call's own to release,
    held: u32,
    /// and which are instances [`Lent`] unpinned. (The others are immortal.)
    lent: u32,
    at: [std::mem::MaybeUninit<*mut PyObject>; MOST],
}

impl FewArgs<'_> {
    pub(crate) const MOST: usize = 8;
    /// How many a call with keywords may have.
    const MORE: usize = 24;
}

impl<'a, const MOST: usize> FewArgs<'a, MOST> {
    /// `args`, at most `MOST`, as C reads them (`own` as in
    /// [`weavepy_vm::types::ExtRun`]).
    #[inline(always)]
    pub(crate) fn of(args: &'a [Object], own: bool) -> Self {
        let mut v = FewArgs {
            args: &[],
            held: 0,
            lent: 0,
            at: [std::mem::MaybeUninit::uninit(); MOST],
        };
        for (i, (at, value)) in v.at.iter_mut().zip(args).enumerate() {
            at.write(match value {
                Object::None => crate::singletons::none_ptr(),
                Object::Bool(true) => crate::singletons::true_ptr(),
                Object::Bool(false) => crate::singletons::false_ptr(),
                // (Pinned, see `ArgVector::new`.)
                Object::Int(n) => {
                    v.held |= 1 << i;
                    crate::mirror::int_lent(*n)
                }
                Object::Float(x) => {
                    v.held |= 1 << i;
                    crate::scalars::lend(Object::Float(*x))
                }
                Object::Instance(_) => {
                    let (p, unpinned) = Lent::of(value).into_raw();
                    if unpinned {
                        v.lent |= 1 << i;
                    } else {
                        v.held |= 1 << i;
                    }
                    p
                }
                Object::Foreign(soul) if soul.ptr != 0 => {
                    let p = soul.ptr as *mut PyObject;
                    unsafe { crate::object::Py_IncRef(p) };
                    v.held |= 1 << i;
                    p
                }
                _ => {
                    // (See `ArgVector::new`.)
                    let _pin = crate::mirror::enter_arg_pin();
                    v.held |= 1 << i;
                    Lent::given(value, own).into_raw().0
                }
            });
        }
        v.args = args;
        v
    }

    pub(crate) fn as_ptr(&self) -> *const *mut PyObject {
        self.at.as_ptr().cast()
    }

    /// The only argument.
    fn first(&self) -> *mut PyObject {
        // SAFETY: there is one (see `ExtensionFn::run`).
        unsafe { self.at[0].assume_init() }
    }
}

impl<const MOST: usize> Drop for FewArgs<'_, MOST> {
    #[inline(always)]
    fn drop(&mut self) {
        let mut left = self.held | self.lent;
        while left != 0 {
            let i = left.trailing_zeros() as usize;
            left &= left - 1;
            // SAFETY: written by `of`, which set the bit.
            let p = unsafe { self.at[i].assume_init() };
            if self.lent >> i & 1 != 0 {
                Lent::give_back(p, &self.args[i]);
            } else {
                unsafe { crate::object::Py_DecRef(p) };
            }
        }
    }
}

/// The tuple of the names of `kwargs`, with a reference for the caller. A
/// call site passes the same names each time, so the tuples are kept: one
/// for each of the first few sets of names a program uses.
///
/// CPython interns the names; extensions match them against their own
/// `PyUnicode_InternFromString` pointers by identity (orjson's
/// `option=`/`default=` dispatch).
fn keyword_names(kwargs: &[(String, Object)]) -> *mut PyObject {
    struct Kept {
        names: Vec<String>,
        tuple: usize,
    }
    const SLOTS: usize = 64;
    static KEPT: [AtomicPtr<Kept>; SLOTS] = [const { AtomicPtr::new(ptr::null_mut()) }; SLOTS];
    let mut h = kwargs.len();
    for (k, _) in kwargs {
        let b = k.as_bytes();
        h = h.wrapping_mul(31).wrapping_add(b.len());
        if let [first, .., last] = b {
            h = h
                .wrapping_mul(131)
                .wrapping_add(usize::from(*first) << 8 | usize::from(*last));
        }
    }
    let slot = &KEPT[(h ^ (h >> 7)) % SLOTS];
    let kept = slot.load(Ordering::Acquire);
    if !kept.is_null() {
        // SAFETY: a published entry is never freed.
        let kept = unsafe { &*kept };
        if kept.names.len() == kwargs.len()
            && kept.names.iter().zip(kwargs).all(|(a, (b, _))| a == b)
        {
            let tuple = kept.tuple as *mut PyObject;
            unsafe { crate::object::Py_IncRef(tuple) };
            return tuple;
        }
    }
    let names: Vec<Object> = kwargs
        .iter()
        .map(|(k, _)| Object::from_str(k.as_str()))
        .collect();
    let tuple = {
        let _intern = crate::mirror::enter_intern_scope();
        crate::object::into_owned(Object::new_tuple(names))
    };
    if kept.is_null() {
        let entry = Box::into_raw(Box::new(Kept {
            names: kwargs.iter().map(|(k, _)| k.clone()).collect(),
            tuple: tuple as usize,
        }));
        match slot.compare_exchange(ptr::null_mut(), entry, Ordering::AcqRel, Ordering::Acquire) {
            // The entry holds a reference of its own.
            Ok(_) => unsafe { crate::object::Py_IncRef(tuple) },
            Err(_) => drop(unsafe { Box::from_raw(entry) }),
        }
    }
    tuple
}

/// The names of a call's keywords as C reads them, with a reference for the
/// length of the call. The tuple is a constant of the calling code, so the
/// ones used last are kept, with their names interned (see
/// [`keyword_names`]).
pub(crate) struct CallNames(*mut PyObject);

impl CallNames {
    pub(crate) fn of(names: &Object) -> Self {
        const SLOTS: usize = 64;
        type Kept = Option<(Object, usize)>;
        static KEPT: crate::lock::GilMutex<[Kept; SLOTS]> =
            crate::lock::GilMutex::new([const { None }; SLOTS]);
        let Object::Tuple(items) = names else {
            return Self(ptr::null_mut());
        };
        let word = items.as_ptr() as usize;
        let at = (word >> 4 ^ word >> 11) % SLOTS;
        let made = || {
            let _intern = crate::mirror::enter_intern_scope();
            crate::object::into_owned(Object::new_tuple(items.to_vec()))
        };
        if let Ok(kept) = KEPT.lock() {
            if let Some((of, p)) = &kept[at] {
                if of.is_same(names) {
                    let p = *p as *mut PyObject;
                    unsafe { crate::object::Py_IncRef(p) };
                    return Self(p);
                }
            }
        }
        let p = made();
        let old = KEPT.lock().ok().and_then(|mut kept| {
            unsafe { crate::object::Py_IncRef(p) };
            kept[at].replace((names.clone(), p as usize))
        });
        if let Some((_, old)) = old {
            unsafe { crate::object::Py_DecRef(old as *mut PyObject) };
        }
        Self(p)
    }

    #[inline]
    pub(crate) fn ptr(&self) -> *mut PyObject {
        self.0
    }
}

impl Drop for CallNames {
    #[inline]
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { crate::object::Py_DecRef(self.0) };
        }
    }
}

/// See [`weavepy_vm::types::ExtCallKw`].
pub(crate) fn call_with_names(
    callee: &Object,
    slot: usize,
    args: &[Object],
    names: &Object,
) -> Result<Object, RuntimeError> {
    let kwc = match names {
        Object::Tuple(names) => names.len(),
        _ => 0,
    };
    if matches!(callee, Object::Builtin(_)) {
        // SAFETY: an extension's function's slot is its [`ExtensionFn`] (see
        // `ExtensionFn::direct`), which the callee holds.
        let f = unsafe { &*(slot as *const ExtensionFn) };
        return f.call_names(args, names, kwc);
    }
    crate::dunder_shim::call_object_with_names(slot, callee, args, names, kwc)
}

/// Build the owned `kwds` pointer for the `METH_VARARGS | METH_KEYWORDS`
/// bridge (the legacy `func(self, args, kwds)` convention). Returns
/// **NULL** for a keyword-less call — CPython passes `tp_call` a NULL
/// `kwds` then, and an empty WeavePy dict mirror reads as garbage size
/// through `PyDict_GET_SIZE`. Caller owns the result (NULL-safe to
/// `Py_DecRef`).
fn build_kwargs_dict(kwargs: &[(String, Object)]) -> *mut PyObject {
    if kwargs.is_empty() {
        return ptr::null_mut();
    }
    let mut d = DictData::default();
    for (k, v) in kwargs {
        d.insert(DictKey(Object::from_str(k.as_str())), v.clone());
    }
    crate::object::into_owned(Object::Dict(Rc::new(RefCell::new(d))))
}

/// A `PyMethodDef`'s function as every convention but the plainest declares
/// it.
type CFunction = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject;

/// What an extension's function or method needs to be called: the C side of
/// the [`BuiltinFn`] that stands for it.
struct ExtensionFn {
    func: Option<CFunction>,
    name: &'static str,
    flags: c_int,
    receiver: Receiver,
}

/// Where an [`ExtensionFn`]'s `self` comes from.
enum Receiver {
    /// The value `PyCFunction_NewEx` was given, usually the module; a type's
    /// static method has none, and gets a null pointer. `ptr` is the
    /// value's pointer if that never changes, or 0.
    Fixed { slf: Option<Object>, ptr: usize },
    /// A method's is its first argument, which must be an instance of the
    /// type whose method table it's in. The type's pointer is stored once
    /// the type exists.
    Instance(std::sync::Arc<std::sync::atomic::AtomicUsize>),
    /// A class method's is the class it's called on.
    Class(std::sync::Arc<std::sync::atomic::AtomicUsize>),
}

impl ExtensionFn {
    /// The name an error shows: `numpy.dot()`, `Vec.nrm()`.
    #[cold]
    fn shown(&self) -> String {
        let owner = match &self.receiver {
            Receiver::Fixed { slf, .. } => match slf {
                Some(Object::Module(m)) if m.name != "builtins" => Some(m.name.clone()),
                _ => None,
            },
            Receiver::Instance(cls) | Receiver::Class(cls) => {
                let cls = cls.load(Ordering::Relaxed) as *mut crate::types::PyTypeObject;
                unsafe { crate::types::bridge_type(cls) }.map(|t| t.name.clone())
            }
        };
        match owner {
            Some(owner) => format!("{owner}.{}()", self.name),
            None => format!("{}()", self.name),
        }
    }

    #[cold]
    fn wrong_arity(&self, takes: &str, given: usize) -> RuntimeError {
        type_error(format!("{} takes {takes} ({given} given)", self.shown()))
    }

    #[cold]
    fn wrong_receiver(&self, cls: usize, slf: &Object) -> RuntimeError {
        let cls = unsafe { crate::types::bridge_type(cls as *mut crate::types::PyTypeObject) }
            .map_or_else(String::new, |t| type_display_name(&t));
        type_error(format!(
            "descriptor '{}' for '{cls}' objects doesn't apply to a '{}' object",
            self.name,
            slf.type_name_owned(),
        ))
    }

    /// Call the function: the arguments cross to C, and what it returns or
    /// raises comes back.
    fn call(&self, args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        let Some(func) = self.func else {
            return Err(type_error(format!("'{}' is null", self.name)));
        };
        if env_flag!("WEAVEPY_TRACE_CALL") {
            let keys: Vec<&str> = kwargs.iter().map(|(k, _)| k.as_str()).collect();
            eprintln!(
                "[TRACE_BRIDGE] {}() flags={:#x} nargs={} kwargs={keys:?}",
                self.name,
                self.flags,
                args.len(),
            );
        }
        self.prepare();
        let mut lent = None;
        let (slf, rest, cls) = match &self.receiver {
            Receiver::Fixed {
                slf: Some(slf),
                ptr: 0,
            } => (lent.insert(Lent::new(slf)).ptr(), args, 0),
            Receiver::Fixed { ptr, .. } => (*ptr as *mut PyObject, args, 0),
            Receiver::Instance(cls) | Receiver::Class(cls) => {
                let Some((slf, rest)) = args.split_first() else {
                    return Err(type_error(format!(
                        "unbound method {} needs an argument",
                        self.shown()
                    )));
                };
                let cls = cls.load(Ordering::Relaxed);
                let p = lent.insert(Lent::new(slf)).ptr();
                if matches!(self.receiver, Receiver::Instance(_)) && !receiver_ok(cls, p, slf) {
                    return Err(self.wrong_receiver(cls, slf));
                }
                (p, rest, cls)
            }
        };
        let result = unsafe { self.invoke(func, slf, cls, rest, kwargs) }?;
        self.finish(result)
    }

    /// Before a call.
    #[inline(always)]
    fn prepare(&self) {
        crate::interp::ensure_initialised();
        crate::errors::clear_thread_local();
    }

    /// What the C function's `result` is.
    #[inline(always)]
    fn finish(&self, result: *mut PyObject) -> Result<Object, RuntimeError> {
        if result.is_null() {
            return Err(self.failed());
        }
        let out = unsafe { crate::object::take_object(result) };
        crate::interp::release_drops();
        Ok(out)
    }

    /// The error of a call that returned null.
    #[cold]
    fn failed(&self) -> RuntimeError {
        // The C function indicated failure. Pull the pending error and
        // convert.
        let err = match crate::errors::take_pending() {
            Some(p) => crate::errors::to_runtime_error(p),
            None => type_error(format!(
                "{} returned NULL without setting an exception",
                self.shown()
            )),
        };
        crate::interp::release_drops();
        err
    }

    /// How compiled code calls the function on positional arguments alone
    /// (the receiver first, for a method): [`Self::call`], for the
    /// convention its flags name.
    fn direct(self: &std::sync::Arc<Self>) -> weavepy_vm::types::ExtDirect {
        const KINDS: c_int = METH_NOARGS | METH_O | METH_FASTCALL | METH_VARARGS;
        let run: weavepy_vm::types::ExtRun = match self.flags & (KINDS | METH_METHOD) {
            _ if self.func.is_none() || env_flag!("WEAVEPY_TRACE_CALL") => Self::run_any,
            METH_NOARGS => Self::run::<{ METH_NOARGS }>,
            METH_O => Self::run::<{ METH_O }>,
            METH_FASTCALL => Self::run::<{ METH_FASTCALL }>,
            _ => Self::run_any,
        };
        weavepy_vm::types::ExtDirect {
            run,
            slot: std::sync::Arc::as_ptr(self) as usize,
        }
    }

    /// [`Self::call`] of the function at `slot`.
    fn run_any(slot: usize, args: &[Object], _own: bool) -> Result<Object, RuntimeError> {
        // SAFETY: see `direct`: the caller holds the function's object, and
        // with it this.
        let this = unsafe { &*(slot as *const Self) };
        this.call(args, &[])
    }

    /// [`Self::run_any`] of a function of the convention `KIND`.
    fn run<const KIND: c_int>(
        slot: usize,
        args: &[Object],
        own: bool,
    ) -> Result<Object, RuntimeError> {
        // SAFETY: as `run_any`'s.
        let this = unsafe { &*(slot as *const Self) };
        let mut lent = None;
        let (slf, rest) = match &this.receiver {
            Receiver::Fixed { slf: None, .. } => (ptr::null_mut(), args),
            Receiver::Fixed { ptr, .. } if *ptr != 0 => (*ptr as *mut PyObject, args),
            Receiver::Instance(cls) if !args.is_empty() => {
                let slf = lent.insert(Lent::of(&args[0]));
                let cls = cls.load(Ordering::Relaxed);
                let same = unsafe { (*slf.ptr()).ob_type } as usize == cls;
                if !same && !receiver_ok(cls, slf.ptr(), &args[0]) {
                    return this.call(args, &[]);
                }
                (slf.ptr(), &args[1..])
            }
            _ => return this.call(args, &[]),
        };
        let Some(func) = this.func else {
            return this.call(args, &[]);
        };
        this.prepare();
        let result = match KIND {
            METH_NOARGS if rest.is_empty() => {
                // (The second argument is always null.)
                crate::interp::call_released(|| unsafe { func(slf, ptr::null_mut()) })
            }
            METH_O if rest.len() == 1 => {
                let arg = <FewArgs>::of(rest, own);
                crate::interp::call_released(|| unsafe { func(slf, arg.first()) })
            }
            METH_FASTCALL if rest.len() <= FewArgs::MOST => {
                let argv = <FewArgs>::of(rest, own);
                let n = rest.len() as crate::object::PySsizeT;
                // (A function that takes no keywords doesn't look at its
                // fourth argument.)
                let f: unsafe extern "C" fn(
                    *mut PyObject,
                    *const *mut PyObject,
                    crate::object::PySsizeT,
                    *mut PyObject,
                ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
                crate::interp::call_released(|| unsafe {
                    f(slf, argv.as_ptr(), n, ptr::null_mut())
                })
            }
            _ => {
                drop(lent);
                return this.call(args, &[]);
            }
        };
        this.finish(result)
    }

    /// [`Self::call`] of the positional arguments and then the values of the
    /// `kwc` keywords in `args`, whose names are `names`.
    fn call_names(
        &self,
        args: &[Object],
        names: &Object,
        kwc: usize,
    ) -> Result<Object, RuntimeError> {
        const KINDS: c_int = METH_NOARGS | METH_O | METH_FASTCALL | METH_VARARGS | METH_METHOD;
        let general = || {
            let (positional, values) = args.split_at(args.len() - kwc);
            let names: &[Object] = match names {
                Object::Tuple(names) => names,
                _ => &[],
            };
            let kwargs: Vec<(String, Object)> = names
                .iter()
                .zip(values)
                .map(|(k, v)| (k.to_str(), v.clone()))
                .collect();
            self.call(positional, &kwargs)
        };
        let Some(func) = self.func else {
            return general();
        };
        let packed = self.flags & (KINDS | METH_KEYWORDS) == METH_VARARGS | METH_KEYWORDS;
        if !(packed || self.flags & KINDS == METH_FASTCALL) || env_flag!("WEAVEPY_TRACE_CALL") {
            return general();
        }
        let mut lent = None;
        let (slf, rest) = match &self.receiver {
            Receiver::Fixed { slf: None, .. } => (ptr::null_mut(), args),
            Receiver::Fixed { ptr, .. } if *ptr != 0 => (*ptr as *mut PyObject, args),
            Receiver::Instance(cls) if args.len() > kwc => {
                let slf = lent.insert(Lent::of(&args[0]));
                let cls = cls.load(Ordering::Relaxed);
                let same = unsafe { (*slf.ptr()).ob_type } as usize == cls;
                if !same && !receiver_ok(cls, slf.ptr(), &args[0]) {
                    drop(lent);
                    return general();
                }
                (slf.ptr(), &args[1..])
            }
            _ => return general(),
        };
        if packed {
            self.prepare();
            let (positional, values) = rest.split_at(rest.len() - kwc);
            let tuple = crate::mirror::args_tuple_out(positional);
            let kwds = crate::kwds::Kwds::of(names, values);
            let f: unsafe extern "C" fn(
                *mut PyObject,
                *mut PyObject,
                *mut PyObject,
            ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
            let result = crate::interp::call_released(|| unsafe { f(slf, tuple, kwds.ptr()) });
            unsafe { crate::object::Py_DecRef(tuple) };
            drop(kwds);
            drop(lent);
            return self.finish(result);
        }
        self.prepare();
        let names = CallNames::of(names);
        let n = (rest.len() - kwc) as crate::object::PySsizeT;
        let f: unsafe extern "C" fn(
            *mut PyObject,
            *const *mut PyObject,
            crate::object::PySsizeT,
            *mut PyObject,
        ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
        let run = |argv| crate::interp::call_released(|| unsafe { f(slf, argv, n, names.ptr()) });
        let result = match rest.len() {
            n if n <= FewArgs::MOST => run(<FewArgs>::of(rest, true).as_ptr()),
            n if n <= FewArgs::MORE => run(FewArgs::<{ FewArgs::MORE }>::of(rest, true).as_ptr()),
            _ => run(ArgVector::new(rest, &[]).as_slice().as_ptr()),
        };
        drop(names);
        drop(lent);
        self.finish(result)
    }

    /// The call itself, by the convention its flags name.
    ///
    /// # Safety
    /// `slf` must be a live pointer, and `func` what the flags say it is.
    #[allow(clippy::missing_transmute_annotations)]
    unsafe fn invoke(
        &self,
        func: CFunction,
        slf: *mut PyObject,
        cls: usize,
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Result<*mut PyObject, RuntimeError> {
        use crate::interp::ensure_active_released as ensure_active;
        let flags = self.flags;
        if (flags & METH_NOARGS) != 0 {
            if !args.is_empty() {
                return Err(self.wrong_arity("no arguments", args.len()));
            }
            // (The second argument is always null.)
            return Ok(ensure_active(|| unsafe { func(slf, ptr::null_mut()) }));
        }
        if (flags & METH_O) != 0 {
            let [arg] = args else {
                return Err(self.wrong_arity("exactly one argument", args.len()));
            };
            let arg = {
                let _pin = crate::mirror::enter_arg_pin();
                Lent::new(arg)
            };
            return Ok(ensure_active(|| unsafe { func(slf, arg.ptr()) }));
        }
        if (flags & METH_FASTCALL) != 0 {
            let argv = ArgVector::new(args, kwargs);
            let p = argv.as_slice().as_ptr();
            let n = args.len() as crate::object::PySsizeT;
            let kwnames = argv.kwnames;
            return Ok(if (flags & METH_METHOD) != 0 {
                if cls == 0 {
                    return Err(type_error(format!(
                        "{}: defining class is not available",
                        self.shown()
                    )));
                }
                // `PyCMethod`: `(self, defining_class, args, nargs, kwnames)`.
                let f: unsafe extern "C" fn(
                    *mut PyObject,
                    *mut crate::types::PyTypeObject,
                    *const *mut PyObject,
                    crate::object::PySsizeT,
                    *mut PyObject,
                ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
                ensure_active(|| unsafe {
                    f(slf, cls as *mut crate::types::PyTypeObject, p, n, kwnames)
                })
            } else if (flags & METH_KEYWORDS) != 0 {
                let f: unsafe extern "C" fn(
                    *mut PyObject,
                    *const *mut PyObject,
                    crate::object::PySsizeT,
                    *mut PyObject,
                ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
                ensure_active(|| unsafe { f(slf, p, n, kwnames) })
            } else {
                let f: unsafe extern "C" fn(
                    *mut PyObject,
                    *const *mut PyObject,
                    crate::object::PySsizeT,
                ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
                ensure_active(|| unsafe { f(slf, p, n) })
            });
        }
        let tuple = crate::mirror::args_tuple_out(args);
        let r = if (flags & METH_KEYWORDS) != 0 {
            let f: unsafe extern "C" fn(
                *mut PyObject,
                *mut PyObject,
                *mut PyObject,
            ) -> *mut PyObject = unsafe { std::mem::transmute(func) };
            let kw = build_kwargs_dict(kwargs);
            let r = ensure_active(|| unsafe { f(slf, tuple, kw) });
            unsafe { crate::object::Py_DecRef(kw) };
            r
        } else {
            ensure_active(|| unsafe { func(slf, tuple) })
        };
        unsafe { crate::object::Py_DecRef(tuple) };
        Ok(r)
    }

    /// The call that C itself makes of the function, with the arguments that
    /// it has, and `slf` if the callable is a method bound to that: what
    /// CPython's `cfunction_vectorcall_FASTCALL` and its kin do. Nothing
    /// crosses to the VM and back. `None`, with nothing done, for a call that
    /// [`Self::call`] is to turn down, or one of a rarer convention.
    ///
    /// # Safety
    /// `args` must hold `nargs` live pointers and then one for each of the
    /// names in the tuple `kwnames`, if that isn't null.
    unsafe fn call_from_c(
        &self,
        slf: Option<*mut PyObject>,
        args: *const *mut PyObject,
        nargs: usize,
        kwnames: *mut PyObject,
    ) -> Option<*mut PyObject> {
        const KINDS: c_int = METH_NOARGS | METH_O | METH_FASTCALL | METH_VARARGS | METH_METHOD;
        let func = self.func?;
        let kwc = if kwnames.is_null() {
            0
        } else {
            unsafe { (*kwnames.cast::<crate::layout::PyVarObject>()).ob_size }
        };
        let keywords = self.flags & METH_KEYWORDS != 0;
        if (kwc != 0 && !keywords) || env_flag!("WEAVEPY_TRACE_CALL") {
            return None;
        }
        let (slf, args, nargs) = match (&self.receiver, slf) {
            (Receiver::Fixed { slf: None, .. }, None) => (ptr::null_mut(), args, nargs),
            (Receiver::Fixed { ptr, .. }, None) if *ptr != 0 => {
                (*ptr as *mut PyObject, args, nargs)
            }
            (Receiver::Instance(cls), slf) => {
                let (slf, args, nargs) = match slf {
                    Some(slf) => (slf, args, nargs),
                    None if nargs != 0 => unsafe { (*args, args.add(1), nargs - 1) },
                    None => return None,
                };
                let cls = cls.load(Ordering::Relaxed) as *mut crate::types::PyTypeObject;
                let ty = unsafe { (*slf).ob_type };
                if ty != cls
                    && (cls.is_null() || unsafe { crate::types::PyType_IsSubtype(ty, cls) } == 0)
                {
                    return None;
                }
                (slf, args, nargs)
            }
            (Receiver::Class(_), Some(slf)) => (slf, args, nargs),
            _ => return None,
        };
        let kind = self.flags & KINDS;
        let fits = match kind {
            METH_NOARGS => nargs == 0,
            METH_O => nargs == 1,
            METH_FASTCALL => true,
            METH_VARARGS => kwc == 0,
            _ => false,
        };
        if !fits {
            return None;
        }
        if crate::abstract_::c_stack_exhausted(" while calling a Python object") {
            return Some(ptr::null_mut());
        }
        // SAFETY: the function takes what its flags say.
        unsafe {
            match kind {
                METH_NOARGS => Some(func(slf, ptr::null_mut())),
                METH_O => Some(func(slf, *args)),
                METH_FASTCALL => {
                    // (A function that takes no keywords doesn't look at its
                    // fourth argument.)
                    let f: unsafe extern "C" fn(
                        *mut PyObject,
                        *const *mut PyObject,
                        crate::object::PySsizeT,
                        *mut PyObject,
                    ) -> *mut PyObject = std::mem::transmute(func);
                    let names = if kwc == 0 { ptr::null_mut() } else { kwnames };
                    Some(f(slf, args, nargs as crate::object::PySsizeT, names))
                }
                _ => {
                    let n = nargs as crate::object::PySsizeT;
                    let tuple = crate::containers::_WeavePy_TuplePackFromArray(n, args);
                    if tuple.is_null() {
                        return Some(tuple);
                    }
                    let r = if keywords {
                        let f: unsafe extern "C" fn(
                            *mut PyObject,
                            *mut PyObject,
                            *mut PyObject,
                        ) -> *mut PyObject = std::mem::transmute(func);
                        f(slf, tuple, ptr::null_mut())
                    } else {
                        func(slf, tuple)
                    };
                    crate::object::Py_DecRef(tuple);
                    Some(r)
                }
            }
        }
    }

    /// The function object for this. Its internal name starts with
    /// [`weavepy_vm::EXTENSION_FN`], so the VM's own handling of a builtin
    /// by its name (`len`, `sorted`, `__init__`) never takes it for one.
    fn into_object(self) -> Object {
        let binds_instance = !matches!(self.receiver, Receiver::Fixed { .. });
        // Only `METH_KEYWORDS` functions get a kwargs-aware entry point; for
        // everyone else the VM keeps rejecting keyword arguments.
        let keywords = (self.flags & METH_KEYWORDS) != 0;
        let this = std::sync::Arc::new(self);
        let internal = weavepy_vm::extension_fn_name(this.name, this.direct());
        let call_kw: Option<
            Box<
                dyn Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>
                    + Send
                    + Sync,
            >,
        > = if keywords {
            let this = this.clone();
            Some(Box::new(move |args, kwargs| this.call(args, kwargs)))
        } else {
            None
        };
        Object::Builtin(Rc::new(BuiltinFn {
            name: internal,
            // C-type method defs are method descriptors: they bind.
            binds_instance,
            call: Box::new(move |args| this.call(args, &[])),
            call_kw,
        }))
    }
}

/// C's own call of `callable`, one of the VM's objects, when that is an
/// extension's function or a method bound to one: see
/// [`ExtensionFn::call_from_c`].
///
/// # Safety
/// `callable` must be a live object of ours; the rest as
/// [`ExtensionFn::call_from_c`]'s.
pub(crate) unsafe fn call_from_c(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargs: usize,
    kwnames: *mut PyObject,
) -> Option<*mut PyObject> {
    let ty = unsafe { (*callable).ob_type };
    let method = ptr::eq(ty, crate::types::PyMethod_Type.as_ptr());
    if !method && !ptr::eq(ty, crate::types::PyCFunction_Type.as_ptr()) {
        return None;
    }
    // SAFETY: the caller's `callable`, which it keeps while it's called; one
    // of these types has a prefix.
    let (f, slf) = match unsafe { &(*crate::mirror::prefix_of(callable)).obj } {
        Object::Builtin(f) if !method => (f, None),
        Object::BoundMethod(bm) if method && !bm.redispatch_descriptor => {
            let Object::Builtin(f) = &bm.function else {
                return None;
            };
            let slf = unsafe { (*callable.cast::<crate::layout::PyMethodObject>()).im_self };
            if slf.is_null() {
                return None;
            }
            (f, Some(slf))
        }
        _ => return None,
    };
    let slot = weavepy_vm::extension_fn_direct(f)?.slot;
    // SAFETY: an extension's function's slot is its [`ExtensionFn`] (see
    // `ExtensionFn::direct`), which the callable holds.
    unsafe { (*(slot as *const ExtensionFn)).call_from_c(slf, args, nargs, kwnames) }
}

/// Whether `slf` (whose pointer is `p`) is an instance of the type at `cls`,
/// whose method or slot is to be called on it. (That reads the instance's
/// fields without asking.) Any will do while the type isn't known.
pub(crate) fn receiver_ok(cls: usize, p: *mut PyObject, slf: &Object) -> bool {
    let cls = cls as *mut crate::types::PyTypeObject;
    let ty = unsafe { (*p).ob_type };
    if ty == cls || cls.is_null() || unsafe { crate::types::PyType_IsSubtype(ty, cls) } != 0 {
        return true;
    }
    // (The C types of a class made in Python may not say what the class
    // itself does.)
    !matches!(slf, Object::Foreign(_))
        && unsafe { crate::types::bridge_type(cls) }
            .is_none_or(|cls| weavepy_vm::builtins::class_of(slf).is_subclass_of(&cls))
}

/// A class's name with its module, as `tp_name` has it.
fn type_display_name(t: &Rc<weavepy_vm::types::TypeObject>) -> String {
    let c_name = *t.c_tp_name.borrow();
    c_name.map_or_else(|| t.qualified_display_name(), str::to_owned)
}

/// The function object of a module's function, or of a type's static method
/// (`self_obj` is `None`).
fn wrap_c_function(
    name: String,
    func: Option<CFunction>,
    flags: c_int,
    self_obj: Option<Object>,
) -> Object {
    let ptr = match &self_obj {
        // (A module's box is immortal, and a capsule is its box.)
        Some(o @ (Object::Module(_) | Object::Capsule(_))) => {
            crate::object::into_owned(o.clone()) as usize
        }
        _ => 0,
    };
    ExtensionFn {
        func,
        name: Box::leak(name.into_boxed_str()),
        flags,
        receiver: Receiver::Fixed { slf: self_obj, ptr },
    }
    .into_object()
}

/// The function object of a `tp_methods` entry: its first argument is the
/// receiver, which goes to the C function's `self`.
fn wrap_c_method_function(
    name: String,
    func: Option<CFunction>,
    flags: c_int,
    defining_class: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> Object {
    ExtensionFn {
        func,
        name: Box::leak(name.into_boxed_str()),
        flags,
        receiver: if (flags & METH_CLASS) != 0 {
            Receiver::Class(defining_class)
        } else {
            Receiver::Instance(defining_class)
        },
    }
    .into_object()
}

/// `PyModule_Create2(def, api)` — extension entry point. Returns a
/// fresh module object whose dict is preloaded with the entries
/// in `def->m_methods`.
#[no_mangle]
pub unsafe extern "C" fn PyModule_Create2(def: *mut PyModuleDef, _api: c_int) -> *mut PyObject {
    crate::interp::ensure_initialised();
    if def.is_null() {
        crate::errors::set_runtime_error("PyModule_Create2 with null def");
        return ptr::null_mut();
    }
    let def_ref = unsafe { &*def };
    let name = if def_ref.m_name.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(def_ref.m_name) }
            .to_string_lossy()
            .into_owned()
    };
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_str(name.clone()),
        );
        if !def_ref.m_doc.is_null() {
            let doc = unsafe { CStr::from_ptr(def_ref.m_doc) }
                .to_string_lossy()
                .into_owned();
            d.insert(
                DictKey(Object::from_static("__doc__")),
                Object::from_str(doc),
            );
        }
        d.insert(
            DictKey(Object::from_static("__package__")),
            Object::from_static(""),
        );
        d.insert(DictKey(Object::from_static("__loader__")), Object::None);
        d.insert(DictKey(Object::from_static("__spec__")), Object::None);
    }
    let module = Rc::new(PyModule {
        name,
        filename: None,
        dict,
    });
    // Methods bind *after* the module exists so each carries the module
    // as its `m_self` (CPython's `_add_methods_to_object` contract).
    if !def_ref.m_methods.is_null() {
        let entries = unsafe { collect_methods(def_ref.m_methods) };
        let mut d = module.dict.borrow_mut();
        for e in entries {
            let bound = e.bind(Object::Module(module.clone()));
            d.insert(DictKey(Object::from_str(e.name.clone())), bound);
        }
    }
    // PEP 3121: a single-phase extension that declares `m_size > 0` (pandas'
    // vendored ujson) allocates per-module state here and writes into it via
    // `PyModule_GetState`. Key the block by the module's native `Rc` identity
    // (stable across the fresh per-crossing C boxes) before the `Rc` is moved
    // into the crossing.
    if def_ref.m_size > 0 {
        let key = Rc::as_ptr(&module) as usize;
        crate::wave5_pandas::ensure_module_state(key, def_ref.m_size as usize);
    }
    // Remember the def for `PyModule_GetDef` (PEP 3121 / PEP 489;
    // `_testsinglephase` asserts def identity across re-imports).
    crate::modsupport_ext::register_module_def(
        Rc::as_ptr(&module) as usize,
        def as *mut core::ffi::c_void,
    );
    // CPython adds a single-phase module with per-interpreter state
    // (`m_size >= 0`) to `interp->modules_by_index`, so the extension can later
    // re-fetch it via `PyState_FindModule(def)`. pandas' vendored ujson relies
    // on this to reach its cached `Series`/`DataFrame`/`Index` types.
    // Multi-phase defs (m_slots set) are never put in modules_by_index —
    // `PyState_FindModule` must answer NULL for them (test_try_registration).
    if def_ref.m_size >= 0 && def_ref.m_slots.is_null() {
        crate::wave5_pandas::register_find_module(
            def as *mut core::ffi::c_void,
            Object::Module(module.clone()),
        );
    }
    crate::object::into_owned(Object::Module(module))
}

/// PEP 489 module slot ids (mirror the header).
pub const PY_MOD_CREATE: c_int = 1;
pub const PY_MOD_EXEC: c_int = 2;
pub const PY_MOD_MULTIPLE_INTERPRETERS: c_int = 3;
/// PEP 703: `Py_mod_gil`, value `Py_MOD_GIL_USED` (0) or
/// `Py_MOD_GIL_NOT_USED` (1).
pub const PY_MOD_GIL: c_int = 4;
/// `_Py_mod_LAST_SLOT` — 3.13 defines create/exec/multiple_interpreters/gil.
pub const PY_MOD_LAST_SLOT: c_int = 4;

/// RFC 0076 WS11: apply the `Py_mod_gil` extension contract at import.
/// Under active free-threading (`-X gil=0` / `PYTHON_GIL=0`), a module
/// that did not declare `Py_MOD_GIL_NOT_USED` re-enables the GIL for
/// the rest of the process — unless `PYTHON_GIL=0` forced the mode —
/// and a `RuntimeWarning` names the module (CPython 3.13t wording).
/// Single-phase modules can never declare, so they always trigger this.
pub(crate) fn note_extension_gil_declaration(full_name: &str, declares_gil_not_used: bool) {
    if declares_gil_not_used || weavepy_vm::gil::gil_enabled() {
        return;
    }
    let warn = weavepy_vm::gil::reenable_gil_for_extension();
    if !warn {
        return;
    }
    if let Some(p) = crate::interp::effective_interpreter_mut() {
        // SAFETY: pointer published by the enclosing extension-call
        // context (import machinery), live for this call's duration.
        let _ = unsafe {
            (*p).emit_runtime_warning(format!(
                "The global interpreter lock (GIL) has been enabled to load module \
                 '{full_name}', which has not declared that it can run safely without \
                 the GIL. To override this behavior and keep the GIL disabled (at your \
                 own risk), run with PYTHON_GIL=0 or -Xgil=0."
            ))
        };
    }
}

/// `PyModuleDef_Init(def)` — entry point for a multi-phase (PEP 489)
/// extension. Unlike single-phase `PyModule_Create2`, the def is *not*
/// turned into a module here: it is tagged as a module-def object and
/// returned, so the loader (mirroring CPython's import machinery) can
/// run the `Py_mod_create`/`Py_mod_exec` slots itself.
#[no_mangle]
pub unsafe extern "C" fn PyModuleDef_Init(def: *mut PyModuleDef) -> *mut PyObject {
    crate::interp::ensure_initialised();
    if def.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let base = &mut (*def).m_base;
        base.ob_base.ob_refcnt = crate::object::IMMORTAL_REFCNT;
        base.ob_base.ob_type = crate::types::PyModuleDef_Type.as_ptr();
    }
    def as *mut PyObject
}

/// Does `raw` point at a `PyModuleDef` tagged by [`PyModuleDef_Init`]
/// (i.e. a multi-phase extension's return value)?
pub unsafe fn is_module_def(raw: *mut PyObject) -> bool {
    if raw.is_null() {
        return false;
    }
    unsafe { (*raw).ob_type == crate::types::PyModuleDef_Type.as_ptr() }
}

/// Walk a null-terminated `PyModuleDef_Slot[]` array.
unsafe fn slots_of(def: *mut PyModuleDef) -> Vec<PyModuleDef_Slot> {
    let mut out = Vec::new();
    let mut p = unsafe { (*def).m_slots };
    if p.is_null() {
        return out;
    }
    loop {
        let s = unsafe { &*p };
        if s.slot == 0 {
            break;
        }
        out.push(PyModuleDef_Slot {
            slot: s.slot,
            value: s.value,
        });
        p = unsafe { p.add(1) };
    }
    out
}

/// Run a multi-phase extension's full init: create the module (default
/// or via a `Py_mod_create` slot) and execute every `Py_mod_exec` slot.
/// Returns the populated module, or an error string on failure.
///
/// SAFETY: `def` must be a live `PyModuleDef` tagged by
/// `PyModuleDef_Init`. Must run inside an active extension context.
pub unsafe fn run_multiphase_init(
    def: *mut PyModuleDef,
    full_name: &str,
) -> Result<*mut PyObject, String> {
    let slots = unsafe { slots_of(def) };
    let trace = env_flag!("WEAVEPY_TRACE_MPI");
    if trace {
        eprintln!(
            "[mpi] enter run_multiphase_init name={full_name} nslots={}",
            slots.len()
        );
    }

    // Slot-table validation, mirroring CPython's `PyModule_FromDefAndSpec2`
    // (extension.test_loader's bad_slot_large / bad_slot_negative /
    // multiple_create_slots variants assert SystemError with this wording).
    let set_system_error = |msg: String| {
        crate::errors::set_pending(
            Some(
                weavepy_vm::builtin_types::builtin_types()
                    .system_error
                    .clone(),
            ),
            Object::from_str(msg.clone()),
        );
        msg
    };
    if unsafe { (*def).m_size } < 0 {
        return Err(set_system_error(format!(
            "module {full_name}: m_size may not be negative for multi-phase initialization"
        )));
    }
    for slot in &slots {
        if slot.slot < 1 || slot.slot > PY_MOD_LAST_SLOT {
            return Err(set_system_error(format!(
                "module {full_name} uses unknown slot ID {}",
                slot.slot
            )));
        }
    }
    if slots.iter().filter(|s| s.slot == PY_MOD_CREATE).count() > 1 {
        return Err(set_system_error(format!(
            "module {full_name} has multiple create slots"
        )));
    }
    if slots
        .iter()
        .filter(|s| s.slot == PY_MOD_MULTIPLE_INTERPRETERS)
        .count()
        > 1
    {
        return Err(set_system_error(format!(
            "module {full_name} has more than one 'multiple interpreters' slots"
        )));
    }

    // PEP 684 gate (CPython `module_from_def`'s multiple-interpreters
    // check): in a sub-interpreter with the extension check in effect,
    // `NOT_SUPPORTED` never loads and the default `SUPPORTED`
    // (shared-GIL-only) refuses when the interpreter owns its GIL
    // (test_util's IncompatibleExtensionModuleRestrictionsTests).
    let multi_support = slots
        .iter()
        .find(|s| s.slot == PY_MOD_MULTIPLE_INTERPRETERS)
        .map_or(1usize, |s| s.value as usize);
    let gate = weavepy_vm::vm_singletons::current_interpreter_ptr()
        // SAFETY: published by the enclosing extension-call context; the
        // GIL keeps access exclusive.
        .and_then(|p| unsafe { (*p).subinterp_extension_gate() });
    if let Some(own_gil) = gate {
        let incompatible = match multi_support {
            0 => true,    // Py_MOD_MULTIPLE_INTERPRETERS_NOT_SUPPORTED
            1 => own_gil, // Py_MOD_MULTIPLE_INTERPRETERS_SUPPORTED
            _ => false,   // Py_MOD_PER_INTERPRETER_GIL_SUPPORTED
        };
        if incompatible {
            let msg = format!("module {full_name} does not support loading in subinterpreters");
            crate::errors::set_pending(
                Some(
                    weavepy_vm::builtin_types::builtin_types()
                        .import_error
                        .clone(),
                ),
                Object::from_str(msg.clone()),
            );
            return Err(msg);
        }
    }

    // Phase 1: create the module object.
    let create_slot = slots.iter().find(|s| s.slot == PY_MOD_CREATE);
    let module: *mut PyObject = if let Some(slot) = create_slot {
        if trace {
            eprintln!("[mpi] {full_name}: create slot -> calling");
        }
        let create: unsafe extern "C" fn(*mut PyObject, *mut PyModuleDef) -> *mut PyObject =
            unsafe { std::mem::transmute(slot.value) };
        let spec = unsafe { build_module_spec(full_name) };
        if trace {
            eprintln!(
                "[mpi] {full_name}: build_module_spec -> {}",
                if spec.is_null() { "NULL" } else { "ok" }
            );
        }
        let m = unsafe { create(spec, def) };
        if !spec.is_null() {
            unsafe { crate::object::Py_DecRef(spec) };
        }
        if trace {
            eprintln!(
                "[mpi] {full_name}: create slot -> {}",
                if m.is_null() { "NULL" } else { "ok" }
            );
        }
        m
    } else {
        // Default creation: a fresh module preloaded with m_methods.
        unsafe { PyModule_Create2(def, 1013) }
    };
    if module.is_null() {
        // Leave a pending exception exactly as the slot raised it —
        // extension.test_loader's create_raise asserts the original
        // type; only synthesize when the slot forgot to raise.
        if !crate::errors::has_pending() {
            set_system_error(format!(
                "creation of module {full_name} failed without setting an exception"
            ));
        }
        return Err(format!("creation of module {full_name} failed"));
    }
    if crate::errors::has_pending() {
        // create_unreported_exception: succeeded but left an exception
        // behind — CPython converts this to SystemError chained via
        // `__cause__` (`_PyErr_FormatFromCause`).
        unsafe { crate::object::Py_DecRef(module) };
        let msg = format!("creation of module {full_name} raised unreported exception");
        crate::errors::set_pending_system_error_from_cause(msg.clone());
        return Err(msg);
    }

    // A `Py_mod_create` slot may legitimately return a non-module object
    // (extension.test_loader's `nonmodule` variants) — but then the def
    // must not carry exec slots (CPython's `PyModule_FromDefAndSpec2`).
    let is_module = matches!(
        unsafe { crate::object::clone_object(module) },
        Object::Module(_)
    );
    if !is_module {
        if slots.iter().any(|s| s.slot == PY_MOD_EXEC) {
            unsafe { crate::object::Py_DecRef(module) };
            return Err(set_system_error(format!(
                "module {full_name} specifies execution slots, but did not create a module"
            )));
        }
        // CPython's `PyModule_FromDefAndSpec2` still attaches
        // `def->m_methods` to the returned object, whatever it is
        // (`_add_methods_to_object`; issue 27782's
        // `nonmodule_with_methods` fixture calls `ns.bar(10, 1)`).
        let m_methods = unsafe { (*def).m_methods };
        if !m_methods.is_null() {
            let target = unsafe { crate::object::clone_object(module) };
            for e in unsafe { collect_methods(m_methods) } {
                let name = e.name.clone();
                let bound = e.bind(target.clone());
                let value = crate::object::into_owned(bound);
                let cname = std::ffi::CString::new(name).unwrap_or_default();
                unsafe {
                    crate::abstract_::PyObject_SetAttrString(module, cname.as_ptr(), value);
                    crate::object::Py_DecRef(value);
                }
            }
        }
        return Ok(module);
    }

    // PEP 3121/489 bookkeeping for the real-module case: allocate the
    // `m_size` state block and remember the def for `PyModule_GetDef` /
    // `PyState_FindModule` round-trips (a custom create slot bypasses
    // `PyModule_Create2`, which normally does this).
    unsafe {
        if let Object::Module(m) = crate::object::clone_object(module) {
            let key = Rc::as_ptr(&m) as usize;
            let size = (*def).m_size;
            if size > 0 {
                crate::wave5_pandas::ensure_module_state(key, size as usize);
            }
            crate::modsupport_ext::register_module_def(key, def as *mut core::ffi::c_void);
        }
    }

    // Make the module discoverable under its full dotted name while the
    // exec slots run (numpy reads `__name__` and re-imports siblings).
    // CPython's import machinery also sets `__package__` (the parent
    // package) before running a module's body; an extension's relative
    // imports (`from ._pcg64 cimport …` in numpy.random._generator) resolve
    // against it, so derive it from the dotted name here. A leaf module's
    // package is its name minus the last component; a top-level module's is
    // empty.
    unsafe {
        if let Object::Module(m) = crate::object::clone_object(module) {
            let mut d = m.dict.borrow_mut();
            d.insert(
                DictKey(Object::from_static("__name__")),
                Object::from_str(full_name),
            );
            let package = match full_name.rsplit_once('.') {
                Some((head, _)) => head.to_owned(),
                None => String::new(),
            };
            d.insert(
                DictKey(Object::from_static("__package__")),
                Object::from_str(package),
            );
        }
    }

    // Phase 2: run every Py_mod_exec slot in order.
    for (i, slot) in slots.iter().filter(|s| s.slot == PY_MOD_EXEC).enumerate() {
        if trace {
            eprintln!("[mpi] {full_name}: exec slot {i} -> calling");
        }
        let exec: unsafe extern "C" fn(*mut PyObject) -> c_int =
            unsafe { std::mem::transmute(slot.value) };
        let rc = unsafe { exec(module) };
        if trace {
            eprintln!("[mpi] {full_name}: exec slot {i} -> rc={rc}");
        }
        if rc != 0 {
            // Describe the failure for the Err string (peek, don't
            // consume: the loader propagates the pending exception
            // verbatim — exec_raise asserts the original type).
            let description = match crate::errors::take_pending() {
                Some(p) => {
                    let ty =
                        p.ty.as_ref()
                            .map(|t| t.name.clone())
                            .unwrap_or_else(|| "?".to_owned());
                    // pybind11's module-init catch-all masks the real
                    // failure behind ImportError("initialization failed")
                    // chained via `raise_from` — surface the cause chain,
                    // it's the only diagnostic the extension left behind.
                    let s = format!("{ty}: {}{}", p.value.to_str(), cause_chain_suffix(&p.value));
                    crate::errors::set_pending(p.ty, p.value);
                    s
                }
                // exec_err: rc != 0 with nothing raised → SystemError.
                None => set_system_error(format!(
                    "execution of module {full_name} failed without setting an exception"
                )),
            };
            if trace {
                eprintln!("[mpi] {full_name}: exec slot {i} FAILED -> {description}");
            }
            unsafe { crate::object::Py_DecRef(module) };
            return Err(description);
        }
        if crate::errors::has_pending() {
            // exec_unreported_exception: rc == 0 with an exception left
            // behind — CPython converts this to SystemError chained via
            // `__cause__` (`_PyErr_FormatFromCause`).
            unsafe { crate::object::Py_DecRef(module) };
            let msg = format!("execution of module {full_name} raised unreported exception");
            crate::errors::set_pending_system_error_from_cause(msg.clone());
            return Err(msg);
        }
    }
    // PEP 703 / RFC 0076 WS11: apply the `Py_mod_gil` declaration now
    // that the module loaded successfully (a failed init must not
    // re-enable the GIL).
    let declares_gil_not_used = slots
        .iter()
        .any(|s| s.slot == PY_MOD_GIL && s.value as usize == 1);
    note_extension_gil_declaration(full_name, declares_gil_not_used);
    Ok(module)
}

/// Render an exception's `__cause__`/`__context__` chain as a `"; caused
/// by …"` suffix for multi-phase-init error strings (depth-capped).
fn cause_chain_suffix(value: &Object) -> String {
    let mut out = String::new();
    let mut cur = value.clone();
    for _ in 0..8 {
        let next = match &cur {
            Object::Instance(inst) => inst
                .slot_get("__cause__")
                .filter(|c| !matches!(c, Object::None))
                .or_else(|| {
                    inst.slot_get("__context__")
                        .filter(|c| !matches!(c, Object::None))
                }),
            _ => None,
        };
        match next {
            Some(c) => {
                out.push_str(&format!("; caused by {}: {}", c.type_name(), c.to_str()));
                cur = c;
            }
            None => break,
        }
    }
    out
}

/// `PyModule_FromDefAndSpec2(def, spec, api_version)` — PEP 489 phase 1
/// only: create the module object for `def` (via its `Py_mod_create`
/// slot when present, default creation otherwise) *without* running
/// exec slots; the loader calls [`PyModule_ExecDef`] afterwards. cffi's
/// embedding glue (cryptography's `_openssl`) drives multi-phase init
/// through this pair rather than returning the tagged def.
///
/// # Safety
/// `def` must be a live `PyModuleDef`; `spec` a module spec with a
/// readable `name` attribute.
#[no_mangle]
pub unsafe extern "C" fn PyModule_FromDefAndSpec2(
    def: *mut PyModuleDef,
    spec: *mut PyObject,
    _api_version: c_int,
) -> *mut PyObject {
    if def.is_null() {
        crate::errors::set_runtime_error("PyModule_FromDefAndSpec2 with null def");
        return ptr::null_mut();
    }
    // The dotted module name comes from `spec.name`.
    let full_name = if spec.is_null() {
        String::new()
    } else {
        let name_obj = unsafe {
            crate::abstract_::PyObject_GetAttrString(spec, b"name\0".as_ptr() as *const c_char)
        };
        if name_obj.is_null() {
            crate::errors::clear_thread_local();
            String::new()
        } else {
            let s = match unsafe { crate::object::clone_object(name_obj) } {
                Object::Str(s) => s.to_string(),
                other => other.to_str(),
            };
            unsafe { crate::object::Py_DecRef(name_obj) };
            s
        }
    };
    let slots = unsafe { slots_of(def) };
    let module: *mut PyObject = if let Some(slot) = slots.iter().find(|s| s.slot == PY_MOD_CREATE) {
        let create: unsafe extern "C" fn(*mut PyObject, *mut PyModuleDef) -> *mut PyObject =
            unsafe { std::mem::transmute(slot.value) };
        unsafe { create(spec, def) }
    } else {
        unsafe { PyModule_Create2(def, 1013) }
    };
    if module.is_null() {
        return ptr::null_mut();
    }
    if !full_name.is_empty() {
        if let Object::Module(m) = unsafe { crate::object::clone_object(module) } {
            let mut d = m.dict.borrow_mut();
            d.insert(
                DictKey(Object::from_static("__name__")),
                Object::from_str(full_name.clone()),
            );
            let package = match full_name.rsplit_once('.') {
                Some((head, _)) => head.to_owned(),
                None => String::new(),
            };
            d.insert(
                DictKey(Object::from_static("__package__")),
                Object::from_str(package),
            );
        }
    }
    module
}

/// `PyModule_ExecDef(module, def)` — PEP 489 phase 2: run every
/// `Py_mod_exec` slot of `def` against `module`.
///
/// # Safety
/// Both pointers must be live; `def`'s slot array must be well-formed.
#[no_mangle]
pub unsafe extern "C" fn PyModule_ExecDef(module: *mut PyObject, def: *mut PyModuleDef) -> c_int {
    if module.is_null() || def.is_null() {
        crate::errors::set_runtime_error("PyModule_ExecDef with null argument");
        return -1;
    }
    for slot in unsafe { slots_of(def) }
        .iter()
        .filter(|s| s.slot == PY_MOD_EXEC)
    {
        let exec: unsafe extern "C" fn(*mut PyObject) -> c_int =
            unsafe { std::mem::transmute(slot.value) };
        if unsafe { exec(module) } != 0 {
            return -1;
        }
    }
    0
}

/// `PyModule_GetNameObject(m)` — a **new** str reference to the module's
/// `__name__`.
///
/// # Safety
/// `m` must be null or a live module pointer.
#[no_mangle]
pub unsafe extern "C" fn PyModule_GetNameObject(m: *mut PyObject) -> *mut PyObject {
    if m.is_null() {
        crate::errors::set_type_error("PyModule_GetNameObject: not a module");
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object(m) } {
        Object::Module(module) => {
            let name = module
                .dict
                .borrow()
                .get(&weavepy_vm::object::StrKey("__name__"))
                .cloned()
                .unwrap_or_else(|| Object::from_str(module.name.clone()));
            crate::object::into_owned(name)
        }
        _ => {
            crate::errors::set_type_error("PyModule_GetNameObject: not a module");
            ptr::null_mut()
        }
    }
}

/// `PyModule_Add(m, name, value)` — 3.13 spelling of `AddObject` that
/// steals `value` even on failure.
///
/// # Safety
/// Same contract as [`PyModule_AddObject`].
#[no_mangle]
pub unsafe extern "C" fn PyModule_Add(
    m: *mut PyObject,
    name: *const c_char,
    value: *mut PyObject,
) -> c_int {
    let rc = unsafe { PyModule_AddObjectRef(m, name, value) };
    if !value.is_null() {
        unsafe { crate::object::Py_DecRef(value) };
    }
    rc
}

/// Build a minimal `importlib.machinery.ModuleSpec(name, None)` for a
/// `Py_mod_create` slot. Returns NULL (and clears the error) if the
/// spec can't be constructed; numpy never uses a create slot.
unsafe fn build_module_spec(full_name: &str) -> *mut PyObject {
    let machinery =
        unsafe { PyImport_ImportModule(b"importlib.machinery\0".as_ptr() as *const c_char) };
    if machinery.is_null() {
        crate::errors::clear_thread_local();
        return ptr::null_mut();
    }
    let cls = unsafe {
        crate::abstract_::PyObject_GetAttrString(
            machinery,
            b"ModuleSpec\0".as_ptr() as *const c_char,
        )
    };
    unsafe { crate::object::Py_DecRef(machinery) };
    if cls.is_null() {
        crate::errors::clear_thread_local();
        return ptr::null_mut();
    }
    let name_obj = crate::texts::make(full_name);
    let args = unsafe { crate::containers::PyTuple_New(2) };
    unsafe {
        crate::containers::PyTuple_SetItem(args, 0, name_obj);
        crate::object::Py_IncRef(crate::singletons::none_ptr());
        crate::containers::PyTuple_SetItem(args, 1, crate::singletons::none_ptr());
    }
    let spec = unsafe { crate::abstract_::PyObject_CallObject(cls, args) };
    unsafe {
        crate::object::Py_DecRef(cls);
        crate::object::Py_DecRef(args);
    }
    if spec.is_null() {
        crate::errors::clear_thread_local();
    }
    spec
}

/// Add `(name, value)` to `m`'s dict, taking ownership of `value`.
#[no_mangle]
pub unsafe extern "C" fn PyModule_AddObject(
    m: *mut PyObject,
    name: *const c_char,
    value: *mut PyObject,
) -> c_int {
    if m.is_null() || name.is_null() || value.is_null() {
        return -1;
    }
    let module = match unsafe { crate::object::clone_object(m) } {
        Object::Module(m) => m,
        _ => {
            crate::errors::set_type_error("PyModule_AddObject: not a module");
            return -1;
        }
    };
    let key = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let v = unsafe { crate::object::clone_object(value) };
    let key_obj = Object::from_str(key);
    module
        .dict
        .borrow_mut()
        .insert(DictKey(key_obj.clone()), v.clone());
    // RFC 0069 WS5 follow-up: on CPython the stolen reference lives on in
    // the module dict, so the extension's *borrowed* pointer stays valid —
    // numpy's `PyInit__simd` does `PyModule_AddObject(m, "targets", d)` and
    // keeps filling `d` through the borrowed pointer afterwards. Our module
    // dict stores a VM clone, so without a retain the steal-decref below
    // frees the box and the extension writes into freed memory (the
    // heap-layout-dependent `_simd` import SIGSEGV). Retain the value box
    // for the module's lifetime, exactly like `PyDict_SetItemString` does
    // for plain dicts; the retain is released when the slot is overwritten
    // or the module box is freed (`invalidate_borrowed_cache`).
    crate::containers::dict_retain_value(m, &key_obj, value, v);
    unsafe { crate::object::Py_DecRef(value) };
    0
}

/// Same as `PyModule_AddObject` but increments the reference count
/// of `value` rather than stealing it.
#[no_mangle]
pub unsafe extern "C" fn PyModule_AddObjectRef(
    m: *mut PyObject,
    name: *const c_char,
    value: *mut PyObject,
) -> c_int {
    if value.is_null() {
        return -1;
    }
    unsafe {
        crate::object::Py_IncRef(value);
        PyModule_AddObject(m, name, value)
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_AddStringConstant(
    m: *mut PyObject,
    name: *const c_char,
    value: *const c_char,
) -> c_int {
    let v = if value.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    };
    let p = crate::texts::make(&v);
    unsafe { PyModule_AddObject(m, name, p) }
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_AddIntConstant(
    m: *mut PyObject,
    name: *const c_char,
    value: std::os::raw::c_long,
) -> c_int {
    let p = unsafe { crate::numbers::PyLong_FromLong(value) };
    unsafe { PyModule_AddObject(m, name, p) }
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_AddType(
    m: *mut PyObject,
    ty: *mut crate::types::PyTypeObject,
) -> c_int {
    if ty.is_null() {
        return -1;
    }
    // CPython's `PyModule_AddType` readies the type first
    // (`Modules/../Objects/moduleobject.c` → `PyType_Ready`). A classic
    // static type registered *only* through `PyModule_AddType` (e.g.
    // `_testbuffer.staticarray`) relies on this — without it the type
    // crosses unbridged and proxies as a non-callable foreign 'object'.
    if unsafe { crate::types::PyType_Ready(ty) } < 0 {
        return -1;
    }
    // The type pointer is itself the PyObject we want to install
    // (PyTypeObject extends PyObject).
    let name_ptr = unsafe { (*ty).tp_name };
    let name_owned: Vec<u8> = if name_ptr.is_null() {
        b"<anonymous>".to_vec()
    } else {
        unsafe { CStr::from_ptr(name_ptr) }
            .to_bytes()
            .iter()
            .copied()
            .take_while(|b| *b != b'.' || true)
            .collect()
    };
    let mut bare: Vec<u8> = name_owned
        .split(|b| *b == b'.')
        .last()
        .unwrap_or(b"")
        .to_vec();
    bare.push(0);
    unsafe {
        crate::object::Py_IncRef(ty as *mut PyObject);
        PyModule_AddObject(m, bare.as_ptr() as *const c_char, ty as *mut PyObject)
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_AddFunctions(m: *mut PyObject, defs: *mut PyMethodDef) -> c_int {
    if m.is_null() || defs.is_null() {
        return -1;
    }
    let module = match unsafe { crate::object::clone_object(m) } {
        Object::Module(m) => m,
        _ => return -1,
    };
    let entries = unsafe { collect_methods(defs) };
    let mut d = module.dict.borrow_mut();
    for e in entries {
        let bound = e.bind(Object::Module(module.clone()));
        d.insert(DictKey(Object::from_str(e.name.clone())), bound);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_GetDict(m: *mut PyObject) -> *mut PyObject {
    if m.is_null() {
        return ptr::null_mut();
    }
    let module = match unsafe { crate::object::clone_object(m) } {
        Object::Module(m) => m,
        _ => return ptr::null_mut(),
    };
    crate::object::into_owned(Object::Dict(module.dict.clone()))
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_GetName(m: *mut PyObject) -> *const c_char {
    if m.is_null() {
        return ptr::null();
    }
    let module = match unsafe { crate::object::clone_object(m) } {
        Object::Module(m) => m,
        _ => return ptr::null(),
    };
    // Allocate a `CString` and leak it so the returned pointer is
    // stable across the call. CPython keeps the name in the
    // module's dict; we materialise a leak per query, which is fine
    // for the relatively rare callers.
    let mut bytes: Vec<u8> = module.name.as_bytes().to_vec();
    bytes.push(0);
    Box::leak(bytes.into_boxed_slice()).as_ptr() as *const c_char
}

#[no_mangle]
pub unsafe extern "C" fn PyModule_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(unsafe { crate::object::clone_object(o) }, Object::Module(_)).into()
}

/// `PyImport_ImportModule(name)` — look the name up in
/// `sys.modules`, importing if necessary. Requires an active
/// interpreter context.
#[no_mangle]
pub unsafe extern "C" fn PyImport_ImportModule(name: *const c_char) -> *mut PyObject {
    crate::interp::ensure_initialised();
    if name.is_null() {
        return ptr::null_mut();
    }
    let s = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let result = crate::interp::with_interp_mut(|interp| interp.import_path(&s));
    match result {
        Some(Ok(obj)) => crate::object::into_owned(obj),
        Some(Err(err)) => {
            install_runtime_error(err);
            ptr::null_mut()
        }
        None => {
            crate::errors::set_runtime_error(format!(
                "PyImport_ImportModule({s:?}): no active interpreter"
            ));
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyImport_AddModule(name: *const c_char) -> *mut PyObject {
    crate::interp::ensure_initialised();
    if name.is_null() {
        return ptr::null_mut();
    }
    let s = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    // RFC 0075: resolve through the *effective* interpreter (active
    // extension context, published VM pointer, or the embed-owned
    // interpreter) — a C embedder calls this with no extension frame
    // on the stack.
    let result = crate::interp::with_interp_mut(|interp| {
        let cache = interp.module_cache().clone();
        if let Some(m) = cache.get(&s) {
            return m;
        }
        let dict = Rc::new(RefCell::new(DictData::default()));
        dict.borrow_mut().insert(
            DictKey(Object::from_static("__name__")),
            Object::from_str(s.clone()),
        );
        let module = Object::Module(Rc::new(PyModule {
            name: s.clone(),
            filename: None,
            dict,
        }));
        cache.insert(&s, module.clone());
        module
    });
    match result {
        Some(m) => crate::object::into_owned(m),
        None => ptr::null_mut(),
    }
}

/// `PyImport_AddModuleRef(name)` (3.13) — like `PyImport_AddModule` but
/// returns a **new** reference. WeavePy's `PyImport_AddModule` already
/// hands back an owned reference, so this is the same call. Cython's
/// `__Pyx_PyImport_AddModuleRef` is `#define`d to this on 3.13.
#[no_mangle]
pub unsafe extern "C" fn PyImport_AddModuleRef(name: *const c_char) -> *mut PyObject {
    unsafe { PyImport_AddModule(name) }
}

/// `PyImport_GetModuleDict()` — the genuine `sys.modules` dict (a borrowed
/// reference in CPython). WeavePy's `sys.modules` *is* a real dict backed
/// by the interpreter's [`ModuleCache`], so registrations Cython performs
/// here (`PyDict_SetItemString(modules, "cyreal", m)`) flow into the live
/// module table. We hand back an owned reference to that same dict; the
/// underlying storage is interpreter-lived, so treating it as borrowed
/// (the caller never decrefs) does not free it.
#[no_mangle]
pub unsafe extern "C" fn PyImport_GetModuleDict() -> *mut PyObject {
    crate::interp::ensure_initialised();
    // Use the effective interpreter (active extension context, published VM
    // pointer, or last-seen) rather than requiring an ACTIVE context: mypyc's
    // `CPyImport_ImportMany` reads the result with `PyTuple_GET_*` style
    // direct access and dereferences it unconditionally, so a NULL here from
    // a re-entrant/ctypes call path is an instant segfault.
    crate::interp::with_interp_mut(|interp| {
        let modules = interp.module_cache().modules.clone();
        crate::object::into_owned(Object::Dict(modules))
    })
    .unwrap_or(ptr::null_mut())
}

/// `PyModule_NewObject(name)` — create a fresh module object named `name`
/// (a unicode object) **without** registering it in `sys.modules`, matching
/// CPython. Cython's PEP 489 create slot (`__pyx_pymod_create`) calls this.
#[no_mangle]
pub unsafe extern "C" fn PyModule_NewObject(name: *mut PyObject) -> *mut PyObject {
    crate::interp::ensure_initialised();
    let s = match unsafe { crate::object::clone_object(name) } {
        Object::Str(s) => s.to_string(),
        other => {
            crate::errors::set_type_error(format!(
                "PyModule_NewObject: name must be a string, not {}",
                other.type_name()
            ));
            return ptr::null_mut();
        }
    };
    let dict = Rc::new(RefCell::new(DictData::default()));
    dict.borrow_mut().insert(
        DictKey(Object::from_static("__name__")),
        Object::from_str(s.clone()),
    );
    dict.borrow_mut()
        .insert(DictKey(Object::from_static("__doc__")), Object::None);
    let module = Object::Module(Rc::new(PyModule {
        name: s,
        filename: None,
        dict,
    }));
    crate::object::into_owned(module)
}

#[no_mangle]
pub unsafe extern "C" fn PyImport_GetModule(name: *mut PyObject) -> *mut PyObject {
    let name_str = match unsafe { crate::object::clone_object(name) } {
        Object::Str(s) => s.to_string(),
        _ => return ptr::null_mut(),
    };
    crate::interp::with_current(|ctx| {
        let interp = unsafe { &*ctx.interp };
        interp.module_cache().get(&name_str)
    })
    .flatten()
    .map_or(ptr::null_mut(), |m| crate::object::into_owned(m))
}

/// `PyClassMethod_New(callable)` — wrap `callable` in a `classmethod`
/// descriptor, returning a new reference (Python `classmethod(callable)`).
/// Cython emits this for a `@classmethod` assigned in a class body — e.g.
/// frozenlist's `__class_getitem__ = classmethod(types.GenericAlias)`.
#[no_mangle]
pub unsafe extern "C" fn PyClassMethod_New(callable: *mut PyObject) -> *mut PyObject {
    if callable.is_null() {
        crate::errors::set_type_error("PyClassMethod_New: callable is NULL");
        return ptr::null_mut();
    }
    let func = unsafe { crate::object::clone_object(callable) };
    crate::object::into_owned(Object::ClassMethod(MethodWrapper::new(func)))
}

/// `PyDescr_NewClassMethod(type, method)` — build a `classmethod_descriptor`
/// from a single C `PyMethodDef` for installation in `type`'s dict. Read
/// later as `Type.method`, the descriptor binds `Type` as the call's first
/// argument (the classmethod protocol). WeavePy bridges the C function into
/// a builtin and wraps it in [`Object::ClassMethod`], whose MRO-lookup path
/// (`crate::abstract_`) binds the owning class — so a subsequent
/// `Type.method(...)` reaches the C function with the type as `self`.
#[no_mangle]
pub unsafe extern "C" fn PyDescr_NewClassMethod(
    ty: *mut crate::types::PyTypeObject,
    method: *mut PyMethodDef,
) -> *mut PyObject {
    if method.is_null() {
        crate::errors::set_type_error("PyDescr_NewClassMethod: method is NULL");
        return ptr::null_mut();
    }
    let entry = unsafe { *method };
    if entry.ml_name.is_null() {
        crate::errors::set_type_error("PyDescr_NewClassMethod: method has no name");
        return ptr::null_mut();
    }
    let name = unsafe { CStr::from_ptr(entry.ml_name) }
        .to_string_lossy()
        .into_owned();
    let class = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(ty as usize));
    let callable = wrap_c_method_function(name, entry.ml_meth, entry.ml_flags | METH_CLASS, class);
    crate::object::into_owned(Object::ClassMethod(MethodWrapper::new(callable)))
}

/// Sidecar for [`PyCFunction_NewEx`]-minted builtins (RFC 0066 WS3): the
/// caller's real `PyMethodDef*` and the bound `self`, keyed by the
/// `Rc<BuiltinFn>` data pointer. `BuiltinFn` captures `self` only inside
/// its call closures, so the faithful `PyCFunctionObject` mirror body
/// cannot recover it from the VM object alone — yet stock extensions
/// read both fields straight off the struct: pybind11's
/// `initialize_generic` does `PyCFunction_GET_SELF(sibling)` (the
/// capsule holding its `function_record` chain) on every overload def,
/// and fails module init outright on NULL. Each entry pins a clone of
/// the builtin so the key `Rc` can never be dropped and its address
/// reused.
struct CFuncExtra {
    /// Keeps the keyed `Rc<BuiltinFn>` alive for the life of the entry.
    _pinned: Object,
    /// The `self` passed to `PyCFunction_NewEx` (`None` for C NULL).
    self_obj: Option<Object>,
    /// The caller's `PyMethodDef*` (owned by the extension, stable).
    ml: usize,
}

thread_local! {
    static CFUNC_EXTRAS: std::cell::RefCell<std::collections::HashMap<usize, CFuncExtra>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn cfunc_extra_key(callable: &Object) -> Option<usize> {
    match callable {
        Object::Builtin(rc) => Some(Rc::as_ptr(rc) as *const () as usize),
        _ => None,
    }
}

/// Look up the faithful-struct extras for a builtin crossing into C:
/// `(self, PyMethodDef*)`. Consulted by the mirror's `fill_body` every
/// time a `PyCFunctionObject` body is minted, so the fields survive any
/// number of VM round-trips (each crossing mints a fresh mirror).
pub(crate) fn cfunction_extra(obj: &Object) -> Option<(Option<Object>, usize)> {
    let key = cfunc_extra_key(obj)?;
    CFUNC_EXTRAS.with(|t| t.borrow().get(&key).map(|e| (e.self_obj.clone(), e.ml)))
}

/// Pin the harvested `PyMethodDef*` behind a table-installed builtin
/// (RFC 0075 WS8), so every mirror minted for it carries the real def
/// in `m_ml`. `self_obj` preserves the visible `m_self` (`None` for
/// unbound descriptors, the module for module-level functions).
fn note_method_def(obj: &Object, ml: usize, self_obj: Option<Object>) {
    if let Some(key) = cfunc_extra_key(obj) {
        CFUNC_EXTRAS.with(|t| {
            t.borrow_mut().insert(
                key,
                CFuncExtra {
                    _pinned: obj.clone(),
                    self_obj,
                    ml,
                },
            );
        });
    }
}

/// `PyCFunction_NewEx(ml, self, module)` — build a builtin function/method
/// object from a single `PyMethodDef`, binding `self` (NULL → unbound). The
/// function's `__module__` is `module`, usually a name. Used by
/// [`crate::wave5_pandas::PyCMethod_New`] and any method-table install that
/// reaches for the public constructor.
#[no_mangle]
pub unsafe extern "C" fn PyCFunction_NewEx(
    ml: *mut PyMethodDef,
    self_: *mut PyObject,
    module: *mut PyObject,
) -> *mut PyObject {
    if ml.is_null() {
        crate::errors::set_type_error("PyCFunction_NewEx: method def is NULL");
        return ptr::null_mut();
    }
    let entry = unsafe { *ml };
    if entry.ml_name.is_null() {
        crate::errors::set_type_error("PyCFunction_NewEx: method has no name");
        return ptr::null_mut();
    }
    let name = unsafe { CStr::from_ptr(entry.ml_name) }
        .to_string_lossy()
        .into_owned();
    let self_obj = if self_.is_null() || std::ptr::eq(self_, crate::singletons::none_ptr()) {
        None
    } else {
        Some(unsafe { crate::object::clone_object(self_) })
    };
    let callable = wrap_c_function(name, entry.ml_meth, entry.ml_flags, self_obj.clone());
    // (What pickle finds the function by, as PyO3's `pydantic_core.to_json`.)
    let owner = if module.is_null() {
        Object::None
    } else {
        unsafe { crate::object::clone_object(module) }
    };
    match &owner {
        Object::Str(m) => {
            weavepy_vm::descr_registry::register_module(&callable, intern_module_name(m));
        }
        _ => {
            weavepy_vm::descr_registry::set_builtin_module(&callable, owner);
        }
    }
    if let Some(of) = &self_obj {
        weavepy_vm::descr_registry::set_builtin_self(&callable, of.clone());
    }
    if let Some(key) = cfunc_extra_key(&callable) {
        CFUNC_EXTRAS.with(|t| {
            t.borrow_mut().insert(
                key,
                CFuncExtra {
                    _pinned: callable.clone(),
                    self_obj,
                    ml: ml as usize,
                },
            );
        });
    }
    crate::object::into_owned(callable)
}

pub(crate) fn install_runtime_error(err: RuntimeError) {
    match err {
        RuntimeError::PyException(pe) => {
            let cls = match &pe.instance {
                Object::Instance(inst) => Some(inst.cls()),
                _ => None,
            };
            crate::errors::set_pending(cls, Object::from_str(pe.message()));
        }
        RuntimeError::Internal(msg) => {
            crate::errors::set_runtime_error(msg);
        }
    }
}
