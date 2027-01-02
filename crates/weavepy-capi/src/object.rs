//! `PyObject` layout and the bridge to WeavePy's native [`Object`].
//!
//! Every C-extension-visible value is a heap-allocated [`PyObjectBox`]
//! whose first two fields ([`ob_refcnt`](PyObject::ob_refcnt) and
//! [`ob_type`](PyObject::ob_type)) match `struct _object` from
//! `Python.h` exactly. The remainder is private to this crate and
//! holds the [`weavepy_vm::object::Object`] payload that backs the
//! value.
//!
//! Pointers handed to C code are always `*mut PyObject` — i.e. a
//! pointer to the prefix of the box. Casting back to
//! `*mut PyObjectBox` is sound because the prefix is the first
//! field; we never move or reshape a live box.
//!
//! ## Reference counting
//!
//! - Newly-built boxes start at refcount **1**: the caller owns the
//!   reference. Returning the pointer to C "transfers" the
//!   reference; receiving a pointer back from C is implicitly
//!   "borrowing" unless documented otherwise.
//! - [`Py_IncRef`] bumps; [`Py_DecRef`] decrements; refcount zero
//!   drops the box (which in turn drops the underlying Rust
//!   `Object`).
//! - Singletons (`Py_None`, `Py_True`, `Py_False`,
//!   `Py_NotImplemented`, `Py_Ellipsis`) live in `static` storage
//!   with a sentinel "immortal" refcount; refcount mutations are
//!   no-ops on them.
//! - Static type objects (the bridged built-ins:
//!   `int`/`str`/`type`/etc.) are also immortal.

use std::ffi::c_void;
use std::ptr;
use weavepy_vm::shared_value::{SharedStr, ThinArc};

use weavepy_vm::object::Object;

use crate::types::PyTypeObject;

/// Layout matches `struct _object` in `Python.h` exactly.
///
/// The fields are deliberately `pub` and named to mirror CPython.
/// The C compiler dereferences `ob_refcnt` and `ob_type` directly
/// through this view (via [`Py_TYPE`]/[`Py_REFCNT`] macros).
#[repr(C)]
#[derive(Debug)]
pub struct PyObject {
    pub ob_refcnt: PySsizeT,
    pub ob_type: *mut PyTypeObject,
}

pub type PySsizeT = isize;
pub type PyHashT = isize;

/// Refcount value used to mark an object as immortal.
///
/// This mirrors CPython 3.13's `_Py_IMMORTAL_REFCNT` **exactly**: on a
/// 64-bit build it is `UINT_MAX` (`0xFFFF_FFFF`), i.e. all of the *low*
/// 32 bits set. The precise value matters for binary-ABI compatibility
/// (RFC 0043): a stock CPython extension compiled against the real
/// headers carries an *inlined* `Py_INCREF`/`Py_DECREF` that the host
/// cannot intercept, and those inline forms decide immortality by
/// reading the low 32-bit half-word (`_Py_IsImmortal` tests
/// `(int32_t)ob_refcnt < 0`, true for `0xFFFF_FFFF`). With the old
/// `isize::MAX/2 - 1` sentinel the low half-word was `0xFFFF_FFFE`, so a
/// stock inlined refcount op would *not* recognise a WeavePy singleton /
/// static type as immortal and could mutate (and ultimately free) it.
///
/// On 64-bit the high 32 bits are zero, so a `>= IMMORTAL_REFCNT` test
/// still cleanly separates the (immortal) statics from realistic mortal
/// counts, and [`is_immortal_refcnt`] additionally accepts any value
/// whose low-32 sign bit is set (matching `_Py_IsImmortal`).
pub const IMMORTAL_REFCNT: PySsizeT = 0xFFFF_FFFF;

/// CPython-faithful immortality predicate (`_Py_IsImmortal`).
///
/// On 64-bit, an object is immortal iff the low 32 bits, read as a
/// signed `i32`, are negative — i.e. bit 31 is set. This matches the
/// inline check stock extensions compile in, so the function-call and
/// inlined refcount paths agree on the same object.
#[inline]
pub fn is_immortal_refcnt(refcnt: PySsizeT) -> bool {
    ((refcnt as u32) as i32) < 0
}

/// Heap-allocated extended box.
///
/// The first field shadows [`PyObject`] exactly so a `*mut
/// PyObjectBox` is interchangeable with a `*mut PyObject` for the
/// fields the C ABI cares about.
#[repr(C)]
pub struct PyObjectBox {
    pub head: PyObject,
    /// C-visible exception tail (RFC 0072 WS3): the fields of CPython's
    /// `PyBaseExceptionObject` (+ `PyStopIterationObject.value`) at their
    /// exact ABI offsets. Compiled Cython reads them *directly* — its
    /// generator/coroutine return path fetches the result with
    /// `((PyStopIterationObject *)ev)->value` when `Py_IS_TYPE(ev,
    /// PyExc_StopIteration)` holds, and `__Pyx_ErrRestore` compares
    /// `((PyBaseExceptionObject *)value)->traceback` before calling
    /// `PyException_SetTraceback`. With the payload at offset 16 those
    /// reads landed inside the Rust `PayloadCell` (or past the
    /// allocation), so every awaited uvloop coroutine "returned" None.
    /// The tail costs 64 bytes per box and is all-NULL except for
    /// exception instances, which [`mint_instance_box`] fills.
    pub exc: ExcFields,
    pub payload: PayloadCell,
}

/// See [`PyObjectBox::exc`]. Field order and padding mirror CPython
/// 3.13's `PyBaseExceptionObject` after `PyObject_HEAD` (offsets 16–64)
/// plus the single-pointer tail subclasses append at offset 72
/// (`StopIteration.value` / `SystemExit.code`).
#[repr(C)]
pub struct ExcFields {
    pub dict: *mut PyObject,      // +16
    pub args: *mut PyObject,      // +24
    pub notes: *mut PyObject,     // +32
    pub traceback: *mut PyObject, // +40
    pub context: *mut PyObject,   // +48
    pub cause: *mut PyObject,     // +56
    pub suppress_context: u8,     // +64
    /// Whether C raised the exception: see [`note_raised`].
    pub raised: u8, // +65
    _pad: [u8; 6],
    pub value: *mut PyObject, // +72
}

impl Default for ExcFields {
    fn default() -> Self {
        Self {
            dict: std::ptr::null_mut(),
            args: std::ptr::null_mut(),
            notes: std::ptr::null_mut(),
            traceback: std::ptr::null_mut(),
            context: std::ptr::null_mut(),
            cause: std::ptr::null_mut(),
            suppress_context: 0,
            raised: 0,
            _pad: [0; 6],
            value: std::ptr::null_mut(),
        }
    }
}

impl ExcFields {
    /// The owned references the tail holds (fill-time `into_owned`
    /// results); released by [`free_box`].
    fn owned_fields(&self) -> [*mut PyObject; 2] {
        [self.args, self.value]
    }
}

// ---------------------------------------------------------------------------
// WeavePy-minted pointer registry (RFC 0046, wave 4).
//
// A real C extension (numpy) allocates many objects of its *own* — static
// `PyArray_Descr`s, builtin function objects, type objects — by paths that
// never touch WeavePy's allocator. Such a "foreign" `*mut PyObject` is not a
// `PyObjectBox`, a mirror, an instance body, or a capsule; interpreting its
// bytes as any of those corrupts memory ([`clone_object`] reading a bogus
// payload; [`free_box`] `Box::from_raw`-ing foreign storage).
//
// To tell ours from foreign *soundly* (no speculative reads at guessed
// offsets) we record every public pointer WeavePy hands to C in this set and
// remove it when the storage is released. A pointer that is **not** present
// (and is neither a static singleton nor a type object) is foreign, and is
// proxied into the VM as [`weavepy_vm::object::Object::Foreign`].
// ---------------------------------------------------------------------------

use crate::lock::GilMutex;
use std::collections::HashMap;

static MINTED: crate::ptrset::PtrBits = crate::ptrset::PtrBits::new();

// ---- TEMP foreign-soul liveness tracker (WEAVEPY_TRACK_SOULS) ------------
// Precise premature-free detector for foreign proxies. `fwd_incref` /
// `fwd_decref` (the ForeignHooks incref/decref) are called *exactly* when a
// `PyForeignSoul` is born / dies, so this map counts how many live souls
// reference each foreign pointer. If `free_box` frees a foreign box while its
// soul count is still > 0, some path over-decref'd the C refcount and the VM
// still holds a dangling proxy — the merge UAF. Gated on an env var.
static SOULS: GilMutex<Option<HashMap<usize, u32>>> = GilMutex::new(None);

pub fn track_souls_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_TRACK_SOULS").is_some())
}

pub fn soul_inc(p: usize) {
    if !track_souls_enabled() || p == 0 {
        return;
    }
    if let Ok(mut g) = SOULS.lock() {
        *g.get_or_insert_with(HashMap::new).entry(p).or_insert(0) += 1;
    }
}

/// Decrement the live-soul count for `p`. Must be called *before* the
/// underlying `Py_DecRef`, so that the last soul's own decref (which frees
/// the box) sees a zero count and is not flagged.
pub fn soul_dec(p: usize) {
    if !track_souls_enabled() || p == 0 {
        return;
    }
    if let Ok(mut g) = SOULS.lock() {
        if let Some(m) = g.as_mut() {
            if let Some(c) = m.get_mut(&p) {
                *c = c.saturating_sub(1);
                if *c == 0 {
                    m.remove(&p);
                }
            }
        }
    }
}

fn soul_count(p: usize) -> u32 {
    if !track_souls_enabled() || p == 0 {
        return 0;
    }
    SOULS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().and_then(|m| m.get(&p).copied()))
        .unwrap_or(0)
}

pub fn freebox_trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_FREEBOX_TRACE").is_some())
}

thread_local! {
    static FREEBOX_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct FreeBoxDepthGuard;
impl FreeBoxDepthGuard {
    fn enter() -> Self {
        FREEBOX_DEPTH.with(|c| c.set(c.get() + 1));
        FreeBoxDepthGuard
    }
}
impl Drop for FreeBoxDepthGuard {
    fn drop(&mut self) {
        FREEBOX_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

pub(crate) unsafe fn debug_type_name(p: *mut PyObject) -> String {
    if p.is_null() {
        return "<null>".to_string();
    }
    let ty = unsafe { (*p).ob_type };
    if ty.is_null() {
        return "<null-type>".to_string();
    }
    let np = unsafe { (*(ty as *mut crate::layout::PyTypeObjectFull)).tp_name };
    if np.is_null() {
        return "<null-name>".to_string();
    }
    unsafe { std::ffi::CStr::from_ptr(np) }
        .to_string_lossy()
        .into_owned()
}

/// Record `p` as a WeavePy-minted public pointer. Called by every mint
/// site (box, mirror body, instance body, capsule) so [`is_weavepy_owned`]
/// can later distinguish it from a foreign extension object.
pub fn register_minted(p: *mut PyObject) {
    if p.is_null() {
        return;
    }
    MINTED.insert(p as usize);
}

/// Drop `p` from the minted set when its storage is released.
pub fn unregister_minted(p: *mut PyObject) {
    if p.is_null() {
        return;
    }
    MINTED.remove(p as usize);
}

/// True iff `p` is a live pointer WeavePy itself minted (box / mirror /
/// instance body / capsule). A non-owned, non-singleton, non-type
/// pointer is a *foreign* extension object.
#[inline]
pub fn is_weavepy_owned(p: *mut PyObject) -> bool {
    !p.is_null() && MINTED.contains(p as usize)
}

impl std::fmt::Debug for PyObjectBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PyObjectBox")
            .field("ob_refcnt", &self.head.ob_refcnt)
            .field("ob_type", &self.head.ob_type)
            .field("payload", &self.payload)
            .finish_non_exhaustive()
    }
}

/// Per-box payload. Most boxes carry a single [`Object`]; some
/// (capsules, modules with C-side state) carry an additional
/// `void*` slot.
#[derive(Debug)]
pub struct PayloadCell {
    /// The bridged Rust object. `Object::None` is the sentinel
    /// "no payload" value used for static types whose identity
    /// does not depend on a wrapped object.
    pub obj: Object,
    /// Extra C-side state (capsule pointer, module-state, etc.).
    pub user_data: *mut c_void,
    /// Optional destructor invoked when the box is freed. Used by
    /// capsules.
    pub destructor: Option<unsafe extern "C" fn(*mut PyObject)>,
    /// The instance this identity box belongs to, once the box has been an
    /// argument of a C call. Such a box lives as long as its instance does,
    /// so a pointer the extension was only lent (numpy's
    /// `PyArrayIdentityHash` stores its keys without a reference) stays the
    /// instance's own pointer; `obj` pins the instance only while C holds a
    /// reference, and is `None` otherwise. An extension type's body follows
    /// the same rules (see [`crate::instance`]).
    pub home: Option<weavepy_vm::sync::Weak<weavepy_vm::types::PyInstance>>,
}

impl PayloadCell {
    pub fn from_object(obj: Object) -> Self {
        Self {
            obj,
            user_data: ptr::null_mut(),
            destructor: None,
            home: None,
        }
    }
}

/// Build a fresh box wrapping `obj`. Caller owns one reference.
///
/// SAFETY: the returned pointer must be released via
/// [`Py_DecRef`] (or by being handed off to the runtime, which
/// arranges its own decref).
#[allow(clippy::missing_safety_doc)]
pub fn into_owned(obj: Object) -> *mut PyObject {
    // Faithful built-in types cross into C as layout-faithful mirrors
    // (RFC 0043) so a stock extension's *inlined* field reads land on
    // real CPython-shaped memory. Everything else keeps the legacy
    // `PyObjectBox` (head + Rust payload) representation. These kinds are
    // none of the special ones below, so they go first.
    if crate::mirror::obj_is_faithful(&obj) {
        return crate::mirror::mirror_out(obj);
    }
    // RFC 0046 (wave 4): `None` crosses into C as the canonical
    // `&_Py_NoneStruct` singleton, never a fresh box. Stock extensions
    // test for it by pointer identity — the header's `Py_None` macro is
    // `(&_Py_NoneStruct)` and code writes `if (x == Py_None)` (numpy's
    // `_ArrayFunctionDispatcher.__new__` does exactly this on its first
    // argument). A minted box would compare unequal and silently take the
    // wrong branch. The singleton is immortal, so it needs no refcount
    // bump and is never freed.
    if matches!(obj, Object::None) {
        return crate::singletons::none_ptr();
    }
    if crate::boxes::takes(&obj) {
        return crate::boxes::out(obj);
    }
    // An instance that has crossed before keeps its pointer.
    if let Object::Instance(inst) = &obj {
        if inst.c_body.is_set() {
            return recross_instance(inst);
        }
    }
    let builtin_instance = matches!(&obj, Object::Instance(inst)
        if inst.with_cls(|c| c.flags.is_builtin));
    // RFC 0046 (wave 4): `Ellipsis` and `NotImplemented` are likewise
    // pointer-identity singletons on the C side. numpy's index parser
    // (`prepare_index` in `mapping.c`) recognises the ellipsis with a bare
    // `op == Py_Ellipsis` test; a freshly-minted box would compare unequal,
    // so `arr[-1, ...] = x` (numpy's own `linspace`) would raise "only
    // integers, slices (`:`), ellipsis (`...`) … are valid indices". Hand C
    // the static singletons (immortal, never freed) instead.
    if builtin_instance && weavepy_vm::vm_singletons::is_ellipsis(&obj) {
        return crate::singletons::ellipsis_ptr();
    }
    if builtin_instance && weavepy_vm::vm_singletons::is_not_implemented(&obj) {
        return crate::singletons::not_implemented_ptr();
    }
    // RFC 0076 WS5: a VM code object crosses as a faithful `PyCodeObject`
    // facade (identity-cached), so compiled `PyCode_Check` passes —
    // torch._dynamo's `skip_code(fn.__code__)` guards on exactly that.
    if matches!(obj, Object::Code(_)) {
        if let Some(p) = crate::code_obj::facade_for_vm_code(&obj) {
            unsafe { Py_IncRef(p) };
            return p;
        }
    }
    // RFC 0046 (wave 4): a foreign proxy round-trips back to the *same*
    // `PyObject*` the extension first gave us (identity is load-bearing —
    // numpy compares descrs/types by pointer). Hand C a fresh reference.
    if let Object::Foreign(s) = &obj {
        let p = s.ptr as *mut PyObject;
        if p.is_null() && env_flag!("WEAVEPY_DEBUG_TUPLE") {
            eprintln!("[into_owned] FOREIGN with NULL ptr!");
        }
        unsafe { Py_IncRef(p) };
        return p;
    }
    // RFC 0046 (wave 4): a type object's canonical `PyObject*` is the
    // `PyTypeObject` itself — numpy compares DType classes by pointer and
    // validates them with `Py_IS_TYPE(cls, &PyArrayDTypeMeta_Type)` (a
    // direct `cls->ob_type` read). Boxing an `Object::Type` would instead
    // mint an *instance* whose `ob_type` is the class, so resolve it to the
    // registered `PyTypeObject*` (static, heap, or readied) and hand C a
    // fresh reference to that.
    if let Object::Type(t) = &obj {
        // A type's canonical `PyObject*` is always a `PyTypeObject`. If
        // none is registered yet (a Python-defined class — e.g. a stdlib
        // type like `enum.Enum` — crossing into C for the first time),
        // mint one on demand rather than falling through to the generic
        // instance-box path, which would hand C a box wearing bare `type`
        // and lose the real metaclass (`Py_TYPE(cls)`).
        //
        // Use the *same* resolver order as `type_for_object` does for an
        // instance — `find → synth → install` — so a protocol class (one
        // whose instances drive a C-level `tp_iter`/`tp_iternext`/… read,
        // e.g. `itertools.cycle`) registers its slot-bearing synth type,
        // not a bare `install_user_type` shell. Otherwise the bare type
        // pollutes the registry and a later instance crossing finds it
        // first, losing `tp_iternext` ("cycle object is not an iterator").
        let p = crate::types::type_ptr_for_class(t)
            .or_else(|| crate::types::synth_type_for_class(t))
            .unwrap_or_else(|| crate::types::install_user_type(t));
        let p = p as *mut PyObject;
        unsafe { Py_IncRef(p) };
        return p;
    }
    // RFC 0066 WS6: a module crosses into C as one *stable, immortal*
    // box per module (keyed by native `Rc` identity), never a fresh
    // per-crossing box. Extensions routinely keep *borrowed* module
    // handles past the owning reference: pybind11's chained accessor
    // (`py::module_::import("builtins").attr("int")` held in a local,
    // matplotlib's ft2font init) stores just a borrowed handle while
    // the temporary that owned the module is decref'd at the end of
    // the statement — safe on CPython where modules sit in
    // `sys.modules` effectively forever, a dangling pointer with
    // per-crossing boxes. Modules are process-immortal here too, so
    // one immortal box is the faithful representation (and module
    // pointer identity across crossings now holds, as extensions
    // expect).
    if let Object::Module(m) = &obj {
        return stable_module_box(m);
    }
    // RFC 0076 WS1: a `property` crosses as one canonical box per native
    // property (keyed by `Rc` identity), like builtins do through the
    // mirror path's canonical cache. Extensions compare descriptors by
    // *pointer*: numpy's `PyArray_View` decides its dtype-propagation
    // path by testing `getattr(subtype, "dtype")` against the descriptor
    // it captured at import (`npy_static_pydata.ndarray_dtype_descr`);
    // a fresh box per crossing made every ndarray subclass look like it
    // overrode `dtype`, silently bypassing subclass `dtype` setters
    // (test_view_dtype_property_setter). The box is refcounted like any
    // legacy box; `free_box` evicts the cache entry.
    if let Object::Property(rc) = &obj {
        let key = weavepy_vm::sync::Rc::as_ptr(rc) as usize;
        // RFC 0076 WS5: a *harvested C getset* crosses as a byte-faithful
        // `getset_descriptor` (see [`GetSetDescrBox`]) — extensions
        // classify descriptors by `tp_name` and poke the struct directly
        // (torch's `add_docstr`).
        if let Some(meta) = weavepy_vm::descr_registry::lookup(&obj) {
            if matches!(meta.kind, weavepy_vm::descr_registry::DescrKind::GetSet) {
                let p = getset_descr_box(key, &obj, &meta);
                unsafe { Py_IncRef(p) };
                return p;
            }
        }
        if let Some(p) = PROPERTY_BOXES.again(key) {
            return p;
        }
        let ty = crate::types::type_for_object(&obj);
        let boxed = Box::new(PyObjectBox {
            head: PyObject {
                ob_refcnt: 1,
                ob_type: ty,
            },
            exc: ExcFields::default(),
            payload: PayloadCell::from_object(obj),
        });
        let raw = Box::into_raw(boxed) as *mut PyObject;
        register_minted(raw);
        PROPERTY_BOXES.put(key, raw);
        return raw;
    }
    // RFC 0045 (wave 3): a capsule round-trips as its original retained box
    // (the same pointer C first saw), not a fresh per-crossing box.
    if let Object::Capsule(rc) = &obj {
        return crate::capsule::capsule_box_from_soul(rc);
    }
    let ty = crate::types::type_for_object(&obj);
    // RFC 0045 (wave 3): an instance of an inline-storage extension type
    // crosses into C as its single, stable faithful body (so `self->field`
    // reads the same bytes on every crossing), not a fresh per-crossing
    // box. Every other object keeps the legacy `PyObjectBox`.
    if let Object::Instance(inst) = &obj {
        if env_flag!("WEAVEPY_TRACE_CTOR") {
            let path = if crate::types::is_inline_instance_type(ty) {
                "inline"
            } else if inst.c_body.get() != 0 {
                "cached_box"
            } else {
                "mint_box"
            };
            eprintln!(
                "[CTOR] into_owned name={} ty={:p} inline={} basicsize={} cls={} path={} c_body=0x{:x}",
                crate::types::ctor_trace_name(ty),
                ty,
                crate::types::is_inline_instance_type(ty),
                unsafe { (*ty).tp_basicsize },
                inst.cls().name,
                path,
                inst.c_body.get(),
            );
        }
        if crate::types::is_inline_instance_type(ty) {
            return crate::instance::instance_body_out(inst, ty);
        }
        // RFC 0047 (wave 5): a list/tuple-subclass instance crosses as a
        // faithful container body (see `instance::container_body_out`) so
        // stock `PyList_Check` + `PyList_GET_ITEM`/`Py_SIZE` macro reads
        // land on real slots.
        if let Some(p) = crate::instance::container_body_out(inst, ty) {
            return p;
        }
        // RFC 0046 (wave 4): a *non-inline* instance crosses as a single,
        // stable identity box cached in `c_body`. Stock extensions cache an
        // object by pointer and test it with `==`: numpy stashes
        // `npy_static_pydata._NoValue` at import and a ufunc reduction
        // detects "no initial value given" with `initial == _NoValue`. A
        // fresh per-crossing box would compare unequal, so numpy would treat
        // the `_NoValue` *sentinel* as a real initial value and try to coerce
        // it to the output dtype (`float(_NoValue)` → "a float is required").
        // Returning the same pointer every time makes the identity test hold.
        // The box still owns the instance strongly and is freed by C's
        // refcount exactly like the legacy box — `free_box` clears the cache.
        if let Some(p) = cached_instance_box(inst) {
            return p;
        }
        return mint_instance_box(inst, ty);
    }
    if let Some(p) = crate::idents::again(&obj) {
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
    let raw = Box::into_raw(boxed) as *mut PyObject;
    register_minted(raw);
    crate::idents::note(unsafe { &(*raw.cast::<PyObjectBox>()).payload.obj }, raw);
    raw
}

/// CPython's `PyGetSetDef` — the writable slot record a faithful
/// getset-descriptor box points its `d_getset` at.
#[repr(C)]
pub struct PyGetSetDefC {
    pub name: *const std::os::raw::c_char,
    pub get: *mut std::ffi::c_void,
    pub set: *mut std::ffi::c_void,
    pub doc: *const std::os::raw::c_char,
    pub closure: *mut std::ffi::c_void,
}

/// A byte-faithful `PyGetSetDescrObject` (RFC 0076 WS5). A harvested C
/// getset crosses back into C wearing `getset_descriptor` with a real
/// `d_getset` record: torch's `add_docstr(torch.Generator.device, …)`
/// gates on `strcmp(Py_TYPE(obj)->tp_name, "getset_descriptor")` and then
/// writes `((PyGetSetDescrObject *) obj)->d_getset->doc` straight into
/// the struct — a generic `property` box both failed the name check
/// ("don't know how to add docstring to type 'property'") and carries no
/// memory at offset 40 to take the write. The `PyGetSetDef` lives inline
/// so the box is self-contained; VM recovery goes through the
/// [`GETSET_DESCR_PAYLOAD`] side table (the layout has no payload slot).
#[repr(C)]
struct GetSetDescrBox {
    head: PyObject,                          // + 0
    d_type: *mut crate::types::PyTypeObject, // +16
    d_name: *mut PyObject,                   // +24
    d_qualname: *mut PyObject,               // +32
    d_getset: *mut PyGetSetDefC,             // +40
    getset: PyGetSetDefC,                    // +48 (d_getset points here)
}

/// One immortal faithful box per harvested getset descriptor, keyed by
/// the property's `Rc` identity. Descriptors live exactly as long as
/// their (immortal, readied) owning class, so the boxes are immortal too.
static GETSET_DESCR_BOXES: crate::lock::GilMutex<Option<std::collections::HashMap<usize, usize>>> =
    crate::lock::GilMutex::new(None);

/// Box pointer → the VM `Object::Property` it stands for, consulted by
/// [`clone_object`] (the faithful layout carries no Rust payload).
static GETSET_DESCR_PAYLOAD: crate::lock::GilMutex<
    Option<weavepy_vm::fasthash::FxHashMap<usize, Object>>,
> = crate::lock::GilMutex::new(None);
/// Whether [`GETSET_DESCR_PAYLOAD`] has ever had an entry.
static GETSET_DESCR_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The faithful `getset_descriptor` box for `obj` (a registry-tagged
/// harvested getset property), minting on first crossing.
fn getset_descr_box(
    rc_key: usize,
    obj: &Object,
    meta: &weavepy_vm::descr_registry::DescrMeta,
) -> *mut PyObject {
    if let Ok(g) = GETSET_DESCR_BOXES.lock() {
        if let Some(&p) = g.as_ref().and_then(|m| m.get(&rc_key)) {
            return p as *mut PyObject;
        }
    }
    let d_type = crate::types::type_ptr_for_class(&meta.objclass).unwrap_or(std::ptr::null_mut());
    let name_c = std::ffi::CString::new(meta.name.as_str())
        .unwrap_or_default()
        .into_raw();
    let d_name = crate::texts::make(&meta.name);
    let mut bx = Box::new(GetSetDescrBox {
        head: PyObject {
            ob_refcnt: IMMORTAL_REFCNT,
            ob_type: crate::types::PyGetSetDescr_Type.as_ptr(),
        },
        d_type,
        d_name,
        d_qualname: std::ptr::null_mut(),
        d_getset: std::ptr::null_mut(),
        getset: PyGetSetDefC {
            name: name_c,
            get: std::ptr::null_mut(),
            set: std::ptr::null_mut(),
            doc: meta
                .doc
                .and_then(|d| std::ffi::CString::new(d).ok())
                .map_or(std::ptr::null(), |c| c.into_raw() as *const _),
            closure: std::ptr::null_mut(),
        },
    });
    bx.d_getset = &mut bx.getset as *mut PyGetSetDefC;
    let raw = Box::into_raw(bx) as *mut PyObject;
    register_minted(raw);
    if let Ok(mut g) = GETSET_DESCR_BOXES.lock() {
        g.get_or_insert_with(Default::default)
            .insert(rc_key, raw as usize);
    }
    if let Ok(mut g) = GETSET_DESCR_PAYLOAD.lock() {
        g.get_or_insert_with(Default::default)
            .insert(raw as usize, obj.clone());
    }
    GETSET_DESCR_ANY.store(true, std::sync::atomic::Ordering::Release);
    raw
}

/// The VM object behind a faithful getset-descriptor box, or `None` for
/// every other pointer.
pub(crate) fn getset_descr_payload(p: *mut PyObject) -> Option<Object> {
    if !GETSET_DESCR_ANY.load(std::sync::atomic::Ordering::Acquire)
        // SAFETY: a live object.
        || unsafe { (*p).ob_type } != crate::types::PyGetSetDescr_Type.as_ptr()
    {
        return None;
    }
    let g = GETSET_DESCR_PAYLOAD.lock().ok()?;
    g.as_ref()?.get(&(p as usize)).cloned()
}

/// Live `d_getset->doc` of the faithful box minted for `prop` — an
/// extension may have written it after harvest (numpy's
/// `add_docstring(np.ndarray.flat, …)` stores the docstring straight into
/// the C struct at import time — test_umath TestAddDocstring, RFC 0076
/// WS1). `None` when no box exists or the slot is still NULL.
pub(crate) fn getset_live_doc(prop: &Object) -> Option<String> {
    let Object::Property(rc) = prop else {
        return None;
    };
    let key = weavepy_vm::sync::Rc::as_ptr(rc) as usize;
    let bp = {
        let g = GETSET_DESCR_BOXES.lock().ok()?;
        *g.as_ref()?.get(&key)?
    };
    let bx = unsafe { &*(bp as *mut GetSetDescrBox) };
    let doc = unsafe { (*bx.d_getset).doc };
    if doc.is_null() {
        return None;
    }
    Some(
        unsafe { std::ffi::CStr::from_ptr(doc) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// One canonical box per native `property`, keyed by `Rc` identity (see
/// the `Object::Property` arm of [`into_owned`]). Unlike [`MODULE_BOXES`]
/// these are ordinary refcounted boxes; [`free_box`] evicts the entry
/// when the box is released, so the map only ever holds live pointers.
static PROPERTY_BOXES: crate::idents::Table = crate::idents::Table::new();

/// One immortal box per module, keyed by the module's native `Rc`
/// identity (see the `Object::Module` arm of [`into_owned`]). The map
/// holds the boxes for the process lifetime — exactly the lifetime of
/// the modules themselves.
static MODULE_BOXES: crate::lock::GilMutex<Option<std::collections::HashMap<usize, usize>>> =
    crate::lock::GilMutex::new(None);

fn stable_module_box(m: &weavepy_vm::sync::Rc<weavepy_vm::object::PyModule>) -> *mut PyObject {
    let key = weavepy_vm::sync::Rc::as_ptr(m) as usize;
    if let Ok(g) = MODULE_BOXES.lock() {
        if let Some(&p) = g.as_ref().and_then(|map| map.get(&key)) {
            // Immortal: no refcount traffic.
            return p as *mut PyObject;
        }
    }
    let module = Object::Module(m.clone());
    let boxed = Box::new(PyObjectBox {
        head: PyObject {
            ob_refcnt: IMMORTAL_REFCNT,
            ob_type: crate::types::type_for_object(&module),
        },
        exc: ExcFields::default(),
        payload: PayloadCell::from_object(module),
    });
    let raw = Box::into_raw(boxed) as *mut PyObject;
    register_minted(raw);
    if let Ok(mut g) = MODULE_BOXES.lock() {
        // A racing thread may have minted its own box; last write wins
        // and both stay valid (immortal, never freed).
        g.get_or_insert_with(std::collections::HashMap::new)
            .insert(key, raw as usize);
    }
    raw
}

/// The pointer of an instance that already has one, with a reference for the
/// caller: an extension type's inline body, a list or tuple subclass's body,
/// or another instance's identity box. The first reference C holds pins the
/// instance (see [`crate::instance`]).
fn recross_instance(inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>) -> *mut PyObject {
    let p = inst.c_body.get() as *mut PyObject;
    let head = unsafe { &mut *p };
    let body = crate::types::known_flags(head.ob_type)
        & (crate::types::tyflag::INLINE | crate::types::tyflag::CONTAINER)
        != 0;
    if head.ob_refcnt <= 0 {
        head.ob_refcnt = 1;
        if body {
            crate::instance::strong_pin(p, inst);
        } else {
            let bx = unsafe { &mut *(p as *mut PyObjectBox) };
            bx.payload.obj = Object::Instance(inst.clone());
        }
    } else {
        head.ob_refcnt += 1;
    }
    if !body && crate::mirror::arg_pin_active() {
        give_box_to_instance(p, inst);
    }
    p
}

/// A new reference to the struct of the instance `v`, if it has one.
#[inline]
pub(crate) fn out_again(v: &Object) -> Option<*mut PyObject> {
    match v {
        Object::Instance(inst) if inst.c_body.is_set() => Some(recross_instance(inst)),
        _ => None,
    }
}

/// [`out_again`] of an instance that keeps its struct for as long as it
/// lives: C may know the object by its address.
#[inline]
pub(crate) fn out_for_life(v: &Object) -> Option<*mut PyObject> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if !inst.c_body.is_set() {
        return None;
    }
    let p = inst.c_body.get() as *mut PyObject;
    let ty = unsafe { (*p).ob_type };
    (crate::types::known_flags(ty) & crate::types::tyflag::INLINE != 0 || box_has_home(p))
        .then(|| recross_instance(inst))
}

/// Return the cached identity box for a non-inline `inst` if one already
/// exists, with a fresh C reference (RFC 0046, wave 4).
fn cached_instance_box(
    inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>,
) -> Option<*mut PyObject> {
    inst.c_body.is_set().then(|| recross_instance(inst))
}

/// The identity box `p` of `inst` is an argument of a C call: from now on it
/// lives as long as `inst` (see [`PayloadCell::home`]).
fn give_box_to_instance(
    p: *mut PyObject,
    inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>,
) {
    let bx = unsafe { &mut *(p as *mut PyObjectBox) };
    if bx.payload.home.is_none() {
        bx.payload.home = Some(weavepy_vm::sync::Rc::downgrade(inst));
    }
}

/// Whether the pointer `p` of an instance that isn't an extension type's is
/// an identity box that lives as long as the instance.
#[inline]
pub(crate) fn box_has_home(p: *mut PyObject) -> bool {
    use crate::types::tyflag;
    let ty = unsafe { (*p).ob_type };
    crate::types::known_flags(ty) & (tyflag::INLINE | tyflag::CONTAINER) == 0
        && unsafe { &*(p as *mut PyObjectBox) }.payload.home.is_some()
}

/// Pin `inst` in its identity box `p`, or let go of what is pinned there;
/// the instance is held elsewhere too.
pub(crate) fn pin_box(
    p: *mut PyObject,
    inst: Option<&weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>>,
) {
    let bx = unsafe { &mut *(p as *mut PyObjectBox) };
    let new = inst.map_or(Object::None, |i| Object::Instance(i.clone()));
    drop(std::mem::replace(&mut bx.payload.obj, new));
}

/// The instance of the identity box `bx`. One that C has taken a reference
/// to since its last was released (with the inlined `Py_INCREF`) is pinned
/// again.
fn boxed_instance(bx: &mut PyObjectBox) -> Object {
    if !matches!(bx.payload.obj, Object::None) {
        return bx.payload.obj.clone();
    }
    let Some(inst) = bx.payload.home.as_ref().and_then(|home| home.upgrade()) else {
        return Object::None;
    };
    if bx.head.ob_refcnt > 0 {
        bx.payload.obj = Object::Instance(inst.clone());
    }
    Object::Instance(inst)
}

/// C holds no more references to the box `p` that belongs to its instance:
/// `true` once the instance is unpinned, `false` for a box to free (its
/// instance is gone, or it never belonged to one).
///
/// # Safety
/// `p` must be a live [`PyObjectBox`] with no C references.
unsafe fn unpin_instance_box(p: *mut PyObject) -> bool {
    if unsafe { crate::parked::park_context(p) } {
        return true;
    }
    let bx = unsafe { &mut *(p as *mut PyObjectBox) };
    let Some(home) = &bx.payload.home else {
        return false;
    };
    let inst = std::mem::replace(&mut bx.payload.obj, Object::None);
    if matches!(inst, Object::None) {
        return home.strong_count() != 0;
    }
    // (`p` may be freed by the time this returns.)
    drop_from_c(inst);
    true
}

/// Release a value C held. One that dies here, inside an extension's call,
/// waits until C calls Python or makes an object, or its call ends: this may
/// be in the middle of anything, and its end may run code.
pub(crate) fn drop_from_c(obj: Object) {
    let last = match &obj {
        Object::Instance(i) => weavepy_vm::sync::Rc::strong_count(i) == 1,
        _ => true,
    };
    if last && weavepy_vm::vm_singletons::cext_call_active() {
        weavepy_vm::vm_singletons::queue_cext_dropped(&obj);
    }
    drop(obj);
}

/// The VM's last reference to the instance whose pointer is `p` is going:
/// keep it, pinned, if C still holds references (see
/// [`weavepy_vm::types::register_instance_body_keep`]).
pub(crate) fn keep_instance_for_c(
    p: usize,
    inst: weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>,
) -> Result<(), weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>> {
    let p = p as *mut PyObject;
    if unsafe { (*p).ob_refcnt } <= 0 {
        return crate::instance::park_dead(p, inst);
    }
    let slot = if unsafe { crate::mirror::is_instance_body(p) } {
        let pre = unsafe { crate::mirror::prefix_of(p) };
        unsafe { &mut (*pre).obj }
    } else {
        let bx = unsafe { &mut *(p as *mut PyObjectBox) };
        &mut bx.payload.obj
    };
    if !matches!(slot, Object::None) {
        return Err(inst);
    }
    *slot = Object::Instance(inst);
    Ok(())
}

/// Free the identity box of an instance that is being dropped.
pub(crate) unsafe fn free_instance_box(p: *mut PyObject) {
    if unsafe { (*p).ob_refcnt } > 0 {
        // Something in C still points at it; its last release frees it.
        return;
    }
    crate::containers::invalidate_borrowed_cache(p);
    crate::argparse::drop_tethered(p);
    unregister_minted(p);
    let bx = unsafe { Box::from_raw(p as *mut PyObjectBox) };
    for field in bx.exc.owned_fields() {
        if !field.is_null() {
            unsafe { Py_DecRef(field) };
        }
    }
}

/// Whether an instance had a box not long ago: one that comes to C again and
/// again (a member of an enumeration, a constant) keeps the next.
fn minted_recently(inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>) -> bool {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static RECENT: [AtomicUsize; 256] = [const { AtomicUsize::new(0) }; 256];
    let at = weavepy_vm::sync::Rc::as_ptr(inst) as usize;
    RECENT[((at >> 4) ^ (at >> 12)) & 255].swap(at, Relaxed) == at
}

/// Mint the single identity box for a non-inline `inst`, record it in
/// `inst.c_body`, and return it with one C reference (RFC 0046, wave 4).
/// The payload holds a strong clone of the instance, so the box pins the
/// instance for as long as C holds a reference.
fn mint_instance_box(
    inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>,
    ty: *mut PyTypeObject,
) -> *mut PyObject {
    let boxed = Box::new(PyObjectBox {
        head: PyObject {
            ob_refcnt: 1,
            ob_type: ty,
        },
        exc: ExcFields::default(),
        payload: PayloadCell::from_object(Object::Instance(inst.clone())),
    });
    let raw = Box::into_raw(boxed) as *mut PyObject;
    register_minted(raw);
    // (An ordinary object stays one: the box is only the pointer C knows it
    // by.)
    if inst.with_cls(|c| c.shaped_by_c()) {
        inst.c_body.set(raw as usize);
    } else {
        inst.c_body.set_box(raw as usize);
    }
    fill_exception_tail(raw, inst);
    if crate::mirror::arg_pin_active() || minted_recently(inst) {
        give_box_to_instance(raw, inst);
    }
    if ibox_trace_enabled() {
        eprintln!(
            "[IBOX-MINT] p=0x{:x} cls={} rc=1 argpin={}",
            raw as usize,
            inst.cls().name,
            crate::mirror::arg_pin_active(),
        );
        if let Some(filter) = std::env::var_os("WEAVEPY_IBOX_BT") {
            if filter.to_string_lossy() == inst.cls().name.as_str() {
                eprintln!("{}", std::backtrace::Backtrace::force_capture());
            }
        }
    }
    raw
}

/// Where the exception at `p`, which C raises, notes that it did: `None` for
/// one whose struct is its own type's.
///
/// `PyException_GetTraceback` makes a traceback for such an exception (see
/// `Interpreter::attach_c_traceback`) if it has none by then. Most never
/// ask, and the interpreter adds the frame's entry as the exception leaves C.
///
/// # Safety
/// `p` is a live exception instance.
pub(crate) unsafe fn raised_note<'a>(p: *mut PyObject) -> Option<&'a mut u8> {
    use crate::types::tyflag;
    let ty = unsafe { (*p).ob_type };
    if !is_weavepy_owned(p)
        || crate::types::known_flags(ty) & (tyflag::INLINE | tyflag::CONTAINER) != 0
    {
        return None;
    }
    Some(unsafe { &mut (*p.cast::<PyObjectBox>()).exc.raised })
}

/// Whether the exception at `p` is in an identity box whose C-visible tail
/// has no more than [`fill_exception_tail`] put there.
///
/// # Safety
/// `p` is a live exception instance.
pub(crate) unsafe fn exception_links_unset(p: *mut PyObject) -> bool {
    use crate::types::tyflag;
    let ty = unsafe { (*p).ob_type };
    if !is_weavepy_owned(p)
        || crate::types::known_flags(ty) & (tyflag::INLINE | tyflag::CONTAINER) != 0
    {
        return false;
    }
    let exc = unsafe { &(*p.cast::<PyObjectBox>()).exc };
    [exc.dict, exc.notes, exc.traceback, exc.context, exc.cause]
        .iter()
        .all(|p| p.is_null())
}

/// Fill the C-visible exception tail of a freshly minted identity box
/// (see [`PyObjectBox::exc`]). Only `args` and — for `StopIteration` —
/// `value` are populated: those are the fields compiled Cython reads
/// through struct offsets. `traceback`/`context`/`cause` stay NULL,
/// which is both a valid CPython state and what keeps the fill cheap
/// and cycle-free (a chained `__context__` would otherwise recurse the
/// mint down the whole chain); consumers reach those fields through the
/// `PyException_Get*` functions, which read the live VM attributes.
///
/// Runs *after* `inst.c_body` is set, so a self-referential `args`
/// crossing back through [`into_owned`] reuses this box instead of
/// recursing.
fn fill_exception_tail(
    raw: *mut PyObject,
    inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>,
) {
    if !inst.with_cls(|c| c.flags.is_exception) {
        return;
    }
    let bt = weavepy_vm::builtin_types::builtin_types();
    let cls = inst.cls();
    let bx = raw as *mut PyObjectBox;
    if let Some(args @ Object::Tuple(_)) = inst.slot_get("args") {
        unsafe { (*bx).exc.args = into_owned(args) };
    }
    if cls.is_subclass_of(&bt.stop_iteration) {
        // Never NULL for a constructed StopIteration on CPython (`__init__`
        // stores `args[0]` or `Py_None`), and Cython increfs the read
        // unconditionally — so fill None as the None singleton, not NULL.
        let value = inst.slot_get("value").unwrap_or(Object::None);
        unsafe { (*bx).exc.value = into_owned(value) };
    }
    if env_flag!("WEAVEPY_TRACE_EXCTAIL") {
        unsafe {
            eprintln!(
                "[EXCTAIL] mint p=0x{:x} cls={} args=0x{:x} value=0x{:x}",
                raw as usize,
                cls.name,
                (*bx).exc.args as usize,
                (*bx).exc.value as usize,
            );
        }
    }
}

/// Count the `Object` clones of `target` held *only* by the C-API pin
/// caches — an identity box referenced only by dead tuple pins, or a
/// dead-except-pin scalar/tuple pin that is (or directly contains)
/// `target`. `sys.getrefcount` discounts these (RFC 0076 WS1):
/// on CPython the corresponding memory is already freed, so the clones
/// must not read as program-visible references
/// (test_cleanup_with_refs_non_contig asserts the count returns to
/// baseline after the arrays die, while the pin caches deliberately hold
/// their boxes past C refcount zero).
pub(crate) fn pin_clone_count_hook(target: &Object) -> usize {
    let mut n = 0;
    if let Object::Instance(inst) = target {
        let p = inst.c_body.get() as *mut PyObject;
        if !p.is_null() && !unsafe { crate::mirror::is_instance_body(p) } {
            // A box held only by dead scalar-pinned tuple mirrors, storage
            // the program can no longer reach (a released args tuple's
            // `ob_item` slot). One with any live C reference plays the role
            // of CPython's own C-side references and stays visible.
            let rc = unsafe { (*p).ob_refcnt };
            if rc > 0 && (rc as usize) <= unsafe { crate::mirror::dead_pin_c_refs_to(p) } {
                n = 1;
            }
        }
    }
    n + crate::mirror::dead_pin_clones_of(target)
}

/// Surplus raw C references to an instance's faithful body: `ob_refcnt`
/// beyond the single `Rc` the prefix's pin holds while
/// any C reference exists, minus refs held only by dead scalar-pinned
/// tuple mirrors (a released args tuple's `ob_item` slot). An extension
/// bumping the body with the inline `Py_INCREF` macro (numpy's
/// `NpyIter_Copy` increfs its operands this way) never mints an `Rc`
/// clone, so `sys.getrefcount` adds this on top of the `Rc` count
/// (test_nditer's test_iter_refcount — RFC 0076 WS1).
pub(crate) fn extra_c_refs_hook(target: &Object) -> usize {
    let Object::Instance(inst) = target else {
        return 0;
    };
    let body = inst.c_body.get();
    if body == 0 {
        return 0;
    }
    let p = body as *mut PyObject;
    let rc = unsafe { (*p).ob_refcnt };
    if rc <= 1 {
        return 0;
    }
    (rc as usize - 1).saturating_sub(unsafe { crate::mirror::dead_pin_c_refs_to(p) })
}

/// Identity (`is`) comparison for the payload variants the pin caches can
/// hold. Conservative: unknown variants compare unequal.
pub(crate) fn same_native_identity(a: &Object, b: &Object) -> bool {
    use weavepy_vm::sync::Rc;
    match (a, b) {
        (Object::Instance(x), Object::Instance(y)) => Rc::ptr_eq(x, y),
        (Object::Tuple(x), Object::Tuple(y)) => ThinArc::ptr_eq(x, y),
        (Object::Bytes(x), Object::Bytes(y)) => ThinArc::ptr_eq(x, y),
        (Object::Str(x), Object::Str(y)) => SharedStr::ptr_eq(x, y),
        (Object::Long(x), Object::Long(y)) => Rc::ptr_eq(x, y),
        (Object::Complex(x), Object::Complex(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

/// Cached `WEAVEPY_IBOX_TRACE` gate: trace identity-box mint/incref/free
/// for non-inline instances (leak triage; RFC 0047, wave 5).
pub(crate) fn ibox_trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_IBOX_TRACE").is_some())
}

/// Like [`into_owned_with_type`] but for a *non-inline* instance, never
/// consults or populates the identity cache (`c_body`): it always mints a
/// **fresh** box.
///
/// RFC 0046 (wave 4): the cycle collector's `tp_traverse` / `tp_clear`
/// bridge must borrow an instance into C *without* perturbing the
/// refcount of the cached identity box a C-held cycle edge points at. A
/// stock GC type breaks a cycle by `Py_CLEAR`-ing the child it owns; that
/// stock, inlined `Py_DECREF` drives the child box to zero and runs the
/// extension's `tp_dealloc` (e.g. `Node_dealloc`, which decrements a live
/// counter and frees the node) via [`_Py_Dealloc`]. If the bridge handed
/// `tp_clear` the *cached* box (with the usual `+1`), that extra reference
/// would stop the cascade from reaching zero, so the node would instead be
/// reclaimed later through [`free_box`] — which is `tp_free`, not
/// `tp_dealloc`, and therefore skips the extension's cleanup, leaking the
/// node and desyncing its counter. A fresh, uncached box keeps the cached
/// edge at exactly the refcount the extension expects.
pub fn into_owned_with_type_uncached(obj: Object, ty: *mut PyTypeObject) -> *mut PyObject {
    if let Object::Instance(inst) = &obj {
        // Container-body types (list/tuple subclasses, RFC 0047 wave 5) are
        // excluded like inline types: a plain box carrying their `ob_type`
        // would be misclassified as a mirror by the type-keyed `is_mirror`.
        if !crate::types::is_inline_instance_type(ty)
            && !crate::mirror::type_is_faithful(ty)
            && !crate::types::is_container_body_type(ty)
        {
            let boxed = Box::new(PyObjectBox {
                head: PyObject {
                    ob_refcnt: 1,
                    ob_type: ty,
                },
                exc: ExcFields::default(),
                payload: PayloadCell::from_object(Object::Instance(inst.clone())),
            });
            let raw = Box::into_raw(boxed) as *mut PyObject;
            register_minted(raw);
            fill_exception_tail(raw, inst);
            return raw;
        }
    }
    into_owned_with_type(obj, ty)
}

/// Build a box that wraps `obj` and is associated with the given
/// type pointer (used when [`type_for_object`](crate::types::type_for_object)
/// alone isn't precise enough — e.g. when constructing an instance
/// of a heap-allocated user type from `PyType_FromSpec`).
pub fn into_owned_with_type(obj: Object, ty: *mut PyTypeObject) -> *mut PyObject {
    // RFC 0046 (wave 4): a foreign proxy ignores the advertised type and
    // round-trips to its original pointer (see [`into_owned`]).
    if let Object::Foreign(s) = &obj {
        let p = s.ptr as *mut PyObject;
        unsafe { Py_IncRef(p) };
        return p;
    }
    // RFC 0046 (wave 4): a type object round-trips to its own
    // `PyTypeObject*` (see [`into_owned`]); the advertised `ty` (the
    // metaclass) is irrelevant to a class's canonical pointer.
    if let Object::Type(t) = &obj {
        let p = crate::types::type_ptr_for_class(t)
            .or_else(|| crate::types::synth_type_for_class(t))
            .unwrap_or_else(|| crate::types::install_user_type(t));
        let p = p as *mut PyObject;
        unsafe { Py_IncRef(p) };
        return p;
    }
    // If the *advertised* type is a faithful built-in (e.g. the
    // tuple-staging case where `obj` is an `Object::List` but the type
    // is `PyTuple_Type`), mint a mirror so the public pointer stays
    // byte-faithful and resolves back through the prefix.
    if crate::mirror::type_is_faithful(ty) {
        return crate::mirror::mirror_out_with_type(obj, ty);
    }
    // RFC 0045 (wave 3): a capsule round-trips as its original retained box
    // regardless of the advertised type (see [`into_owned`]).
    if let Object::Capsule(rc) = &obj {
        return crate::capsule::capsule_box_from_soul(rc);
    }
    // RFC 0045 (wave 3): inline-storage extension instances cross as their
    // stable faithful body (see [`into_owned`]).
    if let Object::Instance(inst) = &obj {
        if crate::types::is_inline_instance_type(ty) {
            return crate::instance::instance_body_out(inst, ty);
        }
        // RFC 0047 (wave 5): container-subclass instances cross as their
        // faithful list/tuple-shaped body (see [`into_owned`]).
        if let Some(p) = crate::instance::container_body_out(inst, ty) {
            return p;
        }
        // RFC 0046 (wave 4): non-inline instances cross as their single,
        // stable identity box (see [`into_owned`]).
        if let Some(p) = cached_instance_box(inst) {
            return p;
        }
        return mint_instance_box(inst, ty);
    }
    let boxed = Box::new(PyObjectBox {
        head: PyObject {
            ob_refcnt: 1,
            ob_type: ty,
        },
        exc: ExcFields::default(),
        payload: PayloadCell::from_object(obj),
    });
    let raw = Box::into_raw(boxed) as *mut PyObject;
    register_minted(raw);
    raw
}

/// The prefix of `p` when it's the inline body of an extension type's
/// instance.
///
/// # Safety
/// `p` must be null or a valid `PyObject*`.
#[inline]
pub(crate) unsafe fn inline_prefix<'a>(
    p: *mut PyObject,
) -> Option<&'a crate::mirror::MirrorPrefix> {
    if !is_weavepy_owned(p) {
        return None;
    }
    let ty = unsafe { (*p).ob_type };
    if crate::types::known_flags(ty) & crate::types::tyflag::INLINE == 0 {
        return None;
    }
    let pre = unsafe { &*crate::mirror::prefix_of(p) };
    (pre.magic == crate::mirror::MIRROR_MAGIC && pre.inst.is_some()).then_some(pre)
}

/// The value of a struct whose instance is gone: see [`crate::instance::adopt`].
///
/// # Safety
/// As [`crate::instance::adopt`]'s.
#[inline(never)]
unsafe fn adopt_or_wrap(p: *mut PyObject) -> Object {
    unsafe { crate::instance::adopt(p).unwrap_or_else(|| crate::foreign::wrap_foreign(p)) }
}

/// Whether `p` is the body of an extension type's instance that is gone: C's
/// own object now, which the collector doesn't know.
///
/// # Safety
/// As [`inline_prefix`]'s.
#[inline]
pub(crate) unsafe fn is_orphan(p: *mut PyObject) -> bool {
    unsafe { inline_prefix(p) }
        .is_some_and(|pre| pre.inst.as_ref().is_some_and(|w| w.strong_count() == 0))
}

/// The next item of one of the VM's own iterators over a built-in container,
/// a string, or a range, where the step runs no code: with a reference for
/// the caller, or null at the end and for an error, which is set. `None`,
/// with nothing done, for anything else.
///
/// # Safety
/// `p` must be a valid `PyObject*`.
#[inline]
pub(crate) unsafe fn own_iterator_next(p: *mut PyObject) -> Option<*mut PyObject> {
    let ty = unsafe { (*p).ob_type };
    if !std::ptr::eq(ty, crate::types::PySeqIter_Type.as_ptr()) || !is_weavepy_owned(p) {
        return None;
    }
    let bx = unsafe { &*(p as *mut PyObjectBox) };
    let Object::Iter(c) = &bx.payload.obj else {
        return None;
    };
    unsafe { step_quietly(c) }
}

/// The next item of the iterator `c`, a new reference, or null at its end or
/// with the error set; `None` where finding out may run code.
///
/// # Safety
/// Under the GIL.
pub(crate) unsafe fn step_quietly(
    c: &weavepy_vm::sync::RefCell<weavepy_vm::object::PyIterator>,
) -> Option<*mut PyObject> {
    // SAFETY: the view ends with a step that runs no code.
    let it = unsafe { c.peek_mut() }?;
    let item = |v: Object| match v {
        Object::Int(i) => crate::mirror::int_out(i),
        Object::Float(x) => crate::scalars::float_out(x),
        v => into_owned(v),
    };
    if let Some(v) = it.pure_next() {
        return Some(item(v));
    }
    // (Any other cursor past its first step, with an item left.)
    if let Some(v) = it.pure_peek() {
        if it.pure_skip() {
            return Some(item(v));
        }
    }
    if !it.steps_quietly() {
        return None;
    }
    Some(match it.next_value_checked() {
        Ok(Some(v)) => item(v),
        Ok(None) => std::ptr::null_mut(),
        Err(err) => {
            crate::errors::set_pending_from_runtime(err);
            std::ptr::null_mut()
        }
    })
}

/// The value of `p`, whose reference the caller gives up: what C returned.
///
/// A tuple or list that C has just built, and that no one else refers to, is
/// read without the bookkeeping that would keep the two sides alike.
///
/// # Safety
/// As for [`clone_object`] and [`Py_DecRef`].
pub(crate) unsafe fn take_object(p: *mut PyObject) -> Object {
    if p.is_null() {
        return Object::None;
    }
    if let Some(kind) = unsafe { crate::direct::kind_of(p, (*p).ob_type) } {
        return unsafe { crate::direct::take(p, kind) };
    }
    let count = unsafe { (*p).ob_refcnt };
    if is_immortal_refcnt(count) {
        return unsafe { clone_object(p) };
    }
    let owned = is_weavepy_owned(p);
    if !owned && unsafe { is_own_object(p) } {
        return unsafe { crate::foreign::adopt_foreign(p) };
    }
    if owned && count == 1 {
        let ty = unsafe { (*p).ob_type };
        if crate::scalars::is_number_type(ty) {
            crate::argparse::drop_tethered(p);
            if !crate::mirror::watch_enabled() {
                if let Some(v) = unsafe { crate::scalars::take(p) } {
                    return v;
                }
            }
        } else if std::ptr::eq(ty, crate::types::PyTuple_Type.as_ptr()) {
            crate::containers::invalidate_borrowed_cache(p);
            crate::argparse::drop_tethered(p);
            if let Some(v) = unsafe { crate::bare::take(p) } {
                return v;
            }
        } else if std::ptr::eq(ty, crate::types::PyList_Type.as_ptr()) {
            crate::containers::invalidate_borrowed_cache(p);
            crate::argparse::drop_tethered(p);
            if let Some(v) = unsafe { crate::bare::take_list(p) } {
                return v;
            }
        } else if let Some(v) = unsafe { crate::instance::take_pinned(p, ty) } {
            return v;
        }
    }
    let value = unsafe { clone_object(p) };
    unsafe { Py_DecRef(p) };
    value
}

/// Whether `p`, which isn't the VM's, is an object that an extension made
/// for itself and none of the bridge's static objects, as [`clone_object`]
/// tells it.
#[inline]
pub(crate) unsafe fn is_own_object(p: *mut PyObject) -> bool {
    let ty = unsafe { (*p).ob_type };
    let plain = unsafe { is_plain_instance(ty) };
    plain
        && crate::types::known_flags(ty) & crate::types::tyflag::FAITHFUL == 0
        && !std::ptr::eq(p, crate::singletons::_Py_NoneStruct.as_ptr())
        && !std::ptr::eq(p, crate::singletons::_Py_NotImplementedStruct.as_ptr())
        && !std::ptr::eq(p, crate::singletons::_Py_EllipsisObject.as_ptr())
        && !std::ptr::eq(p, crate::singletons::_Py_TrueStruct.as_ptr())
        && !std::ptr::eq(p, crate::singletons::_Py_FalseStruct.as_ptr())
}

/// Whether an object of type `ty` can be neither a type (whose own type says
/// so in its flags, and is at least as large), an `int` nor a code object.
#[inline]
unsafe fn is_plain_instance(ty: *mut crate::types::PyTypeObject) -> bool {
    !ty.is_null()
        && unsafe {
            (*ty).tp_flags & crate::layout::tpflags::TYPE_SUBCLASS == 0
                && ((*ty).tp_basicsize as usize)
                    < std::mem::size_of::<crate::layout::PyTypeObjectFull>()
        }
        && !std::ptr::eq(ty, crate::types::PyLong_Type.as_ptr())
        && !std::ptr::eq(ty, crate::code_obj::PyCode_Type.as_ptr())
}

/// Clone the wrapped [`Object`] out of a box. The C-side reference
/// count is unchanged; the returned [`Object`] participates in the
/// usual `Rc`-driven sharing on the Rust side.
///
/// Singletons are short-circuited: the well-known
/// `Py_None` / `Py_True` / `Py_False` pointers map to the
/// corresponding [`Object`] variants without dereferencing the
/// box (which doesn't exist for statics).
#[allow(clippy::missing_safety_doc)]
pub unsafe fn clone_object(p: *mut PyObject) -> Object {
    if p.is_null() {
        return Object::None;
    }
    let head = unsafe { &*(p as *const PyObject) };
    if let Some(kind) = unsafe { crate::direct::kind_of(p, head.ob_type) } {
        return unsafe { crate::direct::clone(p, kind) };
    }
    // An `int` or a `float`: the value it was made for.
    if (std::ptr::eq(head.ob_type, crate::types::PyLong_Type.as_ptr())
        || std::ptr::eq(head.ob_type, crate::types::PyFloat_Type.as_ptr()))
        && is_weavepy_owned(p)
    {
        match unsafe { &(*crate::mirror::prefix_of(p)).obj } {
            Object::Int(i) => return Object::Int(*i),
            Object::Float(f) => return Object::Float(*f),
            _ => {}
        }
    }
    if std::ptr::eq(head, crate::singletons::_Py_NoneStruct.as_ptr()) {
        return Object::None;
    }
    if std::ptr::eq(head, crate::singletons::_Py_TrueStruct.as_ptr()) {
        return Object::Bool(true);
    }
    if std::ptr::eq(head, crate::singletons::_Py_FalseStruct.as_ptr()) {
        return Object::Bool(false);
    }
    if std::ptr::eq(head, crate::singletons::_Py_NotImplementedStruct.as_ptr()) {
        return weavepy_vm::vm_singletons::not_implemented();
    }
    if std::ptr::eq(head, crate::singletons::_Py_EllipsisObject.as_ptr()) {
        return weavepy_vm::vm_singletons::ellipsis();
    }
    // One of our own value mirrors, by far the most common pointer: its
    // type says so, and none of the shapes below has such a type.
    let owned = is_weavepy_owned(p);
    if owned {
        use crate::types::tyflag;
        let flags = crate::types::known_flags(head.ob_type);
        if flags & tyflag::FAITHFUL != 0 {
            let raw = unsafe { crate::mirror::native_of(p) };
            return if matches!(raw, Object::List(_)) {
                freeze_staged_tuple(head, raw)
            } else {
                raw
            };
        }
        // An extension type's instance with C references, which is what
        // keeps the pin in its prefix.
        if flags & tyflag::INLINE != 0 {
            let pre = unsafe { &*crate::mirror::prefix_of(p) };
            if let Object::Instance(inst) = &pre.obj {
                // (Its contents are the C body's alone, or taken from it.)
                if (flags & (tyflag::VALUE_BASE_KNOWN | tyflag::VALUE_BASE)
                    == tyflag::VALUE_BASE_KNOWN
                    || inst.native.get().is_some())
                    && !pre.list_synced()
                {
                    return Object::Instance(inst.clone());
                }
                return unsafe { crate::mirror::native_of(p) };
            }
            // (Lent for a call, see `instance::Lent`.)
            if pre.magic == crate::mirror::MIRROR_MAGIC {
                if let Some(of) = &pre.inst {
                    if of.strong_count() > 0 {
                        return unsafe { crate::mirror::native_of(p) };
                    }
                    // A body that outlived its instance, as one that the
                    // extension keeps to use again does (see below).
                    if !crate::instance::body_free_in_flight(p as usize)
                        && !crate::mirror::body_trace_enabled()
                    {
                        return unsafe { adopt_or_wrap(p) };
                    }
                }
            }
        }
        // An instance of a class with no C layout of its own, or another
        // value in a box: only those have a heap type of ours that is
        // none of the above.
        if flags & (tyflag::HEAP | tyflag::INLINE | tyflag::CONTAINER) == tyflag::HEAP {
            return boxed_instance(unsafe { &mut *(p as *mut PyObjectBox) });
        }
    }
    if owned {
        // RFC 0076 WS5: a faithful getset-descriptor box carries no Rust
        // payload (byte-faithful `PyGetSetDescrObject` layout); resolve it
        // through the side table before any payload-offset read.
        if let Some(o) = getset_descr_payload(p) {
            return o;
        }
    } else {
        // An extension's own object. What the rest of this asks is whether
        // it's a type, an `int` whose digits C wrote or a code object, and
        // its type rules those out.
        if unsafe { is_plain_instance(head.ob_type) } {
            return unsafe { crate::foreign::wrap_foreign(p) };
        }
        // PyTypeObject extends PyObject; resolve any WeavePy-owned type box
        // (static, heap, or readied) back to its bridged `Object::Type`.
        // (A type is never in the minted set.)
        //
        // `bridge_type` is pointer-identity-safe: it checks the type table
        // *before* reading the private `bridge` field, so it never
        // dereferences offset 424 of a foreign or non-type box. It must NOT
        // be gated on `ob_type == PyType_Type`: a WeavePy class whose
        // metaclass is not bare `type` (e.g. `enum.Enum`, whose `ob_type` is
        // now its real `EnumType` mirror, or numpy's DType classes carrying
        // `ob_type == &PyArrayDTypeMeta_Type`) would otherwise fail this
        // check and be opaquely proxied as a foreign `'object'` — breaking
        // `cls.__mro__`, `isinstance(x, cls)`, etc.
        // RFC 0066 WS2: a faithful datetime type *shell* resolves to the
        // **current interpreter's** live `datetime` class, so the attribute
        // protocol — `DateType.today()`, `DeltaType.resolution`, … —
        // answers through the bridged VM class instead of an opaque foreign
        // proxy. Checked BEFORE the generic `bridge_type` read: the shell's
        // `bridge` is process-global and wired to whichever interpreter's
        // class crossed first, which under an interpreter-per-test host
        // hands back a class whose builtins have foreign identity
        // (`isinstance(x, int)` inside `_pydatetime` then fails). Cheap for
        // every other pointer: six pointer compares behind a ready-flag
        // load.
        if let Some(t) =
            crate::datetime_api::resolve_shell_class(p as *mut crate::types::PyTypeObject)
        {
            return Object::Type(t);
        }
        if let Some(t) = unsafe { crate::types::bridge_type(p as *mut crate::types::PyTypeObject) }
        {
            return Object::Type(t);
        }
    }
    // RFC 0046 (wave 4): a pointer WeavePy did not mint — a static numpy
    // `PyArray_Descr`, an extension-built function object, an un-bridged
    // type — is *foreign*. It is none of the shapes below, so interpreting
    // it as one corrupts memory. Decided BEFORE the capsule/mirror checks
    // because `is_mirror` is type-based and would mis-claim a foreign object
    // whose (readied) type was registered for inline storage. Proxy it
    // opaquely; it round-trips back to the same pointer via `into_owned`.
    if !owned {
        // RFC 0055 WS5: a `_PyLong_New` block is a genuine `PyLongObject`
        // whose digits the extension wrote after allocation — decode the
        // value rather than proxying the pointer.
        if crate::mypyc_tail::is_raw_long(p) {
            return unsafe { crate::mypyc_tail::decode_raw_long(p) };
        }
        // RFC 0076 WS5: a facade minted for a *VM* code object crossing
        // into C hands back the original `Object::Code` (identity), not
        // a decode of the facade bytes.
        if let Some(code) = crate::code_obj::vm_code_payload(p) {
            return code;
        }
        // RFC 0066 WS3: a C-minted facade code object (a cyfunction's
        // `__code__`) decodes into a genuine `types.CodeType` instance —
        // `inspect.signature` needs the isinstance to pass.
        if let Some(code) = unsafe { crate::code_obj::native_code_object(p) } {
            return code;
        }
        return unsafe { crate::foreign::wrap_foreign(p) };
    }
    // RFC 0045 (wave 3): a capsule carries its state in `user_data`, not in
    // `payload.obj` (which is `None`) — without this it would collapse to
    // `None` on crossing into the VM and break `import_array()`. Resolve it
    // to its identity-stable soul, which round-trips back to the same box.
    if unsafe { crate::capsule::is_capsule(p) } {
        return unsafe { crate::capsule::capsule_soul(p) };
    }
    let raw = if unsafe { crate::mirror::is_mirror(p) } {
        // RFC 0075 WS9: an *orphaned* instance body — the owning
        // `PyInstance` died while C still held inline-acquired references
        // (see `instance::free_instance_body_hook`) — is now a C-owned
        // object. Its dead `Weak` makes `native_of` collapse to `None`;
        // it gets an instance again, so a read through it (lxml's
        // `iterparse.root` after iteration) reaches the live extension
        // object.
        // A dead `Weak` alone is *not* proof of orphanhood: the body may be
        // **mid-dealloc** right now — `dealloc_and_free_body` is running the
        // extension's `tp_dealloc` above us on this very stack (a Cython
        // generator's scope-struct dealloc closes the generator, whose
        // `finally:` code crosses `self` back in; psycopg's failed-connect
        // teardown). Wrapping that body as a foreign proxy would pin a block
        // that is freed the moment the dealloc returns — the proxy's later
        // decref lands on freed memory (glibc's `free(): invalid pointer`
        // abort on the psycopg ecosystem row). The in-flight list names
        // exactly the bodies in that window; collapse their crossings to
        // `None` via `native_of`'s dead-`Weak` arm, the pre-orphan behavior.
        if unsafe { crate::mirror::is_orphaned_instance_body(p) }
            && !crate::instance::body_free_in_flight(p as usize)
        {
            if crate::mirror::body_trace_enabled() {
                eprintln!(
                    "[ORPHAN-CROSS] p=0x{:x} refcnt={}\n{}",
                    p as usize,
                    unsafe { (*p).ob_refcnt },
                    std::backtrace::Backtrace::force_capture()
                );
            }
            return unsafe { adopt_or_wrap(p) };
        }
        unsafe { crate::mirror::native_of(p) }
    } else {
        boxed_instance(unsafe { &mut *(p as *mut PyObjectBox) })
    };
    freeze_staged_tuple(head, raw)
}

/// `PyTuple_New` allocates a mutable staging List but advertises
/// `PyTuple_Type` so it round-trips as a tuple. Freeze the list
/// into an immutable tuple on every external clone — this is the
/// moment a C extension hands the staged tuple back to the
/// runtime. `PyTuple_SetItem` reaches the staged list through
/// [`raw_payload`] to bypass this freeze.
fn freeze_staged_tuple(head: &PyObject, raw: Object) -> Object {
    if !head.ob_type.is_null() && std::ptr::eq(head.ob_type, crate::types::PyTuple_Type.as_ptr()) {
        if let weavepy_vm::object::Object::List(rc) = &raw {
            let snapshot = rc.borrow().clone();
            return weavepy_vm::object::Object::new_tuple(snapshot);
        }
    }
    raw
}

/// [`clone_object`], then unwrap a builtin-subclass instance to the
/// primitive value it *is* (its seeded `native` payload) — numpy's
/// `str_`/`bytes_`, a Python `class S(str)`, an `int` subclass, ….
///
/// This is the value-semantics twin of [`clone_object`] for C-API
/// functions that operate on the underlying `str`/`bytes`/numeric value
/// and, per CPython, accept subtypes (`PyUnicode_AsUTF8`,
/// `PyBytes_AsString`, `PyUnicode_Compare`, …) — CPython reads the value
/// straight off the subtype's layout-compatible struct. Identity- and
/// type-sensitive callers (`type()`, `isinstance`, boxing) must keep
/// using [`clone_object`].
#[allow(clippy::missing_safety_doc)]
pub unsafe fn clone_object_value(p: *mut PyObject) -> Object {
    let o = unsafe { clone_object(p) };
    if let Object::Instance(inst) = &o {
        if let Some(n) = inst.native.get() {
            return n.clone();
        }
    }
    o
}

/// Read the raw `Object` payload of a box without applying the
/// tuple-staging freeze that [`clone_object`] performs. Internal
/// helper used by `PyTuple_SetItem`.
#[allow(clippy::missing_safety_doc)]
pub unsafe fn raw_payload(p: *mut PyObject) -> Option<Object> {
    if p.is_null() {
        return None;
    }
    let head = unsafe { &*(p as *const PyObject) };
    if std::ptr::eq(head, crate::singletons::_Py_NoneStruct.as_ptr())
        || std::ptr::eq(head, crate::singletons::_Py_TrueStruct.as_ptr())
        || std::ptr::eq(head, crate::singletons::_Py_FalseStruct.as_ptr())
    {
        return None;
    }
    if unsafe { crate::direct::is(p) } {
        return Some(unsafe { clone_object(p) });
    }
    if unsafe { crate::mirror::is_mirror(p) } {
        return Some(unsafe { crate::mirror::native_of(p) });
    }
    Some(boxed_instance(unsafe { &mut *(p as *mut PyObjectBox) }))
}

/// Overwrite the native object backing `p` (its prefix for a mirror, or
/// its payload for a legacy box). Used by `PyTuple_SetItem` when it must
/// rewrite an already-frozen tuple in place.
///
/// # Safety
/// `p` must be a heap object produced by [`into_owned`] /
/// [`into_owned_with_type`] (not a static singleton/type).
#[allow(clippy::missing_safety_doc)]
pub unsafe fn set_payload(p: *mut PyObject, obj: Object) {
    if unsafe { crate::mirror::is_mirror(p) } {
        let pre = unsafe { crate::mirror::prefix_of(p) };
        crate::idents::forget(unsafe { &(*pre).obj }, p);
        unsafe { (*pre).obj = obj };
    } else {
        let bx = unsafe { &mut *(p as *mut PyObjectBox) };
        crate::idents::forget(&bx.payload.obj, p);
        bx.payload.obj = obj;
    }
}

/// Default `tp_dealloc` for WeavePy's faithful built-in and heap types.
///
/// Stock CPython's *inlined* `Py_DECREF` calls `_Py_Dealloc(op)` when an
/// object's refcount reaches zero, which reads `Py_TYPE(op)->tp_dealloc`
/// and invokes it. Because that path is compiled into the wheel and the
/// host cannot intercept it, every type WeavePy exposes installs this as
/// its `tp_dealloc` (at the CPython-faithful offset 48) so a stock
/// extension dropping the last reference to one of our objects releases
/// the storage correctly instead of jumping through a garbage slot.
///
/// # Safety
/// `op` must be a live heap object (mirror or legacy box) with a zero
/// refcount, exactly as `_Py_Dealloc` guarantees.
#[no_mangle]
pub unsafe extern "C" fn _PyWeavePy_Dealloc(op: *mut PyObject) {
    // (A subtype's own `tp_dealloc` may end with its base's.)
    if op.is_null() || crate::instance::note_body_free_consented(op as usize) {
        return;
    }
    unsafe { free_box(op) };
}

/// `_Py_Dealloc(op)` — CPython's object-deallocation entry point.
///
/// Stock release-build headers compile an *inlined* `Py_DECREF` that, on
/// reaching refcount zero, calls this external symbol; it must therefore
/// exist in the host. Faithfully, it dispatches to `Py_TYPE(op)->tp_dealloc`
/// (which WeavePy points at [`_PyWeavePy_Dealloc`] for every type it
/// exposes), falling back to the direct free path.
///
/// # Safety
/// `op` must be a live heap object whose refcount has reached zero.
#[no_mangle]
pub unsafe extern "C" fn _Py_Dealloc(op: *mut PyObject) {
    if op.is_null() {
        return;
    }
    let ty = unsafe { (*op).ob_type };
    if let Some(kind) = unsafe { crate::direct::kind_of(op, ty) } {
        unsafe { crate::direct::free(op, kind) };
        return;
    }
    let owned = is_weavepy_owned(op);
    if owned && unsafe { end_ours(op, ty, false) } {
        return;
    }
    // RFC 0046 (wave 4): a faithful *instance body*'s lifetime is owned by
    // its native `PyInstance`, not by C's refcount (RFC 0045). A stock
    // extension compiles CPython's *inlined* `Py_DECREF`, which on
    // reaching zero calls this symbol **directly** — bypassing
    // [`Py_DecRef`]/[`free_box`]. Running the type's `tp_dealloc` here
    // (e.g. numpy's `array_dealloc`) would free the live object's payload
    // — its `data`/`dimensions`/`descr` — out from under the VM instance
    // that still owns it: the block is absorbed by [`crate::memory::
    // PyObject_Free`] and survives, but every field is gone, so the next
    // VM access reads a half-destroyed array (a NULL `descr` crashed
    // numpy's `convert_ufunc_arguments`). This is the exact refcount cycle
    // a temporary view drives: `v[:, ::-1]` incref's its base `v`, and the
    // view's collection decref's `v` back through zero. Route through
    // `free_box`, which ends *C's* borrow (drops the strong pin) and keeps
    // the body intact; the real `tp_dealloc` runs only when the owning
    // instance is collected (the `free_instance_body` hook).
    //
    // The `is_weavepy_owned` guard is load-bearing: `is_instance_body` is
    // type-keyed and reads a `MirrorPrefix` at a *negative* offset, so on a
    // foreign numpy pointer it would interpret numpy's bytes as our prefix.
    // A foreign object is never one of our bodies; let its own `tp_dealloc`
    // (below) run.
    if owned && unsafe { crate::mirror::is_instance_body(op) } {
        unsafe { free_box(op) };
        return;
    }
    if !ty.is_null() {
        if let Some(dealloc) = unsafe { (*ty).tp_dealloc } {
            if owned {
                unsafe { dealloc(op) };
            } else {
                unsafe { crate::memory::dealloc_own(op, dealloc) };
            }
            return;
        }
    }
    unsafe { free_box(op) };
}

/// Release the storage of a WeavePy-minted pointer through its owning
/// path (mirror bridge, instance-body borrow release, or plain box
/// drop). Public entry for [`crate::memory::PyObject_Free`], which a
/// stock extension `tp_dealloc` chain invokes as `tp_free(self)`; the
/// raw system `free` would corrupt Rust-allocated storage.
///
/// # Safety
/// `p` must be a live WeavePy-minted object (`is_weavepy_owned`).
pub unsafe fn free_owned_storage(p: *mut PyObject) {
    unsafe { free_box(p) }
}

/// Drop a box's storage, running its destructor (if any) first.
///
/// SAFETY: `p` must be a heap-allocated box previously produced by
/// [`into_owned`] / [`into_owned_with_type`] / capsule / module
/// helpers. Static singletons short-circuit through the immortal
/// check in [`Py_DecRef`].
pub(crate) unsafe fn free_box(p: *mut PyObject) {
    let ty = unsafe { (*p).ob_type };
    if let Some(kind) = unsafe { crate::direct::kind_of(p, ty) } {
        unsafe { crate::direct::free(p, kind) };
        return;
    }
    if is_weavepy_owned(p) {
        if unsafe { end_ours(p, ty, true) } {
            return;
        }
    } else if !weavepy_vm::foreign::debugging() && unsafe { is_plain_instance(ty) } {
        // An extension's own object goes to its type's `tp_dealloc`, which
        // may be what asks, or have been a built-in type's to begin with.
        if crate::memory::is_dying(p) {
            unsafe { crate::memory::free_by_type(p) };
        } else {
            unsafe { end_own(p, ty) };
        }
        return;
    }
    unsafe { free_box_rest(p) }
}

/// The end of `p`, an object of ours of the type `ty` whose last reference is
/// gone, for the kinds that there are many of. False, with nothing done, for
/// any other, and for one whose type has a `tp_dealloc` of its own unless
/// `freed`: whether that has run, or isn't to.
#[inline(always)]
unsafe fn end_ours(p: *mut PyObject, ty: *mut crate::types::PyTypeObject, freed: bool) -> bool {
    use crate::types::tyflag;
    if crate::mirror::watch_enabled() {
        return false;
    }
    let flags = crate::types::known_flags(ty);
    // SAFETY (of all this): the count is zero, so that the object is ours
    // alone.
    unsafe {
        if flags & tyflag::FAITHFUL != 0 {
            end_mirror(p, ty);
            return true;
        }
        if flags & (tyflag::INLINE | tyflag::CONTAINER) != 0 {
            let pre = &*crate::mirror::prefix_of(p);
            if pre.magic != crate::mirror::MIRROR_MAGIC || pre.inst.is_none() {
                return false;
            }
            crate::containers::invalidate_borrowed_cache(p);
            crate::argparse::drop_tethered(p);
            crate::instance::end_body(p);
            return true;
        }
        let is_box = crate::boxes::is_type(ty);
        if !is_box && flags & tyflag::HEAP == 0 {
            return false;
        }
        let default: unsafe extern "C" fn(*mut PyObject) = _PyWeavePy_Dealloc;
        if !freed
            && (*ty)
                .tp_dealloc
                .is_some_and(|d| d as usize != default as usize)
        {
            return false;
        }
        crate::containers::invalidate_borrowed_cache(p);
        crate::argparse::drop_tethered(p);
        if is_box {
            crate::boxes::release(p)
        } else {
            unpin_instance_box(p)
        }
    }
}

/// The end of `p`, a mirror of the built-in type `ty`: a pinned one stays as
/// it is, a block that others of its kind can use is put by for them, and
/// the rest is freed.
unsafe fn end_mirror(p: *mut PyObject, ty: *mut crate::types::PyTypeObject) {
    use crate::types;
    let is = |other: *mut types::PyTypeObject| std::ptr::eq(ty, other);
    // SAFETY (of all this): the count is zero, so that the object is ours
    // alone; whatever says that it kept the block has it from then on.
    unsafe {
        crate::argparse::drop_tethered(p);
        let done = if is(types::PyUnicode_Type.as_ptr()) {
            crate::containers::invalidate_borrowed_cache(p);
            crate::mirror::is_scalar_pinned(p)
        } else if crate::scalars::is_number_type(ty) {
            crate::mirror::is_scalar_pinned(p) || crate::scalars::keep(p)
        } else if is(types::PyTuple_Type.as_ptr()) {
            crate::containers::invalidate_borrowed_cache(p);
            crate::bare::release(p) || crate::mirror::is_scalar_pinned(p)
        } else if is(types::PyDict_Type.as_ptr()) {
            // (One takes the boxes that C borrowed from it along.)
            if crate::parked::park_dict(p) {
                true
            } else {
                crate::containers::invalidate_borrowed_cache(p);
                crate::dicts::release(p) || crate::mirror::is_scalar_pinned(p)
            }
        } else {
            crate::containers::invalidate_borrowed_cache(p);
            (if is(types::PyList_Type.as_ptr()) {
                crate::bare::release_list(p)
                    || crate::bare::release_crossed_list(p)
                    || crate::parked::park_list(p)
            } else if crate::sets::is_type(ty) {
                crate::sets::release(p)
            } else {
                is(types::PyMethod_Type.as_ptr()) && crate::methods::release(p)
                    || is(types::PySlice_Type.as_ptr()) && crate::slices::release(p)
            }) || crate::mirror::is_scalar_pinned(p)
        };
        if !done {
            crate::mirror::free_mirror(p);
        }
    }
}

/// The end of `p`, an extension's own object of the type `ty`, whose count
/// has reached zero: its type's `tp_dealloc`.
#[inline]
unsafe fn end_own(p: *mut PyObject, ty: *mut crate::types::PyTypeObject) {
    crate::containers::invalidate_borrowed_cache(p);
    crate::argparse::drop_tethered(p);
    if let Some(dealloc) = unsafe { (*ty).tp_dealloc } {
        unsafe { crate::memory::dealloc_own(p, dealloc) };
    }
}

/// [`Py_DecRef`] of the reference that the VM holds to an extension's own
/// object.
///
/// # Safety
/// `p` must be live, and the reference the caller's.
pub(crate) unsafe fn release_foreign(p: *mut PyObject) {
    let head = unsafe { &mut *p };
    if is_immortal_refcnt(head.ob_refcnt) {
        return;
    }
    head.ob_refcnt -= 1;
    if head.ob_refcnt != 0 {
        return;
    }
    let ty = head.ob_type;
    if unsafe { is_plain_instance(ty) } && !is_weavepy_owned(p) {
        unsafe { end_own(p, ty) };
    } else {
        unsafe { free_box(p) };
    }
}

/// [`free_box`] of what its quick ways don't take. (Apart, so that they
/// don't pay for its frame.)
#[inline(never)]
unsafe fn free_box_rest(p: *mut PyObject) {
    if crate::mirror::is_watched(p as usize) {
        eprintln!("[WATCH] FREE-BOX 0x{:x} type={}", p as usize, unsafe {
            debug_type_name(p)
        });
        crate::mirror::unwatch_ptr(p as usize);
    }
    // Invalidate any borrowed-item cache entries pinned to this
    // box's address so subsequent reuse of the slab doesn't return
    // stale items from the old container.
    crate::containers::invalidate_borrowed_cache(p);

    // Release any argument references `PyArg_ParseTuple` tethered to this
    // owner's lifetime (RFC 0047, wave 5); no-op unless tethers exist.
    crate::argparse::drop_tethered(p);

    if freebox_trace_enabled() {
        let tyname = unsafe { debug_type_name(p) };
        if tyname.contains("Engine") || tyname.contains("index.") {
            let owned = is_weavepy_owned(p);
            let is_body = unsafe { crate::mirror::is_instance_body(p) };
            let is_mir = unsafe { crate::mirror::is_mirror(p) };
            eprintln!(
                "[FREEBOX-ENTRY] p=0x{:x} type={} owned={} body={} mirror={} depth={}",
                p as usize,
                tyname,
                owned,
                is_body,
                is_mir,
                FREEBOX_DEPTH.with(|c| c.get()),
            );
        }
    }

    // RFC 0046 (wave 4): a *foreign* object (extension-minted, never in our
    // registry) must never be `Box::from_raw`-d or `free_mirror`-d as one of
    // our objects. This check MUST precede `is_instance_body`/`is_mirror`:
    // those are *type-keyed* (a deref-free discriminator), so a foreign numpy
    // object whose type WeavePy readied for inline storage (or a faithful
    // built-in type) is mis-claimed as a mirror — and `free_mirror` then
    // `dealloc`s a pointer numpy allocated, aborting the process
    // (`POINTER_BEING_FREED_WAS_NOT_ALLOCATED`, seen dropping `numpy.eye`'s
    // flatiter temporaries). `clone_object` decides foreign-ness first for
    // exactly this reason. When a foreign proxy's last VM reference drops,
    // dispatch to the extension's own `tp_dealloc` (numpy frees its array
    // data, etc.); with no `tp_dealloc` we leak rather than corrupt.
    if !is_weavepy_owned(p) {
        // RFC 0055 WS5: `_PyLong_New` blocks are libc-allocated; freeing
        // them through a type's tp_dealloc would misclassify the block.
        if crate::mypyc_tail::take_raw_long(p) {
            unsafe { libc::free(p as *mut core::ffi::c_void) };
            return;
        }
        if crate::memory::is_dying(p)
            && !crate::genericalloc::is_type_metatype(unsafe { (*p).ob_type })
        {
            return unsafe { crate::memory::free_by_type(p) };
        }
        let live = soul_count(p as usize);
        if live > 0 {
            let tyname = unsafe { debug_type_name(p) };
            eprintln!(
                "[SOUL-UAF] freeing foreign p=0x{:x} type={} while {} soul(s) alive",
                p as usize, tyname, live
            );
            eprintln!("{}", std::backtrace::Backtrace::force_capture());
        }
        if crate::object::freebox_trace_enabled() {
            let tyname = unsafe { debug_type_name(p) };
            if tyname.contains("Engine")
                || tyname.contains("Index")
                || tyname.contains("ndarray")
                || FREEBOX_DEPTH.with(|c| c.get()) > 0
            {
                eprintln!(
                    "[FREEBOX] depth={} FOREIGN-FREE p=0x{:x} type={} souls={}",
                    FREEBOX_DEPTH.with(|c| c.get()),
                    p as usize,
                    tyname,
                    live,
                );
            }
        }
        let ty = unsafe { (*p).ob_type };
        if !ty.is_null() {
            if let Some(dealloc) = unsafe { (*ty).tp_dealloc } {
                // (Ours would come back here. What reaches it is a class
                // that C allocated and gives up before it's ready, and
                // otherwise a block of unknown origin, which stays.)
                if dealloc as usize == _PyWeavePy_Dealloc as *const () as usize {
                    if crate::genericalloc::is_type_metatype(ty) {
                        unsafe { crate::genericalloc::free_unready_class(p.cast()) };
                    }
                    return;
                }
                let _g = FreeBoxDepthGuard::enter();
                unsafe { crate::memory::dealloc_own(p, dealloc) };
            }
        }
        return;
    }

    // RFC 0045 (wave 3): a faithful *instance body*'s lifetime is owned by
    // its native `PyInstance`, not by C's refcount. Reaching zero here
    // only ends *C's* borrow (drops the strong pin); the block is freed
    // when the instance is collected (via the free hook). Checked before
    // `free_mirror`, since an instance body is also a mirror.
    if unsafe { crate::mirror::is_instance_body(p) } {
        unsafe { crate::instance::release_c_ownership(p) };
        return;
    }

    // Faithful mirrors are raw-allocated with a negative-offset prefix;
    // free them through the mirror bridge (which runs any destructor,
    // drops the owning native object, and releases the block + any
    // out-of-line buffer).
    if unsafe { crate::mirror::is_mirror(p) } {
        // RFC 0047 (wave 5): a canonical *pinned scalar* box outlives a
        // zero C refcount — an extension may have stored the pointer
        // borrowed (pandas' khash keys). The pin-cache sweep frees it.
        if unsafe { crate::mirror::is_scalar_pinned(p) } {
            return;
        }
        unsafe { crate::mirror::free_mirror(p) };
        return;
    }

    // TEMP (RFC 0047 wave 5): detect freeing a capsule box that still has a
    // live VM-side soul (`Object::Capsule.handle`). The soul is supposed to
    // hold a lifelong retain, so this reaching zero is a refcount imbalance
    // that leaves the soul's `handle` dangling — the pandas `_pandas_*_CAPI`
    // capsules (stored on the top-level pandas VM module) hit exactly this,
    // making `PyCapsule_Import` fail and crashing datetime code.
    if crate::capsule::cap_trace_enabled() && unsafe { crate::capsule::is_capsule(p) } {
        eprintln!(
            "[CAP] FREE-CAPSULE-BOX p=0x{:x} refcnt={} soul_alive={}",
            p as usize,
            unsafe { (*p).ob_refcnt as i64 },
            crate::capsule::soul_alive(p),
        );
        if crate::capsule::soul_alive(p) {
            eprintln!(
                "[CAP] *** UAF: freeing capsule box with live soul ***\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
    }

    if unsafe { unpin_instance_box(p) } {
        return;
    }

    unregister_minted(p);

    let bx = unsafe { Box::from_raw(p as *mut PyObjectBox) };
    crate::idents::forget(&bx.payload.obj, p);
    // Release the exception tail's owned references (see
    // [`PyObjectBox::exc`]); all-NULL for non-exception boxes.
    for field in bx.exc.owned_fields() {
        if !field.is_null() {
            unsafe { Py_DecRef(field) };
        }
    }
    // RFC 0046 (wave 4): if this is an instance's cached identity box, drop
    // the `c_body` cache so a subsequent crossing re-mints a fresh box
    // rather than handing C this about-to-be-freed pointer (use-after-free).
    if let Object::Instance(inst) = &bx.payload.obj {
        if inst.c_body.get() == p as usize {
            inst.c_body.set(0);
        }
    }
    // RFC 0076 WS1: likewise drop a canonical property box from its cache
    // so the next crossing re-mints instead of handing out freed memory.
    if let Object::Property(rc) = &bx.payload.obj {
        PROPERTY_BOXES.take(weavepy_vm::sync::Rc::as_ptr(rc) as usize, p);
    }
    // RFC 0047 (wave 5): C is dropping what may be the payload's last
    // program-visible reference, from inside an extension call that may
    // still hold borrowed body pointers. Park instance/container payloads
    // and release them at the next eval-loop safe point outside any C
    // call, so anything that dies there gets its weakrefs cleared before
    // the next Python-level read (pandas' `BlockValuesRefs.has_reference`
    // prunes dead block weakrefs right after a Cython-internal
    // `self.blocks = ...` rebind).
    if weavepy_vm::vm_singletons::cext_call_active() {
        weavepy_vm::vm_singletons::queue_cext_dropped(&bx.payload.obj);
    }
    if let Some(d) = bx.payload.destructor {
        let raw = Box::into_raw(bx);
        unsafe { d(raw as *mut PyObject) };
        unsafe { crate::capsule::drop_state(raw.cast()) };
        let _ = unsafe { Box::from_raw(raw) };
    } else {
        let raw = Box::into_raw(bx);
        unsafe { crate::capsule::drop_state(raw.cast()) };
        let _ = unsafe { Box::from_raw(raw) };
    }
}

/// Increment the C-visible refcount of `op`. No-op on null and on
/// immortal singletons.
///
/// # Safety
///
/// `op` must be either null or a valid pointer into a live [`PyObjectBox`]
/// or a static singleton struct.
#[no_mangle]
pub unsafe extern "C" fn Py_IncRef(op: *mut PyObject) {
    if op.is_null() {
        return;
    }
    let head = unsafe { &mut *op };
    if is_immortal_refcnt(head.ob_refcnt) {
        return;
    }
    head.ob_refcnt += 1;
    if ibox_trace_enabled() && ibox_trace_matches(op) {
        eprintln!(
            "[IBOX-INC] p=0x{:x} type={} rc={}\n{}",
            op as usize,
            unsafe { debug_type_name(op) },
            head.ob_refcnt,
            std::backtrace::Backtrace::force_capture()
        );
    }
}

/// Does `op`'s type name match the `WEAVEPY_IBOX_TYPE` trace filter?
/// (Leak triage; only reachable behind [`ibox_trace_enabled`].)
fn ibox_trace_matches(op: *mut PyObject) -> bool {
    let Ok(filter) = std::env::var("WEAVEPY_IBOX_TYPE") else {
        return false;
    };
    unsafe { debug_type_name(op) }.contains(&filter)
}

/// Decrement the C-visible refcount of `op`; on hitting zero the
/// box is freed. No-op on null or immortal singletons.
///
/// # Safety
///
/// Same constraints as [`Py_IncRef`].
#[no_mangle]
pub unsafe extern "C" fn Py_DecRef(op: *mut PyObject) {
    if op.is_null() {
        return;
    }
    let head = unsafe { &mut *op };
    if is_immortal_refcnt(head.ob_refcnt) {
        return;
    }
    head.ob_refcnt -= 1;
    if ibox_trace_enabled() && ibox_trace_matches(op) {
        eprintln!(
            "[IBOX-DEC] p=0x{:x} type={} rc={}\n{}",
            op as usize,
            unsafe { debug_type_name(op) },
            head.ob_refcnt,
            std::backtrace::Backtrace::force_capture()
        );
    }
    if head.ob_refcnt <= 0 && crate::mirror::is_watched(op as usize) {
        eprintln!(
            "[WATCH] FREE-AT-DEC 0x{:x} refcnt={}\n{}",
            op as usize,
            head.ob_refcnt,
            std::backtrace::Backtrace::force_capture()
        );
    }
    if head.ob_refcnt == 0 {
        unsafe { free_box(op) };
    }
}

/// CPython 3.10+ helper: bump-and-return.
#[no_mangle]
pub unsafe extern "C" fn Py_NewRef(op: *mut PyObject) -> *mut PyObject {
    unsafe { Py_IncRef(op) };
    op
}

/// Same as [`Py_NewRef`] but tolerates null.
#[no_mangle]
pub unsafe extern "C" fn Py_XNewRef(op: *mut PyObject) -> *mut PyObject {
    if !op.is_null() {
        unsafe { Py_IncRef(op) };
    }
    op
}

/// True if `op` points at a [`PyObjectBox`] (rather than a static
/// singleton). Mostly useful for assertions in test code.
pub fn is_heap_object(op: *mut PyObject) -> bool {
    if op.is_null() {
        return false;
    }
    let head = unsafe { &*op };
    !is_immortal_refcnt(head.ob_refcnt)
}
