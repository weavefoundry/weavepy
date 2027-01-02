//! `frame_jit` in a build without the `jit` feature: the names the
//! interpreter's own code mentions, where no frame has a native form.

use crate::sync::Rc;
use weavepy_compiler::CodeObject;

/// Never made.
pub(crate) enum Native {}

impl Native {
    pub(crate) fn need(&self) -> usize {
        match *self {}
    }
}

/// Never made: a pointer to one is null.
pub(crate) struct State {
    pub(crate) wait_pc: usize,
    pub(crate) wait_pending: Option<usize>,
}

/// Whether frames compile at all.
pub(crate) fn enabled() -> bool {
    false
}

/// Drop a function's replaced code, unless another thread may be reading it.
pub(crate) fn retire_code(code: Rc<CodeObject>) {
    if crate::sync::threads_started() {
        std::mem::forget(code);
    }
}
