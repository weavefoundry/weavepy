//! Generator expressions consumed where they're written, run in line.
//!
//! `any(x > k for x in xs)` or `set(f + 1 for f in fs)` makes a function, a
//! generator with a frame, and a consumer's drain, and drops them all: some
//! 2,300 instructions a call, however few the items. Where the consumer is
//! known (the loops the compiler writes for `all()`, `any()`, `list()` and
//! `tuple()`, or a builtin called with the expression alone), compiled code
//! runs the expression's body itself: its frame lies on the operand stack,
//! as an inlined callee's does, and its `YIELD_VALUE` hands the value to the
//! consumer in place (see [`Sink`]).
//!
//! The body starts at the expression's `CALL 0`, with its iterator there;
//! the instructions that make its function ran long before, around the
//! expression's first iterable. They push the expression's code object
//! instead ([`Region`]), which the `CALL 0` takes for what it is. (A call of
//! a code object with a self slot can come from nowhere else: an
//! interpreter that finds one makes the generator then, see
//! `Interpreter::settle_deferred_genexp`.)
//!
//! A body that can't go on leaves by making its generator, suspended at the
//! instruction it stopped at, with what it raised ([`leave`]): the consumer
//! goes on with that, in the core loop, from where the body's last yield
//! left it. A consumer that isn't a loop takes what the body gathered first,
//! through an iterator over both.

use super::{
    block_starts, call_argc, call_start, callee_never_ran, kw_names, BodyScan, Cell,
    CodeConstObjects, CodeObject, FnLayout, InlineSite, IntCC, Interpreter, Item, Lower, Object,
    OpCode, Place, Plan, PyIterator, Rc, Room, State, Value, FLAGS, INTERP, IS_ENTRIES, IS_KEY,
    IS_ROOT_LAST, MARKED, MAX_BODY_WIDE, NO_LAST, RAISED, S_LAST, S_SW,
};
use crate::object::LeafProbe;
use weavepy_codegen::types;

/// How many values a body gathers for a consumer that would have taken them
/// one by one before the rest go to it through the generator.
const GATHER_LIMIT: usize = 1 << 16;

/// What an expression's yields go to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sink {
    /// The list below the expression, as the loop written for `list()` or
    /// `tuple()` appends them.
    Append,
    /// The truth test of the loop written for `any()` or `all()`: a value
    /// of the truth `decides` ends it, on at `at`, its iterator gone.
    Truth { decides: bool, at: usize },
    /// A list, which the consumer then takes in the expression's place.
    Gather(Take),
    /// `next()`, which the first value ends.
    First,
}

/// Which values a consumer's gathering takes: those it would have taken one
/// by one without running code or raising, so nothing can tell it took them
/// all at once.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
enum Take {
    /// Any: the consumer gathers its items first itself.
    Any,
    /// What hashes and compares natively (`set`, `frozenset`).
    Hashed,
    /// Pairs of such a key and any value (`dict`).
    Pair,
    /// Numbers (`sum`).
    Number,
    /// Numbers, or natively comparable values of one type (`min`, `max`).
    Ordered,
}

/// The builtin that takes an expression's values, and its call.
struct Consumer {
    sink: Sink,
    callee: Object,
    /// Whether its self slot must hold a `str` (`sep.join`).
    on_str: bool,
    /// Whether it calls its `key` between the values, which a body that
    /// calls anything itself must wait for.
    keyed: bool,
    at: usize,
}

/// Whether `op`, after the expression in its consumer's call, loads what
/// runs no code, so that the body may run before it (and again, after a
/// call in the body needed its frame: see `crate::ahead_deliver`): a
/// constant, a local, a `lambda`, or a slot left empty.
pub(crate) fn loads_late(op: OpCode) -> bool {
    matches!(
        op,
        OpCode::LoadConst
            | OpCode::LoadSmallInt
            | OpCode::LoadFast
            | OpCode::LoadFastBorrow
            | OpCode::MakeFunction
            | OpCode::PushNull
    )
}

/// The instructions that make a generator expression's function, replaced
/// by its code object: from `first` to `last`, the constant `code`, with the
/// stack `depth` deep below it.
#[derive(Clone, Copy)]
pub(super) struct Region {
    first: usize,
    last: usize,
    code: u32,
    pub(super) depth: usize,
}

/// What a generator expression's body in line needs beyond a callee's.
pub(super) struct Shape {
    /// Its code's constant in the running code.
    code: u32,
    /// The running frame's cell for each of its free variables.
    cells: Box<[u32]>,
    /// Its first instruction past the generator's start, and its yield.
    entry: usize,
    yields: usize,
    sink: Sink,
    /// Where a consumer written as a loop goes on, its iterator gone.
    done: usize,
    /// The instruction that takes the generator: the loop's `FOR_ITER`, or
    /// the consumer's call.
    taker: usize,
    /// The consumer called with the expression, and whether its self slot
    /// must hold a `str` (`sep.join`).
    consumer: Option<(Object, bool)>,
    /// The running frame's locals that the consumer's call loads after the
    /// expression.
    loads: Box<[u32]>,
}

/// What an expression's exits need of its [`Shape`].
pub(super) struct Site {
    cells: Box<[u32]>,
    entry: usize,
    yields: usize,
    sink: Sink,
    taker: usize,
}

impl Site {
    /// The instruction that takes the generator.
    pub(super) fn taker(&self) -> usize {
        self.taker
    }

    /// What its generator's activation does for that instruction, one of
    /// `code`, when it finishes (see [`crate::InlineAct::exhaust_arg`]).
    pub(super) fn exhausts(&self, code: &CodeObject) -> u32 {
        match self.sink {
            Sink::Gather(_) | Sink::First => crate::GEN_AHEAD,
            _ => code.instructions[self.taker].arg,
        }
    }
}

impl Plan {
    /// Whether this is a generator expression's body.
    pub(in super::super) fn is_genexp(&self) -> bool {
        self.genexp.is_some()
    }
}

/// The plan of the generator expression whose `MAKE_FUNCTION` is at `make`
/// in `code`: its `CALL 0`, the region that makes its function, and its
/// body. An empty reason for any other function.
pub(super) fn plan(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    make: usize,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<(usize, Region, Plan), &'static str> {
    let ins = &code.instructions;
    let op = |pc: usize| ins.get(pc).map(|i| i.op);
    let arg = |pc: usize| ins.get(pc).map_or(0, |i| i.arg);
    let konst = arg(make.wrapping_sub(1));
    let (Some(OpCode::LoadConst), Some(Object::Code(body))) =
        (op(make.wrapping_sub(1)), ext.objects.get(konst as usize))
    else {
        return Err("");
    };
    let c: &CodeObject = body;
    if !c.is_generator
        || c.is_coroutine
        || c.is_async_generator
        || c.arg_count != 1
        || c.varnames.first().is_none_or(|n| &**n != ".0")
    {
        return Err("");
    }
    // (Its generator may have to run on under its consumer, see `running`.)
    if !Interpreter::lean_gen_code_ok(c) {
        return Err("its generator");
    }
    if !c.cellvars.is_empty() || c.wire.as_ref().is_some_and(|w| w.exec_error.is_some()) {
        return Err("cells");
    }
    let bext = crate::code_vm_ext(c).ok_or("no extension")?;
    // The closure's cells, by name: what an interpreter that makes the
    // generator later finds them by.
    let nfree = c.freevars.len();
    let (first, last) = if nfree == 0 {
        (make - 1, make)
    } else {
        let first = make.checked_sub(2 + nfree).ok_or("closure")?;
        if op(make - 2) != Some(OpCode::BuildTuple)
            || arg(make - 2) as usize != nfree
            || op(make + 1) != Some(OpCode::SetFunctionAttribute)
            || arg(make + 1) != 0x08
        {
            return Err("closure");
        }
        (first, make + 1)
    };
    if op(last + 1) == Some(OpCode::SetFunctionAttribute) {
        return Err("attributes");
    }
    let mut cells = Vec::with_capacity(nfree);
    for (k, name) in c.freevars.iter().enumerate() {
        let i = arg(first + k);
        let found = (code.cellvars.iter().chain(&code.freevars)).position(|n| n == name);
        if !matches!(
            op(first + k),
            Some(OpCode::LoadClosure | OpCode::LoadClosureBorrow)
        ) || found != Some(i as usize)
        {
            return Err("closure");
        }
        cells.push(i);
    }
    let depth = usize::try_from(depths[first]).map_err(|_| "unreached")?;
    let call = (last + 1..ins.len().min(last + 64))
        .find(|&k| ins[k].op == OpCode::Call && ins[k].arg == 0 && depths[k] == depth as i64 + 2)
        .ok_or("no call")?;
    // What takes the values.
    let next = call + 1;
    let mut done = next;
    let mut taker = next;
    let mut consumer = None;
    let mut keyed = false;
    let sink = if op(next) == Some(OpCode::ForIter) {
        done = crate::frame_jit::for_iter_exit(code, next);
        loop_sink(code, next).ok_or("another loop")?
    } else if op(next) == Some(OpCode::ListExtend) && arg(next) == 1 {
        // (A call's or a display's `*(...)`: no one sees its list yet.)
        Sink::Gather(Take::Any)
    } else if op(next) == Some(OpCode::PushNull) && op(next + 1) == Some(OpCode::CallEx) {
        // (`f(*(...))`, which takes the values at once.)
        taker = next + 1;
        Sink::Gather(Take::Any)
    } else {
        let c = consumer_at(code, ext, depths, next, first, depth)?;
        taker = c.at;
        keyed = c.keyed;
        consumer = Some((c.callee, c.on_str));
        c.sink
    };
    let loads: Box<[u32]> = ins[next..taker]
        .iter()
        .filter(|i| matches!(i.op, OpCode::LoadFast | OpCode::LoadFastBorrow))
        .map(|i| i.arg)
        .collect();
    // (`next()`'s whole call goes with the body, in one block, its default
    // a constant.)
    if sink == Sink::First
        && (!loads.is_empty() || block_starts(code, depths)[next..=taker].contains(&true))
    {
        return Err("another consumer");
    }
    // The body.
    let n = c.instructions.len();
    // (It's a loop itself, wherever it stands.)
    if n > MAX_BODY_WIDE {
        room.short = true;
        return Err("too long");
    }
    if n > room.left {
        room.short = true;
        return Err("over budget");
    }
    if !bext.frame_jit.has_run() && !crate::callee_warm(c, bext) {
        return Err("not warm");
    }
    let bdepths = weavepy_compiler::cpython_code::compute_startdepths(c);
    if bdepths.len() != n {
        return Err("depths");
    }
    if super::stats::enabled() {
        let ops: Vec<String> = (c.instructions.iter().enumerate())
            .map(|(k, i)| format!("{k} {:?} {}", i.op, i.arg))
            .collect();
        eprintln!("frame jit inline: {}: {}", c.qualname, ops.join(", "));
    }
    let entry = c
        .instructions
        .iter()
        .position(|i| i.op == OpCode::ReturnGenerator)
        .ok_or("no start")?
        + 2;
    let mut starts = block_starts(c, &bdepths);
    let never_ran = callee_never_ran(c, bext, &starts);
    let mut yields = None;
    let mut scan = BodyScan::new(c, bext, &bdepths);
    path.push(std::ptr::from_ref(c) as usize);
    room.left -= n;
    let mut pc = entry;
    let mut result = Ok(());
    while pc < n {
        if starts[pc] && never_ran[pc] {
            pc += 1;
            while pc < n && !starts[pc] {
                pc += 1;
            }
            continue;
        }
        let i = c.instructions[pc];
        let refused = match i.op {
            OpCode::YieldValue => {
                let after = |k: usize| c.instructions.get(pc + k).map(|i| i.op);
                let plain = yields.is_none()
                    && after(1) == Some(OpCode::Resume)
                    && after(2) == Some(OpCode::PopTop)
                    && pc + 3 < n;
                yields = Some(pc);
                (!plain).then_some("yields")
            }
            OpCode::LoadSuperAttr | OpCode::LoadSpecial => Some("calls"),
            OpCode::Call | OpCode::CallKw if keyed => Some("calls before a key"),
            op => scan.leaves(pc, false, path, room).then(|| match op {
                OpCode::Call | OpCode::CallKw => "calls",
                op => op.name(),
            }),
        };
        if let Some(why) = refused {
            result = Err(why);
            break;
        }
        pc += 1;
    }
    path.pop();
    let BodyScan {
        inner,
        need: inner_need,
        ..
    } = scan;
    if keyed && !inner.is_empty() {
        result = Err("calls before a key");
    }
    if let Err(why) = result {
        room.left += n;
        return Err(why);
    }
    let yields = yields.ok_or("no yield")?;
    // The body enters past the generator's start, goes on from its yield
    // without stopping, and leaves for whatever it never ran.
    for (pc, s) in starts.iter_mut().enumerate() {
        *s = pc == entry
            || (*s && pc > entry && !never_ran[pc] && !(yields + 1..=yields + 2).contains(&pc));
    }
    let top = bdepths.iter().copied().max().unwrap_or(0).max(0) as usize;
    let nlocals = c.varnames.len();
    Ok((
        call,
        Region {
            first,
            last,
            code: konst,
            depth,
        },
        Plan {
            code: body.clone(),
            depths: bdepths,
            starts,
            never_ran,
            has_self: false,
            missing: 0,
            kwonly: 0,
            kw_map: None,
            nlocals,
            stored: vec![true; nlocals],
            inner,
            need: (nlocals + top + 4).max(inner_need),
            layout: FnLayout {
                code: 0,
                closure: 0,
                globals: 0,
                rebound: 0,
            },
            func: None,
            dunder: None,
            getter: None,
            descr: None,
            store: false,
            classes: 1,
            bound_to_receiver: false,
            ctor: false,
            genexp: Some(Box::new(Shape {
                code: konst,
                cells: cells.into(),
                entry,
                yields,
                sink,
                done,
                taker,
                consumer,
                loads,
            })),
            parts: None,
            tests: false,
        },
    ))
}

/// Where a loop written for `any()` or `all()` of a generator expression at
/// the `FOR_ITER` at `pc` goes on once a value decides it: a block of its
/// own, for the body in line to go on at.
pub(in super::super) fn decided_at(code: &CodeObject, pc: usize) -> Option<usize> {
    match loop_sink(code, pc) {
        Some(Sink::Truth { at, .. }) => Some(at),
        _ => None,
    }
}

/// The sink of the loop at the `FOR_ITER` at `pc`, one the compiler writes
/// for `list()`, `tuple()`, `any()` or `all()` of a generator expression.
fn loop_sink(code: &CodeObject, pc: usize) -> Option<Sink> {
    let ins = &code.instructions;
    let op = |k: usize| ins.get(k).map(|i| i.op);
    let arg = |k: usize| ins.get(k).map_or(0, |i| i.arg as usize);
    let back =
        |k: usize| op(k) == Some(OpCode::JumpBackward) && (k + 1).checked_sub(arg(k)) == Some(pc);
    if op(pc + 1) == Some(OpCode::ListAppend) && arg(pc + 1) == 2 && back(pc + 2) {
        return Some(Sink::Append);
    }
    let decides = match op(pc + 2) {
        Some(OpCode::PopJumpIfTrue) => true,
        Some(OpCode::PopJumpIfFalse) => false,
        _ => return None,
    };
    let on = pc + 3 + usize::from(op(pc + 3) == Some(OpCode::NotTaken));
    let hit = pc + 3 + arg(pc + 2);
    (op(pc + 1) == Some(OpCode::ToBool)
        && back(on)
        && op(hit) == Some(OpCode::PopIter)
        && hit + 1 < ins.len())
    .then_some(Sink::Truth {
        decides,
        at: hit + 1,
    })
}

/// The builtin called with the generator expression at stack slot `slot`
/// (its function made from `first` on) and what's loaded from `pc` on (see
/// [`loads_late`]).
fn consumer_at(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    pc: usize,
    first: usize,
    slot: usize,
) -> Result<Consumer, &'static str> {
    let ins = &code.instructions;
    let at = (pc..ins.len())
        .find(|&k| !loads_late(ins[k].op))
        .ok_or("no consumer")?;
    let i = ins[at];
    if !matches!(i.op, OpCode::Call | OpCode::CallKw) || i.arg == 0 {
        return Err("another consumer");
    }
    if i.op == OpCode::CallKw && kw_names(code, ext, at).is_none() {
        return Err("another consumer");
    }
    if call_start(code, ext, at, depths[at]) + 2 != slot as i64 {
        return Err("another consumer");
    }
    let argc = call_argc(code, ext, at);
    // The callable, by the name it was loaded by: the guards of the body
    // see to it that the name still holds the builtin.
    let name = |i: usize| code.names.get(ins[i].arg as usize).map(|n| &**n);
    let loaded = first.checked_sub(1).ok_or("no consumer")?;
    if ins[loaded].op == OpCode::LoadMethodAttr && name(loaded) == Some("join") && argc == 1 {
        let empty = Object::Str(crate::shared_value::SharedStr::from(""));
        let join = crate::builtins::lookup_method(&empty, "join").ok_or("no join")?;
        return Ok(Consumer {
            sink: Sink::Gather(Take::Any),
            callee: join,
            on_str: true,
            keyed: false,
            at,
        });
    }
    let by = |sink: Sink, callee: Object| {
        Ok(Consumer {
            sink,
            callee,
            on_str: false,
            keyed: false,
            at,
        })
    };
    // (One that `builtins` doesn't have, as the site has found it.)
    if argc == 1 && i.op == OpCode::Call {
        if let Some(t) = crate::call_site_type(ext, at) {
            if t.flags.is_builtin && t.name == "deque" {
                return by(Sink::Gather(Take::Any), Object::Type(t));
            }
        }
        if let Some((f, Some(crate::LeafKind::Fast(half)), _)) = crate::call_site_builtin(ext, at) {
            if crate::stdlib::math::is_fold(half) {
                return by(Sink::Gather(Take::Number), Object::Builtin(f));
            }
        }
    }
    let global = loaded
        .checked_sub(1)
        .filter(|&g| ins[loaded].op == OpCode::PushNull && ins[g].op == OpCode::LoadGlobal);
    let name = global.and_then(name).ok_or("another callee")?;
    let named = match i.op {
        OpCode::CallKw => kw_names(code, ext, at).map_or(0, <[Object]>::len),
        _ => 0,
    };
    // (`sum`'s second argument, where it's known.)
    let start = match ins[pc].op {
        OpCode::LoadSmallInt => Some(&Object::Int(0)),
        OpCode::LoadConst => ext.objects.get(ins[pc].arg as usize),
        _ => None,
    };
    let take = match (name, argc) {
        ("set" | "frozenset", 1) => Take::Hashed,
        ("dict", 1) => Take::Pair,
        ("list" | "tuple", 1) => Take::Any,
        // (Nothing but the expression by position: `max(g, 0)` compares the
        // generator itself, and `sorted(g, None)` raises before it runs.)
        ("sorted" | "min" | "max", _) if argc - named == 1 => {
            let names = kw_names(code, ext, at).unwrap_or_default();
            if name == "sorted" {
                Take::Any
            } else if names
                .iter()
                .any(|n| matches!(n, Object::Str(n) if &**n == "key"))
            {
                let callee = builtin_named(name).ok_or("no such builtin")?;
                return by(Sink::Gather(Take::Any), callee).map(|c| Consumer { keyed: true, ..c });
            } else {
                Take::Ordered
            }
        }
        // (A text start raises before the generator runs.)
        ("sum", 1) => Take::Number,
        ("sum", 2) if matches!(start, Some(Object::Int(_) | Object::Float(_))) => Take::Number,
        ("next", 1 | 2) if named == 0 => {
            return by(Sink::First, builtin_named(name).ok_or("no such builtin")?);
        }
        _ => return Err("another builtin"),
    };
    by(
        Sink::Gather(take),
        builtin_named(name).ok_or("no such builtin")?,
    )
}

/// The function or class `builtins` holds under `name`, if it's one of
/// its own.
fn builtin_named(name: &str) -> Option<Object> {
    let interp = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: this thread's interpreter, whose builtins nothing changes
    // during the read.
    let v = unsafe {
        (*interp)
            .builtins
            .peek()?
            .get_full(&crate::object::StrKey(name))?
            .2
            .clone()
    };
    match &v {
        Object::Builtin(f) if f.name == name => Some(v),
        Object::Type(t) if t.flags.is_builtin && t.name == name => Some(v),
        _ => None,
    }
}

/// An `Object`'s payload word.
fn word_of(v: &Object) -> i64 {
    // SAFETY: an `Object` is 16 bytes, its second word the payload.
    let words = unsafe { std::ptr::from_ref(v).cast::<[i64; 2]>().read() };
    words[1]
}

impl<'a> Lower<'a> {
    /// The region starting at `pc` that makes the function of a generator
    /// expression lowered in line: its code's constant, and its last
    /// instruction.
    pub(in super::super) fn genexp_region(&self, pc: usize) -> Option<(u32, usize)> {
        // (The regions are the root's: a body in line numbers its own
        // instructions.)
        if self.inlining() {
            return None;
        }
        let r = self.plans.regions.iter().find(|r| r.first == pc)?;
        Some((r.code, r.last))
    }

    /// The running frame's cell for the free variable `i` of the generator
    /// expression being lowered, if one is.
    pub(super) fn genexp_cell(&self, i: u32) -> Option<u32> {
        let g = self.inl.last()?.plan.genexp.as_ref()?;
        Some(g.cells[i as usize])
    }

    /// The `CALL 0` at `pc` of a generator expression, its body in line:
    /// its consumer's loop done with it, or the list a builtin takes in its
    /// place. What the guards don't take makes the generator.
    pub(in super::super) fn inline_genexp(&mut self, pc: usize, plan: &'a Plan) -> bool {
        let before = self.b.func.dfg.num_insts();
        let g: &'a Shape = plan.genexp.as_ref().expect("checked by the caller");
        let ptr = self.ptr;
        self.flush();
        let start = self.depth - 2;
        let first = start + 1;
        let base = first + plan.nlocals;
        let call_last = self.last_pc;
        let expr = &self.ext.objects[g.code as usize];
        let (tag, word) = (expr.tag(), word_of(expr));
        let site = Box::new(InlineSite {
            key: Cell::new(word as u64),
            entries: Cell::new(0),
            exits: Cell::new(0),
            parent: std::ptr::null(),
            root_last: Cell::new(call_last.map_or(NO_LAST, |l| l as u32)),
            code: plan.code.clone(),
            call_pc: pc,
            start,
            first,
            base,
            nlocals: plan.nlocals,
            borrowed: Vec::new(),
            method: None,
            descr: None,
            reflected: false,
            store: false,
            cmp: None,
            contains: None,
            genexp: Some(Box::new(Site {
                cells: g.cells.clone(),
                entry: g.entry,
                yields: g.yields,
                sink: g.sink,
                taker: g.taker,
            })),
            ctor: None,
        });
        let site_at = std::ptr::from_ref::<InlineSite>(&site) as i64;
        self.inline_sites.push(site);

        // The guards: the code still there, the consumer the one it was.
        let slow = self.b.create_block();
        self.b.set_cold_block(slow);
        let sv = self.b.ins().iconst(ptr, site_at);
        let at = self.slot_addr(start);
        let t = self.tag_at(at);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, t, i64::from(tag));
        self.branch_out(other, slow);
        let w = self.b.ins().load(types::I64, FLAGS, at, 8);
        let key = self.b.ins().load(types::I64, FLAGS, sv, IS_KEY);
        let mut bad = self.b.ins().icmp(IntCC::NotEqual, w, key);
        if let Some((callee, on_str)) = &g.consumer {
            let at = self.slot_addr(start - 2);
            let t = self.tag_at(at);
            let other = self
                .b
                .ins()
                .icmp_imm(IntCC::NotEqual, t, i64::from(callee.tag()));
            bad = self.b.ins().bor(bad, other);
            let w = self.b.ins().load(types::I64, FLAGS, at, 8);
            // (The code holds the callee for the comparison.)
            let want = self.b.ins().iconst(types::I64, word_of(callee));
            let other = self.b.ins().icmp(IntCC::NotEqual, w, want);
            bad = self.b.ins().bor(bad, other);
            let own = self.slot_addr(start - 1);
            let t = self.tag_at(own);
            let want = if *on_str {
                self.tags.str
            } else {
                self.tags.unbound
            };
            let other = self.b.ins().icmp_imm(IntCC::NotEqual, t, i64::from(want));
            bad = self.b.ins().bor(bad, other);
            if let Object::Builtin(f) = callee {
                self.held.push(f.clone());
            }
        }
        // (A name not bound raises before the body runs.)
        for &i in &g.loads {
            let at = self.local_addr(i);
            let t = self.tag_at(at);
            let unbound = (self.b.ins()).icmp_imm(IntCC::Equal, t, i64::from(self.tags.unbound));
            bad = self.b.ins().bor(bad, unbound);
        }
        // (A generator's fast step runs none in line: see `step_guard`.)
        if self.is_gen() {
            let sw = self.b.ins().load(ptr, FLAGS, self.st, S_SW);
            let none = self.b.ins().icmp_imm(IntCC::Equal, sw, 0);
            bad = self.b.ins().bor(bad, none);
        }
        self.branch_out(bad, slow);
        self.runs_in_line(slow);
        let e = self.b.ins().load(types::I64, FLAGS, sv, IS_ENTRIES);
        let e = self.b.ins().iadd_imm(e, 1);
        self.b.ins().store(FLAGS, e, sv, IS_ENTRIES);
        // (At a block's start only the state knows the last instruction.)
        if call_last.is_none() {
            let l = self.b.ins().load(types::I64, FLAGS, self.st, S_LAST);
            let l = self.b.ins().ireduce(types::I32, l);
            self.b.ins().store(FLAGS, l, sv, IS_ROOT_LAST);
        }
        if matches!(g.sink, Sink::Gather(_)) {
            let at = self.slot_addr(start);
            let it = self.slot_addr(first);
            self.call(h_gather_new as *const () as usize, &[at, it], false);
        }
        for i in 1..plan.nlocals {
            let at = self.slot_addr(first + i);
            self.write_tag(at, self.tags.unbound);
        }
        let places = (0..plan.nlocals).map(|i| Place::Stack(first + i)).collect();
        let super::BodyEnds { ret, decided, .. } = self.run_body(
            plan,
            g.entry,
            site_at,
            start,
            base,
            None,
            places,
            vec![None; plan.nlocals],
        );

        if g.sink == Sink::First {
            self.genexp_first(pc, g, [first, base, start], [ret, slow], decided, call_last);
            self.inline_ir += self.b.func.dfg.num_insts() - before;
            return true;
        }
        // The body returned, its operand stack empty.
        self.b.switch_to_block(ret);
        let gathers = matches!(g.sink, Sink::Gather(_));
        self.genexp_release(first, base, start, gathers);
        let join = self.b.create_block();
        self.vs.clear();
        if gathers {
            self.depth = start + 1;
            self.set_last(pc);
            self.check_released(pc + 1);
            self.b.ins().jump(join, &[]);
        } else {
            self.depth = start;
            self.set_last(pc + 1);
            self.check_released(g.done);
            self.goto(g.done);
        }
        // Or a yield decided the consumer's answer.
        if let (Some((hit, depth)), Sink::Truth { at, .. }) = (decided, g.sink) {
            self.b.switch_to_block(hit);
            for s in (base..depth).rev() {
                let at = self.slot_addr(s);
                self.release_slot(at);
            }
            self.genexp_release(first, base, start, false);
            self.vs.clear();
            self.depth = start;
            self.set_last(at - 1);
            self.check_released(at);
            self.goto(at);
        }

        // The generator, made after all.
        self.b.switch_to_block(slow);
        self.vs.clear();
        self.depth = start + 2;
        self.last_pc = call_last;
        self.call_site(pc, 0, None);
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(pc);
        self.inline_ir += self.b.func.dfg.num_insts() - before;
        true
    }

    /// What follows the body of an expression that `next()` takes, whose
    /// `CALL 0` is at `pc`, up to that call's result: after its first value
    /// (at `decided`), its return, and the guards that refused it (`ends`).
    fn genexp_first(
        &mut self,
        pc: usize,
        g: &'a Shape,
        [first, base, start]: [usize; 3],
        [ret, slow]: [super::Block; 2],
        decided: Option<(super::Block, usize)>,
        call_last: Option<usize>,
    ) {
        let join = self.b.create_block();
        let call = self.b.create_block();
        let loaded = self.code.instructions[pc + 1];
        let argc = self.code.instructions[g.taker].arg as usize;
        if let Some((hit, depth)) = decided {
            self.b.switch_to_block(hit);
            for s in (base..depth - 1).rev() {
                let at = self.slot_addr(s);
                self.release_slot(at);
            }
            self.genexp_release(first, base, start, false);
            let callee = self.slot_addr(start - 2);
            self.release_slot(callee);
            self.move_slots(&[(depth - 1, start - 2)], false);
            self.b.ins().jump(join, &[]);
        }
        // Without one: the default, or the iterator at its end, for the
        // call to raise over.
        self.b.switch_to_block(ret);
        self.genexp_release(first, base, start, argc == 1);
        if argc == 1 {
            let at = self.slot_addr(start);
            self.call(h_ended as *const () as usize, &[at], false);
            self.b.ins().jump(call, &[]);
        } else {
            let callee = self.slot_addr(start - 2);
            self.release_slot(callee);
            self.vs.clear();
            self.depth = start - 2;
            self.push_constant(loaded);
            self.flush();
            self.b.ins().jump(join, &[]);
        }
        // The generator, made after all.
        self.b.switch_to_block(slow);
        self.vs.clear();
        self.depth = start + 2;
        self.last_pc = call_last;
        self.call_site(pc, 0, None);
        self.b.ins().jump(call, &[]);
        self.b.switch_to_block(call);
        self.b.set_cold_block(call);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(pc);
        if argc == 2 {
            self.push_constant(loaded);
        }
        self.call_site(g.taker, argc, None);
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start - 1;
        self.set_last(g.taker);
        self.check_released(g.taker + 1);
        self.skip_to = Some(g.taker);
    }

    /// What `LOAD_CONST` or `LOAD_SMALL_INT` `i` loads, on the stack.
    fn push_constant(&mut self, i: weavepy_compiler::Instruction) {
        if i.op == OpCode::LoadConst {
            self.push(Item::Const(i.arg));
        } else {
            let v = self.b.ins().iconst(types::I64, i64::from(i.arg));
            self.push(Item::Int(v));
        }
    }

    /// Release a finished body's locals, from slot `first` up to `base`, as
    /// its generator's frame would, and its code at `start` unless a list
    /// took its place.
    fn genexp_release(&mut self, first: usize, base: usize, start: usize, gathers: bool) {
        for s in first..base {
            let at = self.slot_addr(s);
            self.release_slot(at);
        }
        if !gathers {
            let at = self.slot_addr(start);
            self.release_slot(at);
        }
    }

    /// `RETURN_VALUE` in a generator expression's body: its value is no
    /// one's.
    pub(super) fn genexp_return(&mut self, ret: super::Block) -> bool {
        let item = self.pop();
        if let Item::Mem(s) = item {
            let at = self.slot_addr(s);
            self.release_slot(at);
        }
        self.b.ins().jump(ret, &[]);
        false
    }

    /// `YIELD_VALUE` in a generator expression's body: the value to its
    /// consumer, and on past the `RESUME` and `POP_TOP` of the value sent
    /// back.
    pub(super) fn genexp_yield(&mut self, pc: usize) -> bool {
        self.inline_settle_fields();
        let f = self.inl.last().expect("in an inlined body");
        let start = f.start;
        let sink = match &f.plan.genexp {
            Some(g) if g.yields == pc => g.sink,
            _ => {
                self.exit(INTERP, pc);
                return false;
            }
        };
        match sink {
            Sink::Append => {
                let list = self.slot_addr(start - 1);
                self.append_to(
                    pc,
                    list,
                    crate::frame_jit::h_list_append_ref as *const () as usize,
                );
            }
            Sink::Gather(take) => {
                let list = self.slot_addr(start);
                self.genexp_check(pc, list, take);
                let helper = if take == Take::Any {
                    crate::frame_jit::h_list_append_ref as *const () as usize
                } else {
                    h_gather_ref as *const () as usize
                };
                self.append_to(pc, list, helper);
            }
            Sink::First => {
                // (The value owned, atop the stack.)
                self.flush();
                let hit = self.b.create_block();
                let depth = self.depth;
                self.inl.last_mut().expect("in an inlined body").decided = Some((hit, depth));
                self.b.ins().jump(hit, &[]);
                return false;
            }
            Sink::Truth { decides, .. } => {
                self.truth_of(pc);
                let item = self.pop();
                self.flush();
                let t = match (item, self.operand(item)) {
                    (Item::Bool(t), _) => t,
                    (_, Some(o)) => {
                        let out = self.exit_with(pc, &[item], INTERP);
                        self.truth(o, false, out)
                    }
                    _ => unreachable!("a truth test's result"),
                };
                let hit = self.b.create_block();
                let on = self.b.create_block();
                if decides {
                    self.b.ins().brif(t, hit, &[], on, &[]);
                } else {
                    self.b.ins().brif(t, on, &[], hit, &[]);
                }
                let depth = self.depth;
                self.inl.last_mut().expect("in an inlined body").decided = Some((hit, depth));
                self.b.switch_to_block(on);
            }
        }
        self.set_last(pc + 2);
        self.skip_to = Some(pc + 2);
        true
    }

    /// Leave at the yield at `pc`, the value atop the stack still there,
    /// unless its consumer can take it later (see [`Take`]).
    fn genexp_check(&mut self, pc: usize, list: Value, take: Take) {
        if take == Take::Any {
            return;
        }
        let item = self.pop();
        let (tag, addr) = match item {
            Item::Int(_) | Item::Float(_) | Item::Bool(_) if take != Take::Pair => {
                self.push(item);
                return;
            }
            Item::Dyn(tag, ..) => (tag, None),
            Item::Local(_) | Item::Const(_) | Item::Mem(_) => {
                let at = match item {
                    Item::Local(i) => self.local_addr(i),
                    Item::Const(k) => self.const_addr(k),
                    _ => self.slot_addr(self.depth),
                };
                (self.tag_at(at), Some(at))
            }
            // (A number where a pair goes: the consumer's to refuse.)
            _ => {
                let out = self.exit_with(pc, &[item], INTERP);
                let always = self.b.ins().iconst(types::I8, 1);
                self.branch_out(always, out);
                self.push(item);
                return;
            }
        };
        let out = self.exit_with(pc, &[item], INTERP);
        let ok = self.b.create_block();
        let other = self.b.create_block();
        if take != Take::Pair {
            let mut good = self
                .b
                .ins()
                .icmp_imm(IntCC::Equal, tag, i64::from(self.tags.int));
            for t in [self.tags.float, self.tags.boolean] {
                let is = self.b.ins().icmp_imm(IntCC::Equal, tag, i64::from(t));
                good = self.b.ins().bor(good, is);
            }
            if take == Take::Hashed {
                let is = self
                    .b
                    .ins()
                    .icmp_imm(IntCC::Equal, tag, i64::from(self.tags.str));
                good = self.b.ins().bor(good, is);
            }
            self.b.ins().brif(good, ok, &[], other, &[]);
        } else {
            self.b.ins().jump(other, &[]);
        }
        self.b.switch_to_block(other);
        match addr {
            Some(at) if take != Take::Number => {
                let k = self.b.ins().iconst(types::I32, i64::from(take as u32));
                let r = self
                    .call(h_gather_takes as *const () as usize, &[list, at, k], true)
                    .expect("returns");
                self.b.ins().brif(r, ok, &[], out, &[]);
            }
            _ => {
                self.b.ins().jump(out, &[]);
            }
        }
        self.b.switch_to_block(ok);
        self.push(item);
    }
}

/// Put the empty list a body gathers into in place of its code at `at`,
/// with room for what its iterator at `it` has left, as far as known.
unsafe extern "C" fn h_gather_new(at: *mut Object, it: *const Object) {
    // SAFETY: the code passes two initialized stack slots; a code object's
    // release runs no Python code.
    unsafe {
        let room = match &*it {
            Object::Iter(i) => match i.peek() {
                Some(PyIterator::List { items, index, .. }) => {
                    items.peek().map_or(0, |v| v.len().saturating_sub(*index))
                }
                Some(PyIterator::Tuple { items, index }) => items.len().saturating_sub(*index),
                _ => 0,
            },
            _ => 0,
        };
        let list = Object::new_list(Vec::with_capacity(room.clamp(4, 1024)));
        crate::drop_hot(std::mem::replace(&mut *at, list));
    }
}

/// Put an iterator at its end in place of a body's code at `at`.
unsafe extern "C" fn h_ended(at: *mut Object) {
    let none = Object::Iter(Rc::new(crate::sync::RefCell::new(PyIterator::Range {
        current: 0,
        stop: 0,
        step: 1,
    })));
    // SAFETY: the code passes an initialized stack slot; a code object's
    // release runs no Python code.
    unsafe { crate::drop_hot(std::mem::replace(&mut *at, none)) };
}

/// [`super::super::h_list_append_ref`] into a list that a consumer takes at
/// once: declined once it holds [`GATHER_LIMIT`] values.
unsafe extern "C" fn h_gather_ref(list: *const Object, value: *const Object, owned: u32) -> u32 {
    // SAFETY: as `h_list_append_ref`'s.
    unsafe {
        if matches!(&*list, Object::List(l) if l.peek().is_some_and(|v| v.len() >= GATHER_LIMIT)) {
            return 1;
        }
        crate::frame_jit::h_list_append_ref(list, value, owned)
    }
}

/// Whether the consumer of the values gathered in `list` can take the one
/// at `v` later, as `take` (a [`Take`]) says.
unsafe extern "C" fn h_gather_takes(list: *const Object, v: *const Object, take: u32) -> u32 {
    // SAFETY: the code passes its list and an initialized value.
    let (list, v) = unsafe { (&*list, &*v) };
    let ok = if take == Take::Pair as u32 {
        matches!(v, Object::Tuple(t) if t.len() == 2 && LeafProbe::new(&t[0]).is_some())
    } else if take == Take::Hashed as u32 {
        LeafProbe::new(v).is_some()
    } else {
        // (Values of one type compare; a mixture raises at the first pair.)
        let same = |a: &Object| match (a, v) {
            (Object::Str(_), Object::Str(_)) => true,
            (Object::Tuple(a), Object::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.tag() == y.tag())
            }
            _ => false,
        };
        let plain = match v {
            Object::Str(_) => true,
            Object::Tuple(t) => t
                .iter()
                .all(|x| matches!(x, Object::Int(_) | Object::Float(_) | Object::Str(_))),
            _ => false,
        };
        plain
            && match list {
                // SAFETY: a view no other borrow is open on, done with here.
                Object::List(l) => unsafe { l.peek() }.is_some_and(|l| l.first().is_none_or(same)),
                _ => false,
            }
    };
    u32::from(ok)
}

/// A generator expression's body stops at `pc` with `depth` operands and
/// the status `status`: its generator, suspended there, goes to its
/// consumer in the core loop, the state left as an exit past the `CALL 0`
/// leaves it.
///
/// # Safety
///
/// As [`super::leave_body`]'s, `g` the site's own.
pub(super) unsafe fn leave(
    st: &mut State,
    site: &InlineSite,
    g: &Site,
    mut depth: usize,
    pc: usize,
    status: u32,
) -> u32 {
    // SAFETY: the caller's contract: the body's locals and operands are
    // initialized, and moved out exactly once.
    unsafe {
        let base = st.stack;
        let at = base.add(site.start);
        // A truth test that ended with a finalizer due: its answer is on
        // the stack.
        if let (Sink::Truth { decides, at: to }, true) =
            (g.sink, status == MARKED && pc == g.yields + 1 && depth > 0)
        {
            depth -= 1;
            let answer = base.add(site.base + depth).read();
            if matches!(answer, Object::Bool(b) if b == decides) {
                crate::release_run(base.add(site.base), depth);
                crate::release_run(base.add(site.first), site.nlocals);
                crate::release_run(at, 1);
                st.len = site.start;
                st.pc = to;
                st.last = to - 1;
                return MARKED;
            }
            base.add(site.base + depth).write(Object::None);
            depth += 1;
        }
        let mut boxed = frame_of(&*st.interp, &*st.frame, base, site, g, depth, pc);
        boxed.sent_consumed = true;
        if status == RAISED {
            if let Some(e) = st.err.take() {
                boxed.set_step_err(e);
            }
        }
        let gen = Interpreter::suspended_generator(&site.code, boxed);
        hand_over(at, g, gen);
        st.len = site.start + 1;
        st.pc = site.call_pc + 1;
        st.last = site.call_pc;
        if status == MARKED {
            MARKED
        } else {
            INTERP
        }
    }
}

/// The frame of the generator of the expression whose body runs at `site`,
/// `running` its maker's: its locals and its `depth` operands moved from the
/// stack at `base`, the next instruction `pc`.
///
/// # Safety
///
/// As [`leave`]'s.
#[allow(clippy::unnecessary_box_returns)] // (Its storage is the pool's.)
unsafe fn frame_of(
    interp: &Interpreter,
    running: &crate::Frame,
    base: *mut Object,
    site: &InlineSite,
    g: &Site,
    depth: usize,
    pc: usize,
) -> Box<crate::Frame> {
    // SAFETY: the caller's contract.
    unsafe {
        let code = &site.code;
        let cells = if g.cells.is_empty() {
            crate::cells::Cells::none().clone()
        } else {
            crate::cells::Cells::from_exact_iter(g.cells.iter().map(|&c| {
                let cell = running.cells.get(c as usize);
                cell.expect("a cell of the running code").clone()
            }))
        };
        let crate::GenParts {
            locals,
            stack,
            boxed,
        } = interp.gen_parts(code, site.nlocals);
        // (Sole owner: see `gen_parts`.)
        let slots = &mut *locals.as_ptr();
        for i in 0..site.nlocals {
            slots.push(base.add(site.first + i).read());
        }
        let mut frame = Interpreter::gen_frame_in(
            &running.globals,
            &running.builtins,
            code.clone(),
            locals,
            stack,
            cells,
            g.entry - 2,
        );
        for i in 0..depth {
            frame.stack.push(base.add(site.base + i).read());
        }
        frame.pc = pc as u32;
        Box::write(boxed, frame)
    }
}

/// Put `gen`, the generator of the expression, where its body ran from, at
/// `at`, for what takes it: after what the body gathered, if it did.
///
/// # Safety
///
/// `at` is the body's initialized first slot, which holds its code, or the
/// list it gathers into.
unsafe fn hand_over(at: *mut Object, g: &Site, gen: Object) {
    // SAFETY: the caller's contract.
    unsafe {
        match g.sink {
            Sink::Gather(_) | Sink::First => {
                if g.sink == Sink::First {
                    let none = Object::new_list(Vec::new());
                    crate::drop_hot(std::mem::replace(&mut *at, none));
                }
                let taken = at.read();
                crate::gc_trace::track(&taken);
                let Object::List(items) = taken else {
                    unreachable!("the list the body gathers into");
                };
                let iter = |it| Object::Iter(Rc::new(crate::sync::RefCell::new(it)));
                let active = iter(PyIterator::List {
                    items,
                    index: 0,
                    owner: None,
                });
                let Object::Tuple(rest) = Object::new_tuple(vec![gen]) else {
                    unreachable!("a tuple");
                };
                let source = iter(PyIterator::Tuple {
                    items: rest,
                    index: 0,
                });
                at.write(Object::LazyIter(Rc::new(crate::object::PyLazyIter::new(
                    crate::object::LazyIterKind::Chain {
                        source: Some(source),
                        active: Some(active),
                    },
                ))));
            }
            _ => crate::drop_hot(std::mem::replace(&mut *at, gen)),
        }
    }
}

/// The generator of the expression whose body runs at `site`, `caller` its
/// maker's frame, for a call in the body that needs its frame: running, at
/// the instruction `pc` with `depth` operands, in place for the instruction
/// that takes it ([`Site::taker`]). Its frame is the activation's.
///
/// # Safety
///
/// As [`leave`]'s, `base` the stack's first slot.
pub(super) unsafe fn running(
    interp: &Interpreter,
    caller: &crate::Frame,
    base: *mut Object,
    site: &InlineSite,
    g: &Site,
    depth: usize,
    pc: usize,
) -> (Rc<crate::object::PyGenerator>, Box<crate::Frame>) {
    // SAFETY: the caller's contract; the generator is new, so nothing else
    // looks at its state.
    unsafe {
        let boxed = frame_of(interp, caller, base, site, g, depth, pc);
        let made = Interpreter::suspended_generator(&site.code, boxed);
        let Object::Generator(gen) = &made else {
            unreachable!("just made");
        };
        let gen = gen.clone();
        let crate::object::GeneratorState::Suspended(mut boxed) = std::mem::replace(
            &mut *gen.state_run().as_ptr(),
            crate::object::GeneratorState::Running,
        ) else {
            unreachable!("just made");
        };
        boxed.gen_first_resume = false;
        hand_over(base.add(site.start), g, made);
        (gen, boxed)
    }
}

/// Give `v`, which the generator of an expression yielded for a consumer
/// that its body gathered for (see [`running`]), to the consumer: after what
/// was gathered, in `l`.
pub(crate) fn gathered(l: &crate::object::PyLazyIter, v: Object) {
    // SAFETY: nothing here runs code; the list is the body's own.
    unsafe {
        if let Some(crate::object::LazyIterKind::Chain {
            active: Some(Object::Iter(it)),
            ..
        }) = l.state.peek()
        {
            if let Some(PyIterator::List { items, .. }) = it.peek() {
                if let Some(items) = items.peek_mut() {
                    items.push(v);
                }
            }
        }
    }
}
