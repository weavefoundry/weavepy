//! The quiet loop's burst for threads that run without the GIL.
//!
//! `Interpreter::leaf_core` and the compilers rely on the GIL: they count
//! references with plain updates, read containers without taking their
//! locks, and keep caches that one thread at a time fills. Under
//! `-X gil=0`, once there is a second thread, none of that holds, and every
//! instruction would go through the full handlers with the general loop's
//! protocol around each: about fifty nanoseconds for as little as a local's
//! load.
//!
//! [`Interpreter::free_burst`] runs the common instructions in one loop,
//! as the core loop does, by rules that hold with other threads running:
//!
//! - an activation's locals and operands are its thread's own, and read and
//!   written in place;
//! - a value's owners are counted with locked updates;
//! - what threads share is read under its lock (a list, a cell, an
//!   instance's dictionary), or from this thread's own copy, checked by the
//!   stamp that every change of a dictionary renews (a module's globals: see
//!   [`Memo`]).
//!
//! What an arm doesn't settle is left untouched to the full handler, which
//! takes the locks it needs. A call of a Python function runs inline, as in
//! the quiet loop: an activation's records are its thread's own too.

use crate::object::{DictData, DictKey, LeafProbe, Object, PyIterator, PLAIN_TAGS};
use crate::sync::Rc;
use crate::types::InstancePlan;
use crate::{
    CodeConstObjects, Frame, FrameEv, Interpreter, LeafStop, QuietEntry, QuietExit, QuietShell,
    StepOutcome, SwitchRoots,
};
use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use weavepy_compiler::{BinOpKind, CompareKind, OpCode, UnaryKind};

/// The next code's number (see `CodeConstObjects::uid`).
pub(crate) fn code_uid() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Relaxed)
}

/// What a name led to at a site this thread ran: the site (its code's
/// number and its place there), the namespace the name was looked up in and
/// its stamp then, and the value, which this holds, so that no other thread
/// can free it.
struct Known {
    code: u64,
    pc: usize,
    /// The dictionary's address, a class's version (which no other class
    /// ever has) with `stamp` zero, or a built-in type's tag.
    space: u64,
    stamp: u64,
    /// The builtins' stamp when a global came from there, else zero.
    builtins: u64,
    /// How often this answered (see [`Known::get`]).
    hits: u32,
    value: Object,
}

/// How many uses of a value pin it.
const HOT: u32 = 4096;

impl Known {
    const NONE: Known = Known {
        code: 0,
        pc: 0,
        space: 0,
        stamp: 0,
        builtins: 0,
        hits: 0,
        value: Object::None,
    };

    /// The value, for the site to use. One that answers all the time is
    /// pinned (see [`crate::rc::pin`]): threads that call one function
    /// otherwise wait for each other's counts of its owners.
    #[inline(always)]
    fn get(&mut self) -> Object {
        self.hits = self.hits.wrapping_add(1);
        if self.hits == HOT {
            pin(&self.value);
        }
        let mut v = std::mem::MaybeUninit::uninit();
        // SAFETY: a live value, which the entry owns; `v` is written.
        unsafe {
            dup(&raw const self.value, v.as_mut_ptr());
            v.assume_init()
        }
    }
}

/// A call of a built-in that needs little (see
/// [`Interpreter::free_plain_callee`]).
#[derive(Clone, Copy)]
enum Plain {
    Class,
    Function(crate::LeafKind),
}

/// Pin `v`, and the code of a function with the constants it loads.
#[cold]
#[inline(never)]
fn pin(v: &Object) {
    let held = |v: &Object| {
        // SAFETY: a live value.
        v.strong_word().is_none_or(|w| unsafe { crate::rc::pin(w) })
    };
    if !held(v) {
        return;
    }
    let code = match v {
        Object::Function(f) => f.code(),
        Object::Type(t) => {
            // (Each instance's values name the class's table.)
            if let Some(keys) = t.shared_keys.get_shared() {
                // SAFETY: a live allocation.
                unsafe { crate::rc::pin(crate::rc::strong_word(Rc::as_ptr(&keys))) };
            }
            return;
        }
        _ => return,
    };
    // SAFETY: a live allocation.
    unsafe { crate::rc::pin(crate::rc::strong_word(Rc::as_ptr(&code))) };
    if let Some(ext) = crate::code_vm_ext(&code) {
        for c in ext.objects.iter() {
            if matches!(c, Object::Str(_) | Object::Tuple(_)) && !held(c) {
                return;
            }
        }
    }
}

/// The globals, methods, and class attributes this thread has read last, by
/// site.
///
/// Only values that a program doesn't wait to see freed are kept
/// ([`keeps`]): an entry outlives a `del` of its global until the site reads
/// again, another takes its place, or [`forget`] empties the table.
struct Memo(UnsafeCell<Box<[Known]>>);

const KNOWN: usize = 1024;

/// The table's entry for the instruction at `pc` of the code numbered `code`.
#[inline(always)]
fn known(code: u64, pc: usize) -> Option<*mut Known> {
    let i = (code as usize).wrapping_mul(61).wrapping_add(pc) % KNOWN;
    // SAFETY: the table is this thread's, and lives as long as it does.
    MEMO.try_with(|m| unsafe { &raw mut (*m.0.get())[i] }).ok()
}

/// Keep `new` at `at`, an entry of this thread's.
fn remember(vm: &mut Interpreter, at: *mut Known, new: Known) {
    if !keeps(&new.value) {
        return;
    }
    USED.with(|u| u.set(true));
    // SAFETY: [`known`]'s, and nothing else looks at it now.
    let old = unsafe { std::mem::replace(&mut *at, new) };
    vm.release(old.value);
}

thread_local! {
    static MEMO: Memo = Memo(UnsafeCell::new(
        (0..KNOWN).map(|_| Known::NONE).collect(),
    ));
    static USED: Cell<bool> = const { Cell::new(false) };
}

/// A class's construction plan, as this thread found it last.
struct Made {
    /// The class's version, which no other class ever has.
    ver: u64,
    /// As [`Known::hits`].
    hits: u32,
    plan: Option<Rc<InstancePlan>>,
}

const MADE: usize = 64;

thread_local! {
    static PLANS: UnsafeCell<[Made; MADE]> = const {
        UnsafeCell::new([const { Made { ver: 0, hits: 0, plan: None } }; MADE])
    };
}

/// [`Interpreter::instance_plan`] of `ty` from this thread's own copy. That
/// of a class whose instances it makes all the time is pinned, with the class
/// and the `__init__` that runs each time.
fn plan_of(vm: &Interpreter, ty: &Rc<crate::types::TypeObject>) -> Rc<InstancePlan> {
    let ver = ty.attr_version.peek().key();
    PLANS
        .try_with(|t| {
            // SAFETY: the table is this thread's, and nothing below reaches
            // it again while the entry is looked at.
            let e = unsafe { &mut (*t.get())[ver as usize % MADE] };
            if e.ver != ver {
                return None;
            }
            let plan = e.plan.as_ref()?;
            e.hits = e.hits.wrapping_add(1);
            if e.hits == HOT {
                pin(&Object::Type(ty.clone()));
                if let Some((init, _)) = &plan.lean_init {
                    pin(&Object::Function(init.clone()));
                }
                // SAFETY: a live allocation.
                unsafe { crate::rc::pin(crate::rc::strong_word(Rc::as_ptr(plan))) };
            }
            Some(Rc::clone_shared(plan))
        })
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            let plan = vm.instance_plan(ty);
            let new = Made {
                ver,
                hits: 0,
                plan: Some(plan.clone()),
            };
            USED.with(|u| u.set(true));
            let old = PLANS
                .try_with(|t| {
                    // SAFETY: as above.
                    std::mem::replace(unsafe { &mut (*t.get())[ver as usize % MADE] }, new)
                })
                .ok();
            drop(old);
            plan
        })
}

/// Let go of the values that this thread's [`Memo`] holds, and of its plans.
pub(crate) fn forget() {
    if !USED.try_with(Cell::take).unwrap_or(false) {
        return;
    }
    let plans: Vec<_> = PLANS
        .try_with(|t| {
            // SAFETY: as in [`plan_of`].
            unsafe { &mut *t.get() }
                .iter_mut()
                .filter_map(|e| {
                    e.ver = 0;
                    e.plan.take()
                })
                .collect()
        })
        .unwrap_or_default();
    drop(plans);
    let held: Vec<Object> = MEMO
        .try_with(|m| {
            // SAFETY: the table is this thread's, and nothing reads it
            // while its entries are taken.
            unsafe { &mut *m.0.get() }
                .iter_mut()
                .map(|k| std::mem::replace(k, Known::NONE).value)
                .collect()
        })
        .unwrap_or_default();
    drop(held);
}

/// Whether [`Memo`] may hold `v`.
fn keeps(v: &Object) -> bool {
    match v {
        Object::Function(_)
        | Object::Type(_)
        | Object::Builtin(_)
        | Object::Module(_)
        | Object::Str(_) => true,
        v => tag(v) < PLAIN_TAGS,
    }
}

#[inline(always)]
fn tag(v: &Object) -> u8 {
    // SAFETY: a value's first byte is its tag.
    unsafe { *std::ptr::from_ref(v).cast::<u8>() }
}

/// The strong count of the value at `p`, a counted one.
#[inline(always)]
unsafe fn count(p: *const Object) -> *const AtomicUsize {
    // SAFETY: the caller's: such a value's second word is its count's
    // address.
    unsafe { *p.cast::<*const AtomicUsize>().add(1) }
}

/// Copy the value at `from`, with a count of its own, over `to`, whose value
/// is not released.
#[inline(always)]
unsafe fn dup(from: *const Object, to: *mut Object) {
    // SAFETY: the caller's: a live value that no other thread can free now,
    // and a slot.
    unsafe {
        if tag(&*from) >= PLAIN_TAGS {
            let count = &*count(from);
            if !crate::rc::is_pinned(count.load(Relaxed)) {
                count.fetch_add(1, Relaxed);
            }
        }
        std::ptr::copy_nonoverlapping(from, to, 1);
    }
}

/// Count another owner of the value at `p`.
#[inline(always)]
unsafe fn more(p: *const Object) {
    // SAFETY: the caller's: a live value.
    unsafe {
        if tag(&*p) >= PLAIN_TAGS {
            let count = &*count(p);
            if !crate::rc::is_pinned(count.load(Relaxed)) {
                count.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Give up an owner of the value at `p`, unless it is the last: `false`,
/// with nothing changed.
#[inline(always)]
unsafe fn shed(p: *const Object) -> bool {
    // SAFETY: the caller's: a live value, whose slot is written or given up
    // next.
    unsafe { tag(&*p) < PLAIN_TAGS || crate::rc::release_unless_last(count(p)) }
}

/// The truth of a value that says it at once.
#[inline(always)]
fn truth(v: &Object) -> Option<bool> {
    Some(match v {
        Object::Bool(b) => *b,
        Object::None => false,
        Object::Int(i) => *i != 0,
        Object::Float(f) => *f != 0.0,
        Object::Str(s) => !s.is_empty(),
        Object::Tuple(t) => !t.is_empty(),
        Object::List(l) => !l.try_borrow().ok()?.is_empty(),
        Object::Dict(d) => !d.try_borrow().ok()?.is_empty(),
        _ => return None,
    })
}

/// `a op b` over two machine ints, or over two floats (or a float and an
/// int).
#[inline(always)]
fn arith(op: u8, a: &Object, b: &Object) -> Option<Object> {
    const ADD: u8 = BinOpKind::Add as u8;
    const SUB: u8 = BinOpKind::Sub as u8;
    const MUL: u8 = BinOpKind::Mult as u8;
    const DIV: u8 = BinOpKind::Div as u8;
    const FLOOR_DIV: u8 = BinOpKind::FloorDiv as u8;
    const MOD: u8 = BinOpKind::Mod as u8;
    const AND: u8 = BinOpKind::BitAnd as u8;
    const OR: u8 = BinOpKind::BitOr as u8;
    const XOR: u8 = BinOpKind::BitXor as u8;
    const SHL: u8 = BinOpKind::LShift as u8;
    const SHR: u8 = BinOpKind::RShift as u8;
    if let (Object::Int(a), Object::Int(b)) = (a, b) {
        let (a, b) = (*a, *b);
        return Some(Object::Int(match op {
            ADD => a.checked_add(b)?,
            SUB => a.checked_sub(b)?,
            MUL => a.checked_mul(b)?,
            // (Floored.)
            FLOOR_DIV if b > 0 => a.div_euclid(b),
            MOD if b > 0 => a.rem_euclid(b),
            AND => a & b,
            OR => a | b,
            XOR => a ^ b,
            SHR if (0..64).contains(&b) => a >> b,
            SHL if (0..63).contains(&b) => {
                let v = a << b;
                if v >> b != a {
                    return None;
                }
                v
            }
            DIV if b != 0 && a.unsigned_abs() <= 1 << 53 && b.unsigned_abs() <= 1 << 53 => {
                return Some(Object::Float(a as f64 / b as f64));
            }
            _ => return None,
        }));
    }
    let number = |v: &Object| match v {
        Object::Float(f) => Some(*f),
        Object::Int(i) if i.unsigned_abs() <= 1 << 53 => Some(*i as f64),
        _ => None,
    };
    let (x, y) = (number(a)?, number(b)?);
    let v = match op {
        ADD => x + y,
        SUB => x - y,
        MUL => x * y,
        DIV if y != 0.0 => x / y,
        _ => return None,
    };
    // (A new NaN has an identity of its own.)
    (!v.is_nan()).then_some(Object::Float(v))
}

/// `a op b` as a comparison of two machine numbers, or of two strings for
/// equality.
#[inline(always)]
fn compare(kind: CompareKind, a: &Object, b: &Object) -> Option<bool> {
    let ord = match (a, b) {
        (Object::Int(a), Object::Int(b)) => a.cmp(b),
        (Object::Float(a), Object::Float(b)) => a.partial_cmp(b)?,
        (Object::Float(a), Object::Int(b)) if b.unsigned_abs() <= 1 << 53 => {
            a.partial_cmp(&(*b as f64))?
        }
        (Object::Int(a), Object::Float(b)) if a.unsigned_abs() <= 1 << 53 => {
            (*a as f64).partial_cmp(b)?
        }
        (Object::Str(a), Object::Str(b)) => {
            return match kind {
                CompareKind::Eq => Some(**a == **b),
                CompareKind::NotEq => Some(**a != **b),
                _ => None,
            }
        }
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

/// The next item of the iterator at `it`, a stack's: `None` for the full
/// handler (the end among them).
#[inline(always)]
fn step(it: &Rc<crate::sync::RefCell<PyIterator>>) -> Option<Object> {
    if Rc::strong_count(it) == 1 {
        // SAFETY: the stack's is the only reference: no other thread
        // reaches the iterator. (The collector may look at what it holds,
        // which a step leaves as it is.)
        let it = unsafe { &mut *it.as_ptr() };
        if let PyIterator::Range {
            current,
            stop,
            step,
        } = it
        {
            let (i, by) = (*current, *step);
            if (by > 0 && i < *stop) || (by < 0 && i > *stop) {
                // (Past the machine's ints is past the end.)
                *current = i.saturating_add(by);
                return Some(Object::Int(i));
            }
            return None;
        }
    }
    step_shared(it)
}

/// [`step`] of an iterator that others may reach, or over what they do.
#[inline(never)]
fn step_shared(it: &Rc<crate::sync::RefCell<PyIterator>>) -> Option<Object> {
    let mut it = it.try_borrow_mut().ok()?;
    match &mut *it {
        PyIterator::List { items, index, .. } => {
            let v = items.try_borrow().ok()?.get(*index)?.clone();
            *index += 1;
            Some(v)
        }
        PyIterator::Tuple { items, index } => {
            let v = items.get(*index)?.clone();
            *index += 1;
            Some(v)
        }
        PyIterator::Range {
            current,
            stop,
            step,
        } => {
            let (i, by) = (*current, *step);
            if (by > 0 && i < *stop) || (by < 0 && i > *stop) {
                *current = i.saturating_add(by);
                return Some(Object::Int(i));
            }
            None
        }
        _ => None,
    }
}

/// `v[i]` of a list or a tuple by a machine int.
#[inline(never)]
fn item(v: &Object, i: i64) -> Option<Object> {
    let at = |xs: &[Object]| {
        let i = if i < 0 { i + xs.len() as i64 } else { i };
        xs.get(usize::try_from(i).ok()?).cloned()
    };
    match v {
        Object::List(xs) => at(&xs.try_borrow().ok()?),
        Object::Tuple(xs) => at(xs),
        _ => None,
    }
}

/// `d[k]` of a dictionary by a string or a machine int, where the key is
/// there.
#[inline(never)]
fn keyed(d: &Rc<crate::sync::RefCell<DictData>>, k: &Object) -> Option<Object> {
    let probe = plain_probe(k)?;
    d.try_borrow().ok()?.get_hot(&probe).cloned()
}

/// A probe for a key that hashes and compares without running any code.
#[inline(always)]
fn plain_probe(k: &Object) -> Option<LeafProbe<'_>> {
    matches!(k, Object::Str(_) | Object::Int(_))
        .then(|| LeafProbe::new(k))
        .flatten()
}

/// Whether the plain key `k` is in the dictionary or set `v`.
#[inline(never)]
fn within(v: &Object, k: &Object) -> Option<bool> {
    let probe = plain_probe(k)?;
    let found = match v {
        Object::Dict(d) => d.try_borrow().ok()?.get_hot(&probe).is_some(),
        Object::Set(s) => s.try_borrow().ok()?.contains(&probe),
        _ => return None,
    };
    (found || probe.miss_is_exact()).then_some(found)
}

/// Move the value at `v` into the list or dictionary `c` at `k`: what it
/// displaced. `None` with nothing changed.
///
/// # Safety
///
/// `v` is a stack's slot, given up where this returns something.
#[inline(never)]
unsafe fn store_item(c: &Object, k: &Object, v: *const Object) -> Option<Object> {
    match (c, k) {
        (Object::List(xs), Object::Int(i)) => {
            let mut xs = xs.try_borrow_mut().ok()?;
            let i = if *i < 0 { *i + xs.len() as i64 } else { *i };
            let at = xs.get_mut(usize::try_from(i).ok()?)?;
            // SAFETY: the caller's.
            Some(std::mem::replace(at, unsafe { v.read() }))
        }
        (Object::Dict(d), _) if !crate::capi_watchers::dicts_active() => {
            let probe = plain_probe(k)?;
            let old = {
                let mut d = d.try_borrow_mut().ok()?;
                match d.probe_entry(&probe) {
                    // SAFETY (both): the caller's.
                    crate::dictmap::ProbeEntry::Occupied(e) => {
                        std::mem::replace(e.into_mut(), unsafe { v.read() })
                    }
                    crate::dictmap::ProbeEntry::Vacant(e) => {
                        if !probe.miss_is_exact() {
                            return None;
                        }
                        e.insert(DictKey(k.clone()), unsafe { v.read() });
                        Object::Unbound
                    }
                }
            };
            crate::object::dict_mutation_event(d);
            Some(old)
        }
        _ => None,
    }
}

impl Interpreter {
    /// [`Self::quiet_run`] without the GIL.
    pub(super) fn free_run(
        &mut self,
        frame: &mut Frame,
        mut shell: QuietShell<'_>,
        snap_gen: u64,
        prev_pc: &mut Option<usize>,
    ) -> QuietExit {
        let mut last = usize::MAX;
        let mut inl = self.inl_spares.pop().unwrap_or_default();
        let roots = SwitchRoots {
            inl: &raw mut inl,
            root: frame,
            root_shell: (&raw mut shell).cast(),
            root_last: &raw mut last,
            maybe_dead: crate::gc_trace::maybe_dead_flag(),
        };
        // SAFETY: the roots are this call's own.
        unsafe { self.quiet_run_loop::<true>(&roots, snap_gen, prev_pc, QuietEntry::Fresh) }
    }

    /// [`Self::quiet_frame`] without the GIL: a stretch of the quiet loop, its
    /// bursts [`Self::free_burst`]'s and every other instruction the full
    /// handlers'. It starts with the innermost activation, and goes over to
    /// the ones it calls and back with no more than that.
    pub(super) fn free_frame(
        &mut self,
        snap_gen: u64,
        root_prev: &mut Option<usize>,
        mut entry: QuietEntry,
        roots: &SwitchRoots,
    ) -> FrameEv {
        'activation: loop {
            let (mut top_prev, mut top_last) = (None, usize::MAX);
            let mut top_shell;
            // SAFETY: the roots are the running loop's, whose activations
            // stay put in their boxes; the references end with this turn.
            let (frame, shell, prev_pc, last) = unsafe {
                match (*roots.inl).last_mut() {
                    None => (
                        &mut *roots.root,
                        &mut *roots.root_shell.cast::<QuietShell<'_>>(),
                        &mut *root_prev,
                        &mut *roots.root_last,
                    ),
                    Some(top) => {
                        let top: *mut crate::InlineAct = &raw mut **top;
                        top_shell = QuietShell::Lazy(&mut (*top).act);
                        (
                            // (A generator activation's frame lives in its
                            // `gen_box`.)
                            if (*top).gen.is_some() {
                                &mut *(*top).gen_frame
                            } else {
                                &mut (*top).frame
                            },
                            &mut top_shell,
                            &mut top_prev,
                            &mut top_last,
                        )
                    }
                }
            };
            let maybe_dead = roots.maybe_dead;
            // What a step leaves for the loop (see `quiet_frame`): whether it
            // goes on.
            macro_rules! goes_on {
                () => {{
                    let mut on = true;
                    if self.countdown_out(2) {
                        on = false;
                    } else {
                        self.gil_countdown -= 1;
                        if crate::hot_gates::loop_gen() != snap_gen {
                            on = false;
                        // SAFETY: the flag is this thread's own (see
                        // `quiet_run_from`).
                        } else if unsafe { (*maybe_dead).get() } {
                            self.flush_lean(frame, shell);
                            on = !(self.drain_if_maybe_dead()
                                && crate::hot_gates::loop_gen() != snap_gen);
                        }
                    }
                    on
                }};
            }
            // An exception that no handler here takes.
            macro_rules! raised {
                ($err:expr, $pc:expr) => {{
                    self.flush_lean(frame, shell);
                    if *last != usize::MAX {
                        *prev_pc = Some(*last);
                    }
                    return FrameEv::Exit(QuietExit::Outcome {
                        stepped: Err($err),
                        cur_pc: $pc,
                    });
                }};
            }
            'run: {
                match entry {
                    QuietEntry::Fresh | QuietEntry::Stop(_) => {}
                    QuietEntry::Returned { cur_pc } => {
                        *last = cur_pc;
                        if !goes_on!() {
                            break 'run;
                        }
                    }
                    QuietEntry::Raised { err, cur_pc } => match self.quiet_catch(frame, shell, err)
                    {
                        Ok(()) => {
                            *last = cur_pc;
                            if self.quiet_caught_yields(snap_gen) {
                                break 'run;
                            }
                        }
                        Err(err) => raised!(err, cur_pc),
                    },
                }
                loop {
                    match self.free_burst(frame, last, maybe_dead, snap_gen) {
                        LeafStop::Breaker => break 'run,
                        LeafStop::Marked => {
                            self.flush_lean(frame, shell);
                            self.drain_if_maybe_dead();
                            if crate::hot_gates::loop_gen() != snap_gen {
                                break 'run;
                            }
                            continue;
                        }
                        LeafStop::Raised(err) => {
                            let cur_pc = frame.pc as usize - 1;
                            match self.quiet_catch(frame, shell, err) {
                                Ok(()) => {
                                    *last = cur_pc;
                                    if self.quiet_caught_yields(snap_gen) {
                                        break 'run;
                                    }
                                    continue;
                                }
                                Err(err) => raised!(err, cur_pc),
                            }
                        }
                        LeafStop::Step | LeafStop::Core => {}
                    }
                    let cur_pc = frame.pc as usize;
                    let op = frame.code.instructions.get(cur_pc).map(|i| i.op);
                    match op {
                        // (Returning observes nothing: see `quiet_frame`.)
                        Some(OpCode::ReturnValue) => {
                            if let Some(v) = frame.stack.pop() {
                                frame.pc = cur_pc as u32 + 1;
                                // SAFETY: as above.
                                let inl = unsafe { &mut *roots.inl };
                                if Self::free_returns(inl, &v) {
                                    // SAFETY: as above.
                                    let root = unsafe { &mut *roots.root };
                                    entry = self.free_return(root, inl, v);
                                    continue 'activation;
                                }
                                if *last != usize::MAX {
                                    *prev_pc = Some(*last);
                                }
                                return FrameEv::Exit(QuietExit::Outcome {
                                    stepped: Ok(StepOutcome::Return(v)),
                                    cur_pc,
                                });
                            }
                        }
                        // (As the full handler does, whose yield observes
                        // nothing either.)
                        Some(OpCode::YieldValue) if !frame.stack.is_empty() => {
                            let own = frame.code.instructions[cur_pc].arg == 0;
                            let mut v = frame.stack.pop().unwrap_or(Object::None);
                            frame.pc = cur_pc as u32 + 1;
                            // A draining consumer's sink takes the item, and the
                            // generator goes on (see `leaf_core`).
                            if let Some((folds, sink)) = self.sum_fold {
                                if folds == std::ptr::from_mut(frame) as usize {
                                    // SAFETY: the sink is the consumer's local,
                                    // alive and untouched while the resume runs;
                                    // an item it takes is moved out.
                                    if unsafe { sink.fold(&raw mut v) } {
                                        std::mem::forget(v);
                                        frame.stack.push(Object::None);
                                        *last = cur_pc;
                                        if !goes_on!() {
                                            break 'run;
                                        }
                                        continue;
                                    }
                                }
                            }
                            frame.agen_yielded_value = own;
                            if *last != usize::MAX {
                                *prev_pc = Some(*last);
                            }
                            return FrameEv::Exit(QuietExit::Outcome {
                                stepped: Ok(StepOutcome::Yield(v)),
                                cur_pc,
                            });
                        }
                        Some(OpCode::ForIter)
                            if matches!(frame.stack.last(), Some(Object::Generator(_)))
                                && self.inline_calls_ok() =>
                        {
                            if let Some(act) = self.free_inline_gen(frame, shell, cur_pc) {
                                // SAFETY: as above.
                                unsafe { (*roots.inl).push(act) };
                                entry = QuietEntry::Fresh;
                                continue 'activation;
                            }
                        }
                        Some(OpCode::Call) => {
                            if self.inline_calls_ok() {
                                let act = if matches!(
                                    Self::callee_at(frame, cur_pc),
                                    Some(Object::Type(_))
                                ) {
                                    self.free_inline_new(frame, shell, cur_pc)
                                } else {
                                    self.free_inline_call(frame, shell, cur_pc)
                                };
                                if let Some(act) = act {
                                    // SAFETY: as above.
                                    unsafe { (*roots.inl).push(act) };
                                    entry = QuietEntry::Fresh;
                                    continue 'activation;
                                }
                            }
                            if let Some(callee) = Self::free_native_callee(frame, cur_pc) {
                                self.flush_lean(frame, shell)
                                    .lasti
                                    .store(cur_pc as u32, Relaxed);
                                // SAFETY: the callee's slot, just looked at.
                                let called = unsafe { self.free_native_call(frame, callee) };
                                if let Err(err) = called {
                                    if let Err(err) = self.quiet_catch(frame, shell, err) {
                                        return FrameEv::Exit(QuietExit::Outcome {
                                            stepped: Err(err),
                                            cur_pc,
                                        });
                                    }
                                }
                                *last = cur_pc;
                                if !goes_on!() {
                                    break 'run;
                                }
                                continue;
                            }
                            if let Some((callee, how)) = self.free_plain_callee(frame, cur_pc) {
                                self.flush_lean(frame, shell)
                                    .lasti
                                    .store(cur_pc as u32, Relaxed);
                                // SAFETY: as just found.
                                match unsafe { self.free_plain_call(frame, callee, how) } {
                                    Some(called) => {
                                        if let Err(err) = called {
                                            if let Err(err) = self.quiet_catch(frame, shell, err) {
                                                return FrameEv::Exit(QuietExit::Outcome {
                                                    stepped: Err(err),
                                                    cur_pc,
                                                });
                                            }
                                        }
                                        *last = cur_pc;
                                        if !goes_on!() {
                                            break 'run;
                                        }
                                        continue;
                                    }
                                    None => {}
                                }
                            }
                        }
                        _ => {}
                    }
                    self.flush_lean(frame, shell).lasti.store(frame.pc, Relaxed);
                    if op.is_some_and(OpCode::is_watched) {
                        self.monitor_prev = if *last != usize::MAX {
                            *last
                        } else {
                            prev_pc.unwrap_or(usize::MAX)
                        };
                    }
                    let stepped = match self.step_hot(frame) {
                        Err(err) => match self.quiet_catch(frame, shell, err) {
                            Ok(()) => Ok(StepOutcome::Continue),
                            Err(err) => Err(err),
                        },
                        stepped => stepped,
                    };
                    if !matches!(stepped, Ok(StepOutcome::Continue)) {
                        return FrameEv::Exit(QuietExit::Outcome { stepped, cur_pc });
                    }
                    *last = cur_pc;
                    if !goes_on!() {
                        break 'run;
                    }
                }
            }
            self.flush_lean(frame, shell).lasti.store(frame.pc, Relaxed);
            if *last != usize::MAX {
                *prev_pc = Some(*last);
            }
            return FrameEv::Exit(QuietExit::Yield);
        }
    }

    /// Whether the innermost of `inl` returning `v` is done with once its
    /// locals are released: an activation that [`Self::free_inline_call`] or
    /// [`Self::free_inline_new`] bound, which took no shell and left nothing
    /// behind.
    #[inline(always)]
    pub(super) fn free_returns(inl: &[Box<crate::InlineAct>], v: &Object) -> bool {
        inl.last().is_some_and(|top| {
            top.plain
                && !top.owns_cells
                && top.act.shell.is_none()
                && top.frame.stack.is_empty()
                && !top.frame.locals.is_shared()
                && (top.init_inst.is_none() || matches!(v, Object::None))
        })
    }

    /// Hand `v`, which the innermost of `inl` returns (see
    /// [`Self::free_returns`]), to its caller, `frame` if it is the last:
    /// what `inline_finish` and `inline_deliver` do in such a case.
    #[allow(clippy::vec_box)] // (`SwitchRoots::inl`'s: the boxes stay put.)
    #[inline(always)]
    pub(super) fn free_return(
        &mut self,
        frame: &mut Frame,
        inl: &mut Vec<Box<crate::InlineAct>>,
        v: Object,
    ) -> QuietEntry {
        let mut done = inl.pop().expect("checked by the caller");
        debug_assert!(
            done.gen.is_none()
                && done.new_init.is_none()
                && done.new_args == 0
                && done.lru.is_none()
                && done.op.is_none()
                && !done.discard
                && !done.owns_cells
                && done.chain.is_none()
        );
        // (A constructor's caller takes the instance.)
        let v = done.init_inst.take().unwrap_or(v);
        // SAFETY: the locals are the activation's own, and its callable moves
        // out once (the parked slot treats the field as stale).
        let callable = unsafe {
            crate::release_locals(done.frame.locals.storage());
            std::ptr::read(&raw const done.callable)
        };
        drop(done.guard.take());
        self.lean_pending_exit(done.caller_pending.take());
        let call_pc = done.call_pc;
        done.clean = true;
        self.inline_park_clean(done);
        let caller = match inl.last_mut() {
            None => frame,
            // SAFETY: a generator activation's frame lives in its box.
            Some(c) if c.gen.is_some() => unsafe { &mut *c.gen_frame },
            Some(c) => &mut c.frame,
        };
        caller.stack.push(v);
        // SAFETY: a live value, given up here.
        if unsafe { shed(&raw const callable) } {
            std::mem::forget(callable);
        } else {
            self.release(callable);
        }
        QuietEntry::Returned { cur_pc: call_pc }
    }

    /// What the `CALL` at `pc` calls.
    #[inline]
    fn callee_at(frame: &Frame, pc: usize) -> Option<&Object> {
        let argc = frame.code.instructions.get(pc)?.arg as usize;
        frame.stack.get(frame.stack.len().checked_sub(argc + 2)?)
    }

    /// [`Self::free_inline_call`] of a class whose instances `object` makes
    /// and a Python `__init__` with simple parameters fills: the instance
    /// made, and its `__init__` to run inline.
    fn free_inline_new(
        &mut self,
        frame: &mut Frame,
        shell: &mut QuietShell<'_>,
        pc: usize,
    ) -> Option<Box<crate::InlineAct>> {
        let argc = frame.code.instructions.get(pc)?.arg as usize;
        let self_slot = frame.stack.len().checked_sub(argc + 1)?;
        let callee_slot = self_slot.checked_sub(1)?;
        let (Object::Type(ty), Object::Unbound) =
            (&frame.stack[callee_slot], &frame.stack[self_slot])
        else {
            return None;
        };
        if ty.flags.is_builtin
            || ty.native_kind.get() != 0
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || !Self::metaclass_calls_like_type(ty)
        {
            return None;
        }
        let ty = Rc::clone_shared(ty);
        let plan = plan_of(self, &ty);
        let (init, code) = plan.lean_init.as_ref()?;
        if !Rc::ptr_eq(&init.code(), code) || !Self::leaf_code_ok(code) || code.kwonly_count != 0 {
            return None;
        }
        let missing = Self::lean_init_missing(init, code, argc + 1)?;
        init.lean_cells_ref(code)?;
        let crate::recursion::Enter::Ok(guard) = crate::recursion::enter() else {
            return None;
        };
        // Committed.
        let (init, code) = (Rc::clone_shared(init), Rc::clone_shared(code));
        let (inst, tracked) = self.alloc_lean_instance_obj(&ty, &plan.native);
        if plan.seeds_exception_args {
            Self::seed_exception_args(&inst, frame.stack[self_slot + 1..].iter().cloned());
        }
        drop(plan);
        if tracked && crate::gc_trace::maybe_auto_collect() {
            self.run_pending_finalizers();
        }
        let act = self.inline_slot();
        // SAFETY: a parked slot's locals storage is its own, and empty.
        let locals = unsafe { act.frame.locals.storage() };
        let nlocals = code.varnames.len();
        locals.reserve(nlocals);
        Self::lean_init_extend(
            &init,
            &code,
            missing,
            inst.clone(),
            frame.stack.drain(self_slot + 1..),
            locals,
        );
        crate::fill_unbound(locals, nlocals);
        frame.stack.truncate(callee_slot);
        frame.pc = pc as u32 + 1;
        let mut act = self.inline_bind(frame, shell, pc, act, code, Object::Function(init), guard);
        act.init_inst = Some(inst);
        act.plain = !act.owns_cells;
        Some(act)
    }

    /// The step that the `FOR_ITER` at `pc` takes of the generator on top of
    /// the stack, as an inline activation: [`Self::try_inline_gen`] without
    /// the GIL, where another thread may be stepping it.
    fn free_inline_gen(
        &mut self,
        frame: &mut Frame,
        shell: &mut QuietShell<'_>,
        pc: usize,
    ) -> Option<Box<crate::InlineAct>> {
        use crate::object::GeneratorState;
        let arg = frame.code.instructions.get(pc)?.arg;
        let Some(Object::Generator(g)) = frame.stack.last() else {
            return None;
        };
        let g = g.clone();
        let (boxed, first, guard) = {
            let mut state = g.state().try_borrow_mut().ok()?;
            let (boxed, first) = match &*state {
                GeneratorState::Suspended(boxed) => (boxed, false),
                GeneratorState::Created(boxed) => (boxed, true),
                _ => return None,
            };
            let gf: &Frame = boxed;
            if gf.py_frame.is_some()
                || gf.has_saved_exc_info()
                || gf.pc == 0
                || !Self::lean_gen_code_ok(&gf.code)
                || gf
                    .shell_cache
                    .as_ref()
                    .is_some_and(|c| c.has_materialized.load(Relaxed))
            {
                return None;
            }
            let crate::recursion::Enter::Ok(guard) = crate::recursion::enter() else {
                return None;
            };
            // Committed.
            let (GeneratorState::Suspended(boxed) | GeneratorState::Created(boxed)) =
                std::mem::replace(&mut *state, GeneratorState::Running)
            else {
                unreachable!("checked above");
            };
            (boxed, first, guard)
        };
        Some(self.inline_gen_commit(
            frame,
            shell,
            pc,
            crate::InlineResume::ForIter,
            arg,
            (g, boxed, first, Object::None),
            guard,
        ))
    }

    /// The slot of the built-in function that the `CALL` at `pc` calls, when
    /// the site has settled on calls of it with that many arguments.
    #[inline]
    fn free_native_callee(frame: &Frame, pc: usize) -> Option<usize> {
        let argc = frame.code.instructions.get(pc)?.arg as usize;
        let self_slot = frame.stack.len().checked_sub(argc + 1)?;
        let callee_slot = self_slot.checked_sub(1)?;
        let Object::Builtin(b) = &frame.stack[callee_slot] else {
            return None;
        };
        let given = argc + usize::from(!matches!(frame.stack[self_slot], Object::Unbound));
        match frame.code.caches.get(pc as u32) {
            weavepy_compiler::InlineCache::CallNative { func_id, argc }
                if argc as usize == given && crate::specialize::native_fn_id(b) == func_id =>
            {
                Some(callee_slot)
            }
            _ => None,
        }
    }

    /// Which built-in the `CALL` at `pc` calls, and the slot it's in, where
    /// the call needs nothing that the general one sets up: a class of one
    /// argument ([`Interpreter::container_ctor1`]'s and a few more), or a
    /// function whose plain arguments keep it from running any Python code.
    fn free_plain_callee(&self, frame: &Frame, pc: usize) -> Option<(usize, Plain)> {
        use crate::LeafKind as K;
        let argc = frame.code.instructions.get(pc)?.arg as usize;
        let self_slot = frame.stack.len().checked_sub(argc + 1)?;
        let callee_slot = self_slot.checked_sub(1)?;
        let bare = matches!(frame.stack[self_slot], Object::Unbound);
        let b = match &frame.stack[callee_slot] {
            Object::Type(ty) => {
                let bt = crate::builtin_types::builtin_types();
                let made = [
                    &bt.str_,
                    &bt.int_,
                    &bt.list_,
                    &bt.tuple_,
                    &bt.float_,
                    &bt.set_,
                    &bt.dict_,
                    &bt.bool_,
                    &bt.type_,
                    &bt.frozenset_,
                ];
                return (bare && argc == 1 && made.iter().any(|t| Rc::ptr_eq(t, ty)))
                    .then_some((callee_slot, Plain::Class));
            }
            Object::Builtin(b) => b,
            _ => return None,
        };
        let args = &frame.stack[self_slot + usize::from(bare)..];
        let scalar = |v: &Object| matches!(v, Object::Str(_)) || tag(v) < PLAIN_TAGS;
        let kind = self.leaf_call_kind(b)?;
        let plain = match kind {
            K::Len => matches!(args, [v] if !matches!(v, Object::Instance(_) | Object::Type(_))),
            K::DictGet | K::SetAdd | K::SetDiscard => {
                matches!(args, [_, key, ..] if scalar(key))
            }
            K::Isinstance => match args {
                [_, Object::Type(t)] => t.metaclass_is_type(),
                [_, Object::Tuple(ts)] => ts
                    .iter()
                    .all(|t| matches!(t, Object::Type(t) if t.metaclass_is_type())),
                _ => false,
            },
            K::StrJoin | K::StrSplit | K::StrReplace | K::StrFind => true,
            K::StrStartswith | K::StrEndswith | K::StrStrip | K::StrFormat => true,
            _ => false,
        };
        plain.then_some((callee_slot, Plain::Function(kind)))
    }

    /// Make the call that [`Self::free_plain_callee`] found at `callee`.
    /// `None`, with nothing changed, leaves it to the general one.
    ///
    /// # Safety
    ///
    /// As it found it.
    unsafe fn free_plain_call(
        &mut self,
        frame: &mut Frame,
        callee: usize,
        how: Plain,
    ) -> Option<Result<(), crate::RuntimeError>> {
        let bare = usize::from(matches!(frame.stack[callee + 1], Object::Unbound));
        let n = frame.stack.len() - callee - 1 - bare;
        // SAFETY: as in `free_native_call`.
        let (f, args) = unsafe {
            let at = frame.stack.as_ptr().add(callee);
            (&*at, std::slice::from_raw_parts(at.add(1 + bare), n))
        };
        let result = match (f, how) {
            (Object::Type(ty), Plain::Class) => {
                frame.pc += 1;
                self.type_call_default(ty, args, &[])
            }
            (Object::Builtin(b), Plain::Function(kind)) => {
                let r = self.leaf_builtin_call(kind, b, args)?;
                frame.pc += 1;
                r
            }
            _ => return None,
        };
        self.free_called(frame, callee);
        Some(result.map(|v| frame.stack.push(v)))
    }

    /// Release the callee in the operand slot `callee` and its arguments.
    #[inline]
    fn free_called(&mut self, frame: &mut Frame, callee: usize) {
        while frame.stack.len() > callee {
            if let Some(v) = frame.stack.pop() {
                // SAFETY: this activation's value.
                if unsafe { shed(&raw const v) } {
                    std::mem::forget(v);
                } else {
                    self.release(v);
                }
            }
        }
    }

    /// Call the built-in function in the operand slot `callee` with the
    /// operands above it, which its result takes the place of.
    ///
    /// # Safety
    ///
    /// As [`Self::free_native_callee`] found it.
    #[inline]
    unsafe fn free_native_call(
        &mut self,
        frame: &mut Frame,
        callee: usize,
    ) -> Result<(), crate::RuntimeError> {
        frame.pc += 1;
        let bare = usize::from(matches!(frame.stack[callee + 1], Object::Unbound));
        let n = frame.stack.len() - callee - 1 - bare;
        // SAFETY: the activation's stack stays as it is, its storage too,
        // while the function it called runs: it holds the callee and the
        // arguments.
        let (b, args) = unsafe {
            let at = frame.stack.as_ptr().add(callee);
            let Object::Builtin(b) = &*at else {
                std::hint::unreachable_unchecked()
            };
            (&**b, std::slice::from_raw_parts(at.add(1 + bare), n))
        };
        let result = match b.call_kw.as_ref() {
            Some(call) => call(args, &[]),
            None => (b.call)(args),
        };
        self.free_called(frame, callee);
        frame.stack.push(result?);
        Ok(())
    }

    /// [`Self::try_inline_call`] without the GIL: a call at `pc` with simple
    /// arguments of a Python function that takes them as they are, or of a
    /// method that is one.
    #[inline]
    fn free_inline_call(
        &mut self,
        frame: &mut Frame,
        shell: &mut QuietShell<'_>,
        pc: usize,
    ) -> Option<Box<crate::InlineAct>> {
        let argc = frame.code.instructions.get(pc)?.arg as usize;
        let self_slot = frame.stack.len().checked_sub(argc + 1)?;
        let callee_slot = self_slot.checked_sub(1)?;
        let has_self = !matches!(frame.stack[self_slot], Object::Unbound);
        let bound = match &frame.stack[callee_slot] {
            Object::Function(_) => None,
            Object::BoundMethod(bm) if !has_self => match &bm.function {
                Object::Function(f) => Some((f.clone(), bm.receiver.clone())),
                _ => return None,
            },
            _ => return None,
        };
        let given = argc + usize::from(has_self || bound.is_some());
        let (code, missing) = match (&bound, &frame.stack[callee_slot]) {
            (Some((f, _)), _) | (None, Object::Function(f)) => Self::free_call_shape(f, given)?,
            _ => return None,
        };
        // Past the recursion limit the full call raises.
        let crate::recursion::Enter::Ok(guard) = crate::recursion::enter() else {
            return None;
        };
        if let Some((f, receiver)) = bound {
            let bm = std::mem::replace(&mut frame.stack[callee_slot], Object::Function(f));
            frame.stack[self_slot] = receiver;
            drop(bm);
        }
        let has_self = !matches!(frame.stack[self_slot], Object::Unbound);
        let act = self.inline_slot();
        // SAFETY: a parked slot's locals storage is its own, and empty.
        let locals = unsafe { act.frame.locals.storage() };
        let callable = Self::lean_call_fill(
            frame,
            &code,
            has_self,
            self_slot,
            callee_slot,
            missing,
            locals,
        );
        frame.pc = pc as u32 + 1;
        let mut act = self.inline_bind(frame, shell, pc, act, code, callable, guard);
        act.plain = !act.owns_cells;
        Some(act)
    }

    /// The code that a call of `f` with `given` positional arguments runs
    /// inline, and how many of its last parameters its defaults fill.
    #[inline]
    fn free_call_shape(
        f: &crate::object::PyFunction,
        given: usize,
    ) -> Option<(Rc<weavepy_compiler::CodeObject>, usize)> {
        let code = f.code();
        if code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || code.kwonly_count != 0
            || !Self::leaf_code_ok(&code)
        {
            return None;
        }
        if code.cellvars.is_empty() {
            f.lean_cells_ref(&code)?;
        } else if !crate::closure_cells_ok(f, &code) {
            return None;
        }
        let total = code.arg_count as usize;
        if given > total {
            return code.has_varargs.then_some((code, 0));
        }
        let missing = total - given;
        if missing != 0 && (f.defaults.len() < missing || f.defaults_maybe_overridden()) {
            return None;
        }
        Some((code, missing))
    }

    /// Run instructions of `frame` from its pc for as long as the arms serve
    /// them.
    #[inline(never)]
    fn free_burst(
        &mut self,
        frame: &mut Frame,
        last: &mut usize,
        maybe_dead: *const Cell<bool>,
        snap_gen: u64,
    ) -> LeafStop {
        let Some(ext) = crate::code_vm_ext(&frame.code) else {
            return LeafStop::Step;
        };
        // (Code whose bytes a program supplied may leave its instructions:
        // see `code_dispatch_len`.)
        let ninstrs = ext.dispatch_len;
        let mut pc = frame.pc as usize;
        if pc >= ninstrs {
            return LeafStop::Step;
        }
        let uid = ext.uid;
        let ext: *const CodeConstObjects = ext;
        // SAFETY: the running code's own table.
        let consts: &[Object] = unsafe { &(*ext).objects };
        let instrs = frame.code.instructions.as_ptr();
        let nlocals = frame.locals.len();
        let locals = frame.locals.as_mut_ptr();
        let base = frame.stack.as_mut_ptr();
        let cap = frame.stack.capacity();
        let mut len = frame.stack.len();
        let mut ran = usize::MAX;
        // The stack's slots, by their bits, whose values are lent by the
        // locals they were loaded from: most are looked at and dropped a few
        // instructions later, and counting an owner of each twice, with
        // locked updates, would be most of what such code costs. A lent value
        // gets its count before it goes anywhere else, before any local
        // changes, and before the burst ends. (The first 64 slots alone.)
        let mut lent = 0u64;
        // (None of a frame whose locals a program may be writing.)
        let lends = if frame.locals.is_shared() { 0 } else { 64 };
        macro_rules! is_lent {
            ($i:expr) => {{
                let i: usize = $i;
                i < 64 && lent >> i & 1 != 0
            }};
        }
        // The slot's value is given up, or another's.
        macro_rules! clear {
            ($i:expr) => {{
                let i: usize = $i;
                if i < 64 {
                    lent &= !(1 << i);
                }
            }};
        }
        macro_rules! own {
            ($i:expr) => {{
                let i: usize = $i;
                if is_lent!(i) {
                    more(base.add(i));
                    lent &= !(1 << i);
                }
            }};
        }
        macro_rules! own_all {
            () => {
                while lent != 0 {
                    #[allow(unused_unsafe)] // (Outside the loop's block too.)
                    // SAFETY: a lent value's slot holds it.
                    unsafe {
                        more(base.add(lent.trailing_zeros() as usize));
                    }
                    lent &= lent - 1;
                }
            };
        }
        // Leave with the activation's state written back.
        macro_rules! stop {
            ($how:expr) => {{
                own_all!();
                frame.stack.set_len(len);
                frame.pc = pc as u32;
                if ran != usize::MAX {
                    *last = ran;
                }
                return $how;
            }};
        }
        // Leave the instruction to the full handler, unless `$e` holds.
        macro_rules! want {
            ($e:expr) => {
                if !$e {
                    stop!(LeafStop::Step)
                }
            };
        }
        macro_rules! bind {
            ($p:pat = $e:expr) => {
                let $p = $e else { stop!(LeafStop::Step) };
            };
        }
        macro_rules! next {
            ($n:expr) => {{
                ran = pc;
                pc += $n;
                continue;
            }};
        }
        // Release `$v`, whose slot is given up, as the last thing its
        // instruction does.
        macro_rules! release {
            ($v:expr, $lent:expr) => {
                if $lent {
                    std::mem::forget($v);
                } else {
                    release!($v)
                }
            };
            ($v:expr) => {{
                let v: Object = $v;
                if shed(&raw const v) {
                    std::mem::forget(v);
                } else {
                    // (What dies may be asked for by a hook that looks at
                    // the frame.)
                    own_all!();
                    frame.stack.set_len(len);
                    frame.pc = pc as u32;
                    self.release(v);
                    if (*maybe_dead).get() {
                        stop!(LeafStop::Marked);
                    }
                }
            }};
        }
        // [`release!`] of a value whose instruction has another to release.
        macro_rules! give {
            ($v:expr, $lent:expr) => {
                if $lent {
                    std::mem::forget($v);
                } else {
                    give!($v)
                }
            };
            ($v:expr) => {{
                let v: Object = $v;
                if shed(&raw const v) {
                    std::mem::forget(v);
                } else {
                    own_all!();
                    frame.stack.set_len(len);
                    frame.pc = pc as u32;
                    self.release(v);
                }
            }};
        }
        // Take a branch, or not.
        macro_rules! branch {
            ($taken:expr, $arg:expr) => {{
                ran = pc;
                pc += 1;
                if $taken {
                    pc += $arg as usize;
                }
                continue;
            }};
        }
        // SAFETY: `pc < ninstrs`, as at the start: a jump's target is an
        // instruction's, and none that goes on to the next is the last (see
        // `code_dispatch_len`). Slots below `nlocals` and `len` hold values,
        // which only this thread reads or writes; those from `len` to `cap`
        // hold none, and are its stack's. The flag is this thread's own.
        unsafe {
            loop {
                let ins = *instrs.add(pc);
                let arg = ins.arg as usize;
                match ins.op {
                    OpCode::LoadFast | OpCode::LoadFastBorrow | OpCode::LoadFastCheck => {
                        want!(arg < nlocals && len < cap);
                        let v = locals.add(arg);
                        want!(!matches!(&*v, Object::Unbound));
                        if tag(&*v) < PLAIN_TAGS {
                            std::ptr::copy_nonoverlapping(v, base.add(len), 1);
                        } else if len < lends {
                            std::ptr::copy_nonoverlapping(v, base.add(len), 1);
                            lent |= 1 << len;
                        } else {
                            dup(v, base.add(len));
                        }
                        len += 1;
                        next!(1)
                    }
                    OpCode::LoadConst => {
                        want!(arg < consts.len() && len < cap);
                        dup(consts.as_ptr().add(arg), base.add(len));
                        len += 1;
                        next!(1)
                    }
                    OpCode::LoadSmallInt => {
                        want!(len < cap);
                        base.add(len).write(Object::Int(arg as i64));
                        len += 1;
                        next!(1)
                    }
                    OpCode::PushNull => {
                        want!(len < cap);
                        base.add(len).write(Object::Unbound);
                        len += 1;
                        next!(1)
                    }
                    OpCode::StoreFast => {
                        want!(arg < nlocals && len > 0);
                        let v = base.add(len - 1);
                        want!(!matches!(&*v, Object::Cell(_)));
                        own_all!();
                        let old = locals.add(arg).replace(v.read());
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        release!(old);
                    }
                    OpCode::PopTop | OpCode::PopIter => {
                        want!(len > 0);
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        let was = is_lent!(len);
                        clear!(len);
                        release!(base.add(len).read(), was);
                    }
                    OpCode::Nop | OpCode::NotTaken | OpCode::Resume | OpCode::CopyFreeVars => {
                        next!(1)
                    }
                    OpCode::CopyTop => {
                        let n = arg.max(1);
                        want!(n <= len && len < cap);
                        dup(base.add(len - n), base.add(len));
                        len += 1;
                        next!(1)
                    }
                    OpCode::Swap => {
                        want!(arg >= 2 && arg <= len);
                        own!(len - 1);
                        own!(len - arg);
                        std::ptr::swap(base.add(len - 1), base.add(len - arg));
                        next!(1)
                    }
                    OpCode::JumpForward => {
                        ran = pc;
                        pc += 1 + arg;
                    }
                    OpCode::JumpBackward => {
                        if self.countdown_out(1) || crate::hot_gates::loop_gen() != snap_gen {
                            stop!(LeafStop::Breaker);
                        }
                        self.gil_countdown -= 1;
                        ran = pc;
                        pc = (pc + 1).saturating_sub(arg);
                    }
                    OpCode::PopJumpIfFalse | OpCode::PopJumpIfTrue => {
                        want!(len > 0);
                        let t = match &*base.add(len - 1) {
                            Object::Bool(b) => *b,
                            Object::None => false,
                            Object::Int(i) => *i != 0,
                            _ => stop!(LeafStop::Step),
                        };
                        len -= 1;
                        branch!(t == (ins.op == OpCode::PopJumpIfTrue), arg)
                    }
                    OpCode::PopJumpIfNone | OpCode::PopJumpIfNotNone => {
                        want!(len > 0);
                        let v = base.add(len - 1);
                        let none = matches!(&*v, Object::None);
                        want!(is_lent!(len - 1) || shed(v));
                        len -= 1;
                        clear!(len);
                        branch!(none == (ins.op == OpCode::PopJumpIfNone), arg)
                    }
                    OpCode::ToBool => {
                        want!(len > 0);
                        let v = base.add(len - 1);
                        if !matches!(&*v, Object::Bool(_)) {
                            bind!(Some(t) = truth(&*v));
                            want!(is_lent!(len - 1) || shed(v));
                            clear!(len - 1);
                            v.write(Object::Bool(t));
                        }
                        next!(1)
                    }
                    OpCode::UnaryOp if ins.arg == UnaryKind::Not as u32 => {
                        want!(len > 0);
                        let v = base.add(len - 1);
                        bind!(Some(t) = truth(&*v));
                        want!(is_lent!(len - 1) || shed(v));
                        clear!(len - 1);
                        v.write(Object::Bool(!t));
                        next!(1)
                    }
                    OpCode::IsOp => {
                        want!(len > 1);
                        let (l, r) = (base.add(len - 2), base.add(len - 1));
                        let same = (*l).is_same(&*r);
                        want!(is_lent!(len - 2) || shed(l));
                        clear!(len - 2);
                        l.write(Object::Bool(same == (arg == 0)));
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        let was = is_lent!(len);
                        clear!(len);
                        release!(r.read(), was);
                    }
                    OpCode::CompareOp => {
                        want!(len > 1);
                        // (As in `compare_op_step`.)
                        let kind: CompareKind =
                            std::mem::transmute((ins.arg & !crate::COMPARE_OP_TO_BOOL_FLAG) as u8);
                        let (l, r) = (base.add(len - 2), base.add(len - 1));
                        bind!(Some(t) = compare(kind, &*l, &*r));
                        let (a, b) = (l.read(), r.read());
                        l.write(Object::Bool(t));
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        if tag(&a) >= PLAIN_TAGS {
                            // (Two strings, whose death nothing asks for.)
                            give!(a, is_lent!(len - 1));
                            give!(b, is_lent!(len));
                            clear!(len - 1);
                            clear!(len);
                        }
                    }
                    OpCode::BinaryOp => {
                        want!(len > 1);
                        let (l, r) = (base.add(len - 2), base.add(len - 1));
                        bind!(Some(v) = arith(ins.arg as u8, &*l, &*r));
                        l.write(v);
                        len -= 1;
                        next!(1)
                    }
                    OpCode::ForIter => {
                        want!(len > 0 && len < cap);
                        bind!(Object::Iter(it) = &*base.add(len - 1));
                        bind!(Some(v) = step(it));
                        base.add(len).write(v);
                        len += 1;
                        next!(1)
                    }
                    OpCode::BinarySubscr => {
                        want!(len > 1);
                        let (v, i) = (base.add(len - 2), base.add(len - 1));
                        let got = match (&*v, &*i) {
                            (Object::Dict(d), k) => keyed(d, k),
                            (v, Object::Int(at)) => item(v, *at),
                            _ => None,
                        };
                        bind!(Some(got) = got);
                        let (v, i) = (v.replace(got), i.read());
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        let (was, key_was) = (is_lent!(len - 1), is_lent!(len));
                        clear!(len - 1);
                        clear!(len);
                        // (An int or a string.)
                        give!(i, key_was);
                        release!(v, was);
                    }
                    OpCode::StoreSubscr => {
                        want!(len > 2);
                        let (v, c, k) = (base.add(len - 3), base.add(len - 2), base.add(len - 1));
                        own!(len - 3);
                        bind!(Some(old) = store_item(&*c, &*k, v));
                        // (The value moved away.)
                        let (c, k) = (c.read(), k.read());
                        len -= 3;
                        ran = pc;
                        pc += 1;
                        let (was, key_was) = (is_lent!(len + 1), is_lent!(len + 2));
                        clear!(len + 1);
                        clear!(len + 2);
                        // (An int or a string.)
                        give!(k, key_was);
                        give!(c, was);
                        release!(old);
                        if (*maybe_dead).get() {
                            stop!(LeafStop::Marked);
                        }
                    }
                    OpCode::ContainsOp => {
                        want!(len > 1);
                        let (k, v) = (base.add(len - 2), base.add(len - 1));
                        bind!(Some(found) = within(&*v, &*k));
                        let k = k.replace(Object::Bool(found == (arg == 0)));
                        let v = v.read();
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        let (was, key_was) = (is_lent!(len), is_lent!(len - 1));
                        clear!(len);
                        clear!(len - 1);
                        give!(k, key_was);
                        release!(v, was);
                    }
                    OpCode::GetIter => {
                        want!(len > 0);
                        own!(len - 1);
                        let v = base.add(len - 1);
                        match &*v {
                            Object::Iter(_) | Object::LazyIter(_) | Object::Generator(_) => {
                                next!(1)
                            }
                            Object::List(_) | Object::Tuple(_) | Object::Range(_) => {}
                            _ => stop!(LeafStop::Step),
                        }
                        bind!(Ok(it) = (*v).make_iter());
                        let it = Object::Iter(Rc::new(crate::sync::RefCell::new(it)));
                        let v = v.replace(it);
                        ran = pc;
                        pc += 1;
                        release!(v);
                    }
                    OpCode::BuildTuple => {
                        want!((1..=3).contains(&arg) && len >= arg);
                        for i in len - arg..len {
                            own!(i);
                        }
                        let at = base.add(len - arg);
                        let made = match arg {
                            1 => self.alloc_tuple_array([at.read()]),
                            2 => self.alloc_tuple_array([at.read(), at.add(1).read()]),
                            _ => self.alloc_tuple_array([
                                at.read(),
                                at.add(1).read(),
                                at.add(2).read(),
                            ]),
                        };
                        at.write(made);
                        len -= arg - 1;
                        next!(1)
                    }
                    OpCode::UnpackSequence => {
                        want!(arg > 0 && len > 0 && len - 1 + arg <= cap);
                        let v = base.add(len - 1);
                        bind!(Object::Tuple(xs) = &*v);
                        want!(xs.len() == arg);
                        let v = v.read();
                        let was = is_lent!(len - 1);
                        clear!(len - 1);
                        if let Object::Tuple(xs) = &v {
                            for (i, x) in xs.iter().rev().enumerate() {
                                dup(x, base.add(len - 1 + i));
                            }
                        }
                        len += arg - 1;
                        ran = pc;
                        pc += 1;
                        release!(v, was);
                    }
                    OpCode::StoreDeref => {
                        want!(len > 0);
                        own!(len - 1);
                        let old = {
                            bind!(Some(cell) = frame.cells.get(arg));
                            bind!(Ok(mut held) = cell.try_borrow_mut());
                            std::mem::replace(&mut *held, base.add(len - 1).read())
                        };
                        len -= 1;
                        ran = pc;
                        pc += 1;
                        release!(old);
                    }
                    OpCode::ListAppend => {
                        want!(arg >= 1 && len > arg);
                        own!(len - 1);
                        bind!(Object::List(xs) = &*base.add(len - 1 - arg));
                        {
                            bind!(Ok(mut xs) = xs.try_borrow_mut());
                            xs.push(base.add(len - 1).read());
                        }
                        len -= 1;
                        next!(1)
                    }
                    OpCode::LoadDeref => {
                        want!(len < cap);
                        let v = {
                            bind!(Some(cell) = frame.cells.get(arg));
                            bind!(Ok(v) = cell.try_borrow());
                            want!(!matches!(&*v, Object::Unbound));
                            v.clone()
                        };
                        base.add(len).write(v);
                        len += 1;
                        next!(1)
                    }
                    OpCode::LoadGlobal => {
                        want!(len < cap);
                        bind!(Some(v) = self.free_global(frame, uid, pc, ins.arg));
                        base.add(len).write(v);
                        len += 1;
                        next!(1)
                    }
                    OpCode::LoadAttr => {
                        want!(len > 0);
                        let v = base.add(len - 1);
                        bind!(Some(got) = self.free_attr(&frame.code, uid, pc, ins.arg, &*v));
                        let v = v.replace(got);
                        ran = pc;
                        pc += 1;
                        let was = is_lent!(len - 1);
                        clear!(len - 1);
                        release!(v, was);
                    }
                    OpCode::LoadMethodAttr => {
                        want!(len > 0 && len < cap);
                        own!(len - 1);
                        let v = base.add(len - 1);
                        bind!(Some(got) = self.free_method(&frame.code, uid, pc, ins.arg, &*v));
                        base.add(len).write(v.replace(got));
                        len += 1;
                        next!(1)
                    }
                    OpCode::StoreAttr => {
                        want!(len > 1);
                        let (on, v) = (base.add(len - 1), base.add(len - 2));
                        own!(len - 2);
                        bind!(Some(old) = self.free_store_attr(&frame.code, pc, ins.arg, &*on, v));
                        // (The value moved away.)
                        let on = on.read();
                        len -= 2;
                        ran = pc;
                        pc += 1;
                        let was = is_lent!(len + 1);
                        clear!(len + 1);
                        give!(on, was);
                        release!(old);
                        if (*maybe_dead).get() {
                            stop!(LeafStop::Marked);
                        }
                    }
                    _ => stop!(LeafStop::Step),
                }
            }
        }
    }

    /// The global that the `LOAD_GLOBAL` at `pc` reads, by name `name` of
    /// the running code. `None` for the full handler: a name that isn't
    /// there, or namespaces that a program looks into.
    #[inline(always)]
    fn free_global(&mut self, frame: &Frame, uid: u64, pc: usize, name: u32) -> Option<Object> {
        let at = known(uid, pc)?;
        // SAFETY: this thread's entry; nothing changes it meanwhile.
        let k = unsafe { &mut *at };
        if k.code == uid
            && k.pc == pc
            && k.space == Rc::as_ptr(&frame.globals) as u64
            && k.stamp == stamp(&frame.globals)
            && (k.builtins == 0 || k.builtins == stamp(&frame.builtins))
            && frame.builtins_obj().is_none()
        {
            return Some(k.get());
        }
        self.free_global_slow(frame, uid, pc, name, at)
    }

    #[cold]
    #[inline(never)]
    fn free_global_slow(
        &mut self,
        frame: &Frame,
        code: u64,
        pc: usize,
        name: u32,
        at: *mut Known,
    ) -> Option<Object> {
        if frame.builtins_obj().is_some() || self.globals_missing_owner(&frame.globals).is_some() {
            return None;
        }
        let name = crate::object::StrKey(frame.code.names.get(name as usize)?.as_str());
        let (value, stamp, builtins) = {
            let globals = frame.globals.try_borrow().ok()?;
            match globals.get(&name) {
                Some(v) => (v.clone(), globals.mutation_stamp(), 0),
                None => {
                    let builtins = frame.builtins.try_borrow().ok()?;
                    (
                        builtins.get(&name)?.clone(),
                        globals.mutation_stamp(),
                        builtins.mutation_stamp(),
                    )
                }
            }
        };
        let new = Known {
            code,
            pc,
            space: Rc::as_ptr(&frame.globals) as u64,
            stamp,
            builtins,
            hits: 0,
            value: value.clone(),
        };
        remember(self, at, new);
        Some(value)
    }

    /// What the `LOAD_ATTR` at `pc` reads from `v`: an instance's own
    /// attribute or slot where the site's cache finds it, a module's, or a
    /// class's plain value or function that an instance or the class itself
    /// is asked for.
    #[inline]
    fn free_attr(
        &mut self,
        code: &crate::CodeObject,
        uid: u64,
        pc: usize,
        name: u32,
        v: &Object,
    ) -> Option<Object> {
        use weavepy_compiler::InlineCache as IC;
        match (code.caches.get(pc as u32), v) {
            (IC::LoadAttrInstance { key_idx, ver }, Object::Instance(inst)) => {
                if inst.cls_free().attr_version.peek() != ver {
                    return None;
                }
                inst.attr_index_map(key_idx as usize, |k, v| {
                    self.cached_slot_name_matches(code, name, k)
                        .then(|| v.clone())
                })
                .flatten()
            }
            (IC::LoadAttrSlot { key_idx, ver }, Object::Instance(inst)) => {
                if inst.cls_free().attr_version.peek() != ver {
                    return None;
                }
                let slots = inst.slots.try_borrow().ok()?;
                let (k, v) = slots.get_index(key_idx as usize)?;
                self.cached_slot_name_matches(code, name, k)
                    .then(|| v.clone())
            }
            (IC::LoadAttrModule { key_idx, .. }, Object::Module(m)) => {
                if crate::object::module_classes_possible() {
                    return None;
                }
                let at = known(uid, pc)?;
                // SAFETY: as in `free_global`.
                let k = unsafe { &mut *at };
                let space = Rc::as_ptr(&m.dict) as u64;
                if k.code == uid && k.pc == pc && k.space == space && k.stamp == stamp(&m.dict) {
                    return Some(k.get());
                }
                let (value, stamp) = {
                    let d = m.dict.try_borrow().ok()?;
                    let (k, v) = d.get_index(key_idx as usize)?;
                    if !self.cached_slot_name_matches(code, name, k) {
                        return None;
                    }
                    (v.clone(), d.mutation_stamp())
                };
                let new = Known {
                    code: uid,
                    pc,
                    space,
                    stamp,
                    builtins: 0,
                    hits: 0,
                    value: value.clone(),
                };
                remember(self, at, new);
                Some(value)
            }
            _ => None,
        }
    }

    /// The function that the method load at `pc` finds for the receiver
    /// `v`: a plain one of its class, which the instance doesn't hide, or a
    /// built-in type's method.
    #[inline]
    fn free_method(
        &mut self,
        code: &crate::CodeObject,
        uid: u64,
        pc: usize,
        name: u32,
        v: &Object,
    ) -> Option<Object> {
        let at = known(uid, pc)?;
        // SAFETY: as in `free_global`.
        let k = unsafe { &mut *at };
        let mine = k.code == uid && k.pc == pc;
        if let Object::Instance(inst) = v {
            let ver = inst.cls_free().attr_version.peek().key();
            if hides(inst, code, name) {
                return None;
            }
            if mine && k.space == ver {
                return Some(k.get());
            }
            return self.free_method_slow(code, uid, pc, name, inst, at);
        }
        let tag = BUILTIN | crate::builtin_recv_tag(v)?;
        if mine && k.space == tag {
            return Some(k.get());
        }
        self.free_builtin_method(code, uid, pc, name, v, tag, at)
    }

    #[cold]
    #[inline(never)]
    fn free_method_slow(
        &mut self,
        code: &crate::CodeObject,
        uid: u64,
        pc: usize,
        name: u32,
        inst: &crate::types::PyInstance,
        at: *mut Known,
    ) -> Option<Object> {
        let weavepy_compiler::InlineCache::LoadAttrMethod {
            ver,
            mro_idx,
            key_idx,
        } = code.caches.get(pc as u32)
        else {
            return None;
        };
        let cls = inst.cls_free();
        if cls.attr_version.peek() != ver {
            return None;
        }
        // (A change of the class moves its version once it is made: what is
        // read after the version is no older than it.)
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        let value = Object::Function(Self::load_method_ic_resolve(
            cls, code, name, mro_idx, key_idx,
        )?);
        let new = Known {
            code: uid,
            pc,
            space: ver,
            stamp: 0,
            builtins: 0,
            hits: 0,
            value: value.clone(),
        };
        remember(self, at, new);
        Some(value)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn free_builtin_method(
        &mut self,
        code: &crate::CodeObject,
        uid: u64,
        pc: usize,
        name: u32,
        v: &Object,
        tag: u64,
        at: *mut Known,
    ) -> Option<Object> {
        let Object::Builtin(b) =
            crate::builtins::lookup_method(v, code.names.get(name as usize)?.as_str())?
        else {
            return None;
        };
        // (As the full handler's: a method dispatched by its name is so in
        // its bound form.)
        if !b.binds_instance
            || !(crate::native_call_ic_safe(b.name) || crate::builtin_method_via_call(b.name))
        {
            return None;
        }
        let value = Object::Builtin(b);
        let new = Known {
            code: uid,
            pc,
            space: tag,
            stamp: 0,
            builtins: 0,
            hits: 0,
            value: value.clone(),
        };
        remember(self, at, new);
        Some(value)
    }

    /// Store the value at `v` in the attribute of `on` that the `STORE_ATTR`
    /// at `pc` names, an instance's own that is there already: the value it
    /// replaces. `None`, with nothing done, for the full handler.
    #[inline]
    unsafe fn free_store_attr(
        &mut self,
        code: &crate::CodeObject,
        pc: usize,
        name: u32,
        on: &Object,
        v: *const Object,
    ) -> Option<Object> {
        use weavepy_compiler::InlineCache as IC;
        let Object::Instance(inst) = on else {
            return None;
        };
        let (key_idx, ver) = match code.caches.get(pc as u32) {
            IC::StoreAttrInstance { key_idx, ver } => (key_idx, ver),
            // (A plain store in the instance's dictionary: see
            // `specialized_store_attr`.)
            IC::StoreAttrNewKey { ver } => {
                if inst.cls_free().attr_version.peek() != ver
                    || crate::capi_watchers::dicts_active()
                {
                    return None;
                }
                let Object::Str(name) = crate::code_name_obj(code, name)? else {
                    return None;
                };
                // SAFETY: as below.
                unsafe {
                    if matches!(&*v, Object::BoundMethod(_)) {
                        crate::gc_trace::track(&*v);
                    }
                    return match inst.split_store(name, v.read()) {
                        Ok(old) => Some(old.unwrap_or(Object::Unbound)),
                        Err(back) => {
                            std::mem::forget(back);
                            None
                        }
                    };
                }
            }
            _ => return None,
        };
        if inst.cls_free().attr_version.peek() != ver || crate::capi_watchers::dicts_active() {
            return None;
        }
        let i = key_idx as usize;
        if !inst.attr_index_map(i, |k, _| self.cached_slot_name_matches(code, name, k))? {
            return None;
        }
        // SAFETY: the caller's: a live value, which moves away if this
        // stores it.
        unsafe {
            if matches!(&*v, Object::BoundMethod(_)) {
                crate::gc_trace::track(&*v);
            }
            match inst.attr_replace_index(i, v.read()) {
                Ok(old) => Some(old),
                Err(back) => {
                    std::mem::forget(back);
                    None
                }
            }
        }
    }
}

/// The tag bit of a built-in receiver's [`Known::space`]: no class's
/// version is as large.
const BUILTIN: u64 = 1 << 63;

/// The stamp of a dictionary that other threads may be changing: a stale one
/// tells of it as it was a moment ago, which this thread may still see.
#[inline(always)]
fn stamp(d: &Rc<crate::sync::RefCell<crate::object::DictData>>) -> u64 {
    // SAFETY: a live dictionary's.
    unsafe { crate::object::DictData::stamp_shared(d.as_ptr()) }
}

/// Whether `inst`'s own attributes hide the class's `co_names[name]`, or
/// can't be told.
#[inline]
fn hides(inst: &crate::types::PyInstance, code: &crate::CodeObject, name: u32) -> bool {
    let Some(key) = crate::code_name_key(code, name) else {
        return true;
    };
    match inst.dict.published() {
        Some(d) => d.try_borrow().map_or(true, |d| d.contains_key(&key)),
        None => match inst.dict.split_cell().try_borrow() {
            Ok(s) if inst.dict.moved_from(&s) => {
                drop(s);
                hides(inst, code, name)
            }
            Ok(s) if s.is_empty() => false,
            Ok(s) => match crate::code_name_obj(code, name) {
                Some(Object::Str(n)) => s.position_hashed(n, key.hash).is_some(),
                _ => true,
            },
            Err(_) => true,
        },
    }
}
