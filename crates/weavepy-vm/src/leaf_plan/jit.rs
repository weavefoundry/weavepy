//! Native code for leaf plans.
//!
//! A plan that keeps running is compiled, once per effect mode, into a
//! function over the same registers: each register is a pair of SSA
//! variables holding the [`V`] tag and payload words; moves, constants,
//! jumps, and scalar compares, truth tests and arithmetic run in line; so
//! do the common hits of a site's caches (an instance field, a method, a
//! class constant, a module global), which their helpers fill; and every
//! other operation calls a helper that runs the interpreter's own
//! implementation of it. Whatever the native code or a helper can't
//! settle declines the evaluation exactly where the interpreter's runner
//! would, so a native plan keeps the runner's contract: a result, or
//! nothing observable.
//!
//! A method call whose site last resolved a pure leaf is compiled with the
//! callee's plan in line, behind a guard on the function and its code; any
//! other call goes through [`Interpreter::leaf_eval_nested`] (and so runs
//! natively too once the callee's own plan is compiled).

use super::{
    binary, compare, hash_items, is_same, items_compare, new_container, new_slice, new_tuple, norm,
    plan_store, same_plain_class, subscr, truth, unary, LeafPlan, LeafRet, Op, Owned, Pending,
    NEST, V,
};
use crate::object::{Object, PyFunction};
use crate::sync::Rc;
use crate::{CodeConstObjects, Interpreter};
use weavepy_codegen::ir::condcodes::{FloatCC, IntCC};
use weavepy_codegen::{
    types, AbiParam, Block, Function, FunctionBuilder, MemFlags, SigRef, Signature, StackSlotData,
    StackSlotKind, Value, Variable,
};
use weavepy_compiler::{BinOpKind, CodeObject, CompareKind};

/// Evaluations of a plan (per effect mode) before it is compiled. A
/// compile costs 0.5 to 0.8 million instructions for a five-op getter
/// or a fifteen-op key function (measured under callgrind) and saves
/// 350 to 430 per evaluation, so it pays for itself after some 1,700
/// runs: a plan compiles once interpreting it has cost about what
/// compiling would (the rent-or-buy rule), so a short run doesn't pay
/// for code it never amortizes, and a long one loses little. (The
/// estimate is the common case's. A plan that inlines callees costs up
/// to 1.7 million, and one whose work is all property reads and calls
/// saves next to nothing, the helpers being the interpreter's own:
/// `fractions.Fraction.__str__` is both.)
const WARM_RUNS: u32 = 2_500;

/// Each object tag's register tag: `T_R` but for the scalars' (see
/// [`Lower::norm`]).
static NORM_TAGS: std::sync::OnceLock<[u8; 256]> = std::sync::OnceLock::new();

/// How deep callee plans are compiled in line.
const INLINE_DEPTH: u8 = 2;

/// The `repr(u64)` discriminants of [`V`]'s variants, in declaration order.
const T_FN: u64 = 0;
const T_BI: u64 = 1;
const T_NULL: u64 = 2;
const T_R: u64 = 3;
const T_I: u64 = 4;
const T_F: u64 = 5;
const T_B: u64 = 6;
const T_N: u64 = 7;

/// A compiled plan: `(ctx, argument words) -> status`, where `0` returned
/// (the result's words in `ctx.out`), [`STOPPED`] ended an iterator step
/// as exhausted, and anything else declined.
/// The status of a frameless iterator step that ended at a bare `raise
/// StopIteration` (see `Op::StopIter`).
const STOPPED: u32 = 2;

type NativeFn = unsafe extern "C" fn(*mut Ctx<'static>, *const u64) -> u32;

/// A plan's native code and what it was compiled against.
pub(super) struct Native {
    func: NativeFn,
    /// The deepest in-line callee (the evaluation needs that much room
    /// below the recursion limit).
    depth: u8,
    /// The in-line callees' frame descriptors, which the code addresses,
    /// and what keeps their identity guards sound: a function's
    /// allocation stays reserved (so no other function takes its
    /// address), and its code stays alive. (Not the plan's own code,
    /// which owns the plan: a count held here would keep the two alive
    /// for good.)
    // Boxed: the code embeds each descriptor's address.
    #[allow(clippy::vec_box)]
    _frames: Vec<Box<Frame>>,
    _keep: Vec<(crate::sync::Weak<PyFunction>, Option<Rc<CodeObject>>)>,
    /// The attribute and global sites' caches, which the code addresses.
    #[allow(clippy::vec_box)]
    _fields: Vec<Box<FieldCache>>,
    #[allow(clippy::vec_box)]
    _globals: Vec<Box<GlobalCache>>,
    #[allow(clippy::vec_box)]
    _methods: Vec<Box<MethodCache>>,
    #[allow(clippy::vec_box)]
    _calls: Vec<Box<CallCache>>,
}

/// An attribute site's split-field positions by receiver class version:
/// a site several classes reach (methods a base class shares) keeps one
/// for each. A version names one class in one state, and a class's shared
/// names never move, so a hit needs only the instance to hold the field.
///
/// An entry may instead name a `__slots__` member's position in its
/// class's slot layout (see [`SLOT_FIELD`]), with the layout's word in
/// the parallel `layouts` entry.
#[derive(Default)]
pub(super) struct FieldCache {
    entries: [std::cell::Cell<(u64, u32)>; 4],
    layouts: [std::cell::Cell<usize>; 4],
    next: std::cell::Cell<u8>,
    texts: [std::cell::OnceCell<ClassText>; 4],
}

/// A class's string constant an attribute site read through an instance
/// (`self.prefix`), under the class's version: the value, how many of the
/// class's shared names come before its name (see [`MethodCache`]), and
/// those names. Set once and never replaced, so an evaluation may borrow
/// it.
struct ClassText {
    ver: u64,
    limit: usize,
    keys: usize,
    value: Object,
}

impl FieldCache {
    /// The site's string constant for `inst`'s class, when `inst` can't
    /// shadow it.
    #[inline]
    fn text(&self, inst: &crate::types::PyInstance, ver: crate::types::Peeked) -> Option<&Object> {
        for e in &self.texts {
            let e = e.get()?;
            if e.ver == ver {
                // SAFETY: a read that runs no code.
                let split = unsafe { inst.dict.split_cell().peek() }?;
                let (keys, n) = split.keys_and_len();
                let clear =
                    inst.dict.published().is_none() && (n == 0 || (keys == e.keys && n <= e.limit));
                return clear.then_some(&e.value);
            }
        }
        None
    }

    /// Remember `value`, read by the general path for `inst`'s class.
    #[cold]
    fn note_text(
        &self,
        inst: &crate::types::PyInstance,
        ext: &CodeConstObjects,
        i: usize,
        value: &Object,
    ) {
        let cls = inst.cls_raw();
        // (Read as a memo of the class's data: a store to it moves on.)
        let ver = cls.attr_version.get();
        let (Some(Object::Str(n)), Some(&hash)) = (ext.name_objs.get(i), ext.name_hashes.get(i))
        else {
            return;
        };
        if ver == 0 || !matches!(value, Object::Str(_)) {
            return;
        }
        // SAFETY: a read that runs no code.
        let Some(split) = (unsafe { inst.dict.split_cell().peek() }) else {
            return;
        };
        let (keys, n_held) = split.keys_and_len();
        if n_held == 0 || keys == 0 {
            return;
        }
        let limit = cls.shared_keys.get().map_or(0, |k| k.names_before(n, hash));
        if let Some(free) = self.texts.iter().find(|e| e.get().is_none()) {
            let _ = free.set(ClassText {
                ver,
                limit,
                keys,
                value: value.clone(),
            });
        }
    }
}

/// A global site's value as register words, with the globals stamp it
/// was read under (process-unique, so it names the dict and its key
/// layout: the entry stays put) and the global value epoch (which an
/// in-place rebinding advances). A builtin's also records the builtins
/// stamp (`0` for a module global): the name must still be missing from
/// the globals, and the builtins unchanged. Native code reads it in line.
#[derive(Default)]
#[repr(C)]
pub(super) struct GlobalCache {
    stamp: std::cell::Cell<u64>,
    epoch: std::cell::Cell<u64>,
    tag: std::cell::Cell<u64>,
    pay: std::cell::Cell<u64>,
    bstamp: std::cell::Cell<u64>,
}

const GC_STAMP: i32 = std::mem::offset_of!(GlobalCache, stamp) as i32;
const GC_EPOCH: i32 = std::mem::offset_of!(GlobalCache, epoch) as i32;
const GC_TAG: i32 = std::mem::offset_of!(GlobalCache, tag) as i32;
const GC_PAY: i32 = std::mem::offset_of!(GlobalCache, pay) as i32;
const GC_BSTAMP: i32 = std::mem::offset_of!(GlobalCache, bstamp) as i32;
/// Where native code finds the interpreter, and in it the flag a builtin's
/// cached read also requires clear.
const CTX_INTERP: i32 = std::mem::offset_of!(Ctx<'static>, interp) as i32;
const I_MISSING: i32 = std::mem::offset_of!(Interpreter, globals_missing_any) as i32;
/// Where native code finds the evaluation's own function.
const TOP_F_OFFSET: i32 = TOP_OFFSET + std::mem::offset_of!(Frame, f) as i32;
/// Where a function holds its globals and its builtins (each one
/// pointer: native code compares them as words).
const F_GLOBALS: i32 = std::mem::offset_of!(PyFunction, globals) as i32;
const F_BUILTINS: i32 = std::mem::offset_of!(PyFunction, builtins) as i32;
const _: () = assert!(
    std::mem::size_of::<Rc<crate::sync::RefCell<crate::object::DictData>>>()
        == std::mem::size_of::<usize>()
);

/// A class-attribute stamp's scalar tags (see `class_attr_fill`) and the
/// register tags of the values they hold.
const CLASS_ATTR_SCALARS: [(u64, u64); 4] = [
    (crate::CLASS_ATTR_INT, T_I),
    (crate::CLASS_ATTR_FLOAT, T_F),
    (crate::CLASS_ATTR_BOOL, T_B),
    (crate::CLASS_ATTR_NONE, T_N),
];

/// A method site's latest resolutions, which native code reads in line:
/// for an instance receiver, its class's version, the function, and how
/// many of the class's shared names (from the first) come before the
/// method's name, so an instance holding no more fields than that can't
/// shadow it; for a class receiver, its version and the function called
/// with an empty self slot. Versions are process-unique (one class in one
/// state), so an equal one means the same resolution. For a built-in
/// type's value (`s.lower()`), its tag byte and the method's body, which
/// `bi_held` keeps alive.
#[repr(C)]
pub(super) struct MethodCache {
    inst_ver: std::cell::Cell<u64>,
    inst_func: std::cell::Cell<u64>,
    inst_limit: std::cell::Cell<u64>,
    type_ver: std::cell::Cell<u64>,
    type_func: std::cell::Cell<u64>,
    bi_func: std::cell::Cell<u64>,
    /// (Past any byte while unset.)
    bi_tag: std::cell::Cell<u32>,
    bi_held: std::cell::Cell<Option<Rc<crate::object::BuiltinFn>>>,
}

impl MethodCache {
    fn new() -> MethodCache {
        let zero = || std::cell::Cell::new(0);
        MethodCache {
            inst_ver: zero(),
            inst_func: zero(),
            inst_limit: zero(),
            type_ver: zero(),
            type_func: zero(),
            bi_func: zero(),
            bi_tag: std::cell::Cell::new(u32::MAX),
            bi_held: std::cell::Cell::new(None),
        }
    }
}

/// The builtin a call site last called through the general lookup of its
/// leaf kind (`Interpreter::leaf_pure_builtin`), and that kind: the next
/// call of the same one goes straight to it.
#[derive(Default)]
pub(super) struct CallCache {
    b: std::cell::Cell<usize>,
    kind: std::cell::Cell<Option<crate::LeafKind>>,
    held: std::cell::Cell<Option<Rc<crate::object::BuiltinFn>>>,
}

/// A count on the builtin at `b`.
///
/// # Safety
///
/// `b` is a live builtin's `Rc` allocation (as every builtin function
/// value's is).
unsafe fn held_builtin(b: *const crate::object::BuiltinFn) -> Rc<crate::object::BuiltinFn> {
    // SAFETY: the caller's contract; the count taken is the handle's.
    unsafe {
        Rc::increment_strong_count(b);
        Rc::from_raw(b)
    }
}

const MC_BI_FUNC: i32 = std::mem::offset_of!(MethodCache, bi_func) as i32;
const MC_BI_TAG: i32 = std::mem::offset_of!(MethodCache, bi_tag) as i32;
const MC_INST_VER: i32 = std::mem::offset_of!(MethodCache, inst_ver) as i32;
const MC_INST_FUNC: i32 = std::mem::offset_of!(MethodCache, inst_func) as i32;
const MC_INST_LIMIT: i32 = std::mem::offset_of!(MethodCache, inst_limit) as i32;
const MC_TYPE_VER: i32 = std::mem::offset_of!(MethodCache, type_ver) as i32;
const MC_TYPE_FUNC: i32 = std::mem::offset_of!(MethodCache, type_func) as i32;

// SAFETY: the descriptors name immutable code objects and reserved
// function allocations; native code is only entered with the GIL held.
unsafe impl Send for Native {}
// SAFETY: as above.
unsafe impl Sync for Native {}

/// `v` as its tag and payload words (the unused payload bytes zeroed).
#[inline(always)]
fn words(v: V) -> [u64; 2] {
    match v {
        V::Fn(p) => [T_FN, p as u64],
        V::Bi(p) => [T_BI, p as u64],
        V::Null => [T_NULL, 0],
        V::R(p) => [T_R, p as u64],
        V::I(i) => [T_I, i as u64],
        V::F(x) => [T_F, x.to_bits()],
        V::B(b) => [T_B, u64::from(b)],
        V::N => [T_N, 0],
    }
}

/// The value with tag `t` and payload `p`.
#[inline(always)]
fn value(t: u64, p: u64) -> V {
    match t {
        T_FN => V::Fn(p as *const PyFunction),
        T_BI => V::Bi(p as *const crate::object::BuiltinFn),
        T_NULL => V::Null,
        T_R => V::R(p as *const Object),
        T_I => V::I(p as i64),
        T_F => V::F(f64::from_bits(p)),
        T_B => V::B((p & 0xff) != 0),
        _ => V::N,
    }
}

/// Whether the discriminants above are `V`'s (checked once, before any
/// plan compiles).
fn tags_match() -> bool {
    let tag = |v: V| {
        // SAFETY: `V` is `repr(u64)`: its first word is the discriminant,
        // always initialized.
        unsafe { *std::ptr::from_ref(&v).cast::<u64>() }
    };
    tag(V::Fn(std::ptr::null())) == T_FN
        && tag(V::Bi(std::ptr::null())) == T_BI
        && tag(V::Null) == T_NULL
        && tag(V::R(std::ptr::null())) == T_R
        && tag(V::I(0)) == T_I
        && tag(V::F(0.0)) == T_F
        && tag(V::B(false)) == T_B
        && tag(V::N) == T_N
        && std::mem::size_of::<V>() == 16
}

/// What one frame of an evaluation runs: the code (its caches), its
/// constants and namespaces' function.
#[repr(C)]
pub(super) struct Frame {
    code: *const CodeObject,
    ext: *const CodeConstObjects,
    f: *const PyFunction,
}

impl Frame {
    /// # Safety
    ///
    /// The frame's code and function are alive (the evaluation's own, or
    /// an in-line callee whose guard passed).
    #[inline(always)]
    unsafe fn parts<'a>(&self) -> (&'a CodeObject, &'a CodeConstObjects, &'a PyFunction) {
        // SAFETY: forwarded contract.
        unsafe { (&*self.code, &*self.ext, &*self.f) }
    }
}

/// One native evaluation's state, shared with the helpers.
#[repr(C)]
pub(super) struct Ctx<'a> {
    /// A helper's result words (a method load's two values; a return's
    /// first).
    out: [u64; 4],
    /// The evaluation's own frame.
    top: Frame,
    interp: &'a Interpreter,
    args: &'a [*const Object],
    owned: Owned,
    pend: Pending,
    nest: u8,
    /// Set by a declining subscript whose index miss ends the legacy
    /// sequence step the evaluation is (see `miss_ends_step`).
    stop: bool,
}

impl Ctx<'_> {
    #[inline(always)]
    fn put(&mut self, v: V) {
        let [t, p] = words(v);
        self.out[0] = t;
        self.out[1] = p;
    }
}

/// `ctx.top`'s offset (native code passes the evaluation's own frame by
/// address).
const TOP_OFFSET: i32 = 32;
/// Where native code finds the count of buffered stores, and a field
/// cache's first entry's version and position.
const PEND_N_OFFSET: i32 =
    (std::mem::offset_of!(Ctx<'static>, pend) + std::mem::offset_of!(Pending, n)) as i32;
const FIELD_VER_OFFSET: i32 =
    (std::mem::offset_of!(FieldCache, entries) + std::mem::offset_of!((u64, u32), 0)) as i32;
const FIELD_IDX_OFFSET: i32 =
    (std::mem::offset_of!(FieldCache, entries) + std::mem::offset_of!((u64, u32), 1)) as i32;
const FIELD_LAYOUT_OFFSET: i32 = std::mem::offset_of!(FieldCache, layouts) as i32;
const _: () = assert!(std::mem::offset_of!(Ctx<'static>, top) == TOP_OFFSET as usize);

/// Run `plan`'s native code for one evaluation, compiling it once it is
/// warm: `None` when it has none (the interpreter's runner evaluates),
/// otherwise the evaluation's outcome.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn run<const EFFECT: bool>(
    interp: &Interpreter,
    code: &CodeObject,
    ext: &CodeConstObjects,
    plan: &LeafPlan,
    f: &PyFunction,
    args: &[*const Object],
    nest: u8,
) -> Option<Option<LeafRet>> {
    let slot = &plan.native[usize::from(EFFECT)];
    let native = match slot.get() {
        Some(Some(native)) => native,
        Some(None) => return None,
        None => {
            if plan.runs.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < WARM_RUNS
                || crate::tier2::jit_off_for_process()
                || crate::gil::free_threading_enabled()
            {
                return None;
            }
            slot.get_or_init(|| {
                // SAFETY: a function value is always an `Rc` allocation
                // (`Object::Function`), alive for this evaluation: the
                // count taken here is released with the handle.
                let f = unsafe {
                    Rc::increment_strong_count(std::ptr::from_ref(f));
                    Rc::from_raw(std::ptr::from_ref(f))
                };
                compile(code, ext, plan, &f, EFFECT)
            })
            .as_ref()?
        }
    };
    enter::<EFFECT>(
        interp,
        native,
        (code, ext, plan, f),
        args,
        nest,
        crate::recursion::current_depth(),
    )
}

/// [`run`] for a plan whose native code is already compiled, with the
/// caller's recursion `depth` in hand: `None` when there is no native
/// code (yet), otherwise the evaluation's outcome.
#[inline(always)]
pub(super) fn run_compiled<const EFFECT: bool>(
    interp: &Interpreter,
    code: &CodeObject,
    ext: &CodeConstObjects,
    plan: &LeafPlan,
    f: &PyFunction,
    args: &[*const Object],
    depth: usize,
) -> Option<Option<LeafRet>> {
    let native = plan.native[usize::from(EFFECT)].get()?.as_ref()?;
    enter::<EFFECT>(interp, native, (code, ext, plan, f), args, 0, depth)
}

/// [`run_compiled`] of code already found (see [`super::SettledLeaf`]).
#[inline(always)]
pub(super) fn run_native<const EFFECT: bool>(
    interp: &Interpreter,
    native: &Native,
    parts: (&CodeObject, &CodeConstObjects, &LeafPlan, &PyFunction),
    args: &[*const Object],
    depth: usize,
) -> Option<Option<LeafRet>> {
    enter::<EFFECT>(interp, native, parts, args, 0, depth)
}

/// One evaluation of `native` (see [`run`]), at recursion depth `depth`.
#[inline(always)]
fn enter<const EFFECT: bool>(
    interp: &Interpreter,
    native: &Native,
    (code, ext, plan, f): (&CodeObject, &CodeConstObjects, &LeafPlan, &PyFunction),
    args: &[*const Object],
    nest: u8,
    depth: usize,
) -> Option<Option<LeafRet>> {
    // In-line callees run where the interpreter would nest frames: near
    // the recursion limit, it decides.
    if depth + usize::from(nest) + usize::from(native.depth) + 1
        >= crate::recursion::recursion_limit()
    {
        return None;
    }
    // (Only the arguments' words are written: the code reads no others.)
    let mut aw = [const { std::mem::MaybeUninit::<[u64; 2]>::uninit() }; 8];
    for (w, &a) in aw.iter_mut().zip(args) {
        w.write(words(norm(a)));
    }
    let mut ctx = Ctx {
        out: [0; 4],
        top: Frame { code, ext, f },
        interp,
        args,
        owned: Owned::new(),
        pend: Pending::new(),
        nest,
        stop: false,
    };
    // SAFETY: the code was compiled from `plan` with this signature; the
    // context and the argument words outlive the call, and the lifetime
    // is only erased for its duration.
    let status = unsafe {
        (native.func)(
            std::ptr::from_mut(&mut ctx).cast::<Ctx<'static>>(),
            aw.as_ptr().cast::<u64>(),
        )
    };
    if status != 0 {
        // A frameless iterator step's bare `raise StopIteration` (see
        // `Op::StopIter`): the stores buffered ahead of it land first, as
        // a return's do (one that can't declines with nothing done).
        if status == STOPPED {
            if ctx.pend.n > 0
                && interp
                    .plan_finish::<EFFECT>(code, ext, plan, &ctx.owned, &mut ctx.pend, V::N)
                    .is_none()
            {
                return Some(None);
            }
            return Some(Some(LeafRet::Owned(Object::Unbound)));
        }
        if ctx.stop {
            return Some(Some(LeafRet::Owned(Object::Unbound)));
        }
        return Some(None);
    }
    let v = value(ctx.out[0], ctx.out[1]);
    // In place: registers point into the scratch, which must not move.
    let r = interp.plan_finish::<EFFECT>(code, ext, plan, &ctx.owned, &mut ctx.pend, v);
    // (Usually nothing is held or buffered: no drop call then.)
    if ctx.owned.n == 0 && ctx.pend.n == 0 {
        std::mem::forget(ctx);
    }
    Some(r)
}

// ---- helpers (the interpreter's operations, for native code) ----------

/// The context behind a native plan's first parameter.
///
/// # Safety
///
/// `ctx` is the live context [`run`] passed to the native code.
#[inline(always)]
unsafe fn cx<'a>(ctx: *mut Ctx<'static>) -> &'a mut Ctx<'a> {
    // SAFETY: forwarded contract.
    unsafe { &mut *ctx.cast::<Ctx<'a>>() }
}

/// A frame's stamp slots (its global and class attribute caches).
#[inline(always)]
fn stamps(ext: &CodeConstObjects) -> crate::Sites<'_, crate::StampSlot> {
    ext.stamp_sites()
}

/// `Op::StopIter`: `0` when the raise of the value in words `(t, p)`
/// ends the evaluation as an exhausted iterator step (see
/// `stop_ends_step`; the stores buffered ahead of it land in [`run`]);
/// `1` to decline.
unsafe extern "C" fn h_stop_iter(ctx: *mut Ctx<'static>, t: u64, p: u64) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    // SAFETY: the evaluation's own frame is live.
    let (code, _, _) = unsafe { c.top.parts() };
    let lands = c.pend.n == 0 || c.interp.leaf_stop.get().2;
    u32::from(!(lands && super::stop_ends_step(c.interp, code, c.nest, c.args, value(t, p))))
}

unsafe extern "C" fn h_global(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    slot: *const crate::StampSlot,
    cache: *const GlobalCache,
    pc: u32,
) -> u32 {
    // SAFETY: called by native code with its context, a live frame, the
    // site's stamp slot (its code keeps the table), and its cache.
    let (c, (code, _, f), slot, cache) = unsafe { (cx(ctx), (*fr).parts(), &*slot, &*cache) };
    let Some(v) = c.interp.plan_global_at(code, slot, f, pc as u16) else {
        return 1;
    };
    // The value is remembered for the in-line read, a builtin's with the
    // builtins stamp too (the read also requires the globals not to have
    // gained the name, which their own stamp shows).
    let bstamp = match code.caches.get(pc) {
        weavepy_compiler::InlineCache::LoadGlobalModule { .. } => Some(0),
        // SAFETY (raw dict read): nothing runs code here.
        weavepy_compiler::InlineCache::LoadGlobalBuiltin { .. } => {
            Some(unsafe { (*f.builtins.as_ptr()).mutation_stamp() })
        }
        _ => None,
    };
    if let Some(bstamp) = bstamp {
        // SAFETY (raw dict read): nothing runs code here.
        let gs = unsafe { (*f.globals.as_ptr()).mutation_stamp() };
        let [t, p] = words(v);
        cache.stamp.set(gs);
        cache.epoch.set(crate::object::global_value_epoch());
        cache.tag.set(t);
        cache.pay.set(p);
        cache.bstamp.set(bstamp);
    }
    c.put(v);
    0
}

unsafe extern "C" fn h_deref(ctx: *mut Ctx<'static>, fr: *const Frame, idx: u32) -> u32 {
    // SAFETY: called by native code with its context and a live frame.
    let (c, (_, _, f)) = unsafe { (cx(ctx), (*fr).parts()) };
    match super::free_var(f, idx as u8) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

unsafe extern "C" fn h_attr<const EFFECT: bool>(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    t: u64,
    p: u64,
    pc_name: u32,
) -> u32 {
    // SAFETY: called by native code with its context and a live frame.
    let (c, (code, ext, _)) = unsafe { (cx(ctx), (*fr).parts()) };
    let (pc, name) = (pc_name as u16, (pc_name >> 16) as u16);
    match c.interp.plan_attr::<false, EFFECT>(
        code,
        ext,
        stamps(ext),
        &mut c.owned,
        &c.pend,
        value(t, p),
        pc,
        name,
        c.nest,
    ) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`h_attr`] of `obj.__class__`: a plain instance's class (its class
/// keeps `object`'s `__class__` and `__getattribute__`), without the
/// general read (`other.__class__ is self.__class__` in a dataclass's
/// `__eq__`).
unsafe extern "C" fn h_class<const EFFECT: bool>(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    t: u64,
    p: u64,
    pc_name: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    if t == T_R {
        // SAFETY: as `norm`.
        let obj = unsafe { &*(p as *const Object) };
        if let Object::Instance(inst) = obj {
            let pending = EFFECT && c.pend.n > 0 && c.pend.stores_to(obj, pc_name >> 16);
            if !pending && inst.cls_raw().class_attr_is_plain() {
                if let Some(v) = c.owned.own(Object::Type(inst.cls())) {
                    c.put(v);
                    return 0;
                }
            }
        }
    }
    // SAFETY: forwarded.
    unsafe { h_attr::<EFFECT>(ctx, fr, t, p, pc_name) }
}

/// `Op::SameClass`: `a.__class__ is b.__class__` (`!=` with `invert`) put
/// as a bool. Two instances whose classes keep `object`'s `__class__`
/// compare their classes; anything else reads both through [`h_class`],
/// as the unfused ops would. `pcs` holds the two reads' sites, `name_inv`
/// the name with the inversion in its top bit.
unsafe extern "C" fn h_same_class<const EFFECT: bool>(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    pcs: u32,
    name_inv: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    let invert = name_inv >> 31 != 0;
    let name = name_inv & 0xffff;
    let fast = if EFFECT && c.pend.n > 0 {
        None
    } else {
        same_plain_class(value(ta, pa), value(tb, pb))
    };
    let same = match fast {
        Some(same) => same,
        None => {
            // SAFETY: forwarded; each read's result is taken before the next.
            if unsafe { h_class::<EFFECT>(ctx, fr, ta, pa, (pcs & 0xffff) | name << 16) } != 0 {
                return 1;
            }
            let c = unsafe { cx(ctx) };
            let x = value(c.out[0], c.out[1]);
            // SAFETY: as above.
            if unsafe { h_class::<EFFECT>(ctx, fr, tb, pb, (pcs >> 16) | name << 16) } != 0 {
                return 1;
            }
            let c = unsafe { cx(ctx) };
            is_same(x, value(c.out[0], c.out[1]))
        }
    };
    let c = unsafe { cx(ctx) };
    c.put(V::B(same != invert));
    0
}

/// [`h_attr`] through the site's [`FieldCache`]: a split field of a plain
/// instance whose class the site has seen answers without the general
/// read; a general read that found the instance's own field remembers it.
unsafe extern "C" fn h_field<const EFFECT: bool>(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    cache: *const FieldCache,
    t: u64,
    p: u64,
    pc_name: u32,
) -> u32 {
    // SAFETY: called by native code with its context and the site's
    // cache.
    let (c, cache) = unsafe { (cx(ctx), &*cache) };
    // SAFETY: as `norm`.
    let inst = match (t == T_R).then(|| unsafe { &*(p as *const Object) }) {
        Some(Object::Instance(inst)) => Some(inst),
        _ => None,
    };
    // A buffered store to this very attribute answers with its value (as
    // the general read would); one to anything else leaves the instance's
    // field current.
    if EFFECT && c.pend.n > 0 && inst.is_some() {
        // SAFETY: as above.
        if let Some(v) = c
            .pend
            .latest_to(unsafe { &*(p as *const Object) }, pc_name >> 16)
        {
            // (Only through `object`'s own `__getattribute__`.)
            if !inst.is_some_and(|i| Interpreter::default_getattribute(i.cls_raw())) {
                return 1;
            }
            let v = norm(v);
            c.put(v);
            return 0;
        }
    }
    if let Some(inst) = inst {
        let ver = inst.cls_raw().attr_version.peek();
        for e in &cache.entries {
            let (v, idx) = e.get();
            if v == ver && v != 0 {
                // SAFETY: the receiver is rooted and nothing runs code
                // while the view is read.
                let hit = unsafe {
                    if idx & SLOT_FIELD != 0 {
                        inst.laid_out_slot((idx & !SLOT_FIELD) as usize)
                    } else if idx & DICT_FIELD != 0 {
                        let (_, ext, _) = (*fr).parts();
                        ext.name_objs
                            .get((pc_name >> 16) as usize)
                            .and_then(|n| inst.published_field((idx & !DICT_FIELD) as usize, n))
                    } else {
                        inst.split_field(idx as usize)
                    }
                };
                if let Some(v) = hit {
                    c.put(norm(v));
                    return 0;
                }
                break;
            }
        }
        if let Some(v) = cache.text(inst, ver) {
            c.put(V::R(v));
            return 0;
        }
        // SAFETY: a live frame.
        let (code, ext, _) = unsafe { (*fr).parts() };
        let pc = pc_name & 0xffff;
        // A named tuple's field, whose place the site's stamp remembers for
        // the class (`self.text` in a property of a `NamedTuple`).
        if inst.native.get().is_some() {
            if let Some(v) = ext
                .stamp_slot(pc as usize)
                .and_then(|slot| crate::tuple_field_hit(slot, inst))
            {
                return match c.owned.own(v) {
                    Some(v) => {
                        c.put(v);
                        0
                    }
                    None => 1,
                };
            }
        }
        // A method of the class the site bound before (`return
        // self._baseAssertEqual`), ahead of the general read and the field
        // lookup after it, which found no field at every read.
        // SAFETY: as `norm`; the receiver is rooted.
        if let Some(v) = Interpreter::leaf_bound_method_via(
            ext,
            code,
            inst,
            unsafe { &*(p as *const Object) },
            pc,
            pc_name >> 16,
        ) {
            return match c.owned.own(v) {
                Some(v) => {
                    c.put(v);
                    0
                }
                None => 1,
            };
        }
        // A property whose getter the site remembers for this class
        // version (pathlib's `self._str_normcase`): the getter's answer,
        // ahead of the class-value and field lookups, which miss for it.
        // SAFETY: GIL-serialized; the references don't outlive the check.
        if ext
            .method_slot(pc as usize)
            .is_some_and(|s| unsafe { s.getter_peek(ver.key()) }.is_some())
        {
            // SAFETY: as `norm`; the receiver is rooted.
            let recv = unsafe { &*(p as *const Object) };
            if let Some(v) = c
                .interp
                .plan_getter::<EFFECT>(ext, &c.pend, inst, recv, pc, c.nest)
            {
                return match c.owned.own(v) {
                    Some(v) => {
                        c.put(v);
                        0
                    }
                    None => 1,
                };
            }
        }
        // A class value the site read for this class version (the field
        // cache holds the instance's own fields only): the general read's
        // answer, without it or the resolution below.
        if let Some(v) =
            Interpreter::leaf_class_value_via(ext, code, inst, pc_name & 0xffff, pc_name >> 16)
        {
            cache.note_text(inst, ext, (pc_name >> 16) as usize, &v);
            return match c.owned.own(v) {
                Some(v) => {
                    c.put(v);
                    0
                }
                None => 1,
            };
        }
    }
    // SAFETY: forwarded.
    let status = unsafe { h_attr::<EFFECT>(ctx, fr, t, p, pc_name) };
    if let (0, Some(inst)) = (status, inst) {
        // SAFETY: a live frame.
        let (code, ext, _) = unsafe { (*fr).parts() };
        let ver = inst.cls_raw().attr_version.stamp();
        // A property's getter answered (see `plan_getter`): nothing to
        // remember.
        let site = ext.method_slot((pc_name & 0xffff) as usize);
        // SAFETY: GIL-serialized; the references don't outlive the check.
        if site.is_some_and(|s| unsafe { s.getter_peek(ver) }.is_some()) {
            return status;
        }
        // The instance's own field (not a class value or descriptor),
        // from its split layout.
        let found = match Interpreter::leaf_resolve_instance_attr_ix(code, inst, pc_name >> 16) {
            // (A published dictionary's position, checked by name as read.)
            Some((_, Some(idx))) if inst.dict.published().is_some() => {
                (idx & (SLOT_FIELD | DICT_FIELD) == 0).then_some((idx | DICT_FIELD, 0))
            }
            Some((_, Some(idx))) => Some((idx, 0)),
            // A class value or descriptor.
            Some(_) => None,
            // A `__slots__` member laid out over its class's names.
            None => {
                laid_out_member(code, inst, pc_name >> 16, ver).map(|(i, l)| (i | SLOT_FIELD, l))
            }
        };
        if let Some((idx, layout)) = found.filter(|_| ver != 0) {
            let k = usize::from(cache.next.get()) % cache.entries.len();
            cache.entries[k].set((ver, idx));
            cache.layouts[k].set(layout);
            cache.next.set(cache.next.get().wrapping_add(1));
        }
    }
    status
}

/// A [`FieldCache`] position naming a `__slots__` member's place in its
/// class's slot layout (see [`crate::types::PyInstance::laid_out_slot`])
/// rather than a split field's.
const SLOT_FIELD: u32 = 1 << 31;

/// A [`FieldCache`] position in the instance's published dictionary (see
/// [`crate::types::PyInstance::published_field`]), which the read checks
/// by name. Native code's in-line read never takes one: it reads split
/// values only.
const DICT_FIELD: u32 = 1 << 30;

/// Where `inst` keeps the attribute `code.names[name]` when reading it
/// means reading a `__slots__` member its class (at version `ver`) lays
/// out (see [`crate::types::TypeObject::fresh_slots`]): the member's
/// position in the layout, and the layout's word.
#[cold]
fn laid_out_member(
    code: &CodeObject,
    inst: &Rc<crate::types::PyInstance>,
    name: u32,
    ver: u64,
) -> Option<(u32, usize)> {
    let cls = inst.cls_raw();
    cls.slot_layout.get()?.as_ref()?;
    let name = code.names.get(name as usize)?;
    // (A class with a `__getattr__` too: that answers only an unset member,
    // whose read at the position declines.)
    if cls.native_kind.get() != 0
        || crate::object::exotic_str_keys_possible()
        || matches!(name.as_str(), "__weakref__" | "__dict__")
        || !Interpreter::default_getattribute(cls)
        || !crate::slot_member_class(cls, name)
        || cls.attr_version.peek() != ver
    {
        return None;
    }
    inst.laid_out_position(name)
}

unsafe extern "C" fn h_method(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    ms: *const crate::MethodSlot,
    cache: *const MethodCache,
    t: u64,
    p: u64,
    name: u32,
) -> u32 {
    // SAFETY: called by native code with its context, a live frame, the
    // site's method slot (its code keeps the table), and its cache.
    let (c, (code, ext, _), ms, cache) = unsafe { (cx(ctx), (*fr).parts(), &*ms, &*cache) };
    let Some((func, recv)) = c.interp.plan_method_at(code, ms, value(t, p), name as u16) else {
        return 1;
    };
    let [a, b] = words(func);
    let [d, e] = words(recv);
    c.out = [a, b, d, e];
    // (An unboxed `int`'s builtin method has no in-line check.)
    if t != T_R {
        return 0;
    }
    // Remember the resolution for the in-line check.
    // SAFETY: the method load succeeded on a heap receiver (as `norm`).
    match (func, unsafe { &*(p as *const Object) }) {
        (V::Fn(fp), Object::Instance(inst)) if inst.dict.published().is_none() => {
            let cls = inst.cls_raw();
            let i = name as usize;
            if let (Some(Object::Str(n)), Some(&hash)) =
                (ext.name_objs.get(i), ext.name_hashes.get(i))
            {
                let limit = cls.shared_keys.get().map_or(0, |k| k.names_before(n, hash));
                cache.inst_ver.set(cls.attr_version.stamp());
                cache.inst_func.set(fp as u64);
                cache.inst_limit.set(limit as u64);
            }
        }
        (V::Fn(fp), Object::Type(cls)) if matches!(recv, V::Null) => {
            cache.type_ver.set(cls.attr_version.stamp());
            cache.type_func.set(fp as u64);
        }
        (V::Bi(b), _) => {
            // SAFETY: the site's slot holds the method's body; and an
            // object's first byte is its tag (as native code reads it).
            unsafe {
                cache.bi_held.set(Some(held_builtin(b)));
                cache.bi_func.set(b as u64);
                cache.bi_tag.set(u32::from(*(p as *const u8)));
            }
        }
        _ => {}
    }
    0
}

/// `0`/`1` for [`items_compare`]'s result, `2` to decline. `n_kind` is
/// the item count and, above it, the comparison.
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn h_items_compare(
    ta0: u64,
    pa0: u64,
    ta1: u64,
    pa1: u64,
    ta2: u64,
    pa2: u64,
    tb0: u64,
    pb0: u64,
    tb1: u64,
    pb1: u64,
    tb2: u64,
    pb2: u64,
    n_kind: u32,
) -> u32 {
    // SAFETY: the translation checked `kind` names a comparison.
    let kind: CompareKind = unsafe { std::mem::transmute((n_kind >> 8) as u8) };
    let s = [value(ta0, pa0), value(ta1, pa1), value(ta2, pa2)];
    let t = [value(tb0, pb0), value(tb1, pb1), value(tb2, pb2)];
    items_compare(s, t, n_kind as u8, kind).map_or(2, u32::from)
}

/// `0`/`1` for the comparison's result, `2` to decline. `kind_depth` is
/// the comparison and, above it, the inline depth of the frame it's in:
/// two plain instances compare by their method as a nested leaf call.
unsafe extern "C" fn h_compare(
    ctx: *mut Ctx<'static>,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    kind_depth: u32,
) -> u32 {
    // SAFETY: the translation checked `kind` names a comparison.
    let kind: CompareKind = unsafe { std::mem::transmute((kind_depth & 0xff) as u8) };
    let (x, y) = (value(ta, pa), value(tb, pb));
    if let Some(b) = compare(x, y, kind) {
        return u32::from(b);
    }
    let (V::R(p), V::R(q)) = (x, y) else {
        return 2;
    };
    // SAFETY: called by native code with its context; the operands are
    // live registers.
    let c = unsafe { cx(ctx) };
    if c.pend.n > 0 {
        return 2;
    }
    let nest = c.nest + (kind_depth >> 8) as u8;
    // SAFETY: as above.
    let (p, q) = unsafe { (&*p, &*q) };
    match c.interp.leaf_compare_nested(p, q, kind, nest) {
        Some(b) => u32::from(b),
        None => 2,
    }
}

/// `0`/`1` for the operand's truth, `2` to decline.
extern "C" fn h_truth(t: u64, p: u64) -> u32 {
    match truth(value(t, p)) {
        Some(b) => u32::from(b),
        None => 2,
    }
}

extern "C" fn h_is(ta: u64, pa: u64, tb: u64, pb: u64) -> u32 {
    u32::from(is_same(value(ta, pa), value(tb, pb)))
}

unsafe extern "C" fn h_unary(ctx: *mut Ctx<'static>, t: u64, p: u64, kind: u32) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    match unary(value(t, p), kind as u8) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

unsafe extern "C" fn h_binary(
    ctx: *mut Ctx<'static>,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    kind: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    let (a, b) = (value(ta, pa), value(tb, pb));
    // (Two strings' sum is a new string, held by the evaluation.)
    match binary(a, b, kind as u8).or_else(|| super::str_add(&mut c.owned, a, b, kind as u8)) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`Op::Text`] (see [`super::text`]).
unsafe extern "C" fn h_text(ctx: *mut Ctx<'static>, ts: u64, ps: u64) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    match super::text(&mut c.owned, value(ts, ps)) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`Op::Convert`] (see [`super::convert`]).
unsafe extern "C" fn h_convert(ctx: *mut Ctx<'static>, ts: u64, ps: u64, kind: u32) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    match super::convert(&mut c.owned, value(ts, ps), kind as u8) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`Op::Unpack`]'s check (see [`super::unpack_ok`]): `0` to go on.
unsafe extern "C" fn h_unpack(ts: u64, ps: u64, n: u32) -> u32 {
    u32::from(super::unpack_ok(value(ts, ps), n as u8).is_none())
}

/// [`Op::Item`] (see [`super::subscr`]).
unsafe extern "C" fn h_item(ctx: *mut Ctx<'static>, ts: u64, ps: u64, idx: u32) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    match subscr(&mut c.owned, value(ts, ps), V::I(i64::from(idx))) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`Op::Seq`] of the `n` items whose tag and payload words `w` holds
/// (see [`super::new_seq`]).
unsafe extern "C" fn h_seq(ctx: *mut Ctx<'static>, w: *const [u64; 2], n: u32, list: u32) -> u32 {
    // SAFETY: called by native code with its context and `n` pairs.
    let (c, w) = unsafe { (cx(ctx), std::slice::from_raw_parts(w, n as usize)) };
    let mut items = [V::N; super::SEQ_MAX];
    for (item, &[t, p]) in items.iter_mut().zip(w) {
        *item = value(t, p);
    }
    match super::new_seq(&mut c.owned, &items[..w.len()], list != 0) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`Op::Map`] of the `n` pairs whose tag and payload words `w` holds,
/// keys and values alternating (see [`super::new_map`]).
unsafe extern "C" fn h_map(ctx: *mut Ctx<'static>, w: *const [u64; 2], n: u32) -> u32 {
    // SAFETY: called by native code with its context and `2 * n` pairs.
    let (c, w) = unsafe { (cx(ctx), std::slice::from_raw_parts(w, 2 * n as usize)) };
    let mut items = [V::N; 2 * super::MAP_MAX];
    for (item, &[t, p]) in items.iter_mut().zip(w) {
        *item = value(t, p);
    }
    match super::new_map(&mut c.owned, &items[..w.len()]) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// [`Op::Join`] of the `n` pieces whose tag and payload pairs `w` holds
/// (see [`super::join`]).
unsafe extern "C" fn h_join(ctx: *mut Ctx<'static>, w: *const [u64; 2], n: u32) -> u32 {
    // SAFETY: called by native code with its context and `n` pairs.
    let (c, w) = unsafe { (cx(ctx), std::slice::from_raw_parts(w, n as usize)) };
    let mut pieces = [V::N; super::JOIN_MAX];
    for (piece, &[t, p]) in pieces.iter_mut().zip(w) {
        *piece = value(t, p);
    }
    match super::join(&mut c.owned, &pieces[..w.len()]) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

unsafe extern "C" fn h_new(ctx: *mut Ctx<'static>, dict: u32) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    match new_container(&mut c.owned, dict != 0) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// A tuple of the first `n` of three operands (see [`new_tuple`]).
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn h_tuple(
    ctx: *mut Ctx<'static>,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    tc: u64,
    pc: u64,
    n: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    let items = [value(ta, pa), value(tb, pb), value(tc, pc)];
    match new_tuple(&mut c.owned, items, n as u8) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// `hash` of a tuple of the first `n` of three operands, building no
/// tuple, when the callee is the builtin `hash` (see [`hash_items`]).
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn h_hash_items(
    ctx: *mut Ctx<'static>,
    tf: u64,
    pf: u64,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    tc: u64,
    pc: u64,
    n: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    if !c.interp.is_builtin_hash(value(tf, pf)) {
        return 1;
    }
    let items = [value(ta, pa), value(tb, pb), value(tc, pc)];
    match hash_items(items, n as u8) {
        Some(h) => {
            c.put(V::I(h));
            0
        }
        None => 1,
    }
}

/// A slice of the first `n` of three bounds (see [`new_slice`]).
#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn h_slice(
    ctx: *mut Ctx<'static>,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    tc: u64,
    pc: u64,
    n: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    let items = [value(ta, pa), value(tb, pb), value(tc, pc)];
    match new_slice(&mut c.owned, items, n as u8) {
        Some(v) => {
            c.put(v);
            0
        }
        None => 1,
    }
}

/// `a[b]` (see [`subscr`]).
/// `Op::Contains`: `0` the answer put, `1` declined.
unsafe extern "C" fn h_contains(
    ctx: *mut Ctx<'static>,
    ta: u64,
    pa: u64,
    tb: u64,
    pb: u64,
    invert: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    match super::contains(value(ta, pa), value(tb, pb)) {
        Some(found) => {
            c.put(V::B(found != (invert != 0)));
            0
        }
        None => 1,
    }
}

unsafe extern "C" fn h_subscr(ctx: *mut Ctx<'static>, ta: u64, pa: u64, tb: u64, pb: u64) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    // A tuple's or list's item by an int (`kv[1]` in a sort key), as
    // `subscr` reads it (an item of a container the evaluation holds
    // itself is `subscr`'s, which holds the item too).
    if ta == T_R && tb == T_I {
        // SAFETY: as `norm`; the views end before anything could change
        // the container (no Python runs during an evaluation).
        let items: Option<&[Object]> = match unsafe { &*(pa as *const Object) } {
            Object::Tuple(t) => Some(&t[..]),
            Object::List(l) => unsafe { l.peek() }.map(Vec::as_slice),
            _ => None,
        };
        if let Some(xs) = items {
            let (i, n) = (pb as i64, xs.len() as i64);
            let j = if i < 0 { i + n } else { i };
            if (0..n).contains(&j) && !c.owned.holds(pa as *const Object) {
                c.put(norm(&raw const xs[j as usize]));
                return 0;
            }
        }
    }
    // A dict read by a `str` key (`env[name]`), the commonest shape, as
    // `subscr` reads it (a dict the evaluation holds itself is `subscr`'s,
    // which holds the value too).
    if ta == T_R && tb == T_R && !c.owned.holds(pa as *const Object) {
        // SAFETY: as `norm`; the borrows end before anything could change
        // the dict (no Python runs during an evaluation).
        let (a, k) = unsafe { (&*(pa as *const Object), &*(pb as *const Object)) };
        if let (Object::Dict(d), Object::Str(s)) = (a, k) {
            let probe = crate::object::LeafProbe::with_hash(
                k,
                crate::shared_value::SharedStr::hash_cached(s),
            );
            // SAFETY: as above.
            return match unsafe { d.peek() }.and_then(|m| m.get(&probe)) {
                Some(v) => {
                    c.put(norm(v));
                    0
                }
                None => 1,
            };
        }
    }
    // A run of ASCII text by a constant slice (`h[8:12]`), as `subscr`
    // slices it.
    if ta == T_R && tb == T_R {
        // SAFETY: as above.
        let (a, k) = unsafe { (&*(pa as *const Object), &*(pb as *const Object)) };
        if let (Object::Str(s), Object::Slice(sl)) = (a, k) {
            if let Some(v) = crate::ascii_run_slice(s, sl).and_then(|v| c.owned.own(v)) {
                c.put(v);
                return 0;
            }
        }
    }
    match subscr(&mut c.owned, value(ta, pa), value(tb, pb)) {
        Some(v) => {
            c.put(v);
            0
        }
        None => {
            // SAFETY: the evaluation's own frame is live.
            let (code, _, _) = unsafe { c.top.parts() };
            if c.pend.n == 0
                && super::miss_ends_step(
                    c.interp,
                    code,
                    c.nest,
                    c.args,
                    value(ta, pa),
                    value(tb, pb),
                )
            {
                c.stop = true;
            }
            1
        }
    }
}

/// The evaluation's own `recv.name = val` (only the top frame stores).
/// A store nothing after it can decline (`last`, decided when the plan
/// compiled), with no store buffered before it, lands at once: the
/// evaluation can no longer abandon it. Any other store is buffered for
/// the return to commit.
unsafe extern "C" fn h_store(
    ctx: *mut Ctx<'static>,
    tr: u64,
    pr: u64,
    tv: u64,
    pv: u64,
    pc_name: u32,
    last: u32,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    let V::R(rp) = value(tr, pr) else {
        return 1;
    };
    let (pc, name) = (pc_name as u16, (pc_name >> 16) as u16);
    if last != 0 && c.pend.n == 0 {
        // SAFETY: as `norm`; the receiver is rooted by an argument or a
        // field of one, and nothing has run since it was read. A handle
        // of its own keeps it while the store runs (a field's slot may
        // move when the store grows the instance holding it).
        let inst = match unsafe { &*rp } {
            Object::Instance(inst) => inst.clone(),
            _ => return 1,
        };
        let Some(v) = super::to_object(value(tv, pv)) else {
            return 1;
        };
        // SAFETY: the evaluation's own frame (its code is alive).
        let (code, _, _) = unsafe { c.top.parts() };
        // On `true` the value moved into the instance; a declined store
        // touched nothing, and the evaluation declines whole.
        let v = std::mem::ManuallyDrop::new(v);
        if Interpreter::leaf_attr_store(code, &inst, usize::from(pc), u32::from(name), &v) {
            return 0;
        }
        drop(std::mem::ManuallyDrop::into_inner(v));
        return 1;
    }
    match plan_store(
        c.args,
        &mut c.owned,
        &mut c.pend,
        rp,
        value(tv, pv),
        pc,
        name,
    ) {
        Some(()) => 0,
        None => 1,
    }
}

/// [`h_store`] of a store nothing after it can decline, ahead of the
/// return of the value in words `(t, p)`. A store that lands at once
/// releases the value it displaces, and one that adds an attribute may move
/// the instance's slots: a result borrowed from either would dangle
/// (`value, self.link = self.link` where the pair dies with the store;
/// `old = self.x`, `self.x = new`, `return old`). Such a store waits for the
/// return, which takes a reference to the result before it commits. A
/// scalar, an argument and a value the evaluation holds stay put.
unsafe extern "C" fn h_store_ahead_of(
    ctx: *mut Ctx<'static>,
    tr: u64,
    pr: u64,
    tv: u64,
    pv: u64,
    pc_name: u32,
    t: u64,
    p: u64,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    let lands = match value(t, p) {
        V::R(r) => c.owned.holds(r) || c.args.iter().any(|&a| std::ptr::eq(a, r)),
        _ => true,
    };
    // SAFETY: forwarded.
    unsafe { h_store(ctx, tr, pr, tv, pv, pc_name, u32::from(lands)) }
}

/// [`Op::StoreItem`] (only a `last` one reaches here): `0` stored, `1`
/// declined with nothing done (an attribute store waiting in the buffer
/// too, which the store would land ahead of).
unsafe extern "C" fn h_store_item(
    ctx: *mut Ctx<'static>,
    tc: u64,
    pc: u64,
    tk: u64,
    pk: u64,
    tv: u64,
    pv: u64,
) -> u32 {
    // SAFETY: called by native code with its context.
    let c = unsafe { cx(ctx) };
    if c.pend.n > 0 {
        return 1;
    }
    u32::from(
        super::store_item(&mut c.owned, value(tc, pc), value(tk, pk), value(tv, pv)).is_none(),
    )
}

/// Borrowed copies in `copies` of the `n` call arguments from register
/// `first` on (scalars made as objects, which have no drop glue): never
/// dropped, so no reference moves. `None` for a register that holds no
/// argument.
///
/// # Safety
///
/// Each register `reg` reads names a live object, or holds a scalar.
#[inline(always)]
unsafe fn call_args<'a>(
    reg: &impl Fn(usize) -> V,
    first: usize,
    n: usize,
    copies: &'a mut [std::mem::MaybeUninit<Object>; 8],
) -> Option<&'a [Object]> {
    for (k, slot) in copies.iter_mut().enumerate().take(n) {
        slot.write(match reg(first + k) {
            // SAFETY: the caller's contract; the copy is never dropped.
            V::R(p) => unsafe { std::ptr::read(p) },
            V::I(i) => Object::Int(i),
            V::F(x) => Object::Float(x),
            V::B(b) => Object::Bool(b),
            V::N => Object::None,
            V::Fn(_) | V::Bi(_) | V::Null => return None,
        });
    }
    // SAFETY: the first `n` copies were written.
    Some(unsafe { std::slice::from_raw_parts(copies.as_ptr().cast::<Object>(), n) })
}

/// A leaf call at `pc` of frame `fr` (at in-line `depth`) on the registers
/// whose words start at `w`: the callee, its self slot, then `argc`
/// arguments. A pure-leaf Python callee is evaluated one level down
/// (natively, once compiled); a read-only builtin runs on borrowed copies
/// of its arguments.
unsafe extern "C" fn h_call<const EFFECT: bool>(
    ctx: *mut Ctx<'static>,
    fr: *const Frame,
    w: *const u64,
    argc_depth: u32,
    pc: u32,
    site: *const CallCache,
) -> u32 {
    // SAFETY: called by native code with its context, a live frame and
    // the site's cache.
    let (c, (code, _, _), site) = unsafe { (cx(ctx), (*fr).parts(), &*site) };
    let (argc, depth) = (argc_depth & 0xff, (argc_depth >> 8) as u8);
    let nest = c.nest + depth;
    // Only while no store is buffered (the callee would not see one).
    if (EFFECT && c.pend.n > 0) || nest >= NEST {
        return 1;
    }
    // SAFETY: native code spilled `argc + 2` registers' words at `w`.
    let reg = |k: usize| unsafe { value(*w.add(2 * k), *w.add(2 * k + 1)) };
    let first = if matches!(reg(1), V::Null) { 2 } else { 1 };
    let n = argc as usize + 2 - first;
    if n > 8 {
        return 1;
    }
    // A plain class (`return V(self.x + o.x)`), ahead of every builtin's
    // shape: what a vector's or a node's operators call each time.
    if let V::R(p) = reg(0) {
        // SAFETY: as `norm`.
        if let Object::Type(t) = unsafe { &*p } {
            if !t.flags.is_builtin {
                let mut copies = [const { std::mem::MaybeUninit::<Object>::uninit() }; 8];
                // SAFETY: the registers' values, as below.
                let made = unsafe { call_args(&reg, first, n, &mut copies) }
                    .and_then(|args| c.interp.leaf_class_ctor(t, args))
                    .and_then(|r| c.owned.own(r));
                return match made {
                    Some(v) => {
                        c.put(v);
                        0
                    }
                    None => 1,
                };
            }
        }
    }
    // The builtin this site called last (`s.lower()`, `round(x, 2)`):
    // straight to its body. One it declines is looked up again below, to
    // the same end.
    let bi = match reg(0) {
        V::Bi(b) => b,
        // SAFETY: as `norm`.
        V::R(p) => match unsafe { &*p } {
            Object::Builtin(b) => Rc::as_ptr(b),
            _ => std::ptr::null(),
        },
        _ => std::ptr::null(),
    };
    // `isinstance(x, C)` (an `__eq__`'s first test, a filter's): the check
    // on the operands where they lie, ahead of the argument copies and the
    // kind lookups. (An instance of exactly `C` is one whatever its
    // metaclass's `__instancecheck__`: CPython's `PyObject_IsInstance`
    // answers that first too.)
    if n == 2 && !bi.is_null() && c.interp.is_builtin_isinstance_fn(bi) {
        let staged = match reg(first) {
            V::R(_) => Object::None,
            V::I(i) => Object::Int(i),
            V::F(x) => Object::Float(x),
            V::B(b) => Object::Bool(b),
            V::N => Object::None,
            V::Fn(_) | V::Bi(_) | V::Null => return 1,
        };
        let V::R(spec) = reg(first + 1) else {
            return 1;
        };
        // SAFETY: as `norm`: the registers name live objects.
        let hit = unsafe {
            let obj = match reg(first) {
                V::R(o) => &*o,
                _ => &staged,
            };
            crate::frame_jit::isinstance_no_code(obj, &*spec)
        };
        return match hit {
            Some(hit) => {
                c.put(V::B(hit));
                0
            }
            None => 1,
        };
    }
    if let (true, Some(kind)) = (
        !bi.is_null() && site.b.get() == bi as usize,
        site.kind.get(),
    ) {
        let mut copies = [const { std::mem::MaybeUninit::<Object>::uninit() }; 8];
        // SAFETY: the registers' values, as below.
        let Some(args) = (unsafe { call_args(&reg, first, n, &mut copies) }) else {
            return 1;
        };
        // SAFETY: the site holds the builtin.
        if let Some(r) = c.interp.leaf_pure_builtin_as(kind, unsafe { &*bi }, args) {
            return match c.owned.own(r) {
                Some(v) => {
                    c.put(v);
                    0
                }
                None => 1,
            };
        }
    }
    // (A builtin type's pure constructor half, as the plan's interpreter
    // calls it: `list(self.items)`, `str(n)`.)
    let mut ctor = None;
    let (fp, native) = match reg(0) {
        V::Fn(fp) => (fp, None),
        V::Bi(b) => (std::ptr::null(), Some((b, None))),
        // SAFETY: as `norm`.
        V::R(p) => match unsafe { &*p } {
            Object::Function(func) => (Rc::as_ptr(func), None),
            Object::Builtin(b) => (std::ptr::null(), Some((Rc::as_ptr(b), Some(b)))),
            Object::Type(t) => {
                ctor = Some(t);
                (std::ptr::null(), None)
            }
            _ => return 1,
        },
        _ => return 1,
    };
    // `hash(x)` of a value that hashes natively: its hash, with no call
    // (as the plan's interpreter takes it).
    if let Some((b, _)) = native {
        if n == 1 && c.interp.is_builtin_hash_fn(b) {
            if let Some(h) = super::hash_item(reg(first)) {
                c.put(V::I(h));
                return 0;
            }
        }
        // `len(x)` of a common container: its length, read in line.
        if n == 1 && c.interp.is_builtin_len_fn(b) {
            if let Some(k) = super::len_item(reg(first)) {
                c.put(V::I(k));
                return 0;
            }
        }
        // `s.isdigit()` and the other predicates of an ASCII `str`.
        if n == 1 {
            if let V::R(o) = reg(first) {
                // SAFETY: as `norm`: the register names a live object.
                if let Object::Str(s) = unsafe { &*o } {
                    if let Some(t) = c.interp.leaf_str_predicate(b, s) {
                        c.put(V::B(t));
                        return 0;
                    }
                }
            }
        }
    }
    // `type(x)`: the argument's class, ahead of the argument copies and
    // the constructor arms (`type(first) == type(second)`).
    if let (Some(t), 1) = (ctor, n) {
        let bt = crate::builtin_types();
        if Rc::ptr_eq(t, &bt.type_) {
            let cls = match reg(first) {
                // SAFETY: as `norm`: the register names a live object.
                V::R(p) => crate::builtins::class_of(unsafe { &*p }),
                V::I(_) => bt.int_.clone(),
                V::F(_) => bt.float_.clone(),
                V::B(_) => bt.bool_.clone(),
                V::N => bt.none_type.clone(),
                V::Fn(_) | V::Bi(_) | V::Null => return 1,
            };
            return match c.owned.own(Object::Type(cls)) {
                Some(v) => {
                    c.put(v);
                    0
                }
                None => 1,
            };
        }
    }
    if native.is_some() || ctor.is_some() {
        // A read-only builtin, on borrowed copies of the arguments (scalars
        // made as objects, which have no drop glue): never dropped, so no
        // reference moves.
        let mut copies = [const { std::mem::MaybeUninit::<Object>::uninit() }; 8];
        // SAFETY: the registers name live objects.
        let Some(args) = (unsafe { call_args(&reg, first, n, &mut copies) }) else {
            return 1;
        };
        let r = match (native, ctor) {
            // (`d.get(k, default)`: the dict's native probe, past the
            // method slot and kind lookups.)
            (Some((b, rc)), _) => c
                .interp
                .is_dict_get_fn(b)
                .then(|| Interpreter::leaf_dict_get_fast(args))
                .flatten()
                .or_else(|| {
                    let r = c.interp.leaf_pure_builtin(code, pc as usize, b, rc, args)?;
                    // (Remembered for the next call here.)
                    if !c.interp.is_dict_get_fn(b) && site.b.get() != b as usize {
                        let slot = crate::code_method_slot(code, pc);
                        if let Some(kind) = slot.and_then(|s| s.get_leaf_ptr(b)) {
                            // SAFETY: the call's own live builtin.
                            site.held.set(Some(unsafe { held_builtin(b) }));
                            site.kind.set(Some(kind));
                            site.b.set(b as usize);
                        }
                    }
                    Some(r)
                }),
            // (Nothing that would leave something behind, such as a stepped
            // iterator: the evaluation could still decline, and the ordinary
            // call would then construct again.)
            (None, Some(t)) if t.flags.is_builtin => {
                (!crate::seqiter::leaf_ctor_leaves_traces(t, args))
                    .then(|| crate::seqiter::builtin_ctor_pure(t, args))
                    .flatten()
            }
            // (A plain class went above.)
            (None, _) => None,
        };
        let Some(r) = r else {
            return 1;
        };
        return match c.owned.own(r) {
            Some(v) => {
                c.put(v);
                0
            }
            None => 1,
        };
    }
    // Scalar arguments are staged as objects (no drop glue); heap ones are
    // borrowed in place.
    let mut staged = [const { std::mem::MaybeUninit::<Object>::uninit() }; 8];
    let mut ptrs = [std::ptr::null::<Object>(); 8];
    for k in 0..n {
        let o = match reg(first + k) {
            V::R(p) => {
                ptrs[k] = p;
                continue;
            }
            V::I(i) => Object::Int(i),
            V::F(x) => Object::Float(x),
            V::B(b) => Object::Bool(b),
            V::N => Object::None,
            V::Fn(_) | V::Bi(_) | V::Null => return 1,
        };
        ptrs[k] = staged[k].write(o);
    }
    // SAFETY: the class or the namespace holds the callee, and nothing
    // here runs code that could release it.
    let callee = unsafe { &*fp };
    // SAFETY: GIL-serialized raw read of the code cell.
    let ccode: &Rc<CodeObject> = unsafe { &*callee.code.as_ptr() };
    if !crate::code_nests_as_leaf(ccode)
        || !Interpreter::leaf_code_ok(ccode)
        || n != crate::leaf_arity(ccode)
        || ccode.has_varkeywords
        || crate::recursion::current_depth() + usize::from(nest) + 1
            >= crate::recursion::recursion_limit()
    {
        return 1;
    }
    let v = match c
        .interp
        .leaf_eval_nested(ccode, callee, &ptrs[..n], nest + 1)
    {
        Some(LeafRet::Borrowed(v)) => v,
        Some(LeafRet::Owned(r)) => match c.owned.own(r) {
            Some(v) => v,
            None => return 1,
        },
        None => return 1,
    };
    c.put(v);
    0
}

// ---- the compiler -------------------------------------------------------

/// The process's plan compiler. Code it emits lives as long as the
/// process: plans are shared between threads, and their code is never
/// freed.
struct Engine {
    func: Function,
    ptr: types::Type,
}

static ENGINE: std::sync::Mutex<Option<Option<Engine>>> = std::sync::Mutex::new(None);

impl Engine {
    /// Drop the function for an empty one (see the frame compiler's
    /// `Engine::release`).
    fn release(&mut self) {
        self.func = Function::new();
    }

    fn new() -> Option<Engine> {
        if !tags_match() || !weavepy_codegen::SUPPORTED {
            return None;
        }
        Some(Engine {
            func: Function::new(),
            ptr: types::I64,
        })
    }
}

/// Whether to verify the IR of every compiled plan and report failures
/// (`WEAVEPY_PLAN_VERIFY`, a debugging aid).
fn verify() -> bool {
    static VERIFY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VERIFY.get_or_init(|| std::env::var_os("WEAVEPY_PLAN_VERIFY").is_some())
}

/// Compile `plan` (the translation of `code`) for `effect` mode; `None`
/// leaves it to the runner. A compiler panic turns plan compilation off
/// for the process rather than taking the interpreter down.
fn compile(
    code: &CodeObject,
    ext: &CodeConstObjects,
    plan: &LeafPlan,
    f: &Rc<PyFunction>,
    effect: bool,
) -> Option<Native> {
    crate::tier2::ensure_obj_layout();
    let mut guard = ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let engine = guard.get_or_insert_with(Engine::new).as_mut()?;
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compile_with(engine, code, ext, plan, f, effect)
    }));
    match built {
        Ok(native) => native,
        Err(_) => {
            *guard = Some(None);
            None
        }
    }
}

fn compile_with(
    engine: &mut Engine,
    code: &CodeObject,
    ext: &CodeConstObjects,
    plan: &LeafPlan,
    f: &Rc<PyFunction>,
    effect: bool,
) -> Option<Native> {
    engine.func.clear();
    let ptr = engine.ptr;
    let sig = &mut engine.func.signature;
    sig.params.push(AbiParam::new(ptr));
    sig.params.push(AbiParam::new(ptr));
    sig.returns.push(AbiParam::new(types::I32));
    let lowered = {
        let b = FunctionBuilder::new(&mut engine.func);
        let mut lower = Lower {
            b,
            effect,
            ptr,
            ctx: Value::from_u32(0),
            decline: Block::from_u32(0),
            sigs: Sigs::default(),
            depth: 0,
            frames: Vec::new(),
            keep: Vec::new(),
            own: std::ptr::from_ref(code),
            fields: Vec::new(),
            globals: Vec::new(),
            methods: Vec::new(),
            calls: Vec::new(),
        };
        let done = lower.lower(code, ext, plan, f);
        let Lower {
            b,
            depth,
            frames,
            keep,
            fields,
            globals,
            methods,
            calls,
            ..
        } = lower;
        done.map(|()| {
            b.finalize();
            (depth, frames, keep, fields, globals, methods, calls)
        })
    };
    let Some((depth, frames, keep, fields, globals, methods, calls)) = lowered else {
        // An unfinished function leaves the builder's state behind.
        engine.release();
        return None;
    };
    let mut func = std::mem::take(&mut engine.func);
    let defined =
        weavepy_codegen::compile(&mut func).and_then(|bytes| weavepy_codegen::install(&bytes));
    if let (Err(e), true) = (&defined, verify()) {
        eprintln!(
            "weavepy: plan for {:?} failed to compile: {e}",
            code.qualname
        );
    }
    engine.release();
    let func = defined.ok()?;
    // SAFETY: `func` is the entry of machine code generated for exactly
    // the signature declared above, in the process's code arena (never
    // freed).
    let func = unsafe { std::mem::transmute::<*const u8, NativeFn>(func) };
    Some(Native {
        func,
        depth,
        _frames: frames,
        _keep: keep,
        _fields: fields,
        _globals: globals,
        _methods: methods,
        _calls: calls,
    })
}

/// The helper signatures one function imports, by shape.
#[derive(Default)]
struct Sigs {
    map: Vec<(Vec<types::Type>, SigRef)>,
}

/// One plan's registers and blocks while it is lowered (the evaluation's
/// own, or an in-line callee's).
struct FrameLower<'p> {
    plan: &'p LeafPlan,
    code: &'p CodeObject,
    /// The frame descriptor the helpers get.
    fr: Value,
    /// In-line depth (0 for the evaluation's own frame).
    depth: u8,
    tags: Vec<Variable>,
    pays: Vec<Variable>,
    blocks: Vec<Block>,
    /// Where a callee's return goes: the caller's result register (in the
    /// caller's variables) and the block after the call.
    ret: Option<(Variable, Variable, Block)>,
    /// Whether an attribute store may have run before an op (only the
    /// evaluation's own frame stores).
    may_store: Vec<bool>,
    /// The function the frame runs: an in-line callee's (its guard proved
    /// it), or the one the plan was compiled for (the evaluation's own
    /// may be another with the same code).
    func: *const PyFunction,
    /// What an earlier read of the frame proved of a receiver register.
    known: Vec<Known>,
}

/// A receiver register's class version and values, as an [`Op::Attr`]
/// proved them for the reads after it (`v.x * o.x + v.y * o.y`): a later
/// read at a site whose entry has that version takes its value from there,
/// past the receiver's own checks (see [`Lower::known_field`]).
#[derive(Clone, Copy)]
struct Known {
    reg: u8,
    /// Member slots, or split values.
    slots: bool,
    /// The class version ([`UNPROVEN`] when that read missed).
    ver: Variable,
    /// The slots' values, or the split values' block.
    base: Variable,
}

/// A [`Known`] version no class has.
const UNPROVEN: i64 = -1;

struct Lower<'b> {
    b: FunctionBuilder<'b>,
    effect: bool,
    ptr: types::Type,
    ctx: Value,
    decline: Block,
    sigs: Sigs,
    /// The deepest in-line callee.
    depth: u8,
    // Boxed: the code embeds each descriptor's address.
    #[allow(clippy::vec_box)]
    frames: Vec<Box<Frame>>,
    keep: Vec<(crate::sync::Weak<PyFunction>, Option<Rc<CodeObject>>)>,
    /// The code the plan being compiled belongs to (never counted in
    /// `keep`: see `Native::_keep`).
    own: *const CodeObject,
    #[allow(clippy::vec_box)]
    fields: Vec<Box<FieldCache>>,
    #[allow(clippy::vec_box)]
    globals: Vec<Box<GlobalCache>>,
    #[allow(clippy::vec_box)]
    methods: Vec<Box<MethodCache>>,
    #[allow(clippy::vec_box)]
    calls: Vec<Box<CallCache>>,
}

impl Lower<'_> {
    fn sig(&mut self, params: &[types::Type]) -> SigRef {
        if let Some((_, s)) = self.sigs.map.iter().find(|(p, _)| p == params) {
            return *s;
        }
        let mut sig = Signature::new(self.b.func.signature.call_conv);
        for &t in params {
            sig.params.push(AbiParam::new(t));
        }
        sig.returns.push(AbiParam::new(types::I32));
        let s = self.b.import_signature(sig);
        self.sigs.map.push((params.to_vec(), s));
        s
    }

    /// Call the helper at `addr`: its `u32` result.
    fn call(&mut self, addr: usize, args: &[Value]) -> Value {
        let params: Vec<types::Type> = args
            .iter()
            .map(|&a| self.b.func.dfg.value_type(a))
            .collect();
        let sig = self.sig(&params);
        let callee = self.b.ins().iconst(self.ptr, addr as i64);
        let inst = self.b.ins().call_indirect(sig, callee, args);
        self.b.inst_results(inst)[0]
    }

    /// Continue in a fresh block when `status` is `0`; decline otherwise.
    fn check(&mut self, status: Value) {
        let ok = self.b.create_block();
        self.b.ins().brif(status, self.decline, &[], ok, &[]);
        self.b.switch_to_block(ok);
    }

    fn get(&mut self, fl: &FrameLower<'_>, r: u8) -> (Value, Value) {
        let r = usize::from(r);
        (self.b.use_var(fl.tags[r]), self.b.use_var(fl.pays[r]))
    }

    fn set(&mut self, fl: &FrameLower<'_>, r: u8, t: Value, p: Value) {
        let r = usize::from(r);
        self.b.def_var(fl.tags[r], t);
        self.b.def_var(fl.pays[r], p);
    }

    /// Branch to `miss` when `cond`; continue in a fresh block otherwise.
    fn miss_if(&mut self, cond: Value, miss: Block) {
        let ok = self.b.create_block();
        self.b.ins().brif(cond, miss, &[], ok, &[]);
        self.b.switch_to_block(ok);
    }

    /// The member slots of the instance at `inst` (its payload pointer),
    /// as [`crate::types::PyInstance::laid_out_slot`] reads them: their
    /// values' pointer, and whether they're unreadable here (borrowed for
    /// a write, or not laid out over the layout whose word is `layout`).
    /// The caller checks that cells are unshared.
    fn laid_out_slots(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        inst: Value,
        layout: Value,
    ) -> (Value, Value) {
        let f = MemFlags::trusted();
        let borrow = self.b.ins().sload32(f, inst, l.inst_slots_borrow);
        let word = self.b.ins().load(self.ptr, f, inst, l.inst_slots);
        let form = self.b.ins().band_imm(word, 7);
        let names = self.b.ins().load(self.ptr, f, word, 0);
        let vals = self.b.ins().iadd_imm(word, i64::from(l.slots_values));
        let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, form, 0);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, names, layout);
        let bad = self.b.ins().bor(busy, other);
        let bad = self.b.ins().bor(bad, foreign);
        (vals, bad)
    }

    /// [`h_field`]'s first cache entry in line: the receiver register
    /// `(t, p)` is a plain instance whose class has the entry's version
    /// and whose values are split over its class's names, holding the
    /// entry's position (or, for a slot entry, whose member slots are laid
    /// out over the entry's layout, the one there set, at a `slot_site`);
    /// the field's value as register words. Anything else (and, with
    /// buffered stores, everything) branches to `miss`.
    #[allow(clippy::too_many_arguments)]
    fn inline_field(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        t: Value,
        p: Value,
        cache: i64,
        effect: bool,
        slot_site: bool,
        note: Option<Known>,
        miss: Block,
    ) -> (Value, Value) {
        let f = MemFlags::trusted();
        let ptr = self.ptr;
        // (The checks are grouped by what each group's loads need proven:
        // fewer blocks compile faster.)
        let not_ref = self.b.ins().icmp_imm(IntCC::NotEqual, t, T_R as i64);
        self.miss_if(not_ref, miss);
        let otag = self.b.ins().uload8(types::I32, f, p, 0);
        let mut bad = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        if effect {
            let n = self.b.ins().load(types::I64, f, self.ctx, PEND_N_OFFSET);
            let pending = self.b.ins().icmp_imm(IntCC::NotEqual, n, 0);
            bad = self.b.ins().bor(bad, pending);
        }
        self.miss_if(bad, miss);
        // An instance: its class, its split values, and the site's entry.
        let inst = self.b.ins().load(ptr, f, p, 8);
        let cls = self.b.ins().load(ptr, f, inst, l.inst_class);
        let ver = self.b.ins().load(types::I64, f, cls, l.type_attr_version);
        let at = self.b.ins().iconst(ptr, cache);
        let want = self.b.ins().load(types::I64, f, at, FIELD_VER_OFFSET);
        let idx = self.b.ins().uload32(f, at, FIELD_IDX_OFFSET);
        // A site whose entry names a member slot reads it first, past none
        // of the split checks; one that has never read a member slot isn't
        // compiled to (the helper reads one otherwise).
        let slot = if slot_site {
            let slot = self.b.create_block();
            let split = self.b.create_block();
            let bit = self.b.ins().band_imm(idx, i64::from(SLOT_FIELD));
            let is_slot = self.b.ins().icmp_imm(IntCC::NotEqual, bit, 0);
            self.b.ins().brif(is_slot, slot, &[], split, &[]);
            self.b.switch_to_block(split);
            Some(slot)
        } else {
            None
        };
        let lazy = self.b.ins().load(ptr, f, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, f, flag, 0);
        let borrow = self.b.ins().sload32(f, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, f, inst, l.inst_split_block);
        let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
        let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(unset, stale);
        let bad = self.b.ins().bor(bad, busy);
        let bad = self.b.ins().bor(bad, empty);
        let bad = self.b.ins().bor(bad, other);
        self.miss_if(bad, miss);
        // A block over the class's names that holds the position.
        let keys = self.b.ins().load(ptr, f, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, f, cls, l.type_shared_keys);
        let len = self.b.ins().uload32(f, block, l.split_len);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        let absent = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
        let bad = self.b.ins().bor(foreign, absent);
        self.miss_if(bad, miss);
        let off = self.b.ins().ishl_imm(idx, 4);
        let v = self.b.ins().iadd(block, off);
        let v = self.b.ins().iadd_imm(v, i64::from(l.split_values));
        if let Some(k) = note {
            let (ver, base) = if k.slots {
                (self.b.ins().iconst(types::I64, UNPROVEN), block)
            } else {
                (ver, block)
            };
            self.b.def_var(k.ver, ver);
            self.b.def_var(k.base, base);
        }
        let v = if let Some(slot) = slot {
            let read = self.b.create_block();
            self.b.append_block_param(read, ptr);
            self.b.ins().jump(read, &[v.into()]);
            // A member slot laid out over the entry's layout, and set, with
            // the class checked and cells unshared. (The instance, its
            // class and the entry, loaded before the branch, hold here.)
            self.b.switch_to_block(slot);
            let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
            let shared = self.b.ins().uload8(types::I64, f, flag, 0);
            let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
            let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
            let shared = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
            let bad = self.b.ins().bor(unset, stale);
            let bad = self.b.ins().bor(bad, shared);
            self.miss_if(bad, miss);
            let layout = self.b.ins().load(ptr, f, at, FIELD_LAYOUT_OFFSET);
            let (vals, bad) = self.laid_out_slots(l, inst, layout);
            self.miss_if(bad, miss);
            let i = self.b.ins().band_imm(idx, i64::from(!SLOT_FIELD));
            let off = self.b.ins().ishl_imm(i, 4);
            let v = self.b.ins().iadd(vals, off);
            if let Some(k) = note.filter(|k| k.slots) {
                self.b.def_var(k.ver, ver);
                self.b.def_var(k.base, vals);
            }
            let vt = self.b.ins().uload8(types::I32, f, v, 0);
            let none = self
                .b
                .ins()
                .icmp_imm(IntCC::Equal, vt, i64::from(l.tag_unbound));
            self.miss_if(none, miss);
            self.b.ins().jump(read, &[v.into()]);
            self.b.switch_to_block(read);
            self.b.block_params(read)[0]
        } else {
            v
        };
        self.norm(l, v)
    }

    /// [`h_method`]'s cache in line, for the receiver register `(t, p)`: an
    /// instance whose class has the cached version and that holds none of
    /// the class's names from the method's on (in its split values over
    /// the class's names, with no dictionary of its own), or a class with
    /// the cached version, or a value with the cached built-in type's
    /// tag. Jumps to `done` with the function's and the self slot's words,
    /// or to `slow`.
    fn inline_method(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        t: Value,
        p: Value,
        cache: i64,
        done: Block,
        slow: Block,
    ) {
        let f = MemFlags::trusted();
        let ptr = self.ptr;
        let not_ref = self.b.ins().icmp_imm(IntCC::NotEqual, t, T_R as i64);
        self.miss_if(not_ref, slow);
        let otag = self.b.ins().uload8(types::I32, f, p, 0);
        let at = self.b.ins().iconst(ptr, cache);
        let is_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, otag, i64::from(l.tag_instance));
        let inst_b = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(is_inst, inst_b, &[], other, &[]);
        // A built-in type's value.
        self.b.switch_to_block(other);
        let bi_tag = self.b.ins().load(types::I32, f, at, MC_BI_TAG);
        let is_bi = self.b.ins().icmp(IntCC::Equal, otag, bi_tag);
        let bi_b = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(is_bi, bi_b, &[], other, &[]);
        self.b.switch_to_block(bi_b);
        let func = self.b.ins().load(types::I64, f, at, MC_BI_FUNC);
        let tb = self.b.ins().iconst(types::I64, T_BI as i64);
        let tr = self.b.ins().iconst(types::I64, T_R as i64);
        self.b
            .ins()
            .jump(done, &[tb.into(), func.into(), tr.into(), p.into()]);
        // A class: its version.
        self.b.switch_to_block(other);
        let is_type = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, otag, i64::from(l.tag_type));
        let type_b = self.b.create_block();
        self.b.ins().brif(is_type, type_b, &[], slow, &[]);
        self.b.switch_to_block(type_b);
        let cls = self.b.ins().load(ptr, f, p, 8);
        let ver = self.b.ins().load(types::I64, f, cls, l.type_attr_version);
        let want = self.b.ins().load(types::I64, f, at, MC_TYPE_VER);
        let func = self.b.ins().load(types::I64, f, at, MC_TYPE_FUNC);
        let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
        let bad = self.b.ins().bor(unset, stale);
        self.miss_if(bad, slow);
        let tf = self.b.ins().iconst(types::I64, T_FN as i64);
        let tn = self.b.ins().iconst(types::I64, T_NULL as i64);
        let zero = self.b.ins().iconst(types::I64, 0);
        self.b
            .ins()
            .jump(done, &[tf.into(), func.into(), tn.into(), zero.into()]);
        // An instance: its class's version, and its fields.
        self.b.switch_to_block(inst_b);
        let inst = self.b.ins().load(ptr, f, p, 8);
        let cls = self.b.ins().load(ptr, f, inst, l.inst_class);
        let ver = self.b.ins().load(types::I64, f, cls, l.type_attr_version);
        let want = self.b.ins().load(types::I64, f, at, MC_INST_VER);
        let func = self.b.ins().load(types::I64, f, at, MC_INST_FUNC);
        let limit = self.b.ins().load(types::I64, f, at, MC_INST_LIMIT);
        let lazy = self.b.ins().load(ptr, f, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, f, flag, 0);
        let borrow = self.b.ins().sload32(f, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, f, inst, l.inst_split_block);
        let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
        let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(unset, stale);
        let bad = self.b.ins().bor(bad, busy);
        let bad = self.b.ins().bor(bad, other);
        self.miss_if(bad, slow);
        let tf = self.b.ins().iconst(types::I64, T_FN as i64);
        let tr = self.b.ins().iconst(types::I64, T_R as i64);
        let hit_args = [tf.into(), func.into(), tr.into(), p.into()];
        // No fields at all, or none from the method's name on.
        let fields = self.b.create_block();
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        self.b.ins().brif(empty, done, &hit_args, fields, &[]);
        self.b.switch_to_block(fields);
        let keys = self.b.ins().load(ptr, f, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, f, cls, l.type_shared_keys);
        // (`uload32` zero-extends to `i64` itself.)
        let len = self.b.ins().uload32(f, block, l.split_len);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        let shadows = self.b.ins().icmp(IntCC::UnsignedGreaterThan, len, limit);
        let bad = self.b.ins().bor(foreign, shadows);
        self.miss_if(bad, slow);
        self.b.ins().jump(done, &hit_args);
    }

    /// [`h_global`]'s cache in line: the frame runs a function over its
    /// compile-time function's globals and builtins, the globals still
    /// have the cached stamp, and the value epoch is the cached one.
    /// Jumps to `done` with the value's words, or to `slow`.
    fn inline_global(&mut self, fl: &FrameLower<'_>, cache: i64, done: Block, slow: Block) {
        let f = MemFlags::trusted();
        let ptr = self.ptr;
        if fl.depth == 0 {
            // The evaluation's own function may be another with this code
            // (a lambda or a nested function, made anew each time its
            // `def` runs): the namespaces are what the read depends on,
            // and those functions share them.
            // SAFETY: the compile-time function is alive (see
            // `FrameLower::func`); each field is one pointer.
            let (want_g, want_b) = unsafe {
                let at = fl.func.cast::<u8>();
                (
                    at.add(F_GLOBALS as usize).cast::<usize>().read_unaligned(),
                    at.add(F_BUILTINS as usize).cast::<usize>().read_unaligned(),
                )
            };
            let top = self.b.ins().load(ptr, f, self.ctx, TOP_F_OFFSET);
            let g = self.b.ins().load(ptr, f, top, F_GLOBALS);
            let bi = self.b.ins().load(ptr, f, top, F_BUILTINS);
            let other_g = self.b.ins().icmp_imm(IntCC::NotEqual, g, want_g as i64);
            let other_b = self.b.ins().icmp_imm(IntCC::NotEqual, bi, want_b as i64);
            let other = self.b.ins().bor(other_g, other_b);
            self.miss_if(other, slow);
        }
        // SAFETY: the frame's function is alive while its code runs (see
        // `FrameLower::func`), and so its globals.
        let stamp_at =
            unsafe { (*fl.func).globals.as_ptr() } as usize + crate::object::DictData::STAMP_OFFSET;
        let stamp_at = self.b.ins().iconst(ptr, stamp_at as i64);
        let epoch_at = self
            .b
            .ins()
            .iconst(ptr, crate::object::global_value_epoch_ptr() as i64);
        let at = self.b.ins().iconst(ptr, cache);
        let stamp = self.b.ins().load(types::I64, f, stamp_at, 0);
        let epoch = self.b.ins().load(types::I64, f, epoch_at, 0);
        let want = self.b.ins().load(types::I64, f, at, GC_STAMP);
        let want_epoch = self.b.ins().load(types::I64, f, at, GC_EPOCH);
        let t = self.b.ins().load(types::I64, f, at, GC_TAG);
        let p = self.b.ins().load(types::I64, f, at, GC_PAY);
        let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, stamp, want);
        let moved = self.b.ins().icmp(IntCC::NotEqual, epoch, want_epoch);
        let bad = self.b.ins().bor(unset, stale);
        let bad = self.b.ins().bor(bad, moved);
        // A builtin's: the builtins unchanged, and no globals missing
        // their `__builtins__` (the helper's own conditions).
        // SAFETY: as for the globals.
        let bstamp_at = unsafe { (*fl.func).builtins.as_ptr() } as usize
            + crate::object::DictData::STAMP_OFFSET;
        let bstamp_at = self.b.ins().iconst(ptr, bstamp_at as i64);
        let bstamp = self.b.ins().load(types::I64, f, bstamp_at, 0);
        let bwant = self.b.ins().load(types::I64, f, at, GC_BSTAMP);
        let interp = self.b.ins().load(ptr, f, self.ctx, CTX_INTERP);
        let missing = self.b.ins().uload8(types::I64, f, interp, I_MISSING);
        let bstale = self.b.ins().icmp(IntCC::NotEqual, bstamp, bwant);
        let missing = self.b.ins().icmp_imm(IntCC::NotEqual, missing, 0);
        let bbad = self.b.ins().bor(bstale, missing);
        let builtin = self.b.ins().icmp_imm(IntCC::NotEqual, bwant, 0);
        let bbad = self.b.ins().band(bbad, builtin);
        let bad = self.b.ins().bor(bad, bbad);
        self.miss_if(bad, slow);
        self.b.ins().jump(done, &[t.into(), p.into()]);
    }

    /// The interpreter's indexed store (`core_store_attr` through the
    /// site's [`crate::FieldSlot`] at `slot`) in line, for a scalar value
    /// over a scalar field: the receiver register is a plain instance whose
    /// class has the slot's version and whose values, split over its
    /// class's names and borrowed by nobody, hold the slot's position. Its
    /// old value owns nothing, and neither does the new one (no write
    /// barrier, no release). Jumps to `done` stored, or to `slow` untouched.
    fn inline_store(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        (tr, pr): (Value, Value),
        (tv, pv): (Value, Value),
        slot: i64,
        done: Block,
        slow: Block,
    ) {
        let f = MemFlags::trusted();
        let ptr = self.ptr;
        // The value: a scalar register.
        let is_i = self.b.ins().icmp_imm(IntCC::Equal, tv, T_I as i64);
        let is_f = self.b.ins().icmp_imm(IntCC::Equal, tv, T_F as i64);
        let is_b = self.b.ins().icmp_imm(IntCC::Equal, tv, T_B as i64);
        let is_n = self.b.ins().icmp_imm(IntCC::Equal, tv, T_N as i64);
        let any = self.b.ins().bor(is_i, is_f);
        let any = self.b.ins().bor(any, is_b);
        let any = self.b.ins().bor(any, is_n);
        let not_scalar = self.b.ins().icmp_imm(IntCC::Equal, any, 0);
        let not_ref = self.b.ins().icmp_imm(IntCC::NotEqual, tr, T_R as i64);
        let bad = self.b.ins().bor(not_scalar, not_ref);
        self.miss_if(bad, slow);
        let otag = self.b.ins().uload8(types::I32, f, pr, 0);
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_instance));
        self.miss_if(not_inst, slow);
        let inst = self.b.ins().load(ptr, f, pr, 8);
        let cls = self.b.ins().load(ptr, f, inst, l.inst_class);
        let ver = self.b.ins().load(types::I64, f, cls, l.type_attr_version);
        let at = self.b.ins().iconst(ptr, slot);
        let want = self
            .b
            .ins()
            .load(types::I64, f, at, crate::FIELD_SLOT_VER as i32);
        let idx = self.b.ins().uload32(f, at, crate::FIELD_SLOT_IDX as i32);
        let lazy = self.b.ins().load(ptr, f, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, f, flag, 0);
        let watched = self.b.ins().iconst(ptr, l.dict_watchers as i64);
        let watched = self.b.ins().uload8(types::I64, f, watched, 0);
        let borrow = self.b.ins().sload32(f, inst, l.inst_split_borrow);
        let block = self.b.ins().load(ptr, f, inst, l.inst_split_block);
        let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
        let busy = self.b.ins().icmp_imm(IntCC::NotEqual, borrow, 0);
        let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
        let other = self.b.ins().bor(lazy, shared);
        let other = self.b.ins().bor(other, watched);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(unset, stale);
        let bad = self.b.ins().bor(bad, busy);
        let bad = self.b.ins().bor(bad, empty);
        let bad = self.b.ins().bor(bad, other);
        self.miss_if(bad, slow);
        let keys = self.b.ins().load(ptr, f, block, l.split_keys);
        let ckeys = self.b.ins().load(ptr, f, cls, l.type_shared_keys);
        let len = self.b.ins().uload32(f, block, l.split_len);
        let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
        let absent = self
            .b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
        let bad = self.b.ins().bor(foreign, absent);
        self.miss_if(bad, slow);
        let off = self.b.ins().ishl_imm(idx, 4);
        let v = self.b.ins().iadd(block, off);
        let v = self.b.ins().iadd_imm(v, i64::from(l.split_values));
        // The old value: a scalar, which owns nothing.
        let old = self.b.ins().uload8(types::I32, f, v, 0);
        let mut owns = self.b.ins().iconst(types::I8, 1);
        for tag in [l.tag_int, l.tag_float, l.tag_bool, l.tag_none] {
            let hit = self.b.ins().icmp_imm(IntCC::Equal, old, i64::from(tag));
            let clear = self.b.ins().bxor_imm(hit, 1);
            owns = self.b.ins().band(owns, clear);
        }
        self.miss_if(owns, slow);
        // The new value's tag byte and payload (a bool's byte at offset 1).
        let t_int = self.b.ins().iconst(types::I32, i64::from(l.tag_int));
        let t_float = self.b.ins().iconst(types::I32, i64::from(l.tag_float));
        let t_bool = self.b.ins().iconst(types::I32, i64::from(l.tag_bool));
        let t_none = self.b.ins().iconst(types::I32, i64::from(l.tag_none));
        let tag = self.b.ins().select(is_i, t_int, t_none);
        let tag = self.b.ins().select(is_f, t_float, tag);
        let tag = self.b.ins().select(is_b, t_bool, tag);
        self.b.ins().istore8(f, tag, v, 0);
        let byte = self.b.ins().band_imm(pv, 1);
        self.b.ins().istore8(f, byte, v, 1);
        self.b.ins().store(f, pv, v, 8);
        self.b.ins().jump(done, &[]);
    }

    /// A class attribute the site's stamp remembers, in line: the receiver
    /// register `(t, p)` is a class at the stamp's version, which resolved
    /// the name to a scalar (see `class_attr_fill`). Jumps to `done` with
    /// its words, or to `slow`.
    fn inline_class_attr(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        t: Value,
        p: Value,
        slot: i64,
        done: Block,
        slow: Block,
    ) {
        let f = MemFlags::trusted();
        let ptr = self.ptr;
        let not_ref = self.b.ins().icmp_imm(IntCC::NotEqual, t, T_R as i64);
        self.miss_if(not_ref, slow);
        let otag = self.b.ins().uload8(types::I32, f, p, 0);
        let not_type = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(l.tag_type));
        self.miss_if(not_type, slow);
        let cls = self.b.ins().load(ptr, f, p, 8);
        let ver = self.b.ins().load(types::I64, f, cls, l.type_attr_version);
        let at = self.b.ins().iconst(ptr, slot);
        let want = self.b.ins().load(types::I64, f, at, 0);
        let tag = self.b.ins().load(types::I64, f, at, 8);
        let bits = self.b.ins().load(types::I64, f, at, 16);
        let unset = self.b.ins().icmp_imm(IntCC::Equal, want, 0);
        let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
        let bad = self.b.ins().bor(unset, stale);
        self.miss_if(bad, slow);
        for (stamp, vtag) in CLASS_ATTR_SCALARS {
            let next = self.b.create_block();
            let hit = self.b.ins().icmp_imm(IntCC::Equal, tag, stamp as i64);
            let tv = self.b.ins().iconst(types::I64, vtag as i64);
            let pay = if vtag == T_N {
                self.b.ins().iconst(types::I64, 0)
            } else {
                bits
            };
            self.b
                .ins()
                .brif(hit, done, &[tv.into(), pay.into()], next, &[]);
            self.b.switch_to_block(next);
        }
        self.b.ins().jump(slow, &[]);
    }

    /// Load the result words a helper left at `ctx.out[k..k + 2]` into `r`.
    fn set_out(&mut self, fl: &FrameLower<'_>, r: u8, k: i32) {
        let flags = MemFlags::trusted();
        let t = self.b.ins().load(types::I64, flags, self.ctx, 8 * k);
        let p = self.b.ins().load(types::I64, flags, self.ctx, 8 * k + 8);
        self.set(fl, r, t, p);
    }

    /// A boolean (`i8`) into register `r` as `V::B`.
    fn set_bool(&mut self, fl: &FrameLower<'_>, r: u8, bit: Value) {
        let t = self.b.ins().iconst(types::I64, T_B as i64);
        let p = self.b.ins().uextend(types::I64, bit);
        self.set(fl, r, t, p);
    }

    /// A payload word as the float it holds.
    fn as_f64(&mut self, p: Value) -> Value {
        self.b.ins().bitcast(types::F64, MemFlags::new(), p)
    }

    fn u32c(&mut self, x: u32) -> Value {
        self.b.ins().iconst(types::I32, i64::from(x))
    }

    /// Decline unless the `0`/`1` helper result `r` is not `2`; the `i8`
    /// bit.
    fn bit_or_decline(&mut self, r: Value) -> Value {
        let declines = self.b.ins().icmp_imm(IntCC::Equal, r, 2);
        let ok = self.b.create_block();
        self.b.ins().brif(declines, self.decline, &[], ok, &[]);
        self.b.switch_to_block(ok);
        self.b.ins().ireduce(types::I8, r)
    }

    /// A register's truth as an `i8`, declining where the interpreter's
    /// `truth` would: in line for the scalar tags, through the helper for
    /// a heap value.
    fn truth(&mut self, fl: &FrameLower<'_>, src: u8) -> Value {
        let (t, p) = self.get(fl, src);
        let merge = self.b.create_block();
        self.b.append_block_param(merge, types::I8);
        let not_b = self.b.create_block();
        let not_i = self.b.create_block();
        let not_n = self.b.create_block();
        let is_b = self.b.ins().icmp_imm(IntCC::Equal, t, T_B as i64);
        let low = self.b.ins().band_imm(p, 0xff);
        let b_truth = self.b.ins().icmp_imm(IntCC::NotEqual, low, 0);
        self.b
            .ins()
            .brif(is_b, merge, &[b_truth.into()], not_b, &[]);
        self.b.switch_to_block(not_b);
        let is_i = self.b.ins().icmp_imm(IntCC::Equal, t, T_I as i64);
        let i_truth = self.b.ins().icmp_imm(IntCC::NotEqual, p, 0);
        self.b
            .ins()
            .brif(is_i, merge, &[i_truth.into()], not_i, &[]);
        self.b.switch_to_block(not_i);
        let is_n = self.b.ins().icmp_imm(IntCC::Equal, t, T_N as i64);
        let falsy = self.b.ins().iconst(types::I8, 0);
        self.b.ins().brif(is_n, merge, &[falsy.into()], not_n, &[]);
        self.b.switch_to_block(not_n);
        let r = self.call(h_truth as *const () as usize, &[t, p]);
        let bit = self.bit_or_decline(r);
        self.b.ins().jump(merge, &[bit.into()]);
        self.b.switch_to_block(merge);
        self.b.block_params(merge)[0]
    }

    fn lower(
        &mut self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        plan: &LeafPlan,
        f: &Rc<PyFunction>,
    ) -> Option<()> {
        let entry = self.b.create_block();
        self.b.append_block_params_for_function_params(entry);
        self.b.switch_to_block(entry);
        self.ctx = self.b.block_params(entry)[0];
        let argw = self.b.block_params(entry)[1];
        self.decline = self.b.create_block();
        let fr = self.b.ins().iadd_imm(self.ctx, i64::from(TOP_OFFSET));
        let fl = self.frame(plan, code, ext, fr, 0, None, Rc::as_ptr(f));
        self.keep.push((Rc::downgrade(f), None));
        let flags = MemFlags::trusted();
        for k in 0..usize::from(plan.nargs) {
            let t = self.b.ins().load(types::I64, flags, argw, (16 * k) as i32);
            let p = self
                .b
                .ins()
                .load(types::I64, flags, argw, (16 * k + 8) as i32);
            self.set(&fl, k as u8, t, p);
        }
        self.b.ins().jump(fl.blocks[0], &[]);
        self.body(&fl)?;
        self.b.switch_to_block(self.decline);
        let one = self.b.ins().iconst(types::I32, 1);
        self.b.ins().return_(&[one]);
        self.b.seal_all_blocks();
        Some(())
    }

    /// Declare a frame's registers (zeroed in the current block) and its
    /// op blocks.
    fn frame<'p>(
        &mut self,
        plan: &'p LeafPlan,
        code: &'p CodeObject,
        ext: &'p CodeConstObjects,
        fr: Value,
        depth: u8,
        ret: Option<(Variable, Variable, Block)>,
        func: *const PyFunction,
    ) -> FrameLower<'p> {
        let nregs = usize::from(plan.nregs);
        let mut tags = Vec::with_capacity(nregs);
        let mut pays = Vec::with_capacity(nregs);
        let zero = self.b.ins().iconst(types::I64, 0);
        for _ in 0..nregs {
            let t = self.b.declare_var(types::I64);
            let p = self.b.declare_var(types::I64);
            self.b.def_var(t, zero);
            self.b.def_var(p, zero);
            tags.push(t);
            pays.push(p);
        }
        let blocks = (0..plan.ops.len()).map(|_| self.b.create_block()).collect();
        // Conservatively: a store anywhere earlier in the op order.
        let mut seen = false;
        let may_store = plan
            .ops
            .iter()
            .map(|op| {
                let before = seen;
                seen |= matches!(op, Op::StoreAttr { .. } | Op::StoreItem { .. });
                before
            })
            .collect();
        let _ = ext;
        let mut fl = FrameLower {
            plan,
            code,
            fr,
            depth,
            tags,
            pays,
            blocks,
            ret,
            may_store,
            func,
            known: Vec::new(),
        };
        // The registers some read of which finds its receiver proved.
        for (i, op) in plan.ops.iter().enumerate() {
            let Op::Attr { src: reg, pc, .. } = *op else {
                continue;
            };
            let slots = Self::slot_site(code, pc);
            if fl.known.iter().any(|k| k.reg == reg && k.slots == slots)
                || !Self::proved_before(&fl, i)
            {
                continue;
            }
            let ver = self.b.declare_var(types::I64);
            let base = self.b.declare_var(types::I64);
            let none = self.b.ins().iconst(types::I64, UNPROVEN);
            self.b.def_var(ver, none);
            self.b.def_var(base, none);
            fl.known.push(Known {
                reg,
                slots,
                ver,
                base,
            });
        }
        fl
    }

    /// Whether the interpreter has seen the attribute site at `pc` read a
    /// member slot (it reads one in line too).
    fn slot_site(code: &CodeObject, pc: u16) -> bool {
        crate::tier2::published_obj_layout().is_some_and(|l| l.slots_ok)
            && matches!(
                code.caches.get(u32::from(pc)),
                weavepy_compiler::InlineCache::LoadAttrSlot { .. }
            )
    }

    /// Whether the attribute read at op `i` is only reached through an
    /// earlier read of the same register and kind, with nothing between them that
    /// could change the receiver or its values: no write of the register,
    /// no store, no call and no `__dict__` taken.
    fn proved_before(fl: &FrameLower<'_>, i: usize) -> bool {
        let Some(&Op::Attr { src, pc, .. }) = fl.plan.ops.get(i) else {
            return false;
        };
        for j in (0..i).rev() {
            let op = fl.plan.ops[j];
            // (A jump from before op `j` to past it goes around it.)
            let around = fl.plan.ops[..j].iter().any(|o| {
                matches!(*o, Op::BranchIf { target, .. }
                    | Op::BranchNone { target, .. }
                    | Op::Jump { target } if usize::from(target) > j && usize::from(target) <= i)
            });
            if around || op.writes().contains(&Some(src)) {
                return false;
            }
            match op {
                Op::Attr { name, .. }
                    if fl
                        .code
                        .names
                        .get(usize::from(name))
                        .is_none_or(|n| n.starts_with("__")) =>
                {
                    return false
                }
                Op::Attr { src: s, pc: at, .. }
                    if s == src && Self::slot_site(fl.code, at) == Self::slot_site(fl.code, pc) =>
                {
                    return true
                }
                Op::Call { .. } | Op::StoreAttr { .. } | Op::StoreItem { .. } => return false,
                _ => {}
            }
        }
        false
    }

    /// The field at the site `cache` of a receiver an earlier read proved
    /// (`known`), as register words; to `miss` where that read missed or
    /// this site's entry is another class's or no such field.
    fn known_field(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        known: Known,
        cache: i64,
        miss: Block,
    ) -> (Value, Value) {
        let f = MemFlags::trusted();
        let ptr = self.ptr;
        let ver = self.b.use_var(known.ver);
        let base = self.b.use_var(known.base);
        let at = self.b.ins().iconst(ptr, cache);
        let want = self.b.ins().load(types::I64, f, at, FIELD_VER_OFFSET);
        let idx = self.b.ins().uload32(f, at, FIELD_IDX_OFFSET);
        let other = self.b.ins().icmp(IntCC::NotEqual, ver, want);
        let v = if known.slots {
            let bit = self.b.ins().band_imm(idx, i64::from(SLOT_FIELD));
            let split = self.b.ins().icmp_imm(IntCC::Equal, bit, 0);
            let bad = self.b.ins().bor(other, split);
            self.miss_if(bad, miss);
            let i = self.b.ins().band_imm(idx, i64::from(!SLOT_FIELD));
            let off = self.b.ins().ishl_imm(i, 4);
            let v = self.b.ins().iadd(base, off);
            let vt = self.b.ins().uload8(types::I32, f, v, 0);
            let none = self
                .b
                .ins()
                .icmp_imm(IntCC::Equal, vt, i64::from(l.tag_unbound));
            self.miss_if(none, miss);
            v
        } else {
            self.miss_if(other, miss);
            let len = self.b.ins().uload32(f, base, l.split_len);
            let absent = self
                .b
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, idx, len);
            self.miss_if(absent, miss);
            let off = self.b.ins().ishl_imm(idx, 4);
            let v = self.b.ins().iadd(base, off);
            self.b.ins().iadd_imm(v, i64::from(l.split_values))
        };
        self.norm(l, v)
    }

    /// The object at `v` as register words: the scalars by value, anything
    /// else by reference.
    fn norm(&mut self, l: &weavepy_jit::ObjLayout, v: Value) -> (Value, Value) {
        let f = MemFlags::trusted();
        let table = NORM_TAGS.get_or_init(|| {
            let mut t = [T_R as u8; 256];
            for (tag, vtag) in [
                (l.tag_int, T_I),
                (l.tag_float, T_F),
                (l.tag_bool, T_B),
                (l.tag_none, T_N),
            ] {
                t[usize::from(tag)] = vtag as u8;
            }
            t
        });
        let tag = self.b.ins().uload8(types::I64, f, v, 0);
        let at = self.b.ins().iconst(self.ptr, table.as_ptr() as i64);
        let at = self.b.ins().iadd(at, tag);
        let rt = self.b.ins().uload8(types::I64, f, at, 0);
        let word = self.b.ins().load(types::I64, f, v, 8);
        let byte = self.b.ins().uload8(types::I64, f, v, 1);
        // (`None`'s payload is never read: see `value`.)
        let is_ref = self.b.ins().icmp_imm(IntCC::Equal, rt, T_R as i64);
        let rp = self.b.ins().select(is_ref, v, word);
        let is_bool = self.b.ins().icmp_imm(IntCC::Equal, rt, T_B as i64);
        let rp = self.b.ins().select(is_bool, byte, rp);
        (rt, rp)
    }

    /// Lower every op of a frame into its blocks.
    fn body(&mut self, fl: &FrameLower<'_>) -> Option<()> {
        for (i, op) in fl.plan.ops.iter().enumerate() {
            self.b.switch_to_block(fl.blocks[i]);
            if self.op(fl, i, op)? {
                // Falls through (the translation ends every path in a
                // return or a jump, so a next op exists).
                let next = *fl.blocks.get(i + 1)?;
                self.b.ins().jump(next, &[]);
            }
        }
        Some(())
    }

    /// The pure-leaf callee to compile in line for the `CALL` at op `i`
    /// whose callee register `at` a method load filled: what that load's
    /// site last resolved, with its plan and arity (self included).
    fn inline_target(
        &self,
        fl: &FrameLower<'_>,
        i: usize,
        at: u8,
        argc: u8,
    ) -> Option<(
        Rc<PyFunction>,
        Rc<CodeObject>,
        &'static CodeConstObjects,
        &'static LeafPlan,
    )> {
        if fl.depth >= INLINE_DEPTH || (self.effect && fl.depth == 0 && fl.may_store[i]) {
            return None;
        }
        let (pc, _) = fl.plan.ops[..i].iter().rev().find_map(|op| match *op {
            Op::Method { dst, pc, name, .. } if dst == at => Some((pc, name)),
            _ => None,
        })?;
        let f = crate::code_method_slot(fl.code, u32::from(pc))?.last_fn()?;
        let ccode = f.code();
        if !crate::code_nests_as_leaf(&ccode)
            || !Interpreter::leaf_code_ok(&ccode)
            || crate::leaf_arity(&ccode) != usize::from(argc) + 1
            || ccode.has_varkeywords
        {
            return None;
        }
        let cext = crate::code_vm_ext(&ccode)?;
        let cplan = cext
            .leaf_plan
            .get_or_init(|| super::build(&ccode, cext).map(Box::new))
            .as_deref()?;
        // A pure callee stores nothing.
        if cplan
            .ops
            .iter()
            .any(|op| matches!(op, Op::StoreAttr { .. } | Op::StoreItem { .. }))
        {
            return None;
        }
        // SAFETY: `ccode` (kept alive with the compiled code) owns its
        // extension and plan, which never move.
        let (cext, cplan) = unsafe { (&*std::ptr::from_ref(cext), &*std::ptr::from_ref(cplan)) };
        Some((f, ccode, cext, cplan))
    }

    /// [`Self::inline_target`] for a plain function call: the callee
    /// register `at` was last filled by a global load, and that name is
    /// bound to a pure-leaf function in the compile-time function's
    /// globals now. A global's value reaches the register as a borrowed
    /// object, so the call's guard reads it: the last two results are the
    /// function value's tag byte and payload word.
    #[allow(clippy::type_complexity)]
    fn inline_global_target(
        &self,
        fl: &FrameLower<'_>,
        i: usize,
        at: u8,
        argc: u8,
    ) -> Option<(
        (
            Rc<PyFunction>,
            Rc<CodeObject>,
            &'static CodeConstObjects,
            &'static LeafPlan,
        ),
        u8,
        u64,
    )> {
        if fl.depth >= INLINE_DEPTH || (self.effect && fl.depth == 0 && fl.may_store[i]) {
            return None;
        }
        let writer = fl.plan.ops[..i]
            .iter()
            .rev()
            .find(|op| op.writes().contains(&Some(at)))?;
        let Op::Global { pc, .. } = *writer else {
            return None;
        };
        let name = fl
            .code
            .names
            .get(fl.code.instructions.get(usize::from(pc))?.arg as usize)?;
        // SAFETY: the compile-time function is alive (see
        // `FrameLower::func`); a read that runs no code, the function
        // cloned out of it at once. A value is at least two words: its
        // tag byte first, a pointer payload in the second.
        let (f, tag, word) = unsafe {
            let held = (*(*fl.func).globals.as_ptr()).get(&crate::object::StrKey(name))?;
            let Object::Function(f) = held else {
                return None;
            };
            let at = std::ptr::from_ref(held).cast::<u8>();
            (
                f.clone(),
                at.read(),
                at.add(8).cast::<u64>().read_unaligned(),
            )
        };
        // (The payload word must be the function's own pointer, or the
        // guard below would not name it.)
        // SAFETY: an `Rc` is one pointer word.
        if word != unsafe { std::mem::transmute_copy::<Rc<PyFunction>, usize>(&f) } as u64 {
            return None;
        }
        let ccode = f.code();
        if !crate::code_nests_as_leaf(&ccode)
            || !Interpreter::leaf_code_ok(&ccode)
            || crate::leaf_arity(&ccode) != usize::from(argc)
            || ccode.has_varkeywords
        {
            return None;
        }
        let cext = crate::code_vm_ext(&ccode)?;
        let cplan = cext
            .leaf_plan
            .get_or_init(|| super::build(&ccode, cext).map(Box::new))
            .as_deref()?;
        if cplan
            .ops
            .iter()
            .any(|op| matches!(op, Op::StoreAttr { .. } | Op::StoreItem { .. }))
        {
            return None;
        }
        // SAFETY: as in `inline_target`.
        let (cext, cplan) = unsafe { (&*std::ptr::from_ref(cext), &*std::ptr::from_ref(cplan)) };
        Some(((f, ccode, cext, cplan), tag, word))
    }

    /// Lower one op; whether it falls through to the next.
    #[allow(clippy::too_many_lines)]
    fn op(&mut self, fl: &FrameLower<'_>, i: usize, op: &Op) -> Option<bool> {
        let effect = self.effect && fl.depth == 0;
        match *op {
            Op::Move { dst, src } => {
                let (t, p) = self.get(fl, src);
                self.set(fl, dst, t, p);
            }
            Op::Const { dst, k } => {
                let [t, p] = words(*fl.plan.consts.get(usize::from(k))?);
                let t = self.b.ins().iconst(types::I64, t as i64);
                let p = self.b.ins().iconst(types::I64, p as i64);
                self.set(fl, dst, t, p);
            }
            Op::Global { dst, pc } => {
                let Some(slot) = crate::code_stamp_slot(fl.code, u32::from(pc)) else {
                    self.b.ins().jump(self.decline, &[]);
                    return Some(false);
                };
                let slot = self
                    .b
                    .ins()
                    .iconst(self.ptr, std::ptr::from_ref(slot) as i64);
                let cache = Box::<GlobalCache>::default();
                let cache_at = std::ptr::from_ref(&*cache) as i64;
                self.globals.push(cache);
                let done = self.b.create_block();
                self.b.append_block_param(done, types::I64);
                self.b.append_block_param(done, types::I64);
                let slow = self.b.create_block();
                self.inline_global(fl, cache_at, done, slow);
                self.b.switch_to_block(slow);
                let cache_v = self.b.ins().iconst(self.ptr, cache_at);
                let pc = self.u32c(u32::from(pc));
                let st = self.call(
                    h_global as *const () as usize,
                    &[self.ctx, fl.fr, slot, cache_v, pc],
                );
                self.check(st);
                let flags = MemFlags::trusted();
                let t = self.b.ins().load(types::I64, flags, self.ctx, 0);
                let p = self.b.ins().load(types::I64, flags, self.ctx, 8);
                self.b.ins().jump(done, &[t.into(), p.into()]);
                self.b.switch_to_block(done);
                let (t, p) = (self.b.block_params(done)[0], self.b.block_params(done)[1]);
                self.set(fl, dst, t, p);
            }
            Op::Deref { dst, idx } => {
                let idx = self.u32c(u32::from(idx));
                let st = self.call(h_deref as *const () as usize, &[self.ctx, fl.fr, idx]);
                self.check(st);
                let flags = MemFlags::trusted();
                let t = self.b.ins().load(types::I64, flags, self.ctx, 0);
                let p = self.b.ins().load(types::I64, flags, self.ctx, 8);
                self.set(fl, dst, t, p);
            }
            Op::Attr { dst, src, pc, name }
                if fl
                    .code
                    .names
                    .get(usize::from(name))
                    .is_some_and(|n| &**n == "__class__") =>
            {
                let (t, p) = self.get(fl, src);
                let pn = self.u32c(u32::from(pc) | u32::from(name) << 16);
                let addr = if effect {
                    h_class::<true> as *const () as usize
                } else {
                    h_class::<false> as *const () as usize
                };
                let st = self.call(addr, &[self.ctx, fl.fr, t, p, pn]);
                self.check(st);
                let flags = MemFlags::trusted();
                let rt = self.b.ins().load(types::I64, flags, self.ctx, 0);
                let rp = self.b.ins().load(types::I64, flags, self.ctx, 8);
                self.set(fl, dst, rt, rp);
            }
            Op::Attr { dst, src, pc, name } => {
                let (t, p) = self.get(fl, src);
                let pn = self.u32c(u32::from(pc) | u32::from(name) << 16);
                let cache = Box::<FieldCache>::default();
                let cache_at = std::ptr::from_ref(&*cache) as i64;
                let cache_v = self.b.ins().iconst(self.ptr, cache_at);
                self.fields.push(cache);
                // The site's most recent field, read in line.
                let done = self.b.create_block();
                self.b.append_block_param(done, types::I64);
                self.b.append_block_param(done, types::I64);
                if let Some(l) = crate::tier2::published_obj_layout() {
                    let slow = self.b.create_block();
                    let slots = Self::slot_site(fl.code, pc);
                    let of = |k: &&Known| k.reg == src && k.slots == slots;
                    let known = fl.known.iter().find(of).copied();
                    let (vt, vp) = match known {
                        Some(k) if Self::proved_before(fl, i) => {
                            self.known_field(l, k, cache_at, slow)
                        }
                        note => {
                            // (Nothing known where this read misses.)
                            if let Some(k) = note {
                                let none = self.b.ins().iconst(types::I64, UNPROVEN);
                                self.b.def_var(k.ver, none);
                                self.b.def_var(k.base, none);
                            }
                            self.inline_field(l, t, p, cache_at, effect, slots, note, slow)
                        }
                    };
                    self.b.ins().jump(done, &[vt.into(), vp.into()]);
                    self.b.switch_to_block(slow);
                    if let Some(slot) = crate::code_stamp_slot(fl.code, u32::from(pc)) {
                        let slow = self.b.create_block();
                        let slot = std::ptr::from_ref(slot) as i64;
                        self.inline_class_attr(l, t, p, slot, done, slow);
                        self.b.switch_to_block(slow);
                    }
                }
                let addr = if effect {
                    h_field::<true> as *const () as usize
                } else {
                    h_field::<false> as *const () as usize
                };
                let st = self.call(addr, &[self.ctx, fl.fr, cache_v, t, p, pn]);
                self.check(st);
                let flags = MemFlags::trusted();
                let rt = self.b.ins().load(types::I64, flags, self.ctx, 0);
                let rp = self.b.ins().load(types::I64, flags, self.ctx, 8);
                self.b.ins().jump(done, &[rt.into(), rp.into()]);
                self.b.switch_to_block(done);
                let (rt, rp) = (self.b.block_params(done)[0], self.b.block_params(done)[1]);
                self.set(fl, dst, rt, rp);
            }
            Op::Method { dst, src, pc, name } => {
                let Some(ms) = crate::code_method_slot(fl.code, u32::from(pc)) else {
                    self.b.ins().jump(self.decline, &[]);
                    return Some(false);
                };
                let (t, p) = self.get(fl, src);
                let cache = Box::new(MethodCache::new());
                let cache_at = std::ptr::from_ref(&*cache) as i64;
                self.methods.push(cache);
                let done = self.b.create_block();
                for _ in 0..4 {
                    self.b.append_block_param(done, types::I64);
                }
                let slow = self.b.create_block();
                if let Some(l) = crate::tier2::published_obj_layout() {
                    self.inline_method(l, t, p, cache_at, done, slow);
                } else {
                    self.b.ins().jump(slow, &[]);
                }
                self.b.switch_to_block(slow);
                let ms = self.b.ins().iconst(self.ptr, std::ptr::from_ref(ms) as i64);
                let cache_v = self.b.ins().iconst(self.ptr, cache_at);
                let nm = self.u32c(u32::from(name));
                let st = self.call(
                    h_method as *const () as usize,
                    &[self.ctx, fl.fr, ms, cache_v, t, p, nm],
                );
                self.check(st);
                let flags = MemFlags::trusted();
                let w: Vec<_> = (0..4)
                    .map(|k| self.b.ins().load(types::I64, flags, self.ctx, 8 * k).into())
                    .collect();
                self.b.ins().jump(done, &w);
                self.b.switch_to_block(done);
                let ps = self.b.block_params(done).to_vec();
                self.set(fl, dst, ps[0], ps[1]);
                self.set(fl, dst + 1, ps[2], ps[3]);
            }
            Op::Compare { dst, a, b, kind } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let cc = match kind {
                    k if k == CompareKind::Lt as u8 => IntCC::SignedLessThan,
                    k if k == CompareKind::LtE as u8 => IntCC::SignedLessThanOrEqual,
                    k if k == CompareKind::Eq as u8 => IntCC::Equal,
                    k if k == CompareKind::NotEq as u8 => IntCC::NotEqual,
                    k if k == CompareKind::Gt as u8 => IntCC::SignedGreaterThan,
                    k if k == CompareKind::GtE as u8 => IntCC::SignedGreaterThanOrEqual,
                    _ => return None,
                };
                let fcc = match kind {
                    k if k == CompareKind::Lt as u8 => FloatCC::LessThan,
                    k if k == CompareKind::LtE as u8 => FloatCC::LessThanOrEqual,
                    k if k == CompareKind::Eq as u8 => FloatCC::Equal,
                    k if k == CompareKind::NotEq as u8 => FloatCC::NotEqual,
                    k if k == CompareKind::Gt as u8 => FloatCC::GreaterThan,
                    _ => FloatCC::GreaterThanOrEqual,
                };
                // Two ints, or two floats, compare in line.
                let ia = self.b.ins().icmp_imm(IntCC::Equal, ta, T_I as i64);
                let ib = self.b.ins().icmp_imm(IntCC::Equal, tb, T_I as i64);
                let both = self.b.ins().band(ia, ib);
                let fast = self.b.create_block();
                let not_int = self.b.create_block();
                let float = self.b.create_block();
                let slow = self.b.create_block();
                let merge = self.b.create_block();
                self.b.append_block_param(merge, types::I8);
                self.b.ins().brif(both, fast, &[], not_int, &[]);
                self.b.switch_to_block(fast);
                let bit = self.b.ins().icmp(cc, pa, pb);
                self.b.ins().jump(merge, &[bit.into()]);
                self.b.switch_to_block(not_int);
                let fa = self.b.ins().icmp_imm(IntCC::Equal, ta, T_F as i64);
                let fb = self.b.ins().icmp_imm(IntCC::Equal, tb, T_F as i64);
                let both = self.b.ins().band(fa, fb);
                self.b.ins().brif(both, float, &[], slow, &[]);
                self.b.switch_to_block(float);
                let (xa, xb) = (self.as_f64(pa), self.as_f64(pb));
                // A NaN declines, as the interpreter's `compare` does.
                let nan = self.b.ins().fcmp(FloatCC::Unordered, xa, xb);
                let ordered = self.b.create_block();
                self.b.ins().brif(nan, self.decline, &[], ordered, &[]);
                self.b.switch_to_block(ordered);
                let bit = self.b.ins().fcmp(fcc, xa, xb);
                self.b.ins().jump(merge, &[bit.into()]);
                self.b.switch_to_block(slow);
                let k = self.u32c(u32::from(kind) | u32::from(fl.depth) << 8);
                let r = self.call(
                    h_compare as *const () as usize,
                    &[self.ctx, ta, pa, tb, pb, k],
                );
                let bit = self.bit_or_decline(r);
                self.b.ins().jump(merge, &[bit.into()]);
                self.b.switch_to_block(merge);
                let bit = self.b.block_params(merge)[0];
                self.set_bool(fl, dst, bit);
            }
            Op::ItemsCompare {
                dst,
                a0,
                a1,
                a2,
                b0,
                b1,
                b2,
                n,
                kind,
            } => {
                let cc = match kind {
                    k if k == CompareKind::Lt as u8 => IntCC::SignedLessThan,
                    k if k == CompareKind::LtE as u8 => IntCC::SignedLessThanOrEqual,
                    k if k == CompareKind::Eq as u8 => IntCC::Equal,
                    k if k == CompareKind::NotEq as u8 => IntCC::NotEqual,
                    k if k == CompareKind::Gt as u8 => IntCC::SignedGreaterThan,
                    k if k == CompareKind::GtE as u8 => IntCC::SignedGreaterThanOrEqual,
                    _ => return None,
                };
                let (ta0, pa0) = self.get(fl, a0);
                let (ta1, pa1) = self.get(fl, a1);
                let (ta2, pa2) = self.get(fl, a2);
                let (tb0, pb0) = self.get(fl, b0);
                let (tb1, pb1) = self.get(fl, b1);
                let (tb2, pb2) = self.get(fl, b2);
                // Two first items that are unequal ints decide in line;
                // anything else takes the helper.
                let ia = self.b.ins().icmp_imm(IntCC::Equal, ta0, T_I as i64);
                let ib = self.b.ins().icmp_imm(IntCC::Equal, tb0, T_I as i64);
                let ne = self.b.ins().icmp(IntCC::NotEqual, pa0, pb0);
                let both = self.b.ins().band(ia, ib);
                let fast = self.b.ins().band(both, ne);
                let first = self.b.create_block();
                let slow = self.b.create_block();
                let merge = self.b.create_block();
                self.b.append_block_param(merge, types::I8);
                self.b.ins().brif(fast, first, &[], slow, &[]);
                self.b.switch_to_block(first);
                let bit = self.b.ins().icmp(cc, pa0, pb0);
                self.b.ins().jump(merge, &[bit.into()]);
                self.b.switch_to_block(slow);
                let k = self.u32c(u32::from(n) | u32::from(kind) << 8);
                let r = self.call(
                    h_items_compare as *const () as usize,
                    &[
                        ta0, pa0, ta1, pa1, ta2, pa2, tb0, pb0, tb1, pb1, tb2, pb2, k,
                    ],
                );
                let bit = self.bit_or_decline(r);
                self.b.ins().jump(merge, &[bit.into()]);
                self.b.switch_to_block(merge);
                let bit = self.b.block_params(merge)[0];
                self.set_bool(fl, dst, bit);
            }
            Op::Is { dst, a, b, invert } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let r = self.call(h_is as *const () as usize, &[ta, pa, tb, pb]);
                let r = if invert {
                    self.b.ins().bxor_imm(r, 1)
                } else {
                    r
                };
                let bit = self.b.ins().ireduce(types::I8, r);
                self.set_bool(fl, dst, bit);
            }
            Op::SameClass {
                dst,
                a,
                b,
                invert,
                pa,
                pb,
                name,
            } => {
                let (ta, va) = self.get(fl, a);
                let (tb, vb) = self.get(fl, b);
                let pcs = self.u32c(u32::from(pa) | u32::from(pb) << 16);
                let ni = self.u32c(u32::from(name) | u32::from(invert) << 31);
                let addr = if effect {
                    h_same_class::<true> as *const () as usize
                } else {
                    h_same_class::<false> as *const () as usize
                };
                let st = self.call(addr, &[self.ctx, fl.fr, ta, va, tb, vb, pcs, ni]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Truth { dst, src } => {
                let bit = self.truth(fl, src);
                self.set_bool(fl, dst, bit);
            }
            Op::Unary { dst, src, kind } => {
                let (t, p) = self.get(fl, src);
                let k = self.u32c(u32::from(kind));
                let st = self.call(h_unary as *const () as usize, &[self.ctx, t, p, k]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Binary { dst, a, b, kind } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let int_op = [BinOpKind::Add, BinOpKind::Sub, BinOpKind::Mult]
                    .into_iter()
                    .find(|k| *k as u8 == kind);
                let float_div = kind == BinOpKind::Div as u8;
                let merge = self.b.create_block();
                self.b.append_block_param(merge, types::I64);
                self.b.append_block_param(merge, types::I64);
                let slow = self.b.create_block();
                if let Some(k) = int_op {
                    // Two ints add, subtract and multiply in line; an
                    // overflow declines (the interpreter's `binary` does).
                    let ia = self.b.ins().icmp_imm(IntCC::Equal, ta, T_I as i64);
                    let ib = self.b.ins().icmp_imm(IntCC::Equal, tb, T_I as i64);
                    let both = self.b.ins().band(ia, ib);
                    let fast = self.b.create_block();
                    let not_int = self.b.create_block();
                    self.b.ins().brif(both, fast, &[], not_int, &[]);
                    self.b.switch_to_block(fast);
                    let (r, ovf) = match k {
                        BinOpKind::Add => {
                            let r = self.b.ins().iadd(pa, pb);
                            let axr = self.b.ins().bxor(pa, r);
                            let bxr = self.b.ins().bxor(pb, r);
                            let and = self.b.ins().band(axr, bxr);
                            (r, self.b.ins().icmp_imm(IntCC::SignedLessThan, and, 0))
                        }
                        BinOpKind::Sub => {
                            let r = self.b.ins().isub(pa, pb);
                            let axb = self.b.ins().bxor(pa, pb);
                            let axr = self.b.ins().bxor(pa, r);
                            let and = self.b.ins().band(axb, axr);
                            (r, self.b.ins().icmp_imm(IntCC::SignedLessThan, and, 0))
                        }
                        _ => {
                            let lo = self.b.ins().imul(pa, pb);
                            let hi = self.b.ins().smulhi(pa, pb);
                            let sign = self.b.ins().sshr_imm(lo, 63);
                            (lo, self.b.ins().icmp(IntCC::NotEqual, hi, sign))
                        }
                    };
                    let ok = self.b.create_block();
                    self.b.ins().brif(ovf, self.decline, &[], ok, &[]);
                    self.b.switch_to_block(ok);
                    let ti = self.b.ins().iconst(types::I64, T_I as i64);
                    self.b.ins().jump(merge, &[ti.into(), r.into()]);
                    // Two floats in line too; a NaN result takes the helper
                    // (which gives it its identity).
                    self.b.switch_to_block(not_int);
                    let fa = self.b.ins().icmp_imm(IntCC::Equal, ta, T_F as i64);
                    let fb = self.b.ins().icmp_imm(IntCC::Equal, tb, T_F as i64);
                    let both = self.b.ins().band(fa, fb);
                    let float = self.b.create_block();
                    self.b.ins().brif(both, float, &[], slow, &[]);
                    self.b.switch_to_block(float);
                    let (xa, xb) = (self.as_f64(pa), self.as_f64(pb));
                    let r = match k {
                        BinOpKind::Add => self.b.ins().fadd(xa, xb),
                        BinOpKind::Sub => self.b.ins().fsub(xa, xb),
                        _ => self.b.ins().fmul(xa, xb),
                    };
                    let nan = self.b.ins().fcmp(FloatCC::Unordered, r, r);
                    let fine = self.b.create_block();
                    self.b.ins().brif(nan, slow, &[], fine, &[]);
                    self.b.switch_to_block(fine);
                    let bits = self.b.ins().bitcast(types::I64, MemFlags::new(), r);
                    let tf = self.b.ins().iconst(types::I64, T_F as i64);
                    self.b.ins().jump(merge, &[tf.into(), bits.into()]);
                } else if float_div {
                    // Two floats divide in line by a nonzero divisor; a NaN
                    // result takes the helper.
                    let fa = self.b.ins().icmp_imm(IntCC::Equal, ta, T_F as i64);
                    let fb = self.b.ins().icmp_imm(IntCC::Equal, tb, T_F as i64);
                    let both = self.b.ins().band(fa, fb);
                    let float = self.b.create_block();
                    self.b.ins().brif(both, float, &[], slow, &[]);
                    self.b.switch_to_block(float);
                    let (xa, xb) = (self.as_f64(pa), self.as_f64(pb));
                    let zero = self.b.ins().f64const(0.0);
                    let by_zero = self.b.ins().fcmp(FloatCC::Equal, xb, zero);
                    let nonzero = self.b.create_block();
                    self.b.ins().brif(by_zero, slow, &[], nonzero, &[]);
                    self.b.switch_to_block(nonzero);
                    let r = self.b.ins().fdiv(xa, xb);
                    let nan = self.b.ins().fcmp(FloatCC::Unordered, r, r);
                    let fine = self.b.create_block();
                    self.b.ins().brif(nan, slow, &[], fine, &[]);
                    self.b.switch_to_block(fine);
                    let bits = self.b.ins().bitcast(types::I64, MemFlags::new(), r);
                    let tf = self.b.ins().iconst(types::I64, T_F as i64);
                    self.b.ins().jump(merge, &[tf.into(), bits.into()]);
                } else if let Some(k) = [
                    BinOpKind::BitAnd,
                    BinOpKind::BitOr,
                    BinOpKind::BitXor,
                    BinOpKind::RShift,
                    BinOpKind::Mod,
                    BinOpKind::FloorDiv,
                ]
                .into_iter()
                .find(|k| *k as u8 == kind)
                {
                    // Two ints' bit operations in line, a right shift by
                    // less than the word, and `%` and `//` of a number
                    // that isn't negative by a positive one (where the
                    // machine's division is Python's): a predicate's
                    // `v & 1` or `v % 2` called the helper at every item.
                    let ia = self.b.ins().icmp_imm(IntCC::Equal, ta, T_I as i64);
                    let ib = self.b.ins().icmp_imm(IntCC::Equal, tb, T_I as i64);
                    let both = self.b.ins().band(ia, ib);
                    let fast = self.b.create_block();
                    self.b.ins().brif(both, fast, &[], slow, &[]);
                    self.b.switch_to_block(fast);
                    let r = match k {
                        BinOpKind::BitAnd => self.b.ins().band(pa, pb),
                        BinOpKind::BitOr => self.b.ins().bor(pa, pb),
                        BinOpKind::BitXor => self.b.ins().bxor(pa, pb),
                        BinOpKind::RShift => {
                            let small = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, pb, 64);
                            let shift = self.b.create_block();
                            self.b.ins().brif(small, shift, &[], slow, &[]);
                            self.b.switch_to_block(shift);
                            self.b.ins().sshr(pa, pb)
                        }
                        _ => {
                            let neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, pa, 0);
                            let by = self.b.ins().icmp_imm(IntCC::SignedLessThanOrEqual, pb, 0);
                            let off = self.b.ins().bor(neg, by);
                            let plain = self.b.create_block();
                            self.b.ins().brif(off, slow, &[], plain, &[]);
                            self.b.switch_to_block(plain);
                            if k == BinOpKind::Mod {
                                self.b.ins().urem(pa, pb)
                            } else {
                                self.b.ins().udiv(pa, pb)
                            }
                        }
                    };
                    let ti = self.b.ins().iconst(types::I64, T_I as i64);
                    self.b.ins().jump(merge, &[ti.into(), r.into()]);
                } else {
                    self.b.ins().jump(slow, &[]);
                }
                self.b.switch_to_block(slow);
                let kv = self.u32c(u32::from(kind));
                let st = self.call(
                    h_binary as *const () as usize,
                    &[self.ctx, ta, pa, tb, pb, kv],
                );
                self.check(st);
                let flags = MemFlags::trusted();
                let t = self.b.ins().load(types::I64, flags, self.ctx, 0);
                let p = self.b.ins().load(types::I64, flags, self.ctx, 8);
                self.b.ins().jump(merge, &[t.into(), p.into()]);
                self.b.switch_to_block(merge);
                let (t, p) = (self.b.block_params(merge)[0], self.b.block_params(merge)[1]);
                self.set(fl, dst, t, p);
            }
            Op::Swap { a, b } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                self.set(fl, a, tb, pb);
                self.set(fl, b, ta, pa);
            }
            Op::BranchIf { src, when, target } => {
                let bit = self.truth(fl, src);
                let to = *fl.blocks.get(usize::from(target))?;
                let next = self.b.create_block();
                if when {
                    self.b.ins().brif(bit, to, &[], next, &[]);
                } else {
                    self.b.ins().brif(bit, next, &[], to, &[]);
                }
                self.b.switch_to_block(next);
            }
            Op::BranchNone { src, when, target } => {
                let (t, _) = self.get(fl, src);
                let is_none = self.b.ins().icmp_imm(IntCC::Equal, t, T_N as i64);
                let to = *fl.blocks.get(usize::from(target))?;
                let next = self.b.create_block();
                if when {
                    self.b.ins().brif(is_none, to, &[], next, &[]);
                } else {
                    self.b.ins().brif(is_none, next, &[], to, &[]);
                }
                self.b.switch_to_block(next);
            }
            Op::Jump { target } => {
                let to = *fl.blocks.get(usize::from(target))?;
                self.b.ins().jump(to, &[]);
                return Some(false);
            }
            Op::Call { at, argc, pc } => self.call_op(fl, i, at, argc, pc)?,
            Op::Return { src } => {
                let (t, p) = self.get(fl, src);
                if let Some((rt, rp, cont)) = fl.ret {
                    // An in-line callee's return: the caller's result
                    // register, and on past its call.
                    self.b.def_var(rt, t);
                    self.b.def_var(rp, p);
                    self.b.ins().jump(cont, &[]);
                } else {
                    let flags = MemFlags::trusted();
                    self.b.ins().store(flags, t, self.ctx, 0);
                    self.b.ins().store(flags, p, self.ctx, 8);
                    let zero = self.b.ins().iconst(types::I32, 0);
                    self.b.ins().return_(&[zero]);
                }
                return Some(false);
            }
            Op::New { dst, dict } => {
                let d = self.u32c(u32::from(dict));
                let st = self.call(h_new as *const () as usize, &[self.ctx, d]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Contains {
                dst,
                item,
                cont,
                invert,
            } => {
                let (ta, pa) = self.get(fl, item);
                let (tb, pb) = self.get(fl, cont);
                let inv = self.u32c(u32::from(invert));
                let st = self.call(
                    h_contains as *const () as usize,
                    &[self.ctx, ta, pa, tb, pb, inv],
                );
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Subscr { dst, a, b } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let st = self.call(h_subscr as *const () as usize, &[self.ctx, ta, pa, tb, pb]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Text { dst, src } => {
                let (ts, ps) = self.get(fl, src);
                let st = self.call(h_text as *const () as usize, &[self.ctx, ts, ps]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Convert { dst, src, kind } => {
                let (ts, ps) = self.get(fl, src);
                let kv = self.u32c(u32::from(kind));
                let st = self.call(h_convert as *const () as usize, &[self.ctx, ts, ps, kv]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Unpack { src, n } => {
                let (ts, ps) = self.get(fl, src);
                let nv = self.u32c(u32::from(n));
                let st = self.call(h_unpack as *const () as usize, &[ts, ps, nv]);
                self.check(st);
            }
            Op::Item { dst, src, idx } => {
                let (ts, ps) = self.get(fl, src);
                let iv = self.u32c(u32::from(idx));
                let st = self.call(h_item as *const () as usize, &[self.ctx, ts, ps, iv]);
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Seq { at, n, list } => {
                let slot = self.b.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    16 * u32::from(n),
                    3,
                ));
                for j in 0..n {
                    let (t, p) = self.get(fl, at + j);
                    self.b.ins().stack_store(t, slot, 16 * i32::from(j));
                    self.b.ins().stack_store(p, slot, 16 * i32::from(j) + 8);
                }
                let w = self.b.ins().stack_addr(self.ptr, slot, 0);
                let nv = self.u32c(u32::from(n));
                let lv = self.u32c(u32::from(list));
                let st = self.call(h_seq as *const () as usize, &[self.ctx, w, nv, lv]);
                self.check(st);
                self.set_out(fl, at, 0);
            }
            Op::Map { at, n } => {
                let k = 2 * n;
                let slot = self.b.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    16 * u32::from(k),
                    3,
                ));
                for j in 0..k {
                    let (t, p) = self.get(fl, at + j);
                    self.b.ins().stack_store(t, slot, 16 * i32::from(j));
                    self.b.ins().stack_store(p, slot, 16 * i32::from(j) + 8);
                }
                let w = self.b.ins().stack_addr(self.ptr, slot, 0);
                let nv = self.u32c(u32::from(n));
                let st = self.call(h_map as *const () as usize, &[self.ctx, w, nv]);
                self.check(st);
                self.set_out(fl, at, 0);
            }
            Op::Join { at, n } => {
                let slot = self.b.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    16 * u32::from(n),
                    3,
                ));
                for k in 0..n {
                    let (t, p) = self.get(fl, at + k);
                    self.b.ins().stack_store(t, slot, 16 * i32::from(k));
                    self.b.ins().stack_store(p, slot, 16 * i32::from(k) + 8);
                }
                let w = self.b.ins().stack_addr(self.ptr, slot, 0);
                let nv = self.u32c(u32::from(n));
                let st = self.call(h_join as *const () as usize, &[self.ctx, w, nv]);
                self.check(st);
                self.set_out(fl, at, 0);
            }
            Op::Tuple { dst, a, b, c, n } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let (tc, pc) = self.get(fl, c);
                let nv = self.u32c(u32::from(n));
                let st = self.call(
                    h_tuple as *const () as usize,
                    &[self.ctx, ta, pa, tb, pb, tc, pc, nv],
                );
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::HashItems { at, a, b, c, n } => {
                let (tf, pf) = self.get(fl, at);
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let (tc, pc) = self.get(fl, c);
                let nv = self.u32c(u32::from(n));
                let st = self.call(
                    h_hash_items as *const () as usize,
                    &[self.ctx, tf, pf, ta, pa, tb, pb, tc, pc, nv],
                );
                self.check(st);
                self.set_out(fl, at, 0);
            }
            Op::Slice { dst, a, b, c, n } => {
                let (ta, pa) = self.get(fl, a);
                let (tb, pb) = self.get(fl, b);
                let (tc, pc) = self.get(fl, c);
                let nv = self.u32c(u32::from(n));
                let st = self.call(
                    h_slice as *const () as usize,
                    &[self.ctx, ta, pa, tb, pb, tc, pc, nv],
                );
                self.check(st);
                self.set_out(fl, dst, 0);
            }
            Op::Decline => {
                self.b.ins().jump(self.decline, &[]);
                return Some(false);
            }
            Op::StopIter { src } => {
                // (An in-line callee's raise declines: only the step's own
                // frame may end it.)
                if fl.ret.is_some() {
                    self.b.ins().jump(self.decline, &[]);
                    return Some(false);
                }
                let (t, p) = self.get(fl, src);
                let st = self.call(h_stop_iter as *const () as usize, &[self.ctx, t, p]);
                self.check(st);
                let two = self.b.ins().iconst(types::I32, i64::from(STOPPED));
                self.b.ins().return_(&[two]);
                return Some(false);
            }
            Op::StoreItem {
                cont,
                key,
                val,
                last,
            } => {
                if !effect || !last {
                    self.b.ins().jump(self.decline, &[]);
                    return Some(false);
                }
                let (tc, pc) = self.get(fl, cont);
                let (tk, pk) = self.get(fl, key);
                let (tv, pv) = self.get(fl, val);
                let st = self.call(
                    h_store_item as *const () as usize,
                    &[self.ctx, tc, pc, tk, pk, tv, pv],
                );
                self.check(st);
            }
            Op::StoreAttr {
                recv,
                val,
                pc,
                name,
            } => {
                if !effect {
                    self.b.ins().jump(self.decline, &[]);
                    return Some(false);
                }
                let (tr, pr) = self.get(fl, recv);
                let (tv, pv) = self.get(fl, val);
                let last = Self::infallible_after(fl.plan, i);
                // The plan's only store, with nothing after it that can
                // decline: a scalar over a scalar field lands in line.
                let done = self.b.create_block();
                if last && !fl.may_store[i] {
                    if let (Some(l), Some(slot)) = (
                        crate::tier2::published_obj_layout(),
                        crate::code_field_slot(fl.code, usize::from(pc)),
                    ) {
                        let slow = self.b.create_block();
                        self.inline_store(l, (tr, pr), (tv, pv), slot as i64, done, slow);
                        self.b.switch_to_block(slow);
                    }
                }
                let pn = self.u32c(u32::from(pc) | u32::from(name) << 16);
                let st = match Self::returned_after(fl.plan, i) {
                    Some(r) if last => {
                        let (t, p) = self.get(fl, r);
                        self.call(
                            h_store_ahead_of as *const () as usize,
                            &[self.ctx, tr, pr, tv, pv, pn, t, p],
                        )
                    }
                    _ => {
                        let last = self.u32c(u32::from(last));
                        self.call(
                            h_store as *const () as usize,
                            &[self.ctx, tr, pr, tv, pv, pn, last],
                        )
                    }
                };
                self.check(st);
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(done);
            }
        }
        Some(true)
    }

    /// Whether nothing after op `i` can decline the evaluation: every
    /// later op is a move, a constant, a return or a forward jump.
    fn infallible_after(plan: &LeafPlan, i: usize) -> bool {
        plan.ops
            .iter()
            .enumerate()
            .skip(i + 1)
            .all(|(k, op)| match *op {
                Op::Move { .. } | Op::Const { .. } | Op::Return { .. } => true,
                Op::Jump { target } => usize::from(target) > k,
                _ => false,
            })
    }

    /// The register whose value, as it is at op `i`, the evaluation
    /// returns, where nothing after `i` can decline it (see
    /// [`Self::infallible_after`]): the one path on from there followed to
    /// its return, then its moves traced back. `None` for a constant.
    fn returned_after(plan: &LeafPlan, i: usize) -> Option<u8> {
        let mut path = Vec::new();
        let mut at = i + 1;
        let mut reg = loop {
            match *plan.ops.get(at)? {
                Op::Return { src } => break src,
                Op::Jump { target } if usize::from(target) > at => at = usize::from(target),
                op => {
                    path.push(op);
                    at += 1;
                }
            }
        };
        for op in path.into_iter().rev() {
            match op {
                Op::Move { dst, src } if dst == reg => reg = src,
                Op::Const { dst, .. } if dst == reg => return None,
                _ => {}
            }
        }
        Some(reg)
    }

    /// A `CALL` (op `i`): the callee its site last resolved in line behind
    /// a guard, falling back to the helper.
    fn call_op(&mut self, fl: &FrameLower<'_>, i: usize, at: u8, argc: u8, pc: u16) -> Option<()> {
        let cont = self.b.create_block();
        // A method call's callee takes its receiver; a plain function
        // call's self slot is the empty one.
        let target = match self.inline_target(fl, i, at, argc) {
            Some(t) => Some((t, None)),
            None => self
                .inline_global_target(fl, i, at, argc)
                .map(|(t, tag, word)| (t, Some((tag, word)))),
        };
        if let Some(((f, ccode, cext, cplan), held)) = target {
            let method = held.is_none();
            let (tf, pf) = self.get(fl, at);
            let (ts, _) = self.get(fl, at + 1);
            let code_check = self.b.create_block();
            let inline = self.b.create_block();
            let generic = self.b.create_block();
            match held {
                // The guard: the register holds this function, called
                // with an instance receiver, and (below) the function
                // still runs this code.
                None => {
                    let is_fn = self.b.ins().icmp_imm(IntCC::Equal, tf, T_FN as i64);
                    let same = self
                        .b
                        .ins()
                        .icmp_imm(IntCC::Equal, pf, Rc::as_ptr(&f) as i64);
                    let has_self = self.b.ins().icmp_imm(IntCC::Equal, ts, T_R as i64);
                    let ok = self.b.ins().band(is_fn, same);
                    let ok = self.b.ins().band(ok, has_self);
                    self.b.ins().brif(ok, code_check, &[], generic, &[]);
                }
                // A global's: the register borrows an object that is this
                // function (its tag, and its payload the function's
                // pointer), and the self slot is the empty one.
                Some((tag, word)) => {
                    let is_obj = self.b.ins().icmp_imm(IntCC::Equal, tf, T_R as i64);
                    let no_self = self.b.ins().icmp_imm(IntCC::Equal, ts, T_NULL as i64);
                    let ok = self.b.ins().band(is_obj, no_self);
                    let probe = self.b.create_block();
                    self.b.ins().brif(ok, probe, &[], generic, &[]);
                    self.b.switch_to_block(probe);
                    let flags = MemFlags::trusted();
                    let now_tag = self.b.ins().uload8(types::I64, flags, pf, 0);
                    let now_word = self.b.ins().load(types::I64, flags, pf, 8);
                    let same_tag = self.b.ins().icmp_imm(IntCC::Equal, now_tag, i64::from(tag));
                    let same_word = self.b.ins().icmp_imm(IntCC::Equal, now_word, word as i64);
                    let ok = self.b.ins().band(same_tag, same_word);
                    self.b.ins().brif(ok, code_check, &[], generic, &[]);
                }
            }
            self.b.switch_to_block(code_check);
            let cell = f.code.as_ptr();
            // SAFETY: the cell holds an `Rc` (one pointer word); the guard
            // above proved the function alive wherever this load runs.
            let bits = unsafe { *cell.cast::<u64>() };
            let addr = self.b.ins().iconst(self.ptr, cell as i64);
            let now = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
            let same_code = self.b.ins().icmp_imm(IntCC::Equal, now, bits as i64);
            self.b.ins().brif(same_code, inline, &[], generic, &[]);
            self.b.switch_to_block(inline);
            let frame = Box::new(Frame {
                code: Rc::as_ptr(&ccode),
                ext: cext,
                f: Rc::as_ptr(&f),
            });
            let fr = self
                .b
                .ins()
                .iconst(self.ptr, std::ptr::from_ref(&*frame) as i64);
            let depth = fl.depth + 1;
            self.depth = self.depth.max(depth);
            let ret = Some((fl.tags[usize::from(at)], fl.pays[usize::from(at)], cont));
            let cfl = self.frame(cplan, &ccode, cext, fr, depth, ret, Rc::as_ptr(&f));
            // The receiver (a method's) and the arguments become the
            // callee's first registers.
            let (first, count) = if method {
                (1, usize::from(argc) + 1)
            } else {
                (2, usize::from(argc))
            };
            for k in 0..count {
                let (t, p) = self.get(fl, at + first + k as u8);
                self.set(&cfl, k as u8, t, p);
            }
            self.b.ins().jump(cfl.blocks[0], &[]);
            self.frames.push(frame);
            let held = (!std::ptr::eq(Rc::as_ptr(&ccode), self.own)).then(|| ccode.clone());
            self.keep.push((Rc::downgrade(&f), held));
            self.body(&cfl)?;
            self.b.switch_to_block(generic);
        }
        let n = usize::from(argc) + 2;
        let slot = self.b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (16 * n) as u32,
            3,
        ));
        for k in 0..n {
            let (t, p) = self.get(fl, at + k as u8);
            self.b.ins().stack_store(t, slot, (16 * k) as i32);
            self.b.ins().stack_store(p, slot, (16 * k + 8) as i32);
        }
        let w = self.b.ins().stack_addr(self.ptr, slot, 0);
        let ad = self.u32c(u32::from(argc) | u32::from(fl.depth) << 8);
        let pc = self.u32c(u32::from(pc));
        let addr = if self.effect && fl.depth == 0 {
            h_call::<true> as *const () as usize
        } else {
            h_call::<false> as *const () as usize
        };
        let site = Box::<CallCache>::default();
        let site_v = self
            .b
            .ins()
            .iconst(self.ptr, std::ptr::from_ref(&*site) as i64);
        self.calls.push(site);
        let st = self.call(addr, &[self.ctx, fl.fr, w, ad, pc, site_v]);
        self.check(st);
        self.set_out(fl, at, 0);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
        Some(())
    }
}
