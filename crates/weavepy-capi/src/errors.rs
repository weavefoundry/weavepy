//! Error machinery: `PyErr_Set*`, `PyErr_Occurred`, the `PyExc_*`
//! exception statics, and the bridge between a thread-local
//! "pending exception" cell and the [`weavepy_vm::error::RuntimeError`]
//! the VM speaks.
//!
//! ## Pending-exception model
//!
//! When a C extension function decides to fail, it (a) calls one
//! of the `PyErr_Set*` family to install a pending exception,
//! and (b) returns `NULL` (or `-1` for int-returning functions)
//! to its caller. Eventually control returns to the VM, which
//! checks the cell, converts to a `RuntimeError`, and propagates.
//!
//! The cell is per-thread (CPython does the same). It carries a
//! `(type, value, traceback)` triple where:
//!
//! - `type`  — a `PyExc_*` static or any other type object,
//! - `value` — usually a string message but may be any object,
//! - `traceback` — currently `None` (we don't synthesise tracebacks
//!    for C-side errors yet).

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::ptr;
use std::sync::Mutex;
use weavepy_vm::sync::Rc;

use weavepy_vm::builtin_types::{builtin_types, make_exception_with_class};
use weavepy_vm::error::{PyException, RuntimeError};
use weavepy_vm::object::{DictData, DictKey, Object};
use weavepy_vm::types::TypeObject;

use crate::object::PyObject;

#[derive(Clone)]
pub struct PendingError {
    pub ty: Option<Rc<TypeObject>>,
    pub value: Object,
}

// ----------------------------------------------------------------
// Pending-exception store — backed by `tstate->current_exception`.
//
// RFC 0047 (wave 5): genuine Cython output (`CYTHON_FAST_THREAD_STATE 1`)
// reads and writes `tstate->current_exception` *directly* at its struct
// offset, bypassing this call surface. To interoperate, the canonical
// pending-exception cell is exactly that field (see [`crate::pystate`]),
// not a private Rust thread-local: an error raised by a WeavePy C-API call
// is then visible to Cython's inlined read, and an exception Cython stashes
// is visible here. The slot holds either NULL or **one owned reference** to
// a normalised exception *instance* (CPython's 3.12+ single-object model);
// every mutator preserves that invariant.
// ----------------------------------------------------------------

/// Derive the exception's class from the stored value.
fn type_of_value(value: &Object) -> Option<Rc<TypeObject>> {
    match value {
        Object::Instance(inst) => Some(inst.cls()),
        Object::Type(t) => Some(t.clone()),
        _ => None,
    }
}

/// Normalise `(ty, value)` into an exception **instance** object (CPython's
/// `PyErr_SetObject` rule): an instance already satisfying `ty` (or any
/// instance when `ty` is None) *is* the exception; otherwise build
/// `ty(value)` — preserving the historical message mapping for non-instance
/// payloads via [`message_for`].
fn exception_instance(ty: Option<Rc<TypeObject>>, value: Object) -> Object {
    if let Object::Instance(inst) = &value {
        let satisfies = match &ty {
            Some(cls) => inst.cls().is_subclass_of(cls),
            None => true,
        };
        if satisfies {
            return value;
        }
    }
    let class = ty.unwrap_or_else(|| builtin_types().runtime_error.clone());
    // CPython `PyErr_SetObject` / `_PyErr_NormalizeException`: a *tuple* value
    // is the exception constructor's argument list, not a message. Run the
    // type's real `__new__`/`__init__` (through the interpreter) so a
    // C-extension exception with a custom constructor keeps the attributes its
    // `__str__` reads. numpy raises `_UFuncBinaryResolutionError` via
    // `PyErr_SetObject(exc, (ufunc, (dt0, dt1)))`, and only
    // `UFuncTypeError.__init__` stores the `self.ufunc`/`self.dtypes` that its
    // `__str__` dereferences; the message-stringifying fallback below collapses
    // the tuple into a single `args[0]`, so `str(exc)` then raised
    // `AttributeError: '_UFuncBinaryResolutionError' object has no attribute
    // 'ufunc'`. Construction runs before we publish the slot below, so it may
    // freely use the (still-old) pending cell.
    if matches!(&value, Object::Tuple(_)) {
        if let Some(inst) = constructed(&class, value.clone()) {
            return inst;
        }
    } else {
        let arg = (!matches!(value, Object::None)).then_some(&value);
        if let Some(inst) = weavepy_vm::plain_exception(&class, arg) {
            return inst;
        }
        // A class with a constructor of its own is called, message or not.
        if weavepy_vm::exception_has_constructor(&class) {
            if let Some(inst) = constructed(&class, value.clone()) {
                return inst;
            }
        }
    }
    // Any other non-None value is a *single* constructor argument:
    // CPython's normalization runs `type(value)`, keeping the object in
    // `args[0]`. Collapsing it to a message string loses it — Cython's
    // coroutine return path does `PyErr_SetObject(PyExc_StopIteration,
    // result)`, and `StopIteration.value` must carry the real result
    // (uvloop's `getaddrinfo` returns a list; the message fallback
    // yielded `value=None` and every await produced None — RFC 0072
    // WS3). Strings keep the message path below, which builds the same
    // `args=(str,)` shape without an interpreter round-trip.
    if !matches!(&value, Object::Str(_) | Object::None) {
        if let Some(inst) = constructed(&class, Object::new_tuple(vec![value.clone()])) {
            return inst;
        }
    }
    make_exception_with_class(class, message_for(&value))
}

/// What `class(*args)` makes, or the exception that this raises; `None`
/// where there is no interpreter to call it.
fn constructed(class: &Rc<TypeObject>, args: Object) -> Option<Object> {
    let made = crate::interp::with_interp_mut(|interp| {
        interp.construct_exception_from_capi(class.clone(), args)
    })?;
    match made {
        Ok(inst @ Object::Instance(_)) => Some(inst),
        Ok(_) => None,
        Err(e) => match e {
            RuntimeError::PyException(pe) => Some(pe.instance),
            _ => None,
        },
    }
}

/// Clear the per-thread pending error cell. Called at the start of
/// every extension call.
pub fn clear_thread_local() {
    let slot = crate::pystate::current_exception_slot();
    unsafe {
        let old = *slot;
        if !old.is_null() {
            *slot = ptr::null_mut();
            if !keep_cleared(old) {
                crate::object::Py_DecRef(old);
            }
        }
    }
}

/// Install `(ty, value)` as the pending exception. Replaces any
/// previously-pending error.
pub fn set_pending(ty: Option<Rc<TypeObject>>, value: Object) {
    let inst = exception_instance(ty, value);
    if env_flag!("WEAVEPY_TRACE_RAISE") {
        let name = match &inst {
            Object::Instance(i) => i.cls().name.clone(),
            _ => String::new(),
        };
        if name == "RuntimeError" {
            eprintln!(
                "[WEAVEPY_TRACE_RAISE] RuntimeError msg={:?}\n{}",
                message_for(&inst),
                std::backtrace::Backtrace::force_capture()
            );
        }
    }
    // Diagnostic: print a Rust backtrace for *any* exception whose type name
    // contains the `WEAVEPY_TRACE_RAISE_ANY` needle. Unlike the RuntimeError
    // trace above this covers ValueError/TypeError/etc., which is how we locate
    // the C-API primitive that raises inside a compiled Cython call (e.g. a
    // spurious ValueError swallowed by `guess_datetime_format`'s `except`).
    if let Some(needle) = env_flag!("WEAVEPY_TRACE_RAISE_ANY")
        .then(|| std::env::var_os("WEAVEPY_TRACE_RAISE_ANY"))
        .flatten()
    {
        let name = match &inst {
            Object::Instance(i) => i.cls().name.clone(),
            other => other.type_name_owned(),
        };
        let needle = needle.to_string_lossy();
        if needle.is_empty() || name.contains(needle.as_ref()) {
            eprintln!(
                "[WEAVEPY_TRACE_RAISE_ANY] {name} msg={:?}\n{}",
                message_for(&inst),
                std::backtrace::Backtrace::force_capture()
            );
        }
    }
    // Seed a real traceback (pointing at the current Python frame) so the
    // exception matches CPython's "unwinding attaches a traceback" invariant.
    // Cython's `except X:` handler decrefs the fetched traceback *unguarded*,
    // so a NULL `__traceback__` there is a hard crash (see
    // `Interpreter::attach_c_traceback`).
    // (Made when C asks for it, wherever that can be told.)
    let raised = matches!(inst, Object::Instance(_)).then(|| inst.clone());
    let p = crate::object::into_owned(inst);
    if let Some(inst) = raised {
        match unsafe { crate::object::raised_note(p) } {
            Some(note) => *note = 1,
            None => {
                crate::interp::with_interp_mut(|interp| interp.attach_c_traceback(&inst));
            }
        }
    }
    let slot = crate::pystate::current_exception_slot();
    unsafe {
        let old = *slot;
        *slot = p;
        if !old.is_null() {
            crate::object::Py_DecRef(old);
        }
    }
}

/// Read the pending exception, leaving the cell (and its owned reference)
/// intact.
pub fn pending() -> Option<PendingError> {
    let slot = crate::pystate::current_exception_slot();
    let p = unsafe { *slot };
    if p.is_null() {
        return None;
    }
    // Borrowing read: for a WeavePy box this is an `Rc` clone of the payload
    // (the slot keeps its C reference); for a foreign pointer `clone_object`
    // pins its own reference that the returned `Object` releases on drop.
    let value = unsafe { crate::object::clone_object(p) };
    let ty = type_of_value(&value);
    Some(PendingError { ty, value })
}

/// Is an exception currently pending on this thread? (Non-consuming;
/// the C `PyErr_Occurred()` truth test.)
pub fn has_pending() -> bool {
    let slot = crate::pystate::current_exception_slot();
    !unsafe { *slot }.is_null()
}

/// Take the pending exception out of the cell, transferring the slot's
/// owned reference out.
pub fn take_pending() -> Option<PendingError> {
    let slot = crate::pystate::current_exception_slot();
    let p = unsafe { *slot };
    if p.is_null() {
        return None;
    }
    unsafe { *slot = ptr::null_mut() };
    let value = unsafe { crate::object::clone_object(p) };
    let ty = type_of_value(&value);
    // Release the slot's reference now that the payload lives in `value`.
    // For a cached instance box this drops it to zero and `free_box` clears
    // the instance's `c_body`, so a later crossing re-mints cleanly.
    unsafe { crate::object::Py_DecRef(p) };
    Some(PendingError { ty, value })
}

/// Clear the pending exception if it's what ends a sequence that is stepped
/// over by index: an `IndexError` or a `StopIteration` (CPython's
/// `iter_iternext` clears either). `false`, with everything as it was, for
/// another exception, or none.
pub(crate) fn clear_end_of_sequence() -> bool {
    let slot = crate::pystate::current_exception_slot();
    // SAFETY: the thread's own slot, whose exception lives while it's there.
    let p = unsafe { *slot };
    if p.is_null() {
        return false;
    }
    let bt = builtin_types();
    // SAFETY: as above.
    let ends = match unsafe { crate::object::clone_object(p) } {
        Object::Instance(inst) => {
            let cls = inst.cls();
            cls.is_subclass_of(&bt.index_error) || cls.is_subclass_of(&bt.stop_iteration)
        }
        _ => false,
    };
    if ends {
        // SAFETY: the slot's own reference, which leaves with it.
        unsafe {
            *slot = ptr::null_mut();
            if !keep_cleared(p) {
                crate::object::Py_DecRef(p);
            }
        }
    }
    ends
}

/// Clear the pending exception if it's a `StopIteration` with no value, which
/// says no more than a null pointer alone does. `false`, with everything as
/// it was, for another, or none.
pub(crate) fn clear_plain_stop() -> bool {
    let slot = crate::pystate::current_exception_slot();
    // SAFETY: the thread's own slot, whose exception lives while it's there;
    // its reference leaves with it.
    unsafe {
        let p = *slot;
        if p.is_null() || !ptr::eq((*p).ob_type.cast(), PyExc_StopIteration) {
            return false;
        }
        *slot = ptr::null_mut();
        if !keep_cleared(p) {
            *slot = p;
            return false;
        }
        // (It has just been put there.)
        let kept = &mut *kept_slot((*p).ob_type.cast());
        if kept.text.is_some() {
            raise_again(kept);
            return false;
        }
    }
    true
}

/// Exceptions of the built-in classes that were raised and cleared with
/// nothing else referring to them, each with C's one reference, to be raised
/// again: a loop that tries something and clears the error (a missing key, or
/// the end of a sequence) mostly has the same message each time, and making
/// an exception costs more than the rest of such a turn does. There is one a
/// class. (Read and written under the GIL, and left alone where there is
/// none.)
struct Kept {
    /// Null while it's raised.
    exc: *mut PyObject,
    ty: *mut PyObject,
    /// Its message, or `None` for one that was made with no arguments.
    text: Option<Vec<u8>>,
}

const KEPT: usize = 16;

struct KeptTable(std::cell::UnsafeCell<[Kept; KEPT]>);

// SAFETY: see `Kept`.
unsafe impl Sync for KeptTable {}

static KEPT_TABLE: KeptTable = KeptTable(std::cell::UnsafeCell::new(
    [const {
        Kept {
            exc: ptr::null_mut(),
            ty: ptr::null_mut(),
            text: None,
        }
    }; KEPT],
));

fn kept_slot(ty: *mut PyObject) -> *mut Kept {
    let at = (ty as usize >> 4 ^ ty as usize >> 11) % KEPT;
    // SAFETY: in bounds.
    unsafe { KEPT_TABLE.0.get().cast::<Kept>().add(at) }
}

/// Keep the exception at `p`, which nothing pends on any more, for
/// [`raise_kept`], and with it the caller's reference: `false`, with
/// nothing done, if it isn't a plain one of a built-in class that nothing
/// else has.
///
/// # Safety
/// `p` is a live exception.
unsafe fn keep_cleared(p: *mut PyObject) -> bool {
    if unsafe { (*p).ob_refcnt } != 1 || weavepy_vm::gil::free_threading_enabled() {
        return false;
    }
    let Object::Instance(inst) = (unsafe { crate::object::clone_object(p) }) else {
        return false;
    };
    // (C's reference pins the instance, and this is another.)
    if !inst.cls().flags.is_builtin
        || Rc::strong_count(&inst) != 2
        || !unsafe { crate::object::exception_links_unset(p) }
    {
        return false;
    }
    let text = match inst.exception_renewed() {
        Some(Object::Str(text)) if text.len() <= 256 => Some(text),
        Some(Object::None) => None,
        _ => return false,
    };
    let ty = unsafe { (*p).ob_type }.cast::<PyObject>();
    // SAFETY: see `Kept`; nothing runs while the entry is borrowed.
    let old = unsafe {
        let e = &mut *kept_slot(ty);
        match (&mut e.text, &text) {
            (Some(old), Some(new)) => {
                if old != new.as_bytes() {
                    old.clear();
                    old.extend_from_slice(new.as_bytes());
                }
            }
            (old, new) => *old = new.as_ref().map(|t| t.as_bytes().to_vec()),
        }
        e.ty = ty;
        std::mem::replace(&mut e.exc, p)
    };
    if !old.is_null() {
        unsafe { crate::object::Py_DecRef(old) };
    }
    true
}

/// Raise the exception that [`keep_cleared`] kept, if it's what `ty(text)`
/// makes, or `ty()` for no text: `false`, with nothing done, if it isn't.
///
/// # Safety
/// Called from C code that runs under the GIL.
pub(crate) unsafe fn raise_kept(ty: *mut PyObject, text: Option<&[u8]>) -> bool {
    // SAFETY: see `Kept`.
    let kept = unsafe { &mut *kept_slot(ty) };
    if kept.exc.is_null()
        || kept.ty != ty
        || kept.text.as_deref() != text
        || weavepy_vm::gil::free_threading_enabled()
    {
        return false;
    }
    unsafe { raise_again(kept) };
    true
}

/// [`raise_kept`] with another text: the one that was kept for `ty(...)`
/// says `text` from now on.
///
/// # Safety
/// As [`raise_kept`]'s.
unsafe fn raise_reworded(ty: *mut PyObject, text: weavepy_vm::shared_value::SharedStr) -> bool {
    // SAFETY: see `Kept`.
    let kept = unsafe { &mut *kept_slot(ty) };
    if kept.exc.is_null() || kept.ty != ty || weavepy_vm::gil::free_threading_enabled() {
        return false;
    }
    let Object::Instance(inst) = (unsafe { crate::object::clone_object(kept.exc) }) else {
        return false;
    };
    if !inst.exception_reworded(Object::Str(text)) {
        return false;
    }
    drop(inst);
    unsafe { raise_again(kept) };
    true
}

/// Raise what `kept` holds.
///
/// # Safety
/// As [`raise_kept`]'s; there is one.
unsafe fn raise_again(kept: &mut Kept) {
    let p = std::mem::replace(&mut kept.exc, ptr::null_mut());
    if let Some(note) = unsafe { crate::object::raised_note(p) } {
        *note = 1;
    }
    let slot = crate::pystate::current_exception_slot();
    // SAFETY: the thread's own slot, which takes the reference.
    let old = unsafe { slot.replace(p) };
    if !old.is_null() {
        unsafe { crate::object::Py_DecRef(old) };
    }
}

/// The message of the last `AttributeError` that [`raise_missing`] raised:
/// the class, at the version it had, the name, and the text. (Read and
/// written under the GIL, and left alone where there is none.)
struct LastMissing {
    ver: u64,
    name: String,
    text: String,
}

static LAST_MISSING: crate::lock::GilMutex<LastMissing> = crate::lock::GilMutex::new(LastMissing {
    ver: 0,
    name: String::new(),
    text: String::new(),
});

/// Raise the `AttributeError` for `name`, a string whose text is `key`, which
/// the instance `obj` lacks: a proxy, or a class with a `__getattr__` in C,
/// gets one for each name that it passes on, and compiled code one for each
/// `getattr` with a default, and clears it (see [`Kept`]).
pub(crate) fn raise_missing(obj: &Object, name: &Object, key: &str) {
    let ver = weavepy_vm::class_stamp(obj);
    let ty = unsafe { PyExc_AttributeError };
    if ver != 0 && !ty.is_null() && !weavepy_vm::gil::free_threading_enabled() {
        let raised = LAST_MISSING.lock().is_ok_and(|mut last| {
            if last.ver == ver && last.name == key {
                return unsafe { raise_kept(ty, Some(last.text.as_bytes())) };
            }
            let text = weavepy_vm::error::attribute_error_text(obj, key);
            last.ver = ver;
            last.name.clear();
            last.name.push_str(key);
            last.text.clear();
            last.text.push_str(&text);
            unsafe { raise_kept(ty, Some(text.as_bytes())) || raise_reworded(ty, text) }
        });
        if raised {
            let slot = crate::pystate::current_exception_slot();
            // SAFETY: the thread's own slot, just filled.
            if let Object::Instance(exc) = unsafe { crate::object::clone_object(*slot) } {
                weavepy_vm::attribute_error_about(&exc, obj, || match name {
                    Object::Str(_) => name.clone(),
                    _ => Object::from_str(key),
                });
            }
            return;
        }
    }
    set_pending_from_runtime(weavepy_vm::error::attribute_error_named(obj, key));
}

/// Raise `cls(msg)`, `cls` the built-in exception that C knows as `ty`: the
/// one that was kept, if it's the same.
fn raise_text(cls: &Rc<TypeObject>, ty: *mut PyObject, msg: String) {
    // (`ty` is null until the bridge has started.)
    if !ty.is_null() && unsafe { raise_kept(ty, Some(msg.as_bytes())) } {
        return;
    }
    set_pending(Some(cls.clone()), Object::from_str(msg));
}

/// Shared failure tail for the C-API `*GetOptional*` probes (CPython 3.13
/// additions). CPython suppresses (only) the probe's designated "absent"
/// exception — `AttributeError` for the attribute probes, `KeyError` for
/// the mapping probes — reporting 0 with the error cleared; any *other*
/// pending exception propagates as -1 with the error left pending. numpy's
/// `PyArray_LookupSpecial_OnInstance` relies on exactly this split for its
/// `__array_*` probes (gh-14735): a warnings-as-errors `UserWarning`
/// raised inside the probed object's `__getattr__` must abort
/// `np.asarray`, not be swallowed as a missing attribute
/// (test_protocols `test_getattr_warning`).
pub fn optional_probe_failure(suppressed: &Rc<TypeObject>) -> i32 {
    match take_pending() {
        None => 0,
        Some(pe) => {
            let is_absent = pe
                .ty
                .as_ref()
                .is_some_and(|t| t.mro.borrow().iter().any(|c| Rc::ptr_eq(c, suppressed)));
            if is_absent {
                0
            } else {
                set_pending(pe.ty, pe.value);
                -1
            }
        }
    }
}

/// Take the pending exception out of the cell and convert to a
/// [`RuntimeError`] suitable for returning from VM-facing trampolines.
pub fn take_pending_error_runtime() -> Option<RuntimeError> {
    take_pending().map(to_runtime_error)
}

/// Replace the pending exception with a `SystemError` chained to it via
/// `__cause__` — CPython's `_PyErr_FormatFromCause` shape, used when an
/// extension init/create/exec hook "raised unreported exception"
/// (extension.test_loader asserts `exception.__cause__` is set).
pub fn set_pending_system_error_from_cause(message: String) {
    let cause = take_pending().and_then(|p| match to_runtime_error(p) {
        RuntimeError::PyException(pe) => Some(pe.instance),
        _ => None,
    });
    let value = weavepy_vm::builtin_types::make_exception("SystemError", message);
    if let (Some(c), Object::Instance(inst)) = (&cause, &value) {
        inst.slot_set("__cause__", c.clone());
    }
    set_pending(Some(builtin_types().system_error.clone()), value);
}

/// Convert a [`PendingError`] to a [`RuntimeError`] suitable for
/// returning from the VM.
pub fn to_runtime_error(p: PendingError) -> RuntimeError {
    // Preserve the pending exception *instance* verbatim when it is a real
    // exception object. Its class carries the faithful MRO — e.g. a C
    // extension's custom `DateParseError(ValueError)` (pandas' Cython
    // date parser) — which `except (ValueError, …)` matching and
    // `isinstance` depend on. The old path rebuilt the exception from its
    // class *name* via `make_exception`, whose `by_name` lookup only knows
    // the built-ins and so collapsed every non-builtin exception to a bare
    // `Exception`, silently dropping its base classes.
    if let Object::Instance(inst) = &p.value {
        if inst.cls().is_subclass_of(&builtin_types().base_exception) {
            return RuntimeError::PyException(PyException::new(p.value.clone()));
        }
    }
    // Otherwise rebuild from the class *object* (not its name) so a custom
    // class still keeps its identity, falling back to `RuntimeError` when
    // the pending error carried no resolvable type. (Tuple/constructor
    // normalisation already happened eagerly in `exception_instance` when the
    // error was set, so `p.value` is an instance or a plain message here.)
    let class =
        p.ty.unwrap_or_else(|| builtin_types().runtime_error.clone());
    let inst = make_exception_with_class(class, message_for(&p.value));
    RuntimeError::PyException(PyException::new(inst))
}

pub(crate) fn message_for(o: &Object) -> String {
    match o {
        Object::Str(s) => s.to_string(),
        Object::Instance(inst) => {
            // `args` lives in the BaseException pseudo-slot storage for
            // VM-constructed exceptions (`make_exception_with_class`), and
            // in the instance dict for others — check both.
            let key = DictKey(Object::from_static("args"));
            let args = inst
                .dict_cell()
                .borrow()
                .get(&key)
                .cloned()
                .or_else(|| inst.slot_get("args"));
            if let Some(Object::Tuple(items)) = args {
                match items.first() {
                    Some(Object::Str(s)) => return s.to_string(),
                    Some(Object::WStr(cps)) => {
                        return cps.iter().filter_map(|&c| char::from_u32(c)).collect()
                    }
                    _ => {}
                }
            }
            format!("<{}>", inst.cls().name)
        }
        Object::None => String::new(),
        _ => format!("{o:?}"),
    }
}

/// Ergonomic helper used by Rust-side bridge code that wants to
/// install a synthetic `RuntimeError`.
pub fn set_runtime_error(msg: impl Into<String>) {
    raise_text(
        &builtin_types().runtime_error,
        unsafe { PyExc_RuntimeError },
        msg.into(),
    );
}

/// Bridge a [`RuntimeError`] produced by the VM into the thread-
/// local pending-exception cell. Mirrors the small `install_runtime_error`
/// helper that several individual modules used to roll
/// themselves. Centralised here so every Rust-side bridge picks
/// up the same class/value mapping.
pub fn set_pending_from_runtime(err: RuntimeError) {
    match err {
        RuntimeError::PyException(pe) => {
            // Preserve the exception *instance* verbatim rather than reducing
            // it to `(class, message)`. A real exception instance may carry
            // attributes that only its constructor set and that its `__str__`
            // later dereferences — numpy's `_UFuncBinaryResolutionError`
            // stores `self.ufunc`/`self.dtypes`. The old
            // `set_pending(cls, from_str(pe.message()))` dropped them, so a
            // downstream `str(exc)` raised `AttributeError: … has no attribute
            // 'ufunc'`. Passing the instance as the pending *value* lets
            // `exception_instance` take its "already an instance" fast path.
            match pe.instance {
                inst @ Object::Instance(_) => {
                    let cls = match &inst {
                        Object::Instance(i) => Some(i.cls()),
                        _ => None,
                    };
                    set_pending(cls, inst);
                }
                other => set_pending(None, Object::from_str(message_for(&other))),
            }
        }
        RuntimeError::Internal(msg) => {
            set_runtime_error(msg);
        }
    }
}

/// Helper used by argument-parsing code to install a `TypeError`.
pub fn set_type_error(msg: impl Into<String>) {
    let msg = msg.into();
    // Diagnostic: when `WEAVEPY_TRACE_TYPEERR` is a substring of the message,
    // dump the Rust backtrace so we can see which C-API entry a C extension
    // called. Gated + off by default; costs nothing in the common path.
    if let Some(needle) = env_flag!("WEAVEPY_TRACE_TYPEERR")
        .then(|| std::env::var_os("WEAVEPY_TRACE_TYPEERR"))
        .flatten()
    {
        if let Some(needle) = needle.to_str() {
            if !needle.is_empty() && msg.contains(needle) {
                eprintln!(
                    "[WEAVEPY_TRACE_TYPEERR] TypeError msg={msg:?}\n{}",
                    std::backtrace::Backtrace::force_capture()
                );
            }
        }
    }
    raise_text(&builtin_types().type_error, unsafe { PyExc_TypeError }, msg);
}

/// RFC 0069 WS5 — install a `RecursionError` (the C-API recursion
/// guard's overflow report, message-compatible with CPython's
/// `Py_EnterRecursiveCall`).
pub fn set_recursion_error(msg: impl Into<String>) {
    set_pending(
        Some(builtin_types().recursion_error.clone()),
        Object::from_str(msg.into()),
    );
}

/// Set a `SystemError`.
pub(crate) fn set_pending_system_error(msg: impl Into<String>) {
    set_pending(
        Some(builtin_types().system_error.clone()),
        Object::from_str(msg.into()),
    );
}

pub fn set_value_error(msg: impl Into<String>) {
    raise_text(
        &builtin_types().value_error,
        unsafe { PyExc_ValueError },
        msg.into(),
    );
}

pub fn set_overflow_error(msg: impl Into<String>) {
    raise_text(
        &builtin_types().overflow_error,
        unsafe { PyExc_OverflowError },
        msg.into(),
    );
}

/// Helper used by buffer-protocol code to install a `BufferError`.
pub fn set_buffer_error(msg: impl Into<String>) {
    raise_text(
        &builtin_types().buffer_error,
        unsafe { PyExc_BufferError },
        msg.into(),
    );
}

/// Helper used by attribute-lookup code to install an `AttributeError`.
pub fn set_attribute_error(msg: impl Into<String>) {
    raise_text(
        &builtin_types().attribute_error,
        unsafe { PyExc_AttributeError },
        msg.into(),
    );
}

/// Helper used by the relative-import resolver to install an `ImportError`.
pub fn set_import_error(msg: impl Into<String>) {
    set_pending(
        Some(builtin_types().import_error.clone()),
        Object::from_str(msg.into()),
    );
}

/// Helper used by descriptor / generic-allocator code to install a
/// `RuntimeError`.
pub fn set_index_error(msg: impl Into<String>) {
    raise_text(
        &builtin_types().index_error,
        unsafe { PyExc_IndexError },
        msg.into(),
    );
}

/// A `KeyError` about `key`.
pub(crate) fn set_key_error(key: Object) {
    // (A key that is a tuple is the one argument, not the arguments.)
    let ty = builtin_types().key_error.clone();
    match crate::interp::with_interp_mut(|i| {
        i.call_object(Object::Type(ty.clone()), &[key.clone()], &[])
    }) {
        Some(Ok(exc)) => set_pending(Some(ty), exc),
        _ => set_pending(Some(ty), key),
    }
}

/// Helper used by stop-iteration paths.
pub fn set_stop_iteration() {
    set_pending(Some(builtin_types().stop_iteration.clone()), Object::None);
}

// ----------------------------------------------------------------
// Static `PyExc_*` exception pointers.
//
// CPython exposes these as `PyObject *PyExc_TypeError;` — i.e. a
// data symbol that holds a pointer to the actual type object. We
// match that ABI: each statically-allocated cell starts null and is
// filled in by `init_static_exceptions` at first use.
// ----------------------------------------------------------------

macro_rules! exc_cell {
    ($($name:ident);* $(;)?) => {
        $(
            #[no_mangle]
            pub static mut $name: *mut PyObject = ptr::null_mut();
        )*
    };
}

/// `OSError` by the name that it has on Windows only.
#[cfg(windows)]
#[no_mangle]
pub static mut PyExc_WindowsError: *mut PyObject = ptr::null_mut();

exc_cell! {
    PyExc_BaseException;
    PyExc_BaseExceptionGroup;
    PyExc_Exception;
    PyExc_ArithmeticError;
    PyExc_AssertionError;
    PyExc_AttributeError;
    PyExc_BufferError;
    PyExc_EOFError;
    PyExc_FloatingPointError;
    PyExc_GeneratorExit;
    PyExc_ImportError;
    PyExc_IndentationError;
    PyExc_IndexError;
    PyExc_KeyError;
    PyExc_KeyboardInterrupt;
    PyExc_LookupError;
    PyExc_MemoryError;
    PyExc_ModuleNotFoundError;
    PyExc_NameError;
    PyExc_NotImplementedError;
    PyExc_OSError;
    PyExc_IOError;
    PyExc_OverflowError;
    PyExc_RecursionError;
    PyExc_ReferenceError;
    PyExc_RuntimeError;
    PyExc_StopAsyncIteration;
    PyExc_StopIteration;
    PyExc_SyntaxError;
    PyExc_SystemError;
    PyExc_SystemExit;
    PyExc_TabError;
    PyExc_TimeoutError;
    PyExc_TypeError;
    PyExc_UnboundLocalError;
    PyExc_UnicodeDecodeError;
    PyExc_UnicodeEncodeError;
    PyExc_UnicodeError;
    PyExc_UnicodeTranslateError;
    PyExc_ValueError;
    PyExc_ZeroDivisionError;
    PyExc_BlockingIOError;
    PyExc_BrokenPipeError;
    PyExc_ChildProcessError;
    PyExc_ConnectionAbortedError;
    PyExc_ConnectionError;
    PyExc_ConnectionRefusedError;
    PyExc_ConnectionResetError;
    PyExc_FileExistsError;
    PyExc_FileNotFoundError;
    PyExc_InterruptedError;
    PyExc_IsADirectoryError;
    PyExc_NotADirectoryError;
    PyExc_PermissionError;
    PyExc_ProcessLookupError;
    PyExc_Warning;
    PyExc_UserWarning;
    PyExc_DeprecationWarning;
    PyExc_PendingDeprecationWarning;
    PyExc_SyntaxWarning;
    PyExc_RuntimeWarning;
    PyExc_FutureWarning;
    PyExc_ImportWarning;
    PyExc_UnicodeWarning;
    PyExc_BytesWarning;
    PyExc_ResourceWarning;
}

/// `BaseException_traverse` (CPython `Objects/exceptions.c`): visit the
/// exception tail's dict/args/notes/traceback/context/cause. `self` is
/// any box carrying the faithful [`crate::object::ExcFields`] tail — the
/// leading `PyBaseExceptionObject` region of a C-defined exception
/// subclass instance (psycopg2's `errorObject`) has the same layout.
unsafe extern "C" fn exception_tp_traverse(
    slf: *mut PyObject,
    visit: unsafe extern "C" fn(*mut PyObject, *mut std::ffi::c_void) -> c_int,
    arg: *mut std::ffi::c_void,
) -> c_int {
    if slf.is_null() {
        return 0;
    }
    let exc = unsafe { &(*(slf as *mut crate::object::PyObjectBox)).exc };
    for p in [
        exc.dict,
        exc.args,
        exc.notes,
        exc.traceback,
        exc.context,
        exc.cause,
    ] {
        if !p.is_null() {
            let r = unsafe { visit(p, arg) };
            if r != 0 {
                return r;
            }
        }
    }
    0
}

/// Whether `slot` is a built-in exception's `tp_traverse`.
pub(crate) fn is_exception_traverse(slot: *mut std::ffi::c_void) -> bool {
    std::ptr::eq(slot, exception_tp_traverse as *mut std::ffi::c_void)
}

/// `BaseException_clear`: drop the exception tail's references.
unsafe extern "C" fn exception_tp_clear(slf: *mut PyObject) -> c_int {
    if slf.is_null() {
        return 0;
    }
    let exc = unsafe { &mut (*(slf as *mut crate::object::PyObjectBox)).exc };
    for p in [
        &mut exc.dict,
        &mut exc.args,
        &mut exc.notes,
        &mut exc.traceback,
        &mut exc.context,
        &mut exc.cause,
    ] {
        let old = std::mem::replace(p, ptr::null_mut());
        if !old.is_null() {
            unsafe { crate::object::Py_DecRef(old) };
        }
    }
    0
}

pub fn init_static_exceptions() {
    static INIT_LOCK: Mutex<bool> = Mutex::new(false);
    let mut done = INIT_LOCK.lock().unwrap();
    if *done {
        return;
    }
    *done = true;
    let bt = builtin_types();
    // Each `PyExc_*` slot needs a pointer whose memory layout is a
    // real `PyTypeObjectBox` (i.e. it has a valid `bridge` field that
    // resolves back to the native [`TypeObject`]). The earlier
    // implementation handed out a `PyObjectBox` produced by
    // [`crate::object::into_owned`], which lacks `bridge`; reading
    // it later through `(*p as *mut PyTypeObject).bridge` produces
    // garbage and crashes on `Rc::clone`. We dispatch via
    // [`crate::types::install_user_type`] so every exception type
    // gets a proper bridged static slot (or is folded into an
    // existing one if `bt.value_error` is the same `Rc` as a
    // built-in like `bt.unicode_error`).
    let publish = |slot: *mut *mut PyObject, ty: Rc<TypeObject>| {
        let p = crate::types::install_user_type(&ty);
        // RFC 0076 WS5: extensions that define GC'd exception subclasses
        // in C *chain* to the base's slots directly — psycopg2's
        // `error_traverse`/`error_clear` end with
        // `((PyTypeObject *)PyExc_StandardError)->tp_traverse(self, …)`.
        // A NULL slot there is a jump through zero the first time the
        // collector (or `exc_has_finalizable`) walks an OperationalError.
        // Install CPython's `BaseException_traverse`/`_clear` shape over
        // the faithful exception tail.
        unsafe {
            if (*p).tp_traverse.is_null() {
                (*p).tp_traverse = exception_tp_traverse as *mut std::ffi::c_void;
            }
            if (*p).tp_clear.is_null() {
                (*p).tp_clear = exception_tp_clear as *mut std::ffi::c_void;
            }
        }
        // The type singleton is immortal; we don't need to track
        // an extra reference.
        unsafe { *slot = p as *mut PyObject };
    };
    unsafe {
        publish(&raw mut PyExc_BaseException, bt.base_exception.clone());
        // PEP 654 group root; PyO3's abi3 import table binds it
        // unconditionally (pydantic-core dlopen fails without the symbol).
        publish(
            &raw mut PyExc_BaseExceptionGroup,
            bt.base_exception_group.clone(),
        );
        publish(&raw mut PyExc_Exception, bt.exception.clone());
        publish(&raw mut PyExc_ArithmeticError, bt.arithmetic_error.clone());
        publish(&raw mut PyExc_AssertionError, bt.assertion_error.clone());
        publish(&raw mut PyExc_AttributeError, bt.attribute_error.clone());
        publish(&raw mut PyExc_BufferError, bt.buffer_error.clone());
        publish(&raw mut PyExc_EOFError, bt.eof_error.clone());
        publish(
            &raw mut PyExc_FloatingPointError,
            bt.floating_point_error.clone(),
        );
        publish(&raw mut PyExc_GeneratorExit, bt.generator_exit.clone());
        publish(&raw mut PyExc_ImportError, bt.import_error.clone());
        publish(
            &raw mut PyExc_IndentationError,
            bt.indentation_error.clone(),
        );
        publish(&raw mut PyExc_IndexError, bt.index_error.clone());
        publish(&raw mut PyExc_KeyError, bt.key_error.clone());
        publish(
            &raw mut PyExc_KeyboardInterrupt,
            bt.keyboard_interrupt.clone(),
        );
        publish(&raw mut PyExc_LookupError, bt.lookup_error.clone());
        publish(&raw mut PyExc_MemoryError, bt.memory_error.clone());
        publish(
            &raw mut PyExc_ModuleNotFoundError,
            bt.module_not_found_error.clone(),
        );
        publish(&raw mut PyExc_NameError, bt.name_error.clone());
        publish(
            &raw mut PyExc_NotImplementedError,
            bt.not_implemented_error.clone(),
        );
        publish(&raw mut PyExc_OSError, bt.os_error.clone());
        // IOError is an alias of OSError in Python 3; share the slot so
        // `PyExc_IOError is PyExc_OSError`.
        publish(&raw mut PyExc_IOError, bt.os_error.clone());
        #[cfg(windows)]
        publish(&raw mut PyExc_WindowsError, bt.os_error.clone());
        publish(&raw mut PyExc_OverflowError, bt.overflow_error.clone());
        publish(&raw mut PyExc_RecursionError, bt.recursion_error.clone());
        publish(&raw mut PyExc_ReferenceError, bt.reference_error.clone());
        publish(&raw mut PyExc_RuntimeError, bt.runtime_error.clone());
        publish(
            &raw mut PyExc_StopAsyncIteration,
            bt.stop_async_iteration.clone(),
        );
        publish(&raw mut PyExc_StopIteration, bt.stop_iteration.clone());
        publish(&raw mut PyExc_SyntaxError, bt.syntax_error.clone());
        publish(&raw mut PyExc_SystemError, bt.system_error.clone());
        publish(&raw mut PyExc_SystemExit, bt.system_exit.clone());
        publish(&raw mut PyExc_TabError, bt.tab_error.clone());
        publish(&raw mut PyExc_TimeoutError, bt.timeout_error.clone());
        publish(&raw mut PyExc_TypeError, bt.type_error.clone());
        publish(
            &raw mut PyExc_UnboundLocalError,
            bt.unbound_local_error.clone(),
        );
        publish(
            &raw mut PyExc_UnicodeDecodeError,
            bt.unicode_decode_error.clone(),
        );
        publish(
            &raw mut PyExc_UnicodeEncodeError,
            bt.unicode_encode_error.clone(),
        );
        publish(&raw mut PyExc_UnicodeError, bt.unicode_error.clone());
        publish(
            &raw mut PyExc_UnicodeTranslateError,
            bt.unicode_translate_error.clone(),
        );
        publish(&raw mut PyExc_ValueError, bt.value_error.clone());
        publish(
            &raw mut PyExc_ZeroDivisionError,
            bt.zero_division_error.clone(),
        );
        publish(&raw mut PyExc_BlockingIOError, bt.blocking_io_error.clone());
        publish(&raw mut PyExc_BrokenPipeError, bt.broken_pipe_error.clone());
        publish(
            &raw mut PyExc_ChildProcessError,
            bt.child_process_error.clone(),
        );
        publish(
            &raw mut PyExc_ConnectionAbortedError,
            bt.connection_aborted_error.clone(),
        );
        publish(&raw mut PyExc_ConnectionError, bt.connection_error.clone());
        publish(
            &raw mut PyExc_ConnectionRefusedError,
            bt.connection_refused_error.clone(),
        );
        publish(
            &raw mut PyExc_ConnectionResetError,
            bt.connection_reset_error.clone(),
        );
        publish(&raw mut PyExc_FileExistsError, bt.file_exists_error.clone());
        publish(
            &raw mut PyExc_FileNotFoundError,
            bt.file_not_found_error.clone(),
        );
        publish(
            &raw mut PyExc_InterruptedError,
            bt.interrupted_error.clone(),
        );
        publish(
            &raw mut PyExc_IsADirectoryError,
            bt.is_a_directory_error.clone(),
        );
        publish(
            &raw mut PyExc_NotADirectoryError,
            bt.not_a_directory_error.clone(),
        );
        publish(&raw mut PyExc_PermissionError, bt.permission_error.clone());
        publish(
            &raw mut PyExc_ProcessLookupError,
            bt.process_lookup_error.clone(),
        );
        publish(&raw mut PyExc_Warning, bt.warning.clone());
        publish(&raw mut PyExc_UserWarning, bt.user_warning.clone());
        publish(
            &raw mut PyExc_DeprecationWarning,
            bt.deprecation_warning.clone(),
        );
        publish(
            &raw mut PyExc_PendingDeprecationWarning,
            bt.pending_deprecation_warning.clone(),
        );
        publish(&raw mut PyExc_SyntaxWarning, bt.syntax_warning.clone());
        publish(&raw mut PyExc_RuntimeWarning, bt.runtime_warning.clone());
        publish(&raw mut PyExc_FutureWarning, bt.future_warning.clone());
        publish(&raw mut PyExc_ImportWarning, bt.import_warning.clone());
        publish(&raw mut PyExc_UnicodeWarning, bt.unicode_warning.clone());
        publish(&raw mut PyExc_BytesWarning, bt.bytes_warning.clone());
        publish(&raw mut PyExc_ResourceWarning, bt.resource_warning.clone());
    }
}

// ----------------------------------------------------------------
// FFI surface.
// ----------------------------------------------------------------

/// `PyErr_SetString(type, msg)` — install `type(msg)` as pending.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetString(ty: *mut PyObject, msg: *const c_char) {
    crate::interp::ensure_initialised();
    if !msg.is_null() && unsafe { raise_kept(ty, Some(CStr::from_ptr(msg).to_bytes())) } {
        return;
    }
    let Some(cls) = class_to_raise(ty) else {
        return;
    };
    let s = if msg.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(msg) }
            .to_string_lossy()
            .into_owned()
    };
    set_pending(cls, Object::from_str(s));
}

/// `PyErr_SetObject(type, value)` — install `value` (any object)
/// as the pending value, wrapped in a fresh exception instance of
/// `type` if it isn't already an instance of it.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetObject(ty: *mut PyObject, value: *mut PyObject) {
    crate::interp::ensure_initialised();
    // (A look-up that misses the same key again: `PyErr_SetObject(PyExc_KeyError,
    // key)`.)
    if !value.is_null()
        && !ty.is_null()
        && ptr::eq(
            unsafe { (*value).ob_type },
            crate::types::PyUnicode_Type.as_ptr(),
        )
    {
        if let Some(Object::Str(text)) = unsafe { crate::peek::value_of(value) }.as_deref() {
            if unsafe { raise_kept(ty, Some(text.as_bytes())) } {
                return;
            }
        }
    }
    if ptr::eq(value, crate::singletons::none_ptr()) && unsafe { raise_kept(ty, None) } {
        return;
    }
    let Some(cls) = class_to_raise(ty) else {
        return;
    };
    let v = if value.is_null() {
        Object::None
    } else {
        unsafe { crate::object::clone_object(value) }
    };
    set_pending(cls, v);
}

/// `PyErr_SetNone(type)` — install `type()` as pending.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetNone(ty: *mut PyObject) {
    crate::interp::ensure_initialised();
    if unsafe { raise_kept(ty, None) } {
        return;
    }
    if let Some(cls) = class_to_raise(ty) {
        set_pending(cls, Object::None);
    }
}

/// `PyErr_Occurred()` returns the pending exception's *type*
/// pointer (or null if none). It does **not** consume the cell.
#[no_mangle]
pub unsafe extern "C" fn PyErr_Occurred() -> *mut PyObject {
    crate::interp::ensure_initialised();
    let p = unsafe { *crate::pystate::current_exception_slot() };
    if p.is_null() {
        return ptr::null_mut();
    }
    // (A borrowed reference, as the exception holds its class.)
    unsafe { (*p).ob_type.cast() }
}

/// `PyErr_Clear()` — drop the pending exception.
#[no_mangle]
pub unsafe extern "C" fn PyErr_Clear() {
    clear_thread_local();
}

/// `PyErr_Print()` / `PyErr_PrintEx(int)` — print the pending
/// exception to stderr and clear the cell.
#[no_mangle]
pub unsafe extern "C" fn PyErr_Print() {
    unsafe { PyErr_PrintEx(1) };
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_PrintEx(_set_sys_last: c_int) {
    let Some(p) = take_pending() else {
        return;
    };
    let name =
        p.ty.as_ref()
            .map_or_else(|| "Exception".to_owned(), |t| t.name.clone());
    eprintln!("{name}: {}", message_for(&p.value));
}

/// `PyErr_Fetch(&type, &value, &tb)` — atomically take the
/// pending exception out of the cell.
#[no_mangle]
pub unsafe extern "C" fn PyErr_Fetch(
    ptype: *mut *mut PyObject,
    pvalue: *mut *mut PyObject,
    ptb: *mut *mut PyObject,
) {
    let p = take_pending();
    let (ty, val) = match p {
        Some(p) => (
            p.ty.map(|t| crate::object::into_owned(Object::Type(t)))
                .unwrap_or(ptr::null_mut()),
            crate::object::into_owned(p.value),
        ),
        None => (ptr::null_mut(), ptr::null_mut()),
    };
    unsafe {
        if !ptype.is_null() {
            *ptype = ty;
        }
        if !pvalue.is_null() {
            *pvalue = val;
        }
        if !ptb.is_null() {
            *ptb = ptr::null_mut();
        }
    }
}

/// `PyErr_Restore(type, value, tb)` — re-install a previously-fetched
/// exception. Owns the references; we take them.
#[no_mangle]
pub unsafe extern "C" fn PyErr_Restore(ty: *mut PyObject, value: *mut PyObject, tb: *mut PyObject) {
    // CPython uses a NULL *type* as the "no exception" sentinel: restoring
    // `(NULL, …)` clears the error state. Cython's `tp_dealloc` brackets
    // *every* deallocation with `PyErr_Fetch`/`PyErr_Restore`; with nothing
    // pending it restores `(NULL, NULL, NULL)`, which must clear — not
    // synthesise a bare `RuntimeError`. The old unconditional `set_pending`
    // (with `type_object_for(NULL)` defaulting to `RuntimeError`) installed a
    // spurious message-less `<RuntimeError>` on the way out of dealloc, which
    // then aborted the *next* operation that read the slot (pandas'
    // `_rebuild_blknos_and_blklocs`, whose `for … in enumerate(bp)` frees the
    // iterator inside the loop).
    if ty.is_null() {
        let slot = crate::pystate::current_exception_slot();
        let old = unsafe { *slot };
        unsafe { *slot = ptr::null_mut() };
        if !old.is_null() {
            unsafe { crate::object::Py_DecRef(old) };
        }
        if !value.is_null() {
            unsafe { crate::object::Py_DecRef(value) };
        }
        if !tb.is_null() {
            unsafe { crate::object::Py_DecRef(tb) };
        }
        return;
    }
    let cls = type_object_for(ty);
    let v = if value.is_null() {
        Object::None
    } else {
        unsafe { crate::object::clone_object(value) }
    };
    set_pending(cls, v);
    // `PyErr_Restore` *steals* all three references (CPython consumes them
    // when the error is eventually cleared). `set_pending` installed its own
    // owned reference in the slot; releasing the caller's here keeps the
    // fetch/restore round-trip balanced. Leaking them made the fetched
    // exception instance immortal, and its `__traceback__` pinned the
    // raising frame's *arguments* (+1 per Cython `PyErr_Fetch`/`PyErr_Restore`
    // round-trip: pandas' `map_infer_mask` leaked `self` of every `.str`
    // accessor call, which pinned Series/DataFrames repr'd once forever).
    unsafe {
        crate::object::Py_DecRef(ty);
        if !value.is_null() {
            crate::object::Py_DecRef(value);
        }
        if !tb.is_null() {
            crate::object::Py_DecRef(tb);
        }
    }
}

/// `PyErr_GetRaisedException()` (3.12+) — detach and return the active
/// exception *instance* (a new reference), leaving no error set. This is
/// the modern single-object spelling Cython's `__Pyx_AddTraceback`
/// preamble uses; it transfers the slot's owned reference straight out.
#[no_mangle]
pub unsafe extern "C" fn PyErr_GetRaisedException() -> *mut PyObject {
    crate::interp::ensure_initialised();
    let slot = crate::pystate::current_exception_slot();
    let p = unsafe { *slot };
    unsafe { *slot = ptr::null_mut() };
    p
}

/// `PyErr_SetRaisedException(exc)` (3.12+) — make `exc` the active
/// exception, stealing the reference. Releases any previously-set one.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetRaisedException(exc: *mut PyObject) {
    crate::interp::ensure_initialised();
    let slot = crate::pystate::current_exception_slot();
    let old = unsafe { *slot };
    unsafe { *slot = exc };
    if !old.is_null() {
        unsafe { crate::object::Py_DecRef(old) };
    }
}

/// Match a given exception against a type (or tuple of types).
#[no_mangle]
pub unsafe extern "C" fn PyErr_GivenExceptionMatches(
    given: *mut PyObject,
    exc: *mut PyObject,
) -> c_int {
    if given.is_null() || exc.is_null() {
        return 0;
    }
    let given_ty = match unsafe { crate::object::clone_object(given) } {
        Object::Type(t) => t,
        Object::Instance(inst) => inst.cls(),
        _ => return 0,
    };
    let exc_obj = unsafe { crate::object::clone_object(exc) };
    matches_type(&given_ty, &exc_obj).into()
}

fn matches_type(given: &Rc<TypeObject>, exc: &Object) -> bool {
    match exc {
        Object::Type(t) => given.is_subclass_of(t),
        Object::Tuple(items) => items.iter().any(|item| matches_type(given, item)),
        _ => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_ExceptionMatches(exc: *mut PyObject) -> c_int {
    let raised = unsafe { *crate::pystate::current_exception_slot() };
    if raised.is_null() || exc.is_null() {
        return 0;
    }
    if std::ptr::eq(unsafe { (*raised).ob_type }.cast(), exc) {
        return 1;
    }
    let Some(ty) = pending().and_then(|p| p.ty) else {
        return 0;
    };
    let exc_obj = unsafe { crate::object::clone_object(exc) };
    matches_type(&ty, &exc_obj).into()
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_NormalizeException(
    _exc: *mut *mut PyObject,
    _val: *mut *mut PyObject,
    _tb: *mut *mut PyObject,
) {
    // CPython transforms `(type, args_tuple)` into `(type, instance)`.
    // We never produce that intermediate shape, so this is a no-op.
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_NoMemory() -> *mut PyObject {
    set_pending(
        Some(builtin_types().memory_error.clone()),
        Object::from_static("out of memory"),
    );
    ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_BadArgument() -> c_int {
    set_pending(
        Some(builtin_types().type_error.clone()),
        Object::from_static("bad argument type for built-in operation"),
    );
    0
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_BadInternalCall() {
    set_pending(
        Some(builtin_types().system_error.clone()),
        Object::from_static("bad argument to internal function"),
    );
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_WarnEx(
    category: *mut PyObject,
    msg: *const c_char,
    stacklevel: isize,
) -> c_int {
    unsafe { warn_via_warnings(category, msg, stacklevel) }
}

/// Route a C-level warning (`PyErr_WarnEx` / `PyErr_WarnFormat`) through
/// the Python `warnings` module, exactly as CPython's `do_warn` does.
///
/// This is what lets `warnings.catch_warnings(record=True)`,
/// `simplefilter(...)`, and the `"error"` filter observe warnings raised
/// by C extensions. numpy 2.x, for instance, raises a `DeprecationWarning`
/// from `np.timedelta64(<bare int>)`; pandas' test suite asserts on it via
/// `tm.assert_produces_warning`. Dropping the warning (the old stub) made
/// those assertions silently disagree with CPython.
///
/// Returns 0 normally, or -1 with a pending exception if the active filter
/// escalated the warning into one (`filterwarnings("error")`).
unsafe fn warn_via_warnings(
    category: *mut PyObject,
    msg: *const c_char,
    stacklevel: isize,
) -> c_int {
    crate::interp::ensure_initialised();
    if msg.is_null() {
        return 0;
    }
    // Never clobber a live exception: emitting a warning runs Python
    // (the `warnings` machinery) which may install its own error state.
    // CPython's callers only warn from a clean state; skipping here keeps
    // us safe without changing observable behaviour in practice.
    if pending().is_some() {
        return 0;
    }

    let message = unsafe { crate::strings::PyUnicode_FromString(msg) };
    if message.is_null() {
        return -1;
    }
    // A NULL category means `RuntimeWarning` (CPython's default).
    let cat = if category.is_null() {
        unsafe { PyExc_RuntimeWarning }
    } else {
        category
    };

    let module =
        unsafe { crate::module::PyImport_ImportModule(b"warnings\0".as_ptr() as *const c_char) };
    if module.is_null() {
        unsafe { crate::object::Py_DecRef(message) };
        return -1;
    }
    let warn_fn = unsafe {
        crate::abstract_::PyObject_GetAttrString(module, b"warn\0".as_ptr() as *const c_char)
    };
    unsafe { crate::object::Py_DecRef(module) };
    if warn_fn.is_null() {
        unsafe { crate::object::Py_DecRef(message) };
        return -1;
    }

    let stack = unsafe { crate::numbers::PyLong_FromLongLong(stacklevel as i64) };
    let args = unsafe { crate::containers::PyTuple_New(3) };
    if args.is_null() {
        unsafe {
            crate::object::Py_DecRef(message);
            crate::object::Py_DecRef(stack);
            crate::object::Py_DecRef(warn_fn);
        }
        return -1;
    }
    // `PyTuple_SetItem` steals a reference to each item. We own `message`
    // and `stack` outright; `cat` is borrowed (the caller's category, or
    // the immortal `PyExc_RuntimeWarning` static), so bump it first.
    unsafe {
        crate::object::Py_IncRef(cat);
        crate::containers::PyTuple_SetItem(args, 0, message);
        crate::containers::PyTuple_SetItem(args, 1, cat);
        crate::containers::PyTuple_SetItem(args, 2, stack);
    }

    let res = unsafe { crate::abstract_::PyObject_CallObject(warn_fn, args) };
    unsafe {
        crate::object::Py_DecRef(args);
        crate::object::Py_DecRef(warn_fn);
    }
    if res.is_null() {
        // The active filter turned the warning into an exception; leave it
        // pending and report failure, matching CPython's `PyErr_WarnEx`.
        return -1;
    }
    unsafe { crate::object::Py_DecRef(res) };
    0
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_NewException(
    name: *const c_char,
    base: *mut PyObject,
    _dict: *mut PyObject,
) -> *mut PyObject {
    crate::interp::ensure_initialised();
    if name.is_null() {
        set_runtime_error("PyErr_NewException: NULL name");
        return ptr::null_mut();
    }
    let qualified = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let base_ty = if base.is_null() {
        builtin_types().exception.clone()
    } else {
        match unsafe { crate::object::clone_object(base) } {
            Object::Type(t) => t,
            _ => builtin_types().exception.clone(),
        }
    };
    let bare = qualified
        .rsplit('.')
        .next()
        .unwrap_or(&qualified)
        .to_owned();
    let new_ty = match TypeObject::new_user(&bare, vec![base_ty], DictData::default()) {
        Ok(t) => t,
        Err(_) => {
            set_runtime_error("PyErr_NewException: could not linearise");
            return ptr::null_mut();
        }
    };
    crate::object::into_owned(Object::Type(new_ty))
}

#[no_mangle]
pub unsafe extern "C" fn PyErr_NewExceptionWithDoc(
    name: *const c_char,
    _doc: *const c_char,
    base: *mut PyObject,
    dict: *mut PyObject,
) -> *mut PyObject {
    unsafe { PyErr_NewException(name, base, dict) }
}

/// The class to raise that `p` names; `None`, with a `SystemError` set, for
/// an object that names none, and `Some(None)` for a null pointer.
#[allow(clippy::option_option)]
fn class_to_raise(p: *mut PyObject) -> Option<Option<Rc<TypeObject>>> {
    let class = type_object_for(p);
    if class.is_some() || p.is_null() {
        return Some(class);
    }
    let shown = unsafe { crate::object::clone_object(p) }.repr();
    set_pending(
        Some(builtin_types().system_error.clone()),
        Object::from_str(format!(
            "_PyErr_SetObject: exception {shown} is not a BaseException subclass"
        )),
    );
    None
}

fn type_object_for(p: *mut PyObject) -> Option<Rc<TypeObject>> {
    if p.is_null() {
        return None;
    }
    match unsafe { crate::object::clone_object(p) } {
        Object::Type(t) => Some(t),
        Object::Instance(inst) => Some(inst.cls()),
        _ => None,
    }
}
