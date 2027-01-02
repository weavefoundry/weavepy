//! `_weave_contextvars`: native bodies for the frozen `contextvars`
//! classes (PEP 567), CPython's `Python/context.c` in spirit.
//!
//! The classes stay Python classes with `__slots__` (their reprs, the
//! `Mapping` surface of `Context`, `__class_getitem__` and the
//! subclassing guard are rare paths), and `contextvars.install` hands
//! them to [`install`]. The hot operations are native: `ContextVar.get`,
//! `set` and `reset`, `Context.run` and `copy`, and `copy_context`.
//! asyncio calls them for every task step and every scheduled callback.
//!
//! A context's mapping is a `dict` in its `_data` slot, shared between
//! copies and copied on the first write while shared (CPython shares an
//! immutable HAMT instead): `copy_context()` is O(1), and a `set` in a
//! context whose mapping no copy shares mutates it in place. The
//! mapping's strong count tells whether it's shared; a transient
//! reference held elsewhere only costs a spurious copy.
//!
//! Each OS thread has its own current context, created empty on first
//! use (a new thread doesn't inherit its creator's values). Greenlets
//! swap it through [`take_current`] and [`set_current`].
//!
//! A copy no Python code can see yet needn't be a `Context` at all: a
//! [`snapshot`] is the copied mapping itself (an `Object::Dict`), which
//! asyncio keeps for a task and for the callbacks it schedules, and
//! [`run_in_snapshot`] runs code over it as an unnamed current context.
//! The `Context` is built only when something asks for one (a
//! `ContextVar.set` or `reset`, `copy_context()`'s caller doesn't count:
//! it gets a copy), and the run hands it back so its owner keeps it. A
//! task's context so costs nothing until it's used (CPython's costs one
//! small object; a `Context` here is an instance and its slots).

use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{runtime_error, type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::shared_value::SharedSlice;
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, SlotStorage, TypeObject};

// Slot positions (hints; the name is always checked).
const CTX_DATA: usize = 0;
const CTX_ENTERED: usize = 1;
const CTX_PREV: usize = 2;
const VAR_DEFAULT: usize = 1;
const TOK_VAR: usize = 0;
const TOK_OLD: usize = 1;
const TOK_USED: usize = 2;
const TOK_CTX: usize = 3;

/// The installed classes and the slot layouts natively built instances
/// share.
pub(crate) struct State {
    context_cls: Rc<TypeObject>,
    var_cls: Rc<TypeObject>,
    token_cls: Rc<TypeObject>,
    /// `Token.MISSING`.
    missing: Object,
    context_layout: SharedSlice<DictKey>,
    token_layout: SharedSlice<DictKey>,
}

/// The most recently installed classes' state (a re-imported
/// `contextvars` installs fresh classes; instances of the earlier ones
/// keep working through the state on their own class).
static STATE: parking_lot::RwLock<Option<Rc<State>>> = parking_lot::RwLock::new(None);

fn state() -> Result<Rc<State>, RuntimeError> {
    STATE
        .read()
        .clone()
        .ok_or_else(|| runtime_error("contextvars is not initialized"))
}

type Ext = Rc<dyn std::any::Any + Send + Sync>;

/// The state [`install`] hung on `obj`'s class, if any.
fn ext_of(obj: &Object) -> Option<Ext> {
    match obj {
        Object::Instance(i) => i.class.borrow().native_ext.get().cloned(),
        _ => None,
    }
}

/// `obj` is an instance of exactly the class `pick` selects from the
/// state on its class: that state.
fn installed_as(obj: &Object, pick: fn(&State) -> &Rc<TypeObject>) -> Option<Ext> {
    let ext = ext_of(obj)?;
    let st = ext.downcast_ref::<State>()?;
    is_exact(obj, pick(st)).then_some(ext)
}

thread_local! {
    /// The thread's current context (`None` until first used). Never
    /// dropped at thread exit: the interpreter may be gone by then.
    static CURRENT: std::mem::ManuallyDrop<std::cell::RefCell<Object>> =
        const { std::mem::ManuallyDrop::new(std::cell::RefCell::new(Object::None)) };
    /// Advanced whenever the current context changes or a context's
    /// mapping is written (see [`generation`]).
    static GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// The last [`GENERATION`] handed out, on any thread: every stamp is
/// unique to its thread and moment.
static GENERATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Note a change of the current context or of a mapping.
#[inline]
fn bump() {
    let next = GENERATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let _ = GENERATION.try_with(|g| g.set(next));
}

/// A stamp that stays the same while the thread's current context and
/// every context's mapping do, unique across threads (`0` for none): what
/// a reader of the current context's values (`decimal`'s `getcontext`) may
/// cache against.
#[inline]
pub fn generation() -> u64 {
    GENERATION.try_with(std::cell::Cell::get).unwrap_or(0)
}

thread_local! {
    /// The last unnamed snapshot [`current`] built a `Context` for: the
    /// snapshot's mapping and the `Context`, by address (see
    /// [`current_for`]).
    static BUILT_FROM: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

thread_local! {
    /// The last variable the C API asked for that had no value in the
    /// thread's current context: the [`GENERATION`] and its address. (One
    /// made later at the same address has none either, until a value is
    /// set, which is another generation.)
    static UNSET: std::cell::Cell<(u64, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// The context-switch watcher (`_testcapi`'s `PyContext_AddWatcher`
/// fixture), called with the new current context after every switch.
static SWITCH_HOOK: parking_lot::Mutex<Option<Object>> = parking_lot::Mutex::new(None);
static HOOK_SET: AtomicBool = AtomicBool::new(false);

fn interp<'a>() -> Result<&'a mut crate::Interpreter, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| runtime_error("contextvars: no running interpreter"))?;
    // SAFETY: published by an enclosing VM frame still live on this
    // thread; the GIL keeps the access exclusive.
    Ok(unsafe { &mut *ptr })
}

fn call(f: &Object, args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let interp = interp()?;
    let globals = interp.builtins_dict();
    interp.call(f, args, kwargs, &globals)
}

fn repr(obj: &Object) -> String {
    match interp() {
        Ok(interp) => {
            let globals = interp.builtins_dict();
            interp
                .repr_of(obj, &globals)
                .unwrap_or_else(|_| format!("<{} object>", obj.type_name_owned()))
        }
        Err(_) => format!("<{} object>", obj.type_name()),
    }
}

fn fire_switch_hook(ctx: &Object) -> Result<(), RuntimeError> {
    if !HOOK_SET.load(Ordering::Relaxed) {
        return Ok(());
    }
    let hook = SWITCH_HOOK.lock().clone();
    match hook {
        Some(h) => call(&h, std::slice::from_ref(ctx), &[]).map(drop),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------
// Instances.

fn is_exact(obj: &Object, cls: &Rc<TypeObject>) -> bool {
    matches!(obj, Object::Instance(i) if Rc::ptr_eq(&i.class.borrow(), cls))
}

fn new_dict() -> Object {
    let d = Object::Dict(Rc::new(RefCell::new(DictData::default())));
    crate::gc_trace::track_built(&d);
    d
}

/// A natively built `Context` over `data` (shared, not copied).
fn new_context(st: &State, data: Object) -> Object {
    let inst = PyInstance::with_slots(
        st.context_cls.clone(),
        SlotStorage::from_layout_array(
            st.context_layout.clone(),
            [data, Object::Bool(false), Object::None],
        ),
    );
    let obj = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&obj);
    obj
}

fn new_token(st: &State, var: Object, old: Object, ctx: Object) -> Object {
    let inst = PyInstance::with_slots(
        st.token_cls.clone(),
        SlotStorage::from_layout_array(
            st.token_layout.clone(),
            [var, old, Object::Bool(false), ctx],
        ),
    );
    let obj = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&obj);
    obj
}

/// A context's mapping (the `dict` in its `_data` slot).
fn data_of(ctx: &PyInstance) -> Option<Rc<RefCell<DictData>>> {
    match ctx.slots.borrow().get_hinted(CTX_DATA, "_data") {
        Some(Object::Dict(d)) => Some(d.clone()),
        _ => None,
    }
}

thread_local! {
    /// The places that variables last had in a context's mapping, by the
    /// variable's address (see [`place_of`]).
    static PLACES: [std::cell::Cell<u32>; 32] = const { [const { std::cell::Cell::new(0) }; 32] };
}

/// Where `d`, a context's mapping, has the variable `var`. Contexts are copies
/// of one another, so a variable's place seldom changes: the last one is tried
/// first, and holds if `var` itself is the key there.
#[inline]
fn place_of(d: &DictData, var: &Rc<PyInstance>) -> Option<usize> {
    let addr = Rc::as_ptr(var) as usize;
    let is_var = |at: usize| {
        d.get_index(at)
            .is_some_and(|(k, _)| matches!(&k.0, Object::Instance(i) if Rc::ptr_eq(i, var)))
    };
    let slot = ((addr >> 4) ^ (addr >> 9)) % 32;
    PLACES.with(|p| {
        let last = p[slot].get() as usize;
        if is_var(last) {
            return Some(last);
        }
        let at = d.get_index_of(&DictKey(Object::Instance(var.clone())))?;
        if let Ok(at) = u32::try_from(at) {
            p[slot].set(at);
        }
        Some(at)
    })
}

/// The value of `var` in the thread's current context, if it has one.
#[inline]
fn current_value(var: &Rc<PyInstance>) -> Option<Object> {
    let read = |d: &Rc<RefCell<DictData>>| {
        let d = d.borrow();
        let at = place_of(&d, var)?;
        d.get_index(at).map(|(_, v)| v.clone())
    };
    CURRENT.with(|c| match &*c.borrow() {
        Object::Instance(ctx) => match ctx.slots.borrow().get_hinted(CTX_DATA, "_data") {
            Some(Object::Dict(d)) => read(d),
            _ => None,
        },
        Object::Dict(d) => read(d),
        _ => None,
    })
}

/// The thread's current context, created (empty) on first use, and
/// built if it's a [`snapshot`] running unnamed (the run that entered it
/// finds the `Context` in its place when it leaves).
fn current(st: &State) -> Object {
    CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        match &*c {
            Object::None => {
                bump();
                *c = new_context(st, new_dict());
            }
            Object::Dict(d) => {
                bump();
                let from = Rc::as_ptr(d) as usize;
                let data = std::mem::replace(&mut *c, Object::None);
                *c = new_entered_context(st, data);
                if let Object::Instance(i) = &*c {
                    BUILT_FROM.with(|b| b.set((from, Rc::as_ptr(i) as usize)));
                }
            }
            _ => {}
        }
        c.clone()
    })
}

/// A `Context` over `data`, already entered (it stands for the unnamed
/// one a [`run_in_snapshot`] entered).
fn new_entered_context(st: &State, data: Object) -> Object {
    let ctx = new_context(st, data);
    if let Object::Instance(i) = &ctx {
        if let Some(slot) = i.slots.borrow_mut().get_hinted_mut(CTX_ENTERED, "_entered") {
            *slot = Object::Bool(true);
        }
    }
    ctx
}

/// The thread's current context, built if it's an unnamed snapshot
/// (`None` if there's none yet).
fn current_built() -> Object {
    let unnamed = CURRENT.with(|c| matches!(*c.borrow(), Object::Dict(_)));
    if unnamed {
        if let Ok(st) = state() {
            return current(&st);
        }
    }
    CURRENT.with(|c| c.borrow().clone())
}

/// The thread's current context, or `None` before one exists. For
/// greenlet switches: the slot is emptied.
pub(crate) fn take_current() -> Object {
    let _ = current_built();
    CURRENT.with(|c| {
        bump();
        std::mem::replace(&mut *c.borrow_mut(), Object::None)
    })
}

/// The thread's current context without creating one (`None` if none).
pub(crate) fn peek_current() -> Object {
    current_built()
}

/// The current context's mapping, if there's a current context, for a
/// reader that runs no code (see [`peek_current`]).
pub(crate) fn peek_current_data() -> Option<Rc<RefCell<DictData>>> {
    CURRENT.with(|c| match &*c.borrow() {
        Object::Dict(d) => Some(d.clone()),
        Object::Instance(i) => data_of(i),
        _ => None,
    })
}

/// Make `ctx` (a context or `None`) the thread's current one.
pub(crate) fn set_current(ctx: Object) {
    let old = CURRENT.with(|c| {
        bump();
        std::mem::replace(&mut *c.borrow_mut(), ctx)
    });
    drop(old);
}

/// For an OS thread that goes on to run another Python thread (see
/// `thread_real`'s worker pool): no current context, as a new thread starts with.
pub(crate) fn reset_thread() {
    set_current(Object::None);
    let _ = BUILT_FROM.try_with(|b| b.set((0, 0)));
}

/// `contextvars.copy_context()`, for native callers (asyncio, C).
///
/// # Errors
/// `contextvars` has not been imported yet.
pub fn copy_current() -> Result<Object, RuntimeError> {
    context_over(current_data()?)
}

/// A copy of the current context that no Python code sees yet: its
/// mapping (an `Object::Dict`), which [`run_in_snapshot`] runs code over
/// and [`built`] makes a `Context` of. (A `Context` while a switch hook
/// watches, which must be handed the context each switch enters.)
pub(crate) fn snapshot() -> Result<Object, RuntimeError> {
    if HOOK_SET.load(Ordering::Relaxed) {
        return copy_current();
    }
    Ok(Object::Dict(current_data()?))
}

/// `ctx`, a context or a [`snapshot`], as a `Context`.
pub(crate) fn built(ctx: Object) -> Result<Object, RuntimeError> {
    match ctx {
        Object::Dict(d) => context_over(d),
        ctx => Ok(ctx),
    }
}

/// Whether the current context is `data` running unnamed (see
/// [`run_in_snapshot`]), not yet built.
pub(crate) fn running_unnamed(data: &Rc<RefCell<DictData>>) -> bool {
    CURRENT.with(|c| matches!(&*c.borrow(), Object::Dict(d) if Rc::ptr_eq(d, data)))
}

/// The current context, built, if it stands for the snapshot `data`: the
/// snapshot runs unnamed, or the current `Context` was built for it (see
/// [`run_in_snapshot`]). For the snapshot's owner, which keeps it.
pub(crate) fn current_for(data: &Rc<RefCell<DictData>>) -> Result<Option<Object>, RuntimeError> {
    if running_unnamed(data) {
        let st = state()?;
        return Ok(Some(current(&st)));
    }
    let (from, built) = BUILT_FROM.with(std::cell::Cell::get);
    if from != Rc::as_ptr(data) as usize {
        return Ok(None);
    }
    Ok(CURRENT.with(|c| match &*c.borrow() {
        cur @ Object::Instance(i) if Rc::as_ptr(i) as usize == built => Some(cur.clone()),
        _ => None,
    }))
}

/// `ctx.run(f, *args)` for native callers, `ctx` a context or a
/// [`snapshot`]: a snapshot runs as an unnamed current context, and the
/// `Context` built for it on the way (if anything asked for one) comes
/// back with the result, for the snapshot's owner to keep.
pub(crate) fn run_in_snapshot(
    ctx: &Object,
    f: &Object,
    args: &[Object],
) -> (Result<Object, RuntimeError>, Option<Object>) {
    let Object::Dict(_) = ctx else {
        return (run_in_context(ctx, f, args), None);
    };
    let prev = CURRENT.with(|c| {
        bump();
        std::mem::replace(&mut *c.borrow_mut(), ctx.clone())
    });
    let hooked = HOOK_SET.load(Ordering::Relaxed);
    let mut result = if hooked {
        // The hook is handed the context: build it.
        let entered = state().map(|st| current(&st));
        match entered.and_then(|c| fire_switch_hook(&c)) {
            Ok(()) => call(f, args, &[]),
            Err(e) => Err(e),
        }
    } else {
        call(f, args, &[])
    };
    let me = CURRENT.with(|c| {
        bump();
        std::mem::replace(&mut *c.borrow_mut(), prev.clone())
    });
    let made = match me {
        Object::Instance(i) => {
            if let Some(slot) = i.slots.borrow_mut().get_hinted_mut(CTX_ENTERED, "_entered") {
                *slot = Object::Bool(false);
            }
            Some(Object::Instance(i))
        }
        _ => None,
    };
    if hooked {
        if let Err(e) = fire_switch_hook(&prev) {
            if result.is_ok() {
                result = Err(e);
            }
        }
    }
    (result, made)
}

/// The current context's mapping, shared: a snapshot of it, as
/// [`copy_current`] would take, for a caller that may never need the
/// `Context` itself (a later `ContextVar.set` copies a shared mapping
/// before writing, so the snapshot never changes).
pub(crate) fn current_data() -> Result<Rc<RefCell<DictData>>, RuntimeError> {
    if let Some(d) = peek_current_data() {
        return Ok(d);
    }
    let st = state()?;
    let cur = current(&st);
    let Object::Instance(i) = &cur else {
        unreachable!("the current context is an instance")
    };
    Ok(data_of(i).unwrap_or_else(new_dict_raw))
}

/// A `Context` over a [`current_data`] snapshot: the copy it stands for.
pub(crate) fn context_over(data: Rc<RefCell<DictData>>) -> Result<Object, RuntimeError> {
    let st = state()?;
    Ok(new_context(&st, Object::Dict(data)))
}

fn new_dict_raw() -> Rc<RefCell<DictData>> {
    match new_dict() {
        Object::Dict(d) => d,
        _ => unreachable!(),
    }
}

/// Whether `obj` is a `contextvars.Context`.
pub(crate) fn is_context(obj: &Object) -> bool {
    installed_as(obj, |st| &st.context_cls).is_some()
}

// ---------------------------------------------------------------------
// ContextVar.

/// The `ContextVar` receiver, and the state on its class.
fn var_receiver<'a>(
    args: &'a [Object],
    method: &str,
) -> Result<(&'a Rc<PyInstance>, Ext), RuntimeError> {
    match args.first() {
        Some(obj @ Object::Instance(i)) => match installed_as(obj, |st| &st.var_cls) {
            Some(ext) => Ok((i, ext)),
            None => Err(not_applicable(method, "ContextVar", obj)),
        },
        Some(other) => Err(not_applicable(method, "ContextVar", other)),
        None => Err(type_error(format!(
            "unbound method ContextVar.{method}() needs an argument"
        ))),
    }
}

/// The state on the class of `args[0]` when that's an exact instance of
/// the class `pick` selects, borrowed in place (no clone of the state,
/// as [`installed_as`] makes): `None` for anything else, which takes the
/// checked path and its error.
fn lean_state(args: &[Object], pick: fn(&State) -> &Rc<TypeObject>) -> Option<&State> {
    match args.first() {
        Some(Object::Instance(i)) => i
            .cls_raw()
            .native_ext
            .get()
            .and_then(|e| e.downcast_ref::<State>())
            .filter(|st| std::ptr::eq(i.cls_raw(), Rc::as_ptr(pick(st)))),
        _ => None,
    }
}

/// The layout natively built contexts of `ctx`'s class share, when its
/// class is an installed `Context` (or a subclass of one).
fn context_layout(ctx: &PyInstance) -> Option<&SharedSlice<DictKey>> {
    ctx.cls_raw()
        .native_ext
        .get()
        .and_then(|e| e.downcast_ref::<State>())
        .map(|st| &st.context_layout)
}

/// The state an [`Ext`] from [`installed_as`] holds.
fn st(ext: &Ext) -> &State {
    ext.downcast_ref::<State>()
        .expect("installed_as only returns a State")
}

fn not_applicable(method: &str, cls: &str, obj: &Object) -> RuntimeError {
    let tname = match obj {
        Object::Instance(i) => i.cls().name.clone(),
        other => other.type_name().to_owned(),
    };
    type_error(format!(
        "descriptor '{method}' for 'contextvars.{cls}' objects doesn't apply to a '{tname}' object"
    ))
}

/// `var.get(default)` of an exact `ContextVar`, read natively as C's
/// `PyContextVar_Get` reads it: `None` for anything else (the caller's
/// general call).
pub(crate) fn get_exact(var: &Object, default: &Object) -> Option<Result<Object, RuntimeError>> {
    let Object::Instance(i) = var else {
        return None;
    };
    let exact = i
        .cls_raw()
        .native_ext
        .get()
        .and_then(|e| e.downcast_ref::<State>())
        .is_some_and(|st| std::ptr::eq(i.cls_raw(), Rc::as_ptr(&st.var_cls)));
    if !exact {
        return None;
    }
    Some(var_get(&[var.clone(), default.clone()]))
}

/// `var.get(default)` for the C API: `Some(None)` for a variable with no
/// value and no default of its own, and `None` for anything that isn't a
/// `ContextVar`.
///
/// Whether the variable has no value in the current context is noted for
/// [`unset`].
pub fn value_of(var: &Object, default: Option<&Object>) -> Option<Option<Object>> {
    let Object::Instance(i) = var else {
        return None;
    };
    let st = i.cls_raw().native_ext.get()?.downcast_ref::<State>()?;
    if !std::ptr::eq(i.cls_raw(), Rc::as_ptr(&st.var_cls)) {
        return None;
    }
    // (A variable that the current context has no value for, asked again: an
    // array library asks for its allocator at each array it makes.)
    let asked = (generation(), Rc::as_ptr(i) as usize);
    if asked.0 != 0 && UNSET.with(std::cell::Cell::get) == asked {
        if let Some(d) = default {
            return Some(Some(d.clone()));
        }
        let own = i
            .slots
            .borrow()
            .get_hinted(VAR_DEFAULT, "_default")
            .cloned();
        return Some(own.filter(|d| !d.is_same(&st.missing)));
    }
    let key = DictKey(var.clone());
    let unset = CURRENT.with(|c| match &*c.borrow() {
        Object::Instance(ctx) => data_of(ctx).is_some_and(|d| !d.borrow().contains_key(&key)),
        Object::Dict(d) => !d.borrow().contains_key(&key),
        _ => true,
    });
    if unset {
        UNSET.with(|u| u.set(asked));
    }
    let found = match default {
        Some(d) => var_get(&[var.clone(), d.clone()]),
        None => var_get(std::slice::from_ref(var)),
    };
    // (The only failure of a variable's `get` is having nothing to give.)
    Some(found.ok())
}

/// Whether [`value_of`] just found that `var` has no value in the thread's
/// current context, which is so for as long as [`generation`] stays.
pub fn unset(var: &Object) -> bool {
    let Object::Instance(i) = var else {
        return false;
    };
    let now = (generation(), Rc::as_ptr(i) as usize);
    now.0 != 0 && UNSET.with(std::cell::Cell::get) == now
}

/// `ContextVar.get([default])`.
fn var_get(args: &[Object]) -> Result<Object, RuntimeError> {
    // (An exact `ContextVar`'s class state borrowed in place, as
    // `var_receiver` checks it but with no clone of the state; anything
    // else, and the error, through it.)
    let lean = match args.first() {
        Some(Object::Instance(i)) => i
            .cls_raw()
            .native_ext
            .get()
            .and_then(|e| e.downcast_ref::<State>())
            .filter(|st| std::ptr::eq(i.cls_raw(), Rc::as_ptr(&st.var_cls)))
            .map(|st| (i, st)),
        _ => None,
    };
    let owned;
    let (var, st) = match lean {
        Some(found) => found,
        None => {
            owned = var_receiver(args, "get")?;
            (owned.0, st(&owned.1))
        }
    };
    if args.len() > 2 {
        return Err(type_error(format!(
            "get expected at most 1 argument, got {}",
            args.len() - 1
        )));
    }
    if let Some(v) = current_value(var) {
        return Ok(v);
    }
    if let Some(d) = args.get(1) {
        return Ok(d.clone());
    }
    let default = var
        .slots
        .borrow()
        .get_hinted(VAR_DEFAULT, "_default")
        .cloned()
        .unwrap_or(Object::None);
    if !default.is_same(&st.missing) {
        return Ok(default);
    }
    Err(RuntimeError::PyException(crate::error::PyException::new(
        crate::builtin_types::make_exception_with_object("LookupError", args[0].clone()),
    )))
}

/// Write `var = value` into `ctx`'s mapping, copying it first if another
/// context shares it. Returns the previous value (or `missing`).
fn ctx_store(st: &State, ctx: &PyInstance, var: &Object, value: Option<Object>) -> Object {
    let missing = &st.missing;
    bump();
    let mut slots = ctx.slots.borrow_mut();
    // (A natively built context's own layout, read without the name.)
    let slot = match slots.own_layout_mut::<1>(&st.context_layout) {
        Some([slot]) => Some(slot),
        None => slots.get_hinted_mut(CTX_DATA, "_data"),
    };
    let Some(slot) = slot else {
        return missing.clone();
    };
    let shared = match slot {
        Object::Dict(d) => Rc::strong_count(d) > 1,
        _ => true,
    };
    let mut released = None;
    if shared {
        let copy = match slot {
            Object::Dict(d) => d.borrow().clone(),
            _ => DictData::default(),
        };
        let fresh = Object::Dict(Rc::new(RefCell::new(copy)));
        crate::gc_trace::track_built(&fresh);
        released = Some(std::mem::replace(slot, fresh));
    }
    let Object::Dict(d) = slot else {
        unreachable!("just stored a dict")
    };
    let old = {
        let mut d = d.borrow_mut();
        let at = match (&value, var) {
            (Some(_), Object::Instance(i)) => place_of(&d, i),
            _ => None,
        };
        match (value, at) {
            (Some(v), Some(at)) => d
                .get_index_mut(at)
                .map(|(_, slot)| std::mem::replace(slot, v)),
            (Some(v), None) => d.insert(DictKey(var.clone()), v),
            (None, _) => d.shift_remove(&DictKey(var.clone())),
        }
    };
    drop(slots);
    // (A finalizer the release queues marks the thread's pending work
    // itself; marking it here regardless would only make compiled code
    // leave after every store.)
    drop(released);
    old.unwrap_or_else(|| missing.clone())
}

/// `var.set(value)` with the token dropped at once (`decimal`'s
/// `setcontext`): `None`, nothing stored, when `var` isn't an exact
/// `ContextVar`.
pub(crate) fn set_untokened(var: &Object, value: Object) -> Option<()> {
    let ext = installed_as(var, |st| &st.var_cls)?;
    let st = st(&ext);
    let ctx = current(st);
    let Object::Instance(ci) = &ctx else {
        return None;
    };
    let old = ctx_store(st, ci, var, Some(value));
    drop(old);
    Some(())
}

/// `ContextVar.set(value)`.
fn var_set(args: &[Object]) -> Result<Object, RuntimeError> {
    let owned;
    let st = match lean_state(args, |st| &st.var_cls) {
        Some(st) => st,
        None => {
            owned = var_receiver(args, "set")?;
            st(&owned.1)
        }
    };
    let [var, value] = args else {
        return Err(type_error(format!(
            "ContextVar.set() takes exactly one argument ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    let ctx = current(st);
    let Object::Instance(ci) = &ctx else {
        unreachable!("the current context is an instance")
    };
    let old = ctx_store(st, ci, var, Some(value.clone()));
    Ok(new_token(st, var.clone(), old, ctx.clone()))
}

/// `ContextVar.reset(token)`.
fn var_reset(args: &[Object]) -> Result<Object, RuntimeError> {
    let owned;
    let st = match lean_state(args, |st| &st.var_cls) {
        Some(st) => st,
        None => {
            owned = var_receiver(args, "reset")?;
            st(&owned.1)
        }
    };
    let [var, token] = args else {
        return Err(type_error(format!(
            "ContextVar.reset() takes exactly one argument ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    if !is_exact(token, &st.token_cls) {
        return Err(type_error(format!(
            "expected an instance of Token, got {}",
            repr(token)
        )));
    }
    let Object::Instance(ti) = token else {
        unreachable!()
    };
    let (tvar, told, tused, tctx) = {
        let mut s = ti.slots.borrow_mut();
        // (A natively built token's own layout, read without the names.)
        if let Some([v, o, u, c]) = s.own_layout_mut::<4>(&st.token_layout) {
            (v.clone(), o.clone(), u.is_truthy(), c.clone())
        } else {
            (
                s.get_hinted(TOK_VAR, "_var")
                    .cloned()
                    .unwrap_or(Object::None),
                s.get_hinted(TOK_OLD, "_old")
                    .cloned()
                    .unwrap_or(Object::None),
                s.get_hinted(TOK_USED, "_used")
                    .is_some_and(Object::is_truthy),
                s.get_hinted(TOK_CTX, "_ctx")
                    .cloned()
                    .unwrap_or(Object::None),
            )
        }
    };
    if tused {
        return Err(runtime_error(format!(
            "{} has already been used once",
            repr(token)
        )));
    }
    if !tvar.is_same(var) {
        return Err(value_error(format!(
            "{} was created by a different ContextVar",
            repr(token)
        )));
    }
    let ctx = current(st);
    if !tctx.is_same(&ctx) {
        return Err(value_error(format!(
            "{} was created in a different Context",
            repr(token)
        )));
    }
    {
        let mut s = ti.slots.borrow_mut();
        let used = match s.own_layout_mut::<3>(&st.token_layout) {
            Some([_, _, used]) => Some(used),
            None => s.get_hinted_mut(TOK_USED, "_used"),
        };
        if let Some(slot) = used {
            *slot = Object::Bool(true);
        }
    }
    let Object::Instance(ci) = &ctx else {
        unreachable!()
    };
    let value = if told.is_same(&st.missing) {
        None
    } else {
        Some(told)
    };
    let prev = ctx_store(st, ci, var, value);
    // (As in `ctx_store`: a finalizer this queues marks the pending work.)
    drop(prev);
    Ok(Object::None)
}

// ---------------------------------------------------------------------
// Context.

/// The `Context` receiver, and the state on its class.
fn ctx_receiver<'a>(
    args: &'a [Object],
    method: &str,
) -> Result<(&'a Rc<PyInstance>, Ext), RuntimeError> {
    match args.first() {
        Some(obj @ Object::Instance(i)) => match installed_as(obj, |st| &st.context_cls) {
            Some(ext) => Ok((i, ext)),
            None => Err(not_applicable(method, "Context", obj)),
        },
        Some(other) => Err(not_applicable(method, "Context", other)),
        None => Err(type_error(format!(
            "unbound method Context.{method}() needs an argument"
        ))),
    }
}

/// Mark `ctx` entered and make it current; returns the previous current
/// context. Errors if it's already entered.
fn enter(ctx_obj: &Object, ctx: &PyInstance) -> Result<Object, RuntimeError> {
    {
        let mut slots = ctx.slots.borrow_mut();
        let layout = context_layout(ctx);
        let entered = match layout.and_then(|l| slots.own_layout_mut::<2>(l)) {
            Some([_, entered]) => Some(entered),
            None => slots.get_hinted_mut(CTX_ENTERED, "_entered"),
        };
        match entered {
            Some(slot) if slot.is_truthy() => {
                drop(slots);
                return Err(runtime_error(format!(
                    "cannot enter context: {} is already entered",
                    repr(ctx_obj)
                )));
            }
            Some(slot) => *slot = Object::Bool(true),
            None => {
                slots.insert("_entered", Object::Bool(true));
            }
        }
    }
    Ok(CURRENT.with(|c| {
        bump();
        std::mem::replace(&mut *c.borrow_mut(), ctx_obj.clone())
    }))
}

/// Undo [`enter`]: restore `prev` as the current context.
fn exit(ctx: &PyInstance, prev: Object) {
    {
        let mut slots = ctx.slots.borrow_mut();
        let layout = context_layout(ctx);
        let entered = match layout.and_then(|l| slots.own_layout_mut::<2>(l)) {
            Some([_, entered]) => Some(entered),
            None => slots.get_hinted_mut(CTX_ENTERED, "_entered"),
        };
        if let Some(slot) = entered {
            *slot = Object::Bool(false);
        }
    }
    let me = CURRENT.with(|c| {
        bump();
        std::mem::replace(&mut *c.borrow_mut(), prev)
    });
    drop(me);
}

/// `Context.run(callable, *args, **kwargs)`.
fn ctx_run(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let ctx = match (lean_state(args, |st| &st.context_cls), args.first()) {
        (Some(_), Some(Object::Instance(i))) => i,
        _ => ctx_receiver(args, "run")?.0,
    };
    let Some(f) = args.get(1) else {
        return Err(type_error("run() missing 1 required positional argument"));
    };
    run_in(&args[0], ctx, f, &args[2..], kwargs)
}

fn run_in(
    ctx_obj: &Object,
    ctx: &PyInstance,
    f: &Object,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let prev = enter(ctx_obj, ctx)?;
    let hooked = HOOK_SET.load(Ordering::Relaxed);
    let hook_prev = if hooked { prev.clone() } else { Object::None };
    let mut result = match fire_switch_hook(ctx_obj) {
        Ok(()) => call(f, args, kwargs),
        Err(e) => Err(e),
    };
    exit(ctx, prev);
    if hooked {
        if let Err(e) = fire_switch_hook(&hook_prev) {
            if result.is_ok() {
                result = Err(e);
            }
        }
    }
    result
}

/// `ctx.run(f, *args)` for native callers (asyncio): `ctx` must be a
/// `Context`.
pub(crate) fn run_in_context(
    ctx_obj: &Object,
    f: &Object,
    args: &[Object],
) -> Result<Object, RuntimeError> {
    match ctx_obj {
        Object::Instance(ctx) if is_context(ctx_obj) => run_in(ctx_obj, ctx, f, args, &[]),
        _ => {
            let interp = interp()?;
            let run = interp.load_attr_public(ctx_obj, "run")?;
            let mut all = Vec::with_capacity(args.len() + 1);
            all.push(f.clone());
            all.extend_from_slice(args);
            call(&run, &all, &[])
        }
    }
}

/// `Context.copy()`.
fn ctx_copy(args: &[Object]) -> Result<Object, RuntimeError> {
    let (ctx, ext) = ctx_receiver(args, "copy")?;
    let data = data_of(ctx).unwrap_or_else(new_dict_raw);
    Ok(new_context(st(&ext), Object::Dict(data)))
}

/// A `Context`'s value for `var` (the second argument) after the
/// receiver and key checks of its mapping methods: `Ok(None)` when it
/// holds none. (A `ContextVar` hashes and compares by identity, so the
/// lookup runs no code.)
fn ctx_lookup(args: &[Object], method: &str) -> Result<Option<Object>, RuntimeError> {
    let (ctx, ext) = ctx_receiver(args, method)?;
    let Some(var) = args.get(1) else {
        return Err(type_error(format!(
            "{method} expected at least 1 argument, got 0"
        )));
    };
    if !is_exact(var, &st(&ext).var_cls) {
        return Err(type_error(format!(
            "a ContextVar key was expected, got {}",
            repr(var)
        )));
    }
    let key = DictKey(var.clone());
    Ok(data_of(ctx).and_then(|d| d.borrow().get(&key).cloned()))
}

/// The native `Context.__contains__` last built (see [`ctx_contains_fast`]).
static CTX_CONTAINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The `attr_version` of the `Context` class last found to keep it.
static CTX_CONTAINS_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `var in ctx` for an exact `Context` whose class keeps the native
/// `__contains__` and an exact `ContextVar`, answered with no call (the
/// core loop's `in` asks the class for a Python `__contains__` first and
/// found none). `None` for anything else, the error cases included.
pub(crate) fn ctx_contains_fast(inst: &PyInstance, var: &Object) -> Option<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    if crate::gil::free_threading_enabled() {
        return None;
    }
    let cls = inst.cls_raw();
    let ext = cls.native_ext.get()?;
    let st = ext.downcast_ref::<State>()?;
    if !std::ptr::eq(cls, Rc::as_ptr(&st.context_cls)) || !is_exact(var, &st.var_cls) {
        return None;
    }
    let ver = cls.attr_version.get();
    if ver != CTX_CONTAINS_VER.load(Relaxed) {
        let want = CTX_CONTAINS.load(Relaxed);
        match cls.lookup("__contains__") {
            Some(Object::Builtin(b)) if want != 0 && Rc::as_ptr(&b) as usize == want => {}
            _ => return None,
        }
        CTX_CONTAINS_VER.store(ver, Relaxed);
    }
    let d = data_of(inst)?;
    let found = d.try_borrow().ok()?.get(&DictKey(var.clone())).is_some();
    Some(found)
}

/// `Context.__contains__(var)`.
fn ctx_contains(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(ctx_lookup(args, "__contains__")?.is_some()))
}

/// `Context.__getitem__(var)`.
fn ctx_getitem(args: &[Object]) -> Result<Object, RuntimeError> {
    ctx_lookup(args, "__getitem__")?.ok_or_else(|| crate::error::key_error_object(args[1].clone()))
}

/// `Context.get(var, default=None)`.
fn ctx_get(args: &[Object]) -> Result<Object, RuntimeError> {
    if args.len() > 3 {
        return Err(type_error(format!(
            "get expected at most 2 arguments, got {}",
            args.len() - 1
        )));
    }
    Ok(ctx_lookup(args, "get")?.unwrap_or_else(|| args.get(2).cloned().unwrap_or(Object::None)))
}

/// `Context()`: the `_data` slot of a context built by `__init__`.
fn new_mapping(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(new_dict())
}

/// `copy_context()`.
fn copy_context(args: &[Object]) -> Result<Object, RuntimeError> {
    if !args.is_empty() {
        return Err(type_error(format!(
            "_contextvars.copy_context() takes no arguments ({} given)",
            args.len()
        )));
    }
    copy_current()
}

/// `_enter_context(ctx)` (`PyContext_Enter`): the previous context is
/// kept in the context's `_prev` slot, as CPython keeps `ctx_prev`.
fn enter_context(args: &[Object]) -> Result<Object, RuntimeError> {
    enter_for_c(args.first().unwrap_or(&Object::None))?;
    Ok(Object::None)
}

/// `PyContext_Enter(ctx)`.
///
/// # Errors
/// `ctx_obj` is no context, or one that is entered already.
pub fn enter_for_c(ctx_obj: &Object) -> Result<(), RuntimeError> {
    let ctx = c_context(ctx_obj)?;
    let prev = enter(ctx_obj, ctx)?;
    if let Some(slot) = ctx.slots.borrow_mut().get_hinted_mut(CTX_PREV, "_prev") {
        *slot = prev;
    }
    fire_switch_hook(ctx_obj)
}

/// `PyContextVar_Set(var, value)`, with the token.
///
/// # Errors
/// `var` is no `ContextVar`.
pub fn set_for_c(var: &Object, value: &Object) -> Result<Object, RuntimeError> {
    if installed_as(var, |st| &st.var_cls).is_none() {
        return Err(type_error("an instance of ContextVar was expected"));
    }
    var_set(&[var.clone(), value.clone()])
}

/// `PyContextVar_Reset(var, token)`.
///
/// # Errors
/// `var` is no `ContextVar` or `token` no `Token`, or the token isn't one that
/// resets the variable here and now.
pub fn reset_for_c(var: &Object, token: &Object) -> Result<(), RuntimeError> {
    if installed_as(var, |st| &st.var_cls).is_none() {
        return Err(type_error("an instance of ContextVar was expected"));
    }
    if installed_as(token, |st| &st.token_cls).is_none() {
        return Err(type_error("an instance of Token was expected"));
    }
    var_reset(&[var.clone(), token.clone()]).map(|_| ())
}

/// The state on the class of `ctx`, if that is an installed `Context`.
#[inline]
fn context_state(ctx: &PyInstance) -> Option<&State> {
    let cls = ctx.cls_raw();
    let st = cls.native_ext.get()?.downcast_ref::<State>()?;
    std::ptr::eq(cls, Rc::as_ptr(&st.context_cls)).then_some(st)
}

/// [`enter_for_c`] of a natively laid out context that isn't entered, with
/// no hook to tell: whether it was one, and is entered.
#[inline]
pub fn enter_here(ctx_obj: &Object) -> bool {
    let Object::Instance(ctx) = ctx_obj else {
        return false;
    };
    if HOOK_SET.load(Ordering::Relaxed) || crate::gil::free_threading_enabled() {
        return false;
    }
    let (Some(st), Ok(mut slots)) = (context_state(ctx), ctx.slots.try_borrow_mut()) else {
        return false;
    };
    let Some([_, entered @ Object::Bool(false), prev @ Object::None]) =
        slots.own_layout_mut::<3>(&st.context_layout)
    else {
        return false;
    };
    *entered = Object::Bool(true);
    bump();
    *prev = CURRENT.with(|c| std::mem::replace(&mut *c.borrow_mut(), ctx_obj.clone()));
    true
}

/// [`exit_for_c`] of what [`enter_here`] entered, while that is the current
/// context: whether it was so, and is done.
#[inline]
pub fn exit_here(ctx_obj: &Object) -> bool {
    let Object::Instance(ctx) = ctx_obj else {
        return false;
    };
    if HOOK_SET.load(Ordering::Relaxed) || crate::gil::free_threading_enabled() {
        return false;
    }
    let (Some(st), Ok(mut slots)) = (context_state(ctx), ctx.slots.try_borrow_mut()) else {
        return false;
    };
    let Some([_, entered @ Object::Bool(true), prev]) =
        slots.own_layout_mut::<3>(&st.context_layout)
    else {
        return false;
    };
    let me = CURRENT.with(|c| {
        let mut c = c.borrow_mut();
        c.is_same(ctx_obj)
            .then(|| std::mem::replace(&mut *c, std::mem::replace(prev, Object::None)))
    });
    if me.is_none() {
        return false;
    }
    *entered = Object::Bool(false);
    bump();
    // (The caller has another reference to it.)
    drop(slots);
    drop(me);
    true
}

/// The mapping of `ctx`, a context whose one reference is going, which can
/// then be [renewed](renew_for_c): natively laid out, in no use, and nothing
/// that a weak reference (but for the `weak` of the caller's own), a
/// finalizer, or the collector's registry would know. `None`, with nothing
/// done, for any other instance.
#[inline]
pub fn spend_for_c(ctx: &Rc<PyInstance>, weak: usize) -> Option<Object> {
    let st = context_state(ctx)?;
    let mut slots = ctx.slots.try_borrow_mut().ok()?;
    let Some([data @ Object::Dict(_), Object::Bool(false), Object::None]) =
        slots.own_layout_mut::<3>(&st.context_layout)
    else {
        return None;
    };
    // (Last: it takes the context from the collector.)
    crate::park::spent_alone(ctx, weak).then(|| std::mem::replace(data, Object::None))
}

/// Make `ctx`, which [`spend_for_c`] took the mapping of, a copy of the
/// current context. `false`, with nothing done, if `contextvars` has been
/// imported anew since.
#[inline]
pub fn renew_for_c(ctx: &Object) -> bool {
    let Object::Instance(inst) = ctx else {
        return false;
    };
    let is_current = |st: &State| {
        STATE
            .read()
            .as_ref()
            .is_some_and(|now| Rc::ptr_eq(&now.context_cls, &st.context_cls))
    };
    let (Some(st), Ok(now)) = (context_state(inst), current_data()) else {
        return false;
    };
    if !is_current(st) {
        return false;
    }
    {
        let mut slots = inst.slots.borrow_mut();
        // (The mapping's place, which holds `None` until then.)
        let Some([data]) = slots.own_layout_mut::<1>(&st.context_layout) else {
            return false;
        };
        *data = Object::Dict(now);
    }
    crate::gc_trace::track(ctx);
    true
}

/// `PyContext_Copy`.
///
/// # Errors
/// `ctx_obj` is no context.
pub fn copy_for_c(ctx_obj: &Object) -> Result<Object, RuntimeError> {
    c_context(ctx_obj)?;
    ctx_copy(std::slice::from_ref(ctx_obj))
}

/// The context that C names.
fn c_context(ctx_obj: &Object) -> Result<&Rc<PyInstance>, RuntimeError> {
    match ctx_obj {
        Object::Instance(ctx) if context_state(ctx).is_some() => Ok(ctx),
        _ => Err(type_error(format!(
            "a Context was expected, got {}",
            repr(ctx_obj)
        ))),
    }
}

/// `_exit_context(ctx)` (`PyContext_Exit`).
fn exit_context(args: &[Object]) -> Result<Object, RuntimeError> {
    exit_for_c(args.first().unwrap_or(&Object::None))?;
    Ok(Object::None)
}

/// `PyContext_Exit(ctx)`.
///
/// # Errors
/// `ctx_obj` is no context, or one that isn't entered.
pub fn exit_for_c(ctx_obj: &Object) -> Result<(), RuntimeError> {
    let ctx = c_context(ctx_obj)?;
    let entered = ctx
        .slots
        .borrow()
        .get_hinted(CTX_ENTERED, "_entered")
        .is_some_and(Object::is_truthy);
    if !entered {
        return Err(runtime_error(format!(
            "cannot exit context: {} has not been entered",
            repr(ctx_obj)
        )));
    }
    let prev = match ctx.slots.borrow_mut().get_hinted_mut(CTX_PREV, "_prev") {
        Some(slot) => std::mem::replace(slot, Object::None),
        None => Object::None,
    };
    let hook_prev = prev.clone();
    exit(ctx, prev);
    fire_switch_hook(&hook_prev)
}

fn set_switch_hook(args: &[Object]) -> Result<Object, RuntimeError> {
    let hook = args.first().cloned().unwrap_or(Object::None);
    let mut slot = SWITCH_HOOK.lock();
    HOOK_SET.store(!matches!(hook, Object::None), Ordering::Relaxed);
    *slot = if matches!(hook, Object::None) {
        None
    } else {
        Some(hook)
    };
    Ok(Object::None)
}

/// `clear_context_stack` in `Modules/_testcapi/watchers.c`: drop the
/// thread's base context so the next switch reports `None` on exit.
fn clear_context_stack(_args: &[Object]) -> Result<Object, RuntimeError> {
    if CURRENT.with(|c| matches!(*c.borrow(), Object::Dict(_))) {
        // An unnamed snapshot runs: some run entered it.
        return Err(runtime_error("must first exit all non-base contexts"));
    }
    let cur = peek_current();
    if let Object::Instance(ctx) = &cur {
        let entered = ctx
            .slots
            .borrow()
            .get_hinted(CTX_ENTERED, "_entered")
            .is_some_and(Object::is_truthy);
        if entered {
            return Err(runtime_error("must first exit all non-base contexts"));
        }
        set_current(Object::None);
    }
    Ok(Object::None)
}

/// `current_context()`: the thread's current context, created if needed.
fn current_context(_args: &[Object]) -> Result<Object, RuntimeError> {
    let st = state()?;
    Ok(current(&st))
}

/// `install(Context, ContextVar, Token, MISSING)`, called at the end of
/// the `contextvars` module body.
fn install(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(context_cls), Object::Type(var_cls), Object::Type(token_cls), missing] = args
    else {
        return Err(type_error("install(Context, ContextVar, Token, MISSING)"));
    };
    let layout = |names: &[&str]| -> SharedSlice<DictKey> {
        names
            .iter()
            .map(|n| crate::types::slot_key(n))
            .collect::<Vec<_>>()
            .into()
    };
    let st = State {
        context_cls: context_cls.clone(),
        var_cls: var_cls.clone(),
        token_cls: token_cls.clone(),
        missing: missing.clone(),
        context_layout: layout(&["_data", "_entered", "_prev"]),
        token_layout: layout(&["_var", "_old", "_used", "_ctx"]),
    };
    let st = Rc::new(st);
    for cls in [context_cls, var_cls, token_cls] {
        // Fresh classes (each import runs the class statements anew).
        let _ = cls
            .native_ext
            .set(crate::rc_unsize!(st.clone() => dyn std::any::Any + Send + Sync));
    }
    let old = STATE.write().replace(st);
    drop(old);
    Ok(Object::None)
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_weave_contextvars"),
        );
        let mut reg = |name: &'static str,
                       binds: bool,
                       f: fn(&[Object]) -> Result<Object, RuntimeError>|
         -> Rc<BuiltinFn> {
            let b = Rc::new(BuiltinFn {
                name,
                binds_instance: binds,
                call: Box::new(f),
                call_kw: None,
            });
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Builtin(b.clone()),
            );
            b
        };
        let get = reg("get", true, var_get);
        reg("set", true, var_set);
        reg("reset", true, var_reset);
        reg("copy", true, ctx_copy);
        let contains = reg("__contains__", true, ctx_contains);
        CTX_CONTAINS.store(
            Rc::as_ptr(&contains) as usize,
            std::sync::atomic::Ordering::Relaxed,
        );
        reg("__getitem__", true, ctx_getitem);
        reg("ctx_get", true, ctx_get);
        reg("_new_mapping", false, new_mapping);
        reg("copy_context", false, copy_context);
        reg("_enter_context", false, enter_context);
        reg("_exit_context", false, exit_context);
        reg("_set_switch_hook", false, set_switch_hook);
        reg("_clear_context_stack", false, clear_context_stack);
        reg("_current_context", false, current_context);
        reg("install", false, install);
        // `get` runs no Python code and releases nothing.
        crate::leaf_builtins::register(&get);
        d.insert(
            DictKey(Object::from_static("run")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "run",
                binds_instance: true,
                call: Box::new(|args| ctx_run(args, &[])),
                call_kw: Some(Box::new(ctx_run)),
            })),
        );
    }
    Rc::new(PyModule {
        name: "_weave_contextvars".to_owned(),
        filename: None,
        dict,
    })
}
