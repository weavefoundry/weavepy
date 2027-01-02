//! Construction of `ast`'s node classes, `ast.Name("x", ctx)`.
//!
//! `ast.py` has their `__init__` in Python. The first call of a class goes
//! there, and there `_ast._construct_with` gives the class a constructor of
//! its own (see [`TypeObject::native_ctor`]), which makes the node with no
//! Python code run, as CPython's `ast_type_init` does, while the class stays
//! as it is. What warns or raises is left to the Python code.

use crate::error::{runtime_error, type_error, RuntimeError};
use crate::object::{BuiltinFn, DictData, DictKey, Object};
use crate::shared_value::SharedStr;
use crate::sync::{Rc, RefCell};
use crate::types::TypeObject;

/// What a field that the call doesn't give is.
#[derive(Clone, Copy, PartialEq)]
enum Missing {
    /// Something to warn of.
    Warns,
    /// The class's own (`None`), or absent.
    Absent,
    /// A new list.
    List,
    /// The one `Load()`.
    Load,
}

/// A class's fields, and its attributes (`lineno` and the others).
struct Shape {
    fields: Vec<(SharedStr, Missing)>,
    attributes: Vec<SharedStr>,
    load: Object,
    /// `ast._construct(cls, args, kwargs)`, which makes any node.
    any: Object,
}

/// The most fields a node class has, and more.
const MOST: usize = 16;

impl Shape {
    /// The node that `cls(*args, **kwargs)` makes; `None`, nothing done,
    /// for a call that warns or raises.
    fn make(
        &self,
        cls: &Rc<TypeObject>,
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Option<Object> {
        let mut given = [false; MOST];
        if args.len() > self.fields.len() {
            return None;
        }
        given[..args.len()].fill(true);
        // (The keywords' names, checked before anything is made.)
        let mut names = [const { None::<&SharedStr> }; MOST];
        if kwargs.len() > MOST {
            return None;
        }
        for ((name, _), at) in kwargs.iter().zip(&mut names) {
            *at = Some(if let Some(i) = self.field(name) {
                if std::mem::replace(&mut given[i], true) {
                    return None;
                }
                &self.fields[i].0
            } else {
                self.attributes.iter().find(|a| ***a == *name.as_str())?
            });
        }
        if self
            .fields
            .iter()
            .zip(given)
            .any(|((_, missing), given)| !given && *missing == Missing::Warns)
        {
            return None;
        }
        let node = crate::builtin_types::plain_instance(cls.clone());
        let Object::Instance(inst) = &node else {
            unreachable!("an instance was made")
        };
        // (Nothing is displaced: the node is new.)
        for ((name, _), value) in self.fields.iter().zip(args) {
            drop(super::ast_mod::store(inst, name, value.clone()));
        }
        for ((_, value), name) in kwargs.iter().zip(names) {
            drop(super::ast_mod::store(inst, name?, value.clone()));
        }
        for ((name, missing), given) in self.fields.iter().zip(given) {
            let value = match missing {
                _ if given => continue,
                Missing::Warns | Missing::Absent => continue,
                Missing::List => Object::new_list(Vec::new()),
                Missing::Load => self.load.clone(),
            };
            drop(super::ast_mod::store(inst, name, value));
        }
        Some(node)
    }

    fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|(f, _)| **f == *name)
    }

    fn call(&self, args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        let [Object::Type(cls), rest @ ..] = args else {
            return Err(type_error("a node class is needed"));
        };
        if let Some(node) = self.make(cls, rest, kwargs) {
            return Ok(node);
        }
        let Some(vm) = crate::vm_singletons::current_interpreter_ptr() else {
            return Err(runtime_error("no running interpreter"));
        };
        let mut kw = DictData::default();
        for (name, value) in kwargs {
            kw.insert(DictKey(Object::from_str(name.as_str())), value.clone());
        }
        let args = [
            args[0].clone(),
            Object::new_tuple(rest.to_vec()),
            crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(kw)))),
        ];
        // SAFETY: published by the frame that called this native.
        let vm = unsafe { &mut *vm };
        let globals = vm.builtins_dict();
        vm.call(&self.any, &args, &[], &globals)
    }
}

/// `_ast._construct_with(cls, new, init, missing, load, any)`: have calls of
/// the node class `cls` construct natively, if its `__new__` and `__init__`
/// are `ast.AST`'s own, `new` and `init`. `missing` has a number for each of
/// its fields (see [`Missing`]).
pub(super) fn construct_with(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls), new, init, Object::Tuple(missing), load, any] = args else {
        return Err(type_error("a node class and its fields are needed"));
    };
    if let Some(shape) = shape_of(cls, new, init, missing, load, any) {
        let shape = Rc::new(shape);
        let with_keywords = shape.clone();
        let make = Rc::new(BuiltinFn {
            name: "ast_node",
            binds_instance: true,
            call: Box::new(move |args| shape.call(args, &[])),
            call_kw: Some(Box::new(move |args, kw| with_keywords.call(args, kw))),
        });
        // (Once: a class that changes later is the Python code's.)
        if cls.native_ctor.set(make).is_ok() {
            cls.native_ctor_ver.set(cls.attr_version.stamp());
        }
    }
    Ok(Object::None)
}

fn shape_of(
    cls: &Rc<TypeObject>,
    new: &Object,
    init: &Object,
    missing: &[Object],
    load: &Object,
    any: &Object,
) -> Option<Shape> {
    let names = |name: &str| -> Option<Vec<SharedStr>> {
        let Some(Object::Tuple(names)) = cls.lookup(name) else {
            return None;
        };
        names
            .iter()
            .map(|n| match n {
                Object::Str(n) if plain_store(cls, n) => match crate::stdlib::sys::intern_name(n) {
                    Object::Str(key) => Some(key),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    };
    if !super::ast_mod::Direct::eligible(cls, new)
        || !cls.metaclass_is_type()
        || !cls.lookup("__init__")?.is_same(init)
        || !crate::vm_singletons::current_interpreter_ptr().is_some_and(|vm| {
            // SAFETY: published by the frame that called this native.
            unsafe { &*vm }.instance_plan(cls).object_new_plain
        })
    {
        return None;
    }
    let fields = names("_fields")?;
    if fields.len() != missing.len() || fields.len() > MOST {
        return None;
    }
    let missing = missing.iter().map(|m| match m {
        Object::Int(1) => Missing::Absent,
        Object::Int(2) => Missing::List,
        Object::Int(3) => Missing::Load,
        _ => Missing::Warns,
    });
    Some(Shape {
        fields: fields.into_iter().zip(missing).collect(),
        attributes: names("_attributes")?,
        load: load.clone(),
        any: any.clone(),
    })
}

/// Whether storing `name` on an instance of `cls` is the plain store.
pub(super) fn plain_store(cls: &TypeObject, name: &str) -> bool {
    !matches!(name, "__class__" | "__dict__")
        && matches!(
            cls.lookup(name),
            None | Some(
                Object::None | Object::Bool(_) | Object::Int(_) | Object::Str(_) | Object::Tuple(_)
            )
        )
}
