//! The cells of an activation.
//!
//! CPython copies a function's closure into each frame. Here a frame holds
//! the closure's own tuple: a call of a closure takes one handle and copies
//! nothing, however new the function is. A function with cell variables of its
//! own makes a tuple for each call, its new cells first, then the closure's.

use crate::object::Object;
use crate::shared_value::ThinArc;
use crate::sync::{Rc, RefCell};
use crate::tuple_storage::{SharedTuple, TupleStorage};

/// A variable that functions share.
pub type Cell = Rc<RefCell<Object>>;

/// An activation's cells: `code.cellvars`, then `code.freevars`. A tuple
/// whose items are all cells, until the activation is over and lets go of
/// them (each is `None` from then on, which [`Self::get`] doesn't give).
#[derive(Clone)]
#[repr(transparent)]
pub struct Cells(SharedTuple);

/// The tuples kept for calls of functions with cells of their own have at
/// most this many items.
const MAX_KEPT: usize = 16;

/// A tuple of released cells that nothing else holds, or none.
#[derive(Default)]
pub(crate) struct SpareCells(std::cell::Cell<Option<Cells>>);

impl std::fmt::Debug for Cells {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl Cells {
    /// No cells: one tuple, shared.
    #[inline]
    pub fn none() -> &'static Self {
        static NONE: std::sync::OnceLock<Cells> = std::sync::OnceLock::new();
        NONE.get_or_init(|| Self(TupleStorage::from_array([])))
    }

    /// `cells`, a tuple of cells and nothing else.
    #[inline]
    pub(crate) fn of(cells: &SharedTuple) -> Option<&Self> {
        cells
            .iter()
            .all(|c| matches!(c, Object::Cell(_)))
            // SAFETY: the same layout (`repr(transparent)`).
            .then(|| unsafe { &*std::ptr::from_ref(cells).cast::<Self>() })
    }

    pub(crate) fn from_exact_iter(cells: impl ExactSizeIterator<Item = Cell>) -> Self {
        if cells.len() == 0 {
            return Self::none().clone();
        }
        Self(TupleStorage::from_exact_iter(cells.map(Object::Cell)))
    }

    /// The cells of a call that defines `new.len()` of its own, holding
    /// `new`, and closes over `closure`, which are all cells: in `spare`'s
    /// tuple, if it has one of their number.
    #[inline]
    pub(crate) fn fresh(
        spare: &SpareCells,
        new: impl ExactSizeIterator<Item = Object>,
        closure: &[Object],
    ) -> Self {
        let own = new.len();
        let len = own + closure.len();
        let fill = |to: *mut Object| {
            // SAFETY: `to` has room for `len` objects, of which these are
            // all; nothing here unwinds.
            unsafe {
                for (i, v) in new.enumerate() {
                    to.add(i).write(Object::Cell(Rc::new(RefCell::new(v))));
                }
                for (i, c) in closure.iter().enumerate() {
                    to.add(own + i).write(c.clone());
                }
            }
        };
        if let Some(mut kept) = spare.0.take() {
            if kept.len() == len {
                // SAFETY: a spare tuple has one owner, and its items are
                // `None`, which needs no drop.
                unsafe { fill(ThinArc::get_mut_unchecked(&mut kept.0).as_mut_ptr()) };
                return kept;
            }
        }
        // SAFETY: as `fill` says.
        Self(unsafe { TupleStorage::filled(len, fill) })
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline(always)]
    pub fn get(&self, i: usize) -> Option<&Cell> {
        match self.0.get(i) {
            Some(Object::Cell(c)) => Some(c),
            _ => None,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &Cell> {
        self.0.iter().filter_map(|c| match c {
            Object::Cell(c) => Some(c),
            _ => None,
        })
    }

    /// Put `cell` at `i`, in a tuple of this handle's own if anything
    /// shares this one.
    pub(crate) fn set(&mut self, i: usize, cell: Cell) {
        if ThinArc::get_mut(&mut self.0).is_none() {
            self.0 = TupleStorage::from_cloned_slice(&self.0);
        }
        if let Some(cells) = ThinArc::get_mut(&mut self.0) {
            cells[i] = Object::Cell(cell);
        }
    }

    /// The items, if this is their tuple's one handle, for its activation to
    /// let go of: each is to be left `None`.
    #[inline]
    pub(crate) fn owned(&mut self) -> Option<&mut [Object]> {
        ThinArc::get_mut(&mut self.0).map(|c| &mut **c)
    }

    /// Where the items are.
    #[cfg(feature = "jit")]
    pub(crate) fn items_addr(&self) -> usize {
        self.0.as_ptr() as usize
    }

    /// Another handle that holds no count of its own: it must be forgotten,
    /// never dropped, and not outlive this one.
    #[inline(always)]
    pub(crate) fn borrowed(&self) -> Self {
        // SAFETY: the caller's contract.
        unsafe { std::ptr::read(self) }
    }

    /// Visit the tuple itself, the one thing this handle holds.
    #[inline]
    pub(crate) fn traverse<V: crate::gc_trace::Visit + ?Sized>(&self, visit: &mut V) {
        if !self.is_empty() {
            visit.visit(&std::mem::ManuallyDrop::new(Object::Tuple(
                self.borrowed().0,
            )));
        }
    }
}

impl SpareCells {
    pub(crate) const fn new() -> Self {
        Self(std::cell::Cell::new(None))
    }

    /// Keep `cells`, all released, for the next such call, unless something
    /// else holds them.
    #[inline(always)]
    pub(crate) fn keep(&self, mut cells: Cells) {
        if cells.len() <= MAX_KEPT && cells.owned().is_some() {
            self.0.set(Some(cells));
        }
    }
}
