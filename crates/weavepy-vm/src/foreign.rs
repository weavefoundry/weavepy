//! Foreign (cpyext-style) object proxy — RFC 0046, wave 4.
//!
//! WeavePy's binary-ABI layer ([`weavepy-capi`]) mints layout-faithful
//! mirrors and `PyObjectBox`es for values that *originate in the VM*.
//! A real C extension such as numpy, however, also creates objects of
//! its **own** — a builtin `numpy.zeros` function, a static
//! `PyArray_Descr`, an `ndarray` instance, the `numpy._core` type
//! objects — by allocating them itself (often as static C storage or
//! via `PyObject_Malloc` + `PyObject_Init`, bypassing WeavePy's
//! allocator entirely). The VM cannot interpret those bytes: they are
//! not a `PyObjectBox`, not a mirror, not a capsule.
//!
//! Following PyPy's `cpyext`, such a pointer crosses into the VM as a
//! **foreign proxy**: an opaque, identity-stable handle ([`Object::Foreign`])
//! that holds the raw `*mut PyObject` and routes every operation
//! (`repr`, call, attribute access, the number protocol, …) back
//! through the binary-ABI layer via the function-pointer table
//! installed here at interpreter start ([`install`]). The VM never
//! dereferences the pointer; the cpyext layer owns its lifetime.
//!
//! The hook table is empty in a pure-VM build (no extension can run, so
//! no foreign object is ever created), so this module is inert unless
//! `weavepy-capi` has installed its bridge.

use crate::shared_value::SharedStr;
use std::sync::OnceLock;

use weavepy_compiler::{BinOpKind, CompareKind};

use crate::error::RuntimeError;
use crate::object::Object;
use crate::sync::Rc;
use crate::types::TypeObject;

/// VM-side soul of a foreign `PyObject` (see [`Object::Foreign`]).
///
/// `ptr` is stored as a `usize` (not a pointer) so [`Object`] stays
/// `Send + Sync` — exactly like [`crate::object::PyCapsuleSoul`]. The
/// VM never dereferences it; it is only ever handed back to the cpyext
/// layer through the [`ForeignHooks`].
pub struct PyForeignSoul {
    /// The raw `*mut PyObject`, as an integer.
    pub ptr: usize,
    /// Its type's names, shared by the souls of all its instances.
    pub class: Rc<ForeignClass>,
}

/// What a [`PyForeignSoul`] knows of its type.
#[derive(Debug)]
pub struct ForeignClass {
    /// The type's address.
    pub ty: usize,
    /// The class that stands for it, once asked for (see [`class`]).
    known: OnceLock<Rc<TypeObject>>,
    /// The *bare* type name (the tail of `tp_name` after the last `.`), i.e.
    /// what Python's `type(x).__name__` reports (`float64`, `Nano`). Cached so
    /// `repr` fallbacks and `__name__` need no C round-trip.
    pub type_name: SharedStr,
    /// The full, unmodified `Py_TYPE(ptr)->tp_name` (`numpy.float64`,
    /// `pandas._libs.tslibs.offsets.Nano`, but bare `Timestamp` when the C
    /// type itself sets no module prefix). This is exactly the string CPython
    /// interpolates into `tp_name`-based `TypeError` messages
    /// (`unsupported operand type(s) for /: 'float' and 'X'`, `'X' object is
    /// not iterable`, …), so error text must use *this*, never `type_name`.
    pub tp_name: SharedStr,
}

impl ForeignClass {
    /// The names of the type at `ty`.
    pub fn new(ty: usize, type_name: SharedStr, tp_name: SharedStr) -> Self {
        Self {
            ty,
            known: OnceLock::new(),
            type_name,
            tp_name,
        }
    }
}

/// The class of `s`, if its type has one of the VM's. (A type with none may
/// get one later: only an answer is kept.)
#[inline]
pub fn class(s: &PyForeignSoul) -> Option<&Rc<TypeObject>> {
    // SAFETY: the soul has a reference to the object, whose second word is
    // its type; an extension may give it another.
    let live = unsafe { *(s.ptr as *const usize).add(1) };
    if live != s.class.ty {
        return None;
    }
    match s.class.known.get() {
        Some(t) => Some(t),
        None => class_ask(s),
    }
}

#[cold]
fn class_ask(s: &PyForeignSoul) -> Option<&Rc<TypeObject>> {
    let Ok(Object::Type(t)) = hooks().map(|h| (h.get_type)(s.ptr)) else {
        return None;
    };
    // (A type whose class depends on the interpreter that asks isn't one
    // that was readied.)
    if t.c_ext_ptr.get() != s.class.ty {
        return None;
    }
    Some(s.class.known.get_or_init(|| t))
}

impl std::ops::Deref for PyForeignSoul {
    type Target = ForeignClass;

    #[inline]
    fn deref(&self) -> &ForeignClass {
        &self.class
    }
}

impl std::fmt::Debug for PyForeignSoul {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<foreign {} at 0x{:x}>", self.type_name, self.ptr)
    }
}

/// Cached `WEAVEPY_FOREIGN_TRACE` gate: log every soul wrap/drop (the
/// incref/decref pairs the VM holds on extension objects) — the tool
/// for foreign over-release hunts (a `Py_DecRef` on freed memory in a
/// soul drop means the C object died while a soul still pinned it).
pub fn soul_trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_FOREIGN_TRACE").is_some())
}

/// Whether any of the switches is on that log or count the references of
/// extensions' objects: each is then taken and released by the functions
/// that do, and in line otherwise.
#[inline]
pub fn debugging() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        [
            "WEAVEPY_FOREIGN_TRACE",
            "WEAVEPY_TRACK_SOULS",
            "WEAVEPY_FREEBOX_TRACE",
            "WEAVEPY_IBOX_TRACE",
            "WEAVEPY_IBOX_BT",
            "WEAVEPY_WATCH_BLOCKS",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
    })
}

impl Drop for PyForeignSoul {
    #[inline]
    fn drop(&mut self) {
        // One of several references goes with nothing else to do.
        if self.ptr != 0 && !debugging() {
            let count = self.ptr as *mut isize;
            // SAFETY: the soul has a reference to the object, whose first
            // word is its count; an immortal one's low half is negative.
            unsafe {
                if (*count as i32) < 0 {
                    return;
                }
                if *count > 1 {
                    *count -= 1;
                    return;
                }
            }
            if let Ok(h) = hooks() {
                (h.decref)(self.ptr);
                return;
            }
        }
        self.last();
    }
}

impl PyForeignSoul {
    /// Release the soul's reference through the bridge.
    #[cold]
    #[inline(never)]
    fn last(&self) {
        if soul_trace_enabled() {
            eprintln!("[SOUL-DROP] ptr=0x{:x} type={}", self.ptr, self.tp_name);
        }
        if let Some(h) = HOOKS.get() {
            (h.decref)(self.ptr);
        }
    }
}

/// Bridge installed by `weavepy-capi` at interpreter start. Every entry
/// receives/returns plain VM types; the cpyext side performs the
/// `Object <-> *mut PyObject` marshalling and turns a pending C
/// exception into a [`RuntimeError`].
#[derive(Debug)]
pub struct ForeignHooks {
    /// `Py_INCREF(ptr)` — pin a fresh reference (used when a foreign
    /// pointer is wrapped into a new soul).
    pub incref: fn(usize),
    /// `Py_DECREF(ptr)` — release the reference a soul held.
    pub decref: fn(usize),
    /// `PyObject_Repr(ptr)`.
    pub repr: fn(usize) -> Result<String, RuntimeError>,
    /// `PyObject_Str(ptr)`.
    pub str: fn(usize) -> Result<String, RuntimeError>,
    /// `PyObject_Hash(ptr)`.
    pub hash: fn(usize) -> Result<i64, RuntimeError>,
    /// `PyObject_IsTrue(ptr)`.
    pub is_true: fn(usize) -> Result<bool, RuntimeError>,
    /// `PyObject_Call(ptr, args, kwargs)`.
    pub call: fn(usize, &[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
    /// `PyObject_GetAttrString(ptr, name)`.
    pub getattr: fn(usize, &str) -> Result<Object, RuntimeError>,
    /// Whether an attribute read of an instance of the type at this address
    /// is the generic one, on a type whose instances have no dictionary.
    pub plain_getattr: fn(usize) -> bool,
    /// Whether attribute reads of the objects of the extension type are the
    /// generic ones, which ask the object's own dictionary too.
    pub generic_getattr: fn(usize) -> bool,
    /// See [`set_in_dict`].
    pub set_in_dict: fn(usize, &str, Option<&Object>) -> Result<bool, RuntimeError>,
    /// `PyObject_GetItem(ptr, key)`.
    pub getitem: fn(usize, &Object) -> Result<Object, RuntimeError>,
    /// `PyObject_SetItem` / `PyObject_DelItem` (value `None` ⇒ delete).
    pub setitem: fn(usize, &Object, Option<&Object>) -> Result<(), RuntimeError>,
    /// `PyObject_Length(ptr)`.
    pub length: fn(usize) -> Result<isize, RuntimeError>,
    /// `PySequence_Check(ptr)` — true iff the foreign type exposes
    /// `tp_as_sequence->sq_item`. Used to replicate CPython's
    /// `PyObject_GetIter` legacy-sequence fallback: an object with no
    /// `tp_iter` but a sequence `__getitem__` (numpy's `_array_converter`,
    /// reached by `np.unique`/`np.quantile`) is still iterable via
    /// `PySeqIter`. Without this the VM reported such an object as
    /// "not iterable" and unpacking (`ar_, = conv`) raised.
    pub sequence_check: fn(usize) -> bool,
    /// `PyObject_GetIter(ptr)`.
    pub iter: fn(usize) -> Result<Object, RuntimeError>,
    /// `PyIter_Next(ptr)` — `Ok(None)` at exhaustion.
    pub iternext: fn(usize) -> Result<Option<Object>, RuntimeError>,
    /// `PyNumber_*`/sequence binary op. Either operand may be foreign;
    /// returns the VM `NotImplemented` singleton when C declines so the
    /// VM's dispatcher can keep looking.
    pub binop: fn(BinOpKind, &Object, &Object) -> Result<Object, RuntimeError>,
    /// `PySequence_Concat(a, b)` — the *left slot* concatenation protocol
    /// (`operator.concat`): the left type's real C `sq_concat` (numpy's
    /// `array_concat` raises its canonical TypeError here), then the
    /// `nb_add` fallback for `PySequence_Check` pairs, else
    /// "'…' object can't be concatenated" (RFC 0076 WS1).
    pub seq_concat: fn(&Object, &Object) -> Result<Object, RuntimeError>,
    /// `tp_flags` of a readied C extension type (`TypeObject::c_ext_ptr`).
    /// Lets `validate_bases` honour a foreign type's missing
    /// `Py_TPFLAGS_BASETYPE` — `class Y(np.flexible)` must raise "not an
    /// acceptable base type" (RFC 0076 WS1, numpy test_gh_23737).
    pub type_flags: fn(usize) -> u64,
    /// See [`number`].
    pub number: fn(usize) -> Option<Object>,
    /// Live `d_getset->doc` of a harvested C getset descriptor. An
    /// extension can write the docstring into the C struct *after* the
    /// type was readied (numpy's `add_docstring(np.ndarray.flat, …)` at
    /// import), so the VM `Property`'s harvested snapshot goes stale;
    /// `__doc__` reads through here first (RFC 0076 WS1, test_umath
    /// TestAddDocstring).
    pub getset_live_doc: fn(&Object) -> Option<String>,
    /// `PyObject_RichCompare`. Returns `NotImplemented` when C declines.
    pub compare: fn(CompareKind, &Object, &Object) -> Result<Object, RuntimeError>,
    /// Resolve `type(ptr)` to a VM object (an [`Object::Type`] when the
    /// type is bridged; falls back to a foreign proxy of the type).
    pub get_type: fn(usize) -> Object,
    /// `PyNumber_Float(ptr)` — drive the foreign type's `nb_float`
    /// (then `nb_index`) conversion. Returns an [`Object::Float`]. Lets
    /// `float(np.float64(x))` and friends round-trip a numpy scalar
    /// without WeavePy having to interpret its bytes.
    pub as_float: fn(usize) -> Result<Object, RuntimeError>,
    /// `PyNumber_Long(ptr)` — drive `nb_int` (then `nb_index`). Returns an
    /// `Object::Int`/`Long`/`Bool` (`int(np.uint32(x))`).
    pub as_int: fn(usize) -> Result<Object, RuntimeError>,
    /// `PyNumber_Index(ptr)` — drive `nb_index` (loss-less integer view).
    /// Returns an `Object::Int`/`Long`/`Bool`; errors when the type has no
    /// `nb_index` (e.g. a float scalar used as an index).
    pub as_index: fn(usize) -> Result<Object, RuntimeError>,
    /// `memoryview(ptr)` — acquire the foreign object's buffer
    /// (`PyObject_GetBuffer` with `PyBUF_FULL_RO`) and wrap it in a VM
    /// [`Object::MemoryView`] that faithfully carries the exporter's
    /// `format`/`itemsize`/`shape`/`strides` (e.g. numpy's `'O'`/8 object
    /// arrays). Errors when the type does not export the buffer protocol.
    pub get_buffer: fn(usize) -> Result<Object, RuntimeError>,
    /// `memoryview(obj)` for an arbitrary VM object that crosses into C with
    /// its own buffer protocol — a numpy `ndarray` crosses as a faithful
    /// [`Object::Instance`] (wearing its real C type), not an
    /// [`Object::Foreign`], so it has no raw soul pointer. The bridge marshals
    /// the object to a `*mut PyObject` ([`crate::object::into_owned`]) and
    /// drives `PyMemoryView_FromObject` on it. Errors (with the C-side
    /// `TypeError`) when the type does not export the buffer protocol.
    pub get_buffer_obj: fn(&Object) -> Result<Object, RuntimeError>,
    /// Convert an *owned* `PyObject*` — a `new` reference returned by a C
    /// function — into a VM object, consuming the reference. NULL raises
    /// the pending C exception. Backs ctypes' `py_object` restype
    /// (`pythonapi.PyBytes_FromFormat(...)` in `test_bytes.test_from_format`).
    pub steal_object: fn(usize) -> Result<Object, RuntimeError>,
    /// Convert a *borrowed* `PyObject*` into a VM object without touching
    /// its reference count — the ctypes `py_object` *callback argument*
    /// direction (callbacks.c `getfunc` on a `PyObject*` the C caller
    /// still owns). NULL raises `ValueError("PyObject is NULL")`.
    pub borrow_object: fn(usize) -> Result<Object, RuntimeError>,
    /// Marshal a VM object to a *new owned* `PyObject*` reference — the
    /// ctypes `py_object` argument direction. Pair every call with a
    /// [`Self::release_object_ptr`] once the C call has returned.
    pub object_to_owned_ptr: fn(&Object) -> usize,
    /// Release an owned `PyObject*` minted by [`Self::object_to_owned_ptr`]
    /// (a plain `Py_DECREF`).
    pub release_object_ptr: fn(usize),
    /// `Py_TYPE(descr)->tp_descr_get(descr, obj, owner)` — bind a foreign
    /// descriptor found in a class MRO (RFC 0066 WS3). `instance` is the
    /// VM `None` for class access (crossing as C `NULL`, per CPython's
    /// `type_getattro`). Returns `Ok(None)` when the foreign type carries
    /// no `tp_descr_get`, in which case the caller uses the descriptor
    /// value unchanged — CPython's plain class attribute. pybind11 wraps
    /// every registered method in a C `instancemethod` whose `tp_descr_get`
    /// yields the bound method; without this hook such attributes crossed
    /// unbound and calls lost `self`.
    pub descr_get: fn(usize, &Object, &Object) -> Result<Option<Object>, RuntimeError>,
    /// The C-API layer's *handled* exception (`tstate->exc_info->exc_value`,
    /// the slot `PyErr_SetHandledException` / Cython's `__Pyx_GetException`
    /// maintain), or `None` when clear. `sys.exc_info()` consults this when
    /// the VM's own handled-exception stack is empty: Python code invoked
    /// from inside a compiled `except` block (gevent's Cython
    /// `_notify_link_list` does `hub.handle_error((link, self),
    /// *sys.exc_info())`) has no VM-side handler frame, so without this
    /// bridge the caught exception is invisible and gevent reports
    /// `issubclass() arg 1 must be a class` from `handle_error(None, None,
    /// None)` (RFC 0072 WS2).
    pub handled_exception: fn() -> Option<Object>,
    /// Take the C-API layer's *pending* exception (the `PyErr_Occurred`
    /// slot), if any, as a VM error. ctypes consults this after every
    /// `FUNCFLAG_PYTHONAPI` call (`PyDLL` / `ctypes.pythonapi`): CPython's
    /// `_call_function_pointer` raises whatever the callee left pending
    /// regardless of the return value, which is how a `-1` from
    /// `PyUnicodeWriter_WriteChar(w, 0x110000)` reaches Python as the
    /// `ValueError` it set (RFC 0077 WS12).
    pub take_pending_error: fn() -> Option<RuntimeError>,
    /// See [`class_changed`].
    pub class_changed: fn(&Object),
}

static HOOKS: OnceLock<ForeignHooks> = OnceLock::new();

/// Install the cpyext bridge. Idempotent; a second call is ignored.
pub fn install(hooks: ForeignHooks) {
    let _ = HOOKS.set(hooks);
}

/// The instance `obj` has another class now (`obj.__class__ = C`): the struct
/// that C knows it by, if any, gets that one's type.
pub(crate) fn class_changed(obj: &Object) {
    if let (Object::Instance(inst), Some(hooks)) = (obj, HOOKS.get()) {
        if inst.c_body.is_set() {
            (hooks.class_changed)(obj);
        }
    }
}

/// True once the binary-ABI layer has installed its bridge.
pub fn is_installed() -> bool {
    HOOKS.get().is_some()
}

fn hooks() -> Result<&'static ForeignHooks, RuntimeError> {
    HOOKS
        .get()
        .ok_or_else(|| RuntimeError::Internal("foreign-object bridge not installed".to_owned()))
}

/// Construct a foreign proxy soul for `ptr`, pinning one reference.
/// `class` has its type's names.
/// Returns the raw soul; the caller wraps it in [`Object::Foreign`].
pub fn wrap(ptr: usize, class: Rc<ForeignClass>) -> Rc<PyForeignSoul> {
    if soul_trace_enabled() {
        eprintln!("[SOUL-WRAP] ptr=0x{ptr:x} type={}", class.tp_name);
    }
    if let Some(h) = HOOKS.get() {
        (h.incref)(ptr);
    }
    Rc::new(PyForeignSoul { ptr, class })
}

/// Whether the instances of the extension type `class` are known to lack the
/// attribute `name`: their type reads attributes the generic way, and an
/// earlier read found the class without it.
pub fn instances_lack(class: &ForeignClass, name: &Object) -> bool {
    let Object::Str(name) = name else {
        return false;
    };
    if crate::object::exotic_str_keys_possible() || &**name == "__class__" {
        return false;
    }
    class.known.get().is_some_and(|c| {
        reads_plainly(c)
            && c.verdict_cached(crate::types::Verdict::ValueAttrMissing, name) == Some(true)
    })
}

/// [`wrap`] of a reference that the soul takes over.
#[inline(always)]
pub fn adopt(ptr: usize, class: Rc<ForeignClass>) -> Rc<PyForeignSoul> {
    if debugging() && soul_trace_enabled() {
        eprintln!("[SOUL-ADOPT] ptr=0x{ptr:x} type={}", class.tp_name);
    }
    Rc::new(PyForeignSoul { ptr, class })
}

// --- VM-facing operations (thin wrappers that surface a clean error
//     when the bridge is absent). ---

/// Consume an owned `PyObject*` returned by a C function and produce the
/// VM object it denotes (ctypes `py_object` restype). NULL surfaces the
/// pending C exception.
pub fn steal_object(ptr: usize) -> Result<Object, RuntimeError> {
    (hooks()?.steal_object)(ptr)
}

/// The pending C-API exception, if one is set, taken as a VM error (see
/// [`ForeignHooks::take_pending_error`]). `None` when no cpyext bridge is
/// installed or nothing is pending.
pub fn take_pending_error() -> Option<RuntimeError> {
    hooks().ok().and_then(|h| (h.take_pending_error)())
}

/// Convert a *borrowed* `PyObject*` (ctypes `py_object` callback argument)
/// into a VM object; the reference stays with the C caller.
pub fn borrow_object(ptr: usize) -> Result<Object, RuntimeError> {
    (hooks()?.borrow_object)(ptr)
}

/// Mint a new owned `PyObject*` for `obj` (ctypes `py_object` argument).
/// Release it with [`release_object_ptr`] after the call returns.
pub fn object_to_owned_ptr(obj: &Object) -> Result<usize, RuntimeError> {
    Ok((hooks()?.object_to_owned_ptr)(obj))
}

/// Release an owned `PyObject*` minted by [`object_to_owned_ptr`].
pub fn release_object_ptr(ptr: usize) {
    if let Some(h) = HOOKS.get() {
        (h.release_object_ptr)(ptr);
    }
}

/// The C-API layer's handled exception, or `None` when the slot is clear
/// (or the bridge is not installed). See [`ForeignHooks::handled_exception`].
pub fn capi_handled_exception() -> Option<Object> {
    HOOKS.get().and_then(|h| (h.handled_exception)())
}

pub fn repr(s: &PyForeignSoul) -> Result<String, RuntimeError> {
    match hooks() {
        Ok(h) => (h.repr)(s.ptr),
        Err(_) => Ok(format!("<{} object at 0x{:x}>", s.type_name, s.ptr)),
    }
}

pub fn str_(s: &PyForeignSoul) -> Result<String, RuntimeError> {
    match hooks() {
        Ok(h) => (h.str)(s.ptr),
        Err(_) => repr(s),
    }
}

pub fn hash(s: &PyForeignSoul) -> Result<i64, RuntimeError> {
    // The hook turns a C hash error into Err before returning here. Keep
    // successful values consistent with PyObject_Hash's normalization and
    // the VM's cached hashes, including weak references to foreign objects.
    (hooks()?.hash)(s.ptr).map(|value| if value == -1 { -2 } else { value })
}

pub fn is_true(s: &PyForeignSoul) -> bool {
    match hooks() {
        Ok(h) => (h.is_true)(s.ptr).unwrap_or(true),
        Err(_) => true,
    }
}

/// `PyObject_IsTrue(ptr)` that *propagates* a pending C exception as a
/// `RuntimeError` rather than swallowing it to `true`. CPython truth-tests
/// with `PyObject_IsTrue`, and a *multi-element* numpy array's `nb_bool`
/// raises `ValueError` ("The truth value of an array with more than one
/// element is ambiguous"). Every boolean context that can surface an error
/// — `PyObject_RichCompareBool` (membership / `list.index` / equality
/// containment), `any`/`all`/`filter` — must see that raise; the infallible
/// [`is_true`] above is only for the short-circuit sites (`if`, `and`/`or`)
/// whose ambient error check catches the pending exception separately.
pub fn is_true_checked(s: &PyForeignSoul) -> Result<bool, RuntimeError> {
    (hooks()?.is_true)(s.ptr)
}

pub fn call(
    s: &PyForeignSoul,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    (hooks()?.call)(s.ptr, args, kwargs)
}

pub fn getattr(s: &PyForeignSoul, name: &str) -> Result<Object, RuntimeError> {
    (hooks()?.getattr)(s.ptr, name)
}

/// The class of `obj`, an object of an extension's own or an instance of an
/// extension's own type (not of a Python class that derives from one) that
/// is read by the generic lookup.
#[inline]
pub(crate) fn ext_class(obj: &Object) -> Option<&TypeObject> {
    match obj {
        Object::Foreign(s) => class(s).map(|c| &**c),
        Object::Instance(inst) if inst.c_body.is_struct() && inst.native.get().is_none() => {
            Some(inst.cls_raw())
                .filter(|c| c.c_ext_ptr.get() != 0 && crate::Interpreter::default_getattribute(c))
        }
        _ => None,
    }
}

/// The class of `obj`, [`ext_class`]'s, when it alone decides what an
/// attribute read of `obj` finds: the read is the generic one, no
/// `__getattr__` waits behind it, and `obj` has no dictionary.
pub(crate) fn plain_class(obj: &Object) -> Option<&TypeObject> {
    let cls = ext_class(obj)?;
    reads_plainly(cls).then_some(cls)
}

/// The class of `obj`, [`ext_class`]'s, when it and the dictionary that `obj`
/// keeps with the VM decide what an attribute read of `obj` finds.
pub(crate) fn generic_class(obj: &Object) -> Option<&TypeObject> {
    let cls = ext_class(obj)?;
    (hooks().is_ok_and(|h| (h.generic_getattr)(cls.c_ext_ptr.get()))
        && !cls.dunder(crate::types::Dunder::GetAttr).present())
    .then_some(cls)
}

/// Whether the extension type `cls` alone decides what an attribute read of
/// its instances finds (see [`plain_class`]).
fn reads_plainly(cls: &TypeObject) -> bool {
    hooks().is_ok_and(|h| (h.plain_getattr)(cls.c_ext_ptr.get()))
        && crate::Interpreter::default_getattribute(cls)
        && !cls.dunder(crate::types::Dunder::GetAttr).present()
}

/// `name = value`, or a deletion for none, in the dictionary that the type of
/// `s` gives it room for (`tp_dictoffset`): `false` if there's no such room.
pub fn set_in_dict(
    s: &PyForeignSoul,
    name: &str,
    value: Option<&Object>,
) -> Result<bool, RuntimeError> {
    (hooks()?.set_in_dict)(s.ptr, name, value)
}

pub fn getitem(s: &PyForeignSoul, key: &Object) -> Result<Object, RuntimeError> {
    (hooks()?.getitem)(s.ptr, key)
}

pub fn setitem(
    s: &PyForeignSoul,
    key: &Object,
    value: Option<&Object>,
) -> Result<(), RuntimeError> {
    (hooks()?.setitem)(s.ptr, key, value)
}

pub fn length(s: &PyForeignSoul) -> Result<isize, RuntimeError> {
    (hooks()?.length)(s.ptr)
}

/// True iff the foreign object's C type is a sequence (`sq_item` set).
/// Falls back to `false` when the bridge is absent (pure-VM build has no
/// foreign objects). Mirrors `PySequence_Check` for the legacy-iterator
/// fallback in [`crate::Interpreter::make_iter`].
pub fn sequence_check(s: &PyForeignSoul) -> bool {
    match hooks() {
        Ok(h) => (h.sequence_check)(s.ptr),
        Err(_) => false,
    }
}

pub fn iter(s: &PyForeignSoul) -> Result<Object, RuntimeError> {
    (hooks()?.iter)(s.ptr)
}

pub fn iternext(s: &PyForeignSoul) -> Result<Option<Object>, RuntimeError> {
    (hooks()?.iternext)(s.ptr)
}

pub fn binop(op: BinOpKind, a: &Object, b: &Object) -> Result<Object, RuntimeError> {
    (hooks()?.binop)(op, a, b)
}

/// `PySequence_Concat(a, b)` — the left operand's `sq_concat` slot
/// protocol (`operator.concat`; RFC 0076 WS1). `Err` when the bridge
/// is absent so the caller can apply its pure fallback.
pub fn seq_concat(a: &Object, b: &Object) -> Result<Object, RuntimeError> {
    (hooks()?.seq_concat)(a, b)
}

/// True when the cpyext bridge is installed (so [`seq_concat`] can
/// dispatch a real C `sq_concat` slot).
pub fn has_seq_concat() -> bool {
    HOOKS.get().is_some()
}

/// `tp_flags` of a readied foreign type; 0 when the bridge is absent.
pub fn type_flags(ptr: usize) -> u64 {
    HOOKS.get().map_or(0, |h| (h.type_flags)(ptr))
}

/// The `float` or `complex` that `s` is, when its type is a subtype of one of
/// these (`numpy.float64`, `numpy.complex128`): the value in its struct, which
/// `float`'s and `complex`'s own methods read. No code runs. `None` for any
/// other object.
pub fn number(s: &PyForeignSoul) -> Option<Object> {
    HOOKS.get().and_then(|h| (h.number)(s.ptr))
}

/// Live C-side docstring of a harvested getset descriptor (`None` when
/// the bridge is absent, the property has no faithful box, or the C
/// `doc` slot is still NULL).
pub fn getset_live_doc(prop: &Object) -> Option<String> {
    HOOKS.get().and_then(|h| (h.getset_live_doc)(prop))
}

pub fn compare(op: CompareKind, a: &Object, b: &Object) -> Result<Object, RuntimeError> {
    (hooks()?.compare)(op, a, b)
}

pub fn get_type(s: &PyForeignSoul) -> Object {
    match hooks() {
        Ok(h) => (h.get_type)(s.ptr),
        Err(_) => Object::None,
    }
}

pub fn as_float(s: &PyForeignSoul) -> Result<Object, RuntimeError> {
    (hooks()?.as_float)(s.ptr)
}

pub fn as_int(s: &PyForeignSoul) -> Result<Object, RuntimeError> {
    (hooks()?.as_int)(s.ptr)
}

pub fn as_index(s: &PyForeignSoul) -> Result<Object, RuntimeError> {
    (hooks()?.as_index)(s.ptr)
}

pub fn get_buffer(s: &PyForeignSoul) -> Result<Object, RuntimeError> {
    (hooks()?.get_buffer)(s.ptr)
}

pub fn get_buffer_obj(obj: &Object) -> Result<Object, RuntimeError> {
    (hooks()?.get_buffer_obj)(obj)
}

/// `PyNumber_Float` over an arbitrary VM object, marshalled through the
/// bridge. The float method receivers use it for instances of *foreign*
/// float subclasses (numpy's `float64` and Python subclasses of it)
/// whose double lives only in C storage — CPython's `float.__ceil__`
/// reads `ob_fval` straight off any float instance (RFC 0075 WS8).
pub fn as_float_obj(obj: &Object) -> Result<Object, RuntimeError> {
    let h = hooks()?;
    let p = (h.object_to_owned_ptr)(obj);
    if p == 0 {
        return Err(crate::error::type_error("float expected"));
    }
    let r = (h.as_float)(p);
    (h.release_object_ptr)(p);
    r
}

/// Bind a foreign descriptor through its C type's `tp_descr_get`
/// (RFC 0066 WS3). `Ok(None)` ⇒ the foreign type is not a descriptor
/// (no slot) and the caller should use the value unchanged. Absent
/// bridge (pure-VM build) ⇒ `Ok(None)` for the same pass-through.
pub fn descr_get(
    s: &PyForeignSoul,
    instance: &Object,
    owner: &Object,
) -> Result<Option<Object>, RuntimeError> {
    match hooks() {
        Ok(h) => (h.descr_get)(s.ptr, instance, owner),
        Err(_) => Ok(None),
    }
}
