//! Generic object lifecycle helpers — `PyType_GenericAlloc`,
//! `PyType_GenericNew`, `_PyObject_New`, and the family.
//!
//! Extension types defined via [`PyType_FromSpec`] don't normally
//! ship their own `tp_alloc` — they rely on the runtime to allocate
//! the per-instance storage block, set up the `ob_refcnt`/`ob_type`
//! header, and (for variable-sized types) reserve `nitems`'s worth
//! of items behind the header. CPython exposes that boilerplate
//! through `PyType_GenericAlloc`; we mirror the surface here.
//!
//! ## Layout
//!
//! WeavePy's [`PyObjectBox`](crate::object::PyObjectBox) carries the
//! Python `Object` payload alongside the C-visible `(ob_refcnt,
//! ob_type)` header. Extensions, however, often want a *fixed-size
//! C struct* whose first field is `PyObject_HEAD` and whose
//! subsequent fields they index into directly. The `_smalltest`
//! `Counter` example does exactly this. Our generic alloc supports
//! both shapes by choosing the wider of:
//!
//! 1. `tp_basicsize` (the extension's declared size), or
//! 2. `sizeof(PyObjectBox)` (our internal box).
//!
//! and zero-initialising the storage. The first
//! `sizeof(PyObjectBox)` bytes look like a regular box (so we can
//! still walk the type, refcount, and `obj` payload through normal
//! Rust code paths) while the trailing `tp_basicsize -
//! sizeof(PyObjectBox)` bytes are the extension's playground.

use std::alloc::{alloc_zeroed, Layout};
use std::os::raw::c_int;
use std::ptr;

use weavepy_vm::object::Object;

use crate::object::{PayloadCell, PyObject, PyObjectBox, PySsizeT};
use crate::types::PyTypeObject;

/// `PyType_GenericAlloc(type, nitems)` — allocate a fresh instance.
///
/// Returns a pointer with refcount 1. Extension code that overrides
/// `tp_new` is expected to call `tp_alloc` (which defaults to this
/// helper) before initialising the payload.
#[no_mangle]
pub unsafe extern "C" fn PyType_GenericAlloc(
    ty: *mut PyTypeObject,
    nitems: PySsizeT,
) -> *mut PyObject {
    if ty.is_null() {
        crate::errors::set_runtime_error("PyType_GenericAlloc: NULL type");
        return ptr::null_mut();
    }
    use crate::types::tyflag;
    if crate::types::known_flags(ty) & tyflag::ALLOC_INLINE != 0 {
        return inline_alloc(ty, nitems);
    }
    crate::interp::ensure_initialised();
    // Exact `bytes` are the VM's own object (see [`crate::direct`]).
    if ptr::eq(ty, crate::types::PyBytes_Type.as_ptr()) {
        let n = nitems.max(0) as usize;
        let p = crate::direct::staged_bytes(n);
        if !p.is_null() {
            // SAFETY: a new object of `n` bytes.
            unsafe { ptr::write_bytes(crate::direct::text(p, crate::direct::Kind::Bytes).1, 0, n) };
        }
        return p;
    }

    if env_flag!("WEAVEPY_TRACE_CTOR") {
        eprintln!(
            "[CTOR] genericalloc name={} ty={:p} inline={} readied={} basicsize={} nitems={}",
            crate::types::ctor_trace_name(ty),
            ty,
            crate::types::is_inline_instance_type(ty),
            crate::types::is_readied_type(ty),
            unsafe { (*ty).tp_basicsize },
            nitems,
        );
    }

    // RFC 0066 WS3: a stock extension may allocate instances of a static
    // type it has never `PyType_Ready`d — f2py's generated module init
    // builds every `fortran` routine object via `PyObject_New(...,
    // &PyFortran_Type)` with nothing readying the type first. CPython
    // allocates fine off the un-readied struct (the layout is the
    // extension's own), but our legacy-box fallback would overlay the
    // Rust payload exactly where the extension's fields live and cross
    // into the VM as `None` (scipy.linalg imported 623 broken LAPACK
    // routines). Ready it on demand so it takes the faithful inline-body
    // path below. Gated on declared inline fields — head-only foreign
    // types keep the historical legacy box.
    if unsafe { (*ty).tp_basicsize } as usize > std::mem::size_of::<PyObject>()
        && !crate::types::is_weavepy_owned_type(ty)
        && !crate::types::is_readied_type(ty)
    {
        unsafe { crate::types::PyType_Ready(ty) };
    }

    // RFC 0066 WS3: allocating an instance of `type` (or a metaclass —
    // any `type` subclass) mints a **type object**, and the caller will
    // treat the memory as a `PyHeapTypeObject`: pybind11's
    // `make_new_python_type`/`make_default_metaclass` call
    // `metaclass->tp_alloc(metaclass, 0)`, write `tp_name`/`tp_base`/
    // `tp_flags`/... straight into the struct, and hand it to
    // `PyType_Ready`. A legacy `PyObjectBox` here is memory corruption —
    // the Rust payload sits exactly where `tp_name`..`tp_as_number` live,
    // so every field the extension did *not* write reads as payload bytes
    // (scipy's `_highspy._core` crashed in `inherit_slots` on a garbage
    // `tp_as_number`). Hand back a faithful zeroed block, exactly
    // CPython's `type_new` contract. Left unregistered: until
    // `PyType_Ready` bridges it, the pointer classifies as foreign.
    if is_type_metatype(ty) {
        let basicsize = unsafe { (*ty).tp_basicsize };
        let itemsize = unsafe { (*ty).tp_itemsize };
        // A type instance is always at least a `PyHeapTypeObject` (936
        // bytes on CPython 3.14, `ht_token` included) — the caller writes
        // `ht_type` slots and
        // the embedded `as_number`/`as_sequence`/… suites straight into
        // the block. Clamp for a metaclass whose struct under-reports its
        // size (e.g. never readied, so `tp_basicsize` was never
        // inherited); a short block here is silent heap corruption.
        const HEAPTYPE_SIZE: PySsizeT = crate::types::HEAP_TYPE_BYTES as PySsizeT;
        let total = basicsize.max(HEAPTYPE_SIZE) + nitems.max(0) * itemsize.max(0);
        let raw = unsafe { crate::memory::PyObject_Calloc(1, total as usize) } as *mut PyObject;
        if raw.is_null() {
            crate::errors::set_runtime_error("PyType_GenericAlloc: out of memory");
            return ptr::null_mut();
        }
        unsafe {
            (*raw).ob_refcnt = 1;
            (*raw).ob_type = ty;
            crate::object::Py_IncRef(ty as *mut PyObject);
        }
        unready().push(raw as usize);
        return raw;
    }

    // RFC 0045 (wave 3): an inline-storage type (`tp_basicsize >
    // sizeof(PyObject)`) gets a faithful `tp_basicsize`-wide body whose
    // fields live at their declared offsets — the `PyArrayObject` shape —
    // rather than the legacy `PyObjectBox` (whose Rust payload would sit
    // exactly where the extension expects `self->field`). The fresh
    // instance is owned by the VM and pinned for C's borrow.
    //
    // RFC 0047 (wave 5): container-body types (VM list/tuple subclasses)
    // take the same route — a plain box carrying their `ob_type` would be
    // misclassified as a mirror by the type-keyed `is_mirror`. The zeroed
    // body reads as a safe empty container until initialised.
    if crate::types::is_inline_instance_type(ty) || crate::types::is_container_body_type(ty) {
        // (Every question above is about the type, which stays as it is.)
        if !env_flag!("WEAVEPY_TRACE_CTOR") {
            crate::types::note_type_flag(ty, tyflag::ALLOC_INLINE);
        }
        return inline_alloc(ty, nitems);
    }

    let basicsize = unsafe { (*ty).tp_basicsize };
    let itemsize = unsafe { (*ty).tp_itemsize };
    let total = basicsize.max(std::mem::size_of::<PyObjectBox>() as PySsizeT)
        + nitems.max(0) * itemsize.max(0);

    // Allocate raw zeroed storage with at least 8-byte alignment.
    let layout = match Layout::from_size_align(total as usize, std::mem::align_of::<PyObjectBox>())
    {
        Ok(l) => l,
        Err(_) => {
            crate::errors::set_runtime_error("PyType_GenericAlloc: invalid layout");
            return ptr::null_mut();
        }
    };
    let raw = unsafe { alloc_zeroed(layout) };
    if raw.is_null() {
        crate::errors::set_runtime_error("PyType_GenericAlloc: out of memory");
        return ptr::null_mut();
    }

    // Seed the payload with a real `Object::Instance` bound to the bridged
    // class, so the extension's `tp_new`/`tp_init` and
    // `PyObject_SetAttrString` operate on a genuine instance whose
    // `__dict__` round-trips through `clone_object`. This covers both stock
    // types finalised via `PyType_Ready` (RFC 0044, WS5) and the heap
    // mirrors minted by `install_user_type` for a *VM* class that a foreign
    // C `tp_new` allocates — pandas' `class NAType(C_NAType)`, whose cdef
    // base's `__pyx_tp_new` calls `NAType->tp_alloc(NAType, 0)` and expects
    // back a real `NAType` instance (not the `Object::None` placeholder).
    // A foreign (un-bridged) extension type keeps the historical `None`.
    let payload_obj = match unsafe { crate::types::bridge_type(ty) } {
        Some(cls) => {
            // A builtin-container subclass needs its native payload seeded
            // at allocation, exactly like the VM's own `instantiate` —
            // sqlalchemy's `cdef class immutabledict(dict)` allocates
            // through `dict.tp_new → tp_alloc` (this function) and then
            // `dict.__init__` demands a real dict payload behind the
            // instance ("descriptor '__init__' requires a container
            // instance" otherwise).
            let bt = weavepy_vm::builtin_types::builtin_types();
            let native: Option<Object> = if cls.is_subclass_of(&bt.dict_) {
                Some(Object::Dict(weavepy_vm::sync::Rc::new(
                    weavepy_vm::sync::RefCell::new(weavepy_vm::object::DictData::default()),
                )))
            } else if cls.is_subclass_of(&bt.list_) {
                Some(Object::List(weavepy_vm::sync::Rc::new(
                    weavepy_vm::sync::RefCell::new(Vec::new()),
                )))
            } else if cls.is_subclass_of(&bt.set_) {
                Some(Object::Set(weavepy_vm::sync::Rc::new(
                    weavepy_vm::sync::RefCell::new(weavepy_vm::object::SetData::default()),
                )))
            } else {
                None
            };
            let inst = match native {
                Some(n) => weavepy_vm::types::PyInstance::with_native(cls, n),
                None => weavepy_vm::types::PyInstance::new(cls),
            };
            Object::Instance(weavepy_vm::sync::Rc::new(inst))
        }
        None => Object::None,
    };

    // Use placement-style initialisation: write a fresh PyObjectBox
    // header into the start of the allocation. We use ptr::write
    // (not deref-assign) because the underlying storage is
    // uninitialised.
    let bx = raw as *mut PyObjectBox;
    unsafe {
        ptr::write(
            bx,
            PyObjectBox {
                head: PyObject {
                    ob_refcnt: 1,
                    ob_type: ty,
                },
                exc: crate::object::ExcFields::default(),
                payload: PayloadCell::from_object(payload_obj),
            },
        );
        crate::object::Py_IncRef(ty as *mut PyObject);
    }
    crate::object::register_minted(raw as *mut PyObject);
    if crate::object::freebox_trace_enabled() {
        let tyname = unsafe { crate::object::debug_type_name(raw as *mut PyObject) };
        if tyname.contains("Engine") {
            eprintln!(
                "[ALLOC] genericalloc p=0x{:x} type={}",
                raw as usize, tyname
            );
        }
    }
    raw as *mut PyObject
}

/// An instance of `ty` with an inline body, its first reference C's.
fn inline_alloc(ty: *mut PyTypeObject, nitems: PySsizeT) -> *mut PyObject {
    crate::interp::release_held();
    let body = crate::instance::make_inline_instance(ty, nitems);
    if body.is_null() {
        crate::errors::set_runtime_error("PyType_GenericAlloc: type is not bridged");
        return ptr::null_mut();
    }
    unsafe { crate::object::Py_IncRef(ty as *mut PyObject) };
    body
}

/// `ht_name` and `ht_qualname`, in words of a `PyHeapTypeObject`.
const NAMES: [usize; 2] = [856 / 8, 872 / 8];

/// The classes that [`PyType_GenericAlloc`] allocated and nothing has
/// readied yet: nearly always none, or the one that C is making.
fn unready() -> std::sync::MutexGuard<'static, Vec<usize>> {
    static UNREADY: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    UNREADY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Takes `ty` off the classes that wait to be readied; whether it was one.
fn take_unready(ty: *mut PyTypeObject) -> bool {
    let mut all = unready();
    let at = all.iter().rposition(|&p| p == ty as usize);
    at.map(|at| all.swap_remove(at)).is_some()
}

/// The `ht_name` and `ht_qualname` that C has given a class of its own
/// allocation, which is being readied (`tp_name` may say more, or be the
/// template's that the class was copied from).
pub(crate) fn names_given(ty: *mut PyTypeObject) -> Option<[Option<String>; 2]> {
    take_unready(ty).then(|| {
        NAMES.map(|at| {
            let name = unsafe { *ty.cast::<*mut PyObject>().add(at) };
            if name.is_null() {
                return None;
            }
            match unsafe { crate::object::clone_object(name) } {
                Object::Str(s) => Some(s.to_string()),
                _ => None,
            }
        })
    })
}

/// Frees a class that [`PyType_GenericAlloc`] allocated and nothing readied
/// (a module's start failed halfway), with what CPython's `type_dealloc`
/// releases.
///
/// # Safety
/// `ty` is a class whose last reference is gone.
pub(crate) unsafe fn free_unready_class(ty: *mut PyTypeObject) {
    // (Another's memory is the extension's.)
    if !take_unready(ty) {
        return;
    }
    unsafe {
        let words = ty.cast::<*mut PyObject>();
        for owned in [
            (*ty).tp_base.cast::<PyObject>(),
            (*ty).tp_dict,
            (*ty).tp_bases,
            *words.add(NAMES[0]),
            *words.add(NAMES[1]),
            (*ty.cast::<PyObject>()).ob_type.cast::<PyObject>(),
        ] {
            if !owned.is_null() {
                crate::object::Py_DecRef(owned);
            }
        }
        crate::memory::PyObject_Free(ty.cast());
    }
}

/// True iff instances of `ty` are *type objects*: `ty` is `type` itself
/// or a subclass of it (a metaclass). Decided by the fast-subclass flag
/// CPython stamps in `inherit_special`, with a bounded `tp_base`-chain
/// walk as fallback for a hand-rolled metaclass readied before its flags
/// were flattened.
pub(crate) fn is_type_metatype(ty: *mut PyTypeObject) -> bool {
    let type_ty = crate::types::PyType_Type.as_ptr();
    if std::ptr::eq(ty, type_ty) {
        return true;
    }
    if unsafe { (*ty).tp_flags } & crate::layout::tpflags::TYPE_SUBCLASS != 0 {
        return true;
    }
    let mut base = unsafe { (*ty).tp_base };
    for _ in 0..64 {
        if base.is_null() {
            return false;
        }
        if std::ptr::eq(base, type_ty) {
            return true;
        }
        base = unsafe { (*base).tp_base };
    }
    false
}

/// `PyType_GenericNew(type, args, kwds)` — default `tp_new`. Calls
/// `tp_alloc` (or [`PyType_GenericAlloc`] if no custom alloc is
/// registered).
#[no_mangle]
pub unsafe extern "C" fn PyType_GenericNew(
    ty: *mut PyTypeObject,
    _args: *mut PyObject,
    _kwds: *mut PyObject,
) -> *mut PyObject {
    if ty.is_null() {
        crate::errors::set_runtime_error("PyType_GenericNew: NULL type");
        return ptr::null_mut();
    }
    if let Some(slot_table) = unsafe { crate::slottable::slot_table_for(ty) } {
        let alloc_slot = slot_table.get(crate::slottable::Py_tp_alloc);
        if !alloc_slot.is_null() {
            let f: unsafe extern "C" fn(*mut PyTypeObject, PySsizeT) -> *mut PyObject =
                unsafe { alloc_slot.cast() };
            return unsafe { f(ty, 0) };
        }
    }
    unsafe { PyType_GenericAlloc(ty, 0) }
}

/// `_PyObject_New(type)` — non-variadic alloc helper.
#[no_mangle]
pub unsafe extern "C" fn _PyObject_New(ty: *mut PyTypeObject) -> *mut PyObject {
    unsafe { PyType_GenericAlloc(ty, 0) }
}

/// `_PyObject_NewVar(type, nitems)` — variadic alloc helper.
#[no_mangle]
pub unsafe extern "C" fn _PyObject_NewVar(
    ty: *mut PyTypeObject,
    nitems: PySsizeT,
) -> *mut PyObject {
    unsafe { PyType_GenericAlloc(ty, nitems) }
}

/// `PyObject_Init(o, type)` — fill the header on a pre-allocated
/// block.
#[no_mangle]
pub unsafe extern "C" fn PyObject_Init(o: *mut PyObject, ty: *mut PyTypeObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let head = &mut *o;
        head.ob_refcnt = 1;
        head.ob_type = ty;
    }
    o
}

/// `PyObject_InitVar(o, type, size)` — variadic init helper.
#[no_mangle]
pub unsafe extern "C" fn PyObject_InitVar(
    o: *mut PyObject,
    ty: *mut PyTypeObject,
    _size: PySsizeT,
) -> *mut PyObject {
    unsafe { PyObject_Init(o, ty) }
}

/// The slot that `get` reads of the type at `t`, or of the first of its bases
/// to have one.
unsafe fn slot_up(
    mut t: *mut PyTypeObject,
    get: impl Fn(&PyTypeObject) -> *mut std::ffi::c_void,
) -> *mut std::ffi::c_void {
    while !t.is_null() {
        let slot = get(unsafe { &*t });
        if !slot.is_null() {
            return slot;
        }
        t = unsafe { (*t).tp_base };
    }
    ptr::null_mut()
}

/// The `tp_getattro` of a type that has the older `tp_getattr` only, which
/// takes the name as text.
unsafe extern "C" fn getattro_by_text(o: *mut PyObject, name: *mut PyObject) -> *mut PyObject {
    let text = unsafe { crate::strings::PyUnicode_AsUTF8(name) };
    let slot = unsafe { slot_up((*o).ob_type, |t| t.tp_getattr) };
    if text.is_null() || slot.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the slot holds a `getattrfunc`.
    let slot: unsafe extern "C" fn(*mut PyObject, *mut std::ffi::c_char) -> *mut PyObject =
        unsafe { std::mem::transmute(slot) };
    unsafe { slot(o, text.cast_mut()) }
}

/// Likewise its `tp_setattro`, by `tp_setattr`.
unsafe extern "C" fn setattro_by_text(
    o: *mut PyObject,
    name: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    let text = unsafe { crate::strings::PyUnicode_AsUTF8(name) };
    let slot = unsafe { slot_up((*o).ob_type, |t| t.tp_setattr) };
    if text.is_null() || slot.is_null() {
        return -1;
    }
    // SAFETY: the slot holds a `setattrfunc`.
    let slot: unsafe extern "C" fn(*mut PyObject, *mut std::ffi::c_char, *mut PyObject) -> c_int =
        unsafe { std::mem::transmute(slot) };
    unsafe { slot(o, text.cast_mut(), value) }
}

/// Give the type at `t`, which is just being readied, the slots that take a
/// name as an object where it has the older ones only (`tp_getattr` and
/// `tp_setattr`, which f2py's modules still use), before it takes any from
/// its base.
///
/// # Safety
/// `t` must point at a type.
pub(crate) unsafe fn adopt_named_slots(t: *mut PyTypeObject) {
    let t = unsafe { &mut *t };
    if t.tp_getattro.is_null() && !t.tp_getattr.is_null() {
        t.tp_getattro = getattro_by_text as *mut std::ffi::c_void;
    }
    if t.tp_setattro.is_null() && !t.tp_setattr.is_null() {
        t.tp_setattro = setattro_by_text as *mut std::ffi::c_void;
    }
}

/// The same for the slots of a type made from a spec.
pub(crate) fn adopt_named_slots_of(slots: &mut crate::slottable::SlotTable) {
    use crate::slottable as ids;
    for (named, by_text, slot) in [
        (
            ids::Py_tp_getattro,
            ids::Py_tp_getattr,
            getattro_by_text as *mut std::ffi::c_void,
        ),
        (
            ids::Py_tp_setattro,
            ids::Py_tp_setattr,
            setattro_by_text as *mut std::ffi::c_void,
        ),
    ] {
        if slots.get(named).is_null() && !slots.get(by_text).is_null() {
            slots.install(named, slot);
        }
    }
}

/// `PyObject_GenericGetAttr(o, name)` — default `__getattribute__`:
/// data descriptor → instance dict → class attr, the `object.__getattribute__`
/// body.
///
/// Crucially this is the **generic** body, not full attribute dispatch: a C
/// extension type routinely sets `tp_getattro = PyObject_GenericGetAttr` (or
/// calls it as the fallback inside its own `tp_getattro`, e.g. a proxy that
/// special-cases one name). Delegating to [`PyObject_GetAttr`] would re-enter
/// that very slot — the VM's `LOAD_ATTR` dispatches the type's
/// `__getattribute__`, which is the C slot — and recurse until the stack
/// overflows. For a bridged instance we therefore call the VM's *default*
/// `object.__getattribute__` body, which never re-dispatches the override.
#[no_mangle]
pub unsafe extern "C" fn PyObject_GenericGetAttr(
    o: *mut PyObject,
    name: *mut PyObject,
) -> *mut PyObject {
    if o.is_null() || name.is_null() {
        return ptr::null_mut();
    }
    if !crate::abstract_::is_class(o) {
        let name = unsafe { crate::peek::Arg::new(name) };
        if let Some(v) = crate::abstract_::accessor_read(o, &name, true) {
            return v;
        }
    }
    let obj = unsafe { crate::object::clone_object(o) };
    // Only a bridged *instance* can route attribute access back through its
    // type's `tp_getattro`; every other shape keeps the historical full
    // dispatch (and so its `__getattr__` fallback, special getsets, …).
    if matches!(obj, Object::Instance(_)) {
        let key = match unsafe { crate::object::clone_object(name) } {
            Object::Str(s) => s,
            other => {
                crate::errors::set_pending(
                    Some(
                        weavepy_vm::builtin_types::builtin_types()
                            .type_error
                            .clone(),
                    ),
                    Object::from_str(format!(
                        "attribute name must be string, not '{}'",
                        other.type_name_owned()
                    )),
                );
                return ptr::null_mut();
            }
        };
        match weavepy_vm::struct_attr(&obj, &key) {
            weavepy_vm::StructAttr::Value(v) => return crate::object::into_owned(v),
            weavepy_vm::StructAttr::Missing => {
                crate::errors::raise_missing(&obj, &Object::Str(key.clone()), &key);
                return ptr::null_mut();
            }
            weavepy_vm::StructAttr::Unknown => {}
        }
        if let Some(res) = crate::interp::ensure_active(|| {
            crate::interp::with_interp_mut(|interp| interp.generic_getattr_public(&obj, &key))
        }) {
            return match res {
                Ok(v) => crate::object::into_owned(v),
                Err(e) => {
                    crate::errors::set_pending_from_runtime(e);
                    ptr::null_mut()
                }
            };
        }
    }
    if matches!(obj, Object::Foreign(_)) {
        if let Object::Str(key) = unsafe { crate::object::clone_object(name) } {
            return crate::abstract_::foreign_generic_getattr(o, &obj, &key);
        }
    }
    unsafe { crate::abstract_::PyObject_GetAttr(o, name) }
}

/// `PyObject_GenericSetAttr(o, name, value)` — default `__setattr__` /
/// `__delattr__` (`value == NULL` deletes).
///
/// See [`PyObject_GenericGetAttr`]: this is the generic `object.__setattr__`
/// body, *not* full dispatch, so a C type whose `tp_setattro` calls
/// `PyObject_GenericSetAttr` does not recurse back into its own slot.
#[no_mangle]
pub unsafe extern "C" fn PyObject_GenericSetAttr(
    o: *mut PyObject,
    name: *mut PyObject,
    value: *mut PyObject,
) -> c_int {
    if o.is_null() || name.is_null() {
        return -1;
    }
    // (A slot of an instance that Python code's class lays out: what a
    // validator sets on every model that it makes.)
    if !value.is_null() {
        if let Some(obj) = unsafe { crate::peek::instance_of(o) } {
            let (key, val) = unsafe { (crate::peek::Arg::new(name), crate::peek::Arg::new(value)) };
            if let Object::Str(key) = &*key {
                if weavepy_vm::generic_set_slot(obj, key, &val) {
                    return 0;
                }
            }
        }
    }
    let obj = unsafe { crate::object::clone_object(o) };
    if matches!(obj, Object::Instance(_) | Object::Foreign(_)) {
        let key = match unsafe { crate::object::clone_object(name) } {
            Object::Str(s) => s,
            other => {
                crate::errors::set_pending(
                    Some(
                        weavepy_vm::builtin_types::builtin_types()
                            .type_error
                            .clone(),
                    ),
                    Object::from_str(format!(
                        "attribute name must be string, not '{}'",
                        other.type_name_owned()
                    )),
                );
                return -1;
            }
        };
        let val = if value.is_null() {
            None
        } else {
            Some(unsafe { crate::object::clone_object(value) })
        };
        if val
            .as_ref()
            .is_some_and(|v| weavepy_vm::generic_set_slot(&obj, &key, v))
        {
            return 0;
        }
        if let Some(res) = crate::interp::ensure_active(|| {
            crate::interp::with_interp_mut(|interp| {
                interp.generic_setattr_public(&obj, &key, val.clone())
            })
        }) {
            return match res {
                Ok(()) => 0,
                Err(e) => {
                    crate::errors::set_pending_from_runtime(e);
                    -1
                }
            };
        }
    }
    unsafe { crate::abstract_::PyObject_SetAttr(o, name, value) }
}

/// `PyObject_GenericGetDict(o, closure)` — return `o.__dict__`. Used
/// as the default getter for the `__dict__` descriptor on heap types.
#[no_mangle]
pub unsafe extern "C" fn PyObject_GenericGetDict(
    o: *mut PyObject,
    _closure: *mut std::ffi::c_void,
) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    let obj = unsafe { crate::object::clone_object(o) };
    if let Object::Foreign(_) = &obj {
        // (Its type's own memory holds the dictionary, made when it's first
        // asked for.)
        if let Some(place) = unsafe { crate::foreign::dict_place(o) } {
            return unsafe {
                if (*place).is_null() {
                    *place = crate::containers::PyDict_New();
                }
                crate::object::Py_XNewRef(*place)
            };
        }
    }
    let dict = match &obj {
        Object::Module(m) => m.dict.clone(),
        Object::Instance(inst) => inst.dict.share(),
        Object::Type(t) => t.dict.clone(),
        _ => {
            crate::errors::set_attribute_error("object has no __dict__");
            return ptr::null_mut();
        }
    };
    crate::object::into_owned(Object::Dict(dict))
}

/// `PyObject_GenericSetDict(o, value, closure)` — set `o.__dict__`.
#[no_mangle]
pub unsafe extern "C" fn PyObject_GenericSetDict(
    o: *mut PyObject,
    value: *mut PyObject,
    _closure: *mut std::ffi::c_void,
) -> c_int {
    if o.is_null() {
        return -1;
    }
    let obj = unsafe { crate::object::clone_object(o) };
    if value.is_null() {
        crate::errors::set_type_error("cannot delete __dict__");
        return -1;
    }
    let new_dict = match unsafe { crate::object::clone_object(value) } {
        Object::Dict(rc) => rc,
        _ => {
            crate::errors::set_type_error("__dict__ must be a dict");
            return -1;
        }
    };
    match obj {
        Object::Foreign(_) if unsafe { crate::foreign::dict_place(o) }.is_some() => {
            if let Some(place) = unsafe { crate::foreign::dict_place(o) } {
                unsafe {
                    let old = std::mem::replace(&mut *place, crate::object::Py_NewRef(value));
                    crate::object::Py_DecRef(old);
                }
            }
            0
        }
        Object::Instance(inst) => {
            // Replace contents (we can't replace the Rc since
            // PyInstance::dict is borrowed by reference elsewhere).
            let mut g = inst.dict_cell().borrow_mut();
            g.clear();
            for (k, v) in new_dict.borrow().iter() {
                g.insert(k.clone(), v.clone());
            }
            0
        }
        Object::Module(m) => {
            let mut g = m.dict.borrow_mut();
            g.clear();
            for (k, v) in new_dict.borrow().iter() {
                g.insert(k.clone(), v.clone());
            }
            0
        }
        _ => {
            crate::errors::set_type_error("object has no settable __dict__");
            -1
        }
    }
}

/// `PyObject_HashNotImplemented(o)` — raise `TypeError("unhashable
/// type")` and return -1. Used as the canonical "this type is not
/// hashable" sentinel.
#[no_mangle]
pub unsafe extern "C" fn PyObject_HashNotImplemented(o: *mut PyObject) -> isize {
    if o.is_null() {
        return -1;
    }
    let obj = unsafe { crate::object::clone_object(o) };
    let name = match &obj {
        Object::Instance(inst) => inst.cls().name.clone(),
        _ => "object".to_owned(),
    };
    crate::errors::set_type_error(format!("unhashable type: '{name}'"));
    -1
}

/// `_Py_HashPointer(p)` — pointer-identity hash. Mirrors CPython's
/// implementation: rotate the high bits down so consecutive
/// pointers don't collide on the low-bit modulus.
#[no_mangle]
pub unsafe extern "C" fn _Py_HashPointer(p: *const std::ffi::c_void) -> isize {
    if p.is_null() {
        return 0;
    }
    let v = p as usize;
    let rotated = v.rotate_right(4);
    rotated as isize
}

/// Same as [`_Py_HashPointer`] but without the leading underscore;
/// CPython 3.13 promoted the symbol to the public ABI.
#[no_mangle]
pub unsafe extern "C" fn Py_HashPointer(p: *const std::ffi::c_void) -> isize {
    unsafe { _Py_HashPointer(p) }
}

/// `_Py_HashBytes(src, len)` — bytewise hash. We use Rust's default
/// hasher; the actual numeric value isn't observable through the
/// C-API (it's reduced modulo something that doesn't expose it).
#[no_mangle]
pub unsafe extern "C" fn _Py_HashBytes(src: *const std::ffi::c_void, len: PySsizeT) -> isize {
    if src.is_null() || len <= 0 {
        return 0;
    }
    use std::hash::{Hash, Hasher};
    let bytes = unsafe { std::slice::from_raw_parts(src as *const u8, len as usize) };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    let h = hasher.finish() as isize;
    if h == -1 {
        -2
    } else {
        h
    }
}

/// `Py_GenericAlias(origin, args)` — the C implementation behind
/// `__class_getitem__ = classmethod(Py_GenericAlias)` (numpy's `dtype`,
/// stdlib C container types). Builds the VM's generic-alias shape (a
/// namespace carrying `__origin__`/`__args__`/`__parameters__`) so the
/// result unions (`dtype[np.character] | StringDType`), reprs, and
/// introspects like any other alias — a bare tuple did none of that.
#[no_mangle]
pub unsafe extern "C" fn Py_GenericAlias(a: *mut PyObject, b: *mut PyObject) -> *mut PyObject {
    if a.is_null() || b.is_null() {
        return ptr::null_mut();
    }
    let oa = unsafe { crate::object::clone_object(a) };
    let ob = unsafe { crate::object::clone_object(b) };
    crate::object::into_owned(weavepy_vm::make_generic_alias_public(oa, ob))
}
