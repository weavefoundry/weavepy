//! Strings that C makes of UTF-8 text.

use weavepy_vm::object::Object;
use weavepy_vm::shared_value::SharedStr;

use crate::mirror;
use crate::object::PyObject;

/// The bytes `text` as a string's, if they are UTF-8.
#[inline]
pub(crate) fn utf8(text: &[u8]) -> Option<&str> {
    if text.is_ascii() {
        // SAFETY: ASCII is UTF-8.
        return Some(unsafe { std::str::from_utf8_unchecked(text) });
    }
    std::str::from_utf8(text).ok()
}

/// A string that C makes, as [`crate::object::into_owned`] hands it out. Its
/// hash isn't computed yet, as CPython's isn't: `PyObject_Hash` does.
#[inline]
pub(crate) fn make(text: &str) -> *mut PyObject {
    let s = SharedStr::from(text);
    if mirror::keeps_strings() {
        return crate::object::into_owned(Object::Str(s));
    }
    match crate::direct::str_out(s) {
        Ok(p) => p,
        Err(s) => mirror::mirror_out_unpinned(Object::Str(s)),
    }
}
