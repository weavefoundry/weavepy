//! Python callees lowered into their callers' native code.
//!
//! A direct call between compiled functions costs about 210 instructions,
//! spread over its binding, its record, moves and reference counts. At a
//! `CALL` whose site has settled on a small callee, the compiler lowers the
//! callee's body into the caller instead, guarded by the callee's code
//! ([`InlineSite::key`]): no activation, no `State`, no call helper.
//!
//! The callee's frame lives on the caller's operand stack, as CPython's
//! does: its locals start at its first argument, and its operand stack
//! follows them. Slots are numbered from the caller's stack base throughout,
//! so a helper that reads operands through `st.stack` and an absolute depth
//! works unchanged in an inlined body. An argument that is a caller's local
//! or a constant stays where it lies when the callee never rebinds it (no
//! reference taken or released), and a scalar stays unboxed.
//!
//! Only frameless work runs in an inlined body: in-line fast paths and
//! helpers that run no Python code and don't read the running frame. Anything
//! else leaves through [`h_inline_exit`], which builds the real activations
//! (each inlined level's, as a direct call binds them) and hands the callee
//! to the core loop at the instruction it stopped at, exactly as if it had
//! run there from its start. So nothing can see a frame that isn't there:
//! a raise, a Python dunder, a finalizer, a trace function coming on (the
//! entry checks the loop generation) all happen with the frames in place. A
//! site whose exits come too often turns itself off and takes the ordinary
//! call from then on.
//!
//! Between two operations that could change anything, a field read needs no
//! copy: the value stays where it lies, read through a temporary "local" until
//! something takes it (see [`Lower::inline_field`]), and a second read of the
//! same receiver checks only the field's own position. Nothing runs in between
//! that could move it, and the only way out materializes it.
//!
//! A `BINARY_OP` whose site ran a Python operator method lowers the method the
//! same way, guarded by the left operand's class version and the right
//! operand's class or tag. Its frame has no callable below it, and its
//! `NotImplemented` leaves for the core loop with the operator's protocol.
//!
//! A method call whose arguments are plain loads fuses with its method load
//! ([`Lower::inline_method`]): the receiver's class version guards the body,
//! the receiver stays where it lies, and neither the method nor the receiver
//! takes a reference.
//!
//! A `CALL` of a compiled Python function in an inlined body runs as a direct
//! call ([`h_inline_call`]), which is lazy already: its callee registers only
//! if something needs the core loop's view, and registering builds the
//! inlined bodies' activations first ([`spill`]). Otherwise the frames never
//! exist, and the body goes on when the callee returns.

use super::{
    assigned_locals, attr_hit, attr_miss, block_starts, call_kernel_in_place, call_leaf_in_place,
    ctor_store_init, direct_call, droppable, field_hit, h_for_iter, h_stack_store_attr, kernel_for,
    left, left_marked, maybe_unbound_locals, never_ran_blocks, plain_release, settle, stats,
    truth_at, tuple_stamp_hit, type_of_call, AttrSite, BinOpKind, Block, BuiltinSite, Cell,
    CodeConstObjects, CodeObject, DirectSite, FieldSlot, GlobalCache, IntCC, Interpreter, Item,
    Lower, Object, OpCode, PyIterator, Rc, SlotWord, State, TruthSite, Value, CALL_DECLINED,
    DICT_STAMP, EXIT_LAST_SHIFT, EXIT_PC_SHIFT, FLAGS, INTERP, LEFT_MARKED, MARKED, NO_LAST,
    RAISED, RELOAD, S_LAST, S_SNAP, S_SW,
};
use super::{fill_method_cache, MethodCache, MC_VER};
use weavepy_codegen::types;

mod genexp;
pub(super) use genexp::decided_at;
pub(crate) use genexp::{gathered, loads_late};

/// How many callees deep a site's inlining goes.
const MAX_LEVELS: usize = 3;
/// More levels than bodies lowered in line ever stand in each other (a
/// generator expression's and its caller's among them).
const DEEPEST: i64 = 2 * (MAX_LEVELS as i64 + 1);
/// The longest callee inlined at a site in a loop, in instructions, those
/// that never ran not counted (each block of them only leaves), and with them.
const MAX_BODY: usize = 32;
const MAX_CODE: usize = 512;
/// The longest at a site in no loop, and how many instructions of callees such
/// sites take of [`max_total`] together. A call saved is worth about 200
/// instructions each time, and code in line thousands per instruction of the
/// callee to compile, which most sites take long to earn: at 64 and 160 for
/// every site, mypy on itself took 5 percent longer, 20 packages' workloads 5
/// percent at 300 rounds and still 3 at 1,500.
const MAX_BODY_ONCE: usize = 16;
const MAX_ONCE: usize = 60;
/// The longest in code that compiles once more for its sites (see
/// [`super::Slot::widen`]), in a loop or not: numeric methods that a program
/// calls millions of times.
const MAX_BODY_WIDE: usize = 64;
/// How many instructions of callees one caller's lowering takes at first
/// (see [`plan`]; `WEAVEPY_FRAME_JIT_INLINE_BUDGET` overrides it, a tuning
/// aid).
pub(super) fn max_total() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("WEAVEPY_FRAME_JIT_INLINE_BUDGET")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(160)
    })
}
/// How many callees one site guards for, one after another, and how many of
/// the shortest (a table of small lambdas, a tree's node classes).
const MAX_POLY: usize = 3;
const MAX_POLY_TINY: usize = 6;
const TINY_BODY: usize = 8;
/// How many exits a site takes before its ratio to the entries counts.
const MIN_EXITS: u32 = 64;
/// The exits that a site starts with whose body leaves where code that has
/// run can't run in line (see [`Take::Tests`]): it has less time to show that
/// it seldom does.
const TESTS_EXITS: u32 = MIN_EXITS - 16;
/// A site turns off once more than one entry in this many exits.
const EXIT_RATIO: u64 = 8;

/// Where the packed exit constant (see [`Lower::inline_exit`]) keeps the
/// status; below it, as `Lower::exit`'s constant has them, the depth, pc
/// and last instruction.
const EXIT_STATUS_SHIFT: i64 = 56;

/// Whether callees are inlined (`WEAVEPY_FRAME_JIT_INLINE=0` turns it off,
/// a debugging aid).
pub(super) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_FRAME_JIT_INLINE").is_none_or(|v| v != "0"))
}

/// A running inlined body's call site: what its guard compares, and what an
/// exit needs to build its activation.
#[repr(C)]
pub(crate) struct InlineSite {
    /// The callee's code handle, `0` once the site turned itself off.
    key: Cell<u64>,
    /// The body's entries (the outermost site's only).
    entries: Cell<u64>,
    exits: Cell<u32>,
    /// The site this one's caller was inlined at, or null.
    parent: *const InlineSite,
    /// The outermost code's last instruction at the call ([`NO_LAST`] in a
    /// site with a parent): helpers in the body may overwrite the state's.
    root_last: Cell<u32>,
    /// The callee's code (which the guard's handle bits and the compiled
    /// body's addresses depend on).
    code: Rc<CodeObject>,
    call_pc: usize,
    /// The callable's slot, the first local's, the operand stack's bottom,
    /// and the locals' count.
    start: usize,
    first: usize,
    base: usize,
    nlocals: usize,
    /// The arguments the body borrows: each local's slot and where its
    /// value lies, for the activation to take a reference.
    borrowed: Vec<(usize, Place)>,
    /// A function no stack slot holds (an operator's or a fused method
    /// call's), and for an operator, its `BINARY_OP`'s argument. No count
    /// taken, so the code keeps no class alive: while the receiver's class
    /// stands at the version its guard read, the class holds the function,
    /// and a body changes no class (see [`h_inline_store_attr`]) but through
    /// a Python call, around which [`h_inline_call`] holds it.
    method: Option<(std::mem::ManuallyDrop<Object>, Option<u32>)>,
    /// A Python descriptor's `__get__` or `__set__`: the descriptor, and
    /// for a `__get__` the receiver's class. No counts taken, as with
    /// `method`: the class at the site's version holds the descriptor, and
    /// the receiver its class. The body gets references of its own.
    descr: Option<[std::mem::ManuallyDrop<Object>; 2]>,
    /// Whether the operator's method is the reflected one, its operands
    /// swapped.
    reflected: bool,
    /// A `STORE_ATTR`'s setter or a `STORE_SUBSCR`'s `__setitem__`: an
    /// activation built for it drops its result (see
    /// `crate::MethodOp::Store`).
    store: bool,
    /// A `COMPARE_OP`'s method, the instruction's argument: an activation
    /// built for it finds copies of its two operands under the call on its
    /// caller's stack, and its result is settled as the comparison's (see
    /// `crate::MethodOp::Compare`).
    cmp: Option<u32>,
    /// A `CONTAINS_OP`'s `__contains__` (`true` for `not in`): an
    /// activation built for it gives its result's truth (see
    /// `crate::MethodOp::Contains`).
    contains: Option<bool>,
    /// A generator expression's body (see [`genexp`]): what its exits need
    /// to build the generator.
    genexp: Option<Box<genexp::Site>>,
    /// A class's `__init__`, run on the instance made for it: the call's
    /// result is the instance (see [`h_inline_new`]).
    ctor: Option<CtorSite>,
}

/// What an [`InlineSite`] that makes an instance remembers of the class it
/// last made one of.
pub(crate) struct CtorSite {
    /// The class version its plan was checked at, with the loop generation
    /// (`0` where that has to be asked each time).
    ver: Cell<u64>,
    gen: Cell<u64>,
    /// How its instances are laid out (see `park::ClassPark::blank`).
    shape: Cell<usize>,
    argc: usize,
    /// The defaults the call leaves parameters to, burned into the body.
    defaults: Option<BurnedDefaults>,
}

/// The defaults a body inlined for one function has burned in: where they
/// lie, and the values of those that are numbers. The code holds no count of
/// the function (its class does, while the guards hold), so a guard that
/// takes a new class for the function's address asks these too: once the
/// function is gone, another of the same code may live at its address, with
/// other defaults (`lambda self, i=i: i` of a class made in a loop).
pub(crate) struct BurnedDefaults {
    at: *const Object,
    scalars: Box<[Option<(u8, u64)>]>,
}

impl BurnedDefaults {
    /// Of the call's `missing` trailing parameters, all of which `f` has
    /// defaults for.
    fn of(f: &crate::object::PyFunction, missing: usize) -> Self {
        let taken = &f.defaults[f.defaults.len() - missing..];
        BurnedDefaults {
            at: taken.as_ptr(),
            scalars: taken.iter().map(Self::scalar).collect(),
        }
    }

    /// What the body compiled `v` as, where that is its value.
    fn scalar(v: &Object) -> Option<(u8, u64)> {
        match *v {
            Object::Int(x) => Some((0, x as u64)),
            Object::Float(x) => Some((1, x.to_bits())),
            Object::Bool(x) => Some((2, u64::from(x))),
            _ => None,
        }
    }

    /// Whether `f`'s defaults are the ones burned in.
    fn stand(&self, f: &crate::object::PyFunction) -> bool {
        let n = self.scalars.len();
        f.defaults.len() >= n && {
            let taken = &f.defaults[f.defaults.len() - n..];
            std::ptr::eq(taken.as_ptr(), self.at)
                && taken
                    .iter()
                    .zip(&self.scalars)
                    .all(|(v, s)| Self::scalar(v) == *s)
        }
    }
}

/// What a fused method call's slow path remembers for its guards: for each
/// callee, its function, the defaults its body has burned in, and the caches
/// its guards read (see [`h_inline_method_note`]).
pub(crate) struct MethodNotes {
    entries: Vec<(
        *const crate::object::PyFunction,
        Option<BurnedDefaults>,
        Vec<*mut MethodCache>,
    )>,
    ext: *const CodeConstObjects,
    name: u32,
}

const MC_KEYS: i32 = std::mem::offset_of!(MethodCache, keys) as i32;
const MC_BEFORE: i32 = std::mem::offset_of!(MethodCache, before) as i32;
const IS_KEY: i32 = std::mem::offset_of!(InlineSite, key) as i32;
const IS_ENTRIES: i32 = std::mem::offset_of!(InlineSite, entries) as i32;
const IS_ROOT_LAST: i32 = std::mem::offset_of!(InlineSite, root_last) as i32;
const S_DEPTH: i32 = std::mem::offset_of!(State, depth_cell) as i32;
const SW_CALLS_OK: i32 = std::mem::offset_of!(crate::CoreSwitch, calls_ok) as i32;

/// A `CALL` in an inlined body that runs as a direct call.
pub(crate) struct InlineCall {
    /// The body's call site.
    site: *const InlineSite,
    /// The callable's slot, the `CALL`'s pc, and the inlined levels around
    /// it (each a frame the callee's recursion depth counts).
    start: usize,
    pc: usize,
    levels: usize,
    /// The call as a record keeps it.
    at: super::records::CallAt,
    /// How deep the frame's own stack is below the outermost body.
    root_start: usize,
}

impl InlineCall {
    /// The `CALL` at `pc` of `argc` arguments, its callable at slot `start`,
    /// in the body at `site`, `levels` deep.
    ///
    /// # Safety
    ///
    /// `site` and its parents are live.
    unsafe fn new(
        site: *const InlineSite,
        start: usize,
        pc: usize,
        argc: usize,
        levels: usize,
    ) -> InlineCall {
        InlineCall {
            site,
            start,
            pc,
            levels,
            at: super::records::CallAt::new(pc, start, argc, None),
            // SAFETY: the caller's contract.
            root_start: unsafe { root_site(site) }.start,
        }
    }
}

/// Where a function's fields sit from an `Object::Function`'s payload word
/// (measured on a live function: `Rc`'s allocation layout isn't fixed).
#[derive(Clone, Copy)]
pub(super) struct FnLayout {
    code: i32,
    closure: i32,
    globals: i32,
    /// The flag that `__defaults__` or `__kwdefaults__` was rebound.
    rebound: i32,
}

impl FnLayout {
    fn of(f: &Rc<crate::object::PyFunction>) -> Self {
        let obj = Object::Function(f.clone());
        // SAFETY: an `Object` is 16 bytes, its second word the payload.
        let word = unsafe { std::ptr::from_ref(&obj).cast::<[u64; 2]>().read() }[1] as usize;
        let at = |p: usize| (p - word) as i32;
        FnLayout {
            code: at(f.code.as_ptr() as usize),
            closure: at(std::ptr::from_ref(f.closure.object()) as usize),
            globals: at(std::ptr::from_ref(&f.globals) as usize),
            rebound: at(std::ptr::from_ref(&f.defaults_override) as usize),
        }
    }
}

/// A callee a `CALL` site lowers in line (see [`plan`]).
pub(super) struct Plan {
    code: Rc<CodeObject>,
    depths: Vec<i64>,
    starts: Vec<bool>,
    never_ran: Vec<bool>,
    has_self: bool,
    missing: usize,
    /// Its keyword-only parameters, which a positional call binds to their
    /// defaults.
    kwonly: usize,
    /// Where a `CALL_KW`'s arguments bind when its keywords aren't the next
    /// parameters in order (see [`keyword_map`]).
    kw_map: Option<Box<KwMap>>,
    nlocals: usize,
    /// The locals its body rebinds.
    stored: Vec<bool>,
    /// The callees of its own `CALL`s lowered in line, by pc.
    inner: Vec<(usize, Vec<Plan>)>,
    /// The stack slots it takes from its first local up.
    need: usize,
    layout: FnLayout,
    /// The function, and how a `BINARY_OP` site calls it, for an operator
    /// method.
    func: Option<Rc<crate::object::PyFunction>>,
    dunder: Option<Dunder>,
    /// A `LOAD_ATTR` site's `property` getter: the class version it was
    /// resolved under, and where the property holds it.
    getter: Option<(u64, i64)>,
    /// The Python descriptor whose `__get__` or `__set__` it is.
    descr: Option<Box<crate::DescrSeen>>,
    /// A `STORE_ATTR` site's `property` setter (its guards the getter's,
    /// over the property's setter cell): the body takes the receiver and
    /// the value, and its result is dropped.
    store: bool,
    /// How many receiver classes the site recorded for it.
    classes: usize,
    /// Whether the method load feeding the call resolved it for a receiver
    /// it passes as `self` (a plain function on the class), so the call
    /// can fuse with the load: a class method's call fills its self slot
    /// with the class, which the fused call's guards don't take.
    bound_to_receiver: bool,
    /// A class's `__init__`, at a call of the class (see [`ctor_plans`]).
    ctor: bool,
    /// A generator expression's body, run where its generator would have
    /// been made and drained (see [`genexp`]).
    genexp: Option<Box<genexp::Shape>>,
    /// For a function of which only the opening tests run in line: what
    /// becomes of each block, by its first instruction (see
    /// [`opening_tests`]).
    parts: Option<Vec<Part>>,
    /// The body leaves at blocks that have run (see [`Take::Tests`]).
    tests: bool,
}

/// What the callees still to be lowered in line may take.
struct Room {
    /// How many instructions in all.
    left: usize,
    /// How many each ([`MAX_BODY`], [`MAX_BODY_ONCE`], [`MAX_BODY_WIDE`]).
    each: usize,
    /// Whether some callee was too long for either.
    short: bool,
}

/// How much of a callee is to run in line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Take {
    /// All that has run.
    Whole,
    /// Its opening tests, its own compiled code taking over past them (see
    /// [`opening_tests`]).
    Opening,
    /// Its opening tests, the rest left for the core loop like a block that
    /// never ran: a property that computes its value once and then returns
    /// it, whose getter no instruction calls that its compiled code could
    /// take over from.
    Tests,
}

/// What becomes of a block of a function whose opening tests alone run in
/// line (see [`opening_tests`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// It runs in line.
    Here,
    /// The function's own compiled code takes the call over there (see
    /// [`h_inline_rest`]).
    Rest,
    /// Only the function's own code gets there.
    Gone,
}

/// The instruction an operator method's site is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DunderOp {
    /// `BINARY_OP`: `f(a, b)`, whose `NotImplemented` is the operator's.
    Binary,
    /// `BINARY_OP` of a plain number and an instance: the reflected
    /// method, `f(b, a)`, likewise.
    Reflected,
    /// `BINARY_SUBSCR`: `f(container, key)`, its result as it is.
    Subscr,
    /// `COMPARE_OP`: `f(a, b)`, whose answer is a `bool` or the
    /// comparison's to settle.
    Compare,
    /// `CONTAINS_OP`: `f(container, item)`, whose answer is a `bool` or
    /// the test's to settle.
    Contains,
    /// `STORE_SUBSCR`: `f(container, key, value)`, its result dropped.
    SetItem,
    /// `UNARY_OP`: `f(operand)`, its result as it is.
    Unary,
}

/// A `BINARY_OP` or `COMPARE_OP` site's guard on the operands (see
/// `dunder_note`), or another operator's on the operand whose class
/// decides the method (see `getitem_note`).
#[derive(Clone, Copy)]
struct Dunder {
    ver: u64,
    right: Option<u8>,
    arg: u32,
    op: DunderOp,
}

impl Dunder {
    /// Whether the guard is the method's class's alone (a subscript's
    /// container, any key).
    fn any_right(self) -> bool {
        self.right == Some(crate::DUNDER_ANY_KEY)
    }
}

/// The `property` getter of the `LOAD_ATTR` at `pc`, to lower in line.
fn getter_plan(
    ext: &CodeConstObjects,
    pc: usize,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<Plan, &'static str> {
    let Some((f, ver, cell)) = crate::property_site_getter(ext, pc) else {
        return Err("no getter known");
    };
    let callee = f.code();
    let mut p = admit(&f, &callee, false, 1, None, false, path, room).or_else(|why| {
        // (In line in another body, one that left too often would turn
        // that one off.)
        if path.len() > 1 {
            return Err(why);
        }
        let take = Take::Tests;
        admit_part(&f, &callee, false, 1, None, false, path, room, take).map_err(|_| why)
    })?;
    if p.missing != 0 || p.kwonly != 0 {
        return Err("defaults");
    }
    p.getter = Some((ver, cell as i64));
    Ok(p)
}

/// The `property` setter of the `STORE_ATTR` at `pc`, to lower in line.
fn setter_plan(
    ext: &CodeConstObjects,
    pc: usize,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<Plan, &'static str> {
    let Some((f, ver, cell)) = crate::property_site_setter(ext, pc) else {
        return Err("no setter known");
    };
    let callee = f.code();
    let mut p = admit(&f, &callee, false, 2, None, false, path, room)?;
    if p.missing != 0 || p.kwonly != 0 || p.kw_map.is_some() {
        return Err("defaults");
    }
    p.getter = Some((ver, cell as i64));
    p.store = true;
    Ok(p)
}

/// The `__get__` or `__set__` of the Python descriptor that the
/// `LOAD_ATTR` or `STORE_ATTR` at `pc` goes through, to lower in line.
fn descr_plan(
    code: &CodeObject,
    ext: &CodeConstObjects,
    pc: usize,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<Plan, &'static str> {
    let Some(d) = crate::descr_seen(code, ext, pc) else {
        return Err("no descriptor known");
    };
    let callee = d.func.code();
    let mut p = admit(&d.func, &callee, false, 3, None, false, path, room)?;
    if p.missing != 0 || p.kwonly != 0 || p.kw_map.is_some() {
        return Err("defaults");
    }
    p.store = code.instructions[pc].op == OpCode::StoreAttr;
    p.descr = Some(Box::new(d));
    Ok(p)
}

/// The method of the `BINARY_OP` at `pc`, to lower in line.
fn dunder_plan(
    code: &CodeObject,
    ext: &CodeConstObjects,
    pc: usize,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<Plan, &'static str> {
    let Some((f, ver, right, reflected)) = crate::dunder_seen(ext, pc) else {
        return Err("no method known");
    };
    let callee = f.code();
    let op = match code.instructions[pc].op {
        OpCode::BinaryOp if reflected => DunderOp::Reflected,
        OpCode::BinaryOp => DunderOp::Binary,
        OpCode::BinarySubscr => DunderOp::Subscr,
        OpCode::CompareOp => DunderOp::Compare,
        OpCode::ContainsOp => DunderOp::Contains,
        OpCode::StoreSubscr => DunderOp::SetItem,
        OpCode::UnaryOp => DunderOp::Unary,
        _ => return Err("no operator"),
    };
    let argc = match op {
        DunderOp::SetItem => 3,
        DunderOp::Unary => 1,
        _ => 2,
    };
    // (Only the two-operand operators guard their right operand.)
    let any = right == Some(crate::DUNDER_ANY_KEY);
    if any
        == matches!(
            op,
            DunderOp::Binary | DunderOp::Reflected | DunderOp::Compare
        )
        || (reflected && op != DunderOp::Reflected)
    {
        return Err("another operator's method");
    }
    let mut p = admit(&f, &callee, false, argc, None, false, path, room)?;
    if p.missing != 0 || p.kwonly != 0 || p.kw_map.is_some() {
        return Err("defaults");
    }
    // (A comparison's operands wait for what its answer leaves to do: an
    // exit copies them from the method's parameters.)
    if op == DunderOp::Compare && (p.stored[0] || p.stored[1]) {
        return Err("rebinds an operand");
    }
    p.store = op == DunderOp::SetItem;
    p.dunder = Some(Dunder {
        ver,
        right,
        arg: code.instructions[pc].arg,
        op,
    });
    Ok(p)
}

impl Plan {
    /// The callee's function (a generator expression's body has none).
    fn func(&self) -> &Rc<crate::object::PyFunction> {
        self.func.as_ref().expect("a callee's function")
    }

    /// Whether a body that is one function's (not every function's of its
    /// code) takes its defaults as constants (see [`BurnedDefaults`]).
    fn burns_defaults(&self) -> bool {
        self.kw_map.is_none()
            && self.kwonly == 0
            && self.missing > 0
            && self.func().defaults.len() >= self.missing
    }

    fn inner_at(&self, pc: usize) -> Option<&[Plan]> {
        self.inner
            .iter()
            .find(|(k, _)| *k == pc)
            .map(|(_, p)| p.as_slice())
    }
}

/// The callees of a code's `CALL` sites lowered in line.
#[derive(Default)]
pub(super) struct Plans {
    calls: Vec<(usize, Vec<Plan>)>,
    /// The runs of instructions that make the functions of the generator
    /// expressions lowered in line (see [`genexp::Region`]).
    regions: Vec<genexp::Region>,
    /// The stack capacity the code needs for them.
    pub(super) need: usize,
    /// How many instructions of callees they lower.
    pub(super) total: usize,
    /// The sites whose callees are too long to run in line at first, and ran
    /// in line if the code compiled once more (see [`super::Slot::widen`]).
    wanted: Vec<usize>,
}

impl Plans {
    /// Whether a site in `range` counts its runs toward a wide compile.
    pub(super) fn wants(&self, range: std::ops::Range<usize>) -> bool {
        self.wanted.iter().any(|pc| range.contains(pc))
    }

    /// Whether any does.
    pub(super) fn wants_any(&self) -> bool {
        !self.wanted.is_empty()
    }

    fn at(&self, pc: usize) -> Option<&[Plan]> {
        self.calls
            .iter()
            .find(|(k, _)| *k == pc)
            .map(|(_, p)| p.as_slice())
    }
}

/// The most instructions of a function's opening tests that run in line.
const MAX_OPENING: usize = 24;

/// The opening tests of a function that doesn't run in line whole: the
/// blocks from its start up to its early returns (`if key in done: return`),
/// when all they do runs in line. A call that returns there makes no frame;
/// any other goes on in the function's own compiled code from the block it
/// got to, with nothing run twice. What becomes of each block, or why the
/// function has no such return.
fn opening_tests(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    starts: &[bool],
    never_ran: &[bool],
) -> Result<Vec<Part>, &'static str> {
    let ins = &code.instructions;
    let n = ins.len();
    // (A call's descriptor has 13 bits for an instruction.)
    if n >= 1 << 13 {
        return Err("too long for a call");
    }
    let in_line = |pc: usize| match ins[pc].op {
        // (A parameter the function's closures share is still the argument
        // here: its cell is made when the function's own code takes over.)
        OpCode::MakeCell => super::prologue_cell(code, pc),
        OpCode::LoadDeref if !code.cellvars.is_empty() => {
            own_cell_parameter(code, ext, ins[pc].arg).is_some()
        }
        OpCode::ForIter | OpCode::GetIter | OpCode::JumpBackward | OpCode::PopIter => false,
        OpCode::LoadAttr => !crate::property_site(ext, pc),
        OpCode::BinaryOp | OpCode::CompareOp | OpCode::BinarySubscr => {
            !crate::instance_site(ext, pc)
        }
        OpCode::ContainsOp | OpCode::StoreSubscr | OpCode::UnaryOp => !crate::dunder_known(ext, pc),
        OpCode::Call => {
            let argc = ins[pc].arg as usize;
            depths[pc] >= argc as i64 + 2
                && (builtin_in_line(ext, pc, argc)
                    || type_test(ext, pc, argc)
                    || !callees_at(code, ext, depths, pc).is_empty())
        }
        op => inline_op(op),
    };
    let mut parts = vec![Part::Gone; n];
    let mut order = Vec::new();
    let mut work = std::collections::VecDeque::from([0]);
    let mut left = MAX_OPENING;
    // (Every jump here goes forward: a block's successors come after it.)
    let ways = |start: usize| -> (usize, [Option<usize>; 2]) {
        let end = (start + 1..n).find(|&k| starts[k]).unwrap_or(n);
        let last = ins[end - 1];
        let to = matches!(
            last.op,
            OpCode::JumpForward
                | OpCode::PopJumpIfFalse
                | OpCode::PopJumpIfTrue
                | OpCode::PopJumpIfNone
                | OpCode::PopJumpIfNotNone
        )
        .then(|| end + last.arg as usize);
        let next = !matches!(last.op, OpCode::JumpForward | OpCode::ReturnValue);
        (end, [to, next.then_some(end)])
    };
    while let Some(start) = work.pop_front() {
        if parts[start] != Part::Gone {
            continue;
        }
        let (end, to) = ways(start);
        if never_ran[start] || end - start > left || !(start..end).all(in_line) {
            parts[start] = Part::Rest;
            continue;
        }
        parts[start] = Part::Here;
        left -= end - start;
        order.push(start);
        for t in to.into_iter().flatten() {
            if t >= n || !starts[t] {
                return Err("an odd jump");
            }
            work.push_back(t);
        }
    }
    // Only what leads to a return is worth its room.
    order.sort_unstable();
    let mut leads = vec![false; n];
    for &start in order.iter().rev() {
        let (end, to) = ways(start);
        leads[start] =
            ins[end - 1].op == OpCode::ReturnValue || to.into_iter().flatten().any(|t| leads[t]);
        if !leads[start] {
            parts[start] = Part::Rest;
        }
    }
    // (What only blocks past the tests lead to is the function's own.)
    let mut met = vec![false; n];
    met[0] = true;
    for &start in &order {
        if met[start] && parts[start] == Part::Here {
            for t in ways(start).1.into_iter().flatten() {
                met[t] = true;
            }
        }
    }
    for pc in 0..n {
        if !met[pc] {
            parts[pc] = Part::Gone;
        }
        // (The call goes on with no operands.)
        if parts[pc] == Part::Rest && depths[pc] != 0 {
            return Err("operands past the tests");
        }
    }
    if parts[0] != Part::Here {
        return Err("no early return");
    }
    Ok(parts)
}

/// The parameter whose value a call of `code` moves into its cell `i`, if
/// the cell is a parameter's.
fn own_cell_parameter(code: &CodeObject, ext: &CodeConstObjects, i: u32) -> Option<u32> {
    let slot = *ext.cell_args.get(i as usize)?;
    (slot < code.arg_count + code.kwonly_count).then_some(slot)
}

/// Whether the `CALL` of `argc` arguments at `pc` settled on `type(x)`.
fn type_test(ext: &CodeConstObjects, pc: usize, argc: usize) -> bool {
    argc == 1
        && crate::call_site_type(ext, pc)
            .is_some_and(|t| Rc::ptr_eq(&t, &crate::builtin_types::builtin_types().type_))
}

/// Whether `code`, a plain function's, looks like a body that runs in line
/// where it's called, by its instructions alone: tier 2 asks before either
/// compiler has seen the call.
pub(crate) fn body_in_line(code: &CodeObject) -> bool {
    enabled()
        && super::enabled()
        && code.instructions.len() <= LOOKS_IN_LINE
        && code.cellvars.is_empty()
        && !(code.is_generator || code.is_coroutine || code.is_async_generator)
        && !(code.has_varargs || code.has_varkeywords)
        && code
            .instructions
            .iter()
            .all(|i| inline_op(i.op) || matches!(i.op, OpCode::RaiseVarargs | OpCode::EndFor))
}

/// The longest body [`body_in_line`] takes.
const LOOKS_IN_LINE: usize = 64;

/// The builtin type the `CALL` at `pc` settled on, whose constructor an
/// inlined body runs itself where it runs no code (see
/// [`h_inline_type`]).
fn type_in_line(ext: &CodeConstObjects, pc: usize) -> Option<Rc<crate::types::TypeObject>> {
    crate::call_site_type(ext, pc).filter(|t| {
        t.flags.is_builtin
            && !t.flags.is_exception
            && !Rc::ptr_eq(t, &crate::builtin_types::builtin_types().type_)
    })
}

/// The instructions that run in an inlined body (anything else leaves
/// through [`h_inline_exit`]).
fn inline_op(op: OpCode) -> bool {
    matches!(
        op,
        OpCode::Nop
            | OpCode::NotTaken
            | OpCode::Resume
            | OpCode::LoadFast
            | OpCode::LoadFastBorrow
            | OpCode::LoadConst
            | OpCode::LoadSmallInt
            | OpCode::StoreFast
            | OpCode::PopTop
            | OpCode::BinaryOp
            | OpCode::CompareOp
            | OpCode::ToBool
            | OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::HalfJumpIfFalse
            | OpCode::HalfJumpIfTrue
            | OpCode::HalfJumpIfNone
            | OpCode::HalfJumpIfNotNone
            | OpCode::JumpForward
            | OpCode::LoadAttr
            | OpCode::IsOp
            | OpCode::CopyTop
            | OpCode::Swap
            | OpCode::BinarySubscr
            | OpCode::StoreSubscr
            | OpCode::UnpackSequence
            | OpCode::ContainsOp
            | OpCode::LoadGlobal
            | OpCode::PushNull
            | OpCode::LoadMethodAttr
            | OpCode::StoreAttr
            | OpCode::BuildTuple
            | OpCode::BuildList
            | OpCode::UnaryOp
            | OpCode::ReturnValue
            | OpCode::Call
            | OpCode::CallKw
            | OpCode::CopyFreeVars
            | OpCode::LoadDeref
            | OpCode::GetIter
            | OpCode::ForIter
            | OpCode::JumpBackward
            | OpCode::PopIter
            | OpCode::BinarySlice
            | OpCode::StoreSlice
            | OpCode::DeleteSubscr
            | OpCode::ListAppend
            | OpCode::ListExtend
            | OpCode::SetAdd
            | OpCode::MapAdd
            | OpCode::UnpackEx
            | OpCode::ListToTuple
            | OpCode::BuildMap
            | OpCode::DeleteFast
            | OpCode::LoadFastAndClear
            | OpCode::LoadSpecial
            | OpCode::LoadSuperAttr
            | OpCode::ConvertValue
            | OpCode::FormatValue
            | OpCode::BuildString
    )
}

/// The slot of the callable of the `CALL` or `CALL_KW` at `pc`, before which
/// the stack is `depth` deep (`-1` for a `CALL_KW` whose names aren't a
/// constant).
fn call_start(code: &CodeObject, ext: &CodeConstObjects, pc: usize, depth: i64) -> i64 {
    let i = code.instructions[pc];
    if i.op != OpCode::CallKw {
        return depth - i64::from(i.arg) - 2;
    }
    match kw_names(code, ext, pc) {
        Some(names) => depth - i64::from(i.arg) - names.len() as i64 - 3,
        None => -1,
    }
}

/// How many arguments, keywords included, the `CALL` or `CALL_KW` at `pc`
/// passes.
pub(super) fn call_argc(code: &CodeObject, ext: &CodeConstObjects, pc: usize) -> usize {
    let i = code.instructions[pc];
    i.arg as usize
        + if i.op == OpCode::CallKw {
            kw_names(code, ext, pc).map_or(0, <[Object]>::len)
        } else {
            0
        }
}

/// A `CALL_KW`'s (at `pc`) keywords' names, from its `LOAD_CONST`.
fn kw_names<'e>(code: &CodeObject, ext: &'e CodeConstObjects, pc: usize) -> Option<&'e [Object]> {
    let load = code.instructions.get(pc.checked_sub(1)?)?;
    if load.op != OpCode::LoadConst {
        return None;
    }
    match ext.objects.get(load.arg as usize)? {
        Object::Tuple(t) => Some(t),
        _ => None,
    }
}

/// How a `CALL_KW`'s arguments bind to a callee's parameters when its
/// keywords aren't the next ones in order (`f(a, c=3)` past a defaulted `b`,
/// a keyword-only parameter given by keyword, keywords in another order).
pub(super) struct KwMap {
    /// The local each argument binds, by its place in the call (a bound
    /// receiver first).
    slots: Box<[u8]>,
    /// The parameters that take their defaults, as a bit mask.
    defaults: u64,
}

/// [`KwMap`] for a call of `f` (running `code`) passing `positional`
/// arguments (a bound receiver included) and then keywords `names`: each
/// keyword names a parameter the positional ones didn't fill, at most once,
/// and every parameter left has a default. Positional-only parameters can't
/// be given by keyword, and a callee with more than 64 parameters keeps the
/// general call.
fn keyword_map(
    f: &crate::object::PyFunction,
    code: &CodeObject,
    positional: usize,
    names: &[Object],
) -> Result<KwMap, &'static str> {
    let npos = code.arg_count as usize;
    let nparams = npos + code.kwonly_count as usize;
    if nparams > 64 || positional > npos {
        return Err("keywords");
    }
    if f.defaults_maybe_overridden() {
        return Err("defaults");
    }
    let bit = |j: usize| 1u64 << j;
    let mut filled = (0..positional).fold(0, |m, j| m | bit(j));
    let mut slots: Vec<u8> = (0..positional).map(|j| j as u8).collect();
    for name in names {
        let Object::Str(n) = name else {
            return Err("keywords");
        };
        let Some(j) =
            (code.posonly_count as usize..nparams).find(|&j| code.varnames[j].as_str() == &**n)
        else {
            return Err("keywords");
        };
        if filled & bit(j) != 0 {
            return Err("keywords");
        }
        filled |= bit(j);
        slots.push(j as u8);
    }
    let defaults = (0..nparams).fold(0, |m, j| m | bit(j)) & !filled;
    for j in (0..nparams).filter(|&j| defaults & bit(j) != 0) {
        let ok = if j < npos {
            j + f.defaults.len() >= npos
        } else {
            kw_default(f, code, j).is_some()
        };
        if !ok {
            return Err("defaults");
        }
    }
    Ok(KwMap {
        slots: slots.into(),
        defaults,
    })
}

/// The default of `f`'s keyword-only parameter at local `j` of `code`, if
/// it has one. The compiler lists the defaults in the parameters' order, so
/// the aligned entry is tried first.
fn kw_default<'f>(
    f: &'f crate::object::PyFunction,
    code: &CodeObject,
    j: usize,
) -> Option<&'f Object> {
    let name = code.varnames[j].as_str();
    let k = j.checked_sub(code.arg_count as usize)?;
    if let Some((n, v)) = f.kw_defaults.get(k) {
        if n.as_str() == name {
            return Some(v);
        }
    }
    f.kw_defaults
        .iter()
        .find(|(n, _)| n.as_str() == name)
        .map(|(_, v)| v)
}

/// Whether `plan` may bind `args` (a call's arguments past its self slot,
/// `self_slot` of them before) where its body expects them: an argument
/// already in memory binds only to the slot it lies in.
fn binds_in_place(plan: &Plan, args: &[Item], self_slot: usize) -> bool {
    match &plan.kw_map {
        None => true,
        Some(m) => args.iter().enumerate().all(|(k, a)| {
            !matches!(a, Item::Mem(_)) || usize::from(m.slots[k + self_slot]) == k + self_slot
        }),
    }
}

/// Whether keywords `names`, after the `given` positional arguments, are the
/// next parameters of `code` in order, so they bind as positional arguments.
fn keywords_in_place(code: &CodeObject, given: usize, names: &[Object]) -> bool {
    given >= code.posonly_count as usize
        && given + names.len() <= code.arg_count as usize
        && names.iter().enumerate().all(
            |(k, name)| matches!(name, Object::Str(n) if code.varnames[given + k].as_str() == &**n),
        )
}

/// The `CALL` a method load at `attr_pc` feeds: the first later `CALL`
/// whose callable's slot is the receiver's.
fn method_call_pc(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    attr_pc: usize,
) -> Option<usize> {
    let recv = depths.get(attr_pc)? - 1;
    let ins = &code.instructions;
    (attr_pc + 1..ins.len().min(attr_pc + 32)).find(|&k| {
        matches!(ins[k].op, OpCode::Call | OpCode::CallKw)
            && call_start(code, ext, k, depths[k]) == recv
    })
}

/// The method load whose call the `CALL` at `pc` (its callable's slot
/// `start`) is, if any.
fn call_method_pc(code: &CodeObject, depths: &[i64], pc: usize, start: i64) -> Option<usize> {
    let ins = &code.instructions;
    // (Back to where the stack was at the callable's slot, the callable's
    // expression starting there.)
    let from = (0..pc)
        .rev()
        .find(|&k| depths[k] >= 0 && depths[k] <= start)?;
    (from + 1..pc)
        .rev()
        .find(|&k| ins[k].op == OpCode::LoadMethodAttr && depths[k] - 1 == start)
}

/// The Python functions the `CALL` at `pc` has settled on, from what the
/// core loop recorded, the shortest first: each function, and whether its
/// self slot was filled.
///
/// (Which of several classes a site met last is chance, and says nothing of
/// which its loop meets most. Taken in that order, one long method the loop
/// never ran could use up the budget that the others' own callees needed:
/// `deltablue`'s runs fell into two groups, a fifth apart.)
fn callees_at(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    pc: usize,
) -> Vec<(Rc<crate::object::PyFunction>, bool, usize)> {
    // (A method the call site recorded too is one of the method site's
    // classes, not one more.)
    let mut seen: Vec<(Rc<crate::object::PyFunction>, bool, usize)> = Vec::new();
    for (f, has_self) in crate::call_site_callees(ext, pc) {
        let c = f.code();
        if !seen
            .iter()
            .any(|(g, s, _)| *s == has_self && Rc::ptr_eq(&g.code(), &c))
        {
            seen.push((f, has_self, 0));
        }
    }
    let start = call_start(code, ext, pc, depths[pc]);
    if let Some(attr) = call_method_pc(code, depths, pc, start) {
        for (f, classes) in crate::method_site_callees(ext, attr) {
            let c = f.code();
            match seen
                .iter_mut()
                .find(|(g, s, _)| *s && Rc::ptr_eq(&g.code(), &c))
            {
                Some(entry) => entry.2 += classes,
                None => seen.push((f, true, classes)),
            }
        }
    }
    // A call of an instance records its class's `__call__` (see
    // `crate::instance_call_note`): the callee, the instance its self.
    if seen.is_empty() && code.instructions[pc].op == OpCode::Call {
        if let Some((f, _, _, _)) = crate::dunder_seen(ext, pc) {
            seen.push((f, true, 0));
        }
    }
    if seen.len() > 1 {
        seen.sort_by_key(|(f, _, _)| f.code().instructions.len());
    }
    seen
}

/// The plans of the `CALL` (or `CALL_KW`, of the keywords `names`) at `pc`
/// that made instances of Python classes: each one's `__init__` runs in line
/// on an instance made for it (see [`h_inline_new`]), unless all it does is
/// store its arguments, which a call of such a class does without it.
fn ctor_plans(
    code: &CodeObject,
    ext: &CodeConstObjects,
    pc: usize,
    names: Option<&[Object]>,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Vec<Plan> {
    let inits = crate::ctor_site_inits(ext, pc);
    let poly = inits.len() > 1;
    let mut out = Vec::new();
    for f in inits {
        let callee = f.code();
        let argc = call_argc(code, ext, pc);
        let left = room.left;
        let p = admit(&f, &callee, true, argc, names, poly, path, room).and_then(|p| {
            // (The defaults bind as constants: nothing is written before the
            // instance is made, the last of the guards.)
            let plain = match &p.kw_map {
                Some(map) => map.defaults == 0,
                None => p.kwonly == 0 && f.defaults.len() >= p.missing,
            };
            if !plain {
                return Err("a constructor's defaults");
            }
            if p.stored[0] {
                return Err("rebinds the instance");
            }
            Ok(p)
        });
        match p {
            Ok(mut p) => {
                p.ctor = true;
                note(code, pc, "constructor inlined", &callee.qualname);
                out.push(p);
            }
            Err(why) => {
                room.left = left;
                note(code, pc, why, &callee.qualname);
            }
        }
    }
    out
}

/// The callees of `code`'s `CALL` sites to lower in line, those of its most
/// deeply nested loops first, at most `budget` instructions of them (`wide`
/// for a compile that [`super::Slot::widen`] asked for).
pub(super) fn plan(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    budget: usize,
    wide: bool,
) -> Plans {
    let (mut plans, short) = plan_within(code, ext, depths, budget, wide);
    // (A generator's body compiles once.)
    if short && !wide && !code.is_generator {
        QUIET.set(true);
        let (more, _) = plan_within(code, ext, depths, budget, true);
        QUIET.set(false);
        let whole = |p: &[Plan]| p.iter().filter(|p| p.parts.is_none() && !p.tests).count();
        plans.wanted = more
            .calls
            .iter()
            .filter(|(pc, p)| plans.at(*pc).map_or(0, whole) < whole(p))
            .map(|&(pc, _)| pc)
            .collect();
    }
    plans
}

thread_local! {
    /// Whether [`note`] says nothing (see [`plan`]).
    static QUIET: Cell<bool> = const { Cell::new(false) };
}

/// [`plan`], and whether some callee was too long.
fn plan_within(
    code: &CodeObject,
    ext: &CodeConstObjects,
    depths: &[i64],
    budget: usize,
    wide: bool,
) -> (Plans, bool) {
    let mut plans = Plans::default();
    // (A generator's body inlines its callees too: an exit registers the
    // lazily running generator before its levels bind, see `bind_levels`.)
    if !enabled()
        || code.is_coroutine
        || code.is_async_generator
        || depths.len() != code.instructions.len()
    {
        return (plans, false);
    }
    let ins = &code.instructions;
    let mut sites: Vec<(usize, usize)> = ins
        .iter()
        .enumerate()
        .filter(|&(pc, i)| {
            // (A generator's body takes its calls and generator expressions in
            // line, not a property's getter or an operator's method.)
            let plain = !code.is_generator;
            (plain
                && matches!(
                    i.op,
                    OpCode::BinaryOp
                        | OpCode::BinarySubscr
                        | OpCode::CompareOp
                        | OpCode::ContainsOp
                        | OpCode::StoreSubscr
                        | OpCode::UnaryOp
                )
                && depths[pc] >= operator_operands(i.op)
                && crate::dunder_known(ext, pc))
                || (plain
                    && i.op == OpCode::LoadAttr
                    && depths[pc] >= 1
                    && (crate::property_site(ext, pc) || crate::descr_site(ext, pc)))
                || (plain
                    && i.op == OpCode::StoreAttr
                    && depths[pc] >= 2
                    && (crate::property_site_setter(ext, pc).is_some()
                        || crate::descr_site(ext, pc)))
                || (i.op == OpCode::MakeFunction && i.arg == 0)
                || (matches!(i.op, OpCode::Call | OpCode::CallKw)
                    && call_start(code, ext, pc, depths[pc]) >= 0
                    && crate::await_send_after(code, pc).is_none())
        })
        .map(|(pc, _)| {
            let loops = ins
                .iter()
                .enumerate()
                .filter(|&(j, i)| {
                    i.op == OpCode::JumpBackward && j > pc && j + 1 - i.arg as usize <= pc
                })
                .count();
            (loops, pc)
        })
        .collect();
    sites.sort_by_key(|&(loops, pc)| (std::cmp::Reverse(loops), pc));
    let mut room = Room {
        left: budget,
        each: if wide { MAX_BODY_WIDE } else { MAX_BODY },
        short: false,
    };
    // (What the sites in no loop can't have.)
    let mut kept = 0;
    let mut path = vec![std::ptr::from_ref(code) as usize];
    for (loops, pc) in sites {
        if loops == 0 && room.each == MAX_BODY {
            room.each = MAX_BODY_ONCE;
            kept = room.left.saturating_sub(MAX_ONCE);
            room.left -= kept;
        }
        let i = ins[pc];
        if i.op == OpCode::MakeFunction {
            match genexp::plan(code, ext, depths, pc, &mut path, &mut room) {
                Ok((call, region, p)) => {
                    note(code, call, "inlined", &p.code.qualname);
                    plans.need = plans.need.max(region.depth + 1 + p.need);
                    plans.calls.push((call, vec![p]));
                    plans.regions.push(region);
                }
                Err("") => {}
                Err(why) => note(code, pc, why, "generator expression"),
            }
            continue;
        }
        if i.op == OpCode::LoadAttr {
            let made = if crate::property_site(ext, pc) {
                getter_plan(ext, pc, &mut path, &mut room)
            } else {
                descr_plan(code, ext, pc, &mut path, &mut room)
            };
            match made {
                Ok(p) => {
                    note(code, pc, "inlined", &p.code.qualname);
                    plans.need = plans.need.max(depths[pc] as usize - 1 + p.need);
                    plans.calls.push((pc, vec![p]));
                }
                Err(why) => note(code, pc, why, "getter"),
            }
            continue;
        }
        if i.op == OpCode::StoreAttr {
            let made = if crate::property_site_setter(ext, pc).is_some() {
                setter_plan(ext, pc, &mut path, &mut room)
            } else {
                descr_plan(code, ext, pc, &mut path, &mut room)
            };
            match made {
                Ok(p) => {
                    note(code, pc, "inlined", &p.code.qualname);
                    plans.need = plans.need.max(depths[pc] as usize - 2 + p.need);
                    plans.calls.push((pc, vec![p]));
                }
                Err(why) => note(code, pc, why, "setter"),
            }
            continue;
        }
        if matches!(
            i.op,
            OpCode::BinaryOp
                | OpCode::BinarySubscr
                | OpCode::CompareOp
                | OpCode::ContainsOp
                | OpCode::StoreSubscr
                | OpCode::UnaryOp
        ) {
            match dunder_plan(code, ext, pc, &mut path, &mut room) {
                Ok(p) => {
                    note(code, pc, "inlined", &p.code.qualname);
                    let under = operator_operands(i.op) as usize;
                    plans.need = plans.need.max(depths[pc] as usize - under + p.need);
                    plans.calls.push((pc, vec![p]));
                }
                Err(why) => note(code, pc, why, "operator"),
            }
            continue;
        }
        let callees = callees_at(code, ext, depths, pc);
        let names = kw_names(code, ext, pc).filter(|_| i.op == OpCode::CallKw);
        if callees.is_empty() {
            let made = ctor_plans(code, ext, pc, names, &mut path, &mut room);
            if made.is_empty() {
                note(code, pc, "no callee known", "");
            } else {
                let start = call_start(code, ext, pc, depths[pc]) as usize;
                let need = made.iter().map(|p| p.need).max().unwrap_or(0);
                plans.need = plans.need.max(start + 2 + need);
                plans.calls.push((pc, made));
                continue;
            }
        }
        let poly = callees.len() > 1;
        let mut chosen = Vec::new();
        for (f, has_self, classes) in callees.into_iter().take(MAX_POLY_TINY) {
            let callee = f.code();
            if chosen.len() >= MAX_POLY && callee.instructions.len() > TINY_BODY {
                continue;
            }
            match admit_call(
                &f,
                &callee,
                has_self,
                call_argc(code, ext, pc),
                names,
                poly,
                &mut path,
                &mut room,
            ) {
                Ok(mut p) => {
                    p.classes = classes.max(1);
                    p.bound_to_receiver = classes > 0;
                    let how = match p.parts {
                        Some(_) => "opening tests inlined",
                        None => "inlined",
                    };
                    note(code, pc, how, &callee.qualname);
                    let start = call_start(code, ext, pc, depths[pc]) as usize;
                    plans.need = plans.need.max(start + 2 + p.need);
                    chosen.push(p);
                }
                Err(why) => note(code, pc, why, &callee.qualname),
            }
        }
        if !chosen.is_empty() {
            plans.calls.push((pc, chosen));
        }
    }
    plans.total = budget - kept - room.left;
    (plans, room.short)
}

/// How many operands the operator instruction `op` takes from the stack.
fn operator_operands(op: OpCode) -> i64 {
    match op {
        OpCode::StoreSubscr => 3,
        OpCode::UnaryOp => 1,
        _ => 2,
    }
}

fn note(code: &CodeObject, pc: usize, what: &str, callee: &str) {
    if stats::enabled() && !QUIET.get() {
        eprintln!("frame jit inline: {}@{pc} {callee}: {what}", code.qualname);
    }
}

/// The blocks of a callee (of `starts`) worth lowering: those it ran. As
/// [`never_ran_blocks`], and besides those a block with attribute or global
/// sites none of which ever resolved.
fn callee_never_ran(code: &CodeObject, ext: &CodeConstObjects, starts: &[bool]) -> Vec<bool> {
    use weavepy_compiler::InlineCache as IC;
    let mut cold = never_ran_blocks(code, starts);
    let n = starts.len();
    // A handler (and what only it leads to) runs in the activation an exit
    // builds, never in line.
    let ins = &code.instructions;
    let mut reached = vec![false; n];
    let mut work = vec![0];
    while let Some(from) = work.pop() {
        if std::mem::replace(&mut reached[from], true) {
            continue;
        }
        let end = (from + 1..n).find(|&k| starts[k]).unwrap_or(n);
        let last = ins[end - 1];
        let next = end;
        let target = match last.op {
            OpCode::JumpForward
            | OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::ForIter => Some(next + last.arg as usize),
            OpCode::JumpBackward => Some(next.saturating_sub(last.arg as usize)),
            _ => None,
        };
        let falls = !matches!(
            last.op,
            OpCode::JumpForward
                | OpCode::JumpBackward
                | OpCode::ReturnValue
                | OpCode::RaiseVarargs
                | OpCode::Reraise
        );
        // (A loop's exit lies past its `END_FOR` and `POP_ITER`.)
        let mut targets = vec![target, falls.then_some(next)];
        if last.op == OpCode::ForIter {
            for k in 1..=2 {
                targets.push(target.map(|t| t + k));
            }
        }
        for t in targets.into_iter().flatten() {
            if t < n && starts[t] {
                work.push(t);
            }
        }
    }
    for k in 0..n {
        if starts[k] && !reached[k] {
            cold[k] = true;
        }
    }
    let resolved = |pc: usize| {
        !matches!(code.caches.get(pc as u32), IC::Empty) || crate::site_resolved(ext, pc)
    };
    if !(0..n).any(|pc| {
        matches!(
            code.instructions[pc].op,
            OpCode::LoadGlobal | OpCode::LoadAttr | OpCode::LoadMethodAttr | OpCode::StoreAttr
        ) && resolved(pc)
    }) {
        return cold;
    }
    for start in (1..n).filter(|&s| starts[s]) {
        let end = (start + 1..n).find(|&k| starts[k]).unwrap_or(n);
        let mut sites = (start..end).filter(|&k| {
            matches!(
                code.instructions[k].op,
                OpCode::LoadGlobal | OpCode::LoadAttr | OpCode::LoadMethodAttr | OpCode::StoreAttr
            )
        });
        if let Some(first) = sites.next() {
            // (A block that one that ran goes on into with no branch ran too:
            // a builtin's method read as an attribute, `add = xs.append`,
            // leaves its site nothing.)
            let before = (0..start).rev().find(|&k| starts[k]).unwrap_or(0);
            let flows = !cold[before]
                && !matches!(
                    ins[start - 1].op,
                    OpCode::JumpForward
                        | OpCode::JumpBackward
                        | OpCode::ReturnValue
                        | OpCode::RaiseVarargs
                        | OpCode::Reraise
                        | OpCode::PopJumpIfFalse
                        | OpCode::PopJumpIfTrue
                        | OpCode::PopJumpIfNone
                        | OpCode::PopJumpIfNotNone
                        | OpCode::ForIter
                );
            if !flows && !resolved(first) && sites.all(|k| !resolved(k)) {
                cold[start] = true;
            }
        }
    }
    cold
}

/// Count the blocks of `code` that raise and hold something that can't run in
/// line with those that never ran (`never_ran`): a failed `assert`'s, which
/// has no site to tell that it never ran. (Error paths are worth leaving by.)
fn raises_leave(code: &CodeObject, starts: &[bool], never_ran: &mut [bool]) {
    let ins = &code.instructions;
    let n = ins.len();
    for start in (1..n).filter(|&s| starts[s]) {
        let end = (start + 1..n).find(|&k| starts[k]).unwrap_or(n);
        if matches!(ins[end - 1].op, OpCode::RaiseVarargs | OpCode::Reraise)
            && !ins[start..end - 1].iter().all(|i| inline_op(i.op))
        {
            never_ran[start] = true;
        }
    }
}

/// Whether `callee` (the function `f`'s code) called with `argc` arguments
/// (the last of them the keywords `names`, if any) and its self slot as
/// `has_self` says can run in line, and how: why not otherwise. `path` holds
/// the codes it would be inlined inside.
fn admit(
    f: &Rc<crate::object::PyFunction>,
    callee: &Rc<CodeObject>,
    has_self: bool,
    argc: usize,
    names: Option<&[Object]>,
    poly: bool,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<Plan, &'static str> {
    let take = Take::Whole;
    admit_part(f, callee, has_self, argc, names, poly, path, room, take)
}

/// [`admit`] for a `CALL`'s callee, whose opening tests run in line where
/// the whole of it doesn't (see [`opening_tests`]).
#[allow(clippy::too_many_arguments)]
fn admit_call(
    f: &Rc<crate::object::PyFunction>,
    callee: &Rc<CodeObject>,
    has_self: bool,
    argc: usize,
    names: Option<&[Object]>,
    poly: bool,
    path: &mut Vec<usize>,
    room: &mut Room,
) -> Result<Plan, &'static str> {
    admit(f, callee, has_self, argc, names, poly, path, room).or_else(|why| {
        let take = Take::Opening;
        admit_part(f, callee, has_self, argc, names, poly, path, room, take).map_err(|part| {
            note(callee, 0, part, "opening tests");
            why
        })
    })
}

/// [`admit`], with `take` saying how much of the callee.
#[allow(clippy::too_many_arguments)]
fn admit_part(
    f: &Rc<crate::object::PyFunction>,
    callee: &Rc<CodeObject>,
    has_self: bool,
    argc: usize,
    names: Option<&[Object]>,
    poly: bool,
    path: &mut Vec<usize>,
    room: &mut Room,
    take: Take,
) -> Result<Plan, &'static str> {
    let code: &CodeObject = callee;
    let n = code.instructions.len();
    let opening = take == Take::Opening;
    if n > MAX_CODE && take == Take::Whole {
        return Err("too long");
    }
    if path.len() > MAX_LEVELS {
        return Err("too deep");
    }
    // (A recursive function takes itself in line once, at a site that calls
    // nothing else: most frames of a chain's recursion then never exist. A
    // tree's, whose sites call several classes, lose more to the guards and
    // the compile budget than they save.)
    let at = std::ptr::from_ref(code) as usize;
    if path.iter().filter(|&&c| c == at).count() >= 2 || (poly && path.contains(&at)) {
        return Err("recursive");
    }
    if code.is_generator || code.is_coroutine || code.is_async_generator {
        return Err("generator");
    }
    if code.has_varargs || code.has_varkeywords {
        return Err("extended parameters");
    }
    // Keyword-only parameters take their defaults, unless the call's
    // keywords name them (see `keyword_map`).
    let kwonly = code.kwonly_count as usize;
    let given = argc + usize::from(has_self);
    let kw_map = match names {
        Some(names) if !keywords_in_place(code, given - names.len(), names) => {
            Some(Box::new(keyword_map(f, code, given - names.len(), names)?))
        }
        _ => None,
    };
    if kw_map.is_none() && kwonly > 0 && !Interpreter::kwonly_defaults_cover(f, code) {
        return Err("keyword-only defaults");
    }
    let cells = if code.cellvars.is_empty() {
        f.lean_cells_ref(code).is_some()
    } else {
        opening && crate::closure_cells_ok(f, code)
    };
    if !cells {
        return Err("cells");
    }
    if code.wire.as_ref().is_some_and(|w| w.exec_error.is_some()) {
        return Err("wire");
    }
    // (A keyword map binds every parameter itself.)
    let missing = match kw_map {
        Some(_) => 0,
        None => {
            let Some(missing) = (code.arg_count as usize).checked_sub(given) else {
                return Err("surplus arguments");
            };
            if missing > 0 && !Interpreter::defaults_cover(f, missing) {
                return Err("defaults");
            }
            missing
        }
    };
    let Some(ext) = crate::code_vm_ext(code) else {
        return Err("no extension");
    };
    if ext.dispatch_len == 0 {
        return Err("no dispatch");
    }
    // A callee that has barely run doesn't pay for its compile time here, and
    // shows little of what it does. (A callee of a callee lowered in line,
    // `path` holding the root and that caller, counts once the frameless
    // evaluator has run it: a warm helper's own helper runs there, nested
    // in its caller's evaluation, and leaves no other count.)
    if !crate::callee_warm(code, ext) && !(path.len() > 1 && crate::leaf_plan_built(ext)) {
        return Err("not warm");
    }
    // A callee whose loops tier 2 compiled and runs better than this
    // caller's code would (they run more than a few iterations a call, or
    // call Python code), as direct calls decline it: in line, its loop
    // runs as the frame JIT lowers it (`jitkernels`' 200-iteration
    // kernels took 35% longer).
    if crate::tier2_takes_calls(code) {
        return Err("tier 2 loops");
    }
    let depths = super::start_depths(code);
    if depths.len() != n {
        return Err("depths");
    }
    let starts = block_starts(code, &depths);
    let mut never_ran = callee_never_ran(code, ext, &starts);
    let parts = if take == Take::Whole {
        raises_leave(code, &starts, &mut never_ran);
        None
    } else {
        Some(opening_tests(code, ext, &depths, &starts, &never_ran)?)
    };
    let mut lowered = vec![true; n];
    let mut here = true;
    for pc in 0..n {
        if starts[pc] {
            here = match &parts {
                Some(parts) => parts[pc] == Part::Here,
                None => !never_ran[pc],
            };
        }
        lowered[pc] = here;
    }
    let parts = if take == Take::Tests {
        for pc in (0..n).filter(|&pc| starts[pc]) {
            never_ran[pc] = !lowered[pc];
        }
        None
    } else {
        parts
    };
    let whole = n;
    let n = lowered.iter().filter(|&&l| l).count();
    if n > room.each && take == Take::Whole {
        room.short = true;
        return Err("too long");
    }
    if n > room.left {
        room.short = true;
        return Err("over budget");
    }
    let nlocals = code.varnames.len();
    let mut scan = BodyScan::new(code, ext, &depths);
    path.push(std::ptr::from_ref(code) as usize);
    room.left -= n;
    let mut pc = 0;
    let mut result = Ok(());
    while pc < whole {
        if starts[pc] && (never_ran[pc] || !lowered[pc]) {
            pc += 1;
            while pc < whole && !starts[pc] {
                pc += 1;
            }
            continue;
        }
        let ins = code.instructions[pc];
        let leaves = scan.leaves(pc, opening, path, room);
        // What a body has run that can't run in line would leave every time
        // it runs again. (Error paths are worth leaving by.)
        if leaves && !matches!(ins.op, OpCode::RaiseVarargs | OpCode::Reraise) {
            result = Err(match ins.op {
                OpCode::Call if crate::call_site_builtin(ext, pc).is_some() => "calls a builtin",
                op => op.name(),
            });
            break;
        }
        pc += 1;
    }
    path.pop();
    let BodyScan {
        stored,
        inner,
        need: inner_need,
        ..
    } = scan;
    if let Err(why) = result {
        room.left += n;
        return Err(why);
    }
    let top = (0..whole)
        .filter(|&pc| lowered[pc] || (starts[pc] && never_ran[pc]))
        .map(|pc| depths[pc])
        .max()
        .unwrap_or(0)
        .max(0) as usize;
    Ok(Plan {
        code: callee.clone(),
        need: (nlocals + top + 4).max(inner_need),
        depths,
        starts,
        never_ran,
        has_self,
        missing,
        kwonly,
        kw_map,
        nlocals,
        stored,
        inner,
        layout: FnLayout::of(f),
        func: Some(f.clone()),
        dunder: None,
        getter: None,
        descr: None,
        store: false,
        classes: 1,
        bound_to_receiver: false,
        ctor: false,
        genexp: None,
        parts,
        tests: take == Take::Tests,
    })
}

/// What the instructions of a body to lower in line need there.
pub(super) struct BodyScan<'c> {
    code: &'c CodeObject,
    ext: &'c CodeConstObjects,
    depths: &'c [i64],
    nlocals: usize,
    /// The locals that it binds.
    stored: Vec<bool>,
    /// The callees of its own to lower in line, each at its instruction,
    /// and the stack they need.
    inner: Vec<(usize, Vec<Plan>)>,
    need: usize,
}

impl<'c> BodyScan<'c> {
    fn new(code: &'c CodeObject, ext: &'c CodeConstObjects, depths: &'c [i64]) -> Self {
        let nlocals = code.varnames.len();
        BodyScan {
            code,
            ext,
            depths,
            nlocals,
            stored: vec![false; nlocals],
            inner: Vec::new(),
            need: 0,
        }
    }

    /// Look at the instruction at `pc`, which has run: whether the body
    /// would leave there, each time. (`path` and `room` are [`admit`]'s;
    /// `opening` when only the opening tests are lowered.)
    fn leaves(&mut self, pc: usize, opening: bool, path: &mut Vec<usize>, room: &mut Room) -> bool {
        let (code, ext, depths, nlocals) = (self.code, self.ext, self.depths, self.nlocals);
        let ins = code.instructions[pc];
        let mut leaves = !inline_op(ins.op) && !(opening && ins.op == OpCode::MakeCell);
        match ins.op {
            OpCode::StoreFast | OpCode::DeleteFast | OpCode::LoadFastAndClear => {
                if let Some(s) = self.stored.get_mut(ins.arg as usize) {
                    *s = true;
                }
            }
            OpCode::LoadAttr if crate::property_site(ext, pc) || crate::descr_site(ext, pc) => {
                let made = if crate::property_site(ext, pc) {
                    getter_plan(ext, pc, path, room)
                } else {
                    descr_plan(code, ext, pc, path, room)
                };
                match made {
                    Ok(p) => {
                        let start = nlocals + depths[pc] as usize - 1;
                        self.need = self.need.max(start + p.need);
                        self.inner.push((pc, vec![p]));
                    }
                    Err(_) => leaves = true,
                }
            }
            OpCode::StoreAttr
                if depths[pc] >= 2
                    && (crate::property_site_setter(ext, pc).is_some()
                        || crate::descr_site(ext, pc)) =>
            {
                let made = if crate::property_site_setter(ext, pc).is_some() {
                    setter_plan(ext, pc, path, room)
                } else {
                    descr_plan(code, ext, pc, path, room)
                };
                match made {
                    Ok(p) => {
                        let start = nlocals + depths[pc] as usize - 2;
                        self.need = self.need.max(start + p.need);
                        self.inner.push((pc, vec![p]));
                    }
                    Err(_) => leaves = true,
                }
            }
            OpCode::BinaryOp | OpCode::CompareOp | OpCode::BinarySubscr
                if crate::instance_site(ext, pc) =>
            {
                match dunder_plan(code, ext, pc, path, room) {
                    Ok(p) => {
                        let start = nlocals + depths[pc] as usize - 2;
                        self.need = self.need.max(start + p.need);
                        self.inner.push((pc, vec![p]));
                    }
                    Err(_) => leaves = true,
                }
            }
            OpCode::ConvertValue | OpCode::FormatValue | OpCode::BuildString => {
                leaves = !super::fstring_native(ins.op, ins.arg);
            }
            // (Another operator's method, where its site recorded one: it
            // leaves, as before, when the method can't run in line.)
            OpCode::ContainsOp | OpCode::StoreSubscr | OpCode::UnaryOp
                if depths[pc] >= operator_operands(ins.op) && crate::dunder_known(ext, pc) =>
            {
                if let Ok(p) = dunder_plan(code, ext, pc, path, room) {
                    let under = operator_operands(ins.op) as usize;
                    let start = nlocals + depths[pc] as usize - under;
                    self.need = self.need.max(start + p.need);
                    self.inner.push((pc, vec![p]));
                }
            }
            // (`FOR_ITER` takes the loop's exit past it.)
            OpCode::EndFor => leaves = false,
            OpCode::CallKw if call_start(code, ext, pc, depths[pc]) >= 0 => {
                // (Lowered in line, or it leaves.)
                let names = kw_names(code, ext, pc);
                let mut chosen = Vec::new();
                if names.is_some() {
                    let callees = callees_at(code, ext, depths, pc);
                    let poly = callees.len() > 1;
                    for (g, self_slot, classes) in callees.into_iter().take(MAX_POLY_TINY) {
                        let c = g.code();
                        if chosen.len() >= MAX_POLY && c.instructions.len() > TINY_BODY {
                            continue;
                        }
                        let n = call_argc(code, ext, pc);
                        if let Ok(mut p) = admit_call(&g, &c, self_slot, n, names, poly, path, room)
                        {
                            p.classes = classes.max(1);
                            p.bound_to_receiver = classes > 0;
                            let start = nlocals + call_start(code, ext, pc, depths[pc]) as usize;
                            self.need = self.need.max(start + 2 + p.need);
                            chosen.push(p);
                        }
                    }
                }
                leaves = chosen.is_empty();
                if !chosen.is_empty() {
                    self.inner.push((pc, chosen));
                }
            }
            OpCode::Call if depths[pc] >= i64::from(ins.arg) + 2 => {
                if !builtin_in_line(ext, pc, ins.arg as usize) {
                    let callees = callees_at(code, ext, depths, pc);
                    let mut lowered = type_in_line(ext, pc).is_some();
                    if callees.is_empty() && !lowered {
                        let made = ctor_plans(code, ext, pc, None, path, room);
                        if !made.is_empty() {
                            lowered = true;
                            let start = nlocals + (depths[pc] - i64::from(ins.arg) - 2) as usize;
                            let need = made.iter().map(|p| p.need).max().unwrap_or(0);
                            self.need = self.need.max(start + 2 + need);
                            self.inner.push((pc, made));
                        }
                    }
                    // (Anything not lowered in line runs as a direct call,
                    // see `h_inline_call`, and a site with an inline cache
                    // and no Python function may be a class's.)
                    let poly = callees.len() > 1;
                    leaves = callees.is_empty()
                        && !lowered
                        && !type_test(ext, pc, ins.arg as usize)
                        && matches!(
                            code.caches.get(pc as u32),
                            weavepy_compiler::InlineCache::Empty
                        );
                    let mut chosen = Vec::new();
                    for (g, self_slot, classes) in callees.into_iter().take(MAX_POLY_TINY) {
                        let c = g.code();
                        if chosen.len() >= MAX_POLY && c.instructions.len() > TINY_BODY {
                            continue;
                        }
                        if c.is_generator || c.is_coroutine || c.is_async_generator {
                            leaves = true;
                        }
                        if let Ok(mut p) =
                            admit_call(&g, &c, self_slot, ins.arg as usize, None, poly, path, room)
                        {
                            p.classes = classes.max(1);
                            p.bound_to_receiver = classes > 0;
                            let start = nlocals + (depths[pc] - i64::from(ins.arg) - 2) as usize;
                            self.need = self.need.max(start + 2 + p.need);
                            chosen.push(p);
                        }
                    }
                    if !chosen.is_empty() {
                        self.inner.push((pc, chosen));
                    }
                }
            }
            _ => {}
        }
        leaves
    }
}

/// Whether the `CALL` of `argc` arguments at `pc` settled on a builtin an
/// inlined body runs itself (see [`h_inline_builtin`]).
fn builtin_in_line(ext: &CodeConstObjects, pc: usize, argc: usize) -> bool {
    match crate::call_site_builtin(ext, pc) {
        Some((_, Some(kind), _)) => {
            kind.runs_in_core()
                || (kind != crate::LeafKind::Opaque
                    && (1..=4).any(|t| kernel_for(t, kind, argc).is_some()))
        }
        _ => false,
    }
}

/// Where a local of an inlined body lives.
#[derive(Clone, Copy)]
enum Place {
    /// At this slot of the operand stack.
    Stack(usize),
    /// The outermost code's local (a borrowed argument).
    Root(u32),
    /// A constant at this address (a borrowed argument).
    At(i64),
    /// At this address, valid until the next operation that isn't
    /// [`pure_op`] (a field read's value, see [`Lower::inline_field`]).
    Temp(Value),
}

/// A local whose instance a proof is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ProofKey {
    /// The outermost code's.
    Root(u32),
    /// An inlined body's, at this slot of the operand stack.
    Slot(usize),
    /// No local: that bodies may run in line (see [`Lower::run_barred`]).
    Run,
}

/// What reads through a local proved about the instance in it (see
/// [`Lower::prove`]).
pub(super) struct Proof {
    pub(super) key: ProofKey,
    ver: u64,
    kind: FieldKind,
    pub(super) var: weavepy_codegen::Variable,
}

/// Whether the helper at `addr` leaves every proof standing: it runs no
/// code and changes no instance.
pub(super) fn keeps_proofs(addr: usize) -> bool {
    [
        super::h_clone as *const () as usize,
        super::h_copies as *const () as usize,
        super::h_global as *const () as usize,
        super::h_countdown as *const () as usize,
        super::h_loop_countdown as *const () as usize,
        super::h_load_deref as *const () as usize,
        super::h_str_eq_ref as *const () as usize,
        super::h_str_eq_top as *const () as usize,
        super::h_list_append_ref as *const () as usize,
        super::h_droppable as *const () as usize,
        h_inline_deref as *const () as usize,
        h_inline_global as *const () as usize,
        h_inline_global_attr as *const () as usize,
        h_inline_defaults as *const () as usize,
        h_inline_mask_defaults as *const () as usize,
        h_inline_all_defaults as *const () as usize,
        h_inline_new as *const () as usize,
        h_inline_type as *const () as usize,
    ]
    .contains(&addr)
}

/// Whether proofs are off (`WEAVEPY_FRAME_JIT_NO_PROOFS`, a tuning aid).
fn no_proofs() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("WEAVEPY_FRAME_JIT_NO_PROOFS").is_some())
}

/// Where a class keeps a field its instances' code reads or stores.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FieldKind {
    /// Among the split values.
    Split,
    /// Among the laid-out `__slots__` members.
    Slots,
    /// In the tuple a named tuple's instance is.
    Tuple,
}

impl FieldKind {
    /// The kind of the field at a site's position `idx`.
    pub(super) fn of(idx: u32) -> Self {
        if idx & crate::SLOT_FIELD != 0 {
            Self::Slots
        } else {
            Self::Split
        }
    }
}

/// What a field read proved about its receiver, for the next read of the
/// same receiver up to the next operation that isn't [`pure_op`].
#[derive(Clone, Copy)]
pub(super) enum FieldMemo {
    /// Its split values block.
    Split { block: Value },
    /// Its laid-out `__slots__` values.
    Slots { values: Value },
    /// The tuple it is.
    Tuple { tuple: Value },
}

/// The operations between which a field read's value can't move: they change
/// nothing a field read looked at, and run no Python code. (A `BINARY_OP`'s or
/// `COMPARE_OP`'s helpers take their operands' copies and touch nothing else.)
fn pure_op(op: OpCode) -> bool {
    matches!(
        op,
        OpCode::Nop
            | OpCode::NotTaken
            | OpCode::Resume
            | OpCode::CopyFreeVars
            | OpCode::LoadFast
            | OpCode::LoadFastBorrow
            | OpCode::LoadConst
            | OpCode::LoadSmallInt
            | OpCode::LoadAttr
            | OpCode::BinaryOp
            | OpCode::CompareOp
            | OpCode::UnaryOp
            | OpCode::IsOp
            | OpCode::ToBool
            | OpCode::CopyTop
            | OpCode::Swap
            | OpCode::BinarySubscr
            | OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::JumpForward
            | OpCode::ReturnValue
    )
}

/// An inlined body being lowered: what its instructions need beyond the
/// caller's fields, and those fields, to be put back (see
/// [`Lower::inline_call`]).
pub(super) struct InlineFrame<'a> {
    plan: &'a Plan,
    site: i64,
    start: usize,
    base: usize,
    /// Where the function's `Object` is, when no stack slot holds it.
    method_at: Option<i64>,
    places: Vec<Place>,
    /// A parameter's value, where it's known unboxed (it never changes).
    values: Vec<Option<Item>>,
    /// What this block's field reads proved, by receiver (see
    /// [`Lower::inline_field`]).
    fields: Vec<(u32, FieldMemo)>,
    exit_block: Block,
    /// Where a helper's status goes, if any of the body's helpers leave
    /// through one (see [`h_inline_left`]).
    left: Option<Block>,
    ret: Block,
    /// Where a generator expression's yield that decides its `any()` or
    /// `all()` goes, and the stack's depth there (see [`genexp`]).
    decided: Option<(Block, usize)>,
    /// Where the function's own code takes the call over, at the
    /// instruction it's passed (see [`opening_tests`]).
    rest: Option<Block>,
    saved: Saved<'a>,
}

/// The blocks a body's lowering leaves for its caller to fill.
struct BodyEnds {
    /// Its return's, the result on the body's operand stack.
    ret: Block,
    /// A generator expression's (see `InlineFrame::decided`).
    decided: Option<(Block, usize)>,
    /// See `InlineFrame::rest`.
    rest: Option<Block>,
}

/// A caller's lowering state, while a callee's body lowers.
struct Saved<'a> {
    code: &'a CodeObject,
    ext: &'a CodeConstObjects,
    nlocals: usize,
    depths: &'a [i64],
    field_slots: crate::Sites<'a, FieldSlot>,
    maybe_unbound: Vec<bool>,
    assigned: Vec<u64>,
    bound: Vec<bool>,
    blocks: Vec<Option<Block>>,
    never_ran: Vec<bool>,
    starts: Vec<bool>,
    range: std::ops::Range<usize>,
    plain_exits: Vec<(u32, usize, usize, Option<usize>, Block)>,
    vs: Vec<Item>,
    depth: usize,
    last_pc: Option<usize>,
}

impl<'a> Lower<'a> {
    /// The callee lowered in line at the `CALL` at `pc`, in the code being
    /// lowered.
    pub(super) fn plan_at(&self, pc: usize) -> Option<&'a [Plan]> {
        match self.inl.last() {
            Some(f) => f.plan.inner_at(pc),
            None => self.plans.at(pc),
        }
    }

    /// Whether the method load at `attr_pc` feeds a `CALL` lowered in line
    /// (which takes the plain method load, not a leaf call's).
    pub(super) fn method_inlined(&self, attr_pc: usize) -> bool {
        method_call_pc(self.code, self.ext, self.depths, attr_pc)
            .is_some_and(|k| self.plan_at(k).is_some())
    }

    /// Whether an inlined body is being lowered.
    #[inline]
    pub(super) fn inlining(&self) -> bool {
        !self.inl.is_empty()
    }

    /// The stack depth before the instruction at `pc`, in this lowering's
    /// numbering: an inlined body's operand stack starts past its locals.
    pub(super) fn depth_at(&self, pc: usize) -> i64 {
        let d = self.depths.get(pc).copied().unwrap_or(-1);
        match self.inl.last() {
            Some(f) if d >= 0 => d + f.base as i64,
            _ => d,
        }
    }

    /// Where local `i` of an inlined body lives, if one is being lowered.
    pub(super) fn inline_local_addr(&mut self, i: u32) -> Option<Value> {
        let place = self.inl.last()?.places[i as usize];
        Some(match place {
            Place::Stack(s) => self.slot_addr(s),
            Place::Root(j) => self.addr(self.locals, 16 * i64::from(j), 0),
            Place::At(a) => self.b.ins().iconst(self.ptr, a),
            Place::Temp(v) => v,
        })
    }

    /// Whether a field read of the local `i` has proved its receiver this
    /// block.
    fn field_memo(&self, i: u32) -> Option<FieldMemo> {
        let f = self.inl.last()?;
        f.fields.iter().find(|(k, _)| *k == i).map(|&(_, m)| m)
    }

    /// Forget what field reads proved, and write the values they left on the
    /// virtual stack to the stack (with their references taken): something
    /// that could move them is next.
    pub(super) fn inline_settle_fields(&mut self) {
        let Some(f) = self.inl.last_mut() else {
            return;
        };
        f.fields.clear();
        let nlocals = self.nlocals as u32;
        let base = self.depth - self.vs.len();
        for k in 0..self.vs.len() {
            if let Item::Local(i) = self.vs[k] {
                if i >= nlocals {
                    self.materialize(Item::Local(i), base + k);
                    self.vs[k] = Item::Mem(base + k);
                }
            }
        }
    }

    /// `LOAD_ATTR` in an inlined body of the local atop the stack, at a site
    /// settled on one instance field of one class: the guards (leaving for
    /// the core loop, with nothing done, when one fails), or only the
    /// position's when an earlier read proved the receiver, and the value
    /// left where it lies. `None`, emitting nothing, for another site.
    pub(super) fn inline_field(&mut self, pc: usize) -> Option<bool> {
        let l = *self.layout?;
        let &Item::Local(i) = self.vs.last()? else {
            return None;
        };
        let (ver, idx, kind) = if let Some((ver, idx)) = self.tuple_field(pc) {
            (ver, idx, FieldKind::Tuple)
        } else {
            if crate::property_site(self.ext, pc) || self.ext.attr_poly_slot(pc).is_some() {
                return None;
            }
            let (ver, idx) = self.field_slots.get(pc)?.get();
            (ver, idx, FieldKind::of(idx))
        };
        if ver == 0 || (kind == FieldKind::Slots && !l.slots_ok) {
            return None;
        }
        let item = self.pop();
        let out = self.exit_with(pc, &[item], INTERP);
        let memo = match self.field_memo(i) {
            Some(m) => m,
            None => {
                let at = self.local_addr(i);
                let key = self.proof_key(i);
                let m = self.prove(&l, key, at, ver, kind, out);
                self.inl
                    .last_mut()
                    .expect("in an inlined body")
                    .fields
                    .push((i, m));
                m
            }
        };
        let v = self.field_place(memo, idx, out);
        let f = self.inl.last_mut().expect("in an inlined body");
        let temp = f.places.len() as u32;
        f.places.push(Place::Temp(v));
        self.push(Item::Local(temp));
        self.set_last(pc);
        Some(true)
    }

    /// The field a `LOAD_ATTR` at `pc` reads of a named tuple's one class
    /// (its version and the item's index), where it's read in line.
    pub(super) fn tuple_field(&self, pc: usize) -> Option<(u64, u32)> {
        self.tags.seq_layout?;
        crate::tuple_field_site(self.ext, pc).filter(|&(ver, _)| {
            !crate::property_site(self.ext, pc) && self.monomorphic_field(pc, ver)
        })
    }

    /// Whether the body being lowered is a generator expression's, whose
    /// callable isn't a function's own slot.
    pub(super) fn in_genexp(&self) -> bool {
        self.inl.last().is_some_and(|f| f.plan.genexp.is_some())
    }

    /// Where the function an inlined body is of keeps its globals' handle.
    pub(super) fn fn_globals(&self) -> i32 {
        self.inl
            .last()
            .expect("in an inlined body")
            .plan
            .layout
            .globals
    }

    /// The local `i` of the code being lowered, as proofs name it: `None`
    /// for one that lies in an object, or that a cell shares.
    pub(super) fn proof_key(&self, i: u32) -> Option<ProofKey> {
        match self.inl.last() {
            None => Interpreter::shared_cell_index(self.code, i as usize)
                .is_none()
                .then_some(ProofKey::Root(i)),
            Some(f) => match *f.places.get(i as usize)? {
                Place::Root(j) => Some(ProofKey::Root(j)),
                Place::Stack(s) => Some(ProofKey::Slot(s)),
                Place::At(_) | Place::Temp(_) => None,
            },
        }
    }

    /// End the proofs about `key` here, or all of them: the local is about
    /// to change, or code that could change its instance ran.
    pub(super) fn end_proofs(&mut self, key: Option<ProofKey>) {
        let Some(b) = self.b.current_block() else {
            return;
        };
        // (Those of this block are the last: a repeat elsewhere costs
        // nothing but its room.)
        if !self
            .proof_ends
            .iter()
            .rev()
            .take_while(|e| e.0 == b)
            .any(|e| e.1 == key)
        {
            self.proof_ends.push((b, key));
        }
        if let Some(none) = self.nothing {
            for p in &self.proofs {
                if key.is_none_or(|k| k == p.key) {
                    self.b.def_var(p.var, none);
                }
            }
        }
    }

    /// End the proofs about the locals the instruction at `pc` stores (a
    /// `FOR_ITER` may store what the `STORE_FAST`s after it do, unpacking
    /// included).
    pub(super) fn end_stored_proofs(&mut self, pc: usize) {
        let mut at = pc;
        if self.code.instructions[pc].op == OpCode::ForIter {
            at += 1;
        }
        while let Some(ins) = self.code.instructions.get(at) {
            match ins.op {
                OpCode::StoreFast | OpCode::DeleteFast | OpCode::LoadFastAndClear => {
                    if (ins.arg as usize) < self.nlocals {
                        let key = match self.inl.last() {
                            None => Some(ProofKey::Root(ins.arg)),
                            Some(_) => self.proof_key(ins.arg),
                        };
                        if key.is_some() {
                            self.end_proofs(key);
                        }
                    }
                }
                OpCode::UnpackSequence | OpCode::Nop | OpCode::NotTaken if at > pc => {}
                _ => break,
            }
            if at == pc {
                break;
            }
            at += 1;
        }
    }

    /// A proof nothing has made yet: `none` where every one so far ended.
    fn new_proof(
        &mut self,
        key: ProofKey,
        ver: u64,
        kind: FieldKind,
        none: Value,
    ) -> weavepy_codegen::Variable {
        let var = self.b.declare_var(self.ptr);
        // (Where proofs ended before this one was thought of: a loop comes
        // round through them.)
        for &(b, k) in &self.proof_ends {
            if k.is_none_or(|k| k == key) {
                self.b.def_var_in(b, var, none);
            }
        }
        self.proofs.push(Proof {
            key,
            ver,
            kind,
            var,
        });
        var
    }

    /// [`Self::field_guards`] of the instance in the local `key` names, at
    /// `at`, or what an earlier read or store through that local proved, if
    /// nothing has ended it on the way here. A proof is a variable that
    /// holds the instance's values, and zero where there is none: a call
    /// that could run code and a store to the local zero it (see
    /// [`Self::end_proofs`]), so that a path which did either, a slow one
    /// that joined the fast one or another turn of a loop, checks again.
    pub(super) fn prove(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        key: Option<ProofKey>,
        at: Value,
        ver: u64,
        kind: FieldKind,
        out: Block,
    ) -> FieldMemo {
        /// The most locals (and classes of them) proofs are kept for: each
        /// may take a register or a stack slot throughout a loop.
        const MOST: usize = 12;
        let (Some(key), Some(none), false) = (key, self.nothing, no_proofs()) else {
            return self.field_guards(l, at, ver, kind, out);
        };
        let known = self
            .proofs
            .iter()
            .find(|p| p.key == key && p.ver == ver && p.kind == kind)
            .map(|p| p.var);
        let (var, fresh) = match known {
            Some(v) => (v, false),
            None if self.proofs.len() >= MOST => {
                return self.field_guards(l, at, ver, kind, out);
            }
            None => (self.new_proof(key, ver, kind, none), true),
        };
        let memo = |v: Value| match kind {
            FieldKind::Slots => FieldMemo::Slots { values: v },
            FieldKind::Split => FieldMemo::Split { block: v },
            FieldKind::Tuple => FieldMemo::Tuple { tuple: v },
        };
        let found = |m: FieldMemo| match m {
            FieldMemo::Slots { values } => values,
            FieldMemo::Split { block } => block,
            FieldMemo::Tuple { tuple } => tuple,
        };
        // (The first read of a function's straight code has nothing before
        // it to go by.)
        if fresh && !self.hot && !self.inlining() {
            let m = self.field_guards(l, at, ver, kind, out);
            self.b.def_var(var, found(m));
            return m;
        }
        let p = self.b.use_var(var);
        let check = self.b.create_block();
        let ok = self.b.create_block();
        self.b.ins().brif(p, ok, &[], check, &[]);
        self.b.set_cold_block(check);
        self.b.switch_to_block(check);
        let m = self.field_guards(l, at, ver, kind, out);
        self.b.def_var(var, found(m));
        self.b.ins().jump(ok, &[]);
        self.b.switch_to_block(ok);
        memo(self.b.use_var(var))
    }

    /// The guards of a read of one field of the instance at `at` (a local's
    /// slot), as a site settled it: an instance of the class version `ver`
    /// whose values (or by `kind`, its laid-out `__slots__` members) are laid
    /// out over its class's, unborrowed, with no published `__dict__`, while
    /// counts aren't shared between threads; or one of a named tuple's, for
    /// the tuple it is (set once, and never changed). Any failure goes to
    /// `out`.
    pub(super) fn field_guards(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        at: Value,
        ver: u64,
        kind: FieldKind,
        out: Block,
    ) -> FieldMemo {
        let ptr = self.ptr;
        let otag = self.tag_at(at);
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, otag, i64::from(self.tags.instance));
        self.branch_out(not_inst, out);
        let inst = self.b.ins().load(ptr, FLAGS, at, 8);
        let cls = self.b.ins().load(ptr, FLAGS, inst, l.inst_class);
        let cver = self
            .b
            .ins()
            .load(types::I64, FLAGS, cls, l.type_attr_version);
        let want = self.b.ins().iconst(types::I64, ver as i64);
        let stale = self.b.ins().icmp(IntCC::NotEqual, cver, want);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let shared = self.b.ins().uload8(types::I64, FLAGS, flag, 0);
        if let (FieldKind::Tuple, Some(seq)) = (kind, self.tags.seq_layout) {
            let native = self.b.ins().load(ptr, FLAGS, inst, inst_native(l));
            let shared = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
            let none = self.b.ins().icmp_imm(IntCC::Equal, native, 0);
            let bad = self.b.ins().bor(stale, shared);
            let bad = self.b.ins().bor(bad, none);
            self.branch_out(bad, out);
            let t = self.tag_at(native);
            let other = self
                .b
                .ins()
                .icmp_imm(IntCC::NotEqual, t, i64::from(seq.tuple_tag));
            self.branch_out(other, out);
            let tuple = self.b.ins().load(ptr, FLAGS, native, 8);
            return FieldMemo::Tuple { tuple };
        }
        if kind == FieldKind::Slots {
            let clayout = self.b.ins().load(ptr, FLAGS, cls, type_slot_layout(l));
            let borrow = self.b.ins().sload32(FLAGS, inst, l.inst_slots_borrow);
            let word = self.b.ins().load(ptr, FLAGS, inst, l.inst_slots);
            let form = self.b.ins().band_imm(word, 7);
            let names = self.b.ins().load(ptr, FLAGS, word, 0);
            let values = self.b.ins().iadd_imm(word, i64::from(l.slots_values));
            let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
            let other = self.b.ins().icmp_imm(IntCC::NotEqual, form, 0);
            let foreign = self.b.ins().icmp(IntCC::NotEqual, names, clayout);
            let unsafe_now = self.b.ins().icmp_imm(IntCC::NotEqual, shared, 0);
            let bad = self.b.ins().bor(stale, busy);
            let bad = self.b.ins().bor(bad, other);
            let bad = self.b.ins().bor(bad, foreign);
            let bad = self.b.ins().bor(bad, unsafe_now);
            self.branch_out(bad, out);
            FieldMemo::Slots { values }
        } else {
            let lazy = self.b.ins().load(ptr, FLAGS, inst, l.inst_dict_lazy);
            let borrow = self.b.ins().sload32(FLAGS, inst, l.inst_split_borrow);
            let block = self.b.ins().load(ptr, FLAGS, inst, l.inst_split_block);
            let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
            let empty = self.b.ins().icmp_imm(IntCC::Equal, block, 0);
            let other = self.b.ins().bor(lazy, shared);
            let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
            let bad = self.b.ins().bor(stale, busy);
            let bad = self.b.ins().bor(bad, empty);
            let bad = self.b.ins().bor(bad, other);
            self.branch_out(bad, out);
            let keys = self.b.ins().load(ptr, FLAGS, block, l.split_keys);
            let ckeys = self.b.ins().load(ptr, FLAGS, cls, l.type_shared_keys);
            let foreign = self.b.ins().icmp(IntCC::NotEqual, keys, ckeys);
            self.branch_out(foreign, out);
            FieldMemo::Split { block }
        }
    }

    /// The address of the field at position `idx` (a site's, with its
    /// `SLOT_FIELD` bit) of the values `memo` proved, `out` when it's unset.
    pub(super) fn field_place(&mut self, memo: FieldMemo, idx: u32, out: Block) -> Value {
        let l = *self.layout.expect("a field's guards ran");
        match memo {
            FieldMemo::Slots { values } => {
                let off = i64::from(idx & !crate::SLOT_FIELD) * 16;
                let v = self.b.ins().iadd_imm(values, off);
                let vt = self.tag_at(v);
                let none = self
                    .b
                    .ins()
                    .icmp_imm(IntCC::Equal, vt, i64::from(self.tags.unbound));
                self.branch_out(none, out);
                v
            }
            FieldMemo::Tuple { tuple } => {
                let s = self.tags.seq_layout.expect("checked by `tuple_field`");
                let len = self.b.ins().load(types::I64, FLAGS, tuple, s.tuple_len);
                let absent =
                    self.b
                        .ins()
                        .icmp_imm(IntCC::UnsignedLessThanOrEqual, len, i64::from(idx));
                self.branch_out(absent, out);
                let off = i64::from(idx) * 16 + i64::from(s.tuple_items);
                self.b.ins().iadd_imm(tuple, off)
            }
            FieldMemo::Split { block } => {
                let len = self.b.ins().uload32(FLAGS, block, l.split_len);
                let absent =
                    self.b
                        .ins()
                        .icmp_imm(IntCC::UnsignedLessThanOrEqual, len, i64::from(idx));
                self.branch_out(absent, out);
                let off = i64::from(idx) * 16 + i64::from(l.split_values);
                self.b.ins().iadd_imm(block, off)
            }
        }
    }

    /// An inlined body's parameter `i`, where its value is known unboxed.
    pub(super) fn inline_value(&self, i: u32) -> Option<Item> {
        self.inl.last()?.values.get(i as usize).copied().flatten()
    }

    /// In a block with a call whose callee would run in line if
    /// the code compiled once more: a run counted toward that (see
    /// [`super::Slot::widen`]).
    pub(super) fn count_wanted(&mut self) {
        let (due, on) = (self.b.create_block(), self.b.create_block());
        let at = std::ptr::from_ref(&self.ext.frame_jit.wide_left) as i64;
        let at = self.b.ins().iconst(self.ptr, at);
        let left = self.b.ins().load(types::I32, FLAGS, at, 0);
        let left = self.b.ins().iadd_imm(left, -1);
        self.b.ins().store(FLAGS, left, at, 0);
        self.b.set_cold_block(due);
        self.b.ins().brif(left, on, &[], due, &[]);
        self.b.switch_to_block(due);
        let (code, ext) = (self.code_ptr(), self.ext_ptr());
        let nl = self.b.ins().iconst(types::I64, self.nlocals as i64);
        self.call(
            super::h_widen as *const () as usize,
            &[code, ext, nl],
            false,
        );
        self.b.ins().jump(on, &[]);
        self.b.switch_to_block(on);
    }

    /// The instruction at `pc` as an inlined body runs it: `Some` when it
    /// doesn't (it leaves for the core loop there).
    pub(super) fn inline_gate(&mut self, pc: usize, op: OpCode) -> Option<bool> {
        if !self.inlining() {
            return None;
        }
        if op == OpCode::YieldValue {
            return Some(self.genexp_yield(pc));
        }
        // (See `opening_tests`.)
        let cell = op == OpCode::MakeCell && super::prologue_cell(self.code, pc);
        if !inline_op(op) && !cell {
            self.exit(INTERP, pc);
            return Some(false);
        }
        // (A method lowered in line may do anything; so may the fused
        // shapes a `LOAD_FAST` starts.)
        let next = self.code.instructions.get(pc + 1).map(|i| i.op);
        let fused = matches!(op, OpCode::LoadFast | OpCode::LoadFastBorrow)
            && matches!(next, Some(OpCode::StoreAttr | OpCode::LoadMethodAttr));
        let in_line = self.plan_at(pc).is_some();
        if !pure_op(op) || fused || in_line {
            self.inline_settle_fields();
        }
        None
    }

    /// In a generator's code, ahead of a call's bodies lowered in line: a
    /// fast step (no switch: see `gen_fast`) runs none of them, and goes to
    /// the block returned, which the call's ordinary lowering starts (the
    /// caller jumps there too once the bodies' guards are laid). `None`,
    /// emitting nothing, for any other code, and for a body being lowered
    /// in line (its outermost call was checked).
    fn step_guard(&mut self, nested: bool) -> Option<Block> {
        if nested || !self.is_gen() {
            return None;
        }
        let step = self.b.create_block();
        let sw = self.b.ins().load(self.ptr, FLAGS, self.st, S_SW);
        let none = self.b.ins().icmp_imm(IntCC::Equal, sw, 0);
        self.branch_out(none, step);
        Some(step)
    }

    /// `CALL` at `pc` of the callees `plans` lower in line: each one's guards
    /// and body in turn, then the ordinary call for anything their guards
    /// don't take. The result on the stack where the callable was.
    pub(super) fn inline_call(&mut self, pc: usize, argc: usize, plans: &'a [Plan]) -> bool {
        let before = self.b.func.dfg.num_insts();
        let nested = self.inlining();
        // (A `CALL_KW`'s names, a constant, were checked against each callee's
        // parameters: its arguments bind as positional ones.)
        let is_kw = self.code.instructions[pc].op == OpCode::CallKw;
        let names = is_kw.then(|| self.pop());
        if let Some(n) = names {
            if !matches!(n, Item::Const(_)) {
                self.push(n);
                self.exit(INTERP, pc);
                return false;
            }
        }
        let start = self.depth - argc - 2;
        let mut args: Vec<Item> = (0..argc).map(|_| self.pop()).collect();
        args.reverse();
        // The callable, its self slot and all below on the stack; the
        // arguments as they are.
        self.flush();
        let call_last = self.last_pc;
        let join = self.b.create_block();
        let step = self.step_guard(nested);
        let mut slow = None;
        for plan in plans
            .iter()
            .filter(|p| binds_in_place(p, &args, usize::from(p.has_self)))
        {
            let next = self.b.create_block();
            self.vs.clear();
            self.depth = start + 2;
            self.last_pc = call_last;
            self.inline_body(pc, plan, &args, start, next, join, None);
            self.b.switch_to_block(next);
            slow = Some(next);
        }
        // Anything the guards didn't take.
        if let Some(slow) = slow {
            self.b.set_cold_block(slow);
        }
        if let Some(step) = step {
            self.b.ins().jump(step, &[]);
            self.b.switch_to_block(step);
        }
        self.vs = args;
        self.depth = start + 2 + argc;
        self.last_pc = call_last;
        if let Some(n) = names {
            self.push(n);
            if nested {
                self.exit(INTERP, pc);
            } else {
                // (A function with a direct entry is entered straight from
                // here, its keywords bound in line, as an ordinary site
                // enters it.)
                self.call_kw_site(pc);
                self.b.ins().jump(join, &[]);
            }
        } else {
            self.plain_call(pc, argc);
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
        true
    }

    /// The ordinary `CALL` of `argc` arguments at `pc`, what its site's
    /// bodies' guards didn't take: the block goes on with the result in place.
    fn plain_call(&mut self, pc: usize, argc: usize) {
        if self.inlining() {
            self.inline_python_call(pc, argc);
            return;
        }
        self.call_site(pc, argc, None);
    }

    /// `LOAD_ATTR` of a method at `attr_pc` whose `CALL`, past plain loads of
    /// its arguments, runs callees lowered in line: the whole call here, each
    /// body guarded by the receiver's class version, with the ordinary method
    /// load and call for anything their guards don't take (a load that
    /// declines leaves for the core loop at `attr_pc`, nothing done: the
    /// argument loads have no effects). The block goes on past the `CALL`.
    /// `None`, emitting nothing, for any other shape.
    pub(super) fn inline_method(&mut self, attr_pc: usize) -> Option<bool> {
        self.layout?;
        let before = self.b.func.dfg.num_insts();
        let code = self.code;
        let ins = &code.instructions;
        let call_pc = method_call_pc(code, self.ext, self.depths, attr_pc)?;
        // (A `CALL_KW`'s names, the load before it, aren't an argument.)
        let is_kw = ins[call_pc].op == OpCode::CallKw;
        let last_arg = call_pc - usize::from(is_kw);
        if call_argc(code, self.ext, call_pc) != last_arg - attr_pc - 1
            || self.depth == 0
            || self.starts[attr_pc + 1..=call_pc].iter().any(|&s| s)
        {
            return None;
        }
        let plans = self.plan_at(call_pc)?;
        if !plans
            .iter()
            .all(|p| p.has_self && p.dunder.is_none() && p.bound_to_receiver)
        {
            return None;
        }
        for i in &ins[attr_pc + 1..last_arg] {
            match i.op {
                OpCode::LoadFast | OpCode::LoadFastBorrow => {
                    let k = i.arg as usize;
                    if k >= self.nlocals || (self.maybe_unbound[k] && !self.bound[k]) {
                        return None;
                    }
                }
                OpCode::LoadConst if (i.arg as usize) < self.ext.objects.len() => {}
                OpCode::LoadSmallInt => {}
                _ => return None,
            }
        }
        if !matches!(self.vs.last(), None | Some(Item::Local(_) | Item::Mem(_))) {
            return None;
        }
        let recv = self.pop();
        let mut items = vec![recv];
        for i in &ins[attr_pc + 1..last_arg] {
            items.push(match i.op {
                OpCode::LoadConst => Item::Const(i.arg),
                OpCode::LoadSmallInt => {
                    Item::Int(self.b.ins().iconst(types::I64, i64::from(i.arg)))
                }
                _ => self.inline_value(i.arg).unwrap_or(Item::Local(i.arg)),
            });
        }
        // All below the receiver on the stack; it and the arguments as they
        // are.
        self.flush();
        let start = self.depth;
        let call_last = self.last_pc;
        let nested = self.inlining();
        let join = self.b.create_block();
        let mut notes = Box::new(MethodNotes {
            entries: Vec::new(),
            ext: std::ptr::from_ref(self.ext),
            name: ins[attr_pc].arg,
        });
        let step = self.step_guard(nested);
        let mut slow = None;
        for plan in plans.iter().filter(|p| binds_in_place(p, &items, 0)) {
            let next = self.b.create_block();
            let mut caches = Vec::new();
            // (One to spare at a site that has seen a single class: a
            // second class arriving later then costs one miss, not one
            // per call.)
            for _ in 0..plan.classes.clamp(2, METHOD_GUARD_CLASSES) {
                let mut cache: Box<MethodCache> = Box::default();
                caches.push(std::ptr::from_mut::<MethodCache>(&mut cache));
                self.method_caches.push(cache);
            }
            let addrs: Vec<i64> = caches.iter().map(|&c| c as i64).collect();
            let burned = plan
                .burns_defaults()
                .then(|| BurnedDefaults::of(plan.func(), plan.missing));
            notes
                .entries
                .push((Rc::as_ptr(plan.func()), burned, caches));
            self.vs.clear();
            self.depth = start;
            self.last_pc = call_last;
            self.inline_body(call_pc, plan, &items, start, next, join, Some(&addrs));
            self.b.switch_to_block(next);
            slow = Some(next);
        }
        if let Some(slow) = slow {
            self.b.set_cold_block(slow);
        }
        if let Some(step) = step {
            self.b.ins().jump(step, &[]);
            self.b.switch_to_block(step);
        }
        // Anything else: the method's load, what the guards need for next
        // time, and the call.
        self.vs = vec![recv];
        self.depth = start + 1;
        self.last_pc = call_last;
        self.load_method_site(attr_pc);
        let callee = self.slot_addr(start);
        let notes_at = self
            .b
            .ins()
            .iconst(self.ptr, std::ptr::from_ref::<MethodNotes>(&notes) as i64);
        self.method_notes.push(notes);
        self.call(
            h_inline_method_note as *const () as usize,
            &[callee, notes_at],
            false,
        );
        self.vs = items[1..].to_vec();
        self.depth = start + 2 + items.len() - 1;
        if is_kw {
            self.push(Item::Const(ins[last_arg].arg));
            if nested {
                self.exit(INTERP, call_pc);
            } else {
                self.call_kw_site(call_pc);
                self.b.ins().jump(join, &[]);
            }
        } else {
            self.plain_call(call_pc, items.len() - 1);
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(call_pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
        self.skip_to = Some(call_pc);
        Some(true)
    }

    /// The guards of a fused method call: the receiver an instance of a class
    /// one of the caches read, which holds no dictionary and no value that
    /// could shadow the method (a mismatch of either kind goes to `slow`).
    /// The values to test: the site's being off, and a value false. (A body
    /// has a cache for each class its site recorded, up to
    /// [`METHOD_GUARD_CLASSES`]: with fewer than the site's classes, the
    /// last cache changes hands on every miss, and each miss is a method
    /// load and an ordinary call.)
    fn method_guards(
        &mut self,
        recv: Item,
        caches: &[i64],
        sv: Value,
        slow: Block,
    ) -> (Value, Value) {
        let l = *self.layout.expect("checked by the caller");
        let ptr = self.ptr;
        let at = self
            .operand_addr(recv)
            .expect("checked by the caller: a local or on the stack");
        // Of the instance: its class's version, and its values (none, zero),
        // which a field read through the same local may have proved to be
        // laid out, unborrowed and all there is.
        let proved = match recv {
            Item::Local(i) => self.proof_key(i).and_then(|k| self.proved_values(k)),
            _ => None,
        };
        let known = self.b.create_block();
        self.b.append_block_param(known, types::I64);
        self.b.append_block_param(known, ptr);
        if let Some(p) = proved {
            let short = self.b.create_block();
            let full = self.b.create_block();
            self.b.ins().brif(p, short, &[], full, &[]);
            self.b.switch_to_block(short);
            let inst = self.b.ins().load(ptr, FLAGS, at, 8);
            let cls = self.b.ins().load(ptr, FLAGS, inst, l.inst_class);
            let ver = self
                .b
                .ins()
                .load(types::I64, FLAGS, cls, type_bind_version(&l));
            self.b.ins().jump(known, &[ver.into(), p.into()]);
            self.b.switch_to_block(full);
        }
        let tag = self.tag_at(at);
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, tag, i64::from(self.tags.instance));
        self.branch_out(not_inst, slow);
        let inst = self.b.ins().load(ptr, FLAGS, at, 8);
        let lazy = self.b.ins().load(ptr, FLAGS, inst, l.inst_dict_lazy);
        let flag = self.b.ins().iconst(ptr, l.cells_unguarded as i64);
        let unguarded = self.b.ins().uload8(types::I64, FLAGS, flag, 0);
        let borrow = self.b.ins().sload32(FLAGS, inst, l.inst_split_borrow);
        let busy = self.b.ins().icmp_imm(IntCC::SignedLessThan, borrow, 0);
        let other = self.b.ins().bor(lazy, unguarded);
        let other = self.b.ins().icmp_imm(IntCC::NotEqual, other, 0);
        let bad = self.b.ins().bor(busy, other);
        self.branch_out(bad, slow);
        let cls = self.b.ins().load(ptr, FLAGS, inst, l.inst_class);
        let ver = self
            .b
            .ins()
            .load(types::I64, FLAGS, cls, type_bind_version(&l));
        let block = self.b.ins().load(ptr, FLAGS, inst, l.inst_split_block);
        self.b.ins().jump(known, &[ver.into(), block.into()]);
        self.b.switch_to_block(known);
        let (ver, block) = (self.b.block_params(known)[0], self.b.block_params(known)[1]);
        // The cache that reads the version: most often the first, one of
        // the others with no branch on which.
        let c = self.b.ins().iconst(ptr, caches[0]);
        let want = self.b.ins().load(types::I64, FLAGS, c, MC_VER);
        let c = if let Some((&last, rest)) = caches[1..].split_last() {
            let found = self.b.create_block();
            self.b.append_block_param(found, ptr);
            let others = self.b.create_block();
            let same = self.b.ins().icmp(IntCC::Equal, ver, want);
            self.b.ins().brif(same, found, &[c.into()], others, &[]);
            self.b.switch_to_block(others);
            let mut at = self.b.ins().iconst(ptr, last);
            let want = self.b.ins().load(types::I64, FLAGS, at, MC_VER);
            let mut hit = self.b.ins().icmp(IntCC::Equal, ver, want);
            for &other in rest.iter().rev() {
                let c2 = self.b.ins().iconst(ptr, other);
                let want = self.b.ins().load(types::I64, FLAGS, c2, MC_VER);
                let same = self.b.ins().icmp(IntCC::Equal, ver, want);
                at = self.b.ins().select(same, c2, at);
                hit = self.b.ins().bor(hit, same);
            }
            let stale = self.b.ins().bxor_imm(hit, 1);
            self.branch_out(stale, slow);
            self.b.ins().jump(found, &[at.into()]);
            self.b.switch_to_block(found);
            self.b.block_params(found)[0]
        } else {
            let stale = self.b.ins().icmp(IntCC::NotEqual, ver, want);
            self.branch_out(stale, slow);
            c
        };
        // No value of the method's name: none at all, or fewer of the
        // class's than come before it.
        let check = self.b.create_block();
        let foreign = self.b.create_block();
        let own = self.b.create_block();
        let hit = self.b.create_block();
        self.b.ins().brif(block, check, &[], hit, &[]);
        self.b.switch_to_block(check);
        let keys = self.b.ins().load(types::I64, FLAGS, block, l.split_keys);
        let ckeys = self.b.ins().load(types::I64, FLAGS, c, MC_KEYS);
        let same = self.b.ins().icmp(IntCC::Equal, keys, ckeys);
        self.b.ins().brif(same, own, &[], foreign, &[]);
        self.b.set_cold_block(foreign);
        self.b.switch_to_block(foreign);
        let n = self.b.ins().uload32(FLAGS, block, l.split_len);
        self.b.ins().brif(n, slow, &[], hit, &[]);
        self.b.switch_to_block(own);
        let n = self.b.ins().uload32(FLAGS, block, l.split_len);
        let before = self.b.ins().uload32(FLAGS, c, MC_BEFORE);
        let long = self.b.ins().icmp(IntCC::UnsignedGreaterThan, n, before);
        self.branch_out(long, slow);
        self.b.ins().jump(hit, &[]);
        self.b.switch_to_block(hit);
        let no = self.b.ins().iconst(types::I8, 0);
        // (Only an outermost body's site is ever turned off.)
        let off = if self.inlining() {
            no
        } else {
            let key = self.b.ins().load(types::I64, FLAGS, sv, IS_KEY);
            self.b.ins().icmp_imm(IntCC::Equal, key, 0)
        };
        (off, no)
    }

    /// The split values of the instance in the local `key` names, or zero:
    /// what the reads through it proved (of any class).
    fn proved_values(&mut self, key: ProofKey) -> Option<Value> {
        let vars: Vec<_> = self
            .proofs
            .iter()
            .filter(|p| p.key == key && p.kind == FieldKind::Split)
            .map(|p| p.var)
            .collect();
        let mut at: Option<Value> = None;
        for var in vars {
            let v = self.b.use_var(var);
            // (At most one of them holds.)
            at = Some(match at {
                Some(a) => self.b.ins().bor(a, v),
                None => v,
            });
        }
        at
    }

    /// One callee of [`Self::inline_call`], the callable and all below it on
    /// the stack and `args` as they are: its guards, going to `slow` with
    /// nothing done, then its body, going on to `join` with its result in
    /// the callable's slot.
    fn inline_body(
        &mut self,
        pc: usize,
        plan: &'a Plan,
        args: &[Item],
        start: usize,
        slow: Block,
        join: Block,
        method: Option<&[i64]>,
    ) {
        let nested = self.inlining();
        let argc = args.len();
        let code: &'a CodeObject = &plan.code;
        // (A fused method call's arguments start with its receiver.)
        let self_slot = usize::from(plan.has_self && method.is_none());
        // (A constructor's class leaves its slot as the instance is made,
        // in the self slot above it.)
        let no_callable = plan.dunder.is_some()
            || plan.getter.is_some()
            || plan.descr.is_some()
            || method.is_some()
            || plan.ctor;
        let first = match (no_callable, plan.has_self) {
            (true, _) => start + usize::from(plan.ctor),
            (false, true) => start + 1,
            (false, false) => start + 2,
        };
        let nlocals = plan.nlocals;
        let base = first + nlocals;
        let handle = {
            // SAFETY: an `Rc` is one word (see `GlobalCache`).
            unsafe { std::ptr::from_ref(&plan.code).cast::<u64>().read() }
        };
        let mut site = Box::new(InlineSite {
            key: Cell::new(
                plan.dunder
                    .map(|d| d.ver)
                    .or(plan.getter.map(|g| g.0))
                    .or(plan.descr.as_ref().map(|d| d.ver))
                    .unwrap_or(handle),
            ),
            entries: Cell::new(0),
            exits: Cell::new(if plan.tests { TESTS_EXITS } else { 0 }),
            parent: self
                .inl
                .last()
                .map_or(std::ptr::null(), |f| f.site as *const InlineSite),
            root_last: Cell::new(if nested {
                NO_LAST
            } else {
                self.last_pc.map_or(NO_LAST, |l| l as u32)
            }),
            code: plan.code.clone(),
            call_pc: pc,
            start,
            first,
            base,
            nlocals,
            borrowed: Vec::new(),
            method: no_callable.then(|| {
                (
                    borrowed_function(plan.func()),
                    plan.dunder
                        .filter(|d| matches!(d.op, DunderOp::Binary | DunderOp::Reflected))
                        .map(|d| d.arg),
                )
            }),
            descr: plan.descr.as_ref().map(|d| {
                [
                    borrowed_object(Object::Instance(d.descr.clone())),
                    borrowed_object(Object::Type(d.owner.clone())),
                ]
            }),
            reflected: plan.dunder.is_some_and(|d| d.op == DunderOp::Reflected),
            store: plan.store,
            cmp: plan
                .dunder
                .filter(|d| d.op == DunderOp::Compare)
                .map(|d| d.arg),
            contains: plan
                .dunder
                .filter(|d| d.op == DunderOp::Contains)
                .map(|d| d.arg == 1),
            genexp: None,
            ctor: plan.ctor.then(|| CtorSite {
                ver: Cell::new(0),
                gen: Cell::new(0),
                shape: Cell::new(0),
                argc,
                defaults: plan
                    .burns_defaults()
                    .then(|| BurnedDefaults::of(plan.func(), plan.missing)),
            }),
        });
        let site_at = std::ptr::from_ref::<InlineSite>(&site) as i64;
        let method_at = site
            .method
            .as_ref()
            .map(|(f, _)| std::ptr::from_ref::<Object>(f) as i64);

        let descr_at = site
            .descr
            .as_ref()
            .map(|d| [0, 1].map(|k| std::ptr::from_ref::<Object>(&d[k]) as i64));

        // The guards: nothing has happened yet when one fails.
        let ptr = self.ptr;
        let sv = self.b.ins().iconst(ptr, site_at);
        let (other, wrong) = match (plan.dunder, method) {
            // (Past the other guards: see below.)
            _ if plan.ctor => {
                let no = self.b.ins().iconst(types::I8, 0);
                (no, no)
            }
            _ if plan.getter.is_some() => {
                let (other, wrong) = self.getter_guards(plan, args[0], sv, slow);
                let stale = self.b.ins().bor(other, wrong);
                self.branch_out(stale, slow);
                let swapped = self.code_swapped(plan, handle);
                let no = self.b.ins().iconst(types::I8, 0);
                (no, swapped)
            }
            _ if plan.descr.is_some() => {
                let d = plan.descr.as_ref().expect("checked above");
                let [descr, _] = descr_at.expect("a descriptor's site");
                self.descr_guards(args[1], d, descr, sv, slow);
                let swapped = self.code_swapped(plan, handle);
                let no = self.b.ins().iconst(types::I8, 0);
                (no, swapped)
            }
            (Some(d), _) => {
                // (The function's fields only under the class's version.)
                let (other, wrong) = self.dunder_guards(d, args, sv, slow);
                let stale = self.b.ins().bor(other, wrong);
                self.branch_out(stale, slow);
                let swapped = self.code_swapped(plan, handle);
                let no = self.b.ins().iconst(types::I8, 0);
                (no, swapped)
            }
            (None, Some(caches)) => {
                let (other, wrong) = self.method_guards(args[0], caches, sv, slow);
                let swapped = self.code_swapped(plan, handle);
                (other, self.b.ins().bor(wrong, swapped))
            }
            (None, None) => {
                let at = self.slot_addr(start);
                // A method cached in a local (`get = source.get`): its bound
                // method unpacked first, as the call's own path unpacks it.
                // So is an instance called through its class's `__call__`.
                if plan.has_self {
                    let tag = self.tag_at(at);
                    let is_bound =
                        self.b
                            .ins()
                            .icmp_imm(IntCC::Equal, tag, i64::from(self.tags.bound));
                    let is_inst =
                        self.b
                            .ins()
                            .icmp_imm(IntCC::Equal, tag, i64::from(self.tags.instance));
                    let packed = self.b.ins().bor(is_bound, is_inst);
                    let unpack = self.b.create_block();
                    let unpacked = self.b.create_block();
                    self.b.ins().brif(packed, unpack, &[], unpacked, &[]);
                    self.b.switch_to_block(unpack);
                    self.call(super::h_unpack_callee as *const () as usize, &[at], true);
                    self.b.ins().jump(unpacked, &[]);
                    self.b.switch_to_block(unpacked);
                }
                let at = self.slot_addr(start);
                let tag = self.tag_at(at);
                let not_fn =
                    self.b
                        .ins()
                        .icmp_imm(IntCC::NotEqual, tag, i64::from(self.tags.function));
                self.branch_out(not_fn, slow);
                let word = self.b.ins().load(ptr, FLAGS, at, 8);
                let current = self.b.ins().load(types::I64, FLAGS, word, plan.layout.code);
                let key = self.b.ins().load(types::I64, FLAGS, sv, IS_KEY);
                let other = self.b.ins().icmp(IntCC::NotEqual, current, key);
                let self_at = self.slot_addr(start + 1);
                let self_tag = self.tag_at(self_at);
                let no_self =
                    self.b
                        .ins()
                        .icmp_imm(IntCC::Equal, self_tag, i64::from(self.tags.unbound));
                let wrong = if plan.has_self {
                    no_self
                } else {
                    self.b.ins().bxor_imm(no_self, 1)
                };
                (other, wrong)
            }
        };
        if !plan.ctor {
            let bad = self.b.ins().bor(other, wrong);
            self.branch_out(bad, slow);
        }
        self.runs_in_line(slow);
        if plan.ctor {
            let at = self.slot_addr(start);
            let r = self
                .call(h_inline_new as *const () as usize, &[self.st, at, sv], true)
                .expect("returns");
            self.branch_out(r, slow);
        }
        // The defaults (`__defaults__` may have been rebound).
        let fixed_defaults = method_at.is_some() && plan.burns_defaults();
        if let Some(map) = &plan.kw_map {
            // (Before any argument is written: they bind to other slots.)
            if map.defaults != 0 {
                let dst = self.slot_addr(first);
                let mask = self.b.ins().iconst(types::I64, map.defaults as i64);
                let at = match method_at {
                    Some(a) => self.b.ins().iconst(ptr, a),
                    None => self.slot_addr(start),
                };
                let r = self
                    .call(
                        h_inline_mask_defaults as *const () as usize,
                        &[at, dst, mask],
                        true,
                    )
                    .expect("returns");
                self.branch_out(r, slow);
            }
        } else if plan.kwonly > 0 {
            // (Both kinds at once: a decline leaves nothing written.)
            let given = argc + self_slot;
            let dst = self.slot_addr(first + given);
            let n = self.b.ins().iconst(types::I64, plan.missing as i64);
            let kw_dst = self.slot_addr(first + code.arg_count as usize);
            let at = match method_at {
                Some(a) => self.b.ins().iconst(ptr, a),
                None => self.slot_addr(start),
            };
            let r = self
                .call(
                    h_inline_all_defaults as *const () as usize,
                    &[at, dst, n, kw_dst],
                    true,
                )
                .expect("returns");
            self.branch_out(r, slow);
        } else if fixed_defaults && plan.ctor {
            // (As below, the flag read with the instance's guards.)
        } else if fixed_defaults {
            // (The function is the one this was compiled with, whose
            // defaults never change: a rebound `__defaults__` is kept
            // beside them. Each is taken as a constant argument is.)
            let obj = borrowed_function(plan.func());
            // SAFETY: an `Object` is 16 bytes, its second word the payload.
            let word = unsafe { std::ptr::from_ref::<Object>(&obj).cast::<[u64; 2]>().read() }[1];
            let f_at = self.b.ins().iconst(ptr, word as i64);
            let rebound = self
                .b
                .ins()
                .uload8(types::I32, FLAGS, f_at, plan.layout.rebound);
            self.branch_out(rebound, slow);
        } else if plan.missing > 0 {
            let given = argc + self_slot;
            let dst = self.slot_addr(first + given);
            let n = self.b.ins().iconst(types::I64, plan.missing as i64);
            let at = match method_at {
                Some(a) => self.b.ins().iconst(ptr, a),
                None => self.slot_addr(start),
            };
            let r = self
                .call(h_inline_defaults as *const () as usize, &[at, dst, n], true)
                .expect("returns");
            self.branch_out(r, slow);
        }
        // Committed.
        if let Some([descr, owner]) = descr_at {
            let (dst, src) = (self.slot_addr(first), self.b.ins().iconst(ptr, descr));
            self.copy_value(dst, src);
            if !plan.store {
                let (dst, src) = (self.slot_addr(first + 2), self.b.ins().iconst(ptr, owner));
                self.copy_value(dst, src);
            }
        }
        if !nested {
            let e = self.b.ins().load(types::I64, FLAGS, sv, IS_ENTRIES);
            let e = self.b.ins().iadd_imm(e, 1);
            self.b.ins().store(FLAGS, e, sv, IS_ENTRIES);
            // (At a block's start only the state knows the last instruction.)
            if self.last_pc.is_none() {
                let l = self.b.ins().load(types::I64, FLAGS, self.st, S_LAST);
                let l = self.b.ins().ireduce(types::I32, l);
                self.b.ins().store(FLAGS, l, sv, IS_ROOT_LAST);
            }
        }
        for i in code.arg_count as usize + plan.kwonly..nlocals {
            let at = self.slot_addr(first + i);
            self.write_tag(at, self.tags.unbound);
        }
        // The arguments: each at its local's slot, or left where it lies
        // for a local the body never rebinds.
        let mut places: Vec<Place> = (0..nlocals).map(|i| Place::Stack(first + i)).collect();
        let mut values: Vec<Option<Item>> = vec![None; nlocals];
        let mut owned = vec![true; nlocals];
        let mut borrowed: Vec<(usize, Place)> = Vec::new();
        for (k, &item) in args.iter().enumerate() {
            let li = match &plan.kw_map {
                Some(map) => usize::from(map.slots[k + self_slot]),
                None => k + self_slot,
            };
            let home = first + li;
            let keep = !plan.stored[li];
            match item {
                Item::Mem(_) => {}
                Item::Local(j) if keep => {
                    places[li] = match self.inl.last() {
                        Some(f) => f.places[j as usize],
                        None => Place::Root(j),
                    };
                    // (A parent's unboxed parameter stays unboxed.)
                    values[li] = self.inline_value(j);
                    owned[li] = false;
                    borrowed.push((home, places[li]));
                }
                Item::Const(c) if keep => {
                    let v = &self.ext.objects[c as usize];
                    places[li] = Place::At(std::ptr::from_ref(v) as i64);
                    owned[li] = false;
                    borrowed.push((home, places[li]));
                    match *v {
                        Object::Int(x) => {
                            values[li] = Some(Item::Int(self.b.ins().iconst(types::I64, x)));
                        }
                        Object::Float(x) => {
                            values[li] = Some(Item::Float(self.b.ins().f64const(x)));
                        }
                        Object::Bool(x) => {
                            values[li] =
                                Some(Item::Bool(self.b.ins().iconst(types::I8, i64::from(x))));
                        }
                        _ => {}
                    }
                }
                Item::Int(_) | Item::Float(_) | Item::Bool(_) | Item::Dyn(..) if keep => {
                    self.materialize(item, home);
                    values[li] = Some(item);
                    owned[li] = false;
                }
                _ => self.materialize(item, home),
            }
        }
        if fixed_defaults {
            let defaults = &plan.func().defaults;
            let given = argc + self_slot;
            for (k, v) in defaults[defaults.len() - plan.missing..].iter().enumerate() {
                let li = given + k;
                let at = std::ptr::from_ref(v) as i64;
                if plan.stored[li] {
                    let dst = self.slot_addr(first + li);
                    let src = self.b.ins().iconst(ptr, at);
                    self.copy_value(dst, src);
                    continue;
                }
                places[li] = Place::At(at);
                owned[li] = false;
                borrowed.push((first + li, places[li]));
                match *v {
                    Object::Int(x) => {
                        values[li] = Some(Item::Int(self.b.ins().iconst(types::I64, x)));
                    }
                    Object::Float(x) => values[li] = Some(Item::Float(self.b.ins().f64const(x))),
                    Object::Bool(x) => {
                        values[li] = Some(Item::Bool(self.b.ins().iconst(types::I8, i64::from(x))));
                    }
                    _ => {}
                }
            }
        }
        site.borrowed = borrowed;
        self.inline_sites.push(site);

        let BodyEnds { ret, rest, .. } =
            self.run_body(plan, 0, site_at, start, base, method_at, places, values);
        if let Some(rest) = rest {
            self.inline_rest(rest, pc, site_at, start, join);
        }

        // The return: the locals released last to first and the callable, as
        // an activation's return releases them, the result in the callable's
        // slot.
        self.b.switch_to_block(ret);
        for (i, &own) in owned.iter().enumerate().rev() {
            if own && !(plan.ctor && i == 0) {
                let at = self.slot_addr(first + i);
                self.release_slot(at);
            }
        }
        let at = self.slot_addr(start);
        if method_at.is_none() {
            self.release_slot(at);
        }
        // (A constructor's result is its instance, whose reference the self
        // slot held; `__init__` returned `None`.)
        let src = self.slot_addr(if plan.ctor { first } else { base });
        self.vs.clear();
        if plan.store {
            // (A store leaves nothing: the setter's result goes.)
            self.release_slot(src);
            self.depth = start;
        } else {
            self.copy16(at, src);
            self.depth = start + 1;
        }
        self.set_last(pc);
        if method_at.is_none() || plan.store || owned.contains(&true) {
            self.check_released(pc + 1);
        }
        self.b.ins().jump(join, &[]);
    }

    /// [`Self::run_barred`], going to `slow` where it says so, unless a body
    /// before this one asked and no code has run since.
    fn runs_in_line(&mut self, slow: Block) {
        let known = self
            .proofs
            .iter()
            .find(|p| p.key == ProofKey::Run)
            .map(|p| p.var);
        let (Some(none), false) = (self.nothing, no_proofs()) else {
            let barred = self.run_barred();
            self.branch_out(barred, slow);
            return;
        };
        let fresh = known.is_none();
        let var = known.unwrap_or_else(|| self.new_proof(ProofKey::Run, 0, FieldKind::Split, none));
        let ok = self.b.create_block();
        if !fresh || self.hot || self.inlining() {
            let p = self.b.use_var(var);
            let check = self.b.create_block();
            self.b.ins().brif(p, ok, &[], check, &[]);
            self.b.set_cold_block(check);
            self.b.switch_to_block(check);
        }
        let barred = self.run_barred();
        self.branch_out(barred, slow);
        let yes = self.b.ins().iconst(self.ptr, 1);
        self.b.def_var(var, yes);
        self.b.ins().jump(ok, &[]);
        self.b.switch_to_block(ok);
    }

    /// Whether no body may run in line now, whatever its site's guards say:
    /// the loop generation moved, the switch takes no calls, or the ordinary
    /// call's `RecursionError` is due at this level.
    fn run_barred(&mut self) -> Value {
        let ptr = self.ptr;
        let gen_addr = self
            .b
            .ins()
            .iconst(ptr, crate::hot_gates::loop_gen_ptr() as i64);
        let g = self.b.ins().load(types::I64, FLAGS, gen_addr, 0);
        let snap = self.b.ins().load(types::I64, FLAGS, self.st, S_SNAP);
        let moved = self.b.ins().icmp(IntCC::NotEqual, g, snap);
        let sw = self.b.ins().load(ptr, FLAGS, self.st, S_SW);
        let calls_ok = self.b.ins().uload8(types::I32, FLAGS, sw, SW_CALLS_OK);
        let no_calls = self.b.ins().icmp_imm(IntCC::Equal, calls_ok, 0);
        // The ordinary call's `RecursionError` check, for every level.
        let dc = self.b.ins().load(ptr, FLAGS, self.st, S_DEPTH);
        let d = self.b.ins().load(types::I64, FLAGS, dc, 0);
        // (A level's bodies stand for those they hold: near the limit the
        // ordinary calls run, and count exactly.)
        let d = self.b.ins().iadd_imm(d, DEEPEST);
        let limit_at = self
            .b
            .ins()
            .iconst(ptr, crate::recursion::recursion_limit_ptr() as i64);
        let limit = self.b.ins().load(types::I64, FLAGS, limit_at, 0);
        let deep = self.b.ins().icmp(IntCC::SignedGreaterThan, d, limit);
        let bad = self.b.ins().bor(moved, no_calls);
        self.b.ins().bor(bad, deep)
    }

    /// Lower `plan`'s body from the instruction at `entry`, its guards and
    /// arguments done, going on in the caller's terms: the blocks it goes to
    /// from there, still to be filled.
    #[allow(clippy::too_many_arguments)]
    fn run_body(
        &mut self,
        plan: &'a Plan,
        entry: usize,
        site_at: i64,
        start: usize,
        base: usize,
        method_at: Option<i64>,
        places: Vec<Place>,
        values: Vec<Option<Item>>,
    ) -> BodyEnds {
        let ptr = self.ptr;
        let nested = self.inlining();
        let code: &'a CodeObject = &plan.code;
        let nlocals = plan.nlocals;
        // (Its own locals' slots held other values before.)
        for p in &places {
            if let Place::Stack(s) = *p {
                if s >= start {
                    self.end_proofs(Some(ProofKey::Slot(s)));
                }
            }
        }
        // The body, in the callee's terms.
        let ext = crate::code_vm_ext(code).expect("checked by the plan");
        self.held_codes.push(plan.code.clone());
        // (All of a site's bodies leave by the outermost's exit.)
        let exit_block = match self.inl.last() {
            Some(f) => f.exit_block,
            None => {
                let block = self.b.create_block();
                self.b.set_cold_block(block);
                self.b.append_block_param(block, types::I64);
                self.b.append_block_param(block, ptr);
                block
            }
        };
        let ret = self.b.create_block();
        let n = code.instructions.len();
        let gone = |pc: usize| plan.parts.as_ref().is_some_and(|p| p[pc] == Part::Gone);
        let blocks: Vec<Option<Block>> = plan
            .starts
            .iter()
            .enumerate()
            .map(|(pc, &s)| (s && !gone(pc)).then(|| self.b.create_block()))
            .collect();
        let entry = blocks[entry].expect("a body starts at its start");
        let saved = Saved {
            code: std::mem::replace(&mut self.code, code),
            ext: std::mem::replace(&mut self.ext, ext),
            nlocals: std::mem::replace(&mut self.nlocals, nlocals),
            depths: std::mem::replace(&mut self.depths, &plan.depths),
            field_slots: std::mem::replace(&mut self.field_slots, ext.alloc_field_sites(code)),
            maybe_unbound: std::mem::replace(
                &mut self.maybe_unbound,
                maybe_unbound_locals(code, nlocals),
            ),
            assigned: std::mem::replace(&mut self.assigned, assigned_locals(code, nlocals)),
            bound: std::mem::replace(&mut self.bound, vec![false; nlocals]),
            blocks: std::mem::replace(&mut self.blocks, blocks),
            never_ran: std::mem::replace(&mut self.never_ran, plan.never_ran.clone()),
            starts: std::mem::replace(&mut self.starts, plan.starts.clone()),
            range: std::mem::replace(&mut self.range, 0..n),
            plain_exits: std::mem::take(&mut self.plain_exits),
            vs: std::mem::take(&mut self.vs),
            depth: std::mem::replace(&mut self.depth, base),
            last_pc: self.last_pc.take(),
        };
        let mark = self.side_exits.len();
        self.inl.push(InlineFrame {
            plan,
            site: site_at,
            start,
            base,
            method_at,
            places,
            values,
            fields: Vec::new(),
            exit_block,
            left: None,
            ret,
            decided: None,
            rest: None,
            saved,
        });
        self.b.ins().jump(entry, &[]);
        for s in 0..n {
            if let Some(blk) = self.blocks[s] {
                self.lower_block(s, blk);
            }
        }
        while self.side_exits.len() > mark {
            let x = self.side_exits.pop().expect("checked");
            self.fill_side_exit(x);
        }
        // A helper's status.
        if let Some(block) = self.inl.last().expect("pushed above").left {
            self.b.switch_to_block(block);
            let r = self.b.block_params(block)[0];
            let at = self.b.ins().iconst(ptr, site_at);
            let r = self
                .call(h_inline_left as *const () as usize, &[self.st, at, r], true)
                .expect("returns");
            self.b.ins().return_(&[r]);
        }
        // Back in the caller's terms.
        let frame = self.inl.pop().expect("pushed above");
        let (decided, rest) = (frame.decided, frame.rest);
        let saved = frame.saved;
        self.code = saved.code;
        self.ext = saved.ext;
        self.nlocals = saved.nlocals;
        self.depths = saved.depths;
        self.field_slots = saved.field_slots;
        self.maybe_unbound = saved.maybe_unbound;
        self.assigned = saved.assigned;
        self.bound = saved.bound;
        self.blocks = saved.blocks;
        self.never_ran = saved.never_ran;
        self.starts = saved.starts;
        self.range = saved.range;
        self.plain_exits = saved.plain_exits;
        self.vs = saved.vs;
        self.depth = saved.depth;
        self.last_pc = saved.last_pc;

        // An exit.
        if !nested {
            self.b.switch_to_block(exit_block);
            let packed = self.b.block_params(exit_block)[0];
            let from = self.b.block_params(exit_block)[1];
            let r = self
                .call(
                    h_inline_exit as *const () as usize,
                    &[self.st, from, packed],
                    true,
                )
                .expect("returns");
            self.b.ins().return_(&[r]);
        }
        BodyEnds { ret, decided, rest }
    }

    /// Whether the block at `start` of the body being lowered is where its
    /// function's own code takes the call over: it's filled, then.
    pub(super) fn rest_block(&mut self, start: usize) -> bool {
        let Some(f) = self.inl.last() else {
            return false;
        };
        if f.plan.parts.as_ref().is_none_or(|p| p[start] != Part::Rest) {
            return false;
        }
        let rest = match f.rest {
            Some(rest) => rest,
            None => {
                let rest = self.b.create_block();
                self.b.append_block_param(rest, types::I64);
                self.inl.last_mut().expect("checked above").rest = Some(rest);
                rest
            }
        };
        let pc = self.b.ins().iconst(types::I64, start as i64);
        self.b.ins().jump(rest, &[pc.into()]);
        true
    }

    /// Fill `rest` (see `InlineFrame::rest`) for the body at `site_at` of the
    /// `CALL` at `pc`, its callable at `start`: the rest of the call by the
    /// function's own code, going on to `join` with the result in the
    /// callable's slot.
    fn inline_rest(&mut self, rest: Block, pc: usize, site_at: i64, start: usize, join: Block) {
        self.b.switch_to_block(rest);
        self.vs.clear();
        self.depth = start;
        let from = self.b.block_params(rest)[0];
        let site = self.b.ins().iconst(self.ptr, site_at);
        let call_at = match self.inl.last() {
            Some(f) => {
                // SAFETY: the open body's site, whose parents this lowering
                // holds.
                let call = Box::new(unsafe {
                    InlineCall::new(f.site as *const InlineSite, start, pc, 0, self.inl.len())
                });
                let at = std::ptr::from_ref::<InlineCall>(&call) as i64;
                self.inline_calls.push(call);
                at
            }
            None => 0,
        };
        let call_at = self.b.ins().iconst(self.ptr, call_at);
        let r = self
            .call(
                h_inline_rest as *const () as usize,
                &[self.st, site, call_at, from],
                true,
            )
            .expect("returns");
        let ran = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(r, other, &[], ran, &[]);
        self.b.switch_to_block(other);
        if self.inlining() {
            // (The frames were built, and the core loop goes on with them.)
            self.b.ins().return_(&[r]);
        } else {
            self.leave(r);
        }
        self.b.switch_to_block(ran);
        self.depth = start + 1;
        self.set_last(pc);
        self.check_released(pc + 1);
        self.b.ins().jump(join, &[]);
    }

    /// Whether a function a body's guards found by its class no longer runs
    /// the body's code (`__code__` was reassigned, which moves no version).
    fn code_swapped(&mut self, plan: &Plan, handle: u64) -> Value {
        let obj = borrowed_function(plan.func());
        // SAFETY: an `Object` is 16 bytes, its second word the payload.
        let word = unsafe { std::ptr::from_ref::<Object>(&obj).cast::<[u64; 2]>().read() }[1];
        let at = self.b.ins().iconst(self.ptr, word as i64);
        let current = self.b.ins().load(types::I64, FLAGS, at, plan.layout.code);
        let want = self.b.ins().iconst(types::I64, handle as i64);
        self.b.ins().icmp(IntCC::NotEqual, current, want)
    }

    /// Go to `slow` unless `recv`, at `at`, is an instance of the class at
    /// version `ver` and the site at `sv` is on. (A read or store of a field
    /// through the same local may have proved the first already.)
    fn class_guard(
        &mut self,
        l: &weavepy_jit::ObjLayout,
        recv: Item,
        at: Value,
        ver: u64,
        sv: Value,
        slow: Block,
    ) {
        let ptr = self.ptr;
        // (Only an outermost body's site is ever turned off.)
        if !self.inlining() {
            let key = self.b.ins().load(types::I64, FLAGS, sv, IS_KEY);
            let off = self.b.ins().icmp_imm(IntCC::Equal, key, 0);
            self.branch_out(off, slow);
        }
        let known = match recv {
            Item::Local(i) => self.proof_key(i).and_then(|k| {
                self.proofs
                    .iter()
                    .find(|p| p.key == k && p.ver == ver)
                    .map(|p| p.var)
            }),
            _ => None,
        };
        let done = self.b.create_block();
        if let Some(var) = known {
            let p = self.b.use_var(var);
            let check = self.b.create_block();
            self.b.ins().brif(p, done, &[], check, &[]);
            self.b.switch_to_block(check);
        }
        let tag = self.tag_at(at);
        let not_inst = self
            .b
            .ins()
            .icmp_imm(IntCC::NotEqual, tag, i64::from(self.tags.instance));
        self.branch_out(not_inst, slow);
        let inst = self.b.ins().load(ptr, FLAGS, at, 8);
        let cls = self.b.ins().load(ptr, FLAGS, inst, l.inst_class);
        let now = self
            .b
            .ins()
            .load(types::I64, FLAGS, cls, l.type_attr_version);
        let want = self.b.ins().iconst(types::I64, ver as i64);
        let other = self.b.ins().icmp(IntCC::NotEqual, now, want);
        self.branch_out(other, slow);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// The guards of a `property` getter: the receiver an instance of the
    /// class at the site's version, whose property holds the getter still.
    fn getter_guards(&mut self, plan: &Plan, recv: Item, sv: Value, slow: Block) -> (Value, Value) {
        let l = *self.layout.expect("checked by the caller");
        let ptr = self.ptr;
        let at = self
            .operand_addr(recv)
            .expect("checked by the caller: a local or on the stack");
        let (ver, cell) = plan.getter.expect("checked by the caller");
        self.class_guard(&l, recv, at, ver, sv, slow);
        // (The class holds the property under this version.)
        let obj = borrowed_function(plan.func());
        // SAFETY: an `Object` is 16 bytes, its second word the payload.
        let word = unsafe { std::ptr::from_ref::<Object>(&obj).cast::<[u64; 2]>().read() }[1];
        let at = self.b.ins().iconst(ptr, cell);
        let current = self.b.ins().load(types::I64, FLAGS, at, 8);
        let wrong = self.b.ins().icmp_imm(IntCC::NotEqual, current, word as i64);
        let no = self.b.ins().iconst(types::I8, 0);
        (no, wrong)
    }

    /// The guards of a Python descriptor's method: the receiver an instance
    /// of the class at the site's version, which holds the descriptor (at
    /// `descr`), itself an instance of a class still at its own.
    fn descr_guards(
        &mut self,
        recv: Item,
        d: &crate::DescrSeen,
        descr: i64,
        sv: Value,
        slow: Block,
    ) {
        let l = *self.layout.expect("checked by the caller");
        let ptr = self.ptr;
        let at = self
            .operand_addr(recv)
            .expect("checked by the caller: a local or on the stack");
        self.class_guard(&l, recv, at, d.ver, sv, slow);
        let at = self.b.ins().iconst(ptr, descr);
        let inst = self.b.ins().load(ptr, FLAGS, at, 8);
        let cls = self.b.ins().load(ptr, FLAGS, inst, l.inst_class);
        let now = self
            .b
            .ins()
            .load(types::I64, FLAGS, cls, l.type_attr_version);
        let want = self.b.ins().iconst(types::I64, d.dver as i64);
        let other = self.b.ins().icmp(IntCC::NotEqual, now, want);
        self.branch_out(other, slow);
    }

    /// `LOAD_ATTR` at `pc` of the `property` getter `plans` lowers in line:
    /// its guards and body, with the instruction's other shapes for anything
    /// the guards don't take. The result on the stack where the receiver was.
    pub(super) fn inline_getter(&mut self, pc: usize, arg: u32, plans: &'a [Plan]) -> bool {
        let top = self.vs.last().copied();
        if self.layout.is_none() || !matches!(top, None | Some(Item::Local(_) | Item::Mem(_))) {
            if self.inlining() {
                self.exit(INTERP, pc);
                return false;
            }
            return self.load_attr_plain(pc, arg);
        }
        let before = self.b.func.dfg.num_insts();
        let nested = self.inlining();
        let recv = self.pop();
        self.flush();
        let start = self.depth;
        let call_last = self.last_pc;
        let join = self.b.create_block();
        let slow = self.b.create_block();
        // (A descriptor's `__get__` takes the descriptor before the receiver
        // and the class after it: see `Self::inline_body`.)
        let descr = plans[0].descr.is_some();
        let moves: &[(usize, usize)] = match recv {
            Item::Mem(at) if descr => &[(at, start + 1)],
            _ => &[],
        };
        self.move_slots(moves, false);
        let args = match recv {
            Item::Mem(_) if descr => [start, start + 1, start + 2].map(Item::Mem),
            _ => [Item::Mem(start), recv, Item::Mem(start + 2)],
        };
        let args = if descr { &args[..] } else { &[recv] };
        self.inline_body(pc, &plans[0], args, start, slow, join, None);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.move_slots(moves, true);
        self.vs = vec![recv];
        self.depth = start + 1;
        self.last_pc = call_last;
        if nested {
            self.exit(INTERP, pc);
        } else if self.load_attr_plain(pc, arg) {
            self.flush();
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
        true
    }

    /// The operands of a `STORE_ATTR` lowered in line, the ones on the
    /// stack moved to its setter's locals' slots (the receiver's at
    /// `start`, the value's above it), or with `back`, to where they were.
    fn setter_slots(&mut self, start: usize, recv: Item, value: Item, back: bool) {
        match (recv, value) {
            (Item::Mem(r), Item::Mem(v)) if r != start || v != start + 1 => {
                let (a, b) = (self.slot_addr(r), self.slot_addr(v));
                let (a0, a1) = (
                    self.b.ins().load(types::I64, FLAGS, a, 0),
                    self.b.ins().load(types::I64, FLAGS, a, 8),
                );
                self.copy16(a, b);
                self.b.ins().store(FLAGS, a0, b, 0);
                self.b.ins().store(FLAGS, a1, b, 8);
            }
            (Item::Mem(r), _) if r != start => {
                let (from, to) = if back { (start, r) } else { (r, start) };
                let (src, dst) = (self.slot_addr(from), self.slot_addr(to));
                self.copy16(dst, src);
            }
            (_, Item::Mem(v)) if v != start + 1 && !matches!(recv, Item::Mem(_)) => {
                let (from, to) = if back { (start + 1, v) } else { (v, start + 1) };
                let (src, dst) = (self.slot_addr(from), self.slot_addr(to));
                self.copy16(dst, src);
            }
            _ => {}
        }
    }

    /// `STORE_ATTR` at `pc` (with `fused`, of the local the `LOAD_FAST`
    /// before it loads) through the `property` setter `plans` lowers in
    /// line: its guards and body, with the instruction's other shapes for
    /// anything the guards don't take. Nothing is left on the stack.
    pub(super) fn inline_setter(&mut self, pc: usize, fused: bool, plans: &'a [Plan]) {
        let before = self.b.func.dfg.num_insts();
        let nested = self.inlining();
        let recv = if fused {
            Item::Local(self.code.instructions[pc - 1].arg)
        } else {
            self.pop()
        };
        let value = self.pop();
        self.flush();
        let start = self.depth;
        let call_last = self.last_pc;
        let at_home = |item: Item, home: usize| match item {
            Item::Mem(_) => Item::Mem(home),
            other => other,
        };
        // (A descriptor's `__set__` takes the descriptor first: see
        // `Self::inline_body`.)
        let descr = plans[0].descr.is_some();
        let mut moves = Vec::new();
        if descr {
            for (item, home) in [(recv, start + 1), (value, start + 2)] {
                match item {
                    Item::Mem(at) if at != home => moves.push((at, home)),
                    _ => {}
                }
            }
            self.move_slots(&moves, false);
        } else {
            self.setter_slots(start, recv, value, false);
        }
        let args = if descr {
            vec![
                Item::Mem(start),
                at_home(recv, start + 1),
                at_home(value, start + 2),
            ]
        } else {
            vec![at_home(recv, start), at_home(value, start + 1)]
        };
        let join = self.b.create_block();
        let slow = self.b.create_block();
        self.inline_body(pc, &plans[0], &args, start, slow, join, None);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        if descr {
            self.move_slots(&moves, true);
        } else {
            self.setter_slots(start, recv, value, true);
        }
        self.last_pc = call_last;
        if fused {
            self.vs = vec![value];
            self.depth = start + 1;
            if nested {
                self.exit(INTERP, pc - 1);
            } else {
                self.store_attr_plain(pc - 1);
            }
        } else {
            self.vs = vec![value, recv];
            self.depth = start + 2;
            if nested {
                self.exit(INTERP, pc);
            } else {
                self.stack_store_attr_plain(pc);
            }
        }
        if !nested {
            self.flush();
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start;
        self.set_last(pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
    }

    /// The guards of a `BINARY_OP`'s method: the left operand an instance of
    /// a class at the site's version, the right as the site saw it (a
    /// mismatch of either kind goes to `slow`). The values to test: the
    /// version compared, and a value false.
    fn dunder_guards(
        &mut self,
        d: Dunder,
        args: &[Item],
        sv: Value,
        slow: Block,
    ) -> (Value, Value) {
        let l = *self.layout.expect("checked by the caller");
        let ptr = self.ptr;
        let Some(a_at) = self.operand_addr(args[0]) else {
            self.b.ins().jump(slow, &[]);
            let dead = self.b.create_block();
            self.b.switch_to_block(dead);
            let f = self.b.ins().iconst(types::I8, 0);
            return (f, f);
        };
        self.class_guard(&l, args[0], a_at, d.ver, sv, slow);
        let other = self.b.ins().iconst(types::I8, 0);
        // (A subscript's key, an item or a stored value: anything.)
        if d.any_right() {
            return (other, other);
        }
        let wrong = match (d.right, args[1]) {
            (Some(t), Item::Bool(_)) => self
                .b
                .ins()
                .iconst(types::I8, i64::from(t != self.tags.boolean)),
            (Some(t), Item::Int(_)) => self
                .b
                .ins()
                .iconst(types::I8, i64::from(t != self.tags.int)),
            (Some(t), Item::Float(_)) => self
                .b
                .ins()
                .iconst(types::I8, i64::from(t != self.tags.float)),
            (Some(t), Item::Const(k)) => {
                let same = self.ext.objects[k as usize].tag() == t;
                self.b.ins().iconst(types::I8, i64::from(!same))
            }
            (right, item) => {
                let Some(b_at) = self.operand_addr(item) else {
                    self.b.ins().jump(slow, &[]);
                    let dead = self.b.create_block();
                    self.b.switch_to_block(dead);
                    let f = self.b.ins().iconst(types::I8, 0);
                    return (f, f);
                };
                let btag = self.tag_at(b_at);
                match right {
                    Some(t) => self.b.ins().icmp_imm(IntCC::NotEqual, btag, i64::from(t)),
                    None => {
                        let not_inst = self.b.ins().icmp_imm(
                            IntCC::NotEqual,
                            btag,
                            i64::from(self.tags.instance),
                        );
                        self.branch_out(not_inst, slow);
                        let binst = self.b.ins().load(ptr, FLAGS, b_at, 8);
                        let bcls = self.b.ins().load(ptr, FLAGS, binst, l.inst_class);
                        let inst = self.b.ins().load(ptr, FLAGS, a_at, 8);
                        let cls = self.b.ins().load(ptr, FLAGS, inst, l.inst_class);
                        self.b.ins().icmp(IntCC::NotEqual, bcls, cls)
                    }
                }
            }
        };
        (other, wrong)
    }

    /// The address of an operand that's a local or on the stack.
    fn operand_addr(&mut self, item: Item) -> Option<Value> {
        match item {
            Item::Local(i) => Some(self.local_addr(i)),
            Item::Mem(s) => Some(self.slot_addr(s)),
            _ => None,
        }
    }

    /// `BINARY_OP` at `pc` of the Python method `plans` lowers in line: its
    /// guards and body, with the instruction's other shapes for anything
    /// the guards don't take. The result on the stack where the left
    /// operand was.
    pub(super) fn inline_binop(&mut self, pc: usize, arg: u32, plans: &'a [Plan]) -> bool {
        // (A reflected method takes the operands the other way around.)
        if plans[0].dunder.is_some_and(|d| d.op == DunderOp::Reflected) {
            return self.inline_operator(pc, plans, &[1, 0], 1, false, |s| s.binary_plain(pc, arg));
        }
        let before = self.b.func.dfg.num_insts();
        let nested = self.inlining();
        let bi = self.pop();
        let ai = self.pop();
        let args = [ai, bi];
        self.flush();
        let start = self.depth;
        let call_last = self.last_pc;
        let join = self.b.create_block();
        let slow = self.b.create_block();
        self.inline_body(pc, &plans[0], &args, start, slow, join, None);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.vs = args.to_vec();
        self.depth = start + 2;
        self.last_pc = call_last;
        if nested {
            self.exit(INTERP, pc);
        } else if self.binary_plain(pc, arg) {
            self.flush();
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
        true
    }

    /// Move stack slots to other slots, all at once (each pair a source
    /// and its destination; with `back`, the other way).
    fn move_slots(&mut self, moves: &[(usize, usize)], back: bool) {
        let loaded: Vec<(Value, Value, usize)> = moves
            .iter()
            .map(|&(from, to)| {
                let (from, to) = if back { (to, from) } else { (from, to) };
                let at = self.slot_addr(from);
                (
                    self.b.ins().load(types::I64, FLAGS, at, 0),
                    self.b.ins().load(types::I64, FLAGS, at, 8),
                    to,
                )
            })
            .collect();
        for (w0, w1, to) in loaded {
            let at = self.slot_addr(to);
            self.b.ins().store(FLAGS, w0, at, 0);
            self.b.ins().store(FLAGS, w1, at, 8);
        }
    }

    /// The operator instruction at `pc`, whose `n` operands are on the
    /// stack, through the Python method `plans` lowers in line (as
    /// [`Self::inline_binop`] lowers a `BINARY_OP`'s): the method's `k`th
    /// argument is the operand `order[k]` slots above the lowest, its
    /// guards and body come first, and `plain` lowers the instruction's
    /// other shapes for anything the guards don't take. The instruction
    /// leaves `left` values (a result, which with `flip` is a `bool` to
    /// invert: `not in`).
    fn inline_operator(
        &mut self,
        pc: usize,
        plans: &'a [Plan],
        order: &[usize],
        left: usize,
        flip: bool,
        plain: impl FnOnce(&mut Self) -> bool,
    ) -> bool {
        let before = self.b.func.dfg.num_insts();
        let nested = self.inlining();
        let n = order.len();
        let mut items: Vec<Item> = (0..n).map(|_| self.pop()).collect();
        items.reverse();
        self.flush();
        let start = self.depth;
        let call_last = self.last_pc;
        // The operands on the stack go to their parameters' slots.
        let moves: Vec<(usize, usize)> = order
            .iter()
            .enumerate()
            .filter_map(|(k, &i)| match items[i] {
                Item::Mem(at) if at != start + k => Some((at, start + k)),
                _ => None,
            })
            .collect();
        self.move_slots(&moves, false);
        let args: Vec<Item> = order
            .iter()
            .enumerate()
            .map(|(k, &i)| match items[i] {
                Item::Mem(_) => Item::Mem(start + k),
                other => other,
            })
            .collect();
        let join = self.b.create_block();
        let slow = self.b.create_block();
        let done = self.b.create_block();
        self.inline_body(pc, &plans[0], &args, start, slow, done, None);
        self.b.switch_to_block(done);
        if flip {
            // (The body's answer is a `bool`: see `Self::inline_return`.)
            let at = self.slot_addr(start);
            let v = self.b.ins().uload8(types::I32, FLAGS, at, 1);
            let v = self.b.ins().bxor_imm(v, 1);
            self.b.ins().istore8(FLAGS, v, at, 1);
        }
        self.b.ins().jump(join, &[]);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.move_slots(&moves, true);
        self.vs = items;
        self.depth = start + n;
        self.last_pc = call_last;
        if nested {
            self.exit(INTERP, pc);
        } else if plain(self) {
            self.flush();
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + left;
        self.set_last(pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
        true
    }

    /// `COMPARE_OP` at `pc` through the comparison method `plans` lowers
    /// in line: its answer, a `bool`, on the stack.
    pub(super) fn inline_compare(&mut self, pc: usize, arg: u32, plans: &'a [Plan]) -> bool {
        self.inline_operator(pc, plans, &[0, 1], 1, false, |s| s.compare_plain(pc, arg))
    }

    /// `CONTAINS_OP` at `pc` through the `__contains__` `plans` lowers in
    /// line, called as `f(container, item)`.
    pub(super) fn inline_contains(&mut self, pc: usize, arg: u32, plans: &'a [Plan]) -> bool {
        self.inline_operator(pc, plans, &[1, 0], 1, arg == 1, |s| {
            s.contains_plain(pc, arg)
        })
    }

    /// `STORE_SUBSCR` at `pc` through the `__setitem__` `plans` lowers in
    /// line, called as `f(container, key, value)`: nothing is left.
    pub(super) fn inline_setitem(&mut self, pc: usize, plans: &'a [Plan]) -> bool {
        self.inline_operator(pc, plans, &[1, 2, 0], 0, false, |s| {
            s.store_subscr_ref(pc) || s.container(pc)
        })
    }

    /// `UNARY_OP` at `pc` through the operator method `plans` lowers in
    /// line.
    pub(super) fn inline_unary(&mut self, pc: usize, arg: u32, plans: &'a [Plan]) -> bool {
        self.inline_operator(pc, plans, &[0], 1, false, |s| s.unary_plain(pc, arg))
    }

    /// `BINARY_SUBSCR` at `pc` of the Python `__getitem__` `plans` lowers
    /// in line, as [`Self::inline_binop`] lowers an operator method: the
    /// container's guard and the body, with the instruction's other shapes
    /// for anything the guard doesn't take.
    pub(super) fn inline_subscr(&mut self, pc: usize, plans: &'a [Plan]) -> bool {
        let before = self.b.func.dfg.num_insts();
        let nested = self.inlining();
        let ki = self.pop();
        let ci = self.pop();
        let args = [ci, ki];
        self.flush();
        let start = self.depth;
        let call_last = self.last_pc;
        let join = self.b.create_block();
        let slow = self.b.create_block();
        self.inline_body(pc, &plans[0], &args, start, slow, join, None);
        self.b.switch_to_block(slow);
        self.b.set_cold_block(slow);
        self.vs = args.to_vec();
        self.depth = start + 2;
        self.last_pc = call_last;
        // (The method called directly, as the site's ordinary lowering
        // calls it, when the guard fails: a class whose version moves.)
        if nested {
            self.exit(INTERP, pc);
        } else if self.subscr_ref(pc) || self.container(pc) {
            self.flush();
            self.b.ins().jump(join, &[]);
        }
        self.b.switch_to_block(join);
        self.vs.clear();
        self.depth = start + 1;
        self.set_last(pc);
        if !nested {
            self.inline_ir += self.b.func.dfg.num_insts() - before;
        }
        true
    }

    /// The address of the running inlined body's function's `Object`.
    pub(super) fn inline_callable(&mut self) -> Value {
        let f = self.inl.last().expect("in an inlined body");
        match (f.method_at, f.start) {
            (Some(at), _) => self.b.ins().iconst(self.ptr, at),
            (None, start) => self.slot_addr(start),
        }
    }

    /// Release the value at `at`, whose finalizers wait for the next check.
    fn release_slot(&mut self, at: Value) {
        let tag = self.tag_at(at);
        let scalar = self.is_scalar(tag);
        let heap = self.b.create_block();
        let done = self.b.create_block();
        self.b.ins().brif(scalar, done, &[], heap, &[]);
        self.b.switch_to_block(heap);
        let last = self.b.create_block();
        // (Another owner keeping it, a plain decrement.)
        if !cfg!(debug_assertions) {
            let word = self.b.ins().load(self.ptr, FLAGS, at, 8);
            let gates = self
                .b
                .ins()
                .iconst(self.ptr, crate::sync::release_gates_ptr() as i64);
            let gates = self.b.ins().uload32(FLAGS, gates, 0);
            let n = self.b.ins().load(types::I64, FLAGS, word, 0);
            let one = self.b.ins().icmp_imm(IntCC::SignedLessThanOrEqual, n, 1);
            let held = self.b.ins().bor(one, gates);
            self.branch_out(held, last);
            let n = self.b.ins().iadd_imm(n, -1);
            self.b.ins().store(FLAGS, n, word, 0);
            self.b.ins().jump(done, &[]);
        } else {
            self.b.ins().jump(last, &[]);
        }
        self.b.switch_to_block(last);
        self.call(h_release as *const () as usize, &[at], false);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// Where a helper's status goes in the body being lowered (see
    /// `Lower::leave_block`).
    pub(super) fn inline_left_block(&mut self) -> Block {
        if let Some(block) = self.inl.last().expect("in an inlined body").left {
            return block;
        }
        let block = self.b.create_block();
        self.b.set_cold_block(block);
        self.b.append_block_param(block, types::I32);
        self.inl.last_mut().expect("in an inlined body").left = Some(block);
        block
    }

    /// `Lower::exit` in an inlined body: the virtual stack written out, and
    /// on to the body's exit (see [`h_inline_exit`]).
    pub(super) fn inline_exit(&mut self, status: u32, pc: usize) {
        self.flush();
        let f = self.inl.last().expect("in an inlined body");
        let (depth, site, block) = (self.depth - f.base, f.site, f.exit_block);
        debug_assert!(depth < 1 << EXIT_PC_SHIFT);
        // (Where a block started, the last instruction isn't known here,
        // and only a tracer's line events, which aren't on, would ask.)
        let last = self.last_pc.unwrap_or(pc.saturating_sub(1));
        let packed = depth as i64
            | (pc as i64) << EXIT_PC_SHIFT
            | (last as i64) << EXIT_LAST_SHIFT
            | i64::from(status) << EXIT_STATUS_SHIFT;
        let v = self.b.ins().iconst(types::I64, packed);
        let s = self.b.ins().iconst(self.ptr, site);
        self.b.ins().jump(block, &[v.into(), s.into()]);
    }

    /// `RETURN_VALUE` in an inlined body: the value on the callee's stack,
    /// on to its return.
    pub(super) fn inline_return(&mut self, pc: usize) -> bool {
        let f = self.inl.last().expect("in an inlined body");
        let (base, ret, dunder) = (f.base, f.ret, f.plan.dunder.map(|d| d.op));
        if self.depth != base + 1 {
            self.exit(INTERP, pc);
            return false;
        }
        if self.inl.last().is_some_and(|f| f.plan.genexp.is_some()) {
            return self.genexp_return(ret);
        }
        // A local of the body's own moves out: nothing reads it again.
        if let (Some(&Item::Local(i)), None) = (self.vs.last(), dunder) {
            let f = self.inl.last().expect("in an inlined body");
            if let Some(&Place::Stack(s)) = f.places.get(i as usize) {
                if s >= f.start && s < f.base {
                    self.pop();
                    let (dst, src) = (self.slot_addr(base), self.slot_addr(s));
                    self.copy16(dst, src);
                    self.write_tag(src, self.tags.unbound);
                    self.push(Item::Mem(base));
                }
            }
        }
        self.flush();
        // A comparison's or a membership test's answer that isn't a `bool`
        // (`NotImplemented` among them) is the core loop's to settle: the
        // activation's return runs the rest of the protocol.
        if matches!(dunder, Some(DunderOp::Compare | DunderOp::Contains)) {
            let at = self.slot_addr(base);
            let tag = self.tag_at(at);
            let other = self
                .b
                .ins()
                .icmp_imm(IntCC::NotEqual, tag, i64::from(self.tags.boolean));
            let out = self.exit_with(pc, &[], INTERP);
            self.branch_out(other, out);
        }
        // An operator method's `NotImplemented` is the core loop's: the
        // activation's return runs the operator's protocol.
        if matches!(
            dunder,
            Some(DunderOp::Binary | DunderOp::Reflected | DunderOp::Subscr)
        ) {
            let ni = crate::vm_singletons::not_implemented();
            // SAFETY: an `Object` is 16 bytes, its second word the payload.
            let word = unsafe { std::ptr::from_ref(&ni).cast::<[u64; 2]>().read() }[1];
            let at = self.slot_addr(base);
            let tag = self.tag_at(at);
            let w = self.b.ins().load(types::I64, FLAGS, at, 8);
            let same_tag = self
                .b
                .ins()
                .icmp_imm(IntCC::Equal, tag, i64::from(ni.tag()));
            let same_word = self.b.ins().icmp_imm(IntCC::Equal, w, word as i64);
            let is_ni = self.b.ins().band(same_tag, same_word);
            let out = self.exit_with(pc, &[], INTERP);
            self.branch_out(is_ni, out);
        }
        self.b.ins().jump(ret, &[]);
        false
    }

    /// `LOAD_GLOBAL` in an inlined body: as `Lower::load_global`, with the
    /// namespaces the callee's function holds (no frame carries them), and
    /// no fused shapes.
    pub(super) fn inline_load_global(&mut self, pc: usize) -> bool {
        if self.global_attr_ahead(pc) {
            self.load_global_attr(pc);
            return true;
        }
        let slot = self.depth;
        let cache: Box<GlobalCache> = Box::new(GlobalCache {
            code: std::ptr::from_ref(self.code) as u64,
            ext: std::ptr::from_ref(self.ext) as u64,
            pc: pc as u32,
            len: slot as u64,
            last: self.last_pc.map_or(NO_LAST, |l| l as u32),
            ..GlobalCache::default()
        });
        let c = self
            .b
            .ins()
            .iconst(self.ptr, std::ptr::from_ref::<GlobalCache>(&cache) as i64);
        self.global_caches.push(cache);
        let callee = self.inline_callable();
        // `Cls.CONST`: the constant the attribute site's stamp holds, in one
        // call; the global's value, and the attribute read below, when the
        // stamp doesn't hold for it.
        let attr = pc + 1;
        if self.code.instructions.get(attr).map(|i| i.op) == Some(OpCode::LoadAttr)
            && !self.starts.get(attr).copied().unwrap_or(true)
            && self.ext.stamp_slot(attr).is_some()
            && !crate::property_site(self.ext, attr)
            && self.plan_at(attr).is_none()
        {
            // (The code's site table never moves once allocated.)
            if let (Some(cache), Some(s)) =
                (self.global_caches.last_mut(), self.ext.stamp_slot(attr))
            {
                cache.attr_slot = std::ptr::from_ref(s) as u64;
            }
            let r = self
                .call(
                    h_inline_global_attr as *const () as usize,
                    &[self.st, callee, c],
                    true,
                )
                .expect("returns");
            let pending = self.b.ins().icmp_imm(IntCC::Equal, r, 1);
            let read = self.b.create_block();
            let fused = self.b.create_block();
            let done = self.b.create_block();
            self.b.ins().brif(pending, read, &[], fused, &[]);
            self.b.set_cold_block(read);
            self.b.switch_to_block(fused);
            let (vs, depth) = (self.vs.clone(), self.depth);
            self.after_helper(r);
            self.push(Item::Mem(slot));
            self.set_last(attr);
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(read);
            self.vs = vs;
            self.depth = depth;
            self.load_attr_shared(attr, Item::Mem(slot));
            self.b.ins().jump(done, &[]);
            self.b.switch_to_block(done);
            self.skip_to = Some(attr);
            return true;
        }
        let r = self
            .call(
                h_inline_global as *const () as usize,
                &[self.st, callee, c],
                true,
            )
            .expect("returns");
        self.after_helper(r);
        self.push(Item::Mem(slot));
        self.set_last(pc);
        true
    }

    /// `LOAD_DEREF` in an inlined body: the cell its function's closure
    /// holds, in line where the layouts are known, else through
    /// [`h_inline_deref`].
    pub(super) fn inline_load_deref(&mut self, pc: usize, i: u32) -> bool {
        if let Some(cell) = self.genexp_cell(i) {
            self.load_cell(pc, cell);
            return true;
        }
        if !self.code.cellvars.is_empty() {
            // (See `opening_tests`.)
            let slot = own_cell_parameter(self.code, self.ext, i);
            return self.load_fast(pc, slot.expect("checked by the plan"));
        }
        let s = self.depth;
        let dst = self.slot_addr(s);
        let callee = self.inline_callable();
        let done = self.b.create_block();
        if let (Some(cl), Some(f)) = (self.tags.cell_layout, self.inl.last()) {
            let layout = f.plan.layout;
            let slow = self.b.create_block();
            // (The guards found a function there. Its closure is a tuple or
            // `None`, whatever code it was given.)
            let func = self.b.ins().load(self.ptr, FLAGS, callee, 8);
            let closure = self.b.ins().iadd_imm(func, i64::from(layout.closure));
            let tag = self.tag_at(closure);
            let none = self
                .b
                .ins()
                .icmp_imm(IntCC::Equal, tag, i64::from(self.tags.none));
            self.branch_out(none, slow);
            let cells = self.b.ins().load(self.ptr, FLAGS, closure, 8);
            let len = self.b.ins().load(types::I64, FLAGS, cells, cl.len);
            let outside = self
                .b
                .ins()
                .icmp_imm(IntCC::UnsignedLessThanOrEqual, len, i64::from(i));
            self.branch_out(outside, slow);
            let item = self
                .b
                .ins()
                .iadd_imm(cells, i64::from(cl.first) - 8 + 16 * i64::from(i));
            let tag = self.tag_at(item);
            let other = self
                .b
                .ins()
                .icmp_imm(IntCC::NotEqual, tag, i64::from(self.tags.cell));
            self.branch_out(other, slow);
            let cell = self.b.ins().load(self.ptr, FLAGS, item, 8);
            self.cell_value(cl, cell, dst, slow);
            self.b.ins().jump(done, &[]);
            self.b.set_cold_block(slow);
            self.b.switch_to_block(slow);
        }
        let iv = self.b.ins().iconst(types::I64, i64::from(i));
        let r = self
            .call(
                h_inline_deref as *const () as usize,
                &[callee, iv, dst],
                true,
            )
            .expect("returns");
        let out = self.exit_with(pc, &[], INTERP);
        self.branch_out(r, out);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
        self.push(Item::Mem(s));
        true
    }

    /// `CALL` in an inlined body of the builtin type `cls`: its constructor
    /// through [`h_inline_type`], or the body leaves.
    fn inline_type_call(
        &mut self,
        pc: usize,
        argc: usize,
        cls: Rc<crate::types::TypeObject>,
    ) -> bool {
        self.flush();
        let site = Box::new(super::TypeSite::of(cls, argc, 0));
        let at = self.b.ins().iconst(
            self.ptr,
            std::ptr::from_ref::<super::TypeSite>(&site) as i64,
        );
        self.type_sites.push(site);
        let start = self.slot_addr(self.depth - argc - 2);
        let r = self
            .call(
                h_inline_type as *const () as usize,
                &[self.st, start, at],
                true,
            )
            .expect("returns");
        let out = self.exit_with(pc, &[], INTERP);
        self.branch_out(r, out);
        self.depth -= argc + 1;
        self.set_last(pc);
        self.check_released(pc + 1);
        true
    }

    /// `CALL` in an inlined body of what isn't lowered in line: a builtin
    /// the site settled on that runs no Python code through
    /// [`h_inline_builtin`], the result in place; anything else leaves
    /// for the core loop here.
    pub(super) fn inline_builtin_call(&mut self, pc: usize, argc: usize) -> bool {
        use crate::LeafKind;
        let Some((f, Some(kind), via_call)) = crate::call_site_builtin(self.ext, pc) else {
            return match type_in_line(self.ext, pc) {
                Some(cls) => self.inline_type_call(pc, argc, cls),
                None => self.inline_python_call(pc, argc),
            };
        };
        let (kernel, recv_tag) = if kind == LeafKind::Opaque {
            (None, 0)
        } else {
            (1..=4)
                .find_map(|t| kernel_for(t, kind, argc).map(|kn| (Some(kn), t)))
                .map_or((None, 0), |(kn, t)| {
                    let tag = match t {
                        1 => self.tags.list,
                        2 => self.tags.dict,
                        3 => self.tags.set,
                        _ => self.tags.str,
                    };
                    (kn, tag)
                })
        };
        if kernel.is_none() && !kind.runs_in_core() {
            return self.inline_python_call(pc, argc);
        }
        // (A result that only meets a truth or `None` test takes the
        // builtin's twin, as `builtin_site` settles it.)
        let kind = match kind {
            LeafKind::Fast(_) if kernel.is_none() && self.result_only_tested(pc) => {
                crate::leaf_builtins::truth_twin(&f).map_or(kind, LeafKind::Fast)
            }
            _ => kind,
        };
        self.flush();
        let site = Box::new(BuiltinSite {
            f: Rc::as_ptr(&f),
            ext: None,
            argc,
            kind: Some(kind),
            kernel,
            recv_tag,
            via_call,
            // (An inlined body's declined call leaves through its caller's
            // paths.)
            lane: None,
            direct: 0,
            method_first: std::sync::atomic::AtomicU8::new(0),
        });
        self.held.push(f);
        let at = self
            .b
            .ins()
            .iconst(self.ptr, std::ptr::from_ref::<BuiltinSite>(&site) as i64);
        self.builtin_sites.push(site);
        let quick = match argc {
            2 | 3 if kernel.is_none() => self.quick_in_line(pc, argc),
            _ => None,
        };
        let pcv = self.b.ins().iconst(types::I64, pc as i64);
        let len = self.b.ins().iconst(types::I64, self.depth as i64);
        let r = self
            .call(
                h_inline_builtin as *const () as usize,
                &[self.st, pcv, len, at],
                true,
            )
            .expect("returns");
        let ran = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(r, other, &[], ran, &[]);
        self.b.switch_to_block(other);
        let raised = self.b.ins().icmp_imm(IntCC::Equal, r, i64::from(RAISED));
        let raise_b = self.b.create_block();
        let declined = self.b.create_block();
        self.b.ins().brif(raised, raise_b, &[], declined, &[]);
        // Raised: the operands gone, the error with the state.
        self.b.switch_to_block(raise_b);
        let (vs, depth, last) = (std::mem::take(&mut self.vs), self.depth, self.last_pc);
        self.depth = depth - argc - 2;
        self.set_last(pc);
        self.exit(RAISED, pc + 1);
        self.vs = vs;
        self.depth = depth;
        self.last_pc = last;
        self.b.switch_to_block(declined);
        self.exit(INTERP, pc);
        if let Some(joined) = quick {
            // (Its parameter is always `0`: the answer is in place.)
            self.b.switch_to_block(joined);
            self.b.ins().jump(ran, &[]);
        }
        self.b.switch_to_block(ran);
        self.depth -= argc + 1;
        self.set_last(pc);
        self.check_released(pc + 1);
        true
    }
}

/// Where a class keeps [`crate::types::TypeObject::bind_version`], from
/// its pointer (measured as `layout`'s `type_attr_version` is): what a
/// [`MethodCache`] is keyed by.
pub(super) fn type_bind_version(l: &weavepy_jit::ObjLayout) -> i32 {
    use crate::types::TypeObject;
    let base =
        l.type_attr_version as isize - std::mem::offset_of!(TypeObject, attr_version) as isize;
    (base + std::mem::offset_of!(TypeObject, bind_version) as isize) as i32
}

/// Where an instance keeps [`crate::types::PyInstance::native`]'s pointer,
/// from its payload pointer (measured as `layout`'s `inst_c_body` is).
fn inst_native(l: &weavepy_jit::ObjLayout) -> i32 {
    use crate::types::PyInstance;
    const { assert!(std::mem::size_of::<crate::sync::OnceBox<Object>>() == 8) };
    let base = l.inst_c_body as isize - std::mem::offset_of!(PyInstance, c_body) as isize;
    (base + std::mem::offset_of!(PyInstance, native) as isize) as i32
}

/// Where a class keeps [`crate::types::TypeObject::slot_layout_word`],
/// from its pointer (measured as `layout`'s `type_attr_version` is).
fn type_slot_layout(l: &weavepy_jit::ObjLayout) -> i32 {
    use crate::types::TypeObject;
    let base =
        l.type_attr_version as isize - std::mem::offset_of!(TypeObject, attr_version) as isize;
    (base + std::mem::offset_of!(TypeObject, slot_layout_word) as isize) as i32
}

/// `f`'s `Object`, as a copy of its bits that holds no count.
fn borrowed_function(f: &Rc<crate::object::PyFunction>) -> std::mem::ManuallyDrop<Object> {
    borrowed_object(Object::Function(f.clone()))
}

/// A copy of `held`'s bits that holds no count, for a value something else
/// keeps alive.
fn borrowed_object(held: Object) -> std::mem::ManuallyDrop<Object> {
    // SAFETY: a bitwise copy, which is never dropped, of a live value.
    let bits = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(&raw const held) });
    drop(held);
    bits
}

/// The rest of `Lower`'s inlined calls.
impl Lower<'_> {
    /// `CALL` in an inlined body of what may be a compiled Python function:
    /// a direct call through [`h_inline_call`], the result in place, and
    /// anything else leaves for the core loop here.
    fn inline_python_call(&mut self, pc: usize, argc: usize) -> bool {
        self.flush();
        let class = crate::call_site_type(self.ext, pc).is_some();
        let site = self.inl.last().expect("in an inlined body").site;
        let start = self.depth - argc - 2;
        let site = site as *const InlineSite;
        // SAFETY: the open body's site, whose parents this lowering holds.
        let call = Box::new(unsafe { InlineCall::new(site, start, pc, argc, self.inl.len()) });
        let call_at = self
            .b
            .ins()
            .iconst(self.ptr, std::ptr::from_ref::<InlineCall>(&call) as i64);
        self.inline_calls.push(call);
        let dsite: Box<DirectSite> = Box::default();
        let dsite_at = self
            .b
            .ins()
            .iconst(self.ptr, std::ptr::from_ref::<DirectSite>(&dsite) as i64);
        self.direct_sites.push(dsite);
        let pc_argc = self
            .b
            .ins()
            .iconst(types::I64, (pc as i64) | ((argc as i64) << 32));
        let len = self.b.ins().iconst(types::I64, self.depth as i64);
        let code = self.code_ptr();
        let joined = (!class).then(|| self.inline_direct_call(start, call_at));
        let mut r = self
            .call(
                h_inline_call as *const () as usize,
                &[self.st, code, pc_argc, len, dsite_at, call_at],
                true,
            )
            .expect("returns");
        if let Some(joined) = joined {
            self.b.ins().jump(joined, &[r.into()]);
            self.b.switch_to_block(joined);
            r = self.b.block_params(joined)[0];
        }
        let out = self.exit_with(pc, &[], INTERP);
        let ran = self.b.create_block();
        let other = self.b.create_block();
        self.b.ins().brif(r, other, &[], ran, &[]);
        self.b.switch_to_block(other);
        let declined = self
            .b
            .ins()
            .icmp_imm(IntCC::Equal, r, i64::from(CALL_DECLINED));
        let leave = self.b.create_block();
        self.b.ins().brif(declined, out, &[], leave, &[]);
        // The frames were built, and the core loop goes on with them.
        self.b.switch_to_block(leave);
        self.b.ins().return_(&[r]);
        self.b.switch_to_block(ran);
        self.depth -= argc + 1;
        self.set_last(pc);
        self.check_released(pc + 1);
        true
    }
}

/// The straight way through [`Lower::inline_python_call`].
impl Lower<'_> {
    /// The `CALL` at `call` in an inlined body (its callable at slot
    /// `start`), straight to the callee's native code when it's a function
    /// with a direct entry, as `Lower::direct_native_call` calls one. The
    /// block its status goes to, which takes it as a parameter; lowering
    /// goes on for anything else.
    fn inline_direct_call(&mut self, start: usize, call: Value) -> Block {
        let joined = self.b.create_block();
        self.b.append_block_param(joined, types::I32);
        let run = self.b.create_block();
        let slow = self.b.create_block();
        let callee = self.slot_addr(start);
        let sig = self.enter_signature();
        let helper = self
            .b
            .ins()
            .iconst(self.ptr, h_inline_enter_regs as *const () as i64);
        let inst = self
            .b
            .ins()
            .call_indirect(sig, helper, &[self.st, callee, call]);
        let (cst, entry) = (self.b.inst_results(inst)[0], self.b.inst_results(inst)[1]);
        self.b.ins().brif(cst, run, &[], slow, &[]);
        self.b.switch_to_block(run);
        let sig = self.sig(&[self.ptr], Some(types::I32));
        let inst = self.b.ins().call_indirect(sig, entry, &[cst]);
        self.end_proofs(None);
        let status = self.b.inst_results(inst)[0];
        let r = self
            .call(
                h_inline_leave as *const () as usize,
                &[self.st, cst, status, call],
                true,
            )
            .expect("returns");
        self.b.ins().jump(joined, &[r.into()]);
        self.b.switch_to_block(slow);
        joined
    }
}

/// `call`'s callee, the function at `slot`, entered from an inlined body
/// (see `records::h_direct_enter`), the bodies around it kept as
/// [`h_inline_call`] keeps them. Null touched nothing.
///
/// # Safety
///
/// As `h_direct_enter`'s; `call` is the running `CALL`'s.
unsafe extern "C" fn h_inline_enter(
    st: *mut State,
    slot: *mut Object,
    call: *const InlineCall,
) -> super::records::Entered {
    // SAFETY: the caller's contract.
    unsafe {
        let c = &*call;
        // The bodies' frames count toward the callee's recursion depth.
        let dc = &*(*st).depth_cell;
        let depth = dc.get();
        dc.set(depth + c.levels);
        let entered = super::records::enter_fast(st, slot, c.at);
        if !entered.is_some() {
            dc.set(depth);
            return entered;
        }
        // A Python call can change the classes the bodies' functions came
        // from: it holds them.
        hold_methods(c.site);
        let s = &mut *st;
        s.inl_call = call;
        s.inl_gone = false;
        // What the frame holds while the callee runs: the bodies' values
        // aren't its yet.
        (*s.frame).stack.set_len(c.root_start);
        entered
    }
}

/// [`h_inline_enter`] in the convention `records::h_direct_enter_regs` has.
///
/// # Safety
///
/// As `h_inline_enter`'s.
#[cfg(all(windows, target_arch = "x86_64"))]
unsafe extern "sysv64" fn h_inline_enter_regs(
    st: *mut State,
    slot: *mut Object,
    call: *const InlineCall,
) -> super::records::Entered {
    // (Called through a pointer: its body here could overwrite `xmm6` to
    // `xmm15`, which a System V function may and compiled code's caller
    // counts on.)
    let enter = std::hint::black_box(h_inline_enter as unsafe extern "C" fn(_, _, _) -> _);
    // SAFETY: per the caller.
    unsafe { enter(st, slot, call) }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
use h_inline_enter as h_inline_enter_regs;

/// The callee [`h_inline_enter`] entered returned `status`: its return
/// finished as `records::h_direct_leave` finishes one. `0` the result in
/// place, or, the bodies' frames built, the status to leave with.
///
/// # Safety
///
/// As `h_direct_leave`'s; `call` is what `h_inline_enter` was given.
unsafe extern "C" fn h_inline_leave(
    st: *mut State,
    cst: *mut State,
    status: u32,
    call: *const InlineCall,
) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let r = super::records::leave_fast(st, cst, status);
        let c = &*call;
        release_methods(c.site);
        let s = &mut *st;
        if s.inl_gone {
            return r;
        }
        s.inl_call = std::ptr::null();
        let dc = &*s.depth_cell;
        dc.set(dc.get() - c.levels);
        r
    }
}

/// `CALL` (the instruction of `code` at the low half of `pc_argc`, its
/// argument count the high half, operands up a `len`-deep stack) in an
/// inlined body: a direct call of a compiled Python function, or a class
/// whose construction is a store-only `__init__`'s stores (which run no
/// frame). `0` the result in place, `RELOAD` the core loop goes on with the
/// bodies' frames built, `CALL_DECLINED` untouched.
unsafe extern "C" fn h_inline_call(
    st: *mut State,
    code: *const CodeObject,
    pc_argc: u64,
    len: u64,
    site: *mut DirectSite,
    call: *const InlineCall,
) -> u32 {
    // SAFETY: as `h_call_direct`'s; `call` is this `CALL`'s, and a depth in
    // this lowering's numbering addresses the operands from `st.stack`.
    unsafe {
        let s = &mut *st;
        let pc = (pc_argc & u64::from(u32::MAX)) as usize;
        let argc = (pc_argc >> 32) as usize;
        let len = len as usize;
        let start = len - argc - 2;
        // The bodies' frames count toward the callee's recursion depth.
        let dc = &*s.depth_cell;
        let depth = dc.get();
        let f = match &*s.stack.add(start) {
            Object::Function(f) => std::ptr::from_ref(f),
            Object::Type(_) => {
                if argc == 1 && type_of_call(s, start) {
                    return 0;
                }
                dc.set(depth + (*call).levels);
                let seen = !matches!(
                    (&*code).caches.get(pc as u32),
                    weavepy_compiler::InlineCache::Empty
                );
                let done = ctor_store_init(s, seen, argc, len);
                dc.set(depth);
                return if done { 0 } else { CALL_DECLINED };
            }
            Object::Builtin(_) if argc == 1 => return repr_in_place(s, start),
            _ => return CALL_DECLINED,
        };
        // A Python call can change the classes the bodies' functions came
        // from: it holds them.
        hold_methods((*call).site);
        dc.set(depth + (*call).levels);
        s.inl_call = call;
        s.inl_gone = false;
        // What the frame holds while the callee runs: the bodies' values
        // aren't its yet.
        (*s.frame).stack.set_len(root_site((*call).site).start);
        let r = direct_call::<false>(s, pc, start, len, &mut *site, None, None);
        release_methods((*call).site);
        if s.inl_gone {
            return r.unwrap_or(RELOAD);
        }
        s.inl_call = std::ptr::null();
        dc.set(depth);
        match r {
            Some(r) => r,
            None => {
                // A callee waiting for its body doesn't count against the
                // site, and gets closer to one.
                let root = root_site((*call).site);
                root.entries.set(root.entries.get() + EXIT_RATIO);
                let code = (*f).code();
                if let Some(ext) = crate::code_vm_ext(&code) {
                    let nlocals = code.varnames.len();
                    ext.frame_jit.warm_switched(&code, ext, nlocals);
                }
                CALL_DECLINED
            }
        }
    }
}

/// An inlined body whose function had only its opening tests lowered (see
/// [`opening_tests`]) got past them, to the instruction `pc`, with no
/// operands: the function's own compiled code takes the call over there,
/// bound as a direct call's callee with the body's locals. `call` is the
/// `CALL` in the body around it, null at the outermost level. `0` the result
/// in the callable's slot, anything else as a direct call's status.
unsafe extern "C" fn h_inline_rest(
    st: *mut State,
    site: *const InlineSite,
    call: *const InlineCall,
    pc: u64,
) -> u32 {
    // SAFETY: the code passes its live state, whose stack holds the body's
    // values where its site says, and sites that live as long as it does.
    unsafe {
        let s = &mut *st;
        let own = &*site;
        let pc = pc as usize;
        let code: &Rc<CodeObject> = &own.code;
        let interp = &*s.interp;
        let ext = crate::code_vm_ext(code);
        let native = ext.and_then(|e| e.frame_jit.get(own.nlocals)).filter(|n| {
            n.enters_at(pc)
                && !interp.recs.full()
                && crate::hot_gates::loop_gen() == s.snap_gen
                && (*s.sw).calls_ok
        });
        let Some(native) = native else {
            // (Closer to a body of its own, if it has none.)
            if let Some(ext) = ext {
                ext.frame_jit.warm_switched(code, ext, own.nlocals);
            }
            return leave_body(s, site, 0, pc, usize::MAX, super::INTERP);
        };
        let base = s.stack;
        for &(home, place) in &own.borrowed {
            let src: *const Object = match place {
                Place::Stack(at) => base.add(at),
                Place::Root(j) => s.locals.add(j as usize),
                Place::At(a) => a as *const Object,
                Place::Temp(_) => unreachable!("settled before a call"),
            };
            base.add(home).write(crate::clone_hot(&*src));
        }
        let root_last = own.root_last.get();
        let last = (call.is_null() && root_last != NO_LAST).then_some(root_last as usize);
        let nested = !call.is_null();
        // What the frame holds while the callee runs, and the frames around
        // it that aren't built (see `h_inline_call`).
        let dc = &*s.depth_cell;
        let depth = dc.get();
        if nested {
            hold_methods((*call).site);
            dc.set(depth + (*call).levels);
            s.inl_call = call;
            s.inl_gone = false;
            (*s.frame).stack.set_len(root_site(site).start);
        }
        let held = own.method.as_ref().map(|(f, _)| Object::clone(f));
        let r = super::records::enter_rest(
            s,
            native,
            code,
            held,
            base.add(own.first),
            super::records::CallAt::new(own.call_pc, own.start, 0, last),
            pc,
        );
        if nested {
            release_methods((*call).site);
            if s.inl_gone {
                return r;
            }
            s.inl_call = std::ptr::null();
            dc.set(depth);
        }
        r
    }
}

/// Hold the functions of the bodies around `site`, it included, over a
/// Python call, which can change the classes they came from.
///
/// # Safety
///
/// `site` is a live site.
unsafe fn hold_methods(site: *const InlineSite) {
    // SAFETY: the caller's contract.
    unsafe {
        let mut at = site;
        while !at.is_null() {
            if let Some((held, _)) = &(*at).method {
                std::mem::forget(Object::clone(held));
            }
            at = (*at).parent;
        }
    }
}

/// The end of [`hold_methods`].
///
/// # Safety
///
/// As its, `site`'s functions held.
unsafe fn release_methods(site: *const InlineSite) {
    // SAFETY: the caller's contract.
    unsafe {
        let mut at = site;
        while !at.is_null() {
            if let Some((held, _)) = &(*at).method {
                match &**held {
                    Object::Function(f) if crate::rc::try_release_shared(Rc::as_ptr(f)) => {}
                    other => drop(std::ptr::read(other)),
                }
            }
            at = (*at).parent;
        }
    }
}

/// The outermost site around `site`.
unsafe fn root_site<'s>(site: *const InlineSite) -> &'s InlineSite {
    // SAFETY: the caller's contract: a live site, whose parents are live
    // (the same code's).
    unsafe {
        let mut at = site;
        while !(*at).parent.is_null() {
            at = (*at).parent;
        }
        &*at
    }
}

/// Copy the `n` trailing defaults of the function at stack slot `callee`
/// to `dst`: `0` done, anything else declined (`__defaults__` was rebound).
unsafe extern "C" fn h_inline_defaults(callee: *const Object, dst: *mut Object, n: u64) -> u32 {
    // SAFETY: the code passes the callable's slot and free stack slots.
    unsafe {
        let Object::Function(f) = &*callee else {
            return 1;
        };
        let n = n as usize;
        if !Interpreter::defaults_cover(f, n) {
            return 1;
        }
        for (k, d) in f.defaults[f.defaults.len() - n..].iter().enumerate() {
            dst.add(k).write(crate::clone_hot(d));
        }
        0
    }
}

/// The defaults of the parameters in `mask` (bit `j` for local `j`) of the
/// function at stack slot `callee`, each to its local's slot from `dst`
/// (see [`KwMap`]): `0` done, anything else declined with nothing written
/// (a default rebound or missing).
unsafe extern "C" fn h_inline_mask_defaults(
    callee: *const Object,
    dst: *mut Object,
    mask: u64,
) -> u32 {
    // SAFETY: the code passes the callable's slot and free stack slots.
    unsafe {
        let Object::Function(f) = &*callee else {
            return 1;
        };
        // (A rebound `__defaults__` or `__kwdefaults__` lives in the
        // override, which the full call reads.)
        if f.defaults_maybe_overridden() {
            return 1;
        }
        let code: &CodeObject = &*f.code.as_ptr();
        let npos = code.arg_count as usize;
        let nparams = npos + code.kwonly_count as usize;
        let nd = f.defaults.len();
        let default = |j: usize| -> Option<&Object> {
            if j >= nparams {
                None
            } else if j < npos {
                (j + nd >= npos).then(|| &f.defaults[j + nd - npos])
            } else {
                kw_default(f, code, j)
            }
        };
        let mut m = mask;
        while m != 0 {
            if default(m.trailing_zeros() as usize).is_none() {
                return 1;
            }
            m &= m - 1;
        }
        let mut m = mask;
        while m != 0 {
            let j = m.trailing_zeros() as usize;
            let d = default(j).expect("checked above");
            dst.add(j).write(crate::clone_hot(d));
            m &= m - 1;
        }
        0
    }
}

/// [`h_inline_defaults`] for a callee with keyword-only parameters: its `n`
/// trailing positional defaults to `dst` and each keyword-only parameter's
/// default, in the locals' order, to `kw_dst`: `0` done, anything else
/// declined with nothing written (a default rebound or missing).
unsafe extern "C" fn h_inline_all_defaults(
    callee: *const Object,
    dst: *mut Object,
    n: u64,
    kw_dst: *mut Object,
) -> u32 {
    // SAFETY: the code passes the callable's slot and free stack slots.
    unsafe {
        let Object::Function(f) = &*callee else {
            return 1;
        };
        let n = n as usize;
        let code: &CodeObject = &*f.code.as_ptr();
        if n > 0 && !Interpreter::defaults_cover(f, n) {
            return 1;
        }
        // The compiler lists the keyword-only defaults in the parameters'
        // order: when every one has a default, the names line up.
        let npos = code.arg_count as usize;
        let kwonly = code.kwonly_count as usize;
        let kd = &f.kw_defaults;
        let aligned = !f.defaults_maybe_overridden()
            && kd.len() == kwonly
            && kd
                .iter()
                .zip(&code.varnames[npos..npos + kwonly])
                .all(|((name, _), v)| name.as_str() == v.as_str());
        if !aligned && !Interpreter::kwonly_defaults_cover(f, code) {
            return 1;
        }
        if n > 0 {
            for (k, d) in f.defaults[f.defaults.len() - n..].iter().enumerate() {
                dst.add(k).write(crate::clone_hot(d));
            }
        }
        if aligned {
            for (k, (_, d)) in kd.iter().enumerate() {
                kw_dst.add(k).write(crate::clone_hot(d));
            }
        } else {
            for (k, d) in Interpreter::kwonly_defaults(f, code).enumerate() {
                let d = d.expect("covered above");
                kw_dst.add(k).write(crate::clone_hot(d));
            }
        }
        0
    }
}

/// `LOAD_DEREF i` of the body of the function at stack slot `callee`: `0`
/// the cell's value written to `dst`, anything else declined.
unsafe extern "C" fn h_inline_deref(callee: *const Object, i: u64, dst: *mut Object) -> u32 {
    // SAFETY: the code passes the callable's slot and a free stack slot.
    unsafe {
        let Object::Function(f) = &*callee else {
            return 1;
        };
        let code: &CodeObject = &*f.code.as_ptr();
        let Some(cell) = f
            .lean_cells_ref(code)
            .and_then(|cells| cells.get(i as usize))
        else {
            return 1;
        };
        let Some(v) = cell.peek() else {
            return 1;
        };
        if matches!(v, Object::Unbound) {
            return 1;
        }
        dst.write(Interpreter::clone_operand(v));
        0
    }
}

/// `FOR_ITER` in an inlined body: [`h_for_iter`] on a native iterator, or
/// the step of a native adapter, that runs no Python code and doesn't
/// raise; `3` (a decline) for anything else.
pub(super) unsafe extern "C" fn h_inline_for_iter(
    st: *mut State,
    it: *mut Object,
    out: *mut Object,
    pc: u64,
) -> u32 {
    // SAFETY: as `h_for_iter`'s.
    unsafe {
        match &*it {
            // (A file's line may have to be read, through the frame's own
            // lane.)
            Object::Iter(rc) => match rc.peek() {
                None | Some(PyIterator::File { .. }) => 3,
                Some(PyIterator::Enumerate { inner, .. })
                    if matches!(inner.peek(), None | Some(PyIterator::File { .. })) =>
                {
                    3
                }
                Some(_) => h_for_iter(st, it, out, pc),
            },
            Object::LazyIter(l)
                if crate::seqiter::lazy_gen_lane(l, false) == crate::seqiter::GenLane::No
                    && !crate::seqiter::lazy_calls_python(l) =>
            {
                match (*(*st).interp).lazy_core_next(l) {
                    Some(Some(v)) => {
                        out.write(v);
                        return 1;
                    }
                    Some(None) if super::shared_adapter_end(l) => {}
                    _ if crate::seqiter::lazy_stop_quietly(l) => {}
                    _ => return 3,
                }
                drop(it.read());
                2
            }
            _ => 3,
        }
    }
}

/// A call of a class whose `__init__` runs in line at `site`, the class at
/// `at` and nothing in the self slot above it: `0` with the instance made in
/// the self slot, the class gone from its own. Anything else touched nothing.
unsafe extern "C" fn h_inline_new(st: *mut State, at: *mut Object, site: *const InlineSite) -> u32 {
    // SAFETY: the code passes its live state, the callable's initialized
    // slot with the self slot above it, and its own site, a constructor's.
    // Nothing here runs Python code.
    unsafe {
        let (Object::Type(ty), Object::Unbound) = (&*at, &*at.add(1)) else {
            return 1;
        };
        let s = &*site;
        let (Some(c), Some((held, _))) = (&s.ctor, &s.method) else {
            return 1;
        };
        let known = c.ver.get() == ty.attr_version.peek().key()
            && c.gen.get() == crate::hot_gates::loop_gen();
        if !known && !ctor_known(&*(*st).interp, ty, c, held) {
            return 1;
        }
        // (The class's version stands for its `__init__`: `held` lives.)
        let Object::Function(init) = &**held else {
            return 1;
        };
        if init.code.as_ptr().cast::<u64>().read() != s.key.get()
            || (c.defaults.is_some() && init.defaults_maybe_overridden())
            // (The class leaves its slot below, never its last reference.)
            || Rc::strong_count(ty) < 2
        {
            return 1;
        }
        let inst = ty.park.blank(ty, c.shape.get());
        at.add(1).write(Object::Instance(inst));
        crate::drop_hot(at.replace(Object::Unbound));
        0
    }
}

/// [`h_inline_new`]'s guards of the class `ty` for the function `held`, kept
/// in `c` for its next call while they hold.
#[cold]
#[inline(never)]
unsafe fn ctor_known(
    interp: &Interpreter,
    ty: &Rc<crate::types::TypeObject>,
    c: &CtorSite,
    held: &Object,
) -> bool {
    // SAFETY: a guard-free read of the memoized plan; nothing runs before
    // its last use. `held`'s function may be gone: only its address is read.
    unsafe {
        let Some((ver, plan)) = ty.instance_plan.peek().and_then(Option::as_ref) else {
            return false;
        };
        if *ver != ty.attr_version.peek() {
            return false;
        }
        let outer = Rc::as_ptr(plan);
        let plan = interp.call_plan(plan, ty, c.argc);
        // (One that holds for some calls only: asked each time.)
        let always = std::ptr::eq(Rc::as_ptr(plan), outer);
        let Object::Function(f) = held else {
            return false;
        };
        if !crate::ctor_runs_in_line(ty, plan)
            || !plan.lean_init.as_ref().is_some_and(|(init, _)| {
                std::ptr::eq(Rc::as_ptr(init), Rc::as_ptr(f))
                    && c.defaults.as_ref().is_none_or(|d| d.stand(init))
            })
        {
            return false;
        }
        let Some(gen) = interp.constructs_quietly(ty) else {
            return false;
        };
        let peeked = ty.attr_version.peek();
        c.ver.set(peeked.key());
        c.gen.set(gen.filter(|_| always).unwrap_or(0));
        c.shape.set(ty.park.adopt(ty));
        true
    }
}

/// `STORE_ATTR` (the `pc`th instruction of `code`) in an inlined body: as
/// [`h_stack_store_attr`], of an instance only: a body's function must stay
/// its class's (see [`InlineSite::method`]), and storing to a class leaves
/// for the core loop.
pub(super) unsafe extern "C" fn h_inline_store_attr(
    code: *const CodeObject,
    pc: u64,
    at: *mut Object,
) -> u32 {
    // SAFETY: as `h_stack_store_attr`'s.
    unsafe {
        if !matches!(&*at.add(1), Object::Instance(_)) {
            return 1;
        }
        h_stack_store_attr(code, pc, at)
    }
}

/// The receiver classes a fused method call's body guards in line (see
/// `Lower::method_guards`): as many as a method site records.
const METHOD_GUARD_CLASSES: usize = 4;

/// A fused method call's slow path loaded the method at `callee`, its
/// receiver above it: if it's one of the bodies' functions, called on an
/// instance, the guards take the receiver's class from now on.
unsafe extern "C" fn h_inline_method_note(callee: *const Object, notes: *const MethodNotes) {
    // SAFETY: the code passes the callable's slot, with the self slot above
    // it, and its site's notes; the caches are the same code's.
    unsafe {
        let (Object::Function(f), Object::Instance(inst)) = (&*callee, &*callee.add(1)) else {
            return;
        };
        let notes = &*notes;
        let at = Rc::as_ptr(f);
        // (The function noted may be gone, and `f` another at its address:
        // the body is `f`'s too when its code is, which the guards ask, and
        // the defaults it has burned in are.)
        let Some((_, _, caches)) = notes.entries.iter().find(|(p, burned, _)| {
            std::ptr::eq(*p, at) && burned.as_ref().is_none_or(|d| d.stand(f))
        }) else {
            return;
        };
        let cls = inst.cls_raw();
        let ver = cls.bind_version.get();
        let target = caches
            .iter()
            .find(|&&c| (*c).ver == 0 || (*c).ver == ver)
            .or(caches.last());
        if let Some(&c) = target {
            fill_method_cache(&mut *c, cls, ver, &*callee, &*notes.ext, notes.name);
        }
    }
}

/// Release the value at `at` (it leaves the stack for good).
unsafe extern "C" fn h_release(at: *const Object) {
    // SAFETY: the code passes an initialized slot, which it doesn't read
    // again.
    unsafe { crate::release_run(at, 1) }
}

/// The namespaces of the body whose callable is at `callee`: a function's,
/// or for a generator expression's, whose code or list lies there, the
/// running frame's (none where a class body's own is in the way).
#[inline(always)]
pub(super) unsafe fn body_namespaces<'s>(
    st: *const State,
    callee: *const Object,
) -> Option<(
    &'s Rc<crate::sync::RefCell<crate::object::DictData>>,
    &'s Rc<crate::sync::RefCell<crate::object::DictData>>,
)> {
    // SAFETY: the caller's contract: the callable outlives the body.
    unsafe {
        if let Object::Function(f) = &*callee {
            return Some((&f.globals, &f.builtins));
        }
        let frame = &*(*st).frame;
        frame
            .rare
            .is_none()
            .then(|| (&frame.globals, &frame.builtins))
    }
}

/// `LOAD_GLOBAL` at `site` of the body of the function at `callee`: `0` the
/// value in the site's slot, or a status (see `LEFT_INTERP`).
#[allow(clippy::cast_ptr_alignment)] // (Word fields, at their offsets.)
pub(super) unsafe extern "C" fn h_inline_global(
    st: *mut State,
    callee: *const Object,
    site: *mut GlobalCache,
) -> u32 {
    // SAFETY: the code passes its live state, the callable's address and the
    // site's cache, whose non-zero `gdata` and `bdata` address dicts its
    // namespaces match (a namespace's dict lives as its handle does), and
    // whose `value` an entry their stamps prove unmoved.
    unsafe {
        let c = &*site;
        if let Some((globals, builtins)) = body_namespaces(st, callee) {
            let stamp = |data: u64| {
                (data as *const u8)
                    .add(DICT_STAMP as usize)
                    .cast::<u64>()
                    .read()
            };
            if std::ptr::from_ref(globals).cast::<u64>().read() == c.globals
                && stamp(c.gdata) == c.gstamp
                && (c.builtins == 0
                    || (std::ptr::from_ref(builtins).cast::<u64>().read() == c.builtins
                        && stamp(c.bdata) == c.bstamp
                        && !(*(*st).interp).globals_missing_gate()))
            {
                let v = &*(c.value as *const Object);
                (*st).stack.add(c.len as usize).write(crate::clone_hot(v));
                return 0;
            }
            if inline_global_miss(st, globals, builtins, site) {
                return 0;
            }
        }
        let c = &*site;
        left(st, c.pc, c.last, c.len as usize)
    }
}

/// [`h_inline_global`] at a `LOAD_GLOBAL` its `LOAD_ATTR` follows: `0` the
/// constant the attribute site's stamp holds for the global, a class, at
/// its version (see `global_cls_attr`), past both; `1` the global's value
/// pushed, for the attribute read to follow; anything else a status, as
/// [`h_inline_global`]'s.
///
/// # Safety
///
/// As [`h_inline_global`]'s; the site's `attr_slot` is its `LOAD_ATTR`'s
/// stamp slot, in its code's site table.
#[allow(clippy::cast_ptr_alignment)] // (Word fields, at their offsets.)
unsafe extern "C" fn h_inline_global_attr(
    st: *mut State,
    callee: *const Object,
    site: *mut GlobalCache,
) -> u32 {
    // SAFETY: as `h_inline_global`'s.
    unsafe {
        let c = &*site;
        if let Some((globals, builtins)) = body_namespaces(st, callee) {
            let stamp = |data: u64| {
                (data as *const u8)
                    .add(DICT_STAMP as usize)
                    .cast::<u64>()
                    .read()
            };
            let hit = std::ptr::from_ref(globals).cast::<u64>().read() == c.globals
                && stamp(c.gdata) == c.gstamp
                && (c.builtins == 0
                    || (std::ptr::from_ref(builtins).cast::<u64>().read() == c.builtins
                        && stamp(c.bdata) == c.bstamp
                        && !(*(*st).interp).globals_missing_gate()));
            if hit || inline_global_miss(st, globals, builtins, site) {
                let c = &*site;
                let at = (*st).stack.add(c.len as usize);
                let v = &*(c.value as *const Object);
                if let Object::Type(cls) = v {
                    debug_assert!(c.attr_slot != 0, "a fused global site without its slot");
                    if let Some(r) =
                        crate::class_attr_hit(&*(c.attr_slot as *const crate::StampSlot), cls)
                    {
                        if !hit {
                            // (The miss pushed the class.)
                            std::ptr::drop_in_place(at);
                        }
                        at.write(r);
                        return 0;
                    }
                }
                if hit {
                    at.write(crate::clone_hot(v));
                }
                return 1;
            }
        }
        let c = &*site;
        left(st, c.pc, c.last, c.len as usize)
    }
}

/// [`h_inline_global`] past the cached read, by name: a body that only ever
/// ran in line or as a frameless leaf never filled the instruction's inline
/// cache. Whether the value is in the site's slot.
#[inline(never)]
unsafe fn inline_global_miss(
    st: *mut State,
    globals: &Rc<crate::sync::RefCell<crate::object::DictData>>,
    builtins: &Rc<crate::sync::RefCell<crate::object::DictData>>,
    site: *mut GlobalCache,
) -> bool {
    // SAFETY: as `h_inline_global`'s; the namespaces are held by the body's
    // function or frame.
    unsafe {
        let c = &mut *site;
        let code = &*(c.code as *const CodeObject);
        let interp = &*(*st).interp;
        let Some(name) = code
            .instructions
            .get(c.pc as usize)
            .and_then(|i| code.names.get(i.arg as usize))
        else {
            return false;
        };
        let probe = crate::object::StrKey(name.as_str());
        let (gdict, bdict) = (globals.as_ptr(), builtins.as_ptr());
        let (Some(g), Some(b)) = (globals.peek(), builtins.peek()) else {
            return false;
        };
        let g_stamp = (*gdict).mutation_stamp();
        let b_stamp = (*bdict).mutation_stamp();
        let (v, builtin) = match g.get_full(&probe) {
            Some((_, _, v)) => (v, false),
            None if interp.globals_missing_gate() => return false,
            None => match b.get_full(&probe) {
                Some((_, _, v)) => (v, true),
                None => return false,
            },
        };
        c.value = 0;
        c.globals = std::ptr::from_ref(globals).cast::<u64>().read();
        c.gstamp = g_stamp;
        c.gdata = gdict as u64;
        (c.builtins, c.bstamp, c.bdata) = if builtin {
            (
                std::ptr::from_ref(builtins).cast::<u64>().read(),
                b_stamp,
                bdict as u64,
            )
        } else {
            (0, 0, 0)
        };
        c.value = std::ptr::from_ref(v) as u64;
        (*st).stack.add(c.len as usize).write(crate::clone_hot(v));
        true
    }
}

/// `STORE_FAST` in an inlined body of the value at the site's slot over a
/// heap value at `local`: `0` stored (the value left the stack), or a status
/// (see `LEFT_INTERP`).
pub(super) unsafe extern "C" fn h_inline_store(
    st: *mut State,
    site: SlotWord,
    local: *mut Object,
) -> u32 {
    // SAFETY: the code passes its live state, a site whose stack slot is
    // initialized, and the local's address.
    unsafe {
        if plain_release(&*local) {
            local.write((*st).stack.add(site.slot()).read());
            return 0;
        }
        if !droppable(&*local) {
            return left(st, site.pc(), site.last(), site.slot() + 1);
        }
        let v = (*st).stack.add(site.slot()).read();
        (*(*st).interp).release(std::mem::replace(&mut *local, v));
        if (*(*st).maybe_dead).get() {
            return left_marked(st, site.pc(), site.slot());
        }
        0
    }
}

/// `TO_BOOL` in an inlined body of the local at `at`: its truth, or a status
/// (see `LEFT_INTERP`).
pub(super) unsafe extern "C" fn h_inline_truth_local(
    st: *mut State,
    site: *const TruthSite,
    at: *const Object,
) -> u32 {
    // SAFETY: the code passes its live state, its site and a bound local's
    // address; the tests run no Python code.
    unsafe {
        let s = &*site;
        match truth_at(st, &*at, s) {
            Some(b) => u32::from(b),
            None => {
                (*st)
                    .stack
                    .add(s.slot as usize)
                    .write(crate::clone_hot(&*at));
                left(st, s.pc, s.last, s.slot as usize + 1)
            }
        }
    }
}

/// `LOAD_ATTR` in an inlined body of the local at `at`: `0` the value written
/// to the site's free slot, or a status (see `LEFT_INTERP`).
pub(super) unsafe extern "C" fn h_inline_attr_local(
    st: *mut State,
    site: *const AttrSite,
    at: *mut Object,
) -> u32 {
    // SAFETY: the code passes its live state, its site (with no property's
    // call to run) and a bound local's address. The read runs no code but
    // a pure leaf getter's (see `mega_read`).
    unsafe {
        let s = &*site;
        let slot = s.slot as usize;
        let mut mega_tried = false;
        if let Object::Instance(inst) = &*at {
            if let Some(v) = field_hit(s, inst) {
                (*st).stack.add(slot).write(crate::clone_hot(v));
                return 0;
            }
            // `inst.__dict__`, as the site answered it before, ahead of the
            // lanes that can't (some 1,000 instructions a read).
            if s.dict_name {
                if let Some(v) = super::inst_dict_known(s, inst) {
                    (*st).stack.add(slot).write(v);
                    return 0;
                }
            }
            // A site past its entries' classes (a walk reading `_fields`
            // over a dozen node classes), ahead of the lanes keyed by one
            // class, as `h_attr_local` takes it: each such read took the
            // whole miss chain here (some 2,300 instructions).
            if super::mega_live(s) {
                if super::mega_read(st, s, at, true) {
                    return 0;
                }
                mega_tried = true;
            }
            if let Some(v) = tuple_stamp_hit(s, inst) {
                (*st).stack.add(slot).write(v);
                return 0;
            }
        }
        if let Some(v) = attr_hit(s, &*at) {
            (*st).stack.add(slot).write(crate::clone_hot(v));
            return 0;
        }
        // A polymorphic site's other classes, ahead of the miss chain: a
        // class attribute the site's memo holds for the class (`self.unit`
        // over two subclasses, `f = o.m`), as `h_attr_local` answers it
        // (such a read took the whole miss chain here, some 1,300
        // instructions; it checks that the instance doesn't shadow the
        // name, so the field lanes below can't answer it first); an
        // instance field the site's table places, or a `__slots__` member.
        if let Object::Instance(inst) = &*at {
            if let Some(v) = super::class_poly_hit(s, inst, &*at) {
                (*st).stack.add(slot).write(v);
                return 0;
            }
            if let Some(v) =
                super::field_hit_slow(s, inst).or_else(|| super::slot_field_resolve(s, inst))
            {
                (*st).stack.add(slot).write(crate::clone_hot(v));
                return 0;
            }
            // A native method of the class bound to the instance
            // (`random = self.random` in `Random.gauss`), as the site last
            // resolved it, ahead of the miss chain, as `h_attr_local`
            // answers it.
            if let Some(v) = super::inst_builtin_bound(s, inst, &*at) {
                (*st).stack.add(slot).write(v);
                return 0;
            }
            if !mega_tried && super::mega_live(s) && super::mega_read(st, s, at, true) {
                return 0;
            }
        }
        let outgrown = match &*at {
            Object::Instance(inst) => super::mega_outgrown(s, inst),
            _ => false,
        };
        let r = attr_miss(st, s, at, true);
        if r == 0 {
            if let Object::Instance(inst) = &*at {
                if outgrown {
                    s.mega.set(super::MEGA_ON);
                }
                if !super::class_poly_known(s, inst) {
                    super::class_poly_note(s, inst, &*(*st).stack.add(slot));
                }
            }
        }
        if r != CALL_DECLINED {
            return r;
        }
        (*st).stack.add(slot).write(crate::clone_hot(&*at));
        left(st, s.pc, s.last, slot + 1)
    }
}

/// [`h_inline_attr_local`] at a polymorphic site: an instance's split
/// field at the position one of the site's entries (its own, then the
/// code's shared slot) names for its class, straight off its split values
/// (none while its dict is published); anything else through
/// [`h_inline_attr_local`].
///
/// # Safety
///
/// As [`h_inline_attr_local`]'s.
pub(super) unsafe extern "C" fn h_inline_attr_poly(
    st: *mut State,
    site: *const AttrSite,
    at: *mut Object,
) -> u32 {
    // SAFETY: as `h_inline_attr_local`'s; the site's field slot, when set,
    // lives as long as its code.
    unsafe {
        let s = &*site;
        if let Object::Instance(inst) = &*at {
            if let Some(v) = super::poly_split_hit(s, inst) {
                (*st).stack.add(s.slot as usize).write(crate::clone_hot(v));
                return 0;
            }
        }
        h_inline_attr_local(st, site, at)
    }
}

/// `CALL` in an inlined body of the builtin type `site` names, the callable
/// at `at` with its operands above: `0` the new object there, made by a
/// constructor that runs no Python code; anything else declined untouched.
unsafe extern "C" fn h_inline_type(
    st: *const State,
    at: *mut Object,
    site: *const super::TypeSite,
) -> u32 {
    // SAFETY: the code passes its live state, the callable's slot under
    // `argc + 1` more initialized ones, and its own site.
    unsafe {
        let site = &*site;
        if !matches!(&*at, Object::Type(t) if Rc::ptr_eq(t, &site.cls))
            || !matches!(&*at.add(1), Object::Unbound)
        {
            return 1;
        }
        let interp = &*(*st).interp;
        let args = std::slice::from_raw_parts(at.add(2), site.argc);
        let quick = match (site.quick, site.quick2) {
            (Some(q), _) => q(&args[0]),
            (None, Some(q)) => q(&args[0], &args[1]),
            _ => None,
        };
        let Some(v) = quick.or_else(|| {
            interp
                .leaf_type_call(&site.cls, args)
                .or_else(|| crate::seqiter::builtin_ctor_pure(&site.cls, args))
        }) else {
            return 1;
        };
        crate::release_operands(interp, at, site.argc + 2);
        at.write(v);
        0
    }
}

/// `CALL` (the `pc`th instruction, operands up a `len`-deep stack) in an
/// inlined body, of the builtin `site` settled on: `0` the result in place,
/// `RAISED` the operands released with the error in the state and its pc
/// past the call, anything else declined untouched.
unsafe extern "C" fn h_inline_builtin(
    st: *mut State,
    pc: u64,
    len: u64,
    site: *const BuiltinSite,
) -> u32 {
    // SAFETY: as `h_call_kernel`'s and `h_call_leaf`'s; a depth in this
    // lowering's numbering addresses the operands from `st.stack`.
    unsafe {
        let s = &mut *st;
        let site = &*site;
        // `len(x)` of a container whose length runs no code (a loop's
        // `len(w)`), ahead of the general leaf call's checks and lanes.
        if matches!(site.kind, Some(crate::LeafKind::Len)) && site.argc == 1 && !s.sw.is_null() {
            let start = len as usize - 3;
            let base = s.stack;
            if matches!(&*base.add(start), Object::Builtin(b) if std::ptr::eq(Rc::as_ptr(b), site.f))
                && matches!(&*base.add(start + 1), Object::Unbound)
            {
                if let Some(Ok(v)) = super::len_fast(std::slice::from_ref(&*base.add(start + 2))) {
                    crate::release_operands(&*s.interp, base.add(start), 3);
                    base.add(start).write(v);
                    s.len = start + 1;
                    return 0;
                }
            }
        }
        if site.kernel.is_some() {
            match call_kernel_in_place(s, site, len as usize) {
                0 => return 0,
                super::KERNEL_RAISED => {
                    if let Some(r) = super::kernel_raise_in_place(s, site, pc, len as usize) {
                        return r;
                    }
                }
                _ => {}
            }
        }
        if site.kind.is_some_and(crate::LeafKind::runs_in_core) {
            if let Some(r) = call_leaf_in_place(s, site, pc, len as usize) {
                return r;
            }
        }
        if site.argc == 1 {
            return repr_in_place(s, len as usize - 3);
        }
        CALL_DECLINED
    }
}

/// `repr(v)` of an instance, the builtin at slot `start` and `v` two above:
/// `0` with the text in place, by a `__repr__` that evaluates frameless, and
/// `CALL_DECLINED`, untouched, for anything else.
///
/// # Safety
///
/// `st` is the code's live state, its three slots from `start` initialized.
#[inline(never)]
unsafe fn repr_in_place(st: &State, start: usize) -> u32 {
    // SAFETY: the caller's contract.
    unsafe {
        let at = st.stack.add(start);
        if !matches!(&*at, Object::Builtin(b) if b.name == "repr")
            || !matches!(&*at.add(1), Object::Unbound)
        {
            return CALL_DECLINED;
        }
        let Some(v) = (*st.interp).leaf_repr(&*at.add(2)) else {
            return CALL_DECLINED;
        };
        crate::release_operands(&*st.interp, at, 3);
        at.write(v);
        0
    }
}

/// An inlined body leaves for the core loop: `packed` holds its stack depth
/// (from its operand stack's bottom), the pc it stopped at, its last
/// instruction and the status it stopped with, and `site` is its call
/// site. The activations of `site`'s body and of the bodies it's inlined
/// in are bound and pushed, as a direct call's are when it registers (see
/// `direct_enter`, `register_lazy`), each one's locals, operands and
/// callable moved from the stack: what the core loop goes on with is exactly
/// what running the calls would have left. `RELOAD`, always.
pub(super) unsafe extern "C" fn h_inline_exit(
    st: *mut State,
    site: *const InlineSite,
    packed: u64,
) -> u32 {
    // SAFETY: the code passes its live state, with the frame's stack synced
    // up to the outermost site's operands, and the site its body runs at.
    unsafe {
        let st = &mut *st;
        let depth = (packed & ((1 << EXIT_PC_SHIFT) - 1)) as usize;
        let field = (1u64 << (EXIT_LAST_SHIFT - EXIT_PC_SHIFT)) - 1;
        let pc = ((packed >> EXIT_PC_SHIFT) & field) as usize;
        let last = ((packed >> EXIT_LAST_SHIFT)
            & ((1 << (EXIT_STATUS_SHIFT - EXIT_LAST_SHIFT)) - 1)) as usize;
        let status = (packed >> EXIT_STATUS_SHIFT) as u32;
        leave_body(st, site, depth, pc, last, status)
    }
}

/// A helper in an inlined body returned the status `r`, having written the
/// state for the exit (see `LEFT_INTERP`): as [`h_inline_exit`], from there.
/// (Only `LEFT_INTERP` and `LEFT_MARKED` come here: what could raise or switch
/// has no helper in a body, and `LEFT_DISPATCH` is a fused global's.)
unsafe extern "C" fn h_inline_left(st: *mut State, site: *const InlineSite, r: u32) -> u32 {
    // SAFETY: as `h_inline_exit`'s.
    unsafe {
        let st = &mut *st;
        let (pc, len) = (st.pc, st.len);
        let depth = len - (*site).base;
        // (The state's last instruction is the body's only for a finalizer's
        // stop; an exit's matters only to a tracer's line events, which
        // aren't on.)
        let (last, status) = match r {
            LEFT_MARKED => (st.last, MARKED),
            _ => (pc.saturating_sub(1), INTERP),
        };
        leave_body(st, site, depth, pc, last, status)
    }
}

/// The body at `site` leaves for the core loop: a site that keeps leaving
/// takes the ordinary call from now on.
///
/// # Safety
///
/// `site` is a live site.
unsafe fn note_exit(site: *const InlineSite) {
    // SAFETY: the caller's contract.
    unsafe {
        let root = root_site(site);
        let exits = root.exits.get().saturating_add(1);
        root.exits.set(exits);
        if exits >= MIN_EXITS && u64::from(exits) * EXIT_RATIO > root.entries.get() {
            root.key.set(0);
            if stats::enabled() {
                eprintln!(
                    "frame jit inline: {} off after {exits} exits in {} entries",
                    root.code.qualname,
                    root.entries.get()
                );
            }
        }
    }
}

/// An inlined body stops at `pc` with `depth` operands, its last instruction
/// `last` and the status `status`: its and its callers' activations built.
/// `RELOAD`, always.
unsafe fn leave_body(
    st: &mut State,
    site: *const InlineSite,
    depth: usize,
    pc: usize,
    last: usize,
    status: u32,
) -> u32 {
    // SAFETY: the callers' contract.
    unsafe {
        note_exit(site);
        if stats::enabled() && root_site(site).exits.get() <= 3 {
            let code = &(*site).code;
            let ops = std::slice::from_raw_parts(st.stack.add((*site).base), depth);
            let kinds: Vec<&str> = ops.iter().map(Object::type_name).collect();
            eprintln!(
                "frame jit inline: {} left at {pc} ({} of {kinds:?}), status {status}",
                code.qualname,
                code.instructions[pc].op.name()
            );
        }
        crate::burst_stats::note_call(crate::burst_stats::CALL_INLINE_EXIT);
        if let Some(g) = &(*site).genexp {
            return genexp::leave(st, &*site, g, depth, pc, status);
        }
        bind_levels(st, site, depth, pc, false);
        let sw = &mut *st.sw;
        *sw.last = last;

        if status == MARKED {
            sw.pending = Some(crate::CoreExit::Stop(crate::LeafStop::Marked));
        } else if status == RAISED {
            if let Some(e) = st.err.take() {
                sw.pending = Some(crate::CoreExit::Stop(crate::LeafStop::Raised(e)));
            }
        }
        RELOAD
    }
}

/// Bind and push the activations of `site`'s body and of the bodies it's
/// inlined in, as a direct call's are when it registers (see `direct_enter`,
/// `register_lazy`), each one's locals, operands and callable moved from the
/// stack: `count` operands and the next instruction `pc` for `site`'s own.
/// `counted` when the recursion depth counts them already. The innermost's
/// frame, the switch's running one now.
unsafe fn bind_levels(
    st: &mut State,
    site: *const InlineSite,
    count: usize,
    pc: usize,
    counted: bool,
) -> *mut crate::Frame {
    // SAFETY: the caller's contract: `st`'s frame synced up to the outermost
    // site's operands.
    unsafe {
        let mut chain: Vec<&InlineSite> = Vec::with_capacity(MAX_LEVELS);
        let mut at = site;
        while !at.is_null() {
            chain.push(&*at);
            at = (*at).parent;
        }
        chain.reverse();
        settle(st);
        let root_last = chain[0].root_last.get();
        if root_last != NO_LAST {
            st.last = root_last as usize;
        }
        let sw = &mut *st.sw;
        let interp = &mut *st.interp.cast_mut();
        let base = st.stack;
        // The borrowed arguments take their slots, as they would have before
        // the call.
        for s in &chain {
            for &(home, place) in &s.borrowed {
                let src: *const Object = match place {
                    Place::Stack(at) => base.add(at),
                    Place::Root(j) => st.locals.add(j as usize),
                    Place::At(a) => a as *const Object,
                    Place::Temp(_) => unreachable!("settled before a call"),
                };
                base.add(home).write(crate::clone_hot(&*src));
            }
        }
        // Older activations still running lazily register first (a caller
        // whose builtin's native body called into this code: `isinstance`
        // of an `abc` class, whose `__subclasscheck__` runs under the
        // native check): the entries pushed below belong above theirs, and
        // one that registered later would sit above its own callees, where
        // a frame walk finds the callers in the wrong order.
        interp.settle_lazy();
        // (The spine's own registration hook stays out of the way: the
        // levels link in order here, as `register_lazy` links its callees.)
        let outer = interp.lazy_top.replace(0);
        let mut caller: *mut crate::Frame = st.frame;
        let mut caller_last = st.last;
        for (k, s) in chain.iter().enumerate() {
            let caller_frame = &mut *caller;
            // (A generator expression's body, the outermost if there's one:
            // its generator runs for the instruction that takes it.)
            if let Some(g) = &s.genexp {
                let (n, pc) = match chain.get(k + 1) {
                    Some(next) => (next.start - s.base, next.call_pc + 1),
                    None => (count, pc),
                };
                let dc = &*sw.depth_cell;
                if !counted {
                    dc.set(dc.get() + 1);
                }
                let (gen, mut boxed) = genexp::running(interp, caller_frame, base, s, g, n, pc);
                let at = g.taker();
                caller_frame.pc = at as u32 + 1;
                caller_frame.stack.set_len(s.start + 1);
                let callee: *mut crate::Frame = &raw mut *boxed;
                let mut act = interp.inline_slot();
                act.gen = Some(gen);
                act.gen_box = Some(boxed);
                act.gen_frame = callee;
                act.exhaust_arg = g.exhausts(&caller_frame.code);
                act.act.frame = callee;
                act.call_pc = at;
                act.exc_depth = interp.exc_info_len();
                act.guard = Some(crate::recursion::Guard::adopt(dc));
                *sw.last = caller_last;
                act.caller_pending = interp.core_pending_enter_fast(sw, caller_frame, at);
                crate::push_fast(&mut *sw.inl, act);
                sw.cur = callee;
                sw.scratch = usize::MAX;
                sw.last = &raw mut sw.scratch;
                caller = callee;
                caller_last = chain.get(k + 1).map_or(usize::MAX, |next| next.call_pc);
                continue;
            }
            caller_frame.pc = s.call_pc as u32 + 1;
            let callable: *const Object = match &s.method {
                Some((f, _)) => &raw const **f,
                None => base.add(s.start),
            };
            let Object::Function(f) = &*callable else {
                unreachable!("a site's callable is a function");
            };
            let fp: *const crate::object::PyFunction = Rc::as_ptr(f);
            let code_rc: &Rc<CodeObject> = &*f.code.as_ptr();
            let dc = &*sw.depth_cell;
            if !counted {
                dc.set(dc.get() + 1);
            }
            let mut act = interp.inline_slot();
            let fr: &mut crate::Frame = &mut act.frame;
            // SAFETY: a parked slot's locals storage is its own, and empty.
            let locals = fr.locals.storage();
            if locals.capacity() < s.nlocals {
                locals.reserve(s.nlocals);
            }
            crate::move_objects(base.add(s.first), locals.as_mut_ptr(), s.nlocals);
            locals.set_len(s.nlocals);
            // The slot's handles are stale copies, overwritten without a
            // drop; the rest borrow from the callable, which it holds.
            std::ptr::write(
                &raw mut act.callable,
                match &s.method {
                    Some((f, _)) => Object::clone(f),
                    None => base.add(s.start).read(),
                },
            );
            std::ptr::write(&raw mut fr.code, code_rc.clone());
            std::ptr::write(&raw mut fr.globals, crate::borrowed_rc(&(*fp).globals));
            std::ptr::write(&raw mut fr.builtins, crate::borrowed_rc(&(*fp).builtins));
            act.owns_cells = !code_rc.cellvars.is_empty();
            let cells = if act.owns_cells {
                // (Its parameters that are cells move into them.)
                let locals = fr.locals.storage();
                crate::fresh_cells(&interp.spare_cells, &*fp, code_rc, locals)
            } else {
                (*fp)
                    .lean_cells_ref(code_rc)
                    .unwrap_or_else(|| crate::cells::Cells::none())
                    .borrowed()
            };
            std::ptr::write(&raw mut fr.cells, cells);
            // The caller of a constructor takes the instance.
            if s.ctor.is_some() {
                act.init_inst = Some(crate::clone_hot(&fr.locals.storage()[0]));
            }
            // A setter's result is dropped when it returns.
            if s.store {
                act.op = Some(crate::MethodOp::Store);
            }
            if let Some(invert) = s.contains {
                act.op = Some(crate::MethodOp::Contains(invert));
            }
            // A comparison's operands wait under the call for what its
            // answer leaves to do (`crate::Interpreter::compare_finish`
            // takes them): copies of the method's two parameters, which
            // its body doesn't rebind.
            let under = match s.cmp {
                Some(arg) => {
                    act.op = Some(crate::MethodOp::Compare(arg));
                    let locals = fr.locals.storage();
                    Some((crate::clone_hot(&locals[0]), crate::clone_hot(&locals[1])))
                }
                None => None,
            };
            // An operator method's `NotImplemented` becomes the operator's
            // `TypeError` (see `InlineAct::op`).
            if let Some((_, Some(arg))) = &s.method {
                let locals = fr.locals.storage();
                if let Object::Instance(a) = &locals[0] {
                    let cls = a.cls();
                    let right = match &locals[1] {
                        Object::Instance(_) => cls.clone(),
                        b => crate::builtins::class_of(b),
                    };
                    let op: BinOpKind = std::mem::transmute(*arg as u8);
                    let inplace = arg & weavepy_compiler::BINARY_OP_INPLACE_FLAG != 0;
                    // (The classes in the operands' written order.)
                    let (left, right) = if s.reflected {
                        (right, cls)
                    } else {
                        (cls, right)
                    };
                    act.op = Some(crate::MethodOp::Binary(op, inplace, left, right));
                }
            }
            // Its operands: up to its callee's callable, or its depth.
            let n = match chain.get(k + 1) {
                Some(next) => next.start - s.base,
                None => count,
            };
            let stack = &mut fr.stack;
            if stack.capacity() < n {
                stack.reserve(n);
            }
            crate::move_objects(base.add(s.base), stack.as_mut_ptr(), n);
            stack.set_len(n);
            fr.pc = match chain.get(k + 1) {
                Some(next) => next.call_pc as u32 + 1,
                None => pc as u32,
            };
            act.parked = false;
            act.direct = false;
            act.call_pc = s.call_pc;
            act.exc_depth = interp.exc_info_len();
            act.guard = Some(crate::recursion::Guard::adopt(dc));
            if k == 0 {
                caller_frame.stack.set_len(s.start);
            }
            if let Some((a, b)) = under {
                caller_frame.stack.push(a);
                caller_frame.stack.push(b);
            }
            *sw.last = caller_last;
            act.caller_pending = interp.core_pending_enter_fast(sw, caller_frame, s.call_pc);
            let callee: *mut crate::Frame = &raw mut *act.frame;
            crate::push_fast(&mut *sw.inl, act);
            sw.cur = callee;
            sw.scratch = usize::MAX;
            sw.last = &raw mut sw.scratch;
            caller = callee;
            caller_last = chain.get(k + 1).map_or(usize::MAX, |next| next.call_pc);
        }
        interp.lazy_top.set(outer);
        caller
    }
}

/// `st`'s `CALL` in an inlined body (see [`h_inline_call`]) has a callee that
/// registers, which needs its caller's frame: the bodies' activations, the
/// innermost suspended at the `CALL`. Its frame.
///
/// # Safety
///
/// `st` is running such a call, the callee's operands gone from the stack.
pub(super) unsafe fn spill(st: &mut State) -> *mut crate::Frame {
    // SAFETY: the caller's contract.
    unsafe {
        let call = &*std::mem::replace(&mut st.inl_call, std::ptr::null());
        st.inl_gone = true;
        // (The body goes on in the core loop from here, as after any other
        // exit: a callee that registers call after call, one that raises
        // or catches, costs the site its place.)
        note_exit(call.site);
        if stats::enabled() && root_site(call.site).exits.get() <= 3 {
            let code = &(*call.site).code;
            eprintln!(
                "frame jit inline: {}'s callee at {} registered",
                code.qualname, call.pc
            );
        }
        let count = call.start - (*call.site).base;
        bind_levels(st, call.site, count, call.pc + 1, true)
    }
}
