//! Real `_thread` module backed by `std::thread` — RFC 0024.
//!
//! Today's `_thread` is a cooperative shim. After RFC 0024 it
//! ships:
//!
//! - **`allocate_lock` / `RLock`** that return real
//!   [`crate::sync::RealLock`] / [`crate::sync::RealRLock`]
//!   instances. Acquire/release work across OS threads.
//! - **`start_new_thread(func, args, kwargs=None)`** that
//!   spawns an actual `std::thread` via [`std::thread::spawn`].
//!   The new OS thread carries a unique native id (via
//!   `pthread_self` / `GetCurrentThreadId`) and is registered
//!   with the global [`crate::thread_registry`] so that
//!   `Thread.join()` and the daemon-shutdown sweep can observe
//!   completion.
//! - **`get_ident` / `get_native_id`** that return the real
//!   OS thread id of the calling thread.
//! - **`interrupt_main`** that requests `KeyboardInterrupt`
//!   on the main interpreter thread via the eval breaker.
//! - **`_set_sentinel`** that returns a lock pre-acquired by
//!   the calling thread; the lock auto-releases when the
//!   thread exits, so `Thread.join` can block on it.
//!
//! In the sub-interpreter-per-thread model `start_new_thread`
//! delegates to a fresh [`Interpreter`] in the spawned thread;
//! callable + arguments cross the boundary via a cooperative
//! callback channel. Closures and lambdas fall back to
//! synchronous execution on the calling thread (we surface a
//! `RuntimeWarning` once per process so users can detect the
//! divergence).

use crate::sync::Rc;
use crate::sync::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::error::{overflow_error, runtime_error, type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::sync::{RealLock, RealRLock};
use crate::thread_registry::{registry as thread_registry, ThreadEntry};
use crate::types::{PyInstance, TypeFlags, TypeObject};

thread_local! {
    /// Cached "lock" type built once per interpreter so
    /// `type(lock).__name__` returns `"lock"` consistently.
    static LOCK_TYPE: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    /// Cached "RLock" type.
    static RLOCK_TYPE: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    /// Per-thread "sentinel" lock returned by `_set_sentinel`.
    /// Auto-released on thread exit so `Thread.join` works.
    static SENTINEL_LOCK: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<RealLock>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    /// Cached `_ThreadHandle` type (RFC 0039).
    static THREAD_HANDLE_TYPE: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
}

/// Process-wide counter for synthesised thread idents (used by
/// `threading.get_ident()` when the platform's native id isn't
/// available).
static NEXT_IDENT: AtomicU64 = AtomicU64::new(2);

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_thread"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Low-level threading primitives backed by std::thread."),
        );
        d.insert(
            DictKey(Object::from_static("allocate_lock")),
            b("allocate_lock", allocate_lock),
        );
        // In CPython `_thread.RLock` is a *type* (so `isinstance(x,
        // _thread.RLock)` and `class C(_thread.RLock)` both work —
        // test_threading.CRLockTests.test_signature). Expose the type
        // itself; the VM's `instantiate` routes a direct `RLock(...)`
        // call to `new_rlock_object()` and tolerates (ignores) extra
        // args — the `threading.RLock` factory emits the gh-102029
        // `DeprecationWarning` before delegating here.
        d.insert(
            DictKey(Object::from_static("RLock")),
            Object::Type(rlock_type()),
        );
        let ident = b("get_ident", get_ident);
        // Reads the thread's id: no Python runs.
        if let Object::Builtin(f) = &ident {
            crate::leaf_builtins::register(f);
        }
        d.insert(DictKey(Object::from_static("get_ident")), ident);
        d.insert(
            DictKey(Object::from_static("get_native_id")),
            b("get_native_id", get_native_id),
        );
        d.insert(
            DictKey(Object::from_static("start_new_thread")),
            b("start_new_thread", start_new_thread),
        );
        d.insert(
            DictKey(Object::from_static("stack_size")),
            b("stack_size", stack_size),
        );
        d.insert(
            DictKey(Object::from_static("interrupt_main")),
            b("interrupt_main", interrupt_main),
        );
        d.insert(DictKey(Object::from_static("exit")), b("exit", thread_exit));
        d.insert(
            DictKey(Object::from_static("exit_thread")),
            b("exit_thread", thread_exit),
        );
        d.insert(
            DictKey(Object::from_static("_set_sentinel")),
            b("_set_sentinel", set_sentinel),
        );
        d.insert(DictKey(Object::from_static("_count")), b("_count", count));
        d.insert(
            DictKey(Object::from_static("LockType")),
            Object::Type(lock_type()),
        );
        // CPython 3.13 exposes the lock type under its bare `__qualname__`
        // (`_thread.lock`) too, not just `LockType`. `threading.Lock` is bound
        // to this type, and `pickle` saves a type by `__module__.__qualname__`
        // — so `pickle.dumps(threading.Lock)` resolves `_thread.lock`. Without
        // this alias the lookup fails (`SyncManager.register('Lock', ...)` over
        // `spawn` pickles the registry).
        d.insert(
            DictKey(Object::from_static("lock")),
            Object::Type(lock_type()),
        );
        d.insert(
            DictKey(Object::from_static("RLockType")),
            Object::Type(rlock_type()),
        );
        d.insert(
            DictKey(Object::from_static("error")),
            Object::Type(crate::builtin_types::builtin_types().runtime_error.clone()),
        );
        // TIMEOUT_MAX in seconds; CPython exposes ~9223372036.0 on
        // 64-bit platforms (Long.MaxValue / 1e9). Our timeouts use
        // i64 microseconds in `acquire_timeout` so the conservative
        // upper bound matches.
        d.insert(
            DictKey(Object::from_static("TIMEOUT_MAX")),
            Object::Float(9_223_372_036.0),
        );
        // RFC 0039 (WS1/WS2): the CPython 3.13 `threading.py` is ported
        // verbatim and drives a handle-based thread API. Expose the
        // surface it binds at import time.
        d.insert(
            DictKey(Object::from_static("start_joinable_thread")),
            Object::Builtin(Rc::new(BuiltinFn::with_kwargs(
                "start_joinable_thread",
                start_joinable_thread,
            ))),
        );
        d.insert(
            DictKey(Object::from_static("daemon_threads_allowed")),
            b("daemon_threads_allowed", daemon_threads_allowed),
        );
        d.insert(
            DictKey(Object::from_static("_shutdown")),
            b("_shutdown", thread_shutdown),
        );
        d.insert(
            DictKey(Object::from_static("_make_thread_handle")),
            b("_make_thread_handle", make_thread_handle),
        );
        d.insert(
            DictKey(Object::from_static("_ThreadHandle")),
            b("_ThreadHandle", thread_handle_new),
        );
        d.insert(
            DictKey(Object::from_static("_get_main_thread_ident")),
            b("_get_main_thread_ident", get_main_thread_ident),
        );
        d.insert(
            DictKey(Object::from_static("_is_main_interpreter")),
            b("_is_main_interpreter", is_main_interpreter),
        );
        // PEP 562 module `__getattr__`: `_thread._local` resolves lazily
        // to the frozen `_threading_local.local` (the same class
        // `threading.local` already falls back to, so identity holds:
        // `_thread._local is threading.local`). CPython exposes the C
        // thread-local type under this name and gevent's `_hub_local`
        // reads and subclasses `_thread._local` directly, without the
        // `threading` fallback dance. Lazy because `_threading_local`
        // is a frozen Python module: importing it eagerly here would
        // recurse into the import machinery mid-`build()`.
        d.insert(
            DictKey(Object::from_static("__getattr__")),
            b("__getattr__", module_getattr),
        );
    }
    // Every native `_thread` function reports `__module__ == "_thread"`
    // (CPython attributes a C module's functions to that module). The
    // verbatim `threading.py` re-exports several of them — `get_ident`,
    // `stack_size`, `get_native_id` — and `test_threading.test__all__`
    // grades `threading.__all__` against the names whose `__module__`
    // is `threading`/`_thread`, so an un-attributed builtin (defaulting
    // to `"builtins"`) would be dropped from the expected set.
    for (_k, v) in dict.borrow().iter() {
        if matches!(v, Object::Builtin(_)) {
            crate::descr_registry::register_module(v, "_thread");
        }
    }
    // `build()` runs on the main OS thread the first time `_thread` is
    // imported during interpreter startup, so the calling thread's id is
    // the main-thread ident `threading._MainThread` will report. Only the
    // first (main-thread) import seeds it; a fork child re-seeds via
    // `after_fork_in_child`.
    let _ = MAIN_THREAD_IDENT.compare_exchange(
        0,
        main_thread_ident_now(),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    // RFC 0040 WS4: register the main thread's pthread_t under its ident so
    // `signal.pthread_kill(get_ident(), sig)` from the main thread resolves.
    #[cfg(unix)]
    super::signal_mod::register_current_thread_pthread(main_thread_ident_now());
    Rc::new(PyModule {
        name: "_thread".to_owned(),
        filename: None,
        dict,
    })
}

/// PEP 562 `__getattr__(name)` for the `_thread` module (see `build`).
fn module_getattr(args: &[Object]) -> Result<Object, RuntimeError> {
    let name = match args.first() {
        Some(Object::Str(s)) => s.to_string(),
        _ => return Err(type_error("module __getattr__ expects a string")),
    };
    if name == "_local" {
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| runtime_error("_thread._local: no active interpreter"))?;
        let interp = unsafe { &mut *ptr };
        let module = interp.import_path("_threading_local")?;
        if let Object::Module(m) = &module {
            if let Some(local) = m
                .dict
                .borrow()
                .get(&DictKey(Object::from_static("local")))
                .cloned()
            {
                return Ok(local);
            }
        }
        return Err(runtime_error("_threading_local.local is missing"));
    }
    Err(crate::error::attribute_error(format!(
        "module '_thread' has no attribute '{name}'"
    )))
}

fn b(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(body),
        call_kw: None,
    }))
}

fn b_dyn(
    name: &'static str,
    body: impl Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(body),
        call_kw: None,
    }))
}

/// Resolve the `(blocking, timeout_obj)` pair for a lock `acquire`
/// call from positional `(blocking, timeout)` and/or the `blocking=`,
/// `timeout=` keyword forms.
fn resolve_acquire_args(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<(bool, Option<Object>), RuntimeError> {
    let mut blocking_obj = args.first().cloned();
    let mut timeout_obj = args.get(1).cloned();
    for (k, v) in kwargs {
        match k.as_str() {
            "blocking" => blocking_obj = Some(v.clone()),
            "timeout" => timeout_obj = Some(v.clone()),
            other => {
                return Err(type_error(format!(
                    "acquire() got an unexpected keyword argument '{other}'"
                )))
            }
        }
    }
    let blocking = match &blocking_obj {
        None => true,
        Some(Object::Bool(b)) => *b,
        Some(Object::Int(i)) => *i != 0,
        Some(_) => true,
    };
    if let Some(t) = &timeout_obj {
        let tv = match t {
            Object::Int(i) => *i as f64,
            Object::Float(f) => *f,
            _ => -1.0,
        };
        // CPython: a timeout other than the -1 sentinel makes no sense
        // for a non-blocking acquire; and a blocking acquire rejects any
        // negative timeout other than the -1 ("forever") sentinel.
        if !blocking && tv != -1.0 {
            return Err(value_error(
                "can't specify a timeout for a non-blocking call",
            ));
        }
        if tv < 0.0 && tv != -1.0 {
            return Err(value_error("timeout value must be positive"));
        }
        // Beyond `TIMEOUT_MAX` the nanosecond deadline overflows; CPython
        // raises OverflowError.
        if tv.is_nan() || tv > TIMEOUT_MAX_SECS {
            return Err(overflow_error("timestamp out of range for C PyTime_t"));
        }
    }
    Ok((blocking, timeout_obj))
}

/// `_thread.TIMEOUT_MAX`, in seconds — the largest timeout that fits the
/// internal nanosecond deadline without overflow.
const TIMEOUT_MAX_SECS: f64 = 9_223_372_036.0;

// ---- lock objects ----
//
// CPython's `_thread.lock` and `_thread.RLock` are C objects whose methods
// live on their type. Here an instance keeps its native lock in a hidden
// slot (it has no `__dict__` entries), and the type's methods reach it
// there: `with lock:` is a type-level `__enter__`/`__exit__` call, which
// the dispatch loop's leaf lanes run in line whenever it can't block.

/// The hidden slot a lock instance lays out: its keeper (see [`keeper`]).
const LOCK_SLOT: &str = "__wp_lock__";

fn lock_layout() -> &'static crate::shared_value::SharedSlice<DictKey> {
    static LAYOUT: OnceLock<crate::shared_value::SharedSlice<DictKey>> = OnceLock::new();
    LAYOUT.get_or_init(|| vec![crate::types::slot_key(LOCK_SLOT)].into())
}

/// The keepers' names, which tell a `lock`'s from an `RLock`'s (compared
/// by address: nothing else builds a builtin named by these statics).
static LOCK_KEEPER: &str = "_thread.lock state";
static RLOCK_KEEPER: &str = "_thread.RLock state";

/// The builtin that owns a lock instance's native lock: called, it
/// answers the lock's address. It lives only in the instance's hidden
/// slot, which no attribute access reaches.
fn keeper<T: Send + Sync + 'static>(name: &'static str, lock: Arc<T>) -> Object {
    let addr = Arc::as_ptr(&lock) as usize;
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(move |_| {
            let _owned = &lock;
            Ok(Object::Int(addr as i64))
        }),
        call_kw: None,
    }))
}

/// The native lock of `obj`, an instance whose hidden slot holds a keeper
/// named `name`. The instance never lets go of its keeper (no attribute
/// access reaches the slot), so the lock lives as long as `obj` does.
fn held<'a, T: 'static>(obj: &'a Object, name: &'static str) -> Option<&'a T> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    // The first slot's value, its key unread: a builtin named by the
    // keeper's static is a keeper wherever it sits (only `keeper` builds
    // one, and only a lock's hidden slot holds it), and a lock lays its
    // slot out first.
    let addr = |s: &crate::types::SlotStorage| {
        let b = match s.get_index(0) {
            Some((_, Object::Builtin(b))) if std::ptr::eq(b.name, name) => b,
            _ => match s.get(LOCK_SLOT) {
                Some(Object::Builtin(b)) if std::ptr::eq(b.name, name) => b,
                _ => return None,
            },
        };
        match (b.call)(&[]) {
            Ok(Object::Int(addr)) => Some(addr as usize),
            _ => None,
        }
    };
    // SAFETY: a read of one slot that runs no code (the keeper's call
    // only answers an address).
    let addr = match unsafe { inst.slots.peek() } {
        Some(slots) => addr(slots),
        None => addr(&*inst.slots.try_borrow().ok()?),
    }?;
    // SAFETY: the keeper, which `obj` holds, owns the `Arc` this points
    // into (see `keeper`).
    Some(unsafe { &*(addr as *const T) })
}

/// A `TypeError` for a lock method called on something else.
fn not_a_lock(method: &str, cls: &str, recv: Option<&Object>) -> RuntimeError {
    match recv {
        Some(obj) => type_error(format!(
            "descriptor '{method}' for '_thread.{cls}' objects doesn't apply to a '{}' object",
            crate::builtins::class_of(obj).name
        )),
        None => type_error(format!("unbound method {cls}.{method}() needs an argument")),
    }
}

/// The receiver's native lock, for `lock` method `method`.
fn lock_of<'a>(args: &'a [Object], method: &str) -> Result<&'a RealLock, RuntimeError> {
    args.first()
        .and_then(|o| held(o, LOCK_KEEPER))
        .ok_or_else(|| not_a_lock(method, "lock", args.first()))
}

/// The receiver's native lock, for `RLock` method `method`.
fn rlock_of<'a>(args: &'a [Object], method: &str) -> Result<&'a RealRLock, RuntimeError> {
    args.first()
        .and_then(|o| held(o, RLOCK_KEEPER))
        .ok_or_else(|| not_a_lock(method, "RLock", args.first()))
}

/// A type-level lock method.
fn lock_method(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(body),
        call_kw: None,
    }))
}

/// A type-level lock method that takes keywords.
fn lock_method_kw(
    name: &'static str,
    body: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |args| body(args, &[])),
        call_kw: Some(Box::new(body)),
    }))
}

// `lock`'s methods (the argument lists start with the lock).

fn lock_acquire(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let lock = lock_of(args, "acquire")?;
    let (blocking, timeout_obj) = resolve_acquire_args(&args[1..], kwargs)?;
    let timeout = parse_timeout(timeout_obj.as_ref());
    let me = crate::gil::current_thread_id();
    if !blocking {
        return Ok(Object::Bool(lock.try_acquire(me)));
    }
    // RFC 0025: drop the GIL across the blocking acquire so other threads
    // (including the one holding the lock) can run. Without this,
    // `Thread.join` would deadlock — the joining thread sits in
    // `acquire()` with the GIL held, and the worker can never run
    // `_delete()` to release.
    match timeout {
        Some(Duration::ZERO) => Ok(Object::Bool(lock.try_acquire(me))),
        timeout => Ok(Object::Bool(lock_acquire_interruptible(lock, me, timeout)?)),
    }
}

/// `lock.acquire()`'s and `lock.__enter__()`'s leaf half: an uncontended
/// acquire (anything else may block, which only the full call does).
fn lock_try_acquire_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let lock = held::<RealLock>(recv, LOCK_KEEPER)?;
    lock.try_acquire(crate::gil::current_thread_id())
        .then_some(Ok(Object::Bool(true)))
}

fn lock_release(args: &[Object]) -> Result<Object, RuntimeError> {
    lock_of(args, "release")?.release().map_err(runtime_error)?;
    Ok(Object::None)
}

/// `lock.acquire(blocking)` of a plain `_thread.lock` (`None` for any
/// other object), for native code that holds one: the body of
/// [`lock_acquire`], without the method's lookup and call.
pub(crate) fn plain_lock_acquire(
    lock: &Object,
    blocking: bool,
) -> Option<Result<bool, RuntimeError>> {
    let l = held::<RealLock>(lock, LOCK_KEEPER)?;
    let me = crate::gil::current_thread_id();
    if !blocking {
        return Some(Ok(l.try_acquire(me)));
    }
    Some(lock_acquire_interruptible(l, me, None))
}

/// `lock.release()` of a plain `_thread.lock`, as [`plain_lock_acquire`].
pub(crate) fn plain_lock_release(lock: &Object) -> Option<Result<(), RuntimeError>> {
    let l = held::<RealLock>(lock, LOCK_KEEPER)?;
    Some(l.release().map_err(runtime_error))
}

fn lock_locked(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(lock_of(args, "locked")?.is_locked()))
}

fn lock_enter(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = lock_of(args, "__enter__")?;
    // `with lock:` is just `lock.acquire()`: try under the GIL, and only
    // drop it to block on a foreign owner. Blocking while *holding* the
    // GIL would deadlock the whole interpreter (the owner that would
    // release the lock could never run).
    lock_acquire_blocking(lock, crate::gil::current_thread_id());
    Ok(Object::Bool(true))
}

fn lock_exit(args: &[Object]) -> Result<Object, RuntimeError> {
    // As CPython's: `release()`, an unheld lock's error included, and `None`.
    lock_of(args, "__exit__")?
        .release()
        .map_err(runtime_error)?;
    Ok(Object::None)
}

fn lock_at_fork_reinit(args: &[Object]) -> Result<Object, RuntimeError> {
    lock_of(args, "_at_fork_reinit")?.force_reset();
    Ok(Object::None)
}

/// `type(lock).__repr__` — CPython renders
/// `<unlocked _thread.lock object at 0x...>` (or `locked`).
fn lock_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = lock_of(args, "__repr__")?;
    let st = if lock.is_locked() {
        "locked"
    } else {
        "unlocked"
    };
    let addr = match &args[0] {
        Object::Instance(inst) => Rc::as_ptr(inst) as usize,
        _ => 0,
    };
    Ok(Object::from_str(format!(
        "<{st} _thread.lock object at 0x{addr:x}>"
    )))
}

/// Returns the user-visible "lock" type. Built lazily so
/// `type(lock).__name__ == 'lock'` matches CPython.
fn lock_type() -> Rc<TypeObject> {
    LOCK_TYPE.with(|cell| {
        if let Some(t) = cell.borrow().clone() {
            return t;
        }
        let mut d = DictData::default();
        d.insert(
            DictKey(Object::from_static("__module__")),
            Object::from_static("_thread"),
        );
        let acquire = lock_method_kw("acquire", lock_acquire);
        let release = lock_method("release", lock_release);
        let locked = lock_method("locked", lock_locked);
        let enter = lock_method("__enter__", lock_enter);
        let exit = lock_method("__exit__", lock_exit);
        // None of these runs Python code; the acquires' leaf halves take
        // only an uncontended lock (blocking is the full call's).
        for m in [&release, &locked, &exit] {
            if let Object::Builtin(b) = m {
                crate::leaf_builtins::register(b);
            }
        }
        for m in [&acquire, &enter] {
            if let Object::Builtin(b) = m {
                crate::leaf_builtins::register_fast(b, lock_try_acquire_leaf);
            }
        }
        for (name, m) in [
            ("__repr__", lock_method("__repr__", lock_repr)),
            ("__enter__", enter),
            ("__exit__", exit),
            ("acquire", acquire.clone()),
            ("acquire_lock", acquire),
            ("release", release.clone()),
            ("release_lock", release),
            ("locked", locked.clone()),
            ("locked_lock", locked),
            (
                "_at_fork_reinit",
                lock_method("_at_fork_reinit", lock_at_fork_reinit),
            ),
        ] {
            d.insert(DictKey(Object::from_static(name)), m);
        }
        let t = TypeObject::new_with_flags(
            "lock",
            vec![crate::builtin_types::builtin_types().object_.clone()],
            d,
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .expect("lock type");
        t.pure_new
            .set(Some(|_, args| args.is_empty().then(new_lock_object)));
        *cell.borrow_mut() = Some(t.clone());
        t
    })
}

// `RLock`'s methods.

fn rlock_acquire(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "acquire")?;
    let (blocking, timeout_obj) = resolve_acquire_args(&args[1..], kwargs)?;
    let timeout = parse_timeout(timeout_obj.as_ref());
    let me = crate::gil::current_thread_id();
    if !blocking {
        return Ok(Object::Bool(lock.try_acquire(me)));
    }
    // Mirror the non-reentrant lock's GIL-drop behaviour (RFC 0025) — a
    // reentrant acquire by the owning thread is a cheap counter bump and
    // doesn't need the drop, but the blocking-on-foreign-owner case
    // absolutely does.
    match timeout {
        Some(Duration::ZERO) => Ok(Object::Bool(lock.try_acquire(me))),
        timeout => Ok(Object::Bool(rlock_acquire_interruptible(
            lock, me, timeout,
        )?)),
    }
}

/// `RLock.acquire()`'s and `RLock.__enter__()`'s leaf half: an acquire
/// that needn't wait (a free lock, or a reentrant one).
fn rlock_try_acquire_leaf(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let lock = held::<RealRLock>(recv, RLOCK_KEEPER)?;
    lock.try_acquire(crate::gil::current_thread_id())
        .then_some(Ok(Object::Bool(true)))
}

fn rlock_release(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "release")?;
    lock.release(crate::gil::current_thread_id())
        .map_err(runtime_error)?;
    Ok(Object::None)
}

fn rlock_is_owned(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "_is_owned")?;
    Ok(Object::Bool(
        lock.is_owned_by(crate::gil::current_thread_id()),
    ))
}

fn rlock_locked(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(rlock_of(args, "locked")?.depth() > 0))
}

// CPython's RLock exposes `_release_save` / `_acquire_restore` so
// `Condition.wait()` can drop the *entire* reentrant hold and later
// restore it. The opaque "state" is just the saved recursion count.
fn rlock_release_save(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "_release_save")?;
    let me = crate::gil::current_thread_id();
    // CPython raises `RuntimeError("cannot release un-acquired lock")` if
    // the calling thread doesn't hold the RLock.
    if !lock.is_owned_by(me) {
        return Err(runtime_error("cannot release un-acquired lock"));
    }
    let count = lock.depth();
    for _ in 0..count {
        lock.release(me).map_err(runtime_error)?;
    }
    Ok(Object::Int(count as i64))
}

fn rlock_acquire_restore(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "_acquire_restore")?;
    let me = crate::gil::current_thread_id();
    let count = match args.get(1) {
        Some(Object::Int(n)) => *n,
        _ => 1,
    };
    if count >= 1 {
        // First reacquire may block on a foreign owner (drop GIL); the
        // remaining holds are reentrant and cheap.
        rlock_acquire_blocking(lock, me);
        for _ in 1..count {
            lock.acquire(me);
        }
    }
    Ok(Object::None)
}

/// `_recursion_count()` — CPython returns the owning thread's acquisition
/// depth, or 0 when the caller isn't the owner.
fn rlock_recursion_count(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "_recursion_count")?;
    let n = if lock.is_owned_by(crate::gil::current_thread_id()) {
        lock.depth()
    } else {
        0
    };
    Ok(Object::Int(n as i64))
}

fn rlock_enter(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "__enter__")?;
    // See the non-reentrant lock's `__enter__`: blocking on the acquire
    // while holding the GIL deadlocks the interpreter. A reentrant
    // re-acquire by the owner is cheap, but the foreign-owner case must
    // drop the GIL.
    rlock_acquire_blocking(lock, crate::gil::current_thread_id());
    Ok(Object::Bool(true))
}

fn rlock_exit(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "__exit__")?;
    lock.release(crate::gil::current_thread_id())
        .map_err(runtime_error)?;
    Ok(Object::None)
}

fn rlock_at_fork_reinit(args: &[Object]) -> Result<Object, RuntimeError> {
    rlock_of(args, "_at_fork_reinit")?.force_reset();
    Ok(Object::None)
}

/// `type(RLock).__repr__` — 3.14's
/// `<unlocked _thread.RLock object owner=0 count=0 at 0x...>` (or
/// `locked`, with the owning thread id and recursion depth; gh-134322,
/// `lock_tests.RLockTests.test_repr_count`).
fn rlock_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = rlock_of(args, "__repr__")?;
    let (owner, count) = lock.owner_and_depth();
    let st = if count > 0 { "locked" } else { "unlocked" };
    let addr = match &args[0] {
        Object::Instance(inst) => Rc::as_ptr(inst) as usize,
        _ => 0,
    };
    Ok(Object::from_str(format!(
        "<{st} _thread.RLock object owner={owner} count={count} at 0x{addr:x}>"
    )))
}

fn rlock_type() -> Rc<TypeObject> {
    RLOCK_TYPE.with(|cell| {
        if let Some(t) = cell.borrow().clone() {
            return t;
        }
        let mut d = DictData::default();
        d.insert(
            DictKey(Object::from_static("__module__")),
            Object::from_static("_thread"),
        );
        let acquire = lock_method_kw("acquire", rlock_acquire);
        let release = lock_method("release", rlock_release);
        let is_owned = lock_method("_is_owned", rlock_is_owned);
        let locked = lock_method("locked", rlock_locked);
        let count = lock_method("_recursion_count", rlock_recursion_count);
        let enter = lock_method("__enter__", rlock_enter);
        let exit = lock_method("__exit__", rlock_exit);
        // As `lock`'s: no Python code runs, and the acquires' leaf halves
        // take only a lock that needn't wait.
        for m in [&release, &is_owned, &locked, &count, &exit] {
            if let Object::Builtin(b) = m {
                crate::leaf_builtins::register(b);
            }
        }
        for m in [&acquire, &enter] {
            if let Object::Builtin(b) = m {
                crate::leaf_builtins::register_fast(b, rlock_try_acquire_leaf);
            }
        }
        for (name, m) in [
            ("__repr__", lock_method("__repr__", rlock_repr)),
            ("__enter__", enter),
            ("__exit__", exit),
            ("acquire", acquire),
            ("release", release),
            ("locked", locked),
            ("_is_owned", is_owned),
            (
                "_release_save",
                lock_method("_release_save", rlock_release_save),
            ),
            (
                "_acquire_restore",
                lock_method("_acquire_restore", rlock_acquire_restore),
            ),
            ("_recursion_count", count),
            (
                "_at_fork_reinit",
                lock_method("_at_fork_reinit", rlock_at_fork_reinit),
            ),
        ] {
            d.insert(DictKey(Object::from_static(name)), m);
        }
        let t = TypeObject::new_with_flags(
            "RLock",
            vec![crate::builtin_types::builtin_types().object_.clone()],
            d,
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .expect("rlock type");
        t.pure_new
            .set(Some(|_, args| args.is_empty().then(new_rlock_object)));
        *cell.borrow_mut() = Some(t.clone());
        t
    })
}

/// Build a Python-visible `lock` object backed by an `Arc<RealLock>`
/// (shared: lock state is observable from any thread that received a
/// clone of the `Object`).
fn allocate_lock(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(make_lock_object(Arc::new(RealLock::new())))
}

/// Public constructor so calling the `lock` type itself —
/// `threading.Lock`, which is `_thread.LockType` — yields a working
/// lock. CPython's `LockType()` constructs a fresh lock; the VM's
/// `instantiate` routes the builtin-type call here.
pub fn new_lock_object() -> Object {
    make_lock_object(Arc::new(RealLock::new()))
}

/// Public constructor for the `RLock` type (`_thread.RLockType`).
pub fn new_rlock_object() -> Object {
    make_rlock_object(Arc::new(RealRLock::new()))
}

/// An instance of `cls` holding `keeper` in its hidden slot.
fn lock_instance(cls: Rc<TypeObject>, keeper: Object) -> Object {
    let inst = Rc::new(PyInstance {
        class: crate::sync::RefCell::new(cls),
        dict: crate::inst_dict::InstDict::new(),
        native: crate::sync::OnceBox::new(),
        inline_values: crate::sync::Cell::new(true),
        slots: crate::sync::RefCell::new(crate::types::SlotStorage::from_layout(
            lock_layout().clone(),
            vec![keeper],
        )),
        hash_cache: crate::sync::CachedHash::new(None),
        finalize_ran: crate::sync::Cell::new(false),
        deferred: crate::sync::Cell::new(false),
        c_body: crate::types::CBody::default(),
        gc_slot: crate::gc_trace::GcSlot::new(),
    });
    Object::Instance(inst)
}

fn make_lock_object(lock: Arc<RealLock>) -> Object {
    lock_instance(lock_type(), keeper(LOCK_KEEPER, lock))
}

/// Build a Python-visible `RLock` object backed by an `Arc<RealRLock>`:
/// [`make_lock_object`]'s shape, reentrant for the owning thread.
fn make_rlock_object(rlock: Arc<RealRLock>) -> Object {
    lock_instance(rlock_type(), keeper(RLOCK_KEEPER, rlock))
}

fn parse_timeout(arg: Option<&Object>) -> Option<Duration> {
    match arg {
        None => None,
        Some(Object::Float(f)) => {
            if *f < 0.0 {
                None
            } else if !f.is_finite() || *f > TIMEOUT_MAX_SECS {
                // Saturate rather than panic in `Duration::from_secs_f64`;
                // callers that care reject these earlier with OverflowError.
                Some(Duration::from_secs(TIMEOUT_MAX_SECS as u64))
            } else {
                Some(Duration::from_secs_f64(*f))
            }
        }
        Some(Object::Int(i)) => {
            if *i < 0 {
                None
            } else {
                Some(Duration::from_secs(*i as u64))
            }
        }
        _ => None,
    }
}

/// Blocking `RealLock` acquire with CPython's GIL fast path.
///
/// CPython's `lock.acquire()` first tries the lock *without*
/// releasing the GIL (`PY_LOCK_ACQUIRED` on the uncontended path)
/// and only drops the GIL to block when the lock is genuinely
/// owned by another thread. Doing the same here is a large
/// throughput win: a `with lock:` over a momentarily-held mutex
/// (the dominant `queue`/`Condition` pattern) no longer forces a
/// GIL hand-off + context switch on every acquire.
#[inline]
fn lock_acquire_blocking(lock: &RealLock, me: u64) {
    if lock.try_acquire(me) {
        return;
    }
    let _ = acquire_contended(
        || lock.try_acquire(me),
        |w| lock.wait_free(w),
        |w| take_lock(lock, me, w),
        None,
        false,
    );
}

/// A contended acquire, as CPython's lock takes it: the GIL is released
/// only to wait for the lock to come free, and the lock is taken once the
/// GIL is back. A waiter that took the lock while the GIL holder ran on
/// would make that holder block at its next acquire of the same lock (a
/// `queue.Queue`'s mutex between a producer and a consumer), handing the
/// GIL over at every operation. With the GIL back first, the running
/// thread retakes a lock it released, and a woken waiter that finds it
/// taken waits again. A waiter that has waited [`HANDOFF_AFTER`] takes the
/// lock as soon as it comes free instead (`take_waiting`, with the GIL
/// released), as CPython's lock hands itself to a waiter of over a
/// millisecond: a holder that always has the lock when it yields the GIL
/// can't starve it, because a release with such a waiter keeps the lock
/// for it (see `RealLock::release`). `deadline` bounds the whole acquire (`false` when it
/// passes); `signals` waits in slices on the main thread, running pending
/// signal handlers between them (CPython's `EINTR` retry loop), and a
/// handler that raises abandons the acquire.
fn acquire_contended(
    try_take: impl Fn() -> bool,
    wait_free: impl Fn(Option<Duration>),
    take_waiting: impl Fn(Option<Duration>) -> bool,
    deadline: Option<Instant>,
    signals: bool,
) -> Result<bool, RuntimeError> {
    let start = Instant::now();
    loop {
        let mut wait = match deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return Ok(false);
                }
                Some(dl - now)
            }
            None => None,
        };
        if signals {
            wait = Some(wait.map_or(SIGNAL_POLL_SLICE, |w| w.min(SIGNAL_POLL_SLICE)));
        }
        if start.elapsed() >= HANDOFF_AFTER {
            if crate::gil::allow_threads_then(|| take_waiting(wait)) {
                return Ok(true);
            }
        } else {
            let turn = Some(wait.map_or(HANDOFF_AFTER, |w| w.min(HANDOFF_AFTER)));
            // (A turn that runs out goes on to take the lock in the same
            // wait: coming back for the GIL in between cost the waiter a
            // switch interval behind a busy holder.)
            let taken = crate::gil::allow_threads_then(|| {
                wait_free(turn);
                if start.elapsed() < HANDOFF_AFTER {
                    return false;
                }
                let mut left = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
                if signals {
                    left = Some(left.map_or(SIGNAL_POLL_SLICE, |w| w.min(SIGNAL_POLL_SLICE)));
                }
                take_waiting(left)
            });
            if taken || try_take() {
                return Ok(true);
            }
        }
        if signals {
            service_pending_signals()?;
        }
    }
}

/// How long a contended acquire waits for its turn before it takes the
/// lock as soon as it comes free (see [`acquire_contended`]).
const HANDOFF_AFTER: Duration = Duration::from_millis(5);

/// `lock`'s blocking acquire for `me`, bounded by `wait` (the waiting half
/// of a contended acquire past its hand-off point).
fn take_lock(lock: &RealLock, me: u64, wait: Option<Duration>) -> bool {
    match wait {
        Some(d) => lock.acquire_timeout(me, d),
        None => {
            lock.acquire(me);
            true
        }
    }
}

/// [`take_lock`] for a reentrant lock.
fn take_rlock(lock: &RealRLock, me: u64, wait: Option<Duration>) -> bool {
    match wait {
        Some(d) => lock.acquire_timeout(me, d),
        None => {
            lock.acquire(me);
            true
        }
    }
}

/// Slice length for the main thread's signal-interruptible wait. Short
/// enough that a tripped signal is serviced promptly (CPython relies on
/// the kernel's `EINTR`); long enough that the idle wakeup cost is
/// negligible.
const SIGNAL_POLL_SLICE: Duration = Duration::from_millis(20);

/// Run any pending OS-signal handlers on the main thread, propagating a
/// handler that raises. Called between wait slices of an interruptible
/// blocking acquire. No-op (and cheap) when nothing is tripped.
fn service_pending_signals() -> Result<(), RuntimeError> {
    if !crate::stdlib::signal_mod::signals_pending() {
        return Ok(());
    }
    if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: the interpreter pointer was published by the active
        // builtin call on this (main) thread and outlives this call.
        let interp = unsafe { &mut *ptr };
        interp.run_pending_signals_public()?;
    }
    Ok(())
}

/// Blocking `RealLock` acquire that stays responsive to signals on the
/// main thread (CPython's `EINTR` + `PyErr_CheckSignals` retry loop).
/// On a non-main thread — which never runs Python signal handlers — it
/// falls back to a plain blocking acquire. A signal handler that raises
/// abandons the acquire with that exception.
fn lock_acquire_interruptible(
    lock: &RealLock,
    me: u64,
    timeout: Option<Duration>,
) -> Result<bool, RuntimeError> {
    if lock.try_acquire(me) {
        return Ok(true);
    }
    acquire_contended(
        || lock.try_acquire(me),
        |w| lock.wait_free(w),
        |w| take_lock(lock, me, w),
        timeout.map(|d| Instant::now() + d),
        crate::gil::is_main_thread(),
    )
}

/// Reentrant counterpart to [`lock_acquire_interruptible`].
fn rlock_acquire_interruptible(
    lock: &RealRLock,
    me: u64,
    timeout: Option<Duration>,
) -> Result<bool, RuntimeError> {
    if lock.try_acquire(me) {
        return Ok(true);
    }
    acquire_contended(
        || lock.try_acquire(me),
        |w| lock.wait_free(me, w),
        |w| take_rlock(lock, me, w),
        timeout.map(|d| Instant::now() + d),
        crate::gil::is_main_thread(),
    )
}

/// Grace period a `join()` blocks normally before it begins running
/// finalization passes between waits. The overwhelmingly common case —
/// a worker that finishes promptly — acquires within the grace wait and
/// never pays any GC cost.
const JOIN_GC_GRACE: Duration = Duration::from_millis(50);
/// Upper bound on the back-off between finalization passes once a join is
/// genuinely stuck, so a permanently-blocked join (a real program bug)
/// collects at most ~10×/s rather than spinning.
const JOIN_GC_SLICE_MAX: Duration = Duration::from_millis(100);

/// Run one finalization pass on the current thread: fire the weakref
/// callbacks of any reference-count-dead, weakref-watched object (queueing
/// their callbacks), then invoke the queued weakref callbacks and `__del__`s
/// here.
///
/// This runs the cycle collector's **mark phase only** ([`fire_dead_weakrefs`]
/// (crate::gc_trace::fire_dead_weakrefs)): it reuses the accurate reachability
/// analysis to find a `del`'d, weakref-watched `ThreadPoolExecutor` and fire
/// its `weakref_cb`, but skips every destructive step (finalizer execution,
/// field clearing, untracking). A full cyclic mark-*sweep* run here is unsafe:
/// while a worker holds an in-flight `_WorkItem` in a frame the collector
/// can't see as a root, the sweep would clear that live object mid-use
/// (`_WorkItem` losing its `future`). The mark-only pass mis-colours the same
/// work item White but, touching no contents, leaves it intact — and a
/// `_WorkItem` has no weakref, so it is a no-op for this pass regardless.
fn join_finalization_pass() {
    crate::gc_trace::fire_dead_weakrefs();
    if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: the interpreter pointer was published by the active
        // `join()` builtin call on this thread and outlives this call.
        let interp = unsafe { &mut *ptr };
        interp.run_pending_finalizers();
    }
}

/// Block on a thread's `join_lock` until the target thread releases it,
/// running a finalization pass from this (otherwise-idle) thread between
/// waits once the grace period elapses. Returns `true` once acquired,
/// `false` on timeout.
///
/// RFC 0025/0040: with the heap `Arc`-rooted and shared across threads, a
/// value such as a `ThreadPoolExecutor` can become reference-count dead
/// while every thread is parked (its last drop racing a worker's transient
/// `executor = executor_reference()`), so no drop event observes its death
/// and the weakref callback that posts each worker's shutdown sentinel
/// never fires — `del executor; t.join()` would deadlock. CPython's
/// refcounting reclaims the executor at the `del`; we approximate that by
/// letting the joining thread drive a collection, which clears the dead
/// executor's weakrefs and runs `weakref_cb`
/// (`test_concurrent_futures.test_del_shutdown`).
fn join_wait_collecting(lock: &RealLock, me: u64, timeout: Option<Duration>) -> bool {
    if lock.try_acquire(me) {
        return true;
    }
    let deadline = timeout.map(|d| Instant::now() + d);
    // Grace wait — keeps the prompt-finish case GC-free.
    let grace = match deadline {
        Some(dl) => {
            let now = Instant::now();
            if now >= dl {
                return false;
            }
            (dl - now).min(JOIN_GC_GRACE)
        }
        None => JOIN_GC_GRACE,
    };
    if crate::gil::allow_threads_then(|| lock.acquire_timeout(me, grace)) {
        return true;
    }
    // Still blocked after the grace period: alternate finalization passes
    // with bounded, backing-off waits until the target releases.
    let mut slice = Duration::from_millis(1);
    loop {
        join_finalization_pass();
        let wait = match deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return false;
                }
                (dl - now).min(slice)
            }
            None => slice,
        };
        if crate::gil::allow_threads_then(|| lock.acquire_timeout(me, wait)) {
            return true;
        }
        slice = (slice * 2).min(JOIN_GC_SLICE_MAX);
    }
}

/// Reentrant counterpart to [`lock_acquire_blocking`]. A re-entrant
/// re-acquire by the owning thread (or an uncontended first
/// acquire) succeeds via `try_acquire` without touching the GIL;
/// only a foreign-owner wait drops it.
#[inline]
fn rlock_acquire_blocking(lock: &RealRLock, me: u64) {
    if lock.try_acquire(me) {
        return;
    }
    let _ = acquire_contended(
        || lock.try_acquire(me),
        |w| lock.wait_free(me, w),
        |w| take_rlock(lock, me, w),
        None,
        false,
    );
}

fn get_ident(_args: &[Object]) -> Result<Object, RuntimeError> {
    // RFC 0025: prefer the synthetic id assigned by
    // `start_new_thread` so `threading.Thread.ident` matches the
    // value the user observed at spawn time. Falls back to the
    // native OS thread id when no worker override is installed
    // (i.e. we're running on the main thread).
    Ok(Object::Int(
        crate::vm_singletons::current_worker_thread_id() as i64,
    ))
}

fn get_native_id(_args: &[Object]) -> Result<Object, RuntimeError> {
    // The kernel TID (not the `pthread_self` pointer): unique across
    // processes, so a spawned child's main thread reports a different
    // `native_id` than its parent (test_process_mainthread_native_id).
    Ok(Object::Int(crate::gil::current_os_native_id() as i64))
}

/// The stack size configured for new threads (0 = platform default).
/// We track it for round-trip fidelity; workers always reserve a
/// generous fixed stack regardless (see `spawn_python_worker`).
static STACK_SIZE: AtomicU64 = AtomicU64::new(0);

/// Minimum settable stack size, mirroring CPython's `THREAD_MIN_STACK`
/// floor below which `stack_size()` raises `ValueError`.
const THREAD_MIN_STACK: u64 = 32 * 1024;

fn stack_size(args: &[Object]) -> Result<Object, RuntimeError> {
    match args.first() {
        None | Some(Object::None) => Ok(Object::Int(STACK_SIZE.load(Ordering::Relaxed) as i64)),
        Some(Object::Int(n)) => {
            if *n < 0 {
                return Err(value_error("size must be 0 or a positive value"));
            }
            let size = *n as u64;
            if size != 0 && size < THREAD_MIN_STACK {
                return Err(value_error("size not valid: too small"));
            }
            // CPython returns the previous setting.
            let prev = STACK_SIZE.swap(size, Ordering::Relaxed);
            Ok(Object::Int(prev as i64))
        }
        _ => Err(type_error("stack_size expects an int")),
    }
}

/// `_thread.start_new_thread(func, args, kwargs=None)` — RFC 0025.
///
/// Spawns a real `std::thread` whose body:
///
/// 1. Forks the parent's [`crate::Interpreter`] into a worker
///    interpreter that shares the heap (`Object: Send + Sync`,
///    every container is `Arc<GilCell<…>>`) but owns a fresh
///    frame stack and exception stack.
/// 2. Acquires the process-wide GIL (`crate::gil::global_gil()`)
///    via `GilState::acquire`. Blocks until the parent thread
///    drops the GIL at the next periodic-yield tick.
/// 3. Invokes the target callable with the supplied positional
///    args (and `kwargs` dict, if provided) through
///    [`Interpreter::call_object`].
/// 4. Routes any uncaught exception through `threading.excepthook`
///    (silenced for `SystemExit`, per CPython).
/// 5. Marks the [`ThreadEntry`] as finished, releases the GIL,
///    and exits the OS thread.
///
/// The returned synthetic id is the value `_thread.get_ident()`
/// reports while the worker is alive.
fn start_new_thread(args: &[Object]) -> Result<Object, RuntimeError> {
    let func = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("start_new_thread() missing target"))?;
    let argv = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| Object::new_tuple(Vec::new()));
    let kwargs = args.get(2).cloned();
    // PEP 578: `(func, args, kwargs)` — kwargs is None when omitted.
    crate::stdlib::sys::audit_event(
        "_thread.start_new_thread",
        &[
            func.clone(),
            argv.clone(),
            kwargs.clone().unwrap_or(Object::None),
        ],
    )?;

    // Materialise positional args once on the parent thread (cheap
    // tuple-iteration), then move into the worker. `Object` is
    // `Send + Sync` after RFC 0025 so the move is sound.
    let positional: Vec<Object> = match &argv {
        Object::Tuple(items) => items.iter().cloned().collect(),
        Object::List(items) => items.borrow().iter().cloned().collect(),
        Object::None => Vec::new(),
        _ => {
            return Err(type_error("start_new_thread(): args must be a tuple"));
        }
    };
    let kwargs_pairs: Vec<(String, Object)> = match kwargs {
        None | Some(Object::None) => Vec::new(),
        Some(Object::Dict(d)) => {
            let d = d.borrow();
            d.iter()
                .filter_map(|(k, v)| match &k.0 {
                    Object::Str(s) => Some((s.as_ref().to_owned(), v.clone())),
                    _ => None,
                })
                .collect()
        }
        Some(_) => {
            return Err(type_error("start_new_thread(): kwargs must be a dict"));
        }
    };

    // (A daemon, as in CPython: the exit doesn't wait for it, whether or not
    // `threading` was imported.)
    let synth_id = spawn_python_worker(func, positional, kwargs_pairs, true, None)?;
    Ok(Object::Int(synth_id as i64))
}

/// Workers spawned whose OS threads haven't been joined yet (see
/// [`reap_workers`]).
static UNREAPED_WORKERS: AtomicUsize = AtomicUsize::new(0);

/// After a `join()` saw worker `ident` finish: join the OS threads of it
/// and of every other worker that has finished (each is past its last
/// touch of an object, and its thread-local destructors run before the OS
/// join returns), with the GIL released. Once no worker is left, the
/// joining thread is the only one, and the single-thread bias comes back
/// (see [`crate::sync::restore_bias`]): a program that ran threads for a
/// while runs as fast afterwards as one that never did.
fn reap_workers(ident: u64) {
    let (handles, n) = thread_registry().take_finished_handles(ident);
    if n == 0 {
        return;
    }
    // (A thread run on a pooled OS thread has no handle: it marked
    // itself finished holding the GIL, which it gave up before parking,
    // and this thread holds it now.)
    if !handles.is_empty() {
        crate::gil::allow_threads_then(|| {
            for h in handles {
                let _ = h.join();
            }
        });
    }
    if UNREAPED_WORKERS.fetch_sub(n, Ordering::SeqCst) == n {
        crate::sync::restore_bias(crate::gil::current_thread_id());
    }
}

/// One Python thread's run: what [`spawn_python_worker`] hands a fresh OS
/// thread or a parked one (see [`ParkedWorker`]).
struct WorkerJob {
    func: Object,
    positional: Vec<Object>,
    kwargs_pairs: Vec<(String, Object)>,
    daemon: bool,
    synth_id: u64,
    /// The spawning thread's interpreter, forked for this thread.
    parent_fork: Option<crate::Interpreter>,
    join_lock: Arc<RealLock>,
    handle_state: Option<Arc<ThreadHandleState>>,
    entry: Arc<ThreadEntry>,
}

/// An OS thread that runs Python threads one after another, parked
/// between them: starting a thread on one skips the OS thread's creation
/// and teardown (its stack, its thread-locals, the allocator's per-thread
/// heap, the VM's per-thread records), which cost more than CPython's
/// whole thread start.
///
/// (Its lock and condition are `std`'s, not `parking_lot`'s: a thread
/// parked in `parking_lot`'s process-wide wait table at a `fork(2)` stays
/// queued there in the child, where glibc gives its stack to the child's
/// next thread, whose own entry at the same address then makes the
/// queue a cycle that the next lock release walks forever.)
struct ParkedWorker {
    job: std::sync::Mutex<Option<Box<WorkerJob>>>,
    wake: std::sync::Condvar,
    /// [`POOL_GENERATION`] when the thread started.
    generation: u64,
}

impl ParkedWorker {
    fn give(&self, job: Box<WorkerJob>) {
        *self
            .job
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(job);
        self.wake.notify_one();
    }

    fn wait(&self) -> Box<WorkerJob> {
        let mut slot = self
            .job
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(job) = slot.take() {
                return job;
            }
            slot = self
                .wake
                .wait(slot)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// The parked workers, the warmest last (behind `std`'s lock, as
/// [`ParkedWorker`]'s are).
static IDLE_WORKERS: std::sync::Mutex<Vec<Arc<ParkedWorker>>> = std::sync::Mutex::new(Vec::new());

/// [`IDLE_WORKERS`], locked.
fn idle_workers() -> std::sync::MutexGuard<'static, Vec<Arc<ParkedWorker>>> {
    IDLE_WORKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Advanced in a `fork(2)` child, which pools no thread (see
/// [`pool_allowed`]): a pooled thread that started before (the one that
/// forked, the child's only thread) leaves the pool when its Python thread
/// ends, as an unpooled thread would, or the child would never exit.
static POOL_GENERATION: AtomicU64 = AtomicU64::new(0);

/// OS threads that park between Python threads, running or parked: they
/// never exit (a parked one touches no object, holds no lock and doesn't
/// count as a thread of the program; see [`pooled_os_threads`]).
static POOLED_THREADS: AtomicUsize = AtomicUsize::new(0);

/// At most this many OS threads park between Python threads; a thread
/// started while all of them run gets an OS thread of its own, which
/// exits with it.
const POOL_MAX: usize = 8;

/// OS threads parked between Python threads (for `os.fork()`'s
/// multi-threaded check, which counts OS threads): a pooled thread running
/// a Python thread counts as any thread does. (A finished thread parks
/// before its joiner wakes.)
pub(crate) fn pooled_os_threads() -> usize {
    idle_workers().len()
}

/// Whether a Python thread may run on a pooled OS thread: not with
/// free-threading (where a parked thread's teardown and reuse aren't
/// ordered by the GIL), not once C-API code ran (its per-thread state,
/// `PyThreadState` and TSS values, has no reset), not in a `fork(2)`
/// child (whose process ends when its last thread does, the thread that
/// forked having no initial thread to return to), nor under
/// `WEAVEPY_THREAD_POOL=0`.
fn pool_allowed() -> bool {
    static ENV: OnceLock<bool> = OnceLock::new();
    *ENV.get_or_init(|| std::env::var_os("WEAVEPY_THREAD_POOL").is_none_or(|v| v != "0"))
        && POOL_GENERATION.load(Ordering::Acquire) == 0
        && !crate::gil::free_threading_enabled()
        && !crate::ext_loader::capi_used()
}

/// The per-thread state a finished Python thread leaves in this OS
/// thread's thread-locals that a new thread doesn't have: dropped here,
/// with the GIL and the thread's interpreter still live, whether the OS
/// thread exits or runs another Python thread.
fn reset_python_thread_state() {
    super::contextvars_native::reset_thread();
    crate::trace::reset_thread();
    super::asyncio_mod::reset_thread();
    super::sys::reset_thread();
    super::tracemalloc_real::reset_thread();
    super::gc_mod::reset_thread();
    super::ctypes_native::reset_thread();
}

/// In a `fork(2)` child: the parent's parked workers didn't survive, and
/// the pool's lock may have been held by one of them at the fork.
fn reset_pool_after_fork_in_child() {
    // SAFETY: the sole surviving thread after the fork; the old vector (and
    // whatever lock state it was copied in) is abandoned, not dropped.
    unsafe {
        std::ptr::write(
            std::ptr::addr_of!(IDLE_WORKERS).cast_mut(),
            std::sync::Mutex::new(Vec::new()),
        );
    }
    POOLED_THREADS.store(0, Ordering::Release);
    POOL_GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Spawn one Python worker on a real OS thread. Shared by
/// `_thread.start_new_thread` (fire-and-forget) and
/// `_thread.start_joinable_thread` (RFC 0039 — returns a handle the
/// caller can `join()`). When `handle_state` is `Some`, the worker
/// shares its join lock with the handle and marks the handle done on
/// exit so `_ThreadHandle.join()` / `.is_done()` observe completion.
fn spawn_python_worker(
    func: Object,
    positional: Vec<Object>,
    kwargs_pairs: Vec<(String, Object)>,
    daemon: bool,
    handle_state: Option<Arc<ThreadHandleState>>,
) -> Result<u64, RuntimeError> {
    // CPython's `thread_PyThread_start_new_thread` refuses to spawn once
    // the interpreter is tearing down (`Py_IsFinalizing()`), so a thread
    // started from a `__del__`/atexit during shutdown raises rather than
    // running on a half-dead runtime.
    if crate::vm_singletons::is_finalizing() {
        return Err(runtime_error(
            "can't create new thread at interpreter shutdown",
        ));
    }
    let synth_id = NEXT_IDENT.fetch_add(1, Ordering::AcqRel);
    let thread_name = format!("Thread-{}", synth_id);

    // PEP 684 attribution: a thread belongs to the interpreter that
    // spawned it, so fork the *spawning thread's* live interpreter for
    // the worker — not the global seed. The seed is "most recent
    // `Interpreter::new()` wins", which a real sub-interpreter
    // (`_interpreters.create`, `run_in_subinterp`) silently replaces;
    // forking the seed then hands main-interpreter workers the sub's
    // module cache (test_threading.test_foreign_thread regression) and
    // mis-attributes `pending_identify` probes (test_capi.test_misc
    // TestPendingCalls.test_isolated_subinterpreter).
    let parent_fork = crate::vm_singletons::current_interpreter_ptr()
        // SAFETY: the pointer is published by a VM frame live on this
        // thread, and the GIL (held here) keeps the fork exclusive.
        .map(|p| unsafe { (*p).fork_for_thread() });

    // The handle (if any) shares the join lock the worker releases on
    // exit, so `_ThreadHandle.join()` blocks until the target returns.
    // Pre-acquire on the parent thread's behalf.
    let join_lock = handle_state
        .as_ref()
        .map(|hs| hs.join_lock.clone())
        .unwrap_or_else(|| Arc::new(RealLock::new()));
    join_lock.acquire(synth_id);
    if let Some(hs) = &handle_state {
        hs.ident.store(synth_id, Ordering::Release);
    }

    // Registered before the worker can run, so `threading.enumerate()`
    // and `Thread.is_alive()` see the entry it marks started and
    // finished.
    let entry = Arc::new(ThreadEntry::new(synth_id, thread_name, daemon, None));
    entry.attach_join_lock(join_lock.clone());
    let registry = thread_registry();
    registry.register(entry.clone());

    // The worker takes the GIL before its first touch of an object and
    // keeps it through its last (its thread-local destructors included),
    // so reference counts stay plain when the spawner holds it as well.
    crate::sync::note_worker_spawn(crate::gil::current_thread_holds_gil());
    UNREAPED_WORKERS.fetch_add(1, Ordering::SeqCst);
    let job = Box::new(WorkerJob {
        func,
        positional,
        kwargs_pairs,
        daemon,
        synth_id,
        parent_fork,
        join_lock,
        handle_state,
        entry: entry.clone(),
    });

    let pooled = pool_allowed();
    if pooled {
        let parked = idle_workers().pop();
        if let Some(parked) = parked {
            parked.give(job);
            return Ok(synth_id);
        }
    }
    // A new OS thread: one that parks between Python threads while the
    // pool has room, else one that exits with this one.
    let park = (pooled && POOLED_THREADS.fetch_add(1, Ordering::AcqRel) < POOL_MAX).then(|| {
        Arc::new(ParkedWorker {
            job: std::sync::Mutex::new(None),
            wake: std::sync::Condvar::new(),
            generation: POOL_GENERATION.load(Ordering::Acquire),
        })
    });
    if pooled && park.is_none() {
        POOLED_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
    let parks = park.is_some();
    // RFC 0039 (WS2/WS3): the per-worker reserve used to be 1 GiB,
    // matching the main thread. That made `test_queue`-style fan-outs
    // (CPython's `bigmemtest(size=50)` spawns 100 workers) fail with
    // `pthread_create: EAGAIN` — 100 x 1 GiB of stack address space is
    // more than the OS will hand out.
    //
    // The reserve doesn't bound recursion depth anyway: every activation
    // runs under `stacker::maybe_grow` (see `run_until_yield_or_return`),
    // which allocates fresh 8 MiB stack segments on demand, so
    // `sys.setrecursionlimit` — not the initial reserve — is what bounds
    // deep recursion. A 64 MiB starting reserve keeps early-startup
    // segment churn low while letting hundreds of workers coexist.
    const WORKER_STACK_BYTES: usize = 64 * 1024 * 1024; // 64 MiB
    let spawned = std::thread::Builder::new()
        .name(format!("weavepy-worker-{}", synth_id))
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || worker_thread(job, park));
    match spawned {
        // A pooled thread is never joined: it parks instead of exiting.
        Ok(handle) if !parks => *entry.handle.lock() = Some(handle),
        Ok(_) => {}
        Err(e) => {
            if parks {
                POOLED_THREADS.fetch_sub(1, Ordering::AcqRel);
            }
            registry.unregister(synth_id);
            UNREAPED_WORKERS.fetch_sub(1, Ordering::SeqCst);
            return Err(runtime_error(format!("failed to spawn thread: {}", e)));
        }
    }
    Ok(synth_id)
}

/// A worker OS thread's body: runs `job`, and with `park` (a pooled
/// thread) waits for the next one with the GIL released after each.
fn worker_thread(mut job: Box<WorkerJob>, park: Option<Arc<ParkedWorker>>) {
    // (First, so that it is this thread's last thread-local to go: see
    // the end of `run_worker_job`.)
    crate::gil::arm_guard_stack();
    crate::sync::note_vm_worker();
    start_worker_job(&job);
    // Acquire the process-wide GIL before touching any Python state --
    // building the worker's interpreter included (a fresh one, or a fork
    // of the seed, populates and clones objects a peer's collection may
    // be reading). Push onto the shared [`crate::gil::push_gil_guard`]
    // stack so any builtin we call (e.g. `lock.acquire()`) can drop the
    // GIL via `allow_threads_then` for the duration of the blocking
    // section, then re-acquire on return.
    crate::gil::push_gil_guard(crate::gil::global_gil().acquire());
    loop {
        let (join_lock, reusable) = run_worker_job(job);
        let park = match &park {
            // A fork's child counts no thread from before it.
            Some(park) if park.generation != POOL_GENERATION.load(Ordering::Acquire) => None,
            Some(park) if reusable && pool_allowed() => Some(park),
            // A thread whose state may not have been reset (a panic, a
            // sub-interpreter left entered, C-API code) leaves the pool.
            Some(_) => {
                POOLED_THREADS.fetch_sub(1, Ordering::AcqRel);
                None
            }
            None => None,
        };
        let Some(park) = park else {
            // The guard stays on this thread's stack, and the GIL with
            // it, until the thread's last thread-local is destroyed (the
            // stack itself, armed first above): the caches its other
            // thread-locals hold are objects, and their destructors run
            // after this body returns. A joiner waits on the join lock
            // with the GIL released and takes the GIL back once this
            // thread is gone, so it finds the handle done either way:
            // it is marked *before* the lock is released here.
            let _ = join_lock.release();
            return;
        };
        // Parked with the GIL released: past its last touch of an object
        // until the next job, which a spawner holding the GIL hands over.
        // The joiner, woken by the join lock, finds the GIL free. (The
        // seed's type registry first: giving up the GIL reads one, and
        // would build a registry of its own without it.)
        crate::vm_singletons::install_seed_builtin_types();
        job = crate::gil::allow_threads_then(|| {
            idle_workers().push(park.clone());
            let _ = join_lock.release();
            let job = park.wait();
            start_worker_job(&job);
            job
        });
    }
}

/// A job's start on its OS thread, before the GIL is taken: the ids
/// `_thread.get_ident()` and `signal.pthread_kill` see.
fn start_worker_job(job: &WorkerJob) {
    crate::vm_singletons::install_worker_thread_id(job.synth_id);
    // RFC 0040 WS4: record this worker's pthread_t so
    // `signal.pthread_kill(ident, sig)` can target it.
    #[cfg(unix)]
    super::signal_mod::register_current_thread_pthread(job.synth_id);
    job.entry.mark_started();
}

/// Run one Python thread with the GIL held, and settle everything it
/// leaves on this OS thread; the GIL stays held. Returns the join lock
/// to release (the thread's handle is marked done already), and whether
/// the OS thread may run another Python thread: nothing panicked (a
/// reentrancy flag may be left set) and no sub-interpreter is left
/// entered.
fn run_worker_job(job: Box<WorkerJob>) -> (Arc<RealLock>, bool) {
    let WorkerJob {
        func: worker_func,
        positional,
        kwargs_pairs,
        daemon,
        synth_id,
        parent_fork,
        join_lock,
        handle_state: worker_handle,
        entry,
    } = *job;
    // The registry this OS thread holds from a Python thread it ran
    // before (or adopted while parked) may not be the one this job's
    // interpreter uses: start from none, as a new thread does.
    crate::builtin_types::clear_thread_type_registry();
    let mut worker_interp = match parent_fork {
        Some(fork) => {
            // Forked on the spawning thread; still install the
            // shared built-in type registry on *this* thread so
            // class statements the worker executes see the same
            // `TypeObject`s as the parent.
            crate::vm_singletons::install_seed_builtin_types();
            fork
        }
        None => match crate::vm_singletons::snapshot_interpreter() {
            Some(snap) => snap,
            None => crate::Interpreter::new(),
        },
    };
    let call_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        worker_interp.call_object(worker_func.clone(), &positional, &kwargs_pairs)
    }));
    let mut reusable = call_result.is_ok();
    match call_result {
        Ok(Err(err)) => {
            if !is_system_exit(&err) {
                // CPython's low-level `thread_run` routes an
                // uncaught worker exception through
                // `PyErr_FormatUnraisable("Exception ignored in
                // thread started by %R", func)` — i.e.
                // `sys.unraisablehook` with a `None` object, not
                // `threading.excepthook` (that's the high-level
                // `Thread._bootstrap`'s job, handled in Python).
                let func_repr = worker_interp
                    .repr_object(&worker_func)
                    .unwrap_or_else(|_| "<function>".to_owned());
                let err_msg = format!("Exception ignored in thread started by {func_repr}");
                worker_interp.write_unraisable_msg(&err, &Object::None, &err_msg, Some(&err_msg));
            }
        }
        Ok(Ok(_)) => {}
        Err(payload) => {
            let msg = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("<non-string panic payload>");
            eprintln!("FATAL: panic in thread {}: {msg}", entry.name);
        }
    }
    // CPython deletes the terminating thread's tstate dict here,
    // which drops that thread's slot in every `_thread._local`.
    // Emulate it while we still hold the GIL so a foreign thread's
    // `threading._DummyThread` is removed from `threading._active`
    // (test_threading.test_foreign_thread). A panicking finalizer
    // must not abort the worker, so isolate it.
    reusable &= std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        worker_interp.run_thread_local_death_cleanup(synth_id as i64);
    }))
    .is_ok();
    // Release the target and its arguments, then run the
    // `__del__`s and weakref callbacks this worker queued on its
    // *thread-local* pending queue — the target function's death
    // included (test_thread.test__count waits on its weakref
    // callback). A blocked pool handler thread — `_handle_results`
    // parked in `outqueue.get()` — never reaches an eval-loop tick
    // to drain its own queue, so without this flush an object whose
    // last reference died on that thread would be freed with its
    // `__del__` skipped. Drain while the GIL and the worker
    // interpreter are both still live; isolate panics.
    drop(worker_func);
    drop(positional);
    drop(kwargs_pairs);
    reusable &= std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        reset_python_thread_state();
        worker_interp.run_pending_finalizers();
    }))
    .is_ok();
    // Reap greenlets bound to this thread (the registry is
    // process-global since RFC 0072 WS2 so unstarted greenlets can
    // be adopted cross-thread; bodies bound here must be dropped
    // while the GIL is still held — their frames/contexts pin
    // Python objects).
    reusable &= std::panic::catch_unwind(std::panic::AssertUnwindSafe(
        super::greenlet_native::on_thread_teardown,
    ))
    .is_ok();
    super::greenlet_native::reset_thread();
    // Release this worker's interpreter *while the GIL is still
    // held*. Its snapshot pins a large shared object graph, and
    // dropping it after the GIL is gone lets its `Arc` decrements
    // race a peer thread's in-flight mark phase — which
    // intermittently classified the peer's *live* suspended
    // generators as garbage and closed them mid-`for` loop
    // (test_threading.test_foreign_thread's `wait_threads_exit`).
    drop(worker_interp);
    crate::vm_singletons::clear_thread_python_tls();
    #[cfg(unix)]
    super::signal_mod::unregister_thread_pthread(synth_id);
    crate::vm_singletons::clear_worker_thread_id();
    // A daemon thread that reaches this point during interpreter
    // finalization was forced out by the dispatch loop (CPython's
    // `tstate_must_exit`: it would hang forever in `take_gil` and
    // never run its handle's `set_done`). Keep the handle "running"
    // so `Thread.is_alive()` stays true and `join()` raises
    // `PythonFinalizationError`, as CPython 3.14 reports
    // (test_threading.test_join_daemon_thread_in_finalization).
    if let Some(hs) = &worker_handle {
        if !(daemon && crate::vm_singletons::is_finalizing()) {
            hs.done.store(true, Ordering::Release);
        }
    }
    entry.mark_finished();
    (
        join_lock,
        reusable && !super::interpreters_mod::thread_in_subinterpreter(),
    )
}

std::thread_local! {
    /// `_thread.get_ident()` on this OS thread, which C made.
    static FOREIGN_IDENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Run `f` with an interpreter for the calling OS thread, one that C made
/// and that no Python code runs on, and settle everything it leaves here:
/// what CPython's `PyGILState_Ensure` and `PyGILState_Release` do around a
/// callback from such a thread. The caller holds the GIL.
pub(crate) fn on_foreign_thread<R>(f: impl FnOnce(&mut crate::Interpreter) -> R) -> R {
    let ident = FOREIGN_IDENT.with(|c| {
        if c.get() == 0 {
            c.set(NEXT_IDENT.fetch_add(1, Ordering::AcqRel));
        }
        c.get()
    });
    crate::builtin_types::clear_thread_type_registry();
    crate::vm_singletons::install_worker_thread_id(ident);
    let mut interp = crate::vm_singletons::snapshot_interpreter().unwrap_or_default();
    let result = f(&mut interp);
    interp.run_thread_local_death_cleanup(ident as i64);
    reset_python_thread_state();
    interp.run_pending_finalizers();
    super::greenlet_native::on_thread_teardown();
    super::greenlet_native::reset_thread();
    drop(interp);
    crate::vm_singletons::clear_thread_python_tls();
    crate::vm_singletons::clear_worker_thread_id();
    result
}

/// `True` if `err` is a `SystemExit`-shaped Python exception.
/// CPython silences `SystemExit` in worker threads (the main
/// thread is the only one that exits the process on the
/// exception).
fn is_system_exit(err: &RuntimeError) -> bool {
    let RuntimeError::PyException(exc) = err else {
        return false;
    };
    matches!(&exc.instance, Object::Instance(inst) if inst.cls().name == "SystemExit")
}

/// `_thread.exit()` (alias `exit_thread`) — synonymous with raising
/// `SystemExit` with no arguments. In a worker thread the spawn shim
/// swallows it (CPython only the main thread terminates the process); on
/// the main thread it propagates like `sys.exit()`.
fn thread_exit(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(silent_system_exit())
}

/// A bare `SystemExit()` (code `None`, empty `args`) — the exception the
/// thread machinery treats as a silent thread termination: the spawn shim
/// skips the unraisable hook for it and `threading.excepthook` ignores it.
/// Also used by the dispatch loop to kill daemon threads once interpreter
/// finalization begins (CPython's `tstate_must_exit`).
pub(crate) fn silent_system_exit() -> RuntimeError {
    let inst = crate::builtin_types::make_exception_with_class(
        crate::builtin_types::builtin_types().system_exit.clone(),
        "",
    );
    if let Object::Instance(inst_rc) = &inst {
        inst_rc.slot_set("code", Object::None);
        inst_rc.slot_set("args", Object::new_tuple_array([]));
    }
    RuntimeError::PyException(crate::error::PyException::new(inst))
}

fn interrupt_main(args: &[Object]) -> Result<Object, RuntimeError> {
    // CPython's `_thread.interrupt_main(signum=SIGINT)` simulates a
    // signal arriving on the main thread: it trips `signum`, and the
    // main thread runs that signal's handler from its dispatch loop
    // (`PyErr_CheckSignals`). For SIGINT's startup handler that means a
    // `KeyboardInterrupt`; a user-installed handler runs instead; an
    // ignored / default-disposition signal is a no-op. Out-of-range
    // signal numbers raise `ValueError`, matching CPython.
    let signum = match args.first() {
        None => 2, // SIGINT
        // `as_i64` accepts `int`, `bool`, and int subclasses (e.g. the
        // `signal.Signals` IntEnum that `test_interrupt_main_noerror` passes),
        // matching CPython's Argument Clinic `int` converter.
        Some(o) => o.as_i64().ok_or_else(|| {
            type_error("interrupt_main() argument must be an int, not a different type")
        })? as i32,
    };
    if signum < 1 || signum >= crate::stdlib::signal_mod::nsig() {
        return Err(value_error("signal number out of range"));
    }
    // gh-102397: `interrupt_main()` racing with interpreter finalization
    // (e.g. from a `__del__` running during shutdown) can't reliably
    // deliver the signal — the main eval loop is tearing down. CPython
    // raises `OSError: Signal N ignored due to race condition` rather
    // than silently dropping it (test_signal.test__thread_interrupt_main).
    if crate::vm_singletons::is_finalizing() {
        return Err(crate::error::os_error(format!(
            "Signal {signum} ignored due to race condition"
        )));
    }
    crate::stdlib::signal_mod::trip_signal(signum);
    Ok(Object::None)
}

fn set_sentinel(_args: &[Object]) -> Result<Object, RuntimeError> {
    let lock = Arc::new(RealLock::new());
    lock.acquire(crate::gil::current_thread_id());
    SENTINEL_LOCK.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(RealLock::new()));
    });
    Ok(make_lock_object(lock))
}

fn count(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Int(thread_registry().running_count() as i64))
}

// ---------------------------------------------------------------------------
// RFC 0039 (WS1/WS2): handle-based thread API used by the verbatim
// CPython 3.13 `threading.py` port.
// ---------------------------------------------------------------------------

/// `_thread.daemon_threads_allowed()` — consults the current
/// interpreter's PEP 684 feature flags (`Py_RTFLAGS_DAEMON_THREADS`):
/// isolated sub-interpreters created without `allow_daemon_threads`
/// forbid them (test__interpreters RunStringTests
/// test_create_daemon_thread), while the main interpreter's defaults
/// always allow.
fn daemon_threads_allowed(_args: &[Object]) -> Result<Object, RuntimeError> {
    let allowed = match crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: published by the enclosing VM dispatch frame on this
        // thread; the GIL keeps the access exclusive.
        Some(p) => (unsafe { (*p).interp_settings().0 } & (1 << 11)) != 0,
        None => true,
    };
    Ok(Object::Bool(allowed))
}

/// `_thread._is_main_interpreter()` — WeavePy runs a single
/// interpreter, so this is always true.
fn is_main_interpreter(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(true))
}

/// The ident `get_ident()` reports on the main OS thread (no worker
/// override installed → the native id).
fn main_thread_ident_now() -> u64 {
    crate::vm_singletons::current_worker_thread_id()
}

/// The ident of the runtime's main thread. Seeded the first time `_thread` is
/// imported (on the main OS thread) and re-seeded in a `fork(2)` child, where
/// the forking thread becomes the new main thread — CPython's
/// `_get_main_thread_ident()` tracks the runtime's *current* main thread, so a
/// frozen value would mislead `threading._after_fork` when the fork happens off
/// a non-main thread (`test_main_thread_after_fork_from_foreign_thread`).
/// `0` means "not yet seeded".
static MAIN_THREAD_IDENT: AtomicU64 = AtomicU64::new(0);

/// `_thread._get_main_thread_ident()`.
fn get_main_thread_ident(_args: &[Object]) -> Result<Object, RuntimeError> {
    let id = match MAIN_THREAD_IDENT.load(Ordering::Acquire) {
        0 => main_thread_ident_now(),
        id => id,
    };
    Ok(Object::Int(id as i64))
}

/// Re-seed the main-thread ident after `fork(2)`: the lone surviving (forking)
/// thread is the child's main thread, and mark every *other* thread's handle
/// done — those threads vanished in the fork, so `_ThreadHandle.is_done()`
/// (hence `threading.Thread.is_alive()`) must report them dead. This is
/// WeavePy's analogue of CPython's `_PyThread_AfterFork`
/// (`test_threading.test_is_alive_after_fork`).
pub fn after_fork_in_child() {
    reset_pool_after_fork_in_child();
    let surviving = main_thread_ident_now();
    MAIN_THREAD_IDENT.store(surviving, Ordering::Release);
    for state in handle_registry()
        .lock()
        .values()
        .filter_map(std::sync::Weak::upgrade)
    {
        let id = state.ident.load(Ordering::Acquire);
        // ident 0 = an unstarted handle; leave it. The surviving thread's own
        // handle stays alive; everything else is now dead.
        if id != 0 && id != surviving {
            state.done.store(true, Ordering::Release);
        }
    }
}

/// `_thread._shutdown()` — block (GIL released) until every non-daemon
/// thread has finished, mirroring CPython's `Py_Main` shutdown join.
fn thread_shutdown(_args: &[Object]) -> Result<Object, RuntimeError> {
    crate::gil::allow_threads_then(|| {
        thread_registry().join_non_daemon();
    });
    Ok(Object::None)
}

/// Shared state behind a `_thread._ThreadHandle`. The worker flips
/// `done` and releases `join_lock` on exit; `join()` blocks on the
/// lock and `is_done()` reads the flag.
struct ThreadHandleState {
    ident: AtomicU64,
    done: AtomicBool,
    join_lock: Arc<RealLock>,
}

/// Process-wide registry mapping a handle id (stashed in the handle's
/// instance dict as `_wp_hid`) to its shared state, so
/// `start_joinable_thread` can wire a worker to a pre-constructed
/// handle.
/// Every live handle's state by its `_wp_hid`. The handle object's own
/// methods hold the state; the registry holds it weakly, so a handle that
/// dies (with its `threading.Thread`) leaves nothing behind but an entry
/// the next registration's sweep drops.
fn handle_registry() -> &'static parking_lot::Mutex<HashMap<u64, std::sync::Weak<ThreadHandleState>>>
{
    static REG: OnceLock<parking_lot::Mutex<HashMap<u64, std::sync::Weak<ThreadHandleState>>>> =
        OnceLock::new();
    REG.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

/// Register `state` under `hid`, first sweeping out the entries of dead
/// handles once the registry has doubled since the last sweep.
fn register_handle(hid: u64, state: &Arc<ThreadHandleState>) {
    static SWEEP_AT: AtomicUsize = AtomicUsize::new(64);
    let mut reg = handle_registry().lock();
    if reg.len() >= SWEEP_AT.load(Ordering::Relaxed) {
        reg.retain(|_, w| w.strong_count() > 0);
        SWEEP_AT.store((reg.len() * 2).max(64), Ordering::Relaxed);
    }
    reg.insert(hid, Arc::downgrade(state));
}

static NEXT_HANDLE_ID: AtomicU64 = AtomicU64::new(1);

fn thread_handle_type() -> Rc<TypeObject> {
    THREAD_HANDLE_TYPE.with(|cell| {
        if let Some(t) = cell.borrow().clone() {
            return t;
        }
        let t = TypeObject::new_with_flags(
            "_ThreadHandle",
            vec![crate::builtin_types::builtin_types().object_.clone()],
            DictData::default(),
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .expect("_ThreadHandle type");
        *cell.borrow_mut() = Some(t.clone());
        t
    })
}

/// Build a Python-visible `_ThreadHandle` instance around `state`.
/// Methods (`is_done`, `join`, `_set_done`) capture the shared state;
/// the `_wp_hid` entry lets `start_joinable_thread` recover the state
/// from a handle the caller pre-created.
fn make_thread_handle_object(state: Arc<ThreadHandleState>, ident: Object) -> Object {
    let hid = NEXT_HANDLE_ID.fetch_add(1, Ordering::AcqRel);
    register_handle(hid, &state);

    let dict = Rc::new(RefCell::new(DictData::default()));

    let is_done_state = state.clone();
    let is_done = move |_args: &[Object]| -> Result<Object, RuntimeError> {
        Ok(Object::Bool(is_done_state.done.load(Ordering::Acquire)))
    };

    let join_state = state.clone();
    let join = move |args: &[Object]| -> Result<Object, RuntimeError> {
        // A zero ident means the handle was never handed to
        // `start_joinable_thread`. CPython raises rather than block.
        let ident = join_state.ident.load(Ordering::Acquire);
        if ident == 0 {
            return Err(runtime_error("thread not started"));
        }
        if join_state.done.load(Ordering::Acquire) {
            reap_workers(ident);
            return Ok(Object::None);
        }
        // Joining a thread from itself would deadlock; CPython's handle
        // raises instead (`RuntimeError: Cannot join current thread`).
        // The handle ident lives in the synthetic id space, which is
        // what `current_worker_thread_id()` reports.
        if ident == crate::vm_singletons::current_worker_thread_id() {
            return Err(runtime_error("Cannot join current thread"));
        }
        // gh-123940 (CPython 3.14): a thread still running once
        // finalization has begun was forced to exit and will never signal
        // its handle; joining it would block forever.
        if crate::vm_singletons::is_finalizing() {
            return Err(RuntimeError::PyException(crate::error::PyException::new(
                crate::builtin_types::make_exception_with_class(
                    crate::builtin_types::builtin_types()
                        .python_finalization_error
                        .clone(),
                    "cannot join thread at interpreter shutdown",
                ),
            )));
        }
        let me = crate::gil::current_thread_id();
        // `threading.Thread.join` clamps the timeout to >= 0 before it
        // reaches us, so `None`/absent means "block forever".
        match args.first() {
            None | Some(Object::None) => {
                if join_wait_collecting(&join_state.join_lock, me, None) {
                    let _ = join_state.join_lock.release();
                }
            }
            other => match parse_timeout(other) {
                Some(Duration::ZERO) => {
                    if join_state.join_lock.try_acquire(me) {
                        let _ = join_state.join_lock.release();
                    }
                }
                Some(d) => {
                    if join_wait_collecting(&join_state.join_lock, me, Some(d)) {
                        let _ = join_state.join_lock.release();
                    }
                }
                None => {
                    if join_wait_collecting(&join_state.join_lock, me, None) {
                        let _ = join_state.join_lock.release();
                    }
                }
            },
        }
        if join_state.done.load(Ordering::Acquire) {
            reap_workers(ident);
        }
        Ok(Object::None)
    };

    let set_done_state = state.clone();
    let set_done = move |_args: &[Object]| -> Result<Object, RuntimeError> {
        if set_done_state.ident.load(Ordering::Acquire) == 0 {
            return Err(runtime_error("thread not started"));
        }
        set_done_state.done.store(true, Ordering::Release);
        let _ = set_done_state.join_lock.release();
        Ok(Object::None)
    };

    {
        let mut d = dict.borrow_mut();
        d.insert(DictKey(Object::from_static("ident")), ident);
        d.insert(
            DictKey(Object::from_static("_wp_hid")),
            Object::Int(hid as i64),
        );
        d.insert(
            DictKey(Object::from_static("is_done")),
            b_dyn("is_done", is_done),
        );
        d.insert(DictKey(Object::from_static("join")), b_dyn("join", join));
        d.insert(
            DictKey(Object::from_static("_set_done")),
            b_dyn("_set_done", set_done),
        );
    }
    let inst = Rc::new(PyInstance {
        class: crate::sync::RefCell::new(thread_handle_type()),
        dict: dict.into(),
        native: crate::sync::OnceBox::new(),
        inline_values: crate::sync::Cell::new(true),
        slots: crate::sync::RefCell::new(crate::types::SlotStorage::default()),
        hash_cache: crate::sync::CachedHash::new(None),
        finalize_ran: crate::sync::Cell::new(false),
        deferred: crate::sync::Cell::new(false),
        c_body: crate::types::CBody::default(),
        gc_slot: crate::gc_trace::GcSlot::new(),
    });
    Object::Instance(inst)
}

/// Recover the shared `ThreadHandleState` from a handle Object.
fn handle_state_of(obj: &Object) -> Option<Arc<ThreadHandleState>> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    let hid = {
        let d = inst.dict_cell().borrow();
        match d.get(&DictKey(Object::from_static("_wp_hid"))) {
            Some(Object::Int(i)) => *i as u64,
            _ => return None,
        }
    };
    handle_registry()
        .lock()
        .get(&hid)
        .and_then(std::sync::Weak::upgrade)
}

/// `_thread._ThreadHandle()` — a fresh, unstarted handle.
fn thread_handle_new(_args: &[Object]) -> Result<Object, RuntimeError> {
    let state = Arc::new(ThreadHandleState {
        ident: AtomicU64::new(0),
        done: AtomicBool::new(false),
        join_lock: Arc::new(RealLock::new()),
    });
    Ok(make_thread_handle_object(state, Object::None))
}

/// `_thread._make_thread_handle(ident)` — a handle for an already-live
/// thread (the main thread, dummy threads). Held "not done" until
/// `_set_done()` is called.
fn make_thread_handle(args: &[Object]) -> Result<Object, RuntimeError> {
    let ident = match args.first() {
        Some(Object::Int(i)) => *i as u64,
        _ => main_thread_ident_now(),
    };
    let join_lock = Arc::new(RealLock::new());
    // Alive: hold the join lock until `_set_done()` releases it.
    join_lock.acquire(ident);
    let state = Arc::new(ThreadHandleState {
        ident: AtomicU64::new(ident),
        done: AtomicBool::new(false),
        join_lock,
    });
    Ok(make_thread_handle_object(state, Object::Int(ident as i64)))
}

/// `_thread.start_joinable_thread(function, handle=None, daemon=True)`
/// — spawn a worker bound to `handle` (created if omitted) and return
/// the handle.
fn start_joinable_thread(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let kw = |name: &str| {
        kwargs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let func = args
        .first()
        .cloned()
        .or_else(|| kw("function"))
        .ok_or_else(|| type_error("start_joinable_thread() missing target"))?;
    let daemon = match kw("daemon") {
        Some(Object::Bool(b)) => b,
        Some(Object::Int(i)) => i != 0,
        // CPython's default is daemon=True.
        None | Some(Object::None) => true,
        Some(_) => true,
    };
    // PEP 578: `(func, daemon, handle)` — matches CPython's
    // `_thread.start_joinable_thread` "OiO" audit tuple.
    crate::stdlib::sys::audit_event(
        "_thread.start_joinable_thread",
        &[
            func.clone(),
            Object::Int(i64::from(daemon)),
            kw("handle").unwrap_or(Object::None),
        ],
    )?;

    let (handle_obj, state) = match kw("handle") {
        None | Some(Object::None) => {
            let state = Arc::new(ThreadHandleState {
                ident: AtomicU64::new(0),
                done: AtomicBool::new(false),
                join_lock: Arc::new(RealLock::new()),
            });
            let obj = make_thread_handle_object(state.clone(), Object::None);
            (obj, state)
        }
        Some(obj) => {
            let state = handle_state_of(&obj)
                .ok_or_else(|| type_error("start_joinable_thread(): invalid handle"))?;
            // A non-zero ident means this handle was already started.
            if state.ident.load(Ordering::Acquire) != 0 {
                return Err(runtime_error("thread already started"));
            }
            (obj, state)
        }
    };

    // `self._bootstrap` is a bound method taking no arguments.
    spawn_python_worker(func, Vec::new(), Vec::new(), daemon, Some(state.clone()))?;

    // Publish the assigned ident on the handle object.
    if let Object::Instance(inst) = &handle_obj {
        let id = state.ident.load(Ordering::Acquire);
        inst.dict_cell().borrow_mut().insert(
            DictKey(Object::from_static("ident")),
            Object::Int(id as i64),
        );
    }
    Ok(handle_obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_lock_returns_lock_object() {
        let _gil = crate::gil::hold_gil();
        let l = allocate_lock(&[]).unwrap();
        match l {
            Object::Instance(inst) => {
                assert_eq!(inst.cls().name, "lock");
            }
            _ => panic!("expected Object::Instance"),
        }
    }

    #[test]
    fn parse_timeout_handles_floats_and_negatives() {
        assert_eq!(parse_timeout(None), None);
        assert_eq!(
            parse_timeout(Some(&Object::Float(0.5))),
            Some(Duration::from_millis(500))
        );
        assert_eq!(parse_timeout(Some(&Object::Float(-1.0))), None);
        assert_eq!(parse_timeout(Some(&Object::Int(0))), Some(Duration::ZERO));
    }
}
