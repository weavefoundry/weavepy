//! Names of CPython 3.14's C API that published packages import and that no
//! other module here has: C trace functions, pending calls, and a few of the
//! private helpers that Cython and mypyc once emitted. (On Windows a module
//! that imports a name the interpreter lacks can't be loaded at all.)

use std::ffi::c_void;
use std::os::raw::c_int;
use std::ptr;

use weavepy_vm::object::{BuiltinFn, Object};
use weavepy_vm::sync::Rc;
use weavepy_vm::RuntimeError;

use crate::object::{into_owned, PyObject, PySsizeT, Py_DecRef, Py_IncRef};

// ---------------------------------------------------------------------------
// Signals and pending calls
// ---------------------------------------------------------------------------

/// Run the handlers of the signals that arrived, on the main thread: `-1`
/// with the error set if one raised.
#[no_mangle]
pub extern "C" fn PyErr_CheckSignals() -> c_int {
    if !weavepy_vm::stdlib::signal_mod::signals_pending() || !weavepy_vm::gil::is_main_thread() {
        return 0;
    }
    status(crate::interp::with_interp_mut(|i| {
        i.run_pending_signals_public()
    }))
}

fn status(done: Option<Result<(), RuntimeError>>) -> c_int {
    match done {
        Some(Err(e)) => {
            crate::module::install_runtime_error(e);
            -1
        }
        _ => 0,
    }
}

/// Have the main thread call `func(arg)` soon: `-1` if too many calls wait.
/// (Any thread may ask, whether or not it holds the GIL.)
#[no_mangle]
pub unsafe extern "C" fn Py_AddPendingCall(
    func: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    arg: *mut c_void,
) -> c_int {
    let Some(func) = func else { return -1 };
    let arg = arg as usize;
    let call = move |_: &[Object]| {
        // SAFETY: the caller's function, and what it asked it to be given.
        let failed = crate::interp::ensure_active(|| unsafe { func(arg as *mut c_void) }) != 0;
        raised(failed)
    };
    if weavepy_vm::vm_singletons::push_pending_py_call(builtin("pending", call), true, false) {
        0
    } else {
        -1
    }
}

/// `None`, or the error that C code which `failed` has set.
fn raised(failed: bool) -> Result<Object, RuntimeError> {
    if !failed {
        return Ok(Object::None);
    }
    Err(
        crate::errors::take_pending_error_runtime().unwrap_or_else(|| {
            let message = "error return without exception set";
            RuntimeError::PyException(weavepy_vm::error::PyException::from_builtin(
                "SystemError",
                message,
            ))
        }),
    )
}

fn builtin(
    name: &'static str,
    call: impl Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(call),
        call_kw: None,
    }))
}

/// Make the calls that wait, and run the handlers of the signals that arrived.
#[no_mangle]
pub extern "C" fn Py_MakePendingCalls() -> c_int {
    if PyErr_CheckSignals() != 0 {
        return -1;
    }
    status(crate::interp::with_interp_mut(|i| i.run_pending_py_calls()))
}

// ---------------------------------------------------------------------------
// Trace functions in C
// ---------------------------------------------------------------------------

type TraceFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, c_int, *mut PyObject) -> c_int;

/// A reference to an object of C's, dropped with it.
struct Held(usize);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: a reference that `tracer` took.
        unsafe { Py_DecRef(self.0 as *mut PyObject) };
    }
}

/// The hook that calls `func(arg, frame, what, value)` for each event, and
/// asks for the events of every frame; `None` for no function.
unsafe fn tracer(func: Option<TraceFunc>, arg: *mut PyObject) -> Object {
    let Some(func) = func else {
        return Object::None;
    };
    unsafe { Py_IncRef(arg) };
    let arg = Held(arg as usize);
    let me: Rc<std::sync::OnceLock<weavepy_vm::sync::Weak<BuiltinFn>>> = Rc::default();
    let own = me.clone();
    let call = move |args: &[Object]| {
        let [frame, event, value] = args else {
            return Err(weavepy_vm::error::type_error(
                "trace function takes 3 arguments",
            ));
        };
        let what = match event {
            Object::Str(s) => what(s),
            _ => None,
        };
        let Some(what) = what else {
            return Ok(Object::None);
        };
        // (A plain event's value is NULL, and not None.)
        let value = match value {
            Object::None if what != RETURN => ptr::null_mut(),
            v => into_owned(v.clone()),
        };
        let frame = into_owned(frame.clone());
        // SAFETY: the tracer's function, its object, and references of ours.
        let failed = crate::interp::ensure_active(|| unsafe {
            let done = func(arg.0 as *mut PyObject, frame, what, value);
            Py_DecRef(frame);
            Py_DecRef(value);
            done
        }) != 0;
        raised(failed)?;
        // The frame's own trace function is this one as well.
        Ok(own
            .get()
            .and_then(weavepy_vm::sync::Weak::upgrade)
            .map_or(Object::None, Object::Builtin))
    };
    let hook = Rc::new(BuiltinFn {
        name: "trace",
        binds_instance: false,
        call: Box::new(call),
        call_kw: None,
    });
    let _ = me.set(Rc::downgrade(&hook));
    Object::Builtin(hook)
}

/// `PyTrace_RETURN`.
const RETURN: c_int = 3;

/// The `PyTrace_…` number of an event.
fn what(event: &str) -> Option<c_int> {
    Some(match event {
        "call" => 0,
        "exception" => 1,
        "line" => 2,
        "return" => RETURN,
        "c_call" => 4,
        "c_exception" => 5,
        "c_return" => 6,
        "opcode" => 7,
        _ => return None,
    })
}

#[no_mangle]
pub unsafe extern "C" fn PyEval_SetTrace(func: Option<TraceFunc>, arg: *mut PyObject) {
    weavepy_vm::trace::set_trace_hook(unsafe { tracer(func, arg) });
}

#[no_mangle]
pub unsafe extern "C" fn PyEval_SetProfile(func: Option<TraceFunc>, arg: *mut PyObject) {
    weavepy_vm::trace::set_profile_hook(unsafe { tracer(func, arg) });
}

#[no_mangle]
pub unsafe extern "C" fn PyEval_SetTraceAllThreads(func: Option<TraceFunc>, arg: *mut PyObject) {
    weavepy_vm::trace::set_trace_all_threads(unsafe { tracer(func, arg) });
}

#[no_mangle]
pub unsafe extern "C" fn PyEval_SetProfileAllThreads(func: Option<TraceFunc>, arg: *mut PyObject) {
    weavepy_vm::trace::set_profile_all_threads(unsafe { tracer(func, arg) });
}

// ---------------------------------------------------------------------------
// Contexts
// ---------------------------------------------------------------------------

/// A copy of the context `ctx`.
#[no_mangle]
pub unsafe extern "C" fn PyContext_Copy(ctx: *mut PyObject) -> *mut PyObject {
    if ctx.is_null() {
        crate::errors::set_type_error("an instance of Context was expected");
        return ptr::null_mut();
    }
    let of = unsafe { crate::peek::Arg::new(ctx) };
    let copy =
        crate::interp::with_interp_mut(|_| weavepy_vm::stdlib::contextvars_native::copy_for_c(&of));
    crate::abstract_::hand_result(
        copy.unwrap_or_else(|| Err(weavepy_vm::error::runtime_error("no active interpreter"))),
    )
}

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// (The dictionary works the hash out itself.)
#[no_mangle]
pub unsafe extern "C" fn _PyDict_SetItem_KnownHash(
    dict: *mut PyObject,
    key: *mut PyObject,
    value: *mut PyObject,
    _hash: PySsizeT,
) -> c_int {
    unsafe { crate::containers::PyDict_SetItem(dict, key, value) }
}

#[no_mangle]
pub unsafe extern "C" fn _PyObject_VisitManagedDict(
    obj: *mut PyObject,
    visit: Option<unsafe extern "C" fn(*mut PyObject, *mut c_void) -> c_int>,
    arg: *mut c_void,
) -> c_int {
    unsafe { crate::wave5::PyObject_VisitManagedDict(obj, visit, arg) }
}

#[no_mangle]
pub unsafe extern "C" fn _PyObject_ClearManagedDict(obj: *mut PyObject) {
    unsafe { crate::wave5::PyObject_ClearManagedDict(obj) };
}

/// The dictionary of the keyword arguments of a vectorcall: `values`, named
/// by the tuple `names`.
#[no_mangle]
pub unsafe extern "C" fn _PyStack_AsDict(
    values: *const *mut PyObject,
    names: *mut PyObject,
) -> *mut PyObject {
    let made = unsafe { crate::containers::PyDict_New() };
    let count = if names.is_null() {
        0
    } else {
        unsafe { crate::containers::PyTuple_Size(names) }
    };
    for i in 0..count {
        let failed = unsafe {
            let name = crate::containers::PyTuple_GetItem(names, i);
            crate::containers::PyDict_SetItem(made, name, *values.offset(i)) != 0
        };
        if failed {
            unsafe { Py_DecRef(made) };
            return ptr::null_mut();
        }
    }
    made
}

#[no_mangle]
pub extern "C" fn _PyThreadState_UncheckedGet() -> *mut c_void {
    crate::pystate::current_threadstate().cast()
}

/// An object that C code revives, or lays out itself, has one reference.
#[no_mangle]
pub unsafe extern "C" fn _Py_NewReference(obj: *mut PyObject) {
    unsafe { (*obj).ob_refcnt = 1 };
}
