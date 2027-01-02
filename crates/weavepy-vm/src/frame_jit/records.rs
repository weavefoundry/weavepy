//! The call protocol between compiled functions: a per-thread stack of
//! records, one a nesting level.
//!
//! A record is what a direct call's callee runs on: its [`State`], which
//! compiled code gets a pointer to, and a parked activation slot
//! ([`crate::InlineAct`]) whose frame has its locals and operand stack. A
//! record keeps both between calls, so most of what a callee needs is
//! already in place: the state's per-thread fields, the frame's address and
//! its buffers' addresses. A call fills in what differs: the arguments move
//! into the locals, the frame takes its code and namespaces (uncounted, the
//! function holds them), and the record notes the call.
//!
//! What only matters if something looks stays undone until something does.
//! The function stays in its slot on the caller's stack, which also holds
//! the callee's handles; the callee's code takes no count; the caller's pc
//! and depth stay unsynced; nothing is on the switch, the pending list or
//! the spine. [`commit`] does all of it, from [`super::register_lazy`], when
//! a helper needs the core loop's view, a stack walk or a newer activation
//! comes along (`Interpreter::settle_lazy`). The activation slot then leaves
//! with the switch, and the record takes another for its next call. A
//! reassigned `__code__` settles first, so the frame's uncounted code can't
//! go away under it.
//!
//! Compiled code makes the common call in three steps, none of which needs
//! a frame of its own: [`h_direct_enter`] checks the callee (a compiled body
//! records its direct entry on its own code, so a call site caches nothing,
//! and any number of callees cost it the same) and binds it,
//! the code calls the callee's native code straight, and [`h_direct_leave`]
//! finishes a clean return, moving the result into the function's slot and
//! leaving the record as it found it. Both helpers are leaves on those
//! paths, ending in a tail call for anything else: a push and a pop of the
//! callee-saved registers would cost more than most of what they do.

use std::cell::Cell;

use crate::cells::Cells;
use crate::object::Object;
use crate::sync::Rc;
use crate::Interpreter;
use weavepy_compiler::CodeObject;

use super::{State, DIRECT_CALL_DEPTH};

/// The operator whose method a direct call runs (see
/// [`super::direct_call`]), as [`crate::MethodOp`] keeps it on an
/// activation the core loop finishes.
#[derive(Clone, Copy)]
pub(super) enum MethodOp<'a> {
    /// A `BINARY_OP`'s method that runs alone: the operator, whether
    /// augmented, and the left and right operands' classes.
    Binary(
        weavepy_compiler::BinOpKind,
        bool,
        &'a Rc<crate::types::TypeObject>,
        &'a Rc<crate::types::TypeObject>,
    ),
    /// A `COMPARE_OP`'s first method, the instruction's oparg: the
    /// operands wait under the call on the caller's stack.
    Compare(u32),
    /// A `GET_ITER`'s `__iter__`: its result must be an iterator.
    Iter,
    /// A `GET_AWAITABLE`'s `__await__`.
    Await,
    /// A `STORE_ATTR`'s setter or a `STORE_SUBSCR`'s `__setitem__`: its
    /// result is dropped.
    Store,
    /// A `TO_BOOL`'s `__bool__` (`true`: its `__len__`): its result becomes
    /// the truth.
    Truth(bool),
    /// A `CONTAINS_OP`'s `__contains__` (`true`: `not in`).
    Contains(bool),
    /// `len(obj)`'s `__len__`: its result becomes the length.
    Len,
    /// The method that an operator tries first on these operands: its
    /// `NotImplemented` goes on to the rest of the operator.
    Rest(
        crate::BinopRest,
        weavepy_compiler::BinOpKind,
        &'a Object,
        &'a Object,
    ),
    /// A `FORMAT_VALUE`'s `__format__`: its result must be a string.
    Format,
    /// `str(obj)`'s `__str__`: its result must be a string.
    Str,
    /// `repr(obj)`'s `__repr__`: its result must be a string.
    Repr,
    /// `hash(obj)`'s `__hash__`: its result must be an integer.
    Hash,
    /// `hasattr(obj, name)`'s `__getattr__`: any result is `True`, an
    /// `AttributeError` `False`.
    HasAttr,
    /// `getattr(obj, name, default)`'s `__getattr__`: an `AttributeError`
    /// is the default.
    GetAttrOr(&'a Object),
    /// `getattr(obj, name)`'s getter, `__get__` or `__getattr__`: an
    /// `AttributeError` takes the object and the name.
    GetAttr(&'a Object, &'a crate::shared_value::SharedStr),
    /// A method load's descriptor `__get__` (`obj.attr(...)`): its result
    /// takes an empty self slot above it.
    Method,
    /// A `FOR_ITER`'s `map` callback: a `StopIteration` it raises ends the
    /// loop.
    ForIter,
    /// A `FOR_ITER`'s `filter` (`true`) or `filterfalse` callback, the item
    /// it was called on waiting under the call: the item is the loop's if
    /// the result's truth is this. A `StopIteration` it raises ends the
    /// loop.
    ForIterIf(bool),
    /// A `FOR_ITER`'s callback under adapters that make the loop's item of
    /// its result (see `super::for_iter_over_call`), this many items that
    /// `zip`s took first waiting under the call.
    ForIterOver(u8),
    /// A `FOR_ITER`'s call of the key function of the `groupby` whose group
    /// the loop is over, the value it's asked of under the call (see
    /// `super::for_iter_group_call`).
    ForIterKey,
    /// A `FOR_ITER`'s callback of the `map` that another adapter's callback
    /// takes its items from: the result waits ahead of that adapter's
    /// source, and the instruction runs again (see `super::callback_source`).
    ForIterAhead,
    /// A property's setter called for `object.__setattr__(obj, name,
    /// value)`: the call's result is `None` whatever the setter returns.
    Nothing,
}

impl MethodOp<'_> {
    /// The operator as an activation keeps it.
    pub(super) fn owned(self) -> crate::MethodOp {
        match self {
            MethodOp::Binary(op, inplace, l, r) => {
                crate::MethodOp::Binary(op, inplace, l.clone(), r.clone())
            }
            MethodOp::Compare(arg) => crate::MethodOp::Compare(arg),
            MethodOp::Iter => crate::MethodOp::Iter,
            MethodOp::Await => crate::MethodOp::Await,
            MethodOp::Store => crate::MethodOp::Store,
            MethodOp::Truth(from_len) => crate::MethodOp::Truth(from_len),
            MethodOp::Contains(invert) => crate::MethodOp::Contains(invert),
            MethodOp::Len => crate::MethodOp::Len,
            MethodOp::Rest(kind, op, a, b) => crate::MethodOp::Rest(kind, op, a.clone(), b.clone()),
            MethodOp::Format => crate::MethodOp::Format,
            MethodOp::Str => crate::MethodOp::Str,
            MethodOp::Repr => crate::MethodOp::Repr,
            MethodOp::Hash => crate::MethodOp::Hash,
            MethodOp::HasAttr => crate::MethodOp::HasAttr,
            MethodOp::GetAttrOr(d) => crate::MethodOp::GetAttrOr(d.clone()),
            MethodOp::GetAttr(obj, name) => crate::MethodOp::GetAttr(obj.clone(), name.clone()),
            MethodOp::Method => crate::MethodOp::Method,
            MethodOp::ForIter => crate::MethodOp::ForIter,
            MethodOp::ForIterIf(want) => crate::MethodOp::ForIterIf(want),
            MethodOp::ForIterOver(n) => crate::MethodOp::ForIterOver(n),
            MethodOp::ForIterKey => crate::MethodOp::ForIterKey,
            MethodOp::ForIterAhead => crate::MethodOp::ForIterAhead,
            MethodOp::Nothing => crate::MethodOp::Nothing,
        }
    }
}

/// A direct call's operator, if it is one's method.
pub(super) type Op<'a> = Option<MethodOp<'a>>;

/// One nesting level of direct calls (see the module docs). The state comes
/// first: a callee's state pointer is its record's.
#[repr(C)]
pub(crate) struct DirectRec {
    pub(super) st: State,
    /// The parked slot's frame and locals vector (`st.lazy` is the slot).
    frame: *mut crate::Frame,
    locals: *mut Vec<Object>,
    /// The count of the handle on the locals (see `Frame::locals`).
    locals_count: *const std::sync::atomic::AtomicUsize,
    /// The slots the locals and the operand stack each have room for.
    room: u32,
    /// A return has more to do: cells of its own, a pending `lru_cache`
    /// store.
    extra: bool,
    /// The running call's pc and its operands' start on the caller's stack.
    call: CallAt,
    /// The caller's state.
    caller: *mut State,
    /// `Interpreter::lazy_top` when the call began.
    outer: usize,
    /// `Interpreter::exc_info_len` when the call began.
    exc_depth: usize,
    /// The cells of a function without any.
    no_cells: std::mem::ManuallyDrop<Cells>,
}

/// A `CALL`'s pc, its operands' start on the stack and its argument count,
/// in one word (a constant of the compiled code).
#[derive(Clone, Copy, Default)]
#[repr(transparent)]
pub(super) struct CallAt(u64);

impl CallAt {
    /// `last` is the instruction before, if the caller's state doesn't
    /// have it.
    #[inline(always)]
    pub(super) fn new(pc: usize, start: usize, argc: usize, last: Option<usize>) -> Self {
        debug_assert!(pc < 1 << 13 && start < 1 << 18);
        let last = last.map_or(0, |l| l as u64 + 1);
        CallAt(pc as u64 | last << 13 | (start as u64) << 26 | (argc as u64) << 44)
    }

    #[inline(always)]
    pub(super) fn bits(self) -> i64 {
        self.0 as i64
    }

    #[inline(always)]
    fn pc(self) -> u32 {
        (self.0 & 0x1fff) as u32
    }

    #[inline(always)]
    fn start(self) -> usize {
        (self.0 >> 26 & 0x3_ffff) as usize
    }

    /// The instruction before, if the caller's state doesn't have it.
    #[inline(always)]
    fn last(self) -> Option<usize> {
        match self.0 >> 13 & 0x1fff {
            0 => None,
            l => Some(l as usize - 1),
        }
    }

    #[inline(always)]
    fn argc(self) -> usize {
        (self.0 >> 44) as usize
    }
}

/// A thread's records: one per [`DIRECT_CALL_DEPTH`] level, and one more
/// that never has a slot (so that a full stack's top reads as a record
/// without one).
pub(crate) struct DirectRecs {
    base: *mut DirectRec,
    /// The next level's record.
    top: Cell<*mut DirectRec>,
}

// SAFETY: an interpreter moves to another thread only while idle, when every
// record rests with a parked slot (see `InlineAct`'s `Send`), and `sync`
// rewrites the thread's own addresses before the records are used again.
unsafe impl Send for DirectRecs {}

const RECS: usize = DIRECT_CALL_DEPTH as usize + 1;

/// A dropped interpreter's records, at rest (see [`SPARE_RECS`]).
struct SpareRecs(*mut DirectRec);

// SAFETY: records at rest, which nothing else points at, handed to the
// next interpreter whole (see `DirectRecs`' `Send`).
unsafe impl Send for SpareRecs {}

/// Records of interpreters that went (a finished thread's fork), for the
/// next interpreter (the next thread's) to take as they are, parked slots
/// and all, instead of building its own: [`DirectRecs::sync`] points them
/// at their new interpreter before they're used.
static SPARE_RECS: parking_lot::Mutex<Vec<SpareRecs>> = parking_lot::const_mutex(Vec::new());

/// At most this many spare records are kept.
const SPARE_RECS_MAX: usize = 8;

impl DirectRecs {
    pub(crate) fn new() -> Self {
        // (`try_lock`: a `fork(2)` child may have inherited the lock held.)
        if let Some(SpareRecs(base)) = SPARE_RECS.try_lock().and_then(|mut v| v.pop()) {
            return DirectRecs {
                base,
                top: Cell::new(base),
            };
        }
        let recs: Box<[DirectRec]> = (0..RECS)
            .map(|_| DirectRec {
                st: State {
                    locals: std::ptr::null_mut(),
                    stack: std::ptr::null_mut(),
                    len: 0,
                    cap: 0,
                    pc: 0,
                    last: usize::MAX,
                    countdown: std::ptr::null_mut(),
                    snap_gen: 0,
                    maybe_dead: std::ptr::null(),
                    interp: std::ptr::null(),
                    out: 0,
                    depth_cell: std::ptr::null(),
                    err: None,
                    frame: std::ptr::null_mut(),
                    sw: std::ptr::null_mut(),
                    gen_depth: 0,
                    direct: true,
                    gen_lazy: false,
                    gen_step: false,
                    lazy: std::ptr::null_mut(),
                    lazy_depth: 0,
                    lazy_last: std::ptr::null_mut(),
                    inl_call: std::ptr::null(),
                    inl_gone: false,
                    no_direct: false,
                    in_rec: true,
                    at_start: 1,
                    clean: true,
                    wait_pc: usize::MAX,
                    wait_pending: None,
                    outer_lazy: 0,
                    fold: std::ptr::null(),
                    caught: false,
                    tried: 0,
                },
                frame: std::ptr::null_mut(),
                locals: std::ptr::null_mut(),
                locals_count: std::ptr::null(),
                room: 0,
                extra: false,
                call: CallAt::default(),
                caller: std::ptr::null_mut(),
                outer: 0,
                exc_depth: 0,
                no_cells: std::mem::ManuallyDrop::new(Cells::none().borrowed()),
            })
            .collect();
        let base: *mut DirectRec = Box::into_raw(recs).cast();
        DirectRecs {
            base,
            top: Cell::new(base),
        }
    }

    /// The next level's record.
    #[inline(always)]
    pub(crate) fn top(&self) -> *mut DirectRec {
        self.top.get()
    }

    /// Make `top` the next level's record.
    #[inline(always)]
    pub(crate) fn set_top(&self, top: *mut DirectRec) {
        self.top.set(top);
    }

    /// Whether `top` is past the last level.
    #[inline(always)]
    pub(crate) fn full_at(&self, top: *mut DirectRec) -> bool {
        // SAFETY: within the allocation.
        std::ptr::eq(top, unsafe { self.base.add(DIRECT_CALL_DEPTH as usize) })
    }

    /// Whether every level is taken.
    #[inline(always)]
    pub(crate) fn full(&self) -> bool {
        self.full_at(self.top.get())
    }

    /// Point the records' states at this thread's interpreter and cells
    /// (when a burst starts: the interpreter may have moved since the last).
    #[inline]
    pub(crate) fn sync(
        &mut self,
        interp: *const Interpreter,
        countdown: *mut u32,
        maybe_dead: *const Cell<bool>,
        depth_cell: *const Cell<usize>,
    ) {
        // SAFETY: the first record is within the allocation.
        let first = unsafe { &(*self.base).st };
        if std::ptr::eq(first.interp, interp)
            && std::ptr::eq(first.maybe_dead, maybe_dead)
            && std::ptr::eq(first.depth_cell, depth_cell)
        {
            return;
        }
        for k in 0..RECS {
            // SAFETY: within the allocation; nothing runs on them.
            let st = unsafe { &mut (*self.base.add(k)).st };
            st.interp = interp;
            st.countdown = countdown;
            st.maybe_dead = maybe_dead;
            st.depth_cell = depth_cell;
        }
    }
}

impl Drop for DirectRecs {
    fn drop(&mut self) {
        if std::ptr::eq(self.top.get(), self.base) {
            if let Some(mut spare) = SPARE_RECS.try_lock() {
                if spare.len() < SPARE_RECS_MAX {
                    spare.push(SpareRecs(self.base));
                    return;
                }
            }
        }
        // SAFETY: the allocation `new` made; a record at rest owns its
        // parked slot.
        unsafe {
            let recs = Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.base, RECS));
            for rec in &*recs {
                if !rec.st.lazy.is_null() {
                    // (The locals' values went at the last return.)
                    (*rec.locals).set_len(0);
                    drop(Box::from_raw(rec.st.lazy));
                }
            }
        }
    }
}

impl DirectRec {
    /// Give the record a parked slot (it has none at first, or once its
    /// last one left with the switch).
    ///
    /// # Safety
    ///
    /// The record is at rest, without a slot.
    #[cold]
    #[inline(never)]
    unsafe fn take_slot(&mut self, interp: &mut Interpreter) {
        let mut act = interp.inline_slot();
        // SAFETY: the slot's own frame; a parked one holds nothing of these.
        unsafe {
            let fr: &mut crate::Frame = &mut act.frame;
            self.frame = fr;
            self.locals = fr.locals.storage();
            self.locals_count = crate::rc::strong_word(Rc::as_ptr(fr.locals.shared()));
            self.st.frame = fr;
            self.st.lazy = Box::into_raw(act);
            self.st.clean = true;
            self.note_buffers();
        }
    }

    /// Note where the slot's buffers are, and how much they hold.
    ///
    /// # Safety
    ///
    /// The record has a slot.
    #[inline]
    unsafe fn note_buffers(&mut self) {
        // SAFETY: the caller's contract.
        unsafe {
            let locals = &mut *self.locals;
            let stack = &mut (*self.frame).stack;
            self.st.locals = locals.as_mut_ptr();
            self.st.stack = stack.as_mut_ptr();
            self.st.cap = stack.capacity();
            self.room = locals.capacity().min(stack.capacity()) as u32;
        }
    }

    /// Make room for `room` locals and stack slots.
    ///
    /// # Safety
    ///
    /// The record has a slot, its locals and stack empty.
    #[cold]
    #[inline(never)]
    unsafe fn grow(&mut self, room: usize) {
        // SAFETY: the caller's contract.
        unsafe {
            (*self.locals).reserve(room);
            (*self.frame).stack.reserve(room);
            self.note_buffers();
        }
    }

    /// The call's fields every call writes (the arguments bound and the
    /// frame's handles written), and the record made the thread's innermost
    /// lazily running one.
    ///
    /// # Safety
    ///
    /// The record has a slot; `st` is the caller's live state.
    #[inline(always)]
    unsafe fn arm(&mut self, st: *mut State, call: CallAt, interp: &Interpreter) {
        // SAFETY: the caller's contract.
        unsafe {
            self.call = call;
            self.caller = st;
            self.exc_depth = interp.exc_info_len();
            self.st.sw = (*st).sw;
            self.st.snap_gen = (*st).snap_gen;
            self.st.len = 0;
            self.st.pc = 0;
            self.st.last = usize::MAX;
            self.outer = interp.lazy_top.get();
            self.st.outer_lazy = self.outer;
            interp
                .lazy_top
                .set(std::ptr::from_mut(&mut self.st) as usize);
        }
    }

    /// The call's frame takes the function's handles, uncounted.
    ///
    /// # Safety
    ///
    /// The record has a slot; the frame's fields are stale.
    #[inline(always)]
    unsafe fn write_handles(
        &mut self,
        fp: *const crate::object::PyFunction,
        code_rc: &Rc<CodeObject>,
    ) {
        // SAFETY: the caller's contract; the function outlives the call.
        unsafe {
            let fr = &mut *self.frame;
            std::ptr::write(&raw mut fr.code, crate::borrowed_rc(code_rc));
            std::ptr::write(&raw mut fr.globals, crate::borrowed_rc(&(*fp).globals));
            std::ptr::write(&raw mut fr.builtins, crate::borrowed_rc(&(*fp).builtins));
            fr.pc = 0;
        }
    }
}

/// What [`h_direct_enter`] needs of a callee whose code has a direct entry
/// (`JitHint::set_direct`): the parameters arguments bind to, the locals to
/// bind, the record's room it takes and whether it reads its function's
/// closure, packed in a word.
#[derive(Clone, Copy)]
struct Shape(u32);

impl Shape {
    const CLOSURE: u32 = 1 << 31;
    /// The code takes `*args`, `**kwargs` or both: its locals after its
    /// parameters are the tuple of the surplus and an empty dictionary, as
    /// the code has them.
    const STARS: u32 = 1 << 17;
    /// The code has keyword-only parameters, whose locals follow the
    /// positional ones'.
    const KWONLY: u32 = 1 << 30;

    #[inline(always)]
    fn params(self) -> usize {
        (self.0 & 0xf) as usize
    }

    #[inline(always)]
    fn room(self) -> u32 {
        self.0 >> 4 & 0x1fff
    }

    #[inline(always)]
    fn total(self) -> usize {
        (self.0 >> 18 & 0xfff) as usize
    }

    #[inline(always)]
    fn closure(self) -> bool {
        self.0 & Self::CLOSURE != 0
    }

    #[inline(always)]
    fn stars(self) -> bool {
        self.0 & Self::STARS != 0
    }

    /// How many keyword-only parameters `code`, whose shape this is, has.
    #[inline(always)]
    fn kwonly(self, code: &CodeObject) -> usize {
        if self.0 & Self::KWONLY != 0 {
            code.kwonly_count as usize
        } else {
            0
        }
    }
}

/// Whether a direct call may take `f`'s defaults for all of the
/// keyword-only parameters of `code`, its code, from where they stand:
/// each has one, in the parameters' order, and nothing replaced them.
#[inline]
fn kwonly_defaults_stand(f: &crate::object::PyFunction, code: &CodeObject) -> bool {
    crate::sync::release_gates() & crate::sync::RELEASE_OBSERVER_GATES == 0
        && !f.defaults_maybe_overridden()
        && Interpreter::kwonly_aligned(f, code)
}

/// Write another reference to the default `d` at `dst`. `shared`: another
/// thread may count references to it at the same time.
///
/// # Safety
///
/// `dst` is a slot whose old contents need no drop.
#[inline(always)]
unsafe fn copy_default(d: *const Object, dst: *mut Object, shared: bool) {
    // SAFETY: the caller's contract; the count taken is the copy's.
    unsafe {
        // While the gates are off this thread alone updates counts; with
        // counts shared, a locked update.
        if let Some(word) = (*d).strong_word() {
            let w = &*word;
            if shared {
                w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                w.store(
                    w.load(std::sync::atomic::Ordering::Relaxed) + 1,
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
        }
        let (a, b) = (d.cast::<u64>(), dst.cast::<u64>());
        let (x, y) = (a.read(), a.add(1).read());
        b.write(x);
        b.add(1).write(y);
    }
}

/// Whether a direct call binds `code`'s parameters itself: any but more
/// keyword-only ones than a call site's keywords can name.
#[inline]
fn binds_in_place(code: &CodeObject) -> bool {
    code.kwonly_count == 0 || code.arg_count + code.kwonly_count <= 15
}

/// The most arguments [`h_direct_enter`] moves.
const FAST_ARGS: usize = 8;

/// Record `code`'s direct entry (`native`, its body) if a call of it binds
/// its arguments in place (a `*args` tuple and a `**kwargs` dictionary are
/// all it allocates, see [`binds_in_place`]) and runs the body whole from
/// its start, and it's past the warm-up hooks only the general path runs
/// (see [`enter`]). `packed` is the binding of [`super::direct_body`].
#[inline(never)]
pub(super) fn note_direct(code: &CodeObject, native: &super::Native, packed: usize) {
    let hint = &code.jit_hint;
    let nlocals = code.varnames.len();
    let room = nlocals.max(native.need);
    if !binds_in_place(code)
        || !native.chunks.is_empty()
        || !native.enters_at(0)
        || native.nlocals != nlocals
        || (code.arg_count as usize) > FAST_ARGS
        || room > 0x1fff
        || nlocals > 0xfff
        || hint.lean_entries() <= crate::tier2::LEAN_WARM_COMPILE_THRESHOLD_CAP
        || crate::tier2_takes_calls(code)
    {
        return;
    }
    let closure = packed & super::CELLS_BIT as usize != 0;
    let shape = code.arg_count
        | (room as u32) << 4
        | (nlocals as u32) << 18
        | if closure { Shape::CLOSURE } else { 0 }
        | if code.has_varargs || code.has_varkeywords {
            Shape::STARS
        } else {
            0
        }
        | if code.kwonly_count != 0 {
            Shape::KWONLY
        } else {
            0
        };
    hint.set_direct(native.func as usize, shape);
}

/// A later compile of `code` (`native`, see `Slot::rewarm`) takes over the
/// code's direct entry, if it has one and the compile can serve it (the
/// earlier compile's stays good otherwise).
pub(super) fn renote_direct(code: &CodeObject, native: &super::Native) {
    let hint = &code.jit_hint;
    let nlocals = code.varnames.len();
    let room = nlocals.max(native.need);
    if hint.direct_entry() == 0
        || !native.chunks.is_empty()
        || !native.enters_at(0)
        || native.nlocals != nlocals
        || room > 0x1fff
    {
        return;
    }
    let shape = hint.direct_shape() & !(0x1fff << 4) | (room as u32) << 4;
    hint.set_direct(native.func as usize, shape);
}

/// Move `n` (at most [`FAST_ARGS`]) values, without a call to `memcpy`.
///
/// # Safety
///
/// `src` holds `n` values the caller forgets, and `dst` has room for them.
#[inline(always)]
unsafe fn move_args(src: *const Object, dst: *mut Object, n: usize) {
    // SAFETY: the caller's contract. (The nesting keeps this a chain of
    // compares: the compiler makes a call of a plain loop.)
    unsafe {
        macro_rules! step {
            ($k:expr, $rest:block) => {
                if n > $k {
                    let (a, b) = (src.add($k).cast::<u64>(), dst.add($k).cast::<u64>());
                    let (x, y) = (a.read(), a.add(1).read());
                    b.write(x);
                    b.add(1).write(y);
                    $rest
                }
            };
        }
        step!(0, {
            step!(1, {
                step!(2, {
                    step!(3, {
                        step!(4, {
                            step!(5, {
                                step!(6, {
                                    step!(7, {});
                                });
                            });
                        });
                    });
                });
            });
        });
    }
}

/// What [`h_direct_enter`] gives compiled code, in two registers: the
/// callee's state (null: nothing done), and the native code to call with it.
#[repr(C)]
pub(super) struct Entered {
    st: *mut State,
    entry: usize,
}

impl Entered {
    /// Whether there's a callee to run.
    #[inline(always)]
    pub(super) fn is_some(&self) -> bool {
        !self.st.is_null()
    }
}

const NOT_ENTERED: Entered = Entered {
    st: std::ptr::null_mut(),
    entry: 0,
};

/// [`ctor_enter`]'s state word for a construction it finished itself
/// (see [`CTOR_DONE`]).
pub(super) const CTOR_DONE_ST: usize = 1;

/// [`ctor_enter`] built the instance itself: it's in the class's slot, the
/// call's operands gone, as a direct call's clean return leaves its
/// result (status `0`), with nothing to run.
const CTOR_DONE: Entered = Entered {
    st: CTOR_DONE_ST as *mut State,
    entry: 0,
};

/// A `CALL`'s callee entered from compiled code, the function at `slot` on
/// the stack and `call` the `CALL`'s own: its arguments bound and its record
/// armed, for the code to call the native code and pass the status to
/// [`h_direct_leave`]. Null touched nothing (the code then goes on to the
/// general paths, which settle anything this doesn't).
///
/// # Safety
///
/// `st` is the running code's live state, whose stack holds the `CALL`'s
/// operands from `slot` on.
pub(super) unsafe extern "C" fn h_direct_enter(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
) -> Entered {
    // SAFETY: the caller's contract.
    unsafe { enter_fast(st, slot, call) }
}

/// [`h_direct_enter`]'s body, for it and for an inlined body's call (see
/// [`super::inline::h_inline_enter`]).
///
/// # Safety
///
/// As `h_direct_enter`'s.
#[inline(always)]
pub(super) unsafe fn enter_fast(st: *mut State, slot: *mut Object, call: CallAt) -> Entered {
    // SAFETY: the caller's contract.
    unsafe {
        let s = &*st;
        let Object::Function(f) = &*slot else {
            return NOT_ENTERED;
        };
        let fp = Rc::as_ptr(f);
        let code_rc: &Rc<CodeObject> = &*(*fp).code.as_ptr();
        let entry = code_rc.jit_hint.direct_entry();
        if entry == 0 {
            return NOT_ENTERED;
        }
        let shape = Shape(code_rc.jit_hint.direct_shape());
        let interp = &*s.interp;
        let rec = &mut *interp.recs.top();
        // (A full stack's top has no slot.)
        if rec.st.lazy.is_null()
            || s.no_direct
            || rec.room < shape.room()
            || crate::hot_gates::loop_gen() != s.snap_gen
        {
            return NOT_ENTERED;
        }
        let dc = &*s.depth_cell;
        let depth = dc.get() + 1;
        if depth > crate::recursion::recursion_limit() {
            return NOT_ENTERED;
        }
        let has_self = !matches!(&*slot.add(1), Object::Unbound);
        let n = call.argc() + usize::from(has_self);
        if n != shape.params() || shape.0 & (Shape::CLOSURE | Shape::STARS | Shape::KWONLY) != 0 {
            return enter_more(st, slot, call, entry);
        }
        // Committed. (The native code's entry marks the other locals unbound
        // before anything can see them.)
        dc.set(depth);
        move_args(slot.add(2 - usize::from(has_self)), rec.st.locals, n);
        (*rec.locals).set_len(shape.total());
        rec.write_handles(fp, code_rc);
        std::ptr::write(&raw mut (*rec.frame).cells, rec.no_cells.borrowed());
        rec.arm(st, call, interp);
        interp.recs.set_top(std::ptr::from_mut(rec).add(1));
        Entered {
            st: &raw mut rec.st,
            entry,
        }
    }
}

/// [`h_direct_enter`] as compiled code calls it on Windows, whose C convention
/// returns [`Entered`] through a hidden pointer rather than in two registers
/// (see [`ENTER_CONV`]).
///
/// # Safety
///
/// As `h_direct_enter`'s.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) unsafe extern "sysv64" fn h_direct_enter_regs(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
) -> Entered {
    // (Called through a pointer: its body here could overwrite `xmm6` to
    // `xmm15`, which a System V function may and compiled code's caller
    // counts on.)
    let enter = std::hint::black_box(h_direct_enter as unsafe extern "C" fn(_, _, _) -> _);
    // SAFETY: per the caller.
    unsafe { enter(st, slot, call) }
}

/// [`h_direct_enter`] as compiled code calls it: this convention's C
/// functions return [`Entered`] in two registers.
#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(super) use h_direct_enter as h_direct_enter_regs;

/// The convention compiled code calls [`h_direct_enter_regs`] with (`None`:
/// its own).
pub(super) const ENTER_CONV: Option<weavepy_codegen::CallConv> =
    if cfg!(all(windows, target_arch = "x86_64")) {
        Some(weavepy_codegen::CallConv::SystemV)
    } else {
        None
    };

/// [`h_direct_enter`] for a callee `entry` with defaults to take, a closure
/// to read, keyword-only parameters, or a `*args` tuple or a `**kwargs` dictionary to make, or with
/// the wrong number of arguments, the other checks passed.
///
/// # Safety
///
/// As `h_direct_enter`'s, with a function at `slot`.
#[inline(never)]
unsafe extern "C" fn enter_more(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
    entry: usize,
) -> Entered {
    // SAFETY: the caller's contract.
    unsafe {
        let s = &*st;
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let fp = Rc::as_ptr(f);
        let code_rc: &Rc<CodeObject> = &*(*fp).code.as_ptr();
        let shape = Shape(code_rc.jit_hint.direct_shape());
        let has_self = !matches!(&*slot.add(1), Object::Unbound);
        let n = call.argc() + usize::from(has_self);
        let interp = &*s.interp;
        let rec = &mut *interp.recs.top();
        let params = shape.params();
        let varargs = shape.stars() && code_rc.has_varargs;
        if n > params && !varargs {
            return NOT_ENTERED;
        }
        let missing = params.saturating_sub(n);
        let defaults = &(*fp).defaults;
        if missing != 0
            && (crate::sync::release_gates() & crate::sync::RELEASE_OBSERVER_GATES != 0
                || defaults.len() < missing
                || (*fp).defaults_maybe_overridden())
        {
            return NOT_ENTERED;
        }
        let kwonly = shape.kwonly(code_rc);
        if kwonly != 0 && !kwonly_defaults_stand(&*fp, code_rc) {
            return NOT_ENTERED;
        }
        // (A callee with cells of its own makes them fresh below, its
        // closure's after them: see `crate::fresh_cells`.)
        let owns = shape.closure() && !code_rc.cellvars.is_empty();
        let cells = if owns || !shape.closure() {
            rec.no_cells.borrowed()
        } else {
            match (*fp).closure.cells(code_rc.freevars.len()) {
                Some(cells) => cells.borrowed(),
                None => return NOT_ENTERED,
            }
        };
        let cells = std::mem::ManuallyDrop::new(cells);
        // Committed.
        let dc = &*s.depth_cell;
        dc.set(dc.get() + 1);
        let dst = rec.st.locals;
        let src = slot.add(2 - usize::from(has_self));
        move_args(src, dst, n.min(params));
        let shared = crate::sync::release_gates() != 0;
        if kwonly != 0 {
            for (k, (_, d)) in (*fp).kw_defaults.iter().enumerate().take(kwonly) {
                copy_default(d, dst.add(params + k), shared);
            }
        }
        if shape.stars() {
            let mut at = params + kwonly;
            // (The surplus moves into the tuple.)
            if varargs {
                let star = if n > params {
                    Object::Tuple(crate::tuple_storage::TupleStorage::from_moved_raw(
                        src.add(params),
                        n - params,
                    ))
                } else {
                    Object::new_tuple(Vec::new())
                };
                dst.add(at).write(star);
                at += 1;
            }
            if code_rc.has_varkeywords {
                dst.add(at).write(interp.spare_or_empty_varkw(code_rc));
            }
        }
        if missing != 0 {
            let defaults = defaults.as_ptr().add(defaults.len() - missing);
            for k in 0..missing {
                copy_default(defaults.add(k), dst.add(n + k), shared);
            }
        }
        (*rec.locals).set_len(shape.total());
        rec.write_handles(fp, code_rc);
        if owns {
            // Its parameters that are cells move into them, and the return
            // releases them (see `DirectRec::finish_extra`), as `enter`
            // binds such a callee.
            (*rec.st.lazy).owns_cells = true;
            rec.extra = true;
            rec.st.clean = false;
            let fresh = crate::fresh_cells(&interp.spare_cells, &*fp, code_rc, &mut *rec.locals);
            std::ptr::write(&raw mut (*rec.frame).cells, fresh);
        } else {
            std::ptr::write(
                &raw mut (*rec.frame).cells,
                std::mem::ManuallyDrop::into_inner(cells),
            );
        }
        rec.arm(st, call, interp);
        interp.recs.set_top(std::ptr::from_mut(rec).add(1));
        Entered {
            st: &raw mut rec.st,
            entry,
        }
    }
}

/// [`h_direct_enter`] for a `CALL_KW` of `code` (the function at `slot`,
/// `call`'s argument count the operands above the self slot: the
/// positional arguments, the keyword values and the names tuple): the
/// keywords bound through the site's verified `CallPyKwNames` permutation
/// (see [`super::direct_call_kw`], which verifies it and fills the site's
/// slot), each straight to its parameter's local or into the callee's
/// `**kwargs` dictionary. Null touched nothing.
///
/// # Safety
///
/// As `h_direct_enter`'s; `code` is the running code, `call` one of its
/// `CALL_KW`s.
pub(super) unsafe extern "C" fn h_direct_enter_kw(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
    code: *const CodeObject,
) -> Entered {
    // SAFETY: the caller's contract.
    unsafe {
        let s = &*st;
        // (A bound method, or an instance whose class has a Python
        // `__call__`, calls as its function does, its receiver the self.)
        if matches!(&*slot, Object::BoundMethod(_) | Object::Instance(_)) {
            super::h_unpack_callee(slot);
        }
        let Object::Function(f) = &*slot else {
            return NOT_ENTERED;
        };
        let fp = Rc::as_ptr(f);
        let code_rc: &Rc<CodeObject> = &*(*fp).code.as_ptr();
        let entry = code_rc.jit_hint.direct_entry();
        if entry == 0 {
            return NOT_ENTERED;
        }
        let shape = Shape(code_rc.jit_hint.direct_shape());
        let interp = &*s.interp;
        let rec = &mut *interp.recs.top();
        if rec.st.lazy.is_null()
            || s.no_direct
            || rec.room < shape.room()
            || crate::hot_gates::loop_gen() != s.snap_gen
        {
            return NOT_ENTERED;
        }
        let dc = &*s.depth_cell;
        let depth = dc.get() + 1;
        if depth > crate::recursion::recursion_limit() {
            return NOT_ENTERED;
        }
        let pc = call.pc() as usize;
        let code: &CodeObject = &*code;
        let Some((ca, ck, perm, func_id)) = code.caches.get(pc as u32).kw_names() else {
            return NOT_ENTERED;
        };
        let kwc = ck as usize;
        let has_self = !matches!(&*slot.add(1), Object::Unbound);
        // (The names tuple is the last operand.)
        let Some(argc) = call.argc().checked_sub(kwc + 1) else {
            return NOT_ENTERED;
        };
        let n = argc + usize::from(has_self);
        let Object::Tuple(names) = &*slot.add(2 + argc + kwc) else {
            return NOT_ENTERED;
        };
        if ca as usize != n
            || names.len() != kwc
            || (*fp).defaults_maybe_overridden()
            || crate::sync::release_gates() & crate::sync::RELEASE_OBSERVER_GATES != 0
        {
            return NOT_ENTERED;
        }
        // The binding verified for this function and code; another
        // function (a fresh one from the same `def`) has the site's names
        // verified against its own parameters first, as the slot's new
        // owner (see `super::direct_call_kw`).
        let own = crate::specialize::rc_id(f);
        let verified = own == func_id
            && crate::code_call_slot(code, pc)
                .and_then(|slot| {
                    slot.hit_kw(Rc::as_ptr(code_rc), crate::CallShape::kw_bind(perm, n))
                })
                .is_some();
        if !verified
            && crate::Interpreter::kw_names_bind_cached(code, pc, f, perm, names, n).is_none()
        {
            return NOT_ENTERED;
        }
        let params = shape.params();
        let kwonly = shape.kwonly(code_rc);
        let (varargs, varkw) = (
            shape.stars() && code_rc.has_varargs,
            shape.stars() && code_rc.has_varkeywords,
        );
        if n > params && !varargs {
            return NOT_ENTERED;
        }
        let direct = n.min(params);
        // Each keyword lands on a parameter no argument took, once, or in
        // the dictionary; the parameters left take defaults.
        let (mut named, mut collected) = (0u32, 0usize);
        for j in 0..kwc {
            let nibble = ((perm >> (4 * j)) & 0xF) as u32;
            if nibble == crate::specialize::KW_TO_VARKW {
                if !varkw {
                    return NOT_ENTERED;
                }
                collected += 1;
            } else if (nibble as usize) < direct
                || nibble as usize >= params + kwonly
                || named & (1 << nibble) != 0
            {
                return NOT_ENTERED;
            } else {
                named |= 1 << nibble;
            }
        }
        let defaults = &(*fp).defaults;
        for k in direct..params {
            if named & (1 << k) == 0 && params - k > defaults.len() {
                return NOT_ENTERED;
            }
        }
        if kwonly != 0
            && named >> params != (1 << kwonly) - 1
            && !Interpreter::kwonly_aligned(&*fp, code_rc)
        {
            return NOT_ENTERED;
        }
        // (A callee with cells of its own makes them fresh below, its
        // closure's after them, as `enter_more` does.)
        let owns = shape.closure() && !code_rc.cellvars.is_empty();
        let cells = if owns || !shape.closure() {
            rec.no_cells.borrowed()
        } else {
            match (*fp).closure.cells(code_rc.freevars.len()) {
                Some(cells) => cells.borrowed(),
                None => return NOT_ENTERED,
            }
        };
        let cells = std::mem::ManuallyDrop::new(cells);
        // Committed.
        dc.set(depth);
        let dst = rec.st.locals;
        let src = slot.add(2 - usize::from(has_self));
        move_args(src, dst, direct);
        let mut at = params + kwonly;
        // (The surplus moves into the tuple.)
        if varargs {
            let star = if n > params {
                Object::Tuple(crate::tuple_storage::TupleStorage::from_moved_raw(
                    src.add(params),
                    n - params,
                ))
            } else {
                Object::new_tuple(Vec::new())
            };
            dst.add(at).write(star);
            at += 1;
        }
        let shared = crate::sync::release_gates() != 0;
        for k in direct..params {
            if named & (1 << k) == 0 {
                let d = defaults.as_ptr().add(defaults.len() - (params - k));
                copy_default(d, dst.add(k), shared);
            }
        }
        if kwonly != 0 {
            for (k, (_, d)) in (*fp).kw_defaults.iter().enumerate().take(kwonly) {
                if named & (1 << (params + k)) == 0 {
                    copy_default(d, dst.add(params + k), shared);
                }
            }
        }
        let values = src.add(n);
        if varkw {
            let dict = interp.varkw_for(code_rc, collected);
            let Object::Dict(d) = &dict else {
                std::hint::unreachable_unchecked()
            };
            // (Fresh or the spare: nothing else borrows it. A call's
            // keyword names are distinct, so each is appended without a
            // probe.)
            let data = &mut *d.as_ptr();
            for j in 0..kwc {
                let nibble = ((perm >> (4 * j)) & 0xF) as u32;
                let v = values.add(j).read();
                if nibble == crate::specialize::KW_TO_VARKW {
                    let key = crate::object::DictKey(names[j].clone());
                    let hash = crate::dictmap::Probe::probe_hash(&key);
                    data.insert_unique_hashed(hash, key, v);
                } else {
                    dst.add(nibble as usize).write(v);
                }
            }
            dst.add(at).write(dict);
        } else {
            for j in 0..kwc {
                let nibble = ((perm >> (4 * j)) & 0xF) as u32;
                std::ptr::copy_nonoverlapping(values.add(j), dst.add(nibble as usize), 1);
            }
        }
        // (The names are the code's constant: never its last reference.)
        crate::drop_hot(values.add(kwc).read());
        (*rec.locals).set_len(shape.total());
        rec.write_handles(fp, code_rc);
        if owns {
            // (See `enter_more`: the return releases the cells.)
            (*rec.st.lazy).owns_cells = true;
            rec.extra = true;
            rec.st.clean = false;
            let fresh = crate::fresh_cells(&interp.spare_cells, &*fp, code_rc, &mut *rec.locals);
            std::ptr::write(&raw mut (*rec.frame).cells, fresh);
        } else {
            std::ptr::write(
                &raw mut (*rec.frame).cells,
                std::mem::ManuallyDrop::into_inner(cells),
            );
        }
        rec.arm(st, call, interp);
        interp.recs.set_top(std::ptr::from_mut(rec).add(1));
        Entered {
            st: &raw mut rec.st,
            entry,
        }
    }
}

/// [`h_direct_enter_kw`] as compiled code calls it on Windows (see
/// [`h_direct_enter_regs`]).
///
/// # Safety
///
/// As `h_direct_enter_kw`'s.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) unsafe extern "sysv64" fn h_direct_enter_kw_regs(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
    code: *const CodeObject,
) -> Entered {
    // (Called through a pointer: its body here could overwrite `xmm6` to
    // `xmm15`, which a System V function may and compiled code's caller
    // counts on.)
    let enter = std::hint::black_box(h_direct_enter_kw as unsafe extern "C" fn(_, _, _, _) -> _);
    // SAFETY: per the caller.
    unsafe { enter(st, slot, call, code) }
}

/// [`h_direct_enter_kw`] as compiled code calls it.
#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(super) use h_direct_enter_kw as h_direct_enter_kw_regs;

/// Whether [`h_direct_enter`] enters the function `fp` (running `code_rc`)
/// with `n` positional arguments, the instance among them: the checks it
/// and [`enter_more`] make before committing, made first.
///
/// # Safety
///
/// As `h_direct_enter`'s.
#[inline(always)]
unsafe fn direct_enters(
    s: &State,
    fp: *const crate::object::PyFunction,
    code_rc: &CodeObject,
    n: usize,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let shape = Shape(code_rc.jit_hint.direct_shape());
        let rec = &*(*s.interp).recs.top();
        if code_rc.jit_hint.direct_entry() == 0
            || rec.st.lazy.is_null()
            || s.no_direct
            || rec.room < shape.room()
            || crate::hot_gates::loop_gen() != s.snap_gen
            || (*s.depth_cell).get() + 1 > crate::recursion::recursion_limit()
        {
            return false;
        }
        let params = shape.params();
        if shape.kwonly(code_rc) != 0 && !kwonly_defaults_stand(&*fp, code_rc) {
            return false;
        }
        if n == params && !shape.closure() {
            return true;
        }
        let missing = params.saturating_sub(n);
        let defaults = &(*fp).defaults;
        (n <= params || shape.stars() && code_rc.has_varargs)
            && (missing == 0
                || (crate::sync::release_gates() & crate::sync::RELEASE_OBSERVER_GATES == 0
                    && defaults.len() >= missing
                    && !(*fp).defaults_maybe_overridden()))
            && (!shape.closure()
                || !code_rc.cellvars.is_empty()
                || (*fp).closure.cells(code_rc.freevars.len()).is_some())
    }
}

/// Whether a class whose plan is `plan` constructs through a framed
/// `__init__` (running `code`) that compiled code enters directly: no
/// Python `__new__`, a plain allocation, an `__init__` with neither a
/// store-only nor a leaf form (verdicts that never turn; an exception's
/// construction takes neither) and with a direct entry (see
/// [`ctor_enter`]).
#[inline]
fn ctor_framed(plan: &crate::types::InstancePlan, code: &CodeObject) -> bool {
    code.jit_hint.direct_entry() != 0
        && plan.user_new.is_none()
        && plan.abstract_error.is_none()
        && matches!(plan.native, crate::types::NativeKind::Plain)
        && (plan.seeds_exception_args
            || plan.store_init.load(std::sync::atomic::Ordering::Relaxed) == 2
                // (An `__init__` with `*args`, `**kwargs` or keyword-only
                // parameters runs as no leaf.)
                && (Interpreter::has_extended_params(code)
                    || code.jit_hint.pure_leaf() == Some(false) && !code.jit_hint.effect_leaf()))
}

/// [`h_direct_enter`]'s counterpart for a `CALL` of a Python class (at
/// `slot`, its self slot empty), which compiled code calls for a callee
/// with a class's tag,
/// whose memoized plan settled on running a plain `__init__` in a frame of
/// its own (no Python `__new__`, and neither a store-only nor a leaf form,
/// verdicts that never turn) that has a direct entry: the instance made,
/// and the `__init__` entered on the call's operands as [`ctor_direct`]
/// enters it, the caller taking the instance when it returns `None` (see
/// [`DirectRec::finish_extra`]). The compiled code's call then costs what
/// a function's does. Null touched nothing.
///
/// # Safety
///
/// As `h_direct_enter`'s.
#[inline(never)]
pub(super) unsafe extern "C" fn ctor_enter(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
) -> Entered {
    // SAFETY: the caller's contract.
    unsafe {
        // A class `ctor_direct` found to construct through a framed
        // `__init__` with a direct entry, at its current version: most
        // classes decline on this alone.
        match &*slot {
            Object::Type(ty) if ty.framed_ctor.get() == ty.attr_version.peek() => {
                ctor_enter_framed(st, slot, call)
            }
            Object::Type(ty) if ty.store_ctor.get() == ty.attr_version.peek() => {
                if (!(*st).sw.is_null()
                    && super::quick_ctor_here(&mut *st, call.start(), call.argc()))
                    || ctor_store_lean(st, slot, call)
                {
                    CTOR_DONE
                } else {
                    NOT_ENTERED
                }
            }
            Object::Type(ty) if ty.plain_ctor.get() == ty.attr_version.peek() => {
                if ctor_plain(&mut *st, slot, call) {
                    CTOR_DONE
                } else {
                    NOT_ENTERED
                }
            }
            _ => NOT_ENTERED,
        }
    }
}

/// [`ctor_enter`] for a class whose calls run no Python code (see
/// `TypeObject::plain_ctor`): `true` built the instance into the class's
/// slot (`st.len` past it); `false` touched nothing.
///
/// # Safety
///
/// As `h_direct_enter`'s, with a class at `slot`.
#[inline(never)]
unsafe fn ctor_plain(st: &mut State, slot: *mut Object, call: CallAt) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let (Object::Type(ty), Object::Unbound) = (&*slot, &*slot.add(1)) else {
            return false;
        };
        let interp = &mut *st.interp.cast_mut();
        // (The checks `ctor_direct` makes.)
        if st.sw.is_null()
            || st.no_direct
            || crate::hot_gates::loop_gen() != st.snap_gen
            || (*st.maybe_dead).get()
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || !Interpreter::metaclass_calls_like_type(ty)
        {
            return false;
        }
        // SAFETY: a guard-free read of the memoized plan.
        let Some((ver, plan)) = ty.instance_plan.peek().and_then(Option::as_ref) else {
            return false;
        };
        if *ver != ty.attr_version.peek() {
            return false;
        }
        let (ty, plan) = (ty.clone(), plan.clone());
        let (start, argc) = (call.start(), call.argc());
        let frame = &mut *st.frame;
        frame.stack.set_len(start + 2 + argc);
        frame.pc = call.pc();
        let done = interp.core_init_on_frame(frame, &ty, &plan, argc, start, st.depth_cell);
        if done {
            st.len = start + 1;
        }
        done
    }
}

/// [`ctor_enter`] for a class stamped store-only at its version (see
/// `TypeObject::store_ctor`): `frame_jit::ctor_store_init`'s
/// construction, from the class's slot, without the general call's
/// dispatch before it. `true` built the instance into the class's slot
/// (`st.len` past it); `false` touched nothing.
///
/// # Safety
///
/// As `h_direct_enter`'s, with a class at `slot`.
#[inline(never)]
unsafe fn ctor_store_lean(st: *mut State, slot: *mut Object, call: CallAt) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let s = &mut *st;
        let (Object::Type(ty), Object::Unbound) = (&*slot, &*slot.add(1)) else {
            return false;
        };
        let interp = &*s.interp;
        let argc = call.argc();
        // (The class leaves the slot below, never its last reference.)
        if s.sw.is_null() || Rc::strong_count(ty) < 2 {
            return false;
        }
        // (The checks `ctor_store_init` makes.)
        if interp.lean_snapshot() != Some(s.snap_gen)
            || !interp.inline_calls_ok()
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || !Interpreter::metaclass_calls_like_type(ty)
        {
            return false;
        }
        // SAFETY: a guard-free read of the memoized plan; the class (held
        // by the slot) keeps it, and nothing below changes the class.
        let Some((ver, plan)) = ty.instance_plan.peek().and_then(Option::as_ref) else {
            return false;
        };
        let plan = interp.call_plan(plan, ty, argc);
        if *ver != ty.attr_version.peek()
            || plan.store_init.load(std::sync::atomic::Ordering::Relaxed) != 1
        {
            return false;
        }
        let Some((init, init_code)) = plan.lean_init.as_ref() else {
            return false;
        };
        // SAFETY: GIL-serialized raw read of the function's code cell; only
        // the pointer is compared.
        if !std::ptr::eq(Rc::as_ptr(&*init.code.as_ptr()), Rc::as_ptr(init_code)) {
            return false;
        }
        let Some(missing) = Interpreter::missing_defaults(init, init_code, argc + 1) else {
            return false;
        };
        // (Then the next call of the class is quick.)
        Interpreter::learn_quick_init(ty, plan, init, init_code, argc, missing);
        let args = slot.add(2);
        if let Some(shape) = crate::code_store_init(init_code).filter(|s| s.straight) {
            if let Some(inst) = interp.store_init_straight(
                ty,
                plan,
                init,
                shape,
                init_code,
                argc,
                missing,
                s.depth_cell,
                args,
            ) {
                // (The arguments are the instance's; the class is left.)
                crate::drop_hot(std::ptr::replace(slot, inst));
                s.len = call.start() + 1;
                return true;
            }
        }
        let Some(inst) = interp.store_init_build(
            ty,
            plan,
            init,
            init_code,
            false,
            argc,
            missing,
            s.depth_cell,
            |j, last| {
                let a = args.add(j - 1);
                if last {
                    std::ptr::replace(a, Object::Unbound)
                } else {
                    (*a).clone()
                }
            },
        ) else {
            return false;
        };
        // The arguments the stores left, then the class (the self slot is
        // empty).
        for k in 0..argc {
            let o = args.add(k).read();
            if !matches!(o, Object::Unbound) {
                interp.release(o);
            }
        }
        crate::drop_hot(std::ptr::replace(slot, inst));
        s.len = call.start() + 1;
        true
    }
}

/// [`ctor_enter`] as compiled code calls it on Windows (see
/// [`h_direct_enter_regs`]).
///
/// # Safety
///
/// As `ctor_enter`'s.
#[cfg(all(windows, target_arch = "x86_64"))]
pub(super) unsafe extern "sysv64" fn ctor_enter_regs(
    st: *mut State,
    slot: *mut Object,
    call: CallAt,
) -> Entered {
    // (Called through a pointer: its body here could overwrite `xmm6` to
    // `xmm15`, which a System V function may and compiled code's caller
    // counts on.)
    let enter = std::hint::black_box(ctor_enter as unsafe extern "C" fn(_, _, _) -> _);
    // SAFETY: per the caller.
    unsafe { enter(st, slot, call) }
}

/// [`ctor_enter`] as compiled code calls it.
#[cfg(not(all(windows, target_arch = "x86_64")))]
pub(super) use ctor_enter as ctor_enter_regs;

/// [`ctor_enter`] past its stamp check.
///
/// # Safety
///
/// As `h_direct_enter`'s, with a class at `slot`.
#[inline(never)]
unsafe extern "C" fn ctor_enter_framed(st: *mut State, slot: *mut Object, call: CallAt) -> Entered {
    // SAFETY: the caller's contract.
    unsafe {
        let s = &*st;
        let (Object::Type(ty), Object::Unbound) = (&*slot, &*slot.add(1)) else {
            return NOT_ENTERED;
        };
        // The plan's verdicts first: most classes decline on them.
        // SAFETY: a guard-free read of the memoized plan; nothing runs
        // before its last use.
        let Some((ver, plan)) = ty.instance_plan.peek().and_then(Option::as_ref) else {
            return NOT_ENTERED;
        };
        let plan = (*s.interp).call_plan(plan, ty, call.argc());
        let Some((init, code)) = plan.lean_init.as_ref() else {
            return NOT_ENTERED;
        };
        // SAFETY: GIL-serialized raw read of the function's code cell; only
        // the pointer is compared.
        if *ver != ty.attr_version.peek()
            || !ctor_framed(plan, code)
            || !std::ptr::eq(Rc::as_ptr(&*init.code.as_ptr()), Rc::as_ptr(code))
        {
            return NOT_ENTERED;
        }
        let interp = &mut *s.interp.cast_mut();
        // (The class leaves the slot below: never its last reference.)
        if s.sw.is_null()
            || ty.flags.is_builtin
            || ty.native_kind.get() != 0
            || Rc::strong_count(ty) < 2
            || (*s.maybe_dead).get()
            || interp.recs.full_at(interp.recs.top())
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || crate::gc_trace::auto_collect_due()
            || ty.instances_need_finalize()
            || !direct_enters(s, Rc::as_ptr(init), code, call.argc() + 1)
            || !Interpreter::metaclass_calls_like_type(ty)
        {
            return NOT_ENTERED;
        }
        // Committed: the instance made (no collection is due), the function
        // in the class's slot and the instance in the self slot, entered as
        // a method call of them, which the checks above proved it takes.
        let init = Rc::clone(init);
        let (inst, _) = interp.alloc_lean_instance_obj(ty, &plan.native);
        // Room for the class's names, which the constructor's stores then
        // append in line (see `Lower::field_store_in_line`).
        // (A pooled instance keeps its last tenant's.)
        if let Object::Instance(i) = &inst {
            // SAFETY: the instance is fresh and unshared.
            if let Some(split) = i.dict.split_cell().peek_mut().filter(|s| !s.has_block()) {
                if let (None, Some(keys)) = (
                    ty.slot_layout.get().and_then(Option::as_ref),
                    ty.shared_keys.get(),
                ) {
                    split.reserve_for(|| ty.shared_keys.share(), keys.len());
                }
            }
        }
        // (An exception's `args` are the call's, as `BaseException.__new__`
        // seeds them.)
        if plan.seeds_exception_args {
            let args = std::slice::from_raw_parts(slot.add(2), call.argc());
            Interpreter::seed_exception_args(&inst, args.iter().cloned());
        }
        slot.add(1).write(inst.clone());
        let cls = slot.replace(Object::Function(init));
        let rec_at = interp.recs.top();
        let entered = h_direct_enter(st, slot, call);
        if entered.st.is_null() {
            // An allocation above raised a gate (a collection due) that
            // ended the generation the checks saw: the call goes back as it
            // was, its fresh instance (no finalizer) gone unseen.
            crate::drop_hot(slot.replace(cls));
            crate::drop_hot(slot.add(1).replace(Object::Unbound));
            drop(inst);
            return NOT_ENTERED;
        }
        let rec = &mut *rec_at;
        std::ptr::write(&raw mut (*rec.st.lazy).init_inst, Some(inst));
        rec.extra = true;
        rec.st.clean = false;
        crate::drop_hot(cls);
        entered
    }
}

/// `CALL` (`call`, atop a `len`-deep stack) of a Python class whose memoized
/// plan runs a plain `__init__` that has a native body, as
/// `Interpreter::core_new_n` runs one: the instance allocated and that body
/// run on a record, as a direct call of it, the caller taking the instance
/// when it returns `None`. `None` touched nothing.
///
/// # Safety
///
/// As `h_call`'s, with a non-null switch.
#[inline(never)]
pub(super) unsafe fn ctor_direct(st: &mut State, call: CallAt, len: usize) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe { ctor_direct_as::<false>(st, call, len, None) }
}

/// [`ctor_direct`], with `TYPE_CALL` of `type.__call__(cls, ...)` itself
/// (a metaclass's `super().__call__(*args)`): the default construction,
/// whatever `__call__` the class's metaclass defines. `op` is the operator
/// that the call is made for, if one is (a `map`'s step).
///
/// # Safety
///
/// As [`ctor_direct`]'s.
#[inline(never)]
pub(super) unsafe fn ctor_direct_as<const TYPE_CALL: bool>(
    st: &mut State,
    call: CallAt,
    len: usize,
    op: Op<'_>,
) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let start = call.start();
        let argc = call.argc();
        let slot = st.stack.add(start);
        let (Object::Type(ty), Object::Unbound) = (&*slot, &*slot.add(1)) else {
            return None;
        };
        let interp = &mut *st.interp.cast_mut();
        let nested = interp.recs.top();
        if st.no_direct
            || interp.recs.full_at(nested)
            || ty.flags.is_builtin
            || crate::hot_gates::loop_gen() != st.snap_gen
            || (*st.maybe_dead).get()
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || (!TYPE_CALL && !Interpreter::metaclass_calls_like_type(ty))
        {
            return None;
        }
        // SAFETY: a guard-free read of the memoized plan; nothing runs
        // before its last use.
        let (ver, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        if *ver != ty.attr_version.peek() {
            return None;
        }
        let outer = Rc::as_ptr(plan);
        let plan = interp.call_plan(plan, ty, argc);
        // (Whether the plan with `object.__new__` stands in, which nothing
        // below changes.)
        let shadow = !std::ptr::eq(Rc::as_ptr(plan), outer);
        if plan.user_new.is_some() {
            // (`Path(...)`: a call of the class its `__new__` picks.)
            if plan.trivial_new.is_some() {
                if let Some(m) = interp.trivial_new_retarget(plan, ty, argc) {
                    crate::drop_hot(slot.replace(Object::Type(m)));
                    return ctor_direct_as::<false>(st, call, len, op);
                }
            }
            // (A `__new__`'s call carries no operator.)
            return match op {
                None => new_direct(st, call, len),
                Some(_) => None,
            };
        }
        // What runs on the frame alone (a store-only or leaf `__init__`, the
        // bare allocation): a lazily running activation stays lazy.
        {
            let frame = &mut *st.frame;
            frame.stack.set_len(len);
            frame.pc = call.pc();
            let (ty, plan) = (ty.clone(), plan.clone());
            if interp.core_init_on_frame(frame, &ty, &plan, argc, start, st.depth_cell) {
                st.len = start + 1;
                return Some(0);
            }
        }
        let Object::Type(ty) = &*slot else {
            return None;
        };
        let (_, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        let plan = match &plan.trivial_new {
            Some(tn) if shadow => &tn.plan,
            _ => plan,
        };
        let (init, code) = plan.lean_init.as_ref()?;
        // SAFETY: GIL-serialized raw read of the function's code cell; only
        // the pointer is compared.
        if !std::ptr::eq(Rc::as_ptr(&*init.code.as_ptr()), Rc::as_ptr(code))
            || !Interpreter::lean_code_ok(code)
        {
            return None;
        }
        // (An `__init__(self, *args)` binds its surplus as the direct
        // calls' extended binding does.)
        let extended = Interpreter::has_extended_params(code);
        let missing = Interpreter::lean_init_missing(init, code, argc + 1)?;
        let cells = !code.cellvars.is_empty() || !code.freevars.is_empty();
        if cells && code.cellvars.is_empty() && init.lean_cells_ref(code).is_none() {
            return None;
        }
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            return None;
        }
        // (Compiled callers enter it straight from here on, see
        // `ctor_enter`, once it's past the warm-up hooks.)
        if code.jit_hint.direct_entry() == 0 {
            let packed = missing | if cells { super::CELLS_BIT as usize } else { 0 };
            note_direct(code, native, packed);
        }
        if ty.framed_ctor.get() != ty.attr_version.peek() && ctor_framed(plan, code) {
            ty.framed_ctor.set(ty.attr_version.stamp());
        }
        // Committed: the frame as the core loop's arm has it at the call,
        // the instance made (a collection it sets off may run finalizers).
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = call.pc();
        let (ty, plan) = (ty.clone(), plan.clone());
        let (init, _) = plan.lean_init.as_ref().expect("checked above");
        let (inst, tracked) = interp.alloc_lean_instance_obj(&ty, &plan.native);
        if plan.seeds_exception_args {
            let args = std::slice::from_raw_parts(slot.add(2), argc);
            Interpreter::seed_exception_args(&inst, args.iter().cloned());
        }
        if tracked && crate::gc_trace::maybe_auto_collect() {
            interp.run_pending_finalizers();
        }
        // The function takes the class's slot, and the instance the empty
        // self slot.
        let init = Rc::clone(init);
        slot.add(1).write(inst.clone());
        let cls = slot.replace(Object::Function(init));
        drop(plan);
        drop(ty);
        drop(cls);
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
        let bound = enter(
            st,
            call.pc() as usize,
            start,
            len,
            Rc::as_ptr(f),
            code_rc,
            true,
            BindArgs::Positional { missing, extended },
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        std::ptr::write(&raw mut (*rec.st.lazy).init_inst, Some(inst));
        rec.extra = true;
        rec.st.clean = false;
        Some(run(st, rec_at, native, op))
    }
}

/// The native body of a constructor's `__init__` (or `__new__`) `code`,
/// for a compiled caller's direct construction; with none yet, the call
/// counted toward one as a compiled caller's switched call counts its
/// callee (the core loop's construction counts a tenth of the code's
/// length, and `threading.Thread.__init__`, which no loop runs, stayed
/// interpreted for some 2,000 constructions).
#[inline]
fn init_native<'a>(
    ext: &'a crate::CodeConstObjects,
    code: &CodeObject,
) -> Option<&'a super::Native> {
    let native = ext.frame_jit.get(code.varnames.len());
    if native.is_none() {
        ext.frame_jit.warm_switched(code, ext, code.varnames.len());
    }
    native
}

/// [`crate::specialize::kw_perm`] for a constructor's `__init__`, through
/// a per-thread memo by function, code, names tuple and argument count:
/// the site has no cache of its own, and the permutation compares every
/// keyword's name (about 330 instructions for three). A function whose
/// defaults may have been reassigned asks afresh; another function at a
/// freed one's address with the same code and as many defaults binds the
/// same way.
fn ctor_kw_perm(
    init: &Rc<crate::object::PyFunction>,
    code: &CodeObject,
    argc: usize,
    names: &crate::tuple_storage::TupleStorage,
) -> Option<(u64, u32)> {
    type Key = (usize, usize, usize, usize, usize);
    const WAYS: usize = 32;
    thread_local! {
        static MEMO: [std::cell::Cell<(Key, (u64, u32))>; WAYS] =
            const { [const { std::cell::Cell::new(((0, 0, 0, 0, 0), (0, 0))) }; WAYS] };
    }
    let memo_ok = !init.defaults_maybe_overridden();
    let key: Key = (
        Rc::as_ptr(init) as usize,
        std::ptr::from_ref(code) as usize,
        std::ptr::from_ref(names).cast::<u8>() as usize,
        // (The key is addresses: code made anew where dropped code was,
        // or a names tuple in it, could take them. No entry outlives a
        // code object's drop.)
        argc | (crate::code_drops() as usize) << 8,
        (init.defaults.len() << 16) | init.kw_defaults.len(),
    );
    let way = (key.0 >> 4 ^ key.2 >> 4) % WAYS;
    if memo_ok {
        let hit = MEMO
            .try_with(|m| {
                let e = m[way].get();
                (e.0 == key).then_some(e.1)
            })
            .ok()
            .flatten();
        if hit.is_some() {
            return hit;
        }
    }
    let r = crate::specialize::kw_perm(
        init,
        code,
        argc,
        names.iter().map(|n| match n {
            Object::Str(s) => &**s,
            _ => "",
        }),
    )?;
    if memo_ok {
        let _ = MEMO.try_with(|m| m[way].set((key, r)));
    }
    Some(r)
}

/// [`ctor_direct`] for a `CALL_KW` of a plain class (`C(i, b=2)`), its
/// operands from `start` up a `len`-deep stack (the class, its empty self
/// slot, `argc` positionals, `kwc` keyword values and the names tuple):
/// the instance made, and the `__init__` that has native code entered
/// directly, the keywords bound by the permutation [`kw_perm`] finds for
/// it (the instance its first positional). `None` touched nothing.
///
/// [`kw_perm`]: crate::specialize::kw_perm
///
/// # Safety
///
/// As [`ctor_direct`]'s.
pub(super) unsafe fn ctor_direct_kw(
    st: &mut State,
    pc: usize,
    start: usize,
    len: usize,
    argc: usize,
    kwc: usize,
) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let slot = st.stack.add(start);
        let (Object::Type(ty), Object::Unbound) = (&*slot, &*slot.add(1)) else {
            return None;
        };
        let interp = &mut *st.interp.cast_mut();
        let nested = interp.recs.top();
        if st.no_direct
            || interp.recs.full_at(nested)
            || ty.flags.is_builtin
            || ty.native_kind.get() != 0
            || crate::hot_gates::loop_gen() != st.snap_gen
            || (*st.maybe_dead).get()
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || !Interpreter::metaclass_calls_like_type(ty)
        {
            return None;
        }
        // SAFETY: a guard-free read of the memoized plan.
        let (ver, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        if *ver != ty.attr_version.peek() {
            return None;
        }
        // A named tuple: its items placed by field name.
        if plan.tuple_new.is_some() {
            let Object::Tuple(names) = &*st.stack.add(len - 1) else {
                return None;
            };
            if names.len() != kwc {
                return None;
            }
            let values = std::slice::from_raw_parts(slot.add(2 + argc), kwc);
            let mut named = names.iter().zip(values).map(|(k, v)| match k {
                Object::Str(k) => (&**k, v),
                _ => ("", v),
            });
            let items = std::slice::from_raw_parts(slot.add(2), argc);
            let fields = Interpreter::named_tuple_items(plan, items, &mut named)?;
            let ty = ty.clone();
            let frame = &mut *st.frame;
            frame.stack.set_len(len);
            frame.pc = pc as u32;
            let (inst, tracked) = crate::stdlib::collections_native::new_named_tuple(&ty, fields);
            interp.release_call_operands(&mut frame.stack, start);
            frame.stack.push(inst);
            st.len = start + 1;
            if tracked && crate::gc_trace::maybe_auto_collect() {
                interp.run_pending_finalizers();
            }
            return Some(0);
        }
        if plan.user_new.is_some() {
            return new_direct_kw(st, pc, start, len, argc, kwc);
        }
        if plan.payload != crate::types::PayloadKind::No {
            let ty = ty.clone();
            let frame = &mut *st.frame;
            frame.stack.set_len(len);
            frame.pc = pc as u32;
            if !interp.payload_kw_on_frame(frame, &ty, argc, start) {
                return None;
            }
            st.len = start + 1;
            return Some(0);
        }
        let (init, code) = plan.lean_init.as_ref()?;
        // SAFETY: GIL-serialized raw read of the function's code cell; only
        // the pointer is compared.
        if !std::ptr::eq(Rc::as_ptr(&*init.code.as_ptr()), Rc::as_ptr(code))
            || !Interpreter::lean_code_ok(code)
            || code.is_generator
            || code.is_coroutine
            || code.is_async_generator
        {
            return None;
        }
        // (The cheap checks first: an `__init__` with no native code yet
        // takes the full path, the permutation unfound.)
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        // (The plan checked the closure of one with cells of its own.)
        let own_cells = !code.cellvars.is_empty();
        let cells = own_cells || !code.freevars.is_empty() || !init.closure.is_empty();
        if cells && !own_cells && init.lean_cells_ref(code).is_none() {
            return None;
        }
        let Object::Tuple(names) = &*st.stack.add(len - 1) else {
            return None;
        };
        if names.len() != kwc || !names.iter().all(|n| matches!(n, Object::Str(_))) {
            return None;
        }
        let (perm, covered) = ctor_kw_perm(init, code, argc + 1, names)?;
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            return None;
        }
        // Committed: the frame as the core loop's arm has it at the call,
        // the instance made (a collection it sets off may run finalizers).
        let native: *const super::Native = native;
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = pc as u32;
        let (ty, plan) = (ty.clone(), plan.clone());
        let (init, _) = plan.lean_init.as_ref().expect("checked above");
        let (inst, tracked) = interp.alloc_lean_instance_obj(&ty, &plan.native);
        // (An exception's `args` are the call's positionals, as
        // `BaseException.__new__` seeds them: the keywords are the
        // `__init__`'s alone.)
        if plan.seeds_exception_args {
            let args = std::slice::from_raw_parts(slot.add(2), argc);
            Interpreter::seed_exception_args(&inst, args.iter().cloned());
        }
        if tracked && crate::gc_trace::maybe_auto_collect() {
            interp.run_pending_finalizers();
        }
        // The function takes the class's slot, and the instance the empty
        // self slot.
        let init = Rc::clone(init);
        slot.add(1).write(inst.clone());
        let cls = slot.replace(Object::Function(init));
        drop(plan);
        drop(ty);
        drop(cls);
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
        let native = &*native;
        let bound = enter(
            st,
            pc,
            start,
            len,
            Rc::as_ptr(f),
            code_rc,
            true,
            BindArgs::Keywords {
                perm,
                covered,
                kwc,
                argc,
            },
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        std::ptr::write(&raw mut (*rec.st.lazy).init_inst, Some(inst));
        rec.extra = true;
        rec.st.clean = false;
        Some(run(st, rec_at, native, None))
    }
}

/// [`ctor_direct_kw`] for a `CALL_FUNCTION_EX` of a plain class over the
/// exact tuple at `items_at` and the plain dict at `kw`
/// (`self.__class__(**changes)`), the call at `pc` with its operands from
/// `start` (the class, its empty self slot) and the stack synced as `len`
/// deep at `sync_pc` should the instance's allocation run finalizers: the
/// `__init__`'s parameters bound by name before anything is touched (see
/// `Interpreter::bind_ex_keywords`, the instance first), the instance
/// made, and the `__init__` entered directly. The tuple, and with
/// `kw_owned` the dict (an operand slot, which only then may become the
/// `__init__`'s `**kwargs`), leave the stack and are released after the
/// call; a `kw` not owned is borrowed. `None` touched nothing.
///
/// # Safety
///
/// As [`ctor_direct`]'s, with `kw` an initialized slot.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn ctor_ex_direct(
    st: &mut State,
    pc: usize,
    start: usize,
    items_at: usize,
    kw: *mut Object,
    kw_owned: bool,
    len: usize,
    sync_pc: usize,
) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let slot = st.stack.add(start);
        let (Object::Type(ty), Object::Unbound) = (&*slot, &*slot.add(1)) else {
            return None;
        };
        let (Object::Tuple(items), Object::Dict(d)) = (&*st.stack.add(items_at), &*kw) else {
            return None;
        };
        let interp = &mut *st.interp.cast_mut();
        let nested = interp.recs.top();
        if st.no_direct
            || st.sw.is_null()
            || interp.recs.full_at(nested)
            || ty.flags.is_builtin
            || ty.native_kind.get() != 0
            || crate::hot_gates::loop_gen() != st.snap_gen
            || (*st.maybe_dead).get()
            || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::stdlib::testinternalcapi_mod::nomem_alloc_fails()
            || !Interpreter::metaclass_calls_like_type(ty)
        {
            return None;
        }
        // SAFETY: a guard-free read of the memoized plan.
        let (ver, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        if *ver != ty.attr_version.peek() {
            return None;
        }
        // A named tuple (`Row(**record)`): its items placed by field name.
        if plan.tuple_new.is_some() {
            // SAFETY: a read that runs no code.
            let values = d.peek()?;
            let mut named = values.iter().map(|(k, v)| match &k.0 {
                Object::Str(k) => (&**k, v),
                _ => ("", v),
            });
            let fields = Interpreter::named_tuple_items(plan, items, &mut named)?;
            let ty = ty.clone();
            let frame = &mut *st.frame;
            frame.stack.set_len(len);
            frame.pc = sync_pc as u32;
            let (inst, tracked) = crate::stdlib::collections_native::new_named_tuple(&ty, fields);
            let spread = st.stack.add(items_at).read();
            let mapping = kw_owned.then(|| kw.read());
            (*st.frame).stack.set_len(start + 1);
            let cls = slot.replace(inst);
            st.len = start + 1;
            for operand in [mapping, Some(spread), Some(cls)].into_iter().flatten() {
                interp.release_hot(operand);
            }
            if tracked && crate::gc_trace::maybe_auto_collect() {
                interp.run_pending_finalizers();
            }
            return Some(0);
        }
        if plan.user_new.is_some() {
            return new_ex_direct(st, pc, start, items_at, kw, kw_owned, len, sync_pc);
        }
        if plan.payload != crate::types::PayloadKind::No {
            let value = Interpreter::payload_of_mapping(ty, items, d)?;
            let ty = ty.clone();
            let frame = &mut *st.frame;
            frame.stack.set_len(len);
            frame.pc = sync_pc as u32;
            let inst = interp.payload_instance(&ty, value);
            let spread = st.stack.add(items_at).read();
            let mapping = kw_owned.then(|| kw.read());
            (*st.frame).stack.set_len(start + 1);
            let cls = slot.replace(inst);
            st.len = start + 1;
            for operand in [mapping, Some(spread), Some(cls)].into_iter().flatten() {
                interp.release_hot(operand);
            }
            return Some(0);
        }
        let (init, code) = plan.lean_init.as_ref()?;
        // SAFETY: GIL-serialized raw read of the function's code cell; only
        // the pointer is compared.
        if !std::ptr::eq(Rc::as_ptr(&*init.code.as_ptr()), Rc::as_ptr(code))
            || !Interpreter::lean_code_ok(code)
            || code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || init.defaults_maybe_overridden()
        {
            return None;
        }
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        // (The plan checked the closure of one with cells of its own.)
        let own_cells = !code.cellvars.is_empty();
        let cells = own_cells || !code.freevars.is_empty() || !init.closure.is_empty();
        if cells && !own_cells && init.lean_cells_ref(code).is_none() {
            return None;
        }
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            return None;
        }
        // (The instance's place holds `None` until it's made.)
        let mut locals = Vec::with_capacity(code.varnames.len());
        let take = Interpreter::bind_ex_keywords(
            init,
            code,
            Some(&Object::None),
            items,
            Some(d),
            kw_owned,
            &mut locals,
        )?;
        let kw_at = locals.len().wrapping_sub(1);
        crate::fill_unbound(&mut locals, code.varnames.len());
        // Committed: the frame as the core loop's arm has it at the call,
        // the instance made (a collection it sets off may run finalizers).
        let native: *const super::Native = native;
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = sync_pc as u32;
        let (ty, plan) = (ty.clone(), plan.clone());
        let (init, _) = plan.lean_init.as_ref().expect("checked above");
        let (inst, tracked) = interp.alloc_lean_instance_obj(&ty, &plan.native);
        // (An exception's `args` are the spread's items, as
        // `BaseException.__new__` seeds them.)
        if plan.seeds_exception_args {
            Interpreter::seed_exception_args(&inst, items.iter().cloned());
        }
        if tracked && crate::gc_trace::maybe_auto_collect() {
            interp.run_pending_finalizers();
        }
        locals[0] = inst.clone();
        // The spread and a stack mapping leave the stack (what the
        // `__init__` needs of them lives on in its locals), released after
        // the call; the function takes the class's slot.
        let spread = st.stack.add(items_at).read();
        let mut mapping = kw_owned.then(|| kw.read());
        if take {
            std::ptr::write(
                &raw mut locals[kw_at],
                mapping.take().expect("a stack mapping"),
            );
        }
        (*st.frame).stack.set_len(start + 2);
        let cls = slot.replace(Object::Function(Rc::clone(init)));
        drop(plan);
        drop(ty);
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
        let native = &*native;
        let bound = enter(
            st,
            pc,
            start,
            start + 2,
            Rc::as_ptr(f),
            code_rc,
            false,
            BindArgs::Prebound(&raw mut locals),
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        std::ptr::write(&raw mut (*rec.st.lazy).init_inst, Some(inst));
        rec.extra = true;
        rec.st.clean = false;
        let r = run(st, rec_at, native, None);
        let interp = &*st.interp;
        if let Some(m) = mapping {
            interp.release_hot(m);
        }
        interp.release_hot(spread);
        interp.release_hot(cls);
        Some(r)
    }
}

/// [`ctor_direct_kw`] of a class with a plain Python `__new__` that has
/// native code (`Call((args, kwargs), two=True)` of a tuple subclass):
/// `__new__` entered as a keyword call of the class and the arguments, its
/// activation carrying the rest of the construction, the keywords
/// included (see [`new_direct`] and [`chain_init`]). The caller checked
/// the class and the plan. `None` touched nothing.
///
/// # Safety
///
/// As [`ctor_direct_kw`]'s.
#[inline(never)]
unsafe fn new_direct_kw(
    st: &mut State,
    pc: usize,
    start: usize,
    len: usize,
    argc: usize,
    kwc: usize,
) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let slot = st.stack.add(start);
        let Object::Type(ty) = &*slot else {
            return None;
        };
        let (_, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        let Some(Object::Function(new_f)) = &plan.user_new else {
            return None;
        };
        if st.sw.is_null()
            || plan.abstract_error.is_some()
            || !matches!(
                plan.native,
                crate::types::NativeKind::Plain | crate::types::NativeKind::Value { .. }
            )
            || plan.seeds_exception_args
            || plan.tuple_new.is_some()
            || ty.is_type_subclass()
            || ty.lazy_ctor.get() != 0
            || ty.native_ext.get().is_some()
        {
            return None;
        }
        let code_rc: &Rc<CodeObject> = &*new_f.code.as_ptr();
        let code: &CodeObject = code_rc;
        if code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || !Interpreter::lean_code_ok(code)
        {
            return None;
        }
        let cells = !code.cellvars.is_empty() || !code.freevars.is_empty();
        if cells && (!code.cellvars.is_empty() || new_f.lean_cells_ref(code).is_none()) {
            return None;
        }
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        let Object::Tuple(names) = &*st.stack.add(len - 1) else {
            return None;
        };
        if names.len() != kwc || !names.iter().all(|n| matches!(n, Object::Str(_))) {
            return None;
        }
        let (perm, covered) = ctor_kw_perm(new_f, code, argc + 1, names)?;
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            return None;
        }
        // Committed: the frame as the core loop's arm has it at the call.
        let native: *const super::Native = native;
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = pc as u32;
        let interp = &mut *st.interp.cast_mut();
        let (ty, plan, new_f) = (ty.clone(), plan.clone(), new_f.clone());
        // The class, the arguments and the keywords, for the `__init__`.
        let mut ops = Vec::with_capacity(argc + 1);
        ops.push(Object::Type(ty.clone()));
        for k in 0..argc {
            ops.push(crate::clone_hot(&*slot.add(2 + k)));
        }
        let mut kw = Vec::with_capacity(kwc);
        for (k, n) in names.iter().enumerate() {
            kw.push((n.clone(), crate::clone_hot(&*slot.add(2 + argc + k))));
        }
        let names = (*st.stack.add(len - 1)).clone();
        // The function takes the class's slot, and the class the empty
        // self slot (`__new__`'s first argument).
        let cls = slot.replace(Object::Function(new_f));
        slot.add(1).write(cls);
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
        let native = &*native;
        let bound = enter(
            st,
            pc,
            start,
            len,
            Rc::as_ptr(f),
            code_rc,
            true,
            BindArgs::Keywords {
                perm,
                covered,
                kwc,
                argc,
            },
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        std::ptr::write(
            &raw mut (*rec.st.lazy).new_init,
            Some(Box::new(crate::NewInit {
                ty,
                plan,
                ops,
                kw,
                names,
            })),
        );
        rec.extra = true;
        rec.st.clean = false;
        Some(run(st, rec_at, native, None))
    }
}

/// [`ctor_ex_direct`] of a class with a plain Python `__new__` that has
/// native code (`Version(**parts)`): `__new__` entered with the class and
/// the call's arguments bound by name, its activation carrying the rest of
/// the construction (see [`new_direct_kw`]). The caller checked the class
/// and the plan. `None` touched nothing.
///
/// # Safety
///
/// As [`ctor_ex_direct`]'s.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
unsafe fn new_ex_direct(
    st: &mut State,
    pc: usize,
    start: usize,
    items_at: usize,
    kw: *mut Object,
    kw_owned: bool,
    len: usize,
    sync_pc: usize,
) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let slot = st.stack.add(start);
        let Object::Type(ty) = &*slot else {
            return None;
        };
        let (Object::Tuple(items), Object::Dict(d)) = (&*st.stack.add(items_at), &*kw) else {
            return None;
        };
        let (_, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        let Some(Object::Function(new_f)) = &plan.user_new else {
            return None;
        };
        if plan.abstract_error.is_some()
            || !matches!(
                plan.native,
                crate::types::NativeKind::Plain | crate::types::NativeKind::Value { .. }
            )
            || plan.seeds_exception_args
            || ty.is_type_subclass()
            || ty.lazy_ctor.get() != 0
            || ty.native_ext.get().is_some()
        {
            return None;
        }
        let code_rc: &Rc<CodeObject> = &*new_f.code.as_ptr();
        let code: &CodeObject = code_rc;
        if code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || !Interpreter::lean_code_ok(code)
            || new_f.defaults_maybe_overridden()
        {
            return None;
        }
        let cells = !code.cellvars.is_empty() || !code.freevars.is_empty();
        if cells && (!code.cellvars.is_empty() || new_f.lean_cells_ref(code).is_none()) {
            return None;
        }
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            return None;
        }
        // (The mapping stays the construction's own, whose `__init__` takes
        // the keywords too: it never becomes `__new__`'s `**kwargs`.)
        let mut locals = Vec::with_capacity(code.varnames.len());
        Interpreter::bind_ex_keywords(
            new_f,
            code,
            Some(&*slot),
            items,
            Some(d),
            false,
            &mut locals,
        )?;
        crate::fill_unbound(&mut locals, code.varnames.len());
        // (The binding took string keys alone.)
        let given: Vec<(Object, Object)> = d
            .try_borrow()
            .ok()?
            .iter()
            .map(|(k, v)| (k.0.clone(), v.clone()))
            .collect();
        // Committed: the frame as the core loop's arm has it at the call.
        let native: *const super::Native = native;
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = sync_pc as u32;
        let interp = &mut *st.interp.cast_mut();
        let (ty, plan, new_f) = (ty.clone(), plan.clone(), new_f.clone());
        let mut ops = Vec::with_capacity(items.len() + 1);
        ops.push(Object::Type(ty.clone()));
        ops.extend(items.iter().cloned());
        let spread = st.stack.add(items_at).read();
        let mapping = kw_owned.then(|| kw.read());
        (*st.frame).stack.set_len(start + 2);
        let cls = slot.replace(Object::Function(new_f));
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
        let native = &*native;
        let bound = enter(
            st,
            pc,
            start,
            start + 2,
            Rc::as_ptr(f),
            code_rc,
            false,
            BindArgs::Prebound(&raw mut locals),
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        std::ptr::write(
            &raw mut (*rec.st.lazy).new_init,
            Some(Box::new(crate::NewInit {
                ty,
                plan,
                ops,
                kw: given,
                names: Object::None,
            })),
        );
        rec.extra = true;
        rec.st.clean = false;
        let r = run(st, rec_at, native, None);
        let interp = &*st.interp;
        if let Some(m) = mapping {
            interp.release_hot(m);
        }
        interp.release_hot(spread);
        interp.release_hot(cls);
        Some(r)
    }
}

/// [`ctor_direct`] of a class with a plain Python `__new__` and `object`'s
/// `__init__` (`fractions`' values) that has native code: `__new__` entered as a
/// direct call of the class and the arguments, its activation carrying the
/// rest of the construction (see `InlineAct::new_init`). A return of an
/// instance of the class itself whose `__init__` is `object`'s finishes
/// cleanly; any other goes through the core loop's return, which runs the
/// `__init__` (`Interpreter::core_new_finish`). `None` touched nothing.
///
/// # Safety
///
/// As [`ctor_direct`]'s.
#[inline(never)]
unsafe fn new_direct(st: &mut State, call: CallAt, len: usize) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let start = call.start();
        let argc = call.argc();
        let slot = st.stack.add(start);
        let Object::Type(ty) = &*slot else {
            return None;
        };
        let (_, plan) = ty.instance_plan.peek().and_then(Option::as_ref)?;
        let Some(Object::Function(new_f)) = &plan.user_new else {
            return None;
        };
        // (The shapes `instantiate` treats before or around `__new__`, as
        // `Interpreter::core_new_user` declines them; a named tuple's is
        // its own lane's.)
        if plan.abstract_error.is_some()
            || !matches!(
                plan.native,
                crate::types::NativeKind::Plain | crate::types::NativeKind::Value { .. }
            )
            || plan.seeds_exception_args
            || plan.tuple_new.is_some()
            || ty.is_type_subclass()
            || ty.native_kind.get() != 0
            || ty.lazy_ctor.get() != 0
            || ty.native_ext.get().is_some()
        {
            return None;
        }
        let code_rc: &Rc<CodeObject> = &*new_f.code.as_ptr();
        let code: &CodeObject = code_rc;
        if code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || !Interpreter::lean_code_ok(code)
        {
            return None;
        }
        let extended = Interpreter::has_extended_params(code);
        let missing = Interpreter::lean_init_missing(new_f, code, argc + 1)?;
        let cells = !code.cellvars.is_empty() || !code.freevars.is_empty();
        if cells && code.cellvars.is_empty() && new_f.lean_cells_ref(code).is_none() {
            return None;
        }
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            return None;
        }
        // Committed: the frame as the core loop's arm has it at the call.
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = call.pc();
        let interp = &mut *st.interp.cast_mut();
        let new_f = new_f.clone();
        // The class and the arguments, for the `__init__` a return that
        // doesn't finish cleanly goes on to: they stay in the parameters
        // where only a subclass's instance has one to run and the code
        // never rebinds them (see `InlineAct::new_args`), nor keeps one in
        // a cell.
        let ni = if plan.init_from_object && crate::code_keeps_params(ext, code) {
            None
        } else {
            let mut ops = Vec::with_capacity(argc + 1);
            ops.push(Object::Type(ty.clone()));
            for k in 0..argc {
                ops.push(crate::clone_hot(&*slot.add(2 + k)));
            }
            Some(Box::new(crate::NewInit {
                ty: ty.clone(),
                plan: plan.clone(),
                ops,
                kw: Vec::new(),
                names: Object::None,
            }))
        };
        // The function takes the class's slot, and the class the empty
        // self slot (`__new__`'s first argument).
        let cls = slot.replace(Object::Function(new_f));
        slot.add(1).write(cls);
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let bound = enter(
            st,
            call.pc() as usize,
            start,
            len,
            Rc::as_ptr(f),
            code_rc,
            true,
            BindArgs::Positional { missing, extended },
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        match ni {
            None => (*rec.st.lazy).new_args = argc as u32 + 1,
            ni => std::ptr::write(&raw mut (*rec.st.lazy).new_init, ni),
        }
        rec.extra = true;
        rec.st.clean = false;
        Some(run(st, rec_at, native, None))
    }
}

/// How a direct call's arguments bind (see [`enter`]).
#[derive(Clone, Copy)]
pub(super) enum BindArgs {
    /// Positionally, the last `missing` parameters taking defaults; with
    /// `extended`, the code's `*args`, `**kwargs` and keyword-only
    /// parameters too (see `Interpreter::fill_extended_raw`).
    Positional { missing: usize, extended: bool },
    /// A `CALL_KW`'s, through the site's verified `CallPyKwNames`
    /// permutation (see [`super::direct_call_kw`]): `argc` positionals and
    /// `kwc` keyword values, the names tuple atop the stack.
    Keywords {
        perm: u64,
        covered: u32,
        kwc: usize,
        argc: usize,
    },
    /// Bound already: the locals, every one of the code's, move in from
    /// this vector, which is left empty (a `CALL_FUNCTION_EX`'s, see
    /// [`super::ex_kw_direct`]); the call's operands are the caller's.
    Prebound(*mut Vec<Object>),
}

/// A direct call's callee (the plain function `fp` running `code_rc`, the
/// call's operands from `start` up a `len`-deep stack) bound on the
/// record `rec_at`, its checks passed: its arguments as `args` says, its
/// cells when `cells`, a `functools.lru_cache` miss's store (`lru`). `need`
/// is the stack its native code takes. `false` touched nothing.
///
/// # Safety
///
/// As `h_call`'s, with a non-null switch, and `rec_at` the next level's
/// record.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn enter(
    st: &mut State,
    pc: usize,
    start: usize,
    len: usize,
    fp: *const crate::object::PyFunction,
    code_rc: &Rc<CodeObject>,
    has_self: bool,
    args: BindArgs,
    cells: bool,
    need: usize,
    rec_at: *mut DirectRec,
    lru: Option<&mut Option<crate::stdlib::functools_mod::LruPending>>,
) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        let interp = &mut *st.interp.cast_mut();
        let dc = &*st.depth_cell;
        let depth = dc.get() + 1;
        if depth > crate::recursion::recursion_limit() {
            return false;
        }
        // Committed: the callee bound on the record, the caller left as it
        // stands.
        dc.set(depth);
        let rec = &mut *rec_at;
        if rec.st.lazy.is_null() {
            rec.take_slot(interp);
        }
        let locals: &mut Vec<Object> = &mut *rec.locals;
        // (Its values went at the last return.)
        locals.set_len(0);
        let room = need.max(code_rc.varnames.len());
        if (rec.room as usize) < room {
            rec.grow(room);
        }
        let base = st.stack;
        match args {
            BindArgs::Positional {
                missing,
                extended: true,
            } => {
                // `*args`, `**kwargs` or keyword-only parameters: the
                // arguments move in as `fill_extended_raw` binds them.
                let first = if has_self { start + 1 } else { start + 2 };
                Interpreter::fill_extended_raw(
                    &*fp,
                    code_rc,
                    base.add(first),
                    len - first,
                    missing,
                    locals,
                );
                crate::fill_unbound(locals, code_rc.varnames.len());
            }
            BindArgs::Positional { missing, .. } => {
                // The arguments move into the locals, the defaults follow
                // as copies, and the other locals start unbound.
                let first = if has_self { start + 1 } else { start + 2 };
                let nargs = len - first;
                let total = code_rc.varnames.len().max(nargs + missing);
                if locals.capacity() < total {
                    locals.reserve(total);
                }
                let dst = locals.as_mut_ptr();
                crate::move_objects(base.add(first), dst, nargs);
                let mut k = nargs;
                if missing > 0 {
                    let defaults = &(*fp).defaults;
                    for d in &defaults[defaults.len() - missing..] {
                        dst.add(k).write(crate::clone_hot(d));
                        k += 1;
                    }
                }
                crate::fill_unbound_raw(dst.add(k), total - k);
                locals.set_len(total);
            }
            BindArgs::Keywords {
                perm,
                covered,
                kwc,
                argc,
            } => {
                // The keywords take the slots the permutation names, the
                // positionals the first ones, the rest their defaults.
                let caller = &mut *st.frame;
                caller.stack.set_len(len);
                let names = caller.stack.pop().expect("the names tuple");
                let items: &[Object] = match &names {
                    Object::Tuple(t) => t,
                    _ => &[],
                };
                Interpreter::kw_names_fill_locals(
                    locals,
                    &mut caller.stack,
                    items,
                    &*fp,
                    code_rc,
                    perm,
                    covered,
                    kwc,
                    argc + usize::from(has_self),
                    interp.spare_varkw.take(),
                );
                crate::drop_hot(names);
            }
            BindArgs::Prebound(src) => {
                let src = &mut *src;
                let n = src.len();
                if locals.capacity() < n {
                    locals.reserve(n);
                }
                std::ptr::copy_nonoverlapping(src.as_ptr(), locals.as_mut_ptr(), n);
                src.set_len(0);
                locals.set_len(n);
            }
        }
        rec.write_handles(fp, code_rc);
        let fr = &mut *rec.frame;
        if cells {
            let act = &mut *rec.st.lazy;
            act.owns_cells = !code_rc.cellvars.is_empty();
            let frame_cells = if act.owns_cells {
                // (Its parameters that are cells move into them.)
                rec.extra = true;
                rec.st.clean = false;
                crate::fresh_cells(&interp.spare_cells, &*fp, code_rc, locals)
            } else {
                (*fp)
                    .lean_cells_ref(code_rc)
                    .expect("checked by the call")
                    .borrowed()
            };
            std::ptr::write(&raw mut fr.cells, frame_cells);
        } else {
            std::ptr::write(&raw mut fr.cells, rec.no_cells.borrowed());
        }
        // (A binding that grew them moved them.)
        rec.note_buffers();
        // As for any inline activation: a hot body is compiled once.
        let n = code_rc.jit_hint.bump_lean_entries();
        if n <= crate::tier2::LEAN_WARM_COMPILE_THRESHOLD_CAP
            && n == crate::tier2::lean_warm_at()
            && !crate::tier2::jit_off_for_process()
            && !code_rc.jit_hint.is_not_jitable()
        {
            crate::tier2::warm_compile(interp, &mut *rec.frame, crate::tier2::Caller::Python);
        }
        // A `functools.lru_cache` miss's store goes with the activation.
        if let Some(lru) = lru {
            if lru.is_some() {
                (*rec.st.lazy).lru = lru.take();
                rec.extra = true;
                rec.st.clean = false;
            }
        }
        rec.arm(st, CallAt::new(pc, start, 0, None), interp);
        crate::burst_stats::note_call(crate::burst_stats::CALL_DIRECT);
        true
    }
}

/// What [`enter`] and [`h_direct_enter`] put off (see the module docs),
/// done for a callee about to register: `act` is its record's slot.
///
/// # Safety
///
/// `st` is a record's state, armed and still lazy (its `lazy` just taken),
/// with `act` that value.
pub(super) unsafe fn commit(st: &mut State, act: *mut crate::InlineAct) {
    // SAFETY: the caller's contract; the function is still in its slot, and
    // the caller's frame is live.
    unsafe {
        let rec = &mut *std::ptr::from_mut(st).cast::<DirectRec>();
        let act = &mut *act;
        let caller = &mut *rec.caller;
        if let Some(last) = rec.call.last() {
            caller.last = last;
        }
        let start = rec.call.start();
        std::ptr::write(&raw mut act.callable, caller.stack.add(start).read());
        let frame = &mut *caller.frame;
        frame.stack.set_len(start);
        frame.pc = rec.call.pc() + 1;
        act.call_pc = rec.call.pc() as usize;
        act.exc_depth = rec.exc_depth;
        act.guard = Some(crate::recursion::Guard::adopt(st.depth_cell));
        act.lazy_caller = rec.caller;
        act.parked = false;
        act.direct = true;
        // The frame owns its code from here.
        std::mem::forget(Rc::clone(&(*rec.frame).code));
        rec.extra = false;
        st.clean = false;
    }
}

/// [`h_direct_enter`]'s callee's native code returned `status`: its return
/// finished here when clean (`0`, the result in the function's slot, any
/// finalizers it queued for the code's own check), or whatever it left
/// synced for the core loop. A leaf that releases what costs nothing to
/// release: anything else goes on in a tail call.
///
/// # Safety
///
/// `st` is the caller's live state, and `cst` what `h_direct_enter` gave
/// it, whose native code just returned `status`.
pub(super) unsafe extern "C" fn h_direct_leave(
    st: *mut State,
    cst: *mut State,
    status: u32,
) -> u32 {
    // SAFETY: the caller's contract.
    unsafe { leave_fast(st, cst, status) }
}

/// [`h_direct_leave`]'s body, for it and for an inlined body's call (see
/// [`super::inline::h_inline_leave`]).
///
/// # Safety
///
/// As `h_direct_leave`'s.
#[inline(always)]
pub(super) unsafe fn leave_fast(st: *mut State, cst: *mut State, status: u32) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let s = &mut *st;
        let rec = &mut *cst.cast::<DirectRec>();
        let interp = &mut *s.interp.cast_mut();
        if status as u8 != super::REC_RET as u8
            || (*rec.locals_count).load(std::sync::atomic::Ordering::Relaxed) > 1
            || interp.gil_countdown <= 2
            || crate::hot_gates::loop_gen() != rec.st.snap_gen
            || crate::sync::release_gates() & crate::sync::RELEASE_OBSERVER_GATES != 0
        {
            return left_slowly(s, rec, status);
        }
        // (With counts shared, each release below is a locked update.)
        let shared = crate::sync::release_gates() != 0;
        interp.lazy_top.set(rec.outer);
        (*rec.frame).stack.set_len(0);
        let n = (*rec.locals).len();
        let dc = &*s.depth_cell;
        dc.set(dc.get() - 1);
        // (The last first, as CPython releases them.)
        let locals = rec.st.locals;
        let mut k = n;
        while k != 0 {
            k -= 1;
            if let Some(word) = (*locals.add(k)).strong_word() {
                // While the gates are off this thread alone updates counts.
                if shared {
                    if !crate::rc::release_unless_last(word) {
                        return release_rest(s, rec, k + 1);
                    }
                    continue;
                }
                let w = &*word;
                let c = w.load(std::sync::atomic::Ordering::Relaxed);
                if c == 1 {
                    // (A `**kwargs` dictionary nothing kept waits for the
                    // next call.)
                    if varkw_at(&(*rec.frame).code, k) && keep_varkw(interp, locals.add(k)) {
                        continue;
                    }
                    return release_rest(s, rec, k + 1);
                }
                w.store(c - 1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let slot = s.stack.add(rec.call.start());
        if !matches!(&*slot, Object::Function(_)) {
            return finish_rest(s, rec);
        }
        // (A function's second word is its count's address.)
        let word = &**slot.cast::<*const std::sync::atomic::AtomicUsize>().add(1);
        if shared {
            if !crate::rc::release_unless_last(word) {
                return finish_rest(s, rec);
            }
        } else {
            let c = word.load(std::sync::atomic::Ordering::Relaxed);
            if c == 1 {
                return finish_rest(s, rec);
            }
            word.store(c - 1, std::sync::atomic::Ordering::Relaxed);
        }
        let (a, b) = (rec.st.stack.cast::<u64>(), slot.cast::<u64>());
        let (x, y) = (a.read(), a.add(1).read());
        b.write(x);
        b.add(1).write(y);
        interp.gil_countdown -= 1;
        interp.recs.set_top(std::ptr::from_mut(rec));
        // (An inlined body's caller checks for itself: see `finish_rest`.)
        if (*s.maybe_dead).get() && s.inl_call.is_null() {
            return super::left_marked(st, rec.call.pc(), rec.call.start() + 1);
        }
        0
    }
}

/// Whether the local at `at` is a small dictionary held by nothing else
/// (the collector included), as a call's `**kwargs` is when nothing kept
/// it: it then moved, emptied, to the interpreter's spare for the next
/// call's (see `Interpreter::spare_or_empty_varkw`). What it held is
/// released here, as the dictionary's own release would.
///
/// # Safety
///
/// `at` is an owned value; `true` took it.
#[inline(never)]
unsafe fn keep_varkw(interp: &Interpreter, at: *mut Object) -> bool {
    const MAX_KEPT_KEYS: usize = 16;
    // SAFETY: the caller's contract; a dictionary with one owner is
    // borrowed by nothing.
    unsafe {
        let Object::Dict(d) = &*at else {
            return false;
        };
        if Rc::strong_count(d) != 1 || Rc::weak_count(d) != 0 {
            return false;
        }
        let Some(data) = d.peek_mut() else {
            return false;
        };
        if data.capacity() > MAX_KEPT_KEYS {
            return false;
        }
        let spare = &interp.spare_varkw;
        // (A nested call's is there already: this one goes.)
        let held = spare.take();
        if held.is_some() {
            spare.set(held);
            return false;
        }
        // (Clearing restamps it: the next call sees a new dictionary.)
        if data.capacity() != 0 {
            data.clear();
        }
        let Object::Dict(d) = at.read() else {
            std::hint::unreachable_unchecked()
        };
        spare.set(Some(d));
        true
    }
}

/// Whether `code`'s local `k` is its `**kwargs` parameter.
#[inline(always)]
fn varkw_at(code: &CodeObject, k: usize) -> bool {
    code.has_varkeywords
        && k == code.arg_count as usize + code.kwonly_count as usize + usize::from(code.has_varargs)
}

/// [`crate::release_activation_locals`] for a callee with `**kwargs` that
/// owns no cells: the locals released the last first, the dictionary kept
/// for the next call when nothing else holds it (see [`keep_varkw`]).
///
/// # Safety
///
/// As `release_activation_locals`'s.
#[inline(never)]
unsafe fn release_keeping_varkw(interp: &Interpreter, frame: &mut crate::Frame) {
    // SAFETY: the caller's contract; each value is read out once.
    unsafe {
        let code: &CodeObject = &frame.code;
        let slot =
            code.arg_count as usize + code.kwonly_count as usize + usize::from(code.has_varargs);
        let locals = frame.locals.storage();
        let n = locals.len();
        let base = locals.as_mut_ptr();
        locals.set_len(0);
        if slot >= n {
            crate::release_run(base, n);
            return;
        }
        crate::release_run(base.add(slot + 1), n - slot - 1);
        let at = base.add(slot);
        if !keep_varkw(interp, at) {
            drop(at.read());
        }
        crate::release_run(base, slot);
    }
}

/// The rest of a call whose function's opening tests ran in line in its
/// caller (see `inline::h_inline_rest`): the function, `held` or in the
/// slot `call` says, bound as a direct call's callee over the locals at
/// `from`, which move, and run through its body `native` from the
/// instruction `pc`, no operands on its stack. Its return is finished as a
/// direct call's (see [`h_direct_leave`]).
///
/// # Safety
///
/// `s` is the caller's live state and a level is free; `code` is the
/// function's, `native` its body, which `from` holds the locals for, and
/// `native` enters at `pc`. With `held` the callable's slot is free.
pub(super) unsafe fn enter_rest(
    s: &mut State,
    native: &super::Native,
    code: &Rc<CodeObject>,
    held: Option<Object>,
    from: *mut Object,
    call: CallAt,
    pc: usize,
) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let interp = &mut *s.interp.cast_mut();
        let rec = &mut *interp.recs.top();
        if rec.st.lazy.is_null() {
            rec.take_slot(interp);
        }
        let nlocals = code.varnames.len();
        let locals: &mut Vec<Object> = &mut *rec.locals;
        // (Its values went at the last return.)
        locals.set_len(0);
        let room = native.need().max(nlocals);
        if (rec.room as usize) < room {
            rec.grow(room);
        }
        let dc = &*s.depth_cell;
        dc.set(dc.get() + 1);
        crate::move_objects(from, rec.st.locals, nlocals);
        (*rec.locals).set_len(nlocals);
        let slot = s.stack.add(call.start());
        if let Some(f) = held {
            slot.write(f);
        }
        let Object::Function(f) = &*slot else {
            unreachable!("a site's callable is a function");
        };
        let fp = Rc::as_ptr(f);
        rec.write_handles(fp, code);
        let cells = if code.cellvars.is_empty() {
            (*fp)
                .lean_cells_ref(code)
                .unwrap_or_else(|| Cells::none())
                .borrowed()
        } else {
            // Its parameters that are cells move into them (see
            // [`enter_more`]).
            (*rec.st.lazy).owns_cells = true;
            rec.extra = true;
            rec.st.clean = false;
            crate::fresh_cells(&interp.spare_cells, &*fp, code, &mut *rec.locals)
        };
        std::ptr::write(&raw mut (*rec.frame).cells, cells);
        rec.arm(s, call, interp);
        rec.st.pc = pc;
        rec.st.at_start = 0;
        interp.recs.set_top(std::ptr::from_mut(rec).add(1));
        let status = native.run_direct(&mut rec.st, pc);
        rec.st.at_start = 1;
        h_direct_leave(s, &raw mut rec.st, status)
    }
}

/// [`h_direct_leave`] for a local whose last reference goes, the first `n`
/// still to release.
#[cold]
#[inline(never)]
unsafe fn release_rest(s: &mut State, rec: &mut DirectRec, n: usize) -> u32 {
    // SAFETY: as `h_direct_leave`'s; the first `n` values are still owned.
    unsafe {
        crate::release_run(rec.st.locals, n);
        finish_rest(s, rec)
    }
}

/// [`h_direct_leave`] from past the locals, the function's release going
/// the general way.
#[inline(never)]
unsafe fn finish_rest(s: &mut State, rec: &mut DirectRec) -> u32 {
    // SAFETY: as `h_direct_leave`'s.
    unsafe {
        let interp = &mut *s.interp.cast_mut();
        let start = rec.call.start();
        let slot = s.stack.add(start);
        let callable = slot.read();
        slot.write(rec.st.stack.read());
        // (What the release runs may nest; nothing reads the record after.)
        interp.release(callable);
        interp.recs.set_top(std::ptr::from_mut(rec));
        interp.gil_countdown -= 1;
        // (An inlined body's caller checks for itself, with its frames built
        // by the exit that takes.)
        if (*s.maybe_dead).get() && s.inl_call.is_null() {
            return finalizers_after(s, rec.call, interp);
        }
        s.len = start + 1;
        0
    }
}

/// A clean return's queued finalizers, which may run Python code: the
/// caller's view first.
#[cold]
#[inline(never)]
unsafe fn finalizers_after(st: &mut State, call: CallAt, interp: &mut Interpreter) -> u32 {
    // SAFETY: as `h_direct_leave`'s.
    unsafe {
        let start = call.start();
        let frame = &mut *st.frame;
        frame.stack.set_len(start + 1);
        frame.pc = call.pc() + 1;
        if !st.lazy.is_null()
            && (*st.sw).pending.is_none()
            && super::finalizers_here(st, call.pc() as usize)
        {
            st.len = start + 1;
            return 0;
        }
        super::settle(st);
        let sw = &mut *st.sw;
        let mut tmp = None;
        let (cf, _, cshell) = sw.activation((*sw.inl).len(), &mut tmp);
        interp.flush_lean(&mut *cf, &mut *cshell.cast::<crate::QuietShell<'_>>());
        if interp.drain_if_maybe_dead() && crate::hot_gates::loop_gen() != st.snap_gen {
            sw.pending = Some(crate::CoreExit::Stop(crate::LeafStop::Breaker));
        }
        if sw.pending.is_some() {
            return super::RELOAD;
        }
        st.len = start + 1;
        0
    }
}

/// [`h_direct_leave`] for anything but its common case.
#[inline(never)]
unsafe fn left_slowly(s: &mut State, rec: &mut DirectRec, status: u32) -> u32 {
    // SAFETY: as `h_direct_leave`'s.
    unsafe {
        if status == super::DIRECT_RET && rec.extra {
            if let Some(r) = ctor_left(s, rec) {
                return r;
            }
            if let Some(r) = cells_left(s, rec) {
                return r;
            }
        }
        let status = rec.unpack(status);
        if status == super::INTERP {
            // An entry that got nowhere counts against the entry.
            if let Some(native) = crate::code_vm_ext(&(*rec.frame).code)
                .and_then(|ext| ext.frame_jit.get((*rec.locals).len()))
            {
                native.ran(&rec.st, 0, 0, rec.st.cap, usize::MAX, status);
            }
        }
        leave(s, rec, status, None)
    }
}

/// [`left_slowly`] for a constructor's `__init__` (see
/// [`ctor_enter_framed`]) that returned `None`: [`leave`]'s clean finish
/// with nothing else to do, the instance taking the call's slot and the
/// function released as [`h_direct_leave`] releases it. `None` touched
/// nothing.
///
/// # Safety
///
/// As `h_direct_leave`'s, the record's return a `DIRECT_RET`.
#[inline(always)]
unsafe fn ctor_left(s: &mut State, rec: &mut DirectRec) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let interp = &mut *s.interp.cast_mut();
        if rec.st.lazy.is_null() || rec.st.len != 1 {
            return None;
        }
        let act = &mut *rec.st.lazy;
        if act.init_inst.is_none()
            || !matches!(&*rec.st.stack, Object::None)
            || act.back_for.is_some()
            || act
                .pending_tb
                .as_ref()
                .is_some_and(crate::object::PendingTb::is_held)
            || act.new_init.is_some()
            || act.lru.is_some()
            || (*rec.frame).locals.is_shared()
            || interp.countdown_out(2)
            || crate::hot_gates::loop_gen() != rec.st.snap_gen
        {
            return None;
        }
        interp.lazy_top.set(rec.outer);
        let frame = &mut *rec.frame;
        frame.stack.set_len(0);
        let owns_cells = act.owns_cells;
        crate::release_activation_locals(frame, owns_cells);
        if owns_cells {
            act.owns_cells = false;
            drop(std::ptr::read(&raw const frame.cells));
        }
        let dc = &*s.depth_cell;
        dc.set(dc.get() - 1);
        // (Over the `None` it returned.)
        rec.st.stack.write(act.init_inst.take()?);
        rec.extra = false;
        rec.st.clean = true;
        Some(finish_left(s, rec))
    }
}

/// [`left_slowly`] for a function with cell variables, or a class's
/// `__new__` whose instance needs no `__init__`, that returned with nothing
/// else to do: [`leave`]'s clean finish, the emptied cell vector kept for
/// the next such call (see `Interpreter::spare_cells`). `None` touched
/// nothing.
///
/// # Safety
///
/// As [`ctor_left`]'s.
#[inline(always)]
unsafe fn cells_left(s: &mut State, rec: &mut DirectRec) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let interp = &mut *s.interp.cast_mut();
        if rec.st.lazy.is_null() || rec.st.len != 1 {
            return None;
        }
        let act = &mut *rec.st.lazy;
        if (!act.owns_cells && act.new_args == 0)
            || act.init_inst.is_some()
            || act.back_for.is_some()
            || act
                .pending_tb
                .as_ref()
                .is_some_and(crate::object::PendingTb::is_held)
            || act.new_init.is_some()
            || (act.new_args != 0 && !rec.made_as_is(interp, &*rec.st.stack))
            || act.lru.is_some()
            || (*rec.frame).locals.is_shared()
            || interp.countdown_out(2)
            || crate::hot_gates::loop_gen() != rec.st.snap_gen
        {
            return None;
        }
        interp.lazy_top.set(rec.outer);
        let frame = &mut *rec.frame;
        frame.stack.set_len(0);
        crate::release_activation_locals(frame, true);
        act.new_args = 0;
        if act.owns_cells {
            act.owns_cells = false;
            interp
                .spare_cells
                .keep(std::ptr::read(&raw const frame.cells));
        }
        let dc = &*s.depth_cell;
        dc.set(dc.get() - 1);
        rec.extra = false;
        rec.st.clean = true;
        Some(finish_left(s, rec))
    }
}

/// The end of [`ctor_left`] and [`cells_left`]: the callee's frame emptied,
/// its result, on its stack, takes the call's slot, and the function is
/// released as [`h_direct_leave`] releases it.
///
/// # Safety
///
/// As [`ctor_left`]'s.
#[inline(always)]
unsafe fn finish_left(s: &mut State, rec: &mut DirectRec) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let interp = &mut *s.interp.cast_mut();
        let slot = s.stack.add(rec.call.start());
        if !matches!(&*slot, Object::Function(_))
            || crate::sync::release_gates() & crate::sync::RELEASE_OBSERVER_GATES != 0
        {
            return finish_rest(s, rec);
        }
        // (A function's second word is its count's address; the class
        // holds it.)
        let word = &**slot.cast::<*const std::sync::atomic::AtomicUsize>().add(1);
        if crate::sync::release_gates() != 0 {
            if !crate::rc::release_unless_last(word) {
                return finish_rest(s, rec);
            }
        } else {
            let c = word.load(std::sync::atomic::Ordering::Relaxed);
            if c == 1 {
                return finish_rest(s, rec);
            }
            word.store(c - 1, std::sync::atomic::Ordering::Relaxed);
        }
        slot.write(rec.st.stack.read());
        interp.gil_countdown -= 1;
        interp.recs.set_top(std::ptr::from_mut(rec));
        if (*s.maybe_dead).get() && s.inl_call.is_null() {
            return finalizers_after(s, rec.call, interp);
        }
        s.len = rec.call.start() + 1;
        0
    }
}

/// The end of a call on `rec`, whose native code returned `status`: its
/// return finished here when clean, or whatever it left synced for the
/// core loop. `op` is an instance operator's (see
/// [`super::direct_call`]).
///
/// # Safety
///
/// As `h_direct_leave`'s.
#[inline(always)]
unsafe fn leave(st: &mut State, rec: &mut DirectRec, status: u32, op: Op<'_>) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let interp = &mut *st.interp.cast_mut();
        let status = rec.unpack(status);
        interp.lazy_top.set(rec.outer);
        let rec_at = std::ptr::from_mut(rec);
        if status == super::DIRECT_RET
            && !rec.st.lazy.is_null()
            && rec.st.len == 1
            && !(*rec.frame).locals.is_shared()
            && (!rec.extra || rec.extra_allows_clean(interp))
            && !interp.countdown_out(2)
            && crate::hot_gates::loop_gen() == rec.st.snap_gen
        {
            let r = finish_clean(st, rec, interp);
            if r != 0 {
                if let Some(op) = op {
                    super::op_after_reload(st, op);
                }
            }
            return r;
        }
        // A `__new__` that made an instance of its class, whose `__init__`
        // has native code: that runs next, straight from here.
        if status == super::DIRECT_RET
            && rec.extra
            && !rec.st.lazy.is_null()
            && rec.st.len == 1
            && !(*rec.frame).locals.is_shared()
            && !interp.countdown_out(2)
            && crate::hot_gates::loop_gen() == rec.st.snap_gen
        {
            if let Some(r) = chain_init(st, rec, interp) {
                return r;
            }
        }
        // Anything else is the core loop's to finish: the callee registers
        // first. (The record stays this level's until that's done: anything
        // the core loop's paths run nests above it.)
        let r = left_uncleanly(st, rec, status, op);
        // (An inlined body's frames built during this call were this
        // call's: the record's next call starts without them.)
        rec.st.inl_gone = false;
        interp.recs.set_top(rec_at);
        r
    }
}

/// [`leave`] of a `__new__` entered by [`new_direct`] that returned an
/// instance of its class itself, whose `__init__` has native code: the
/// return finished cleanly, and the `__init__` entered on the call's
/// operands rebuilt from what the construction kept (the instance in the
/// self slot), as [`ctor_direct`] enters one. A stop that finishing calls
/// for (a finalizer to run first) leaves the `__init__` to the core loop's
/// continuation (`Interpreter::core_new_finish`). `None` touched nothing.
///
/// # Safety
///
/// As [`leave`]'s, the record's return clean but for its construction.
#[inline(never)]
unsafe fn chain_init(st: &mut State, rec: &mut DirectRec, interp: &mut Interpreter) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let act = &mut *rec.st.lazy;
        if act.init_inst.is_some()
            || act.lru.is_some()
            || act.back_for.is_some()
            || act
                .pending_tb
                .as_ref()
                .is_some_and(crate::object::PendingTb::is_held)
        {
            return None;
        }
        let ni: &crate::NewInit = act.new_init.as_deref()?;
        let Object::Instance(made) = &*rec.st.stack else {
            return None;
        };
        // `type(obj).__init__` runs: the class's own, or, for an instance of
        // a subclass `__new__` made (`Path.__new__`'s `PosixPath`), that
        // subclass's, from its plan as it is now (`__new__` may have given
        // the class another `__init__`).
        let plan = if std::ptr::eq(made.cls_raw(), Rc::as_ptr(&ni.ty)) {
            interp.instance_plan(&ni.ty)
        } else {
            let made_cls = made.cls();
            if !made_cls.is_subclass_of(&ni.ty) {
                return None;
            }
            interp.instance_plan(&made_cls)
        };
        if plan.init_from_object {
            return None;
        }
        // (The plan's `__init__` as `Interpreter::core_push_init` takes it:
        // a class with its own `__new__` keeps no lean form of it.)
        let Some(Object::Function(init)) = &plan.init_fn else {
            return None;
        };
        // SAFETY: GIL-serialized raw read of the function's code cell.
        let code: &CodeObject = &*init.code.as_ptr();
        if code.is_generator
            || code.is_coroutine
            || code.is_async_generator
            || !Interpreter::lean_code_ok(code)
        {
            return None;
        }
        let argc = ni.ops.len() - 1;
        let kwc = ni.kw.len();
        // A call with keywords binds `__init__` through the permutation of
        // its names tuple (one the call itself carried: any other is the
        // core loop's, see `Interpreter::core_push_init_kw`).
        let args = if kwc == 0 {
            BindArgs::Positional {
                missing: Interpreter::lean_init_missing(init, code, argc + 1)?,
                extended: Interpreter::has_extended_params(code),
            }
        } else {
            let Object::Tuple(names) = &ni.names else {
                return None;
            };
            let (perm, covered) = ctor_kw_perm(init, code, argc + 1, names)?;
            BindArgs::Keywords {
                perm,
                covered,
                kwc,
                argc,
            }
        };
        let cells = !code.cellvars.is_empty() || !code.freevars.is_empty();
        if cells && code.cellvars.is_empty() && init.lean_cells_ref(code).is_none() {
            return None;
        }
        let ext = crate::code_vm_ext(code)?;
        let native: &super::Native = init_native(ext, code)?;
        if !native.enters_at(0) {
            return None;
        }
        // (The function holds its code, and so its native code, from here.)
        let native: *const super::Native = native;
        let init = Rc::clone(init);
        let (start, pc) = (rec.call.start(), rec.call.pc());
        let len = start + 2 + argc + if kwc == 0 { 0 } else { kwc + 1 };
        if len > st.cap {
            return None;
        }
        // Committed: `__new__`'s return finishes.
        let ni = act.new_init.take().expect("checked above");
        let native = &*native;
        if finish_clean(st, rec, interp) != 0 {
            // (The caller's frame is synced, the instance atop its stack.)
            let frame = &mut *st.frame;
            let made = frame.stack.pop().expect("the new instance");
            let sw = &mut *st.sw;
            match interp.core_new_finish(sw, pc as usize, *ni, made) {
                None => {}
                Some(Ok(v)) => (*sw.cur).stack.push(v),
                Some(Err(e)) => {
                    sw.pending = Some(crate::CoreExit::Stop(crate::LeafStop::Raised(e)))
                }
            }
            return Some(super::RELOAD);
        }
        // The `__init__` takes the function's slot, the instance the self
        // slot, and the arguments their places again.
        let slot = st.stack.add(start);
        let inst = slot.read();
        slot.write(Object::Function(init));
        slot.add(1).write(inst.clone());
        let crate::NewInit {
            mut ops,
            mut kw,
            names,
            ..
        } = *ni;
        for (k, v) in ops.drain(1..).enumerate() {
            slot.add(2 + k).write(v);
        }
        drop(ops);
        if kwc != 0 {
            for (k, (_, v)) in kw.drain(..).enumerate() {
                slot.add(2 + argc + k).write(v);
            }
            slot.add(2 + argc + kwc).write(names);
        }
        drop(kw);
        let frame = &mut *st.frame;
        frame.stack.set_len(len);
        frame.pc = pc;
        let Object::Function(f) = &*slot else {
            std::hint::unreachable_unchecked()
        };
        let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
        let dc = &*st.depth_cell;
        if dc.get() + 1 > crate::recursion::recursion_limit() {
            // (The depth `__new__` used is free again: this can't happen
            // unless the limit moved.)
            unreachable!("the depth `__new__` ran at");
        }
        let bound = enter(
            st,
            pc as usize,
            start,
            len,
            Rc::as_ptr(f),
            code_rc,
            true,
            args,
            cells,
            native.need(),
            interp.recs.top(),
            None,
        );
        assert!(bound, "the depth was checked above");
        let rec_at = interp.recs.top();
        let rec = &mut *rec_at;
        std::ptr::write(&raw mut (*rec.st.lazy).init_inst, Some(inst));
        rec.extra = true;
        rec.st.clean = false;
        Some(run(st, rec_at, native, None))
    }
}

/// A clean return, never registered, with its result alone on its stack:
/// the result in the function's slot on the caller's stack (`0`), the
/// record back at rest.
#[inline(always)]
unsafe fn finish_clean(st: &mut State, rec: &mut DirectRec, interp: &mut Interpreter) -> u32 {
    // SAFETY: as `leave`'s.
    unsafe {
        (*rec.frame).stack.set_len(0);
        let owns_cells = rec.extra && (*rec.st.lazy).owns_cells;
        let frame = &mut *rec.frame;
        if frame.code.has_varkeywords && !owns_cells {
            release_keeping_varkw(interp, frame);
        } else {
            crate::release_activation_locals(frame, owns_cells);
        }
        let dc = &*st.depth_cell;
        dc.set(dc.get() - 1);
        if rec.extra {
            rec.finish_extra(interp);
        }
        finish_rest(st, rec)
    }
}

impl DirectRec {
    /// What a clean return has to do past the common case (see
    /// [`DirectRec::extra`]).
    #[cold]
    #[inline(never)]
    unsafe fn finish_extra(&mut self, interp: &mut Interpreter) {
        // SAFETY: the record is armed, its slot its own.
        unsafe {
            let act = &mut *self.st.lazy;
            // A constructor's `__init__` returned `None`: the caller takes
            // the instance.
            if let Some(inst) = act.init_inst.take() {
                self.st.stack.write(inst);
            }
            // A `__new__` whose instance needs no `__init__` (see
            // `extra_allows_clean`): its result is the call's.
            drop(act.new_init.take());
            act.new_args = 0;
            drop(act.back_for.take());
            // A `functools.lru_cache` miss's function returned: its result
            // is stored before the caller takes it.
            if act.lru.is_some() {
                interp.lru_finish(&mut act.lru, &*self.st.stack);
            }
            if act.owns_cells {
                act.owns_cells = false;
                drop(std::ptr::read(&raw const (*self.frame).cells));
            }
            self.extra = false;
            self.st.clean = true;
        }
    }

    /// Whether a return with [`DirectRec::extra`] set can finish cleanly: a
    /// constructor's `__init__` that returned anything but `None` raises.
    ///
    /// # Safety
    ///
    /// The record is armed, unregistered, its result atop its stack.
    #[cold]
    #[inline(never)]
    unsafe fn extra_allows_clean(&self, interp: &Interpreter) -> bool {
        // SAFETY: the caller's contract.
        unsafe {
            let act = &*self.st.lazy;
            let made = &*self.st.stack;
            // (A departed callee's shell waiting for this activation's
            // that nothing else holds anymore can't be asked for its
            // `f_back`: the return drops it.)
            act.back_for
                .as_ref()
                .is_none_or(|(departed, _)| Rc::strong_count(departed) == 1)
                // (No traceback entry it recorded catching still lives.)
                && !act.pending_tb.as_ref().is_some_and(crate::object::PendingTb::is_held)
                && (act.init_inst.is_none() || matches!(made, Object::None))
                && (act.new_args == 0 || self.made_as_is(interp, made))
                && act.new_init.as_ref().is_none_or(|ni| {
                    // An instance of the class itself (or of a subclass of
                    // it) whose `__init__` is `object`'s, which a `__new__`
                    // override skips; or a value of another class, whose
                    // `__init__` never runs (a symbolic `Mul(...)` that
                    // simplifies to a `Pow` or a number).
                    let Object::Instance(i) = made else {
                        return true;
                    };
                    if std::ptr::eq(i.cls_raw(), Rc::as_ptr(&ni.ty)) {
                        return interp.instance_plan(&ni.ty).init_from_object;
                    }
                    let cls = i.cls();
                    !cls.is_subclass_of(&ni.ty) || interp.instance_plan(&cls).init_from_object
                })
        }
    }

    /// Whether `made`, the result of a `__new__` whose construction is its
    /// frame's (see `InlineAct::new_args`), is the call's as it stands:
    /// no `__init__` runs for it (see [`Self::extra_allows_clean`]).
    ///
    /// # Safety
    ///
    /// The record is armed, its frame's locals its own.
    #[inline(always)]
    unsafe fn made_as_is(&self, interp: &Interpreter, made: &Object) -> bool {
        let Object::Instance(i) = made else {
            return true;
        };
        // SAFETY: the caller's contract.
        let Some(Object::Type(ty)) = (unsafe { (*self.frame).locals.slots().first() }) else {
            return false;
        };
        std::ptr::eq(i.cls_raw(), Rc::as_ptr(ty)) || {
            let cls = i.cls();
            !cls.is_subclass_of(ty) || interp.instance_plan(&cls).init_from_object
        }
    }

    /// `status` as [`leave`] takes it: a clean return's ([`super::REC_RET`]
    /// and what the native code's return left out of the state) written
    /// out as any other direct return's.
    #[inline(always)]
    fn unpack(&mut self, status: u32) -> u32 {
        if status as u8 != super::REC_RET as u8 {
            return status;
        }
        self.st.len = 1;
        self.st.pc = (status >> 8 & 0xfff) as usize;
        let last = status >> 20;
        if last != 0 {
            self.st.last = last as usize - 1;
        }
        super::DIRECT_RET
    }
}

/// [`leave`] for a callee that never registered, whose raise none of its
/// handlers covers, while nothing observes frames: its unwinding done here
/// (`Interpreter::unwind_unseen`: the traceback's entry, and a departed
/// shell that keeps its locals), the record back at rest, and the error
/// the caller's to catch (`RAISED`, its state past the call) or the core
/// loop's (`RELOAD`, a finalizer or a breaker being due). The departed
/// shell's caller link is the caller's shell, or waits for it on a caller
/// that runs lazily too (`InlineAct::back_for`). `None` touched nothing.
///
/// # Safety
///
/// As [`leave`]'s, the callee's native code having returned `RAISED`.
#[inline(never)]
unsafe fn raise_unseen(st: &mut State, rec: &mut DirectRec, op: Op<'_>) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let act = rec.st.lazy;
        if act.is_null()
            || rec.st.gen_lazy
            || !rec.st.inl_call.is_null()
            || rec.st.inl_gone
            || rec.st.wait_pc != usize::MAX
            || !rec.st.fold.is_null()
            || rec.st.pc == 0
            || st.sw.is_null()
            || !st.inl_call.is_null()
            || crate::trace::any_observers_active()
            || crate::monitor::unwinds()
        {
            return None;
        }
        let act = &mut *act;
        if act.new_init.is_some() || act.lru.is_some() || act.owns_cells || act.lazy_coro {
            return None;
        }
        // Traceback entries the activation recorded catching (see
        // `super::catch_pending`) take its departed shell below. A
        // re-raise (`suppress_tb_once`) leaves with one of them already
        // its entry for this frame.
        let pending_held = act
            .pending_tb
            .as_ref()
            .is_some_and(crate::object::PendingTb::is_held);
        let fr = &mut *rec.frame;
        let interp = &mut *st.interp.cast_mut();
        let raise_pc = rec.st.pc as u32 - 1;
        if fr.locals.is_shared()
            || interp.exc_info_len() != rec.exc_depth
            || !matches!(
                &rec.st.err,
                Some(crate::RuntimeError::PyException(e)) if !e.suppress_tb_once || pending_held
            )
            || crate::find_handler(&fr.code.exception_table, raise_pc).is_some()
        {
            return None;
        }
        // A probe's hook (`hasattr`, `getattr` with a default) raised an
        // `AttributeError` nothing else holds: the probe drops it, so no
        // traceback is built for it and the frame's locals go now. The
        // record's result is left unbound for the probe to read as the
        // miss (see `super::attr_probe_call`).
        // (A hook that caught an error first, `except KeyError: raise
        // AttributeError(name)`, has traceback entries waiting on the
        // activation, which mark its return rare: dropping the error
        // frees them all where nothing else holds the errors of its chain
        // or their entries. That miss went the full way, a departed frame
        // and a traceback built for the probe to drop: 9,639 instructions
        // a `hasattr` against CPython's 5,200.)
        if matches!(op, Some(MethodOp::HasAttr | MethodOp::GetAttrOr(_)))
            && act.back_for.is_none()
            && (!rec.extra
                || (act.init_inst.is_none()
                    && act.pending_tb.as_ref().is_some_and(|p| {
                        matches!(
                            &rec.st.err,
                            Some(crate::RuntimeError::PyException(e))
                                if drop_frees_pending(&e.instance, p)
                        )
                    })))
            && matches!(
                &rec.st.err,
                Some(crate::RuntimeError::PyException(e))
                    if matches!(&e.instance, Object::Instance(i)
                        if Rc::strong_count(i) == 1
                            && std::ptr::eq(
                                i.cls_raw(),
                                Rc::as_ptr(&crate::builtin_types::builtin_types().attribute_error),
                            ))
            )
        {
            let err = rec.st.err.take();
            let n = rec.st.len;
            rec.st.len = 0;
            fr.stack.set_len(0);
            crate::release_run(rec.st.stack, n);
            crate::release_activation_locals(fr, false);
            let dc = &*st.depth_cell;
            dc.set(dc.get() - 1);
            if let Some(crate::RuntimeError::PyException(mut exc)) = err {
                let instance = std::mem::replace(&mut exc.instance, Object::None);
                interp.release(instance);
            }
            // (Its entries went with the error.)
            debug_assert!(!act
                .pending_tb
                .as_ref()
                .is_some_and(crate::object::PendingTb::is_held));
            drop(act.pending_tb.take());
            if rec.extra {
                rec.finish_extra(interp);
            }
            rec.st.stack.write(Object::Unbound);
            let r = finish_rest(st, rec);
            if r != 0 {
                if let Some(op) = op {
                    super::op_after_reload(st, op);
                }
            }
            return Some(r);
        }
        // A plain call whose caller catches the raise in a clause that
        // can't observe it (see `blind_swallow`).
        if op.is_none() && act.back_for.is_none() && !rec.extra && act.init_inst.is_none() {
            if let Some(r) = blind_swallow(st, rec) {
                return Some(r);
            }
        }
        let (pc, start) = (rec.call.pc(), rec.call.start());
        let caller_frame = &mut *st.frame;
        // An attribute hook's error takes the read's name and receiver on
        // the way (as `Interpreter::attr_hook_context` gives them): the
        // receiver, held across the unwinding.
        let ins = caller_frame.code.instructions.get(pc as usize)?;
        let loads = matches!(
            ins.op,
            weavepy_compiler::OpCode::LoadAttr | weavepy_compiler::OpCode::LoadMethodAttr
        );
        let hook = if loads && fr.code.arg_count == 2 {
            match fr.locals.slots().first() {
                Some(recv @ Object::Instance(_)) => caller_frame
                    .code
                    .names
                    .get(ins.arg as usize)
                    .map(|name| (recv.clone(), name)),
                _ => None,
            }
        } else {
            None
        };
        // The caller's shell, or a caller that has none to have yet.
        let caller_shell = if st.lazy.is_null() {
            if !std::ptr::eq((*st.sw).cur, st.frame) {
                return None;
            }
            Some(interp.spine_top_for(caller_frame)?)
        } else {
            if !super::runs_alone(st) {
                return None;
            }
            // (A departed callee's shell it waits on that nothing else
            // holds goes now: see `DirectRec::extra_allows_clean`.)
            match &(*st.lazy).back_for {
                Some((departed, _)) if Rc::strong_count(departed) > 1 => return None,
                Some(_) => drop((*st.lazy).back_for.take()),
                None => {}
            }
            None
        };
        // Committed.
        let Some(crate::RuntimeError::PyException(mut exc)) = rec.st.err.take() else {
            std::hint::unreachable_unchecked()
        };
        let shell = interp.unwind_unseen(fr, &mut exc, raise_pc);
        if let Some((departed, _)) = act.back_for.take() {
            departed.depart(Some(&shell));
        }
        if let Some(pending) = act.pending_tb.take() {
            if pending_held {
                crate::object::PendingTb::adopt(pending, &shell);
            }
        }
        // A re-raise's original raise offset is the frame's line (PEP 626;
        // see `super::h_reraise`).
        if let Some(orig) = fr.exc.as_mut().and_then(|e| e.pending_lasti.take()) {
            shell
                .lasti
                .store(orig, std::sync::atomic::Ordering::Relaxed);
        }
        match &caller_shell {
            Some(caller) => {
                caller.lasti.store(pc, std::sync::atomic::Ordering::Relaxed);
                shell.depart(Some(caller));
            }
            None => {
                shell.depart(None);
                (*st.lazy).back_for = Some((shell.clone(), pc));
                // (An awaited body's end looks for itself.)
                if st.in_rec {
                    mark_rare(st);
                }
            }
        }
        drop(shell);
        drop(caller_shell);
        // The record back at rest, on the frame's fresh locals.
        rec.locals = fr.locals.storage();
        rec.locals_count = crate::rc::strong_word(Rc::as_ptr(fr.locals.shared()));
        let n = rec.st.len;
        rec.st.len = 0;
        fr.stack.set_len(0);
        rec.note_buffers();
        rec.extra = false;
        rec.st.clean = true;
        let dc = &*st.depth_cell;
        dc.set(dc.get() - 1);
        if let Some(last) = rec.call.last() {
            st.last = last;
        }
        // What the call still held: its operands, a constructor's instance,
        // the function.
        crate::release_run(rec.st.stack, n);
        act.new_args = 0;
        if let Some(inst) = act.init_inst.take() {
            interp.release(inst);
        }
        let callable = st.stack.add(start).read();
        interp.release(callable);
        let err = crate::RuntimeError::PyException(exc);
        if let Some((recv, name)) = hook {
            interp.attr_error_context(&err, &recv, name);
            interp.release(recv);
        }
        // (An operator's error is its helper's to look at first: the default
        // that a `getattr` has for it, say. What is due waits for the next
        // check.)
        if op.is_none() && ((*st.maybe_dead).get() || crate::hot_gates::loop_gen() != st.snap_gen) {
            caller_frame.stack.set_len(start);
            caller_frame.pc = pc + 1;
            super::settle(st);
            (*st.sw).pending = Some(crate::CoreExit::Stop(crate::LeafStop::Raised(err)));
            return Some(super::RELOAD);
        }
        st.err = Some(err);
        st.len = start;
        st.pc = pc as usize + 1;
        Some(super::RAISED)
    }
}

/// [`raise_unseen`] for a plain `CALL` whose caller catches the raise in
/// a clause that can't observe the exception (see
/// `Interpreter::blind_catch`), when nothing else holds it: no traceback
/// entry and no shell are built for the callee. The caller's clause runs
/// first, then the callee's stack, the exception and the callee's locals
/// go, in the order the unwinding, the clause's `POP_EXCEPT` and the
/// traceback's end would have released them. The caller's state is left
/// past the clause and marked caught (`RAISED`, for `super::h_catch` to
/// go on from); `None` touched nothing.
///
/// # Safety
///
/// As [`raise_unseen`]'s, past its checks.
#[inline(never)]
unsafe fn blind_swallow(st: &mut State, rec: &mut DirectRec) -> Option<u32> {
    // SAFETY: the caller's contract.
    unsafe {
        let Some(crate::RuntimeError::PyException(e)) = &rec.st.err else {
            return None;
        };
        let Object::Instance(inst) = &e.instance else {
            return None;
        };
        if Rc::strong_count(inst) != 1 {
            return None;
        }
        let cls: *const crate::types::TypeObject = inst.cls_raw();
        let (pc, start) = (rec.call.pc(), rec.call.start());
        let caller_frame = &mut *st.frame;
        // (A subscript's `__getitem__` raises straight to its caller, as a
        // call's callee does: no fallback runs for it, unlike an attribute
        // read's `__getattr__`. Either leaves the callable at `start`.)
        if !matches!(
            caller_frame.code.instructions.get(pc as usize)?.op,
            weavepy_compiler::OpCode::Call | weavepy_compiler::OpCode::BinarySubscr
        ) {
            return None;
        }
        let interp = &mut *st.interp.cast_mut();
        // (The caller's stack still holds the callable at `start`: the
        // catch releases it with whatever else lies above the handler's
        // depth.)
        let (len, end) = interp.blind_catch(
            caller_frame,
            st.locals,
            st.stack,
            start + 1,
            st.cap,
            pc,
            &*cls,
        )?;
        let fr = &mut *rec.frame;
        let err = rec.st.err.take();
        let n = rec.st.len;
        rec.st.len = 0;
        fr.stack.set_len(0);
        crate::release_run(rec.st.stack, n);
        if let Some(crate::RuntimeError::PyException(mut exc)) = err {
            let instance = std::mem::replace(&mut exc.instance, Object::None);
            interp.release(instance);
        }
        crate::release_activation_locals(fr, false);
        let dc = &*st.depth_cell;
        dc.set(dc.get() - 1);
        st.len = len;
        st.pc = end as usize + 1;
        st.last = end as usize;
        st.caught = true;
        Some(super::RAISED)
    }
}

/// Whether releasing `exc`, which nothing else holds, frees every
/// traceback entry pending on `p` (see `object::PendingTb`): each error of
/// its `__context__` chain held by the one before alone, each traceback
/// held by its error or the entry before alone, and the entries on `p`
/// among them all of `p`'s. `false` for a chain with a `__cause__`, or
/// past sixteen errors.
fn drop_frees_pending(exc: &Object, p: &Rc<crate::object::PendingTb>) -> bool {
    let Object::Instance(first) = exc else {
        return false;
    };
    let mut want = Rc::strong_count(p) - 1;
    let mut cur: *const crate::types::PyInstance = Rc::as_ptr(first);
    for _ in 0..16 {
        // SAFETY: `cur` is the first error, which the caller holds, or one
        // its chain holds while nothing runs.
        let step = unsafe { &*cur }.exc_links(|tb, context, cause| {
            if !matches!(cause, None | Some(Object::None)) {
                return None;
            }
            let found = match tb {
                None | Some(Object::None) => 0,
                Some(Object::Traceback(t)) if Rc::strong_count(t) == 1 => {
                    crate::object::pending_entries(t, p)?
                }
                _ => return None,
            };
            let next = match context {
                None | Some(Object::None) => None,
                Some(Object::Instance(c)) if Rc::strong_count(c) == 1 => Some(Rc::as_ptr(c)),
                _ => return None,
            };
            Some((found, next))
        });
        let Some(Some((found, next))) = step else {
            return false;
        };
        want = match want.checked_sub(found) {
            Some(w) => w,
            None => return false,
        };
        match next {
            None => return want == 0,
            Some(c) => cur = c,
        }
    }
    false
}

/// Send the return of the record whose callee's state is `st` through
/// its rare fields (see [`DirectRec::extra`]).
///
/// # Safety
///
/// `st` is a record's callee's state (`in_rec`).
pub(super) unsafe fn mark_rare(st: &mut State) {
    // SAFETY: a record's state is its first field (see `DirectRec`).
    unsafe {
        let rec = &mut *std::ptr::from_mut(st).cast::<DirectRec>();
        rec.extra = true;
        rec.st.clean = false;
    }
}

/// [`leave`] when the return isn't clean.
#[cold]
#[inline(never)]
unsafe fn left_uncleanly(st: &mut State, rec: &mut DirectRec, status: u32, op: Op<'_>) -> u32 {
    // SAFETY: as `leave`'s.
    unsafe {
        if status == super::RAISED {
            if let Some(r) = raise_unseen(st, rec, op) {
                return r;
            }
        }
        super::register_lazy(&mut rec.st);
        let (pc, start) = (rec.call.pc(), rec.call.start());
        let callee = rec.st.frame;
        super::direct_done::<false>(
            st,
            pc as usize,
            start,
            callee,
            0,
            std::ptr::null_mut(),
            op,
            status,
            &mut rec.st,
        )
    }
}

/// Run the callee bound on `rec_at` through its native body `native`, from
/// its start, and finish its return (see [`leave`]).
///
/// # Safety
///
/// As [`enter`]'s, with `rec_at` what it bound.
#[inline(always)]
pub(super) unsafe fn run(
    st: &mut State,
    rec_at: *mut DirectRec,
    native: &super::Native,
    op: Op<'_>,
) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let rec = &mut *rec_at;
        (*st.interp).recs.set_top(rec_at.add(1));
        let status = native.run_direct(&mut rec.st, 0);
        leave(st, rec, status, op)
    }
}
