//! Python-level recursion guard — RFC 0037 (WS1).
//!
//! WeavePy's evaluator is a recursive tree-walker: every Python call
//! activation (`run_until_yield_or_return`) maps onto a native (Rust)
//! stack frame. Without a guard, unbounded Python recursion overflows
//! the native stack and `abort()`s the process (the failure mode RFC
//! 0036 hit on `test_exceptions`).
//!
//! CPython instead raises `RecursionError` once Python call depth
//! crosses `sys.setrecursionlimit` (default 1000). The `weavepy-cli`
//! build reserves enough main-thread stack (8 MiB on Linux/macOS, an
//! explicit 64 MiB reserve on Windows) that the *limit* is reached well
//! before the native stack, so enforcing the limit here is what makes
//! deep recursion fail cleanly and uniformly across platforms.
//!
//! This module owns the process-wide limit (CPython's limit is global —
//! `setrecursionlimit` affects every thread) and a per-thread depth
//! counter, plus a small RAII [`Guard`] the dispatch loop holds so the
//! depth is restored on *every* exit path (return, yield, exception).
//!
//! ## Why we raise on *every* over-limit call
//!
//! CPython raises `RecursionError` on every activation attempted past the
//! limit; its "recursion headroom" is a count of how many times the error
//! machinery may itself recurse before a *fatal* abort — it is **not** a
//! block of extra frames a program may freely use. An earlier design here
//! tolerated 50 free frames once the limit was first exceeded, re-arming
//! the allowance whenever depth dipped back under the ceiling. That turns
//! a function which recurses in *both* its body and its `except` handler
//! (`test_exceptions.test_recursion_in_except_handler`) into an
//! exponential blowup: each partial unwind frees a frame the handler
//! immediately re-consumes, so the stack never actually drains. Raising at
//! the limit every time makes such teardown linear, exactly like CPython.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Default `sys.getrecursionlimit()`.
pub const DEFAULT_RECURSION_LIMIT: usize = 1000;

/// Analog of CPython's `Py_C_RECURSION_LIMIT` (10 000 on macOS/Linux in
/// 3.13; the frozen `_testcapi.Py_C_RECURSION_LIMIT` mirrors this value).
/// Raising `sys.setrecursionlimit` past it does not lift this ceiling:
/// native reentrant builtins (e.g. the C-flavoured `lru_cache` wrapper)
/// must still fail with `RecursionError` once activation depth crosses it,
/// exactly like CPython's C-stack guard
/// (test_functools `test_lru_recursion`).
pub const C_RECURSION_LIMIT: usize = 10_000;

/// Process-wide recursion limit.
static RECURSION_LIMIT: AtomicUsize = AtomicUsize::new(DEFAULT_RECURSION_LIMIT);

thread_local! {
    /// Live Python call depth on *this* thread.
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Current process-wide recursion limit (`sys.getrecursionlimit()`).
pub fn recursion_limit() -> usize {
    RECURSION_LIMIT.load(Ordering::Relaxed)
}

/// The recursion limit's address, for native code that reads it in line
/// where it would call [`recursion_limit`].
#[cfg(feature = "jit")]
pub(crate) fn recursion_limit_ptr() -> *const usize {
    RECURSION_LIMIT.as_ptr()
}

/// Live Python call depth on the calling thread.
pub fn current_depth() -> usize {
    DEPTH.with(|d| d.get())
}

/// Overwrite the calling thread's live depth — RFC 0066 WS4 only.
/// A greenlet switch parks the departing greenlet's whole native stack
/// (its activations keep their [`Guard`]s alive, un-dropped) and enters
/// the target's; the per-thread counter must follow, or depth from one
/// greenlet's stack would throttle another's. Restored symmetrically on
/// every switch, so guards stay balanced per stack.
pub(crate) fn set_depth(depth: usize) {
    DEPTH.with(|d| d.set(depth));
}

/// Set a new process-wide limit. Returns `Err(current_depth)` if the
/// requested limit isn't strictly above the calling thread's current
/// depth — CPython raises `RecursionError` in that case so a program
/// can't lower the limit out from under its own live stack.
pub fn set_limit(new_limit: usize) -> Result<(), usize> {
    let depth = current_depth();
    if new_limit <= depth {
        return Err(depth);
    }
    RECURSION_LIMIT.store(new_limit, Ordering::Relaxed);
    Ok(())
}

/// Result of attempting to enter one more activation.
#[derive(Debug)]
pub enum Enter {
    /// Proceed; the caller must hold the [`Guard`] for the activation.
    Ok(Guard),
    /// Limit exceeded — the caller should raise `RecursionError`.
    Overflow,
}

/// RAII handle that restores the per-thread depth on drop. Created only
/// when [`enter`] permits the activation, so the increment and the
/// decrement are always balanced.
#[derive(Debug)]
pub struct Guard {
    /// This thread's depth cell, resolved once at [`enter`]: the guard
    /// is dropped on the thread that created it (activations never
    /// migrate), so the drop needs no second thread-local lookup.
    depth: *const Cell<usize>,
}

impl Guard {
    /// The depth this activation runs at (1 for the outermost).
    #[inline]
    pub fn depth(&self) -> usize {
        // SAFETY: see the field doc.
        unsafe { &*self.depth }.get()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the cell is this thread's own thread-local, alive for
        // the thread; see the field doc.
        let d = unsafe { &*self.depth };
        d.set(d.get().saturating_sub(1));
    }
}

/// Whether the native stack is measured at an activation of this depth: at
/// every few, and at each in an unoptimized build, where one may take
/// 250 KiB, about half of what has to be left for the next.
#[inline(always)]
pub(crate) fn probes_at(depth: usize) -> bool {
    cfg!(debug_assertions) || depth.is_multiple_of(4)
}

/// Enter one Python activation. On [`Enter::Ok`] the returned [`Guard`]
/// must stay alive until the activation finishes; dropping it restores
/// the depth.
///
/// Returns [`Enter::Overflow`] — and rolls the (un-run) activation back —
/// whenever the new depth would exceed the limit, on *every* such call.
/// See the module docs for why there is no extra-frame headroom.
pub fn enter() -> Enter {
    enter_with(depth_cell())
}

/// This thread's depth cell, for callers that enter many activations
/// in a row on the same thread (see [`enter_with`]).
#[inline]
pub fn depth_cell() -> *const Cell<usize> {
    DEPTH.with(std::ptr::from_ref)
}

/// [`enter`] with the calling thread's [`depth_cell`] already in hand.
///
/// Not an `unsafe fn`: the only pointer any caller can supply is the one
/// [`depth_cell`] handed it, a thread-local alive for that thread's
/// lifetime, and the eval loop threads it through hot call paths where
/// an `unsafe` block per entry buys nothing.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[inline]
pub fn enter_with(cell: *const Cell<usize>) -> Enter {
    enter_under(cell, recursion_limit())
}

/// [`enter_with`] against `limit` rather than the process-wide limit.
#[inline(always)]
fn enter_under(cell: *const Cell<usize>, limit: usize) -> Enter {
    // SAFETY: this thread's own thread-local, alive for the thread (see
    // `enter_with`).
    let d = unsafe { &*cell };
    let n = d.get() + 1;
    if n > limit {
        return Enter::Overflow;
    }
    d.set(n);
    Enter::Ok(Guard { depth: cell })
}

/// Enter `n` activations at once without guards (the suspended levels
/// of a collapsed `yield from` chain, see
/// `Interpreter::core_send_collapse`): [`leave_n`] and [`Guard::adopt`]
/// give them back. `false`, with nothing entered, when the new depth
/// would exceed the limit.
#[inline]
pub(crate) fn enter_n(cell: *const Cell<usize>, n: usize) -> bool {
    // SAFETY: see `enter_with`.
    let d = unsafe { &*cell };
    let depth = d.get() + n;
    if depth > recursion_limit() {
        return false;
    }
    d.set(depth);
    true
}

/// Give back `n` activations [`enter_n`] entered.
#[inline]
pub(crate) fn leave_n(cell: *const Cell<usize>, n: usize) {
    // SAFETY: see `enter_with`.
    let d = unsafe { &*cell };
    d.set(d.get().saturating_sub(n));
}

impl Guard {
    /// A guard for one activation [`enter_n`] already entered.
    #[inline]
    pub(crate) fn adopt(cell: *const Cell<usize>) -> Guard {
        Guard { depth: cell }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_balances_across_guards() {
        assert_eq!(current_depth(), 0);
        {
            let _g = match enter() {
                Enter::Ok(g) => g,
                Enter::Overflow => panic!("unexpected overflow"),
            };
            assert_eq!(current_depth(), 1);
            {
                let _g2 = match enter() {
                    Enter::Ok(g) => g,
                    Enter::Overflow => panic!("unexpected overflow"),
                };
                assert_eq!(current_depth(), 2);
            }
            assert_eq!(current_depth(), 1);
        }
        assert_eq!(current_depth(), 0);
    }

    #[test]
    fn over_limit_raises_every_time_without_inflating_depth() {
        // A tiny limit, for this thread's activations only: the
        // process-wide limit is shared with the interpreters other tests
        // run concurrently, which a limit of 4 would break.
        let enter = || enter_under(depth_cell(), 4);

        let mut guards = Vec::new();
        for _ in 0..4 {
            match enter() {
                Enter::Ok(g) => guards.push(g),
                Enter::Overflow => panic!("should fit under the limit"),
            }
        }
        assert_eq!(current_depth(), 4);
        // Every breach past the limit overflows and leaves depth pinned at
        // the limit — no free "headroom" frames a recursing handler could
        // re-consume. This is what keeps `recurse_in_body_and_except`
        // teardown linear instead of exponential.
        for _ in 0..1000 {
            assert!(matches!(enter(), Enter::Overflow));
            assert_eq!(current_depth(), 4);
        }

        drop(guards);
        assert_eq!(current_depth(), 0);
    }
}
