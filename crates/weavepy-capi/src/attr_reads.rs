//! The attributes of extension types' objects that C code reads.
//!
//! NumPy, and everything that Cython makes, asks for `a.flags`, `a.dtype`, or
//! `d.itemsize` with `PyObject_GetAttr`, although the answer is another C
//! function's, or a field of the struct. The way through the interpreter makes
//! values of the object, of its name, and of the answer; what is found there is
//! kept here by the type and the name, so that the next read is a call from C
//! to C, as it is in CPython.

use weavepy_vm::object::Object;
use weavepy_vm::shared_value::SharedStr;
use weavepy_vm::types::TypeObject;
use weavepy_vm::Interpreter;

use crate::getset::{Accessor, Getter};
use crate::layout::tpflags;
use crate::lock::GilMutex;
use crate::object::{PyObject, PySsizeT};

#[derive(Clone, Copy)]
enum How {
    /// A getter of the extension's.
    Getter(Getter),
    /// The field of this type at this offset.
    Member(std::os::raw::c_int, PySsizeT),
    /// Something else, for the interpreter to find.
    Other,
}

struct Read {
    ty: usize,
    /// The class of `ty`, which lives as long as the process, and its
    /// version when it was looked at.
    cls: *const TypeObject,
    ver: u64,
    name: Object,
    how: How,
    /// Whether reading an attribute is nothing but looking for it: no
    /// `__getattribute__` or `__getattr__` has a part in it.
    plain: bool,
}

// SAFETY: used under the GIL, as the class it points to is.
unsafe impl Send for Read {}

const SIZE: usize = 512;

static READS: GilMutex<Vec<Option<Read>>> = GilMutex::new(Vec::new());

#[inline]
fn at(ty: usize, name: &SharedStr) -> usize {
    let (ty, name) = (ty >> 4, SharedStr::text_word(name) >> 4);
    let h = (ty ^ name.rotate_left(17)).wrapping_mul(0x9E37_79B9_7F4A_7C15_u64 as usize);
    h >> (usize::BITS - SIZE.trailing_zeros())
}

/// What a kept read gave.
pub(crate) enum Got {
    /// A new reference, or null with the getter's exception set.
    Read(*mut PyObject),
    /// It's for the interpreter.
    Other,
    /// Nothing is known.
    Unknown,
}

/// The attribute `name` of `o`, as `PyObject_GenericGetAttr` finds it, or, if
/// it isn't to be `generic`, as `PyObject_GetAttr` does.
///
/// # Safety
/// `o` must be a live object.
#[inline]
pub(crate) unsafe fn get(o: *mut PyObject, name: &Object, generic: bool) -> Got {
    let Object::Str(text) = name else {
        return Got::Unknown;
    };
    let ty = unsafe { (*o).ob_type };
    let how = {
        let Ok(reads) = READS.lock() else {
            return Got::Unknown;
        };
        let Some(Some(read)) = reads.get(at(ty as usize, text)) else {
            return Got::Unknown;
        };
        let same = matches!(&read.name, Object::Str(n) if SharedStr::ptr_eq(n, text));
        if read.ty != ty as usize
            || !same
            // SAFETY: a class that C knows is never freed.
            || unsafe { &*read.cls }.attr_version.stamp() != read.ver
        {
            return Got::Unknown;
        }
        if read.plain || generic {
            read.how
        } else {
            How::Other
        }
    };
    match how {
        How::Getter((get, closure)) => {
            Got::Read(unsafe { get(o, closure as *mut std::ffi::c_void) })
        }
        How::Member(ty, offset) => match unsafe { crate::getset::member_out(o, ty, offset) } {
            Some(p) => Got::Read(p),
            None => Got::Other,
        },
        How::Other => Got::Other,
    }
}

/// Keep how the attribute `name` of `o`, which [`get`] doesn't know, is read.
///
/// # Safety
/// `o` must be a live object.
#[inline(never)]
pub(crate) unsafe fn note(o: *mut PyObject, name: &Object) {
    let Object::Str(text) = name else {
        return;
    };
    let ty = unsafe { (*o).ob_type };
    if ty.is_null()
        || unsafe { (*ty).tp_flags } & tpflags::TYPE_SUBCLASS != 0
        || crate::object::is_weavepy_owned(o) && !unsafe { crate::mirror::is_instance_body(o) }
    {
        return;
    }
    let Some(cls) = (unsafe { crate::types::bridge_ref(ty) }) else {
        return;
    };
    let accessor = match cls.lookup(text) {
        Some(Object::Property(p)) if !text.starts_with("__") => crate::getset::accessor(&p.fget()),
        _ => None,
    };
    let how = match accessor {
        Some(Accessor::Getter(g)) => How::Getter(g),
        Some(Accessor::Member(ty, offset)) => How::Member(ty, offset),
        None => How::Other,
    };
    let read = Read {
        ty: ty as usize,
        cls: weavepy_vm::sync::Rc::as_ptr(cls),
        ver: cls.attr_version.stamp(),
        name: name.clone(),
        how,
        plain: Interpreter::reads_plainly(cls) && crate::abstract_::own_getattro(o).is_none(),
    };
    let old = READS.lock().map(|mut reads| {
        if reads.is_empty() {
            reads.resize_with(SIZE, || None);
        }
        reads[at(ty as usize, text)].replace(read)
    });
    drop(old);
}
