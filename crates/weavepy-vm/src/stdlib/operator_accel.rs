//! The `_operator` accelerator module.
//!
//! WeavePy ships a pure-Python `operator` (`stdlib/python/operator_mod.py`)
//! whose function bodies are written in Python, guarded by
//! `from _operator import *`. CPython's real `operator.py` does the same and
//! relies on `_operator` being a **C** module: its functions are
//! `builtin_function_or_method`s, which (unlike a Python `def`) are *not*
//! descriptors and so do **not** bind `self` when stored as a class
//! attribute. The stdlib leans on this — e.g.
//! `glob._StringGlobber.concat_path = operator.add` then calls
//! `self.concat_path(path, text)` expecting `operator.add(path, text)`, not
//! `add(self, path, text)`. If `operator.add` were a plain Python function it
//! would bind `self` and raise "add() takes 2 positional arguments but 3 were
//! given".
//!
//! So we expose the operator surface here as non-binding native builtins that
//! delegate to the interpreter's own operation machinery (identical to what
//! the `BINARY_OP`/`COMPARE_OP`/`UNARY_OP` bytecodes do, dunders and all).
//! `_compare_digest` also lives here (constant-time compare for `hmac`).

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{type_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use weavepy_compiler::{BinOpKind, CompareKind, UnaryKind};

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_operator"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Operator interface."),
        );

        // Names exported, in declaration order, so `from _operator import *`
        // is deterministic (CPython's C module relies on dir() minus
        // underscores; we publish an explicit `__all__`).
        let mut names: Vec<Object> = Vec::new();

        macro_rules! reg {
            ($name:literal, $f:expr) => {{
                let f = Object::Builtin(Rc::new(BuiltinFn {
                    name: $name,
                    binds_instance: false,
                    call: crate::plain_args::call($name, $f),
                    call_kw: None,
                }));
                // Attribute `__module__ == "_operator"` (CPython's C module)
                // so `pickle` can round-trip `operator.<op>` — it resolves
                // `getattr(_operator, qualname) is obj`. Without this the
                // builtin would default to `"builtins"` and pickle would find
                // the unrelated builtin of the same name (e.g. `pow`).
                crate::descr_registry::register_module(&f, "_operator");
                d.insert(DictKey(Object::from_static($name)), f);
                names.push(Object::from_static($name));
            }};
        }

        // `_typing._idfunc` (CPython's METH_O identity, `NewType.__call__`):
        // a builtin, so not a descriptor, called with the argument alone.
        // `_typing` takes it from `_typing_idfunc()` (a builtin in this
        // module's namespace would be attributed to `_operator`).
        d.insert(
            DictKey(Object::from_static("_typing_idfunc")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "_typing_idfunc",
                binds_instance: false,
                call: Box::new(|_: &[Object]| Ok(typing_idfunc())),
                call_kw: None,
            })),
        );

        // -- binary arithmetic / bitwise --------------------------------
        reg!("add", |a| binary(a, BinOpKind::Add, "add"));
        reg!("sub", |a| binary(a, BinOpKind::Sub, "sub"));
        reg!("mul", |a| binary(a, BinOpKind::Mult, "mul"));
        reg!("truediv", |a| binary(a, BinOpKind::Div, "truediv"));
        reg!("floordiv", |a| binary(a, BinOpKind::FloorDiv, "floordiv"));
        reg!("mod", |a| binary(a, BinOpKind::Mod, "mod"));
        reg!("pow", |a| binary(a, BinOpKind::Pow, "pow"));
        reg!("lshift", |a| binary(a, BinOpKind::LShift, "lshift"));
        reg!("rshift", |a| binary(a, BinOpKind::RShift, "rshift"));
        reg!("and_", |a| binary(a, BinOpKind::BitAnd, "and_"));
        reg!("or_", |a| binary(a, BinOpKind::BitOr, "or_"));
        reg!("xor", |a| binary(a, BinOpKind::BitXor, "xor"));
        reg!("matmul", |a| binary(a, BinOpKind::MatMult, "matmul"));

        // -- sequence concatenation ---------------------------------------
        // CPython's `_operator.concat` is `PySequence_Concat` — the *left
        // slot* protocol, not the expression `a + b`: no `__radd__`
        // fallback, and a C type's real `sq_concat` runs even when it
        // only exists to raise (numpy's `array_concat`; RFC 0076 WS1,
        // test_shape_base.test_operator_concat).
        reg!("concat", op_concat);

        // -- in-place variants ------------------------------------------
        reg!("iadd", |a| inplace(a, BinOpKind::Add, "iadd"));
        reg!("isub", |a| inplace(a, BinOpKind::Sub, "isub"));
        reg!("imul", |a| inplace(a, BinOpKind::Mult, "imul"));
        reg!("itruediv", |a| inplace(a, BinOpKind::Div, "itruediv"));
        reg!("ifloordiv", |a| inplace(
            a,
            BinOpKind::FloorDiv,
            "ifloordiv"
        ));
        reg!("imod", |a| inplace(a, BinOpKind::Mod, "imod"));
        reg!("ipow", |a| inplace(a, BinOpKind::Pow, "ipow"));
        reg!("ilshift", |a| inplace(a, BinOpKind::LShift, "ilshift"));
        reg!("irshift", |a| inplace(a, BinOpKind::RShift, "irshift"));
        reg!("iand", |a| inplace(a, BinOpKind::BitAnd, "iand"));
        reg!("ior", |a| inplace(a, BinOpKind::BitOr, "ior"));
        reg!("ixor", |a| inplace(a, BinOpKind::BitXor, "ixor"));
        reg!("imatmul", |a| inplace(a, BinOpKind::MatMult, "imatmul"));

        // -- rich comparisons -------------------------------------------
        reg!("lt", |a| compare(a, CompareKind::Lt, "lt"));
        reg!("le", |a| compare(a, CompareKind::LtE, "le"));
        reg!("eq", |a| compare(a, CompareKind::Eq, "eq"));
        reg!("ne", |a| compare(a, CompareKind::NotEq, "ne"));
        reg!("gt", |a| compare(a, CompareKind::Gt, "gt"));
        reg!("ge", |a| compare(a, CompareKind::GtE, "ge"));

        // -- unary ------------------------------------------------------
        reg!("neg", |a| unary(a, UnaryKind::Neg, "neg"));
        reg!("pos", |a| unary(a, UnaryKind::Pos, "pos"));
        reg!("invert", |a| unary(a, UnaryKind::Invert, "invert"));
        reg!("inv", |a| unary(a, UnaryKind::Invert, "inv"));
        reg!("not_", op_not);
        reg!("truth", op_truth);
        reg!("is_", op_is);
        reg!("is_not", op_is_not);
        // (CPython's C module serves these too: the Python bodies of the
        // frozen `operator` cost a frame each, `operator.index(5)` twice
        // CPython's time.)
        reg!("is_none", |a| Ok(Object::Bool(matches!(
            one_arg(a, "is_none")?,
            Object::None
        ))));
        reg!("is_not_none", |a| Ok(Object::Bool(!matches!(
            one_arg(a, "is_not_none")?,
            Object::None
        ))));
        reg!("abs", |a| crate::builtins::b_abs(std::slice::from_ref(
            one_arg(a, "abs")?
        )));
        reg!("index", op_index);
        reg!("getitem", |a| {
            let (obj, key) = two_args(a, "getitem")?;
            with_interp(|interp| interp.subscr_get_public(obj, key))
        });
        reg!("setitem", |a| {
            let (obj, key, value) = match a {
                [obj, key, value] => (obj, key, value),
                _ => {
                    return Err(type_error(format!(
                        "setitem expected 3 arguments, got {}",
                        a.len()
                    )))
                }
            };
            with_interp(|interp| interp.subscr_set_public(obj, key, value.clone()))?;
            Ok(Object::None)
        });
        reg!("delitem", |a| {
            let (obj, key) = two_args(a, "delitem")?;
            with_interp(|interp| interp.subscr_del_public(obj, key))?;
            Ok(Object::None)
        });
        reg!("contains", |a| {
            let (container, item) = two_args(a, "contains")?;
            Ok(Object::Bool(with_interp(|interp| {
                interp.py_contains(container, item)
            })?))
        });

        d.insert(
            DictKey(Object::from_static("__all__")),
            Object::new_list(names),
        );

        // The arithmetic functions' leaf halves: two plain ints or floats
        // have no dunders, so the native arithmetic is the whole call (a
        // core-loop or compiled caller, and a `partial` over one, run it in
        // place). Anything else declines to the full body.
        for (name, fast) in BINARY_FAST.iter().chain(OTHER_FAST).chain(HELD_FAST) {
            if let Some(Object::Builtin(b)) = d.get(&crate::object::StrKey(name)) {
                crate::leaf_builtins::register_fast(b, *fast);
            }
        }

        // CPython's `attrgetter` / `itemgetter` / `methodcaller` are C types:
        // calling one pushes no Python frame. pandas'
        // `find_stack_level()`-based warnings count stack frames between the
        // warn site and the caller, so the pure-Python `__call__` of the
        // frozen `operator` module misattributes warnings (a
        // `<frozen operator>` frame where CPython has none). The frozen
        // module splices these natives in as `__call__`.
        type CallBox = Box<dyn Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync>;
        // The dotted-internal names display as `__call__`
        // (`builtin_display_name`) while keeping each function's
        // `__text_signature__` distinct (`builtin_text_signature`), so
        // `inspect.signature(attrgetter('a'))` reports CPython's `(obj, /)`.
        for (export, name, f) in [
            (
                "_attrgetter_call",
                ".attrgetter.__call__",
                Box::new(attrgetter_call) as CallBox,
            ),
            (
                "_itemgetter_call",
                ".itemgetter.__call__",
                Box::new(itemgetter_call) as CallBox,
            ),
            (
                "_methodcaller_call",
                ".methodcaller.__call__",
                Box::new(methodcaller_call) as CallBox,
            ),
        ] {
            let b = Rc::new(BuiltinFn {
                name,
                binds_instance: false,
                call: f,
                call_kw: None,
            });
            if name == ".itemgetter.__call__" {
                // Native containers subscripted by plain keys, in place.
                crate::leaf_builtins::register_fast(&b, itemgetter_fast);
            }
            if name == ".attrgetter.__call__" {
                // A plain attribute read that runs no code, in place.
                crate::leaf_builtins::register_fast(&b, attrgetter_fast);
            }
            if name == ".methodcaller.__call__" {
                // A native value's leaf method, in place.
                crate::leaf_builtins::register_fast(&b, methodcaller_fast);
            }
            d.insert(DictKey(Object::from_static(export)), Object::Builtin(b));
        }

        // Post-splice registration hook: `operator_mod.py` assigns the
        // natives above into the class dicts (`attrgetter.__call__ = …`)
        // and then calls this with the three classes. Tagging each
        // class's `__call__` as a Method descriptor makes it present as
        // CPython's `method_descriptor` — crucially giving it the
        // type-level `__get__` that `inspect._descriptor_get` uses to
        // bind it, so `inspect.signature(attrgetter('a'))` strips the
        // clinic `$self` and reports `(obj, /)`
        // (test_operator.test_attrgetter_signature and friends).
        let register_calls = Object::Builtin(Rc::new(BuiltinFn {
            name: "_register_call_descriptors",
            binds_instance: false,
            call: Box::new(|args: &[Object]| {
                for arg in args {
                    let Object::Type(cls) = arg else {
                        return Err(type_error(
                            "_register_call_descriptors: arguments must be classes",
                        ));
                    };
                    let call_obj = cls
                        .dict
                        .borrow()
                        .get(&DictKey(Object::from_static("__call__")))
                        .cloned();
                    if let Some(obj) = call_obj {
                        crate::descr_registry::register(
                            &obj,
                            crate::descr_registry::DescrKind::Method,
                            cls.clone(),
                            "__call__",
                            None,
                        );
                    }
                    register_getter_ctor(cls);
                }
                Ok(Object::None)
            }),
            call_kw: None,
        }));
        d.insert(
            DictKey(Object::from_static("_register_call_descriptors")),
            register_calls,
        );

        let compare_digest_fn = Object::Builtin(Rc::new(BuiltinFn {
            name: "_compare_digest",
            binds_instance: false,
            call: crate::plain_args::call("_compare_digest", compare_digest),
            call_kw: None,
        }));
        crate::descr_registry::register_module(&compare_digest_fn, "_operator");
        d.insert(
            DictKey(Object::from_static("_compare_digest")),
            compare_digest_fn,
        );
    }
    Rc::new(PyModule {
        name: "_operator".to_owned(),
        filename: None,
        dict,
    })
}

/// Borrow the active interpreter published on this thread by the dispatch
/// loop. Always present while a builtin runs.
fn with_interp<F, R>(f: F) -> Result<R, RuntimeError>
where
    F: FnOnce(&mut crate::Interpreter) -> Result<R, RuntimeError>,
{
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("_operator: no active interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    f(interp)
}

/// A getter object's stored field: its own slot (as CPython's C types
/// read their struct members), or the attribute when the instance has no
/// such slot.
fn field(
    interp: &mut crate::Interpreter,
    slf: &Object,
    name: &str,
) -> Result<Object, RuntimeError> {
    if let Object::Instance(inst) = slf {
        if let Some(v) = inst.slot_get(name) {
            return Ok(v);
        }
    }
    interp.load_attr_public(slf, name)
}

fn two_args<'a>(args: &'a [Object], name: &str) -> Result<(&'a Object, &'a Object), RuntimeError> {
    match (args.first(), args.get(1)) {
        (Some(a), Some(b)) if args.len() == 2 => Ok((a, b)),
        _ => Err(type_error(format!(
            "{name} expected 2 arguments, got {}",
            args.len()
        ))),
    }
}

fn one_arg<'a>(args: &'a [Object], name: &str) -> Result<&'a Object, RuntimeError> {
    match args.first() {
        Some(a) if args.len() == 1 => Ok(a),
        _ => Err(type_error(format!(
            "{name} expected 1 argument, got {}",
            args.len()
        ))),
    }
}

/// `operator`'s binary arithmetic over two plain ints or floats (see
/// [`binary`]); `None` for any other operands.
#[inline(always)]
fn binary_fast(args: &[Object], op: BinOpKind) -> Option<Result<Object, RuntimeError>> {
    use BinOpKind as B;
    match args {
        // The commonest shapes without the general operation's promotions.
        [Object::Int(x), Object::Int(y)] => {
            let r = match op {
                B::Add => x.checked_add(*y),
                B::Sub => x.checked_sub(*y),
                B::Mult => x.checked_mul(*y),
                B::BitAnd => Some(x & y),
                B::BitOr => Some(x | y),
                B::BitXor => Some(x ^ y),
                _ => None,
            };
            Some(match r {
                Some(v) => Ok(Object::Int(v)),
                None => crate::binary_op(&args[0], &args[1], op),
            })
        }
        [Object::Float(x), Object::Float(y)] if matches!(op, B::Add | B::Sub | B::Mult) => {
            Some(Ok(Object::Float(match op {
                B::Add => x + y,
                B::Sub => x - y,
                _ => x * y,
            })))
        }
        [a @ (Object::Int(_) | Object::Float(_)), b @ (Object::Int(_) | Object::Float(_))] => {
            Some(crate::binary_op(a, b, op))
        }
        // `reduce(operator.add, strs)`: one allocation, no code run (a
        // `str` owns no objects).
        [Object::Str(x), Object::Str(y)] if matches!(op, B::Add) => Some(Ok(Object::Str(
            crate::shared_value::SharedStr::concat_pair(x, y),
        ))),
        _ => None,
    }
}

/// The leaf halves of [`binary`]'s functions, by name.
const BINARY_FAST: &[(&str, crate::leaf_builtins::Fast)] = &[
    ("add", |a| binary_fast(a, BinOpKind::Add)),
    ("sub", |a| binary_fast(a, BinOpKind::Sub)),
    ("mul", |a| binary_fast(a, BinOpKind::Mult)),
    ("truediv", |a| binary_fast(a, BinOpKind::Div)),
    ("floordiv", |a| binary_fast(a, BinOpKind::FloorDiv)),
    ("mod", |a| binary_fast(a, BinOpKind::Mod)),
    ("pow", |a| binary_fast(a, BinOpKind::Pow)),
    ("lshift", |a| binary_fast(a, BinOpKind::LShift)),
    ("rshift", |a| binary_fast(a, BinOpKind::RShift)),
    ("and_", |a| binary_fast(a, BinOpKind::BitAnd)),
    ("or_", |a| binary_fast(a, BinOpKind::BitOr)),
    ("xor", |a| binary_fast(a, BinOpKind::BitXor)),
];

/// The leaf halves of the unary and comparison functions: a plain int or
/// float operand has no dunders, so the native operation is the whole call
/// (`sorted(xs, key=operator.neg)` computes its keys in place).
const OTHER_FAST: &[(&str, crate::leaf_builtins::Fast)] = &[
    ("neg", |a| unary_fast(a, UnaryKind::Neg)),
    ("pos", |a| unary_fast(a, UnaryKind::Pos)),
    ("invert", |a| unary_fast(a, UnaryKind::Invert)),
    ("inv", |a| unary_fast(a, UnaryKind::Invert)),
    ("lt", |a| compare_fast(a, CompareKind::Lt)),
    ("le", |a| compare_fast(a, CompareKind::LtE)),
    ("eq", |a| compare_fast(a, CompareKind::Eq)),
    ("ne", |a| compare_fast(a, CompareKind::NotEq)),
    ("gt", |a| compare_fast(a, CompareKind::Gt)),
    ("ge", |a| compare_fast(a, CompareKind::GtE)),
];

/// Leaf halves whose result may be a value the arguments hold (an item, the
/// argument itself), so not among [`fast_halves`]' fresh results.
const HELD_FAST: &[(&str, crate::leaf_builtins::Fast)] = &[
    ("index", index_fast),
    ("getitem", getitem_fast),
    ("contains", contains_fast),
    ("is_none", |a| match a {
        [x] => Some(Ok(Object::Bool(matches!(x, Object::None)))),
        _ => None,
    }),
    ("is_not_none", |a| match a {
        [x] => Some(Ok(Object::Bool(!matches!(x, Object::None)))),
        _ => None,
    }),
];

/// `operator.index` of an int (the argument itself) or a bool (its exact
/// int), as `PyNumber_Index` returns them.
fn index_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [x @ (Object::Int(_) | Object::Long(_))] => Some(Ok(x.clone())),
        [Object::Bool(b)] => Some(Ok(Object::Int(i64::from(*b)))),
        _ => None,
    }
}

/// `operator.getitem` of a list or tuple by a plain int in range, or of a
/// dict by a key whose hash and equality run no code that it holds; any
/// other shape (a miss included) declines to the full body.
fn getitem_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [obj, item] = args else {
        return None;
    };
    let index = |len: usize| -> Option<usize> {
        let Object::Int(i) = item else {
            return None;
        };
        let len = len as i64;
        let k = if *i < 0 { i + len } else { *i };
        (0..len).contains(&k).then_some(k as usize)
    };
    Some(Ok(match obj {
        Object::Tuple(t) => t.get(index(t.len())?).cloned()?,
        Object::List(l) => {
            // SAFETY: a view that ends with the clone, running no code.
            let v = unsafe { l.peek() }?;
            v.get(index(v.len())?).cloned()?
        }
        Object::Dict(d) if !matches!(item, Object::Instance(_)) => {
            let probe = crate::object::LeafProbe::new(item)?;
            // SAFETY: as above.
            unsafe { d.peek() }?.get(&probe).cloned()?
        }
        _ => return None,
    }))
}

/// `operator.contains` of a dict, set or frozenset by a key whose hash and
/// equality run no code.
fn contains_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [container, item] = args else {
        return None;
    };
    crate::Interpreter::contains_hot(container, item).map(|b| Ok(Object::Bool(b)))
}

/// `operator.index(a)`, as `PyNumber_Index`: an exact int is its own
/// index and any other int (a bool, a subclass's instance) its exact
/// value; anything else is its type's `__index__` called, whose result
/// must be an int (a strict subclass's warned of and unwrapped).
fn op_index(args: &[Object]) -> Result<Object, RuntimeError> {
    let a = one_arg(args, "index")?;
    match a {
        Object::Int(_) | Object::Long(_) => return Ok(a.clone()),
        Object::Bool(b) => return Ok(Object::Int(i64::from(*b))),
        Object::Instance(inst) => match inst.native.get() {
            Some(v @ (Object::Int(_) | Object::Long(_))) => return Ok(v.clone()),
            Some(Object::Bool(b)) => return Ok(Object::Int(i64::from(*b))),
            _ => {}
        },
        _ => {}
    }
    with_interp(|interp| {
        let cls = Object::Type(crate::builtins::class_of(a));
        let Ok(m) = interp.load_attr_public(&cls, "__index__") else {
            return Err(type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                a.type_name_owned()
            )));
        };
        let globals = interp.builtins_dict();
        let r = interp.call_object_with_globals(&m, std::slice::from_ref(a), &[], &globals)?;
        let strict_sub = match &r {
            Object::Int(_) | Object::Long(_) => return Ok(r),
            Object::Bool(_) => true,
            Object::Instance(inst) => matches!(
                inst.native.get(),
                Some(Object::Int(_) | Object::Long(_) | Object::Bool(_))
            ),
            _ => false,
        };
        if !strict_sub {
            return Err(type_error(format!(
                "__index__ returned non-int (type {})",
                r.type_name_owned()
            )));
        }
        interp.warn_deprecation_from_builtin(format!(
            "__index__ returned non-int (type {}).  The ability to return an \
             instance of a strict subclass of int is deprecated, and may be \
             removed in a future version of Python.",
            r.type_name_owned()
        ))?;
        Ok(match &r {
            Object::Bool(b) => Object::Int(i64::from(*b)),
            Object::Instance(inst) => match inst.native.get() {
                Some(Object::Bool(b)) => Object::Int(i64::from(*b)),
                Some(v) => v.clone(),
                None => r.clone(),
            },
            _ => r.clone(),
        })
    })
}

fn unary_fast(args: &[Object], op: UnaryKind) -> Option<Result<Object, RuntimeError>> {
    Some(Ok(match (args, op) {
        ([Object::Int(x)], UnaryKind::Neg) => Object::Int(x.checked_neg()?),
        ([Object::Int(x)], UnaryKind::Pos) => Object::Int(*x),
        ([Object::Int(x)], UnaryKind::Invert) => Object::Int(!x),
        ([Object::Float(x)], UnaryKind::Neg) => Object::Float(-x),
        ([Object::Float(x)], UnaryKind::Pos) => Object::Float(*x),
        _ => return None,
    }))
}

fn compare_fast(args: &[Object], op: CompareKind) -> Option<Result<Object, RuntimeError>> {
    use std::cmp::Ordering;
    let ord = match args {
        [Object::Int(x), Object::Int(y)] => Some(x.cmp(y)),
        [Object::Float(x), Object::Float(y)] => x.partial_cmp(y),
        _ => return None,
    };
    let r = match op {
        CompareKind::Lt => ord == Some(Ordering::Less),
        CompareKind::LtE => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        CompareKind::Eq => ord == Some(Ordering::Equal),
        // (NaN is unequal to everything, itself included.)
        CompareKind::NotEq => ord != Some(Ordering::Equal),
        CompareKind::Gt => ord == Some(Ordering::Greater),
        CompareKind::GtE => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
    };
    Some(Ok(Object::Bool(r)))
}

/// The module's fast halves, which read their arguments and build a fresh
/// result (see `pure_fast_half`).
pub(crate) fn fast_halves() -> impl Iterator<Item = crate::leaf_builtins::Fast> {
    BINARY_FAST.iter().chain(OTHER_FAST).map(|&(_, p)| p)
}

fn binary(args: &[Object], op: BinOpKind, name: &str) -> Result<Object, RuntimeError> {
    let (a, b) = two_args(args, name)?;
    // Plain ints and floats have no dunders to dispatch: the native
    // arithmetic the `BINARY_OP` handler ends in.
    let plain = |o: &Object| matches!(o, Object::Int(_) | Object::Float(_));
    if plain(a) && plain(b) && !matches!(op, BinOpKind::MatMult) {
        return crate::binary_op(a, b, op);
    }
    with_interp(|interp| interp.op_binary(a, b, op))
}

fn inplace(args: &[Object], op: BinOpKind, name: &str) -> Result<Object, RuntimeError> {
    let (a, b) = two_args(args, name)?;
    with_interp(|interp| interp.op_inplace(a, b, op))
}

fn compare(args: &[Object], op: CompareKind, name: &str) -> Result<Object, RuntimeError> {
    let (a, b) = two_args(args, name)?;
    // `operator.gt(a, b)` is the *expression* `a > b`, not `bool(a > b)`: it
    // must return the raw rich-comparison result, so a foreign object (a numpy
    // `ndarray`) yields its element-wise bool array rather than a coerced
    // scalar. pandas' `comparison_op` dispatches `Series > x` through
    // `operator.gt`; a scalar result there makes pandas treat the whole
    // comparison as invalid (`invalid_comparison`) and boolean masks break.
    with_interp(|interp| interp.rich_compare_public(a, b, op))
}

fn unary(args: &[Object], op: UnaryKind, name: &str) -> Result<Object, RuntimeError> {
    let a = one_arg(args, name)?;
    with_interp(|interp| interp.op_unary(a, op))
}

fn op_not(args: &[Object]) -> Result<Object, RuntimeError> {
    let a = one_arg(args, "not_")?;
    Ok(Object::Bool(!with_interp(|interp| interp.op_truth(a))?))
}

fn op_truth(args: &[Object]) -> Result<Object, RuntimeError> {
    let a = one_arg(args, "truth")?;
    Ok(Object::Bool(with_interp(|interp| interp.op_truth(a))?))
}

/// `operator.concat` — `PySequence_Concat` semantics (see the `reg!`
/// site). Native sequences take the VM's left-slot concat directly;
/// C-typed operands (foreign objects, instances wearing a real C type)
/// go through the cpyext bridge so an extension's `sq_concat` slot
/// runs; everything else is CPython's "can't be concatenated".
fn op_concat(args: &[Object]) -> Result<Object, RuntimeError> {
    let (a, b) = two_args(args, "concat")?;
    match a {
        Object::List(_)
        | Object::Tuple(_)
        | Object::Str(_)
        | Object::WStr(_)
        | Object::Bytes(_)
        | Object::ByteArray(_) => crate::sequence_concat_native(a, b),
        Object::Foreign(_) | Object::Instance(_) if crate::foreign::has_seq_concat() => {
            crate::foreign::seq_concat(a, b)
        }
        // No bridge (pure-VM build): a user class defining `__getitem__`
        // is a sequence, so the `nb_add` fallback applies; anything else
        // can't be concatenated (CPython `PySequence_Concat`'s tail).
        Object::Instance(inst) if inst.cls().lookup("__getitem__").is_some() => {
            with_interp(|interp| interp.op_binary(a, b, BinOpKind::Add))
        }
        _ => Err(type_error(format!(
            "'{}' object can't be concatenated",
            a.type_name_owned()
        ))),
    }
}

fn op_is(args: &[Object]) -> Result<Object, RuntimeError> {
    let (a, b) = two_args(args, "is_")?;
    Ok(Object::Bool(a.is_same(b)))
}

fn op_is_not(args: &[Object]) -> Result<Object, RuntimeError> {
    let (a, b) = two_args(args, "is_not")?;
    Ok(Object::Bool(!a.is_same(b)))
}

/// `attrgetter.__call__(self, obj, /)` without a Python frame. Reads the
/// stored `_attrs` tuple and traverses each (possibly dotted) attribute
/// path through the interpreter's attribute machinery.
fn attrgetter_call(args: &[Object]) -> Result<Object, RuntimeError> {
    let (slf, obj) = two_args(args, "attrgetter.__call__")?;
    with_interp(|interp| {
        let attrs = field(interp, slf, "_attrs")?;
        let Object::Tuple(attrs) = &attrs else {
            return Err(type_error("attrgetter '_attrs' must be a tuple"));
        };
        let mut results = Vec::with_capacity(attrs.len());
        for attr in attrs.iter() {
            let Some(Object::Str(path)) = crate::builtins::text_of(attr) else {
                return Err(type_error("attribute name must be a string"));
            };
            let mut cur = obj.clone();
            for name in path.split('.') {
                cur = interp.load_attr_public(&cur, name)?;
            }
            results.push(cur);
        }
        if results.len() == 1 {
            Ok(results.pop().expect("one result"))
        } else {
            Ok(Object::new_tuple(results))
        }
    })
}

/// `itemgetter.__call__(self, obj, /)` without a Python frame. Subscripts
/// `obj` with each stored item through the interpreter (dunders and all).
fn itemgetter_call(args: &[Object]) -> Result<Object, RuntimeError> {
    let (slf, obj) = two_args(args, "itemgetter.__call__")?;
    with_interp(|interp| {
        let items = field(interp, slf, "_items")?;
        let Object::Tuple(items) = &items else {
            return Err(type_error("itemgetter '_items' must be a tuple"));
        };
        let mut results = Vec::with_capacity(items.len());
        for item in items.iter() {
            results.push(interp.subscr_get_public(obj, item)?);
        }
        if results.len() == 1 {
            Ok(results.pop().expect("one result"))
        } else {
            Ok(Object::new_tuple(results))
        }
    })
}

/// `attrgetter.__call__`'s leaf half: each attribute name (a dotted one step
/// by step) read off the operand as `getattr(obj, name)`'s leaf reads it
/// (an instance's own value, a class function bound, a plain class value,
/// a named tuple's field) when that runs no code: the one value, or the
/// tuple of several. Anything else declines to the full body, nothing
/// having run.
fn attrgetter_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst), obj] = args else {
        return None;
    };
    // SAFETY: a view that ends with the reads, which run no code (so
    // nothing can rebind the getter's names meanwhile).
    let Object::Tuple(attrs) = unsafe { inst.slots.peek() }?.get_hinted(0, "_attrs")? else {
        return None;
    };
    // A named tuple's fields, at the positions remembered for this
    // getter's names and the class's version.
    if let Some(v) = field_memo_read(attrs, obj) {
        return Some(Ok(v));
    }
    // (Names are short: a plain scan beats `memchr`'s set-up.)
    let dotless = |name: &Object| matches!(name, Object::Str(s) if !s.as_bytes().contains(&b'.'));
    match &attrs[..] {
        [name] if dotless(name) => crate::Interpreter::leaf_getattr_value(obj, name)
            .or_else(|| crate::Interpreter::leaf_getattr_property_here(obj, name))
            .map(Ok),
        [a, b] if dotless(a) && dotless(b) => {
            let x = crate::Interpreter::leaf_getattr_value(obj, a)?;
            let y = crate::Interpreter::leaf_getattr_value(obj, b)?;
            Some(Ok(Object::new_tuple_array([x, y])))
        }
        names if !names.is_empty() && names.iter().all(dotless) => names
            .iter()
            .map(|name| crate::Interpreter::leaf_getattr_value(obj, name))
            .collect::<Option<Vec<Object>>>()
            .map(|values| Ok(Object::new_tuple(values))),
        // A dotted name (`attrgetter("a.b")`): each step read in turn, its
        // name interned as the full call's `getattr` would see it.
        [name] => dotted_value(obj, name).map(Ok),
        names => names
            .iter()
            .map(|name| dotted_value(obj, name))
            .collect::<Option<Vec<Object>>>()
            .map(|values| Ok(Object::new_tuple(values))),
    }
}

/// A remembered resolution of an `attrgetter`'s names on a named tuple
/// class: the getter's names (held, so the tuple's address stays its
/// own), the class's version, and each name's field position.
struct FieldMemo {
    attrs: Object,
    ver: u64,
    ix: [u16; 4],
    n: u8,
}

std::thread_local! {
    /// [`FieldMemo`]s by the names' address, direct-mapped.
    static FIELD_MEMO: std::cell::RefCell<[Option<FieldMemo>; 4]> =
        const { std::cell::RefCell::new([const { None }; 4]) };
}

/// `attrgetter(*names)(obj)` of an exact named tuple's instance `obj`
/// (default attribute access, each name a field's `_tuplegetter`): its
/// fields, from the positions [`FIELD_MEMO`] remembers for `attrs` at the
/// class's version (resolved and remembered on a miss, as
/// `Interpreter::leaf_getattr_value` finds each). `None` for anything
/// else.
fn field_memo_read(attrs: &crate::tuple_storage::SharedTuple, obj: &Object) -> Option<Object> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    let Some(Object::Tuple(items)) = inst.native.get() else {
        return None;
    };
    let cls = inst.cls_raw();
    if attrs.is_empty()
        || attrs.len() > 4
        || cls.native_kind.get() != 0
        || crate::object::exotic_str_keys_possible()
    {
        return None;
    }
    let at = attrs.as_ptr() as usize;
    let slot = (at >> 4) & 3;
    let ver = cls.attr_version.peek().key();
    let pick = |ix: &[u16]| -> Option<Object> {
        Some(match ix {
            [i] => crate::clone_hot(items.get(usize::from(*i))?),
            ix => Object::new_tuple(
                ix.iter()
                    .map(|i| items.get(usize::from(*i)).map(crate::clone_hot))
                    .collect::<Option<Vec<_>>>()?,
            ),
        })
    };
    let hit = FIELD_MEMO
        .try_with(|m| {
            let m = m.try_borrow().ok()?;
            let e = m[slot].as_ref()?;
            let same = matches!(&e.attrs, Object::Tuple(t) if t.as_ptr() as usize == at);
            (same && e.ver == ver).then(|| (e.ix, e.n))
        })
        .ok()
        .flatten();
    if let Some((ix, n)) = hit {
        return pick(&ix[..usize::from(n)]);
    }
    if !crate::Interpreter::default_getattribute(cls) {
        return None;
    }
    let mut ix = [0u16; 4];
    for (k, name) in attrs.iter().enumerate() {
        let Object::Str(s) = name else {
            return None;
        };
        if s.starts_with('_') || s.as_bytes().contains(&b'.') {
            return None;
        }
        let Some(Object::Instance(g)) = cls.lookup(s) else {
            return None;
        };
        ix[k] = u16::try_from(crate::stdlib::collections_native::tuplegetter_index(&g)?).ok()?;
    }
    let n = attrs.len() as u8;
    let ver = cls.attr_version.get();
    let _ = FIELD_MEMO.try_with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            let old = m[slot].replace(FieldMemo {
                attrs: Object::Tuple(attrs.clone()),
                ver,
                ix,
                n,
            });
            drop(m);
            drop(old);
        }
    });
    pick(&ix[..usize::from(n)])
}

/// `obj.a.b...` of the dotted `name` as [`attrgetter_fast`] reads it, or
/// `None` where a step needs the full path (nothing has run by then: the
/// steps read without running code).
fn dotted_value(obj: &Object, name: &Object) -> Option<Object> {
    let Object::Str(path) = name else {
        return None;
    };
    if !path.as_bytes().contains(&b'.') {
        return crate::Interpreter::leaf_getattr_value(obj, name);
    }
    let mut cur = obj.clone();
    if let Some(parts) = dotted_parts(name, path.as_str()) {
        for part in parts.iter() {
            cur = crate::Interpreter::leaf_getattr_value(&cur, part)?;
        }
        return Some(cur);
    }
    for part in path.as_str().split('.') {
        let part = crate::stdlib::sys::intern_name(part);
        cur = crate::Interpreter::leaf_getattr_value(&cur, &part)?;
    }
    Some(cur)
}

/// The interned steps of the dotted name `path` (`name`'s text), split
/// once: the last few dotted names seen are kept with their steps, each
/// entry holding its name (so the address it's found by stays its own).
fn dotted_parts(name: &Object, path: &str) -> Option<std::rc::Rc<[Object]>> {
    type Memo = std::cell::RefCell<Vec<(Object, std::rc::Rc<[Object]>)>>;
    thread_local! {
        static DOTTED: Memo = const { std::cell::RefCell::new(Vec::new()) };
    }
    let same = |k: &Object| matches!(k, Object::Str(k) if std::ptr::eq(k.as_ptr(), path.as_ptr()));
    let hit = DOTTED
        .try_with(|memo| {
            let memo = memo.try_borrow().ok()?;
            memo.iter()
                .find(|(k, _)| same(k))
                .map(|(_, parts)| parts.clone())
        })
        .ok()
        .flatten();
    if hit.is_some() {
        return hit;
    }
    let parts: std::rc::Rc<[Object]> = path
        .split('.')
        .map(crate::stdlib::sys::intern_name)
        .collect();
    let evicted = DOTTED
        .try_with(|memo| {
            let mut memo = memo.try_borrow_mut().ok()?;
            let old = (memo.len() >= 8).then(|| memo.remove(0));
            memo.push((name.clone(), parts.clone()));
            old
        })
        .ok()
        .flatten();
    // (The evicted entry drops with no borrow held.)
    drop(evicted);
    Some(parts)
}

/// [`itemgetter_call`]'s pure fast half (the dispatch loop's leaf call):
/// a list or tuple indexed by an int in range, or a dict holding a `str`
/// or `int` key. Anything else, including every miss, declines to the full
/// path, which raises.
fn itemgetter_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst), obj] = args else {
        return None;
    };
    // A subclass of one of them (a named tuple) whose `__getitem__` is
    // still the base's own reads its payload the same way.
    let obj = match obj {
        Object::Instance(o) => match o.native.get() {
            Some(native @ (Object::Tuple(_) | Object::List(_) | Object::Dict(_)))
                if crate::Interpreter::native_payload_getitem(o) =>
            {
                native
            }
            _ => return None,
        },
        _ => obj,
    };
    // SAFETY: guard-free reads that run no code (nothing below can change
    // the instance's slots or the operand).
    unsafe {
        let Object::Tuple(items) = inst.slots.peek()?.get_hinted(0, "_items")? else {
            return None;
        };
        let get = |item: &Object| -> Option<Object> {
            let index = |len: usize| -> Option<usize> {
                let Object::Int(i) = item else {
                    return None;
                };
                let len = len as i64;
                let k = if *i < 0 { i + len } else { *i };
                (0..len).contains(&k).then_some(k as usize)
            };
            match obj {
                Object::Tuple(t) => t.get(index(t.len())?).cloned(),
                Object::List(l) => {
                    let v = l.peek()?;
                    v.get(index(v.len())?).cloned()
                }
                Object::Dict(d) => {
                    if matches!(item, Object::Instance(_)) {
                        return None;
                    }
                    let probe = crate::object::LeafProbe::new(item)?;
                    d.peek()?.get(&probe).cloned()
                }
                _ => None,
            }
        };
        Some(Ok(match &items[..] {
            [item] => get(item)?,
            // (Two or three, the common record keys: the tuple built from
            // an array, with no vector between.)
            [a, b] => Object::new_tuple_array([get(a)?, get(b)?]),
            [a, b, c] => Object::new_tuple_array([get(a)?, get(b)?, get(c)?]),
            many => Object::new_tuple(many.iter().map(get).collect::<Option<Vec<_>>>()?),
        }))
    }
}

/// Which of the three classes a pure constructor builds, and the class's
/// attribute version when it was registered (a class changed since, its
/// `__init__` replaced say, constructs through its Python methods).
struct GetterCtor {
    slots: &'static [&'static str],
    version: u64,
}

/// The exact `attrgetter`, `itemgetter` and `methodcaller` classes' pure
/// constructors (see `TypeObject::pure_new`): `itemgetter(1)` builds its
/// instance in place, as CPython's C constructor does, rather than running
/// the Python `__init__` with its `*items`.
fn register_getter_ctor(cls: &Rc<crate::types::TypeObject>) {
    let (slots, pure): (&'static [&'static str], crate::types::PureNew) = match cls.name.as_str() {
        "itemgetter" => (&["_items"], itemgetter_new_pure),
        "attrgetter" => (&["_attrs"], attrgetter_new_pure),
        "methodcaller" => (&["_name", "_args", "_kwargs"], methodcaller_new_pure),
        _ => return,
    };
    let laid_out = cls.own_slot_layout().is_some_and(|layout| {
        layout.len() == slots.len()
            && layout
                .iter()
                .zip(slots)
                .all(|(k, n)| matches!(&k.0, Object::Str(s) if s.as_ref() == *n))
    });
    let reg = Rc::new(GetterCtor {
        slots,
        version: cls.attr_version.get(),
    });
    if laid_out
        && cls
            .native_ext
            .set(crate::rc_unsize!(reg => dyn std::any::Any + Send + Sync))
            .is_ok()
    {
        cls.pure_new.set(Some(pure));
    }
}

/// An instance of `cls` with `values` in its slots, laid out at once,
/// when `cls` is the registered class unchanged since.
fn getter_instance<const N: usize>(
    cls: &Rc<crate::types::TypeObject>,
    values: [Object; N],
) -> Option<Object> {
    let reg = cls.native_ext.get()?.downcast_ref::<GetterCtor>()?;
    if reg.version != cls.attr_version.peek() || reg.slots.len() != N {
        return None;
    }
    let layout = cls.own_slot_layout()?;
    let inst = crate::types::PyInstance::with_slots(
        cls.clone(),
        crate::types::SlotStorage::from_layout_array(layout.clone(), values),
    );
    let obj = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&obj);
    Some(obj)
}

/// `itemgetter(item, *items)`.
fn itemgetter_new_pure(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    if args.is_empty() {
        return None;
    }
    getter_instance(cls, [Object::tuple_from_slice(args)])
}

/// `attrgetter(attr, *attrs)` of `str` names (anything else raises from
/// the Python `__init__`).
fn attrgetter_new_pure(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    if args.is_empty() || !args.iter().all(|a| matches!(a, Object::Str(_))) {
        return None;
    }
    getter_instance(cls, [Object::tuple_from_slice(args)])
}

/// `methodcaller(name, *args)` of a `str` name, with no keywords.
fn methodcaller_new_pure(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    let [name @ Object::Str(_), rest @ ..] = args else {
        return None;
    };
    let kwargs = Object::Dict(Rc::new(RefCell::new(DictData::default())));
    crate::gc_trace::track(&kwargs);
    getter_instance(cls, [name.clone(), Object::tuple_from_slice(rest), kwargs])
}

/// A `methodcaller`'s stored name and positional arguments, read from its
/// slots, when it stores no keywords.
pub(crate) fn methodcaller_parts(inst: &crate::types::PyInstance) -> Option<(Object, Object)> {
    // SAFETY: reads that run no code; the values are cloned out before
    // anything runs.
    unsafe {
        inst.slots.peek().and_then(|slots| {
            // (The keywords first: a caller that stores some declines
            // after one read.)
            let plain = match slots.get_hinted(2, "_kwargs")? {
                Object::Dict(d) => d.peek()?.is_empty(),
                _ => false,
            };
            if !plain {
                return None;
            }
            let name = slots.get_hinted(0, "_name")?.clone();
            let stored = slots.get_hinted(1, "_args")?.clone();
            Some((name, stored))
        })
    }
}

/// A `methodcaller`'s stored name, positional arguments and keywords, read
/// from its slots.
fn methodcaller_fields(inst: &crate::types::PyInstance) -> Option<(Object, Object, Object)> {
    // SAFETY: reads that run no code; the values are cloned out before
    // anything runs.
    unsafe {
        inst.slots.peek().and_then(|slots| {
            Some((
                slots.get_hinted(0, "_name")?.clone(),
                slots.get_hinted(1, "_args")?.clone(),
                slots.get_hinted(2, "_kwargs")?.clone(),
            ))
        })
    }
}

/// `methodcaller(name, *args, **kwargs)(obj)` of a builtin value (`str`,
/// `list`, `dict` and the other kinds whose methods depend only on the
/// kind and the name) whose method takes keywords: the method's body
/// called with `obj` first, as the bound method's call would call it,
/// with no bound method or attribute read. `None` (nothing run) for
/// anything else.
fn methodcaller_native_kw(
    name: &Object,
    stored: &Object,
    kwargs: &Object,
    obj: &Object,
) -> Option<Result<Object, RuntimeError>> {
    let (Object::Str(name), Object::Tuple(stored), Object::Dict(kw)) = (name, stored, kwargs)
    else {
        return None;
    };
    crate::builtins::method_memo_tag(obj)?;
    let Some(Object::Builtin(b)) = crate::builtins::lookup_method(obj, name) else {
        return None;
    };
    let ckw = b.call_kw.as_ref()?;
    let call_kwargs = kw
        .try_borrow()
        .ok()?
        .iter()
        .map(|(k, v)| match &k.0 {
            Object::Str(s) => Some((s.to_string(), v.clone())),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let mut call_args = Vec::with_capacity(stored.len() + 1);
    call_args.push(obj.clone());
    call_args.extend_from_slice(stored);
    Some(ckw(&call_args, &call_kwargs))
}

/// `methodcaller(name, *args)(obj)` (`slf` the methodcaller) of a plain
/// instance whose class's method `name` is a Python function (see
/// `Interpreter::plain_instance_method`), with no stored keywords: the
/// function and the stored positional arguments, which the compiled call
/// site calls directly. `None` for anything else.
pub(crate) fn methodcaller_target(
    slf: &crate::types::PyInstance,
    obj: &Object,
) -> Option<(Rc<crate::object::PyFunction>, Object)> {
    let (Object::Str(name), stored @ Object::Tuple(_)) = methodcaller_parts(slf)? else {
        return None;
    };
    Some((
        crate::Interpreter::plain_instance_method_named(obj, &name)?,
        stored,
    ))
}

/// `methodcaller(name, *args)(obj)`'s leaf half: a native value's method
/// (`str.lower`, `dict.get`) that is itself a leaf builtin, called with
/// `obj` and the stored arguments as the core loop's leaf call of
/// `obj.name(*args)` calls it. `None` (nothing run) for anything else: an
/// instance, stored keywords, a method that isn't a leaf, or arguments
/// its leaf doesn't take.
fn methodcaller_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(slf), obj] = args else {
        return None;
    };
    // (Only the receivers `leaf_builtin_method` knows, tested first: a
    // declined call may try the half again on its way to the full path.)
    if !matches!(
        obj,
        Object::List(_)
            | Object::Dict(_)
            | Object::Set(_)
            | Object::Str(_)
            | Object::Int(_)
            | Object::Bytes(_)
            | Object::ByteArray(_)
    ) {
        return None;
    }
    let Some(parts) = methodcaller_parts(slf) else {
        return methodcaller_str_kw(slf, obj);
    };
    let (Object::Str(name), Object::Tuple(stored)) = parts else {
        return None;
    };
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: published by the enclosing VM frame on this thread; only its
    // method tables are read.
    let interp = unsafe { &*ptr };
    let method = interp.leaf_builtin_method(obj, &name)?;
    let kind = interp.leaf_call_kind(&method)?;
    let call = |a: &[Object]| interp.leaf_builtin_call(kind, &method, a);
    match &stored[..] {
        [] => call(std::slice::from_ref(obj)),
        [a] => call(&[obj.clone(), a.clone()]),
        [a, b] => call(&[obj.clone(), a.clone(), b.clone()]),
        more => {
            let mut call_args = Vec::with_capacity(more.len() + 1);
            call_args.push(obj.clone());
            call_args.extend_from_slice(more);
            call(&call_args)
        }
    }
}

/// `methodcaller(name, **kwargs)(s)`'s leaf half for a `str` receiver
/// and the keyword-taking `str` methods that run no Python code whatever
/// their arguments (`split(sep=...)`, `splitlines(keepends=...)`): the
/// method's body called directly. `None` (nothing run) for anything else.
fn methodcaller_str_kw(
    slf: &crate::types::PyInstance,
    obj: &Object,
) -> Option<Result<Object, RuntimeError>> {
    if !matches!(obj, Object::Str(_)) {
        return None;
    }
    let (name, stored, kwargs) = methodcaller_fields(slf)?;
    let Object::Str(n) = &name else {
        return None;
    };
    if !matches!(&**n, "split" | "rsplit" | "splitlines" | "expandtabs") {
        return None;
    }
    methodcaller_native_kw(&name, &stored, &kwargs, obj)
}

/// `methodcaller.__call__(self, obj, /)` without a Python frame. Looks up
/// the stored method name on `obj` and tail-calls it with the stored
/// args/kwargs through the interpreter.
fn methodcaller_call(args: &[Object]) -> Result<Object, RuntimeError> {
    let (slf, obj) = two_args(args, "methodcaller.__call__")?;
    // The usual shape: the stored fields in their slots, positional
    // arguments only, and a Python method of a plain instance, called
    // with the instance first (no bound method, no attribute read).
    // (The three slots are read once for every lane.)
    let fields = match slf {
        Object::Instance(inst) => methodcaller_fields(inst),
        _ => None,
    };
    if let Some((name, stored, kwargs)) = &fields {
        // SAFETY: a length read that runs no code.
        let plain =
            matches!(kwargs, Object::Dict(d) if unsafe { d.peek() }.is_some_and(|d| d.is_empty()));
        if let (true, Object::Str(name), Object::Tuple(stored)) = (plain, name, stored) {
            if let Some(f) = crate::Interpreter::plain_instance_method(obj, name) {
                return with_interp(|interp| {
                    if stored.is_empty() {
                        return interp.call_dunder_function(f, std::slice::from_ref(obj));
                    }
                    let mut call_args = Vec::with_capacity(stored.len() + 1);
                    call_args.push(obj.clone());
                    call_args.extend_from_slice(stored);
                    interp.call_dunder_function(f, &call_args)
                });
            }
        } else if let Some(r) = methodcaller_native_kw(name, stored, kwargs, obj) {
            return r;
        }
    }
    with_interp(|interp| {
        let (name, stored_args, stored_kwargs) = match fields {
            Some(f) => f,
            None => (
                field(interp, slf, "_name")?,
                field(interp, slf, "_args")?,
                field(interp, slf, "_kwargs")?,
            ),
        };
        let Some(Object::Str(name)) = crate::builtins::text_of(&name) else {
            return Err(type_error("method name must be a string"));
        };
        let call_args: Vec<Object> = match &stored_args {
            Object::Tuple(xs) => xs.to_vec(),
            _ => return Err(type_error("methodcaller '_args' must be a tuple")),
        };
        let mut call_kwargs: Vec<(String, Object)> = Vec::new();
        if let Object::Dict(d) = &stored_kwargs {
            for (k, v) in d.borrow().iter() {
                let Object::Str(s) = &k.0 else {
                    return Err(type_error("keywords must be strings"));
                };
                call_kwargs.push((s.to_string(), v.clone()));
            }
        }
        let method = interp.load_attr_public(obj, name)?;
        let globals = interp.builtins_dict();
        interp.call(&method, &call_args, &call_kwargs, &globals)
    })
}

/// Constant-time comparison, ported from CPython's `_tscmp`. Returns `true`
/// when the inputs are equal. Branch-free over the byte contents so the
/// running time leaks only the (already public) length.
fn tscmp(a: &[u8], b: &[u8]) -> bool {
    // On a length mismatch CPython compares `b` against itself (so the loop
    // body always XORs to zero) but seeds `result` with 1 → never equal.
    let (left, len, mut result) = if a.len() != b.len() {
        (b, b.len(), 1u8)
    } else {
        (a, a.len(), 0u8)
    };
    for i in 0..len {
        result |= left[i] ^ b[i];
    }
    result == 0
}

/// `_operator._compare_digest(a, b)` — constant-time equality for two
/// ASCII `str`s or two bytes-like objects (mixing the two, or passing
/// anything else, raises `TypeError`), matching `Modules/_operator.c`.
fn compare_digest(args: &[Object]) -> Result<Object, RuntimeError> {
    let a = args
        .first()
        .ok_or_else(|| type_error("_compare_digest expected 2 arguments, got 0"))?;
    let b = args
        .get(1)
        .ok_or_else(|| type_error("_compare_digest expected 2 arguments, got 1"))?;
    // `str`/`bytes` subclasses (which may override `__eq__`) compare by their
    // underlying value, so unwrap to the native primitive first.
    let an = a.native_value();
    let bn = b.native_value();
    let a = an.as_ref().unwrap_or(a);
    let b = bn.as_ref().unwrap_or(b);
    let equal = match (a, b) {
        (Object::Str(sa), Object::Str(sb)) => {
            if !sa.is_ascii() || !sb.is_ascii() {
                return Err(type_error(
                    "comparing strings with non-ASCII characters is not supported",
                ));
            }
            tscmp(sa.as_bytes(), sb.as_bytes())
        }
        _ => {
            // Reject a str paired with a non-str (and any non-buffer type)
            // before touching the buffer protocol, exactly as CPython does.
            if matches!(a, Object::Str(_)) || matches!(b, Object::Str(_)) {
                return Err(compare_type_error(a, b));
            }
            match (a.as_bytes_view(), b.as_bytes_view()) {
                (Some(ba), Some(bb)) => tscmp(&ba, &bb),
                _ => return Err(compare_type_error(a, b)),
            }
        }
    };
    Ok(Object::Bool(equal))
}

fn compare_type_error(a: &Object, b: &Object) -> RuntimeError {
    type_error(format!(
        "unsupported operand types(s) or combination of types: '{}' and '{}'",
        a.type_name_owned(),
        b.type_name_owned()
    ))
}

/// A fresh `_typing._idfunc` (see `_typing_idfunc` in [`build`]).
fn typing_idfunc() -> Object {
    let f = Rc::new(BuiltinFn {
        name: "_idfunc",
        binds_instance: false,
        call: Box::new(|a: &[Object]| match a {
            [x] => Ok(x.clone()),
            _ => Err(crate::error::type_error(format!(
                "_idfunc() takes exactly one argument ({} given)",
                a.len()
            ))),
        }),
        call_kw: None,
    });
    crate::leaf_builtins::register_fast(&f, |a| match a {
        [x] => Some(Ok(x.clone())),
        _ => None,
    });
    let f = Object::Builtin(f);
    crate::descr_registry::register_module(&f, "_typing");
    f
}
