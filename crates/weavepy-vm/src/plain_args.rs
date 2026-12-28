//! Instances of subclasses of `str`, `int`, `float`, and `bytes` as arguments.
//!
//! In CPython a function that takes a string takes any instance of a subclass
//! of `str` (a member of a `StrEnum`, say) for the text in it, and it's the
//! same with numbers and `bytes`. The functions here look for the VM's own
//! values, which such an instance isn't, and refuse it with a `TypeError`.
//! So a function that has refused is called once more with the values in
//! place of the instances. A call that succeeds, as nearly all do, pays
//! nothing for it, and what a program's own code has raised stands.

use crate::error::RuntimeError;
use crate::object::Object;
use crate::sync::Rc;

type Call = Box<dyn Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync>;
type CallKw =
    Box<dyn Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError> + Send + Sync>;

/// Functions that take any object, or want exactly a `str`: what they refuse
/// is refused for another reason.
const AS_THEY_ARE: &[&str] = &[
    "all", "any", "filter", "intern", "iter", "map", "max", "min", "next", "reduce", "reversed",
    "sorted", "sum", "zip",
];

/// Functions that ask any object for its `__index__` in CPython: those here
/// that take the VM's own integers alone. (A NumPy integer has one, and is no
/// instance of `int`.)
const TAKE_AN_INDEX: &[&str] = &[
    "adler32",
    "center",
    "crc32",
    "ctime",
    "expandtabs",
    "gmtime",
    "hex",
    "htonl",
    "htons",
    "length_hint",
    "ljust",
    "localtime",
    "ntohl",
    "ntohs",
    "pop",
    "rjust",
    "rsplit",
    "seek",
    "split",
    "strerror",
    "urandom",
    "zfill",
];

/// Whether `name`, called with `args`, takes any object with an `__index__`.
fn takes_index(name: &str, args: &[Object]) -> bool {
    // (`dict.pop` takes a key.)
    TAKE_AN_INDEX.contains(&name) && !matches!(args.first(), Some(Object::Dict(_)))
}

/// The value in `o`, if it's an instance of a subclass of a type of values.
fn value_in(o: &Object) -> Option<&Object> {
    let Object::Instance(inst) = o else {
        return None;
    };
    inst.native.get().filter(|v| {
        matches!(
            v,
            Object::Str(_)
                | Object::WStr(_)
                | Object::Int(_)
                | Object::Long(_)
                | Object::Float(_)
                | Object::Bytes(_)
        )
    })
}

/// Whether `message` is about what a class's own methods say, not about the
/// class: a subclass of `int` can do without a hash, or refuse to be added.
fn is_an_answer(message: &str) -> bool {
    [
        "unhashable type",
        "unsupported operand type",
        "not supported between instances",
        "bad operand type",
    ]
    .iter()
    .any(|said| message.contains(said))
}

/// Whether the class of `o` says that it can't do what its base can:
/// `__bytes__ = None`, say.
fn blocks(o: &Object) -> bool {
    let Object::Instance(inst) = o else {
        return false;
    };
    let cls = inst.cls();
    let mro = cls.mro.borrow();
    mro.iter().filter(|t| !t.flags.is_builtin).any(|t| {
        t.dict.borrow().iter().any(|(k, v)| {
            // (A class with an `__eq__` alone has no hash.)
            matches!((&k.0, v), (Object::Str(k), Object::None)
                if k.starts_with("__") && !matches!(&**k, "__doc__" | "__hash__"))
        })
    })
}

/// Whether a call of `name` that ended with `e` may have refused one of
/// `args` for its class.
fn may_be_refusal<'a>(
    name: &str,
    index: bool,
    e: &RuntimeError,
    args: impl Iterator<Item = &'a Object> + Clone,
) -> bool {
    let RuntimeError::PyException(e) = e else {
        return false;
    };
    !e.traced
        && args.clone().any(|o| {
            value_in(o).is_some()
                || (index && matches!(o, Object::Instance(_) | Object::Foreign(_)))
        })
        && !AS_THEY_ARE.contains(&name)
        && matches!(&e.instance, Object::Instance(i)
            if Rc::ptr_eq(&i.class.borrow(), &crate::builtin_types::builtin_types().type_error))
        && !is_an_answer(&e.message())
        && !args.clone().any(blocks)
}

/// `o`, or the value in it, if it's an instance of a subclass of a type of
/// values.
pub(crate) fn plain(o: &Object) -> Object {
    value_in(o).unwrap_or(o).clone()
}

/// `o` for the second call, which asks for its `__index__` if `index` says so.
fn plainer(o: &Object, index: bool) -> Result<Object, RuntimeError> {
    if index && value_in(o).is_none() && matches!(o, Object::Instance(_) | Object::Foreign(_)) {
        return match crate::builtins::coerce_index_object(o) {
            Err(RuntimeError::PyException(e)) if !e.traced && e.type_name() == "TypeError" => {
                Ok(o.clone())
            }
            found => found,
        };
    }
    Ok(plain(o))
}

/// What the second call says, unless it's that the types are wrong too: then
/// the first one's words are the ones that name them.
fn settle(
    first: RuntimeError,
    second: Result<Object, RuntimeError>,
) -> Result<Object, RuntimeError> {
    match second {
        Err(RuntimeError::PyException(e)) if !e.traced && e.type_name() == "TypeError" => {
            Err(first)
        }
        other => other,
    }
}

#[cold]
#[inline(never)]
fn again(
    name: &str,
    done: Result<Object, RuntimeError>,
    args: &[Object],
    f: &dyn Fn(&[Object]) -> Result<Object, RuntimeError>,
) -> Result<Object, RuntimeError> {
    let e = match done {
        Err(e) => e,
        done => return done,
    };
    let index = takes_index(name, args);
    if !may_be_refusal(name, index, &e, args.iter()) {
        return Err(e);
    }
    let args = args
        .iter()
        .map(|o| plainer(o, index))
        .collect::<Result<Vec<_>, _>>()?;
    settle(e, f(&args))
}

#[cold]
#[inline(never)]
fn again_kw(
    name: &str,
    done: Result<Object, RuntimeError>,
    args: &[Object],
    kwargs: &[(String, Object)],
    f: &dyn Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) -> Result<Object, RuntimeError> {
    let e = match done {
        Err(e) => e,
        done => return done,
    };
    let index = takes_index(name, args);
    let all = args.iter().chain(kwargs.iter().map(|(_, v)| v));
    if !may_be_refusal(name, index, &e, all) {
        return Err(e);
    }
    let args = args
        .iter()
        .map(|o| plainer(o, index))
        .collect::<Result<Vec<_>, _>>()?;
    let kwargs = kwargs
        .iter()
        .map(|(k, v)| Ok((k.clone(), plainer(v, index)?)))
        .collect::<Result<Vec<_>, RuntimeError>>()?;
    settle(e, f(&args, &kwargs))
}

/// `f` as the `call` of the built-in function `name`.
pub(crate) fn call<F>(name: &'static str, f: F) -> Call
where
    F: Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
{
    Box::new(move |args| {
        // (One place for the result, which nothing then copies.)
        let mut done = f(args);
        if done.is_err() {
            done = again(name, done, args, &f);
        }
        done
    })
}

/// `f` as the `call_kw` of the built-in function `name`.
pub(crate) fn call_kw<F>(name: &'static str, f: F) -> CallKw
where
    F: Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
{
    Box::new(move |args, kwargs| {
        let mut done = f(args, kwargs);
        if done.is_err() {
            done = again_kw(name, done, args, kwargs, &f);
        }
        done
    })
}
