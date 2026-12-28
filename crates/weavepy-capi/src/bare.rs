//! Tuples and lists made of pointers alone.
//!
//! The arguments of a call go to C in a tuple that nearly always dies with
//! the call, and a tuple or a list that C builds is nearly always read once,
//! by the VM, when C returns it. Neither needs a value of the VM's behind
//! it: it's a block with the pointers in it, kept for the next one
//! afterwards. The VM's value is made from the pointers if C hands the block
//! over while it still has a use for it (see `mirror::native_of`); until
//! then there is only the one copy, with nothing to be kept in agreement
//! with.

use weavepy_vm::object::Object;

use weavepy_vm::fasthash::FxHashMap;

use crate::layout;
use crate::lock::GilMutex;
use crate::mirror::{self, prefix_of};
use crate::object::{PyObject, PySsizeT};
use crate::stock::Stock;
use crate::types;

/// The longest tuple whose block is used again.
pub(crate) const FEW: usize = 8;
/// The body of each, whatever its length.
const BODY: usize = layout::TUPLE_HEAD_BYTES + FEW * std::mem::size_of::<*mut PyObject>();
/// How many blocks wait for their next tuple, and for their next list.
const SPARES_KEPT: usize = 256;
/// The longest buffer that a list's block waits with.
const SLOTS_KEPT: usize = 64;
/// So many spare lists, of which the first [`SPARES_KEPT`] keep their buffers.
const LISTS_KEPT: usize = 1 << 11;

static SPARES: Stock<SPARES_KEPT> = Stock::new();
static SPARE_LISTS: Stock<LISTS_KEPT> = Stock::new();

/// Where the pointers of the tuple `p` are.
#[inline]
unsafe fn items(p: *mut PyObject) -> *mut *mut PyObject {
    let to = p as *mut layout::PyTupleObject;
    unsafe { std::ptr::addr_of_mut!((*to).ob_item) as *mut *mut PyObject }
}

/// The items of `p`, an exact `tuple`, as C has them.
///
/// # Safety
/// `p` must stay live, and nothing write its items, while the slice is used.
#[inline]
pub(crate) unsafe fn pointers<'a>(p: *mut PyObject) -> &'a [*mut PyObject] {
    let n = unsafe { (*(p as *const layout::PyVarObject)).ob_size }.max(0);
    unsafe { std::slice::from_raw_parts(items(p), n as usize) }
}

/// A tuple of `n` pointers, at least one, each of which the caller writes
/// before anything else happens. (Blocks for up to [`FEW`] are used again.)
#[inline]
pub(crate) fn unfilled(n: usize) -> (*mut PyObject, *mut *mut PyObject) {
    debug_assert!(n > 0);
    let spare = if n <= FEW { SPARES.pop() } else { None };
    let p = match spare {
        Some(p) => p,
        None => {
            let body = layout::TUPLE_HEAD_BYTES + n.max(FEW) * std::mem::size_of::<*mut PyObject>();
            mirror::alloc_bare(body, types::PyTuple_Type.as_ptr())
        }
    };
    unsafe {
        (*p).ob_refcnt = 1;
        (*(p as *mut layout::PyVarObject)).ob_size = n as PySsizeT;
        (*(p as *mut layout::PyTupleObject)).ob_hash = -1;
        (p, items(p))
    }
}

/// The tuple of `args` for a call, with a reference for the caller, or null
/// when it's too long (or empty) to be one of these.
#[inline]
pub(crate) fn of_args(args: &[Object]) -> *mut PyObject {
    tuple_of(args, |arg| crate::object::into_owned(arg.clone()))
}

#[inline]
fn tuple_of(args: &[Object], out: impl Fn(&Object) -> *mut PyObject) -> *mut PyObject {
    if args.is_empty() || args.len() > FEW {
        return std::ptr::null_mut();
    }
    // (Crossing a value can run code, such as a type's `tp_alloc`: the
    // pointers come first.)
    let mut few = [std::ptr::null_mut(); FEW];
    for (slot, arg) in few.iter_mut().zip(args) {
        *slot = out(arg);
    }
    let (p, slots) = unfilled(args.len());
    unsafe { std::ptr::copy_nonoverlapping(few.as_ptr(), slots, args.len()) };
    p
}

/// C's copy of `value`, a list or a tuple, if it has no other reference
/// than `value`, which ends with the call: whatever C does to the copy,
/// nothing can compare the two, so it is its pointers alone.
///
/// The same goes for what is in `value` and nowhere else: `array([[1, 2],
/// [3, 4]])` has three such lists.
pub(crate) fn of_alone(value: &Object) -> Option<*mut PyObject> {
    of_alone_within(value, DEEPEST)
}

/// How deep in one another they may be.
const DEEPEST: u32 = 16;

/// C's reference to `value`, an item of a list or a tuple that [`of_alone`]
/// copies.
#[inline]
fn item_out(value: &Object, deeper: u32) -> *mut PyObject {
    match value {
        // (A number that isn't an argument itself needs no pin: the copy that
        // it's in has a reference to it. One that isn't equal to itself is
        // known by its address: the same one twice stays the same.)
        Object::Float(f) if !f.is_nan() => return crate::scalars::mint(Object::Float(*f)),
        Object::None | Object::Bool(_) | Object::Int(_) => {
            return match (mirror::immortal_box(value), value) {
                (Some(p), _) => p,
                (None, Object::Int(i)) => crate::scalars::mint(Object::Int(*i)),
                _ => crate::object::into_owned(value.clone()),
            };
        }
        Object::List(_) | Object::Tuple(_) if deeper != 0 => {
            if let Some(p) = of_alone_within(value, deeper - 1) {
                return p;
            }
        }
        _ => {}
    }
    crate::object::into_owned(value.clone())
}

fn of_alone_within(value: &Object, deeper: u32) -> Option<*mut PyObject> {
    match value {
        Object::Tuple(t) if weavepy_vm::object::SharedTuple::strong_count(t) == 1 => {
            let p = tuple_of(t, |item| item_out(item, deeper));
            (!p.is_null()).then_some(p)
        }
        Object::List(l) if weavepy_vm::sync::Rc::strong_count(l) == 1 => {
            let items = l.try_borrow().ok()?;
            let n = items.len();
            let p = new_list(n);
            for (i, item) in items.iter().enumerate() {
                let item = item_out(item, deeper);
                // (Its slots have `None` until then, which needs no release.)
                unsafe { *(*(p as *mut layout::PyListObject)).ob_item.add(i) = item };
            }
            Some(p)
        }
        _ => None,
    }
}

/// A new list of `items` for C.
pub(crate) fn list_of(items: Vec<Object>) -> *mut PyObject {
    let list = Object::new_list(items);
    of_alone(&list).unwrap_or_else(|| crate::object::into_owned(list))
}

/// The empty tuple. There is one for the process and it's never freed, as
/// CPython's is: generated code takes it without a reference and may give
/// one back.
#[inline]
pub(crate) fn no_items() -> *mut PyObject {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static EMPTY: AtomicUsize = AtomicUsize::new(0);
    let p = EMPTY.load(Ordering::Acquire) as *mut PyObject;
    if !p.is_null() {
        return p;
    }
    let ty = crate::types::PyTuple_Type.as_ptr();
    let p = mirror::mirror_out_fresh(Object::new_tuple(Vec::new()), ty);
    unsafe { (*p).ob_refcnt = crate::object::IMMORTAL_REFCNT };
    match EMPTY.compare_exchange(0, p as usize, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => p,
        // Another thread's came first; this one is never handed out.
        Err(theirs) => theirs as *mut PyObject,
    }
}

/// Whether the tuple `p` is one of these and no one has asked for the VM's
/// tuple of it.
#[inline]
unsafe fn is_bare(p: *mut PyObject) -> bool {
    let pre = unsafe { &*prefix_of(p) };
    matches!(pre.obj, Object::None)
        && pre.aux_ptr.is_null()
        && pre.alloc_size >= mirror::PREFIX_SIZE + BODY
        && pre.destructor.is_none()
        && pre.user_data.is_null()
        && !pre.scalar_pinned
}

/// Put the block of `p`, whose items are gone, by for the next tuple.
unsafe fn put_by(p: *mut PyObject) {
    unsafe { (*(p as *mut layout::PyVarObject)).ob_size = 0 };
    let long = unsafe { (*prefix_of(p)).alloc_size } != mirror::PREFIX_SIZE + BODY;
    if long || !SPARES.push(p) {
        unsafe { mirror::free_mirror(p) };
    }
}

/// Release the tuple `p` that no one refers to any more. False, with nothing
/// done, if it isn't one of these.
///
/// # Safety
/// `p` must be one of the bridge's tuples, and not be used after this has
/// returned true.
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    let crossed = if unsafe { is_bare(p) } {
        None
    } else {
        match unsafe { uncross(p) } {
            None => return false,
            crossed => crossed,
        }
    };
    let n = unsafe { (*(p as *mut layout::PyVarObject)).ob_size }.max(0) as usize;
    for i in (0..n).rev() {
        let item = unsafe { *items(p).add(i) };
        if !item.is_null() {
            unsafe { crate::object::Py_DecRef(item) };
        }
    }
    if let Some((value, seen)) = crossed {
        for item in seen.pointers() {
            if !item.is_null() {
                unsafe { crate::object::Py_DecRef(item) };
            }
        }
        // (As in `free_mirror`.)
        weavepy_vm::vm_singletons::queue_cext_dropped(&value);
        drop(value);
    }
    unsafe { put_by(p) };
    true
}

/// The pointers that a tuple had when the VM's was made of it, each with a
/// reference, in a buffer that goes with this.
struct Seen(*mut u8, usize);

impl Seen {
    fn pointers(&self) -> impl Iterator<Item = *mut PyObject> + '_ {
        let n = if self.0.is_null() {
            0
        } else {
            self.1 / std::mem::size_of::<*mut PyObject>()
        };
        // SAFETY: the buffer has as many.
        (0..n).map(|i| unsafe { *self.0.cast::<*mut PyObject>().add(i) })
    }
}

impl Drop for Seen {
    fn drop(&mut self) {
        // SAFETY: the prefix's buffer, taken from it.
        unsafe { mirror::free_aux(self.0, self.1, false) };
    }
}

/// Make the tuple `p`, which no one refers to, a bare one again: the VM's
/// tuple that it had, and what was seen of it. `None`, with nothing done, for
/// one that has to be freed.
unsafe fn uncross(p: *mut PyObject) -> Option<(Object, Seen)> {
    let pre = unsafe { &mut *prefix_of(p) };
    if !matches!(&pre.obj, Object::Tuple(t) if !t.is_empty())
        || pre.alloc_size != mirror::PREFIX_SIZE + BODY
        || pre.inst.is_some()
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
        || pre.scalar_pinned
        || pre.plain_pinned
        || pre.kept_by_dicts != 0
        || mirror::watch_enabled()
    {
        return None;
    }
    crate::idents::forget(&pre.obj, p);
    let value = std::mem::replace(&mut pre.obj, Object::None);
    pre.plain = None;
    let seen = Seen(
        std::mem::replace(&mut pre.aux_ptr, std::ptr::null_mut()),
        std::mem::take(&mut pre.aux_size),
    );
    Some((value, seen))
}

/// The value of the tuple `p`, whose only reference is the caller's and goes
/// with this. `None`, with nothing done, if it isn't one of these.
///
/// # Safety
/// As for [`release`].
pub(crate) unsafe fn take(p: *mut PyObject) -> Option<Object> {
    if !unsafe { is_bare(p) } {
        return None;
    }
    let n = unsafe { (*(p as *mut layout::PyVarObject)).ob_size }.max(0) as usize;
    let mut values = Vec::with_capacity(n);
    for i in 0..n {
        let item = unsafe { *items(p).add(i) };
        values.push(if item.is_null() {
            Object::None
        } else {
            unsafe { crate::object::take_object(item) }
        });
    }
    unsafe { put_by(p) };
    Some(Object::new_tuple(values))
}

/// Whether the list `p` has no list of the VM's behind it.
#[inline]
pub(crate) unsafe fn is_bare_list(p: *mut PyObject) -> bool {
    let pre = unsafe { &*prefix_of(p) };
    matches!(pre.obj, Object::None)
        && pre.inst.is_none()
        && std::ptr::eq(unsafe { (*p).ob_type }, types::PyList_Type.as_ptr())
}

/// A list of `n` references to `None`.
pub(crate) fn new_list(n: usize) -> *mut PyObject {
    let p = no_list_items();
    if n > 0 {
        unsafe {
            let slots = mirror::list_reserve(p, n);
            for i in 0..n {
                *slots.add(i) = crate::singletons::none_ptr();
            }
            (*(p as *mut layout::PyVarObject)).ob_size = n as PySsizeT;
        }
    }
    p
}

/// A list of the `n` new references that `fill` writes, which may run code.
pub(crate) fn new_list_of(n: usize, fill: impl FnOnce(*mut *mut PyObject)) -> *mut PyObject {
    let p = no_list_items();
    if n > 0 {
        unsafe {
            fill(mirror::list_reserve(p, n));
            (*(p as *mut layout::PyVarObject)).ob_size = n as PySsizeT;
        }
    }
    p
}

/// A new list with nothing in it.
fn no_list_items() -> *mut PyObject {
    let p = match SPARE_LISTS.pop() {
        Some(p) => p,
        None => mirror::alloc_bare(
            std::mem::size_of::<layout::PyListObject>(),
            types::PyList_Type.as_ptr(),
        ),
    };
    unsafe {
        (*p).ob_refcnt = 1;
        (*(p as *mut layout::PyVarObject)).ob_size = 0;
    }
    p
}

/// The VM's lists, empty, of the lists that are C's alone meanwhile. (Python
/// code may have asked for the `id` of one, and finds it again.)
static HUSKS: GilMutex<Option<FxHashMap<usize, Object>>> = GilMutex::new(None);

/// Let the list `p` be a bare one from now on.
///
/// # Safety
/// `p` must be the struct of a `list` with a list of the VM's to which
/// nothing else refers, and whose items agree with the buffer.
pub(crate) unsafe fn shed(p: *mut PyObject) {
    let pre = unsafe { prefix_of(p) };
    let items = match unsafe { &(*pre).obj } {
        Object::List(rc) => std::mem::take(&mut *rc.borrow_mut()),
        _ => return,
    };
    unsafe {
        mirror::detach_list(p);
        (*pre).list_mint = None;
        (*pre).plain = None;
        (*pre).asleep = false;
        (*pre).here = false;
        (*pre).shared = false;
        (*pre).husk = true;
        (*pre).sheds = (*pre).sheds.saturating_add(1);
        let list = std::mem::replace(&mut (*pre).obj, Object::None);
        if let Ok(mut g) = HUSKS.lock() {
            g.get_or_insert_with(FxHashMap::default)
                .insert(p as usize, list);
        }
    }
    // (The buffer has a reference to each.)
    drop(items);
}

/// The list that [`shed`] put by for `p`, if it did.
///
/// # Safety
/// `p` must have a prefix, which is intact.
#[inline]
pub(crate) unsafe fn husk_of(p: *mut PyObject) -> Option<Object> {
    if !std::mem::take(unsafe { &mut (*prefix_of(p)).husk }) {
        return None;
    }
    HUSKS.lock().ok()?.as_mut()?.remove(&(p as usize))
}

/// Release the list `p` that no one refers to any more, whose items are the
/// caller's now if `emptied`. False, with nothing done, if it isn't a bare
/// one.
unsafe fn end_list(p: *mut PyObject, emptied: bool) -> bool {
    let pre = unsafe { prefix_of(p) };
    if !unsafe { is_bare_list(p) }
        || unsafe { (*pre).destructor.is_some() || !(*pre).user_data.is_null() }
    {
        return false;
    }
    let lo = p as *mut layout::PyListObject;
    if !emptied {
        // (C may have stored into the buffer, or shortened the list, with
        // no call to us.)
        loop {
            let n = unsafe { (*(p as *mut layout::PyVarObject)).ob_size };
            if n <= 0 {
                break;
            }
            unsafe {
                (*(p as *mut layout::PyVarObject)).ob_size = n - 1;
                let item = *(*lo).ob_item.add(n as usize - 1);
                if !item.is_null() {
                    crate::object::Py_DecRef(item);
                }
            }
        }
    }
    unsafe { (*(p as *mut layout::PyVarObject)).ob_size = 0 };
    drop(unsafe { husk_of(p) });
    unsafe { (*pre).sheds = 0 };
    if SPARE_LISTS.has_room() {
        let n = unsafe { (*lo).allocated };
        if n > SLOTS_KEPT as PySsizeT || (n > 0 && SPARE_LISTS.len() >= SPARES_KEPT) {
            unsafe { mirror::drop_slots(p) };
        }
        if SPARE_LISTS.push(p) {
            return true;
        }
    }
    unsafe { mirror::free_mirror(p) };
    true
}

/// [`release`] for a list.
///
/// # Safety
/// As for [`release`].
pub(crate) unsafe fn release_list(p: *mut PyObject) -> bool {
    unsafe { end_list(p, false) }
}

/// [`release_list`] for a list that crossed to the VM, which has let go of it:
/// whatever is in it goes, and what C wrote in it makes no difference.
///
/// # Safety
/// As for [`release`].
pub(crate) unsafe fn release_crossed_list(p: *mut PyObject) -> bool {
    let pre = unsafe { &mut *prefix_of(p) };
    let alone = matches!(&pre.obj, Object::List(rc)
        if weavepy_vm::sync::Rc::strong_count(rc) == 1);
    if !alone
        || pre.row == 0
        || pre.list_synced
        || pre.scalar_pinned
        || pre.kept_by_dicts != 0
        || pre.inst.is_some()
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
        || !mirror::no_watched_lists()
        || !std::ptr::eq(unsafe { (*p).ob_type }, types::PyList_Type.as_ptr())
    {
        return false;
    }
    unsafe { mirror::unregister_list_box(p) };
    let list = std::mem::replace(&mut pre.obj, Object::None);
    pre.list_mint = None;
    pre.plain = None;
    (pre.asleep, pre.shared) = (false, false);
    unsafe { end_list(p, false) };
    // (As in `free_mirror`.)
    weavepy_vm::vm_singletons::queue_cext_dropped(&list);
    true
}

/// [`take`] for a list.
///
/// # Safety
/// As for [`release`].
pub(crate) unsafe fn take_list(p: *mut PyObject) -> Option<Object> {
    if !unsafe { is_bare_list(p) && !(*prefix_of(p)).husk } {
        return None;
    }
    let n = unsafe { (*(p as *mut layout::PyVarObject)).ob_size }.max(0) as usize;
    let slots = unsafe { (*(p as *mut layout::PyListObject)).ob_item };
    // (A list that holds itself has a reference more than the caller's.)
    let mut values = Vec::with_capacity(n);
    for i in 0..n {
        let item = unsafe { *slots.add(i) };
        values.push(if item.is_null() {
            Object::None
        } else {
            unsafe { crate::object::take_object(item) }
        });
    }
    unsafe { end_list(p, true) };
    Some(Object::new_list(values))
}
