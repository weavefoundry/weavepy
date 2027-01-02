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

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};

use weavepy_vm::sync::{any_written_cells, take_written_cells, WRITTEN_KEPT};

use crate::lock::GilMutex;
use crate::mirror::{self, list_part, prefix_of};
use crate::object::PyObject;

struct Rows {
    /// The lists, the ones that a call from the VM has returned since first.
    /// ([`crate::mirror::MirrorPrefix::row`] has where each stands, from
    /// one.)
    new: Vec<usize>,
    returned: usize,
    /// Those of them whose items aren't known to be the VM's: they have just
    /// come, or the VM wrote in them. The others are watched.
    /// ([`crate::mirror::MirrorPrefix::wait`] has where each stands.)
    waiting: Vec<usize>,
    /// Those that C may have written in with nothing to show for it, and that
    /// the VM may read as they are: the list of the others is
    /// [away](weavepy_vm::sync::GilCell::send_away).
    /// ([`crate::mirror::MirrorPrefix::here`] says so of each.)
    here: Vec<usize>,
}

static ROWS: GilMutex<Rows> = GilMutex::new(Rows {
    new: Vec::new(),
    returned: 0,
    waiting: Vec::new(),
    here: Vec::new(),
});
/// How many there are in all, in `here`, and in `returned`.
static NEW: AtomicUsize = AtomicUsize::new(0);
static NEW_HERE: AtomicUsize = AtomicUsize::new(0);
static KEPT: AtomicUsize = AtomicUsize::new(0);
/// How many there are in `waiting`.
static WAITING: AtomicUsize = AtomicUsize::new(0);

/// How many there may be in the middle of a call before those that only C has
/// are looked for: twice as many as were left the last time.
static ROOM: AtomicUsize = AtomicUsize::new(SOME);
const SOME: usize = 4;
/// The longest list that is looked at for that.
const SHORT: usize = 64;

/// Whether there are more.
#[inline(always)]
pub(crate) fn many_new() -> bool {
    NEW.load(Relaxed) > ROOM.load(Relaxed)
}

/// Let those that only C has be C's alone (see [`crate::bare::shed`]). Not
/// while an operation of the VM's is under way.
#[inline(never)]
pub(crate) unsafe fn shed_new() {
    if !mirror::no_watched_lists() || weavepy_vm::gil::free_threading_enabled() {
        return;
    }
    let mut alone = match ROWS.lock() {
        Ok(rows) => rows.new.clone(),
        Err(()) => return,
    };
    // SAFETY: whatever is in the row is live, and stays so: letting one go
    // frees nothing that C has.
    alone.retain(|&p| unsafe {
        let p = p as *mut PyObject;
        mirror::list_len(p) <= SHORT && mirror::is_of_c_alone(p)
    });
    for p in alone {
        let p = p as *mut PyObject;
        unsafe {
            forget(p);
            crate::bare::shed(p);
        }
    }
    ROOM.store((2 * NEW.load(Relaxed)).max(SOME), Relaxed);
}

/// How many seeded lists there may be for more to be seeded only because C
/// keeps them. (Those that nobody writes in cost nothing but their memory.)
const MOST: usize = 1 << 20;
/// Whether there were more: C may write in some that no table has.
static UNTOLD: AtomicBool = AtomicBool::new(false);

/// See [`UNTOLD`].
#[inline]
pub(crate) fn some_untold() -> bool {
    UNTOLD.load(Relaxed)
}

/// Whether some list of the row isn't away.
#[inline]
pub(crate) fn any_here() -> bool {
    NEW_HERE.load(Relaxed) != 0
}

/// Add those that aren't to `out`.
pub(crate) fn all_here(out: &mut Vec<usize>) {
    if let Ok(rows) = ROWS.lock() {
        out.extend_from_slice(&rows.here);
    }
}

impl Rows {
    /// Put what is last in place of the one at `i`.
    fn fill(&mut self, i: usize) {
        self.new.swap_remove(i);
        if let Some(&p) = self.new.get(i) {
            // SAFETY: whatever is in the row is live.
            unsafe { (*list_part(prefix_of(p as *mut PyObject))).row = place(i) };
        }
    }

    /// The list `p` is to be compared before C goes on.
    ///
    /// # Safety
    /// `p` must be in the row.
    unsafe fn wait(&mut self, p: *mut PyObject) {
        let pre = unsafe { &mut *prefix_of(p) };
        if unsafe { (*list_part(pre)).wait } == 0 {
            self.waiting.push(p as usize);
            unsafe { (*list_part(pre)).wait = place(self.waiting.len() - 1) };
            WAITING.store(self.waiting.len(), Relaxed);
        }
    }

    /// The list `p` needn't be, or goes.
    ///
    /// # Safety
    /// `p` must have a prefix, which is intact.
    unsafe fn wait_no_more(&mut self, p: *mut PyObject) {
        let at = std::mem::take(unsafe { &mut (*list_part(prefix_of(p))).wait });
        if at == 0 {
            return;
        }
        let i = at as usize - 1;
        self.waiting.swap_remove(i);
        if let Some(&p) = self.waiting.get(i) {
            // SAFETY: whatever is in the row is live.
            unsafe { (*list_part(prefix_of(p as *mut PyObject))).wait = place(i) };
        }
        WAITING.store(self.waiting.len(), Relaxed);
    }

    /// The list `p` isn't away.
    ///
    /// # Safety
    /// `p` must be in the row.
    unsafe fn be_here(&mut self, p: *mut PyObject) {
        if !std::mem::replace(unsafe { &mut (*list_part(prefix_of(p))).here }, true) {
            self.here.push(p as usize);
            NEW_HERE.store(self.here.len(), Relaxed);
        }
    }

    /// The list `p` goes.
    ///
    /// # Safety
    /// `p` must have a prefix, which is intact.
    unsafe fn not_here(&mut self, p: *mut PyObject) {
        if std::mem::take(unsafe { &mut (*list_part(prefix_of(p))).here }) {
            if let Some(i) = self.here.iter().rposition(|&q| q == p as usize) {
                self.here.swap_remove(i);
                NEW_HERE.store(self.here.len(), Relaxed);
            }
        }
    }
}

/// The list `p` of the row was asked for: it's compared again the next time
/// that Python code runs.
///
/// # Safety
/// `p` must be a list's mirror.
pub(crate) unsafe fn be_here(p: *mut PyObject) {
    if unsafe { (*list_part(prefix_of(p))).row } != 0 {
        if let Ok(mut rows) = ROWS.lock() {
            unsafe { rows.be_here(p) };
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
        unsafe { (*list_part(prefix_of(p))).row = place(rows.new.len()) };
        let pre = unsafe { &mut *prefix_of(p) };
        unsafe {
            let part = &mut *list_part(pre);
            (part.wait, part.looks, part.here) = (0, 0, false);
        }
        rows.new.push(p as usize);
        NEW.store(rows.new.len(), Relaxed);
        // SAFETY: as above.
        unsafe {
            rows.wait(p);
            rows.be_here(p);
        }
    }
}

/// The struct `p` goes, or its list is seeded.
///
/// # Safety
/// `p` must have a prefix, which is intact.
#[inline]
pub(crate) unsafe fn forget(p: *mut PyObject) {
    let at = std::mem::take(unsafe { &mut (*list_part(prefix_of(p))).row });
    if at == 0 {
        return;
    }
    let Ok(mut rows) = ROWS.lock() else {
        return;
    };
    unsafe {
        rows.wait_no_more(p);
        rows.not_here(p);
    }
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
            unsafe { (*list_part(prefix_of(moved as *mut PyObject))).row = place(i) };
        }
        rows.fill(last);
    } else {
        rows.fill(i);
    }
    NEW.store(rows.new.len(), Relaxed);
}

/// The list `p` of the row is watched, and its sides agree.
///
/// # Safety
/// `p` must be a list's mirror.
pub(crate) unsafe fn agreed(p: *mut PyObject) {
    if let Ok(mut rows) = ROWS.lock() {
        unsafe { rows.wait_no_more(p) };
    }
}

/// Whatever is in the row outlived the call that it came with.
pub(crate) fn all_returned() {
    if let Ok(mut rows) = ROWS.lock() {
        rows.returned = rows.new.len();
        KEPT.store(rows.returned, Relaxed);
    }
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
        if NEW_HERE.load(Relaxed) != 0 {
            // SAFETY: the lists that C has are live.
            unsafe { adopt_new() };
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
            unsafe { (*list_part(prefix_of(p as *mut PyObject))).row = place(i) };
        }
        let kept: Vec<usize> = kept;
        for &p in &kept {
            unsafe {
                rows.wait_no_more(p as *mut PyObject);
                rows.not_here(p as *mut PyObject);
            }
        }
        KEPT.store(0, Relaxed);
        NEW.store(rows.new.len(), Relaxed);
        kept
    };
    for p in kept {
        let p = p as *mut PyObject;
        // (Seeding one frees nothing.)
        unsafe {
            (*list_part(prefix_of(p))).row = 0;
            if mirror::seeded_lists() < MOST {
                mirror::seed_list_as_made(p);
            } else {
                UNTOLD.store(true, Relaxed);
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
    if NEW_HERE.load(Relaxed) != 0 || crate::seeded::c_may_have_written_here() {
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
/// What may be asked for at once.
pub(crate) const DEAREST: usize = AT_MOST as usize;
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
    if unsafe { (*list_part(pre)).looks } < LOOKS {
        unsafe { (*list_part(pre)).looks += 1 };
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
        unsafe { (*list_part(prefix_of(p))).looks = 0 };
    } else {
        CREDIT.fetch_sub(3 * items as isize, Relaxed);
    }
}

unsafe fn adopt_written() {
    if NEW_HERE.load(Relaxed) != 0 {
        unsafe { adopt_new() };
    }
    if crate::seeded::c_may_have_written_here() {
        unsafe { mirror::adopt_seeded_written() };
    }
}

/// Have the new lists be away; what C wrote in one that can't be is adopted.
#[inline(never)]
unsafe fn adopt_new() {
    let mut stay = Vec::new();
    {
        let Ok(mut rows) = ROWS.lock() else {
            return;
        };
        while let Some(p) = rows.here.pop() {
            let p = p as *mut PyObject;
            // SAFETY: whatever is in the row is live.
            unsafe {
                (*list_part(prefix_of(p))).here = false;
                // (One that has just come isn't watched yet.)
                if (*list_part(prefix_of(p))).wait != 0
                    && mirror::made_list_changed(p) == Some(false)
                {
                    rows.wait_no_more(p);
                }
                if !mirror::send_list_away(p) {
                    stay.push(p);
                }
            }
        }
        NEW_HERE.store(0, Relaxed);
        for &p in &stay {
            unsafe { rows.be_here(p) };
        }
    }
    for p in stay {
        // (Adopting what is in one frees nothing before the call is over.)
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
/// lists that it changed.
///
/// # Safety
/// No C code is in the middle of reading one.
#[inline]
pub(crate) unsafe fn after_python() {
    let new = NEW.load(Relaxed) != 0;
    if !new && !mirror::any_seeded_lists() {
        return;
    }
    hear();
    if new && WAITING.load(Relaxed) != 0 {
        unsafe { publish_changed() };
    }
    if mirror::any_seeded_lists() {
        unsafe { mirror::flush_changed_in_call() };
    }
}

/// Which lists the VM wrote in, for the two tables of them.
#[inline]
pub(crate) fn hear() {
    if any_written_cells() {
        hear_them();
    }
}

#[inline(never)]
fn hear_them() {
    let mut cells = [0; WRITTEN_KEPT];
    match take_written_cells(&mut cells) {
        Some(0) => {}
        some => told(some.map(|n| &mut cells[..n])),
    }
}

#[inline(never)]
fn told(some: Option<&mut [usize]>) {
    let some: Option<&[usize]> = some.map(|cells| {
        mirror::boxes_at(cells);
        &*cells
    });
    if NEW.load(Relaxed) != 0 {
        if let Ok(mut rows) = ROWS.lock() {
            // SAFETY: a list's box is live for as long as it's known by its
            // list, and whatever is in the row is.
            match some {
                Some(some) => {
                    for &p in some.iter().filter(|&&p| p != 0) {
                        let p = p as *mut PyObject;
                        if unsafe { (*list_part(prefix_of(p))).row } != 0 {
                            unsafe { rows.wait(p) };
                        }
                    }
                }
                None => {
                    for i in 0..rows.new.len() {
                        let p = rows.new[i] as *mut PyObject;
                        unsafe { rows.wait(p) };
                    }
                }
            }
        }
    }
    mirror::tell_seeded(some);
}

/// Publish the new lists that the VM changed: they are seeded.
#[inline(never)]
unsafe fn publish_changed() {
    let mut changed = Vec::new();
    {
        let Ok(mut rows) = ROWS.lock() else {
            return;
        };
        let mut i = 0;
        while let Some(&p) = rows.waiting.get(i) {
            let p = p as *mut PyObject;
            match unsafe { mirror::made_list_changed(p) } {
                // (The last takes its place.)
                Some(false) => unsafe { rows.wait_no_more(p) },
                Some(true) => {
                    changed.push(p);
                    i += 1;
                }
                None => i += 1,
            }
        }
    }
    // (All held first: publishing one can end another.)
    for &p in &changed {
        unsafe { crate::object::Py_IncRef(p) };
    }
    for p in changed {
        unsafe {
            mirror::seed_list_as_made(p);
            mirror::sync_list_ob_item(p);
            crate::object::Py_DecRef(p);
        }
    }
}
