//! Blocks that wait to be used again.
//!
//! The mirrors of numbers, short strings, dictionaries, and calls' tuples and
//! lists have one size each. One that C has let go of goes on a stack here,
//! and the next value of its kind takes it from there.

use weavepy_vm::sync::RefCell;

use crate::object::PyObject;

pub(crate) struct Stock {
    blocks: RefCell<Vec<usize>>,
    most: usize,
}

impl Stock {
    /// A stack of `most` blocks at the most.
    pub(crate) const fn new(most: usize) -> Self {
        Self {
            blocks: RefCell::new(Vec::new()),
            most,
        }
    }

    #[inline]
    pub(crate) fn pop(&self) -> Option<*mut PyObject> {
        // SAFETY: nothing runs while the view is held.
        let p = match unsafe { self.blocks.peek_mut() } {
            Some(blocks) => blocks.pop(),
            None => self.blocks.try_borrow_mut().ok()?.pop(),
        };
        p.map(|p| p as *mut PyObject)
    }

    /// Whether there's room for one more.
    #[inline]
    pub(crate) fn has_room(&self) -> bool {
        // (Memcheck sees a use of a block that was let go of only if it was
        // freed.)
        if cfg!(weavepy_memcheck) {
            return false;
        }
        // SAFETY: as in `pop`.
        match unsafe { self.blocks.peek() } {
            Some(blocks) => blocks.len() < self.most,
            None => self
                .blocks
                .try_borrow()
                .is_ok_and(|blocks| blocks.len() < self.most),
        }
    }

    /// Put `p` by: false if there's no room, and it has to be freed.
    #[inline]
    pub(crate) fn push(&self, p: *mut PyObject) -> bool {
        if cfg!(weavepy_memcheck) {
            return false;
        }
        let put = |blocks: &mut Vec<usize>| {
            let room = blocks.len() < self.most;
            if room {
                blocks.push(p as usize);
            }
            room
        };
        // SAFETY: as in `pop`; a stack that grows runs the allocator alone.
        match unsafe { self.blocks.peek_mut() } {
            Some(blocks) => put(blocks),
            None => self.blocks.try_borrow_mut().is_ok_and(|mut b| put(&mut b)),
        }
    }
}
