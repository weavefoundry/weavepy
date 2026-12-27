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

use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering::Relaxed};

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
        let pre = unsafe { &mut *prefix_of(p) };
        (pre.armed, pre.looks) = (false, 0);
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
    let left = CREDIT.load(Relaxed);
    if left < AT_MOST {
        CREDIT.store(left + EACH_CALL, Relaxed);
    }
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

/// Python code is about to run while a call into C is under way, or goes on
/// after one: what C wrote in a list by macros (Cython's `items[0] = x`) is
/// the VM's to see.
///
/// # Safety
/// The lists that C has must be live.
#[inline]
pub(crate) unsafe fn before_python() {
    if NEW.load(Relaxed) != 0 || crate::seeded::c_may_have_written() {
        unsafe { adopt_written() };
    }
}

/// How many items are compared at every change of sides in the middle of a
/// call.
pub(crate) const FEW: usize = 64;

/// How many times a longer list is compared so whatever it costs, from when
/// it's made or C is found to have written in it: whoever writes in a list
/// between calls to Python does it again.
const LOOKS: u8 = 64;
/// The longest for which being found written in counts.
const LONG: usize = 4096;

/// Any more takes credit, an item's worth each, of which there's [`AT_MOST`]
/// at first, and an outermost call into C brings [`EACH_CALL`] more and a
/// change of sides [`EACH_TIME`]: many short calls while C keeps a long list
/// for good would take time by its length each otherwise.
static CREDIT: AtomicIsize = AtomicIsize::new(AT_MOST);
const AT_MOST: isize = 8192;
const EACH_CALL: isize = 64;
const EACH_TIME: isize = 16;

/// Whether `items` items are to be compared now.
pub(crate) fn due(items: usize) -> bool {
    if items <= FEW {
        return true;
    }
    let left = CREDIT.load(Relaxed) + EACH_TIME;
    let cost = items as isize;
    CREDIT.store(if left >= cost { left - cost } else { left }, Relaxed);
    left >= cost
}

/// Whether the list `p`, whose comparison takes `items` items, is to be
/// compared now.
///
/// # Safety
/// `p` must be a mirror.
#[inline]
pub(crate) unsafe fn worth_a_look(p: *mut PyObject, items: usize) -> bool {
    if items <= FEW {
        return true;
    }
    let pre = unsafe { &mut *prefix_of(p) };
    if pre.looks < LOOKS {
        pre.looks += 1;
        return true;
    }
    due(items)
}

/// C was found to have written in the list `p`, all of whose `items` items
/// are read once more.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn found_written(p: *mut PyObject, items: usize) {
    if items <= LONG {
        unsafe { (*prefix_of(p)).looks = 0 };
    } else {
        CREDIT.fetch_sub(3 * items as isize, Relaxed);
    }
}

unsafe fn adopt_written() {
    if NEW.load(Relaxed) != 0 {
        unsafe { adopt_new() };
    }
    if crate::seeded::c_may_have_written() {
        unsafe { mirror::adopt_seeded_written(FEW) };
    }
}

#[inline(never)]
unsafe fn adopt_new() {
    let mut looked_at = [0; MOST_LOOKED_AT];
    let mut n = 0;
    let Ok(rows) = ROWS.lock() else {
        return;
    };
    for &p in rows.new.iter().take(MOST_LOOKED_AT) {
        looked_at[n] = p;
        n += 1;
    }
    drop(rows);
    for &p in &looked_at[..n] {
        // (Adopting what is in one frees nothing before the call is over.)
        let p = p as *mut PyObject;
        let items = unsafe { mirror::list_len(p) };
        unsafe {
            if worth_a_look(p, items) {
                mirror::adopt_if_written(p);
            } else if mirror::made_longer(p) {
                mirror::adopt_appended(p, false);
            }
        }
    }
}

/// Python code ran while C was calling it, or calls C itself: publish the
/// lists that it changed. (Of the new ones that are longer than [`FEW`], only
/// those that have another length by now, and [`crate::mirror`]'s watched
/// lists: the rest are digested to tell.)
///
/// # Safety
/// No C code is in the middle of reading one.
#[inline]
pub(crate) unsafe fn after_python() {
    if NEW.load(Relaxed) != 0 {
        unsafe { publish_grown() };
    }
    if mirror::any_seeded_lists() {
        unsafe { mirror::flush_changed_in_call(FEW) };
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
            if unsafe { mirror::list_grew(p) || mirror::short_list_changed(p, FEW) } {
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
