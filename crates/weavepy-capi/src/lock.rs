//! A lock for the bridge's tables, which only a thread with the GIL reads or
//! writes.
//!
//! Every crossing consults several of them, so what one costs shows in every
//! call into an extension; a system mutex takes and releases itself with
//! atomic instructions (and, on macOS, two library calls) for nothing. This
//! is the VM's own cell with a mutex's interface: a flag while the GIL is
//! what keeps threads apart, and a lock where nothing else does
//! (free-threading).

use weavepy_vm::sync::{RefCell, RefMut};

pub(crate) struct GilMutex<T>(RefCell<T>);

impl<T> GilMutex<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(RefCell::new(value))
    }

    /// The table: an error if this thread has it already.
    #[inline]
    pub(crate) fn lock(&self) -> Result<RefMut<'_, T>, ()> {
        self.0.try_borrow_mut().map_err(|_| ())
    }

    /// The table, if the GIL is all that keeps threads apart: for a few lines
    /// that call nothing and that nothing holds the table around.
    #[inline(always)]
    pub(crate) fn alone(&self) -> Option<*mut T> {
        (!weavepy_vm::gil::free_threading_enabled()).then(|| self.0.as_ptr())
    }
}
