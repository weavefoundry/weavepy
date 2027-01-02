//! Native `OrderedDict` operations for `_collections`.
//!
//! An `OrderedDict` instance is a dict subclass: its dict payload holds
//! the mapping, so `od[key]`, `len(od)`, `key in od` and the inherited
//! `dict` methods are the dict's own. The order lives beside it, the way
//! CPython's C `odict` keeps a linked list of nodes next to its dict: a
//! second, keys-only dict in a hidden slot (see [`order_of`]). The order
//! dict is insertion-ordered like every WeavePy dict, so appending a key,
//! moving one (`DictMap::move_index`), and removing one are its own
//! operations. Values are always read from the payload by key, so a
//! payload changed behind the order's back (`dict.__delitem__(od, k)`)
//! surfaces as a `KeyError` on the next ordered read, as it does in
//! CPython.
//!
//! Iteration over the order is a native dict-key iterator over the order
//! dict, flagged as an `OrderedDict` one ([`crate::object::PyIterator::DictKeys`]'s
//! `odict`): a structural change of the order (an insertion, a deletion,
//! `move_to_end`) between steps raises `OrderedDict mutated during
//! iteration`, as CPython's `od_state` check does, while replacing a value
//! does not. The values and items iterators walk the order the same way
//! and read each value from the payload.

use crate::error::{key_error, key_error_object, runtime_error, type_error, RuntimeError};
use crate::object::{DictData, DictKey, DictViewKind, Object, PyIterator};
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, TypeObject};

/// The hidden slot holding an instance's order dict. Its name isn't an
/// identifier, so no Python code can reach it.
pub(crate) const ORDER: &str = "<order>";

/// [`crate::types::TypeObject::collections_kind`] of the `OrderedDict`
/// class itself (subclasses are recognized through their MRO).
pub(crate) const KIND_ODICT: u8 = 2;

/// [`crate::types::TypeObject::collections_kind`] of the `OrderedDict`
/// view classes (`odict_keys`, `odict_values`, `odict_items`) themselves.
pub(crate) const KIND_ODICT_VIEW: u8 = 3;

/// Whether `cls` is `OrderedDict` or a subclass of it.
fn is_odict_class(cls: &TypeObject) -> bool {
    cls.collections_kind.get() == KIND_ODICT
        || cls
            .mro
            .borrow()
            .iter()
            .any(|t| t.collections_kind.get() == KIND_ODICT)
}

/// The order dict of `inst`, created (empty) on first use: an instance
/// whose `__init__` never ran, or one built by `__new__` alone, starts
/// with no order, like CPython's freshly allocated `odict`.
pub(crate) fn order_of(inst: &PyInstance) -> Rc<RefCell<DictData>> {
    if let Some(d) = peek_order(inst) {
        return d;
    }
    let d = Rc::new(RefCell::new(DictData::default()));
    let order = Object::Dict(d.clone());
    // The collector must see the order's keys (`A.od[A] = None` is a
    // cycle through it — test_reference_loop).
    crate::gc_trace::track(&order);
    inst.note_slot_store(&order);
    inst.slots.borrow_mut().insert_shared(order_name(), order);
    d
}

/// [`ORDER`], interned: the slot key shares its storage, so finding the
/// slot settles on a pointer compare (a thread interning its own copy only
/// misses that compare, never the lookup).
fn order_name() -> &'static crate::shared_value::SharedStr {
    static NAME: std::sync::OnceLock<crate::shared_value::SharedStr> = std::sync::OnceLock::new();
    NAME.get_or_init(|| match crate::stdlib::sys::intern_name(ORDER) {
        Object::Str(s) => s,
        _ => unreachable!("names intern as strings"),
    })
}

/// The order dict of `inst`, if it has one.
#[inline]
fn peek_order(inst: &PyInstance) -> Option<Rc<RefCell<DictData>>> {
    let slots = inst.slots.try_borrow().ok()?;
    let name = order_name().as_ref();
    match slots.get_hinted(0, name).or_else(|| slots.get(name)) {
        Some(Object::Dict(d)) => Some(d.clone()),
        _ => None,
    }
}

/// The `OrderedDict` receiver of a method and its dict payload, or the
/// TypeError CPython's method descriptor raises for anything else.
fn receiver(
    args: &[Object],
    method: &str,
) -> Result<(Rc<PyInstance>, Rc<RefCell<DictData>>), RuntimeError> {
    let Some(recv) = args.first() else {
        return Err(type_error(format!(
            "descriptor '{method}' of 'collections.OrderedDict' object needs an argument"
        )));
    };
    if let Object::Instance(inst) = recv {
        if is_odict_class(inst.cls_raw()) {
            if let Some(Object::Dict(d)) = inst.native.get() {
                return Ok((inst.clone(), d.clone()));
            }
        }
    }
    Err(type_error(format!(
        "descriptor '{method}' for 'collections.OrderedDict' objects doesn't apply to a '{}' object",
        crate::builtins::class_of(recv).name
    )))
}

/// Bind a method's arguments (after the receiver) to `names`, Argument
/// Clinic style: positional first, then keywords; the first `required`
/// are mandatory.
fn bind(
    fname: &str,
    args: &[Object],
    kwargs: &[(String, Object)],
    names: &[&str],
    required: usize,
) -> Result<Vec<Option<Object>>, RuntimeError> {
    if args.len() > names.len() {
        return Err(type_error(format!(
            "{fname}() takes at most {} argument{} ({} given)",
            names.len(),
            if names.len() == 1 { "" } else { "s" },
            args.len()
        )));
    }
    let mut out: Vec<Option<Object>> = names.iter().map(|_| None).collect();
    for (slot, a) in out.iter_mut().zip(args) {
        *slot = Some(a.clone());
    }
    for (k, v) in kwargs {
        let Some(i) = names.iter().position(|n| n == k) else {
            return Err(type_error(format!(
                "{fname}() got an unexpected keyword argument '{k}'"
            )));
        };
        if out[i].is_some() {
            return Err(type_error(format!(
                "argument for {fname}() given by name ('{k}') and position ({})",
                i + 1
            )));
        }
        out[i] = Some(v.clone());
    }
    for (i, name) in names.iter().enumerate().take(required) {
        if out[i].is_none() {
            return Err(type_error(format!(
                "{fname}() missing required argument '{name}' (pos {})",
                i + 1
            )));
        }
    }
    Ok(out)
}

/// The truth of a `bool`-converted argument (`last=`).
fn truth(v: &Object) -> Result<bool, RuntimeError> {
    match v {
        Object::Bool(b) => Ok(*b),
        Object::Int(i) => Ok(*i != 0),
        Object::None => Ok(false),
        other => crate::builtins::reentrant_interp()?.op_truth(other),
    }
}

/// The position of `key` in the order dict (honouring keys whose
/// `__eq__`/`__hash__` run Python).
fn index_of(d: &Rc<RefCell<DictData>>, key: &Object) -> Result<Option<usize>, RuntimeError> {
    if let Some(probe) = crate::object::LeafProbe::new(key) {
        if let Ok(m) = d.try_borrow() {
            match m.get_index_of(&probe) {
                Some(i) => return Ok(Some(i)),
                None if probe.miss_is_exact() => return Ok(None),
                None => {}
            }
        }
    }
    crate::object::dict_index_of(d, key)
}

/// A fresh iterator over the order of `od` (`main` is its dict payload):
/// its keys, or its values or items read from the payload, reversed or
/// not, holding `od` alive.
pub(crate) fn order_iter(
    od: &Object,
    main: Rc<RefCell<DictData>>,
    order: Rc<RefCell<DictData>>,
    kind: DictViewKind,
    reverse: bool,
) -> Object {
    let it = order_iter_untracked(od, main, order, kind, reverse);
    crate::gc_trace::track(&it);
    it
}

/// [`order_iter`]'s iterator, unknown to the collector: for one that
/// nothing but a `for` loop's stack will hold (a plain dict's iterator is
/// never tracked either).
fn order_iter_untracked(
    od: &Object,
    main: Rc<RefCell<DictData>>,
    order: Rc<RefCell<DictData>>,
    kind: DictViewKind,
    reverse: bool,
) -> Object {
    let len = order.borrow().len();
    // The order's state is captured now, as CPython's iterator snapshots
    // `od_state` at creation; the size checked at each step is the dict's
    // (`PyODict_SIZE`), which a `dict.__delitem__(od, k)` changes alone.
    let watch = Some(crate::object::DictWatch::new(&order));
    let size = main.borrow().len();
    Object::Iter(Rc::new(RefCell::new(PyIterator::DictKeys {
        kind,
        index: if reverse { len } else { 0 },
        dict: Some(order),
        len: size,
        watch,
        reverse,
        owner: Some(od.clone()),
        odict: Some(main),
    })))
}

/// `OrderedDict.__setitem__(self, key, value)`.
fn od_setitem(args: &[Object]) -> Result<Object, RuntimeError> {
    // (A store compiled code reaches through the class's `__setitem__`,
    // tier 2's say, settles as the leaf half does when it can.)
    if let Some(done) = od_setitem_leaf(args) {
        return done;
    }
    let (inst, main) = receiver(args, "__setitem__")?;
    let [_, key, value] = args else {
        return Err(type_error(format!(
            "expected 2 arguments, got {}",
            args.len().saturating_sub(1)
        )));
    };
    crate::builtins::ensure_hashable(key)?;
    let order = order_of(&inst);
    let old = crate::builtins::dict_insert(&main, key.clone(), value.clone())?;
    // A new key gets a node; an existing one keeps its place (re-storing
    // `None` in the order dict moves nothing).
    let fresh = old.is_none() || !order_contains(&order, key)?;
    if fresh {
        crate::builtins::dict_insert(&order, key.clone(), Object::None)?;
    }
    drop(old);
    Ok(Object::None)
}

fn order_contains(order: &Rc<RefCell<DictData>>, key: &Object) -> Result<bool, RuntimeError> {
    Ok(index_of(order, key)?.is_some())
}

/// `od[key] = value`'s leaf half (see `leaf_builtins::Fast`): a `str` or
/// `int` key on an instance whose order already exists, settled by exact
/// native equality in both dicts. Both are probed before either changes.
fn od_setitem_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst), key, value] = args else {
        return None;
    };
    if crate::capi_watchers::dicts_active() {
        return None;
    }
    let Some(Object::Dict(main)) = inst.native.get() else {
        return None;
    };
    let probe = crate::object::LeafProbe::new(key)?;
    // (A fresh dict's order starts here, as the full store starts it.)
    let order = match peek_order(inst) {
        Some(o) => o,
        None if inst.slots.try_borrow_mut().is_ok() => order_of(inst),
        None => return None,
    };
    let mut m = main.try_borrow_mut().ok()?;
    let mut o = order.try_borrow_mut().ok()?;
    // One probe of each finds the entry or the slot a new key takes.
    use crate::dictmap::ProbeEntry;
    let in_main = m.probe_entry(&probe);
    let in_order = o.probe_entry(&probe);
    let (main_new, order_new) = (
        matches!(in_main, ProbeEntry::Vacant(_)),
        matches!(in_order, ProbeEntry::Vacant(_)),
    );
    if (main_new || order_new) && !probe.miss_is_exact() {
        return None;
    }
    let old = match in_main {
        ProbeEntry::Occupied(e) => Some(std::mem::replace(e.into_mut(), value.clone())),
        ProbeEntry::Vacant(e) => {
            e.insert(DictKey(key.clone()), value.clone());
            None
        }
    };
    if let ProbeEntry::Vacant(e) = in_order {
        e.insert(DictKey(key.clone()), Object::None);
    }
    drop((m, o));
    let changed = old.as_ref().is_none_or(|o| !o.is_same(value));
    if main_new {
        crate::object::dict_watch_bump(main);
    }
    if changed {
        crate::object::dict_mutation_event(main);
    }
    if order_new {
        crate::object::dict_watch_bump(&order);
    }
    drop(old);
    Some(Ok(Object::None))
}

/// `del od[key]`'s leaf half (see `leaf_builtins::Fast`): a `str` or
/// `int` key the payload holds, settled by exact native equality, its
/// node and entry removed together. Anything else (a miss, which raises)
/// is left to the full method.
fn od_delitem_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst), key] = args else {
        return None;
    };
    if crate::capi_watchers::dicts_active() {
        return None;
    }
    let Some(Object::Dict(main)) = inst.native.get() else {
        return None;
    };
    let probe = crate::object::LeafProbe::new(key)?;
    let order = peek_order(inst);
    let mut m = main.try_borrow_mut().ok()?;
    let mut o = match &order {
        Some(order) => Some(order.try_borrow_mut().ok()?),
        None => None,
    };
    // (Both probed before either changes: a miss touches nothing.)
    m.get(&probe)?;
    let node = match o.as_mut() {
        Some(o) => o.lazy_remove_entry(&probe),
        None => None,
    };
    let entry = m.lazy_remove_entry(&probe);
    drop((m, o));
    crate::object::dict_watch_bump(main);
    crate::object::dict_mutation_event(main);
    if let (Some(order), Some(_)) = (&order, &node) {
        crate::object::dict_watch_bump(order);
        crate::object::dict_mutation_event(order);
    }
    drop((node, entry));
    Some(Ok(Object::None))
}

/// `_od_copy_for(fallback)`: `OrderedDict.copy`, natively for an instance
/// of the exact class whose keys copy natively (both tables cloned whole,
/// as `odict_copy` fills a new one in order); anything else runs
/// `fallback` (the Python method).
fn od_copy_for(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback] = args else {
        return Err(type_error("_od_copy_for() takes a fallback"));
    };
    let fallback = fallback.clone();
    Ok(Object::Builtin(Rc::new(crate::object::BuiltinFn {
        name: "copy",
        binds_instance: true,
        call: Box::new(move |a: &[Object]| {
            if let [src @ Object::Instance(inst)] = a {
                let cls = inst.cls();
                if cls.collections_kind.get() == KIND_ODICT {
                    // (Both tables cloned whole, else the entries in order.)
                    if let Some(Object::Dict(main)) = inst.native.get() {
                        let new = Object::Instance(Rc::new(PyInstance::with_native(
                            cls.clone(),
                            Object::new_dict(),
                        )));
                        if od_clone_into(&new, inst, main) {
                            crate::gc_trace::track(&new);
                            return Ok(new);
                        }
                    }
                    if let Some(v) = od_pure_new(&cls, std::slice::from_ref(src)) {
                        return Ok(v);
                    }
                }
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&fallback, a, &[], &globals)
        }),
        call_kw: None,
    })))
}

/// `OrderedDict.__delitem__(self, key)`: the node goes first, then the
/// payload entry (a `KeyError` if the payload lacks the key).
fn od_delitem(args: &[Object]) -> Result<Object, RuntimeError> {
    if let Some(done) = od_delitem_leaf(args) {
        return done;
    }
    let (inst, main) = receiver(args, "__delitem__")?;
    let [_, key] = args else {
        return Err(type_error(format!(
            "expected 1 argument, got {}",
            args.len().saturating_sub(1)
        )));
    };
    crate::builtins::ensure_hashable(key)?;
    if let Some(order) = peek_order(&inst) {
        crate::builtins::dict_remove(&order, key)?;
    }
    match crate::builtins::dict_remove(&main, key)? {
        Some(entry) => {
            drop(entry);
            Ok(Object::None)
        }
        None => Err(key_error_object(key.clone())),
    }
}

/// The native `__iter__`s of `OrderedDict` and of its keys, values and
/// items views (see [`note_iter_builtin`]), by address: a class's entry is
/// one while the class keeps it.
static ITER_BUILTINS: [std::sync::atomic::AtomicUsize; 4] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 4];

/// Remember a native `__iter__` the module installs (0 the dict's, then
/// the keys, values and items views').
pub(crate) fn note_iter_builtin(i: usize, b: &Rc<crate::object::BuiltinFn>) {
    ITER_BUILTINS[i].store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
}

/// Whether `cls`'s `__iter__` is the native one [`note_iter_builtin`]
/// recorded at `i`, with no `__length_hint__` to call (a `len` presize of
/// these is the dict's own, native).
fn native_iter(cls: &TypeObject, i: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    // (Remembered for the class version last found to keep it: `list(v)`
    // of a view asks at every call.)
    let ver = cls.attr_version.get();
    if ver != 0 && NATIVE_ITER_VER[i].load(Relaxed) == ver {
        return true;
    }
    let ours = ITER_BUILTINS[i].load(Relaxed);
    let ok = matches!(cls.lookup("__iter__"), Some(Object::Builtin(b))
        if Rc::as_ptr(&b) as usize == ours && ours != 0)
        && cls.lookup("__length_hint__").is_none();
    if ok && ver != 0 {
        NATIVE_ITER_VER[i].store(ver, Relaxed);
    }
    ok
}

/// The version tokens of the classes [`native_iter`] last found to keep
/// each native `__iter__` of [`ITER_BUILTINS`] with no `__length_hint__`.
static NATIVE_ITER_VER: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The version tokens of the classes last found to keep each native
/// `__iter__` of [`ITER_BUILTINS`] (and, for the dict's, to be an
/// `OrderedDict` class).
static ITER_LANE_VER: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Which of [`ITER_BUILTINS`] `cls`'s `__iter__` is (0 the dict's, for an
/// `OrderedDict` class only; then the keys, values and items views'),
/// remembered for the class version last asked about.
fn native_iter_index(cls: &TypeObject) -> Option<usize> {
    use std::sync::atomic::Ordering::Relaxed;
    let ver = cls.attr_version.get();
    if ver != 0 {
        if let Some(i) = (0..4).find(|&i| ITER_LANE_VER[i].load(Relaxed) == ver) {
            return Some(i);
        }
    }
    let Some(Object::Builtin(b)) = cls.lookup("__iter__") else {
        return None;
    };
    let ours = Rc::as_ptr(&b) as usize;
    let i = (0..4).find(|&i| ITER_BUILTINS[i].load(Relaxed) == ours && ours != 0)?;
    if i == 0 && !is_odict_class(cls) {
        return None;
    }
    if ver != 0 {
        ITER_LANE_VER[i].store(ver, Relaxed);
    }
    Some(i)
}

/// `iter(v)` for a `for` loop's `GET_ITER` in compiled code, where `v` is
/// an `OrderedDict` (or a subclass's instance) or one of its keys, values
/// or items views and its class keeps the native `__iter__`: the order
/// iterator that method builds, which runs no code. `None` for anything
/// else.
pub(crate) fn iter_lane(v: &Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    let i = native_iter_index(inst.cls_raw())?;
    // (The dict itself, or the view's `_mapping`.)
    let od = if i == 0 {
        v.clone()
    } else {
        inst.slots.try_borrow().ok()?.get("_mapping").cloned()?
    };
    let Object::Instance(oi) = &od else {
        return None;
    };
    let Some(Object::Dict(main)) = oi.native.get() else {
        return None;
    };
    if i != 0 && !is_odict_class(oi.cls_raw()) {
        return None;
    }
    // (An order made on first use needs the slots free.)
    let order = match peek_order(oi) {
        Some(order) => order,
        None => {
            if oi.slots.try_borrow_mut().is_err() {
                return None;
            }
            order_of(oi)
        }
    };
    let kind = match i {
        0 | 1 => DictViewKind::Keys,
        2 => DictViewKind::Values,
        _ => DictViewKind::Items,
    };
    Some(order_iter_untracked(&od, main.clone(), order, kind, false))
}

/// `list(view)` of a keys, values or items view of an exact `OrderedDict`
/// whose classes keep their native `__iter__`s: the entries in order, as
/// the view's iterator gives them, where every key looks up in the dict
/// natively. `None` for anything else.
pub(crate) fn exact_view_entries(view: &PyInstance) -> Option<Vec<Object>> {
    if view.cls_raw().collections_kind.get() != KIND_ODICT_VIEW {
        return None;
    }
    let mapping = view.slots.try_borrow().ok()?.get("_mapping").cloned();
    let od = match mapping? {
        Object::Instance(od) => od,
        _ => return None,
    };
    let ocls = od.cls_raw();
    if ocls.collections_kind.get() != KIND_ODICT {
        return None;
    }
    let views = ocls.native_ext.get()?.downcast_ref::<ViewTypes>()?;
    let vcls = view.cls_raw();
    let kind = views
        .0
        .iter()
        .position(|w| std::ptr::eq(w.as_ptr(), std::ptr::from_ref(vcls)))?;
    if !native_iter(vcls, kind + 1) {
        return None;
    }
    if kind == 0 {
        return exact_keys(&od);
    }
    let order = exact_order(&od)?;
    let Some(Object::Dict(main)) = od.native.get() else {
        return None;
    };
    let (order, m) = (order.try_borrow().ok()?, main.try_borrow().ok()?);
    let mut out = Vec::with_capacity(order.len());
    for k in order.keys() {
        let probe = crate::object::LeafProbe::new(&k.0)?;
        let v = m.get(&probe)?.clone();
        out.push(if kind == 1 {
            v
        } else {
            Object::new_tuple_array([k.0.clone(), v])
        });
    }
    Some(out)
}

/// What iterating `inst` yields when it is an exact `OrderedDict` or a
/// view of one (see [`exact_keys`] and [`exact_view_entries`]), read with
/// no code run. `None` for anything else.
pub(crate) fn plain_items(inst: &PyInstance) -> Option<Vec<Object>> {
    match inst.cls_raw().collections_kind.get() {
        KIND_ODICT => exact_keys(inst),
        KIND_ODICT_VIEW => exact_view_entries(inst),
        _ => None,
    }
}

/// The version token of the `OrderedDict` class last found by
/// [`exact_keys`] to keep the native `__iter__` and `__len__`.
static KEYS_LANE_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The version token of the `OrderedDict` class last found by
/// [`od_pure_new`] to keep the module's `__init__`.
static PURE_INIT_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `list(od)` of an exact `OrderedDict` whose class keeps the native
/// `__iter__` (and the dict's `__len__`, no `__length_hint__`): its keys
/// in order, as its iterator gives them (cloning them runs no code).
/// `None` for anything else.
pub(crate) fn exact_keys(inst: &PyInstance) -> Option<Vec<Object>> {
    let order = exact_order(inst)?;
    let order = order.try_borrow().ok()?;
    let mut out = Vec::with_capacity(order.len());
    out.extend(order.keys().map(|k| k.0.clone()));
    Some(out)
}

/// The order of `inst`'s keys, for [`exact_keys`]: `None` for anything but
/// an exact `OrderedDict` that iterates natively.
fn exact_order(inst: &PyInstance) -> Option<Rc<RefCell<DictData>>> {
    let cls = inst.cls_raw();
    if cls.collections_kind.get() != KIND_ODICT || inst.native.get().is_none() {
        return None;
    }
    let ver = cls.attr_version.get();
    let kept = (ver != 0 && ver == KEYS_LANE_VER.load(std::sync::atomic::Ordering::Relaxed))
        || (native_iter(cls, 0) && matches!(cls.lookup("__len__"), Some(Object::Builtin(_))) && {
            KEYS_LANE_VER.store(ver, std::sync::atomic::Ordering::Relaxed);
            true
        });
    if !kept || inst.slots.try_borrow_mut().is_err() {
        return None;
    }
    Some(order_of(inst))
}

/// `OrderedDict.__iter__(self)`.
fn od_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    let (inst, main) = receiver(args, "__iter__")?;
    if args.len() != 1 {
        return Err(type_error("__iter__() takes no arguments"));
    }
    Ok(order_iter(
        &args[0],
        main,
        order_of(&inst),
        DictViewKind::Keys,
        false,
    ))
}

/// `reversed(od)` of an exact `OrderedDict`: its iterator, made with no code
/// run. `None` for anything else.
pub(crate) fn reversed_lane(v: &Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if !is_exact(inst)
        || inst.slots.try_borrow_mut().is_err()
        || !matches!(
            inst.cls_raw().lookup("__reversed__"),
            Some(Object::Builtin(_))
        )
    {
        return None;
    }
    od_reversed(std::slice::from_ref(v)).ok()
}

/// `OrderedDict.__reversed__(self)`.
fn od_reversed(args: &[Object]) -> Result<Object, RuntimeError> {
    let (inst, main) = receiver(args, "__reversed__")?;
    if args.len() != 1 {
        return Err(type_error("__reversed__() takes no arguments"));
    }
    Ok(order_iter(
        &args[0],
        main,
        order_of(&inst),
        DictViewKind::Keys,
        true,
    ))
}

/// `OrderedDict.move_to_end(self, key, last=True)`.
fn od_move_to_end(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let (inst, _) = receiver(args, "move_to_end")?;
    let bound = bind("move_to_end", &args[1..], kwargs, &["key", "last"], 1)?;
    let key = bound[0].clone().expect("required");
    let last = match &bound[1] {
        Some(v) => truth(v)?,
        None => true,
    };
    let order = order_of(&inst);
    let (len, at_end) = {
        let o = order.borrow();
        let len = o.len();
        let end = if last { len.wrapping_sub(1) } else { 0 };
        (
            len,
            o.get_index(end).is_some_and(|(k, _)| k.0.is_same(&key)),
        )
    };
    if len == 0 {
        return Err(key_error_object(key));
    }
    if at_end {
        return Ok(Object::None);
    }
    crate::builtins::ensure_hashable(&key)?;
    let Some(i) = index_of(&order, &key)? else {
        return Err(key_error_object(key));
    };
    let mut o = order.borrow_mut();
    // The comparison may have run Python that resized the order.
    let n = o.len();
    if i < n {
        let end = if last { n - 1 } else { 0 };
        if i != end {
            o.move_index(i, end);
            drop(o);
            crate::object::dict_watch_bump(&order);
        }
    }
    Ok(Object::None)
}

/// Remove the node at `index` of the order and the payload's entry for
/// its key: `(key, value)`.
fn pop_node(
    main: &Rc<RefCell<DictData>>,
    order: &Rc<RefCell<DictData>>,
    index: usize,
) -> Result<(Object, Object), RuntimeError> {
    let (key, _) = order
        .borrow_mut()
        .lazy_remove_index(index)
        .ok_or_else(|| runtime_error("OrderedDict mutated during iteration"))?;
    crate::object::dict_watch_bump(order);
    let key = key.0;
    match crate::builtins::dict_remove(main, &key)? {
        Some((_, value)) => Ok((key, value)),
        None => Err(key_error_object(key)),
    }
}

/// `OrderedDict.popitem(self, last=True)`.
fn od_popitem(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let (inst, main) = receiver(args, "popitem")?;
    let bound = bind("popitem", &args[1..], kwargs, &["last"], 0)?;
    let last = match &bound[0] {
        Some(v) => truth(v)?,
        None => true,
    };
    let order = order_of(&inst);
    let len = order.borrow().len();
    if len == 0 {
        return Err(key_error("dictionary is empty"));
    }
    let (key, value) = pop_node(&main, &order, if last { len - 1 } else { 0 })?;
    Ok(Object::new_tuple_array([key, value]))
}

/// `OrderedDict.pop(self, key, default=<unset>)`.
fn od_pop(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let (inst, main) = receiver(args, "pop")?;
    let bound = bind("pop", &args[1..], kwargs, &["key", "default"], 1)?;
    let key = bound[0].clone().expect("required");
    let default = bound[1].clone();
    crate::builtins::ensure_hashable(&key)?;
    // Only a key with a node is popped (CPython's `_odict_popkey_hash`):
    // the node first, then the payload's entry.
    let removed = match peek_order(&inst) {
        Some(order) => crate::builtins::dict_remove(&order, &key)?.is_some(),
        None => false,
    };
    if removed {
        if let Some((_, value)) = crate::builtins::dict_remove(&main, &key)? {
            return Ok(value);
        }
    }
    default.ok_or_else(|| key_error_object(key))
}

/// `OrderedDict.clear(self)`.
fn od_clear(args: &[Object]) -> Result<Object, RuntimeError> {
    let (inst, main) = receiver(args, "clear")?;
    if args.len() != 1 {
        return Err(type_error(format!(
            "OrderedDict.clear() takes no arguments ({} given)",
            args.len() - 1
        )));
    }
    crate::builtins::dict_clear(&[Object::Dict(main)])?;
    if let Some(order) = peek_order(&inst) {
        crate::builtins::dict_clear(&[Object::Dict(order.clone())])?;
        // An emptied order still invalidates its iterators.
        crate::object::dict_watch_bump(&order);
    }
    Ok(Object::None)
}

/// `setdefault(self, key, default)` for an exact `OrderedDict` (a subclass
/// dispatches through its own `__contains__`/`__getitem__`/`__setitem__`
/// in Python).
fn od_setdefault(args: &[Object]) -> Result<Object, RuntimeError> {
    let (_, main) = receiver(args, "setdefault")?;
    let [_, key, default] = args else {
        return Err(type_error("setdefault() expects a key and a default"));
    };
    crate::builtins::ensure_dict_key(key)?;
    if let Some(v) = crate::builtins::dict_lookup(&main, key)? {
        return Ok(v);
    }
    od_setitem(args)?;
    Ok(default.clone())
}

/// `od_method(fallback, op)`: an `OrderedDict` method served natively for
/// the exact class and the Python function `fallback` called with the same
/// arguments otherwise: `setdefault` (op 0), whose subclass form goes
/// through the subclass's own item methods, and `__eq__` (1) and `__ne__`
/// (2) against a dict or another `OrderedDict`. Each took a Python method's
/// frame around the native step (`od == od2` 4.7 times CPython's
/// instructions).
fn od_method(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback, Object::Int(op)] = args else {
        return Err(type_error("od_method() takes a fallback and an operation"));
    };
    let (fallback, op) = (fallback.clone(), *op);
    let name = match op {
        0 => "setdefault",
        1 => "__eq__",
        _ => "__ne__",
    };
    let kw_fallback = fallback.clone();
    Ok(Object::Builtin(Rc::new(crate::object::BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |a: &[Object]| {
            if let Some(r) = od_method_exact(op, a) {
                return r;
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&fallback, a, &[], &globals)
        }),
        // (Keywords, `od.setdefault(k, default=v)`, go to the Python
        // method, which binds them.)
        call_kw: Some(Box::new(move |a: &[Object], kw: &[(String, Object)]| {
            if kw.is_empty() {
                if let Some(r) = od_method_exact(op, a) {
                    return r;
                }
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&kw_fallback, a, kw, &globals)
        })),
    })))
}

/// [`od_method`]'s native step: `None` for anything the Python method
/// takes (a subclass's receiver, a missing argument, any other operand).
fn od_method_exact(op: i64, a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (Object::Instance(inst), rest) = a.split_first()? else {
        return None;
    };
    if inst.cls_raw().collections_kind.get() != KIND_ODICT {
        return None;
    }
    let Some(Object::Dict(main)) = inst.native.get() else {
        return None;
    };
    match (op, rest) {
        (0, [_]) => Some(od_setdefault(&[a[0].clone(), a[1].clone(), Object::None])),
        (0, [_, _]) => Some(od_setdefault(a)),
        (1 | 2, [other]) => {
            // (`dict.__eq__` of the payloads, then the order for two
            // ordered dicts, as the Python method.)
            let (theirs, ordered) = match other {
                Object::Dict(d) => (d.clone(), false),
                Object::Instance(o) if is_odict_class(o.cls_raw()) => match o.native.get() {
                    Some(Object::Dict(d)) => (d.clone(), true),
                    _ => return None,
                },
                _ => return None,
            };
            let eq = (|| {
                let interp = crate::builtins::reentrant_interp()?;
                let mut eq = interp
                    .reentrant_py_eq_bool(&Object::Dict(main.clone()), &Object::Dict(theirs))?;
                if eq && ordered {
                    eq = od_keys_equal(&[a[0].clone(), other.clone()])?.is_truthy();
                }
                Ok(eq)
            })();
            Some(eq.map(|eq| Object::Bool(eq == (op == 1))))
        }
        _ => None,
    }
}

/// Whether two orders hold equal keys in the same sequence, when each pair
/// of keys is of ints, of strings or of one object (no comparison runs
/// code): one pass through views. `None` when some other pair decides.
fn keys_eq_plain(oa: &Rc<RefCell<DictData>>, ob: &Rc<RefCell<DictData>>) -> Option<bool> {
    // SAFETY: views that run no code, ending with the function.
    let (da, db) = unsafe { (oa.peek()?, ob.peek()?) };
    for i in 0..da.len().min(db.len()) {
        let ((ka, _), (kb, _)) = (da.get_index(i)?, db.get_index(i)?);
        let same = match (&ka.0, &kb.0) {
            (Object::Str(x), Object::Str(y)) => x == y,
            (Object::Int(x), Object::Int(y)) => x == y,
            (Object::Str(_), Object::Int(_)) | (Object::Int(_), Object::Str(_)) => false,
            (x, y) if x.is_same(y) => true,
            _ => return None,
        };
        if !same {
            return Some(false);
        }
    }
    Some(da.len() == db.len())
}

/// Whether `inst` is an `OrderedDict`, and of no subclass.
pub(crate) fn is_exact(inst: &PyInstance) -> bool {
    inst.cls_raw().collections_kind.get() == KIND_ODICT
        && matches!(inst.native.get(), Some(Object::Dict(_)))
}

/// The dict payloads of `a` and `b` when both are `OrderedDict`s (of the
/// class itself, whose `__eq__` no subclass replaces).
#[inline]
pub(crate) fn two_odicts<'a>(a: &'a Object, b: &'a Object) -> Option<(&'a Object, &'a Object)> {
    let payload = |o: &'a Object| match o {
        Object::Instance(i) if i.cls_raw().collections_kind.get() == KIND_ODICT => {
            i.native.get().filter(|d| matches!(d, Object::Dict(_)))
        }
        _ => None,
    };
    Some((payload(a)?, payload(b)?))
}

/// [`keys_eq_plain`] of the orders of two `OrderedDict`s (see
/// [`two_odicts`]).
pub(crate) fn orders_eq_plain(a: &Object, b: &Object) -> Option<bool> {
    let (Object::Instance(ia), Object::Instance(ib)) = (a, b) else {
        return None;
    };
    keys_eq_plain(&order_of(ia), &order_of(ib))
}

/// `keys_equal(a, b)`: CPython's `_odict_keys_equal` for two
/// `OrderedDict`s whose dict comparison already succeeded: the orders
/// hold equal keys in the same sequence. A key comparison that changes
/// either order raises `RuntimeError` (gh-119004).
fn od_keys_equal(args: &[Object]) -> Result<Object, RuntimeError> {
    let (a, _) = receiver(args, "__eq__")?;
    let (b, _) = receiver(args.get(1..).unwrap_or_default(), "__eq__")?;
    let (oa, ob) = (order_of(&a), order_of(&b));
    if let Some(eq) = keys_eq_plain(&oa, &ob) {
        return Ok(Object::Bool(eq));
    }
    let wa = crate::object::DictWatch::new(&oa);
    let wb = crate::object::DictWatch::new(&ob);
    let (na, nb) = (oa.borrow().len(), ob.borrow().len());
    let mut i = 0;
    loop {
        let ka = oa.borrow().get_index(i).map(|(k, _)| k.0.clone());
        let kb = ob.borrow().get_index(i).map(|(k, _)| k.0.clone());
        let (ka, kb) = match (ka, kb) {
            (None, None) => return Ok(Object::Bool(true)),
            (Some(ka), Some(kb)) => (ka, kb),
            _ => return Ok(Object::Bool(false)),
        };
        let eq = ka.is_same(&kb)
            || crate::builtins::reentrant_interp()?.reentrant_py_eq_bool(&ka, &kb)?;
        if wa.changed() || wb.changed() || oa.borrow().len() != na || ob.borrow().len() != nb {
            return Err(runtime_error("OrderedDict mutated during iteration"));
        }
        if !eq {
            return Ok(Object::Bool(false));
        }
        i += 1;
    }
}

/// `update_fast(self, other)`: `self.update(other)` done natively when it
/// can be, before anything changes: `other` an exact `dict`, an exact
/// `OrderedDict` (in its order), or a `list`/`tuple` of exact two-item
/// tuples and lists. The caller vouches that `self`'s class keeps the
/// native `__setitem__`. `False` (nothing done) for every other shape.
///
/// A generator (`OrderedDict((k, f(k)) for k in keys)`) is stepped here,
/// each `(key, value)` tuple stored as it comes: `True` once it ends,
/// `False` when its body can't step in place (the caller's loop goes on
/// from where the generator rests), or a one-item tuple of an item taken
/// that isn't such a pair, for the caller to store by the general steps
/// before its loop.
fn od_update_fast(args: &[Object]) -> Result<Object, RuntimeError> {
    let [od, other] = args else {
        return Err(type_error(
            "update_fast() expects an OrderedDict and a source",
        ));
    };
    receiver(args, "update")?;
    if let Object::Generator(g) = other {
        return od_drain_generator(od, g);
    }
    match other {
        Object::Iter(it) => return od_drain_iterator(od, it),
        Object::DictView(v) if v.kind == crate::object::DictViewKind::Items => {
            return od_drain_iterator(od, &Rc::new(RefCell::new(other.make_iter()?)));
        }
        _ => {}
    }
    // (A `defaultdict`, a `Counter`: a dict's items when the class reads
    // them as `dict` does.)
    let plain = match other {
        Object::Instance(inst) if inst.cls_raw().collections_kind.get() != KIND_ODICT => {
            crate::plain_mapping(inst)
        }
        _ => None,
    };
    let other = plain.as_ref().unwrap_or(other);
    let pairs: Vec<(Object, Object)> = match other {
        Object::Dict(d) if od_dict_into(od, d) => return Ok(Object::Bool(true)),
        Object::Dict(d) => d
            .borrow()
            .iter()
            .map(|(k, v)| (k.0.clone(), v.clone()))
            .collect(),
        Object::Instance(inst) if inst.cls_raw().collections_kind.get() == KIND_ODICT => {
            let Some(Object::Dict(main)) = inst.native.get() else {
                return Ok(Object::Bool(false));
            };
            if od_clone_into(od, inst, main) {
                return Ok(Object::Bool(true));
            }
            let order = order_of(inst);
            let keys: Vec<Object> = order.borrow().keys().map(|k| k.0.clone()).collect();
            let mut pairs = Vec::with_capacity(keys.len());
            for k in keys {
                // Only plain keys: a lookup must not run Python here.
                let Some(probe) = crate::object::LeafProbe::new(&k) else {
                    return Ok(Object::Bool(false));
                };
                let v = main.borrow().get(&probe).cloned();
                match v {
                    Some(v) => pairs.push((k, v)),
                    None => return Ok(Object::Bool(false)),
                }
            }
            pairs
        }
        Object::List(_) | Object::Tuple(_) => {
            let items: Vec<Object> = match other {
                Object::List(l) => l.borrow().clone(),
                Object::Tuple(t) => t.iter().cloned().collect(),
                _ => unreachable!(),
            };
            let mut pairs = Vec::with_capacity(items.len());
            for item in &items {
                match item {
                    Object::Tuple(t) if t.len() == 2 => pairs.push((t[0].clone(), t[1].clone())),
                    Object::List(l) if l.borrow().len() == 2 => {
                        let l = l.borrow();
                        pairs.push((l[0].clone(), l[1].clone()));
                    }
                    _ => return Ok(Object::Bool(false)),
                }
            }
            pairs
        }
        _ => return Ok(Object::Bool(false)),
    };
    for (k, v) in pairs {
        od_setitem(&[od.clone(), k, v])?;
    }
    Ok(Object::Bool(true))
}

/// [`od_update_fast`] of a built-in iterator over a list, a tuple or a
/// dict's entries: each pair stored as it's taken.
fn od_drain_iterator(
    od: &Object,
    it: &Rc<RefCell<crate::object::PyIterator>>,
) -> Result<Object, RuntimeError> {
    use crate::object::PyIterator;
    if !matches!(
        &*it.borrow(),
        PyIterator::List { .. } | PyIterator::Tuple { .. } | PyIterator::DictKeys { .. }
    ) {
        return Ok(Object::Bool(false));
    }
    loop {
        let step = it.borrow_mut().next_value_checked()?;
        let Some(item) = step else {
            return Ok(Object::Bool(true));
        };
        let pair = match &item {
            Object::Tuple(t) if t.len() == 2 => [od.clone(), t[0].clone(), t[1].clone()],
            _ => return Ok(Object::new_tuple_array([item])),
        };
        drop(item);
        if od_setitem_leaf(&pair).is_none() {
            od_setitem(&pair)?;
        }
    }
}

/// [`od_update_fast`] of a generator: its yields by the fast step
/// (`Interpreter::generator_next_fast`, which declines with nothing run
/// when anything observes frames), a pair's store by the leaf half where
/// it takes the key and the full store otherwise. (The caller's loop in
/// Python tested, unpacked and stored each pair for 2,000 instructions
/// against CPython's 800.)
fn od_drain_generator(
    od: &Object,
    g: &Rc<crate::object::PyGenerator>,
) -> Result<Object, RuntimeError> {
    if g.kind != crate::object::CoroutineKind::Generator {
        return Ok(Object::Bool(false));
    }
    let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() else {
        return Ok(Object::Bool(false));
    };
    loop {
        // SAFETY: published by the enclosing VM frame on this thread; the
        // borrow ends with the step.
        let item = match unsafe { &mut *ptr }.generator_next_fast(g, false) {
            None => return Ok(Object::Bool(false)),
            Some(Err(e)) if crate::seqiter::is_stop_iteration(&e) => {
                return Ok(Object::Bool(true));
            }
            Some(Err(e)) => return Err(e),
            Some(Ok(item)) => item,
        };
        let pair = match &item {
            Object::Tuple(t) if t.len() == 2 => [od.clone(), t[0].clone(), t[1].clone()],
            _ => return Ok(Object::new_tuple_array([item])),
        };
        drop(item);
        if od_setitem_leaf(&pair).is_none() {
            od_setitem(&pair)?;
        }
    }
}

/// `store_pair(self, pair)`: `self[key] = value` for `pair` an exact
/// `(key, value)` tuple whose key the store's leaf half takes
/// ([`od_setitem_leaf`]): `True`, stored; `False`, nothing done, for
/// anything else. No Python code runs. For `update`'s loop over an
/// iterator of pairs (`OrderedDict((k, f(k)) for k in keys)`), whose
/// type test, unpacking and store of each pair in Python cost 2,400
/// instructions against CPython's 800. The caller vouches that `self`'s
/// class keeps the native `__setitem__`.
fn od_store_pair(args: &[Object]) -> Result<Object, RuntimeError> {
    let [od @ Object::Instance(inst), Object::Tuple(t)] = args else {
        return Ok(Object::Bool(false));
    };
    if t.len() != 2 || !is_odict_class(inst.cls_raw()) {
        return Ok(Object::Bool(false));
    }
    let done = od_setitem_leaf(&[od.clone(), t[0].clone(), t[1].clone()]);
    Ok(Object::Bool(matches!(done, Some(Ok(_)))))
}

/// `dst.update(src)` for an empty `dst` (`od.copy()`'s fresh one) and an
/// exact `OrderedDict` `src` whose order lists its payload's keys as the
/// payload holds them (nothing was moved to an end): both tables copied
/// whole, hashes and all, with no key hashed or compared. `false`,
/// nothing changed, for anything else.
fn od_clone_into(dst: &Object, src: &PyInstance, src_main: &Rc<RefCell<DictData>>) -> bool {
    let Object::Instance(dst_inst) = dst else {
        return false;
    };
    if crate::capi_watchers::dicts_active() {
        return false;
    }
    let Some(Object::Dict(dst_main)) = dst_inst.native.get() else {
        return false;
    };
    if Rc::ptr_eq(dst_main, src_main) {
        return false;
    }
    let Some(src_order) = peek_order(src) else {
        return false;
    };
    let dst_order = order_of(dst_inst);
    {
        let (Ok(sm), Ok(so), Ok(mut dm), Ok(mut dord)) = (
            src_main.try_borrow(),
            src_order.try_borrow(),
            dst_main.try_borrow_mut(),
            dst_order.try_borrow_mut(),
        ) else {
            return false;
        };
        // (Keys that hash and compare natively only: any other key's
        // `__hash__` and `__eq__` are the per-key store's to run, a
        // changed hash's `KeyError` and all.)
        let native_key = |k: &Object| match k {
            Object::Str(_) | Object::Int(_) | Object::Bytes(_) => true,
            Object::Tuple(t)
                if t.iter()
                    .all(|x| matches!(x, Object::Str(_) | Object::Int(_) | Object::Bytes(_))) =>
            {
                true
            }
            other => crate::object::LeafProbe::new(other).is_some(),
        };
        if sm.is_empty()
            || !dm.is_empty()
            || !dord.is_empty()
            || sm.len() != so.len()
            || !sm
                .iter()
                .zip(so.iter())
                .all(|((a, _), (b, _))| a.0.is_same(&b.0) && native_key(&a.0))
        {
            return false;
        }
        **dm = crate::object::DictMap::clone(&sm);
        **dord = crate::object::DictMap::clone(&so);
    }
    crate::object::dict_watch_bump(dst_main);
    crate::object::dict_mutation_event(dst_main);
    crate::object::dict_watch_bump(&dst_order);
    true
}

/// [`od_clone_into`] from an exact `dict` (`OrderedDict.fromkeys`'s,
/// `OrderedDict(d)`'s): for an empty `dst` and keys that hash and compare
/// natively, the payload copied whole and the order a copy of it with
/// every value `None`, in the dict's order. `false`, nothing changed, for
/// anything else.
fn od_dict_into(dst: &Object, src: &Rc<RefCell<DictData>>) -> bool {
    let Object::Instance(dst_inst) = dst else {
        return false;
    };
    if crate::capi_watchers::dicts_active() {
        return false;
    }
    let Some(Object::Dict(dst_main)) = dst_inst.native.get() else {
        return false;
    };
    if Rc::ptr_eq(dst_main, src) {
        return false;
    }
    let dst_order = order_of(dst_inst);
    {
        let (Ok(sm), Ok(mut dm), Ok(mut dord)) = (
            src.try_borrow(),
            dst_main.try_borrow_mut(),
            dst_order.try_borrow_mut(),
        ) else {
            return false;
        };
        let native_key = |k: &Object| match k {
            Object::Str(_) | Object::Int(_) | Object::Bytes(_) => true,
            other => crate::object::LeafProbe::new(other).is_some(),
        };
        if sm.is_empty()
            || !dm.is_empty()
            || !dord.is_empty()
            || !sm.keys().all(|k| native_key(&k.0))
        {
            return false;
        }
        **dm = crate::object::DictMap::clone(&sm);
        let mut order = crate::object::DictMap::clone(&sm);
        // (The source still holds every value: these releases free nothing.)
        for v in order.values_mut() {
            *v = Object::None;
        }
        **dord = order;
    }
    crate::object::dict_watch_bump(dst_main);
    crate::object::dict_mutation_event(dst_main);
    crate::object::dict_watch_bump(&dst_order);
    true
}

// ---------------------------------------------------------------------
// Leaf halves (see `leaf_builtins::Fast`): the common shapes with a `str`
// or `int` key settled by exact native equality, so no Python runs.
// Anything else (another key kind, a keyword argument, a key only a
// Python `__eq__` could match) declines before changing anything.

/// The payload and order of an `OrderedDict` receiver that has an order,
/// borrowed from the receiver (no count changes): a leaf runs no code
/// that could store the instance's slots while it reads them.
#[inline]
fn leaf_parts(recv: &Object) -> Option<(&Rc<RefCell<DictData>>, &Rc<RefCell<DictData>>)> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    if !is_odict_class(inst.cls_raw()) || crate::capi_watchers::dicts_active() {
        return None;
    }
    let Some(Object::Dict(main)) = inst.native.get() else {
        return None;
    };
    // SAFETY: a read between two instructions; the leaf's own stores go to
    // the two dicts, never to the slots.
    let slots = unsafe { inst.slots.peek() }?;
    match slots.get_hinted(0, order_name().as_ref())? {
        Object::Dict(order) => Some((main, order)),
        _ => None,
    }
}

/// `od.move_to_end(key[, last])`.
fn od_move_to_end_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (key, last) = match args {
        [_, key] => (key, true),
        [_, key, Object::Bool(last)] => (key, *last),
        _ => return None,
    };
    let (_, order) = leaf_parts(&args[0])?;
    let probe = crate::object::LeafProbe::new(key)?;
    let mut o = order.try_borrow_mut().ok()?;
    let Some(i) = o.get_index_of(&probe) else {
        return probe
            .miss_is_exact()
            .then(|| Err(key_error_object(key.clone())));
    };
    let end = if last { o.len() - 1 } else { 0 };
    if i != end {
        o.move_index(i, end);
        drop(o);
        crate::object::dict_watch_bump(order);
    }
    Some(Ok(Object::None))
}

/// Remove `key` (at `index` of the order) from both dicts: its value, or
/// `None` (nothing changed) when the payload lacks it.
fn leaf_unlink(
    main: &Rc<RefCell<DictData>>,
    order: &Rc<RefCell<DictData>>,
    index: usize,
    probe: &crate::object::LeafProbe<'_>,
) -> Option<Object> {
    let mut m = main.try_borrow_mut().ok()?;
    let mut o = order.try_borrow_mut().ok()?;
    let (k, v) = m.lazy_remove_entry(probe)?;
    let node = o.lazy_remove_index(index);
    drop((m, o));
    crate::object::dict_watch_bump(main);
    crate::object::dict_mutation_event(main);
    crate::object::dict_watch_bump(order);
    drop((k, node));
    Some(v)
}

/// `od.popitem([last])`.
fn od_popitem_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let last = match args {
        [_] => true,
        [_, Object::Bool(last)] => *last,
        _ => return None,
    };
    let (main, order) = leaf_parts(&args[0])?;
    let (index, key) = {
        let o = order.try_borrow().ok()?;
        if o.is_empty() {
            return Some(Err(key_error("dictionary is empty")));
        }
        let index = if last { o.len() - 1 } else { 0 };
        (index, o.get_index(index)?.0 .0.clone())
    };
    let probe = crate::object::LeafProbe::new(&key)?;
    let value = leaf_unlink(main, order, index, &probe)?;
    Some(Ok(Object::new_tuple_array([key, value])))
}

/// `od.pop(key[, default])`.
fn od_pop_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (key, default) = match args {
        [_, key] => (key, None),
        [_, key, default] => (key, Some(default)),
        _ => return None,
    };
    let (main, order) = leaf_parts(&args[0])?;
    let probe = crate::object::LeafProbe::new(key)?;
    let index = order.try_borrow().ok()?.get_index_of(&probe);
    let Some(index) = index else {
        if !probe.miss_is_exact() {
            return None;
        }
        return Some(
            default
                .cloned()
                .ok_or_else(|| key_error_object(key.clone())),
        );
    };
    leaf_unlink(main, order, index, &probe).map(Ok)
}

/// The view classes `keys()`, `values()` and `items()` hand out (CPython's
/// `odict_keys`, `odict_values` and `odict_items`), kept on the
/// `OrderedDict` class by [`install_odict`].
struct ViewTypes([crate::sync::Weak<TypeObject>; 3]);

/// `install_odict(cls, keys, values, items)`: mark the `OrderedDict` class
/// (exactly) and record its view classes.
fn install_odict(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls), Object::Type(k), Object::Type(v), Object::Type(i)] = args else {
        return Err(type_error(
            "install_odict() expects the class and its view classes",
        ));
    };
    cls.collections_kind.set(KIND_ODICT);
    // (`OrderedDict()` of the exact class builds in place: its `__init__`
    // does nothing without arguments, the order starting on first use.)
    cls.pure_new.set(Some(od_pure_new));
    // (Keywords too: see `od_pure_new_kw`.)
    cls.pure_new_kw
        .set(Some(&crate::stdlib::functools_mod::VAR_KEYWORDS));
    for view in [k, v, i] {
        view.collections_kind.set(KIND_ODICT_VIEW);
    }
    let views = Rc::new(ViewTypes([
        Rc::downgrade(k),
        Rc::downgrade(v),
        Rc::downgrade(i),
    ]));
    let _ = cls
        .native_ext
        .set(crate::rc_unsize!(views => dyn std::any::Any + Send + Sync));
    Ok(Object::None)
}

/// The `(key, value)` entries of an exact `OrderedDict` in its order,
/// copied with no code run: each key of the order found in the payload by
/// native equality. `None` for anything else (a subclass, which may
/// override the reads; a key only Python code compares; a guarded cell).
pub(crate) fn ordered_entries(v: &Object) -> Option<Vec<(Object, Object)>> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if inst.cls_raw().collections_kind.get() != KIND_ODICT || crate::capi_watchers::dicts_active() {
        return None;
    }
    let Some(Object::Dict(main)) = inst.native.get() else {
        return None;
    };
    // SAFETY: reads that run no code; the views end with this call.
    let m = unsafe { main.peek() }?;
    let Some(order) = peek_order(inst) else {
        // (No order yet: nothing was ever stored through the class.)
        return m.is_empty().then(Vec::new);
    };
    // SAFETY: as above (a distinct cell).
    let o = unsafe { order.peek() }?;
    if o.len() != m.len() {
        return None;
    }
    let mut out = Vec::with_capacity(o.len());
    for (k, _) in o.iter() {
        let probe = crate::object::LeafProbe::new(&k.0)?;
        out.push((k.0.clone(), m.get(&probe)?.clone()));
    }
    Some(out)
}

/// [`ordered_entries`] as a dict: what merging `v` into another merges.
pub(crate) fn as_dict(v: &Object) -> Option<Object> {
    let entries = ordered_entries(v)?;
    let mut d = DictData::with_capacity_and_hasher(entries.len(), crate::fasthash::FxBuildHasher);
    for (k, v) in entries {
        d.insert(DictKey(k), v);
    }
    Some(crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
        d,
    )))))
}

/// `OrderedDict()` of the exact class, while its `__init__` is still the
/// module's own: the instance over an empty dict, as `__new__` and that
/// `__init__` leave it. `None` for any call with arguments.
fn od_pure_new(cls: &Rc<TypeObject>, args: &[Object]) -> Option<Object> {
    // `OrderedDict(pairs)` of a list or tuple of `(key, value)` tuples,
    // `OrderedDict(d)` of an exact dict, or `OrderedDict(od)` of another
    // (`od.copy()`), with keys that compare natively: the entries in
    // order, stored as `__init__`'s `self[key] = value` stores them (each
    // by the store's leaf half, which declines any other key).
    let mut pairs: Option<Vec<(Object, Object)>> = match args {
        [] | [Object::Dict(_)] => None,
        [Object::List(l)] => Some(od_pairs(&l.try_borrow().ok()?)?),
        [Object::Tuple(t)] => Some(od_pairs(t)?),
        [src @ Object::Instance(_)] => Some(ordered_entries(src)?),
        _ => return None,
    };
    let ver = cls.attr_version.get();
    if ver == 0 || ver != PURE_INIT_VER.load(std::sync::atomic::Ordering::Relaxed) {
        match cls.lookup("__init__") {
            Some(Object::Function(f)) if f.code().qualname == "OrderedDict.__init__" => {}
            _ => return None,
        }
        PURE_INIT_VER.store(ver, std::sync::atomic::Ordering::Relaxed);
    }
    let inst = Rc::new(PyInstance::with_native(cls.clone(), Object::new_dict()));
    let obj = Object::Instance(inst);
    crate::gc_trace::track(&obj);
    // (Another `OrderedDict` whose order is its payload's: both tables
    // copied whole.)
    if let [Object::Instance(src)] = args {
        if let Some(Object::Dict(src_main)) = src.native.get() {
            if od_clone_into(&obj, src, src_main) {
                return Some(obj);
            }
        }
    }
    // (An exact dict's tables copied whole, or its entries stored in
    // order.)
    if let [Object::Dict(d)] = args {
        if od_dict_into(&obj, d) {
            return Some(obj);
        }
        pairs = Some(
            d.try_borrow()
                .ok()?
                .iter()
                .map(|(k, v)| (k.0.clone(), v.clone()))
                .collect(),
        );
    }
    // (A store the leaf declines leaves the unseen instance to be dropped
    // and the full constructor to run.)
    for (k, v) in pairs.into_iter().flatten() {
        match od_setitem_leaf(&[obj.clone(), k, v]) {
            Some(Ok(_)) => {}
            _ => return None,
        }
    }
    Some(obj)
}

/// `OrderedDict(*all[..argc], **kw)` of the exact class with keyword
/// arguments (`OrderedDict(a=1, b=2)`, `OrderedDict(pairs, c=3)`), `names`
/// the call's keyword names: [`od_pure_new`]'s instance with each keyword
/// stored after the source's entries, in the call's order, as `__init__`'s
/// update stores them. `None` for anything [`od_pure_new`] declines.
pub(crate) fn od_pure_new_kw(
    cls: &Rc<TypeObject>,
    all: &[Object],
    argc: usize,
    names: &[Object],
) -> Option<Object> {
    if argc > 1 || all.len() != argc + names.len() {
        return None;
    }
    let obj = od_pure_new(cls, &all[..argc])?;
    for (name, v) in names.iter().zip(&all[argc..]) {
        let Object::Str(_) = name else {
            return None;
        };
        match od_setitem_leaf(&[obj.clone(), name.clone(), v.clone()]) {
            Some(Ok(_)) => {}
            _ => return None,
        }
    }
    Some(obj)
}

/// `(key, value)` pairs of exact two-item tuples, in order; `None` for
/// any other item.
fn od_pairs(items: &[Object]) -> Option<Vec<(Object, Object)>> {
    items
        .iter()
        .map(|p| match p {
            Object::Tuple(t) if t.len() == 2 => Some((t[0].clone(), t[1].clone())),
            _ => None,
        })
        .collect()
}

/// A new view of `od` of the given kind (0 keys, 1 values, 2 items): an
/// instance of the view class with its `_mapping` slot set, as
/// `MappingView.__init__` leaves it.
fn make_view(args: &[Object], kind: usize, method: &str) -> Result<Object, RuntimeError> {
    let (inst, _) = receiver(args, method)?;
    if args.len() != 1 {
        return Err(type_error(format!(
            "{method}() takes no arguments ({} given)",
            args.len() - 1
        )));
    }
    let cls = inst
        .cls_raw()
        .mro
        .borrow()
        .iter()
        .find(|t| t.collections_kind.get() == KIND_ODICT)
        .and_then(|t| t.native_ext.get()?.downcast_ref::<ViewTypes>()?.0[kind].upgrade())
        .ok_or_else(|| type_error("OrderedDict views are not installed"))?;
    let view = PyInstance::new_deferred(cls);
    view.slot_set("_mapping", args[0].clone());
    Ok(Object::Instance(view))
}

fn od_keys(args: &[Object]) -> Result<Object, RuntimeError> {
    make_view(args, 0, "keys")
}

fn od_values(args: &[Object]) -> Result<Object, RuntimeError> {
    make_view(args, 1, "values")
}

fn od_items(args: &[Object]) -> Result<Object, RuntimeError> {
    make_view(args, 2, "items")
}

/// A view's `__iter__`/`__reversed__`: the order iterator of the view's
/// `OrderedDict` (its `_mapping`).
fn view_iter(args: &[Object], kind: DictViewKind, reverse: bool) -> Result<Object, RuntimeError> {
    let [Object::Instance(view)] = args else {
        return Err(type_error("__iter__() takes no arguments"));
    };
    let Some(od) = view.slot_get("_mapping") else {
        return Err(crate::error::attribute_error("_mapping"));
    };
    let (inst, main) = receiver(std::slice::from_ref(&od), "__iter__")?;
    Ok(order_iter(&od, main, order_of(&inst), kind, reverse))
}

fn keys_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    view_iter(args, DictViewKind::Keys, false)
}

fn keys_reversed(args: &[Object]) -> Result<Object, RuntimeError> {
    view_iter(args, DictViewKind::Keys, true)
}

fn values_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    view_iter(args, DictViewKind::Values, false)
}

fn values_reversed(args: &[Object]) -> Result<Object, RuntimeError> {
    view_iter(args, DictViewKind::Values, true)
}

fn items_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    view_iter(args, DictViewKind::Items, false)
}

fn items_reversed(args: &[Object]) -> Result<Object, RuntimeError> {
    view_iter(args, DictViewKind::Items, true)
}

/// The module's `OrderedDict` callables: `(export, name, body, keyword
/// body)`.
pub(crate) type Kw = fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>;

/// A builtin's positional body.
pub(crate) type Body = fn(&[Object]) -> Result<Object, RuntimeError>;

pub(crate) fn exports() -> Vec<(&'static str, &'static str, Body, Option<Kw>)> {
    vec![
        ("od_setitem", "__setitem__", od_setitem, None),
        ("od_delitem", "__delitem__", od_delitem, None),
        ("od_iter", "__iter__", od_iter, None),
        ("od_reversed", "__reversed__", od_reversed, None),
        ("od_keys", "keys", od_keys, None),
        ("od_values", "values", od_values, None),
        ("od_items", "items", od_items, None),
        ("odv_keys_iter", "__iter__", keys_iter, None),
        ("odv_keys_reversed", "__reversed__", keys_reversed, None),
        ("odv_values_iter", "__iter__", values_iter, None),
        ("odv_values_reversed", "__reversed__", values_reversed, None),
        ("odv_items_iter", "__iter__", items_iter, None),
        ("odv_items_reversed", "__reversed__", items_reversed, None),
        (
            "od_move_to_end",
            "move_to_end",
            (|a| od_move_to_end(a, &[])) as Body,
            Some(od_move_to_end as Kw),
        ),
        (
            "od_popitem",
            "popitem",
            (|a| od_popitem(a, &[])) as Body,
            Some(od_popitem as Kw),
        ),
        (
            "od_pop",
            "pop",
            (|a| od_pop(a, &[])) as Body,
            Some(od_pop as Kw),
        ),
        ("od_clear", "clear", od_clear, None),
        ("od_setdefault", "setdefault", od_setdefault, None),
        ("od_keys_equal", "keys_equal", od_keys_equal, None),
        ("od_method", "od_method", od_method, None),
        ("od_update_fast", "update_fast", od_update_fast, None),
        ("od_copy_for", "_od_copy_for", od_copy_for, None),
        ("od_store_pair", "store_pair", od_store_pair, None),
        ("install_odict", "install_odict", install_odict, None),
    ]
}

/// The exports whose whole body runs no Python code (receiver checks,
/// iterator and view construction).
pub(crate) const LEAVES: [&str; 12] = [
    "od_store_pair",
    "od_iter",
    "od_reversed",
    "od_keys",
    "od_values",
    "od_items",
    "odv_keys_iter",
    "odv_keys_reversed",
    "odv_values_iter",
    "odv_values_reversed",
    "odv_items_iter",
    "odv_items_reversed",
];

/// The keyword-taking exports whose leaf halves also serve keyword calls,
/// with their parameter names.
pub(crate) fn leaf_kw_names() -> [(&'static str, crate::leaf_builtins::KwNames); 3] {
    [
        ("od_move_to_end", &["key", "last"]),
        ("od_popitem", &["last"]),
        ("od_pop", &["key", "default"]),
    ]
}

/// The exports with leaf halves.
pub(crate) fn leaf_halves() -> [(&'static str, crate::leaf_builtins::Fast); 5] {
    [
        ("od_setitem", od_setitem_leaf),
        ("od_delitem", od_delitem_leaf),
        ("od_move_to_end", od_move_to_end_leaf),
        ("od_popitem", od_popitem_leaf),
        ("od_pop", od_pop_leaf),
    ]
}
