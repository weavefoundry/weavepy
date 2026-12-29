//! `sys.monitoring` (PEP 669) events that cost nothing where they don't
//! fire, as in CPython: while every active tool asks only for events tied to
//! a place in the code (a function's start, a line, a return, a branch), the
//! places where one can still fire are *armed*. Each holds an
//! [`OpCode::Instrumented`] over its instruction, which fires the events and
//! runs the instruction ([`Interpreter::instrumented_step`]), and which
//! every fast path leaves alone as it does any instruction it doesn't know:
//! the frame compiler leaves its code there, the leaf evaluators decline the
//! body. A callback that returns `DISABLE` disarms the place. Everything
//! else runs at full speed, so a program under `coverage` settles as its
//! lines have run.
//!
//! What the VM has derived from a code object's instructions (its verdicts,
//! caches, and compiled code) is thrown away when places in it are armed,
//! and all code objects' when that happens to code that others may already
//! run in line. Tier 2 keeps its code in tables of each thread's own, so it
//! stays off meanwhile.
//!
//! An exception that passes through fires its events where the interpreter
//! unwinds or throws, and `cProfile`'s profiler, when it's the only tool,
//! gets its events with nothing built for them (see
//! [`crate::stdlib::lsprof_native`]).
//!
//! A trace or profile function, another event (a raise, a jump), or free
//! threading has all code run on the general loop instead, which fires the
//! events itself (see [`crate::trace::any_observers_active`]).

use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use weavepy_compiler::{CodeObject, OpCode};

use crate::error::RuntimeError;
use crate::object::Object;
use crate::stdlib::lsprof_native as lsprof;
use crate::sync::Rc;
use crate::trace::{self, event_mask};
use crate::{CodeConstObjects, Frame, Interpreter, StepOutcome};

const START: u32 = event_mask(trace::EVENT_PY_START);
const RESUME: u32 = event_mask(trace::EVENT_PY_RESUME);
const RETURN: u32 = event_mask(trace::EVENT_PY_RETURN);
const YIELD: u32 = event_mask(trace::EVENT_PY_YIELD);
const LINE: u32 = event_mask(trace::EVENT_LINE);
const LEFT: u32 = event_mask(trace::EVENT_BRANCH_LEFT);
const RIGHT: u32 = event_mask(trace::EVENT_BRANCH_RIGHT);
const CALL: u32 = event_mask(trace::EVENT_CALL);

/// The events that arm places.
const PLACED: u32 = START | RESUME | RETURN | YIELD | LINE | LEFT | RIGHT | CALL;

/// The events of a function's exceptional ways in and out: they fire where
/// the interpreter unwinds or throws, so its activations must all be the
/// interpreter's (see [`Place::keeps`]).
const ODD: u32 = event_mask(trace::EVENT_PY_THROW) | event_mask(trace::EVENT_PY_UNWIND);

/// The events that don't need the general loop (a call's end comes with the
/// call).
pub(crate) const LOCATABLE: u32 =
    PLACED | ODD | event_mask(trace::EVENT_C_RETURN) | event_mask(trace::EVENT_C_RAISE);

/// How many times all code may be reset (see [`reset_all`]) before the
/// general loop takes over for good: the replaced state lives as long as its
/// code.
const MOST_RESETS: u32 = 8;

static RESETS: AtomicU32 = AtomicU32::new(0);

/// Whether a program has toggled tools so often that places are no longer
/// armed.
pub(crate) fn worn_out() -> bool {
    /// (`WEAVEPY_MONITOR_RESETS=n` says how many, for tests.)
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    RESETS.load(Ordering::Relaxed)
        >= *MOST.get_or_init(|| {
            std::env::var("WEAVEPY_MONITOR_RESETS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(MOST_RESETS)
        })
}

/// Moves whenever a code object's derived state is replaced.
static EPOCH: AtomicU32 = AtomicU32::new(0);

/// What holds on to a code object's compiled body from run to run compares
/// this first.
pub(crate) fn epoch() -> u32 {
    EPOCH.load(Ordering::Relaxed)
}

/// The code objects with derived state, by address.
static CODES: Mutex<Option<HashSet<usize, BuildHash>>> = Mutex::new(None);

/// A hash of addresses.
#[derive(Debug, Default, Clone, Copy)]
pub struct BuildHash;

#[derive(Debug)]
pub struct Hash(u64);

impl std::hash::BuildHasher for BuildHash {
    type Hasher = Hash;
    fn build_hasher(&self) -> Hash {
        Hash(0)
    }
}

impl std::hash::Hasher for Hash {
    fn finish(&self) -> u64 {
        self.0 ^ (self.0 >> 32)
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(u64::from(b));
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(u64::from(v));
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(u64::from(v));
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

fn codes<R>(f: impl FnOnce(&mut HashSet<usize, BuildHash>) -> R) -> R {
    let mut codes = CODES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(codes.get_or_insert_with(HashSet::default))
}

/// `code` has its derived state now; its places are armed if they should be.
#[cold]
pub(crate) fn added(code: &CodeObject, ext: &CodeConstObjects) {
    codes(|c| c.insert(std::ptr::from_ref(code) as usize));
    if trace::located() {
        arm(code, ext);
    }
}

/// The derived state of the code object at `code` is gone.
pub(crate) fn removed(code: usize) {
    codes(|c| c.remove(&code));
}

/// One place's events, and the instruction they're about: a branch not
/// taken fires at the `NOT_TAKEN` after it.
#[derive(Clone, Copy, Default)]
pub(crate) struct Place {
    events: u32,
    /// Whether the line event is for some of the ways in only.
    mixed: bool,
    /// Whether this is a jump to a place where that is so: it says that it
    /// came there, which the loops that run instructions don't always know.
    relays: bool,
    /// Whether this is where an activation starts or goes on: it stays armed
    /// while a tool wants the events of exceptions that pass through.
    keeps: bool,
    /// Whether this loads what a call then calls (a call event tells a
    /// method's function and object apart where such a load did).
    loads: bool,
    from: u32,
}

/// The place of every instruction of `code`.
fn places(code: &CodeObject) -> Box<[Place]> {
    let ins = code.instructions.plain();
    let mut out: Vec<Place> = (0..ins.len() as u32)
        .map(|from| Place {
            events: 0,
            from,
            ..Place::default()
        })
        .collect();
    if crate::code_hidden_from_trace(&code.filename) {
        return out.into();
    }
    let lines = crate::linejump::line_event_starts(code);
    let ways = ways_in(code);
    let ends = loop_ends(ins);
    for (pc, i) in ins.iter().enumerate() {
        let not_taken = ins.get(pc + 1).is_some_and(|i| i.op == OpCode::NotTaken);
        let mut events = match i.op {
            OpCode::Resume if i.arg.is_multiple_of(4) => START,
            OpCode::Resume => RESUME,
            OpCode::ReturnValue => RETURN,
            OpCode::YieldValue => YIELD,
            OpCode::Call | OpCode::CallSelf | OpCode::CallKw | OpCode::CallEx => CALL,
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
                if not_taken =>
            {
                out[pc + 1] = Place {
                    events: LEFT,
                    from: pc as u32,
                    ..Place::default()
                };
                RIGHT
            }
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone => LEFT | RIGHT,
            // (Told where only this loop's end goes, so that the loop
            // itself waits for nothing once it has gone round.)
            OpCode::ForIter if ends[pc].is_some() => {
                if let Some(end) = ends[pc] {
                    out[end] = Place {
                        events: RIGHT,
                        from: pc as u32,
                        ..Place::default()
                    };
                }
                LEFT
            }
            OpCode::ForIter => LEFT | RIGHT,
            // (It calls `super`.)
            OpCode::LoadSuperAttr => CALL,
            OpCode::EndSend if not_taken => {
                out[pc + 1] = Place {
                    events: LEFT,
                    from: pc as u32,
                    ..Place::default()
                };
                0
            }
            OpCode::EndAsyncFor => {
                out[pc].from = async_for_source(code, pc) as u32;
                RIGHT
            }
            _ => 0,
        };
        // (A loop's exit skips the `POP_ITER` after its `END_FOR`, which
        // tells by the instruction.)
        let skipped = matches!(i.op, OpCode::EndFor | OpCode::PopIter)
            || (pc > 0 && ins[pc - 1].op == OpCode::EndFor);
        if lines[pc] && !skipped && ways[pc] != SAME {
            events |= LINE;
            out[pc].mixed = ways[pc] & SAME != 0;
        }
        out[pc].events |= events;
        out[pc].keeps = i.op == OpCode::Resume;
        out[pc].loads = i.op == OpCode::LoadMethodAttr;
    }
    for pc in (0..ins.len()).filter(|&pc| ends[pc].is_none()) {
        out[pc].relays = jumps_to(ins, pc).is_some_and(|to| out.get(to).is_some_and(|p| p.mixed));
    }
    out.into()
}

/// For each `FOR_ITER` the `END_FOR` that its end goes to, where nothing
/// else does.
fn loop_ends(ins: &[weavepy_compiler::Instruction]) -> Vec<Option<usize>> {
    let end = |pc: usize| {
        let to = pc + 1 + ins[pc].arg as usize;
        (ins[pc].op == OpCode::ForIter
            && ins.get(to).is_some_and(|i| i.op == OpCode::EndFor)
            && !falls(ins[to - 1].op))
        .then_some(to)
    };
    let mut out: Vec<Option<usize>> = (0..ins.len()).map(end).collect();
    if out.iter().all(Option::is_none) {
        return out;
    }
    let mut ways = vec![0u8; ins.len()];
    for (pc, i) in ins.iter().enumerate() {
        let next = pc + 1;
        let to = match i.op {
            OpCode::ForIter | OpCode::Send => Some(next + i.arg as usize),
            // (Its own way on isn't one in.)
            OpCode::EndFor => None,
            _ => jumps_to(ins, pc),
        };
        if let Some(w) = to.and_then(|to| ways.get_mut(to)) {
            *w = w.saturating_add(1);
        }
    }
    for end in &mut out {
        if end.is_some_and(|to| ways[to] != 1) {
            *end = None;
        }
    }
    out
}

/// The `END_SEND` that an `END_ASYNC_FOR` at `pc` reports its branch from
/// (its argument carries nothing): the target of the first `SEND` in the
/// range the instruction handles.
pub(crate) fn async_for_source(code: &CodeObject, pc: usize) -> usize {
    let ins = code.instructions.plain();
    code.exception_table
        .iter()
        .filter(|h| h.handler as usize == pc)
        .find_map(|h| {
            (h.start as usize..(h.end as usize).min(ins.len())).find(|&k| ins[k].op == OpCode::Send)
        })
        .map_or(pc, |send| send + 1 + ins[send].arg as usize)
}

/// [`ways_in`]: from an instruction on the same line.
const SAME: u8 = 1;

/// [`ways_in`]: from one on another line, or none.
const OTHER: u8 = 2;

/// How execution gets to each instruction of `code`: a line event fires
/// only if the line changes, so not where each way in comes from the same
/// line (where the two sides of `a if b else c` meet).
fn ways_in(code: &CodeObject) -> Vec<u8> {
    let ins = code.instructions.plain();
    let line = |pc: usize| code.linetable.get(pc).copied().unwrap_or(0);
    let mut out = vec![0; ins.len()];
    if let Some(first) = out.first_mut() {
        *first = OTHER;
    }
    let mut way = |from: usize, to: usize| {
        if let Some(w) = out.get_mut(to) {
            *w |= if line(from) != line(to) {
                OTHER
            } else if ins[from].op == OpCode::Resume {
                SAME | OTHER
            } else {
                SAME
            };
        }
    };
    for (pc, i) in ins.iter().enumerate() {
        let next = pc + 1;
        match i.op {
            OpCode::JumpBackward => way(pc, next.saturating_sub(i.arg as usize)),
            OpCode::JumpForward
            | OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::ForIter
            | OpCode::Send => {
                let mut to = next + i.arg as usize;
                way(pc, to);
                // (A loop's exit goes on past its `END_FOR` and `POP_ITER`.)
                while i.op == OpCode::ForIter
                    && ins
                        .get(to)
                        .is_some_and(|i| matches!(i.op, OpCode::EndFor | OpCode::PopIter))
                {
                    to += 1;
                    way(pc, to);
                }
            }
            _ => {}
        }
        if falls(i.op) {
            way(pc, next);
        }
    }
    for h in &code.exception_table {
        if let Some(w) = out.get_mut(h.handler as usize) {
            *w |= SAME | OTHER;
        }
    }
    out
}

/// Whether the instruction after an `op` can run next.
fn falls(op: OpCode) -> bool {
    !matches!(
        op,
        OpCode::JumpForward
            | OpCode::JumpBackward
            | OpCode::ReturnValue
            | OpCode::RaiseVarargs
            | OpCode::Reraise
    )
}

/// Where the instruction at `pc` jumps, if it does (a loop's end goes on
/// past its `END_FOR` and `POP_ITER`).
fn jumps_to(ins: &[weavepy_compiler::Instruction], pc: usize) -> Option<usize> {
    let i = ins.get(pc)?;
    let next = pc + 1;
    match i.op {
        OpCode::JumpBackward => Some(next.saturating_sub(i.arg as usize)),
        OpCode::JumpForward
        | OpCode::PopJumpIfFalse
        | OpCode::PopJumpIfTrue
        | OpCode::PopJumpIfNone
        | OpCode::PopJumpIfNotNone => Some(next + i.arg as usize),
        OpCode::ForIter => {
            let mut to = next + i.arg as usize;
            while ins
                .get(to)
                .is_some_and(|i| matches!(i.op, OpCode::EndFor | OpCode::PopIter))
            {
                to += 1;
            }
            Some(to)
        }
        OpCode::EndFor => Some(past_end_for(ins, pc)),
        _ => None,
    }
}

/// Where a loop that ends at the `END_FOR` at `pc` goes on: past the
/// `POP_ITER` too, whose iterator is gone.
pub(crate) fn past_end_for(ins: &[weavepy_compiler::Instruction], pc: usize) -> usize {
    let pops = ins
        .get(pc + 1)
        .is_some_and(|i| matches!(i.op, OpCode::PopIter | OpCode::PopTop));
    pc + 1 + usize::from(pops)
}

/// What the tools want of one code object.
struct Asks<'a> {
    tools: &'a trace::MonitoringTools,
    id: u64,
    /// The events of each tool, and of any.
    of: [u32; 6],
    any: u32,
    /// See [`trace::profiler_alone`].
    alone: bool,
}

impl<'a> Asks<'a> {
    fn new(tools: &'a trace::MonitoringTools, code: &CodeObject) -> Self {
        let id = std::ptr::from_ref(code) as u64;
        let of = tools.effective_events(id);
        Asks {
            tools,
            id,
            of,
            any: of.iter().fold(0, |any, of| any | of),
            alone: trace::profiler_alone(),
        }
    }

    /// Whether something waits at `pc`: an event there, or the line event
    /// of the place it jumps to.
    fn wanted(&self, code: &CodeObject, places: &[Place], pc: usize) -> bool {
        let place = places[pc];
        if place.events & self.any == 0 && !place.keeps && !place.loads && !place.relays {
            return false;
        }
        if self.alone && code.instructions.plain()[pc].op == OpCode::LoadSuperAttr {
            return false;
        }
        self.waits(place) != 0
            || (place.keeps && self.any & ODD != 0)
            || (place.loads && !self.alone && self.any & CALL != 0)
            || (place.relays
                && jumps_to(code.instructions.plain(), pc)
                    .is_some_and(|to| self.waits(places[to]) & LINE != 0))
    }

    /// What stands at `pc` while something waits there (see
    /// [`Self::wanted`]): where that is a conditional jump's taken side
    /// alone, what runs as the jump does otherwise.
    fn watch(&self, code: &CodeObject, places: &[Place], pc: usize) -> Option<OpCode> {
        if !self.wanted(code, places, pc) {
            return None;
        }
        code.instructions.plain()[pc]
            .op
            .half()
            .filter(|_| self.waits(places[pc]) & !RIGHT == 0)
            .or(Some(OpCode::Instrumented))
    }

    /// The events that can fire at `place`.
    fn waits(&self, place: Place) -> u32 {
        let mut out = 0;
        if place.events & self.any == 0 {
            return 0;
        }
        for (tool, of) in self.of.iter().enumerate() {
            let mut wants = of & place.events;
            while wants != 0 {
                let event = wants.trailing_zeros();
                wants &= wants - 1;
                if !self
                    .tools
                    .is_disabled(self.id, place.from, tool, event as usize)
                {
                    out |= 1 << event;
                }
            }
        }
        out
    }
}

/// Whether some tool gets `event`, the start or the resumption that the
/// `RESUME` at `pc` of `code` makes.
pub(crate) fn watched(code: &CodeObject, pc: usize, event: usize) -> bool {
    let place = Place {
        events: event_mask(event),
        from: pc as u32,
        ..Place::default()
    };
    trace::read_monitoring(|tools| Asks::new(tools, code).waits(place) != 0)
}

/// The place of the instruction at `pc` of `code`, whose derived state is
/// `ext`. (While tools want no more than the starts of a code object's
/// activations, as of most code under `coverage`, no table is made.)
fn place_at(code: &CodeObject, ext: &CodeConstObjects, pc: usize) -> Place {
    match ext.places.get() {
        Some(places) => places.get(pc).copied().unwrap_or_default(),
        None if starts(code, pc) => Place {
            events: START,
            keeps: true,
            from: pc as u32,
            ..Place::default()
        },
        None => Place::default(),
    }
}

/// Whether an activation of `code` starts at `pc`.
fn starts(code: &CodeObject, pc: usize) -> bool {
    code.instructions
        .plain()
        .get(pc)
        .is_some_and(|i| i.op == OpCode::Resume && i.arg.is_multiple_of(4))
}

/// Arm the places of `code` where an event can fire and disarm the others;
/// whether that armed one more.
fn arm(code: &CodeObject, ext: &CodeConstObjects) -> bool {
    let on = trace::located();
    trace::read_monitoring(|tools| {
        let asks = Asks::new(tools, code);
        if ext.places.get().is_none() && (!on || asks.any & !START == 0) {
            let Some(pc) = (0..code.instructions.len()).find(|&pc| starts(code, pc)) else {
                return false;
            };
            let op = (on
                && asks.waits(place_at(code, ext, pc)) != 0
                && !crate::code_hidden_from_trace(&code.filename))
            .then_some(OpCode::Instrumented);
            ext.armed.store(u32::from(op.is_some()), Ordering::Relaxed);
            return code.instructions.put(pc, op);
        }
        let places = ext.places.get_or_init(|| places(code));
        let armed = std::cell::Cell::new(0u32);
        let (more, _) = code.instructions.instrument(|pc| {
            let op = asks.watch(code, places, pc).filter(|_| on);
            armed.set(armed.get() + u32::from(op.is_some()));
            op
        });
        ext.armed.store(armed.get(), Ordering::Relaxed);
        more
    })
}

/// How many times a code object's derived state starts over.
const MOST_REPLACED: usize = 8;

/// Start `code`'s derived state over.
fn reset(code: &CodeObject) {
    // SAFETY: `CodeConstObjects` is the slot's only type; the GIL is held.
    unsafe {
        code.vm_ext
            .replace::<CodeConstObjects>(CodeConstObjects::started_over);
    }
    moved(code);
}

/// What was decided about `code`, whose derived state is `ext`, goes: with
/// that state, unless no instruction but its start was armed (`started`)
/// and nothing much was decided.
fn settled(code: &CodeObject, ext: &CodeConstObjects, started: bool) {
    if started && ext.undecide() {
        moved(code);
    } else {
        reset(code);
    }
}

/// What was decided about `code` is gone.
fn moved(code: &CodeObject) {
    code.jit_hint.instructions_changed();
    EPOCH.fetch_add(1, Ordering::Relaxed);
    // (What is remembered by a code object's address.)
    crate::CODE_DROPS.fetch_add(1, Ordering::Relaxed);
}

/// `code`, whose derived state is `ext`, got hot: if that state was decided
/// while places were armed that no longer are, it starts over instead of
/// compiling (`true`).
pub(crate) fn decide_again(code: &CodeObject, ext: &CodeConstObjects) -> bool {
    if !ext.disarmed.load(Ordering::Relaxed) {
        return false;
    }
    ext.disarmed.store(false, Ordering::Relaxed);
    if !crate::code_vm_ext_existing(code).is_some_and(|e| std::ptr::eq(e, ext)) {
        return false;
    }
    // SAFETY: the slot's only type.
    if unsafe { code.vm_ext.replaced::<CodeConstObjects>() } >= MOST_REPLACED {
        return false;
    }
    reset(code);
    crate::hot_gates::bump_loop_gen();
    true
}

/// Arm `code` anew after its events changed.
fn rearm(code: &CodeObject) {
    let Some(ext) = crate::code_vm_ext_existing(code) else {
        return;
    };
    // Code that is armed where it starts has run on no fast path yet, so
    // nothing else holds what it was before.
    let unseen = code
        .instructions
        .plain()
        .iter()
        .zip(code.instructions.iter())
        .find(|(p, _)| p.op == OpCode::Resume)
        .is_some_and(|(_, live)| live.op == OpCode::Instrumented);
    // (The pairs that run as one hold over a start, but not over the places
    // that are armed now.)
    let started = ext.places.get().is_none() && ext.fast_pairs.get().is_none();
    if arm(code, ext) {
        if unseen {
            code.caches.clear();
            settled(code, ext, started);
        } else {
            reset_all();
        }
    }
    crate::hot_gates::bump_loop_gen();
}

/// Every code object with derived state.
///
/// The GIL is held and nothing the caller does may free one.
fn each(mut f: impl FnMut(&CodeObject)) {
    let all: Vec<usize> = codes(|c| c.iter().copied().collect());
    for code in all {
        // SAFETY: a code object is in the set while its derived state lives,
        // which it owns.
        f(unsafe { &*(code as *const CodeObject) });
    }
}

fn reset_all() {
    RESETS.fetch_add(1, Ordering::Relaxed);
    each(|code| {
        code.caches.clear();
        reset(code);
    });
}

/// The tools' events changed for all code, or whether places are armed did.
pub(crate) fn all_changed() {
    let mut more = false;
    each(|code| {
        if let Some(ext) = crate::code_vm_ext_existing(code) {
            let was = ext.armed.load(Ordering::Relaxed);
            if was == 0 && !trace::located() {
                return;
            }
            more |= arm(code, ext);
            if was != 0 && ext.armed.load(Ordering::Relaxed) == 0 {
                settled(code, ext, ext.places.get().is_none());
            }
        }
    });
    if more {
        reset_all();
    }
    crate::hot_gates::bump_loop_gen();
}

/// The events of the code object at `id` changed.
pub(crate) fn code_changed(code: &CodeObject) {
    if trace::located() {
        rearm(code);
    }
}

/// A callback returned `DISABLE` for `event` at the instruction `from` of
/// `code`.
pub(crate) fn disabled(code: &CodeObject, from: u32) {
    let Some(ext) = crate::code_vm_ext_existing(code) else {
        return;
    };
    let from = from as usize;
    let (mut freed, mut eased) = (0, false);
    trace::read_monitoring(|tools| {
        let asks = Asks::new(tools, code);
        let mut look = |pc: usize| {
            let is = code.instructions[pc].op;
            if !is.is_watched() {
                return;
            }
            let op = match ext.places.get() {
                Some(places) => asks.watch(code, places, pc),
                None => (asks.waits(place_at(code, ext, pc)) != 0).then_some(is),
            };
            if op == Some(is) {
                return;
            }
            code.instructions.ease(pc, op);
            eased = true;
            freed += u32::from(op.is_none());
        };
        let Some(places) = ext.places.get() else {
            if from < code.instructions.len() {
                look(from);
            }
            return;
        };
        // The places that tell of `from`: itself, the `NOT_TAKEN` after it,
        // for the `END_SEND` of an `async for` the `END_ASYNC_FOR`, and for a
        // loop its `END_FOR`.
        let op = code.instructions.plain().get(from).map(|i| i.op);
        let ends = op == Some(OpCode::EndSend);
        let last = if ends { places.len() } else { from + 2 };
        (from..last.min(places.len()))
            .filter(|&pc| places[pc].from as usize == from)
            .for_each(&mut look);
        if op == Some(OpCode::ForIter) {
            let end = from + 1 + code.instructions[from].arg as usize;
            if places.get(end).is_some_and(|p| p.from as usize == from) {
                look(end);
            }
        }
        // (And the jumps that told of coming to it.)
        if places.get(from).is_some_and(|p| p.mixed) {
            (0..places.len())
                .filter(|&pc| places[pc].relays)
                .for_each(&mut look);
        }
    });
    if !eased {
        return;
    }
    let left = ext.armed.load(Ordering::Relaxed).saturating_sub(freed);
    ext.armed.store(left, Ordering::Relaxed);
    if left == 0 {
        settled(code, ext, ext.places.get().is_none());
    } else {
        ext.disarmed.store(true, Ordering::Relaxed);
    }
    crate::hot_gates::bump_loop_gen();
}

/// Whether the line event at `pc`, which some ways in come to from the same
/// line, fires after the instruction at `prev`. (Where that isn't known, an
/// activation has just gone on after a call: at the instruction before.)
///
/// After a `RESUME` it does where that fired an event of its own
/// (`resumed`): CPython runs any other as an instruction of its own kind,
/// which its rule for this doesn't know.
fn line_fires(code: &CodeObject, pc: usize, prev: usize, resumed: bool) -> bool {
    let line = |pc: usize| code.linetable.get(pc).copied().unwrap_or(0);
    let ins = code.instructions.plain();
    let prev = if prev < ins.len() {
        prev
    } else if pc > 0 && falls(ins[pc - 1].op) {
        pc - 1
    } else {
        return true;
    };
    line(prev) != line(pc) || (ins[prev].op == OpCode::Resume && resumed)
}

/// Whether a tool other than `cProfile`'s profiler gets the call events of
/// armed places.
#[inline]
pub(crate) fn tells_calls() -> bool {
    trace::located()
        && !trace::profiler_alone()
        && trace::monitoring_union_mask_cached() & CALL != 0
}

/// Whether a tool wants the events of the call at `pc` of `code`, and hasn't
/// turned them off there.
#[cold]
#[inline(never)]
fn calls_wanted(code: &Rc<CodeObject>, pc: u32) -> bool {
    let id = Rc::as_ptr(code) as u64;
    trace::read_monitoring(|m| {
        let wants = m.effective_events(id);
        (0..6)
            .any(|tool| wants[tool] & CALL != 0 && !m.is_disabled(id, pc, tool, trace::EVENT_CALL))
    })
}

/// Whether `PY_UNWIND` fires at armed places' activations.
#[inline]
pub(crate) fn unwinds() -> bool {
    trace::located() && trace::monitoring_union_mask_cached() & ODD != 0
}

impl Interpreter {
    /// Whether the instruction that runs, a call or a load of what a call
    /// then calls, has call events to fire: any does in the general loop,
    /// an armed one otherwise. (`pc` is where it stands in `code`: tools may
    /// have turned its events off there.)
    #[inline]
    pub(crate) fn calls_watched(&mut self, code: &Rc<CodeObject>, pc: u32) -> bool {
        std::mem::take(&mut self.monitor_call)
            || (trace::any_observers_active()
                && trace::monitoring_union_mask_cached() & CALL != 0
                && calls_wanted(code, pc))
    }

    /// [`Self::calls_watched`], for a call of `callable`: a profiler alone
    /// counts those of C functions.
    #[inline]
    pub(crate) fn call_watched(
        &mut self,
        code: &Rc<CodeObject>,
        pc: u32,
        callable: &Object,
    ) -> bool {
        self.calls_watched(code, pc) && (!trace::profiler_alone() || lsprof::counts(callable))
    }

    /// `exc` leaves the activation of `code` at `pc` (or goes in there, for
    /// `PY_THROW`): the tool's error, if it raised one.
    #[cold]
    #[inline(never)]
    pub(crate) fn fire_odd(
        &mut self,
        event: usize,
        code: &Rc<CodeObject>,
        pc: u32,
        exc: &Object,
    ) -> Result<(), RuntimeError> {
        if trace::monitoring_union_mask_cached() & event_mask(event) == 0 {
            return Ok(());
        }
        let args = [
            Object::Code(code.clone()),
            Object::Int(i64::from(code.cpython_lasti(pc))),
            exc.clone(),
        ];
        self.monitoring_dispatch(event, event, code, pc, &args)
    }

    /// `cProfile`'s profiler, alone, gets the end of `frame`'s activation,
    /// or its pause, at the instruction at `frame.pc`, unless the code that
    /// left that instruction to its caller has told it.
    #[inline]
    pub(crate) fn profile_end(&mut self, frame: &Frame) {
        let here = (std::ptr::from_ref(frame) as usize, frame.pc);
        if std::mem::take(&mut self.told_end) != here {
            lsprof::leave(&frame.code);
        }
    }

    /// Fire the events of the armed instruction at `frame.pc`, and run it.
    #[cold]
    #[inline(never)]
    pub(crate) fn instrumented_step(
        &mut self,
        frame: &mut Frame,
    ) -> Result<StepOutcome, RuntimeError> {
        let pc = frame.pc as usize;
        let mut prev = std::mem::replace(&mut self.monitor_prev, usize::MAX);
        let (from_code, from) = std::mem::take(&mut self.monitor_from);
        let resumed = std::mem::take(&mut self.monitor_resumed);
        let code = frame.code.clone();
        let Some(&plain) = code.instructions.plain().get(pc) else {
            return Err(RuntimeError::Internal("pc out of bounds".to_owned()));
        };
        if trace::profiler_alone() {
            // (A call's own events are fired where it's made.)
            if !trace::in_hook() {
                match plain.op {
                    OpCode::Resume => lsprof::enter(&code),
                    OpCode::ReturnValue | OpCode::YieldValue => self.profile_end(frame),
                    _ => self.monitor_call = true,
                }
            }
            return self.step_instruction(frame, plain);
        }
        // (In a callback nothing fires.)
        if plain.op == OpCode::Resume && trace::in_hook() {
            return self.step_instruction(frame, plain);
        }
        if prev == usize::MAX
            && from_code == Rc::as_ptr(&code) as usize
            && (pc == from + 1 || jumps_to(code.instructions.plain(), from) == Some(pc))
        {
            prev = from;
        }
        let place = crate::code_vm_ext(&code)
            .map(|ext| place_at(&code, ext, pc))
            .unwrap_or_default();
        // (In a callback nothing fires.)
        let events = if trace::in_hook() {
            0
        } else {
            trace::read_monitoring(|t| Asks::new(t, &code).waits(place))
        };
        for event in [
            trace::EVENT_PY_START,
            trace::EVENT_PY_RESUME,
            trace::EVENT_LINE,
            trace::EVENT_PY_RETURN,
            trace::EVENT_PY_YIELD,
        ] {
            if events & event_mask(event) == 0 {
                continue;
            }
            if event == trace::EVENT_LINE
                && place.mixed
                && !line_fires(&code, pc, prev, resumed == Rc::as_ptr(&code) as usize)
            {
                continue;
            }
            let at = Object::Code(code.clone());
            let second = Object::Int(if event == trace::EVENT_LINE {
                i64::from(code.linetable.get(pc).copied().unwrap_or(0))
            } else {
                i64::from(code.cpython_lasti(pc as u32))
            });
            let fired = if matches!(event, trace::EVENT_PY_RETURN | trace::EVENT_PY_YIELD) {
                let value = frame.stack.last().cloned().unwrap_or(Object::None);
                self.monitoring_dispatch(event, event, &code, pc as u32, &[at, second, value])
            } else {
                self.monitoring_dispatch(event, event, &code, pc as u32, &[at, second])
            };
            if let Err(e) = fired {
                // (Where the instruction would have raised.)
                frame.pc = pc as u32 + 1;
                return Err(e);
            }
            if self.monitor_jumped(frame) {
                return Ok(StepOutcome::Continue);
            }
        }
        // A branch not taken, at the `NOT_TAKEN` after it.
        if events & LEFT != 0 && place.from as usize != pc {
            self.fire_branch(&code, trace::EVENT_BRANCH_LEFT, place.from, pc + 1, frame)?;
            if self.monitor_jumped(frame) {
                return Ok(StepOutcome::Continue);
            }
        }
        if place.relays {
            self.monitor_from = (Rc::as_ptr(&code) as usize, pc);
        }
        // A loop's end, told at its `END_FOR`.
        if plain.op == OpCode::EndFor {
            let to = past_end_for(code.instructions.plain(), pc);
            if events & RIGHT != 0 {
                self.fire_branch(&code, trace::EVENT_BRANCH_RIGHT, place.from, to, frame)?;
                if self.monitor_jumped(frame) {
                    return Ok(StepOutcome::Continue);
                }
            }
            frame.pc = to as u32;
            return Ok(StepOutcome::Continue);
        }
        if events & (START | RESUME) != 0 {
            self.monitor_resumed = Rc::as_ptr(&code) as usize;
        }
        self.monitor_call = events & CALL != 0 || (place.loads && !trace::in_hook());
        let out = self.step_instruction(frame, plain);
        self.monitor_call = false;
        if events & (LEFT | RIGHT) != 0 && matches!(out, Ok(StepOutcome::Continue)) {
            let mut to = frame.pc as usize;
            let taken = to != pc + 1 || plain.op == OpCode::EndAsyncFor;
            let event = if taken {
                trace::EVENT_BRANCH_RIGHT
            } else {
                trace::EVENT_BRANCH_LEFT
            };
            if events & event_mask(event) != 0 && (taken || place.from as usize == pc) {
                // An exhausted loop goes on past its `END_FOR` and
                // `POP_ITER`.
                let op = |pc: usize| code.instructions.plain().get(pc).map(|i| i.op);
                if plain.op == OpCode::ForIter && op(to) == Some(OpCode::EndFor) {
                    to += 1;
                    if matches!(op(to), Some(OpCode::PopIter | OpCode::PopTop)) {
                        to += 1;
                    }
                }
                self.fire_branch(&code, event, place.from, to, frame)?;
                self.monitor_jumped(frame);
            }
        }
        out
    }

    fn fire_branch(
        &mut self,
        code: &Rc<CodeObject>,
        event: usize,
        from: u32,
        to: usize,
        frame: &mut Frame,
    ) -> Result<(), RuntimeError> {
        let args = [
            Object::Code(code.clone()),
            Object::Int(i64::from(code.cpython_lasti(from))),
            Object::Int(i64::from(code.cpython_start(to as u32))),
        ];
        let r = self.monitoring_dispatch(event, event, code, from, &args);
        if r.is_err() {
            frame.pc = from + 1;
        }
        r
    }

    /// Whether a callback set the running frame's `f_lineno`: `frame` goes
    /// on from there.
    fn monitor_jumped(&mut self, frame: &mut Frame) -> bool {
        let made = self.frame_stack.borrow().last().and_then(|shell| {
            shell
                .has_materialized
                .load(Ordering::Relaxed)
                .then(|| shell.materialized.borrow().clone())
                .flatten()
        });
        let Some(top) = made else {
            return false;
        };
        if top.pending_jump.get().is_none() || !Rc::ptr_eq(&top.code, &frame.code) {
            return false;
        }
        self.apply_pending_jump(frame, &top);
        true
    }
}
