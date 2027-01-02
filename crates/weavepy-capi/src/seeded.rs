//! The lists that both the VM and C may write to: what each side held when
//! they last agreed (see "Faithful-list write-through coherence" in
//! [`crate::mirror`]).
//!
//! Every outermost call into C compares them, before and after. An array
//! library keeps a few short lists for as long as the program runs, and
//! looking those up in a table by address, one by one, was half of what
//! `len(array)` cost. So the lists that have been found to agree stand in a
//! row, with all of their words beside them; the table is asked only about a
//! list that doesn't match its words.
//!
//! And most of a row needn't be looked at. The VM's side of a list is watched
//! ([`weavepy_vm::sync::GilCell::watch`]): the first write to it sets a flag,
//! and while the flag is clear no list has changed. C's side can't be, but a
//! list that C has no reference to any more is asleep: only a dictionary
//! that C put it in still holds its struct (the `__all__` that each of
//! Cython's modules makes), so nothing writes in it until the struct
//! goes out again, which wakes it. The lists in a list that sleeps so sleep
//! with it (a module's table of pages of some hundred items): C finds those
//! only through that list, and while it is awake they are compared with it.
//!
//! What C may have written is looked for only where someone will see it, once
//! there are more than a few: every object of a compiled class may have a
//! list, and a module some hundred, all of which C may write in at any time.
//! Those are sent [away](weavepy_vm::sync::GilCell::send_away): the VM asks
//! for the list when it next reads or writes it, and that one is compared
//! then, and [here](Seeded::here) from then on, until C has run again. A few
//! of the others are looked at after each call, so that what C took out of a
//! list goes before long.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

use weavepy_vm::fasthash::FxHashMap;
use weavepy_vm::object::Object;
use weavepy_vm::sync::{say_watched_written, take_watched_written, watched_written};

use crate::layout::PyListObject;
use crate::mirror::{list_part, prefix_of};
use crate::object::{PyObject, PySsizeT};

/// The hash of a list's elements, and how many there are.
pub(crate) type Digest = (u64, usize);

/// What a list was when its two sides last agreed.
pub(crate) struct ListSync {
    /// Digest of the VM's elements last published to `ob_item` (`None` until
    /// the first flush, which forces the initial sync).
    pub(crate) rc_fp: Option<Digest>,
    /// Digest of the raw `ob_item` pointers at the last agreement (seed,
    /// publish, write-through, or adopt). A later read that finds a different
    /// buffer knows that C wrote it directly.
    pub(crate) c_ptrs: Digest,
    /// Where it stands in [`Seeded::settled`] or [`Seeded::loose`].
    place: usize,
    settled: bool,
}

/// The longest list whose words are kept.
pub(crate) const LONGEST: usize = 1 << 20;

/// How many elements' words stand in the row itself.
const FEW: usize = 4;

/// How many items of a longer one are compared at a time to find which differ.
const BLOCK: usize = 64;

/// The words a VM value takes in a list.
const VALUE_WORDS: usize = std::mem::size_of::<Object>() / std::mem::size_of::<u64>();
const _: () = assert!(std::mem::size_of::<Object>().is_multiple_of(std::mem::size_of::<u64>()));

/// The words of one element: C's pointer, and the VM's value.
const EACH: usize = 1 + VALUE_WORDS;

/// How many loose lists are looked at one by one in the middle of a call, and
/// the longest list that is C's alone at once in one.
const MANY: usize = 64;

/// How many lists that are awake are all compared after a call, with up to
/// how many items in all.
const ALL: usize = 32;
const ALL_ITEMS: usize = 512;
/// And for how many calls that C writes in none of them, and that nobody asks
/// for one in between: then they are sent away.
const QUIET: u8 = 8;
/// Of more than that, how many that are here are compared rather than sent
/// away, with up to how many items.
const HERE: usize = 4;
const HERE_ITEMS: usize = 256;
/// How many of those that are away are looked at after a call, and after how
/// many calls that is.
const AT_ONCE: usize = 4;
pub(crate) const EVERY: usize = 8;
/// How many items of lists that are here are compared rather than sent away
/// in the middle of a call.
const IN_CALL: usize = 24;
/// And how many times: nobody has asked for one of them in the meantime.
const LOOKS: u8 = 2;

/// A list whose sides agree with its digests, word for word.
struct Settled {
    p: usize,
    base: usize,
    len: usize,
    /// The pointers in `ob_item`, and then the words of the VM's elements,
    /// for a list of up to [`FEW`]; the others' are in `pointers` and
    /// `values`.
    few: [u64; FEW * EACH],
    pointers: Vec<u64>,
    values: Vec<u64>,
    /// The VM's list was watched when it was last looked at.
    watched: bool,
    /// See [`Seeded::doze`].
    asleep: bool,
    /// The lists in this one that sleep for as long as it does (some may
    /// have left since: see [`Seeded::kin`]), and for one of those, which
    /// list has it, and how many times. Only one level of them.
    kids: Vec<usize>,
    parent: usize,
    times: u32,
}

/// How many lists the VM may have changed without [`watched_written`] saying
/// so, and how many C may have.
static UNWATCHED: AtomicUsize = AtomicUsize::new(0);
static AWAKE: AtomicUsize = AtomicUsize::new(0);
/// How many of the latter aren't away, and whether there is anything to do
/// after a call that doesn't look at those that are.
static NEAR: AtomicUsize = AtomicUsize::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Whether the VM may have changed one of the lists since they were compared.
#[inline]
pub(crate) fn vm_may_have_written() -> bool {
    UNWATCHED.load(Relaxed) != 0 || watched_written()
}

/// Whether C may have.
#[inline]
pub(crate) fn c_may_have_written() -> bool {
    AWAKE.load(Relaxed) != 0
}

/// Whether C may have, in one that Python code could read as it is.
#[inline]
pub(crate) fn c_may_have_written_here() -> bool {
    NEAR.load(Relaxed) != 0
}

/// Whether a call that has returned leaves nothing to look at but lists that
/// are away.
#[inline]
pub(crate) fn all_away() -> bool {
    !BUSY.load(Relaxed)
}

/// How many lists may be awake before those that needn't be are looked for:
/// twice as many as were left the last time. (The second is for the middle of
/// a call, where none falls asleep.)
static ROOM: [AtomicUsize; 2] = [const { AtomicUsize::new(SOME) }; 2];
const SOME: usize = 8;

/// Whether there are more.
#[inline(always)]
pub(crate) fn many_awake(in_call: bool) -> bool {
    AWAKE.load(Relaxed) > ROOM[usize::from(in_call)].load(Relaxed)
}

/// From how many words on they are compared by the C library.
const IN_BULK: usize = 32;

/// Whether the words from `at` are `words`.
///
/// # Safety
/// `at` must be readable for `words.len()` words.
#[inline(always)]
unsafe fn same_words(at: *const u64, words: &[u64]) -> bool {
    if words.len() > IN_BULK {
        // SAFETY: both are as long.
        return unsafe { libc::memcmp(at.cast(), words.as_ptr().cast(), size_of_val(words)) == 0 };
    }
    // (Read one by one, and not as a slice of numbers: what isn't used of a
    // value's words may hold anything, which only makes them differ.)
    let mut differ = 0;
    let mut at = at;
    for w in words {
        differ |= unsafe { std::ptr::read_volatile(at) } ^ w;
        at = unsafe { at.add(1) };
    }
    differ == 0
}

impl Settled {
    /// The VM's list.
    ///
    /// # Safety
    /// The list must be live, with its prefix intact, for as long as this is
    /// used.
    #[inline(always)]
    unsafe fn list<'a>(&self) -> Option<&'a weavepy_vm::sync::RefCell<Vec<Object>>> {
        match unsafe { &(*prefix_of(self.p as *mut PyObject)).obj } {
            Object::List(rc) => Some(rc),
            _ => None,
        }
    }

    /// Whether the VM's list is watched, and wasn't written to since.
    ///
    /// # Safety
    /// The list must be live, with its prefix intact.
    #[inline(always)]
    unsafe fn still_watched(&self) -> bool {
        self.watched
            && matches!(unsafe { &(*prefix_of(self.p as *mut PyObject)).obj },
                Object::List(rc) if rc.is_watched())
    }

    /// Watch the VM's list.
    ///
    /// # Safety
    /// As [`Self::still_watched`]'s.
    unsafe fn watch(&mut self) {
        self.watched = matches!(unsafe { &(*prefix_of(self.p as *mut PyObject)).obj },
            Object::List(rc) if crate::mirror::is_box_of(self.p, rc) && rc.watch());
    }

    /// Whether only dictionaries have its struct, and the list that it
    /// sleeps with.
    ///
    /// # Safety
    /// As [`Self::still_watched`]'s.
    #[inline]
    unsafe fn out_of_reach(&self) -> bool {
        let p = self.p as *mut PyObject;
        let dicts = unsafe { (*list_part(prefix_of(p))).kept_by_dicts };
        let kept = PySsizeT::from(dicts) + self.times as PySsizeT;
        kept != 0 && dicts != u8::MAX && unsafe { (*p).ob_refcnt } == kept
    }

    /// The pointers that the buffer had.
    #[inline(always)]
    fn pointers(&self) -> &[u64] {
        if self.len <= FEW {
            &self.few[..self.len]
        } else {
            &self.pointers
        }
    }

    /// The words of the VM's elements.
    #[inline(always)]
    fn values(&self) -> &[u64] {
        if self.len <= FEW {
            &self.few[self.len..self.len * EACH]
        } else {
            &self.values
        }
    }

    /// Whether C's side is as it was.
    ///
    /// # Safety
    /// The list must be live.
    #[inline(always)]
    unsafe fn buffer_agrees(&self) -> bool {
        let list = unsafe { &*(self.p as *const PyListObject) };
        list.ob_base.ob_size == self.len as PySsizeT
            && list.ob_item as usize == self.base
            && unsafe { self.same_pointers() }
    }

    /// Whether the buffer has the pointers it had: `len` of them.
    ///
    /// # Safety
    /// The buffer must be live, and as long.
    #[inline(always)]
    unsafe fn same_pointers(&self) -> bool {
        let (at, words) = (self.base as *const u64, self.pointers());
        if self.len <= FEW {
            return unsafe { same_words(at, words) };
        }
        // (A module may keep pages of some hundred items for good. These are
        // pointers, every byte of them, so one can compare them in bulk.)
        words == unsafe { std::slice::from_raw_parts(at, self.len) }
    }

    /// Whether the VM's side is as it was.
    ///
    /// # Safety
    /// The list must be live, with its prefix intact.
    #[inline(always)]
    unsafe fn items_agree(&self) -> bool {
        let Object::List(rc) = (unsafe { &(*prefix_of(self.p as *mut PyObject)).obj }) else {
            return false;
        };
        // SAFETY: a read that runs no code.
        let Some(items) = (unsafe { rc.peek_as_it_is() }) else {
            return false;
        };
        items.len() == self.len && unsafe { same_words(items.as_ptr().cast(), self.values()) }
    }
}

/// Whether [`Seeded::got`] notes an item more in a list of `n`.
#[inline]
pub(crate) fn settles(n: usize) -> bool {
    (FEW + 1..LONGEST).contains(&n)
}

/// The table of lists that C and the VM share.
#[derive(Default)]
pub(crate) struct Seeded {
    lists: FxHashMap<usize, ListSync>,
    /// Those that are awake come first, `awake` of them: the others needn't
    /// be looked at after a call. Of those, the ones that are here come
    /// first, `here` of them: the VM's list is away of the rest, or was
    /// compared when it wasn't.
    settled: Vec<Settled>,
    /// The others, whose digests have to be worked out to compare them.
    loose: Vec<usize>,
    /// How many of the settled ones aren't watched, and aren't asleep.
    unwatched: usize,
    awake: usize,
    here: usize,
    /// How many times those that are here were compared in the middle of a
    /// call since one of them came.
    looks: u8,
    /// How many calls in a row C wrote in none of the few that are awake
    /// since one of them came, up to [`QUIET`].
    quiet: u8,
    /// Which of those that are away is the next to be looked at.
    next: usize,
    /// How many items those that are awake have, all told.
    awake_items: usize,
    /// The settled lists that the VM wrote in, which are looked at when it
    /// matters, and whether any of the others may be one too.
    written: Vec<usize>,
    any_written: bool,
    /// Those that were asleep and went out to C again since the last call
    /// into C returned.
    woken: Vec<usize>,
    /// How many times [`Self::of_c_alone`] was asked.
    naps: u32,
    /// How many more times [`Self::doze`] leaves [`Self::adopt`] out, and
    /// how many it does when that finds nothing.
    adopt_in: u32,
    adopt_wait: u32,
}

/// How many items the lists that are awake have, all told, before
/// [`Seeded::adopt`] looks for some that needn't be.
const ADOPT_FROM: usize = 256;

impl Seeded {
    #[inline]
    pub(crate) fn get(&self, p: usize) -> Option<&ListSync> {
        self.lists.get(&p)
    }

    /// Add the list `p`, or replace what is noted of it: whether it's new.
    pub(crate) fn insert(&mut self, p: usize, rc_fp: Option<Digest>, c_ptrs: Digest) -> bool {
        if self.lists.contains_key(&p) {
            self.agree(p, rc_fp, c_ptrs);
            return false;
        }
        self.lists.insert(
            p,
            ListSync {
                rc_fp,
                c_ptrs,
                place: self.loose.len(),
                settled: false,
            },
        );
        self.loose.push(p);
        self.publish();
        true
    }

    /// Have the two questions above answered for the lists as they are.
    fn publish(&self) {
        UNWATCHED.store(self.loose.len() + self.unwatched, Relaxed);
        AWAKE.store(self.loose.len() + self.awake, Relaxed);
        self.publish_here();
    }

    #[inline]
    fn publish_here(&self) {
        let near = self.loose.len() + self.here;
        NEAR.store(near, Relaxed);
        let busy = near != 0 || !self.woken.is_empty() || (self.quiet < QUIET && self.few_awake());
        BUSY.store(busy, Relaxed);
    }

    /// Whether the lists that are awake are few enough for all of them to be
    /// compared after a call.
    #[inline]
    fn few_awake(&self) -> bool {
        self.awake <= ALL && self.awake_items <= ALL_ITEMS
    }

    /// Forget the list `p`: whether it was here.
    pub(crate) fn remove(&mut self, p: usize) -> bool {
        let Some(gone) = self.lists.remove(&p) else {
            return false;
        };
        self.leave(gone.place, gone.settled);
        true
    }

    /// The digests of both sides of the list `p`, which have just been made
    /// to agree.
    pub(crate) fn agree(&mut self, p: usize, vm: Option<Digest>, c: Digest) {
        if let Some(st) = self.changing(p) {
            st.rc_fp = vm;
            st.c_ptrs = c;
        }
    }

    /// What is noted of the list `p`, to change: its words no longer hold.
    #[inline]
    pub(crate) fn changing(&mut self, p: usize) -> Option<&mut ListSync> {
        let st = self.lists.get(&p)?;
        if st.settled {
            let place = st.place;
            self.leave(place, true);
            let st = self.lists.get_mut(&p)?;
            st.settled = false;
            st.place = self.loose.len();
            self.loose.push(p);
            self.publish();
        }
        self.lists.get_mut(&p)
    }

    /// Take the list at `place` out of its row; the last one takes its place.
    fn leave(&mut self, place: usize, settled: bool) {
        let mut place = place;
        let (mut orphans, mut left) = (Vec::new(), 0);
        let moved = if settled {
            // (Whoever has it leave has asked for its value, or is to. SAFETY:
            // a list is forgotten before its struct goes.)
            let s = &self.settled[place];
            if s.watched {
                if let Some(rc) = unsafe { s.list() } {
                    rc.end_away();
                }
            }
            place = self.not_here(place);
            if !self.settled[place].asleep {
                self.awake_items -= self.settled[place].len;
                self.awake -= 1;
                self.trade(place, self.awake);
                place = self.awake;
            }
            let mut gone = self.settled.swap_remove(place);
            self.unwatched -= usize::from(!gone.watched);
            if gone.asleep {
                // SAFETY: a list is forgotten before its struct goes.
                unsafe { (*list_part(prefix_of(gone.p as *mut PyObject))).asleep = false };
            }
            orphans = std::mem::take(&mut gone.kids);
            left = gone.p;
            self.settled.get(place).map(|s| s.p)
        } else {
            self.loose.swap_remove(place);
            self.loose.get(place).copied()
        };
        if let Some(st) = moved.and_then(|p| self.lists.get_mut(&p)) {
            st.place = place;
        }
        if !orphans.is_empty() {
            self.let_go(left, orphans);
        }
        self.publish();
    }

    /// The settled list `p`, if it is one and the VM may have written in it.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    #[inline]
    unsafe fn if_written(&self, p: usize) -> Option<&Settled> {
        let st = self.lists.get(&p).filter(|st| st.settled)?;
        let s = &self.settled[st.place];
        (!unsafe { s.still_watched() }).then_some(s)
    }

    /// The VM wrote in the lists `some` (0: another object), or may have in
    /// any (see [`crate::kept::hear`]).
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn tell(&mut self, some: Option<&[usize]>) {
        let Some(some) = some else {
            self.any_written = true;
            return;
        };
        for &p in some.iter().filter(|&&p| p != 0) {
            if !self.written.contains(&p) && unsafe { self.if_written(p) }.is_some() {
                self.written.push(p);
            }
        }
    }

    /// Whether the VM wrote in none of the lists, as far as it told.
    #[inline]
    pub(crate) fn nothing_written(&self) -> bool {
        !self.any_written && self.unwatched == 0 && self.written.is_empty() && self.loose.is_empty()
    }

    /// Look for those that weren't told of, if there may be some.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    #[inline]
    unsafe fn find_written(&mut self) {
        if self.any_written || self.unwatched != 0 {
            self.any_written = false;
            let written = self
                .settled
                .iter()
                .filter(|s| !unsafe { s.still_watched() });
            self.written.clear();
            self.written.extend(written.map(|s| s.p));
        }
    }

    /// The place of the list `kid`, if it still sleeps with the list `p`.
    #[inline]
    fn kin(&self, p: usize, kid: usize) -> Option<usize> {
        let st = self.lists.get(&kid).filter(|st| st.settled)?;
        let s = &self.settled[st.place];
        (s.asleep && s.parent == p).then_some(st.place)
    }

    /// The lists `kids` of the list `p` stand for themselves from here on.
    fn let_go(&mut self, p: usize, kids: Vec<usize>) {
        for kid in kids {
            if let Some(place) = self.kin(p, kid) {
                let s = &mut self.settled[place];
                (s.parent, s.times) = (0, 0);
                // SAFETY: a list is forgotten before its struct goes.
                unsafe { self.wake(kid as *mut PyObject) };
            }
        }
    }

    /// Have the settled list at `place`, which is awake, be here: where it
    /// stands from now on.
    fn be_here(&mut self, place: usize) -> usize {
        (self.looks, self.quiet) = (0, 0);
        if place < self.here {
            return place;
        }
        self.trade(place, self.here);
        self.here += 1;
        self.publish_here();
        self.here - 1
    }

    /// Have it not be: where it stands from now on.
    fn not_here(&mut self, place: usize) -> usize {
        if place >= self.here {
            return place;
        }
        self.here -= 1;
        self.trade(place, self.here);
        self.publish_here();
        self.here
    }

    /// Have two settled lists change places.
    fn trade(&mut self, a: usize, b: usize) {
        if a == b {
            return;
        }
        self.settled.swap(a, b);
        for place in [a, b] {
            if let Some(st) = self.lists.get_mut(&self.settled[place].p) {
                st.place = place;
            }
        }
    }

    /// Put the settled list at `place` to sleep if it may.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    unsafe fn may_sleep(&mut self, place: usize) {
        let s = &self.settled[place];
        let (p, parent) = (s.p, s.parent);
        if s.asleep || !unsafe { s.out_of_reach() } {
            return;
        }
        if parent != 0 {
            let up = self.lists.get(&parent).filter(|st| st.settled);
            if !up.is_some_and(|st| self.settled[st.place].asleep) {
                return;
            }
        }
        // (C may have taken one of those in it, and kept it.)
        if !s.kids.is_empty() {
            let mut kids = std::mem::take(&mut self.settled[place].kids);
            let mut taken = Vec::new();
            kids.retain(|&kid| {
                let Some(at) = self.kin(p, kid) else {
                    return false;
                };
                let stays = unsafe { self.settled[at].out_of_reach() };
                if !stays {
                    taken.push(kid);
                }
                stays
            });
            self.settled[place].kids = kids;
            // (Waking them moves no list that is awake.)
            self.let_go(p, taken);
        }
        let place = self.not_here(place);
        let s = &mut self.settled[place];
        s.asleep = true;
        self.awake_items -= s.len;
        unsafe { (*list_part(prefix_of(p as *mut PyObject))).asleep = true };
        self.awake -= 1;
        self.trade(place, self.awake);
    }

    /// Have the lists that only a sleeping list has sleep with it. One that
    /// was found so waits for [`Self::doze`] to look at it again.
    ///
    /// # Safety
    /// As [`Self::doze`]'s.
    #[inline(never)]
    unsafe fn adopt(&mut self) {
        if self.adopt_in != 0 {
            self.adopt_in -= 1;
            return;
        }
        if self.awake_items < ADOPT_FROM {
            return;
        }
        // Which list has each, and how often (0: more than one does).
        let mut found: FxHashMap<usize, (usize, u32)> = FxHashMap::default();
        let none = crate::singletons::none_ptr() as usize as u64;
        for s in self.settled[self.awake..].iter().filter(|s| s.parent == 0) {
            for &w in s.pointers().iter().filter(|&&w| w != none) {
                let kid = w as usize;
                let Some(st) = self.lists.get(&kid).filter(|st| st.settled) else {
                    continue;
                };
                let k = &self.settled[st.place];
                if k.asleep || k.parent != 0 || !k.kids.is_empty() {
                    continue;
                }
                let had = found.entry(kid).or_insert((s.p, 0));
                if had.0 == s.p {
                    had.1 += 1;
                } else {
                    *had = (0, 0);
                }
            }
        }
        let mut some = false;
        for (kid, (parent, times)) in found {
            if times == 0 {
                continue;
            }
            let place = self.lists[&kid].place;
            let s = &mut self.settled[place];
            (s.parent, s.times) = (parent, times);
            if unsafe { s.out_of_reach() } {
                some = true;
                let up = self.lists[&parent].place;
                self.settled[up].kids.push(kid);
                unsafe { self.may_sleep(place) };
            } else {
                (s.parent, s.times) = (0, 0);
            }
        }
        self.adopt_wait = if some {
            0
        } else {
            (self.adopt_wait * 2 + 1).min(1023)
        };
        self.adopt_in = self.adopt_wait;
    }

    /// Keep both sides of the list `p`, `items` and its buffer, which agree
    /// with the digests.
    ///
    /// # Safety
    /// `p` must satisfy [`crate::mirror::is_faithful_list`].
    pub(crate) unsafe fn settle(&mut self, p: *mut PyObject, items: &[Object]) {
        let len = items.len();
        let list = unsafe { &*(p as *const PyListObject) };
        let base = list.ob_item;
        let Some(st) = self.lists.get(&(p as usize)) else {
            return;
        };
        if len > LONGEST
            || len > 0 && base.is_null()
            || st.c_ptrs.1 != len
            || list.ob_base.ob_size != len as PySsizeT
            // (An instance of a subclass has its list elsewhere.)
            || !matches!(unsafe { &(*prefix_of(p)).obj }, Object::List(_))
        {
            return;
        }
        let vm = items.as_ptr().cast::<u64>();
        let pointers = (0..len).map(|i| unsafe { *base.add(i) } as usize as u64);
        let values = (0..len * VALUE_WORDS).map(|i| unsafe { std::ptr::read_volatile(vm.add(i)) });
        let mut few = [0; FEW * EACH];
        let (pointers, values) = if len <= FEW {
            for (to, w) in few.iter_mut().zip(pointers.chain(values)) {
                *to = w;
            }
            (Vec::new(), Vec::new())
        } else {
            (pointers.collect(), values.collect())
        };
        let mut kept = Settled {
            p: p as usize,
            base: base as usize,
            len,
            few,
            pointers,
            values,
            watched: false,
            asleep: false,
            kids: Vec::new(),
            parent: 0,
            times: 0,
        };
        unsafe { kept.watch() };
        let (place, settled) = (st.place, st.settled);
        if settled {
            let had = &mut self.settled[place];
            kept.asleep = had.asleep;
            if !had.asleep {
                self.awake_items += len;
                self.awake_items -= had.len;
            }
            (kept.parent, kept.times) = (had.parent, had.times);
            self.unwatched += usize::from(!kept.watched);
            self.unwatched -= usize::from(!had.watched);
            let had = std::mem::replace(had, kept);
            if !had.asleep {
                self.be_here(place);
            }
            self.let_go(had.p, had.kids);
            self.publish();
            return;
        }
        self.leave(place, false);
        if let Some(st) = self.lists.get_mut(&(p as usize)) {
            self.unwatched += usize::from(!kept.watched);
            st.settled = true;
            st.place = self.settled.len();
            self.settled.push(kept);
            self.trade(self.settled.len() - 1, self.awake);
            self.awake += 1;
            self.awake_items += len;
            self.be_here(self.awake - 1);
        }
        self.publish();
    }

    /// The list `p` had `had` items, both sides of which agreed, and has got
    /// the rest of `items` on both, whose digests are `vm` and `c`: whether
    /// that is noted, and the VM's list watched. (It wasn't written to
    /// otherwise.)
    ///
    /// # Safety
    /// As [`Self::settle`]'s.
    pub(crate) unsafe fn appended(
        &mut self,
        p: *mut PyObject,
        had: usize,
        items: &[Object],
        vm: Digest,
        c: Digest,
    ) -> bool {
        let Some(st) = self.lists.get_mut(&(p as usize)).filter(|st| st.settled) else {
            return false;
        };
        let s = &mut self.settled[st.place];
        let base = unsafe { (*(p as *const PyListObject)).ob_item };
        if had <= FEW || s.len != had || s.base != base as usize || items.len() > LONGEST {
            return false;
        }
        (st.rc_fp, st.c_ptrs) = (Some(vm), c);
        let first = items[had..].as_ptr().cast::<u64>();
        let words = (items.len() - had) * VALUE_WORDS;
        s.pointers
            .extend((had..items.len()).map(|i| unsafe { *base.add(i) } as usize as u64));
        s.values
            .extend((0..words).map(|i| unsafe { std::ptr::read_volatile(first.add(i)) }));
        if !s.asleep {
            self.awake_items += items.len() - had;
        }
        s.len = items.len();
        self.unwatched -= usize::from(!s.watched);
        unsafe { s.watch() };
        self.unwatched += usize::from(!s.watched);
        self.publish();
        true
    }

    /// [`Self::appended`] of one item, the last of `items`, which adds `vm`
    /// and `c` to the digests, for a list whose buffer may have moved.
    ///
    /// # Safety
    /// As [`Self::settle`]'s.
    pub(crate) unsafe fn got(
        &mut self,
        p: *mut PyObject,
        items: &[Object],
        vm: u64,
        c: u64,
    ) -> bool {
        let Some(st) = self.lists.get(&(p as usize)).filter(|st| st.settled) else {
            return false;
        };
        let (had, place) = (items.len() - 1, st.place);
        let (Some(was), (h, long)) = (st.rc_fp, st.c_ptrs) else {
            return false;
        };
        if was.1 != had || long != had || self.settled[place].len != had {
            return false;
        }
        let base = unsafe { (*(p as *const PyListObject)).ob_item };
        self.settled[place].base = base as usize;
        let now = |h: u64, adds: u64| (h.wrapping_add(adds), had + 1);
        unsafe { self.appended(p, had, items, now(was.0, vm), now(h, c)) }
    }

    /// Whether the list `p` is settled, and the VM hasn't written in it since.
    ///
    /// # Safety
    /// As [`Self::settle`]'s.
    pub(crate) unsafe fn unwritten(&self, p: *mut PyObject) -> bool {
        let st = self.lists.get(&(p as usize)).filter(|st| st.settled);
        st.is_some_and(|st| unsafe { self.settled[st.place].still_watched() })
    }

    /// The items `range` of the list `p`, both sides of which agreed, became
    /// others on both sides: `new` and `values`. That adds `sums` to the
    /// digests, the VM's and C's. Whether it's noted, and the VM's list
    /// watched. (It wasn't written to otherwise.)
    ///
    /// # Safety
    /// As [`Self::settle`]'s.
    pub(crate) unsafe fn spliced(
        &mut self,
        p: *mut PyObject,
        range: (usize, usize),
        new: &[*mut PyObject],
        values: &[Object],
        sums: (u64, u64),
    ) -> bool {
        let Some(st) = self.lists.get_mut(&(p as usize)).filter(|st| st.settled) else {
            return false;
        };
        let s = &mut self.settled[st.place];
        let base = unsafe { (*(p as *const PyListObject)).ob_item };
        let ((lo, hi), had) = (range, s.len);
        let now = had - (hi - lo) + new.len();
        let long = FEW + 1..=LONGEST;
        let Some(vm) = st.rc_fp else { return false };
        if !long.contains(&had) || !long.contains(&now) || !s.kids.is_empty() || vm.1 != had {
            return false;
        }
        st.rc_fp = Some((vm.0.wrapping_add(sums.0), now));
        st.c_ptrs = (st.c_ptrs.0.wrapping_add(sums.1), now);
        s.pointers
            .splice(lo..hi, new.iter().map(|&q| q as usize as u64));
        let words = values.as_ptr().cast::<u64>();
        let words = (0..values.len() * VALUE_WORDS)
            .map(|i| unsafe { std::ptr::read_volatile(words.add(i)) });
        s.values.splice(lo * VALUE_WORDS..hi * VALUE_WORDS, words);
        (s.base, s.len) = (base as usize, now);
        if !s.asleep {
            self.awake_items = self.awake_items + now - had;
        }
        self.unwatched -= usize::from(!s.watched);
        unsafe { s.watch() };
        self.unwatched += usize::from(!s.watched);
        self.publish();
        true
    }

    /// Where the VM's `items` of the list `p` aren't what they were, up to
    /// where the shorter of the two ends, and how many there were. `None` if
    /// it isn't settled, or best compared as a whole.
    ///
    /// # Safety
    /// As [`Self::settle`]'s.
    pub(crate) unsafe fn differences(
        &self,
        p: *mut PyObject,
        items: &[Object],
    ) -> Option<(usize, Vec<usize>)> {
        let st = self.lists.get(&(p as usize)).filter(|st| st.settled)?;
        let s = &self.settled[st.place];
        let list = unsafe { &*(p as *const PyListObject) };
        let long = FEW + 1..=LONGEST;
        if !long.contains(&s.len)
            || !long.contains(&items.len())
            || !s.kids.is_empty()
            || st.rc_fp.is_none()
            || list.ob_base.ob_size != s.len as PySsizeT
            || list.ob_item as usize != s.base
        {
            return None;
        }
        let both = s.len.min(items.len());
        let now = items.as_ptr().cast::<u64>();
        let mut at = Vec::new();
        // (Most of it is as it was: a block at a time.)
        for from in (0..both).step_by(BLOCK) {
            let to = (from + BLOCK).min(both);
            let same = |a: usize, b: usize| unsafe {
                same_words(
                    now.add(a * VALUE_WORDS),
                    &s.values[a * VALUE_WORDS..b * VALUE_WORDS],
                )
            };
            if !same(from, to) {
                at.extend((from..to).filter(|&i| !same(i, i + 1)));
            }
        }
        Some((s.len, at))
    }

    /// The items `changed` of the list `p`, which is `n` long now, were stored
    /// on both sides, where that adds `c` to the digest of C's: what the two
    /// digests are, if the list is still settled.
    ///
    /// # Safety
    /// As [`Self::settle`]'s.
    pub(crate) unsafe fn patched(
        &mut self,
        p: *mut PyObject,
        n: usize,
        changed: &[(usize, Object)],
        c: u64,
    ) -> Option<(Digest, Digest)> {
        use crate::mirror::{digest_term, fingerprint};
        let st = self.lists.get_mut(&(p as usize)).filter(|st| st.settled)?;
        let s = &mut self.settled[st.place];
        let base = unsafe { (*(p as *const PyListObject)).ob_item };
        let had = s.len;
        let was = |values: &[u64], i: usize| {
            // SAFETY: the words of a value that was there. (It may be gone:
            // nothing that they point to is read.)
            let v = unsafe { &*values.as_ptr().add(i * VALUE_WORDS).cast::<Object>() };
            digest_term(i, fingerprint(v))
        };
        let mut vm = st.rc_fp?.0;
        for i in n..had {
            vm = vm.wrapping_sub(was(&s.values, i));
        }
        s.values.resize(n * VALUE_WORDS, 0);
        s.pointers.resize(n, 0);
        for (i, v) in changed {
            if *i < had {
                vm = vm.wrapping_sub(was(&s.values, *i));
            }
            vm = vm.wrapping_add(digest_term(*i, fingerprint(v)));
            let words = std::ptr::from_ref(v).cast::<u64>();
            for w in 0..VALUE_WORDS {
                s.values[i * VALUE_WORDS + w] = unsafe { std::ptr::read_volatile(words.add(w)) };
            }
            s.pointers[*i] = unsafe { *base.add(*i) } as usize as u64;
        }
        s.base = base as usize;
        s.len = n;
        st.rc_fp = Some((vm, n));
        st.c_ptrs = (st.c_ptrs.0.wrapping_add(c), n);
        if !s.asleep {
            self.awake_items = self.awake_items + n - had;
        }
        let agreed = (st.c_ptrs, (vm, n));
        self.unwatched -= usize::from(!s.watched);
        unsafe { s.watch() };
        self.unwatched += usize::from(!s.watched);
        self.publish();
        Some(agreed)
    }

    /// Whether the VM's side of every list is known to be as it was: what C
    /// may have written was looked at when it returned. The flag that a write
    /// sets is clear if so.
    ///
    /// # Safety
    /// Every list must be live, with its prefix intact, and
    /// [`crate::kept::hear`] just called.
    pub(crate) unsafe fn items_agree(&mut self) -> bool {
        let written = take_watched_written();
        let agree = self.loose.is_empty() && unsafe { self.changed() }.is_empty();
        if !agree && written {
            say_watched_written();
        }
        agree
    }

    /// The settled lists that the VM has changed. (One that it only wrote in
    /// is watched again.)
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn changed(&mut self) -> Vec<usize> {
        unsafe { self.find_written() };
        if self.written.is_empty() {
            return Vec::new();
        }
        let mut written = std::mem::take(&mut self.written);
        written.retain(|p| {
            let Some(st) = self.lists.get(p).filter(|st| st.settled) else {
                return false;
            };
            let s = &mut self.settled[st.place];
            if unsafe { s.still_watched() } {
                return false;
            }
            if !unsafe { s.items_agree() } {
                return true;
            }
            let had = s.watched;
            unsafe { s.watch() };
            self.unwatched += usize::from(!s.watched);
            self.unwatched -= usize::from(!had);
            false
        });
        self.publish();
        let changed = written.clone();
        self.written = written;
        changed
    }

    /// Let the lists that C has no reference to be: until its struct goes out
    /// again, nothing of C's can write in one. (Only at the return of the
    /// outermost call into C, with every list looked at.)
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn doze(&mut self) {
        for place in (0..self.awake).rev() {
            unsafe { self.may_sleep(place) };
        }
        unsafe { self.adopt() };
        self.publish();
    }

    /// Those that are awake after all of them were looked at stay so.
    pub(crate) fn looked_at_all(&self, in_call: bool) {
        let room = (2 * AWAKE.load(Relaxed)).max(SOME);
        ROOM[usize::from(in_call)].store(room, Relaxed);
    }

    /// The lists whose sides agree and to which nothing but their structs
    /// refers on the VM's side. One that came back from that is left for
    /// twice as long each time, but in the middle of a call (`in_call`), where
    /// all of them are looked at at every change of sides, a long one only.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn of_c_alone(&mut self, in_call: bool) -> Vec<usize> {
        self.naps = self.naps.wrapping_add(1);
        let naps = self.naps;
        let alone = |p: usize| {
            let p = p as *mut PyObject;
            let pre = unsafe { &*prefix_of(p) };
            (unsafe { (*list_part(pre)).kept_by_dicts }) == 0
                && unsafe { (*p).ob_refcnt } > 0
                && (naps.trailing_zeros() >= u32::from(unsafe { (*list_part(pre)).sheds }.min(6))
                    || in_call && unsafe { crate::mirror::list_len(p) } <= MANY)
                && matches!(&pre.obj, Object::List(rc)
                    if weavepy_vm::sync::Rc::strong_count(rc) == 1)
        };
        let settled = self.settled[..self.awake].iter().filter(|s| {
            alone(s.p) && unsafe { s.buffer_agrees() && (s.still_watched() || s.items_agree()) }
        });
        let loose = self.loose.iter().copied().filter(|&p| {
            let Some(st) = self.lists.get(&p).filter(|_| alone(p)) else {
                return false;
            };
            let p = p as *mut PyObject;
            let Object::List(rc) = (unsafe { &(*prefix_of(p)).obj }) else {
                return false;
            };
            let Ok(items) = rc.try_borrow() else {
                return false;
            };
            st.rc_fp == Some(crate::mirror::digest_objects(items.iter()))
                && st.c_ptrs == unsafe { crate::mirror::list_ptr_snapshot(p) }
        });
        settled.map(|s| s.p).chain(loose).collect()
    }

    /// The struct `p` of a list goes out to C.
    ///
    /// # Safety
    /// `p` must be live, with its prefix intact.
    pub(crate) unsafe fn wake(&mut self, p: *mut PyObject) {
        unsafe { (*list_part(prefix_of(p))).asleep = false };
        let Some(st) = self.lists.get(&(p as usize)).filter(|st| st.settled) else {
            return;
        };
        let place = st.place;
        let s = &mut self.settled[place];
        if s.asleep {
            s.asleep = false;
            self.awake_items += s.len;
            // (Out by itself, not with the list that has it.)
            (s.parent, s.times) = (0, 0);
            self.trade(place, self.awake);
            self.awake += 1;
            self.be_here(self.awake - 1);
            self.woken.push(p as usize);
            self.publish();
        }
    }

    /// [`Self::doze`] for the lists that were woken since: most went out for
    /// one call, which has returned.
    ///
    /// # Safety
    /// As [`Self::doze`]'s.
    pub(crate) unsafe fn back_to_sleep(&mut self) {
        if self.woken.is_empty() {
            return;
        }
        let mut woken = std::mem::take(&mut self.woken);
        for p in woken.drain(..) {
            let Some(st) = self.lists.get(&p).filter(|st| st.settled) else {
                continue;
            };
            // (One that C has kept is left for `doze`.)
            let place = st.place;
            unsafe { self.may_sleep(place) };
        }
        self.woken = woken;
        self.publish();
    }

    /// Whether the VM's side of the list `p` is known to be as it was when
    /// the two last agreed: what C finds in the buffer is the list, or
    /// what C itself wrote.
    ///
    /// # Safety
    /// `p` must be live, with its prefix intact.
    pub(crate) unsafe fn vm_is_as_it_was(&self, p: *mut PyObject) -> bool {
        self.lists
            .get(&(p as usize))
            .is_some_and(|st| st.settled && unsafe { self.settled[st.place].still_watched() })
    }

    /// Whether a write to the VM's list of `p` is only known here by its
    /// being watched no more.
    pub(crate) fn goes_by_watch(&self, p: usize) -> bool {
        self.lists
            .get(&p)
            .is_some_and(|st| st.settled && self.settled[st.place].watched)
    }

    /// The lists whose digests have to be worked out.
    pub(crate) fn loose(&self) -> Vec<usize> {
        self.loose.clone()
    }

    /// The settled list `p` is asked for, or about to be read or written on
    /// either side: whether C's side is as it was. `None` if it isn't settled.
    ///
    /// # Safety
    /// `p` must be live, with its prefix intact.
    #[inline]
    pub(crate) unsafe fn asked_for(&mut self, p: *mut PyObject) -> Option<bool> {
        let st = self.lists.get(&(p as usize)).filter(|st| st.settled)?;
        let place = st.place;
        let s = &self.settled[place];
        let away = unsafe { s.list() }.is_some_and(|rc| rc.end_away());
        let agrees = unsafe { s.buffer_agrees() };
        if away {
            if !s.asleep {
                self.be_here(place);
            } else if self.parent_awake(s) {
                // (It stands for itself from here on.)
                unsafe { self.wake(p) };
            }
        }
        Some(agrees)
    }

    /// Have the lists that are here be away, if they can be.
    ///
    /// # Safety
    /// Every list must be live, with its prefix intact.
    #[inline(never)]
    unsafe fn send_away(&mut self) {
        let mut stay = 0;
        for place in 0..self.here {
            let s = &self.settled[place];
            let sent = |s: &Settled| unsafe { s.list() }.is_some_and(|rc| rc.send_away());
            let all = sent(s)
                && s.kids
                    .iter()
                    .all(|&kid| self.kin(s.p, kid).is_none_or(|at| sent(&self.settled[at])));
            if !all {
                self.trade(place, stay);
                stay += 1;
            }
        }
        self.here = stay;
        self.publish_here();
    }

    /// Add those of the lists in `places` that C has written in to `out`, and
    /// of the lists that sleep with them.
    ///
    /// # Safety
    /// As [`Self::send_away`]'s.
    #[inline]
    unsafe fn find_differing(&self, places: std::ops::Range<usize>, out: &mut Vec<usize>) {
        for s in &self.settled[places] {
            if !unsafe { s.buffer_agrees() } {
                out.push(s.p);
            }
            for &kid in &s.kids {
                if let Some(at) = self.kin(s.p, kid) {
                    if !unsafe { self.settled[at].buffer_agrees() } {
                        out.push(kid);
                    }
                }
            }
        }
    }

    /// Whether the lists that are here are few enough to be compared: up to
    /// `most`, with up to `items` items.
    #[inline]
    fn few_here(&self, most: usize, items: usize) -> bool {
        self.here <= most && {
            let here = &self.settled[..self.here];
            here.iter()
                .map(|s| s.len + s.kids.len() * FEW)
                .sum::<usize>()
                <= items
        }
    }

    /// Python code goes on in the middle of a call into C: the lists that C
    /// has written in, or may have; and those of the others that are longer
    /// than they were. (The rest is away.)
    ///
    /// # Safety
    /// As [`Self::send_away`]'s.
    #[inline]
    pub(crate) unsafe fn written_so_far(&mut self) -> (Vec<usize>, Vec<usize>) {
        let (mut out, mut longer) = (Vec::new(), Vec::new());
        if self.here != 0 {
            self.looks += 1;
            if self.looks > LOOKS || !self.few_here(ALL, IN_CALL) {
                self.looks = 0;
                unsafe { self.send_away() };
            }
            unsafe { self.find_differing(0..self.here, &mut out) };
        }
        for &p in self.loose.iter().take(MANY) {
            let list = p as *mut PyObject;
            let items = unsafe { crate::mirror::list_len(list) };
            if unsafe { crate::kept::worth_a_look(list, items) } {
                out.push(p);
            } else if self.lists.get(&p).is_some_and(|st| items > st.c_ptrs.1) {
                longer.push(p);
            }
        }
        (out, longer)
    }

    /// The outermost call into C has returned: the lists that it has written
    /// in, or may have, but for those that are away. With `sweep`, a few of
    /// those too.
    ///
    /// # Safety
    /// As [`Self::send_away`]'s.
    #[inline]
    pub(crate) unsafe fn written_in_call(&mut self, sweep: bool) -> Vec<usize> {
        let mut out = self.loose.clone();
        if self.quiet < QUIET && self.few_awake() {
            unsafe { self.find_differing(0..self.awake, &mut out) };
            self.quiet = if out.is_empty() { self.quiet + 1 } else { 0 };
            if self.quiet == QUIET {
                // (Those that can't be stay here, and are compared on.)
                unsafe { self.send_away() };
            }
            return out;
        }
        if !self.few_here(HERE, HERE_ITEMS) {
            unsafe { self.send_away() };
        }
        unsafe { self.find_differing(0..self.here, &mut out) };
        let n = if sweep { AT_ONCE } else { 0 }.min(self.awake - self.here);
        for _ in 0..n {
            self.next = if (self.here..self.awake).contains(&self.next) {
                self.next
            } else {
                self.here
            };
            unsafe { self.find_differing(self.next..self.next + 1, &mut out) };
            self.next += 1;
        }
        out
    }

    /// Add the lists that aren't away to `out`.
    pub(crate) fn all_here(&self, out: &mut Vec<usize>) {
        out.extend_from_slice(&self.loose);
        out.extend(self.settled[..self.here].iter().map(|s| s.p));
    }

    /// All the lists that C has written in, or may have.
    ///
    /// # Safety
    /// As [`Self::send_away`]'s.
    pub(crate) unsafe fn all_written(&self) -> Vec<usize> {
        let mut out = self.loose.clone();
        unsafe { self.find_differing(0..self.settled.len(), &mut out) };
        out
    }

    /// How many lists are awake.
    pub(crate) fn awake(&self) -> usize {
        self.awake
    }

    /// What there is, for `WEAVEPY_TRACE_LISTSYNC`.
    ///
    /// # Safety
    /// Every list must be live, with its prefix intact.
    #[cold]
    pub(crate) unsafe fn show(&self) {
        eprintln!(
            "[LISTSYNC] {} settled, {} awake, {} here, {} unwatched, {} loose",
            self.settled.len(),
            self.awake,
            self.here,
            self.unwatched,
            self.loose.len()
        );
        for s in &self.settled[..self.awake] {
            let p = s.p as *mut PyObject;
            let pre = unsafe { &*prefix_of(p) };
            eprintln!(
                "[LISTSYNC]   0x{:x}: {} items, {} references, {} of dictionaries, {} of the VM's, {} times shed: {:.60}",
                s.p,
                s.len,
                unsafe { (*p).ob_refcnt },
                unsafe { (*list_part(pre)).kept_by_dicts },
                match &pre.obj {
                    Object::List(rc) => weavepy_vm::sync::Rc::strong_count(rc),
                    _ => 0,
                },
                unsafe { (*list_part(pre)).sheds },
                pre.obj.repr()
            );
        }
    }

    /// Whether the list that has `s` is awake.
    fn parent_awake(&self, s: &Settled) -> bool {
        s.parent != 0
            && self
                .lists
                .get(&s.parent)
                .is_some_and(|st| !st.settled || !self.settled[st.place].asleep)
    }

    /// The lists that [`Self::items_agree`] can't answer for.
    ///
    /// # Safety
    /// As its.
    pub(crate) unsafe fn lists_to_compare(&mut self) -> Vec<usize> {
        let mut some = self.loose.clone();
        some.extend(unsafe { self.changed() });
        some
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every list stands where its entry says.
    fn check(t: &Seeded) {
        assert_eq!(t.lists.len(), t.settled.len() + t.loose.len());
        for (p, st) in &t.lists {
            if st.settled {
                assert_eq!(t.settled[st.place].p, *p);
                assert_eq!(t.settled[st.place].asleep, st.place >= t.awake);
                assert!(t.here <= t.awake);
            } else {
                assert_eq!(t.loose[st.place], *p);
            }
        }
    }

    #[test]
    fn each_list_stands_where_its_entry_says() {
        let mut t = Seeded::default();
        for p in 1..=9 {
            assert!(t.insert(p, None, (0, 0)));
        }
        assert!(!t.insert(4, Some((1, 0)), (2, 0)));
        assert_eq!(t.get(4).map(|s| s.c_ptrs), Some((2, 0)));
        for p in [2, 5, 6, 9] {
            let place = t.lists[&p].place;
            t.leave(place, false);
            let st = t.lists.get_mut(&p).unwrap();
            (st.settled, st.place) = (true, t.settled.len());
            t.unwatched += 1;
            t.settled.push(Settled {
                p,
                base: 0,
                len: 0,
                few: [0; FEW * EACH],
                pointers: Vec::new(),
                values: Vec::new(),
                watched: false,
                asleep: false,
                kids: Vec::new(),
                parent: 0,
                times: 0,
            });
            t.trade(t.settled.len() - 1, t.awake);
            t.awake += 1;
            check(&t);
            if p != 5 {
                let at = t.be_here(t.awake - 1);
                assert_eq!((t.settled[at].p, at), (p, t.here - 1));
                check(&t);
            }
        }
        assert_eq!(t.here, 3);
        t.agree(5, None, (7, 1));
        check(&t);
        for p in [2, 1, 9, 9, 5, 3] {
            t.remove(p);
            check(&t);
        }
        assert!(t.get(5).is_none() && t.get(6).is_some());
        assert_eq!((t.settled.len(), t.loose.len()), (1, 3));
        assert_eq!((t.unwatched, t.awake, t.here), (1, 1, 1));
    }
}
