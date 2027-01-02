//! Blocks that wait to be used again.
//!
//! The mirrors of numbers, short strings, dictionaries, and calls' tuples and
//! lists have one size each. One that C has let go of goes on a stack here,
//! and the next value of its kind takes it from there.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::object::PyObject;

/// A stack of `MOST` blocks at the most.
///
/// Under the GIL its holder has the stack to itself. In the free-threaded
/// lane a thread that finds another at it does without.
pub(crate) struct Stock<const MOST: usize> {
    len: AtomicUsize,
    in_use: AtomicBool,
    blocks: [AtomicUsize; MOST],
}

impl<const MOST: usize> Stock<MOST> {
    // (For a static: the stack is never on a stack.)
    #[allow(clippy::large_stack_arrays)]
    pub(crate) const fn new() -> Self {
        Self {
            len: AtomicUsize::new(0),
            in_use: AtomicBool::new(false),
            blocks: [const { AtomicUsize::new(0) }; MOST],
        }
    }

    #[inline]
    pub(crate) fn pop(&self) -> Option<*mut PyObject> {
        if weavepy_vm::gil::free_threading_enabled() {
            return self.alone(Self::taken).flatten();
        }
        self.taken()
    }

    #[inline(always)]
    fn taken(&self) -> Option<*mut PyObject> {
        let at = self.len.load(Ordering::Relaxed).checked_sub(1)?;
        let p = self.blocks.get(at)?.load(Ordering::Relaxed);
        self.len.store(at, Ordering::Relaxed);
        Some(p as *mut PyObject)
    }

    /// Whether there's room for one more.
    #[inline]
    pub(crate) fn has_room(&self) -> bool {
        // (Memcheck sees a use of a block that was let go of only if it was
        // freed.)
        !cfg!(weavepy_memcheck) && self.len() < MOST
    }

    /// How many there are.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len.load(Ordering::Relaxed)
    }

    /// Put `p` by: false if there's no room, and it has to be freed.
    #[inline]
    pub(crate) fn push(&self, p: *mut PyObject) -> bool {
        if cfg!(weavepy_memcheck) {
            return false;
        }
        if weavepy_vm::gil::free_threading_enabled() {
            return self.alone(|s| s.put(p)) == Some(true);
        }
        self.put(p)
    }

    #[inline(always)]
    fn put(&self, p: *mut PyObject) -> bool {
        let at = self.len.load(Ordering::Relaxed);
        let Some(slot) = self.blocks.get(at) else {
            return false;
        };
        slot.store(p as usize, Ordering::Relaxed);
        self.len.store(at + 1, Ordering::Relaxed);
        true
    }

    /// What `f` gives, if no other thread is at the stack.
    #[cold]
    #[inline(never)]
    fn alone<R>(&self, f: impl FnOnce(&Self) -> R) -> Option<R> {
        if self.in_use.swap(true, Ordering::Acquire) {
            return None;
        }
        let r = f(self);
        self.in_use.store(false, Ordering::Release);
        Some(r)
    }
}
