//! The mirrors of short ASCII strings.
//!
//! Most strings that cross the bridge are names, keys, and small pieces of
//! text. Their mirrors all have one size here, and one that C has let go of
//! is used for the next string, with nothing to allocate, clear, or register,
//! as [`crate::scalars`] does for numbers.

use weavepy_vm::object::Object;
use weavepy_vm::shared_value::SharedStr;

use crate::layout::{ustate, PyASCIIObject};
use crate::mirror::{self, prefix_of, unicode_form};
use crate::object::{PyHashT, PyObject, PySsizeT};
use crate::stock::Stock;
use crate::types;

const HEAD: usize = std::mem::size_of::<PyASCIIObject>();
/// The body of every block: room for [`LONGEST`] characters and a NUL.
const BODY: usize = HEAD + LONGEST + 1;
const LONGEST: usize = 55;
/// How many blocks wait for their next string.
const SPARES_KEPT: usize = 1 << 12;

static SPARES: Stock = Stock::new(SPARES_KEPT);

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
    if text.len() > LONGEST || mirror::keeps_strings() {
        return crate::object::into_owned(Object::Str(s));
    }
    let hash = SharedStr::known_hash(&s).unwrap_or(-1);
    out(s, hash)
}

/// The mirror of `s`, which isn't an argument of a call nor to be interned,
/// with a reference for the caller.
#[inline]
pub(crate) fn mint(s: SharedStr) -> *mut PyObject {
    let hash = SharedStr::hash_cached(&s);
    out(s, hash)
}

fn out(s: SharedStr, hash: i64) -> *mut PyObject {
    let len = s.len();
    if len > LONGEST || !s.is_ascii() {
        return mirror::mirror_out_unpinned(Object::Str(s));
    }
    let p = match SPARES.pop() {
        Some(p) => p,
        None => mirror::alloc_bare(BODY, types::PyUnicode_Type.as_ptr()),
    };
    // SAFETY: a block of ours that nothing refers to, with room for the text;
    // its prefix is as it was made, and holds nothing to drop.
    unsafe {
        let (kind, ascii, data_off, _) = unicode_form(0);
        debug_assert_eq!(data_off, HEAD);
        (*p).ob_refcnt = 1;
        let ao = p.cast::<PyASCIIObject>();
        (*ao).length = len as PySsizeT;
        (*ao).hash = hash as PyHashT;
        (*ao).state = ustate::pack(0, kind, true, ascii, false);
        let data = p.cast::<u8>().add(HEAD);
        std::ptr::copy_nonoverlapping(s.as_ptr(), data, len);
        *data.add(len) = 0;
        std::ptr::write(&raw mut (*prefix_of(p)).obj, Object::Str(s));
    }
    p
}

/// Keep `p`, the unpinned mirror of a string that C has let go of, for
/// another string. False if it has to be freed.
///
/// # Safety
/// `p` must be one of the bridge's own mirrors with no reference left, and
/// not be used afterwards if this returns true.
#[inline]
pub(crate) unsafe fn keep(p: *mut PyObject) -> bool {
    let pre = unsafe { &mut *prefix_of(p) };
    if pre.alloc_size != mirror::PREFIX_SIZE + BODY
        || pre.str_buffer
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
        || !pre.aux_ptr.is_null()
        || !matches!(pre.obj, Object::Str(_))
    {
        return false;
    }
    if !SPARES.push(p) {
        return false;
    }
    // (Letting go of a string runs no code.)
    pre.obj = Object::None;
    true
}

/// Let go of `p`, which C has no reference to, if it's the mirror of a
/// string: false, with nothing done, for anything else. A pinned one stays.
///
/// # Safety
/// `p` must be an object whose count has reached zero, and not be used
/// afterwards if this returns true.
#[inline]
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    if !std::ptr::eq(unsafe { (*p).ob_type }, types::PyUnicode_Type.as_ptr())
        || !crate::object::is_weavepy_owned(p)
        || mirror::watch_enabled()
    {
        return false;
    }
    crate::containers::invalidate_borrowed_cache(p);
    crate::argparse::drop_tethered(p);
    if !unsafe { (*prefix_of(p)).scalar_pinned } && !unsafe { keep(p) } {
        unsafe { mirror::free_mirror(p) };
    }
    true
}
