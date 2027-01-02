//! `_weave_asyncio`: native fast paths for the event loop's callback
//! queue.
//!
//! CPython runs `BaseEventLoop.call_soon` and `Handle._run` in Python;
//! together with the C `Future`/`Task` they're the bulk of every task
//! step. The frozen `asyncio/events.py` and `asyncio/base_events.py`
//! (verbatim CPython otherwise) hand their classes to [`install_handle`]
//! and [`install_loop`] at the end of their module bodies:
//!
//! - `Handle._run` becomes native: it runs the callback in the handle's
//!   context and hands any exception other than `SystemExit` and
//!   `KeyboardInterrupt` to the Python `except` body it replaced
//!   (`events._handle_run_failed`).
//! - `BaseEventLoop.call_soon` becomes native. For a loop whose
//!   `_call_soon`, `_check_closed` and `get_debug` are the stock methods,
//!   that isn't closed and isn't in debug mode, it builds the `Handle`
//!   natively and appends it to `_ready`; anything else calls the Python
//!   method it replaced, so observable behavior is unchanged.
//!
//! `BaseEventLoop._run_once`'s work, and the timers' methods it goes
//! with, are native the same way for a stock loop: see [`turn`].
//!
//! The native `Future`/`Task` (`asyncio_mod`) schedule their callbacks
//! through [`call_soon`], which takes the same fast path without a
//! Python-level call when the loop resolves `call_soon` to the native
//! method.

use crate::error::{type_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::shared_value::SharedSlice;
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, SlotStorage, TypeObject};
use std::sync::atomic::{AtomicPtr, Ordering};

mod turn;

// The slot order `Handle.__init__` assigns (hints for the lookups; the
// natively built handles share it).
const H_CONTEXT: usize = 0;
const H_CALLBACK: usize = 2;
const H_ARGS: usize = 3;
const HANDLE_SLOTS: [&str; 7] = [
    "_context",
    "_loop",
    "_callback",
    "_args",
    "_cancelled",
    "_repr",
    "_source_traceback",
];

struct HandleState {
    cls: Rc<TypeObject>,
    layout: SharedSlice<DictKey>,
    /// The Python `Handle._run` the native replaced.
    run_py: Object,
    /// `events._handle_run_failed(handle, exc)`: `_run`'s `except` body.
    run_failed: Object,
    /// The native `_run` installed on the class.
    run_native: std::sync::OnceLock<Object>,
    /// `TimerHandle`, when its instances are laid out as [`turn`]'s
    /// natives build them.
    timer: Option<turn::TimerState>,
}

struct LoopState {
    cls: Rc<TypeObject>,
    /// The stock methods the fast path requires, and the Python
    /// `call_soon` the native replaced.
    call_soon_py: Object,
    /// The native `call_soon` installed on the class.
    call_soon_native: std::sync::OnceLock<Object>,
    call_soon_inner: Object,
    check_closed: Object,
    get_debug: Object,
    /// The Python `create_task` and `create_future` the natives replaced.
    create_task_py: Object,
    create_future_py: Object,
    /// The stock `time`, which [`turn`]'s natives read the clock for,
    /// and `_timer_handle_cancelled`.
    time: Object,
    timer_cancelled: Object,
    /// The Python `call_at` and `call_later` the natives replaced, and
    /// the native `call_at`.
    call_at_py: Object,
    call_later_py: Object,
    call_at_native: std::sync::OnceLock<Object>,
    /// `asyncio.base_events`'s namespace (its `tasks` and `futures`
    /// globals name the classes `create_task`/`create_future` build).
    globals: Rc<RefCell<DictData>>,
}

/// What the newest `install_handle` and `install_loop` described. Each
/// import of asyncio's modules installs one, which stays alive for good:
/// the fast paths read these on every call.
static HANDLE: AtomicPtr<HandleState> = AtomicPtr::new(std::ptr::null_mut());
static LOOP: AtomicPtr<LoopState> = AtomicPtr::new(std::ptr::null_mut());

/// The state `at` holds, if any.
#[inline(always)]
fn installed<T>(at: &'static AtomicPtr<T>) -> Option<&'static T> {
    // SAFETY: null or a leaked count's pointee (see `HANDLE`).
    unsafe { at.load(Ordering::Acquire).as_ref() }
}

/// Make `at` hold `state`, for good.
fn install<T>(at: &'static AtomicPtr<T>, state: Rc<T>) {
    at.store(Rc::into_raw(state).cast_mut(), Ordering::Release);
}

fn interp<'a>() -> Result<&'a mut crate::Interpreter, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| crate::error::runtime_error("asyncio: no running interpreter"))?;
    // SAFETY: published by an enclosing VM frame still live on this
    // thread; the GIL keeps the access exclusive.
    Ok(unsafe { &mut *ptr })
}

fn call(f: &Object, args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let interp = interp()?;
    let globals = interp.builtins_dict();
    interp.call(f, args, kwargs, &globals)
}

fn same(a: &Object, b: &Object) -> bool {
    a.is_same(b)
}

fn is_exc(obj: &Object, name: &str) -> bool {
    let Object::Instance(inst) = obj else {
        return false;
    };
    match crate::builtin_types::builtin_types().by_name(name) {
        Some(cls) => inst.cls().is_subclass_of(&cls),
        None => false,
    }
}

// ---------------------------------------------------------------------
// Handle.

/// The slots of a handle or a timer laid out as the natives build them.
#[inline]
fn handle_values<'a>(hs: &HandleState, slots: &'a SlotStorage) -> Option<&'a [Object]> {
    slots
        .values_for_layout(&hs.layout)
        .or_else(|| slots.values_for_layout(hs.timer.as_ref()?.layout()))
        .filter(|v| v.len() >= HANDLE_SLOTS.len())
}

/// `Handle._run(self)`, for the `Handle` class `hs` describes.
fn handle_run(hs: &HandleState, args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(Object::Instance(h)) = args.first() else {
        return call(&hs.run_py, args, &[]);
    };
    let (ctx, cb, cb_args) = {
        let s = h.slots.borrow();
        match handle_values(hs, &s) {
            Some(v) => (
                Some(v[H_CONTEXT].clone()),
                Some(v[H_CALLBACK].clone()),
                Some(v[H_ARGS].clone()),
            ),
            None => (
                s.get_hinted(H_CONTEXT, "_context").cloned(),
                s.get_hinted(H_CALLBACK, "_callback").cloned(),
                s.get_hinted(H_ARGS, "_args").cloned(),
            ),
        }
    };
    let (Some(ctx), Some(cb), Some(Object::Tuple(cb_args))) = (ctx, cb, cb_args) else {
        // A cancelled or malformed handle: the Python body's errors.
        return call(&hs.run_py, args, &[]);
    };
    match crate::stdlib::asyncio_mod::run_handle_callback(&ctx, &cb, &cb_args) {
        Ok(_) => Ok(Object::None),
        Err(RuntimeError::PyException(pe))
            if !is_exc(&pe.instance, "SystemExit")
                && !is_exc(&pe.instance, "KeyboardInterrupt") =>
        {
            call(&hs.run_failed, &[args[0].clone(), pe.instance.clone()], &[])?;
            Ok(Object::None)
        }
        Err(e) => Err(e),
    }
}

/// `Handle.get_context(self)`: `self._context`, built (and kept) if a
/// native caller scheduled a snapshot (see
/// [`crate::stdlib::contextvars_native::snapshot`]).
fn handle_get_context(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(Object::Instance(h)) = args.first() else {
        return Err(type_error("Handle.get_context() needs a Handle"));
    };
    let (ctx, cb) = {
        let s = h.slots.borrow();
        (
            s.get_hinted(H_CONTEXT, "_context").cloned(),
            s.get_hinted(H_CALLBACK, "_callback").cloned(),
        )
    };
    let Some(ctx) = ctx else {
        return Err(crate::error::attribute_error("_context"));
    };
    if !matches!(ctx, Object::Dict(_)) {
        return Ok(ctx);
    }
    let cb = cb.unwrap_or(Object::None);
    let built = crate::stdlib::asyncio_mod::context_for_python(&cb, ctx)?;
    if let Some(slot) = h.slots.borrow_mut().get_hinted_mut(H_CONTEXT, "_context") {
        *slot = built.clone();
    }
    Ok(built)
}

/// A `Handle(callback, args, loop, context)` built natively for a loop
/// not in debug mode (so `_source_traceback` is `None`).
fn new_handle(hs: &HandleState, cb: Object, args: Object, loop_: Object, ctx: Object) -> Object {
    let inst = PyInstance::with_slots(
        hs.cls.clone(),
        SlotStorage::from_layout_array(
            hs.layout.clone(),
            [
                ctx,
                loop_,
                cb,
                args,
                Object::Bool(false),
                Object::None,
                Object::None,
            ],
        ),
    );
    let obj = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&obj);
    obj
}

/// `install_handle(Handle, run_failed[, TimerHandle])`.
fn install_handle(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls), run_failed, timer @ ..] = args else {
        return Err(type_error("install_handle(Handle, run_failed)"));
    };
    let run_py = cls
        .dict
        .borrow()
        .get(&DictKey(Object::from_static("_run")))
        .cloned()
        .ok_or_else(|| type_error("Handle has no _run"))?;
    let layout: SharedSlice<DictKey> = HANDLE_SLOTS
        .iter()
        .map(|n| crate::types::slot_key(n))
        .collect::<Vec<_>>()
        .into();
    // The class's own instances are laid out the same way, when nothing
    // has decided their storage yet (asyncio's classes otherwise keep the
    // per-key form): compiled code's slot reads of a handle
    // (`handle._cancelled` in `_run_once`) then find the layout they
    // guard on, natively built or not.
    if cls.slot_layout.set(Some(layout.clone())).is_ok() {
        cls.slot_layout_word.store(
            SharedSlice::word(&layout),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    // A timer's instances likewise: the handle's members where a handle
    // keeps them, then the timer's own (`_scheduled`, `_when`), so that
    // `timer._cancelled` and `timer._scheduled` read through the slot
    // caches too (the native bodies read a handle's members by position
    // with the name to fall back on, whichever class laid them out).
    let mut timer_state = None;
    if let [Object::Type(timer)] = timer {
        let mut names: Vec<DictKey> = HANDLE_SLOTS
            .iter()
            .map(|n| crate::types::slot_key(n))
            .collect();
        for name in timer.slot_names.borrow().iter() {
            if name != "__dict__" && name != "__weakref__" && !HANDLE_SLOTS.contains(&name.as_str())
            {
                names.push(crate::types::slot_key(name));
            }
        }
        let laid_out = names[HANDLE_SLOTS.len()..]
            .iter()
            .map(|k| match &k.0 {
                Object::Str(s) => s.to_string(),
                _ => String::new(),
            })
            .eq(turn::TIMER_SLOTS);
        let timer_layout: SharedSlice<DictKey> = names.into();
        if timer.slot_layout.set(Some(timer_layout.clone())).is_ok() {
            timer.slot_layout_word.store(
                SharedSlice::word(&timer_layout),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        if laid_out {
            timer_state = turn::TimerState::new(timer, timer_layout);
        }
    }
    let st = Rc::new(HandleState {
        cls: cls.clone(),
        layout,
        run_py,
        run_failed: run_failed.clone(),
        run_native: std::sync::OnceLock::new(),
        timer: timer_state,
    });
    // The native holds its own class's state (a re-imported
    // `asyncio.events` installs a fresh one on its fresh class).
    let own = st.clone();
    let native = Object::Builtin(Rc::new(BuiltinFn {
        name: "_run",
        binds_instance: true,
        call: Box::new(move |args| handle_run(&own, args)),
        call_kw: None,
    }));
    let _ = st.run_native.set(native.clone());
    cls.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static("_run")), native);
    let get_context = Object::Builtin(Rc::new(BuiltinFn {
        name: "get_context",
        binds_instance: true,
        call: Box::new(handle_get_context),
        call_kw: None,
    }));
    cls.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static("get_context")), get_context);
    turn::install_cancel(&st);
    cls.bump_attr_version();
    install(&HANDLE, st);
    Ok(Object::None)
}

// ---------------------------------------------------------------------
// BaseEventLoop.call_soon.

/// A name the fast paths look up: its Python hash, and where an instance
/// of the loop class last held it (see [`crate::inst_dict::PosMemo`]).
struct AttrName {
    name: &'static str,
    hash: i64,
    memo: crate::inst_dict::PosMemo,
}

impl AttrName {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            hash: crate::object::py_str_hash(name),
            memo: crate::inst_dict::PosMemo::new(),
        }
    }
}

/// The instance attributes the fast paths read, and the module globals
/// they check.
struct Names {
    debug: AttrName,
    closed: AttrName,
    ready: AttrName,
    call_soon: AttrName,
    get_debug: AttrName,
    task_factory: AttrName,
    events: AttrName,
    handle: AttrName,
    tasks: AttrName,
    task: AttrName,
    futures: AttrName,
    future: AttrName,
    /// The names of `call_soon`'s one keyword.
    context: Object,
}

fn names() -> &'static Names {
    static NAMES: std::sync::OnceLock<Names> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| Names {
        debug: AttrName::new("_debug"),
        closed: AttrName::new("_closed"),
        ready: AttrName::new("_ready"),
        call_soon: AttrName::new("call_soon"),
        get_debug: AttrName::new("get_debug"),
        task_factory: AttrName::new("_task_factory"),
        events: AttrName::new("events"),
        handle: AttrName::new("Handle"),
        tasks: AttrName::new("tasks"),
        task: AttrName::new("Task"),
        futures: AttrName::new("futures"),
        future: AttrName::new("Future"),
        context: Object::new_tuple(vec![Object::from_static("context")]),
    })
}

/// `f` of instance attribute `n`, read without running code (a split
/// layout answers a never-set name from its filter, and a set one from
/// the position it last had).
#[inline]
fn inst_attr_with<R>(inst: &PyInstance, n: &AttrName, f: impl FnOnce(Option<&Object>) -> R) -> R {
    match inst.dict.published() {
        Some(d) => f(d.borrow().get(&crate::object::StrKeyHashed {
            s: n.name,
            hash: n.hash,
        })),
        None => {
            // SAFETY: a read that runs no code; the view ends with `f`,
            // which only inspects or clones the value.
            if let Some(split) = unsafe { inst.dict.split_peek() } {
                return f(split.get_memo(n.name, n.hash, &n.memo));
            }
            let split = inst.dict.split_cell().borrow();
            f(split.get_memo(n.name, n.hash, &n.memo))
        }
    }
}

/// Instance attribute `n` (see [`inst_attr_with`]).
fn inst_attr(inst: &PyInstance, n: &AttrName) -> Option<Object> {
    inst_attr_with(inst, n, |v| v.cloned())
}

/// Whether instance attribute `n` is unset.
fn inst_attr_unset(inst: &PyInstance, n: &AttrName) -> bool {
    inst_attr_with(inst, n, |v| v.is_none())
}

/// Whether instance attribute `n` is `False`.
fn inst_attr_false(inst: &PyInstance, n: &AttrName) -> bool {
    inst_attr_with(inst, n, |v| matches!(v, Some(Object::Bool(false))))
}

/// A class (by address and attribute version, which no other class
/// state ever reuses) a check below already approved on this thread.
type Verified = std::cell::Cell<(usize, u64)>;

thread_local! {
    static STOCK_LOOP: Verified = const { std::cell::Cell::new((0, 0)) };
    static NATIVE_CALL_SOON: Verified = const { std::cell::Cell::new((0, 0)) };
    static NATIVE_GET_DEBUG: Verified = const { std::cell::Cell::new((0, 0)) };
    static NATIVE_DEQUE: Verified = const { std::cell::Cell::new((0, 0)) };
}

/// Whether `cls` passes `check`, remembering a pass in `cache`.
fn verified(
    cache: &'static std::thread::LocalKey<Verified>,
    cls: &TypeObject,
    check: impl FnOnce() -> bool,
) -> bool {
    let key = (std::ptr::from_ref(cls) as usize, cls.attr_version.get());
    if cache.with(Verified::get) == key {
        return true;
    }
    let ok = check();
    if ok {
        cache.with(|c| c.set(key));
    }
    ok
}

/// Whether `cls` resolves `name` to `expected`.
fn resolves_to(cls: &TypeObject, name: &str, expected: &Object) -> bool {
    cls.lookup(name).is_some_and(|v| same(&v, expected))
}

/// Whether `cls` finds `name` as the function `qualname` of `module`.
#[cfg(unix)]
fn finds_stock(cls: &TypeObject, name: &str, qualname: &str, module: &str) -> bool {
    let Some(Object::Function(f)) = cls.lookup(name) else {
        return false;
    };
    let named = f
        .globals
        .borrow()
        .get(&DictKey(Object::from_static("__name__")))
        .is_some_and(|n| matches!(n, Object::Str(s) if &**s == module));
    let code = f.code.borrow();
    named && &*code.qualname == qualname
}

/// The `_ready` deque of a stock loop, if its `append` is the native one.
fn ready_deque(inst: &PyInstance) -> Option<Object> {
    let ready = inst_attr(inst, &names().ready)?;
    native_deque(&ready).then_some(ready)
}

/// Whether `ready` is a deque whose `append` is the native one.
#[inline]
fn native_deque(ready: &Object) -> bool {
    let Object::Instance(r) = ready else {
        return false;
    };
    verified(&NATIVE_DEQUE, &r.class.borrow(), || {
        let rcls = r.cls();
        rcls.name == "deque"
            && matches!(rcls.lookup("append"), Some(Object::Builtin(b)) if b.name == "append")
    })
}

/// A stock loop's checks, remembered: its class (by address and
/// attribute version) and its attributes' names table and their number
/// (the table only grows, so the same two mean the same names are set),
/// with the places of the ones whose values the checks read. While these
/// hold, only those values are looked at again.
#[derive(Clone, Copy)]
struct LoopMemo {
    class: usize,
    version: u64,
    keys: usize,
    n: usize,
    debug: u32,
    closed: u32,
    ready: u32,
    factory: u32,
}

thread_local! {
    static LOOP_MEMO: std::cell::Cell<LoopMemo> = const {
        std::cell::Cell::new(LoopMemo {
            class: 0,
            version: 0,
            keys: 0,
            n: 0,
            debug: 0,
            closed: 0,
            ready: 0,
            factory: 0,
        })
    };
}

/// What the natives below read of an open stock loop that isn't in debug
/// mode, whose own attributes shadow neither `call_soon` nor `get_debug`.
struct OpenLoop<'a> {
    ready: &'a Object,
    factory: &'a Object,
}

/// `li`, a loop of the class `ls` describes, if it's open, not in debug
/// mode, and nothing about it changes what the stock methods do.
///
/// # Safety
///
/// The result isn't used past anything that runs code.
#[inline]
unsafe fn open_loop<'a>(ls: &LoopState, li: &'a PyInstance) -> Option<OpenLoop<'a>> {
    // SAFETY: reads that run no code (the caller's contract for the rest).
    let (cls, split) = unsafe { (inst_class(li)?, li.dict.split_peek()?) };
    let (keys, n) = split.keys_and_len();
    let m = LOOP_MEMO.with(std::cell::Cell::get);
    if m.keys != keys
        || m.n != n
        || m.class != Rc::as_ptr(cls) as usize
        || m.version != cls.attr_version.get()
        || keys == 0
    {
        return open_loop_miss(ls, li);
    }
    // (A name never moves within a names table, and as many are set.)
    let values = split.values();
    let at = |i: u32| values.get(i as usize);
    let fits = matches!(at(m.debug), Some(Object::Bool(false)))
        && matches!(at(m.closed), Some(Object::Bool(false)));
    if !fits {
        return open_loop_miss(ls, li);
    }
    Some(OpenLoop {
        ready: at(m.ready)?,
        factory: at(m.factory)?,
    })
}

/// The class of `inst`, read without a guard.
///
/// # Safety
///
/// As [`open_loop`]'s.
#[inline(always)]
unsafe fn inst_class(inst: &PyInstance) -> Option<&Rc<TypeObject>> {
    // SAFETY: the caller's contract.
    unsafe { inst.class.peek() }
}

/// [`open_loop`] where the memo doesn't fit: every check made, and
/// remembered.
#[inline(never)]
fn open_loop_miss<'a>(ls: &LoopState, li: &'a PyInstance) -> Option<OpenLoop<'a>> {
    let names = names();
    let cls = li.cls();
    let stock = cls.is_subclass_of(&ls.cls)
        && resolves_to(&cls, "_call_soon", &ls.call_soon_inner)
        && resolves_to(&cls, "_check_closed", &ls.check_closed)
        && resolves_to(&cls, "get_debug", &ls.get_debug)
        && ls
            .call_soon_native
            .get()
            .is_some_and(|n| resolves_to(&cls, "call_soon", n));
    if !stock || !inst_attr_unset(li, &names.get_debug) || !inst_attr_unset(li, &names.call_soon) {
        return None;
    }
    // SAFETY: as `open_loop`'s.
    let split = unsafe { li.dict.split_peek()? };
    let (keys, n) = split.keys_and_len();
    let find = |name: &AttrName| {
        let i = split.position_hashed(name.name, name.hash)?;
        Some((u32::try_from(i).ok()?, split.values().get(i)?))
    };
    let (debug, Object::Bool(false)) = find(&names.debug)? else {
        return None;
    };
    let (closed, Object::Bool(false)) = find(&names.closed)? else {
        return None;
    };
    let (ready, r) = find(&names.ready)?;
    let (factory, f) = find(&names.task_factory)?;
    LOOP_MEMO.with(|c| {
        c.set(LoopMemo {
            class: Rc::as_ptr(&cls) as usize,
            version: cls.attr_version.get(),
            keys,
            n,
            debug,
            closed,
            ready,
            factory,
        });
    });
    Some(OpenLoop {
        ready: r,
        factory: f,
    })
}

/// The native `call_soon` for a stock loop: `Ok(None)` when `loop_`
/// isn't one (the caller then takes the Python path).
fn fast_call_soon(
    ls: &LoopState,
    loop_: &Object,
    cb: &Object,
    cb_args: &[Object],
    ctx: &Object,
) -> Result<Option<Object>, RuntimeError> {
    let Object::Instance(li) = loop_ else {
        return Ok(None);
    };
    // SAFETY: the `_ready` deque is cloned before anything runs.
    let ready = match unsafe { open_loop(ls, li) } {
        Some(open) => native_deque(open.ready).then(|| open.ready.clone()),
        None if plain_loop(ls, loop_) => ready_deque(li),
        None => return Ok(None),
    };
    let Some(ready) = ready else {
        return Ok(None);
    };
    let Some(hs) = installed(&HANDLE) else {
        return Ok(None);
    };
    // The class the loop's module would build (`events.Handle`, looked up
    // at call time: it may have been replaced, or come from another
    // import of `asyncio.events` than the one `hs` describes).
    let current =
        global_module_type_ptr(&ls.globals, &names().events, &names().handle, &HANDLE_MEMO)
            == Rc::as_ptr(&hs.cls) as usize;
    if !current {
        return Ok(None);
    }
    let ctx = if matches!(ctx, Object::None) {
        crate::stdlib::contextvars_native::copy_current()?
    } else {
        ctx.clone()
    };
    let handle = new_handle(
        hs,
        cb.clone(),
        Object::tuple_from_slice(cb_args),
        loop_.clone(),
        ctx,
    );
    crate::stdlib::collections_native::deque_append(&[ready, handle.clone()])?;
    Ok(Some(handle))
}

/// `BaseEventLoop.call_soon(self, callback, *args, context=None)`.
fn loop_call_soon_method(
    ls: &LoopState,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let mut ctx = Object::None;
    let mut plain = args.len() >= 2;
    for (k, v) in kwargs {
        if k == "context" {
            ctx = v.clone();
            // (A mapping isn't a context: the Python body's handle fails
            // to run it, as CPython's does.)
            plain &= !matches!(ctx, Object::Dict(_));
        } else {
            plain = false;
        }
    }
    if plain {
        if let Some(h) = fast_call_soon(ls, &args[0], &args[1], &args[2..], &ctx)? {
            return Ok(h);
        }
    }
    call(&ls.call_soon_py, args, kwargs)
}

/// `loop.call_soon(cb, *args, context=ctx)` for native callers.
pub(crate) fn call_soon(
    loop_: &Object,
    cb: Object,
    cb_args: &[Object],
    ctx: Object,
) -> Result<Object, RuntimeError> {
    if let (Some(ls), Object::Instance(li)) = (installed(&LOOP), loop_) {
        // (An open stock loop's checks cover these.)
        // SAFETY: nothing of the result is kept.
        let native = unsafe { open_loop(ls, li) }.is_some()
            || (verified(&NATIVE_CALL_SOON, &li.class.borrow(), || {
                ls.call_soon_native
                    .get()
                    .is_some_and(|n| resolves_to(&li.cls(), "call_soon", n))
            }) && inst_attr_unset(li, &names().call_soon));
        if native {
            if let Some(h) = fast_call_soon(ls, loop_, &cb, cb_args, &ctx)? {
                return Ok(h);
            }
            let ctx = crate::stdlib::asyncio_mod::context_for_python(&cb, ctx)?;
            let mut all = Vec::with_capacity(cb_args.len() + 2);
            all.push(loop_.clone());
            all.push(cb);
            all.extend_from_slice(cb_args);
            return call(&ls.call_soon_py, &all, &[("context".to_owned(), ctx)]);
        }
    }
    let ctx = crate::stdlib::asyncio_mod::context_for_python(&cb, ctx)?;
    // An extension's loop (`uvloop`'s): its method, given the loop.
    let n = &names().call_soon;
    if let [] | [_] = cb_args {
        let all = [
            cb.clone(),
            cb_args.first().unwrap_or(&ctx).clone(),
            ctx.clone(),
        ];
        let context = &names().context;
        let all = &all[..cb_args.len() + 2];
        if let Some(r) =
            crate::Interpreter::ext_method_call(loop_, n.name, n.hash, all, Some(context))
        {
            return r;
        }
    }
    let (m, own) = match crate::Interpreter::ext_method_named(loop_, n.name, n.hash) {
        Some(m) => (m, Some(loop_.clone())),
        None => (interp()?.load_attr_public(loop_, "call_soon")?, None),
    };
    let mut all = Vec::with_capacity(cb_args.len() + 2);
    all.extend(own);
    all.push(cb);
    all.extend_from_slice(cb_args);
    call(&m, &all, &[("context".to_owned(), ctx)])
}

/// `loop.get_debug()` for native callers: the `_debug` attribute of a
/// loop whose `get_debug` is the stock method.
pub(crate) fn get_debug(loop_: &Object) -> Result<bool, RuntimeError> {
    if let (Some(ls), Object::Instance(li)) = (installed(&LOOP), loop_) {
        // SAFETY: nothing of the result is kept.
        if unsafe { open_loop(ls, li) }.is_some() {
            return Ok(false);
        }
        let native = verified(&NATIVE_GET_DEBUG, &li.class.borrow(), || {
            resolves_to(&li.cls(), "get_debug", &ls.get_debug)
        }) && inst_attr_unset(li, &names().get_debug);
        if native {
            if let Some(Object::Bool(b)) = inst_attr(li, &names().debug) {
                return Ok(b);
            }
        }
    }
    let n = &names().get_debug;
    if let Some(r) = crate::Interpreter::ext_method_call(loop_, n.name, n.hash, &[], None) {
        return Ok(r?.is_truthy());
    }
    let interp = interp()?;
    let m = interp.load_attr_public(loop_, "get_debug")?;
    Ok(call(&m, &[], &[])?.is_truthy())
}

/// A stock loop that is open and not in debug mode (the natives below
/// then do exactly what the Python methods would), one [`open_loop`]'s
/// memo doesn't describe (its attributes may be a dictionary's).
#[inline(never)]
fn plain_loop(ls: &LoopState, loop_: &Object) -> bool {
    let Object::Instance(li) = loop_ else {
        return false;
    };
    let stock = verified(&STOCK_LOOP, &li.class.borrow(), || {
        let cls = li.cls();
        cls.is_subclass_of(&ls.cls)
            && resolves_to(&cls, "_call_soon", &ls.call_soon_inner)
            && resolves_to(&cls, "_check_closed", &ls.check_closed)
            && resolves_to(&cls, "get_debug", &ls.get_debug)
    });
    let n = names();
    stock
        && inst_attr_false(li, &n.debug)
        && inst_attr_false(li, &n.closed)
        && inst_attr_unset(li, &n.get_debug)
}

/// Where [`global_module_type_ptr`] last found its class: the globals
/// dict's address and mutation stamp, the module dict's, the global
/// value epoch, and the class's address.
type ModuleAttrMemo = std::cell::Cell<(usize, u64, usize, u64, u64, usize)>;

thread_local! {
    static HANDLE_MEMO: ModuleAttrMemo = const { std::cell::Cell::new((0, 0, 0, 0, 0, 0)) };
    static TASK_MEMO: ModuleAttrMemo = const { std::cell::Cell::new((0, 0, 0, 0, 0, 0)) };
    static FUTURE_MEMO: ModuleAttrMemo = const { std::cell::Cell::new((0, 0, 0, 0, 0, 0)) };
}

/// The address of the class `module.attr` is, for the module bound to
/// global `module` in `globals` (`0` for anything else), remembered in
/// `memo` with the states of the two dicts it read:
/// while neither changed (every store to a dict draws it a new stamp, and
/// a global rebound in place moves the value epoch), the module the
/// globals bind is the same one and binds the same class, so the answer
/// stands without either probe.
fn global_module_type_ptr(
    globals: &Rc<RefCell<DictData>>,
    module: &AttrName,
    attr: &AttrName,
    memo: &'static std::thread::LocalKey<ModuleAttrMemo>,
) -> usize {
    let epoch = crate::object::global_value_epoch();
    let gptr = Rc::as_ptr(globals) as usize;
    // SAFETY: (here and below) a read that runs no code.
    let gstamp = match unsafe { globals.peek() } {
        Some(g) => g.mutation_stamp(),
        None => match globals.try_borrow() {
            Ok(g) => g.mutation_stamp(),
            Err(_) => return 0,
        },
    };
    let (mg, mgs, mm, mms, me, found) = memo.with(std::cell::Cell::get);
    if mg == gptr && mgs == gstamp && me == epoch && mm != 0 {
        // SAFETY: the globals are as they were, so they still bind the
        // module that owns this dict, which they keep alive.
        let mdict = unsafe { &*(mm as *const RefCell<DictData>) };
        let same = match unsafe { mdict.peek() } {
            Some(d) => d.mutation_stamp() == mms,
            None => mdict.try_borrow().is_ok_and(|d| d.mutation_stamp() == mms),
        };
        if same {
            return found;
        }
    }
    let Some(Object::Module(m)) = globals
        .borrow()
        .get(&crate::object::StrKeyHashed {
            s: module.name,
            hash: module.hash,
        })
        .cloned()
    else {
        return 0;
    };
    let v = m
        .dict
        .borrow()
        .get(&crate::object::StrKeyHashed {
            s: attr.name,
            hash: attr.hash,
        })
        .cloned();
    let found = match &v {
        Some(Object::Type(t)) => Rc::as_ptr(t) as usize,
        _ => 0,
    };
    if found != 0 {
        let mstamp = m.dict.borrow().mutation_stamp();
        memo.with(|c| {
            c.set((
                gptr,
                gstamp,
                Rc::as_ptr(&m.dict) as usize,
                mstamp,
                epoch,
                found,
            ));
        });
    }
    found
}

/// `BaseEventLoop.create_task(self, coro, **kwargs)`.
fn loop_create_task_method(
    ls: &LoopState,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    if let [loop_, coro] = args {
        let plain_kwargs = kwargs
            .iter()
            .all(|(k, _)| matches!(k.as_str(), "name" | "context" | "eager_start"));
        // SAFETY: the factory is tested at once.
        let open = match loop_ {
            Object::Instance(li) if plain_kwargs => unsafe { open_loop(ls, li) }
                .map(|o| matches!(o.factory, Object::None))
                .or_else(|| {
                    plain_loop(ls, loop_)
                        .then(|| matches!(inst_attr(li, &names().task_factory), Some(Object::None)))
                }),
            _ => None,
        };
        if let Some(no_factory) = open {
            let native =
                global_module_type_ptr(&ls.globals, &names().tasks, &names().task, &TASK_MEMO)
                    == crate::stdlib::asyncio_mod::task_class_addr();
            if no_factory && native {
                return crate::stdlib::asyncio_mod::new_task(loop_, coro.clone(), kwargs);
            }
        }
    }
    call(&ls.create_task_py, args, kwargs)
}

/// `BaseEventLoop.create_future(self)`.
fn loop_create_future_method(ls: &LoopState, args: &[Object]) -> Result<Object, RuntimeError> {
    if let [loop_] = args {
        let native =
            global_module_type_ptr(&ls.globals, &names().futures, &names().future, &FUTURE_MEMO)
                == crate::stdlib::asyncio_mod::future_class_addr();
        // (Not in debug mode: there the Python method's frame shows in
        // the future's `_source_traceback`.)
        // SAFETY: nothing of the result is kept.
        let open = native
            && (matches!(loop_, Object::Instance(li) if unsafe { open_loop(ls, li) }.is_some())
                || plain_loop(ls, loop_));
        if open {
            return crate::stdlib::asyncio_mod::new_future(loop_);
        }
    }
    call(&ls.create_future_py, args, &[])
}

/// `install_loop(BaseEventLoop, globals())`.
fn install_loop(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls), Object::Dict(globals)] = args else {
        return Err(type_error("install_loop(BaseEventLoop, globals())"));
    };
    let get = |name: &'static str| -> Result<Object, RuntimeError> {
        cls.dict
            .borrow()
            .get(&DictKey(Object::from_static(name)))
            .cloned()
            .ok_or_else(|| type_error(format!("BaseEventLoop has no {name}")))
    };
    let call_soon_py = get("call_soon")?;
    let call_soon_inner = get("_call_soon")?;
    let check_closed = get("_check_closed")?;
    let get_debug = get("get_debug")?;
    let create_task_py = get("create_task")?;
    let create_future_py = get("create_future")?;
    let time = get("time")?;
    let timer_cancelled = get("_timer_handle_cancelled")?;
    let call_at_py = get("call_at")?;
    let call_later_py = get("call_later")?;
    let st = Rc::new(LoopState {
        cls: cls.clone(),
        call_soon_py,
        call_soon_native: std::sync::OnceLock::new(),
        call_soon_inner,
        check_closed,
        get_debug,
        create_task_py,
        create_future_py,
        time,
        timer_cancelled,
        call_at_py,
        call_later_py,
        call_at_native: std::sync::OnceLock::new(),
        globals: globals.clone(),
    });
    // The natives hold their own class's state (a re-imported
    // `asyncio.base_events` installs a fresh one on its fresh class).
    let (a, b, c, d, e) = (st.clone(), st.clone(), st.clone(), st.clone(), st.clone());
    let native = Object::Builtin(Rc::new(BuiltinFn {
        name: "call_soon",
        binds_instance: true,
        call: Box::new(move |args| loop_call_soon_method(&a, args, &[])),
        call_kw: Some(Box::new(move |args, kwargs| {
            loop_call_soon_method(&b, args, kwargs)
        })),
    }));
    let _ = st.call_soon_native.set(native.clone());
    {
        let mut dict = cls.dict.borrow_mut();
        dict.insert(DictKey(Object::from_static("call_soon")), native);
        dict.insert(
            DictKey(Object::from_static("create_task")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "create_task",
                binds_instance: true,
                call: Box::new(move |args| loop_create_task_method(&c, args, &[])),
                call_kw: Some(Box::new(move |args, kwargs| {
                    loop_create_task_method(&d, args, kwargs)
                })),
            })),
        );
        dict.insert(
            DictKey(Object::from_static("create_future")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "create_future",
                binds_instance: true,
                call: Box::new(move |args| loop_create_future_method(&e, args)),
                call_kw: None,
            })),
        );
    }
    turn::install_timers(cls, &st);
    cls.bump_attr_version();
    install(&LOOP, st);
    Ok(Object::None)
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_weave_asyncio"),
        );
        for (name, f) in [
            (
                "install_handle",
                install_handle as fn(&[Object]) -> Result<Object, RuntimeError>,
            ),
            ("install_loop", install_loop),
            ("loop_turn", turn::loop_turn),
            ("loop_ready", turn::loop_ready),
        ] {
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name,
                    binds_instance: false,
                    call: Box::new(f),
                    call_kw: None,
                })),
            );
        }
    }
    Rc::new(PyModule {
        name: "_weave_asyncio".to_owned(),
        filename: None,
        dict,
    })
}
