//! The core loop's quick companion: the simplest instructions, run with
//! the loop's state in registers.
//!
//! `Interpreter::leaf_core` has an arm for most of the instruction set, and
//! its hundreds of paths share one stack frame: the compiler keeps the
//! program counter, the operand stack's depth and its base in memory there,
//! so an instruction as small as a local's load spends most of its time
//! moving them back and forth (`for x in xs: pass` took 190 machine
//! instructions a turn). [`Running::run`] has only arms that call nothing: loads,
//! stores and branches over values already at hand, arithmetic on machine
//! numbers, and the steps of the common iterators. It runs from an
//! instruction it has an arm for up to the first it doesn't, or that needs
//! more than its arm does (a value to free, a cache to fill, an error), and
//! leaves that one untouched to the core loop.
//!
//! The arms read a table made once for the code ([`QuickCode`]): a word per
//! instruction, the arm's number in its low byte and the operand above it,
//! with adjacent instructions that go together (a comparison and its branch)
//! run by one arm. Making the table checks what the arms then rely on: that
//! every local, constant and jump target is in range, and how deep the
//! operand stack is at each instruction.

use crate::object::{Object, PyIterator, PLAIN_TAGS};
use crate::{CodeConstObjects, Frame, Interpreter};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU8, Ordering::Relaxed};
use weavepy_compiler::{BinOpKind, CodeObject, CompareKind, OpCode, UnaryKind};

/// The arms' numbers. `EXIT` has none: the core loop's instruction.
mod q {
    pub(super) const EXIT: u8 = 0;
    pub(super) const LOAD_FAST: u8 = 1;
    /// Two loads.
    pub(super) const LOAD_LOAD: u8 = 2;
    /// `x = y`.
    pub(super) const LOAD_STORE: u8 = 3;
    /// A local's `is None` test and its branch; the operand's low bit is
    /// whether the branch is taken for `None`.
    pub(super) const LOAD_JUMP_NONE: u8 = 4;
    /// A local's truth test and its branch; the operand's low bit is
    /// whether the branch is taken for a true value.
    pub(super) const LOAD_JUMP: u8 = 5;
    /// A local's attribute, by the site's field position.
    pub(super) const LOAD_ATTR_LOCAL: u8 = 6;
    pub(super) const LOAD_CONST: u8 = 7;
    pub(super) const LOAD_SMALL_INT: u8 = 8;
    pub(super) const PUSH_NULL: u8 = 9;
    pub(super) const STORE_FAST: u8 = 10;
    pub(super) const POP_TOP: u8 = 11;
    pub(super) const NOP: u8 = 12;
    pub(super) const COPY: u8 = 13;
    pub(super) const SWAP: u8 = 14;
    pub(super) const JUMP: u8 = 15;
    pub(super) const JUMP_BACK: u8 = 16;
    /// A branch taken on a false value.
    pub(super) const JUMP_FALSE: u8 = 17;
    /// A branch taken on a true value.
    pub(super) const JUMP_TRUE: u8 = 18;
    pub(super) const JUMP_NONE: u8 = 19;
    pub(super) const JUMP_NOT_NONE: u8 = 20;
    pub(super) const TO_BOOL: u8 = 21;
    pub(super) const NOT: u8 = 22;
    pub(super) const IS: u8 = 23;
    pub(super) const COMPARE: u8 = 24;
    pub(super) const ADD: u8 = 25;
    pub(super) const SUB: u8 = 26;
    pub(super) const MUL: u8 = 27;
    pub(super) const DIV: u8 = 28;
    pub(super) const FLOOR_DIV: u8 = 29;
    pub(super) const MOD: u8 = 30;
    pub(super) const AND: u8 = 31;
    pub(super) const OR: u8 = 32;
    pub(super) const XOR: u8 = 33;
    pub(super) const SHL: u8 = 34;
    pub(super) const SHR: u8 = 35;
    pub(super) const FOR_ITER: u8 = 36;
    pub(super) const LOAD_GLOBAL: u8 = 37;
    pub(super) const LOAD_ATTR: u8 = 38;
    pub(super) const LOAD_DEREF: u8 = 39;
    pub(super) const SUBSCR: u8 = 40;
    pub(super) const LIST_APPEND: u8 = 41;
    /// A local's attribute set from the stack, by the site's field position.
    pub(super) const STORE_ATTR_LOCAL: u8 = 42;
    /// A loop's step and its variable's store.
    pub(super) const FOR_STORE: u8 = 43;
    /// A branch whose taken side a monitoring tool waits for.
    pub(super) const HALF: u8 = 44;
    /// One past the last.
    pub(super) const ARMS: u8 = 45;
}

/// `LOAD_GLOBAL`'s operand: the site's rank, then what follows it.
const GLOBAL_RANK: u32 = 0xffff;
/// A call with simple arguments follows, which the core loop makes in place
/// when the callee is a pure leaf or `len`.
const GLOBAL_CALL: u32 = 1 << 16;
/// An attribute read or a method call follows, which the core loop runs with
/// the load for a class.
const GLOBAL_ATTR: u32 = 1 << 17;

/// In an instruction's word: [`Running::run`] is worth entering there. (Where
/// it has no arm for the instruction or for what comes next, entering and
/// leaving costs about what the core loop spends on one instruction.)
const HERE: u32 = 1 << 7;

/// The arm in an instruction's word.
#[inline(always)]
fn arm(w: u32) -> u8 {
    w as u8 & 0x3f
}

/// The arms of the binary operators, by [`BinOpKind`].
const BINARY: [u8; 13] = {
    let mut a = [q::EXIT; 13];
    a[BinOpKind::Add as usize] = q::ADD;
    a[BinOpKind::Sub as usize] = q::SUB;
    a[BinOpKind::Mult as usize] = q::MUL;
    a[BinOpKind::Div as usize] = q::DIV;
    a[BinOpKind::FloorDiv as usize] = q::FLOOR_DIV;
    a[BinOpKind::Mod as usize] = q::MOD;
    a[BinOpKind::BitAnd as usize] = q::AND;
    a[BinOpKind::BitOr as usize] = q::OR;
    a[BinOpKind::BitXor as usize] = q::XOR;
    a[BinOpKind::LShift as usize] = q::SHL;
    a[BinOpKind::RShift as usize] = q::SHR;
    a
};

/// What an instruction's word is made of, by opcode: its arm where the
/// opcode settles that, and the flags below.
static PLANS: [u16; 256] = {
    let mut p = [q::EXIT as u16; 256];
    p[OpCode::LoadSmallInt as usize] = q::LOAD_SMALL_INT as u16 | ARG;
    p[OpCode::StoreFast as usize] = q::STORE_FAST as u16 | ARG | LOCAL;
    p[OpCode::LoadDeref as usize] = q::LOAD_DEREF as u16 | ARG;
    p[OpCode::JumpForward as usize] = q::JUMP as u16 | ARG;
    p[OpCode::PushNull as usize] = q::PUSH_NULL as u16;
    p[OpCode::PopTop as usize] = q::POP_TOP as u16;
    p[OpCode::PopIter as usize] = q::POP_TOP as u16;
    p[OpCode::Nop as usize] = q::NOP as u16;
    p[OpCode::NotTaken as usize] = q::NOP as u16;
    p[OpCode::Resume as usize] = q::NOP as u16;
    p[OpCode::CopyFreeVars as usize] = q::NOP as u16;
    p[OpCode::ToBool as usize] = q::TO_BOOL as u16;
    p[OpCode::BinarySubscr as usize] = q::SUBSCR as u16;
    let more = [
        OpCode::LoadFast,
        OpCode::LoadConst,
        OpCode::PopJumpIfFalse,
        OpCode::PopJumpIfTrue,
        OpCode::PopJumpIfNone,
        OpCode::PopJumpIfNotNone,
        OpCode::HalfJumpIfFalse,
        OpCode::HalfJumpIfTrue,
        OpCode::HalfJumpIfNone,
        OpCode::HalfJumpIfNotNone,
        OpCode::LoadGlobal,
        OpCode::LoadAttr,
        OpCode::StoreAttr,
        OpCode::BinaryOp,
        OpCode::CompareOp,
        OpCode::IsOp,
        OpCode::UnaryOp,
        OpCode::ForIter,
        OpCode::JumpBackward,
        OpCode::CopyTop,
        OpCode::Swap,
        OpCode::ListAppend,
    ];
    let mut i = 0;
    while i < more.len() {
        p[more[i] as usize] = MORE;
        i += 1;
    }
    let mut i = 0;
    while i < crate::SITE_OPS.len() {
        p[crate::SITE_OPS[i] as usize] |= SITE;
        i += 1;
    }
    p
};
/// The operand is the instruction's.
const ARG: u16 = 1 << 6;
/// The instruction is a site (see `crate::is_site_op`).
const SITE: u16 = 1 << 7;
/// Its operand or what follows it matters: [`QuickCode::plan`] says how.
const MORE: u16 = 1 << 8;
/// The operand is a local's number.
const LOCAL: u16 = 1 << 9;

/// The arm of a local's load by the opcode after it; [`LOOK`] where
/// [`QuickCode::load_fast`] works it out.
static AFTER_LOAD: [u8; 256] = {
    let mut a = [q::LOAD_FAST; 256];
    // (The core loop runs a method call on a local with the load.)
    a[OpCode::LoadMethodAttr as usize] = q::EXIT;
    a[OpCode::StoreAttr as usize] = q::STORE_ATTR_LOCAL;
    a[OpCode::LoadAttr as usize] = q::LOAD_ATTR_LOCAL;
    a[OpCode::StoreFast as usize] = q::LOAD_STORE;
    a[OpCode::LoadFast as usize] = LOOK;
    a[OpCode::PopJumpIfNone as usize] = LOOK;
    a[OpCode::PopJumpIfNotNone as usize] = LOOK;
    a[OpCode::ToBool as usize] = LOOK;
    a
};
const LOOK: u8 = 1 << 7;

/// What an arm runs: how many instructions (`0`: none), whether it goes on
/// to the one after them (a branch may), and what it's worth to be in
/// [`Running::run`] for it, in instructions (a loop's end, all of the next
/// turn).
static SPANS: [u8; 64] = {
    let mut a = [0u8; 64];
    let mut i = 1;
    while i < q::ARMS {
        a[i as usize] = match i {
            q::NOP => 1 | SPAN_ON,
            q::LOAD_LOAD
            | q::LOAD_STORE
            | q::LOAD_ATTR_LOCAL
            | q::STORE_ATTR_LOCAL
            | q::LOAD_JUMP_NONE
            | q::FOR_STORE => 2 | SPAN_ON | 2 << SPAN_WORTH,
            q::LOAD_JUMP => 3 | SPAN_ON | 3 << SPAN_WORTH,
            q::JUMP => 1 | 2 << SPAN_WORTH,
            q::JUMP_BACK => 1 | ENOUGH << SPAN_WORTH,
            _ => 1 | SPAN_ON | 1 << SPAN_WORTH,
        };
        i += 1;
    }
    a
};
const SPAN_LEN: u8 = 3;
const SPAN_ON: u8 = 4;
const SPAN_WORTH: u8 = 3;

/// How many instructions in a row make up for entering and leaving
/// [`Running::run`].
const ENOUGH: u8 = 4;

/// The times an instruction may turn out to need the core loop before the
/// table leaves it there (what it needed once, it mostly needs again).
const MISSES: u8 = 24;

/// The operands' limit: 24 bits are left of an instruction's word.
const ARG_LIMIT: u32 = 1 << 24;

/// The activations of a code object, or turns of its loops, before its table is
/// made (most code runs once or twice, and making it costs about what these
/// runs do).
const RUNS: u8 = 64;

/// A code object's quick form (see [`Running::run`]).
pub(crate) struct QuickCode {
    /// An arm's number and its operand for each instruction.
    ops: Box<[AtomicU32]>,
    /// How often [`Running::run`] was entered at or came to an instruction and
    /// couldn't run it (see [`QuickCode::left_at`]).
    misses: Box<[AtomicU8]>,
    /// The locals an activation must have.
    locals: u32,
    /// The room an activation's operand stack must have.
    stack: u32,
    consts: *const Object,
    ext: *const CodeConstObjects,
    /// The code's field slots and global stamps by site (null until it has
    /// them and an arm has asked).
    fields: AtomicPtr<crate::FieldSlot>,
    stamps: AtomicPtr<crate::StampSlot>,
    /// The heat at which the code compiles, for its loops' count.
    #[cfg(feature = "jit")]
    hot_at: u32,
}

// SAFETY: the pointers are to the code's own extension, which owns this and
// is itself shared between threads; the table is only read.
unsafe impl Send for QuickCode {}
// SAFETY: as above.
unsafe impl Sync for QuickCode {}

/// Whether this process runs quick forms: one that compiles no frames, since
/// code that is compiled is soon done with the interpreter (what a form
/// costs to make and to enter came to more than it saved there).
#[inline(always)]
pub(crate) fn on() -> bool {
    static ON: AtomicU8 = AtomicU8::new(0);
    match ON.load(Relaxed) {
        1 => false,
        2 => true,
        _ => {
            #[cold]
            #[inline(never)]
            fn decide() -> bool {
                let on = !crate::frame_jit::enabled()
                    && !crate::gil::free_threading_enabled()
                    && !crate::hot_gates::env_flags::no_quick();
                ON.store(1 + u8::from(on), Relaxed);
                on
            }
            decide()
        }
    }
}

/// The quick form of a code object, made once it has run a few times.
#[derive(Default)]
pub(crate) struct QuickSlot {
    made: std::sync::OnceLock<Option<Box<QuickCode>>>,
    runs: AtomicU8,
}

impl QuickSlot {
    /// Whether the quick form was asked for.
    pub(crate) fn tried(&self) -> bool {
        self.made.get().is_some()
    }

    /// The quick form for an activation of `code` (`ext`'s) with `nlocals`
    /// locals, if it is made and fits them.
    #[inline(always)]
    pub(crate) fn ready(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        nlocals: usize,
    ) -> Option<&QuickCode> {
        let quick = match self.made.get() {
            Some(made) => made.as_deref()?,
            None => self.note(code, ext)?,
        };
        (nlocals >= quick.locals as usize).then_some(quick)
    }

    /// Count an activation or a loop's turn, making the quick form once
    /// there have been a few.
    #[cold]
    #[inline(never)]
    fn note(&self, code: &CodeObject, ext: &CodeConstObjects) -> Option<&QuickCode> {
        // (A racing thread losing a count is harmless.)
        let runs = self.runs.load(Relaxed).saturating_add(1);
        self.runs.store(runs, Relaxed);
        if runs < RUNS {
            return None;
        }
        self.made
            .get_or_init(|| QuickCode::build(code, ext).map(Box::new))
            .as_deref()
    }
}

impl QuickCode {
    fn build(code: &CodeObject, ext: &CodeConstObjects) -> Option<Self> {
        // (Code whose bytes a program supplied has no depth the compiler
        // worked out: its stack is checked instruction by instruction.)
        let stack = code.stacksize?;
        if cfg!(debug_assertions) || ext.dispatch_len == 0 || code.wire.is_some() {
            return None;
        }
        let ins = &code.instructions[..];
        let plain = code.instructions.plain();
        let n = ins.len();
        let nlocals = code.varnames.len();
        let consts = ext.objects.len();
        let mut any = false;
        // Whether an operand is out of range, which the core loop refuses.
        let mut bad = false;
        // The sites passed: the next one's rank (see `crate::site_ranks`).
        let mut sites = 0u32;
        let mut ops: Vec<u32> = Vec::with_capacity(n);
        for (pc, i) in ins.iter().enumerate() {
            let plan = PLANS[i.op as usize];
            let rank = sites;
            // (By the plain stream: one that a monitoring tool waits for has
            // its rank all the same.)
            sites += u32::from(PLANS[plain[pc].op as usize] & SITE != 0);
            let (op, arg) = if plan & MORE == 0 {
                bad |= plan & LOCAL != 0 && i.arg as usize >= nlocals;
                (plan as u8 & 0x3f, if plan & ARG != 0 { i.arg } else { 0 })
            } else if i.op == OpCode::LoadFast {
                bad |= i.arg as usize >= nlocals;
                let next = ins.get(pc + 1).map_or(OpCode::Nop, |i| i.op);
                let op = AFTER_LOAD[next as usize];
                if op & LOOK == 0 {
                    (op, i.arg)
                } else {
                    let after = ins.get(pc + 2).map_or(OpCode::Nop, |i| i.op);
                    Self::load_fast(i.arg, next, after)
                }
            } else {
                bad |= i.op == OpCode::LoadConst && i.arg as usize >= consts;
                Self::plan(ins, pc, rank)
            };
            bad |= arg >= ARG_LIMIT;
            any |= !matches!(op, q::EXIT | q::NOP);
            ops.push(arg << 8 | u32::from(op));
        }
        // (A rank past the tables' last: none of its sites has an entry.)
        if !any || bad || sites >= u32::from(crate::NO_SITE) {
            return None;
        }
        // (The three instructions after the one at hand: how many run from
        // each, as `ahead` counts them.)
        let mut after = [0u8; 4];
        for w in ops.iter_mut().rev() {
            let span = SPANS[usize::from(arm(*w))];
            let mut here = span >> SPAN_WORTH;
            if span & SPAN_ON != 0 {
                here += after[usize::from(span & SPAN_LEN) - 1];
            }
            if here >= ENOUGH {
                here = ENOUGH;
                *w |= HERE;
            }
            after = [here, after[0], after[1], after[2]];
        }
        Some(QuickCode {
            // SAFETY: an atomic has its integer's layout.
            ops: unsafe {
                Box::from_raw(Box::into_raw(ops.into_boxed_slice()) as *mut [AtomicU32])
            },
            // SAFETY: as above.
            misses: unsafe {
                Box::from_raw(Box::into_raw(vec![0u8; n].into_boxed_slice()) as *mut [AtomicU8])
            },
            locals: nlocals as u32,
            stack,
            consts: ext.objects.as_ptr(),
            ext,
            fields: AtomicPtr::default(),
            stamps: AtomicPtr::default(),
            #[cfg(feature = "jit")]
            hot_at: crate::frame_jit::hot_at(n),
        })
    }

    /// The arm and operand of a local's load that the two instructions after
    /// it settle.
    fn load_fast(local: u32, next: OpCode, after: OpCode) -> (u8, u32) {
        match (next, after) {
            (OpCode::PopJumpIfNone, _) => (q::LOAD_JUMP_NONE, local << 1 | 1),
            (OpCode::PopJumpIfNotNone, _) => (q::LOAD_JUMP_NONE, local << 1),
            (OpCode::ToBool, OpCode::PopJumpIfTrue) => (q::LOAD_JUMP, local << 1 | 1),
            (OpCode::ToBool, OpCode::PopJumpIfFalse) => (q::LOAD_JUMP, local << 1),
            // (The second load has an operand of another form, or goes with
            // what follows it.)
            (
                OpCode::LoadFast,
                OpCode::LoadAttr
                | OpCode::StoreAttr
                | OpCode::LoadMethodAttr
                | OpCode::PopJumpIfNone
                | OpCode::PopJumpIfNotNone
                | OpCode::ToBool,
            ) => (q::LOAD_FAST, local),
            (OpCode::LoadFast, _) => (q::LOAD_LOAD, local),
            _ => (q::LOAD_FAST, local),
        }
    }

    /// The arm and operand of an instruction whose plan says [`MORE`].
    fn plan(ins: &[weavepy_compiler::Instruction], pc: usize, rank: u32) -> (u8, u32) {
        let arg = ins[pc].arg;
        let next = ins.get(pc + 1).map_or(OpCode::Nop, |i| i.op);
        // A branch's operand: its distance from the next instruction, then
        // whether that is a `NOT_TAKEN` to step over.
        let branch = arg << 1 | u32::from(next == OpCode::NotTaken);
        match ins[pc].op {
            OpCode::LoadConst => (q::LOAD_CONST, arg),
            OpCode::PopJumpIfFalse => (q::JUMP_FALSE, branch),
            OpCode::PopJumpIfTrue => (q::JUMP_TRUE, branch),
            OpCode::PopJumpIfNone => (q::JUMP_NONE, branch),
            OpCode::PopJumpIfNotNone => (q::JUMP_NOT_NONE, branch),
            // (Which one, then whether a `NOT_TAKEN` follows.)
            OpCode::HalfJumpIfFalse => (q::HALF, branch & 1),
            OpCode::HalfJumpIfTrue => (q::HALF, 2 | branch & 1),
            OpCode::HalfJumpIfNone => (q::HALF, 4 | branch & 1),
            OpCode::HalfJumpIfNotNone => (q::HALF, 6 | branch & 1),
            OpCode::LoadGlobal => {
                let more = match next {
                    OpCode::PushNull if crate::simple_args_prefix(ins, pc + 2) => GLOBAL_CALL,
                    OpCode::LoadAttr | OpCode::LoadMethodAttr => GLOBAL_ATTR,
                    _ => 0,
                };
                (q::LOAD_GLOBAL, rank | more)
            }
            OpCode::LoadAttr => (q::LOAD_ATTR, rank),
            // (Its store on a local reads its rank.)
            OpCode::StoreAttr => (q::EXIT, rank),
            OpCode::BinaryOp => (*BINARY.get(arg as usize).unwrap_or(&q::EXIT), 0),
            OpCode::CompareOp => (q::COMPARE, arg & !crate::COMPARE_OP_TO_BOOL_FLAG & 0xff),
            OpCode::IsOp => (q::IS, u32::from(arg == 1)),
            OpCode::UnaryOp if arg == UnaryKind::Not as u32 => (q::NOT, 0),
            OpCode::ForIter if next == OpCode::StoreFast => (q::FOR_STORE, ins[pc + 1].arg),
            OpCode::ForIter => (q::FOR_ITER, 0),
            OpCode::JumpBackward if arg as usize <= pc + 1 => (q::JUMP_BACK, arg),
            OpCode::CopyTop => (q::COPY, arg.max(1)),
            OpCode::Swap if arg >= 2 => (q::SWAP, arg),
            OpCode::ListAppend if arg >= 1 => (q::LIST_APPEND, arg),
            _ => (q::EXIT, 0),
        }
    }

    /// Whether [`Running::run`] is worth entering at `pc` (see [`HERE`]).
    fn worth(&self, mut pc: usize) -> bool {
        let mut worth = 0;
        loop {
            let w = self.ops.get(pc).map_or(0, |w| w.load(Relaxed));
            let span = SPANS[usize::from(arm(w))];
            worth += span >> SPAN_WORTH;
            if worth >= ENOUGH || span & SPAN_ON == 0 {
                return worth >= ENOUGH;
            }
            pc += usize::from(span & SPAN_LEN);
        }
    }

    /// Note that [`Running::run`] left the instruction at `pc` to the core loop. One
    /// that keeps needing it (a value that dies where it's stored, operands
    /// of other types) is left there from now on, without asking.
    #[inline(always)]
    pub(crate) fn left_at(&self, pc: usize) {
        // SAFETY: `run` stops inside the code, which the tables cover.
        let n = unsafe { self.misses.get_unchecked(pc) };
        let m = n.load(Relaxed);
        n.store(m.wrapping_add(1), Relaxed);
        if m == MISSES {
            self.give_up(pc);
        }
    }

    #[cold]
    #[inline(never)]
    fn give_up(&self, pc: usize) {
        // (A loop's first and last turns are the core loop's, and so is a
        // jump on which something is due: neither says anything of the rest.)
        let word = |pc: usize| self.ops.get(pc).map_or(0, |w| w.load(Relaxed));
        if matches!(arm(word(pc)), q::FOR_ITER | q::FOR_STORE | q::JUMP_BACK) {
            return;
        }
        // (Its operand stays: the arm before it may run the two together.)
        self.ops[pc].store((word(pc) & !0xff) | u32::from(q::EXIT), Relaxed);
        for at in pc.saturating_sub(3 * usize::from(ENOUGH))..pc {
            let here = if self.worth(at) { HERE } else { 0 };
            self.ops[at].store((word(at) & !HERE) | here, Relaxed);
        }
    }

    /// The room an activation's operand stack must have for [`Running::run`].
    #[inline(always)]
    pub(crate) fn stack(&self) -> usize {
        self.stack as usize
    }

    /// Look up the code's per-site tables.
    fn find_tables(&self) {
        // SAFETY: the extension owns this, and its tables once allocated.
        let ext = unsafe { &*self.ext };
        if let Some(t) = ext.field_slots.0.get() {
            self.fields.store(t.slots.as_ptr().cast_mut(), Relaxed);
        }
        if let Some(t) = ext.stamp_slots.0.get() {
            self.stamps.store(t.slots.as_ptr().cast_mut(), Relaxed);
        }
    }
}

#[inline(always)]
unsafe fn tag(p: *const Object) -> u8 {
    // SAFETY: the caller's: an initialized value, whose first byte is its
    // tag.
    unsafe { *p.cast::<u8>() }
}

/// A value's second word: a counted value's strong count's address, a
/// number's bits.
#[inline(always)]
unsafe fn word(p: *const Object) -> u64 {
    // SAFETY: the caller's: a value whose second word is initialized.
    unsafe { *p.cast::<u64>().add(1) }
}

/// Copy the value at `from` over the slot at `to` as two words.
#[inline(always)]
unsafe fn copy(from: *const Object, to: *mut Object) {
    // SAFETY: the caller's.
    unsafe {
        to.cast::<std::mem::MaybeUninit<[u64; 2]>>()
            .write(from.cast::<std::mem::MaybeUninit<[u64; 2]>>().read());
    }
}

/// Count another owner of the value at `p`.
#[inline(always)]
unsafe fn retain(p: *const Object) {
    // SAFETY: the caller's: a live value, counts plain.
    unsafe {
        if tag(p) >= PLAIN_TAGS {
            let count = word(p) as *mut usize;
            *count = (*count).wrapping_add(1);
        }
    }
}

/// Whether the value at `p` may lose an owner by a plain decrement: it has
/// no count, or another owner.
#[inline(always)]
unsafe fn sheds(p: *const Object) -> bool {
    // SAFETY: the caller's: a live value.
    unsafe { tag(p) < PLAIN_TAGS || *(word(p) as *const usize) > 1 }
}

/// Release an owner of the value at `p` (see [`sheds`]).
#[inline(always)]
unsafe fn shed(p: *const Object) {
    // SAFETY: the caller's: `sheds` held.
    unsafe {
        if tag(p) >= PLAIN_TAGS {
            let count = word(p) as *mut usize;
            *count = (*count).wrapping_sub(1);
        }
    }
}

/// The truth of the value at `p`, for the kinds whose truth is a number or
/// a length at hand.
#[inline(always)]
unsafe fn truth(p: *const Object) -> Option<bool> {
    // SAFETY: the caller's: a live value, read between two instructions.
    Some(unsafe {
        match &*p {
            Object::Bool(b) => *b,
            Object::None => false,
            Object::Int(i) => *i != 0,
            Object::Str(s) => !s.is_empty(),
            Object::Tuple(t) => !t.is_empty(),
            Object::List(l) => !l.peek_guarded()?.is_empty(),
            _ => return None,
        }
    })
}

/// Whether the arms may run: counts are plain with no release observed, no
/// thread reaches a value without the GIL, and nothing has asked for the
/// loop's attention since `snap_gen`. (Only running code changes any of
/// them, or a signal or another thread that can wait a few turns.)
#[inline(always)]
pub(crate) fn open(snap_gen: u64) -> bool {
    crate::sync::release_gates() == 0
        && !crate::sync::cells_unguarded()
        && crate::hot_gates::loop_gen() == snap_gen
}

/// What an activation's arms share.
#[repr(C)]
pub(crate) struct Running<'a> {
    /// The operand stack's top, once the arms have stopped.
    sp: *mut Object,
    /// The last branch taken and where it went: when nothing has run since,
    /// it was the last instruction, and otherwise the one before was (which
    /// a branch back would have to pass).
    from: *const u32,
    to: *const u32,
    quick: &'a QuickCode,
    frame: *const Frame,
    interp: *mut Interpreter,
    snap_gen: u64,
    /// The back edges left before anything they count is due (see
    /// [`Running::settle`]), of `turns_given`, and the instructions of the
    /// turns taken.
    turns: u32,
    turns_given: u32,
    heat: u32,
    /// The running code, once turns have been given: they're counted as
    /// this goes, when the activation may have ended and its frame, the
    /// code's owner, been handed back.
    code: Option<crate::sync::Rc<CodeObject>>,
}

/// Where [`Running::run`] stopped: the instruction the core loop goes on at,
/// the operands on the stack, and the last instruction it ran (`None`: none).
pub(crate) struct Stopped {
    pub(crate) pc: usize,
    pub(crate) len: usize,
    pub(crate) last: Option<usize>,
}

impl<'a> Running<'a> {
    /// An activation of the code `quick` was made for.
    #[inline(always)]
    pub(crate) fn new(
        quick: &'a QuickCode,
        frame: *const Frame,
        interp: *mut Interpreter,
        snap_gen: u64,
    ) -> Self {
        Self {
            sp: std::ptr::null_mut(),
            from: std::ptr::null(),
            to: std::ptr::null(),
            quick,
            frame,
            interp,
            snap_gen,
            turns: 0,
            turns_given: 0,
            heat: 0,
            code: None,
        }
    }

    /// Whether [`Self::run`] is worth entering at `pc` (see [`HERE`]).
    #[inline(always)]
    pub(crate) fn starts_at(&self, pc: usize) -> bool {
        // SAFETY: the core loop's pc is inside the code, which the table
        // covers.
        let w = unsafe { self.quick.ops.get_unchecked(pc) }.load(Relaxed);
        w & HERE != 0
    }

    /// Count the turns taken since the last [`Self::settle`] in what every
    /// back edge counts: the interpreter's countdown and the compilers'
    /// heat.
    #[inline]
    fn count(&mut self) {
        let Some(code) = &self.code else {
            return;
        };
        let used = self.turns_given - self.turns;
        self.turns_given = self.turns;
        // SAFETY: the interpreter running this, and the code's own table.
        unsafe {
            let countdown = &raw mut (*self.interp).gil_countdown;
            // (Calls have counted there too meanwhile.)
            *countdown = (*countdown).saturating_sub(used).max(1);
            #[cfg(feature = "jit")]
            {
                (*self.quick.ext).frame_jit.count_turns(self.heat);
                code.jit_hint.count_backedges(used);
            }
            #[cfg(not(feature = "jit"))]
            let _ = code;
        }
        self.heat = 0;
    }

    /// Work out how many back edges can go by before anything they count is
    /// due: that many only count themselves.
    #[inline]
    fn settle(&mut self) {
        self.count();
        // SAFETY: as in `count`, and the activation's frame, which is
        // running.
        unsafe {
            if self.code.is_none() {
                let frame = &*self.frame;
                self.code = Some(frame.code.clone());
            }
            #[allow(unused_mut)]
            let mut quiet = (*self.interp).gil_countdown.saturating_sub(1);
            #[cfg(feature = "jit")]
            {
                let n = self.quick.ops.len() as u32;
                quiet = quiet
                    .min(
                        (*self.quick.ext)
                            .frame_jit
                            .quiet_turns(n, self.quick.hot_at),
                    )
                    .min(crate::tier2::quiet_backedges(&(*self.frame).code));
            }
            if crate::hot_gates::loop_gen() != self.snap_gen {
                quiet = 0;
            }
            self.turns = quiet;
            self.turns_given = quiet;
        }
    }

    /// The code's quick form.
    #[inline(always)]
    pub(crate) fn quick(&self) -> &'a QuickCode {
        self.quick
    }

    /// Run the activation from the instruction at `pc`, with `len` operands
    /// on the stack at `base`, for as long as the arms serve it.
    ///
    /// # Safety
    ///
    /// The frame is the running activation of the code this was made for,
    /// with the locals (at `lbase`) and the room for operands its form asks
    /// (see [`QuickSlot::ready`]), and [`Running::starts_at`] held. The
    /// running thread holds the GIL.
    #[inline(always)]
    pub(crate) unsafe fn run(
        &mut self,
        lbase: *mut Object,
        base: *mut Object,
        pc: usize,
        len: usize,
    ) -> Stopped {
        // SAFETY: per the caller.
        unsafe {
            self.to = std::ptr::null();
            let ops: *const u32 = self.quick.ops.as_ptr().cast();
            let start = ops.add(pc);
            let ip = go(At {
                ip: start,
                sp: base.add(len),
                locals: lbase,
                cx: self,
                w: 0,
                arms: &raw const ARMS,
            });
            let pc = ip.offset_from(ops) as usize;
            Stopped {
                pc,
                len: self.sp.offset_from(base) as usize,
                last: if ip == self.to {
                    Some(self.from.offset_from(ops) as usize)
                } else if ip == start {
                    None
                } else {
                    Some(pc - 1)
                },
            }
        }
    }
}

impl Drop for Running<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.code.is_some() {
            self.count();
        }
    }
}

/// An arm's state, all of it in argument registers: the instruction, the
/// operand stack's top, the locals, the activation, the instruction's word
/// and the arms' table.
#[derive(Clone, Copy)]
struct At<'a> {
    ip: *const u32,
    sp: *mut Object,
    locals: *mut Object,
    cx: *mut Running<'a>,
    w: u32,
    arms: *const Arms,
}

/// The arms by number (the numbers past the last are `EXIT` too, so any
/// byte's low six bits name one).
struct Arms([Arm; 64]);

/// An arm runs its instruction and ends in a jump to the next one's: a call
/// in tail position with the same argument registers, which the optimized
/// builds this is made for turn into one. (Were a target not to, the calls
/// would nest no deeper than the instructions between two checks of the
/// interpreter's countdown, 128 back edges at the most.) The result is the
/// instruction it stopped at.
#[cfg(target_arch = "x86_64")]
type Arm = unsafe extern "sysv64" fn(
    *const u32,
    *mut Object,
    *mut Object,
    *mut Running<'_>,
    u32,
    *const Arms,
) -> *const u32;
#[cfg(not(target_arch = "x86_64"))]
type Arm = unsafe extern "C" fn(
    *const u32,
    *mut Object,
    *mut Object,
    *mut Running<'_>,
    u32,
    *const Arms,
) -> *const u32;

/// Run the instruction at `s.ip`.
#[inline(always)]
unsafe fn go(s: At<'_>) -> *const u32 {
    // SAFETY: the caller's: `ip` is inside the code's table, whose words
    // `QuickCode::build` made.
    unsafe {
        let w = *s.ip;
        let arm = *(&raw const (*s.arms).0)
            .cast::<Arm>()
            .add((w & 0x3f) as usize);
        arm(s.ip, s.sp, s.locals, s.cx, w, s.arms)
    }
}

impl At<'_> {
    #[inline(always)]
    fn arg(self) -> usize {
        (self.w >> 8) as usize
    }

    #[inline(always)]
    unsafe fn local(self, i: usize) -> *mut Object {
        // SAFETY: the caller's: `i` is one of the form's locals.
        unsafe { self.locals.add(i) }
    }

    /// The operand of the instruction `n` on.
    #[inline(always)]
    unsafe fn arg_at(self, n: usize) -> usize {
        // SAFETY: the caller's: the instruction exists.
        unsafe { (*self.ip.add(n) >> 8) as usize }
    }

    /// Leave this instruction to the core loop.
    #[inline(always)]
    unsafe fn exit(self) -> *const u32 {
        // SAFETY: the activation outlives its arms.
        unsafe { (*self.cx).sp = self.sp };
        self.ip
    }

    /// Go on `n` instructions later, the last of them run here, with the
    /// stack's top at `sp`.
    #[inline(always)]
    unsafe fn next(self, n: usize, sp: *mut Object) -> *const u32 {
        // SAFETY: the caller's.
        unsafe {
            go(At {
                ip: self.ip.add(n),
                sp,
                ..self
            })
        }
    }

    /// Push a copy of the value at `v` and go on `n` instructions later.
    #[inline(always)]
    unsafe fn push(self, v: *const Object, n: usize) -> *const u32 {
        // SAFETY: the caller's: a live value, room on the stack.
        unsafe {
            retain(v);
            copy(v, self.sp);
            self.next(n, self.sp.add(1))
        }
    }

    /// Take the branch `at` instructions on, or not, with the stack's top at
    /// `sp`. (Its operand is its distance, then whether a `NOT_TAKEN`
    /// follows it.)
    #[inline(always)]
    unsafe fn branch(self, at: usize, taken: bool, sp: *mut Object) -> *const u32 {
        // SAFETY: the caller's: a branch, whose target is in the code.
        unsafe {
            let j = self.ip.add(at);
            let d = (*j >> 8) as usize;
            if taken {
                return self.jump(j, j.add(1 + (d >> 1)), sp);
            }
            go(At {
                ip: j.add(1 + (d & 1)),
                sp,
                ..self
            })
        }
    }

    /// Go from the branch at `from` to `to`.
    #[inline(always)]
    unsafe fn jump(self, from: *const u32, to: *const u32, sp: *mut Object) -> *const u32 {
        // SAFETY: the caller's.
        unsafe {
            (*self.cx).from = from;
            (*self.cx).to = to;
            go(At { ip: to, sp, ..self })
        }
    }

    /// End a test: a branch on it `at` instructions on runs with it, or its
    /// value goes to `slot`, the stack's new last.
    #[inline(always)]
    unsafe fn test(self, t: bool, at: usize, slot: *mut Object) -> *const u32 {
        // SAFETY: the caller's: `slot` holds nothing to release.
        unsafe {
            let op = arm(*self.ip.add(at));
            if op == q::JUMP_FALSE || op == q::JUMP_TRUE {
                return self.branch(at, t == (op == q::JUMP_TRUE), slot);
            }
            slot.write(crate::bool_hot(t));
            self.next(at, slot.add(1))
        }
    }
}

/// Leave the instruction to the core loop unless `$e` holds.
macro_rules! want {
    ($s:ident, $e:expr) => {
        if !$e {
            return $s.exit();
        }
    };
}

/// Leave the instruction to the core loop unless the pattern matches.
macro_rules! bind {
    ($s:ident, $p:pat = $e:expr) => {
        let $p = $e else { return $s.exit() };
    };
}

/// The arms: each one's name, state and body, whose operands were checked
/// when the table was made. A value leaves its slot by a plain decrement,
/// which `sheds` tested first; nothing here runs Python code, so no other
/// borrow of a container can exist while an arm reads or writes it; and an
/// arm that stops has changed nothing.
macro_rules! arms {
    ($($name:ident($s:ident) $body:block)*) => {$(
        #[cfg(target_arch = "x86_64")]
        #[inline(never)]
        unsafe extern "sysv64" fn $name(
            ip: *const u32,
            sp: *mut Object,
            locals: *mut Object,
            cx: *mut Running<'_>,
            w: u32,
            arms: *const Arms,
        ) -> *const u32 {
            let $s = At { ip, sp, locals, cx, w, arms };
            // SAFETY: as the macro says.
            unsafe { $body }
        }
        #[cfg(not(target_arch = "x86_64"))]
        #[inline(never)]
        unsafe extern "C" fn $name(
            ip: *const u32,
            sp: *mut Object,
            locals: *mut Object,
            cx: *mut Running<'_>,
            w: u32,
            arms: *const Arms,
        ) -> *const u32 {
            let $s = At { ip, sp, locals, cx, w, arms };
            // SAFETY: as the macro says.
            unsafe { $body }
        }
    )*};
}

/// A binary operator's result over two machine ints, or over two floats (an
/// int beside a float as one), in the lower operand's slot.
#[inline(always)]
unsafe fn arith(
    s: At<'_>,
    int: impl FnOnce(i64, i64) -> Option<i64>,
    real: impl FnOnce(f64, f64) -> f64,
) -> *const u32 {
    // SAFETY: the caller's: two operands.
    unsafe {
        let (l, r) = (s.sp.sub(2), s.sp.sub(1));
        let number = |v: &Object| match v {
            Object::Float(f) => Some(*f),
            Object::Int(i) => Some(*i as f64),
            _ => None,
        };
        if let (Object::Int(a), Object::Int(b)) = (&*l, &*r) {
            bind!(s, Some(v) = int(*a, *b));
            l.write(crate::int_hot(v));
        } else {
            bind!(s, (Some(x), Some(y)) = (number(&*l), number(&*r)));
            let v = real(x, y);
            // (A new NaN has an identity of its own.)
            want!(s, !v.is_nan());
            l.write(float(v));
        }
        s.next(1, r)
    }
}

/// [`arith`] over two machine ints alone.
#[inline(always)]
unsafe fn ints(s: At<'_>, op: impl FnOnce(i64, i64) -> Option<i64>) -> *const u32 {
    // SAFETY: the caller's: two operands.
    unsafe {
        let (l, r) = (s.sp.sub(2), s.sp.sub(1));
        bind!(s, (Object::Int(a), Object::Int(b)) = (&*l, &*r));
        bind!(s, Some(v) = op(*a, *b));
        l.write(crate::int_hot(v));
        s.next(1, r)
    }
}

/// The next item of an iterator over a list or a tuple, where it lies.
/// `None`: the core loop's (the first step settles the site's cache, and the
/// last lets go of the iterator).
#[inline(always)]
unsafe fn item(it: &mut PyIterator) -> Option<*const Object> {
    // SAFETY: the caller's: a view between two instructions.
    unsafe {
        let v = match it {
            PyIterator::List { items, index, .. } if *index != 0 => {
                let v = items.peek_guarded()?.get(*index)?;
                *index += 1;
                v
            }
            PyIterator::Tuple { items, index } if *index != 0 => {
                let v = items.get(*index)?;
                *index += 1;
                v
            }
            _ => return None,
        };
        Some(v)
    }
}

/// The truth of what a test left on the stack.
#[inline(always)]
fn tested(v: &Object) -> Option<bool> {
    match v {
        Object::Bool(b) => Some(*b),
        Object::None => Some(false),
        Object::Int(i) => Some(*i != 0),
        _ => None,
    }
}

arms! {
    stop(s) { s.exit() }
    load_fast(s) {
        let v = s.local(s.arg());
        want!(s, !matches!(&*v, Object::Unbound));
        s.push(v, 1)
    }
    load_load(s) {
        let (a, b) = (s.local(s.arg()), s.local(s.arg_at(1)));
        want!(s, !matches!(&*a, Object::Unbound) && !matches!(&*b, Object::Unbound));
        retain(a);
        copy(a, s.sp);
        retain(b);
        copy(b, s.sp.add(1));
        s.next(2, s.sp.add(2))
    }
    load_store(s) {
        let (from, to) = (s.local(s.arg()), s.local(s.arg_at(1)));
        want!(s, !matches!(&*from, Object::Unbound | Object::Cell(_)) && sheds(to));
        retain(from);
        shed(to);
        copy(from, to);
        s.next(2, s.sp)
    }
    load_jump_none(s) {
        let v = &*s.local(s.arg() >> 1);
        want!(s, !matches!(v, Object::Unbound));
        s.branch(1, matches!(v, Object::None) == (s.arg() & 1 != 0), s.sp)
    }
    load_jump(s) {
        bind!(s, Some(t) = truth(s.local(s.arg() >> 1)));
        s.branch(2, t == (s.arg() & 1 != 0), s.sp)
    }
    load_attr_local(s) {
        bind!(s, Object::Instance(inst) = &*s.local(s.arg()));
        let Some(idx) = position(s.cx, s.arg_at(1), inst) else {
            return find_fields(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        };
        if idx & crate::SLOT_FIELD != 0 {
            return load_slot_local(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        }
        bind!(s, Some(v) = inst.split_field_guarded(idx as usize));
        s.push(v, 2)
    }
    // The same for a `__slots__` member.
    load_slot_local(s) {
        bind!(s, Object::Instance(inst) = &*s.local(s.arg()));
        bind!(s, Some(idx) = position(s.cx, s.arg_at(1), inst));
        bind!(s, Some(v) = inst.laid_out_slot_guarded((idx & !crate::SLOT_FIELD) as usize));
        s.push(v, 2)
    }
    store_attr_local(s) {
        let v = s.sp.sub(1);
        bind!(s, Object::Instance(inst) = &*s.local(s.arg()));
        // (A value that can be part of a cycle has a new instance tracked:
        // the core loop's.)
        want!(s, tag(v) < PLAIN_TAGS || !inst.deferred.get());
        want!(s, !crate::capi_watchers::dicts_active());
        let Some(idx) = position(s.cx, s.arg_at(1), inst) else {
            return find_fields(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        };
        if idx & crate::SLOT_FIELD != 0 {
            return store_slot_local(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        }
        bind!(s, Some(slot) = inst.split_field_guarded(idx as usize));
        want!(s, sheds(slot));
        shed(slot);
        copy(v, std::ptr::from_ref(slot).cast_mut());
        s.next(2, v)
    }
    store_slot_local(s) {
        let v = s.sp.sub(1);
        bind!(s, Object::Instance(inst) = &*s.local(s.arg()));
        bind!(s, Some(idx) = position(s.cx, s.arg_at(1), inst));
        bind!(s, Some(slot) = inst.laid_out_slot_guarded((idx & !crate::SLOT_FIELD) as usize));
        want!(s, sheds(slot));
        shed(slot);
        copy(v, std::ptr::from_ref(slot).cast_mut());
        s.next(2, v)
    }
    load_const(s) { s.push((*s.cx).quick.consts.add(s.arg()), 1) }
    load_small_int(s) {
        s.sp.write(crate::int_hot(s.arg() as i64));
        s.next(1, s.sp.add(1))
    }
    push_null(s) {
        s.sp.write(Object::Unbound);
        s.next(1, s.sp.add(1))
    }
    store_fast(s) {
        let (v, to) = (s.sp.sub(1), s.local(s.arg()));
        want!(s, !matches!(&*v, Object::Cell(_)) && sheds(to));
        shed(to);
        copy(v, to);
        s.next(1, v)
    }
    pop_top(s) {
        let v = s.sp.sub(1);
        want!(s, sheds(v));
        shed(v);
        s.next(1, v)
    }
    nop(s) { s.next(1, s.sp) }
    copy_top(s) { s.push(s.sp.sub(s.arg()), 1) }
    swap(s) {
        std::ptr::swap(s.sp.sub(1), s.sp.sub(s.arg()));
        s.next(1, s.sp)
    }
    jump(s) { s.jump(s.ip, s.ip.add(1 + s.arg()), s.sp) }
    jump_back(s) {
        let turns = (*s.cx).turns;
        if turns == 0 {
            return again(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        }
        (*s.cx).turns = turns - 1;
        (*s.cx).heat += s.arg() as u32;
        s.jump(s.ip, s.ip.add(1).sub(s.arg()), s.sp)
    }
    // A back edge that asks what it counts (see `Running::settle`); one on
    // which anything is due is the core loop's.
    again(s) {
        (*s.cx).settle();
        want!(s, (*s.cx).turns != 0);
        jump_back(s.ip, s.sp, s.locals, s.cx, s.w, s.arms)
    }
    jump_false(s) {
        bind!(s, Some(t) = tested(&*s.sp.sub(1)));
        s.branch(0, !t, s.sp.sub(1))
    }
    jump_true(s) {
        bind!(s, Some(t) = tested(&*s.sp.sub(1)));
        s.branch(0, t, s.sp.sub(1))
    }
    jump_none(s) {
        let v = s.sp.sub(1);
        want!(s, sheds(v));
        shed(v);
        s.branch(0, matches!(&*v, Object::None), v)
    }
    jump_not_none(s) {
        let v = s.sp.sub(1);
        want!(s, sheds(v));
        shed(v);
        s.branch(0, !matches!(&*v, Object::None), v)
    }
    half(s) {
        let v = s.sp.sub(1);
        let goes_on = match s.arg() >> 1 {
            0 => matches!(&*v, Object::Bool(true)),
            1 => matches!(&*v, Object::Bool(false)),
            2 => !matches!(&*v, Object::None),
            _ => matches!(&*v, Object::None),
        };
        want!(s, goes_on && sheds(v));
        shed(v);
        s.next(1 + (s.arg() & 1) as usize, v)
    }
    to_bool(s) {
        let v = s.sp.sub(1);
        bind!(s, Some(t) = truth(v));
        want!(s, sheds(v));
        shed(v);
        s.test(t, 1, v)
    }
    not(s) {
        let v = s.sp.sub(1);
        bind!(s, Some(t) = tested(&*v));
        v.write(crate::bool_hot(!t));
        s.next(1, s.sp)
    }
    is(s) {
        let (l, r) = (s.sp.sub(2), s.sp.sub(1));
        let (a, b) = (tag(l), tag(r));
        let same = if a != b {
            false
        } else if a >= PLAIN_TAGS {
            // (Equal big ints and complex numbers are the same object too,
            // and so are two handles on one object of an extension's:
            // `Object::is_same`.)
            want!(s, !matches!(&*l, Object::Long(_) | Object::Complex(_) | Object::Foreign(_)));
            word(l) == word(r)
        } else {
            want!(s, matches!(&*l, Object::None));
            true
        };
        want!(s, sheds(l) && sheds(r));
        want!(s, !same || a < PLAIN_TAGS || sheds_two(l));
        shed(r);
        shed(l);
        s.test(same == (s.arg() == 0), 1, l)
    }
    compare_op(s) {
        let (l, r) = (s.sp.sub(2), s.sp.sub(1));
        // (A comparison's kind, as the core loop's arm reads it.)
        let kind: CompareKind = std::mem::transmute(s.arg() as u8);
        let t = match (&*l, &*r) {
            (Object::Int(a), Object::Int(b)) => compare(kind, a, b),
            (Object::Float(a), Object::Float(b)) => {
                want!(s, !a.is_nan() && !b.is_nan());
                compare(kind, a, b)
            }
            (Object::Str(a), Object::Str(b))
                if matches!(kind, CompareKind::Eq | CompareKind::NotEq) =>
            {
                // (Text of one length is compared by the core loop.)
                let same = crate::shared_value::SharedStr::ptr_eq(a, b);
                want!(s, same || a.len() != b.len());
                want!(s, sheds(l) && sheds(r) && (!same || sheds_two(l)));
                shed(r);
                shed(l);
                same == (kind == CompareKind::Eq)
            }
            _ => return s.exit(),
        };
        s.test(t, 1, l)
    }
    add(s) { arith(s, i64::checked_add, |x, y| x + y) }
    sub(s) { arith(s, i64::checked_sub, |x, y| x - y) }
    mul(s) { arith(s, i64::checked_mul, |x, y| x * y) }
    div(s) {
        let (l, r) = (s.sp.sub(2), s.sp.sub(1));
        bind!(s, (Object::Float(x), Object::Float(y)) = (&*l, &*r));
        let v = *x / *y;
        want!(s, *y != 0.0 && !v.is_nan());
        l.write(float(v));
        s.next(1, r)
    }
    // (Floored: a sign on either side is the core loop's.)
    floor_div(s) { ints(s, |a, b| (a >= 0 && b > 0).then(|| a.wrapping_div(b.max(1)))) }
    modulo(s) { ints(s, |a, b| (a >= 0 && b > 0).then(|| a.wrapping_rem(b.max(1)))) }
    and(s) { ints(s, |a, b| Some(a & b)) }
    or(s) { ints(s, |a, b| Some(a | b)) }
    xor(s) { ints(s, |a, b| Some(a ^ b)) }
    shl(s) {
        ints(s, |a, b| {
            let v = a.wrapping_shl(b as u32);
            ((0..63).contains(&b) && v.wrapping_shr(b as u32) == a).then_some(v)
        })
    }
    shr(s) { ints(s, |a, b| (0..64).contains(&b).then(|| a.wrapping_shr(b as u32))) }
    for_iter(s) {
        bind!(s, Object::Iter(it) = &*s.sp.sub(1));
        bind!(s, Some(it) = it.peek_guarded_mut());
        match it {
            PyIterator::Range { current, stop, step } => {
                let (i, by) = (*current, *step);
                want!(s, if by > 0 { i < *stop } else { by < 0 && i > *stop });
                *current = i.wrapping_add(by);
                s.sp.write(crate::int_hot(i));
            }
            _ => {
                bind!(s, Some(v) = item(it));
                retain(v);
                copy(v, s.sp);
            }
        }
        s.next(1, s.sp.add(1))
    }
    // The same with the loop's variable, which takes the item straight away.
    for_store(s) {
        bind!(s, Object::Iter(it) = &*s.sp.sub(1));
        bind!(s, Some(it) = it.peek_guarded_mut());
        let to = s.local(s.arg());
        if !sheds(to) {
            return for_iter(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        }
        if let PyIterator::Range { current, stop, step } = it {
            let (i, by) = (*current, *step);
            want!(s, if by > 0 { i < *stop } else { by < 0 && i > *stop });
            *current = i.wrapping_add(by);
            shed(to);
            to.write(crate::int_hot(i));
            return s.next(2, s.sp);
        }
        for_store_item(s.ip, s.sp, s.locals, s.cx, s.w, s.arms)
    }
    for_store_item(s) {
        bind!(s, Object::Iter(it) = &*s.sp.sub(1));
        bind!(s, Some(v) = item(&mut *it.as_ptr()));
        let to = s.local(s.arg());
        retain(v);
        if matches!(&*v, Object::Cell(_)) {
            copy(v, s.sp);
            return s.next(1, s.sp.add(1));
        }
        shed(to);
        copy(v, to);
        s.next(2, s.sp)
    }
    load_global(s) {
        let a = s.arg() as u32;
        let stamps = (*s.cx).quick.stamps.load(Relaxed);
        if stamps.is_null() {
            return find_tables(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        }
        let slot = &*stamps.add((a & GLOBAL_RANK) as usize);
        // The value the site last read, while the namespaces are as they
        // were then (see `StampSlot::value`).
        let held = slot.value();
        let f = &*(*s.cx).frame;
        let stamp = &*slot.0.get();
        want!(
            s,
            held != 0
                && stamp[0] == crate::specialize::rc_id(&f.globals)
                && stamp[1] == (*f.globals.as_ptr()).mutation_stamp()
                && f.builtins_obj().is_none()
        );
        let v = (held & !1) as *const Object;
        let interp = &*(*s.cx).interp;
        if held & 1 == 0 {
            want!(s, stamp[2] == 0);
        } else {
            want!(
                s,
                !interp.globals_missing_any.get()
                    && stamp[2] == (*f.builtins.as_ptr()).mutation_stamp()
            );
        }
        if a & (GLOBAL_CALL | GLOBAL_ATTR) != 0 {
            let here = match &*v {
                Object::Type(_) => a & GLOBAL_ATTR == 0,
                Object::Function(f) if a & GLOBAL_CALL != 0 => {
                    let code = &*f.code.as_ptr();
                    code.jit_hint.pure_leaf() == Some(false)
                }
                Object::Builtin(b) if a & GLOBAL_CALL != 0 => interp
                    .leaf_fns
                    .get()
                    .is_some_and(|l| crate::sync::Rc::as_ptr(b) as usize != l.len_ptr),
                _ => true,
            };
            want!(s, here);
        }
        s.push(v, 1)
    }
    load_attr(s) {
        let top = s.sp.sub(1);
        bind!(s, Object::Instance(inst) = &*top);
        let Some(idx) = position(s.cx, s.arg(), inst) else {
            return find_fields(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        };
        if idx & crate::SLOT_FIELD != 0 {
            return load_slot(s.ip, s.sp, s.locals, s.cx, s.w, s.arms);
        }
        want!(s, sheds(top));
        bind!(s, Some(v) = inst.split_field_guarded(idx as usize));
        retain(v);
        let count = word(top) as *mut usize;
        *count = (*count).wrapping_sub(1);
        copy(v, top);
        s.next(1, s.sp)
    }
    load_slot(s) {
        let top = s.sp.sub(1);
        bind!(s, Object::Instance(inst) = &*top);
        bind!(s, Some(idx) = position(s.cx, s.arg(), inst));
        want!(s, sheds(top));
        bind!(s, Some(v) = inst.laid_out_slot_guarded((idx & !crate::SLOT_FIELD) as usize));
        retain(v);
        let count = word(top) as *mut usize;
        *count = (*count).wrapping_sub(1);
        copy(v, top);
        s.next(1, s.sp)
    }
    find_fields(s) {
        let quick = (*s.cx).quick;
        want!(s, quick.fields.load(Relaxed).is_null());
        quick.find_tables();
        want!(s, !quick.fields.load(Relaxed).is_null());
        go(s)
    }
    // The per-site tables, once the code has them (the core loop makes them).
    find_tables(s) {
        let quick = (*s.cx).quick;
        quick.find_tables();
        want!(s, !quick.stamps.load(Relaxed).is_null());
        go(s)
    }
    load_deref(s) {
        let f = &*(*s.cx).frame;
        bind!(s, Some(cell) = f.cells.get(s.arg()));
        bind!(s, Some(v) = cell.peek_guarded());
        want!(s, !matches!(v, Object::Unbound));
        s.push(v, 1)
    }
    subscr(s) {
        let (c, k) = (s.sp.sub(2), s.sp.sub(1));
        bind!(s, Object::Int(i) = &*k);
        let i = *i as usize;
        let v = match &*c {
            Object::List(xs) => {
                bind!(s, Some(xs) = xs.peek_guarded());
                xs.get(i)
            }
            Object::Tuple(t) => t.get(i),
            _ => None,
        };
        // (An index from the end is the core loop's, and the site's first
        // run, which settles its cache.)
        bind!(s, Some(v) = v);
        want!(s, sheds(c));
        let f = &*(*s.cx).frame;
        want!(
            s,
            !matches!(
                f.code.caches.get(s.ip.offset_from((*s.cx).quick.ops.as_ptr().cast()) as u32),
                weavepy_compiler::InlineCache::Empty
            )
        );
        retain(v);
        shed(c);
        copy(v, c);
        s.next(1, k)
    }
    list_append(s) {
        let v = s.sp.sub(1);
        bind!(s, Object::List(xs) = &*s.sp.sub(1 + s.arg()));
        bind!(s, Some(xs) = xs.peek_guarded_mut());
        let n = xs.len();
        want!(s, n < xs.capacity());
        copy(v, xs.as_mut_ptr().add(n));
        xs.set_len(n + 1);
        s.next(1, v)
    }
}

static ARMS: Arms = {
    let mut a: [Arm; 64] = [stop; 64];
    a[q::LOAD_FAST as usize] = load_fast;
    a[q::LOAD_LOAD as usize] = load_load;
    a[q::LOAD_STORE as usize] = load_store;
    a[q::LOAD_JUMP_NONE as usize] = load_jump_none;
    a[q::LOAD_JUMP as usize] = load_jump;
    a[q::LOAD_ATTR_LOCAL as usize] = load_attr_local;
    a[q::STORE_ATTR_LOCAL as usize] = store_attr_local;
    a[q::LOAD_CONST as usize] = load_const;
    a[q::LOAD_SMALL_INT as usize] = load_small_int;
    a[q::PUSH_NULL as usize] = push_null;
    a[q::STORE_FAST as usize] = store_fast;
    a[q::POP_TOP as usize] = pop_top;
    a[q::NOP as usize] = nop;
    a[q::COPY as usize] = copy_top;
    a[q::SWAP as usize] = swap;
    a[q::JUMP as usize] = jump;
    a[q::JUMP_BACK as usize] = jump_back;
    a[q::JUMP_FALSE as usize] = jump_false;
    a[q::JUMP_TRUE as usize] = jump_true;
    a[q::JUMP_NONE as usize] = jump_none;
    a[q::JUMP_NOT_NONE as usize] = jump_not_none;
    a[q::HALF as usize] = half;
    a[q::TO_BOOL as usize] = to_bool;
    a[q::NOT as usize] = not;
    a[q::IS as usize] = is;
    a[q::COMPARE as usize] = compare_op;
    a[q::ADD as usize] = add;
    a[q::SUB as usize] = sub;
    a[q::MUL as usize] = mul;
    a[q::DIV as usize] = div;
    a[q::FLOOR_DIV as usize] = floor_div;
    a[q::MOD as usize] = modulo;
    a[q::AND as usize] = and;
    a[q::OR as usize] = or;
    a[q::XOR as usize] = xor;
    a[q::SHL as usize] = shl;
    a[q::SHR as usize] = shr;
    a[q::FOR_ITER as usize] = for_iter;
    a[q::FOR_STORE as usize] = for_store;
    a[q::LOAD_GLOBAL as usize] = load_global;
    a[q::LOAD_ATTR as usize] = load_attr;
    a[q::LOAD_DEREF as usize] = load_deref;
    a[q::SUBSCR as usize] = subscr;
    a[q::LIST_APPEND as usize] = list_append;
    Arms(a)
};

/// Whether the value at `p`, on the stack twice, may lose both owners by
/// plain decrements.
#[inline(always)]
unsafe fn sheds_two(p: *const Object) -> bool {
    // SAFETY: the caller's: a live counted value.
    unsafe { *(word(p) as *const usize) > 2 }
}

#[inline(always)]
fn compare<T: PartialOrd>(kind: CompareKind, a: &T, b: &T) -> bool {
    match kind {
        CompareKind::Lt => a < b,
        CompareKind::LtE => a <= b,
        CompareKind::Eq => a == b,
        CompareKind::NotEq => a != b,
        CompareKind::Gt => a > b,
        CompareKind::GtE => a >= b,
    }
}

/// `Object::Float(v)` of a number, as two whole words (see
/// `crate::object::fresh_float`, which also names a NaN).
#[inline(always)]
fn float(v: f64) -> Object {
    const FLOAT_TAG: u64 = 4;
    // SAFETY: `Object::Float`'s layout, as `fresh_float` builds it.
    unsafe { std::mem::transmute::<[u64; 2], Object>([FLOAT_TAG, v.to_bits()]) }
}

/// The position the site of rank `rank` has recorded for its attribute on
/// instances of `inst`'s class as it is now (see `crate::field_slot_hit`).
///
/// # Safety
///
/// As `crate::field_slot_hit`; the rank is a site's of the running code.
#[inline(always)]
unsafe fn position(
    cx: *const Running<'_>,
    rank: usize,
    inst: &crate::types::PyInstance,
) -> Option<u32> {
    // SAFETY: the extension owns the table, which has an entry per site; the
    // rest is the caller's.
    unsafe {
        let table = (*cx).quick.fields.load(Relaxed);
        if table.is_null() {
            return None;
        }
        let (ver, idx) = (*table.add(rank)).get();
        (inst.cls_raw().attr_version.peek() == ver).then_some(idx)
    }
}
