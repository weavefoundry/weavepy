//! `copy.deepcopy(x)` and `copy.copy(x)` where every value along the way is
//! one `copy`'s Python code copies without calling anything a program
//! defined: numbers, strings, functions and classes, the exact built-in
//! containers over them, members of an enumeration that keeps `Enum`'s
//! `__deepcopy__`, and instances of plain classes, which `object`'s
//! `__reduce_ex__` takes apart into a class and a `__dict__`. What the
//! original shares, the copy shares (by identity, cycles included). Any
//! other value, a class with a hook of its own (or one registered with
//! `copyreg.pickle`), a tree deeper than the walk goes, or a call a trace or
//! profile hook watches is `None`, and Python's to copy.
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
    "__slots__",
];

/// How instances of a class are copied.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A new instance, with a copy of the `__dict__`.
    Plain,
    /// Each is its own copy (an enumeration's members).
    Itself,
    /// As Python finds.
    Other,
}

/// [`Shape`] of `cls`, but for the tables a program registers classes in.
fn shape(cls: &Rc<TypeObject>) -> Shape {
    if !classes::ambient_state_is_plain() || cls.native_kind.get() != 0 {
        return Shape::Other;
    }
    // (Pure functions of the class's attributes: memoized. A metaclass's
    // own can change without the class's version moving.)
    if cls.memo_verdict(Verdict::PlainCopy, "", || {
        classes::plain_layout(cls, HOOKS) == Some(true)
            // `object.__new__` refuses a class with abstract methods.
            && match cls.lookup("__abstractmethods__") {
                None => true,
                Some(Object::FrozenSet(names)) => names.is_empty(),
                Some(_) => false,
            }
    }) {
        let meta_copies = || {
            cls.metaclass
                .borrow()
                .as_ref()
                .is_some_and(|meta| meta.lookup("__copy__").is_some())
        };
        return if classes::benign_metaclass(cls) && !meta_copies() {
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
        stock("__deepcopy__", "Enum.__deepcopy__")
            && stock("__copy__", "Enum.__copy__")
            && cls
                .dunder(crate::types::Dunder::GetAttribute)
                .object_owner()
    }) {
        return Shape::Itself;
    }
    Shape::Other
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
    if inst.native.get().is_some() || inst.c_body.is_struct() || inst.dict.strong_count() > 1 {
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
            shape(cls)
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
            | Object::Instance(_) => {}
            _ => return None,
        }
        let id = x.strong_word()? as usize;
        if let Some(y) = self.memo.get(&id) {
            return Some(y.clone());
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
                    self.same(&k, depth + 1)?;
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
            Object::Instance(inst) => self.instance(x, id, inst, depth),
            _ => None,
        }
    }

    /// Whether `x`, a dictionary's key or a set's item, is its own copy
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
        match self.shape(&cls)? {
            Shape::Itself => return Some(x.clone()),
            Shape::Plain if own_attributes_only(inst) => {}
            _ => return None,
        }
        let copy = fresh(cls);
        let y = Object::Instance(copy.clone());
        self.memo.insert(id, y.clone());
        let mut i = 0;
        while let Some((key, value)) = attribute(inst, i) {
            let value = self.copy(&value, depth + 1)?;
            set_attribute(&copy, &key, value)?;
            i += 1;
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
    if crate::trace::any_observers_active() {
        return Ok(Object::None);
    }
    let mut deep = Deep {
        memo: crate::fasthash::FxHashMap::default(),
        tables,
        shapes: Vec::new(),
    };
    Ok(deep.copy(x, 0).unwrap_or(Object::None))
}

/// `_copy_plain(x, dispatch_table)`: `copy.copy(x)` of a plain instance,
/// or `None` (see the module).
pub(super) fn copy_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    let [x, tables @ ..] = args else {
        return Err(type_error("_copy_plain() takes two arguments"));
    };
    if crate::trace::any_observers_active() {
        return Ok(Object::None);
    }
    Ok(shallow(x, tables).unwrap_or(Object::None))
}

fn shallow(x: &Object, tables: &[Object]) -> Option<Object> {
    let Object::Instance(inst) = x else {
        return None;
    };
    let cls = inst.cls();
    match shape(&cls) {
        Shape::Other => return None,
        _ if registered(tables, &cls)? => return None,
        Shape::Itself => return Some(x.clone()),
        Shape::Plain => {}
    }
    if !own_attributes_only(inst) {
        return None;
    }
    let copy = fresh(cls);
    let mut i = 0;
    while let Some((key, value)) = attribute(inst, i) {
        set_attribute(&copy, &key, value)?;
        i += 1;
    }
    Some(Object::Instance(copy))
}
