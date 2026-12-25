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

use weavepy_vm::fasthash::FxHashMap;
use weavepy_vm::object::Object;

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
const LONGEST: usize = 1024;

/// How many elements' words stand in the row itself.
const FEW: usize = 4;

/// The words a VM value takes in a list.
const VALUE_WORDS: usize = std::mem::size_of::<Object>() / std::mem::size_of::<u64>();
const _: () = assert!(std::mem::size_of::<Object>().is_multiple_of(std::mem::size_of::<u64>()));

/// The words of one element: C's pointer, and the VM's value.
const EACH: usize = 1 + VALUE_WORDS;

/// A list whose sides agree with its digests, word for word.
struct Settled {
    p: usize,
    base: usize,
    len: usize,
    /// The pointers in `ob_item`, and then the words of the VM's elements,
    /// for a list of up to [`FEW`]; the others' are in `more`.
    few: [u64; FEW * EACH],
    more: Box<[u64]>,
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
    #[inline(always)]
    fn words(&self) -> &[u64] {
        if self.len <= FEW {
            &self.few[..self.len * EACH]
        } else {
            &self.more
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
            && unsafe { same_words(self.base as *const u64, &self.words()[..self.len]) }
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
        items.len() == self.len
            && unsafe { same_words(items.as_ptr().cast(), &self.words()[self.len..]) }
    }
}

/// The table of lists that C and the VM share.
#[derive(Default)]
pub(crate) struct Seeded {
    lists: FxHashMap<usize, ListSync>,
    settled: Vec<Settled>,
    /// The others, whose digests have to be worked out to compare them.
    loose: Vec<usize>,
}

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
        true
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
        }
        self.lists.get_mut(&p)
    }

    /// Take the list at `place` out of its row; the last one takes its place.
    fn leave(&mut self, place: usize, settled: bool) {
        let moved = if settled {
            self.settled.swap_remove(place);
            self.settled.get(place).map(|s| s.p)
        } else {
            self.loose.swap_remove(place);
            self.loose.get(place).copied()
        };
        if let Some(st) = moved.and_then(|p| self.lists.get_mut(&p)) {
            st.place = place;
        }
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
        let words = (0..len)
            .map(|i| unsafe { *base.add(i) } as usize as u64)
            .chain((0..len * VALUE_WORDS).map(|i| unsafe { std::ptr::read_volatile(vm.add(i)) }));
        let mut few = [0; FEW * EACH];
        let more = if len <= FEW {
            for (to, w) in few.iter_mut().zip(words) {
                *to = w;
            }
            Box::default()
        } else {
            words.collect()
        };
        let kept = Settled {
            p: p as usize,
            base: base as usize,
            len,
            few,
            more,
        };
        let (place, settled) = (st.place, st.settled);
        if settled {
            self.settled[place] = kept;
            return;
        }
        self.leave(place, false);
        if let Some(st) = self.lists.get_mut(&(p as usize)) {
            st.settled = true;
            st.place = self.settled.len();
            self.settled.push(kept);
        }
    }

    /// Whether the VM's side of every list is known to be as it was: what C
    /// may have written was looked at when it returned.
    ///
    /// # Safety
    /// Every list must be live, with its prefix intact.
    #[inline]
    pub(crate) unsafe fn items_agree(&self) -> bool {
        self.loose.is_empty() && self.settled.iter().all(|s| unsafe { s.items_agree() })
    }

    /// Whether every settled list of the VM's is as long as it was.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    #[inline]
    pub(crate) unsafe fn lengths_agree(&self) -> bool {
        self.settled.iter().all(|s| unsafe { s.length_agrees() })
    }

    /// The lists that aren't.
    ///
    /// # Safety
    /// As [`Self::items_agree`]'s.
    pub(crate) unsafe fn other_lengths(&self) -> Vec<usize> {
        self.settled
            .iter()
            .filter(|s| !unsafe { s.length_agrees() })
            .map(|s| s.p)
            .collect()
    }

    /// Whether C's side of every list is known to be as it was.
    ///
    /// # Safety
    /// Every list must be live.
    #[inline]
    pub(crate) unsafe fn buffers_agree(&self) -> bool {
        self.loose.is_empty() && self.settled.iter().all(|s| unsafe { s.buffer_agrees() })
    }

    /// The lists that [`Self::items_agree`] can't answer for, or with
    /// `buffers` [`Self::buffers_agree`].
    ///
    /// # Safety
    /// As theirs.
    pub(crate) unsafe fn to_compare(&self, buffers: bool) -> Vec<usize> {
        let changed = self.settled.iter().filter(|s| {
            !if buffers {
                unsafe { s.buffer_agrees() }
            } else {
                unsafe { s.items_agree() }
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
            t.settled.push(Settled {
                p,
                base: 0,
                len: 0,
                few: [0; FEW * EACH],
                more: Box::default(),
            });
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
    }
}
