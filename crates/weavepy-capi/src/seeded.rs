//! The lists that both the VM and C may write to: what each side held when
//! they last agreed (see "Faithful-list write-through coherence" in
//! [`crate::mirror`]).
//!
//! Every outermost call into C compares all of them, before and after. An
//! array library keeps a few short lists for as long as the program runs, and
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

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use weavepy_vm::fasthash::FxHashMap;
use weavepy_vm::object::Object;
use weavepy_vm::sync::{
    note_watched_written, take_watched_written, take_watched_written_since, watched_written,
};

use crate::layout::PyListObject;
use crate::mirror::prefix_of;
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
const LONGEST: usize = 1 << 16;

/// How many elements' words stand in the row itself.
const FEW: usize = 4;

/// The words a VM value takes in a list.
const VALUE_WORDS: usize = std::mem::size_of::<Object>() / std::mem::size_of::<u64>();
const _: () = assert!(std::mem::size_of::<Object>().is_multiple_of(std::mem::size_of::<u64>()));

/// The words of one element: C's pointer, and the VM's value.
const EACH: usize = 1 + VALUE_WORDS;

/// How many awake lists are looked at one by one in the middle of a call.
const MANY: usize = 64;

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

/// Whether the words from `at` are `words`.
///
/// # Safety
/// `at` must be readable for `words.len()` words.
#[inline(always)]
unsafe fn same_words(at: *const u64, words: &[u64]) -> bool {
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
            Object::List(rc) if rc.watch());
    }

    /// Whether only dictionaries have its struct, and the list that it
    /// sleeps with.
    ///
    /// # Safety
    /// As [`Self::still_watched`]'s.
    #[inline]
    unsafe fn out_of_reach(&self) -> bool {
        let p = self.p as *mut PyObject;
        let dicts = unsafe { (*prefix_of(p)).kept_by_dicts };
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

    /// Whether the VM's list is as long as it was, as far as one can tell.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    #[inline(always)]
    unsafe fn length_agrees(&self) -> bool {
        match unsafe { &(*prefix_of(self.p as *mut PyObject)).obj } {
            Object::List(rc) => unsafe { rc.peek() }.is_none_or(|l| l.len() == self.len),
            _ => true,
        }
    }

    /// Whether the VM's list is as long as it was, and one of up to `few`
    /// items as it was.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    #[inline(always)]
    unsafe fn agrees_if_short(&self, few: usize) -> bool {
        unsafe { self.length_agrees() && (self.len > few || self.items_agree()) }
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
        let Some(items) = (unsafe { rc.peek() }) else {
            return false;
        };
        items.len() == self.len && unsafe { same_words(items.as_ptr().cast(), self.values()) }
    }
}

/// The table of lists that C and the VM share.
#[derive(Default)]
pub(crate) struct Seeded {
    lists: FxHashMap<usize, ListSync>,
    /// Those that are awake come first, `awake` of them: the others needn't
    /// be looked at after a call.
    settled: Vec<Settled>,
    /// The others, whose digests have to be worked out to compare them.
    loose: Vec<usize>,
    /// How many of the settled ones aren't watched, and aren't asleep.
    unwatched: usize,
    awake: usize,
    /// The settled lists that the VM had written in when their lengths were
    /// last compared: a write to one of the others is told.
    written: Vec<usize>,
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
            if !self.settled[place].asleep {
                self.awake -= 1;
                self.trade(place, self.awake);
                place = self.awake;
            }
            let mut gone = self.settled.swap_remove(place);
            self.unwatched -= usize::from(!gone.watched);
            if gone.asleep {
                // SAFETY: a list is forgotten before its struct goes.
                unsafe { (*prefix_of(gone.p as *mut PyObject)).asleep = false };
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
        let s = &mut self.settled[place];
        s.asleep = true;
        unsafe { (*prefix_of(p as *mut PyObject)).asleep = true };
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
        let awake = self.settled[..self.awake].iter().map(|s| s.len);
        if awake.sum::<usize>() < ADOPT_FROM {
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
            (kept.parent, kept.times) = (had.parent, had.times);
            self.unwatched += usize::from(!kept.watched);
            self.unwatched -= usize::from(!had.watched);
            let had = std::mem::replace(had, kept);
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
        s.len = items.len();
        self.unwatched -= usize::from(!s.watched);
        unsafe { s.watch() };
        self.unwatched += usize::from(!s.watched);
        self.publish();
        true
    }

    /// Whether the VM's side of every list is known to be as it was: what C
    /// may have written was looked at when it returned. The flag that a write
    /// sets is clear if so.
    ///
    /// # Safety
    /// Every list must be live, with its prefix intact.
    pub(crate) unsafe fn items_agree(&mut self) -> bool {
        let written = take_watched_written();
        let mut agree = self.loose.is_empty();
        for s in &mut self.settled {
            if !agree {
                break;
            }
            if unsafe { s.still_watched() } {
                continue;
            }
            agree = unsafe { s.items_agree() };
            if agree {
                let had = s.watched;
                unsafe { s.watch() };
                self.unwatched += usize::from(!s.watched);
                self.unwatched -= usize::from(!had);
            }
        }
        self.publish();
        if agree {
            self.written.clear();
        } else if written {
            note_watched_written();
        }
        agree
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

    /// The lists whose sides agree and to which nothing but their structs
    /// refers on the VM's side. One that came back from that is left for
    /// twice as long each time.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn of_c_alone(&mut self) -> Vec<usize> {
        self.naps = self.naps.wrapping_add(1);
        let naps = self.naps;
        let alone = |p: usize| {
            let p = p as *mut PyObject;
            let pre = unsafe { &*prefix_of(p) };
            pre.kept_by_dicts == 0
                && unsafe { (*p).ob_refcnt } > 0
                && pre.destructor.is_none()
                && pre.user_data.is_null()
                && naps.trailing_zeros() >= u32::from(pre.sheds.min(6))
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
        unsafe { (*prefix_of(p)).asleep = false };
        let Some(st) = self.lists.get(&(p as usize)).filter(|st| st.settled) else {
            return;
        };
        let place = st.place;
        let s = &mut self.settled[place];
        if s.asleep {
            s.asleep = false;
            // (Out by itself, not with the list that has it.)
            (s.parent, s.times) = (0, 0);
            self.trade(place, self.awake);
            self.awake += 1;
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

    /// Whether every settled list of the VM's is as long as it was, and one
    /// of up to `few` items as it was altogether.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    #[inline]
    pub(crate) unsafe fn short_ones_agree(&mut self, few: usize) -> bool {
        if take_watched_written_since() || self.unwatched != 0 {
            let written = self
                .settled
                .iter()
                .filter(|s| !unsafe { s.still_watched() });
            self.written.clear();
            self.written.extend(written.map(|s| s.p));
        }
        self.written.iter().all(|p| {
            self.lists
                .get(p)
                .filter(|st| st.settled)
                .is_none_or(|st| unsafe { self.settled[st.place].agrees_if_short(few) })
        })
    }

    /// The lists that aren't.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn others(&self, few: usize) -> Vec<usize> {
        self.settled
            .iter()
            .filter(|s| !unsafe { s.agrees_if_short(few) })
            .map(|s| s.p)
            .collect()
    }

    /// The first few of the lists whose digests have to be worked out.
    pub(crate) fn some_loose(&self) -> Vec<usize> {
        self.loose.iter().copied().take(8).collect()
    }

    /// Whether C's side is as it was of the lists that C may have written in,
    /// if they are few and short, with up to `few` items in all.
    ///
    /// # Safety
    /// Every list must be live.
    #[inline(always)]
    pub(crate) unsafe fn few_agree(&self, few: usize) -> Option<bool> {
        if !self.loose.is_empty() || self.awake > 8 {
            return None;
        }
        let (mut n, mut same) = (0, true);
        for s in &self.settled[..self.awake] {
            n += s.len;
            if n > few || !s.kids.is_empty() {
                return None;
            }
            let list = unsafe { &*(s.p as *const PyListObject) };
            same &= list.ob_base.ob_size == s.len as PySsizeT
                && list.ob_item as usize == s.base
                && unsafe { same_words(s.base as *const u64, s.pointers()) };
        }
        Some(same)
    }

    /// The lists that C has written in, or may have, of those that it can
    /// have written in and that are [worth a
    /// look](crate::kept::worth_a_look); and those of the others that are
    /// longer than they were.
    ///
    /// # Safety
    /// Every list must be live.
    #[inline(never)]
    pub(crate) unsafe fn maybe_written(&self) -> (Vec<usize>, Vec<usize>) {
        let (mut out, mut longer) = (Vec::new(), Vec::new());
        // (Many are looked at together, if at all.)
        let many = self.awake > MANY;
        if many {
            let items = self.settled[..self.awake].iter().map(|s| s.len).sum();
            if !crate::kept::due(items) {
                return (out, longer);
            }
        }
        for s in &self.settled[..self.awake] {
            let items = s.len + s.kids.len() * FEW;
            if many || unsafe { crate::kept::worth_a_look(s.p as *mut PyObject, items) } {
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
            } else if unsafe { crate::mirror::list_len(s.p as *mut PyObject) } > s.len {
                longer.push(s.p);
            }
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

    /// Whether C's side of every list is known to be as it was.
    ///
    /// # Safety
    /// Every list must be live.
    #[inline]
    pub(crate) unsafe fn buffers_agree(&self) -> bool {
        self.loose.is_empty()
            && self.settled[..self.awake]
                .iter()
                .all(|s| unsafe { s.buffer_agrees() && self.kids_agree(s) })
    }

    /// Whether C's side is as it was of each list that is asleep but for `s`,
    /// which has it and is awake.
    ///
    /// # Safety
    /// As [`Self::buffers_agree`]'s.
    #[inline]
    unsafe fn kids_agree(&self, s: &Settled) -> bool {
        s.kids.iter().all(|&kid| {
            self.kin(s.p, kid)
                .is_none_or(|at| unsafe { self.settled[at].buffer_agrees() })
        })
    }

    /// What there is, for `WEAVEPY_TRACE_LISTSYNC`.
    ///
    /// # Safety
    /// Every list must be live, with its prefix intact.
    #[cold]
    pub(crate) unsafe fn show(&self) {
        eprintln!(
            "[LISTSYNC] {} settled, {} awake, {} unwatched, {} loose",
            self.settled.len(),
            self.awake,
            self.unwatched,
            self.loose.len()
        );
        for s in &self.settled[..self.awake] {
            let p = s.p as *mut PyObject;
            let pre = unsafe { &*prefix_of(p) };
            eprintln!(
                "[LISTSYNC]   0x{:x}: {} items, {} references, {} of dictionaries: {:.60}",
                s.p,
                s.len,
                unsafe { (*p).ob_refcnt },
                pre.kept_by_dicts,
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

    /// The lists that [`Self::items_agree`] can't answer for, or with
    /// `buffers` [`Self::buffers_agree`].
    ///
    /// # Safety
    /// As theirs.
    pub(crate) unsafe fn to_compare(&self, buffers: bool) -> Vec<usize> {
        let changed = self.settled.iter().filter(|s| {
            !if buffers {
                s.asleep && !self.parent_awake(s) || unsafe { s.buffer_agrees() }
            } else {
                unsafe { s.still_watched() || s.items_agree() }
            }
        });
        self.loose
            .iter()
            .copied()
            .chain(changed.map(|s| s.p))
            .collect()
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
        }
        t.agree(5, None, (7, 1));
        check(&t);
        for p in [2, 1, 9, 9, 5, 3] {
            t.remove(p);
            check(&t);
        }
        assert!(t.get(5).is_none() && t.get(6).is_some());
        assert_eq!((t.settled.len(), t.loose.len()), (1, 3));
        assert_eq!((t.unwatched, t.awake), (1, 1));
    }
}
