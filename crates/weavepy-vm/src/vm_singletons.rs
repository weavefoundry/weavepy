//! WeavePy singleton values exposed in `builtins` — `NotImplemented`
//! and `Ellipsis`. CPython hands out the *same* object for every
//! reference: `a is NotImplemented` is an identity test, not a
//! comparison. We mirror that by building both once at process start
//! and serving the same `Rc` for the lifetime of the interpreter.
//!
//! Both values are modelled as bare `object()` instances backed by a
//! per-singleton anonymous type. This is enough for the comparison
//! sentinel use case (`return NotImplemented` from `__lt__` etc.) and
//! for the indexing protocol value bound to the `...` literal. We
//! don't yet wire either into the type system as `types.EllipsisType`
//! / `types.NotImplementedType`; nothing in the stdlib reaches for
//! those directly.

use std::sync::OnceLock;

use parking_lot::Mutex;

use crate::sync::{Rc, RefCell};

use crate::object::Object;
use crate::types::{PyInstance, TypeObject};

// `NotImplemented` / `Ellipsis` are **process-global** singletons, not
// per-thread: CPython's `x is NotImplemented` identity test must hold no
// matter which OS thread minted the value. A thread-local here was a real
// bug — `object.__subclasshook__` (and every `return NotImplemented`
// site) handed back the *current thread's* instance, so an ABC
// `issubclass()` running on a worker thread saw `ok is not NotImplemented`
// and tripped `_py_abc`'s `assert isinstance(ok, bool)` (e.g. importing
// `decimal`/`numbers` on a `multiprocessing.managers` accepter thread).
// `Object` is `Send + Sync` (it is `Arc`/`GilCell`-backed), so a single
// shared instance is safe to serve everywhere.
//
// These are stored as a plain `OnceLock<Object>` (not a `Mutex`): they are
// read on *every* `return NotImplemented` rich-compare/binop fallback and on
// every `...`/`Ellipsis` reference — one of the hottest paths in the VM. A
// per-call `Mutex::lock()` there serialised the path and measurably slowed
// io/comparison-heavy suites (test_io/test_tarfile/test_zipfile ran ~3-5×
// slower). `OnceLock` is a one-time atomic init, then a lock-free read.

thread_local! {
    /// Pending `__del__` finalizer invocations queued by the cycle
    /// GC. Drained at the next eval-loop tick by the interpreter.
    /// See [`crate::gc_trace::run_finalizer`] for the producer side.
    pub(crate) static PENDING_FINALIZERS: crate::gil::ReleaseUnderGil<RefCell<Vec<Object>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(Vec::new())) };
    /// Pending weakref-callback invocations `(callback, weakref_obj)`
    /// queued when a referent dies (cycle GC, refcount reap, registry
    /// sweep). Drained alongside the finalizer queue.
    pub(crate) static PENDING_WEAKREF_CALLBACKS: crate::gil::ReleaseUnderGil<RefCell<Vec<(Object, Object)>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(Vec::new())) };
}

/// Process-wide count of parked `__del__` requests and weakref callbacks
/// across all threads' [`PENDING_FINALIZERS`] and
/// [`PENDING_WEAKREF_CALLBACKS`] queues (RFC 0058 WS2). The eval loop
/// probes for pending work *every instruction*; a macOS thread-local
/// access plus a `RefCell` borrow there is measurably expensive, so
/// this relaxed atomic is the fast gate and the thread-local queues
/// stay the precise, per-thread source of truth. A drain re-raises the
/// shared hot gate while it's nonzero, so one thread's drain never
/// strands work another thread queued.
static PENDING_FINALIZER_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Push an instance whose `__del__` should run at the next safe
/// point. Called by the cycle GC during its clear phase.
pub fn push_pending_finalizer(obj: Object) {
    PENDING_FINALIZERS.with(|cell| {
        cell.borrow_mut().push(obj);
    });
    PENDING_FINALIZER_COUNT.fetch_add(1, std::sync::atomic::Ordering::Release);
    crate::hot_gates::set(crate::hot_gates::PENDING_FINALIZERS);
    crate::gc_trace::mark_maybe_dead();
}

/// Like [`push_pending_finalizer`], but callable from `Drop` impls:
/// tolerates thread-teardown (destroyed TLS) and re-entrant borrows
/// by silently dropping the request.
pub fn try_push_pending_finalizer(obj: Object) {
    let mut pending = Some(obj);
    let pushed = PENDING_FINALIZERS
        .try_with(|cell| {
            if let Ok(mut queue) = cell.try_borrow_mut() {
                queue.push(pending.take().expect("pending finalizer exists"));
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if pushed {
        PENDING_FINALIZER_COUNT.fetch_add(1, std::sync::atomic::Ordering::Release);
        crate::hot_gates::set(crate::hot_gates::PENDING_FINALIZERS);
        crate::gc_trace::mark_maybe_dead();
    } else if let Some(obj) = pending {
        // No safe point can run this request during TLS teardown or a
        // reentrant queue borrow. Suppress its Drop fallback before releasing
        // the unscheduled copy, or Drop would keep resurrecting it forever.
        match &obj {
            Object::Instance(inst) => inst.finalize_ran.set(true),
            Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g) => {
                g.finalize_ran.set(true);
            }
            Object::MemoryView(owed) => {
                owed.release_inner.take();
            }
            _ => {}
        }
    }
}

/// The last reference to `arc`'s object, a `PyInstance` or a `PyGenerator`
/// (see `rc::Rc`'s `Drop`), is going. One that owes a finalizer (an
/// instance whose class has `__del__`, a suspended generator, a coroutine
/// never awaited) is queued, still alive at its own address, for the next
/// safe point; anything else is released.
pub(crate) fn finalize_on_last_release<T: ?Sized + 'static>(arc: std::sync::Arc<T>) {
    #[cfg(unix)]
    use crate::stdlib::select_mod::poll_released;
    #[cfg(not(unix))]
    let poll_released = |_: &crate::types::PyInstance| false;
    use crate::object::{CoroutineKind, GeneratorState, PyGenerator};
    use crate::types::PyInstance;
    use std::any::TypeId;
    use std::sync::Arc;
    let t = TypeId::of::<T>();
    if t == TypeId::of::<PyInstance>() {
        let inst = Arc::into_raw(arc).cast::<PyInstance>();
        // SAFETY: `T` is `PyInstance` (the cast drops no metadata), and
        // this is its last reference.
        if unsafe { crate::park::park(inst) } {
            return;
        }
        // SAFETY: the reference is still this function's.
        let inst = unsafe { Arc::from_raw(inst) };
        let inst = if inst.c_body.is_set() {
            match crate::types::keep_for_c(Rc::from_arc(inst)) {
                Ok(()) => return,
                Err(inst) => Rc::into_arc(inst),
            }
        } else {
            inst
        };
        // A natively served `datetime` value: back to its pool (see
        // `stdlib::datetime_native::recycle`). With no weak reference the
        // last owner is the only one who can reach the class.
        let inst = if Arc::weak_count(&inst) == 0
            // SAFETY: as above.
            && unsafe { &*inst.class.as_ptr() }.native_kind.get() != 0
        {
            match crate::stdlib::datetime_native::recycle(Rc::from_arc(inst)) {
                Ok(()) => return,
                Err(inst) => Rc::into_arc(inst),
            }
        } else {
            inst
        };
        let owes = !inst.finalize_ran.get()
            && if Arc::weak_count(&inst) == 0 {
                // SAFETY: as above.
                unsafe { &*inst.class.as_ptr() }.instances_need_finalize()
            } else {
                inst.class
                    .try_borrow()
                    .is_ok_and(|cls| cls.instances_need_finalize())
            }
            // An asyncio future with nothing to log needs no `__del__`, nor
            // does a closed socket, a poll object or a database cursor
            // (its registration dropped here).
            && !crate::stdlib::asyncio_mod::finalizer_is_noop(&inst)
            && !crate::stdlib::socket_mod::finalizer_is_noop(&inst)
            && !crate::stdlib::sqlite3_native::cursor_released(&inst)
            && !poll_released(&inst);
        if owes {
            try_push_pending_finalizer(Object::Instance(Rc::from_arc(inst)));
        } else if Arc::weak_count(&inst) == 0
            // (One whose native payload holds values, a named tuple's, never
            // pools.)
            && inst.native.get().is_none_or(Object::is_gc_atomic)
            && (inst.dies_by_plain_drop() || inst.dies_young_and_plainly())
        {
            // Back to the pool, as `Interpreter::release` sends one (see
            // `PyInstance::try_recycle`), for the next instance's allocation.
            if let Err(inst) = PyInstance::recycle(Rc::from_arc(inst)) {
                crate::rc::drop_arc(Rc::into_arc(inst));
            }
        } else {
            crate::rc::drop_arc(inst);
        }
    } else if t == TypeId::of::<PyGenerator>() {
        // SAFETY: as above, for `PyGenerator`.
        let g = unsafe { Arc::from_raw(Arc::into_raw(arc).cast::<PyGenerator>()) };
        let owes_for = |state: &GeneratorState| match state {
            GeneratorState::Suspended(_) => true,
            GeneratorState::Created(_) => g.kind == CoroutineKind::Coroutine,
            GeneratorState::Finished | GeneratorState::Running | GeneratorState::Delegating(_) => {
                false
            }
        };
        // SAFETY: a read that runs no code (`peek_mut` rejects a live
        // borrow or shared cells, which take the borrow).
        let owes = !g.finalize_ran.get()
            && match unsafe { g.state().peek_mut() } {
                Some(state) => owes_for(state),
                None => g.state().try_borrow().is_ok_and(|state| owes_for(&state)),
            };
        // A plain generator suspended outside any handler of its own
        // (CPython's `gen_close` shortcut) just finishes, here: nothing
        // could observe the `GeneratorExit` its finalizer would throw.
        let closed = owes
            && g.kind == CoroutineKind::Generator
            && crate::Interpreter::gen_close_quiet_detached(&g).is_some_and(|frame| {
                // (As an exhausted generator's: `any(...)` and a `for` that
                // breaks leave one of these per generator.)
                crate::Interpreter::retire_detached_frame(frame);
                true
            });
        if closed {
            let g = Rc::from_arc(g);
            crate::Interpreter::release_finished_gen(&g);
            // (As a plain handle: this is the release being finalized.)
            if let Err(g) = crate::object::recycle_generator(Rc::into_arc(g)) {
                crate::rc::drop_arc(g);
            }
        } else if owes {
            let kind = g.kind;
            let g = Rc::from_arc(g);
            try_push_pending_finalizer(match kind {
                CoroutineKind::Generator => Object::Generator(g),
                CoroutineKind::Coroutine => Object::Coroutine(g),
                CoroutineKind::AsyncGenerator => Object::AsyncGenerator(g),
            });
        } else if let Err(g) = crate::object::recycle_generator(g) {
            crate::rc::drop_arc(g);
        }
    } else {
        crate::rc::drop_arc(arc);
    }
}

/// Drain the pending-finalizer queue. The eval loop calls this
/// at every eval-breaker tick that has the GC flag set.
pub fn drain_pending_finalizers() -> Vec<Object> {
    let taken = PENDING_FINALIZERS.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    if !taken.is_empty() {
        PENDING_FINALIZER_COUNT.fetch_sub(taken.len(), std::sync::atomic::Ordering::Release);
    }
    lower_finalizer_gate();
    taken
}

/// After a drain: lower the gate unless some thread's queue holds parked
/// work. (A producer counts its request before it raises the gate, so one
/// that comes as this lowers it finds it raised again; and while another
/// thread's work is parked, the gate stays up, for that thread to see at its
/// next instruction.)
fn lower_finalizer_gate() {
    use std::sync::atomic::Ordering::SeqCst;
    if PENDING_FINALIZER_COUNT.load(SeqCst) == 0 {
        crate::hot_gates::clear(crate::hot_gates::PENDING_FINALIZERS);
        if PENDING_FINALIZER_COUNT.load(SeqCst) > 0 {
            crate::hot_gates::set(crate::hot_gates::PENDING_FINALIZERS);
        }
    }
}

/// Whether any `__del__` requests are parked on this thread's queue —
/// the eval loop's between-bytecodes gate for running them promptly.
/// One relaxed atomic load in the (overwhelmingly common) empty case;
/// the thread-local queue is consulted only when *some* thread has
/// parked work. Teardown-safe.
pub fn has_pending_finalizers() -> bool {
    if PENDING_FINALIZER_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return false;
    }
    PENDING_FINALIZERS
        .try_with(|cell| cell.try_borrow().map(|q| !q.is_empty()).unwrap_or(false))
        .unwrap_or(false)
}

/// Queue a weakref callback `(callback, weakref_obj)` for invocation at
/// the next safe point. Teardown-safe (callable from sweep paths).
pub fn push_pending_weakref_callback(callback: Object, weakref_obj: Object) {
    let pushed = PENDING_WEAKREF_CALLBACKS
        .try_with(|cell| {
            cell.try_borrow_mut()
                .map(|mut queue| queue.push((callback, weakref_obj)))
                .is_ok()
        })
        .unwrap_or(false);
    if pushed {
        PENDING_FINALIZER_COUNT.fetch_add(1, std::sync::atomic::Ordering::Release);
        crate::hot_gates::set(crate::hot_gates::PENDING_FINALIZERS);
        crate::gc_trace::mark_maybe_dead();
    }
}

/// Is anything parked in this thread's weakref-callback queue? Cheap
/// (one TLS borrow, no drain) so the reaper's per-node finalizer drain
/// can skip publishing the interpreter pointer when there is nothing to
/// run. Teardown-safe: reports `false` once TLS is gone.
pub fn has_pending_weakref_callbacks() -> bool {
    // (The count covers this queue too: none pending anywhere answers
    // without the TLS borrow.)
    if PENDING_FINALIZER_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return false;
    }
    PENDING_WEAKREF_CALLBACKS
        .try_with(|cell| cell.try_borrow().map(|q| !q.is_empty()).unwrap_or(false))
        .unwrap_or(false)
}

/// Drain the pending weakref-callback queue. The hot gate is lowered as
/// [`drain_pending_finalizers`] lowers it (clear, drain, recheck): that
/// drain, which runs first, re-raises the gate for the callbacks still
/// parked here, and a gate left raised while they run would send every
/// call they make down the slow paths.
pub fn drain_pending_weakref_callbacks() -> Vec<(Object, Object)> {
    let taken = PENDING_WEAKREF_CALLBACKS.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    if !taken.is_empty() {
        PENDING_FINALIZER_COUNT.fetch_sub(taken.len(), std::sync::atomic::Ordering::Release);
    }
    lower_finalizer_gate();
    taken
}

/// Build a singleton instance of the given built-in registry type.
/// The instance carries an empty dict — the canonical repr text
/// ("Ellipsis" / "NotImplemented") is supplied by `Object::repr`'s
/// type-keyed special case rather than a `__repr__` dict entry, so the
/// singleton's `dir()` stays identical to `object()`'s (test_descr
/// test_dir: `dir(Ellipsis) == dir(object())`).
fn make_singleton(cls: Rc<TypeObject>) -> Object {
    Object::Instance(Rc::new(PyInstance::new(cls)))
}

/// Return the unique `NotImplemented` instance, allocating it on
/// first access. Subsequent calls hand back the same `Rc`-shared
/// object so `x is NotImplemented` works. Its class is the registry's
/// `NotImplementedType` (an `object` subclass), so `type(NotImplemented)`
/// and the MRO match CPython.
pub fn not_implemented() -> Object {
    not_implemented_ref().clone()
}

/// [`not_implemented`] by reference. The singleton is process-wide, built
/// on the first thread to ask, whose type registry supplies its class.
fn not_implemented_ref() -> &'static Object {
    static SLOT: OnceLock<Object> = OnceLock::new();
    SLOT.get_or_init(|| {
        let cls = crate::builtin_types::builtin_types()
            .not_implemented_type_
            .clone();
        make_singleton(cls)
    })
}

/// Same idea for `Ellipsis` (the value of `...`); its class is the
/// registry's `ellipsis` type.
pub fn ellipsis() -> Object {
    ellipsis_ref().clone()
}

/// [`ellipsis`] by reference (see [`not_implemented_ref`]).
fn ellipsis_ref() -> &'static Object {
    static SLOT: OnceLock<Object> = OnceLock::new();
    SLOT.get_or_init(|| {
        let cls = crate::builtin_types::builtin_types().ellipsis_.clone();
        make_singleton(cls)
    })
}

/// Whether `obj` is the process-wide singleton `single`, or another
/// instance of its type or of this thread's registry type `cls` (a thread
/// with its own registry, or a C-API proxy, sees the same singleton).
fn is_singleton_of(obj: &Object, single: &Object, cls: &Rc<TypeObject>) -> bool {
    let (Object::Instance(inst), Object::Instance(one)) = (obj, single) else {
        return false;
    };
    if Rc::ptr_eq(inst, one) {
        return true;
    }
    let ty = inst.cls();
    Rc::ptr_eq(&ty, cls) || Rc::ptr_eq(&ty, &one.cls())
}

/// `True` if `obj` is the canonical `Ellipsis` singleton — an instance of
/// the registry `ellipsis` type. Keyed on the type identity (there is only
/// ever one instance of it), mirroring `Object::repr`'s detection. The
/// C-API bridge uses this to hand stock extensions the static
/// `_Py_EllipsisObject` so code that tests `x == Py_Ellipsis` by pointer
/// (numpy's `prepare_index`) takes the right branch rather than rejecting a
/// freshly-boxed proxy with "only integers, slices … are valid indices".
pub fn is_ellipsis(obj: &Object) -> bool {
    matches!(obj, Object::Instance(_))
        && is_singleton_of(
            obj,
            ellipsis_ref(),
            &crate::builtin_types::builtin_types().ellipsis_,
        )
}

/// `True` if `obj` is the canonical `NotImplemented` singleton. The C-API
/// bridge maps it to the static `_Py_NotImplementedStruct` so extensions
/// that compare against `Py_NotImplemented` by pointer behave correctly.
pub fn is_not_implemented(obj: &Object) -> bool {
    matches!(obj, Object::Instance(_))
        && is_singleton_of(
            obj,
            not_implemented_ref(),
            &crate::builtin_types::builtin_types().not_implemented_type_,
        )
}

/// CPython's `help`/`copyright`/`license`/`credits` builtins are
/// `_Printer` instances: `repr(copyright)` returns the body, but
/// `copyright()` also prints it. We model them as
/// `builtin_function_or_method` callables that print + return None.
pub fn interactive_printer(name: &'static str, body: &'static str) -> Object {
    use crate::object::BuiltinFn;
    let body_for_repr = body.to_owned();
    let body_for_call = body.to_owned();
    let f = BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(move |_args: &[Object]| {
            // We can't reach the interpreter's stdout from a static
            // builtin; route through Rust's stdout for the
            // interactive case. Tests/REPL go through `print`, which
            // uses the configured sink.
            let _ = flush_host_stdout();
            println!("{}", body_for_call);
            Ok(Object::None)
        }),
        call_kw: None,
    };
    let printer = Object::Builtin(Rc::new(f));
    // Store the message as a side-channel for the VM to surface via
    // repr if it ever cares; for now repr falls back to the
    // builtin's default "<built-in function ...>".
    let _ = body_for_repr;
    printer
}

// ---------------------------------------------------------------------------
// RFC 0025 — process-global interpreter seed.
//
// Each call to `Interpreter::default()` updates the seed; worker
// threads spawned via `_thread.start_new_thread` use the seed to
// build their own per-thread interpreter that shares the heap with
// the parent. Without this hook, workers would have to reconstruct
// the entire `sys.modules` table from scratch, which would break
// `from threading import _active`-style cross-thread visibility.
// ---------------------------------------------------------------------------

static INTERPRETER_SEED: OnceLock<Mutex<Option<crate::Interpreter>>> = OnceLock::new();
static WORKER_THREAD_ID: OnceLock<Mutex<std::collections::HashMap<u64, u64>>> = OnceLock::new();

/// Advanced by every change to the worker map: a thread's cached
/// [`current_worker_thread_id`] answer is good while the generation it
/// was computed at is current.
static WORKER_MAP_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

thread_local! {
    /// `(generation, id)`: this thread's last [`current_worker_thread_id`].
    static WORKER_ID_CACHE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
}
/// The seed thread's built-in type registry. Workers adopt it (see
/// [`snapshot_interpreter`]) so `type`/`object`/… compare pointer-equal
/// across threads — class statements check metaclasses by identity.
static SEED_BUILTIN_TYPES: OnceLock<
    Mutex<Option<crate::sync::Rc<crate::builtin_types::BuiltinTypes>>>,
> = OnceLock::new();

fn seed_slot() -> &'static Mutex<Option<crate::Interpreter>> {
    INTERPRETER_SEED.get_or_init(|| Mutex::new(None))
}

fn seed_types_slot() -> &'static Mutex<Option<crate::sync::Rc<crate::builtin_types::BuiltinTypes>>>
{
    SEED_BUILTIN_TYPES.get_or_init(|| Mutex::new(None))
}

fn worker_map() -> &'static Mutex<std::collections::HashMap<u64, u64>> {
    WORKER_THREAD_ID.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// Stash the parent's [`crate::Interpreter`] so future
/// `start_new_thread` calls can fork from it. Called once by
/// `Interpreter::default()`. Idempotent for repeat calls (the most
/// recent interpreter wins).
pub fn publish_interpreter_seed(interp: &crate::Interpreter) {
    let mut slot = seed_slot().lock();
    *slot = Some(interp.fork_for_thread());
    drop(slot);
    *seed_types_slot().lock() = Some(crate::builtin_types::builtin_types_rc());
}

/// Run `f` (typically a `Interpreter::new()` for a *sub*-interpreter)
/// without letting it replace the published seed. `Interpreter::default`
/// unconditionally publishes itself as the seed, so without this a
/// sub-interpreter would (a) become the fork source for the main
/// interpreter's later `start_new_thread` fallback and (b) stay alive
/// in the slot after `interpreters.destroy()` — every closed
/// sub-interpreter's builtins dict, `_frozen_importlib`, and module
/// graph would be pinned by the seed copy (~120 tracked objects per
/// interpreter, growing `gc.collect()` linearly across
/// `InterpreterPoolExecutor` runs).
pub fn with_seed_preserved<T>(f: impl FnOnce() -> T) -> T {
    let saved = seed_slot().lock().take();
    let saved_types = seed_types_slot().lock().take();
    let out = f();
    if saved.is_some() {
        *seed_slot().lock() = saved;
    }
    if saved_types.is_some() {
        *seed_types_slot().lock() = saved_types;
    }
    out
}

/// Hand out a fresh worker [`crate::Interpreter`] cloned from the
/// last-published seed. Returns `None` if no seed has been published
/// yet (callers fall back to `Interpreter::new()`).
///
/// Also installs the seed's built-in type registry on the calling
/// thread (no-op if this thread already built one) — class statements
/// executed by the worker must see the same `TypeObject`s as the seed.
pub fn snapshot_interpreter() -> Option<crate::Interpreter> {
    install_seed_builtin_types();
    let slot = seed_slot().lock();
    slot.as_ref().map(|i| i.fork_for_thread())
}

/// Install the seed's built-in type registry on the calling thread
/// (no-op if this thread already built one) without forking the seed —
/// for workers that fork the *spawning thread's* interpreter instead.
pub fn install_seed_builtin_types() {
    if let Some(bt) = seed_types_slot().lock().clone() {
        crate::builtin_types::install_shared(bt);
    }
}

/// Install the synthetic thread id (`_thread.get_ident()` value) for
/// the currently-running OS thread. Called by `start_new_thread`'s
/// worker body so `get_ident()` from inside the worker returns the
/// id `threading.Thread.ident` reports, not the raw OS thread id.
pub fn install_worker_thread_id(id: u64) {
    let native = crate::gil::current_native_thread_id();
    worker_map().lock().insert(native, id);
    WORKER_MAP_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Clear the worker thread id on exit. Called by the worker body
/// right before the OS thread terminates.
pub fn clear_worker_thread_id() {
    let native = crate::gil::current_native_thread_id();
    worker_map().lock().remove(&native);
    WORKER_MAP_GEN.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Drop every Python object held in this thread's TLS *now*, while the
/// caller still holds the GIL. A worker thread's TLS destructors run after
/// the GIL guard is gone; the `Rc` decrements they perform race a peer
/// thread's in-flight GC mark phase (which seeds reachability from
/// `Rc::strong_count` snapshots) and can make the peer's live objects look
/// like garbage. Called from the worker teardown in `thread_real.rs`.
pub fn clear_thread_python_tls() {
    // The process-global fast-gate counts mirror the *sum* of every
    // thread's queue lengths; entries discarded here must come off the
    // counts too, or the eval loop's per-instruction gates stay
    // permanently "hot" and every thread pays the slow thread-local
    // probe forever (the counts never reach zero again).
    let dropped_finalizers =
        PENDING_FINALIZERS.try_with(|cell| std::mem::take(&mut *cell.borrow_mut()).len());
    if let Ok(n) = dropped_finalizers {
        if n > 0 {
            PENDING_FINALIZER_COUNT.fetch_sub(n, std::sync::atomic::Ordering::Release);
        }
    }
    let dropped_callbacks =
        PENDING_WEAKREF_CALLBACKS.try_with(|cell| std::mem::take(&mut *cell.borrow_mut()).len());
    if let Ok(n) = dropped_callbacks {
        if n > 0 {
            PENDING_FINALIZER_COUNT.fetch_sub(n, std::sync::atomic::Ordering::Release);
        }
    }
    let _ = CURRENT_THREAD_HANDLES.try_with(|cell| cell.borrow_mut().clear());
    let _ = TOP_FRAME_STACK.try_with(|top| top.set(std::ptr::null()));
    let dropped_cext =
        PENDING_CEXT_DROPS.try_with(|cell| std::mem::take(&mut *cell.borrow_mut()).len());
    if let Ok(n) = dropped_cext {
        let n = n.saturating_sub(take_held_drops());
        if n > 0 {
            PENDING_CEXT_COUNT.fetch_sub(n, std::sync::atomic::Ordering::Release);
        }
    }
    let _ = PENDING_CEXT_FLAG.try_with(|c| c.set(false));
    // (Messages only; a thread that goes on to run another Python thread
    // mustn't report them there.)
    let _ = PENDING_RESOURCE_WARNINGS.try_with(|cell| cell.borrow_mut().clear());
    crate::builtin_types::clear_thread_type_registry();
    crate::stdlib::local_native::forget_thread();
    // The thread's entry in the traceback dumper's registry (its frame
    // and exception stacks) and its interned names: objects, released
    // here, where the caller still holds the GIL, not by the thread's
    // destructors after it has given the GIL back.
    let _ = FAULTHANDLER_REG.try_with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            slot.take();
        }
    });
    crate::stdlib::sys::forget_thread_interns();
    crate::free_loop::forget();
}

/// Look up the worker thread id for the currently-running OS thread,
/// falling back to the raw OS thread id if no override is set
/// (i.e. we're on the main thread).
pub fn current_worker_thread_id() -> u64 {
    // `_thread.get_ident()` and `decimal`'s context lookup run this per
    // call: a thread's answer changes only with the map, so it is cached
    // per thread until the map's generation moves.
    let generation = WORKER_MAP_GEN.load(std::sync::atomic::Ordering::Acquire);
    if let Ok((g, id)) = WORKER_ID_CACHE.try_with(std::cell::Cell::get) {
        if g == generation {
            return id;
        }
    }
    let native = crate::gil::current_native_thread_id();
    let id = worker_map().lock().get(&native).copied().unwrap_or(native);
    let _ = WORKER_ID_CACHE.try_with(|c| c.set((generation, id)));
    id
}

/// `True` when the calling OS thread was spawned by WeavePy's own thread
/// machinery (`_thread.start_new_thread`). Foreign threads — the process
/// main thread, or a host-application thread embedding its *own*
/// interpreter (e.g. `cargo test` running several `run_source` calls in
/// parallel) — are not workers of the finalizing interpreter and must not
/// be killed by the daemon-thread shutdown check in the dispatch loop.
pub fn current_thread_is_spawned_worker() -> bool {
    let native = crate::gil::current_native_thread_id();
    worker_map().lock().contains_key(&native)
}

/// `True` when `id` is the public ident (`threading.get_ident()`
/// value) of a currently-live thread: the caller itself, a live
/// worker, or the main interpreter thread. Backs
/// `PyThreadState_SetAsyncExc`'s "number of thread states modified"
/// return (0 for a nonsense id).
pub fn thread_ident_is_live(id: u64) -> bool {
    if id == current_worker_thread_id() {
        return true;
    }
    if worker_map().lock().values().any(|v| *v == id) {
        return true;
    }
    id == crate::gil::main_thread_id()
}

// ---------------------------------------------------------------------------
// RFC 0025 — per-thread interpreter routing.
//
// The frozen `sys` module captures one set of [`Rc`] handles into the
// **main** interpreter's frame stack, exception stack, and hooks at
// process start. Worker threads spawned via
// `_thread.start_new_thread` get their own forked interpreter with
// independent `frame_stack` and `exc_info_stack`. Left alone, that
// means `sys.exc_info()` called from a worker would read the *parent*
// thread's exception, not the worker's — observable as bogus
// `AttributeError`s leaking into `threading.excepthook`.
//
// `CURRENT_THREAD_HANDLES` plugs that hole: every entry to user
// Python code (`Interpreter::call_object`, the worker bootstrap)
// installs the active interpreter's per-thread handles into this
// thread-local. The `sys` builtins read through it, so they always
// see the *current* thread's state regardless of which interpreter
// originally registered the closure.
// ---------------------------------------------------------------------------

/// Snapshot of per-thread interpreter handles. All fields are
/// [`crate::sync::Rc`] (i.e. `Arc`) so cloning into / out of the
/// thread-local is cheap and the values can outlive the interpreter
/// frame that registered them (e.g. when a builtin re-enters the VM).
#[derive(Clone, Debug)]
pub struct ThreadHandles {
    pub frame_stack: crate::object::FrameStack,
    pub exc_info_stack: Rc<RefCell<Vec<Object>>>,
    pub excepthook: Rc<RefCell<Object>>,
    pub unraisable_hook: Rc<RefCell<Object>>,
}

thread_local! {
    /// Stack of handles. We use a stack (not a single `Option`)
    /// so re-entrant calls — e.g. a C-extension that runs Python
    /// which runs another C-extension — restore the right
    /// frame/exception state on unwind.
    static CURRENT_THREAD_HANDLES: RefCell<Vec<ThreadHandles>> =
        const { RefCell::new(Vec::new()) };
    /// Where the frame stack of the handles on top is, or null: what every
    /// callback from C asks (see [`thread_handles_are`]).
    static TOP_FRAME_STACK: std::cell::Cell<*const ()> =
        const { std::cell::Cell::new(std::ptr::null()) };

    /// RFC 0057 WS6: one-shot registration of this OS thread's frame
    /// stack with `faulthandler`'s cross-thread registry (the analogue of
    /// CPython's per-interpreter tstate list, which
    /// `_Py_DumpTracebackThreads` walks). The guard's `Drop` at thread
    /// exit removes the entry.
    static FAULTHANDLER_REG: std::cell::RefCell<Option<FaulthandlerThreadGuard>> =
        const { std::cell::RefCell::new(None) };
}

struct FaulthandlerThreadGuard {
    ident: u64,
}

impl Drop for FaulthandlerThreadGuard {
    fn drop(&mut self) {
        crate::stdlib::faulthandler_mod::note_thread_exit(self.ident);
    }
}

/// Push `handles` as the active per-thread state. Returns a guard
/// that pops on drop, so callers can use the standard
/// "scope-guard" idiom:
///
/// ```ignore
/// let _g = vm_singletons::activate_thread_handles(handles);
/// run_user_code();
/// // guard drops here, restoring the prior state.
/// ```
pub fn activate_thread_handles(handles: ThreadHandles) -> ThreadHandlesGuard {
    // First activation on this OS thread: publish its frame stack to the
    // faulthandler registry (workers install their synthetic ident before
    // their first activation, so `current_worker_thread_id` matches
    // `threading.get_ident()`).
    let _ = FAULTHANDLER_REG.try_with(|slot| {
        if slot.borrow().is_none() {
            let ident = current_worker_thread_id();
            crate::stdlib::faulthandler_mod::note_thread_start(
                ident,
                handles.frame_stack.clone(),
                handles.exc_info_stack.clone(),
            );
            *slot.borrow_mut() = Some(FaulthandlerThreadGuard { ident });
        }
    });
    CURRENT_THREAD_HANDLES.with(|cell| {
        let mut all = cell.borrow_mut();
        all.push(handles);
        note_top(&all);
    });
    ThreadHandlesGuard { pushed: true }
}

/// Whether the handles on top of this thread's stack are exactly these
/// (every one the same shared cell): activating them again would push a
/// copy of the top, so [`ThreadHandlesGuard::unpushed`] stands in.
pub(crate) fn thread_handles_top_is(
    frame_stack: &crate::object::FrameStack,
    exc_info_stack: &Rc<RefCell<Vec<Object>>>,
    excepthook: &Rc<RefCell<Object>>,
    unraisable_hook: &Rc<RefCell<Object>>,
) -> bool {
    CURRENT_THREAD_HANDLES
        .try_with(|cell| {
            cell.try_borrow().is_ok_and(|v| {
                v.last().is_some_and(|h| {
                    Rc::ptr_eq(&h.frame_stack, frame_stack)
                        && Rc::ptr_eq(&h.exc_info_stack, exc_info_stack)
                        && Rc::ptr_eq(&h.excepthook, excepthook)
                        && Rc::ptr_eq(&h.unraisable_hook, unraisable_hook)
                })
            })
        })
        .unwrap_or(false)
}

/// Whether the handles on top of this thread's stack are the ones whose
/// frame stack is `frame_stack`: its interpreter activated them already
/// (an embedder entry's re-activation would only push the same again).
#[inline]
pub(crate) fn thread_handles_are(frame_stack: &crate::object::FrameStack) -> bool {
    TOP_FRAME_STACK
        .try_with(|top| std::ptr::eq(top.get(), Rc::as_ptr(frame_stack).cast()))
        .unwrap_or(false)
}

/// Keep [`TOP_FRAME_STACK`] at the top of `all`, this thread's handles.
fn note_top(all: &[ThreadHandles]) {
    let top = all
        .last()
        .map_or(std::ptr::null(), |h| Rc::as_ptr(&h.frame_stack).cast());
    let _ = TOP_FRAME_STACK.try_with(|cell| cell.set(top));
}

/// Read-only view of the current thread's handles. Returns `None`
/// if no interpreter has activated yet on this thread (e.g. the C
/// shim is being called before `Py_Initialize`). The `sys` module
/// builtins call this on every invocation, so cloning [`Rc`]s here
/// is the price of admission for cross-thread correctness.
pub fn current_thread_handles() -> Option<ThreadHandles> {
    CURRENT_THREAD_HANDLES.with(|cell| cell.borrow().last().cloned())
}

/// The current thread's frame stack alone (see [`current_thread_handles`],
/// whose other handles `sys._getframe` and its kin never read).
pub fn current_frame_stack() -> Option<crate::object::FrameStack> {
    CURRENT_THREAD_HANDLES.with(|cell| cell.borrow().last().map(|h| h.frame_stack.clone()))
}

/// RFC 0066 WS4 — swap the *entire* handles stack, returning the old
/// one. Greenlet switches use this: handle guards live on whichever
/// native stack pushed them, so once greenlets multiplex several
/// native stacks over one OS thread, the single thread-local LIFO
/// would interleave pushes from different stacks and pop the wrong
/// entries. Swapping the vector at every switch keeps each greenlet's
/// pushes/pops perfectly nested on its own stack.
pub fn swap_thread_handles_stack(new: Vec<ThreadHandles>) -> Vec<ThreadHandles> {
    CURRENT_THREAD_HANDLES.with(|cell| {
        note_top(&new);
        std::mem::replace(&mut *cell.borrow_mut(), new)
    })
}

/// Scope guard returned by [`activate_thread_handles`]. Pops the
/// most-recently-pushed handles on drop.
#[derive(Debug)]
pub struct ThreadHandlesGuard {
    /// Whether this guard pushed (see [`thread_handles_top_is`]).
    pushed: bool,
}

impl ThreadHandlesGuard {
    /// A guard for handles already on top: it pushed nothing, so it pops
    /// nothing.
    pub(crate) fn unpushed() -> Self {
        Self { pushed: false }
    }
}

impl Drop for ThreadHandlesGuard {
    fn drop(&mut self) {
        if !self.pushed {
            return;
        }
        CURRENT_THREAD_HANDLES.with(|cell| {
            let mut all = cell.borrow_mut();
            let gone = all.pop();
            note_top(&all);
            drop(all);
            drop(gone);
        });
    }
}

thread_local! {
    /// Stack of `*mut Interpreter` pointers, one per active
    /// VM-entry call (`call_object`, `iter_object`, …). The C-API
    /// reads the top of this stack to find a live VM when an
    /// extension function calls back into the runtime
    /// (`PyObject_CallObject(cls, ...)`, `PyObject_GetBuffer(...)`,
    /// etc.).
    ///
    /// Stored as a raw pointer because the VM owns the storage —
    /// the guard pops on drop so the pointer never outlives the
    /// owning `&mut Interpreter` borrow.
    static CURRENT_INTERPRETER_PTR: RefCell<InterpStack> =
        const { RefCell::new(InterpStack(Vec::new())) };
    /// The top of [`CURRENT_INTERPRETER_PTR`] (null when it is empty), so a
    /// lookup is one thread-local load: a constant-initialized cell with no
    /// destructor, readable through thread teardown.
    static CURRENT_INTERPRETER_TOP: std::cell::Cell<*mut crate::Interpreter> =
        const { std::cell::Cell::new(std::ptr::null_mut()) };
}

/// The published interpreters (see [`CURRENT_INTERPRETER_PTR`]); its
/// destruction with the thread clears the top's mirror, so a lookup past
/// it finds none.
struct InterpStack(Vec<*mut crate::Interpreter>);

impl Drop for InterpStack {
    fn drop(&mut self) {
        let _ = CURRENT_INTERPRETER_TOP.try_with(|t| t.set(std::ptr::null_mut()));
    }
}

/// RAII guard that pushes `interp` onto [`CURRENT_INTERPRETER_PTR`]
/// for the lifetime of the guard. Used by VM entry points that
/// might run user code which re-enters the C-API.
#[derive(Debug)]
pub struct InterpreterGuard {
    /// Whether this guard pushed: publishing the interpreter already on
    /// top pushes nothing (lookups read the top, which stays the same), so
    /// its guard pops nothing either.
    pushed: bool,
}

impl Drop for InterpreterGuard {
    fn drop(&mut self) {
        if !self.pushed {
            return;
        }
        // `try_with`: guards can unwind during thread teardown after the
        // TLS slot is gone; the stack died with it, so popping is moot.
        let top = CURRENT_INTERPRETER_PTR
            .try_with(|cell| {
                let mut stack = cell.borrow_mut();
                let _ = stack.0.pop();
                stack.0.last().copied().unwrap_or(std::ptr::null_mut())
            })
            .unwrap_or(std::ptr::null_mut());
        let _ = CURRENT_INTERPRETER_TOP.try_with(|t| t.set(top));
    }
}

thread_local! {
    /// Deferred `ResourceWarning` messages produced by object destructors
    /// (`impl Drop for PyFile`, …). A destructor cannot synthesise a Python
    /// warning *in place*: an `Rc` can hit zero references mid-instruction,
    /// while a container the VM is iterating is still borrowed, so re-entering
    /// `warnings.warn` from `drop` panics with `BorrowMutError`. Instead the
    /// destructor enqueues the message and the eval loop drains it at the same
    /// between-bytecodes safe point it uses for prompt `__del__` finalization
    /// (and `gc.collect()` drains it after a collection), giving CPython's
    /// "unclosed file" warning the right timing without the reentrancy hazard.
    /// Each entry carries the message and, when known, the dying object's
    /// allocation address — the token `warnings.warn(..., source=)` and
    /// `tracemalloc.get_object_traceback` use to look up the allocation
    /// traceback after the object itself is gone.
    static PENDING_RESOURCE_WARNINGS: RefCell<Vec<(String, Option<usize>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Cheap "is the deferred-warning queue non-empty?" probe set whenever a
/// destructor enqueues. A relaxed atomic so the eval-loop safe point pays a
/// single load in the common (empty) case rather than a thread-local borrow.
static PENDING_RW_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Enqueue a deferred `ResourceWarning` message from a destructor. Drained by
/// [`crate::Interpreter::drain_pending_resource_warnings`] at the next safe
/// point. Enqueueing stays open during shutdown: CPython *does* report a
/// file leaked until `Py_FinalizeEx`'s module sweep (`<sys>:0:
/// ResourceWarning: unclosed file …`, `test_warnings.test_late_resource_warning`)
/// — the shutdown sequence drains the queue one last time after clearing
/// `__main__`, and anything enqueued later simply evaporates with the process.
pub fn push_pending_resource_warning(message: String) {
    PENDING_RESOURCE_WARNINGS.with(|cell| cell.borrow_mut().push((message, None)));
    PENDING_RW_FLAG.store(true, std::sync::atomic::Ordering::Release);
    crate::hot_gates::set(crate::hot_gates::RESOURCE_WARNINGS);
    crate::gc_trace::mark_maybe_dead();
}

/// As [`push_pending_resource_warning`], carrying the dying object's
/// allocation address as the warning's `source` token (CPython's
/// `PyErr_ResourceWarning(source, …)` passes the object itself; ours is
/// already mid-drop, so the address stands in for the tracemalloc lookup).
/// Pins the object's allocation frames first so a recycled address from
/// `linecache.getline` during warning formatting cannot overwrite them.
pub fn push_pending_resource_warning_with_source(message: String, source_key: usize) {
    crate::stdlib::tracemalloc_real::pin_object_traceback(source_key);
    PENDING_RESOURCE_WARNINGS.with(|cell| cell.borrow_mut().push((message, Some(source_key))));
    PENDING_RW_FLAG.store(true, std::sync::atomic::Ordering::Release);
    crate::hot_gates::set(crate::hot_gates::RESOURCE_WARNINGS);
    crate::gc_trace::mark_maybe_dead();
}

/// Cheap probe for the eval-loop safe point: are any deferred resource
/// warnings queued on this thread?
pub fn has_pending_resource_warnings() -> bool {
    PENDING_RW_FLAG.load(std::sync::atomic::Ordering::Acquire)
}

/// Drain and return all queued deferred resource-warning messages on this
/// thread, clearing the fast-path flag.
pub fn take_pending_resource_warnings() -> Vec<(String, Option<usize>)> {
    // Clear-drain-recheck (RFC 0059 WS2). The RW flag and queue are
    // per-thread; a producer on another thread re-raises the shared bit
    // itself, so no recheck-and-reset pass is needed here.
    crate::hot_gates::clear(crate::hot_gates::RESOURCE_WARNINGS);
    PENDING_RW_FLAG.store(false, std::sync::atomic::Ordering::Release);
    PENDING_RESOURCE_WARNINGS.with(|cell| std::mem::take(&mut *cell.borrow_mut()))
}

/// RFC 0068 WS3 — Python-level pending calls, CPython's
/// `Py_AddPendingCall` / `_PyEval_AddPendingCall` split, driven by the
/// `_testcapi._pending_threadfunc` / `_testinternalcapi.pending_threadfunc`
/// fixtures (test_capi.test_misc `TestPendingCalls`). Two process-global
/// queues mirroring CPython's: the *main-only* queue (capacity 32,
/// `Py_AddPendingCall`) whose callbacks run exclusively on the main
/// thread, and the *per-interpreter* queue (capacity 300,
/// `_PyEval_AddPendingCall`) drained by whichever thread reaches an
/// eval-breaker safe point first. `Object` is `Send + Sync` and every
/// producer/consumer runs under the GIL, so plain mutex-guarded vecs
/// suffice.
static PENDING_PY_CALLS_MAIN: Mutex<Vec<Object>> = Mutex::new(Vec::new());
static PENDING_PY_CALLS_ANY: Mutex<Vec<Object>> = Mutex::new(Vec::new());

/// CPython's `MAXPENDINGCALLS_MAIN` (pycore_ceval_state.h).
const MAX_PENDING_PY_CALLS_MAIN: usize = 32;
/// CPython's `MAXPENDINGCALLS` (per-interpreter queue).
const MAX_PENDING_PY_CALLS_ANY: usize = 300;

/// CPython's `pending->busy` re-entrancy latch: while a thread is
/// running pending calls, no safe point (on any thread, including safe
/// points reached *inside* a running callback) starts another drain —
/// otherwise a callback that re-queues itself (`ensure_added=True` on
/// the wrong thread, test_misc `PendingTask`) nests drains until
/// RecursionError.
static PENDING_PY_CALLS_BUSY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Claim the pending-call drain latch. Returns `false` when another
/// drain is already running (the caller must skip).
pub fn begin_pending_py_calls() -> bool {
    PENDING_PY_CALLS_BUSY
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        )
        .is_ok()
}

/// Release the drain latch and re-arm the hot gate if work remains.
pub fn end_pending_py_calls() {
    PENDING_PY_CALLS_BUSY.store(false, std::sync::atomic::Ordering::Release);
    if !PENDING_PY_CALLS_ANY.lock().is_empty() || !PENDING_PY_CALLS_MAIN.lock().is_empty() {
        crate::hot_gates::set(crate::hot_gates::PENDING_PYCALLS);
    }
}

/// Queue `callback` (a zero-argument Python callable) to run at the next
/// eval-breaker safe point. `main_only` selects CPython's main-thread
/// queue (capacity 32) over the per-interpreter one (capacity 300).
/// Returns `false` when the queue is full and `force` is not set
/// (CPython's `ensure_added=True` retries until the add succeeds; we
/// model that as an over-capacity push, which never deadlocks).
pub fn push_pending_py_call(callback: Object, main_only: bool, force: bool) -> bool {
    let (queue, cap) = if main_only {
        (&PENDING_PY_CALLS_MAIN, MAX_PENDING_PY_CALLS_MAIN)
    } else {
        (&PENDING_PY_CALLS_ANY, MAX_PENDING_PY_CALLS_ANY)
    };
    {
        let mut q = queue.lock();
        if !force && q.len() >= cap {
            return false;
        }
        q.push(callback);
    }
    crate::hot_gates::set(crate::hot_gates::PENDING_PYCALLS);
    true
}

/// Cheap probe for the eval-loop safe point: is any Python-level
/// pending call queued that *this* thread may run?
pub fn has_pending_py_calls(is_main_thread: bool) -> bool {
    !PENDING_PY_CALLS_ANY.lock().is_empty()
        || (is_main_thread && !PENDING_PY_CALLS_MAIN.lock().is_empty())
}

/// Drain every pending Python call this thread may run: the shared
/// per-interpreter queue always, plus the main-only queue when called
/// from the main thread. Clear-drain-recheck on the hot-gate bit —
/// main-only work left behind by a worker keeps the gate hot so the
/// main thread's next safe point picks it up.
pub fn take_pending_py_calls(is_main_thread: bool) -> Vec<Object> {
    crate::hot_gates::clear(crate::hot_gates::PENDING_PYCALLS);
    let mut out = std::mem::take(&mut *PENDING_PY_CALLS_ANY.lock());
    if is_main_thread {
        out.append(&mut PENDING_PY_CALLS_MAIN.lock());
    }
    if !PENDING_PY_CALLS_ANY.lock().is_empty() || !PENDING_PY_CALLS_MAIN.lock().is_empty() {
        crate::hot_gates::set(crate::hot_gates::PENDING_PYCALLS);
    }
    out
}

thread_local! {
    /// Depth of live VM→C-extension transitions on this thread's stack
    /// (RFC 0047, wave 5). Bumped by `weavepy-capi`'s single bridged-call
    /// choke point (`interp::ensure_active`) for the duration of every C
    /// slot / `PyCFunction` / descriptor invocation, including the
    /// bytecode a C extension re-enters through `PyObject_Call`.
    ///
    /// The prompt reaper consults this to decide whether it may *reclaim*
    /// a refcount-dead subgraph containing C-escaped instances: while any
    /// extension frame is live (`depth > 0`), C code may hold a borrowed
    /// (uncounted) body pointer across its re-entrant call into the VM, so
    /// freeing the body would be a use-after-free; at `depth == 0` the VM
    /// is executing plain bytecode with no extension frame below it, no
    /// borrow can be in flight, and reclaiming is exactly as safe as
    /// CPython's own refcount-driven `tp_dealloc` at the same point.
    ///
    /// The low half is the depth. The high half counts the objects that
    /// were parked at `depth > 0` and that the interpreter's loop hasn't been
    /// told of: to raise the gate for one would keep every loop beneath that
    /// call, the Python functions that C calls, on its slow path to no end.
    /// They go when C next calls Python or makes an object
    /// (`Interpreter::release_held_drops`), or else when the outermost call
    /// ends: a compiled program can be one call from start to end.
    static CEXT_CALL_DEPTH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// Objects whose last C-side reference was dropped *inside* an
    /// extension call (RFC 0047, wave 5). CPython would run their
    /// `tp_dealloc` chain at that instant — clearing weakrefs of
    /// anything that died with them — but WeavePy's prompt reaper only
    /// fires from eval-loop sites, and a C-internal drop (a Cython
    /// `self.blocks = new` setter decref'ing the old tuple of `Block`s)
    /// leaves the dead objects pinned by their GC handles with their
    /// weakrefs still live. The capi boundary parks the dropped payload
    /// here instead; the eval loop reaps it at the next
    /// between-bytecodes safe point — before any subsequent Python-level
    /// weakref read can observe the stale referent.
    static PENDING_CEXT_DROPS: crate::gil::ReleaseUnderGil<RefCell<Vec<Object>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(Vec::new())) };
    /// Cheap "is this thread's C-drop queue non-empty?" probe for the
    /// eval-loop safe point. Thread-local (unlike `PENDING_RW_FLAG`)
    /// because the queues are: a global flag cleared by whichever thread
    /// drains first would strand another thread's queued objects with
    /// their weakrefs never cleared.
    static PENDING_CEXT_FLAG: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Park an object dropped by C extension code for a prompt-reap pass at
/// the next eval-loop safe point. Only object kinds that can carry (or
/// anchor) finalizers/weakrefs/tracked children are queued; scalars and
/// other leaves drop inline as before. Teardown-safe: silently drops the
/// request when thread-local storage is gone.
pub fn queue_cext_dropped(obj: &Object) {
    if !matches!(
        obj,
        Object::Instance(_)
            | Object::List(_)
            | Object::Tuple(_)
            | Object::Dict(_)
            | Object::Set(_)
            | Object::FrozenSet(_)
            | Object::Generator(_)
            | Object::Coroutine(_)
            | Object::AsyncGenerator(_)
    ) || held_elsewhere(obj)
        || drop_shows_nothing(obj)
    {
        return;
    }
    queue_parked_drop(obj);
}

/// Whether `obj`, a container, goes on living without the reference that is
/// about to go. (Not looked at in the free-threaded lane.)
#[inline]
fn held_elsewhere(obj: &Object) -> bool {
    !crate::gil::free_threading_enabled()
        && match obj {
            Object::List(rc) => Rc::strong_count(rc) > 1,
            Object::Dict(rc) => Rc::strong_count(rc) > 1,
            Object::Set(rc) => Rc::strong_count(rc) > 1,
            Object::FrozenSet(rc) => Rc::strong_count(rc) > 1,
            Object::Tuple(t) => crate::object::SharedTuple::strong_count(t) > 1,
            _ => false,
        }
}

/// Whether the container `obj` can go at once: whatever is in it is a
/// number, a string or the like, with no finalizer and no weak reference,
/// or is held elsewhere too and stays.
pub fn drop_shows_nothing(obj: &Object) -> bool {
    if crate::gil::free_threading_enabled() {
        return false;
    }
    // (`n`: as many references as the container could have to one item.)
    #[inline(always)]
    fn stays(o: &Object, n: usize) -> bool {
        match o {
            Object::None
            | Object::Bool(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Float(_)
            | Object::Complex(_)
            | Object::Str(_)
            | Object::WStr(_)
            | Object::Bytes(_) => true,
            Object::Instance(rc) => Rc::strong_count(rc) > n,
            Object::Type(rc) => Rc::strong_count(rc) > n,
            Object::Function(rc) => Rc::strong_count(rc) > n,
            Object::List(rc) => Rc::strong_count(rc) > n,
            Object::Dict(rc) => Rc::strong_count(rc) > n,
            Object::Foreign(rc) => Rc::strong_count(rc) > n,
            _ => false,
        }
    }
    match obj {
        // (In a short tuple, such as an argument `(a, b)`, the references
        // it has to an item are counted, if the bound doesn't do.)
        Object::Tuple(t) => t.iter().all(|o| {
            stays(o, t.len())
                || (t.len() <= 8 && stays(o, t.iter().filter(|other| other.is_same(o)).count()))
        }),
        Object::List(l) => l
            .try_borrow()
            .is_ok_and(|l| l.iter().all(|o| stays(o, l.len()))),
        Object::Dict(d) => d.try_borrow().is_ok_and(|d| {
            let n = 2 * d.len();
            // (In a short one, such as a call's keywords, as in a tuple.)
            let same = |o: &Object| d.values().filter(|other| other.is_same(o)).count();
            d.iter().all(|(k, v)| {
                let text = matches!(k.0, Object::Str(_));
                (text || stays(&k.0, n)) && (stays(v, n) || (text && n <= 16 && stays(v, same(v))))
            })
        }),
        // (No two items are the same object. A weak reference can be to
        // these.)
        Object::Set(s) => {
            !crate::weakref_registry::may_have_weakrefs(
                Rc::as_ptr(s) as crate::weakref_registry::ObjectId
            ) && s
                .try_borrow()
                .is_ok_and(|s| s.iter().all(|k| stays(&k.0, 1)))
        }
        Object::FrozenSet(s) => {
            !crate::weakref_registry::may_have_weakrefs(
                Rc::as_ptr(s) as crate::weakref_registry::ObjectId
            ) && s.iter().all(|k| stays(&k.0, 1))
        }
        _ => false,
    }
}

/// As [`queue_cext_dropped`] but with **no kind filter**. Native side exits
/// also use this queue to retire temporary pins before the interpreter
/// continuation runs, with callbacks deferred until its frame is installed.
/// This is the entry point for the prompt reaper's escaped-subgraph park
/// (RFC 0047, wave 5). The
/// reaper has already established the object is refcount-dead and anchors
/// an escaped instance, so the park must not lose it: a closure *function*
/// (the compiler's `<genexpr>`/`<listcomp>` temporary, or any `def` whose
/// parameter is promoted to a cell) is GC-tracked yet fell through the
/// C-drop kind filter above, so its park request was silently discarded —
/// leaving it pinned by its own GC handle, still holding `cell(self)`.
/// Every `PyObject_GetAttr(mgr, "shape")` a Cython caller issued leaked
/// one reference to the manager that way (pandas' `shape` getter compiles
/// with `self` as a cellvar), inflating `sys.getrefcount` and keeping CoW
/// intermediates alive until the next full collection.
pub fn queue_parked_drop(obj: &Object) {
    // The cycle collector marshals candidates into transient C boxes for
    // `tp_traverse`/`tp_clear` (gc_bridge); freeing those boxes lands here.
    // Queuing a strong clone of an object *currently under collection*
    // would (a) inflate its externally-visible refcount — the mark phase
    // seeds reachability from `Rc::strong_count`, so each pass would make
    // the candidate look more reachable, pinning cyclic garbage forever —
    // and (b) re-pin objects the collector is about to reclaim. Anything
    // dropped mid-collection is either a candidate (the collector owns its
    // fate) or reachable from one (the next pass sees it); either way the
    // queue adds nothing but the pin.
    if crate::gc_trace::collector_active() {
        return;
    }
    let pushed = PENDING_CEXT_DROPS
        .try_with(|cell| {
            if let Ok(mut queue) = cell.try_borrow_mut() {
                queue.push(obj.clone());
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
    if pushed {
        let held = CEXT_CALL_DEPTH
            .try_with(|c| {
                let v = c.get();
                let inside = v & DEPTH_MASK != 0;
                if inside {
                    c.set(v + HELD_ONE);
                }
                inside
            })
            .unwrap_or(false);
        if !held {
            announce_cext_drops(1);
        }
    }
}

/// The depth in a [`CEXT_CALL_DEPTH`], and one object more in its count.
const DEPTH_MASK: u64 = 0xffff_ffff;
const HELD_ONE: u64 = 1 << 32;

/// Tell the interpreter's loop of `n` objects in this thread's queue.
#[cold]
fn announce_cext_drops(n: usize) {
    let _ = PENDING_CEXT_FLAG.try_with(|c| c.set(true));
    PENDING_CEXT_COUNT.fetch_add(n, std::sync::atomic::Ordering::Release);
    crate::hot_gates::set(crate::hot_gates::PENDING_CEXT);
}

/// How many objects of this thread's queue the loop hasn't been told of,
/// which the caller answers for from now on.
fn take_held_drops() -> usize {
    CEXT_CALL_DEPTH
        .try_with(|c| (c.replace(c.get() & DEPTH_MASK) >> 32) as usize)
        .unwrap_or(0)
}

/// Process-wide count of parked C-dropped objects (RFC 0058 WS2): the
/// eval loop's per-instruction fast gate, saving the thread-local
/// flag read (and the `cext_call_active` thread-local that follows it)
/// in the common empty case.
static PENDING_CEXT_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Cheap probe for the eval-loop safe point: are any C-dropped objects
/// awaiting a prompt-reap pass on this thread?
#[inline]
pub fn has_pending_cext_drops() -> bool {
    // (Parked by a call that has ended, whose caller asks at once.)
    if CEXT_CALL_DEPTH
        .try_with(|c| c.get() & DEPTH_MASK == 0 && c.get() != 0)
        .unwrap_or(false)
    {
        return true;
    }
    if PENDING_CEXT_COUNT.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return false;
    }
    PENDING_CEXT_FLAG
        .try_with(std::cell::Cell::get)
        .unwrap_or(false)
}

/// Drain this thread's queue of C-dropped objects.
pub fn drain_pending_cext_drops() -> Vec<Object> {
    // Clear-drain-recheck (RFC 0059 WS2): see `drain_pending_finalizers`.
    let held = take_held_drops();
    let announced = PENDING_CEXT_FLAG
        .try_with(|c| c.replace(false))
        .unwrap_or(false);
    if announced {
        crate::hot_gates::clear(crate::hot_gates::PENDING_CEXT);
    }
    let taken: Vec<Object> = PENDING_CEXT_DROPS
        .try_with(|cell| {
            cell.try_borrow_mut()
                .map(|mut q| std::mem::take(&mut *q))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    if taken.len() > held {
        PENDING_CEXT_COUNT.fetch_sub(taken.len() - held, std::sync::atomic::Ordering::Release);
    }
    if announced && PENDING_CEXT_COUNT.load(std::sync::atomic::Ordering::Acquire) > 0 {
        crate::hot_gates::set(crate::hot_gates::PENDING_CEXT);
    }
    taken
}

/// Whether C has dropped objects that wait in this thread's queue, in the
/// calls into C that are under way.
#[inline(always)]
pub fn drops_held() -> bool {
    CEXT_CALL_DEPTH
        .try_with(|c| c.get() > DEPTH_MASK)
        .unwrap_or(false)
}

/// Give back what [`drain_pending_cext_drops`] took, empty by now, for the
/// queue to go on in.
pub(crate) fn return_drop_queue(spent: Vec<Object>) {
    if !spent.is_empty() || spent.capacity() > 1024 {
        return;
    }
    let _ = PENDING_CEXT_DROPS.try_with(|cell| {
        if let Ok(mut q) = cell.try_borrow_mut() {
            if q.capacity() == 0 {
                *q = spent;
            }
        }
    });
}

/// RAII guard for one VM→C-extension transition; see [`enter_cext_call`].
#[derive(Debug)]
pub struct CextCallGuard {
    /// Whether the caller releases what the call dropped (with
    /// `Interpreter::release_cext_drops`) before any bytecode runs, so that
    /// the loop need not be told of it.
    released: bool,
}

impl Drop for CextCallGuard {
    #[inline]
    fn drop(&mut self) {
        let _ = CEXT_CALL_DEPTH.try_with(|c| {
            let v = c.get();
            if v & DEPTH_MASK == 0 {
                return;
            }
            let v = v - 1;
            if v != 0 && v & DEPTH_MASK == 0 && !self.released {
                c.set(0);
                announce_cext_drops((v >> 32) as usize);
            } else {
                c.set(v);
            }
        });
    }
}

/// Record that a C-extension call is now live on this thread's stack.
/// The returned guard decrements the depth when dropped.
#[inline]
pub fn enter_cext_call() -> CextCallGuard {
    let _ = CEXT_CALL_DEPTH.try_with(|c| c.set(c.get() + 1));
    CextCallGuard { released: false }
}

/// [`enter_cext_call`] by a caller that releases what the call dropped as soon
/// as it has the call's result.
#[inline]
pub fn enter_released_cext_call() -> CextCallGuard {
    let _ = CEXT_CALL_DEPTH.try_with(|c| c.set(c.get() + 1));
    CextCallGuard { released: true }
}

/// Is any C-extension call live on this thread's stack? `false` means
/// the VM is executing plain bytecode and no extension can hold a
/// borrowed pointer across the current instruction.
pub fn cext_call_active() -> bool {
    CEXT_CALL_DEPTH
        .try_with(|c| c.get() & DEPTH_MASK != 0)
        .unwrap_or(true)
}

/// `True` once interpreter shutdown (finalizer sweep) has begun —
/// CPython's `_Py_IsFinalizing()`. Fresh imports are refused while
/// set (already-imported modules keep working), and
/// `sys.is_finalizing()` reads it.
static FINALIZING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `True` once shutdown reached CPython's `finalize_modules` stage:
/// `sys.modules` emptied and `sys.meta_path` set to None, so a
/// Python-level `import` fails even for a loaded module. The earlier
/// stage — the collection of cyclic garbage after daemon threads are
/// stopped — still imports normally, so this is set only once the
/// sweep over module-global objects begins.
static MODULES_TORN_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_modules_torn_down(value: bool) {
    MODULES_TORN_DOWN.store(value, std::sync::atomic::Ordering::Release);
}

pub fn modules_torn_down() -> bool {
    MODULES_TORN_DOWN.load(std::sync::atomic::Ordering::Acquire)
}

/// CPython clears the `sys` module dict *after* the std streams are
/// finalized, so a `__del__` raising during that final sweep has nowhere
/// to report (`test_sys.test_sys_ignores_cleaning_up_user_data`). The
/// shutdown pass sets this while finalizing sys-held objects and
/// `write_unraisable_msg` drops the report entirely.
static UNRAISABLE_SILENCED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_unraisable_silenced(value: bool) {
    UNRAISABLE_SILENCED.store(value, std::sync::atomic::Ordering::Release);
}

pub fn unraisable_silenced() -> bool {
    UNRAISABLE_SILENCED.load(std::sync::atomic::Ordering::Acquire)
}

pub fn set_finalizing(value: bool) {
    FINALIZING.store(value, std::sync::atomic::Ordering::Release);
    // Level-style hot-gate bit (RFC 0059 WS2): maintained on the state
    // transition itself, so the dispatch loop's daemon-kill probe is
    // covered by the single fused load.
    if value {
        crate::hot_gates::set(crate::hot_gates::FINALIZING);
    } else {
        crate::hot_gates::clear(crate::hot_gates::FINALIZING);
    }
}

pub fn is_finalizing() -> bool {
    FINALIZING.load(std::sync::atomic::Ordering::Acquire)
}

/// PEP 657 column info enabled? Cleared by `-X no_debug_ranges` /
/// `PYTHONNODEBUGRANGES`; `co_positions()` then reports `None`
/// columns and traceback carets disappear, like CPython.
static DEBUG_RANGES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_debug_ranges(value: bool) {
    DEBUG_RANGES.store(value, std::sync::atomic::Ordering::Release);
}

pub fn debug_ranges() -> bool {
    DEBUG_RANGES.load(std::sync::atomic::Ordering::Acquire)
}

/// `-X dev` / `PYTHONDEVMODE`. Dev mode turns on eager validation
/// that CPython otherwise defers (e.g. `bytes(s, encoding, errors=…)`
/// looks up the error handler immediately; bpo-37388).
static DEV_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_dev_mode(value: bool) {
    DEV_MODE.store(value, std::sync::atomic::Ordering::Release);
}

pub fn dev_mode() -> bool {
    DEV_MODE.load(std::sync::atomic::Ordering::Acquire)
}

/// Raw OS bytes for the (astronomically rare) argv elements whose
/// decoded text lands in the plane-16 PUA bridge window
/// (U+10F800..U+10FFFF): a *genuine* such character is
/// indistinguishable in the bridged-`String` transport from an escaped
/// lone surrogate, so `os_args_bridged` records the original bytes
/// here and `argv_str_to_object` decodes from them instead
/// (`test_cmd_line.test_osx_android_utf8` passes a real U+10FFFF).
static RAW_ARGS: std::sync::Mutex<Vec<(String, Vec<u8>)>> = std::sync::Mutex::new(Vec::new());

pub fn register_raw_arg(transport: String, bytes: Vec<u8>) {
    if let Ok(mut v) = RAW_ARGS.lock() {
        if !v.iter().any(|(t, _)| *t == transport) {
            v.push((transport, bytes));
        }
    }
}

pub fn raw_arg_bytes(transport: &str) -> Option<Vec<u8>> {
    RAW_ARGS
        .lock()
        .ok()?
        .iter()
        .find(|(t, _)| t == transport)
        .map(|(_, b)| b.clone())
}

/// `-u` / `PYTHONUNBUFFERED`: standard-stream writes are pushed to the
/// descriptor immediately (and `sys.stdout.write_through` reports True).
static STDIO_UNBUFFERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_stdio_unbuffered(value: bool) {
    STDIO_UNBUFFERED.store(value, std::sync::atomic::Ordering::Release);
    if value {
        // Nothing may stay behind in a buffer that's no longer used.
        let _ = flush_host_stdout();
    }
}

pub fn stdio_unbuffered() -> bool {
    STDIO_UNBUFFERED.load(std::sync::atomic::Ordering::Acquire)
}

/// Whether the process-global stdout buffer (Rust's line-buffered
/// `std::io::Stdout`) may be holding unflushed bytes: true after a write
/// whose cumulative stream doesn't end in a newline. Needed because
/// Rust's stdout deliberately *swallows* `EBADF` (`handle_ebadf` in
/// std), so a shutdown flush to a closed fd 1 reports success while
/// dropping data — CPython exits 120 with "Exception ignored on
/// flushing sys.stdout" instead (`test_cmd_line.test_stdout_flush_at_shutdown`).
static STDOUT_TAIL_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn note_stdout_write(chunk: &[u8]) {
    if let Some(last) = chunk.last() {
        STDOUT_TAIL_PENDING.store(*last != b'\n', std::sync::atomic::Ordering::Release);
    }
}

/// Read-and-clear the pending flag (the caller is about to flush).
pub fn take_stdout_pending() -> bool {
    STDOUT_TAIL_PENDING.swap(false, std::sync::atomic::Ordering::AcqRel)
}

/// The process's standard output, as `sys.stdout` and `print` write it.
///
/// On a terminal, and under `-u`, this is Rust's `std::io::stdout()`, which
/// pushes every line out as it ends. Anywhere else (a file, a pipe) it holds
/// output until a buffer's worth is waiting, which is CPython's rule: a
/// program that prints a million lines into a pipe makes a few hundred
/// `write(2)` calls, not a million. The buffer goes out when it fills, at
/// `sys.stdout.flush()`, before `input()` reads, and when the process exits
/// ([`exit_process`]; `os._exit` drops it, as in CPython). Every handle
/// shares the one buffer, so `sys.stdout`,
/// `sys.stdout.buffer` and the interpreter's own sink stay in order.
#[derive(Debug, Clone, Copy, Default)]
pub struct HostStdout;

/// What a redirected standard output holds before it writes.
const HOST_STDOUT_BLOCK: usize = 128 * 1024;

static HOST_STDOUT_BUF: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

/// Whether standard output holds its output in [`HOST_STDOUT_BUF`]: 0 until
/// the first write asks whether fd 1 is a terminal, then 1 (it holds) or 2.
static HOST_STDOUT_HOLDS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether what standard output holds goes out at every line end:
/// `sys.stdout.reconfigure(line_buffering=True)`.
static HOST_STDOUT_LINES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_host_stdout_lines(on: bool) {
    HOST_STDOUT_LINES.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn host_stdout_buf() -> std::sync::MutexGuard<'static, Vec<u8>> {
    HOST_STDOUT_BUF.lock().unwrap_or_else(|e| e.into_inner())
}

fn host_stdout_holds() -> bool {
    use std::sync::atomic::Ordering;
    if stdio_unbuffered() {
        return false;
    }
    match HOST_STDOUT_HOLDS.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            use std::io::IsTerminal;
            let holds = !std::io::stdout().is_terminal();
            HOST_STDOUT_HOLDS.store(if holds { 1 } else { 2 }, Ordering::Relaxed);
            holds
        }
    }
}

/// Write all of `data` to fd 1 itself, reporting what the descriptor says: a
/// closed one is `EBADF` and a reader that went away `EPIPE`, where Rust's
/// `Stdout` swallows the first.
#[cfg(unix)]
fn host_stdout_write_fd(buf: &mut Vec<u8>) -> std::io::Result<()> {
    let mut done = 0;
    let res = loop {
        if done == buf.len() {
            break Ok(());
        }
        let rest = &buf[done..];
        let n = unsafe { libc::write(1, rest.as_ptr().cast(), rest.len()) };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break Err(err);
        }
        done += n as usize;
    };
    // What the descriptor took is gone, whatever happened after.
    buf.drain(..done);
    res
}

#[cfg(not(unix))]
fn host_stdout_write_fd(buf: &mut Vec<u8>) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout();
    let res = out.write_all(buf).and_then(|()| out.flush());
    if res.is_ok() {
        buf.clear();
    }
    res
}

/// Push out what standard output holds. Bytes a failed write didn't take stay
/// held, as CPython's `BufferedWriter` keeps them: a program that catches the
/// error from `flush()` and goes on still fails its flush at exit (status
/// 120). Past two blocks they're dropped, so that a program writing on into a
/// broken pipe doesn't grow without bound.
fn host_stdout_drain(buf: &mut Vec<u8>) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    // Anything Rust-side code printed without ending its line goes first.
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let res = host_stdout_write_fd(buf);
    if res.is_ok() || buf.len() > 2 * HOST_STDOUT_BLOCK {
        buf.clear();
        if buf.capacity() > 2 * HOST_STDOUT_BLOCK {
            buf.shrink_to(HOST_STDOUT_BLOCK);
        }
    }
    res
}

/// Flush standard output: what [`HostStdout`] holds, then Rust's own buffer.
/// For code that's about to read a reply to what it printed, start a child
/// that shares the descriptor, or leave the process.
pub fn flush_host_stdout() -> std::io::Result<()> {
    let held = host_stdout_drain(&mut host_stdout_buf());
    let own = std::io::Write::flush(&mut std::io::stdout());
    held.and(own)
}

/// Leave the process with `code`, writing out what standard output still
/// holds first: every Rust-side exit of a process that may have run Python
/// code goes through here. (A libc `atexit` hook would cover them all at
/// once, but registering one costs a short process some eight hundred page
/// faults at exit on macOS.)
pub fn exit_process(code: i32) -> ! {
    let _ = flush_host_stdout();
    std::process::exit(code)
}

impl std::io::Write for HostStdout {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if !host_stdout_holds() {
            return std::io::stdout().write(data);
        }
        let mut buf = host_stdout_buf();
        buf.extend_from_slice(data);
        if buf.len() >= HOST_STDOUT_BLOCK
            || HOST_STDOUT_LINES.load(std::sync::atomic::Ordering::Relaxed)
                && memchr::memchr2(b'\n', b'\r', data).is_some()
        {
            host_stdout_drain(&mut buf)?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        flush_host_stdout()
    }
}

/// `-X cpu_count=N` / `PYTHON_CPU_COUNT` (gh-109595): overrides what
/// `os.cpu_count()` / `os.process_cpu_count()` report. `0` = no override.
static CPU_COUNT_OVERRIDE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

pub fn set_cpu_count_override(value: i64) {
    CPU_COUNT_OVERRIDE.store(value, std::sync::atomic::Ordering::Release);
}

pub fn cpu_count_override() -> Option<i64> {
    match CPU_COUNT_OVERRIDE.load(std::sync::atomic::Ordering::Acquire) {
        0 => None,
        n => Some(n),
    }
}

/// PEP 540 UTF-8 mode. WeavePy stores `str` as UTF-8 so this defaults to
/// `true`; the CLI lowers it for `-X utf8=0` (read by `io.text_encoding`).
static UTF8_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_utf8_mode(value: bool) {
    UTF8_MODE.store(value, std::sync::atomic::Ordering::Release);
}

pub fn utf8_mode() -> bool {
    UTF8_MODE.load(std::sync::atomic::Ordering::Acquire)
}

/// PEP 597 `-X warn_default_encoding` / `PYTHONWARNDEFAULTENCODING`. When set,
/// the native `io.open` / `io.text_encoding` text paths emit an
/// `EncodingWarning` for an implicit (locale) encoding, mirroring CPython's
/// `_PyInterpreterState_GetConfig(interp)->warn_default_encoding` gate. Cached
/// here so Rust call sites avoid reading `sys.flags` on every open.
static WARN_DEFAULT_ENCODING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn set_warn_default_encoding(value: bool) {
    WARN_DEFAULT_ENCODING.store(value, std::sync::atomic::Ordering::Release);
}

pub fn warn_default_encoding() -> bool {
    WARN_DEFAULT_ENCODING.load(std::sync::atomic::Ordering::Acquire)
}

/// Publish `interp` as the live VM pointer for the duration of
/// the returned guard. Re-entrant calls produce a stack so the
/// most recent guard wins on `current_interpreter_ptr` lookups.
pub fn publish_interpreter_ptr(interp: *mut crate::Interpreter) -> InterpreterGuard {
    // (Re-entering the interpreter already on top, the common nested
    // call, leaves the stack as it is.)
    if !interp.is_null() && CURRENT_INTERPRETER_TOP.with(std::cell::Cell::get) == interp {
        return InterpreterGuard { pushed: false };
    }
    CURRENT_INTERPRETER_PTR.with(|cell| cell.borrow_mut().0.push(interp));
    CURRENT_INTERPRETER_TOP.with(|t| t.set(interp));
    InterpreterGuard { pushed: true }
}

/// Read the most recently published interpreter pointer, or
/// `None` if no VM entry frame is on this thread.
///
/// Teardown-tolerant: C++ static destructors in extensions (e.g.
/// libtorch's `SafePyObject` maps, run from `exit()` in a forked
/// shm-manager child) probe `Py_IsInitialized` after this thread's
/// TLS has been destroyed — report "no interpreter" rather than
/// aborting the process (RFC 0076 WS5).
#[inline]
pub fn current_interpreter_ptr() -> Option<*mut crate::Interpreter> {
    let top = CURRENT_INTERPRETER_TOP
        .try_with(std::cell::Cell::get)
        .unwrap_or(std::ptr::null_mut());
    (!top.is_null()).then_some(top)
}

/// `quit` and `exit` — interactive sentinels that raise `SystemExit`.
pub fn quitter(name: &'static str) -> Object {
    use crate::object::BuiltinFn;
    let f = BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(|args: &[Object]| {
            let code = args.first().cloned().unwrap_or(Object::None);
            let bt = crate::builtin_types::builtin_types();
            let inst = crate::builtin_types::make_exception_with_class(
                bt.system_exit.clone(),
                code.to_str(),
            );
            if let Object::Instance(inst_rc) = &inst {
                inst_rc.slot_set("code", code.clone());
                inst_rc.slot_set("args", Object::new_tuple_array([code]));
            }
            Err(crate::error::RuntimeError::PyException(
                crate::error::PyException::new(inst),
            ))
        }),
        call_kw: None,
    };
    Object::Builtin(Rc::new(f))
}
