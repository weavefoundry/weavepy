//! VM observability registry — `sys.settrace`, `sys.setprofile`,
//! PEP 669 `sys.monitoring`, PEP 578 `sys.audit`, and the
//! `tracemalloc` allocator hook (RFC 0031).
//!
//! The hooks live in thread-locals so `sys.gettrace()` /
//! `sys.getprofile()` see the right value per thread; the tools of
//! `sys.monitoring` are the process's, and see every thread. The dispatch loop in [`crate::Interpreter::step`] checks
//! [`any_observers_active`] before paying for any of this; once a
//! debugger / profiler / coverage tool calls `settrace` /
//! `setprofile` / `sys.monitoring.set_events`, the slow path runs
//! and the corresponding Python callbacks fire at the right
//! transitions.
//!
//! Event firing follows CPython's
//! `sys.settrace` / `sys.setprofile` contract:
//!
//! * The hook is called with `(frame, event, arg)` where
//!   `event` is one of `'call' | 'line' | 'return' | 'exception'
//!   | 'opcode'` (trace) or `'call' | 'return' | 'c_call' |
//!   'c_return' | 'c_exception'` (profile).
//! * The trace hook's return value becomes the *frame-local* trace
//!   function for subsequent line / return / exception events on
//!   that frame. Returning `None` disables tracing for the frame
//!   (matches CPython).
//! * Re-entrance is guarded: a hook calling user code that itself
//!   raises events must not infinitely recurse. We disable hook
//!   firing for the duration of any hook callout.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use crate::error::RuntimeError;
use crate::object::Object;
use crate::sync::{Rc, RefCell};

/// Process-wide count of registered observers (per-thread trace/profile
/// hooks, the all-threads fallbacks, and monitoring tools whose events the
/// general loop fires: see [`MODE`]). Zero ⇒ definitely no observer anywhere, which
/// lets [`any_observers_active`] — called every bytecode step — bail on
/// a single relaxed load instead of three thread-local borrows. Every
/// registration path routes through the setters below, which keep the
/// count in sync on None↔Some transitions.
static OBSERVER_COUNT: AtomicUsize = AtomicUsize::new(0);

/// [`OBSERVER_COUNT`]'s part that isn't monitoring tools.
static HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);

/// [`OBSERVER_COUNT`], with monitoring tools of any kind counted: what tier
/// 2's compiled code, which fires no events, stops for.
static WATCHER_COUNT: AtomicUsize = AtomicUsize::new(0);

/// How the events of the active monitoring tools fire.
static MODE: AtomicU8 = AtomicU8::new(MODE_OFF);

/// No tool wants an event.
const MODE_OFF: u8 = 0;

/// At the places [`crate::monitor`] arms: nothing else watches, and the
/// tools want events of places only.
const MODE_LOCATED: u8 = 1;

/// In the general loop, which all code runs on meanwhile.
const MODE_GENERAL: u8 = 2;

/// Whether `cProfile`'s profiler is the only tool that wants events, and
/// they fire at armed places.
static PROFILER_ALONE: AtomicBool = AtomicBool::new(false);

/// See [`PROFILER_ALONE`].
#[inline]
pub(crate) fn profiler_alone() -> bool {
    PROFILER_ALONE.load(Ordering::Relaxed)
}

/// Whether monitoring events fire at armed places (see [`crate::monitor`]).
#[inline]
pub(crate) fn located() -> bool {
    MODE.load(Ordering::Relaxed) == MODE_LOCATED
}

/// Adjust the counts for a slot transitioning between empty and occupied.
fn observer_transition(was: bool, is: bool) {
    if was != is {
        for count in [&OBSERVER_COUNT, &HOOK_COUNT, &WATCHER_COUNT] {
            step_count(count, is);
        }
        if MODE.load(Ordering::Relaxed) != MODE_OFF {
            settle_mode(None);
        }
    }
    bump_observer_gen();
}

fn step_count(count: &AtomicUsize, up: bool) {
    if up {
        count.fetch_add(1, Ordering::AcqRel);
    } else {
        count.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Choose how events fire, after the tools or the hooks changed (the events
/// of `code` alone, if given), and arm the places they need.
fn settle_mode(code: Option<&weavepy_compiler::CodeObject>) {
    let mask = read_monitoring(MonitoringTools::union_mask);
    let mode = if mask == 0 {
        MODE_OFF
    } else if mask & !crate::monitor::LOCATABLE == 0
        && HOOK_COUNT.load(Ordering::Acquire) == 0
        && !crate::gil::free_threading_enabled()
        && !crate::monitor::worn_out()
    {
        MODE_LOCATED
    } else {
        MODE_GENERAL
    };
    let alone = mode == MODE_LOCATED
        && crate::stdlib::lsprof_native::on()
        && read_monitoring(|m| {
            m.local_events.is_empty()
                && (0..m.events.len())
                    .all(|t| m.events[t] == 0 || t == crate::stdlib::lsprof_native::TOOL)
        });
    PROFILER_ALONE.store(alone, Ordering::Release);
    let was = MODE.swap(mode, Ordering::AcqRel);
    if (was == MODE_GENERAL) != (mode == MODE_GENERAL) {
        step_count(&OBSERVER_COUNT, mode == MODE_GENERAL);
    }
    if (was == MODE_OFF) != (mode == MODE_OFF) {
        step_count(&WATCHER_COUNT, mode != MODE_OFF);
    }
    #[cfg(feature = "jit")]
    if (was == MODE_LOCATED) != (mode == MODE_LOCATED) {
        crate::tier2::set_aside(mode == MODE_LOCATED);
    }
    bump_observer_gen();
    match code {
        Some(code) if was == mode => {
            if mode == MODE_LOCATED {
                crate::monitor::code_changed(code);
            }
        }
        _ if was == MODE_LOCATED || mode == MODE_LOCATED => crate::monitor::all_changed(),
        _ => {}
    }
}

/// `tracemalloc` started (`on`) or stopped tracing. While it traces, code
/// runs as under any other observer: on the general paths, whose
/// allocation sites register what they build and whose frames are all on
/// the spine a trace's traceback walks. Warm code's fast paths (lean
/// activations, frameless leaves, compiled code) do neither.
pub fn allocation_tracing_changed(on: bool) {
    observer_transition(!on, on);
}

/// RFC 0061 (WS1a): monotonically bumped whenever any observer source —
/// per-thread trace/profile hooks, the all-threads fallbacks, or a
/// monitoring tool's event mask — changes. Hot paths cache derived
/// observer state ([`ObserverSnapshot`], [`monitoring_union_mask_cached`])
/// keyed by this generation, so the per-instruction cost is one relaxed
/// load + compare instead of TLS walks and mask folds.
static OBSERVER_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
pub fn observer_gen() -> u64 {
    OBSERVER_GEN.load(Ordering::Relaxed)
}

#[inline]
fn bump_observer_gen() {
    OBSERVER_GEN.fetch_add(1, Ordering::Release);
    // RFC 0065 (WS1): observer changes also invalidate the dispatch
    // loop's quiet-path snapshot.
    crate::hot_gates::bump_loop_gen();
}

/// A generation-stamped cache of the two observer facts the eval loop
/// needs per instruction: "is any observer active on this thread?" and
/// "which PEP 669 events does any tool want?". Kept as a *local* in the
/// dispatch loop (not on the `Interpreter`) because both derive from
/// thread-local hook tables and an interpreter can be driven from
/// different OS threads across C-API entries; a stack local can never
/// outlive its thread.
#[derive(Debug)]
pub struct ObserverSnapshot {
    gen: u64,
    pub any: bool,
    pub mon_mask: u32,
}

impl ObserverSnapshot {
    /// A stale snapshot; the first [`Self::refresh`] derives.
    pub fn new() -> Self {
        Self {
            gen: 0,
            any: false,
            mon_mask: 0,
        }
    }

    /// One relaxed load + compare on the no-change path.
    #[inline(always)]
    pub fn refresh(&mut self) {
        let g = observer_gen();
        if g != self.gen {
            self.gen = g;
            self.any = any_observers_active();
            // A tool with a non-empty event mask is itself an observer, so
            // without one the union is empty; skip the thread-local fold
            // every fresh activation would otherwise pay.
            self.mon_mask = if self.any { monitoring_union_mask() } else { 0 };
        }
    }
}

impl Default for ObserverSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static TRACE_HOOK: crate::gil::ReleaseUnderGil<RefCell<Option<Hook>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    static PROFILE_HOOK: crate::gil::ReleaseUnderGil<RefCell<Option<Hook>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    /// Re-entrance guard. Set while inside any hook callout so a
    /// hook calling Python code (which itself triggers more events)
    /// doesn't infinitely recurse.
    static HOOK_REENTRY: RefCell<u32> = const { RefCell::new(0) };
    /// CPython's `PyThreadState_EnterTracing` depth: while > 0, trace
    /// and profile callbacks are suppressed. Raised around audit-hook
    /// invocations (PEP 578: hooks run untraced unless the hook object
    /// carries a truthy `__cantrace__` — test_audit test_cantrace).
    static TRACING_SUPPRESS: RefCell<u32> = const { RefCell::new(0) };
}

/// The tools of `sys.monitoring`. Nothing runs code while the lock is held.
static MONITORING_TOOLS: LazyLock<Mutex<MonitoringTools>> =
    LazyLock::new(|| Mutex::new(MonitoringTools::new()));

// PEP 578 audit hooks are *per-interpreter* in CPython, not per-thread:
// a hook added on the main thread observes `sys.audit` calls made from
// worker threads (`test_audit.test_threading` fires `test.test_func`
// from inside `_thread.start_new_thread`). Object access is GIL-serial.
static AUDIT_HOOKS_GLOBAL: Mutex<Vec<Object>> = Mutex::new(Vec::new());
static AUDIT_SET: AtomicBool = AtomicBool::new(false);

/// RAII for the CPython `EnterTracing`/`LeaveTracing` pair.
#[derive(Debug)]
pub struct TracingSuppressGuard {
    _private: (),
}

impl TracingSuppressGuard {
    pub fn enter() -> Self {
        TRACING_SUPPRESS.with(|c| *c.borrow_mut() += 1);
        Self { _private: () }
    }
}

impl Drop for TracingSuppressGuard {
    fn drop(&mut self) {
        TRACING_SUPPRESS.with(|c| {
            let mut d = c.borrow_mut();
            *d = d.saturating_sub(1);
        });
    }
}

/// True while an audit hook (without `__cantrace__`) is running on
/// this thread: trace/profile events must not fire.
#[inline]
pub fn tracing_suppressed() -> bool {
    TRACING_SUPPRESS.with(|c| *c.borrow() > 0)
}

/// Temporarily lift the suppression for a `__cantrace__` hook
/// (CPython's `LeaveTracing` around the vectorcall). The hook-reentry
/// depth is lifted too: trace/profile callouts share it with audit
/// dispatch, and a `__cantrace__` hook explicitly opts into being
/// traced while it runs.
#[derive(Debug)]
pub struct TracingAllowGuard {
    suppress_restore: u32,
    reentry_restore: u32,
}

impl TracingAllowGuard {
    pub fn enter() -> Self {
        let suppress_restore = TRACING_SUPPRESS.with(|c| {
            let mut d = c.borrow_mut();
            let saved = *d;
            *d = 0;
            saved
        });
        let reentry_restore = HOOK_REENTRY.with(|c| {
            let mut d = c.borrow_mut();
            let saved = *d;
            *d = 0;
            saved
        });
        Self {
            suppress_restore,
            reentry_restore,
        }
    }
}

impl Drop for TracingAllowGuard {
    fn drop(&mut self) {
        let suppress = self.suppress_restore;
        let reentry = self.reentry_restore;
        TRACING_SUPPRESS.with(|c| *c.borrow_mut() = suppress);
        HOOK_REENTRY.with(|c| *c.borrow_mut() = reentry);
    }
}

// `threading.settrace_all_threads` / `setprofile_all_threads` (via
// `sys._settraceallthreads` / `sys._setprofileallthreads`) install a
// hook on *every* thread, including ones already running. WeavePy can't
// write another thread's thread-local, so we keep a process-global
// fallback: a thread with no explicit per-thread hook observes the
// all-threads hook instead. The `*_SET` gates keep the common
// (no-global-hook) path a single relaxed bool load.
static ALL_TRACE_HOOK: Mutex<Option<Hook>> = Mutex::new(None);
static ALL_PROFILE_HOOK: Mutex<Option<Hook>> = Mutex::new(None);
static ALL_TRACE_SET: AtomicBool = AtomicBool::new(false);
static ALL_PROFILE_SET: AtomicBool = AtomicBool::new(false);

/// Bookkeeping for PEP 669 `sys.monitoring`.
///
/// Tools register their callbacks for a set of events; the runtime
/// fires the union of all registered callbacks. Tool IDs are bounded
/// (0..=5 in CPython 3.13) and each event is a bit mask.
#[derive(Default, Debug)]
pub struct MonitoringTools {
    /// `tool_id -> name` for `sys.monitoring.use_tool_id`.
    pub tools: [Option<String>; 6],
    /// `tool_id -> (event_index -> callback)` for
    /// `sys.monitoring.register_callback`.
    pub callbacks: [[Option<Object>; 32]; 6],
    /// `tool_id -> active event mask` for `sys.monitoring.set_events`.
    pub events: [u32; 6],
    /// `code id -> per-tool local event masks` for
    /// `sys.monitoring.set_local_events` (PEP 669 local events).
    pub local_events: std::collections::HashMap<u64, [u32; 6], crate::monitor::BuildHash>,
    /// Locations a callback returned `sys.monitoring.DISABLE` for:
    /// `(code id, instruction offset, tool, event index)`. Cleared by
    /// `sys.monitoring.restart_events`.
    pub disabled: std::collections::HashSet<(u64, u32, u8, u8), crate::monitor::BuildHash>,
    /// Tools whose BRANCH_LEFT/RIGHT callbacks were installed through
    /// the deprecated composite `BRANCH` event: a `DISABLE` from one
    /// half then also disables the other half at the same branch
    /// (CPython's `_PyLegacyBranchEventHandler`).
    pub legacy_branch: [bool; 6],
    /// See [`Self::union_mask`].
    union: u32,
}

impl MonitoringTools {
    pub fn new() -> Self {
        Self {
            legacy_branch: [false; 6],
            tools: [None, None, None, None, None, None],
            callbacks: [
                [const { None }; 32],
                [const { None }; 32],
                [const { None }; 32],
                [const { None }; 32],
                [const { None }; 32],
                [const { None }; 32],
            ],
            events: [0; 6],
            local_events: std::collections::HashMap::default(),
            disabled: std::collections::HashSet::default(),
            union: 0,
        }
    }

    /// Whether `tool` disabled `event` at the instruction `pc` of the code
    /// object `code_id`.
    pub fn is_disabled(&self, code_id: u64, pc: u32, tool: usize, event: usize) -> bool {
        self.disabled
            .contains(&(code_id, pc, tool as u8, event as u8))
    }

    /// Union of every tool's active event mask — global and local.
    /// The dispatcher checks `(mask & EVENT_BIT) != 0` to know
    /// whether any tool wants this event before paying for the
    /// callback walk.
    pub fn union_mask(&self) -> u32 {
        self.union
    }

    fn reckon_union(&mut self) {
        let global = self.events.iter().fold(0, |acc, m| acc | *m);
        self.union = self
            .local_events
            .values()
            .flatten()
            .fold(global, |acc, m| acc | *m);
    }

    /// The events that any tool wants of the code object `code_id` alone.
    fn local_union(&self, code_id: u64) -> u32 {
        self.local_events
            .get(&code_id)
            .map_or(0, |per_tool| per_tool.iter().fold(0, |acc, m| acc | *m))
    }

    /// Per-tool effective mask for a code object: global events plus
    /// that code's local events.
    pub fn effective_events(&self, code_id: u64) -> [u32; 6] {
        let mut masks = self.events;
        if let Some(per_tool) = self.local_events.get(&code_id) {
            for (mask, local) in masks.iter_mut().zip(per_tool) {
                *mask |= local;
            }
        }
        masks
    }
}

/// Which observer slot a hook invocation belongs to. Used so that
/// when a hook raises on a non-`exception` event we can disable the
/// *right* hook (CPython turns off the offending trace/profile
/// function and re-raises).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HookKind {
    Trace,
    Profile,
}

/// The events of trace and profile functions, numbered as `PyTrace_…`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HookEvent {
    Call = 0,
    Exception = 1,
    Line = 2,
    Return = 3,
    CCall = 4,
    CException = 5,
    CReturn = 6,
    Opcode = 7,
}

impl HookEvent {
    /// The name that a function in Python gets.
    pub fn name(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Exception => "exception",
            Self::Line => "line",
            Self::Return => "return",
            Self::CCall => "c_call",
            Self::CException => "c_exception",
            Self::CReturn => "c_return",
            Self::Opcode => "opcode",
        }
    }
}

/// What [`NativeHook::call`] is: it gets a frame, the event, and its value,
/// which there's none of where an exception ends the frame.
pub type NativeCall =
    Box<dyn Fn(&Object, HookEvent, Option<&Object>) -> Result<(), RuntimeError> + Send + Sync>;

/// A trace or profile function in C (`PyEval_SetTrace`): it gets the events
/// of every frame, whatever the frame's `f_trace` is.
#[allow(missing_debug_implementations)]
pub struct NativeHook {
    pub call: NativeCall,
    /// What `sys.gettrace()` says: the object that goes with the function.
    pub shown: Object,
}

/// A trace or profile function.
#[derive(Clone)]
#[allow(missing_debug_implementations)]
pub enum Hook {
    Python(Object),
    Native(Rc<NativeHook>),
}

impl Hook {
    fn of(function: Object) -> Option<Self> {
        match function {
            Object::None => None,
            other => Some(Self::Python(other)),
        }
    }

    /// `sys.gettrace()`'s or `sys.getprofile()`'s answer.
    pub fn shown(&self) -> Object {
        match self {
            Self::Python(function) => function.clone(),
            Self::Native(hook) => hook.shown.clone(),
        }
    }
}

/// Install `hook` on this thread.
fn install(
    slot: &'static std::thread::LocalKey<crate::gil::ReleaseUnderGil<RefCell<Option<Hook>>>>,
    hook: Option<Hook>,
) {
    let old = slot.with(|cell| {
        let is = hook.is_some();
        let old = std::mem::replace(&mut *cell.borrow_mut(), hook);
        observer_transition(old.is_some(), is);
        old
    });
    // (Last: the end of what goes with it may run code.)
    drop(old);
}

pub fn set_trace_hook(hook: Object) {
    install(&TRACE_HOOK, Hook::of(hook));
}

/// `PyEval_SetTrace`.
pub fn set_native_trace(hook: Option<NativeHook>) {
    install(&TRACE_HOOK, hook.map(|h| Hook::Native(Rc::new(h))));
}

pub fn trace_hook() -> Option<Hook> {
    // While an audit hook runs (CPython `EnterTracing`), events are
    // suppressed — dispatch sees no hook. `sys.gettrace` uses
    // [`trace_hook_raw`] so introspection still works.
    if tracing_suppressed() {
        return None;
    }
    trace_hook_raw()
}

pub fn trace_hook_raw() -> Option<Hook> {
    if let Some(h) = TRACE_HOOK.with(|cell| cell.borrow().clone()) {
        return Some(h);
    }
    if ALL_TRACE_SET.load(Ordering::Acquire) {
        return ALL_TRACE_HOOK.lock().unwrap().clone();
    }
    None
}

/// `threading.settrace_all_threads` — install `hook` on every thread.
/// Sets the calling thread's own hook *and* the process-global
/// fallback, so threads already running (which we can't reach through
/// their thread-locals) observe it via [`trace_hook`].
pub fn set_trace_all_threads(hook: Object) {
    install_all(&TRACE_HOOK, &ALL_TRACE_SET, &ALL_TRACE_HOOK, Hook::of(hook));
}

/// `PyEval_SetTraceAllThreads`.
pub fn set_native_trace_all_threads(hook: Option<NativeHook>) {
    let hook = hook.map(|h| Hook::Native(Rc::new(h)));
    install_all(&TRACE_HOOK, &ALL_TRACE_SET, &ALL_TRACE_HOOK, hook);
}

fn install_all(
    slot: &'static std::thread::LocalKey<crate::gil::ReleaseUnderGil<RefCell<Option<Hook>>>>,
    set: &AtomicBool,
    all: &Mutex<Option<Hook>>,
    hook: Option<Hook>,
) {
    let was = set.swap(hook.is_some(), Ordering::AcqRel);
    observer_transition(was, hook.is_some());
    let old = std::mem::replace(&mut *all.lock().unwrap(), hook.clone());
    install(slot, hook);
    drop(old);
}

pub fn set_profile_hook(hook: Object) {
    install(&PROFILE_HOOK, Hook::of(hook));
}

/// `PyEval_SetProfile`.
pub fn set_native_profile(hook: Option<NativeHook>) {
    install(&PROFILE_HOOK, hook.map(|h| Hook::Native(Rc::new(h))));
}

pub fn profile_hook() -> Option<Hook> {
    if tracing_suppressed() {
        return None;
    }
    profile_hook_raw()
}

pub fn profile_hook_raw() -> Option<Hook> {
    if let Some(h) = PROFILE_HOOK.with(|cell| cell.borrow().clone()) {
        return Some(h);
    }
    if ALL_PROFILE_SET.load(Ordering::Acquire) {
        return ALL_PROFILE_HOOK.lock().unwrap().clone();
    }
    None
}

/// `threading.setprofile_all_threads` — see [`set_trace_all_threads`].
pub fn set_profile_all_threads(hook: Object) {
    let hook = Hook::of(hook);
    install_all(&PROFILE_HOOK, &ALL_PROFILE_SET, &ALL_PROFILE_HOOK, hook);
}

/// `PyEval_SetProfileAllThreads`.
pub fn set_native_profile_all_threads(hook: Option<NativeHook>) {
    let hook = hook.map(|h| Hook::Native(Rc::new(h)));
    install_all(&PROFILE_HOOK, &ALL_PROFILE_SET, &ALL_PROFILE_HOOK, hook);
}

/// For an OS thread that goes on to run another Python thread (see
/// `thread_real`'s worker pool): no trace or profile function, as a new
/// thread starts with.
pub(crate) fn reset_thread() {
    set_trace_hook(Object::None);
    set_profile_hook(Object::None);
}

fn monitoring_tools() -> MutexGuard<'static, MonitoringTools> {
    MONITORING_TOOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Read the tools.
pub fn read_monitoring<R>(f: impl FnOnce(&MonitoringTools) -> R) -> R {
    f(&monitoring_tools())
}

/// Change something about the tools other than the events they want.
/// (`f` hands out what it takes from them, to be dropped after.)
pub fn edit_monitoring<R>(f: impl FnOnce(&mut MonitoringTools) -> R) -> R {
    f(&mut monitoring_tools())
}

/// Change the tools' events (or what's disabled): those of `code` alone, if
/// it's given.
pub fn change_events<R>(
    code: Option<&weavepy_compiler::CodeObject>,
    f: impl FnOnce(&mut MonitoringTools) -> R,
) -> R {
    let r = edit_monitoring(|m| {
        let id = code.map(|c| std::ptr::from_ref(c) as u64);
        let was = id.map(|id| m.local_union(id));
        let r = f(m);
        // (A tool like `coverage` asks for the events of each code object by
        // itself.)
        match (id.map(|id| m.local_union(id)), was) {
            (Some(now), Some(was)) if was & !now == 0 => m.union |= now,
            _ => m.reckon_union(),
        }
        r
    });
    settle_mode(code);
    r
}

/// Add an audit hook (PEP 578). Hooks fire in the order they were
/// registered when `sys.audit(event, *args)` is called.
pub fn add_audit_hook(hook: Object) {
    if matches!(hook, Object::None) {
        return;
    }
    AUDIT_HOOKS_GLOBAL.lock().unwrap().push(hook);
    AUDIT_SET.store(true, Ordering::Release);
}

pub fn audit_hooks() -> Vec<Object> {
    AUDIT_HOOKS_GLOBAL.lock().unwrap().clone()
}

/// True when any observer (trace / profile / monitoring tool /
/// audit hook) is registered. The dispatch loop uses this as a
/// fast bail-out so the no-observer path stays free.
///
/// The common no-observer case is a single relaxed load of
/// [`OBSERVER_COUNT`]; the per-thread re-check below only runs once
/// some thread has registered something. (The count is a process-wide
/// over-approximation — a hook on thread A makes thread B take the slow
/// re-check — but observers are vanishingly rare outside debuggers.)
#[inline(always)]
pub fn any_observers_active() -> bool {
    if OBSERVER_COUNT.load(Ordering::Relaxed) == 0 {
        return false;
    }
    any_observers_active_slow()
}

/// The count [`any_watchers_active`] tests first, for native code that
/// tests it in line (a `usize`: nonzero while any may be active).
pub(crate) fn watcher_count_flag() -> *const usize {
    WATCHER_COUNT.as_ptr()
}

/// [`any_observers_active`], or monitoring tools whose events fire at armed
/// places: what stands in for Python code that a tool could want events of
/// steps aside.
#[inline(always)]
pub fn any_watchers_active() -> bool {
    if WATCHER_COUNT.load(Ordering::Relaxed) == 0 {
        return false;
    }
    (located() && !in_hook()) || any_observers_active_slow()
}

/// Whether a trace, profile, or monitoring callback runs on this thread, in
/// which no event fires.
pub(crate) fn in_hook() -> bool {
    HOOK_REENTRY.with(|cell| *cell.borrow() > 0)
}

#[cold]
#[inline(never)]
fn any_observers_active_slow() -> bool {
    if crate::stdlib::tracemalloc_real::is_tracking() {
        return true;
    }
    // No event fires in a callback, so a debugger's or a tracer's own code
    // runs as it would with nothing watching. (What code the callback leaves
    // on the stack below it asks again once it's over.)
    if in_hook() {
        return false;
    }
    TRACE_HOOK.with(|cell| cell.borrow().is_some())
        || PROFILE_HOOK.with(|cell| cell.borrow().is_some())
        || ALL_TRACE_SET.load(Ordering::Acquire)
        || ALL_PROFILE_SET.load(Ordering::Acquire)
        || MODE.load(Ordering::Acquire) == MODE_GENERAL
}

/// True when any audit hook is registered.
#[inline]
pub fn any_audit_active() -> bool {
    AUDIT_SET.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// RFC 0060 — `_testinternalcapi.set_eval_frame_record` (CPython's
// `_PyInterpreterState_SetEvalFrameFunc` probe, test_optimizer /
// test_capi). While installed, every frame evaluation appends its code
// object to the caller's list; `set_eval_frame_default` uninstalls it.
// The gate is one relaxed load on frame entry, zero when unused.
// ---------------------------------------------------------------------------

static EVAL_FRAME_RECORD_ACTIVE: AtomicBool = AtomicBool::new(false);
static EVAL_FRAME_RECORD: Mutex<Option<Object>> = Mutex::new(None);

pub fn set_eval_frame_record(list: Object) {
    *EVAL_FRAME_RECORD.lock().unwrap() = Some(list);
    EVAL_FRAME_RECORD_ACTIVE.store(true, Ordering::Release);
    crate::hot_gates::bump_loop_gen();
    // A running burst's direct calls test the gate once per burst (see
    // `CoreSwitch::calls_ok`): the new generation ends it.
    crate::hot_gates::bump_loop_gen();
}

pub fn set_eval_frame_default() {
    EVAL_FRAME_RECORD_ACTIVE.store(false, Ordering::Release);
    *EVAL_FRAME_RECORD.lock().unwrap() = None;
    crate::hot_gates::bump_loop_gen();
}

#[inline]
pub fn eval_frame_record_active() -> bool {
    EVAL_FRAME_RECORD_ACTIVE.load(Ordering::Relaxed)
}

/// Append one executed frame's code object to the recording list.
pub fn record_eval_frame(code: Object) {
    if let Some(Object::List(l)) = &*EVAL_FRAME_RECORD.lock().unwrap() {
        l.borrow_mut().push(code);
    }
}

/// Re-entrance guard. Use when calling into Python from inside a
/// hook so nested events don't fire and infinite-loop.
pub struct ReentryGuard {
    _private: (),
}

impl ReentryGuard {
    /// Acquire the guard. Returns `None` if a hook is already on
    /// the stack — the caller should silently skip its event in
    /// that case.
    pub fn acquire() -> Option<Self> {
        let entered = HOOK_REENTRY.with(|cell| {
            let mut depth = cell.borrow_mut();
            if *depth > 0 {
                false
            } else {
                *depth = 1;
                true
            }
        });
        if entered {
            Some(Self { _private: () })
        } else {
            None
        }
    }
}

impl Drop for ReentryGuard {
    fn drop(&mut self) {
        HOOK_REENTRY.with(|cell| {
            let mut depth = cell.borrow_mut();
            *depth = depth.saturating_sub(1);
        });
    }
}

impl std::fmt::Debug for ReentryGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReentryGuard").finish()
    }
}

/// CPython's `_PyEval_CallTracing` (`sys.call_tracing`): save the hook
/// re-entry depth and reset it to zero so trace events fire again inside
/// the call — that's how pdb's `debug` command re-enters a fully traced
/// recursive debugger from inside a trace callback. The saved depth is
/// restored on drop.
#[derive(Debug)]
pub struct TracingReenabled {
    saved: u32,
}

impl Default for TracingReenabled {
    fn default() -> Self {
        Self::new()
    }
}

impl TracingReenabled {
    pub fn new() -> Self {
        let saved = HOOK_REENTRY.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
        Self { saved }
    }
}

impl Drop for TracingReenabled {
    fn drop(&mut self) {
        let saved = self.saved;
        HOOK_REENTRY.with(|cell| *cell.borrow_mut() = saved);
    }
}

// ---------- PEP 669 event indices ----------
//
// These are CPython 3.14's `PY_MONITORING_EVENT_*` numbers
// (`Include/cpython/monitoring.h`), so `sys.monitoring.events.X` values
// and raw event-set integers (`set_events(tool, 15)`) agree with CPython.
//
// Local events (may be set per code object, callbacks may DISABLE):
pub const EVENT_PY_START: usize = 0;
pub const EVENT_PY_RESUME: usize = 1;
pub const EVENT_PY_RETURN: usize = 2;
pub const EVENT_PY_YIELD: usize = 3;
pub const EVENT_CALL: usize = 4;
pub const EVENT_LINE: usize = 5;
pub const EVENT_INSTRUCTION: usize = 6;
pub const EVENT_JUMP: usize = 7;
/// 3.14 split `BRANCH` into the not-taken (`BRANCH_LEFT`) and taken
/// (`BRANCH_RIGHT`) halves; `EVENT_BRANCH` remains as the deprecated
/// composite (setting it sets both halves, registering a callback for
/// it registers the callback for both).
pub const EVENT_BRANCH_LEFT: usize = 8;
pub const EVENT_BRANCH_RIGHT: usize = 9;
pub const EVENT_STOP_ITERATION: usize = 10;
// Other events, mainly exceptions (global-only):
pub const EVENT_RAISE: usize = 11;
pub const EVENT_EXCEPTION_HANDLED: usize = 12;
pub const EVENT_PY_UNWIND: usize = 13;
pub const EVENT_PY_THROW: usize = 14;
pub const EVENT_RERAISE: usize = 15;
// Ancillary events:
pub const EVENT_C_RETURN: usize = 16;
pub const EVENT_C_RAISE: usize = 17;
pub const EVENT_BRANCH: usize = 18;
/// Number of event indices (`_PY_MONITORING_EVENTS`).
pub const NUM_EVENTS: usize = 19;

thread_local! {
    /// `tstate->what_event`: the PEP 669 event whose callbacks are
    /// currently being dispatched on this thread (`-1` when none).
    /// `frame.f_lineno = n` consults it — CPython allows the jump from
    /// LINE/PY_RESUME/JUMP/BRANCH_*/PY_YIELD callbacks and words its
    /// refusal by the event kind (test_monitoring
    /// `test_callback_set_frame_lineno`).
    static WHAT_EVENT: std::cell::Cell<i32> = const { std::cell::Cell::new(-1) };
}

/// The event being dispatched on this thread, if any.
pub fn what_event() -> Option<usize> {
    let e = WHAT_EVENT.with(std::cell::Cell::get);
    usize::try_from(e).ok()
}

/// Scoped `tstate->what_event = idx` (restores the previous value on
/// drop, so a callback that itself triggers events unwinds correctly).
#[derive(Debug)]
pub struct WhatEventGuard {
    prev: i32,
}

impl WhatEventGuard {
    pub fn new(event_idx: usize) -> Self {
        let prev = WHAT_EVENT.with(|c| c.replace(event_idx as i32));
        Self { prev }
    }
}

impl Drop for WhatEventGuard {
    fn drop(&mut self) {
        let prev = self.prev;
        WHAT_EVENT.with(|c| c.set(prev));
    }
}

/// Expand the deprecated composite `BRANCH` bit into `BRANCH_LEFT |
/// BRANCH_RIGHT` (CPython `monitoring_set_events_impl`).
#[inline]
pub const fn expand_branch_mask(mask: u32) -> u32 {
    if mask & event_mask(EVENT_BRANCH) != 0 {
        (mask & !event_mask(EVENT_BRANCH))
            | event_mask(EVENT_BRANCH_LEFT)
            | event_mask(EVENT_BRANCH_RIGHT)
    } else {
        mask
    }
}

/// Bit mask for the given event index.
#[inline]
pub const fn event_mask(idx: usize) -> u32 {
    1u32 << idx
}

/// Events that may be set per-code-object (`set_local_events`) and
/// whose callbacks may return `sys.monitoring.DISABLE`. Everything
/// else (the exception family and the C-call results) is global-only
/// and non-disableable, per PEP 669.
pub const LOCAL_EVENTS_MASK: u32 = event_mask(EVENT_PY_START)
    | event_mask(EVENT_PY_RESUME)
    | event_mask(EVENT_PY_RETURN)
    | event_mask(EVENT_PY_YIELD)
    | event_mask(EVENT_CALL)
    | event_mask(EVENT_LINE)
    | event_mask(EVENT_INSTRUCTION)
    | event_mask(EVENT_JUMP)
    | event_mask(EVENT_BRANCH)
    | event_mask(EVENT_BRANCH_LEFT)
    | event_mask(EVENT_BRANCH_RIGHT)
    | event_mask(EVENT_STOP_ITERATION);

/// Every settable event bit. `C_RETURN`/`C_RAISE` are in the word but
/// `set_events` rejects them (they fire whenever `CALL` is set).
pub const ALL_EVENTS_MASK: u32 = (1u32 << NUM_EVENTS) - 1;

/// Human-readable PEP 669 event name (for `DISABLE` error messages).
pub fn monitoring_event_name(event_idx: usize) -> &'static str {
    match event_idx {
        EVENT_BRANCH => "BRANCH",
        EVENT_CALL => "CALL",
        EVENT_C_RAISE => "C_RAISE",
        EVENT_C_RETURN => "C_RETURN",
        EVENT_EXCEPTION_HANDLED => "EXCEPTION_HANDLED",
        EVENT_INSTRUCTION => "INSTRUCTION",
        EVENT_JUMP => "JUMP",
        EVENT_LINE => "LINE",
        EVENT_PY_RESUME => "PY_RESUME",
        EVENT_PY_RETURN => "PY_RETURN",
        EVENT_PY_START => "PY_START",
        EVENT_PY_THROW => "PY_THROW",
        EVENT_PY_UNWIND => "PY_UNWIND",
        EVENT_PY_YIELD => "PY_YIELD",
        EVENT_RAISE => "RAISE",
        EVENT_RERAISE => "RERAISE",
        EVENT_STOP_ITERATION => "STOP_ITERATION",
        EVENT_BRANCH_LEFT => "BRANCH_LEFT",
        EVENT_BRANCH_RIGHT => "BRANCH_RIGHT",
        _ => "?",
    }
}

/// Union of every tool's active monitoring mask (global + local).
pub fn monitoring_union_mask() -> u32 {
    read_monitoring(MonitoringTools::union_mask)
}

/// RFC 0061 (WS1a): generation-cached [`monitoring_union_mask`] for hot
/// opcode arms that gate per-instruction events (BRANCH/JUMP,
/// INSTRUCTION, the call-boundary PY_* probes). One thread-local read +
/// one relaxed load on the no-change path; the borrow-and-fold only runs
/// when an observer source actually changed.
#[inline]
pub fn monitoring_union_mask_cached() -> u32 {
    thread_local! {
        static CACHED: std::cell::Cell<(u64, u32)> = const { std::cell::Cell::new((0, 0)) };
    }
    CACHED.with(|c| {
        let (gen, mask) = c.get();
        let g = observer_gen();
        if g == gen {
            return mask;
        }
        let fresh = monitoring_union_mask();
        c.set((g, fresh));
        fresh
    })
}

// The `sys.monitoring.DISABLE` / `MISSING` sentinels. Identity
// objects: the dispatcher compares callback return values against
// `DISABLE` by pointer, so the module namespace and the dispatcher
// must share the very same objects. Process-global (like the audit
// hooks) so every interpreter/thread observes one canonical pair;
// object access is GIL-serial.
static MON_SENTINELS: Mutex<Option<(Object, Object)>> = Mutex::new(None);

/// Whether a callback returned `DISABLE`.
pub(crate) fn is_disable(value: &Object) -> bool {
    matches!(value, Object::Instance(_)) && value.is_same(&monitoring_sentinels().0)
}

/// `(DISABLE, MISSING)`.
pub fn monitoring_sentinels() -> (Object, Object) {
    let mut guard = MON_SENTINELS.lock().unwrap();
    if guard.is_none() {
        // CPython's are plain objects.
        let object = Object::Type(crate::builtin_types::builtin_types().object_.clone());
        let mk = || {
            crate::builtin_types::object_new(std::slice::from_ref(&object)).unwrap_or(Object::None)
        };
        *guard = Some((mk(), mk()));
    }
    guard.clone().expect("just initialized")
}
