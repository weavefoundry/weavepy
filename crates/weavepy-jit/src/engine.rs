//! The compiled-frame engine and entry point.
//!
//! A [`JitEngine`] lowers each frame to `weavepy-codegen`'s IR and installs
//! its machine code in the process's code arena, which is never freed, so
//! a compiled frame's function pointer stays valid for the process. The
//! engine is intended to be a per-thread singleton (the VM keeps it in
//! thread-local storage, under the GIL).

use std::mem;

use weavepy_codegen::{types, AbiParam, ExtFuncData, FuncRef, FuncTarget, Function, Type};

use crate::analyze::{JitVerdict, Probes};
use crate::ir::{
    ArithKind, AttrSiteMeta, BufKind, CalleeSpanMeta, CompSavedMeta, GlobalGuard, IterLoopMeta,
    ListLoopMeta, MathFunc, MathGuardMeta, MethodSiteMeta, MethodSpanMeta, OsrEntry, RangeLoopMeta,
    ResolvedGlobal, StrMethod, TFunc, TOp, TTerm,
};
use crate::lower::build_function;
use crate::runtime::{self, JitFrame, JitStatus};
use crate::value::JitType;
use weavepy_compiler::CodeObject;

/// The native ABI of a compiled frame: takes a `*mut JitFrame`, returns
/// an `i64` [`JitStatus`].
pub(crate) type NativeFn = unsafe extern "C" fn(*mut JitFrame) -> i64;

/// A compiled frame plus the metadata the VM needs to marshal values in
/// and out and to apply the entry guard.
#[derive(Debug)]
pub struct CompiledFrame {
    func: NativeFn,
    /// Local slots to type-guard + pack before entry (read-before-write).
    pub livein: Vec<u32>,
    /// Stable lane of each local slot (`None` = not JIT-managed).
    pub local_types: Vec<Option<JitType>>,
    /// Max abstract operand-stack depth, for sizing the spill buffer.
    pub max_stack: u32,
    /// Number of local slots, *including* synthetic range-loop slots.
    pub n_locals: u32,
    /// How many pins the body's loops keep for their elements (see
    /// [`crate::lower::own_steps`]): the first of the activation's table,
    /// which the embedder reserves before any other.
    pub own_pins: u32,
    /// Global resolutions burned into the code; the embedder must
    /// re-validate each before every native entry (RFC 0058 WS4).
    pub global_guards: Vec<GlobalGuard>,
    /// Rewritten range loops, outermost-first, for rebuilding the live
    /// iterators on the interpreter stack after a mid-loop deopt.
    pub range_loops: Vec<RangeLoopMeta>,
    /// See [`TFunc::tables`].
    pub tables: Vec<std::sync::Arc<[u64]>>,
    /// RFC 0071 WS4 — rewritten list loops, ascending `live_from`
    /// (interleaved with [`Self::range_loops`] by `live_from` when
    /// rebuilding the interpreter stack).
    pub list_loops: Vec<ListLoopMeta>,
    /// See [`TFunc::buf_slots`].
    pub buf_slots: Vec<(u32, crate::ir::BufKind)>,
    /// RFC 0071 WS4 — rewritten opaque-iterator loops, ascending
    /// `live_from` (the pinned iterator object rebuilds directly onto
    /// the interpreter stack).
    pub iter_loops: Vec<IterLoopMeta>,
    /// RFC 0073 WS1 — inlined-comprehension saved-target spans (the
    /// parked `Unbound` re-inserted at its depth on a mid-span deopt).
    pub comp_saved: Vec<CompSavedMeta>,
    /// Inlined-comprehension target slots (see
    /// [`crate::ir::TFunc::comp_target_slots`]).
    pub comp_target_slots: Vec<u32>,
    /// Cold-exit pcs (see [`crate::ir::TFunc::cold_exits`]).
    pub cold_exits: Vec<u32>,
    /// See [`crate::ir::TFunc::region_exits`].
    pub region_exits: Vec<u32>,
    /// See [`crate::ir::TFunc::region_roots`].
    pub region_roots: Vec<u32>,
    /// See [`crate::ir::TFunc::stayed_heads`].
    pub stayed_heads: Vec<u32>,
    /// See [`crate::ir::TFunc::env_heads`].
    pub env_heads: Vec<u32>,
    /// Whether the interpreter should enter this body directly: a
    /// loop-free body that round-trips into the interpreter (generic
    /// calls, dynamic attributes or membership) gains nothing native
    /// over its interpreted leaf paths and pays the entry/exit on top, and
    /// a loop-free body taking an object runs faster as the frame JIT's
    /// direct call. Native callers use it regardless.
    pub interp_entry: bool,
    /// Whether the body is loop-free and takes an object (see
    /// `interp_entry`).
    pub obj_leaf: bool,
    /// Erased Python callees (RFC 0059 WS3), for rebuilding the callee
    /// object on the interpreter stack after a mid-arguments deopt.
    pub callee_spans: Vec<CalleeSpanMeta>,
    /// RFC 0065 WS5 — erased `len` builtins (see [`TFunc::len_spans`]).
    pub len_spans: Vec<CalleeSpanMeta>,
    /// RFC 0065 WS5 — erased bound-method receivers (`list.append`).
    pub method_spans: Vec<MethodSpanMeta>,
    /// RFC 0065 WS5 — burned-in attribute-access sites; the embedder
    /// snapshots one guard fingerprint per site before first entry.
    pub attr_sites: Vec<AttrSiteMeta>,
    /// RFC 0069 WS1 — burned-in method-call sites, indexed by the
    /// `wpjit_call_method` token; the embedder keeps its method table
    /// parallel to this.
    pub method_sites: Vec<MethodSiteMeta>,
    /// RFC 0073 WS3 — burned-in native `str`-method sites (static —
    /// no embedder table).
    pub str_method_sites: Vec<StrMethod>,
    /// RFC 0073 WS3 — erased `str`-method receivers (`token` indexes
    /// [`Self::str_method_sites`]).
    pub str_method_spans: Vec<MethodSpanMeta>,
    /// RFC 0069 WS2 — burned-in math-intrinsic guards; the embedder
    /// snapshots the resolved `(module, function)` pair per guard and
    /// re-validates it at entry and per poll stride.
    pub math_guards: Vec<MathGuardMeta>,
    /// RFC 0069 WS2 — erased `math` intrinsic callables riding the
    /// interpreter stack (`token` indexes [`Self::math_guards`]).
    pub math_spans: Vec<CalleeSpanMeta>,
    /// RFC 0074 WS2 — interpreter-only self-or-null `Unbound` markers
    /// of opaque-call sites (`token` unused; a deopt strictly inside
    /// the span re-inserts the marker at `interp_depth`).
    pub null_spans: Vec<CalleeSpanMeta>,
    /// RFC 0069 WS1 — every return site is provably `None` (the
    /// procedure shape; feeds callers' [`crate::ir::MethodRet::None`]).
    pub ret_none: bool,
    /// Loop-header pcs enterable mid-frame via `entry_pc` (OSR).
    pub osr_entries: Vec<OsrEntry>,
    /// RFC 0071 WS5 — generator resume pcs enterable via `entry_pc`
    /// (the sent value passed in `ret_bits`, object-lane packed).
    pub resume_entries: Vec<OsrEntry>,
    /// Widest `CallPy` argument count, for sizing the marshal buffers.
    pub max_call_args: u32,
    /// The function's own stable scalar return lane, when every return
    /// site agrees (feeds callers' `PyFunc` classification).
    pub ret_lane: Option<JitType>,
    scalar_leaf: bool,
    op_mix: OpMix,
    /// The engine's handle for this function, for direct calls from
    /// frames compiled later (see [`Self::direct_leaf`]).
    /// The machine code's entry, for direct callers.
    code: usize,
}

/// A compiled scalar leaf another frame may call directly (see
/// [`CompiledFrame::direct_leaf`]): its function and frame layout, and
/// the lanes of its parameters and result.
#[derive(Clone, Debug)]
pub struct DirectLeaf {
    /// The machine code's entry, for direct callers.
    code: usize,
    n_locals: u32,
    max_stack: u32,
    params: Vec<JitType>,
    ret: JitType,
    /// Per parameter, the bits of the default a call that leaves it out
    /// binds (in the parameter's lane), when the caller burns it in.
    defaults: Vec<Option<u64>>,
    /// A method whose body never reads its receiver (see
    /// [`CompiledFrame::direct_method_leaf`]): local 0 is `self`, and
    /// [`Self::params`] are the parameters after it.
    receiver: bool,
}

impl DirectLeaf {
    /// The lanes of the leaf's parameters.
    #[must_use]
    pub fn params(&self) -> &[JitType] {
        &self.params
    }

    /// Let calls that leave parameters out bind `defaults` (per
    /// parameter, the default's bits in its lane): the embedder guards
    /// that they stay the function's defaults.
    #[must_use]
    pub fn with_defaults(mut self, defaults: Vec<Option<u64>>) -> Self {
        self.defaults = defaults;
        self
    }
}

/// A method body a guarded call site runs in line (see
/// [`InlineMethod::of`]): its blocks, which read only the call's scalar
/// arguments, constants, fields of `self` and of its object arguments, and
/// items of the containers such fields hold, store scalars over such fields
/// and items, and give a scalar result or `None`. It stores only once
/// nothing more can go wrong, so any surprise (a receiver of another class,
/// a field of another lane or position, an overflow, a zero divisor, an
/// index out of range) restarts the call through the method helper.
#[derive(Clone, Debug)]
pub struct InlineMethod {
    pub(crate) blocks: Vec<InlineBlock>,
    /// The lane of each local.
    pub(crate) locals: Vec<Option<JitType>>,
    /// The locals the body assigns.
    pub(crate) assigned: Vec<u32>,
    /// The lanes of the parameters (after `self`, for a method): scalars,
    /// and objects whose fields the body reads.
    pub(crate) params: Vec<JitType>,
    /// The result's lane (`None` for a body that returns `None`).
    pub(crate) ret: Option<JitType>,
    /// Per field access (the body's attribute site), the attribute's name
    /// and lane, whether it's a store, the parameter it's an access of, and
    /// where the receiver's class keeps it (see [`Self::with_fields`]).
    pub(crate) field_names: Vec<String>,
    pub(crate) field_lanes: Vec<JitType>,
    pub(crate) field_store: Vec<bool>,
    pub(crate) field_recv: Vec<u32>,
    pub(crate) field_at: Vec<FieldAt>,
    /// Per parameter (`self` first), the class version an object argument
    /// whose fields the body reads must have (`0` for none; the site's
    /// method guard checks `self`'s class).
    pub(crate) recv_ver: Vec<u64>,
    /// The values the last parameters take at a call that leaves them out
    /// (see [`Self::with_defaults`]).
    pub(crate) defaults: Vec<u64>,
}

/// One block of an [`InlineMethod`]; its successors come after it.
#[derive(Clone, Debug)]
pub(crate) struct InlineBlock {
    /// The lanes of the values it takes from the block before.
    pub(crate) entry: Vec<JitType>,
    pub(crate) ops: Vec<TOp>,
    pub(crate) term: InlineTerm,
}

/// How an [`InlineBlock`] ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InlineTerm {
    /// With the scalar on top, or with `None`.
    Return,
    ReturnNone,
    Jump(usize),
    /// On the truth of the scalar on top.
    Branch {
        yes: usize,
        no: usize,
    },
    /// The method helper runs the call from its start.
    Restart,
}

impl InlineTerm {
    fn successors(self) -> impl Iterator<Item = usize> {
        let (a, b) = match self {
            InlineTerm::Jump(t) => (Some(t), None),
            InlineTerm::Branch { yes, no } => (Some(yes), Some(no)),
            _ => (None, None),
        };
        a.into_iter().chain(b)
    }
}

/// Where an in-line method body finds one field of its receiver, an
/// instance of the class the body was resolved against (see
/// [`InlineMethod::with_fields`]): fixed for as long as the class has the
/// version the site checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldAt {
    /// Not resolved: the body can't run in line.
    Unknown,
    /// Its index in the instance's split values over the class's names.
    Split(u32),
    /// Its position among the member slots the class lays out, and the
    /// layout's address, which the instance's slots must be laid out over.
    Slot { idx: u32, layout: usize },
}

/// Operations an in-line method body may hold besides its locals and
/// field reads: pure scalar work whose only failure is a guard.
fn inline_op_ok(op: TOp) -> bool {
    matches!(
        op,
        TOp::PushConstInt(_)
            | TOp::PushConstFloat(_)
            | TOp::PushConstBool(_)
            | TOp::IntArith(
                ArithKind::Add
                    | ArithKind::Sub
                    | ArithKind::Mul
                    | ArithKind::FloorDiv
                    | ArithKind::Mod
                    | ArithKind::And
                    | ArithKind::Or
                    | ArithKind::Xor
                    | ArithKind::TrueDiv
            )
            | TOp::FloatArith(
                ArithKind::Add | ArithKind::Sub | ArithKind::Mul | ArithKind::TrueDiv
            )
            | TOp::IntTrueDiv
            | TOp::IntCmp(_)
            | TOp::FloatCmp(_)
            | TOp::IntNeg
            | TOp::FloatNeg
            | TOp::IntInvert
            | TOp::IntNot
            | TOp::FloatNot
            | TOp::Pop
            | TOp::Dup { .. }
            | TOp::Swap2
            | TOp::SwapN { .. }
            | TOp::IntToFloatTos { .. }
            | TOp::IntToFloatSecond { .. }
    )
}

/// Operations that can follow an in-line body's stores: nothing in them
/// can miss, and nothing in them reads what was stored.
fn inline_op_sure(op: TOp) -> bool {
    matches!(
        op,
        TOp::PushConstInt(_)
            | TOp::PushConstFloat(_)
            | TOp::PushConstBool(_)
            | TOp::LoadLocal(_)
            | TOp::StoreLocal(_)
            | TOp::FloatArith(ArithKind::Add | ArithKind::Sub | ArithKind::Mul)
            | TOp::IntCmp(_)
            | TOp::FloatCmp(_)
            | TOp::Pop
    )
}

impl InlineMethod {
    /// The most operations and blocks an in-line body may hold.
    const MAX_OPS: usize = 48;
    const MAX_BLOCKS: usize = 8;

    /// `tfunc`, a method's analysis with its `arg_count` parameters
    /// (`self` included) typed as one call site passes them, as an in-line
    /// body: a few blocks, each reached only from those before it, that
    /// return a scalar or `None`; no guards, loops or calls; every local a
    /// scalar except `self` and object parameters, which only feed field
    /// accesses straight on the instances; and every other operation
    /// scalar work or an access of an item of a field's container.
    #[must_use]
    pub fn of(tfunc: &TFunc, arg_count: u32) -> Option<InlineMethod> {
        Self::body_of(tfunc, arg_count, false)
    }

    /// [`Self::of`], of a function's analysis with its `arg_count`
    /// parameters typed as one call site passes them, scalars and
    /// instances: [`Self::params`] are all of them.
    #[must_use]
    pub fn of_function(tfunc: &TFunc, arg_count: u32) -> Option<InlineMethod> {
        Self::body_of(tfunc, arg_count, true)
    }

    /// This body for a call that leaves its last parameters out: `values`
    /// are what they take.
    #[must_use]
    pub fn with_defaults(mut self, values: Vec<u64>) -> InlineMethod {
        debug_assert!(values.len() < self.params.len());
        self.defaults = values;
        self
    }

    /// The scalar the body returns, `None` for `None`.
    #[must_use]
    pub fn ret(&self) -> Option<JitType> {
        self.ret
    }

    fn body_of(tfunc: &TFunc, arg_count: u32, function: bool) -> Option<InlineMethod> {
        // The first parameter after `self`.
        let first = usize::from(!function);
        let scalar = |t: JitType| matches!(t, JitType::Int | JitType::Float | JitType::Bool);
        let ret = match tfunc.ret_lane {
            Some(t) if scalar(t) && !tfunc.ret_none => Some(t),
            None if tfunc.ret_none => None,
            _ => return None,
        };
        let n = arg_count as usize;
        // An object local: `self`, or a parameter typed as one.
        let object = |s: usize| match tfunc.local_types.get(s) {
            Some(Some(JitType::Obj)) => s < n,
            Some(None) => !function && s < n,
            _ => false,
        };
        let field = |lane: JitType, buf: Option<BufKind>| {
            scalar(lane)
                || matches!(
                    lane,
                    JitType::ListInt | JitType::ListFloat | JitType::ListBool
                )
                || (lane == JitType::Obj && buf.is_some())
        };
        let shape_ok = tfunc.entry_block == 0
            && tfunc.blocks.len() <= Self::MAX_BLOCKS
            && tfunc
                .blocks
                .iter()
                .all(|b| b.entry_stack.iter().all(|&t| scalar(t)))
            && tfunc.blocks[0].entry_stack.is_empty()
            && tfunc.blocks.iter().map(|b| b.stmts.len()).sum::<usize>() <= Self::MAX_OPS
            && n >= 1
            && tfunc.local_types.len() >= n
            && (function || matches!(tfunc.local_types[0], None | Some(JitType::Obj)))
            && tfunc
                .local_types
                .iter()
                .enumerate()
                .skip(first)
                .all(|(s, t)| t.is_none_or(|t| scalar(t) || (s < n && t == JitType::Obj)))
            && tfunc.livein_locals.iter().all(|&s| (s as usize) < n)
            && tfunc.global_guards.is_empty()
            && tfunc.math_guards.is_empty()
            && tfunc.range_loops.is_empty()
            && tfunc.list_loops.is_empty()
            && tfunc.iter_loops.is_empty()
            && tfunc.comp_saved.is_empty()
            && tfunc.resume_entries.is_empty()
            && tfunc.osr_entries.is_empty()
            && tfunc.callee_spans.is_empty()
            && tfunc.len_spans.is_empty()
            && tfunc.method_spans.is_empty()
            && tfunc.method_sites.is_empty()
            && tfunc.str_method_sites.is_empty()
            && tfunc.str_method_spans.is_empty()
            && tfunc.math_spans.is_empty()
            && tfunc.null_spans.is_empty()
            && tfunc.max_call_args == 0
            && tfunc.attr_sites.iter().all(|s| {
                object(s.slot as usize)
                    && s.path.is_empty()
                    && !s.new_key
                    && s.ctor.is_none()
                    && s.self_ctor.is_none()
                    && if s.store {
                        scalar(s.lane)
                    } else {
                        field(s.lane, s.buf)
                    }
            });
        if !shape_ok {
            return None;
        }
        let params = tfunc.local_types[first..n]
            .iter()
            .map(|t| t.filter(|&t| scalar(t) || t == JitType::Obj))
            .collect::<Option<Vec<_>>>()?;
        // Only `self` and object parameters are objects, and only a field
        // access consumes one (no other operation accepts the object
        // lane); they're never rebound. A field's container is consumed by
        // an item access alone, for the same reason.
        let local = |s: u32| (s as usize) < tfunc.local_types.len();
        let op_ok = |op: TOp| match op {
            TOp::LoadLocal(s) => local(s),
            TOp::StoreLocal(s) => !object(s as usize) && local(s),
            TOp::AttrGet { site, out } => tfunc
                .attr_sites
                .get(site as usize)
                .is_some_and(|s| s.lane == out && !s.store),
            TOp::AttrSet { site } => tfunc.attr_sites.get(site as usize).is_some_and(|s| s.store),
            TOp::ListGet { elem } => scalar(elem),
            TOp::ListSet | TOp::BufGet { .. } | TOp::BufSet { .. } => true,
            op => inline_op_ok(op),
        };
        let mut blocks = Vec::with_capacity(tfunc.blocks.len());
        for (i, block) in tfunc.blocks.iter().enumerate() {
            if !block.stmts.iter().all(|st| op_ok(st.op)) {
                return None;
            }
            let term = match block.term {
                TTerm::Return if ret.is_some() => InlineTerm::Return,
                TTerm::ReturnNone if ret.is_none() => InlineTerm::ReturnNone,
                TTerm::Jump(t) => InlineTerm::Jump(t),
                TTerm::BranchFalse {
                    target,
                    fallthrough,
                } => InlineTerm::Branch {
                    yes: fallthrough,
                    no: target,
                },
                TTerm::BranchTrue {
                    target,
                    fallthrough,
                } => InlineTerm::Branch {
                    yes: target,
                    no: fallthrough,
                },
                TTerm::Deopt { .. } => InlineTerm::Restart,
                _ => return None,
            };
            if term.successors().any(|t| t <= i || t >= tfunc.blocks.len()) {
                return None;
            }
            blocks.push(InlineBlock {
                entry: block.entry_stack.clone(),
                ops: block.stmts.iter().map(|st| st.op).collect(),
                term,
            });
        }
        let assigned = {
            let mut slots: Vec<u32> = blocks
                .iter()
                .flat_map(|b| &b.ops)
                .filter_map(|op| match op {
                    TOp::StoreLocal(s) => Some(*s),
                    _ => None,
                })
                .collect();
            slots.sort_unstable();
            slots.dedup();
            slots
        };
        if assigned
            .iter()
            .any(|&s| !tfunc.local_types[s as usize].is_some_and(scalar))
        {
            return None;
        }
        let body = InlineMethod {
            blocks,
            locals: tfunc.local_types.clone(),
            assigned,
            params,
            ret,
            field_names: tfunc.attr_sites.iter().map(|s| s.name.clone()).collect(),
            field_lanes: tfunc.attr_sites.iter().map(|s| s.lane).collect(),
            field_store: tfunc.attr_sites.iter().map(|s| s.store).collect(),
            field_recv: tfunc.attr_sites.iter().map(|s| s.slot).collect(),
            field_at: vec![FieldAt::Unknown; tfunc.attr_sites.len()],
            recv_ver: vec![0; n],
            defaults: Vec::new(),
        };
        (body.locals_defined(n) && body.stores_last()).then_some(body)
    }

    /// Whether every local the body reads is one of its `n` parameters or
    /// was stored on each path to the read.
    fn locals_defined(&self, n: usize) -> bool {
        let mut at: Vec<Option<Vec<bool>>> = vec![None; self.blocks.len()];
        at[0] = Some((0..self.locals.len()).map(|s| s < n).collect());
        for (i, block) in self.blocks.iter().enumerate() {
            let Some(mut have) = at[i].take() else {
                continue;
            };
            for op in &block.ops {
                match *op {
                    TOp::LoadLocal(s) if !have[s as usize] => return false,
                    TOp::StoreLocal(s) => have[s as usize] = true,
                    _ => {}
                }
            }
            for t in block.term.successors() {
                match &mut at[t] {
                    Some(old) => old.iter_mut().zip(&have).for_each(|(o, h)| *o &= *h),
                    none => *none = Some(have.clone()),
                }
            }
        }
        true
    }

    /// Whether the body's stores can wait for the end of their block with
    /// nothing after that able to miss, and nothing reading what one of
    /// them would have changed (a read of a field stored through the same
    /// parameter takes the stored value instead).
    fn stores_last(&self) -> bool {
        let mut stored = vec![false; self.blocks.len()];
        for (i, block) in self.blocks.iter().enumerate() {
            if stored[i]
                && !(block.ops.iter().all(|&op| inline_op_sure(op))
                    && block.term != InlineTerm::Restart)
            {
                return false;
            }
            let mut fields: Vec<(usize, JitType)> = Vec::new();
            let mut items = false;
            // The lane of each value the block computes isn't tracked: a
            // stored field's own lane is what a later read must want.
            for op in &block.ops {
                match *op {
                    TOp::AttrSet { site } => {
                        let site = site as usize;
                        fields.push((site, self.field_lanes[site]));
                    }
                    TOp::ListSet | TOp::BufSet { .. } => items = true,
                    TOp::ListGet { .. } | TOp::BufGet { .. } if items => return false,
                    TOp::AttrGet { site, out } => {
                        let site = site as usize;
                        let stale = fields.iter().any(|&(s, lane)| {
                            self.field_names[s] == self.field_names[site]
                                && (self.field_recv[s] != self.field_recv[site] || lane != out)
                        });
                        if stale {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
            if stored[i] || items || !fields.is_empty() {
                for t in block.term.successors() {
                    stored[t] = true;
                }
            }
        }
        true
    }

    /// The names of the fields the body reads, by attribute site.
    #[must_use]
    pub fn field_names(&self) -> &[String] {
        &self.field_names
    }

    /// The lanes of the fields the body reads, by attribute site.
    #[must_use]
    pub fn field_lanes(&self) -> &[JitType] {
        &self.field_lanes
    }

    /// Whether the body stores each field, by attribute site.
    #[must_use]
    pub fn field_stores(&self) -> &[bool] {
        &self.field_store
    }

    /// The parameter (`0` for `self`) each field is read off, by attribute
    /// site.
    #[must_use]
    pub fn field_receivers(&self) -> &[u32] {
        &self.field_recv
    }

    /// Where each field read finds its value (`at`, by attribute site), in
    /// an instance of the class each receiver must belong to: for `self`,
    /// the class the call site's guard pins, and for the object parameters,
    /// the one whose version `recv_ver` holds (by parameter, `self` first).
    /// A class's names and slot layout never move, so the version binds the
    /// positions for good. `None` when a field is unresolved, a receiver
    /// has no version to check, or the counts don't match.
    #[must_use]
    pub fn with_fields(mut self, at: Vec<FieldAt>, recv_ver: Vec<u64>) -> Option<Self> {
        if at.len() != self.field_at.len()
            || at.contains(&FieldAt::Unknown)
            || recv_ver.len() != self.recv_ver.len()
        {
            return None;
        }
        for (k, &r) in self.field_recv.iter().enumerate() {
            let method_self = r == 0 && self.params.len() < self.recv_ver.len();
            if !method_self && recv_ver.get(r as usize).is_none_or(|&v| v == 0) {
                return None;
            }
            // One receiver's slots are laid out over one layout.
            if let FieldAt::Slot { layout, .. } = at[k] {
                let other = self.field_recv.iter().zip(&at).any(|(&r2, a)| {
                    r2 == r && matches!(*a, FieldAt::Slot { layout: l2, .. } if l2 != layout)
                });
                if other || layout == 0 {
                    return None;
                }
            }
        }
        self.field_at = at;
        self.recv_ver = recv_ver;
        Some(self)
    }
}

impl CompiledFrame {
    /// Whether this frame has one bounded block of pure scalar operations.
    /// It cannot access pins or namespaces or run a poll. Its only helpers
    /// are context-free math intrinsics; the caller must validate global and
    /// math guards before entry. Its exits are a scalar return or a numeric
    /// deopt after which the pure body can be restarted.
    #[must_use]
    pub fn is_scalar_leaf(&self) -> bool {
        self.scalar_leaf
    }

    /// This frame as a direct-call target taking `arg_count` arguments:
    /// a scalar leaf with no global or math guards (so nothing about
    /// the namespace can invalidate it) and scalar parameter lanes. A
    /// caller compiled on the same engine calls it in native code; its
    /// numeric deopt restarts the call through the ordinary path.
    #[must_use]
    pub fn direct_leaf(&self, arg_count: u32) -> Option<DirectLeaf> {
        let scalar = |t: JitType| matches!(t, JitType::Int | JitType::Float | JitType::Bool);
        if !self.scalar_leaf || !self.global_guards.is_empty() || !self.math_guards.is_empty() {
            return None;
        }
        let ret = self.ret_lane.filter(|&t| scalar(t))?;
        let params = self
            .local_types
            .get(..arg_count as usize)?
            .iter()
            .map(|t| t.filter(|&t| scalar(t)))
            .collect::<Option<Vec<_>>>()?;
        Some(DirectLeaf {
            code: self.code,
            n_locals: self.n_locals,
            max_stack: self.max_stack,
            defaults: vec![None; params.len()],
            params,
            ret,
            receiver: false,
        })
    }

    /// This frame as the direct-call target of a method taking
    /// `arg_count` parameters, `self` included: a [`Self::direct_leaf`]
    /// whose body never reads `self` (its slot has no lane), so a guarded
    /// method call enters it with the remaining parameters alone. The
    /// caller's guard (the receiver's class version, no instance
    /// attribute shadowing the name, the function's `__code__`) is what
    /// binds the call to this body.
    #[must_use]
    pub fn direct_method_leaf(&self, arg_count: u32) -> Option<DirectLeaf> {
        if arg_count == 0 || self.local_types.first().copied().flatten().is_some() {
            return None;
        }
        let scalar = |t: JitType| matches!(t, JitType::Int | JitType::Float | JitType::Bool);
        if !self.scalar_leaf || !self.global_guards.is_empty() || !self.math_guards.is_empty() {
            return None;
        }
        let ret = self.ret_lane.filter(|&t| scalar(t))?;
        let params = self
            .local_types
            .get(1..arg_count as usize)?
            .iter()
            .map(|t| t.filter(|&t| scalar(t)))
            .collect::<Option<Vec<_>>>()?;
        Some(DirectLeaf {
            code: self.code,
            n_locals: self.n_locals,
            max_stack: self.max_stack,
            defaults: vec![None; params.len()],
            params,
            ret,
            receiver: true,
        })
    }

    /// `(generic, total)` statement counts: how many of the compiled
    /// statements go through the interpreter's generic object protocol
    /// (dynamic calls and attribute accesses).
    #[must_use]
    pub fn op_mix(&self) -> (u32, u32) {
        let m = self.op_mix;
        (m.dyn_calls + m.dyn_attrs + m.dyn_other, m.total)
    }

    /// The statement counts by kind behind [`Self::op_mix`].
    #[must_use]
    pub fn op_kinds(&self) -> OpMix {
        self.op_mix
    }

    /// Enter the compiled frame.
    ///
    /// # Safety
    ///
    /// `frame` must point to a fully-initialised [`JitFrame`] whose
    /// `locals` / `stack_spill` / `stack_tags` buffers are at least
    /// `n_locals` / `max_stack` wide, and the owning [`JitEngine`] must
    /// still be alive (its `JITModule` backs this function pointer).
    #[must_use]
    pub unsafe fn enter(&self, frame: *mut JitFrame) -> JitStatus {
        // SAFETY: the caller upholds the buffer-size and liveness
        // invariants documented above; the function pointer was produced
        // by `JITModule::get_finalized_function` for this exact signature.
        let raw = unsafe { (self.func)(frame) };
        JitStatus::from_raw(raw)
    }
}

/// Lowers frames and installs their code, keeping the function buffer.
/// Dropping the engine unmaps its code.
pub struct JitEngine {
    func: Function,
    code: weavepy_codegen::CodeArena,
    ptr_ty: Type,
    next_id: u32,
}

impl std::fmt::Debug for JitEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitEngine")
            .field("ptr_ty", &self.ptr_ty)
            .field("next_id", &self.next_id)
            .finish_non_exhaustive()
    }
}

impl JitEngine {
    /// Build a fresh engine for the host target. Returns `None` if the
    /// host ISA can't be configured (e.g. an unsupported platform), in
    /// which case the VM simply never tiers up.
    #[must_use]
    pub fn new() -> Option<JitEngine> {
        if !weavepy_codegen::SUPPORTED {
            return None;
        }
        Some(JitEngine {
            func: Function::new(),
            code: weavepy_codegen::CodeArena::new(),
            ptr_ty: types::I64,
            next_id: 0,
        })
    }

    /// Drop the function for an empty one: clearing it keeps its buffers'
    /// capacity, the largest function's size, for the rest of the thread.
    fn release(&mut self) {
        self.func = Function::new();
    }

    /// Analyze and compile a code object. `resolve` reports what each
    /// `LOAD_GLOBAL` name currently resolves to (see
    /// [`ResolvedGlobal`]); the caller must re-validate every resolution
    /// listed in [`CompiledFrame::global_guards`] before each entry.
    /// Returns the compiled frame, or the [`JitVerdict`] explaining why
    /// the code is not JITable.
    pub fn compile(
        &mut self,
        code: &CodeObject,
        resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    ) -> Result<CompiledFrame, JitVerdict> {
        self.compile_with_probe(code, resolve, &mut |_| None)
    }

    /// [`Self::compile`] with a pinned-list lane probe (RFC 0061 WS5):
    /// `probe_list` reports the observed homogeneous element lane of a
    /// subscripted local in the requesting activation.
    pub fn compile_with_probe(
        &mut self,
        code: &CodeObject,
        resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
        probe_list: &mut dyn FnMut(u32) -> Option<JitType>,
    ) -> Result<CompiledFrame, JitVerdict> {
        self.compile_with_probes(code, resolve, probe_list, &mut |_, _, _| None)
    }

    /// [`Self::compile_with_probe`] with an attribute-site probe
    /// (RFC 0065 WS5): `probe_attr(slot, name, store)` reports the
    /// observed scalar value lane of an eligible instance-dict
    /// attribute on the local currently in `slot`.
    pub fn compile_with_probes(
        &mut self,
        code: &CodeObject,
        resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
        probe_list: &mut dyn FnMut(u32) -> Option<JitType>,
        probe_attr: &mut dyn FnMut(u32, &str, bool) -> Option<JitType>,
    ) -> Result<CompiledFrame, JitVerdict> {
        let tfunc = crate::analyze::analyze_with_probes(code, resolve, probe_list, probe_attr)?;
        self.compile_tfunc(&tfunc)
    }

    /// [`Self::compile_with_probes`] with the full probe bundle
    /// (RFC 0069 WS1/WS2 adds the method-resolution and math-module
    /// probes).
    pub fn compile_frame(
        &mut self,
        code: &CodeObject,
        resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
        probes: &mut Probes<'_>,
    ) -> Result<CompiledFrame, JitVerdict> {
        self.compile_frame_direct(
            code,
            resolve,
            probes,
            &mut |_| None,
            &mut |_| None,
            &mut |_, _, _| None,
            &mut |_| SiteLayout::default(),
            &mut |_| false,
        )
    }

    /// [`Self::compile_frame`] with the direct-call targets of the callee
    /// tokens: `direct(token)` names a scalar leaf compiled on this
    /// engine (see [`CompiledFrame::direct_leaf`]) that a matching call
    /// site enters in native code, `direct_method(token)` one a matching
    /// method site enters once its guard holds (see
    /// [`CompiledFrame::direct_method_leaf`]), and `inline_method(token,
    /// lanes, pc)` the body the method site whose call is at `pc`, passing
    /// arguments of those lanes, runs in line once its guard holds (see
    /// [`InlineMethod::of`]). `slot_member(site)` says whether an attribute
    /// site's receiver keeps the attribute in a laid-out member slot (see
    /// [`AttrSiteMeta::slot_member`]), and whether the site has a position
    /// compiled code reads or writes in line (see
    /// [`AttrSiteMeta::in_line`]). `getter_site(pc)` says whether the
    /// attribute read at `pc` has been running a `property`'s getter (see
    /// [`getter_bound`]).
    #[allow(clippy::too_many_arguments)]
    pub fn compile_frame_direct(
        &mut self,
        code: &CodeObject,
        resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
        probes: &mut Probes<'_>,
        direct: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
        direct_method: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
        inline_method: &mut dyn FnMut(u32, &[JitType], u32) -> Option<InlineMethod>,
        slot_member: &mut dyn FnMut(&AttrSiteMeta) -> SiteLayout,
        getter_site: &mut dyn FnMut(u32) -> bool,
    ) -> Result<CompiledFrame, JitVerdict> {
        let tfunc = analyze_admitted(code, resolve, probes, slot_member, getter_site)?;
        self.compile_tfunc_methods(&tfunc, direct, direct_method, inline_method)
    }

    /// [`Self::compile_frame_direct`] on the engine in `engine`, built
    /// (see [`Self::new`]) only once the analysis admits the code: code
    /// the analysis rejects never pays for building one. When the host
    /// can't have one, `engine` stays empty and the verdict is
    /// [`NO_HOST_ENGINE`].
    #[allow(clippy::too_many_arguments)]
    pub fn compile_frame_lazily(
        engine: &mut Option<JitEngine>,
        code: &CodeObject,
        resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
        probes: &mut Probes<'_>,
        direct: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
        direct_method: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
        inline_method: &mut dyn FnMut(u32, &[JitType], u32) -> Option<InlineMethod>,
        slot_member: &mut dyn FnMut(&AttrSiteMeta) -> SiteLayout,
        getter_site: &mut dyn FnMut(u32) -> bool,
    ) -> Result<CompiledFrame, JitVerdict> {
        let tfunc = analyze_admitted(code, resolve, probes, slot_member, getter_site)?;
        if engine.is_none() {
            *engine = JitEngine::new();
        }
        let Some(engine) = engine.as_mut() else {
            return Err(JitVerdict::UnsupportedOpcode(NO_HOST_ENGINE));
        };
        engine.compile_tfunc_methods(&tfunc, direct, direct_method, inline_method)
    }

    /// Compile an already-analyzed [`TFunc`] (also the unit-test entry).
    pub fn compile_tfunc(&mut self, tfunc: &TFunc) -> Result<CompiledFrame, JitVerdict> {
        self.compile_tfunc_direct(tfunc, &mut |_| None)
    }

    /// [`Self::compile_tfunc`] with direct-call targets (see
    /// [`Self::compile_frame_direct`]).
    pub fn compile_tfunc_direct(
        &mut self,
        tfunc: &TFunc,
        direct: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
    ) -> Result<CompiledFrame, JitVerdict> {
        self.compile_tfunc_methods(tfunc, direct, &mut |_| None, &mut |_, _, _| None)
    }

    /// [`Self::compile_tfunc_direct`] with direct method targets (see
    /// [`Self::compile_frame_direct`]).
    pub fn compile_tfunc_methods(
        &mut self,
        tfunc: &TFunc,
        direct: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
        direct_method: &mut dyn FnMut(u32) -> Option<DirectLeaf>,
        inline_method: &mut dyn FnMut(u32, &[JitType], u32) -> Option<InlineMethod>,
    ) -> Result<CompiledFrame, JitVerdict> {
        // These operations each lower to a dedicated embedder helper.
        // Reject missing registrations before embedding an absolute address.
        for stmt in tfunc.blocks.iter().flat_map(|block| &block.stmts) {
            let required = match stmt.op {
                TOp::PushConstStr { .. } => Some((
                    runtime::const_str_helper_addr(),
                    "str constant (no helper registered)",
                )),
                TOp::PushConstTuple { .. } => Some((
                    runtime::const_tuple_helper_addr(),
                    "tuple constant (no helper registered)",
                )),
                TOp::TupleLen => Some((
                    runtime::tuple_len_helper_addr(),
                    "tuple length (no helper registered)",
                )),
                TOp::UnboxInt { .. } => Some((
                    runtime::unbox_int_helper_addr(),
                    "integer guard (no helper registered)",
                )),
                TOp::UnboxFloat { .. } => Some((
                    runtime::unbox_float_helper_addr(),
                    "float guard (no helper registered)",
                )),
                TOp::DynBinary { .. } => Some((
                    runtime::dyn_binop_helper_addr(),
                    "generic binary op (no helper registered)",
                )),
                TOp::DynCompare { .. } => Some((
                    runtime::dyn_compare_helper_addr(),
                    "generic comparison (no helper registered)",
                )),
                TOp::DynGetItem => Some((
                    runtime::dyn_getitem_helper_addr(),
                    "generic subscript (no helper registered)",
                )),
                TOp::DynSetItem => Some((
                    runtime::dyn_setitem_helper_addr(),
                    "generic item store (no helper registered)",
                )),
                TOp::DynUnary { .. } => Some((
                    runtime::dyn_unary_helper_addr(),
                    "generic unary op (no helper registered)",
                )),
                TOp::CallDyn {
                    int_result: true, ..
                } => Some((
                    runtime::call_dyn_int_helper_addr(),
                    "integer call (no helper registered)",
                )),
                _ => None,
            };
            if let Some((0, reason)) = required {
                return Err(JitVerdict::UnsupportedOpcode(reason));
            }
        }
        // A frame with native Python-to-Python calls needs the embedder's
        // call helper burned in (RFC 0059 WS3).
        if !tfunc.callee_spans.is_empty() && runtime::call_py_helper_addr() == 0 {
            return Err(JitVerdict::UnsupportedOpcode("CALL (no helper registered)"));
        }
        // RFC 0061 WS5 — likewise for the pinned-list helpers.
        let has_list_ops = tfunc.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|s| matches!(s.op, TOp::ListGet { .. } | TOp::ListSet))
        });
        if has_list_ops
            && (runtime::list_get_helper_addr() == 0 || runtime::list_set_helper_addr() == 0)
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "SUBSCR (no list helper registered)",
            ));
        }
        // RFC 0065 WS5 — the length/append and attribute helpers.
        let has_list_extra = tfunc.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|s| matches!(s.op, TOp::ListLen | TOp::ListAppend))
        });
        if has_list_extra
            && (runtime::list_len_helper_addr() == 0 || runtime::list_append_helper_addr() == 0)
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "len/append (no helper registered)",
            ));
        }
        let has_attr_ops = tfunc.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|s| matches!(s.op, TOp::AttrGet { .. } | TOp::AttrSet { .. }))
        });
        if has_attr_ops
            && (runtime::attr_get_helper_addr() == 0 || runtime::attr_set_helper_addr() == 0)
        {
            return Err(JitVerdict::UnsupportedOpcode("ATTR (no helper registered)"));
        }
        // RFC 0069 WS1 — the method-call helper.
        if !tfunc.method_sites.is_empty() && runtime::call_method_helper_addr() == 0 {
            return Err(JitVerdict::UnsupportedOpcode(
                "CALL method (no helper registered)",
            ));
        }
        // RFC 0069 WS2 — the libm-backed sin/cos and the Python-
        // semantics float floor-div / mod helpers.
        let needs_math_unary = tfunc.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|s| matches!(s.op, TOp::MathIntrinsic(MathFunc::Sin | MathFunc::Cos)))
        });
        if needs_math_unary
            && (runtime::math_sin_helper_addr() == 0 || runtime::math_cos_helper_addr() == 0)
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "math sin/cos (no helper registered)",
            ));
        }
        for b in &tfunc.blocks {
            for st in &b.stmts {
                let missing = match st.op {
                    TOp::MathIntrinsic(
                        f @ (MathFunc::Exp | MathFunc::Log | MathFunc::Tan | MathFunc::Atan),
                    ) => runtime::math_unary_helper_addr(f) == 0,
                    TOp::StrOrd | TOp::StrOrdAt | TOp::StrChr => {
                        runtime::str_ord_helper_addr() == 0
                    }
                    TOp::BufGet { .. } | TOp::BufSet { .. } | TOp::BufLen { .. } => {
                        runtime::buf_items_helper_addr() == 0
                    }
                    _ => false,
                };
                if missing {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "typed builtin (no helper registered)",
                    ));
                }
            }
        }
        // RFC 0074 — the frame-coverage helpers (obj globals, the
        // opaque-call lane, dynamic attributes, generic/pair
        // iteration, str %-format and slice), checked as a group.
        let needs_wave10 = tfunc.blocks.iter().any(|b| {
            matches!(b.term, crate::ir::TTerm::ForIterPair { .. })
                || b.stmts.iter().any(|s| {
                    matches!(
                        s.op,
                        TOp::PushGlobalObj { .. }
                            | TOp::CallDyn { .. }
                            | TOp::DynAttrGet { .. }
                            | TOp::DynAttrSet { .. }
                            | TOp::StrMod
                            | TOp::StrSlice { .. }
                            | TOp::IterCapture {
                                materialize: true,
                                ..
                            }
                    )
                })
        });
        if needs_wave10
            && (runtime::call_dyn_helper_addr() == 0
                || runtime::dyn_attr_get_helper_addr() == 0
                || runtime::dyn_attr_set_helper_addr() == 0
                || runtime::global_obj_helper_addr() == 0
                || runtime::iter_new_helper_addr() == 0
                || runtime::iter_next_pair_helper_addr() == 0
                || runtime::str_mod_helper_addr() == 0
                || runtime::str_slice_helper_addr() == 0)
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "frame coverage (no helper registered)",
            ));
        }
        if runtime::is_obj_helper_addr() == 0
            && tfunc
                .blocks
                .iter()
                .any(|b| b.stmts.iter().any(|s| matches!(s.op, TOp::IsObj { .. })))
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "IS_OP (no helper registered)",
            ));
        }
        let needs_float_divmod = tfunc.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|s| matches!(s.op, TOp::FloatArith(ArithKind::FloorDiv | ArithKind::Mod)))
        });
        if needs_float_divmod
            && (runtime::float_floordiv_helper_addr() == 0 || runtime::float_mod_helper_addr() == 0)
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "float floordiv/mod (no helper registered)",
            ));
        }
        self.func.clear();

        // Signature: (frame: ptr) -> i64.
        self.func.signature.params.push(AbiParam::new(self.ptr_ty));
        self.func.signature.returns.push(AbiParam::new(types::I64));
        let name = format!("wpjit_{}", self.next_id);
        self.next_id += 1;
        // Every compiled frame has this signature: a direct call of one
        // (the frame itself, or a leaf) names it.
        let own_sig = self.func.signature.clone();
        let import = |func: &mut Function, target: FuncTarget| -> FuncRef {
            let mut b = weavepy_codegen::FunctionBuilder::new(func);
            let sig = b.import_signature(own_sig.clone());
            b.import_function(ExtFuncData { target, sig })
        };
        // A scalar frame calls itself directly.
        let self_func = (runtime::self_call_helper_addrs().is_some()
            && self_direct_eligible(tfunc)
            && crate::lower::own_pin_count(tfunc) == 0)
            .then(|| import(&mut self.func, FuncTarget::SelfFn));
        // Direct leaf targets, per call token whose sites agree with the
        // leaf's arity and result lane (the lowering checks the argument
        // lanes at each site).
        let mut leaves: Vec<(u32, FuncRef, DirectLeaf)> = Vec::new();
        if runtime::self_call_helper_addrs().is_some() {
            for stmt in tfunc.blocks.iter().flat_map(|b| &b.stmts) {
                // A site that leaves parameters out binds the defaults the
                // leaf carries (checked per site by the lowering).
                let (token, argc, ret) = match stmt.op {
                    TOp::CallPy {
                        token,
                        argc,
                        ret,
                        is_self: false,
                    } => (token, argc, ret),
                    TOp::CallPyKw {
                        token,
                        argc,
                        kwc,
                        ret,
                        ..
                    } => (token, argc + kwc, ret),
                    _ => continue,
                };
                if leaves.iter().any(|(t, ..)| *t == token) {
                    continue;
                }
                if let Some(leaf) = direct(token) {
                    if leaf.params.len() >= argc as usize && leaf.ret == ret {
                        let fref = import(&mut self.func, FuncTarget::Addr(leaf.code));
                        leaves.push((token, fref, leaf));
                    }
                }
            }
        }

        // Direct method targets, per method token whose sites pass the
        // leaf's parameters (lanes checked per site) and expect its result
        // lane.
        if runtime::self_call_helper_addrs().is_some() && runtime::method_enter_helper_addr() != 0 {
            let mut seen: Vec<u32> = Vec::new();
            for stmt in tfunc.blocks.iter().flat_map(|b| &b.stmts) {
                let TOp::CallMethod {
                    token,
                    argc,
                    ret: crate::ir::MethodRet::Scalar(ret),
                } = stmt.op
                else {
                    continue;
                };
                if token & runtime::METHOD_NATIVE != 0 || seen.contains(&token) {
                    continue;
                }
                seen.push(token);
                if let Some(leaf) = direct_method(token) {
                    if leaf.receiver && leaf.params.len() == argc as usize && leaf.ret == ret {
                        let fref = import(&mut self.func, FuncTarget::Addr(leaf.code));
                        leaves.push((token, fref, leaf));
                    }
                }
            }
        }

        let built = build_function(
            &mut self.func,
            tfunc,
            self.ptr_ty,
            self_func,
            leaves
                .into_iter()
                .map(|(token, fref, leaf)| crate::lower::LeafTarget {
                    token,
                    func: fref,
                    n_locals: leaf.n_locals,
                    max_stack: leaf.max_stack,
                    params: leaf.params,
                    defaults: leaf.defaults,
                    receiver: leaf.receiver,
                })
                .collect(),
            inline_method,
        );
        if !built.sound {
            self.release();
            return Err(JitVerdict::NotConverged);
        }
        if built.called_leaf && tfunc.leaves_in_line {
            self.release();
            return Err(JitVerdict::UnsupportedOpcode("object-element loop"));
        }
        if std::env::var_os("WEAVEPY_JIT_CLIF_DUMP").is_some() {
            eprintln!("jit ir {name}:\n{}", self.func.display());
        }
        let stats = std::env::var_os("WEAVEPY_JIT_CLIF_STATS").is_some();
        let t0 = stats.then(std::time::Instant::now);
        let n_insts = self.func.dfg.num_insts();
        let mut func = mem::take(&mut self.func);
        let built = weavepy_codegen::compile(&mut func).and_then(|bytes| self.code.install(&bytes));
        self.func = func;
        self.release();
        let code_ptr = built.map_err(|_| JitVerdict::NotConverged)?;
        if let Some(t0) = t0 {
            eprintln!("jit compile {name}: {n_insts} insts in {:?}", t0.elapsed());
        }
        // SAFETY: `code_ptr` is the entry of machine code generated for
        // exactly the `(*mut JitFrame) -> i64` signature declared above,
        // in a code arena never freed.
        let func: NativeFn = unsafe { mem::transmute::<*const u8, NativeFn>(code_ptr) };

        let has_loop = tfunc.blocks.iter().enumerate().any(|(bi, b)| match b.term {
            TTerm::ForRange { .. }
            | TTerm::ForList { .. }
            | TTerm::ForLists { .. }
            | TTerm::ForIter { .. }
            | TTerm::ForIterPair { .. } => true,
            TTerm::Jump(t) => t <= bi,
            TTerm::BranchFalse {
                target,
                fallthrough,
            }
            | TTerm::BranchTrue {
                target,
                fallthrough,
            } => target <= bi || fallthrough <= bi,
            _ => false,
        });
        let round_trips = tfunc.blocks.iter().flat_map(|b| &b.stmts).any(|s| {
            matches!(
                s.op,
                TOp::CallDyn { .. }
                    | TOp::DynAttrGet { .. }
                    | TOp::DynAttrSet { .. }
                    | TOp::ContainsDyn { .. }
                    | TOp::DynBinary { .. }
                    | TOp::DynCompare { .. }
                    | TOp::DynGetItem
                    | TOp::DynSetItem
                    | TOp::DynUnary { .. }
            )
        });
        // A loop-free body taking an object (a recursive tree walk's
        // node): the frame JIT's direct calls run it in a fraction of the
        // native entry's cost (a context, pins and buffers per level:
        // 2.9x on a binary tree's insert), and tier-2's native callers
        // still call it natively.
        let obj_in = !has_loop
            && tfunc.livein_locals.iter().any(|&s| {
                tfunc.local_types.get(s as usize).copied().flatten() == Some(JitType::Obj)
            });
        let interp_entry = (has_loop || !round_trips) && tfunc.pc0_entry && !obj_in;
        Ok(CompiledFrame {
            func,
            livein: tfunc.livein_locals.clone(),
            local_types: tfunc.local_types.clone(),
            max_stack: tfunc.max_stack,
            own_pins: crate::lower::own_pin_count(tfunc),
            n_locals: tfunc.n_locals,
            global_guards: tfunc.global_guards.clone(),
            range_loops: tfunc.range_loops.clone(),
            tables: tfunc.tables.clone(),
            list_loops: tfunc.list_loops.clone(),
            buf_slots: tfunc.buf_slots.clone(),
            iter_loops: tfunc.iter_loops.clone(),
            comp_saved: tfunc.comp_saved.clone(),
            comp_target_slots: tfunc.comp_target_slots.clone(),
            cold_exits: tfunc.cold_exits.clone(),
            region_exits: tfunc.region_exits.clone(),
            region_roots: tfunc.region_roots.clone(),
            stayed_heads: tfunc.stayed_heads.clone(),
            env_heads: tfunc.env_heads.clone(),
            interp_entry,
            obj_leaf: obj_in,
            callee_spans: tfunc.callee_spans.clone(),
            len_spans: tfunc.len_spans.clone(),
            method_spans: tfunc.method_spans.clone(),
            attr_sites: tfunc.attr_sites.clone(),
            method_sites: tfunc.method_sites.clone(),
            str_method_sites: tfunc.str_method_sites.clone(),
            str_method_spans: tfunc.str_method_spans.clone(),
            math_guards: tfunc.math_guards.clone(),
            math_spans: tfunc.math_spans.clone(),
            null_spans: tfunc.null_spans.clone(),
            osr_entries: tfunc.osr_entries.clone(),
            resume_entries: tfunc.resume_entries.clone(),
            max_call_args: tfunc.max_call_args,
            ret_lane: tfunc.ret_lane,
            ret_none: tfunc.ret_none,
            scalar_leaf: is_scalar_leaf(tfunc),
            op_mix: op_mix(tfunc),
            code: code_ptr as usize,
        })
    }
}

/// Whether native code would cost a loop-free body more than it saves:
/// it makes a dynamic Python call, which from native code takes the
/// interpreter's generic call path (a nested run instead of the inline
/// activation an interpreted caller uses), while the compile itself is
/// the largest cost a short-lived method ever pays.
fn calls_dynamically(tfunc: &TFunc) -> bool {
    let has_loop = !tfunc.range_loops.is_empty()
        || !tfunc.list_loops.is_empty()
        || !tfunc.iter_loops.is_empty()
        || tfunc.blocks.iter().enumerate().any(|(i, b)| {
            use crate::ir::TTerm;
            match b.term {
                TTerm::Jump(t) => t as usize <= i,
                TTerm::BranchFalse {
                    target,
                    fallthrough,
                }
                | TTerm::BranchTrue {
                    target,
                    fallthrough,
                } => target as usize <= i || fallthrough as usize <= i,
                _ => false,
            }
        });
    if has_loop {
        return false;
    }
    op_mix(tfunc).dyn_calls > 0
}

/// Whether `tfunc`'s loops run operations generic often enough that
/// native code would run them slower than the interpreter (see
/// [`generic_share_limit`]): each generic operation (a dynamic call or
/// attribute access, an operation on a value of no known type) goes
/// through a helper that redoes the lookups the interpreter's caches
/// remember, while each typed one saves only a dispatch. A loop-free
/// body is left alone: other compiled code calls it directly.
/// What the embedder knows of an attribute site's storage when its code
/// is compiled (see [`AttrSiteMeta::slot_member`],
/// [`AttrSiteMeta::in_line`] and [`AttrSiteMeta::position`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct SiteLayout {
    pub slot_member: bool,
    pub in_line: bool,
    pub position: Option<(u64, u32, usize)>,
}

/// The [`JitEngine::compile_frame_lazily`] verdict for a host the code
/// generator can't target.
pub const NO_HOST_ENGINE: &str = "no code generator for the host";

/// Analyze `code` for [`JitEngine::compile_frame_direct`] and apply the
/// admission rules that need no code generator.
fn analyze_admitted(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    probes: &mut Probes<'_>,
    slot_member: &mut dyn FnMut(&AttrSiteMeta) -> SiteLayout,
    getter_site: &mut dyn FnMut(u32) -> bool,
) -> Result<TFunc, JitVerdict> {
    let mut tfunc = crate::analyze::analyze_frame(code, resolve, probes)?;
    for site in &mut tfunc.attr_sites {
        let layout = slot_member(site);
        site.slot_member = layout.slot_member;
        site.in_line = layout.in_line;
        site.position = layout.position;
    }
    // A callee's analysis ran out of work budget: what this one made of
    // the callee (an untyped call) reflects the budget, not the code.
    if crate::analyze::work_short() {
        return Err(JitVerdict::ProbeMiss(crate::analyze::OVER_BUDGET));
    }
    if calls_dynamically(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("dynamic call (loop-free)"));
    }
    // An attribute's list or buffer, read once: pinning it costs a body
    // without a loop more than native code saves it (`def get(self, i):
    // return self.items[i]` ran at 860 instructions a call against the
    // frame JIT's 280).
    if !has_loop(&tfunc)
        && tfunc
            .attr_sites
            .iter()
            .any(|s| s.buf.is_some() || s.lane.is_list())
    {
        return Err(JitVerdict::UnsupportedOpcode(
            "attribute container (loop-free)",
        ));
    }
    if mostly_generic(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("mostly generic operations"));
    }
    if attr_bound(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("attribute-bound loop"));
    }
    if call_bound(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("call-bound loop"));
    }
    if getter_bound(&tfunc, getter_site) {
        return Err(JitVerdict::UnsupportedOpcode("property-bound loop"));
    }
    if method_bound(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("method-bound loop"));
    }
    if unpacks_pairs(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("tuple-target loop"));
    }
    op_mix(&tfunc);
    let steps = steps_objects(&tfunc);
    tfunc.leaves_in_line = steps == ObjectSteps::LeavesInLine;
    if steps == ObjectSteps::TooMany {
        return Err(JitVerdict::UnsupportedOpcode("object-element loop"));
    }
    if builds_containers(&tfunc) {
        op_mix(&tfunc);
        return Err(JitVerdict::UnsupportedOpcode("container-building loop"));
    }
    if chases_pointers(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("pointer-chasing loop"));
    }
    if indexes_objects(&tfunc) {
        return Err(JitVerdict::UnsupportedOpcode("object-index loop"));
    }
    Ok(tfunc)
}

/// Whether `tfunc`'s loops read items of no known type (`names[i]` of a
/// list of strings, `rows[i]` of a list of lists) with too little typed
/// work to repay the reads. Such a read goes through a helper that
/// unpacks its staged operands and pins its result (a table entry the
/// activation holds until it leaves, and leaves for every 512 of them),
/// where the frame JIT's read counts a reference: `for i in range(n): v
/// = l[i & 7]` ran at 327 instructions an iteration in tier 2 against 176
/// in the frame JIT. The frame JIT runs such code instead, unless the
/// loops do enough typed arithmetic for each read or make a typed Python
/// call (as for [`steps_objects`]).
///
/// A store into, or a membership test of, a container of no known type
/// counts as a read does: the helper runs the general protocol, where
/// the frame JIT's site remembers the container's kind and calls a
/// class's Python `__setitem__` or `__contains__` directly (`m[j] = j`
/// of an instance whose class defines `__setitem__`: 2,255 instructions
/// in tier 2 against 1,161; `j in m` of one with `__contains__`, 1,354
/// against 857; of a dict subclass's instance, 822 against 337; of a
/// dict or a set held in a local of unknown type, 264 against 217).
///
/// So does an attribute read off, or a store into, a receiver no path
/// follows (`xs[j].key`, `xs[j].key = v`): the general attribute call
/// costs some 340 instructions where the frame JIT reads a laid-out
/// member in line (a scan for the smallest `xs[j].key`, 1,234
/// instructions an iteration in tier 2 against 323).
/// `WEAVEPY_T2_DYNATTR=0` leaves those out of the count.
fn indexes_objects(tfunc: &TFunc) -> bool {
    use crate::ir::TOp;
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed) || !has_loop(tfunc) {
        return false;
    }
    static DYN_ATTRS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let dyn_attrs =
        *DYN_ATTRS.get_or_init(|| std::env::var_os("WEAVEPY_T2_DYNATTR").is_none_or(|v| v != "0"));
    let weigh = |blocks: &[crate::ir::TBlock]| {
        let (mut reads, mut typed) = (0usize, 0usize);
        for st in blocks.iter().flat_map(|b| &b.stmts) {
            match st.op {
                TOp::DynGetItem | TOp::DynSetItem | TOp::ContainsDyn { .. } => reads += 1,
                TOp::DynAttrGet { .. }
                    if dyn_attrs && !tfunc.null_spans.iter().any(|s| s.live_from == st.pc) =>
                {
                    reads += 1;
                }
                TOp::DynAttrSet { .. } if dyn_attrs => reads += 1,
                TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. }
                    if tfunc.py_dyn_calls.binary_search(&st.pc).is_err()
                        && tfunc.leaf_calls.binary_search(&st.pc).is_err() =>
                {
                    typed += call_weight();
                }
                op if op.is_typed_work() => typed += 1,
                _ => {}
            }
        }
        reads > 0 && typed < reads * PAIR_LOOP_TYPED_WORK
    };
    // Each loop by its own blocks: an inner loop of such reads isn't
    // repaid by the typed work of the loop around it, which runs once for
    // all its passes (`for i in range(n): m = Table(); for j in keys: m[j]
    // = j`, whose constructor is a typed call).
    loop_spans(tfunc)
        .into_iter()
        .any(|(top, end)| weigh(&tfunc.blocks[top..=end]))
}

/// The block ranges `(top, end)` of `tfunc`'s loops, one for each back
/// edge (blocks are in instruction order).
fn loop_spans(tfunc: &TFunc) -> Vec<(usize, usize)> {
    use crate::ir::TTerm;
    let mut spans = Vec::new();
    for (i, b) in tfunc.blocks.iter().enumerate() {
        let back = |t: usize| (t <= i).then_some(t);
        let top = match b.term {
            TTerm::Jump(t) => back(t),
            TTerm::BranchFalse {
                target,
                fallthrough,
            }
            | TTerm::BranchTrue {
                target,
                fallthrough,
            } => back(target).into_iter().chain(back(fallthrough)).min(),
            _ => None,
        };
        if let Some(top) = top {
            spans.push((top, i));
        }
    }
    spans
}

/// Whether `tfunc`'s loops walk a linked structure (`n = n.next`, `node =
/// node.left`) with too little typed work to repay the walk. Each new
/// object such a read yields pins (a table entry the activation holds
/// until it leaves, appended through the read's helper), about 270
/// instructions a step where the frame JIT, which counts references
/// instead, reads the field in line: `while n is not None: t += n.v; n =
/// n.nxt` ran at 486 instructions a node in tier 2 against 185 in the
/// frame JIT. The frame JIT runs such code instead, unless the loops do
/// enough typed arithmetic or make a typed Python call (which tier 2
/// makes natively, as for [`steps_objects`]: `richards`' scheduler walks
/// its task list by `t = t.link` between such calls).
fn chases_pointers(tfunc: &TFunc) -> bool {
    use crate::ir::TOp;
    use crate::value::JitType;
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed) || !has_loop(tfunc) {
        return false;
    }
    let (mut chases, mut typed) = (false, 0usize);
    for b in loop_blocks(tfunc) {
        for (k, st) in b.stmts.iter().enumerate() {
            match st.op {
                // `x = x.attr` of the object lane: a load of the local, the
                // read, and the store back.
                TOp::AttrGet {
                    out: JitType::Obj, ..
                } => {
                    let before = k.checked_sub(1).map(|j| b.stmts[j].op);
                    let after = b.stmts.get(k + 1).map(|s| s.op);
                    if let (Some(TOp::LoadLocal(x)), Some(TOp::StoreLocal(y))) = (before, after) {
                        chases |= x == y;
                    }
                }
                TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. }
                    if tfunc.py_dyn_calls.binary_search(&st.pc).is_err()
                        && tfunc.leaf_calls.binary_search(&st.pc).is_err() =>
                {
                    typed += call_weight();
                }
                op if op.is_typed_work() => typed += 1,
                _ => {}
            }
        }
    }
    chases && typed < PAIR_LOOP_TYPED_WORK
}

/// Whether `tfunc` runs a loop over a list of objects (instances, strings,
/// tuples) natively, or steps an opaque iterator, with too little typed
/// work to repay its step. Each
/// element pins (a table entry the activation holds until it leaves), so
/// a step costs several times the frame JIT's, which counts references
/// instead: `for p in points: pass` stepped at 290 instructions an element
/// against the frame JIT's 39. The frame JIT runs such code instead, as it
/// does a tuple-target loop (see [`unpacks_pairs`]); a body with enough
/// typed arithmetic, or a typed Python call (which tier 2 makes natively:
/// `richards`' `for t in tasks: t.run()` ran half again as long in the
/// frame JIT), keeps tier 2. Only the loop's own blocks count: a call that
/// built the list (`[P(i) for i in range(n)]`) doesn't repay its steps,
/// nor does a call of a small pure leaf method, whose body the frame JIT
/// puts in line where tier 2 runs it in the leaf evaluator (`for o in
/// objs: t += o.pick()` ran at a third of tier 2's cost in the frame JIT).
///
/// A loop whose body is done in line, its steps included, is tier 2's
/// whatever its typed work: `for t in tasks: t.n += 1` runs at 90 host
/// instructions an element against the frame JIT's 234. When that takes
/// the body of a small leaf method in line, the lowering has the last word
/// (see [`TFunc::leaves_in_line`]).
fn steps_objects(tfunc: &TFunc) -> ObjectSteps {
    use crate::ir::{TOp, TTerm};
    use crate::value::JitType;
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed) {
        return ObjectSteps::Few;
    }
    let mut leaves = false;
    let typed_work = |blocks: &[crate::ir::TBlock]| -> usize {
        blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .map(|s| match s.op {
                TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. }
                    if tfunc.py_dyn_calls.binary_search(&s.pc).is_err()
                        && tfunc.leaf_calls.binary_search(&s.pc).is_err() =>
                {
                    call_weight()
                }
                op if op.is_typed_work() => 1,
                _ => 0,
            })
            .sum()
    };
    // Whether everything a loop does is done in line, its steps included
    // (see `lower::own_steps`): arithmetic, fields, methods and branches.
    // An item kept in another variable (`best = t`) goes into that one's
    // pin; any other object kept takes a new pin, which a turn may do now
    // and then.
    let kept = crate::lower::own_kept(tfunc);
    let in_line = |blocks: std::ops::Range<usize>, first: usize| {
        let header = blocks.start;
        crate::runtime::pin_copy_helper_addr() != 0
            && blocks
                .flat_map(|b| tfunc.blocks[b].stmts.iter().map(move |s| (b, s)))
                .all(|(b, s)| match s.op {
                    TOp::AttrGet { site, .. } | TOp::AttrSet { site } => tfunc
                        .attr_sites
                        .get(site as usize)
                        .is_some_and(|s| s.in_line || s.buf.is_some() || s.lane.is_list()),
                    TOp::LoadLocal(_)
                    | TOp::PushConstInt(_)
                    | TOp::PushConstBool(_)
                    | TOp::PushConstFloat(_)
                    | TOp::ConstItem { .. }
                    | TOp::IntToFloatTos { .. }
                    | TOp::IntToFloatSecond { .. }
                    | TOp::IntNot
                    | TOp::Pop
                    | TOp::Dup { .. }
                    | TOp::Swap2
                    | TOp::SwapN { .. }
                    | TOp::GuardNotNone
                    | TOp::PushNone
                    | TOp::IsNone { .. }
                    | TOp::IsObj { .. }
                    | TOp::CallMethod { .. } => true,
                    TOp::CallPy { .. } => tfunc.leaf_calls.binary_search(&s.pc).is_ok(),
                    TOp::StoreLocal(slot) => {
                        tfunc.local_types.get(slot as usize) != Some(&Some(JitType::Obj))
                            || kept.iter().any(|k| k.slot == slot)
                            || skippable(tfunc, header, first, b)
                    }
                    op => op.is_typed_work(),
                })
    };
    // (Blocks are in instruction order: a loop's run from its header to
    // its exit.)
    let too_many = tfunc.blocks.iter().enumerate().any(|(h, b)| match b.term {
        TTerm::ForList {
            elem: JitType::Obj,
            body: first,
            exit,
            ..
        } => {
            let end = if exit > h { exit } else { tfunc.blocks.len() };
            let body = &tfunc.blocks[h..end];
            if typed_work(body) >= PAIR_LOOP_TYPED_WORK {
                return false;
            }
            leaves |= body
                .iter()
                .flat_map(|b| &b.stmts)
                .any(|s| tfunc.leaf_calls.binary_search(&s.pc).is_ok());
            !in_line(h..end, first)
        }
        // An opaque iterator's step (a tuple's, a dict's, a view's) is a
        // helper call through the iterator object, half again the frame
        // JIT's step, which reads the item where the loop stands and
        // stores it straight into the loop variable: `for x in tup: pass`
        // stepped at 143 instructions an item against the frame JIT's 95,
        // `for x in tup: t += x` at 145 against 132 and `for k in d: t +=
        // k` at 286 against 215, where three typed operations an item
        // (`t += x * x + x`) put tier 2 ahead, 151 against 169.
        // The verdict is the whole function's, so one that does typed
        // work outside the loop keeps tier 2 for it: a fixture whose three
        // counted loops over a deque's methods end in a `for x in stack:
        // total += x` lost 4% when that last loop sent all of it to the
        // frame JIT.
        TTerm::ForIter { exit, .. } => {
            let end = if exit > h { exit } else { tfunc.blocks.len() };
            typed_work(&tfunc.blocks[h..end]) < OPAQUE_LOOP_TYPED_WORK
                && typed_work(&tfunc.blocks[..h]) + typed_work(&tfunc.blocks[end..])
                    < OPAQUE_LOOP_TYPED_WORK
        }
        _ => false,
    });
    match (too_many, leaves) {
        (true, _) => ObjectSteps::TooMany,
        (false, true) => ObjectSteps::LeavesInLine,
        (false, false) => ObjectSteps::Few,
    }
}

/// Whether a turn of the loop with header `header` and first body block
/// `first` can come back to the header without going through `block`.
fn skippable(tfunc: &TFunc, header: usize, first: usize, block: usize) -> bool {
    let mut seen = vec![false; tfunc.blocks.len()];
    let mut next = vec![first];
    while let Some(b) = next.pop() {
        if b == header {
            return true;
        }
        if b == block || std::mem::replace(&mut seen[b], true) {
            continue;
        }
        next.extend(tfunc.blocks[b].term.successors().into_iter().flatten());
    }
    false
}

/// What [`steps_objects`] finds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ObjectSteps {
    /// Nothing against tier 2.
    Few,
    /// Nothing, as long as the loops' leaf methods go in line.
    LeavesInLine,
    /// Loops the frame JIT runs faster.
    TooMany,
}

/// Whether `tfunc` has an innermost loop that makes a container each turn
/// (`x = [i, i]`) with little typed work beside it, there or elsewhere in
/// the function. The activation holds each container it makes until it
/// leaves, about a thousand turns on, so every one is made in memory no
/// cache holds: `x = [i, i, i]` took 270 cycles a turn against the frame
/// JIT's 167, which has given the last one back by then, for much the same
/// instructions. A loop nested deeper that makes none has the function's
/// time (a matrix product makes its rows in one loop, then fills them in
/// three).
fn builds_containers(tfunc: &TFunc) -> bool {
    use crate::ir::{TOp, TTerm};
    use crate::value::JitType;
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let loops: Vec<(usize, usize)> = tfunc
        .blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let back = |t: usize| (t <= i).then_some(t);
            let top = match b.term {
                TTerm::Jump(t) => back(t),
                TTerm::BranchFalse {
                    target,
                    fallthrough,
                }
                | TTerm::BranchTrue {
                    target,
                    fallthrough,
                } => back(target).into_iter().chain(back(fallthrough)).min(),
                _ => None,
            };
            top.map(|top| (top, i))
        })
        .collect();
    let count = |from: usize, to: usize| {
        let (mut builds, mut typed) = (0, 0);
        for s in tfunc.blocks[from..=to].iter().flat_map(|b| &b.stmts) {
            match s.op {
                TOp::BuildList { .. } | TOp::BuildMap { .. } | TOp::BuildSet { .. } => builds += 1,
                TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. } => {
                    typed += call_weight();
                }
                // (Numbers read from lists and stored in them, in line: a
                // matrix product makes its rows, then does little else.)
                TOp::ListGet {
                    elem: JitType::Int | JitType::Float | JitType::Bool,
                }
                | TOp::ListSet => typed += 1,
                op if op.is_typed_work() => typed += 1,
                _ => {}
            }
        }
        (builds, typed)
    };
    let Some(last) = tfunc.blocks.len().checked_sub(1) else {
        return false;
    };
    let (_, all) = count(0, last);
    all < PAIR_LOOP_TYPED_WORK
        && loops.iter().any(|&(top, end)| {
            let inner = |&(t, e): &(usize, usize)| t > top && e <= end;
            let depth = |&(top, end): &(usize, usize)| {
                loops.iter().filter(|&&(t, e)| t < top && e >= end).count()
            };
            let here = depth(&(top, end));
            let busier = |l: &(usize, usize)| {
                let (builds, typed) = count(l.0, l.1);
                builds == 0 && typed > 1 && depth(l) > here
            };
            !loops.iter().any(inner) && count(top, end).0 > 0 && !loops.iter().any(busier)
        })
}

/// The typed work a loop over an opaque iterator needs in its own blocks
/// before tier 2 takes it (see [`steps_objects`]).
const OPAQUE_LOOP_TYPED_WORK: usize = 3;

/// Whether `tfunc` runs a tuple-target loop (`for a, b in pairs`) natively.
/// Its step goes through a helper that pins each unpacked object, three
/// times the frame JIT's step, and loops that iterate pairs (a graph's
/// `(neighbor, weight)` edges, a sparse row's `(column, value)` entries)
/// do little typed work per pair to make up for it: compiling them cost
/// `graph_search` a tenth and `scimark`'s sparse product a twentieth. The
/// frame JIT runs such code instead. A pair of scalars (`enumerate`'s index
/// and a byte) steps without pins, and a function with enough typed
/// arithmetic repays the step (an n-body pair loop): tier 2 runs those
/// several times faster than the frame JIT, so it keeps them.
fn unpacks_pairs(tfunc: &TFunc) -> bool {
    use crate::value::JitType;
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    // (A pair of scalars, `enumerate`'s index and a byte or a number,
    // steps without pins.)
    let scalar = |t: JitType| matches!(t, JitType::Int | JitType::Float | JitType::Bool);
    let pins = tfunc.blocks.iter().any(|b| {
        matches!(b.term, crate::ir::TTerm::ForIterPair { elem1, elem2, .. }
            if !scalar(elem1) || !scalar(elem2))
    });
    pins && typed_arith(tfunc) < PAIR_LOOP_TYPED_WORK
}

/// The typed arithmetic statements a function with a tuple-target loop
/// needs before tier 2 takes it (see [`unpacks_pairs`]).
const PAIR_LOOP_TYPED_WORK: usize = 12;

/// How many of `tfunc`'s statements are typed int or float arithmetic and
/// compares.
fn typed_arith(tfunc: &TFunc) -> usize {
    use crate::ir::TOp;
    tfunc
        .blocks
        .iter()
        .flat_map(|b| &b.stmts)
        .filter(|s| {
            matches!(
                s.op,
                TOp::IntArith(_)
                    | TOp::FloatArith(_)
                    | TOp::IntTrueDiv
                    | TOp::IntCmp(_)
                    | TOp::FloatCmp(_)
                    | TOp::IntNeg
                    | TOp::FloatNeg
                    | TOp::IntInvert
            )
        })
        .count()
}

fn mostly_generic(tfunc: &TFunc) -> bool {
    let Some((percent, loops_only)) = generic_share_limit() else {
        return false;
    };
    if !has_loop(tfunc) {
        return false;
    }
    let mix = if loops_only {
        mix_of(loop_blocks(tfunc))
    } else {
        op_mix(tfunc)
    };
    (mix.dyn_calls + mix.dyn_attrs + mix.dyn_other) * 100 > mix.total * percent
}

/// The blocks of `tfunc` that some back edge spans (blocks are in
/// instruction order).
fn loop_blocks(tfunc: &TFunc) -> impl Iterator<Item = &crate::ir::TBlock> {
    tfunc
        .blocks
        .iter()
        .zip(blocks_in_loops(tfunc))
        .filter(|(_, l)| *l)
        .map(|(b, _)| b)
}

/// Which blocks of `tfunc` [`loop_blocks`] gives.
pub(crate) fn blocks_in_loops(tfunc: &TFunc) -> Vec<bool> {
    let mut in_loop = vec![false; tfunc.blocks.len()];
    for (i, b) in tfunc.blocks.iter().enumerate() {
        use crate::ir::TTerm;
        let back = |t: usize| (t <= i).then_some(t);
        let top = match b.term {
            TTerm::Jump(t) => back(t),
            TTerm::BranchFalse {
                target,
                fallthrough,
            }
            | TTerm::BranchTrue {
                target,
                fallthrough,
            } => back(target).into_iter().chain(back(fallthrough)).min(),
            _ => None,
        };
        if let Some(top) = top {
            in_loop[top..=i].iter_mut().for_each(|x| *x = true);
        }
    }
    in_loop
}

/// Whether `tfunc`'s loops access attributes more often than they do
/// typed arithmetic: an attribute read or write of a tier-2 loop that
/// has no in-line position goes through a helper that redoes its guards
/// (about 50 host instructions), where the frame JIT reads or writes the
/// field in line, so a loop of such attribute traffic runs faster in the
/// frame JIT unless typed work in registers repays it. An access tier 2
/// makes in line itself (a scalar field of a split-layout instance or a
/// laid-out member slot, see [`AttrSiteMeta::in_line`]) doesn't count:
/// a loop of those, and of the methods it then runs in line, took 1.45
/// times as long in the frame JIT. (Calls don't count: a driver loop
/// that calls compiled functions keeps them native-to-native in tier 2.)
/// `WEAVEPY_T2_ATTRS=0` turns the rule off, a tuning aid.
fn attr_bound(tfunc: &TFunc) -> bool {
    use crate::ir::TOp;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
        || ATTR_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
        || !*ON.get_or_init(|| std::env::var_os("WEAVEPY_T2_ATTRS").is_none_or(|v| v != "0"))
        || !has_loop(tfunc)
    {
        return false;
    }
    let (mut attrs, mut typed) = (0usize, 0usize);
    for st in loop_blocks(tfunc).flat_map(|b| &b.stmts) {
        match st.op {
            TOp::AttrGet { site, .. } | TOp::AttrSet { site }
                if tfunc
                    .attr_sites
                    .get(site as usize)
                    .is_some_and(|s| s.in_line || s.buf.is_some() || s.lane.is_list()) => {}
            TOp::AttrGet { .. }
            | TOp::AttrSet { .. }
            | TOp::DynAttrGet { .. }
            | TOp::DynAttrSet { .. } => attrs += 1,
            op if op.is_typed_work() => typed += 1,
            _ => {}
        }
    }
    attrs > typed
}

/// Whether `tfunc`'s loops make dynamic calls of Python functions that
/// outweigh what tier 2 does better: a Python callee called through tier
/// 2's generic call helper (one held in a local, say) costs about 800
/// host instructions more than the frame JIT's call of it, which checks
/// and enters the callee directly or inlines it (`f(1, 2, 3)` of a local
/// `f`: 932 instructions against 114), where each typed operation saves
/// tier 2 only a few, and each guarded call (a global function's, a
/// method's) it makes native-to-native. So a loop with fewer than
/// [`call_weight`] typed operations, counting a guarded call as that
/// many, for each such dynamic call runs faster in the frame JIT. Calls
/// of builtins don't count: tier 2's helper runs those about as fast. A
/// loop-free body is left alone, as for [`attr_bound`].
fn call_bound(tfunc: &TFunc) -> bool {
    use crate::ir::TOp;
    let weight = call_weight();
    if weight == 0
        || tfunc.py_dyn_calls.is_empty()
        || GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
        || !has_loop(tfunc)
    {
        return false;
    }
    let (mut calls, mut typed) = (0usize, 0usize);
    for st in loop_blocks(tfunc).flat_map(|b| &b.stmts) {
        match st.op {
            // (A guarded call the analysis marked runs its callee
            // frameless, which costs as much as a dynamic call.)
            TOp::CallDyn { .. } | TOp::CallPy { .. } | TOp::DynGetItem | TOp::DynCompare { .. }
                if tfunc.py_dyn_calls.binary_search(&st.pc).is_ok() =>
            {
                calls += 1;
            }
            TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. } => typed += weight,
            op if op.is_typed_work() => typed += 1,
            _ => {}
        }
    }
    calls * weight > typed
}

/// Whether `tfunc`'s loops read properties more than tier 2 repays: a
/// `property` read is a call of its getter, which tier 2's generic
/// attribute helper evaluates as a leaf plan or declines to the
/// interpreter, where the frame JIT runs the getter's body in line or
/// enters its compiled code directly (`t += o.size` over a getter that
/// returns `len(self.items)`: 1,229 host instructions an iteration in
/// tier 2 against 448; one that calls a function, 1,287 against 343; a
/// plain field's, 656 against 209). So a loop with fewer than
/// [`call_weight`] typed operations for each such read (a guarded call
/// counting as that many, as for [`call_bound`]) runs faster in the
/// frame JIT. `getter_site(pc)` says whether the read at `pc` has been
/// running a getter.
fn getter_bound(tfunc: &TFunc, getter_site: &mut dyn FnMut(u32) -> bool) -> bool {
    use crate::ir::TOp;
    let weight = call_weight();
    if weight == 0
        || GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
        || ATTR_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
        || !has_loop(tfunc)
    {
        return false;
    }
    let (mut reads, mut typed) = (0usize, 0usize);
    for st in loop_blocks(tfunc).flat_map(|b| &b.stmts) {
        match st.op {
            TOp::DynAttrGet { .. } => reads += usize::from(getter_site(st.pc)),
            TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. } => typed += weight,
            op if op.is_typed_work() => typed += 1,
            _ => {}
        }
    }
    reads * weight > typed
}

/// Whether `tfunc`'s loops call methods through the generic load and call
/// more than tier 2 repays: a method of a value whose class the compile
/// didn't resolve (`d.pop(k)`, `out.add(x)`, `line.split()`) is a generic
/// attribute load and a generic call, two helper round trips where the
/// frame JIT's method site makes one cached call (about 270 host
/// instructions more for a builtin value's method, more for others), and
/// each typed operation saves tier 2 only a few. So a loop with fewer
/// than [`method_weight`] typed operations for each such call runs
/// faster in the frame JIT.
fn method_bound(tfunc: &TFunc) -> bool {
    use crate::ir::TOp;
    let weight = method_weight();
    if weight == 0
        || tfunc.null_spans.is_empty()
        || GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
        || !has_loop(tfunc)
    {
        return false;
    }
    let (mut methods, mut typed) = (0usize, 0usize);
    for st in loop_blocks(tfunc).flat_map(|b| &b.stmts) {
        match st.op {
            // (A method-form load: the marker span of its call opens at it.)
            TOp::DynAttrGet { .. } if tfunc.null_spans.iter().any(|s| s.live_from == st.pc) => {
                methods += 1;
            }
            TOp::CallPy { .. } | TOp::CallPyKw { .. } | TOp::CallMethod { .. } => {
                typed += call_weight();
            }
            op if op.is_typed_work() => typed += 1,
            _ => {}
        }
    }
    methods * weight > typed
}

/// How many typed operations a loop needs for each generic method call
/// before tier 2 takes it (see [`method_bound`]): 4 unless
/// `WEAVEPY_T2_METHODS` says otherwise (`0` turns the rule off), a tuning
/// aid. (At 4 a dict's pop and re-insert loop went from 138 ns to the
/// frame JIT's 92 and a queue worker's loop ran 4% faster, while the
/// suite's loops that mix such calls with typed work, `chaos`, `go` and
/// `raytrace`, stayed within 1% either way; the instruction counts would
/// allow a larger weight, but nothing measured asks for one.)
fn method_weight() -> usize {
    static WEIGHT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WEIGHT.get_or_init(|| {
        std::env::var("WEAVEPY_T2_METHODS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4)
    })
}

/// How many typed operations a loop needs for each dynamic call before
/// tier 2 takes it (see [`call_bound`]): 24 unless `WEAVEPY_T2_CALLS`
/// says otherwise (`0` turns the rule off), a tuning aid. (A float
/// operation saves tier 2 about 30 instructions over the frame JIT, so
/// some 27 of them repay one generic call; integer ones save less.)
fn call_weight() -> usize {
    static WEIGHT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WEIGHT.get_or_init(|| {
        std::env::var("WEAVEPY_T2_CALLS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(24)
    })
}

/// The generic share [`mostly_generic`] admits, in percent, and whether it
/// counts only loop bodies: 20% of the whole frame unless
/// `WEAVEPY_T2_GENERIC` says otherwise (`off`, or a percent with an
/// optional `loop` suffix, as in `12loop`) or
/// [`admit_generic_loops`] turned the rule off.
fn generic_share_limit() -> Option<(u32, bool)> {
    static LIMIT: std::sync::OnceLock<Option<(u32, bool)>> = std::sync::OnceLock::new();
    if GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    *LIMIT.get_or_init(|| {
        let v = std::env::var("WEAVEPY_T2_GENERIC").unwrap_or_else(|_| "20loop".to_owned());
        let (num, loops_only) = match v.strip_suffix("loop") {
            Some(n) => (n, true),
            None => (v.as_str(), false),
        };
        num.parse().ok().map(|p| (p, loops_only))
    })
}

/// Set by [`admit_attr_loops`].
static ATTR_LOOPS_ADMITTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Compile loops however attribute-bound they are (see [`attr_bound`]),
/// from now on in this process: for tests of tier 2's attribute paths.
pub fn admit_attr_loops() {
    ATTR_LOOPS_ADMITTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Set by [`admit_generic_loops`].
static GENERIC_LOOPS_ADMITTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Compile loops however generic their operations are, from now on in
/// this process: for tests that exercise the generic helpers in compiled
/// loops (see [`mostly_generic`]).
pub fn admit_generic_loops() {
    GENERIC_LOOPS_ADMITTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether [`admit_generic_loops`] ran: the VM then keeps call-dense
/// loops native too, for the tests of its native calls.
pub fn generic_loops_admitted() -> bool {
    GENERIC_LOOPS_ADMITTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `tfunc` loops (a rewritten loop, or a backward jump).
fn has_loop(tfunc: &TFunc) -> bool {
    !tfunc.range_loops.is_empty()
        || !tfunc.list_loops.is_empty()
        || !tfunc.iter_loops.is_empty()
        || tfunc.blocks.iter().enumerate().any(|(i, b)| {
            use crate::ir::TTerm;
            match b.term {
                TTerm::Jump(t) => t <= i,
                TTerm::BranchFalse {
                    target,
                    fallthrough,
                }
                | TTerm::BranchTrue {
                    target,
                    fallthrough,
                } => target <= i || fallthrough <= i,
                _ => false,
            }
        })
}

/// `(generic, total)`: statements that hand an operation to the
/// interpreter's generic object protocol (dynamic calls and attribute
/// accesses) against all statements (see [`CompiledFrame::op_mix`]).
fn op_mix(tfunc: &TFunc) -> OpMix {
    if std::env::var_os("WEAVEPY_JIT_DUMP").is_some() {
        for (bi, b) in tfunc.blocks.iter().enumerate() {
            eprintln!("jit block {bi} entry {:?}", b.entry_stack);
            for st in &b.stmts {
                eprintln!("    {:4} {:?}", st.pc, st.op);
            }
            eprintln!("    term {:?}", b.term);
        }
    }
    if std::env::var_os("WEAVEPY_JIT_OPS").is_some() {
        let mut hist: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
        for b in &tfunc.blocks {
            for st in &b.stmts {
                let name = format!("{:?}", st.op);
                let name = name.split(['(', ' ', '{']).next().unwrap_or("").to_owned();
                *hist.entry(name).or_default() += 1;
            }
        }
        eprintln!("jit ops {hist:?}");
    }
    mix_of(tfunc.blocks.iter())
}

/// [`op_mix`] over `blocks`' statements.
fn mix_of<'a>(blocks: impl Iterator<Item = &'a crate::ir::TBlock>) -> OpMix {
    let mut mix = OpMix::default();
    for b in blocks {
        for st in &b.stmts {
            mix.total += 1;
            match st.op {
                TOp::CallDyn { .. } => mix.dyn_calls += 1,
                TOp::DynAttrGet { .. } | TOp::DynAttrSet { .. } => mix.dyn_attrs += 1,
                TOp::ContainsDyn { .. }
                | TOp::DynBinary { .. }
                | TOp::DynCompare { .. }
                | TOp::DynGetItem
                | TOp::DynSetItem
                | TOp::DynUnary { .. } => {
                    mix.dyn_other += 1;
                }
                TOp::CallPy { .. }
                | TOp::CallPyKw { .. }
                | TOp::CallMethod { .. }
                | TOp::ObjGetItem { .. } => {
                    mix.guarded_calls += 1;
                }
                _ => {}
            }
        }
    }
    mix
}

/// Statement counts by how the compiled code runs them (see
/// [`CompiledFrame::op_kinds`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpMix {
    /// `CallDyn`: the interpreter's generic call protocol.
    pub dyn_calls: u32,
    /// `DynAttrGet` / `DynAttrSet`: generic attribute access.
    pub dyn_attrs: u32,
    /// Other generic protocol statements (`ContainsDyn`).
    pub dyn_other: u32,
    /// Calls through guarded direct lanes (`CallPy`, `CallPyKw`,
    /// `CallMethod`).
    pub guarded_calls: u32,
    /// Every statement.
    pub total: u32,
}

fn is_scalar_leaf(tfunc: &TFunc) -> bool {
    let [block] = tfunc.blocks.as_slice() else {
        return false;
    };
    tfunc.entry_block == 0
        && block.entry_stack.is_empty()
        && block.stmts.len() <= 64
        && matches!(block.term, crate::ir::TTerm::Return)
        && matches!(tfunc.ret_lane, Some(JitType::Int | JitType::Bool | JitType::Float))
        && !tfunc.ret_none
        && tfunc.local_types.iter().all(|ty| {
            matches!(ty, None | Some(JitType::Int | JitType::Bool | JitType::Float))
        })
        && tfunc.range_loops.is_empty()
        && tfunc.list_loops.is_empty()
        && tfunc.iter_loops.is_empty()
        && tfunc.comp_saved.is_empty()
        && tfunc.resume_entries.is_empty()
        && tfunc.callee_spans.is_empty()
        && tfunc.len_spans.is_empty()
        && tfunc.method_spans.is_empty()
        && tfunc.attr_sites.is_empty()
        && tfunc.method_sites.is_empty()
        && tfunc.str_method_sites.is_empty()
        && tfunc.str_method_spans.is_empty()
        && tfunc.null_spans.is_empty()
        && tfunc.osr_entries.is_empty()
        && tfunc.max_call_args == 0
        // Keep an explicit allowlist: new operations must never silently
        // acquire permission to execute without an embedder context.
        && block.stmts.iter().all(|stmt| {
            matches!(
                stmt.op,
                TOp::PushConstInt(_)
                    | TOp::PushConstFloat(_)
                    | TOp::PushConstBool(_)
                    | TOp::LoadLocal(_)
                    | TOp::StoreLocal(_)
                    | TOp::IntArith(
                        ArithKind::Add
                            | ArithKind::Sub
                            | ArithKind::Mul
                            | ArithKind::FloorDiv
                            | ArithKind::Mod
                            | ArithKind::And
                            | ArithKind::Or
                            | ArithKind::Xor
                            | ArithKind::TrueDiv
                    )
                    | TOp::FloatArith(
                        ArithKind::Add | ArithKind::Sub | ArithKind::Mul | ArithKind::TrueDiv
                    )
                    | TOp::IntTrueDiv
                    | TOp::IntCmp(_)
                    | TOp::FloatCmp(_)
                    | TOp::IntNeg
                    | TOp::FloatNeg
                    | TOp::IntInvert
                    | TOp::IntNot
                    | TOp::FloatNot
                    | TOp::Pop
                    | TOp::Dup { .. }
                    | TOp::Swap2
                    | TOp::SwapN { .. }
                    | TOp::IntToFloatTos { .. }
                    | TOp::IntToFloatSecond { .. }
                    | TOp::MathIntrinsic(
                        crate::ir::MathFunc::Sqrt
                            | crate::ir::MathFunc::Fabs
                            | crate::ir::MathFunc::Sin
                            | crate::ir::MathFunc::Cos
                    )
            )
        })
}

/// Whether `tfunc` may call itself directly (see
/// [`crate::runtime::SelfEnterHelper`]): it makes a self call, and every
/// local, operand and result is a scalar and every operation pure scalar
/// work or a self call, so no activation of it ever pins an object. Its
/// activations can then share one embedder context (the pin table, the
/// parked result) and live on the native stack.
fn self_direct_eligible(tfunc: &TFunc) -> bool {
    let scalar = |t: JitType| matches!(t, JitType::Int | JitType::Float | JitType::Bool);
    let mut any_self = false;
    let ops_ok = tfunc.blocks.iter().all(|b| {
        let term_ok = matches!(
            b.term,
            TTerm::Return
                | TTerm::Jump(_)
                | TTerm::BranchFalse { .. }
                | TTerm::BranchTrue { .. }
                | TTerm::Deopt { .. }
        );
        term_ok
            && b.stmts.iter().all(|st| match st.op {
                TOp::CallPy {
                    is_self: true, ret, ..
                } => {
                    any_self = true;
                    scalar(ret)
                }
                TOp::PushConstInt(_)
                | TOp::PushConstFloat(_)
                | TOp::PushConstBool(_)
                | TOp::LoadLocal(_)
                | TOp::StoreLocal(_)
                | TOp::IntArith(_)
                | TOp::FloatArith(_)
                | TOp::IntTrueDiv
                | TOp::IntCmp(_)
                | TOp::FloatCmp(_)
                | TOp::IntNeg
                | TOp::FloatNeg
                | TOp::IntInvert
                | TOp::IntNot
                | TOp::FloatNot
                | TOp::Pop
                | TOp::Dup { .. }
                | TOp::Swap2
                | TOp::SwapN { .. }
                | TOp::IntToFloatTos { .. }
                | TOp::IntToFloatSecond { .. } => true,
                _ => false,
            })
    });
    any_self
        && ops_ok
        && tfunc.ret_lane.is_some_and(scalar)
        && tfunc.local_types.iter().flatten().all(|t| scalar(*t))
}

#[cfg(test)]
mod tests;
