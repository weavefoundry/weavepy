//! The mirrors of dictionaries, which are used again.
//!
//! A dictionary's mirror is a head and a count, whatever is in it. One that C
//! has let go of is kept for the next dictionary, with nothing to allocate,
//! clear, or register, as [`crate::texts`] does for strings.

use weavepy_vm::object::Object;
use weavepy_vm::sync::Rc;

use crate::layout::PyDictObject;
use crate::mirror::{self, prefix_of};
use crate::object::{PyObject, PySsizeT};
use crate::stock::Stock;
use crate::types;

const BODY: usize = std::mem::size_of::<PyDictObject>();
/// How many blocks wait for their next dictionary.
const SPARES_KEPT: usize = 1 << 10;

static SPARES: Stock<SPARES_KEPT> = Stock::new();

/// A mirror of the dictionary `obj`, with a reference for the caller.
pub(crate) fn mint(obj: Object) -> *mut PyObject {
    let Object::Dict(rc) = &obj else {
        return crate::object::into_owned(obj);
    };
    let len = rc.borrow().len();
    // (The mirror's own is one reference.)
    let shared = Rc::strong_count(rc) > 1;
    let p = match SPARES.pop() {
        Some(p) => p,
        None => mirror::alloc_bare(BODY, types::PyDict_Type.as_ptr()),
    };
    // SAFETY: a block of ours that nothing refers to; its prefix is as it was
    // made, and holds nothing to drop.
    unsafe {
        (*p).ob_refcnt = 1;
        (*p.cast::<PyDictObject>()).ma_used = len as PySsizeT;
        let pre = prefix_of(p);
        (*pre).shared = shared;
        std::ptr::write(&raw mut (*pre).obj, obj);
        crate::idents::note(&(*pre).obj, p);
    }
    p
}

/// Let go of `p`, the mirror of a dictionary, whose boxes are gone already
/// and which C has no reference to, and keep its block for another one.
/// False, with nothing done, if it has to be freed.
///
/// # Safety
/// `p` must be a `dict` of the bridge's, and not be used afterwards if this
/// returns true.
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    let pre = unsafe { &mut *prefix_of(p) };
    if pre.alloc_size != mirror::PREFIX_SIZE + BODY
        || pre.inst.is_some()
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
        || !pre.aux_ptr.is_null()
        || pre.scalar_pinned
        || pre.plain_pinned
        || !matches!(pre.obj, Object::Dict(_))
        || !SPARES.has_room()
    {
        return false;
    }
    let obj = std::mem::replace(&mut pre.obj, Object::None);
    crate::idents::forget(&obj, p);
    pre.plain = None;
    // (See `mirror::free_mirror`.)
    weavepy_vm::vm_singletons::queue_cext_dropped(&obj);
    drop(obj);
    // (Kept only now: what the dictionary held may have made others go.)
    if !SPARES.push(p) {
        unsafe { mirror::free_mirror(p) };
    }
    true
}
