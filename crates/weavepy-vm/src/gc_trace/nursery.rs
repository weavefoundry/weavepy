//! The newborns of threads that run without the GIL.
//!
//! With it, what was born since the last collection is on lists that any
//! birth and any death updates (see [`GcState::newborn`] and [`YoungSet`]).
//! Without it every thread would wait for every other at those, at each list
//! it makes or drops. So threads have lists of their own then, each under a
//! lock that as a rule nobody else wants: a death takes the one of the thread
//! where the object was born, which is most often its own.
//!
//! Only a birth and a death change them while threads run. A collection
//! empties them into its registry, with the world stopped.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use super::{
    container_can_cycle, mark, GcState, Newborn, WeakObject, YoungKind, YoungSet, DEFERRED,
    NEWBORN_ROOM, NO_SLOT, NURSED, TEMP_BIT, YOUNG_BIT,
};
use crate::object::Object;

/// How many nurseries there are. (Two threads that run at once share one when
/// there are more of them, or by chance.)
pub(super) const NURSERIES: u32 = 64;

/// The bits of a [`super::GcSlot`] that holds [`YOUNG_BIT`] which are the
/// position; those above say which nursery's, plus one, or none.
pub(super) const PLACE: u32 = (1 << AT_NURSERY) - 1;
const AT_NURSERY: u32 = 24;

/// The lists of containers that a nursery has: those born holding only
/// atomic values, and the others.
const INERT: u32 = 0;
const LIVELY: u32 = 1;

/// How many more objects a nursery holds before it tells the young
/// collection's count.
const TELLS: usize = 256;

/// Whether any nursery may hold something.
static USED: AtomicBool = AtomicBool::new(false);

// (Each on cache lines of its own.)
#[repr(align(128))]
struct Nursery {
    /// Whether a thread is at the lists.
    busy: AtomicU32,
    lists: UnsafeCell<Lists>,
}

// SAFETY: the lists are reached under the lock alone, and what they point to
// may be sent and shared.
unsafe impl Sync for Nursery {}

pub(crate) struct Lists {
    instances: YoungSet<crate::types::PyInstance>,
    functions: YoungSet<crate::object::PyFunction>,
    generators: YoungSet<crate::object::PyGenerator>,
    containers: [Vec<Newborn>; 2],
    /// How many of the members the young collection's count has been told.
    told: usize,
}

static ALL: [Nursery; NURSERIES as usize] = [const {
    Nursery {
        busy: AtomicU32::new(0),
        lists: UnsafeCell::new(Lists {
            instances: YoungSet::new(),
            functions: YoungSet::new(),
            generators: YoungSet::new(),
            containers: [Vec::new(), Vec::new()],
            told: 0,
        }),
    }
}; NURSERIES as usize];

/// A nursery's lists, its lock held.
struct Held(&'static Nursery);

impl Nursery {
    /// (Nothing done under the lock runs code or frees an object.)
    #[inline]
    fn hold(&'static self) -> Held {
        let mut spins = 0u32;
        while self
            .busy
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            spins += 1;
            if spins < 200 {
                std::hint::spin_loop();
            } else {
                crate::sync::give_way();
            }
        }
        Held(self)
    }
}

impl Drop for Held {
    #[inline]
    fn drop(&mut self) {
        self.0.busy.store(0, Ordering::Release);
    }
}

impl std::ops::Deref for Held {
    type Target = Lists;

    #[inline]
    fn deref(&self) -> &Lists {
        // SAFETY: the lock is held.
        unsafe { &*self.0.lists.get() }
    }
}

impl std::ops::DerefMut for Held {
    #[inline]
    fn deref_mut(&mut self) -> &mut Lists {
        // SAFETY: the lock is held, and this borrow of it exclusive.
        unsafe { &mut *self.0.lists.get() }
    }
}

impl Lists {
    /// How many members may be part of a cycle.
    #[inline]
    fn live(&self) -> usize {
        self.instances.0.len()
            + self.functions.0.len()
            + self.generators.0.len()
            + self.containers[LIVELY as usize].len()
    }

    /// After a birth: whether to add [`TELLS`] to the young collection's
    /// count.
    #[inline]
    fn tells(&mut self) -> bool {
        let over = self.live() >= self.told + TELLS;
        if over {
            self.told += TELLS;
        }
        over
    }
}

/// A kind of object with a list of its own in each nursery.
pub(crate) trait Nursed: Sized {
    fn list(lists: &mut Lists) -> &mut YoungSet<Self>;
}

impl Nursed for crate::types::PyInstance {
    #[inline]
    fn list(lists: &mut Lists) -> &mut YoungSet<Self> {
        &mut lists.instances
    }
}

impl Nursed for crate::object::PyFunction {
    #[inline]
    fn list(lists: &mut Lists) -> &mut YoungSet<Self> {
        &mut lists.functions
    }
}

impl Nursed for crate::object::PyGenerator {
    #[inline]
    fn list(lists: &mut Lists) -> &mut YoungSet<Self> {
        &mut lists.generators
    }
}

/// The calling thread's.
#[inline]
fn mine() -> u32 {
    crate::sync::current_cell_id() % NURSERIES
}

/// Which nursery the place `slot` of a young object is in, if any.
#[inline]
pub(super) fn of_slot(slot: u32) -> Option<u32> {
    if slot < YOUNG_BIT || slot == NO_SLOT {
        return None;
    }
    ((slot & !YOUNG_BIT) >> AT_NURSERY).checked_sub(1)
}

/// Which nursery the mark `m` of a container says it's in, if any, and which
/// of its lists.
#[inline]
fn of_mark(m: u32) -> Option<(u32, usize)> {
    if !(NURSED..super::NEWBORN).contains(&m) {
        return None;
    }
    let list = (m - NURSED) / NEWBORN_ROOM;
    Some((list / 2, (list % 2) as usize))
}

/// Whether the mark `m` is that of a container in a nursery that could be
/// part of a cycle.
pub(super) fn is_lively(m: u32) -> bool {
    of_mark(m).is_some_and(|(_, which)| which == LIVELY as usize)
}

impl GcState {
    /// Put the newborn `obj` (alive, in an `Rc`) in the thread's nursery,
    /// unless the collector holds it already. `false` leaves it out.
    pub(super) fn nurse_free<T: YoungKind + Nursed>(&self, obj: &T) -> bool {
        let n = mine();
        let tells = {
            let mut lists = ALL[n as usize].hold();
            let set = T::list(&mut lists);
            let at = set.0.len();
            if at > PLACE as usize {
                return false;
            }
            let slot = YOUNG_BIT | (n + 1) << AT_NURSERY | at as u32;
            if !obj.young_slot().claim(slot) {
                return true;
            }
            set.0.push(std::ptr::from_ref(obj));
            lists.tells()
        };
        self.nursed(tells);
        true
    }

    #[inline]
    fn nursed(&self, tells: bool) {
        if tells {
            USED.store(true, Ordering::Relaxed);
            self.note_gen0_allocs(TELLS);
        } else if !USED.load(Ordering::Relaxed) {
            USED.store(true, Ordering::Relaxed);
        }
    }

    /// `obj`, dying or leaving, goes from nursery `n`, where its slot said it
    /// is.
    pub(super) fn leave_nursery<T: YoungKind + Nursed>(obj: *const T, n: u32) {
        let mut lists = ALL[n as usize].hold();
        // SAFETY: `obj` is dying at most.
        let slot = unsafe { (*obj).young_slot().get() };
        if of_slot(slot) == Some(n) {
            // SAFETY: under the lock, a member's slot is its place.
            unsafe { T::list(&mut lists).remove_at(slot) };
        }
    }

    /// [`GcState::adopt`] without the GIL: the container whose counts are at
    /// `counts` goes into the thread's nursery. `None` leaves it out: there
    /// is no room.
    pub(super) fn adopt_free(
        &self,
        counts: *const AtomicUsize,
        kind: usize,
        inert: bool,
    ) -> Option<bool> {
        let n = mine();
        let which = if inert { INERT } else { LIVELY };
        let tells = {
            let mut lists = ALL[n as usize].hold();
            let items = &mut lists.containers[which as usize];
            let at = items.len() as u32;
            if at >= NEWBORN_ROOM {
                return None;
            }
            let m = NURSED + (n * 2 + which) * NEWBORN_ROOM + at;
            // SAFETY: the caller's container is alive; the count this adds is
            // the member's.
            if !unsafe { mark::claim(counts.add(1), m, 1) } {
                return Some(false);
            }
            items.push(Newborn::new(counts, kind));
            !inert && lists.tells()
        };
        self.nursed(tells);
        Some(false)
    }

    /// The container whose weak count is `word`, dying or leaving, goes from
    /// the nursery its mark names, if it does.
    ///
    /// # Safety
    ///
    /// Something other than the nursery keeps the allocation.
    pub(super) unsafe fn leave_container_nursery(word: *const AtomicUsize) -> bool {
        // SAFETY: the caller's.
        let m = || unsafe { mark::get(word) };
        let Some((n, _)) = m().and_then(of_mark) else {
            return false;
        };
        let mut lists = ALL[n as usize].hold();
        // (Another may have taken its place, before the lock.)
        let Some(m) = m() else { return false };
        let Some((now, which)) = of_mark(m) else {
            return false;
        };
        if now != n {
            return false;
        }
        let at = ((m - NURSED) % NEWBORN_ROOM) as usize;
        let gone = Newborn::take_out(&mut lists.containers[which], at);
        drop(lists);
        drop(gone.into_weak());
        true
    }

    /// Hand what the nurseries hold to the collector's lists and registry.
    pub(super) fn empty_nurseries(&self) {
        if !USED.load(Ordering::Relaxed) {
            return;
        }
        let Some(_world) = crate::world::stop(crate::world::A_WHILE) else {
            return;
        };
        self.empty_all();
    }

    /// [`Self::empty_nurseries`] with no other thread running.
    pub(super) fn empty_all(&self) {
        USED.store(false, Ordering::Relaxed);
        for nursery in &ALL {
            self.empty(nursery);
        }
    }

    fn empty(&self, nursery: &'static Nursery) {
        let mut weaks = Vec::new();
        let mut globals = Vec::new();
        let mut inert = Vec::new();
        let told = {
            let mut lists = nursery.hold();
            leave_all(&mut lists.functions, &mut weaks, |f, w| {
                globals.push(f.globals.clone());
                WeakObject::Function(w)
            });
            leave_all(&mut lists.generators, &mut weaks, |g, w| match g.kind {
                crate::object::CoroutineKind::Generator => WeakObject::Generator(w),
                crate::object::CoroutineKind::Coroutine => WeakObject::Coroutine(w),
                crate::object::CoroutineKind::AsyncGenerator => WeakObject::AsyncGenerator(w),
            });
            leave_all(&mut lists.instances, &mut weaks, |_, w| {
                WeakObject::Instance(w)
            });
            for (which, items) in lists.containers.iter_mut().enumerate() {
                for n in items.drain(..) {
                    // SAFETY: alive (just checked), with the world stopped,
                    // and the look runs no code.
                    if n.is_dead() {
                        drop(n.into_weak());
                    } else if which == LIVELY as usize
                        || unsafe { n.with_borrowed(container_can_cycle) }
                    {
                        weaks.push(n.into_weak());
                    } else {
                        n.unmark();
                        inert.push(n);
                    }
                }
            }
            std::mem::take(&mut lists.told)
        };
        for g in globals {
            self.register(&Object::Dict(g));
        }
        if !inert.is_empty() {
            // (Those go where a sweep looks at them from now on.)
            let mut deferred = self.newborn[DEFERRED as usize].borrow_mut();
            for n in inert {
                // SAFETY: unmarked, and its handle moves with it.
                if !unsafe { n.settle(&mut deferred, DEFERRED) } {
                    self.unmarked_newborn.store(true, Ordering::Relaxed);
                }
            }
        }
        let added = self.enter_all(weaks);
        if added > told {
            self.note_gen0_allocs(added - told);
        }
    }

    /// How many objects the nurseries hold that could be part of a cycle:
    /// counted, as far as the young collection's count goes.
    pub(super) fn nurseries_live(&self) -> usize {
        if !USED.load(Ordering::Relaxed) {
            return 0;
        }
        ALL.iter()
            .map(|n| {
                let mut lists = n.hold();
                lists.told = lists.live();
                lists.told
            })
            .sum()
    }
}

/// Only the calling thread is left, in a `fork(2)` child.
pub(super) fn reinit_after_fork_in_child() {
    for n in &ALL {
        n.busy.store(0, Ordering::Release);
    }
}

/// Take the members of `set` that are alive out, each with a weak handle that
/// `wrap` names the kind of.
fn leave_all<T: YoungKind>(
    set: &mut YoungSet<T>,
    to: &mut Vec<WeakObject>,
    mut wrap: impl FnMut(&T, crate::sync::Weak<T>) -> WeakObject,
) {
    let mut kept = 0;
    for i in 0..set.0.len() {
        let p = set.0[i];
        // SAFETY: a member (see [`YoungSet`]). One that is dying, its thread
        // away in the middle of that, leaves by itself.
        unsafe {
            let slot = (*p).young_slot();
            if (*crate::rc::strong_word(p)).load(Ordering::Acquire) == 0 {
                slot.set(slot.get() & !PLACE | kept as u32);
                set.0[kept] = p;
                kept += 1;
                continue;
            }
            slot.set(NO_SLOT);
            let view = std::mem::ManuallyDrop::new(crate::Rc::from_raw(p));
            to.push(wrap(&*p, crate::Rc::downgrade(&view)));
        }
    }
    set.0.truncate(kept);
}

const _: () = assert!(NURSED > TEMP_BIT / 2);
