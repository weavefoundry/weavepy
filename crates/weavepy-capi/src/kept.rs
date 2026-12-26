//! The lists that C has, for as long as it has them.
//!
//! An extension reads how long a list is and what is in it straight from the
//! object's struct, by macros that no function of the bridge hears of. So
//! what the VM does to a list that C has must be in the struct before C code
//! runs again, whether or not the list crosses once more.
//!
//! Each is noted here when its struct is made, and forgotten when that goes
//! or the list is seeded. Most go as soon as the call that they crossed for
//! has returned. One that is still here at the next call is C's to keep, and
//! is seeded: compared at every call from then on (see [`crate::seeded`]).

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::lock::GilMutex;
use crate::mirror::{self, prefix_of};
use crate::object::PyObject;

struct Rows {
    /// The lists, the ones that a call from the VM has returned since first.
    /// ([`crate::mirror::MirrorPrefix::row`] has where each stands, from
    /// one.)
    new: Vec<usize>,
    returned: usize,
}

static ROWS: GilMutex<Rows> = GilMutex::new(Rows {
    new: Vec::new(),
    returned: 0,
});
/// How many there are in all, and in `returned`.
static NEW: AtomicUsize = AtomicUsize::new(0);
static KEPT: AtomicUsize = AtomicUsize::new(0);

/// How many seeded lists there may be for more to be seeded only because C
/// keeps them.
const MOST: usize = 1024;
/// How many are looked at when Python code that C called returns: the first,
/// which are the arguments of the call that is under way.
const MOST_LOOKED_AT: usize = 8;

impl Rows {
    /// Put what is last in place of the one at `i`.
    fn fill(&mut self, i: usize) {
        self.new.swap_remove(i);
        if let Some(&p) = self.new.get(i) {
            // SAFETY: whatever is in the row is live.
            unsafe { (*prefix_of(p as *mut PyObject)).row = place(i) };
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn place(i: usize) -> u32 {
    i as u32 + 1
}

/// C has the struct `p` of a list.
#[inline]
pub(crate) fn note(p: *mut PyObject) {
    if let Ok(mut rows) = ROWS.lock() {
        // SAFETY: a struct of ours, just made.
        unsafe { (*prefix_of(p)).row = place(rows.new.len()) };
        rows.new.push(p as usize);
        NEW.store(rows.new.len(), Relaxed);
    }
}

/// The struct `p` goes, or its list is seeded.
///
/// # Safety
/// `p` must have a prefix, which is intact.
#[inline]
pub(crate) unsafe fn forget(p: *mut PyObject) {
    let at = std::mem::take(unsafe { &mut (*prefix_of(p)).row });
    if at == 0 {
        return;
    }
    let Ok(mut rows) = ROWS.lock() else {
        return;
    };
    let i = at as usize - 1;
    if i < rows.returned {
        // (The last of those that a call has returned since takes its place,
        // and the last of all that one's.)
        rows.returned -= 1;
        KEPT.store(rows.returned, Relaxed);
        let last = rows.returned;
        let moved = rows.new[last];
        rows.new[i] = moved;
        if i != last {
            // SAFETY: as in `fill`.
            unsafe { (*prefix_of(moved as *mut PyObject)).row = place(i) };
        }
        rows.fill(last);
    } else {
        rows.fill(i);
    }
    NEW.store(rows.new.len(), Relaxed);
}

/// A call from the VM returned: what outlives its arguments is C's to keep.
#[inline]
pub(crate) fn call_returned() {
    if NEW.load(Relaxed) != 0 {
        if let Ok(mut rows) = ROWS.lock() {
            rows.returned = rows.new.len();
            KEPT.store(rows.returned, Relaxed);
        }
    }
}

/// Seed what C has kept since an earlier call, for the flush that follows.
#[inline]
pub(crate) unsafe fn before_call() {
    if KEPT.load(Relaxed) != 0 {
        unsafe { seed_kept() };
    }
}

#[inline(never)]
unsafe fn seed_kept() {
    let kept: Vec<usize> = {
        let Ok(mut rows) = ROWS.lock() else {
            return;
        };
        let n = std::mem::take(&mut rows.returned);
        let kept = rows.new.drain(..n).collect();
        for (i, &p) in rows.new.iter().enumerate() {
            unsafe { (*prefix_of(p as *mut PyObject)).row = place(i) };
        }
        KEPT.store(0, Relaxed);
        NEW.store(rows.new.len(), Relaxed);
        kept
    };
    for p in kept {
        let p = p as *mut PyObject;
        // (Seeding one frees nothing.)
        unsafe {
            (*prefix_of(p)).row = 0;
            if mirror::seeded_lists() < MOST {
                mirror::seed_list_as_made(p);
            }
        }
    }
}

/// Python code ran while C was calling it, or calls C itself: publish the
/// lists that have another length by now. (What is in a list, only
/// [`crate::mirror`]'s watched lists tell in the middle of a call: comparing
/// a long one after each of many callbacks would take too long.)
///
/// # Safety
/// No C code is in the middle of reading one.
#[inline]
pub(crate) unsafe fn after_python() {
    if NEW.load(Relaxed) != 0 {
        unsafe { publish_grown() };
    }
    if mirror::any_seeded_lists() {
        unsafe { mirror::flush_other_lengths() };
    }
}

#[inline(never)]
unsafe fn publish_grown() {
    let mut grown = Vec::new();
    {
        let Ok(rows) = ROWS.lock() else {
            return;
        };
        for &p in rows.new.iter().take(MOST_LOOKED_AT) {
            let p = p as *mut PyObject;
            if unsafe { mirror::list_grew(p) } {
                grown.push(p);
            }
        }
    }
    // (All held first: publishing one can end another.)
    for &p in &grown {
        unsafe { crate::object::Py_IncRef(p) };
    }
    for p in grown {
        unsafe {
            mirror::seed_list_as_made(p);
            mirror::sync_list_ob_item(p);
            crate::object::Py_DecRef(p);
        }
    }
}
