//! The `_bisect` accelerator module — a faithful port of CPython's
//! `Modules/_bisectmodule.c`.
//!
//! The verbatim pure-Python `bisect` (`stdlib/python/bisect_mod.py`) ends with
//! `from _bisect import *`, so `test_bisect`'s `import_fresh_module` C/Py pair
//! exercises this accelerator and the Python fallback side by side. The
//! functions accept `a, x, lo=0, hi=None, *, key=None` (positional or keyword
//! for the first four, keyword-only `key`), drive the search over the
//! `__getitem__` protocol (`PySequence_GetItem`), and — for `insort_*` —
//! insert via `list.insert` (exact lists) or the object's `.insert` method.

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::builtins::coerce_index_i64;
use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use weavepy_compiler::CompareKind;

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_bisect"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Bisection algorithms."),
        );
        let mut all: Vec<Object> = Vec::new();
        macro_rules! reg {
            ($name:literal, $f:expr, $fast:expr, $kw:expr) => {{
                let b = Rc::new(BuiltinFn {
                    name: $name,
                    binds_instance: false,
                    call: Box::new(move |a: &[Object]| $f(a, &[])),
                    call_kw: Some(Box::new($f)),
                });
                crate::leaf_builtins::register_fast(&b, $fast);
                crate::leaf_builtins::register_fast_kw(&b, KW_PARAMS, $kw);
                let f = Object::Builtin(b);
                crate::descr_registry::register_module(&f, "_bisect");
                d.insert(DictKey(Object::from_static($name)), f);
                all.push(Object::from_static($name));
            }};
        }
        reg!(
            "bisect_right",
            bisect_right,
            bisect_right_fast,
            bisect_right_kw
        );
        reg!("bisect_left", bisect_left, bisect_left_fast, bisect_left_kw);
        reg!(
            "insort_right",
            insort_right,
            insort_right_fast,
            insort_right_kw
        );
        reg!("insort_left", insort_left, insort_left_fast, insort_left_kw);
        // CPython aliases `bisect`/`insort` to the `*_right` forms.
        reg!("bisect", bisect_right, bisect_right_fast, bisect_right_kw);
        reg!("insort", insort_right, insort_right_fast, insort_right_kw);
        d.insert(
            DictKey(Object::from_static("__all__")),
            Object::new_list(all),
        );
    }
    Rc::new(PyModule {
        name: "_bisect".to_owned(),
        filename: None,
        dict,
    })
}

fn with_interp<F, R>(f: F) -> Result<R, RuntimeError>
where
    F: FnOnce(&mut crate::Interpreter) -> Result<R, RuntimeError>,
{
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("_bisect: no active interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    f(interp)
}

struct Args {
    a: Object,
    x: Object,
    lo: i64,
    hi: Option<i64>,
    key: Option<Object>,
}

/// Parse `(a, x, lo=0, hi=None, *, key=None)`. The first four are
/// positional-or-keyword; `key` is keyword-only.
fn parse_args(
    name: &str,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Args, RuntimeError> {
    if args.len() > 4 {
        return Err(type_error(format!(
            "{name} takes at most 4 positional arguments ({} given)",
            args.len()
        )));
    }
    let mut a = args.first().cloned();
    let mut x = args.get(1).cloned();
    let mut lo_obj = args.get(2).cloned();
    let mut hi_obj = args.get(3).cloned();
    let mut key: Option<Object> = None;
    for (k, v) in kwargs {
        match k.as_str() {
            "a" => {
                if a.is_some() {
                    return Err(type_error(format!(
                        "argument for {name}() given by name ('a') and position (1)"
                    )));
                }
                a = Some(v.clone());
            }
            "x" => {
                if x.is_some() {
                    return Err(type_error(format!(
                        "argument for {name}() given by name ('x') and position (2)"
                    )));
                }
                x = Some(v.clone());
            }
            "lo" => {
                if lo_obj.is_some() {
                    return Err(type_error(format!(
                        "argument for {name}() given by name ('lo') and position (3)"
                    )));
                }
                lo_obj = Some(v.clone());
            }
            "hi" => {
                if hi_obj.is_some() {
                    return Err(type_error(format!(
                        "argument for {name}() given by name ('hi') and position (4)"
                    )));
                }
                hi_obj = Some(v.clone());
            }
            "key" => key = Some(v.clone()),
            other => {
                return Err(type_error(format!(
                    "{name}() got an unexpected keyword argument '{other}'"
                )))
            }
        }
    }
    let a =
        a.ok_or_else(|| type_error(format!("{name}() missing required argument 'a' (pos 1)")))?;
    let x =
        x.ok_or_else(|| type_error(format!("{name}() missing required argument 'x' (pos 2)")))?;
    let lo = match lo_obj {
        Some(Object::None) | None => 0,
        Some(o) => coerce_index_i64(&o)?,
    };
    let hi = match hi_obj {
        Some(Object::None) | None => None,
        Some(o) => Some(coerce_index_i64(&o)?),
    };
    if let Some(k) = &key {
        if matches!(k, Object::None) {
            key = None;
        }
    }
    Ok(Args { a, x, lo, hi, key })
}

/// Resolve the `hi=None` default to `len(a)` and reject a negative `lo`.
fn resolve_bounds(
    interp: &mut crate::Interpreter,
    args: &Args,
) -> Result<(i64, i64), RuntimeError> {
    if args.lo < 0 {
        return Err(value_error("lo must be non-negative"));
    }
    let hi = match (args.hi, &args.a) {
        (Some(h), _) => h,
        (None, Object::List(l)) => l.borrow().len() as i64,
        (None, a) => interp.accel_len(a)?,
    };
    Ok((args.lo, hi))
}

/// `a[i]` (`PySequence_GetItem`): read in place from an exact list, the
/// usual operand, else through the subscript protocol.
#[inline]
fn item_at(interp: &mut crate::Interpreter, a: &Object, i: i64) -> Result<Object, RuntimeError> {
    if let Object::List(l) = a {
        // (Re-read each time: a comparison may have changed the list.)
        return match l.borrow().get(i as usize) {
            Some(v) => Ok(v.clone()),
            None => Err(crate::error::index_error("list index out of range")),
        };
    }
    interp.accel_subscript(a, &Object::Int(i))
}

/// `a < b`, natively for a pair of `int`s, `float`s or `str`s.
#[inline]
fn less(interp: &mut crate::Interpreter, a: &Object, b: &Object) -> Result<bool, RuntimeError> {
    match crate::native_scalar_compare(a, b, CompareKind::Lt) {
        Some(lt) => Ok(lt),
        // (Then any other pair that settles without code: tuples, named
        // tuples.)
        None => {
            if crate::plain_order_candidate(a) {
                if let Some(lt) = crate::plain_compare(a, b, CompareKind::Lt) {
                    return Ok(lt);
                }
            }
            // (Two plain instances: a pure-leaf `__lt__`, evaluated in
            // place ahead of the comparison's other layers.)
            if let (Object::Instance(_), Object::Instance(_)) = (a, b) {
                if let Some(lt) = interp.leaf_compare_dunder(a, b, CompareKind::Lt) {
                    return Ok(lt);
                }
            }
            interp.op_compare(a, b, CompareKind::Lt)
        }
    }
}

/// The bisection steps over an exact list whose comparisons with `item`
/// are plain scalar ones (`int`, `float`, `str`), under one guard-free
/// view (no comparison runs code): the bounds narrowed as far as such
/// steps go, for the general loop to finish from (an item it can't compare
/// natively, a list it can't view). `right` picks `bisect_right`'s side of
/// equal items.
fn native_steps(a: &Object, item: &Object, mut lo: i64, mut hi: i64, right: bool) -> (i64, i64) {
    let Object::List(l) = a else {
        return (lo, hi);
    };
    // SAFETY: nothing below runs code while the view lives.
    let Some(items) = (unsafe { l.peek() }) else {
        return (lo, hi);
    };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let Some(litem) = usize::try_from(mid).ok().and_then(|m| items.get(m)) else {
            break;
        };
        let go_left = if right {
            crate::native_scalar_compare(item, litem, CompareKind::Lt)
        } else {
            crate::native_scalar_compare(litem, item, CompareKind::Lt).map(|lt| !lt)
        };
        match go_left {
            Some(true) => hi = mid,
            Some(false) => lo = mid + 1,
            None => break,
        }
    }
    (lo, hi)
}

/// The leaf halves' search for `f(a, x)` (no bounds, no key): the
/// insertion point when `a` is an exact list whose items `x` compares with
/// natively all the way down (see [`native_steps`]); `None` for anything
/// else, which the full call takes.
fn leaf_search(args: &[Object], right: bool) -> Option<i64> {
    let [a @ Object::List(l), x] = args else {
        return None;
    };
    // SAFETY: a length read; nothing runs code here.
    let n = i64::try_from(unsafe { l.peek() }?.len()).ok()?;
    let (lo, hi) = native_steps(a, x, 0, n, right);
    (lo == hi).then_some(lo)
}

/// The keyword binding of the leaf halves for keyword calls (see
/// [`crate::leaf_builtins::register_fast_kw`]): `(a, x, lo=0, hi=None, *,
/// key=None)`, an omitted one `Unbound`.
const KW_PARAMS: &[&str] = &["a", "x", "?lo", "?hi", "*key"];

/// `key(item)` for a key the search can apply without running code: the
/// builtin `len` of a `str`, `list`, `tuple` or `bytes`, a builtin's leaf
/// half that only reads its argument (`abs`, `str.lower`), or a pure
/// callback with no effect (`lambda p: p.x`, `attrgetter("x")`), whose
/// call a search that declines later leaves unobserved; `None` for any
/// other key or item.
fn leaf_key(key: &Object, item: &Object) -> Option<Object> {
    // SAFETY: published by the enclosing VM frame on this thread; only
    // read here.
    let interp = unsafe { &*crate::vm_singletons::current_interpreter_ptr()? };
    let key = match key {
        Object::Builtin(b) if !b.binds_instance => b,
        // (The key with an effect is the full call's: a search that
        // declines later would call it again.)
        Object::Function(_) | Object::Instance(_) => {
            return interp.pure_callback_fn(key, std::slice::from_ref(item), false);
        }
        _ => return None,
    };
    if interp.is_builtin_len_fn(Rc::as_ptr(key)) {
        let n = match item {
            // SAFETY: a length read; nothing runs code.
            Object::List(l) => unsafe { l.peek() }?.len(),
            Object::Tuple(t) => t.len(),
            Object::Str(s) => crate::object::str_char_len(s),
            Object::Bytes(b) => b.len(),
            _ => return None,
        };
        return i64::try_from(n).ok().map(Object::Int);
    }
    let kind = interp.leaf_call_kind(key).filter(|k| k.is_pure_read())?;
    interp
        .leaf_builtin_call(kind, key, std::slice::from_ref(item))?
        .ok()
}

/// The leaf halves' search for a keyword call (`f(a, x, lo=1)`,
/// `f(a, x, key=len)`), over the arguments [`KW_PARAMS`] binds: an exact
/// list, plain `int` bounds inside it, and no key or one [`leaf_key`]
/// applies, with every comparison a native scalar one. `None` for
/// anything else (a bound to check or convert, a key that runs code, an
/// item compared otherwise), which the full call takes.
fn kw_search(args: &[Object], right: bool) -> Option<i64> {
    let [a @ Object::List(l), x, lo, hi, key] = args else {
        return None;
    };
    // SAFETY: a length read; nothing runs code here.
    let n = i64::try_from(unsafe { l.peek() }?.len()).ok()?;
    let mut lo = match lo {
        Object::Unbound => 0,
        Object::Int(i) if *i >= 0 => *i,
        _ => return None,
    };
    let mut hi = match hi {
        Object::Unbound | Object::None => n,
        Object::Int(i) if (0..=n).contains(i) => *i,
        _ => return None,
    };
    let key = match key {
        Object::Unbound | Object::None => {
            if lo >= hi {
                return Some(lo);
            }
            let (l2, h2) = native_steps(a, x, lo, hi, right);
            return (l2 == h2).then_some(l2);
        }
        key @ (Object::Builtin(_) | Object::Function(_) | Object::Instance(_)) => key,
        _ => return None,
    };
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: a read; the key and the comparison below run no code.
        let item = unsafe { l.peek() }?
            .get(usize::try_from(mid).ok()?)?
            .clone();
        let k = leaf_key(key, &item)?;
        let go_left = if right {
            crate::native_scalar_compare(x, &k, CompareKind::Lt)?
        } else {
            !crate::native_scalar_compare(&k, x, CompareKind::Lt)?
        };
        if go_left {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo)
}

fn bisect_right_kw(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    Some(Ok(Object::Int(kw_search(args, true)?)))
}

fn bisect_left_kw(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    Some(Ok(Object::Int(kw_search(args, false)?)))
}

/// `insort(a, x, ...)`'s keyword leaf half: `x` inserted where
/// [`kw_search`] finds (with a key, `x` itself is the key's argument).
fn kw_insort(args: &[Object], right: bool) -> Option<Result<Object, RuntimeError>> {
    let [Object::List(l), x, lo, hi, key] = args else {
        return None;
    };
    // `insort` searches for `key(x)` (CPython's `insort_right`).
    let probe = match key {
        Object::Unbound | Object::None => x.clone(),
        key @ (Object::Builtin(_) | Object::Function(_) | Object::Instance(_)) => leaf_key(key, x)?,
        _ => return None,
    };
    let search = [args[0].clone(), probe, lo.clone(), hi.clone(), key.clone()];
    let at = usize::try_from(kw_search(&search, right)?).ok()?;
    // SAFETY: an insert that runs no code; the view ends with it.
    unsafe { l.peek_mut() }?.insert(at, x.clone());
    Some(Ok(Object::None))
}

fn insort_right_kw(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    kw_insort(args, true)
}

fn insort_left_kw(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    kw_insort(args, false)
}

fn bisect_right_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    Some(Ok(Object::Int(leaf_search(args, true)?)))
}

fn bisect_left_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    Some(Ok(Object::Int(leaf_search(args, false)?)))
}

/// `insort(a, x)`'s leaf half: `x` inserted where [`leaf_search`] finds.
fn leaf_insort(args: &[Object], right: bool) -> Option<Result<Object, RuntimeError>> {
    let at = usize::try_from(leaf_search(args, right)?).ok()?;
    let [Object::List(l), x] = args else {
        return None;
    };
    // SAFETY: an insert that runs no code; the view ends with it.
    unsafe { l.peek_mut() }?.insert(at, x.clone());
    Some(Ok(Object::None))
}

fn insort_right_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    leaf_insort(args, true)
}

fn insort_left_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    leaf_insort(args, false)
}

/// `internal_bisect_right`: leftmost index where `item` could be inserted to
/// keep `a` sorted, with everything `<= item` to its left.
fn internal_bisect_right(
    interp: &mut crate::Interpreter,
    a: &Object,
    item: &Object,
    mut lo: i64,
    mut hi: i64,
    key: Option<&Object>,
) -> Result<i64, RuntimeError> {
    if key.is_none() {
        (lo, hi) = native_steps(a, item, lo, hi, true);
    }
    while lo < hi {
        // `lo + (hi - lo) / 2` rather than `(lo + hi) / 2`: identical result
        // for `0 <= lo <= hi`, but can't overflow when `hi` is near
        // `sys.maxsize` (CPython's C code uses `(size_t)lo + hi`; see
        // `test_bisect.test_large_range`).
        let mid = lo + (hi - lo) / 2;
        let mut litem = item_at(interp, a, mid)?;
        if let Some(k) = key {
            litem = key_of(interp, k, litem)?;
        }
        // `item < litem` → search left half.
        if less(interp, item, &litem)? {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(lo)
}

/// `key(item)` for a probe: in place when the call runs no Python code (an
/// `itemgetter`, a pure-leaf function), else through the full call.
fn key_of(
    interp: &mut crate::Interpreter,
    key: &Object,
    item: Object,
) -> Result<Object, RuntimeError> {
    if let Some(v) = interp.pure_callback(key, std::slice::from_ref(&item), true) {
        return Ok(v);
    }
    interp.call_object(key.clone(), &[item], &[])
}

/// `internal_bisect_left`: leftmost index keeping everything `< item` to its
/// left (so an equal element sorts to the right of the insertion point).
fn internal_bisect_left(
    interp: &mut crate::Interpreter,
    a: &Object,
    item: &Object,
    mut lo: i64,
    mut hi: i64,
    key: Option<&Object>,
) -> Result<i64, RuntimeError> {
    if key.is_none() {
        (lo, hi) = native_steps(a, item, lo, hi, false);
    }
    while lo < hi {
        // See `internal_bisect_right`: overflow-safe midpoint for huge `hi`.
        let mid = lo + (hi - lo) / 2;
        let mut litem = item_at(interp, a, mid)?;
        if let Some(k) = key {
            litem = key_of(interp, k, litem)?;
        }
        // `litem < item` → search right half.
        if less(interp, &litem, item)? {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(lo)
}

fn bisect_right(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let parsed = parse_args("bisect_right", args, kwargs)?;
    with_interp(|interp| {
        let (lo, hi) = resolve_bounds(interp, &parsed)?;
        let idx = internal_bisect_right(interp, &parsed.a, &parsed.x, lo, hi, parsed.key.as_ref())?;
        Ok(Object::Int(idx))
    })
}

fn bisect_left(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let parsed = parse_args("bisect_left", args, kwargs)?;
    with_interp(|interp| {
        let (lo, hi) = resolve_bounds(interp, &parsed)?;
        let idx = internal_bisect_left(interp, &parsed.a, &parsed.x, lo, hi, parsed.key.as_ref())?;
        Ok(Object::Int(idx))
    })
}

/// Insert `x` into `a` at `index` — direct for an exact list, else via the
/// object's `.insert(index, x)` method (so `UserList` and friends work).
fn do_insert(
    interp: &mut crate::Interpreter,
    a: &Object,
    index: i64,
    x: Object,
) -> Result<(), RuntimeError> {
    if let Object::List(l) = a {
        let mut v = l.borrow_mut();
        let idx = (index.max(0) as usize).min(v.len());
        v.insert(idx, x);
        return Ok(());
    }
    let insert = interp.load_attr_public(a, "insert")?;
    interp.call_object(insert, &[Object::Int(index), x], &[])?;
    Ok(())
}

fn insort_right(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let parsed = parse_args("insort_right", args, kwargs)?;
    with_interp(|interp| {
        let (lo, hi) = resolve_bounds(interp, &parsed)?;
        // With a key, the search value is `key(x)`; the *original* x is stored.
        let search = match &parsed.key {
            Some(k) => interp.call_object(k.clone(), &[parsed.x.clone()], &[])?,
            None => parsed.x.clone(),
        };
        let idx = internal_bisect_right(interp, &parsed.a, &search, lo, hi, parsed.key.as_ref())?;
        do_insert(interp, &parsed.a, idx, parsed.x.clone())?;
        Ok(Object::None)
    })
}

fn insort_left(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let parsed = parse_args("insort_left", args, kwargs)?;
    with_interp(|interp| {
        let (lo, hi) = resolve_bounds(interp, &parsed)?;
        let search = match &parsed.key {
            Some(k) => interp.call_object(k.clone(), &[parsed.x.clone()], &[])?,
            None => parsed.x.clone(),
        };
        let idx = internal_bisect_left(interp, &parsed.a, &search, lo, hi, parsed.key.as_ref())?;
        do_insert(interp, &parsed.a, idx, parsed.x.clone())?;
        Ok(Object::None)
    })
}
