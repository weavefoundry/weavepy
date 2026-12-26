//! The names of attributes and methods that C passes as text.
//!
//! `PyObject_GetAttrString(o, "shape")` names the same few attributes over
//! and over, from string literals. The string made of such a name is kept
//! here with its hash, for the next call that has the same text.

use std::cell::UnsafeCell;
use std::ffi::CStr;

use weavepy_vm::object::Object;
use weavepy_vm::shared_value::SharedStr;

const SLOTS: usize = 256;
const LONGEST: usize = 48;

thread_local! {
    static KEPT: UnsafeCell<[Option<SharedStr>; SLOTS]> =
        const { UnsafeCell::new([const { None }; SLOTS]) };
}

/// The string of `text`.
pub(crate) fn of(text: &CStr) -> Object {
    let bytes = text.to_bytes();
    if bytes.is_empty() || bytes.len() > LONGEST {
        return Object::from_str(text.to_string_lossy());
    }
    let n = bytes.len();
    let mix = usize::from(bytes[0])
        ^ (usize::from(bytes[n - 1]) << 2)
        ^ (usize::from(bytes[n / 2]) << 4)
        ^ (n * 37);
    let kept = KEPT.try_with(|kept| {
        // SAFETY: the thread's own table, which nothing that runs here reads
        // or writes again.
        let slot = unsafe { &mut (*kept.get())[mix % SLOTS] };
        if let Some(s) = slot {
            if s.as_bytes() == bytes {
                return Object::Str(s.clone());
            }
        }
        let s = SharedStr::from(&*text.to_string_lossy());
        *slot = Some(s.clone());
        Object::Str(s)
    });
    kept.unwrap_or_else(|_| Object::from_str(text.to_string_lossy()))
}
