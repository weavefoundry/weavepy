//! Split instance dictionaries: CPython's shared keys and inline values.
//!
//! An ordinary instance stores its attributes as a plain vector of values
//! whose names live once per class in a [`SharedKeys`] table, as long as
//! it assigns them in the order the class's first instances did (the
//! usual `__init__` shape). Constructing such an instance allocates no
//! hash table, and an attribute's position is the same in every instance,
//! so the indexed caches that address `__dict__` entries by insertion
//! order serve both layouts unchanged.
//!
//! Anything that needs the real `__dict__` (`vars(obj)`, a `del`, an
//! out-of-order or sixty-fifth attribute, the C API, pickling) goes
//! through [`InstDict::get`] or one of its siblings, which *materializes*
//! it: the values move into an ordinary [`DictData`] published in the
//! instance, and the instance keeps that dictionary from then on, as
//! CPython does. Only the hot paths that know about the split layout
//! avoid that step, so every other path sees exactly the dictionary it
//! always did.

use crate::object::{DictData, DictKey, Object};
use crate::shared_value::SharedStr;
use crate::sync::{LazyArc, Rc, RefCell};
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};

/// The most attribute names a class shares. CPython stops at 30
/// (`SHARED_KEYS_MAX_SIZE`), and reads a larger instance's dictionary in
/// place; here only split values are read in line, and the parsers,
/// consoles, and application objects that programs are built around often
/// have more than that.
/// (positions, and how many there are, fit a byte: see [`Moved`]).
pub const SHARED_KEYS_CAP: usize = FIRST_NAMES + MORE_NAMES + REST_NAMES;

/// How many of them the table itself has room for: more go in blocks of
/// their own ([`SharedKeys::more`] and [`SharedKeys::rest`]), so that a
/// class of a few pays nothing for them.
const FIRST_NAMES: usize = 30;
const MORE_NAMES: usize = 34;
const REST_NAMES: usize = 190;

/// Room for `N` names and their Python hashes.
struct NameSlots<const N: usize> {
    keys: [UnsafeCell<MaybeUninit<DictKey>>; N],
    hashes: [UnsafeCell<i64>; N],
}

impl<const N: usize> NameSlots<N> {
    const fn empty() -> Self {
        Self {
            keys: [const { UnsafeCell::new(MaybeUninit::uninit()) }; N],
            hashes: [const { UnsafeCell::new(0) }; N],
        }
    }

    /// The first of the first `n <= N` names equal to `name`, whose Python
    /// hash is `hash`.
    ///
    /// # Safety
    ///
    /// The first `n` are published.
    #[inline(always)]
    unsafe fn position(&self, n: usize, name: &str, hash: i64) -> Option<usize> {
        // SAFETY: published slots are never written again (one that is
        // removed leaves a table that nobody shares).
        let hashes = unsafe { std::slice::from_raw_parts(self.hashes.as_ptr().cast::<i64>(), n) };
        let mut i = 0;
        while i < n {
            if hashes[i] == hash
                // SAFETY: as above.
                && key_names_str(unsafe { (*self.keys[i].get()).assume_init_ref() }, name)
            {
                return Some(i);
            }
            i += 1;
        }
        None
    }
}

/// A class's attribute names for its split instance dictionaries, in the
/// order its instances first assigned them.
///
/// Append-only: a published name never moves or changes, and the table
/// never reallocates, so a reader needs only the published length.
/// Appends happen under the GIL, or under [`SharedKeys::writer`]'s lock
/// where there is none.
pub struct SharedKeys {
    len: AtomicUsize,
    /// One bit per published name's Python hash (`hash & 63`): a clear
    /// bit proves a name absent without comparing any.
    filter: AtomicU64,
    first: NameSlots<FIRST_NAMES>,
    /// The names after those: null until there is one.
    more: AtomicPtr<NameSlots<MORE_NAMES>>,
    /// And the names after those.
    rest: AtomicPtr<NameSlots<REST_NAMES>>,
    /// Tables made from this one by deletions (see [`Self::without`]), each
    /// with the [`Root`] it has here. Touched only under the GIL.
    derived: UnsafeCell<Vec<Rc<SharedKeys>>>,
    /// What this table was made from, while that table lives and remembers
    /// it. Touched only under the GIL.
    root: UnsafeCell<Option<Root>>,
    /// What tells this table from every other the process makes, and from
    /// itself before a name was last taken out of it (see
    /// [`Self::remove_at`]): never `0`. A memo with no class version to
    /// hold its table alive names the table by this, where its address
    /// would be the next table's once it died (a class made and dropped
    /// in a loop left the address of its names to a later class's, and a
    /// memo of "no such name among the first one" answered for names it
    /// had never seen).
    id: u64,
}

/// Where a table that deletions made came from: the first `n` names of the
/// table at `of`, less those at the positions `missing` (ascending). An
/// attribute that's assigned again after its deletion goes back to its
/// place there (see [`SplitValues::put_back`]).
struct Root {
    of: *const SharedKeys,
    n: usize,
    missing: Vec<u8>,
}

impl Root {
    /// The position in the root of this table's `i`th name.
    fn place(&self, i: usize) -> usize {
        self.missing
            .iter()
            .fold(i, |at, &m| at + usize::from(usize::from(m) <= at))
    }
}

/// The next [`SharedKeys::id`].
fn next_keys_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// SAFETY: names are published with release/acquire ordering and are
// immutable afterwards; the single writer is serialized by the GIL.
unsafe impl Send for SharedKeys {}
// SAFETY: as above.
unsafe impl Sync for SharedKeys {}

impl std::fmt::Debug for SharedKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries((0..self.len()).filter_map(|i| self.get(i)))
            .finish()
    }
}

impl Default for SharedKeys {
    fn default() -> Self {
        Self {
            len: AtomicUsize::new(0),
            filter: AtomicU64::new(0),
            first: NameSlots::empty(),
            more: AtomicPtr::new(std::ptr::null_mut()),
            rest: AtomicPtr::new(std::ptr::null_mut()),
            derived: UnsafeCell::new(Vec::new()),
            root: UnsafeCell::new(None),
            id: next_keys_id(),
        }
    }
}

impl SharedKeys {
    /// How many names are published.
    #[inline]
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Acquire)
    }

    /// Whether no name is published yet.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The places of the `i`th name and its hash.
    ///
    /// # Safety
    ///
    /// `i` is below the published length, or the caller is the writer, who
    /// has made room for it.
    #[inline(always)]
    unsafe fn slot(&self, i: usize) -> (*mut MaybeUninit<DictKey>, *mut i64) {
        if i < FIRST_NAMES {
            return (self.first.keys[i].get(), self.first.hashes[i].get());
        }
        let i = i - FIRST_NAMES;
        if i < MORE_NAMES {
            // SAFETY: made before the first name past `FIRST_NAMES` was
            // published, and freed with the table.
            let more = unsafe { &*self.more.load(Ordering::Acquire) };
            return (more.keys[i].get(), more.hashes[i].get());
        }
        // SAFETY: as above, before the first name past those.
        let rest = unsafe { &*self.rest.load(Ordering::Acquire) };
        let i = i - MORE_NAMES;
        (rest.keys[i].get(), rest.hashes[i].get())
    }

    /// The `i`th name's Python hash.
    ///
    /// # Safety
    ///
    /// `i` is below the published length.
    #[inline]
    unsafe fn hash_at(&self, i: usize) -> i64 {
        // SAFETY: the caller's contract.
        unsafe { *self.slot(i).1 }
    }

    /// The `i`th name.
    #[inline]
    pub fn get(&self, i: usize) -> Option<&DictKey> {
        if i < self.len() {
            // SAFETY: slots below the published length are initialized
            // and never written again.
            Some(unsafe { (*self.slot(i).0).assume_init_ref() })
        } else {
            None
        }
    }

    /// The first of the first `n` names equal to `name`, whose Python
    /// hash is `hash`.
    #[inline(always)]
    fn position_hashed(&self, n: usize, name: &str, hash: i64) -> Option<usize> {
        if self.filter.load(Ordering::Relaxed) & (1 << (hash & 63)) == 0 {
            return None;
        }
        let n = n.min(self.len());
        // SAFETY: the first `n` names are published.
        let hit = unsafe { self.first.position(n.min(FIRST_NAMES), name, hash) };
        if hit.is_none() && n > FIRST_NAMES {
            return self.position_in_more(n - FIRST_NAMES, name, hash);
        }
        hit
    }

    /// [`Self::position_hashed`] among the first `n` of the names past
    /// [`FIRST_NAMES`], which are published.
    #[inline(never)]
    fn position_in_more(&self, n: usize, name: &str, hash: i64) -> Option<usize> {
        // SAFETY: as in `slot`.
        let more = unsafe { &*self.more.load(Ordering::Acquire) };
        // SAFETY: the caller's word.
        if let Some(i) = unsafe { more.position(n.min(MORE_NAMES), name, hash) } {
            return Some(FIRST_NAMES + i);
        }
        let n = n.checked_sub(MORE_NAMES).filter(|&n| n != 0)?;
        // SAFETY: as in `slot`.
        let rest = unsafe { &*self.rest.load(Ordering::Acquire) };
        // SAFETY: the caller's word.
        unsafe { rest.position(n, name, hash) }.map(|i| FIRST_NAMES + MORE_NAMES + i)
    }

    /// The first of the first `n` names equal to `name`: by the hashes of
    /// the names in a long table.
    #[inline]
    fn position_named(&self, n: usize, name: &SharedStr) -> Option<usize> {
        if n > FIRST_NAMES {
            return self.position_hashed(n, name.as_str(), SharedStr::hash_cached(name));
        }
        (0..n).find(|&i| self.get(i).is_some_and(|k| key_names(k, name)))
    }

    /// How many leading names are not `name` (Python hash `hash`): its
    /// position, or all of them when none is. An instance holding no more
    /// values than this has no attribute `name`.
    pub(crate) fn names_before(&self, name: &str, hash: i64) -> usize {
        let n = self.len();
        self.position_hashed(n, name, hash).unwrap_or(n)
    }

    /// Publish the `str` name `name` as the next name; `None` when the
    /// table is full. The caller holds the GIL outside free-threaded mode.
    fn push(&self, name: &SharedStr) -> Option<usize> {
        self.push_key(
            DictKey(Object::Str(name.clone())),
            crate::object::py_str_hash(name),
        )
    }

    /// Publish `name` as the `n`th name, when the table has `n` names, or
    /// another thread has just published the same one there.
    fn push_at(&self, n: usize, name: &SharedStr) -> bool {
        let _writing = Self::writer();
        match self.get(n) {
            Some(k) => key_names(k, name),
            None => self.len() == n && self.push(name).is_some(),
        }
    }

    /// The right to append names to a table, which the GIL gives while there
    /// is one. (One lock for all of them: a class's names come once.)
    fn writer() -> Option<std::sync::MutexGuard<'static, ()>> {
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        crate::gil::free_threading_enabled().then(|| {
            WRITER
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        })
    }

    /// Remove the `i`th name, closing up the rest: only for a table no
    /// one else holds (an instance's private names, see
    /// [`SplitValues::remove_str`]).
    fn remove_at(&mut self, i: usize) {
        let n = *self.len.get_mut();
        if i >= n {
            return;
        }
        // SAFETY: `&mut self` is exclusive; the first `n` names are
        // initialized, the `i`th drops once, and the later ones move down
        // one slot each.
        unsafe {
            (*self.slot(i).0).assume_init_drop();
            for k in i + 1..n {
                let ((from, hash), (to, to_hash)) = (self.slot(k), self.slot(k - 1));
                (*to).write((*from).assume_init_read());
                *to_hash = *hash;
            }
        }
        *self.len.get_mut() = n - 1;
        let mut filter = 0u64;
        for k in 0..n - 1 {
            // SAFETY: below the length.
            filter |= 1 << (unsafe { self.hash_at(k) } & 63);
        }
        *self.filter.get_mut() = filter;
        // The tables derived from the old names no longer derive from these,
        // nor do these from another's.
        self.forget_derived();
        *self.root.get_mut() = None;
        // (Nor does what was remembered of the old names hold.)
        self.id = next_keys_id();
    }

    /// The tables made from this one stand alone from here on.
    fn forget_derived(&mut self) {
        for t in self.derived.get_mut().drain(..) {
            // SAFETY: GIL-serialized (see `Self::root`).
            unsafe { *t.root.get() = None };
        }
    }

    /// The first `n` names less the `i`th (`i + 1 < n <= len`), as a table
    /// of their own: the one an earlier deletion of the same shape made,
    /// when this table remembers it, so instances that delete the same
    /// attributes share their tables, as they share their class's
    /// (deletions in `__enter__`, say). The caller holds the GIL.
    fn without(&self, n: usize, i: usize) -> Rc<SharedKeys> {
        // SAFETY: GIL-serialized; nothing below reaches this cell again.
        if let Some(root) = unsafe { &*self.root.get() } {
            if n + root.missing.len() == root.n {
                let mut missing = root.missing.clone();
                missing.push(root.place(i) as u8);
                missing.sort_unstable();
                // SAFETY: a root that dies leaves no table this word of it.
                return unsafe { &*root.of }.less(root.n, missing);
            }
        }
        self.less(n, vec![i as u8])
    }

    /// The first `n` names less those at `missing` (ascending, each below
    /// `n`), as a table of their own (see [`Self::without`]): this one when
    /// that's none. A remembered table may have grown since it was made
    /// (appends of later stores), but its first names stay these. The caller
    /// holds the GIL, and this table is a counted one.
    fn less(&self, n: usize, missing: Vec<u8>) -> Rc<SharedKeys> {
        const DERIVED_CAP: usize = 16;
        if missing.is_empty() {
            let this = std::ptr::from_ref(self);
            // SAFETY: a table is shared only by counted handles.
            return unsafe {
                Rc::increment_strong_count(this);
                Rc::from_raw(this)
            };
        }
        // SAFETY: GIL-serialized; nothing below reaches this list again
        // (building a table runs no code).
        let derived = unsafe { &mut *self.derived.get() };
        // SAFETY: as above.
        let same = |t: &&Rc<SharedKeys>| unsafe {
            (*t.root.get())
                .as_ref()
                .is_some_and(|r| r.n == n && r.missing == missing)
        };
        if let Some(t) = derived.iter().find(same) {
            return t.clone();
        }
        let fresh = SharedKeys::default();
        for k in (0..n).filter(|&k| !missing.contains(&(k as u8))) {
            let key = self.get(k).expect("a set value's name").clone();
            // SAFETY: slot `k` is published (below the length).
            fresh.push_key(key, unsafe { self.hash_at(k) });
        }
        let fresh = Rc::new(fresh);
        if derived.len() < DERIVED_CAP {
            // SAFETY: as above.
            unsafe {
                *fresh.root.get() = Some(Root {
                    of: self,
                    n,
                    missing,
                });
            }
            derived.push(fresh.clone());
        }
        fresh
    }

    /// Where an instance that holds the first `n` of these names, and not
    /// `name`, puts `name` back in the place it had before a deletion: the
    /// names with it there, and its position among them. `None` for a name
    /// that no deletion took out of these.
    fn place_back(&self, n: usize, name: &SharedStr) -> Option<(Rc<SharedKeys>, usize)> {
        if crate::gil::free_threading_enabled() {
            return None;
        }
        // SAFETY: GIL-serialized; nothing below writes this cell.
        let root = unsafe { &*self.root.get() }.as_ref()?;
        if n + root.missing.len() != root.n {
            return None;
        }
        // SAFETY: as in `without`.
        let of = unsafe { &*root.of };
        let j = root
            .missing
            .iter()
            .position(|&m| of.get(usize::from(m)).is_some_and(|k| key_names(k, name)))?;
        let mut missing = root.missing.clone();
        let at = usize::from(missing.remove(j)) - j;
        Some((of.less(root.n, missing), at))
    }

    /// [`Self::push`] of a name key whose Python hash is `hash`.
    fn push_key(&self, key: DictKey, hash: i64) -> Option<usize> {
        let n = self.len.load(Ordering::Relaxed);
        if n >= SHARED_KEYS_CAP {
            return None;
        }
        if n >= FIRST_NAMES && self.more.load(Ordering::Relaxed).is_null() {
            let more = Box::into_raw(Box::new(NameSlots::empty()));
            self.more.store(more, Ordering::Release);
        }
        if n >= FIRST_NAMES + MORE_NAMES && self.rest.load(Ordering::Relaxed).is_null() {
            let rest = Box::into_raw(Box::new(NameSlots::empty()));
            self.rest.store(rest, Ordering::Release);
        }
        // SAFETY: slot `n` is unpublished, so no reader can see it, and
        // the GIL serializes writers.
        unsafe {
            let (name, hashed) = self.slot(n);
            (*name).write(key);
            *hashed = hash;
        }
        self.filter.fetch_or(1 << (hash & 63), Ordering::Relaxed);
        self.len.store(n + 1, Ordering::Release);
        Some(n)
    }
}

impl Drop for SharedKeys {
    fn drop(&mut self) {
        self.forget_derived();
        let n = *self.len.get_mut();
        for i in 0..n {
            // SAFETY: the first `n` slots are initialized, and each is
            // dropped once here.
            unsafe { (*self.slot(i).0).assume_init_drop() };
        }
        let more = *self.more.get_mut();
        if !more.is_null() {
            // SAFETY: made by `Box::into_raw`, and this table's alone.
            drop(unsafe { Box::from_raw(more) });
        }
        let rest = *self.rest.get_mut();
        if !rest.is_null() {
            // SAFETY: as above.
            drop(unsafe { Box::from_raw(rest) });
        }
    }
}

/// `a == b` for attribute names without a call into `memcmp`: they are
/// short and almost always differ in length or the first byte.
#[inline(always)]
fn name_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    // Two loads that overlap cover up to twice their size.
    let n = a.len();
    let eight = |s: &[u8], at: usize| {
        let mut w = [0; 8];
        w.copy_from_slice(&s[at..at + 8]);
        u64::from_ne_bytes(w)
    };
    let four = |s: &[u8], at: usize| {
        let mut w = [0; 4];
        w.copy_from_slice(&s[at..at + 4]);
        u32::from_ne_bytes(w)
    };
    match n {
        17.. => a == b,
        8..=16 => eight(a, 0) == eight(b, 0) && eight(a, n - 8) == eight(b, n - 8),
        4..=7 => four(a, 0) == four(b, 0) && four(a, n - 4) == four(b, n - 4),
        0 => true,
        _ => a[0] == b[0] && a[n / 2] == b[n / 2] && a[n - 1] == b[n - 1],
    }
}

/// Whether the `str` key `key` names `name`: identity first (names are
/// interned on both sides), then contents.
#[inline]
fn key_names(key: &DictKey, name: &SharedStr) -> bool {
    matches!(&key.0, Object::Str(s) if SharedStr::ptr_eq(s, name) || name_eq(s, name))
}

/// [`key_names`] for a borrowed name.
#[inline]
fn key_names_str(key: &DictKey, name: &str) -> bool {
    matches!(&key.0, Object::Str(s) if name_eq(s, name))
}

/// A name's last position among a class's shared names (see
/// [`SplitValues::holds_memo`]): the names table's id (`0`, none yet) and
/// the position. Touched only under the GIL.
#[derive(Default, Debug)]
pub struct NameMemo(std::cell::UnsafeCell<(u64, u32)>);

// SAFETY: read and written only under the GIL (never in free-threaded
// mode, whose paths don't consult it).
unsafe impl Sync for NameMemo {}
// SAFETY: as above.
unsafe impl Send for NameMemo {}

/// A name's position in the names table it was last found in (see
/// [`SplitValues::get_memo`]). A hit is verified against the table, so a
/// stale or torn pair only costs a search.
#[derive(Default, Debug)]
pub struct PosMemo {
    keys: AtomicUsize,
    pos: AtomicUsize,
    /// The address of the name's text in the table (a hit whose name
    /// sits at the same address, with the same hash, needs no compare).
    text: AtomicUsize,
}

impl PosMemo {
    pub const fn new() -> Self {
        Self {
            keys: AtomicUsize::new(0),
            pos: AtomicUsize::new(0),
            text: AtomicUsize::new(0),
        }
    }
}

/// The address of a `str` key's text (0 for any other key).
#[inline(always)]
fn key_text(key: &DictKey) -> usize {
    match &key.0 {
        Object::Str(s) => s.as_ptr() as usize,
        _ => 0,
    }
}

/// The header of an instance's split values allocation; the values
/// follow it.
#[repr(C)]
struct SplitHeader {
    /// An owned strong reference to the class's shared names.
    keys: *const SharedKeys,
    len: u32,
    cap: u16,
    /// A slot past the capacity holds the [`Moved`] list.
    tail: bool,
    /// How many of its entries count.
    moved: u8,
}

/// The attributes that were deleted and assigned again, which lie in the
/// places that they had and come later in `__dict__`'s order: the position
/// of each, and how many of the names, by position, come before it, those
/// first that moved first.
type Moved = [[u8; 2]; MOVED_CAP];
const MOVED_CAP: usize = 8;
const _: () = assert!(std::mem::size_of::<Moved>() == std::mem::size_of::<Object>());

/// An instance's split attribute values: `values[i]` belongs to
/// `keys[i]`, and the instance holds exactly the first `len` shared
/// names. One pointer wide; the names, length and capacity live in the
/// values allocation's header.
#[derive(Default)]
pub struct SplitValues {
    block: Option<std::ptr::NonNull<SplitHeader>>,
}

// SAFETY: the block is owned exclusively; its contents are `Send`/`Sync`
// objects and a shared-keys reference.
unsafe impl Send for SplitValues {}
// SAFETY: as above; shared access is read-only.
unsafe impl Sync for SplitValues {}

impl std::fmt::Debug for SplitValues {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl Drop for SplitValues {
    fn drop(&mut self) {
        let Some(block) = self.block.take() else {
            return;
        };
        // SAFETY: the block is ours; its first `len` values are
        // initialized and its `keys` holds one strong count (or is null).
        unsafe {
            let h = block.as_ptr();
            std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(
                Self::values_ptr(h),
                (*h).len as usize,
            ));
            if !(*h).keys.is_null() {
                drop(Rc::from_raw((*h).keys));
            }
            Self::free(h);
        }
    }
}

impl SplitValues {
    /// Where native code finds a split block's parts: the block pointer
    /// (null when empty) within the values, and the shared names' pointer,
    /// the `u32` length and the first value within a block.
    pub(crate) const BLOCK_OFFSET: usize = std::mem::offset_of!(Self, block);
    pub(crate) const KEYS_OFFSET: usize = std::mem::offset_of!(SplitHeader, keys);
    pub(crate) const LEN_OFFSET: usize = std::mem::offset_of!(SplitHeader, len);
    pub(crate) const CAP_OFFSET: usize = std::mem::offset_of!(SplitHeader, cap);
    pub(crate) const VALUES_OFFSET: usize = std::mem::size_of::<SplitHeader>();

    /// Free the block at `h`.
    ///
    /// # Safety
    ///
    /// It's live, owns nothing any more, and isn't used again.
    #[inline(always)]
    unsafe fn free(h: *mut SplitHeader) {
        // SAFETY: the caller's contract.
        unsafe {
            let slots = (*h).cap as usize + usize::from((*h).tail);
            std::alloc::dealloc(h.cast(), Self::layout(slots));
        }
    }

    /// The entries of the [`Moved`] list.
    #[inline]
    fn moved(&self) -> &[[u8; 2]] {
        match self.block {
            // SAFETY: the block is live while owned; one with entries has a
            // slot for them past its capacity, `moved` of them written.
            Some(b) => unsafe {
                let h = b.as_ptr();
                if (*h).moved == 0 {
                    return &[];
                }
                let list = Self::values_ptr(h).add((*h).cap as usize);
                std::slice::from_raw_parts(list.cast(), (*h).moved as usize)
            },
            None => &[],
        }
    }

    /// Change the [`Moved`] list.
    fn edit_moved(&mut self, f: impl FnOnce(&mut Vec<[u8; 2]>)) {
        let mut list = self.moved().to_vec();
        f(&mut list);
        let Some(b) = self.block else {
            return;
        };
        let h = b.as_ptr();
        // SAFETY: as in `moved`; `put_back` makes the slot before it adds an
        // entry, and never more of them than it holds.
        unsafe {
            debug_assert!(list.is_empty() || ((*h).tail && list.len() <= MOVED_CAP));
            let to = Self::values_ptr(h).add((*h).cap as usize);
            std::ptr::copy_nonoverlapping(list.as_ptr(), to.cast(), list.len());
            (*h).moved = list.len() as u8;
        }
    }

    /// The positions in `__dict__`'s order; `None` when that's theirs.
    fn order(&self) -> Option<Vec<usize>> {
        let moved = self.moved();
        if moved.is_empty() {
            return None;
        }
        let n = self.len();
        let mut out = Vec::with_capacity(n);
        let mut next = moved.iter().peekable();
        for k in 0..=n {
            while let Some(m) = next.next_if(|m| usize::from(m[1]) <= k || k == n) {
                out.push(usize::from(m[0]));
            }
            if k < n && !moved.iter().any(|m| usize::from(m[0]) == k) {
                out.push(k);
            }
        }
        Some(out)
    }

    #[inline]
    fn layout(cap: usize) -> std::alloc::Layout {
        std::alloc::Layout::new::<SplitHeader>()
            .extend(std::alloc::Layout::array::<Object>(cap).expect("split capacity"))
            .expect("split layout")
            .0
            .pad_to_align()
    }

    /// The first value slot of the block at `h`.
    #[inline(always)]
    fn values_ptr(h: *mut SplitHeader) -> *mut Object {
        // SAFETY: the values start right after the header (both are
        // word-aligned), inside the block's allocation.
        unsafe { h.add(1).cast::<Object>() }
    }

    /// The shared names, while any value is (or was) set.
    #[inline(always)]
    fn keys(&self) -> Option<&SharedKeys> {
        let h = self.block?.as_ptr();
        // SAFETY: a non-null `keys` is a live strong reference owned by
        // the block, which outlives `&self`.
        unsafe { (*h).keys.as_ref() }
    }

    /// The shared names' address and how many of them come before `name`
    /// (Python hash `hash`; all of them when it isn't one): values laid
    /// out over those names that hold no more than that many don't hold
    /// the name. `None` with no names.
    pub(crate) fn names_before(&self, name: &str, hash: i64) -> Option<(usize, usize)> {
        let keys = self.keys()?;
        Some((
            std::ptr::from_ref(keys) as usize,
            keys.names_before(name, hash),
        ))
    }

    /// The shared names' address (`0` none) and how many values are set.
    #[inline(always)]
    pub fn keys_and_len(&self) -> (usize, usize) {
        match self.block {
            // SAFETY: the block is live while owned.
            Some(b) => unsafe {
                let h = b.as_ptr();
                ((*h).keys as usize, (*h).len as usize)
            },
            None => (0, 0),
        }
    }

    /// How many attributes are set.
    #[inline(always)]
    pub fn len(&self) -> usize {
        match self.block {
            // SAFETY: the block is live while owned.
            Some(b) => unsafe { (*b.as_ptr()).len as usize },
            None => 0,
        }
    }

    /// Whether no attribute is set.
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Every value, by position.
    #[inline(always)]
    pub fn values(&self) -> &[Object] {
        match self.block {
            // SAFETY: the first `len` values are initialized.
            Some(b) => unsafe {
                std::slice::from_raw_parts(Self::values_ptr(b.as_ptr()), (*b.as_ptr()).len as usize)
            },
            None => &[],
        }
    }

    /// The `i`th name and value, in assignment order.
    #[inline]
    pub fn entry(&self, i: usize) -> Option<(&DictKey, &Object)> {
        let i = match self.order() {
            Some(order) => *order.get(i)?,
            None => i,
        };
        Some((self.keys()?.get(i)?, self.values().get(i)?))
    }

    /// [`Self::values`], writable.
    #[inline(always)]
    fn values_mut(&mut self) -> &mut [Object] {
        match self.block {
            // SAFETY: as above, and `&mut self` is exclusive.
            Some(b) => unsafe {
                std::slice::from_raw_parts_mut(
                    Self::values_ptr(b.as_ptr()),
                    (*b.as_ptr()).len as usize,
                )
            },
            None => &mut [],
        }
    }

    /// Give the block room for `cap` values, no fewer than it has (or make
    /// one, with no names), and for the [`Moved`] list, if it has that or
    /// `tail`.
    fn regrow(&mut self, cap: usize, tail: bool) {
        let cap = cap.min(SHARED_KEYS_CAP);
        let (old_cap, old_tail) = match self.block {
            // SAFETY: the block is live while owned.
            Some(b) => unsafe { ((*b.as_ptr()).cap as usize, (*b.as_ptr()).tail) },
            None => (0, false),
        };
        let tail = tail || old_tail;
        let new_layout = Self::layout(cap + usize::from(tail));
        // SAFETY: a nonzero-size layout; a grown block keeps its header and
        // initialized prefix (realloc copies them). (The block is allocated
        // with the header's alignment.)
        #[allow(clippy::cast_ptr_alignment)]
        let h = unsafe {
            match self.block {
                Some(b) => std::alloc::realloc(
                    b.as_ptr().cast(),
                    Self::layout(old_cap + usize::from(old_tail)),
                    new_layout.size(),
                ),
                None => std::alloc::alloc(new_layout),
            }
        }
        .cast::<SplitHeader>();
        let Some(h) = std::ptr::NonNull::new(h) else {
            std::alloc::handle_alloc_error(new_layout);
        };
        // SAFETY: `h` is a live block of `cap` slots, and one more with a
        // tail, which moves with the capacity's end.
        unsafe {
            if self.block.is_none() {
                h.as_ptr().write(SplitHeader {
                    keys: std::ptr::null(),
                    len: 0,
                    cap: 0,
                    tail: false,
                    moved: 0,
                });
            }
            if old_tail {
                let values = Self::values_ptr(h.as_ptr());
                std::ptr::copy(values.add(old_cap), values.add(cap), 1);
            }
            (*h.as_ptr()).cap = cap as u16;
            (*h.as_ptr()).tail = tail;
        }
        self.block = Some(h);
    }

    /// Store `value` under `name`, an attribute that was deleted, in the
    /// place that it had: values over the class's names are so again, and
    /// compiled code reads them in place. `Err` hands the value back, for a
    /// name that wasn't or when too many have moved.
    #[cold]
    fn put_back(&mut self, name: &SharedStr, value: Object) -> Result<(), Object> {
        let n = self.len();
        let Some((keys, i)) = self.keys().and_then(|k| k.place_back(n, name)) else {
            return Err(value);
        };
        if self.moved().len() == MOVED_CAP {
            return Err(value);
        }
        let Some(b) = self.block else {
            return Err(value);
        };
        // SAFETY: the block is live while owned.
        let (cap, tail) = unsafe { ((*b.as_ptr()).cap as usize, (*b.as_ptr()).tail) };
        if n == cap || !tail {
            self.regrow(if n == cap { n + 1 } else { cap }, true);
        }
        let h = self.block.expect("there was one").as_ptr();
        // SAFETY: there's room for another value; those from `i` on move up
        // one slot each, and the block's names are released once.
        unsafe {
            let values = Self::values_ptr(h);
            std::ptr::copy(values.add(i), values.add(i + 1), n - i);
            values.add(i).write(value);
            (*h).len = n as u32 + 1;
            drop(Rc::from_raw(std::mem::replace(
                &mut (*h).keys,
                Rc::into_raw(keys),
            )));
        }
        self.edit_moved(|list| {
            for m in list.iter_mut() {
                m[0] += u8::from(usize::from(m[0]) >= i);
                m[1] += u8::from(usize::from(m[1]) > i);
            }
            list.push([i as u8, n as u8 + 1]);
        });
        Ok(())
    }

    /// Append `value`, growing the block to at least `want` slots; the
    /// first append adopts `keys`.
    fn push(&mut self, keys: impl FnOnce() -> Rc<SharedKeys>, want: usize, value: Object) {
        let (len, cap) = match self.block {
            // SAFETY: the block is live while owned.
            Some(b) => unsafe { ((*b.as_ptr()).len as usize, (*b.as_ptr()).cap as usize) },
            None => (0, 0),
        };
        if len == cap {
            self.regrow(want.max(len + 1).max(cap * 2).max(2), false);
        }
        let h = self.block.expect("allocated above").as_ptr();
        // SAFETY: slot `len` is inside the capacity and uninitialized.
        unsafe {
            if (*h).keys.is_null() {
                (*h).keys = Rc::into_raw(keys());
            }
            Self::values_ptr(h).add(len).write(value);
            (*h).len = len as u32 + 1;
        }
    }

    /// The attribute at position `i`.
    #[inline(always)]
    pub fn get_index(&self, i: usize) -> Option<(&DictKey, &Object)> {
        let v = self.values().get(i)?;
        let k = self.keys()?.get(i)?;
        Some((k, v))
    }

    /// The `i`th value, when these values are laid out over `keys` (so the
    /// name at `i` is whatever `keys` published there).
    #[inline(always)]
    pub fn get_over(&self, keys: *const SharedKeys, i: usize) -> Option<&Object> {
        let h = self.block?.as_ptr();
        // SAFETY: the block is live while owned, and its first `len` values
        // are initialized.
        unsafe {
            if !std::ptr::eq((*h).keys, keys) || i >= (*h).len as usize {
                return None;
            }
            Some(&*Self::values_ptr(h).add(i))
        }
    }

    /// How many values there are, when they are laid out over `keys`
    /// (none at all is laid out over any).
    #[inline(always)]
    pub fn len_over(&self, keys: *const SharedKeys) -> Option<usize> {
        let Some(h) = self.block else {
            return Some(0);
        };
        let h = h.as_ptr();
        // SAFETY: the block is live while owned.
        unsafe { std::ptr::eq((*h).keys, keys).then(|| (*h).len as usize) }
    }

    /// [`Self::get_over`], writable in place.
    #[inline(always)]
    pub fn get_over_mut(&mut self, keys: *const SharedKeys, i: usize) -> Option<&mut Object> {
        let h = self.block?.as_ptr();
        // SAFETY: as `get_over`, and `&mut self` is exclusive.
        unsafe {
            if !std::ptr::eq((*h).keys, keys) || i >= (*h).len as usize {
                return None;
            }
            Some(&mut *Self::values_ptr(h).add(i))
        }
    }

    /// Append `value` as the value of position `i` of `keys`, when that
    /// is the next unset position of values laid out over `keys` (or the
    /// first value of an instance with none, which adopts `keys` through
    /// `share`); `Err` hands the value back, touching nothing.
    #[inline(always)]
    pub fn append_over(
        &mut self,
        keys: &SharedKeys,
        share: impl FnOnce() -> Rc<SharedKeys>,
        i: usize,
        value: Object,
    ) -> Result<(), Object> {
        if let Some(b) = self.block {
            let h = b.as_ptr();
            // SAFETY: the block is live while owned; slot `len` is inside
            // the capacity (checked) and uninitialized.
            unsafe {
                let len = (*h).len as usize;
                if std::ptr::eq((*h).keys, keys) && i == len && len < (*h).cap as usize {
                    Self::values_ptr(h).add(len).write(value);
                    (*h).len = len as u32 + 1;
                    return Ok(());
                }
                if !(*h).keys.is_null() || len != 0 {
                    return Err(value);
                }
            }
        }
        // No value yet (a fresh or recycled instance): adopt the names.
        if i != 0 || keys.is_empty() {
            return Err(value);
        }
        self.first_push(share, keys.len(), value);
        Ok(())
    }

    /// [`Self::push`] for an instance's first value, out of line.
    #[inline(never)]
    fn first_push(&mut self, keys: impl FnOnce() -> Rc<SharedKeys>, want: usize, value: Object) {
        // A recycled block too small for every shared name goes: the
        // appends after this one then always find room (see
        // `can_append_at`).
        if let Some(b) = self.block {
            // SAFETY: the block is live while owned; with no value and no
            // names (the caller's state) it owns nothing else.
            unsafe {
                let h = b.as_ptr();
                if ((*h).cap as usize) < want {
                    debug_assert!((*h).len == 0 && (*h).keys.is_null());
                    Self::free(h);
                    self.block = None;
                }
            }
        }
        self.push(keys, want, value);
    }

    /// Make room for `cap` values before the first one arrives, adopting
    /// the class's names (`keys`): a constructor that sets its fields in the
    /// class's order then appends each in place, the first included (see
    /// [`Self::append_over`] and compiled code's new-key stores). Nothing
    /// when a block exists (values, or a recycled one) or `cap` is zero.
    pub(crate) fn reserve_for(&mut self, keys: impl FnOnce() -> Rc<SharedKeys>, cap: usize) {
        if self.block.is_some() || cap == 0 {
            return;
        }
        self.reserve_new(keys, cap);
    }

    /// Whether the values have a block (values, or a recycled one).
    #[inline]
    pub(crate) fn has_block(&self) -> bool {
        self.block.is_some()
    }

    /// [`Self::reserve_for`] past its checks.
    #[inline(never)]
    fn reserve_new(&mut self, keys: impl FnOnce() -> Rc<SharedKeys>, cap: usize) {
        if self.block.is_some() || cap == 0 {
            return;
        }
        let cap = cap.min(SHARED_KEYS_CAP);
        let layout = Self::layout(cap);
        // SAFETY: a nonzero-size layout (the header alone has a size).
        #[allow(clippy::cast_ptr_alignment)]
        let h = unsafe { std::alloc::alloc(layout) }.cast::<SplitHeader>();
        let Some(h) = std::ptr::NonNull::new(h) else {
            std::alloc::handle_alloc_error(layout);
        };
        // SAFETY: `h` is a fresh block of `cap` slots; the header owns one
        // strong count of the names.
        unsafe {
            h.as_ptr().write(SplitHeader {
                keys: Rc::into_raw(keys()),
                len: 0,
                cap: cap as u16,
                tail: false,
                moved: 0,
            });
        }
        self.block = Some(h);
    }

    /// Where the values lie, how many there are and how many fit, when they
    /// are laid out over the shared names at `keys`.
    #[inline(always)]
    pub(crate) fn parts_over(&self, keys: usize) -> Option<(*mut Object, usize, usize)> {
        let h = self.block?.as_ptr();
        // SAFETY: the block is live while owned.
        unsafe {
            ((*h).keys as usize == keys)
                .then(|| (Self::values_ptr(h), (*h).len as usize, (*h).cap as usize))
        }
    }

    /// Where the values of a block that exists lie.
    ///
    /// # Safety
    ///
    /// There is a block.
    #[inline(always)]
    pub(crate) unsafe fn values_place(&self) -> *mut Object {
        // SAFETY: the caller's contract.
        unsafe { Self::values_ptr(self.block.unwrap_unchecked().as_ptr()) }
    }

    /// Count the first `n` values of the block as set.
    ///
    /// # Safety
    ///
    /// There is a block of that room, and those values are initialized
    /// (with fewer than before, the caller owns the rest).
    #[inline(always)]
    pub(crate) unsafe fn set_len(&mut self, n: usize) {
        // SAFETY: the caller's contract.
        unsafe {
            let h = self.block.unwrap_unchecked().as_ptr();
            (*h).len = n as u32;
            (*h).moved = 0;
        }
    }

    /// Give values with none set, those of a fresh or recycled instance, a
    /// block of `cap` places at least over the names `keys`.
    pub(crate) fn lay_over(&mut self, keys: impl FnOnce() -> Rc<SharedKeys>, cap: usize) {
        if let Some(b) = self.block {
            // SAFETY: the block is live while owned; one that is freed
            // owns nothing else (no values, no names).
            unsafe {
                let h = b.as_ptr();
                if (*h).len != 0 || !(*h).keys.is_null() {
                    return;
                }
                if (*h).cap as usize >= cap {
                    (*h).keys = Rc::into_raw(keys());
                    return;
                }
                Self::free(h);
                self.block = None;
            }
        }
        self.reserve_new(keys, cap);
    }

    /// Lay `n` values down as the first `n` of values over `keys` (a
    /// fresh instance's constructor stores, in its names' order), taking
    /// value `k` from `value(k)` once each; a block without names adopts
    /// them through `share`. `false` when the block can't take them all
    /// at once (no block, values already set, too little room or other
    /// names), touching nothing and calling `value` never.
    pub(crate) fn fill_fresh(
        &mut self,
        keys: &SharedKeys,
        share: impl FnOnce() -> Rc<SharedKeys>,
        n: usize,
        mut value: impl FnMut(usize) -> Object,
    ) -> bool {
        if n > keys.len() {
            return false;
        }
        let Some(b) = self.block else {
            return false;
        };
        let h = b.as_ptr();
        // SAFETY: the block is live while owned; its first `n` slots are
        // inside the capacity (checked) and unset (the length is zero).
        unsafe {
            if (*h).len != 0 || ((*h).cap as usize) < n {
                return false;
            }
            if (*h).keys.is_null() {
                (*h).keys = Rc::into_raw(share());
            } else if !std::ptr::eq((*h).keys, keys) {
                return false;
            }
            let values = Self::values_ptr(h);
            for k in 0..n {
                values.add(k).write(value(k));
            }
            (*h).len = n as u32;
        }
        true
    }

    /// Whether [`Self::append_over`] of position `i` of `keys` succeeds
    /// once the positions from the current length up to `i` have been
    /// appended first (the next of a run of in-order appends).
    #[inline]
    pub fn can_append_at(&self, keys: &SharedKeys, i: usize) -> bool {
        if i >= keys.len() {
            return false;
        }
        match self.block {
            // SAFETY: the block is live while owned.
            Some(b) => unsafe {
                let h = b.as_ptr();
                if std::ptr::eq((*h).keys, keys) {
                    i >= (*h).len as usize && i < (*h).cap as usize
                } else {
                    // No values yet: the first append sizes the block for
                    // every name.
                    (*h).keys.is_null() && (*h).len == 0
                }
            },
            None => true,
        }
    }

    /// [`Self::get_index`] with the value writable in place.
    #[inline(always)]
    pub fn get_index_mut(&mut self, i: usize) -> Option<(&DictKey, &mut Object)> {
        let keys: *const SharedKeys = self.keys()?;
        let v = self.values_mut().get_mut(i)?;
        // SAFETY: the keys outlive `&mut self` (the block owns them), and
        // they are disjoint from the values.
        let k = unsafe { &*keys }.get(i)?;
        Some((k, v))
    }

    /// The position of attribute `name`.
    #[inline]
    pub fn position(&self, name: &SharedStr) -> Option<usize> {
        let keys = self.keys()?;
        let n = self.len();
        // The constructor shape: the class's next name is unset here, and
        // names are unique, so none of the set ones can match.
        if keys.get(n).is_some_and(|k| key_names(k, name)) {
            return None;
        }
        keys.position_named(n, name)
    }

    /// The position of attribute `name` whose Python hash is `hash`: a
    /// name no instance of the class ever set answers without comparing.
    #[inline(always)]
    pub fn position_hashed(&self, name: &str, hash: i64) -> Option<usize> {
        self.keys()?.position_hashed(self.len(), name, hash)
    }

    /// Whether these values hold `name` (Python hash `hash`), with `memo`
    /// remembering the names table it last searched (by its id, see
    /// [`SharedKeys::id`]) and the name's position there (all of them when
    /// absent). A table under one id only grows, so values no longer than
    /// that position can't hold the name, and only longer ones search
    /// again.
    #[inline]
    pub fn holds_memo(&self, name: &str, hash: i64, memo: &NameMemo) -> bool {
        let Some(keys) = self.keys() else {
            return false;
        };
        // (A clear filter bit settles it at once.)
        if keys.filter.load(Ordering::Relaxed) & (1 << (hash & 63)) == 0 {
            return false;
        }
        let n = self.len();
        // (The table's id, not its address: a table that died leaves its
        // address to the next one made, whose names are its own.)
        let at = keys.id;
        // SAFETY: GIL-serialized (see `NameMemo`).
        let (k, before) = unsafe { *memo.0.get() };
        if k == at && n <= before as usize {
            return false;
        }
        let before = keys.names_before(name, hash);
        // SAFETY: as above.
        unsafe { *memo.0.get() = (at, u32::try_from(before).unwrap_or(u32::MAX)) };
        n > before
    }

    /// The value of attribute `name` (Python hash `hash`), with `memo`
    /// remembering the names table it was last found in and its position
    /// there. A name never moves within a table, so a hit checks just
    /// that position (the name there, in case the table's address was
    /// reused); anything else searches and remembers.
    #[inline]
    pub fn get_memo(&self, name: &str, hash: i64, memo: &PosMemo) -> Option<&Object> {
        let keys = self.keys()?;
        let n = self.len();
        let at = std::ptr::from_ref(keys) as usize;
        let (k, i) = (
            memo.keys.load(Ordering::Relaxed),
            memo.pos.load(Ordering::Relaxed),
        );
        if k == at && i < n {
            // SAFETY: slot `i` is published (below the values' length,
            // which never exceeds the table's).
            let h = unsafe { keys.hash_at(i) };
            if h == hash
                && keys.get(i).is_some_and(|key| {
                    key_text(key) == memo.text.load(Ordering::Relaxed) || key_names_str(key, name)
                })
            {
                return self.values().get(i);
            }
        }
        self.get_memo_miss(keys, n, at, name, hash, memo)
    }

    /// [`Self::get_memo`] where the memo doesn't name the slot: the name
    /// looked up, the memo pointed at it.
    #[inline(never)]
    fn get_memo_miss<'a>(
        &'a self,
        keys: &SharedKeys,
        n: usize,
        at: usize,
        name: &str,
        hash: i64,
        memo: &PosMemo,
    ) -> Option<&'a Object> {
        let i = keys.position_hashed(n, name, hash)?;
        memo.keys.store(at, Ordering::Relaxed);
        memo.pos.store(i, Ordering::Relaxed);
        memo.text
            .store(keys.get(i).map_or(0, key_text), Ordering::Relaxed);
        self.values().get(i)
    }

    /// [`Self::position`] for a borrowed name (identity of the bytes
    /// first: a name read off an interned string settles without a
    /// comparison).
    #[inline]
    pub fn position_str(&self, name: &str) -> Option<usize> {
        let keys = self.keys()?;
        let n = self.len();
        for i in 0..n {
            if let Some(DictKey(Object::Str(s))) = keys.get(i) {
                if s.len() == name.len()
                    && (std::ptr::eq(s.as_ptr(), name.as_ptr()) || name_eq(s, name))
                {
                    return Some(i);
                }
            }
        }
        None
    }

    /// The value of attribute `name`.
    #[inline]
    pub fn get(&self, name: &SharedStr) -> Option<&Object> {
        self.position(name).map(|i| &self.values()[i])
    }

    /// [`Self::get`] for a borrowed name.
    pub fn get_str(&self, name: &str) -> Option<&Object> {
        self.position_str(name).map(|i| &self.values()[i])
    }

    /// Every attribute, in assignment order.
    pub fn iter(&self) -> impl Iterator<Item = (&DictKey, &Object)> {
        let keys = self.keys();
        let values = self.values();
        let order = self.order();
        (0..values.len()).filter_map(move |i| {
            let i = order.as_ref().map_or(i, |o| o[i]);
            Some((keys?.get(i)?, &values[i]))
        })
    }

    /// A new strong handle on the names, while any value is (or was) set.
    fn keys_rc(&self) -> Option<Rc<SharedKeys>> {
        self.block.and_then(|b| {
            // SAFETY: a non-null `keys` is a live strong reference.
            let k = unsafe { (*b.as_ptr()).keys };
            (!k.is_null()).then(|| unsafe {
                Rc::increment_strong_count(k);
                Rc::from_raw(k)
            })
        })
    }

    /// A copy of the names and values (for a materialization that can't
    /// move them).
    fn snapshot(&self) -> (Option<Rc<SharedKeys>>, Vec<Object>) {
        let keys = self.block.and_then(|b| {
            // SAFETY: a non-null `keys` is a live strong reference.
            let k = unsafe { (*b.as_ptr()).keys };
            (!k.is_null()).then(|| unsafe {
                Rc::increment_strong_count(k);
                Rc::from_raw(k)
            })
        });
        (keys, self.values().to_vec())
    }

    /// Store `value` under the interned name `name` if the split layout
    /// can hold it: an existing attribute is overwritten in place
    /// (returning the old value), and a new one is appended when it is
    /// the next shared name (or becomes it). `Err` hands the value back
    /// when the instance needs a real dictionary instead.
    pub fn store(
        &mut self,
        class_keys: impl FnOnce() -> Rc<SharedKeys>,
        name: &SharedStr,
        value: Object,
    ) -> Result<Option<Object>, Object> {
        let n = self.len();
        let adopted;
        let keys: &SharedKeys = match self.keys() {
            Some(k) => k,
            None => {
                adopted = class_keys();
                &adopted
            }
        };
        // The constructor shape first: the class's next name (names are
        // unique, so it can't also be among the set ones).
        let next = keys.get(n);
        if !next.is_some_and(|k| key_names(k, name)) {
            // An existing attribute.
            if let Some(i) = keys.position_named(n, name) {
                return Ok(Some(std::mem::replace(&mut self.values_mut()[i], value)));
            }
            // One that was deleted goes back to its place.
            if n != 0
                && !crate::gil::free_threading_enabled()
                // SAFETY: GIL-serialized.
                && unsafe { (*keys.root.get()).is_some() }
            {
                match self.put_back(name, value) {
                    Ok(()) => return Ok(None),
                    Err(v) => return self.store_last(name, v),
                }
            }
            // A new name at the end of the table.
            if next.is_some() || !keys.push_at(n, name) {
                return Err(value);
            }
        }
        let keys: *const SharedKeys = keys;
        self.append(keys, value);
        Ok(None)
    }

    /// [`Self::store`] of a new name, at the end of the table of the names
    /// that there are.
    #[cold]
    fn store_last(&mut self, name: &SharedStr, value: Object) -> Result<Option<Object>, Object> {
        let n = self.len();
        let Some(keys) = self.keys() else {
            return Err(value);
        };
        match keys.get(n) {
            Some(k) if key_names(k, name) => {}
            None if keys.push_at(n, name) => {}
            _ => return Err(value),
        }
        let keys: *const SharedKeys = keys;
        self.append(keys, value);
        Ok(None)
    }

    /// Append `value`, whose name `keys` has published (this block's names,
    /// or those that a first value adopts, of which the caller holds a
    /// counted handle).
    #[inline]
    fn append(&mut self, keys: *const SharedKeys, value: Object) {
        // SAFETY: the caller's word.
        let want = unsafe { (*keys).len() };
        self.push(
            // SAFETY: the caller's word; the new strong count is the block's.
            || unsafe { Rc::clone_shared(&std::mem::ManuallyDrop::new(Rc::from_raw(keys))) },
            want,
            value,
        );
    }

    /// Remove attribute `name`, returning its value (`None` when it is not
    /// set). The last value simply leaves (the instance then holds one
    /// name fewer of the same table); removing any other lays the rest out
    /// over a table of their names, in order (the one other instances that
    /// deleted the same way share, see [`SharedKeys::without`], or one
    /// private to this instance, which closes up in place on the next
    /// deletion). Compiled code checks
    /// an instance's names against its class's before using a position, so
    /// such an instance takes the general paths from then on, as one with
    /// a real dictionary does, without materializing one (CPython's split
    /// dictionaries also keep their layout across a deletion).
    pub fn remove_str(&mut self, name: &str) -> Option<Object> {
        let i = self.position_str(name)?;
        let h = self.block?.as_ptr();
        // SAFETY: the block is live while owned, `i` is below its length,
        // and every value from `i` on moves down one slot exactly once
        // (the removed one moves out first).
        unsafe {
            let n = (*h).len as usize;
            let values = Self::values_ptr(h);
            let removed = values.add(i).read();
            if i + 1 < n {
                let mut keys = Rc::from_raw((*h).keys);
                match Rc::get_mut(&mut keys) {
                    // Names already private to this instance (an earlier
                    // deletion's) close up in place.
                    Some(own) => own.remove_at(i),
                    // Shared names: the table for the rest of them.
                    None => keys = keys.without(n, i),
                }
                (*h).keys = Rc::into_raw(keys);
                std::ptr::copy(values.add(i + 1), values.add(i), n - i - 1);
            }
            (*h).len = n as u32 - 1;
            if (*h).moved != 0 {
                self.edit_moved(|list| {
                    list.retain(|m| usize::from(m[0]) != i);
                    for m in list {
                        m[0] -= u8::from(usize::from(m[0]) > i);
                        m[1] -= u8::from(usize::from(m[1]) > i);
                    }
                });
            }
            Some(removed)
        }
    }

    /// Move every value out (the caller drops them after releasing the
    /// cell) and forget the names.
    pub fn take(&mut self) -> Vec<Object> {
        let Some(b) = self.block else {
            return Vec::new();
        };
        let h = b.as_ptr();
        // SAFETY: the first `len` values move out exactly once (the length
        // is zeroed before anything can observe it), and the names'
        // strong count is released once.
        unsafe {
            let n = (*h).len as usize;
            let mut out = Vec::with_capacity(n);
            std::ptr::copy_nonoverlapping(Self::values_ptr(h), out.as_mut_ptr(), n);
            out.set_len(n);
            (*h).len = 0;
            (*h).moved = 0;
            let keys = std::mem::replace(&mut (*h).keys, std::ptr::null());
            if !keys.is_null() {
                drop(Rc::from_raw(keys));
            }
            out
        }
    }

    /// Drop every value, keeping the allocation and its names.
    ///
    /// # Safety
    ///
    /// The caller has the only use of the block until the call, and none
    /// after (a value's drop can run code that reaches it).
    #[inline]
    pub(crate) unsafe fn clear_values(&mut self) {
        const STAGE: usize = 4;
        let Some(b) = self.block else {
            return;
        };
        let h = b.as_ptr();
        // SAFETY: as `take`: the first `len` values move out exactly once,
        // the length zeroed before anything can observe it.
        unsafe {
            let n = (*h).len as usize;
            if n > STAGE {
                drop(self.take());
                return;
            }
            let mut staged = [const { std::mem::MaybeUninit::<Object>::uninit() }; STAGE];
            let vals = Self::values_ptr(h);
            for (k, place) in staged[..n].iter_mut().enumerate() {
                place.write(vals.add(k).read());
            }
            (*h).len = 0;
            (*h).moved = 0;
            for place in &staged[..n] {
                crate::drop_hot(place.assume_init_read());
            }
        }
    }

    /// Drop every value, keeping the allocation, and forget the names.
    ///
    /// The values leave the block before any of them drops (a drop can run
    /// code that reaches this instance), staged on the stack when there
    /// are few rather than in a fresh vector.
    pub fn reset(&mut self) {
        const STAGE: usize = 8;
        let Some(b) = self.block else {
            return;
        };
        let h = b.as_ptr();
        // SAFETY: as `take`: the first `len` values move out exactly once
        // (the length is zeroed before anything can observe it), and the
        // names' strong count is released once.
        unsafe {
            let n = (*h).len as usize;
            if n > STAGE {
                drop(self.take());
                return;
            }
            let mut staged = [const { std::mem::MaybeUninit::<Object>::uninit() }; STAGE];
            std::ptr::copy_nonoverlapping(Self::values_ptr(h), staged.as_mut_ptr().cast(), n);
            (*h).len = 0;
            (*h).moved = 0;
            let keys = std::mem::replace(&mut (*h).keys, std::ptr::null());
            if !keys.is_null() {
                drop(Rc::from_raw(keys));
            }
            std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(
                staged.as_mut_ptr().cast::<Object>(),
                n,
            ));
        }
    }
}

/// An instance's `__dict__`: split values until something needs the
/// dictionary itself, then that dictionary (see the module docs).
///
/// The accessors mirror [`LazyArc`]'s and materialize a split layout
/// first, so a caller that never heard of the split layout sees the same
/// dictionary it always did.
pub struct InstDict {
    lazy: LazyArc<RefCell<DictData>>,
    split: RefCell<SplitValues>,
}

impl Default for InstDict {
    fn default() -> Self {
        Self::new()
    }
}

impl From<Rc<RefCell<DictData>>> for InstDict {
    fn from(d: Rc<RefCell<DictData>>) -> Self {
        Self {
            lazy: LazyArc::from(d),
            split: RefCell::new(SplitValues::default()),
        }
    }
}

impl From<LazyArc<RefCell<DictData>>> for InstDict {
    fn from(lazy: LazyArc<RefCell<DictData>>) -> Self {
        Self {
            lazy,
            split: RefCell::new(SplitValues::default()),
        }
    }
}

impl Clone for InstDict {
    #[track_caller]
    fn clone(&self) -> Self {
        // A shallow instance copy shares the dictionary itself.
        self.get();
        Self::from(self.lazy.clone())
    }
}

impl std::fmt::Debug for InstDict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("InstDict").field(&self.lazy).finish()
    }
}

impl InstDict {
    /// Where native code finds the published dictionary's pointer (null
    /// while the values are split) and the split values' cell.
    pub(crate) const LAZY_OFFSET: usize =
        std::mem::offset_of!(Self, lazy) + LazyArc::<RefCell<DictData>>::POINTER_OFFSET;
    pub(crate) const SPLIT_OFFSET: usize = std::mem::offset_of!(Self, split);

    pub fn new() -> Self {
        Self {
            lazy: LazyArc::new(),
            split: RefCell::new(SplitValues::default()),
        }
    }

    /// The instance that owns this field.
    #[inline]
    fn owner(&self) -> &crate::types::PyInstance {
        let off = std::mem::offset_of!(crate::types::PyInstance, dict);
        // SAFETY: an `InstDict` exists only as `PyInstance::dict`, so the
        // containing instance starts `off` bytes before it and outlives
        // this borrow (and is aligned as a `PyInstance`).
        #[allow(clippy::cast_ptr_alignment)]
        unsafe {
            &*std::ptr::from_ref(self)
                .cast::<u8>()
                .sub(off)
                .cast::<crate::types::PyInstance>()
        }
    }

    /// The published dictionary, if any, without materializing.
    #[inline]
    pub fn published(&self) -> Option<&RefCell<DictData>> {
        self.lazy.get()
    }

    /// How many split values there are: `None` while they are borrowed.
    #[inline]
    pub(crate) fn split_len(&self) -> Option<usize> {
        self.split.try_borrow().ok().map(|s| s.len())
    }

    /// The split values, exclusively.
    #[inline]
    pub fn split_mut(&mut self) -> &mut SplitValues {
        self.split.get_mut()
    }

    /// Whether the split values `s`, just borrowed, are empty because another
    /// thread has moved them into a dictionary since the caller found none
    /// published: the caller then looks at that. (The values leave and the
    /// dictionary is published under one exclusive borrow.)
    #[inline]
    pub(crate) fn moved_from(&self, s: &SplitValues) -> bool {
        s.is_empty() && self.lazy.get().is_some()
    }

    /// The split values cell (meaningful while nothing is published).
    #[inline]
    pub fn split_cell(&self) -> &RefCell<SplitValues> {
        &self.split
    }

    /// The split values, read without borrow bookkeeping: `None` when a
    /// dictionary is published, the cell is mutably borrowed, or cells are
    /// shared across threads.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`]: the view must not outlive
    /// anything that could store an attribute or materialize the dict.
    #[inline]
    pub unsafe fn split_peek(&self) -> Option<&SplitValues> {
        if self.lazy.get().is_some() {
            return None;
        }
        // SAFETY: forwarded contract.
        unsafe { self.split.peek() }
    }

    /// [`Self::split_peek`] for a caller that has tested
    /// `sync::cells_unguarded` itself.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_guarded`].
    #[inline(always)]
    unsafe fn split_peek_guarded(&self) -> Option<&SplitValues> {
        if self.lazy.get().is_some() {
            return None;
        }
        // SAFETY: forwarded contract.
        unsafe { self.split.peek_guarded() }
    }

    /// [`Self::split_peek`]'s exclusive form.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_mut`].
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn split_peek_mut(&self) -> Option<&mut SplitValues> {
        if self.lazy.get().is_some() {
            return None;
        }
        // SAFETY: forwarded contract.
        unsafe { self.split.peek_mut() }
    }

    /// Whether the split layout holds any attribute.
    #[inline]
    fn has_split(&self) -> bool {
        // SAFETY: a length read, finished before anything else runs.
        match unsafe { self.split.peek() } {
            Some(s) => !s.is_empty(),
            None => self.split.try_borrow().map_or(true, |s| !s.is_empty()),
        }
    }

    /// Whether the instance has a dictionary or any attribute in one.
    pub(crate) fn has_any(&self) -> bool {
        self.lazy.get().is_some() || self.has_split()
    }

    /// The dictionary, materializing a split layout; `None` when the
    /// instance has no attributes and never had a dictionary.
    #[inline]
    #[track_caller]
    pub fn get(&self) -> Option<&RefCell<DictData>> {
        if let Some(d) = self.lazy.get() {
            return Some(d);
        }
        if !self.has_split() {
            // (Another thread may have moved the values into a dictionary
            // since the first look.)
            return self.lazy.get();
        }
        Some(self.materialize())
    }

    /// The dictionary, created by `make` when there is none (after
    /// materializing a split layout).
    #[inline]
    #[track_caller]
    pub fn get_or_init(&self, make: impl FnOnce() -> Rc<RefCell<DictData>>) -> &RefCell<DictData> {
        if let Some(d) = self.get() {
            return d;
        }
        // (Without the GIL another thread may be storing the first
        // attribute: it looks for a dictionary under this borrow.)
        let _none = if crate::gil::free_threading_enabled() {
            let s = self.split.borrow();
            if !s.is_empty() {
                drop(s);
                return self.materialize();
            }
            Some(s)
        } else {
            None
        };
        self.lazy.get_or_init(make)
    }

    /// Another owner of the dictionary, if one exists (materializing).
    #[track_caller]
    pub fn get_shared(&self) -> Option<Rc<RefCell<DictData>>> {
        self.get();
        self.lazy.get_shared()
    }

    /// Another owner of the dictionary, created with the owner's
    /// deferred-tracking record when there is none.
    #[track_caller]
    pub fn share(&self) -> Rc<RefCell<DictData>> {
        self.owner().dict_cell();
        self.lazy.share()
    }

    /// The published dictionary's strong count (`0` when none is).
    pub fn strong_count(&self) -> usize {
        self.lazy.strong_count()
    }

    /// `inst.__dict__ = dict`: `dict` itself becomes the instance's
    /// dictionary, as CPython aliases it (`self.__dict__ = self` of a
    /// dict subclass, a shared-state class's `self.__dict__ = state`).
    /// Gives back the dictionary it replaces, if one was published, and
    /// the split values the instance held otherwise, for the caller to
    /// release once the instance is consistent. `Err(dict)` when the
    /// split values are borrowed (the caller copies instead).
    ///
    /// # Safety
    ///
    /// As [`LazyArc::replace`]: the caller keeps the replaced dictionary
    /// alive until the instance dies.
    #[allow(clippy::type_complexity)]
    pub(crate) unsafe fn adopt(
        &self,
        dict: Rc<RefCell<DictData>>,
    ) -> Result<(Option<Rc<RefCell<DictData>>>, Vec<Object>), Rc<RefCell<DictData>>> {
        // (Held until the dictionary is there: see `moved_from`.)
        let mut split = None;
        let values = if self.lazy.get().is_none() {
            match self.split.try_borrow_mut() {
                Ok(s) => split.insert(s).take(),
                Err(_) => return Err(dict),
            }
        } else {
            Vec::new()
        };
        // SAFETY: the caller's contract.
        let old = unsafe { self.lazy.replace(dict) };
        drop(split);
        Ok((old, values))
    }

    /// Move the split values into a published dictionary.
    #[cold]
    #[inline(never)]
    #[track_caller]
    fn materialize(&self) -> &RefCell<DictData> {
        let owner = self.owner();
        note_materialize(std::panic::Location::caller(), owner);
        // (Held until the dictionary is published, so that no other thread
        // finds neither: see `moved_from`.)
        let mut held = None;
        let (keys, order, values) = match self.split.try_borrow_mut() {
            Ok(s) => {
                // (Another thread was first.)
                if self.moved_from(&s) {
                    drop(s);
                    return self.lazy.get().expect("published, and never taken back");
                }
                let s = held.insert(s);
                let (keys, order) = (s.keys_rc(), s.order());
                (keys, order, s.take())
            }
            // A live view of the values (nothing in the VM holds one across
            // a materializing call): copy them, and leave the stale split
            // to the next exclusive reset. Readers check the dictionary
            // first.
            Err(_) => {
                // SAFETY: only shared borrows can be live here; the copy
                // reads through the cell without creating a `&mut`.
                let s = unsafe { &*self.split.as_ptr() };
                let (keys, values) = s.snapshot();
                (keys, s.order(), values)
            }
        };
        // A deferred owner holds only atomic values, and a tracked one
        // needs no barrier: the table is built without either. The names
        // are distinct `str`s whose hashes the shared table kept, so the
        // entries go down in order and are indexed once, without hashing
        // or comparing.
        let mut values = values;
        let map = match keys {
            Some(keys) => {
                let n = values.len().min(keys.len());
                let src = values.as_ptr();
                let order = order.filter(|o| o.len() == n);
                let map = crate::dictmap::DictMap::from_unique_hashed(n, |i| {
                    let i = order.as_ref().map_or(i, |o| o[i]);
                    // SAFETY: slot `i` is published (below the length),
                    // and value `i` moves out once (the vector forgets the
                    // first `n` below).
                    unsafe {
                        let (k, h) = keys.slot(i);
                        (*h, (*k).assume_init_ref().clone(), src.add(i).read())
                    }
                });
                // SAFETY: the first `n` values moved into the table; any
                // past the names (none in practice) drop with the vector.
                unsafe {
                    let rest = values.len() - n;
                    std::ptr::copy(src.add(n), values.as_mut_ptr(), rest);
                    values.set_len(rest);
                }
                map
            }
            None => crate::dictmap::DictMap::default(),
        };
        drop(values);
        let deferred = if owner.deferred.get() {
            std::ptr::from_ref(owner) as usize
        } else {
            0
        };
        let d = DictData::from_map_for(deferred, map);
        let d = self.lazy.get_or_init(|| Rc::new(RefCell::new(d)));
        drop(held);
        d
    }
}

/// `WEAVEPY_SPLIT_TRACE=1`: count materializations by call site and the
/// instance's class, and report them at exit (to find hot paths that
/// should read the split layout directly, and classes whose instances
/// lose it).
fn note_materialize(at: &'static std::panic::Location<'static>, owner: &crate::types::PyInstance) {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static COUNTS: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    if !*ON.get_or_init(|| {
        let on = std::env::var_os("WEAVEPY_SPLIT_TRACE").is_some();
        if on {
            extern "C" fn report() {
                let Ok(g) = COUNTS.lock() else { return };
                let Some(m) = g.as_ref() else { return };
                let mut v: Vec<_> = m.iter().collect();
                v.sort_by(|a, b| b.1.cmp(a.1));
                eprintln!("## split dict materializations");
                for (site, n) in v.into_iter().take(40) {
                    eprintln!("{n:10} {site}");
                }
            }
            // SAFETY: registering a plain `extern "C"` exit handler.
            unsafe { libc::atexit(report) };
        }
        on
    }) {
        return;
    }
    if let Ok(mut g) = COUNTS.lock() {
        *g.get_or_insert_with(HashMap::new)
            .entry(format!(
                "{}:{} {}",
                at.file(),
                at.line(),
                owner.cls_raw().name
            ))
            .or_default() += 1;
    }
}

/// An instance's attributes, borrowed (see `PyInstance::attrs`).
pub(crate) enum Attrs<'a> {
    Dict(crate::sync::Ref<'a, DictData>),
    Split(crate::sync::Ref<'a, SplitValues>),
}

impl Attrs<'_> {
    /// The attribute `name`, whose Python hash is `hash`: `Some(None)` where
    /// there's none, `None` where a key that isn't a plain string keeps that
    /// from being told without running code.
    #[allow(clippy::option_option)]
    pub(crate) fn get(&self, name: &str, hash: i64) -> Option<Option<&Object>> {
        match self {
            Self::Dict(d) => {
                let probe = crate::object::LeafNameProbe::new(name, hash);
                let value = d.get(&probe);
                (!probe.saw_exotic()).then_some(value)
            }
            Self::Split(s) => Some(
                s.position_hashed(name, hash)
                    .and_then(|i| s.get_index(i))
                    .map(|(_, v)| v),
            ),
        }
    }

    /// `f` of every value, up to its first error.
    pub(crate) fn try_each<E>(&self, mut f: impl FnMut(&Object) -> Result<(), E>) -> Result<(), E> {
        match self {
            Self::Dict(d) => d.values().try_for_each(f),
            Self::Split(s) => s.iter().try_for_each(|(_, v)| f(v)),
        }
    }
}

impl crate::types::PyInstance {
    /// The value at position `i` of the instance's published dictionary
    /// (one its `__dict__` made), when the key there is still `name`.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`]: the view ends before anything
    /// that could store an attribute runs.
    #[inline]
    pub unsafe fn published_field(&self, i: usize, name: &Object) -> Option<&Object> {
        let Object::Str(name) = name else {
            return None;
        };
        // SAFETY: forwarded contract.
        let d = unsafe { self.dict.published()?.peek() }?;
        match d.get_index(i)? {
            (DictKey(Object::Str(k)), v)
                if std::ptr::eq(k.as_ptr(), name.as_ptr()) || **k == **name =>
            {
                Some(v)
            }
            _ => None,
        }
    }

    /// The attribute at position `i` of the class's shared names, while
    /// this instance's values are still split over its own class's names:
    /// the name there is fixed for as long as the class lives, so a
    /// caller that proved it once needs no name check again.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`].
    #[inline(always)]
    pub unsafe fn split_field(&self, i: usize) -> Option<&Object> {
        let keys: *const SharedKeys = self.cls_raw().shared_keys.get()?;
        // SAFETY: forwarded contract.
        unsafe { self.dict.split_peek() }?.get_over(keys, i)
    }

    /// [`Self::split_field`] for a caller that has tested
    /// `sync::cells_unguarded` itself.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_guarded`].
    #[inline(always)]
    pub(crate) unsafe fn split_field_guarded(&self, i: usize) -> Option<&Object> {
        let keys: *const SharedKeys = self.cls_raw().shared_keys.get()?;
        // SAFETY: forwarded contract.
        unsafe { self.dict.split_peek_guarded() }?.get_over(keys, i)
    }

    /// How many attributes the instance holds, while its values are
    /// split over its own class's shared names: they are the first that
    /// many of those names (none at all, for an instance that holds
    /// none).
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`].
    #[inline(always)]
    pub unsafe fn split_len(&self) -> Option<usize> {
        // SAFETY: forwarded contract.
        let split = unsafe { self.dict.split_peek() }?;
        match self.cls_raw().shared_keys.get() {
            Some(keys) => split.len_over(keys),
            // (A class none of whose instances has stored a name.)
            None => split.is_empty().then_some(0),
        }
    }

    /// Set the attribute at position `i` of the class's shared names by
    /// appending `value`, when the instance's split values stop just
    /// before `i` and their block has room (the constructor shape, after
    /// its first store); `Err` hands the value back, touching nothing.
    /// The caller proved the name at `i` and that a plain `__dict__`
    /// store is what the assignment means (see `split_store`).
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_mut`].
    #[inline(always)]
    pub unsafe fn split_append(&self, i: usize, value: Object) -> Result<(), Object> {
        if crate::gil::free_threading_enabled() {
            return Err(value);
        }
        let cls = self.cls_raw();
        let Some(keys) = cls.shared_keys.get() else {
            return Err(value);
        };
        if !value.is_gc_atomic() && self.deferred.get() {
            // The write barrier, before the values are borrowed (tracking
            // early is always sound).
            self.ensure_gc_tracked();
        }
        // SAFETY: forwarded contract.
        let Some(split) = (unsafe { self.dict.split_peek_mut() }) else {
            return Err(value);
        };
        split.append_over(keys, || cls.shared_keys.share(), i, value)
    }

    /// Store `value` at position `i` of the class's shared names from one
    /// view of the split values: over the value set there, when
    /// `droppable` accepts it (as [`Self::split_field_mut`]), else as the
    /// next value (as [`Self::split_append`]). The write barrier for the
    /// value runs first. `Err` hands the value back, touching nothing,
    /// with `true` when the old value was refused (the caller declines
    /// the whole store) and `false` when the split layout can't take it.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_mut`].
    #[inline(always)]
    pub unsafe fn split_store_at(
        &self,
        i: usize,
        value: Object,
        droppable: impl FnOnce(&Object) -> bool,
    ) -> Result<(), (Object, bool)> {
        let cls = self.cls_raw();
        let Some(keys) = cls.shared_keys.get() else {
            return Err((value, false));
        };
        if !value.is_gc_atomic() && self.deferred.get() {
            self.ensure_gc_tracked();
        }
        // SAFETY: forwarded contract.
        let Some(split) = (unsafe { self.dict.split_peek_mut() }) else {
            return Err((value, false));
        };
        if let Some(slot) = split.get_over_mut(keys, i) {
            if !droppable(slot) {
                return Err((value, true));
            }
            drop(std::mem::replace(slot, value));
            return Ok(());
        }
        if crate::gil::free_threading_enabled() {
            return Err((value, false));
        }
        split
            .append_over(keys, || cls.shared_keys.share(), i, value)
            .map_err(|v| (v, false))
    }

    /// The split length and whether position `i` of the class's shared
    /// names is ready for a store: an overwrite of a set value (which
    /// `droppable` must accept), or the next of a run of in-order appends
    /// starting at `*cursor` (the split length once the earlier appends
    /// land; `None` starts it at the current length). `None` when the
    /// split layout can't say.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`].
    #[inline]
    pub unsafe fn split_store_ready(
        &self,
        i: usize,
        cursor: &mut Option<usize>,
        droppable: impl FnOnce(&Object) -> bool,
    ) -> Option<bool> {
        if crate::gil::free_threading_enabled() {
            return None;
        }
        let keys = self.cls_raw().shared_keys.get()?;
        // SAFETY: forwarded contract.
        let split = unsafe { self.dict.split_peek() }?;
        let at = cursor.get_or_insert(split.len());
        if let Some(v) = split.get_over(keys, i) {
            return Some(droppable(v));
        }
        if i == *at && split.can_append_at(keys, i) {
            *at += 1;
            return Some(true);
        }
        None
    }

    /// [`Self::split_field`] for an in-place overwrite by a value of
    /// atomicity `atomic`, whose write barrier runs first (a non-atomic
    /// value starts tracking a deferred instance).
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_mut`].
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn split_field_mut(&self, i: usize, atomic: bool) -> Option<&mut Object> {
        let keys: *const SharedKeys = self.cls_raw().shared_keys.get()?;
        if !atomic && self.deferred.get() {
            self.ensure_gc_tracked();
        }
        // SAFETY: forwarded contract.
        unsafe { self.dict.split_peek_mut() }?.get_over_mut(keys, i)
    }

    /// The `i`th attribute in assignment order, from whichever layout the
    /// instance uses, read without borrow bookkeeping. `None` when it is
    /// absent or the storage is borrowed (take the general path).
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`]: the view ends before anything
    /// that could store an attribute runs.
    #[inline(always)]
    pub unsafe fn attr_peek_index(&self, i: usize) -> Option<(&DictKey, &Object)> {
        match self.dict.published() {
            // SAFETY: forwarded contract.
            Some(d) => unsafe { d.peek() }?.get_index(i),
            // SAFETY: forwarded contract.
            None => unsafe { self.dict.split_cell().peek() }?.get_index(i),
        }
    }

    /// [`Self::attr_peek_index`] for an in-place value store: the write
    /// barrier for a value of that atomicity runs first (a non-atomic
    /// value starts tracking a deferred instance), and the key layout is
    /// left alone.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_mut`].
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn attr_peek_index_mut(
        &self,
        i: usize,
        atomic: bool,
    ) -> Option<(&DictKey, &mut Object)> {
        match self.dict.published() {
            Some(d) => {
                // SAFETY: forwarded contract.
                let d = unsafe { d.peek_mut() }?;
                let map = if atomic {
                    d.map_mut_unstamped()
                } else {
                    d.map_mut_value_store()
                };
                map.get_index_mut(i)
            }
            None => {
                if !atomic && self.deferred.get() {
                    self.ensure_gc_tracked();
                }
                // SAFETY: forwarded contract.
                unsafe { self.dict.split_cell().peek_mut() }?.get_index_mut(i)
            }
        }
    }

    /// `f` of the `i`th attribute (either layout, borrowed safely); `None`
    /// when it is absent or the storage is mutably borrowed.
    #[inline]
    pub fn attr_index_map<R>(&self, i: usize, f: impl FnOnce(&DictKey, &Object) -> R) -> Option<R> {
        match self.dict.published() {
            Some(d) => {
                let d = d.try_borrow().ok()?;
                let (k, v) = d.get_index(i)?;
                Some(f(k, v))
            }
            None => {
                let s = self.dict.split_cell().try_borrow().ok()?;
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_index_map(i, f);
                }
                let (k, v) = s.get_index(i)?;
                Some(f(k, v))
            }
        }
    }

    /// Replace the value of the `i`th attribute (either layout, borrowed
    /// safely) with `value`, returning the displaced value; `Err` hands
    /// `value` back when there is no such attribute or the storage is
    /// borrowed. The write barrier for `value` runs first.
    pub fn attr_replace_index(&self, i: usize, value: Object) -> Result<Object, Object> {
        let atomic = value.is_gc_atomic();
        match self.dict.published() {
            Some(d) => {
                let Ok(mut d) = d.try_borrow_mut() else {
                    return Err(value);
                };
                let map = if atomic {
                    d.map_mut_unstamped()
                } else {
                    d.map_mut_value_store()
                };
                match map.get_index_mut(i) {
                    Some((_, slot)) => Ok(std::mem::replace(slot, value)),
                    None => Err(value),
                }
            }
            None => {
                if !atomic && self.deferred.get() {
                    self.ensure_gc_tracked();
                }
                let Ok(mut s) = self.dict.split_cell().try_borrow_mut() else {
                    return Err(value);
                };
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_replace_index(i, value);
                }
                match s.get_index_mut(i) {
                    Some((_, slot)) => Ok(std::mem::replace(slot, value)),
                    None => Err(value),
                }
            }
        }
    }

    /// Whether attribute `name` (Python hash `hash`) is set, read without
    /// borrow bookkeeping; `None` when that can't be told natively.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`].
    #[inline]
    pub unsafe fn attr_peek_has(&self, name: &str, hash: i64) -> Option<bool> {
        match self.dict.published() {
            Some(d) => {
                // SAFETY: forwarded contract.
                let d = unsafe { d.peek() }?;
                if d.is_empty() || !d.may_hold_str_hash(hash) {
                    return Some(false);
                }
                let probe = crate::object::LeafNameProbe::new(name, hash);
                let hit = d.contains_key(&probe);
                (!probe.saw_exotic()).then_some(hit)
            }
            None => {
                // SAFETY: forwarded contract.
                let s = unsafe { self.dict.split_cell().peek() }?;
                Some(s.position_hashed(name, hash).is_some())
            }
        }
    }

    /// [`Self::attr_get_str`] of a name whose Python hash is `hash`: the
    /// split layout finds it by the hash first, a name no instance of the
    /// class set answering without a comparison.
    pub fn attr_get_hashed(&self, name: &str, hash: i64) -> Option<Object> {
        match self.dict.published() {
            Some(d) => d
                .try_borrow()
                .ok()?
                .get(&crate::object::StrKeyHashed { s: name, hash })
                .cloned(),
            None => {
                // SAFETY: a read that runs no code (the split names compare
                // as exact strings), the value cloned out before the view
                // ends.
                if let Some(s) = unsafe { self.dict.split_cell().peek() } {
                    let i = s.position_hashed(name, hash)?;
                    return s.get_index(i).map(|(_, v)| v.clone());
                }
                let s = self.dict.split_cell().try_borrow().ok()?;
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_get_hashed(name, hash);
                }
                let i = s.position_hashed(name, hash)?;
                s.get_index(i).map(|(_, v)| v.clone())
            }
        }
    }

    /// Attribute `name` (Python hash `hash`) read in place from either
    /// layout, with no code run: a published dict probed by the hash, a
    /// split layout at the position `memo` last found it (see
    /// [`SplitValues::get_memo`]). `None` when absent or borrowed.
    #[inline]
    pub fn attr_get_memo(&self, name: &str, hash: i64, memo: &PosMemo) -> Option<Object> {
        // (The split layout read in place, without the borrow's count: the
        // read and the clone run no code, and the view ends here.)
        // SAFETY: as `split_peek` requires.
        if let Some(split) = unsafe { self.dict.split_peek() } {
            return split.get_memo(name, hash, memo).cloned();
        }
        self.attr_get_memo_slow(name, hash, memo)
    }

    /// [`Self::attr_get_memo`] of a published dict or a borrowed layout.
    #[inline(never)]
    fn attr_get_memo_slow(&self, name: &str, hash: i64, memo: &PosMemo) -> Option<Object> {
        match self.dict.published() {
            Some(d) => d
                .try_borrow()
                .ok()?
                .get(&crate::object::StrKeyHashed { s: name, hash })
                .cloned(),
            None => {
                let s = self.dict.split_cell().try_borrow().ok()?;
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_get_hashed(name, hash);
                }
                s.get_memo(name, hash, memo).cloned()
            }
        }
    }

    /// Attribute `name`'s value (either layout), without materializing
    /// a split layout and without running code.
    pub fn attr_get_str(&self, name: &str) -> Option<Object> {
        match self.dict.published() {
            Some(d) => d.borrow().get(&crate::object::StrKey(name)).cloned(),
            None => {
                let s = self.dict.split_cell().borrow();
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_get_str(name);
                }
                s.get_str(name).cloned()
            }
        }
    }

    /// [`Self::attr_get_str`] of a name written in the VM's own source,
    /// whose hash is remembered.
    pub fn attr_get_literal(&self, name: &'static str) -> Option<Object> {
        match self.dict.published() {
            Some(_) => self.attr_get_str(name),
            None => {
                let values = self.dict.split_cell().borrow();
                if self.dict.moved_from(&values) {
                    drop(values);
                    return self.attr_get_str(name);
                }
                let i = values.position_hashed(name, crate::object::literal_hash(name))?;
                values.get_index(i).map(|(_, v)| v.clone())
            }
        }
    }

    /// The position of attribute `name` in assignment order (either
    /// layout, no materializing).
    pub fn attr_position_str(&self, name: &str) -> Option<u32> {
        let i = match self.dict.published() {
            Some(d) => {
                // Never runs Python: a stored key only a user `__eq__`
                // could equate leaves the position unknown.
                let probe =
                    crate::object::LeafNameProbe::new(name, crate::object::py_str_hash(name));
                let i = d.try_borrow().ok()?.get_index_of(&probe);
                if probe.saw_exotic() {
                    return None;
                }
                i?
            }
            None => {
                let s = self.dict.split_cell().try_borrow().ok()?;
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_position_str(name);
                }
                s.position_str(name)?
            }
        };
        u32::try_from(i).ok()
    }

    /// [`Self::attr_position_str`] of a name whose Python hash is `hash`
    /// (a `str` object's memoised one): a split layout's miss answers from
    /// the names' filter, without comparing each name.
    pub fn attr_position_hashed(&self, name: &str, hash: i64) -> Option<u32> {
        let i = match self.dict.published() {
            Some(d) => {
                let probe = crate::object::LeafNameProbe::new(name, hash);
                let i = d.try_borrow().ok()?.get_index_of(&probe);
                if probe.saw_exotic() {
                    return None;
                }
                i?
            }
            None => {
                let s = self.dict.split_cell().try_borrow().ok()?;
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attr_position_hashed(name, hash);
                }
                s.position_hashed(name, hash)?
            }
        };
        u32::try_from(i).ok()
    }

    /// How many attributes are set (either layout, no materializing).
    pub fn attr_count(&self) -> usize {
        match self.dict.published() {
            Some(d) => d.try_borrow().map_or(0, |d| d.len()),
            None => match self.dict.split_cell().try_borrow() {
                Ok(s) if self.dict.moved_from(&s) => {
                    drop(s);
                    self.attr_count()
                }
                s => s.map_or(0, |s| s.len()),
            },
        }
    }

    /// The attributes, borrowed from whichever layout holds them: reads that
    /// run no code, and make no dictionary of a split layout.
    pub(crate) fn attrs(&self) -> Attrs<'_> {
        match self.dict.published() {
            Some(d) => Attrs::Dict(d.borrow()),
            None => {
                let s = self.dict.split_cell().borrow();
                if self.dict.moved_from(&s) {
                    drop(s);
                    return self.attrs();
                }
                Attrs::Split(s)
            }
        }
    }

    /// Visit every attribute (either layout, no materializing); a
    /// borrowed storage is skipped.
    pub fn for_each_attr(&self, mut f: impl FnMut(&DictKey, &Object)) {
        match self.dict.published() {
            Some(d) => {
                if let Ok(d) = d.try_borrow() {
                    for (k, v) in d.iter() {
                        f(k, v);
                    }
                }
            }
            None => {
                if let Ok(s) = self.dict.split_cell().try_borrow() {
                    if self.dict.moved_from(&s) {
                        drop(s);
                        return self.for_each_attr(f);
                    }
                    for (k, v) in s.iter() {
                        f(k, v);
                    }
                }
            }
        }
    }

    /// Delete attribute `name` through the split layout (see
    /// [`SplitValues::remove_str`]): `Some` with the removed value, or with
    /// `None` when the instance has no such attribute; `None` when the
    /// instance has (or needs) a real dictionary. Runs no code: the caller
    /// releases the value. The caller has established that a plain
    /// `__dict__` deletion is what this `del` means.
    pub fn split_remove(&self, name: &str) -> Option<Option<Object>> {
        if self.dict.published().is_some()
            || crate::gil::free_threading_enabled()
            || self.cls_raw().native_kind.get() != 0
        {
            return None;
        }
        let mut split = self.dict.split_cell().try_borrow_mut().ok()?;
        Some(split.remove_str(name))
    }

    /// Store `value` under the interned name `name` through the split
    /// layout: the displaced value on an overwrite, or `Err` handing the
    /// value back when the instance needs (or has) a real dictionary.
    /// Runs no code. The caller has established that a plain `__dict__`
    /// store is what this assignment means.
    #[inline]
    pub fn split_store(&self, name: &SharedStr, value: Object) -> Result<Option<Object>, Object> {
        if self.dict.published().is_some() {
            return Err(value);
        }
        let cls = self.cls_free();
        if cls.native_kind.get() != 0 {
            return Err(value);
        }
        if self.deferred.get() && !value.is_gc_atomic() {
            self.ensure_gc_tracked();
        }
        if crate::gil::free_threading_enabled() {
            let Ok(mut split) = self.dict.split_cell().try_borrow_mut() else {
                return Err(value);
            };
            // (A dictionary is published, and the values move to it, under
            // this borrow.)
            if self.dict.published().is_some() {
                return Err(value);
            }
            return split.store(|| cls.shared_keys.share(), name, value);
        }
        // SAFETY: nothing below runs code or reaches this cell again.
        let Some(split) = (unsafe { self.dict.split_cell().peek_mut() }) else {
            return Err(value);
        };
        split.store(|| cls.shared_keys.share(), name, value)
    }
}
