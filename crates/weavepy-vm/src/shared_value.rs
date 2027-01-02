//! Shared immutable values whose slice metadata lives in their allocation.
//!
//! Reference counts and weak-reference synchronization remain with `Arc`.
//! Only strong handles omit metadata; weak handles retain their original DST
//! pointers, so they never read a payload after its last strong owner dies.
use std::alloc::Layout;
use std::borrow::Borrow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::mem::{align_of, size_of, ManuallyDrop, MaybeUninit};
use std::ops::Deref;
use std::ptr::{self, NonNull};
use std::sync::{
    atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering},
    Arc, Weak,
};

mod sealed {
    pub trait Sealed {}
}

/// A private-layout payload with immutable slice length in its first word.
///
/// # Safety
///
/// Implementations must have an initialized, immutable `usize` length at
/// offset zero. `pointer` must reconstruct exactly the original Arc pointee,
/// including slice metadata, size, alignment, and element destruction.
/// Constructors must preserve this invariant for every live strong reference,
/// and dropping the payload must leave the length in place: it still sizes
/// the allocation for the weak owners (see [`ThinWeak`]).
pub unsafe trait ThinPayload: sealed::Sealed {
    type View: ?Sized;
    /// Whether an allocation may be an object of C's too, as it is
    /// ([`ThinArc::c_object`]): it has the words of CPython's struct for the
    /// value, and no destructor.
    const C_OBJECT: bool = false;
    /// Release the last reference to a payload. A payload whose release
    /// can release more containers goes through `rc::release_nested`.
    fn release_last(last: Arc<Self>) {
        crate::rc::drop_arc(last);
    }
    fn pointer(data: *const usize, len: usize) -> *const Self;
    fn view(&self) -> &Self::View;
}

/// The words from an `Arc` allocation's start (its strong count) to the
/// payload: the two counts. Every thin payload is aligned to at most 16.
const COUNT_WORDS: usize = 2;

/// What tells the address of a type from a count of weak references in the
/// word after the strong count: C has the object from then on, and nothing
/// has a weak reference to it (see [`ThinArc::c_object`]).
const TYPED: usize = 1 << 16;

/// A single-word strong owner of a length-prefixed Arc payload. Its word
/// addresses the allocation's start, the strong count, as an `Rc`'s does:
/// every counted `Object` variant finds its count at its pointer (see
/// `Object::strong_word`).
pub struct ThinArc<T: ?Sized + ThinPayload> {
    data: NonNull<usize>,
    ownership: PhantomData<Arc<T>>,
}

// SAFETY: ownership and synchronization stay with Arc, and these are Arc's
// Send/Sync requirements. The stored pointer refers to an immutable payload.
unsafe impl<T: ?Sized + ThinPayload + Send + Sync> Send for ThinArc<T> {}
unsafe impl<T: ?Sized + ThinPayload + Send + Sync> Sync for ThinArc<T> {}

/// A single-word weak owner of a length-prefixed Arc payload. The length
/// word outlives the payload (see [`ThinPayload`]), so it rebuilds the
/// full pointer after the payload is destroyed too.
pub struct ThinWeak<T: ?Sized + ThinPayload> {
    data: NonNull<usize>,
    ownership: PhantomData<Weak<T>>,
}

// SAFETY: as for `ThinArc`, with `Weak`'s requirements, which are `Arc`'s.
unsafe impl<T: ?Sized + ThinPayload + Send + Sync> Send for ThinWeak<T> {}
unsafe impl<T: ?Sized + ThinPayload + Send + Sync> Sync for ThinWeak<T> {}

impl<T: ?Sized + ThinPayload> fmt::Debug for ThinWeak<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(Weak)")
    }
}

impl<T: ?Sized + ThinPayload> ThinArc<T> {
    pub(crate) fn from_arc(arc: Arc<T>) -> Self {
        debug_assert!(std::mem::align_of_val::<T>(&arc) <= 2 * size_of::<usize>());
        let data = Arc::into_raw(arc).cast::<usize>().cast_mut();
        Self {
            // SAFETY: Arc::into_raw returns the payload of a live allocation,
            // which follows the two counts (`ArcInner` is `repr(C)`).
            data: unsafe { NonNull::new_unchecked(data.sub(COUNT_WORDS)) },
            ownership: PhantomData,
        }
    }

    /// The payload's address, whose first word is its length.
    #[inline(always)]
    fn payload(&self) -> *mut usize {
        // SAFETY: the payload follows the counts in the live allocation.
        unsafe { self.data.as_ptr().add(COUNT_WORDS) }
    }

    #[inline]
    fn raw(&self) -> *const T {
        let data = self.payload();
        // SAFETY: this owner retains a strong reference. ThinPayload guarantees
        // an initialized, immutable length word throughout that lifetime.
        let len = unsafe { data.read() };
        T::pointer(data, len)
    }

    #[inline]
    fn arc_view(&self) -> ManuallyDrop<Arc<T>> {
        // SAFETY: borrow our accounted strong reference without dropping it.
        ManuallyDrop::new(unsafe { Arc::from_raw(self.raw()) })
    }

    #[inline]
    pub fn as_ptr(this: &Self) -> *const T::View {
        ptr::from_ref(&**this)
    }

    #[inline]
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        this.data == other.data
    }

    /// The owner's one word: equal for every owner of the same allocation
    /// (what [`Self::ptr_eq`] compares), and never reused while one exists.
    #[inline]
    pub fn word(this: &Self) -> usize {
        this.data.as_ptr() as usize
    }

    pub fn strong_count(this: &Self) -> usize {
        Arc::strong_count(&this.arc_view())
    }

    pub fn weak_count(this: &Self) -> usize {
        if this.is_typed() {
            return 0;
        }
        Arc::weak_count(&this.arc_view())
    }

    /// The count of weak references, the strong ones' own among them, or the
    /// address of the C type.
    #[inline(always)]
    fn weak_word(&self) -> &AtomicUsize {
        // SAFETY: the second word of the live allocation (`ArcInner` is
        // `repr(C)`), which is only ever read and written atomically.
        unsafe { &*self.data.as_ptr().add(1).cast::<AtomicUsize>() }
    }

    /// Whether C has seen the object (see [`Self::c_object`]).
    #[inline(always)]
    fn is_typed(&self) -> bool {
        T::C_OBJECT && self.weak_word().load(Ordering::Relaxed) >= TYPED
    }

    /// The allocation as an object of C's: its first word is the count of
    /// references, C's and the interpreter's alike, the second is `ty`, its
    /// type, from now on, and what follows is as CPython's struct has it.
    /// The reference stays the caller's.
    ///
    /// A value that something has a weak reference to can't be one.
    #[inline(always)]
    pub fn c_object(this: &Self, ty: usize) -> *mut std::ffi::c_void {
        const { assert!(T::C_OBJECT && !std::mem::needs_drop::<T>()) };
        let word = this.weak_word();
        let now = word.load(Ordering::Relaxed);
        if now != ty {
            assert!(now == 1 && ty >= TYPED, "a weak reference to a C object");
            word.store(ty, Ordering::Relaxed);
        }
        this.data.as_ptr().cast()
    }

    /// The owner of a reference to the object at `p`, C's own until now.
    ///
    /// # Safety
    ///
    /// `p` came from [`Self::c_object`] of the same payload type, and the
    /// caller gives a reference up.
    #[inline(always)]
    pub unsafe fn from_c_object(p: *mut std::ffi::c_void) -> Self {
        Self {
            // SAFETY: the caller's contract.
            data: unsafe { NonNull::new_unchecked(p.cast()) },
            ownership: PhantomData,
        }
    }

    /// Free the object at `p`, whose last reference C has given up: its
    /// count is zero.
    ///
    /// # Safety
    ///
    /// As [`Self::from_c_object`]'s, but that no reference is left.
    #[inline]
    pub unsafe fn free_c_object(p: *mut std::ffi::c_void) {
        // SAFETY: nothing but the caller has the object, so that its count is
        // the caller's to write; the one reference is dropped at once.
        unsafe {
            (*p.cast::<AtomicUsize>()).store(1, Ordering::Relaxed);
            drop(Self::from_c_object(p));
        }
    }

    pub fn downgrade(this: &Self) -> ThinWeak<T> {
        assert!(!this.is_typed(), "a weak reference to a C object");
        let weak = Weak::into_raw(Arc::downgrade(&this.arc_view()));
        ThinWeak {
            // SAFETY: a weak pointer from a live Arc is its non-null payload
            // address, the same one this owner holds.
            data: unsafe { NonNull::new_unchecked(weak.cast::<usize>().cast_mut()) },
            ownership: PhantomData,
        }
    }

    /// The payload of a handle that is its allocation's only owner.
    ///
    /// # Safety
    ///
    /// No other strong or weak owner of the allocation exists.
    #[inline]
    pub(crate) unsafe fn get_mut_unchecked(this: &mut Self) -> &mut T {
        // SAFETY: the caller's contract; this owner keeps it alive.
        unsafe { &mut *this.raw().cast_mut() }
    }

    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        if crate::rc::refcounts_biased() {
            // `Arc::get_mut` locks the weak count against another thread's
            // `downgrade`, which the bias rules out (see `rc::sole_owner`):
            // the sole owner reads the two counts ahead of the payload.
            // SAFETY: this owner keeps the allocation alive, and a sole
            // owner's exclusive borrow is the payload's only access.
            unsafe {
                let counts = this.data.as_ptr().cast::<std::sync::atomic::AtomicUsize>();
                let sole = (*counts).load(std::sync::atomic::Ordering::Relaxed) == 1
                    && ((*counts.add(1)).load(std::sync::atomic::Ordering::Relaxed) == 1
                        || this.is_typed());
                return sole.then(|| &mut *this.raw().cast_mut());
            }
        }
        if this.is_typed() {
            // (No weak reference can add an owner.)
            // SAFETY: as above.
            return unsafe {
                let count = &*this.data.as_ptr().cast::<AtomicUsize>();
                (count.load(Ordering::Acquire) == 1).then(|| &mut *this.raw().cast_mut())
            };
        }
        let mut view = this.arc_view();
        let raw = ptr::from_mut(Arc::get_mut(&mut view)?);
        // SAFETY: Arc checked uniqueness of both strong and weak ownership.
        // The borrow is tied to &mut this. The temporary view neither adds nor
        // releases a reference, and no other owner can access the payload.
        unsafe { Some(&mut *raw) }
    }
}

impl<T: ?Sized + ThinPayload> Clone for ThinArc<T> {
    #[inline(always)]
    fn clone(&self) -> Self {
        // SAFETY: this owner keeps the payload alive; the copy accounts for
        // the added strong reference.
        unsafe { crate::rc::increment_word(self.data.as_ptr().cast()) };
        Self {
            data: self.data,
            ownership: PhantomData,
        }
    }
}

impl<T: ?Sized + ThinPayload> Drop for ThinArc<T> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: release this owner's one strong reference exactly once.
        // Arc drops the payload and handles remaining weak references normally.
        unsafe {
            if crate::rc::try_release_word(self.data.as_ptr().cast()) {
                return;
            }
            // Text and byte payloads have no destructor: their last owner
            // can free them without `Arc`'s locked decrements.
            if !std::mem::needs_drop::<T>() {
                if crate::rc::try_free_last(self.raw()) {
                    return;
                }
                if T::C_OBJECT {
                    release_c_object(self);
                    return;
                }
            }
            T::release_last(Arc::from_raw(self.raw()))
        }
    }
}

/// [`ThinArc`]'s drop of what may be an object of C's, whose second word is
/// its type then, no count of `Arc`'s.
///
/// # Safety
///
/// `this` has a strong reference, which it gives up here.
#[inline(never)]
unsafe fn release_c_object<T: ?Sized + ThinPayload>(this: &ThinArc<T>) {
    // SAFETY: as `Arc`'s own drop: whoever takes the last reference sees
    // every other owner's writes, and is alone with the allocation. The
    // payload has no destructor.
    unsafe {
        let raw = this.raw();
        if this.is_typed() && crate::rc::refcounts_biased() {
            // (The last one: `Drop` would have released another.)
            crate::rc::free_arc(raw);
            return;
        }
        let count = &*this.data.as_ptr().cast::<AtomicUsize>();
        if count.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        if this.is_typed() {
            crate::rc::free_arc(raw);
        } else {
            // (The strong references' own weak one.)
            drop(Weak::from_raw(raw));
        }
    }
}

impl<T: ?Sized + ThinPayload> Deref for ThinArc<T> {
    type Target = T::View;
    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: raw reconstructs a live initialized payload, borrowed from self.
        unsafe { (&*self.raw()).view() }
    }
}

impl<T: ?Sized + ThinPayload> AsRef<T::View> for ThinArc<T> {
    fn as_ref(&self) -> &T::View {
        self
    }
}
impl<T: ?Sized + ThinPayload> fmt::Debug for ThinArc<T>
where
    T::View: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
impl<T: ?Sized + ThinPayload> PartialEq for ThinArc<T>
where
    T::View: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}
impl<T: ?Sized + ThinPayload> Eq for ThinArc<T> where T::View: Eq {}
impl<T: ?Sized + ThinPayload> PartialOrd for ThinArc<T>
where
    T::View: PartialOrd,
{
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        (**self).partial_cmp(&**other)
    }
}
impl<T: ?Sized + ThinPayload> Ord for ThinArc<T>
where
    T::View: Ord,
{
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (**self).cmp(&**other)
    }
}
impl<T: ?Sized + ThinPayload> Hash for ThinArc<T>
where
    T::View: Hash,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}
impl<T: ?Sized + ThinPayload> ThinWeak<T> {
    #[inline]
    fn weak_view(&self) -> ManuallyDrop<Weak<T>> {
        // SAFETY: this owner holds a weak reference, which keeps the
        // allocation, and so its length word, in place (see `ThinPayload`).
        let len = unsafe { self.data.as_ptr().read() };
        // SAFETY: the pointer `Weak::into_raw` gave, rebuilt with its
        // original metadata; the view neither adds nor releases a reference.
        ManuallyDrop::new(unsafe { Weak::from_raw(T::pointer(self.data.as_ptr(), len)) })
    }

    /// The payload's address, as `Object::payload_addr` reports it for a
    /// strong owner of the same allocation.
    pub fn addr(&self) -> usize {
        self.data.as_ptr() as usize
    }
    pub fn upgrade(&self) -> Option<ThinArc<T>> {
        self.weak_view().upgrade().map(ThinArc::from_arc)
    }

    /// A strong handle on the payload that owns no reference of its own.
    ///
    /// # Safety
    ///
    /// The payload must be alive, and stay so while the view is used; the
    /// view must never be dropped (it owns no reference to release).
    pub(crate) unsafe fn borrowed_arc(&self) -> ManuallyDrop<ThinArc<T>> {
        ManuallyDrop::new(ThinArc {
            // SAFETY: the counts precede the payload in the live allocation.
            data: unsafe { NonNull::new_unchecked(self.data.as_ptr().sub(COUNT_WORDS)) },
            ownership: PhantomData,
        })
    }
    pub fn strong_count(&self) -> usize {
        self.weak_view().strong_count()
    }
    pub fn weak_count(&self) -> usize {
        self.weak_view().weak_count()
    }
}
impl<T: ?Sized + ThinPayload> Clone for ThinWeak<T> {
    fn clone(&self) -> Self {
        // The copy accounts for the added weak reference.
        let _ = Weak::into_raw((*self.weak_view()).clone());
        Self {
            data: self.data,
            ownership: PhantomData,
        }
    }
}
impl<T: ?Sized + ThinPayload> Drop for ThinWeak<T> {
    fn drop(&mut self) {
        drop(ManuallyDrop::into_inner(self.weak_view()));
    }
}

/// Immutable slice payload; its length cannot be changed through safe methods.
/// Carries a memoised Python hash (`-1` until computed), the way CPython's
/// `str`/`bytes` objects cache theirs: a dict key hashes once per object,
/// not once per lookup.
#[repr(C)]
#[derive(Debug)]
pub struct SliceStorage<T> {
    len: usize,
    hash: AtomicI64,
    items: [T],
}
impl<T> sealed::Sealed for SliceStorage<T> {}
impl<T> SliceStorage<T> {
    /// Elements in the allocation past the slice's own: a zero after plain
    /// one-byte ones (`bytes`), so that C can be handed them where they are
    /// ([`SharedSlice::as_c_bytes`]), as it can a `str`'s text.
    const TAIL: usize = if size_of::<T>() == 1 && !std::mem::needs_drop::<T>() {
        1
    } else {
        0
    };
}
// SAFETY: repr(C) places the immutable usize first; the last slice carries len
// (and the tail). The constructors initialize exactly that many elements in the
// original Arc.
unsafe impl<T> ThinPayload for SliceStorage<T> {
    type View = [T];
    /// (CPython's `PyBytesObject`: a count, the type, the length, the hash,
    /// the bytes, and a zero.)
    const C_OBJECT: bool = Self::TAIL == 1;
    fn pointer(data: *const usize, len: usize) -> *const Self {
        ptr::slice_from_raw_parts(data.cast::<T>(), len + Self::TAIL) as *const Self
    }
    #[inline(always)]
    fn view(&self) -> &[T] {
        // SAFETY: the items are the slice's `len` and the tail.
        unsafe { self.items.get_unchecked(..self.len) }
    }
}

pub type SharedSlice<T> = ThinArc<SliceStorage<T>>;
pub type WeakSlice<T> = ThinWeak<SliceStorage<T>>;
impl<T> Borrow<[T]> for SharedSlice<T> {
    fn borrow(&self) -> &[T] {
        self
    }
}

impl<T> SharedSlice<T> {
    fn layout(len: usize) -> Layout {
        Layout::new::<usize>()
            .extend(Layout::new::<AtomicI64>())
            .expect("slice header exceeds layout limit")
            .0
            .extend(
                Layout::array::<T>(len + SliceStorage::<T>::TAIL)
                    .expect("slice elements exceed layout limit"),
            )
            .expect("slice header exceeds layout limit")
            .0
            .pad_to_align()
    }

    /// Write the zero after the `len` items at `dst` (see
    /// [`SliceStorage::TAIL`]).
    ///
    /// # Safety
    ///
    /// `dst` must be the items' place in an allocation of [`Self::layout`].
    #[inline(always)]
    unsafe fn end(dst: *mut T, len: usize) {
        if SliceStorage::<T>::TAIL == 1 {
            // SAFETY: (the caller's contract; one byte wide)
            unsafe { dst.add(len).cast::<u8>().write(0) };
        }
    }

    /// The memoised Python hash of the contents, computing and recording
    /// it with `compute` on first use.
    #[inline]
    pub fn hash_cached(this: &Self, compute: impl FnOnce(&[T]) -> i64) -> i64 {
        // SAFETY: as in `deref` — a live payload borrowed from `this`.
        let storage = unsafe { &*this.raw() };
        let h = storage.hash.load(Ordering::Relaxed);
        if h != -1 {
            return h;
        }
        let h = compute(ThinPayload::view(storage));
        storage.hash.store(h, Ordering::Relaxed);
        h
    }

    fn from_vec_owned(items: Vec<T>) -> Self {
        let len = items.len();
        let layout = Self::layout(len);
        macro_rules! allocate {
            ($($word:ty),*) => { $(if layout.align() == align_of::<$word>() && layout.size() % size_of::<$word>() == 0 {
                return Self::from_vec_aligned::<$word>(items, layout);
            })* };
        }
        allocate!(u8, u16, u32, usize, u64, AtomicU64, u128);
        panic!("unsupported shared slice alignment: {}", layout.align());
    }

    fn from_vec_aligned<Word>(items: Vec<T>, layout: Layout) -> Self {
        let len = items.len();
        let storage = Arc::<[Word]>::new_uninit_slice(layout.size() / size_of::<Word>());
        let data = Arc::into_raw(storage).cast::<T>().cast_mut();
        let raw = ptr::slice_from_raw_parts_mut(data, len + SliceStorage::<T>::TAIL)
            as *mut SliceStorage<T>;
        // SAFETY: the original word slice and target have identical padded
        // payload size/alignment. All fields are initialized before any Arc
        // can read them. Vec's iterator moves exactly len elements without
        // callbacks, allocation, or fallible work in this raw-ownership interval.
        unsafe {
            ptr::addr_of_mut!((*raw).len).write(len);
            ptr::addr_of_mut!((*raw).hash).write(AtomicI64::new(-1));
            let dst = ptr::addr_of_mut!((*raw).items).cast::<T>();
            if std::mem::needs_drop::<T>() {
                for (i, value) in items.into_iter().enumerate() {
                    dst.add(i).write(value);
                }
            } else {
                // (Elements with no drop glue move as one bulk copy: the
                // `Vec` then frees only its buffer.)
                let mut items = std::mem::ManuallyDrop::new(items);
                ptr::copy_nonoverlapping(items.as_ptr(), dst, len);
                items.set_len(0);
                std::mem::ManuallyDrop::drop(&mut items);
            }
            Self::end(dst, len);
            Self::from_arc(Arc::from_raw(raw))
        }
    }

    fn from_copy_slice(items: &[T]) -> Self
    where
        T: Copy,
    {
        let layout = Self::layout(items.len());
        macro_rules! allocate {
            ($($word:ty),*) => { $(if layout.align() == align_of::<$word>() && layout.size() % size_of::<$word>() == 0 {
                return Self::from_copy_aligned::<$word>(items, layout);
            })* };
        }
        allocate!(u8, u16, u32, usize, u64, AtomicU64, u128);
        panic!("unsupported shared slice alignment: {}", layout.align());
    }

    fn from_copy_aligned<Word>(items: &[T], layout: Layout) -> Self
    where
        T: Copy,
    {
        let len = items.len();
        let storage = Arc::<[Word]>::new_uninit_slice(layout.size() / size_of::<Word>());
        let data = Arc::into_raw(storage).cast::<T>().cast_mut();
        let raw = ptr::slice_from_raw_parts_mut(data, len + SliceStorage::<T>::TAIL)
            as *mut SliceStorage<T>;
        // SAFETY: equal size/alignment conversion as in from_vec_aligned. The
        // initialized Copy elements are copied once, with no temporary Vec.
        unsafe {
            ptr::addr_of_mut!((*raw).len).write(len);
            ptr::addr_of_mut!((*raw).hash).write(AtomicI64::new(-1));
            let dst = ptr::addr_of_mut!((*raw).items).cast::<T>();
            ptr::copy_nonoverlapping(items.as_ptr(), dst, len);
            Self::end(dst, len);
            Self::from_arc(Arc::from_raw(raw))
        }
    }
}
impl SharedSlice<u8> {
    /// The address of the bytes, which a zero follows: a C string where
    /// they lie, for as long as `this` (or another owner of them) lives.
    #[inline]
    pub fn as_c_bytes(this: &Self) -> *const u8 {
        // SAFETY: (the pointer covers the zero, which the slice doesn't)
        unsafe { ptr::addr_of!((*this.raw()).items) }.cast()
    }

    /// `len` bytes that C is to write: nothing is in them yet.
    #[inline]
    pub fn staged(len: usize) -> Self {
        // SAFETY: a byte is one whatever the allocator left in it, and who
        // reads it before C has written it gets what CPython would give.
        unsafe { Self::build_uninit(len, |_| {}) }
    }

    /// The first bytes of `this`, or all of them and more after those that
    /// are for C to write, `len` in all: in the same allocation, resized, if
    /// nothing else has it.
    pub fn resized(mut this: Self, len: usize) -> Self {
        let old = this.len();
        if ThinArc::get_mut(&mut this).is_none() {
            let new = Self::staged(len);
            // SAFETY: no more than either has.
            unsafe {
                ptr::copy_nonoverlapping(
                    Self::as_c_bytes(&this),
                    Self::as_c_bytes(&new).cast_mut(),
                    old.min(len),
                );
            }
            return new;
        }
        // SAFETY: the sole owner's allocation, and the payload's layouts; the
        // length and the zero are written at once, and a byte is one whatever
        // is in it.
        unsafe {
            resize_payload(&mut this.data, Self::layout(old), Self::layout(len));
            let raw = this.payload();
            raw.write(len);
            let storage = this.raw().cast_mut();
            (*storage).hash.store(-1, Ordering::Relaxed);
            Self::end(ptr::addr_of_mut!((*storage).items).cast::<u8>(), len);
        }
        this
    }
}

/// Resize the allocation at `data`, whose payload has the layout `old`, for
/// one of `new`.
///
/// # Safety
///
/// Only the caller has the allocation, which `Arc` made for such a payload;
/// the payload's length is the caller's to write next.
unsafe fn resize_payload(data: &mut NonNull<usize>, old: Layout, new: Layout) {
    // (`ArcInner` is `repr(C)`: the two counts, and the payload after them.)
    let whole = |payload: Layout| {
        Layout::new::<[usize; COUNT_WORDS]>()
            .extend(payload)
            .expect("object exceeds layout limit")
            .0
            .pad_to_align()
    };
    let (old, new) = (whole(old), whole(new));
    // SAFETY: the layout that it was allocated with.
    let moved = unsafe { std::alloc::realloc(data.as_ptr().cast(), old, new.size()) };
    *data = NonNull::new(moved.cast()).unwrap_or_else(|| std::alloc::handle_alloc_error(new));
}
impl<T: Copy> SharedSlice<T> {
    /// A slice of `len` elements that `fill` writes in place through the
    /// pointer to its first element: one allocation, no copy.
    ///
    /// # Safety
    ///
    /// `fill` must initialize all `len` elements.
    pub unsafe fn build_uninit(len: usize, fill: impl FnOnce(*mut T)) -> Self {
        let layout = Self::layout(len);
        macro_rules! allocate {
            ($($word:ty),*) => { $(if layout.align() == align_of::<$word>() && layout.size() % size_of::<$word>() == 0 {
                // SAFETY: the caller's contract.
                return unsafe { Self::fill_aligned::<$word>(len, layout, fill) };
            })* };
        }
        allocate!(u8, u16, u32, usize, u64, AtomicU64, u128);
        panic!("unsupported shared slice alignment: {}", layout.align());
    }

    /// # Safety
    ///
    /// As [`Self::build_uninit`]'s.
    unsafe fn fill_aligned<Word>(len: usize, layout: Layout, fill: impl FnOnce(*mut T)) -> Self {
        let storage = Arc::<[Word]>::new_uninit_slice(layout.size() / size_of::<Word>());
        let data = Arc::into_raw(storage).cast::<T>().cast_mut();
        let raw = ptr::slice_from_raw_parts_mut(data, len + SliceStorage::<T>::TAIL)
            as *mut SliceStorage<T>;
        // SAFETY: as in `from_copy_aligned`; `fill` initializes the
        // elements (the caller's word) before any Arc can read them.
        unsafe {
            ptr::addr_of_mut!((*raw).len).write(len);
            ptr::addr_of_mut!((*raw).hash).write(AtomicI64::new(-1));
            let dst = ptr::addr_of_mut!((*raw).items).cast::<T>();
            fill(dst);
            Self::end(dst, len);
            Self::from_arc(Arc::from_raw(raw))
        }
    }
}
impl<T> From<Vec<T>> for SharedSlice<T> {
    fn from(items: Vec<T>) -> Self {
        Self::from_vec_owned(items)
    }
}
impl<T> From<Box<[T]>> for SharedSlice<T> {
    fn from(items: Box<[T]>) -> Self {
        Self::from_vec_owned(items.into_vec())
    }
}
impl<T: Copy> From<&[T]> for SharedSlice<T> {
    fn from(items: &[T]) -> Self {
        Self::from_copy_slice(items)
    }
}
impl<T: Copy, const N: usize> From<&[T; N]> for SharedSlice<T> {
    fn from(items: &[T; N]) -> Self {
        Self::from_copy_slice(items)
    }
}

/// The code-point count of a [`StrStorage`] not yet counted.
const CHARS_UNKNOWN: usize = usize::MAX;

/// [`StrStorage::chars`] of a string not yet counted, or of one too long.
pub(crate) const NO_CHARS: u32 = u32::MAX;

/// [`StrStorage::state`] of ASCII text, as CPython's `PyASCIIObject` has it:
/// one byte a character, right after the struct.
const STATE_ASCII: u32 = 1 << 2 | 1 << 5 | 1 << 6;
/// The bit of it that says that the text is ASCII.
const ASCII_BIT: u32 = 1 << 6;

/// UTF-8 text payload: [`SliceStorage`]'s length and memoised hash, plus
/// the memoised code-point count (`CHARS_UNKNOWN` until first needed).
/// CPython's PEP 393 strings know their length in code points, and with
/// it whether they are ASCII; this word gives `len(s)`, index and slice
/// bounds, and every ASCII fast path the same O(1) answer, and lets a
/// string derived from ASCII text (a split field, a case mapping, a join
/// of ASCII parts) be born knowing it.
///
/// A NUL byte that isn't part of the text follows it, so that C can be
/// handed the text where it is ([`SharedStr::as_c_text`]).
///
/// The words of an ASCII string are those of CPython's `PyASCIIObject`: a
/// count, the type, the length, the hash, the `state`, and the text after
/// four bytes that nobody reads there, where the count of code points is. So
/// that C has the same object (see [`ThinArc::c_object`]).
#[repr(C)]
#[derive(Debug)]
pub struct StrStorage {
    len: usize,
    hash: AtomicI64,
    state: AtomicU32,
    chars: AtomicU32,
    bytes: [u8],
}
impl sealed::Sealed for StrStorage {}

impl StrStorage {
    /// [`Self::state`] and [`Self::chars`] of `len` bytes that are `chars`
    /// code points, if that is known.
    #[inline(always)]
    fn counted(len: usize, chars: usize) -> (u32, u32) {
        let state = if chars == len { STATE_ASCII } else { 0 };
        (state, u32::try_from(chars).unwrap_or(NO_CHARS))
    }

    /// The count of code points, if it is known.
    #[inline(always)]
    fn known(&self) -> usize {
        let n = self.chars.load(Ordering::Relaxed);
        if n != NO_CHARS {
            n as usize
        } else if self.state.load(Ordering::Relaxed) & ASCII_BIT != 0 {
            self.len
        } else {
            CHARS_UNKNOWN
        }
    }

    /// Remember that there are `chars` code points.
    #[inline]
    fn note_chars(&self, chars: usize) {
        let (state, chars) = Self::counted(self.len, chars);
        self.state.store(state, Ordering::Relaxed);
        self.chars.store(chars, Ordering::Relaxed);
    }
}
// SAFETY: repr(C) places the immutable usize first; the byte tail carries
// len + 1. The constructors below initialize the header and those bytes.
unsafe impl ThinPayload for StrStorage {
    type View = [u8];
    const C_OBJECT: bool = true;
    // `data` is the word-aligned header the byte view was cast from.
    #[allow(clippy::cast_ptr_alignment)]
    fn pointer(data: *const usize, len: usize) -> *const Self {
        ptr::slice_from_raw_parts(data.cast::<u8>(), len + 1) as *const Self
    }
    #[inline]
    fn view(&self) -> &[u8] {
        // SAFETY: the tail is `len` bytes of text and the NUL after it.
        unsafe { self.bytes.get_unchecked(..self.len) }
    }
}

/// The longest new string whose bytes are tested for ASCII as it is made
/// (see [`born_count`]).
const BORN_COUNT_MAX: usize = 256;

/// The code-point count a new string of `text` is born with: its length
/// where it is short and pure ASCII (a few word tests), `CHARS_UNKNOWN`
/// otherwise (counted at first need).
///
/// The first `len(s)`, `s[i]` or slice of a string that doesn't know its
/// count leaves every in-line lane for the general one, which counts it
/// (some 250 instructions for a ten-character field), and most strings a
/// program makes (a formatted line, a joined key, `str(n)`) are short
/// ASCII text looked at once or twice.
#[inline(always)]
fn born_count(text: &[u8]) -> usize {
    let len = text.len();
    let p = text.as_ptr();
    // SAFETY: every read lies within the `len` bytes of `text`.
    let ascii = unsafe {
        if len > BORN_COUNT_MAX {
            return CHARS_UNKNOWN;
        } else if len >= 16 {
            ascii_wide(p, len)
        } else if len >= 8 {
            let acc =
                p.cast::<u64>().read_unaligned() | p.add(len - 8).cast::<u64>().read_unaligned();
            acc & 0x8080_8080_8080_8080 == 0
        } else if len >= 4 {
            let acc =
                p.cast::<u32>().read_unaligned() | p.add(len - 4).cast::<u32>().read_unaligned();
            acc & 0x8080_8080 == 0
        } else if len > 0 {
            (*p | *p.add(len / 2) | *p.add(len - 1)) & 0x80 == 0
        } else {
            true
        }
    };
    if ascii {
        len
    } else {
        CHARS_UNKNOWN
    }
}

/// Whether the `len` bytes at `p` (sixteen or more) are all ASCII: their
/// vectors or-ed together, thirty-two bytes a turn and the last ones
/// again, and one test of the top bits. (The library's `is_ascii` aligns
/// first and goes a word at a time, three times the instructions for an
/// eighty-byte line.)
///
/// # Safety
///
/// `p` is valid for reads of `len` bytes, and `len >= 16`.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn ascii_wide(p: *const u8, len: usize) -> bool {
    use std::arch::x86_64::{_mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128};
    // SAFETY: the caller's contract; SSE2 is part of the target.
    unsafe {
        let load = |at: usize| _mm_loadu_si128(p.add(at).cast());
        let mut acc = load(len - 16);
        if len >= 32 {
            acc = _mm_or_si128(acc, load(len - 32));
            let mut at = 0;
            while at + 32 <= len {
                acc = _mm_or_si128(acc, _mm_or_si128(load(at), load(at + 16)));
                at += 32;
            }
        } else {
            acc = _mm_or_si128(acc, load(0));
        }
        _mm_movemask_epi8(acc) == 0
    }
}

/// As above, with NEON.
///
/// # Safety
///
/// `p` is valid for reads of `len` bytes, and `len >= 16`.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn ascii_wide(p: *const u8, len: usize) -> bool {
    use std::arch::aarch64::{vld1q_u8, vmaxvq_u8, vorrq_u8};
    // SAFETY: the caller's contract; NEON is part of the target.
    unsafe {
        let load = |at: usize| vld1q_u8(p.add(at));
        let mut acc = load(len - 16);
        if len >= 32 {
            acc = vorrq_u8(acc, load(len - 32));
            let mut at = 0;
            while at + 32 <= len {
                acc = vorrq_u8(acc, vorrq_u8(load(at), load(at + 16)));
                at += 32;
            }
        } else {
            acc = vorrq_u8(acc, load(0));
        }
        vmaxvq_u8(acc) < 0x80
    }
}

/// As above, a word at a time.
///
/// # Safety
///
/// `p` is valid for reads of `len` bytes, and `len >= 16`.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
#[inline(always)]
unsafe fn ascii_wide(p: *const u8, len: usize) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let word = |at: usize| p.add(at).cast::<u64>().read_unaligned();
        let mut acc = word(len - 16) | word(len - 8);
        let mut at = 0;
        while at + 16 <= len {
            acc |= word(at) | word(at + 8);
            at += 16;
        }
        acc & 0x8080_8080_8080_8080 == 0
    }
}

/// Copy `len` bytes from `src` to `dst`. Most strings are a few words
/// long (a split field, a dict key), and for them two overlapping word
/// moves beat a call to the platform `memcpy` through its stub.
///
/// # Safety
///
/// As [`ptr::copy_nonoverlapping`].
#[inline(always)]
unsafe fn copy_text(src: *const u8, dst: *mut u8, len: usize) {
    // SAFETY: every access below lies within the first `len` bytes of
    // both buffers (the caller's contract).
    unsafe {
        if len >= 16 {
            ptr::copy_nonoverlapping(src, dst, len);
        } else if len >= 8 {
            let head = src.cast::<u64>().read_unaligned();
            let tail = src.add(len - 8).cast::<u64>().read_unaligned();
            dst.cast::<u64>().write_unaligned(head);
            dst.add(len - 8).cast::<u64>().write_unaligned(tail);
        } else if len >= 4 {
            let head = src.cast::<u32>().read_unaligned();
            let tail = src.add(len - 4).cast::<u32>().read_unaligned();
            dst.cast::<u32>().write_unaligned(head);
            dst.add(len - 4).cast::<u32>().write_unaligned(tail);
        } else if len > 0 {
            *dst = *src;
            *dst.add(len / 2) = *src.add(len / 2);
            *dst.add(len - 1) = *src.add(len - 1);
        }
    }
}

impl StrStorage {
    /// The padded payload layout for `len` bytes of text: three header
    /// words, then the bytes and a NUL, rounded up to whole words.
    fn layout(len: usize) -> Layout {
        Layout::new::<[usize; 3]>()
            .extend(Layout::array::<u8>(len + 1).expect("string exceeds layout limit"))
            .expect("string exceeds layout limit")
            .0
            .pad_to_align()
    }

    /// A payload of `len` bytes whose contents `init` writes, given the
    /// (uninitialized) destination. One allocation, no intermediate `Vec`.
    ///
    /// # Safety
    ///
    /// `init` must initialize all `len` bytes with UTF-8 text, and
    /// `chars`, when not `CHARS_UNKNOWN`, must be its code-point count.
    // The backing allocation comes from `Arc::<[usize]>::new_uninit_slice`,
    // so it carries `usize` alignment by construction; the casts below
    // reinterpret it as the `usize`-headed DST it was sized for.
    #[allow(clippy::cast_ptr_alignment)]
    #[inline]
    unsafe fn alloc(len: usize, chars: usize, init: impl FnOnce(*mut u8)) -> ThinArc<Self> {
        let words = Self::layout(len).size() / size_of::<usize>();
        let storage = Arc::<[usize]>::new_uninit_slice(words);
        let data = Arc::into_raw(storage).cast::<u8>().cast_mut();
        let raw = ptr::slice_from_raw_parts_mut(data, len + 1) as *mut Self;
        // SAFETY: the word slice and the payload have identical padded
        // size and alignment. The header is written here and the bytes by
        // `init` (the caller's contract) before any reader can exist.
        unsafe {
            ptr::addr_of_mut!((*raw).len).write(len);
            ptr::addr_of_mut!((*raw).hash).write(AtomicI64::new(-1));
            let (state, chars) = Self::counted(len, chars);
            ptr::addr_of_mut!((*raw).state).write(AtomicU32::new(state));
            ptr::addr_of_mut!((*raw).chars).write(AtomicU32::new(chars));
            let bytes = ptr::addr_of_mut!((*raw).bytes).cast::<u8>();
            bytes.add(len).write(0);
            init(bytes);
            ThinArc::from_arc(Arc::from_raw(raw))
        }
    }
}

impl ThinArc<StrStorage> {
    #[inline]
    fn storage(&self) -> &StrStorage {
        // SAFETY: a live payload borrowed from `self`.
        unsafe { &*self.raw() }
    }

    /// Append `extra` (of `extra_chars` code points) in place when this
    /// handle is the string's only owner (no other strong or weak
    /// reference): the allocation is resized rather than copied, so
    /// repeated appends cost what `realloc` does (CPython's
    /// `PyUnicode_Append` on a lone reference). `false` leaves `this`
    /// untouched.
    #[allow(clippy::cast_ptr_alignment)]
    fn try_extend_unique(this: &mut Self, extra: &[u8], extra_chars: usize) -> bool {
        if ThinArc::get_mut(this).is_none() {
            return false;
        }
        // SAFETY: a live strong owner's length word.
        let old_len = unsafe { this.payload().read() };
        let Some(new_len) = old_len.checked_add(extra.len()) else {
            return false;
        };
        let old_chars = this.storage().known();
        let new_chars = if old_chars == CHARS_UNKNOWN {
            CHARS_UNKNOWN
        } else {
            old_chars + extra_chars
        };
        // The `Arc` allocation is its two counters followed by the payload
        // (`ArcInner` is `repr(C)`, and std sizes it from the value layout
        // exactly this way), so the payload's offset and both sizes follow.
        let counters = Layout::new::<[usize; 2]>();
        let (Ok((old_inner, offset)), Ok((new_inner, _))) = (
            counters.extend(StrStorage::layout(old_len)),
            counters.extend(StrStorage::layout(new_len)),
        ) else {
            return false;
        };
        let (old_inner, new_inner) = (old_inner.pad_to_align(), new_inner.pad_to_align());
        // SAFETY: the sole owner (checked above) moves the allocation it owns
        // through the global allocator with the layout it was allocated
        // with; the new length, hash, and count are written before any
        // reader can exist, and the handle then points at the moved
        // payload, whose eventual `Arc` drop computes the new layout from
        // the new length.
        unsafe {
            debug_assert_eq!(offset, COUNT_WORDS * size_of::<usize>());
            let base = this.data.as_ptr().cast::<u8>();
            let grown = std::alloc::realloc(base, old_inner, new_inner.size());
            if grown.is_null() {
                return false;
            }
            let data = grown.add(offset).cast::<usize>();
            let raw =
                ptr::slice_from_raw_parts_mut(data.cast::<u8>(), new_len + 1) as *mut StrStorage;
            ptr::addr_of_mut!((*raw).len).write(new_len);
            (*raw).hash.store(-1, Ordering::Relaxed);
            (*raw).note_chars(new_chars);
            let dst = ptr::addr_of_mut!((*raw).bytes).cast::<u8>();
            ptr::copy_nonoverlapping(extra.as_ptr(), dst.add(old_len), extra.len());
            dst.add(new_len).write(0);
            this.data = NonNull::new_unchecked(grown.cast::<usize>());
            // (C has none of its references, and the text may not be one
            // that C could have as it is any more.)
            this.weak_word().store(1, Ordering::Relaxed);
        }
        true
    }
}

/// Shared UTF-8 text. Its private byte owner can only be constructed from str.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub struct SharedStr(ThinArc<StrStorage>);
#[derive(Debug)]
pub struct WeakStr(ThinWeak<StrStorage>);
impl SharedStr {
    /// The text, as a `&str`.
    #[inline]
    pub fn as_str(&self) -> &str {
        self
    }
    /// The allocation's address: equal for every strong and weak owner of
    /// the same string, and never reused while one exists.
    pub fn addr(this: &Self) -> usize {
        this.0.payload() as usize
    }
    pub fn as_ptr(this: &Self) -> *const str {
        ptr::from_ref(&**this)
    }
    /// [`ThinArc::word`] of the string: its allocation isn't read.
    #[inline]
    pub fn text_word(this: &Self) -> usize {
        ThinArc::word(&this.0)
    }
    /// The text with a NUL after it, for C: valid while the string is.
    #[inline]
    pub fn as_c_text(this: &Self) -> *const std::ffi::c_char {
        // SAFETY: (the pointer covers the NUL, which `as_bytes` doesn't)
        unsafe { ptr::addr_of!((*this.0.raw()).bytes) }.cast()
    }
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        ThinArc::ptr_eq(&this.0, &other.0)
    }
    /// The memoised `hash(s)`, computed on first use the way CPython's
    /// `str` caches its hash: a dict key hashes once per object, not once
    /// per lookup.
    #[inline]
    pub fn hash_cached(this: &Self) -> i64 {
        let storage = this.0.storage();
        let h = storage.hash.load(Ordering::Relaxed);
        if h != -1 {
            return h;
        }
        let h = crate::object::py_str_hash(this);
        storage.hash.store(h, Ordering::Relaxed);
        h
    }
    /// Record `h`, which must be `py_str_hash` of this text, as its
    /// memoised `hash(s)` (a builder that hashed the text before making
    /// the string, so the first dict insert doesn't hash it again).
    #[inline]
    pub fn prime_hash(this: &Self, h: i64) {
        debug_assert_eq!(h, crate::object::py_str_hash(this));
        this.0.storage().hash.store(h, Ordering::Relaxed);
    }
    /// The memoised `hash(s)` if it has been computed.
    #[inline]
    pub fn known_hash(this: &Self) -> Option<i64> {
        let h = this.0.storage().hash.load(Ordering::Relaxed);
        (h != -1).then_some(h)
    }
    /// `len(s)` in code points, memoised in the string itself.
    #[inline]
    pub fn char_count(this: &Self) -> usize {
        let storage = this.0.storage();
        let n = storage.known();
        if n != CHARS_UNKNOWN {
            return n;
        }
        let n = this.chars().count();
        storage.note_chars(n);
        n
    }
    /// The code-point count if it is already known, without counting.
    #[inline]
    pub fn known_char_count(this: &Self) -> Option<usize> {
        let n = this.0.storage().known();
        (n != CHARS_UNKNOWN).then_some(n)
    }
    /// Whether the text is pure ASCII (one byte per code point), from the
    /// memoised count.
    #[inline]
    pub fn is_ascii(this: &Self) -> bool {
        let storage = this.0.storage();
        storage.state.load(Ordering::Relaxed) & ASCII_BIT != 0
            || (storage.chars.load(Ordering::Relaxed) == NO_CHARS
                && Self::char_count(this) == storage.len)
    }

    /// The string as an object of C's of the type `ty`, `str`'s, if it is
    /// ASCII (see [`ThinArc::c_object`]).
    #[inline(always)]
    pub fn c_object(this: &Self, ty: usize) -> Option<*mut std::ffi::c_void> {
        Self::is_ascii(this).then(|| ThinArc::c_object(&this.0, ty))
    }

    /// A string of `len` ASCII characters that C is to write: nothing is in
    /// them yet (see [`Self::settle`]).
    pub fn staged(len: usize) -> Self {
        // SAFETY: nobody reads the text before `settle` has seen it.
        let s = unsafe { StrStorage::alloc(len, len, |_| {}) };
        s.storage().chars.store(NO_CHARS, Ordering::Relaxed);
        Self(s)
    }

    /// Whether the text may be one that C has written since anyone looked at
    /// it here, `this` being ASCII by its own word.
    #[inline(always)]
    pub fn unsettled(this: &Self) -> bool {
        this.0.storage().chars.load(Ordering::Relaxed) == NO_CHARS
    }

    /// See to it that text that C wrote is what it is said to be. False if it
    /// isn't, and the string can't be used.
    pub fn settle(this: &Self) -> bool {
        let storage = this.0.storage();
        let ascii = ThinPayload::view(storage).is_ascii();
        if ascii {
            storage.note_chars(storage.len);
        }
        ascii
    }

    /// [`Self::settle`] of text that is known to be ASCII.
    #[inline(always)]
    pub fn sealed(this: &Self) {
        let storage = this.0.storage();
        debug_assert!(ThinPayload::view(storage).is_ascii());
        storage.note_chars(storage.len);
    }

    /// The first characters of `this`, an ASCII string, or all of them and
    /// more after those that are for C to write, `len` in all: in the same
    /// allocation, resized, if nothing else has it.
    pub fn resized(mut this: Self, len: usize) -> Self {
        let old = this.0.storage().len;
        if ThinArc::get_mut(&mut this.0).is_none() {
            let new = Self::staged(len);
            // SAFETY: no more than either has.
            unsafe {
                ptr::copy_nonoverlapping(
                    Self::as_c_text(&this).cast::<u8>(),
                    Self::as_c_text(&new).cast::<u8>().cast_mut(),
                    old.min(len),
                );
            }
            return new;
        }
        // SAFETY: as in `SharedSlice::resized`.
        unsafe {
            resize_payload(
                &mut this.0.data,
                StrStorage::layout(old),
                StrStorage::layout(len),
            );
            this.0.payload().write(len);
            let storage = this.0.raw().cast_mut();
            (*storage).hash.store(-1, Ordering::Relaxed);
            (*storage).note_chars(len);
            (*storage).chars.store(NO_CHARS, Ordering::Relaxed);
            ptr::addr_of_mut!((*storage).bytes)
                .cast::<u8>()
                .add(len)
                .write(0);
        }
        this
    }

    /// [`ThinArc::from_c_object`] of a string.
    ///
    /// # Safety
    ///
    /// As that one's.
    #[inline(always)]
    pub unsafe fn from_c_object(p: *mut std::ffi::c_void) -> Self {
        // SAFETY: the caller's contract.
        Self(unsafe { ThinArc::from_c_object(p) })
    }

    /// [`ThinArc::free_c_object`] of a string.
    ///
    /// # Safety
    ///
    /// As that one's.
    #[inline]
    pub unsafe fn free_c_object(p: *mut std::ffi::c_void) {
        // SAFETY: the caller's contract.
        unsafe { ThinArc::<StrStorage>::free_c_object(p) };
    }
    pub fn strong_count(this: &Self) -> usize {
        ThinArc::strong_count(&this.0)
    }
    pub fn weak_count(this: &Self) -> usize {
        ThinArc::weak_count(&this.0)
    }
    pub fn downgrade(this: &Self) -> WeakStr {
        WeakStr(ThinArc::downgrade(&this.0))
    }

    /// A copy of `text`, known to be pure ASCII (`debug_assert`ed): it is
    /// born with its code-point count.
    #[inline]
    pub fn from_ascii(text: &str) -> Self {
        debug_assert!(text.is_ascii());
        Self::with_count(text, text.len())
    }

    /// A copy of `text`, which the caller knows to hold `chars` code points.
    #[inline]
    pub fn with_count(text: &str, chars: usize) -> Self {
        debug_assert_eq!(text.chars().count(), chars);
        let len = text.len();
        // SAFETY: exactly `len` bytes of UTF-8 are copied, and `chars`
        // counts them (the caller's word, checked in debug builds).
        Self(unsafe {
            StrStorage::alloc(len, chars, |dst| {
                copy_text(text.as_ptr(), dst, len);
            })
        })
    }

    /// A string of `len` bytes that `fill` writes, in order, through a
    /// [`TextWriter`] over its final allocation: one allocation, no
    /// intermediate `String`, no zeroing. `chars` is its code-point count
    /// when the caller knows it. Panics unless `fill` writes exactly `len`
    /// bytes.
    ///
    /// # Safety
    ///
    /// The bytes `fill` writes must be valid UTF-8, of `chars` code points
    /// when `chars` is given.
    #[inline]
    pub unsafe fn build_unchecked(
        len: usize,
        chars: Option<usize>,
        fill: impl FnOnce(&mut TextWriter<'_>),
    ) -> Self {
        // SAFETY: the writer initializes every byte it accounts for, and
        // the assertion checks that it accounted for all `len`; the
        // caller vouches for the text and its count.
        let out = Self(unsafe {
            StrStorage::alloc(len, chars.unwrap_or(CHARS_UNKNOWN), |dst| {
                let mut writer = TextWriter {
                    buf: std::slice::from_raw_parts_mut(dst.cast::<MaybeUninit<u8>>(), len),
                    at: 0,
                };
                fill(&mut writer);
                assert_eq!(writer.at, len, "string builder wrote the wrong length");
            })
        });
        debug_assert!(std::str::from_utf8(out.0.as_ref()).is_ok());
        debug_assert!(chars.is_none_or(|n| n == out.chars().count()));
        // (A short ASCII result knows its count from here: see
        // `born_count`.)
        if chars.is_none() {
            let n = born_count(out.0.as_ref());
            if n != CHARS_UNKNOWN {
                out.0.storage().note_chars(n);
            }
        }
        out
    }

    /// Append `suffix` in place when this handle is the string's only
    /// owner (see `ThinArc::<StrStorage>::try_extend_unique`); `false`
    /// leaves it untouched.
    pub fn try_append(this: &mut Self, suffix: &str) -> bool {
        // (Another owner: nothing below can succeed.)
        if Self::strong_count(this) != 1 {
            return false;
        }
        // Keep a known count known: `len(s)` after `s += t` in a loop would
        // otherwise recount the whole string each time.
        let extra_chars = if this.0.storage().known() == CHARS_UNKNOWN {
            0
        } else {
            suffix.chars().count()
        };
        if ThinArc::<StrStorage>::try_extend_unique(&mut this.0, suffix.as_bytes(), extra_chars) {
            return true;
        }
        // This thread's indexing cursor (see `object::str_byte_offset`) may
        // hold the only weak reference to a string that's otherwise ours
        // alone: forget it rather than copy the whole string.
        Self::strong_count(this) == 1
            && Self::weak_count(this) == 1
            && crate::object::release_str_cursor(this)
            && ThinArc::<StrStorage>::try_extend_unique(&mut this.0, suffix.as_bytes(), extra_chars)
    }

    /// The concatenation of `parts`, in one allocation.
    pub fn concat(parts: &[&str]) -> Self {
        let len = parts.iter().map(|p| p.len()).sum();
        // SAFETY: a concatenation of `str`s is UTF-8.
        unsafe {
            Self::build_unchecked(len, None, |out| {
                for p in parts {
                    out.push(p.as_bytes());
                }
            })
        }
    }

    /// `a + b` in one allocation, born knowing its code-point count when
    /// both operands know theirs (`len(a + b)` then counts nothing).
    pub fn concat_pair(a: &Self, b: &Self) -> Self {
        let (ca, cb) = (a.0.storage().known(), b.0.storage().known());
        let chars = (ca != CHARS_UNKNOWN && cb != CHARS_UNKNOWN).then(|| ca + cb);
        // SAFETY: a concatenation of `str`s is UTF-8, of the operands'
        // code points.
        unsafe {
            Self::build_unchecked(a.len() + b.len(), chars, |out| {
                out.push(a.as_bytes());
                out.push(b.as_bytes());
            })
        }
    }

    /// `s` repeated `times` times, in one allocation.
    pub fn repeat(s: &str, times: usize) -> Self {
        let len = s.len() * times;
        // SAFETY: a repetition of a `str` is UTF-8.
        unsafe {
            Self::build_unchecked(len, None, |out| {
                if !s.is_empty() {
                    for _ in 0..times {
                        out.push(s.as_bytes());
                    }
                }
            })
        }
    }
}

/// The sequential writer [`SharedStr::build_unchecked`] hands its `fill`:
/// each write lands after the last, and the builder checks that the
/// writes covered the whole string.
#[derive(Debug)]
pub struct TextWriter<'a> {
    buf: &'a mut [MaybeUninit<u8>],
    at: usize,
}
impl TextWriter<'_> {
    /// Append `bytes`. Panics past the end of the string.
    #[inline]
    pub fn push(&mut self, bytes: &[u8]) {
        let end = self.at + bytes.len();
        assert!(end <= self.buf.len(), "string builder overflow");
        // SAFETY: `at..end` lies within the buffer (checked above), which
        // can't overlap the borrowed `bytes`.
        unsafe {
            copy_text(
                bytes.as_ptr(),
                self.buf.as_mut_ptr().add(self.at).cast(),
                bytes.len(),
            )
        };
        self.at = end;
    }

    /// Append one byte. Panics past the end of the string.
    #[inline]
    pub fn push_byte(&mut self, byte: u8) {
        self.buf[self.at] = MaybeUninit::new(byte);
        self.at += 1;
    }

    /// Append `n` bytes that `write` initializes, given exactly those
    /// bytes. Panics past the end of the string.
    ///
    /// # Safety
    ///
    /// `write` must initialize all `n` bytes it is given.
    #[inline]
    pub unsafe fn push_with(&mut self, n: usize, write: impl FnOnce(&mut [MaybeUninit<u8>])) {
        let end = self.at + n;
        write(&mut self.buf[self.at..end]);
        self.at = end;
    }
}
impl Deref for SharedStr {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        // SAFETY: only the UTF-8 constructors above create the private
        // byte owner. No mutable byte view is exposed; clones and weak
        // upgrades preserve it.
        unsafe { std::str::from_utf8_unchecked(&self.0) }
    }
}
impl SharedStr {
    /// The shared empty string, or the shared one-character string for a
    /// Latin-1 character (CPython caches the same 257): `None` for
    /// anything longer. Indexing and iterating a string then allocate
    /// nothing for these characters.
    #[inline]
    pub fn small(value: &str) -> Option<Self> {
        let code = match value.as_bytes() {
            [] => return Some(small_table()[256].clone()),
            [b] => usize::from(*b),
            // U+0080..U+00FF encode as two bytes led by 0xC2 or 0xC3.
            [lead @ (0xC2 | 0xC3), cont] => usize::from((lead & 0x1F) << 6 | (cont & 0x3F)),
            _ => return None,
        };
        Some(small_table()[code].clone())
    }
}

impl SharedStr {
    /// The text as an owned `String`, copied directly. The blanket
    /// `ToString` would run it through `Display` and `Formatter::pad`,
    /// several times the work for the same result (no width is set);
    /// as an inherent method this one is what `s.to_string()` calls.
    #[inline]
    #[allow(clippy::inherent_to_string_shadow_display)]
    pub fn to_string(&self) -> String {
        String::from(&**self)
    }
}

impl SharedStr {
    /// The shared one-character string of ASCII byte `c` (below `0x80`).
    #[inline]
    pub fn ascii_char(c: u8) -> Self {
        debug_assert!(c.is_ascii());
        small_table()[usize::from(c & 0x7f)].clone()
    }

    /// [`Self::ascii_char`] once the table is built (calling nothing).
    #[inline(always)]
    pub fn ascii_char_built(c: u8) -> Option<Self> {
        SMALL_TABLE.get().map(|t| t[usize::from(c & 0x7f)].clone())
    }
}

/// [`small_table`]'s strings, built on first use.
static SMALL_TABLE: std::sync::OnceLock<[SharedStr; 257]> = std::sync::OnceLock::new();

/// The address of the single-character strings' table (each entry one
/// word: the string's allocation), once it is built, for compiled code.
pub(crate) fn small_table_addr() -> Option<usize> {
    SMALL_TABLE.get().map(|t| t.as_ptr() as usize)
}

/// [`SharedStr::small`]'s strings: the 256 Latin-1 characters by code
/// point, then the empty string.
pub(crate) fn small_table() -> &'static [SharedStr; 257] {
    SMALL_TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let mut buf = [0; 4];
            let text: &str = if i == 256 {
                ""
            } else {
                char::from(i as u8).encode_utf8(&mut buf)
            };
            SharedStr::fresh(text)
        })
    })
}

impl SharedStr {
    /// A newly allocated string holding `value` (see [`SharedStr::small`]
    /// for the shared ones).
    #[inline]
    fn fresh(value: &str) -> Self {
        let len = value.len();
        // SAFETY: exactly `len` bytes of UTF-8 are copied; the count is
        // its length for short ASCII text, and left for first use
        // otherwise.
        Self(unsafe {
            StrStorage::alloc(len, born_count(value.as_bytes()), |dst| {
                copy_text(value.as_ptr(), dst, len);
            })
        })
    }
}

impl From<&str> for SharedStr {
    #[inline]
    fn from(value: &str) -> Self {
        if value.len() <= 2 {
            if let Some(small) = Self::small(value) {
                return small;
            }
        }
        let len = value.len();
        // SAFETY: exactly `len` bytes of UTF-8 are copied; the count is
        // its length for short ASCII text, and left for first use
        // otherwise.
        Self(unsafe {
            StrStorage::alloc(len, born_count(value.as_bytes()), |dst| {
                copy_text(value.as_ptr(), dst, len);
            })
        })
    }
}
impl From<String> for SharedStr {
    fn from(value: String) -> Self {
        Self::from(value.as_str())
    }
}
impl From<&String> for SharedStr {
    fn from(value: &String) -> Self {
        Self::from(value.as_str())
    }
}
impl From<Box<str>> for SharedStr {
    fn from(value: Box<str>) -> Self {
        Self::from(&*value)
    }
}
impl AsRef<str> for SharedStr {
    fn as_ref(&self) -> &str {
        self
    }
}
impl Borrow<str> for SharedStr {
    fn borrow(&self) -> &str {
        self
    }
}
impl Hash for SharedStr {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}
impl fmt::Debug for SharedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
impl fmt::Display for SharedStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&**self, f)
    }
}
impl WeakStr {
    /// The string's allocation address (see [`SharedStr::addr`]).
    pub fn addr(&self) -> usize {
        self.0.addr()
    }
    pub fn upgrade(&self) -> Option<SharedStr> {
        self.0.upgrade().map(SharedStr)
    }
    pub fn strong_count(&self) -> usize {
        self.0.strong_count()
    }
}
impl Clone for WeakStr {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl sealed::Sealed for crate::tuple_storage::TupleStorage {}
// SAFETY: TupleStorage places its immutable usize length first and stores an
// initialized [Object] tail. Only its constructors create these Arc payloads;
// unique mutation changes elements/hash, never slice length or metadata.
unsafe impl ThinPayload for crate::tuple_storage::TupleStorage {
    /// Most tuples die holding scalars and objects that other owners keep
    /// (`(i, x)` from `enumerate`, a call's `*args`): with the bias held
    /// those items' counts go down in place and the allocation is freed,
    /// without the nested release's trashcan and the slice's drop glue
    /// (a third of their instructions for a tuple of three). An item this
    /// tuple turns out to be the last owner of ends the walk: the items
    /// before it are blanked, and the nested release takes the rest.
    fn release_last(last: Arc<Self>) {
        if crate::rc::refcounts_biased() {
            let p = Arc::as_ptr(&last);
            // SAFETY: `last` is the tuple's one strong owner, so with no
            // weak handle either (`sole_owner`) nothing else reads its
            // items. Each item's count is given up once: in place here (the
            // last first), or
            // by the nested release below (which sees the blanked items as
            // scalars).
            unsafe {
                if crate::rc::sole_owner(p) {
                    let items: &mut [crate::object::Object] = &mut *p.cast_mut();
                    let mut done = 0;
                    for item in items.iter().rev() {
                        match item.strong_word() {
                            Some(word) if !crate::rc::plain_release(word) => break,
                            _ => done += 1,
                        }
                    }
                    if done == items.len() {
                        std::mem::forget(last);
                        crate::rc::free_arc(p);
                        return;
                    }
                    let (rest, gone) = items.split_at_mut(items.len() - done);
                    for item in gone {
                        ptr::write(item, crate::object::Object::None);
                    }
                    // (The release goes front to back; CPython's tuples let
                    // their last item go first.)
                    rest.reverse();
                }
            }
        }
        crate::rc::release_nested_arc(last);
    }
    type View = Self;
    fn pointer(data: *const usize, len: usize) -> *const Self {
        ptr::slice_from_raw_parts(data.cast::<crate::object::Object>(), len) as *const Self
    }
    fn view(&self) -> &Self {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn strings_preserve_utf8_hash_lookup_and_data_identity() {
        for text in ["", "a", "é", "x\0y", "mañana", "日本語", "🧶🙂", "e\u{301}"] {
            // The empty and one-character Latin-1 strings are shared (see
            // `SharedStr::small`); the ownership checks below need an
            // allocation of their own.
            let shared = SharedStr::small(text).is_some();
            assert_eq!(shared, text.chars().count() <= 1);
            assert_eq!(
                SharedStr::ptr_eq(&SharedStr::from(text), &SharedStr::from(text)),
                shared
            );
            let value = SharedStr::fresh(text);
            assert_eq!(&*value, text);
            assert_eq!(SharedStr::as_ptr(&value).cast::<u8>(), value.as_ptr());
            assert_eq!(
                value.chars().collect::<Vec<_>>(),
                text.chars().collect::<Vec<_>>()
            );
            let mut set = HashSet::new();
            set.insert(value.clone());
            assert!(SharedStr::ptr_eq(set.get(text).unwrap(), &value));
            assert_eq!(SharedStr::from(text.to_owned()), value);
            assert_eq!(SharedStr::from(text.to_owned().into_boxed_str()), value);
            let weak = SharedStr::downgrade(&value);
            assert_eq!(SharedStr::weak_count(&value), 1);
            drop(set);
            assert_eq!(weak.strong_count(), 1);
            assert!(SharedStr::ptr_eq(&weak.upgrade().unwrap(), &value));
            drop(value);
            assert!(weak.upgrade().is_none());
            assert_eq!(weak.strong_count(), 0);
        }
    }

    #[test]
    fn indexing_cursor_does_not_block_in_place_appends() {
        // (Ten words, so character 37 is past the short walk from either
        // end and takes the thread's cursor entry.)
        let mut text = SharedStr::from("mañana ".repeat(10).as_str());
        assert_eq!(crate::object::str_char_at(&text, 37), Some('ñ'));
        assert_eq!(SharedStr::weak_count(&text), 1);
        assert!(SharedStr::try_append(&mut text, "ñ"));
        assert_eq!(&*text, format!("{}ñ", "mañana ".repeat(10)));
        assert_eq!(crate::object::str_char_at(&text, 70), Some('ñ'));
        assert_eq!(crate::object::str_char_at(&text, 37), Some('ñ'));
        // Another strong owner still keeps the text in place.
        let other = text.clone();
        assert!(!SharedStr::try_append(&mut text, "x"));
        assert!(SharedStr::ptr_eq(&text, &other));
        drop(other);
        assert!(SharedStr::try_append(&mut text, "x"));
        assert_eq!(crate::object::str_char_at(&text, 71), Some('x'));
    }

    /// The words of a C object: its count, its type, its size, and its hash.
    fn c_words(p: *mut std::ffi::c_void) -> [usize; 4] {
        // SAFETY: the tests' own objects, whose first words these are.
        unsafe { *p.cast::<[usize; 4]>() }
    }

    #[test]
    fn strings_and_bytes_are_c_objects_where_they_are() {
        const TYPE: usize = 0x7f00_1234_5678;
        for text in ["ab", "some text", &"x".repeat(500)] {
            let s = SharedStr::fresh(text);
            let p = SharedStr::c_object(&s, TYPE).unwrap();
            assert_eq!(p, SharedStr::c_object(&s, TYPE).unwrap());
            assert_eq!(c_words(p)[..3], [1, TYPE, text.len()]);
            assert_eq!(SharedStr::weak_count(&s), 0);
            // SAFETY: a reference for the new handle, as C takes one.
            let back = unsafe {
                (*p.cast::<AtomicUsize>()).fetch_add(1, Ordering::Relaxed);
                SharedStr::from_c_object(p)
            };
            assert!(SharedStr::ptr_eq(&s, &back) && SharedStr::strong_count(&s) == 2);
            drop(s);
            assert_eq!(&*back, text);
            // The text goes on in place, and is C's again after it.
            let mut back = back;
            if SharedStr::try_append(&mut back, "\u{e9}") {
                assert_eq!(&*back, format!("{text}\u{e9}"));
                assert!(SharedStr::c_object(&back, TYPE).is_none());
            }
            let b = SharedSlice::<u8>::from(text.as_bytes());
            let q = ThinArc::c_object(&b, TYPE);
            assert_eq!(c_words(q)[..3], [1, TYPE, text.len()]);
            // SAFETY: C's last reference is this one.
            unsafe {
                std::mem::forget(b);
                (*q.cast::<AtomicUsize>()).store(0, Ordering::Relaxed);
                SharedSlice::<u8>::free_c_object(q);
            }
        }
        assert!(SharedStr::c_object(&SharedStr::fresh("\u{e9}t"), TYPE).is_none());
    }

    #[test]
    fn staged_text_is_settled_once_it_is_written() {
        for n in [2, 7, 8, 40, 700] {
            let s = SharedStr::staged(n);
            assert!(SharedStr::unsettled(&s));
            // SAFETY: the sole owner's text.
            let write = |at: usize, c: u8| unsafe {
                SharedStr::as_c_text(&s)
                    .cast::<u8>()
                    .cast_mut()
                    .add(at)
                    .write(c);
            };
            for at in 0..n {
                write(at, b'a');
            }
            assert!(SharedStr::settle(&s) && !SharedStr::unsettled(&s));
            assert_eq!(&*s, "a".repeat(n));
            for len in [0, 1, n, n + 1, 5 * n] {
                let made = SharedStr::resized(SharedStr::fresh(&s), len);
                assert!(SharedStr::unsettled(&made));
                // SAFETY: as above.
                unsafe {
                    let to = SharedStr::as_c_text(&made).cast::<u8>().cast_mut();
                    for at in n..len {
                        to.add(at).write(b'b');
                    }
                    assert_eq!(*to.add(len), 0);
                }
                let want = format!(
                    "{}{}",
                    "a".repeat(n.min(len)),
                    "b".repeat(len.saturating_sub(n))
                );
                assert!(SharedStr::settle(&made));
                assert_eq!(&*made, want);
                // Another owner keeps what it had.
                let other = made.clone();
                let more = SharedStr::resized(made, len + 1);
                assert!(!SharedStr::ptr_eq(&other, &more) && *other == *want);
                let bytes = SharedSlice::<u8>::resized(SharedSlice::from(s.as_bytes()), len);
                assert_eq!(bytes.len(), len);
                assert_eq!(bytes[..n.min(len)], s.as_bytes()[..n.min(len)]);
            }
            write(n - 1, 0xe9);
            assert!(!SharedStr::settle(&s));
            write(n - 1, b'a');
        }
    }

    #[test]
    fn copy_slices_preserve_empty_boundaries_alignment_and_identity() {
        for n in [0, 1, 2, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 257] {
            let input: Vec<u32> = (0..n).map(|i| 0xd800 + i).collect();
            let copy = SharedSlice::from(input.as_slice());
            let moved = SharedSlice::from(input.clone());
            let boxed = SharedSlice::from(input.clone().into_boxed_slice());
            assert_eq!(&*copy, input.as_slice());
            assert_eq!(copy, moved);
            assert_eq!(copy, boxed);
            assert_eq!(ThinArc::as_ptr(&copy).cast::<u32>(), copy.as_ptr());
            let clone = copy.clone();
            assert!(ThinArc::ptr_eq(&copy, &clone));
            assert!(!ThinArc::ptr_eq(&copy, &moved));
            assert_eq!(ThinArc::strong_count(&copy), 2);
        }
        assert_eq!(&*SharedSlice::from(&[1_u128, u128::MAX]), &[1, u128::MAX]);
        assert_eq!(SharedSlice::from(vec![(); 5]).len(), 5);
        assert_eq!(SharedSlice::from(&[(); 7]).len(), 7);
    }

    #[test]
    fn element_destructors_wait_for_last_strong_but_not_weak_owner() {
        struct Item(Arc<AtomicUsize>);
        impl Drop for Item {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        for n in [0, 1, 2, 15, 33, 64] {
            let drops = Arc::new(AtomicUsize::new(0));
            let value = SharedSlice::from((0..n).map(|_| Item(drops.clone())).collect::<Vec<_>>());
            let clone = value.clone();
            let weak = ThinArc::downgrade(&value);
            let second_weak = weak.clone();
            assert_eq!(weak.weak_count(), 2);
            drop(value);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(weak.upgrade().unwrap().len(), n);
            drop(clone);
            assert_eq!(drops.load(Ordering::SeqCst), n);
            assert!(weak.upgrade().is_none());
            assert!(second_weak.upgrade().is_none());
            drop(weak);
            drop(second_weak);
            assert_eq!(drops.load(Ordering::SeqCst), n);
        }
    }

    #[test]
    fn new_strings_are_born_counted_only_when_ascii() {
        for len in 0..=300usize {
            let ascii = vec![b'a'; len];
            let want = if len <= BORN_COUNT_MAX {
                len
            } else {
                CHARS_UNKNOWN
            };
            assert_eq!(born_count(&ascii), want, "{len}");
            // One byte with its top bit set, at each place in turn.
            for at in 0..len {
                let mut bytes = ascii.clone();
                bytes[at] = 0xC3;
                assert_eq!(born_count(&bytes), CHARS_UNKNOWN, "{len} {at}");
            }
        }
    }

    #[test]
    fn strings_memoise_code_point_counts_through_appends() {
        for text in [
            "",
            "a",
            "plain ascii",
            "mañana",
            "日本語",
            "🧶🙂",
            "e\u{301}",
        ] {
            // A fresh allocation: a shared small string (see
            // `SharedStr::small`) has other owners, and its count may
            // already be known. (A short ASCII one is born with its
            // count: its bytes are its code points.)
            let value = SharedStr::fresh(text);
            assert_eq!(
                SharedStr::known_char_count(&value),
                text.is_ascii().then_some(text.len())
            );
            assert_eq!(SharedStr::char_count(&value), text.chars().count());
            assert_eq!(
                SharedStr::known_char_count(&value),
                Some(text.chars().count())
            );
            assert_eq!(SharedStr::is_ascii(&value), text.is_ascii());
            let mut grown = value.clone();
            drop(value);
            assert!(SharedStr::try_append(&mut grown, "ñx"));
            let expected = format!("{text}ñx");
            assert_eq!(&*grown, expected);
            assert_eq!(
                SharedStr::known_char_count(&grown),
                Some(expected.chars().count())
            );
            assert_eq!(
                SharedStr::hash_cached(&grown),
                crate::object::py_str_hash(&expected)
            );
        }
        // The shared small strings never grow in place.
        let mut small = SharedStr::from("a");
        assert!(!SharedStr::try_append(&mut small, "b"));
        assert_eq!(&*SharedStr::from("a"), "a");
        let ascii = SharedStr::from_ascii("abc");
        assert_eq!(SharedStr::known_char_count(&ascii), Some(3));
        // SAFETY: ASCII parts and their count.
        let built = unsafe {
            SharedStr::build_unchecked(7, Some(7), |out| {
                out.push(b"ab");
                out.push_byte(b'-');
                out.push(b"cdef");
            })
        };
        assert_eq!(&*built, "ab-cdef");
        assert_eq!(SharedStr::concat(&["x", "ñ", ""]).chars().count(), 2);
        assert_eq!(&*SharedStr::repeat("ab", 3), "ababab");
        assert_eq!(&*SharedStr::repeat("", 3), "");
    }

    #[test]
    fn unique_access_rejects_strong_and_weak_aliases() {
        let mut value = SharedSlice::from(&[11_u8, 22, 33]);
        let clone = value.clone();
        assert!(ThinArc::get_mut(&mut value).is_none());
        drop(clone);
        let weak = ThinArc::downgrade(&value);
        assert!(ThinArc::get_mut(&mut value).is_none());
        drop(weak);
        assert_eq!(ThinArc::get_mut(&mut value).unwrap().view(), &[11, 22, 33]);
    }

    #[test]
    fn weak_upgrades_and_shared_text_survive_thread_handoffs() {
        let value = SharedStr::from("shared 🧶 text");
        let weak = SharedStr::downgrade(&value);
        // As the VM does before starting a thread: counts go atomic.
        crate::sync::revoke_bias_for_spawn();
        std::thread::scope(|scope| {
            for _ in 0..2 {
                let weak = weak.clone();
                scope.spawn(move || {
                    for _ in 0..20 {
                        let local = weak.upgrade().unwrap();
                        assert_eq!(&*local, "shared 🧶 text");
                        assert_eq!(local.chars().count(), 13);
                    }
                });
            }
        });
        drop(value);
        assert!(weak.upgrade().is_none());
    }
}
