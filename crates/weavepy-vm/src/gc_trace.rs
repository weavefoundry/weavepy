//! Tracing cycle collector — RFC 0024.
//!
//! `Rc<…>` doesn't collect cycles; without help, programs that
//! build self-referential structures (`n.self = n`) leak forever.
//! CPython solved this with a generational tracing collector
//! sitting on top of refcounting; we follow the same design.
//!
//! The collector is **process-global** (see [`with_state`]): after
//! RFC 0025 the heap is `Arc`-rooted and `Object` is `Send + Sync`,
//! so objects — and the cycles they form — routinely span OS threads.
//! A single shared `GcState` is the only design that can break a
//! cross-thread cycle, and it mirrors CPython's one-collector-per-
//! interpreter model.
//!
//! The model:
//!
//! - Three **generations** (0/1/2). Most allocations land in 0;
//!   survivors of one collection promote up.
//! - **Tri-color marking** (white/grey/black). White = not yet
//!   visited. Grey = visited, children pending. Black = visited,
//!   children traced.
//! - The **`Traverse` trait** is the per-type "walk my child
//!   refs" callback. Containers implement it (list, dict, set,
//!   tuple, instance, frame, generator, coroutine, type,
//!   bound-method, function); leaf types like `int`/`float`/
//!   `str` skip it.
//! - Allocation is *opt-in*. Containers call
//!   [`GcState::track`] to add themselves; leaf types don't.
//!   A type's flags decide whether tracking is needed at
//!   construction time.
//! - The **eval breaker** triggers a collection when the
//!   generation-0 counter exceeds the threshold (default 2000, as in CPython 3.14).
//!   Collections also happen on explicit `gc.collect()`.
//!
//! Today's implementation is *non-incremental*: a full
//! mark-sweep over the targeted generation runs to completion
//! before the eval loop resumes. Real-world heaps in our test
//! corpus are small enough (low thousands of tracked objects)
//! that the pause is sub-millisecond. Incremental marking is
//! deferred to a future RFC.
//!
//! ## Cycle detection without `Drop`-driven collection
//!
//! Because `Rc<…>` keeps cycles alive, we can't rely on
//! `Drop` to discover them. Instead we use the standard CPython
//! trick:
//!
//! 1. For each tracked object, compute a **gc_refs** counter
//!    initialised from the object's outer (Python-visible)
//!    strong refcount. (We approximate via `Rc::strong_count`,
//!    which is conservative — every Rust-side stash counts —
//!    so the false-positive rate is "we keep more than CPython
//!    would.")
//! 2. Walk every tracked object's `Traverse` impl. For each
//!    child reference *that points to another tracked object
//!    in the same generation*, decrement that child's
//!    `gc_refs`.
//! 3. After the walk, any tracked object with `gc_refs > 0` is
//!    reachable from outside the tracked set; mark it black
//!    and propagate.
//! 4. The remaining white objects form a cycle. They are moved
//!    to the unreachable list, finalisers run (PEP 442), and
//!    the cycle is broken by clearing each container.
//!
//! The mechanism intentionally trades precision for simplicity:
//! it's correct (never collects a still-reachable object) but
//! occasionally too conservative (a transient Rust borrow shows
//! up as `gc_refs > 0`, so the cycle survives one more
//! generation than it strictly has to).

mod nursery;

use crate::fasthash::ObjectIdHasher;
use crate::shared_value::ThinArc;

use crate::sync::RefCell;
use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};

use crate::object::Object;
use crate::weak_object::WeakObject;
use crate::weakref_registry::{id_of, ObjectId};

/// A set of object ids (addresses), hashed with the address mixer.
type IdSet = std::collections::HashSet<ObjectId, BuildHasherDefault<ObjectIdHasher>>;

/// The standard CPython generation count (3) and default
/// thresholds (CPython 3.14's): gen 0 collects when 2000 net tracked allocations
/// have happened; gen 1 every 10 gen 0 collections; gen 2
/// every 10 gen 1 collections.
pub const N_GENERATIONS: usize = 3;
// Color and generation are bounded states; reference counts remain full-width.
const _: () = assert!(N_GENERATIONS > 0 && N_GENERATIONS <= u8::MAX as usize + 1);
pub const DEFAULT_THRESHOLDS: [usize; N_GENERATIONS] = [2000, 10, 10];

/// Upper bound on the number of mark-sweep passes a single
/// [`GcState::collect`] runs to reach a fixpoint. Convergence is normally 2–3
/// passes (one to clear the bulk, one or two to drop subgraphs a transient
/// reference pinned); the cap only guards against pathological churn. Also
/// bounds the collect→finalize→collect retry loop the interpreter runs to
/// settle `__del__` chains within a single `gc.collect()`.
pub const MAX_COLLECT_PASSES: usize = 16;

/// `gc.DEBUG_SAVEALL`: instead of freeing unreachable objects, append them to
/// `gc.garbage` so a debugging session can inspect what would have been
/// collected. Mirrors CPython's `gc.set_debug(gc.DEBUG_SAVEALL)`.
pub(crate) const DEBUG_SAVEALL: i64 = 0x20;

/// Walk all child references reachable through `obj`. Used by
/// the GC's mark phase. Container types should implement this;
/// leaf types do nothing.
pub trait Traverse {
    /// Call `visit(child)` once for every directly-owned
    /// `Object` reference. The callback may inspect or even
    /// recurse into children; the GC does its own bookkeeping.
    fn traverse(&self, visit: &mut dyn FnMut(&Object));
}

/// Optional finaliser hook. Containers that want PEP 442
/// resurrection-aware finalisation implement this.
pub trait Finalize {
    fn finalize(&self);
}

/// No registry slot: the [`GcSlot`] of an object the collector doesn't
/// hold, and the end of the free list.
pub const NO_SLOT: u32 = u32::MAX;

/// A [`GcSlot`] holding this bit (and not [`NO_SLOT`]) holds the object's
/// position in its young set (see [`YoungSet`]) rather than a registry slot.
const YOUNG_BIT: u32 = 1 << 31;

/// Where the collector holds an object of a kind that records its own place
/// (see [`Registry`]): a registry slot, its position in its young set, or
/// [`NO_SLOT`] while it holds it nowhere. A copy of the object is another
/// object, so a clone starts out held nowhere.
#[derive(Debug)]
pub struct GcSlot(crate::sync::Cell<u32>);

impl GcSlot {
    pub fn new() -> Self {
        Self(crate::sync::Cell::new(NO_SLOT))
    }

    #[inline]
    pub fn get(&self) -> u32 {
        self.0.get()
    }

    #[inline]
    fn set(&self, slot: u32) {
        self.0.set(slot);
    }

    /// Say that the object is held at `slot`, unless it is held somewhere:
    /// whether it was nowhere.
    #[inline]
    fn claim(&self, slot: u32) -> bool {
        self.0.replace_if(NO_SLOT, slot)
    }

    /// Whether the object has a registry entry.
    #[inline]
    pub fn is_registered(&self) -> bool {
        self.get() < YOUNG_BIT
    }

    /// Whether the object is in its young set.
    #[inline]
    pub fn is_young(&self) -> bool {
        let s = self.get();
        s >= YOUNG_BIT && s != NO_SLOT
    }
}

impl Default for GcSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for GcSlot {
    fn clone(&self) -> Self {
        Self::new()
    }
}

/// [`Entry::gen`] of an entry `gc.freeze()` holds (it sits in the frozen
/// list).
const GEN_FROZEN: u8 = 0xfe;
/// [`Entry::gen`] of a free slot.
const GEN_FREE: u8 = 0xff;

/// [`Entry::flags`]: the object's `__del__` has run to completion
/// (CPython guarantees a finalizer runs at most once).
const F_FINALIZED: u8 = 1;
/// The object's `__del__` was queued by a collection and hasn't run yet.
/// While set, the object is excluded from the `collected` count: its
/// finalizer (drained after `gc.collect()` returns) may resurrect it, and
/// CPython only counts objects that are actually reclaimed.
const F_QUEUED: u8 = 2;
/// The object is a candidate of the collection in progress, which found
/// garbage and is about to release it. (Until then a candidate is any member
/// of the collected generations: see [`Nodes::holds`].)
const F_CAND: u8 = 4;
/// The collection in progress found the candidate reachable from outside
/// the candidates (its marking color is grey or black).
const F_REACHED: u8 = 8;
/// The collection in progress leaves the object, garbage, to the finalizers
/// it queued: it stays young, for the collection that follows them (see
/// [`GcState::after_finalizers`]).
const F_AGAIN: u8 = 16;

/// The collector's mark on an object's header: the top half of its weak
/// count, which no count of handles reaches. `0` is no mark; otherwise the
/// rest names what the collector holds the object as, plus one:
///
/// - its registry slot, for the kinds with no [`GcSlot`] of their own
///   (lists, dicts, sets, cells, ...), from its registration until its entry
///   goes. The entry's weak handle is one of the count's all that time, so
///   the count isn't 1 to anyone who asks whether the object is weakly
///   referenced, marked or not;
/// - from [`NEWBORN`] on, its place among the newborn containers (see
///   [`Newborn`]), which hold a weak handle on it too;
/// - a temporary's position, tagged [`TEMP_BIT`], while a collection's mark
///   walk runs (the collection holds a reference to it, and no code runs).
///
/// It costs an object no memory, and finding a child's registry entry in the
/// mark walk is a load, as it is for CPython, whose objects carry a header
/// for the collector.
mod mark {
    use std::sync::atomic::{AtomicUsize, Ordering};

    const SHIFT: u32 = 32;
    const _: () = assert!(usize::BITS == 64);

    /// What the object whose weak count is `word` is marked as, if it is.
    ///
    /// # Safety
    ///
    /// `word` is the weak count of an allocation that exists.
    #[inline(always)]
    pub(super) unsafe fn get(word: *const AtomicUsize) -> Option<u32> {
        // SAFETY: per the caller.
        let m = unsafe { &*word }.load(Ordering::Relaxed) >> SHIFT;
        (m as u32).checked_sub(1)
    }

    /// Mark the unmarked object as `v` (below `2 * TEMP_BIT`, so the count
    /// stays below `isize::MAX`, which `Arc` checks for).
    ///
    /// # Safety
    ///
    /// As [`get`], and a weak handle or a strong one keeps the object until
    /// [`clear`].
    #[inline(always)]
    pub(super) unsafe fn set(word: *const AtomicUsize, v: u32) {
        debug_assert!(v < 2 * super::TEMP_BIT);
        // SAFETY: per the caller.
        unsafe {
            debug_assert_eq!(get(word), None);
            add(word, (v as usize + 1) << SHIFT);
        }
    }

    /// Mark the object as `v` and add `handles` to its weak count, unless it
    /// has a mark, which another thread could be giving it: whether this did.
    ///
    /// # Safety
    ///
    /// As [`set`].
    pub(super) unsafe fn claim(word: *const AtomicUsize, v: u32, handles: usize) -> bool {
        debug_assert!(v < 2 * super::TEMP_BIT);
        // SAFETY: per the caller.
        let count = unsafe { &*word };
        let mut w = count.load(Ordering::Relaxed);
        while w >> SHIFT == 0 {
            let new = (w + handles) | (v as usize + 1) << SHIFT;
            match count.compare_exchange_weak(w, new, Ordering::AcqRel, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(now) => w = now,
            }
        }
        false
    }

    /// Change the object's mark `from` one value `to` another.
    ///
    /// # Safety
    ///
    /// As [`set`], and `from` is its mark.
    #[inline(always)]
    pub(super) unsafe fn change(word: *const AtomicUsize, from: u32, to: u32) {
        // SAFETY: per the caller.
        unsafe {
            debug_assert_eq!(get(word), Some(from));
            add(
                word,
                (to as usize)
                    .wrapping_sub(from as usize)
                    .wrapping_shl(SHIFT),
            );
        }
    }

    /// Take the object's mark off, if it has one.
    ///
    /// # Safety
    ///
    /// As [`get`].
    #[inline(always)]
    pub(super) unsafe fn clear(word: *const AtomicUsize) {
        // SAFETY: per the caller.
        unsafe {
            if let Some(v) = get(word) {
                add(word, ((v as usize + 1) << SHIFT).wrapping_neg());
            }
        }
    }

    #[inline(always)]
    unsafe fn add(word: *const AtomicUsize, n: usize) {
        // SAFETY: per the caller; while the bias holds, this thread alone
        // updates the counts.
        let count = unsafe { &*word };
        if crate::rc::refcounts_biased() {
            count.store(
                count.load(Ordering::Relaxed).wrapping_add(n),
                Ordering::Relaxed,
            );
        } else {
            count.fetch_add(n, Ordering::Relaxed);
        }
    }
}

/// The marks (see [`mark`]) of the newborn containers: list `l`'s member at
/// `pos` is marked `NEWBORN + l * NEWBORN_ROOM + pos`.
const NEWBORN: u32 = TEMP_BIT - N_NEWBORN * NEWBORN_ROOM;
/// The marks of the containers on the lists of [`nursery`]'s, two lists to
/// each, are those from here to [`NEWBORN`]. Registry slots stay below.
const NURSED: u32 = NEWBORN - 2 * nursery::NURSERIES * NEWBORN_ROOM;
/// How many of a newborn list's members have marks. (A list holds fewer: it
/// is handed on at [`DEFERRED_CAP`] or [`YOUNG_CAP`], unless a sweep finds
/// it borrowed. Those past this many are found by a search.)
const NEWBORN_ROOM: u32 = 1 << 14;

/// The newborn lists (see [`GcState::newborn`]): the deferred containers,
/// those of them that outlived a sweep, and the containers that could close
/// a cycle at birth.
const DEFERRED: u32 = 0;
const AGED: u32 = 1;
const YOUNG: u32 = 2;
const N_NEWBORN: u32 = 3;

/// A list, dict, set or `types.SimpleNamespace` on one of the newborn lists,
/// held weakly: its allocation's address, and its kind in the low bits (an
/// allocation is aligned to a word). The object records its place in its
/// [`mark`], so that it leaves the list as it dies, as CPython unlinks a
/// dying container, and the next one born takes over its memory. One whose
/// last owner went without looking at the mark (counts are atomic then: see
/// [`crate::rc`]) stays, dead, until the next sweep or flush.
///
/// It has no destructor: whoever takes one off its list turns it
/// [`into_weak`](Self::into_weak).
#[derive(Clone, Copy)]
struct Newborn(usize);

impl Newborn {
    const LIST: usize = 0;
    const DICT: usize = 1;
    const SET: usize = 2;
    /// (Its dict is its payload.)
    const NAMESPACE: usize = 3;
    const KINDS: usize = 3;

    /// The container whose counts are at `counts`, whose handle this takes
    /// over.
    #[inline(always)]
    fn new(counts: *const AtomicUsize, kind: usize) -> Self {
        debug_assert_eq!(counts as usize & Self::KINDS, 0);
        Self(counts as usize | kind)
    }

    /// The counts of `obj` and its kind here, for a kind that has one.
    #[inline(always)]
    fn place_of(obj: &Object) -> Option<(*const AtomicUsize, usize)> {
        let kind = match obj {
            Object::List(_) => Self::LIST,
            Object::Dict(_) => Self::DICT,
            Object::Set(_) => Self::SET,
            Object::SimpleNamespace(_) => Self::NAMESPACE,
            _ => return None,
        };
        Some((obj.strong_word()?, kind))
    }

    #[inline(always)]
    fn counts(self) -> *const AtomicUsize {
        (self.0 & !Self::KINDS) as *const AtomicUsize
    }

    #[inline(always)]
    fn weak_word(self) -> *const AtomicUsize {
        self.counts().wrapping_add(1)
    }

    /// Whether the container has died.
    #[inline(always)]
    fn is_dead(self) -> bool {
        // SAFETY: the handle keeps the allocation.
        unsafe { &*self.counts() }.load(Ordering::Relaxed) == 0
    }

    /// Where the container is marked as being: its list and position.
    #[inline(always)]
    fn decode(m: u32) -> Option<(u32, usize)> {
        let at = m.checked_sub(NEWBORN)?;
        (m & TEMP_BIT == 0).then_some((at / NEWBORN_ROOM, (at % NEWBORN_ROOM) as usize))
    }

    /// Put the container at the end of `items`, list `list`, and mark it so.
    /// `false` when it has no mark: the list is too long for one, or counts
    /// are shared.
    ///
    /// # Safety
    ///
    /// It isn't marked, and this owns a weak handle on it.
    #[inline(always)]
    unsafe fn settle(self, items: &mut Vec<Self>, list: u32) -> bool {
        let pos = items.len() as u32;
        // (Marks are set by one thread at a time: with counts shared, one
        // could be registering the container. Threads without the GIL stand
        // still here.)
        let marked = pos < NEWBORN_ROOM
            && (crate::rc::refcounts_biased() || crate::gil::free_threading_enabled());
        if marked {
            // SAFETY: per the caller; the bias holds.
            unsafe { mark::set(self.weak_word(), NEWBORN + list * NEWBORN_ROOM + pos) };
        }
        items.push(self);
        marked
    }

    /// Take the member of `items` at `pos` out: the last one moves there.
    #[inline(always)]
    fn take_out(items: &mut Vec<Self>, pos: usize) -> Self {
        let taken = items.swap_remove(pos);
        if let Some(moved) = items.get(pos) {
            let word = moved.weak_word();
            // SAFETY: the member's handle keeps its allocation.
            unsafe {
                if let Some(m) = mark::get(word) {
                    if (NURSED..TEMP_BIT).contains(&m) {
                        let from = (m - NURSED) % NEWBORN_ROOM;
                        mark::change(word, m, m - from + pos as u32);
                    }
                }
            }
        }
        taken
    }

    /// Take the mark of its place off.
    #[inline(always)]
    fn unmark(self) {
        let word = self.weak_word();
        // SAFETY: the handle keeps the allocation.
        unsafe {
            // (Another mark is the registry's.)
            if mark::get(word).is_some_and(|m| (NURSED..TEMP_BIT).contains(&m)) {
                mark::clear(word);
            }
        }
    }

    /// The handle as the registry holds it, the mark taken off.
    #[inline]
    fn into_weak(self) -> WeakObject {
        self.unmark();
        let p = self.counts().wrapping_add(2);
        // SAFETY: `counts` came from a live `Rc` of the kind's payload,
        // which follows them (`ArcInner` is `repr(C)`, the payload aligned
        // to a word), and this owns one of its weak references.
        unsafe {
            match self.0 & Self::KINDS {
                Self::LIST => WeakObject::List(crate::sync::Weak::from_raw(p.cast())),
                Self::DICT => WeakObject::Dict(crate::sync::Weak::from_raw(p.cast())),
                Self::SET => WeakObject::Set(crate::sync::Weak::from_raw(p.cast())),
                _ => WeakObject::SimpleNamespace(crate::sync::Weak::from_raw(p.cast())),
            }
        }
    }

    /// Drop the members of `items` that have died.
    fn drop_dead(items: &mut Vec<Self>) {
        let mut i = 0;
        while let Some(n) = items.get(i) {
            if n.is_dead() {
                drop(Self::take_out(items, i).into_weak());
            } else {
                i += 1;
            }
        }
    }

    /// Run `f` on the container through a handle that takes no reference.
    ///
    /// # Safety
    ///
    /// The container must be alive, and nothing `f` does may release it.
    #[inline(always)]
    unsafe fn with_borrowed<R>(self, f: impl FnOnce(&Object) -> R) -> R {
        let p = self.counts().wrapping_add(2);
        // SAFETY: alive, per the caller, and of the kind it says; the view
        // owns no reference and is never dropped.
        let obj = std::mem::ManuallyDrop::new(unsafe {
            match self.0 & Self::KINDS {
                Self::LIST => Object::List(crate::Rc::from_raw(p.cast())),
                Self::DICT => Object::Dict(crate::Rc::from_raw(p.cast())),
                Self::SET => Object::Set(crate::Rc::from_raw(p.cast())),
                _ => Object::SimpleNamespace(crate::Rc::from_raw(p.cast())),
            }
        });
        f(&obj)
    }
}

/// One registered object: a non-owning handle on it plus the bookkeeping
/// that outlives a collection. The collector never keeps an object alive.
/// A dying object takes its entry out (an instance from its `Drop`, one
/// with a [`mark`] as its last owner releases it: see [`let_go`]). An entry
/// whose object couldn't stays in its generation until the next prune or
/// collection of it; its weak handle keeps the allocation reserved until
/// then, with the object's [`mark`].
struct Entry {
    /// The object's weak handle, packed with [`Self::kind`] (see
    /// [`WeakObject::into_parts`]), or `0` for a free slot: as a
    /// `WeakObject`, the handle's tag would take a word of its own.
    weak: usize,
    /// Position in the owning list (`gens[gen]`, or `frozen`), or the next
    /// free slot for a free one.
    pos: u32,
    /// The weak handle's tag.
    kind: u8,
    /// Generation (0..N_GENERATIONS), [`GEN_FROZEN`] or [`GEN_FREE`].
    gen: u8,
    /// [`F_FINALIZED`], [`F_QUEUED`] and [`F_CAND`].
    flags: std::cell::Cell<u8>,
}

// (A collection's per-candidate counts live in its own arrays, by node,
// rather than in every entry: see [`Nodes`].)
const _: () = assert!(std::mem::size_of::<Entry>() == 16);

/// The two counts of an allocation, which come right before its payload.
const COUNTS_BYTES: usize = 2 * std::mem::size_of::<usize>();

/// The weak count of `obj`'s allocation, if it's of a kind that the
/// collector may hold.
#[inline(always)]
fn weak_count_word(obj: &Object) -> Option<*const AtomicUsize> {
    if obj.never_gc_candidate() {
        return None;
    }
    obj.payload_addr()
        .map(|a| (a - std::mem::size_of::<usize>()) as *const AtomicUsize)
}

/// An [`Entry`]'s weak handle, borrowed (it releases nothing).
struct WeakView<'a>(
    std::mem::ManuallyDrop<WeakObject>,
    std::marker::PhantomData<&'a Entry>,
);

impl std::ops::Deref for WeakView<'_> {
    type Target = WeakObject;

    #[inline(always)]
    fn deref(&self) -> &WeakObject {
        &self.0
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        if self.weak != 0 {
            // SAFETY: the handle keeps the allocation.
            unsafe { mark::clear(self.weak_count_word()) };
        }
        drop(self.take_obj());
    }
}

impl Entry {
    /// A slot holding `obj`.
    #[inline]
    fn holding(obj: WeakObject, pos: u32, gen: u8, flags: u8) -> Self {
        let (kind, weak) = obj.into_parts();
        Self {
            weak,
            pos,
            kind,
            gen,
            flags: std::cell::Cell::new(flags),
        }
    }

    /// The object's strong count, its weak count in the word after it. (A
    /// [`WeakObject`]'s own answer goes through a branch per kind.)
    ///
    /// Only for a slot in use.
    #[inline(always)]
    fn counts(&self) -> *const AtomicUsize {
        // (`std`'s handles point at the counts, a tuple's thin one past
        // them.)
        let p = self.weak - usize::from(self.kind == WeakObject::TUPLE) * COUNTS_BYTES;
        debug_assert_eq!(
            Some(p + COUNTS_BYTES),
            self.obj().map(|w| w.addr()),
            "the counts come right before the payload"
        );
        p as *const AtomicUsize
    }

    #[inline(always)]
    fn weak_count_word(&self) -> *const AtomicUsize {
        self.counts().wrapping_add(1)
    }

    /// The object's strong count; `0` for a free slot.
    #[inline(always)]
    fn strong_count(&self) -> usize {
        if self.weak == 0 {
            return 0;
        }
        // SAFETY: the handle keeps the allocation.
        unsafe { &*self.counts() }.load(Ordering::Relaxed)
    }

    /// The object's handle; `None` for a free slot.
    #[inline(always)]
    fn obj(&self) -> Option<WeakView<'_>> {
        // SAFETY: the parts are the handle this entry owns; the view
        // never drops it.
        (self.weak != 0).then(|| {
            WeakView(
                std::mem::ManuallyDrop::new(unsafe {
                    WeakObject::from_parts(self.kind, self.weak)
                }),
                std::marker::PhantomData,
            )
        })
    }

    /// Whether the object is of a kind that [`has_finalizer`] can accept.
    #[inline(always)]
    fn may_have_finalizer(&self) -> bool {
        self.obj().is_some_and(|w| slot_is_intrusive(&w))
    }

    /// Take the handle out, leaving a free slot's.
    #[inline]
    fn take_obj(&mut self) -> Option<WeakObject> {
        let weak = std::mem::replace(&mut self.weak, 0);
        // SAFETY: the parts were this entry's handle, which it no longer
        // holds.
        (weak != 0).then(|| unsafe { WeakObject::from_parts(self.kind, weak) })
    }

    #[inline]
    fn has(&self, flag: u8) -> bool {
        self.flags.get() & flag != 0
    }

    #[inline]
    fn set(&self, flag: u8, on: bool) {
        let f = self.flags.get();
        self.flags.set(if on { f | flag } else { f & !flag });
    }
}

/// Whether the registry finds `w`'s object through the object's own
/// [`GcSlot`] (instances, classes, functions and the generator family)
/// rather than its [`mark`].
#[inline]
fn slot_is_intrusive(w: &WeakObject) -> bool {
    matches!(
        w,
        WeakObject::Instance(_)
            | WeakObject::Type(_)
            | WeakObject::Function(_)
            | WeakObject::Generator(_)
            | WeakObject::Coroutine(_)
            | WeakObject::AsyncGenerator(_)
    )
}

/// The [`GcSlot`] of a kind that records its own registry slot.
#[inline]
fn intrusive_slot(obj: &Object) -> Option<&GcSlot> {
    match obj {
        Object::Instance(i) => Some(&i.gc_slot),
        Object::Type(t) => Some(&t.gc_slot),
        Object::Function(f) => Some(&f.gc_slot),
        Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g) => Some(&g.gc_slot),
        _ => None,
    }
}

/// The [`GcSlot`] of the object `w` names, of a kind that records its own.
///
/// # Safety
///
/// The object must be alive.
#[inline]
unsafe fn weak_intrusive_slot(w: &WeakObject) -> Option<&GcSlot> {
    // SAFETY: alive, per the caller; the handle keeps the allocation.
    unsafe {
        match w {
            WeakObject::Instance(w) => Some(&(*w.as_ptr()).gc_slot),
            WeakObject::Type(w) => Some(&(*w.as_ptr()).gc_slot),
            WeakObject::Function(w) => Some(&(*w.as_ptr()).gc_slot),
            WeakObject::Generator(w) | WeakObject::Coroutine(w) | WeakObject::AsyncGenerator(w) => {
                Some(&(*w.as_ptr()).gc_slot)
            }
            _ => None,
        }
    }
}

/// Forget the registry slot a live object records (its entry is going).
/// A dead one's field is gone with it.
#[inline]
fn clear_intrusive_slot(w: &WeakObject) {
    fn clear<T: 'static>(w: &crate::sync::Weak<T>, slot: impl Fn(&T) -> &GcSlot) {
        if w.strong_count() > 0 {
            // SAFETY: the object is alive (the handle keeps the
            // allocation, the count says the payload is live), and the
            // field is an atomic cell.
            slot(unsafe { &*w.as_ptr() }).set(NO_SLOT);
        }
    }
    match w {
        WeakObject::Instance(w) => clear(w, |i| &i.gc_slot),
        WeakObject::Type(w) => clear(w, |t| &t.gc_slot),
        WeakObject::Function(w) => clear(w, |f| &f.gc_slot),
        WeakObject::Generator(w) | WeakObject::Coroutine(w) | WeakObject::AsyncGenerator(w) => {
            clear(w, |g| &g.gc_slot);
        }
        _ => {}
    }
}

/// A kind whose young objects sit in a [`YoungSet`]: it records its place
/// in its own [`GcSlot`].
pub(crate) trait YoungKind: 'static {
    fn young_slot(&self) -> &GcSlot;
}

impl YoungKind for crate::types::PyInstance {
    #[inline(always)]
    fn young_slot(&self) -> &GcSlot {
        &self.gc_slot
    }
}

impl YoungKind for crate::object::PyFunction {
    #[inline(always)]
    fn young_slot(&self) -> &GcSlot {
        &self.gc_slot
    }
}

impl YoungKind for crate::object::PyGenerator {
    #[inline(always)]
    fn young_slot(&self) -> &GcSlot {
        &self.gc_slot
    }
}

/// Objects born since the last collection, of a kind that records its place
/// here in its own [`GcSlot`]: most die young, and registering one with the
/// collector (an entry and a weak handle) costs far more than its life. A
/// birth is a push and a death a swap with the last member, from the
/// object's `Drop`, so the set holds exactly the live ones and takes no
/// reference, strong or weak, of any of them.
///
/// Every access holds the cell. A member dying on a thread without the GIL
/// waits for the cell in its `Drop`, its fields still intact, so a pointer
/// read under the cell is always good to read through (its strong count may
/// be 0 then, which a registry entry's weak handle tolerates). Nothing done
/// under the cell may release a member.
struct YoungSet<T>(Vec<*const T>);

// SAFETY: the pointers are only followed under the cell (see above), and
// the objects themselves are `Send + Sync`.
unsafe impl<T> Send for YoungSet<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for YoungSet<T> {}

impl<T: YoungKind> YoungSet<T> {
    const fn new() -> Self {
        Self(Vec::new())
    }

    /// Take the member whose [`GcSlot`] holds `slot` out, the set's last
    /// member moving there.
    ///
    /// # Safety
    ///
    /// `slot` is a member's, under the cell.
    #[inline(always)]
    unsafe fn remove_at(&mut self, slot: u32) {
        let pos = (slot & nursery::PLACE) as usize;
        // SAFETY: the caller's contract; the moved member is live (see
        // [`YoungSet`]).
        unsafe {
            (*self.0[pos]).young_slot().set(NO_SLOT);
            self.0.swap_remove(pos);
            if let Some(&moved) = self.0.get(pos) {
                (*moved).young_slot().set(slot);
            }
        }
    }
}

/// The registry of tracked objects: a slab of entries addressed by slot, and
/// one list of slots per generation (and one for the frozen set).
///
/// Every list keeps each member's position in its entry, so a removal is
/// a swap with the list's last member, and a collection walks a
/// generation without hashing. An instance records its slot itself
/// ([`crate::types::PyInstance::gc_slot`]), as the other kinds with a
/// [`GcSlot`] do, and any other object's is its [`mark`].
/// [`Registry`]'s entries, in chunks of [`SLAB_CHUNK`] that never move:
/// growing appends a chunk instead of copying every entry into a buffer
/// twice the size (whose copy, alongside the old one, set the peak of a
/// program with many live objects).
struct Slab {
    chunks: Vec<Box<[std::mem::MaybeUninit<Entry>; SLAB_CHUNK]>>,
    len: usize,
}

/// Entries per [`Slab`] chunk.
const SLAB_CHUNK: usize = 1024;

impl Slab {
    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    fn push(&mut self, e: Entry) {
        let (c, i) = (self.len / SLAB_CHUNK, self.len % SLAB_CHUNK);
        if c == self.chunks.len() {
            // SAFETY: an array of `MaybeUninit`s needs no initialization.
            let chunk = unsafe {
                Box::<[std::mem::MaybeUninit<Entry>; SLAB_CHUNK]>::new_uninit().assume_init()
            };
            self.chunks.push(chunk);
        }
        self.chunks[c][i].write(e);
        self.len += 1;
    }

    #[inline]
    fn get(&self, i: usize) -> Option<&Entry> {
        // SAFETY: the first `len` entries are initialized.
        (i < self.len).then(|| unsafe { self.get_unchecked(i) })
    }

    /// # Safety
    ///
    /// `i < self.len()`.
    #[inline(always)]
    unsafe fn get_unchecked(&self, i: usize) -> &Entry {
        // SAFETY: per the caller, the entry is initialized.
        unsafe {
            self.chunks
                .get_unchecked(i / SLAB_CHUNK)
                .get_unchecked(i % SLAB_CHUNK)
                .assume_init_ref()
        }
    }
}

impl std::ops::Index<usize> for Slab {
    type Output = Entry;
    #[inline]
    fn index(&self, i: usize) -> &Entry {
        self.get(i).expect("collector slot in range")
    }
}

impl std::ops::IndexMut<usize> for Slab {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut Entry {
        assert!(i < self.len, "collector slot in range");
        // SAFETY: the first `len` entries are initialized.
        unsafe { self.chunks[i / SLAB_CHUNK][i % SLAB_CHUNK].assume_init_mut() }
    }
}

impl Drop for Slab {
    fn drop(&mut self) {
        for i in 0..self.len {
            // SAFETY: the first `len` entries are initialized, each dropped once.
            unsafe { self.chunks[i / SLAB_CHUNK][i % SLAB_CHUNK].assume_init_drop() };
        }
    }
}

struct Registry {
    slab: Slab,
    /// Head of the free-slot list (threaded through `Entry::pos`).
    free: u32,
    gens: [Vec<u32>; N_GENERATIONS],
    frozen: Vec<u32>,
}

impl Registry {
    const fn new() -> Self {
        Self {
            slab: Slab {
                chunks: Vec::new(),
                len: 0,
            },
            free: NO_SLOT,
            gens: [const { Vec::new() }; N_GENERATIONS],
            frozen: Vec::new(),
        }
    }

    #[inline]
    fn entry(&self, slot: u32) -> &Entry {
        &self.slab[slot as usize]
    }

    /// [`Self::entry`] of a slot a generation list holds.
    #[inline(always)]
    fn list_entry(&self, slot: u32) -> &Entry {
        debug_assert!((slot as usize) < self.slab.len());
        // SAFETY: every listed slot was handed out by `insert`, which
        // indexes the slab, and the slab never shrinks.
        unsafe { self.slab.get_unchecked(slot as usize) }
    }

    #[inline]
    fn list_mut(&mut self, gen: u8) -> &mut Vec<u32> {
        if gen == GEN_FROZEN {
            &mut self.frozen
        } else {
            &mut self.gens[usize::from(gen)]
        }
    }

    /// The slot of the registered object `obj`, if any.
    #[inline]
    fn slot_of(&self, obj: &Object) -> Option<u32> {
        if let Some(cell) = intrusive_slot(obj) {
            let s = cell.get();
            return (s < YOUNG_BIT).then_some(s);
        }
        // SAFETY: `obj` keeps its allocation.
        let v = unsafe { mark::get(weak_count_word(obj)?) }?;
        (v < NURSED).then_some(v)
    }

    /// Add `obj` to list `gen` in a fresh slot.
    fn insert(&mut self, obj: WeakObject, gen: u8, flags: u8) -> u32 {
        let pos = self.list_mut(gen).len() as u32;
        let entry = Entry::holding(obj, pos, gen, flags);
        let slot = if self.free != NO_SLOT {
            let slot = self.free;
            let e = &mut self.slab[slot as usize];
            self.free = e.pos;
            *e = entry;
            slot
        } else {
            let slot = u32::try_from(self.slab.len()).expect("collector registry overflow");
            // (The marks from there on are the newborn containers'.)
            assert!(slot < NURSED, "collector registry overflow");
            self.slab.push(entry);
            slot
        };
        self.list_mut(gen).push(slot);
        slot
    }

    /// Take `slot` out of its list (a swap with the list's last member).
    fn unlink(&mut self, slot: u32) {
        let (gen, pos) = {
            let e = self.entry(slot);
            (e.gen, e.pos as usize)
        };
        let list = self.list_mut(gen);
        debug_assert_eq!(list.get(pos), Some(&slot));
        list.swap_remove(pos);
        if let Some(&moved) = list.get(pos) {
            self.slab[moved as usize].pos = pos as u32;
        }
    }

    /// Return an unlinked slot to the free list, handing back its handle
    /// (whose drop only releases memory).
    fn release(&mut self, slot: u32) -> Option<WeakObject> {
        let free = self.free;
        let e = &mut self.slab[slot as usize];
        let w = e.take_obj();
        e.gen = GEN_FREE;
        e.flags.set(0);
        e.pos = free;
        self.free = slot;
        w
    }

    /// Drop `slot`'s entry altogether: from its list, and the object's own
    /// record.
    fn remove(&mut self, slot: u32) -> Option<WeakObject> {
        self.unlink(slot);
        self.forget_key(slot);
        self.release(slot)
    }

    /// Drop the object's record that names `slot`.
    fn forget_key(&mut self, slot: u32) {
        let e = &self.slab[slot as usize];
        let Some(w) = e.obj() else {
            return;
        };
        if slot_is_intrusive(&w) {
            clear_intrusive_slot(&w);
        } else {
            // SAFETY: the entry's handle keeps the allocation.
            unsafe {
                debug_assert_eq!(mark::get(e.weak_count_word()), Some(slot));
                mark::clear(e.weak_count_word());
            }
        }
    }

    /// Every live member of every list, frozen ones included.
    fn len(&self) -> usize {
        self.gens.iter().map(Vec::len).sum::<usize>() + self.frozen.len()
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct GcStats {
    pub collections: u64,
    pub collected: u64,
    pub uncollectable: u64,
}

/// The tag bit of a grey-stack item: the rest is a temporary candidate's
/// position rather than a registry slot. (Both fit a [`mark`] with it.)
const TEMP_BIT: u32 = 1 << 30;

/// A temporary candidate: an untracked object a collection found a cycle
/// could route through (see `collect_generation`'s phase 2), held for the
/// collection's duration, with its marking state.
struct Temp {
    obj: Object,
    /// The address of an object that is C's, with `None` for `obj`: see
    /// [`CChild::C`].
    c: usize,
    gc_refs: std::cell::Cell<i64>,
    reached: std::cell::Cell<bool>,
}

/// How many doublings of the young collection's wait a run of collections
/// that found nothing can build up (see [`GcState::maybe_auto_collect`]).
const MAX_IDLE: usize = 6;

/// How many entries of the older generations each young collection or
/// prune examines for dead objects, so a dead old object's allocation is
/// released within a bounded number of young collections rather than at
/// the next full one.
const OLD_PRUNE_BUDGET: usize = 512;

/// How many times a prune's slices are halved at most (see
/// [`GcState::prune`]).
const MAX_PRUNE_SHIFT: usize = 6;

/// Public state of the cycle GC.
///
/// A single instance lives in a process-global `LazyLock` (see
/// [`with_state`]) and is shared by every OS thread, mirroring
/// CPython's one-collector-per-interpreter model. This is required
/// for correctness: the heap is `Arc`-rooted and a cycle's links can
/// be allocated on different threads, so only a shared tracked-set can
/// ever observe and break such a cycle. All fields are `Sync` (interior
/// `GilCell`s + atomics), so concurrent access is memory-safe; the GIL
/// additionally serializes mutators.
///
/// The collector owns nothing: its entries are weak, so objects die by
/// reference count exactly when CPython's would, and collections only
/// have to find and break the cycles.
#[allow(missing_debug_implementations)]
pub struct GcState {
    /// Every tracked object, by generation (see [`Registry`]).
    reg: RefCell<Registry>,
    /// Re-entrancy guard: a nested collection would see torn generation
    /// lists. Atomic so the whole `GcState` is `Sync`.
    collecting: AtomicBool,
    /// A collection's `gc.callbacks` or finalizers are running (their Python
    /// code can't start another collection, as under CPython's
    /// `gcstate->collecting`). Apart from `collecting`, which also tells the
    /// C boundary that only the collector's own marshalling is going on.
    observed_span: AtomicBool,
    /// Per-generation thresholds. Gen 0's threshold is
    /// "allocations since last gen 0 collection"; gens 1 and 2
    /// are "collections of the previous gen since last
    /// collection of this gen".
    thresholds: RefCell<[usize; N_GENERATIONS]>,
    /// Live counters: how many allocations / collection ticks
    /// have happened since the last collection of each
    /// generation.
    counts: RefCell<[usize; N_GENERATIONS]>,
    /// Lock-free mirror of `counts[0]` and `thresholds[0]`, packed as
    /// `count << 32 | threshold`, for the allocation sites' due check.
    gen0_gauge: AtomicU64,
    /// The newborn containers (see [`Newborn`]):
    ///
    /// - [`DEFERRED`]: containers born holding only atomic values (see
    ///   [`container_can_cycle`]). They cannot take part in a cycle while
    ///   that holds, so they are not registered with the collector, only
    ///   remembered here, so that a collection can re-examine them and
    ///   promote any that has since acquired a non-atomic element.
    /// - [`AGED`]: the deferred containers that outlived a sweep, an older
    ///   generation of them, re-examined only by collections of the middle
    ///   generation and up (a young collection leaves old objects alone, as
    ///   CPython's does), so each young collection costs what was deferred
    ///   since the last, not every scalar container still alive.
    /// - [`YOUNG`]: lists and dicts born since the last collection that
    ///   could close a cycle: a function that builds and returns `[a, b]` or
    ///   `{k: obj}` makes one per call, and most die before any collection.
    newborn: [RefCell<Vec<Newborn>>; N_NEWBORN as usize],
    /// Whether a member of a newborn list may have no mark (see
    /// [`Newborn::settle`]). While none has, a container without one is on no
    /// list, which [`GcState::leave_newborn`] knows without a search.
    unmarked_newborn: AtomicBool,
    /// Length at which [`GcState::sweep_deferred`] compacts the deferred.
    deferred_limit: AtomicUsize,
    /// Dead entries of the older generations pruned since the last
    /// collection: deallocations the young-generation count owes (see
    /// [`GcState::maybe_auto_collect`]).
    old_deaths: AtomicUsize,
    /// Consecutive automatic young collections that reclaimed nothing
    /// (see [`GcState::maybe_auto_collect`]).
    idle_collections: AtomicUsize,
    /// Whether garbage waits for finalizers ([`AGAIN_QUEUED`]), or, they
    /// having run, for the collection that frees it ([`AGAIN_DUE`]).
    again: std::sync::atomic::AtomicU8,
    /// Instances born since the last collection and still alive (see
    /// [`YoungSet`]). Births count toward the gen-0 threshold and deaths
    /// against it, as CPython's count does, and every collection, reflective
    /// API and finalization pass first hands the collector the set
    /// ([`GcState::flush_young`]), so it sees exactly the population eager
    /// tracking would have shown it.
    young: RefCell<YoungSet<crate::types::PyInstance>>,
    /// Functions born since the last collection and still alive, as
    /// [`Self::young`] holds instances (a `def` or `lambda` run in a loop
    /// makes one per pass). A flush also hands the collector each one's
    /// globals dict, which [`track`] would have tracked at birth.
    young_fns: RefCell<YoungSet<crate::object::PyFunction>>,
    /// Generators, coroutines and async generators born since the last
    /// collection and not yet finished, as [`Self::young`] holds instances:
    /// an `await` of a coroutine function makes one per call, and most
    /// finish (holding no frame) and die before any collection.
    young_gens: RefCell<YoungSet<crate::object::PyGenerator>>,
    /// `gc.garbage` — uncollectable objects (cycles whose
    /// finalisers refused to release).
    pub garbage: RefCell<Vec<Object>>,
    /// `gc.callbacks` — list of user callbacks invoked at
    /// cycle start/stop.
    pub callbacks: RefCell<Vec<Object>>,
    /// Per-generation aggregate stats.
    pub stats: RefCell<[GcStats; N_GENERATIONS]>,
    /// `gc.set_debug` flag. Drives `gc.DEBUG_*` printing.
    pub debug: AtomicI64,
    enabled: AtomicBool,
    /// Bumped on every change to the tracked-object set so
    /// callers can know when to invalidate caches.
    pub tracked_version: AtomicUsize,
    /// Total tracked-object population (entries, live or not yet pruned).
    pub tracked_count: AtomicUsize,
    /// Where the next prune of the older generations resumes.
    old_prune_cursor: AtomicUsize,
    /// Where the next partial prune of the young generation does.
    young_prune_cursor: AtomicUsize,
    /// How many objects have joined the oldest generation since the last full
    /// collection (see [`GcState::maybe_auto_collect`]).
    promoted: AtomicUsize,
    /// How many times the prunes' slices have been halved, having found few
    /// dead (see [`GcState::prune`]).
    prune_shift: AtomicUsize,
}

impl Default for GcState {
    fn default() -> Self {
        Self::new()
    }
}

impl GcState {
    pub const fn new() -> Self {
        Self {
            reg: RefCell::new(Registry::new()),
            collecting: AtomicBool::new(false),
            observed_span: AtomicBool::new(false),
            thresholds: RefCell::new(DEFAULT_THRESHOLDS),
            counts: RefCell::new([0; N_GENERATIONS]),
            gen0_gauge: AtomicU64::new(DEFAULT_THRESHOLDS[0] as u64),
            newborn: [const { RefCell::new(Vec::new()) }; N_NEWBORN as usize],
            unmarked_newborn: AtomicBool::new(false),
            deferred_limit: AtomicUsize::new(DEFERRED_FLOOR),
            old_deaths: AtomicUsize::new(0),
            idle_collections: AtomicUsize::new(0),
            again: std::sync::atomic::AtomicU8::new(0),
            young: RefCell::new(YoungSet::new()),
            young_fns: RefCell::new(YoungSet::new()),
            young_gens: RefCell::new(YoungSet::new()),
            garbage: RefCell::new(Vec::new()),
            callbacks: RefCell::new(Vec::new()),
            stats: RefCell::new(
                [GcStats {
                    collections: 0,
                    collected: 0,
                    uncollectable: 0,
                }; N_GENERATIONS],
            ),
            debug: AtomicI64::new(0),
            enabled: AtomicBool::new(true),
            tracked_version: AtomicUsize::new(0),
            tracked_count: AtomicUsize::new(0),
            old_prune_cursor: AtomicUsize::new(0),
            young_prune_cursor: AtomicUsize::new(0),
            promoted: AtomicUsize::new(0),
            prune_shift: AtomicUsize::new(0),
        }
    }

    /// Reinitialise the collector's locks in a `fork(2)` child, preserving the
    /// inherited tracked-object state. An `Object` whose last `Arc` is
    /// released on a peer thread can drop without that thread holding the
    /// GIL; if such a peer vanishes mid-`borrow` in the fork, the inherited
    /// `parking_lot` lock would wedge the child's very first allocation
    /// (`test_threading.test_reinit_tls_after_fork`). Rebuild every field's
    /// lock in place and clear the re-entrancy guard — CPython's
    /// `PyOS_AfterFork_Child` reinitialises the runtime's locks for the same
    /// reason.
    ///
    /// # Safety
    ///
    /// `this` must point at the process-global collector on the lone
    /// surviving thread of a fork child, so the in-place lock rebuilds cannot
    /// race and the payloads (last mutated under the GIL the forking thread
    /// holds) are consistent.
    pub unsafe fn reinit_after_fork_in_child(this: *mut Self) {
        unsafe {
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).reg));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).thresholds));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).counts));
            for i in 0..N_NEWBORN as usize {
                RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).newborn[i]));
            }
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).young));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).young_fns));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).young_gens));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).garbage));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).callbacks));
            RefCell::reinit_lock_after_fork(std::ptr::addr_of_mut!((*this).stats));
            // A peer may have vanished mid-collection with this set.
            (*this).collecting.store(false, Ordering::Release);
            (*this).observed_span.store(false, Ordering::Release);
            nursery::reinit_after_fork_in_child();
        }
    }

    /// Record that `obj`'s finalizer has finished running: set `finalized`
    /// and clear the `finalize_queued` deferral flag. Called by the
    /// interpreter the moment a queued `__del__` returns, so the next
    /// collection treats a non-resurrected object as plain dead garbage
    /// (and a resurrected one is never re-finalized).
    pub fn complete_finalizer(&self, obj: &Object) {
        let reg = self.reg.borrow();
        if let Some(slot) = reg.slot_of(obj) {
            let e = reg.entry(slot);
            e.set(F_FINALIZED, true);
            e.set(F_QUEUED, false);
        }
    }

    /// Claim `obj`'s finalizer for the caller: mark it run, returning
    /// whether it had been claimed before (`None`: `obj` isn't tracked).
    pub fn claim_finalizer(&self, obj: &Object) -> Option<bool> {
        let reg = self.reg.borrow();
        let slot = reg.slot_of(obj)?;
        let e = reg.entry(slot);
        let was = e.has(F_FINALIZED);
        e.set(F_FINALIZED, true);
        Some(was)
    }

    /// Track `obj` for cycle detection. Idempotent — if `obj`
    /// is already tracked, this is a no-op.
    pub fn track(&self, obj: &Object) {
        // A container holding only atomic values cannot anchor a cycle
        // yet, so it stays off the GC's books until it holds something
        // that could close one. `defer_container` remembers it so the
        // next collection can promote it first.
        if !container_can_cycle(obj) && self.defer_container(obj) {
            return;
        }
        match obj {
            Object::Instance(inst) => {
                if self.nurse_own(&self.young, inst) {
                    return;
                }
            }
            Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g) => {
                if self.nurse_own(&self.young_gens, g) {
                    return;
                }
            }
            Object::List(_) | Object::Dict(_) => {
                if self.nurse_weak(obj) {
                    return;
                }
            }
            _ => {}
        }
        self.track_now(obj);
    }

    /// [`Self::track`] for a function: young (see [`Self::young_fns`]), or
    /// registered at once together with its globals dict.
    fn track_function(&self, obj: &Object, f: &crate::Rc<crate::object::PyFunction>) {
        if self.nurse_own(&self.young_fns, f) {
            return;
        }
        self.track(&Object::Dict(f.globals.clone()));
        self.track_now(obj);
    }

    /// Put a newborn object in its young set (see [`YoungSet`]), unless the
    /// collector already holds it. `false` leaves it to eager registration.
    #[inline]
    fn nurse_own<T: YoungKind + nursery::Nursed>(
        &self,
        set: &RefCell<YoungSet<T>>,
        obj: &crate::Rc<T>,
    ) -> bool {
        self.nurse_ref(set, obj)
    }

    /// [`Self::nurse_own`] given the object itself (alive, in an `Rc`).
    #[inline(always)]
    fn nurse_ref<T: YoungKind + nursery::Nursed>(
        &self,
        set: &RefCell<YoungSet<T>>,
        obj: &T,
    ) -> bool {
        // SAFETY: nothing below runs code while the set is borrowed.
        let Some(young) = (unsafe { set.peek_mut() }) else {
            // A flush is walking the set, or cells are shared.
            return crate::gil::free_threading_enabled() && self.nurse_free(obj);
        };
        let slot = obj.young_slot();
        if slot.get() != NO_SLOT {
            return true;
        }
        if young.0.len() > nursery::PLACE as usize {
            return false;
        }
        slot.set(YOUNG_BIT | young.0.len() as u32);
        young.0.push(std::ptr::from_ref(obj));
        self.note_gen0_alloc();
        true
    }

    /// Put the container whose counts are at `counts` on newborn list `list`,
    /// unless the collector holds it already: `Some(true)` when the list has
    /// grown to `limit`. `None` leaves it out: a sweep or a flush is walking
    /// the list.
    #[inline(always)]
    fn adopt(
        &self,
        counts: *const AtomicUsize,
        kind: usize,
        list: u32,
        limit: usize,
    ) -> Option<bool> {
        if crate::rc::refcounts_biased() {
            // SAFETY: with the bias held this thread alone reaches the lists
            // and the counts, and nothing that walks a list runs code that
            // could be here; the caller's container is alive.
            unsafe {
                let items = &mut *self.newborn[list as usize].as_ptr();
                let word = &*counts.add(1);
                let w = word.load(Ordering::Relaxed);
                if w > u32::MAX as usize {
                    return Some(false);
                }
                let pos = items.len();
                if pos < items.capacity() && pos < NEWBORN_ROOM as usize {
                    let m = (NEWBORN + 1 + list * NEWBORN_ROOM) as usize + pos;
                    word.store((w + 1) | (m << 32), Ordering::Relaxed);
                    items
                        .as_mut_ptr()
                        .add(pos)
                        .write(Newborn::new(counts, kind));
                    items.set_len(pos + 1);
                    return Some(pos + 1 >= limit);
                }
            }
        }
        if crate::gil::free_threading_enabled() {
            return self.adopt_free(counts, kind, list != YOUNG);
        }
        self.adopt_slow(counts, kind, list, limit)
    }

    /// [`Self::adopt`] with counts shared, or a list to grow.
    #[inline(never)]
    fn adopt_slow(
        &self,
        counts: *const AtomicUsize,
        kind: usize,
        list: u32,
        limit: usize,
    ) -> Option<bool> {
        let add = |items: &mut Vec<Newborn>| {
            // SAFETY: the caller's container is alive, and the count this
            // adds is the member's.
            unsafe {
                let word = counts.add(1);
                if mark::get(word).is_some() {
                    return false;
                }
                crate::rc::increment_word(word);
                if !Newborn::new(counts, kind).settle(items, list) {
                    self.unmarked_newborn.store(true, Ordering::Relaxed);
                }
            }
            items.len() >= limit
        };
        let cell = &self.newborn[list as usize];
        // SAFETY: nothing here runs code while the list is viewed.
        match unsafe { cell.peek_mut() } {
            Some(items) => Some(add(items)),
            None => cell.try_borrow_mut().ok().map(|mut items| add(&mut items)),
        }
    }

    /// Put a newborn list or dict among the young. `false` leaves it to
    /// eager registration.
    fn nurse_weak(&self, obj: &Object) -> bool {
        let Some((counts, kind)) = Newborn::place_of(obj) else {
            return false;
        };
        let Some(over) = self.adopt(counts, kind, YOUNG, YOUNG_CAP) else {
            return false;
        };
        if crate::gil::free_threading_enabled() {
            return true;
        }
        self.note_gen0_alloc();
        if over {
            self.flush_young();
        }
        true
    }

    /// Take `obj` off its newborn list, if it's on one.
    fn leave_newborn(&self, obj: &Object) {
        let Some((counts, _)) = Newborn::place_of(obj) else {
            return;
        };
        let word = counts.wrapping_add(1);
        // SAFETY: `obj` keeps its allocation.
        let place = || unsafe { mark::get(word) }.map(Newborn::decode);
        // SAFETY: as above.
        if unsafe { Self::leave_container_nursery(word) } {
            return;
        }
        let (list, taken) = match place() {
            // (Registered.)
            Some(None) => return,
            Some(Some((list, _))) => {
                let Ok(mut items) = self.newborn[list as usize].try_borrow_mut() else {
                    return;
                };
                // (Another thread may have moved it before the borrow.)
                let Some(Some((_, pos))) = place() else {
                    return;
                };
                (list, Newborn::take_out(&mut items, pos))
            }
            // One that was put there with no mark, searched from the newest:
            // an untrack usually follows its birth closely.
            None => {
                if !self.unmarked_newborn.load(Ordering::Relaxed) {
                    return;
                }
                let Some(found) = (0..N_NEWBORN).find_map(|list| {
                    let mut items = self.newborn[list as usize].try_borrow_mut().ok()?;
                    let pos = items.iter().rposition(|n| n.counts() == counts)?;
                    Some((list, Newborn::take_out(&mut items, pos)))
                }) else {
                    // (A program that had one long list, or two threads, for
                    // a while shouldn't search ever after.)
                    let all_marked = self.newborn.iter().all(|items| {
                        items.try_borrow().is_ok_and(|items| {
                            items.len() <= NEWBORN_ROOM as usize
                                // SAFETY: a member's handle keeps its counts.
                                && items.iter().all(|n| unsafe { mark::get(n.weak_word()) }.is_some())
                        })
                    });
                    if all_marked && crate::rc::refcounts_biased() {
                        self.unmarked_newborn.store(false, Ordering::Relaxed);
                    }
                    return;
                };
                found
            }
        };
        drop(taken.into_weak());
        if list == YOUNG {
            self.uncount_young();
        }
    }

    /// `obj`, a member of its young set `set` that is dying or leaving, is
    /// taken out: it no longer counts toward the young collection.
    #[inline]
    fn young_leave<T: YoungKind + nursery::Nursed>(
        &self,
        set: &RefCell<YoungSet<T>>,
        obj: *const T,
    ) {
        // SAFETY: `obj` is live (it's dying at most: see `YoungSet`), and
        // nothing below runs code while the set is borrowed.
        unsafe {
            match set.peek_mut() {
                Some(young) => {
                    young.remove_at((*obj).young_slot().get());
                }
                None => {
                    if let Some(n) = nursery::of_slot((*obj).young_slot().get()) {
                        Self::leave_nursery(obj, n);
                        return;
                    }
                    // (Shared cells: a flush on another thread may have
                    // taken it meanwhile.)
                    let mut young = set.borrow_mut();
                    if (*obj).young_slot().is_young() {
                        young.remove_at((*obj).young_slot().get());
                    }
                }
            }
        }
        self.uncount_young();
    }

    /// One object off the young collection's count.
    #[inline]
    fn uncount_young(&self) {
        // SAFETY: nothing runs code while the view lives.
        match unsafe { self.counts.peek_mut() } {
            Some(counts) => {
                counts[0] = counts[0].saturating_sub(1);
                self.sync_gen0_gauge(counts[0], None);
            }
            None => {
                let mut counts = self.counts.borrow_mut();
                counts[0] = counts[0].saturating_sub(1);
                self.sync_gen0_gauge(counts[0], None);
            }
        }
    }

    /// Take `obj` out of its young set, if it's in one.
    fn leave_young_set(&self, obj: &Object) {
        match obj {
            Object::Instance(i) if i.gc_slot.is_young() => {
                self.young_leave(&self.young, crate::Rc::as_ptr(i));
            }
            Object::Function(f) if f.gc_slot.is_young() => {
                self.young_leave(&self.young_fns, crate::Rc::as_ptr(f));
            }
            Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g)
                if g.gc_slot.is_young() =>
            {
                self.young_leave(&self.young_gens, crate::Rc::as_ptr(g));
            }
            _ => self.leave_newborn(obj),
        }
    }

    /// Register the young objects still alive with the collector.
    fn flush_young(&self) {
        self.empty_nurseries();
        self.flush_own(
            &self.young_fns,
            |f| {
                self.track(&Object::Dict(f.globals.clone()));
            },
            |_, w| WeakObject::Function(w),
        );
        self.flush_own(
            &self.young_gens,
            // It outlived its young set: trim its frame.
            crate::compact_generator_frame,
            |g, w| match g.kind {
                crate::object::CoroutineKind::Generator => WeakObject::Generator(w),
                crate::object::CoroutineKind::Coroutine => WeakObject::Coroutine(w),
                crate::object::CoroutineKind::AsyncGenerator => WeakObject::AsyncGenerator(w),
            },
        );
        self.flush_newborn();
        self.flush_own(&self.young, |_| {}, |_, w| WeakObject::Instance(w));
    }

    /// Register the members of `set` (see [`YoungSet`]) under one registry
    /// borrow, keeping the set's allocation for the next generation of
    /// young. `first` runs on each before the registry is borrowed, and
    /// `wrap` names its handle's kind.
    fn flush_own<T: YoungKind>(
        &self,
        set: &RefCell<YoungSet<T>>,
        first: impl Fn(&T),
        wrap: impl Fn(&T, crate::sync::Weak<T>) -> WeakObject,
    ) {
        let Ok(mut young) = set.try_borrow_mut() else {
            return;
        };
        if young.0.is_empty() {
            return;
        }
        for &p in &young.0 {
            // SAFETY: a member (see `YoungSet`), which `first` doesn't release.
            first(unsafe { &*p });
        }
        let added = young.0.len();
        {
            let mut reg = self.reg.borrow_mut();
            for p in young.0.drain(..) {
                // SAFETY: a member, whose handle a view takes (the view takes
                // no reference and is never dropped).
                unsafe {
                    (*p).young_slot().set(NO_SLOT);
                    let view = std::mem::ManuallyDrop::new(crate::Rc::from_raw(p));
                    let weak = wrap(&*p, crate::Rc::downgrade(&view));
                    self.enter(&mut reg, weak);
                }
            }
        }
        serial_add(&self.tracked_count, added);
        serial_add(&self.tracked_version, 1);
    }

    /// The young objects still alive (the dead ones are dropped).
    fn young_live(&self) -> usize {
        // (An object with a place of its own leaves its set as it dies.)
        let own = self.young.try_borrow().map_or(0, |y| y.0.len())
            + self.young_fns.try_borrow().map_or(0, |y| y.0.len())
            + self.young_gens.try_borrow().map_or(0, |y| y.0.len());
        own + self.nurseries_live()
            + self.newborn[YOUNG as usize]
                .try_borrow_mut()
                .map_or(0, |mut items| {
                    // (With the bias held, the dead have left.)
                    if !crate::rc::refcounts_biased() {
                        Newborn::drop_dead(&mut items);
                    }
                    items.len()
                })
    }

    /// Whether `obj` is in a young set.
    fn is_young(&self, obj: &Object) -> bool {
        if let Some(slot) = intrusive_slot(obj) {
            return slot.is_young();
        }
        let Some((counts, _)) = Newborn::place_of(obj) else {
            return false;
        };
        // SAFETY: `obj` keeps its allocation.
        match unsafe { mark::get(counts.wrapping_add(1)) } {
            Some(m) => {
                Newborn::decode(m).is_some_and(|(list, _)| list == YOUNG) || nursery::is_lively(m)
            }
            // (One that was put there with no mark.)
            None => self.newborn[YOUNG as usize]
                .try_borrow()
                .is_ok_and(|items| items.iter().any(|n| n.counts() == counts)),
        }
    }

    /// [`Self::track`] for a container its builder knows holds only
    /// atomic values (a `str.split` result): deferred whatever its size,
    /// without the element scan, which `track` caps at `SCAN_CAP`
    /// elements and so registers every longer list eagerly.
    pub fn track_inert(&self, obj: &Object) {
        debug_assert!(container_all_inert(obj));
        if !self.defer_container(obj) {
            self.track_now(obj);
        }
    }

    /// Remember `obj` weakly instead of tracking it. Returns `false` when
    /// the kind has no deferred form (the caller tracks it as before).
    ///
    /// A deferred birth does not advance the gen-0 allocation counter.
    /// That counter paces automatic collections against the rate cyclic
    /// garbage can appear, and nothing deferred here can be part of a
    /// cycle. A population that genuinely accumulates is paced by
    /// `DEFERRED_CAP` instead.
    #[inline(always)]
    fn defer_container(&self, obj: &Object) -> bool {
        Newborn::place_of(obj).is_some_and(|(counts, kind)| self.defer_counts(counts, kind))
    }

    /// [`Self::defer_container`] of the container whose counts are at
    /// `counts`.
    #[inline(always)]
    fn defer_counts(&self, counts: *const AtomicUsize, kind: usize) -> bool {
        let limit = self.deferred_limit.load(Ordering::Relaxed);
        match self.adopt(counts, kind, DEFERRED, limit) {
            Some(over) => {
                if over {
                    self.sweep_deferred(false);
                }
                true
            }
            None => false,
        }
    }

    /// Re-examine the deferred containers: drop the ones that have died,
    /// and hand the collector every one that has since acquired a
    /// non-atomic element — `promote_all` forces the handover even for
    /// those still holding only scalars (`gc.get_objects`, which must
    /// enumerate them the way CPython does).
    ///
    /// Every edge of a reference cycle points at a container, so a cycle
    /// member always holds a non-atomic value and is always promoted
    /// here. Running this before a collection's mark phase is therefore
    /// enough for the collector to see every cycle it would have seen
    /// with eager tracking.
    fn sweep_deferred(&self, promote_all: bool) {
        self.sweep_deferred_from(promote_all, promote_all);
    }

    /// [`Self::sweep_deferred`] of the young deferrals, and of the old ones
    /// too when `old` (see [`AGED`]); the young survivors
    /// join the old.
    ///
    /// The young sets are left alone: a sweep that compacts the deferrals
    /// as they accumulate must not register every young object with them
    /// (a collection, or a reflective API, flushes them itself).
    fn sweep_deferred_from(&self, promote_all: bool, old: bool) {
        // (What they hold may not change, nor die, meanwhile.)
        let Some(_world) = crate::world::stop(crate::world::A_WHILE) else {
            return;
        };
        let mut promote: Vec<WeakObject> = Vec::new();
        {
            let (Ok(mut deferred), Ok(mut aged)) = (
                self.newborn[DEFERRED as usize].try_borrow_mut(),
                self.newborn[AGED as usize].try_borrow_mut(),
            ) else {
                return;
            };
            // Keep a live container that still holds only atomic values;
            // promote any other.
            let mut sift = |n: Newborn, keep: &mut Vec<Newborn>| {
                if n.is_dead() {
                    drop(n.into_weak());
                // SAFETY: alive (just checked), and the scan runs no code.
                } else if promote_all || unsafe { n.with_borrowed(container_can_cycle) } {
                    promote.push(n.into_weak());
                } else {
                    n.unmark();
                    // SAFETY: unmarked, and its handle moves with it.
                    if !unsafe { n.settle(keep, AGED) } {
                        self.unmarked_newborn.store(true, Ordering::Relaxed);
                    }
                }
            };
            if old {
                for n in std::mem::take(&mut *aged) {
                    sift(n, &mut aged);
                }
            }
            for n in deferred.drain(..) {
                sift(n, &mut aged);
            }
            if aged.len() >= DEFERRED_CAP && !old {
                // (Dead entries first: the old ones were left unswept.)
                Newborn::drop_dead(&mut aged);
            }
            if aged.len() >= DEFERRED_CAP {
                // The set has stopped being a churn buffer: hand it all
                // over, so these allocations resume pacing collections.
                promote.extend(aged.drain(..).map(Newborn::into_weak));
            }
            self.deferred_limit.store(DEFERRED_FLOOR, Ordering::Relaxed);
        }
        if !promote.is_empty() {
            self.register_weaks(promote);
        }
    }

    /// [`Self::track_now`] for the live objects `weaks` names (promoted
    /// deferrals), under one registry borrow.
    fn register_weaks(&self, weaks: Vec<WeakObject>) {
        let mut added = 0;
        {
            let mut reg = self.reg.borrow_mut();
            for weak in weaks {
                if weak.is_dead() {
                    continue;
                }
                // (None of these kinds records its own slot.)
                // SAFETY: the handle keeps the allocation.
                if unsafe { mark::get(weak.weak_count_word()) }.is_some() {
                    continue;
                }
                let word = weak.weak_count_word();
                let slot = reg.insert(weak, 0, 0);
                // SAFETY: as above.
                unsafe { mark::set(word, slot) };
                added += 1;
            }
        }
        if added > 0 {
            serial_add(&self.tracked_count, added);
            serial_add(&self.tracked_version, 1);
            self.note_gen0_allocs(added);
        }
    }

    /// Hand every deferred container to the collector. For the reflective
    /// APIs, which must enumerate the same population CPython does.
    pub fn promote_all_deferred(&self) {
        self.flush_young();
        self.sweep_deferred(true);
    }

    /// [`Self::track`] without the deferral filter: register `obj` with the
    /// collector unconditionally. For objects the caller has already decided
    /// must be tracked (a promoted deferral, `gc.is_tracked`, `gc.get_objects`).
    pub fn track_now(&self, obj: &Object) {
        if self.register(obj) {
            self.note_gen0_alloc();
        }
    }

    /// Enter `obj` in the registry's generation 0 (`false`: it was already
    /// there, or has no heap allocation of its own).
    fn register(&self, obj: &Object) -> bool {
        self.leave_young_set(obj);
        {
            let mut reg = self.reg.borrow_mut();
            if reg.slot_of(obj).is_some() {
                return false;
            }
            let Some(weak) = WeakObject::new(obj) else {
                return false;
            };
            // SAFETY: `obj` is alive.
            if !unsafe { self.enter(&mut reg, weak) } {
                return false;
            }
        }
        serial_add(&self.tracked_count, 1);
        serial_add(&self.tracked_version, 1);
        true
    }

    /// Enter the object `weak` names, which is alive and unregistered, in
    /// generation 0.
    ///
    /// # Safety
    ///
    /// The object must be alive.
    unsafe fn enter(&self, reg: &mut Registry, weak: WeakObject) -> bool {
        // (Pointers: the field lives in the object, not the handle, which
        // moves into the registry below.)
        // SAFETY: alive, per the caller.
        let own = unsafe { weak_intrusive_slot(&weak) }.map(std::ptr::from_ref);
        let word = weak.weak_count_word();
        // An object whose `__del__` has already run (one its finalizer
        // resurrected) says so itself, as CPython's header bit does.
        let mut flags = 0;
        match &weak {
            WeakObject::Instance(w) => {
                // SAFETY: alive, per the caller.
                let i = unsafe { &*w.as_ptr() };
                if i.finalize_ran.get() {
                    flags = F_FINALIZED;
                }
                // (Registered other than through `track`, which retires
                // the deferral itself.)
                if i.is_gc_deferred() {
                    i.clear_deferred_tracking();
                }
            }
            WeakObject::Generator(w) | WeakObject::Coroutine(w) | WeakObject::AsyncGenerator(w) => {
                // SAFETY: alive, per the caller.
                if unsafe { &*w.as_ptr() }.finalize_ran.get() {
                    flags = F_FINALIZED;
                }
            }
            _ => {}
        }
        let slot = reg.insert(weak, 0, flags);
        if crate::gil::free_threading_enabled() {
            // (Another thread may be putting it in its nursery.)
            let first = match own {
                // SAFETY: as below.
                Some(cell) => unsafe { (*cell).claim(slot) },
                // SAFETY: as below.
                None => unsafe { mark::claim(word, slot, 0) },
            };
            if !first {
                reg.unlink(slot);
                drop(reg.release(slot));
            }
            return first;
        }
        match own {
            // SAFETY: the object is alive, per the caller.
            Some(cell) => unsafe { (*cell).set(slot) },
            // SAFETY: the entry's handle keeps the allocation.
            None => unsafe { mark::set(word, slot) },
        }
        true
    }

    /// Register the objects `weaks` names, which are alive, under one
    /// registry borrow: how many weren't yet.
    fn enter_all(&self, weaks: Vec<WeakObject>) -> usize {
        if weaks.is_empty() {
            return 0;
        }
        let mut added = 0;
        {
            let mut reg = self.reg.borrow_mut();
            for weak in weaks {
                // SAFETY: the caller's.
                added += usize::from(unsafe { self.enter(&mut reg, weak) });
            }
        }
        serial_add(&self.tracked_count, added);
        serial_add(&self.tracked_version, 1);
        added
    }

    /// Register the young lists and dicts still alive under one registry
    /// borrow, keeping the list's allocation for the next generation of
    /// young.
    fn flush_newborn(&self) {
        let Ok(mut young) = self.newborn[YOUNG as usize].try_borrow_mut() else {
            return;
        };
        if young.is_empty() {
            return;
        }
        let mut added = 0;
        {
            let mut reg = self.reg.borrow_mut();
            for n in young.drain(..) {
                let dead = n.is_dead();
                let weak = n.into_weak();
                // SAFETY: the handle keeps the allocation.
                if !dead && unsafe { mark::get(weak.weak_count_word()) }.is_none() {
                    // SAFETY: the object is alive (counted above, and nothing
                    // has run since).
                    unsafe { self.enter(&mut reg, weak) };
                    added += 1;
                }
            }
        }
        if added > 0 {
            serial_add(&self.tracked_count, added);
            serial_add(&self.tracked_version, 1);
        }
    }

    /// Drop the registry entry of an instance, a function or a generator
    /// that is dying (from its `Drop`, with its `gc_slot` and address), if
    /// the registry is free to change: its weak handle otherwise keeps the
    /// object's allocation alive until a collection of its generation prunes
    /// it (CPython unlinks a dying object from its GC list at once). A busy
    /// registry (a collection is releasing garbage) is left as it is; that
    /// collection prunes the entry.
    fn forget_instance(&self, slot: u32, addr: usize) {
        // SAFETY: nothing runs code while the views live (a removal only
        // unlinks the entry; its handle is released after).
        let weak = match unsafe { (self.reg.peek_mut(), self.counts.peek_mut()) } {
            (Some(reg), Some(counts)) => self.forget_instance_in(reg, counts, slot, addr),
            // (Shared cells, or a busy registry the guards then refuse.)
            _ => match (self.reg.try_borrow_mut(), self.counts.try_borrow_mut()) {
                (Ok(mut reg), Ok(mut counts)) => {
                    self.forget_instance_in(&mut reg, &mut counts, slot, addr)
                }
                _ => return,
            },
        };
        if weak.is_some() {
            serial_add(&self.tracked_count, usize::MAX);
            serial_add(&self.tracked_version, 1);
        }
        drop(weak);
    }

    /// [`Self::forget_instance`] under the registry and count borrows:
    /// the entry's handle, if it was the instance's.
    fn forget_instance_in(
        &self,
        reg: &mut Registry,
        counts: &mut [usize; N_GENERATIONS],
        slot: u32,
        addr: usize,
    ) -> Option<WeakObject> {
        let e = reg.slab.get(slot as usize)?;
        if e.obj().is_none_or(|w| w.addr() != addr) || e.gen == GEN_FROZEN {
            return None;
        }
        let weak = reg.remove(slot);
        // (As `untrack_slot` accounts it.)
        counts[0] = counts[0].saturating_sub(1);
        self.sync_gen0_gauge(counts[0], None);
        weak
    }

    /// See [`let_go`]: the place among the newborn that `m` names given up,
    /// if it's the place of the container whose weak count is `word`.
    ///
    /// # Safety
    ///
    /// The bias holds, and `word`'s allocation exists.
    #[inline(always)]
    unsafe fn give_up_newborn(&self, word: *const AtomicUsize, m: u32) -> bool {
        let at = (m - NEWBORN) as usize;
        let (list, pos) = (at / NEWBORN_ROOM as usize, at % NEWBORN_ROOM as usize);
        // SAFETY: as in `adopt`; a member's handle keeps its allocation.
        unsafe {
            let items = &mut *self.newborn.get_unchecked(list).as_ptr();
            let n = items.len();
            let p = items.as_mut_ptr();
            if pos >= n || (*p.add(pos)).weak_word() != word {
                return false;
            }
            let moved = p.add(n - 1).read();
            items.set_len(n - 1);
            if pos != n - 1 {
                p.add(pos).write(moved);
                let word = &*moved.weak_word();
                let w = word.load(Ordering::Relaxed);
                // (One put there with no mark stays without.)
                if (w >> 32) > NEWBORN as usize {
                    word.store(
                        (w & u32::MAX as usize) | ((m as usize + 1) << 32),
                        Ordering::Relaxed,
                    );
                }
            }
        }
        if list == YOUNG as usize {
            self.uncount_young();
        }
        true
    }

    /// See [`let_go`]: the registry entry `slot` dropped, if it's the entry
    /// of the object whose weak count is `word` and the registry is free to
    /// change.
    #[inline(never)]
    fn give_up_entry(&self, word: *const AtomicUsize, slot: u32) -> bool {
        // SAFETY: nothing runs code while the views live.
        unsafe {
            let (Some(reg), Some(counts)) = (self.reg.peek_mut(), self.counts.peek_mut()) else {
                return false;
            };
            let Some(e) = reg.slab.get(slot as usize) else {
                return false;
            };
            if e.weak == 0 || e.weak_count_word() != word || e.gen == GEN_FROZEN {
                return false;
            }
            reg.unlink(slot);
            // (The handle's count is the caller's to take off.)
            std::mem::forget(reg.release(slot));
            // (As `untrack_slot` accounts it.)
            counts[0] = counts[0].saturating_sub(1);
            self.sync_gen0_gauge(counts[0], None);
        }
        serial_add(&self.tracked_count, usize::MAX);
        serial_add(&self.tracked_version, 1);
        true
    }

    /// Stop tracking `obj`. Backs the explicit `gc._untrack(obj)` extension
    /// and the C-API `PyObject_GC_UnTrack`.
    pub fn untrack(&self, obj: &Object) {
        if let Some(place) = intrusive_slot(obj) {
            // (One that records no place is held nowhere.)
            if place.is_young() {
                self.leave_young_set(obj);
            } else if place.is_registered() {
                self.untrack_slot(place.get());
            }
            return;
        }
        let slot = self.reg.borrow().slot_of(obj);
        match slot {
            Some(slot) => self.untrack_slot(slot),
            None => self.leave_newborn(obj),
        }
    }

    /// Remove the entry at `slot`, accounting it as a deallocation.
    fn untrack_slot(&self, slot: u32) {
        // SAFETY (both views): nothing runs code while they live.
        let weak = match unsafe { self.reg.peek_mut() } {
            Some(reg) => reg.remove(slot),
            None => self.reg.borrow_mut().remove(slot),
        };
        let uncount = |counts: &mut [usize; N_GENERATIONS]| {
            counts[0] = counts[0].saturating_sub(1);
            self.sync_gen0_gauge(counts[0], None);
        };
        match unsafe { self.counts.peek_mut() } {
            Some(counts) => uncount(counts),
            None => uncount(&mut self.counts.borrow_mut()),
        }
        drop(weak);
        serial_add(&self.tracked_count, usize::MAX);
        serial_add(&self.tracked_version, 1);
    }

    /// Drop the entries of objects that have died from generation `gen`;
    /// `budget` caps how many entries are examined, starting at `start`
    /// (wrapping). Returns how many were dropped and where the
    /// examination stopped.
    fn prune_dead_in(
        reg: &mut Registry,
        gen: usize,
        start: usize,
        budget: usize,
    ) -> (usize, usize) {
        let mut removed = 0;
        let mut i = if start < reg.gens[gen].len() {
            start
        } else {
            0
        };
        let mut examined = 0;
        while examined < budget && i < reg.gens[gen].len() {
            examined += 1;
            let slot = reg.gens[gen][i];
            if reg.list_entry(slot).strong_count() == 0 {
                // (The swap brings the list's last member to `i`.)
                drop(reg.remove(slot));
                removed += 1;
            } else {
                i += 1;
            }
        }
        (removed, i)
    }

    /// Drop the dead young entries, plus a slice of `budget` entries of the
    /// older generations' (whose dead are added to `old_deaths`). Returns
    /// the young generation's population, which is its live one when it's
    /// `wanted` or more. (Below that no collection is due, whatever died: a
    /// slice of the young generation, going around it, is examined then.
    /// All of it each time would examine every survivor again and again
    /// while a program that finds no garbage waits for more of them.)
    ///
    /// Nearly every object takes its entry out as it dies, so a prune that
    /// finds few dead halves the next one's slices, down to a sixty-fourth,
    /// and leaves the young generation at that; one that finds many goes
    /// back to whole ones. (The entries are scattered over the heap:
    /// examining thousands for each threshold's worth of allocations was a
    /// third of the time of a program that keeps a large structure.)
    fn prune(&self, wanted: usize, budget: usize) -> usize {
        let shift = self.prune_shift.load(Ordering::Relaxed);
        let budget = budget >> shift;
        let (removed, live) = {
            let mut reg = self.reg.borrow_mut();
            let mut removed = 0;
            if reg.gens[0].len() < wanted || shift == MAX_PRUNE_SHIFT {
                let from = self.young_prune_cursor.load(Ordering::Relaxed);
                let (r, stop) = Self::prune_dead_in(&mut reg, 0, from, budget);
                self.young_prune_cursor.store(stop, Ordering::Relaxed);
                removed += r;
            } else {
                removed += Self::prune_dead_in(&mut reg, 0, 0, usize::MAX).0;
            }
            // The older generations, a slice at a time: the cursor runs
            // over gen 1 then gen 2 as one sequence.
            let cursor = self.old_prune_cursor.load(Ordering::Relaxed);
            let n1 = reg.gens[1].len();
            let (g, start) = if cursor < n1 {
                (1, cursor)
            } else {
                (2, cursor - n1)
            };
            let (r, stop) = Self::prune_dead_in(&mut reg, g, start, budget);
            removed += r;
            self.old_deaths.fetch_add(r, Ordering::Relaxed);
            let next = if stop >= reg.gens[g].len() {
                if g == 1 {
                    reg.gens[1].len()
                } else {
                    0
                }
            } else if g == 1 {
                stop
            } else {
                reg.gens[1].len() + stop
            };
            self.old_prune_cursor.store(next, Ordering::Relaxed);
            (removed, reg.gens[0].len())
        };
        self.prune_shift.store(
            if removed > budget / 8 {
                0
            } else {
                (shift + 1).min(MAX_PRUNE_SHIFT)
            },
            Ordering::Relaxed,
        );
        if removed > 0 {
            self.tracked_count.fetch_sub(
                removed.min(self.tracked_count.load(Ordering::Acquire)),
                Ordering::AcqRel,
            );
            serial_add(&self.tracked_version, 1);
        }
        live
    }

    /// Whether `obj` is registered.
    pub fn is_tracked_obj(&self, obj: &Object) -> bool {
        self.reg.borrow().slot_of(obj).is_some()
    }

    /// [`Self::is_tracked_obj`] for an object that may be young (an
    /// instance, function, generator, list or dict).
    pub fn is_tracked_instance(&self, obj: &Object) -> bool {
        self.is_tracked_obj(obj) || self.is_young(obj)
    }

    /// Snapshot every live tracked object that still carries an unrun
    /// `__del__`. The interpreter's shutdown pass walks this list to
    /// finalize objects that are still alive at exit; it claims each one
    /// through [`Self::claim_finalizer`], so each `__del__` runs at most
    /// once.
    pub fn finalization_candidates(&self) -> Vec<Object> {
        self.flush_young();
        let reg = self.reg.borrow();
        let mut out = Vec::new();
        let lists = reg.gens.iter().chain(std::iter::once(&reg.frozen));
        for &slot in lists.flatten() {
            let e = reg.entry(slot);
            // A finalizer already queued by a collection (but not yet
            // drained) must not be listed again.
            if !e.may_have_finalizer() {
                continue;
            }
            if e.has(F_FINALIZED) || e.has(F_QUEUED) {
                continue;
            }
            if let Some(obj) = e.obj().and_then(|w| w.upgrade()) {
                if has_finalizer(&obj) {
                    out.push(obj);
                }
            }
        }
        out
    }

    /// Number of tracked objects in each generation.
    pub fn counts(&self) -> [usize; N_GENERATIONS] {
        // A deferred container is an allocation an eagerly-tracking build
        // would have counted, so report it as one: drop the ones that have
        // died, then add those still live. `gc.get_count()` and
        // `_testinternalcapi.get_tracked_heap_size()` then read exactly as
        // they would have (`test_gc.test_heap_size`).
        self.sweep_deferred_from(false, true);
        let mut counts = *self.counts.borrow();
        counts[0] = [DEFERRED, AGED]
            .iter()
            .map(|&list| self.newborn[list as usize].borrow().len())
            .fold(counts[0], usize::saturating_add);
        counts
    }

    pub fn thresholds(&self) -> [usize; N_GENERATIONS] {
        *self.thresholds.borrow()
    }

    pub fn set_thresholds(&self, t: [usize; N_GENERATIONS]) {
        self.idle_collections.store(0, Ordering::Relaxed);
        *self.thresholds.borrow_mut() = t;
        self.sync_gen0_gauge(self.counts.borrow()[0], Some(t[0]));
    }

    pub fn enable(&self) {
        self.enabled.store(true, Ordering::Release);
    }

    pub fn disable(&self) {
        self.enabled.store(false, Ordering::Release);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn bump_count(&self, gen: usize) {
        let mut counts = self.counts.borrow_mut();
        counts[gen] = counts[gen].saturating_add(1);
        if gen == 0 {
            self.sync_gen0_gauge(counts[0], None);
        }
    }

    /// Account one gen-0 allocation and, on crossing `threshold0`,
    /// schedule the automatic collection for the next safe point — not
    /// every allocation site polls `maybe_auto_collect` itself
    /// (`MAKE_FUNCTION`, `list(it)`, …).
    fn note_gen0_alloc(&self) {
        // SAFETY: nothing runs while the counts are updated.
        match unsafe { self.counts.peek_mut() } {
            Some(counts) => {
                counts[0] = counts[0].saturating_add(1);
                self.sync_gen0_gauge(counts[0], None);
            }
            None => self.bump_count(0),
        }
        let gauge = self.gen0_gauge.load(Ordering::Relaxed);
        let threshold = gauge & 0xffff_ffff;
        if threshold != 0 && (gauge >> 32) == threshold && self.is_enabled() {
            crate::hot_gates::set(crate::hot_gates::GC_DUE);
        }
    }

    /// [`Self::note_gen0_alloc`] of `n` allocations at once.
    fn note_gen0_allocs(&self, n: usize) {
        let before = {
            let mut counts = self.counts.borrow_mut();
            let before = counts[0];
            counts[0] = counts[0].saturating_add(n);
            self.sync_gen0_gauge(counts[0], None);
            before
        };
        let gauge = self.gen0_gauge.load(Ordering::Relaxed);
        let threshold = (gauge & 0xffff_ffff) as usize;
        let now = (gauge >> 32) as usize;
        if threshold != 0 && before < threshold && now >= threshold && self.is_enabled() {
            crate::hot_gates::set(crate::hot_gates::GC_DUE);
        }
    }

    /// Republish the gen-0 gauge after a write to `counts[0]` or
    /// `thresholds[0]` (see the field docs).
    #[inline]
    fn sync_gen0_gauge(&self, count: usize, threshold: Option<usize>) {
        let th = match threshold {
            Some(t) => t as u64,
            None => self.gen0_gauge.load(Ordering::Relaxed) & 0xffff_ffff,
        };
        self.gen0_gauge
            .store(((count as u64) << 32) | th, Ordering::Relaxed);
    }

    /// Whether the next [`Self::maybe_auto_collect`] would consider a
    /// collection (the young-generation counter has reached its
    /// threshold). Lets an allocation site that cannot run finalizers
    /// hand the allocation to one that can.
    pub fn auto_collect_due(&self) -> bool {
        if !self.is_enabled() || self.collecting.load(Ordering::Acquire) {
            return false;
        }
        let gauge = self.gen0_gauge.load(Ordering::Relaxed);
        let threshold = gauge & 0xffff_ffff;
        threshold != 0 && (gauge >> 32) >= threshold
    }

    /// Threshold-driven automatic collection (CPython's `gc_alloc`
    /// path): when the gen-0 counter passes `threshold0`, collect the
    /// *oldest* generation whose own counter has also passed its
    /// threshold. Returns whether a collection ran. Callers must be at a
    /// safe point (no outstanding container borrows).
    ///
    /// CPython's counter is allocations *minus deallocations* of tracked
    /// objects. Deaths aren't counted as they happen here, so the counter
    /// is corrected when it trips: the dead young entries are pruned, a
    /// slice of the older generations is pruned and its dead credited, and
    /// the count restarts from the survivors less those deaths, unless
    /// that alone makes up half the threshold. (A loop that builds a
    /// structure and drops the previous one thus seldom collects, as in
    /// CPython; the pruning costs a few steps per allocation.)
    pub fn maybe_auto_collect(&self) -> bool {
        // (The gauge settles the common answer, not due yet, from one
        // load: no borrow of the counts or thresholds.)
        if !self.auto_collect_due() {
            return false;
        }
        // How many collections in a row have found nothing (see `wanted`
        // below).
        let idle = self.idle_collections.load(Ordering::Relaxed).min(MAX_IDLE);
        let (due, eligible, threshold0) = {
            let counts = self.counts.borrow();
            let thresholds = self.thresholds.borrow();
            if thresholds[0] == 0 {
                return false;
            }
            // The older generations' turn comes later too while collections
            // find nothing: each idle one doubles the young collections the
            // next older one waits for, up to eight times the threshold (an
            // older collection rescans every survivor promoted since the
            // last, so a program whose objects live on, as a pending task
            // tree does, pays for it again and again). Past that, each young
            // collection covers twice the allocations (see `wanted`), so
            // half as many keep the older ones' period where it got to.
            let older_shift = if idle <= 3 { idle } else { 6 - idle };
            let mut gen = 0;
            if counts[1] + 1 >= thresholds[1].saturating_mul(1 << older_shift) {
                gen = 1;
                // (A full collection waits until those that joined the oldest
                // generation since the last make up a quarter of it, as
                // CPython's did before it collected in increments: what a
                // structure costs while it grows stays in proportion to its
                // size.)
                if counts[2] + 1 >= thresholds[2]
                    && self.promoted.load(Ordering::Relaxed) >= self.oldest() / 4
                {
                    gen = 2;
                }
            }
            (counts[0] >= thresholds[0], gen, thresholds[0])
        };
        if !due || self.observed_span.load(Ordering::Acquire) {
            return false;
        }
        // The garbage whose finalizers just ran is young (see
        // `Self::after_finalizers`).
        let again = self
            .again
            .compare_exchange(AGAIN_DUE, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if again {
            self.collect_automatically(0);
            return true;
        }
        crate::memory_tick();
        // A program whose young collections keep finding no cycles (its
        // objects die by reference count, or live on) collects less often:
        // each idle one doubles the survivors the next waits for, up to
        // [`MAX_IDLE`] doublings, and any that reclaims something resets the
        // pace, as does an explicit collection.
        let wanted = if eligible == 0 {
            (threshold0 / 2) << idle
        } else {
            threshold0 / 2
        };
        // The older objects found dead (a slice of the older generations
        // sized to the threshold, so a program that frees what it
        // allocates is seen to) offset the young survivors. Deaths beyond
        // the survivors are dropped, as CPython's count never goes below
        // zero.
        let young_sets = self.young_live();
        let young = self.prune(
            wanted.saturating_sub(young_sets),
            OLD_PRUNE_BUDGET.max(threshold0.saturating_mul(2)),
        );
        let survivors = young + young_sets;
        let deaths = self.old_deaths.load(Ordering::Relaxed).min(survivors);
        self.old_deaths.store(deaths, Ordering::Relaxed);
        let live = survivors - deaths;
        if live < wanted {
            // The count trips again once the survivors could reach `wanted`
            // (it must restart below the threshold to trip at all).
            let restart = if live < threshold0 {
                live
            } else {
                threshold0.saturating_sub(wanted - live)
            };
            let mut counts = self.counts.borrow_mut();
            counts[0] = restart;
            self.sync_gen0_gauge(restart, None);
            return false;
        }
        let collected = self.collect_automatically(eligible);
        if collected == 0 && self.again.load(Ordering::Acquire) != AGAIN_QUEUED {
            self.idle_collections.fetch_add(1, Ordering::Relaxed);
        } else {
            self.idle_collections.store(0, Ordering::Relaxed);
        }
        true
    }

    /// An automatic collection of generations `0..=eligible`: a single pass
    /// (see `collect_impl`'s `exact` discussion), with whatever observes
    /// collections around it. Returns how many objects it reclaimed.
    fn collect_automatically(&self, eligible: usize) -> usize {
        match crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: this thread's interpreter. Every poll is at a safe
            // point where the caller goes on to run Python code (the
            // finalizers this collection queues).
            Some(interp) => unsafe { (*interp).automatic_collection(eligible) },
            None => self.collect_impl(eligible, false),
        }
    }

    /// The finalizers that a collection queued have run: what they left as
    /// garbage is freed by a young collection at the next safe point, as
    /// CPython's collection goes on to free it. (It would otherwise grow old
    /// with the survivors, and wait for a collection of their generation.)
    pub(crate) fn after_finalizers(&self) {
        if self
            .again
            .compare_exchange(AGAIN_QUEUED, AGAIN_DUE, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let threshold = self.thresholds.borrow()[0];
        if threshold == 0 || !self.is_enabled() {
            return;
        }
        let mut counts = self.counts.borrow_mut();
        counts[0] = counts[0].max(threshold);
        self.sync_gen0_gauge(counts[0], None);
        drop(counts);
        crate::hot_gates::set(crate::hot_gates::GC_DUE);
    }

    /// Total population (across all generations + frozen).
    pub fn population(&self) -> usize {
        self.flush_young();
        self.reg.borrow().len()
    }

    /// Snapshot all live tracked objects. Used by
    /// `gc.get_objects(generation=...)`.
    pub fn snapshot(&self, generation: Option<usize>) -> Vec<Object> {
        // `gc.get_objects()` enumerates every container CPython tracks,
        // including the all-scalar ones whose tracking we defer.
        self.promote_all_deferred();
        let reg = self.reg.borrow();
        let mut out = Vec::new();
        let mut push = |s: &u32| {
            out.extend(reg.entry(*s).obj().and_then(|w| w.upgrade()));
        };
        match generation {
            Some(g) if g < N_GENERATIONS => reg.gens[g].iter().for_each(&mut push),
            _ => reg.gens.iter().for_each(|g| g.iter().for_each(&mut push)),
        }
        if generation.is_none() {
            reg.frozen.iter().for_each(&mut push);
        }
        out
    }

    /// `gc.freeze()` — mark every currently-tracked object as
    /// frozen so it is ignored by future collections.
    pub fn freeze_all(&self) {
        self.flush_young();
        let mut reg = self.reg.borrow_mut();
        for g in 0..N_GENERATIONS {
            for slot in std::mem::take(&mut reg.gens[g]) {
                let pos = reg.frozen.len() as u32;
                let e = &mut reg.slab[slot as usize];
                e.gen = GEN_FROZEN;
                e.pos = pos;
                reg.frozen.push(slot);
            }
        }
        self.tracked_version.fetch_add(1, Ordering::AcqRel);
    }

    /// `gc.unfreeze()` — move every frozen object back to
    /// generation 0.
    pub fn unfreeze_all(&self) {
        let mut reg = self.reg.borrow_mut();
        for slot in std::mem::take(&mut reg.frozen) {
            let pos = reg.gens[0].len() as u32;
            let e = &mut reg.slab[slot as usize];
            e.gen = 0;
            e.pos = pos;
            reg.gens[0].push(slot);
        }
        self.tracked_version.fetch_add(1, Ordering::AcqRel);
    }

    pub fn freeze_count(&self) -> usize {
        self.reg.borrow().frozen.len()
    }

    /// Collect generations `0..=upto`. Returns the number of
    /// objects reclaimed.
    ///
    /// Runs regardless of `gc.isenabled()`: CPython's `gc.disable()` only
    /// suppresses the *automatic*, threshold-driven collections (see
    /// [`Self::maybe_auto_collect`]); an explicit `gc.collect()` always runs a
    /// full sweep. The re-entrancy guard still applies — a collection
    /// triggered from inside a collection is a no-op.
    pub fn collect(&self, upto: usize) -> usize {
        crate::free_loop::forget();
        // (Someone wants garbage found: the automatic pace starts over.)
        self.idle_collections.store(0, Ordering::Relaxed);
        self.collect_impl(upto, true)
    }

    /// One automatic collection's single pass (see
    /// [`Self::maybe_auto_collect`]).
    pub(crate) fn collect_automatic_pass(&self, gen: usize) -> usize {
        self.collect_impl(gen, false)
    }

    /// Claim the span of a collection's Python code (its callbacks and
    /// finalizers), returning whether this call did: nested in another's
    /// span, it isn't this call's to end.
    pub(crate) fn enter_observed_span(&self) -> bool {
        !self.observed_span.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn exit_observed_span(&self) {
        self.observed_span.store(false, Ordering::Release);
        // (Allocations meanwhile may have made a collection due, which
        // none could start.)
        if self.auto_collect_due() {
            crate::hot_gates::set(crate::hot_gates::GC_DUE);
        }
    }

    /// Whether a collection's Python code is running: `gc.collect()` does
    /// nothing then, and an allocation starts no collection.
    pub(crate) fn in_observed_span(&self) -> bool {
        self.observed_span.load(Ordering::Acquire)
    }

    /// Run the cycle collector's mark phase across all generations and fire
    /// the weakref callbacks of every unreachable, non-finalizable object,
    /// *without* the destructive teardown of a real collection. See
    /// [`Self::collect_generation`]'s `weakref_only` discussion.
    pub fn fire_dead_weakrefs(&self) {
        let mut world = crate::world::stop(crate::world::A_WHILE);
        if world.is_none() {
            return;
        }
        self.flush_young();
        self.sweep_deferred_from(false, true);
        if self
            .collecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        self.collect_generation(N_GENERATIONS - 1, true, &mut world);
        self.collecting.store(false, Ordering::Release);
    }

    /// How many objects the oldest generation holds.
    fn oldest(&self) -> usize {
        self.reg
            .try_borrow()
            .map_or(0, |reg| reg.gens[N_GENERATIONS - 1].len())
    }

    /// Shared collection body. `exact` selects between the two cost/precision
    /// profiles:
    ///
    /// * `true` — an explicit `gc.collect()`: iterate the mark-sweep to a
    ///   fixpoint, reproducing CPython's "one call reclaims all current
    ///   cyclic garbage" guarantee that `test_gc`'s exact-count assertions
    ///   depend on.
    /// * `false` — a threshold-driven automatic young collection: a single
    ///   pass (leftover garbage waits for the next trigger), keeping the
    ///   per-allocation cost flat.
    fn collect_impl(&self, upto: usize, exact: bool) -> usize {
        // No other thread may move a reference meanwhile.
        let patience = if exact {
            crate::world::LONG
        } else {
            crate::world::A_WHILE
        };
        let Some(world) = crate::world::stop(patience) else {
            // (The count starts over, for the next to come as late.)
            let mut counts = self.counts.borrow_mut();
            counts[0] = 0;
            self.sync_gen0_gauge(0, None);
            return 0;
        };
        let mut world = Some(world);
        crate::types::drop_old_tables();
        self.old_deaths.store(0, Ordering::Relaxed);
        // Promote any deferred container that can now anchor a cycle, so
        // the mark phase sees the whole candidate population (the old
        // deferrals only for the older generations). Before the
        // re-entrancy claim: promotion calls `track_now`.
        self.flush_young();
        self.sweep_deferred_from(false, upto >= 1);
        // Atomic claim: overlapping collections over the shared heap would
        // subtract the same internal edges twice.
        if self
            .collecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return 0;
        }
        // Drop this thread's parked C-dropped clones before seeding
        // reachability: each inflates its object's strong count, which the
        // mark phase reads as an external root. Not while an extension frame
        // is live on this thread: a queued clone may back a body pointer C
        // still borrows.
        if !crate::vm_singletons::cext_call_active() {
            drop(crate::vm_singletons::drain_pending_cext_drops());
        }
        let gen = upto.min(N_GENERATIONS - 1);
        // Reachability is seeded from strong counts, so a transient
        // Rust-side reference can make a dead object — and everything
        // reachable only through it — look live for a single pass.
        // Repeating until a pass collects nothing (exact only) reclaims
        // all current cyclic garbage, as CPython's one call does.
        let passes = if exact { MAX_COLLECT_PASSES } else { 1 };
        let oldest = self.oldest();
        let mut collected = 0usize;
        for _ in 0..passes {
            // (What a pass releases runs beside the other threads.)
            if world.is_none() {
                world = crate::world::stop(patience);
                if world.is_none() {
                    break;
                }
            }
            let n = self.collect_generation(gen, false, &mut world);
            collected += n;
            if n == 0 {
                break;
            }
        }
        self.promoted.store(
            if gen + 1 < N_GENERATIONS {
                self.promoted.load(Ordering::Relaxed) + self.oldest().saturating_sub(oldest)
            } else {
                0
            },
            Ordering::Relaxed,
        );
        {
            let mut stats = self.stats.borrow_mut();
            stats[gen].collections = stats[gen].collections.saturating_add(1);
            stats[gen].collected = stats[gen].collected.saturating_add(collected as u64);
        }
        {
            // CPython resets the counters of every collected generation and
            // credits one "tick" to the next older one — that tick is what
            // eventually promotes a gen-1 / gen-2 collection.
            let mut counts = self.counts.borrow_mut();
            for c in counts.iter_mut().take(gen + 1) {
                *c = 0;
            }
            if gen + 1 < N_GENERATIONS {
                counts[gen + 1] = counts[gen + 1].saturating_add(1);
            }
            self.sync_gen0_gauge(counts[0], None);
        }
        self.collecting.store(false, Ordering::Release);
        // Referents without a death hook (see `weakref_registry`) are
        // noticed here.
        crate::weakref_registry::sweep_dead_targets(gen + 1 == N_GENERATIONS);
        crate::weakref_registry::maybe_rebuild_filters();
        collected
    }

    /// Collect a specific generation. Used by [`Self::collect`].
    ///
    /// `weakref_only` runs the identical mark phase but stops once the
    /// unreachable set is known: it fires the weakref callbacks of the dead,
    /// non-finalizable objects and returns *without* running finalizers,
    /// clearing fields or rebuilding generations. It is used from a
    /// blocking `Thread.join` to fire a dead `ThreadPoolExecutor`'s
    /// `weakref_cb` without the destructive teardown of a full collection
    /// (RFC 0040: `test_shutdown`).
    ///
    /// `world` is what keeps the other threads still, given up once nothing
    /// more of theirs is looked at.
    fn collect_generation(
        &self,
        gen: usize,
        weakref_only: bool,
        world: &mut Option<crate::world::Stopped>,
    ) -> usize {
        let Some(hooks) = c_hooks() else {
            return self.collect_candidates(gen, weakref_only, world);
        };
        let mut collected = 0;
        (hooks.scope)(&mut || collected = self.collect_candidates(gen, weakref_only, world));
        collected
    }

    /// [`Self::collect_generation`], with C's code able to run.
    fn collect_candidates(
        &self,
        gen: usize,
        weakref_only: bool,
        world: &mut Option<crate::world::Stopped>,
    ) -> usize {
        let gen = gen.min(N_GENERATIONS - 1);
        // Phase 1: the live entries of this generation and the younger ones
        // are the candidates. Entries whose object died are dropped on the
        // way. The candidates are the generation lists themselves, and
        // their marking state is an array beside them (CPython's lives in
        // the object's header): the collection takes no reference and makes
        // no copy per candidate.
        let nodes = self.candidates(gen);
        if nodes.refs.is_empty() {
            return 0;
        }
        // Temporary candidates, and their positions by id.
        let mut temps: Vec<Temp> = Vec::new();

        // The registry can't change while the mark phase reads it: no code
        // runs, and a dying object's own removal finds it busy.
        let reg = self.reg.borrow();
        let finder = Finder::new(&reg, &nodes);
        let lists = &reg.gens[..=gen];

        // Phase 2: one walk over the candidates promotes the untracked nodes
        // reachable from them to temporary candidates for this pass only,
        // and tallies every candidate's internal references (self-references
        // included) into its `gc_refs`, negated. CPython GC-tracks
        // iterators, tuples, frames, tracebacks, cells, bound methods and
        // descriptor wrappers; we keep them off the books for speed and
        // discover the ones a cycle actually routes through here, so their
        // internal edges are accounted. A temporary is a candidate from its
        // first edge on, so each of its edges is tallied too. Temporaries
        // take part in the mark walk but are never reclaimed or tracked.
        //
        // The walk also records each candidate's edges to candidates (a
        // node per registered candidate, in list order, then one per
        // temporary), so marking what is reachable follows those instead of
        // walking every object a second time.
        let n_cands: usize = lists.iter().map(Vec::len).sum();
        debug_assert_eq!(nodes.refs.len(), n_cands);
        let hooks = c_hooks();
        let mut found: Vec<Found> = Vec::new();
        let mut edges: Vec<u32> = Vec::with_capacity(n_cands * 4);
        let mut starts: Vec<u32> = Vec::with_capacity(n_cands + n_cands / 2 + 1);
        // Walk `node`, whose references are those that C has over its strong
        // count (what the walk returns) and that count.
        let tally = |node: CChild<'_>,
                     temps: &mut Vec<Temp>,
                     found: &mut Vec<Found>,
                     edges: &mut Vec<u32>|
         -> i32 {
            let mut walk = Tally {
                reg: &reg,
                nodes: &nodes,
                finder: &finder,
                temps: &temps[..],
                found: &mut *found,
                edges: &mut *edges,
                parent_is_iter: matches!(node, CChild::Vm(Object::Iter(_))),
                parent_is_frame: matches!(node, CChild::Vm(Object::Frame(_))),
                depth: 0,
                hooks,
                extra: 0,
            };
            match (node, hooks) {
                (CChild::Vm(obj), _) => traverse_collected(obj, &mut walk),
                (CChild::C(p), Some(hooks)) => (hooks.children)(p, &mut |c| walk.c_edge(c)),
                (CChild::C(_), None) => {}
            }
            let extra = walk.extra.min(1 << 20) as i32;
            // (One entry per edge: a node reached twice is promoted once and
            // tallied twice.)
            for child in found.drain(..) {
                let known = match &child {
                    Found::Vm(child) => finder.find(child),
                    Found::C(p) => {
                        let structs = finder.structs.borrow();
                        let at = structs.get(&(*p as ObjectId)).copied();
                        at.map(|i| i as u32 | TEMP_BIT)
                    }
                };
                let i = match known {
                    Some(i) if i & TEMP_BIT != 0 => (i & !TEMP_BIT) as usize,
                    Some(s) => {
                        let k = nodes.node(reg.entry(s));
                        let r = nodes.refs_at(k);
                        r.set(r.get().wrapping_sub(1));
                        edges.push(k as u32);
                        continue;
                    }
                    None => {
                        let (obj, c) = match child {
                            Found::Vm(child) => {
                                finder.add_temp(&child, temps.len());
                                (child, 0)
                            }
                            Found::C(p) => {
                                assert!(
                                    temps.len() < TEMP_BIT as usize,
                                    "collector registry overflow"
                                );
                                let mut structs = finder.structs.borrow_mut();
                                structs.insert(p as ObjectId, temps.len());
                                (Object::None, p)
                            }
                        };
                        temps.push(Temp {
                            obj,
                            c,
                            gc_refs: std::cell::Cell::new(0),
                            reached: std::cell::Cell::new(false),
                        });
                        temps.len() - 1
                    }
                };
                let t = &temps[i];
                t.gc_refs.set(t.gc_refs.get() - 1);
                edges.push(i as u32 | TEMP_BIT);
            }
            extra
        };
        for &slot in lists.iter().flatten() {
            let e = reg.list_entry(slot);
            let k = starts.len();
            debug_assert_eq!(nodes.node(e), k);
            starts.push(edges.len() as u32);
            let Some(w) = e.obj() else { continue };
            // (Without the GIL one may have died since.)
            if e.strong_count() == 0 {
                continue;
            }
            // (A list or dict of numbers and strings has no edges.)
            if holds_only_scalars(&w) {
                continue;
            }
            // SAFETY: the object is alive (counted above), and the mark walk
            // runs no code that could release it (see `traverse_collected`).
            unsafe {
                w.with_live(|obj| {
                    let extra = tally(CChild::Vm(obj), &mut temps, &mut found, &mut edges);
                    if extra != 0 {
                        let r = nodes.refs_at(k);
                        r.set(r.get().saturating_add(extra));
                    }
                });
            }
        }
        let n_real = starts.len();
        let mut scanned = 0;
        while scanned < temps.len() {
            starts.push(edges.len() as u32);
            // SAFETY: a copy that is never dropped, of an object `temps`
            // owns until the collection ends (a push may move the `Object`
            // itself, never its payload).
            let obj = std::mem::ManuallyDrop::new(unsafe {
                std::ptr::read(&raw const temps[scanned].obj)
            });
            let node = match temps[scanned].c {
                0 => CChild::Vm(&obj),
                p => CChild::C(p),
            };
            let extra = tally(node, &mut temps, &mut found, &mut edges);
            let t = &temps[scanned];
            t.gc_refs.set(t.gc_refs.get() + i64::from(extra));
            scanned += 1;
        }
        starts.push(edges.len() as u32);
        // (Every edge is recorded: no code may find a mark that isn't a
        // registry slot.)
        finder.finish(&temps);
        let graph = Graph {
            nodes: &nodes,
            temps: &temps,
            edges: &edges,
            starts: &starts,
            n_real,
        };

        // Phase 3: a candidate's outer refcount was there before the walk. A
        // temporary's is read after the walk (an iterator synthesises a
        // fresh wrapper for its buffer on each traverse, alive only during
        // the visit), less the one reference it holds of its own.
        // (Each node is pushed at most once, as it is marked.)
        let mut grey: Vec<u32> = Vec::with_capacity(n_real + temps.len());
        // Phase 4: anything referenced from outside is reachable: its count
        // above zero says so. One with no edges has nothing to pass on.
        for k in 0..n_real {
            if nodes.refs_at(k).get() > 0 {
                nodes.count_reached();
                if graph.has_edges(k) {
                    grey.push(k as u32);
                }
            }
        }
        for (i, t) in temps.iter().enumerate() {
            let refs = match (t.c, hooks) {
                (0, _) => strong_count_for(&t.obj) as i64 - 1,
                (p, Some(hooks)) => (hooks.refs)(p) as i64,
                (_, None) => 1,
            };
            t.gc_refs.set(refs + t.gc_refs.get());
            if t.gc_refs.get() > 0 {
                t.reached.set(true);
                grey.push(i as u32 | TEMP_BIT);
            }
        }
        if root_debug() {
            let slots: Vec<u32> = lists.iter().flatten().copied().collect();
            for &g in &grey {
                if g & TEMP_BIT == 0 {
                    let w = reg.list_entry(slots[g as usize]);
                    let what = w.obj().and_then(|w| w.upgrade()).map(|o| (id_of(&o), o));
                    eprintln!(
                        "[root] node={g} gc_refs={} {}",
                        nodes.refs_at(g as usize).get(),
                        what.map_or_else(String::new, |(id, o)| {
                            format!("0x{id:x} {}", o.type_name_owned())
                        }),
                    );
                } else {
                    let t = &temps[(g & !TEMP_BIT) as usize];
                    eprintln!(
                        "[root] temp gc_refs={} {} 0x{:x}",
                        t.gc_refs.get(),
                        if t.c == 0 {
                            t.obj.type_name_owned()
                        } else {
                            "(C)".to_owned()
                        },
                        if t.c == 0 { id_of(&t.obj) } else { t.c as u64 },
                    );
                }
            }
        }
        if stats_debug() {
            let mut kinds = std::collections::BTreeMap::<String, usize>::default();
            for t in &temps {
                *kinds.entry(t.obj.type_name_owned()).or_default() += 1;
            }
            eprintln!(
                "[gc] gen={} cands={} roots={} temps={} {:?}",
                gen,
                lists.iter().map(Vec::len).sum::<usize>(),
                grey.len(),
                temps.len(),
                kinds
            );
        }
        graph.propagate(&mut grey);

        // Everything is reachable, as most often: no temporary is garbage
        // either (each was reached from a candidate), so nothing is to be
        // released and no code runs.
        if nodes.reached.get() == n_real {
            drop(reg);
            if !weakref_only {
                self.promote_all_candidates(gen);
                self.tracked_version.fetch_add(1, Ordering::AcqRel);
            }
            return 0;
        }

        // Phase 5: the candidates still unreached are unreachable cyclic
        // garbage; hold each for the rest of the collection. The entries take
        // the marks over, whose positions the releases below can change.
        let mut unreachable: Vec<(u32, Object)> = Vec::new();
        for (k, &slot) in lists.iter().flatten().enumerate() {
            let e = reg.list_entry(slot);
            let reached = nodes.refs_at(k).get() > 0;
            e.set(F_REACHED, reached);
            e.set(F_CAND, true);
            if !reached {
                if let Some(obj) = e.obj().and_then(|w| w.upgrade()) {
                    unreachable.push((slot, obj));
                }
            }
        }

        // CPython's `handle_weakrefs`: a weakref that is *itself* part of the
        // cyclic trash has its callback cleared without invocation — only
        // weakrefs rooted outside the dying subgraph observe the deaths
        // (test_callbacks_on_callback).
        // (Built only for a collection whose garbage was weakly referenced.)
        let trash_ids: std::cell::OnceCell<IdSet> = std::cell::OnceCell::new();
        let is_trash = |id: ObjectId| {
            trash_ids
                .get_or_init(|| unreachable.iter().map(|(_, o)| id_of(o)).collect())
                .contains(&id)
        };
        let wrapper_is_trash = |slot: &crate::sync::Rc<crate::weakref_registry::WeakRefSlot>| {
            slot.py_ref
                .borrow()
                .as_ref()
                .and_then(crate::sync::Weak::upgrade)
                .is_none_or(|inst| is_trash(crate::sync::Rc::as_ptr(&inst) as usize as u64))
        };
        // The weakrefs to `obj`, cleared (a lock-free probe answers for an
        // object never weakly referenced).
        let notify_clear = |obj: &Object| {
            let id = id_of(obj);
            if crate::weakref_registry::may_have_weakrefs(id) {
                crate::weakref_registry::notify_clear(id)
            } else {
                Vec::new()
            }
        };
        let pending_finalizer =
            |slot: u32, obj: &Object| has_finalizer(obj) && !reg.entry(slot).has(F_FINALIZED);

        if weakref_only {
            let mut weakref_callbacks = Vec::new();
            for (slot, obj) in &unreachable {
                if pending_finalizer(*slot, obj) {
                    continue;
                }
                for (slot, cb) in notify_clear(obj) {
                    if let Some(cb) = cb {
                        if !wrapper_is_trash(&slot) {
                            weakref_callbacks.push((slot, cb));
                        }
                    }
                }
            }
            for &slot in lists.iter().flatten() {
                reg.entry(slot).set(F_CAND | F_REACHED, false);
            }
            drop(reg);
            *world = None;
            queue_weakref_callbacks(weakref_callbacks, |_| false);
            drop(unreachable);
            return 0;
        }

        // CPython clears weakrefs to the *entire* unreachable set
        // (`handle_weakrefs`) BEFORE running any finalizer, so a weakref
        // watching an object a finalizer later revives stays cleared
        // (`test_io.test_garbage_collection`).
        let mut weakref_callbacks = Vec::new();
        for (_, obj) in &unreachable {
            for (slot, cb) in notify_clear(obj) {
                if let Some(cb) = cb {
                    if !wrapper_is_trash(&slot) {
                        weakref_callbacks.push((slot, cb));
                    }
                }
            }
        }

        // Objects whose `__del__` hasn't run yet are queued for
        // finalization and survive this pass: the finalizer (drained after
        // the collection) may resurrect them, and CPython only counts
        // objects it actually reclaims. The next collection, by which point
        // the finalizer has set `finalized`, reclaims the ones it didn't.
        // CPython runs `finalize_garbage` before `delete_garbage`, so a
        // pending finalizer always sees its own class, closure cells, and
        // referents intact: protect the deferred objects' whole subgraphs.
        let mut protect: Vec<u32> = Vec::new();
        for (slot, obj) in &unreachable {
            if pending_finalizer(*slot, obj) {
                let e = reg.entry(*slot);
                if !e.has(F_QUEUED) {
                    e.set(F_QUEUED, true);
                    run_finalizer(obj);
                }
                let k = nodes.node(e);
                nodes.refs_at(k).set(1);
                protect.push(k as u32);
            }
        }
        // (Marking what they reach empties the list.)
        let protects = !protect.is_empty();
        if protects {
            graph.propagate(&mut protect);
            for (slot, _) in &unreachable {
                let e = reg.entry(*slot);
                let waits = nodes.refs_at(nodes.node(e)).get() > 0;
                e.set(F_REACHED | F_AGAIN, waits);
            }
            self.again.store(AGAIN_QUEUED, Ordering::Release);
        }

        // (Most often all of it goes, with no callback to ask what is trash:
        // the references move.)
        let (dead, unreachable): (Vec<Object>, _) = if !protects && weakref_callbacks.is_empty() {
            (
                unreachable.into_iter().map(|(_, obj)| obj).collect(),
                Vec::new(),
            )
        } else {
            let dead = unreachable
                .iter()
                .filter(|(slot, _)| !reg.entry(*slot).has(F_REACHED))
                .map(|(_, obj)| obj.clone())
                .collect();
            (dead, unreachable)
        };
        let collected = dead.len();
        // Temporarily promoted iterators and immutable containers that ended
        // up unreached are cyclic garbage too, freed by refcount once the
        // cycle's mutable anchor is cleared below. CPython counts each
        // (`test_tuple` asserts the closing tuple is counted alongside its
        // list).
        let mut folded = Folded {
            count: 0,
            cells: Vec::new(),
            depth: 0,
        };
        for obj in &dead {
            folded.inside(obj);
        }
        for t in temps.iter().filter(|t| !t.reached.get()) {
            folded.inside(&t.obj);
            if matches!(t.obj, Object::Cell(_)) {
                folded.cells.push(t.obj.clone());
            }
        }
        let reported = collected
            + folded.count
            + folded.cells.len()
            + temps
                .iter()
                .filter(|t| {
                    !t.reached.get()
                        && matches!(
                            t.obj,
                            Object::Iter(_)
                                | Object::LazyIter(_)
                                | Object::Tuple(_)
                                | Object::FrozenSet(_)
                                | Object::BoundMethod(_)
                        )
                })
                .count();
        // The clears below release objects, whose removal from the registry
        // must find it free. (No other thread can reach what is cleared:
        // the weak references to it are gone.)
        drop(reg);
        *world = None;

        // Break the cycles by clearing the reclaimed objects' fields — or,
        // under `gc.DEBUG_SAVEALL`, park them in `gc.garbage` intact.
        if self.debug.load(Ordering::Acquire) & DEBUG_SAVEALL != 0 {
            let mut garbage = self.garbage.borrow_mut();
            for obj in &dead {
                garbage.push(obj.clone());
            }
        } else {
            // Instances whose `__dict__` is shared are deferred; once every
            // other dead object has released its references, a dict held
            // only by dead holders is down to one owner and the retry
            // clears it (a live holder keeps it intact).
            let mut shared_dict_holders: Vec<&Object> = Vec::new();
            for obj in &dead {
                if !clear_object_fields(obj) {
                    shared_dict_holders.push(obj);
                }
            }
            for obj in shared_dict_holders {
                clear_object_fields(obj);
            }
            // A function keeps its closure, so the cells are what a local
            // function that refers to itself is freed by. Nothing that's
            // left alive has one of these.
            for cell in &folded.cells {
                clear_object_fields(cell);
            }
        }

        // Queue the weakref callbacks (after finalisers and cyclic clears,
        // matching CPython's order) for the interpreter's next safe point.
        if !weakref_callbacks.is_empty() {
            let trash: IdSet = unreachable.iter().map(|(_, o)| id_of(o)).collect();
            queue_weakref_callbacks(weakref_callbacks, |slot| {
                slot.py_ref
                    .borrow()
                    .as_ref()
                    .and_then(crate::sync::Weak::upgrade)
                    .is_none_or(|inst| {
                        trash.contains(&(crate::sync::Rc::as_ptr(&inst) as usize as u64))
                    })
            });
        }

        // Phase 6: rebuild the generation lists. Survivors of generation
        // `g` move to generation min(g+1, N_GENERATIONS-1); the dead leave
        // the registry. Dropping the held objects then frees the dead by
        // refcount.
        self.rebuild_generations(gen);
        self.tracked_count.fetch_sub(
            collected.min(self.tracked_count.load(Ordering::Acquire)),
            Ordering::AcqRel,
        );
        self.tracked_version.fetch_add(1, Ordering::AcqRel);
        drop(dead);
        drop(unreachable);
        drop(temps);
        reported
    }

    /// The live entries of generations `0..=upto`, each with its strong
    /// count, as a collection's candidates. The entries whose object died are
    /// dropped.
    fn candidates(&self, upto: usize) -> Nodes {
        let mut reg = self.reg.borrow_mut();
        let mut dead = Vec::new();
        let n: usize = reg.gens[..=upto].iter().map(Vec::len).sum();
        let mut nodes = Nodes {
            bases: [0; N_GENERATIONS],
            upto: upto as u8,
            refs: Vec::with_capacity(n),
            reached: std::cell::Cell::new(0),
        };
        for g in 0..=upto {
            nodes.bases[g] = nodes.refs.len() as u32;
            let mut i = 0;
            while let Some(&slot) = reg.gens[g].get(i) {
                let strong = reg.list_entry(slot).strong_count();
                if strong == 0 {
                    // (The swap brings the list's last member to `i`.)
                    dead.push(reg.remove(slot));
                    continue;
                }
                nodes
                    .refs
                    .push(std::cell::Cell::new(strong.min(i32::MAX as usize) as i32));
                i += 1;
            }
        }
        drop(reg);
        if !dead.is_empty() {
            self.tracked_count.fetch_sub(
                dead.len().min(self.tracked_count.load(Ordering::Acquire)),
                Ordering::AcqRel,
            );
        }
        nodes
    }

    /// Move every member of generations `0..=upto` up a generation, a
    /// collection having found no garbage in them.
    fn promote_all_candidates(&self, upto: usize) {
        let mut reg = self.reg.borrow_mut();
        let reg = &mut *reg;
        // (The oldest first: each list moves once, into an empty list or the
        // one after the last.)
        for g in (0..=upto.min(N_GENERATIONS - 2)).rev() {
            let list = std::mem::take(&mut reg.gens[g]);
            let start = reg.gens[g + 1].len();
            for (i, &slot) in list.iter().enumerate() {
                let e = &mut reg.slab[slot as usize];
                e.gen = g as u8 + 1;
                e.pos = (start + i) as u32;
            }
            if start == 0 {
                reg.gens[g + 1] = list;
            } else {
                reg.gens[g + 1].extend(list);
            }
        }
    }

    /// Move the surviving candidates of generations `0..=upto` up a
    /// generation and drop the dead (unreached) ones from the registry. A
    /// member that joined during the collection stays where it is.
    fn rebuild_generations(&self, upto: usize) {
        let mut reg = self.reg.borrow_mut();
        let mut lists: [Vec<u32>; N_GENERATIONS] = Default::default();
        let mut dead = Vec::new();
        for g in 0..=upto {
            let older = (g + 1).min(N_GENERATIONS - 1);
            for slot in std::mem::take(&mut reg.gens[g]) {
                let e = reg.list_entry(slot);
                if !e.has(F_CAND) {
                    lists[g].push(slot);
                    continue;
                }
                let reached = e.has(F_REACHED);
                let target = if e.has(F_AGAIN) { 0 } else { older };
                e.set(F_CAND | F_REACHED | F_AGAIN, false);
                if reached {
                    reg.slab[slot as usize].gen = target as u8;
                    lists[target].push(slot);
                } else {
                    // (Already out of its list.)
                    reg.forget_key(slot);
                    dead.push(reg.release(slot));
                }
            }
        }
        for (g, list) in lists.into_iter().enumerate() {
            if g > upto && list.is_empty() {
                continue;
            }
            let start = reg.gens[g].len();
            for (i, &slot) in list.iter().enumerate() {
                reg.slab[slot as usize].pos = (start + i) as u32;
            }
            reg.gens[g].extend(list);
        }
        drop(reg);
        drop(dead);
    }
}

/// [`GcState::again`]: a collection queued finalizers.
const AGAIN_QUEUED: u8 = 1;
/// [`GcState::again`]: they have run.
const AGAIN_DUE: u8 = 2;

/// Whether a list or dict holds nothing but numbers, strings and the like,
/// as far as a look that takes no guard can tell (`false` for any other
/// kind). `w`'s object is alive.
#[inline(always)]
fn holds_only_scalars(w: &WeakObject) -> bool {
    // SAFETY: alive, per the caller, and the looks run no code.
    unsafe {
        match w {
            WeakObject::List(l) => (*l.as_ptr())
                .peek_as_it_is()
                .is_some_and(|v| v.iter().all(Object::never_gc_candidate)),
            WeakObject::Dict(d) => (*d.as_ptr()).peek().is_some_and(|m| {
                m.iter()
                    .all(|(k, v)| k.0.never_gc_candidate() && v.never_gc_candidate())
            }),
            _ => false,
        }
    }
}

/// A collection's registered candidates as nodes: generation `g`'s list
/// starts at node `bases[g]`, so a candidate's node is its generation's base
/// plus its position in the list, and `refs[node]` counts its references
/// from outside the candidates (CPython's `gc_refs`): once they are tallied,
/// a node whose count is above zero is reached. Kept here for the collection
/// only, rather than in every registry entry.
struct Nodes {
    bases: [u32; N_GENERATIONS],
    /// The oldest generation collected.
    upto: u8,
    refs: Vec<std::cell::Cell<i32>>,
    /// How many nodes are reached.
    reached: std::cell::Cell<usize>,
}

impl Nodes {
    /// Whether `e` is a candidate's entry.
    #[inline(always)]
    fn holds(&self, e: &Entry) -> bool {
        // (The frozen generation's number is past any.)
        e.gen <= self.upto
    }

    #[inline(always)]
    fn count_reached(&self) {
        self.reached.set(self.reached.get() + 1);
    }

    /// The node of `e`, a candidate's entry.
    #[inline(always)]
    fn node(&self, e: &Entry) -> usize {
        debug_assert!((e.gen as usize) < N_GENERATIONS);
        // SAFETY: a candidate is in one of the collected generations.
        (unsafe { *self.bases.get_unchecked(e.gen as usize) } + e.pos) as usize
    }

    /// The outside-reference count of node `k`.
    #[inline(always)]
    fn refs_at(&self, k: usize) -> &std::cell::Cell<i32> {
        debug_assert!(k < self.refs.len());
        // SAFETY: every candidate's node is below the candidate count.
        unsafe { self.refs.get_unchecked(k) }
    }
}

/// A collection's candidates and their edges to one another, as the mark
/// walk recorded them: node `k`'s edges are `edges[starts[k]..starts[k +
/// 1]]`, each a registered candidate's node in [`Nodes`], or a temporary's
/// position tagged [`TEMP_BIT`], whose own node is `n_real` plus it.
struct Graph<'a> {
    nodes: &'a Nodes,
    temps: &'a [Temp],
    edges: &'a [u32],
    starts: &'a [u32],
    n_real: usize,
}

impl Graph<'_> {
    #[inline(always)]
    fn has_edges(&self, node: usize) -> bool {
        self.starts[node] != self.starts[node + 1]
    }

    /// Mark everything reachable from the candidates on the `grey` stack
    /// (nodes, or temporaries tagged [`TEMP_BIT`]), which are marked
    /// already.
    fn propagate(&self, grey: &mut Vec<u32>) {
        while let Some(item) = grey.pop() {
            let node = if item & TEMP_BIT == 0 {
                item as usize
            } else {
                self.n_real + (item & !TEMP_BIT) as usize
            };
            let range = self.starts[node] as usize..self.starts[node + 1] as usize;
            for &edge in &self.edges[range] {
                if edge & TEMP_BIT == 0 {
                    let r = self.nodes.refs_at(edge as usize);
                    if r.get() <= 0 {
                        r.set(1);
                        self.nodes.count_reached();
                        if self.has_edges(edge as usize) {
                            grey.push(edge);
                        }
                    }
                } else {
                    let t = &self.temps[(edge & !TEMP_BIT) as usize];
                    if !t.reached.get() {
                        t.reached.set(true);
                        grey.push(edge);
                    }
                }
            }
        }
    }
}

/// The visitor of a collection's mark walk over one candidate (see
/// `collect_generation`'s phase 2): each edge to a candidate is tallied
/// against the child's `gc_refs` and recorded, and each untracked child a
/// cycle could route through is set aside in `found`.
struct Tally<'a> {
    reg: &'a Registry,
    nodes: &'a Nodes,
    finder: &'a Finder<'a>,
    temps: &'a [Temp],
    found: &'a mut Vec<Found>,
    edges: &'a mut Vec<u32>,
    parent_is_iter: bool,
    parent_is_frame: bool,
    /// How many children the walk is in that are walked as their holder's
    /// part (see [`Self::fold`]).
    depth: u32,
    hooks: Option<&'static CHooks>,
    /// How many references C has to the walked object over those that its
    /// strong count has.
    extra: usize,
}

/// A child that isn't a candidate yet.
enum Found {
    Vm(Object),
    C(usize),
}

impl Visit for Tally<'_> {
    /// Visit one child. Inlined into every container's loop, which settles
    /// the common children there: scalars and strings, which never are
    /// candidates, and the kinds that record their own registry slot (as
    /// [`Finder::find`] answers for them).
    #[inline(always)]
    fn visit(&mut self, child: &Object) {
        if child.never_gc_candidate() {
            return;
        }
        if let Some(cell) = intrusive_slot(child) {
            let s = cell.get();
            if s < YOUNG_BIT {
                if self.nodes.holds(self.reg.entry(s)) {
                    self.tally(s);
                    return;
                }
                // A registered object outside the candidates: a temporary
                // only as an instance `promotes_temporarily` accepts.
                match child {
                    Object::Instance(i) if instance_may_promote(i) => {}
                    _ => return,
                }
            }
            // (Of these kinds, only an instance can be a temporary.)
            if !matches!(child, Object::Instance(_)) {
                return;
            }
        } else {
            // Any other kind: its mark answers.
            let mark = marked_as(child);
            if let Some(v) = mark {
                if v & TEMP_BIT != 0 || (v < NURSED && self.nodes.holds(self.reg.entry(v))) {
                    self.tally(v);
                    return;
                }
            }
            // Not a candidate: settled unless it is, or may become, a
            // temporary.
            let may_promote = match child {
                Object::Dict(_) => self.parent_is_frame || self.parent_is_cs(mark),
                Object::List(_) => self.parent_is_iter || self.parent_is_cs(mark),
                _ => may_be_temporary(child),
            };
            if !may_promote && !self.finder.registered_temp.get() {
                return;
            }
        }
        self.edge(child);
    }

    fn external(&mut self, obj: &Object, i: &crate::types::PyInstance) {
        match self.hooks {
            // (No other hook is for instances.)
            Some(hooks) => {
                if i.c_body.get() != 0 {
                    self.extra = (hooks.instance)(i, &mut |c| self.c_edge(c));
                }
            }
            None => run_external_traverse(obj, &mut |c: &Object| self.visit(c)),
        }
    }
}

impl Tally<'_> {
    /// Whether a list or a dict with this [`mark`] may be one that the VM
    /// has of C, which no one tracked: only collections with C's objects
    /// about look for those.
    #[inline(always)]
    fn parent_is_cs(&self, mark: Option<u32>) -> bool {
        mark.is_none() && self.hooks.is_some()
    }

    /// A reference that C holds.
    fn c_edge(&mut self, child: CChild<'_>) {
        match child {
            CChild::Vm(child) => self.visit(child),
            CChild::C(p) => {
                let known = self.finder.structs.borrow().get(&(p as ObjectId)).copied();
                match known {
                    Some(i) => self.tally(i as u32 | TEMP_BIT),
                    None => self.found.push(Found::C(p)),
                }
            }
        }
    }

    /// Tally an edge to the candidate `v`, a registered candidate's slot or
    /// a temporary's position tagged [`TEMP_BIT`] (as the recorded edges
    /// have it).
    #[inline(always)]
    fn tally(&mut self, v: u32) {
        if v & TEMP_BIT == 0 {
            let k = self.nodes.node(self.reg.entry(v));
            let r = self.nodes.refs_at(k);
            r.set(r.get().wrapping_sub(1));
            self.edges.push(k as u32);
        } else {
            let t = &self.temps[(v & !TEMP_BIT) as usize];
            t.gc_refs.set(t.gc_refs.get() - 1);
            self.edges.push(v);
        }
    }

    /// [`Visit::visit`] of a child its fast path leaves open.
    #[inline(never)]
    fn edge(&mut self, child: &Object) {
        match self.finder.find(child) {
            Some(v) => self.tally(v),
            None => {
                if let Object::Tuple(t) = child {
                    if ThinArc::strong_count(t) == 1 && self.depth < FOLD_DEPTH {
                        self.fold(|walk| t.iter().for_each(|x| walk.visit(x)));
                        return;
                    }
                }
                let from_c = matches!(child, Object::List(_) | Object::Dict(_))
                    && self.parent_is_cs(marked_as(child));
                if may_be_temporary(child)
                    && (from_c
                        || promotes_temporarily(child, self.parent_is_iter, self.parent_is_frame))
                {
                    if self.inline_sole(child) {
                        return;
                    }
                    self.found.push(Found::Vm(child.clone()));
                }
            }
        }
    }

    /// Walk what a child of the walked object holds as part of the object.
    fn fold(&mut self, walk: impl FnOnce(&mut Self)) {
        let (parent_iter, parent_frame) = (self.parent_is_iter, self.parent_is_frame);
        self.parent_is_iter = false;
        self.parent_is_frame = false;
        self.depth += 1;
        walk(self);
        self.depth -= 1;
        self.parent_is_iter = parent_iter;
        self.parent_is_frame = parent_frame;
    }

    /// Walk `child`, an untracked bound method or cell the walked object
    /// alone holds (an event loop handle's callback, say), as part of it:
    /// nothing else can reach it, so as a node of its own it would only ever
    /// pass on its holder's reachability. A collection's temporaries are the
    /// costliest nodes it has (an index entry, a counted handle, a second
    /// walk). `false` leaves any other to become a temporary, as it does a
    /// weakly referenced one, which must outlive the clearing of the dead
    /// (a weak reference's callback that dies with the cycle isn't called).
    /// (A tuple, which [`Self::edge`] does the same for, can't be.)
    fn inline_sole(&mut self, child: &Object) -> bool {
        if crate::weakref_registry::may_have_weakrefs(id_of(child)) {
            return false;
        }
        if self.depth >= FOLD_DEPTH {
            return false;
        }
        match child {
            Object::BoundMethod(b) if crate::sync::Rc::strong_count(b) == 1 => self.fold(|walk| {
                walk.visit(&b.function);
                walk.visit(&b.receiver);
            }),
            Object::Cell(c) if crate::sync::Rc::strong_count(c) == 1 => {
                let Ok(v) = c.try_borrow() else {
                    return false;
                };
                self.fold(|walk| walk.visit(&v));
            }
            _ => return false,
        }
        true
    }
}

/// How deep a collection walks children as their holder's part: a tuple in a
/// tuple, and so on. One deeper is a node of its own.
const FOLD_DEPTH: u32 = 32;

/// Finds what a collection walked as part of its holders (see
/// [`Tally::fold`]), when the holders died: how many tuples and bound methods,
/// and the cells.
struct Folded {
    count: usize,
    cells: Vec<Object>,
    depth: u32,
}

impl Folded {
    fn inside(&mut self, holder: &Object) {
        self.depth += 1;
        traverse_collected(holder, self);
        self.depth -= 1;
    }
}

impl Visit for Folded {
    fn visit(&mut self, child: &Object) {
        if self.depth > FOLD_DEPTH {
            return;
        }
        match child {
            Object::Tuple(t) if ThinArc::strong_count(t) == 1 => {
                // (CPython untracks a tuple of atomic values.)
                self.count += usize::from(t.iter().any(|x| !is_atomic(x)));
                self.inside(child);
            }
            Object::BoundMethod(b) if crate::sync::Rc::strong_count(b) == 1 => {
                self.count += 1;
                self.inside(child);
            }
            Object::Cell(c) if crate::sync::Rc::strong_count(c) == 1 => {
                self.inside(child);
                self.cells.push(child.clone());
            }
            _ => {}
        }
    }
}

/// What `child`, of a kind with no [`GcSlot`] or an instance, is marked as
/// (see [`mark`]).
#[inline(always)]
fn marked_as(child: &Object) -> Option<u32> {
    // SAFETY: `child` keeps its allocation.
    unsafe { mark::get(weak_count_word(child)?) }
}

/// How a collection's mark walk finds a child's candidate: through the
/// child's own registry slot or its [`mark`], which is a temporary's too
/// while the walk runs. The registry can't change meanwhile.
struct Finder<'a> {
    reg: &'a Registry,
    nodes: &'a Nodes,
    /// The positions, by id, of the temporaries that are registered objects
    /// outside the candidates too: their marks are their registry slots.
    registered: std::cell::RefCell<GcIdMap>,
    /// There is such a temporary.
    registered_temp: std::cell::Cell<bool>,
    /// The positions, by address, of the temporaries that are C's.
    structs: std::cell::RefCell<GcIdMap>,
}

impl<'a> Finder<'a> {
    fn new(reg: &'a Registry, nodes: &'a Nodes) -> Self {
        Self {
            reg,
            nodes,
            registered: std::cell::RefCell::new(GcIdMap::default()),
            registered_temp: std::cell::Cell::new(false),
            structs: std::cell::RefCell::new(GcIdMap::default()),
        }
    }

    /// `child`'s candidate, if it is one: a registered candidate's slot, or
    /// a temporary's position tagged [`TEMP_BIT`].
    #[inline(always)]
    fn find(&self, child: &Object) -> Option<u32> {
        if let Some(cell) = intrusive_slot(child) {
            let s = cell.get();
            if s < YOUNG_BIT && self.nodes.holds(self.reg.entry(s)) {
                return Some(s);
            }
            // (Of these kinds, only an instance can be a temporary, and its
            // mark is never a registry slot.)
            if !matches!(child, Object::Instance(_)) {
                return None;
            }
            return marked_as(child);
        }
        let v = marked_as(child)?;
        // (A newborn container isn't registered, but can be a temporary.)
        if v & TEMP_BIT != 0 || (v < NURSED && self.nodes.holds(self.reg.entry(v))) {
            return Some(v);
        }
        if !self.registered_temp.get() {
            return None;
        }
        let i = self.registered.borrow().get(&id_of(child)).copied()?;
        Some(i as u32 | TEMP_BIT)
    }

    /// Record `child` as the temporary at position `i`.
    fn add_temp(&self, child: &Object, i: usize) {
        let Some(word) = weak_count_word(child) else {
            return;
        };
        assert!(i < TEMP_BIT as usize, "collector registry overflow");
        // SAFETY: `child` keeps its allocation, and the temporaries do until
        // `finish` takes the mark off.
        unsafe {
            if mark::get(word).is_none() {
                mark::set(word, i as u32 | TEMP_BIT);
                return;
            }
        }
        self.registered_temp.set(true);
        self.registered.borrow_mut().insert(id_of(child), i);
    }

    /// Take the temporaries' marks off, the walk having ended.
    fn finish(&self, temps: &[Temp]) {
        for t in temps {
            if let Some(word) = weak_count_word(&t.obj) {
                // SAFETY: the temporary keeps its allocation.
                unsafe {
                    if mark::get(word).is_some_and(|v| v & TEMP_BIT != 0) {
                        mark::clear(word);
                    }
                }
            }
        }
    }
}

/// Whether [`promotes_temporarily`] can accept `child` (from some parent).
#[inline]
fn may_be_temporary(child: &Object) -> bool {
    matches!(
        child,
        Object::Iter(_)
            | Object::LazyIter(_)
            | Object::Tuple(_)
            | Object::FrozenSet(_)
            | Object::DictView(_)
            | Object::Slice(_)
            | Object::Cell(_)
            | Object::Traceback(_)
            | Object::Frame(_)
            | Object::BoundMethod(_)
            | Object::StaticMethod(_)
            | Object::ClassMethod(_)
            | Object::Property(_)
            | Object::List(_)
            | Object::Instance(_)
            | Object::Dict(_)
    ) || matches!(child, Object::Builtin(b) if has_builtin_referents(b))
}

/// Id → candidate position, for one collection.
type GcIdMap = std::collections::HashMap<ObjectId, usize, BuildHasherDefault<ObjectIdHasher>>;

/// Whether a collection promotes `child`, an untracked node reached from a
/// candidate, to a temporary candidate (see `collect_generation`'s phase 2).
fn promotes_temporarily(child: &Object, parent_is_iter: bool, parent_is_frame: bool) -> bool {
    match child {
        // Iterators, immutable containers, dict views, slices, closure
        // cells, tracebacks, frames, bound methods and descriptor wrappers
        // are all GC-tracked by CPython, and a cycle can route through any
        // of them (`obj.x = iter(set_containing_obj)`, `l = []; t = (l,);
        // l.append(t)`, a recursive closure's `function -> cell ->
        // function`, an exception's `__traceback__ -> frame -> f_locals`).
        Object::Iter(_)
        | Object::LazyIter(_)
        | Object::FrozenSet(_)
        | Object::DictView(_)
        | Object::Slice(_)
        | Object::Cell(_)
        | Object::Traceback(_)
        | Object::Frame(_)
        | Object::BoundMethod(_)
        | Object::StaticMethod(_)
        | Object::ClassMethod(_)
        | Object::Property(_) => true,
        Object::Builtin(b) => has_builtin_referents(b),
        // A tuple of atomic values can't take part in a cycle (CPython
        // untracks it at creation), and a list of edges or a dict of
        // coordinates holds thousands.
        Object::Tuple(t) => t.iter().any(|x| !is_atomic(x)),
        // Lists are tracked at creation, so an *untracked* list is only an
        // iterator's private snapshot buffer.
        Object::List(_) => parent_is_iter,
        // An untracked exception (the `group -> __context__ -> __traceback__
        // -> frame -> f_locals -> group` loop), or an instance whose
        // tracking is still deferred, whose edge to its class can close a
        // cycle (`A.a = A(); del A`).
        Object::Instance(i) => instance_may_promote(i),
        // A frame's `f_locals` cache carries the frame's only edges to its
        // locals.
        Object::Dict(_) => parent_is_frame,
        _ => false,
    }
}

/// [`promotes_temporarily`] for an instance: an exception, one whose
/// tracking is still deferred, or a `super` object, which nothing tracks.
#[inline(always)]
fn instance_may_promote(i: &crate::types::PyInstance) -> bool {
    // SAFETY: a read that runs no code.
    let (is_exception, is_builtin) = match unsafe { i.class.peek() } {
        Some(cls) => (cls.flags.is_exception, cls.flags.is_builtin),
        None => (i.cls().flags.is_exception, false),
    };
    is_exception
        || i.is_gc_deferred()
        || (is_builtin
            && crate::Rc::ptr_eq(&i.cls(), &crate::builtin_types::builtin_types().super_))
}

/// Queue the collected weakref callbacks for the interpreter's next safe
/// point, skipping those whose wrapper `is_trash`.
fn queue_weakref_callbacks(
    callbacks: Vec<(
        crate::sync::Rc<crate::weakref_registry::WeakRefSlot>,
        Object,
    )>,
    is_trash: impl Fn(&crate::sync::Rc<crate::weakref_registry::WeakRefSlot>) -> bool,
) {
    for (slot, cb) in callbacks {
        if is_trash(&slot) {
            continue;
        }
        let wr = slot
            .py_ref
            .borrow()
            .as_ref()
            .and_then(crate::sync::Weak::upgrade)
            .map(crate::object::Object::Instance);
        if let Some(wr) = wr {
            crate::vm_singletons::push_pending_weakref_callback(cb, wr);
        }
    }
}

/// Process-global hook counting `Object` clones held *only* by the C-API
/// layer's pin caches (parked argument-pinned identity boxes, dead
/// scalar/tuple pins) — infrastructure references `sys.getrefcount` must
/// discount (RFC 0076 WS1). Registered once by `weavepy-capi` at init,
/// same additive-hook pattern as `register_instance_body_free`; inert
/// (always 0) in a pure-VM build.
static PIN_CLONE_COUNT: std::sync::OnceLock<fn(&Object) -> usize> = std::sync::OnceLock::new();

/// Register the pin-clone counter hook. Idempotent.
pub fn register_pin_clone_count(f: fn(&Object) -> usize) {
    let _ = PIN_CLONE_COUNT.set(f);
}

/// Clones of `obj` held only by C-API pin caches (0 without the hook).
pub fn pin_clone_count(obj: &Object) -> usize {
    match PIN_CLONE_COUNT.get() {
        Some(f) => f(obj),
        None => 0,
    }
}

/// Process-global hook counting **surplus raw C references** to `obj`'s
/// faithful body — `ob_refcnt` beyond the single `Rc` pin the C layer
/// holds while any C reference exists. An extension bumping the body with
/// the inline `Py_INCREF` macro (numpy's `NpyIter_Copy` increfs its
/// operands this way) never creates an `Rc` clone, so without this the
/// reference is invisible to `sys.getrefcount`
/// (test_nditer's test_iter_refcount — RFC 0076 WS1).
static EXTRA_C_REFS: std::sync::OnceLock<fn(&Object) -> usize> = std::sync::OnceLock::new();

/// Register the surplus-C-refs counter hook. Idempotent.
pub fn register_extra_c_refs(f: fn(&Object) -> usize) {
    let _ = EXTRA_C_REFS.set(f);
}

/// Raw C references to `obj` beyond the pin `Rc` (0 without the hook).
pub fn extra_c_refs(obj: &Object) -> usize {
    match EXTRA_C_REFS.get() {
        Some(f) => f(obj),
        None => 0,
    }
}

/// `Rc::strong_count`-like accessor that knows about every
/// container Object variant.
pub fn strong_count_for(obj: &Object) -> usize {
    use crate::sync::Rc;
    match obj {
        Object::List(l) => Rc::strong_count(l),
        Object::Dict(d) => Rc::strong_count(d),
        Object::Set(s) => Rc::strong_count(s),
        Object::FrozenSet(s) => Rc::strong_count(s),
        Object::Tuple(t) => ThinArc::strong_count(t),
        Object::Instance(i) => Rc::strong_count(i),
        Object::Function(f) => Rc::strong_count(f),
        Object::Builtin(b) => Rc::strong_count(b),
        Object::BoundMethod(b) => Rc::strong_count(b),
        Object::Generator(g) => Rc::strong_count(g),
        Object::Coroutine(g) => Rc::strong_count(g),
        Object::AsyncGenerator(g) => Rc::strong_count(g),
        Object::ByteArray(b) => Rc::strong_count(b),
        // Not cycle-capable, but `sys.getrefcount(b"...")` parity matters
        // to ctypes' keepalive tests (test_internals.test_c_char_p).
        Object::Bytes(b) => ThinArc::strong_count(b),
        Object::Str(s) => crate::shared_value::SharedStr::strong_count(s),
        Object::Iter(i) => Rc::strong_count(i),
        Object::Frame(f) => Rc::strong_count(f),
        Object::Traceback(t) => Rc::strong_count(t),
        Object::MemoryView(m) => Rc::strong_count(m),
        Object::MappingProxy(d) => Rc::strong_count(d),
        Object::MappingProxyObj(o) => Rc::strong_count(o),
        Object::DictView(v) => Rc::strong_count(v),
        Object::SimpleNamespace(d) => Rc::strong_count(d),
        Object::Cell(c) => Rc::strong_count(c),
        Object::Module(m) => Rc::strong_count(m),
        Object::Type(t) => Rc::strong_count(t),
        Object::Code(c) => Rc::strong_count(c),
        // Tracked only when user attributes give it cycle-capable edges.
        Object::File(f) => Rc::strong_count(f),
        // Promoted transiently when a cycle routes through one.
        Object::Slice(s) => Rc::strong_count(s),
        Object::Property(p) => Rc::strong_count(p),
        Object::StaticMethod(m) | Object::ClassMethod(m) => Rc::strong_count(m),
        Object::SlotDescriptor(d) => Rc::strong_count(d),
        Object::LazyIter(l) => Rc::strong_count(l),
        Object::AsyncGenAwait(a) => Rc::strong_count(a),
        // Leaf types — no internal refs to trace.
        _ => 1,
    }
}

/// Walk the immediate children of a container object, calling
/// `visit(child)` for each. Containers without children no-op.
///
/// Uses `try_borrow` throughout: collections can now run from the
/// interpreter's allocation sites, and a container that is mid-borrow
/// at that instant is simply skipped. That is *conservative* under the
/// refcount-seeded reachability model — an unvisited child keeps its
/// external `gc_refs` and therefore survives the pass.
pub fn traverse_object(obj: &Object, visit: &mut dyn FnMut(&Object)) {
    traverse_impl::<false, _>(obj, visit);
}

/// The per-child callback of a traversal: a trait object for
/// [`traverse_object`]'s callers, and the collection's own visitor, whose
/// calls are resolved (and inlined) statically.
pub(crate) trait Visit {
    fn visit(&mut self, child: &Object);

    /// Visit what `i`, an instance (`obj`), refers to that only a hook knows.
    fn external(&mut self, obj: &Object, _i: &crate::types::PyInstance) {
        run_external_traverse(obj, &mut |c: &Object| self.visit(c));
    }
}

/// What an object of C's refers to.
#[derive(Debug, Clone, Copy)]
pub enum CChild<'a> {
    /// A value of the VM's: a reference to the value itself, or to the struct
    /// that an instance has for good.
    Vm(&'a Object),
    /// The struct at this address, which C holds by its own count: a list
    /// that the VM hasn't seen, or what stands for one of the VM's values.
    C(usize),
}

/// What the collector asks the C-API layer of the objects that C has. Their
/// references aren't the VM's: each has a count of its own in its struct.
#[allow(missing_debug_implementations)]
pub struct CHooks {
    /// Run a collection with an interpreter there for the C code it calls.
    pub scope: fn(&mut dyn FnMut()),
    /// Visit what the struct of an instance refers to; and how many
    /// references C has to the instance over those that its `Rc` counts.
    pub instance: fn(&crate::types::PyInstance, &mut dyn FnMut(CChild<'_>)) -> usize,
    /// Visit what the struct at an address refers to, a [`CChild::C`].
    pub children: fn(usize, &mut dyn FnMut(CChild<'_>)),
    /// How many references there are to it.
    pub refs: fn(usize) -> usize,
}

static C_HOOKS: std::sync::OnceLock<CHooks> = std::sync::OnceLock::new();

/// Register the C-API layer's [`CHooks`]. Idempotent.
pub fn register_c_hooks(hooks: CHooks) {
    let _ = C_HOOKS.set(hooks);
}

/// The [`CHooks`], once C has had an object.
#[inline]
fn c_hooks() -> Option<&'static CHooks> {
    C_HOOKS.get().filter(|_| crate::ext_loader::capi_used())
}

impl Visit for dyn FnMut(&Object) + '_ {
    #[inline(always)]
    fn visit(&mut self, child: &Object) {
        self(child);
    }
}

/// [`traverse_object`] for a collection's mark walk, whose visitor runs no
/// code and borrows no container: the common containers' cells are read
/// without borrow bookkeeping while nothing holds them mutably, an object
/// a field holds by `Rc` is visited through a handle that takes no
/// reference, and the visitor is called directly rather than through a
/// trait object.
#[inline(always)]
fn traverse_collected<V: Visit>(obj: &Object, visit: &mut V) {
    traverse_impl::<true, V>(obj, visit);
}

/// Visit the object `wrap` makes of `rc`, a field's handle: when `PEEK`
/// allows it, through a view that takes no reference (see
/// [`traverse_collected`]), else through a counted copy.
#[inline(always)]
pub(crate) fn visit_rc<const PEEK: bool, T: ?Sized + 'static, V: Visit + ?Sized>(
    visit: &mut V,
    rc: &crate::sync::Rc<T>,
    wrap: fn(crate::sync::Rc<T>) -> Object,
) {
    if PEEK {
        // SAFETY: the field keeps the payload alive while the visitor,
        // which runs no code, looks at it; the view, which owns no
        // reference, is never dropped.
        let view = std::mem::ManuallyDrop::new(wrap(unsafe {
            crate::sync::Rc::from_raw(crate::sync::Rc::as_ptr(rc))
        }));
        visit.visit(&view);
    } else {
        visit.visit(&wrap(rc.clone()));
    }
}

/// Run `f` on `cell`'s value: a guard-free view when `PEEK` allows one,
/// else a shared borrow (`None` while the cell is borrowed mutably).
#[inline(always)]
pub(crate) fn with_read<const PEEK: bool, T, R>(
    cell: &RefCell<T>,
    f: impl FnOnce(&T) -> R,
) -> Option<R> {
    let guard;
    // SAFETY: a `PEEK` traversal's visitor runs no code and borrows no
    // container (see `traverse_collected`), so nothing can borrow the cell
    // mutably while the view lives.
    // (What C may have written in a list meanwhile isn't asked for: it would
    // change what refers to what in the middle of a collection.)
    let value = match PEEK.then(|| unsafe { cell.peek_as_it_is() }).flatten() {
        Some(v) => v,
        None => {
            guard = cell.try_borrow().ok()?;
            &*guard
        }
    };
    // (One call site, so the walk inlines `f`.)
    Some(f(value))
}

#[inline(always)]
fn traverse_impl<const PEEK: bool, V: Visit + ?Sized>(obj: &Object, visit: &mut V) {
    match obj {
        Object::List(l) => {
            with_read::<PEEK, _, _>(l, |v| {
                for item in v.iter() {
                    visit.visit(item);
                }
            });
        }
        Object::Tuple(t) => {
            for item in t.iter() {
                visit.visit(item);
            }
        }
        Object::Dict(d) | Object::MappingProxy(d) | Object::SimpleNamespace(d) => {
            with_read::<PEEK, _, _>(d, |m| {
                for (k, v) in m.iter() {
                    visit.visit(&k.0);
                    visit.visit(v);
                }
            });
        }
        Object::MappingProxyObj(inner) => visit.visit(inner),
        Object::Set(s) => {
            with_read::<PEEK, _, _>(s, |m| {
                for k in m.iter() {
                    visit.visit(&k.0);
                }
            });
        }
        Object::FrozenSet(s) => {
            for k in s.iter() {
                visit.visit(&k.0);
            }
        }
        Object::Instance(i) => {
            // CPython's `subtype_traverse` visits `Py_TYPE(self)` for heap
            // types: a user class is itself GC-tracked and an instance holds a
            // strong ref to it, so a class reachable *only* through its
            // instances (e.g. `A.a = A(); del A`) must see that edge subtracted
            // or it never collects. Built-in types are immortal and untracked,
            // so skip them (the `by_id` lookup would miss anyway).
            // SAFETY: as `with_read`'s; the instance keeps its class alive.
            match PEEK.then(|| unsafe { i.class.peek() }).flatten() {
                Some(cls) => {
                    if !cls.flags.is_builtin {
                        visit_rc::<PEEK, _, V>(visit, cls, Object::Type);
                    }
                }
                None => {
                    let cls = i.cls();
                    if !cls.flags.is_builtin {
                        visit.visit(&Object::Type(cls));
                    }
                }
            }
            // A namespace dict that is itself a GC candidate — a
            // `types.ModuleType('foo')` instance's `__dict__`, tracked in
            // tandem with the functions whose `__globals__` it becomes —
            // is one strong edge from the instance, and its own candidacy
            // accounts for the contents. Walking the contents here too
            // would subtract every entry twice; *not* visiting the dict
            // object would leave it looking externally referenced, and a
            // `dict -> instance -> class -> method -> __globals__` cycle
            // in a dead ModuleType namespace would be immortal
            // (test_module.test_clear_dict_in_ref_cycle).
            if i.dict.published().is_none() {
                // Split values: the instance's own children. Their names
                // are the class's shared strings, which hold nothing (as
                // CPython's inline values visit only the values).
                with_read::<PEEK, _, _>(i.dict.split_cell(), |split| {
                    for v in split.values() {
                        visit.visit(v);
                    }
                });
            } else if let Some(dict) = i.dict.get_shared() {
                // (A dict subclass whose `__dict__` is its own payload,
                // `self.__dict__ = self`: one dict, walked once, as the
                // payload below.)
                let own_payload = matches!(i.native.get(), Some(Object::Dict(p)) if crate::sync::Rc::ptr_eq(p, &dict));
                let dict_obj = Object::Dict(dict);
                if own_payload {
                } else if is_tracked(&dict_obj) {
                    visit.visit(&dict_obj);
                } else if let Object::Dict(dict) = &dict_obj {
                    if let Ok(m) = dict.try_borrow() {
                        for (k, v) in m.iter() {
                            visit.visit(&k.0);
                            visit.visit(v);
                        }
                    }
                }
            }
            with_read::<PEEK, _, _>(&i.slots, |slots| {
                if PEEK {
                    // (The names are strings, never candidates.)
                    match slots.values_view() {
                        crate::types::SlotValues::Values(values) => {
                            for v in values {
                                visit.visit(v);
                            }
                        }
                        crate::types::SlotValues::Pairs(pairs) => {
                            for (_, v) in pairs {
                                visit.visit(v);
                            }
                        }
                        crate::types::SlotValues::Table(table) => {
                            for (_, v) in table.iter() {
                                visit.visit(v);
                            }
                        }
                    }
                } else {
                    slots.for_each_entry(|k, v| {
                        visit.visit(&k.0);
                        visit.visit(v);
                    });
                }
            });
            // A built-in *container* subclass (`class C(list)`, `D(dict)`,
            // `S(set)`, …) keeps its payload in `native`; that container is
            // an internal, separately-untracked detail of the instance, so
            // its elements are the instance's real children. Walk them so
            // the collector sees cycles routed through subclass storage and
            // prompt reclamation can follow such a chain (a leaf `native`
            // like an `int`/`str` subclass simply has no children).
            // (One that a collection holds as a candidate of its own, for
            // having been tracked before it became the payload, is one
            // edge, as a tracked `__dict__` above is.)
            if let Some(native) = i.native.get() {
                if PEEK
                    && matches!(native, Object::List(_) | Object::Dict(_) | Object::Set(_))
                    && is_tracked(native)
                {
                    visit.visit(native);
                } else {
                    traverse_impl::<PEEK, V>(native, visit);
                }
            }
            // A native asyncio future keeps its fields in a state the
            // instance doesn't hold directly.
            crate::stdlib::asyncio_mod::gc_traverse_state(i, visit);
            // A C extension type (RFC 0044) may hold child references in
            // C-managed memory invisible to the dict walk above; give its
            // registered `tp_traverse` bridge a chance to surface them.
            visit.external(obj, i);
        }
        Object::Module(m) => {
            // The module holds exactly one strong edge: its namespace
            // dict. `track()` enrolls that dict as its own candidate
            // (whose traversal covers the entries), so visiting the
            // contents here as well would double-subtract them. If the
            // dict was never tracked (pre-dating that pairing), the
            // `by_id` miss makes this visit harmless and its entries
            // simply count as externally referenced — conservative.
            visit_rc::<PEEK, _, V>(visit, &m.dict, Object::Dict);
        }
        Object::Cell(c) => {
            let Ok(v) = c.try_borrow() else { return };
            visit.visit(&v);
        }
        Object::File(f) => {
            // User attributes on a stream (`f.f = f`) are its only
            // cycle-capable edges; the fixed fields hold no objects.
            if let Ok(attrs) = f.extra_attrs.try_borrow() {
                for (_, v) in attrs.iter() {
                    visit.visit(v);
                }
            }
        }
        Object::BoundMethod(b) => {
            visit.visit(&b.function);
            visit.visit(&b.receiver);
        }
        Object::MemoryView(m) => {
            // CPython's `memory_traverse` visits `view->obj`: an exporter
            // that (transitively) owns the view closes a cycle
            // (test_picklebuffer.test_cycle routes one through
            // `PickleBuffer._view`).
            if let Ok(exp) = m.exporter.try_borrow() {
                if let Some(exp) = exp.as_ref() {
                    visit.visit(exp);
                }
            }
            if let Ok(lent) = m.release_inner.try_borrow() {
                if let Some(lent) = lent.as_ref() {
                    if std::sync::Arc::strong_count(lent) == 1 {
                        visit.visit(lent);
                    }
                }
            }
        }
        Object::Slice(s) => {
            visit.visit(&s.start);
            visit.visit(&s.stop);
            visit.visit(&s.step);
        }
        Object::Property(p) => {
            for member in [&p.fget, &p.fset, &p.fdel] {
                if let Ok(v) = member.try_borrow() {
                    visit.visit(&v);
                }
            }
            if let Ok(doc) = p.doc.try_borrow() {
                visit.visit(&doc);
            }
        }
        Object::StaticMethod(o) | Object::ClassMethod(o) => {
            visit.visit(&o.func());
            if let Ok(d) = o.dict.try_borrow() {
                for (k, v) in d.iter() {
                    visit.visit(&k.0);
                    visit.visit(v);
                }
            }
        }
        Object::DictView(v) => {
            // A dict view holds only the *dict* (a shared `Rc`), so the
            // cycle edge to subtract is `view -> dict`; the dict's own
            // traversal accounts `dict -> entries` (bug #3680, test_dict
            // `test_container_iterator`). Visiting the entries here would
            // subtract edges the view doesn't actually hold.
            visit_rc::<PEEK, _, V>(visit, &v.dict, Object::Dict);
        }
        Object::Type(t) => {
            // Class dict + base list. Without this, classes that
            // close over a method that closes over the class
            // (a very common pattern via decorators) leak.
            if let Ok(dict) = t.dict.try_borrow() {
                for (k, v) in dict.iter() {
                    visit.visit(&k.0);
                    visit.visit(v);
                }
            }
            for base in t.bases.borrow().iter() {
                visit_rc::<PEEK, _, V>(visit, base, Object::Type);
            }
            // The MRO holds strong refs — including one to the class
            // itself (every class self-cycles through `mro[0]`). The
            // collector must subtract these internal edges or a class
            // can never collapse to gc_refs == 0.
            if let Ok(mro) = t.mro.try_borrow() {
                for entry in mro.iter() {
                    visit_rc::<PEEK, _, V>(visit, entry, Object::Type);
                }
            }
            if let Ok(meta) = t.metaclass.try_borrow() {
                if let Some(meta) = meta.as_ref() {
                    visit_rc::<PEEK, _, V>(visit, meta, Object::Type);
                }
            }
            // The `__mro__`/`__bases__` tuples the class keeps (see
            // `TypeObject::links_tuple`), the MRO's one holding the class.
            if let Ok(links) = t.link_tuples.try_borrow() {
                for tuple in [&links.0, &links.1].into_iter().flatten() {
                    visit.visit(tuple);
                }
            }
            // The cached instantiation plan holds strong refs to the
            // resolved `__new__`/`__init__` (usually aliases of the dict
            // entries visited above, but still *extra* edges). Without
            // subtracting them, a class whose `__init__` was ever called
            // keeps that function externally reachable, and a
            // `dict -> instance -> class -> __init__ -> __globals__`
            // exec cycle never collapses
            // (test_module.test_clear_dict_in_ref_cycle).
            if let Ok(plan) = t.instance_plan.try_borrow() {
                if let Some((_, plan)) = plan.as_ref() {
                    for slot in [&plan.user_new, &plan.init_fn] {
                        let Some(f) = slot else { continue };
                        visit.visit(f);
                        // A classmethod-form `__new__` is cached as a
                        // plan-private BoundMethod over the class — that
                        // wrapper is never itself a tracked candidate, so
                        // its edges (function + the class receiver) are
                        // this class's edges.
                        if let Object::BoundMethod(bm) = f {
                            visit.visit(&bm.function);
                            visit.visit(&bm.receiver);
                        }
                    }
                    // The plain-construction fast path's own handle on the
                    // same `__init__` is one more such edge.
                    if let Some((init, _)) = &plan.lean_init {
                        visit_rc::<PEEK, _, V>(visit, init, Object::Function);
                    }
                }
            }
        }
        Object::Function(f) => {
            // CPython `func_traverse` visits globals, defaults, kwdefaults,
            // closure, __dict__ and the slot values (annotations, qualname,
            // …). The `f -> __globals__ -> f` self-cycle that `exec(src, d)`
            // builds (`test_function`) closes through `globals`, so it must
            // be walked. A module-level function's globals is the module
            // namespace dict, which isn't a tracked candidate on its own —
            // the `by_id` lookup simply misses it, so visiting is harmless.
            visit_rc::<PEEK, _, V>(visit, &f.globals, Object::Dict);
            // `func_builtins` too. For the main interpreter this edge is
            // moot (its builtins dict is rooted from Rust for the process
            // lifetime), but a destroyed sub-interpreter's builtins dict
            // is held *only* by that interpreter's functions: without the
            // edge, every one of them counted as an external root, the
            // dict stayed Black, and everything reachable from it —
            // `__loader__` (its `_frozen_importlib.BuiltinImporter`), its
            // `open`, its `__import__` — pinned the whole module graph of
            // every closed interpreter for the life of the process.
            visit_rc::<PEEK, _, V>(visit, &f.builtins, Object::Dict);
            for d in &f.defaults {
                visit.visit(d);
            }
            for (_, v) in &f.kw_defaults {
                visit.visit(v);
            }
            visit.visit(f.closure.object());
            if let Some(attrs_rc) = f.attrs.try_borrow().ok().and_then(|a| a.clone()) {
                if let Ok(attrs) = attrs_rc.try_borrow() {
                    for (k, v) in attrs.iter() {
                        visit.visit(&k.0);
                        visit.visit(v);
                    }
                }
            }
            // (Of an unplanted seed, only its `__annotate__` is no string.)
            if let Ok(seed) = f.slot_seed.try_borrow() {
                if let Some(annotate) = seed.as_ref().and_then(|s| s.annotate()) {
                    visit.visit(annotate);
                }
            }
            if let Some(Ok(slots)) = f.slots_raw.get().map(RefCell::try_borrow) {
                for (k, v) in slots.iter() {
                    visit.visit(&k.0);
                    visit.visit(v);
                }
            }
        }
        Object::LazyIter(l) => l.gc_referents(&mut |c: &Object| visit.visit(c)),
        Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g) => {
            crate::generator_frame_traverse::<PEEK, V>(g, visit);
        }
        Object::Builtin(b) => visit_builtin_referents(b, &mut |c| visit.visit(c)),
        Object::Iter(_) | Object::Frame(_) | Object::Traceback(_) => {
            // The fields of these variants are private to the
            // module that defined them; the GC cooperates with
            // them via the external `*_traverse` helper, but
            // we don't crash if no helper is registered. (See
            // the `register_traverse` extension hook below.)
            run_external_traverse(obj, &mut |c: &Object| visit.visit(c));
        }
        _ => {}
    }
}

/// Called from `traverse_object` to give container types whose
/// fields are private to other modules (functions, generators,
/// frames, ...) a chance to participate. The hook table is
/// populated at interpreter init via [`register_traverse`].
///
/// The table holds plain function pointers, so it's `Send +
/// Sync` and lives in a `OnceLock`. Each thread sees the same
/// table — registrations are a global, additive operation.
fn run_external_traverse(obj: &Object, visit: &mut dyn FnMut(&Object)) {
    // The table is append-only and read lock-free (see `HookTable`); a
    // hook may re-enter the collector, and this function, on the same
    // thread.
    for (matches, traverse) in TRAVERSE_TABLE.iter(hook_kind(obj)) {
        if matches(obj) {
            traverse(obj, visit);
        }
    }
}

/// Walks the objects that a built-in function's closure holds, each once.
pub type BuiltinReferents = Box<dyn Fn(&mut dyn FnMut(&Object)) + Send + Sync>;

/// What the closures of some built-in functions hold, by the function's
/// address: those that hold objects of the program's, which may lead back to
/// the function (see [`register_builtin_referents`]).
static BUILTIN_REFERENTS: parking_lot::RwLock<
    Option<std::collections::HashMap<usize, BuiltinReferents, BuildHasherDefault<ObjectIdHasher>>>,
> = parking_lot::RwLock::new(None);

/// How many entries [`BUILTIN_REFERENTS`] has.
static N_BUILTIN_REFERENTS: AtomicUsize = AtomicUsize::new(0);

/// `walk` walks what the closure of `f`, a built-in function just made, holds.
/// It mustn't hold references of its own.
pub fn register_builtin_referents(
    f: &crate::sync::Rc<crate::object::BuiltinFn>,
    walk: BuiltinReferents,
) {
    let mut table = BUILTIN_REFERENTS.write();
    let table = table.get_or_insert_with(Default::default);
    table.insert(crate::sync::Rc::as_ptr(f) as usize, walk);
    N_BUILTIN_REFERENTS.store(table.len(), Ordering::Release);
}

/// The built-in function at `address` is dying.
#[inline]
pub(crate) fn forget_builtin_referents(address: usize) {
    if N_BUILTIN_REFERENTS.load(Ordering::Acquire) != 0 {
        forget_builtin_referents_slow(address);
    }
}

#[cold]
fn forget_builtin_referents_slow(address: usize) {
    let mut table = BUILTIN_REFERENTS.write();
    let Some(entries) = table.as_mut() else {
        return;
    };
    let gone = entries.remove(&address);
    N_BUILTIN_REFERENTS.store(entries.len(), Ordering::Release);
    drop(table);
    drop(gone);
}

/// Whether [`visit_builtin_referents`] knows `f`.
#[inline]
pub(crate) fn has_builtin_referents(f: &crate::sync::Rc<crate::object::BuiltinFn>) -> bool {
    N_BUILTIN_REFERENTS.load(Ordering::Acquire) != 0
        && BUILTIN_REFERENTS
            .read()
            .as_ref()
            .is_some_and(|t| t.contains_key(&(crate::sync::Rc::as_ptr(f) as usize)))
}

/// Walk what `f`'s closure holds, if [`register_builtin_referents`] was told.
fn visit_builtin_referents(
    f: &crate::sync::Rc<crate::object::BuiltinFn>,
    visit: &mut dyn FnMut(&Object),
) {
    if N_BUILTIN_REFERENTS.load(Ordering::Acquire) == 0 {
        return;
    }
    if let Some(walk) = BUILTIN_REFERENTS
        .read()
        .as_ref()
        .and_then(|t| t.get(&(crate::sync::Rc::as_ptr(f) as usize)))
    {
        walk(visit);
    }
}

/// [`HookTable`] kinds: a hook names the kinds of object its `matches` can
/// accept, and only an object of one of them is offered to it.
pub mod hook_kind {
    pub const INSTANCE: u8 = 1;
    pub const GENERATOR: u8 = 2;
    pub const ITER: u8 = 4;
    pub const FRAME: u8 = 8;
    pub const TRACEBACK: u8 = 16;
    pub const OTHER: u8 = 32;
    pub const ANY: u8 = u8::MAX;
}

/// `obj`'s [`hook_kind`].
#[inline]
fn hook_kind(obj: &Object) -> u8 {
    match obj {
        Object::Instance(_) => hook_kind::INSTANCE,
        Object::Generator(_) | Object::Coroutine(_) | Object::AsyncGenerator(_) => {
            hook_kind::GENERATOR
        }
        Object::Iter(_) => hook_kind::ITER,
        Object::Frame(_) => hook_kind::FRAME,
        Object::Traceback(_) => hook_kind::TRACEBACK,
        _ => hook_kind::OTHER,
    }
}

/// A small append-only registry of `(matches, hook)` function-pointer
/// pairs with lock-free reads: hooks are registered at interpreter
/// init and polled on every collection walk, so readers must not take a
/// lock (nor allocate) per object.
const HOOK_TABLE_CAP: usize = 16;

struct HookTable<H: Copy> {
    len: std::sync::atomic::AtomicUsize,
    slots: [std::sync::OnceLock<(fn(&Object) -> bool, H)>; HOOK_TABLE_CAP],
    /// Per [`hook_kind`] bit, the slots whose hook accepts that kind, as a
    /// bit set (published after the slot is filled).
    by_kind: [std::sync::atomic::AtomicU16; 8],
}

const _: () = assert!(HOOK_TABLE_CAP <= 16);

impl<H: Copy> HookTable<H> {
    const CAP: usize = HOOK_TABLE_CAP;

    const fn new() -> Self {
        Self {
            len: std::sync::atomic::AtomicUsize::new(0),
            slots: [const { std::sync::OnceLock::new() }; HOOK_TABLE_CAP],
            by_kind: [const { std::sync::atomic::AtomicU16::new(0) }; 8],
        }
    }

    fn push(&self, kinds: u8, matches: fn(&Object) -> bool, hook: H) {
        let i = self.len.fetch_add(1, Ordering::AcqRel);
        assert!(i < Self::CAP, "too many GC hook registrations");
        let _ = self.slots[i].set((matches, hook));
        for (bit, set) in self.by_kind.iter().enumerate() {
            if kinds & (1 << bit) != 0 {
                set.fetch_or(1 << i, Ordering::Release);
            }
        }
    }

    /// The hooks offered an object of [`hook_kind`] `kind`, in the order
    /// they were registered.
    #[inline]
    fn iter(&self, kind: u8) -> impl Iterator<Item = (fn(&Object) -> bool, H)> + '_ {
        let mut set = self.by_kind[(kind.trailing_zeros() & 7) as usize].load(Ordering::Acquire);
        std::iter::from_fn(move || {
            while set != 0 {
                let i = set.trailing_zeros() as usize;
                set &= set - 1;
                if let Some(&(m, h)) = self.slots[i].get() {
                    return Some((m, h));
                }
            }
            None
        })
    }
}

static TRAVERSE_TABLE: HookTable<fn(&Object, &mut dyn FnMut(&Object))> = HookTable::new();

/// Register a traverse callback. Called once per Object variant
/// whose fields are not directly visible to `traverse_object`.
pub fn register_traverse(
    matches: fn(&Object) -> bool,
    traverse: fn(&Object, &mut dyn FnMut(&Object)),
) {
    TRAVERSE_TABLE.push(hook_kind::ANY, matches, traverse);
}

/// [`register_traverse`] for a hook whose `matches` only accepts objects
/// of the [`hook_kind`]s in `kinds`.
pub fn register_traverse_for(
    kinds: u8,
    matches: fn(&Object) -> bool,
    traverse: fn(&Object, &mut dyn FnMut(&Object)),
) {
    TRAVERSE_TABLE.push(kinds, matches, traverse);
}

static CLEAR_TABLE: HookTable<fn(&Object)> = HookTable::new();

/// Called from `clear_object_fields` to let a type whose child
/// references live in module-private (or C-managed) memory break its
/// cycles during the collector's clear phase. The companion of
/// [`register_traverse`] (RFC 0044, WS4).
fn run_external_clear(obj: &Object) {
    for (matches, clear) in CLEAR_TABLE.iter(hook_kind(obj)) {
        if matches(obj) {
            clear(obj);
        }
    }
}

/// Register a clear callback, mirroring [`register_traverse`]. Invoked
/// during the collector's clear phase so a matching object can drop the
/// child references it holds outside the VM's view.
pub fn register_clear(matches: fn(&Object) -> bool, clear: fn(&Object)) {
    CLEAR_TABLE.push(hook_kind::ANY, matches, clear);
}

/// [`register_clear`] for a hook whose `matches` only accepts objects of
/// the [`hook_kind`]s in `kinds`.
pub fn register_clear_for(kinds: u8, matches: fn(&Object) -> bool, clear: fn(&Object)) {
    CLEAR_TABLE.push(kinds, matches, clear);
}

/// Empty the list, dictionary, or set that the instance `i` of a subclass is,
/// as `subtype_clear` has the base's `tp_clear` do. (One that is tracked by
/// itself is cleared as such too, but an instance that C made has none.) Who
/// else holds it, as a view of the dictionary does, goes on to see the items.
fn clear_own_value(i: &crate::types::PyInstance) {
    let Some(value) = i.native.get() else {
        return;
    };
    // (The items go once nothing is borrowed.)
    match value {
        Object::List(l) if crate::sync::Rc::strong_count(l) == 1 => {
            let items = l.try_borrow_mut().map(|mut l| std::mem::take(&mut *l));
            drop(items);
        }
        Object::Dict(d) if crate::sync::Rc::strong_count(d) == 1 => {
            let items = d.try_borrow_mut().map(|mut d| std::mem::take(&mut *d));
            drop(items);
        }
        Object::Set(s) if crate::sync::Rc::strong_count(s) == 1 => {
            let items = s.try_borrow_mut().map(|mut s| std::mem::take(&mut *s));
            drop(items);
        }
        _ => {}
    }
}

/// Drain a container's child references in place. Used during
/// the GC's clear phase to break cycles.
///
/// Returns `false` when the clear was *deferred*: an instance whose
/// `__dict__` is shared with another holder (`ref = obj.__dict__`,
/// then `obj` dies) keeps that dict intact — CPython's `subtype_clear`
/// only drops the instance's *reference* to the dict, and the dict
/// lives on for whoever else holds it (test_mailbox
/// `test_type_specific_attributes_removed_on_conversion` snapshots
/// `cls(msg).__dict__` of a temporary). The caller may retry once the
/// other dead holders have released their references.
pub fn clear_object_fields(obj: &Object) -> bool {
    // `try_borrow_mut` throughout: clear targets are unreachable, but
    // collections can run from allocation sites and the drop path —
    // a momentarily-borrowed container is left for the next pass
    // rather than panicking the interpreter.
    match obj {
        Object::List(l) => {
            if let Ok(mut v) = l.try_borrow_mut() {
                v.clear();
            }
        }
        Object::Dict(d) | Object::MappingProxy(d) | Object::SimpleNamespace(d) => {
            if let Ok(mut m) = d.try_borrow_mut() {
                m.clear();
            }
        }
        Object::Set(s) => {
            if let Ok(mut m) = s.try_borrow_mut() {
                m.clear();
            }
        }
        Object::Instance(i) => {
            // Drop any C-held child references (RFC 0044) *first*: a readied
            // extension type's `tp_clear` breaks cycles routed through
            // C-managed memory that the dict/slots clears below can't see, and
            // it typically reads its identity (`self._id`, …) back out of the
            // instance dict to find its side-table slot — so it must run while
            // that dict is still intact.
            run_external_clear(obj);
            clear_own_value(i);
            // (Most have split values alone, dropped in place.)
            if i.dict.published().is_none() {
                // SAFETY: both cells are read before anything runs code; the
                // values leave their block before any drops.
                unsafe {
                    if i.slots
                        .peek()
                        .is_some_and(crate::types::SlotStorage::is_empty_default)
                    {
                        if let Some(split) = i.dict.split_cell().peek_mut() {
                            split.clear_values();
                            return true;
                        }
                    }
                }
            }
            if let Ok(mut slots) = i.slots.try_borrow_mut() {
                if !slots.is_empty_default() {
                    *slots = crate::types::SlotStorage::default();
                }
            }
            if i.dict.published().is_none() {
                let values = i
                    .dict
                    .split_cell()
                    .try_borrow_mut()
                    .map(|mut s| s.take())
                    .unwrap_or_default();
                drop(values);
            }
            // (A dict subclass whose `__dict__` is its own payload holds
            // that dict twice itself.)
            let own_payload = i.dict_is_own_payload();
            if i.dict.strong_count() > 1 + usize::from(own_payload) {
                // Shared `__dict__`: leave its contents to the other
                // holder (see the doc comment).
                return false;
            }
            if let Some(dict) = i.dict.published() {
                if let Ok(mut m) = dict.try_borrow_mut() {
                    m.clear();
                }
            }
        }
        Object::ByteArray(b) => {
            if let Ok(mut v) = b.try_borrow_mut() {
                v.clear();
            }
        }
        Object::File(f) => {
            // Break `f.attr = f`-style cycles; the subsequent `Rc` drop runs
            // `PyFile::drop`, which closes the fd and queues the unclosed-file
            // `ResourceWarning` (test_io `test_garbage_collection`).
            if let Ok(mut attrs) = f.extra_attrs.try_borrow_mut() {
                attrs.clear();
            }
        }
        Object::Cell(c) => {
            let held = c
                .try_borrow_mut()
                .map(|mut v| std::mem::replace(&mut *v, Object::Unbound));
            drop(held);
        }
        Object::MemoryView(m) => {
            // Drop the `view->obj` edge (CPython `memory_clear` releases
            // the buffer). The backing bytes stay valid — only the
            // exporter reference participates in cycles.
            if let Ok(mut exp) = m.exporter.try_borrow_mut() {
                *exp = None;
            }
        }
        Object::Function(f) => {
            // Break the function's outgoing edges (CPython `func_clear`).
            // `globals` is intentionally left alone: it's a shared namespace
            // dict (a module's `__dict__` or the `exec` target), reclaimed as
            // its own candidate if it too is unreachable — clearing it here
            // could wipe a live module.
            if let Some(attrs_rc) = f.attrs.try_borrow().ok().and_then(|a| a.clone()) {
                if let Ok(mut attrs) = attrs_rc.try_borrow_mut() {
                    attrs.clear();
                }
            }
            if let Some(Ok(mut slots)) = f.slots_raw.get().map(RefCell::try_borrow_mut) {
                slots.clear();
            }
            if let Ok(mut seed) = f.slot_seed.try_borrow_mut() {
                seed.take();
            }
        }
        Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g) => {
            // Dropping the suspended frame box breaks the cycle
            // (the finalizer — close() — has already run by the
            // time clear is reached; see collect phase 5c).
            if let Ok(mut st) = g.state().try_borrow_mut() {
                *st = crate::object::GeneratorState::Finished;
            }
        }
        Object::Type(t) => {
            // An unreachable class: drop the dict entries and the MRO
            // (which holds the self-`Rc` every class is born with).
            // `bases` is an immutable Vec, but base edges point up to
            // parents that hold children only weakly, so they never
            // form a cycle on their own.
            if let Ok(mut dict) = t.dict.try_borrow_mut() {
                dict.clear();
            }
            if let Ok(mut mro) = t.mro.try_borrow_mut() {
                mro.clear();
            }
            if let Ok(mut links) = t.link_tuples.try_borrow_mut() {
                *links = (None, None);
            }
            if let Ok(mut meta) = t.metaclass.try_borrow_mut() {
                *meta = None;
            }
        }
        _ => {}
    }
    true
}

/// Look up `__del__` on the object's type and queue the
/// finalizer for invocation. Errors are swallowed and routed
/// through `sys.unraisablehook` upstream (the interpreter loop
/// owns that channel; here we just push the obj onto the
/// pending queue).
fn run_finalizer(obj: &Object) {
    if has_finalizer(obj) {
        crate::vm_singletons::push_pending_finalizer(obj.clone());
    }
}

/// True iff `obj` needs finalization when it becomes garbage:
/// instances whose class defines `__del__`, and generator-family
/// objects that haven't finished (closing them runs `finally`
/// blocks — CPython's `gen_dealloc` behavior).
fn has_finalizer(obj: &Object) -> bool {
    match obj {
        // The class's cached `__del__` verdict (reset whenever `__del__`
        // or the MRO changes), not an MRO walk per tracked instance.
        Object::Instance(inst) => inst.cls().instances_need_finalize(),
        // A generator that has never been started has nothing to clean
        // up: `close()` on it runs no Python. A *coroutine* still counts
        // unstarted — finalizing one that was never awaited emits the
        // RuntimeWarning.
        Object::Generator(g) => !g.is_finished() && !g.is_unstarted(),
        Object::Coroutine(g) | Object::AsyncGenerator(g) => !g.is_finished(),
        _ => false,
    }
}

/// The cycle collector is **process-global**, not per-thread.
///
/// RFC 0025 made the entire VM heap `Arc`-rooted: `Object` is `Send +
/// Sync` and a container allocated on one OS thread can be referenced
/// from another. A per-thread collector therefore cannot work — it
/// would never see (and so never break) a cycle whose links were
/// allocated on different threads, and a background `gc.collect()`
/// thread (CPython's documented pattern, exercised by
/// `test_weakref`/`test_gc`) would only ever sweep its own empty
/// state while the mutator thread's garbage grew without bound.
///
/// A single shared `GcState` matches CPython's one-collector-per-
/// interpreter model. It is safe because every mutation of a tracked
/// object and every collection happens under the GIL (so accesses are
/// serialized), and `GcState`'s interior `GilCell`s make each borrow
/// memory-safe even if that invariant is ever violated. The state is
/// never dropped (statics have no drop glue); process teardown
/// finalizes survivors via [`GcState::finalization_candidates`].
static GC_STATE: GcState = GcState::new();

pub fn with_state<R>(f: impl FnOnce(&GcState) -> R) -> R {
    f(&GC_STATE)
}

/// Convenience: track `obj` in the shared, process-global GC.
pub fn track(obj: &Object) {
    // A fresh empty list, set or dict (`[]`, the commonest container born,
    // `set()`, `{}`) holds nothing that could close a cycle: deferred
    // without the element scan.
    // SAFETY: guard-free views that end before anything runs.
    let empty = match obj {
        Object::List(l) => unsafe { l.peek_as_it_is() }.is_some_and(Vec::is_empty),
        Object::Set(st) => unsafe { st.peek() }.is_some_and(|m| m.is_empty()),
        Object::Dict(d) => unsafe { d.peek() }.is_some_and(|m| m.is_empty()),
        _ => false,
    };
    if empty {
        track_inert(obj);
        return;
    }
    // A frozenset of atomic values (`frozenset((1, 2, 3))`) can never be
    // part of a cycle, whatever happens later: it can't change. It isn't
    // registered (`gc.is_tracked` registers it on asking, as CPython tracks
    // every frozenset).
    if let Object::FrozenSet(fs) = obj {
        if fs.len() <= 64 && fs.iter().all(|k| is_atomic(&k.0)) {
            return;
        }
    }
    if let Object::Instance(inst) = obj {
        // The instance may have been born with deferred tracking; its
        // `__dict__` no longer needs to guard it.
        inst.clear_deferred_tracking();
    }
    // A module's namespace dict outlives the module object whenever
    // functions defined in it survive (their `__globals__`), so it must
    // be a collection candidate in its own right — a
    // `dict -> instance -> class -> method -> __globals__` cycle in a
    // dead module's namespace is otherwise immortal
    // (test_module.test_clear_dict_in_ref_cycle). The module's own
    // traversal visits the dict *object* (its single strong edge), and
    // the dict candidate accounts for the contents.
    // Likewise, a function's `__globals__` dict is the closing edge of
    // every `namespace -> object -> function -> __globals__` cycle. A
    // `types.ModuleType('foo')` namespace (an instance-internal dict
    // that never went through BuildMap) would otherwise never be a
    // candidate. CPython tracks every dict; we pair the tracking with
    // the objects that make the dict cycle-capable.
    // (A young function's dict is tracked when the function is flushed.)
    if let Object::Module(m) = obj {
        let dict = Object::Dict(m.dict.clone());
        with_state(|s| s.track(&dict));
    } else if let Object::Function(f) = obj {
        return with_state(|s| s.track_function(obj, f));
    }
    with_state(|s| s.track(obj));
}

/// [`track`] for a fresh generator, coroutine or async generator: it joins
/// its young set (see [`GcState::nurse_own`]), or is registered at once.
pub fn track_generator(obj: &Object) {
    let (Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g)) = obj else {
        track(obj);
        return;
    };
    with_state(|s| {
        if !s.nurse_own(&s.young_gens, g) {
            s.track_now(obj);
        }
    });
}

/// Track a list or dict that native code filled before publishing it (the
/// unpickler's results) as if it had been tracked at birth, while still
/// empty: it joins the deferred containers. Every collection promotes the
/// deferred containers that can anchor a cycle before its mark phase, so
/// the collector still sees every cycle.
#[inline]
pub fn track_built(obj: &Object) {
    if !GC_STATE.defer_container(obj) {
        track(obj);
    }
}

/// `obj`, a list, dict or set just built, tracked as [`track_built`] tracks
/// one. Every container that Python code can reach goes through this or a
/// tracking call of its own: one that the collector doesn't know keeps any
/// cycle it joins alive for good.
#[inline]
#[must_use]
pub fn built(obj: Object) -> Object {
    track_built(&obj);
    obj
}

/// Whether an automatic collection may be due: the request
/// [`GcState::note_gen0_alloc`] posts for the next safe point is pending. For
/// native code that builds a container, which leaves the building to a site
/// that can collect.
#[inline(always)]
pub(crate) fn collection_requested() -> bool {
    crate::hot_gates::load() & crate::hot_gates::GC_DUE != 0
}

/// A list of `items` that native code built, tracked as [`track_built`]
/// tracks one.
#[inline(never)]
pub fn built_list(items: Vec<Object>) -> Object {
    born_list(items)
}

/// [`built_list`] in line.
#[inline(always)]
pub(crate) fn born_list(items: Vec<Object>) -> Object {
    let list = crate::Rc::new(RefCell::new(items));
    let counts = crate::rc::strong_word(crate::Rc::as_ptr(&list));
    let held = GC_STATE.defer_counts(counts, Newborn::LIST);
    let obj = Object::List(list);
    if !held {
        track(&obj);
    }
    obj
}

/// [`built_list`] for a dict.
#[inline(never)]
pub fn built_dict(data: crate::object::DictData) -> Object {
    born_dict(data)
}

/// [`built_dict`] in line.
#[inline(always)]
pub(crate) fn born_dict(data: crate::object::DictData) -> Object {
    let dict = crate::Rc::new(RefCell::new(data));
    let counts = crate::rc::strong_word(crate::Rc::as_ptr(&dict));
    let held = GC_STATE.defer_counts(counts, Newborn::DICT);
    let obj = Object::Dict(dict);
    if !held {
        track(&obj);
    }
    obj
}

/// [`built_list`] for a set.
#[inline]
pub fn built_set(data: crate::object::SetData) -> Object {
    let obj = Object::Set(crate::Rc::new(crate::RefCell::new(data)));
    track_built(&obj);
    obj
}

/// Give up the collector's hold on an object that is dying, its weak count
/// `word`, which holds a mark: its place among the newborn containers or its
/// registry entry goes, as CPython unlinks a dying object, so that its
/// allocation is free with its last owner. The weak count that is left: as
/// it was where the collector's lists can't change now (a sweep or a
/// collection is walking them, and drops the dead it finds). The caller
/// stores it.
///
/// # Safety
///
/// The bias holds, `word` is the weak count of an allocation whose last
/// strong owner is releasing it, and no code can reach the object any more.
#[inline(always)]
pub(crate) unsafe fn let_go(word: &AtomicUsize) -> usize {
    let w = word.load(Ordering::Relaxed);
    let m = ((w >> 32) as u32).wrapping_sub(1);
    // SAFETY: per the caller.
    let gone = if (NEWBORN..TEMP_BIT).contains(&m) {
        unsafe { GC_STATE.give_up_newborn(word, m) }
    } else {
        m < NURSED && GC_STATE.give_up_entry(word, m)
    };
    if !gone {
        return w;
    }
    // (The mark goes, and the count of the handle that was there.)
    (w & u32::MAX as usize) - 1
}

/// [`let_go`] while counts are shared.
///
/// # Safety
///
/// `word` is the weak count of an allocation whose last strong owner has let
/// go of it, and released what it held, but not yet the owners' weak
/// reference.
pub(crate) unsafe fn let_go_shared(word: &AtomicUsize) {
    // SAFETY: per the caller.
    unsafe {
        if GcState::leave_container_nursery(word) {
            return;
        }
        let place = || mark::get(word).and_then(Newborn::decode);
        let Some((list, _)) = place() else { return };
        let Ok(mut items) = GC_STATE.newborn[list as usize].try_borrow_mut() else {
            return;
        };
        let Some((_, pos)) = place().filter(|p| p.0 == list) else {
            return;
        };
        let gone = Newborn::take_out(&mut items, pos);
        drop(items);
        drop(gone.into_weak());
    }
}

/// Every other thread has ended, and the calling one goes on with the GIL:
/// what is young is where that has it.
pub(crate) fn threads_are_gone() {
    GC_STATE.empty_all();
}

/// [`track`] for a fresh list, dict or set its builder knows holds only
/// atomic values (a `list(range(..))`): such a container is deferred
/// whatever it holds, so the element scan [`container_can_cycle`] would
/// make first is skipped.
pub fn track_inert(obj: &Object) {
    debug_assert!(!container_can_cycle(obj));
    with_state(|s| {
        if !s.defer_container(obj) {
            s.track_now(obj);
        }
    });
}

/// `counter += n` (wrapping) for a collector counter: a plain load and
/// store while the GIL serializes every writer, a locked read-modify-write
/// only in free-threaded mode.
#[inline(always)]
fn serial_add(counter: &AtomicUsize, n: usize) {
    // (The debug unit-test binary runs interpreters on concurrent threads
    // with no GIL between them: it keeps the locked form too.)
    if cfg!(debug_assertions) || crate::gil::free_threading_enabled() {
        counter.fetch_add(n, Ordering::AcqRel);
    } else {
        let v = counter.load(Ordering::Relaxed);
        counter.store(v.wrapping_add(n), Ordering::Release);
    }
}

/// Deferred instance tracking.
///
/// CPython tracks every instance of a Python-defined class at
/// allocation. A tracked object here costs an index entry and a weak
/// handle, which a temporary whose dict only ever holds ints doesn't
/// need. An instance that holds only atomic values ([`Object::is_gc_atomic`])
/// cannot take part in a cycle, so a fresh plain instance starts
/// *untracked* and its `__dict__` records the instance address as its
/// deferred owner. The first store that could put a non-atomic value
/// into the instance — any generic dict mutation (`DictData`'s
/// `DerefMut`), a slot store of a non-atomic value, a `__dict__`
/// replacement — tracks it through this function; so do `gc.is_tracked`
/// and weakref creation. An instance whose owner record is still set when
/// it dies is freed by its last `Arc` drop.
///
/// `owner` is the address recorded by [`crate::object::DictData`]; it is
/// 0 when the record was already taken. The instance is alive: it clears
/// the record from its `Drop` before its memory is released.
pub fn track_deferred_owner(owner: usize) {
    if owner == 0 {
        return;
    }
    let ptr = owner as *const crate::types::PyInstance;
    // SAFETY: `owner` was recorded from `Rc::as_ptr` of a live instance
    // by `PyInstance::new_deferred`, and every path that could release
    // the instance clears the record first (`PyInstance::drop`), so the
    // allocation is live and the strong count can be bumped.
    let inst = unsafe {
        crate::Rc::increment_strong_count(ptr);
        crate::Rc::from_raw(ptr)
    };
    // The dict's copy of the record was taken by the caller; clear the
    // instance's so `is_gc_deferred` stops claiming the collector has
    // never seen it.
    inst.deferred.set(false);
    track(&Object::Instance(inst));
}

/// [`track`] for the deferred instance `inst` once its records are
/// cleared (see `PyInstance::ensure_gc_tracked`): into the young set
/// directly when it's open, as `track` puts it there.
#[inline]
pub(crate) fn track_cleared_instance(inst: &crate::types::PyInstance) {
    if !GC_STATE.nurse_ref(&GC_STATE.young, inst) {
        track_deferred_owner(std::ptr::from_ref(inst) as usize);
    }
}

/// True while a collection (mark/sweep or weakref-only pass) is in
/// flight on the process-global collector. Used by the capi boundary to
/// suppress side-effectful bookkeeping (e.g. the C-drop reap queue) for
/// objects the collector itself marshals through transient C boxes.
pub fn collector_active() -> bool {
    with_state(|s| s.collecting.load(Ordering::Acquire))
}

/// True for the whole span of a `gc.collect()` *orchestration* — the
/// mark/sweep passes plus the interpreter-side drains of the `__del__`
/// finalizers those passes queued. CPython keeps `gcstate->collecting`
/// set while `finalize_garbage` invokes finalizers, and faulthandler's
/// bpo-44466 "Garbage-collecting" marker keys on exactly that; WeavePy's
/// collector can't call Python, so the finalizer phase happens outside
/// [`collector_active`]'s window and is tracked separately here.
static COLLECT_FINALIZER_PHASE: AtomicBool = AtomicBool::new(false);

pub fn set_collect_finalizer_phase(on: bool) {
    COLLECT_FINALIZER_PHASE.store(on, Ordering::Release);
}

/// The faulthandler dump's view: is a garbage collection in progress on
/// this process right now? Lock-free (plain atomic loads), so it is safe
/// to call from the fatal-signal handler.
pub fn collection_in_progress() -> bool {
    COLLECT_FINALIZER_PHASE.load(Ordering::Acquire) || collector_active()
}

/// Convenience: stop tracking `obj` (by identity) in the shared,
/// process-global GC. The inverse of [`track`]; backs the C-API
/// `PyObject_GC_UnTrack` (RFC 0044, WS4).
pub fn untrack(obj: &Object) {
    with_state(|s| s.untrack(obj));
}

/// Drop the collector's hold on the instance `inst`, which is dying and
/// recorded `slot` (not [`NO_SLOT`]): its place in the young set, or its
/// registry entry (see [`GcState::forget_instance`]).
#[inline]
pub fn forget_instance(inst: &crate::types::PyInstance, slot: u32) {
    with_state(|s| {
        if slot >= YOUNG_BIT {
            s.young_leave(&s.young, std::ptr::from_ref(inst));
        } else {
            s.forget_instance(slot, std::ptr::from_ref(inst) as usize);
        }
    });
}

/// Drop the collector's hold on the dying function `f`, as
/// [`forget_instance`].
#[inline]
pub(crate) fn forget_dying_function(f: &crate::object::PyFunction) {
    let slot = f.gc_slot.get();
    if slot == NO_SLOT {
        return;
    }
    with_state(|s| {
        if slot >= YOUNG_BIT {
            s.young_leave(&s.young_fns, std::ptr::from_ref(f));
        } else {
            s.forget_instance(slot, std::ptr::from_ref(f) as usize);
        }
    });
}

/// Drop the collector's hold on the dying generator `g`, as
/// [`forget_instance`].
#[inline]
pub(crate) fn forget_dying_generator(g: &crate::object::PyGenerator) {
    let slot = g.gc_slot.get();
    if slot == NO_SLOT {
        return;
    }
    with_state(|s| {
        if slot >= YOUNG_BIT {
            s.young_leave(&s.young_gens, std::ptr::from_ref(g));
        } else {
            s.forget_instance(slot, std::ptr::from_ref(g) as usize);
        }
    });
}

/// [`untrack`] for a registered generator only: one still in a young set
/// stays there. For a finished generator, which holds no frame (and so no
/// references a cycle could run through): finding it among thousands of
/// young entries would cost more than leaving it, and a dead entry is
/// dropped at the next flush.
pub fn untrack_generator(g: &crate::Rc<crate::object::PyGenerator>) {
    let slot = g.gc_slot.get();
    if slot < YOUNG_BIT {
        with_state(|s| s.untrack_slot(slot));
    }
}

/// Let go of `g`, a finished generator in the young set (see
/// `Interpreter::release_finished_gen`): holding no frame, it can close no
/// cycle.
#[inline]
pub fn forget_young_generator(g: &crate::Rc<crate::object::PyGenerator>) {
    with_state(|s| s.young_leave(&s.young_gens, crate::Rc::as_ptr(g)));
}

/// Reinitialise the process-global cycle collector's locks in a `fork(2)`
/// child. See [`GcState::reinit_after_fork_in_child`].
///
/// # Safety
///
/// Must run only on the lone surviving thread of a fork child.
pub unsafe fn reinit_after_fork_in_child() {
    // Launder the static's address into a raw `*mut` (forcing init via the
    // deref) so the field rebuilds don't go through a `&T -> *mut T` cast.
    let state: &GcState = &GC_STATE;
    unsafe {
        GcState::reinit_after_fork_in_child(std::ptr::from_ref(state).cast_mut());
    }
}

/// A value that can never (transitively) hold a reference back to a
/// container, and therefore can never be part of a reference cycle.
/// Mutable byte/scalar leaves qualify; everything else is treated as
/// potentially-cyclic so the collector errs toward tracking.
pub fn is_atomic(obj: &Object) -> bool {
    matches!(
        obj,
        Object::None
            | Object::Unbound
            | Object::Bool(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Float(_)
            | Object::Complex(_)
            | Object::Str(_)
            | Object::Bytes(_)
            | Object::ByteArray(_)
            | Object::Range(_)
    )
}

/// True if the freshly-built container `obj` holds at least one
/// non-atomic element and could therefore participate in a reference
/// cycle. A `list`/`dict`/`set` of only scalar leaves (ints, strs,
/// floats, …) can never close a cycle, so the collector skips it —
/// this is CPython's container-untracking optimization applied at
/// construction time, and it keeps numeric/string-heavy workloads off
/// the GC's books entirely.
/// `WP_GC_STATS`: print each collection's population (read once).
fn stats_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WP_GC_STATS").is_some())
}

/// `WP_ROOT_DBG`: print each collection's roots (read once).
fn root_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WP_ROOT_DBG").is_some())
}

/// The smallest deferral population worth compacting: below this, the
/// sweep's fixed cost outweighs what it reclaims.
const DEFERRED_FLOOR: usize = 4096;

/// How many young lists or dicts wait before their sets are handed to the
/// collector regardless (a weak handle holds a dead one's allocation until
/// then; collections normally flush them well before).
const YOUNG_CAP: usize = 8192;

/// How many containers may stay deferred at once. Past this the sweep
/// hands the whole set to the collector, which both bounds the weak
/// references parked here and restores the allocation pacing a program
/// that *accumulates* scalar containers would otherwise lose:
/// `test_gc.test_bug1055820c` grows a list of empty lists and requires a
/// collection to trigger within 10000 appends.
const DEFERRED_CAP: usize = 4096;

/// An element that cannot route a cycle back out of the container
/// holding it: an atomic value, or an instance whose own tracking is
/// still deferred — which by that deferral's invariant holds nothing but
/// atomic values itself, so `container -> instance -> scalars` is as far
/// as the chain goes. The first non-atomic store into such an instance
/// tracks it, and the sweep then re-reads its holders and promotes them.
///
/// An instance refers to its class too. That can't matter while the class is
/// a module's, but one made in a function may lead back to the container
/// through its methods' closures.
#[inline]
fn element_is_inert(obj: &Object) -> bool {
    match obj {
        // SAFETY: a read that runs no code.
        Object::Instance(i) => {
            i.is_gc_deferred() && unsafe { i.class.peek() }.is_some_and(|cls| !cls.may_die)
        }
        other => is_atomic(other),
    }
}

/// Whether every element of list, set or dict `obj` is inert, however
/// many there are ([`track_inert`]'s precondition, which
/// [`container_can_cycle`]'s capped scan can't confirm for a long one).
#[cfg_attr(not(debug_assertions), allow(dead_code))]
fn container_all_inert(obj: &Object) -> bool {
    match obj {
        Object::List(l) => {
            with_read::<true, _, _>(l, |v| v.iter().all(element_is_inert)).unwrap_or(false)
        }
        Object::Set(s) => with_read::<true, _, _>(s, |m| m.iter().all(|k| element_is_inert(&k.0)))
            .unwrap_or(false),
        Object::Dict(d) => with_read::<true, _, _>(d, |m| {
            m.iter()
                .all(|(k, v)| element_is_inert(&k.0) && element_is_inert(v))
        })
        .unwrap_or(false),
        _ => false,
    }
}

fn container_can_cycle(obj: &Object) -> bool {
    // A container past this size is registered without inspection: the
    // scan is per *element* while the registration it saves is per
    // *container*, so beyond a point it stops paying for itself — and an
    // unbounded scan would make `track` O(len) for `list(range(1e6))`.
    const SCAN_CAP: usize = 32;
    // (The scans run no code: a guard-free read is enough.)
    match obj {
        Object::List(l) => with_read::<true, _, _>(l, |v| {
            v.len() > SCAN_CAP || v.iter().any(|x| !element_is_inert(x))
        })
        .unwrap_or(true),
        Object::Set(s) => with_read::<true, _, _>(s, |m| {
            m.len() > SCAN_CAP || m.iter().any(|k| !element_is_inert(&k.0))
        })
        .unwrap_or(true),
        // (A `types.SimpleNamespace` holds its attributes in its dict.)
        Object::Dict(d) | Object::SimpleNamespace(d) => with_read::<true, _, _>(d, |m| {
            m.len() > SCAN_CAP
                || m.iter()
                    .any(|(k, v)| !element_is_inert(&k.0) || !element_is_inert(v))
        })
        .unwrap_or(true),
        // A tuple can only anchor a cycle through a non-atomic element. An
        // empty or all-scalar tuple (the interned `()`, `(1, 2)`, …) can never
        // close one, so it stays off the GC's books.
        Object::Tuple(t) => t.len() > SCAN_CAP || t.iter().any(|x| !element_is_inert(x)),
        // Any other container kind: be conservative and track.
        _ => true,
    }
}

/// Track a freshly-created mutable container (`list`/`dict`/`set`) with
/// the cycle collector, but only when it can actually participate in a
/// cycle (see [`container_can_cycle`]). Returns `true` when the object
/// was added to the tracked set, so the caller can decide whether to
/// run a threshold-driven young collection at the allocation site.
/// Track a memoryview that just recorded a buffer exporter. Only a
/// mutable-container exporter (an instance, list, …) can route a cycle
/// back through the view, so scalar exporters (`bytes`) stay untracked.
pub fn track_memoryview_exporter(mv: &Object, exporter: &Object) {
    debug_assert!(matches!(mv, Object::MemoryView(_)));
    if !is_atomic(exporter) {
        track(mv);
    }
}

pub fn track_if_cyclic(obj: &Object) -> bool {
    if container_can_cycle(obj) {
        track(obj);
        true
    } else {
        false
    }
}

/// See [`GcState::auto_collect_due`].
#[inline]
pub fn auto_collect_due() -> bool {
    with_state(GcState::auto_collect_due)
}

/// Convenience: threshold-driven automatic collection on the shared GC
/// (see [`GcState::maybe_auto_collect`]). Returns whether a collection
/// ran; the caller should then drain pending finalizers.
pub fn maybe_auto_collect() -> bool {
    with_state(GcState::maybe_auto_collect)
}

/// Whether the collector has `inst` on its books.
#[inline]
pub fn is_held(inst: &crate::types::PyInstance) -> bool {
    inst.gc_slot.get() != NO_SLOT
}

/// Convenience: is `obj` currently tracked by the cycle GC?
pub fn is_tracked(obj: &Object) -> bool {
    with_state(|s| s.is_tracked_obj(obj))
}

/// Convenience: claim `obj`'s finalizer (so a later collection
/// won't double-run `__del__`). Returns false if it was already
/// claimed (a tracked object that isn't claims it).
pub fn claim_finalizer(obj: &Object) -> bool {
    with_state(|s| s.claim_finalizer(obj)) != Some(true)
}

/// Whether `obj`'s finalizer has run (or started). Backs `gc.is_finalized`.
/// The object records it (CPython keeps the bit in the object's header), so
/// the answer survives the object's untracking and resurrection, and an
/// object born at a finalized one's address starts out unfinalized.
pub fn was_finalized(obj: &Object) -> bool {
    finalize_ran(obj)
}

/// Whether the finalizer of `obj`, an instance or a generator-family
/// object, has been claimed by a run (see `Interpreter::invoke_finalizer`).
#[inline]
fn finalize_ran(obj: &Object) -> bool {
    match obj {
        Object::Instance(i) => i.finalize_ran.get(),
        Object::Generator(g) | Object::Coroutine(g) | Object::AsyncGenerator(g) => {
            g.finalize_ran.get()
        }
        _ => false,
    }
}

/// See [`GcState::after_finalizers`].
#[inline]
pub(crate) fn after_finalizers() {
    with_state(GcState::after_finalizers);
}

/// Convenience: mark `id`'s finalizer as finished on the current thread's GC
/// (see [`GcState::complete_finalizer`]).
pub fn complete_finalizer(obj: &Object) {
    with_state(|s| s.complete_finalizer(obj));
}

/// Convenience: the live tracked objects with an unrun `__del__` (see
/// [`GcState::finalization_candidates`]).
pub fn finalization_candidates() -> Vec<Object> {
    with_state(|s| s.finalization_candidates())
}

thread_local! {
    /// Set when work for the interpreter's next safe point was queued on
    /// this thread: a finalizer resurrected by a dying object's `Drop`, a
    /// weakref callback, an unclosed resource's warning. The dispatch
    /// loops poll it between instructions, so the work runs before the
    /// instruction after the one that dropped the object — CPython runs
    /// it inside that instruction's `Py_DECREF`.
    static MAYBE_DEAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A pointer to the calling thread's pending-work flag, for a dispatch
/// loop that polls it after every instruction: one thread-local lookup
/// per loop entry instead of one per poll. Valid for the life of the
/// calling thread; only ever dereferenced on that thread.
#[inline]
pub(crate) fn maybe_dead_flag() -> *const std::cell::Cell<bool> {
    MAYBE_DEAD.with(std::ptr::from_ref)
}

/// Note that the current thread queued work for its next safe point.
/// Teardown-safe: a thread whose locals are gone has no next safe point.
#[inline]
pub fn mark_maybe_dead() {
    let _ = MAYBE_DEAD.try_with(|c| c.set(true));
}

/// Consume the pending-work flag, returning whether it was set.
#[inline]
pub fn take_maybe_dead() -> bool {
    MAYBE_DEAD.with(|c| c.replace(false))
}

/// Convenience: run a full collection on the shared GC. Returns the
/// number of objects collected.
pub fn collect_all() -> usize {
    // (What C dropped from lists goes too.)
    crate::sync::bring_all_back();
    with_state(|s| s.collect(N_GENERATIONS - 1))
}

/// Convenience: run a partial collection of generations
/// `0..=upto`.
pub fn collect_upto(upto: usize) -> usize {
    crate::sync::bring_all_back();
    with_state(|s| s.collect(upto))
}

/// Convenience: fire dead objects' weakref callbacks via a non-destructive
/// mark pass on the shared GC (see [`GcState::fire_dead_weakrefs`]). Used
/// from a blocking `Thread.join` to unblock idle `ThreadPoolExecutor`
/// workers without the teardown risk of a full collection.
pub fn fire_dead_weakrefs() {
    with_state(|s| s.fire_dead_weakrefs());
    crate::weakref_registry::sweep_dead_targets(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::Rc;
    use crate::sync::RefCell;

    use crate::object::DictData;

    #[test]
    fn registry_entries_stay_compact_and_slots_are_reused() {
        let _gil = crate::gil::hold_gil();
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Entry>(), 16);
        let state = GcState::new();
        let roots: Vec<_> = (0..3)
            .map(|_| Object::Dict(Rc::new(RefCell::new(DictData::default()))))
            .collect();
        for root in &roots {
            state.track_now(root);
        }
        let slab_len = state.reg.borrow().slab.len();
        state.untrack(&roots[1]);
        assert!(!state.is_tracked_obj(&roots[1]));
        let extra = Object::Dict(Rc::new(RefCell::new(DictData::default())));
        state.track_now(&extra);
        // The freed slot is the new entry's.
        assert_eq!(state.reg.borrow().slab.len(), slab_len);
        assert!(state.is_tracked_obj(&extra));
        for obj in [&roots[0], &roots[2], &extra] {
            assert_eq!(placement(&state, obj).map(|p| p.0), Some(0));
        }
    }

    /// `obj`'s generation (or [`GEN_FROZEN`]) and position in its list,
    /// checking that the list holds it there.
    fn placement(state: &GcState, obj: &Object) -> Option<(u8, u32)> {
        let reg = state.reg.borrow();
        let slot = reg.slot_of(obj)?;
        let e = reg.entry(slot);
        let list = if e.gen == GEN_FROZEN {
            &reg.frozen
        } else {
            &reg.gens[usize::from(e.gen)]
        };
        assert_eq!(list[e.pos as usize], slot);
        Some((e.gen, e.pos))
    }

    #[test]
    fn removals_keep_generation_and_frozen_positions() {
        let _gil = crate::gil::hold_gil();
        for frozen in [false, true] {
            let state = GcState::new();
            let roots: Vec<_> = (0..4)
                .map(|_| Object::Dict(Rc::new(RefCell::new(DictData::default()))))
                .collect();
            for root in &roots {
                state.track_now(root);
            }
            if frozen {
                state.freeze_all();
            }
            state.untrack(&roots[0]);
            assert!(!state.is_tracked_obj(&roots[0]));
            // The last member moved into the vacated position.
            assert_eq!(placement(&state, &roots[3]).unwrap().1, 0);
            state.untrack(&roots[2]);
            for root in [&roots[1], &roots[3]] {
                let (gen, _) = placement(&state, root).unwrap();
                assert_eq!(gen == GEN_FROZEN, frozen);
            }
            assert_eq!(state.freeze_count(), if frozen { 2 } else { 0 });
            state.untrack(&roots[1]);
            state.untrack(&roots[3]);
            assert_eq!(state.freeze_count(), 0);
            assert_eq!(state.population(), 0);
        }
    }

    #[test]
    fn gc_index_distributes_aligned_object_addresses() {
        use std::hash::BuildHasher;
        let hasher = BuildHasherDefault::<ObjectIdHasher>::default();
        // Exercise regular allocation strides at multiple address regions.
        // The unmodified word hash uses at most 512 of these 8192 buckets.
        for region in [0u64, 0x1_0000_0000, 0x6000_0000_0000] {
            for stride in [16u64, 32, 96, 192, 4096] {
                let mut buckets = [false; 8192];
                for index in 0..4096 {
                    let id = region + index * stride;
                    buckets[(hasher.hash_one(id) & 8191) as usize] = true;
                }
                assert!(buckets.into_iter().filter(|used| *used).count() > 2048);
            }
        }
    }

    #[test]
    fn live_roots_promote_freeze_and_untrack() {
        let _gil = crate::gil::hold_gil();
        let state = GcState::new();
        let roots: Vec<Object> = (0..4)
            .map(|_| Object::Dict(Rc::new(RefCell::new(DictData::default()))))
            .collect();
        for root in &roots {
            // See `track_and_untrack` on `track_now`.
            state.track_now(root);
        }
        for (collection, expected) in [(0, 1), (1, 2), (2, 2), (2, 2)] {
            assert_eq!(state.collect(collection), 0);
            for (slot, root) in roots.iter().enumerate() {
                assert_eq!(placement(&state, root), Some((expected, slot as u32)));
            }
        }
        state.freeze_all();
        assert_eq!(state.freeze_count(), roots.len());
        assert_eq!(state.collect(2), 0);
        for root in &roots {
            assert_eq!(placement(&state, root).unwrap().0, GEN_FROZEN);
        }
        state.untrack(&roots[1]);
        assert!(!state.is_tracked_obj(&roots[1]));
        assert_eq!(state.freeze_count(), 3);
        assert_eq!(placement(&state, &roots[3]).unwrap().1, 1);
        state.unfreeze_all();
        assert_eq!(state.freeze_count(), 0);
        for (slot, index) in [0, 3, 2].into_iter().enumerate() {
            assert_eq!(placement(&state, &roots[index]), Some((0, slot as u32)));
        }
        state.untrack(&roots[3]);
        assert!(!state.is_tracked_obj(&roots[3]));
        assert_eq!(placement(&state, &roots[2]).unwrap().1, 1);
    }

    #[test]
    fn track_and_untrack() {
        let _gil = crate::gil::hold_gil();
        let s = GcState::new();
        let d = Object::Dict(Rc::new(RefCell::new(DictData::default())));
        // `track_now`, not `track`: an empty dict holds nothing that could
        // close a cycle, so `track` would defer it (see `defer_container`).
        // This test is about the index's bookkeeping, not that policy.
        s.track_now(&d);
        assert!(s.is_tracked_obj(&d));
        s.untrack(&d);
        assert!(!s.is_tracked_obj(&d));
    }

    #[test]
    fn collect_clears_simple_cycle() {
        let _gil = crate::gil::hold_gil();
        let s = GcState::new();
        let dict = Rc::new(RefCell::new(DictData::default()));
        let outer = Object::Dict(dict.clone());
        s.track_now(&outer);
        // The dict references itself: a 1-cycle.
        dict.borrow_mut().insert(
            crate::object::DictKey(Object::from_static("self")),
            outer.clone(),
        );
        let weak = Rc::downgrade(&dict);
        drop(outer);
        drop(dict);
        // Only the cycle keeps the dict alive; the collector holds nothing.
        assert!(weak.upgrade().is_some());
        assert_eq!(s.collect(2), 1);
        assert!(weak.upgrade().is_none());
        assert_eq!(s.population(), 0);
    }

    #[test]
    fn tracked_objects_die_by_refcount() {
        let _gil = crate::gil::hold_gil();
        let s = GcState::new();
        let dict = Rc::new(RefCell::new(DictData::default()));
        let obj = Object::Dict(dict.clone());
        s.track_now(&obj);
        let weak = Rc::downgrade(&dict);
        drop(obj);
        drop(dict);
        // No collection ran: the entry is stale but owns nothing.
        assert!(weak.upgrade().is_none());
        assert_eq!(s.population(), 1);
        assert_eq!(s.collect(0), 0);
        assert_eq!(s.population(), 0);
    }

    #[test]
    fn freeze_unfreeze_round_trip() {
        let _gil = crate::gil::hold_gil();
        let s = GcState::new();
        let d = Object::Dict(Rc::new(RefCell::new(DictData::default())));
        // See `track_and_untrack` on `track_now`.
        s.track_now(&d);
        s.freeze_all();
        assert_eq!(s.freeze_count(), 1);
        s.unfreeze_all();
        assert_eq!(s.freeze_count(), 0);
    }
}
