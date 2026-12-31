//! A stock event loop's turn, and its timers.
//!
//! CPython's `BaseEventLoop._run_once` is some forty lines of Python that
//! run on every turn: drop cancelled timers off the heap, work out how
//! long to wait, ask the selector, hand its events on, move the timers
//! that are due, then pop and run the ready handles. `_run_once` (still
//! Python) asks [`loop_turn`] to do all of it natively for a loop whose
//! parts are the stock ones, and carries on in Python wherever the
//! natives left off, so a subclass's method, one set on the instance, a
//! patched clock or selector, debug mode, or a tracer sees what it would
//! have.
//!
//! `call_later`, `call_at` and `TimerHandle.cancel` are native as
//! `call_soon` is (see the parent module).

use super::{
    call, global_module_type_ptr, handle_run, inst_attr_unset, installed, open_loop, resolves_to,
    verified, AttrName, HandleState, LoopState, ModuleAttrMemo, Verified, HANDLE, HANDLE_SLOTS,
    LOOP,
};
use crate::error::RuntimeError;
use crate::object::{BuiltinFn, DictKey, Object, StrKeyHashed};
use crate::shared_value::SharedSlice;
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, SlotStorage, TypeObject};

/// The names a timer's slots have after its handle's, in order.
pub(super) const TIMER_SLOTS: [&str; 2] = ["_scheduled", "_when"];
const H_LOOP: usize = 1;
const H_CALLBACK: usize = 2;
const H_ARGS: usize = 3;
const H_CANCELLED: usize = 4;
const T_SCHEDULED: usize = HANDLE_SLOTS.len();
const T_WHEN: usize = T_SCHEDULED + 1;

/// How many timers `_run_once` starts counting the cancelled ones at
/// (`base_events._MIN_SCHEDULED_TIMER_HANDLES`), and the longest wait
/// asked for here (the Python code bounds its own).
#[cfg(unix)]
const FEW_TIMERS: usize = 100;
#[cfg(unix)]
const LONGEST: f64 = 3600.0;

/// What the natives know of `TimerHandle`.
pub(super) struct TimerState {
    cls: Rc<TypeObject>,
    layout: SharedSlice<DictKey>,
    init: Object,
    lt: Object,
    /// The Python `cancel` the native replaced.
    cancel_py: Object,
}

impl TimerState {
    pub(super) fn new(cls: &Rc<TypeObject>, layout: SharedSlice<DictKey>) -> Option<Self> {
        let get = |name| {
            cls.dict
                .borrow()
                .get(&DictKey(Object::from_static(name)))
                .cloned()
        };
        Some(Self {
            cls: cls.clone(),
            layout,
            init: get("__init__")?,
            lt: get("__lt__")?,
            cancel_py: get("cancel")?,
        })
    }

    pub(super) fn layout(&self) -> &SharedSlice<DictKey> {
        &self.layout
    }
}

/// The attributes read here.
struct Names {
    scheduled: AttrName,
    cancelled_count: AttrName,
    time: AttrName,
    call_at: AttrName,
    timer_cancelled: AttrName,
    monotonic: AttrName,
    events: AttrName,
    timer_handle: AttrName,
    resolution: AttrName,
    #[cfg(unix)]
    stopping: AttrName,
    #[cfg(unix)]
    selector: AttrName,
    #[cfg(unix)]
    process_events: AttrName,
    #[cfg(unix)]
    select: AttrName,
    #[cfg(unix)]
    map: AttrName,
    #[cfg(unix)]
    max_events: AttrName,
}

fn names() -> &'static Names {
    static NAMES: std::sync::OnceLock<Names> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| Names {
        scheduled: AttrName::new("_scheduled"),
        cancelled_count: AttrName::new("_timer_cancelled_count"),
        time: AttrName::new("time"),
        call_at: AttrName::new("call_at"),
        timer_cancelled: AttrName::new("_timer_handle_cancelled"),
        monotonic: AttrName::new("monotonic"),
        events: AttrName::new("events"),
        timer_handle: AttrName::new("TimerHandle"),
        resolution: AttrName::new("_clock_resolution"),
        #[cfg(unix)]
        stopping: AttrName::new("_stopping"),
        #[cfg(unix)]
        selector: AttrName::new("_selector"),
        #[cfg(unix)]
        process_events: AttrName::new("_process_events"),
        #[cfg(unix)]
        select: AttrName::new("select"),
        #[cfg(unix)]
        map: AttrName::new("_fd_to_key"),
        #[cfg(unix)]
        max_events: AttrName::new("_max_events"),
    })
}

/// Where an instance of a checked class keeps the attributes read here:
/// its class (by address and attribute version), and its attributes'
/// names table and their number, as `LoopMemo`'s.
#[derive(Clone, Copy)]
struct Places {
    class: usize,
    version: u64,
    keys: usize,
    n: usize,
    at: [u32; 4],
    #[cfg_attr(not(unix), allow(dead_code))]
    kind: Kind,
}

/// What a check found out about the class.
#[derive(Clone, Copy)]
enum Kind {
    /// A loop (nothing more to say).
    Loop,
    /// `selectors.PollSelector`, with its read and write masks.
    #[cfg(unix)]
    Poll(i64, i64),
    /// `selectors.KqueueSelector`.
    #[cfg(unix)]
    Kqueue,
    /// `selectors.EpollSelector`.
    #[cfg(unix)]
    Epoll,
}

type PlacesMemo = std::cell::Cell<Places>;

const NOWHERE: Places = Places {
    class: 0,
    version: 0,
    keys: 0,
    n: 0,
    at: [0; 4],
    kind: Kind::Loop,
};

thread_local! {
    static TIMERS_PLACES: PlacesMemo = const { std::cell::Cell::new(NOWHERE) };
    #[cfg(unix)]
    static LOOP_PLACES: PlacesMemo = const { std::cell::Cell::new(NOWHERE) };
    #[cfg(unix)]
    static SELECTOR_PLACES: PlacesMemo = const { std::cell::Cell::new(NOWHERE) };
    static TIMER_MEMO: ModuleAttrMemo = const { std::cell::Cell::new((0, 0, 0, 0, 0, 0)) };
    static STOCK_TIMER: Verified = const { std::cell::Cell::new((0, 0)) };
    static RUNS_NATIVELY: [Verified; 2] =
        const { [std::cell::Cell::new((0, 0)), std::cell::Cell::new((0, 0))] };
}

/// The values of `inst`'s attributes `want` and their places, when `check`
/// passes its class and none of `unset` is an attribute of its own;
/// remembered in `memo`. `None` when one isn't set.
///
/// # Safety
///
/// The result isn't used past anything that runs code.
#[inline]
unsafe fn read<'a, const N: usize>(
    inst: &'a PyInstance,
    memo: &'static std::thread::LocalKey<PlacesMemo>,
    want: [&AttrName; N],
    unset: &[&AttrName],
    check: impl FnOnce(&TypeObject) -> Option<Kind>,
) -> Option<([&'a Object; N], Places)> {
    // SAFETY: the caller's contract; reads that run no code.
    let (cls, split) = unsafe { (inst.class.peek()?, inst.dict.split_peek()?) };
    let (keys, n) = split.keys_and_len();
    if keys == 0 {
        return None;
    }
    let class = Rc::as_ptr(cls) as usize;
    let version = cls.attr_version.get();
    let m = memo.with(std::cell::Cell::get);
    let mut out = [&Object::None; N];
    if m.class == class && m.version == version && m.keys == keys && m.n == n {
        // (A name never moves within a names table, and as many are set.)
        let values = split.values();
        let found = (0..N).all(|i| match values.get(m.at[i] as usize) {
            Some(v) => {
                out[i] = v;
                true
            }
            None => false,
        });
        if found {
            return Some((out, m));
        }
    }
    let kind = check(cls)?;
    if !unset.iter().all(|n| inst_attr_unset(inst, n)) {
        return None;
    }
    let mut at = [0; 4];
    for (i, name) in want.iter().enumerate() {
        let p = split.position_hashed(name.name, name.hash)?;
        at[i] = u32::try_from(p).ok()?;
        out[i] = split.values().get(p)?;
    }
    let places = Places {
        class,
        version,
        keys,
        n,
        at,
        kind,
    };
    memo.with(|c| c.set(places));
    Some((out, places))
}

// ---------------------------------------------------------------------
// Timers.

/// The loop's timer heap and its cancelled timers' count (and where that
/// stands), when the loop's clock and timer methods are the stock ones.
///
/// # Safety
///
/// As [`read`]'s.
#[inline]
unsafe fn timers<'a>(ls: &LoopState, li: &'a PyInstance) -> Option<([&'a Object; 3], usize)> {
    let n = names();
    // SAFETY: the caller's contract.
    let (values, places) = unsafe {
        read(
            li,
            &TIMERS_PLACES,
            [&n.scheduled, &n.cancelled_count, &n.resolution],
            &[&n.time, &n.call_at, &n.timer_cancelled],
            |cls| {
                (resolves_to(cls, "time", &ls.time)
                    && resolves_to(cls, "_timer_handle_cancelled", &ls.timer_cancelled)
                    && ls
                        .call_at_native
                        .get()
                        .is_some_and(|f| resolves_to(cls, "call_at", f)))
                .then_some(Kind::Loop)
            },
        )?
    };
    Some((values, places.at[1] as usize))
}

/// `time.monotonic()`, as a stock loop's `time` finds it, unless it's been
/// replaced.
fn now(ls: &LoopState) -> Option<f64> {
    let n = names();
    // SAFETY: reads that run no code.
    let module = unsafe { ls.globals.peek() }?.get(&StrKeyHashed {
        s: n.time.name,
        hash: n.time.hash,
    });
    let Some(Object::Module(m)) = module else {
        return None;
    };
    // SAFETY: as above.
    let stock = unsafe { m.dict.peek() }?
        .get(&StrKeyHashed {
            s: n.monotonic.name,
            hash: n.monotonic.hash,
        })
        .is_some_and(crate::stdlib::time::is_monotonic);
    stock.then(crate::stdlib::time::monotonic_secs)
}

/// A timer's slots, for an exact instance of `ts`'s class.
///
/// # Safety
///
/// The result isn't used past anything that runs code.
#[inline]
unsafe fn timer_slots<'a>(ts: &TimerState, timer: &'a Object) -> Option<&'a SlotStorage> {
    let Object::Instance(t) = timer else {
        return None;
    };
    // SAFETY: the caller's contract.
    unsafe { (Rc::as_ptr(t.class.peek()?) == Rc::as_ptr(&ts.cls)).then(|| t.slots.peek())? }
}

/// When a timer of `ts`'s class is due.
#[inline]
fn when_of(ts: &TimerState, timer: &Object) -> Option<f64> {
    // SAFETY: the value is read at once.
    match unsafe { timer_slots(ts, timer) }?.get_hinted(T_WHEN, "_when")? {
        Object::Float(w) => Some(*w),
        _ => None,
    }
}

/// Whether timers compare as they were installed to.
#[inline]
fn orders_stock(ts: &TimerState) -> bool {
    verified(&STOCK_TIMER, &ts.cls, || {
        resolves_to(&ts.cls, "__lt__", &ts.lt) && resolves_to(&ts.cls, "__init__", &ts.init)
    })
}

/// `heapq.heappush(heap, timer)` for a timer due at `when`; `false`, with
/// nothing done, when a comparison isn't of two timers due at floats.
fn push_timer(ts: &TimerState, heap: &RefCell<Vec<Object>>, timer: &Object, when: f64) -> bool {
    let Ok(mut h) = heap.try_borrow_mut() else {
        return false;
    };
    // (The path up first: nothing moves until every comparison is known.)
    let mut pos = h.len();
    while pos > 0 {
        let parent = (pos - 1) >> 1;
        match when_of(ts, &h[parent]) {
            Some(w) if when < w => pos = parent,
            Some(_) => break,
            None => return false,
        }
    }
    let to = pos;
    let mut pos = h.len();
    h.push(timer.clone());
    while pos > to {
        let parent = (pos - 1) >> 1;
        h.swap(pos, parent);
        pos = parent;
    }
    true
}

/// `heapq.heappop(heap)`, the items moving as `heapq`'s do; `None`, with
/// nothing done, as [`push_timer`]'s `false`, or for an empty heap.
#[cfg(unix)]
fn pop_timer(ts: &TimerState, heap: &RefCell<Vec<Object>>) -> Option<Object> {
    let mut h = heap.try_borrow_mut().ok()?;
    let end = h.len().checked_sub(1)?;
    if end == 0 {
        return h.pop();
    }
    let last = when_of(ts, &h[end])?;
    // The smaller children from the root to a leaf, then how far up from
    // there the last item belongs.
    let (mut path, mut k) = ([0_usize; 64], 0);
    let mut child = 1;
    while child < end {
        let right = child + 1;
        if right < end && when_of(ts, &h[child])? >= when_of(ts, &h[right])? {
            child = right;
        }
        path[k] = child;
        k += 1;
        child = 2 * child + 1;
    }
    while k > 0 && last < when_of(ts, &h[path[k - 1]])? {
        k -= 1;
    }
    let last = h.pop()?;
    let mut hole = 0;
    for &p in &path[..k] {
        h.swap(hole, p);
        hole = p;
    }
    Some(std::mem::replace(&mut h[hole], last))
}

/// Set slot `i` (`name`) of `timer` to a value that owns nothing.
fn set_slot(timer: &Object, i: usize, name: &str, v: Object) -> Object {
    if let Object::Instance(t) = timer {
        if let Some(slot) = t.slots.borrow_mut().get_hinted_mut(i, name) {
            return std::mem::replace(slot, v);
        }
    }
    v
}

/// `call_at(when, cb, *args)` for an open stock loop: `Ok(None)`, with
/// nothing done, for anything else.
fn fast_call_at(
    ls: &LoopState,
    loop_: &Object,
    when: impl FnOnce() -> Option<f64>,
    cb: &Object,
    args: &[Object],
    ctx: &Object,
) -> Result<Option<Object>, RuntimeError> {
    let Object::Instance(li) = loop_ else {
        return Ok(None);
    };
    // SAFETY: the heap is cloned before anything runs.
    let heap = unsafe {
        match (open_loop(ls, li), timers(ls, li)) {
            (Some(_), Some(([Object::List(heap), _, _], _))) => heap.clone(),
            _ => return Ok(None),
        }
    };
    let Some(hs) = installed(&HANDLE) else {
        return Ok(None);
    };
    let Some(ts) = &hs.timer else {
        return Ok(None);
    };
    let n = names();
    let current = global_module_type_ptr(&ls.globals, &n.events, &n.timer_handle, &TIMER_MEMO)
        == Rc::as_ptr(&ts.cls) as usize;
    if !current || !orders_stock(ts) {
        return Ok(None);
    }
    let Some(when) = when() else {
        return Ok(None);
    };
    let ctx = if matches!(ctx, Object::None) {
        crate::stdlib::contextvars_native::copy_current()?
    } else {
        ctx.clone()
    };
    let inst = PyInstance::with_slots(
        ts.cls.clone(),
        SlotStorage::from_layout_array(
            ts.layout.clone(),
            [
                ctx,
                loop_.clone(),
                cb.clone(),
                Object::tuple_from_slice(args),
                Object::Bool(false),
                Object::None,
                Object::None,
                Object::Bool(true),
                Object::Float(when),
            ],
        ),
    );
    let timer = Object::Instance(Rc::new(inst));
    crate::gc_trace::track(&timer);
    if !push_timer(ts, &heap, &timer, when) {
        // (The heap compares it as the Python method would.)
        set_slot(&timer, T_SCHEDULED, "_scheduled", Object::Bool(false));
        let push =
            crate::stdlib::heapq_accel::heappush_native(&[Object::List(heap), timer.clone()]);
        push?;
        set_slot(&timer, T_SCHEDULED, "_scheduled", Object::Bool(true));
    }
    Ok(Some(timer))
}

/// The `context` of a call with only that keyword (`None` for another, or
/// for a mapping, which isn't a context: the Python body fails on it as
/// CPython's does).
fn only_context(kwargs: &[(String, Object)]) -> Option<Object> {
    match kwargs {
        [] => Some(Object::None),
        [(k, v)] if k == "context" && !matches!(v, Object::Dict(_)) => Some(v.clone()),
        _ => None,
    }
}

/// `BaseEventLoop.call_at(self, when, callback, *args, context=None)`.
fn call_at(
    ls: &LoopState,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    if let ([loop_, Object::Float(when), cb, rest @ ..], Some(ctx)) = (args, only_context(kwargs)) {
        if let Some(t) = fast_call_at(ls, loop_, || Some(*when), cb, rest, &ctx)? {
            return Ok(t);
        }
    }
    call(&ls.call_at_py, args, kwargs)
}

/// `BaseEventLoop.call_later(self, delay, callback, *args, context=None)`.
fn call_later(
    ls: &LoopState,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    if let ([loop_, delay, cb, rest @ ..], Some(ctx)) = (args, only_context(kwargs)) {
        let delay = match delay {
            Object::Float(d) => Some(*d),
            // (A wider one rounds as Python's addition does, there.)
            Object::Int(d) => i32::try_from(*d).ok().map(f64::from),
            _ => None,
        };
        if let Some(d) = delay {
            if let Some(t) = fast_call_at(ls, loop_, || now(ls).map(|t| t + d), cb, rest, &ctx)? {
                return Ok(t);
            }
        }
    }
    call(&ls.call_later_py, args, kwargs)
}

/// Install `call_at` and `call_later` on the loop class `st` describes.
pub(super) fn install_timers(cls: &TypeObject, st: &Rc<LoopState>) {
    type Method = fn(&LoopState, &[Object], &[(String, Object)]) -> Result<Object, RuntimeError>;
    let native = |name: &'static str, f: Method| {
        let (a, b) = (st.clone(), st.clone());
        Object::Builtin(Rc::new(BuiltinFn {
            name,
            binds_instance: true,
            call: Box::new(move |args| f(&a, args, &[])),
            call_kw: Some(Box::new(move |args, kwargs| f(&b, args, kwargs))),
        }))
    };
    let at = native("call_at", call_at);
    let _ = st.call_at_native.set(at.clone());
    let mut dict = cls.dict.borrow_mut();
    dict.insert(DictKey(Object::from_static("call_at")), at);
    dict.insert(
        DictKey(Object::from_static("call_later")),
        native("call_later", call_later),
    );
}

/// `TimerHandle.cancel(self)`.
fn cancel(hs: &HandleState, args: &[Object]) -> Result<Object, RuntimeError> {
    if let (Some(ts), [timer]) = (&hs.timer, args) {
        if let Some(dropped) = fast_cancel(ts, timer) {
            let interp = super::interp()?;
            for v in dropped {
                interp.release(v);
            }
            return Ok(Object::None);
        }
        return call(&ts.cancel_py, args, &[]);
    }
    Err(crate::error::type_error(
        "TimerHandle.cancel() takes no arguments",
    ))
}

/// Cancel an exact `TimerHandle` of an open stock loop, returning its
/// callback and arguments; `None`, with nothing done, for anything else.
fn fast_cancel(ts: &TimerState, timer: &Object) -> Option<[Object; 2]> {
    // SAFETY: reads that run no code; the loop is cloned before the
    // stores.
    let (loop_, scheduled) = unsafe {
        let slots = timer_slots(ts, timer)?;
        match (
            slots.get_hinted(H_CANCELLED, "_cancelled")?,
            slots.get_hinted(H_LOOP, "_loop")?,
            slots.get_hinted(T_SCHEDULED, "_scheduled")?,
        ) {
            (Object::Bool(true), _, _) => {
                // (`Handle.cancel` then does nothing either.)
                return Some([Object::None, Object::None]);
            }
            (Object::Bool(false), Object::Instance(l), Object::Bool(s)) => (l.clone(), *s),
            _ => return None,
        }
    };
    let ls = installed(&LOOP)?;
    // SAFETY: as above.
    let (count, at) = unsafe {
        open_loop(ls, &loop_)?;
        match timers(ls, &loop_)? {
            ([_, Object::Int(count), _], at) => (*count, at),
            _ => return None,
        }
    };
    if scheduled {
        loop_.attr_replace_index(at, Object::Int(count + 1)).ok()?;
    }
    set_slot(timer, H_CANCELLED, "_cancelled", Object::Bool(true));
    Some([
        set_slot(timer, H_CALLBACK, "_callback", Object::None),
        set_slot(timer, H_ARGS, "_args", Object::None),
    ])
}

/// Install `cancel` on the timer class `st` describes.
pub(super) fn install_cancel(st: &Rc<HandleState>) {
    let Some(ts) = &st.timer else { return };
    let own = st.clone();
    ts.cls.dict.borrow_mut().insert(
        DictKey(Object::from_static("cancel")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "cancel",
            binds_instance: true,
            call: Box::new(move |args| cancel(&own, args)),
            call_kw: None,
        })),
    );
    ts.cls.bump_attr_version();
}

// ---------------------------------------------------------------------
// The turn.

/// `loop_turn(loop)` and `loop_ready(loop)`: not on this platform.
#[cfg(not(unix))]
pub(super) fn loop_turn(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::None)
}

/// `loop_turn(loop)`: `_run_once` for an open stock selector loop that
/// isn't in debug mode. Returns `True` when that's all done; or how many
/// of the ready handles are left to run; or the selector's events, when
/// there are any, with the timers and the handles still to do; or `None`,
/// with nothing done, for any other loop.
#[cfg(unix)]
pub(super) fn loop_turn(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(events) = unix::poll(args).transpose()? else {
        return Ok(Object::None);
    };
    if matches!(&events, Object::List(l) if !l.borrow().is_empty()) {
        return Ok(events);
    }
    loop_ready(args)
}

/// `loop_ready(loop)`: the second half of `_run_once`, the timers due and
/// the ready handles, returning as [`loop_turn`] does.
pub(super) fn loop_ready(args: &[Object]) -> Result<Object, RuntimeError> {
    let ([Object::Instance(li)], Some(ls), Some(hs)) = (args, installed(&LOOP), installed(&HANDLE))
    else {
        return Ok(Object::None);
    };
    if crate::trace::any_observers_active() || crate::gil::free_threading_enabled() {
        return Ok(Object::None);
    }
    if move_due(ls, hs, li).is_none() {
        return Ok(Object::None);
    }
    run_ready(ls, hs, li)
}

/// Move the timers that are due from the heap to `_ready`. `None` to
/// leave them to the Python code (those moved already stay moved).
fn move_due(ls: &LoopState, hs: &HandleState, li: &PyInstance) -> Option<()> {
    // SAFETY: clones, taken before anything moves.
    let (heap, ready, resolution) = unsafe {
        let ([Object::List(heap), _, Object::Float(res)], _) = timers(ls, li)? else {
            return None;
        };
        if heap.peek()?.is_empty() {
            return Some(());
        }
        (heap.clone(), open_loop(ls, li)?.ready.clone(), *res)
    };
    #[cfg(not(unix))]
    {
        let _ = (heap, ready, resolution, hs);
        None
    }
    #[cfg(unix)]
    {
        let ts = hs.timer.as_ref()?;
        if !super::native_deque(&ready) || !orders_stock(ts) {
            return None;
        }
        let end = now(ls)? + resolution;
        loop {
            // SAFETY: the value is read at once.
            let first = unsafe { heap.peek() }?.first().map(|t| when_of(ts, t));
            match first {
                None => return Some(()),
                Some(None) => return None,
                Some(Some(when)) if when >= end => return Some(()),
                Some(Some(_)) => {}
            }
            let timer = pop_timer(ts, &heap)?;
            set_slot(&timer, T_SCHEDULED, "_scheduled", Object::Bool(false));
            crate::stdlib::collections_native::deque_append(&[ready.clone(), timer]).ok()?;
        }
    }
}

/// Run the handles now in `_ready`, and return how many are left: none,
/// unless something the Python loop would notice comes up (a signal, a
/// finalizer due, debug mode or a tracer switched on, a handle with a
/// `_run` of its own).
fn run_ready(ls: &LoopState, hs: &HandleState, li: &PyInstance) -> Result<Object, RuntimeError> {
    use crate::stdlib::collections_native::{deque_with_items, fast_op, OP_POPLEFT};
    let interp = super::interp()?;
    let mut left = None;
    loop {
        if left == Some(0) {
            return Ok(Object::Bool(true));
        }
        // SAFETY: the deque is cloned before anything runs.
        let ready = match unsafe { open_loop(ls, li) } {
            Some(open) if super::native_deque(open.ready) => open.ready.clone(),
            _ => break,
        };
        let Some((len, native)) = deque_with_items(&ready, |items| {
            (
                items.len(),
                items.first().is_some_and(|h| runs_natively(hs, h)),
            )
        }) else {
            break;
        };
        // (The handles ready now, not those these make ready.)
        let todo = *left.get_or_insert(len);
        if todo == 0 || !native {
            break;
        }
        let Some(handle) = fast_op(OP_POPLEFT, &ready, None) else {
            break;
        };
        left = Some(todo - 1);
        let cancelled = match &handle {
            // SAFETY: the value is read at once.
            Object::Instance(h) => unsafe { h.slots.peek() }
                .and_then(|s| match super::handle_values(hs, s) {
                    Some(v) => v.get(H_CANCELLED),
                    None => s.get_hinted(H_CANCELLED, "_cancelled"),
                })
                .is_some_and(|c| !matches!(c, Object::Bool(false))),
            _ => false,
        };
        if !cancelled {
            handle_run(hs, std::slice::from_ref(&handle))?;
        }
        interp.release(handle);
        if crate::stdlib::signal_mod::signals_pending()
            || crate::vm_singletons::has_pending_finalizers()
            || crate::vm_singletons::has_pending_weakref_callbacks()
            || crate::trace::any_observers_active()
        {
            break;
        }
    }
    // SAFETY: the deque's length is read at once.
    let left = match left {
        Some(0) => return Ok(Object::Bool(true)),
        Some(n) => n,
        None => match unsafe { li.dict.split_peek() }
            .and_then(|d| d.position_hashed("_ready", crate::object::py_str_hash("_ready")))
            .and_then(|i| li.attr_index_map(i, |_, v| deque_with_items(v, <[Object]>::len)))
            .flatten()
        {
            Some(n) => n,
            None => return Ok(Object::None),
        },
    };
    Ok(Object::Int(left as i64))
}

/// Whether `h` is a handle or a timer whose `_run` is the native one.
#[inline]
fn runs_natively(hs: &HandleState, h: &Object) -> bool {
    let Object::Instance(h) = h else {
        return false;
    };
    // SAFETY: a read that runs no code.
    let Some(cls) = (unsafe { h.class.peek() }) else {
        return false;
    };
    let i = if Rc::ptr_eq(cls, &hs.cls) {
        0
    } else if hs.timer.as_ref().is_some_and(|ts| Rc::ptr_eq(cls, &ts.cls)) {
        1
    } else {
        return false;
    };
    let key = (Rc::as_ptr(cls) as usize, cls.attr_version.get());
    RUNS_NATIVELY.with(|seen| {
        seen[i].get() == key || {
            let ok = hs
                .run_native
                .get()
                .is_some_and(|f| resolves_to(cls, "_run", f));
            if ok {
                seen[i].set(key);
            }
            ok
        }
    })
}

#[cfg(unix)]
mod unix {
    use super::super::finds_stock;
    use super::{
        installed, names, now, open_loop, pop_timer, read, resolves_to, set_slot, timer_slots,
        timers, when_of, HandleState, Kind, LoopState, FEW_TIMERS, HANDLE, H_CANCELLED, LONGEST,
        LOOP, LOOP_PLACES, SELECTOR_PLACES, T_SCHEDULED,
    };
    use crate::error::RuntimeError;
    use crate::object::{DictData, DictKey, Object};
    use crate::sync::{Rc, RefCell};
    use crate::types::{PyInstance, TypeObject};

    /// The loop's class keeps the selector loop's `_process_events`.
    fn loop_kind(ls: &LoopState, cls: &TypeObject) -> Option<Kind> {
        (resolves_to(cls, "time", &ls.time)
            && finds_stock(
                cls,
                "_process_events",
                "BaseSelectorEventLoop._process_events",
                "asyncio.selector_events",
            ))
        .then_some(Kind::Loop)
    }

    /// The selector's class keeps `selectors`' own `select`, over a poll
    /// object, an epoll object, or a kqueue.
    fn selector_kind(cls: &TypeObject) -> Option<Kind> {
        let int = |name| match cls.lookup(name) {
            Some(Object::Int(i)) => Some(i),
            _ => None,
        };
        if cls.name == "PollSelector"
            && finds_stock(cls, "select", "_PollLikeSelector.select", "selectors")
        {
            return Some(Kind::Poll(int("_EVENT_READ")?, int("_EVENT_WRITE")?));
        }
        if cls.name == "EpollSelector"
            && finds_stock(cls, "select", "EpollSelector.select", "selectors")
        {
            return Some(Kind::Epoll);
        }
        (cls.name == "KqueueSelector"
            && finds_stock(cls, "select", "KqueueSelector.select", "selectors"))
        .then_some(Kind::Kqueue)
    }

    /// Drop the cancelled timers at the head of the loop's heap, and
    /// return the seconds until the first other is due (`Some(None)`
    /// without one). `None` when the heap needs the Python code.
    fn until_first(ls: &LoopState, hs: &HandleState, li: &PyInstance) -> Option<Option<f64>> {
        let ts = hs.timer.as_ref()?;
        loop {
            // SAFETY: clones, taken before anything moves.
            let (heap, count, at) = unsafe {
                let ([Object::List(heap), Object::Int(count), _], at) = timers(ls, li)? else {
                    return None;
                };
                let items = heap.peek()?;
                let Some(first) = items.first() else {
                    return Some(None);
                };
                if items.len() > FEW_TIMERS {
                    return None;
                }
                let cancelled = timer_slots(ts, first)?.get_hinted(H_CANCELLED, "_cancelled")?;
                match cancelled {
                    Object::Bool(false) => {
                        let left = when_of(ts, first)? - now(ls)?;
                        return (left <= LONGEST).then_some(Some(left));
                    }
                    Object::Bool(true) if super::orders_stock(ts) => (heap.clone(), *count, at),
                    _ => return None,
                }
            };
            let timer = pop_timer(ts, &heap)?;
            li.attr_replace_index(at, Object::Int(count - 1)).ok()?;
            set_slot(&timer, T_SCHEDULED, "_scheduled", Object::Bool(false));
            super::super::interp().ok()?.release(timer);
        }
    }

    /// What `_selector.select(timeout)` would return, with the wait
    /// `_run_once` would work out; `None`, with nothing done that the
    /// Python code wouldn't do again, for a loop that isn't stock.
    pub(super) fn poll(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
        let [Object::Instance(li)] = args else {
            return None;
        };
        if crate::trace::any_observers_active() || crate::gil::free_threading_enabled() {
            return None;
        }
        let ls = installed(&LOOP)?;
        let hs = installed(&HANDLE)?;
        let n = names();
        // SAFETY: (this block) nothing here runs code until the poll,
        // which uses only clones.
        let (selector, stopping, waiting) = unsafe {
            let waiting = crate::stdlib::collections_native::deque_with_items(
                open_loop(ls, li)?.ready,
                |items| !items.is_empty(),
            )?;
            let ([stopping, selector], _) = read(
                li,
                &LOOP_PLACES,
                [&n.stopping, &n.selector],
                &[&n.process_events],
                |cls| loop_kind(ls, cls),
            )?;
            let stopping = match stopping {
                Object::Bool(b) => *b,
                _ => return None,
            };
            (selector.clone(), stopping, waiting)
        };
        let Object::Instance(sel) = &selector else {
            return None;
        };
        // SAFETY: as above.
        let (poller, map, kind) = unsafe {
            let ([poller, map], places) = read(
                sel,
                &SELECTOR_PLACES,
                [&n.selector, &n.map],
                &[&n.select],
                selector_kind,
            )?;
            (poller.clone(), map.clone(), places.kind)
        };
        let Object::Dict(map) = map else {
            return None;
        };
        let first = until_first(ls, hs, li)?;
        let timeout = if waiting || stopping {
            Some(0.0)
        } else {
            first
        };
        let found = match kind {
            Kind::Poll(read, write) => {
                crate::stdlib::select_mod::poll_events(&poller, timeout, (read, write))?
            }
            Kind::Kqueue => {
                let max = match super::super::inst_attr(sel, &n.max_events) {
                    Some(Object::Int(m)) => usize::try_from(m).ok()?.max(1),
                    _ => return None,
                };
                crate::stdlib::select_mod::kqueue_events(&poller, max, timeout)?
            }
            Kind::Epoll => {
                let max = map.borrow().len().max(1);
                crate::stdlib::select_mod::epoll_events(&poller, max, timeout)?
            }
            Kind::Loop => return None,
        };
        let found = match found {
            Ok(found) => found,
            Err(RuntimeError::PyException(pe))
                if super::super::is_exc(&pe.instance, "InterruptedError") =>
            {
                Vec::new()
            }
            Err(e) => return Some(Err(e)),
        };
        Some(event_list(&map, found))
    }

    /// The `(key, events)` pairs `select` makes of `found`.
    fn event_list(
        map: &Rc<RefCell<DictData>>,
        found: Vec<(i64, bool, bool)>,
    ) -> Result<Object, RuntimeError> {
        let mut out = Vec::with_capacity(found.len());
        for (fd, read, write) in found {
            let Some(key) = map.borrow().get(&DictKey(Object::Int(fd))).cloned() else {
                continue;
            };
            // (`selectors.EVENT_READ` and `EVENT_WRITE`.)
            let events = i64::from(read) | (i64::from(write) << 1);
            let wanted = match super::super::interp()?.load_attr_public(&key, "events")? {
                Object::Int(w) => w,
                _ => 3,
            };
            out.push(Object::new_tuple_array([key, Object::Int(events & wanted)]));
        }
        Ok(Object::new_list(out))
    }
}
