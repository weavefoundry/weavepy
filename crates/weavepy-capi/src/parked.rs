//! List and dict mirrors kept between calls.
//!
//! A list crosses into C as a `PyListObject` whose `ob_item` buffer holds a
//! box for each element, so building one takes time in proportion to the
//! list, and a program that hands the same list to an extension again and
//! again would build and free all of it at each call. When C lets go of the
//! mirror of a list that the program still has, the mirror is parked here,
//! and the list's next crossing takes it back after comparing the list with
//! the digest the buffer was made for.
//!
//! A parked mirror holds no reference to the list, only a weak one, which
//! keeps the list's address (the key here) from being used again. It does
//! hold its elements' boxes, so a list is parked only while every element is
//! a number, a string or another plain value: nothing whose release a
//! program could observe.
//!
//! A dict's mirror is cheap, but the boxes C borrows from it
//! (`PyDict_GetItem`, `PyDict_Next`) belong to it, and are parked with it.

use crate::lock::GilMutex;
use std::collections::hash_map::Entry as MapEntry;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use weavepy_vm::fasthash::FxHashMap;
use weavepy_vm::object::{DictData, Object};
use weavepy_vm::sync::{Rc, RefCell, Weak};

use crate::mirror::{self, list_part, prefix_of};
use crate::object::{is_weavepy_owned, PyObject, PyObjectBox};

/// How many mirrors are kept.
const SLOTS: usize = 256;
/// How many boxes one may hold, and all of them together.
const MOST_OF_ONE: usize = 32 * 1024;
const MOST_OF_ALL: usize = 64 * 1024;

/// The list or dict a mirror stands for.
enum Of {
    List(#[allow(dead_code)] Weak<RefCell<Vec<Object>>>),
    Dict(#[allow(dead_code)] Weak<RefCell<DictData>>),
}

struct Parked {
    mirror: usize,
    key: usize,
    /// The boxes it holds, and one for itself.
    weight: usize,
    of: Of,
}

struct Lot {
    slots: Vec<Option<Parked>>,
    by_key: FxHashMap<usize, usize>,
    /// Slots whose mirror was taken back.
    free: Vec<usize>,
    /// The next slot to be cleared for a newcomer.
    oldest: usize,
    weight: usize,
}

impl Lot {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            by_key: FxHashMap::default(),
            free: Vec::new(),
            oldest: 0,
            weight: 0,
        }
    }

    fn vacate(&mut self, slot: usize) -> Option<Parked> {
        let gone = self.slots[slot].take()?;
        self.by_key.remove(&gone.key);
        self.weight -= gone.weight;
        self.free.push(slot);
        Some(gone)
    }

    /// Park `new`; the mirrors that had to go for it are the caller's to
    /// free, once the lot is unlocked.
    fn park(&mut self, new: Parked) -> Vec<Parked> {
        let mut out = Vec::new();
        if let Some(&slot) = self.by_key.get(&new.key) {
            out.extend(self.vacate(slot));
        }
        while self.weight + new.weight > MOST_OF_ALL
            || (self.free.is_empty() && self.slots.len() == SLOTS)
        {
            let slot = self.oldest;
            self.oldest = (slot + 1) % self.slots.len();
            out.extend(self.vacate(slot));
        }
        let slot = self.free.pop().unwrap_or_else(|| {
            self.slots.push(None);
            self.slots.len() - 1
        });
        self.weight += new.weight;
        self.by_key.insert(new.key, slot);
        self.slots[slot] = Some(new);
        out
    }

    fn take(&mut self, key: usize) -> Option<Parked> {
        let MapEntry::Occupied(at) = self.by_key.entry(key) else {
            return None;
        };
        let slot = *at.get();
        self.vacate(slot)
    }
}

static LOT: GilMutex<Option<Lot>> = GilMutex::new(None);
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// The lists and dicts whose mirrors were freed last. One that is here when
/// its mirror is let go again is worth keeping; most cross only once.
static RECENT: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

fn seen_recently(key: usize, state: u64) -> bool {
    let token = (key as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .rotate_left(23)
        ^ state;
    let cell = &RECENT[((key >> 4) ^ (key >> 12)) & 255];
    cell.swap(token, Ordering::Relaxed) == token
}

fn park(new: Parked) {
    let gone = {
        let Ok(mut lot) = LOT.lock() else { return };
        let lot = lot.get_or_insert_with(Lot::new);
        let gone = lot.park(new);
        COUNT.store(lot.by_key.len(), Ordering::Relaxed);
        gone
    };
    for old in gone {
        unsafe { free(old) };
    }
}

fn take(key: usize) -> Option<Parked> {
    if COUNT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let mut lot = LOT.lock().ok()?;
    let lot = lot.as_mut()?;
    let found = lot.take(key);
    COUNT.store(lot.by_key.len(), Ordering::Relaxed);
    found
}

/// # Safety
/// `old` was taken out of the lot, and C has no reference to its mirror.
unsafe fn free(old: Parked) {
    let p = old.mirror as *mut PyObject;
    if matches!(old.of, Of::List(_)) {
        unsafe { (*list_part(prefix_of(p))).list_mint = None };
    }
    crate::containers::invalidate_borrowed_cache(p);
    unsafe { mirror::free_mirror(p) };
}

/// Whether the mirror `p`, whose last C reference is going, may be kept at
/// all: it was made for a list or dict the program had, which it still has.
///
/// # Safety
/// `p` must be a mirror of ours.
unsafe fn keepable(p: *mut PyObject, holders: usize) -> bool {
    let pre = unsafe { &*prefix_of(p) };
    pre.shared && holders > 1 && !weavepy_vm::gil::free_threading_enabled()
}

/// Whether every element of the list mirror `p` is a plain value, and
/// whether every box is one that outlives C's references (see
/// [`mirror::MirrorPrefix::scalar_pinned`]).
///
/// # Safety
/// `p` must be a faithful list with `n` elements.
unsafe fn plain_elements(p: *mut PyObject, n: usize) -> Option<bool> {
    let base = unsafe { (*(p as *const crate::layout::PyListObject)).ob_item };
    let mut pinned = true;
    for i in 0..n {
        let q = unsafe { *base.add(i) };
        if q.is_null() {
            return None;
        }
        let head = unsafe { &*q };
        if crate::object::is_immortal_refcnt(head.ob_refcnt) {
            continue;
        }
        // (One that the VM has too lives as long as the value does.)
        if unsafe { crate::direct::is(q) } {
            continue;
        }
        if !mirror::is_leaf_type(head.ob_type) || !is_weavepy_owned(q) {
            return None;
        }
        pinned &= unsafe { (*prefix_of(q)).scalar_pinned };
    }
    Some(pinned)
}

/// Keep the list mirror `p`, whose last C reference is going. `false` if it
/// has to be freed.
///
/// # Safety
/// `p` must be a faithful `list` mirror of ours that C has no reference to.
pub(crate) unsafe fn park_list(p: *mut PyObject) -> bool {
    let pre = unsafe { prefix_of(p) };
    let Object::List(rc) = (unsafe { &(*pre).obj }) else {
        return false;
    };
    if !unsafe { keepable(p, Rc::strong_count(rc)) } {
        return false;
    }
    let rc = rc.clone();
    if unsafe { (*pre).list_synced() } {
        unsafe { mirror::adopt_c_list_writes(p) };
    }
    let Some((made_for, vm)) = (unsafe { (*list_part(pre)).list_mint }) else {
        return false;
    };
    // A buffer C wrote to is the general path's, which adopts the writes.
    let (digest, n) = unsafe { mirror::list_ptr_snapshot(p) };
    if (digest, n) != made_for || n == 0 || n > MOST_OF_ONE {
        return false;
    }
    let key = Rc::as_ptr(&rc) as usize;
    let known = unsafe { (*list_part(pre)).plain };
    if known != Some(digest) {
        if known.is_none() && !seen_recently(key, vm.0) {
            return false;
        }
        let Some(pinned) = (unsafe { plain_elements(p, n) }) else {
            return false;
        };
        unsafe {
            (*list_part(pre)).plain = Some(digest);
            (*list_part(pre)).plain_pinned = pinned;
        }
    }
    unsafe {
        mirror::detach_list(p);
        (*pre).obj = Object::None;
        (*p).ob_refcnt = 0;
    }
    park(Parked {
        mirror: p as usize,
        key,
        weight: n + 1,
        of: Of::List(Rc::downgrade(&rc)),
    });
    true
}

/// The parked mirror of `obj`, a list, brought up to date: a new reference.
pub(crate) fn unpark_list(key: usize, obj: &Object) -> Option<*mut PyObject> {
    let found = take(key)?;
    let (Object::List(rc), Of::List(_)) = (obj, &found.of) else {
        unsafe { free(found) };
        return None;
    };
    let p = found.mirror as *mut PyObject;
    let pre = unsafe { prefix_of(p) };
    // An argument's boxes have to outlive the call, which only pinned ones do.
    if mirror::arg_pin_active() && !unsafe { (*list_part(pre)).plain_pinned } {
        unsafe { free(found) };
        return None;
    }
    let now = mirror::digest_objects(rc.borrow().iter());
    unsafe {
        (*pre).obj = obj.clone();
        (*p).ob_refcnt = 1;
    }
    mirror::register_list_box(key, p);
    if unsafe { (*list_part(pre)).list_mint }.is_none_or(|(_, vm)| vm != now) {
        unsafe { mirror::republish_list(p) };
    }
    // (Last: the list was seeded for that, and isn't any more.)
    crate::kept::note(p);
    Some(p)
}

/// [`park_list`] for the dict mirror `p`.
///
/// # Safety
/// `p` must be a faithful `dict` mirror of ours that C has no reference to.
pub(crate) unsafe fn park_dict(p: *mut PyObject) -> bool {
    let pre = unsafe { prefix_of(p) };
    let Object::Dict(rc) = (unsafe { &(*pre).obj }) else {
        return false;
    };
    if !unsafe { keepable(p, Rc::strong_count(rc)) } {
        return false;
    }
    let len = rc.borrow().len();
    let Some(boxes) = crate::containers::plain_dict_boxes(p) else {
        return false;
    };
    // Boxes of keys the dict no longer has are kept only up to a point.
    if boxes == 0 || boxes > MOST_OF_ONE || boxes > 2 * len + 16 {
        return false;
    }
    let key = Rc::as_ptr(rc) as usize;
    if unsafe { !(*pre).kept_before } {
        if !seen_recently(key, len as u64) {
            return false;
        }
        unsafe { (*pre).kept_before = true };
    }
    let of = Of::Dict(Rc::downgrade(rc));
    unsafe {
        crate::idents::forget(&(*pre).obj, p);
        (*pre).obj = Object::None;
        (*p).ob_refcnt = 0;
    }
    park(Parked {
        mirror: p as usize,
        key,
        weight: boxes + 1,
        of,
    });
    true
}

/// The parked mirror of `obj`, a dict: a new reference.
pub(crate) fn unpark_dict(obj: &Object) -> Option<*mut PyObject> {
    if COUNT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let Object::Dict(rc) = obj else { return None };
    let found = take(Rc::as_ptr(rc) as usize)?;
    if !matches!(found.of, Of::Dict(_)) {
        unsafe { free(found) };
        return None;
    }
    let p = found.mirror as *mut PyObject;
    unsafe {
        (*prefix_of(p)).obj = obj.clone();
        crate::idents::note(obj, p);
        (*p).ob_refcnt = 1;
        mirror::sync_dict_ma_used(p);
    }
    Some(p)
}

/// How many dead contexts are kept.
const CONTEXTS: usize = 256;

/// Contexts that C made and let go of, each with its box, which holds the
/// only reference to it, and no mapping. (An event loop in C copies the
/// current context for each callback, and lets go of it after the call.)
static SPARE_CONTEXTS: GilMutex<Vec<usize>> = GilMutex::new(Vec::new());

/// `PyContext_CopyCurrent`'s result, made of a context that C has let go of.
#[inline]
pub(crate) fn context() -> Option<*mut PyObject> {
    let spares = SPARE_CONTEXTS.alone()?;
    // SAFETY: the GIL is held, and a kept box is live.
    unsafe {
        let p = (*spares).pop()? as *mut PyObject;
        (*p).ob_refcnt = 1;
        let ctx = &(*p.cast::<PyObjectBox>()).payload.obj;
        if weavepy_vm::stdlib::contextvars_native::renew_for_c(ctx) {
            return Some(p);
        }
        // (Of a class that isn't `contextvars.Context` any more.)
        crate::object::Py_DecRef(p);
        None
    }
}

/// Keep the instance of the box `p`, which C has no reference to any more, if
/// it's a context that nothing else knows.
///
/// # Safety
/// `p` must be a live [`PyObjectBox`] with no C references.
#[inline]
pub(crate) unsafe fn park_context(p: *mut PyObject) -> bool {
    let payload = unsafe { &(*p.cast::<PyObjectBox>()).payload };
    let Object::Instance(ctx) = &payload.obj else {
        return false;
    };
    let Some(spares) = SPARE_CONTEXTS.alone() else {
        return false;
    };
    // SAFETY: as above.
    if unsafe { (*spares).len() } >= CONTEXTS {
        return false;
    }
    let weak = usize::from(payload.home.is_some());
    let Some(mapping) = weavepy_vm::stdlib::contextvars_native::spend_for_c(ctx, weak) else {
        return false;
    };
    // SAFETY: as above.
    unsafe {
        (*p).ob_refcnt = 0;
        (*spares).push(p as usize);
    }
    // (Last: the end of what is in it may run code.)
    crate::object::drop_from_c(mapping);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: usize, weight: usize) -> Parked {
        Parked {
            mirror: key,
            key,
            weight,
            of: Of::List(Weak::new()),
        }
    }

    #[test]
    fn a_full_lot_lets_the_oldest_go() {
        let mut lot = Lot::new();
        for key in 0..SLOTS {
            assert!(lot.park(entry(key * 8, 2)).is_empty());
        }
        let gone = lot.park(entry(80_000, 2));
        assert_eq!(gone.iter().map(|g| g.key).collect::<Vec<_>>(), [0]);
        assert_eq!(lot.by_key.len(), SLOTS);
        assert!(lot.take(0).is_none());
        // A slot that was taken back is used before another mirror goes.
        assert_eq!(lot.take(16).map(|t| t.key), Some(16));
        assert!(lot.park(entry(16, 2)).is_empty());
        assert_eq!(lot.weight, SLOTS * 2);
    }

    #[test]
    fn weight_is_bounded_and_a_key_has_one_mirror() {
        let mut lot = Lot::new();
        for key in 1..=4 {
            lot.park(entry(key * 8, MOST_OF_ONE));
            assert!(lot.weight <= MOST_OF_ALL);
        }
        assert_eq!(lot.by_key.len(), MOST_OF_ALL / MOST_OF_ONE);
        let gone = lot.park(entry(32, 3));
        assert_eq!(gone.len(), 1);
        assert_eq!((gone[0].key, gone[0].weight), (32, MOST_OF_ONE));
    }
}
