//! The `sys` built-in module.
//!
//! Tracks CPython 3.13's `sys` module shape for the attributes we
//! support. `argv`, `path`, and `modules` are all backed by the
//! interpreter's [`ModuleCache`] so writes flow both ways.
//!
//! Anything that touches host I/O streams (`sys.stdout`,
//! `sys.stderr`) is deferred to RFC 0014, when we land the `io`
//! module and Python file objects.

use crate::shared_value::SharedStr;
use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, FileBackend, Object, PyFile, PyModule};

/// CPython compatibility version we advertise. This is intentionally
/// independent from the WeavePy package version (see
/// `weavepy-cli/src/main.rs`); user code that inspects
/// `sys.version_info` is checking *Python language* compatibility, not
/// the WeavePy build identity.
pub const PY_VERSION: (i64, i64, i64) = (
    weavepy_version::MAJOR as i64,
    weavepy_version::MINOR as i64,
    weavepy_version::MICRO as i64,
);

/// Build the `sys` module against the given interpreter handles.
/// Most state lives on the [`ModuleCache`]; `frame_stack`,
/// `exc_info_stack`, and the user-installable hooks come from the
/// interpreter itself so module-level callables can read live state.
pub fn build_with_state(
    cache: &ModuleCache,
    frame_stack: crate::object::FrameStack,
    exc_info_stack: Rc<RefCell<Vec<Object>>>,
    excepthook: Rc<RefCell<Object>>,
    unraisable_hook: Rc<RefCell<Object>>,
) -> Rc<PyModule> {
    let module = build(cache);
    {
        let mut d = module.dict.borrow_mut();
        // RFC 0025: route through the active per-thread handles so
        // worker threads see *their* frame / exception state, not
        // the main interpreter's. The `frame_stack` / `exc_info_stack`
        // closure captures below are kept as fallbacks for embedders
        // that build the `sys` module before any interpreter has
        // activated handles for the current thread.
        let fs_fallback = frame_stack.clone();
        d.insert(
            DictKey(Object::from_static("_getframe")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "_getframe",
                binds_instance: false,
                call: Box::new(move |args| {
                    if let Some(fs) = crate::vm_singletons::current_frame_stack() {
                        sys_getframe(args, &fs)
                    } else {
                        sys_getframe(args, &fs_fallback)
                    }
                }),
                call_kw: None,
            })),
        );
        let fs_fallback_modname = frame_stack.clone();
        d.insert(
            DictKey(Object::from_static("_getframemodulename")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "_getframemodulename",
                binds_instance: false,
                call: Box::new(move |args| {
                    if let Some(fs) = crate::vm_singletons::current_frame_stack() {
                        sys_getframemodulename(args, &fs)
                    } else {
                        sys_getframemodulename(args, &fs_fallback_modname)
                    }
                }),
                call_kw: None,
            })),
        );
        let es_fallback = exc_info_stack.clone();
        d.insert(
            DictKey(Object::from_static("exc_info")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "exc_info",
                binds_instance: false,
                call: Box::new(move |_| {
                    if let Some(h) = crate::vm_singletons::current_thread_handles() {
                        sys_exc_info(&h.exc_info_stack)
                    } else {
                        sys_exc_info(&es_fallback)
                    }
                }),
                call_kw: None,
            })),
        );
        let es_fallback_exc = exc_info_stack.clone();
        let exception = Rc::new(BuiltinFn {
            name: "exception",
            binds_instance: false,
            call: Box::new(move |_| {
                if let Some(h) = crate::vm_singletons::current_thread_handles() {
                    sys_exception(&h.exc_info_stack)
                } else {
                    sys_exception(&es_fallback_exc)
                }
            }),
            call_kw: None,
        });
        // Reads the handled-exception stack: no Python runs, and no frame
        // is looked at (`ExitStack.__exit__` calls it every time).
        crate::leaf_builtins::register(&exception);
        d.insert(
            DictKey(Object::from_static("exception")),
            Object::Builtin(exception),
        );
        d.insert(
            DictKey(Object::from_static("__excepthook__")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "excepthook",
                binds_instance: false,
                call: crate::plain_args::call("excepthook", sys_default_excepthook),
                call_kw: None,
            })),
        );
        let eh = excepthook.clone();
        d.insert(
            DictKey(Object::from_static("excepthook")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "excepthook",
                binds_instance: false,
                call: Box::new(move |args| {
                    let hook = eh.borrow().clone();
                    // If a user hook is installed, the *call* path
                    // lives in the VM (we can't dispatch Python from
                    // a builtin here). Surface a stable error so the
                    // VM-level dispatch wraps us.
                    if !matches!(hook, Object::None) {
                        return Ok(Object::None);
                    }
                    sys_default_excepthook(args)
                }),
                call_kw: None,
            })),
        );
        let uh = unraisable_hook.clone();
        let default_unraisablehook = Object::Builtin(Rc::new(BuiltinFn {
            name: "unraisablehook",
            binds_instance: false,
            call: Box::new(move |args| {
                let _ = uh.borrow().clone();
                // Called explicitly (a wrapper hook chaining into the
                // saved original — test.libregrtest's
                // regrtest_unraisable_hook): perform the default
                // report from the UnraisableHookArgs object. The VM's
                // own unraisable path never routes here — it prints
                // directly — so this is exactly the "call the builtin
                // as a function" surface.
                let Some(arg) = args.first() else {
                    return Err(crate::error::type_error(
                        "unraisablehook() takes exactly one argument",
                    ));
                };
                if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
                    // SAFETY: published by the enclosing VM frame on
                    // this thread; the GIL keeps the pointer exclusive.
                    let interp = unsafe { &mut *ptr };
                    interp.default_unraisablehook_call(arg)?;
                }
                Ok(Object::None)
            }),
            call_kw: None,
        }));
        d.insert(
            DictKey(Object::from_static("unraisablehook")),
            default_unraisablehook.clone(),
        );
        // Like `__excepthook__`: the pristine default, kept reachable so
        // a wrapper hook can restore or chain into it.
        d.insert(
            DictKey(Object::from_static("__unraisablehook__")),
            default_unraisablehook,
        );
        d.insert(
            DictKey(Object::from_static("settrace")),
            builtin("settrace", sys_settrace),
        );
        d.insert(
            DictKey(Object::from_static("call_tracing")),
            builtin("call_tracing", sys_call_tracing),
        );
        d.insert(
            DictKey(Object::from_static("monitoring")),
            crate::stdlib::sys_monitoring::build(),
        );
        d.insert(DictKey(Object::from_static("_jit")), build_jit_module());
        // PEP 768 (3.14): the remote-debugging posture is "built without
        // remote debug support" -- `is_remote_debug_enabled()` is False
        // and `remote_exec` raises, exactly like a `--without-remote-debug`
        // CPython (test.support's `support_remote_exec_only` then skips).
        d.insert(
            DictKey(Object::from_static("is_remote_debug_enabled")),
            builtin("is_remote_debug_enabled", |_args| Ok(Object::Bool(false))),
        );
        d.insert(
            DictKey(Object::from_static("remote_exec")),
            builtin("remote_exec", |_args| {
                Err(crate::error::runtime_error(
                    "Remote debugging is not enabled in this build of Python",
                ))
            }),
        );
        d.insert(
            DictKey(Object::from_static("setprofile")),
            builtin("setprofile", sys_setprofile),
        );
        d.insert(
            DictKey(Object::from_static("gettrace")),
            builtin("gettrace", sys_gettrace),
        );
        d.insert(
            DictKey(Object::from_static("getprofile")),
            builtin("getprofile", sys_getprofile),
        );
        // Internal hooks behind `threading.settrace_all_threads` /
        // `setprofile_all_threads` (PEP 669-adjacent, gh-93503).
        d.insert(
            DictKey(Object::from_static("_settraceallthreads")),
            builtin("_settraceallthreads", sys_settraceallthreads),
        );
        d.insert(
            DictKey(Object::from_static("_setprofileallthreads")),
            builtin("_setprofileallthreads", sys_setprofileallthreads),
        );
        d.insert(
            DictKey(Object::from_static("getsizeof")),
            builtin("getsizeof", sys_getsizeof),
        );
        // PEP 578 audit hooks. `sys.audit(event, *args)` walks the
        // registered hook list; `sys.addaudithook(hook)` appends to
        // the per-thread list. We deliberately *don't* fire from
        // here — the call-out is performed by
        // ``crate::stdlib::sys::audit_event`` which the VM and
        // stdlib invoke at the documented event sites
        // (`open`, `compile`, `exec`, `import`, `subprocess.Popen`,
        // `socket.connect`, `marshal.loads`, …). Calling
        // ``sys.audit`` from user code is also supported and
        // routes through the same registry.
        d.insert(
            DictKey(Object::from_static("audit")),
            builtin("audit", sys_audit),
        );
        d.insert(
            DictKey(Object::from_static("addaudithook")),
            builtin("addaudithook", sys_addaudithook),
        );
        d.insert(DictKey(Object::from_static("flags")), sys_flags_value());
        // Default to `False`, matching CPython. The CLI/embedder
        // overrides this through `apply_run_options` when `-B` or
        // `PYTHONDONTWRITEBYTECODE` was set.
        d.insert(
            DictKey(Object::from_static("dont_write_bytecode")),
            Object::Bool(false),
        );
        // `sys.ps1` / `sys.ps2` are *not* preset: CPython only defines
        // them on entering the interactive loop (`PyRun_InteractiveLoop`),
        // and `hasattr(sys, 'ps1')` is how pdb / code.interact tell a
        // script run from a REPL (pdb's inline `quit` only asks "Quit
        // anyway?" when the attribute is absent — test_pdb
        // `PdbTestInline.test_quit`). The CLI REPL installs them.
        d.insert(
            DictKey(Object::from_static("warnoptions")),
            Object::new_list(Vec::new()),
        );
        d.insert(
            DictKey(Object::from_static("hexversion")),
            Object::Int((PY_VERSION.0 << 24) | (PY_VERSION.1 << 16) | (PY_VERSION.2 << 8) | 0xF0),
        );
        d.insert(
            DictKey(Object::from_static("api_version")),
            Object::Int(1013),
        );
        d.insert(DictKey(Object::from_static("float_info")), sys_float_info());
        d.insert(DictKey(Object::from_static("int_info")), sys_int_info());
        d.insert(DictKey(Object::from_static("hash_info")), sys_hash_info());
        // `float.__repr__` uses the shortest round-tripping form ("short"),
        // as every modern CPython build does; test_float asserts on this.
        d.insert(
            DictKey(Object::from_static("float_repr_style")),
            Object::from_static("short"),
        );
        d.insert(
            DictKey(Object::from_static("thread_info")),
            sys_thread_info(),
        );

        // RFC 0029 — import machinery state. The frozen
        // `importlib._bootstrap` module overwrites `meta_path`,
        // `path_hooks`, and `path_importer_cache` on first import
        // with real importer objects; until then they hold empty
        // collections so `importlib.util.find_spec("name")` doesn't
        // crash trying to walk a missing attribute.
        // GC-tracked like every CPython list/dict: these hold the
        // importer classes, path hooks, and `FileFinder`s of *this*
        // interpreter, and an untracked container makes each of them
        // look externally rooted — for a destroyed sub-interpreter that
        // pinned its whole importlib graph (and everything reachable from
        // it) for the life of the process.
        let tracked = |o: Object| {
            crate::gc_trace::track(&o);
            o
        };
        d.insert(
            DictKey(Object::from_static("meta_path")),
            tracked(Object::new_list(Vec::new())),
        );
        d.insert(
            DictKey(Object::from_static("path_hooks")),
            tracked(Object::new_list(Vec::new())),
        );
        d.insert(
            DictKey(Object::from_static("path_importer_cache")),
            tracked(Object::new_dict()),
        );
        d.insert(DictKey(Object::from_static("pycache_prefix")), Object::None);
        d.insert(
            DictKey(Object::from_static("maxunicode")),
            Object::Int(0x0010_FFFF),
        );
        d.insert(
            DictKey(Object::from_static("platlibdir")),
            Object::from_static(if cfg!(windows) { "Lib" } else { "lib" }),
        );
        d.insert(
            DictKey(Object::from_static("tracebacklimit")),
            Object::Int(1000),
        );
        // Standard library module name allowlist — used by tools
        // that need to know which `import x` reaches the stdlib
        // vs. a third-party package. Matches the documented
        // CPython 3.13 set (lowercase, no underscore-private
        // helpers).
        d.insert(
            DictKey(Object::from_static("stdlib_module_names")),
            stdlib_module_names_value(),
        );

        // `last_type` / `last_value` / `last_traceback` —
        // populated by the REPL's exception loop. Pre-seed to
        // None so user inspection doesn't AttributeError.
        d.insert(DictKey(Object::from_static("last_type")), Object::None);
        d.insert(DictKey(Object::from_static("last_value")), Object::None);
        d.insert(DictKey(Object::from_static("last_traceback")), Object::None);
        d.insert(DictKey(Object::from_static("last_exc")), Object::None);

        // `_current_frames` / `_current_exceptions` — dicts keyed by
        // `threading.get_ident()` covering *every* live thread (the
        // faulthandler registry is WeavePy's tstate-list analogue; the
        // caller holds the GIL, so peer stacks are quiescent).
        {
            let fs_cf = frame_stack.clone();
            d.insert(
                DictKey(Object::from_static("_current_frames")),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: "_current_frames",
                    binds_instance: false,
                    call: Box::new(move |_args| {
                        crate::builtins::sync_frame_spine();
                        let mut d = DictData::default();
                        for (ident, stack, _exc) in
                            crate::stdlib::faulthandler_mod::thread_snapshots()
                        {
                            if let Some(f) = crate::object::materialize_stack_top(&stack) {
                                d.insert(DictKey(Object::Int(ident as i64)), Object::Frame(f));
                            }
                        }
                        if d.is_empty() {
                            // Pre-threading fallback: the registering
                            // interpreter's own stack.
                            if let Some(f) = crate::object::materialize_stack_top(&fs_cf) {
                                let ident = crate::vm_singletons::current_worker_thread_id();
                                d.insert(DictKey(Object::Int(ident as i64)), Object::Frame(f));
                            }
                        }
                        Ok(crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
                            d,
                        )))))
                    }),
                    call_kw: None,
                })),
            );
            d.insert(
                DictKey(Object::from_static("_current_exceptions")),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: "_current_exceptions",
                    binds_instance: false,
                    call: Box::new(move |_args| {
                        let mut d = DictData::default();
                        for (ident, _stack, exc) in
                            crate::stdlib::faulthandler_mod::thread_snapshots()
                        {
                            // 3.12+: the value is the handled exception
                            // *instance* (None outside any `except`).
                            let value = exc.borrow().last().cloned().unwrap_or(Object::None);
                            d.insert(DictKey(Object::Int(ident as i64)), value);
                        }
                        Ok(crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
                            d,
                        )))))
                    }),
                    call_kw: None,
                })),
            );
        }

        // PEP 703 introspection (3.13): truthful under RFC 0076 WS11 —
        // False while `-X gil=0` / `PYTHON_GIL=0` free-threading is
        // active, flipping back to True if a non-declaring extension
        // re-enables the GIL at import.
        d.insert(
            DictKey(Object::from_static("_is_gil_enabled")),
            builtin("_is_gil_enabled", |_| {
                Ok(Object::Bool(crate::gil::gil_enabled()))
            }),
        );
        d.insert(
            DictKey(Object::from_static("_is_interned")),
            builtin("_is_interned", |args| match args {
                [s @ Object::Str(_)] => Ok(Object::Bool(str_is_interned(s))),
                [Object::WStr(_)] => Ok(Object::Bool(false)),
                [Object::Instance(i)]
                    if matches!(i.native.get(), Some(Object::Str(_) | Object::WStr(_))) =>
                {
                    Ok(Object::Bool(false))
                }
                [other] => Err(type_error(format!(
                    "_is_interned() argument must be str, not {}",
                    other.type_name_owned()
                ))),
                _ => Err(type_error(format!(
                    "sys._is_interned() takes exactly one argument ({} given)",
                    args.len()
                ))),
            }),
        );
        // The configured CPU count (`-X cpu_count`), `-1` when unset.
        d.insert(
            DictKey(Object::from_static("_get_cpu_count_config")),
            builtin("_get_cpu_count_config", |_| {
                Ok(Object::Int(
                    crate::vm_singletons::cpu_count_override().unwrap_or(-1),
                ))
            }),
        );
        d.insert(
            DictKey(Object::from_static("getswitchinterval")),
            builtin("getswitchinterval", |_| {
                Ok(Object::Float(SWITCH_INTERVAL.with(|c| c.get())))
            }),
        );
        d.insert(
            DictKey(Object::from_static("setswitchinterval")),
            builtin("setswitchinterval", sys_setswitchinterval),
        );
        d.insert(
            DictKey(Object::from_static("getrefcount")),
            builtin("getrefcount", sys_getrefcount),
        );
        // `sys._clear_type_cache()` drops CPython's method-lookup cache; the
        // observable contract (test_type_cache) is only that existing type
        // version tags survive and are never reused, which WeavePy's
        // monotonic per-type `attr_version` counters give for free.
        d.insert(
            DictKey(Object::from_static("_clear_type_cache")),
            builtin("_clear_type_cache", |_| Ok(Object::None)),
        );
        d.insert(
            DictKey(Object::from_static("get_coroutine_origin_tracking_depth")),
            builtin("get_coroutine_origin_tracking_depth", |_| {
                Ok(Object::Int(coroutine_origin_tracking_depth()))
            }),
        );
        d.insert(
            DictKey(Object::from_static("set_coroutine_origin_tracking_depth")),
            builtin(
                "set_coroutine_origin_tracking_depth",
                sys_set_coroutine_origin_tracking_depth,
            ),
        );
        d.insert(
            DictKey(Object::from_static("get_asyncgen_hooks")),
            builtin("get_asyncgen_hooks", sys_get_asyncgen_hooks),
        );
        d.insert(
            DictKey(Object::from_static("set_asyncgen_hooks")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "set_asyncgen_hooks",
                binds_instance: false,
                call: crate::plain_args::call("set_asyncgen_hooks", |args| {
                    sys_set_asyncgen_hooks(args, &[])
                }),
                call_kw: Some(crate::plain_args::call_kw(
                    "set_asyncgen_hooks",
                    sys_set_asyncgen_hooks,
                )),
            })),
        );
        // `displayhook` — invoked by the REPL after every
        // evaluated expression. Default writes `repr(value)` to
        // stdout and stashes the value in `builtins._`. The hook
        // is overrideable; the original is preserved on
        // `__displayhook__`.
        d.insert(
            DictKey(Object::from_static("displayhook")),
            builtin("displayhook", sys_displayhook),
        );
        d.insert(
            DictKey(Object::from_static("__displayhook__")),
            builtin("displayhook", sys_displayhook),
        );

        // PEP 553 — `breakpointhook` / `__breakpointhook__`: the default
        // hook honours $PYTHONBREAKPOINT ('0' → no-op, empty/unset →
        // `pdb.set_trace`, otherwise a dotted callable path, warning on
        // an unimportable value). `breakpoint()` dispatches through the
        // live `sys.breakpointhook` binding (test_builtin
        // TestBreakpoint).
        for name in ["breakpointhook", "__breakpointhook__"] {
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: "breakpointhook",
                    binds_instance: false,
                    call: crate::plain_args::call("breakpointhook", |args| {
                        sys_breakpointhook_kw(args, &[])
                    }),
                    call_kw: Some(crate::plain_args::call_kw(
                        "breakpointhook",
                        sys_breakpointhook_kw,
                    )),
                })),
            );
        }

        // `sys.builtin_module_names` — exposed as a tuple for
        // user-introspection code (e.g. `importlib.util.find_spec`).
        d.insert(
            DictKey(Object::from_static("builtin_module_names")),
            builtin_module_names_value(),
        );
        // sys.gettrace/getprofile stubs (no actual tracing yet).
    }
    module
}

pub fn build(cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("sys"),
        );
        d.insert(
            DictKey(Object::from_static("__package__")),
            Object::from_static(""),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static(
                "Provides access to interpreter-internal state and the import system.",
            ),
        );

        // Shared with the loader.
        d.insert(
            DictKey(Object::from_static("modules")),
            Object::Dict(cache.modules.clone()),
        );
        d.insert(
            DictKey(Object::from_static("path")),
            Object::List(cache.path.clone()),
        );
        d.insert(
            DictKey(Object::from_static("argv")),
            Object::List(cache.argv.clone()),
        );
        // PEP 587's `sys.orig_argv`: the process argv exactly as the
        // interpreter received it (executable + options + script args),
        // before option stripping produced `sys.argv`. Decoded through
        // the RFC 0050 surrogateescape bridge — `std::env::args()`
        // panics outright on non-UTF-8 argv (bpo-35883).
        d.insert(
            DictKey(Object::from_static("orig_argv")),
            Object::new_list(
                crate::os_args_bridged()
                    .iter()
                    .map(|a| crate::argv_str_to_object(a))
                    .collect::<Vec<_>>(),
            ),
        );

        // Static identity. Shaped like CPython's `sys.version`
        // (`VERSION (buildno[, date[, time]]) [compiler]`) so
        // `platform._sys_version()` — used by `platform`,
        // `sysconfig`, `wsgiref`, and large parts of `test.support`
        // — parses it instead of raising `ValueError`. The build/
        // compiler tokens are tagged `WeavePy`; `python_implementation()`
        // still reports `CPython` (no PyPy/Jython/IronPython marker), so
        // implementation-gated stdlib tests behave as on CPython.
        //
        // On Windows the compiler token also carries CPython's MSC arch
        // tag (`64 bit (AMD64)` / `64 bit (ARM64)`): that substring is
        // what `sysconfig.get_platform()` sniffs to answer `win-amd64`
        // — the value setuptools bakes into wheel tags and build dirs
        // (RFC 0064 WS3). Without it the platform reads as `win32`.
        d.insert(
            DictKey(Object::from_static("version")),
            Object::from_str(format!(
                "{}.{}.{} (WeavePy) [WeavePy{}]",
                PY_VERSION.0,
                PY_VERSION.1,
                PY_VERSION.2,
                version_arch_tag()
            )),
        );
        d.insert(
            DictKey(Object::from_static("version_info")),
            version_info_value(),
        );
        d.insert(
            DictKey(Object::from_static("platform")),
            Object::from_static(host_platform()),
        );
        // RFC 0063 WS1 — the Windows identity surface.
        #[cfg(windows)]
        {
            // CPython's `sys.winver` is the version tag its registry keys
            // and DLL name carry (Python/sysmodule.c sets it from
            // MS_DLL_ID); `sysconfig`/`venv`/pip read it on Windows.
            d.insert(
                DictKey(Object::from_static("winver")),
                Object::from_static(weavepy_version::SHORT),
            );
            // CPython publishes the HMODULE of python3xx.dll here. Since
            // RFC 0064 the runtime ships as a real `python314.dll` loaded
            // by the `weavepy.exe` shim, so the handle is the module's:
            // nonzero whenever this interpreter is running out of the DLL
            // (the shipped configuration), 0 in a statically-linked
            // embedder (e.g. Rust test harnesses) — the truthful answer
            // for a process with no Python DLL. `ctypes.pythonapi`
            // constructs against this handle.
            d.insert(
                DictKey(Object::from_static("dllhandle")),
                Object::Int(python_dll_handle()),
            );
            d.insert(
                DictKey(Object::from_static("getwindowsversion")),
                builtin("getwindowsversion", sys_getwindowsversion),
            );
            // PEP 529: WeavePy's filesystem encoding is permanently UTF-8.
            // CPython's switch re-enables the pre-3.6 mbcs mode, which
            // WeavePy never had — accept the call and do nothing.
            d.insert(
                DictKey(Object::from_static("_enablelegacywindowsfsencoding")),
                builtin("_enablelegacywindowsfsencoding", |_| Ok(Object::None)),
            );
        }
        // CPython-on-macOS build detail: the framework name when built
        // as a macOS framework, `""` otherwise (the common case, and
        // ours). `pydoc`/`platform`/`site` read it unconditionally.
        d.insert(
            DictKey(Object::from_static("_framework")),
            Object::from_static(""),
        );
        // RFC 0055 WS1 — version-control build stamp, CPython's
        // `sys._git` 3-tuple `(project, branch, revision)`. CPython
        // reports empty branch/revision strings when built outside a
        // checkout; WeavePy does the same (`platform._sys_version`
        // and its test suite read the attribute unconditionally).
        d.insert(
            DictKey(Object::from_static("_git")),
            Object::new_tuple_array([
                Object::from_static("WeavePy"),
                Object::from_static(""),
                Object::from_static(""),
            ]),
        );
        d.insert(
            DictKey(Object::from_static("byteorder")),
            Object::from_static(if cfg!(target_endian = "little") {
                "little"
            } else {
                "big"
            }),
        );
        d.insert(
            DictKey(Object::from_static("maxsize")),
            Object::Int(i64::MAX),
        );
        // argv[0]-derived (like CPython's getpath), NOT current_exe():
        // on Linux /proc/self/exe pre-resolves symlinks, and a venv's
        // `bin/python` must keep its symlink identity here or venv
        // detection (pyvenv.cfg next to the executable) never fires.
        let executable = crate::stdlib_tree::program_exe().map_or(Object::from_static(""), |p| {
            Object::from_str(p.to_string_lossy())
        });
        // getpath: `PYTHONEXECUTABLE` (macOS only) or `__PYVENV_LAUNCHER__`
        // override `sys.executable` (a venv launcher / framework stub
        // reporting the path the user invoked) while `_base_executable`
        // keeps following argv[0].
        let launcher_override = [
            ("PYTHONEXECUTABLE", cfg!(target_os = "macos")),
            ("__PYVENV_LAUNCHER__", true),
        ]
        .iter()
        .filter(|(_, enabled)| *enabled)
        .find_map(|(var, _)| std::env::var_os(var).filter(|v| !v.is_empty()))
        .map(|v| Object::from_str(v.to_string_lossy()));
        d.insert(
            DictKey(Object::from_static("executable")),
            launcher_override.unwrap_or_else(|| executable.clone()),
        );
        // `sys._base_executable` mirrors `sys.executable` outside a venv
        // (CPython sets it to the real interpreter; `test_os.PidTests` and
        // `subprocess` reach for it when re-launching the interpreter).
        // Inside a venv, CPython's getpath derives it from pyvenv.cfg's
        // `home` key + the executable's basename (RFC 0055 WS1;
        // `test_venv.test_sysconfig` asserts the venv python reports
        // the *base* interpreter here).
        d.insert(
            DictKey(Object::from_static("_base_executable")),
            venv_base_executable().map_or_else(|| executable.clone(), Object::from_str),
        );
        // Installation prefixes. CPython computes these in getpath.c;
        // RFC 0053 anchors them on the materialized stdlib tree
        // (`{prefix}/lib/weavepy3.13`), so `sysconfig`'s
        // `{installed_base}`-relative schemes and `site.getsitepackages`
        // resolve inside a real, existing installation. When the tree is
        // unavailable, approximate with the executable's grandparent
        // directory (the usual `<prefix>/bin/python` layout). Defined
        // natively — not just in `site.py` — because embedders skip site
        // initialization and module-scope stdlib code reads them at
        // import time (`gettext._default_localedir` uses
        // `sys.base_prefix`).
        {
            let prefix = crate::stdlib_tree::prefix()
                .map(std::path::Path::to_path_buf)
                .or_else(|| {
                    crate::stdlib_tree::program_exe().and_then(|p| {
                        p.parent()
                            .and_then(|d| d.parent())
                            .map(std::path::Path::to_path_buf)
                    })
                })
                .map_or(Object::from_static(""), |p| {
                    Object::from_str(p.to_string_lossy())
                });
            // Inside a venv, getpath sets `prefix`/`exec_prefix` to the
            // directory holding pyvenv.cfg while the `base_*` pair keeps
            // the installation (3.14's `site.venv()` only checks this;
            // it no longer assigns it — test_venv, test_sysconfig
            // test_makefile_overwrites_config_vars).
            let venv_prefix = venv_prefix_dir()
                .map_or_else(|| prefix.clone(), |p| Object::from_str(p.to_string_lossy()));
            for name in ["prefix", "exec_prefix"] {
                d.insert(DictKey(Object::from_static(name)), venv_prefix.clone());
            }
            for name in ["base_prefix", "base_exec_prefix"] {
                d.insert(DictKey(Object::from_static(name)), prefix.clone());
            }
        }
        // RFC 0053 WS4 — a release build carries no ABI flags; the
        // verbatim `sysconfig` derives `_sysconfigdata_*` names from it.
        d.insert(
            DictKey(Object::from_static("abiflags")),
            Object::from_static(""),
        );
        // The verbatim `site.setcopyright()` builds the interactive
        // `copyright` object from this (CPython's is assembled in
        // `getcopyright.c`).
        d.insert(
            DictKey(Object::from_static("copyright")),
            Object::from_static(
                "Copyright (c) 2001-2024 Python Software Foundation.\nAll Rights Reserved.",
            ),
        );
        // RFC 0053 — the materialized stdlib directory (CPython 3.11+'s
        // `sys._stdlib_dir`). `None` when the tree is unavailable.
        d.insert(
            DictKey(Object::from_static("_stdlib_dir")),
            crate::stdlib_tree::stdlib_dir()
                .map_or(Object::None, |p| Object::from_str(p.to_string_lossy())),
        );
        d.insert(
            DictKey(Object::from_static("implementation")),
            implementation_value(),
        );

        // Callables.
        d.insert(
            DictKey(Object::from_static("exit")),
            builtin("exit", sys_exit),
        );
        // RFC 0026 — private helper so `runpy.run_module()` can
        // execute frozen modules. Looks up a frozen source by name;
        // returns ``None`` if the module isn't frozen (or doesn't
        // exist). Mirrors CPython's `_imp.get_frozen_source` shape.
        // Both helpers go through `ModuleCache::frozen_source` (not the
        // raw table) so the `_imp._override_frozen_modules_for_tests`
        // knob hides the frozen test modules here too — the Python-level
        // `FrozenImporter.find_spec` keys off `sys._is_frozen`.
        {
            let cache_for_source = cache.clone();
            d.insert(
                DictKey(Object::from_static("_get_frozen_source")),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: "_get_frozen_source",
                    binds_instance: false,
                    call: Box::new(move |args| {
                        let name = match args.first() {
                            Some(Object::Str(s)) => s.to_string(),
                            _ => return Err(type_error("_get_frozen_source() expects a string")),
                        };
                        Ok(cache_for_source
                            .frozen_source(&name)
                            .map(|src| Object::from_static(src.source))
                            .unwrap_or(Object::None))
                    }),
                    call_kw: None,
                })),
            );
        }
        {
            let cache_for_probe = cache.clone();
            d.insert(
                DictKey(Object::from_static("_is_frozen")),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: "_is_frozen",
                    binds_instance: false,
                    call: Box::new(move |args| {
                        let name = match args.first() {
                            Some(Object::Str(s)) => s.to_string(),
                            _ => return Ok(Object::Bool(false)),
                        };
                        if cache_for_probe.frozen_source(&name).is_none() {
                            return Ok(Object::Bool(false));
                        }
                        // Mirror the VM importer's precedence: a source file
                        // on the path entries before the stdlib landmark
                        // shadows the frozen copy (anywhere on the path for
                        // bundled third-party facades), so `FrozenImporter`
                        // must decline and let `PathFinder` claim the name —
                        // `runpy`/`-m` resolve through `find_spec`
                        // (test_import's script-shadowing suites).
                        let shadowed = if crate::import::ModuleCache::is_third_party_facade(&name) {
                            cache_for_probe.find_source(&name).is_some()
                        } else {
                            cache_for_probe
                                .find_source_shadowing_stdlib(&name)
                                .is_some()
                        };
                        Ok(Object::Bool(!shadowed))
                    }),
                    call_kw: None,
                })),
            );
        }
        d.insert(
            DictKey(Object::from_static("getrecursionlimit")),
            builtin("getrecursionlimit", sys_getrecursionlimit),
        );
        d.insert(
            DictKey(Object::from_static("setrecursionlimit")),
            builtin("setrecursionlimit", sys_setrecursionlimit),
        );
        d.insert(
            DictKey(Object::from_static("get_int_max_str_digits")),
            builtin("get_int_max_str_digits", sys_get_int_max_str_digits),
        );
        d.insert(
            DictKey(Object::from_static("set_int_max_str_digits")),
            builtin("set_int_max_str_digits", sys_set_int_max_str_digits),
        );
        d.insert(
            DictKey(Object::from_static("intern")),
            builtin("intern", sys_intern),
        );
        d.insert(
            DictKey(Object::from_static("_clear_type_descriptors")),
            builtin("_clear_type_descriptors", sys_clear_type_descriptors),
        );
        d.insert(
            DictKey(Object::from_static("is_finalizing")),
            builtin("is_finalizing", |_args| {
                Ok(Object::Bool(crate::vm_singletons::is_finalizing()))
            }),
        );
        d.insert(
            DictKey(Object::from_static("getdefaultencoding")),
            builtin("getdefaultencoding", sys_getdefaultencoding),
        );
        d.insert(
            DictKey(Object::from_static("getfilesystemencoding")),
            builtin("getfilesystemencoding", sys_getfilesystemencoding),
        );
        d.insert(
            DictKey(Object::from_static("getfilesystemencodeerrors")),
            builtin("getfilesystemencodeerrors", sys_getfilesystemencodeerrors),
        );

        // Standard I/O streams. We expose them as file-like objects
        // sharing the interpreter's host sinks, so `print()` and
        // direct writes via `sys.stdout.write(...)` agree.
        let stdout_sink: Rc<RefCell<dyn std::io::Write + Send + Sync>> = Rc::from_arc(
            std::sync::Arc::new(RefCell::new(crate::vm_singletons::HostStdout)),
        );
        let stderr_sink: Rc<RefCell<dyn std::io::Write + Send + Sync>> =
            Rc::from_arc(std::sync::Arc::new(RefCell::new(std::io::stderr())));
        // CPython's `init_sys_streams`: a standard stream whose fd is
        // closed at startup (e.g. spawned with `os.close(0)` in a
        // preexec hook) is `None`, not a broken file object
        // (`test_cmd_line.test_no_stdin` and friends).
        #[cfg(unix)]
        let fd_valid = |fd: i32| unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1;
        #[cfg(not(unix))]
        let fd_valid = |_fd: i32| true;
        d.insert(
            DictKey(Object::from_static("stdout")),
            if fd_valid(1) {
                Object::File(Rc::new(PyFile::new(
                    "<stdout>",
                    "w",
                    FileBackend::Stdout(stdout_sink),
                )))
            } else {
                Object::None
            },
        );
        d.insert(
            DictKey(Object::from_static("stderr")),
            if fd_valid(2) {
                Object::File(Rc::new(PyFile::new(
                    "<stderr>",
                    "w",
                    FileBackend::Stderr(stderr_sink),
                )))
            } else {
                Object::None
            },
        );
        d.insert(
            DictKey(Object::from_static("stdin")),
            if fd_valid(0) {
                Object::File(Rc::new(PyFile::new("<stdin>", "r", FileBackend::Stdin)))
            } else {
                Object::None
            },
        );
        // `sys.__stdout__` et al. record the *original* streams so code
        // that rebinds `sys.stdout` can restore them. They alias the same
        // objects at startup.
        for name in ["stdout", "stderr", "stdin"] {
            let dunder = format!("__{name}__");
            let v = d
                .get(&crate::object::StrKey(name))
                .cloned()
                .expect("stream just inserted");
            d.insert(DictKey(Object::from_str(dunder)), v);
        }
    }
    Rc::new(PyModule {
        name: "sys".to_owned(),
        filename: None,
        dict,
    })
}

/// CPython's NT compiler-bracket arch suffix (`[MSC v.19xx 64 bit
/// (AMD64)]`), reduced to the part `sysconfig.get_platform()` and
/// `platform.architecture()` actually sniff. Empty off Windows —
/// POSIX `get_platform()` reads `os.uname()`, not `sys.version`.
const fn version_arch_tag() -> &'static str {
    if cfg!(all(windows, target_arch = "x86_64")) {
        " 64 bit (AMD64)"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        " 64 bit (ARM64)"
    } else if cfg!(all(windows, target_arch = "x86")) {
        " 32 bit (Intel)"
    } else {
        ""
    }
}

fn host_platform() -> &'static str {
    if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "freebsd") {
        "freebsd"
    } else {
        "unknown"
    }
}

fn implementation_value() -> Object {
    // `sys.implementation` is a `types.SimpleNamespace`-shaped object
    // in CPython. RFC 0023 added [`Object::SimpleNamespace`] so we
    // can match the shape exactly — attribute access via `.name`
    // / `.version` works, but the value isn't a dict.
    let mut d = DictData::default();
    d.insert(
        DictKey(Object::from_static("name")),
        Object::from_static("weavepy"),
    );
    d.insert(
        DictKey(Object::from_static("version")),
        version_info_value(),
    );
    d.insert(
        DictKey(Object::from_static("hexversion")),
        Object::Int((PY_VERSION.0 << 24) | (PY_VERSION.1 << 16) | (PY_VERSION.2 << 8) | 0xF0),
    );
    d.insert(
        DictKey(Object::from_static("cache_tag")),
        Object::from_static(crate::pycache::CACHE_TAG),
    );
    // RFC 0055 WS1 — CPython's multiarch tag for the compile target
    // (`darwin`, `x86_64-linux-gnu`, …). Only present on the platforms
    // where CPython defines it, matching `hasattr` probes in
    // `sysconfig`/`test.support`.
    if !crate::stdlib::sysconfig_native::MULTIARCH.is_empty() {
        d.insert(
            DictKey(Object::from_static("_multiarch")),
            Object::from_static(crate::stdlib::sysconfig_native::MULTIARCH),
        );
    }
    // 3.14 / PEP 734: WeavePy ships a working `_interpreters` (multiple
    // isolated interpreters with their own GIL), so this is `True` like a
    // non-WASM CPython build (`test_sys.test_implementation`).
    d.insert(
        DictKey(Object::from_static("supports_isolated_interpreters")),
        Object::Bool(true),
    );
    Object::SimpleNamespace(Rc::new(RefCell::new(d)))
}

/// Contents of the governing `pyvenv.cfg` (next to the executable's
/// directory or one level up), or `None` outside a virtual environment.
fn venv_cfg_contents() -> Option<String> {
    std::fs::read_to_string(venv_cfg_path()?).ok()
}

/// Path of the governing `pyvenv.cfg`, or `None` outside a venv.
fn venv_cfg_path() -> Option<std::path::PathBuf> {
    // argv[0]-derived: the venv executable is a symlink whose identity
    // `current_exe()` destroys on Linux (see stdlib_tree::program_exe).
    let exe = crate::stdlib_tree::program_exe()?;
    let exe_dir = exe.parent()?;
    [
        exe_dir.join("pyvenv.cfg"),
        exe_dir.parent()?.join("pyvenv.cfg"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// CPython getpath's `venv_prefix`: the directory holding `pyvenv.cfg`.
/// Since 3.14 `site.venv()` no longer rewrites `sys.prefix` itself (it
/// only warns when getpath disagrees), so the interpreter must report
/// the venv directory as `sys.prefix`/`sys.exec_prefix` natively.
/// `None` outside a venv (or under `PYTHONHOME`, which getpath honours
/// first).
fn venv_prefix_dir() -> Option<std::path::PathBuf> {
    for var in ["WEAVEPYHOME", "PYTHONHOME"] {
        if std::env::var_os(var).is_some_and(|v| !v.is_empty()) {
            return None;
        }
    }
    venv_cfg_path()?.parent().map(std::path::Path::to_path_buf)
}

/// Case-insensitive `key = value` lookup in pyvenv.cfg contents.
fn venv_cfg_lookup(contents: &str, wanted: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        (key.trim().eq_ignore_ascii_case(wanted)).then(|| value.trim().to_owned())
    })
}

/// When the running executable lives inside a virtual environment,
/// return the base interpreter path. Prefer the explicit `executable`
/// key venv writes since 3.11; fall back to CPython getpath's
/// `{home}/{basename(executable)}` reconstruction. `None` outside a
/// venv.
fn venv_base_executable() -> Option<String> {
    let contents = venv_cfg_contents()?;
    if let Some(executable) = venv_cfg_lookup(&contents, "executable") {
        if std::path::Path::new(&executable).is_file() {
            return Some(executable);
        }
    }
    let home = venv_cfg_lookup(&contents, "home")?;
    let exe = crate::stdlib_tree::program_exe()?;
    let base = std::path::Path::new(&home).join(exe.file_name()?);
    base.is_file().then(|| base.to_string_lossy().into_owned())
}

/// CPython getpath's stdlib-zip landmark: `{base_prefix}/{platlibdir}/
/// python{XY}{abi_thread}.zip`. Listed on `sys.path` whether or not the
/// archive exists (CPython does the same), and — crucially for venvs
/// created from a non-installed build (`test_venv.
/// test_zippath_from_non_installed_posix`) — anchored on the *base*
/// prefix derived from pyvenv.cfg's `home` key.
pub(crate) fn stdlib_zip_path() -> Option<String> {
    let base_prefix: std::path::PathBuf = venv_cfg_contents()
        .and_then(|contents| venv_cfg_lookup(&contents, "home"))
        .map(|home| {
            let home = std::path::PathBuf::from(home);
            // `home` is the base executable's directory (`{base}/bin` on
            // POSIX); the prefix is one level up.
            match (home.file_name(), home.parent()) {
                (Some(name), Some(parent)) if name == "bin" => parent.to_path_buf(),
                _ => home,
            }
        })
        .or_else(|| crate::stdlib_tree::prefix().map(std::path::Path::to_path_buf))
        .or_else(|| {
            crate::stdlib_tree::program_exe()
                .and_then(|p| Some(p.parent()?.parent()?.to_path_buf()))
        })?;
    let zip = base_prefix
        .join("lib")
        .join(format!("python{}{}.zip", PY_VERSION.0, PY_VERSION.1));
    Some(zip.to_string_lossy().into_owned())
}

/// `sys.builtin_module_names` — the per-OS truthful inventory (RFC 0063
/// WS1). Only modules `register_all` (`stdlib/mod.rs`) builds *natively*
/// belong here: names that ship as frozen Python source (random, json,
/// re, …) must not appear, because stdlib consumers take membership as
/// "no Python source exists" (`pyclbr._readmodule` early-returns an
/// empty tree for them — `test_pyclbr.test_others`). The registration
/// table itself isn't enumerable from here without widening `mod.rs`,
/// so this list mirrors it by hand — keep the two in sync.
///
/// Two deliberate exceptions, matching CPython's *observable* contract:
/// `posix` (unix) and `nt` (Windows) are listed even though WeavePy's
/// are frozen shims over the native `os`, because `Lib/os.py` itself
/// detects the platform via `'posix' in sys.builtin_module_names` /
/// `'nt' in ...` — those membership probes are the load-bearing
/// consumers. Sorted, as CPython's tuple is.
fn builtin_module_names_value() -> Object {
    let mut names: Vec<&'static str> = vec![
        "_abc",
        "_ast",
        "_asyncio",
        "_bisect",
        "_blake2",
        "_bz2",
        "_cjk_runs",
        "_codecs",
        "_contextvars",
        "_csv",
        "_ctypes_native",
        "_functools",
        "_gzip",
        "_heapq",
        "_https",
        "_imp",
        "_io",
        "_itertools",
        "_json",
        "_locale",
        "_lzma",
        "_md5",
        "_multiprocessing",
        "_operator",
        "_random",
        "_sha1",
        "_sha2",
        "_sha3",
        "_signal",
        "_socket",
        "_sqlite3",
        "_sre",
        "_ssl",
        "_statistics",
        "_string",
        "_struct",
        "_subprocess",
        "_symtable",
        "_sysconfig",
        "_testinternalcapi",
        "_thread",
        "_tokenize_core",
        "_tracemalloc",
        "_warnings",
        "_weakref",
        "_weave_frame",
        "_xxsubinterpreters",
        "atexit",
        "binascii",
        // `builtins` is native in CPython too; `_pyrepl._module_completer`
        // completes top-level imports from this tuple
        // (`test_pyrepl.test_builtin_completion_top_level`).
        "builtins",
        "cmath",
        "errno",
        "faulthandler",
        "gc",
        "hashlib",
        "marshal",
        "math",
        "mmap",
        // (`os` is deliberately absent: CPython's `os` is Python source
        // — its startup-only native fast path here is the analogue of
        // CPython's *frozen* `os`, which is not a builtin either.)
        "pyexpat",
        "select",
        "sys",
        "time",
        "unicodedata",
        "zlib",
    ];
    // POSIX-only registrations (`#[cfg(unix)]` in `register_all`), plus
    // the `posix` shim exception documented above.
    #[cfg(unix)]
    names.extend([
        "_posixshmem",
        "_posixsubprocess",
        "fcntl",
        "grp",
        "posix",
        "pwd",
        "resource",
        "termios",
    ]);
    // The RFC 0063 Windows-native quartet (`#[cfg(windows)]` in
    // `register_all`), plus the `nt` shim exception documented above.
    #[cfg(windows)]
    names.extend(["_overlapped", "_winapi", "msvcrt", "nt", "winreg"]);
    names.sort_unstable();
    Object::new_tuple(names.into_iter().map(Object::from_static).collect())
}

fn builtin(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    }))
}

/// `sys.exit([code])` — modelled as raising `SystemExit(code)`. The
/// VM doesn't special-case this in its main loop, so it walks out as
/// an ordinary uncaught exception (so `try: sys.exit(1) except
/// SystemExit:` works). When it reaches the top level the CLI honours
/// it like CPython — terminating with `code` and printing no traceback
/// (see `Interpreter`/`Error::system_exit_code` and the CLI's
/// `exit_with_system_exit`).
fn sys_exit(args: &[Object]) -> Result<Object, RuntimeError> {
    if args.len() > 1 {
        return Err(type_error(format!(
            "exit expected at most 1 argument, got {}",
            args.len()
        )));
    }
    // A tuple payload spreads into the exception's `args` (CPython's
    // `PyErr_SetObject` uses a tuple value as the args tuple), so
    // `sys.exit((42,))` reports `code == 42` while `sys.exit((17, 23))`
    // keeps the whole tuple as the code (test_sys test_exit).
    let exc_args: Vec<Object> = match args.first() {
        Some(Object::Tuple(items)) => items.to_vec(),
        Some(other) => vec![other.clone()],
        None => vec![],
    };
    let code = match exc_args.len() {
        0 => Object::None,
        1 => exc_args[0].clone(),
        _ => Object::new_tuple(exc_args.clone()),
    };
    let inst = crate::builtin_types::make_exception_with_class(
        crate::builtin_types::builtin_types().system_exit.clone(),
        "",
    );
    if let Object::Instance(inst_rc) = &inst {
        inst_rc.slot_set("code", code.clone());
        inst_rc.slot_set("args", Object::new_tuple(exc_args));
    }
    Err(RuntimeError::PyException(crate::error::PyException::new(
        inst,
    )))
}

/// `sys.call_tracing(func, args)` — call `func(*args)` with tracing
/// re-enabled. CPython's `_PyEval_CallTracing` saves `tstate->tracing`
/// and resets it to zero so trace events fire inside the call even when
/// invoked from within a trace callback — pdb's `debug` command depends
/// on this to stop inside the recursive debugger (test_pdb's
/// test_errors_in_command sees `> <string>(1)<module>()`).
fn sys_call_tracing(args: &[Object]) -> Result<Object, RuntimeError> {
    let [func, tuple] = args else {
        return Err(type_error(format!(
            "call_tracing expected 2 arguments, got {}",
            args.len()
        )));
    };
    let call_args: Vec<Object> = match tuple {
        Object::Tuple(items) => items.to_vec(),
        other => {
            return Err(type_error(format!(
                "call_tracing() argument 2 must be tuple, not {}",
                other.type_name_owned()
            )))
        }
    };
    let interp = crate::builtins::reentrant_interp()?;
    let g = interp.builtins_dict();
    let _reenabled = crate::trace::TracingReenabled::new();
    interp.call(func, &call_args, &[], &g)
}

fn sys_getrecursionlimit(args: &[Object]) -> Result<Object, RuntimeError> {
    reject_args("getrecursionlimit", args)?;
    Ok(Object::Int(crate::recursion::recursion_limit() as i64))
}

/// Zero-argument clinic check (`sys.getrecursionlimit(42)` →
/// "takes no arguments" — test_sys pins several of these).
fn reject_args(name: &str, args: &[Object]) -> Result<(), RuntimeError> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(type_error(format!(
            "{name}() takes no arguments ({} given)",
            args.len()
        )))
    }
}

thread_local! {
    // PEP 0467 int<->str conversion cap. WeavePy doesn't yet *enforce* the
    // limit on conversion, but `sys.get/set_int_max_str_digits` must round-trip
    // (test_int reads/sets it; many modules query it at import).
    static INT_MAX_STR_DIGITS: std::cell::Cell<i64> = const { std::cell::Cell::new(4300) };
    // `sys.setswitchinterval` value as it was given, for the set/get
    // pair's round trip (test_sys test_switchinterval). The GIL's own
    // copy (`EvalBreaker::switch_interval`) is what a busy holder's
    // checkpoints time a hand-off against.
    static SWITCH_INTERVAL: std::cell::Cell<f64> = const { std::cell::Cell::new(0.005) };
}

fn sys_setswitchinterval(args: &[Object]) -> Result<Object, RuntimeError> {
    let [arg] = args else {
        return Err(type_error(format!(
            "setswitchinterval() takes exactly one argument ({} given)",
            args.len()
        )));
    };
    let interval = match arg {
        Object::Float(f) => *f,
        Object::Int(i) => *i as f64,
        Object::Bool(b) => f64::from(*b),
        other => {
            return Err(type_error(format!(
                "must be real number, not {}",
                other.type_name_owned()
            )))
        }
    };
    if interval <= 0.0 {
        return Err(crate::error::value_error(
            "switch interval must be strictly positive",
        ));
    }
    SWITCH_INTERVAL.with(|c| c.set(interval));
    // (At least a microsecond, CPython's unit; at most what a duration
    // holds.)
    crate::gil::global_gil_ref()
        .breaker
        .set_switch_interval(std::time::Duration::from_secs_f64(
            interval.clamp(1e-6, 1e9),
        ));
    Ok(Object::None)
}

/// The current per-thread int↔str conversion digit cap (0 = unlimited).
/// Read by the str→int / int→str conversion paths to enforce PEP 0467.
pub fn int_max_str_digits() -> i64 {
    INT_MAX_STR_DIGITS.with(|c| c.get())
}

/// Startup override for the digit cap (`-X int_max_str_digits` /
/// `PYTHONINTMAXSTRDIGITS`, already validated by the CLI).
pub fn set_int_max_str_digits(n: i64) {
    INT_MAX_STR_DIGITS.with(|c| c.set(n));
    // The parser enforces the same cap on decimal int literals (CPython's
    // parsenumber goes through PyLong_FromString).
    weavepy_parser::set_int_literal_max_digits(n);
}

fn sys_get_int_max_str_digits(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Int(INT_MAX_STR_DIGITS.with(|c| c.get())))
}

fn sys_set_int_max_str_digits(args: &[Object]) -> Result<Object, RuntimeError> {
    let n = match args.first() {
        Some(Object::Int(n)) => *n,
        Some(Object::Bool(b)) => i64::from(*b),
        _ => return Err(type_error("'maxdigits' must be an integer")),
    };
    // CPython rejects values in (0, 640); 0 disables the limit.
    if n != 0 && n < 640 {
        return Err(value_error("maxdigits must be 0 or larger than 640"));
    }
    set_int_max_str_digits(n);
    Ok(Object::None)
}

fn sys_setrecursionlimit(args: &[Object]) -> Result<Object, RuntimeError> {
    // RFC 0037 (WS1) — the limit is now enforced by the dispatch loop's
    // recursion guard rather than left to the native stack.
    let limit = match args.first() {
        Some(Object::Int(n)) => *n,
        Some(Object::Bool(b)) => i64::from(*b),
        Some(Object::Long(n)) => {
            // Absurdly large limits are accepted by CPython; clamp to a
            // value the usize counter can represent.
            use num_traits::ToPrimitive;
            n.to_i64().unwrap_or(i64::MAX)
        }
        Some(_) => return Err(type_error("'limit' must be an integer")),
        None => return Err(type_error("setrecursionlimit expected 1 argument, got 0")),
    };
    if limit < 1 {
        return Err(value_error(
            "recursion limit must be greater or equal than 1",
        ));
    }
    match crate::recursion::set_limit(limit as usize) {
        Ok(()) => Ok(Object::None),
        Err(depth) => Err(RuntimeError::PyException(crate::error::PyException::new(
            crate::builtin_types::make_exception(
                "RecursionError",
                format!(
                    "cannot set the recursion limit to {limit} at the recursion depth {depth}: the limit is too low"
                ),
            ),
        ))),
    }
}

// Real interning: equal strings collapse to a single canonical object so
// `intern(a) is intern(b)` holds for `a == b`. CPython (and code that
// relies on it, e.g. `pathlib`'s `sys.intern(str(x))` over path parts,
// exercised by `test_parts_interning`) keeps a process-wide pool; ours is
// per-thread, which matches WeavePy's per-thread interpreter model.
//
// The pool is shared with the VM's instance-attribute store: CPython
// interns attribute names inside `PyObject_SetAttr`, which is what makes
// `sorted(x.__dict__)[0] is sorted(pickle.loads(s).__dict__)[0]` hold
// (pickle's `load_build` inserts `sys.intern(k)` keys —
// test_pickle test_attribute_name_interning).
thread_local! {
    // (Fx-hashed: interning runs for every name of every code object a
    // module loads, and SipHash showed in import profiles.)
    // (Released under the GIL at its thread's exit: it holds strings.)
    static INTERN_POOL: crate::gil::ReleaseUnderGil<
        RefCell<std::collections::HashSet<SharedStr, crate::fasthash::FxBuildHasher>>,
    > = const {
        crate::gil::ReleaseUnderGil::new(RefCell::new(std::collections::HashSet::with_hasher(
            crate::fasthash::FxBuildHasher,
        )))
    };
}

/// Empty the calling thread's intern pool: a worker's last act while it
/// still holds the GIL (see [`crate::vm_singletons::clear_thread_python_tls`]).
pub(crate) fn forget_thread_interns() {
    let _ = INTERN_POOL.try_with(|pool| {
        if let Ok(mut pool) = pool.try_borrow_mut() {
            pool.clear();
        }
    });
}

/// Canonicalize `name` through the interpreter's intern pool, seeding it
/// on first sight. Returns the pooled `Object::Str`.
pub(crate) fn intern_name(name: &str) -> Object {
    INTERN_POOL.with(|pool| {
        let mut map = pool.borrow_mut();
        if let Some(existing) = map.get(name) {
            Object::Str(existing.clone())
        } else {
            // Preserve the ordinary constructor's empty/character identities.
            let Object::Str(text) = Object::from_str(name) else {
                unreachable!("UTF-8 names use ordinary string storage");
            };
            map.insert(text.clone());
            Object::Str(text)
        }
    })
}

/// The pooled string of a literal's text, or a fresh one while the pool is
/// in use or its thread is exiting.
pub(crate) fn intern_static(text: &'static str) -> SharedStr {
    INTERN_POOL
        .try_with(|pool| {
            let mut map = pool.try_borrow_mut().ok()?;
            if let Some(existing) = map.get(text) {
                return Some(existing.clone());
            }
            let fresh = SharedStr::from(text);
            map.insert(fresh.clone());
            Some(fresh)
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| SharedStr::from(text))
}

/// [`intern_name`] for a code object's name, through a per-thread memo
/// of recent names by the pooled name's address: the names a module's
/// code objects share (`self`, `append`) skip the pool's hash and probe.
/// Each entry holds its name, so no other text comes to sit at its
/// address.
pub(crate) fn intern_code_name(name: &weavepy_compiler::Name) -> Object {
    const N: usize = 512;
    thread_local! {
        static MEMO: crate::gil::ReleaseUnderGil<
            RefCell<[Option<(weavepy_compiler::Name, SharedStr)>; N]>,
        > = const { crate::gil::ReleaseUnderGil::new(RefCell::new([const { None }; N])) };
    }
    let addr = name.addr();
    let slot = (addr >> 4 ^ addr >> 13) % N;
    let hit = MEMO
        .try_with(|m| {
            let m = m.try_borrow().ok()?;
            match &m[slot] {
                Some((n, pooled)) if weavepy_compiler::Name::ptr_eq(n, name) => {
                    Some(pooled.clone())
                }
                _ => None,
            }
        })
        .ok()
        .flatten();
    if let Some(pooled) = hit {
        return Object::Str(pooled);
    }
    let obj = intern_name(name);
    if let Object::Str(pooled) = &obj {
        let _ = MEMO.try_with(|m| {
            if let Ok(mut m) = m.try_borrow_mut() {
                m[slot] = Some((name.clone(), pooled.clone()));
            }
        });
    }
    obj
}

/// `sys.intern` for an existing string: the pooled object for its value,
/// which becomes `text` itself on first sight. The native unpickler interns
/// attribute names this way, exactly as `load_build` does.
pub fn intern_shared(text: &SharedStr) -> SharedStr {
    INTERN_POOL.with(|pool| {
        let mut map = pool.borrow_mut();
        if let Some(existing) = map.get(text.as_ref()) {
            existing.clone()
        } else {
            map.insert(text.clone());
            text.clone()
        }
    })
}

/// [`intern_shared`] through a per-thread memo of recent names by
/// identity: a setter called with the same name object again (a frozen
/// dataclass's `object.__setattr__(self, 'x', x)`, a `setattr` in a loop)
/// skips the pool's hash and probe. Each entry holds the name it was
/// asked for, so no other string can come to sit at its address.
pub(crate) fn intern_shared_memo(text: &SharedStr) -> SharedStr {
    const N: usize = 64;
    thread_local! {
        static MEMO: crate::gil::ReleaseUnderGil<std::cell::RefCell<[Option<(SharedStr, SharedStr)>; N]>> = const { crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new([const { None }; N])) };
    }
    let slot = (text.as_ptr() as usize >> 4) % N;
    let hit = MEMO
        .try_with(|m| {
            let m = m.try_borrow().ok()?;
            match &m[slot] {
                Some((asked, pooled)) if SharedStr::ptr_eq(asked, text) => Some(pooled.clone()),
                _ => None,
            }
        })
        .ok()
        .flatten();
    if let Some(pooled) = hit {
        return pooled;
    }
    let pooled = intern_shared(text);
    let _ = MEMO.try_with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            m[slot] = Some((text.clone(), pooled.clone()));
        }
    });
    pooled
}

/// CPython's `intern_string_constants` rule (codeobject.c): a str
/// constant is interned when it is ASCII and every character is a name
/// character (`Py_ISALNUM` or `_`); the empty string and every
/// one-character latin-1 string are static singletons, interned too.
pub(crate) fn cpython_interns_constant(s: &str) -> bool {
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (None, _) => return true,
        (Some(c), None) if (c as u32) < 256 => return true,
        _ => {}
    }
    // (Every name character is ASCII, so one pass that stops at the first
    // other character, a docstring's first space, decides.)
    s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Is `o` the pooled (`sys.intern`) instance for its value? `marshal`
/// writes such strings with the `*_INTERNED` type codes so a round-trip
/// preserves the interned identity (RFC 0060, test_marshal.testIntern).
pub(crate) fn str_is_interned(o: &Object) -> bool {
    let Object::Str(text) = o else { return false };
    INTERN_POOL.with(|pool| {
        pool.borrow()
            .get(text.as_ref())
            .is_some_and(|pooled| SharedStr::ptr_eq(pooled, text))
    })
}

/// `sys._clear_type_descriptors(type)` (3.14, gh-135228): drop the
/// `__dict__` / `__weakref__` getset descriptors from a heap type's dict
/// so `dataclasses._add_slots` can rebuild the class with `__slots__`
/// without the original class being kept alive by its descriptors.
fn sys_clear_type_descriptors(args: &[Object]) -> Result<Object, RuntimeError> {
    let ty = match args {
        [Object::Type(ty)] => ty,
        [_] => {
            return Err(type_error(
                "_clear_type_descriptors() argument must be a type",
            ))
        }
        _ => {
            return Err(type_error(format!(
                "_clear_type_descriptors() takes exactly one argument ({} given)",
                args.len()
            )))
        }
    };
    if ty.flags.is_builtin || ty.immutable.get() {
        return Err(type_error(format!(
            "cannot clear descriptors of immutable type '{}'",
            ty.qualified_display_name()
        )));
    }
    {
        let mut d = ty.dict.borrow_mut();
        d.shift_remove(&DictKey(Object::from_static("__dict__")));
        d.shift_remove(&DictKey(Object::from_static("__weakref__")));
    }
    ty.bump_attr_version();
    if crate::capi_watchers::types_active() {
        crate::capi_watchers::type_modified(ty);
    }
    Ok(Object::None)
}

fn sys_intern(args: &[Object]) -> Result<Object, RuntimeError> {
    match args.first() {
        Some(s @ Object::Str(text)) => INTERN_POOL.with(|pool| {
            let mut map = pool.borrow_mut();
            if let Some(existing) = map.get(text.as_ref()) {
                Ok(Object::Str(existing.clone()))
            } else {
                map.insert(text.clone());
                Ok(s.clone())
            }
        }),
        // A lone-surrogate-bearing str is still a str to CPython's intern —
        // pathlib interns every path part, and surrogateescape'd filenames
        // carry surrogates (test_pathlib's `P(base + '\udfff')` probes).
        // The WStr identity passes through unpooled: interning is an
        // optimization, and equal-value pooling only matters for the plain
        // Str fast path (test_parts_interning uses ASCII parts).
        Some(s @ Object::WStr(_)) => Ok(s.clone()),
        _ => Err(type_error("sys.intern() argument must be str")),
    }
}

fn sys_getdefaultencoding(args: &[Object]) -> Result<Object, RuntimeError> {
    reject_args("getdefaultencoding", args)?;
    // CPython 3 always returns "utf-8" here.
    Ok(Object::from_static("utf-8"))
}

fn sys_getfilesystemencoding(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::from_static("utf-8"))
}

fn sys_getfilesystemencodeerrors(_args: &[Object]) -> Result<Object, RuntimeError> {
    // POSIX (Linux/macOS) uses `surrogateescape` for the filesystem error
    // handler (CPython `Py_FileSystemDefaultEncodeErrors`); only Windows uses
    // `surrogatepass`. WeavePy targets POSIX, so report `surrogateescape` —
    // this is what PEP 383 round-tripping (`os.fsdecode`/`fsencode`) relies on.
    Ok(Object::from_static("surrogateescape"))
}

fn sys_getframe(
    args: &[Object],
    frame_stack: &crate::object::FrameStack,
) -> Result<Object, RuntimeError> {
    if args.len() > 1 {
        return Err(type_error(format!(
            "_getframe expected at most 1 argument, got {}",
            args.len()
        )));
    }
    let mut depth = match args.first() {
        Some(Object::Int(d)) => *d as usize,
        None => 0,
        _ => return Err(type_error("depth must be an int")),
    };
    // Only the activations up to the one asked for need their shells: the
    // newer ones stay lean.
    match crate::builtins::reentrant_interp() {
        Ok(interp) if Rc::ptr_eq(&interp.frame_stack, frame_stack) => {
            depth = interp.flush_pending_through(depth);
        }
        _ => crate::builtins::sync_frame_spine(),
    }
    // The topmost frame is the currently-executing one, which is
    // the *callee* of `sys._getframe`. CPython considers the
    // calling frame as depth 0; we mirror by indexing from the back.
    let len = frame_stack.borrow().len();
    if depth >= len {
        return Err(value_error("call stack is not deep enough"));
    }
    let idx = len - 1 - depth;
    // RFC 0058: the spine holds cheap shells; the Python-visible
    // frame object is materialised on demand right here.
    match crate::object::materialize_stack_at_lazy(frame_stack, idx) {
        Some(py) => {
            // PEP 578: `sys._getframe` audits with the frame object.
            if crate::trace::any_audit_active() {
                audit_event("sys._getframe", &[Object::Frame(py.clone())])?;
            }
            Ok(Object::Frame(py))
        }
        None => Err(value_error("call stack is not deep enough")),
    }
}

/// `sys._getframemodulename(depth=0)` (3.12+): the `__name__` of the
/// globals of the frame `depth` levels up, or `None` when the stack
/// isn't that deep. Unlike `_getframe` it never raises for shallow
/// stacks and doesn't materialise a frame object.
fn sys_getframemodulename(
    args: &[Object],
    frame_stack: &crate::object::FrameStack,
) -> Result<Object, RuntimeError> {
    let depth = match args.first() {
        Some(o) => match o {
            Object::Int(d) => *d,
            _ => return Err(type_error("depth must be an int")),
        },
        None => 0,
    };
    audit_event("sys._getframemodulename", &[Object::Int(depth)])?;
    if depth < 0 {
        return Ok(Object::None);
    }
    // The globals are read where the activation is, lean or not.
    if let Ok(interp) = crate::builtins::reentrant_interp() {
        if Rc::ptr_eq(&interp.frame_stack, frame_stack) {
            let Some(globals) = interp.frame_globals_at(depth as usize) else {
                return Ok(Object::None);
            };
            let name = globals
                .borrow()
                .get(&crate::object::StrKey("__name__"))
                .cloned();
            return Ok(name.unwrap_or(Object::None));
        }
    }
    crate::builtins::sync_frame_spine();
    let len = frame_stack.borrow().len();
    let depth = depth as usize;
    if depth >= len {
        return Ok(Object::None);
    }
    let idx = len - 1 - depth;
    // The shell's globals are the frame's: no frame object needed.
    let globals = frame_stack.borrow()[idx].globals.clone();
    let name = globals
        .borrow()
        .get(&crate::object::StrKey("__name__"))
        .cloned();
    Ok(name.unwrap_or(Object::None))
}

/// `sys.exception()` (PEP 3134 / 3.11+): the exception instance currently
/// being handled, or `None` if not in an `except`. Equivalent to
/// `sys.exc_info()[1]`. The verbatim CPython `contextlib` relies on this.
fn sys_exception(exc_info_stack: &Rc<RefCell<Vec<Object>>>) -> Result<Object, RuntimeError> {
    let stack = exc_info_stack.borrow();
    Ok(stack
        .last()
        .cloned()
        .or_else(capi_handled_exception_instance)
        .unwrap_or(Object::None))
}

/// The C-API layer's handled exception, when Python code runs with no VM
/// `except` frame on the stack — i.e. it was called from inside a *compiled*
/// `except` block (Cython's `__Pyx_GetException` installs the caught
/// exception via `PyErr_SetHandledException`, which only the C-API layer
/// sees). CPython keeps one `exc_info` chain for both worlds; WeavePy
/// bridges the C side in as the outermost entry.
fn capi_handled_exception_instance() -> Option<Object> {
    crate::foreign::capi_handled_exception()
}

fn sys_exc_info(exc_info_stack: &Rc<RefCell<Vec<Object>>>) -> Result<Object, RuntimeError> {
    let stack = exc_info_stack.borrow();
    let inst = stack
        .last()
        .cloned()
        .or_else(capi_handled_exception_instance);
    if let Some(inst) = inst {
        let type_obj = match &inst {
            Object::Instance(i) => Object::Type(i.cls()),
            _ => Object::None,
        };
        let tb = match &inst {
            Object::Instance(i) => i.slot_get("__traceback__").unwrap_or(Object::None),
            _ => Object::None,
        };
        Ok(Object::new_tuple_array([type_obj, inst, tb]))
    } else {
        Ok(Object::new_tuple_array([
            Object::None,
            Object::None,
            Object::None,
        ]))
    }
}

fn sys_default_excepthook(args: &[Object]) -> Result<Object, RuntimeError> {
    // `sys.__excepthook__(type, value, tb)` — CPython's pristine hook
    // renders the full traceback (source lines, carets, chained
    // causes/contexts) to `sys.stderr`. Route through the Python
    // `traceback` module when an interpreter is on the stack; fall
    // back to a bare "Type: msg" line otherwise.
    if args.len() != 3 {
        return Err(type_error(format!(
            "excepthook expected 3 arguments, got {}",
            args.len()
        )));
    }
    let value = args.get(1).cloned().unwrap_or(Object::None);
    // A non-exception `value` doesn't raise out of the hook — CPython's
    // `PyErr_Display` reports the internal TypeError on stderr instead
    // (test_sys.ExceptHookTest.test_excepthook feeds `('1', 1, 1)`).
    let value_is_exception = matches!(
        &value,
        Object::Instance(i) if i.cls().mro.borrow().iter().any(|t| t.name == "BaseException")
    );
    if !value_is_exception {
        let msg = format!(
            "TypeError: print_exception(): Exception expected for value, {} found\n",
            value.type_name_owned()
        );
        if let Ok(interp) = crate::builtins::reentrant_interp() {
            let g = interp.builtins_dict();
            if let Some(target) = interp.current_sys_attr("stderr") {
                if let Ok(write) = interp.load_attr_public(&target, "write") {
                    let _ = interp.call(&write, &[Object::from_str(msg.clone())], &[], &g);
                    return Ok(Object::None);
                }
            }
        }
        eprint!("{msg}");
        return Ok(Object::None);
    }
    if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: published by `publish_interpreter_ptr` from a
        // `&mut Interpreter` still on the call stack above us; the
        // GIL makes this thread's access exclusive.
        let interp = unsafe { &mut *ptr };
        if interp.print_exception_via_traceback(&value) {
            return Ok(Object::None);
        }
    }
    let kind = match &value {
        Object::Instance(i) => i.cls().name.clone(),
        _ => "Exception".to_owned(),
    };
    let msg = crate::builtin_types::exception_message(&value).unwrap_or_default();
    if msg.is_empty() {
        eprintln!("{kind}");
    } else {
        eprintln!("{kind}: {msg}");
    }
    Ok(Object::None)
}

// Trace and profile hooks live in the runtime's thread-local registry
// (:mod:`crate::trace`) so the VM dispatcher and ``sys.gettrace`` /
// ``sys.getprofile`` see the same value. Line-level event firing
// inside the interpreter dispatch is gated behind RFC 0031; for now
// these accessors are observable but do not call back into the hook
// at every opcode (that requires deeper VM surgery and a perf
// trade-off discussion).

fn sys_settrace(args: &[Object]) -> Result<Object, RuntimeError> {
    audit_event("sys.settrace", &[])?;
    let hook = args.first().cloned().unwrap_or(Object::None);
    crate::trace::set_trace_hook(hook);
    Ok(Object::None)
}

fn sys_addaudithook(args: &[Object]) -> Result<Object, RuntimeError> {
    let hook = args.first().cloned().unwrap_or(Object::None);
    // CPython fires `sys.addaudithook` *before* registering. An
    // existing hook can veto the registration by raising RuntimeError
    // (or a subclass) — the error is swallowed and the hook is simply
    // not added (test_audit test_block_add_hook). Any other exception
    // propagates to the caller.
    if let Err(err) = audit_event("sys.addaudithook", &[]) {
        if err_is_exception_named(&err, "RuntimeError") {
            return Ok(Object::None);
        }
        return Err(err);
    }
    crate::trace::add_audit_hook(hook);
    Ok(Object::None)
}

/// True when `err` is a Python exception whose class (or an MRO
/// ancestor) is named `name`.
pub(crate) fn err_is_exception_named(err: &RuntimeError, name: &str) -> bool {
    let RuntimeError::PyException(pe) = err else {
        return false;
    };
    match &pe.instance {
        Object::Instance(i) => i.cls().mro.borrow().iter().any(|t| t.name == name),
        Object::Type(t) => t.mro.borrow().iter().any(|t| t.name == name),
        _ => false,
    }
}

/// PEP 578 — `sys.audit(event, *args)`. Walks the registered audit
/// hooks and invokes each with `(event, args)`. Stdlib code should
/// prefer [`audit_event`] which inserts the call without paying for
/// the dict lookup.
fn sys_audit(args: &[Object]) -> Result<Object, RuntimeError> {
    let event = match args.first() {
        Some(Object::Str(s)) => s.to_string(),
        Some(other) => {
            return Err(crate::error::type_error(format!(
                "sys.audit() argument 1 must be str, not '{}'",
                other.type_name_owned()
            )))
        }
        None => return Err(crate::error::type_error("sys.audit() missing event name")),
    };
    let rest: Vec<Object> = args.iter().skip(1).cloned().collect();
    audit_event(&event, &rest)?;
    Ok(Object::None)
}

/// Fire a PEP 578 audit event. Stdlib code (and the VM) calls this
/// at documented event sites (`open`, `compile`, `exec`,
/// `socket.connect`, `subprocess.Popen`, `import`, …).
///
/// CPython semantics (`sys_audit_tstate`):
/// - hooks fire in registration order;
/// - the first exception a hook raises *aborts the audited
///   operation* — it propagates to whoever fired the event (this is
///   how hooks veto operations, e.g. test_audit's RuntimeError
///   cascades);
/// - tracing/profiling is disabled while a hook runs unless the hook
///   object has a truthy `__cantrace__` attribute.
pub fn audit_event(event: &str, args: &[Object]) -> Result<(), RuntimeError> {
    if !crate::trace::any_audit_active() {
        return Ok(());
    }
    let hooks = crate::trace::audit_hooks();
    if hooks.is_empty() {
        return Ok(());
    }
    let Some(_guard) = crate::trace::ReentryGuard::acquire() else {
        return Ok(());
    };
    let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() else {
        return Ok(());
    };
    // SAFETY: `ptr` was published by `publish_interpreter_ptr` from
    // a `&mut Interpreter` that is still on the call stack above us
    // (the guard pops on drop). The reentry guard ensures we don't
    // re-enter a Python frame that's currently borrowing the
    // interpreter mutably. Mutation from this thread is exclusive
    // because the VM holds the GIL across the whole audit event.
    let interp = unsafe { &mut *ptr };
    let arg_tuple = Object::tuple_from_slice(args);
    let outer = interp.builtins_dict();
    // `PyThreadState_EnterTracing`: hooks run untraced by default.
    let _suppress = crate::trace::TracingSuppressGuard::enter();
    for hook in hooks {
        let can_trace = match interp.load_attr_public(&hook, "__cantrace__") {
            Ok(v) => v.is_truthy(),
            Err(err) => {
                if err_is_exception_named(&err, "AttributeError") {
                    false
                } else {
                    return Err(err);
                }
            }
        };
        let call_args = [Object::from_str(event), arg_tuple.clone()];
        let result = if can_trace {
            let _allow = crate::trace::TracingAllowGuard::enter();
            interp.call_object_with_globals(&hook, &call_args, &[], &outer)
        } else {
            interp.call_object_with_globals(&hook, &call_args, &[], &outer)
        };
        result?;
    }
    Ok(())
}

fn sys_setprofile(args: &[Object]) -> Result<Object, RuntimeError> {
    audit_event("sys.setprofile", &[])?;
    let hook = args.first().cloned().unwrap_or(Object::None);
    crate::trace::set_profile_hook(hook);
    Ok(Object::None)
}

fn sys_settraceallthreads(args: &[Object]) -> Result<Object, RuntimeError> {
    let hook = args.first().cloned().unwrap_or(Object::None);
    crate::trace::set_trace_all_threads(hook);
    Ok(Object::None)
}

fn sys_setprofileallthreads(args: &[Object]) -> Result<Object, RuntimeError> {
    let hook = args.first().cloned().unwrap_or(Object::None);
    crate::trace::set_profile_all_threads(hook);
    Ok(Object::None)
}

/// `sys._jit` (CPython 3.14): the observation surface for CPython's
/// experimental copy-and-patch JIT. WeavePy's own tier-2 JIT is not that
/// machinery and does not tag frames the way `sys._jit.is_active` reports,
/// so all three predicates answer `False`, like a CPython built without
/// `--enable-experimental-jit` (`test.support` derives
/// `requires_jit_enabled` / `requires_jit_disabled` from `is_enabled`).
fn build_jit_module() -> Object {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("sys._jit"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Utilities for observing just-in-time compilation."),
        );
        d.insert(
            DictKey(Object::from_static("is_available")),
            builtin("is_available", |_args| Ok(Object::Bool(false))),
        );
        d.insert(
            DictKey(Object::from_static("is_enabled")),
            builtin("is_enabled", |_args| Ok(Object::Bool(false))),
        );
        d.insert(
            DictKey(Object::from_static("is_active")),
            builtin("is_active", |_args| Ok(Object::Bool(false))),
        );
    }
    Object::Module(Rc::new(PyModule {
        name: "sys._jit".to_owned(),
        filename: None,
        dict,
    }))
}

fn sys_gettrace(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(crate::trace::trace_hook_raw().map_or(Object::None, |h| h.shown()))
}

fn sys_getprofile(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(crate::trace::profile_hook_raw().map_or(Object::None, |h| h.shown()))
}

/// Best-effort CPython-shaped `sys.getsizeof` estimate. Shared with
/// `tracemalloc`'s per-object accounting so `get_traced_memory()` and
/// `sys.getsizeof` agree (`test_tracemalloc.test_get_traced_memory`
/// computes the expected traced size from `sys.getsizeof(b'')`).
pub(crate) fn sizeof_estimate(o: &Object) -> i64 {
    match o {
        Object::Int(_) | Object::Float(_) | Object::Bool(_) | Object::None => 28,
        // CPython's compact-unicode layout: 40-byte ASCII struct or 56-byte
        // wide struct, plus len+1 units of the kind width
        // (test_str.test_raiseMemError pins all four kinds).
        Object::Str(s) => {
            let len = crate::object::str_char_len(s) as i64;
            match s.chars().map(u32::from).max().unwrap_or(0) {
                0..=0x7f => 40 + len + 1,
                0x80..=0xff => 56 + (len + 1),
                0x100..=0xffff => 56 + 2 * (len + 1),
                _ => 56 + 4 * (len + 1),
            }
        }
        Object::WStr(s) => {
            let len = s.len() as i64;
            match s.iter().copied().max().unwrap_or(0) {
                0..=0x7f => 40 + len + 1,
                0x80..=0xff => 56 + (len + 1),
                0x100..=0xffff => 56 + 2 * (len + 1),
                _ => 56 + 4 * (len + 1),
            }
        }
        Object::Bytes(b) => 33 + b.len() as i64,
        Object::ByteArray(b) => 56 + b.borrow().len() as i64,
        Object::List(l) => 56 + (l.borrow().len() as i64) * 8,
        Object::Tuple(t) => 40 + (t.len() as i64) * 8,
        Object::Dict(d) => 64 + (d.borrow().len() as i64) * 16,
        Object::Set(s) => 216 + (s.borrow().len() as i64) * 16,
        Object::FrozenSet(s) => 216 + (s.len() as i64) * 16,
        // CPython: `sys.getsizeof(cell)` is 40 on 64-bit builds.
        Object::Cell(_) => 40,
        // CPython `memoryobject.c`: sizeof(PyMemoryViewObject) embeds one
        // shape/strides/suboffsets triple, plus one more per extra
        // dimension (test_buffer.test_memoryview_sizeof pins the layout).
        Object::MemoryView(mv) => {
            let ptr = std::mem::size_of::<usize>() as i64;
            let ndim = mv.shape_dims().len().max(1) as i64;
            18 * ptr + 3 * ptr * ndim
        }
        _ => 16,
    }
}

fn sys_getsizeof(args: &[Object]) -> Result<Object, RuntimeError> {
    // A foreign extension object reports its real C `__sizeof__`
    // (CPython's `sys.getsizeof` calls the type slot) — a numpy
    // scalar's struct size, not our 16-byte proxy guess
    // (test_scalarmath.TestSizeOf pins `getsizeof(x) > x.nbytes`,
    // which 16 fails for complex128/longdouble — RFC 0076 WS1).
    if let Some(Object::Foreign(s)) = args.first() {
        if let Ok(m) = crate::foreign::getattr(s, "__sizeof__") {
            if let Ok(v @ (Object::Int(_) | Object::Long(_))) = obj_call_no_args(&m) {
                return Ok(v);
            }
        }
    }
    // CPython's `getsizeof` is a per-object slot. We answer with a
    // best-effort estimate so user code doesn't crash, but make no
    // promise of accuracy.
    let size = args.first().map(sizeof_estimate).unwrap_or(0);
    Ok(Object::Int(size))
}

/// Call an already-bound zero-argument callable (a foreign
/// `__sizeof__` method), preferring the bridge, falling back to the
/// running interpreter for VM-shaped callables.
fn obj_call_no_args(m: &Object) -> Result<Object, RuntimeError> {
    if let Object::Foreign(f) = m {
        return crate::foreign::call(f, &[], &[]);
    }
    let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() else {
        return Err(crate::error::type_error("no active interpreter"));
    };
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    let g = interp.builtins_dict();
    interp.call(m, &[], &[], &g)
}

/// CPython 3.14 `sys.flags` struct-sequence field order. `tuple(sys.flags)`
/// must yield these in exactly this order (`test_multiprocessing` /
/// `test_sys` compare `sys.flags` across a spawned child via the tuple form).
pub(crate) const SYS_FLAGS_FIELDS: &[&str] = &[
    "debug",
    "inspect",
    "interactive",
    "optimize",
    "dont_write_bytecode",
    "no_user_site",
    "no_site",
    "ignore_environment",
    "verbose",
    "bytes_warning",
    "quiet",
    "hash_randomization",
    "isolated",
    "dev_mode",
    "utf8_mode",
    "warn_default_encoding",
    "safe_path",
    "int_max_str_digits",
];

/// The attribute-only tail of 3.14's `sys.flags` (`n_in_sequence` stops
/// at `int_max_str_digits`, so these never appear in `tuple(sys.flags)`).
pub(crate) const SYS_FLAGS_HIDDEN: &[&str] =
    &["gil", "thread_inherit_context", "context_aware_warnings"];

/// `sys.version_info` (and `sys.implementation.version`) — CPython's
/// `PyStructSequence` with named fields; `sys.version_info.major` is
/// one of the most common introspection idioms in the ecosystem
/// (RFC 0055 WS1: `test_venv`'s zip-path probe and `test_embed`'s
/// first failure were both this attribute).
const VERSION_INFO_FIELDS: &[&str] = &["major", "minor", "micro", "releaselevel", "serial"];

/// The visible (tuple-indexed) fields of `sys.getwindowsversion()` —
/// CPython's `windows_version_fields` has `n_in_sequence = 5`; the
/// remaining five members are attribute-only.
#[cfg(windows)]
const WINDOWS_VERSION_VISIBLE: [&str; 5] = ["major", "minor", "build", "platform", "service_pack"];

/// The `HMODULE` of the runtime DLL (`python314.dll`, following
/// `weavepy_version::PYLIB_STEM`) when this interpreter is running out
/// of it (RFC 0064 WS1: the shipped exe is a shim that loads it), 0 when
/// statically linked (embedder test harnesses). `GetModuleHandleW`
/// peeks at the process's loaded-module list without loading anything
/// and without taking a reference.
#[cfg(windows)]
fn python_dll_handle() -> i64 {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    // The DLL name as NUL-terminated UTF-16. Derived from the version
    // crate so a CPython switch (3.13 -> 3.14 hardcoded "python313.dll"
    // here and `sys.dllhandle` silently reported 0 under the shim) can't
    // leave it behind.
    const DLL_NAME: &str = weavepy_version::vconcat!(weavepy_version::PYLIB_STEM, ".dll");
    let mut name: Vec<u16> = DLL_NAME.encode_utf16().collect();
    name.push(0);
    // SAFETY: `name` is a valid NUL-terminated UTF-16 string that
    // outlives the call.
    let handle = unsafe { GetModuleHandleW(name.as_ptr()) };
    handle as usize as i64
}

/// `sys.getwindowsversion()` — the 10-member struct sequence of
/// `Python/sysmodule.c`'s `sys_getwindowsversion_impl`. Sourced from
/// ntdll's `RtlGetVersion` rather than `GetVersionExW`: the latter lies
/// under the compatibility-manifest shims (an unmanifested process is
/// told "6.2" forever), which is the same problem CPython works around
/// by re-reading kernel32.dll's version resource. RtlGetVersion reports
/// the true version, so `platform_version` comes from the same call.
#[cfg(windows)]
fn sys_getwindowsversion(_args: &[Object]) -> Result<Object, RuntimeError> {
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOEXW;
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OSVERSIONINFOEXW) -> i32;
    }
    let mut info: OSVERSIONINFOEXW = unsafe { std::mem::zeroed() };
    info.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOEXW>() as u32;
    // NTSTATUS 0 == STATUS_SUCCESS; the call cannot fail for a
    // correctly-sized buffer, but stay honest anyway.
    if unsafe { RtlGetVersion(&raw mut info) } != 0 {
        return Err(crate::error::os_error("RtlGetVersion failed"));
    }
    let ty = crate::stdlib::os::struct_seq_type_layout(
        "getwindowsversion",
        "sys",
        [
            "major",
            "minor",
            "build",
            "platform",
            "service_pack",
            "service_pack_major",
            "service_pack_minor",
            "suite_mask",
            "product_type",
            "platform_version",
        ]
        .iter()
        .map(|f| Some(*f))
        .collect(),
        WINDOWS_VERSION_VISIBLE.len(),
    );
    let visible = vec![
        Object::Int(i64::from(info.dwMajorVersion)),
        Object::Int(i64::from(info.dwMinorVersion)),
        Object::Int(i64::from(info.dwBuildNumber)),
        Object::Int(i64::from(info.dwPlatformId)),
        Object::from_str(crate::stdlib::nt_support::from_wide_nul(&info.szCSDVersion)),
    ];
    let obj = crate::stdlib::os::struct_seq_instance(ty, &WINDOWS_VERSION_VISIBLE, visible);
    // The five hidden named members (attribute-only, exactly like
    // `time.struct_time`'s `tm_zone`/`tm_gmtoff` extras): fill them
    // straight into the instance dict, which bypasses the readonly
    // `__setattr__` guard the struct-seq type installs.
    if let Object::Instance(inst) = &obj {
        let mut d = inst.dict_cell().borrow_mut();
        d.insert(
            DictKey(Object::from_static("service_pack_major")),
            Object::Int(i64::from(info.wServicePackMajor)),
        );
        d.insert(
            DictKey(Object::from_static("service_pack_minor")),
            Object::Int(i64::from(info.wServicePackMinor)),
        );
        d.insert(
            DictKey(Object::from_static("suite_mask")),
            Object::Int(i64::from(info.wSuiteMask)),
        );
        d.insert(
            DictKey(Object::from_static("product_type")),
            Object::Int(i64::from(info.wProductType)),
        );
        d.insert(
            DictKey(Object::from_static("platform_version")),
            Object::new_tuple_array([
                Object::Int(i64::from(info.dwMajorVersion)),
                Object::Int(i64::from(info.dwMinorVersion)),
                Object::Int(i64::from(info.dwBuildNumber)),
            ]),
        );
    }
    Ok(obj)
}

/// Mark a sys struct-sequence type as non-instantiable — CPython
/// creates `sys.version_info` / `sys.flags` with
/// `Py_TPFLAGS_DISALLOW_INSTANTIATION` (test_sys
/// test_sys_version_info_no_instantiation / test_sys_flags_no_…).
fn disallow_instantiation(ty: &Rc<crate::types::TypeObject>, qualname: &'static str) {
    use crate::object::BuiltinFn;
    let mut d = ty.dict.borrow_mut();
    let key = DictKey(Object::from_static("__new__"));
    if d.get(&key).is_some() {
        return;
    }
    d.insert(
        key,
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__new__",
            binds_instance: false,
            call: Box::new(move |_args| {
                Err(type_error(format!("cannot create '{qualname}' instances")))
            }),
            call_kw: None,
        })),
    );
}

fn version_info_value() -> Object {
    let ty = crate::stdlib::os::struct_seq_type("version_info", "sys", VERSION_INFO_FIELDS);
    disallow_instantiation(&ty, "sys.version_info");
    let values = vec![
        Object::Int(PY_VERSION.0),
        Object::Int(PY_VERSION.1),
        Object::Int(PY_VERSION.2),
        Object::from_static("final"),
        Object::Int(0),
    ];
    crate::stdlib::os::struct_seq_instance(ty, VERSION_INFO_FIELDS, values)
}

fn sys_flags_value() -> Object {
    // CPython exposes `sys.flags` as a real `PyStructSequence` (a `tuple`
    // subclass): addressable by attribute (`sys.flags.optimize`) *and* by
    // index, with `len()`/iteration over the field values. `tuple(sys.flags)`
    // is used by `test_multiprocessing` to round-trip flags through a spawned
    // child, so a plain namespace (not iterable) is insufficient.
    // 3.14's `flags` carries `gil`, `thread_inherit_context`, and
    // `context_aware_warnings` as *hidden* named fields: reachable by
    // attribute but excluded from `len()`/indexing/iteration
    // (`len(sys.flags) == 18` in test_sys.test_sys_flags while
    // test_cmd_line.test_python_gil reads `sys.flags.gil` and
    // `_py_warnings`/`threading` read the two context flags).
    let slots: Vec<Option<&'static str>> = SYS_FLAGS_FIELDS
        .iter()
        .chain(SYS_FLAGS_HIDDEN.iter())
        .map(|f| Some(*f))
        .collect();
    let ty =
        crate::stdlib::os::struct_seq_type_layout("flags", "sys", slots, SYS_FLAGS_FIELDS.len());
    disallow_instantiation(&ty, "sys.flags");
    let values: Vec<Object> = SYS_FLAGS_FIELDS
        .iter()
        .map(|f| match *f {
            // CPython's default cap on int<->str conversion size (PEP 0467 /
            // `-X int_max_str_digits`). test_int reads this off `sys.flags`.
            "int_max_str_digits" => Object::Int(4300),
            // WeavePy stores `str` as UTF-8, so UTF-8 mode is on unless the
            // CLI explicitly passes `-X utf8=0` (applied in apply_run_options).
            "utf8_mode" => Object::Int(1),
            // The two bool fields on CPython's `sys.flags`.
            "dev_mode" | "safe_path" => Object::Bool(false),
            _ => Object::Int(0),
        })
        .collect();
    let flags = crate::stdlib::os::struct_seq_instance(ty, SYS_FLAGS_FIELDS, values);
    if let Object::Instance(inst) = &flags {
        let mut dict = inst.dict_cell().borrow_mut();
        // This build always runs with the GIL (no free-threading), and
        // the two PEP 649-era context flags take their 3.14 GIL-build
        // defaults (both off; `-X thread_inherit_context=1` /
        // `-X context_aware_warnings=1` flip them in apply_run_options).
        dict.insert(DictKey(Object::from_static("gil")), Object::Int(1));
        dict.insert(
            DictKey(Object::from_static("thread_inherit_context")),
            Object::Int(0),
        );
        dict.insert(
            DictKey(Object::from_static("context_aware_warnings")),
            Object::Int(0),
        );
    }
    flags
}

/// `sys.float_info` field order (CPython `floatinfo_fields`).
const FLOAT_INFO_FIELDS: &[&str] = &[
    "max",
    "max_exp",
    "max_10_exp",
    "min",
    "min_exp",
    "min_10_exp",
    "dig",
    "mant_dig",
    "epsilon",
    "radix",
    "rounds",
];

fn sys_float_info() -> Object {
    // A real struct sequence (`len(sys.float_info) == 11`, indexable,
    // attribute access) — test_sys test_attributes counts it.
    let ty = crate::stdlib::os::struct_seq_type("float_info", "sys", FLOAT_INFO_FIELDS);
    let values = vec![
        Object::Float(f64::MAX),
        Object::Int(1024),
        Object::Int(308),
        Object::Float(f64::MIN_POSITIVE),
        Object::Int(-1021),
        Object::Int(-307),
        Object::Int(15),
        Object::Int(53),
        Object::Float(f64::EPSILON),
        Object::Int(2),
        Object::Int(1),
    ];
    crate::stdlib::os::struct_seq_instance(ty, FLOAT_INFO_FIELDS, values)
}

/// `sys.int_info` field order (CPython `int_info_fields`).
const INT_INFO_FIELDS: &[&str] = &[
    "bits_per_digit",
    "sizeof_digit",
    "default_max_str_digits",
    "str_digits_check_threshold",
];

fn sys_int_info() -> Object {
    let ty = crate::stdlib::os::struct_seq_type("int_info", "sys", INT_INFO_FIELDS);
    let values = vec![
        Object::Int(30),
        Object::Int(4),
        Object::Int(4300),
        Object::Int(640),
    ];
    crate::stdlib::os::struct_seq_instance(ty, INT_INFO_FIELDS, values)
}

/// `sys.hash_info` field order (CPython `hash_info_fields`).
const HASH_INFO_FIELDS: &[&str] = &[
    "width",
    "modulus",
    "inf",
    "nan",
    "imag",
    "algorithm",
    "hash_bits",
    "seed_bits",
    "cutoff",
];

fn sys_hash_info() -> Object {
    let ty = crate::stdlib::os::struct_seq_type("hash_info", "sys", HASH_INFO_FIELDS);
    // `_PyHASH_MODULUS` on a 64-bit build is the Mersenne prime 2**61-1,
    // which is also the modulus `python_int_hash`/`py_hash_double` reduce
    // through. test_numeric_tower derives `_PyHASH_MODULUS` from this field
    // and checks exact Fraction hashes against it, so it must match.
    let values = vec![
        Object::Int(64),
        Object::Int((1i64 << 61) - 1),
        Object::Int(314_159),
        Object::Int(0),
        Object::Int(1_000_003),
        Object::from_static("siphash13"),
        Object::Int(64),
        Object::Int(128),
        Object::Int(0),
    ];
    crate::stdlib::os::struct_seq_instance(ty, HASH_INFO_FIELDS, values)
}

/// Whether `name` is a documented stdlib module name. The module
/// shadowing diagnostics (attribute miss / `IMPORT_FROM` on a module
/// whose file sits in the script directory) consult this, mirroring
/// CPython's `sys.stdlib_module_names` lookup (error path only, so
/// rebuilding the set is acceptable).
pub fn is_stdlib_module_name(name: &str) -> bool {
    match stdlib_module_names_value() {
        Object::FrozenSet(s) => s.contains(&DictKey(Object::from_str(name))),
        _ => false,
    }
}

/// `sys.stdlib_module_names` — the documented set of standard-
/// library module names. CPython 3.14 ships a frozenset; we
/// mirror that with a [`Object::FrozenSet`].
fn stdlib_module_names_value() -> Object {
    use crate::object::SetData;
    let names: &[&'static str] = &[
        "__future__",
        "_abc",
        "_aix_support",
        "_android_support",
        "_apple_support",
        "_ast",
        "_ast_unparse",
        "_asyncio",
        "_bisect",
        "_blake2",
        "_bz2",
        "_codecs",
        "_codecs_cn",
        "_codecs_hk",
        "_codecs_iso2022",
        "_codecs_jp",
        "_codecs_kr",
        "_codecs_tw",
        "_collections",
        "_collections_abc",
        "_colorize",
        "_compat_pickle",
        "_contextvars",
        "_csv",
        "_ctypes",
        "_curses",
        "_curses_panel",
        "_datetime",
        "_dbm",
        "_decimal",
        "_elementtree",
        "_frozen_importlib",
        "_frozen_importlib_external",
        "_functools",
        "_gdbm",
        "_hashlib",
        "_heapq",
        "_hmac",
        "_imp",
        "_interpchannels",
        "_interpqueues",
        "_interpreters",
        "_io",
        "_ios_support",
        "_json",
        "_locale",
        "_lsprof",
        "_lzma",
        "_markupbase",
        "_md5",
        "_multibytecodec",
        "_multiprocessing",
        "_opcode",
        "_opcode_metadata",
        "_operator",
        "_osx_support",
        "_overlapped",
        "_pickle",
        "_posixshmem",
        "_posixsubprocess",
        "_py_abc",
        "_py_warnings",
        "_pydatetime",
        "_pydecimal",
        "_pyio",
        "_pylong",
        "_pyrepl",
        "_queue",
        "_random",
        "_remote_debugging",
        "_scproxy",
        "_sha1",
        "_sha2",
        "_sha3",
        "_signal",
        "_sitebuiltins",
        "_socket",
        "_sqlite3",
        "_sre",
        "_ssl",
        "_stat",
        "_statistics",
        "_string",
        "_strptime",
        "_struct",
        "_suggestions",
        "_symtable",
        "_sysconfig",
        "_thread",
        "_threading_local",
        "_tkinter",
        "_tokenize",
        "_tracemalloc",
        "_types",
        "_typing",
        "_uuid",
        "_warnings",
        "_weakref",
        "_weakrefset",
        "_winapi",
        "_wmi",
        "_zoneinfo",
        "_zstd",
        "abc",
        "annotationlib",
        "antigravity",
        "argparse",
        "array",
        "ast",
        "asyncio",
        "atexit",
        "base64",
        "bdb",
        "binascii",
        "bisect",
        "builtins",
        "bz2",
        "cProfile",
        "calendar",
        "cmath",
        "cmd",
        "code",
        "codecs",
        "codeop",
        "collections",
        "colorsys",
        "compileall",
        "compression",
        "concurrent",
        "configparser",
        "contextlib",
        "contextvars",
        "copy",
        "copyreg",
        "csv",
        "ctypes",
        "curses",
        "dataclasses",
        "datetime",
        "dbm",
        "decimal",
        "difflib",
        "dis",
        "doctest",
        "email",
        "encodings",
        "ensurepip",
        "enum",
        "errno",
        "faulthandler",
        "fcntl",
        "filecmp",
        "fileinput",
        "fnmatch",
        "fractions",
        "ftplib",
        "functools",
        "gc",
        "genericpath",
        "getopt",
        "getpass",
        "gettext",
        "glob",
        "graphlib",
        "grp",
        "gzip",
        "hashlib",
        "heapq",
        "hmac",
        "html",
        "http",
        "idlelib",
        "imaplib",
        "importlib",
        "inspect",
        "io",
        "ipaddress",
        "itertools",
        "json",
        "keyword",
        "linecache",
        "locale",
        "logging",
        "lzma",
        "mailbox",
        "marshal",
        "math",
        "mimetypes",
        "mmap",
        "modulefinder",
        "msvcrt",
        "multiprocessing",
        "netrc",
        "nt",
        "ntpath",
        "nturl2path",
        "numbers",
        "opcode",
        "operator",
        "optparse",
        "os",
        "pathlib",
        "pdb",
        "pickle",
        "pickletools",
        "pkgutil",
        "platform",
        "plistlib",
        "poplib",
        "posix",
        "posixpath",
        "pprint",
        "profile",
        "pstats",
        "pty",
        "pwd",
        "py_compile",
        "pyclbr",
        "pydoc",
        "pydoc_data",
        "pyexpat",
        "queue",
        "quopri",
        "random",
        "re",
        "readline",
        "reprlib",
        "resource",
        "rlcompleter",
        "runpy",
        "sched",
        "secrets",
        "select",
        "selectors",
        "shelve",
        "shlex",
        "shutil",
        "signal",
        "site",
        "smtplib",
        "socket",
        "socketserver",
        "sqlite3",
        "sre_compile",
        "sre_constants",
        "sre_parse",
        "ssl",
        "stat",
        "statistics",
        "string",
        "stringprep",
        "struct",
        "subprocess",
        "symtable",
        "sys",
        "sysconfig",
        "syslog",
        "tabnanny",
        "tarfile",
        "tempfile",
        "termios",
        "textwrap",
        "this",
        "threading",
        "time",
        "timeit",
        "tkinter",
        "token",
        "tokenize",
        "tomllib",
        "trace",
        "traceback",
        "tracemalloc",
        "tty",
        "turtle",
        "turtledemo",
        "types",
        "typing",
        "unicodedata",
        "unittest",
        "urllib",
        "uuid",
        "venv",
        "warnings",
        "wave",
        "weakref",
        "webbrowser",
        "winreg",
        "winsound",
        "wsgiref",
        "xml",
        "xmlrpc",
        "zipapp",
        "zipfile",
        "zipimport",
        "zlib",
        "zoneinfo",
    ];
    let mut set = SetData::default();
    for n in names {
        set.insert(DictKey(Object::from_static(n)));
    }
    // Two-shot to dodge the 200-element array literal limit.
    for n in &[
        "readline",
        "reprlib",
        "resource",
        "rlcompleter",
        "runpy",
        "sched",
        "secrets",
        "select",
        "selectors",
        "shelve",
        "shlex",
        "shutil",
        "signal",
        "site",
        "smtplib",
        "socket",
        "socketserver",
        "sqlite3",
        "sre_compile",
        "sre_constants",
        "sre_parse",
        "ssl",
        "stat",
        "statistics",
        "string",
        "stringprep",
        "struct",
        "subprocess",
        "symtable",
        "sys",
        "sysconfig",
        "syslog",
        "tabnanny",
        "tarfile",
        "tempfile",
        "termios",
        "textwrap",
        "threading",
        "time",
        "timeit",
        "tkinter",
        "token",
        "tokenize",
        "tomllib",
        "trace",
        "traceback",
        "tracemalloc",
        "tty",
        "turtle",
        "turtledemo",
        "types",
        "typing",
        "unicodedata",
        "unittest",
        "urllib",
        "uuid",
        "venv",
        "warnings",
        "wave",
        "weakref",
        "webbrowser",
        "winreg",
        "winsound",
        "wsgiref",
        "xml",
        "xmlrpc",
        "zipapp",
        "zipfile",
        "zipimport",
        "zlib",
        "zoneinfo",
    ] {
        set.insert(DictKey(Object::from_static(n)));
    }
    Object::FrozenSet(Rc::new(crate::object::FrozenSetObj::new(set)))
}

/// `sys.getrefcount(obj)` — best-effort, derived from the real
/// `Rc::strong_count` of the payload. The collector and the weakref
/// registry hold no strong references; clones held only by the C-API
/// layer's caches are discounted so the number tracks *program-visible*
/// bindings. `+1` accounts for the argument reference, like CPython. The
/// exact number is implementation-specific even in CPython.
fn sys_getrefcount(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(obj) = args.first() else {
        return Err(type_error("getrefcount() takes exactly 1 argument"));
    };
    let strong = crate::gc_trace::strong_count_for(obj);
    if crate::rc::is_pinned(strong) {
        // (As an immortal object's, of which CPython's free-threaded build
        // has more too.)
        return Ok(Object::Int(3_221_225_472));
    }
    // Clones held only by the C-API layer's pin caches (a parked
    // argument-pinned identity box, a dead-except-pin scalar/tuple pin —
    // RFC 0076 WS1) are infrastructure too: on CPython the corresponding
    // memory is already freed, so the references must not count.
    let pinned = crate::gc_trace::pin_clone_count(obj);
    // Raw C refs taken with the inline `Py_INCREF` macro carry no `Rc`
    // clone; count the body's surplus over the C layer's single pin
    // (test_nditer test_iter_refcount — RFC 0076 WS1).
    let extra_c = crate::gc_trace::extra_c_refs(obj);
    // The clone in our `args` slice plays the role of CPython's
    // "+1 for the argument reference" — no extra increment needed...
    // unless CPython wouldn't have taken one at all (a borrowed load).
    let borrowed = borrowed_argument_discount(obj);
    let visible = strong
        .saturating_sub(pinned)
        .saturating_sub(borrowed)
        .saturating_add(extra_c);
    Ok(Object::Int(visible.max(1) as i64))
}

/// CPython 3.14's `LOAD_FAST_BORROW` (gh-130704) pushes a *borrowed*
/// reference: `sys.getrefcount(x)` on a local that the compiler's
/// liveness pass proved safe to borrow reads 1 lower than 3.13 did,
/// because the argument slot never took its own `Py_INCREF`. WeavePy
/// executes every fast load as a plain clone (the borrow is a wire-form
/// mark, `CodeObject::wire_marks`), so recover the CPython number by
/// looking at the caller's instruction just before the `CALL`: when it
/// is a borrow-marked fast load of a slot still bound to `obj`, the
/// argument clone corresponds to a reference CPython never counted.
fn borrowed_argument_discount(obj: &Object) -> usize {
    use weavepy_compiler::bytecode::{wire, OpCode};
    crate::builtins::sync_frame_spine();
    let Some(handles) = crate::vm_singletons::current_thread_handles() else {
        return 0;
    };
    let shell = handles.frame_stack.borrow().last().cloned();
    let Some(shell) = shell else {
        return 0;
    };
    // `lasti` mirrors the pc of the executing `CALL`; the last argument
    // was pushed by the instruction before it.
    let call_pc = shell.lasti.load(std::sync::atomic::Ordering::Relaxed) as usize;
    let Some(load_pc) = call_pc.checked_sub(1) else {
        return 0;
    };
    let code = &shell.code;
    let Some(ins) = code.instructions.plain().get(load_pc) else {
        return 0;
    };
    let is_borrow = code
        .wire_marks
        .get(load_pc)
        .is_some_and(|m| m & wire::BORROW != 0);
    if !is_borrow {
        return 0;
    }
    let slot = match ins.op {
        OpCode::LoadFast => ins.arg,
        // Fused pair: the second (top-of-stack) load is the argument.
        OpCode::LoadFastLoadFast => ins.arg & 15,
        _ => return 0,
    } as usize;
    let locals = shell.locals.borrow();
    usize::from(locals.get(slot).is_some_and(|v| v.is_same(obj)))
}

thread_local! {
    /// PEP 565-era coroutine origin tracking depth
    /// (`sys.set_coroutine_origin_tracking_depth`). Per-thread in
    /// CPython (a `PyThreadState` field).
    static CORO_ORIGIN_DEPTH: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Whether any thread ever set a nonzero coroutine origin tracking depth:
/// until one does, every thread's depth is `0` without a thread-local read
/// (the coroutine constructors ask on every call).
static CORO_ORIGIN_EVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Current `sys.get_coroutine_origin_tracking_depth()` value; read by
/// the interpreter when constructing coroutine objects.
#[inline]
pub fn coroutine_origin_tracking_depth() -> i64 {
    if !CORO_ORIGIN_EVER.load(std::sync::atomic::Ordering::Relaxed) {
        return 0;
    }
    CORO_ORIGIN_DEPTH.with(std::cell::Cell::get)
}

fn sys_set_coroutine_origin_tracking_depth(args: &[Object]) -> Result<Object, RuntimeError> {
    let depth = match args.first() {
        Some(Object::Int(i)) => *i,
        Some(Object::Bool(b)) => i64::from(*b),
        _ => {
            return Err(type_error(
                "set_coroutine_origin_tracking_depth() takes an integer",
            ))
        }
    };
    if depth < 0 {
        return Err(crate::error::value_error("depth must be >= 0"));
    }
    if depth != 0 {
        CORO_ORIGIN_EVER.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    CORO_ORIGIN_DEPTH.with(|c| c.set(depth));
    Ok(Object::None)
}

thread_local! {
    /// PEP 525 `sys.set_asyncgen_hooks` — `(firstiter, finalizer)`.
    /// Per-thread in CPython (a `PyThreadState` field).
    static ASYNCGEN_HOOKS: crate::gil::ReleaseUnderGil<std::cell::RefCell<(Object, Object)>> = const { crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new((Object::None, Object::None))) };
}

/// For an OS thread that goes on to run another Python thread (see
/// `thread_real`'s worker pool): the default coroutine origin tracking depth, asyncgen hooks,
/// `int_max_str_digits` and switch interval, as a new thread starts with.
pub(crate) fn reset_thread() {
    let _ = CORO_ORIGIN_DEPTH.try_with(|d| d.set(0));
    let old = ASYNCGEN_HOOKS
        .try_with(|h| std::mem::replace(&mut *h.borrow_mut(), (Object::None, Object::None)));
    drop(old);
    let _ = INT_MAX_STR_DIGITS.try_with(|d| d.set(4300));
    let _ = SWITCH_INTERVAL.try_with(|d| d.set(0.005));
}

/// The currently-installed `(firstiter, finalizer)` asyncgen hooks.
pub fn asyncgen_hooks() -> (Object, Object) {
    ASYNCGEN_HOOKS.with(|h| h.borrow().clone())
}

fn check_asyncgen_hook(v: &Object, which: &str) -> Result<(), RuntimeError> {
    let callable = matches!(
        v,
        Object::Function(_)
            | Object::Builtin(_)
            | Object::BoundMethod(_)
            | Object::Type(_)
            | Object::StaticMethod(_)
    ) || matches!(v, Object::Instance(inst) if inst.cls().lookup("__call__").is_some());
    if matches!(v, Object::None) || callable {
        Ok(())
    } else {
        Err(type_error(format!(
            "callable {which} expected, got {}",
            v.type_name_owned()
        )))
    }
}

fn sys_set_asyncgen_hooks(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let mut firstiter = args.first().cloned();
    let mut finalizer = args.get(1).cloned();
    for (k, v) in kwargs {
        match k.as_str() {
            "firstiter" => firstiter = Some(v.clone()),
            "finalizer" => finalizer = Some(v.clone()),
            other => {
                return Err(type_error(format!(
                    "set_asyncgen_hooks() got an unexpected keyword argument '{other}'"
                )))
            }
        }
    }
    if let Some(f) = &firstiter {
        check_asyncgen_hook(f, "firstiter")?;
    }
    if let Some(f) = &finalizer {
        check_asyncgen_hook(f, "finalizer")?;
    }
    ASYNCGEN_HOOKS.with(|h| {
        let mut h = h.borrow_mut();
        if let Some(f) = firstiter {
            h.0 = f;
        }
        if let Some(f) = finalizer {
            h.1 = f;
        }
    });
    Ok(Object::None)
}

const ASYNCGEN_HOOKS_FIELDS: &[&str] = &["firstiter", "finalizer"];

fn sys_get_asyncgen_hooks(_args: &[Object]) -> Result<Object, RuntimeError> {
    // CPython returns the `sys.asyncgen_hooks` struct sequence
    // (`AsyncGenHooksType`, a tuple subclass with named fields), not a
    // bare tuple — test_embed's finalize_structseq leg checks
    // `__bases__ == (tuple,)` on it (bpo-46417).
    let (firstiter, finalizer) = asyncgen_hooks();
    let ty = crate::stdlib::os::struct_seq_type("asyncgen_hooks", "sys", ASYNCGEN_HOOKS_FIELDS);
    disallow_instantiation(&ty, "sys.asyncgen_hooks");
    Ok(crate::stdlib::os::struct_seq_instance(
        ty,
        ASYNCGEN_HOOKS_FIELDS,
        vec![firstiter, finalizer],
    ))
}

/// Default `sys.displayhook`: if the value is None do nothing,
/// otherwise print `repr(value)` and stash on
/// `builtins._`. Matches CPython's reference implementation.
/// PEP 553 default `sys.breakpointhook`. Mirrors CPython's
/// `sysmodule.c:sys_breakpointhook`: consult `$PYTHONBREAKPOINT`
/// (`os.environ` writes through to the process env, so
/// `EnvironmentVarGuard` changes are visible here), resolve the dotted
/// callable fresh on every call (so `unittest.mock.patch('pdb.set_trace')`
/// intercepts), and warn `RuntimeWarning` on an unimportable value.
fn sys_breakpointhook_kw(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr().ok_or_else(|| {
        crate::error::runtime_error("sys.breakpointhook requires a running interpreter")
    })?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    let envar = std::env::var("PYTHONBREAKPOINT").unwrap_or_default();
    if envar == "0" {
        return Ok(Object::None);
    }
    let hookname = if envar.is_empty() {
        "pdb.set_trace".to_owned()
    } else {
        envar.clone()
    };
    let (modname, funcname) = match hookname.rfind('.') {
        Some(i) => (hookname[..i].to_owned(), hookname[i + 1..].to_owned()),
        None => ("builtins".to_owned(), hookname.clone()),
    };
    let hook = if modname.is_empty() || funcname.is_empty() {
        None
    } else {
        match interp.import_path(&modname) {
            Ok(module) => interp.load_attr_public(&module, &funcname).ok(),
            Err(_) => None,
        }
    };
    let Some(hook) = hook else {
        interp.warn_runtime_from_builtin(format!(
            "Ignoring unimportable $PYTHONBREAKPOINT: \"{envar}\""
        ))?;
        return Ok(Object::None);
    };
    interp.call_object(hook, args, kwargs)
}

fn sys_displayhook(args: &[Object]) -> Result<Object, RuntimeError> {
    let [value] = args else {
        return Err(type_error(format!(
            "displayhook() takes exactly one argument ({} given)",
            args.len()
        )));
    };
    // Route through the interpreter's shared default-hook body so the
    // repr lands on the *current* `sys.stdout` (captured_stdout swaps a
    // StringIO in) and `builtins._` updates — test_sys
    // DisplayHookTest.test_original_displayhook.
    match crate::builtins::reentrant_interp() {
        Ok(interp) => {
            let g = interp.builtins_dict();
            interp.displayhook_default(value.clone(), &g)
        }
        Err(_) => {
            // No interpreter on the stack (embedder call): plain echo.
            if matches!(value, Object::None) {
                return Ok(Object::None);
            }
            let _ = crate::vm_singletons::flush_host_stdout();
            println!("{}", value.repr());
            Ok(Object::None)
        }
    }
}

/// `sys.thread_info` field order (CPython `threadinfo_fields`).
const THREAD_INFO_FIELDS: &[&str] = &["name", "lock", "version"];

fn sys_thread_info() -> Object {
    // A real struct sequence (`len(sys.thread_info) == 3` —
    // test_sys test_thread_info). WeavePy's `_thread` runs on OS
    // threads: pthreads everywhere but Windows (`nt` there), guarded by
    // the CPython-style mutex+cond GIL dance.
    let name = if cfg!(windows) { "nt" } else { "pthread" };
    let ty = crate::stdlib::os::struct_seq_type("thread_info", "sys", THREAD_INFO_FIELDS);
    let values = vec![
        Object::from_static(name),
        Object::from_static("mutex+cond"),
        Object::None,
    ];
    crate::stdlib::os::struct_seq_instance(ty, THREAD_INFO_FIELDS, values)
}
