//! Lower the typed IR ([`TFunc`]) to a `weavepy-codegen` function.
//!
//! Locals become *variables* (the SSA builder inserts phis at
//! merges); the operand stack is an explicit `Vec` of SSA values.
//! Cross-block operand values (RFC 0069 WS2 — ternaries, short-circuit
//! chains) are carried as *block parameters*: each block
//! declares one param per [`crate::ir::TBlock::entry_stack`] lane and
//! every jump/branch passes the live stack as block arguments. Integer
//! arithmetic is emitted with explicit overflow / divide-by-zero checks
//! that branch to per-op *side-exit* blocks; a side exit writes the live
//! locals + spilled stack back into the [`JitFrame`] and returns
//! [`JitStatus::Deopt`] so the interpreter resumes at the exact pc.

use weavepy_codegen::ir::condcodes::{FloatCC, IntCC};
use weavepy_codegen::{
    types, AbiParam, Block, BlockArg, FuncRef, Function, FunctionBuilder, Inst, MemFlags, SigRef,
    Signature, StackSlot, StackSlotData, StackSlotKind, Type, Value, Variable,
};

use crate::engine::{FieldAt, InlineMethod, InlineTerm};
use crate::ir::{
    AdapterKind, ArithKind, AttrSiteMeta, BlockId, BufKind, BufSrc, CmpKind, IntRound, MathFunc,
    MethodRet, RangeStep, SliceOrigin, StrMethod, TBlock, TFunc, TOp, TStmt, TTerm, Turns,
};
use crate::runtime::{self, JitFrame, JitStatus, SlotTag};
use crate::value::JitType;
use std::collections::{HashMap, HashSet};

const OFF_LOCALS: i32 = core::mem::offset_of!(JitFrame, locals) as i32;
const OFF_ENTRY_PC: i32 = core::mem::offset_of!(JitFrame, entry_pc) as i32;
const OFF_RET_BITS: i32 = core::mem::offset_of!(JitFrame, ret_bits) as i32;
const OFF_RET_TAG: i32 = core::mem::offset_of!(JitFrame, ret_tag) as i32;
const OFF_DEOPT_PC: i32 = core::mem::offset_of!(JitFrame, deopt_pc) as i32;
const OFF_STACK_SPILL: i32 = core::mem::offset_of!(JitFrame, stack_spill) as i32;
const OFF_STACK_TAGS: i32 = core::mem::offset_of!(JitFrame, stack_tags) as i32;
const OFF_STACK_LEN: i32 = core::mem::offset_of!(JitFrame, stack_len) as i32;
const OFF_CALL_ARGS: i32 = core::mem::offset_of!(JitFrame, call_args) as i32;
const OFF_CALL_TAGS: i32 = core::mem::offset_of!(JitFrame, call_tags) as i32;
const OFF_N_LOCALS: i32 = core::mem::offset_of!(JitFrame, n_locals) as i32;
const OFF_STACK_CAP: i32 = core::mem::offset_of!(JitFrame, stack_cap) as i32;
const OFF_CTX: i32 = core::mem::offset_of!(JitFrame, ctx) as i32;
const OFF_POLL_LEFT: i32 = core::mem::offset_of!(JitFrame, poll_left) as i32;

/// A call token whose sites may enter a compiled scalar leaf directly
/// (see `engine::CompiledFrame::direct_leaf`): the leaf's function in
/// this module, its frame layout, and its parameter lanes.
pub(crate) struct LeafTarget {
    pub token: u32,
    pub func: FuncRef,
    pub n_locals: u32,
    pub max_stack: u32,
    pub params: Vec<JitType>,
    /// Per parameter, the default a call that leaves it out binds.
    pub defaults: Vec<Option<u64>>,
    /// A method target (see `engine::CompiledFrame::direct_method_leaf`):
    /// `token` is a method token, local 0 the unread receiver, and
    /// `params` the parameters after it.
    pub receiver: bool,
}

/// A list step that keeps a pin of its own for the element (see
/// [`own_steps`]).
#[derive(Clone, Copy)]
pub(crate) struct OwnStep {
    block: usize,
    /// Which of the loop's lists it steps, and the variable it sets.
    list: usize,
    var: u32,
    /// Its pin's number, and whether the next is its as well.
    pin: u32,
    two: bool,
}

/// The list steps that keep a pin of their own for the element: each step
/// of a `for` loop over a list of objects. Their pins are the first of the
/// activation's, refilled at each step, where every element otherwise takes
/// one more of the table and holds it until the activation leaves. What
/// outlives the element's turn is given another pin (see
/// `Lowerer::keep_pin`). A loop over several lists (`zip`) takes two in
/// turn for each but the last: when a later one ends, or leaves compiled
/// code, the variables still name the items of the turn before.
pub(crate) fn own_steps(tfunc: &TFunc) -> Vec<OwnStep> {
    let mut out = Vec::new();
    if runtime::pin_copy_helper_addr() == 0 {
        return out;
    }
    let mut pin = 0;
    for (block, b) in tfunc.blocks.iter().enumerate() {
        let mut step = |list: usize, var: u32, two: bool| {
            out.push(OwnStep {
                block,
                list,
                var,
                pin,
                two,
            });
            pin += 1 + u32::from(two);
        };
        match &b.term {
            TTerm::ForList {
                var_slot,
                elem: JitType::Obj,
                buf: None,
                ..
            } => step(0, *var_slot, false),
            TTerm::ForLists {
                n,
                var_slots,
                elems,
                bufs,
                ..
            } => {
                let n = usize::from(*n);
                for k in (0..n).filter(|&k| elems[k] == JitType::Obj && bufs[k].is_none()) {
                    step(k, var_slots[k], k + 1 < n);
                }
            }
            _ => {}
        }
    }
    out
}

/// A local that a loop's item is kept in (`best = t`, `last = t`).
pub(crate) struct OwnKept {
    pub(crate) slot: u32,
    /// Its pin's number.
    pin: u32,
}

/// The most locals that keep a pin for what calls return.
const MAX_MADE: usize = 8;

/// Whether `op` calls a Python function or class, whose object-lane result
/// its helper says it pinned fresh.
fn makes_object(op: TOp) -> bool {
    matches!(
        op,
        TOp::CallPy {
            ret: JitType::Obj,
            is_self: false,
            ..
        } | TOp::CallPyKw {
            ret: JitType::Obj,
            ..
        }
    )
}

/// The locals a loop assigns straight from such a call (`v = V(x, y)`):
/// each keeps one pin for them, where every result otherwise takes one more
/// of the table and lives until the activation leaves.
fn own_made(tfunc: &TFunc) -> Vec<u32> {
    let mut out = Vec::new();
    if runtime::pin_copy_helper_addr() == 0 || runtime::pin_settle_helper_addr() == 0 {
        return out;
    }
    let calls = |b: &crate::ir::TBlock| b.stmts.iter().any(|s| makes_object(s.op));
    if !tfunc.blocks.iter().any(calls) {
        return out;
    }
    let in_loop = crate::engine::blocks_in_loops(tfunc);
    for (b, _) in tfunc.blocks.iter().zip(in_loop).filter(|(_, l)| *l) {
        for w in b.stmts.windows(2) {
            if let TOp::StoreLocal(slot) = w[1].op {
                if makes_object(w[0].op) && !out.contains(&slot) && out.len() < MAX_MADE {
                    out.push(slot);
                }
            }
        }
    }
    out
}

/// The locals assigned straight from a variable a loop refills, from a call
/// in a loop (see [`own_made`]), or from another of these: each has a pin
/// of its own as well, after the steps', refilled where it's assigned.
pub(crate) fn own_kept(tfunc: &TFunc) -> Vec<OwnKept> {
    let steps = own_steps(tfunc);
    let mut pin = steps.last().map_or(0, |s| s.pin + 1 + u32::from(s.two));
    let mut kept: Vec<OwnKept> = Vec::new();
    for slot in own_made(tfunc) {
        if !steps.iter().any(|s| s.var == slot) {
            kept.push(OwnKept { slot, pin });
            pin += 1;
        }
    }
    if steps.is_empty() && kept.is_empty() {
        return kept;
    }
    loop {
        let before = kept.len();
        for (from, to) in tfunc.blocks.iter().flat_map(|b| {
            b.stmts.windows(2).filter_map(|w| match (w[0].op, w[1].op) {
                (TOp::LoadLocal(from), TOp::StoreLocal(to)) => Some((from, to)),
                _ => None,
            })
        }) {
            let step = |slot: u32| steps.iter().any(|s| s.var == slot);
            let has = |slot: u32| kept.iter().any(|k| k.slot == slot);
            if (step(from) || has(from)) && !step(to) && !has(to) {
                kept.push(OwnKept { slot: to, pin });
                pin += 1;
            }
        }
        if kept.len() == before {
            return kept;
        }
    }
}

/// How many pins the steps and those locals take.
pub(crate) fn own_pin_count(tfunc: &TFunc) -> u32 {
    let steps = own_steps(tfunc);
    let steps = steps.last().map_or(0, |s| s.pin + 1 + u32::from(s.two));
    steps + own_kept(tfunc).len() as u32
}

/// Where a direct leaf call takes one parameter from: the call's `j`th
/// value (positionals, then keyword values), or a burned-in default.
#[derive(Clone, Copy)]
enum LeafArg {
    Arg(usize),
    Default(u64),
}

/// The scalar lane a method site expects back (a direct method target
/// returns nothing else); `None` for the procedure and object shapes.
fn leaf_ret_lane(ret: MethodRet) -> Option<JitType> {
    match ret {
        MethodRet::Scalar(t @ (JitType::Int | JitType::Float | JitType::Bool)) => Some(t),
        _ => None,
    }
}

/// A store of an in-line method body, made once nothing after it can miss
/// (see `engine::InlineMethod`): its address and value.
#[derive(Clone, Copy)]
enum InlineWrite {
    /// A scalar over a scalar field or list item.
    Scalar {
        at: Value,
        val: Value,
        lane: JitType,
    },
    /// An item of a buffer.
    Item {
        at: Value,
        val: Value,
        lane: JitType,
        kind: BufKind,
    },
}

/// A `CallPy`/`CallPyKw` site's operands, for its ordinary call.
#[derive(Clone, Copy)]
struct SiteCall {
    token: u32,
    argc: u8,
    kwc: u8,
    perm: u32,
    gaps: u32,
}

/// What [`build_function`] says of the body it built.
pub(crate) struct Built {
    /// Whether every local the body assigned is in the write-back plan (the
    /// build must be discarded otherwise).
    pub sound: bool,
    /// Whether a call of a small leaf method (see
    /// [`TFunc::leaf_calls`]) stayed a call.
    pub called_leaf: bool,
}

/// Build the function body for `tfunc` into `func`.
pub(crate) fn build_function(
    func: &mut Function,
    tfunc: &TFunc,
    ptr_ty: Type,
    self_func: Option<FuncRef>,
    leaves: Vec<LeafTarget>,
    inline_method: &mut dyn FnMut(u32, &[JitType], u32) -> Option<InlineMethod>,
) -> Built {
    let mut builder = FunctionBuilder::new(func);
    let mut lc = Lowerer::new(&mut builder, tfunc, ptr_ty);
    lc.self_func = self_func;
    lc.leaves = leaves;
    lc.inline_method = Some(inline_method);
    lc.build();
    let built = Built {
        sound: !lc.unlisted_assignment,
        called_leaf: lc.called_leaf,
    };
    builder.seal_all_blocks();
    builder.finalize();
    built
}

struct Lowerer<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    tfunc: &'a TFunc,
    ptr_ty: Type,
    /// One block per (reachable) TBlock.
    cl_blocks: Vec<Block>,
    /// One variable per managed local slot (others unused).
    vars: Vec<Option<Variable>>,
    frame_ptr: Value,
    locals_base: Value,
    spill_base: Value,
    tags_base: Value,
    /// Argument marshal bases (RFC 0059 WS3); only loaded when the
    /// function contains `CallPy` statements.
    call_args_base: Value,
    call_tags_base: Value,
    /// Imported signature of the `wpjit_call_py` helper (lazy).
    call_sig: Option<SigRef>,
    /// RFC 0074 WS2 — imported signature of the `wpjit_call_dyn`
    /// helper (lazy).
    call_dyn_sig: Option<SigRef>,
    /// RFC 0069 WS1 — imported signature of the `wpjit_call_method`
    /// helper (lazy).
    call_method_sig: Option<SigRef>,
    /// RFC 0069 WS2 — imported `f64 -> f64` signature of the libm
    /// `sin`/`cos` helpers (lazy).
    math_unary_sig: Option<SigRef>,
    /// RFC 0069 WS2 — imported `(f64, f64) -> f64` signature of the
    /// float floor-div / mod helpers (lazy).
    math_binary_sig: Option<SigRef>,
    /// Imported signature shared by the `wpjit_list_get`/`_set` and
    /// `wpjit_attr_get`/`_set` helpers — all `(frame, i64, i64) -> i64`
    /// (RFC 0061/0065 WS5, lazy).
    list_sig: Option<SigRef>,
    /// Imported signature shared by the `wpjit_list_len`/`_append`
    /// helpers — `(frame, pin) -> i64` (RFC 0065 WS5, lazy).
    pin_sig: Option<SigRef>,
    /// RFC 0073 WS2 — imported signature shared by the dict-lane
    /// helpers — `(frame, pin, key, key_tag, val_tag) -> i64` (lazy).
    dict_sig: Option<SigRef>,
    /// RFC 0071 WS4 — imported signature shared by the
    /// `wpjit_build_list`/`wpjit_list_slice` helpers — all
    /// `(frame, i64, i64, i64) -> i64` (lazy).
    quad_sig: Option<SigRef>,
    /// RFC 0067 WS2 — imported `(frame) -> i64` signature of the
    /// eval-breaker poll helper (lazy).
    poll_sig: Option<SigRef>,
    /// RFC 0067 WS2 — the per-activation poll countdown register.
    /// `Some` only when the embedder registered a poll helper and the
    /// function has loop headers to instrument.
    poll_countdown: Option<Variable>,
    /// Each obj-global's pin index for this native run, by the helper's
    /// argument ([`Self::emit_push_global_obj`]): `i64::MIN` until a
    /// load asks the helper, which answers one pin per activation and
    /// token, so later loads (a loop's every iteration) reuse it.
    global_obj_vars: HashMap<i64, Variable>,
    /// The abstract operand stack: SSA value + lane.
    vstack: Vec<(Value, JitType)>,
    /// The local each loaded value came from (see [`Self::recv_facts`]).
    local_of: HashMap<Value, u32>,
    /// The room to make in the next list built (see [`TOp::RoomFor`]).
    room: Option<Value>,
    /// For each local that holds characters, the pin of the string of the
    /// one it holds now, -1 before something asks for it.
    char_pins: HashMap<u32, Variable>,
    /// The token of the obj-global each such value was loaded from.
    global_of: HashMap<Value, u32>,
    /// The lists whose checked headers stay in variables (see
    /// [`ListHead`]).
    heads: Vec<ListHead>,
    /// The loops that read some of those only, and the block being lowered.
    head_loops: Vec<HeadLoop>,
    block: usize,
    /// The attributes whose containers stay in variables, and the number
    /// of the one each such loaded value came from.
    attr_pins: Vec<AttrPin>,
    attr_of: HashMap<Value, u32>,
    /// The receivers whose checks stay done from one pass of a loop to the
    /// next (see [`KeptFields`] and [`KeptReceiver`]).
    kept_fields: Vec<KeptFields>,
    kept_receivers: Vec<KeptReceiver>,
    /// The loop variables that hold pins their loops refill.
    own_vars: Vec<OwnVar>,
    /// The values loaded from those (which name their pins whatever the
    /// variables are assigned since).
    own_pins: HashSet<Value>,
    /// What the call helper just returned in the object lane.
    made: Option<Value>,
    /// The list `BUILD_LIST` just made, which nothing but the stack holds
    /// yet: `[0] * n` fills it in place.
    fresh_list: Option<Value>,
    /// Receivers validated on the way here, by the local that holds
    /// them: the instance's payload pointer and its split values' block
    /// (null on a path that didn't validate), as [`Self::split_field_addr`]
    /// established them. They hold until something could change the
    /// instance's layout or the pin table under them: a call that can run
    /// code or store, the local's rebinding, the end of the block. A
    /// further access of the local's attribute skips the receiver half of
    /// its guard chain (the pin, the published dictionary, the names'
    /// identity: some 35 instructions of 55).
    recv_facts: Vec<(u32, Value, Value)>,
    /// What the last [`Self::split_field_addr`] established on its hit
    /// path, for its caller to carry past the join with its miss path.
    pending_facts: Option<(u32, Value, Value)>,
    /// Set by a statement that carried [`Self::recv_facts`] past its own
    /// join (an in-line store or field update, whose hit path changes no
    /// layout and whose helper path nulls them): [`Self::emit_stmt`]
    /// then leaves them be.
    facts_kept: bool,
    /// Set for the method call the statement loop lowers directly: only
    /// that one's in-line update carries the facts on (a call lowered
    /// under an in-line body or a direct leaf runs more than the update).
    facts_through_update: bool,
    /// This function itself, for direct self calls (see
    /// `engine::self_direct_eligible`); `None` when it makes none.
    self_func: Option<FuncRef>,
    /// The callee frame of a direct self call (lazy): its `JitFrame`
    /// then its buffers.
    self_slot: Option<StackSlot>,
    /// Imported signatures of the self-call helpers (lazy): `(frame) ->
    /// i64` and the slow path's `(frame, callee, status, token, tag) ->
    /// i64`.
    self_sig: Option<SigRef>,
    self_slow_sig: Option<SigRef>,
    /// Direct scalar-leaf call targets by token.
    leaves: Vec<LeafTarget>,
    /// The in-line body of a method site, by method token and the lanes
    /// of its arguments (see `engine::InlineMethod::of`).
    inline_method: Option<&'a mut dyn FnMut(u32, &[JitType], u32) -> Option<InlineMethod>>,
    /// While lowering an in-line method body: where its guards branch
    /// (the method helper's call) instead of a side exit.
    miss_redirect: Option<Block>,
    /// The rows of nested lists being indexed at once (`g[y][x]`): list
    /// pointers that stand on the stack in a pin's place (see
    /// [`Lowerer::open_row`]).
    rows: Vec<Value>,
    /// Per local slot, whether the body assigns it (see
    /// [`assigned_slots`]): a local it never assigns still holds the
    /// frame's own value, so exits and calls don't write it back.
    assignable: Vec<bool>,
    /// By local slot, the pcs an exit writes it back at (see
    /// [`slot_spans`]).
    slot_spans: Vec<(u32, u32)>,
    unsaved: Unsaved,
    /// See [`own_steps`].
    own_steps: Vec<OwnStep>,
    /// The slot each local's variable stands for, by variable index.
    var_slots: Vec<u32>,
    /// Set when the body assigned a local [`assigned_slots`] missed: the
    /// build is then unsound and `build_function` reports it.
    unlisted_assignment: bool,
    /// See [`Built::called_leaf`].
    called_leaf: bool,
}

/// A nested list's element read whose row stands on the stack as its own
/// pointer (see [`Lowerer::open_row`]): where its misses branch, and the
/// stack to leave with.
struct OpenRow {
    out: Block,
    snapshot: Vec<(Value, JitType)>,
}

/// How many of `rest`, the operations after an element read of the lane
/// `elem`, go by until the row it read is indexed away: `g[y][x]`,
/// `g[y][x] = v` or `g[y][x] += v`, with nothing in between that runs code,
/// stores a local, or takes the row itself. `None` for any other use.
fn row_window(elem: JitType, rest: &[TStmt]) -> Option<usize> {
    /// Take `n` values off: whether the row was one of them.
    fn take(stack: &mut Vec<bool>, n: usize) -> bool {
        (0..n).fold(false, |row, _| stack.pop().unwrap_or(false) || row)
    }
    if !matches!(elem, JitType::ListInt | JitType::ListFloat) {
        return None;
    }
    // Which of the values from the row up are the row.
    let mut stack = vec![true];
    for (i, st) in rest.iter().enumerate() {
        let (pops, pushes) = match st.op {
            TOp::PushConstInt(_)
            | TOp::PushConstFloat(_)
            | TOp::PushConstBool(_)
            | TOp::LoadLocal(_) => (0, 1),
            TOp::IntArith(kind) if kind != ArithKind::Pow => (2, 1),
            TOp::FloatArith(ArithKind::Add | ArithKind::Sub | ArithKind::Mul)
            | TOp::IntCmp(_)
            | TOp::FloatCmp(_) => (2, 1),
            TOp::IntNeg | TOp::FloatNeg | TOp::IntInvert | TOp::AsInt => (1, 1),
            TOp::Dup { depth } => {
                let at = stack.len().checked_sub(depth as usize)?;
                stack.push(stack[at]);
                continue;
            }
            TOp::Swap2 | TOp::SwapN { .. } => {
                let depth = match st.op {
                    TOp::SwapN { depth } => depth as usize,
                    _ => 2,
                };
                let len = stack.len();
                stack.swap(len - 1, len.checked_sub(depth)?);
                continue;
            }
            TOp::ListGet {
                elem: JitType::Int | JitType::Float,
            } => {
                // (Another list's element is read through its own pin.)
                if take(&mut stack, 1) {
                    return None;
                }
                stack.pop();
                stack.push(false);
                if !stack.contains(&true) {
                    return Some(i + 1);
                }
                continue;
            }
            TOp::ListSet => {
                let idx = take(&mut stack, 1);
                let row = take(&mut stack, 1);
                let val = take(&mut stack, 1);
                let done = row && !idx && !val && !stack.contains(&true);
                return done.then_some(i + 1);
            }
            _ => return None,
        };
        if take(&mut stack, pops) {
            return None;
        }
        stack.extend(std::iter::repeat_n(false, pushes));
    }
    None
}

/// The span of a slot that is no loop's own.
const ALWAYS: (u32, u32) = (0, u32::MAX);

/// Where an exit's reader wants each local slot: a loop's own (the numbers
/// or the list it is at) from the loop's first pc to its last, where the
/// interpreter's stack holds the iterator they stand for, and any other
/// everywhere.
fn slot_spans(tfunc: &TFunc) -> Vec<(u32, u32)> {
    let mut out = vec![ALWAYS; tfunc.n_locals as usize];
    let mut own = |slot: u32, from: u32, to: u32| {
        if let Some(span) = out.get_mut(slot as usize) {
            *span = if *span == ALWAYS {
                (from, to)
            } else {
                (span.0.min(from), span.1.max(to))
            };
        }
    };
    for l in &tfunc.range_loops {
        own(l.cur_slot, l.live_from, l.live_to);
        own(l.stop_slot, l.live_from, l.live_to);
        if let RangeStep::Slot(step) = l.step {
            own(step, l.live_from, l.live_to);
        }
    }
    for l in &tfunc.list_loops {
        for k in 0..l.kind.lists() {
            let slot = AdapterKind::list_slot(l.seq_slot, k);
            own(slot, l.live_from, l.live_to);
        }
        own(l.idx_slot, l.live_from, l.live_to);
    }
    for l in &tfunc.iter_loops {
        own(l.iter_slot, l.live_from, l.live_to);
    }
    out
}

/// Which local slots `tfunc`'s body assigns after the entry loads them:
/// every operation and loop step that defines a local's variable (see
/// [`Lowerer::def_local`], which checks the list).
fn assigned_slots(tfunc: &TFunc) -> Vec<bool> {
    let mut out = vec![false; tfunc.n_locals as usize];
    for b in &tfunc.blocks {
        each_assigned(b, |slot| {
            if let Some(a) = out.get_mut(slot as usize) {
                *a = true;
            }
        });
    }
    out
}

/// The local slots `b` assigns, its loop step's included.
fn each_assigned(b: &TBlock, mut mark: impl FnMut(u32)) {
    for st in &b.stmts {
        match st.op {
            TOp::StoreLocal(slot)
            | TOp::IterCapture {
                iter_slot: slot, ..
            }
            | TOp::DictIterNew { iter_slot: slot } => mark(slot),
            _ => {}
        }
    }
    match b.term {
        TTerm::ForRange {
            cur_slot, var_slot, ..
        } => {
            mark(cur_slot);
            mark(var_slot);
        }
        TTerm::ForList {
            idx_slot, var_slot, ..
        } => {
            mark(idx_slot);
            mark(var_slot);
        }
        TTerm::ForLists {
            seq_slot,
            n,
            var_slots,
            count,
            ..
        } => {
            mark(seq_slot + 1);
            var_slots[..usize::from(n)].iter().for_each(|&v| mark(v));
            if let Some((var, _)) = count {
                mark(var);
            }
        }
        TTerm::ForIter { var_slot, .. } => mark(var_slot),
        TTerm::ForIterPair {
            var1_slot,
            var2_slot,
            ..
        } => {
            mark(var1_slot);
            mark(var2_slot);
        }
        _ => {}
    }
}

/// Which locals the frame's buffer may not have as they are: those assigned
/// since native code was entered, which loads them all from it. Exits and
/// calls store those alone.
///
/// In a function of many loops, one after the other ([`MANY_LOOPS`]), all
/// are stored on the way into each loop that is inside no other, and those
/// that the loop assigns are loaded again there, as they are where native
/// code is entered at the loop. Every exit would store the locals of all the
/// loops before it otherwise, and every value would live from the entry on:
/// both were most of the code there was.
#[derive(Default)]
struct Unsaved {
    /// Where each block starts, a bit a slot, `words` words a block.
    at: Vec<u64>,
    words: usize,
    /// Per block, the outermost loop at whose way in it stands: all are
    /// stored at its end.
    saves: Vec<Option<u32>>,
    /// Per block, the outermost loop it's in, if they're many.
    within: Vec<Option<u32>>,
    /// What each outermost loop assigns, as `at`.
    assigns: Vec<u64>,
    /// Here, as the block that is being lowered goes on.
    now: Vec<u64>,
}

/// How many loops inside no other make [`Unsaved`] store locals ahead of
/// each.
const MANY_LOOPS: u32 = 12;

impl Unsaved {
    fn new(tfunc: &TFunc) -> Self {
        let targets = |b: &TBlock| b.term.successors().into_iter().flatten();
        let nb = tfunc.blocks.len();
        let words = (tfunc.n_locals as usize).div_ceil(64).max(1);
        // The blocks a jump goes back over: the loops' (and no fewer).
        let mut depth = vec![0i32; nb + 1];
        for (p, b) in tfunc.blocks.iter().enumerate() {
            for t in targets(b) {
                if t <= p {
                    depth[t] += 1;
                    depth[p + 1] -= 1;
                }
            }
        }
        let mut open = 0;
        let mut loops = 0u32;
        let mut within: Vec<Option<u32>> = depth[..nb]
            .iter()
            .map(|d| {
                loops += u32::from(open == 0 && *d > 0);
                open += d;
                (open > 0).then(|| loops - 1)
            })
            .collect();
        if loops < MANY_LOOPS {
            within.fill(None);
            loops = 0;
        }
        let saves: Vec<Option<u32>> = tfunc
            .blocks
            .iter()
            .zip(&within)
            .map(|(b, inside)| {
                // (A loop's own step assigns after that.)
                let plain = matches!(
                    b.term,
                    TTerm::Jump(_) | TTerm::BranchFalse { .. } | TTerm::BranchTrue { .. }
                );
                if plain && inside.is_none() {
                    targets(b).find_map(|t| within[t])
                } else {
                    None
                }
            })
            .collect();
        let mut own = vec![0u64; nb * words];
        for (b, block) in tfunc.blocks.iter().enumerate() {
            each_assigned(block, |slot| {
                if slot < tfunc.n_locals {
                    own[b * words + slot as usize / 64] |= 1 << (slot % 64);
                }
            });
        }
        let mut assigns = vec![0u64; loops as usize * words];
        for (b, l) in within.iter().enumerate() {
            if let Some(l) = l {
                for w in 0..words {
                    assigns[*l as usize * words + w] |= own[b * words + w];
                }
            }
        }
        let mut at = vec![0u64; nb * words];
        // (The entry itself gives these their value: that of a local that
        // isn't bound.)
        for &slot in &tfunc.unset_locals {
            at[tfunc.entry_block * words + slot as usize / 64] |= 1 << (slot % 64);
        }
        let mut waiting = vec![true; nb];
        let mut work: Vec<usize> = (0..nb).rev().collect();
        while let Some(b) = work.pop() {
            waiting[b] = false;
            if saves[b].is_some() {
                continue;
            }
            for t in targets(&tfunc.blocks[b]) {
                let mut more = false;
                for w in 0..words {
                    let out = at[b * words + w] | own[b * words + w];
                    more |= out & !at[t * words + w] != 0;
                    at[t * words + w] |= out;
                }
                if more && !std::mem::replace(&mut waiting[t], true) {
                    work.push(t);
                }
            }
        }
        Self {
            at,
            words,
            saves,
            within,
            assigns,
            now: vec![0; words],
        }
    }

    /// Lowering goes on with block `b`.
    fn enter(&mut self, b: usize) {
        self.now
            .copy_from_slice(&self.at[b * self.words..(b + 1) * self.words]);
    }

    fn assigned(&mut self, slot: u32) {
        if let Some(w) = self.now.get_mut(slot as usize / 64) {
            *w |= 1 << (slot % 64);
        }
    }

    fn slots(&self) -> Vec<usize> {
        Self::listed(&self.now)
    }

    /// What the outermost loop `l` assigns.
    fn assigned_in(&self, l: u32) -> Vec<usize> {
        let l = l as usize * self.words;
        Self::listed(&self.assigns[l..l + self.words])
    }

    fn listed(words: &[u64]) -> Vec<usize> {
        let mut out = Vec::new();
        for (w, &bits) in words.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                out.push(w * 64 + bits.trailing_zeros() as usize);
                bits &= bits - 1;
            }
        }
        out
    }
}

/// A list-lane local's items pointer and length, kept in variables from
/// one access to the next: what [`Lowerer::pinned_list`] checks and loads
/// holds until something runs that could change the list, and a loop over
/// typed arithmetic runs nothing. A null pointer is no header. Every call
/// out of the function drops them (see [`Lowerer::call_out`]), so do an
/// assignment to the local and, for a list it may share, an append.
#[derive(Clone, Copy)]
struct ListHead {
    src: BufSrc,
    kind: HeadKind,
    items: Variable,
    len: Variable,
}

/// A loop that appends to a list: the kept headers its blocks read, a bit
/// each. An append brings each header that may be its list's up to date, so
/// a header the loop doesn't read is dropped on the way in instead.
struct HeadLoop {
    /// Its header block, and its last.
    first: usize,
    last: usize,
    used: u32,
}

/// What a [`ListHead`] describes: a list of a lane, or a container of a
/// [`BufKind`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeadKind {
    List(JitType),
    Buf(BufKind),
}

/// A container read from attribute `name` of the instance that `path` leads
/// to from the local in `slot` (`b.grid.cells`), kept in
/// `pin` from one read to the next: the attribute holds it until something
/// runs that could store another, so a loop over typed arithmetic reads it
/// once. [`NO_PIN`] when none is kept. Dropped with every header (see
/// [`ListHead`]), and by an assignment to the local or a store to an
/// attribute of the name or of one on the path.
struct AttrPin {
    slot: u32,
    path: Vec<String>,
    name: String,
    pin: Variable,
}

/// Where an instance keeps the fields an attribute site or an in-line
/// method body accesses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldsAt {
    /// None of them is accessed.
    Nowhere,
    /// The values split from the class's names.
    Split,
    /// The member slots laid out over the layout with this address.
    Slots(usize),
    /// Some in each.
    Mixed,
}

/// The fields of the instance in local `slot`, of the class at version
/// `ver`: `base` holds the address of the first once the instance has been
/// checked (its class, unshared values that nothing is reading or writing,
/// of which there are at least `need`), and null otherwise. Everything that
/// could change what was checked goes through a call that forgets it (see
/// [`ListHead`]), as does an assignment to the local; a field appended in
/// line only adds to the values, in place.
struct KeptFields {
    slot: u32,
    ver: u64,
    at: FieldsAt,
    need: u32,
    base: Variable,
}

/// A receiver, or an object argument, of in-line method bodies, kept as
/// [`KeptFields`] are: `base` is where its fields are once its guard has
/// passed. An entry takes its key at the first call site that has a use
/// for it, so every call drops all of them, and an assignment of an object
/// local the ones without a key too.
struct KeptReceiver {
    key: Option<ReceiverKey>,
    base: Variable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReceiverKey {
    slot: u32,
    /// The method's token for a receiver, the class's version for an
    /// argument.
    guard: ReceiverGuard,
    at: FieldsAt,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReceiverGuard {
    Method(u32),
    Class(u64),
    /// A method entry, and whether the call's gates with it (see
    /// [`OwnVar::facts`]).
    Entry(u32, bool),
}

/// A loop variable whose pin the loop refills (see [`own_steps`]), or a
/// local with a pin of its own that keeps such a one's item (see
/// [`own_kept`]).
struct OwnVar {
    slot: u32,
    /// The kept item's pin.
    kept: Option<u32>,
    /// The payload pointer of the instance it holds, null when unknown:
    /// each step in line sets it, and whatever drops a kept receiver
    /// drops it.
    inst: Variable,
    /// That instance's class (its payload pointer), null when unknown.
    class: Variable,
    /// What is known of the instance's class, a bit for each of `guards`
    /// (and [`COUNTS_PLAIN`]). A step in line to another instance of the
    /// class keeps it, so a loop asks once.
    facts: Variable,
    guards: Vec<ReceiverGuard>,
}

/// The bit of [`OwnVar::facts`] that says counts are updated plainly.
const COUNTS_PLAIN: i64 = 1 << 62;

/// The most of each a function keeps.
const MAX_KEPT_FIELDS: usize = 4;
const MAX_KEPT_RECEIVERS: usize = 6;

/// No pin's number (`-1` is `None`'s).
const NO_PIN: i64 = -2;

impl AttrPin {
    /// Whether an attribute called `name` is one of those read to get here.
    fn reads(&self, name: &str) -> bool {
        self.name == name || self.path.iter().any(|p| p == name)
    }
}

/// What a header of the container that `site` loads would describe.
fn kept_container(site: &AttrSiteMeta) -> Option<HeadKind> {
    if site.store
        || site.path.iter().any(|p| p == crate::ELEM_SENTINEL)
        || site.ctor.is_some()
        || site.self_ctor.is_some()
    {
        return None;
    }
    if site.lane.is_list() {
        Some(HeadKind::List(site.lane))
    } else {
        site.buf.map(HeadKind::Buf)
    }
}

/// The class version, index and place the guard of attribute site `site`
/// gives its field, for an access of a local's own attribute that exists
/// already.
fn site_position(site: &AttrSiteMeta) -> Option<(u64, u32, FieldsAt)> {
    let (ver, idx, layout) = site.position?;
    if !(site.path.is_empty() || site.var.is_some()) || site.new_key {
        return None;
    }
    if site.slot_member {
        let member = idx & runtime::SLOT_FIELD != 0 && layout != 0;
        member.then_some((ver, idx & !runtime::SLOT_FIELD, FieldsAt::Slots(layout)))
    } else {
        (idx & runtime::SLOT_FIELD == 0).then_some((ver, idx, FieldsAt::Split))
    }
}

/// The most lists a function keeps headers of: past a few, the registers
/// they take cost the loop more than the checks.
const MAX_LIST_HEADS: usize = 6;

impl<'a, 'b> Lowerer<'a, 'b> {
    /// Call a helper that may run any code or change any list.
    fn call_out(&mut self, sig: SigRef, helper: Value, args: &[Value]) -> Inst {
        let call = self.b.ins().call_indirect(sig, helper, args);
        self.drop_heads();
        call
    }

    /// Call a helper that runs no Python code and changes no list.
    fn call_pure(&mut self, sig: SigRef, helper: Value, args: &[Value]) -> Inst {
        self.b.ins().call_indirect(sig, helper, args)
    }

    /// Call another compiled function.
    fn call_native(&mut self, func: FuncRef, args: &[Value]) -> Inst {
        let call = self.b.ins().call(func, args);
        self.drop_heads();
        call
    }

    /// Forget every list's header, at this point of the code, and every
    /// container kept with its attribute. (A local's text or bytes stay
    /// where they are: nothing changes them, and its pin holds them.)
    fn drop_heads(&mut self) {
        for k in 0..self.attr_pins.len() {
            self.drop_attr(k);
        }
        self.drop_receivers(None);
        if self.heads.is_empty() {
            return;
        }
        let none = self.b.ins().iconst(self.ptr_ty, 0);
        for k in 0..self.heads.len() {
            let fixed = matches!(
                (self.heads[k].src, self.heads[k].kind),
                (
                    BufSrc::Local(_),
                    HeadKind::Buf(BufKind::Str | BufKind::Bytes)
                )
            );
            if !fixed {
                self.b.def_var(self.heads[k].items, none);
            }
        }
    }

    /// Forget the kept receivers, or those a new value of local `slot`
    /// makes stale.
    fn drop_receivers(&mut self, slot: Option<u32>) {
        let fields = self
            .kept_fields
            .iter()
            .filter(|k| slot.is_none_or(|s| s == k.slot));
        let receivers = self
            .kept_receivers
            .iter()
            .filter(|k| slot.is_none_or(|s| k.key.is_none_or(|key| key.slot == s)));
        let own = self
            .own_vars
            .iter()
            .filter(|k| slot.is_none_or(|s| s == k.slot));
        let bases: Vec<Variable> = fields
            .map(|k| k.base)
            .chain(receivers.map(|k| k.base))
            .chain(own.flat_map(|k| [k.inst, k.class, k.facts]))
            .collect();
        if bases.is_empty() {
            return;
        }
        let none = self.b.ins().iconst(self.ptr_ty, 0);
        for base in bases {
            self.b.def_var(base, none);
        }
    }

    /// The kept fields attribute site `site` accesses of the instance in
    /// `pin`, and the site's index there.
    fn kept_fields_of(&self, site: u32, pin: Value) -> Option<(usize, u32)> {
        let slot = *self.local_of.get(&pin)?;
        let site = self.tfunc.attr_sites.get(site as usize)?;
        let (ver, idx, at) = site_position(site)?;
        let k = self
            .kept_fields
            .iter()
            .position(|k| (k.slot, k.ver, k.at) == (slot, ver, at))?;
        (site.var.unwrap_or(site.slot) == slot).then_some((k, idx))
    }

    /// The address of the `idx`th field of the `k`th kept fields, whose
    /// instance is `pin`. An instance that fails the checks branches to
    /// `miss`.
    fn kept_field_addr(
        &mut self,
        l: &runtime::ObjLayout,
        k: usize,
        idx: u32,
        pin: Value,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let KeptFields {
            ver,
            at,
            need,
            base,
            ..
        } = self.kept_fields[k];
        let kept = self.b.use_var(base);
        let check = self.b.create_block();
        let have = self.b.create_block();
        // (Each turn's instance is checked anew, by what its loop knows.)
        if self.own_var(pin).is_none() {
            self.b.set_cold_block(check);
        }
        self.b.ins().brif(kept, have, &[], check, &[]);
        self.b.switch_to_block(check);
        let inst = self.inline_arg_guard(l, pin, ver, miss);
        let fields = self.instance_fields(l, inst, at, None, true, miss);
        if at == FieldsAt::Split {
            // (A site's index was in range of the instance it was compiled
            // for, and values are only ever added.)
            let len = self
                .b
                .ins()
                .uload32(t, fields, l.split_len - l.split_values);
            let short = self
                .b
                .ins()
                .icmp_imm(IntCC::UnsignedLessThan, len, i64::from(need));
            self.miss_if(short, miss);
        }
        self.b.def_var(base, fields);
        self.b.ins().jump(have, &[]);
        self.b.switch_to_block(have);
        let fields = self.b.use_var(base);
        self.b.ins().iadd_imm(fields, i64::from(idx) * 16)
    }

    /// The address of the first field of the instance whose payload is
    /// `inst` (its class checked, cells unshared), kept `at`: nothing is
    /// writing them, nor, for a store or an address to keep (`exclusive`),
    /// reading them. `block` is the block of its split values where that's
    /// been checked already, possibly null. Anything else branches to
    /// `miss`.
    fn instance_fields(
        &mut self,
        l: &runtime::ObjLayout,
        inst: Value,
        at: FieldsAt,
        block: Option<Value>,
        exclusive: bool,
        miss: Block,
    ) -> Value {
        match at {
            FieldsAt::Nowhere => inst,
            FieldsAt::Slots(layout) => {
                let layout = self.b.ins().iconst(self.ptr_ty, layout as i64);
                let (vals, bad) = self.laid_out_slots(l, inst, layout, !exclusive);
                self.miss_if(bad, miss);
                vals
            }
            FieldsAt::Split | FieldsAt::Mixed => {
                let given = block.is_some();
                let block = match block {
                    Some(block) => {
                        let none = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
                        self.miss_if(none, miss);
                        block
                    }
                    None => self.inline_split_values(l, inst, exclusive, miss),
                };
                if exclusive && given {
                    let t = MemFlags::trusted();
                    let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
                    let busy = self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0);
                    self.miss_if(busy, miss);
                }
                self.b.ins().iadd_imm(block, i64::from(l.split_values))
            }
        }
    }

    /// Forget the container last read from the `k`th kept attribute.
    fn drop_attr(&mut self, k: usize) {
        let none = self.b.ins().iconst(types::I64, NO_PIN);
        self.b.def_var(self.attr_pins[k].pin, none);
        self.drop_attr_head(k);
        // (A container loaded before this may not be the next read's.)
        self.attr_of.retain(|_, a| *a as usize != k);
    }

    /// Forget the header of the `k`th kept attribute's container.
    fn drop_attr_head(&mut self, k: usize) {
        let mut none = None;
        for h in 0..self.heads.len() {
            if self.heads[h].src == BufSrc::Attr(k as u32) {
                let none = *none.get_or_insert_with(|| self.b.ins().iconst(self.ptr_ty, 0));
                self.b.def_var(self.heads[h].items, none);
            }
        }
    }

    /// The kept container the attribute reads at the front of `stmts` lead
    /// to, two or more of them off the local on top of the stack: its
    /// number, and how many reads there are.
    fn kept_chain(&self, stmts: &[TStmt]) -> Option<(usize, usize)> {
        if self.attr_pins.iter().all(|a| a.path.is_empty()) {
            return None;
        }
        let slot = *self.local_of.get(&self.vstack.last()?.0)?;
        for (n, st) in stmts.iter().enumerate() {
            let TOp::AttrGet { site, out } = st.op else {
                return None;
            };
            let meta = self.tfunc.attr_sites.get(site as usize)?;
            if meta.slot != slot || meta.path.len() != n {
                return None;
            }
            if let Some(k) = self.attr_pin_of(site).filter(|_| n > 0) {
                return Some((k, n + 1));
            }
            if out != JitType::Obj {
                return None;
            }
        }
        None
    }

    /// Lower the reads `stmts` of [`Self::kept_chain`]: made when the
    /// container they lead to isn't kept.
    fn emit_kept_chain(&mut self, k: usize, stmts: &[TStmt]) {
        let var = self.attr_pins[k].pin;
        let have = self.b.use_var(var);
        let read = self.b.create_block();
        let done = self.b.create_block();
        self.b.set_cold_block(read);
        let none = self.b.ins().icmp_imm(IntCC::Equal, have, NO_PIN);
        self.b.ins().brif(none, read, &[], done, &[]);
        self.b.switch_to_block(read);
        for &stmt in stmts {
            self.emit_stmt(stmt);
        }
        let (res, out) = self.pop();
        self.b.def_var(var, res);
        self.drop_attr_head(k);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        // (What the reads validated holds on their path alone.)
        self.recv_facts.clear();
        let res = self.b.use_var(var);
        self.attr_of.insert(res, k as u32);
        self.vstack.push((res, out));
    }

    /// The kept attribute `site` reads, if it's one: its number.
    fn attr_pin_of(&self, site: u32) -> Option<usize> {
        let site = self.tfunc.attr_sites.get(site as usize)?;
        self.attr_pins
            .iter()
            .position(|a| a.slot == site.slot && a.name == site.name && a.path == site.path)
            .filter(|_| kept_container(site).is_some())
    }

    /// Make the header variables of the lists worth keeping one for: the
    /// list-lane locals of a function with a loop, the most used first.
    fn make_heads(&mut self) {
        let converts = |s: &TStmt| matches!(s.op, TOp::CharToStr { .. });
        if self
            .tfunc
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .any(converts)
        {
            let none = self.b.ins().iconst(types::I64, -1);
            for (slot, lane) in self.tfunc.local_types.iter().enumerate() {
                if *lane == Some(JitType::Char) {
                    let pin = self.b.declare_var(types::I64);
                    self.b.def_var(pin, none);
                    self.char_pins.insert(slot as u32, pin);
                }
            }
        }
        let back_edge = self.tfunc.blocks.iter().enumerate().any(|(i, b)| {
            matches!(b.term, TTerm::Jump(t)
                | TTerm::BranchFalse { target: t, .. }
                | TTerm::BranchTrue { target: t, .. } if t <= i)
        });
        if !back_edge || runtime::obj_layout().is_none() {
            return;
        }
        self.make_kept_receivers();
        // The containers that attributes of locals hold: numbered here, by
        // the local and the name.
        let mut attrs: Vec<(u32, &[String], &str)> = Vec::new();
        let attr_no: Vec<Option<(u32, HeadKind)>> = self
            .tfunc
            .attr_sites
            .iter()
            .map(|site| {
                let kind = kept_container(site)?;
                let key = (site.slot, site.path.as_slice(), site.name.as_str());
                let at = attrs.iter().position(|a| *a == key).unwrap_or_else(|| {
                    attrs.push(key);
                    attrs.len() - 1
                });
                Some((at as u32, kind))
            })
            .collect();
        let mut uses: Vec<(BufSrc, HeadKind, u32)> = Vec::new();
        let mut places: Vec<(BufSrc, HeadKind, usize)> = Vec::new();
        let at_block = std::cell::Cell::new(0);
        let mut used = |src: BufSrc, kind: HeadKind| {
            if src == BufSrc::Other {
                return;
            }
            places.push((src, kind, at_block.get()));
            match uses.iter_mut().find(|u| (u.0, u.1) == (src, kind)) {
                Some(u) => u.2 += 1,
                None => uses.push((src, kind, 1)),
            }
        };
        let local = |slot: u32| {
            let lane = self
                .tfunc
                .local_types
                .get(slot as usize)
                .copied()
                .flatten()?;
            lane.is_list().then_some(HeadKind::List(lane))
        };
        for (bi, b) in self.tfunc.blocks.iter().enumerate() {
            at_block.set(bi);
            for st in &b.stmts {
                match st.op {
                    TOp::LoadLocal(slot) => {
                        if let Some(kind) = local(slot) {
                            used(BufSrc::Local(slot), kind);
                        }
                    }
                    TOp::PushGlobalObj { token, lane } if lane.is_list() => {
                        used(BufSrc::Global(token), HeadKind::List(lane));
                    }
                    TOp::BufGet { kind, src }
                    | TOp::BufSet { kind, src }
                    | TOp::BufLen { kind, src } => used(src, HeadKind::Buf(kind)),
                    TOp::AttrGet { site, .. } => {
                        if let Some(&Some((at, kind))) = attr_no.get(site as usize) {
                            used(BufSrc::Attr(at), kind);
                        }
                    }
                    _ => {}
                }
            }
            match b.term {
                TTerm::ForList { seq_slot, buf, .. } => {
                    if let Some(kind) = buf.map(HeadKind::Buf).or_else(|| local(seq_slot)) {
                        used(BufSrc::Local(seq_slot), kind);
                    }
                }
                TTerm::ForLists {
                    seq_slot, n, bufs, ..
                } => {
                    for k in 0..u32::from(n) {
                        let slot = AdapterKind::list_slot(seq_slot, k);
                        let buf = bufs[k as usize].map(HeadKind::Buf);
                        if let Some(kind) = buf.or_else(|| local(slot)) {
                            used(BufSrc::Local(slot), kind);
                        }
                    }
                }
                _ => {}
            }
        }
        // (The first seen wins a tie.)
        uses.sort_by_key(|u| std::cmp::Reverse(u.2));
        uses.truncate(MAX_LIST_HEADS);
        self.head_loops = self.appending_loops(|first, last| {
            let read = |u: &(BufSrc, HeadKind, u32)| {
                let mut at = places.iter().filter(|p| (p.0, p.1) == (u.0, u.1));
                at.any(|p| (first..=last).contains(&p.2))
            };
            (uses.iter().enumerate()).fold(0, |m, (k, u)| m | u32::from(read(u)) << k)
        });
        let none = self.b.ins().iconst(self.ptr_ty, 0);
        let no_pin = self.b.ins().iconst(types::I64, NO_PIN);
        for (src, kind, _) in uses {
            // (Renumbered: only the attributes a header is kept for.)
            let src = if let BufSrc::Attr(at) = src {
                let (slot, path, name) = attrs[at as usize];
                let pin = self.b.declare_var(types::I64);
                self.b.def_var(pin, no_pin);
                self.attr_pins.push(AttrPin {
                    slot,
                    path: path.to_vec(),
                    name: name.to_owned(),
                    pin,
                });
                BufSrc::Attr(self.attr_pins.len() as u32 - 1)
            } else {
                src
            };
            let items = self.b.declare_var(self.ptr_ty);
            let len = self.b.declare_var(types::I64);
            self.b.def_var(items, none);
            self.b.def_var(len, none);
            self.heads.push(ListHead {
                src,
                kind,
                items,
                len,
            });
        }
    }

    /// The function's loops that append to a list, `used` telling which
    /// headers the blocks from one to another read. (Blocks lie in the
    /// order of the code, a loop's between its header and its last back
    /// edge. One entered past its header isn't listed.)
    fn appending_loops(&self, used: impl Fn(usize, usize) -> u32) -> Vec<HeadLoop> {
        let blocks = &self.tfunc.blocks;
        let edges = || {
            let to = |b: &crate::ir::TBlock| b.term.successors().into_iter().flatten();
            (blocks.iter().enumerate()).flat_map(move |(i, b)| to(b).map(move |t| (i, t)))
        };
        let mut loops: Vec<HeadLoop> = Vec::new();
        for (i, t) in edges().filter(|&(i, t)| t <= i) {
            match loops.iter_mut().find(|l| l.first == t) {
                Some(l) => l.last = l.last.max(i),
                None => loops.push(HeadLoop {
                    first: t,
                    last: i,
                    used: 0,
                }),
            }
        }
        loops.retain(|l| {
            let within = |b: usize| (l.first..=l.last).contains(&b);
            let mut stmts = blocks[l.first..=l.last].iter().flat_map(|b| &b.stmts);
            stmts.any(|s| {
                matches!(
                    s.op,
                    TOp::ListAppend | TOp::ListAppendKeep | TOp::AppendTuple { .. }
                )
            }) && !edges().any(|(i, t)| !within(i) && within(t) && t != l.first)
        });
        for l in &mut loops {
            l.used = used(l.first, l.last);
        }
        loops
    }

    /// Whether the header numbered `k` may be kept in the block being
    /// lowered (see [`HeadLoop`]).
    fn head_kept(&self, k: usize) -> bool {
        (self.head_loops.iter())
            .filter(|l| (l.first..=l.last).contains(&self.block))
            .all(|l| l.used >> k & 1 != 0)
    }

    /// The block being lowered ends: a loop it goes on into starts without
    /// the headers the loop doesn't read.
    fn enter_loops(&mut self) {
        if self.head_loops.is_empty() {
            return;
        }
        let from = self.block;
        let to = self.tfunc.blocks[from].term.successors();
        let mut gone = 0;
        for l in &self.head_loops {
            if to.contains(&Some(l.first)) && !(l.first..=l.last).contains(&from) {
                gone |= !l.used;
            }
        }
        for k in 0..self.heads.len() {
            if gone >> k & 1 != 0 {
                let none = self.b.ins().iconst(self.ptr_ty, 0);
                self.b.def_var(self.heads[k].items, none);
            }
        }
    }

    /// Make the variables of the receivers worth keeping checked: the
    /// locals whose attributes the function accesses, the most used first,
    /// and as many entries for in-line method bodies as its calls could
    /// use.
    fn make_kept_receivers(&mut self) {
        let slots_ok = runtime::obj_layout().is_some_and(|l| l.slots_ok);
        let mut uses: Vec<(u32, u64, FieldsAt, u32, u32)> = Vec::new();
        let mut calls = 0usize;
        let mut plain = false;
        for st in self.tfunc.blocks.iter().flat_map(|b| &b.stmts) {
            match st.op {
                TOp::AttrGet { site, .. } | TOp::AttrSet { site } => {
                    let Some(site) = self.tfunc.attr_sites.get(site as usize) else {
                        continue;
                    };
                    let Some((ver, idx, at)) = site_position(site) else {
                        continue;
                    };
                    if at != FieldsAt::Split && !slots_ok {
                        continue;
                    }
                    let slot = site.var.unwrap_or(site.slot);
                    let key = (slot, ver, at);
                    match uses.iter_mut().find(|u| (u.0, u.1, u.2) == key) {
                        Some(u) => {
                            u.3 = u.3.max(idx + 1);
                            u.4 += 1;
                        }
                        None => uses.push((slot, ver, at, idx + 1, 1)),
                    }
                }
                TOp::CallMethod { token, .. } if token & runtime::METHOD_NATIVE == 0 => {
                    calls += 1;
                }
                // (One entry for what every in-line function body asks.)
                TOp::CallPy { .. } | TOp::CallPyKw { .. } => plain = true,
                _ => {}
            }
        }
        uses.sort_by_key(|u| std::cmp::Reverse(u.4));
        uses.truncate(MAX_KEPT_FIELDS);
        let none = self.b.ins().iconst(self.ptr_ty, 0);
        let mut own: Vec<u32> = self.own_steps.iter().map(|s| s.var).collect();
        own.sort_unstable();
        own.dedup();
        let kept = own_kept(self.tfunc);
        let own = own
            .into_iter()
            .map(|slot| (slot, None))
            .chain(kept.iter().map(|k| (k.slot, Some(k.pin))));
        for (slot, kept) in own.collect::<Vec<_>>() {
            let inst = self.b.declare_var(self.ptr_ty);
            let class = self.b.declare_var(self.ptr_ty);
            let facts = self.b.declare_var(types::I64);
            self.b.def_var(inst, none);
            self.b.def_var(class, none);
            self.b.def_var(facts, none);
            self.own_vars.push(OwnVar {
                slot,
                kept,
                inst,
                class,
                facts,
                guards: Vec::new(),
            });
        }
        for (slot, ver, at, need, _) in uses {
            let base = self.b.declare_var(self.ptr_ty);
            self.b.def_var(base, none);
            self.kept_fields.push(KeptFields {
                slot,
                ver,
                at,
                need,
                base,
            });
        }
        for _ in 0..(calls * 2 + usize::from(plain)).min(MAX_KEPT_RECEIVERS) {
            let base = self.b.declare_var(self.ptr_ty);
            self.b.def_var(base, none);
            self.kept_receivers.push(KeptReceiver { key: None, base });
        }
    }

    /// [`Self::pinned_list`]'s items and length for the list in `pin`,
    /// loaded from `src`: from its header when it has one, else checked and,
    /// unborrowed, kept there.
    fn list_items(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        src: BufSrc,
        elem: JitType,
        miss: Block,
        read: bool,
    ) -> (Value, Value) {
        let head = self
            .heads
            .iter()
            .position(|h| {
                h.src == src && matches!(h.kind, HeadKind::List(l) if l.elem_lane() == Some(elem))
            })
            .filter(|&k| self.head_kept(k))
            .map(|k| self.heads[k]);
        let Some(head) = head else {
            let (items, len, _) = self.pinned_list(l, pin, &[elem], miss, read);
            return (items, len);
        };
        let kept = self.b.use_var(head.items);
        let check = self.b.create_block();
        let have = self.b.create_block();
        self.b.set_cold_block(check);
        self.b.ins().brif(kept, have, &[], check, &[]);
        self.b.switch_to_block(check);
        let (items, len, _) = self.pinned_list(l, pin, &[elem], miss, false);
        self.b.def_var(head.items, items);
        self.b.def_var(head.len, len);
        self.b.ins().jump(have, &[]);
        self.b.switch_to_block(have);
        (self.b.use_var(head.items), self.b.use_var(head.len))
    }

    /// Where the pinned value `pin` was loaded from, while that still
    /// names it.
    fn pin_src(&self, pin: Value) -> BufSrc {
        if let Some(&slot) = self.local_of.get(&pin) {
            return BufSrc::Local(slot);
        }
        if let Some(&k) = self.attr_of.get(&pin) {
            return BufSrc::Attr(k);
        }
        self.global_of
            .get(&pin)
            .map_or(BufSrc::Other, |&token| BufSrc::Global(token))
    }

    /// The items and their count of the container in `pin`, holding them as
    /// `kind`: from its header when it has one, else asked of the embedder,
    /// and kept there. A container of another kind branches to `miss`.
    fn buf_items(&mut self, pin: Value, src: BufSrc, kind: BufKind, miss: Block) -> (Value, Value) {
        let head = self
            .heads
            .iter()
            .position(|h| h.src == src && h.kind == HeadKind::Buf(kind))
            .filter(|&k| self.head_kept(k))
            .map(|k| self.heads[k]);
        let have = head.map(|head| {
            let kept = self.b.use_var(head.items);
            let check = self.b.create_block();
            let have = self.b.create_block();
            self.b.set_cold_block(check);
            self.b.ins().brif(kept, have, &[], check, &[]);
            self.b.switch_to_block(check);
            have
        });
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::buf_items_helper_addr() as i64);
        let kindv = self.b.ins().iconst(types::I64, kind.code());
        let call = self.call_pure(sig, helper, &[self.frame_ptr, pin, kindv]);
        let items = self.b.inst_results(call)[0];
        let none = self.b.ins().icmp_imm(IntCC::Equal, items, 0);
        self.miss_if(none, miss);
        let len = self.b.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        );
        let (Some(head), Some(have)) = (head, have) else {
            return (items, len);
        };
        self.b.def_var(head.items, items);
        self.b.def_var(head.len, len);
        self.b.ins().jump(have, &[]);
        self.b.switch_to_block(have);
        (self.b.use_var(head.items), self.b.use_var(head.len))
    }

    /// Lower the exit of an operation whose checks branched to `miss`: the
    /// interpreter takes it over at `pc`, with `snapshot`. Lowering goes on
    /// where it was.
    fn miss_deopts(&mut self, miss: Block, pc: u32, snapshot: &[(Value, JitType)]) {
        let on = self.b.create_block();
        self.b.ins().jump(on, &[]);
        self.b.switch_to_block(miss);
        // An in-line method body restarts the call instead.
        if let Some(restart) = self.miss_redirect {
            self.b.ins().jump(restart, &[]);
        } else {
            self.emit_deopt(pc, snapshot);
        }
        self.b.switch_to_block(on);
    }

    /// Whether the character `c` is in `set`, a bit for each ASCII one: 0 or
    /// 1.
    fn char_in(&mut self, c: Value, set: [u64; 2]) -> Value {
        let word = |k: usize| set[k] as i64;
        let low = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, c, 64);
        let (w0, w1) = (
            self.b.ins().iconst(types::I64, word(0)),
            self.b.ins().iconst(types::I64, word(1)),
        );
        let bits = self.b.ins().select(low, w0, w1);
        // (The shift takes its count modulo 64.)
        let bit = self.b.ins().ushr(bits, c);
        let ascii = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, c, 128);
        let ascii = self.b.ins().uextend(types::I64, ascii);
        self.b.ins().band(bit, ascii)
    }

    /// [`TOp::CharIs`].
    fn emit_char_is(&mut self, test: StrMethod) {
        let (c, _) = self.pop();
        let set = test.ascii_set().expect("a test of characters");
        let found = self.b.declare_var(types::I64);
        let bit = self.char_in(c, set);
        self.b.def_var(found, bit);
        let wide = self.b.create_block();
        let done = self.b.create_block();
        let other = self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, c, 127);
        self.b.ins().brif(other, wide, &[], done, &[]);
        self.b.switch_to_block(wide);
        self.b.set_cold_block(wide);
        let sig = self.list_helper_sig();
        let helper = runtime::char_is_helper_addr() as i64;
        let helper = self.b.ins().iconst(self.ptr_ty, helper);
        let test = self.b.ins().iconst(types::I64, test as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, c, test]);
        let answer = self.b.inst_results(call)[0];
        self.b.def_var(found, answer);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        let v = self.b.use_var(found);
        self.vstack.push((v, JitType::Bool));
    }

    /// [`TOp::CharToStr`]: the string of a character read from a local is
    /// kept while the local holds it.
    fn emit_char_to_str(&mut self, depth: u8) {
        let at = self.vstack.len() - 1 - usize::from(depth);
        let (c, _) = self.vstack[at];
        let kept = self.local_of.get(&c).and_then(|s| self.char_pins.get(s));
        let Some(&kept) = kept else {
            self.vstack[at] = (self.char_str(c), JitType::Str);
            return;
        };
        let have = self.b.use_var(kept);
        let make = self.b.create_block();
        let done = self.b.create_block();
        let none = self.b.ins().icmp_imm(IntCC::SignedLessThan, have, 0);
        self.b.ins().brif(none, make, &[], done, &[]);
        self.b.switch_to_block(make);
        let pin = self.char_str(c);
        self.b.def_var(kept, pin);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.vstack[at] = (self.b.use_var(kept), JitType::Str);
    }

    /// The pin of the string of the character `c`.
    fn char_str(&mut self, c: Value) -> Value {
        let sig = self.pin_helper_sig();
        let helper = runtime::char_str_helper_addr() as i64;
        let helper = self.b.ins().iconst(self.ptr_ty, helper);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, c]);
        self.b.inst_results(call)[0]
    }

    /// Lower the slow way of an operation that gives `v` unless its checks
    /// branched to `miss`: a helper answers instead, or, with a negative
    /// number, sends the activation to the interpreter at `pc`. Lowering
    /// goes on with what either gave.
    fn miss_asks(
        &mut self,
        miss: Block,
        v: Value,
        (sig, helper): (SigRef, usize),
        args: &[Value],
        pc: u32,
        snapshot: &[(Value, JitType)],
    ) -> Value {
        let got = self.b.declare_var(types::I64);
        self.b.def_var(got, v);
        let done = self.b.create_block();
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(miss);
        self.b.set_cold_block(miss);
        let helper = self.b.ins().iconst(self.ptr_ty, helper as i64);
        let mut all = vec![self.frame_ptr];
        all.extend_from_slice(args);
        let call = self.call_pure(sig, helper, &all);
        let answer = self.b.inst_results(call)[0];
        self.b.def_var(got, answer);
        let none = self.b.ins().icmp_imm(IntCC::SignedLessThan, answer, 0);
        let out = self.b.create_block();
        self.b.ins().brif(none, out, &[], done, &[]);
        self.b.switch_to_block(done);
        self.miss_deopts(out, pc, snapshot);
        self.b.use_var(got)
    }

    /// The `i`th of the items of a container of `kind`; one its lane can't
    /// hold branches to `miss`.
    fn buf_item(&mut self, items: Value, i: Value, kind: BufKind, miss: Block) -> Value {
        let t = MemFlags::trusted();
        let off = self.b.ins().ishl_imm(i, kind.shift());
        let at = self.b.ins().iadd(items, off);
        match kind {
            BufKind::Bytes
            | BufKind::ByteArray
            | BufKind::View
            | BufKind::ViewMut
            | BufKind::U8
            | BufKind::Str => self.b.ins().uload8(types::I64, t, at, 0),
            BufKind::I8 => self.b.ins().sload8(types::I64, t, at, 0),
            BufKind::I16 => self.b.ins().sload16(types::I64, t, at, 0),
            BufKind::U16 => self.b.ins().uload16(types::I64, t, at, 0),
            BufKind::I32 => self.b.ins().sload32(t, at, 0),
            BufKind::U32 => self.b.ins().uload32(t, at, 0),
            BufKind::I64 => self.b.ins().load(types::I64, t, at, 0),
            BufKind::U64 => {
                let v = self.b.ins().load(types::I64, t, at, 0);
                let wide = self.b.ins().icmp_imm(IntCC::SignedLessThan, v, 0);
                self.miss_if(wide, miss);
                v
            }
            BufKind::F64 => self.b.ins().load(types::F64, t, at, 0),
            BufKind::TupleInt | BufKind::TupleFloat => {
                let layout = runtime::obj_layout().and_then(|l| Self::lane_tag(l, kind.elem()));
                let (want, off, ty) = layout.unwrap_or((0, 8, Self::cl_ty(kind.elem())));
                let tag = self.b.ins().uload8(types::I32, t, at, 0);
                let other = self.b.ins().icmp_imm(IntCC::NotEqual, tag, i64::from(want));
                self.miss_if(other, miss);
                self.b.ins().load(ty, t, at, off)
            }
        }
    }

    /// [`TOp::GuardBuf`].
    fn emit_guard_buf(&mut self, kind: BufKind, depth: u8, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, lane) = self.vstack[self.vstack.len() - 1 - usize::from(depth)];
        if kind == BufKind::Str {
            if lane != JitType::Str {
                // (Any string will do, ASCII or not.)
                let sig = self.pin_helper_sig();
                let helper = runtime::str_len_helper_addr() as i64;
                let helper = self.b.ins().iconst(self.ptr_ty, helper);
                let call = self.call_pure(sig, helper, &[self.frame_ptr, pin]);
                let len = self.b.inst_results(call)[0];
                let other = self.b.ins().icmp_imm(IntCC::SignedLessThan, len, 0);
                let cont = self.guard(other, pc, &snapshot);
                self.b.switch_to_block(cont);
            }
            return;
        }
        let miss = self.b.create_block();
        let src = self.pin_src(pin);
        self.buf_items(pin, src, kind, miss);
        self.miss_deopts(miss, pc, &snapshot);
    }

    /// [`TOp::BufGet`].
    fn emit_buf_get(&mut self, kind: BufKind, pc: u32) {
        let snapshot = self.vstack.clone();
        let (idx, _) = self.pop();
        let (pin, _) = self.pop();
        let miss = self.b.create_block();
        let src = self.pin_src(pin);
        let (items, len) = self.buf_items(pin, src, kind, miss);
        let i = self.seq_index(len, idx, miss);
        let v = self.buf_item(items, i, kind, miss);
        if kind == BufKind::Str {
            // A string that isn't ASCII has its characters found by the
            // embedder.
            let sig = self.list_helper_sig();
            let helper = runtime::str_ord_at_helper_addr();
            let v = self.miss_asks(miss, v, (sig, helper), &[pin, idx], pc, &snapshot);
            self.vstack.push((v, JitType::Char));
            return;
        }
        self.miss_deopts(miss, pc, &snapshot);
        self.vstack.push((v, kind.elem()));
    }

    /// [`TOp::BufSet`].
    fn emit_buf_set(&mut self, kind: BufKind, pc: u32) {
        let snapshot = self.vstack.clone();
        let (idx, _) = self.pop();
        let (pin, _) = self.pop();
        let (val, vty) = self.pop();
        let miss = self.b.create_block();
        let src = self.pin_src(pin);
        let (items, len) = self.buf_items(pin, src, kind, miss);
        let i = self.seq_index(len, idx, miss);
        let at = self.buf_store_at(items, i, val, kind, miss);
        self.buf_put(at, val, vty, kind);
        self.miss_deopts(miss, pc, &snapshot);
    }

    /// The address of the `i`th of the items of a container of `kind`, for
    /// a store of `val`; one the item can't hold branches to `miss`.
    fn buf_store_at(
        &mut self,
        items: Value,
        i: Value,
        val: Value,
        kind: BufKind,
        miss: Block,
    ) -> Value {
        if let Some((low, high)) = kind.range() {
            // (One compare for both ends.)
            let from_low = if low == 0 {
                val
            } else {
                self.b.ins().iadd_imm(val, -low)
            };
            let span = self.b.ins().iconst(types::I64, high - low);
            let out = self
                .b
                .ins()
                .icmp(IntCC::UnsignedGreaterThan, from_low, span);
            self.miss_if(out, miss);
        }
        let off = self.b.ins().ishl_imm(i, kind.shift());
        self.b.ins().iadd(items, off)
    }

    /// Store `val`, of lane `vty`, as the item at `at` of a container of
    /// `kind` (see [`Self::buf_store_at`]).
    fn buf_put(&mut self, at: Value, val: Value, vty: JitType, kind: BufKind) {
        let t = MemFlags::trusted();
        match kind.shift() {
            0 => {
                self.b.ins().istore8(t, val, at, 0);
            }
            1 => {
                self.b.ins().istore16(t, val, at, 0);
            }
            2 => {
                self.b.ins().istore32(t, val, at, 0);
            }
            _ => {
                let v = if kind == BufKind::F64 && vty != JitType::Float {
                    self.b.ins().fcvt_from_sint(types::F64, val)
                } else {
                    val
                };
                self.b.ins().store(t, v, at, 0);
            }
        }
    }

    /// [`TOp::BufLen`].
    fn emit_buf_len(&mut self, kind: BufKind, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let miss = self.b.create_block();
        let src = self.pin_src(pin);
        let (_, mut len) = self.buf_items(pin, src, kind, miss);
        if kind == BufKind::Str {
            let sig = self.pin_helper_sig();
            let helper = runtime::str_len_helper_addr();
            len = self.miss_asks(miss, len, (sig, helper), &[pin], pc, &snapshot);
        } else {
            self.miss_deopts(miss, pc, &snapshot);
        }
        self.vstack.push((len, JitType::Int));
    }

    fn new(b: &'a mut FunctionBuilder<'b>, tfunc: &'a TFunc, ptr_ty: Type) -> Lowerer<'a, 'b> {
        // Placeholders overwritten at the top of `build` before any use.
        let dummy = Value::from_u32(0);
        Lowerer {
            b,
            tfunc,
            ptr_ty,
            cl_blocks: Vec::new(),
            vars: Vec::new(),
            frame_ptr: dummy,
            locals_base: dummy,
            spill_base: dummy,
            tags_base: dummy,
            call_args_base: dummy,
            call_tags_base: dummy,
            call_sig: None,
            call_dyn_sig: None,
            call_method_sig: None,
            math_unary_sig: None,
            math_binary_sig: None,
            list_sig: None,
            pin_sig: None,
            dict_sig: None,
            quad_sig: None,
            poll_sig: None,
            poll_countdown: None,
            global_obj_vars: HashMap::default(),
            vstack: Vec::new(),
            local_of: HashMap::default(),
            char_pins: HashMap::default(),
            room: None,
            global_of: HashMap::default(),
            heads: Vec::new(),
            head_loops: Vec::new(),
            block: 0,
            attr_pins: Vec::new(),
            attr_of: HashMap::default(),
            kept_fields: Vec::new(),
            kept_receivers: Vec::new(),
            own_vars: Vec::new(),
            own_pins: HashSet::default(),
            made: None,
            fresh_list: None,
            recv_facts: Vec::new(),
            pending_facts: None,
            facts_kept: false,
            facts_through_update: false,
            self_func: None,
            self_slot: None,
            self_sig: None,
            self_slow_sig: None,
            leaves: Vec::new(),
            inline_method: None,
            miss_redirect: None,
            rows: Vec::new(),
            assignable: Vec::new(),
            slot_spans: Vec::new(),
            unsaved: Unsaved::default(),
            own_steps: Vec::new(),
            var_slots: Vec::new(),
            unlisted_assignment: false,
            called_leaf: false,
        }
    }

    /// Assign the managed local `var` (anything but its entry load).
    fn def_local(&mut self, var: Variable, v: Value) {
        let listed = self
            .var_slots
            .get(var.index())
            .and_then(|&slot| self.assignable.get(slot as usize))
            .copied()
            .unwrap_or(false);
        if !listed {
            debug_assert!(false, "an assignment `assigned_slots` doesn't list");
            self.unlisted_assignment = true;
        }
        self.b.def_var(var, v);
        let slot = self.var_slots.get(var.index()).copied();
        if let Some(slot) = slot {
            self.unsaved.assigned(slot);
        }
        // (A value loaded before this no longer names the local.)
        self.local_of.retain(|_, s| Some(*s) != slot);
        if let Some(&kept) = slot.as_ref().and_then(|s| self.char_pins.get(s)) {
            let none = self.b.ins().iconst(types::I64, -1);
            self.b.def_var(kept, none);
        }
        let mut none = None;
        for k in 0..self.heads.len() {
            if matches!(self.heads[k].src, BufSrc::Local(s) if Some(s) == slot) {
                let none = *none.get_or_insert_with(|| self.b.ins().iconst(self.ptr_ty, 0));
                self.b.def_var(self.heads[k].items, none);
            }
        }
        for k in 0..self.attr_pins.len() {
            if Some(self.attr_pins[k].slot) == slot {
                self.drop_attr(k);
            }
        }
        if let Some(slot) = slot {
            let lane = self.tfunc.local_types.get(slot as usize);
            if matches!(lane, Some(None | Some(JitType::Obj))) {
                self.drop_receivers(Some(slot));
            }
        }
    }

    fn cl_ty(ty: JitType) -> Type {
        match ty {
            JitType::Float => types::F64,
            _ => types::I64,
        }
    }

    fn tag(ty: JitType) -> i64 {
        match ty {
            JitType::Int => SlotTag::Int as i64,
            JitType::Float => SlotTag::Float as i64,
            JitType::Bool => SlotTag::Bool as i64,
            JitType::ListInt
            | JitType::ListFloat
            | JitType::ListBool
            | JitType::ListObj
            | JitType::ListListFloat
            | JitType::ListListInt => SlotTag::ListPin as i64,
            // RFC 0071 WS6 — `Str`/`Bytes` pins spill like object pins
            // (the rebuild resolves the pin to the real payload).
            // RFC 0073 WS2 — `Dict` pins ride the same tag.
            JitType::Obj | JitType::Str | JitType::Bytes | JitType::Dict => SlotTag::ObjPin as i64,
            JitType::Char => SlotTag::Char as i64,
            JitType::Unknown => SlotTag::Int as i64,
        }
    }

    fn build(&mut self) {
        let trusted = MemFlags::trusted();

        // Entry / prologue block carries the function param (frame ptr).
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        self.b.switch_to_block(entry);
        self.frame_ptr = self.b.block_params(entry)[0];
        self.locals_base = self
            .b
            .ins()
            .load(self.ptr_ty, trusted, self.frame_ptr, OFF_LOCALS);
        self.spill_base = self
            .b
            .ins()
            .load(self.ptr_ty, trusted, self.frame_ptr, OFF_STACK_SPILL);
        self.tags_base = self
            .b
            .ins()
            .load(self.ptr_ty, trusted, self.frame_ptr, OFF_STACK_TAGS);
        // RFC 0071 WS4 — `BuildList` stages its elements through the
        // same marshal buffer as call arguments, so a call-free
        // function that builds lists still needs the base loaded.
        // RFC 0074 — the opaque-call and generic-store lanes stage
        // through it too, and the pair-loop terminator reads its
        // second element back from it.
        let stages_elements = self.tfunc.blocks.iter().any(|tb| {
            matches!(tb.term, TTerm::ForIterPair { .. })
                || tb.stmts.iter().any(|s| {
                    matches!(
                        s.op,
                        TOp::BuildList {
                            none_fill: false,
                            ..
                        } | TOp::BuildTuple { .. }
                            | TOp::AppendTuple { .. }
                            | TOp::BuildMap { .. }
                            | TOp::BuildSet { .. }
                            | TOp::BuildString { .. }
                            | TOp::CallDyn { .. }
                            | TOp::DynAttrSet { .. }
                            | TOp::ContainsDyn { .. }
                            | TOp::DynBinary { .. }
                            | TOp::DynCompare { .. }
                            | TOp::DynGetItem
                            | TOp::DynSetItem
                            | TOp::DynUnary { .. }
                    )
                })
        });
        if !self.tfunc.callee_spans.is_empty()
            || !self.tfunc.method_sites.is_empty()
            || !self.tfunc.str_method_sites.is_empty()
            || stages_elements
        {
            self.call_args_base =
                self.b
                    .ins()
                    .load(self.ptr_ty, trusted, self.frame_ptr, OFF_CALL_ARGS);
            self.call_tags_base =
                self.b
                    .ins()
                    .load(self.ptr_ty, trusted, self.frame_ptr, OFF_CALL_TAGS);
        }

        // One block per TBlock, with one block parameter per
        // entry-stack lane (RFC 0069 WS2).
        self.cl_blocks = Vec::with_capacity(self.tfunc.blocks.len());
        for tb in &self.tfunc.blocks {
            let cl = self.b.create_block();
            for &ty in &tb.entry_stack {
                self.b.append_block_param(cl, Self::cl_ty(ty));
            }
            self.cl_blocks.push(cl);
        }

        // RFC 0067 WS2 — the poll countdown. Seeded once per
        // activation; every loop-header visit decrements it and calls
        // the embedder's poll helper on expiry (GIL hand-off inline,
        // deopt at the header only for interpreter-required work).
        // Skipped entirely when the embedder registered no helper
        // (this crate's standalone unit tests) or the function has no
        // loops to instrument.
        if runtime::poll_helper_addr() != 0 && !self.tfunc.osr_entries.is_empty() {
            let var = self.b.declare_var(types::I64);
            let seed = self.b.ins().iconst(types::I64, runtime::JIT_POLL_STRIDE);
            self.b.def_var(var, seed);
            self.poll_countdown = Some(var);
        }

        // The obj-globals' pin registers, unknown until first asked.
        let mut codes: Vec<i64> = self
            .tfunc
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter_map(|st| match st.op {
                TOp::PushGlobalObj { token, lane } => {
                    Some(runtime::global_obj_list_code(token, lane))
                }
                _ => None,
            })
            .collect();
        codes.sort_unstable();
        codes.dedup();
        for code in codes {
            let var = self.b.declare_var(types::I64);
            let unknown = self.b.ins().iconst(types::I64, i64::MIN);
            self.b.def_var(var, unknown);
            self.global_obj_vars.insert(code, var);
        }

        // Declare + initialise a variable per managed local.
        self.vars = vec![None; self.tfunc.n_locals as usize];
        self.assignable = assigned_slots(self.tfunc);
        self.slot_spans = slot_spans(self.tfunc);
        self.own_steps = own_steps(self.tfunc);
        self.unsaved = Unsaved::new(self.tfunc);
        let entered_once =
            self.tfunc.osr_entries.is_empty() && self.tfunc.resume_entries.is_empty();
        for slot in 0..self.tfunc.local_types.len() {
            if let Some(ty) = self.tfunc.local_types[slot] {
                let cl = Self::cl_ty(ty);
                let var = self.b.declare_var(cl);
                let off = (slot as i32) * 8;
                let v = if entered_once && self.tfunc.unset_locals.contains(&(slot as u32)) {
                    self.unset(cl)
                } else {
                    self.b.ins().load(cl, trusted, self.locals_base, off)
                };
                self.b.def_var(var, v);
                self.vars[slot] = Some(var);
                if self.var_slots.len() <= var.index() {
                    self.var_slots.resize(var.index() + 1, u32::MAX);
                }
                self.var_slots[var.index()] = slot as u32;
            }
        }
        self.make_heads();

        // Entry dispatch (RFC 0059 WS3b): `entry_pc == 0` enters at the
        // function start; a recognized loop-header pc OSR-enters its
        // block (all OSR blocks have empty boundary stacks). The VM
        // guarantees every managed local was packed before an OSR entry.
        // RFC 0071 WS5 — a generator *resume* pc enters its yield's
        // continuation block, whose single boundary value (the sent
        // value, object lane) arrives in `ret_bits`.
        let entry_target = self.cl_blocks[self.tfunc.entry_block];
        if self.tfunc.osr_entries.is_empty() && self.tfunc.resume_entries.is_empty() {
            self.b.ins().jump(entry_target, &[]);
        } else {
            let entry_pc = self
                .b
                .ins()
                .load(types::I32, trusted, self.frame_ptr, OFF_ENTRY_PC);
            for e in &self.tfunc.osr_entries {
                let hit = self
                    .b
                    .ins()
                    .icmp_imm(IntCC::Equal, entry_pc, i64::from(e.pc));
                let next = self.b.create_block();
                let target = self.cl_blocks[e.block];
                if let Some(l) = self.unsaved.within[e.block] {
                    let load = self.b.create_block();
                    self.b.ins().brif(hit, load, &[], next, &[]);
                    self.b.switch_to_block(load);
                    self.reload_locals(l);
                    self.b.ins().jump(target, &[]);
                } else {
                    self.b.ins().brif(hit, target, &[], next, &[]);
                }
                self.b.switch_to_block(next);
            }
            for e in &self.tfunc.resume_entries {
                let hit = self
                    .b
                    .ins()
                    .icmp_imm(IntCC::Equal, entry_pc, i64::from(e.pc));
                let next = self.b.create_block();
                let target = self.cl_blocks[e.block];
                let sent = self
                    .b
                    .ins()
                    .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
                self.b
                    .ins()
                    .brif(hit, target, &[BlockArg::from(sent)], next, &[]);
                self.b.switch_to_block(next);
            }
            for &slot in &self.tfunc.unset_locals {
                if let Some(var) = self.vars[slot as usize] {
                    let ty = self.tfunc.local_types[slot as usize].expect("a managed local");
                    let v = self.unset(Self::cl_ty(ty));
                    self.b.def_var(var, v);
                }
            }
            self.b.ins().jump(entry_target, &[]);
        }

        // Emit each block body, seeding the abstract stack from the
        // block's parameters.
        for bi in 0..self.tfunc.blocks.len() {
            let cl = self.cl_blocks[bi];
            self.b.switch_to_block(cl);
            self.block = bi;
            self.unsaved.enter(bi);
            self.vstack.clear();
            let params: Vec<Value> = self.b.block_params(cl).to_vec();
            for (v, &ty) in params.iter().zip(&self.tfunc.blocks[bi].entry_stack) {
                self.vstack.push((*v, ty));
            }
            self.emit_block(bi);
        }
    }

    /// The current abstract stack as block-call arguments.
    fn block_args(&self) -> Vec<BlockArg> {
        self.vstack
            .iter()
            .map(|&(v, _)| BlockArg::from(v))
            .collect()
    }

    fn emit_block(&mut self, bi: usize) {
        // RFC 0067 WS2 — instrument loop headers with the eval-breaker
        // poll. Headers are exactly the OSR-enterable blocks (backward-
        // jump targets with an empty boundary stack), so a pending-work
        // deopt here resumes the interpreter in a state the existing
        // spill/rebuild machinery already describes.
        if let Some(cd_var) = self.poll_countdown {
            if let Some(header_pc) = self
                .tfunc
                .osr_entries
                .iter()
                .find(|e| e.block == bi)
                .map(|e| e.pc)
            {
                self.emit_poll(cd_var, header_pc);
            } else if let TTerm::ForList { pc, .. }
            | TTerm::ForLists { pc, .. }
            | TTerm::ForIter { pc, .. }
            | TTerm::ForIterPair { pc, .. } = self.tfunc.blocks[bi].term
            {
                // RFC 0073 WS1 — a comprehension loop header is not
                // OSR-enterable (its boundary stack is non-empty), but
                // it is still a loop header: poll here too, spilling
                // the live entry stack so the pending-work deopt
                // resumes exactly at the `FOR_ITER`.
                self.emit_poll(cd_var, pc);
            }
        }
        let block = self.tfunc.blocks[bi].clone();
        self.recv_facts.clear();
        let chain_helper = runtime::attr_get_chain_helper_addr();
        let cached_chain_helper = runtime::cached_attr_chain_helper_addr();
        let mut i = 0;
        while i < block.stmts.len() {
            let stmt = block.stmts[i];
            if let (TOp::ListGet { elem }, None) = (stmt.op, self.miss_redirect) {
                if let Some(n) = row_window(elem, &block.stmts[i + 1..]) {
                    if let Some(row) = self.open_row(elem) {
                        for &st in &block.stmts[i + 1..=i + n] {
                            self.emit_stmt(st);
                        }
                        self.close_row(&row, stmt.pc);
                        i += 1 + n;
                        continue;
                    }
                }
            }
            if let Some(window) = block.stmts.get(i..i + 4) {
                if self.repeated_scalar_read(window) {
                    self.emit_stmt(window[0]);
                    self.emit_stmt(window[1]);
                    // The first guarded read establishes a callback-free scalar
                    // value. The second local load cannot change the receiver.
                    self.vstack.push(*self.vstack.last().expect("scalar read"));
                    i += 4;
                    continue;
                }
            }
            if let Some((k, n)) = self.kept_chain(&block.stmts[i..]) {
                self.emit_kept_chain(k, &block.stmts[i..i + n]);
                i += n;
                continue;
            }
            if cached_chain_helper != 0
                && matches!(
                    stmt.op,
                    TOp::AttrGet {
                        out: JitType::Obj,
                        ..
                    } | TOp::DynAttrGet { .. }
                )
            {
                let mut end = i;
                let mut guarded = 0u32;
                let mut first_site = 0u32;
                let mut dynamic = false;
                while end < block.stmts.len() && end - i < runtime::MAX_CACHED_ATTR_CHAIN_LEN {
                    let next = block.stmts[end];
                    if stmt.pc.checked_add((end - i) as u32) != Some(next.pc)
                        || self
                            .tfunc
                            .null_spans
                            .iter()
                            .any(|span| span.live_from == next.pc)
                    {
                        break;
                    }
                    match next.op {
                        TOp::AttrGet {
                            site,
                            out: JitType::Obj,
                        } if !dynamic => {
                            if guarded == 0 {
                                first_site = site;
                            }
                            if first_site.checked_add(guarded) != Some(site)
                                || guarded as usize >= runtime::MAX_ATTR_CHAIN_LEN
                            {
                                break;
                            }
                            guarded += 1;
                        }
                        TOp::DynAttrGet { .. } => dynamic = true,
                        _ => break,
                    }
                    end += 1;
                }
                let total = end - i;
                if dynamic && total >= 2 {
                    // Keep existing analyzer/type rules. Fuse only its explicit guard of
                    // an adjacent result at depth zero, never infer a new integer lane.
                    let int_result = block.stmts.get(end).is_some_and(|next| {
                        matches!(next.op, TOp::UnboxInt { depth: 0 })
                            && stmt.pc.checked_add(total as u32) == Some(next.pc)
                    });
                    let resume = end + usize::from(int_result);
                    self.emit_cached_attr_chain(
                        cached_chain_helper,
                        first_site,
                        guarded,
                        total as u32,
                        int_result,
                        &block.stmts[i..resume],
                    );
                    self.recv_facts.clear();
                    i = resume;
                    continue;
                }
            }

            if chain_helper != 0 {
                if let TOp::AttrGet {
                    site,
                    out: JitType::Obj,
                } = stmt.op
                {
                    let mut end = i + 1;
                    let mut out = JitType::Obj;
                    while end < block.stmts.len()
                        && end - i < runtime::MAX_ATTR_CHAIN_LEN
                        && out == JitType::Obj
                    {
                        let next = block.stmts[end];
                        let TOp::AttrGet {
                            site: next_site,
                            out: next_out,
                        } = next.op
                        else {
                            break;
                        };
                        let distance = (end - i) as u32;
                        if site.checked_add(distance) != Some(next_site)
                            || stmt.pc.checked_add(distance) != Some(next.pc)
                        {
                            break;
                        }
                        out = next_out;
                        end += 1;
                    }
                    if end - i >= 2 {
                        self.emit_attr_get_chain(
                            chain_helper,
                            site,
                            (end - i) as u32,
                            out,
                            stmt.pc,
                        );
                        self.recv_facts.clear();
                        i = end;
                        continue;
                    }
                }
            }
            self.emit_stmt(stmt);
            i += 1;
        }
        // (What the next block takes from the stack may outlive the turn.)
        for k in 0..self.vstack.len() {
            let v = self.vstack[k].0;
            self.vstack[k].0 = self.keep_pin(v);
        }
        self.enter_loops();
        self.save_locals(bi);
        match block.term {
            TTerm::Return => self.emit_return(),
            TTerm::ReturnNone => self.emit_return_none(),
            TTerm::Jump(t) => {
                let args = self.block_args();
                let target = self.cl_blocks[t];
                self.b.ins().jump(target, &args);
            }
            TTerm::BranchFalse {
                target,
                fallthrough,
            } => {
                let (cond, ty) = self.pop();
                let truthy = self.truth(cond, ty);
                let args = self.block_args();
                let tb = self.cl_blocks[target];
                let fb = self.cl_blocks[fallthrough];
                // if truthy → fallthrough else → target.
                self.b.ins().brif(truthy, fb, &args, tb, &args);
            }
            TTerm::BranchTrue {
                target,
                fallthrough,
            } => {
                let (cond, ty) = self.pop();
                let truthy = self.truth(cond, ty);
                let args = self.block_args();
                let tb = self.cl_blocks[target];
                let fb = self.cl_blocks[fallthrough];
                self.b.ins().brif(truthy, tb, &args, fb, &args);
            }
            TTerm::ForRange {
                cur_slot,
                stop_slot,
                step,
                var_slot,
                body,
                exit,
            } => {
                // if cur < stop { var = cur; cur += 1; goto body }
                // else { goto exit }. `cur < stop <= i64::MAX` makes the
                // unit-step increment overflow-free.
                let cur_var = self.vars[cur_slot as usize].expect("managed range cur");
                let stop_var = self.vars[stop_slot as usize].expect("managed range stop");
                let loop_var = self.vars[var_slot as usize].expect("managed loop var");
                let cur = self.b.use_var(cur_var);
                let stop = self.b.use_var(stop_var);
                let stepv = match step {
                    RangeStep::Const(_) => None,
                    RangeStep::Slot(s) => {
                        let var = self.vars[s as usize].expect("managed range step");
                        Some(self.b.use_var(var))
                    }
                };
                let cond = match (step, stepv) {
                    (RangeStep::Const(k), _) if k < 0 => {
                        self.b.ins().icmp(IntCC::SignedGreaterThan, cur, stop)
                    }
                    (_, None) => self.b.ins().icmp(IntCC::SignedLessThan, cur, stop),
                    // (Both flipped for a step down, which turns the order
                    // round.)
                    (_, Some(step)) => {
                        let down = self.b.ins().sshr_imm(step, 63);
                        let c = self.b.ins().bxor(cur, down);
                        let s = self.b.ins().bxor(stop, down);
                        self.b.ins().icmp(IntCC::SignedLessThan, c, s)
                    }
                };
                let body_pre = self.b.create_block();
                let eb = self.cl_blocks[exit];
                // (A comprehension's list lies on the stack all along.)
                let args = self.block_args();
                self.b.ins().brif(cond, body_pre, &[], eb, &args);
                self.b.switch_to_block(body_pre);
                self.def_local(loop_var, cur);
                let next = if step == RangeStep::Const(1) {
                    self.b.ins().iadd_imm(cur, 1)
                } else {
                    let by = match (step, stepv) {
                        (RangeStep::Const(k), _) => self.b.ins().iconst(types::I64, k),
                        (_, by) => by.expect("a step slot's value"),
                    };
                    let (next, past) = self.checked_add(cur, by);
                    self.b.ins().select(past, stop, next)
                };
                self.def_local(cur_var, next);
                let bb = self.cl_blocks[body];
                self.b.ins().jump(bb, &args);
            }
            // RFC 0071 WS4 — the list-loop step: the registered
            // `wpjit_list_next` helper re-checks the index against the
            // live length and re-validates the element lane. `0` →
            // element in `ret_bits` (store into the loop variable,
            // bump the index, enter the body); `1` → exhausted (take
            // the exit edge); anything else → deopt at the header pc,
            // where the interpreter resumes on the rebuilt iterator.
            TTerm::ForList {
                seq_slot,
                idx_slot,
                var_slot,
                elem,
                buf,
                pc,
                body,
                exit,
            } => {
                let step = [(seq_slot, var_slot, elem, buf)];
                self.emit_list_steps(&step, idx_slot, None, pc, body, exit);
            }
            TTerm::ForLists {
                seq_slot,
                n,
                var_slots,
                elems,
                bufs,
                count,
                pc,
                body,
                exit,
            } => {
                let steps: Vec<_> = (0..usize::from(n))
                    .map(|k| {
                        let list = AdapterKind::list_slot(seq_slot, k as u32);
                        (list, var_slots[k], elems[k], bufs[k])
                    })
                    .collect();
                self.emit_list_steps(&steps, seq_slot + 1, count, pc, body, exit);
            }
            // RFC 0071 WS4 — the opaque-iterator step: the registered
            // `wpjit_iter_next` helper advances the pinned iterator
            // through the interpreter core (it *runs Python*). `0` →
            // element in `ret_bits` (store into the loop variable,
            // enter the body); `1` → exhausted (the helper reaped the
            // pin; take the exit edge); `2` → deopt at the header
            // (nothing consumed); `3` → the consumed element is
            // outside the compiled lane: deopt at the fused store's pc
            // with the raw element (pinned, `ret_bits`) spilled on
            // top, so the interpreter's `STORE_FAST` consumes it
            // exactly once; `4` → raise at the header pc.
            TTerm::ForIter {
                iter_slot,
                var_slot,
                elem,
                pc,
                store_pc,
                body,
                exit,
            } => {
                let trusted = MemFlags::trusted();
                let iter_var = self.vars[iter_slot as usize].expect("managed iter slot");
                let loop_var = self.vars[var_slot as usize].expect("managed loop var");
                let iter = self.b.use_var(iter_var);
                // RFC 0073 WS1 — see `ForList`: a comprehension loop's
                // boundary stack rides through the header.
                let snapshot = self.vstack.clone();
                let args = self.block_args();
                let sig = self.list_helper_sig();
                let helper = self
                    .b
                    .ins()
                    .iconst(self.ptr_ty, runtime::iter_next_helper_addr() as i64);
                // RFC 0073 WS2 — an exact-`str` element lane (dict-keys
                // loops) needs its own discriminant: `tag` collapses
                // `Str` into `ObjPin`, whose packing only admits
                // instances.
                let elem_disc = if elem == JitType::Str {
                    runtime::ITER_ELEM_STR
                } else {
                    Self::tag(elem)
                };
                let tag = self.b.ins().iconst(types::I64, elem_disc);
                let call = self.call_out(sig, helper, &[self.frame_ptr, iter, tag]);
                let status = self.b.inst_results(call)[0];
                let got_b = self.b.create_block();
                let rest_b = self.b.create_block();
                let is_got = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
                self.b.ins().brif(is_got, got_b, &[], rest_b, &[]);
                self.b.switch_to_block(got_b);
                let res =
                    self.b
                        .ins()
                        .load(Self::cl_ty(elem), trusted, self.frame_ptr, OFF_RET_BITS);
                self.def_local(loop_var, res);
                let bb = self.cl_blocks[body];
                self.b.ins().jump(bb, &args);
                self.b.switch_to_block(rest_b);
                let more_b = self.b.create_block();
                let eb = self.cl_blocks[exit];
                let is_done = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
                self.b.ins().brif(is_done, eb, &args, more_b, &[]);
                self.b.switch_to_block(more_b);
                let lane_b = self.b.create_block();
                let hdr_b = self.b.create_block();
                let is_lane = self.b.ins().icmp_imm(IntCC::Equal, status, 3);
                self.b.ins().brif(is_lane, lane_b, &[], hdr_b, &[]);
                self.b.switch_to_block(lane_b);
                let elem_pin = self
                    .b
                    .ins()
                    .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
                let mut lane_spill = snapshot.clone();
                lane_spill.push((elem_pin, JitType::Obj));
                self.emit_exit(store_pc, &lane_spill, JitStatus::Deopt);
                self.b.switch_to_block(hdr_b);
                let raise_b = self.b.create_block();
                let deopt_b = self.b.create_block();
                let is_raise = self.b.ins().icmp_imm(IntCC::Equal, status, 4);
                self.b.ins().brif(is_raise, raise_b, &[], deopt_b, &[]);
                self.b.switch_to_block(raise_b);
                self.emit_exit(pc, &snapshot, JitStatus::Raised);
                self.b.switch_to_block(deopt_b);
                self.emit_exit(pc, &snapshot, JitStatus::Deopt);
            }
            // RFC 0074 WS3 — the tuple-target step: the registered
            // `wpjit_iter_next_pair` helper advances the pinned
            // iterator through the interpreter core (it *runs
            // Python*) and unpacks the yielded 2-sequence. `0` →
            // elements in `ret_bits` / `call_args[0]` (store into
            // both loop variables, enter the body); `1` → exhausted;
            // `2` → deopt at the header (nothing consumed); `3` → the
            // consumed element is not a 2-sequence in the compiled
            // lanes: deopt at the erased `UNPACK_SEQUENCE`'s pc with
            // the raw element (pinned, `ret_bits`) spilled on top;
            // `4` → raise at the header pc.
            TTerm::ForIterPair {
                iter_slot,
                var1_slot,
                var2_slot,
                elem1,
                elem2,
                pc,
                store_pc,
                body,
                exit,
            } => {
                let trusted = MemFlags::trusted();
                let iter_var = self.vars[iter_slot as usize].expect("managed iter slot");
                let var1 = self.vars[var1_slot as usize].expect("managed loop var");
                let var2 = self.vars[var2_slot as usize].expect("managed loop var");
                let iter = self.b.use_var(iter_var);
                let snapshot = self.vstack.clone();
                let args = self.block_args();
                let sig = self.quad_helper_sig();
                let helper = self
                    .b
                    .ins()
                    .iconst(self.ptr_ty, runtime::iter_next_pair_helper_addr() as i64);
                let disc = |e: JitType| {
                    if e == JitType::Str {
                        runtime::ITER_ELEM_STR
                    } else {
                        Self::tag(e)
                    }
                };
                let tag1 = self.b.ins().iconst(types::I64, disc(elem1));
                let tag2 = self.b.ins().iconst(types::I64, disc(elem2));
                let call = self.call_out(sig, helper, &[self.frame_ptr, iter, tag1, tag2]);
                let status = self.b.inst_results(call)[0];
                let got_b = self.b.create_block();
                let rest_b = self.b.create_block();
                let is_got = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
                self.b.ins().brif(is_got, got_b, &[], rest_b, &[]);
                self.b.switch_to_block(got_b);
                let e1 =
                    self.b
                        .ins()
                        .load(Self::cl_ty(elem1), trusted, self.frame_ptr, OFF_RET_BITS);
                self.def_local(var1, e1);
                let e2 = self
                    .b
                    .ins()
                    .load(Self::cl_ty(elem2), trusted, self.call_args_base, 0);
                self.def_local(var2, e2);
                let bb = self.cl_blocks[body];
                self.b.ins().jump(bb, &args);
                self.b.switch_to_block(rest_b);
                let more_b = self.b.create_block();
                let eb = self.cl_blocks[exit];
                let is_done = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
                self.b.ins().brif(is_done, eb, &args, more_b, &[]);
                self.b.switch_to_block(more_b);
                let lane_b = self.b.create_block();
                let hdr_b = self.b.create_block();
                let is_lane = self.b.ins().icmp_imm(IntCC::Equal, status, 3);
                self.b.ins().brif(is_lane, lane_b, &[], hdr_b, &[]);
                self.b.switch_to_block(lane_b);
                let elem_pin = self
                    .b
                    .ins()
                    .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
                let mut lane_spill = snapshot.clone();
                lane_spill.push((elem_pin, JitType::Obj));
                self.emit_exit(store_pc, &lane_spill, JitStatus::Deopt);
                self.b.switch_to_block(hdr_b);
                let raise_b = self.b.create_block();
                let deopt_b = self.b.create_block();
                let is_raise = self.b.ins().icmp_imm(IntCC::Equal, status, 4);
                self.b.ins().brif(is_raise, raise_b, &[], deopt_b, &[]);
                self.b.switch_to_block(raise_b);
                self.emit_exit(pc, &snapshot, JitStatus::Raised);
                self.b.switch_to_block(deopt_b);
                self.emit_exit(pc, &snapshot, JitStatus::Deopt);
            }
            // RFC 0070 WS2 — a yield is an unconditional deopt-shaped
            // exit parked *at* the `YIELD_VALUE` pc: the full stack
            // (yielded value on top) spills, and the embedder resumes
            // interpretation on the yield instruction itself, whose
            // ordinary execution performs the suspension.
            TTerm::Yield { pc } => {
                let snapshot = self.vstack.clone();
                self.emit_exit(pc, &snapshot, JitStatus::Yielded);
            }
            TTerm::Deopt { pc } => {
                let snapshot = self.vstack.clone();
                self.emit_exit(pc, &snapshot, JitStatus::Deopt);
            }
        }
    }

    fn emit_return(&mut self) {
        let trusted = MemFlags::trusted();
        let (val, ty) = self.pop();
        self.b
            .ins()
            .store(trusted, val, self.frame_ptr, OFF_RET_BITS);
        let tag = self.b.ins().iconst(types::I32, Self::tag(ty));
        self.b
            .ins()
            .store(trusted, tag, self.frame_ptr, OFF_RET_TAG);
        let status = self.b.ins().iconst(types::I64, JitStatus::Returned as i64);
        self.b.ins().return_(&[status]);
    }

    /// RFC 0069 WS1 — `return None`: nothing native to pop; the
    /// [`SlotTag::None`] tag alone tells the embedder to rebuild the
    /// `None` singleton.
    fn emit_return_none(&mut self) {
        let trusted = MemFlags::trusted();
        let zero = self.b.ins().iconst(types::I64, 0);
        self.b
            .ins()
            .store(trusted, zero, self.frame_ptr, OFF_RET_BITS);
        let tag = self.b.ins().iconst(types::I32, SlotTag::None as i64);
        self.b
            .ins()
            .store(trusted, tag, self.frame_ptr, OFF_RET_TAG);
        let status = self.b.ins().iconst(types::I64, JitStatus::Returned as i64);
        self.b.ins().return_(&[status]);
    }

    /// Reuse only an adjacent, identical numeric field read. No calls, stores,
    /// polling points, block boundaries, or erased NULL markers may intervene.
    fn repeated_scalar_read(&self, stmts: &[TStmt]) -> bool {
        let [TStmt {
            op: TOp::LoadLocal(first),
            ..
        }, TStmt {
            op: TOp::AttrGet { site: a, out: lane },
            ..
        }, TStmt {
            op: TOp::LoadLocal(second),
            ..
        }, TStmt {
            op: TOp::AttrGet {
                site: b,
                out: other,
            },
            ..
        }] = stmts
        else {
            return false;
        };
        if first != second
            || lane != other
            || !matches!(lane, JitType::Int | JitType::Float | JitType::Bool)
        {
            return false;
        }
        let (Some(a), Some(b)) = (
            self.tfunc.attr_sites.get(*a as usize),
            self.tfunc.attr_sites.get(*b as usize),
        ) else {
            return false;
        };
        a == b
            && a.slot == *first
            && a.path.is_empty()
            && a.lane == *lane
            && !a.store
            && !a.new_key
            && stmts.iter().enumerate().all(|(offset, stmt)| {
                stmts[0].pc.checked_add(offset as u32) == Some(stmt.pc)
                    && !self
                        .tfunc
                        .null_spans
                        .iter()
                        .any(|span| span.live_from == stmt.pc || span.live_to == stmt.pc)
            })
    }

    /// Lower one statement, and drop the validated receivers (see
    /// [`Self::recv_facts`]) it may have invalidated: anything but
    /// loads, constants, arithmetic that built no call, and the
    /// attribute reads, which carry them on themselves.
    fn emit_stmt(&mut self, stmt: TStmt) {
        let calls = self.b.calls_emitted();
        self.facts_kept = false;
        if !matches!(stmt.op, TOp::StoreLocal(_)) {
            self.made = None;
        }
        if !matches!(
            stmt.op,
            TOp::LoadLocal(_)
                | TOp::PushConstInt(_)
                | TOp::IntArith(_)
                | TOp::ListLen
                | TOp::ListRepeat
        ) {
            self.fresh_list = None;
        }
        self.emit_stmt_inner(stmt);
        let keeps = match stmt.op {
            // (A read's helper stores nothing and runs no code. A store
            // or a field update keeps them on its in-line path and says
            // so.)
            TOp::AttrGet { .. } => true,
            TOp::AttrSet { .. } | TOp::CallMethod { .. } => std::mem::take(&mut self.facts_kept),
            TOp::StoreLocal(slot) => {
                self.recv_facts.retain(|f| f.0 != slot);
                true
            }
            TOp::PushConstInt(_)
            | TOp::PushConstBool(_)
            | TOp::PushConstFloat(_)
            | TOp::PushConstChar(_)
            | TOp::CharIn { .. }
            | TOp::CharIs(_)
            | TOp::CharCase { .. }
            | TOp::ConstItem { .. }
            | TOp::LoadLocal(_)
            | TOp::IntArith(_)
            | TOp::FloatArith(_)
            | TOp::IntCmp(_)
            | TOp::FloatCmp(_)
            | TOp::IntNeg
            | TOp::FloatNeg
            | TOp::IntAbs
            | TOp::MinMax { .. }
            | TOp::FloatToInt(_)
            | TOp::AsInt => self.b.calls_emitted() == calls,
            _ => false,
        };
        if !keeps {
            self.recv_facts.clear();
        }
    }

    /// The loop variable `pin` was loaded from, when its loop refills that
    /// pin: its number.
    fn own_var(&self, pin: Value) -> Option<usize> {
        let slot = *self.local_of.get(&pin)?;
        self.own_vars.iter().position(|o| o.slot == slot)
    }

    /// `v`, about to be kept past the turn of the loop it may have come
    /// from: a pin the loop refills is copied to one that stays.
    fn keep_pin(&mut self, v: Value) -> Value {
        if !self.own_pins.contains(&v) {
            return v;
        }
        let none = self.b.ins().iconst(types::I64, -1);
        self.copy_pin(v, none)
    }

    /// Another pin for what the refilled pin `v` holds: `own` with that put
    /// in it, or a new one for `-1`.
    fn copy_pin(&mut self, v: Value, own: Value) -> Value {
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::pin_copy_helper_addr() as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, v, own]);
        self.b.inst_results(call)[0]
    }

    /// `slot = v`, for a local with a pin of its own (see [`own_kept`]) and
    /// the value of a variable that has one: the item goes into the
    /// local's pin. `false`, with nothing done, for any other store.
    fn store_kept(&mut self, slot: u32, v: Value) -> bool {
        let to = self.own_vars.iter().position(|o| o.slot == slot);
        let Some((to, pin)) = to.and_then(|k| Some((k, self.own_vars[k].kept?))) else {
            return false;
        };
        let Some(from) = self.own_var(v).filter(|&from| from != to) else {
            return false;
        };
        // (`a, last = last, t`: the item `last` had is still to be stored.)
        if self.vstack.iter().any(|(v, _)| self.own_pins.contains(v)) {
            return false;
        }
        let pin = self.b.ins().iconst(types::I64, i64::from(pin));
        let done = self.b.create_block();
        let new = self.b.append_block_param(done, types::I64);
        let inst = self.b.append_block_param(done, self.ptr_ty);
        let class = self.b.append_block_param(done, self.ptr_ty);
        let facts = self.b.append_block_param(done, types::I64);
        if let Some(l) = runtime::obj_layout() {
            let l = *l;
            let miss = self.b.create_block();
            let i = self.own_inst(&l, from, v, miss);
            let c = self.b.use_var(self.own_vars[from].class);
            let at = self.own_pin_at(&l, pin);
            let last = self
                .b
                .ins()
                .uload8(types::I32, MemFlags::trusted(), at, l.pin_obj);
            let want = i64::from(l.tag_instance);
            let bad = self.b.ins().icmp_imm(IntCC::NotEqual, last, want);
            self.miss_if(bad, miss);
            let last = self
                .b
                .ins()
                .load(self.ptr_ty, MemFlags::trusted(), at, l.pin_obj + 8);
            let f = self.own_refill(&l, at, to, (i, c), last, miss);
            self.b
                .ins()
                .jump(done, &[pin.into(), i.into(), c.into(), f.into()]);
            self.b.switch_to_block(miss);
        }
        let got = self.copy_pin(v, pin);
        let none = self.b.ins().iconst(self.ptr_ty, 0);
        self.b
            .ins()
            .jump(done, &[got.into(), none.into(), none.into(), none.into()]);
        self.b.switch_to_block(done);
        let var = self.vars[slot as usize].expect("managed local");
        self.def_local(var, new);
        self.b.def_var(self.own_vars[to].inst, inst);
        self.b.def_var(self.own_vars[to].class, class);
        self.b.def_var(self.own_vars[to].facts, facts);
        true
    }

    /// `slot = v`, for a local with a pin of its own (see [`own_made`]) and
    /// the result of the call just made: that moves into the local's pin.
    /// `false`, with nothing done, for any other store.
    fn store_made(&mut self, slot: u32, v: Value) -> bool {
        if self.made != Some(v) || runtime::pin_settle_helper_addr() == 0 {
            return false;
        }
        self.made = None;
        let own = self.own_vars.iter().position(|o| o.slot == slot);
        let Some((k, pin)) = own.and_then(|k| Some((k, self.own_vars[k].kept?))) else {
            return false;
        };
        // (`a, v = v, V()`: the object `v` had is still to be stored.)
        if self
            .vstack
            .iter()
            .any(|&(w, _)| w == v || self.own_pins.contains(&w))
        {
            return false;
        }
        let into = self.b.ins().iconst(types::I64, i64::from(pin));
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::pin_settle_helper_addr() as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, v, into]);
        let new = self.b.inst_results(call)[0];
        let var = self.vars[slot as usize].expect("managed local");
        self.def_local(var, new);
        let none = self.b.ins().iconst(self.ptr_ty, 0);
        self.b.def_var(self.own_vars[k].inst, none);
        self.b.def_var(self.own_vars[k].class, none);
        self.b.def_var(self.own_vars[k].facts, none);
        true
    }

    /// The payload pointer of the instance in `pin`, the `k`th own
    /// variable's: known since the step that brought it, or read from the
    /// pin (anything but an instance branches to `miss`).
    fn own_inst(&mut self, l: &runtime::ObjLayout, k: usize, pin: Value, miss: Block) -> Value {
        let var = self.own_vars[k].inst;
        let have = self.b.create_block();
        let look = self.b.create_block();
        self.b.set_cold_block(look);
        let known = self.b.use_var(var);
        self.b.ins().brif(known, have, &[], look, &[]);
        self.b.switch_to_block(look);
        let t = MemFlags::trusted();
        let ctx = self.b.ins().load(self.ptr_ty, t, self.frame_ptr, OFF_CTX);
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        self.miss_if(out, miss);
        let inst = self.pinned_instance(l, ctx, pin, miss);
        let cls = self.b.ins().load(self.ptr_ty, t, inst, l.inst_class);
        self.b.def_var(var, inst);
        self.b.def_var(self.own_vars[k].class, cls);
        self.b.ins().jump(have, &[]);
        self.b.switch_to_block(have);
        self.b.use_var(var)
    }

    /// The payload pointer of the instance a pin operand names (`None`, or
    /// anything but an instance, branches to `miss`).
    fn instance_of(&mut self, l: &runtime::ObjLayout, pin: Value, miss: Block) -> Value {
        if let Some(k) = self.own_var(pin) {
            return self.own_inst(l, k, pin, miss);
        }
        let t = MemFlags::trusted();
        let ctx = self.b.ins().load(self.ptr_ty, t, self.frame_ptr, OFF_CTX);
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        self.miss_if(out, miss);
        self.pinned_instance(l, ctx, pin, miss)
    }

    /// Run `check` (which branches elsewhere when it fails) unless the
    /// `k`th own variable's class is known to have passed `guard`.
    fn own_fact(&mut self, k: usize, guard: ReceiverGuard, check: impl FnOnce(&mut Self)) {
        let own = &mut self.own_vars[k];
        let at = own.guards.iter().position(|g| *g == guard);
        let bit = at.unwrap_or_else(|| {
            own.guards.push(guard);
            own.guards.len() - 1
        });
        let facts = own.facts;
        if bit >= 62 {
            check(self);
            return;
        }
        let ask = self.b.create_block();
        let done = self.b.create_block();
        self.b.set_cold_block(ask);
        let known = self.b.use_var(facts);
        let has = self.b.ins().band_imm(known, 1 << bit);
        self.b.ins().brif(has, done, &[], ask, &[]);
        self.b.switch_to_block(ask);
        check(self);
        let known = self.b.use_var(facts);
        let bit = self.b.ins().iconst(types::I64, 1 << bit);
        let more = self.b.ins().bor(known, bit);
        self.b.def_var(facts, more);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// The validated receiver in local `slot`, if any.
    fn recv_fact(&self, slot: Option<u32>) -> Option<(Value, Value)> {
        let slot = slot?;
        self.recv_facts
            .iter()
            .find(|f| f.0 == slot)
            .map(|f| (f.1, f.2))
    }

    /// Two block arguments for a receiver's facts: `fact`'s, or nulls.
    fn fact_args(&mut self, fact: Option<(Value, Value)>) -> [BlockArg; 2] {
        match fact {
            Some((inst, block)) => [BlockArg::from(inst), BlockArg::from(block)],
            None => {
                let null = self.b.ins().iconst(self.ptr_ty, 0);
                [BlockArg::from(null), BlockArg::from(null)]
            }
        }
    }

    /// After the join `done` of a read's hit and miss paths, whose last
    /// two parameters carry local `slot`'s facts: record them.
    fn take_fact_params(&mut self, slot: u32, done: Block) {
        let params = self.b.block_params(done);
        let (inst, block) = (params[params.len() - 2], params[params.len() - 1]);
        self.recv_facts.retain(|f| f.0 != slot);
        self.recv_facts.push((slot, inst, block));
    }

    /// Parameters on `join` for every validated receiver's facts, after
    /// the ones it has: an edge into it passes [`Self::fact_keep_args`]
    /// (nothing on that path could invalidate them) or
    /// [`Self::fact_null_args`], and [`Self::fact_rebind`] reads them back.
    /// Returns the first one's position.
    fn fact_params(&mut self, join: Block) -> usize {
        let first = self.b.block_params(join).len();
        for _ in 0..self.recv_facts.len() * 2 {
            self.b.append_block_param(join, self.ptr_ty);
        }
        first
    }

    fn fact_keep_args(&self) -> Vec<BlockArg> {
        self.recv_facts
            .iter()
            .flat_map(|f| [BlockArg::from(f.1), BlockArg::from(f.2)])
            .collect()
    }

    fn fact_null_args(&mut self) -> Vec<BlockArg> {
        let null = self.b.ins().iconst(self.ptr_ty, 0);
        vec![BlockArg::from(null); self.recv_facts.len() * 2]
    }

    fn fact_rebind(&mut self, join: Block, first: usize) {
        let params = self.b.block_params(join).to_vec();
        for (k, f) in self.recv_facts.iter_mut().enumerate() {
            f.1 = params[first + 2 * k];
            f.2 = params[first + 2 * k + 1];
        }
        self.facts_kept = true;
    }

    fn emit_stmt_inner(&mut self, stmt: TStmt) {
        match stmt.op {
            TOp::PushConstInt(v) => {
                let val = self.b.ins().iconst(types::I64, v);
                self.vstack.push((val, JitType::Int));
            }
            TOp::PushConstBool(v) => {
                let val = self.b.ins().iconst(types::I64, i64::from(v));
                self.vstack.push((val, JitType::Bool));
            }
            TOp::PushConstChar(c) => {
                let val = self.b.ins().iconst(types::I64, i64::from(c));
                self.vstack.push((val, JitType::Char));
            }
            TOp::CharIn { set, negate } => {
                let (c, _) = self.pop();
                let mut v = self.char_in(c, set);
                if negate {
                    v = self.b.ins().bxor_imm(v, 1);
                }
                self.vstack.push((v, JitType::Bool));
            }
            TOp::CharIs(test) => self.emit_char_is(test),
            TOp::CharToStr { depth } => self.emit_char_to_str(depth),
            TOp::CharCase { upper } => {
                let snapshot = self.vstack.clone();
                let (c, _) = self.pop();
                // An ASCII letter of the other case differs in one bit.
                let first = if upper {
                    i64::from(b'a')
                } else {
                    i64::from(b'A')
                };
                let at = self.b.ins().iadd_imm(c, -first);
                let letter = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, at, 26);
                let letter = self.b.ins().uextend(types::I64, letter);
                let bit = self.b.ins().ishl_imm(letter, 5);
                let v = self.b.ins().bxor(c, bit);
                let miss = self.b.create_block();
                let wide = self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, c, 127);
                self.miss_if(wide, miss);
                let sig = self.list_helper_sig();
                let helper = runtime::char_is_helper_addr();
                let method = if upper {
                    StrMethod::Upper
                } else {
                    StrMethod::Lower
                };
                let method = self.b.ins().iconst(types::I64, method as i64);
                let v = self.miss_asks(miss, v, (sig, helper), &[c, method], stmt.pc, &snapshot);
                self.vstack.push((v, JitType::Char));
            }
            TOp::ConstItem { table, out } => {
                let (at, _) = self.pop();
                let items = self.tfunc.tables[table as usize].as_ptr();
                let base = self.b.ins().iconst(self.ptr_ty, items as i64);
                let off = self.b.ins().ishl_imm(at, 3);
                let addr = self.b.ins().iadd(base, off);
                let ty = Self::cl_ty(out);
                let v = self.b.ins().load(ty, MemFlags::trusted(), addr, 0);
                self.vstack.push((v, out));
            }
            TOp::PushConstFloat(bits) => {
                let val = self.b.ins().f64const(f64::from_bits(bits));
                self.vstack.push((val, JitType::Float));
            }
            TOp::LoadLocal(slot) => {
                let ty = self.tfunc.local_types[slot as usize].unwrap_or(JitType::Int);
                let var = self.vars[slot as usize].expect("managed local");
                let v = self.b.use_var(var);
                self.local_of.insert(v, slot);
                if self.own_vars.iter().any(|o| o.slot == slot) {
                    self.own_pins.insert(v);
                }
                self.vstack.push((v, ty));
            }
            TOp::StoreLocal(slot) => {
                let (v, _) = self.pop();
                if self.store_kept(slot, v) || self.store_made(slot, v) {
                    return;
                }
                let v = self.keep_pin(v);
                let var = self.vars[slot as usize].expect("managed local");
                self.def_local(var, v);
            }
            TOp::IntArith(kind) => self.emit_int_arith(kind, stmt.pc),
            TOp::FloatArith(kind) => self.emit_float_arith(kind, stmt.pc),
            TOp::IntTrueDiv => self.emit_int_truediv(stmt.pc),
            TOp::IntCmp(kind) => self.emit_int_cmp(kind),
            TOp::FloatCmp(kind) => self.emit_float_cmp(kind),
            TOp::IntNeg => self.emit_int_neg(stmt.pc),
            TOp::FloatNeg => {
                let (a, _) = self.pop();
                let r = self.b.ins().fneg(a);
                self.vstack.push((r, JitType::Float));
            }
            TOp::IntInvert => {
                let (a, _) = self.pop();
                let r = self.b.ins().bnot(a);
                self.vstack.push((r, JitType::Int));
            }
            TOp::IntNot => {
                let (a, _) = self.pop();
                let z = self.b.ins().iconst(types::I64, 0);
                let cmp = self.b.ins().icmp(IntCC::Equal, a, z);
                let r = self.b.ins().uextend(types::I64, cmp);
                self.vstack.push((r, JitType::Bool));
            }
            TOp::FloatNot => {
                let (a, _) = self.pop();
                let z = self.b.ins().f64const(0.0);
                let cmp = self.b.ins().fcmp(FloatCC::Equal, a, z);
                let r = self.b.ins().uextend(types::I64, cmp);
                self.vstack.push((r, JitType::Bool));
            }
            TOp::Pop => {
                self.pop();
            }
            TOp::ReleaseFresh => {
                // (The helper runs no code and never fails: no writeback,
                // no status.)
                let (pin, _) = self.pop();
                let sig = self.list_helper_sig();
                let helper = self
                    .b
                    .ins()
                    .iconst(self.ptr_ty, runtime::release_fresh_helper_addr() as i64);
                let zero = self.b.ins().iconst(types::I64, 0);
                self.call_out(sig, helper, &[self.frame_ptr, pin, zero]);
            }
            TOp::Dup { depth } => {
                let len = self.vstack.len();
                let entry = self.vstack[len - depth as usize];
                self.vstack.push(entry);
            }
            TOp::Swap2 => {
                let len = self.vstack.len();
                self.vstack.swap(len - 1, len - 2);
            }
            TOp::SwapN { depth } => {
                let len = self.vstack.len();
                self.vstack.swap(len - 1, len - depth as usize);
            }
            TOp::IntToFloatTos { guarded } => {
                let depth = self.vstack.len() - 1;
                self.emit_int_to_float(depth, guarded, stmt.pc);
            }
            TOp::IntToFloatSecond { guarded } => {
                let depth = self.vstack.len() - 2;
                self.emit_int_to_float(depth, guarded, stmt.pc);
            }
            TOp::CallPy {
                token,
                argc,
                ret,
                is_self,
            } => {
                let call = SiteCall {
                    token,
                    argc,
                    kwc: 0,
                    perm: 0,
                    gaps: 0,
                };
                if is_self && self.self_func.is_some() {
                    self.emit_call_self(token, argc, ret, stmt.pc);
                    return;
                }
                if let Some((body, params)) = self.inline_callee_for(call, ret, stmt.pc) {
                    self.emit_call_py_inline(&body, &params, call, ret, stmt.pc);
                    return;
                }
                self.called_leaf |= self.tfunc.leaf_calls.binary_search(&stmt.pc).is_ok();
                if let Some((ix, from)) = self.leaf_for(token, argc, 0, 0) {
                    self.emit_call_leaf(ix, &from, call, ret, stmt.pc);
                } else {
                    self.emit_call_py(token, argc, 0, 0, 0, ret, stmt.pc);
                }
            }
            TOp::CallPyKw {
                token,
                argc,
                kwc,
                perm,
                gaps,
                ret,
            } => {
                let call = SiteCall {
                    token,
                    argc,
                    kwc,
                    perm,
                    gaps,
                };
                if let Some((body, params)) = self.inline_callee_for(call, ret, stmt.pc) {
                    self.emit_call_py_inline(&body, &params, call, ret, stmt.pc);
                } else if let Some((ix, from)) = self.leaf_for(token, argc, kwc, perm) {
                    self.emit_call_leaf(ix, &from, call, ret, stmt.pc);
                } else {
                    self.emit_call_py(token, argc, kwc, perm, gaps, ret, stmt.pc);
                }
            }
            TOp::ListGet { elem } => self.emit_list_get(elem, stmt.pc),
            TOp::ListSet => self.emit_list_set(stmt.pc),
            TOp::CellGet { idx, lane } => self.emit_cell_get(idx, lane, stmt.pc),
            TOp::CellSet { idx, lane } => self.emit_cell_set(idx, lane, stmt.pc),
            TOp::ListLen => self.emit_list_len(stmt.pc),
            TOp::ListAppend => self.emit_list_append(stmt.pc),
            TOp::ListAppendKeep => self.emit_list_append_keep(stmt.pc),
            TOp::AttrGet { site, out } => self.emit_attr_get(site, out, stmt.pc),
            TOp::AttrSet { site } => self.emit_attr_set(site, stmt.pc),
            // RFC 0070 WS1 — nullable object lanes: `None` is the
            // machine value `-1` (never a valid pin-table index).
            TOp::IsNone { negate } => {
                let (v, _) = self.pop();
                let cc = if negate {
                    IntCC::NotEqual
                } else {
                    IntCC::Equal
                };
                let cmp = self.b.ins().icmp_imm(cc, v, -1);
                let r = self.b.ins().uextend(types::I64, cmp);
                self.vstack.push((r, JitType::Bool));
            }
            TOp::PushNone => {
                let v = self.b.ins().iconst(types::I64, -1);
                self.vstack.push((v, JitType::Obj));
            }
            TOp::GuardNotNone => {
                let snapshot = self.vstack.clone();
                let &(v, _) = self.vstack.last().expect("guard on empty stack");
                let is_none = self.b.ins().icmp_imm(IntCC::Equal, v, -1);
                let cont = self.guard(is_none, stmt.pc, &snapshot);
                self.b.switch_to_block(cont);
            }
            TOp::MathIntrinsic(func) => self.emit_math_intrinsic(func, stmt.pc),
            TOp::IntAbs => {
                let snapshot = self.vstack.clone();
                let (x, _) = self.pop();
                let least = self.b.ins().icmp_imm(IntCC::Equal, x, i64::MIN);
                let cont = self.guard(least, stmt.pc, &snapshot);
                self.b.switch_to_block(cont);
                let minus = self.b.ins().ineg(x);
                let below = self.b.ins().icmp_imm(IntCC::SignedLessThan, x, 0);
                let r = self.b.ins().select(below, minus, x);
                self.vstack.push((r, JitType::Int));
            }
            TOp::BufGet { kind, .. } => self.emit_buf_get(kind, stmt.pc),
            TOp::BufSet { kind, .. } => self.emit_buf_set(kind, stmt.pc),
            TOp::BufLen { kind, .. } => self.emit_buf_len(kind, stmt.pc),
            TOp::GuardBuf { kind, depth } => self.emit_guard_buf(kind, depth, stmt.pc),
            TOp::GuardNonZero => {
                let snapshot = self.vstack.clone();
                let &(v, _) = self.vstack.last().expect("a value to guard");
                let zero = self.b.ins().icmp_imm(IntCC::Equal, v, 0);
                let cont = self.guard(zero, stmt.pc, &snapshot);
                self.b.switch_to_block(cont);
            }
            TOp::IntDivMod => {
                let snapshot = self.vstack.clone();
                let (b, _) = self.pop();
                let (a, _) = self.pop();
                let should = self.div_guard_cond(a, b);
                let cont = self.guard(should, stmt.pc, &snapshot);
                self.b.switch_to_block(cont);
                let q = self.b.ins().sdiv(a, b);
                let back = self.b.ins().imul(q, b);
                let r = self.b.ins().isub(a, back);
                let needs = self.floor_needs_adjust(r, b);
                let above = self.b.ins().iadd(r, b);
                let r = self.b.ins().select(needs, above, r);
                let below = self.b.ins().iadd_imm(q, -1);
                let q = self.b.ins().select(needs, below, q);
                self.vstack.push((r, JitType::Int));
                self.vstack.push((q, JitType::Int));
            }
            TOp::MinMax { max, n, float } => self.emit_min_max(max, n, float),
            TOp::FloatToInt(round) => self.emit_float_to_int(round, stmt.pc),
            TOp::AsInt => {
                let (x, _) = self.pop();
                self.vstack.push((x, JitType::Int));
            }
            TOp::StrOrd => self.emit_pin_len(runtime::str_ord_helper_addr(), stmt.pc),
            TOp::StrOrdAt => {
                let snapshot = self.vstack.clone();
                let (idx, _) = self.pop();
                let (pin, _) = self.pop();
                let sig = self.list_helper_sig();
                let helper = self
                    .b
                    .ins()
                    .iconst(self.ptr_ty, runtime::str_ord_at_helper_addr() as i64);
                let call = self.call_pure(sig, helper, &[self.frame_ptr, pin, idx]);
                let code = self.b.inst_results(call)[0];
                let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, code, 0);
                let cont = self.guard(bad, stmt.pc, &snapshot);
                self.b.switch_to_block(cont);
                self.vstack.push((code, JitType::Int));
            }
            TOp::StrChr => {
                self.emit_pin_len(runtime::str_chr_helper_addr(), stmt.pc);
                let (pin, _) = self.pop();
                self.vstack.push((pin, JitType::Str));
            }
            TOp::CallMethod { token, argc, ret } => {
                if let Some(body) = self.inline_body_for(token, argc, ret, stmt.pc) {
                    self.emit_call_method_inline(&body, token, argc, ret, stmt.pc);
                    return;
                }
                self.called_leaf |= self.tfunc.leaf_calls.binary_search(&stmt.pc).is_ok();
                if let Some(ix) = self.method_leaf_for(token, argc, ret) {
                    self.emit_call_method_leaf(ix, token, argc, ret, stmt.pc);
                } else {
                    self.facts_through_update = true;
                    self.emit_call_method(token, argc, ret, stmt.pc);
                    self.facts_through_update = false;
                }
            }
            TOp::GuardMethod { token } => {
                let snapshot = self.vstack.clone();
                let &(pin, _) = self.vstack.last().expect("guard on empty stack");
                let sig = self.list_helper_sig();
                let helper = self
                    .b
                    .ins()
                    .iconst(self.ptr_ty, runtime::guard_method_helper_addr() as i64);
                let tokenv = self.b.ins().iconst(types::I64, i64::from(token));
                let call = self.call_out(sig, helper, &[self.frame_ptr, pin, tokenv]);
                let status = self.b.inst_results(call)[0];
                let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
                let cont = self.guard(bad, stmt.pc, &snapshot);
                self.b.switch_to_block(cont);
            }
            TOp::ObjGetItem { token, int_result } => {
                let ret = MethodRet::Scalar(if int_result {
                    JitType::Int
                } else {
                    JitType::Obj
                });
                self.emit_method_helper_call(
                    runtime::obj_getitem_helper_addr(),
                    token,
                    1,
                    ret,
                    stmt.pc,
                    false,
                );
            }
            TOp::CallStrMethod { site, argc, ret } => {
                self.emit_call_str_method(site, argc, ret, stmt.pc);
            }
            TOp::StrEq { negate } => self.emit_str_eq(negate, stmt.pc),
            TOp::IsObj { negate } => self.emit_is_obj(negate, stmt.pc),
            TOp::StrLen => self.emit_pin_len(runtime::str_len_helper_addr(), stmt.pc),
            TOp::DictGet { key, val } => self.emit_dict_get(key, val, stmt.pc),
            TOp::DictSet { key, val } => self.emit_dict_set(key, val, stmt.pc),
            TOp::DictDel { key } => self.emit_dict_del(key, stmt.pc),
            TOp::DictContains { negate, key } => self.emit_dict_contains(negate, key, stmt.pc),
            TOp::DictLen => self.emit_pin_len(runtime::dict_len_helper_addr(), stmt.pc),
            TOp::TupleLen => self.emit_pin_len(runtime::tuple_len_helper_addr(), stmt.pc),
            TOp::UnboxInt { depth } => self.emit_unbox_int(depth, stmt.pc),
            TOp::UnboxFloat { depth, promote } => self.emit_unbox_float(depth, promote, stmt.pc),
            TOp::IterCapture {
                iter_slot,
                materialize,
            } => {
                if materialize {
                    self.emit_iter_new(iter_slot, stmt.pc);
                } else {
                    self.emit_iter_capture(iter_slot, stmt.pc);
                }
            }
            TOp::DictIterNew { iter_slot } => self.emit_dict_iter_new(iter_slot, stmt.pc),
            TOp::BuildList {
                n,
                elem,
                none_fill,
                mixed,
                konst,
            } => {
                self.emit_build_list(n, elem, none_fill, mixed, konst, stmt.pc);
            }
            TOp::BuildTuple { n } => {
                let made = self.emit_build_tuple(n, false, stmt.pc);
                self.vstack.push((made, JitType::Obj));
            }
            TOp::RoomFor(turns) => {
                let slot = |s: u32| self.vars[s as usize].expect("a loop's slot");
                self.room = Some(match turns {
                    Turns::Range { cur, stop } => {
                        let (cur, stop) = (slot(cur), slot(stop));
                        let (cur, stop) = (self.b.use_var(cur), self.b.use_var(stop));
                        let left = self.b.ins().isub(stop, cur);
                        let none = self.b.ins().icmp(IntCC::SignedLessThanOrEqual, stop, cur);
                        let least = self.b.ins().iconst(types::I64, 2);
                        let room = self.b.ins().iadd_imm(left, 2);
                        self.b.ins().select(none, least, room)
                    }
                    Turns::List(list) => {
                        let pin = slot(list);
                        let pin = self.b.use_var(pin);
                        self.b.ins().bxor_imm(pin, -1)
                    }
                });
            }
            TOp::AppendTuple { n, keep } => {
                self.emit_build_tuple(n, true, stmt.pc);
                if !keep {
                    self.pop();
                }
            }
            TOp::BuildMap { n } => self.emit_build_map(n, stmt.pc),
            TOp::PushConstStr { idx } => {
                self.emit_const_pin(idx, stmt.pc, runtime::const_str_helper_addr(), JitType::Str)
            }
            TOp::PushConstTuple { idx } => self.emit_const_pin(
                idx,
                stmt.pc,
                runtime::const_tuple_helper_addr(),
                JitType::Obj,
            ),
            TOp::StrConcat => self.emit_str_concat(stmt.pc),
            TOp::StrGetItem => self.emit_str_get(stmt.pc),
            TOp::BuildString { n } => self.emit_build_string(n, stmt.pc),
            TOp::ListRepeat => self.emit_list_repeat(stmt.pc),
            TOp::ListFromRange { pops, deopt_pc } => {
                self.emit_list_from_range(pops, deopt_pc, stmt.pc);
            }
            TOp::ListSlice {
                start,
                stop,
                origin,
            } => self.emit_list_slice(start, stop, origin, stmt.pc),
            TOp::PushGlobalObj { token, lane } => self.emit_push_global_obj(token, lane, stmt.pc),
            TOp::CallDyn {
                argc,
                kwc,
                names,
                int_result,
            } => self.emit_call_dyn(argc, kwc, names, int_result, stmt.pc),
            TOp::DynAttrGet { name } => self.emit_dyn_attr_get(name, stmt.pc),
            TOp::DynAttrSet { name } => self.emit_dyn_attr_set(name, stmt.pc),
            TOp::Truth => self.emit_truth(stmt.pc),
            TOp::ContainsDyn { negate } => self.emit_contains_dyn(negate, stmt.pc),
            TOp::DynBinary { arg } => {
                self.emit_dyn_op(runtime::dyn_binop_helper_addr(), arg, JitType::Obj, stmt.pc);
            }
            TOp::DynGetItem => {
                self.emit_dyn_op(runtime::dyn_getitem_helper_addr(), 0, JitType::Obj, stmt.pc);
            }
            TOp::DynSetItem => self.emit_dyn_setitem(stmt.pc),
            TOp::DynUnary { arg } => self.emit_dyn_unary(arg, stmt.pc),
            TOp::DynCompare { arg } => {
                let lane = if arg & weavepy_compiler::COMPARE_OP_TO_BOOL_FLAG != 0 {
                    JitType::Bool
                } else {
                    JitType::Obj
                };
                self.emit_dyn_op(runtime::dyn_compare_helper_addr(), arg, lane, stmt.pc);
            }
            TOp::BuildSet { n } => self.emit_build_set(n, stmt.pc),
            TOp::StrMod => self.emit_str_mod(stmt.pc),
            TOp::StrSlice {
                start,
                stop,
                origin,
            } => self.emit_str_slice(start, stop, origin, stmt.pc),
        }
    }

    /// RFC 0074 WS1 — an identity-guarded obj-global pin via the
    /// memoizing `wpjit_global_obj` helper. `-1` is a *value* — the
    /// object lane's nullable `None` encoding, answered when the
    /// snapshot itself is `None` (so a downstream `IsNone` fence sees
    /// it; RFC 0076 WS5). `-2` deopts (cap pressure; a lane surprise
    /// is impossible while the identity guard holds) and the
    /// interpreter re-executes the `LOAD_GLOBAL`.
    fn emit_push_global_obj(&mut self, token: u32, lane: JitType, pc: u32) {
        let snapshot = self.vstack.clone();
        let code = runtime::global_obj_list_code(token, lane);
        // A load after the first in this run reads the pin it got.
        let known = self.global_obj_vars.get(&code).copied();
        let join = known.map(|var| {
            let cached = self.b.use_var(var);
            let miss = self.b.ins().icmp_imm(IntCC::Equal, cached, i64::MIN);
            let ask = self.b.create_block();
            let join = self.b.create_block();
            self.b.append_block_param(join, types::I64);
            self.b
                .ins()
                .brif(miss, ask, &[], join, &[BlockArg::from(cached)]);
            self.b.switch_to_block(ask);
            (var, join)
        });
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::global_obj_helper_addr() as i64);
        let tokenv = self.b.ins().iconst(types::I64, code);
        let call = self.call_out(sig, helper, &[self.frame_ptr, tokenv]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, -1);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let res = match join {
            Some((var, join)) => {
                self.b.def_var(var, res);
                self.b.ins().jump(join, &[BlockArg::from(res)]);
                self.b.switch_to_block(join);
                self.b.block_params(join)[0]
            }
            None => res,
        };
        self.global_of.insert(res, token);
        self.vstack.push((res, lane));
    }

    /// RFC 0074 WS3 — the *generic* iterator capture (the
    /// materializing arm of `IterCapture`): `wpjit_iter_new` builds
    /// `iter(x)` through the interpreter core and answers the fresh
    /// iterator's pin, which lands in the iter slot. A negative
    /// status deopts with the iterable spilled and the interpreter
    /// executes the `GET_ITER` — and the loop — generically.
    fn emit_iter_new(&mut self, iter_slot: u32, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::iter_new_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let iter_var = self.vars[iter_slot as usize].expect("managed iter slot");
        self.def_local(iter_var, res);
    }

    /// RFC 0074 WS2 — the opaque-call lane via `wpjit_call_dyn`:
    /// marshal the `argc + kwc` tag-typed values, pop the callee pin,
    /// and dispatch on the returned [`crate::runtime::CallStatus`] —
    /// `Ok` pushes the pinned object-lane result and native execution
    /// continues; `Raised` exits at the call pc; `Boxed` deopts at
    /// `pc + 1` with the parked result (never re-executed); `Reject`
    /// (defensive pin miss) deopts at the call pc with the callee and
    /// arguments spilled, so the interpreter re-executes the call.
    fn emit_call_dyn(&mut self, argc: u8, kwc: u8, names: u32, int_result: bool, pc: u32) {
        let trusted = MemFlags::trusted();
        let n = argc as usize + kwc as usize;
        // Snapshot *including* callee + args for the Reject exit.
        let snapshot_full = self.vstack.clone();
        let base = self.vstack.len() - n;
        for (j, &(v, ty)) in self.vstack[base..].iter().enumerate() {
            let voff = (j as i32) * 8;
            let toff = (j as i32) * 4;
            self.b.ins().store(trusted, v, self.call_args_base, voff);
            let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
            self.b.ins().store(trusted, tagv, self.call_tags_base, toff);
        }
        self.vstack.truncate(base);
        let (callee, _) = self.pop();
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);
        self.store_call_site_pc(pc);

        let sig = self.call_dyn_helper_sig();
        let address = if int_result {
            runtime::call_dyn_int_helper_addr()
        } else {
            runtime::call_dyn_helper_addr()
        };
        let helper = self.b.ins().iconst(self.ptr_ty, address as i64);
        let argcv = self.b.ins().iconst(types::I32, i64::from(argc));
        let kwcv = self.b.ins().iconst(types::I32, i64::from(kwc));
        let namesv = self.b.ins().iconst(types::I32, i64::from(names));
        let call = self.call_out(sig, helper, &[self.frame_ptr, callee, argcv, kwcv, namesv]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((
            res,
            if int_result {
                JitType::Int
            } else {
                JitType::Obj
            },
        ));
    }

    /// The imported signature of the `wpjit_call_dyn` helper (RFC
    /// 0074 WS2, lazy).
    fn call_dyn_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.call_dyn_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I64)); // callee pin
        sig.params.push(AbiParam::new(types::I32)); // argc
        sig.params.push(AbiParam::new(types::I32)); // kwc
        sig.params.push(AbiParam::new(types::I32)); // names const idx
        sig.returns.push(AbiParam::new(types::I64)); // CallStatus
        let r = self.b.import_signature(sig);
        self.call_dyn_sig = Some(r);
        r
    }

    /// RFC 0076 WS8 — truthiness on a pinned/object-lane value via
    /// `wpjit_truth`: pop the pin, compute the interpreter's exact
    /// `bool(x)` (pure for `None`/scalars/container emptiness; the
    /// `__bool__`/`__len__` protocol for instances — arbitrary
    /// Python), push the `Bool`. Status protocol as
    /// [`Self::emit_dyn_attr_get`].
    fn emit_truth(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (pin, _) = self.pop();
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);

        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::truth_helper_addr() as i64);
        let zero = self.b.ins().iconst(types::I64, 0);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, zero]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, JitType::Bool));
    }

    /// RFC 0076 WS8 — generic membership via `wpjit_contains_dyn`:
    /// the item (below the container) stages tag-typed in
    /// `call_args[0]` / `call_tags[0]`, the container pin pops
    /// natively, and the helper runs the interpreter's exact `in`
    /// protocol (arbitrary Python), pushing the already-negated
    /// `Bool`. Status protocol as [`Self::emit_truth`].
    fn emit_contains_dyn(&mut self, negate: bool, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (pin, _) = self.pop();
        let (val, vty) = self.pop();
        self.b.ins().store(trusted, val, self.call_args_base, 0);
        let tagv = self.b.ins().iconst(types::I32, Self::tag(vty));
        self.b.ins().store(trusted, tagv, self.call_tags_base, 0);
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);

        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::contains_dyn_helper_addr() as i64);
        let negv = self.b.ins().iconst(types::I64, i64::from(negate));
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, negv]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, JitType::Bool));
    }

    /// [`TOp::DynSetItem`]: stage value, container, and index (the
    /// interpreter's stack order) and run the interpreter's item store.
    /// Exits as [`Self::emit_dyn_op`] does; nothing is pushed.
    fn emit_dyn_setitem(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (idx, ity) = self.pop();
        let (cont, cty) = self.pop();
        let (val, vty) = self.pop();
        for (k, (v, ty)) in [(val, vty), (cont, cty), (idx, ity)]
            .into_iter()
            .enumerate()
        {
            self.b
                .ins()
                .store(trusted, v, self.call_args_base, (k as i32) * 8);
            let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
            self.b
                .ins()
                .store(trusted, tagv, self.call_tags_base, (k as i32) * 4);
        }
        self.emit_dyn_call(runtime::dyn_setitem_helper_addr(), 0, pc, &snapshot_full);
    }

    /// [`TOp::DynUnary`]: stage the operand and run the interpreter's
    /// unary operation, pushing its result pin.
    fn emit_dyn_unary(&mut self, arg: u32, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (v, ty) = self.pop();
        self.b.ins().store(trusted, v, self.call_args_base, 0);
        let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
        self.b.ins().store(trusted, tagv, self.call_tags_base, 0);
        self.emit_dyn_call(runtime::dyn_unary_helper_addr(), arg, pc, &snapshot_full);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, JitType::Obj));
    }

    /// The call and exits shared by the generic operation helpers: with
    /// the operands already staged and popped, call `helper_addr` with
    /// `arg` and leave on a raise (`1`, at `pc`), a parked result (`2`,
    /// after `pc`), or a decline (`3`, at `pc` with `snapshot_full`);
    /// continue in a fresh block on success.
    fn emit_dyn_call(
        &mut self,
        helper_addr: usize,
        arg: u32,
        pc: u32,
        snapshot_full: &[(Value, JitType)],
    ) {
        let snapshot = self.vstack.clone();
        self.writeback_locals(pc);
        let sig = self.list_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, helper_addr as i64);
        let argv = self.b.ins().iconst(types::I64, i64::from(arg));
        let zero = self.b.ins().iconst(types::I64, 0);
        let call = self.call_out(sig, helper, &[self.frame_ptr, argv, zero]);
        let status = self.b.inst_results(call)[0];
        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);
        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, snapshot_full, JitStatus::Deopt);
        self.b.switch_to_block(ok_b);
    }

    /// [`TOp::DynBinary`] / [`TOp::DynCompare`]: stage both operands in
    /// the marshal buffer, run the interpreter's operation through the
    /// helper at `helper_addr`, and push its result on `lane`. Exits as
    /// [`Self::emit_contains_dyn`] does.
    fn emit_dyn_op(&mut self, helper_addr: usize, arg: u32, lane: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (b, bty) = self.pop();
        let (a, aty) = self.pop();
        for (k, (val, ty)) in [(a, aty), (b, bty)].into_iter().enumerate() {
            let off = (k as i32) * 8;
            self.b.ins().store(trusted, val, self.call_args_base, off);
            let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
            self.b
                .ins()
                .store(trusted, tagv, self.call_tags_base, (k as i32) * 4);
        }
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);

        let sig = self.list_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, helper_addr as i64);
        let argv = self.b.ins().iconst(types::I64, i64::from(arg));
        let zero = self.b.ins().iconst(types::I64, 0);
        let call = self.call_out(sig, helper, &[self.frame_ptr, argv, zero]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, lane));
    }

    /// RFC 0074 WS2/WS4: offer an object-lane attribute read to the
    /// embedder. Pop the receiver pin and push the loaded value's pin
    /// when the helper completes the lookup.
    /// `1` = raised at this pc (receiver consumed); `2` = completed
    /// but a guard was invalidated / cap pressure — deopt at the
    /// *next* pc with the parked result (never re-executed); `3` =
    /// rejected before any Python ran — deopt at this pc with the
    /// receiver spilled and re-execute generically.
    fn emit_dyn_attr_get(&mut self, name: u32, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (pin, _) = self.pop();
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);
        // The native read reuses this exact instruction's inline cache.
        self.store_call_site_pc(pc);

        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::dyn_attr_get_helper_addr() as i64);
        let namev = self.b.ins().iconst(types::I64, i64::from(name));
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, namev]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, JitType::Obj));
    }

    /// RFC 0074 WS4 — the eager generic attribute store via
    /// `wpjit_dyn_attr_set`: the value (below the receiver) is staged
    /// tag-typed in `call_args[0]` / `call_tags[0]`; the receiver pin
    /// pops natively. Status protocol as [`Self::emit_dyn_attr_get`]
    /// (no result on ok; `Boxed` means the store *completed* with
    /// invalidated guards — deopt at the next pc, never re-executed).
    fn emit_dyn_attr_set(&mut self, name: u32, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (pin, _) = self.pop();
        let (val, vty) = self.pop();
        self.b.ins().store(trusted, val, self.call_args_base, 0);
        let tagv = self.b.ins().iconst(types::I32, Self::tag(vty));
        self.b.ins().store(trusted, tagv, self.call_tags_base, 0);
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);
        // The native store reuses this exact instruction's inline cache.
        self.store_call_site_pc(pc);

        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::dyn_attr_set_helper_addr() as i64);
        let namev = self.b.ins().iconst(types::I64, i64::from(name));
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, namev]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
    }

    /// RFC 0074 WS5 — `str % x` via `wpjit_str_mod`: pop the rhs (any
    /// lane, passed with its tag) and the lhs pin; on ok push the
    /// fresh exact-`str` pin. `1` = raised at this pc; `2` = the
    /// format *completed* but the result surprised (or guards
    /// invalidated / cap pressure) — deopt at the next pc with the
    /// parked result, formatting side effects never re-run; `3` =
    /// rejected before running — deopt at this pc and re-execute.
    fn emit_str_mod(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (rhs, rty) = self.pop();
        let (lhs, _) = self.pop();
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);

        let sig = self.quad_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::str_mod_helper_addr() as i64);
        // An f64 rhs travels through an i64 parameter: bitcast.
        let rhs_bits = if rty == JitType::Float {
            self.b.ins().bitcast(types::I64, MemFlags::new(), rhs)
        } else {
            rhs
        };
        let tagv = self.b.ins().iconst(types::I64, Self::tag(rty));
        let call = self.call_out(sig, helper, &[self.frame_ptr, lhs, rhs_bits, tagv]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, JitType::Str));
    }

    /// RFC 0074 WS5 — `s[a:b]` (unit step) via `wpjit_str_slice`,
    /// mirroring [`Self::emit_list_slice`]: absent bounds pass as
    /// `i64::MIN`, a negative status deopts at the *erased
    /// `BUILD_SLICE`'s* pc with the bound operands spilled (absent
    /// ones as materialized `None`s) so the interpreter rebuilds the
    /// slice object and executes the subscript generically.
    fn emit_str_slice(&mut self, start: bool, stop: bool, origin: SliceOrigin, pc: u32) {
        let missing = i64::MIN;
        let stop_v = if stop {
            self.pop().0
        } else {
            self.b.ins().iconst(types::I64, missing)
        };
        let start_v = if start {
            self.pop().0
        } else {
            self.b.ins().iconst(types::I64, missing)
        };
        let (pin, _) = self.pop();
        // Spill shape at the erased BUILD_SLICE: [.., str, start,
        // stop, optional step=None], `None` bounds as object-lane `-1`. The
        // folded `LOAD_CONST slice(...)` shape deopts at the
        // `LOAD_CONST` with just [.., str].
        let mut snapshot = self.vstack.clone();
        snapshot.push((pin, JitType::Str));
        if origin != SliceOrigin::Constant {
            let none = self.b.ins().iconst(types::I64, -1);
            snapshot.push(if start {
                (start_v, JitType::Int)
            } else {
                (none, JitType::Obj)
            });
            snapshot.push(if stop {
                (stop_v, JitType::Int)
            } else {
                (none, JitType::Obj)
            });
            if origin == SliceOrigin::ThreeBounds {
                snapshot.push((none, JitType::Obj));
            }
        }
        // A real minimum-integer stop clamps to zero for every valid
        // Rust slice length. Keep it distinct from the helper's missing-
        // bound sentinel, and retain stop_v unchanged in the deopt snapshot.
        let stop_arg = if stop {
            let minimum = self.b.ins().icmp_imm(IntCC::Equal, stop_v, i64::MIN);
            let zero = self.b.ins().iconst(types::I64, 0);
            self.b.ins().select(minimum, zero, stop_v)
        } else {
            stop_v
        };
        let sig = self.quad_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::str_slice_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, start_v, stop_arg]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::Str));
    }

    /// RFC 0071 WS4 — the opaque-iterator capture behind an erased
    /// `GET_ITER`: `wpjit_get_iter` admits only identity iterables
    /// (`iter(x) is x`); anything else deopts with the operand
    /// spilled and the interpreter executes the `GET_ITER` — and the
    /// loop — generically.
    fn emit_iter_capture(&mut self, iter_slot: u32, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::get_iter_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let iter_var = self.vars[iter_slot as usize].expect("managed iter slot");
        self.def_local(iter_var, pin);
    }

    /// RFC 0073 WS2 — the dict-loop capture behind an erased
    /// `GET_ITER`: `wpjit_dict_iter_new` materializes the pinned
    /// dict's real `DictKeys` iterator and answers its fresh pin,
    /// which lands in the iter slot. A negative status deopts with
    /// the dict spilled and the interpreter executes the `GET_ITER` —
    /// and the loop — generically.
    fn emit_dict_iter_new(&mut self, iter_slot: u32, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::dict_iter_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let iter_var = self.vars[iter_slot as usize].expect("managed iter slot");
        self.def_local(iter_var, res);
    }

    /// RFC 0071 WS4 — `BUILD_LIST k`: the elements are staged through
    /// the marshal buffer (like `CallPy` arguments); `none_fill`
    /// passes an empty buffer and the helper writes `n` `None`s. RFC
    /// 0073 WS1 — a `mixed` literal also stages per-element tags and
    /// passes `-1` as the lane tag, telling the helper to box each
    /// element by its own tag. The helper answers the fresh pin
    /// index, negative on cap pressure (deopt: the interpreter
    /// re-executes the `BUILD_LIST`).
    fn emit_build_list(
        &mut self,
        n: u32,
        elem: JitType,
        none_fill: bool,
        mixed: bool,
        konst: bool,
        pc: u32,
    ) {
        // The deopt re-executes the `BUILD_LIST`, so the spill must
        // hold all `n` elements: the natives still on the stack, or —
        // for `none_fill` — materialized `None` markers (`-1` on the
        // object lane), which never occupied native slots. The folded
        // constant literal re-executes `BUILD_LIST 0`: nothing to hold.
        let mut snapshot = self.vstack.clone();
        if konst {
            snapshot.truncate(snapshot.len() - n as usize);
        }
        if none_fill {
            for _ in 0..n {
                let none = self.b.ins().iconst(types::I64, -1);
                snapshot.push((none, JitType::Obj));
            }
        } else {
            self.stage_elements(n, mixed);
        }
        let sig = self.quad_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::build_list_helper_addr() as i64);
        let nv = self.b.ins().iconst(types::I64, i64::from(n));
        // (Rows are pins of a list's lane, which the helper must know.)
        let tag_imm = match elem.elem_lane() {
            _ if mixed => -1,
            Some(of) => runtime::ROWS_OF | Self::tag(of),
            None => Self::tag(elem),
        };
        let tag = self.b.ins().iconst(types::I64, tag_imm);
        // (Room for what a comprehension's loop will append, see
        // `BuildListHelper`.)
        let fill = match self.room.take() {
            Some(room) if n == 0 => room,
            _ => self.b.ins().iconst(types::I64, i64::from(none_fill)),
        };
        let call = self.call_out(sig, helper, &[self.frame_ptr, nv, tag, fill]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let lane = JitType::list_of(elem).unwrap_or(JitType::ListObj);
        self.vstack.push((res, lane));
        self.fresh_list = Some(res);
    }

    /// Pop the top `n` native stack values into the marshal buffer
    /// (bottom-to-top); with `tags`, also write each value's
    /// [`SlotTag`] into the parallel tag buffer.
    fn stage_elements(&mut self, n: u32, tags: bool) {
        let trusted = MemFlags::trusted();
        let base = self.vstack.len() - n as usize;
        for (j, &(v, ty)) in self.vstack[base..].iter().enumerate() {
            let voff = (j as i32) * 8;
            self.b.ins().store(trusted, v, self.call_args_base, voff);
            if tags {
                let t = self.b.ins().iconst(types::I32, Self::tag(ty));
                let toff = (j as i32) * 4;
                self.b.ins().store(trusted, t, self.call_tags_base, toff);
            }
        }
        self.vstack.truncate(base);
    }

    /// RFC 0073 WS1 — `BUILD_TUPLE k` through `wpjit_build_tuple`:
    /// elements stage with per-element tags (a tuple literal mixes
    /// lanes freely), the fresh tuple pins on the object lane.
    /// Negative status deopts (cap pressure) and the interpreter
    /// re-executes the `BUILD_TUPLE`. With `append`, the tuple goes to the
    /// end of the list whose pin the elements lie on instead.
    fn emit_build_tuple(&mut self, n: u32, append: bool, pc: u32) -> Value {
        let snapshot = self.vstack.clone();
        self.stage_elements(n, true);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::build_tuple_helper_addr() as i64);
        let mut nv = self.b.ins().iconst(types::I64, i64::from(n));
        if append {
            let (list, _) = *self.vstack.last().expect("a list to append to");
            let above = self.b.ins().iadd_imm(list, 1);
            let above = self.b.ins().ishl_imm(above, 32);
            nv = self.b.ins().bor(above, nv);
        }
        let call = self.call_out(sig, helper, &[self.frame_ptr, nv]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        res
    }

    /// RFC 0076 WS8 — `BUILD_SET k` through `wpjit_build_set`:
    /// elements stage with per-element tags (like a tuple literal),
    /// the fresh set pins on the object lane. Negative status deopts
    /// (cap pressure, or an element whose hashing could run Python)
    /// and the interpreter re-executes the `BUILD_SET`.
    fn emit_build_set(&mut self, n: u32, pc: u32) {
        let snapshot = self.vstack.clone();
        self.stage_elements(n, true);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::build_set_helper_addr() as i64);
        let nv = self.b.ins().iconst(types::I64, i64::from(n));
        let call = self.call_out(sig, helper, &[self.frame_ptr, nv]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::Obj));
    }

    /// RFC 0073 WS2 — `BUILD_MAP n` through `wpjit_build_map`:
    /// `2n` interleaved key/value entries stage with per-element tags,
    /// the fresh dict pins on the dict lane. Negative status deopts
    /// (cap pressure, key-lane surprise) and the interpreter
    /// re-executes the `BUILD_MAP`.
    fn emit_build_map(&mut self, n: u32, pc: u32) {
        let snapshot = self.vstack.clone();
        self.stage_elements(2 * n, true);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::build_map_helper_addr() as i64);
        let nv = self.b.ins().iconst(types::I64, i64::from(n));
        let call = self.call_out(sig, helper, &[self.frame_ptr, nv]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::Dict));
    }

    /// RFC 0073 WS3 — `BUILD_STRING n` through `wpjit_build_string`:
    /// `str`-pin parts stage in order, the joined string pins on the
    /// `Str` lane. Negative status deopts (cap pressure, pin
    /// surprise) and the interpreter re-executes the `BUILD_STRING`.
    fn emit_build_string(&mut self, n: u32, pc: u32) {
        let snapshot = self.vstack.clone();
        self.stage_elements(n, false);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::build_string_helper_addr() as i64);
        let nv = self.b.ins().iconst(types::I64, i64::from(n));
        let call = self.call_out(sig, helper, &[self.frame_ptr, nv]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::Str));
    }

    /// RFC 0073 WS3 — guarded exact-`str` `+` through
    /// `wpjit_str_concat`: pops the two pins, pushes the fresh joined
    /// pin. Negative status deopts (cap pressure, pin surprise) and
    /// the interpreter re-executes the add.
    fn emit_str_concat(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b_pin, _) = self.pop();
        let (a_pin, _) = self.pop();
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::str_concat_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, a_pin, b_pin]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::Str));
    }

    /// RFC 0073 WS3 — `s[i]` through `wpjit_str_get`: ASCII-only O(1)
    /// byte indexing, single-codepoint result pinned. A non-ASCII
    /// receiver or an out-of-range index deopts at this pc (the exact
    /// `IndexError` comes from the interpreter's re-execution).
    fn emit_str_get(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (idx, _) = self.pop();
        let (pin, _) = self.pop();
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::str_get_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, idx]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::Str));
    }

    /// Guard an opaque operand without consuming it on failure. Successful
    /// guards replace only its native representation; the pin stays owned
    /// by this activation until its ordinary cleanup.
    fn emit_unbox_int(&mut self, depth: u8, pc: u32) {
        let snapshot = self.vstack.clone();
        let index = self.vstack.len() - 1 - usize::from(depth);
        let (pin, lane) = self.vstack[index];
        debug_assert_eq!(lane, JitType::Obj);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::unbox_int_helper_addr() as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, pin]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let value = self.b.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        );
        self.vstack[index] = (value, JitType::Int);
    }

    /// [`TOp::UnboxFloat`]: guard an object operand as a `float` (see
    /// the op for `promote`) and replace it with its unboxed value. A
    /// miss deopts with the operand stack as it was.
    fn emit_unbox_float(&mut self, depth: u8, promote: u8, pc: u32) {
        let snapshot = self.vstack.clone();
        let index = self.vstack.len() - 1 - usize::from(depth);
        let (pin, lane) = self.vstack[index];
        debug_assert_eq!(lane, JitType::Obj);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::unbox_float_helper_addr() as i64);
        // The `None` pin (-1) stays negative; any other pin carries the
        // mode in its high bits.
        let mode = self.b.ins().iconst(types::I64, i64::from(promote) << 32);
        let packed = self.b.ins().bor(pin, mode);
        let none = self.b.ins().icmp_imm(IntCC::SignedLessThan, pin, 0);
        let arg = self.b.ins().select(none, pin, packed);
        let call = self.call_out(sig, helper, &[self.frame_ptr, arg]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let value = self.b.ins().load(
            types::F64,
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        );
        self.vstack[index] = (value, JitType::Float);
    }

    /// A code constant through its memoizing pin helper. Negative status
    /// deopts and the interpreter re-executes LOAD_CONST.
    fn emit_const_pin(&mut self, idx: u32, pc: u32, helper_addr: usize, lane: JitType) {
        let snapshot = self.vstack.clone();
        let sig = self.pin_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, helper_addr as i64);
        let idxv = self.b.ins().iconst(types::I64, i64::from(idx));
        let call = self.call_out(sig, helper, &[self.frame_ptr, idxv]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, lane));
    }

    /// RFC 0071 WS4 — `list * int` through `wpjit_list_repeat`
    /// (element `Arc`s shared — CPython's aliasing). Negative status
    /// deopts (cap pressure) and the interpreter re-executes the
    /// multiply.
    fn emit_list_repeat(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (count, _) = self.pop();
        let (pin, lane) = self.pop();
        let from = if self.fresh_list.take() == Some(pin) {
            self.b.ins().bor_imm(pin, runtime::REPEAT_IN_PLACE)
        } else {
            pin
        };
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_repeat_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, from, count]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, lane));
    }

    /// `list(range(...))` through `wpjit_list_from_range`. The bounds
    /// pop first, so the deopt snapshot is the stack the erased
    /// `LOAD_GLOBAL list` (`deopt_pc`) saw: the interpreter re-runs the
    /// whole expression. Bounds evaluated for once stay: it makes the range
    /// with them, at the inner call before this one.
    fn emit_list_from_range(&mut self, pops: u8, deopt_pc: u32, pc: u32) {
        let kept = (deopt_pc + 1 == pc).then(|| self.vstack.clone());
        let (stop, _) = self.pop();
        let start = if pops == 2 {
            self.pop().0
        } else {
            self.b.ins().iconst(types::I64, 0)
        };
        let snapshot = kept.unwrap_or_else(|| self.vstack.clone());
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_from_range_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, start, stop]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, deopt_pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, JitType::ListInt));
    }

    /// RFC 0071 WS4 — `xs[a:b]` (unit step) through
    /// `wpjit_list_slice`. Absent bounds (the `None` markers of the
    /// erased `BUILD_SLICE`) pass as `i64::MIN`; present bounds pop
    /// `stop` above `start`. A negative status deopts at the *erased
    /// `BUILD_SLICE`'s* pc (`pc` here — the analyzer guarantees the
    /// `BINARY_SUBSCR` immediately follows it), with the original bound
    /// operands spilled — absent ones as materialized `None`s — so
    /// the interpreter rebuilds the slice object and executes the
    /// subscript generically.
    fn emit_list_slice(&mut self, start: bool, stop: bool, origin: SliceOrigin, pc: u32) {
        let missing = i64::MIN;
        let stop_v = if stop {
            self.pop().0
        } else {
            self.b.ins().iconst(types::I64, missing)
        };
        let start_v = if start {
            self.pop().0
        } else {
            self.b.ins().iconst(types::I64, missing)
        };
        let (pin, lane) = self.pop();
        // Spill shape at the erased BUILD_SLICE: [.., list, start,
        // stop, optional step=None], `None` bounds as object-lane `-1`. The
        // folded `LOAD_CONST slice(...)` shape deopts at the
        // `LOAD_CONST` with just [.., list].
        let mut snapshot = self.vstack.clone();
        snapshot.push((pin, lane));
        if origin != SliceOrigin::Constant {
            let none = self.b.ins().iconst(types::I64, -1);
            snapshot.push(if start {
                (start_v, JitType::Int)
            } else {
                (none, JitType::Obj)
            });
            snapshot.push(if stop {
                (stop_v, JitType::Int)
            } else {
                (none, JitType::Obj)
            });
            if origin == SliceOrigin::ThreeBounds {
                snapshot.push((none, JitType::Obj));
            }
        }
        // A real minimum-integer stop clamps to zero for every valid
        // Rust slice length. Keep it distinct from the helper's missing-
        // bound sentinel, and retain stop_v unchanged in the deopt snapshot.
        let stop_arg = if stop {
            let minimum = self.b.ins().icmp_imm(IntCC::Equal, stop_v, i64::MIN);
            let zero = self.b.ins().iconst(types::I64, 0);
            self.b.ins().select(minimum, zero, stop_v)
        } else {
            stop_v
        };
        let sig = self.quad_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_slice_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, start_v, stop_arg]);
        let res = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, res, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((res, lane));
    }

    /// The shared `(frame, i64, i64, i64) -> i64` signature of the
    /// `wpjit_build_list`/`wpjit_list_slice` helpers (RFC 0071 WS4,
    /// lazy).
    fn quad_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.quad_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64)); // pin / status
        let r = self.b.import_signature(sig);
        self.quad_sig = Some(r);
        r
    }

    /// RFC 0071 WS6 — pinned-`str` equality via `wpjit_str_eq`. The
    /// helper answers `0`/`1`; any other status is a pin miss
    /// (defensive) and deopts with both operands spilled.
    fn emit_str_eq(&mut self, negate: bool, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b_pin, _) = self.pop();
        let (a_pin, _) = self.pop();
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::str_eq_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, a_pin, b_pin]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, status, 1);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let res = if negate {
            self.b.ins().bxor_imm(status, 1)
        } else {
            status
        };
        self.vstack.push((res, JitType::Bool));
    }

    /// `a is b` on two object lanes (see [`TOp::IsObj`]): equal machine
    /// values (the same pin, or both `None`) are the same object; any
    /// other pair asks the helper, whose status above `1` deopts.
    fn emit_is_obj(&mut self, negate: bool, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b_pin, _) = self.pop();
        let (a_pin, _) = self.pop();
        let same = self.b.ins().icmp(IntCC::Equal, a_pin, b_pin);
        let slow = self.b.create_block();
        let merge = self.b.create_block();
        self.b.append_block_param(merge, types::I64);
        let one = self.b.ins().iconst(types::I64, 1);
        if let Some(l) = runtime::obj_layout() {
            // Two instances: by their addresses.
            let l = *l;
            let other = self.b.create_block();
            self.b.ins().brif(same, merge, &[one.into()], other, &[]);
            self.b.switch_to_block(other);
            let a = self.instance_of(&l, a_pin, slow);
            let b = self.instance_of(&l, b_pin, slow);
            let same = self.b.ins().icmp(IntCC::Equal, a, b);
            let same = self.b.ins().uextend(types::I64, same);
            self.b.ins().jump(merge, &[same.into()]);
        } else {
            self.b.ins().brif(same, merge, &[one.into()], slow, &[]);
        }
        self.b.switch_to_block(slow);
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::is_obj_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, a_pin, b_pin]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, status, 1);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.b.ins().jump(merge, &[status.into()]);
        self.b.switch_to_block(merge);
        let r = self.b.block_params(merge)[0];
        let res = if negate {
            self.b.ins().bxor_imm(r, 1)
        } else {
            r
        };
        self.vstack.push((res, JitType::Bool));
    }

    /// RFC 0071 WS6 — pinned-`str`/`bytes` length (helper selected by
    /// address; both share the [`Self::pin_helper_sig`] shape and the
    /// negative-status deopt of `emit_list_len`).
    fn emit_pin_len(&mut self, helper_addr: usize, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let sig = self.pin_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, helper_addr as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, pin]);
        let len = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, len, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((len, JitType::Int));
    }

    /// RFC 0073 WS2 — the per-site dict key-lane discriminant the
    /// helpers dispatch on.
    fn dict_key_tag(key: JitType) -> i64 {
        match key {
            JitType::Str => runtime::DICT_KEY_STR,
            _ => runtime::DICT_KEY_INT,
        }
    }

    /// RFC 0073 WS2 — the per-site dict value-lane discriminant.
    fn dict_val_tag(val: JitType) -> i64 {
        match val {
            JitType::Float => runtime::DICT_VAL_FLOAT,
            JitType::Obj => runtime::DICT_VAL_OBJ,
            _ => runtime::DICT_VAL_INT,
        }
    }

    /// RFC 0073 WS2 — `d[k]` on a pinned exact dict. Three-way status:
    /// ok (value in `ret_bits`, trained lane), *raised* (a missing key
    /// — the helper parked the exact `KeyError(key)`; the exit resumes
    /// past the subscript with the operands consumed), or deopt (lane
    /// surprise — the interpreter re-executes the subscript with both
    /// operands restored).
    fn emit_dict_get(&mut self, key: JitType, val: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot_full = self.vstack.clone();
        let (k, _) = self.pop();
        let (pin, _) = self.pop();
        let snapshot = self.vstack.clone();
        let status = self.emit_dict_call(runtime::dict_get_helper_addr(), pin, k, key, val);
        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);
        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let deopt_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_raised, raised_b, &[], deopt_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(deopt_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);
        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(Self::cl_ty(val), trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, val));
    }

    /// RFC 0073 WS2 — `d[k] = v` on a pinned exact dict. The value is
    /// staged through `ret_bits` (the `emit_list_set` trick); status `2`
    /// (stored, a finalizer queued) leaves at the next pc, and any other
    /// helper refusal (watchers active, lane surprise) deopts at this pc
    /// and the interpreter re-executes the store generically.
    fn emit_dict_set(&mut self, key: JitType, val: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (k, _) = self.pop();
        let (pin, _) = self.pop();
        let (v, _) = self.pop();
        self.b.ins().store(trusted, v, self.frame_ptr, OFF_RET_BITS);
        let status = self.emit_dict_call(runtime::dict_set_helper_addr(), pin, k, key, val);
        // `2`: stored, but the displaced value queued a finalizer, which
        // runs before the next instruction: leave natively past this one.
        let after = self.vstack.clone();
        let queued_b = self.b.create_block();
        let other_b = self.b.create_block();
        let queued = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(queued, queued_b, &[], other_b, &[]);
        self.b.switch_to_block(queued_b);
        self.emit_exit(pc + 1, &after, JitStatus::Deopt);
        self.b.switch_to_block(other_b);
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
    }

    /// `del d[k]` on a pinned exact dict: any non-zero status deopts
    /// with both operands spilled (the delete did not happen).
    fn emit_dict_del(&mut self, key: JitType, pc: u32) {
        let snapshot = self.vstack.clone();
        let (k, _) = self.pop();
        let (pin, _) = self.pop();
        let status =
            self.emit_dict_call(runtime::dict_del_helper_addr(), pin, k, key, JitType::Int);
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
    }

    /// RFC 0073 WS2 — `k in d` / `k not in d` on a pinned exact dict.
    /// The membership result lands in `ret_bits`; `negate` inverts it
    /// natively.
    fn emit_dict_contains(&mut self, negate: bool, key: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let (k, _) = self.pop();
        let status = self.emit_dict_call(
            runtime::dict_contains_helper_addr(),
            pin,
            k,
            key,
            JitType::Int,
        );
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let res = self
            .b
            .ins()
            .load(types::I64, trusted, self.frame_ptr, OFF_RET_BITS);
        let res = if negate {
            self.b.ins().bxor_imm(res, 1)
        } else {
            res
        };
        self.vstack.push((res, JitType::Bool));
    }

    /// Shared dict-helper invocation: `(frame, pin, key_bits, key_tag,
    /// val_tag) -> status`.
    fn emit_dict_call(
        &mut self,
        helper_addr: usize,
        pin: Value,
        key_bits: Value,
        key: JitType,
        val: JitType,
    ) -> Value {
        let sig = self.dict_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, helper_addr as i64);
        let key_tag = self.b.ins().iconst(types::I64, Self::dict_key_tag(key));
        let val_tag = self.b.ins().iconst(types::I64, Self::dict_val_tag(val));
        let call = self.call_out(
            sig,
            helper,
            &[self.frame_ptr, pin, key_bits, key_tag, val_tag],
        );
        self.b.inst_results(call)[0]
    }

    /// The shared `(frame, pin, key, key_tag, val_tag) -> status`
    /// signature of the dict-lane helpers (RFC 0073 WS2, lazy).
    fn dict_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.dict_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I64)); // pin
        sig.params.push(AbiParam::new(types::I64)); // key bits
        sig.params.push(AbiParam::new(types::I64)); // key tag
        sig.params.push(AbiParam::new(types::I64)); // val tag
        sig.returns.push(AbiParam::new(types::I64)); // status
        let r = self.b.import_signature(sig);
        self.dict_sig = Some(r);
        r
    }

    /// RFC 0069 WS2 — a burned-in `math` intrinsic. The domain guard
    /// deopts *before* the operation with the operand still on the
    /// spilled stack, so the interpreter re-executes the call (the
    /// enclosing math span rebuilds the `[func, null]` pair below the
    /// argument) and raises the exact `ValueError`/`OverflowError`:
    ///
    /// - `sqrt(x)` requires `x >= 0.0` (`NaN` and `-0.0` pass, exactly
    ///   like libm);
    /// - `sin`/`cos` require non-infinite input (`NaN` propagates
    ///   without error, matching CPython);
    /// - `fabs` never errors.
    fn emit_math_intrinsic(&mut self, func: MathFunc, pc: u32) {
        match func {
            MathFunc::Sqrt => {
                let snapshot = self.vstack.clone();
                let (x, _) = self.pop();
                let z = self.b.ins().f64const(0.0);
                let neg = self.b.ins().fcmp(FloatCC::LessThan, x, z);
                let cont = self.guard(neg, pc, &snapshot);
                self.b.switch_to_block(cont);
                let r = self.b.ins().sqrt(x);
                self.vstack.push((r, JitType::Float));
            }
            MathFunc::Fabs => {
                let (x, _) = self.pop();
                let r = self.b.ins().fabs(x);
                self.vstack.push((r, JitType::Float));
            }
            // (An integral operand's floor is itself: see the analyzer.)
            MathFunc::Floor => self.emit_float_to_int(IntRound::Floor, pc),
            MathFunc::Ceil => self.emit_float_to_int(IntRound::Ceil, pc),
            MathFunc::Exp | MathFunc::Log | MathFunc::Tan | MathFunc::Atan => {
                let snapshot = self.vstack.clone();
                let (x, _) = self.pop();
                // The operands the function has no finite answer for.
                let bad = match func {
                    MathFunc::Log => {
                        let z = self.b.ins().f64const(0.0);
                        let ok = self.b.ins().fcmp(FloatCC::GreaterThan, x, z);
                        Some(self.b.ins().icmp_imm(IntCC::Equal, ok, 0))
                    }
                    MathFunc::Tan => {
                        let mag = self.b.ins().fabs(x);
                        let inf = self.b.ins().f64const(f64::INFINITY);
                        Some(self.b.ins().fcmp(FloatCC::Equal, mag, inf))
                    }
                    _ => None,
                };
                if let Some(bad) = bad {
                    let cont = self.guard(bad, pc, &snapshot);
                    self.b.switch_to_block(cont);
                }
                let sig = self.math_unary_helper_sig();
                let addr = runtime::math_unary_helper_addr(func);
                let helper = self.b.ins().iconst(self.ptr_ty, addr as i64);
                let call = self.call_pure(sig, helper, &[x]);
                let r = self.b.inst_results(call)[0];
                if func == MathFunc::Exp {
                    let inf = self.b.ins().f64const(f64::INFINITY);
                    let over = self.b.ins().fcmp(FloatCC::Equal, r, inf);
                    let cont = self.guard(over, pc, &snapshot);
                    self.b.switch_to_block(cont);
                }
                self.vstack.push((r, JitType::Float));
            }
            MathFunc::Sin | MathFunc::Cos => {
                let snapshot = self.vstack.clone();
                let (x, _) = self.pop();
                let mag = self.b.ins().fabs(x);
                let inf = self.b.ins().f64const(f64::INFINITY);
                let is_inf = self.b.ins().fcmp(FloatCC::Equal, mag, inf);
                let cont = self.guard(is_inf, pc, &snapshot);
                self.b.switch_to_block(cont);
                let addr = if matches!(func, MathFunc::Sin) {
                    runtime::math_sin_helper_addr()
                } else {
                    runtime::math_cos_helper_addr()
                };
                let sig = self.math_unary_helper_sig();
                let helper = self.b.ins().iconst(self.ptr_ty, addr as i64);
                let call = self.call_pure(sig, helper, &[x]);
                let r = self.b.inst_results(call)[0];
                self.vstack.push((r, JitType::Float));
            }
        }
    }

    /// A list loop's step: for each `(list slot, variable slot, element
    /// lane, its kind when not a list)`, the element at the index in `idx_slot`; then the variables
    /// (`count`'s from the index and its start), the bumped index, and the
    /// body. The first list that has run out takes the exit edge.
    fn emit_list_steps(
        &mut self,
        steps: &[(u32, u32, JitType, Option<BufKind>)],
        idx_slot: u32,
        count: Option<(u32, i64)>,
        pc: u32,
        body: BlockId,
        exit: BlockId,
    ) {
        let trusted = MemFlags::trusted();
        let idx_var = self.vars[idx_slot as usize].expect("managed list idx");
        let idx = self.b.use_var(idx_var);
        // RFC 0073 WS1 — a comprehension loop carries its accumulator (and
        // any surrounding expression stack) through the header: successors
        // take it as block args, and a header deopt spills it.
        let snapshot = self.vstack.clone();
        let args = self.block_args();
        let eb = self.cl_blocks[exit];
        let mut got = Vec::with_capacity(steps.len());
        // The steps' own pins (see [`own_steps`]), and what is known of
        // their instances after them.
        let own_steps: Vec<OwnStep> = {
            let all = &self.own_steps;
            let first = all.partition_point(|s| s.block < self.block);
            let here = all[first..].iter();
            here.take_while(|s| s.block == self.block)
                .copied()
                .collect()
        };
        let mut after: Vec<(usize, Value, Value, Value)> = Vec::new();
        for (at, &(seq_slot, var_slot, elem, buf)) in steps.iter().enumerate() {
            let seq_var = self.vars[seq_slot as usize].expect("managed list seq");
            let seq = self.b.use_var(seq_var);
            if let Some(kind) = buf {
                let miss = self.b.create_block();
                let (items, len) = self.buf_items(seq, BufSrc::Local(seq_slot), kind, miss);
                let more = self.b.create_block();
                // (Unsigned, so an index that isn't one ends the loop as
                // well: it never is.)
                let here = self.b.ins().icmp(IntCC::UnsignedLessThan, idx, len);
                self.b.ins().brif(here, more, &[], eb, &args);
                self.b.switch_to_block(more);
                let v = self.buf_item(items, idx, kind, miss);
                if kind != BufKind::Str {
                    got.push(v);
                    self.miss_deopts(miss, pc, &snapshot);
                    continue;
                }
                // A string that isn't ASCII: the embedder finds the
                // character, or none at the end.
                let ch = self.b.declare_var(types::I64);
                self.b.def_var(ch, v);
                let have = self.b.create_block();
                self.b.ins().jump(have, &[]);
                self.b.switch_to_block(miss);
                self.b.set_cold_block(miss);
                let sig = self.list_helper_sig();
                let helper = runtime::str_ord_at_helper_addr() as i64;
                let helper = self.b.ins().iconst(self.ptr_ty, helper);
                let call = self.call_pure(sig, helper, &[self.frame_ptr, seq, idx]);
                let code = self.b.inst_results(call)[0];
                self.b.def_var(ch, code);
                let end = self.b.ins().icmp_imm(IntCC::SignedLessThan, code, 0);
                self.b.ins().brif(end, eb, &args, have, &[]);
                self.b.switch_to_block(have);
                let v = self.b.use_var(ch);
                got.push(if elem == JitType::Char {
                    v
                } else {
                    self.char_str(v)
                });
                continue;
            }
            // A scalar element of a scalar-lane list, or the end of the
            // list, in line.
            let got_b = self.b.create_block();
            self.b.append_block_param(got_b, Self::cl_ty(elem));
            if let (Some(l), JitType::Int | JitType::Float | JitType::Bool) =
                (runtime::obj_layout(), elem)
            {
                let l = *l;
                let miss = self.b.create_block();
                let (items, len) =
                    self.list_items(&l, seq, BufSrc::Local(seq_slot), elem, miss, true);
                let more = self.b.create_block();
                let past = self.b.create_block();
                let here = self.b.ins().icmp(IntCC::UnsignedLessThan, idx, len);
                self.b.ins().brif(here, more, &[], past, &[]);
                self.b.switch_to_block(past);
                let negative = self.b.ins().icmp_imm(IntCC::SignedLessThan, idx, 0);
                self.miss_if(negative, miss);
                self.b.ins().jump(eb, &args);
                self.b.switch_to_block(more);
                let off = self.b.ins().ishl_imm(idx, 4);
                let e = self.b.ins().iadd(items, off);
                let (want, voff, ty) = Self::lane_tag(&l, elem).expect("scalar lane");
                let tag = self.b.ins().uload8(types::I32, trusted, e, 0);
                let other = self.b.ins().icmp_imm(IntCC::NotEqual, tag, i64::from(want));
                self.miss_if(other, miss);
                let v = self.b.ins().load(ty, trusted, e, voff);
                let v = if ty == types::I8 {
                    self.b.ins().uextend(types::I64, v)
                } else {
                    v
                };
                self.b.ins().jump(got_b, &[BlockArg::from(v)]);
                self.b.switch_to_block(miss);
            }
            let own = own_steps.iter().find(|s| s.list == at).map(|s| {
                let k = self.own_vars.iter().position(|o| o.slot == var_slot);
                let first = self.b.ins().iconst(types::I64, i64::from(s.pin));
                let pin = if s.two {
                    // (The one its variable doesn't hold.)
                    let var = self.vars[var_slot as usize].expect("managed loop var");
                    let held = self.b.use_var(var);
                    let held = self.b.ins().icmp(IntCC::Equal, held, first);
                    let held = self.b.ins().uextend(types::I64, held);
                    self.b.ins().iadd(first, held)
                } else {
                    first
                };
                (k.expect("an own step's variable"), pin)
            });
            if let Some((k, _)) = own {
                let inst = self.b.append_block_param(got_b, self.ptr_ty);
                let class = self.b.append_block_param(got_b, self.ptr_ty);
                let facts = self.b.append_block_param(got_b, types::I64);
                after.push((k, inst, class, facts));
            }
            if let (Some(l), Some((k, pin))) = (runtime::obj_layout(), own) {
                let l = *l;
                let miss = self.b.create_block();
                let (inst, class, facts) =
                    self.own_step(&l, (seq, seq_slot, idx), pin, k, miss, (eb, &args));
                self.b.ins().jump(
                    got_b,
                    &[pin.into(), inst.into(), class.into(), facts.into()],
                );
                self.b.switch_to_block(miss);
            }
            let sig = self.quad_helper_sig();
            let helper = self
                .b
                .ins()
                .iconst(self.ptr_ty, runtime::list_next_helper_addr() as i64);
            let ownv = match own {
                Some((_, pin)) => pin,
                None => self.b.ins().iconst(types::I64, -1),
            };
            let call = self.call_pure(sig, helper, &[self.frame_ptr, seq, idx, ownv]);
            let status = self.b.inst_results(call)[0];
            let fetched = self.b.create_block();
            let rest_b = self.b.create_block();
            let is_got = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
            self.b.ins().brif(is_got, fetched, &[], rest_b, &[]);
            self.b.switch_to_block(fetched);
            let res = self
                .b
                .ins()
                .load(Self::cl_ty(elem), trusted, self.frame_ptr, OFF_RET_BITS);
            let mut held = vec![BlockArg::from(res)];
            if own.is_some() {
                let none = self.b.ins().iconst(self.ptr_ty, 0);
                held.extend([BlockArg::from(none); 3]);
            }
            self.b.ins().jump(got_b, &held);
            self.b.switch_to_block(rest_b);
            let deopt_b = self.b.create_block();
            let is_done = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
            self.b.ins().brif(is_done, eb, &args, deopt_b, &[]);
            self.b.switch_to_block(deopt_b);
            self.emit_exit(pc, &snapshot, JitStatus::Deopt);
            self.b.switch_to_block(got_b);
            got.push(self.b.block_params(got_b)[0]);
        }
        for (&(_, var_slot, ..), v) in steps.iter().zip(got) {
            let var = self.vars[var_slot as usize].expect("managed loop var");
            self.def_local(var, v);
        }
        for (k, inst, class, facts) in after {
            self.b.def_var(self.own_vars[k].inst, inst);
            self.b.def_var(self.own_vars[k].class, class);
            self.b.def_var(self.own_vars[k].facts, facts);
        }
        if let Some((slot, start)) = count {
            let var = self.vars[slot as usize].expect("managed loop var");
            let v = if start == 0 {
                idx
            } else {
                self.b.ins().iadd_imm(idx, start)
            };
            self.def_local(var, v);
        }
        let next = self.b.ins().iadd_imm(idx, 1);
        self.def_local(idx_var, next);
        let bb = self.cl_blocks[body];
        self.b.ins().jump(bb, &args);
    }

    /// One step in line of a loop over the list of objects in pin `seq`
    /// (local `seq_slot`) at `idx`: the item, an instance of the class of
    /// the one the loop's own pin `pin` holds, goes into that pin, which
    /// lets go of that one. Returns the instance's payload pointer, its
    /// class's, and the facts of the `k`th own variable that hold for it
    /// too. The list's end goes to `end`; anything else branches to `miss`,
    /// before the pin changes.
    fn own_step(
        &mut self,
        l: &runtime::ObjLayout,
        (seq, seq_slot, idx): (Value, u32, Value),
        pin: Value,
        k: usize,
        miss: Block,
        end: (Block, &[BlockArg]),
    ) -> (Value, Value, Value) {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let (items, len) =
            self.list_items(l, seq, BufSrc::Local(seq_slot), JitType::Obj, miss, true);
        let more = self.b.create_block();
        let here = self.b.ins().icmp(IntCC::UnsignedLessThan, idx, len);
        self.b.ins().brif(here, more, &[], end.0, end.1);
        self.b.switch_to_block(more);
        let off = self.b.ins().ishl_imm(idx, 4);
        let e = self.b.ins().iadd(items, off);
        let at = self.own_pin_at(l, pin);
        let tag = self.b.ins().uload8(types::I32, t, e, 0);
        let last = self.b.ins().uload8(types::I32, t, at, l.pin_obj);
        // Both instances (a pin nothing has filled yet holds none).
        let want = i64::from(l.tag_instance);
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, tag, want);
        self.miss_if(bad, miss);
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, last, want);
        self.miss_if(bad, miss);
        let inst = self.b.ins().load(ptr, t, e, 8);
        let last = self.b.ins().load(ptr, t, at, l.pin_obj + 8);
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let facts = self.own_refill(l, at, k, (inst, cls), last, miss);
        (inst, cls, facts)
    }

    /// The address of the refilled pin `pin`.
    fn own_pin_at(&mut self, l: &runtime::ObjLayout, pin: Value) -> Value {
        let t = MemFlags::trusted();
        let ctx = self.b.ins().load(self.ptr_ty, t, self.frame_ptr, OFF_CTX);
        let pins = self.b.ins().load(self.ptr_ty, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        self.b.ins().iadd(pins, off)
    }

    /// Put the instance `inst`, of class `cls`, in the pin at `at`, the
    /// `k`th own variable's, in place of the instance `last`, of that class
    /// and with another owner left; what's known of the class by the
    /// variable's facts, which hold for the new one too. Anything else
    /// branches to `miss`, before the pin changes.
    fn own_refill(
        &mut self,
        l: &runtime::ObjLayout,
        at: Value,
        k: usize,
        (inst, cls): (Value, Value),
        last: Value,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        // Of one class, and the last one with an owner left.
        let was = self.b.ins().load(ptr, t, last, l.inst_class);
        let n = self.b.ins().load(types::I64, t, last, l.inst_strong);
        let other = self.b.ins().icmp(IntCC::NotEqual, cls, was);
        self.miss_if(other, miss);
        let sole = self.b.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, n, 1);
        self.miss_if(sole, miss);
        // Counts updated plainly (asked once, as the class's facts are).
        // (What is known is of the class of the instance the variable
        // held.)
        let known = self.b.use_var(self.own_vars[k].class);
        let facts = self.b.use_var(self.own_vars[k].facts);
        let none = self.b.ins().iconst(types::I64, 0);
        let same = self.b.ins().icmp(IntCC::Equal, known, cls);
        let facts = self.b.ins().select(same, facts, none);
        let plain = self.b.ins().iconst(types::I64, COUNTS_PLAIN);
        let known = self.b.ins().band(facts, plain);
        let ask = self.b.create_block();
        let go = self.b.create_block();
        let held = self.b.append_block_param(go, types::I64);
        self.b.set_cold_block(ask);
        self.b
            .ins()
            .brif(known, go, &[BlockArg::from(facts)], ask, &[]);
        self.b.switch_to_block(ask);
        let flag = self.b.ins().iconst(ptr, l.counts_shared as i64);
        let shared = self.b.ins().uload8(types::I64, t, flag, 0);
        self.miss_if(shared, miss);
        let facts = self.b.ins().bor(facts, plain);
        self.b.ins().jump(go, &[BlockArg::from(facts)]);
        self.b.switch_to_block(go);
        // (In this order they may be the same instance.)
        let n = self.b.ins().load(types::I64, t, inst, l.inst_strong);
        let n = self.b.ins().iadd_imm(n, 1);
        self.b.ins().store(t, n, inst, l.inst_strong);
        let n = self.b.ins().load(types::I64, t, last, l.inst_strong);
        let n = self.b.ins().iadd_imm(n, -1);
        self.b.ins().store(t, n, last, l.inst_strong);
        self.b.ins().store(t, inst, at, l.pin_obj + 8);
        held
    }

    /// `min`/`max` of the `n` operands on top, of one scalar lane: the
    /// first, replaced by each later one that compares less (or greater)
    /// than it, as the builtin scans them (so a NaN stays or is passed
    /// over as there).
    fn emit_min_max(&mut self, max: bool, n: u8, float: bool) {
        let at = self.vstack.len() - usize::from(n);
        let args = self.vstack.split_off(at);
        let (mut best, ty) = args[0];
        for &(v, _) in &args[1..] {
            let take = if float {
                let cc = if max {
                    FloatCC::GreaterThan
                } else {
                    FloatCC::LessThan
                };
                self.b.ins().fcmp(cc, v, best)
            } else {
                let cc = if max {
                    IntCC::SignedGreaterThan
                } else {
                    IntCC::SignedLessThan
                };
                self.b.ins().icmp(cc, v, best)
            };
            best = self.b.ins().select(take, v, best);
        }
        self.vstack.push((best, ty));
    }

    /// A float to an `Int`, rounded by `round`. One past the machine word
    /// (an infinity and a NaN with it) deopts.
    fn emit_float_to_int(&mut self, round: IntRound, pc: u32) {
        let snapshot = self.vstack.clone();
        let (x, _) = self.pop();
        let mag = self.b.ins().fabs(x);
        // (Below 2**63 with room for the round.)
        let most = self.b.ins().f64const(9.2e18);
        let fits = self.b.ins().fcmp(FloatCC::LessThan, mag, most);
        let bad = self.b.ins().icmp_imm(IntCC::Equal, fits, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let x = if round == IntRound::Nearest {
            // Adding 2**52 leaves no fraction bits: the sum rounds to the
            // nearest integer, ties to even. (From 2**52 up there is no
            // fraction to round.)
            let big = self.b.ins().f64const(4_503_599_627_370_496.0);
            let near = self.b.ins().fadd(mag, big);
            let near = self.b.ins().fsub(near, big);
            let small = self.b.ins().fcmp(FloatCC::LessThan, mag, big);
            let r = self.b.ins().select(small, near, mag);
            let minus = self.b.ins().fneg(r);
            let zero = self.b.ins().f64const(0.0);
            let below = self.b.ins().fcmp(FloatCC::LessThan, x, zero);
            self.b.ins().select(below, minus, r)
        } else {
            x
        };
        let i = self.b.ins().fcvt_to_sint(x);
        let r = match round {
            IntRound::Trunc | IntRound::Nearest => i,
            IntRound::Floor | IntRound::Ceil => {
                let back = self.b.ins().fcvt_from_sint(types::F64, i);
                let cc = if round == IntRound::Floor {
                    FloatCC::GreaterThan
                } else {
                    FloatCC::LessThan
                };
                let off = self.b.ins().fcmp(cc, back, x);
                let off = self.b.ins().uextend(types::I64, off);
                if round == IntRound::Floor {
                    self.b.ins().isub(i, off)
                } else {
                    self.b.ins().iadd(i, off)
                }
            }
        };
        self.vstack.push((r, JitType::Int));
    }

    /// RFC 0069 WS2 — float floor-div / mod through the registered
    /// Python-semantics helpers, with the zero-divisor deopt *before*
    /// the call (the interpreter re-executes and raises the exact
    /// `ZeroDivisionError`).
    fn emit_float_divmod_helper(&mut self, kind: ArithKind, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let z = self.b.ins().f64const(0.0);
        let is_zero = self.b.ins().fcmp(FloatCC::Equal, b, z);
        let cont = self.guard(is_zero, pc, &snapshot);
        self.b.switch_to_block(cont);
        let addr = if matches!(kind, ArithKind::FloorDiv) {
            runtime::float_floordiv_helper_addr()
        } else {
            runtime::float_mod_helper_addr()
        };
        let sig = self.math_binary_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, addr as i64);
        let call = self.call_out(sig, helper, &[a, b]);
        let r = self.b.inst_results(call)[0];
        self.vstack.push((r, JitType::Float));
    }

    /// The imported `f64 -> f64` signature of the libm-backed unary
    /// math helpers (RFC 0069 WS2, lazy).
    fn math_unary_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.math_unary_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(types::F64));
        sig.returns.push(AbiParam::new(types::F64));
        let r = self.b.import_signature(sig);
        self.math_unary_sig = Some(r);
        r
    }

    /// The imported `(f64, f64) -> f64` signature of the float
    /// floor-div / mod helpers (RFC 0069 WS2, lazy).
    fn math_binary_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.math_binary_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(types::F64));
        sig.params.push(AbiParam::new(types::F64));
        sig.returns.push(AbiParam::new(types::F64));
        let r = self.b.import_signature(sig);
        self.math_binary_sig = Some(r);
        r
    }

    /// RFC 0069 WS1 — a guarded method call via `wpjit_call_method`.
    /// Marshals the `argc` scalar arguments (receiver excluded — its
    /// pin travels as a helper parameter), then dispatches on the
    /// returned [`crate::runtime::CallStatus`]:
    ///
    /// - `Ok` — push the lane-checked result (procedure-shaped callees
    ///   push nothing; their `None` lives only on the interpreter
    ///   stack).
    /// - `Raised` — exit `Raised` at the call pc, operands consumed.
    /// - `Boxed` — the call *completed* with an unrepresentable result
    ///   (or invalidated caller guard): deopt at `pc + 1`, the parked
    ///   result is pushed by the embedder. Never re-executes.
    /// - `Reject` — the guard failed *before* the call ran: deopt at
    ///   the call pc with the receiver and arguments still on the
    ///   spilled stack (the open method span rebuilds the receiver as
    ///   the bound method + `Unbound` pair), so the interpreter
    ///   re-executes the call generically.
    fn emit_call_method(&mut self, token: u32, argc: u8, ret: MethodRet, pc: u32) {
        let native = token & runtime::METHOD_NATIVE != 0;
        let helper = if native {
            runtime::call_native_method_helper_addr()
        } else {
            runtime::call_method_helper_addr()
        };
        self.emit_method_helper_call(helper, token, argc, ret, pc, !native);
    }

    /// [`Self::emit_call_method`]'s body over any helper sharing the
    /// method helper's shape and status protocol (`wpjit_obj_getitem`
    /// stages its index as the one argument). `writeback` stores the
    /// locals first, for a helper that may run Python on this
    /// activation's behalf.
    fn emit_method_helper_call(
        &mut self,
        helper_addr: usize,
        token: u32,
        argc: u8,
        ret: MethodRet,
        pc: u32,
        writeback: bool,
    ) {
        let trusted = MemFlags::trusted();
        let n = argc as usize;
        // Snapshot *including* receiver + args: the Reject exit re-runs
        // the CALL in the interpreter.
        let snapshot_full = self.vstack.clone();
        let base = self.vstack.len() - n;
        for (j, &(v, ty)) in self.vstack[base..].iter().enumerate() {
            let voff = (j as i32) * 8;
            let toff = (j as i32) * 4;
            self.b.ins().store(trusted, v, self.call_args_base, voff);
            let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
            self.b.ins().store(trusted, tagv, self.call_tags_base, toff);
        }
        // What a field update would add: the `int` argument, or (none
        // passed) the method's literal.
        let update_arg = match &self.vstack[base..] {
            [] => Some(None),
            [(v, JitType::Int)] => Some(Some(*v)),
            _ => None,
        };
        self.vstack.truncate(base);
        let (pin, _) = self.pop();
        let snapshot = self.vstack.clone();

        // A method whose body is a field update, run in line once the
        // helper has armed it (a Python method's helper only); anything
        // else takes the helper below.
        let inline = match (runtime::obj_layout(), ret, update_arg) {
            (Some(l), MethodRet::Scalar(JitType::Int), Some(arg))
                if helper_addr == runtime::call_method_helper_addr() =>
            {
                Some((*l, arg))
            }
            _ => None,
        };
        let mut join = None;
        // (The update's own path stores a field's value in place and
        // calls nothing: validated receivers stay so past it.)
        let carry = std::mem::take(&mut self.facts_through_update) && inline.is_some();
        if let Some((l, arg)) = inline {
            let miss = self.b.create_block();
            let done = self.b.create_block();
            self.b.append_block_param(done, types::I64);
            if carry {
                self.fact_params(done);
            }
            let v = self.inline_method_update(&l, pin, token, arg, miss);
            let mut args = vec![BlockArg::from(v)];
            if carry {
                args.extend(self.fact_keep_args());
            }
            self.b.ins().jump(done, &args);
            self.b.switch_to_block(miss);
            join = Some(done);
        }

        if writeback {
            self.writeback_locals(pc);
        }
        self.store_call_site_pc(pc);

        let expect = match ret {
            MethodRet::None => SlotTag::None as i64,
            MethodRet::Scalar(t) => Self::tag(t),
        };
        let sig = self.call_method_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, helper_addr as i64);
        let tokenv = self.b.ins().iconst(types::I32, i64::from(token));
        let argcv = self.b.ins().iconst(types::I32, i64::from(argc));
        let expectv = self.b.ins().iconst(types::I32, expect);
        let call = self.call_out(sig, helper, &[self.frame_ptr, tokenv, pin, argcv, expectv]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        if let MethodRet::Scalar(t) = ret {
            let res = self
                .b
                .ins()
                .load(Self::cl_ty(t), trusted, self.frame_ptr, OFF_RET_BITS);
            let res = match join {
                Some(done) => {
                    let mut args = vec![BlockArg::from(res)];
                    if carry {
                        args.extend(self.fact_null_args());
                    }
                    self.b.ins().jump(done, &args);
                    self.b.switch_to_block(done);
                    if carry {
                        self.fact_rebind(done, 1);
                    }
                    self.b.block_params(done)[0]
                }
                None => res,
            };
            self.vstack.push((res, t));
        }
    }

    /// The armed field update of method token `token` on the pinned
    /// receiver `pin` (see [`runtime::ObjLayout::method_upd_idx`]): the
    /// updated field's new value, with the current block continuing past
    /// the store. A receiver of another class version, values not split
    /// over the class's names or numerous enough to shadow the method, a
    /// swapped `__code__`, a non-`int` field, an overflow, or an active
    /// observer, dict watcher or exotic key branches to `miss` (the helper,
    /// which runs the call exactly) before anything is stored.
    fn inline_method_update(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        token: u32,
        arg: Option<Value>,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        // The entry: armed, for this call's increment form.
        let methods = self.b.ins().load(ptr, t, ctx, l.ctx_methods);
        let n = self.b.ins().load(types::I64, t, methods, l.methods_len);
        let out = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, n, i64::from(token));
        self.miss_if(out, miss);
        let mbuf = self.b.ins().load(ptr, t, methods, l.methods_buf);
        let e = self
            .b
            .ins()
            .iadd_imm(mbuf, i64::from(token) * i64::from(l.method_size));
        let idx = self.b.ins().uload32(t, e, l.method_upd_idx);
        let from_arg = self.b.ins().uload32(t, e, l.method_upd_from_arg);
        let unarmed = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, idx, i64::from(u32::MAX));
        let form = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, from_arg, i64::from(arg.is_some()));
        // The function's code, and the gates.
        let code_at = self.b.ins().load(ptr, t, e, l.method_upd_code_at);
        let want = self.b.ins().load(ptr, t, e, l.method_upd_code);
        let observers = self.b.ins().iconst(ptr, l.observers as i64);
        let observers = self.b.ins().load(types::I64, t, observers, 0);
        let watchers = self.b.ins().iconst(ptr, l.dict_watchers as i64);
        let watchers = self.b.ins().uload8(types::I64, t, watchers, 0);
        let exotic = self.b.ins().iconst(ptr, l.exotic_keys as i64);
        let exotic = self.b.ins().load(types::I64, t, exotic, 0);
        let gates = self.b.ins().bor(observers, watchers);
        let gates = self.b.ins().bor(gates, exotic);
        let gated = self.b.ins().icmp_imm(IntCC::NotEqual, gates, 0);
        let bad = self.b.ins().bor(unarmed, form);
        let bad = self.b.ins().bor(bad, gated);
        self.miss_if(bad, miss);
        let code = self.b.ins().load(ptr, t, code_at, 0);
        let swapped = self.b.ins().icmp(IntCC::NotEqual, code, want);
        self.miss_if(swapped, miss);
        // The pin: an instance.
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        self.miss_if(out, miss);
        let buf = self.b.ins().load(ptr, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        let p = self.b.ins().iadd(buf, off);
        let ptag = self.b.ins().uload8(types::I32, t, p, l.pin_tag);
        let otag = self.b.ins().uload8(types::I32, t, p, l.pin_obj);
        let not_obj = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_obj_tag));
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        let bad = self.b.ins().bor(not_obj, not_inst);
        self.miss_if(bad, miss);
        let inst = self.b.ins().load(ptr, t, p, l.pin_obj + 8);
        // Its class and split values, as `split_field_addr` checks them
        // for a write, against the entry's version.
        let ver = self.b.ins().load(types::I64, t, e, l.method_ver);
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let cver = self.b.ins().load(types::I64, t, cls, l.type_attr_version);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, t, flag, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, cver, ver);
        // A `__slots__` member (the index says which form the helper
        // armed): the slot at its position in the entry's layout. Its
        // class's instances have no dictionary to shadow the method in.
        let field = self.b.create_block();
        self.b.append_block_param(field, ptr);
        if l.slots_ok {
            let member = self.b.create_block();
            let split = self.b.create_block();
            let kind = self.b.ins().band_imm(idx, i64::from(runtime::SLOT_FIELD));
            self.b.ins().brif(kind, member, &[], split, &[]);
            self.b.switch_to_block(member);
            let shared_now = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
            let bad = self.b.ins().bor(stale, shared_now);
            self.miss_if(bad, miss);
            let layout = self.b.ins().load(ptr, t, e, l.method_upd_layout);
            let (vals, bad) = self.laid_out_slots(l, inst, layout, false);
            self.miss_if(bad, miss);
            let i = self.b.ins().band_imm(idx, i64::from(!runtime::SLOT_FIELD));
            let off = self.b.ins().ishl_imm(i, 4);
            let at = self.b.ins().iadd(vals, off);
            self.b.ins().jump(field, &[BlockArg::from(at)]);
            self.b.switch_to_block(split);
        }
        let lazy = self.b.ins().load(ptr, t, inst, l.inst_dict_lazy);
        let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, t, inst, l.inst_split_block);
        let busy = self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0);
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(stale, busy);
        let bad = self.b.ins().bor(bad, empty);
        let bad = self.b.ins().bor(bad, other);
        self.miss_if(bad, miss);
        // The class's names, holding the field but not the method's name.
        let keys = self.b.ins().load(ptr, t, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, t, cls, l.type_shared_keys);
        let len = self.b.ins().uload32(t, block, l.split_len);
        let shadow = self.b.ins().uload32(t, e, l.method_upd_shadow);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        let absent = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
        let shadowed = self.b.ins().icmp(IntCC::UnsignedGreaterThan, len, shadow);
        let bad = self.b.ins().bor(foreign, absent);
        let bad = self.b.ins().bor(bad, shadowed);
        self.miss_if(bad, miss);
        let off = self.b.ins().ishl_imm(idx, 4);
        let at = self.b.ins().iadd(block, off);
        let at = self.b.ins().iadd_imm(at, i64::from(l.split_values));
        self.b.ins().jump(field, &[BlockArg::from(at)]);
        self.b.switch_to_block(field);
        let at = self.b.block_params(field)[0];
        // An `int` field, plus the increment without overflow.
        let tag = self.b.ins().uload8(types::I32, t, at, 0);
        let not_int = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, tag, i64::from(l.tag_int));
        self.miss_if(not_int, miss);
        let old = self.b.ins().load(types::I64, t, at, 8);
        let inc = match arg {
            Some(a) => a,
            None => self.b.ins().load(types::I64, t, e, l.method_upd_inc),
        };
        let (new, overflow) = self.checked_add(old, inc);
        self.miss_if(overflow, miss);
        self.b.ins().store(t, new, at, 8);
        new
    }

    /// RFC 0073 WS3 — burned-in native `str`-method call via the
    /// registered `wpjit_str_method` helper (the [`Self::emit_call_method`]
    /// discipline, sharing its signature). The helper receives the
    /// burned [`crate::ir::StrMethod`] discriminant in the token
    /// parameter; the receiver pin pops natively; the `argc`
    /// lane-typed arguments ride the marshal buffer with per-slot
    /// tags. Status: 0 = result in `ret_bits` on the expected lane,
    /// 1 = raised, 2 = lane-surprise deopt *after* the call (the
    /// parked result rides the interpreter stack), else = reject
    /// (deopt re-executing the `CALL` — pure `str` methods make the
    /// re-execution exact).
    fn emit_call_str_method(&mut self, site: u32, argc: u8, ret: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let method = self.tfunc.str_method_sites[site as usize];
        let n = argc as usize;
        // Snapshot *including* receiver + args: the Reject exit re-runs
        // the CALL in the interpreter.
        let snapshot_full = self.vstack.clone();
        let base = self.vstack.len() - n;
        for (j, &(v, ty)) in self.vstack[base..].iter().enumerate() {
            let voff = (j as i32) * 8;
            let toff = (j as i32) * 4;
            self.b.ins().store(trusted, v, self.call_args_base, voff);
            let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
            self.b.ins().store(trusted, tagv, self.call_tags_base, toff);
        }
        self.vstack.truncate(base);
        let (pin, _) = self.pop();
        let snapshot = self.vstack.clone();

        self.writeback_locals(pc);

        let sig = self.call_method_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::str_method_helper_addr() as i64);
        let methodv = self.b.ins().iconst(types::I32, i64::from(method as u32));
        let argcv = self.b.ins().iconst(types::I32, i64::from(argc));
        let expectv = self.b.ins().iconst(types::I32, Self::tag(ret));
        let call = self.call_out(sig, helper, &[self.frame_ptr, methodv, pin, argcv, expectv]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let not_raised_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b
            .ins()
            .brif(is_raised, raised_b, &[], not_raised_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(not_raised_b);
        let boxed_b = self.b.create_block();
        let reject_b = self.b.create_block();
        let is_boxed = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(is_boxed, boxed_b, &[], reject_b, &[]);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(reject_b);
        self.emit_exit(pc, &snapshot_full, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(Self::cl_ty(ret), trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, ret));
    }

    /// The imported signature of the `wpjit_call_method` helper
    /// (RFC 0069 WS1, lazy).
    fn call_method_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.call_method_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I32)); // token
        sig.params.push(AbiParam::new(types::I64)); // receiver pin
        sig.params.push(AbiParam::new(types::I32)); // argc
        sig.params.push(AbiParam::new(types::I32)); // expect_tag
        sig.returns.push(AbiParam::new(types::I64)); // CallStatus
        let r = self.b.import_signature(sig);
        self.call_method_sig = Some(r);
        r
    }

    /// RFC 0065 WS5 — pinned-list length via `wpjit_list_len`. The
    /// helper returns the length directly (never negative in a correct
    /// build); a negative return is a defensive pin-table miss that
    /// deopts at the `CALL` pc with the pin spilled, where the
    /// enclosing `len` span rebuilds the interpreter's
    /// `[len, list]` stack shape.
    fn emit_list_len(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (pin, lane) = self.pop();
        let slot = self.pin_src(pin);
        let mut join = None;
        if let (Some(l), Some(elem)) = (runtime::obj_layout(), lane.elem_lane()) {
            let l = *l;
            let miss = self.b.create_block();
            let done = self.b.create_block();
            self.b.append_block_param(done, types::I64);
            let (_, len) = self.list_items(&l, pin, slot, elem, miss, true);
            self.b.ins().jump(done, &[BlockArg::from(len)]);
            self.b.switch_to_block(miss);
            join = Some(done);
        }
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_len_helper_addr() as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, pin]);
        let len = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::SignedLessThan, len, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let len = match join {
            Some(done) => {
                self.b.ins().jump(done, &[BlockArg::from(len)]);
                self.b.switch_to_block(done);
                self.b.block_params(done)[0]
            }
            None => len,
        };
        self.vstack.push((len, JitType::Int));
    }

    /// RFC 0065 WS5 — pinned-list append via `wpjit_list_append`. The
    /// value is staged through `ret_bits` and `ret_tag`, allowing a
    /// generic list to box native scalars. A non-zero status deopts at the `CALL` pc,
    /// where the enclosing method span rebuilds the receiver as the
    /// bound `list.append` and the interpreter re-executes the call.
    fn emit_list_append(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (val, ty) = self.pop();
        let (pin, _) = self.pop();
        let appended = self.inline_list_append(pin, val, ty);
        self.b
            .ins()
            .store(trusted, val, self.frame_ptr, OFF_RET_BITS);
        let tag = self.b.ins().iconst(types::I32, Self::tag(ty));
        self.b
            .ins()
            .store(trusted, tag, self.frame_ptr, OFF_RET_TAG);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_append_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        if let Some(done) = appended {
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
        }
        // `append` returns `None`, which the following `POP_TOP`
        // consumes — neither ever exists on the native stack.
    }

    /// `append` of a scalar to a pinned list with room for it, in line;
    /// the block to continue at, with the current block the helper's
    /// path (`None` when not in line).
    fn inline_list_append(&mut self, pin: Value, val: Value, ty: JitType) -> Option<Block> {
        let l = *runtime::obj_layout()?;
        // The lanes the helper boxes this scalar into.
        let lanes: &[JitType] = match ty {
            JitType::Int => &[JitType::Int, JitType::Obj],
            JitType::Float => &[JitType::Float, JitType::Obj],
            JitType::Bool => &[JitType::Bool, JitType::Obj],
            _ => return None,
        };
        let t = MemFlags::trusted();
        let miss = self.b.create_block();
        let done = self.b.create_block();
        let (items, len, list) = self.pinned_list(&l, pin, lanes, miss, false);
        let cap = self.b.ins().load(types::I64, t, list, l.list_cap);
        let full = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, len, cap);
        self.miss_if(full, miss);
        let off = self.b.ins().ishl_imm(len, 4);
        let at = self.b.ins().iadd(items, off);
        let (tag, voff, _) = Self::lane_tag(&l, ty).expect("scalar lane");
        let v = if ty == JitType::Bool {
            self.b.ins().ireduce(types::I8, val)
        } else {
            val
        };
        let tagv = self.b.ins().iconst(types::I8, i64::from(tag));
        self.b.ins().store(t, tagv, at, 0);
        self.b.ins().store(t, v, at, voff);
        let len1 = self.b.ins().iadd_imm(len, 1);
        self.b.ins().store(t, len1, list, l.list_len);
        // (A kept header of this list, whichever local it's in, is a longer
        // list's.)
        for (k, head) in self.heads.clone().into_iter().enumerate() {
            if !matches!(head.kind, HeadKind::List(_)) || !self.head_kept(k) {
                continue;
            }
            let kept = self.b.use_var(head.items);
            let same = self.b.ins().icmp(IntCC::Equal, kept, items);
            let was = self.b.use_var(head.len);
            let now = self.b.ins().select(same, len1, was);
            self.b.def_var(head.len, now);
        }
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(miss);
        Some(done)
    }

    /// RFC 0073 WS1 — `LIST_APPEND` inside an inlined comprehension:
    /// identical to [`Self::emit_list_append`] except the accumulator
    /// pin stays on the native stack (it is live across the whole
    /// loop, consumed only after the loop exits).
    fn emit_list_append_keep(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (val, ty) = self.pop();
        let &(pin, _) = self.vstack.last().expect("comp append on empty stack");
        // (A scalar into a list with room for it, in line, as
        // `emit_list_append` takes it.)
        let appended = self.inline_list_append(pin, val, ty);
        self.b
            .ins()
            .store(trusted, val, self.frame_ptr, OFF_RET_BITS);
        let tag = self.b.ins().iconst(types::I32, Self::tag(ty));
        self.b
            .ins()
            .store(trusted, tag, self.frame_ptr, OFF_RET_TAG);
        let sig = self.pin_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_append_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        if let Some(done) = appended {
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
        }
    }

    /// The embedder's read of attribute `site` of the instance in `pin`,
    /// which runs no code and stores nothing.
    fn attr_get_call(
        &mut self,
        pin: Value,
        site: u32,
        out: JitType,
        pc: u32,
        snapshot: &[(Value, JitType)],
    ) -> Value {
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::attr_get_helper_addr() as i64);
        let sitev = self.b.ins().iconst(types::I64, i64::from(site));
        let call = self.call_pure(sig, helper, &[self.frame_ptr, pin, sitev]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, snapshot);
        self.b.switch_to_block(cont);
        self.b.ins().load(
            Self::cl_ty(out),
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        )
    }

    /// RFC 0065 WS5 — pinned-instance attribute read via
    /// `wpjit_attr_get`. A non-zero status deopts at this pc with the
    /// receiver spilled (its `ObjPin` tag rebuilds the real instance),
    /// so the interpreter re-executes the `LOAD_ATTR` generically.
    fn emit_attr_get(&mut self, site: u32, out: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        // A container the last read of the attribute gave, while nothing
        // could have replaced it.
        let kept = self.attr_pin_of(site).filter(|&k| {
            let from = &self.attr_pins[k];
            from.path.is_empty() && self.local_of.get(&pin) == Some(&from.slot)
        });
        if let Some(k) = kept {
            let var = self.attr_pins[k].pin;
            let have = self.b.use_var(var);
            let read = self.b.create_block();
            let done = self.b.create_block();
            self.b.set_cold_block(read);
            let none = self.b.ins().icmp_imm(IntCC::Equal, have, NO_PIN);
            self.b.ins().brif(none, read, &[], done, &[]);
            self.b.switch_to_block(read);
            let res = self.attr_get_call(pin, site, out, pc, &snapshot);
            self.b.def_var(var, res);
            self.drop_attr_head(k);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
            let res = self.b.use_var(var);
            self.attr_of.insert(res, k as u32);
            self.vstack.push((res, out));
            return;
        }
        // The receiver's local, when the read can carry its validation
        // on (see `recv_facts`): the read helper stores nothing and runs
        // no code, so what held before the read holds after it on
        // either path, and the hit path may have established more.
        let fact_slot = if self.kept_fields_of(site, pin).is_some() {
            None
        } else if runtime::obj_layout().is_some() {
            self.local_of.get(&pin).copied()
        } else {
            None
        };
        let prev_fact = self.recv_fact(fact_slot);
        // A scalar field of a split-layout instance, read in line; any
        // other shape takes the helper below.
        let inline = match (runtime::obj_layout(), out) {
            (Some(l), JitType::Int | JitType::Float | JitType::Bool) => Some(*l),
            _ => None,
        };
        let mut join = None;
        // An object, `str` or `bytes` field that still holds the value
        // the site read last: the pin that value got then, found again
        // in line (the helper's own first answer, without the call). A
        // field with another value, or of another type, takes the helper.
        let pinned = match (runtime::obj_layout(), out) {
            (Some(l), JitType::Obj) => Some((*l, l.tag_instance)),
            (Some(l), JitType::Str) => Some((*l, l.tag_str)),
            (Some(l), JitType::Bytes) => Some((*l, l.tag_bytes)),
            _ => None,
        };
        if let Some((l, want)) = pinned {
            let ptr = self.ptr_ty;
            let miss = self.b.create_block();
            let done = self.b.create_block();
            self.b.append_block_param(done, Self::cl_ty(out));
            if fact_slot.is_some() {
                self.b.append_block_param(done, ptr);
                self.b.append_block_param(done, ptr);
            }
            let addr = self.split_field_addr(&l, pin, site, miss, true);
            let hit_fact = self.pending_facts.take().map(|f| (f.1, f.2)).or(prev_fact);
            let tag = self.b.ins().uload8(types::I32, trusted, addr, 0);
            let other = self.b.ins().icmp_imm(IntCC::NotEqual, tag, i64::from(want));
            self.miss_if(other, miss);
            let value = self.b.ins().load(types::I64, trusted, addr, 8);
            // The guard's hint, and the pin it names.
            let ctx = self.b.ins().load(ptr, trusted, self.frame_ptr, OFF_CTX);
            let guards = self.b.ins().load(ptr, trusted, ctx, l.ctx_guards);
            let gbuf = self.b.ins().load(ptr, trusted, guards, l.guards_buf);
            let g = self
                .b
                .ins()
                .iadd_imm(gbuf, i64::from(site) * i64::from(l.guard_size));
            let hint = self.b.ins().load(types::I64, trusted, g, l.guard_last_pin);
            let n = self.b.ins().load(types::I64, trusted, ctx, l.ctx_pins_len);
            let gone = self
                .b
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, hint, n);
            self.miss_if(gone, miss);
            let buf = self.b.ins().load(ptr, trusted, ctx, l.ctx_pins_ptr);
            let off = self.b.ins().imul_imm(hint, i64::from(l.pin_size));
            let p = self.b.ins().iadd(buf, off);
            let ptag = self.b.ins().uload8(types::I32, trusted, p, l.pin_tag);
            let otag = self.b.ins().uload8(types::I32, trusted, p, l.pin_obj);
            let held = self.b.ins().load(types::I64, trusted, p, l.pin_obj + 8);
            let not_obj = self
                .b
                .ins()
                .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_obj_tag));
            let not_kind = self
                .b
                .ins()
                .icmp_imm(IntCC::NotEqual, otag, i64::from(want));
            let not_same = self.b.ins().icmp(IntCC::NotEqual, held, value);
            let bad = self.b.ins().bor(not_obj, not_kind);
            let bad = self.b.ins().bor(bad, not_same);
            self.miss_if(bad, miss);
            let mut args = vec![BlockArg::from(hint)];
            if fact_slot.is_some() {
                args.extend(self.fact_args(hit_fact));
            }
            self.b.ins().jump(done, &args);
            self.b.switch_to_block(miss);
            join = Some(done);
        }
        if let Some(l) = inline {
            let miss = self.b.create_block();
            let done = self.b.create_block();
            self.b.append_block_param(done, Self::cl_ty(out));
            if fact_slot.is_some() {
                self.b.append_block_param(done, self.ptr_ty);
                self.b.append_block_param(done, self.ptr_ty);
            }
            let addr = self.split_field_addr(&l, pin, site, miss, true);
            let hit_fact = self.pending_facts.take().map(|f| (f.1, f.2)).or(prev_fact);
            let (want, off, ty) = match out {
                JitType::Int => (l.tag_int, 8, types::I64),
                JitType::Float => (l.tag_float, 8, types::F64),
                _ => (l.tag_bool, 1, types::I8),
            };
            let tag = self.b.ins().uload8(types::I32, trusted, addr, 0);
            let other = self.b.ins().icmp_imm(IntCC::NotEqual, tag, i64::from(want));
            self.miss_if(other, miss);
            let v = self.b.ins().load(ty, trusted, addr, off);
            let v = if ty == types::I8 {
                self.b.ins().uextend(types::I64, v)
            } else {
                v
            };
            let mut args = vec![BlockArg::from(v)];
            if fact_slot.is_some() {
                args.extend(self.fact_args(hit_fact));
            }
            self.b.ins().jump(done, &args);
            self.b.switch_to_block(miss);
            join = Some(done);
        }
        let res = self.attr_get_call(pin, site, out, pc, &snapshot);
        let res = match join {
            Some(done) => {
                let mut args = vec![BlockArg::from(res)];
                if fact_slot.is_some() {
                    args.extend(self.fact_args(prev_fact));
                }
                self.b.ins().jump(done, &args);
                self.b.switch_to_block(done);
                if let Some(slot) = fact_slot {
                    self.take_fact_params(slot, done);
                }
                self.b.block_params(done)[0]
            }
            None => res,
        };
        self.vstack.push((res, out));
    }

    /// Branch to `miss` when `cond`; continue in a fresh block otherwise.
    fn miss_if(&mut self, cond: Value, miss: Block) {
        let ok = self.b.create_block();
        self.b.set_cold_block(miss);
        self.b.ins().brif(cond, miss, &[], ok, &[]);
        self.b.switch_to_block(ok);
    }

    /// The address of the field the attribute guard of `site` names in the
    /// pinned instance `pin`'s split values (see [`runtime::ObjLayout`]):
    /// an instance pin whose class still has the guard's version, whose
    /// values are split over its class's names, unborrowed (`read`) or
    /// unborrowed and exclusive (a write), and hold the guard's index; or,
    /// for a site on a member slot (see [`crate::ir::AttrSiteMeta::slot_member`]),
    /// whose slots are laid out over the guard's layout, under the same
    /// borrow rule (the slot may be unset). Anything else branches to
    /// `miss`.
    fn split_field_addr(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        site: u32,
        miss: Block,
        read: bool,
    ) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let slot_member = l.slots_ok
            && self
                .tfunc
                .attr_sites
                .get(site as usize)
                .is_some_and(|s| s.slot_member);
        self.pending_facts = None;
        if let Some((k, idx)) = self.kept_fields_of(site, pin) {
            return self.kept_field_addr(l, k, idx, pin, miss);
        }
        let slot = self.local_of.get(&pin).copied();
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        // The site's guard: its index, class version and (for a member
        // slot) layout word, as constants when the embedder gave them
        // (a guard doesn't change once made), read from the guard table
        // otherwise.
        let burned = self
            .tfunc
            .attr_sites
            .get(site as usize)
            .and_then(|s| s.position);
        let (idx, ver, layout) = match burned {
            Some((ver, idx, layout)) => (
                self.b.ins().iconst(types::I64, i64::from(idx)),
                self.b.ins().iconst(types::I64, ver as i64),
                self.b.ins().iconst(ptr, layout as i64),
            ),
            None => {
                let guards = self.b.ins().load(ptr, t, ctx, l.ctx_guards);
                let gbuf = self.b.ins().load(ptr, t, guards, l.guards_buf);
                let g = self
                    .b
                    .ins()
                    .iadd_imm(gbuf, i64::from(site) * i64::from(l.guard_size));
                let idx = self.b.ins().uload32(t, g, l.guard_split_idx);
                let ver = self.b.ins().load(types::I64, t, g, l.guard_ver);
                let layout = if slot_member {
                    self.b.ins().load(ptr, t, g, l.guard_slot_layout)
                } else {
                    self.b.ins().iconst(ptr, 0)
                };
                (idx, ver, layout)
            }
        };
        if slot_member {
            // The pin, then the member slot at its position in the
            // guard's layout.
            let kind = self.b.ins().band_imm(idx, i64::from(runtime::SLOT_FIELD));
            let none = self.b.ins().icmp_imm(IntCC::Equal, kind, 0);
            let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
            let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
            let bad = self.b.ins().bor(none, out);
            self.miss_if(bad, miss);
            let inst = self.pinned_instance(l, ctx, pin, miss);
            let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
            let cver = self.b.ins().load(types::I64, t, cls, l.type_attr_version);
            let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
            let shared = self.b.ins().uload8(types::I64, t, flag, 0);
            let stale = self.b.ins().icmp(IntCC::NotEqual, cver, ver);
            let shared = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
            let bad = self.b.ins().bor(stale, shared);
            self.miss_if(bad, miss);
            let (vals, bad) = self.laid_out_slots(l, inst, layout, read);
            self.miss_if(bad, miss);
            let i = self.b.ins().band_imm(idx, i64::from(!runtime::SLOT_FIELD));
            let off = self.b.ins().ishl_imm(i, 4);
            return self.b.ins().iadd(vals, off);
        }
        // The receiver: validated already on the way here (see
        // `recv_facts`), or now: an instance pin with no published
        // dictionary, whose values are split over its class's names,
        // while cells are read without guards.
        let have = self.b.create_block();
        self.b.append_block_param(have, ptr);
        self.b.append_block_param(have, ptr);
        if let Some((inst, block)) = self.recv_fact(slot) {
            let full = self.b.create_block();
            self.b.ins().brif(
                block,
                have,
                &[BlockArg::from(inst), BlockArg::from(block)],
                full,
                &[],
            );
            self.b.switch_to_block(full);
        }
        let inst = if let Some(k) = self.own_var(pin) {
            self.own_inst(l, k, pin, miss)
        } else {
            let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
            let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
            self.miss_if(out, miss);
            self.pinned_instance(l, ctx, pin, miss)
        };
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let lazy = self.b.ins().load(ptr, t, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, t, flag, 0);
        let block = self.b.ins().load(ptr, t, inst, l.inst_split_block);
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(empty, other);
        self.miss_if(bad, miss);
        let keys = self.b.ins().load(ptr, t, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, t, cls, l.type_shared_keys);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        self.miss_if(foreign, miss);
        self.b
            .ins()
            .jump(have, &[BlockArg::from(inst), BlockArg::from(block)]);
        self.b.switch_to_block(have);
        let (inst, block) = {
            let p = self.b.block_params(have);
            (p[0], p[1])
        };
        // The split values. The receiver half was done above; what is
        // left is the site's: its class version, the borrow rule for
        // this access, and its index within the block.
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let cver = self.b.ins().load(types::I64, t, cls, l.type_attr_version);
        let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
        let len = self.b.ins().uload32(t, block, l.split_len);
        let stale = self.b.ins().icmp(IntCC::NotEqual, cver, ver);
        let busy = if read {
            self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0)
        } else {
            self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0)
        };
        // (An index of `u32::MAX`, a site with no position, is past any
        // length.)
        let absent = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
        let bad = self.b.ins().bor(stale, busy);
        let bad = self.b.ins().bor(bad, absent);
        self.miss_if(bad, miss);
        if let Some(slot) = slot {
            self.pending_facts = Some((slot, inst, block));
        }
        let off = self.b.ins().ishl_imm(idx, 4);
        let at = self.b.ins().iadd(block, off);
        self.b.ins().iadd_imm(at, i64::from(l.split_values))
    }

    /// The payload pointer of the instance the pin at index `pin` (in
    /// range) holds; a pin of another kind branches to `miss`.
    fn pinned_instance(
        &mut self,
        l: &runtime::ObjLayout,
        ctx: Value,
        pin: Value,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let buf = self.b.ins().load(ptr, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        let p = self.b.ins().iadd(buf, off);
        let ptag = self.b.ins().uload8(types::I32, t, p, l.pin_tag);
        let otag = self.b.ins().uload8(types::I32, t, p, l.pin_obj);
        let not_obj = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_obj_tag));
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        let bad = self.b.ins().bor(not_obj, not_inst);
        self.miss_if(bad, miss);
        self.b.ins().load(ptr, t, p, l.pin_obj + 8)
    }

    /// The address the new-key store at `site` appends its field to, in
    /// the pinned instance `pin`'s split values (see
    /// [`runtime::ObjLayout`]), having counted it in: an ordinary instance
    /// pin whose class still has the guard's version, whose values are
    /// split over its class's names, unborrowed and exclusive, hold exactly
    /// the names before the guard's index and have room for one more, with
    /// no dict watcher active. Anything else branches to `miss` before
    /// anything is written.
    fn split_append_addr(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        site: u32,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        let guards = self.b.ins().load(ptr, t, ctx, l.ctx_guards);
        let gbuf = self.b.ins().load(ptr, t, guards, l.guards_buf);
        let g = self
            .b
            .ins()
            .iadd_imm(gbuf, i64::from(site) * i64::from(l.guard_size));
        let idx = self.b.ins().uload32(t, g, l.guard_split_idx);
        let none = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, idx, i64::from(u32::MAX));
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        let bad = self.b.ins().bor(none, out);
        self.miss_if(bad, miss);
        let buf = self.b.ins().load(ptr, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        let p = self.b.ins().iadd(buf, off);
        let ptag = self.b.ins().uload8(types::I32, t, p, l.pin_tag);
        let otag = self.b.ins().uload8(types::I32, t, p, l.pin_obj);
        let not_obj = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_obj_tag));
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        let bad = self.b.ins().bor(not_obj, not_inst);
        self.miss_if(bad, miss);
        let inst = self.b.ins().load(ptr, t, p, l.pin_obj + 8);
        let ver = self.b.ins().load(types::I64, t, g, l.guard_ver);
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let cver = self.b.ins().load(types::I64, t, cls, l.type_attr_version);
        let lazy = self.b.ins().load(ptr, t, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, t, flag, 0);
        let watchers = self.b.ins().iconst(ptr, l.dict_watchers as i64);
        let watchers = self.b.ins().uload8(types::I64, t, watchers, 0);
        let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, t, inst, l.inst_split_block);
        let stale = self.b.ins().icmp(IntCC::NotEqual, cver, ver);
        let busy = self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0);
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().bor(other, watchers);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(stale, busy);
        let bad = self.b.ins().bor(bad, empty);
        let bad = self.b.ins().bor(bad, other);
        self.miss_if(bad, miss);
        let keys = self.b.ins().load(ptr, t, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, t, cls, l.type_shared_keys);
        let len = self.b.ins().uload32(t, block, l.split_len);
        let cap = self.b.ins().uload16(types::I64, t, block, l.split_cap);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        let elsewhere = self.b.ins().icmp(IntCC::NotEqual, idx, len);
        let full = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, len, cap);
        let bad = self.b.ins().bor(foreign, elsewhere);
        let bad = self.b.ins().bor(bad, full);
        self.miss_if(bad, miss);
        let len1 = self.b.ins().iadd_imm(len, 1);
        let len1 = self.b.ins().ireduce(types::I32, len1);
        self.b.ins().store(t, len1, block, l.split_len);
        let off = self.b.ins().ishl_imm(idx, 4);
        let at = self.b.ins().iadd(block, off);
        self.b.ins().iadd_imm(at, i64::from(l.split_values))
    }

    /// The pinned list `pin`'s items (buffer pointer and length; and its
    /// capacity, and where the length lives, for an append): a list pin
    /// whose element lane is one of `lanes`, unborrowed (`read`) or
    /// unborrowed and exclusive (a write). Anything else branches to
    /// `miss`.
    fn pinned_list(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        lanes: &[JitType],
        miss: Block,
        read: bool,
    ) -> (Value, Value, Value) {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        self.miss_if(out, miss);
        let buf = self.b.ins().load(ptr, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        let p = self.b.ins().iadd(buf, off);
        let ptag = self.b.ins().uload8(types::I32, t, p, l.pin_tag);
        let lane = self.b.ins().uload8(types::I32, t, p, l.pin_list_elem);
        let mut bad = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_list_tag));
        let mut ok_lane = self.b.ins().iconst(types::I8, 0);
        for &want in lanes {
            let hit = self.b.ins().icmp_imm(IntCC::Equal, lane, want as i64);
            ok_lane = self.b.ins().bor(ok_lane, hit);
        }
        let wrong_lane = self.b.ins().bxor_imm(ok_lane, 1);
        bad = self.b.ins().bor(bad, wrong_lane);
        self.miss_if(bad, miss);
        let list = self.b.ins().load(ptr, t, p, l.pin_list);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I32, t, flag, 0);
        let borrow = self.b.ins().sload32(t, list, l.list_borrow);
        let busy = if read {
            self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0)
        } else {
            self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0)
        };
        let shared = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
        let bad = self.b.ins().bor(busy, shared);
        self.miss_if(bad, miss);
        let items = self.b.ins().load(ptr, t, list, l.list_ptr);
        let len = self.b.ins().load(types::I64, t, list, l.list_len);
        (items, len, list)
    }

    /// The element address for a (possibly negative) in-range `idx` of
    /// `len` items at `items`; out of range branches to `miss`.
    fn list_elem(&mut self, items: Value, len: Value, idx: Value, miss: Block) -> Value {
        let i = self.seq_index(len, idx, miss);
        let off = self.b.ins().ishl_imm(i, 4);
        self.b.ins().iadd(items, off)
    }

    /// The (possibly negative) index `idx` into `len` items, counted from
    /// the front; out of range branches to `miss`.
    fn seq_index(&mut self, len: Value, idx: Value, miss: Block) -> Value {
        // (One compare for an index from the front: a negative one is out of
        // range as an unsigned number.)
        let found = self.b.create_block();
        let i = self.b.append_block_param(found, types::I64);
        let other = self.b.create_block();
        self.b.set_cold_block(other);
        let front = self.b.ins().icmp(IntCC::UnsignedLessThan, idx, len);
        self.b
            .ins()
            .brif(front, found, &[BlockArg::from(idx)], other, &[]);
        self.b.switch_to_block(other);
        let wrapped = self.b.ins().iadd(idx, len);
        let past = self
            .b
            .ins()
            .icmp_imm(IntCC::SignedGreaterThanOrEqual, idx, 0);
        let out = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, wrapped, len);
        let out = self.b.ins().bor(past, out);
        self.miss_if(out, miss);
        self.b.ins().jump(found, &[BlockArg::from(wrapped)]);
        self.b.switch_to_block(found);
        i
    }

    /// The object tag of a scalar lane.
    fn lane_tag(l: &runtime::ObjLayout, lane: JitType) -> Option<(u8, i32, Type)> {
        match lane {
            JitType::Int => Some((l.tag_int, 8, types::I64)),
            JitType::Float => Some((l.tag_float, 8, types::F64)),
            JitType::Bool => Some((l.tag_bool, 1, types::I8)),
            _ => None,
        }
    }

    /// Consecutive callback-free reads can replay from the first read on a
    /// later miss. Preserve its original receiver in the deopt snapshot.
    fn emit_attr_get_chain(
        &mut self,
        address: usize,
        site: u32,
        count: u32,
        out: JitType,
        pc: u32,
    ) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let sig = self.quad_helper_sig();
        let helper = self.b.ins().iconst(self.ptr_ty, address as i64);
        let sitev = self.b.ins().iconst(types::I64, i64::from(site));
        let countv = self.b.ins().iconst(types::I64, i64::from(count));
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, sitev, countv]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let res = self.b.ins().load(
            Self::cl_ty(out),
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        );
        self.vstack.push((res, out));
    }

    /// Try a callback-free borrowed walk, then join with the original native
    /// sequence on a cache miss. Each ordinary helper keeps its own exit PC.
    fn emit_cached_attr_chain(
        &mut self,
        address: usize,
        first_site: u32,
        guarded: u32,
        total: u32,
        int_result: bool,
        original: &[TStmt],
    ) {
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let pc = original[0].pc;
        self.store_call_site_pc(pc);
        let mut signature = Signature::new(self.b.func.signature.call_conv);
        signature.params.push(AbiParam::new(self.ptr_ty));
        for _ in 0..5 {
            signature.params.push(AbiParam::new(types::I64));
        }
        signature.returns.push(AbiParam::new(types::I64));
        let sig = self.b.import_signature(signature);
        let helper = self.b.ins().iconst(self.ptr_ty, address as i64);
        let firstv = self.b.ins().iconst(types::I64, i64::from(first_site));
        let guardedv = self.b.ins().iconst(types::I64, i64::from(guarded));
        let totalv = self.b.ins().iconst(types::I64, i64::from(total));
        let integerv = self.b.ins().iconst(types::I64, i64::from(int_result));
        let call = self.call_out(
            sig,
            helper,
            &[self.frame_ptr, pin, firstv, guardedv, totalv, integerv],
        );
        let status = self.b.inst_results(call)[0];
        let success = self.b.create_block();
        let ordinary = self.b.create_block();
        let join = self.b.create_block();
        self.b.append_block_param(join, types::I64);
        let ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(ok, success, &[], ordinary, &[]);

        self.b.switch_to_block(success);
        let result = self.b.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        );
        self.b.ins().jump(join, &[BlockArg::from(result)]);

        self.b.switch_to_block(ordinary);
        self.vstack = snapshot.clone();
        let start = if guarded != 0 {
            let ready = self.b.create_block();
            let read = self.b.create_block();
            let prefix_join = self.b.create_block();
            self.b.append_block_param(prefix_join, types::I64);
            let prefix_done = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
            self.b.ins().brif(prefix_done, ready, &[], read, &[]);

            self.b.switch_to_block(ready);
            let prefix = self.b.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.frame_ptr,
                OFF_RET_BITS,
            );
            self.b.ins().jump(prefix_join, &[BlockArg::from(prefix)]);

            self.b.switch_to_block(read);
            // A prefix guard miss still uses the original read and snapshot.
            // Keep its existing fusion when the optional helper is available.
            let known = runtime::attr_get_chain_helper_addr();
            if guarded >= 2 && known != 0 {
                self.emit_attr_get_chain(known, first_site, guarded, JitType::Obj, pc);
            } else {
                for &stmt in &original[..guarded as usize] {
                    self.emit_stmt(stmt);
                }
            }
            let (prefix, out) = self.pop();
            debug_assert_eq!(out, JitType::Obj);
            self.b.ins().jump(prefix_join, &[BlockArg::from(prefix)]);

            self.b.switch_to_block(prefix_join);
            self.vstack = snapshot.clone();
            self.vstack.pop();
            let prefix = self.b.block_params(prefix_join)[0];
            self.vstack.push((prefix, JitType::Obj));
            guarded as usize
        } else {
            0
        };
        for &stmt in &original[start..] {
            self.emit_stmt(stmt);
        }
        let (result, out) = self.pop();
        let expected = if int_result {
            JitType::Int
        } else {
            JitType::Obj
        };
        debug_assert_eq!(out, expected);
        self.b.ins().jump(join, &[BlockArg::from(result)]);

        self.b.switch_to_block(join);
        self.vstack = snapshot;
        self.vstack.pop();
        let result = self.b.block_params(join)[0];
        self.vstack.push((result, expected));
    }

    /// RFC 0065 WS5 — pinned-instance attribute write via
    /// `wpjit_attr_set`. The value is staged through `ret_bits`; status
    /// `2` (stored, a finalizer queued) leaves at the next pc, and any
    /// other non-zero status deopts at this pc with `[value, receiver]`
    /// spilled, so the interpreter re-executes the `STORE_ATTR`.
    fn emit_attr_set(&mut self, site: u32, pc: u32) {
        let trusted = MemFlags::trusted();
        for k in 0..self.attr_pins.len() {
            let stored = self.tfunc.attr_sites.get(site as usize);
            if stored.is_none_or(|s| self.attr_pins[k].reads(&s.name)) {
                self.drop_attr(k);
            }
        }
        let snapshot = self.vstack.clone();
        let (pin, _) = self.pop();
        let (val, lane) = self.pop();
        // A scalar over a scalar field of a split-layout instance, stored
        // in line (no release, no collector bookkeeping); any other shape
        // takes the helper below.
        let inline = match (runtime::obj_layout(), lane) {
            (Some(l), JitType::Int | JitType::Float | JitType::Bool) => Some(*l),
            _ => None,
        };
        let new_key = self
            .tfunc
            .attr_sites
            .get(site as usize)
            .is_some_and(|s| s.new_key);
        let mut done = None;
        if let (Some(l), true) = (inline, new_key) {
            // The constructor pattern: a fresh instance's next field. (One
            // that could shadow a method whose guard has passed.)
            self.drop_receivers(None);
            let miss = self.b.create_block();
            let stored = self.b.create_block();
            self.fact_params(stored);
            let addr = self.split_append_addr(&l, pin, site, miss);
            let (tag, off, v) = match lane {
                JitType::Int => (l.tag_int, 8, val),
                JitType::Float => (l.tag_float, 8, val),
                _ => (l.tag_bool, 1, self.b.ins().ireduce(types::I8, val)),
            };
            let tagv = self.b.ins().iconst(types::I8, i64::from(tag));
            self.b.ins().store(trusted, tagv, addr, 0);
            self.b.ins().store(trusted, v, addr, off);
            // (A scalar stored in place: no layout changed, nothing ran.)
            let keep = self.fact_keep_args();
            self.b.ins().jump(stored, &keep);
            self.b.switch_to_block(miss);
            done = Some(stored);
        } else if let Some(l) = inline {
            let miss = self.b.create_block();
            let stored = self.b.create_block();
            self.fact_params(stored);
            let addr = self.split_field_addr(&l, pin, site, miss, false);
            let old = self.b.ins().uload8(types::I64, trusted, addr, 0);
            let one = self.b.ins().iconst(types::I64, 1);
            let bit = self.b.ins().ishl(one, old);
            // (An unset member slot holds nothing to release either.)
            let scalars = (1i64 << l.tag_int)
                | (1i64 << l.tag_float)
                | (1i64 << l.tag_bool)
                | (1i64 << l.tag_none)
                | (1i64 << l.tag_unbound);
            let m = self.b.ins().band_imm(bit, scalars);
            let heap = self.b.ins().icmp_imm(IntCC::Equal, m, 0);
            self.miss_if(heap, miss);
            let (tag, off, v) = match lane {
                JitType::Int => (l.tag_int, 8, val),
                JitType::Float => (l.tag_float, 8, val),
                _ => (l.tag_bool, 1, self.b.ins().ireduce(types::I8, val)),
            };
            let tagv = self.b.ins().iconst(types::I8, i64::from(tag));
            self.b.ins().store(trusted, tagv, addr, 0);
            self.b.ins().store(trusted, v, addr, off);
            // (A scalar stored in place: no layout changed, nothing ran.)
            let keep = self.fact_keep_args();
            self.b.ins().jump(stored, &keep);
            self.b.switch_to_block(miss);
            done = Some(stored);
        }
        self.b
            .ins()
            .store(trusted, val, self.frame_ptr, OFF_RET_BITS);
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::attr_set_helper_addr() as i64);
        let sitev = self.b.ins().iconst(types::I64, i64::from(site));
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, sitev]);
        let status = self.b.inst_results(call)[0];
        // `2`: stored, but the displaced value queued a finalizer, which
        // runs before the next instruction: leave natively past this one.
        let after = self.vstack.clone();
        let queued_b = self.b.create_block();
        let other_b = self.b.create_block();
        let queued = self.b.ins().icmp_imm(IntCC::Equal, status, 2);
        self.b.ins().brif(queued, queued_b, &[], other_b, &[]);
        self.b.switch_to_block(queued_b);
        self.emit_exit(pc + 1, &after, JitStatus::Deopt);
        self.b.switch_to_block(other_b);
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        if let Some(stored) = done {
            // (The helper may have reshaped the receiver: nothing
            // validated before it is taken on trust after.)
            let nulls = self.fact_null_args();
            self.b.ins().jump(stored, &nulls);
            self.b.switch_to_block(stored);
            self.fact_rebind(stored, 0);
        }
    }

    /// RFC 0076 WS6 — closure-cell read via `wpjit_cell_get`. The cell
    /// index is a compile-time constant (the frame's cell array is
    /// fixed for the activation's lifetime); the helper re-validates
    /// the burned lane per access and a non-zero status deopts at this
    /// pc, so the interpreter re-executes the `LOAD_DEREF` (raising
    /// the exact `NameError` for an unbound cell).
    fn emit_cell_get(&mut self, idx: u32, lane: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::cell_get_helper_addr() as i64);
        let idxv = self.b.ins().iconst(types::I64, i64::from(idx));
        let lanev = self.b.ins().iconst(
            types::I64,
            lane.cell_lane_code().expect("analyzer admits scalar lanes"),
        );
        let call = self.call_out(sig, helper, &[self.frame_ptr, idxv, lanev]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let res = self
            .b
            .ins()
            .load(Self::cl_ty(lane), trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, lane));
    }

    /// RFC 0076 WS6 — closure-cell write via `wpjit_cell_set`. The
    /// value is staged through `ret_bits`; a non-zero status (displaced
    /// heap value, lane surprise) deopts at this pc with the value
    /// spilled, so the interpreter re-executes the `STORE_DEREF`.
    fn emit_cell_set(&mut self, idx: u32, lane: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (val, _) = self.pop();
        self.b
            .ins()
            .store(trusted, val, self.frame_ptr, OFF_RET_BITS);
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::cell_set_helper_addr() as i64);
        let idxv = self.b.ins().iconst(types::I64, i64::from(idx));
        let lanev = self.b.ins().iconst(
            types::I64,
            lane.cell_lane_code().expect("analyzer admits scalar lanes"),
        );
        let call = self.call_out(sig, helper, &[self.frame_ptr, idxv, lanev]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
    }

    /// RFC 0067 WS2 — the loop-header poll: decrement the countdown;
    /// on expiry call the embedder's poll helper (which performs the
    /// GIL hand-off inline), reset the countdown, and take the
    /// standard deopt exit at the header pc iff the helper reports
    /// interpreter-required pending work. The boundary stack is empty
    /// at every header, so the deopt snapshot is empty and the
    /// embedder's range-loop metadata rebuilds any live iterators.
    fn emit_poll(&mut self, cd_var: Variable, header_pc: u32) {
        let cd = self.b.use_var(cd_var);
        let next = self.b.ins().iadd_imm(cd, -1);
        self.b.def_var(cd_var, next);
        let poll_b = self.b.create_block();
        let cont_b = self.b.create_block();
        self.b.set_cold_block(poll_b);
        let expired = self.b.ins().icmp_imm(IntCC::Equal, next, 0);
        self.b.ins().brif(expired, poll_b, &[], cont_b, &[]);

        self.b.switch_to_block(poll_b);
        let seed = self.b.ins().iconst(types::I64, runtime::JIT_POLL_STRIDE);
        self.b.def_var(cd_var, seed);
        let sig = self.poll_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::poll_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr]);
        let pending = self.b.inst_results(call)[0];
        let exit_b = self.b.create_block();
        let has_work = self.b.ins().icmp_imm(IntCC::NotEqual, pending, 0);
        self.b.ins().brif(has_work, exit_b, &[], cont_b, &[]);
        self.b.switch_to_block(exit_b);
        // RFC 0073 WS1 — spill the live entry stack (empty for OSR
        // headers; the accumulator for comprehension headers).
        let snapshot = self.vstack.clone();
        self.emit_exit(header_pc, &snapshot, JitStatus::Deopt);

        self.b.switch_to_block(cont_b);
    }

    /// The imported `(frame) -> i64` signature of the eval-breaker
    /// poll helper (RFC 0067 WS2, lazy).
    fn poll_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.poll_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.returns.push(AbiParam::new(types::I64)); // pending?
        let r = self.b.import_signature(sig);
        self.poll_sig = Some(r);
        r
    }

    /// The shared `(frame, pin) -> i64` signature of the pinned-list
    /// length/append helpers (RFC 0065 WS5, lazy).
    fn pin_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.pin_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I64)); // pin
        sig.returns.push(AbiParam::new(types::I64)); // len / status
        let r = self.b.import_signature(sig);
        self.pin_sig = Some(r);
        r
    }

    /// The element read of a nested list whose row the next operations only
    /// index (see [`row_window`]): the row's own pointer goes on the stack,
    /// where a pin of it would take a lookup and an entry of the table.
    /// Nothing until [`Self::close_row`] runs code or stores a local, so the
    /// outer list keeps the row, and whatever misses goes back to this read.
    /// `None` (nothing lowered) without the layout.
    fn open_row(&mut self, elem: JitType) -> Option<OpenRow> {
        let l = *runtime::obj_layout()?;
        let snapshot = self.vstack.clone();
        let out = self.b.create_block();
        self.b.set_cold_block(out);
        let (idx, _) = self.pop();
        let (pin, _) = self.pop();
        let slot = self.pin_src(pin);
        let (items, len) = self.list_items(&l, pin, slot, elem, out, true);
        let at = self.list_elem(items, len, idx, out);
        let row = self.inline_field_value(&l, at, elem, out);
        self.rows.push(row);
        self.vstack.push((row, elem));
        self.miss_redirect = Some(out);
        Some(OpenRow { out, snapshot })
    }

    /// The end of the operations that index the row [`Self::open_row`]
    /// read, at `pc`.
    fn close_row(&mut self, row: &OpenRow, pc: u32) {
        self.miss_redirect = None;
        self.rows.clear();
        self.miss_deopts(row.out, pc, &row.snapshot);
    }

    /// RFC 0061 WS5 — pinned-list element read via the registered
    /// `wpjit_list_get` helper. A non-zero status deopts at this pc
    /// with both operands spilled (the pin reference rebuilds into the
    /// real list object through its [`SlotTag::ListPin`] tag), so the
    /// interpreter re-executes the subscript — and raises the exact
    /// `IndexError`/`TypeError` itself when warranted.
    fn emit_list_get(&mut self, elem: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (idx, _) = self.pop();
        let (pin, _) = self.pop();
        if self.rows.contains(&pin) {
            let l = *runtime::obj_layout().expect("a row's layout");
            let miss = self.miss_redirect.expect("a row's window");
            let (items, len) = self.list_header(&l, pin, miss, true);
            let at = self.list_elem(items, len, idx, miss);
            let v = self.inline_field_value(&l, at, elem, miss);
            self.vstack.push((v, elem));
            return;
        }
        // A scalar element of a scalar-lane list, read in line.
        let mut join = None;
        if let (Some(l), JitType::Int | JitType::Float | JitType::Bool) =
            (runtime::obj_layout(), elem)
        {
            let l = *l;
            let miss = self.b.create_block();
            let done = self.b.create_block();
            self.b.append_block_param(done, Self::cl_ty(elem));
            let slot = self.pin_src(pin);
            let (items, len) = self.list_items(&l, pin, slot, elem, miss, true);
            let e = self.list_elem(items, len, idx, miss);
            let (want, off, ty) = Self::lane_tag(&l, elem).expect("scalar lane");
            let tag = self.b.ins().uload8(types::I32, trusted, e, 0);
            let other = self.b.ins().icmp_imm(IntCC::NotEqual, tag, i64::from(want));
            self.miss_if(other, miss);
            let v = if elem == JitType::Bool {
                self.b.ins().uload8(types::I64, trusted, e, off)
            } else {
                self.b.ins().load(ty, trusted, e, off)
            };
            self.b.ins().jump(done, &[BlockArg::from(v)]);
            self.b.switch_to_block(miss);
            join = Some(done);
        }
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_get_helper_addr() as i64);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, pin, idx]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        let res = self
            .b
            .ins()
            .load(Self::cl_ty(elem), trusted, self.frame_ptr, OFF_RET_BITS);
        let res = match join {
            Some(done) => {
                self.b.ins().jump(done, &[BlockArg::from(res)]);
                self.b.switch_to_block(done);
                self.b.block_params(done)[0]
            }
            None => res,
        };
        self.vstack.push((res, elem));
    }

    /// RFC 0061 WS5 — pinned-list element write. The value is staged
    /// through `ret_bits` (dead between calls, same trick as the call
    /// helper's out-slot) so one helper signature serves both ops.
    fn emit_list_set(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let snapshot = self.vstack.clone();
        let (idx, _) = self.pop();
        let (pin, _) = self.pop();
        let (val, vty) = self.pop();
        if self.rows.contains(&pin) {
            let l = *runtime::obj_layout().expect("a row's layout");
            let miss = self.miss_redirect.expect("a row's window");
            let (items, len) = self.list_header(&l, pin, miss, false);
            let at = self.list_elem(items, len, idx, miss);
            self.store_scalar_over_scalar(&l, at, val, vty, miss);
            return;
        }
        // A scalar over a scalar element of a list of that lane, stored in
        // line (no release).
        let mut stored = None;
        if let (Some(l), JitType::Int | JitType::Float | JitType::Bool) =
            (runtime::obj_layout(), vty)
        {
            let l = *l;
            let miss = self.b.create_block();
            let done = self.b.create_block();
            let slot = self.pin_src(pin);
            let (items, len) = self.list_items(&l, pin, slot, vty, miss, false);
            let e = self.list_elem(items, len, idx, miss);
            self.store_scalar_over_scalar(&l, e, val, vty, miss);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(miss);
            stored = Some(done);
        }
        // Typed store: an F64 value lands as its bit pattern.
        self.b
            .ins()
            .store(trusted, val, self.frame_ptr, OFF_RET_BITS);
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::list_set_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[self.frame_ptr, pin, idx]);
        let status = self.b.inst_results(call)[0];
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, status, 0);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        if let Some(done) = stored {
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
        }
    }

    /// Store the scalar `val` (of `lane`) over the value at `at` when that
    /// one is a scalar too (nothing to release); otherwise branch to
    /// `miss`, untouched.
    fn store_scalar_over_scalar(
        &mut self,
        l: &runtime::ObjLayout,
        at: Value,
        val: Value,
        lane: JitType,
        miss: Block,
    ) {
        let t = MemFlags::trusted();
        let (tag, off, _) = Self::lane_tag(l, lane).expect("scalar lane");
        let v = if lane == JitType::Bool {
            self.b.ins().ireduce(types::I8, val)
        } else {
            val
        };
        // (Mostly over one of its own lane, whose tag is there already.)
        let old = self.b.ins().uload8(types::I64, t, at, 0);
        let same = self.b.ins().icmp_imm(IntCC::Equal, old, i64::from(tag));
        let put = self.b.create_block();
        let other = self.b.create_block();
        self.b.set_cold_block(other);
        self.b.ins().brif(same, put, &[], other, &[]);
        self.b.switch_to_block(other);
        let one = self.b.ins().iconst(types::I64, 1);
        let bit = self.b.ins().ishl(one, old);
        let scalars = (1i64 << l.tag_int)
            | (1i64 << l.tag_float)
            | (1i64 << l.tag_bool)
            | (1i64 << l.tag_none);
        let m = self.b.ins().band_imm(bit, scalars);
        let heap = self.b.ins().icmp_imm(IntCC::Equal, m, 0);
        self.miss_if(heap, miss);
        let tagv = self.b.ins().iconst(types::I8, i64::from(tag));
        self.b.ins().store(t, tagv, at, 0);
        self.b.ins().jump(put, &[]);
        self.b.switch_to_block(put);
        self.b.ins().store(t, v, at, off);
    }

    /// The shared `(frame, pin, idx) -> status` signature of the
    /// pinned-list helpers (RFC 0061 WS5, lazy).
    fn list_helper_sig(&mut self) -> SigRef {
        if let Some(sig) = self.list_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I64)); // pin
        sig.params.push(AbiParam::new(types::I64)); // idx
        sig.returns.push(AbiParam::new(types::I64)); // status
        let r = self.b.import_signature(sig);
        self.list_sig = Some(r);
        r
    }

    /// Lower a native Python-to-Python call (RFC 0059 WS3): marshal the
    /// arguments, write back the managed locals (the callee may observe
    /// the caller frame), call the registered `wpjit_call_py` helper,
    /// then dispatch on its [`crate::runtime::CallStatus`]:
    ///
    /// - `Ok`  — the result (already lane-checked by the helper) is in
    ///   `ret_bits`; load and push it.
    /// - `Raised` — exit with [`JitStatus::Raised`] at the call's pc
    ///   (the helper parked the exception in the embedder).
    /// - `Boxed` — the call *completed* but its result is
    ///   unrepresentable (or a caller guard was invalidated by callee
    ///   side effects): exit with [`JitStatus::Deopt`] at `pc + 1`; the
    ///   embedder pushes the parked result after rebuilding the stack.
    ///   The call is never re-executed.
    /// RFC 0073 WS5 — the keyword form (`kwc > 0`) marshals the same
    /// way with a compile-time slot shuffle: the top `kwc` stack values
    /// are keyword values whose destination slots come from `perm`
    /// (4 bits each, tier-1's `CallPyKwNames` packing). The analyzer
    /// validated the filled set to be exactly `0..argc+kwc`, so the
    /// helper still sees a plain positional prefix.
    /// Lower a direct self call (see `engine::self_direct_eligible`):
    /// charge the activation through the enter helper, fill a callee
    /// `JitFrame` on this function's native stack frame (the arguments
    /// in its first locals, the caller's embedder context shared), call
    /// this function itself, and release the charge. A callee that
    /// deopts or raises finishes through the slow helper, whose
    /// [`crate::runtime::CallStatus`] the caller handles as it does the
    /// call helper's. When the enter helper declines (recursion limit,
    /// pending interpreter work, observers), the ordinary call runs.
    fn emit_call_self(&mut self, token: u32, argc: u8, ret: JitType, pc: u32) {
        let trusted = MemFlags::trusted();
        let (enter_addr, exit_addr, slow_addr) =
            runtime::self_call_helper_addrs().expect("checked by the engine");
        let n = argc as usize;
        let base = self.vstack.len() - n;
        let args: Vec<(Value, JitType)> = self.vstack[base..].to_vec();
        self.vstack.truncate(base);
        let snapshot = self.vstack.clone();
        self.writeback_locals(pc);
        self.store_call_site_pc(pc);

        let sig = self.self_sig();
        let enter = self.b.ins().iconst(self.ptr_ty, enter_addr as i64);
        let call = self.call_out(sig, enter, &[self.frame_ptr]);
        let declined = self.b.inst_results(call)[0];

        let direct_b = self.b.create_block();
        let generic_b = self.b.create_block();
        let join_b = self.b.create_block();
        self.b.append_block_param(join_b, Self::cl_ty(ret));
        let go = self.b.ins().icmp_imm(IntCC::Equal, declined, 0);
        self.b.ins().brif(go, direct_b, &[], generic_b, &[]);

        // Declined: the ordinary call helper.
        self.b.switch_to_block(generic_b);
        self.vstack.extend(args.iter().copied());
        self.emit_call_py(token, argc, 0, 0, 0, ret, pc);
        let (v, _) = self.vstack.pop().expect("the call's result");
        self.b.ins().jump(join_b, &[v.into()]);

        // Direct: the callee frame and buffers, laid out in one slot.
        self.b.switch_to_block(direct_b);
        let n_locals = self.tfunc.n_locals.max(1) as i32;
        let cap = self.tfunc.max_stack as i32 + 1;
        let call_cap = self.tfunc.max_call_args.max(1) as i32;
        let frame_size = core::mem::size_of::<JitFrame>() as i32;
        let off_locals = frame_size;
        let off_spill = off_locals + n_locals * 8;
        let off_tags = off_spill + cap * 8;
        let off_call_args = (off_tags + cap * 4 + 7) & !7;
        let off_call_tags = off_call_args + call_cap * 8;
        let size = off_call_tags + call_cap * 4;
        let slot = match self.self_slot {
            Some(slot) => slot,
            None => {
                let slot = self.b.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    size as u32,
                    3,
                ));
                self.self_slot = Some(slot);
                slot
            }
        };
        let fp = self.b.ins().stack_addr(self.ptr_ty, slot, 0);
        let at = |b: &mut FunctionBuilder<'_>, ptr_ty: Type, off: i32| {
            b.ins().stack_addr(ptr_ty, slot, off)
        };
        let locals = at(self.b, self.ptr_ty, off_locals);
        let spill = at(self.b, self.ptr_ty, off_spill);
        let tags = at(self.b, self.ptr_ty, off_tags);
        let cargs = at(self.b, self.ptr_ty, off_call_args);
        let ctags = at(self.b, self.ptr_ty, off_call_tags);
        let ctx = self
            .b
            .ins()
            .load(self.ptr_ty, trusted, self.frame_ptr, OFF_CTX);
        let zero64 = self.b.ins().iconst(types::I64, 0);
        let zero32 = self.b.ins().iconst(types::I32, 0);
        self.b.ins().store(trusted, locals, fp, OFF_LOCALS);
        let nl = self.b.ins().iconst(types::I32, i64::from(n_locals));
        self.b.ins().store(trusted, nl, fp, OFF_N_LOCALS);
        self.b.ins().store(trusted, zero32, fp, OFF_ENTRY_PC);
        self.b.ins().store(trusted, zero64, fp, OFF_RET_BITS);
        self.b.ins().store(trusted, zero32, fp, OFF_RET_TAG);
        self.b.ins().store(trusted, zero32, fp, OFF_DEOPT_PC);
        self.b.ins().store(trusted, spill, fp, OFF_STACK_SPILL);
        self.b.ins().store(trusted, tags, fp, OFF_STACK_TAGS);
        self.b.ins().store(trusted, zero32, fp, OFF_STACK_LEN);
        let capv = self.b.ins().iconst(types::I32, i64::from(cap));
        self.b.ins().store(trusted, capv, fp, OFF_STACK_CAP);
        self.b.ins().store(trusted, ctx, fp, OFF_CTX);
        self.b.ins().store(trusted, cargs, fp, OFF_CALL_ARGS);
        self.b.ins().store(trusted, ctags, fp, OFF_CALL_TAGS);
        // The arguments bind the first locals (their lanes are the
        // parameters' own); every other local starts zeroed, as the
        // framed entries leave it.
        for slot_ix in 0..n_locals {
            let off = slot_ix * 8;
            match args.get(slot_ix as usize) {
                Some(&(v, _)) => {
                    self.b.ins().store(trusted, v, locals, off);
                }
                None => {
                    self.b.ins().store(trusted, zero64, locals, off);
                }
            }
        }
        let self_func = self.self_func.expect("checked by the caller");
        let call = self.call_native(self_func, &[fp]);
        let status = self.b.inst_results(call)[0];
        let exit = self.b.ins().iconst(self.ptr_ty, exit_addr as i64);
        self.call_out(sig, exit, &[self.frame_ptr]);

        let returned_b = self.b.create_block();
        let slow_b = self.b.create_block();
        let is_ret = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, status, JitStatus::Returned as i64);
        self.b.ins().brif(is_ret, returned_b, &[], slow_b, &[]);

        self.b.switch_to_block(returned_b);
        let v = self
            .b
            .ins()
            .load(Self::cl_ty(ret), trusted, fp, OFF_RET_BITS);
        self.b.ins().jump(join_b, &[v.into()]);

        // Deopted or raised: finished by the slow helper.
        self.b.switch_to_block(slow_b);
        let slow_sig = self.self_slow_sig();
        let slow = self.b.ins().iconst(self.ptr_ty, slow_addr as i64);
        let tokenv = self.b.ins().iconst(types::I64, i64::from(token));
        let tagv = self.b.ins().iconst(types::I64, Self::tag(ret));
        let call = self.call_out(slow_sig, slow, &[self.frame_ptr, fp, status, tokenv, tagv]);
        let cstatus = self.b.inst_results(call)[0];
        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, cstatus, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);
        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let boxed_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, cstatus, 1);
        self.b.ins().brif(is_raised, raised_b, &[], boxed_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);
        self.b.switch_to_block(ok_b);
        let v = self
            .b
            .ins()
            .load(Self::cl_ty(ret), trusted, self.frame_ptr, OFF_RET_BITS);
        self.b.ins().jump(join_b, &[v.into()]);

        self.b.switch_to_block(join_b);
        let v = self.b.block_params(join_b)[0];
        self.vstack.push((v, ret));
    }

    /// The direct leaf target of `token`, and where each of its
    /// parameters comes from, when this site's `argc` positional and `kwc`
    /// keyword values (keyword `j` binding slot `(perm >> 4j) & 0xF`) have
    /// the leaf's parameter lanes and every parameter they leave out has a
    /// default the leaf carries.
    fn leaf_for(&self, token: u32, argc: u8, kwc: u8, perm: u32) -> Option<(usize, Vec<LeafArg>)> {
        let ix = self
            .leaves
            .iter()
            .position(|l| l.token == token && !l.receiver)?;
        let leaf = &self.leaves[ix];
        let n = argc as usize + kwc as usize;
        let base = self.vstack.len().checked_sub(n)?;
        let mut from: Vec<Option<LeafArg>> = vec![None; leaf.params.len()];
        for j in 0..n {
            let slot = if j < argc as usize {
                j
            } else {
                ((perm >> (4 * (j - argc as usize))) & 0xF) as usize
            };
            let at = from.get_mut(slot)?;
            if at.is_some() || self.vstack[base + j].1 != leaf.params[slot] {
                return None;
            }
            *at = Some(LeafArg::Arg(j));
        }
        let from = from
            .iter()
            .zip(&leaf.defaults)
            .map(|(&f, &d)| f.or(d.map(LeafArg::Default)))
            .collect::<Option<Vec<_>>>()?;
        Some((ix, from))
    }

    /// Lower a direct call of a compiled scalar leaf (see [`LeafTarget`]):
    /// charge the activation through the self-call enter helper, fill the
    /// leaf's `JitFrame` on this function's native stack frame (the
    /// parameters from the call's values and the leaf's burned-in
    /// defaults, per `from`), call it, and release the charge. The leaf
    /// only computes, so when the enter helper declines or the leaf deopts
    /// (an overflow, a zero divisor), the ordinary call helper runs the
    /// call from the start.
    fn emit_call_leaf(
        &mut self,
        ix: usize,
        from: &[LeafArg],
        call: SiteCall,
        ret: JitType,
        pc: u32,
    ) {
        let (enter_addr, _, _) = runtime::self_call_helper_addrs().expect("checked by the engine");
        let n = call.argc as usize + call.kwc as usize;
        let base = self.vstack.len() - n;
        let args: Vec<(Value, JitType)> = self.vstack[base..].to_vec();
        self.vstack.truncate(base);
        self.writeback_locals(pc);
        self.store_call_site_pc(pc);

        let sig = self.self_sig();
        let enter = self.b.ins().iconst(self.ptr_ty, enter_addr as i64);
        let c = self.call_out(sig, enter, &[self.frame_ptr]);
        let declined = self.b.inst_results(c)[0];

        let direct_b = self.b.create_block();
        let generic_b = self.b.create_block();
        let join_b = self.b.create_block();
        self.b.append_block_param(join_b, Self::cl_ty(ret));
        let go = self.b.ins().icmp_imm(IntCC::Equal, declined, 0);
        self.b.ins().brif(go, direct_b, &[], generic_b, &[]);

        self.b.switch_to_block(direct_b);
        let mut params: Vec<Option<Value>> = Vec::with_capacity(from.len());
        for f in from {
            params.push(Some(match *f {
                LeafArg::Arg(j) => args[j].0,
                LeafArg::Default(bits) => self.b.ins().iconst(types::I64, bits as i64),
            }));
        }
        self.call_leaf_body(ix, &params, ret, join_b, generic_b);

        // Declined or deopted: the ordinary call, from the start.
        self.b.switch_to_block(generic_b);
        self.vstack.extend(args.iter().copied());
        self.emit_call_py(
            call.token, call.argc, call.kwc, call.perm, call.gaps, ret, pc,
        );
        let (v, _) = self.vstack.pop().expect("the call's result");
        self.b.ins().jump(join_b, &[v.into()]);

        self.b.switch_to_block(join_b);
        let v = self.b.block_params(join_b)[0];
        self.vstack.push((v, ret));
    }

    /// The direct method target of method token `token` (see
    /// [`LeafTarget::receiver`]), when this site's `argc` arguments have
    /// the method's parameter lanes and it expects a scalar result.
    fn method_leaf_for(&self, token: u32, argc: u8, ret: MethodRet) -> Option<usize> {
        if runtime::method_enter_helper_addr() == 0 || leaf_ret_lane(ret).is_none() {
            return None;
        }
        let ix = self
            .leaves
            .iter()
            .position(|l| l.token == token && l.receiver)?;
        let leaf = &self.leaves[ix];
        let n = argc as usize;
        let base = self.vstack.len().checked_sub(n)?;
        let lanes_ok = leaf.params.len() == n
            && self.vstack[base..]
                .iter()
                .zip(&leaf.params)
                .all(|(&(_, ty), &want)| ty == want);
        lanes_ok.then_some(ix)
    }

    /// Lower a guarded direct call of a compiled method (see
    /// [`LeafTarget::receiver`]). The site's guard (the receiver's class
    /// version, no instance attribute shadowing the name, the function's
    /// `__code__`) runs in line where the embedder published its layout,
    /// then the self-call enter helper charges the activation; a miss asks
    /// the method enter helper, which applies the guard exactly and charges
    /// in one call. The method's body then runs in its own `JitFrame` on
    /// this function's native stack frame, its receiver slot unread, and
    /// the exit helper releases the charge. The body only computes, so when
    /// the helpers decline (a guard miss, pending interpreter work, an
    /// observer, the recursion limit) or the body deopts, the method helper
    /// runs the call from the start, exactly as the site would without a
    /// direct target.
    fn emit_call_method_leaf(&mut self, ix: usize, token: u32, argc: u8, ret: MethodRet, pc: u32) {
        let lane = leaf_ret_lane(ret).expect("checked by method_leaf_for");
        let n = argc as usize;
        let base = self.vstack.len() - n;
        let args: Vec<(Value, JitType)> = self.vstack[base..].to_vec();
        self.vstack.truncate(base);
        let recv = self.pop();
        self.writeback_locals(pc);
        self.store_call_site_pc(pc);

        let direct_b = self.b.create_block();
        let generic_b = self.b.create_block();
        let join_b = self.b.create_block();
        self.b.append_block_param(join_b, Self::cl_ty(lane));

        if let Some(l) = runtime::obj_layout().copied() {
            let slow_b = self.b.create_block();
            self.inline_method_guard(&l, recv.0, token, false, slow_b);
            let (enter_addr, _, _) =
                runtime::self_call_helper_addrs().expect("checked by the engine");
            let sig = self.self_sig();
            let enter = self.b.ins().iconst(self.ptr_ty, enter_addr as i64);
            let c = self.call_out(sig, enter, &[self.frame_ptr]);
            let declined = self.b.inst_results(c)[0];
            let go = self.b.ins().icmp_imm(IntCC::Equal, declined, 0);
            self.b.ins().brif(go, direct_b, &[], generic_b, &[]);
            self.b.switch_to_block(slow_b);
        }
        let sig = self.list_helper_sig();
        let enter = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::method_enter_helper_addr() as i64);
        let tokenv = self.b.ins().iconst(types::I64, i64::from(token));
        let c = self.call_out(sig, enter, &[self.frame_ptr, recv.0, tokenv]);
        let declined = self.b.inst_results(c)[0];
        let go = self.b.ins().icmp_imm(IntCC::Equal, declined, 0);
        self.b.ins().brif(go, direct_b, &[], generic_b, &[]);

        self.b.switch_to_block(direct_b);
        let params: Vec<Option<Value>> = std::iter::once(None)
            .chain(args.iter().map(|&(v, _)| Some(v)))
            .collect();
        self.call_leaf_body(ix, &params, lane, join_b, generic_b);

        // Declined or deopted: the method helper, from the start.
        self.b.switch_to_block(generic_b);
        self.vstack.push(recv);
        self.vstack.extend(args.iter().copied());
        self.emit_call_method(token, argc, ret, pc);
        let (v, _) = self.vstack.pop().expect("the call's result");
        self.b.ins().jump(join_b, &[v.into()]);

        self.b.switch_to_block(join_b);
        let v = self.b.block_params(join_b)[0];
        self.vstack.push((v, lane));
    }

    /// The guard of method token `token` on the pinned receiver `pin`, in
    /// line (see [`runtime::ObjLayout::method_upd_shadow`]): an instance
    /// pin whose class still has the entry's version, whose values are
    /// split over its class's names (or empty) and too few to hold the
    /// method's name, and whose function still wears the entry's code.
    /// Anything else branches to `miss` (the method enter helper, which
    /// decides exactly). Returns the receiver's split values' block
    /// pointer (null for none) and its payload pointer.
    fn inline_method_guard(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        token: u32,
        gates: bool,
        miss: Block,
    ) -> (Value, Value) {
        if let Some(k) = self.own_var(pin) {
            return self.own_method_guard(l, k, pin, token, gates, miss);
        }
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        // The entry, armed with its function's code.
        let methods = self.b.ins().load(ptr, t, ctx, l.ctx_methods);
        let n = self.b.ins().load(types::I64, t, methods, l.methods_len);
        let out = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, n, i64::from(token));
        self.miss_if(out, miss);
        let mbuf = self.b.ins().load(ptr, t, methods, l.methods_buf);
        let e = self
            .b
            .ins()
            .iadd_imm(mbuf, i64::from(token) * i64::from(l.method_size));
        let code_at = self.b.ins().load(ptr, t, e, l.method_upd_code_at);
        let unarmed = self.b.ins().icmp_imm(IntCC::Equal, code_at, 0);
        // The pin.
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        let bad = self.b.ins().bor(unarmed, out);
        self.miss_if(bad, miss);
        // The function still wears the code, and the pin is an instance.
        let want = self.b.ins().load(ptr, t, e, l.method_upd_code);
        let code = self.b.ins().load(ptr, t, code_at, 0);
        let swapped = self.b.ins().icmp(IntCC::NotEqual, code, want);
        let buf = self.b.ins().load(ptr, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        let p = self.b.ins().iadd(buf, off);
        let ptag = self.b.ins().uload8(types::I32, t, p, l.pin_tag);
        let otag = self.b.ins().uload8(types::I32, t, p, l.pin_obj);
        let not_obj = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_obj_tag));
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        let bad = self.b.ins().bor(not_obj, not_inst);
        let bad = self.b.ins().bor(bad, swapped);
        self.miss_if(bad, miss);
        let inst = self.b.ins().load(ptr, t, p, l.pin_obj + 8);
        // Its class against the entry's version, and its values: split (no
        // published dict), not being written, and not shared between
        // threads.
        let ver = self.b.ins().load(types::I64, t, e, l.method_ver);
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let cver = self.b.ins().load(types::I64, t, cls, l.type_attr_version);
        let lazy = self.b.ins().load(ptr, t, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, t, flag, 0);
        let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, t, inst, l.inst_split_block);
        let stale = self.b.ins().icmp(IntCC::NotEqual, cver, ver);
        let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(stale, busy);
        let bad = self.b.ins().bor(bad, other);
        self.miss_if(bad, miss);
        // No values can't shadow the name; any must be over the class's
        // names and fewer than precede the name there.
        let hit = self.b.create_block();
        let values = self.b.create_block();
        self.b.ins().brif(block, values, &[], hit, &[]);
        self.b.switch_to_block(values);
        let keys = self.b.ins().load(ptr, t, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, t, cls, l.type_shared_keys);
        let len = self.b.ins().uload32(t, block, l.split_len);
        let shadow = self.b.ins().uload32(t, e, l.method_upd_shadow);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        let shadowed = self.b.ins().icmp(IntCC::UnsignedGreaterThan, len, shadow);
        let bad = self.b.ins().bor(foreign, shadowed);
        self.b.ins().brif(bad, miss, &[], hit, &[]);
        self.b.switch_to_block(hit);
        if gates {
            self.inline_call_gates(l, miss);
        }
        (block, inst)
    }

    /// [`Self::inline_method_guard`] on the `k`th own variable, whose class
    /// is checked, and the entry and the call's gates with it, once a loop
    /// (see [`OwnVar`]).
    fn own_method_guard(
        &mut self,
        l: &runtime::ObjLayout,
        k: usize,
        pin: Value,
        token: u32,
        gates: bool,
        miss: Block,
    ) -> (Value, Value) {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let inst = self.own_inst(l, k, pin, miss);
        self.own_fact(k, ReceiverGuard::Entry(token, gates), |s| {
            let ctx = s.b.ins().load(ptr, t, s.frame_ptr, OFF_CTX);
            let methods = s.b.ins().load(ptr, t, ctx, l.ctx_methods);
            let n = s.b.ins().load(types::I64, t, methods, l.methods_len);
            let out =
                s.b.ins()
                    .icmp_imm(IntCC::UnsignedLessThanOrEqual, n, i64::from(token));
            s.miss_if(out, miss);
            let e = s.method_entry(l, token);
            let code_at = s.b.ins().load(ptr, t, e, l.method_upd_code_at);
            let unarmed = s.b.ins().icmp_imm(IntCC::Equal, code_at, 0);
            s.miss_if(unarmed, miss);
            let want = s.b.ins().load(ptr, t, e, l.method_upd_code);
            let code = s.b.ins().load(ptr, t, code_at, 0);
            let swapped = s.b.ins().icmp(IntCC::NotEqual, code, want);
            let ver = s.b.ins().load(types::I64, t, e, l.method_ver);
            let cls = s.b.ins().load(ptr, t, inst, l.inst_class);
            let cver = s.b.ins().load(types::I64, t, cls, l.type_attr_version);
            let stale = s.b.ins().icmp(IntCC::NotEqual, cver, ver);
            let flag = s.b.ins().iconst(ptr, l.cells_unguarded as i64);
            let shared = s.b.ins().uload8(types::I64, t, flag, 0);
            let shared = s.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
            let bad = s.b.ins().bor(swapped, stale);
            let bad = s.b.ins().bor(bad, shared);
            s.miss_if(bad, miss);
            if gates {
                s.inline_call_gates(l, miss);
            }
        });
        // This instance's values, as `inline_method_guard` asks.
        let lazy = self.b.ins().load(ptr, t, inst, l.inst_dict_lazy);
        let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, t, inst, l.inst_split_block);
        let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
        self.miss_if(busy, miss);
        self.miss_if(lazy, miss);
        let hit = self.b.create_block();
        let values = self.b.create_block();
        self.b.ins().brif(block, values, &[], hit, &[]);
        self.b.switch_to_block(values);
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let keys = self.b.ins().load(ptr, t, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, t, cls, l.type_shared_keys);
        let len = self.b.ins().uload32(t, block, l.split_len);
        let e = self.method_entry(l, token);
        let shadow = self.b.ins().uload32(t, e, l.method_upd_shadow);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        self.miss_if(foreign, miss);
        let shadowed = self.b.ins().icmp(IntCC::UnsignedGreaterThan, len, shadow);
        self.b.ins().brif(shadowed, miss, &[], hit, &[]);
        self.b.switch_to_block(hit);
        (block, inst)
    }

    /// The address of method token `token`'s entry (in range).
    fn method_entry(&mut self, l: &runtime::ObjLayout, token: u32) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        let methods = self.b.ins().load(ptr, t, ctx, l.ctx_methods);
        let buf = self.b.ins().load(ptr, t, methods, l.methods_buf);
        self.b
            .ins()
            .iadd_imm(buf, i64::from(token) * i64::from(l.method_size))
    }

    /// The in-line body of method token `token` (see
    /// `engine::InlineMethod::of`) for this site (its call at `pc`), when
    /// the embedder published its object layout and offers one for these
    /// argument lanes whose result is the scalar the site expects, and
    /// every local the body reads is a parameter or was stored first.
    fn inline_body_for(
        &mut self,
        token: u32,
        argc: u8,
        ret: MethodRet,
        pc: u32,
    ) -> Option<InlineMethod> {
        if token & runtime::METHOD_NATIVE != 0 || runtime::obj_layout().is_none() {
            return None;
        }
        let lane = match ret {
            MethodRet::None => None,
            _ => Some(leaf_ret_lane(ret)?),
        };
        let n = argc as usize;
        let base = self.vstack.len().checked_sub(n)?;
        if self.vstack.get(base.checked_sub(1)?)?.1 != JitType::Obj {
            return None;
        }
        let lanes: Vec<JitType> = self.vstack[base..].iter().map(|&(_, t)| t).collect();
        if !lanes.iter().all(|t| {
            matches!(
                t,
                JitType::Int | JitType::Float | JitType::Bool | JitType::Obj
            )
        }) {
            return None;
        }
        let lookup = self.inline_method.as_mut()?;
        let body = lookup(token, &lanes, pc)?;
        if body.ret != lane
            || body.params != lanes
            || body.field_at.contains(&FieldAt::Unknown)
            || (body
                .field_at
                .iter()
                .any(|a| matches!(a, FieldAt::Slot { .. }))
                && !runtime::obj_layout().is_some_and(|l| l.slots_ok))
        {
            return None;
        }
        Some(body)
    }

    /// Lower a guarded method call whose body runs in line (see
    /// `engine::InlineMethod`): the site's guard as for a direct method
    /// call, the gates a call checks (no observer or pending interpreter
    /// work, room under the recursion limit), each object argument's class
    /// version, then the body's operations on its receivers' fields and the
    /// call's arguments. The body does nothing observable, so any miss (a
    /// guard, a field of another lane or position, an overflow, a zero
    /// divisor) runs the call through the method helper from the start.
    fn emit_call_method_inline(
        &mut self,
        body: &InlineMethod,
        token: u32,
        argc: u8,
        ret: MethodRet,
        pc: u32,
    ) {
        let l = *runtime::obj_layout().expect("checked by inline_body_for");
        let n = argc as usize;
        let base = self.vstack.len() - n;
        let args: Vec<(Value, JitType)> = self.vstack[base..].to_vec();
        self.vstack.truncate(base);
        let recv = self.pop();

        let generic_b = self.b.create_block();
        let join_b = self.b.create_block();
        if let Some(lane) = body.ret {
            self.b.append_block_param(join_b, Self::cl_ty(lane));
        }
        let mut locals = vec![recv];
        locals.extend(args.iter().copied());
        let bases = self.receiver_bases(body, &l, &locals, Some(token), generic_b);
        self.emit_inline_body(body, &l, recv, &args, &bases, generic_b, join_b, pc);

        // A miss: the method helper, from the start.
        self.b.switch_to_block(generic_b);
        self.vstack.push(recv);
        self.vstack.extend(args.iter().copied());
        self.emit_call_method(token, argc, ret, pc);
        if let Some(lane) = body.ret {
            let (v, _) = self.pop();
            self.b.ins().jump(join_b, &[v.into()]);
            self.b.switch_to_block(join_b);
            let v = self.b.block_params(join_b)[0];
            self.vstack.push((v, lane));
        } else {
            self.b.ins().jump(join_b, &[]);
            self.b.switch_to_block(join_b);
        }
    }

    /// Where each object among `locals` (an in-line body's parameters, from
    /// `self`) keeps the fields the body uses, once its class is checked:
    /// `self`'s by the guard of method `token`, an argument's by its
    /// version. A miss branches to `generic_b`.
    fn receiver_bases(
        &mut self,
        body: &InlineMethod,
        l: &runtime::ObjLayout,
        locals: &[(Value, JitType)],
        token: Option<u32>,
        generic_b: Block,
    ) -> Vec<(Option<Value>, Option<Value>)> {
        // Where each receiver keeps the fields the body reads: `self`'s
        // once the method's guard has passed, an object argument's once
        // its class is checked.
        let mut bases: Vec<(Option<Value>, Option<Value>)> = vec![(None, None); locals.len()];
        for (r, &(pin, _)) in locals.iter().enumerate() {
            let fields =
                || (0..body.field_recv.len()).filter(|&k| body.field_recv[k] as usize == r);
            let at = fields().fold(FieldsAt::Nowhere, |at, k| {
                let here = match body.field_at[k] {
                    FieldAt::Slot { layout, .. } => FieldsAt::Slots(layout),
                    _ => FieldsAt::Split,
                };
                if at == FieldsAt::Nowhere || at == here {
                    here
                } else {
                    FieldsAt::Mixed
                }
            });
            let token = token.filter(|_| r == 0);
            if token.is_none() && at == FieldsAt::Nowhere {
                continue;
            }
            let stores = fields().any(|k| body.field_store[k]);
            let guard = match token {
                Some(token) => ReceiverGuard::Method(token),
                None => ReceiverGuard::Class(body.recv_ver[r]),
            };
            let kept = self
                .local_of
                .get(&pin)
                .copied()
                .filter(|_| at != FieldsAt::Mixed)
                .and_then(|slot| self.kept_receiver(ReceiverKey { slot, guard, at }));
            let own = self.own_var(pin).is_some();
            let have = kept.map(|base| {
                let done = self.b.use_var(base);
                let check = self.b.create_block();
                let have = self.b.create_block();
                if !own {
                    self.b.set_cold_block(check);
                }
                self.b.ins().brif(done, have, &[], check, &[]);
                self.b.switch_to_block(check);
                have
            });
            let (inst, block) = match guard {
                ReceiverGuard::Method(token) => {
                    let (block, inst) = self.inline_method_guard(l, pin, token, true, generic_b);
                    (inst, Some(block))
                }
                ReceiverGuard::Class(ver) => (self.inline_arg_guard(l, pin, ver, generic_b), None),
                ReceiverGuard::Entry(..) => unreachable!("an own variable's alone"),
            };
            let exclusive = stores || kept.is_some();
            let mut base = self.instance_fields(l, inst, at, block, exclusive, generic_b);
            if let (Some(var), Some(have)) = (kept, have) {
                self.b.def_var(var, base);
                self.b.ins().jump(have, &[]);
                self.b.switch_to_block(have);
                base = self.b.use_var(var);
            }
            bases[r] = match at {
                FieldsAt::Nowhere => (None, None),
                FieldsAt::Split => (Some(base), None),
                FieldsAt::Slots(_) => (None, Some(base)),
                FieldsAt::Mixed => {
                    let layout = fields().find_map(|k| match body.field_at[k] {
                        FieldAt::Slot { layout, .. } => Some(layout),
                        _ => None,
                    });
                    let slots = FieldsAt::Slots(layout.expect("a mixed receiver's slots"));
                    let slots = self.instance_fields(l, inst, slots, None, stores, generic_b);
                    (Some(base), Some(slots))
                }
            };
        }
        bases
    }

    /// The in-line body of the function a plain call site calls (see
    /// `engine::InlineMethod::of_function`), and the value each of its
    /// parameters takes, when the site passes a scalar or an object for
    /// every one and the embedder offers a body for their lanes whose
    /// result is what the site expects.
    fn inline_callee_for(
        &mut self,
        call: SiteCall,
        ret: JitType,
        pc: u32,
    ) -> Option<(InlineMethod, Vec<(Value, JitType)>)> {
        runtime::obj_layout()?;
        let n = call.argc as usize + call.kwc as usize;
        let base = self.vstack.len().checked_sub(n)?;
        let mut params: Vec<Option<(Value, JitType)>> = vec![None; n];
        for (j, &(v, lane)) in self.vstack[base..].iter().enumerate() {
            let slot = match j.checked_sub(call.argc as usize) {
                None => j,
                Some(k) => ((call.perm >> (4 * k)) & 0xF) as usize,
            };
            if !matches!(
                lane,
                JitType::Int | JitType::Float | JitType::Bool | JitType::Obj
            ) {
                return None;
            }
            // (Two values for one slot leave another without.)
            *params.get_mut(slot)? = Some((v, lane));
        }
        let mut params = params.into_iter().collect::<Option<Vec<_>>>()?;
        if params.is_empty() {
            return None;
        }
        let lanes: Vec<JitType> = params.iter().map(|p| p.1).collect();
        let lookup = self.inline_method.as_mut()?;
        let body = lookup(call.token | runtime::INLINE_CALLEE, &lanes, pc)?;
        if body.ret.unwrap_or(JitType::Obj) != ret || body.params.len() != n + body.defaults.len() {
            return None;
        }
        for (j, &bits) in body.defaults.iter().enumerate() {
            let lane = body.params[n + j];
            let v = match lane {
                JitType::Float => self.b.ins().f64const(f64::from_bits(bits)),
                JitType::Bool => self.b.ins().iconst(types::I8, bits as i64),
                _ => self.b.ins().iconst(types::I64, bits as i64),
            };
            params.push((v, lane));
        }
        params
            .iter()
            .map(|p| p.1)
            .eq(body.params.iter().copied())
            .then_some((body, params))
    }

    /// Lower a plain call whose body runs in line: the gates a call checks
    /// (once a loop, as a kept receiver's guard), then the body over the
    /// call's values. The function's identity and code are the frame's own
    /// guards, as for any burned-in callee. The body's stores come last, so
    /// any miss (an overflow, a zero divisor, an object of another class)
    /// makes the ordinary call, from the start.
    fn emit_call_py_inline(
        &mut self,
        body: &InlineMethod,
        params: &[(Value, JitType)],
        call: SiteCall,
        ret: JitType,
        pc: u32,
    ) {
        let l = *runtime::obj_layout().expect("checked by inline_callee_for");
        let n = call.argc as usize + call.kwc as usize;
        let base = self.vstack.len() - n;
        let args = self.vstack.split_off(base);
        let generic_b = self.b.create_block();
        let join_b = self.b.create_block();
        self.b.append_block_param(join_b, Self::cl_ty(ret));

        // (No local holds what this key names: only what forgets every
        // receiver forgets it.)
        let gates = ReceiverKey {
            slot: u32::MAX,
            guard: ReceiverGuard::Method(u32::MAX),
            at: FieldsAt::Nowhere,
        };
        if let Some(passed) = self.kept_receiver(gates) {
            let done = self.b.use_var(passed);
            let check = self.b.create_block();
            let go = self.b.create_block();
            self.b.set_cold_block(check);
            self.b.ins().brif(done, go, &[], check, &[]);
            self.b.switch_to_block(check);
            self.inline_call_gates(&l, generic_b);
            let one = self.b.ins().iconst(self.ptr_ty, 1);
            self.b.def_var(passed, one);
            self.b.ins().jump(go, &[]);
            self.b.switch_to_block(go);
        } else {
            self.inline_call_gates(&l, generic_b);
        }
        let bases = self.receiver_bases(body, &l, params, None, generic_b);
        let body_b = match body.ret {
            Some(_) => join_b,
            None => self.b.create_block(),
        };
        self.emit_inline_body(
            body,
            &l,
            params[0],
            &params[1..],
            &bases,
            generic_b,
            body_b,
            pc,
        );
        if body.ret.is_none() {
            self.b.switch_to_block(body_b);
            let none = self.b.ins().iconst(types::I64, -1);
            self.b.ins().jump(join_b, &[none.into()]);
        }

        // A miss: the ordinary call, from the start.
        self.b.switch_to_block(generic_b);
        self.vstack.extend(args);
        self.emit_call_py(
            call.token, call.argc, call.kwc, call.perm, call.gaps, ret, pc,
        );
        let (v, _) = self.pop();
        self.b.ins().jump(join_b, &[v.into()]);
        self.b.switch_to_block(join_b);
        let v = self.b.block_params(join_b)[0];
        self.vstack.push((v, ret));
    }

    /// The operations of an in-line body, from the current block: local 0
    /// is `recv`, the locals after it `args`, and `bases` where each
    /// receiver keeps its fields. A result goes to `join_b`, a miss to
    /// `generic_b`.
    #[allow(clippy::too_many_arguments)]
    fn emit_inline_body(
        &mut self,
        body: &InlineMethod,
        l: &runtime::ObjLayout,
        recv: (Value, JitType),
        args: &[(Value, JitType)],
        bases: &[(Option<Value>, Option<Value>)],
        generic_b: Block,
        join_b: Block,
        pc: u32,
    ) {
        let outer = std::mem::take(&mut self.vstack);
        let outer_miss = self.miss_redirect.replace(generic_b);
        // The locals the body assigns are variables; the others are the
        // call's arguments.
        let mut vars: Vec<Option<Variable>> = vec![None; body.locals.len()];
        for &s in &body.assigned {
            let lane = body.locals[s as usize].expect("an assigned local's lane");
            let var = self.b.declare_var(Self::cl_ty(lane));
            let given = match (s as usize).checked_sub(1) {
                None => Some(recv),
                Some(j) => args.get(j).copied(),
            };
            if let Some((v, _)) = given {
                self.b.def_var(var, v);
            }
            vars[s as usize] = Some(var);
        }
        let blocks: Vec<Block> = body.blocks.iter().map(|_| self.b.create_block()).collect();
        for (ib, &cb) in body.blocks.iter().zip(&blocks) {
            for &lane in &ib.entry {
                self.b.append_block_param(cb, Self::cl_ty(lane));
            }
        }
        self.b.ins().jump(blocks[0], &[]);
        for (ib, &cb) in body.blocks.iter().zip(&blocks) {
            self.b.switch_to_block(cb);
            let given = self.b.block_params(cb).to_vec();
            self.vstack
                .extend(given.into_iter().zip(ib.entry.iter().copied()));
            let mut writes: Vec<InlineWrite> = Vec::new();
            // The fields this block stored, by parameter and name.
            let mut stored: Vec<(u32, &str, Value, JitType)> = Vec::new();
            for &op in &ib.ops {
                match op {
                    TOp::LoadLocal(s) => {
                        let v = match (vars[s as usize], s) {
                            (Some(var), _) => {
                                let lane = body.locals[s as usize].expect("an assigned local");
                                (self.b.use_var(var), lane)
                            }
                            (None, 0) => recv,
                            (None, _) => args[s as usize - 1],
                        };
                        self.vstack.push(v);
                    }
                    TOp::StoreLocal(s) => {
                        let (v, _) = self.pop();
                        self.b
                            .def_var(vars[s as usize].expect("an assigned local"), v);
                    }
                    TOp::AttrGet { site, out } => {
                        self.pop();
                        let k = site as usize;
                        let (r, name) = (body.field_recv[k], body.field_names[k].as_str());
                        if let Some(&(.., v, lane)) =
                            stored.iter().rev().find(|w| (w.0, w.1) == (r, name))
                        {
                            if lane != out {
                                // (An `int` stored over a `float`, read
                                // back as one.)
                                let miss = self.b.ins().iconst(types::I64, 1);
                                self.miss_if(miss, generic_b);
                            }
                            self.vstack.push((v, lane));
                            continue;
                        }
                        let at =
                            self.inline_field_at(l, bases[r as usize], body.field_at[k], generic_b);
                        let v = self.inline_field_value(l, at, out, generic_b);
                        self.vstack.push((v, out));
                    }
                    TOp::AttrSet { site } => {
                        self.pop();
                        let (val, lane) = self.pop();
                        let k = site as usize;
                        let r = body.field_recv[k];
                        let at =
                            self.inline_field_at(l, bases[r as usize], body.field_at[k], generic_b);
                        self.scalar_there(l, at, generic_b);
                        writes.push(InlineWrite::Scalar { at, val, lane });
                        stored.push((r, body.field_names[k].as_str(), val, lane));
                    }
                    TOp::ListGet { elem } => {
                        let (idx, _) = self.pop();
                        let (list, _) = self.pop();
                        let (items, len) = self.list_header(l, list, generic_b, true);
                        let at = self.list_elem(items, len, idx, generic_b);
                        let v = self.inline_field_value(l, at, elem, generic_b);
                        self.vstack.push((v, elem));
                    }
                    TOp::ListSet => {
                        let (idx, _) = self.pop();
                        let (list, _) = self.pop();
                        let (val, lane) = self.pop();
                        let (items, len) = self.list_header(l, list, generic_b, false);
                        let at = self.list_elem(items, len, idx, generic_b);
                        self.scalar_there(l, at, generic_b);
                        writes.push(InlineWrite::Scalar { at, val, lane });
                    }
                    TOp::BufGet { kind, .. } => {
                        let (idx, _) = self.pop();
                        let (at, _) = self.pop();
                        let (items, len) = self.buf_items_at(at, kind, generic_b);
                        let i = self.seq_index(len, idx, generic_b);
                        let v = self.buf_item(items, i, kind, generic_b);
                        self.vstack.push((v, kind.elem()));
                    }
                    TOp::BufSet { kind, .. } => {
                        let (idx, _) = self.pop();
                        let (at, _) = self.pop();
                        let (val, lane) = self.pop();
                        let (items, len) = self.buf_items_at(at, kind, generic_b);
                        let i = self.seq_index(len, idx, generic_b);
                        let at = self.buf_store_at(items, i, val, kind, generic_b);
                        writes.push(InlineWrite::Item {
                            at,
                            val,
                            lane,
                            kind,
                        });
                    }
                    op => self.emit_stmt(TStmt { pc, op }),
                }
            }
            // Nothing from here on can miss (see `InlineMethod::of`): the
            // block's stores, then its end.
            let top = matches!(ib.term, InlineTerm::Return | InlineTerm::Branch { .. })
                .then(|| self.pop());
            let cond = match (ib.term, top) {
                (InlineTerm::Branch { .. }, Some((v, lane))) => Some(self.truth(v, lane)),
                _ => None,
            };
            for w in writes {
                match w {
                    InlineWrite::Scalar { at, val, lane } => self.put_scalar(l, at, val, lane),
                    InlineWrite::Item {
                        at,
                        val,
                        lane,
                        kind,
                    } => self.buf_put(at, val, lane, kind),
                }
            }
            match ib.term {
                InlineTerm::Return => {
                    let (v, _) = top.expect("a returned value");
                    self.b.ins().jump(join_b, &[v.into()]);
                }
                InlineTerm::ReturnNone => {
                    self.b.ins().jump(join_b, &[]);
                }
                InlineTerm::Jump(t) => {
                    let rest = self.block_args();
                    self.b.ins().jump(blocks[t], &rest);
                }
                InlineTerm::Branch { yes, no } => {
                    let cond = cond.expect("a branch's condition");
                    let rest = self.block_args();
                    self.b
                        .ins()
                        .brif(cond, blocks[yes], &rest, blocks[no], &rest);
                }
                InlineTerm::Restart => {
                    self.b.ins().jump(generic_b, &[]);
                }
            }
            self.vstack.clear();
        }
        self.miss_redirect = outer_miss;
        self.vstack = outer;
    }

    /// The variable that keeps the receiver `key` names, if there's one
    /// for it or one to spare.
    fn kept_receiver(&mut self, key: ReceiverKey) -> Option<Variable> {
        let at = |want: Option<ReceiverKey>, all: &[KeptReceiver]| {
            all.iter().position(|k| k.key == want)
        };
        let k = at(Some(key), &self.kept_receivers).or_else(|| at(None, &self.kept_receivers))?;
        self.kept_receivers[k].key = Some(key);
        Some(self.kept_receivers[k].base)
    }

    /// The address of the field at `at` of a receiver whose split values
    /// and member slots are `base`'s.
    fn inline_field_at(
        &mut self,
        l: &runtime::ObjLayout,
        base: (Option<Value>, Option<Value>),
        at: FieldAt,
        miss: Block,
    ) -> Value {
        match at {
            FieldAt::Split(idx) => {
                let t = MemFlags::trusted();
                let fields = base.0.expect("guarded above");
                let len = self
                    .b
                    .ins()
                    .uload32(t, fields, l.split_len - l.split_values);
                let absent =
                    self.b
                        .ins()
                        .icmp_imm(IntCC::UnsignedLessThanOrEqual, len, i64::from(idx));
                self.miss_if(absent, miss);
                self.b.ins().iadd_imm(fields, i64::from(idx) * 16)
            }
            FieldAt::Slot { idx, .. } => {
                let vals = base.1.expect("guarded above");
                self.b.ins().iadd_imm(vals, i64::from(idx) * 16)
            }
            FieldAt::Unknown => unreachable!("checked by inline_body_for"),
        }
    }

    /// The value at `at` (a field, or a list's item) in the lane `lane`:
    /// the scalar, a list's payload pointer, or, for another container,
    /// `at` itself. A value of another type branches to `miss`.
    fn inline_field_value(
        &mut self,
        l: &runtime::ObjLayout,
        at: Value,
        lane: JitType,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let (want, off, ty) = match Self::lane_tag(l, lane) {
            Some(tag) => tag,
            None if lane.is_list() => (l.tag_list, 8, self.ptr_ty),
            None => return at,
        };
        let tag = self.b.ins().uload8(types::I32, t, at, 0);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, tag, i64::from(want));
        self.miss_if(other, miss);
        if ty == types::I8 {
            self.b.ins().uload8(types::I64, t, at, off)
        } else {
            self.b.ins().load(ty, t, at, off)
        }
    }

    /// The items and their count of the list whose payload is `list`: not
    /// being written, or, unless `read`, not borrowed at all. (The caller
    /// checks that cells are unshared.)
    fn list_header(
        &mut self,
        l: &runtime::ObjLayout,
        list: Value,
        miss: Block,
        read: bool,
    ) -> (Value, Value) {
        let t = MemFlags::trusted();
        let borrow = self.b.ins().sload32(t, list, l.list_borrow);
        let cc = if read {
            IntCC::SignedLessThan
        } else {
            IntCC::NotEqual
        };
        let busy = self.b.ins().icmp_imm(cc, borrow, 0);
        self.miss_if(busy, miss);
        let items = self.b.ins().load(self.ptr_ty, t, list, l.list_ptr);
        let len = self.b.ins().load(types::I64, t, list, l.list_len);
        (items, len)
    }

    /// The items and their count of the container whose value is at `at`,
    /// holding them as `kind`; another kind branches to `miss`.
    fn buf_items_at(&mut self, at: Value, kind: BufKind, miss: Block) -> (Value, Value) {
        let sig = self.list_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::buf_items_helper_addr() as i64);
        let kindv = kind.code() | runtime::BUF_AT_ADDRESS;
        let kindv = self.b.ins().iconst(types::I64, kindv);
        let call = self.call_pure(sig, helper, &[self.frame_ptr, at, kindv]);
        let items = self.b.inst_results(call)[0];
        let none = self.b.ins().icmp_imm(IntCC::Equal, items, 0);
        self.miss_if(none, miss);
        let len = self.b.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.frame_ptr,
            OFF_RET_BITS,
        );
        (items, len)
    }

    /// Branch to `miss` unless the value at `at` is a number, a `bool` or
    /// `None`: one a scalar can replace with nothing to release.
    fn scalar_there(&mut self, l: &runtime::ObjLayout, at: Value, miss: Block) {
        let old = self.b.ins().uload8(types::I64, MemFlags::trusted(), at, 0);
        let one = self.b.ins().iconst(types::I64, 1);
        let bit = self.b.ins().ishl(one, old);
        let scalars = (1i64 << l.tag_int)
            | (1i64 << l.tag_float)
            | (1i64 << l.tag_bool)
            | (1i64 << l.tag_none);
        let m = self.b.ins().band_imm(bit, scalars);
        let heap = self.b.ins().icmp_imm(IntCC::Equal, m, 0);
        self.miss_if(heap, miss);
    }

    /// Store the scalar `val` of `lane` at `at`, over what
    /// [`Self::scalar_there`] passed.
    fn put_scalar(&mut self, l: &runtime::ObjLayout, at: Value, val: Value, lane: JitType) {
        let t = MemFlags::trusted();
        let (tag, off, _) = Self::lane_tag(l, lane).expect("scalar lane");
        let v = if lane == JitType::Bool {
            self.b.ins().ireduce(types::I8, val)
        } else {
            val
        };
        let tagv = self.b.ins().iconst(types::I8, i64::from(tag));
        self.b.ins().store(t, tagv, at, 0);
        self.b.ins().store(t, v, at, off);
    }

    /// An in-line body's object argument `pin`, in line: an instance pin
    /// whose class has version `ver`, with cells unshared. Returns its
    /// payload pointer; anything else branches to `miss`.
    fn inline_arg_guard(
        &mut self,
        l: &runtime::ObjLayout,
        pin: Value,
        ver: u64,
        miss: Block,
    ) -> Value {
        if let Some(k) = self.own_var(pin) {
            let inst = self.own_inst(l, k, pin, miss);
            self.own_fact(k, ReceiverGuard::Class(ver), |s| {
                s.class_guard(l, inst, ver, miss);
            });
            return inst;
        }
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        let n = self.b.ins().load(types::I64, t, ctx, l.ctx_pins_len);
        let out = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, pin, n);
        self.miss_if(out, miss);
        let buf = self.b.ins().load(ptr, t, ctx, l.ctx_pins_ptr);
        let off = self.b.ins().imul_imm(pin, i64::from(l.pin_size));
        let p = self.b.ins().iadd(buf, off);
        let ptag = self.b.ins().uload8(types::I32, t, p, l.pin_tag);
        let otag = self.b.ins().uload8(types::I32, t, p, l.pin_obj);
        let not_obj = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, ptag, i64::from(l.pin_obj_tag));
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        let bad = self.b.ins().bor(not_obj, not_inst);
        self.miss_if(bad, miss);
        let inst = self.b.ins().load(ptr, t, p, l.pin_obj + 8);
        self.class_guard(l, inst, ver, miss);
        inst
    }

    /// The instance `inst` (its payload pointer) is of the class whose
    /// attribute version is `ver`, and cells aren't shared between
    /// threads. Anything else branches to `miss`.
    fn class_guard(&mut self, l: &runtime::ObjLayout, inst: Value, ver: u64, miss: Block) {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let cver = self.b.ins().load(types::I64, t, cls, l.type_attr_version);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, t, flag, 0);
        let want = self.b.ins().iconst(types::I64, ver as i64);
        let stale = self.b.ins().icmp(IntCC::NotEqual, cver, want);
        let shared = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
        let bad = self.b.ins().bor(stale, shared);
        self.miss_if(bad, miss);
    }

    /// The split values of the instance at `inst` (its payload pointer,
    /// its class checked): unpublished, not being written, and over its
    /// class's names. Returns the block pointer; anything else (no values
    /// included) branches to `miss`.
    fn inline_split_values(
        &mut self,
        l: &runtime::ObjLayout,
        inst: Value,
        exclusive: bool,
        miss: Block,
    ) -> Value {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let lazy = self.b.ins().load(ptr, t, inst, l.inst_dict_lazy);
        self.miss_if(lazy, miss);
        let borrow = self.b.ins().sload32(t, inst, l.inst_split_borrow);
        let held = if exclusive {
            IntCC::NotEqual
        } else {
            IntCC::SignedLessThan
        };
        let busy = self.b.ins().icmp_imm(held, borrow, 0);
        self.miss_if(busy, miss);
        let block = self.b.ins().load(ptr, t, inst, l.inst_split_block);
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        self.miss_if(empty, miss);
        let cls = self.b.ins().load(ptr, t, inst, l.inst_class);
        let keys = self.b.ins().load(ptr, t, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, t, cls, l.type_shared_keys);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        self.miss_if(foreign, miss);
        block
    }

    /// The member slots of the instance at `inst` (its payload pointer),
    /// as the embedder lays them out (see
    /// [`runtime::ObjLayout::inst_slots`]): their values' pointer, and
    /// whether they're unusable here (borrowed for a write, or at all when
    /// not `read`, or not laid out over the layout whose address is
    /// `layout`). The caller checks that cells are unshared.
    fn laid_out_slots(
        &mut self,
        l: &runtime::ObjLayout,
        inst: Value,
        layout: Value,
        read: bool,
    ) -> (Value, Value) {
        let t = MemFlags::trusted();
        let borrow = self.b.ins().sload32(t, inst, l.inst_slots_borrow);
        let word = self.b.ins().load(self.ptr_ty, t, inst, l.inst_slots);
        let form = self.b.ins().band_imm(word, 7);
        let names = self.b.ins().load(self.ptr_ty, t, word, 0);
        let vals = self.b.ins().iadd_imm(word, i64::from(l.slots_values));
        let busy = if read {
            self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0)
        } else {
            self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0)
        };
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, form, 0);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, names, layout);
        let bad = self.b.ins().bor(busy, other);
        let bad = self.b.ins().bor(bad, foreign);
        (vals, bad)
    }

    /// The checks a call makes before its body runs that an in-line body
    /// still needs: no observer that must see the call and no pending
    /// interpreter work (the gate words read zero), and a call depth under
    /// the recursion limit. Anything else branches to `miss`.
    fn inline_call_gates(&mut self, l: &runtime::ObjLayout, miss: Block) {
        let t = MemFlags::trusted();
        let ptr = self.ptr_ty;
        let observers = self.b.ins().iconst(ptr, l.observers as i64);
        let observers = self.b.ins().load(types::I64, t, observers, 0);
        let hot = self.b.ins().iconst(ptr, l.hot_gates as i64);
        let hot = self.b.ins().uload32(t, hot, 0);
        let gates = self.b.ins().bor(observers, hot);
        let ctx = self.b.ins().load(ptr, t, self.frame_ptr, OFF_CTX);
        let cell = self.b.ins().load(ptr, t, ctx, l.ctx_depth_cell);
        let depth = self.b.ins().load(types::I64, t, cell, 0);
        let limit = self.b.ins().iconst(ptr, l.recursion_limit as i64);
        let limit = self.b.ins().load(types::I64, t, limit, 0);
        let deep = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, depth, limit);
        let gated = self.b.ins().icmp_imm(IntCC::NotEqual, gates, 0);
        let bad = self.b.ins().bor(gated, deep);
        self.miss_if(bad, miss);
    }

    /// Run the charged leaf `ix` in a `JitFrame` laid out in a stack slot
    /// of this function, its locals bound to `params` (a `None`, and every
    /// local past them, starts zeroed), then release the charge through the
    /// self-call exit helper. A returned body jumps to `join` with its
    /// `ret`-lane result; anything else to `fallback`.
    fn call_leaf_body(
        &mut self,
        ix: usize,
        params: &[Option<Value>],
        ret: JitType,
        join: Block,
        fallback: Block,
    ) {
        let trusted = MemFlags::trusted();
        let (_, exit_addr, _) = runtime::self_call_helper_addrs().expect("checked by the engine");
        let leaf = &self.leaves[ix];
        let (func, n_locals, cap) = (
            leaf.func,
            leaf.n_locals.max(1) as i32,
            leaf.max_stack as i32 + 1,
        );
        let frame_size = core::mem::size_of::<JitFrame>() as i32;
        let off_locals = frame_size;
        let off_spill = off_locals + n_locals * 8;
        let off_tags = off_spill + cap * 8;
        let size = off_tags + cap * 4;
        let slot = self.b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size as u32,
            3,
        ));
        let fp = self.b.ins().stack_addr(self.ptr_ty, slot, 0);
        let locals = self.b.ins().stack_addr(self.ptr_ty, slot, off_locals);
        let spill = self.b.ins().stack_addr(self.ptr_ty, slot, off_spill);
        let tags = self.b.ins().stack_addr(self.ptr_ty, slot, off_tags);
        let null = self.b.ins().iconst(self.ptr_ty, 0);
        let zero64 = self.b.ins().iconst(types::I64, 0);
        let zero32 = self.b.ins().iconst(types::I32, 0);
        self.b.ins().store(trusted, locals, fp, OFF_LOCALS);
        let nl = self.b.ins().iconst(types::I32, i64::from(n_locals));
        self.b.ins().store(trusted, nl, fp, OFF_N_LOCALS);
        self.b.ins().store(trusted, zero32, fp, OFF_ENTRY_PC);
        self.b.ins().store(trusted, zero64, fp, OFF_RET_BITS);
        self.b.ins().store(trusted, zero32, fp, OFF_RET_TAG);
        self.b.ins().store(trusted, zero32, fp, OFF_DEOPT_PC);
        self.b.ins().store(trusted, spill, fp, OFF_STACK_SPILL);
        self.b.ins().store(trusted, tags, fp, OFF_STACK_TAGS);
        self.b.ins().store(trusted, zero32, fp, OFF_STACK_LEN);
        let capv = self.b.ins().iconst(types::I32, i64::from(cap));
        self.b.ins().store(trusted, capv, fp, OFF_STACK_CAP);
        // A scalar leaf reads no embedder context and marshals no calls.
        self.b.ins().store(trusted, null, fp, OFF_CTX);
        self.b.ins().store(trusted, null, fp, OFF_CALL_ARGS);
        self.b.ins().store(trusted, null, fp, OFF_CALL_TAGS);
        for slot_ix in 0..n_locals {
            let v = params
                .get(slot_ix as usize)
                .copied()
                .flatten()
                .unwrap_or(zero64);
            self.b.ins().store(trusted, v, locals, slot_ix * 8);
        }
        let sig = self.self_sig();
        let c = self.call_native(func, &[fp]);
        let status = self.b.inst_results(c)[0];
        let exit = self.b.ins().iconst(self.ptr_ty, exit_addr as i64);
        self.call_out(sig, exit, &[self.frame_ptr]);
        let returned_b = self.b.create_block();
        let is_ret = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, status, JitStatus::Returned as i64);
        self.b.ins().brif(is_ret, returned_b, &[], fallback, &[]);
        self.b.switch_to_block(returned_b);
        let v = self
            .b
            .ins()
            .load(Self::cl_ty(ret), trusted, fp, OFF_RET_BITS);
        self.b.ins().jump(join, &[v.into()]);
    }

    /// The `(frame) -> i64` signature of the self-call enter/exit
    /// helpers (lazy).
    fn self_sig(&mut self) -> SigRef {
        if let Some(sig) = self.self_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty));
        sig.returns.push(AbiParam::new(types::I64));
        let r = self.b.import_signature(sig);
        self.self_sig = Some(r);
        r
    }

    /// The slow self-call helper's signature (lazy).
    fn self_slow_sig(&mut self) -> SigRef {
        if let Some(sig) = self.self_slow_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(self.ptr_ty)); // callee frame
        sig.params.push(AbiParam::new(types::I64)); // callee status
        sig.params.push(AbiParam::new(types::I64)); // token
        sig.params.push(AbiParam::new(types::I64)); // expected tag
        sig.returns.push(AbiParam::new(types::I64)); // call status
        let r = self.b.import_signature(sig);
        self.self_slow_sig = Some(r);
        r
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_call_py(
        &mut self,
        token: u32,
        argc: u8,
        kwc: u8,
        perm: u32,
        gaps: u32,
        ret: JitType,
        pc: u32,
    ) {
        let trusted = MemFlags::trusted();
        let n = argc as usize + kwc as usize;
        // Skipped defaulted slots: the helper binds them (see
        // `SlotTag::Default`).
        let mut g = gaps;
        while g != 0 {
            let slot = g.trailing_zeros() as i32;
            g &= g - 1;
            let tagv = self
                .b
                .ins()
                .iconst(types::I32, runtime::SlotTag::Default as i64);
            self.b
                .ins()
                .store(trusted, tagv, self.call_tags_base, slot * 4);
        }
        let base = self.vstack.len() - n;
        for (j, &(v, ty)) in self.vstack[base..].iter().enumerate() {
            let dst = if j < argc as usize {
                j
            } else {
                ((perm >> (4 * (j - argc as usize))) & 0xF) as usize
            };
            let voff = (dst as i32) * 8;
            let toff = (dst as i32) * 4;
            // Store f64 lanes by value (same bit pattern, typed store).
            self.b.ins().store(trusted, v, self.call_args_base, voff);
            let tagv = self.b.ins().iconst(types::I32, Self::tag(ty));
            self.b.ins().store(trusted, tagv, self.call_tags_base, toff);
        }
        self.vstack.truncate(base);
        let snapshot = self.vstack.clone();

        // Keep the frame's local slots observably current across the
        // call (`sys._getframe`, tracebacks through this frame, and the
        // Raised/Boxed exits below all read them).
        self.writeback_locals(pc);
        self.store_call_site_pc(pc);

        let sig = self.call_py_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::call_py_helper_addr() as i64);
        let tokenv = self.b.ins().iconst(types::I32, i64::from(token));
        // The helper receives the prefix length — keyword values were
        // shuffled into parameter slots above, with any skipped
        // defaulted slots flagged.
        let filled = if gaps == 0 {
            n as i64
        } else {
            i64::from((n as u32 + gaps.count_ones()) | runtime::CALL_GAPS)
        };
        let argcv = self.b.ins().iconst(types::I32, filled);
        let expect = self.b.ins().iconst(types::I32, Self::tag(ret));
        let call = self.call_out(sig, helper, &[self.frame_ptr, tokenv, argcv, expect]);
        let status = self.b.inst_results(call)[0];

        let ok_b = self.b.create_block();
        let bad_b = self.b.create_block();
        let is_ok = self.b.ins().icmp_imm(IntCC::Equal, status, 0);
        self.b.ins().brif(is_ok, ok_b, &[], bad_b, &[]);

        self.b.switch_to_block(bad_b);
        let raised_b = self.b.create_block();
        let boxed_b = self.b.create_block();
        let is_raised = self.b.ins().icmp_imm(IntCC::Equal, status, 1);
        self.b.ins().brif(is_raised, raised_b, &[], boxed_b, &[]);
        self.b.switch_to_block(raised_b);
        self.emit_exit(pc, &snapshot, JitStatus::Raised);
        self.b.switch_to_block(boxed_b);
        self.emit_exit(pc + 1, &snapshot, JitStatus::Deopt);

        self.b.switch_to_block(ok_b);
        let res = self
            .b
            .ins()
            .load(Self::cl_ty(ret), trusted, self.frame_ptr, OFF_RET_BITS);
        self.vstack.push((res, ret));
        self.made = (ret == JitType::Obj).then_some(res);
    }

    /// Store the call site's bytecode pc into the frame's `deopt_pc`
    /// slot right before a call helper runs (RFC 0076). A *frameless*
    /// activation (native call lanes, direct interpreter→native entry)
    /// has no interpreter frame; when its call falls back to the
    /// interpreter, the VM pushes a spine shell for this activation so
    /// callee-side stack walkers (`sys._getframe`,
    /// `traceback.walk_stack`) still observe it — and the shell reads
    /// this slot for its `f_lineno`. The slot is dead between exits
    /// (every exit path overwrites it), so the store is unconditional
    /// and costs one word.
    fn store_call_site_pc(&mut self, pc: u32) {
        let trusted = MemFlags::trusted();
        let pcv = self.b.ins().iconst(types::I32, i64::from(pc));
        self.b
            .ins()
            .store(trusted, pcv, self.frame_ptr, OFF_DEOPT_PC);
    }

    /// The imported signature of the `wpjit_call_py` helper (lazy).
    fn call_py_sig(&mut self) -> SigRef {
        if let Some(sig) = self.call_sig {
            return sig;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(self.ptr_ty)); // frame
        sig.params.push(AbiParam::new(types::I32)); // token
        sig.params.push(AbiParam::new(types::I32)); // argc
        sig.params.push(AbiParam::new(types::I32)); // expect_tag
        sig.returns.push(AbiParam::new(types::I64)); // CallStatus
        let r = self.b.import_signature(sig);
        self.call_sig = Some(r);
        r
    }

    /// Promote the integral value at `vstack[depth]` to a float in
    /// place. When `guarded`, deopt unless `|v| <= 2^53` — the range
    /// where `fcvt_from_sint` is exact — with the stack spilled in its
    /// original, unpromoted order.
    fn emit_int_to_float(&mut self, depth: usize, guarded: bool, pc: u32) {
        let v = self.vstack[depth].0;
        if guarded {
            let snapshot = self.vstack.clone();
            const EXACT: i64 = 1 << 53;
            let hi = self.b.ins().iconst(types::I64, EXACT);
            let lo = self.b.ins().iconst(types::I64, -EXACT);
            let too_big = self.b.ins().icmp(IntCC::SignedGreaterThan, v, hi);
            let too_small = self.b.ins().icmp(IntCC::SignedLessThan, v, lo);
            let inexact = self.b.ins().bor(too_big, too_small);
            let cont = self.guard(inexact, pc, &snapshot);
            self.b.switch_to_block(cont);
        }
        let f = self.b.ins().fcvt_from_sint(types::F64, v);
        self.vstack[depth] = (f, JitType::Float);
    }

    // ---- arithmetic ------------------------------------------------

    fn emit_int_arith(&mut self, kind: ArithKind, pc: u32) {
        match kind {
            ArithKind::Add | ArithKind::Sub | ArithKind::Mul => {
                let snapshot = self.vstack.clone();
                let (b, _) = self.pop();
                let (a, _) = self.pop();
                let (r, ovf) = match kind {
                    ArithKind::Add => self.checked_add(a, b),
                    ArithKind::Sub => self.checked_sub(a, b),
                    _ => self.checked_mul(a, b),
                };
                let cont = self.guard(ovf, pc, &snapshot);
                self.b.switch_to_block(cont);
                self.vstack.push((r, JitType::Int));
            }
            ArithKind::FloorDiv => self.emit_floordiv(pc),
            ArithKind::Mod => self.emit_mod(pc),
            ArithKind::And => self.emit_int_bitop(BitOp::And),
            ArithKind::Or => self.emit_int_bitop(BitOp::Or),
            ArithKind::Xor => self.emit_int_bitop(BitOp::Xor),
            ArithKind::TrueDiv => self.emit_int_truediv(pc),
            ArithKind::Pow => self.emit_int_pow(pc),
            ArithKind::Shl | ArithKind::Shr => self.emit_int_shift(kind, pc),
        }
    }

    /// `a ** b` of two machine integers through [`runtime::int_pow`],
    /// whose refusal (a negative exponent, a result wider than the
    /// machine word) leaves for the interpreter.
    fn emit_int_pow(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let sig = self.b.import_signature(sig);
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::int_pow as *const () as usize as i64);
        let call = self.call_out(sig, helper, &[a, b]);
        let r = self.b.inst_results(call)[0];
        let refused = self.b.ins().icmp_imm(IntCC::Equal, r, i64::MIN);
        let cont = self.guard(refused, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((r, JitType::Int));
    }

    /// `a << b` and `a >> b` of two machine integers. A negative count
    /// (a `ValueError`) leaves for the interpreter, and so does a left
    /// shift that loses bits (a count over 63, or a result that doesn't
    /// shift back to `a`: an `int` wider than the machine word). A right
    /// shift by more than 63 is one by 63 (`0`, or `-1` for a negative
    /// `a`).
    fn emit_int_shift(&mut self, kind: ArithKind, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let r = if matches!(kind, ArithKind::Shl) {
            let wide = self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, b, 63);
            let r = self.b.ins().ishl(a, b);
            let back = self.b.ins().sshr(r, b);
            let lost = self.b.ins().icmp(IntCC::NotEqual, back, a);
            let leave = self.b.ins().bor(wide, lost);
            let cont = self.guard(leave, pc, &snapshot);
            self.b.switch_to_block(cont);
            r
        } else {
            let negative = self.b.ins().icmp_imm(IntCC::SignedLessThan, b, 0);
            let cont = self.guard(negative, pc, &snapshot);
            self.b.switch_to_block(cont);
            let most = self.b.ins().iconst(types::I64, 63);
            let over = self.b.ins().icmp_imm(IntCC::UnsignedGreaterThan, b, 63);
            let count = self.b.ins().select(over, most, b);
            self.b.ins().sshr(a, count)
        };
        self.vstack.push((r, JitType::Int));
    }

    fn emit_int_bitop(&mut self, op: BitOp) {
        let (b, tb) = self.pop();
        let (a, ta) = self.pop();
        let r = match op {
            BitOp::And => self.b.ins().band(a, b),
            BitOp::Or => self.b.ins().bor(a, b),
            BitOp::Xor => self.b.ins().bxor(a, b),
        };
        // (Two bools' lanes, 0 or 1, give a bool's: Python's `bool & bool`.)
        let ty = if ta == JitType::Bool && tb == JitType::Bool {
            JitType::Bool
        } else {
            JitType::Int
        };
        self.vstack.push((r, ty));
    }

    fn emit_float_arith(&mut self, kind: ArithKind, pc: u32) {
        if matches!(kind, ArithKind::TrueDiv) {
            self.emit_float_truediv(pc);
            return;
        }
        // RFC 0069 WS2 — Python-semantics floor-div / mod ride the
        // registered helpers.
        if matches!(kind, ArithKind::FloorDiv | ArithKind::Mod) {
            self.emit_float_divmod_helper(kind, pc);
            return;
        }
        if matches!(kind, ArithKind::Pow) {
            self.emit_float_pow(pc);
            return;
        }
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let r = match kind {
            ArithKind::Add => self.b.ins().fadd(a, b),
            ArithKind::Sub => self.b.ins().fsub(a, b),
            ArithKind::Mul => self.b.ins().fmul(a, b),
            _ => unreachable!("non-jitable float arith reached lowering"),
        };
        self.vstack.push((r, JitType::Float));
    }

    /// Float `**` through the registered libm `pow` helper — the same
    /// function the interpreter's `float_pow` calls — for a positive
    /// base only, with a finite result: a zero, negative, or NaN base
    /// (division by zero, complex results) and any non-finite result
    /// (an overflow raises; an infinite exponent is the interpreter's
    /// to judge) deopt, and the interpreter re-executes the operation.
    fn emit_float_pow(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let z = self.b.ins().f64const(0.0);
        let not_pos = self.b.ins().fcmp(FloatCC::UnorderedOrLessThanOrEqual, a, z);
        let cont = self.guard(not_pos, pc, &snapshot);
        self.b.switch_to_block(cont);
        let sig = self.math_binary_helper_sig();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr_ty, runtime::float_pow_helper_addr() as i64);
        let call = self.call_out(sig, helper, &[a, b]);
        let r = self.b.inst_results(call)[0];
        // `|r| == inf` or NaN: `r - r` is NaN exactly then.
        let d = self.b.ins().fsub(r, r);
        let bad = self.b.ins().fcmp(FloatCC::Unordered, d, d);
        let cont = self.guard(bad, pc, &snapshot);
        self.b.switch_to_block(cont);
        self.vstack.push((r, JitType::Float));
    }

    fn emit_float_truediv(&mut self, pc: u32) {
        // Python raises ZeroDivisionError on float `/ 0.0`; deopt so the
        // interpreter raises with the right traceback.
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let z = self.b.ins().f64const(0.0);
        let is_zero = self.b.ins().fcmp(FloatCC::Equal, b, z);
        let cont = self.guard(is_zero, pc, &snapshot);
        self.b.switch_to_block(cont);
        let r = self.b.ins().fdiv(a, b);
        self.vstack.push((r, JitType::Float));
    }

    fn emit_int_truediv(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let z = self.b.ins().iconst(types::I64, 0);
        let is_zero = self.b.ins().icmp(IntCC::Equal, b, z);
        // Converting an inexact integer operand to f64 before division
        // can round the final quotient incorrectly. Match the interpreter's
        // exact range and let its integer-division path handle larger values.
        // Wrapping addition maps [-EXACT, EXACT] to [0, 2 * EXACT]; every
        // other i64 maps outside that unsigned interval, including MIN.
        const EXACT: i64 = 1 << 53;
        let a_offset = self.b.ins().iadd_imm(a, EXACT);
        let b_offset = self.b.ins().iadd_imm(b, EXACT);
        let a_large = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, a_offset, 2 * EXACT);
        let b_large = self
            .b
            .ins()
            .icmp_imm(IntCC::UnsignedGreaterThan, b_offset, 2 * EXACT);
        let large = self.b.ins().bor(a_large, b_large);
        let invalid = self.b.ins().bor(is_zero, large);
        let cont = self.guard(invalid, pc, &snapshot);
        self.b.switch_to_block(cont);
        let af = self.b.ins().fcvt_from_sint(types::F64, a);
        let bf = self.b.ins().fcvt_from_sint(types::F64, b);
        let r = self.b.ins().fdiv(af, bf);
        self.vstack.push((r, JitType::Float));
    }

    fn emit_int_neg(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (a, _) = self.pop();
        let min = self.b.ins().iconst(types::I64, i64::MIN);
        let ovf = self.b.ins().icmp(IntCC::Equal, a, min);
        let cont = self.guard(ovf, pc, &snapshot);
        self.b.switch_to_block(cont);
        let r = self.b.ins().ineg(a);
        self.vstack.push((r, JitType::Int));
    }

    /// Python floor division on `i64`. Deopts on a zero divisor or the
    /// `MIN / -1` overflow, then applies the round-toward-negative-
    /// infinity correction.
    fn emit_floordiv(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let should = self.div_guard_cond(a, b);
        let cont = self.guard(should, pc, &snapshot);
        self.b.switch_to_block(cont);

        let q = self.b.ins().sdiv(a, b);
        let r = self.b.ins().srem(a, b);
        // if r != 0 && (r<0) != (b<0) { q - 1 } else { q }
        let adj = self.floor_adjust(r, b);
        let qm1 = self.b.ins().iadd(q, adj);
        self.vstack.push((qm1, JitType::Int));
    }

    /// Python modulo on `i64` (result takes the divisor's sign).
    fn emit_mod(&mut self, pc: u32) {
        let snapshot = self.vstack.clone();
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let should = self.div_guard_cond(a, b);
        let cont = self.guard(should, pc, &snapshot);
        self.b.switch_to_block(cont);

        let r = self.b.ins().srem(a, b);
        // if r != 0 && (r<0) != (b<0) { r + b } else { r }
        let needs = self.floor_needs_adjust(r, b);
        let rplusb = self.b.ins().iadd(r, b);
        let res = self.b.ins().select(needs, rplusb, r);
        self.vstack.push((res, JitType::Int));
    }

    /// `b == 0 || (a == MIN && b == -1)`.
    fn div_guard_cond(&mut self, a: Value, b: Value) -> Value {
        let zero = self.b.ins().iconst(types::I64, 0);
        let is_zero = self.b.ins().icmp(IntCC::Equal, b, zero);
        let min = self.b.ins().iconst(types::I64, i64::MIN);
        let neg1 = self.b.ins().iconst(types::I64, -1);
        let a_min = self.b.ins().icmp(IntCC::Equal, a, min);
        let b_neg1 = self.b.ins().icmp(IntCC::Equal, b, neg1);
        let overflow = self.b.ins().band(a_min, b_neg1);
        self.b.ins().bor(is_zero, overflow)
    }

    /// `(r != 0) && ((r < 0) != (b < 0))` as an I8 boolean.
    fn floor_needs_adjust(&mut self, r: Value, b: Value) -> Value {
        let zero = self.b.ins().iconst(types::I64, 0);
        let r_nz = self.b.ins().icmp(IntCC::NotEqual, r, zero);
        let r_neg = self.b.ins().icmp(IntCC::SignedLessThan, r, zero);
        let b_neg = self.b.ins().icmp(IntCC::SignedLessThan, b, zero);
        let signs_differ = self.b.ins().bxor(r_neg, b_neg);
        self.b.ins().band(r_nz, signs_differ)
    }

    /// `-1` when the floor correction applies, else `0` (to add to `q`).
    fn floor_adjust(&mut self, r: Value, b: Value) -> Value {
        let needs = self.floor_needs_adjust(r, b);
        let neg1 = self.b.ins().iconst(types::I64, -1);
        let zero = self.b.ins().iconst(types::I64, 0);
        self.b.ins().select(needs, neg1, zero)
    }

    // ---- comparisons ----------------------------------------------

    fn emit_int_cmp(&mut self, kind: CmpKind) {
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let cc = match kind {
            CmpKind::Lt => IntCC::SignedLessThan,
            CmpKind::Le => IntCC::SignedLessThanOrEqual,
            CmpKind::Eq => IntCC::Equal,
            CmpKind::Ne => IntCC::NotEqual,
            CmpKind::Gt => IntCC::SignedGreaterThan,
            CmpKind::Ge => IntCC::SignedGreaterThanOrEqual,
        };
        let c = self.b.ins().icmp(cc, a, b);
        let r = self.b.ins().uextend(types::I64, c);
        self.vstack.push((r, JitType::Bool));
    }

    fn emit_float_cmp(&mut self, kind: CmpKind) {
        let (b, _) = self.pop();
        let (a, _) = self.pop();
        let cc = match kind {
            CmpKind::Lt => FloatCC::LessThan,
            CmpKind::Le => FloatCC::LessThanOrEqual,
            CmpKind::Eq => FloatCC::Equal,
            CmpKind::Ne => FloatCC::NotEqual,
            CmpKind::Gt => FloatCC::GreaterThan,
            CmpKind::Ge => FloatCC::GreaterThanOrEqual,
        };
        let c = self.b.ins().fcmp(cc, a, b);
        let r = self.b.ins().uextend(types::I64, c);
        self.vstack.push((r, JitType::Bool));
    }

    // ---- overflow helpers -----------------------------------------
    //
    // (The code generator's overflow operations set the result and a
    // flag in one instruction where the target has one: `add`/`sub`/`imul`
    // and `jo` on x86-64, `adds`/`subs` and `b.vs` on AArch64.)

    fn checked_add(&mut self, a: Value, b: Value) -> (Value, Value) {
        self.b.ins().sadd_overflow(a, b)
    }

    fn checked_sub(&mut self, a: Value, b: Value) -> (Value, Value) {
        self.b.ins().ssub_overflow(a, b)
    }

    fn checked_mul(&mut self, a: Value, b: Value) -> (Value, Value) {
        self.b.ins().smul_overflow(a, b)
    }

    // ---- deopt / side exits ---------------------------------------

    /// Emit `if cond { deopt(pc, snapshot) } else { cont }` and return
    /// the `cont` block (the caller continues lowering there).
    fn guard(&mut self, cond: Value, pc: u32, snapshot: &[(Value, JitType)]) -> Block {
        let cont = self.b.create_block();
        // An in-line method body restarts the call instead.
        if let Some(miss) = self.miss_redirect {
            self.b.ins().brif(cond, miss, &[], cont, &[]);
            return cont;
        }
        let se = self.b.create_block();
        self.b.ins().brif(cond, se, &[], cont, &[]);
        self.b.switch_to_block(se);
        self.emit_deopt(pc, snapshot);
        cont
    }

    fn emit_deopt(&mut self, pc: u32, snapshot: &[(Value, JitType)]) {
        self.emit_exit(pc, snapshot, JitStatus::Deopt);
    }

    /// Write back every managed local into the frame's locals buffer.
    /// Store the locals the body assigns back to the frame (the others
    /// still hold the values the entry loaded: reading one here would only
    /// keep it live to every exit and call).
    ///
    /// A loop's own slots are read back where the loop runs alone, at `pc`
    /// within its span: elsewhere they are left out. (A function of a
    /// hundred loops stored all their slots at each one's every exit.)
    fn writeback_locals(&mut self, pc: u32) {
        for slot in self.unsaved.slots() {
            let (from, to) = self.slot_spans.get(slot).copied().unwrap_or(ALWAYS);
            if (from..to).contains(&pc) {
                self.store_local(slot);
            }
        }
    }

    fn store_local(&mut self, slot: usize) {
        if let Some(var) = self.vars.get(slot).copied().flatten() {
            if self.assignable.get(slot).copied().unwrap_or(true) {
                let v = self.b.use_var(var);
                let off = (slot as i32) * 8;
                self.b
                    .ins()
                    .store(MemFlags::trusted(), v, self.locals_base, off);
            }
        }
    }

    /// On the way out of block `bi`, if a loop follows that
    /// [`Unsaved::saves`] is about: store every local the frame doesn't have
    /// as it is.
    fn save_locals(&mut self, bi: usize) {
        if let Some(l) = self.unsaved.saves[bi] {
            for slot in self.unsaved.slots() {
                self.store_local(slot);
            }
            self.unsaved.now.fill(0);
            self.reload_locals(l);
        }
    }

    /// Load the locals that the outermost loop `l` assigns from the frame,
    /// which has them as they are.
    fn reload_locals(&mut self, l: u32) {
        for slot in self.unsaved.assigned_in(l) {
            if let (Some(var), Some(ty)) = (self.vars[slot], self.tfunc.local_types[slot]) {
                let off = (slot as i32) * 8;
                let v =
                    self.b
                        .ins()
                        .load(Self::cl_ty(ty), MemFlags::trusted(), self.locals_base, off);
                self.b.def_var(var, v);
            }
        }
    }

    /// Full side-exit: write back locals, spill `snapshot`, set
    /// `deopt_pc = pc`, and return `status`.
    fn emit_exit(&mut self, pc: u32, snapshot: &[(Value, JitType)], status: JitStatus) {
        let trusted = MemFlags::trusted();
        self.writeback_locals(pc);
        // Spill the abstract stack bottom-to-top.
        for (idx, (val, ty)) in snapshot.iter().enumerate() {
            let voff = (idx as i32) * 8;
            self.b.ins().store(trusted, *val, self.spill_base, voff);
            let toff = (idx as i32) * 4;
            let tagv = self.b.ins().iconst(types::I32, Self::tag(*ty));
            self.b.ins().store(trusted, tagv, self.tags_base, toff);
        }
        let len = self.b.ins().iconst(types::I32, snapshot.len() as i64);
        self.b
            .ins()
            .store(trusted, len, self.frame_ptr, OFF_STACK_LEN);
        let pcv = self.b.ins().iconst(types::I32, i64::from(pc));
        self.b
            .ins()
            .store(trusted, pcv, self.frame_ptr, OFF_DEOPT_PC);
        // How far the loops counted toward their next poll.
        if let Some(cd_var) = self.poll_countdown {
            let cd = self.b.use_var(cd_var);
            self.b
                .ins()
                .store(trusted, cd, self.frame_ptr, OFF_POLL_LEFT);
        }
        let status = self.b.ins().iconst(types::I64, status as i64);
        self.b.ins().return_(&[status]);
    }

    // ---- helpers ---------------------------------------------------

    /// What an unbound local's slot holds (see [`runtime::UNSET_BITS`]).
    fn unset(&mut self, cl: Type) -> Value {
        if cl == types::F64 {
            self.b.ins().f64const(f64::from_bits(runtime::UNSET_BITS))
        } else {
            self.b.ins().iconst(types::I64, runtime::UNSET_BITS as i64)
        }
    }

    fn truth(&mut self, val: Value, ty: JitType) -> Value {
        match ty {
            JitType::Float => {
                let z = self.b.ins().f64const(0.0);
                self.b.ins().fcmp(FloatCC::NotEqual, val, z)
            }
            _ => {
                let z = self.b.ins().iconst(types::I64, 0);
                self.b.ins().icmp(IntCC::NotEqual, val, z)
            }
        }
    }

    fn pop(&mut self) -> (Value, JitType) {
        self.vstack.pop().expect("operand stack underflow in lower")
    }
}

#[derive(Clone, Copy)]
enum BitOp {
    And,
    Or,
    Xor,
}
