//! Real `_weakref` Rust core — RFC 0024.
//!
//! See [`crate::weakref_registry`] for the `Arc<…>` non-Send-Sync
//! rationale.

#![allow(clippy::arc_with_non_send_sync)]
//!
//! Replaces the cooperative shim in `stdlib::weakref_mod`. The
//! new module exposes:
//!
//! - **`ref(obj, callback=None)`** that returns a callable
//!   weakref. Calling the ref returns the live target while
//!   it's reachable; once the cycle GC clears the referent,
//!   the call returns `None` and the callback fires.
//! - **`proxy(obj, callback=None)`** that returns a
//!   delegating proxy. Attribute / item / call access all
//!   forward to the live target; once cleared, the proxy
//!   raises `ReferenceError` on any access.
//! - **`getweakrefcount(obj)`** that returns the number of
//!   live weakrefs targeting `obj` (via the per-thread
//!   registry).
//! - **`getweakrefs(obj)`** that returns a list of every live
//!   weakref targeting `obj`.
//! - **`_remove_dead_weakref(...)`** — compatibility no-op
//!   needed by `weakref.WeakValueDictionary` internals.
//!
//! The user-visible types (`ReferenceType`, `ProxyType`,
//! `CallableProxyType`) are real `TypeObject`s, so
//! `isinstance(w, weakref.ref)` and friends finally return
//! `True`.

use crate::sync::Rc;
use crate::sync::Rc as Arc;
use crate::sync::RefCell;

use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule, StrKey};
use crate::types::{PyInstance, TypeFlags, TypeObject};
use crate::weakref_registry::{
    self as reg, id_of, kind, register, ObjectId, WeakRefSlot, WrapperKey,
};

/// [`REF_TYPE`]'s address once built (`0` before): a type call's one
/// compare (see [`is_ref_type`]). Process-wide, as the class is (see
/// [`SHARED_TYPES`]).
static REF_TYPE_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The `ref`, `ProxyType` and `CallableProxyType` classes, built once for
/// the process: every thread's `weakref.ref(x)` is an instance of the one
/// `weakref.ref` (and finds the one cached reference), as CPython's are.
/// Each thread keeps its handle in its own cell below.
static SHARED_TYPES: parking_lot::Mutex<[Option<Rc<TypeObject>>; 3]> =
    parking_lot::Mutex::new([None, None, None]);

/// The process's class in `SHARED_TYPES[slot]`, adopted into the thread's
/// `cell`, building it with `build` the first time any thread asks (a
/// class another thread published meanwhile wins).
fn shared_type(
    slot: usize,
    cell: &RefCell<Option<Rc<TypeObject>>>,
    build: impl FnOnce() -> Rc<TypeObject>,
) -> Rc<TypeObject> {
    if let Some(t) = cell.borrow().clone() {
        return t;
    }
    let published = SHARED_TYPES.lock()[slot].clone();
    let t = match published {
        Some(t) => t,
        None => {
            let built = build();
            SHARED_TYPES.lock()[slot].get_or_insert(built).clone()
        }
    };
    *cell.borrow_mut() = Some(t.clone());
    t
}

thread_local! {
    static REF_TYPE: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    static PROXY_TYPE: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    static CALLABLE_PROXY_TYPE: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_weakref"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static(
                "Low-level weak reference machinery. \
                 References zero out when the cycle GC \
                 collects the referent; callbacks fire as \
                 part of the clear phase.",
            ),
        );
        // `ref` IS the ReferenceType type object, exactly as in CPython
        // (`_weakref.ref is _weakref.ReferenceType`); instantiation routes
        // through `construct_ref` via the VM's builtin-type special-case.
        d.insert(
            DictKey(Object::from_static("ref")),
            Object::Type(ref_type()),
        );
        d.insert(DictKey(Object::from_static("proxy")), b("proxy", new_proxy));
        d.insert(
            DictKey(Object::from_static("getweakrefcount")),
            b("getweakrefcount", get_weakref_count),
        );
        d.insert(
            DictKey(Object::from_static("getweakrefs")),
            b("getweakrefs", get_weakrefs),
        );
        d.insert(
            DictKey(Object::from_static("ReferenceType")),
            Object::Type(ref_type()),
        );
        d.insert(
            DictKey(Object::from_static("_install_weak_tables")),
            b("_install_weak_tables", install_weak_tables),
        );
        d.insert(
            DictKey(Object::from_static("ProxyType")),
            Object::Type(proxy_type()),
        );
        d.insert(
            DictKey(Object::from_static("CallableProxyType")),
            Object::Type(callable_proxy_type()),
        );
        d.insert(
            DictKey(Object::from_static("_clear_weakrefs_no_callbacks")),
            b("_clear_weakrefs_no_callbacks", clear_weakrefs_no_callbacks),
        );
        d.insert(
            DictKey(Object::from_static("_remove_dead_weakref")),
            b("_remove_dead_weakref", remove_dead_weakref),
        );
    }
    Rc::new(PyModule {
        name: "_weakref".to_owned(),
        filename: None,
        dict,
    })
}

/// Internal bridge for the bundled C API shim. Clearing through the
/// registry avoids allocating a clearing closure in every wrapper.
fn clear_weakrefs_no_callbacks(args: &[Object]) -> Result<Object, RuntimeError> {
    let [target] = args else {
        return Err(type_error(
            "_clear_weakrefs_no_callbacks() takes exactly one argument",
        ));
    };
    // Match the native C API: detach every watcher and discard the
    // returned callbacks without publishing any to the pending queue.
    drop(reg::notify_clear(id_of(target)));
    Ok(Object::None)
}

fn b(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(body),
        call_kw: None,
    }))
}

fn b_dyn(
    name: &'static str,
    body: impl Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(body),
        call_kw: None,
    }))
}

/// Type-dict method variant of [`b`]: looked up through the class MRO,
/// so it must bind the receiver like CPython's method descriptors.
fn m(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(body),
        call_kw: None,
    }))
}

/// Type-level `__call__` for `weakref`/proxy instances.
///
/// CPython looks up special methods (here `__call__`) on the *type*,
/// not the instance, so `weakref.ref(obj)()` must resolve `__call__`
/// via the class MRO. Each ref instance stores its per-target deref
/// closure in its traced native slots or dictionary; this shared
/// type-level method bridges to it so `r()` returns the live target
/// (or `None` once the referent is collected).
fn ref_type_call(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = args
        .first()
        .ok_or_else(|| type_error("__call__() missing self"))?;
    if args.len() > 1 {
        return Err(type_error(format!(
            "weakref expected 0 arguments, got {}",
            args.len() - 1
        )));
    }
    if let Object::Instance(inst) = me {
        let getter = reg::wrapper_value(inst, WrapperKey::Get);
        if let Some(Object::Builtin(b)) = getter {
            return (b.call)(&[]);
        }
    }
    Err(type_error("__call__() requires a weakref instance"))
}

/// [`ref_type_call`]'s leaf half: a weakref instance's referent, or
/// `None` once it died; anything else declines to the full call.
fn ref_call_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [me @ Object::Instance(inst)] = args else {
        return None;
    };
    if let Some(r) = reg::wrapper_deref_in_place(inst) {
        return r.ok().map(Ok);
    }
    ref_type_call(std::slice::from_ref(me)).ok().map(Ok)
}

/// C-API bridge (`PyWeakref_NewRef`): mint a plain weakref to `target`,
/// exactly like `_weakref.ref(target, callback)`.
pub fn c_new_ref(target: Object, callback: Option<Object>) -> Result<Object, RuntimeError> {
    if !supports_weakref(&target) {
        return Err(type_error(format!(
            "cannot create weak reference to '{}' object",
            target.type_name_owned()
        )));
    }
    Ok(make_ref_object(target, callback, kind::REF))
}

/// C-API bridge (RFC 0072 WS2): the live `weakref.ref` class
/// (`ReferenceType`) for this thread's interpreter — the identity the
/// faithful `PyWeakReference` shell validates and bridges against.
pub fn capi_ref_class() -> Rc<TypeObject> {
    ref_type()
}

/// C-API bridge (RFC 0072 WS2): the subclass-allocation path
/// (CPython's `weakref___new__`) for a **C-side** `tp_new` chain — a
/// Cython `cdef class V(ref)` calls its base's `tp_new` slot directly
/// with `(ob, callback)`, and the result must be a fully-wired ref
/// whose class is the (harvested) subclass.
pub fn capi_subclass_new(
    cls: Rc<TypeObject>,
    target: Object,
    callback: Option<Object>,
) -> Result<Object, RuntimeError> {
    if !supports_weakref(&target) {
        return Err(type_error(format!(
            "cannot create weak reference to '{}' object",
            target.type_name_owned()
        )));
    }
    Ok(make_ref_object_with_class(
        target,
        callback,
        kind::REF,
        Some(cls),
    ))
}

/// C-API bridge (`PyWeakref_GetRef`): referent of a weakref wrapper.
/// `Some(Some(target))` while live, `Some(None)` once dead, `None` when
/// `obj` isn't a weakref wrapper at all.
pub fn c_referent(obj: &Object) -> Option<Option<Object>> {
    wrapper_referent(obj)
}

/// Referent of a ref/proxy wrapper through its per-instance deref
/// closure. `Some(Some(target))` while live, `Some(None)` once dead,
/// `None` when `obj` isn't a weakref wrapper at all.
/// `_install_weak_tables(WeakKeyDictionary, WeakSet)`: serve the plain
/// lookups of the two classes natively for keys that compare by identity
/// (see [`identity_keyed`]), each falling back to the Python method it
/// replaces for anything else.
fn install_weak_tables(args: &[Object]) -> Result<Object, RuntimeError> {
    let (wkd, ws) = match args {
        [Object::Type(wkd), Object::Type(ws)] => (wkd, ws),
        [Object::Type(wkd), Object::Type(ws), Object::Type(keyed), rest @ ..] => {
            // (A `WeakValueDictionary` store builds a `KeyedRef` in place.)
            keyed.pure_new.set(Some(keyedref_pure_new));
            if let [Object::Type(wvd)] = rest {
                note_removal_twin(TWIN_WVD, wvd, "remove");
            }
            (wkd, ws)
        }
        _ => {
            return Err(type_error(
                "_install_weak_tables() expects the weak classes",
            ))
        }
    };
    note_removal_twin(TWIN_WKD, wkd, "remove");
    note_removal_twin(TWIN_SET, ws, "_remove");
    let own = |cls: &Rc<TypeObject>, name: &str| cls.dict.borrow().get(&StrKey(name)).cloned();
    if let (Some(getitem), Some(get), Some(contains), Some(setitem)) = (
        own(wkd, "__getitem__"),
        own(wkd, "get"),
        own(wkd, "__contains__"),
        own(wkd, "__setitem__"),
    ) {
        crate::stdlib::struct_mod::install_fast_methods(
            wkd,
            [
                (
                    "__getitem__",
                    wkd_getitem_fast as crate::leaf_builtins::Fast,
                    getitem,
                ),
                ("get", wkd_get_fast, get),
                ("__contains__", wkd_contains_fast, contains),
                ("__setitem__", wkd_setitem_fast, setitem),
            ],
        );
    }
    if let (Some(add), Some(contains), Some(discard), Some(remove)) = (
        own(ws, "add"),
        own(ws, "__contains__"),
        own(ws, "discard"),
        own(ws, "remove"),
    ) {
        crate::stdlib::struct_mod::install_fast_methods(
            ws,
            [
                ("add", weakset_add_fast as crate::leaf_builtins::Fast, add),
                ("__contains__", weakset_contains_fast, contains),
                ("discard", weakset_discard_fast, discard),
                ("remove", weakset_remove_fast, remove),
            ],
        );
    }
    for (i, cls) in [wkd, ws].into_iter().enumerate() {
        if let Some(Object::Builtin(b)) = own(cls, "__contains__") {
            CONTAINS_BUILTINS[i].store(
                Rc::as_ptr(&b) as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }
    Ok(Object::None)
}

/// The addresses of the native `__contains__` methods installed on
/// `WeakKeyDictionary` and `WeakSet` (see [`weak_contains`]).
static CONTAINS_BUILTINS: [std::sync::atomic::AtomicUsize; 2] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 2];

/// `item in container` when `b`, the container's class's `__contains__`,
/// is one of the weak tables' native ones: its fast half's answer, `None`
/// for any other method or a shape the Python method takes.
pub(crate) fn weak_contains(
    b: &Rc<crate::object::BuiltinFn>,
    container: &Object,
    item: &Object,
) -> Option<bool> {
    let p = Rc::as_ptr(b) as usize;
    let args = [container.clone(), item.clone()];
    let r = if p == CONTAINS_BUILTINS[0].load(std::sync::atomic::Ordering::Relaxed) {
        wkd_contains_fast(&args)
    } else if p == CONTAINS_BUILTINS[1].load(std::sync::atomic::Ordering::Relaxed) {
        weakset_contains_fast(&args)
    } else {
        None
    };
    match r? {
        Ok(Object::Bool(found)) => Some(found),
        _ => None,
    }
}

/// `KeyedRef(ob, callback, key)` while the class keeps `weakref`'s own
/// `__new__` and `__init__` (a verdict kept per class version): the ref
/// `ref.__new__(cls, ob, callback)` makes, its `key` slot set, as those
/// methods leave it. `None` for any other call (an object that can't be
/// weakly referenced, whose error the full call raises).
fn keyedref_pure_new(cls: &Rc<TypeObject>, args: &[Object]) -> Option<Object> {
    let [ob, callback, key] = args else {
        return None;
    };
    let own = |name: &str| match cls.dict.borrow().get(&StrKey(name)) {
        Some(Object::Function(f)) => f.code().qualname == format!("KeyedRef.{name}"),
        Some(Object::StaticMethod(m)) => matches!(
            m.func(),
            Object::Function(f) if f.code().qualname == format!("KeyedRef.{name}")
        ),
        _ => false,
    };
    if crate::trace::any_watchers_active()
        || !cls.memo_verdict(crate::types::Verdict::KeyedRefPlainNew, "", || {
            own("__new__") && own("__init__")
        })
        || !supports_weakref(ob)
    {
        return None;
    }
    let obj = make_ref_object_with_class(
        ob.clone(),
        extract_callback(Some(callback)),
        kind::REF,
        Some(cls.clone()),
    );
    let Object::Instance(inst) = &obj else {
        return None;
    };
    inst.slots.try_borrow_mut().ok()?.insert("key", key.clone());
    Some(obj)
}

/// Whether `key` compares and hashes by identity, so the stored weak
/// reference equal to `ref(key)` is the one whose referent is `key`
/// itself: a function, a class whose metaclass keeps `type`'s `__eq__`
/// and `__hash__`, or a plain instance (weakly referenceable) whose class
/// keeps `object`'s.
pub(crate) fn identity_keyed(key: &Object) -> bool {
    match key {
        Object::Function(_) => true,
        Object::Type(t) => crate::object::type_hash_is_identity(t),
        Object::Instance(i) => {
            let cls = i.cls_raw();
            i.native.get().is_none()
                && cls.native_kind.get() == 0
                && cls.c_ext_ptr.get() == 0
                && cls.dunder(crate::types::Dunder::Eq).object_owner()
                && cls.dunder(crate::types::Dunder::Hash).object_owner()
                && supports_weakref(key)
        }
        _ => false,
    }
}

/// A probe for a weak table's entry for `key` (see [`identity_keyed`]):
/// the stored live weak reference whose referent is `key`.
struct ReferentProbe<'a> {
    key: &'a Object,
    hash: i64,
}

impl crate::dictmap::Probe for ReferentProbe<'_> {
    fn probe_hash(&self) -> i64 {
        self.hash
    }

    fn probe_eq(&self, stored: &DictKey) -> bool {
        match &stored.0 {
            Object::Instance(inst) => matches!(
                reg::wrapper_deref_in_place(inst),
                Some(Ok(r)) if r.is_same(self.key)
            ),
            _ => false,
        }
    }
}

/// The probe for `key` and the weak table's `data` attribute of `recv`,
/// when the lookup is one the fast halves settle.
fn weak_table_parts(recv: &Object, key: &Object) -> Option<(Object, i64)> {
    if !identity_keyed(key) || crate::trace::any_watchers_active() {
        return None;
    }
    let Object::Instance(inst) = recv else {
        return None;
    };
    let data = match inst.dict.published() {
        Some(d) => d.try_borrow().ok()?.get(&StrKey("data")).cloned(),
        None => inst
            .dict
            .split_cell()
            .try_borrow()
            .ok()?
            .get_str("data")
            .cloned(),
    }?;
    // (As a `ref`'s hash is its referent's, see `weakref_native_hash`.)
    let hash =
        crate::object::py_hash_value(key).unwrap_or_else(|| crate::object::identity_hash(key));
    Some((data, hash))
}

/// `WeakKeyDictionary` lookups: the value of the entry for `key`, or
/// `None` for a miss (`Some(None)`) or a shape the Python method takes.
fn wkd_lookup(recv: &Object, key: &Object) -> Option<Option<Object>> {
    let (Object::Dict(d), hash) = weak_table_parts(recv, key)? else {
        return None;
    };
    let d = d.try_borrow().ok()?;
    Some(
        d.get_full(&ReferentProbe { key, hash })
            .map(|(_, _, v)| v.clone()),
    )
}

/// `wkd[key]` (a miss raises through the Python method).
fn wkd_getitem_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, key] = args else {
        return None;
    };
    wkd_lookup(recv, key)?.map(Ok)
}

/// `wkd.get(key[, default])`.
fn wkd_get_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (recv, key, default) = match args {
        [recv, key] => (recv, key, Object::None),
        [recv, key, default] => (recv, key, default.clone()),
        _ => return None,
    };
    Some(Ok(wkd_lookup(recv, key)?.unwrap_or(default)))
}

/// `key in wkd`.
fn wkd_contains_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, key] = args else {
        return None;
    };
    Some(Ok(Object::Bool(wkd_lookup(recv, key)?.is_some())))
}

/// `wkd[key] = value`: for a key already present, the value replaced and
/// the stored reference kept (as a dict store under an equal key keeps
/// it); for a new key, the entry under the reference
/// `ref(key, self._remove)` makes ([`new_member_ref`]).
fn wkd_setitem_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, key, value] = args else {
        return None;
    };
    let (Object::Dict(d), hash) = weak_table_parts(recv, key)? else {
        return None;
    };
    let found = d
        .try_borrow()
        .ok()?
        .get_full(&ReferentProbe { key, hash })
        .map(|(i, _, _)| i);
    let Some(i) = found else {
        let Object::Instance(inst) = recv else {
            return None;
        };
        let r = new_member_ref(key, &own_attr(inst, "_remove")?, hash)?;
        d.try_borrow_mut()
            .ok()?
            .insert_unique_hashed(hash, DictKey(r), value.clone());
        return Some(Ok(Object::None));
    };
    let old = {
        let mut d = d.try_borrow_mut().ok()?;
        let (_, slot) = d.get_index_mut(i)?;
        std::mem::replace(slot, value.clone())
    };
    drop(old);
    Some(Ok(Object::None))
}

/// The attribute `name` of the weak table `inst`, from its own dictionary.
fn own_attr(inst: &PyInstance, name: &'static str) -> Option<Object> {
    match inst.dict.published() {
        Some(d) => d.try_borrow().ok()?.get(&StrKey(name)).cloned(),
        None => inst
            .dict
            .split_cell()
            .try_borrow()
            .ok()?
            .get_str(name)
            .cloned(),
    }
}

/// `ref(target, callback)` for a weak table's new entry, `target` hashing
/// to `hash` by identity (see [`identity_keyed`]): an exact `ref` with its
/// callback, its hash remembered as `ref.__hash__` remembers it (the entry
/// stays discardable once the target is gone).
fn new_member_ref(target: &Object, callback: &Object, hash: i64) -> Option<Object> {
    if !supports_weakref(target) {
        return None;
    }
    let r = make_ref_object_with_class(
        target.clone(),
        extract_callback(Some(callback)),
        kind::REF,
        None,
    );
    let Object::Instance(ri) = &r else {
        return None;
    };
    ri.hash_cache.store(hash);
    Some(r)
}

/// The weak tables' removal closures a callback may be (see
/// [`removal_twin`]): `WeakSet.__init__`'s `_remove`, and
/// `WeakKeyDictionary.__init__`'s and `WeakValueDictionary.__init__`'s
/// `remove`.
const TWIN_SET: usize = 0;
const TWIN_WKD: usize = 1;
const TWIN_WVD: usize = 2;

/// Each twin's closure code and class, by address (`0` before
/// [`install_weak_tables`] notes them). The code is kept alive, so its
/// address stays its own.
static TWIN_CODE: [std::sync::atomic::AtomicUsize; 3] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];
static TWIN_CLASS: [std::sync::atomic::AtomicUsize; 3] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];

/// Note `cls`'s removal closure, the function `name` its `__init__`
/// defines, as twin `which`.
fn note_removal_twin(which: usize, cls: &Rc<TypeObject>, name: &str) {
    use std::sync::atomic::Ordering::Relaxed;
    let init = cls.dict.borrow().get(&StrKey("__init__")).cloned();
    let Some(Object::Function(init)) = init else {
        return;
    };
    let code = init.code();
    let inner = code.constants.iter().find_map(|c| match c {
        weavepy_compiler::Constant::Code(inner) if inner.name == name => Some(inner.clone()),
        _ => None,
    });
    let Some(inner) = inner else {
        return;
    };
    TWIN_CODE[which].store(std::sync::Arc::as_ptr(&inner) as usize, Relaxed);
    TWIN_CLASS[which].store(Rc::as_ptr(cls) as usize, Relaxed);
    // (Kept for good: a freed code object's address could become another
    // function's.)
    std::mem::forget(inner);
}

/// The callback `cb` of the dead weak reference `wr` when it is one of the
/// weak tables' own removal closures (see [`TWIN_CODE`]), still closed over
/// a table of the class it was written for: what the closure's body does,
/// done here with no frame. A `WeakSet`'s discards `wr` from its `data`; a
/// `WeakKeyDictionary`'s deletes `data[wr]`, a missing key being fine; a
/// `WeakValueDictionary`'s removes `data[wr.key]` if that entry's
/// reference is dead (`_remove_dead_weakref`). `true` when done (a table
/// already gone has nothing to remove), `false`, nothing touched, for any
/// other callback or a table in a shape the closure itself should see.
pub(crate) fn removal_twin(cb: &Object, wr: &Object) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let Object::Function(f) = cb else {
        return false;
    };
    // SAFETY: a GIL-serialized read of the function's code cell.
    let code = Rc::as_ptr(unsafe { &*f.code.as_ptr() }) as usize;
    let Some(which) = TWIN_CODE.iter().position(|t| t.load(Relaxed) == code) else {
        return false;
    };
    if code == 0 || crate::trace::any_watchers_active() {
        return false;
    }
    // `self = selfref()`: the table, or gone.
    let Some(selfref) = f.defaults.first() else {
        return false;
    };
    let table = match wrapper_referent(selfref) {
        Some(Some(table)) => table,
        Some(None) => return true,
        None => return false,
    };
    let Object::Instance(inst) = &table else {
        return false;
    };
    if std::ptr::from_ref(inst.cls_raw()) as usize != TWIN_CLASS[which].load(Relaxed) {
        return false;
    }
    let Some(data) = own_attr(inst, "data") else {
        return false;
    };
    let Object::Instance(dead) = wr else {
        return false;
    };
    // The stored entry is `wr` itself: a dead reference equals only
    // itself. (Anything else under its hash that isn't an exact `ref`
    // could answer `==` its own way: the closure's to ask.)
    let is_ref = |k: &Object| matches!(k, Object::Instance(i) if is_ref_type(&i.cls()));
    match (which, &data) {
        (TWIN_SET, Object::Set(s)) => {
            let Some(hash) = dead.hash_cache.get() else {
                return false;
            };
            let Ok(mut s) = s.try_borrow_mut() else {
                return false;
            };
            let mut odd = false;
            let at = s.find_by_hash(hash, |k| {
                odd |= !is_ref(&k.0);
                k.0.is_same(wr)
            });
            if odd {
                return false;
            }
            let removed = at.and_then(|i| s.swap_remove_index(i));
            drop(s);
            drop(removed);
            true
        }
        (TWIN_WKD, Object::Dict(d)) => {
            let Some(hash) = dead.hash_cache.get() else {
                return false;
            };
            let Ok(mut d) = d.try_borrow_mut() else {
                return false;
            };
            let mut odd = false;
            let at = d.find_by_hash(hash, |k| {
                odd |= !is_ref(&k.0);
                k.0.is_same(wr)
            });
            if odd {
                return false;
            }
            let removed = at.and_then(|i| d.lazy_remove_index(i));
            drop(d);
            drop(removed);
            true
        }
        (TWIN_WVD, Object::Dict(_)) => {
            // `wr.key`, a key whose hash and equality run no code.
            let key = dead
                .slots
                .try_borrow()
                .ok()
                .and_then(|s| s.get("key").cloned());
            let Some(key) = key else {
                return false;
            };
            if !matches!(
                key,
                Object::Str(_) | Object::Int(_) | Object::Bytes(_) | Object::Bool(_) | Object::None
            ) {
                return false;
            }
            remove_dead_weakref(&[data, key]).is_ok()
        }
        _ => false,
    }
}

/// `WeakSet` membership of `item`, or `None` for a shape the Python
/// method takes.
fn weakset_has(recv: &Object, item: &Object) -> Option<bool> {
    let (Object::Set(s), hash) = weak_table_parts(recv, item)? else {
        return None;
    };
    let s = s.try_borrow().ok()?;
    Some(s.get_full(&ReferentProbe { key: item, hash }).is_some())
}

/// `item in weakset`.
fn weakset_contains_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, item] = args else {
        return None;
    };
    Some(Ok(Object::Bool(weakset_has(recv, item)?)))
}

/// `weakset.discard(item)` and `remove(item)` of an item the set holds:
/// its member reference taken out, as `self.data.discard(ref(item))`
/// takes the one equal to a new reference (released once the set is
/// free again). `Some(false)` for an item it doesn't hold; `None` for a
/// shape the Python method takes.
fn weakset_take(recv: &Object, item: &Object) -> Option<bool> {
    let (Object::Set(s), hash) = weak_table_parts(recv, item)? else {
        return None;
    };
    let taken = s
        .try_borrow_mut()
        .ok()?
        .swap_take(&ReferentProbe { key: item, hash });
    Some(taken.is_some())
}

/// `weakset.discard(item)`.
fn weakset_discard_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, item] = args else {
        return None;
    };
    weakset_take(recv, item)?;
    Some(Ok(Object::None))
}

/// `weakset.remove(item)` of an item the set holds (a missing one's
/// `KeyError`, which names a new reference, is the Python method's).
fn weakset_remove_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, item] = args else {
        return None;
    };
    weakset_take(recv, item)?.then_some(Ok(Object::None))
}

/// `weakset.add(item)`: nothing to do for an item already present (the
/// Python method's new reference would compare equal and be dropped); a
/// new one's reference, `ref(item, self._remove)` ([`new_member_ref`]),
/// joins the set.
fn weakset_add_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, item] = args else {
        return None;
    };
    let (Object::Set(s), hash) = weak_table_parts(recv, item)? else {
        return None;
    };
    let present = s
        .try_borrow()
        .ok()?
        .get_full(&ReferentProbe { key: item, hash })
        .is_some();
    if !present {
        let Object::Instance(inst) = recv else {
            return None;
        };
        let r = new_member_ref(item, &own_attr(inst, "_remove")?, hash)?;
        s.try_borrow_mut()
            .ok()?
            .insert_unique_hashed(hash, DictKey(r));
    }
    Some(Ok(Object::None))
}

/// `a == b` of two plain `weakref.ref`s (neither a subclass's instance)
/// where it settles without running code, as `ref_type_eq` would decide
/// it: two live references are equal as their referents are, here only
/// referents that compare natively (no `__eq__` of their own); a dead one
/// equals only itself. `None` for anything else (a `WeakSet`'s probe and
/// members compare here, where a full `==` cost 4,800 instructions).
pub(crate) fn plain_refs_eq(a: &Object, b: &Object) -> Option<bool> {
    let (Object::Instance(x), Object::Instance(y)) = (a, b) else {
        return None;
    };
    let ref_addr = REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if std::ptr::from_ref(x.cls_raw()) as usize != ref_addr
        || std::ptr::from_ref(y.cls_raw()) as usize != ref_addr
    {
        return None;
    }
    match (wrapper_referent(a)?, wrapper_referent(b)?) {
        // (A referent's own `__eq__` runs even against itself, as
        // CPython's `weakref_richcompare` calls it: the full comparison's.)
        (Some(p), Some(q)) => {
            if crate::object::key_needs_interp_eq(&p) || crate::object::key_needs_interp_eq(&q) {
                return None;
            }
            Some(p.is_same(&q) || p.eq_value(&q))
        }
        _ => Some(a.is_same(b)),
    }
}

fn wrapper_referent(obj: &Object) -> Option<Option<Object>> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    instance_referent(inst)
}

fn instance_referent(inst: &PyInstance) -> Option<Option<Object>> {
    let getter = reg::wrapper_value(inst, WrapperKey::Get);
    match getter {
        Some(Object::Builtin(b)) => {
            let t = (b.call)(&[]).ok()?;
            Some(if matches!(t, Object::None) {
                None
            } else {
                Some(t)
            })
        }
        _ => None,
    }
}

/// Native `weakref.__hash__` for the `DictKey` hot path: a `ref`'s hash
/// is its referent's hash, computed once and memoised on the ref
/// (CPython's `weakref_hash`, which caches `wr_hash`). Computing it here
/// — directly, via the same `py_hash_value`/identity reduction the
/// `hash()` builtin uses — avoids a reentrant `__hash__` *dispatch* per
/// hash-table probe, which is otherwise catastrophic for large
/// `WeakKeyDictionary`/`WeakValueDictionary` workloads keyed by `ref`s
/// (`test_weakref` `test_threaded_weak_key_dict_copy`'s 70k entries).
/// Returns `None` when `obj` isn't a `ref`, or its referent is already
/// gone and no hash was ever cached (the caller then falls back to the
/// ref's identity bucket — a dead, never-hashed ref matches nothing).
pub(crate) fn weakref_native_hash(obj: &Object) -> Option<i64> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    if !Rc::ptr_eq(&inst.cls(), &ref_type()) {
        return None;
    }
    if let Some(h) = inst.hash_cache.get() {
        return Some(h);
    }
    let target = wrapper_referent(obj).flatten()?;
    let h = crate::object::py_hash_value(&target)
        .unwrap_or_else(|| crate::object::identity_hash(&target));
    inst.hash_cache.store(h);
    Some(h)
}

/// Type-level `weakref.__eq__` — CPython's `weakref_richcompare`:
/// while both referents are alive compare them with `==`; once either
/// side is dead, fall back to identity of the *refs* themselves. A
/// non-weakref operand declines with `NotImplemented`.
fn ref_type_eq(args: &[Object]) -> Result<Object, RuntimeError> {
    ref_type_compare(args, crate::CompareKind::Eq)
}

/// [`ref_type_eq`] for `!=`.
fn ref_type_ne(args: &[Object]) -> Result<Object, RuntimeError> {
    ref_type_compare(args, crate::CompareKind::NotEq)
}

fn ref_type_compare(args: &[Object], op: crate::CompareKind) -> Result<Object, RuntimeError> {
    let equal = matches!(op, crate::CompareKind::Eq);
    let me = args.first().ok_or_else(|| {
        let name = if equal { "__eq__" } else { "__ne__" };
        type_error(format!("{name}() missing self"))
    })?;
    let other = args.get(1).cloned().unwrap_or(Object::None);
    let (Some(a), Some(b)) = (wrapper_referent(me), wrapper_referent(&other)) else {
        return Ok(crate::vm_singletons::not_implemented());
    };
    if let (Some(ta), Some(tb)) = (a, b) {
        if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: published by an enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            let globals = interp.builtins_dict();
            // (The referents' own answer, whatever it is, or its error.)
            return interp.rich_compare_obj(&ta, &tb, op, &globals);
        }
        return Ok(Object::Bool(ta.is_same(&tb) == equal));
    }
    Ok(Object::Bool(me.is_same(&other) == equal))
}

/// The referents of two plain `weakref.ref`s, both alive: what comparing
/// the references compares.
#[inline]
pub(crate) fn plain_referents(a: &PyInstance, b: &PyInstance) -> Option<(Object, Object)> {
    let addr = REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if std::ptr::from_ref(a.cls_raw()) as usize != addr
        || std::ptr::from_ref(b.cls_raw()) as usize != addr
    {
        return None;
    }
    Some((instance_referent(a)??, instance_referent(b)??))
}

/// Type-level `weakref.__hash__` — hash of the referent, cached on
/// first use; once the referent is gone an uncached hash raises
/// `TypeError` exactly as CPython's `weakref_hash` does.
fn ref_type_hash(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = args
        .first()
        .ok_or_else(|| type_error("__hash__() missing self"))?;
    let Object::Instance(inst) = me else {
        return Err(type_error(
            "descriptor '__hash__' requires a 'weakref' object",
        ));
    };
    // Consult the *same* memo the `DictKey` fast path uses
    // (`weakref_native_hash`, which caches the referent hash in
    // `inst.hash_cache`). This is what keeps a ref hashable across OS
    // threads: `ref_type()` is thread-local, so a ref minted on one thread
    // fails the native path's `Rc::ptr_eq(cls, ref_type())` identity check
    // on another and falls through to this method. Without sharing the
    // `Cell` here it would re-hash a now-dead referent and spuriously raise
    // "weak object has gone away" — exactly `WeakSet._remove`'s
    // `data.discard(ref)` firing on the executor / manager thread during
    // `ProcessPoolExecutor`/`Manager` teardown.
    if let Some(h) = inst.hash_cache.get() {
        return Ok(Object::Int(h));
    }
    let target = wrapper_referent(me)
        .flatten()
        .ok_or_else(|| type_error("weak object has gone away"))?;
    let h = if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        let globals = interp.builtins_dict();
        interp.do_hash_call(&target, &globals)?
    } else {
        crate::builtins::hash_object(&target)?
    };
    // Memoise in the native `Cell` (shared with `weakref_native_hash`) so
    // every later probe — on any thread, via either hash path — agrees on
    // the bucket and a dead ref stays discardable.
    if let Some(hv) = h.as_i64() {
        inst.hash_cache.store(hv);
    }
    Ok(h)
}

/// CPython's `%T` formatter (`PyType_GetFullyQualifiedName`):
/// `module.qualname`, with a `builtins`/`__main__` prefix omitted.
fn fq_type_name(target: &Object) -> String {
    if let Object::Instance(i) = target {
        let cls = i.cls();
        let qual = cls
            .qualname
            .borrow()
            .clone()
            .unwrap_or_else(|| cls.name.clone());
        let module = match cls
            .dict
            .borrow()
            .get(&DictKey(Object::from_static("__module__")))
        {
            Some(Object::Str(s)) => s.to_string(),
            _ => String::new(),
        };
        if module.is_empty() || module == "builtins" || module == "__main__" {
            qual
        } else {
            format!("{module}.{qual}")
        }
    } else {
        target.type_name_owned()
    }
}

/// The referent's `__name__` for `weakref.__repr__`'s optional
/// `(name)` suffix. CPython performs a *type-restricted* lookup
/// (`_PyObject_LookupSpecial`), so an instance `__getattr__` is never
/// consulted and can't blow up the repr (gh-99184: a dict subclass
/// whose `__getattr__` raises `KeyError` for `__name__`).
fn referent_display_name(target: &Object) -> Option<String> {
    match target {
        Object::Type(t) => Some(t.name.clone()),
        Object::Function(f) => Some(f.name.to_string()),
        Object::Module(m) => Some(m.name.clone()),
        Object::Instance(i) => match i.cls().lookup("__name__")? {
            Object::Str(s) => Some(s.to_string()),
            Object::Property(p) => {
                let fget = p.fget.borrow().clone();
                let ptr = crate::vm_singletons::current_interpreter_ptr()?;
                // SAFETY: published by an enclosing VM frame on this thread.
                let interp = unsafe { &mut *ptr };
                match interp.call_object(fget, &[target.clone()], &[]).ok()? {
                    Object::Str(s) => Some(s.to_string()),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// Type-level `weakref.__repr__` — CPython's `weakref_repr`:
/// `<weakref at 0x…; to 'T' at 0x… (name)>` while alive,
/// `<weakref at 0x…; dead>` afterwards.
fn ref_type_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = args
        .first()
        .ok_or_else(|| type_error("__repr__() missing self"))?;
    let self_addr = id_of(me);
    let txt = match wrapper_referent(me) {
        Some(Some(target)) => {
            let tn = fq_type_name(&target);
            let taddr = id_of(&target);
            match referent_display_name(&target) {
                Some(n) => {
                    format!("<weakref at 0x{self_addr:x}; to '{tn}' at 0x{taddr:x} ({n})>")
                }
                None => format!("<weakref at 0x{self_addr:x}; to '{tn}' at 0x{taddr:x}>"),
            }
        }
        _ => format!("<weakref at 0x{self_addr:x}; dead>"),
    };
    Ok(Object::from_str(txt))
}

/// Getter behind the read-only `__callback__` property: the live
/// callback before the referent dies, `None` once it has fired (the
/// clear path nulls the backing field). The property (a data
/// descriptor with no setter) is what makes
/// `ref.__callback__ = …` raise `AttributeError`
/// (test_set_callback_attribute).
fn ref_callback_get(args: &[Object]) -> Result<Object, RuntimeError> {
    if let Some(Object::Instance(inst)) = args.first() {
        if let Some(v) = reg::wrapper_value(inst, WrapperKey::Callback) {
            return Ok(v);
        }
    }
    Ok(Object::None)
}

fn ref_type() -> Rc<TypeObject> {
    REF_TYPE.with(|cell| shared_type(0, cell, build_ref_type))
}

fn build_ref_type() -> Rc<TypeObject> {
    {
        let mut type_dict = DictData::default();
        let call = m("__call__", ref_type_call);
        // `r()` runs no Python code (the referent, or `None` once it
        // died): a leaf half, so call sites take the leaf lanes.
        if let Object::Builtin(b) = &call {
            crate::leaf_builtins::register_fast(b, ref_call_fast);
        }
        type_dict.insert(DictKey(Object::from_static("__call__")), call);
        type_dict.insert(
            DictKey(Object::from_static("__eq__")),
            m("__eq__", ref_type_eq),
        );
        type_dict.insert(
            DictKey(Object::from_static("__ne__")),
            m("__ne__", ref_type_ne),
        );
        type_dict.insert(
            DictKey(Object::from_static("__hash__")),
            m("__hash__", ref_type_hash),
        );
        type_dict.insert(
            DictKey(Object::from_static("__repr__")),
            m("__repr__", ref_type_repr),
        );
        // Read-only data descriptor: shadows the per-instance dict entry
        // (which backs it) and rejects assignment
        // (test_set_callback_attribute).
        type_dict.insert(
            DictKey(Object::from_static("__callback__")),
            Object::Property(Rc::new(crate::object::PyProperty::new(
                m("__callback__", ref_callback_get),
                Object::None,
                Object::None,
                Object::None,
            ))),
        );
        type_dict.insert(
            DictKey(Object::from_static("__module__")),
            Object::from_static("weakref"),
        );
        // Real `__new__`/`__init__` entries so *subclasses* construct
        // through the weakref machinery (CPython's `weakref___new__` /
        // `weakref___init__`): `class WeakMethod(ref)` and test_weakref's
        // `MyRef` call `ref.__new__(cls, ob, callback)` and expect an
        // instance of `cls` wired to a live slot. The base type's own
        // call path stays on the VM's `construct_ref` special-case.
        let new = Rc::new(BuiltinFn {
            name: "weakref.__new__",
            binds_instance: false,
            call: Box::new(|args| ref_subclass_new(args, &[])),
            call_kw: Some(Box::new(ref_subclass_new)),
        });
        // (It runs no Python code: `KeyedRef.__new__`'s `ref.__new__(type,
        // ob, callback)`, one for every `WeakValueDictionary` entry, is
        // called in place.)
        crate::leaf_builtins::register(&new);
        type_dict.insert(
            DictKey(Object::from_static("__new__")),
            Object::StaticMethod(crate::object::MethodWrapper::new(Object::Builtin(new))),
        );
        let init = Rc::new(BuiltinFn {
            name: "__init__",
            binds_instance: true,
            call: Box::new(|args| ref_init(args, &[])),
            call_kw: Some(Box::new(ref_init)),
        });
        // (A subclass's `super().__init__(ob, callback)`, as `KeyedRef`
        // makes for every `WeakValueDictionary` entry, checks its count.)
        crate::leaf_builtins::register_fast(&init, |args| {
            (2..=3).contains(&args.len()).then_some(Ok(Object::None))
        });
        type_dict.insert(
            DictKey(Object::from_static("__init__")),
            Object::Builtin(init),
        );
        // CPython 3.13's `tp_name` is `"weakref.ReferenceType"`, so
        // `weakref.ref.__name__ == 'ReferenceType'` and
        // `__module__ == 'weakref'` (test_weakref's ModuleTestCase).
        let t = TypeObject::new_with_flags(
            "ReferenceType",
            vec![crate::builtin_types::builtin_types().object_.clone()],
            type_dict,
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .expect("ref type");
        // (The first class published is the process's: see `shared_type`.
        // A losing build is dropped unused, its address never stored.)
        let mut shared = SHARED_TYPES.lock();
        if let Some(t) = &shared[0] {
            return t.clone();
        }
        REF_TYPE_ADDR.store(
            Rc::as_ptr(&t) as usize,
            std::sync::atomic::Ordering::Relaxed,
        );
        t.pure_new.set(Some(crate::seqiter::builtin_ctor_arms));
        shared[0] = Some(t.clone());
        t
    }
}

/// Whether `cls` is this thread's `weakref.ref` type itself.
#[inline]
pub(crate) fn is_ref_type(cls: &Rc<TypeObject>) -> bool {
    REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed) == Rc::as_ptr(cls) as usize
}

/// [`is_ref_type`] of a class read in place.
#[inline]
pub(crate) fn is_ref_type_raw(cls: &TypeObject) -> bool {
    REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed) == std::ptr::from_ref(cls) as usize
}

/// The hash of `inst`, a plain `weakref.ref` (not a subclass's instance),
/// once its first `hash()` remembered it (see [`ref_type_hash`]): `None`
/// before that, or for anything else.
#[inline]
pub(crate) fn ref_cached_hash(inst: &PyInstance) -> Option<i64> {
    if REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed)
        != std::ptr::from_ref(inst.cls_raw()) as usize
    {
        return None;
    }
    inst.hash_cache.get()
}

/// [`ref_cached_hash`] of a plain `weakref.ref` without a callback, which
/// owns nothing a release could finalize: a key item the native caches
/// and probes take (`inspect._shadowed_dict`'s `lru_cache` key), equal
/// there only to itself (two distinct references to one referent are the
/// full comparison's to settle).
#[inline]
pub(crate) fn plain_ref_key_hash(inst: &PyInstance) -> Option<i64> {
    let h = ref_cached_hash(inst)?;
    let lacks = reg::fixed_wrapper_lacks_callback(inst).unwrap_or_else(|| {
        matches!(
            reg::wrapper_value(inst, WrapperKey::Callback),
            None | Some(Object::None)
        )
    });
    lacks.then_some(h)
}

/// The hash of a plain `weakref.ref`, remembered or taken now from a live
/// referent hashed by identity (nothing runs): `None` for a referent whose
/// class hashes otherwise, or a dead one never hashed.
pub(crate) fn ref_key_hash(inst: &Rc<PyInstance>) -> Option<i64> {
    if REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed)
        != std::ptr::from_ref(inst.cls_raw()) as usize
    {
        return None;
    }
    if let Some(h) = inst.hash_cache.get() {
        return Some(h);
    }
    let target = wrapper_referent(&Object::Instance(inst.clone())).flatten()?;
    let Object::Instance(t) = &target else {
        return None;
    };
    if !crate::object::identity_instance(t) {
        return None;
    }
    let h = crate::object::identity_hash(&target);
    inst.hash_cache.store(h);
    Some(h)
}

/// `a == b` of two plain `weakref.ref`s when nothing runs to decide it: the
/// same reference, two references to one object, or two whose live
/// referents compare by identity (a dead one equals only itself). `None`
/// for referents whose class compares otherwise, or anything else.
pub(crate) fn ref_keys_eq(a: &Rc<PyInstance>, b: &Rc<PyInstance>) -> Option<bool> {
    if Rc::ptr_eq(a, b) {
        return Some(true);
    }
    let addr = REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if std::ptr::from_ref(a.cls_raw()) as usize != addr
        || std::ptr::from_ref(b.cls_raw()) as usize != addr
    {
        return None;
    }
    let of = |i: &Rc<PyInstance>| wrapper_referent(&Object::Instance(i.clone()));
    match (of(a)?, of(b)?) {
        (Some(x), Some(y)) => match (&x, &y) {
            (Object::Instance(p), Object::Instance(q))
                if crate::object::identity_instance(p) && crate::object::identity_instance(q) =>
            {
                Some(Rc::ptr_eq(p, q))
            }
            _ => None,
        },
        _ => Some(false),
    }
}

/// `weakref.ref(target)` with no callback, for a type call that runs no
/// code (see `seqiter::builtin_ctor_pure`): `None` for a target that
/// can't be weakly referenced (the full call raises).
pub(crate) fn ref_pure(target: &Object, callback: Option<&Object>) -> Option<Object> {
    let callback = extract_callback(callback);
    // (A target with a plain ref already supports one: that ref, ahead of
    // the class's check.)
    if callback.is_none() {
        if let Some(cached) = find_cached_wrapper(id_of(target), kind::REF) {
            return Some(cached);
        }
    }
    if !supports_weakref(target) {
        return None;
    }
    Some(make_ref_object(target.clone(), callback, kind::REF))
}

/// If `obj` is a weakproxy (either flavour), dereference it: CPython's
/// proxy forwards `tp_getattro` wholesale, so attribute reads such as
/// `proxy.__class__` must report the *referent*, never the proxy type.
/// `Some(Err(..))` is a dead referent (ReferenceError).
pub fn proxy_referent(obj: &Object) -> Option<Result<Object, RuntimeError>> {
    if let Object::Instance(inst) = obj {
        let cls = inst.cls();
        if Rc::ptr_eq(&cls, &proxy_type()) || Rc::ptr_eq(&cls, &callable_proxy_type()) {
            return Some(proxy_target(obj));
        }
    }
    None
}

/// The live referent of `obj`, a weak proxy: `None` of anything else, and
/// of a dead one, whose use raises. Runs no Python code.
#[inline]
pub(crate) fn live_proxy_target(obj: &Object) -> Option<Object> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    if !inst.cls_raw().weak_proxy.get() {
        return None;
    }
    live_target_of(inst)
}

/// [`live_proxy_target`] of a proxy's instance.
#[inline(never)]
fn live_target_of(inst: &crate::types::PyInstance) -> Option<Object> {
    let d = inst.dict_cell().borrow();
    // (A proxy's dictionary is made with its `__call__` first.)
    match reg::dict_entry(&d, WrapperKey::Get, 1) {
        Some(Object::Builtin(b)) => (b.call)(&[]).ok().filter(|t| !matches!(t, Object::None)),
        _ => None,
    }
}

/// Dereference a proxy instance, raising `ReferenceError` once the
/// referent has been collected — CPython's `proxy_checkref`.
fn proxy_target(me: &Object) -> Result<Object, RuntimeError> {
    if let Object::Instance(inst) = me {
        let getter = inst
            .dict_cell()
            .borrow()
            .get(&WrapperKey::Get.owned())
            .cloned();
        if let Some(Object::Builtin(b)) = getter {
            let t = (b.call)(&[])?;
            if !matches!(t, Object::None) {
                return Ok(t);
            }
            let bt = crate::builtin_types::builtin_types();
            let inst = crate::builtin_types::make_exception_with_class(
                bt.reference_error.clone(),
                "weakly-referenced object no longer exists",
            );
            return Err(RuntimeError::PyException(crate::error::PyException::new(
                inst,
            )));
        }
    }
    Err(type_error("expected a weak proxy"))
}

/// Forward an operation to the referent by calling the named builtin
/// (`iter`, `next`, `len`, …) on it through the live interpreter.
fn proxy_forward_via_builtin(
    builtin: &'static str,
    target: &Object,
) -> Result<Object, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("no running interpreter"))?;
    // SAFETY: published by an enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    let globals = interp.builtins_dict();
    let f = globals
        .borrow()
        .get(&DictKey(Object::from_static(builtin)))
        .cloned()
        .ok_or_else(|| type_error(format!("builtin {builtin} unavailable")))?;
    interp.call_object_with_globals(&f, std::slice::from_ref(target), &[], &globals)
}

/// The shared forwarding dunders for both proxy flavours.
fn install_proxy_forwarding(td: &mut DictData) {
    fn fwd_getattr(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        let name = match args.get(1) {
            Some(Object::Str(s)) => s.to_string(),
            _ => return Err(type_error("attribute name must be string")),
        };
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        interp.load_attr_public(&target, &name)
    }
    fn fwd_iter(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        proxy_forward_via_builtin("iter", &target)
    }
    fn fwd_next(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        // CPython's `proxy_iternext` checks `PyIter_Check` on the referent
        // first and raises its own message (test_proxy_bad_next).
        let is_iterator = match &target {
            Object::Iter(_) | Object::Generator(_) | Object::LazyIter(_) => true,
            Object::Instance(inst) => inst.cls().lookup("__next__").is_some(),
            _ => false,
        };
        if !is_iterator {
            return Err(type_error("Weakref proxy referenced a non-iterator"));
        }
        proxy_forward_via_builtin("next", &target)
    }
    fn fwd_len(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        proxy_forward_via_builtin("len", &target)
    }
    fn fwd_str(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        proxy_forward_via_builtin("str", &target)
    }
    fn fwd_setattr(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        let name = match args.get(1) {
            Some(Object::Str(s)) => s.to_string(),
            _ => return Err(type_error("attribute name must be string")),
        };
        let value = args
            .get(2)
            .cloned()
            .ok_or_else(|| type_error("__setattr__ expected 2 arguments"))?;
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        interp.store_attr_public(&target, &name, value)?;
        Ok(Object::None)
    }
    fn fwd_delattr(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        let name = match args.get(1) {
            Some(Object::Str(s)) => s.to_string(),
            _ => return Err(type_error("attribute name must be string")),
        };
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        interp.delete_attr_public(&target, &name)?;
        Ok(Object::None)
    }
    fn fwd_dir(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        proxy_forward_via_builtin("dir", &target)
    }
    fn fwd_reversed(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        proxy_forward_via_builtin("reversed", &target)
    }
    // CPython's `proxy_bool` runs the full `PyObject_IsTrue` protocol on
    // the referent (`__bool__`, then `__len__`, then default-true), so
    // forward through the `bool` builtin rather than a bare dunder.
    fn fwd_bool(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        proxy_forward_via_builtin("bool", &target)
    }
    // CPython's `proxy_contains` is `PySequence_Contains(referent, v)` —
    // the *full* membership protocol, including the fall-back to
    // `__iter__` when the referent has no `__contains__`
    // (test_proxy_iter's `"blech" in p` where the referent only
    // defines `__iter__`).
    fn fwd_contains(args: &[Object]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        let item = args
            .get(1)
            .cloned()
            .ok_or_else(|| type_error("__contains__ expected 1 argument"))?;
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        Ok(Object::Bool(interp.py_contains(&target, &item)?))
    }
    for (name, f) in [
        (
            "__getattribute__",
            fwd_getattr as fn(&[Object]) -> Result<Object, RuntimeError>,
        ),
        ("__setattr__", fwd_setattr),
        ("__delattr__", fwd_delattr),
        ("__iter__", fwd_iter),
        ("__next__", fwd_next),
        ("__len__", fwd_len),
        ("__str__", fwd_str),
        ("__dir__", fwd_dir),
        ("__reversed__", fwd_reversed),
        ("__bool__", fwd_bool),
        ("__contains__", fwd_contains),
    ] {
        td.insert(DictKey(Object::from_static(name)), m(name, f));
    }
    // Proxies are unhashable in CPython (`tp_hash = PyObject_HashNotImplemented`):
    // `hash(proxy(o))` raises TypeError (test_proxy_hash). `__hash__ = None`
    // in the type dict is the Python-level spelling of that slot.
    td.insert(DictKey(Object::from_static("__hash__")), Object::None);

    // CPython's proxy fills in the *entire* number/sequence/mapping slot
    // tables with unwrapping forwarders (`WRAP_BINARY(proxy_add,
    // PyNumber_Add)` etc.), so `p + 1.0`, `p // 5`, `p @ m`, `p[1] = x`,
    // `del p[0]`, `operator.index(p)` … all operate on the referent
    // (test_proxy_div/matmul/index/deletion, test_newstyle_number_ops).
    // A binary forwarder that finds no such dunder on the referent
    // declines with `NotImplemented` so the interpreter's reflected /
    // fallback protocol proceeds exactly as if the referent itself were
    // the operand.
    for name in [
        "__add__",
        "__radd__",
        "__iadd__",
        "__sub__",
        "__rsub__",
        "__isub__",
        "__mul__",
        "__rmul__",
        "__imul__",
        "__matmul__",
        "__rmatmul__",
        "__imatmul__",
        "__truediv__",
        "__rtruediv__",
        "__itruediv__",
        "__floordiv__",
        "__rfloordiv__",
        "__ifloordiv__",
        "__mod__",
        "__rmod__",
        "__imod__",
        "__divmod__",
        "__rdivmod__",
        "__pow__",
        "__rpow__",
        "__ipow__",
        "__lshift__",
        "__rlshift__",
        "__ilshift__",
        "__rshift__",
        "__rrshift__",
        "__irshift__",
        "__and__",
        "__rand__",
        "__iand__",
        "__xor__",
        "__rxor__",
        "__ixor__",
        "__or__",
        "__ror__",
        "__ior__",
        "__eq__",
        "__ne__",
        "__lt__",
        "__le__",
        "__gt__",
        "__ge__",
    ] {
        td.insert(
            DictKey(Object::from_static(name)),
            make_proxy_forwarder(name, true),
        );
    }
    // Unary / conversion / container dunders: forwarded the same way but
    // errors propagate (there is no reflected protocol to fall back to).
    for name in [
        "__neg__",
        "__pos__",
        "__abs__",
        "__invert__",
        "__int__",
        "__float__",
        "__index__",
        "__complex__",
        "__bytes__",
        "__getitem__",
        "__setitem__",
        "__delitem__",
    ] {
        td.insert(
            DictKey(Object::from_static(name)),
            make_proxy_forwarder(name, false),
        );
    }
}

/// A type-dict method that dereferences the proxy receiver and re-invokes
/// the named dunder on the referent, unwrapping any proxy among the
/// remaining operands (CPython's `proxy_add`/`proxy_getitem`/… wrappers).
/// With `decline_missing`, a referent without the dunder yields
/// `NotImplemented` instead of an error so binary-operator dispatch can
/// continue with the reflected operand.
fn make_proxy_forwarder(name: &'static str, decline_missing: bool) -> Object {
    let body = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        let func = match interp.load_attr_public(&target, name) {
            Ok(f) => f,
            Err(e) => {
                if decline_missing {
                    return Ok(crate::vm_singletons::not_implemented());
                }
                return Err(e);
            }
        };
        let rest: Vec<Object> = args[1..]
            .iter()
            .map(|a| match proxy_referent(a) {
                Some(Ok(t)) => t,
                _ => a.clone(),
            })
            .collect();
        interp.call_object(func, &rest, &[])
    };
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(body),
        call_kw: None,
    }))
}

/// `__call__` for `CallableProxyType`: dereference and call the referent
/// with the original positional and keyword arguments
/// (test_callable_proxy's `ref1('twinkies!')` / `ref1(x='Splat.')`).
fn install_callable_proxy_call(td: &mut DictData) {
    fn call_fwd(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        let target = proxy_target(args.first().ok_or_else(|| type_error("missing self"))?)?;
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        let rest: Vec<Object> = args[1..]
            .iter()
            .map(|a| match proxy_referent(a) {
                Some(Ok(t)) => t,
                _ => a.clone(),
            })
            .collect();
        interp.call_object(target, &rest, kwargs)
    }
    td.insert(
        DictKey(Object::from_static("__call__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__call__",
            binds_instance: true,
            call: Box::new(|args| call_fwd(args, &[])),
            call_kw: Some(Box::new(call_fwd)),
        })),
    );
}

/// A proxy's own `__repr__` (CPython's `proxy_repr`): it names the referent
/// and forwards nothing.
fn install_proxy_repr(td: &mut DictData) {
    fn proxy_repr(args: &[Object]) -> Result<Object, RuntimeError> {
        let me = args
            .first()
            .ok_or_else(|| type_error("__repr__() missing self"))?;
        let at = id_of(me);
        Ok(Object::from_str(match proxy_target(me) {
            Ok(t) => format!(
                "<weakproxy at 0x{at:x}; to '{}' at 0x{:x}>",
                crate::builtins::class_of(&t).name,
                id_of(&t)
            ),
            Err(_) => format!("<weakproxy at 0x{at:x}; dead>"),
        }))
    }
    td.insert(
        DictKey(Object::from_static("__repr__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__repr__",
            binds_instance: true,
            call: Box::new(proxy_repr),
            call_kw: None,
        })),
    );
}

fn proxy_type() -> Rc<TypeObject> {
    PROXY_TYPE.with(|cell| shared_type(1, cell, build_proxy_type))
}

fn build_proxy_type() -> Rc<TypeObject> {
    {
        let mut td = DictData::default();
        install_proxy_forwarding(&mut td);
        install_proxy_repr(&mut td);
        td.insert(
            DictKey(Object::from_static("__module__")),
            Object::from_static("weakref"),
        );
        let ty = TypeObject::new_with_flags(
            "ProxyType",
            vec![crate::builtin_types::builtin_types().object_.clone()],
            td,
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .expect("proxy type");
        TypeObject::mark_weak_proxy(ty)
    }
}

fn callable_proxy_type() -> Rc<TypeObject> {
    CALLABLE_PROXY_TYPE.with(|cell| shared_type(2, cell, build_callable_proxy_type))
}

fn build_callable_proxy_type() -> Rc<TypeObject> {
    {
        let mut td = DictData::default();
        install_proxy_forwarding(&mut td);
        install_proxy_repr(&mut td);
        install_callable_proxy_call(&mut td);
        td.insert(
            DictKey(Object::from_static("__module__")),
            Object::from_static("weakref"),
        );
        let ty = TypeObject::new_with_flags(
            "CallableProxyType",
            vec![crate::builtin_types::builtin_types().object_.clone()],
            td,
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .expect("callable proxy type");
        TypeObject::mark_weak_proxy(ty)
    }
}

fn extract_callback(arg: Option<&Object>) -> Option<Object> {
    match arg {
        None | Some(Object::None) => None,
        Some(o) => Some(o.clone()),
    }
}

/// `_weakref.ref(obj, callback=None)` — returns a fresh
/// weakref. Internally the slot is registered with the
/// per-thread weakref registry; the slot is cleared when the
/// cycle GC reclaims the referent.
fn new_ref(args: &[Object]) -> Result<Object, RuntimeError> {
    let target = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("ref() requires at least 1 argument"))?;
    if !supports_weakref(&target) {
        return Err(type_error(format!(
            "cannot create weak reference to '{}' object",
            target.type_name_owned()
        )));
    }
    let callback = extract_callback(args.get(1));
    if callback.is_none() {
        // Reuse the cached callback-less basic ref (CPython's
        // `weakref.ref(o) is weakref.ref(o)` — test_ref_reuse).
        if let Some(cached) = find_cached_wrapper(id_of(&target), kind::REF) {
            return Ok(cached);
        }
    }
    Ok(make_ref_object(target, callback, kind::REF))
}

/// `weakref.__new__(cls, ob, callback=None)` — the subclass allocation
/// path (CPython's `weakref___new__`): validate the target, then mint a
/// fully-wired ref whose class is `cls`, so `WeakMethod`/user subclasses
/// get live slots plus their own MRO.
fn ref_subclass_new(args: &[Object], _kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    // CPython's `weakref___new__` unpacks positionals only
    // (`PyArg_UnpackTuple`) and silently ignores keywords — a subclass
    // like test_weakref's `MyRef(o, value=24)` passes its kwargs on to
    // its own `__init__`; the base `__init__` rejects them instead.
    let cls = match args.first() {
        Some(Object::Type(t)) => t.clone(),
        _ => return Err(type_error("weakref.__new__(): not a type")),
    };
    if args.len() < 2 {
        return Err(type_error("__new__ expected at least 1 argument, got 0"));
    }
    if args.len() > 3 {
        return Err(type_error(format!(
            "__new__ expected at most 2 arguments, got {}",
            args.len() - 1
        )));
    }
    let target = args[1].clone();
    if !supports_weakref(&target) {
        return Err(type_error(format!(
            "cannot create weak reference to '{}' object",
            target.type_name_owned()
        )));
    }
    let callback = extract_callback(args.get(2));
    Ok(make_ref_object_with_class(
        target,
        callback,
        kind::REF,
        Some(cls),
    ))
}

/// `weakref.__init__(self, ob, callback=None)` — accepts the
/// constructor arguments and does nothing (allocation already wired the
/// slot), exactly like CPython's `weakref___init__`. Present so a
/// subclass `__init__` can chain `super().__init__(ob, callback)`
/// without hitting `object.__init__`'s arity error.
fn ref_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    if !kwargs.is_empty() {
        return Err(type_error("ref() takes no keyword arguments"));
    }
    // (self, ob[, callback])
    if args.len() < 2 || args.len() > 3 {
        return Err(type_error(format!(
            "__init__ expected at most 2 arguments, got {}",
            args.len().saturating_sub(1)
        )));
    }
    Ok(Object::None)
}

/// Entry point for `weakref.ref(target, callback=None)` when invoked by
/// calling the `ReferenceType` type object (the only spelling CPython
/// has). Wired from the VM's `instantiate` builtin-type dispatch.
pub(crate) fn construct_ref(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    if !kwargs.is_empty() {
        return Err(type_error("ref() takes no keyword arguments"));
    }
    if args.len() > 2 {
        return Err(type_error(format!(
            "__new__ expected at most 2 arguments, got {}",
            args.len()
        )));
    }
    new_ref(args)
}

/// The live cached wrapper for `(target, kind)` when one exists —
/// CPython reuses a referent's callback-less basic ref and proxy
/// (`get_basic_refs` + the `new == NULL` reuse branch), so
/// `weakref.ref(o) is weakref.ref(o)` and `proxy(o) is proxy(o)` hold
/// (test_ref_reuse / test_proxy_reuse). Only exact native-type wrappers
/// are shared; subclass instances never are.
fn find_cached_wrapper(target_id: ObjectId, kind_tag: u8) -> Option<Object> {
    // (The kind's class by its address, read once: a plain ref's from
    // `REF_TYPE_ADDR`, which a wrapper's existence implies is set.)
    let base = match kind_tag {
        kind::PROXY => Rc::as_ptr(&proxy_type()) as usize,
        kind::CALLABLE_PROXY => Rc::as_ptr(&callable_proxy_type()) as usize,
        _ => REF_TYPE_ADDR.load(std::sync::atomic::Ordering::Relaxed),
    };
    let slot = reg::shared_for(target_id, kind_tag)?;
    if slot.is_dead() {
        return None;
    }
    let inst = slot.py_ref.borrow().as_ref().and_then(|w| w.upgrade())?;
    (std::ptr::from_ref(inst.cls_raw()) as usize == base).then_some(Object::Instance(inst))
}

/// `_weakref.proxy(obj, callback=None)` — returns a delegating
/// proxy. If `obj` is callable, the proxy is a
/// `CallableProxyType`; otherwise a plain `ProxyType`.
fn new_proxy(args: &[Object]) -> Result<Object, RuntimeError> {
    let target = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("proxy() requires at least 1 argument"))?;
    if !supports_weakref(&target) {
        return Err(type_error(format!(
            "cannot create weak reference to '{}' object",
            target.type_name_owned()
        )));
    }
    let callback = extract_callback(args.get(1));
    // CPython's `PyCallable_Check` (tp_call): instances count when their
    // class MRO exposes `__call__` (test_callable_proxy wraps a plain
    // class with a `__call__` method).
    let is_callable = match &target {
        Object::Function(_)
        | Object::Builtin(_)
        | Object::BoundMethod(_)
        | Object::Type(_)
        | Object::StaticMethod(_) => true,
        Object::Instance(inst) => inst.cls().lookup("__call__").is_some(),
        _ => false,
    };
    let k = if is_callable {
        kind::CALLABLE_PROXY
    } else {
        kind::PROXY
    };
    if callback.is_none() {
        if let Some(cached) = find_cached_wrapper(id_of(&target), k) {
            return Ok(cached);
        }
    }
    Ok(make_ref_object(target, callback, k))
}

/// How many weak references the process has made (see [`weakref_epoch`]).
/// One count for every thread: a plain load where a thread-local costs a
/// runtime call on some platforms (macOS), and another thread's weak
/// reference only makes a comparison here see a move it needn't have.
static WEAKREF_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A count of the weak references made, which moves with each one:
/// compiled code that keeps objects alive past their last use (tier 2's
/// pins) leaves for the interpreter after a call that made one, so the
/// referent dies when CPython's would.
#[inline]
pub(crate) fn weakref_epoch() -> u64 {
    WEAKREF_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

fn make_ref_object(target: Object, callback: Option<Object>, kind_tag: u8) -> Object {
    make_ref_object_with_class(target, callback, kind_tag, None)
}

/// [`make_ref_object`] with an explicit instance class — the
/// `ref.__new__(cls, ...)` path, where `cls` is a user subclass
/// (`weakref.WeakMethod`, test_weakref's `MyRef`). `None` selects the
/// kind's own native type.
fn make_ref_object_with_class(
    target: Object,
    callback: Option<Object>,
    kind_tag: u8,
    class_override: Option<Rc<TypeObject>>,
) -> Object {
    // (A plain read and write, no locked add: two threads' racing bumps
    // still move the count, which is all a comparison asks.)
    WEAKREF_EPOCH.store(
        weakref_epoch().wrapping_add(1),
        std::sync::atomic::Ordering::Relaxed,
    );
    let target_id = id_of(&target);
    // A weakly referenced instance may die in a cycle, and only a
    // collection can find that, so a deferred instance is tracked from
    // here on.
    if let Object::Instance(inst) = &target {
        inst.ensure_gc_tracked();
    }
    let class = class_override.unwrap_or_else(|| match kind_tag {
        kind::PROXY => proxy_type(),
        kind::CALLABLE_PROXY => callable_proxy_type(),
        _ => ref_type(),
    });
    // Only exact refs keep native storage; foreign classes, proxies and
    // subclasses keep their dictionary representation. A subclass of `ref`
    // shares the class's `__call__` and `__repr__` too (they read the
    // stored getter, and both are looked up on the type), so its instances
    // skip two closures each (a `KeyedRef` per `WeakValueDictionary` item).
    let exact = kind_tag == kind::REF && is_ref_type(&class);
    let shared_methods = exact || (kind_tag == kind::REF && class.is_subclass_of(&ref_type()));
    let fixed_wrapper = exact && cfg!(target_pointer_width = "64");
    let mut slot = WeakRefSlot::new(target_id, target.clone(), callback.is_some(), kind_tag);
    slot.fixed_wrapper = fixed_wrapper;
    slot.shared = callback.is_none()
        && match kind_tag {
            kind::PROXY => Rc::ptr_eq(&class, &proxy_type()),
            kind::CALLABLE_PROXY => Rc::ptr_eq(&class, &callable_proxy_type()),
            _ => exact,
        };
    let slot = Arc::new(slot);
    register(slot.clone());

    // The getter owns the slot. Registry entries and the wrapper's
    // back-pointer are weak; callback ownership stays in traced storage.
    let slot_for_get = slot.clone();
    let get_target = move |_args: &[Object]| -> Result<Object, RuntimeError> {
        Ok(slot_for_get.upgrade().unwrap_or(Object::None))
    };

    let (dict, slots) = if fixed_wrapper {
        (
            crate::sync::LazyArc::new(),
            reg::fixed_wrapper_storage(
                b_dyn("__weakref_get__", get_target),
                callback.clone().unwrap_or(Object::None),
            ),
        )
    } else if shared_methods {
        // A subclass's ref (a `WeakValueDictionary`'s `KeyedRef`): its
        // three entries laid down in one piece.
        let mut values = [
            b_dyn("__weakref_get__", get_target),
            callback.clone().unwrap_or(Object::None),
            Object::Int(i64::from(kind_tag)),
        ]
        .into_iter();
        let map = crate::dictmap::DictMap::from_unique_hashed(3, |i| {
            let key = [WrapperKey::Get, WrapperKey::Callback, WrapperKey::Kind][i].owned();
            let hash = crate::object::dict_key_hash(&key.0);
            (hash, key, values.next().expect("three values"))
        });
        (
            Rc::new(RefCell::new(DictData::from(map))).into(),
            class.fresh_slots(),
        )
    } else {
        let dict = Rc::new(RefCell::new(DictData::default()));
        let mut d = dict.borrow_mut();
        if !shared_methods {
            let slot_for_call = slot.clone();
            d.insert(
                WrapperKey::Call.owned(),
                b_dyn("__call__", move |_args| {
                    Ok(slot_for_call.upgrade().unwrap_or(Object::None))
                }),
            );
        }
        d.insert(
            WrapperKey::Get.owned(),
            b_dyn("__weakref_get__", get_target),
        );
        if !shared_methods {
            let slot_for_repr = slot.clone();
            d.insert(
                WrapperKey::Repr.owned(),
                b_dyn("__repr__", move |_args| {
                    let txt = if slot_for_repr.is_dead() {
                        "<weakref at 0x0; dead>"
                    } else {
                        "<weakref at 0x0; live>"
                    };
                    Ok(Object::from_static(txt))
                }),
            );
        }
        if let Some(cb) = callback.clone() {
            d.insert(WrapperKey::Callback.owned(), cb);
        } else {
            d.insert(WrapperKey::Callback.owned(), Object::None);
        }
        d.insert(WrapperKey::Kind.owned(), Object::Int(i64::from(kind_tag)));
        drop(d);
        (dict.into(), crate::types::SlotStorage::default())
    };

    let inst = Rc::new(PyInstance {
        class: crate::sync::RefCell::new(class),
        dict: dict.into(),
        native: crate::sync::OnceBox::new(),
        inline_values: crate::sync::Cell::new(!fixed_wrapper),
        slots: crate::sync::RefCell::new(slots),
        hash_cache: crate::sync::CachedHash::new(None),
        finalize_ran: crate::sync::Cell::new(false),
        deferred: crate::sync::Cell::new(false),
        c_body: crate::types::CBody::default(),
        gc_slot: crate::gc_trace::GcSlot::new(),
    });
    // Back-pointer so `obj.__weakref__` / `getweakrefs(obj)` can return
    // this same wrapper object.
    *slot.py_ref.borrow_mut() = Some(Rc::downgrade(&inst));
    let wrapper = Object::Instance(inst);
    // CPython GC-tracks a weakref *with a callback* (`gc_track` in
    // `weakref___init__`): the wrapper's strong `wr_callback` edge (our
    // `__callback__` slot or dict entry) must be visible to the cycle collector
    // or a cycle routed through the callback — `c.wr = ref(d, c.cb)`
    // with `c ↔ d` — is never collected (test_callbacks_on_callback,
    // test_callback_in_cycle_resurrection). Callback-less wrappers stay
    // untracked, as in CPython.
    //
    // We narrow CPython's rule only for builtin callbacks, which hold no
    // Python edges at all. A plain function callback — closure or not —
    // routes a cycle through its `__globals__`, and that namespace is
    // *not* guaranteed to live until shutdown: an `exec()` namespace, a
    // `types.ModuleType` built at runtime, or every module of a closed
    // sub-interpreter dies with its last reference, and an untracked
    // wrapper's strong `__callback__` edge would count as an external
    // root that pins `cb -> __globals__ -> ...` forever (logging's
    // `_removeHandlerRef` refs alone kept a destroyed sub-interpreter's
    // whole module graph alive). Instances (a `weakref.finalize` object
    // is its own callback) and bound methods are tracked as well.
    let callback_can_cycle = !matches!(&callback, None | Some(Object::Builtin(_)));
    if callback_can_cycle {
        crate::gc_trace::track(&wrapper);
    }
    wrapper
}

/// Can a weak reference be created to `target`? Mirrors CPython's
/// `tp_weaklistoffset != 0` check for the cases we model: instances of
/// pure-`__slots__` classes are only weakref-able when `__weakref__`
/// appears in the slots of some class on the MRO (or a dict-bearing
/// user class contributes its implicit weakref support). Everything
/// else in our heap remains permissively weakref-able.
pub(crate) fn supports_weakref(target: &Object) -> bool {
    let inst = match target {
        Object::Instance(inst) => inst,
        // Built-ins that carry a `tp_weaklistoffset` in CPython and so can
        // be the target of a `weakref.ref`: the sets, `bytearray`, functions,
        // bound methods, classes, modules, generators/coroutines/
        // async-generators, file objects and `types.SimpleNamespace`.
        Object::Set(_)
        | Object::FrozenSet(_)
        | Object::ByteArray(_)
        | Object::Function(_)
        | Object::BoundMethod(_)
        | Object::Type(_)
        | Object::Module(_)
        | Object::Generator(_)
        | Object::Coroutine(_)
        | Object::AsyncGenerator(_)
        | Object::File(_)
        // `memoryview` grew `tp_weaklistoffset` support in CPython
        // (test_memoryio.test_getbuffer_gc_collect takes a `weakref.ref`
        // to a `BytesIO.getbuffer()` view).
        | Object::MemoryView(_)
        // Code objects carry weakref support in CPython
        // (test_code.CodeWeakRefTest).
        | Object::Code(_)
        | Object::SimpleNamespace(_) => return true,
        // (The one adapter with a weak reference list: `itertools._tee`.)
        Object::LazyIter(l) => {
            return matches!(
                l.state.try_borrow().as_deref(),
                Ok(crate::object::LazyIterKind::TeeBranch { .. })
            )
        }
        // Everything else — numbers, `str`/`bytes`, `tuple`/`list`/`dict`/
        // `range`, slices, the descriptor and internal frame/
        // code/iterator types — has no weak-reference support, exactly like
        // CPython, so `weakref.ref([])` / `ref({})` / `ref(1)` raise
        // `TypeError` (`test_weakset` passes `[[]]` to assert this).
        _ => return false,
    };
    // CPython: a heap class contributes weakref support unless it
    // declares `__slots__` without listing `"__weakref__"`. Any single
    // slots-free (or weakref-slotted) class on the MRO is enough —
    // `__slots__ = ["__dict__"]` grants a dict but *not* weakrefs.
    // (The common case first: a class of its own with no `__slots__`,
    // read without taking a reference to the class.)
    let raw = inst.cls_raw();
    if !raw.flags.is_builtin && !raw.declares_slots.get() {
        return true;
    }
    let cls = inst.cls();
    // The MRO walk below, in place: a heap class without `__slots__`, or
    // listing `"__weakref__"` in them, grants weak references (every later
    // test only grants them too).
    for ty in cls.mro.borrow().iter() {
        if ty.flags.is_builtin {
            continue;
        }
        if !ty.declares_slots.get() || ty.slot_names.borrow().iter().any(|s| s == "__weakref__") {
            return true;
        }
    }
    // CPython's `module` type carries `tp_weaklistoffset`, so every module
    // object is weakly referenceable — including `types.ModuleType(...)`
    // doubles and the fresh extension-module re-imports
    // `import_fresh_module` hands back. `test_struct`'s reference-cycle
    // test takes a `weakref.ref` to a freshly imported `_struct`.
    if cls.is_subclass_of(&crate::builtin_types::builtin_types().module_) {
        return true;
    }
    // The native `_thread` synchronisation primitives and `mmap.mmap`
    // carry a `tp_weaklistoffset` in CPython (`lock_tests` takes weakrefs
    // to locks; `test_mmap.test_weakref` to mappings). They're builtin
    // types with an all-builtin MRO, so the loop below would otherwise
    // reject them.
    if cls
        .mro
        .borrow()
        .iter()
        .any(|t| matches!(t.name.as_str(), "lock" | "RLock" | "_ThreadHandle" | "mmap"))
    {
        return true;
    }
    // CPython's `_io._IOBase` carries a `tp_weaklistoffset`, so every io
    // object — `FileIO`/`Buffered*`/`TextIOWrapper` and any user subclass —
    // is weakly referenceable (`test_io` gc/`test_weakref_clearing`). The
    // whole io tower is rooted at one of these (immutable, all-builtin) ABCs,
    // so checking the MRO names covers both the native types and subclasses.
    if cls.mro.borrow().iter().any(|t| {
        matches!(
            t.name.as_str(),
            "IOBase" | "RawIOBase" | "BufferedIOBase" | "TextIOBase"
        )
    }) {
        return true;
    }
    false
}

/// The first live user-visible weakref object (kind `REF`, no callback
/// preferred) targeting `obj`, if any — CPython's "basic ref" served by
/// the `__weakref__` getset.
pub(crate) fn basic_ref_for(obj: &Object) -> Option<Object> {
    let id = id_of(obj);
    let slots = reg::collect_for(id);
    for slot in slots {
        if slot.kind != kind::REF || slot.is_dead() {
            continue;
        }
        if let Some(w) = slot.py_ref.borrow().as_ref() {
            if let Some(inst) = w.upgrade() {
                return Some(Object::Instance(inst));
            }
        }
    }
    None
}

/// `_weakref.getweakrefcount(obj)` — number of live weakrefs
/// targeting `obj`.
fn get_weakref_count(args: &[Object]) -> Result<Object, RuntimeError> {
    let target = args
        .first()
        .ok_or_else(|| type_error("getweakrefcount() requires 1 argument"))?;
    let id: ObjectId = id_of(target);
    Ok(Object::Int(reg::count_for(id) as i64))
}

/// `_weakref.getweakrefs(obj)` — list of live weakrefs targeting
/// `obj`. We return placeholders (`Object::None`) for now since
/// reconstructing the full ref-object from a slot requires a
/// reverse mapping; user code that needs this typically pivots
/// on `weakref.ref` directly.
fn get_weakrefs(args: &[Object]) -> Result<Object, RuntimeError> {
    let target = args
        .first()
        .ok_or_else(|| type_error("getweakrefs() requires 1 argument"))?;
    let id = id_of(target);
    // CPython keeps the *basic* refs (exact `ReferenceType`, no callback —
    // the shared/cached ones) at the head of the referent's weakref list;
    // subclass instances and callback-carrying refs follow
    // (test_subclass_refs_dont_replace_standard_refs asserts
    // `getweakrefs(o)[0]` is the plain `weakref.ref(o)`).
    let base = ref_type();
    let mut basics = Vec::new();
    let mut rest = Vec::new();
    for slot in reg::collect_for(id) {
        if slot.is_dead() {
            continue;
        }
        if let Some(w) = slot.py_ref.borrow().as_ref() {
            if let Some(inst) = w.upgrade() {
                let is_basic =
                    slot.kind == kind::REF && !slot.has_callback && Rc::ptr_eq(&inst.cls(), &base);
                if is_basic {
                    basics.push(Object::Instance(inst));
                } else {
                    rest.push(Object::Instance(inst));
                }
            }
        }
    }
    basics.extend(rest);
    Ok(Object::new_list(basics))
}

/// `_weakref._remove_dead_weakref(dct, key)` — CPython's atomic
/// dead-weakref pruner (`Modules/_weakref.c`). Removes `dct[key]` *only*
/// if the value currently stored there is a weakref whose referent has
/// been cleared. `WeakValueDictionary` relies on this from its removal
/// callback: a key may have been rebound to a fresh, live weakref
/// between the old value's death and the callback firing, and that live
/// entry must survive (`test_weakref` threaded-consistency).
fn remove_dead_weakref(args: &[Object]) -> Result<Object, RuntimeError> {
    let (Some(dict_obj), Some(key)) = (args.first(), args.get(1)) else {
        return Err(type_error(
            "_remove_dead_weakref expected 2 arguments, got fewer",
        ));
    };
    let Object::Dict(d) = dict_obj else {
        return Err(type_error("_remove_dead_weakref expected a dictionary"));
    };
    let dk = DictKey(key.clone());
    // Snapshot the current value, dropping the shared borrow before any
    // mutation so the conditional remove can take the exclusive borrow.
    let value = crate::object::key_cmp_scope(|| d.borrow().get(&dk).cloned())?;
    let Some(value) = value else {
        return Ok(Object::None);
    };
    // `Some(None)` == a weakref wrapper whose referent is gone. Anything
    // else (a live ref, or a non-weakref value) is left in place — this
    // is CPython's `is_dead_weakref` predicate.
    if matches!(wrapper_referent(&value), Some(None)) {
        crate::object::key_cmp_scope(|| {
            d.borrow_mut().lazy_remove(&dk);
        })?;
    }
    Ok(Object::None)
}

#[allow(dead_code)]
fn referent_of_proxy(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(value_error("weakly-referenced object no longer exists"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn native_wrapper_storage_stays_authoritative_after_dict_materialization() {
        let _gil = crate::gil::hold_gil();
        let target = Object::Type(
            TypeObject::new_user("FixedWeakrefTarget", vec![], DictData::default()).unwrap(),
        );
        let callback = b("callback", |_| Ok(Object::None));
        let wrapper = c_new_ref(target.clone(), Some(callback.clone())).unwrap();
        let Object::Instance(inst) = &wrapper else {
            panic!("expected wrapper instance")
        };
        assert!(inst.dict.get().is_none());
        assert!(ref_type_call(std::slice::from_ref(&wrapper))
            .unwrap()
            .is_same(&target));
        assert!(ref_callback_get(std::slice::from_ref(&wrapper))
            .unwrap()
            .is_same(&callback));
        assert!(inst.dict.get().is_none());
        // Materializing implementation-looking dictionary entries must
        // neither hide native state nor create a second callback owner.
        {
            let mut dict = inst.dict_cell().borrow_mut();
            dict.insert(WrapperKey::Get.owned(), Object::Int(23));
            dict.insert(WrapperKey::Callback.owned(), Object::Int(29));
        }
        assert!(ref_type_call(std::slice::from_ref(&wrapper))
            .unwrap()
            .is_same(&target));
        assert!(ref_callback_get(std::slice::from_ref(&wrapper))
            .unwrap()
            .is_same(&callback));
        let cleared = reg::notify_clear(id_of(&target));
        assert_eq!(cleared.len(), 1);
        assert!(cleared[0].1.as_ref().unwrap().is_same(&callback));
        assert!(matches!(
            ref_type_call(std::slice::from_ref(&wrapper)),
            Ok(Object::None)
        ));
        assert!(matches!(
            ref_callback_get(std::slice::from_ref(&wrapper)),
            Ok(Object::None)
        ));
        assert!(cleared[0].0.callback().is_none());
        assert!(reg::notify_clear(id_of(&target)).is_empty());
        eprintln!("WeakRefSlot size: {}", std::mem::size_of::<WeakRefSlot>());
    }

    #[test]
    fn saved_methods_preserve_wrapper_owners() {
        const CHILD: &str = "WEAVEPY_TEST_WEAKREF_METHODS_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "stdlib::weakref_real::tests::saved_methods_preserve_wrapper_owners",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("WEAVEPY_JIT", "0")
                .status()
                .expect("spawn weakref method test");
            assert!(status.success(), "weakref method child: {status}");
            return;
        }
        std::thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(|| {
                let source =
                    include_str!("../../../../tests/regrtest/test_weakref_saved_methods.py");
                let module = weavepy_parser::parse_module(source).unwrap();
                let code = weavepy_compiler::compile_module_with_source(
                    &module,
                    source,
                    "test_weakref_saved_methods.py",
                )
                .unwrap();
                let mut interp = crate::Interpreter::new();
                interp.run_module(&code).unwrap();
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn ref_returns_alive_target_then_none_after_clear() {
        let _gil = crate::gil::hold_gil();
        // Use a supported target: the unchecked string fixture can be
        // cleared by another test's weakref-only collection.
        let target = Object::Type(
            TypeObject::new_user("WeakrefTarget", vec![], DictData::default()).unwrap(),
        );
        let r = c_new_ref(target.clone(), None).unwrap();
        crate::weakref_registry::sweep_dead_targets(true);
        let live = ref_type_call(std::slice::from_ref(&r)).unwrap();
        assert!(live.is_same(&target));
        let id = id_of(&target);
        let _ = reg::notify_clear(id);
        let after = ref_type_call(std::slice::from_ref(&r)).unwrap();
        assert!(matches!(after, Object::None));
    }
}
