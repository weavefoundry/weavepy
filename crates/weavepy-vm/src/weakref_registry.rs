//! Per-object weak reference registry — RFC 0024.
//!
//! See [`crate::gc_trace`] for the `Arc<…>` rationale: handles are
//! shared with the cycle collector, both of which live in the same
//! `thread_local!`, so the lack of `Send + Sync` on the inner
//! `Object` is intentional.

#![allow(clippy::arc_with_non_send_sync)]
//!
//! Real Python weak references have a couple of contracts CPython
//! programs rely on:
//!
//! - `weakref.ref(obj)()` returns `obj` while it's reachable, and
//!   `None` once `obj` has been collected.
//! - The associated callback runs *after* the object dies but
//!   *before* memory is reclaimed.
//! - `WeakValueDictionary` / `WeakKeyDictionary` / `WeakSet`
//!   self-clean when their referents die.
//!
//! WeavePy's object model is `Rc`-rooted, so cycles aren't
//! collected by `Drop` — we have a separate cycle GC for that
//! (see [`crate::gc_trace`]). To make weak references work
//! correctly we maintain a per-object weakref list keyed by
//! object identity. The list is populated by
//! `weakref.ref(obj)`/`weakref.proxy(obj)`/etc. and walked
//! during the cycle GC's clear phase.
//!
//! A complementary "drop-driven" path uses a `Drop` impl on a
//! sentinel type embedded inside the object's `Rc`'d payload:
//! when the last strong reference dies, the sentinel's drop
//! signals the registry to clear and notify its weakrefs. The
//! `Object` enum doesn't natively support this (existing
//! variants are flat enums), so the registry exposes an
//! explicit `notify_clear(id)` method that callers (the GC,
//! `gc.collect`, finaliser code) can invoke.

use crate::fasthash::ObjectIdHasher;
use crate::shared_value::SharedSlice;
use crate::sync::RefCell;
use crate::sync::{Rc as Arc, Weak};
use std::hash::BuildHasherDefault;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::object::{DictKey, Object, StrKey};

/// Fixed names in weakref wrapper dictionaries. The immutable strings are
/// shared per thread; callbacks and per-target closures remain wrapper-owned.
#[derive(Clone, Copy)]
pub(crate) enum WrapperKey {
    Call,
    Get,
    Repr,
    Callback,
    Kind,
}

const WRAPPER_NAMES: [&str; 5] = [
    "__call__",
    "__weakref_get__",
    "__repr__",
    "__callback__",
    "__weakref_kind__",
];

thread_local! {
    static WRAPPER_KEYS: crate::gil::ReleaseUnderGil<[DictKey; 5]> = crate::gil::ReleaseUnderGil::new(WRAPPER_NAMES.map(|name| DictKey(Object::from_static(name))));
}

impl WrapperKey {
    pub(crate) fn owned(self) -> DictKey {
        WRAPPER_KEYS
            .try_with(|keys| keys[self as usize].clone())
            // Clearing can run after this thread's cached names have dropped.
            .unwrap_or_else(|_| DictKey(Object::from_static(WRAPPER_NAMES[self as usize])))
    }
}

/// Identity of a referent. We use the address of an
/// `Rc::as_ptr`'d allocation as the key; the Rc keeps the
/// allocation alive, so the address is stable.
pub type ObjectId = u64;

/// A live weak reference. The Rc'd `target` is gradually nulled
/// out when [`WeakRefRegistry::notify_clear`] runs for the
/// referent's id.
///
/// In the sub-interpreter-per-thread model these slots are
/// per-interpreter (i.e. effectively per-OS-thread) so we use
/// `RefCell` rather than `Mutex` — the registry lives in a
/// thread-local and is never shared across threads.
#[allow(missing_debug_implementations)]
pub struct WeakRefSlot {
    /// Identity of the referent. Used to look up the registry
    /// list when the referent dies.
    pub target_id: ObjectId,
    /// The referent, held weakly, while the slot is live. Set to `None`
    /// by `notify_clear`. A weak reference never keeps its referent
    /// alive: the referent dies by reference count, and its `Drop` (or the
    /// collector's sweep, for kinds without one) clears the slot.
    pub target: RefCell<Option<WeakTarget>>,
    /// The referent is of a kind whose death nobody hears of (a set, a
    /// bytearray, a generator): collections look whether it's dead.
    silent: bool,
    /// Whether a callback was supplied at creation. The callback
    /// *object* itself lives in the user-visible wrapper's traced slots
    /// or dictionary (under `__callback__`), never here: the wrapper is
    /// GC-tracked when a callback exists, so the reference is a
    /// *traced edge* the cycle collector can account. A strong clone
    /// hidden inside this slot would make any cycle routed through a
    /// weakref callback (`c.wr = weakref.ref(d, c.cb)` with `c ↔ d`)
    /// permanently uncollectible — CPython's weakref `tp_traverse`
    /// visits `wr_callback` for exactly this reason
    /// (test_weakref's `test_callbacks_on_callback`).
    pub has_callback: bool,
    /// Callback/getter storage for an exact native wrapper, selected before
    /// registration. Legacy refs and all proxies/subclasses keep dictionaries.
    pub(crate) fixed_wrapper: bool,
    /// Whether another `ref(x)` or `proxy(x)` gives this slot's wrapper: it
    /// has no callback, and its class is the kind's own. Set before
    /// registration; at most one such slot of a kind lives for a referent.
    pub(crate) shared: bool,
    /// Cached `id(referent)` so the weakref's `__hash__`
    /// remains stable across the referent's life.
    pub identity_hash: i64,
    /// Has the referent been cleared?
    pub dead: AtomicBool,
    /// Type tag used for `isinstance(w, weakref.ProxyType)`
    /// distinction: 0 = ref, 1 = proxy, 2 = callable proxy.
    pub kind: u8,
    /// Back-pointer to the user-visible weakref object built around
    /// this slot. Weak so the slot doesn't keep the Python wrapper
    /// alive; lets `obj.__weakref__` / `weakref.getweakrefs` return
    /// the *same* object the user holds.
    pub py_ref: RefCell<Option<crate::sync::Weak<crate::types::PyInstance>>>,
}

// A process-wide identity recognizes native storage across threads without
// confusing subclass slots with the same names. Only 64-bit exact refs use it.
static WRAPPER_LAYOUT: std::sync::OnceLock<SharedSlice<DictKey>> = std::sync::OnceLock::new();

pub(crate) fn fixed_wrapper_storage(getter: Object, callback: Object) -> crate::types::SlotStorage {
    let layout = WRAPPER_LAYOUT
        .get_or_init(|| vec![WrapperKey::Get.owned(), WrapperKey::Callback.owned()].into());
    crate::types::SlotStorage::from_layout(layout.clone(), vec![getter, callback])
}

/// Read authoritative native state before any materialized instance dict.
/// Exact native wrappers don't use managed inline dictionary values. The
/// flag is only a negative filter; layout identity validates the storage.
pub(crate) fn wrapper_value(inst: &crate::types::PyInstance, key: WrapperKey) -> Option<Object> {
    if !inst.inline_values.get() {
        if let Some(layout) = WRAPPER_LAYOUT.get() {
            let slots = inst.slots.borrow();
            if let Some(values) = slots.values_for_layout(layout) {
                return match key {
                    WrapperKey::Get => values.first().cloned(),
                    WrapperKey::Callback => values.get(1).cloned(),
                    _ => None,
                };
            }
        }
    }
    // (Where a subclass's wrapper is made to hold it.)
    let at = match key {
        WrapperKey::Get => 0,
        WrapperKey::Callback => 1,
        _ => 2,
    };
    dict_entry(&inst.dict.get()?.borrow(), key, at).cloned()
}

/// `key`'s value in the dictionary `d` of a wrapper: read at its entry
/// `at`, where the wrapper was made with it, else looked up.
#[inline]
pub(crate) fn dict_entry(
    d: &crate::object::DictData,
    key: WrapperKey,
    at: usize,
) -> Option<&Object> {
    let name = WRAPPER_NAMES[key as usize];
    match d.get_index(at) {
        Some((DictKey(Object::Str(k)), v)) if **k == *name => Some(v),
        _ => d.get(&StrKey(name)),
    }
}

/// Whether the exact native wrapper `inst` (its slots laid out as
/// [`fixed_wrapper_storage`] lays them) has no callback, read in place
/// with no reference taken: `None` for a wrapper that keeps its state some
/// other way, which [`wrapper_value`] reads.
#[inline]
pub(crate) fn fixed_wrapper_lacks_callback(inst: &crate::types::PyInstance) -> Option<bool> {
    if inst.inline_values.get() {
        return None;
    }
    let layout = WRAPPER_LAYOUT.get()?;
    // SAFETY: a read of the wrapper's own slots that runs nothing.
    let slots = unsafe { inst.slots.peek() }?;
    Some(matches!(
        slots.values_for_layout(layout)?.get(1),
        None | Some(Object::None)
    ))
}

/// The referent of weakref wrapper `inst` (or `None` once it died), by a
/// call of its deref closure read in place from the wrapper's laid-out
/// slots (no reference taken): `None` for a wrapper that keeps them some
/// other way, which [`wrapper_value`] reads.
#[inline]
pub(crate) fn wrapper_deref_in_place(
    inst: &crate::types::PyInstance,
) -> Option<Result<Object, crate::RuntimeError>> {
    if inst.inline_values.get() {
        return None;
    }
    let layout = WRAPPER_LAYOUT.get()?;
    // SAFETY: a read of the wrapper's own slots; the closure called below
    // touches only its weak slot, never the wrapper.
    let slots = unsafe { inst.slots.peek() }?;
    match slots.values_for_layout(layout)?.first()? {
        Object::Builtin(b) => Some((b.call)(&[])),
        _ => None,
    }
}

/// Weakref kinds as exposed to Python. Numeric so the field
/// fits in a `u8`.
pub mod kind {
    pub const REF: u8 = 0;
    pub const PROXY: u8 = 1;
    pub const CALLABLE_PROXY: u8 = 2;
}

/// A slot's referent. Every Python-visible referent has a heap allocation
/// and is held weakly; a value without one (only the registry's own unit
/// tests make such slots) is simply held.
#[allow(missing_debug_implementations)]
pub enum WeakTarget {
    Weak(crate::weak_object::WeakObject),
    Strong(Object),
}

impl WeakTarget {
    pub fn new(target: &Object) -> Self {
        match crate::weak_object::WeakObject::new(target) {
            Some(w) => Self::Weak(w),
            None => Self::Strong(target.clone()),
        }
    }

    /// The referent, while it is alive.
    pub fn upgrade(&self) -> Option<Object> {
        match self {
            Self::Weak(w) => w.upgrade(),
            Self::Strong(o) => Some(o.clone()),
        }
    }

    /// Whether the referent's `Drop` clears its slots itself, by
    /// [`on_death`].
    fn tells_its_death(target: &Object) -> bool {
        matches!(
            target,
            Object::Instance(_)
                | Object::Type(_)
                | Object::Function(_)
                | Object::BoundMethod(_)
                | Object::Module(_)
                | Object::FrozenSet(_)
                | Object::File(_)
                | Object::MemoryView(_)
        )
    }

    /// Whether the referent has died.
    pub fn is_dead(&self) -> bool {
        match self {
            Self::Weak(w) => w.is_dead(),
            Self::Strong(_) => false,
        }
    }
}

impl WeakRefSlot {
    pub fn new(target_id: ObjectId, target: Object, has_callback: bool, kind: u8) -> Self {
        Self {
            target_id,
            silent: !WeakTarget::tells_its_death(&target),
            target: RefCell::new(Some(WeakTarget::new(&target))),
            has_callback,
            fixed_wrapper: false,
            shared: false,
            identity_hash: target_id as i64,
            dead: AtomicBool::new(false),
            kind,
            py_ref: RefCell::new(None),
        }
    }

    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }

    pub fn upgrade(&self) -> Option<Object> {
        if self.is_dead() {
            return None;
        }
        self.target.borrow().as_ref()?.upgrade()
    }

    /// Whether the referent died without this slot being cleared yet (a
    /// kind with no death hook; see `sweep_dead_targets`).
    pub fn target_died(&self) -> bool {
        !self.is_dead()
            && self
                .target
                .try_borrow()
                .is_ok_and(|t| t.as_ref().is_some_and(WeakTarget::is_dead))
    }

    /// Clear the slot. Returns the callback (if any) so the caller can
    /// invoke it on the calling thread. The callback is *taken* from
    /// the wrapper's traced storage (set to `None` there), matching
    /// CPython, which drops `wr_callback` once it has fired:
    /// `ref.__callback__` reads `None` afterwards
    /// (test_callback_attribute_after_deletion). If the wrapper object
    /// itself is already gone, the callback died with it and there is
    /// nothing to call — also CPython's behavior.
    pub fn clear(&self) -> Option<Object> {
        if self.dead.swap(true, Ordering::AcqRel) {
            return None;
        }
        *self.target.borrow_mut() = None;
        if !self.has_callback {
            return None;
        }
        let inst = self.py_ref.borrow().as_ref().and_then(Weak::upgrade)?;
        if self.fixed_wrapper {
            let mut slots = inst.slots.try_borrow_mut().ok()?;
            let values = slots.values_for_layout_mut(WRAPPER_LAYOUT.get()?)?;
            let callback = std::mem::replace(values.get_mut(1)?, Object::None);
            drop(slots);
            return (!matches!(callback, Object::None)).then_some(callback);
        }
        let mut d = inst.dict_cell().try_borrow_mut().ok()?;
        match d.get(&StrKey("__callback__")).cloned() {
            None | Some(Object::None) => None,
            Some(cb) => {
                d.insert(WrapperKey::Callback.owned(), Object::None);
                Some(cb)
            }
        }
    }

    /// The live callback, read (non-destructively) from the wrapper's
    /// traced storage.
    pub fn callback(&self) -> Option<Object> {
        if !self.has_callback || self.is_dead() {
            return None;
        }
        let inst = self.py_ref.borrow().as_ref().and_then(Weak::upgrade)?;
        let v = if self.fixed_wrapper {
            inst.slots
                .borrow()
                .values_for_layout(WRAPPER_LAYOUT.get()?)?
                .get(1)
                .cloned()
        } else {
            inst.dict_cell()
                .borrow()
                .get(&StrKey("__callback__"))
                .cloned()
        };
        match v {
            None | Some(Object::None) => None,
            v => v,
        }
    }
}

/// Per-id registry. A hash index serves identity lookups; snapshots sort
/// selected ids so collection keeps its previous target order. Dead slots
/// can be pruned in place.
///
/// **Process-global** (see [`REGISTRY`]), mirroring the cycle
/// collector ([`crate::gc_trace`]). RFC 0025 made the whole VM heap
/// `Arc`-rooted: an `Object` allocated on one OS thread can be
/// referenced — and weakly referenced — from another (a
/// `ThreadPoolExecutor` shared with its worker threads is the
/// canonical case). A per-thread registry could therefore never
/// account for, or clear, a weakref whose referent dies on a thread
/// other than the one that created the weakref, so cross-thread
/// finalizers (e.g. `weakref.ref(executor, cb)` → `cb` posting a
/// shutdown sentinel) would never fire. Every mutation happens under
/// the GIL, so the shared map's `GilCell` is effectively uncontended.
#[derive(Default)]
#[allow(missing_debug_implementations)]
pub struct WeakRefRegistry {
    inner: RefCell<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    /// Each referent's slots stay in registration order. Weak ownership
    /// lets a slot die when no Python reference holds its wrapper.
    slots: std::collections::HashMap<ObjectId, Watchers, BuildHasherDefault<ObjectIdHasher>>,
    /// Bumped on every register call. Used as a cheap
    /// "version" counter so cache-invalidation paths can know
    /// when to re-scan.
    version: u64,
    /// Bloom-style pre-filter over watched ids (4096 bits). The prompt
    /// reaper probes `count`/`strong_clone_count` for *every* dropped
    /// object; once any weakref exists the `is_empty` fast path is gone
    /// and each probe pays a map lookup. A clear bit here proves
    /// the id was never registered, so the overwhelmingly common
    /// "dropped object was never weakly referenced" case stays O(1).
    /// Bits are set on register and only rebuilt on [`WeakRefRegistry::
    /// shrink`]; stale bits merely cost the map lookup they'd have paid
    /// anyway.
    filter: IdFilter,
    /// The referents that don't tell of their death (see
    /// [`WeakRefSlot::silent`]): all that a young collection has to look at,
    /// however many others are watched. Some may be gone from `slots`.
    silent: std::collections::HashSet<ObjectId, BuildHasherDefault<ObjectIdHasher>>,
}

/// The slots watching one referent.
#[derive(Default)]
struct Watchers {
    /// All of them in registration order, dead ones among them: they leave
    /// when the list is full (and at the filters' rebuilds), so that a
    /// registration costs the same however many there are.
    list: Vec<Weak<WeakRefSlot>>,
    /// The ones that another request shares (see [`WeakRefSlot::shared`]),
    /// by their kind: `weakref.ref(x)` finds its reference here, however
    /// many others watch `x`.
    shared: [Weak<WeakRefSlot>; 3],
}

impl Watchers {
    fn add(&mut self, slot: &Arc<WeakRefSlot>) {
        if self.list.len() == self.list.capacity() {
            self.prune();
        }
        self.list.push(Arc::downgrade(slot));
        if slot.shared {
            if let Some(place) = self.shared.get_mut(usize::from(slot.kind)) {
                *place = Arc::downgrade(slot);
            }
        }
    }

    /// Drop the dead slots, and the room of a list that lost most of them.
    fn prune(&mut self) {
        self.list.retain(|w| w.strong_count() > 0);
        if self.list.capacity() > 8 && self.list.len() < self.list.capacity() / 4 {
            self.list.shrink_to(self.list.len() * 2);
        }
    }

    /// Whether the slots that are left are none, the dead ones dropped.
    fn is_spent(&mut self) -> bool {
        self.prune();
        self.list.is_empty()
    }
}

/// Fixed-size bit set keyed by a multiplicative hash of the object id.
struct IdFilter([u64; 64]);

impl Default for IdFilter {
    fn default() -> Self {
        IdFilter([0; 64])
    }
}

impl IdFilter {
    #[inline]
    fn slot(id: ObjectId) -> (usize, u64) {
        let h = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 52; // 12 bits
        ((h >> 6) as usize, 1u64 << (h & 63))
    }

    #[inline]
    fn insert(&mut self, id: ObjectId) {
        let (w, b) = Self::slot(id);
        self.0[w] |= b;
    }

    #[inline]
    fn may_contain(&self, id: ObjectId) -> bool {
        let (w, b) = Self::slot(id);
        self.0[w] & b != 0
    }

    fn clear(&mut self) {
        self.0 = [0; 64];
    }
}

impl WeakRefRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a fresh slot. The caller stores the returned
    /// `Arc<WeakRefSlot>` inside the user-visible `Object::Weak`
    /// variant; the registry only retains a `Weak<…>`.
    pub fn register(&self, slot: Arc<WeakRefSlot>) {
        let mut g = self.inner.borrow_mut();
        g.version = g.version.wrapping_add(1);
        g.filter.insert(slot.target_id);
        // RFC 0065 (WS4): publish to the lock-free miss-filter before
        // the registration becomes observable (we hold the borrow).
        WEAKREF_FILTER.insert(slot.target_id);
        if slot.silent {
            g.silent.insert(slot.target_id);
        }
        g.slots.entry(slot.target_id).or_default().add(&slot);
    }

    /// Walk all slots watching `id`, clear them, and return the
    /// list of `(weakref_object, callback_object)` pairs the
    /// caller should invoke. Removes the entry for `id`.
    pub fn notify_clear(&self, id: ObjectId) -> Vec<(Arc<WeakRefSlot>, Option<Object>)> {
        let entries = Self::take_entries(&mut self.inner.borrow_mut(), id);
        Self::clear_entries(entries)
    }

    fn take_entries(g: &mut RegistryInner, id: ObjectId) -> Vec<Weak<WeakRefSlot>> {
        // Almost no object was ever weakly referenced: skip the map
        // removal on the miss-filter's say-so, exactly as `count` does.
        if g.slots.is_empty() || !g.filter.may_contain(id) {
            return Vec::new();
        }
        g.slots.remove(&id).unwrap_or_default().list
    }

    fn clear_entries(entries: Vec<Weak<WeakRefSlot>>) -> Vec<(Arc<WeakRefSlot>, Option<Object>)> {
        let mut out = Vec::with_capacity(entries.len());
        // CPython fires a referent's weakref callbacks newest-first (its
        // weakref list inserts at the head), so a chain of
        // `weakref.finalize(obj, …)` runs in reverse order of creation
        // (`test_weakref` `FinalizeTestCase.test_order`). The registry keeps
        // them in registration order, so walk it in reverse here.
        for w in entries.into_iter().rev() {
            if let Some(slot) = w.upgrade() {
                let cb = slot.clear();
                out.push((slot, cb));
            }
        }
        out
    }

    /// Number of live weakrefs targeting `id`.
    pub fn count(&self, id: ObjectId) -> usize {
        let g = self.inner.borrow();
        // Hot path: consulted for every dropped object by the prompt
        // reaper; skip the map lookup when `id` was never registered.
        if g.slots.is_empty() || !g.filter.may_contain(id) {
            return 0;
        }
        g.slots
            .get(&id)
            .map(|v| v.list.iter().filter(|w| w.strong_count() > 0).count())
            .unwrap_or(0)
    }

    /// Whether a live weakref targets `id`: `count(id) > 0`.
    pub fn is_watched(&self, id: ObjectId) -> bool {
        let g = self.inner.borrow();
        g.filter.may_contain(id)
            && g.slots
                .get(&id)
                .is_some_and(|v| v.list.iter().any(|w| w.strong_count() > 0))
    }

    /// The ids whose referent died without clearing its slots: the kinds
    /// with no death hook (`set`, `bytearray`, `SimpleNamespace`, code
    /// objects), or a death that found the registry busy. Their slots are cleared by
    /// [`sweep_dead_targets`].
    fn dead_target_ids(&self, all: bool) -> Vec<ObjectId> {
        let Ok(mut g) = self.inner.try_borrow_mut() else {
            return Vec::new();
        };
        let died = |v: &Watchers| {
            v.list
                .iter()
                .filter_map(Weak::upgrade)
                .any(|slot| slot.target_died())
        };
        if all || UNHEARD.swap(false, Ordering::AcqRel) {
            return g
                .slots
                .iter()
                .filter(|(_, v)| died(v))
                .map(|(id, _)| *id)
                .collect();
        }
        let RegistryInner { slots, silent, .. } = &mut *g;
        let mut dead = Vec::new();
        silent.retain(|id| match slots.get(id) {
            Some(v) => {
                if died(v) {
                    dead.push(*id);
                }
                true
            }
            None => false,
        });
        dead
    }

    /// Snapshot the live weakrefs targeting `id` as
    /// `Arc<WeakRefSlot>` values. Used by
    /// `_weakref.getweakrefs(obj)`.
    pub fn collect_strong(&self, id: ObjectId) -> Vec<Arc<WeakRefSlot>> {
        let g = self.inner.borrow();
        match g.slots.get(&id) {
            Some(v) => v.list.iter().filter_map(|w| w.upgrade()).collect(),
            None => Vec::new(),
        }
    }

    /// The slot of `kind` watching `id` that requests share, while it lives
    /// (see [`WeakRefSlot::shared`]).
    pub fn find_shared(&self, id: ObjectId, kind: u8) -> Option<Arc<WeakRefSlot>> {
        let g = self.inner.borrow();
        g.slots.get(&id)?.shared.get(usize::from(kind))?.upgrade()
    }

    /// Total number of registered weakrefs across all ids.
    pub fn total_alive(&self) -> usize {
        let g = self.inner.borrow();
        g.slots
            .values()
            .map(|v| v.list.iter().filter(|w| w.strong_count() > 0).count())
            .sum()
    }

    /// [`maybe_rebuild_filters`]: the entries whose slots all died
    /// dropped, and both filters rebuilt from the ids left, when `stale`
    /// registrations since the last rebuild outnumber those four to one.
    /// (Holding the registry's borrow serializes it against every
    /// registration, which is what makes the rebuilt filter complete; a
    /// busy registry skips the tick.)
    fn rebuild_filters(&self, stale: usize) {
        let Ok(mut g) = self.inner.try_borrow_mut() else {
            return;
        };
        if stale <= g.slots.len().saturating_mul(4) {
            return;
        }
        g.slots.retain(|_, v| !v.is_spent());
        let RegistryInner { slots, filter, .. } = &mut *g;
        filter.clear();
        for id in slots.keys() {
            filter.insert(*id);
        }
        WEAKREF_FILTER.rebuild(slots.keys().copied());
    }

    /// Drop empty entries. Useful as a maintenance tick after
    /// a GC pass.
    pub fn shrink(&self) {
        let mut g = self.inner.borrow_mut();
        g.slots.retain(|_, v| !v.is_spent());
        // Empty or much smaller registries should release their old table.
        g.slots.shrink_to_fit();
        // Rebuild the pre-filter from the surviving ids so bits for
        // long-dead referents stop forcing map lookups.
        let RegistryInner { slots, filter, .. } = &mut *g;
        filter.clear();
        for id in slots.keys() {
            filter.insert(*id);
        }
    }

    /// Snapshot one live target `Object` per watched id. Feeds the
    /// collector's weakref-only sweep for referents that aren't in the
    /// tracked set (functions, methods, …): if the only remaining
    /// strong references to a target are the slots' own clones, the
    /// object is unreachable from Python and its weakrefs must clear.
    pub fn targets(&self) -> Vec<(ObjectId, Object)> {
        self.targets_matching(|_| true)
    }

    /// Snapshot selected ids without touching excluded slots or their targets.
    /// The predicate must only inspect already-borrowed state, since it runs
    /// under the registry borrow. Predicate evaluation order is unspecified;
    /// the selected targets are cloned and returned in ascending id order.
    /// The collector takes its index borrow before this one, as it does
    /// when registering finalizers.
    pub(crate) fn targets_matching(
        &self,
        include: impl Fn(ObjectId) -> bool,
    ) -> Vec<(ObjectId, Object)> {
        let g = self.inner.borrow();
        // The predicate only inspects borrowed state. Excluded slots are
        // never upgraded or borrowed, and sorting precedes target cloning.
        let mut selected: Vec<_> = g.slots.iter().filter(|(id, _)| include(**id)).collect();
        selected.sort_unstable_by_key(|(id, _)| **id);
        selected
            .into_iter()
            .filter_map(|(id, v)| {
                v.list
                    .iter()
                    .filter_map(Weak::upgrade)
                    .find_map(|s| s.target.borrow().as_ref()?.upgrade())
                    .map(|t| (*id, t))
            })
            .collect()
    }

    pub fn version(&self) -> u64 {
        self.inner.borrow().version
    }
}

/// The process-global weakref registry. Shared across every OS
/// thread, exactly like [`crate::gc_trace`]'s `GC_STATE`: weak
/// references must observe and clear referents regardless of which
/// thread allocated the weakref or which thread drops the referent's
/// last strong reference (RFC 0025's `Arc`-rooted, thread-shared
/// heap). The interior `GilCell` makes each borrow memory-safe; the
/// GIL serializes mutations so the lock is effectively uncontended.
/// Never dropped (statics have no drop glue).
static REGISTRY: std::sync::LazyLock<WeakRefRegistry> =
    std::sync::LazyLock::new(WeakRefRegistry::new);

/// RFC 0065 (WS4): miss-filter over every id a weakref was registered
/// for. Every death hook asks "is anything watching this object?"; the
/// overwhelming "no" answer is two relaxed loads here instead of the
/// registry cell's borrow protocol. Stale bits (dead referents) are
/// false positives that take the precise path, never a correctness
/// change; once they outnumber the live registrations, a collection
/// rebuilds the filter from those (see [`maybe_rebuild_filters`]), as an
/// insert-only filter fills as a process weakly references objects that
/// then die, and every death then took the precise path.
static WEAKREF_FILTER: crate::hot_filter::RebuildableBloom =
    crate::hot_filter::RebuildableBloom::new();

/// A referent's death found the registry busy: the next collection looks at
/// all of them.
static UNHEARD: AtomicBool = AtomicBool::new(false);

/// Rebuild the weakref miss filters from the live registrations when
/// most of the ids registered since the last rebuild have died (a
/// collection's maintenance tick). Dead entries leave the registry first.
pub fn maybe_rebuild_filters() {
    let stale = WEAKREF_FILTER.inserts_since_rebuild();
    if stale > 4096 {
        REGISTRY.rebuild_filters(stale);
    }
}

/// Run a closure with the process-global weakref registry. Used by
/// helper free functions in this module.
pub fn with_registry<R>(f: impl FnOnce(&WeakRefRegistry) -> R) -> R {
    f(&REGISTRY)
}

/// Convenience: register a slot in the current thread's
/// registry.
pub fn register(slot: Arc<WeakRefSlot>) {
    with_registry(|r| r.register(slot));
}

/// Convenience: notify the current thread's registry that `id`
/// has died.
pub fn notify_clear(id: ObjectId) -> Vec<(Arc<WeakRefSlot>, Option<Object>)> {
    with_registry(|r| r.notify_clear(id))
}

/// Queue every callback from a `notify_clear` result for invocation at
/// the next interpreter safe point. The callback argument is the
/// user-visible weakref object (recovered through the slot's `py_ref`
/// back-pointer; `None` if the wrapper itself is already gone — in that
/// case the callback is dropped, matching CPython, which clears a dead
/// ref's callback without calling it).
pub fn queue_callbacks(cleared: Vec<(Arc<WeakRefSlot>, Option<Object>)>) {
    for (slot, cb) in cleared {
        if let Some(cb) = cb {
            queue_callback(&slot, cb);
        }
    }
}

/// [`queue_callbacks`] of one cleared slot's callback.
fn queue_callback(slot: &WeakRefSlot, cb: Object) {
    let wr = slot
        .py_ref
        .borrow()
        .as_ref()
        .and_then(Weak::upgrade)
        .map(Object::Instance);
    if let Some(wr) = wr {
        crate::vm_singletons::push_pending_weakref_callback(cb, wr);
    }
}

/// RFC 0077 (WS2): two relaxed loads answering "was a weakref ever
/// registered for `id`?" (false positives possible, never false
/// negatives). The precise drop note uses it to decide whether a
/// non-final drop of a tracked object could still collapse its
/// effective refcount through registry-held clones.
#[inline]
pub fn may_have_weakrefs(id: ObjectId) -> bool {
    WEAKREF_FILTER.may_contain(id)
}

/// Convenience: weakref count for `id` in the current thread.
pub fn count_for(id: ObjectId) -> usize {
    // RFC 0065 (WS4): usually-miss probe — skip the registry borrow.
    if !WEAKREF_FILTER.may_contain(id) {
        return 0;
    }
    with_registry(|r| r.count(id))
}

/// Whether a live weakref targets `id`.
pub fn is_watched(id: ObjectId) -> bool {
    WEAKREF_FILTER.may_contain(id) && with_registry(|r| r.is_watched(id))
}

/// The death hook every weakly referenceable object's `Drop` calls with
/// its own id: clear the slots watching it and queue their callbacks for
/// the next safe point, as CPython's `tp_dealloc` does. One relaxed load
/// when no weakref was ever registered for `id`.
#[inline]
pub fn on_death(id: ObjectId) {
    if WEAKREF_FILTER.may_contain(id) {
        on_death_slow(id);
    }
}

#[cold]
fn on_death_slow(id: ObjectId) {
    // A death during a registry borrow leaves the slots for
    // `sweep_dead_targets`.
    let entries = {
        let Ok(mut g) = REGISTRY.inner.try_borrow_mut() else {
            UNHEARD.store(true, Ordering::Release);
            return;
        };
        WeakRefRegistry::take_entries(&mut g, id)
    };
    // `clear_entries` and `queue_callbacks` in one pass, newest first:
    // the callbacks only queue, so each runs after every slot is clear.
    for w in entries.into_iter().rev() {
        let Some(slot) = w.upgrade() else {
            continue;
        };
        if let Some(cb) = slot.clear() {
            queue_callback(&slot, cb);
        }
    }
}

/// Clear the slots of referents that died without their death hook
/// clearing them, and queue the callbacks. Run by every collection: over
/// `all` referents by a full one, and else over those of the kinds that need
/// it.
pub fn sweep_dead_targets(all: bool) -> usize {
    let ids = REGISTRY.dead_target_ids(all);
    for &id in &ids {
        queue_callbacks(notify_clear(id));
    }
    ids.len()
}

/// Convenience: collect every live weakref for `id` in the
/// current thread.
pub fn collect_for(id: ObjectId) -> Vec<Arc<WeakRefSlot>> {
    with_registry(|r| r.collect_strong(id))
}

/// [`WeakRefRegistry::find_shared`] on the process's registry.
pub fn shared_for(id: ObjectId, kind: u8) -> Option<Arc<WeakRefSlot>> {
    // (An id never registered has no slots: `weakref.ref(x)` of an object
    // with no ref yet, the usual case, skips the registry's borrow.)
    if !WEAKREF_FILTER.may_contain(id) {
        return None;
    }
    with_registry(|r| r.find_shared(id, kind))
}

/// Allocate a fresh synthetic object id. Used for objects that
/// don't have a stable address (synthetic Rust-side
/// constructions like `Object::Weak` itself).
pub fn next_synthetic_id() -> ObjectId {
    static NEXT: AtomicU64 = AtomicU64::new(1 << 32);
    NEXT.fetch_add(1, Ordering::AcqRel)
}

/// Compute a stable identity for an `Object`. Mirrors
/// `id(obj)` semantics from Python — two `Object` clones of
/// the same `Rc` produce the same id; `Object::Int(5)` and a
/// freshly-constructed `Object::Int(5)` *also* produce the
/// same id because small ints are interned.
#[inline]
pub fn id_of(obj: &Object) -> ObjectId {
    // A heap variant's id is its payload's address, found from the tag
    // alone (a foreign proxy reports its `PyObject`'s instead).
    match obj.payload_addr() {
        Some(addr) if !matches!(obj, Object::Foreign(_)) => {
            debug_assert_eq!(addr as u64, id_of_by_variant(obj));
            addr as u64
        }
        _ => id_of_by_variant(obj),
    }
}

/// [`id_of`] by variant: the scalars' fixed ids and the foreign proxy's.
#[inline(never)]
fn id_of_by_variant(obj: &Object) -> ObjectId {
    use crate::sync::Rc;
    match obj {
        Object::None => 1,
        Object::Unbound => 1,
        Object::Bool(false) => 2,
        Object::Bool(true) => 3,
        Object::Int(n) => 0x1000_0000_0000_0000u64 ^ (*n as u64),
        Object::Float(f) => 0x2000_0000_0000_0000u64 ^ f.to_bits(),
        // A thin payload's id is its allocation's address (the header, not
        // the view its `as_ptr` returns), as `payload_addr` reads it.
        Object::Str(_) | Object::WStr(_) | Object::Bytes(_) | Object::Tuple(_) => {
            obj.payload_addr().map_or(0, |a| a as u64)
        }
        Object::List(l) => Rc::as_ptr(l) as usize as u64,
        Object::Dict(d) => Rc::as_ptr(d) as usize as u64,
        Object::Set(s) => Rc::as_ptr(s) as usize as u64,
        Object::FrozenSet(s) => Rc::as_ptr(s) as usize as u64,
        Object::ByteArray(b) => Rc::as_ptr(b) as usize as u64,
        Object::Function(f) => Rc::as_ptr(f) as usize as u64,
        Object::Builtin(b) => Rc::as_ptr(b) as usize as u64,
        Object::BoundMethod(b) => Rc::as_ptr(b) as usize as u64,
        Object::Code(c) => Rc::as_ptr(c) as usize as u64,
        Object::Type(t) => Rc::as_ptr(t) as usize as u64,
        Object::Instance(i) => Rc::as_ptr(i) as usize as u64,
        Object::Module(m) => Rc::as_ptr(m) as usize as u64,
        Object::Generator(g) => Rc::as_ptr(g) as usize as u64,
        Object::Coroutine(g) => Rc::as_ptr(g) as usize as u64,
        Object::AsyncGenerator(g) => Rc::as_ptr(g) as usize as u64,
        Object::AsyncGenAwait(a) => Rc::as_ptr(a) as usize as u64,
        Object::Iter(i) => Rc::as_ptr(i) as usize as u64,
        Object::Range(r) => Rc::as_ptr(r) as usize as u64,
        Object::Cell(c) => Rc::as_ptr(c) as usize as u64,
        Object::Slice(s) => Rc::as_ptr(s) as usize as u64,
        Object::File(f) => Rc::as_ptr(f) as usize as u64,
        Object::Property(p) => Rc::as_ptr(p) as usize as u64,
        Object::StaticMethod(s) => Rc::as_ptr(s) as usize as u64,
        Object::ClassMethod(c) => Rc::as_ptr(c) as usize as u64,
        Object::SlotDescriptor(s) => Rc::as_ptr(s) as usize as u64,
        Object::Frame(f) => Rc::as_ptr(f) as usize as u64,
        Object::Traceback(t) => Rc::as_ptr(t) as usize as u64,
        Object::MemoryView(m) => Rc::as_ptr(m) as usize as u64,
        Object::MappingProxy(d) => Rc::as_ptr(d) as usize as u64,
        Object::MappingProxyObj(o) => Rc::as_ptr(o) as usize as u64,
        Object::DictView(v) => Rc::as_ptr(v) as usize as u64,
        Object::SimpleNamespace(d) => Rc::as_ptr(d) as usize as u64,
        Object::LazyIter(l) => Rc::as_ptr(l) as usize as u64,
        Object::Capsule(c) => Rc::as_ptr(c) as usize as u64,
        Object::Foreign(s) => s.ptr as u64,
        Object::Long(b) => Rc::as_ptr(b) as usize as u64,
        Object::Complex(c) => Rc::as_ptr(c) as usize as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_register_and_clear() {
        let reg = WeakRefRegistry::new();
        let slot = Arc::new(WeakRefSlot::new(42, Object::Int(7), false, kind::REF));
        reg.register(slot.clone());
        assert_eq!(reg.count(42), 1);
        let cleared = reg.notify_clear(42);
        assert_eq!(cleared.len(), 1);
        assert!(slot.is_dead());
        assert_eq!(reg.count(42), 0);
    }

    #[test]
    fn shrink_drops_dead_slots() {
        let reg = WeakRefRegistry::new();
        {
            let slot = Arc::new(WeakRefSlot::new(99, Object::Int(0), false, kind::REF));
            reg.register(slot);
        }
        reg.shrink();
        assert_eq!(reg.count(99), 0);
    }

    #[test]
    fn thread_local_registry_works() {
        let slot = Arc::new(WeakRefSlot::new(1, Object::Int(0), false, kind::REF));
        register(slot.clone());
        assert_eq!(count_for(1), 1);
        let cleared = notify_clear(1);
        assert_eq!(cleared.len(), 1);
        assert!(slot.is_dead());
    }

    #[test]
    fn registry_counts_and_clear_order_survive_dead_watchers() {
        let reg = WeakRefRegistry::new();
        let first = Arc::new(WeakRefSlot::new(64, Object::Int(1), false, kind::REF));
        let dead = Arc::new(WeakRefSlot::new(64, Object::Int(1), false, kind::REF));
        let last = Arc::new(WeakRefSlot::new(64, Object::Int(1), false, kind::REF));
        reg.register(first.clone());
        reg.register(dead.clone());
        reg.register(last.clone());
        drop(dead);
        assert_eq!(reg.count(64), 2);
        first.clear();
        // A still-owned, cleared slot is a live wrapper.
        assert_eq!(reg.count(64), 2);
        reg.shrink();
        let watchers = reg.collect_strong(64);
        assert_eq!(watchers.len(), 2);
        assert!(Arc::ptr_eq(&watchers[0], &first));
        assert!(Arc::ptr_eq(&watchers[1], &last));
        let cleared = reg.notify_clear(64);
        assert_eq!(cleared.len(), 2);
        assert!(Arc::ptr_eq(&cleared[0].0, &last));
        assert!(Arc::ptr_eq(&cleared[1].0, &first));
        assert!(last.upgrade().is_none());
        assert_eq!(reg.count(64), 0);
        assert!(reg.notify_clear(64).is_empty());
    }

    #[test]
    fn many_watchers_register_at_a_constant_cost_and_the_shared_one_is_found() {
        let reg = WeakRefRegistry::new();
        let new = |shared: bool| {
            let mut slot = WeakRefSlot::new(8, Object::Int(1), !shared, kind::REF);
            slot.shared = shared;
            Arc::new(slot)
        };
        let kept: Vec<_> = (0..100).map(|_| new(false)).collect();
        for slot in &kept {
            reg.register(slot.clone());
        }
        assert!(reg.find_shared(8, kind::REF).is_none());
        let shared = new(true);
        reg.register(shared.clone());
        // Slots that die at once leave the list as it fills again.
        for _ in 0..10_000 {
            reg.register(new(false));
        }
        assert!(reg.inner.borrow().slots[&8].list.len() <= 256);
        assert!(reg
            .find_shared(8, kind::REF)
            .is_some_and(|s| Arc::ptr_eq(&s, &shared)));
        assert!(reg.find_shared(8, kind::PROXY).is_none());
        assert_eq!(reg.count(8), 101);
        assert!(reg.is_watched(8) && !reg.is_watched(9));
        drop(shared);
        assert!(reg.find_shared(8, kind::REF).is_none());
        let cleared = reg.notify_clear(8);
        assert_eq!(cleared.len(), 100);
        assert!(Arc::ptr_eq(&cleared[0].0, &kept[99]));
        assert!(!reg.is_watched(8));
    }

    #[test]
    fn registry_snapshots_order_selected_targets_without_accessing_excluded_slots() {
        let reg = WeakRefRegistry::new();
        let ids = [96, 16, 128, 64, 32];
        let slots: Vec<_> = ids
            .iter()
            .map(|id| {
                let slot = Arc::new(WeakRefSlot::new(
                    *id,
                    Object::Int(*id as i64),
                    false,
                    kind::REF,
                ));
                reg.register(slot.clone());
                slot
            })
            .collect();
        let excluded = slots[2].target.borrow_mut();
        let selected = reg.targets_matching(|id| id != 128);
        assert_eq!(
            selected.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [16, 32, 64, 96]
        );
        for (id, target) in selected {
            assert!(matches!(target, Object::Int(value) if value == id as i64));
        }
        drop(excluded);
        slots[1].clear();
        assert_eq!(
            reg.targets().iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [32, 64, 96, 128]
        );
        drop(slots);
        reg.shrink();
        assert!(reg.targets().is_empty());
        assert_eq!(reg.total_alive(), 0);
        // Reusing an id after pruning must republish both filters.
        let replacement = Arc::new(WeakRefSlot::new(16, Object::Int(7), false, kind::REF));
        reg.register(replacement.clone());
        assert_eq!(reg.count(16), 1);
        assert_eq!(reg.count(17), 0);
        assert!(reg.collect_strong(17).is_empty());
        assert!(reg.notify_clear(17).is_empty());
    }
}
