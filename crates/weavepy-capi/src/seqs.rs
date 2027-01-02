//! Lists and tuples by the pointers in them.
//!
//! What CPython does to a list or a tuple that C passes it (a slice, a copy,
//! a test for an item) it does with the pointers. To ask the VM's side of it
//! instead takes such a side, which has to be made for one that C built, let
//! go of again, and in a list kept in agreement meanwhile; and what comes of
//! it crosses back to C item by item. So these take the pointers as they
//! are, and ask the VM's list only for an item that it has changed.

use std::os::raw::c_int;
use std::ptr;

use weavepy_vm::object::Object;

use crate::bare;
use crate::layout;
use crate::object::{PyObject, PySsizeT, Py_DecRef, Py_IncRef};
use crate::types;

/// A `list` or a `tuple` of ours, not one of a subclass.
#[derive(Clone, Copy)]
pub(crate) struct Seq {
    p: *mut PyObject,
    tuple: bool,
}

impl Seq {
    /// `p`, if it is one. (`None` too for a list that can't be read now.)
    ///
    /// # Safety
    /// `p` must be live, and stay so for as long as this is used, which goes
    /// for all of these.
    #[inline]
    pub(crate) unsafe fn of(p: *mut PyObject) -> Option<Self> {
        let ty = unsafe { (*p).ob_type };
        if ptr::eq(ty, types::PyTuple_Type.as_ptr()) {
            return Some(Self { p, tuple: true });
        }
        if !ptr::eq(ty, types::PyList_Type.as_ptr()) || !crate::object::is_weavepy_owned(p) {
            return None;
        }
        if unsafe { crate::mirror::list_len_now(p) }.is_none() {
            // (C wrote in it with its macros: this is what adopts that.)
            drop(unsafe { crate::object::clone_object(p) });
            unsafe { crate::mirror::list_len_now(p) }?;
        }
        Some(Self { p, tuple: false })
    }

    /// [`Self::of`] a list alone.
    #[inline]
    pub(crate) unsafe fn of_list(p: *mut PyObject) -> Option<Self> {
        unsafe { Self::of(p) }.filter(|of| !of.tuple)
    }

    /// How many items it has now.
    #[inline]
    pub(crate) unsafe fn len(self) -> usize {
        unsafe { (*(self.p as *const layout::PyVarObject)).ob_size }.max(0) as usize
    }

    /// Item `i`, or `None` past the end: a new reference.
    pub(crate) unsafe fn at(self, i: usize) -> *mut PyObject {
        // (To make the one before it may have run code.)
        if i >= unsafe { self.len() } {
            return crate::singletons::none_ptr();
        }
        let item = if self.tuple {
            unsafe { bare::pointers(self.p)[i] }
        } else if unsafe { bare::is_bare_list(self.p) } {
            unsafe { *(*(self.p as *const layout::PyListObject)).ob_item.add(i) }
        } else {
            match unsafe { crate::mirror::list_item_box(self.p, i) } {
                Some(item) => item,
                None => return unsafe { self.vm_item(i) },
            }
        };
        if item.is_null() {
            return crate::singletons::none_ptr();
        }
        unsafe { Py_IncRef(item) };
        item
    }

    /// [`Self::at`] where the two sides of the list differ, or its slot has
    /// another box of the item than C is to have.
    #[cold]
    unsafe fn vm_item(self, i: usize) -> *mut PyObject {
        let value = match unsafe { crate::object::clone_object(self.p) } {
            Object::List(rc) => rc.borrow().get(i).cloned(),
            _ => None,
        };
        crate::object::into_owned(value.unwrap_or(Object::None))
    }

    /// Write its items from `from` on to `to`, `n` of them: new references.
    unsafe fn copy(self, from: usize, n: usize, to: *mut *mut PyObject) {
        if !self.tuple && unsafe { bare::is_bare_list(self.p) } && from + n <= unsafe { self.len() }
        {
            let items = unsafe { (*(self.p as *const layout::PyListObject)).ob_item };
            for i in 0..n {
                unsafe {
                    let mut item = *items.add(from + i);
                    if item.is_null() {
                        item = crate::singletons::none_ptr();
                    }
                    Py_IncRef(item);
                    *to.add(i) = item;
                }
            }
            return;
        }
        for i in 0..n {
            unsafe { *to.add(i) = self.at(from + i) };
        }
    }
}

/// The bounds that C gives for a slice, in a sequence of `n`: `low` and
/// `high` are cut to what there is.
#[inline]
pub(crate) fn cut(low: PySsizeT, high: PySsizeT, n: usize) -> (usize, usize) {
    let n = n as PySsizeT;
    let low = low.clamp(0, n);
    (low as usize, high.clamp(low, n) as usize)
}

/// [`cut`] of bounds that count from the end if they are negative, as in
/// `seq[low:high]`.
#[inline]
pub(crate) fn cut_from_end(low: PySsizeT, high: PySsizeT, n: usize) -> (usize, usize) {
    let len = n as PySsizeT;
    let from_end = |i: PySsizeT| if i < 0 { i + len } else { i };
    cut(from_end(low), from_end(high), n)
}

/// A new list of the items `from..to` of `of`.
pub(crate) unsafe fn list_of(of: Seq, from: usize, to: usize) -> *mut PyObject {
    bare::new_list_of(to - from, |slots| unsafe {
        of.copy(from, to - from, slots)
    })
}

/// A tuple of the items `from..to` of `of`.
pub(crate) unsafe fn tuple_of(of: Seq, from: usize, to: usize) -> *mut PyObject {
    if of.tuple && from == 0 && to == unsafe { of.len() } {
        unsafe { Py_IncRef(of.p) };
        return of.p;
    }
    unsafe { tuple_with(to - from, |slots| of.copy(from, to - from, slots)) }
}

/// A tuple of `n` items, which `fill` writes, each a new reference.
unsafe fn tuple_with(n: usize, fill: impl FnOnce(*mut *mut PyObject)) -> *mut PyObject {
    match n {
        0 => bare::no_items(),
        1..=bare::FEW => {
            // (Before there is a tuple: an item may have to be made, which
            // may run code.)
            let mut few = [ptr::null_mut(); bare::FEW];
            fill(few.as_mut_ptr());
            let (p, slots) = bare::unfilled(n);
            unsafe { ptr::copy_nonoverlapping(few.as_ptr(), slots, n) };
            p
        }
        _ => {
            let mut all = vec![ptr::null_mut(); n];
            fill(all.as_mut_ptr());
            let (p, slots) = bare::unfilled(n);
            unsafe { ptr::copy_nonoverlapping(all.as_ptr(), slots, n) };
            p
        }
    }
}

/// `a + b`, if both are lists, or both are tuples.
pub(crate) unsafe fn concat(a: *mut PyObject, b: *mut PyObject) -> Option<*mut PyObject> {
    let (a, b) = unsafe { (Seq::of(a)?, Seq::of(b)?) };
    if a.tuple != b.tuple {
        return None;
    }
    let (n, m) = unsafe { (a.len(), b.len()) };
    let fill = |slots: *mut *mut PyObject| unsafe {
        a.copy(0, n, slots);
        b.copy(0, m, slots.add(n));
    };
    if a.tuple {
        if m == 0 {
            return Some(unsafe { tuple_of(a, 0, n) });
        }
        if n == 0 {
            return Some(unsafe { tuple_of(b, 0, m) });
        }
        return Some(unsafe { tuple_with(n + m, fill) });
    }
    Some(bare::new_list_of(n + m, fill))
}

/// `of * times`, where that isn't long.
pub(crate) unsafe fn repeat(of: *mut PyObject, times: usize) -> Option<*mut PyObject> {
    const LONG: usize = 1 << 16;
    let of = unsafe { Seq::of(of) }?;
    let n = unsafe { of.len() };
    if n.saturating_mul(times) > LONG {
        return None;
    }
    if of.tuple && times == 1 {
        return Some(unsafe { tuple_of(of, 0, n) });
    }
    let fill = |slots: *mut *mut PyObject| unsafe {
        if times > 0 {
            of.copy(0, n, slots);
        }
        for i in 0..n {
            let item = *slots.add(i);
            let counted = !crate::object::is_immortal_refcnt((*item).ob_refcnt);
            for turn in 1..times {
                if counted {
                    Py_IncRef(item);
                }
                *slots.add(turn * n + i) = item;
            }
        }
    };
    if of.tuple {
        return Some(unsafe { tuple_with(n * times, fill) });
    }
    Some(bare::new_list_of(n * times, fill))
}

/// Append the items that `of` has now to `list`, one of ours.
pub(crate) unsafe fn extend(list: *mut PyObject, of: Seq) {
    let mut new = Vec::with_capacity(unsafe { of.len() });
    for i in 0..unsafe { of.len() } {
        new.push(unsafe { of.at(i) });
    }
    if let [item] = new[..] {
        unsafe {
            crate::mirror::list_append(list, item);
            Py_DecRef(item);
        }
        return;
    }
    let done = unsafe { crate::mirror::list_len_now(list) }
        .is_some_and(|n| unsafe { crate::mirror::list_splice(list, n, n, n, &new) });
    if !done {
        for q in new {
            unsafe {
                crate::mirror::list_append(list, q);
                Py_DecRef(q);
            }
        }
    }
}

/// `list[low..high] = by` (nothing for a null one) by the pointers, with the
/// bounds cut to what there is, where that can be done.
pub(crate) unsafe fn splice(
    list: *mut PyObject,
    low: PySsizeT,
    high: PySsizeT,
    by: *mut PyObject,
) -> Option<c_int> {
    let len = || unsafe { crate::mirror::list_len_now(list) };
    len()?;
    let mut new = Vec::new();
    if !by.is_null() {
        let of = unsafe { Seq::of(by) }?;
        for i in 0..unsafe { of.len() } {
            new.push(unsafe { of.at(i) });
        }
    }
    // (To make an item may have run code.)
    let done = len().is_some_and(|n| {
        let (lo, hi) = cut(low, high, n);
        unsafe { crate::mirror::list_splice(list, lo, hi, n, &new) }
    });
    if !done {
        for q in new {
            unsafe { Py_DecRef(q) };
        }
        return None;
    }
    Some(0)
}

/// `of[low:high]`, where negative bounds count from the end.
pub(crate) unsafe fn slice(of: Seq, low: PySsizeT, high: PySsizeT) -> *mut PyObject {
    let (lo, hi) = cut_from_end(low, high, unsafe { of.len() });
    if of.tuple {
        unsafe { tuple_of(of, lo, hi) }
    } else {
        unsafe { list_of(of, lo, hi) }
    }
}

/// `del list[i]`, where it has such an item, and it can be done by the
/// pointers.
pub(crate) unsafe fn delete(list: *mut PyObject, i: PySsizeT) -> Option<c_int> {
    let n = unsafe { crate::mirror::list_len_now(list) }?;
    let i = if i < 0 { i + n as PySsizeT } else { i };
    if i < 0 || i >= n as PySsizeT {
        return None;
    }
    unsafe { splice(list, i, i + 1, ptr::null_mut()) }
}

/// `a op b` by the pointers, for two lists or two tuples: a new reference,
/// null with the error set for one. (`list_richcompare`, `tuplerichcompare`.)
pub(crate) unsafe fn compare(
    a: *mut PyObject,
    b: *mut PyObject,
    op: c_int,
) -> Option<*mut PyObject> {
    use crate::abstract_::{c_stack_exhausted, PyObject_RichCompare, PyObject_RichCompareBool};
    let (x, y) = unsafe { (Seq::of(a)?, Seq::of(b)?) };
    if x.tuple != y.tuple || !(0..=5).contains(&op) {
        return None;
    }
    let truth = |yes: bool| {
        Some(if yes {
            crate::singletons::true_ptr()
        } else {
            crate::singletons::false_ptr()
        })
    };
    let differ = || unsafe { x.len() != y.len() };
    if !x.tuple && matches!(op, 2 | 3) && differ() {
        return truth(op == 3);
    }
    if c_stack_exhausted(" in comparison") {
        return Some(ptr::null_mut());
    }
    let mut i = 0;
    while i < unsafe { x.len().min(y.len()) } {
        let (p, q) = unsafe { (x.at(i), y.at(i)) };
        let answer = match unsafe { PyObject_RichCompareBool(p, q, 2) } {
            1 => None,
            0 => Some(match op {
                2 | 3 => truth(op == 3).unwrap_or(ptr::null_mut()),
                _ => unsafe { PyObject_RichCompare(p, q, op) },
            }),
            _ => Some(ptr::null_mut()),
        };
        unsafe {
            Py_DecRef(p);
            Py_DecRef(q);
        }
        if answer.is_some() {
            return answer;
        }
        i += 1;
    }
    let (n, m) = unsafe { (x.len(), y.len()) };
    truth(match op {
        0 => n < m,
        1 => n <= m,
        2 => n == m,
        3 => n != m,
        4 => n > m,
        _ => n >= m,
    })
}

/// What a walk over a sequence looks for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Search {
    /// Whether the item is there, 1 or 0.
    Has,
    /// How often it is.
    Count,
    /// Where it is first.
    Index,
}

/// CPython's `_PySequence_IterSearch`, over a list or a tuple by its
/// pointers: -1 with the error set for one.
pub(crate) unsafe fn search(seq: *mut PyObject, item: *mut PyObject, what: Search) -> PySsizeT {
    let mut n: PySsizeT = 0;
    let mut met = |r: c_int| -> Option<PySsizeT> {
        match (r, what) {
            (-1, _) => return Some(-1),
            (0, Search::Index) => n += 1,
            (0, _) => {}
            (_, Search::Count) => n += 1,
            (_, Search::Has) => return Some(1),
            (_, Search::Index) => return Some(n),
        }
        None
    };
    let same = |q: *mut PyObject| unsafe {
        let r = crate::abstract_::PyObject_RichCompareBool(q, item, 2);
        Py_DecRef(q);
        r
    };
    if let Some(of) = unsafe { Seq::of(seq) } {
        let mut i = 0;
        // (Comparing two may change the list.)
        while i < unsafe { of.len() } {
            if let Some(answer) = met(same(unsafe { of.at(i) })) {
                return answer;
            }
            i += 1;
        }
    } else {
        let it = unsafe { crate::abstract_::PyObject_GetIter(seq) };
        if it.is_null() {
            let not_iterable = crate::errors::pending().is_some_and(|e| {
                e.ty.is_some_and(|ty| {
                    ty.is_subclass_of(&weavepy_vm::builtin_types::builtin_types().type_error)
                })
            });
            if not_iterable {
                let name = unsafe { crate::object::clone_object(seq) }.type_name_owned();
                let rest = if what == Search::Has {
                    "a container or iterable"
                } else {
                    "iterable"
                };
                crate::errors::set_type_error(format!("argument of type '{name}' is not {rest}"));
            }
            return -1;
        }
        let answer = loop {
            let q = unsafe { crate::abstract_::PyIter_Next(it) };
            if q.is_null() {
                break crate::errors::has_pending().then_some(-1);
            }
            if let Some(answer) = met(same(q)) {
                break Some(answer);
            }
        };
        unsafe { Py_DecRef(it) };
        if let Some(answer) = answer {
            return answer;
        }
    }
    if what == Search::Index {
        crate::errors::set_value_error("sequence.index(x): x not in sequence");
        return -1;
    }
    n
}
