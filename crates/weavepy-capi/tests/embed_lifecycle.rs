//! RFC 0075 WS1–WS3 — the embedding lifecycle, driven exactly the way
//! a C embedder drives it: through the `extern "C"` entry points, with
//! no WeavePy host in the process.
//!
//! Everything lives in one `#[test]` because the lifecycle is
//! process-global state: parallel test threads doing init/fini would
//! race each other in ways no real embedder does.

#![allow(non_snake_case)]

use std::ffi::CString;
use std::os::raw::c_int;

use weavepy_capi::initconfig::{
    PyConfig, PyConfig_Clear, PyConfig_InitPythonConfig, PyConfig_SetBytesArgv, PyStatus_Exception,
    Py_InitializeFromConfig,
};
use weavepy_capi::lifecycle::{
    PyEval_RestoreThread, PyEval_SaveThread, PyGILState_Check, Py_Finalize, Py_FinalizeEx,
    Py_Initialize, Py_IsInitialized,
};
use weavepy_capi::pythonrun::{
    PyEval_EvalCode, PyRun_SimpleString, PyRun_String, Py_CompileString, Py_eval_input,
    Py_file_input,
};

static ATEXIT_FIRED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

unsafe extern "C" fn note_atexit() {
    ATEXIT_FIRED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn run_simple(src: &str) -> c_int {
    let c = CString::new(src).unwrap();
    unsafe { PyRun_SimpleString(c.as_ptr()) }
}

/// Evaluate an expression in `__main__` and return its `repr`-ish
/// int value via `PyLong_AsLong`, or `None` when evaluation failed.
fn eval_int(expr: &str) -> Option<i64> {
    let main = CString::new("__main__").unwrap();
    let module = unsafe { weavepy_capi::module::PyImport_AddModule(main.as_ptr()) };
    assert!(!module.is_null(), "PyImport_AddModule(__main__) failed");
    let dict = unsafe { weavepy_capi::module::PyModule_GetDict(module) };
    assert!(!dict.is_null(), "PyModule_GetDict failed");
    let c = CString::new(expr).unwrap();
    let result = unsafe { PyRun_String(c.as_ptr(), Py_eval_input, dict, dict) };
    if result.is_null() {
        // Clear the pending error the way an embedder would.
        unsafe { weavepy_capi::errors::PyErr_Clear() };
        return None;
    }
    let value = unsafe { weavepy_capi::numbers::PyLong_AsLongLong(result) };
    unsafe { weavepy_capi::object::Py_DecRef(result) };
    Some(value)
}

#[test]
fn embedding_lifecycle_end_to_end() {
    // Embedders can enter from small native stacks, including the default
    // Windows thread stack. Compilation and execution must grow their own.
    std::thread::Builder::new()
        .name("small-stack-embedder".to_owned())
        .stack_size(1024 * 1024)
        .spawn(embedding_lifecycle)
        .unwrap()
        .join()
        .unwrap();
}

fn lifecycle_step(step: &str) {
    // Bypass libtest's capture buffer so an aborting stack overflow still
    // leaves the last reached phase in the CI log.
    use std::io::Write;
    writeln!(std::io::stderr().lock(), "embedding lifecycle: {step}").unwrap();
}

fn embedding_lifecycle() {
    lifecycle_step("initialization");
    // --- Round 1: plain Py_Initialize ------------------------------
    unsafe { Py_Initialize() };
    assert_eq!(unsafe { Py_IsInitialized() }, 1, "initialized after init");

    // Do not query before Py_Initialize: its first stack switch must save
    // the OS stack's bounds even when stacker's cache starts uninitialized.
    let remaining = stacker::remaining_stack();
    // macOS can round the requested size up. Compare against the actual
    // allocation without changing the worker's requested 1 MiB stack.
    #[cfg(target_os = "macos")]
    let stack_size = unsafe { libc::pthread_get_stacksize_np(libc::pthread_self()) };
    #[cfg(not(target_os = "macos"))]
    let stack_size = 1024 * 1024;
    assert!(
        remaining.is_none_or(|bytes| bytes > 0 && bytes <= stack_size),
        "restored bounds exceed the embedding stack ({stack_size} bytes): {remaining:?} bytes"
    );

    // The thread that starts the interpreter holds the GIL, so that a
    // Python thread runs only when this one gives it up.
    lifecycle_step("the initializing thread's GIL");
    assert_eq!(unsafe { PyGILState_Check() }, 1, "held after init");
    let source = "import threading\nran = []\n\
                  t = threading.Thread(target=ran.append, args=(1,))\nt.start()";
    assert_eq!(run_simple(source), 0, "a thread starts");
    assert_eq!(unsafe { PyGILState_Check() }, 1, "held after a run");
    let state = unsafe { PyEval_SaveThread() };
    assert_eq!(unsafe { PyGILState_Check() }, 0, "given up");
    std::thread::sleep(std::time::Duration::from_millis(1));
    unsafe { PyEval_RestoreThread(state) };
    assert_eq!(unsafe { PyGILState_Check() }, 1, "taken back");
    assert_eq!(run_simple("t.join()\nassert ran == [1]"), 0, "it ran");

    lifecycle_step("simple execution");
    assert_eq!(run_simple("x = 20 + 22"), 0, "simple exec succeeds");
    assert_eq!(eval_int("x"), Some(42), "state visible across PyRun calls");

    // Nested definitions exercise the compiler before the VM's per-frame
    // stack growth can run. Keep the depth well below Python's limits.
    let mut source = String::new();
    for depth in 0..40 {
        source.push_str(&format!("{}def f{depth}():\n", "    ".repeat(depth)));
    }
    source.push_str(&format!("{}return 42\n", "    ".repeat(40)));
    for depth in (0..39).rev() {
        source.push_str(&format!(
            "{}return f{}()\n",
            "    ".repeat(depth + 1),
            depth + 1
        ));
    }
    source.push_str("x = f0()\n");
    lifecycle_step("nested execution");
    assert_eq!(run_simple(&source), 0, "nested compilation succeeds");
    assert_eq!(eval_int("x"), Some(42));

    // The separate compile/evaluate entry points need the same headroom.
    unsafe {
        let source = CString::new(source).unwrap();
        lifecycle_step("separate compilation");
        let code = Py_CompileString(source.as_ptr(), c"<embed>".as_ptr(), Py_file_input);
        assert!(
            !code.is_null(),
            "Py_CompileString succeeds on a small stack"
        );
        let main = weavepy_capi::module::PyImport_AddModule(c"__main__".as_ptr());
        let dict = weavepy_capi::module::PyModule_GetDict(main);
        lifecycle_step("separate evaluation");
        let result = PyEval_EvalCode(code, dict, dict);
        assert!(
            !result.is_null(),
            "PyEval_EvalCode succeeds on a small stack"
        );
        lifecycle_step("compiled-code cleanup");
        weavepy_capi::object::Py_DecRef(result);
        weavepy_capi::object::Py_DecRef(code);
    }
    assert_eq!(eval_int("x"), Some(42));

    lifecycle_step("exception reporting");
    // A failing PyRun_SimpleString reports -1 (and prints a traceback).
    assert_eq!(run_simple("raise ValueError('embedding')"), -1);

    // Py_AtExit registration (post-init is CPython's documented shape).
    assert_eq!(
        unsafe { weavepy_capi::embed::Py_AtExit(Some(note_atexit)) },
        0
    );

    lifecycle_step("first finalization");
    assert_eq!(unsafe { Py_FinalizeEx() }, 0, "finalize succeeds");
    assert_eq!(unsafe { PyGILState_Check() }, 0, "given up at the end");
    assert_eq!(unsafe { Py_IsInitialized() }, 0, "uninitialized after fini");
    assert_eq!(
        ATEXIT_FIRED.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "Py_AtExit callback ran during finalize"
    );

    lifecycle_step("reinitialization");
    // --- Round 2: re-init is a *fresh* interpreter -----------------
    unsafe { Py_Initialize() };
    assert_eq!(unsafe { Py_IsInitialized() }, 1);
    assert_eq!(
        eval_int("x"),
        None,
        "previous round's __main__ binding must not leak into a fresh init"
    );
    assert_eq!(run_simple("import sys; y = len(sys.path)"), 0);
    assert!(eval_int("y").is_some());
    unsafe { Py_Finalize() };
    assert_eq!(unsafe { Py_IsInitialized() }, 0);

    lifecycle_step("PyConfig initialization");
    // --- Round 3: Py_InitializeFromConfig with argv ----------------
    unsafe {
        let mut config: PyConfig = std::mem::zeroed();
        PyConfig_InitPythonConfig(&raw mut config);
        let args = [
            CString::new("embedder").unwrap(),
            CString::new("first-arg").unwrap(),
        ];
        let argv: Vec<*mut std::os::raw::c_char> =
            args.iter().map(|a| a.as_ptr().cast_mut()).collect();
        let st = PyConfig_SetBytesArgv(&raw mut config, argv.len() as isize, argv.as_ptr());
        assert_eq!(PyStatus_Exception(st), 0, "SetBytesArgv ok");
        // parse_argv consumes argv[0]; no -c/-m/script means plain
        // interpreter argv.
        let st = Py_InitializeFromConfig(&raw const config);
        assert_eq!(PyStatus_Exception(st), 0, "InitializeFromConfig ok");
        PyConfig_Clear(&raw mut config);
    }
    assert_eq!(unsafe { Py_IsInitialized() }, 1);
    assert_eq!(run_simple("import sys; n = len(sys.argv)"), 0);
    assert!(eval_int("n").is_some(), "sys.argv populated from config");
    assert_eq!(unsafe { Py_FinalizeEx() }, 0);

    lifecycle_step("PyInitConfig initialization");
    // --- Round 4: PEP 741 PyInitConfig (RFC 0076 WS14) --------------
    unsafe {
        use weavepy_capi::pep741::{
            PyConfig_GetInt as RtGetInt, PyConfig_Names, PyInitConfig_Create, PyInitConfig_Free,
            PyInitConfig_GetError, PyInitConfig_SetInt, PyInitConfig_SetStrList,
            Py_InitializeFromInitConfig,
        };
        let config = PyInitConfig_Create();
        assert!(!config.is_null());
        // Isolated defaults + explicit argv, the canonical PEP 741 recipe.
        assert_eq!(PyInitConfig_SetInt(config, c"verbose".as_ptr(), 0), 0);
        let argv0 = CString::new("pep741-embedder").unwrap();
        let argv1 = CString::new("tail").unwrap();
        let argv = [argv0.as_ptr(), argv1.as_ptr()];
        assert_eq!(
            PyInitConfig_SetStrList(config, c"argv".as_ptr(), 2, argv.as_ptr()),
            0
        );
        if Py_InitializeFromInitConfig(config) != 0 {
            let mut msg: *const std::os::raw::c_char = std::ptr::null();
            PyInitConfig_GetError(config, &raw mut msg);
            let text = if msg.is_null() {
                "<no message>".to_owned()
            } else {
                std::ffi::CStr::from_ptr(msg).to_string_lossy().into_owned()
            };
            panic!("Py_InitializeFromInitConfig failed: {text}");
        }
        assert_eq!(Py_IsInitialized(), 1);
        assert_eq!(run_simple("import sys; m = len(sys.argv)"), 0);
        assert_eq!(eval_int("m"), Some(2), "PEP 741 argv reaches sys.argv");

        // Runtime read surface.
        let mut gil: c_int = -1;
        assert_eq!(RtGetInt(c"gil".as_ptr(), &raw mut gil), 0);
        assert_eq!(gil, 1, "default build runs with the GIL");
        let names = PyConfig_Names();
        assert!(!names.is_null(), "PyConfig_Names returns a set");
        let has_argv = {
            let n = weavepy_capi::containers::PySet_Size(names);
            assert!(n > 40, "names cover the full option table (got {n})");
            let argv_str =
                weavepy_capi::object::into_owned(weavepy_vm::object::Object::from_static("argv"));
            let hit = weavepy_capi::containers::PySet_Contains(names, argv_str) == 1;
            weavepy_capi::object::Py_DecRef(argv_str);
            hit
        };
        assert!(has_argv, "\"argv\" is an option name");
        weavepy_capi::object::Py_DecRef(names);
        let argv_obj = weavepy_capi::pep741::PyConfig_Get(c"argv".as_ptr());
        assert!(!argv_obj.is_null(), "PyConfig_Get(argv) works at runtime");
        weavepy_capi::object::Py_DecRef(argv_obj);

        PyInitConfig_Free(config);
        assert_eq!(Py_FinalizeEx(), 0);
    }
    lifecycle_step("complete");
}
