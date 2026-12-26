//! `_weave_enum`: native steps of `enum`'s class construction.
//!
//! `EnumDict.__setitem__` and `_proto_member.__set_name__` run once per
//! member of every enumeration a program or its imports define. The two
//! steps here do the same for an ordinary member: a name that is no
//! private, sunder or dunder one with a plain scalar value, in a class
//! that `EnumType` itself makes and that neither builds nor sets up its
//! members in its own way. Each answers false, having changed nothing, for
//! any other, and the Python code then does it.

use crate::builtin_types::builtin_types;
use crate::error::RuntimeError;
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, LeafNameProbe, Object, PyModule};
use crate::sync::{Rc, RefCell};
use crate::types::TypeObject;

/// A value whose class has no descriptor method, that is no class and no
/// `enum` helper, and that hashes and compares without Python code.
fn scalar(value: &Object) -> bool {
    match value {
        Object::Int(_)
        | Object::Long(_)
        | Object::Str(_)
        | Object::Bytes(_)
        | Object::Bool(_)
        | Object::None => true,
        // (A NaN is unlike itself.)
        Object::Float(f) => !f.is_nan(),
        _ => false,
    }
}

fn plain_value(value: &Object) -> bool {
    match value {
        Object::Tuple(items) => items.iter().all(scalar),
        _ => scalar(value),
    }
}

/// `_plain_member(cls_name, key, value)`: whether `EnumDict` records `key`
/// as a member without a look at more than its two member tables.
fn plain_member(args: &[Object]) -> Result<Object, RuntimeError> {
    let [cls_name, Object::Str(key), value] = args else {
        return Ok(Object::Bool(false));
    };
    let private = match cls_name {
        Object::None => false,
        // `_is_private`: `_Class__name`.
        Object::Str(cls_name) => key
            .strip_prefix('_')
            .and_then(|rest| rest.strip_prefix(&**cls_name))
            .is_some_and(|rest| rest.starts_with("__")),
        _ => return Ok(Object::Bool(false)),
    };
    // (Every sunder and dunder name begins and ends with an underscore.)
    let reserved = private || key.is_empty() || (key.starts_with('_') && key.ends_with('_'));
    Ok(Object::Bool(!reserved && plain_value(value)))
}

/// `cls.__dict__[name]`.
fn own(cls: &TypeObject, name: &str) -> Option<Object> {
    let probe = LeafNameProbe::new(name, crate::object::py_str_hash(name));
    cls.dict.borrow().get(&probe).cloned()
}

fn unwrapped(value: Object) -> Object {
    match value {
        Object::StaticMethod(inner) => inner.func(),
        value => value,
    }
}

/// How a class's plain members are made.
enum Maker {
    /// `object.__new__(cls)`, and `_value_` is the value as given.
    Object,
    /// `int.__new__(cls, value)` or `str.__new__(cls, value)`.
    Scalar,
}

/// What the class's own tables hold.
struct Tables {
    names: Rc<RefCell<Vec<Object>>>,
    members: Rc<RefCell<DictData>>,
    by_value: Rc<RefCell<DictData>>,
    hashable: Rc<RefCell<Vec<Object>>>,
}

fn tables(cls: &TypeObject) -> Option<Tables> {
    let list = |name| match own(cls, name) {
        Some(Object::List(items)) => Some(items),
        _ => None,
    };
    let dict = |name| match own(cls, name) {
        Some(Object::Dict(items)) => Some(items),
        _ => None,
    };
    Some(Tables {
        names: list("_member_names_")?,
        members: dict("_member_map_")?,
        by_value: dict("_value2member_map_")?,
        hashable: list("_hashable_values_")?,
    })
}

fn maker(cls: &TypeObject, value: &Object) -> Option<Maker> {
    let bt = builtin_types();
    let Some(Object::Type(member_type)) = cls.lookup("_member_type_") else {
        return None;
    };
    let new = unwrapped(cls.lookup("_new_member_")?);
    let made_by = |ty: &Rc<TypeObject>| {
        ty.lookup("__new__")
            .is_some_and(|own| unwrapped(own).is_same(&new))
    };
    match cls.lookup("_use_args_")? {
        Object::Bool(false) if Rc::ptr_eq(&member_type, &bt.object_) => {
            made_by(&bt.object_).then_some(Maker::Object)
        }
        Object::Bool(true) => {
            let known = match value {
                Object::Int(_) => &bt.int_,
                Object::Str(_) => &bt.str_,
                _ => return None,
            };
            (Rc::ptr_eq(&member_type, known) && made_by(known)).then_some(Maker::Scalar)
        }
        _ => None,
    }
}

/// What one plain member takes, looked up while nothing has changed yet.
struct Plan {
    maker: Maker,
    /// The member that already has this value, which the new one aliases.
    known: Option<Object>,
    /// A flag's value and the class's masks with it.
    bits: Option<(i64, i64, i64)>,
}

/// `name = value` as a plain member of `cls`, or `None` where the Python
/// code has to look at it.
fn plan(
    cls: &Rc<TypeObject>,
    name: &Object,
    value: &Object,
    tables: &Tables,
    flag: &Rc<TypeObject>,
) -> Option<Plan> {
    let Object::Str(text) = name else {
        return None;
    };
    if !plain_value(value) {
        return None;
    }
    let maker = maker(cls, value)?;
    // A base with an attribute of the member's name needs a redirect.
    let shadowed = cls
        .mro
        .borrow()
        .iter()
        .skip(1)
        .any(|base| own(base, text).is_some());
    if shadowed || tables.members.borrow().contains_key(&DictKey(name.clone())) {
        return None;
    }
    let bits = if cls.is_subclass_of(flag) {
        match (value, own(cls, "_flag_mask_")?, own(cls, "_singles_mask_")?) {
            (
                Object::Int(value @ 0..=0x3fff_ffff_ffff_ffff),
                Object::Int(mask @ 0..=0x3fff_ffff_ffff_ffff),
                Object::Int(singles),
            ) => Some((*value, mask | value, singles)),
            _ => return None,
        }
    } else {
        None
    };
    // (A key of another kind may need Python code to compare.)
    let probe = crate::object::LeafProbe::new(value)?;
    let known = tables.by_value.borrow().get(&probe).cloned();
    if known.is_none() && !probe.miss_is_exact() {
        return None;
    }
    Some(Plan { maker, known, bits })
}

/// A new instance as `_new_member_` makes one. Once it has `made` one,
/// only class attributes change, which no step of `object.__new__` or
/// `int.__new__` looks at.
fn make(
    interp: &mut crate::Interpreter,
    cls: &Rc<TypeObject>,
    new: &Object,
    value: &Object,
    maker: &Maker,
    made: &mut bool,
) -> Result<Object, RuntimeError> {
    let class = Object::Type(cls.clone());
    let again = std::mem::replace(made, true);
    match maker {
        Maker::Object if again => Ok(crate::builtin_types::plain_instance(cls.clone())),
        Maker::Object => interp.call_object(new.clone(), &[class], &[]),
        Maker::Scalar if again => {
            let inst = Object::Instance(Rc::new(crate::types::PyInstance::with_native(
                cls.clone(),
                value.clone(),
            )));
            crate::gc_trace::track(&inst);
            Ok(inst)
        }
        Maker::Scalar => interp.call_object(new.clone(), &[class, value.clone()], &[]),
    }
}

/// The steps of `_proto_member.__set_name__` and `EnumType._add_member_`.
#[allow(clippy::too_many_arguments)]
fn settle(
    interp: &mut crate::Interpreter,
    cls: &Rc<TypeObject>,
    new: &Object,
    name: &Object,
    value: &Object,
    tables: &Tables,
    plan: Plan,
    made: &mut bool,
) -> Result<(), RuntimeError> {
    let Object::Str(text) = name else {
        return Ok(());
    };
    interp.type_delattr_default(cls, text)?;
    let class = Object::Type(cls.clone());
    let mut member = make(interp, cls, new, value, &plan.maker, made)?;
    let order = tables.names.borrow().len() as i64;
    for (attribute, value) in [
        ("_value_", value.clone()),
        ("_name_", name.clone()),
        ("__objclass__", class),
        ("_sort_order_", Object::Int(order)),
    ] {
        interp.generic_setattr_public(&member, attribute, Some(value))?;
    }
    let mut single = true;
    if let Some((value, mask, singles)) = plan.bits {
        interp.type_setattr_default(cls, "_flag_mask_", Object::Int(mask))?;
        single = value != 0 && value & (value - 1) == 0;
        if single {
            interp.type_setattr_default(cls, "_singles_mask_", Object::Int(singles | value))?;
        }
        let all = (1i64 << (64 - mask.leading_zeros())) - 1;
        interp.type_setattr_default(cls, "_all_bits_", Object::Int(all))?;
    }
    match plan.known {
        Some(canonical) => member = canonical,
        None => {
            if single {
                tables.names.borrow_mut().push(name.clone());
            }
            tables
                .by_value
                .borrow_mut()
                .insert(DictKey(value.clone()), member.clone());
            tables.hashable.borrow_mut().push(value.clone());
        }
    }
    interp.type_setattr_default(cls, text, member.clone())?;
    tables
        .members
        .borrow_mut()
        .insert(DictKey(name.clone()), member);
    Ok(())
}

/// `_settle_member(proto, enum_class, name, EnumType, Enum, Flag)`: the
/// whole of `_proto_member.__set_name__`, for this member and for the run of
/// plain ones after it in the class's namespace, whose own `__set_name__`
/// calls come next. Those find their value gone, which says so.
fn settle_member(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Instance(proto), Object::Type(cls), name, Object::Type(enum_type), Object::Type(enum_), Object::Type(flag)] =
        args
    else {
        return Ok(Object::Bool(false));
    };
    let Some(value) = proto.attr_get_str("value") else {
        return Ok(Object::Bool(true));
    };
    if !plain_value(&value)
        || crate::gil::free_threading_enabled()
        || crate::object::exotic_str_keys_possible()
        || cls.immutable.get()
        || !Rc::ptr_eq(&cls.metaclass_or_type(), enum_type)
        || !crate::Interpreter::default_getattribute(cls)
        || cls.lookup("__getattr__").is_some()
        || !crate::Interpreter::default_setattr(cls)
    {
        return Ok(Object::Bool(false));
    }
    let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() else {
        return Ok(Object::Bool(false));
    };
    // `__init__` is `object`'s (`Enum` defines none), which takes the
    // arguments and does nothing beside `Enum`'s own `__new__`, and no
    // class has an attribute in the way of the four stores.
    let plain_init = own(enum_, "__new__").is_some()
        && match (
            cls.lookup("__init__"),
            builtin_types().object_.lookup("__init__"),
        ) {
            (Some(init), Some(own)) => init.is_same(&own),
            _ => false,
        };
    if !plain_init
        || ["_value_", "_name_", "__objclass__", "_sort_order_"]
            .iter()
            .any(|name| cls.lookup(name).is_some())
    {
        return Ok(Object::Bool(false));
    }
    let (Some(tables), Some(new)) = (tables(cls), cls.lookup("_new_member_")) else {
        return Ok(Object::Bool(false));
    };
    let new = unwrapped(new);
    let Some(first) = plan(cls, name, &value, &tables, flag) else {
        return Ok(Object::Bool(false));
    };
    // The run that follows: up to another kind of value with a hook of its
    // own, which may look at the members made so far.
    let proto_type = proto.cls();
    let mut run = Vec::new();
    {
        let dict = cls.dict.borrow();
        let mut entries = dict
            .iter()
            .skip_while(|(_, v)| !matches!(v, Object::Instance(inst) if Rc::ptr_eq(inst, proto)));
        entries.next();
        for (key, entry) in entries {
            let Object::Instance(inst) = entry else {
                continue;
            };
            let class = inst.cls();
            if !Rc::ptr_eq(&class, &proto_type) {
                if class.lookup("__set_name__").is_some() {
                    break;
                }
                continue;
            }
            match inst.attr_get_str("value") {
                Some(value) if plain_value(&value) => {
                    run.push((key.0.clone(), inst.clone(), value))
                }
                _ => break,
            }
        }
    }
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    let mut made = false;
    settle(interp, cls, &new, name, &value, &tables, first, &mut made)?;
    for (name, proto, value) in run {
        let Some(next) = plan(cls, &name, &value, &tables, flag) else {
            break;
        };
        settle(interp, cls, &new, &name, &value, &tables, next, &mut made)?;
        interp.generic_setattr_public(&Object::Instance(proto), "value", None)?;
    }
    Ok(Object::Bool(true))
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_weave_enum"),
        );
        for (name, call) in [
            (
                "_plain_member",
                plain_member as fn(&[Object]) -> Result<Object, RuntimeError>,
            ),
            ("_settle_member", settle_member),
        ] {
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name,
                    binds_instance: false,
                    call: Box::new(call),
                    call_kw: None,
                })),
            );
        }
    }
    Rc::new(PyModule {
        name: "_weave_enum".to_owned(),
        filename: None,
        dict,
    })
}
