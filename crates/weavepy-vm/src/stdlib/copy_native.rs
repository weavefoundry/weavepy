//! `copy.deepcopy(x)` and `copy.copy(x)` where every value along the way is
//! one `copy`'s Python code copies without calling anything a program
//! defined: numbers, strings, functions and classes, the exact built-in
//! containers over them, dates, times, `Decimal`s and `Fraction`s,
//! namespaces, members of an enumeration that keeps `Enum`'s
//! `__deepcopy__`, and instances of plain classes, which `object`'s
//! `__reduce_ex__` takes apart into a class and a `__dict__` and, where the
//! class builds on a built-in one or is a named tuple's, that one's value.
//! What the original shares, the copy shares (by identity, cycles
//! included). Any other value, a class with a hook of its own (or one
//! registered with `copyreg.pickle`), a tree deeper than the walk goes, or a
//! call a trace or profile hook watches is `None`, and Python's to copy.
//!
//! No code runs here: compiled callers call both in place.

use crate::sync::{Rc, RefCell};

use super::pickle_accel::classes;
use crate::error::{type_error, RuntimeError};
use crate::object::{DictData, DictKey, Object};
use crate::types::{PyInstance, TypeObject, Verdict};
use crate::Interpreter;

/// How deep the tree goes before Python takes over.
const DEPTH: u32 = 200;

/// How many elements of XML trees are inside each other before Python (or
/// rather, its `RecursionError`) takes over: as many as fit on the stack,
/// for CPython's `Element.__deepcopy__`.
const ELEMENTS: u32 = 100_000;

/// The names a class may not define for its instances to be copied here:
/// what `copy` and `object.__reduce_ex__` ask for, and what would run as
/// the copy is made (or given up).
const HOOKS: &[&str] = &[
    "__copy__",
    "__deepcopy__",
    "__reduce_ex__",
    "__reduce__",
    "__getstate__",
    "__setstate__",
    "__getnewargs_ex__",
    "__getnewargs__",
    "__new__",
    "__getattribute__",
    "__getattr__",
    "__del__",
    "__class__",
];

/// What copying the instances of a class built on a built-in one asks for
/// beside [`HOOKS`] (a set is made again by calling its class).
const VALUE_HOOKS: &[&str] = &[
    "__copy__",
    "__deepcopy__",
    "__reduce_ex__",
    "__reduce__",
    "__getstate__",
    "__setstate__",
    "__getnewargs_ex__",
    "__getattribute__",
    "__getattr__",
    "__del__",
    "__class__",
    "__iter__",
    "__setitem__",
    "items",
    "append",
    "extend",
];

/// How instances of a class are copied.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A new instance, with a copy of the `__dict__`.
    Plain,
    /// The same, around a copy of the built-in value it holds.
    Value,
    /// Each is its own copy (an enumeration's members).
    Itself,
    /// As Python finds.
    Other,
}

/// `hooks` without the one the other of the two copies asks for: a class's
/// `__copy__` says nothing of its deep copies, nor its `__deepcopy__` of
/// its shallow ones (`own` is the name of the hook this copy asks for).
fn asked<'a>(hooks: &[&'a str], own: &str) -> Vec<&'a str> {
    hooks
        .iter()
        .copied()
        .filter(|&name| name == own || !matches!(name, "__copy__" | "__deepcopy__"))
        .collect()
}

/// The hook `copy.copy` asks a class for.
const SHALLOW: &str = "__copy__";
/// The hook `copy.deepcopy` asks a value for.
const DEEP: &str = "__deepcopy__";

/// [`Shape`] of `cls`, but for the tables a program registers classes in,
/// for the copy that asks for the hook `own` ([`SHALLOW`] or [`DEEP`]).
fn shape(cls: &Rc<TypeObject>, own: &str) -> Shape {
    if !classes::ambient_state_is_plain() {
        return Shape::Other;
    }
    if cls.native_kind.get() != 0 {
        return if cls.native_kind.get() == super::decimal_native::KIND_DECIMAL {
            Shape::Itself
        } else {
            Shape::Other
        };
    }
    // (Pure functions of the class's attributes: memoized. A metaclass's
    // own can change without the class's version moving.)
    if cls.memo_verdict(Verdict::PlainCopy, own, || {
        ((classes::plain_layout(cls, &asked(HOOKS, own)).is_some()
            && (no_slots(cls) || slots_copy(cls)))
            || dataclass_slots(cls, own))
            // `object.__new__` refuses a class with abstract methods.
            && match cls.lookup("__abstractmethods__") {
                None => true,
                Some(Object::FrozenSet(names)) => names.is_empty(),
                Some(_) => false,
            }
    }) {
        return if meta_ok(cls) {
            Shape::Plain
        } else {
            Shape::Other
        };
    }
    if cls.memo_verdict(Verdict::EnumCopy, "", || {
        let stock = |name: &str, qualname: &str| {
            matches!(
                cls.lookup(name),
                Some(Object::Function(f)) if Interpreter::stdlib_fn_is(&f, "enum", qualname)
            )
        };
        (stock("__deepcopy__", "Enum.__deepcopy__")
            && stock("__copy__", "Enum.__copy__")
            && cls
                .dunder(crate::types::Dunder::GetAttribute)
                .object_owner())
            || is_fraction(cls)
    }) {
        return Shape::Itself;
    }
    if cls.memo_verdict(Verdict::ValueCopy, own, || copies_by_value(cls, own)) && meta_ok(cls) {
        return Shape::Value;
    }
    Shape::Other
}

/// Whether calling `cls`, or asking it for `__copy__`, runs nothing of a
/// metaclass's.
fn meta_ok(cls: &Rc<TypeObject>) -> bool {
    classes::benign_metaclass(cls)
        && !cls.metaclass.borrow().as_ref().is_some_and(|meta| {
            !Rc::ptr_eq(meta, &crate::builtin_types::builtin_types().type_)
                && (meta.lookup("__copy__").is_some()
                    || meta
                        .lookup("__call__")
                        .is_some_and(|f| matches!(f, Object::Function(_))))
        })
}

/// Whether no class `cls` comes from has a slot (`__slots__ = ()` has none).
fn no_slots(cls: &TypeObject) -> bool {
    cls.mro.borrow().iter().all(|c| {
        match c.dict.borrow().get(&crate::object::StrKey("__slots__")) {
            None => true,
            Some(Object::Tuple(names)) => names.is_empty(),
            Some(_) => c.flags.is_builtin,
        }
    })
}

/// Whether every slot of `cls` is one that `copyreg._slotnames` names and
/// `setattr` stores with nothing of the program's called.
fn slots_copy(cls: &TypeObject) -> bool {
    let mro = cls.mro.borrow();
    let stores = |f: Option<Object>| matches!(f, None | Some(Object::Builtin(_)));
    stores(cls.lookup("__setattr__"))
        && mro.iter().filter(|c| !c.flags.is_builtin).all(|c| {
            let names = c
                .dict
                .borrow()
                .get(&crate::object::StrKey("__slots__"))
                .cloned();
            let slot = |name: &Object| {
                let Object::Str(name) = name else {
                    return false;
                };
                if matches!(name.as_ref(), "__dict__" | "__weakref__") {
                    return true;
                }
                let mangled = crate::mangle_class_private(&c.name, name);
                let name = mangled.as_deref().unwrap_or(name);
                matches!(cls.lookup(name), Some(Object::SlotDescriptor(sd)) if sd.name == name)
            };
            match names {
                None => true,
                Some(Object::Tuple(names)) => names.iter().all(slot),
                Some(Object::List(names)) => names.borrow().iter().all(slot),
                Some(name) => slot(&name),
            }
        })
}

/// Whether `cls` is a frozen dataclass with slots, whose `__getstate__` and
/// `__setstate__`, the ones `dataclasses` gives it, name all its slots.
fn dataclass_slots(cls: &Rc<TypeObject>, own: &str) -> bool {
    let stock = |name: &str, qualname: &str| {
        matches!(
            cls.lookup(name),
            Some(Object::Function(f)) if Interpreter::stdlib_fn_is(&f, "dataclasses", qualname)
        )
    };
    if !stock("__getstate__", "_dataclass_getstate")
        || !stock("__setstate__", "_dataclass_setstate")
    {
        return false;
    }
    let mut hooks = asked(HOOKS, own);
    hooks.retain(|name| !matches!(*name, "__getstate__" | "__setstate__"));
    // (No `__dict__`, whose values the state leaves out.)
    if classes::plain_layout(cls, &hooks) != Some(false) {
        return false;
    }
    let Some(Object::Dict(fields)) = cls.lookup("__dataclass_fields__") else {
        return false;
    };
    let mro = cls.mro.borrow();
    mro.iter().filter(|c| !c.flags.is_builtin).all(|c| {
        let names = c
            .dict
            .borrow()
            .get(&crate::object::StrKey("__slots__"))
            .cloned();
        match names {
            None => true,
            Some(Object::Tuple(names)) => names.iter().all(|name| {
                let Object::Str(name) = name else {
                    return false;
                };
                &**name == "__weakref__"
                    || (!name.starts_with("__")
                        && fields.borrow().get(&crate::object::StrKey(name)).is_some()
                        && matches!(
                            cls.lookup(name),
                            Some(Object::SlotDescriptor(sd)) if sd.name == **name
                        ))
            }),
            Some(_) => false,
        }
    })
}

/// Whether `cls` is `fractions.Fraction` itself, whose values are their own
/// copies.
fn is_fraction(cls: &TypeObject) -> bool {
    let own = |name: &str, qualname: &str| {
        matches!(
            cls.dict.borrow().get(&crate::object::StrKey(name)),
            Some(Object::Function(f)) if Interpreter::stdlib_fn_is(f, "fractions", qualname)
        )
    };
    cls.name == "Fraction"
        && own("__deepcopy__", "Fraction.__deepcopy__")
        && own("__copy__", "Fraction.__copy__")
}

/// Whether instances of `cls`, a class built on one of the built-in ones
/// that hold a value, are copied as `object.__reduce_ex__` (`set`'s
/// `__reduce__`) takes them apart, with nothing of the program's called. A
/// named tuple's generated `__new__` and `__getnewargs__` count as
/// `tuple`'s.
fn copies_by_value(cls: &Rc<TypeObject>, own: &str) -> bool {
    let bt = crate::builtin_types::builtin_types();
    let Some(base) = classes::plain_layout_over(cls, &asked(VALUE_HOOKS, own)) else {
        return false;
    };
    let is = |t: &Rc<TypeObject>| Rc::ptr_eq(&base, t);
    if !no_slots(cls) {
        return false;
    }
    let mro = cls.mro.borrow();
    let heap = &mro[..mro.len() - 2];
    let defined = |name: &str| {
        heap.iter()
            .find_map(|c| c.dict.borrow().get(&crate::object::StrKey(name)).cloned())
            .map(|f| match f {
                // (`type` makes `__new__` one.)
                Object::StaticMethod(m) => m.func(),
                f => f,
            })
    };
    if is(&bt.set_) || is(&bt.frozenset_) {
        return defined("__init__").is_none()
            && defined("__new__").is_none()
            && defined("__getnewargs__").is_none();
    }
    match (defined("__new__"), defined("__getnewargs__")) {
        (None, None) => {
            is(&bt.dict_)
                || is(&bt.list_)
                || is(&bt.tuple_)
                || is(&bt.int_)
                || is(&bt.float_)
                || is(&bt.str_)
                || is(&bt.bytes_)
        }
        (Some(Object::Function(new)), Some(Object::Function(args))) => {
            is(&bt.tuple_)
                && super::collections_native::namedtuple_new_shape(&new)
                    .is_some_and(|(code, _)| code == Rc::as_ptr(&new.code()) as usize)
                && Interpreter::stdlib_fn_is(
                    &args,
                    "collections",
                    "namedtuple.<locals>.__getnewargs__",
                )
        }
        _ => false,
    }
}

/// Whether one of `copy`'s tables, a few classes each, holds `cls`: `None`
/// when one isn't a dictionary.
fn registered(tables: &[Object], cls: &Rc<TypeObject>) -> Option<bool> {
    let is_cls = |key: &DictKey| matches!(&key.0, Object::Type(c) if Rc::ptr_eq(c, cls));
    for table in tables {
        let Object::Dict(table) = table else {
            return None;
        };
        if table.try_borrow().ok()?.keys().any(is_cls) {
            return Some(true);
        }
    }
    Some(false)
}

/// An instance whose attributes are all in a `__dict__` that is its alone
/// and whose names no hook is looked up by: whether it's one.
fn own_attributes_only(inst: &PyInstance) -> bool {
    if inst.c_body.is_struct() || inst.dict.strong_count() > 1 {
        return false;
    }
    let plain = |key: &DictKey| matches!(&key.0, Object::Str(name) if !name.starts_with("__"));
    // SAFETY: a view that runs no code, ending with the statement.
    if let Some(split) = unsafe { inst.dict.split_peek() } {
        return split.iter().all(|(key, _)| plain(key));
    }
    match inst.dict.published() {
        Some(dict) => dict
            .try_borrow()
            .is_ok_and(|dict| dict.iter().all(|(key, _)| plain(key))),
        None => false,
    }
}

/// `object.__new__(cls)`, of a plain class.
fn fresh(cls: Rc<TypeObject>) -> Rc<PyInstance> {
    if cls.instances_need_finalize() || cls.flags.is_builtin {
        let inst = Rc::new(PyInstance::new(cls));
        crate::gc_trace::track(&Object::Instance(inst.clone()));
        return inst;
    }
    PyInstance::new_deferred(cls)
}

/// An instance of `cls`, a class built on a built-in one, around `value`.
fn around(cls: Rc<TypeObject>, value: Object) -> Rc<PyInstance> {
    if value.is_gc_atomic() && !cls.instances_need_finalize() {
        return PyInstance::new_deferred_native(cls, value);
    }
    let inst = Rc::new(PyInstance::with_native(cls, value));
    crate::gc_trace::track(&Object::Instance(inst.clone()));
    inst
}

/// The value a copy of an instance holding `value` holds.
fn shallow_value(value: &Object) -> Option<Object> {
    Some(match value {
        Object::Dict(d) => crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
            d.try_borrow().ok()?.clone(),
        )))),
        Object::List(l) => Object::new_list(l.try_borrow().ok()?.clone()),
        Object::Set(s) => crate::gc_trace::built(Object::Set(Rc::new(RefCell::new(
            s.try_borrow().ok()?.clone(),
        )))),
        Object::FrozenSet(_)
        | Object::Tuple(_)
        | Object::Int(_)
        | Object::Long(_)
        | Object::Float(_)
        | Object::Str(_)
        | Object::Bytes(_) => value.clone(),
        _ => return None,
    })
}

/// A new instance of the plain class `inst` is of, its slots holding what
/// `inst`'s hold.
fn fresh_like(inst: &PyInstance, cls: Rc<TypeObject>) -> Option<Rc<PyInstance>> {
    let slots = inst.slots.try_borrow().ok()?;
    if slots.iter().next().is_none() {
        return Some(fresh(cls));
    }
    let atomic = slots.iter().all(|(_, v)| v.is_gc_atomic()) && !cls.instances_need_finalize();
    let copy = Rc::new(PyInstance::with_slots(cls, slots.clone()));
    if atomic {
        copy.deferred.set(true);
    } else {
        crate::gc_trace::track(&Object::Instance(copy.clone()));
    }
    Some(copy)
}

/// Whether `x` is a `types.SimpleNamespace`, and no other value kept as one.
fn is_namespace(x: &Object) -> bool {
    Rc::ptr_eq(
        &crate::builtins::class_of(x),
        &crate::builtin_types::builtin_types().simple_namespace_,
    )
}

/// Whether the hash and the comparisons of `x` are those of the value it
/// holds: an atom, a date or time, or a tuple, a named one included, of
/// such.
fn hashes_by_value(x: &Object) -> bool {
    match x {
        Object::Tuple(t) => t.iter().all(hashes_by_value),
        Object::Instance(inst) => {
            let cls = inst.cls();
            if super::datetime_native::has_kind(&cls) {
                return true;
            }
            let own = |name: &str| {
                let found = cls.lookup(name);
                !matches!(found, Some(Object::Builtin(_)))
            };
            match inst.native.get() {
                Some(Object::Tuple(t)) => {
                    !own("__hash__") && !own("__eq__") && t.iter().all(hashes_by_value)
                }
                _ => false,
            }
        }
        _ => x.is_gc_atomic(),
    }
}

/// `inst.__dict__[key] = value`, for a key the dictionary doesn't hold.
fn set_attribute(inst: &PyInstance, key: &DictKey, value: Object) -> Option<()> {
    let Object::Str(name) = &key.0 else {
        return None;
    };
    if let Err(value) = inst.split_store(name, value) {
        inst.ensure_gc_tracked();
        inst.dict_cell()
            .try_borrow_mut()
            .ok()?
            .insert(key.clone(), value);
    }
    Some(())
}

/// The attribute at position `i` of `inst`'s `__dict__`.
fn attribute(inst: &PyInstance, i: usize) -> Option<(DictKey, Object)> {
    // SAFETY: a view that runs no code, ending with the statement.
    if let Some(split) = unsafe { inst.dict.split_peek() } {
        return split.entry(i).map(|(k, v)| (k.clone(), v.clone()));
    }
    let dict = inst.dict.published()?.try_borrow().ok()?;
    dict.get_index(i).map(|(k, v)| (k.clone(), v.clone()))
}

/// A deep copy being made.
struct Deep<'a> {
    /// The copies made, by the original's address.
    memo: crate::fasthash::FxHashMap<usize, Object>,
    /// `copyreg.dispatch_table` and `copy._deepcopy_dispatch`.
    tables: &'a [Object],
    /// The classes met (no code runs, so none changes meanwhile).
    shapes: Vec<(*const TypeObject, Shape)>,
    /// How many elements of XML trees the walk is in.
    elements: u32,
}

impl Deep<'_> {
    fn shape(&mut self, cls: &Rc<TypeObject>) -> Option<Shape> {
        let at = Rc::as_ptr(cls);
        if let Some((_, shape)) = self.shapes.iter().find(|(seen, _)| *seen == at) {
            return Some(*shape);
        }
        let shape = if registered(self.tables, cls)? {
            Shape::Other
        } else {
            shape(cls, DEEP)
        };
        if self.shapes.len() < 32 {
            self.shapes.push((at, shape));
        }
        Some(shape)
    }

    /// `x`'s copy, `depth` levels down.
    fn copy(&mut self, x: &Object, depth: u32) -> Option<Object> {
        match x {
            Object::None
            | Object::Bool(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Float(_)
            | Object::Complex(_)
            | Object::Str(_)
            | Object::Bytes(_)
            | Object::Function(_)
            | Object::Type(_) => return Some(x.clone()),
            Object::List(_)
            | Object::Dict(_)
            | Object::Tuple(_)
            | Object::Set(_)
            | Object::FrozenSet(_)
            | Object::SimpleNamespace(_)
            | Object::Instance(_) => {}
            _ => return None,
        }
        let id = x.strong_word()? as usize;
        if let Some(y) = self.memo.get(&id) {
            return Some(y.clone());
        }
        if let Object::Instance(inst) = x {
            if !super::elementtree_native::is_element_class(&inst.cls()) {
                return (depth < DEPTH).then(|| self.instance(x, id, inst, depth))?;
            }
            // (Each starts to count again: a tree's depth is of elements.)
            if self.elements == ELEMENTS {
                return None;
            }
            self.elements += 1;
            let y = if self.elements.is_multiple_of(16) {
                stacker::maybe_grow(512 * 1024, 8 * 1024 * 1024, || {
                    self.instance(x, id, inst, 0)
                })
            } else {
                self.instance(x, id, inst, 0)
            };
            self.elements -= 1;
            return y;
        }
        if depth >= DEPTH {
            return None;
        }
        match x {
            Object::List(l) => {
                // (A snapshot: copying the items runs no code.)
                let items = l.try_borrow().ok()?.clone();
                let y = Object::new_list(Vec::with_capacity(items.len()));
                crate::gc_trace::track(&y);
                self.memo.insert(id, y.clone());
                let Object::List(out) = &y else {
                    return None;
                };
                for item in &items {
                    let c = self.copy(item, depth + 1)?;
                    out.try_borrow_mut().ok()?.push(c);
                }
                Some(y)
            }
            Object::Dict(d) => {
                let entries: Vec<(i64, Object, Object)> = {
                    let d = d.try_borrow().ok()?;
                    d.hashed_keys()
                        .zip(d.values())
                        .map(|((hash, k), v)| (hash, k.0.clone(), v.clone()))
                        .collect()
                };
                let out = Rc::new(RefCell::new(DictData::with_capacity_and_hasher(
                    entries.len(),
                    crate::fasthash::FxBuildHasher,
                )));
                let y = Object::Dict(out.clone());
                crate::gc_trace::track(&y);
                self.memo.insert(id, y.clone());
                for (hash, k, v) in entries {
                    let k = self.key(&k, depth + 1)?;
                    let v = self.copy(&v, depth + 1)?;
                    // (The keys are the original's own: distinct, and
                    // their hashes known.)
                    out.try_borrow_mut()
                        .ok()?
                        .insert_unique_hashed(hash, DictKey(k), v);
                }
                Some(y)
            }
            Object::Tuple(t) => {
                let mut ys = Vec::with_capacity(t.len());
                for item in t.iter() {
                    ys.push(self.copy(item, depth + 1)?);
                }
                // (A tuple reached again through its own items is the copy
                // made there, as `_deepcopy_tuple` finds it.)
                if let Some(y) = self.memo.get(&id) {
                    return Some(y.clone());
                }
                let y = if ys.iter().zip(t.iter()).all(|(a, b)| a.is_same(b)) {
                    x.clone()
                } else {
                    Object::new_tuple(ys)
                };
                self.memo.insert(id, y.clone());
                Some(y)
            }
            // `set.__reduce_ex__`: the set of the list of its items, copied.
            Object::Set(s) => {
                if registered(self.tables, &crate::builtin_types::builtin_types().set_)? {
                    return None;
                }
                let data = s.try_borrow().ok()?.clone();
                for item in data.iter() {
                    self.same(&item.0, depth + 1)?;
                }
                let y = Object::Set(Rc::new(RefCell::new(data)));
                crate::gc_trace::track(&y);
                self.memo.insert(id, y.clone());
                Some(y)
            }
            Object::FrozenSet(s) => {
                if registered(
                    self.tables,
                    &crate::builtin_types::builtin_types().frozenset_,
                )? {
                    return None;
                }
                for item in s.iter() {
                    self.same(&item.0, depth + 1)?;
                }
                let y = Object::new_frozenset_from(s.iter().map(|item| item.0.clone()));
                self.memo.insert(id, y.clone());
                Some(y)
            }
            Object::SimpleNamespace(d) if is_namespace(x) => {
                let ns = &crate::builtin_types::builtin_types().simple_namespace_;
                if registered(self.tables, ns)? {
                    return None;
                }
                let entries: Vec<(DictKey, Object)> = {
                    let d = d.try_borrow().ok()?;
                    d.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                };
                let out = Rc::new(RefCell::new(DictData::default()));
                let y = Object::SimpleNamespace(out.clone());
                crate::gc_trace::track(&y);
                self.memo.insert(id, y.clone());
                for (k, v) in entries {
                    if !matches!(&k.0, Object::Str(_)) {
                        return None;
                    }
                    let v = self.copy(&v, depth + 1)?;
                    out.try_borrow_mut().ok()?.insert(k, v);
                }
                Some(y)
            }
            _ => None,
        }
    }

    /// The copy of `x`, a dictionary's key: `x` itself, or a value that
    /// hashes as `x` does and equals what `x` equals.
    fn key(&mut self, x: &Object, depth: u32) -> Option<Object> {
        if matches!(x, Object::Str(_) | Object::Int(_)) {
            return Some(x.clone());
        }
        let y = self.copy(x, depth)?;
        (y.is_same(x) || hashes_by_value(x)).then_some(y)
    }

    /// Whether `x`, a set's item, is its own copy
    /// (`None` where it isn't: hashing and comparing a copy may run code).
    fn same(&mut self, x: &Object, depth: u32) -> Option<()> {
        if matches!(x, Object::Str(_) | Object::Int(_)) {
            return Some(());
        }
        self.copy(x, depth)?.is_same(x).then_some(())
    }

    fn instance(
        &mut self,
        x: &Object,
        id: usize,
        inst: &Rc<PyInstance>,
        depth: u32,
    ) -> Option<Object> {
        let cls = inst.cls();
        let shape = self.shape(&cls)?;
        if shape == Shape::Itself {
            return Some(x.clone());
        }
        if super::datetime_native::has_kind(&cls) {
            if registered(self.tables, &cls)? {
                return None;
            }
            let y = super::datetime_native::copied(inst, |zone| self.copy(zone, depth + 1))?;
            self.memo.insert(id, y.clone());
            return Some(y);
        }
        if shape == Shape::Other || !own_attributes_only(inst) {
            return None;
        }
        let copy = match (shape, inst.native.get()) {
            (Shape::Plain, None) => fresh_like(inst, cls)?,
            // (Filled below, as a cycle through it needs.)
            (Shape::Value, Some(Object::Dict(_))) => around(cls, Object::new_dict()),
            (Shape::Value, Some(Object::List(_))) => around(cls, Object::new_list(Vec::new())),
            // `cls(items)` and `cls.__new__(cls, *args)`: the value first.
            (Shape::Value, Some(value)) => {
                let value = match value {
                    Object::Tuple(t) => {
                        let mut ys = Vec::with_capacity(t.len());
                        for item in t.iter() {
                            ys.push(self.copy(item, depth + 1)?);
                        }
                        Object::new_tuple(ys)
                    }
                    Object::Set(s) => {
                        let data = s.try_borrow().ok()?.clone();
                        for item in data.iter() {
                            self.same(&item.0, depth + 1)?;
                        }
                        crate::gc_trace::built(Object::Set(Rc::new(RefCell::new(data))))
                    }
                    Object::FrozenSet(s) => {
                        for item in s.iter() {
                            self.same(&item.0, depth + 1)?;
                        }
                        value.clone()
                    }
                    _ => shallow_value(value)?,
                };
                around(cls, value)
            }
            _ => return None,
        };
        let y = Object::Instance(copy.clone());
        self.memo.insert(id, y.clone());
        let slots: Vec<(DictKey, Object)> = {
            let slots = inst.slots.try_borrow().ok()?;
            slots.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        for (key, value) in slots {
            let Object::Str(name) = &key.0 else {
                return None;
            };
            let value = self.copy(&value, depth + 1)?;
            let old = {
                let mut to = copy.slots.try_borrow_mut().ok()?;
                let i = to.index_of(name)? as usize;
                std::mem::replace(to.get_index_mut(i)?.1, value)
            };
            drop(old);
        }
        let mut i = 0;
        while let Some((key, value)) = attribute(inst, i) {
            let value = self.copy(&value, depth + 1)?;
            set_attribute(&copy, &key, value)?;
            i += 1;
        }
        match (inst.native.get(), copy.native.get()) {
            (Some(Object::Dict(from)), Some(Object::Dict(to))) => {
                let entries: Vec<(i64, Object, Object)> = {
                    let from = from.try_borrow().ok()?;
                    from.hashed_keys()
                        .zip(from.values())
                        .map(|((hash, k), v)| (hash, k.0.clone(), v.clone()))
                        .collect()
                };
                for (hash, k, v) in entries {
                    let k = self.key(&k, depth + 1)?;
                    let v = self.copy(&v, depth + 1)?;
                    to.try_borrow_mut()
                        .ok()?
                        .insert_unique_hashed(hash, DictKey(k), v);
                }
            }
            (Some(Object::List(from)), Some(Object::List(to))) => {
                let items = from.try_borrow().ok()?.clone();
                for item in &items {
                    let item = self.copy(item, depth + 1)?;
                    to.try_borrow_mut().ok()?.push(item);
                }
            }
            _ => {}
        }
        Some(y)
    }
}

/// `_deepcopy_plain(x, dispatch_table, _deepcopy_dispatch)`:
/// `copy.deepcopy(x)` (no memo given), or `None` (see the module).
pub(super) fn deepcopy_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    let [x, tables @ ..] = args else {
        return Err(type_error("_deepcopy_plain() takes three arguments"));
    };
    // (A trace or profile hook sees `copy`'s Python frames, as CPython's.)
    if crate::trace::any_watchers_active() {
        return Ok(Object::None);
    }
    let mut deep = Deep {
        memo: crate::fasthash::FxHashMap::default(),
        tables,
        shapes: Vec::new(),
        elements: 0,
    };
    Ok(deep.copy(x, 0).unwrap_or(Object::None))
}

/// `_copy_plain(x, dispatch_table)`: `copy.copy(x)` of a plain instance,
/// or `None` (see the module).
pub(super) fn copy_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    let [x, tables @ ..] = args else {
        return Err(type_error("_copy_plain() takes two arguments"));
    };
    if crate::trace::any_watchers_active() {
        return Ok(Object::None);
    }
    Ok(shallow(x, tables).unwrap_or(Object::None))
}

fn shallow(x: &Object, tables: &[Object]) -> Option<Object> {
    let inst = match x {
        Object::Instance(inst) => inst,
        Object::SimpleNamespace(d) if is_namespace(x) => {
            let ns = &crate::builtin_types::builtin_types().simple_namespace_;
            if registered(tables, ns)? {
                return None;
            }
            let copy = d.try_borrow().ok()?.clone();
            let y = Object::SimpleNamespace(Rc::new(RefCell::new(copy)));
            crate::gc_trace::track(&y);
            return Some(y);
        }
        _ => return None,
    };
    let cls = inst.cls();
    let shape = shape(&cls, SHALLOW);
    if registered(tables, &cls)? {
        return None;
    }
    if super::datetime_native::has_kind(&cls) {
        return super::datetime_native::copied(inst, |zone| Some(zone.clone()));
    }
    let copy = match (shape, inst.native.get()) {
        (Shape::Itself, _) => return Some(x.clone()),
        _ if !own_attributes_only(inst) => return None,
        (Shape::Plain, None) => fresh_like(inst, cls)?,
        (Shape::Value, Some(value)) => around(cls, shallow_value(value)?),
        _ => return None,
    };
    let mut i = 0;
    while let Some((key, value)) = attribute(inst, i) {
        set_attribute(&copy, &key, value)?;
        i += 1;
    }
    Some(Object::Instance(copy))
}
