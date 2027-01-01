//! Biased reference counting for the VM heap.
//!
//! [`Rc`] and [`Weak`] wrap [`std::sync::Arc`] and [`std::sync::Weak`]
//! with the same API, but a strong-count increment or decrement is a plain
//! load and store instead of a locked read-modify-write while nothing
//! updates a count concurrently. That's the common case: a program that
//! never starts a second thread, and one whose threads all run under the
//! GIL. A `lock xadd` pair costs about four times a plain pair on x86, and
//! the interpreter performs roughly one pair per bytecode, so atomics were
//! a leading cost of every workload, and of everything a program did once
//! it had started a thread.
//!
//! With one thread, that thread owns every count. With several, the GIL
//! orders their updates: a thread the VM starts takes the GIL before its
//! first touch of an object and keeps it through its thread-local
//! destructors, a blocking call's GIL-released bracket touches no object,
//! and a hand-off of the GIL is a synchronizing operation. Counts turn
//! atomic, under the GIL, as soon as something will touch one outside it
//! (see `gil_orders_counts` in [`crate::sync`]): free-threading, a thread
//! the VM didn't start, a watcher that reads state without the GIL (it
//! announces itself with [`crate::sync::mark_cells_shared`]), or a thread
//! whose outermost GIL scope ends while others run. The thread that flips
//! the flag holds the GIL, and every other thread acquires it before its
//! next update, so every plain update happens before the flip and every
//! later one is atomic. Code that spawns a thread which touches objects
//! before it takes the GIL makes counts atomic first (see
//! [`revoke_refcount_bias`]).
//!
//! Deallocation always goes through `Arc`'s own drop, so the payload,
//! weak references, and the allocation are released exactly as before.
//! Only the counter arithmetic changes, and only for owners other than the
//! last one.

use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Whether strong counts may be updated with plain loads and stores.
///
/// Debug builds always use atomics: the unit-test binary runs many
/// interpreters on concurrent threads with no GIL between them, and they
/// share static objects.
#[inline(always)]
pub(crate) fn refcounts_biased() -> bool {
    #[cfg(debug_assertions)]
    {
        false
    }
    #[cfg(not(debug_assertions))]
    {
        crate::sync::bias_held()
    }
}

/// Add an owner through the count `word`, with the bias held.
///
/// While the bias holds no other thread touches the count, so this is a
/// plain (non-atomic) update, one read-modify-write instruction on x86.
///
/// # Safety
///
/// `word` is the count of a live allocation, and the bias holds.
#[inline(always)]
pub(crate) unsafe fn plain_increment(word: *const AtomicUsize) {
    // SAFETY: per the caller.
    unsafe {
        let p = (*word).as_ptr();
        *p = (*p).wrapping_add(1);
    }
}

/// Release an owner through the count `word`, with the bias held, unless
/// it's the last one: `false`, with the count unchanged. A plain update, as
/// in [`plain_increment`].
///
/// # Safety
///
/// As [`plain_increment`], and the caller owns one of the references; on
/// `true` that reference is released.
#[inline(always)]
pub(crate) unsafe fn plain_release(word: *const AtomicUsize) -> bool {
    // SAFETY: per the caller.
    unsafe {
        let p = (*word).as_ptr();
        let n = (*p).wrapping_sub(1);
        *p = n;
        if n != 0 {
            return true;
        }
        // (The fence, which emits nothing, keeps the two stores apart: merged
        // into one conditional store, they'd cost the shared case five more
        // instructions than the decrement and branch it is now.)
        std::sync::atomic::compiler_fence(Ordering::Acquire);
        *p = 1;
        false
    }
}

/// Add a strong owner through the strong-count word `word` (see
/// [`crate::object::Object`]'s `Clone`).
///
/// # Safety
///
/// `word` is the strong count of a live `Arc` allocation the caller owns
/// a reference to.
#[inline(always)]
pub(crate) unsafe fn increment_word(word: *const AtomicUsize) {
    if refcounts_biased() {
        // SAFETY: per the caller.
        unsafe { plain_increment(word) };
    } else {
        // SAFETY: per the caller.
        unsafe { &*word }.fetch_add(1, Ordering::Relaxed);
    }
}

/// [`try_release_shared`] through the strong-count word `word`.
///
/// # Safety
///
/// As [`increment_word`]; on `true` the caller's reference is released.
#[inline(always)]
pub(crate) unsafe fn try_release_word(word: *const AtomicUsize) -> bool {
    // SAFETY: per the caller, and the bias holds if the first test passes.
    refcounts_biased() && unsafe { plain_release(word) }
}

/// Revoke the single-thread bias before starting a thread that may touch VM
/// objects before it acquires the GIL. The caller's later updates observe
/// the revocation in program order, and the new thread observes it through
/// the spawn.
pub fn revoke_refcount_bias() {
    crate::sync::revoke_bias_for_spawn();
}

/// The strong counter of the `Arc` allocation holding `value`.
///
/// `ArcInner` is `#[repr(C)]` with the strong count first, then the weak
/// count, then the payload at the next offset aligned for the payload. The
/// standard library relies on this layout for `Arc::from_raw`; the
/// `strong_word_matches_arc_layout` test pins it for every payload shape
/// the VM uses.
#[inline(always)]
pub(crate) fn strong_word<T: ?Sized>(value: *const T) -> *const AtomicUsize {
    let align = std::mem::align_of_val(unsafe { &*value });
    let header = 2 * std::mem::size_of::<usize>();
    let offset = (header + align - 1) & !(align - 1);
    // SAFETY: the payload lives `offset` bytes into its ArcInner, whose
    // first field is the strong count, aligned for `AtomicUsize`.
    #[allow(clippy::cast_ptr_alignment)]
    unsafe {
        value.cast::<u8>().sub(offset).cast::<AtomicUsize>()
    }
}

/// Whether the `Arc` allocation holding `value` has one strong owner and
/// no weak one (its weak count is the strong owners' own). With the bias
/// held no other thread changes either count, so two plain reads decide
/// what `Arc::get_mut` and `Arc::try_unwrap` decide with a locked
/// compare-and-swap (about twenty cycles each on x86).
///
/// # Safety
///
/// `value` is the payload of a live `Arc` allocation, and the bias holds.
#[inline(always)]
pub(crate) unsafe fn sole_owner<T: ?Sized>(value: *const T) -> bool {
    // SAFETY: per the caller; the weak count is the word after the strong
    // one (`ArcInner` is `repr(C)`).
    unsafe {
        let strong = strong_word(value);
        (*strong).load(Ordering::Relaxed) == 1 && (*strong.add(1)).load(Ordering::Relaxed) == 1
    }
}

/// The layout of the `Arc` allocation holding `value`: the two counters
/// followed by the payload's layout, padded, which is how `Arc` sizes it
/// (`arcinner_layout_for_value_layout`).
///
/// # Safety
///
/// `value` is the payload of an `Arc` allocation that hasn't been freed
/// (the payload itself may have been dropped or moved out: its layout is
/// its type's and its pointer's to tell).
#[inline(always)]
unsafe fn arc_layout<T: ?Sized>(value: *const T) -> std::alloc::Layout {
    // SAFETY: per the caller.
    let payload = std::alloc::Layout::for_value(unsafe { &*value });
    let (inner, _) = std::alloc::Layout::new::<[usize; 2]>()
        .extend(payload)
        .expect("Arc layout");
    inner.pad_to_align()
}

/// Free the `Arc` allocation holding `value`, with the layout `Arc`
/// allocated it with ([`arc_layout`]).
///
/// # Safety
///
/// As [`arc_layout`]'s, and the caller holds the allocation's last
/// reference, strong or weak: the payload is dropped, moved out or in no
/// need of a drop, and nothing uses the allocation afterwards.
#[inline(always)]
pub(crate) unsafe fn free_arc<T: ?Sized>(value: *const T) {
    // SAFETY: per the caller; the allocation starts at its strong count.
    unsafe {
        std::alloc::dealloc(
            strong_word(value).cast::<u8>().cast_mut(),
            arc_layout(value),
        );
    }
}

/// Add one strong owner of the `Arc` payload at `value`.
///
/// # Safety
///
/// `value` must point at the payload of a live `Arc` allocation.
#[inline(always)]
pub(crate) unsafe fn increment_strong<T: ?Sized>(value: *const T) {
    if refcounts_biased() {
        // SAFETY: live allocation, per the caller.
        unsafe { plain_increment(strong_word(value)) };
    } else {
        // SAFETY: as above.
        unsafe { Arc::increment_strong_count(value) };
    }
}

/// Release one strong owner of the `Arc` payload at `value` without
/// destroying it. Returns `false`, having changed nothing, when this is the
/// last owner (or the bias is off); the caller must then drop an `Arc`
/// normally.
///
/// # Safety
///
/// `value` must point at the payload of a live `Arc` allocation, and the
/// caller must own one of its strong references.
#[inline(always)]
pub(crate) unsafe fn try_release_shared<T: ?Sized>(value: *const T) -> bool {
    // SAFETY: live allocation, per the caller.
    unsafe { try_release_word(strong_word(value)) }
}

/// What [`pin`] adds to a strong count: no program makes that many owners,
/// nor gives up as many as would bring the count back down.
const PINNED: usize = 1 << 60;

/// Whether `count`, a strong one, is a [`pin`]ned allocation's.
#[inline(always)]
pub(crate) fn is_pinned(count: usize) -> bool {
    count >= PINNED
}

/// Let the allocation whose strong count `word` is live for as long as the
/// process, so that threads that run without the GIL needn't count their
/// owners of it: each such count is a write to one word that all of them
/// wait for. (CPython's free-threaded build defers the counts of the same
/// objects to its collector, and makes some immortal.) `false` once the
/// process has pinned as many as it may: a program that makes functions and
/// classes forever mustn't keep them all.
///
/// # Safety
///
/// `word` is the strong count of a live `Arc` allocation.
pub(crate) unsafe fn pin(word: *const AtomicUsize) -> bool {
    const MOST: usize = 1 << 14;
    static PINS: AtomicUsize = AtomicUsize::new(0);
    // SAFETY: per the caller.
    let count = unsafe { &*word };
    if is_pinned(count.load(Ordering::Relaxed)) {
        return true;
    }
    if PINS.fetch_add(1, Ordering::Relaxed) >= MOST {
        PINS.fetch_sub(1, Ordering::Relaxed);
        return false;
    }
    if is_pinned(count.fetch_add(PINNED, Ordering::Relaxed)) {
        // (Another thread's pin came first.)
        count.fetch_sub(PINNED, Ordering::Relaxed);
    }
    true
}

/// Release an owner through the strong count `word` with a locked update,
/// unless it's the last one: `false`, with the count unchanged. The
/// release ordering is `Arc`'s for an owner that isn't the last.
///
/// # Safety
///
/// `word` is the strong count of a live `Arc` allocation the caller owns
/// a reference to; on `true` that reference is released.
#[inline]
pub(crate) unsafe fn release_unless_last(word: *const AtomicUsize) -> bool {
    // SAFETY: per the caller.
    let count = unsafe { &*word };
    let mut n = count.load(Ordering::Relaxed);
    if is_pinned(n) {
        return true;
    }
    while n > 1 {
        match count.compare_exchange_weak(n, n - 1, Ordering::Release, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(now) => n = now,
        }
    }
    false
}

/// Free the `Arc` allocation holding `value` when this is its last owner
/// and no weak reference exists, with plain loads instead of `Arc`'s two
/// locked decrements (strong, then the implicit weak). Only for payloads
/// with no destructor, so nothing runs while the counts still read one.
/// Returns `false`, having changed nothing, when another owner or a weak
/// reference exists (or the bias is off); the caller must then drop an
/// `Arc` normally.
///
/// While the bias holds, this thread is the only one that can touch the
/// counts, and with no weak reference nobody else can reach the payload.
///
/// # Safety
///
/// `value` must point at the payload of a live `Arc` allocation, and the
/// caller must own one of its strong references, which this consumes on
/// success.
#[inline(always)]
pub(crate) unsafe fn try_free_last<T: ?Sized>(value: *const T) -> bool {
    debug_assert!(!std::mem::needs_drop::<T>());
    if !refcounts_biased() {
        return false;
    }
    // SAFETY: live allocation, per the caller; the weak count is the
    // word after the strong count (`ArcInner` is `repr(C)`).
    let (strong, weak) = unsafe {
        let strong = strong_word(value);
        (&*strong, &*strong.add(1))
    };
    if strong.load(Ordering::Relaxed) != 1 || weak.load(Ordering::Relaxed) != 1 {
        return false; // (Or an object of C's: see `ThinArc`'s drop.)
    }
    // SAFETY: the sole owner frees the allocation it owns; the payload
    // needs no drop.
    unsafe { free_arc(value) };
    true
}

/// Release the strong reference `arc` owns, as `Arc`'s own drop does, but
/// with plain loads and stores while the bias holds: the last owner drops
/// the payload in place and frees the allocation (or leaves it to the weak
/// references) without `Arc`'s two locked decrements and fences. A
/// payload's destructor still runs exactly once, with the strong count at
/// zero, as in `Arc::drop_slow`.
#[inline(always)]
pub(crate) fn drop_arc<T: ?Sized>(arc: Arc<T>) {
    let mut arc = ManuallyDrop::new(arc);
    // SAFETY: `arc` owns one strong reference, released exactly once here.
    unsafe { drop_arc_in(&mut arc) }
}

/// [`drop_arc`] of the `Arc` in `slot`, which is not used again.
///
/// # Safety
///
/// `slot` owns one strong reference and is never read or dropped again.
#[inline(always)]
unsafe fn drop_arc_in<T: ?Sized>(slot: &mut ManuallyDrop<Arc<T>>) {
    if refcounts_biased() {
        let value = Arc::as_ptr(slot);
        let strong = strong_word(value);
        // SAFETY: the allocation is live while `slot` owns a reference;
        // `plain_release` declines for the last strong owner, which this
        // then is.
        unsafe {
            if !plain_release(strong) {
                release_last(value, &*strong);
            }
        }
        return;
    }
    // SAFETY: per the caller.
    unsafe { ManuallyDrop::drop(slot) }
}

/// [`drop_arc_in`] of an [`Rc`]'s: the collector's newborn lists may hold
/// what it refers to.
///
/// # Safety
///
/// As [`drop_arc_in`].
#[inline(always)]
unsafe fn drop_owner_in<T: ?Sized + 'static>(slot: &mut ManuallyDrop<Arc<T>>) {
    // SAFETY: per the caller; the reference is released here, once.
    unsafe {
        if marked_kind::<T>() && !refcounts_biased() {
            release_shared(Arc::as_ptr(slot));
        } else {
            drop_arc_in(slot);
        }
    }
}

/// Whether `T` is a container payload whose weak count can say where the
/// collector holds it (see [`crate::gc_trace::let_go`]). Constant per
/// instantiation.
#[inline(always)]
fn marked_kind<T: ?Sized + 'static>() -> bool {
    use crate::object::{DictData, SetData};
    use crate::sync::RefCell;
    use std::any::TypeId;
    let t = TypeId::of::<T>();
    t == TypeId::of::<RefCell<Vec<crate::object::Object>>>()
        || t == TypeId::of::<RefCell<DictData>>()
        || t == TypeId::of::<RefCell<SetData>>()
}

/// Release a strong reference to the container payload at `value` with counts
/// shared, as `Arc`'s drop would, and with the last one the newborn lists'
/// hold on it.
///
/// # Safety
///
/// The caller owns the reference, and nothing uses it afterwards.
#[inline(never)]
unsafe fn release_shared<T: ?Sized>(value: *const T) {
    // SAFETY: the caller's; the weak count is the word after the strong one
    // (`ArcInner` is `repr(C)`), and the strong owners' implicit weak
    // reference, released last, keeps the allocation.
    unsafe {
        let layout = arc_layout(value);
        let strong = &*strong_word(value);
        if strong.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        ptr::drop_in_place(value.cast_mut());
        let weak = &*ptr::from_ref(strong).add(1);
        if weak.load(Ordering::Relaxed) > u32::MAX as usize {
            crate::gc_trace::let_go_shared(weak);
        }
        if weak.fetch_sub(1, Ordering::Release) == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            std::alloc::dealloc(ptr::from_ref(strong).cast::<u8>().cast_mut(), layout);
        }
    }
}

/// The last strong owner's release of the `Arc` payload at `value` (whose
/// strong count `strong` reads one), under the bias.
///
/// # Safety
///
/// The caller owns the payload's last strong reference, the bias held when
/// it read the count, and nothing uses the reference afterwards.
#[inline(never)]
unsafe fn release_last<T: ?Sized>(value: *const T, strong: &AtomicUsize) {
    // SAFETY: the weak count is the word after the strong one (`ArcInner`
    // is `repr(C)`); the payload is live until it is dropped below.
    let (weak, layout) = unsafe { (&*ptr::from_ref(strong).add(1), arc_layout(value)) };
    // As `Arc::drop_slow`: the payload drops with the strong count at zero
    // (a weak reference no longer upgrades), then the strong owners'
    // implicit weak reference goes.
    strong.store(0, Ordering::Relaxed);
    // SAFETY: the last strong owner drops the payload exactly once.
    unsafe { ptr::drop_in_place(value.cast_mut()) };
    let free = if refcounts_biased() {
        let mut w = weak.load(Ordering::Relaxed);
        if w > u32::MAX as usize {
            // The collector holds the object, and its count says where.
            // SAFETY: the bias holds, and the payload is gone.
            w = unsafe { crate::gc_trace::let_go(weak) };
        }
        weak.store(w - 1, Ordering::Relaxed);
        w == 1
    } else {
        // (The payload's release revoked the bias: back to `Arc`'s order.)
        let last = weak.fetch_sub(1, Ordering::Release) == 1;
        if last {
            std::sync::atomic::fence(Ordering::Acquire);
        }
        last
    };
    if free {
        // SAFETY: no strong or weak reference remains; the layout is the
        // one `Arc` allocated with (see `arc_layout`).
        unsafe { std::alloc::dealloc(ptr::from_ref(strong).cast::<u8>().cast_mut(), layout) };
    }
}

/// The payload of a list's allocation.
type ListCell = crate::sync::RefCell<Vec<crate::object::Object>>;

/// [`release_last`] of a list with no items left.
///
/// # Safety
///
/// As [`release_last`]'s, and the list's length is zero.
#[inline(always)]
unsafe fn free_empty_list(cell: *const ListCell) {
    // SAFETY: per the caller; the weak count is the word after the strong
    // one (`ArcInner` is `repr(C)`). The payload is a vector with no items:
    // dropping it frees its buffer and runs nothing.
    unsafe {
        let strong = &*strong_word(cell);
        let weak = &*ptr::from_ref(strong).add(1);
        strong.store(0, Ordering::Relaxed);
        ptr::drop_in_place(cell.cast_mut());
        let mut w = weak.load(Ordering::Relaxed);
        if w > u32::MAX as usize {
            w = crate::gc_trace::let_go(weak);
        }
        if w != 1 {
            weak.store(w - 1, Ordering::Relaxed);
            return;
        }
        std::alloc::dealloc(
            ptr::from_ref(strong).cast::<u8>().cast_mut(),
            arc_layout(cell),
        );
    }
}

/// Free the list `list` owns the last reference to, if that runs nothing:
/// its items are scalars, or shared, or strings and bytes that die with it.
/// `false` when an item's death might run something: the list, with that
/// item and those before it, is left to the full release (the items released
/// here are gone, last first, as the full release takes them).
///
/// # Safety
///
/// The bias holds, and on `true` the reference `list` owns is gone.
#[inline(always)]
pub(crate) unsafe fn free_plain_list(list: &Rc<ListCell>) -> bool {
    use crate::object::Object;
    let cell = Arc::as_ptr(&list.0);
    // SAFETY: the last strong owner's, with no weak owner that could reach
    // the items while this runs, which is no code of anyone's.
    unsafe {
        if (*strong_word(cell)).load(Ordering::Relaxed) != 1 {
            return false;
        }
        let Some(items) = (*cell).peek_mut() else {
            return false;
        };
        let base = items.as_mut_ptr();
        let mut n = items.len();
        while n != 0 {
            let o = base.add(n - 1);
            if let Some(word) = (*o).strong_word() {
                if !plain_release(word) {
                    if !matches!(&*o, Object::Str(_) | Object::Bytes(_)) {
                        items.set_len(n);
                        return false;
                    }
                    ptr::drop_in_place(o);
                }
            }
            n -= 1;
        }
        items.set_len(0);
        free_empty_list(cell);
    }
    true
}

/// [`release_nested`] of an `Arc`'s last owner, freed through [`drop_arc`].
pub(crate) fn release_nested_arc<T: ?Sized + 'static>(arc: Arc<T>) {
    release_nested(LastOwner(ManuallyDrop::new(arc)));
}

/// An `Arc`'s last owner on its way to [`release_nested`]'s trashcan,
/// released through [`drop_arc`].
struct LastOwner<T: ?Sized + 'static>(ManuallyDrop<Arc<T>>);

impl<T: ?Sized + 'static> Drop for LastOwner<T> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: the owner's reference, released once.
        unsafe { drop_owner_in(&mut self.0) }
    }
}

/// Convert an [`Rc`] to one of an unsized type, such as a trait object:
/// `rc_unsize!(rc => dyn Trait)`. Stable Rust only coerces its own smart
/// pointers, so the conversion passes through `Arc`.
#[macro_export]
macro_rules! rc_unsize {
    ($rc:expr => $ty:ty) => {
        $crate::sync::Rc::<$ty>::from_arc($crate::sync::Rc::into_arc($rc) as ::std::sync::Arc<$ty>)
    };
}

/// A reference-counted shared pointer with biased counting. See the module
/// documentation.
#[repr(transparent)]
pub struct Rc<T: ?Sized + 'static>(ManuallyDrop<Arc<T>>);

/// A weak reference to an [`Rc`] allocation.
#[repr(transparent)]
pub struct Weak<T: ?Sized>(ManuallyDrop<std::sync::Weak<T>>);

impl<T: 'static> Rc<T> {
    #[inline]
    pub fn new(value: T) -> Self {
        Self(ManuallyDrop::new(Arc::new(value)))
    }

    /// The payload of a sole owner (see [`sole_owner`]) moved out and its
    /// allocation freed, with the bias held: `Arc::try_unwrap` without its
    /// locked compare-and-swap and its weak handle's locked decrement.
    /// Anything else is handed back untouched.
    #[inline]
    fn take_sole(this: Self) -> Result<T, Self> {
        if !refcounts_biased() {
            return Err(this);
        }
        let p = Arc::as_ptr(&this.0);
        // SAFETY: `this` keeps the allocation alive. Its sole owner moves
        // the payload out exactly once and frees the allocation; `this` is
        // never dropped.
        unsafe {
            if !sole_owner(p) {
                // (The collector's own hold on a container that dies here
                // goes with it.)
                let strong = &*strong_word(p);
                let weak = &*ptr::from_ref(strong).add(1);
                let w = weak.load(Ordering::Relaxed);
                if strong.load(Ordering::Relaxed) != 1 || u32::try_from(w).is_ok() || w as u32 != 2
                {
                    return Err(this);
                }
                let left = crate::gc_trace::let_go(weak);
                weak.store(left, Ordering::Relaxed);
                if left != 1 {
                    return Err(this);
                }
            }
            let value = ptr::read(p);
            let _ = ManuallyDrop::new(this);
            free_arc(p);
            Ok(value)
        }
    }

    pub fn try_unwrap(this: Self) -> Result<T, Self> {
        Self::take_sole(this)
            .or_else(|this| Arc::try_unwrap(Self::into_arc(this)).map_err(Self::from_arc))
    }

    pub fn into_inner(this: Self) -> Option<T> {
        match Self::take_sole(this) {
            Ok(value) => Some(value),
            Err(this) => Arc::into_inner(Self::into_arc(this)),
        }
    }

    pub fn unwrap_or_clone(this: Self) -> T
    where
        T: Clone,
    {
        match Self::take_sole(this) {
            Ok(value) => value,
            Err(this) => Arc::unwrap_or_clone(Self::into_arc(this)),
        }
    }

    pub fn new_cyclic(data_fn: impl FnOnce(&Weak<T>) -> T) -> Self {
        Self::from_arc(Arc::new_cyclic(|weak| {
            // SAFETY: Weak is a transparent wrapper over std::sync::Weak.
            data_fn(unsafe { &*ptr::from_ref(weak).cast::<Weak<T>>() })
        }))
    }
}

impl<T: ?Sized + 'static> Rc<T> {
    #[inline]
    pub fn from_arc(arc: Arc<T>) -> Self {
        Self(ManuallyDrop::new(arc))
    }

    #[inline]
    pub fn into_arc(this: Self) -> Arc<T> {
        let this = ManuallyDrop::new(this);
        // SAFETY: moves the owned Arc out; `this` is never dropped.
        unsafe { ptr::read(&raw const *this.0) }
    }

    #[inline]
    pub fn as_arc(this: &Self) -> &Arc<T> {
        &this.0
    }

    #[inline]
    pub fn as_ptr(this: &Self) -> *const T {
        Arc::as_ptr(&this.0)
    }

    #[inline]
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        Arc::ptr_eq(&this.0, &other.0)
    }

    #[inline]
    pub fn strong_count(this: &Self) -> usize {
        Arc::strong_count(&this.0)
    }

    #[inline]
    pub fn weak_count(this: &Self) -> usize {
        Arc::weak_count(&this.0)
    }

    #[inline]
    pub fn downgrade(this: &Self) -> Weak<T> {
        if refcounts_biased() {
            // `Arc::downgrade`'s compare-and-swap loop guards against
            // another thread's `get_mut` locking the weak count, which the
            // bias rules out: the count (the word after the strong one) is
            // bumped in place, and the new owner is the one it accounts for.
            let p = Arc::as_ptr(&this.0);
            // SAFETY: `this` keeps the allocation alive; `strong_word` is
            // its `ArcInner`'s first field, the weak count its second.
            unsafe {
                let weak = &*strong_word(p).add(1);
                weak.store(weak.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
                return Weak(ManuallyDrop::new(std::sync::Weak::from_raw(p)));
            }
        }
        Weak(ManuallyDrop::new(Arc::downgrade(&this.0)))
    }

    #[inline]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        if refcounts_biased() {
            // `Arc::get_mut` locks the weak count against another thread's
            // `downgrade`, which the bias rules out.
            let p = Arc::as_ptr(&this.0);
            // SAFETY: `this` keeps the allocation alive, and a sole owner's
            // exclusive borrow is the payload's only access.
            return unsafe { sole_owner(p).then(|| &mut *p.cast_mut()) };
        }
        Arc::get_mut(&mut this.0)
    }

    #[inline]
    pub fn into_raw(this: Self) -> *const T {
        Arc::into_raw(Self::into_arc(this))
    }

    /// # Safety
    ///
    /// As [`Arc::from_raw`].
    #[inline]
    pub unsafe fn from_raw(ptr: *const T) -> Self {
        // SAFETY: forwarded to the caller.
        Self::from_arc(unsafe { Arc::from_raw(ptr) })
    }

    /// # Safety
    ///
    /// As [`Arc::increment_strong_count`].
    #[inline]
    pub unsafe fn increment_strong_count(ptr: *const T) {
        // SAFETY: forwarded to the caller.
        unsafe { increment_strong(ptr) }
    }

    /// # Safety
    ///
    /// As [`Arc::decrement_strong_count`].
    #[inline]
    pub unsafe fn decrement_strong_count(ptr: *const T) {
        // SAFETY: forwarded to the caller.
        unsafe { drop(Self::from_raw(ptr)) }
    }
}

impl<T: Clone + 'static> Rc<T> {
    #[inline]
    pub fn make_mut(this: &mut Self) -> &mut T {
        if refcounts_biased() {
            let p = Arc::as_ptr(&this.0);
            // SAFETY: as `get_mut`'s.
            unsafe {
                if sole_owner(p) {
                    return &mut *p.cast_mut();
                }
            }
        }
        Arc::make_mut(&mut this.0)
    }
}

impl<T: ?Sized + 'static> Clone for Rc<T> {
    #[inline(always)]
    fn clone(&self) -> Self {
        // SAFETY: `self` keeps the allocation alive, and the new owner
        // accounts for the added reference.
        unsafe {
            increment_strong(Arc::as_ptr(&self.0));
            Self(ManuallyDrop::new(ptr::read(&raw const *self.0)))
        }
    }
}

impl<T: ?Sized + 'static> Drop for Rc<T> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: this owner holds one strong reference, released exactly
        // once: either here, or by `drop_last`.
        unsafe {
            if try_release_shared(Arc::as_ptr(&self.0)) {
                return;
            }
            self.drop_last();
        }
    }
}

impl<T: ?Sized + 'static> Rc<T> {
    /// A clone of what threads without the GIL may all clone, which counts
    /// no owner of a [`pin`]ned allocation.
    #[inline(always)]
    pub(crate) fn clone_shared(this: &Self) -> Self {
        // SAFETY: a live allocation; a pinned one's owners are as good
        // uncounted.
        unsafe {
            if !refcounts_biased()
                && is_pinned((*strong_word(Arc::as_ptr(&this.0))).load(Ordering::Relaxed))
            {
                return Self(ManuallyDrop::new(ptr::read(&raw const *this.0)));
            }
        }
        this.clone()
    }

    /// [`Drop::drop`]'s release of what may be the last strong reference,
    /// out of line: every drop of an `Rc` (each of `Object`'s variants
    /// among them) takes only the shared release in line, so the code
    /// that drops values stays small.
    ///
    /// # Safety
    ///
    /// Called once, from `drop`, with this owner's reference unreleased.
    #[inline(never)]
    unsafe fn drop_last(&mut self) {
        // SAFETY: the caller's contract.
        unsafe {
            // Without the bias, an owner that isn't the last gives its
            // reference up with one locked update, as `Arc`'s drop would,
            // without the last owner's checks below.
            if !refcounts_biased() && release_unless_last(strong_word(Arc::as_ptr(&self.0))) {
                return;
            }
            // The last reference to an object that owes a finalizer moves
            // to the finalizer queue instead: the object stays alive, at
            // its address, until its `__del__` (or generator close) has
            // run, as CPython's `tp_finalize` before `tp_dealloc`.
            if finalizable_kind::<T>() && Arc::strong_count(&self.0) == 1 {
                // (Too deep a one waits as it is, a whole reference: what
                // it owes is asked when its turn comes.)
                if let Some(arc) = nest(ManuallyDrop::take(&mut self.0)) {
                    crate::vm_singletons::finalize_on_last_release(arc);
                    unnest();
                }
                return;
            }
            if nesting_kind::<T>() {
                // A list whose items all outlive it (scalars, and values
                // other owners hold: a list of shared strings) releases them
                // with plain decrements, not one drop call at a time, and
                // frees without the trashcan. An item this release would
                // free leaves it and the rest to the full release, the items
                // released here already gone (none of them died, so the
                // order of deaths is the full release's).
                if std::any::TypeId::of::<T>()
                    == std::any::TypeId::of::<crate::sync::RefCell<Vec<crate::object::Object>>>()
                    && Arc::strong_count(&self.0) == 1
                {
                    let cell = Arc::as_ptr(&self.0)
                        .cast::<crate::sync::RefCell<Vec<crate::object::Object>>>();
                    // The last strong reference: nothing else reads the
                    // items while this release, which runs no code, does.
                    let items = &mut *(*cell).as_ptr();
                    // (Last item first, as CPython's `list_dealloc`, up to
                    // the first that would die: the usual list has none.)
                    let biased = refcounts_biased();
                    let mut released = 0;
                    for o in items.iter().rev() {
                        match o.strong_word() {
                            None => {}
                            Some(word) if biased && plain_release(word) => {}
                            Some(word) if !biased && release_unless_last(word) => {}
                            Some(_) => break,
                        }
                        released += 1;
                    }
                    let kept = items.len() - released;
                    // (Released: those slots leave the list.)
                    items.set_len(kept);
                    if kept == 0 {
                        if biased {
                            free_empty_list(cell);
                        } else {
                            drop_owner_in(&mut self.0);
                        }
                        return;
                    }
                    // The rest go last first too: the vector's own drop
                    // releases front to back.
                    items.reverse();
                }
                release_nested(LastOwner(ManuallyDrop::new(ManuallyDrop::take(
                    &mut self.0,
                ))));
                return;
            }
            drop_owner_in(&mut self.0);
        }
    }
}

/// Whether `T` is a container payload, whose release can release more
/// containers in turn. Constant per instantiation.
#[inline(always)]
fn nesting_kind<T: ?Sized + 'static>() -> bool {
    use crate::object::{
        BoundMethod, DictData, FrozenSetObj, PyFrame, PyFunction, PyGenerator, PyIterator, SetData,
    };
    use crate::sync::RefCell;
    use std::any::TypeId;
    let t = TypeId::of::<T>();
    t == TypeId::of::<crate::types::PyInstance>()
        || t == TypeId::of::<RefCell<Vec<crate::object::Object>>>()
        || t == TypeId::of::<RefCell<DictData>>()
        || t == TypeId::of::<RefCell<SetData>>()
        || t == TypeId::of::<FrozenSetObj>()
        || t == TypeId::of::<RefCell<crate::object::Object>>()
        || t == TypeId::of::<RefCell<PyIterator>>()
        || t == TypeId::of::<PyFunction>()
        || t == TypeId::of::<BoundMethod>()
        || t == TypeId::of::<PyGenerator>()
        || t == TypeId::of::<PyFrame>()
}

/// How deep releases may nest before the trashcan takes over.
const TRASHCAN_DEPTH: u32 = 50;

/// CPython's trashcan: releasing a deeply nested structure (a 500,000-deep
/// element tree, a long linked list of instances) recurses through every
/// level's drop glue, which would overflow the native stack. Past
/// [`TRASHCAN_DEPTH`] nested releases a container's last reference is
/// parked instead, and the outermost release frees the parked ones one at
/// a time.
struct Trashcan {
    depth: std::cell::Cell<u32>,
    /// Whether [`PARKED`] may hold something.
    parked: std::cell::Cell<bool>,
}

thread_local! {
    // (Without a destructor, and apart from what is parked: every release
    // of an instance reads it.)
    static TRASHCAN: Trashcan = const {
        Trashcan {
            depth: std::cell::Cell::new(0),
            parked: std::cell::Cell::new(false),
        }
    };
    static PARKED: std::cell::RefCell<Vec<Box<dyn std::any::Any>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Release the last reference to a container (see [`Trashcan`]).
pub(crate) fn release_nested<R: 'static>(last: R) {
    if let Some(last) = enter_release(last) {
        drop(last);
        unnest();
    }
}

/// Count a release in, handing `last` back for it (the caller then calls
/// [`unnest`]), or park `last` where releases are nested too deep.
#[inline(always)]
fn enter_release<R: 'static>(last: R) -> Option<R> {
    let deep = TRASHCAN.with(|t| {
        let depth = t.depth.get();
        if depth >= TRASHCAN_DEPTH {
            return true;
        }
        t.depth.set(depth + 1);
        false
    });
    if deep {
        return park_release(last);
    }
    Some(last)
}

/// [`enter_release`] of an instance's or a generator's last reference,
/// parked as a whole [`Rc`].
#[inline(always)]
fn nest<T: ?Sized + 'static>(arc: Arc<T>) -> Option<Arc<T>> {
    enter_release(Rc(ManuallyDrop::new(arc))).map(Rc::into_arc)
}

/// Leave `last` for the outermost release to drop. At a thread's end, with
/// nowhere to leave it, it's handed back, counted in.
#[cold]
#[inline(never)]
fn park_release<R: 'static>(last: R) -> Option<R> {
    let mut last = Some(last);
    let _ = PARKED.try_with(|p| {
        if let Ok(mut parked) = p.try_borrow_mut() {
            parked.push(Box::new(last.take()));
        }
    });
    TRASHCAN.with(|t| {
        if last.is_none() {
            t.parked.set(true);
        } else {
            t.depth.set(t.depth.get() + 1);
        }
    });
    last
}

/// End a release that [`enter_release`] counted in.
#[inline(always)]
fn unnest() {
    let drain = TRASHCAN.with(|t| {
        let depth = t.depth.get() - 1;
        if depth == 0 && t.parked.get() {
            return true;
        }
        t.depth.set(depth);
        false
    });
    if drain {
        release_parked();
    }
}

/// Count in a release that the C-API layer makes itself, which
/// [`leave_release`] ends: false, with nothing to end, where releases are
/// nested too deep, and the value is to go as any other does.
#[inline]
#[must_use]
pub fn enter_shallow_release() -> bool {
    TRASHCAN
        .try_with(|t| {
            let depth = t.depth.get();
            let shallow = depth < TRASHCAN_DEPTH;
            if shallow {
                t.depth.set(depth + 1);
            }
            shallow
        })
        .unwrap_or(false)
}

/// End a release that [`enter_shallow_release`] counted in.
#[inline]
pub fn leave_release() {
    unnest();
}

/// Drop what nested releases parked, as the outermost one.
#[cold]
#[inline(never)]
fn release_parked() {
    loop {
        let next = PARKED
            .try_with(|p| p.try_borrow_mut().ok().and_then(|mut p| p.pop()))
            .ok()
            .flatten();
        match next {
            Some(next) => drop(next),
            None => break,
        }
    }
    TRASHCAN.with(|t| {
        t.parked.set(false);
        t.depth.set(0);
    });
}

/// Whether `T` is a payload whose last release may owe a finalizer (see
/// `vm_singletons::finalize_on_last_release`). Constant per instantiation.
#[inline(always)]
fn finalizable_kind<T: ?Sized + 'static>() -> bool {
    use std::any::TypeId;
    let t = TypeId::of::<T>();
    t == TypeId::of::<crate::types::PyInstance>() || t == TypeId::of::<crate::object::PyGenerator>()
}

impl<T: ?Sized + 'static> Deref for Rc<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized + 'static> AsRef<T> for Rc<T> {
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: ?Sized + 'static> Borrow<T> for Rc<T> {
    fn borrow(&self) -> &T {
        self
    }
}

impl<T: ?Sized + fmt::Debug + 'static> fmt::Debug for Rc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T: ?Sized + fmt::Display + 'static> fmt::Display for Rc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}

impl<T: ?Sized + 'static> fmt::Pointer for Rc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Pointer::fmt(&Self::as_ptr(self), f)
    }
}

impl<T: ?Sized + PartialEq + 'static> PartialEq for Rc<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: ?Sized + Eq + 'static> Eq for Rc<T> {}

impl<T: ?Sized + PartialOrd + 'static> PartialOrd for Rc<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: ?Sized + Ord + 'static> Ord for Rc<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: ?Sized + Hash + 'static> Hash for Rc<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}

impl<T: Default + 'static> Default for Rc<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: 'static> From<T> for Rc<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T: ?Sized + 'static> From<Box<T>> for Rc<T> {
    fn from(value: Box<T>) -> Self {
        Self::from_arc(Arc::from(value))
    }
}

impl<T: 'static> From<Vec<T>> for Rc<[T]> {
    fn from(value: Vec<T>) -> Self {
        Self::from_arc(Arc::from(value))
    }
}

impl From<&str> for Rc<str> {
    fn from(value: &str) -> Self {
        Self::from_arc(Arc::from(value))
    }
}

impl From<String> for Rc<str> {
    fn from(value: String) -> Self {
        Self::from_arc(Arc::from(value))
    }
}

impl<T: ?Sized + 'static> From<Arc<T>> for Rc<T> {
    fn from(value: Arc<T>) -> Self {
        Self::from_arc(value)
    }
}

impl<T: 'static> Weak<T> {
    pub const fn new() -> Self {
        Self(ManuallyDrop::new(std::sync::Weak::new()))
    }
}

impl<T: ?Sized + 'static> Weak<T> {
    #[inline]
    pub fn upgrade(&self) -> Option<Rc<T>> {
        if refcounts_biased() {
            // `Weak::upgrade`'s compare-and-swap loop guards against another
            // thread's release racing the increment, which the bias rules
            // out. (A dangling handle reads a count of zero.)
            if self.0.strong_count() == 0 {
                return None;
            }
            let p = self.0.as_ptr();
            // SAFETY: the payload is live (its strong count is not zero),
            // and the new owner accounts for the added reference.
            unsafe {
                increment_strong(p);
                return Some(Self::from_raw_rc(p));
            }
        }
        self.0.upgrade().map(Rc::from_arc)
    }

    /// The [`Rc`] owning the strong reference the caller added for `p`.
    ///
    /// # Safety
    ///
    /// As [`Rc::from_raw`].
    #[inline(always)]
    unsafe fn from_raw_rc(p: *const T) -> Rc<T> {
        // SAFETY: forwarded to the caller.
        unsafe { Rc::from_raw(p) }
    }

    pub fn strong_count(&self) -> usize {
        self.0.strong_count()
    }

    pub fn weak_count(&self) -> usize {
        self.0.weak_count()
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }

    pub fn as_ptr(&self) -> *const T {
        self.0.as_ptr()
    }
}

impl<T: ?Sized> Weak<T> {
    /// The weak count of the allocation this handle refers to, or `None`
    /// for one that refers to none (`Weak::new`).
    ///
    /// # Safety
    ///
    /// The bias holds. (The handle keeps its allocation, though not its
    /// payload, in place.)
    #[inline(always)]
    unsafe fn weak_word(&self) -> Option<&AtomicUsize> {
        let p = self.0.as_ptr();
        // (A handle with no allocation holds the address `usize::MAX`.)
        if p.cast::<()>() as usize == usize::MAX {
            return None;
        }
        // SAFETY: the allocation is live (this handle keeps it), and the
        // weak count is the word after the strong one. A dropped payload
        // still has its alignment, which is all `strong_word` reads.
        Some(unsafe { &*strong_word(p).add(1) })
    }
}

impl<T: 'static> Weak<T> {
    /// The handle that owns the weak reference the caller has on the payload
    /// at `p`.
    ///
    /// # Safety
    ///
    /// `p` is the payload of an allocation an [`Rc`] of `T` made, and one of
    /// its weak references is the caller's to give.
    #[inline(always)]
    pub(crate) unsafe fn from_raw(p: *const T) -> Self {
        // SAFETY: per the caller.
        Self(ManuallyDrop::new(unsafe { std::sync::Weak::from_raw(p) }))
    }
}

impl<T: ?Sized> Clone for Weak<T> {
    fn clone(&self) -> Self {
        if refcounts_biased() {
            // SAFETY: the bias holds; the copy is the owner the bumped
            // count accounts for.
            unsafe {
                if let Some(weak) = self.weak_word() {
                    weak.store(weak.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
                    return Self(ManuallyDrop::new(ptr::read(&raw const *self.0)));
                }
            }
        }
        Self(ManuallyDrop::new((*self.0).clone()))
    }
}

impl<T: ?Sized> Drop for Weak<T> {
    #[inline]
    fn drop(&mut self) {
        if refcounts_biased() {
            // `Weak`'s drop is a locked decrement. With the bias held a
            // handle that isn't the allocation's last reference gives its
            // count up in place. The last one (the strong owners hold a
            // weak reference between them, so the payload is gone) frees
            // the allocation.
            // SAFETY: the bias holds, and this handle's reference is
            // released exactly once, here or below.
            unsafe {
                // (No allocation, so nothing to release.)
                let Some(weak) = self.weak_word() else { return };
                let n = weak.load(Ordering::Relaxed);
                if n > 1 {
                    weak.store(n - 1, Ordering::Relaxed);
                    return;
                }
                free_arc(self.0.as_ptr());
                return;
            }
        }
        // SAFETY: the handle's one drop.
        unsafe { ManuallyDrop::drop(&mut self.0) }
    }
}

impl<T: 'static> Default for Weak<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> fmt::Debug for Weak<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(Weak)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check<T: ?Sized>(arc: &Arc<T>) {
        let before = Arc::strong_count(arc);
        // SAFETY: `arc` is live.
        let word = unsafe { &*strong_word(Arc::as_ptr(arc)) };
        assert_eq!(word.load(Ordering::Relaxed), before);
        let extra = arc.clone();
        assert_eq!(word.load(Ordering::Relaxed), before + 1);
        drop(extra);
    }

    #[test]
    fn strong_word_matches_arc_layout() {
        #[repr(align(64))]
        struct Wide(#[allow(dead_code)] u8);
        check(&Arc::new(1u8));
        check(&Arc::new(7u64));
        check(&Arc::new(Wide(3)));
        check(&Arc::new(String::from("x")));
        check::<str>(&Arc::from("text"));
        check::<[u64]>(&Arc::from(vec![1u64, 2, 3]));
        check::<dyn std::any::Any + Send + Sync>(&(Arc::new(5u32) as Arc<_>));
    }

    #[test]
    fn sole_owner_reads_both_counts() {
        let arc = Arc::new(String::from("x"));
        // SAFETY: live allocations, and nothing else touches their counts.
        unsafe {
            assert!(sole_owner(Arc::as_ptr(&arc)));
            let second = arc.clone();
            assert!(!sole_owner(Arc::as_ptr(&arc)));
            drop(second);
            let weak = Arc::downgrade(&arc);
            assert!(!sole_owner(Arc::as_ptr(&arc)));
            drop(weak);
            assert!(sole_owner(Arc::as_ptr(&arc)));
            let slice: Arc<[u64]> = Arc::from(vec![1u64, 2, 3]);
            assert!(sole_owner(Arc::as_ptr(&slice)));
        }
    }

    #[test]
    fn unique_owners_and_weak_handles_keep_arc_counts() {
        let mut rc = Rc::new(vec![1, 2, 3]);
        Rc::get_mut(&mut rc).expect("a sole owner").push(4);
        let weak = Rc::downgrade(&rc);
        assert!(Rc::get_mut(&mut rc).is_none());
        let copy = weak.clone();
        assert_eq!(Rc::weak_count(&rc), 2);
        drop(copy);
        assert_eq!(Rc::weak_count(&rc), 1);
        // (A weak handle doesn't stop the last strong owner unwrapping:
        // it just no longer upgrades.)
        let values = Rc::try_unwrap(rc).expect("the one strong owner");
        assert!(weak.upgrade().is_none());
        drop(weak);
        let rc = Rc::new(values);
        Rc::make_mut(&mut { rc.clone() }).push(5);
        assert_eq!(*rc, [1, 2, 3, 4]);
        let shared = rc.clone();
        let rc = Rc::try_unwrap(rc).expect_err("another owner remains");
        drop(shared);
        assert_eq!(Rc::try_unwrap(rc).expect("a sole owner"), [1, 2, 3, 4]);
        assert_eq!(Rc::into_inner(Rc::new(7)), Some(7));
        // A handle that outlives its payload frees the allocation; one
        // with no allocation releases nothing.
        let weak = Rc::downgrade(&Rc::new(String::from("gone")));
        assert!(weak.upgrade().is_none());
        drop(weak.clone());
        drop(weak);
        drop(Weak::<u8>::new().clone());
    }

    #[test]
    fn biased_updates_keep_arc_counts() {
        let rc = Rc::new(vec![1, 2, 3]);
        let copies: Vec<_> = (0..10).map(|_| rc.clone()).collect();
        assert_eq!(Rc::strong_count(&rc), 11);
        drop(copies);
        assert_eq!(Rc::strong_count(&rc), 1);
        let weak = Rc::downgrade(&rc);
        assert!(weak.upgrade().is_some());
        drop(rc);
        assert!(weak.upgrade().is_none());
    }
}
