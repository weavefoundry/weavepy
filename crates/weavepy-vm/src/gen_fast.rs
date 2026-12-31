//! Fast steps for simple generator bodies.
//!
//! Resuming a generator the ordinary way switches activations: the quiet
//! loop (or the core loop's inline resume) makes the generator's frame the
//! running one, runs to the next `yield`, and switches back, with the
//! bookkeeping every activation needs (pending-caller lists, recursion
//! guards, the dispatch loop's reload). For a body that only moves scalars
//! through locals and loops over ranges, lists, or other such generators,
//! that bookkeeping is most of the cost of each item.
//!
//! [`Interpreter::gen_fast_step`] runs such a body directly on its frame:
//! from the frame's pc (the sent value already on its stack) to the next
//! `yield`. It never raises and never runs Python code: an instruction it
//! can't finish that way (an overflow, a non-scalar operand, a `return`, an
//! instruction outside its set) ends the step *before* that instruction,
//! with the frame at an ordinary instruction boundary, and the caller
//! continues the resume in the general loop from there. A fast step is
//! therefore always a prefix of the ordinary run.
//!
//! A generator the step iterates in turn is stepped the same way
//! ([`Interpreter::gen_fast_next`]). If that inner step stops partway, the
//! inner generator is parked having consumed its sent value
//! ([`crate::Frame::sent_consumed`]), and the outer step stops before its
//! `FOR_ITER`, which the general loop then runs (resuming the inner one
//! without pushing another value).

use weavepy_compiler::{BinOpKind, CodeObject, CompareKind, OpCode, COMPARE_OP_TO_BOOL_FLAG};

use crate::object::{GeneratorState, Object, PyGenerator, PyIterator};
use crate::sync::Rc;
use crate::{FoldSink, Frame, Interpreter};

/// How a fast step ended.
pub(crate) enum GenStep {
    /// The body yielded this value; the frame is suspended past the yield.
    Yielded(Object),
    /// The body returned this value (a step that may finish the body).
    Returned(Object),
    /// The next instruction needs the general loop.
    Bail,
}

/// How a fast `next()` of a generator ended.
pub(crate) enum GenNext {
    Yielded(Object),
    /// The generator returned this value, and is finished.
    Exhausted(Object),
    /// Nothing happened: the generator is as it was.
    Declined,
    /// The generator consumed its sent value and advanced, then stopped
    /// short of a yield; it's parked for the general loop to continue.
    Partial,
}

/// `FOR_ITER`'s outcome in a fast step.
enum ForNext {
    Value(Object),
    Exhausted,
    Bail,
}

/// Nested fast steps this deep at least (see [`nest_ok`]).
const MAX_DEPTH: u8 = 8;

/// Nested fast steps at most this deep, the thread's stack permitting
/// (see [`nest_ok`]).
const MAX_DEEP: u8 = 96;

/// Whether a fast step may run `depth` deep in others: always to
/// [`MAX_DEPTH`], and on to [`MAX_DEEP`] while the thread's own stack has
/// room to spare. (A walk of a tree by recursive generators nests one
/// step a level. Where a level declined, the step above it bailed, and
/// so did every step above that: each value from below came up through
/// the general resume at every level, and a walk of a 1,023-node tree, 11
/// levels of generators, took 6.7 times CPython's instructions where a
/// walk of 511 nodes took 1.5.)
///
/// Past `MAX_DEPTH` the stack is measured at every eighth level (each
/// step nests one deeper than the one it's in), with room for the eight
/// from there.
#[inline(always)]
fn nest_ok(depth: u8) -> bool {
    depth <= MAX_DEPTH || (depth <= MAX_DEEP && ((depth - MAX_DEPTH) % 8 != 1 || nest_room()))
}

#[cold]
#[inline(never)]
fn nest_room() -> bool {
    // (On a greenlet's stack `remaining_stack` measures against the
    // thread's, so it says nothing there.)
    !crate::stdlib::greenlet_native::on_greenlet_stack()
        && stacker::remaining_stack().is_some_and(|r| r >= 1 << 20)
}

/// `gen_native_yield`'s stop for a release that queued a finalizer: the
/// frame is synced for the general loop, which runs it first.
#[cfg(feature = "jit")]
const MARKED_AT: usize = usize::MAX - 1;
/// [`Interpreter::gen_native_yield`]'s answer for native code a call
/// raised in: the error is the frame's pending raise
/// (`Frame::set_step_err`), for the general resume that takes the frame
/// next.
#[cfg(feature = "jit")]
const RAISED_AT: usize = usize::MAX - 2;

/// The instructions a fast step runs (see the module docs). The scan
/// also admits the generator prologue's `RETURN_GENERATOR` and the
/// implicit PEP 479 handler, which a resume or only an exception reaches.
fn op_supported(op: OpCode) -> bool {
    matches!(
        op,
        OpCode::Nop
            | OpCode::NotTaken
            | OpCode::Resume
            | OpCode::PopTop
            | OpCode::LoadFast
            | OpCode::LoadFastBorrow
            | OpCode::LoadFastCheck
            | OpCode::LoadFastLoadFast
            | OpCode::LoadFastBorrowLoadFastBorrow
            | OpCode::StoreFast
            | OpCode::LoadSmallInt
            | OpCode::LoadConst
            | OpCode::BinaryOp
            | OpCode::CompareOp
            | OpCode::ToBool
            | OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::JumpForward
            | OpCode::JumpBackward
            | OpCode::GetIter
            | OpCode::ForIter
            | OpCode::EndFor
            | OpCode::PopIter
            | OpCode::YieldValue
            | OpCode::ReturnValue
            | OpCode::ReturnGenerator
            | OpCode::StopIterationError
            | OpCode::CallIntrinsic1
            | OpCode::Reraise
            | OpCode::GetYieldFromIter
            | OpCode::Send
            | OpCode::EndSend
    )
}

/// The instructions a fast step leaves to the body's native form (see
/// `frame_jit`), whose lowering of them never switches in a fast step (its
/// helpers decline without a running activation; what a call raises there
/// becomes the frame's pending raise, see [`RAISED_AT`]): a body whose
/// steady state needs them takes fast steps once it's compiled.
fn op_native(code: &CodeObject, pc: usize) -> bool {
    let ins = code.instructions[pc];
    match ins.op {
        OpCode::BuildTuple => (1..=3).contains(&ins.arg),
        OpCode::UnaryOp => ins.arg <= 3,
        // (`h_raise` leaves a raise to the core loop untouched without a
        // running activation: the step stops there, and the general
        // resume raises. A cold check's `raise` kept whole bodies, or
        // their first resumes, off fast steps.)
        OpCode::RaiseVarargs => (1..=2).contains(&ins.arg),
        op => matches!(
            op,
            OpCode::LoadDeref
                | OpCode::BinarySubscr
                | OpCode::BinarySlice
                | OpCode::LoadAttr
                | OpCode::IsOp
                | OpCode::ContainsOp
                | OpCode::LoadGlobal
                | OpCode::BuildList
                | OpCode::CopyTop
                | OpCode::Swap
                | OpCode::PopJumpIfNone
                | OpCode::PopJumpIfNotNone
                // (An exact tuple's or list's items, or the step stops
                // there untouched: `for k, v in pairs: yield ...`.)
                | OpCode::UnpackSequence
                // (A leaf builtin's body, or an exact builtin type's pure
                // constructor, on the operands in place; a Python callee
                // stops the step there untouched. See
                // `frame_jit::step_call`.)
                | OpCode::Call
                | OpCode::PushNull
                // (A method's load for such a call: its helper runs no
                // code, and a builtin method's kernel runs in line.)
                | OpCode::LoadMethodAttr
        ),
    }
}

/// Native steps of one body that stopped partway, net of those that ran to
/// a yield, past which [`Interpreter::gen_native_next`] declines the body's
/// steps (a `for` loop over a generator whose body calls a Python
/// `__getitem__`: the loop's switched resume calls it, where each step
/// would stop at it and finish on the general path). One step in
/// [`STALL_RETRY`] past the limit runs again, and one that reaches a yield
/// starts the count over.
pub(crate) const STALL_LIMIT: u32 = 64;
const STALL_RETRY: u32 = 256;

/// [`code_ok`]'s verdicts (kept in the code's extension table).
const CODE_NO: u8 = 1;
const CODE_OK: u8 = 2;
/// Fast steps once the body is compiled (see [`op_native`]).
const CODE_NATIVE: u8 = 3;
/// The verdict's bits in the table's byte; the prologue's verdict (see
/// [`verdicts`]) sits above them.
const CODE_MASK: u8 = 0x0f;
const PROLOGUE_SHIFT: u32 = 4;
/// Beside the verdicts in the table's byte: nothing here ever steps the
/// body (its steady state is [`CODE_NO`], it has no `yield from` whose
/// delegate could step in its place, and it's no sequence walk), so a
/// resume declines on this bit alone (see
/// [`Interpreter::gen_native_next`]).
const NEVER_STEPS: u8 = 0x80;
/// Beside it: a body with no `yield from` and no sequence walk, whose
/// native steps are all that step it. One whose steps keep stopping at a
/// call they can't make (a Python callee in its loop, say) is then marked
/// [`NEVER_STEPS`] for good, its verdicts [`CODE_NO`] (see
/// [`note_call_stall`]).
const PLAIN_BODY: u8 = 0x40;
/// Beside them: the body has a relay loop a suspended generator may rest
/// in (see [`relay_scan`]; the loops themselves are in the table's
/// `gen_relay`), so a resume asks `Interpreter::gen_relay_chain`.
const RELAYS: u8 = 0x08;

/// A step of the body `code` (`ext` is its extension table) stopped at
/// `pc` with the rest left to the general resume: where that's a `CALL`, or
/// a `LOAD_ATTR` of a property whose getter takes an activation (unless
/// the eval breaker is `due`, which stops a step anywhere),
/// counted against [`STALL_LIMIT`], at which a [`PLAIN_BODY`] stops taking
/// steps altogether (every resume after declines on the verdict alone,
/// and its consumers take their resumes for a body nothing steps: a `for`
/// loop's lazy one, a pair loop's synchronous one). A stop anywhere else
/// (the eval breaker, a queued finalizer, a site not settled yet) is the
/// lean resume's to count, which keeps retrying.
#[cfg(feature = "jit")]
#[inline]
fn note_call_stall(code: &CodeObject, ext: &crate::CodeConstObjects, pc: u32, due: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    match code.instructions.get(pc as usize).map(|i| i.op) {
        Some(OpCode::Call) => {}
        Some(OpCode::LoadAttr) if !due && crate::property_site(ext, pc as usize) => {}
        _ => return,
    }
    let stalls = ext.gen_stalls.load(Relaxed);
    if stalls + 1 < STALL_LIMIT {
        ext.gen_stalls.store(stalls + 1, Relaxed);
    } else if ext.gen_fast.load(Relaxed) & PLAIN_BODY != 0 {
        ext.gen_fast
            .store(CODE_NO | (CODE_NO << PROLOGUE_SHIFT) | NEVER_STEPS, Relaxed);
    }
}

/// A fast step of a body with `yield from` stopped at a `SEND` whose
/// delegate isn't a sequence's or range's cursor (a generator, a
/// coroutine): the body's verdicts turn [`CODE_NO`], as they were before
/// fast steps took `SEND`, its other bits kept, so its resumes stop
/// trying steps its delegate's own paths serve.
#[cold]
fn no_send_steps(ext: &crate::CodeConstObjects) {
    use std::sync::atomic::Ordering::Relaxed;
    let v = ext.gen_fast.load(Relaxed);
    let flags = v & (NEVER_STEPS | PLAIN_BODY | RELAYS);
    ext.gen_fast
        .store(CODE_NO | (CODE_NO << PROLOGUE_SHIFT) | flags, Relaxed);
}

/// Whether nothing here ever steps `g`'s body (see [`NEVER_STEPS`]).
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn never_steps(g: &PyGenerator) -> bool {
    g.code_ref()
        .and_then(|code| crate::code_vm_ext_existing(code))
        .is_some_and(|ext| {
            ext.gen_fast.load(std::sync::atomic::Ordering::Relaxed) & NEVER_STEPS != 0
        })
}

/// Whether `code` is a plain generator whose steady state, everything a
/// resume can reach from a `yield`, is instructions a fast step runs
/// ([`CODE_OK`]), or runs once its native form does ([`CODE_NATIVE`])
/// (cached in the code's extension table). The prologue may hold others
/// (`range(n)` built before the loop): the first resume's step stops at
/// them, and the general loop runs them once.
#[inline(always)]
fn code_ok(code: &CodeObject) -> u8 {
    match crate::code_vm_ext(code) {
        Some(ext) => verdicts(code, ext) & CODE_MASK,
        None => CODE_NO,
    }
}

/// [`code_ok`]'s verdict for `code` (its extension table `ext`), with the
/// verdict for a body's first resume above it: everything that resume can
/// reach before its first `yield` is [`CODE_OK`] when a fast step runs all
/// of it, [`CODE_NATIVE`] when only its native form does, [`CODE_NO`] when
/// the step would stop partway (the general loop runs a prologue with a
/// call, say, once).
#[inline(always)]
fn verdicts(code: &CodeObject, ext: &crate::CodeConstObjects) -> u8 {
    match ext.gen_fast.load(std::sync::atomic::Ordering::Relaxed) {
        0 => code_ok_scan(code, ext),
        v => v & !(NEVER_STEPS | PLAIN_BODY | RELAYS),
    }
}

/// The sequence walk of `code`, if it is one (see
/// `Interpreter::gen_walk_step`): the pc `k` of a loop body
///
/// ```text
/// k     LOAD_FAST seq          v = seq[i]
/// k+1   LOAD_FAST i
/// k+2   BINARY_SUBSCR
/// k+3   STORE_FAST v
/// k+4   LOAD_FAST v            yield v
/// k+5   YIELD_VALUE
/// k+6   RESUME
/// k+7   POP_TOP
/// k+8   LOAD_FAST i            i += 1
/// k+9   LOAD_SMALL_INT 1
/// k+10  BINARY_OP +=
/// k+11  STORE_FAST i
/// k+12  JUMP_BACKWARD k
/// ```
///
/// over three distinct plain locals, the body's only `yield`
/// (`collections.abc.Sequence.__iter__`'s loop). Recorded in `ext` as
/// `k + 2`, or 1 for none, with [`WALK_FIRST`] when the body comes to the
/// loop by `i = 0` alone and [`WALK_END`] when an `IndexError` from the
/// read lands in `except IndexError: return` (see [`walk_ends_at`]).
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn walk_scan(code: &CodeObject, ext: &crate::CodeConstObjects) -> u32 {
    let ins = &code.instructions;
    let site = || {
        if !code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || code.is_iterable_coroutine
            || !code.cellvars.is_empty()
            || !code.freevars.is_empty()
        {
            return None;
        }
        let mut yields = ins
            .iter()
            .enumerate()
            .filter(|(_, i)| matches!(i.op, OpCode::YieldValue));
        let (at, _) = yields.next()?;
        if yields.next().is_some() {
            return None;
        }
        let k = at.checked_sub(5)?;
        let w = ins.get(k..k + 13)?;
        let (seq, i, v) = (w[0].arg, w[1].arg, w[3].arg);
        let load = |x: &weavepy_compiler::Instruction, n: u32| {
            matches!(x.op, OpCode::LoadFast | OpCode::LoadFastBorrow) && x.arg == n
        };
        let back = (k + 13).checked_sub(w[12].arg as usize)?;
        let shape = load(&w[0], seq)
            && load(&w[1], i)
            && w[2].op == OpCode::BinarySubscr
            && w[3].op == OpCode::StoreFast
            && load(&w[4], v)
            && w[6].op == OpCode::Resume
            && w[7].op == OpCode::PopTop
            && load(&w[8], i)
            && w[9].op == OpCode::LoadSmallInt
            && w[9].arg == 1
            && w[10].op == OpCode::BinaryOp
            && w[10].arg == (BinOpKind::Add as u32 | weavepy_compiler::BINARY_OP_INPLACE_FLAG)
            && w[11].op == OpCode::StoreFast
            && w[11].arg == i
            && w[12].op == OpCode::JumpBackward
            && back <= k
            && ins[back..k].iter().all(|x| x.op == OpCode::Nop);
        let n = code.varnames.len() as u32;
        if !(shape && seq != i && seq != v && i != v && seq < n && i < n && v < n && k < 0xfff0) {
            return None;
        }
        // `RETURN_GENERATOR; POP_TOP; RESUME; i = 0`, then the loop.
        let first = k >= 5
            && ins[0].op == OpCode::ReturnGenerator
            && ins[1].op == OpCode::PopTop
            && ins[2].op == OpCode::Resume
            && ins[3].op == OpCode::LoadSmallInt
            && ins[3].arg == 0
            && ins[4].op == OpCode::StoreFast
            && ins[4].arg == i
            && ins[5..k].iter().all(|x| x.op == OpCode::Nop);
        let mut walk = k as u32 + 2;
        if first {
            walk |= WALK_FIRST;
        }
        if walk_ends_at(code, ext, k + 2) {
            walk |= WALK_END;
        }
        Some(walk)
    };
    let walk = site().or_else(|| for_walk_scan(code, ext)).unwrap_or(1);
    ext.gen_walk
        .store(walk, std::sync::atomic::Ordering::Relaxed);
    walk
}

/// The `for` walk of `code`, if it is one (see
/// `Interpreter::gen_for_walk_step`): the pc `k` of a loop
///
/// ```text
/// k     FOR_ITER end           for v in it:
/// k+1   STORE_FAST_LOAD_FAST   v, v      yield v
/// k+2   YIELD_VALUE
/// k+3   RESUME
/// k+4   POP_TOP
/// k+5   JUMP_BACKWARD k
/// end   END_FOR; POP_ITER; LOAD_CONST None; RETURN_VALUE
/// ```
///
/// (or `STORE_FAST v; LOAD_FAST v` in the fused instruction's place), the
/// body's only `yield` over a plain local, with nothing after the loop but
/// the return of `None` (`def __iter__(self): for x in self.items: yield
/// x`). Recorded as the resume pc `r` (`k + 3` or `k + 4`) plus 2, with
/// [`WALK_FOR`].
#[cfg(feature = "jit")]
fn for_walk_scan(code: &CodeObject, ext: &crate::CodeConstObjects) -> Option<u32> {
    let ins = &code.instructions;
    if !code.is_generator
        || code.is_coroutine
        || code.is_async_generator
        || code.is_iterable_coroutine
        || !code.cellvars.is_empty()
        || !code.freevars.is_empty()
    {
        return None;
    }
    let mut yields = ins
        .iter()
        .enumerate()
        .filter(|(_, i)| matches!(i.op, OpCode::YieldValue));
    let (at, _) = yields.next()?;
    if yields.next().is_some() {
        return None;
    }
    let load = |x: &weavepy_compiler::Instruction, n: u32| {
        matches!(x.op, OpCode::LoadFast | OpCode::LoadFastBorrow) && x.arg == n
    };
    let (k, v) = match ins.get(at.checked_sub(1)?)? {
        x if x.op == OpCode::StoreFastLoadFast && x.arg >> 4 == x.arg & 15 => {
            (at.checked_sub(2)?, x.arg & 15)
        }
        x if load(x, x.arg) && at >= 3 => {
            let s = ins[at - 2];
            if s.op != OpCode::StoreFast || s.arg != x.arg {
                return None;
            }
            (at - 3, x.arg)
        }
        _ => return None,
    };
    let jb = at + 3;
    let w = ins.get(at..jb + 5)?;
    let end = jb + 1;
    let target = k + 1 + ins[k].arg as usize;
    let shape = ins[k].op == OpCode::ForIter
        && w[1].op == OpCode::Resume
        && w[2].op == OpCode::PopTop
        && w[3].op == OpCode::JumpBackward
        && (jb + 1).checked_sub(w[3].arg as usize) == Some(k)
        && (end..=end + 2).contains(&target)
        && w[4].op == OpCode::EndFor
        && w[5].op == OpCode::PopIter
        && w[6].op == OpCode::LoadConst
        && w[7].op == OpCode::ReturnValue
        && (v as usize) < code.varnames.len()
        && at + 1 < 0xfff0;
    let none = matches!(ext.objects.get(w[6].arg as usize), Some(Object::None));
    // A body whose walk starts at once over a parameter (`RETURN_GENERATOR;
    // POP_TOP; RESUME; LOAD_FAST t; GET_ITER` up to the loop), whose first
    // step `Interpreter::gen_for_walk_first` takes.
    let first = k >= 5
        && ins[k - 5].op == OpCode::ReturnGenerator
        && ins[k - 4].op == OpCode::PopTop
        && ins[k - 3].op == OpCode::Resume
        && matches!(ins[k - 2].op, OpCode::LoadFast | OpCode::LoadFastBorrow)
        && (ins[k - 2].arg as usize) < (code.arg_count as usize)
        && ins[k - 1].op == OpCode::GetIter;
    (shape && none).then_some(((at + 1) as u32 + 2) | WALK_FOR | if first { WALK_FIRST } else { 0 })
}

/// [`CodeConstObjects::gen_relay`] of a body with no relay loop.
///
/// [`CodeConstObjects::gen_relay`]: crate::CodeConstObjects::gen_relay
#[cfg(feature = "jit")]
const RELAY_NONE: u64 = 0xffff;

/// The loop variable of the relay loop whose `yield` is at `at` of `ins`,
/// if that's what the `yield` is: one of
///
/// ```text
/// k     FOR_ITER
/// k+1   STORE_FAST_LOAD_FAST v, v      (or STORE_FAST v; LOAD_FAST v)
/// at    YIELD_VALUE
/// at+1  RESUME
/// at+2  POP_TOP
/// at+3  JUMP_BACKWARD k
/// ```
///
/// (`for x in it: yield x`, with anything before and after it: a tree's
/// `for x in self.left: yield x`, a flattening loop's inner one).
#[cfg(feature = "jit")]
fn relay_at(ins: &[weavepy_compiler::Instruction], at: usize) -> Option<u32> {
    let named = ins.get(at.checked_sub(1)?)?;
    let (k, v) = match named.op {
        OpCode::StoreFastLoadFast if named.arg >> 4 == named.arg & 15 => {
            (at.checked_sub(2)?, named.arg & 15)
        }
        OpCode::LoadFast | OpCode::LoadFastBorrow => {
            let s = ins.get(at.checked_sub(2)?)?;
            if s.op != OpCode::StoreFast || s.arg != named.arg {
                return None;
            }
            (at.checked_sub(3)?, named.arg)
        }
        _ => return None,
    };
    let w = ins.get(at..at + 4)?;
    (ins[k].op == OpCode::ForIter
        && w[0].op == OpCode::YieldValue
        && w[1].op == OpCode::Resume
        && w[2].op == OpCode::PopTop
        && w[3].op == OpCode::JumpBackward
        && (at + 4).checked_sub(w[3].arg as usize) == Some(k))
    .then_some(v)
}

/// Scan `code` for its relay loops (see [`relay_at`]) and record where a
/// generator suspended in one rests (the pc after the `yield`), for
/// [`Interpreter::gen_relay_chain`]: the first four, 16 bits each, or
/// [`RELAY_NONE`].
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn relay_scan(code: &CodeObject, ext: &crate::CodeConstObjects) -> u64 {
    let ins = &code.instructions;
    let mut m = 0u64;
    let mut n = 0;
    if code.is_generator
        && !code.is_coroutine
        && !code.is_async_generator
        && !code.is_iterable_coroutine
    {
        for (at, i) in ins.iter().enumerate() {
            if n == 4 || at + 1 >= 0xfff0 {
                break;
            }
            if i.op == OpCode::YieldValue
                && relay_at(ins, at).is_some_and(|v| (v as usize) < code.varnames.len())
            {
                m |= ((at + 1) as u64) << (16 * n);
                n += 1;
            }
        }
    }
    let m = if m == 0 { RELAY_NONE } else { m };
    ext.gen_relay.store(m, std::sync::atomic::Ordering::Relaxed);
    m
}

/// How many times a generator may be found resting in a relay loop over
/// something that isn't a generator before the loop is dropped from its
/// code's [`CodeConstObjects::gen_relay`] (see [`relay_miss`]).
///
/// [`CodeConstObjects::gen_relay`]: crate::CodeConstObjects::gen_relay
#[cfg(feature = "jit")]
const RELAY_MISSES: u32 = 32;

/// A generator rests at `pc`, a relay loop of the code `ext` describes,
/// over something that isn't a generator (`for i in range(n): yield i`
/// has the shape too): past [`RELAY_MISSES`] the loop is dropped from the
/// code's relay loops, and its resumes stop asking (each ask costs a call
/// and the walk down to the iterator).
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn relay_miss(ext: &crate::CodeConstObjects, pc: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let relay = ext.gen_relay.load(Relaxed);
    let Some(i) = (0..4).find(|&i| (relay >> (16 * i)) & 0xffff == pc as u64) else {
        return;
    };
    let misses = ext.gen_relay_miss.load(Relaxed);
    let n = (misses >> (8 * i)) & 0xff;
    if n + 1 < RELAY_MISSES {
        ext.gen_relay_miss.store(misses + (1 << (8 * i)), Relaxed);
        return;
    }
    let left = relay & !(0xffff << (16 * i));
    if left == 0 {
        ext.gen_relay.store(RELAY_NONE, Relaxed);
        ext.gen_fast.fetch_and(!RELAYS, Relaxed);
    } else {
        ext.gen_relay.store(left, Relaxed);
    }
}

/// Whether `pc` is one of the resting places `relay` holds (see
/// [`relay_scan`]).
#[cfg(feature = "jit")]
#[inline(always)]
fn relay_pc(relay: u64, pc: usize) -> bool {
    let p = pc as u64;
    p.wrapping_sub(1) < 0xffef
        && (relay & 0xffff == p
            || (relay >> 16) & 0xffff == p
            || (relay >> 32) & 0xffff == p
            || relay >> 48 == p)
}

/// [`walk_scan`]'s flags, above the walk's pc. (`WALK_FIRST` of a `for`
/// walk: its body's prologue only makes a parameter's iterator.)
#[cfg(feature = "jit")]
const WALK_FIRST: u32 = 1 << 16;
#[cfg(feature = "jit")]
const WALK_END: u32 = 1 << 17;
/// A `for` walk (see [`for_walk_scan`]), not an index walk.
#[cfg(feature = "jit")]
const WALK_FOR: u32 = 1 << 18;

/// Whether an `IndexError` raised at `pc` of `code` (with nothing on the
/// stack) only ends the generator: its handler is `except IndexError:
/// return`,
///
/// ```text
/// h     PUSH_EXC_INFO
/// h+1   LOAD_GLOBAL IndexError
/// h+2   CHECK_EXC_MATCH
/// h+3   POP_JUMP_IF_FALSE
/// h+4   NOT_TAKEN
/// h+5   POP_TOP
/// h+6   POP_EXCEPT
/// h+7   LOAD_CONST None
/// h+8   RETURN_VALUE
/// ```
///
/// (The name must still resolve to the builtin class when a walk ends:
/// see `Interpreter::walk_catches`.)
#[cfg(feature = "jit")]
fn walk_ends_at(code: &CodeObject, ext: &crate::CodeConstObjects, pc: usize) -> bool {
    let Some(entry) = code
        .exception_table
        .iter()
        .find(|h| pc as u32 >= h.start && (pc as u32) < h.end)
    else {
        return false;
    };
    if entry.depth != 0 || entry.push_lasti {
        return false;
    }
    let h = entry.handler as usize;
    let Some(w) = code.instructions.get(h..h + 9) else {
        return false;
    };
    w[0].op == OpCode::PushExcInfo
        && w[1].op == OpCode::LoadGlobal
        && code
            .names
            .get(w[1].arg as usize)
            .is_some_and(|n| n.as_str() == "IndexError")
        && w[2].op == OpCode::CheckExcMatch
        && w[3].op == OpCode::PopJumpIfFalse
        && w[4].op == OpCode::NotTaken
        && w[5].op == OpCode::PopTop
        && w[6].op == OpCode::PopExcept
        && w[7].op == OpCode::LoadConst
        && matches!(ext.objects.get(w[7].arg as usize), Some(Object::None))
        && w[8].op == OpCode::ReturnValue
}

/// `PyGenerator::armed` for a generator whose next resume runs its body's
/// native code, and, plus the walk's local, for one in a `for` walk.
#[cfg(feature = "jit")]
pub(crate) const ARMED_RUN: u8 = 1;
#[cfg(feature = "jit")]
pub(crate) const ARMED_WALK: u8 = 2;
/// [`ARMED_RUN`] for a body no step runs (it calls): its native code runs
/// lazily (see `frame_jit::lazy_armed_resume`).
#[cfg(feature = "jit")]
pub(crate) const ARMED_LAZY: u8 = u8::MAX;
/// [`ARMED_RUN`] for a generator not yet started, armed as it was made
/// (see `Interpreter::arm_fresh`): its frame is as its call left it, and
/// its body's first resume has run clean from there before (the code's
/// `gen_fresh` note), so this one's is [`Interpreter::gen_armed_run`]'s.
#[cfg(feature = "jit")]
pub(crate) const ARMED_FRESH: u8 = u8::MAX - 1;
/// Resting in a `yield from` over a native iterator (a list's, a tuple's,
/// a range's): the next resume is the iterator's next item, the frame
/// untouched (see [`Interpreter::gen_armed_yf`]), or, at the iterator's
/// end, the body's native code as [`ARMED_RUN`]'s.
pub(crate) const ARMED_YF: u8 = u8::MAX - 2;

/// The local a loop of `code` whose body is `yield x` alone, suspended at
/// `r`, stores its items in. (The fused store-and-load's two names are the
/// same.)
#[cfg(feature = "jit")]
#[inline(always)]
fn walk_local(code: &CodeObject, r: usize) -> usize {
    let named = code.instructions[r - 2];
    (if named.op == OpCode::StoreFastLoadFast {
        named.arg & 15
    } else {
        named.arg
    }) as usize
}

/// What [`Interpreter::gen_walk_step`] came to.
#[cfg(feature = "jit")]
enum Walk {
    /// The next item, the frame suspended at the walk's `yield`.
    Item(Object),
    /// The sequence's end, which only finishes the generator (nothing
    /// touched: the caller retires it).
    End,
    /// Neither, nothing touched.
    No,
}

/// Whether the resumes of `g`'s body are the lazy one's to take (see
/// `frame_jit::lazy_gen_resume`): no step runs it, or its steps keep
/// stopping partway.
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn runs_lazily(ext: &crate::CodeConstObjects) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    ext.gen_fast.load(Relaxed) & NEVER_STEPS != 0 || ext.gen_stalls.load(Relaxed) >= STALL_LIMIT
}

/// Whether a generator suspended at `pc` of the code `ext` describes has
/// resumed there by its native code and come to a `yield` or `return`
/// (see `Interpreter::gen_native_next`): what that resume checked of the
/// code and the pc alone holds for every later one. The table keeps four
/// such pcs (a body with more resume points takes the long path at the
/// others), and none past 16 bits.
#[cfg(feature = "jit")]
#[inline(always)]
fn lean_pc(ext: &crate::CodeConstObjects, pc: usize) -> bool {
    let m = ext.gen_lean.load(std::sync::atomic::Ordering::Relaxed);
    let p = pc as u64;
    m != 0
        && p.wrapping_sub(1) < 0xffff
        && (m & 0xffff == p || (m >> 16) & 0xffff == p || (m >> 32) & 0xffff == p || m >> 48 == p)
}

/// Note a clean resume at `pc` (see [`lean_pc`]), or (`on` false) take
/// the note back.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn note_lean_pc(ext: &crate::CodeConstObjects, pc: usize, on: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    let p = pc as u64;
    if p.wrapping_sub(1) >= 0xffff {
        return;
    }
    let mut m = ext.gen_lean.load(Relaxed);
    let slot = |m: u64, i: u32| (m >> (16 * i)) & 0xffff;
    let held = (0..4).find(|&i| slot(m, i) == p);
    match (on, held) {
        (true, Some(_)) | (false, None) => return,
        (false, Some(i)) => m &= !(0xffff << (16 * i)),
        (true, None) => {
            // (A free slot, else the one the pc's low bits pick.)
            let i = (0..4).find(|&i| slot(m, i) == 0).unwrap_or(pc as u32 & 3);
            m = (m & !(0xffff << (16 * i))) | (p << (16 * i));
        }
    }
    ext.gen_lean.store(m, Relaxed);
}

/// Whether a fast step may run `g`'s body at all (see [`code_ok`]).
#[inline(always)]
pub(crate) fn steps_body(g: &PyGenerator) -> bool {
    g.code_ref().is_some_and(|code| code_ok(code) != CODE_NO)
}

/// Whether a fast step may run `g`'s body at all (see [`code_ok`]), and
/// `g` isn't a collapsed chain's level (see `Interpreter::gen_fast_next`).
#[inline(always)]
pub(crate) fn may_step(g: &PyGenerator) -> bool {
    g.chain.get() == 0 && steps_body(g)
}

/// [`code_ok`]'s first verdict for a code object, remembered in its
/// extension table.
#[cold]
#[inline(never)]
fn code_ok_scan(code: &CodeObject, ext: &crate::CodeConstObjects) -> u8 {
    use std::sync::atomic::Ordering;
    let shape = code.is_generator
        && !code.is_coroutine
        && !code.is_async_generator
        && code.cellvars.is_empty()
        && in_bounds(code, ext.objects.len());
    let verdict = |starts: &[usize], stop_at_yield: bool| {
        if !shape {
            CODE_NO
        } else if code.freevars.is_empty() && reach_supported(code, starts, false, stop_at_yield) {
            CODE_OK
        } else if cfg!(feature = "jit") && reach_supported(code, starts, true, stop_at_yield) {
            CODE_NATIVE
        } else {
            CODE_NO
        }
    };
    let instrs = &code.instructions;
    let resumes: Vec<usize> = (0..instrs.len())
        .filter(|&p| instrs[p].op == OpCode::YieldValue)
        .map(|p| p + 1)
        .collect();
    let v = verdict(&resumes, false);
    // A fresh generator starts past its `RETURN_GENERATOR`.
    let start = instrs.iter().position(|i| i.op == OpCode::ReturnGenerator);
    let first = match (v, start) {
        (CODE_NO, _) | (_, None) => CODE_NO,
        (_, Some(at)) => verdict(&[at + 1], true),
    };
    let v = v | (first << PROLOGUE_SHIFT);
    #[cfg(feature = "jit")]
    let walks = match ext.gen_walk.load(Ordering::Relaxed) {
        0 => walk_scan(code, ext),
        walk => walk,
    } > 1;
    #[cfg(not(feature = "jit"))]
    let walks = false;
    let plain = !walks && !instrs.iter().any(|i| i.op == OpCode::Send);
    let flags = match (plain, v & CODE_MASK == CODE_NO) {
        (true, true) => NEVER_STEPS,
        (true, false) => PLAIN_BODY,
        (false, _) => 0,
    };
    #[cfg(feature = "jit")]
    let flags = if flags != NEVER_STEPS && relay_scan(code, ext) != RELAY_NONE {
        flags | RELAYS
    } else {
        flags
    };
    ext.gen_fast.store(v | flags, Ordering::Relaxed);
    v
}

/// Whether every instruction a run from one of `starts` reaches (with
/// `stop_at_yield`, before a `yield`) is one a fast step runs (jump
/// targets are in range: see [`in_bounds`]), or with `native`, one its
/// native form runs (see [`op_native`]).
fn reach_supported(code: &CodeObject, starts: &[usize], native: bool, stop_at_yield: bool) -> bool {
    let instrs = &code.instructions;
    let n = instrs.len();
    let mut seen = vec![false; n];
    let mut work = starts.to_vec();
    while let Some(p) = work.pop() {
        if p >= n || std::mem::replace(&mut seen[p], true) {
            continue;
        }
        let ins = instrs[p];
        if !op_supported(ins.op) && !(native && op_native(code, p)) {
            return false;
        }
        // (`yield from f()` delegates to what a call made, a generator
        // nearly always, whose steps are the general loop's: only a
        // loaded operand's delegation, `yield from xs`, steps here.)
        if ins.op == OpCode::GetYieldFromIter
            && p > 0
            && matches!(
                instrs[p - 1].op,
                OpCode::Call | OpCode::CallKw | OpCode::CallEx
            )
        {
            return false;
        }
        let arg = ins.arg as usize;
        match ins.op {
            OpCode::ReturnValue | OpCode::Reraise | OpCode::RaiseVarargs => {}
            OpCode::YieldValue if stop_at_yield => {}
            OpCode::JumpForward => work.push(p + 1 + arg),
            OpCode::JumpBackward => work.push((p + 1).saturating_sub(arg)),
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::ForIter
            | OpCode::Send => {
                work.push(p + 1);
                work.push(p + 1 + arg);
            }
            _ => work.push(p + 1),
        }
    }
    true
}

/// Whether every jump, local and constant `code`'s instructions name is
/// in range, and the last instruction can't fall through: the step then
/// reads instructions, locals and constants without per-use checks.
fn in_bounds(code: &CodeObject, nconsts: usize) -> bool {
    let instrs = &code.instructions;
    let (n, nvars) = (instrs.len(), code.varnames.len());
    let terminal = |op| {
        matches!(
            op,
            OpCode::ReturnValue | OpCode::Reraise | OpCode::JumpBackward | OpCode::JumpForward
        )
    };
    if instrs.last().is_none_or(|i| !terminal(i.op)) {
        return false;
    }
    instrs.iter().enumerate().all(|(p, i)| {
        let arg = i.arg as usize;
        match i.op {
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::JumpForward
            | OpCode::ForIter
            | OpCode::Send => p + 1 + arg < n,
            OpCode::LoadFast
            | OpCode::LoadFastBorrow
            | OpCode::LoadFastCheck
            | OpCode::StoreFast => arg < nvars,
            OpCode::LoadFastLoadFast | OpCode::LoadFastBorrowLoadFastBorrow => {
                arg >> 4 < nvars && arg & 15 < nvars
            }
            OpCode::LoadConst => arg < nconsts,
            _ => true,
        }
    })
}

/// A machine scalar: its release owes nothing.
#[inline(always)]
fn scalar(v: &Object) -> bool {
    matches!(
        v,
        Object::Int(_) | Object::Float(_) | Object::Bool(_) | Object::None
    )
}

/// A value's copy for the operand stack: scalars inline, anything else a
/// new reference.
#[inline(always)]
fn copy(v: &Object) -> Object {
    match v {
        Object::Int(x) => Object::Int(*x),
        Object::Float(x) => Object::Float(*x),
        Object::Bool(x) => Object::Bool(*x),
        Object::None => Object::None,
        other => crate::clone_hot(other),
    }
}

/// The result of `a <kind> b` for machine scalars, when it can't raise or
/// leave the machine range.
#[inline(always)]
fn scalar_binop(kind: BinOpKind, a: &Object, b: &Object) -> Option<Object> {
    Some(match (a, b) {
        (Object::Int(a), Object::Int(b)) => {
            let (a, b) = (*a, *b);
            Object::Int(match kind {
                BinOpKind::Add => a.checked_add(b)?,
                BinOpKind::Sub => a.checked_sub(b)?,
                BinOpKind::Mult => a.checked_mul(b)?,
                BinOpKind::BitAnd => a & b,
                BinOpKind::BitOr => a | b,
                BinOpKind::BitXor => a ^ b,
                BinOpKind::FloorDiv if b != 0 && !(a == i64::MIN && b == -1) => {
                    a.div_euclid(b) - i64::from(b < 0 && a.rem_euclid(b) != 0)
                }
                BinOpKind::Mod if b != 0 => {
                    let r = a.checked_rem(b)?;
                    if r != 0 && (r < 0) != (b < 0) {
                        r + b
                    } else {
                        r
                    }
                }
                BinOpKind::RShift if (0..64).contains(&b) => a >> b,
                BinOpKind::LShift if (0..63).contains(&b) => {
                    let r = a.checked_shl(b as u32)?;
                    if r >> b != a {
                        return None;
                    }
                    r
                }
                _ => return None,
            })
        }
        (Object::Float(_) | Object::Int(_), Object::Float(_) | Object::Int(_)) => {
            let f = |o: &Object| match o {
                Object::Float(x) => Some(*x),
                // Exactly representable ints only (Python converts exactly
                // or raises for huge ones; both stay on the general path).
                Object::Int(i) if i.unsigned_abs() < (1 << 53) => Some(*i as f64),
                _ => None,
            };
            let (a, b) = (f(a)?, f(b)?);
            Object::Float(match kind {
                BinOpKind::Add => a + b,
                BinOpKind::Sub => a - b,
                BinOpKind::Mult => a * b,
                BinOpKind::Div if b != 0.0 => a / b,
                _ => return None,
            })
        }
        _ => return None,
    })
}

/// `a <kind> b` for machine scalars (NaN and mixed shapes decline).
#[inline(always)]
fn scalar_compare(kind: CompareKind, a: &Object, b: &Object) -> Option<bool> {
    let ord = match (a, b) {
        (Object::Int(a), Object::Int(b)) => a.cmp(b),
        (Object::Float(a), Object::Float(b)) => a.partial_cmp(b)?,
        _ => return None,
    };
    Some(match kind {
        CompareKind::Lt => ord.is_lt(),
        CompareKind::LtE => ord.is_le(),
        CompareKind::Eq => ord.is_eq(),
        CompareKind::NotEq => ord.is_ne(),
        CompareKind::Gt => ord.is_gt(),
        CompareKind::GtE => ord.is_ge(),
    })
}

/// The truth of a scalar (`None` for anything else).
#[inline(always)]
pub(crate) fn scalar_truth(v: &Object) -> Option<bool> {
    Some(match v {
        Object::Bool(b) => *b,
        Object::Int(i) => *i != 0,
        Object::None => false,
        _ => return None,
    })
}

/// A `SEND` of `None` to `c`, a `yield from`'s native iterator:
/// `Some(Some(item))` its next item, `Some(None)` its end (where that frees
/// nothing), `None` for the general path (a step that runs code, or a
/// list's end, which detaches the list and may free a subclass's owner).
/// Nothing here runs code.
#[inline]
pub(crate) fn send_iter_step(c: &Rc<crate::sync::RefCell<PyIterator>>) -> Option<Option<Object>> {
    let mut it = c.try_borrow_mut().ok()?;
    // A plain dict's entries, the dict unchanged: the checked step's item,
    // or its end (see `PyIterator::dict_step_quiet`).
    if matches!(&*it, PyIterator::DictKeys { .. }) {
        return it.dict_step_quiet(true);
    }
    match &mut *it {
        PyIterator::Range { .. } | PyIterator::Tuple { .. } => Some(it.next_value()),
        PyIterator::List { items, index, .. } => {
            let v = items.try_borrow().ok()?.get(*index).cloned()?;
            *index += 1;
            Some(Some(v))
        }
        // (A set's, a string's, an `enumerate`'s, ...)
        _ => {
            drop(it);
            crate::seqiter::cursor_step(c)
        }
    }
}

/// [`send_iter_step`] for a whole run: the remaining items of a range,
/// tuple or list iterator (up to a bound) appended to `out`, the cursor
/// left past them, for a `yield from` whose every yield a collecting
/// consumer would take. `false`, nothing taken, for any other iterator.
pub(crate) fn send_iter_drain(
    it: &Rc<crate::sync::RefCell<PyIterator>>,
    out: &mut Vec<Object>,
) -> bool {
    const MAX: usize = 1 << 16;
    let Ok(mut it) = it.try_borrow_mut() else {
        return false;
    };
    // (A plain dict's entries, as `send_iter_step` takes them one by one.)
    if matches!(&*it, PyIterator::DictKeys { .. }) {
        let mut n = 0;
        while n < MAX {
            match it.dict_step_quiet(false) {
                Some(Some(k)) => out.push(k),
                _ => break,
            }
            n += 1;
        }
        return n > 0;
    }
    match &mut *it {
        PyIterator::Tuple { items, index } => {
            let rest = items.get(*index..).unwrap_or(&[]);
            let rest = &rest[..rest.len().min(MAX)];
            out.extend_from_slice(rest);
            *index += rest.len();
        }
        PyIterator::List {
            items,
            index,
            owner: None,
        } => {
            let Ok(v) = items.try_borrow() else {
                return false;
            };
            let rest = v.get(*index..).unwrap_or(&[]);
            let rest = &rest[..rest.len().min(MAX)];
            out.extend_from_slice(rest);
            *index += rest.len();
        }
        PyIterator::Range {
            current,
            stop,
            step,
        } if *step > 0 => {
            let mut n = 0;
            while *current < *stop && n < MAX {
                out.push(Object::Int(*current));
                *current = current.wrapping_add(*step);
                n += 1;
            }
        }
        _ => return false,
    }
    true
}

/// How deep a chain of `yield from` delegations steps directly (see
/// `Interpreter::gen_chain_step`).
#[cfg(feature = "jit")]
const CHAIN_LEVELS: u8 = 8;

/// A generator resting in a relay loop, held running while the generator
/// the loop iterates runs (see [`Interpreter::relay_hold`]): its frame's
/// box (owned), the loop's name in its locals, and whether the inner
/// generator's end is its own.
#[cfg(feature = "jit")]
pub(crate) struct RelayHeld {
    pub(crate) g: *const Rc<PyGenerator>,
    pub(crate) frame: *mut Frame,
    pub(crate) slot: *mut Object,
    ends: bool,
}

/// The `FOR_ITER` of the relay loop that `frame` rests in (see
/// [`relay_at`]: the pc after its `YIELD_VALUE`).
#[cfg(feature = "jit")]
pub(crate) fn relay_for(frame: &Frame) -> usize {
    let r = frame.pc as usize;
    r + 3 - frame.code.instructions[r + 2].arg as usize
}

/// What [`Interpreter::relay_level`] finds of a generator.
#[cfg(feature = "jit")]
enum Relay<'a> {
    /// Not resting in a relay loop over a generator, or with state of its
    /// own.
    No,
    /// Resting in one over a generator no fast step runs (see
    /// [`NEVER_STEPS`]): that generator.
    Never(*const Rc<PyGenerator>),
    /// Resting in one: its state, the inner generator, the loop's name in
    /// its locals, and whether the inner generator's end is its own (a
    /// whole-body loop's exit only returns `None`).
    Level {
        state: &'a mut GeneratorState,
        inner: *const Rc<PyGenerator>,
        slot: *mut Object,
        ends: bool,
    },
}

impl Interpreter {
    /// Whether `frame`, a suspended generator's (whose code's extension
    /// table is `ext`), may take fast steps: a body a fast step runs (see
    /// [`code_ok`]; with `first`, from its start: see [`verdicts`]) that
    /// the general machinery holds no extra state for (no Python-visible
    /// frame, no saved exception state, no parked native activation).
    #[inline(always)]
    fn gen_fast_ok(frame: &Frame, ext: &crate::CodeConstObjects, first: bool) -> bool {
        use std::sync::atomic::Ordering;
        let v = verdicts(&frame.code, ext);
        let steady = v & CODE_MASK;
        let start = v >> PROLOGUE_SHIFT;
        if steady == CODE_NO
            || (first && start == CODE_NO)
            || frame.py_frame.is_some()
            || frame.has_saved_exc_info()
            // An eval-frame probe logs every resume at frame entry.
            || crate::trace::eval_frame_record_active()
            || frame.pc == 0
            || frame
                .shell_cache
                .as_ref()
                .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
        {
            return false;
        }
        #[cfg(feature = "jit")]
        {
            if frame.parked_native.is_some() {
                return false;
            }
            // A body that needs its native form, compiled.
            if steady == CODE_NATIVE || (first && start == CODE_NATIVE) {
                // SAFETY: a length read with nothing running.
                let n = frame.locals.len();
                return ext.frame_jit.get(n).is_some();
            }
        }
        true
    }

    /// Run `frame` from its pc to its next `yield` (see the module docs).
    /// `snap_gen` is the caller's quiet-loop generation; `depth` counts
    /// the fast steps this one is nested in.
    ///
    /// The loop works on raw views of the frame's operand stack and
    /// locals (as the core loop does), writing the stack length and pc
    /// back when it ends.
    ///
    /// With `fold` (a draining consumer's sink, top level only), a yield
    /// the sink takes resumes the body at once with `None` sent. `dead` is
    /// the thread's queued-finalizer flag (`gc_trace::maybe_dead_flag`).
    /// With `finish`, the step also runs a `return`, which ends it. `ext`
    /// is the extension table of the frame's code. The native code isn't
    /// entered at `handed_at` (where it just stopped).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn gen_fast_step(
        &mut self,
        frame: &mut Frame,
        ext: &crate::CodeConstObjects,
        snap_gen: u64,
        depth: u8,
        fold: Option<FoldSink>,
        dead: *const std::cell::Cell<bool>,
        finish: bool,
        handed_at: usize,
    ) -> GenStep {
        // The frame, for the native code's namespace reads.
        #[cfg(feature = "jit")]
        let frame_ptr: *mut Frame = frame;
        // SAFETY: the frame's code is immutable and outlives the step (the
        // frame holds it, and nothing here replaces it).
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&frame.code) };
        let (instrs, ninstrs) = (code.instructions.as_ptr(), code.instructions.len());
        let cbase = ext.objects.as_ptr();
        // SAFETY: no guard is live on the locals (`peek_mut` checks), and
        // nothing below runs code that could reach them.
        let Some(locals) = (unsafe { frame.locals.peek_mut() }) else {
            return GenStep::Bail;
        };
        // (The scan checked every local index against the code's
        // variables, which the frame's locals cover.)
        if locals.len() < code.varnames.len() {
            return GenStep::Bail;
        }
        let lbase = locals.as_mut_ptr();
        // The body's native form (see `frame_jit`), run from every pc the
        // arms below leave it at; a hot body compiles.
        #[cfg(feature = "jit")]
        let nlocals = locals.len();
        #[cfg(feature = "jit")]
        let mut native = {
            ext.frame_jit.get(nlocals).or_else(|| {
                ext.frame_jit
                    .warm(code, ext, nlocals, crate::frame_jit::Heat::Step);
                ext.frame_jit.get(nlocals)
            })
        };
        let stack = &mut frame.stack;
        // Room for the body's deepest stack (the frame lives on in its
        // generator, so no more than that), and the native code writes the
        // stack at fixed offsets.
        let deepest = code
            .stacksize
            .map_or(stack.len() + 8, |s| (s as usize).max(stack.len() + 1));
        #[cfg(feature = "jit")]
        let want = deepest.max(native.map_or(0, |n| n.need()));
        #[cfg(not(feature = "jit"))]
        let want = deepest;
        if stack.capacity() < want {
            stack.reserve(want - stack.len());
        }
        #[cfg_attr(not(feature = "jit"), allow(unused_mut))]
        let (mut base, mut cap) = (stack.as_mut_ptr(), stack.capacity());
        let mut len = stack.len();
        let mut pc = frame.pc as usize;
        if pc >= ninstrs {
            return GenStep::Bail;
        }
        // The native code's view of the body, built at its first entry.
        #[cfg(feature = "jit")]
        let mut nst: Option<crate::frame_jit::State> = None;
        #[cfg(feature = "jit")]
        let countdown = std::ptr::addr_of_mut!(self.gil_countdown);
        #[cfg(feature = "jit")]
        let interp = std::ptr::from_ref(self);
        #[cfg(feature = "jit")]
        let mut handed = handed_at;
        #[cfg(not(feature = "jit"))]
        let _ = handed_at;
        // SAFETY (throughout): `base` indexes only below `len` (initialized)
        // or `cap` as checked; `lbase`, `cbase` and `instrs` only at the
        // indices and pcs the eligibility scan proved in range (`in_bounds`:
        // every jump lands on an instruction and the last can't fall
        // through, so `pc < ninstrs` whenever an instruction is read).
        let mut returned = None;
        #[cfg(feature = "jit")]
        let mut raised: Option<crate::RuntimeError> = None;
        let yielded = loop {
            #[cfg(feature = "jit")]
            if pc != handed {
                if let Some(native) = native.filter(|n| n.enters_at(pc)) {
                    let nst = nst.get_or_insert_with(|| crate::frame_jit::State {
                        locals: lbase,
                        stack: base,
                        len,
                        cap,
                        pc,
                        last: pc,
                        countdown,
                        snap_gen,
                        maybe_dead: dead,
                        interp,
                        out: 0,
                        depth_cell: std::ptr::null(),
                        err: None,
                        frame: frame_ptr,
                        sw: std::ptr::null_mut(),
                        gen_depth: depth,
                        direct: false,
                        lazy: std::ptr::null_mut(),
                        lazy_depth: 0,
                        lazy_last: std::ptr::null_mut(),
                        gen_lazy: false,
                        gen_step: false,
                        inl_call: std::ptr::null(),
                        inl_gone: false,
                        no_direct: true,
                        in_rec: false,
                        at_start: 0,
                        clean: false,
                        wait_pc: usize::MAX,
                        wait_pending: None,
                        outer_lazy: 0,
                        fold: fold.as_ref().map_or(std::ptr::null(), std::ptr::from_ref),
                        caught: false,
                        tried: 0,
                    });
                    nst.len = len;
                    nst.pc = pc;
                    // SAFETY: the body's activation state, as this loop
                    // holds it (its locals count checked above).
                    let status = unsafe { native.run(nst) };
                    len = nst.len;
                    pc = nst.pc;
                    handed = pc;
                    // A call raised (the state past it): the frame's
                    // pending raise, for the general resume.
                    if let Some(err) = nst.err.take() {
                        raised = Some(err);
                        break None;
                    }
                    // A release queued a finalizer: the general loop runs it
                    // before the next instruction.
                    if pc >= ninstrs || status == crate::frame_jit::MARKED {
                        break None;
                    }
                }
            }
            let ins = unsafe { *instrs.add(pc) };
            match ins.op {
                OpCode::Nop | OpCode::NotTaken | OpCode::Resume => pc += 1,
                OpCode::PopTop => {
                    if len == 0 {
                        break None;
                    }
                    let top = unsafe { &*base.add(len - 1) };
                    if !scalar(top) {
                        if !Self::core_droppable(top) {
                            break None;
                        }
                        unsafe { crate::drop_hot_at(base.add(len - 1)) };
                    }
                    len -= 1;
                    pc += 1;
                }
                OpCode::LoadFast | OpCode::LoadFastBorrow | OpCode::LoadFastCheck => {
                    let i = ins.arg as usize;
                    if len == cap {
                        break None;
                    }
                    let v = unsafe { &*lbase.add(i) };
                    if matches!(v, Object::Unbound | Object::Cell(_)) {
                        break None;
                    }
                    unsafe { base.add(len).write(copy(v)) };
                    len += 1;
                    pc += 1;
                }
                OpCode::LoadFastLoadFast | OpCode::LoadFastBorrowLoadFastBorrow => {
                    let (i, j) = ((ins.arg >> 4) as usize, (ins.arg & 15) as usize);
                    if len + 2 > cap {
                        break None;
                    }
                    let (a, b) = unsafe { (&*lbase.add(i), &*lbase.add(j)) };
                    if matches!(a, Object::Unbound | Object::Cell(_))
                        || matches!(b, Object::Unbound | Object::Cell(_))
                    {
                        break None;
                    }
                    unsafe {
                        base.add(len).write(copy(a));
                        base.add(len + 1).write(copy(b));
                    }
                    len += 2;
                    pc += 1;
                }
                OpCode::StoreFast => {
                    let i = ins.arg as usize;
                    if len == 0 {
                        break None;
                    }
                    let slot = unsafe { lbase.add(i) };
                    let old = unsafe { &*slot };
                    if matches!(unsafe { &*base.add(len - 1) }, Object::Cell(_)) {
                        break None;
                    }
                    if scalar(old) || matches!(old, Object::Unbound) {
                        // Nothing to release.
                        len -= 1;
                        unsafe { slot.write(base.add(len).read()) };
                    } else {
                        if !Self::core_droppable(old) {
                            break None;
                        }
                        len -= 1;
                        unsafe { crate::drop_hot(std::ptr::replace(slot, base.add(len).read())) };
                        // A finalizer it queued runs before the body goes
                        // on.
                        if unsafe { (*dead).get() } {
                            pc += 1;
                            break None;
                        }
                    }
                    pc += 1;
                }
                OpCode::LoadSmallInt => {
                    if len == cap {
                        break None;
                    }
                    unsafe { base.add(len).write(Object::Int(i64::from(ins.arg))) };
                    len += 1;
                    pc += 1;
                }
                OpCode::LoadConst => {
                    if len == cap {
                        break None;
                    }
                    unsafe { base.add(len).write(copy(&*cbase.add(ins.arg as usize))) };
                    len += 1;
                    pc += 1;
                }
                OpCode::BinaryOp => {
                    if len < 2 {
                        break None;
                    }
                    // SAFETY: `BinOpKind` is `repr(u8)` and the compiler only
                    // emits valid kinds (as the core loop's arm).
                    let kind: BinOpKind = unsafe { std::mem::transmute(ins.arg as u8) };
                    let (a, b) = unsafe { (&*base.add(len - 2), &*base.add(len - 1)) };
                    let Some(r) = scalar_binop(kind, a, b) else {
                        break None;
                    };
                    // Both operands are scalars (no drop owed).
                    len -= 1;
                    unsafe { base.add(len - 1).write(r) };
                    pc += 1;
                }
                OpCode::CompareOp => {
                    if len < 2 {
                        break None;
                    }
                    let kind = match ins.arg & !COMPARE_OP_TO_BOOL_FLAG {
                        x if x == CompareKind::Lt as u32 => CompareKind::Lt,
                        x if x == CompareKind::LtE as u32 => CompareKind::LtE,
                        x if x == CompareKind::Eq as u32 => CompareKind::Eq,
                        x if x == CompareKind::NotEq as u32 => CompareKind::NotEq,
                        x if x == CompareKind::Gt as u32 => CompareKind::Gt,
                        x if x == CompareKind::GtE as u32 => CompareKind::GtE,
                        _ => break None,
                    };
                    let (a, b) = unsafe { (&*base.add(len - 2), &*base.add(len - 1)) };
                    let Some(r) = scalar_compare(kind, a, b) else {
                        break None;
                    };
                    len -= 1;
                    unsafe { base.add(len - 1).write(Object::Bool(r)) };
                    pc += 1;
                }
                OpCode::ToBool => {
                    let Some(t) = (len > 0)
                        .then(|| unsafe { &*base.add(len - 1) })
                        .and_then(scalar_truth)
                    else {
                        break None;
                    };
                    unsafe { base.add(len - 1).write(Object::Bool(t)) };
                    pc += 1;
                }
                OpCode::PopJumpIfFalse | OpCode::PopJumpIfTrue => {
                    let Some(t) = (len > 0)
                        .then(|| unsafe { &*base.add(len - 1) })
                        .and_then(scalar_truth)
                    else {
                        break None;
                    };
                    len -= 1;
                    pc += 1;
                    if t == (ins.op == OpCode::PopJumpIfTrue) {
                        pc += ins.arg as usize;
                    }
                }
                OpCode::JumpForward => pc += 1 + ins.arg as usize,
                OpCode::JumpBackward => {
                    // The back edge is the eval-breaker (as the core loop's).
                    if self.gil_countdown <= 1 || crate::hot_gates::loop_gen() != snap_gen {
                        break None;
                    }
                    self.gil_countdown -= 1;
                    pc = (pc + 1).saturating_sub(ins.arg as usize);
                    // A draining consumer's fold can run the whole body in
                    // this one step: its loop warms the body as each step
                    // would, and enters the native form once compiled.
                    #[cfg(feature = "jit")]
                    if native.is_none() {
                        ext.frame_jit
                            .warm(code, ext, nlocals, crate::frame_jit::Heat::Step);
                        native = ext.frame_jit.get(nlocals);
                        // The native form arrived in the middle of the
                        // step, whose stack was sized without it: it grows
                        // now, as the next step's would (no view of it is
                        // built yet). Left small, every entry of a fold
                        // that drains the body in this one step would get
                        // nowhere, and the entries would be given up.
                        if let Some(n) = native.filter(|n| cap < n.need()) {
                            // SAFETY: the first `len` slots are initialized,
                            // as at the step's end.
                            unsafe { frame.stack.set_len(len) };
                            frame.stack.reserve(n.need() - len);
                            base = frame.stack.as_mut_ptr();
                            cap = frame.stack.capacity();
                        }
                    }
                }
                // `iter()` of an iterator or a generator is itself.
                OpCode::GetIter => {
                    if len == 0
                        || !matches!(
                            unsafe { &*base.add(len - 1) },
                            Object::Iter(_) | Object::Generator(_)
                        )
                    {
                        break None;
                    }
                    pc += 1;
                }
                OpCode::ForIter => {
                    if len == 0 || len == cap {
                        break None;
                    }
                    let top = unsafe { &*base.add(len - 1) };
                    // A live range's next value in line (the commonest loop).
                    if let Object::Iter(it) = top {
                        // SAFETY: nothing runs code while the view is held.
                        if let Some(PyIterator::Range {
                            current,
                            stop,
                            step,
                        }) = unsafe { it.peek_mut() }
                        {
                            if *step > 0 && *current < *stop {
                                let v = *current;
                                *current = current.wrapping_add(*step);
                                unsafe { base.add(len).write(Object::Int(v)) };
                                len += 1;
                                pc += 1;
                                continue;
                            }
                        }
                    }
                    match self.gen_fast_for_iter(top, snap_gen, depth, dead) {
                        ForNext::Value(v) => {
                            unsafe { base.add(len).write(v) };
                            len += 1;
                            pc += 1;
                        }
                        ForNext::Exhausted => {
                            // The iterator (its sole owner is the stack)
                            // leaves, and the loop exits past its
                            // `END_FOR`/`POP_ITER` pair.
                            len -= 1;
                            unsafe { crate::drop_hot_at(base.add(len)) };
                            pc += 1 + ins.arg as usize;
                            let op_at =
                                |pc: usize| (pc < ninstrs).then(|| unsafe { (*instrs.add(pc)).op });
                            if op_at(pc) == Some(OpCode::EndFor) {
                                pc += 1;
                                if matches!(op_at(pc), Some(OpCode::PopIter | OpCode::PopTop)) {
                                    pc += 1;
                                }
                            }
                        }
                        ForNext::Bail => break None,
                    }
                }
                // `yield from xs` of a list, tuple or range: its iterator
                // (an iterator is its own).
                OpCode::GetYieldFromIter => {
                    if len == 0 {
                        break None;
                    }
                    let top = unsafe { &mut *base.add(len - 1) };
                    match top {
                        Object::Iter(_) | Object::LazyIter(_) => {}
                        Object::List(_) | Object::Tuple(_) | Object::Range(_) => {
                            let Ok(it) = top.make_iter() else {
                                break None;
                            };
                            // (The iterator holds the sequence: the release
                            // frees nothing.)
                            let it = Object::Iter(Rc::new(crate::sync::RefCell::new(it)));
                            crate::drop_hot(std::mem::replace(top, it));
                        }
                        // (A generator, a coroutine, an instance: the
                        // general loop's and the delegate's own paths.)
                        _ => {
                            no_send_steps(ext);
                            break None;
                        }
                    }
                    pc += 1;
                }
                // The delegate's next item in the sent `None`'s place for
                // the `YIELD_VALUE` after it, or at its end the `None` left
                // as the result for the `END_SEND`, as `SEND` steps an
                // iterator (a generator delegate's is the general loop's).
                OpCode::Send => {
                    if len < 2 || !matches!(unsafe { &*base.add(len - 1) }, Object::None) {
                        break None;
                    }
                    // (A body delegating to a generator or anything else
                    // is the general loop's and its delegate steps': it
                    // takes no fast steps from here on.)
                    if !crate::seqiter::steps_quietly(unsafe { &*base.add(len - 2) }) {
                        no_send_steps(ext);
                        break None;
                    }
                    let recv = unsafe { &*base.add(len - 2) };
                    match self.gen_fast_for_iter(recv, snap_gen, depth, dead) {
                        ForNext::Value(v) => {
                            // (Over the `None`, which holds nothing.)
                            unsafe { base.add(len - 1).write(v) };
                            pc += 1;
                        }
                        ForNext::Exhausted => pc += 1 + ins.arg as usize,
                        ForNext::Bail => break None,
                    }
                }
                // The delegate leaves from under the result.
                OpCode::EndSend => {
                    if len < 2 || !Self::core_droppable(unsafe { &*base.add(len - 2) }) {
                        break None;
                    }
                    unsafe {
                        let v = base.add(len - 1).read();
                        crate::drop_hot(base.add(len - 2).read());
                        base.add(len - 2).write(v);
                    }
                    len -= 1;
                    pc += 1;
                }
                OpCode::YieldValue => {
                    if len == 0 {
                        break None;
                    }
                    pc += 1;
                    // SAFETY: the slot is initialized; a folded value moves
                    // into the sink (or is a scalar), and the sent `None`
                    // takes its place.
                    let top = unsafe { base.add(len - 1) };
                    // SAFETY: the sink is the consumer's own, live and
                    // untouched while its resume runs (as the core loop's
                    // fold).
                    let folded = fold.is_some_and(|sink| unsafe { sink.fold(top) });
                    if folded {
                        unsafe { top.write(Object::None) };
                        continue;
                    }
                    len -= 1;
                    frame.agen_yielded_value = ins.arg == 0;
                    break Some(unsafe { top.read() });
                }
                OpCode::ReturnValue if finish && len > 0 => {
                    len -= 1;
                    pc += 1;
                    returned = Some(unsafe { base.add(len).read() });
                    break None;
                }
                _ => break None,
            }
        };
        // SAFETY: the first `len` slots are initialized (pushes wrote them,
        // pops moved values out).
        unsafe { frame.stack.set_len(len) };
        frame.pc = pc as u32;
        #[cfg(feature = "jit")]
        if let Some(err) = raised {
            frame.set_step_err(err);
            return GenStep::Bail;
        }
        match (yielded, returned) {
            (Some(v), _) => GenStep::Yielded(v),
            (None, Some(v)) => GenStep::Returned(v),
            (None, None) => GenStep::Bail,
        }
    }

    /// A resume of a compiled body by its native code `native` alone (see
    /// `frame_jit`), without the general loop's setup: `Ok` with the value
    /// the body yielded, the frame suspended past the yield, or (`true`)
    /// the value it returned, run here as a fast step runs it; `Err` with
    /// the pc the native code stopped at (`usize::MAX` if it didn't run),
    /// the frame synced there for [`Self::gen_fast_step`] to go on from,
    /// or [`MARKED_AT`] for the general loop to go on from.
    #[cfg(feature = "jit")]
    #[inline]
    fn gen_native_yield(
        &mut self,
        frame: &mut Frame,
        native: &crate::frame_jit::Native,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> Result<(Object, bool), usize> {
        let frame_ptr: *mut Frame = frame;
        // SAFETY: as in `gen_fast_step`.
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&frame.code) };
        let pc = frame.pc as usize;
        // SAFETY: as in `gen_fast_step`.
        let Some(locals) = (unsafe { frame.locals.peek_mut() }) else {
            return Err(usize::MAX);
        };
        if locals.len() < code.varnames.len() || pc >= code.instructions.len() {
            return Err(usize::MAX);
        }
        let stack = &mut frame.stack;
        // (A stack short of the room `gen_fast_step` makes takes that path.)
        let deepest = code
            .stacksize
            .map_or(stack.len() + 8, |s| (s as usize).max(stack.len() + 1));
        if !native.enters_at(pc) || stack.capacity() < deepest.max(native.need()) {
            return Err(usize::MAX);
        }
        let locals = locals.as_mut_ptr();
        // SAFETY: the checks above are `gen_native_run`'s contract.
        unsafe { self.gen_native_run(frame_ptr, native, locals, snap_gen, depth, dead) }
    }

    /// [`Self::gen_native_yield`] past its checks: the native code `native`
    /// run on `frame` from its pc, and what it stopped at.
    ///
    /// # Safety
    ///
    /// `frame` is a generator's frame that nothing else holds, its code the
    /// one `native` was compiled from; `locals` addresses its locals (at
    /// least the code's count); its pc is one `native` enters at, and its
    /// stack has the capacity `native` needs.
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn gen_native_run(
        &mut self,
        frame_ptr: *mut Frame,
        native: &crate::frame_jit::Native,
        locals: *mut Object,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> Result<(Object, bool), usize> {
        // SAFETY: the caller's contract.
        let frame = unsafe { &mut *frame_ptr };
        // SAFETY: as in `gen_fast_step`.
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&frame.code) };
        let pc = frame.pc as usize;
        let stack = &mut frame.stack;
        let mut st = crate::frame_jit::State {
            locals,
            stack: stack.as_mut_ptr(),
            len: stack.len(),
            cap: stack.capacity(),
            pc,
            last: pc,
            countdown: std::ptr::addr_of_mut!(self.gil_countdown),
            snap_gen,
            maybe_dead: dead,
            interp: std::ptr::from_ref(self),
            out: 0,
            depth_cell: std::ptr::null(),
            err: None,
            frame: frame_ptr,
            sw: std::ptr::null_mut(),
            gen_depth: depth,
            direct: false,
            lazy: std::ptr::null_mut(),
            lazy_depth: 0,
            lazy_last: std::ptr::null_mut(),
            gen_lazy: false,
            gen_step: false,
            inl_call: std::ptr::null(),
            inl_gone: false,
            no_direct: true,
            in_rec: false,
            at_start: 0,
            clean: false,
            wait_pc: usize::MAX,
            wait_pending: None,
            outer_lazy: 0,
            fold: std::ptr::null(),
            caught: false,
            tried: 0,
        };
        // SAFETY: the body's activation state, as `gen_fast_step` holds it.
        unsafe {
            let status = native.run(&mut st);
            Self::gen_native_ran(frame, code, &mut st, status)
        }
    }

    /// What the native code of `code`, run on a generator's `frame` from
    /// `st` with no switch, stopped at with `status` (see
    /// [`Self::gen_native_run`]), the frame synced.
    ///
    /// # Safety
    ///
    /// `st` is the state the code just left.
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn gen_native_ran(
        frame: &mut Frame,
        code: &CodeObject,
        st: &mut crate::frame_jit::State,
        status: u32,
    ) -> Result<(Object, bool), usize> {
        let (len, pc) = (st.len, st.pc);
        // SAFETY: the native code leaves the first `len` slots initialized.
        unsafe { frame.stack.set_len(len) };
        frame.pc = pc as u32;
        // A call raised (the state past it, its operands gone).
        if let Some(err) = st.err.take() {
            frame.set_step_err(err);
            return Err(RAISED_AT);
        }
        match code.instructions.get(pc) {
            Some(ins) if ins.op == OpCode::YieldValue && len > 0 => {
                frame.pc += 1;
                frame.agen_yielded_value = ins.arg == 0;
                Ok((frame.stack.pop().expect("a yielded value"), false))
            }
            Some(ins)
                if ins.op == OpCode::ReturnValue
                    && len > 0
                    && status == crate::frame_jit::INTERP =>
            {
                frame.pc += 1;
                Ok((frame.stack.pop().expect("a returned value"), true))
            }
            // A release queued a finalizer: the general loop takes over.
            _ if status == crate::frame_jit::MARKED => Err(MARKED_AT),
            _ => Err(pc),
        }
    }

    /// `FOR_ITER`'s step on `top` for a fast step (out of line: the
    /// loop keeps its registers): a range, list or tuple iterator's next
    /// value, a range's end (when the loop alone holds it), or a fast
    /// generator's next yield.
    #[inline(never)]
    fn gen_fast_for_iter(
        &mut self,
        top: &Object,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> ForNext {
        match top {
            Object::Iter(it) => {
                let unique = Rc::strong_count(it) == 1;
                // SAFETY: nothing below runs code until `it`'s last use
                // (the guard-free `peek`).
                let Some(it) = (unsafe { it.peek_mut() }) else {
                    return ForNext::Bail;
                };
                match it {
                    PyIterator::Range {
                        current,
                        stop,
                        step,
                    } => {
                        let live = if *step > 0 {
                            *current < *stop
                        } else {
                            *step < 0 && *current > *stop
                        };
                        if live {
                            let v = *current;
                            *current = current.wrapping_add(*step);
                            ForNext::Value(Object::Int(v))
                        } else if unique {
                            ForNext::Exhausted
                        } else {
                            ForNext::Bail
                        }
                    }
                    PyIterator::List {
                        items,
                        index,
                        owner,
                    } => {
                        // SAFETY: as above.
                        let Some(xs) = (unsafe { items.peek() }) else {
                            return ForNext::Bail;
                        };
                        let Some(v) = xs.get(*index) else {
                            // Exhausted: it leaves the stack (as the core
                            // loop retires it) when its release frees
                            // nothing; a shared one (a generator
                            // expression's `.0`) detaches from the list, so
                            // a later append can't resurrect it.
                            if owner.is_some() || Rc::strong_count(items) == 1 {
                                return ForNext::Bail;
                            }
                            if !unique {
                                *items = crate::object::detached_store();
                            }
                            return ForNext::Exhausted;
                        };
                        let v = copy(v);
                        *index += 1;
                        ForNext::Value(v)
                    }
                    PyIterator::Tuple { items, index } => {
                        let Some(v) = items.get(*index) else {
                            // Exhausted: it leaves the stack (as the core
                            // loop retires it) when its release can't free
                            // the tuple, whose items could queue finalizers
                            // (a shared iterator stays exhausted).
                            if unique && crate::shared_value::ThinArc::strong_count(items) == 1 {
                                return ForNext::Bail;
                            }
                            return ForNext::Exhausted;
                        };
                        let v = copy(v);
                        *index += 1;
                        ForNext::Value(v)
                    }
                    _ => self.gen_fast_for_any(top),
                }
            }
            Object::LazyIter(_) | Object::Instance(_) if crate::seqiter::steps_quietly(top) => {
                self.gen_fast_for_any(top)
            }
            // (The stack slot keeps `g` alive: the inner step runs no code
            // that could reach this frame.)
            Object::Generator(g) => match self.gen_fast_next(g, snap_gen, depth + 1, dead) {
                GenNext::Yielded(v) => ForNext::Value(v),
                // (A `FOR_ITER` discards the return value.)
                GenNext::Exhausted(_) => ForNext::Exhausted,
                GenNext::Declined | GenNext::Partial => ForNext::Bail,
            },
            _ => ForNext::Bail,
        }
    }

    /// [`Self::gen_fast_for_iter`] of any other native iterator: its next
    /// item, or its end where letting it go runs no code.
    #[inline(never)]
    fn gen_fast_for_any(&self, top: &Object) -> ForNext {
        match self.quiet_step(top) {
            Some(Some(v)) => ForNext::Value(v),
            Some(None) if crate::seqiter::drops_quietly(top) => ForNext::Exhausted,
            _ => ForNext::Bail,
        }
    }

    /// A resume's fast steps (its sent value already pushed): the value
    /// the body yields next, with a draining consumer's `fold` taking the
    /// yields it can along the way, or the value it returns, or
    /// [`GenStep::Bail`] for the general loop to continue from wherever
    /// the steps stopped.
    pub(crate) fn gen_fast_run(
        &mut self,
        frame: &mut Frame,
        snap_gen: u64,
        fold: Option<FoldSink>,
    ) -> GenStep {
        // SAFETY: the frame's code outlives the step (as in `gen_fast_step`).
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&frame.code) };
        let Some(ext) = crate::code_vm_ext(code) else {
            return GenStep::Bail;
        };
        if !Self::gen_fast_ok(frame, ext, frame.gen_first_resume) {
            return GenStep::Bail;
        }
        self.gen_fast_step(
            frame,
            ext,
            snap_gen,
            0,
            fold,
            crate::gc_trace::maybe_dead_flag(),
            true,
            usize::MAX,
        )
    }

    /// `next(g)` by fast step (see the module docs): resumes `g` with
    /// `None` and runs it to its next yield when both it and its body
    /// allow. `depth` counts the fast steps this one is nested in.
    #[inline(always)]
    pub(crate) fn gen_fast_next(
        &mut self,
        g: &Rc<PyGenerator>,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> GenNext {
        self.gen_fast_send(g, Object::None, snap_gen, depth, dead)
    }

    /// [`Self::gen_fast_next`] for a `FOR_ITER` in another generator's
    /// native step: a generator suspended in a `for` walk steps on its
    /// frame first, with no resume, and one armed to run (see
    /// [`Self::gen_armed_run`]) goes straight to its native code, as a
    /// compiled loop's step of it does. A clean step here arms the
    /// generator for the next (a stage of a pipeline is stepped from the
    /// stage after it every time, and took the long resume's checks for
    /// every item: some 300 instructions of the 470 its resume cost).
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn gen_nested_next(
        &mut self,
        g: &Rc<PyGenerator>,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> GenNext {
        let armed = g.armed.get();
        if armed == ARMED_YF {
            // SAFETY: an armed generator's flag is its own.
            if let Some(v) = unsafe { self.gen_armed_yf(g) } {
                return GenNext::Yielded(v);
            }
        }
        if (armed == ARMED_RUN || armed == ARMED_FRESH || armed == ARMED_YF)
            && !crate::trace::eval_frame_record_active()
        {
            // SAFETY: an armed generator's flag is its own; no depth cell
            // (the depth is counted through `depth`).
            let ran = unsafe {
                self.gen_armed_run(
                    g,
                    std::ptr::null_mut(),
                    snap_gen,
                    dead,
                    std::ptr::null(),
                    depth.max(1),
                    armed == ARMED_FRESH,
                )
            };
            match ran {
                Some(Ok(v)) => return GenNext::Yielded(v),
                Some(Err(next)) => return next,
                None => {}
            }
        }
        if let Some(ext) = g
            .code_ref()
            .and_then(|code| crate::code_vm_ext_existing(code))
        {
            let walk = ext.gen_walk.load(std::sync::atomic::Ordering::Relaxed);
            if let Some(next) = self.gen_for_walk_next(g, walk) {
                return next;
            }
            // (A relay body is never armed: see `gen_arm_sent`. One that
            // isn't resting on a generator, a fresh one say, has nothing
            // to relay.)
            if (walk & WALK_FOR != 0
                || ext.gen_fast.load(std::sync::atomic::Ordering::Relaxed) & RELAYS != 0)
                // SAFETY: read and let go at once, under the GIL.
                && matches!(
                    unsafe { g.state_raw().peek() },
                    Some(GeneratorState::Suspended(f)) if matches!(f.stack.last(), Some(Object::Generator(_)))
                )
            {
                if let Some(next) = self.gen_relay_nested(g, snap_gen, depth, dead) {
                    return next;
                }
            }
        }
        let next = self.gen_fast_next(g, snap_gen, depth, dead);
        if (armed == 0 || armed == ARMED_FRESH) && matches!(next, GenNext::Yielded(_)) {
            // SAFETY: the step left `g` suspended, nothing borrowing it.
            unsafe { Self::gen_arm_sent(g) };
        }
        next
    }

    /// `g.send(sent)` by fast step: [`Self::gen_fast_next`] with `sent`
    /// the resume's value. A fresh generator, or one an earlier step left
    /// partway, takes only `None` (the general resume raises for, or
    /// continues without, any other).
    #[inline(always)]
    pub(crate) fn gen_fast_send(
        &mut self,
        g: &Rc<PyGenerator>,
        sent: Object,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> GenNext {
        // A level of a collapsed `yield from` chain is the inline resume's
        // (which resumes a parked chain without settling it), and a body no
        // fast step runs declines at once, in line (its code's verdict is
        // cached: see `code_ok`). (`gi_code` is the frame's code.)
        let Some(code) = g.code_ref() else {
            return GenNext::Declined;
        };
        let Some(ext) = crate::code_vm_ext(code) else {
            return GenNext::Declined;
        };
        if g.chain.get() != 0 || verdicts(code, ext) & CODE_MASK == CODE_NO {
            return GenNext::Declined;
        }
        self.gen_fast_resume::<false>(g, ext, sent, snap_gen, depth, dead, None)
    }

    /// Drain `g` into a draining consumer's `sink` by fast steps (see
    /// [`Self::gen_fast_step`]'s `fold`): resumed with `None`, each yield
    /// the sink takes resumes the body at once. `Exhausted` when it
    /// returned, `Yielded` with a yield the sink declined, `Partial` when
    /// the steps stopped short (the eval breaker, an instruction they don't
    /// run) after the resume began, `Declined` when nothing happened.
    pub(crate) fn gen_fast_drain(
        &mut self,
        g: &Rc<PyGenerator>,
        sink: FoldSink,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
    ) -> GenNext {
        let Some(code) = g.code_ref() else {
            return GenNext::Declined;
        };
        let Some(ext) = crate::code_vm_ext(code) else {
            return GenNext::Declined;
        };
        if g.chain.get() != 0 || verdicts(code, ext) & CODE_MASK == CODE_NO {
            return GenNext::Declined;
        }
        self.gen_fast_resume::<true>(g, ext, Object::None, snap_gen, 0, dead, Some(sink))
    }

    /// `next(g)` from a running activation (whose recursion depth is at
    /// `depth_cell`), for the commonest state of a compiled body: fresh, or
    /// suspended at a `yield`, where its native code enters, with nothing
    /// else to settle.
    /// One pass of checks, then the native code runs to the next `yield`
    /// (or `return`), a fresh generator's first resume included. Anything
    /// the checks turn away, touching nothing, is [`Self::gen_fast_next`]'s:
    /// a body without native code, a frame with a frame object or saved
    /// exception state, a collapsed `yield from` chain.
    ///
    /// The checks are [`Self::gen_fast_send`]'s, [`Self::gen_fast_resume`]'s
    /// and [`Self::gen_native_yield`]'s, each made once (those three
    /// functions between them ask for the body's verdict twice and read the
    /// thread's depth through its thread-local, 190 instructions more a
    /// resume).
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn gen_native_next(
        &mut self,
        g: &Rc<PyGenerator>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
        level: u8,
    ) -> GenNext {
        use std::sync::atomic::Ordering;
        let armed = g.armed.get();
        if armed == ARMED_LAZY {
            return GenNext::Declined;
        }
        if armed != 0 {
            // SAFETY: the caller's contract; the flag's.
            if let Some(next) = unsafe { self.gen_armed_next(g, armed, snap_gen, dead, depth_cell) }
            {
                return next;
            }
        }
        // A body nothing below steps (a call in its loop, say), whatever
        // its state: declined on its code's cached verdict, before any
        // of the checks (160 instructions a resume otherwise, each ending
        // in the same answer).
        if let Some(ext) = g
            .code_ref()
            .and_then(|code| crate::code_vm_ext_existing(code))
        {
            // (A relay loop in such a body would relay by `gen_relay_chain`
            // as well as any other, but its own turn to run declines: a
            // recursive walk, every level of which is this body, would
            // try the chain and decline for every item.)
            let verdict = ext.gen_fast.load(Ordering::Relaxed);
            if verdict & NEVER_STEPS != 0 {
                return GenNext::Declined;
            }
            // A `for` walk steps on its frame, ahead of every resume check;
            // a relay loop over another generator steps that generator.
            let walk = ext.gen_walk.load(Ordering::Relaxed);
            if walk & WALK_FOR != 0 {
                if let Some(next) = self.gen_for_walk_next(g, walk) {
                    return next;
                }
                // (A fresh one's first step, where the body has one.)
                if walk & WALK_FIRST != 0 {
                    if let Some(next) = self.gen_for_walk_start(g, walk) {
                        return next;
                    }
                }
            }
            if (walk & WALK_FOR != 0 || verdict & RELAYS != 0) && level < CHAIN_LEVELS {
                if let Some(next) = self.gen_relay_chain(g, snap_gen, dead, depth_cell, level) {
                    return next;
                }
            }
        }
        'lean: {
            if g.chain.get() != 0 || depth_cell.is_null() {
                break 'lean;
            }
            // SAFETY: nothing below reaches the cell again until `state`'s
            // last use (`peek_mut` rejects a live guard or shared cells).
            let Some(state) = (unsafe { g.state_run().peek_mut() }) else {
                break 'lean;
            };
            // SAFETY: the running thread's own depth cell, not null.
            if let Some(next) =
                unsafe { self.gen_lean_resume(g, state, snap_gen, dead, depth_cell) }
            {
                return next;
            }
            let first = match &*state {
                GeneratorState::Suspended(_) => false,
                GeneratorState::Created(_) => true,
                _ => break 'lean,
            };
            let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) = &*state
            else {
                break 'lean;
            };
            // SAFETY: the frame's code outlives the step (as in
            // `gen_fast_step`).
            let code: &CodeObject = unsafe { &*Rc::as_ptr(&boxed.code) };
            let Some(ext) = crate::code_vm_ext(code) else {
                break 'lean;
            };
            // A fresh sequence walk's first step, on its frame.
            if first {
                let walk = ext.gen_walk.load(Ordering::Relaxed);
                // (A `for` walk's first step is taken above.)
                if walk != 1 && walk & WALK_FOR == 0 {
                    if let Some(next) = self.gen_walk_apply(g, state, code, ext, walk) {
                        return next;
                    }
                }
            }
            let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) = &mut *state
            else {
                break 'lean;
            };
            let frame: &mut Frame = boxed;
            // A fresh body whose start no fast step runs (a call building
            // its loop's iterator) declines at once, as the fast step's
            // `gen_fast_ok` would after every check below: its first resume
            // is the lazy one's.
            if first && verdicts(code, ext) >> PROLOGUE_SHIFT == CODE_NO {
                return GenNext::Declined;
            }
            let pc = frame.pc as usize;
            // (A loop's iterator tops the stack at most plain yields: the
            // shortcuts below are for a `yield from`'s resume point alone.)
            let resend = crate::yield_from_resend(&code.instructions, pc).is_some();
            if resend {
                match frame.stack.last() {
                    // Resting in a `yield from` over a generator (its
                    // delegate tops its stack): the delegate steps directly
                    // (see `gen_chain_step`).
                    Some(Object::Generator(_)) if level < CHAIN_LEVELS => {
                        return self.gen_chain_step(g, snap_gen, dead, depth_cell, level);
                    }
                    // Resting in a `yield from` over a native iterator with
                    // an item left: the item, the frame
                    // untouched (a `SEND` of `None` to it and the
                    // `YIELD_VALUE` after are just that). Its end, and every
                    // other iterator, take the general resume.
                    Some(it @ (Object::Iter(_) | Object::LazyIter(_) | Object::Instance(_))) => {
                        if let Some(v) = self.yield_from_iter_item(frame, code, pc, it) {
                            // (The next one without the checks above.)
                            Self::gen_arm_yf(g, frame);
                            return GenNext::Yielded(v);
                        }
                    }
                    _ => {}
                }
            }
            // A body whose steps keep stopping partway: declined untouched,
            // for the caller's resume (but one in `STALL_RETRY`).
            let stalls = ext.gen_stalls.load(Ordering::Relaxed);
            if stalls >= STALL_LIMIT {
                ext.gen_stalls
                    .store(stalls.saturating_add(1), Ordering::Relaxed);
                if !(stalls - STALL_LIMIT).is_multiple_of(STALL_RETRY) {
                    return GenNext::Declined;
                }
            }
            let Some(native) = ext.frame_jit.get(frame.locals.len()) else {
                break 'lean;
            };
            // (`gen_fast_ok`'s conditions, a partial step's, and the
            // native entry's.)
            if frame.sent_consumed
                || pc == 0
                || frame.py_frame.is_some()
                || frame.has_saved_exc_info()
                || frame.parked_native.is_some()
                || frame
                    .shell_cache
                    .as_ref()
                    .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
                || crate::trace::eval_frame_record_active()
                || {
                    let v = verdicts(code, ext);
                    v & CODE_MASK == CODE_NO || (first && v >> PROLOGUE_SHIFT == CODE_NO)
                }
                || !native.enters_at(pc)
                || pc >= code.instructions.len()
                // SAFETY: the running thread's own depth cell.
                || unsafe { (*depth_cell).get() } + 2 >= crate::recursion::recursion_limit()
            {
                break 'lean;
            }
            // SAFETY: as in `gen_fast_step`.
            let Some(locals) = (unsafe { frame.locals.peek_mut() }) else {
                break 'lean;
            };
            // (Room for the sent value and what the code needs past it, as
            // `gen_native_yield` asks once the value is pushed.)
            let depth = frame.stack.len() + 1;
            let deepest = code
                .stacksize
                .map_or(depth + 8, |s| (s as usize).max(depth + 1));
            if locals.len() < code.varnames.len()
                || frame.stack.capacity() < deepest.max(native.need())
            {
                break 'lean;
            }
            let locals = locals.as_mut_ptr();
            // Committed: the generator runs.
            let prev = std::mem::replace(state, GeneratorState::Running);
            let (GeneratorState::Suspended(mut boxed) | GeneratorState::Created(mut boxed)) = prev
            else {
                unreachable!("checked above");
            };
            let frame: &mut Frame = &mut boxed;
            frame.gen_first_resume = first;
            let start = frame.pc;
            frame.stack.push_fast(Object::None);
            // SAFETY: the checks above.
            let ran = unsafe { self.gen_native_run(frame, native, locals, snap_gen, 0, dead) };
            let stalls = ext.gen_stalls.load(Ordering::Relaxed);
            return match ran {
                Ok((v, done)) => {
                    if stalls != 0 {
                        // (A retry past the limit that ran clean starts over.)
                        let next = if stalls >= STALL_LIMIT { 0 } else { stalls - 1 };
                        ext.gen_stalls.store(next, Ordering::Relaxed);
                    }
                    // A suspended body's clean resume: the next one here
                    // is `gen_lean_resume`'s.
                    if !first && !resend {
                        if let Some(s) = code.stacksize {
                            native.note_lean_cap(s as usize);
                            note_lean_pc(ext, start as usize, true);
                        }
                    }
                    // A fresh body's: the next fresh generator of it is
                    // armed as it is made (see `ARMED_FRESH`).
                    if first
                        && !resend
                        && ext.gen_fresh.load(Ordering::Relaxed) == 0
                        && ext.gen_fast.load(Ordering::Relaxed) & RELAYS == 0
                    {
                        ext.gen_fresh.store(1, Ordering::Relaxed);
                    }
                    if done {
                        self.retire_gen(g, boxed);
                        GenNext::Exhausted(v)
                    } else {
                        Self::gen_arm_yf(g, &boxed);
                        Self::park_stepped(g, boxed);
                        GenNext::Yielded(v)
                    }
                }
                Err(at) => {
                    if stalls < STALL_LIMIT {
                        ext.gen_stalls.store(stalls + 1, Ordering::Relaxed);
                    }
                    if first {
                        ext.gen_fresh.store(0, Ordering::Relaxed);
                    }
                    self.gen_resume_rest(g, boxed, ext, start, false, at, snap_gen, 0, None, dead)
                }
            };
        }
        self.gen_fast_next(g, snap_gen, 0, dead)
    }

    /// The next resume of a generator whose last one left it armed (see
    /// `PyGenerator::armed`, which is `armed`): the checks that resume made
    /// of its frame still hold, as nothing has looked at its state since,
    /// and those of its body were the code's. What is left to ask is the
    /// thread's: an observer, the recursion depth. `None` touched nothing
    /// (a walk's end, say), for [`Self::gen_native_next`]'s checks.
    ///
    /// # Safety
    ///
    /// `armed` is `g`'s own, nonzero, read since anything else ran, and
    /// `depth_cell` is null or the running thread's depth cell.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) unsafe fn gen_armed_next(
        &mut self,
        g: &Rc<PyGenerator>,
        armed: u8,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<GenNext> {
        if crate::trace::eval_frame_record_active() {
            return None;
        }
        if armed == ARMED_YF {
            // SAFETY: the caller's contract.
            if let Some(v) = unsafe { self.gen_armed_yf(g) } {
                return Some(GenNext::Yielded(v));
            }
        } else if armed >= ARMED_WALK && armed != ARMED_FRESH {
            // SAFETY: the caller's contract.
            return unsafe { Self::gen_armed_walk(g, armed) }.map(GenNext::Yielded);
        }
        // SAFETY: the caller's contract.
        Some(
            match unsafe {
                self.gen_armed_run(
                    g,
                    std::ptr::null_mut(),
                    snap_gen,
                    dead,
                    depth_cell,
                    0,
                    armed == ARMED_FRESH,
                )
            }? {
                Ok(v) => GenNext::Yielded(v),
                Err(next) => next,
            },
        )
    }

    /// `g.send(sent)` by [`Self::gen_armed_run`], which a clean resume through
    /// [`Self::gen_fast_send`] arms `g` for; anything else is that one's.
    ///
    /// # Safety
    ///
    /// `depth_cell` is null or the running thread's depth cell.
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) unsafe fn gen_native_send(
        &mut self,
        g: &Rc<PyGenerator>,
        sent: &Object,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> GenNext {
        // SAFETY: the caller's contract; an armed generator's flag is its
        // own.
        unsafe {
            match g.armed.get() {
                0 => {}
                ARMED_LAZY => return GenNext::Declined,
                ARMED_RUN if !crate::trace::eval_frame_record_active() => {
                    let mut v = std::mem::ManuallyDrop::new(crate::clone_hot(sent));
                    match self.gen_armed_run(g, &raw mut *v, snap_gen, dead, depth_cell, 0, false) {
                        Some(Ok(v)) => return GenNext::Yielded(v),
                        Some(Err(next)) => return next,
                        // (Untouched: the value is still here.)
                        None => crate::drop_hot(std::mem::ManuallyDrop::into_inner(v)),
                    }
                }
                _ => {}
            }
            let next = self.gen_fast_send(g, crate::clone_hot(sent), snap_gen, 0, dead);
            if matches!(next, GenNext::Yielded(_)) {
                Self::gen_arm_sent(g);
            }
            next
        }
    }

    /// Arm `g`, which a `send` through its fast steps left at a `yield` of
    /// its own, for the next one's [`Self::gen_armed_run`], when its native
    /// code enters there and nothing of it lately stopped partway.
    ///
    /// # Safety
    ///
    /// `g` is suspended, nothing borrowing its state.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    unsafe fn gen_arm_sent(g: &Rc<PyGenerator>) {
        use std::sync::atomic::Ordering::Relaxed;
        if g.chain.get() != 0 {
            return;
        }
        // SAFETY: the caller's contract; the view ends here.
        let GeneratorState::Suspended(frame) = (unsafe { &mut *g.state_raw().as_ptr() }) else {
            return;
        };
        frame.shed_idle_shell();
        let frame: &Frame = frame;
        let (code, pc) = (&frame.code, frame.pc as usize);
        let Some(ext) = crate::code_vm_ext_existing(code) else {
            return;
        };
        let Some(native) = ext.frame_jit.get(frame.locals.len()) else {
            return;
        };
        if ext.gen_stalls.load(Relaxed) == 0
            && ext.gen_fast.load(Relaxed) & (RELAYS | NEVER_STEPS) == 0
            && !frame.sent_consumed
            && !frame.has_saved_exc_info()
            && frame.parked_native.is_none()
            && native.enters_at(pc)
            && native.entry_at(pc, frame.stack.len() + 1, frame.stack.capacity()) != 0
            && crate::yield_from_resend(&code.instructions, pc).is_none()
        {
            note_lean_pc(ext, pc, true);
            Self::gen_arm(g, frame, ARMED_RUN);
        }
    }

    /// [`Self::gen_armed_next`] of a generator armed to run its body's
    /// native code: the yielded value, or what else the run came to.
    /// `None` touched nothing. The value at `sent` goes in (`None` when
    /// null), moved out of there once the run is under way. `fresh` is a
    /// generator armed as [`ARMED_FRESH`]: its first resume, from where
    /// its call left its frame.
    ///
    /// # Safety
    ///
    /// As [`Self::gen_armed_next`]'s.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) unsafe fn gen_armed_run(
        &mut self,
        g: &Rc<PyGenerator>,
        sent: *mut Object,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
        depth: u8,
        fresh: bool,
    ) -> Option<Result<Object, GenNext>> {
        // SAFETY: an armed generator is suspended, its frame its own, and
        // nothing borrows its state (whatever does disarms it); the box
        // moves between the variants without drop glue.
        unsafe {
            // (`depth` nonzero: stepped from another generator's native
            // step, which has no depth cell; see `gen_nested_next`.)
            if depth == 0 {
                if depth_cell.is_null()
                    || (*depth_cell).get() + 2 >= crate::recursion::recursion_limit()
                {
                    return None;
                }
            } else if !nest_ok(depth)
                || crate::recursion::current_depth() + usize::from(depth) + 2
                    >= crate::recursion::recursion_limit()
            {
                return None;
            }
            // (A fresh one's first resume is an observer's to see.)
            if fresh && crate::trace::any_observers_active() {
                return None;
            }
            let state = g.state_raw().as_ptr();
            let boxed = match &mut *state {
                GeneratorState::Suspended(boxed) if !fresh => boxed,
                GeneratorState::Created(boxed) if fresh => boxed,
                _ => return None,
            };
            let frame: *mut Frame = &raw mut **boxed;
            let code: *const CodeObject = Rc::as_ptr(&(*frame).code);
            let ext = crate::code_vm_ext_existing(&*code)?;
            let native = ext.frame_jit.get((*frame).locals.len())?;
            let pc = (*frame).pc;
            let (len, cap) = ((*frame).stack.len(), (*frame).stack.capacity());
            let at_start = native.entry_at(pc as usize, len + 1, cap);
            if at_start == 0 {
                return None;
            }
            // Committed: the generator runs. (The sent value goes in the
            // slot past the stack's top, which `entry_at` found room for.)
            let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) =
                std::ptr::read(state)
            else {
                unreachable!("checked above");
            };
            std::ptr::write(state, GeneratorState::Running);
            if fresh {
                (*frame).gen_first_resume = true;
            }
            let stack = (*frame).stack.as_mut_ptr();
            stack.add(len).write(if sent.is_null() {
                Object::None
            } else {
                sent.read()
            });
            let mut st = std::mem::ManuallyDrop::new(crate::frame_jit::State {
                locals: (*frame).locals.as_mut_ptr(),
                stack,
                len: len + 1,
                cap,
                pc: pc as usize,
                last: pc as usize,
                countdown: std::ptr::addr_of_mut!(self.gil_countdown),
                snap_gen,
                maybe_dead: dead,
                interp: std::ptr::from_ref(self),
                out: 0,
                depth_cell: std::ptr::null(),
                err: None,
                frame,
                sw: std::ptr::null_mut(),
                gen_depth: depth,
                direct: false,
                gen_lazy: false,
                gen_step: true,
                lazy: std::ptr::null_mut(),
                lazy_depth: 0,
                lazy_last: std::ptr::null_mut(),
                inl_call: std::ptr::null(),
                inl_gone: false,
                no_direct: true,
                in_rec: false,
                at_start,
                clean: false,
                wait_pc: usize::MAX,
                wait_pending: None,
                outer_lazy: 0,
                fold: std::ptr::null(),
                caught: false,
                tried: 0,
            });
            let status = native.enter(&mut st);
            if status == crate::frame_jit::DIRECT_YIELD {
                // (The error slot is empty: nothing in the state to drop.)
                debug_assert!(st.err.is_none() && matches!(*state, GeneratorState::Running));
                let (len, next) = (st.len - 1, st.pc as u32 + 1);
                let v = stack.add(len).read();
                (*frame).stack.set_len(len);
                (*frame).pc = next;
                if fresh {
                    // (Armed for the next resume where one has come clean
                    // from this `yield`, unless something looked at the
                    // generator meanwhile.)
                    (*frame).gen_first_resume = false;
                    if g.armed.get() == ARMED_FRESH {
                        // (A `for` walk's next step is the walk's own,
                        // which arms it in turn.)
                        let on = lean_pc(ext, next as usize)
                            && ext.gen_walk.load(std::sync::atomic::Ordering::Relaxed) & WALK_FOR
                                == 0;
                        g.armed.set(if on { ARMED_RUN } else { 0 });
                        if !on {
                            Self::gen_arm_yf(g, &*frame);
                        }
                    }
                } else {
                    // (At a `yield` no resume has come clean from yet, the
                    // checks are to make; one in a `yield from` over a
                    // sequence has its own step, and a walk that ran on
                    // to a plain `yield` is armed to run from there.)
                    let yf = g.armed.get() == ARMED_YF;
                    if yf || next != pc {
                        if !lean_pc(ext, next as usize) {
                            g.armed.set(0);
                            Self::gen_arm_yf(g, &*frame);
                        } else if yf {
                            g.armed.set(ARMED_RUN);
                        }
                    }
                }
                std::ptr::write(state, GeneratorState::Suspended(boxed));
                return Some(Ok(v));
            }
            // (The state stays where it is: its error, if it has one, is
            // taken there, and what is left of it drops here.)
            let next = self.gen_armed_ran(g, boxed, &mut st, status, ext, pc, depth);
            std::mem::ManuallyDrop::drop(&mut st);
            Some(Err(next))
        }
    }

    /// The end of [`Self::gen_armed_run`]'s run from `pc`, stopped with
    /// `status` at anything but a `yield`: the body's return, or wherever
    /// its native code left off, for the long path to go on from.
    #[cfg(feature = "jit")]
    #[inline(never)]
    unsafe fn gen_armed_ran(
        &mut self,
        g: &Rc<PyGenerator>,
        mut boxed: Box<Frame>,
        st: &mut crate::frame_jit::State,
        status: u32,
        ext: &crate::CodeConstObjects,
        pc: u32,
        depth: u8,
    ) -> GenNext {
        g.armed.set(0);
        let (snap_gen, dead) = (st.snap_gen, st.maybe_dead);
        let code: *const CodeObject = Rc::as_ptr(&boxed.code);
        // SAFETY: the frame holds its code.
        match unsafe { Self::gen_native_ran(&mut boxed, &*code, st, status) } {
            Ok((v, false)) => {
                Self::park_stepped(g, boxed);
                GenNext::Yielded(v)
            }
            Ok((v, true)) => {
                self.retire_gen(g, boxed);
                GenNext::Exhausted(v)
            }
            Err(at) => {
                // (A first resume that stopped partway: the next fresh
                // generator of the body takes the long path's checks.)
                if boxed.gen_first_resume {
                    ext.gen_fresh.store(0, std::sync::atomic::Ordering::Relaxed);
                }
                self.gen_lean_stopped(g, boxed, ext, pc, at, snap_gen, depth, dead)
            }
        }
    }

    /// A `for` walk's step (see [`Self::gen_for_walk_step`]) on the frame
    /// of `g`, armed for it: the item, or `None` with nothing touched.
    ///
    /// # Safety
    ///
    /// As [`Self::gen_armed_next`]'s.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) unsafe fn gen_armed_walk(g: &Rc<PyGenerator>, armed: u8) -> Option<Object> {
        if crate::trace::any_observers_active() {
            return None;
        }
        // SAFETY: an armed walk's frame is its own, its stack the loop's
        // iterator alone and local `v` in range; nothing runs code between
        // the peeks and their last use, and what the store displaces
        // leaves after it.
        unsafe {
            let GeneratorState::Suspended(frame) = &mut *g.state_raw().as_ptr() else {
                return None;
            };
            let Object::Iter(it) = &*frame.stack.as_ptr() else {
                return None;
            };
            let item = match it.peek_mut()? {
                PyIterator::List { items, index, .. } => {
                    let item = crate::clone_hot(items.peek()?.get(*index)?);
                    *index += 1;
                    item
                }
                PyIterator::Tuple { items, index } => {
                    let item = crate::clone_hot(items.get(*index)?);
                    *index += 1;
                    item
                }
                PyIterator::Range {
                    current,
                    stop,
                    step,
                } if *step > 0 && *current < *stop => {
                    let v = *current;
                    *current += *step;
                    Object::Int(v)
                }
                _ => return None,
            };
            let v = usize::from(armed - ARMED_WALK);
            let slot = frame.locals.as_mut_ptr().add(v);
            let old = std::ptr::replace(slot, crate::clone_hot(&item));
            crate::drop_hot(old);
            Some(item)
        }
    }

    /// Arm `g`, whose `frame` just came to rest, as [`ARMED_YF`] if it
    /// rests in a `yield from` over a native iterator.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn gen_arm_yf(g: &PyGenerator, frame: &Frame) {
        // (What a run of the body's native code from here takes: see
        // `gen_arm_sent`.)
        if frame
            .stack
            .last()
            .is_some_and(crate::seqiter::steps_quietly)
            && g.chain.get() == 0
            && !frame.sent_consumed
            && !frame.has_saved_exc_info()
            && frame.parked_native.is_none()
            && crate::yield_from_resend(&frame.code.instructions, frame.pc as usize).is_some()
        {
            Self::gen_arm(g, frame, ARMED_YF);
        }
    }

    /// The step of `g`, armed as [`ARMED_YF`]: its delegate's next item
    /// (see [`Self::yield_from_iter_item`]), the frame untouched, as a
    /// `SEND` of `None` to the iterator and the `YIELD_VALUE` after it
    /// leave things. `None` touched nothing: the iterator's end, which the
    /// body's native code takes from here ([`Self::gen_armed_run`]), or
    /// anything else the item's step leaves to the resume.
    ///
    /// # Safety
    ///
    /// As [`Self::gen_armed_next`]'s.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) unsafe fn gen_armed_yf(&self, g: &Rc<PyGenerator>) -> Option<Object> {
        // SAFETY: an armed generator is suspended and nothing borrows its
        // state; the step runs no code.
        unsafe {
            match &*g.state_raw().as_ptr() {
                GeneratorState::Suspended(frame) if !crate::trace::any_observers_active() => {
                    let it = frame.stack.last()?;
                    let code: &CodeObject = &*Rc::as_ptr(&frame.code);
                    self.yield_from_iter_item(frame, code, frame.pc as usize, it)
                }
                _ => None,
            }
        }
    }

    /// Arm `g` (see [`Self::gen_armed_next`]), resting at the `yield` its
    /// last resume came to, as `how`, if nothing but the generator can
    /// reach its frame.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn gen_arm(g: &PyGenerator, frame: &Frame, how: u8) {
        if frame.shell_cache.is_none()
            && frame.py_frame.is_none()
            && !frame.locals.is_shared()
            && !g.track_deferred.get()
            && g.kind == crate::object::CoroutineKind::Generator
        {
            g.armed.set(how);
        }
    }

    /// A resume of [`Self::gen_lean_resume`]'s kind, from `pc`, that
    /// stopped partway at `at`: the long path's again, until a resume
    /// there runs clean.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gen_lean_stopped(
        &mut self,
        g: &Rc<PyGenerator>,
        boxed: Box<Frame>,
        ext: &crate::CodeConstObjects,
        pc: u32,
        at: usize,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> GenNext {
        note_lean_pc(ext, pc as usize, false);
        ext.gen_stalls
            .store(1, std::sync::atomic::Ordering::Relaxed);
        self.gen_resume_rest(g, boxed, ext, pc, false, at, snap_gen, depth, None, dead)
    }

    /// [`Self::gen_walk_step`] of `g`, suspended or fresh in `state`
    /// (its body `code`, whose recorded walk is `walk`, scanned here if it
    /// isn't yet): the step's item with `g` left suspended at the walk's
    /// `yield`, or its end with `g` finished. `None` with nothing touched
    /// when the body is no walk or the step declines.
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn gen_walk_apply(
        &self,
        g: &Rc<PyGenerator>,
        state: &mut GeneratorState,
        code: &CodeObject,
        ext: &crate::CodeConstObjects,
        walk: u32,
    ) -> Option<GenNext> {
        let walk = if walk == 0 {
            walk_scan(code, ext)
        } else {
            walk
        };
        if walk <= 1 {
            return None;
        }
        let first = matches!(state, GeneratorState::Created(_));
        let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) = &mut *state
        else {
            return None;
        };
        match self.gen_walk_step(boxed, code, walk, first) {
            Walk::No => None,
            Walk::Item(v) => {
                if first {
                    let GeneratorState::Created(boxed) =
                        std::mem::replace(state, GeneratorState::Running)
                    else {
                        unreachable!("checked above");
                    };
                    Self::park_stepped(g, boxed);
                }
                Some(GenNext::Yielded(v))
            }
            Walk::End => {
                let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) =
                    std::mem::replace(state, GeneratorState::Running)
                else {
                    unreachable!("checked above");
                };
                self.retire_gen(g, boxed);
                Some(GenNext::Exhausted(Object::None))
            }
        }
    }

    /// [`Self::gen_walk_apply`] for a consumer with only the generator in
    /// hand (a drain, whose folding resume would run the walk's reads as
    /// calls): `None` with nothing touched for any other generator.
    #[cfg(feature = "jit")]
    pub(crate) fn gen_walk_next(&self, g: &Rc<PyGenerator>) -> Option<GenNext> {
        if g.chain.get() != 0 {
            return None;
        }
        // SAFETY: nothing below reaches the cell again until `state`'s
        // last use (`peek_mut` rejects a live guard or shared cells).
        let state = unsafe { g.state_run().peek_mut() }?;
        let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) = &*state else {
            return None;
        };
        // SAFETY: the frame's code outlives the step.
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&boxed.code) };
        let ext = crate::code_vm_ext_existing(code)?;
        let walk = ext.gen_walk.load(std::sync::atomic::Ordering::Relaxed);
        if walk == 1 {
            return None;
        }
        self.gen_walk_apply(g, state, code, ext, walk)
    }

    /// One step of a generator in a sequence walk (`walk`, see
    /// [`walk_scan`]) taken on its frame, with no resume: suspended at the
    /// walk's `yield`, what its resume would do up to the next `yield`
    /// (`i += 1; v = seq[i]; yield v`); fresh (`first`), what its first
    /// would (`i = 0; v = seq[0]; yield v`); parked at the walk's read by
    /// a fast step that stopped there (its operands on the stack, the sent
    /// value consumed), the read and what follows it. The frame is left
    /// at the walk's `yield`. Only where `seq[i]` is a pure leaf
    /// `__getitem__`'s to answer (see [`Self::leaf_item`]): the frame's
    /// locals are left as the body's own stores leave them. A plain
    /// sequence's own index miss there is [`Walk::End`] when the body's
    /// handler only returns (the `IndexError` raised, caught and dropped
    /// unseen). [`Walk::No`] with nothing touched for anything else:
    /// another receiver, a frame with state of its own, an observer.
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn gen_walk_step(&self, frame: &mut Frame, code: &CodeObject, walk: u32, first: bool) -> Walk {
        use std::sync::atomic::Ordering;
        if walk & WALK_FOR != 0 {
            return if first {
                Walk::No
            } else {
                self.gen_for_walk_step(frame, code, walk)
            };
        }
        let k = (walk & 0xffff) as usize - 2;
        let pc = frame.pc as usize;
        let at_read = !first && pc == k + 2;
        let placed = if first {
            pc == 1 && walk & WALK_FIRST != 0 && frame.stack.is_empty() && !frame.sent_consumed
        } else if at_read {
            frame.sent_consumed && frame.stack.len() == 2
        } else {
            pc == k + 6 && !frame.sent_consumed
        };
        if !placed
            || frame.py_frame.is_some()
            || frame.has_saved_exc_info()
            || frame.parked_native.is_some()
            || frame
                .shell_cache
                .as_ref()
                .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
            || crate::trace::eval_frame_record_active()
        {
            return Walk::No;
        }
        let ins = &code.instructions;
        let (seq, i, v) = (
            ins[k].arg as usize,
            ins[k + 1].arg as usize,
            ins[k + 3].arg as usize,
        );
        // SAFETY: a suspended generator's frame, which nothing else holds;
        // the evaluation below is pure, and what the step displaces (whose
        // release may run a finalizer) leaves after the views' last use.
        let Some(locals) = (unsafe { frame.locals.peek_mut() }) else {
            return Walk::No;
        };
        if locals.len() < code.varnames.len() {
            return Walk::No;
        }
        // The read's operands: the stack's when the frame rests there.
        let (recv, next) = if at_read {
            let Object::Int(n) = frame.stack[1] else {
                return Walk::No;
            };
            (&frame.stack[0], n)
        } else if first {
            (&locals[seq], 0)
        } else {
            let Object::Int(now) = locals[i] else {
                return Walk::No;
            };
            match now.checked_add(1) {
                Some(n) => (&locals[seq], n),
                None => return Walk::No,
            }
        };
        if next < 0 {
            return Walk::No;
        }
        match self.leaf_item(recv, next, false) {
            Some(Some(item)) => {
                let old = std::mem::replace(&mut locals[v], crate::clone_hot(&item));
                let mut popped = None;
                if at_read {
                    popped = frame.stack.pop().zip(frame.stack.pop());
                    frame.sent_consumed = false;
                } else {
                    locals[i] = Object::Int(next);
                }
                frame.pc = (k + 6) as u32;
                drop(popped);
                drop(old);
                Walk::Item(item)
            }
            Some(None) if walk & WALK_END != 0 && self.walk_catches(frame) => Walk::End,
            _ => Walk::No,
        }
    }

    /// [`Self::gen_for_walk_step`] of `g` (its body's recorded walk
    /// `walk`) when it is suspended in a `for` walk: the step's item, or
    /// its end with `g` finished. `None` with nothing touched otherwise.
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn gen_for_walk_next(&self, g: &Rc<PyGenerator>, walk: u32) -> Option<GenNext> {
        if walk & WALK_FOR == 0 || g.chain.get() != 0 {
            return None;
        }
        // SAFETY: nothing below reaches the cell again until `state`'s
        // last use (`peek_mut` rejects a live guard or shared cells).
        let state = unsafe { g.state_run().peek_mut() }?;
        let GeneratorState::Suspended(boxed) = &mut *state else {
            return None;
        };
        // SAFETY: the frame's code outlives the step.
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&boxed.code) };
        match self.gen_for_walk_step(boxed, code, walk) {
            Walk::No => None,
            Walk::Item(v) => {
                Self::gen_arm_walk(g, boxed, code, walk);
                Some(GenNext::Yielded(v))
            }
            Walk::End => {
                let GeneratorState::Suspended(boxed) =
                    std::mem::replace(state, GeneratorState::Running)
                else {
                    unreachable!("checked above");
                };
                self.retire_gen(g, boxed);
                Some(GenNext::Exhausted(Object::None))
            }
        }
    }

    /// Arm `g`, whose `for` walk just stepped, for its next step (see
    /// [`Self::gen_armed_walk`]).
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn gen_arm_walk(g: &PyGenerator, frame: &Frame, code: &CodeObject, walk: u32) {
        let v = walk_local(code, (walk & 0xffff) as usize - 2);
        let Some(Object::Iter(it)) = frame.stack.last() else {
            return;
        };
        // SAFETY: read and let go at once, under the GIL.
        let steps = matches!(
            unsafe { it.peek() },
            Some(PyIterator::List { .. } | PyIterator::Tuple { .. } | PyIterator::Range { .. })
        );
        if steps && v < usize::from(ARMED_YF - ARMED_WALK) {
            Self::gen_arm(g, frame, ARMED_WALK + v as u8);
        }
    }

    /// [`Self::gen_for_walk_next`] of `g` while fresh (`state`, not yet
    /// started): its first step by [`Self::gen_for_walk_first`], `g` left
    /// suspended at the walk's `yield` or finished. `None` with nothing
    /// touched for anything else. (Out of line: the suspended walk's
    /// steps keep their registers.)
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn gen_for_walk_start(&self, g: &Rc<PyGenerator>, walk: u32) -> Option<GenNext> {
        if g.chain.get() != 0 {
            return None;
        }
        // SAFETY: nothing below reaches the cell again until `state`'s
        // last use (`peek_mut` rejects a live guard or shared cells).
        let state = unsafe { g.state_run().peek_mut() }?;
        let GeneratorState::Created(boxed) = &mut *state else {
            return None;
        };
        // SAFETY: the frame's code outlives the step.
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&boxed.code) };
        let step = self.gen_for_walk_first(boxed, code, walk);
        if matches!(step, Walk::No) {
            return None;
        }
        let GeneratorState::Created(boxed) = std::mem::replace(state, GeneratorState::Running)
        else {
            unreachable!("checked above");
        };
        Some(match step {
            Walk::Item(v) => {
                // (The next fresh generator of the body is made armed for
                // its native code, which makes the same first step: see
                // `ARMED_FRESH`.)
                if let Some(ext) = crate::code_vm_ext_existing(code) {
                    use std::sync::atomic::Ordering::Relaxed;
                    if ext.gen_fresh.load(Relaxed) == 0
                        && ext.frame_jit.get(boxed.locals.len()).is_some()
                    {
                        ext.gen_fresh.store(1, Relaxed);
                    }
                }
                Self::gen_arm_walk(g, &boxed, code, walk);
                Self::park_stepped(g, boxed);
                GenNext::Yielded(v)
            }
            _ => {
                self.retire_gen(g, boxed);
                GenNext::Exhausted(Object::None)
            }
        })
    }

    /// [`Self::gen_for_walk_step`] for a fresh generator whose body starts
    /// its walk at once over a parameter (`def gen(t): for x in t: yield
    /// x`, its prologue `POP_TOP; RESUME; LOAD_FAST t; GET_ITER` up to the
    /// walk's `FOR_ITER`) holding a list, tuple or range: the parameter's
    /// native iterator made as `GET_ITER` makes it and left on the frame's
    /// stack, the frame at the walk's `yield`, then the walk's step taken
    /// from there, where the first resume ran the body's native code.
    /// [`Walk::No`] with nothing touched for anything else.
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn gen_for_walk_first(&self, frame: &mut Frame, code: &CodeObject, walk: u32) -> Walk {
        use std::sync::atomic::Ordering;
        let r = (walk & 0xffff) as usize - 2;
        let ins = &code.instructions;
        // (The loop's `FOR_ITER`, ahead of the named store, fused or not.)
        let k = if ins[r - 2].op == OpCode::StoreFastLoadFast {
            r - 3
        } else {
            r - 4
        };
        // (The prologue's shape is the walk's verdict: see `for_walk_scan`.)
        let pc = frame.pc as usize;
        if pc + 4 != k
            || frame.sent_consumed
            || !frame.stack.is_empty()
            || frame.py_frame.is_some()
            || frame.has_saved_exc_info()
            || frame.parked_native.is_some()
            || frame
                .shell_cache
                .as_ref()
                .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
            || crate::trace::any_observers_active()
            || crate::trace::eval_frame_record_active()
        {
            return Walk::No;
        }
        let a = ins[pc + 2].arg as usize;
        let it = {
            // SAFETY: a fresh generator's frame, which nothing else holds;
            // the read only counts a reference.
            let Some(locals) = (unsafe { frame.locals.peek_mut() }) else {
                return Walk::No;
            };
            match locals.get(a) {
                Some(v @ (Object::List(_) | Object::Tuple(_) | Object::Range(_))) => {
                    match v.make_iter() {
                        Ok(it) => it,
                        Err(_) => return Walk::No,
                    }
                }
                _ => return Walk::No,
            }
        };
        frame
            .stack
            .push(Object::Iter(Rc::new(crate::sync::RefCell::new(it))));
        frame.pc = r as u32;
        match self.gen_for_walk_step(frame, code, walk) {
            Walk::No => {
                // (Back as it was: the fresh iterator frees nothing.)
                drop(frame.stack.pop());
                frame.pc = pc as u32;
                Walk::No
            }
            done => done,
        }
    }

    /// One step of a generator suspended in a `for` walk (`walk`, see
    /// [`for_walk_scan`]) taken on its frame, with no resume: what its
    /// resume would do up to the next `yield` (`v = next(it); yield v`)
    /// when the loop's iterator, the frame's only stack item, is a list,
    /// tuple, range or plain dict keys iterator. The frame stays at the
    /// walk's `yield`. Its iterator's end is [`Walk::End`] when nothing
    /// else holds the iterator. [`Walk::No`] with nothing touched for anything else:
    /// another iterator, a frame with state of its own, an observer (who
    /// sees the body's lines and resumes).
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn gen_for_walk_step(&self, frame: &mut Frame, code: &CodeObject, walk: u32) -> Walk {
        use std::sync::atomic::Ordering;
        let r = (walk & 0xffff) as usize - 2;
        if frame.pc as usize != r
            || frame.sent_consumed
            || frame.stack.len() != 1
            || frame.py_frame.is_some()
            || frame.has_saved_exc_info()
            || frame.parked_native.is_some()
            || frame
                .shell_cache
                .as_ref()
                .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
            || crate::trace::any_observers_active()
            || crate::trace::eval_frame_record_active()
        {
            return Walk::No;
        }
        let v = walk_local(code, r);
        // SAFETY: a suspended generator's frame, which nothing else holds;
        // what the store displaces (whose release may run a finalizer)
        // leaves after the frame's last use.
        let Some(locals) = (unsafe { frame.locals.peek_mut() }) else {
            return Walk::No;
        };
        if v >= locals.len() {
            return Walk::No;
        }
        let Object::Iter(it) = &frame.stack[0] else {
            return Walk::No;
        };
        // The loop's exit only pops the iterator and returns `None`: its
        // end is the generator's when nothing else holds the iterator.
        let end = || {
            if Rc::strong_count(it) == 1 {
                Walk::End
            } else {
                Walk::No
            }
        };
        // (A list's item in line: the common walk. Its end, which would
        // detach it, is left to the frame's release.)
        // SAFETY: nothing runs code between the peeks and their last use
        // (an item's clone only counts a reference).
        let listed = match unsafe { it.peek_mut() } {
            Some(PyIterator::List { items, index, .. }) => {
                let Some(items) = (unsafe { items.peek() }) else {
                    return Walk::No;
                };
                let item = items.get(*index).cloned();
                if item.is_some() {
                    *index += 1;
                }
                Some(item)
            }
            // (A tuple's and an ascending range's likewise, ends included:
            // neither frees anything.)
            Some(PyIterator::Tuple { items, index }) => {
                let item = items.get(*index).cloned();
                if item.is_some() {
                    *index += 1;
                }
                Some(item)
            }
            Some(PyIterator::Range {
                current,
                stop,
                step,
            }) if *step > 0 => {
                if *current < *stop {
                    let v = *current;
                    *current += *step;
                    Some(Some(Object::Int(v)))
                } else {
                    Some(None)
                }
            }
            Some(_) => None,
            None => return Walk::No,
        };
        let item = match match listed {
            Some(item) => Some(item),
            None => send_iter_step(it),
        } {
            Some(Some(item)) => item,
            Some(None) => return end(),
            None => return Walk::No,
        };
        let old = std::mem::replace(&mut locals[v], crate::clone_hot(&item));
        drop(old);
        Walk::Item(item)
    }

    /// Whether `IndexError`, as `frame`'s body reads the name, is the
    /// builtin class (see [`walk_ends_at`]): its plain globals don't hold
    /// the name and its builtins hold the class.
    #[cfg(feature = "jit")]
    fn walk_catches(&self, frame: &Frame) -> bool {
        let key = crate::object::StrKey("IndexError");
        if self.globals_missing_owner(&frame.globals).is_some() {
            return false;
        }
        let Ok(globals) = frame.globals.try_borrow() else {
            return false;
        };
        if globals.get(&key).is_some() {
            return false;
        }
        let Ok(builtins) = frame.builtins.try_borrow() else {
            return false;
        };
        matches!(builtins.get(&key), Some(Object::Type(t))
            if Rc::ptr_eq(t, &crate::builtin_types::builtin_types().index_error))
    }

    /// [`Self::gen_native_next`] for a generator suspended where its body's
    /// native code has resumed before and come to a `yield` or `return`
    /// ([`lean_pc`]). That resume settled everything about the code
    /// and the pc (no `yield from` rests there, the native code enters
    /// there, the body's verdict), so this one asks only what can change
    /// between two resumes: the frame's own extra state, the room on its
    /// stack, the recorder, the recursion depth, and a body that lately
    /// stopped partway (its stalls are the long path's to count). `None`
    /// with nothing touched for anything else.
    ///
    /// # Safety
    ///
    /// `state` is `g`'s state, which nothing else borrows, and
    /// `depth_cell` the running thread's depth cell.
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn gen_lean_resume(
        &mut self,
        g: &Rc<PyGenerator>,
        state: &mut GeneratorState,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<GenNext> {
        use std::sync::atomic::Ordering;
        let GeneratorState::Suspended(boxed) = &*state else {
            return None;
        };
        // SAFETY: the frame's code outlives the step (as in
        // `gen_fast_step`).
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&boxed.code) };
        let ext = crate::code_vm_ext_existing(code)?;
        // A sequence walk steps on its frame, with no resume. (A `for`
        // walk's step was `gen_native_next`'s first try.)
        let walk = ext.gen_walk.load(Ordering::Relaxed);
        if walk != 1 && walk & WALK_FOR == 0 {
            if let Some(next) = self.gen_walk_apply(g, state, code, ext, walk) {
                return Some(next);
            }
        }
        let GeneratorState::Suspended(boxed) = &mut *state else {
            return None;
        };
        let frame: &mut Frame = boxed;
        let pc = frame.pc as usize;
        // (First what turns most others away: a generator resting in a
        // `yield from`, or one whose body has yet to resume clean.)
        if !lean_pc(ext, pc) {
            return None;
        }
        // SAFETY: as in `gen_fast_step`.
        let locals = unsafe { frame.locals.peek_mut() }?;
        let native = ext.frame_jit.get(locals.len())?;
        let (depth, cap) = (frame.stack.len(), frame.stack.capacity());
        if frame.sent_consumed
            || frame.py_frame.is_some()
            || frame.has_saved_exc_info()
            || frame.parked_native.is_some()
            || frame
                .shell_cache
                .as_ref()
                .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
            || crate::trace::eval_frame_record_active()
            || ext.gen_stalls.load(Ordering::Relaxed) != 0
            || depth + 2 > cap
            || cap < native.lean_cap()
            // SAFETY: the caller's contract.
            || unsafe { (*depth_cell).get() } + 2 >= crate::recursion::recursion_limit()
        {
            return None;
        }
        let locals = locals.as_mut_ptr();
        // Committed: the generator runs.
        let GeneratorState::Suspended(mut boxed) =
            std::mem::replace(state, GeneratorState::Running)
        else {
            unreachable!("checked above");
        };
        let frame: &mut Frame = &mut boxed;
        frame.gen_first_resume = false;
        frame.stack.push_fast(Object::None);
        // SAFETY: the checks above, and the resume that set the note.
        let ran = unsafe { self.gen_native_run(frame, native, locals, snap_gen, 0, dead) };
        Some(match ran {
            Ok((v, false)) => {
                // (At a `yield` a resume has come clean from, this one's
                // checks are the next one's. A loop that may relay a
                // generator's items has its chain to try first each time.)
                // (A body that does work on each item of a generator it
                // loops over has no chain: its resume is its own code's.)
                if lean_pc(ext, boxed.pc as usize)
                    && ext.gen_fast.load(Ordering::Relaxed) & RELAYS == 0
                    && (walk & WALK_FOR == 0
                        || !matches!(boxed.stack.last(), Some(Object::Generator(_))))
                {
                    boxed.shed_idle_shell();
                    Self::gen_arm(g, &boxed, ARMED_RUN);
                }
                Self::park_stepped(g, boxed);
                GenNext::Yielded(v)
            }
            Ok((v, true)) => {
                self.retire_gen(g, boxed);
                GenNext::Exhausted(v)
            }
            Err(at) => self.gen_lean_stopped(g, boxed, ext, pc as u32, at, snap_gen, 0, dead),
        })
    }

    /// The next item of `it`, the native iterator a generator's suspended
    /// `frame` (at `pc` of `code`) rests on in a `yield from`, when stepping
    /// it runs no code and doesn't end it (see `gen_native_next`).
    #[inline]
    pub(crate) fn yield_from_iter_item(
        &self,
        frame: &Frame,
        code: &CodeObject,
        pc: usize,
        it: &Object,
    ) -> Option<Object> {
        // (A loop's iterator tops the stack at a plain yield: only a
        // `yield from`'s resume point goes on.)
        let send = crate::yield_from_resend(&code.instructions, pc)?;
        self.yield_from_iter_step(frame, code, send, it)
    }

    /// [`Self::yield_from_iter_item`] past its resume-point check (`send`
    /// is the `SEND`'s pc).
    #[inline(never)]
    fn yield_from_iter_step(
        &self,
        frame: &Frame,
        code: &CodeObject,
        send: usize,
        recv: &Object,
    ) -> Option<Object> {
        use std::sync::atomic::Ordering;
        #[cfg(feature = "jit")]
        if frame.parked_native.is_some() {
            return None;
        }
        if code.instructions[send].arg & crate::GEN_SEND != 0
            || frame.sent_consumed
            || frame.py_frame.is_some()
            || frame.has_saved_exc_info()
            || frame
                .shell_cache
                .as_ref()
                .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
            || crate::trace::eval_frame_record_active()
        {
            return None;
        }
        let Object::Iter(it) = recv else {
            return self.quiet_step(recv).flatten();
        };
        // A list's item in line, the common delegate.
        // SAFETY: nothing runs code between the peeks and their last use
        // (an item's clone only counts a reference).
        if let Some(PyIterator::List { items, index, .. }) = unsafe { it.peek_mut() } {
            let v = unsafe { items.peek() }?.get(*index).map(crate::clone_hot)?;
            *index += 1;
            return Some(v);
        }
        let mut it = it.try_borrow_mut().ok()?;
        // A plain dict's entries, the dict unchanged and one left
        // (`KeysView.__iter__` over a mapping whose `__iter__` is its
        // dict's): the checked step's item.
        if matches!(&*it, PyIterator::DictKeys { .. }) {
            return it.dict_step_quiet(false).flatten();
        }
        match &mut *it {
            PyIterator::Range { .. } | PyIterator::Tuple { .. } => it.next_value(),
            // (A list's end detaches it and may free a subclass owner.)
            PyIterator::List { items, index, .. } => {
                let v = items.try_borrow().ok()?.get(*index).cloned()?;
                *index += 1;
                Some(v)
            }
            _ => {
                drop(it);
                self.quiet_step(recv).flatten()
            }
        }
    }

    /// Whether `gf`, a suspended generator's frame, holds no state but its
    /// stack and names (see [`Self::relay_level`]).
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn relay_bare(gf: &Frame) -> bool {
        !(gf.sent_consumed
            || gf.py_frame.is_some()
            || gf.has_saved_exc_info()
            || gf.has_step_err()
            || gf.parked_native.is_some()
            || gf.shell_cache.as_ref().is_some_and(|c| {
                c.has_materialized
                    .load(std::sync::atomic::Ordering::Relaxed)
            }))
    }

    /// Where `g` rests in a relay loop over another generator (`for x in
    /// inner: yield x`, the whole body, see [`for_walk_scan`], or a loop
    /// anywhere in it, see [`relay_scan`]), suspended with its inner
    /// generator on top of its stack and no state of its own (see
    /// [`Relay`]); nothing is touched. `LAZY` doesn't mind a generator no
    /// fast step runs, here or inside (see [`Self::relay_hold`]).
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn relay_level<const LAZY: bool>(g: &Rc<PyGenerator>, first: bool) -> Relay<'_> {
        use std::sync::atomic::Ordering;
        if g.chain.get() != 0 {
            return Relay::No;
        }
        // SAFETY: as in `gen_native_next`: nothing reaches the cell again
        // until the caller's last use of the state.
        let Some(state) = (unsafe { g.state_raw().peek_mut() }) else {
            return Relay::No;
        };
        let GeneratorState::Suspended(gf) = &*state else {
            return Relay::No;
        };
        // (A level further down with anything else on its stack, the
        // list its walk steps, say, is the chain's innermost at once;
        // the first level's loop is counted for it below.)
        let inner = match gf.stack.last() {
            Some(Object::Generator(d)) => Some(d),
            _ if first => None,
            _ => return Relay::No,
        };
        // SAFETY: the frame's code outlives the step.
        let code: &CodeObject = unsafe { &*Rc::as_ptr(&gf.code) };
        let Some(ext) = crate::code_vm_ext_existing(code) else {
            return Relay::No;
        };
        if !LAZY && ext.gen_fast.load(Ordering::Relaxed) & NEVER_STEPS != 0 {
            return Relay::No;
        }
        let r = gf.pc as usize;
        let walk = ext.gen_walk.load(Ordering::Relaxed);
        let ends = if walk & WALK_FOR != 0 {
            if r != (walk & 0xffff) as usize - 2 || gf.stack.len() != 1 {
                return Relay::No;
            }
            true
        } else {
            let relay = match ext.gen_relay.load(Ordering::Relaxed) {
                0 => relay_scan(code, ext),
                m => m,
            };
            if !relay_pc(relay, r) {
                return Relay::No;
            }
            false
        };
        let Some(d) = inner else {
            // A relay loop over something else (a range, a list): counted
            // against the loop.
            if !ends {
                relay_miss(ext, r);
            }
            return Relay::No;
        };
        if !LAZY && never_steps(d) {
            return Relay::Never(std::ptr::from_ref(d));
        }
        if !Self::relay_bare(gf) {
            return Relay::No;
        }
        let v = walk_local(code, r);
        // SAFETY: a suspended generator's frame, which nothing else holds.
        let slot = match unsafe { gf.locals.peek_mut() } {
            Some(locals) if v < locals.len() => std::ptr::from_mut(&mut locals[v]),
            _ => return Relay::No,
        };
        // (What follows moves the level on.)
        g.armed.set(0);
        let inner = std::ptr::from_ref(d);
        Relay::Level {
            state,
            inner,
            slot,
            ends,
        }
    }

    /// [`Self::gen_nested_next`] for a generator resting in a relay loop
    /// over another generator (see [`Self::relay_level`]), stepped from
    /// another generator's native step (`depth` deep): the inner generator
    /// steps, one level deeper, and its item is stored in the loop's name
    /// and yielded, as `g`'s own resume would after its `FOR_ITER` took
    /// it, with `g`'s frame held meanwhile but not run. (Resuming each
    /// level of a recursive walk to relay each item cost some 640
    /// instructions a level, three times what `gen_relay_chain` takes for
    /// the same walk from a compiled loop.) An inner generator that
    /// declines or stops partway leaves `g` as it was: `None` for its own
    /// resume in the first case, `Declined` for the general one in the
    /// second (which continues the inner generator from where it
    /// stopped). An inner generator's end is a whole-body relay's own
    /// end; any other body's resume goes on from its loop's exit (`None`).
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn gen_relay_nested(
        &mut self,
        g: &Rc<PyGenerator>,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
    ) -> Option<GenNext> {
        // (A chain the general path is resuming level by level is its
        // own; see `gen_relay_chain`.)
        // (The recursion limit is the innermost resume's to check, with
        // every level counted.)
        if self.relay_skip.get() != 0
            || self.relay_lazy.get() == Rc::as_ptr(g) as usize
            || !nest_ok(depth)
        {
            return None;
        }
        let Relay::Level {
            state,
            inner: d,
            slot,
            ends,
        } = Self::relay_level::<false>(g, true)
        else {
            return None;
        };
        if crate::trace::any_observers_active() || crate::trace::eval_frame_record_active() {
            return None;
        }
        // SAFETY: on the stack of `g`'s frame, which is held from here
        // (untouched while its generator is running).
        let dg = unsafe { &*d };
        // (Whether the inner generator rests on one in turn: the levels
        // below are walked down in one loop.)
        let deep = dg.chain.get() == 0
            // SAFETY: read and let go at once, under the GIL.
            && matches!(
                unsafe { dg.state_raw().peek() },
                Some(GeneratorState::Suspended(f)) if matches!(f.stack.last(), Some(Object::Generator(_)))
            );
        // `g` is running while its inner generator is (a body that reaches
        // for it finds it so, and a walk that comes back to it stops
        // there).
        let GeneratorState::Suspended(frame) = std::mem::replace(state, GeneratorState::Running)
        else {
            unreachable!("checked by `relay_level`");
        };
        if deep {
            return self.gen_relay_deep::<true>(
                g,
                frame,
                d,
                slot,
                ends,
                snap_gen,
                dead,
                std::ptr::null(),
                0,
                depth,
            );
        }
        match self.gen_nested_next(dg, snap_gen, depth + 1, dead) {
            GenNext::Yielded(item) => {
                // SAFETY: the frame's own local (its frame is held here,
                // untouched while its generator was running); what the
                // store displaces leaves after the frame's last use.
                let old = unsafe { std::mem::replace(&mut *slot, crate::clone_hot(&item)) };
                Self::park_stepped(g, frame);
                crate::drop_hot(old);
                // SAFETY: the running thread's own flag; `g` rests.
                if unsafe { (*dead).get() } {
                    unsafe { Self::relay_unyield(g, item) };
                    return Some(GenNext::Partial);
                }
                Some(GenNext::Yielded(item))
            }
            GenNext::Declined => {
                Self::park_stepped(g, frame);
                None
            }
            GenNext::Partial => {
                Self::park_stepped(g, frame);
                Some(GenNext::Declined)
            }
            // The loop's exit only pops the iterator and returns `None`.
            GenNext::Exhausted(_) if ends => {
                self.retire_gen(g, frame);
                Some(GenNext::Exhausted(Object::None))
            }
            GenNext::Exhausted(_) => {
                Self::park_stepped(g, frame);
                None
            }
        }
    }

    /// [`Self::gen_native_next`] for a generator resting in a relay loop
    /// over another generator (see [`Self::relay_level`]): the chain of
    /// such generators below it is walked down in a loop, each one marked
    /// running with its frame held here, the innermost that isn't in a
    /// relay loop stepped (through `gen_native_next`), and its item stored
    /// in each level's loop name on the way back up and yielded, as each
    /// level's resume would after its `FOR_ITER` took it: no frame but the
    /// innermost's resumes. Resuming each level's own frame to run
    /// `FOR_ITER`, the store and the `yield` costs 560 instructions a
    /// level an item, and stepping each through `gen_native_next` 330: a
    /// recursive walk of a tree pays it once for each ancestor of each
    /// item.
    ///
    /// An inner generator's end is a whole-body relay's own end (it
    /// retires, and its end goes on up); any other body finds its inner
    /// generator finished at its own resume, made here by its native
    /// code, whose `FOR_ITER` leaves the loop, and what that resume comes
    /// to goes on up in the ended one's place. A step that declines or
    /// stops partway (the innermost's, or such a resume's) leaves every
    /// level above it as it was, and `g` declined, with
    /// `Interpreter::relay_declined` naming it and
    /// `Interpreter::relay_stop` the generator that stopped: the levels
    /// are then resumed lazily one inside the other, down to that one,
    /// none of them walking its own chain on the way (see
    /// `Interpreter::relay_skip`).
    /// `None` with `g` as it was when `g` isn't in a relay loop, or is
    /// itself left to resume (its inner generator ended).
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn gen_relay_chain(
        &mut self,
        g: &Rc<PyGenerator>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
        level: u8,
    ) -> Option<GenNext> {
        // A level of a chain that declined as a whole, resumed lazily by
        // the level above it on the way down to the generator that
        // stopped the chain: its own chain would stop there too.
        if self.relay_skip.get() != 0 {
            return Some(GenNext::Declined);
        }
        // One whose innermost generator last ran lazily: its consumer
        // relays for it again.
        if self.relay_lazy.get() == Rc::as_ptr(g) as usize {
            return Some(GenNext::Declined);
        }
        let (state, d, slot, ends) = match Self::relay_level::<false>(g, true) {
            Relay::Level {
                state,
                inner,
                slot,
                ends,
            } => (state, inner, slot, ends),
            Relay::No => return None,
            // An inner generator nothing here steps: declined before it
            // is asked, as below.
            Relay::Never(d) => {
                self.relay_declined.set(Rc::as_ptr(g) as usize);
                // SAFETY: on the stack of a suspended frame.
                self.relay_stop.set(Rc::as_ptr(unsafe { &*d }) as usize);
                return Some(GenNext::Declined);
            }
        };
        if crate::trace::any_observers_active() || crate::trace::eval_frame_record_active() {
            return None;
        }
        // SAFETY: on the stack of `g`'s frame, which is held from here
        // (untouched while its generator is running).
        let dg = unsafe { &*d };
        // (Whether the inner generator rests on one in turn: the chain
        // may go on down.)
        let deep = level + 1 < CHAIN_LEVELS
            && dg.chain.get() == 0
            // SAFETY: read and let go at once, under the GIL.
            && matches!(
                unsafe { dg.state_raw().peek() },
                Some(GeneratorState::Suspended(f)) if matches!(f.stack.last(), Some(Object::Generator(_)))
            );
        // `g` is running while its inner generator is (a body that
        // reaches for it finds it so, and a chain that comes back to it
        // stops there).
        let GeneratorState::Suspended(frame) = std::mem::replace(state, GeneratorState::Running)
        else {
            unreachable!("checked by `relay_level`");
        };
        if deep {
            return self.gen_relay_deep::<false>(
                g, frame, d, slot, ends, snap_gen, dead, depth_cell, level, 0,
            );
        }
        // One level over a generator that steps itself (the commonest
        // relay): nothing is listed.
        match self.gen_native_next(dg, snap_gen, dead, depth_cell, level + 1) {
            GenNext::Yielded(item) => {
                // SAFETY: the frame's own local (its frame is held here,
                // untouched while its generator was running); what the
                // store displaces leaves after the frame's last use.
                let old = unsafe { std::mem::replace(&mut *slot, crate::clone_hot(&item)) };
                Self::park_stepped(g, frame);
                crate::drop_hot(old);
                // SAFETY: the running thread's own flag; `g` rests.
                if unsafe { (*dead).get() } {
                    unsafe { Self::relay_unyield(g, item) };
                    return Some(GenNext::Partial);
                }
                Some(GenNext::Yielded(item))
            }
            GenNext::Declined | GenNext::Partial => {
                Self::park_stepped(g, frame);
                self.relay_declined.set(Rc::as_ptr(g) as usize);
                // (On the stack of the frame just parked.)
                self.relay_stop.set(Rc::as_ptr(dg) as usize);
                Some(GenNext::Declined)
            }
            // The loop's exit only pops the iterator and returns `None`.
            GenNext::Exhausted(_) if ends => {
                self.retire_gen(g, frame);
                Some(GenNext::Exhausted(Object::None))
            }
            // (Its end is the `FOR_ITER`'s own to go on from, at `g`'s
            // resume.)
            GenNext::Exhausted(_) => {
                Self::park_stepped(g, frame);
                None
            }
        }
    }

    /// Hold the levels of the chain of relay loops that `g` rests in, from
    /// `g` down (as [`Self::gen_relay_chain`] walks them, whatever their
    /// bodies), in `levels`, each marked running: how many, and the
    /// generator the last one iterates. A chain deeper than the room goes
    /// on from that one's own resume.
    ///
    /// # Safety
    ///
    /// `g` stays alive and its levels untouched until they're let go.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) unsafe fn relay_hold(
        g: *const Rc<PyGenerator>,
        levels: &mut [std::mem::MaybeUninit<RelayHeld>],
    ) -> (usize, *const Rc<PyGenerator>) {
        let mut cur = g;
        let mut n = 0;
        // The last level's code and resting pc, its loop's name and
        // whether the loop's end is its own: a recursive generator's
        // levels mostly share them.
        let mut last: (*const CodeObject, u32, usize, bool) = (std::ptr::null(), 0, 0, false);
        while n < levels.len() {
            // SAFETY: `g`, or on the stack of a frame `levels` holds, its
            // state touched by nothing else until it's let go.
            unsafe {
                if n > 0 {
                    let cg: &Rc<PyGenerator> = &*cur;
                    let s = &mut *cg.state_run().as_ptr();
                    if let GeneratorState::Suspended(gf) = s {
                        if (Rc::as_ptr(&gf.code), gf.pc) == (last.0, last.1)
                            && cg.chain.get() == 0
                            && Self::relay_bare(gf)
                            && last.2 < gf.locals.len()
                        {
                            if let Some(Object::Generator(d)) = gf.stack.last() {
                                let inner = std::ptr::from_ref(d);
                                let slot = gf.locals.as_mut_ptr().add(last.2);
                                let GeneratorState::Suspended(frame) =
                                    std::mem::replace(s, GeneratorState::Running)
                                else {
                                    unreachable!("matched above");
                                };
                                levels[n].write(RelayHeld {
                                    g: cur,
                                    frame: Box::into_raw(frame),
                                    slot,
                                    ends: last.3,
                                });
                                n += 1;
                                cur = inner;
                                continue;
                            }
                        }
                    }
                }
                let Relay::Level {
                    state,
                    inner,
                    slot,
                    ends,
                } = Self::relay_level::<true>(&*cur, false)
                else {
                    break;
                };
                let GeneratorState::Suspended(frame) =
                    std::mem::replace(state, GeneratorState::Running)
                else {
                    unreachable!("checked by `relay_level`");
                };
                last = (
                    Rc::as_ptr(&frame.code),
                    frame.pc,
                    slot.offset_from(frame.locals.as_mut_ptr()) as usize,
                    ends,
                );
                levels[n].write(RelayHeld {
                    g: cur,
                    frame: Box::into_raw(frame),
                    slot,
                    ends,
                });
                n += 1;
                cur = inner;
            }
        }
        (n, cur)
    }

    /// A held level let go, resting as it did (see [`Self::relay_hold`]).
    ///
    /// # Safety
    ///
    /// `l` is held, and let go once.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) unsafe fn relay_rest(l: &RelayHeld) {
        // SAFETY: the caller's contract.
        unsafe { Self::park_stepped(&*l.g, Box::from_raw(l.frame)) }
    }

    /// `g`, resting in a relay loop whose `yield` just gave `item`, put
    /// back before that `yield`: storing the item displaced something that
    /// queued a finalizer, which runs before the body goes on. (A step
    /// stopped partway, for the general resume to continue.)
    ///
    /// # Safety
    ///
    /// `g` rests as [`Self::relay_rest`] leaves it, nothing looking at it.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn relay_unyield(g: &Rc<PyGenerator>, item: Object) {
        // SAFETY: the caller's contract.
        unsafe {
            let GeneratorState::Suspended(frame) = &mut *g.state_run().as_ptr() else {
                unreachable!("a relay level at rest");
            };
            frame.stack.push(item);
            frame.pc -= 1;
            frame.sent_consumed = true;
        }
    }

    /// The end of the generator a held level iterates (see
    /// [`Self::relay_hold`]): `true` when it's the level's own, which
    /// finishes, its body returning `None`; otherwise the level rests past
    /// its loop, its iterator gone, to be resumed with nothing sent.
    ///
    /// # Safety
    ///
    /// As [`Self::relay_rest`]'s.
    #[cfg(feature = "jit")]
    pub(crate) unsafe fn relay_leave(&mut self, l: &RelayHeld) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            let mut frame = Box::from_raw(l.frame);
            if l.ends {
                self.retire_gen(&*l.g, frame);
                return true;
            }
            let k = relay_for(&frame);
            let done = frame.stack.pop();
            frame.pc = crate::frame_jit::for_iter_exit(&frame.code, k) as u32;
            frame.sent_consumed = true;
            Self::park_stepped(&*l.g, frame);
            drop(done);
        }
        false
    }

    /// [`Self::gen_relay_chain`] past its first level (`g`, marked
    /// running, with its `frame`, inner generator `d`, loop name's `slot`
    /// and whether its loop's end is its own): the levels below are
    /// walked down and listed with it. `NESTED`: [`Self::gen_relay_nested`]
    /// past its first level, in another generator's native step `depth`
    /// deep, where the innermost steps through `gen_nested_next` (`level`
    /// zero, no depth cell).
    #[cfg(feature = "jit")]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn gen_relay_deep<const NESTED: bool>(
        &mut self,
        g: &Rc<PyGenerator>,
        frame: Box<Frame>,
        d: *const Rc<PyGenerator>,
        slot: *mut Object,
        ends: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
        level: u8,
        depth: u8,
    ) -> Option<GenNext> {
        struct Level {
            g: *const Rc<PyGenerator>,
            frame: Box<Frame>,
            slot: *mut Object,
            ends: bool,
        }
        // (The first `n` are held: each is read out exactly once below.)
        let mut levels: [std::mem::MaybeUninit<Level>; CHAIN_LEVELS as usize] =
            [const { std::mem::MaybeUninit::uninit() }; CHAIN_LEVELS as usize];
        levels[0].write(Level {
            g,
            frame,
            slot,
            ends,
        });
        let mut n = 1usize;
        let mut cur: *const Rc<PyGenerator> = d;
        while (level as usize) + n < CHAIN_LEVELS as usize {
            // SAFETY: a generator on the stack of a frame `levels` holds
            // (untouched while its generator is running).
            let (state, d, slot, ends) = match Self::relay_level::<false>(unsafe { &*cur }, false) {
                Relay::Level {
                    state,
                    inner,
                    slot,
                    ends,
                } => (state, inner, slot, ends),
                Relay::No => break,
                // An inner generator nothing here steps: declined before
                // it is asked, as below.
                Relay::Never(d) => {
                    for k in (0..n).rev() {
                        // SAFETY: a held level, read once; its generator
                        // `g`, or on the stack of a frame still held.
                        unsafe {
                            let l = levels[k].assume_init_read();
                            Self::park_stepped(&*l.g, l.frame);
                        }
                    }
                    self.relay_declined.set(Rc::as_ptr(g) as usize);
                    // SAFETY: on the stack of a suspended frame.
                    self.relay_stop.set(Rc::as_ptr(unsafe { &*d }) as usize);
                    return Some(GenNext::Declined);
                }
            };
            // This level is running while its inner generator is, as `g`.
            let GeneratorState::Suspended(frame) =
                std::mem::replace(state, GeneratorState::Running)
            else {
                unreachable!("checked by `relay_level`");
            };
            levels[n].write(Level {
                g: cur,
                frame,
                slot,
                ends,
            });
            n += 1;
            cur = d;
        }
        // (An innermost body nothing steps declines at once, and each
        // level above takes its own resume, as it would have.)
        // SAFETY: as above.
        let mut res = if NESTED {
            // (The levels held here took no stack, and the depth jumped
            // past them: past `MAX_DEPTH` the stack is measured here, for
            // the steps from the innermost down.)
            let at = depth + n as u8;
            if at > MAX_DEPTH && !nest_room() {
                GenNext::Declined
            } else {
                self.gen_nested_next(unsafe { &*cur }, snap_gen, at, dead)
            }
        } else {
            self.gen_native_next(
                unsafe { &*cur },
                snap_gen,
                dead,
                depth_cell,
                level + n as u8,
            )
        };
        // (The generator `res` is from.)
        let mut from = cur;
        loop {
            match res {
                GenNext::Yielded(item) => {
                    // What the stores displace leaves once every level is
                    // parked again.
                    let mut olds: [std::mem::MaybeUninit<Object>; CHAIN_LEVELS as usize] =
                        [const { std::mem::MaybeUninit::uninit() }; CHAIN_LEVELS as usize];
                    for k in (0..n).rev() {
                        // SAFETY: a held level, read once; the frame's own
                        // local (its frame is held here, untouched while
                        // its generator was running), and the generator a
                        // live one (`g`, or on the stack of a frame still
                        // held).
                        unsafe {
                            let l = levels[k].assume_init_read();
                            olds[k].write(std::mem::replace(&mut *l.slot, crate::clone_hot(&item)));
                            Self::park_stepped(&*l.g, l.frame);
                        }
                    }
                    for old in &olds[..n] {
                        // SAFETY: written above, read once.
                        crate::drop_hot(unsafe { old.assume_init_read() });
                    }
                    // SAFETY: the running thread's own flag; `g` rests.
                    if unsafe { (*dead).get() } {
                        unsafe { Self::relay_unyield(g, item) };
                        return Some(GenNext::Partial);
                    }
                    return Some(GenNext::Yielded(item));
                }
                // A step that declined or stopped partway (a body with a
                // call no fast step makes): every level is as it was, and
                // `g` declines untouched, for a resume that can run it.
                // (Each level's own resume from here would only come to
                // the same `FOR_ITER` and decline in turn.)
                GenNext::Declined | GenNext::Partial => {
                    for k in (0..n).rev() {
                        // SAFETY: a held level, read once; its generator
                        // as above.
                        unsafe {
                            let l = levels[k].assume_init_read();
                            Self::park_stepped(&*l.g, l.frame);
                        }
                    }
                    self.relay_declined.set(Rc::as_ptr(g) as usize);
                    // SAFETY: `g`, or on the stack of a parked frame.
                    self.relay_stop.set(Rc::as_ptr(unsafe { &*from }) as usize);
                    return Some(GenNext::Declined);
                }
                other => {
                    n -= 1;
                    // SAFETY: a held level, read once; its generator as
                    // above.
                    let l = unsafe { levels[n].assume_init_read() };
                    let lg = unsafe { &*l.g };
                    if l.ends && matches!(other, GenNext::Exhausted(_)) {
                        // The loop's exit only pops the iterator and
                        // returns `None`.
                        drop(other);
                        self.retire_gen(lg, l.frame);
                        if n == 0 {
                            return Some(GenNext::Exhausted(Object::None));
                        }
                        res = GenNext::Exhausted(Object::None);
                        continue;
                    }
                    // (Its end is the `FOR_ITER`'s own to go on from, at
                    // this level's resume.)
                    Self::park_stepped(lg, l.frame);
                    drop(other);
                    if n == 0 {
                        return None;
                    }
                    // (The level's own resume: past its loop's exit.)
                    res = if NESTED {
                        self.gen_fast_next(lg, snap_gen, depth + n as u8, dead)
                    } else {
                        self.gen_native_next(lg, snap_gen, dead, depth_cell, CHAIN_LEVELS)
                    };
                    from = l.g;
                }
            }
        }
    }

    /// [`Self::gen_native_next`] for a generator resting in a `yield from`
    /// over another generator: the delegate steps directly (itself through
    /// `gen_native_next`, one level deeper), and what it yields is what `g`
    /// yields, `g`'s frame untouched but for being marked running
    /// meanwhile. Resuming `g` itself for that runs its native code up to
    /// the `SEND`, which a generator's own activation can't take, and then
    /// the lazy resume: 360 instructions an item more than this.
    ///
    /// A delegate that returns leaves `g` as its `SEND` leaves it at the
    /// delegate's end (the value above the delegate, at the `SEND`'s jump
    /// target, to continue with nothing sent): a step stopped partway,
    /// which the caller's general resume continues. A delegate that
    /// doesn't step this way leaves `g` as it was, for the ordinary steps.
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn gen_chain_step(
        &mut self,
        g: &Rc<PyGenerator>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
        level: u8,
    ) -> GenNext {
        use std::sync::atomic::Ordering;
        'chain: {
            if g.chain.get() != 0 {
                break 'chain;
            }
            // SAFETY: as in `gen_native_next`.
            let Some(state) = (unsafe { g.state_run().peek_mut() }) else {
                break 'chain;
            };
            let GeneratorState::Suspended(gf) = &*state else {
                break 'chain;
            };
            let pc = gf.pc as usize;
            let Some(send) = crate::yield_from_resend(&gf.code.instructions, pc) else {
                break 'chain;
            };
            let arg = gf.code.instructions[send].arg;
            let Some(Object::Generator(d)) = gf.stack.last() else {
                break 'chain;
            };
            if arg & crate::GEN_SEND != 0
                || gf.sent_consumed
                || gf.py_frame.is_some()
                || gf.has_saved_exc_info()
                || gf.parked_native.is_some()
                || gf
                    .shell_cache
                    .as_ref()
                    .is_some_and(|c| c.has_materialized.load(Ordering::Relaxed))
                || crate::trace::eval_frame_record_active()
                || Rc::ptr_eq(d, g)
                // (A delegate whose body no fast step runs may still rest in
                // a `yield from` of its own, which steps it the same way; one
                // that doesn't declines at once, touching nothing.)
                || d.chain.get() != 0
            {
                break 'chain;
            }
            let d = d.clone();
            // `g` is running while its delegate is (a body that reaches for
            // it finds it so).
            let prev = std::mem::replace(state, GeneratorState::Running);
            let GeneratorState::Suspended(mut boxed) = prev else {
                unreachable!("checked above");
            };
            let stepped = self.gen_native_next(&d, snap_gen, dead, depth_cell, level + 1);
            let ended = match stepped {
                GenNext::Yielded(v) => {
                    Self::park_stepped(g, boxed);
                    return GenNext::Yielded(v);
                }
                // The delegate's end, as `SEND` leaves it.
                GenNext::Exhausted(ret) => {
                    boxed.stack.push(ret);
                    boxed.pc = (send + 1 + arg as usize) as u32;
                    boxed.sent_consumed = true;
                    true
                }
                GenNext::Declined | GenNext::Partial => false,
            };
            Self::park_stepped(g, boxed);
            // `g` goes on past the delegation by the caller's general
            // resume, which runs whatever comes next (a call, as often as
            // not, which a step from here couldn't make) and any finalizer
            // the delegate's end queued before it.
            if ended {
                return GenNext::Partial;
            }
        }
        self.gen_native_next(g, snap_gen, dead, depth_cell, CHAIN_LEVELS)
    }

    /// [`Self::gen_fast_send`] once the body's verdict admits fast steps
    /// (`ext` is its code's extension table); with `FOLD`, a drain's (see
    /// [`Self::gen_fast_drain`]), its yields into `fold`.
    #[allow(clippy::too_many_arguments)]
    fn gen_fast_resume<const FOLD: bool>(
        &mut self,
        g: &Rc<PyGenerator>,
        ext: &crate::CodeConstObjects,
        sent: Object,
        snap_gen: u64,
        depth: u8,
        dead: *const std::cell::Cell<bool>,
        fold: Option<FoldSink>,
    ) -> GenNext {
        if !nest_ok(depth)
            || crate::recursion::current_depth() + usize::from(depth) + 2
                >= crate::recursion::recursion_limit()
        {
            return GenNext::Declined;
        }
        // Validate and take the frame under one exclusive view; no Python
        // runs while it's held.
        // SAFETY: nothing below reaches the cell again until `state`'s
        // last use (`peek_mut` rejects a live guard or shared cells).
        let Some(state) = (unsafe { g.state_run().peek_mut() }) else {
            return GenNext::Declined;
        };
        let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) = &*state else {
            return GenNext::Declined;
        };
        let first_resume = matches!(*state, GeneratorState::Created(_));
        if !Self::gen_fast_ok(boxed, ext, first_resume) {
            return GenNext::Declined;
        }
        // A body an earlier fast step left partway (at the eval breaker,
        // say) continues where it stopped, with no value sent.
        let partial = boxed.sent_consumed;
        if (first_resume || partial) && !matches!(sent, Object::None) {
            return GenNext::Declined;
        }
        let prev = std::mem::replace(state, GeneratorState::Running);
        let (GeneratorState::Suspended(mut boxed) | GeneratorState::Created(mut boxed)) = prev
        else {
            unreachable!("checked above");
        };
        let frame: &mut Frame = &mut boxed;
        frame.gen_first_resume = first_resume;
        let start = frame.pc;
        if partial {
            frame.sent_consumed = false;
        } else {
            frame.stack.push_fast(sent);
        }
        // (A partial body may have stopped with nothing on its stack.)
        debug_assert!(partial || !frame.stack.is_empty());
        // A compiled body's resume usually runs natively to its next yield.
        #[cfg(feature = "jit")]
        let handed = {
            // SAFETY: a length read with nothing running.
            let n = frame.locals.len();
            match ext.frame_jit.get(n).filter(|_| !FOLD) {
                Some(native) => match self.gen_native_yield(frame, native, snap_gen, depth, dead) {
                    Ok((v, false)) => {
                        // (A clean step takes back a stall, as
                        // `gen_native_next`'s does: a body stepped only
                        // from another generator's step, a stage of a
                        // pipeline, kept the one an eval-breaker stop
                        // left it, and with it every later resume kept
                        // to this path.)
                        let stalls = ext.gen_stalls.load(std::sync::atomic::Ordering::Relaxed);
                        if stalls != 0 {
                            let next = if stalls >= STALL_LIMIT { 0 } else { stalls - 1 };
                            ext.gen_stalls
                                .store(next, std::sync::atomic::Ordering::Relaxed);
                        }
                        // (A fresh body's clean first step, as
                        // `gen_native_next` notes it: see `ARMED_FRESH`.)
                        if first_resume
                            && !partial
                            && ext.gen_fresh.load(std::sync::atomic::Ordering::Relaxed) == 0
                            && ext.gen_fast.load(std::sync::atomic::Ordering::Relaxed) & RELAYS == 0
                        {
                            ext.gen_fresh.store(1, std::sync::atomic::Ordering::Relaxed);
                        }
                        Self::gen_arm_yf(g, &boxed);
                        Self::park_stepped(g, boxed);
                        return GenNext::Yielded(v);
                    }
                    // The general epilogue of a return, as below.
                    Ok((v, true)) => {
                        self.retire_gen(g, boxed);
                        return GenNext::Exhausted(v);
                    }
                    Err(pc) => {
                        if first_resume {
                            ext.gen_fresh.store(0, std::sync::atomic::Ordering::Relaxed);
                        }
                        pc
                    }
                },
                None => usize::MAX,
            }
        };
        #[cfg(not(feature = "jit"))]
        let handed = usize::MAX;
        self.gen_resume_rest(
            g, boxed, ext, start, partial, handed, snap_gen, depth, fold, dead,
        )
    }

    /// The rest of a resume whose native code didn't reach a `yield` or a
    /// `return` (`handed` is where it stopped, `usize::MAX` if it never
    /// ran, [`MARKED_AT`] for the general loop): the body's fast steps from
    /// there, and the generator parked or retired with what they reached.
    /// `start` is the pc the resume began at, `partial` whether it began
    /// with no value sent.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn gen_resume_rest(
        &mut self,
        g: &Rc<PyGenerator>,
        mut boxed: Box<Frame>,
        ext: &crate::CodeConstObjects,
        start: u32,
        partial: bool,
        handed: usize,
        snap_gen: u64,
        depth: u8,
        fold: Option<FoldSink>,
        dead: *const std::cell::Cell<bool>,
    ) -> GenNext {
        let frame: &mut Frame = &mut boxed;
        #[cfg(feature = "jit")]
        let step = if handed == MARKED_AT || handed == RAISED_AT {
            GenStep::Bail
        } else {
            self.gen_fast_step(frame, ext, snap_gen, depth, fold, dead, true, handed)
        };
        #[cfg(not(feature = "jit"))]
        let step = self.gen_fast_step(frame, ext, snap_gen, depth, fold, dead, true, handed);
        let out = match step {
            GenStep::Yielded(v) => GenNext::Yielded(v),
            // The general epilogue of a return (`inline_gen_finish`): the
            // generator finishes and its frame is released (anything that
            // dies with it queues its finalizer).
            GenStep::Returned(v) => {
                self.retire_gen(g, boxed);
                return GenNext::Exhausted(v);
            }
            // (A call that raised ran: the frame keeps the raise for the
            // general resume, whatever its pc.)
            GenStep::Bail if frame.pc == start && !frame.has_step_err() => {
                // Nothing ran: the resume is undone.
                if partial {
                    frame.sent_consumed = true;
                } else {
                    frame.stack.pop();
                }
                #[cfg(feature = "jit")]
                note_call_stall(&frame.code, ext, frame.pc, self.gil_countdown <= 1);
                GenNext::Declined
            }
            GenStep::Bail => {
                frame.sent_consumed = true;
                #[cfg(feature = "jit")]
                note_call_stall(&frame.code, ext, frame.pc, self.gil_countdown <= 1);
                GenNext::Partial
            }
        };
        Self::park_stepped(g, boxed);
        out
    }

    /// [`Self::park_suspended_boxed`] for a generator a fast step ran:
    /// its state is still the step's `Running` (no code ran that could
    /// reach it), and it has no frame object to stamp.
    #[inline(always)]
    fn park_stepped(g: &Rc<PyGenerator>, boxed: Box<Frame>) {
        debug_assert!(boxed.py_frame.is_none());
        if g.track_deferred.get() {
            Self::park_suspended_boxed(g, boxed);
            return;
        }
        // SAFETY: as above: nothing borrows the state, and `Running` owns
        // nothing (no drop glue for the displaced state).
        unsafe {
            let st = g.state_raw().as_ptr();
            debug_assert!(matches!(*st, GeneratorState::Running));
            std::ptr::write(st, GeneratorState::Suspended(boxed));
        }
    }
}
