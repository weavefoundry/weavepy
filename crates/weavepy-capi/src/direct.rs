//! Strings and bytes that C and the VM share.
//!
//! What the VM has for a `bytes` or an ASCII `str` is, word for word, what
//! CPython has: a count of references, a word that is C's for the type, the
//! length, the hash, for a string its state, and the text with a zero after
//! it (see `weavepy_vm::shared_value`). So C is given that very object, with
//! nothing to allocate, to copy, or to look up, and `x is y` is the same
//! question on both sides.
//!
//! An object of the type `bytes` is always one of these, and so is one of the
//! type `str` whose state says that it's ASCII; neither is in the registry of
//! the bridge's own ([`crate::object::is_weavepy_owned`]), nor has it a prefix.
//! Text that isn't ASCII has a mirror (see [`crate::mirror`]): the VM has it
//! in UTF-8, and C as characters of one width.

use std::mem::ManuallyDrop;

use weavepy_vm::object::Object;
use weavepy_vm::shared_value::{SharedSlice, SharedStr, ThinArc};

use crate::layout::{ustate, PyASCIIObject, PyBytesObject, PyVarObject};
use crate::object::{PyHashT, PyObject};
use crate::types::{PyBytes_Type, PyTypeObject, PyUnicode_Type};

const _: () = {
    assert!(std::mem::size_of::<PyASCIIObject>() == 40);
    assert!(std::mem::offset_of!(PyBytesObject, ob_sval) == 32);
};

/// Which of them an object is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Str,
    Bytes,
}

/// Which of the shared objects `p`, whose type is `ty`, is, if it is one.
///
/// # Safety
/// `p` must be live.
#[inline(always)]
pub(crate) unsafe fn kind_of(p: *mut PyObject, ty: *mut PyTypeObject) -> Option<Kind> {
    if std::ptr::eq(ty, PyUnicode_Type.as_ptr()) {
        let state = unsafe { (*p.cast::<PyASCIIObject>()).state };
        return (state >> ustate::ASCII_SHIFT & 1 != 0).then_some(Kind::Str);
    }
    std::ptr::eq(ty, PyBytes_Type.as_ptr()).then_some(Kind::Bytes)
}

/// Whether `p` is a shared object.
///
/// # Safety
/// `p` must be live.
#[inline(always)]
pub(crate) unsafe fn is(p: *mut PyObject) -> bool {
    unsafe { kind_of(p, (*p).ob_type) }.is_some()
}

/// The string `s` as C has it, with the reference that `s` was; or `s`, if it
/// isn't ASCII.
#[inline]
pub(crate) fn str_out(s: SharedStr) -> Result<*mut PyObject, SharedStr> {
    match SharedStr::c_object(&s, PyUnicode_Type.as_ptr() as usize) {
        Some(p) => {
            std::mem::forget(s);
            Ok(p.cast())
        }
        None => Err(s),
    }
}

/// The bytes `b` as C has them, with the reference that `b` was.
#[inline]
pub(crate) fn bytes_out(b: SharedSlice<u8>) -> *mut PyObject {
    let p = ThinArc::c_object(&b, PyBytes_Type.as_ptr() as usize);
    std::mem::forget(b);
    p.cast()
}

/// The object that `value` is for C, if it's one of these: with no reference
/// but `value`'s own.
#[inline(always)]
pub(crate) fn of(value: &Object) -> Option<*mut PyObject> {
    match value {
        Object::Str(s) => {
            SharedStr::c_object(s, PyUnicode_Type.as_ptr() as usize).map(<*mut _>::cast)
        }
        Object::Bytes(b) => Some(ThinArc::c_object(b, PyBytes_Type.as_ptr() as usize).cast()),
        _ => None,
    }
}

/// The value of the shared object `p`, whose reference the result is. `None`,
/// and the reference is still there, for a string in which C has written what
/// isn't ASCII.
///
/// # Safety
/// `p` must be live, one of `kind`, and the caller's to give up; or the result
/// is never dropped.
#[inline(always)]
pub(crate) unsafe fn value(p: *mut PyObject, kind: Kind) -> Option<Object> {
    // SAFETY: an object of the type is one that `str_out` or `bytes_out` gave.
    unsafe {
        match kind {
            Kind::Str => {
                let s = SharedStr::from_c_object(p.cast());
                if SharedStr::unsettled(&s) && !SharedStr::settle(&s) {
                    std::mem::forget(s);
                    return None;
                }
                Some(Object::Str(s))
            }
            Kind::Bytes => Some(Object::Bytes(SharedSlice::from_c_object(p.cast()))),
        }
    }
}

/// The value of the shared object `p`, with a reference of its own.
///
/// # Safety
/// `p` must be live, and one of `kind`.
#[inline(always)]
pub(crate) unsafe fn clone(p: *mut PyObject, kind: Kind) -> Object {
    match unsafe { value(p, kind) } {
        Some(v) => {
            // (One reference for the caller, and the one that stays C's.)
            std::mem::forget(Object::clone(&v));
            v
        }
        None => unsafe { mended(p) },
    }
}

/// The value of the shared object `p`, whose reference goes with it.
///
/// # Safety
/// `p` must be live, one of `kind`, and the caller's to give up.
#[inline(always)]
pub(crate) unsafe fn take(p: *mut PyObject, kind: Kind) -> Object {
    match unsafe { value(p, kind) } {
        Some(v) => v,
        None => {
            let v = unsafe { mended(p) };
            unsafe { crate::object::Py_DecRef(p) };
            v
        }
    }
}

/// The text of `p`, an ASCII string by its state in which C has written other
/// characters, as Latin-1, which is how C reads them.
#[cold]
#[inline(never)]
unsafe fn mended(p: *mut PyObject) -> Object {
    let s = p.cast::<PyASCIIObject>();
    // SAFETY: as many characters as it says it has, after the struct.
    let text = unsafe { std::slice::from_raw_parts(s.add(1).cast::<u8>(), (*s).length as usize) };
    Object::from_str(text.iter().map(|&c| char::from(c)).collect::<String>())
}

/// The end of the shared object `p`, whose last reference is gone.
///
/// # Safety
/// `p` must be one of `kind`, and its count zero.
#[inline(always)]
pub(crate) unsafe fn free(p: *mut PyObject, kind: Kind) {
    unsafe {
        match kind {
            Kind::Str => SharedStr::free_c_object(p.cast()),
            Kind::Bytes => SharedSlice::<u8>::free_c_object(p.cast()),
        }
    }
}

/// Whether the shared object `p` is the one that the VM has as `value`.
#[inline(always)]
pub(crate) fn same(p: *mut PyObject, value: &Object) -> bool {
    match value {
        Object::Str(s) => SharedStr::text_word(s) == p as usize,
        Object::Bytes(b) => ThinArc::word(b) == p as usize,
        _ => false,
    }
}

/// The hash of the shared object `p`, if it's known.
///
/// # Safety
/// `p` must be live, and one of these.
#[inline(always)]
pub(crate) unsafe fn known_hash(p: *mut PyObject) -> Option<PyHashT> {
    const _: () = assert!(
        std::mem::offset_of!(PyASCIIObject, hash) == std::mem::offset_of!(PyBytesObject, ob_shash)
    );
    let hash = unsafe { (*p.cast::<PyASCIIObject>()).hash };
    (hash != -1).then_some(hash)
}

/// How long the shared object `p` is, and where its text is.
///
/// # Safety
/// As [`known_hash`]'s, and `kind` its own.
#[inline(always)]
pub(crate) unsafe fn text(p: *mut PyObject, kind: Kind) -> (usize, *mut u8) {
    const _: () = assert!(
        std::mem::offset_of!(PyASCIIObject, length) == std::mem::offset_of!(PyVarObject, ob_size)
    );
    let head = match kind {
        Kind::Str => std::mem::size_of::<PyASCIIObject>(),
        Kind::Bytes => std::mem::offset_of!(PyBytesObject, ob_sval),
    };
    unsafe {
        let len = (*p.cast::<PyVarObject>()).ob_size;
        (len.max(0) as usize, p.cast::<u8>().add(head))
    }
}

/// Whether C may write in the string `p`: it's a new one, or as good as one.
///
/// # Safety
/// `p` must be live, and a shared string.
#[inline]
pub(crate) unsafe fn writable(p: *mut PyObject) -> bool {
    unsafe { (*p).ob_refcnt == 1 && known_hash(p).is_none() }
}

/// Whether there's memory for an object of `len` bytes. (The allocations of
/// the VM's own strings end the process where there isn't.)
#[inline]
fn has_room(len: usize) -> bool {
    len < 1 << 28 || {
        let layout = isize::try_from(len)
            .ok()
            .and_then(|n| n.checked_add(64))
            .and_then(|n| std::alloc::Layout::from_size_align(n as usize, 16).ok());
        layout.is_some_and(|layout| {
            // SAFETY: a size above zero, and the block just allocated.
            unsafe {
                let p = std::alloc::alloc(layout);
                if !p.is_null() {
                    std::alloc::dealloc(p, layout);
                }
                !p.is_null()
            }
        })
    }
}

/// A new string of `len` ASCII characters, which C is to write, or null where
/// there's no room for that many.
pub(crate) fn staged_str(len: usize) -> *mut PyObject {
    if !has_room(len) {
        return std::ptr::null_mut();
    }
    str_out_staged(SharedStr::staged(len))
}

/// New `bytes` of the length `len`, which C is to write, or null with a
/// `MemoryError` set.
pub(crate) fn staged_bytes(len: usize) -> *mut PyObject {
    if !has_room(len) {
        return unsafe { crate::errors::PyErr_NoMemory() };
    }
    bytes_out(SharedSlice::staged(len))
}

/// `left + right`, two shared objects of `kind`, with the reference to `left`
/// that the caller had: in the memory of `left`, if that was the only one.
///
/// # Safety
/// Both must be live, and the reference to `left` the caller's to give up.
pub(crate) unsafe fn append(
    left: *mut PyObject,
    right: *mut PyObject,
    kind: Kind,
) -> Option<*mut PyObject> {
    let (n, _) = unsafe { text(left, kind) };
    let (more, _) = unsafe { text(right, kind) };
    let whole = n.checked_add(more).filter(|&n| has_room(n))?;
    if left == right {
        return None;
    }
    if more == 0 {
        return Some(left);
    }
    // SAFETY: (a string that C wrote what isn't ASCII in stays unsettled)
    unsafe {
        let settled = kind == Kind::Str
            && [left, right].into_iter().all(|p| {
                let s = ManuallyDrop::new(SharedStr::from_c_object(p.cast()));
                !SharedStr::unsettled(&s)
            });
        let to = resized(left, kind, whole);
        std::ptr::copy_nonoverlapping(text(right, kind).1, text(to, kind).1.add(n), more);
        if settled {
            SharedStr::sealed(&ManuallyDrop::new(SharedStr::from_c_object(to.cast())));
        }
        Some(to)
    }
}

/// The shared object `p`, whose reference the caller gives up, with the length
/// `len`: what it had, and room for C to write in after that. It's the same
/// object if the caller's was the only reference, though its place may be
/// another.
///
/// # Safety
/// `p` must be live, one of `kind`, and the caller's to give up.
pub(crate) unsafe fn resized(p: *mut PyObject, kind: Kind, len: usize) -> *mut PyObject {
    unsafe {
        match kind {
            Kind::Str => {
                let s = SharedStr::resized(SharedStr::from_c_object(p.cast()), len);
                str_out_staged(s)
            }
            Kind::Bytes => bytes_out(SharedSlice::resized(
                SharedSlice::from_c_object(p.cast()),
                len,
            )),
        }
    }
}

#[inline]
fn str_out_staged(s: SharedStr) -> *mut PyObject {
    let p = SharedStr::c_object(&s, PyUnicode_Type.as_ptr() as usize);
    std::mem::forget(s);
    p.expect("a staged string is ASCII").cast()
}
