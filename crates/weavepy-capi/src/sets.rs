//! The mirrors of sets and frozensets, which are used again.
//!
//! As [`crate::dicts`] has it for dictionaries: a set's mirror is a head, a
//! count, and an empty table, whatever is in it.

use weavepy_vm::object::Object;

use crate::layout::{PySetObject, PYSET_MINSIZE};
use crate::mirror::{self, prefix_of};
use crate::object::{PyObject, PySsizeT};
use crate::stock::Stock;
use crate::types;

const BODY: usize = std::mem::size_of::<PySetObject>();
/// How many blocks wait for their next set.
const SPARES_KEPT: usize = 256;

static SPARES: Stock<SPARES_KEPT> = Stock::new();

/// Whether `ty` is `set` or `frozenset` itself.
#[inline]
pub(crate) fn is_type(ty: *mut types::PyTypeObject) -> bool {
    std::ptr::eq(ty, types::PySet_Type.as_ptr())
        || std::ptr::eq(ty, types::PyFrozenSet_Type.as_ptr())
}

/// A mirror of `obj`, a set or a frozenset, of its type `ty`, with a
/// reference for the caller.
pub(crate) fn mint(obj: Object, ty: *mut types::PyTypeObject) -> *mut PyObject {
    let len = match &obj {
        Object::Set(rc) => rc.borrow().len(),
        Object::FrozenSet(fs) => fs.len(),
        _ => return mirror::mirror_out_fresh(obj, ty),
    } as PySsizeT;
    let p = match SPARES.pop() {
        Some(p) => p,
        None => mirror::alloc_bare(BODY, ty),
    };
    // SAFETY: a block of ours that nothing refers to; its prefix is as it was
    // made, and holds nothing to drop.
    unsafe {
        (*p).ob_refcnt = 1;
        (*p).ob_type = ty;
        let so = p.cast::<PySetObject>();
        (*so).fill = len;
        (*so).used = len;
        (*so).mask = (PYSET_MINSIZE - 1) as PySsizeT;
        (*so).table = (&raw mut (*so).smalltable).cast();
        (*so).hash = -1;
        (*so).finger = 0;
        std::ptr::write(&raw mut (*prefix_of(p)).obj, obj);
    }
    p
}

/// Let go of `p`, the mirror of a set or a frozenset that C has no reference
/// to, and keep its block for another one. False, with nothing done, if it
/// has to be freed.
///
/// # Safety
/// `p` must be a mirror of the bridge's of one of those types, and not be
/// used afterwards if this returns true.
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    let pre = unsafe { &mut *prefix_of(p) };
    if pre.alloc_size != mirror::PREFIX_SIZE + BODY
        || pre.inst.is_some()
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
        || !pre.aux_ptr.is_null()
        || pre.scalar_pinned
        || pre.plain_pinned
        || !matches!(pre.obj, Object::Set(_) | Object::FrozenSet(_))
        || !unsafe { (*p.cast::<PySetObject>()).weakreflist }.is_null()
        || !SPARES.has_room()
    {
        return false;
    }
    unsafe { mirror::unregister_set_box(p) };
    let obj = std::mem::replace(&mut pre.obj, Object::None);
    pre.plain = None;
    // (See `mirror::free_mirror`.)
    weavepy_vm::vm_singletons::queue_cext_dropped(&obj);
    drop(obj);
    // (Kept only now: what the set held may have made others go.)
    if !SPARES.push(p) {
        unsafe { mirror::free_mirror(p) };
    }
    true
}
