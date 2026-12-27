//! Functions of the stable ABI that wheels call and the rest of this crate
//! left out: errors made from `errno` and from Windows' own codes, the
//! writers of `fileobject.h`, the readers of a `PyCFunction`, the buffer
//! functions of old, and a few more.
//!
//! One that is missing costs more than its callers: Windows loads no DLL that
//! imports a function it can't find.

#![allow(clippy::missing_safety_doc)]

use core::ffi::{c_char, c_int, c_void, CStr};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr;

use weavepy_vm::object::Object;

use crate::object::{PyObject, PySsizeT, Py_DecRef};
use crate::wave4::pack_tuple;

/// `o.name(*args)`: a new reference, or NULL with an error set.
unsafe fn call_named(o: *mut PyObject, name: &CStr, args: &[*mut PyObject]) -> *mut PyObject {
    unsafe {
        let method = crate::abstract_::PyObject_GetAttrString(o, name.as_ptr());
        if method.is_null() {
            return method;
        }
        let args = pack_tuple(args);
        let result = crate::abstract_::PyObject_CallObject(method, args);
        Py_DecRef(args);
        Py_DecRef(method);
        result
    }
}

/// 0 once `result` is let go of, or -1 if it's NULL.
unsafe fn done(result: *mut PyObject) -> c_int {
    if result.is_null() {
        return -1;
    }
    unsafe { Py_DecRef(result) };
    0
}

// ---------------------------------------------------------------------------
// Errors from errno
// ---------------------------------------------------------------------------

/// Raises `ty(*args)`. As in CPython it's the type of what the call made that
/// is raised: `OSError(2, "…")` is a `FileNotFoundError`.
unsafe fn raise_made(ty: *mut PyObject, args: &[*mut PyObject]) -> *mut PyObject {
    unsafe {
        let args = pack_tuple(args);
        let error = crate::abstract_::PyObject_CallObject(ty, args);
        Py_DecRef(args);
        if !error.is_null() {
            crate::errors::PyErr_SetObject((*error).ob_type.cast(), error);
            Py_DecRef(error);
        }
    }
    ptr::null_mut()
}

fn errno_now() -> c_int {
    #[cfg(windows)]
    {
        extern "C" {
            fn _errno() -> *mut c_int;
        }
        // SAFETY: the C library's own, of this thread.
        unsafe { *_errno() }
    }
    #[cfg(not(windows))]
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Raises `ty` for the `errno` at `code`, with the names of the files if there
/// are any.
unsafe fn raise_errno(
    ty: *mut PyObject,
    code: c_int,
    name: *mut PyObject,
    name2: *mut PyObject,
) -> *mut PyObject {
    // A signal that came: its handler's error goes first.
    if code == libc::EINTR && crate::late_names::PyErr_CheckSignals() != 0 {
        return ptr::null_mut();
    }
    let message = if code == 0 {
        "Error".to_owned()
    } else {
        // SAFETY: a string of the C library's.
        unsafe { CStr::from_ptr(libc::strerror(code)) }
            .to_string_lossy()
            .into_owned()
    };
    unsafe {
        let number = crate::object::into_owned(Object::Int(i64::from(code)));
        let text = crate::texts::make(&message);
        let result = if name.is_null() {
            raise_made(ty, &[number, text])
        } else if name2.is_null() {
            raise_made(ty, &[number, text, name])
        } else {
            let zero = crate::object::into_owned(Object::Int(0));
            let result = raise_made(ty, &[number, text, name, zero, name2]);
            Py_DecRef(zero);
            result
        };
        Py_DecRef(number);
        Py_DecRef(text);
        result
    }
}

/// `PyErr_SetFromErrno(type)`: raises `type(errno, strerror(errno))`. NULL,
/// always.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetFromErrno(ty: *mut PyObject) -> *mut PyObject {
    let code = errno_now();
    unsafe { raise_errno(ty, code, ptr::null_mut(), ptr::null_mut()) }
}

/// `PyErr_SetFromErrnoWithFilenameObject(type, name)`.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetFromErrnoWithFilenameObject(
    ty: *mut PyObject,
    name: *mut PyObject,
) -> *mut PyObject {
    let code = errno_now();
    unsafe { raise_errno(ty, code, name, ptr::null_mut()) }
}

/// `PyErr_SetFromErrnoWithFilenameObjects(type, name, name2)`.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetFromErrnoWithFilenameObjects(
    ty: *mut PyObject,
    name: *mut PyObject,
    name2: *mut PyObject,
) -> *mut PyObject {
    let code = errno_now();
    unsafe { raise_errno(ty, code, name, name2) }
}

/// A file's name that C gives: NULL stays NULL, and so does one that can't be
/// decoded, with the error set.
unsafe fn file_name(name: *const c_char) -> *mut PyObject {
    if name.is_null() {
        return ptr::null_mut();
    }
    unsafe { crate::strings::PyUnicode_DecodeFSDefault(name) }
}

/// `PyErr_SetFromErrnoWithFilename(type, name)`.
#[no_mangle]
pub unsafe extern "C" fn PyErr_SetFromErrnoWithFilename(
    ty: *mut PyObject,
    name: *const c_char,
) -> *mut PyObject {
    let code = errno_now();
    unsafe {
        let text = file_name(name);
        if text.is_null() && !name.is_null() {
            return text;
        }
        raise_errno(ty, code, text, ptr::null_mut());
        Py_DecRef(text);
    }
    ptr::null_mut()
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod windows {
    use super::{
        c_char, c_int, call_named, file_name, ptr, raise_made, CStr, Object, PyObject, PySsizeT,
        Py_DecRef,
    };

    /// Raises `ty` for the code `code` of Windows', or for `GetLastError()`'s
    /// if that's 0.
    unsafe fn raise_code(
        ty: *mut PyObject,
        code: c_int,
        name: *mut PyObject,
        name2: *mut PyObject,
    ) -> *mut PyObject {
        let code = if code == 0 {
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        } else {
            code
        };
        let none = crate::singletons::none_ptr();
        let or_none = |o: *mut PyObject| if o.is_null() { none } else { o };
        unsafe {
            // (`OSError` finds the `errno` for the code itself.)
            let zero = crate::object::into_owned(Object::Int(0));
            let number = crate::object::into_owned(Object::Int(i64::from(code)));
            let text = crate::texts::make(&weavepy_vm::stdlib::nt_support::format_message(code));
            raise_made(ty, &[zero, text, or_none(name), number, or_none(name2)]);
            Py_DecRef(zero);
            Py_DecRef(number);
            Py_DecRef(text);
        }
        ptr::null_mut()
    }

    /// `PyErr_SetFromWindowsErr(code)`: an `OSError`.
    #[no_mangle]
    pub unsafe extern "C" fn PyErr_SetFromWindowsErr(code: c_int) -> *mut PyObject {
        unsafe {
            raise_code(
                crate::errors::PyExc_OSError,
                code,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    /// `PyErr_SetExcFromWindowsErr(type, code)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyErr_SetExcFromWindowsErr(
        ty: *mut PyObject,
        code: c_int,
    ) -> *mut PyObject {
        unsafe { raise_code(ty, code, ptr::null_mut(), ptr::null_mut()) }
    }

    /// `PyErr_SetExcFromWindowsErrWithFilenameObject(type, code, name)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyErr_SetExcFromWindowsErrWithFilenameObject(
        ty: *mut PyObject,
        code: c_int,
        name: *mut PyObject,
    ) -> *mut PyObject {
        unsafe { raise_code(ty, code, name, ptr::null_mut()) }
    }

    /// `PyErr_SetExcFromWindowsErrWithFilenameObjects(type, code, name, name2)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyErr_SetExcFromWindowsErrWithFilenameObjects(
        ty: *mut PyObject,
        code: c_int,
        name: *mut PyObject,
        name2: *mut PyObject,
    ) -> *mut PyObject {
        unsafe { raise_code(ty, code, name, name2) }
    }

    /// `PyErr_SetExcFromWindowsErrWithFilename(type, code, name)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyErr_SetExcFromWindowsErrWithFilename(
        ty: *mut PyObject,
        code: c_int,
        name: *const c_char,
    ) -> *mut PyObject {
        // (Read first: decoding the name may set another.)
        let code = if code == 0 {
            std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
        } else {
            code
        };
        unsafe {
            let text = file_name(name);
            if text.is_null() && !name.is_null() {
                return text;
            }
            raise_code(ty, code, text, ptr::null_mut());
            Py_DecRef(text);
        }
        ptr::null_mut()
    }

    /// `PyErr_SetFromWindowsErrWithFilename(code, name)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyErr_SetFromWindowsErrWithFilename(
        code: c_int,
        name: *const c_char,
    ) -> *mut PyObject {
        unsafe { PyErr_SetExcFromWindowsErrWithFilename(crate::errors::PyExc_OSError, code, name) }
    }

    /// The first of the two values that `_codecs.function(*args)` gives, and
    /// the second, which is a number.
    unsafe fn codec(function: &CStr, args: &[*mut PyObject]) -> (*mut PyObject, PySsizeT) {
        unsafe {
            let module = crate::module::PyImport_ImportModule(c"_codecs".as_ptr());
            if module.is_null() {
                return (module, 0);
            }
            let pair = call_named(module, function, args);
            Py_DecRef(module);
            if pair.is_null() {
                return (pair, 0);
            }
            let first = crate::abstract_::PySequence_GetItem(pair, 0);
            let second = crate::abstract_::PySequence_GetItem(pair, 1);
            Py_DecRef(pair);
            let count = crate::numbers::as_i64(second) as PySsizeT;
            Py_DecRef(second);
            (first, count)
        }
    }

    unsafe fn errors_or_none(errors: *const c_char) -> *mut PyObject {
        if errors.is_null() {
            return crate::object::into_owned(Object::None);
        }
        unsafe { crate::strings::PyUnicode_FromString(errors) }
    }

    /// `PyUnicode_DecodeCodePageStateful(page, bytes, size, errors, consumed)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyUnicode_DecodeCodePageStateful(
        page: c_int,
        bytes: *const c_char,
        size: PySsizeT,
        errors: *const c_char,
        consumed: *mut PySsizeT,
    ) -> *mut PyObject {
        unsafe {
            let page = crate::object::into_owned(Object::Int(i64::from(page)));
            let data = crate::strings::PyBytes_FromStringAndSize(bytes, size);
            let errors = errors_or_none(errors);
            let last = crate::object::into_owned(Object::Bool(consumed.is_null()));
            let (text, used) = codec(c"code_page_decode", &[page, data, errors, last]);
            for o in [page, data, errors, last] {
                Py_DecRef(o);
            }
            if !consumed.is_null() {
                *consumed = used;
            }
            text
        }
    }

    /// `PyUnicode_EncodeCodePage(page, text, errors)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyUnicode_EncodeCodePage(
        page: c_int,
        text: *mut PyObject,
        errors: *const c_char,
    ) -> *mut PyObject {
        unsafe {
            let page = crate::object::into_owned(Object::Int(i64::from(page)));
            let errors = errors_or_none(errors);
            let (bytes, _) = codec(c"code_page_encode", &[page, text, errors]);
            Py_DecRef(page);
            Py_DecRef(errors);
            bytes
        }
    }

    /// `PyUnicode_DecodeMBCSStateful(bytes, size, errors, consumed)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyUnicode_DecodeMBCSStateful(
        bytes: *const c_char,
        size: PySsizeT,
        errors: *const c_char,
        consumed: *mut PySsizeT,
    ) -> *mut PyObject {
        // (CP_ACP, the system's own page.)
        unsafe { PyUnicode_DecodeCodePageStateful(0, bytes, size, errors, consumed) }
    }

    /// `PyUnicode_DecodeMBCS(bytes, size, errors)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyUnicode_DecodeMBCS(
        bytes: *const c_char,
        size: PySsizeT,
        errors: *const c_char,
    ) -> *mut PyObject {
        unsafe { PyUnicode_DecodeMBCSStateful(bytes, size, errors, ptr::null_mut()) }
    }

    /// `PyUnicode_AsMBCSString(text)`.
    #[no_mangle]
    pub unsafe extern "C" fn PyUnicode_AsMBCSString(text: *mut PyObject) -> *mut PyObject {
        unsafe { PyUnicode_EncodeCodePage(0, text, ptr::null()) }
    }
}

#[cfg(windows)]
pub use windows::*;

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// `Py_PRINT_RAW`: `str` of the object and not its `repr`.
const PRINT_RAW: c_int = 1;

/// `PyFile_WriteObject(value, file, flags)`.
#[no_mangle]
pub unsafe extern "C" fn PyFile_WriteObject(
    value: *mut PyObject,
    file: *mut PyObject,
    flags: c_int,
) -> c_int {
    if file.is_null() {
        crate::errors::set_type_error("writeobject with NULL file");
        return -1;
    }
    unsafe {
        let text = if flags & PRINT_RAW != 0 {
            crate::abstract_::PyObject_Str(value)
        } else {
            crate::abstract_::PyObject_Repr(value)
        };
        if text.is_null() {
            return -1;
        }
        let result = call_named(file, c"write", &[text]);
        Py_DecRef(text);
        done(result)
    }
}

/// `PyFile_WriteString(text, file)`: -1, and nothing written, if an error is
/// set already.
#[no_mangle]
pub unsafe extern "C" fn PyFile_WriteString(text: *const c_char, file: *mut PyObject) -> c_int {
    unsafe {
        if !crate::errors::PyErr_Occurred().is_null() {
            return -1;
        }
        if file.is_null() {
            crate::errors::PyErr_SetString(
                crate::errors::PyExc_SystemError,
                c"null file for PyFile_WriteString".as_ptr(),
            );
            return -1;
        }
        let text = crate::strings::PyUnicode_FromString(text);
        if text.is_null() {
            return -1;
        }
        let rc = PyFile_WriteObject(text, file, PRINT_RAW);
        Py_DecRef(text);
        rc
    }
}

/// `PyFile_GetLine(file, n)`: the next line; at most `n` characters of it if
/// `n` is positive; if it's negative, without its newline and with an
/// `EOFError` at the end of the file.
#[no_mangle]
pub unsafe extern "C" fn PyFile_GetLine(file: *mut PyObject, n: c_int) -> *mut PyObject {
    if file.is_null() {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let line = unsafe {
        if n > 0 {
            let most = crate::object::into_owned(Object::Int(i64::from(n)));
            let line = call_named(file, c"readline", &[most]);
            Py_DecRef(most);
            line
        } else {
            call_named(file, c"readline", &[])
        }
    };
    if line.is_null() {
        return line;
    }
    let (empty, shorter) = match unsafe { crate::object::clone_object_value(line) } {
        Object::Str(s) => (s.is_empty(), s.strip_suffix('\n').map(crate::texts::make)),
        Object::Bytes(b) => (
            b.is_empty(),
            b.strip_suffix(b"\n").map(|b| unsafe {
                crate::strings::PyBytes_FromStringAndSize(b.as_ptr().cast(), b.len() as PySsizeT)
            }),
        ),
        _ => {
            unsafe { Py_DecRef(line) };
            crate::errors::set_type_error("object.readline() returned non-string");
            return ptr::null_mut();
        }
    };
    if n >= 0 {
        if let Some(shorter) = shorter {
            unsafe { Py_DecRef(shorter) };
        }
        return line;
    }
    if empty {
        unsafe {
            Py_DecRef(line);
            crate::errors::PyErr_SetString(
                crate::errors::PyExc_EOFError,
                c"EOF when reading a line".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    let Some(shorter) = shorter else { return line };
    unsafe { Py_DecRef(line) };
    shorter
}

// ---------------------------------------------------------------------------
// PyCFunction
// ---------------------------------------------------------------------------

/// The definition of the C function at `f`, or `None` with an error set.
unsafe fn definition(f: *mut PyObject) -> Option<*mut crate::layout::PyCFunctionObject> {
    if f.is_null()
        || unsafe {
            crate::types::PyType_IsSubtype(
                (*f).ob_type.cast(),
                crate::types::PyCFunction_Type.as_ptr(),
            )
        } == 0
    {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return None;
    }
    Some(f.cast())
}

/// `METH_STATIC`.
const METH_STATIC: c_int = 0x20;

/// `PyCFunction_GetFunction(f)`: the C function. (NULL for one that the VM
/// implements, there being none.)
#[no_mangle]
pub unsafe extern "C" fn PyCFunction_GetFunction(f: *mut PyObject) -> *mut c_void {
    unsafe {
        let Some(f) = definition(f) else {
            return ptr::null_mut();
        };
        let ml = (*f).m_ml;
        if ml.is_null() {
            return ptr::null_mut();
        }
        ptr::addr_of!((*ml).ml_meth).cast::<*mut c_void>().read()
    }
}

/// `PyCFunction_GetFlags(f)`: its `METH_*` flags.
#[no_mangle]
pub unsafe extern "C" fn PyCFunction_GetFlags(f: *mut PyObject) -> c_int {
    unsafe {
        match definition(f) {
            None => -1,
            Some(f) if (*f).m_ml.is_null() => 0,
            Some(f) => (*(*f).m_ml).ml_flags,
        }
    }
}

/// `PyCFunction_GetSelf(f)`: what it's bound to, borrowed.
#[no_mangle]
pub unsafe extern "C" fn PyCFunction_GetSelf(f: *mut PyObject) -> *mut PyObject {
    unsafe {
        let Some(at) = definition(f) else {
            return ptr::null_mut();
        };
        if PyCFunction_GetFlags(f) & METH_STATIC != 0 {
            return ptr::null_mut();
        }
        (*at).m_self
    }
}

// ---------------------------------------------------------------------------
// The buffer functions of Python 2, which the stable ABI keeps
// ---------------------------------------------------------------------------

/// Where `o`'s bytes are. The buffer is let go of at once, as in CPython: the
/// address is good for as long as the object keeps its memory.
unsafe fn bytes_of(
    o: *mut PyObject,
    buf: *mut *mut c_void,
    len: *mut PySsizeT,
    flags: c_int,
) -> c_int {
    if o.is_null() || buf.is_null() || len.is_null() {
        if unsafe { crate::errors::PyErr_Occurred() }.is_null() {
            unsafe {
                crate::errors::PyErr_SetString(
                    crate::errors::PyExc_SystemError,
                    c"null argument to internal routine".as_ptr(),
                );
            }
        }
        return -1;
    }
    unsafe {
        let mut view = std::mem::MaybeUninit::<crate::buffer::Py_buffer>::zeroed();
        if crate::buffer::PyObject_GetBuffer(o, view.as_mut_ptr(), flags) != 0 {
            return -1;
        }
        let view = view.assume_init_mut();
        *buf = view.buf;
        *len = view.len;
        crate::buffer::PyBuffer_Release(view);
    }
    0
}

/// `PyObject_AsReadBuffer(o, &buf, &len)`. protobuf calls it.
#[no_mangle]
pub unsafe extern "C" fn PyObject_AsReadBuffer(
    o: *mut PyObject,
    buf: *mut *mut c_void,
    len: *mut PySsizeT,
) -> c_int {
    unsafe { bytes_of(o, buf, len, 0) }
}

/// `PyObject_AsCharBuffer(o, &buf, &len)`.
#[no_mangle]
pub unsafe extern "C" fn PyObject_AsCharBuffer(
    o: *mut PyObject,
    buf: *mut *mut c_void,
    len: *mut PySsizeT,
) -> c_int {
    unsafe { bytes_of(o, buf, len, 0) }
}

/// `PyObject_AsWriteBuffer(o, &buf, &len)`.
#[no_mangle]
pub unsafe extern "C" fn PyObject_AsWriteBuffer(
    o: *mut PyObject,
    buf: *mut *mut c_void,
    len: *mut PySsizeT,
) -> c_int {
    // (PyBUF_WRITABLE.)
    unsafe { bytes_of(o, buf, len, 1) }
}

/// `PyObject_CheckReadBuffer(o)`: whether it has bytes in one piece to read.
#[no_mangle]
pub unsafe extern "C" fn PyObject_CheckReadBuffer(o: *mut PyObject) -> c_int {
    let (mut buf, mut len) = (ptr::null_mut(), 0);
    unsafe {
        if bytes_of(o, &mut buf, &mut len, 0) == 0 {
            return 1;
        }
        crate::errors::PyErr_Clear();
    }
    0
}

// ---------------------------------------------------------------------------
// Interpreter, threads, collector
// ---------------------------------------------------------------------------

/// `PyThreadState_GetInterpreter(tstate)`: there is one. cffi asks for it.
#[no_mangle]
pub unsafe extern "C" fn PyThreadState_GetInterpreter(_tstate: *mut c_void) -> *mut c_void {
    unsafe { crate::abi313::PyInterpreterState_Get() }
}

/// `PyInterpreterState_Head()`: the first of the interpreters.
#[no_mangle]
pub unsafe extern "C" fn PyInterpreterState_Head() -> *mut c_void {
    unsafe { crate::abi313::PyInterpreterState_Get() }
}

/// `PyInterpreterState_Next(interp)`: there is no other.
#[no_mangle]
pub extern "C" fn PyInterpreterState_Next(_interp: *mut c_void) -> *mut c_void {
    ptr::null_mut()
}

/// `PyEval_InitThreads()`, which does nothing since Python 3.7.
#[no_mangle]
pub extern "C" fn PyEval_InitThreads() {}

/// `PyEval_ThreadsInitialized()`.
#[no_mangle]
pub extern "C" fn PyEval_ThreadsInitialized() -> c_int {
    1
}

/// `PyThread_init_thread()`.
#[no_mangle]
pub extern "C" fn PyThread_init_thread() {}

thread_local! {
    /// The values of this thread for the keys of `PyThread_create_key`.
    static VALUES: RefCell<HashMap<c_int, *mut c_void>> = RefCell::new(HashMap::new());
    /// What `PyEval_GetLocals` gave out last.
    static LENT_LOCALS: Cell<*mut PyObject> = const { Cell::new(ptr::null_mut()) };
}

/// `PyThread_create_key()`: a key for a value that each thread has its own of.
/// (Numbers aren't used again: a thread keeps what it stored under a key that
/// another deleted.)
#[no_mangle]
pub extern "C" fn PyThread_create_key() -> c_int {
    static NEXT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[no_mangle]
pub extern "C" fn PyThread_delete_key(key: c_int) {
    PyThread_delete_key_value(key);
}

#[no_mangle]
pub extern "C" fn PyThread_set_key_value(key: c_int, value: *mut c_void) -> c_int {
    let set = VALUES.try_with(|v| v.borrow_mut().insert(key, value));
    if set.is_ok() {
        0
    } else {
        -1
    }
}

#[no_mangle]
pub extern "C" fn PyThread_get_key_value(key: c_int) -> *mut c_void {
    VALUES
        .try_with(|v| v.borrow().get(&key).copied())
        .ok()
        .flatten()
        .unwrap_or(ptr::null_mut())
}

#[no_mangle]
pub extern "C" fn PyThread_delete_key_value(key: c_int) {
    let _ = VALUES.try_with(|v| v.borrow_mut().remove(&key));
}

/// `PyThread_ReInitTLS()`: nothing to do after a fork.
#[no_mangle]
pub extern "C" fn PyThread_ReInitTLS() {}

/// `PyEval_GetLocals()`: the current frame's names, borrowed. They last until
/// the thread's next call.
#[no_mangle]
pub extern "C" fn PyEval_GetLocals() -> *mut PyObject {
    let locals = crate::wave4::PyEval_GetFrameLocals();
    let before = LENT_LOCALS.with(|lent| lent.replace(locals));
    if !before.is_null() {
        unsafe { Py_DecRef(before) };
    }
    locals
}

/// `PyGC_Enable()`: whether the collector ran by itself already.
#[no_mangle]
pub extern "C" fn PyGC_Enable() -> c_int {
    weavepy_vm::gc_trace::with_state(|s| {
        let before = s.is_enabled();
        s.enable();
        c_int::from(before)
    })
}

/// `PyGC_Disable()`: whether it ran by itself until now.
#[no_mangle]
pub extern "C" fn PyGC_Disable() -> c_int {
    weavepy_vm::gc_trace::with_state(|s| {
        let before = s.is_enabled();
        s.disable();
        c_int::from(before)
    })
}

/// `PyGC_IsEnabled()`.
#[no_mangle]
pub extern "C" fn PyGC_IsEnabled() -> c_int {
    weavepy_vm::gc_trace::with_state(|s| c_int::from(s.is_enabled()))
}

// ---------------------------------------------------------------------------
// Text, sets, code, sys
// ---------------------------------------------------------------------------

/// `PyUnicode_GetSize(text)`: its length, by the older name.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_GetSize(text: *mut PyObject) -> PySsizeT {
    unsafe { crate::strings::PyUnicode_GetLength(text) }
}

/// `PyUnicode_Partition(text, separator)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Partition(
    text: *mut PyObject,
    separator: *mut PyObject,
) -> *mut PyObject {
    unsafe { call_named(text, c"partition", &[separator]) }
}

/// `PyUnicode_RPartition(text, separator)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_RPartition(
    text: *mut PyObject,
    separator: *mut PyObject,
) -> *mut PyObject {
    unsafe { call_named(text, c"rpartition", &[separator]) }
}

/// `_PySet_Update(set, items)`: mypyc's code calls it.
#[no_mangle]
pub unsafe extern "C" fn _PySet_Update(set: *mut PyObject, items: *mut PyObject) -> c_int {
    unsafe { done(call_named(set, c"update", &[items])) }
}

/// `_Py_SetImmortal(o)`: a reference that nobody lets go of.
#[no_mangle]
pub unsafe extern "C" fn _Py_SetImmortal(o: *mut PyObject) {
    unsafe { crate::object::Py_IncRef(o) };
}

/// `PyCode_GetCode(code)`: its bytecode.
#[no_mangle]
pub unsafe extern "C" fn PyCode_GetCode(code: *mut PyObject) -> *mut PyObject {
    unsafe { crate::abstract_::PyObject_GetAttrString(code, c"co_code".as_ptr()) }
}

/// `PySys_SetObject(name, value)`: sets `sys.name`, or deletes it if `value`
/// is NULL.
#[no_mangle]
pub unsafe extern "C" fn PySys_SetObject(name: *const c_char, value: *mut PyObject) -> c_int {
    unsafe {
        let sys = crate::module::PyImport_ImportModule(c"sys".as_ptr());
        if sys.is_null() {
            return -1;
        }
        let rc = if !value.is_null() {
            crate::abstract_::PyObject_SetAttrString(sys, name, value)
        } else if crate::abstract_::PyObject_HasAttrString(sys, name) != 0 {
            crate::abstract_::PyObject_DelAttrString(sys, name)
        } else {
            0
        };
        Py_DecRef(sys);
        rc
    }
}
