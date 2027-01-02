//! Type-metadata checks for instances that use the default object reduction.
//!
//! Nothing here invokes Python code. Every lookup is a native probe of a
//! class dictionary, a module dictionary, or `sys.modules`; any shape that
//! could require a Python callback reports `None` so that the caller returns
//! to the full pickler or unpickler.

use crate::builtin_types::builtin_types;
use crate::object::{py_str_hash, DictData, Object, StrKey};
use crate::sync::{Rc, RefCell};
use crate::types::TypeObject;

/// Hooks that replace the default reduction, plus the attribute protocol
/// overrides through which the Python pickler could reach user code.
pub(super) const ENCODE_HOOKS: &[&str] = &[
    "__reduce_ex__",
    "__reduce__",
    "__getstate__",
    "__getnewargs_ex__",
    "__getnewargs__",
    "__new__",
    "__getattribute__",
    "__getattr__",
    "__class__",
];

/// Hooks that `NEWOBJ` and `BUILD` would call in the Python unpickler.
/// A finalizer is included so that an abandoned decode cannot run one.
pub(super) const DECODE_HOOKS: &[&str] = &[
    "__new__",
    "__setstate__",
    "__getattribute__",
    "__getattr__",
    "__setattr__",
    "__del__",
    "__class__",
];

const METACLASS_HOOKS: &[&str] = &[
    "__getattribute__",
    "__getattr__",
    "__setattr__",
    "__delattr__",
    "__hash__",
    "__eq__",
    "__get__",
    "__set__",
    "__delete__",
];

/// Process-wide state under which native class handling is never attempted:
/// class dictionaries with keys whose comparison can run Python code, audit
/// hooks that observe `pickle.find_class`, and dictionary or type watchers.
pub(in crate::stdlib) fn ambient_state_is_plain() -> bool {
    !crate::object::exotic_str_keys_possible()
        && !crate::trace::any_audit_active()
        && !crate::capi_watchers::types_active()
        && !crate::capi_watchers::dicts_active()
}

/// Probe a string key without ever comparing against a non-string key.
///
/// The outer `None` reports a stored key that isn't an exact `str` in the
/// probe sequence. Comparing with it could call a Python `__eq__`.
pub(super) fn pure_get(dict: &DictData, name: &str) -> Option<Option<Object>> {
    let hash = py_str_hash(name);
    let mut exotic = false;
    let found = dict
        .find_by_hash(hash, |key| match &key.0 {
            Object::Str(stored) => stored.as_ref() == name,
            Object::WStr(_) => false,
            _ => {
                exotic = true;
                false
            }
        })
        .and_then(|i| dict.get_index(i))
        .map(|(_, value)| value.clone());
    if exotic {
        None
    } else {
        Some(found)
    }
}

/// A dictionary position at which a name was last found, for [`get_near`].
pub(super) type Near = std::sync::atomic::AtomicU32;

/// [`pure_get`] that looks at `near` first and leaves the position there: a
/// module's names stay where they are, and one found in place needs no hash.
/// (No other key of the dictionary can equal the one found.)
pub(super) fn get_near(dict: &DictData, name: &str, near: &Near) -> Option<Option<Object>> {
    use std::sync::atomic::Ordering::Relaxed;
    if let Some((key, value)) = dict.get_index(near.load(Relaxed) as usize) {
        if matches!(&key.0, Object::Str(stored) if stored.as_ref() == name) {
            return Some(Some(value.clone()));
        }
    }
    let found = pure_get(dict, name)?;
    if found.is_some() {
        let at = dict.find_by_hash(
            py_str_hash(name),
            |key| matches!(&key.0, Object::Str(stored) if stored.as_ref() == name),
        );
        if let Some(at) = at.and_then(|at| u32::try_from(at).ok()) {
            near.store(at, Relaxed);
        }
    }
    Some(found)
}

fn is_heap_class(class: &TypeObject) -> bool {
    !class.flags.is_builtin
        && !class.flags.is_exception
        && class.c_ext_ptr.get() == 0
        && class.c_tp_name.get().is_none()
}

/// Accept a class whose MRO holds only ordinary heap classes and `object`,
/// none of which defines one of `hooks` or replaces the `__dict__` getset.
/// Returns whether instances have a `__dict__`.
pub(in crate::stdlib) fn plain_layout(class: &Rc<TypeObject>, hooks: &[&str]) -> Option<bool> {
    let types = builtin_types();
    let mro = class.mro.borrow();
    let (object, heap) = mro.split_last()?;
    if !Rc::ptr_eq(object, &types.object_) || !heap.first().is_some_and(|c| Rc::ptr_eq(c, class)) {
        return None;
    }
    plain_entries(heap, hooks).then_some(!class.forbids_dict)
}

/// [`plain_layout`] of a class built on a built-in one: that one.
pub(in crate::stdlib) fn plain_layout_over(
    class: &Rc<TypeObject>,
    hooks: &[&str],
) -> Option<Rc<TypeObject>> {
    let mro = class.mro.borrow();
    let [heap @ .., base, object] = &mro[..] else {
        return None;
    };
    let ok = Rc::ptr_eq(object, &builtin_types().object_)
        && base.flags.is_builtin
        && heap.first().is_some_and(|c| Rc::ptr_eq(c, class))
        && plain_entries(heap, hooks);
    ok.then(|| base.clone())
}

/// Whether the classes of `heap` are ordinary ones, none of which defines
/// one of `hooks` or replaces the `__dict__` getset.
fn plain_entries(heap: &[Rc<TypeObject>], hooks: &[&str]) -> bool {
    for entry in heap {
        if !is_heap_class(entry) {
            return false;
        }
        let dict = entry.dict.borrow();
        if hooks.iter().any(|name| dict.contains_key(&StrKey(name))) {
            return false;
        }
        match dict.get(&StrKey("__dict__")) {
            None => {}
            Some(Object::SlotDescriptor(slot)) if slot.name == "__dict__" => {}
            Some(_) => return false,
        }
    }
    true
}

/// Accept `type` itself, or a heap metaclass that cannot intercept attribute
/// access, hashing, or comparison of its classes. Every value in such a
/// metaclass must be a kind that is never a data descriptor.
pub(in crate::stdlib) fn benign_metaclass(class: &TypeObject) -> bool {
    let types = builtin_types();
    let Some(meta) = class.metaclass.borrow().clone() else {
        return true;
    };
    if Rc::ptr_eq(&meta, &types.type_) {
        return true;
    }
    if meta
        .metaclass
        .borrow()
        .as_ref()
        .is_some_and(|outer| !Rc::ptr_eq(outer, &types.type_))
    {
        return false;
    }
    let mro = meta.mro.borrow();
    mro.iter().all(|entry| {
        if Rc::ptr_eq(entry, &types.type_) || Rc::ptr_eq(entry, &types.object_) {
            return true;
        }
        is_heap_class(entry)
            && entry.dict.borrow().iter().all(|(key, value)| {
                matches!(&key.0, Object::Str(name) if !METACLASS_HOOKS.contains(&name.as_ref()))
                    && matches!(
                        value,
                        Object::Function(_)
                            | Object::Builtin(_)
                            | Object::StaticMethod(_)
                            | Object::ClassMethod(_)
                            | Object::Str(_)
                            | Object::None
                            | Object::Bool(_)
                            | Object::Int(_)
                            | Object::Float(_)
                            | Object::Tuple(_)
                            | Object::FrozenSet(_)
                            | Object::Dict(_)
                    )
            })
    })
}

/// `getattr(sys.modules[module], ...)` along a dotted `qualname`, restricted
/// to steps that are plain dictionary hits. Module subclasses, descriptors,
/// and absent modules or attributes report `None`, leaving missing-attribute
/// hooks to the full pickler.
pub(super) fn resolve_global(
    modules: &RefCell<DictData>,
    module: &str,
    qualname: &str,
) -> Option<Rc<TypeObject>> {
    let module = pure_get(&modules.borrow(), module)??;
    let dict = match &module {
        Object::Module(module) if crate::object::module_class(module).is_none() => {
            module.dict.clone()
        }
        // types.ModuleType constructs a PyInstance with the same namespace
        // semantics as an imported module. Only the exact built-in class is
        // safe here; subclasses can intercept an otherwise ordinary lookup.
        Object::Instance(instance)
            if Rc::ptr_eq(&instance.cls(), &builtin_types().module_)
                && instance.native.get().is_none()
                && !instance.c_body.is_struct() =>
        {
            instance.dict.get_shared()?
        }
        _ => return None,
    };
    let mut parts = qualname.split('.');
    let first = parts.next()?;
    let special = |part: &str| part.is_empty() || (part.starts_with("__") && part.ends_with("__"));
    if special(first) {
        return None;
    }
    let Object::Type(mut current) = pure_get(&dict.borrow(), first)?? else {
        return None;
    };
    for part in parts {
        // `<locals>` is not an identifier and is never a class attribute.
        if special(part) || !is_heap_class(&current) || !benign_metaclass(&current) {
            return None;
        }
        let Object::Type(next) = current.lookup(part)? else {
            return None;
        };
        current = next;
    }
    Some(current)
}

/// [`resolve_global`] for any value: a function, a built-in or an object the
/// module's dictionary holds under `qualname`, or a class or function a
/// class on the way holds. (A function a class holds reads as itself.)
pub(super) fn resolve_value(
    modules: &RefCell<DictData>,
    module: &str,
    qualname: &str,
) -> Option<Object> {
    let module = pure_get(&modules.borrow(), module)??;
    let dict = match &module {
        Object::Module(module) if crate::object::module_class(module).is_none() => {
            module.dict.clone()
        }
        Object::Instance(instance)
            if Rc::ptr_eq(&instance.cls(), &builtin_types().module_)
                && instance.native.get().is_none()
                && !instance.c_body.is_struct() =>
        {
            instance.dict.get_shared()?
        }
        _ => return None,
    };
    let mut parts = qualname.split('.');
    let first = parts.next()?;
    // (What a module's type answers itself.)
    if first.is_empty()
        || matches!(
            first,
            "__dict__" | "__class__" | "__annotations__" | "__annotate__"
        )
    {
        return None;
    }
    let mut current = pure_get(&dict.borrow(), first)??;
    for part in parts {
        let Object::Type(class) = &current else {
            return None;
        };
        if part.is_empty()
            || (part.starts_with("__") && part.ends_with("__"))
            || !is_heap_class(class)
            || !benign_metaclass(class)
        {
            return None;
        }
        current = class
            .lookup(part)
            .filter(|next| matches!(next, Object::Type(_) | Object::Function(_)))?;
    }
    Some(current)
}

/// Whether `name` resolves to the member descriptor of a `__slots__` entry,
/// so that `getattr` and `setattr` reach the slot storage directly.
pub(super) fn is_member_slot(class: &TypeObject, name: &str) -> bool {
    !matches!(name, "__dict__" | "__weakref__")
        && matches!(
            class.lookup(name),
            Some(Object::SlotDescriptor(slot))
                if slot.name == name && slot.default.is_none() && !slot.readonly
        )
}

/// The names `copyreg._slotnames` computes, as the string objects it would
/// store. Unusual `__slots__` declarations report `None`.
pub(super) fn slot_names(class: &TypeObject) -> Option<Vec<Object>> {
    let mut names = Vec::new();
    for entry in class.mro.borrow().iter() {
        let dict = entry.dict.borrow();
        let Some(slots) = dict.get(&StrKey("__slots__")) else {
            continue;
        };
        // A class-level `__name__` entry could differ from the name that
        // mangled the member descriptors.
        if dict.contains_key(&StrKey("__name__")) {
            return None;
        }
        let items = match slots {
            Object::Str(_) => vec![slots.clone()],
            Object::Tuple(items) => items.to_vec(),
            Object::List(items) => items.borrow().clone(),
            _ => return None,
        };
        for item in items {
            let Object::Str(name) = &item else {
                return None;
            };
            if matches!(name.as_ref(), "__dict__" | "__weakref__") {
                return None;
            }
            let stripped = entry.name.trim_start_matches('_');
            if name.starts_with("__") && !name.ends_with("__") && !stripped.is_empty() {
                names.push(Object::from_str(format!("_{stripped}{name}")));
            } else {
                names.push(item);
            }
        }
    }
    names
        .iter()
        .all(|name| matches!(name, Object::Str(name) if is_member_slot(class, name)))
        .then_some(names)
}
