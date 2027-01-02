//! The `_warnings` module — a faithful port of CPython's
//! `Modules/_warnings.c` (RFC 0056 WS4).
//!
//! The verbatim `Lib/warnings.py` (3.14) does `from _warnings import
//! (_acquire_lock, _defaultaction, _filters_mutated_lock_held,
//! _onceregistry, _release_lock, _warnings_context, filters, warn,
//! warn_explicit)` and, when that succeeds, the C module owns the filter
//! state, the recursive warnings lock, the `_warnings_context`
//! ContextVar and the whole warn pipeline; `_py_warnings.py` only
//! supplies display hooks and the `catch_warnings` bookkeeping. Like
//! CPython, this module keeps a
//! *last-known* internal state (filters list, once-registry, default
//! action, filters version) and re-reads the live `warnings` module
//! attributes on every use, so `del warnings.filters` degrades exactly
//! the way `test_warnings._WarningsTests` asserts.

use crate::shared_value::SharedSlice;
use std::sync::Mutex;

use crate::error::{runtime_error, type_error, value_error, PyException, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{member_eq, BuiltinFn, DictData, DictKey, Object, PyModule, StrKey};
use crate::stdlib::sqlite3_native::is_callable;
use crate::sync::Rc;
use crate::sync::RefCell;
use crate::types::TypeObject;

pub(crate) type Interp = crate::Interpreter;

fn interp<'a>() -> Result<&'a mut Interp, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| RuntimeError::Internal("_warnings: no running interpreter".to_owned()))?;
    // SAFETY: published by an enclosing VM frame still live on this thread;
    // the GIL keeps the access exclusive.
    Ok(unsafe { &mut *ptr })
}

// ---------------------------------------------------------------------------
// WarningsState — CPython's per-interpreter `WarningsState`.
// ---------------------------------------------------------------------------

struct WarnState {
    /// Last-known filters list (`WarningsState.filters`). Replaced by the
    /// live `warnings.filters` attribute whenever one is found.
    filters: Object,
    /// Last-known once-registry dict (`WarningsState.once_registry`).
    once_registry: Object,
    /// Last-known default action str (`WarningsState.default_action`).
    default_action: Object,
    /// Bumped by `_filters_mutated_lock_held`; registries carry a
    /// `"version"` entry and are cleared when it goes stale.
    filters_version: i64,
    /// `WarningsState.context` — the `_warnings_context` ContextVar
    /// (3.14, PEP 787-adjacent context-aware warnings). Holds a
    /// `warnings._WarningsContext` (with a `_filters` list) when
    /// `sys.flags.context_aware_warnings` machinery is in use; consulted
    /// ahead of the global `filters` by `get_filter`. `None` when the
    /// module was built without a running interpreter.
    context: Object,
}

// SAFETY of the static: `Object` is `Send + Sync` (`sync::Rc` is `Arc`,
// `RefCell` is the GIL-guarded cell), and every touch happens under the GIL.
static STATE: Mutex<Option<WarnState>> = Mutex::new(None);

/// `WarningsState.lock` — the recursive mutex `_acquire_lock` /
/// `_release_lock` expose to `warnings.py` (its `_Lock` context manager)
/// and that `warn_explicit` takes around the filter/registry section.
static LOCK: std::sync::LazyLock<crate::sync::RealRLock> =
    std::sync::LazyLock::new(crate::sync::RealRLock::new);

fn warnings_lock() {
    let me = crate::gil::current_thread_id();
    if !LOCK.try_acquire(me) {
        crate::gil::allow_threads_then(|| LOCK.acquire(me));
    }
}

fn warnings_unlock() -> Result<(), RuntimeError> {
    let me = crate::gil::current_thread_id();
    LOCK.release(me)
        .map(|_| ())
        .map_err(|_| runtime_error("cannot release un-acquired lock"))
}

fn warnings_lock_held() -> bool {
    LOCK.is_owned_by(crate::gil::current_thread_id())
}

/// `PyContextVar_New("_warnings_context", NULL)` — built through the
/// `_contextvars` module, so it is the very `ContextVar` type
/// `_py_warnings` hands out.
fn new_context_var() -> Option<Object> {
    let ip = interp().ok()?;
    let module = ip.import_path("_contextvars").ok()?;
    let cls = ip.load_attr_public(&module, "ContextVar").ok()?;
    let globals = ip.builtins_dict();
    ip.call_object_with_globals(
        &cls,
        &[Object::from_static("_warnings_context")],
        &[],
        &globals,
    )
    .ok()
}

/// The five default filters of a regular (non-debug, non-dev) build —
/// `init_filters` in `_warnings.c`. The module filter for the
/// `__main__` DeprecationWarning entry is a *plain string* (the C
/// module compares it with string equality), which
/// `test_default_filter_configuration` asserts verbatim.
fn default_filters() -> Vec<Object> {
    let bt = crate::builtin_types::builtin_types();
    let entry = |action: &'static str, category: &Rc<TypeObject>, module: Object| {
        Object::new_tuple_array([
            Object::from_static(action),
            Object::None,
            Object::Type(category.clone()),
            module,
            Object::Int(0),
        ])
    };
    vec![
        entry(
            "default",
            &bt.deprecation_warning,
            Object::from_static("__main__"),
        ),
        entry("ignore", &bt.deprecation_warning, Object::None),
        entry("ignore", &bt.pending_deprecation_warning, Object::None),
        entry("ignore", &bt.import_warning, Object::None),
        entry("ignore", &bt.resource_warning, Object::None),
    ]
}

/// Run `f` against the (lazily initialised) state. Initialisation happens
/// once per process, so a re-import of `_warnings`
/// (`import_fresh_module('warnings', fresh=['_warnings'])`) re-exposes the
/// same state objects — CPython's static extension behaves the same way.
fn with_state<R>(f: impl FnOnce(&mut WarnState) -> R) -> R {
    let mut guard = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let st = guard.get_or_insert_with(|| WarnState {
        filters: Object::new_list(default_filters()),
        once_registry: crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
            DictData::default(),
        )))),
        default_action: Object::from_static("default"),
        filters_version: 0,
        context: Object::None,
    });
    f(st)
}

// ---------------------------------------------------------------------------
// Module construction.
// ---------------------------------------------------------------------------

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_warnings"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static(
                "_warnings provides basic warning filtering support.\n\
                 It is a helper module to speed up interpreter start-up.",
            ),
        );
        // The ContextVar is created once per process (like the rest of
        // the state), on first access (see the `__getattr__` below: the
        // frozen `_contextvars` it is built from imports
        // `_collections_abc`, which interpreter start-up — the first
        // import of `_warnings` — has no other use for), and re-exposed by
        // every later (re-)import.
        let (filters, onceregistry, defaultaction, context) = with_state(|st| {
            (
                st.filters.clone(),
                st.once_registry.clone(),
                st.default_action.clone(),
                st.context.clone(),
            )
        });
        d.insert(DictKey(Object::from_static("filters")), filters);
        d.insert(DictKey(Object::from_static("_onceregistry")), onceregistry);
        d.insert(
            DictKey(Object::from_static("_defaultaction")),
            defaultaction,
        );
        if !matches!(context, Object::None) {
            d.insert(DictKey(Object::from_static("_warnings_context")), context);
        } else {
            // Not built yet: PEP 562 module `__getattr__` materialises it
            // on first access — from a running frame — so `from _warnings
            // import _warnings_context` in `warnings.py` never falls back
            // to the Python implementation half-way through its import
            // list. Until then no context can carry filters (setting one
            // needs the variable), so the filter search skips it.
            d.insert(
                DictKey(Object::from_static("__getattr__")),
                builtin_kw("__getattr__", |args, _| {
                    let name = args.first().map(Object::to_str).unwrap_or_default();
                    if name == "_warnings_context" {
                        if with_state(|st| matches!(st.context, Object::None)) {
                            if let Some(var) = new_context_var() {
                                with_state(|st| st.context = var);
                            }
                        }
                        let ctx = with_state(|st| st.context.clone());
                        if !matches!(ctx, Object::None) {
                            if let Ok(ip) = interp() {
                                let module = ip
                                    .module_cache()
                                    .modules
                                    .borrow()
                                    .get(&StrKey("_warnings"))
                                    .cloned();
                                if let Some(Object::Module(m)) = module {
                                    m.dict.borrow_mut().insert(
                                        DictKey(Object::from_static("_warnings_context")),
                                        ctx.clone(),
                                    );
                                }
                            }
                            return Ok(ctx);
                        }
                    }
                    Err(crate::error::attribute_error(format!(
                        "module '_warnings' has no attribute '{name}'"
                    )))
                }),
            );
        }
        d.insert(
            DictKey(Object::from_static("warn")),
            builtin_kw("warn", w_warn),
        );
        d.insert(
            DictKey(Object::from_static("warn_explicit")),
            builtin_kw("warn_explicit", w_warn_explicit),
        );
        // 3.14: the version bump requires the caller to hold the lock.
        d.insert(
            DictKey(Object::from_static("_filters_mutated_lock_held")),
            builtin_kw("_filters_mutated_lock_held", |_, _| {
                if !warnings_lock_held() {
                    return Err(runtime_error("warnings lock is not held"));
                }
                with_state(|st| st.filters_version += 1);
                Ok(Object::None)
            }),
        );
        d.insert(
            DictKey(Object::from_static("_acquire_lock")),
            builtin_kw("_acquire_lock", |_, _| {
                warnings_lock();
                Ok(Object::None)
            }),
        );
        d.insert(
            DictKey(Object::from_static("_release_lock")),
            builtin_kw("_release_lock", |_, _| {
                warnings_unlock()?;
                Ok(Object::None)
            }),
        );
    }
    Rc::new(PyModule {
        name: "_warnings".to_owned(),
        filename: None,
        dict,
    })
}

fn builtin_kw(
    name: &'static str,
    body: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(move |args| body(args, &[])),
        call_kw: Some(Box::new(body)),
    }))
}

// ---------------------------------------------------------------------------
// get_warnings_attr — the live `warnings` module attribute, or None.
// ---------------------------------------------------------------------------

/// `sys.modules['warnings']` (importing it when `try_import`), then the
/// named attribute — `get_warnings_attr` in `_warnings.c`. Attribute
/// misses and import failures both come back as `None`; the caller falls
/// back to the internal state.
/// Key strings the warning pipeline probes dicts with on every call, made
/// once so each probe reuses the string's memoized hash.
const K_VERSION: usize = 0;
const K_REGISTRY: usize = 1;
const K_NAME: usize = 2;
const K_WARNINGS: usize = 3;

fn wkey(k: usize) -> &'static Object {
    static KEYS: std::sync::OnceLock<[Object; 4]> = std::sync::OnceLock::new();
    &KEYS.get_or_init(|| {
        ["version", "__warningregistry__", "__name__", "warnings"].map(Object::from_static)
    })[k]
}

fn get_warnings_attr(attr: &str, try_import: bool) -> Option<Object> {
    let ip = interp().ok()?;
    let module = if try_import {
        ip.import_path("warnings").ok()?
    } else {
        ip.module_cache()
            .modules
            .borrow()
            .get(&DictKey(wkey(K_WARNINGS).clone()))
            .cloned()?
    };
    match &module {
        Object::Module(m) => m.dict.borrow().get(&StrKey(attr)).cloned(),
        other => ip.load_attr_public(other, attr).ok(),
    }
}

// ---------------------------------------------------------------------------
// Filter matching.
// ---------------------------------------------------------------------------

/// `check_matched`: `None` always matches, an exact `str` compares by
/// equality (the internal default filters are plain text), anything else
/// is assumed to be a compiled regex and dispatched to `.match(arg)`.
fn check_matched(obj: &Object, arg: &Object) -> Result<bool, RuntimeError> {
    match obj {
        Object::None => Ok(true),
        Object::Str(_) | Object::WStr(_) => member_eq(obj, arg),
        _ => {
            let ip = interp()?;
            let match_fn = ip.load_attr_public(obj, "match")?;
            let globals = ip.builtins_dict();
            let result = ip.call_object_with_globals(&match_fn, &[arg.clone()], &[], &globals)?;
            Ok(result.is_truthy())
        }
    }
}

fn issubclass_of(category: &Rc<TypeObject>, cat: &Object) -> Result<bool, RuntimeError> {
    match cat {
        Object::Type(k) => Ok(category.is_subclass_of(k)),
        Object::Tuple(items) => {
            for k in items.iter() {
                if issubclass_of(category, k)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
        _ => Err(type_error(
            "issubclass() arg 2 must be a class, a tuple of classes, or a union",
        )),
    }
}

fn action_str(action: &Object) -> Option<String> {
    match action {
        Object::Str(_) | Object::WStr(_) => Some(action.to_str()),
        _ => None,
    }
}

/// `get_filter`: refresh the last-known filters list from the live
/// `warnings.filters` attribute, then scan for the first matching 5-tuple.
/// Returns the action plus the matched item (`None` for the default
/// action, used only in the "Unrecognized action" error).
fn get_filter(
    category: &Rc<TypeObject>,
    text: &Object,
    lineno: i64,
    module: &Object,
) -> Result<(Object, Object), RuntimeError> {
    // 3.14: a `_warnings_context` value (set by `catch_warnings` under
    // context-aware warnings) supplies its own `_filters` list, searched
    // *instead of* the global one.
    match get_warnings_context_filters()? {
        Some(context_filters) => {
            if let Some(hit) = filter_search(
                category,
                text,
                lineno,
                module,
                "_warnings_context _filters",
                &context_filters,
            )? {
                return Ok(hit);
            }
        }
        None => {
            if let Some(live) = get_warnings_attr("filters", false) {
                with_state(|st| st.filters = live);
            }
            let filters = with_state(|st| st.filters.clone());
            let Object::List(list) = &filters else {
                return Err(value_error("_warnings.filters must be a list"));
            };
            if let Some(hit) = filter_search(category, text, lineno, module, "filters", list)? {
                return Ok(hit);
            }
        }
    }
    // No filter matched: the default action, refreshed from the live
    // `warnings.defaultaction` when present.
    if let Some(live) = get_warnings_attr("defaultaction", false) {
        with_state(|st| st.default_action = live);
    }
    Ok((with_state(|st| st.default_action.clone()), Object::None))
}

/// `get_warnings_context_filters`: the `_filters` list of the current
/// `_warnings_context` value, or `None` when the ContextVar is unset.
fn get_warnings_context_filters() -> Result<Option<Rc<RefCell<Vec<Object>>>>, RuntimeError> {
    let var = with_state(|st| st.context.clone());
    if matches!(var, Object::None) {
        return Ok(None);
    }
    // (An exact `ContextVar`, the one `_warnings` makes, read natively,
    // as C's `PyContextVar_Get` reads it.)
    let ctx = match crate::stdlib::contextvars_native::get_exact(&var, &Object::None) {
        Some(r) => r?,
        None => {
            let ip = interp()?;
            let get = ip.load_attr_public(&var, "get")?;
            let globals = ip.builtins_dict();
            ip.call_object_with_globals(&get, &[Object::None], &[], &globals)?
        }
    };
    if matches!(ctx, Object::None) {
        return Ok(None);
    }
    let ip = interp()?;
    let filters = ip.load_attr_public(&ctx, "_filters")?;
    match filters {
        Object::List(l) => Ok(Some(l)),
        _ => Err(value_error(
            "_filters of warnings._warnings_context must be a list",
        )),
    }
}

/// `filter_search`: scan one filters list for the first matching
/// 5-tuple, returning the action plus the matched item.
fn filter_search(
    category: &Rc<TypeObject>,
    text: &Object,
    lineno: i64,
    module: &Object,
    list_name: &str,
    list: &Rc<RefCell<Vec<Object>>>,
) -> Result<Option<(Object, Object)>, RuntimeError> {
    let mut i = 0usize;
    loop {
        // Re-borrow per iteration: a Python `.match()` call below can
        // re-enter and mutate the list (CPython walks it live too).
        let item = match list.borrow().get(i) {
            Some(it) => it.clone(),
            None => break,
        };
        let Object::Tuple(t) = &item else {
            return Err(value_error(format!(
                "warnings.{list_name} item {i} isn't a 5-tuple"
            )));
        };
        if t.len() != 5 {
            return Err(value_error(format!(
                "warnings.{list_name} item {i} isn't a 5-tuple"
            )));
        }
        let action = t[0].clone();
        if action_str(&action).is_none() {
            return Err(type_error(format!(
                "action must be a string, not '{}'",
                action.type_name_owned()
            )));
        }
        let good_msg = check_matched(&t[1], text)?;
        let good_mod = check_matched(&t[3], module)?;
        let is_subclass = issubclass_of(category, &t[2])?;
        let ln = t[4]
            .as_i64()
            .ok_or_else(|| type_error("filter lineno must be an int"))?;
        if good_msg && is_subclass && good_mod && (ln == 0 || lineno == ln) {
            return Ok(Some((action, item)));
        }
        i += 1;
    }
    Ok(None)
}

/// `get_once_registry`: the live `warnings.onceregistry` (validated as a
/// dict) or the last-known internal one.
fn get_once_registry() -> Result<Object, RuntimeError> {
    if let Some(live) = get_warnings_attr("onceregistry", false) {
        if !matches!(live, Object::Dict(_)) {
            return Err(type_error(format!(
                "_warnings.onceregistry must be a dict, not '{}'",
                live.type_name_owned()
            )));
        }
        with_state(|st| st.once_registry = live.clone());
        return Ok(live);
    }
    Ok(with_state(|st| st.once_registry.clone()))
}

// ---------------------------------------------------------------------------
// Registry bookkeeping.
// ---------------------------------------------------------------------------

/// `already_warned`: version-check (clearing a stale registry), then look
/// up `key`; optionally record it. Returns true when the warning was
/// already issued.
fn already_warned(
    registry: &Rc<RefCell<DictData>>,
    key: &Object,
    should_set: bool,
) -> Result<bool, RuntimeError> {
    let version = with_state(|st| st.filters_version);
    let version_key = DictKey(wkey(K_VERSION).clone());
    let stale = match registry.borrow().get(&version_key) {
        Some(Object::Int(v)) => *v != version,
        _ => true,
    };
    if stale {
        let mut reg = registry.borrow_mut();
        reg.clear();
        reg.insert(version_key, Object::Int(version));
    } else if let Some(hit) = registry.borrow().get(&DictKey(key.clone())) {
        if hit.is_truthy() {
            return Ok(true);
        }
    }
    if should_set {
        registry
            .borrow_mut()
            .insert(DictKey(key.clone()), Object::Bool(true));
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// Display.
// ---------------------------------------------------------------------------

/// The stderr fallback (`show_warning` in C), used only when the
/// `warnings` module (or its `_showwarnmsg`) is unavailable.
fn show_warning_fallback(
    ip: &mut Interp,
    filename: &Object,
    lineno: i64,
    text: &Object,
    category: &Rc<TypeObject>,
    sourceline: Option<&str>,
) {
    let text_str = ip.str_object(text).unwrap_or_else(|_| text.to_str());
    let mut out = format!(
        "{}:{lineno}: {}: {text_str}\n",
        filename.to_str(),
        category.name
    );
    if let Some(line) = sourceline {
        let stripped = line.trim_start_matches([' ', '\t', '\x0b', '\x0c']);
        out.push_str("  ");
        out.push_str(stripped);
        out.push('\n');
    }
    let stderr = {
        let modules = ip.module_cache().modules.borrow();
        match modules.get(&StrKey("sys")) {
            Some(Object::Module(m)) => m.dict.borrow().get(&StrKey("stderr")).cloned(),
            _ => None,
        }
    };
    let Some(stderr) = stderr else { return };
    if matches!(stderr, Object::None) {
        return;
    }
    let globals = ip.builtins_dict();
    if let Ok(write) = ip.load_attr_public(&stderr, "write") {
        let _ = ip.call_object_with_globals(&write, &[Object::from_str(out)], &[], &globals);
    }
}

/// `call_show_warning`: route through `warnings._showwarnmsg` with a
/// `warnings.WarningMessage` (file/line are always `None` on this path —
/// the Python hook re-derives them), falling back to plain stderr.
#[allow(clippy::too_many_arguments)]
fn call_show_warning(
    category: &Rc<TypeObject>,
    text: &Object,
    message: &Object,
    filename: &Object,
    lineno: i64,
    sourceline: Option<&str>,
    source: &Object,
) -> Result<(), RuntimeError> {
    let show_fn = get_warnings_attr("_showwarnmsg", true);
    let ip = interp()?;
    let Some(show_fn) = show_fn else {
        show_warning_fallback(ip, filename, lineno, text, category, sourceline);
        return Ok(());
    };
    if !is_callable(&show_fn) {
        return Err(type_error(
            "warnings._showwarnmsg() must be set to a callable",
        ));
    }
    let Some(warnmsg_cls) = get_warnings_attr("WarningMessage", false) else {
        return Err(runtime_error("unable to get warnings.WarningMessage"));
    };
    let globals = ip.builtins_dict();
    let msg = ip.call_object_with_globals(
        &warnmsg_cls,
        &[
            message.clone(),
            Object::Type(category.clone()),
            filename.clone(),
            Object::Int(lineno),
            Object::None,
            Object::None,
            source.clone(),
        ],
        &[],
        &globals,
    )?;
    let shown = ip.call_object_with_globals(&show_fn, &[msg.clone()], &[], &globals);
    // CPython decrefs the transient `WarningMessage` the moment
    // `_showwarnmsg` returns: unless the hook kept it, it dies here.
    drop(msg);
    shown?;
    Ok(())
}

// ---------------------------------------------------------------------------
// warn_explicit — the core pipeline.
// ---------------------------------------------------------------------------

/// `normalize_module`: strip a trailing `.py`, empty → `<unknown>`.
/// Operates on the filename *object* so surrogate-carrying names
/// (`WStr`) survive intact.
fn normalize_module(filename: &Object) -> Object {
    if let Object::WStr(cps) = filename {
        if cps.is_empty() {
            return Object::from_static("<unknown>");
        }
        let suffix: [u32; 3] = ['.' as u32, 'p' as u32, 'y' as u32];
        if cps.len() >= 3 && cps[cps.len() - 3..] == suffix {
            return Object::WStr(SharedSlice::from(&cps[..cps.len() - 3]));
        }
        return filename.clone();
    }
    let s = filename.to_str();
    if s.is_empty() {
        Object::from_static("<unknown>")
    } else if let Some(stem) = s.strip_suffix(".py") {
        Object::from_str(stem)
    } else {
        filename.clone()
    }
}

/// `category(message)`: a fresh warning instance.
fn new_warning(category: &Object, message: &Object) -> Result<Object, RuntimeError> {
    let ip = interp()?;
    let globals = ip.builtins_dict();
    ip.call_object_with_globals(category, &[message.clone()], &[], &globals)
}

fn is_warning_instance(obj: &Object) -> Option<Rc<TypeObject>> {
    if let Object::Instance(inst) = obj {
        let warning = crate::builtin_types::builtin_types().warning.clone();
        if inst.cls().is_subclass_of(&warning) {
            return Some(inst.cls());
        }
    }
    None
}

/// The C `warn_explicit`: normalise message/category, consult the
/// registry, pick a filter action, record, raise or show.
#[allow(clippy::too_many_arguments)]
fn warn_explicit_core(
    category: Object,
    message: Object,
    filename: &Object,
    lineno: i64,
    module: Option<Object>,
    registry: Object,
    sourceline: Option<&str>,
    source: Object,
) -> Result<Object, RuntimeError> {
    // 3.14 (`do_warn` / `warnings_warn_explicit_impl`): the whole
    // pipeline runs under the recursive warnings lock, so Python-level
    // `with _lock:` sections (filter mutation) serialise against it.
    warnings_lock();
    let r = warn_explicit_locked(
        category, message, filename, lineno, module, registry, sourceline, source,
    );
    warnings_unlock()?;
    r
}

#[allow(clippy::too_many_arguments)]
fn warn_explicit_locked(
    category: Object,
    message: Object,
    filename: &Object,
    lineno: i64,
    module: Option<Object>,
    registry: Object,
    sourceline: Option<&str>,
    source: Object,
) -> Result<Object, RuntimeError> {
    // A None module means "emitted late during shutdown, the warnings
    // machinery is gone" — safest to drop the warning.
    if matches!(module, Some(Object::None)) {
        return Ok(Object::None);
    }
    let registry_rc: Option<Rc<RefCell<DictData>>> = match &registry {
        Object::None => None,
        Object::Dict(d) => Some(d.clone()),
        _ => return Err(type_error("'registry' must be a dict or None")),
    };
    let module = match module {
        Some(m) => m,
        None => normalize_module(filename),
    };

    // Normalise: a Warning *instance* supplies both text (str(message))
    // and category (its class); otherwise the message is the text and a
    // fresh instance is built by calling the category. A built-in
    // category's instance is built only once something uses it (an
    // ignored or already-issued warning never does): its construction
    // runs no code anyone could observe.
    let (text, instance, category_cls) = match is_warning_instance(&message) {
        Some(cls) => {
            let text = Object::from_str(interp()?.str_object(&message)?);
            (text, Some(message), cls)
        }
        None => {
            let Object::Type(cls) = &category else {
                return Err(type_error(format!(
                    "category must be a Warning subclass, not '{}'",
                    category.type_name_owned()
                )));
            };
            let cls = cls.clone();
            if cls.flags.is_builtin {
                (message, None, cls)
            } else {
                let instance = new_warning(&category, &message)?;
                (message, Some(instance), cls)
            }
        }
    };
    let message = || match &instance {
        Some(m) => Ok(m.clone()),
        None => new_warning(&category, &text),
    };

    let key = Object::new_tuple_array([
        text.clone(),
        Object::Type(category_cls.clone()),
        Object::Int(lineno),
    ]);
    if let Some(reg) = &registry_rc {
        if already_warned(reg, &key, false)? {
            return Ok(Object::None);
        }
    }

    let (action_obj, item) = get_filter(&category_cls, &text, lineno, &module)?;
    let action = action_str(&action_obj).unwrap_or_default();

    if action == "error" {
        return Err(RuntimeError::PyException(PyException::new(message()?)));
    }
    if action == "ignore" {
        return Ok(Object::None);
    }

    // Record, *except* for "always"/"all".
    let mut suppressed = false;
    if action != "always" && action != "all" {
        if let Some(reg) = &registry_rc {
            reg.borrow_mut()
                .insert(DictKey(key.clone()), Object::Bool(true));
        }
        if action == "once" {
            // With a caller registry, "once" dedupes in *it* under the
            // (text, category) altkey; otherwise in the global
            // once-registry (CPython's `get_once_registry`).
            let once_rc = match &registry_rc {
                Some(reg) => reg.clone(),
                None => {
                    let Object::Dict(d) = get_once_registry()? else {
                        return Err(type_error("_warnings.onceregistry must be a dict"));
                    };
                    d
                }
            };
            let altkey =
                Object::new_tuple_array([text.clone(), Object::Type(category_cls.clone())]);
            suppressed = already_warned(&once_rc, &altkey, true)?;
        } else if action == "module" {
            if let Some(reg) = &registry_rc {
                let altkey = Object::new_tuple_array([
                    text.clone(),
                    Object::Type(category_cls.clone()),
                    Object::Int(0),
                ]);
                suppressed = already_warned(reg, &altkey, true)?;
            }
        } else if action != "default" {
            let ip = interp()?;
            let action_repr = ip.repr_object(&action_obj)?;
            let item_repr = ip.repr_object(&item)?;
            return Err(runtime_error(format!(
                "Unrecognized action ({action_repr}) in warnings.filters:\n {item_repr}"
            )));
        }
    }

    if !suppressed {
        call_show_warning(
            &category_cls,
            &text,
            &message()?,
            filename,
            lineno,
            sourceline,
            &source,
        )?;
    }
    Ok(Object::None)
}

// ---------------------------------------------------------------------------
// gh-86298 — module_globals → loader → source line.
// ---------------------------------------------------------------------------

/// `importlib._bootstrap_external._bless_my_loader` (gh-97850): resolve
/// the loader out of a `module_globals` dict, deprecating the legacy
/// `__loader__`-only shapes. `Ok(None)` means "no loader, no source" with
/// no error.
fn bless_my_loader(mg: &Rc<RefCell<DictData>>) -> Result<Option<Object>, RuntimeError> {
    let loader = mg
        .borrow()
        .get(&StrKey("__loader__"))
        .cloned()
        .unwrap_or(Object::None);
    let spec = mg.borrow().get(&StrKey("__spec__")).cloned();

    if matches!(loader, Object::None) {
        match &spec {
            None => return Ok(None),
            Some(Object::None) => {
                return Err(value_error("Module globals is missing a __spec__.loader"))
            }
            Some(_) => {}
        }
    }

    // getattr(spec, 'loader', missing): None distinguishes "attribute is
    // None" from "attribute missing" via the Option.
    let spec_loader: Option<Object> = match &spec {
        None | Some(Object::None) => None,
        Some(s) => interp()?.load_attr_public(s, "loader").ok(),
    };
    let spec_loader_missing = spec_loader.is_none();
    let spec_loader = spec_loader.filter(|l| !matches!(l, Object::None));

    let deprecate = |msg: &str| -> Result<(), RuntimeError> {
        let cls = crate::builtin_types::builtin_types()
            .deprecation_warning
            .clone();
        warn_with_context(
            Object::from_str(msg),
            Object::Type(cls),
            1,
            Object::None,
            &[],
        )
        .map(|_| ())
    };

    let spec_loader = match spec_loader {
        Some(l) => l,
        None => {
            if matches!(loader, Object::None) {
                let msg = "Module globals is missing a __spec__.loader";
                return Err(
                    if spec_loader_missing && !matches!(spec, Some(Object::None)) {
                        RuntimeError::PyException(PyException::new(
                            crate::builtin_types::make_exception_with_class(
                                crate::builtin_types::builtin_types()
                                    .by_name("AttributeError")
                                    .expect("AttributeError exists"),
                                msg,
                            ),
                        ))
                    } else {
                        value_error(msg)
                    },
                );
            }
            deprecate("Module globals is missing a __spec__.loader")?;
            loader.clone()
        }
    };

    if !matches!(loader, Object::None) && !member_eq(&loader, &spec_loader)? {
        deprecate("Module globals; __loader__ != __spec__.loader")?;
        return Ok(Some(loader));
    }
    Ok(Some(spec_loader))
}

/// `get_source_line`: bless the loader, call its optional
/// `get_source(name)`, split and pick line `lineno`. Shape problems
/// (bad `splitlines` result, out-of-range line) are swallowed — only the
/// bless errors propagate (bpo-31285 / gh-86298).
fn get_source_line(
    mg: &Rc<RefCell<DictData>>,
    lineno: i64,
) -> Result<Option<String>, RuntimeError> {
    let Some(loader) = bless_my_loader(mg)? else {
        return Ok(None);
    };
    let Some(module_name) = mg.borrow().get(&StrKey("__name__")).cloned() else {
        return Ok(None);
    };
    let ip = interp()?;
    let Ok(get_source) = ip.load_attr_public(&loader, "get_source") else {
        return Ok(None);
    };
    let globals = ip.builtins_dict();
    let source = ip.call_object_with_globals(&get_source, &[module_name], &[], &globals)?;
    if matches!(source, Object::None) {
        return Ok(None);
    }
    let Ok(splitlines) = ip.load_attr_public(&source, "splitlines") else {
        return Ok(None);
    };
    let Ok(lines) = ip.call_object_with_globals(&splitlines, &[], &[], &globals) else {
        return Ok(None);
    };
    let Object::List(lines) = &lines else {
        return Ok(None);
    };
    if lineno < 1 {
        return Ok(None);
    }
    let line = lines.borrow().get(lineno as usize - 1).cloned();
    Ok(line.map(|l| l.to_str()))
}

// ---------------------------------------------------------------------------
// warn — caller-context discovery.
// ---------------------------------------------------------------------------

/// `is_internal_frame`: importlib machinery frames are skipped when
/// resolving `stacklevel`.
fn is_internal_filename(filename: &str) -> bool {
    filename.contains("importlib") && filename.contains("_bootstrap")
}

/// `setup_context`: walk the caller's frame stack per `stacklevel`,
/// returning (filename, lineno, module-name object, registry) — the
/// registry being the frame globals' `__warningregistry__`, created on
/// demand. With no frame left (late shutdown), CPython 3.13 attributes
/// the warning to `<sys>:0` against the `sys` module dict.
fn setup_context(
    stacklevel: i64,
    skip_file_prefixes: &[String],
) -> Result<(Object, i64, Object, Object), RuntimeError> {
    // Per-thread frame stack, with the interpreter's own as a fallback
    // (shutdown finalizers run `__del__` without re-activating handles —
    // same fallback `sys._getframe` keeps).
    let frames: Option<crate::object::FrameStack> = crate::vm_singletons::current_frame_stack()
        .or_else(|| interp().ok().map(|ip| ip.frame_stack.clone()));
    // The walk only needs filename / lineno / globals: the running
    // interpreter's whole stack (lean activations included) answers
    // without pushing shells or materialising frames (RFC 0058); another
    // stack's spine is made whole first.
    let ip = interp().ok();
    let whole = match (&ip, &frames) {
        (Some(ip), Some(fs)) if Rc::ptr_eq(&ip.frame_stack, fs) => true,
        _ => {
            crate::builtins::sync_frame_spine();
            false
        }
    };
    type Ctx = (Rc<weavepy_compiler::CodeObject>, u32, Rc<RefCell<DictData>>);
    let at = |d: usize| -> Option<Ctx> {
        if whole {
            return ip.as_ref()?.frame_context_at(d);
        }
        let fs = frames.as_ref()?;
        let stack = fs.borrow();
        let shell = stack.get(stack.len().checked_sub(1 + d)?)?;
        Some((
            (*shell.code).clone(),
            shell.current_lineno(),
            (*shell.globals).clone(),
        ))
    };
    let total = match (whole, &ip, &frames) {
        (true, Some(ip), _) => ip.stack_depth(),
        (_, _, Some(fs)) => fs.borrow().len(),
        _ => 0,
    };
    let is_internal =
        |d: usize| at(d).is_some_and(|(code, _, _)| is_internal_filename(&code.filename));
    let to_skip = |d: usize| {
        at(d).is_some_and(|(code, _, _)| {
            is_internal_filename(&code.filename)
                || skip_file_prefixes
                    .iter()
                    .any(|p| code.filename.starts_with(p.as_str()))
        })
    };
    let frame = if total == 0 {
        None
    } else {
        let mut d = 0usize;
        let mut level = stacklevel;
        if level <= 0 || is_internal(0) {
            while level > 1 && d < total {
                d += 1;
                level -= 1;
            }
        } else {
            while level > 1 && d < total {
                // next_external_frame: hop to the next non-internal,
                // non-skipped frame.
                loop {
                    d += 1;
                    if d >= total || !to_skip(d) {
                        break;
                    }
                }
                level -= 1;
            }
        }
        if d >= total {
            None
        } else {
            at(d)
        }
    };

    let (globals, filename, lineno) = match frame {
        Some((code, line, globals)) => {
            let filename = crate::builtins::code_synthetic_attr(&code, "co_filename")
                .unwrap_or_else(|| Object::from_str(&*code.filename));
            (globals, filename, i64::from(line))
        }
        None => {
            // Late-shutdown / no-frame warning: attributed to `<sys>:0`,
            // registry parked in the sys module dict.
            let ip = interp()?;
            let sysdict = {
                let modules = ip.module_cache().modules.borrow();
                match modules.get(&StrKey("sys")) {
                    Some(Object::Module(m)) => m.dict.clone(),
                    _ => Rc::new(RefCell::new(DictData::default())),
                }
            };
            (sysdict, Object::from_static("<sys>"), 0)
        }
    };

    let registry_key = DictKey(wkey(K_REGISTRY).clone());
    let registry = match globals.borrow().get(&registry_key) {
        Some(r) => Some(r.clone()),
        None => None,
    };
    let registry = match registry {
        Some(r) => r,
        None => {
            let fresh =
                crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(DictData::default()))));
            globals.borrow_mut().insert(registry_key, fresh.clone());
            fresh
        }
    };
    let module = match globals.borrow().get(&DictKey(wkey(K_NAME).clone())) {
        Some(Object::None) | None => Object::from_static("<string>"),
        Some(m) => m.clone(),
    };
    Ok((filename, lineno, module, registry))
}

/// `get_category`: a Warning instance dictates its own class; None means
/// UserWarning; anything else must be a Warning subclass.
fn get_category(message: &Object, category: &Object) -> Result<Rc<TypeObject>, RuntimeError> {
    if let Some(cls) = is_warning_instance(message) {
        return Ok(cls);
    }
    let bt = crate::builtin_types::builtin_types();
    let cls = match category {
        Object::None => bt.user_warning.clone(),
        Object::Type(t) => t.clone(),
        other => {
            return Err(type_error(format!(
                "category must be a Warning subclass, not '{}'",
                other.type_name_owned()
            )))
        }
    };
    if !cls.is_subclass_of(&bt.warning) {
        return Err(type_error(format!(
            "category must be a Warning subclass, not '{}'",
            cls.name
        )));
    }
    Ok(cls)
}

/// `do_warn`: the shared body of `warn()` (and the bless deprecations).
fn warn_with_context(
    message: Object,
    category: Object,
    stacklevel: i64,
    source: Object,
    skip_file_prefixes: &[String],
) -> Result<Object, RuntimeError> {
    let category_cls = get_category(&message, &category)?;
    let (filename, lineno, module, registry) = setup_context(stacklevel, skip_file_prefixes)?;
    warn_explicit_core(
        Object::Type(category_cls),
        message,
        &filename,
        lineno,
        Some(module),
        registry,
        None,
        source,
    )
}

// ---------------------------------------------------------------------------
// Entry points.
// ---------------------------------------------------------------------------

fn arg_or_kw<'a>(
    args: &'a [Object],
    kwargs: &'a [(String, Object)],
    pos: usize,
    name: &str,
) -> Option<&'a Object> {
    if let Some(v) = args.get(pos) {
        return Some(v);
    }
    kwargs.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

/// `warn(message, category=None, stacklevel=1, source=None, *,
/// skip_file_prefixes=())`.
fn w_warn(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let message = arg_or_kw(args, kwargs, 0, "message")
        .cloned()
        .ok_or_else(|| type_error("warn() missing required argument: 'message' (pos 1)"))?;
    let category = arg_or_kw(args, kwargs, 1, "category")
        .cloned()
        .unwrap_or(Object::None);
    let stacklevel = match arg_or_kw(args, kwargs, 2, "stacklevel") {
        None => 1,
        Some(o) => o
            .as_i64()
            .ok_or_else(|| type_error("'stacklevel' must be an integer"))?,
    };
    let source = arg_or_kw(args, kwargs, 3, "source")
        .cloned()
        .unwrap_or(Object::None);
    let mut prefixes: Vec<String> = Vec::new();
    let mut stacklevel = stacklevel;
    if let Some((_, v)) = kwargs.iter().find(|(k, _)| k == "skip_file_prefixes") {
        let Object::Tuple(items) = v else {
            return Err(type_error(format!(
                "warn() argument 'skip_file_prefixes' must be a tuple, not {}",
                v.type_name_owned()
            )));
        };
        for it in items.iter() {
            match it {
                Object::Str(_) | Object::WStr(_) => prefixes.push(it.to_str()),
                _ => {
                    return Err(type_error(
                        "warn() argument 'skip_file_prefixes' must be a tuple of strs",
                    ))
                }
            }
        }
        // A non-empty prefix set means "attribute the warning to code
        // outside these files" — never the immediate caller.
        if !prefixes.is_empty() && stacklevel < 2 {
            stacklevel = 2;
        }
    }
    warn_with_context(message, category, stacklevel, source, &prefixes)
}

/// `warn_explicit(message, category, filename, lineno, module=None,
/// registry=None, module_globals=None, source=None)`.
fn w_warn_explicit(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let message = arg_or_kw(args, kwargs, 0, "message")
        .cloned()
        .ok_or_else(|| {
            type_error("warn_explicit() missing required argument: 'message' (pos 1)")
        })?;
    let category = arg_or_kw(args, kwargs, 1, "category")
        .cloned()
        .ok_or_else(|| {
            type_error("warn_explicit() missing required argument: 'category' (pos 2)")
        })?;
    let filename = match arg_or_kw(args, kwargs, 2, "filename") {
        Some(f @ (Object::Str(_) | Object::WStr(_))) => f.clone(),
        Some(other) => {
            return Err(type_error(format!(
                "warn_explicit() argument 'filename' must be str, not {}",
                other.type_name_owned()
            )))
        }
        None => {
            return Err(type_error(
                "warn_explicit() missing required argument: 'filename' (pos 3)",
            ))
        }
    };
    let lineno = match arg_or_kw(args, kwargs, 3, "lineno") {
        Some(o) => o
            .as_i64()
            .ok_or_else(|| type_error("'lineno' must be an integer"))?,
        None => {
            return Err(type_error(
                "warn_explicit() missing required argument: 'lineno' (pos 4)",
            ))
        }
    };
    let module = arg_or_kw(args, kwargs, 4, "module").cloned();
    let registry = arg_or_kw(args, kwargs, 5, "registry")
        .cloned()
        .unwrap_or(Object::None);
    let module_globals = arg_or_kw(args, kwargs, 6, "module_globals")
        .cloned()
        .unwrap_or(Object::None);
    let source = arg_or_kw(args, kwargs, 7, "source")
        .cloned()
        .unwrap_or(Object::None);

    let sourceline: Option<String> = match &module_globals {
        Object::None => None,
        Object::Dict(mg) => get_source_line(mg, lineno)?,
        other => {
            return Err(type_error(format!(
                "module_globals must be a dict, not '{}'",
                other.type_name_owned()
            )))
        }
    };

    warn_explicit_core(
        category,
        message,
        &filename,
        lineno,
        module,
        registry,
        sourceline.as_deref(),
        source,
    )
}
