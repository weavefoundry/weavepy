//! Pre-decoded leaf bodies for the frameless leaf evaluator.
//!
//! A pure or effect leaf (see `code_pure_leaf_decide`) runs without an
//! activation: its operands are scalars or borrowed pointers, and any
//! miss abandons the evaluation having done nothing observable. This
//! module translates such a body once into a [`LeafPlan`]: every local
//! and every operand-stack position gets a fixed register, jumps name
//! their target op directly, and local loads, `POP_TOP`, `COPY` and
//! `SWAP` mostly disappear into operand addressing. Running a plan is
//! then one dispatch per real operation, with no stack pointer, no
//! bounds checks, and no per-read "was this local assigned" test.

use weavepy_compiler::{BinOpKind, CodeObject, CompareKind, OpCode, UnaryKind};

#[cfg(feature = "jit")]
mod jit;

use crate::object::Object;
use crate::sync::Rc;
use crate::{CodeConstObjects, Interpreter};

/// A leaf operand: a scalar by value, or a borrowed heap object.
#[derive(Clone, Copy)]
// Every payload sits at offset 8 (a primitive representation), so a copy
// is two words rather than a byte-wise shuffle.
#[repr(u64)]
pub(crate) enum V {
    /// A resolved callee: a function the class or namespace holds.
    Fn(*const crate::object::PyFunction),
    /// A builtin type's method body, from the leaf method table (which
    /// holds it for the interpreter's lifetime).
    Bi(*const crate::object::BuiltinFn),
    /// A call's empty self slot.
    Null,
    /// A heap object, borrowed.
    R(*const Object),
    I(i64),
    F(f64),
    B(bool),
    N,
}

#[inline(always)]
pub(crate) fn norm(p: *const Object) -> V {
    // SAFETY: `p` names a live object (see `Interpreter::leaf_eval`).
    match unsafe { &*p } {
        Object::Int(i) => V::I(*i),
        Object::Float(x) => V::F(*x),
        Object::Bool(b) => V::B(*b),
        Object::None => V::N,
        _ => V::R(p),
    }
}

#[inline(always)]
pub(crate) fn truth(v: V) -> Option<bool> {
    Some(match v {
        V::B(b) => b,
        V::I(i) => i != 0,
        V::F(x) => x != 0.0,
        V::N => false,
        // SAFETY: as `norm`.
        V::R(p) => match unsafe { &*p } {
            Object::Str(s) => !s.is_empty(),
            Object::Tuple(t) => !t.is_empty(),
            // SAFETY: a read with nothing running (see `peek`).
            Object::List(l) => !unsafe { l.peek() }?.is_empty(),
            Object::Dict(d) => !unsafe { d.peek() }?.is_empty(),
            _ => return None,
        },
        V::Fn(_) | V::Bi(_) | V::Null => return None,
    })
}

/// The callback-free comparison rules both the decoded field shapes and
/// the plan runner use. NaNs and unsupported operands fall back to the
/// interpreter.
#[inline(always)]
pub(crate) fn compare(a: V, b: V, kind: CompareKind) -> Option<bool> {
    const EXACT: u64 = 1 << 53;
    let ord = match (a, b) {
        (V::I(x), V::I(y)) => x.cmp(&y),
        (V::F(x), V::F(y)) => x.partial_cmp(&y)?,
        (V::I(x), V::F(y)) if x.unsigned_abs() < EXACT => (x as f64).partial_cmp(&y)?,
        (V::F(x), V::I(y)) if y.unsigned_abs() < EXACT => x.partial_cmp(&(y as f64))?,
        (V::B(x), V::B(y)) => x.cmp(&y),
        (V::B(x), V::I(y)) => i64::from(x).cmp(&y),
        (V::I(x), V::B(y)) => x.cmp(&i64::from(y)),
        (V::N, V::N) if matches!(kind, CompareKind::Eq | CompareKind::NotEq) => {
            std::cmp::Ordering::Equal
        }
        // SAFETY: these pointers name values owned by live arguments or
        // the evaluator's scratch; no Python runs.
        (V::R(p), V::R(q)) => match (unsafe { &*p }, unsafe { &*q }) {
            (Object::Str(s), Object::Str(t)) => (**s).cmp(&**t),
            (Object::Tuple(s), Object::Tuple(t)) => return tuple_compare(s, t, kind),
            _ => return None,
        },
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

/// `s <op> t` for two tuples, as CPython's tuple comparison takes it: the
/// first pair of items that differ (identity first, then `==`) decides,
/// else the lengths do. Only items [`compare`] settles take part (scalars
/// and strings, a nested tuple declining), so nothing runs.
fn tuple_compare(s: &[Object], t: &[Object], kind: CompareKind) -> Option<bool> {
    for (x, y) in s.iter().zip(t) {
        // (Two machine ints, the commonest items, compared in place.)
        if let (Object::Int(a), Object::Int(b)) = (x, y) {
            if a == b {
                continue;
            }
            return Some(match kind {
                CompareKind::Eq => false,
                CompareKind::NotEq => true,
                CompareKind::Lt => a < b,
                CompareKind::LtE => a <= b,
                CompareKind::Gt => a > b,
                CompareKind::GtE => a >= b,
            });
        }
        if std::ptr::eq(x, y) {
            continue;
        }
        let (vx, vy) = (norm(x), norm(y));
        if let (V::R(px), V::R(py)) = (vx, vy) {
            // SAFETY: items of live tuples, with nothing running.
            if !matches!(unsafe { (&*px, &*py) }, (Object::Str(_), Object::Str(_))) {
                return None;
            }
        }
        if !compare(vx, vy, CompareKind::Eq)? {
            return match kind {
                CompareKind::Eq => Some(false),
                CompareKind::NotEq => Some(true),
                _ => compare(vx, vy, kind),
            };
        }
    }
    let ord = s.len().cmp(&t.len());
    Some(match kind {
        CompareKind::Lt => ord.is_lt(),
        CompareKind::LtE => ord.is_le(),
        CompareKind::Eq => ord.is_eq(),
        CompareKind::NotEq => ord.is_ne(),
        CompareKind::Gt => ord.is_gt(),
        CompareKind::GtE => ord.is_ge(),
    })
}

/// The first `n` of `s` against the first `n` of `t`, as
/// [`tuple_compare`] takes two tuples of that length: the same items take
/// part (scalars and strings; two operands that are the same object count
/// as equal, as CPython's identity test has them).
#[inline]
pub(super) fn items_compare(s: [V; 3], t: [V; 3], n: u8, kind: CompareKind) -> Option<bool> {
    for (x, y) in s.into_iter().zip(t).take(usize::from(n)) {
        if let (V::R(p), V::R(q)) = (x, y) {
            if std::ptr::eq(p, q) {
                continue;
            }
            // SAFETY: as `norm` (live registers, nothing running).
            if !matches!(unsafe { (&*p, &*q) }, (Object::Str(_), Object::Str(_))) {
                return None;
            }
        }
        if !compare(x, y, CompareKind::Eq)? {
            return match kind {
                CompareKind::Eq => Some(false),
                CompareKind::NotEq => Some(true),
                _ => compare(x, y, kind),
            };
        }
    }
    Some(matches!(
        kind,
        CompareKind::LtE | CompareKind::Eq | CompareKind::GtE
    ))
}

/// What a `Tuple` op, or a `Seq` op building a list of one to three
/// items, builds: its register, its item registers (the first repeated
/// past `n`), `n`, and whether it's a list.
fn built_items(op: Op) -> Option<(u8, [u8; 3], u8, bool)> {
    match op {
        Op::Tuple { dst, a, b, c, n } => Some((dst, [a, b, c], n, false)),
        Op::Seq { at, n, list: true } if (1..=3).contains(&n) => {
            let item = |k: u8| if k < n { at.checked_add(k) } else { Some(at) };
            Some((at, [at, item(1)?, item(2)?], n, true))
        }
        _ => None,
    }
}

/// Registers a plan may address: the locals, then the operand stack.
const REGS: usize = 32;

/// Nested leaf calls evaluated within one evaluation at most this deep.
pub(crate) const NEST: u8 = 3;

/// One plan operation. Registers are `u8` indices below [`REGS`]; `pc`
/// is the source instruction (its inline caches and site slots), and
/// `name` its `co_names` index.
#[derive(Clone, Copy, Debug)]
enum Op {
    /// `regs[dst] = regs[src]`.
    Move {
        dst: u8,
        src: u8,
    },
    /// `regs[dst] = consts[k]`.
    Const {
        dst: u8,
        k: u16,
    },
    Global {
        dst: u8,
        pc: u16,
    },
    /// `regs[dst]` = the closure cell `idx`'s value (a free variable: a
    /// leaf has no cell variables of its own).
    Deref {
        dst: u8,
        idx: u8,
    },
    Attr {
        dst: u8,
        src: u8,
        pc: u16,
        name: u16,
    },
    /// The method-form load: `regs[dst]` the function, `regs[dst + 1]`
    /// the receiver (or the empty self slot for a class receiver).
    Method {
        dst: u8,
        src: u8,
        pc: u16,
        name: u16,
    },
    Compare {
        dst: u8,
        a: u8,
        b: u8,
        kind: u8,
    },
    Is {
        dst: u8,
        a: u8,
        b: u8,
        invert: bool,
    },
    Truth {
        dst: u8,
        src: u8,
    },
    Unary {
        dst: u8,
        src: u8,
        kind: u8,
    },
    Binary {
        dst: u8,
        a: u8,
        b: u8,
        kind: u8,
    },
    /// `regs[dst] = (regs[item] in regs[cont]) != invert` (see
    /// [`contains`]).
    Contains {
        dst: u8,
        item: u8,
        cont: u8,
        invert: bool,
    },
    /// `regs[dst] = regs[a][regs[b]]` (see [`subscr`]).
    Subscr {
        dst: u8,
        a: u8,
        b: u8,
    },
    /// `regs[dst] = format(regs[src], "")` (an f-string's plain
    /// `FORMAT_VALUE`) for a string, an int, a float, a bool or `None` (see
    /// [`text`]).
    Text {
        dst: u8,
        src: u8,
    },
    /// `regs[dst]` the `!s` (`kind` 1) or `!r` (2) conversion of
    /// `regs[src]`, an f-string's `CONVERT_VALUE` (see [`convert`]).
    Convert {
        dst: u8,
        src: u8,
        kind: u8,
    },
    /// Decline unless `regs[src]` is an exact tuple or list of `n` items
    /// (an `UNPACK_SEQUENCE`'s check, before its [`Op::Item`]s).
    Unpack {
        src: u8,
        n: u8,
    },
    /// `regs[dst] = regs[src][idx]` of a sequence [`Op::Unpack`] checked.
    Item {
        dst: u8,
        src: u8,
        idx: u8,
    },
    /// `regs[at]` a new list (`list`) or tuple of `regs[at..at + n]` (a
    /// `BUILD_LIST`, or a `BUILD_TUPLE` past [`Op::Tuple`]'s three items;
    /// at most [`SEQ_MAX`]; see [`new_seq`]).
    Seq {
        at: u8,
        n: u8,
        list: bool,
    },
    /// `regs[at]` a new dict of the `n` key and value pairs
    /// `regs[at..at + 2 * n]` (a dict literal's `BUILD_MAP`, at most
    /// [`MAP_MAX`] pairs; see [`new_map`]).
    Map {
        at: u8,
        n: u8,
    },
    /// `regs[at]` the strings `regs[at..at + n]` joined (an f-string's
    /// `BUILD_STRING`, at most [`JOIN_MAX`] pieces; see [`join`]).
    Join {
        at: u8,
        n: u8,
    },
    /// `regs[dst]` a new tuple of the first `n` (one to three) of
    /// `regs[a]`, `regs[b]`, `regs[c]`, held by the owned scratch (see
    /// [`new_tuple`]).
    Tuple {
        dst: u8,
        a: u8,
        b: u8,
        c: u8,
        n: u8,
    },
    /// `slice(regs[a], regs[b][, regs[c]])` (`n` bounds), its bounds
    /// plain ints or `None`, held by the owned scratch.
    Slice {
        dst: u8,
        a: u8,
        b: u8,
        c: u8,
        n: u8,
    },
    /// Exchange two registers.
    Swap {
        a: u8,
        b: u8,
    },
    /// Jump to op `target` when `regs[src]`'s truth is `when`.
    BranchIf {
        src: u8,
        when: bool,
        target: u16,
    },
    /// Jump to op `target` when `regs[src]` `is None` is `when`.
    BranchNone {
        src: u8,
        when: bool,
        target: u16,
    },
    Jump {
        target: u16,
    },
    /// `regs[at]` the callee, `regs[at + 1]` its self slot, then `argc`
    /// arguments; the result lands in `regs[at]`.
    Call {
        at: u8,
        argc: u8,
        pc: u16,
    },
    Return {
        src: u8,
    },
    /// `regs[dst]` a new empty list (`BUILD_LIST 0`) or, with `dict`,
    /// an empty dict (`BUILD_MAP 0`), held by the owned scratch.
    New {
        dst: u8,
        dict: bool,
    },
    /// Abandon the evaluation: the path reached an instruction the plan
    /// can't run.
    Decline,
    /// `raise X` (`RAISE_VARARGS 1`): declines, unless this is the step
    /// `Interpreter::leaf_python_step` asked for (see [`stop_ends_step`]),
    /// where a bare `raise StopIteration` ends it as exhausted.
    StopIter {
        src: u8,
    },
    /// An effect leaf's buffered `recv.name = val`.
    /// An effect leaf's `cont[key] = val` (see [`store_item`]), which
    /// lands at once: only where nothing after it can decline (`last`, set
    /// when the plan is built) and no attribute store waits in the buffer;
    /// anywhere else it declines.
    StoreItem {
        cont: u8,
        key: u8,
        val: u8,
        last: bool,
    },
    StoreAttr {
        recv: u8,
        val: u8,
        pc: u16,
        name: u16,
    },
    /// `regs[a].__class__ is regs[b].__class__` (`is not` with `invert`),
    /// the two reads (at `pa` and `pb`, of name `name`) fused with the
    /// test: two instances whose classes keep `object`'s `__class__`
    /// compare their classes, building no class objects (a dataclass's
    /// `__eq__`); anything else reads both and tests them as the three ops
    /// would.
    SameClass {
        dst: u8,
        a: u8,
        b: u8,
        invert: bool,
        pa: u16,
        pb: u16,
        name: u16,
    },
    /// `hash((regs[a], regs[b], regs[c]))` of the first `n` (see
    /// [`hash_items`]) with `regs[at]` the builtin `hash`, its result in
    /// `regs[at]`, building no tuple: a `Call` of a global named `hash` on
    /// the tuple the op before built. Any other callee declines.
    HashItems {
        at: u8,
        a: u8,
        b: u8,
        c: u8,
        n: u8,
    },
    /// `regs[dst] = (regs[a0], ..) <kind> (regs[b0], ..)`, the first `n`
    /// (one to three) registers of each, as a comparison of two tuples
    /// (see [`items_compare`]) building neither: two `BUILD_TUPLE n`s a
    /// `COMPARE_OP` reads.
    ItemsCompare {
        dst: u8,
        a0: u8,
        a1: u8,
        a2: u8,
        b0: u8,
        b1: u8,
        b2: u8,
        n: u8,
        kind: u8,
    },
}

impl Op {
    /// The registers this op writes (at most two).
    fn writes(self) -> [Option<u8>; 2] {
        match self {
            Op::Move { dst, .. }
            | Op::Const { dst, .. }
            | Op::Global { dst, .. }
            | Op::Deref { dst, .. }
            | Op::Attr { dst, .. }
            | Op::Compare { dst, .. }
            | Op::ItemsCompare { dst, .. }
            | Op::Is { dst, .. }
            | Op::Truth { dst, .. }
            | Op::Unary { dst, .. }
            | Op::Binary { dst, .. }
            | Op::Contains { dst, .. }
            | Op::Subscr { dst, .. }
            | Op::Text { dst, .. }
            | Op::Convert { dst, .. }
            | Op::Item { dst, .. }
            | Op::Tuple { dst, .. }
            | Op::Slice { dst, .. }
            | Op::New { dst, .. }
            | Op::SameClass { dst, .. } => [Some(dst), None],
            Op::Method { dst, .. } => [Some(dst), dst.checked_add(1)],
            Op::Swap { a, b } => [Some(a), Some(b)],
            Op::Call { at, .. }
            | Op::HashItems { at, .. }
            | Op::Join { at, .. }
            | Op::Seq { at, .. }
            | Op::Map { at, .. } => [Some(at), None],
            Op::BranchIf { .. }
            | Op::BranchNone { .. }
            | Op::Jump { .. }
            | Op::Return { .. }
            | Op::Unpack { .. }
            | Op::Decline
            | Op::StopIter { .. }
            | Op::StoreAttr { .. }
            | Op::StoreItem { .. } => [None, None],
        }
    }

    /// This op with every register `r` it names replaced by `f(r)`, for
    /// the ops that name only single registers (no runs); `None` for any
    /// other op or when `f` refuses a register.
    fn map_regs(self, f: impl Fn(u8) -> Option<u8>) -> Option<Op> {
        Some(match self {
            Op::Move { dst, src } => Op::Move {
                dst: f(dst)?,
                src: f(src)?,
            },
            Op::Const { dst, k } => Op::Const { dst: f(dst)?, k },
            Op::Global { dst, pc } => Op::Global { dst: f(dst)?, pc },
            Op::Deref { dst, idx } => Op::Deref { dst: f(dst)?, idx },
            Op::Attr { dst, src, pc, name } => Op::Attr {
                dst: f(dst)?,
                src: f(src)?,
                pc,
                name,
            },
            Op::Compare { dst, a, b, kind } => Op::Compare {
                dst: f(dst)?,
                a: f(a)?,
                b: f(b)?,
                kind,
            },
            Op::Is { dst, a, b, invert } => Op::Is {
                dst: f(dst)?,
                a: f(a)?,
                b: f(b)?,
                invert,
            },
            Op::Truth { dst, src } => Op::Truth {
                dst: f(dst)?,
                src: f(src)?,
            },
            Op::Unary { dst, src, kind } => Op::Unary {
                dst: f(dst)?,
                src: f(src)?,
                kind,
            },
            Op::Binary { dst, a, b, kind } => Op::Binary {
                dst: f(dst)?,
                a: f(a)?,
                b: f(b)?,
                kind,
            },
            Op::Subscr { dst, a, b } => Op::Subscr {
                dst: f(dst)?,
                a: f(a)?,
                b: f(b)?,
            },
            Op::Text { dst, src } => Op::Text {
                dst: f(dst)?,
                src: f(src)?,
            },
            Op::Tuple { dst, a, b, c, n } => Op::Tuple {
                dst: f(dst)?,
                a: f(a)?,
                b: f(b)?,
                c: f(c)?,
                n,
            },
            _ => return None,
        })
    }
}

/// A Python function's warm pure leaf, settled for a run of calls over one
/// argument each between which no code runs (`list(map(f, xs))`, a sort's
/// keys): see [`Interpreter::settled_leaf`]. Every call made
/// [`Interpreter::leaf_fast_call`]'s checks and counted itself, some 180
/// instructions, for an answer nothing between them could change.
#[cfg(feature = "jit")]
pub(crate) struct SettledLeaf<'f> {
    f: &'f crate::object::PyFunction,
    code: &'f CodeObject,
    ext: &'f CodeConstObjects,
    plan: &'f LeafPlan,
    native: &'f jit::Native,
    depth: usize,
    done: u64,
}

#[cfg(feature = "jit")]
impl SettledLeaf<'_> {
    /// `f(v)`, or `None` with nothing done: this call, and any after it,
    /// is [`Interpreter::leaf_fast_call`]'s.
    #[inline]
    pub(crate) fn call(&mut self, interp: &Interpreter, v: &Object) -> Option<Object> {
        let parts = (self.code, self.ext, self.plan, self.f);
        let args = [std::ptr::from_ref(v)];
        let r = match jit::run_native::<false>(interp, self.native, parts, &args, self.depth)?? {
            LeafRet::Borrowed(v) => to_object(v)?,
            LeafRet::Owned(o) => o,
        };
        self.done += 1;
        Some(r)
    }
}

/// (The run's calls join the code's counts.)
#[cfg(feature = "jit")]
impl Drop for SettledLeaf<'_> {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.done > 0 {
            self.code.jit_hint.note_leaf_hit();
            let tries = self.ext.leaf_tries.load(Relaxed);
            if (tries & 0xFFFF_FFFF) + self.done < u64::from(u32::MAX) {
                self.ext.leaf_tries.store(tries + self.done, Relaxed);
            }
        }
    }
}

impl Interpreter {
    /// Whether plan value `v` is the builtin `hash`.
    #[inline]
    pub(super) fn is_builtin_hash(&self, v: V) -> bool {
        // SAFETY: as `norm`.
        matches!(v, V::R(p) if self.is_builtin_hash_obj(unsafe { &*p }))
    }
}

/// The Python hash of a tuple of the first `n` of `items` when each item
/// hashes natively, running no code (see [`hash_item`]); `None` otherwise.
#[inline]
pub(super) fn hash_items(items: [V; 3], n: u8) -> Option<i64> {
    let mut h = crate::object::TupleHasher::new();
    for v in &items[..usize::from(n)] {
        h.push(hash_item(*v)?);
    }
    Some(h.finish(usize::from(n)))
}

/// One tuple item's hash, when it runs no code and can't fail: a native
/// scalar (not a NaN, which hashes by identity), a `str` or `bytes`, a
/// tuple of such ([`crate::seqiter::plain_hashable`]), or an instance
/// hashed by identity.
#[inline]
pub(super) fn hash_item(v: V) -> Option<i64> {
    match v {
        V::I(i) => Some(crate::object::py_hash_long_i64(i)),
        V::B(b) => Some(i64::from(b)),
        V::N => crate::object::py_hash_value(&Object::None),
        V::F(x) if !x.is_nan() => Some(crate::object::py_hash_double(x)),
        // SAFETY: as `norm` (a register's borrowed object outlives the
        // evaluation).
        V::R(p) => match unsafe { &*p } {
            Object::Int(i) => Some(crate::object::py_hash_long_i64(*i)),
            Object::Str(s) => Some(crate::shared_value::SharedStr::hash_cached(s)),
            o @ Object::Instance(i) => (i.native.get().is_none()
                && i.class_dunder(crate::types::Dunder::Hash).object_owner())
            .then(|| crate::object::identity_hash(o)),
            // (A cached tuple hash calls no element's hash.)
            Object::Tuple(t) if t.cached_hash().is_some() => t.cached_hash(),
            o if crate::seqiter::plain_hashable(o, 1) => crate::object::py_hash_value(o),
            _ => None,
        },
        _ => None,
    }
}

/// `len(v)` of an exact `str`, `list`, `tuple` or `dict`, read in line as
/// the `Len` leaf kind reads it (anything else: `None`, for that call).
#[inline]
pub(super) fn len_item(v: V) -> Option<i64> {
    // SAFETY: as `norm` (a register's borrowed object outlives the
    // evaluation).
    let n = match v {
        V::R(p) => match unsafe { &*p } {
            Object::Str(s) => crate::object::str_char_len(s),
            // SAFETY (both peeks): guard-free reads that run no code, as
            // the evaluation's other reads are.
            Object::List(l) => match unsafe { l.peek() } {
                Some(xs) => xs.len(),
                None => l.try_borrow().ok()?.len(),
            },
            Object::Tuple(t) => t.len(),
            Object::Dict(d) => match unsafe { d.peek() } {
                Some(m) => m.len(),
                None => d.try_borrow().ok()?.len(),
            },
            _ => return None,
        },
        _ => return None,
    };
    i64::try_from(n).ok()
}

/// A leaf body, translated (see the module docs).
pub(crate) struct LeafPlan {
    ops: Box<[Op]>,
    /// The loaded constants, normalized. A heap constant points into the
    /// code extension's materialized constants, which outlive the plan.
    consts: Box<[V]>,
    /// Arguments, copied into the first registers on entry.
    nargs: u8,
    /// Registers the plan uses (the locals, then its deepest stack).
    nregs: u8,
    /// Every attribute store goes to the first argument (never
    /// reassigned), each to a different name: the buffered stores share
    /// one receiver and each is the latest to its attribute.
    unique_stores: bool,
    /// The plan calls something (a `Call` operation).
    calls: bool,
    /// Evaluations so far, toward compiling the plan (see [`jit`]).
    #[cfg(feature = "jit")]
    runs: std::sync::atomic::AtomicU32,
    /// The native code for a pure and an effect evaluation, once compiled
    /// (`None` inside: the plan stays interpreted).
    #[cfg(feature = "jit")]
    native: [std::sync::OnceLock<Option<jit::Native>>; 2],
}

// SAFETY: the constants' pointers name the code extension's immutable
// materialized constants (`Object`s shared the way the extension itself
// shares them); a plan is only read.
unsafe impl Send for LeafPlan {}
// SAFETY: as above.
unsafe impl Sync for LeafPlan {}

/// A value on the translator's abstract operand stack: the register
/// that holds it. A stack position's own register is `nl + position`;
/// a local's value is read in place from the local's register until
/// something would overwrite it.
type Opnd = u8;

struct Builder<'a> {
    code: &'a CodeObject,
    ext: &'a CodeConstObjects,
    ops: Vec<Op>,
    consts: Vec<V>,
    /// Number of locals (registers below it).
    nl: usize,
    stack: Vec<Opnd>,
    /// The names stored into so far, while every store goes to the
    /// first argument (see [`LeafPlan::unique_stores`]); `None` once one
    /// doesn't.
    stored: Option<Vec<u32>>,
    /// Locals definitely assigned on the current path (bit per local).
    assigned: u32,
    /// Per bytecode target: the stack depth and assigned set on the
    /// edges seen so far.
    targets: crate::fasthash::FxHashMap<usize, (usize, u32)>,
    /// `(op index, bytecode target)` of every emitted jump.
    fixups: Vec<(usize, usize)>,
    /// The branches that decline when taken.
    declines: Vec<usize>,
    /// The op index each bytecode instruction starts at.
    starts: Vec<u16>,
    /// The last attribute store on this straight line of code, while its
    /// registers hold what it stored: receiver, name, value (see
    /// [`Builder::forwarded`]).
    fresh: Option<(u8, u16, u8)>,
    /// The registers whose attributes this straight line has read since
    /// they were written (bit per register).
    read: u32,
    /// The register each one copies, itself for none (`self.n += 1` works
    /// on a copy of `self`).
    copies: [u8; REGS],
    /// The ops `fresh`, `read` and `copies` account for.
    seen: usize,
    /// One past the highest register handed out.
    top: std::cell::Cell<usize>,
}

impl Builder<'_> {
    fn slot(&self, pos: usize) -> Option<u8> {
        let r = self.nl + pos;
        self.top.set(self.top.get().max(r + 1));
        (r < REGS).then_some(r as u8)
    }

    fn push_new(&mut self) -> Option<u8> {
        let r = self.slot(self.stack.len())?;
        self.stack.push(r);
        Some(r)
    }

    fn pop(&mut self) -> Option<Opnd> {
        self.stack.pop()
    }

    /// Put every stack entry in its own position's register.
    fn canonicalize(&mut self) -> Option<()> {
        for pos in 0..self.stack.len() {
            let own = self.slot(pos)?;
            if self.stack[pos] != own {
                // Entries only ever name locals or their own position
                // (see `swap` and `copy`), so this write clobbers none.
                self.ops.push(Op::Move {
                    dst: own,
                    src: self.stack[pos],
                });
                self.stack[pos] = own;
            }
        }
        Some(())
    }

    /// Before local `i` is overwritten: every stack entry still reading
    /// it moves into its own position's register.
    fn release_local(&mut self, i: u8) -> Option<()> {
        for pos in 0..self.stack.len() {
            if self.stack[pos] == i {
                let own = self.slot(pos)?;
                self.ops.push(Op::Move { dst: own, src: i });
                self.stack[pos] = own;
            }
        }
        Some(())
    }

    fn load_local(&mut self, i: u32) -> Option<()> {
        let i = i as usize;
        if i >= self.nl || self.assigned & (1 << i) == 0 {
            return None;
        }
        self.stack.push(i as u8);
        Some(())
    }

    fn store_local(&mut self, i: u32) -> Option<()> {
        let i = i as usize;
        if i >= self.nl {
            return None;
        }
        let src = self.pop()?;
        if src != i as u8 {
            self.release_local(i as u8)?;
            self.ops.push(Op::Move { dst: i as u8, src });
        }
        if i == 0 {
            // The first argument no longer names one receiver.
            self.stored = None;
        }
        self.assigned |= 1 << i;
        Some(())
    }

    fn constant(&mut self, v: V) -> Option<()> {
        let k = u16::try_from(self.consts.len()).ok()?;
        self.consts.push(v);
        let dst = self.push_new()?;
        self.ops.push(Op::Const { dst, k });
        Some(())
    }

    /// Forget what the line of code up to here has shown: another path
    /// may arrive, or its ops were rewritten.
    fn forget(&mut self) {
        (self.fresh, self.read, self.seen) = (None, 0, self.ops.len());
        self.copies = std::array::from_fn(|r| r as u8);
    }

    /// The first register that holds what `r` does.
    fn copied(&self, r: u8) -> u8 {
        self.copies[usize::from(r)]
    }

    /// Bring `fresh`, `read` and `copies` up to the ops emitted since they
    /// were.
    fn account(&mut self) {
        for op in &self.ops[self.seen.min(self.ops.len())..] {
            let copies = self.copies;
            let of = |r: u8| copies[usize::from(r)];
            // (A read through a copy is one of what it copies.)
            if let Op::Attr { src, .. } = *op {
                self.read |= 1 << of(src);
            }
            for r in op.writes().into_iter().flatten() {
                self.read &= !(1 << r);
                for (q, c) in self.copies.iter_mut().enumerate() {
                    if *c == r || q == usize::from(r) {
                        *c = q as u8;
                    }
                }
                if self
                    .fresh
                    .is_some_and(|(recv, _, val)| r == recv || r == val)
                {
                    self.fresh = None;
                }
            }
            match *op {
                Op::Move { dst, src } if of(src) != dst => {
                    self.copies[usize::from(dst)] = of(src);
                }
                Op::Swap { a, b } => {
                    let (x, y) = (of(a), of(b));
                    if x != a && x != b {
                        self.copies[usize::from(b)] = x;
                    }
                    if y != a && y != b {
                        self.copies[usize::from(a)] = y;
                    }
                }
                Op::StoreAttr {
                    recv, val, name, ..
                } => self.fresh = Some((of(recv), name, val)),
                // (A call or a store into a container changes no
                // attribute: a leaf's only stores are its own.)
                _ => {}
            }
        }
        self.seen = self.ops.len();
    }

    /// The register that holds what `src.name` reads, where the code just
    /// stored it there (`self.n += 1`, `return self.n`): the value read
    /// again is the one stored, no other attribute store between. Only
    /// past a read of `src`'s attributes on the same path: one that went
    /// through means the class keeps `object`'s `__getattribute__` (the
    /// plan declines any other).
    fn forwarded(&mut self, src: u8, name: u16) -> Option<u8> {
        self.account();
        let src = self.copied(src);
        let (recv, n, val) = self.fresh?;
        (recv == src && n == name && self.read & (1 << src) != 0).then_some(val)
    }

    /// Record a jump edge to bytecode `target` with the current state
    /// (already canonical), and emit its fixup.
    fn edge(&mut self, target: usize) -> Option<()> {
        let state = (self.stack.len(), self.assigned);
        match self.targets.get_mut(&target) {
            Some((depth, assigned)) => {
                if *depth != state.0 {
                    return None;
                }
                *assigned &= state.1;
            }
            None => {
                self.targets.insert(target, state);
            }
        }
        self.fixups.push((self.ops.len() - 1, target));
        Some(())
    }

    /// At an `IS_OP`: the two ops just emitted, when they read `__class__`
    /// of two locals into the two operands (`other.__class__ is
    /// self.__class__`), as `(a, b, pa, pb, name)` for a `SameClass`.
    fn class_reads(&self) -> Option<(u8, u8, u16, u16, u16)> {
        let n = self.ops.len();
        let depth = self.stack.len();
        if n < 2 || depth < 2 {
            return None;
        }
        let (
            Op::Attr {
                dst: d1,
                src: s1,
                pc: p1,
                name: n1,
            },
            Op::Attr {
                dst: d2,
                src: s2,
                pc: p2,
                name: n2,
            },
        ) = (self.ops[n - 2], self.ops[n - 1])
        else {
            return None;
        };
        let locals = usize::from(s1) < self.nl && usize::from(s2) < self.nl;
        let operands = self.stack[depth - 2] == d1 && self.stack[depth - 1] == d2;
        let class = n1 == n2
            && self
                .code
                .names
                .get(usize::from(n1))
                .is_some_and(|n| n.as_str() == "__class__");
        (locals && operands && class).then_some((s1, s2, p1, p2, n1))
    }

    /// At a `COMPARE_OP` (bytecode `pc`) of registers `a` and `b`: when
    /// each is a tuple (or each a list) of the same length a `Tuple` op
    /// (a `Seq` op) built, the second the op just emitted and the ops since the first straight-line code
    /// that renaming can move (no jump, branch or jump target between),
    /// replace the first with nothing and the second with an
    /// [`Op::ItemsCompare`] into `dst`. The ops between move up past the
    /// registers the first tuple's items may sit in, so those stay put.
    /// Whether it fused.
    fn fuse_items_compare(&mut self, pc: usize, dst: u8, a: u8, b: u8, kind: u8) -> bool {
        let Some((bd, [b0, b1, b2], items, blist)) = self.ops.last().copied().and_then(built_items)
        else {
            return false;
        };
        let n = self.ops.len();
        if bd != b || a >= b {
            return false;
        }
        let Some(ai) = self.ops[..n - 1]
            .iter()
            .rposition(|op| op.writes().contains(&Some(a)))
        else {
            return false;
        };
        let Some((_, [a0, a1, a2], an, alist)) = built_items(self.ops[ai]) else {
            return false;
        };
        // (Two lists, or two tuples, of one length: their comparisons are
        // the same item by item.)
        if an != items || alist != blist {
            return false;
        }
        // (The first tuple's items sit in locals or the `items` registers
        // from `a`; what the ops between write moves above those.)
        let by = items - 1;
        let read = [a0, a1, a2];
        let read = &read[..usize::from(items)];
        let jumps = self.ops[ai..].iter().any(|op| {
            matches!(
                op,
                Op::Jump { .. } | Op::BranchIf { .. } | Op::BranchNone { .. }
            )
        });
        let landing = self
            .targets
            .keys()
            .any(|&t| t <= pc && self.starts.get(t).is_some_and(|&s| usize::from(s) > ai));
        if jumps || landing {
            return false;
        }
        // (Registers above `a` move up `by`; the tuple's own register,
        // read nowhere now, may not appear.)
        let top = std::cell::Cell::new(0usize);
        let shift = |r: u8| match r.cmp(&a) {
            std::cmp::Ordering::Less => Some(r),
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Greater => {
                let r = r.checked_add(by).filter(|&r| usize::from(r) < REGS)?;
                top.set(top.get().max(usize::from(r) + 1));
                Some(r)
            }
        };
        let mut moved = Vec::with_capacity(n - 1 - ai);
        for op in &self.ops[ai + 1..n - 1] {
            let Some(op) = op.map_regs(shift) else {
                return false;
            };
            // (A walrus store into a local the first tuple read.)
            if op.writes().iter().flatten().any(|r| read.contains(r)) {
                return false;
            }
            moved.push(op);
        }
        let (Some(b0), Some(b1), Some(b2)) = (shift(b0), shift(b1), shift(b2)) else {
            return false;
        };
        self.top.set(self.top.get().max(top.get()));
        self.ops[ai] = Op::Move { dst: a, src: a };
        self.ops.truncate(ai + 1);
        self.ops.extend(moved);
        self.ops.push(Op::ItemsCompare {
            dst,
            a0,
            a1,
            a2,
            b0,
            b1,
            b2,
            n: items,
            kind,
        });
        true
    }

    /// At a one-argument `CALL` (bytecode `pc`): the `Tuple` op just
    /// emitted, when it built the argument and the callee is the global
    /// `hash` loaded (with its empty self slot) in straight-line code since
    /// (no jump, branch or jump target between), so the two fuse into a
    /// `HashItems`.
    fn hash_of_tuple(&self, pc: usize) -> Option<Op> {
        let depth = self.stack.len();
        let tuple = *self.ops.last()?;
        let Op::Tuple { dst, .. } = tuple else {
            return None;
        };
        if self.stack.last() != Some(&dst) || depth < 3 {
            return None;
        }
        let callee = self.stack[depth - 3];
        let body = &self.ops[..self.ops.len() - 1];
        let gi = body
            .iter()
            .rposition(|op| op.writes().contains(&Some(callee)))?;
        let Op::Global { pc: gpc, .. } = body[gi] else {
            return None;
        };
        let gpc = usize::from(gpc);
        let ins = self.code.instructions.get(gpc)?;
        let straight = body[gi..].iter().all(|op| {
            !matches!(
                op,
                Op::Jump { .. } | Op::BranchIf { .. } | Op::BranchNone { .. }
            )
        }) && !self.targets.keys().any(|&t| gpc < t && t <= pc);
        // (The self slot the empty one: `PUSH_NULL`'s constant, or the one
        // a `LOAD_GLOBAL` pushed with its null.)
        let null_slot = self.stack[depth - 2];
        let null = body
            .iter()
            .rposition(|op| op.writes().contains(&Some(null_slot)))
            .is_some_and(|i| {
                matches!(body[i], Op::Const { k, .. }
                    if matches!(self.consts.get(usize::from(k)), Some(V::Null)))
            });
        (matches!(ins.op, OpCode::LoadGlobal | OpCode::LoadGlobalPushNull)
            && self
                .code
                .names
                .get(ins.arg as usize)
                .is_some_and(|n| n.as_str() == "hash")
            && straight
            && null)
            .then_some(tuple)
    }

    /// Translate the instruction at `pc`: whether control falls through
    /// to the next one. `None` for one the plan can't express (the
    /// caller rolls back what it emitted and declines on that path).
    fn step(&mut self, pc: usize, ins: weavepy_compiler::Instruction) -> Option<bool> {
        let arg = ins.arg;
        match ins.op {
            OpCode::Resume | OpCode::Nop | OpCode::NotTaken | OpCode::CopyFreeVars => {}
            OpCode::LoadDeref => {
                let dst = self.push_new()?;
                self.ops.push(Op::Deref {
                    dst,
                    idx: u8::try_from(arg).ok()?,
                });
            }
            OpCode::LoadFast | OpCode::LoadFastBorrow | OpCode::LoadFastCheck => {
                self.load_local(arg)?;
            }
            OpCode::LoadFastLoadFast | OpCode::LoadFastBorrowLoadFastBorrow => {
                self.load_local(arg >> 4)?;
                self.load_local(arg & 15)?;
            }
            OpCode::StoreFast => self.store_local(arg)?,
            OpCode::StoreFastLoadFast => {
                self.store_local(arg >> 4)?;
                self.load_local(arg & 15)?;
            }
            OpCode::StoreFastStoreFast => {
                self.store_local(arg >> 4)?;
                self.store_local(arg & 15)?;
            }
            OpCode::LoadConst => {
                let v = norm(self.ext.objects.get(arg as usize)?);
                self.constant(v)?;
            }
            OpCode::LoadSmallInt => self.constant(V::I(i64::from(arg)))?,
            OpCode::PushNull => self.constant(V::Null)?,
            OpCode::BuildList | OpCode::BuildMap if arg == 0 => {
                let dst = self.push_new()?;
                self.ops.push(Op::New {
                    dst,
                    dict: ins.op == OpCode::BuildMap,
                });
            }
            // A list literal, or a tuple past `Op::Tuple`'s three items,
            // built from their own registers.
            OpCode::BuildList | OpCode::BuildTuple
                if (1..=SEQ_MAX).contains(&(arg as usize))
                    && (ins.op == OpCode::BuildList || arg > 3) =>
            {
                let n = arg as usize;
                let depth = self.stack.len();
                if depth < n {
                    return None;
                }
                self.canonicalize()?;
                self.stack.truncate(depth - n);
                let at = self.push_new()?;
                self.ops.push(Op::Seq {
                    at,
                    n: n as u8,
                    list: ins.op == OpCode::BuildList,
                });
            }
            // A dict literal's pairs, built from their own registers.
            OpCode::BuildMap if (1..=MAP_MAX).contains(&(arg as usize)) => {
                let n = arg as usize;
                let depth = self.stack.len();
                if depth < 2 * n {
                    return None;
                }
                self.canonicalize()?;
                self.stack.truncate(depth - 2 * n);
                let at = self.push_new()?;
                self.ops.push(Op::Map { at, n: n as u8 });
            }
            OpCode::LoadGlobal => {
                let dst = self.push_new()?;
                self.ops.push(Op::Global {
                    dst,
                    pc: u16::try_from(pc).ok()?,
                });
            }
            OpCode::LoadGlobalPushNull => {
                let dst = self.push_new()?;
                self.ops.push(Op::Global {
                    dst,
                    pc: u16::try_from(pc).ok()?,
                });
                self.constant(V::Null)?;
            }
            OpCode::LoadAttr => {
                let src = self.pop()?;
                if let Some(val) = self.forwarded(src, u16::try_from(arg).ok()?) {
                    let dst = self.push_new()?;
                    if dst != val {
                        self.ops.push(Op::Move { dst, src: val });
                    }
                    return Some(true);
                }
                let dst = self.push_new()?;
                self.ops.push(Op::Attr {
                    dst,
                    src,
                    pc: u16::try_from(pc).ok()?,
                    name: u16::try_from(arg).ok()?,
                });
            }
            OpCode::LoadMethodAttr => {
                let src = self.pop()?;
                let dst = self.push_new()?;
                self.push_new()?;
                self.ops.push(Op::Method {
                    dst,
                    src,
                    pc: u16::try_from(pc).ok()?,
                    name: u16::try_from(arg).ok()?,
                });
            }
            OpCode::CompareOp => {
                let b = self.pop()?;
                let a = self.pop()?;
                let dst = self.push_new()?;
                let kind = (arg & !weavepy_compiler::COMPARE_OP_TO_BOOL_FLAG) as u8;
                if kind > CompareKind::GtE as u8 {
                    return None;
                }
                if self.fuse_items_compare(pc, dst, a, b, kind) {
                    // (Ops accounted for were rewritten.)
                    self.forget();
                } else {
                    self.ops.push(Op::Compare { dst, a, b, kind });
                }
            }
            // (`x in self.items`, a `__contains__`'s body.)
            OpCode::ContainsOp => {
                let cont = self.pop()?;
                let item = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Contains {
                    dst,
                    item,
                    cont,
                    invert: arg == 1,
                });
            }
            OpCode::IsOp => {
                if let Some((a, b, pa, pb, name)) = self.class_reads() {
                    self.ops.truncate(self.ops.len() - 2);
                    self.pop()?;
                    self.pop()?;
                    let dst = self.push_new()?;
                    self.ops.push(Op::SameClass {
                        dst,
                        a,
                        b,
                        invert: arg == 1,
                        pa,
                        pb,
                        name,
                    });
                    return Some(true);
                }
                let b = self.pop()?;
                let a = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Is {
                    dst,
                    a,
                    b,
                    invert: arg == 1,
                });
            }
            OpCode::ToBool => {
                let src = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Truth { dst, src });
            }
            OpCode::UnaryOp => {
                let src = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Unary {
                    dst,
                    src,
                    kind: arg as u8,
                });
            }
            OpCode::BinaryOp => {
                let b = self.pop()?;
                let a = self.pop()?;
                let dst = self.push_new()?;
                // (The in-place flag sits above the kind's byte, and
                // means nothing for the scalars this runs.)
                self.ops.push(Op::Binary {
                    dst,
                    a,
                    b,
                    kind: arg as u8,
                });
            }
            OpCode::BinarySubscr => {
                let b = self.pop()?;
                let a = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Subscr { dst, a, b });
            }
            // An f-string's `!s` or `!r`.
            OpCode::ConvertValue if arg == 1 || arg == 2 => {
                let src = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Convert {
                    dst,
                    src,
                    kind: arg as u8,
                });
            }
            // `a, b = pair` of an exact tuple or list: its length checked,
            // then its items read into the registers they take, the
            // highest first (the lowest is the sequence's own when it sat
            // on the stack, read last).
            OpCode::UnpackSequence if (1..=UNPACK_MAX).contains(&(arg as usize)) => {
                let n = arg as usize;
                let src = self.pop()?;
                self.ops.push(Op::Unpack { src, n: n as u8 });
                let mut dsts = [0u8; UNPACK_MAX];
                for d in dsts.iter_mut().take(n) {
                    *d = self.push_new()?;
                }
                // (The stack's top is the first item.)
                for k in (0..n).rev() {
                    self.ops.push(Op::Item {
                        dst: dsts[k],
                        src,
                        idx: (n - 1 - k) as u8,
                    });
                }
            }
            // An f-string's plain conversion (no `!r`, no spec).
            OpCode::FormatValue if arg == 0 => {
                // (A conversion's string, `!r` or `!s` just before, is
                // its own text: nothing to do.)
                let converted = matches!(
                    (self.ops.last(), self.stack.last()),
                    (Some(Op::Convert { dst, .. }), Some(top)) if dst == top
                );
                if !converted {
                    let src = self.pop()?;
                    let dst = self.push_new()?;
                    self.ops.push(Op::Text { dst, src });
                }
            }
            // An f-string's pieces (each a string: a constant or a
            // `FORMAT_VALUE`'s text), joined from their own registers.
            OpCode::BuildString if (1..=JOIN_MAX).contains(&(arg as usize)) => {
                let n = arg as usize;
                let depth = self.stack.len();
                if depth < n {
                    return None;
                }
                if n == 1 {
                    let src = self.pop()?;
                    let dst = self.push_new()?;
                    self.ops.push(Op::Text { dst, src });
                } else {
                    self.canonicalize()?;
                    self.stack.truncate(depth - n);
                    let at = self.push_new()?;
                    self.ops.push(Op::Join {
                        at,
                        n: u8::try_from(n).ok()?,
                    });
                }
            }
            // (`return (x, 1)`, a key function's pair: the items are read
            // before the tuple's register, their lowest, is written.)
            OpCode::BuildTuple if (1..=3).contains(&arg) => {
                let n = arg as usize;
                let at = self.stack.len().checked_sub(n)?;
                let items: Vec<Opnd> = self.stack[at..].to_vec();
                self.stack.truncate(at);
                let dst = self.push_new()?;
                let item = |k: usize| items.get(k).copied().unwrap_or(items[0]);
                self.ops.push(Op::Tuple {
                    dst,
                    a: item(0),
                    b: item(1),
                    c: item(2),
                    n: n as u8,
                });
            }
            // (`w[::-1]`, a key function's reversal.)
            // `seq[a:b]` of bounds the compiler didn't fold: the slice made
            // in the register above the sequence's, then the sequence
            // subscripted by it (each op reads its operands before writing
            // its result).
            OpCode::BinarySlice => {
                let stop = self.pop()?;
                let start = self.pop()?;
                let sl = self.push_new()?;
                self.ops.push(Op::Slice {
                    dst: sl,
                    a: start,
                    b: stop,
                    c: start,
                    n: 2,
                });
                let sl = self.pop()?;
                let seq = self.pop()?;
                let dst = self.push_new()?;
                self.ops.push(Op::Subscr { dst, a: seq, b: sl });
            }
            OpCode::BuildSlice if matches!(arg, 2 | 3) => {
                let n = arg as usize;
                let at = self.stack.len().checked_sub(n)?;
                let items: Vec<Opnd> = self.stack[at..].to_vec();
                self.stack.truncate(at);
                let dst = self.push_new()?;
                let item = |k: usize| items.get(k).copied().unwrap_or(items[0]);
                self.ops.push(Op::Slice {
                    dst,
                    a: item(0),
                    b: item(1),
                    c: item(2),
                    n: n as u8,
                });
            }
            OpCode::CopyTop => {
                let n = (arg as usize).max(1);
                let depth = self.stack.len();
                if n > depth {
                    return None;
                }
                let src = self.stack[depth - n];
                let dst = self.push_new()?;
                self.ops.push(Op::Move { dst, src });
            }
            OpCode::Swap => {
                let n = arg as usize;
                let depth = self.stack.len();
                if n < 2 || n > depth {
                    return None;
                }
                // Both entries move into their own registers first, so
                // the exchange keeps every entry in its own position.
                let (lo, hi) = (depth - n, depth - 1);
                for pos in [lo, hi] {
                    let own = self.slot(pos)?;
                    if self.stack[pos] != own {
                        self.ops.push(Op::Move {
                            dst: own,
                            src: self.stack[pos],
                        });
                        self.stack[pos] = own;
                    }
                }
                self.ops.push(Op::Swap {
                    a: self.stack[lo],
                    b: self.stack[hi],
                });
            }
            OpCode::PopTop => {
                self.pop()?;
            }
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone => {
                // The condition is a local or its own position's
                // register, which lies above the remaining entries:
                // canonicalizing them writes neither.
                let src = self.pop()?;
                self.canonicalize()?;
                let target = pc + 1 + arg as usize;
                self.ops.push(match ins.op {
                    OpCode::PopJumpIfFalse => Op::BranchIf {
                        src,
                        when: false,
                        target: 0,
                    },
                    OpCode::PopJumpIfTrue => Op::BranchIf {
                        src,
                        when: true,
                        target: 0,
                    },
                    OpCode::PopJumpIfNone => Op::BranchNone {
                        src,
                        when: true,
                        target: 0,
                    },
                    _ => Op::BranchNone {
                        src,
                        when: false,
                        target: 0,
                    },
                });
                self.edge(target)?;
            }
            // (Taken, a monitoring tool waits for it: the evaluation
            // declines.)
            OpCode::HalfJumpIfFalse
            | OpCode::HalfJumpIfTrue
            | OpCode::HalfJumpIfNone
            | OpCode::HalfJumpIfNotNone => {
                let src = self.pop()?;
                self.canonicalize()?;
                self.declines.push(self.ops.len());
                self.ops.push(match ins.op {
                    OpCode::HalfJumpIfFalse | OpCode::HalfJumpIfTrue => Op::BranchIf {
                        src,
                        when: ins.op == OpCode::HalfJumpIfTrue,
                        target: 0,
                    },
                    _ => Op::BranchNone {
                        src,
                        when: ins.op == OpCode::HalfJumpIfNone,
                        target: 0,
                    },
                });
            }
            OpCode::JumpForward => {
                self.canonicalize()?;
                self.ops.push(Op::Jump { target: 0 });
                self.edge(pc + 1 + arg as usize)?;
                return Some(false);
            }
            OpCode::Call => {
                let argc = arg as usize;
                let depth = self.stack.len();
                if depth < argc + 2 {
                    return None;
                }
                if argc == 1 {
                    if let Some(Op::Tuple { a, b, c, n, .. }) = self.hash_of_tuple(pc) {
                        self.ops.pop();
                        self.canonicalize()?;
                        self.stack.truncate(depth - 3);
                        let at = self.push_new()?;
                        self.ops.push(Op::HashItems { at, a, b, c, n });
                        return Some(true);
                    }
                }
                self.canonicalize()?;
                let at = depth - argc - 2;
                self.stack.truncate(at);
                let r = self.push_new()?;
                self.ops.push(Op::Call {
                    at: r,
                    argc: u8::try_from(argc).ok()?,
                    pc: u16::try_from(pc).ok()?,
                });
            }
            OpCode::ReturnValue => {
                let src = self.pop()?;
                self.ops.push(Op::Return { src });
                return Some(false);
            }
            OpCode::RaiseVarargs if arg == 1 => {
                let src = self.pop()?;
                self.ops.push(Op::StopIter { src });
                return Some(false);
            }
            // `cont[key] = val` (stack: value, container, key on top).
            OpCode::StoreSubscr => {
                let key = self.pop()?;
                let cont = self.pop()?;
                let val = self.pop()?;
                self.ops.push(Op::StoreItem {
                    cont,
                    key,
                    val,
                    last: false,
                });
            }
            OpCode::StoreAttr => {
                let recv = self.pop()?;
                self.account();
                let recv = self.copied(recv);
                let val = self.pop()?;
                if let Some(names) = &mut self.stored {
                    if recv != 0 || names.contains(&arg) {
                        self.stored = None;
                    } else {
                        names.push(arg);
                    }
                }
                self.ops.push(Op::StoreAttr {
                    recv,
                    val,
                    pc: u16::try_from(pc).ok()?,
                    name: u16::try_from(arg).ok()?,
                });
            }
            _ => return None,
        }
        Some(true)
    }

    fn build(mut self) -> Option<LeafPlan> {
        let instrs = &self.code.instructions;
        // Whether the previous instruction falls through to this one.
        let mut live = true;
        #[allow(clippy::needless_range_loop)]
        for pc in 0..instrs.len() {
            if let Some(&(depth, assigned)) = self.targets.get(&pc) {
                if live {
                    // A fallthrough into a merge point arrives canonical
                    // (its moves run before the point the jumps land on).
                    self.canonicalize()?;
                    if self.stack.len() != depth {
                        return None;
                    }
                    self.assigned &= assigned;
                } else {
                    self.assigned = assigned;
                }
                self.stack.clear();
                for pos in 0..depth {
                    let r = self.slot(pos)?;
                    self.stack.push(r);
                }
                live = true;
            }
            self.starts.push(u16::try_from(self.ops.len()).ok()?);
            if self.targets.contains_key(&pc) {
                self.forget();
            }
            if !live {
                // Unreachable code: nothing jumps here.
                continue;
            }
            let mark = (self.ops.len(), self.fixups.len(), self.declines.len());
            match self.step(pc, instrs[pc]) {
                Some(next) => live = next,
                None => {
                    // The path that reaches this instruction declines
                    // (the old evaluator's behaviour: only a path that
                    // runs an unsupported instruction abandons).
                    self.ops.truncate(mark.0);
                    self.fixups.truncate(mark.1);
                    self.declines.truncate(mark.2);
                    self.forget();
                    self.ops.push(Op::Decline);
                    live = false;
                }
            }
        }
        // Every path ends in a return or a jump: the runner never steps
        // past the last op.
        if live || self.ops.is_empty() {
            return None;
        }
        if !self.declines.is_empty() {
            let to = u16::try_from(self.ops.len()).ok()?;
            self.ops.push(Op::Decline);
            for &at in &self.declines {
                if let Op::BranchIf { target, .. } | Op::BranchNone { target, .. } =
                    &mut self.ops[at]
                {
                    *target = to;
                }
            }
        }
        for &(at, target) in &self.fixups {
            let to = *self.starts.get(target)?;
            if usize::from(to) >= self.ops.len() {
                return None;
            }
            match &mut self.ops[at] {
                Op::BranchIf { target, .. }
                | Op::BranchNone { target, .. }
                | Op::Jump { target } => {
                    *target = to;
                }
                _ => return None,
            }
        }
        // (A subscript store lands only where nothing after it declines,
        // decided once the jumps know their targets.)
        for i in 0..self.ops.len() {
            if matches!(self.ops[i], Op::StoreItem { .. }) {
                let after = infallible_after(&self.ops, i);
                if let Op::StoreItem { last, .. } = &mut self.ops[i] {
                    *last = after;
                }
            }
        }
        let calls = self.ops.iter().any(|op| matches!(op, Op::Call { .. }));
        Some(LeafPlan {
            calls,
            ops: self.ops.into_boxed_slice(),
            consts: self.consts.into_boxed_slice(),
            nargs: u8::try_from(crate::leaf_arity(self.code)).ok()?,
            nregs: u8::try_from(self.top.get().clamp(self.nl, REGS)).ok()?,
            unique_stores: self.stored.is_some() && self.code.arg_count > 0,
            #[cfg(feature = "jit")]
            runs: std::sync::atomic::AtomicU32::new(0),
            #[cfg(feature = "jit")]
            native: [std::sync::OnceLock::new(), std::sync::OnceLock::new()],
        })
    }
}

/// Translate `code` (a pure or effect leaf) into a plan; `None` for a
/// body the plan can't express (the ordinary call runs it instead).
pub(crate) fn build(code: &CodeObject, ext: &CodeConstObjects) -> Option<LeafPlan> {
    let nl = code.varnames.len();
    let nargs = crate::leaf_arity(code);
    if nl > 16 || nargs > nl || nargs > 8 || code.instructions.len() > u16::MAX as usize {
        return None;
    }
    Builder {
        code,
        ext,
        ops: Vec::new(),
        consts: Vec::new(),
        nl,
        stack: Vec::new(),
        stored: Some(Vec::new()),
        assigned: (1u32 << nargs) - 1,
        targets: crate::fasthash::FxHashMap::default(),
        fixups: Vec::new(),
        declines: Vec::new(),
        fresh: None,
        read: 0,
        copies: std::array::from_fn(|r| r as u8),
        seen: 0,
        starts: Vec::with_capacity(code.instructions.len()),
        top: std::cell::Cell::new(nl),
    }
    .build()
}

/// How many owned values one evaluation (its callee frames included)
/// may hold.
const OWNED: usize = 8;

/// Values a leaf path hands back owned (a polymorphic or class read, a
/// nested call's result) stay here until the evaluation ends; registers
/// point in.
struct Owned {
    buf: [std::mem::MaybeUninit<Object>; OWNED],
    n: usize,
}

impl Drop for Owned {
    // Usually nothing is held: no call for the empty case.
    #[inline(always)]
    fn drop(&mut self) {
        if self.n != 0 {
            self.release();
        }
    }
}

impl Owned {
    #[inline(never)]
    fn release(&mut self) {
        for slot in &self.buf[..self.n] {
            // SAFETY: the first `n` entries are initialized.
            crate::drop_hot(unsafe { slot.assume_init_read() });
        }
    }
}

impl Owned {
    #[inline(always)]
    fn new() -> Self {
        Owned {
            buf: [const { std::mem::MaybeUninit::uninit() }; OWNED],
            n: 0,
        }
    }

    /// Whether another value can be held.
    #[inline(always)]
    fn has_room(&self) -> bool {
        self.n < self.buf.len()
    }

    /// Whether `p` names one of the held values.
    #[inline(always)]
    fn holds(&self, p: *const Object) -> bool {
        let base = self.buf.as_ptr().cast::<Object>();
        // SAFETY: one past the buffer's end.
        let end = unsafe { base.add(self.buf.len()) };
        p >= base && p < end
    }

    /// Hold `v` (a scalar needs no holding) and name it.
    #[inline]
    fn own(&mut self, v: Object) -> Option<V> {
        let scalar = match v {
            Object::Int(i) => V::I(i),
            Object::Float(x) => V::F(x),
            Object::Bool(b) => V::B(b),
            Object::None => V::N,
            _ => {
                if self.n == self.buf.len() {
                    return None;
                }
                let slot = &mut self.buf[self.n];
                slot.write(v);
                self.n += 1;
                return Some(V::R(slot.as_ptr()));
            }
        };
        // A scalar owns nothing: no drop glue to run.
        std::mem::forget(v);
        Some(scalar)
    }
}

/// An effect leaf's attribute stores, in order, until the return commits
/// them: receiver, store pc, name index, value (all owned). Entries are
/// only appended, so a value read back from one stays put while the
/// evaluation runs.
const PENDING: usize = 6;

/// The receiver is a stable location for the whole evaluation: an
/// argument (rooted by the caller) or an owned-scratch clone.
type Store = (*const Object, u32, u32, Object);

struct Pending {
    buf: [std::mem::MaybeUninit<Store>; PENDING],
    n: usize,
    /// Entries whose value the return moved into a dict.
    moved: u8,
}

impl Pending {
    #[inline(always)]
    fn new() -> Self {
        Pending {
            buf: [const { std::mem::MaybeUninit::uninit() }; PENDING],
            n: 0,
            moved: 0,
        }
    }

    fn get(&self, k: usize) -> &Store {
        debug_assert!(k < self.n);
        // SAFETY: the first `n` entries are initialized.
        unsafe { self.buf[k].assume_init_ref() }
    }

    /// Whether a buffered store targets `recv.name`.
    fn stores_to(&self, recv: &Object, name: u32) -> bool {
        (0..self.n).any(|k| {
            let (r, _, n, _) = self.get(k);
            // SAFETY: stable receivers (see `Store`).
            *n == name && unsafe { (**r).is_same(recv) }
        })
    }

    /// The value of the latest buffered store to `recv.name`, if any.
    fn latest_to(&self, recv: &Object, name: u32) -> Option<&Object> {
        (0..self.n)
            .rev()
            .map(|k| self.get(k))
            // SAFETY: stable receivers (see `Store`).
            .find(|(r, _, n, _)| *n == name && unsafe { (**r).is_same(recv) })
            .map(|(_, _, _, v)| v)
    }

    /// Whether entry `k` is the last store to its attribute.
    fn latest(&self, k: usize) -> bool {
        let (r0, _, n0, _) = self.get(k);
        !(k + 1..self.n).any(|j| {
            let (r1, _, n1, _) = self.get(j);
            // SAFETY: stable receivers (see `Store`).
            n1 == n0 && unsafe { (**r1).is_same(&**r0) }
        })
    }
}

impl Drop for Pending {
    // Usually nothing is buffered: no call for the empty case.
    #[inline(always)]
    fn drop(&mut self) {
        if self.n != 0 {
            self.release();
        }
    }
}

impl Pending {
    #[inline(never)]
    fn release(&mut self) {
        for k in 0..self.n {
            // SAFETY: the first `n` entries are initialized; a moved value
            // is left in place, not dropped again.
            let (_, _, _, value) = unsafe { self.buf[k].assume_init_read() };
            if self.moved & (1 << k) == 0 {
                crate::drop_hot(value);
            } else {
                std::mem::forget(value);
            }
        }
    }
}

/// A leaf call's callee: a Python function to evaluate in place, a
/// builtin (with its owner, when a namespace holds one), or a builtin
/// class whose construction is pure (see `seqiter::builtin_ctor_pure`).
enum Callee<'a> {
    Py(*const crate::object::PyFunction),
    Native(
        *const crate::object::BuiltinFn,
        Option<&'a Rc<crate::object::BuiltinFn>>,
    ),
    Ctor(&'a Rc<crate::types::TypeObject>),
}

/// A leaf evaluation's result: a value the caller may borrow for the rest
/// of its own evaluation (an argument, a field of one, a namespace entry
/// or a constant: nothing the evaluation owned), or an owned object.
pub(crate) enum LeafRet {
    Borrowed(V),
    Owned(Object),
}

/// Whether a `raise` of `v` at the top of an evaluation of `code` (at
/// call nesting `nest`, on `args`) ends the frameless iterator step
/// [`Interpreter::leaf_python_step`] is running as exhausted: `v` is the
/// builtin `StopIteration` class, and the evaluation is that step's own.
/// Its caller then answers as the exception's catcher would, the
/// exception never built (nothing could observe it: the step is
/// frameless), once the stores buffered ahead of the raise have landed.
pub(super) fn stop_ends_step(
    interp: &Interpreter,
    code: &CodeObject,
    nest: u8,
    args: &[*const Object],
    v: V,
) -> bool {
    let (want_code, want_it, _) = interp.leaf_stop.get();
    if nest != 0
        || want_code != std::ptr::from_ref(code) as usize
        || args.first().map(|&a| a as usize) != Some(want_it)
    {
        return false;
    }
    let V::R(p) = v else {
        return false;
    };
    // SAFETY: as `norm`.
    // (A legacy sequence's `__getitem__` ends at `IndexError` too.)
    matches!(unsafe { &*p }, Object::Type(t)
        if t.flags.is_builtin && (t.name.as_str() == "StopIteration"
            || (interp.leaf_stop_index.get() && t.name.as_str() == "IndexError")))
}

/// Whether the miss of `a[b]` (see [`subscr`]) at the top of an
/// evaluation of `code` ends the legacy sequence step
/// [`Interpreter::seqiter_step`] is running as exhausted: an `int` past
/// either end of a plain list, tuple or string raises the `IndexError`
/// that ends the iteration (`return self.items[i]`), with no handler
/// between the read and the iterator (a leaf has none) and nothing to
/// observe the exception (the step is frameless).
#[cold]
#[inline(never)]
pub(super) fn miss_ends_step(
    interp: &Interpreter,
    code: &CodeObject,
    nest: u8,
    args: &[*const Object],
    a: V,
    b: V,
) -> bool {
    if !interp.leaf_stop_index.get() {
        return false;
    }
    let (want_code, want_it, _) = interp.leaf_stop.get();
    if nest != 0
        || want_code != std::ptr::from_ref(code) as usize
        || args.first().map(|&a| a as usize) != Some(want_it)
    {
        return false;
    }
    let (V::R(c), V::I(i)) = (a, b) else {
        return false;
    };
    // SAFETY: as `norm`.
    let n = match unsafe { &*c } {
        // SAFETY: a view that ends here.
        Object::List(l) => match unsafe { l.peek() } {
            Some(xs) => xs.len(),
            None => return false,
        },
        Object::Tuple(t) => t.len(),
        Object::Str(s) => crate::object::str_char_len(s),
        _ => return false,
    } as i64;
    i >= n || i < -n
}

/// The value of `f`'s closure cell `idx`, borrowed: nothing an evaluation
/// runs can rebind a cell (a leaf has no `STORE_DEREF`), and the function
/// holds its closure. `None` for an empty cell (the read raises).
#[inline]
pub(super) fn free_var(f: &crate::object::PyFunction, idx: u8) -> Option<V> {
    let Object::Cell(cell) = f.closure.get(usize::from(idx))? else {
        return None;
    };
    let p: *const Object = cell.as_ptr();
    // SAFETY: see above.
    if matches!(unsafe { &*p }, Object::Unbound) {
        return None;
    }
    Some(norm(p))
}

impl LeafRet {
    /// The result as an owned object (a borrowed value is cloned).
    #[inline(always)]
    pub(crate) fn into_object(self) -> Option<Object> {
        match self {
            LeafRet::Borrowed(v) => to_object(v),
            LeafRet::Owned(o) => Some(o),
        }
    }
}

/// An owned object for a leaf value (the return value, a buffered
/// store's value); `None` for the markers that are never values.
#[inline(always)]
pub(super) fn to_object(v: V) -> Option<Object> {
    Some(match v {
        // SAFETY: as `norm` (an owned value is cloned before its holder
        // drops).
        V::R(p) => crate::clone_hot(unsafe { &*p }),
        V::I(i) => Object::Int(i),
        V::F(x) => Object::Float(x),
        V::B(b) => Object::Bool(b),
        V::N => Object::None,
        V::Fn(_) | V::Bi(_) | V::Null => return None,
    })
}

impl Interpreter {
    /// Run `plan` (the translation of `code`, whose namespaces are `f`'s)
    /// on borrowed `args`, at call-nesting depth `nest`: the leaf's
    /// result, or `None` having done nothing observable (see
    /// `Interpreter::leaf_eval`).
    ///
    /// `FRESH`: the first argument is an instance nothing else has seen
    /// (a constructor's `self`), so a store into it lands at once — a
    /// later decline leaves it half-built, and the caller discards it.
    #[inline(always)]
    pub(crate) fn leaf_run<const GETTER: bool, const EFFECT: bool, const FRESH: bool>(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        plan: &LeafPlan,
        f: &crate::object::PyFunction,
        args: &[*const Object],
        nest: u8,
    ) -> Option<Object> {
        self.leaf_run_ret::<GETTER, EFFECT, FRESH>(code, ext, plan, f, args, nest)?
            .into_object()
    }

    /// A frameless call's evaluation of the general leaf `code` (see
    /// `Interpreter::pure_leaf_call`) straight in its plan's native
    /// code, at recursion depth `depth`, once the callee's warm-up is past
    /// (the frameless call bookkeeping is then only the hit count):
    /// `None` when the plan has no native code, or the callee one of the
    /// tiny shapes `leaf_eval` answers itself (the caller checked `ext`,
    /// `code`'s extension, for those); otherwise the result, or `None`
    /// inside having done nothing observable.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn leaf_site_native<const EFFECT: bool>(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        f: &crate::object::PyFunction,
        args: &[*const Object],
        depth: usize,
    ) -> Option<Option<Object>> {
        self.leaf_site_native_as::<EFFECT, true>(code, ext, f, args, depth)
    }

    /// [`Self::leaf_site_native`], the hits and misses counted toward the
    /// code's verdict with `NOTE` only.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn leaf_site_native_as<const EFFECT: bool, const NOTE: bool>(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        f: &crate::object::PyFunction,
        args: &[*const Object],
        depth: usize,
    ) -> Option<Option<Object>> {
        if code.jit_hint.lean_entries() <= crate::tier2::LEAN_WARM_COMPILE_THRESHOLD_CAP
            || crate::trace::eval_frame_record_active()
        {
            return None;
        }
        let plan = ext.leaf_plan.get()?.as_deref()?;
        if args.len() != usize::from(plan.nargs) || args.len() != crate::leaf_arity(code) {
            return None;
        }
        let r = jit::run_compiled::<EFFECT>(self, code, ext, plan, f, args, depth)?
            .and_then(LeafRet::into_object);
        if !NOTE {
        } else if r.is_some() {
            code.jit_hint.note_leaf_hit();
        } else {
            code.jit_hint.note_leaf_miss();
        }
        Some(r)
    }

    /// A native caller's positional call of `f` (after `recv`, when
    /// given) straight in its plan's native code, when `f`'s code is a
    /// warm general pure leaf called with exactly its parameters: the
    /// checks `Interpreter::call_pure_leaf_with` and
    /// `Interpreter::pure_leaf_call` make, each made once and in one
    /// place (a callback's call, `map(f, xs)` or `key=f`, is then the
    /// native code and little else). The outer `None` leaves the call to
    /// that path, nothing decided (with `part`, a code whose part shape
    /// isn't settled as none too: see `lambda_part`); otherwise the
    /// result, or `None` inside having done nothing observable.
    #[cfg(feature = "jit")]
    #[inline(never)]
    pub(crate) fn leaf_fast_call(
        &self,
        f: &crate::object::PyFunction,
        recv: Option<&Object>,
        args: &[Object],
        part: bool,
    ) -> Option<Option<Object>> {
        use std::sync::atomic::Ordering::Relaxed;
        const MAX_ARGS: usize = 6;
        // SAFETY: a function's code is only replaced under the GIL, and
        // nothing here runs code that could replace it.
        let code = unsafe { &*f.code.as_ptr() };
        let n = args.len() + usize::from(recv.is_some());
        if code.jit_hint.pure_leaf() != Some(true)
            || n != code.arg_count as usize
            || n > MAX_ARGS
            || code.jit_hint.lean_entries() <= crate::tier2::LEAN_WARM_COMPILE_THRESHOLD_CAP
        {
            return None;
        }
        let ext = crate::code_vm_ext_existing(code)?;
        let shape = ext.pure_leaf.load(Relaxed);
        // A body that returns one of its arguments or a constant (`lambda
        // v: v`, a default `key`, a stub) is answered here: it has no
        // plan to enter, and the general path reached the same answer
        // three layers down (an identity callback cost more than one
        // that computes).
        if (3..=5).contains(&shape) {
            if n != crate::leaf_arity(code)
                || crate::trace::any_observers_active()
                || crate::trace::eval_frame_record_active()
                || !self.inline_calls_ok()
            {
                return None;
            }
            let instrs = &code.instructions;
            let start = usize::from(instrs.first()?.op == weavepy_compiler::OpCode::Resume);
            let load = instrs.get(start)?;
            return Some(Some(match shape {
                3 => {
                    let k = load.arg as usize;
                    match (recv, k) {
                        (Some(r), 0) => crate::clone_hot(r),
                        (Some(_), k) => crate::clone_hot(args.get(k - 1)?),
                        (None, k) => crate::clone_hot(args.get(k)?),
                    }
                }
                4 => crate::clone_hot(ext.objects.get(load.arg as usize)?),
                _ => Object::Int(i64::from(load.arg)),
            }));
        }
        // The other tiny shapes (a field read, two fields compared: a
        // class's `__eq__` or `__lt__` under `x in xs`, `sorted(objs)`)
        // are evaluated here as `Interpreter::pure_leaf_call` evaluates
        // them, without its two outer layers' checks per call (they cost
        // more than the evaluation).
        let part_unsettled = part && !matches!(ext.part_shape.get(), Some(None));
        if shape >= 6 && !part_unsettled {
            return self.leaf_fast_tiny(code, ext, f, recv, args, shape);
        }
        if shape != 2 || part_unsettled {
            return None;
        }
        let plan = ext.leaf_plan.get()?.as_deref()?;
        if n != usize::from(plan.nargs) || n != crate::leaf_arity(code) {
            return None;
        }
        // (A code whose evaluations gave up counts its skips and retries
        // on the general path.)
        let tries = ext.leaf_tries.load(Relaxed);
        let (bails, done) = (tries >> 32, tries & 0xFFFF_FFFF);
        if (bails >= crate::LEAF_BAIL_LIMIT && bails > done)
            || crate::trace::any_observers_active()
            || !self.inline_calls_ok()
        {
            return None;
        }
        let mut ptrs = [std::ptr::null::<Object>(); 8];
        let mut k = 0;
        if let Some(r) = recv {
            ptrs[0] = r;
            k = 1;
        }
        for a in args {
            ptrs[k] = a;
            k += 1;
        }
        let depth = crate::recursion::current_depth();
        let r = match jit::run_compiled::<false>(self, code, ext, plan, f, &ptrs[..n], depth)? {
            Some(LeafRet::Borrowed(v)) => to_object(v),
            Some(LeafRet::Owned(o)) => Some(o),
            None => None,
        };
        let bump = if r.is_some() {
            code.jit_hint.note_leaf_hit();
            1
        } else {
            code.jit_hint.note_leaf_miss();
            1 << 32
        };
        if bails < u64::from(u32::MAX) && done < u64::from(u32::MAX) {
            ext.leaf_tries.store(tries + bump, Relaxed);
        }
        Some(r)
    }

    /// [`Self::leaf_fast_call`] of `f` over one argument, settled for a
    /// run of calls between which no code runs. `None` for a function that
    /// path doesn't evaluate in its plan's native code.
    #[cfg(feature = "jit")]
    pub(crate) fn settled_leaf<'f>(
        &self,
        f: &'f crate::object::PyFunction,
    ) -> Option<SettledLeaf<'f>> {
        use std::sync::atomic::Ordering::Relaxed;
        // SAFETY: a function's code is only replaced under the GIL, by
        // code, and none runs while the handle is in use.
        let code = unsafe { &*f.code.as_ptr() };
        if code.jit_hint.pure_leaf() != Some(true)
            || code.arg_count != 1
            || code.jit_hint.lean_entries() <= crate::tier2::LEAN_WARM_COMPILE_THRESHOLD_CAP
        {
            return None;
        }
        let ext = crate::code_vm_ext_existing(code)?;
        if ext.pure_leaf.load(Relaxed) != 2 || !matches!(ext.part_shape.get(), Some(None)) {
            return None;
        }
        let plan = ext.leaf_plan.get()?.as_deref()?;
        let native = plan.native[0].get()?.as_ref()?;
        let tries = ext.leaf_tries.load(Relaxed);
        let (bails, done) = (tries >> 32, tries & 0xFFFF_FFFF);
        if plan.nargs != 1
            || crate::leaf_arity(code) != 1
            || (bails >= crate::LEAF_BAIL_LIMIT && bails > done)
            || crate::trace::any_observers_active()
            || !self.inline_calls_ok()
        {
            return None;
        }
        Some(SettledLeaf {
            f,
            code,
            ext,
            plan,
            native,
            depth: crate::recursion::current_depth(),
            done: 0,
        })
    }

    /// [`Self::leaf_fast_call`] of a pure leaf of the tiny `shape` (6 or
    /// more; see `Interpreter::leaf_tiny`) with `recv` and `args` its
    /// parameters, as `Interpreter::pure_leaf_call` makes it: the same
    /// entry and exit counts, the general evaluation when the tiny one
    /// can't answer, and the same tries. A code whose evaluations gave
    /// up is left to that path, which retries.
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn leaf_fast_tiny(
        &self,
        code: &CodeObject,
        ext: &crate::CodeConstObjects,
        f: &crate::object::PyFunction,
        recv: Option<&Object>,
        args: &[Object],
        shape: u8,
    ) -> Option<Option<Object>> {
        use std::sync::atomic::Ordering::Relaxed;
        let n = args.len() + usize::from(recv.is_some());
        let tries = ext.leaf_tries.load(Relaxed);
        let (bails, done) = (tries >> 32, tries & 0xFFFF_FFFF);
        if n != crate::leaf_arity(code)
            || (bails >= crate::LEAF_BAIL_LIMIT && bails > done)
            || !self.inline_calls_ok()
            || crate::recursion::current_depth() >= crate::recursion::recursion_limit()
        {
            return None;
        }
        let mut ptrs = [std::ptr::null::<Object>(); 8];
        let mut k = 0;
        if let Some(r) = recv {
            ptrs[0] = r;
            k = 1;
        }
        for a in args {
            ptrs[k] = a;
            k += 1;
        }
        let ptrs = &ptrs[..n];
        // (A call the entry sends to the framed path: as the general
        // path's.)
        let r = if Self::leaf_call_entry(code) {
            let r = match Self::leaf_tiny::<false>(code, ext, shape, ptrs) {
                Some(r) => r,
                None => self.leaf_eval::<false, false>(code, f, ptrs, 0),
            };
            Self::leaf_call_exit(code, r.is_some());
            r
        } else {
            None
        };
        let bump = if r.is_some() { 1 } else { 1 << 32 };
        if bails < u64::from(u32::MAX) && done < u64::from(u32::MAX) {
            ext.leaf_tries.store(tries + bump, Relaxed);
        }
        Some(r)
    }

    /// [`Self::leaf_run`] with its result borrowed when the caller may
    /// (see [`LeafRet`]).
    #[inline(never)]
    pub(crate) fn leaf_run_ret<const GETTER: bool, const EFFECT: bool, const FRESH: bool>(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        plan: &LeafPlan,
        f: &crate::object::PyFunction,
        args: &[*const Object],
        nest: u8,
    ) -> Option<LeafRet> {
        /// A pure-leaf callee runs as a frame of this evaluation: its
        /// registers are the next `REGS` window, and its caller's state
        /// waits here until its return.
        struct Caller<'p> {
            ip: usize,
            code: &'p CodeObject,
            ext: &'p CodeConstObjects,
            plan: &'p LeafPlan,
            f: &'p crate::object::PyFunction,
            /// The caller's register for the result.
            at: u8,
            /// The caller's registers (its plan's `nregs`).
            saved: [std::mem::MaybeUninit<V>; REGS],
        }
        let nargs = usize::from(plan.nargs);
        if args.len() != nargs {
            return None;
        }
        // A warm plan runs as native code (a getter's evaluation stays
        // here). A constructor's that calls something runs as any effect
        // leaf's: its stores are buffered and land at the end, so a decline
        // leaves the fresh instance untouched (the caller discards it
        // anyway), and a read of a buffered field answers through the
        // general read. One that only computes and stores runs here, where
        // its stores land at once (buffering them costs more than the
        // native code saves).
        #[cfg(feature = "jit")]
        if !GETTER && (!FRESH || plan.calls) {
            if let Some(r) = jit::run::<EFFECT>(self, code, ext, plan, f, args, nest) {
                return r;
            }
        }
        let (mut code, mut ext, mut plan, mut f) = (code, ext, plan, f);
        let mut regs = [const { std::mem::MaybeUninit::<V>::uninit() }; REGS];
        for (k, &a) in args.iter().enumerate() {
            regs[k].write(norm(a));
        }
        let mut callers = [const { std::mem::MaybeUninit::<Caller<'_>>::uninit() }; NEST as usize];
        let mut depth = 0usize;
        // The translation proves every register is written before it's
        // read, and that every index is below `REGS`.
        macro_rules! get {
            ($r:expr) => {
                // SAFETY: see above.
                unsafe { regs.get_unchecked(usize::from($r)).assume_init() }
            };
        }
        macro_rules! set {
            ($r:expr, $v:expr) => {{
                let v = $v;
                // SAFETY: see above.
                unsafe { regs.get_unchecked_mut(usize::from($r)).write(v) };
            }};
        }
        let mut consts: &[V] = &plan.consts;
        let mut stamps: crate::Sites<'_, crate::StampSlot> = ext.stamp_sites();
        let mut owned = Owned::new();
        let mut pend = Pending::new();
        let mut ops: &[Op] = &plan.ops;
        let mut ip = 0usize;
        loop {
            // SAFETY: every path ends in a return or a jump, and every
            // jump target is an op (checked when the plan was built).
            // Matched in place: each arm loads only its own operands.
            let op: &Op = unsafe { ops.get_unchecked(ip) };
            ip += 1;
            match *op {
                Op::Move { dst, src } => set!(dst, get!(src)),
                // SAFETY: `k` names a plan constant (the translation).
                Op::Const { dst, k } => set!(dst, unsafe { *consts.get_unchecked(usize::from(k)) }),
                Op::Global { dst, pc } => set!(dst, self.plan_global(code, stamps, f, pc)?),
                Op::Deref { dst, idx } => set!(dst, free_var(f, idx)?),
                Op::Attr { dst, src, pc, name } => {
                    let v = self.plan_attr::<GETTER, EFFECT>(
                        code,
                        ext,
                        stamps,
                        &mut owned,
                        &pend,
                        get!(src),
                        pc,
                        name,
                        nest + depth as u8,
                    )?;
                    // A constructor's stores land at once: one after this
                    // read may displace the value, or move the slot it was
                    // read from (`a = self.a`, `self.a = None`, `self.b =
                    // a`). What the fresh instance holds is held here too.
                    let v = match (v, get!(src)) {
                        (V::R(p), V::R(q))
                            if FRESH
                                && args.first().is_some_and(|&a| std::ptr::eq(a, q))
                                && !owned.holds(p) =>
                        {
                            owned.own(to_object(v)?)?
                        }
                        _ => v,
                    };
                    set!(dst, v);
                }
                Op::Method { dst, src, pc, name } => {
                    let (func, recv) = self.plan_method(code, get!(src), pc, name)?;
                    set!(dst, func);
                    set!(dst + 1, recv);
                }
                Op::Compare { dst, a, b, kind } => {
                    // SAFETY: the translation checked `kind` names a
                    // comparison.
                    let kind: CompareKind = unsafe { std::mem::transmute(kind) };
                    let (x, y) = (get!(a), get!(b));
                    let r = match compare(x, y, kind) {
                        Some(r) => r,
                        // Two plain instances: their comparison method as
                        // a nested leaf call (none while a store waits).
                        None => match (x, y) {
                            (V::R(p), V::R(q)) if !(EFFECT && pend.n > 0) => {
                                // SAFETY: as `compare`'s.
                                let (p, q) = unsafe { (&*p, &*q) };
                                self.leaf_compare_nested(p, q, kind, nest + depth as u8)?
                            }
                            _ => return None,
                        },
                    };
                    set!(dst, V::B(r));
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
                    // SAFETY: the translation checked `kind` names a
                    // comparison.
                    let kind: CompareKind = unsafe { std::mem::transmute(kind) };
                    let s = [get!(a0), get!(a1), get!(a2)];
                    let r = items_compare(s, [get!(b0), get!(b1), get!(b2)], n, kind)?;
                    set!(dst, V::B(r));
                }
                Op::Is { dst, a, b, invert } => {
                    set!(dst, V::B(is_same(get!(a), get!(b)) != invert))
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
                    let (x, y) = (get!(a), get!(b));
                    let fast = if EFFECT && pend.n > 0 {
                        None
                    } else {
                        same_plain_class(x, y)
                    };
                    let same = match fast {
                        Some(same) => same,
                        None => {
                            let nest = nest + depth as u8;
                            let cx = self.plan_attr::<GETTER, EFFECT>(
                                code, ext, stamps, &mut owned, &pend, x, pa, name, nest,
                            )?;
                            let cy = self.plan_attr::<GETTER, EFFECT>(
                                code, ext, stamps, &mut owned, &pend, y, pb, name, nest,
                            )?;
                            is_same(cx, cy)
                        }
                    };
                    set!(dst, V::B(same != invert));
                }
                Op::Truth { dst, src } => set!(dst, V::B(truth(get!(src))?)),
                Op::Unary { dst, src, kind } => set!(dst, unary(get!(src), kind)?),
                Op::Binary { dst, a, b, kind } => {
                    let (x, y) = (get!(a), get!(b));
                    match binary(x, y, kind) {
                        Some(v) => set!(dst, v),
                        None => set!(dst, str_add(&mut owned, x, y, kind)?),
                    }
                }
                Op::Contains {
                    dst,
                    item,
                    cont,
                    invert,
                } => set!(dst, V::B(contains(get!(item), get!(cont))? != invert)),
                Op::Subscr { dst, a, b } => {
                    let (x, y) = (get!(a), get!(b));
                    match subscr(&mut owned, x, y) {
                        Some(v) => set!(dst, v),
                        // (A legacy sequence step's end: see
                        // `miss_ends_step`.)
                        None if depth == 0
                            && !FRESH
                            && pend.n == 0
                            && miss_ends_step(self, code, nest, args, x, y) =>
                        {
                            return Some(LeafRet::Owned(Object::Unbound));
                        }
                        None => return None,
                    }
                }
                Op::Text { dst, src } => set!(dst, text(&mut owned, get!(src))?),
                Op::Convert { dst, src, kind } => set!(dst, convert(&mut owned, get!(src), kind)?),
                Op::Unpack { src, n } => unpack_ok(get!(src), n)?,
                Op::Item { dst, src, idx } => {
                    set!(dst, subscr(&mut owned, get!(src), V::I(i64::from(idx)))?)
                }
                Op::Seq { at, n, list } => {
                    let mut items = [V::N; SEQ_MAX];
                    for (j, item) in items.iter_mut().enumerate().take(usize::from(n)) {
                        *item = get!(usize::from(at) + j);
                    }
                    set!(at, new_seq(&mut owned, &items[..usize::from(n)], list)?)
                }
                Op::Map { at, n } => {
                    let mut items = [V::N; 2 * MAP_MAX];
                    let k = 2 * usize::from(n);
                    for (j, item) in items.iter_mut().enumerate().take(k) {
                        *item = get!(usize::from(at) + j);
                    }
                    set!(at, new_map(&mut owned, &items[..k])?)
                }
                Op::Join { at, n } => {
                    let mut pieces = [V::N; JOIN_MAX];
                    for (k, piece) in pieces.iter_mut().enumerate().take(usize::from(n)) {
                        *piece = get!(usize::from(at) + k);
                    }
                    set!(at, join(&mut owned, &pieces[..usize::from(n)])?)
                }
                Op::Tuple { dst, a, b, c, n } => {
                    set!(dst, new_tuple(&mut owned, [get!(a), get!(b), get!(c)], n)?)
                }
                Op::HashItems { at, a, b, c, n } => {
                    if !self.is_builtin_hash(get!(at)) {
                        return None;
                    }
                    set!(at, V::I(hash_items([get!(a), get!(b), get!(c)], n)?))
                }
                Op::Slice { dst, a, b, c, n } => {
                    set!(dst, new_slice(&mut owned, [get!(a), get!(b), get!(c)], n)?)
                }
                Op::Swap { a, b } => {
                    let (x, y) = (get!(a), get!(b));
                    set!(a, y);
                    set!(b, x);
                }
                Op::BranchIf { src, when, target } => {
                    if truth(get!(src))? == when {
                        ip = usize::from(target);
                    }
                }
                Op::BranchNone { src, when, target } => {
                    if matches!(get!(src), V::N) == when {
                        ip = usize::from(target);
                    }
                }
                Op::Jump { target } => ip = usize::from(target),
                Op::New { dst, dict } => set!(dst, new_container(&mut owned, dict)?),
                Op::Decline => return None,
                Op::StopIter { src } => {
                    if depth == 0 && !FRESH && stop_ends_step(self, code, nest, args, get!(src)) {
                        // The stores made before the raise land first, as
                        // a return lands them (`self.i += 1` ahead of the
                        // exhaustion test); one that can't declines with
                        // nothing done.
                        if pend.n > 0 {
                            if !self.leaf_stop.get().2 {
                                return None;
                            }
                            self.plan_finish::<EFFECT>(code, ext, plan, &owned, &mut pend, V::N)?;
                        }
                        return Some(LeafRet::Owned(Object::Unbound));
                    }
                    return None;
                }
                Op::Call { at, argc, pc } => {
                    // A pure-leaf callee, evaluated in place: only while
                    // no store is buffered (it would not see one).
                    if (EFFECT && pend.n > 0) || usize::from(nest) + depth >= usize::from(NEST) {
                        return None;
                    }
                    let callee = match get!(at) {
                        V::Fn(fp) => Callee::Py(fp),
                        V::Bi(b) => Callee::Native(b, None),
                        // SAFETY: as `norm`.
                        V::R(p) => match unsafe { &*p } {
                            Object::Function(func) => Callee::Py(Rc::as_ptr(func)),
                            Object::Builtin(b) => Callee::Native(Rc::as_ptr(b), Some(b)),
                            Object::Type(t) => Callee::Ctor(t),
                            _ => return None,
                        },
                        _ => return None,
                    };
                    let first = if matches!(get!(at + 1), V::Null) {
                        at + 2
                    } else {
                        at + 1
                    };
                    let n = usize::from(at + 2 + argc - first);
                    if n > 8 {
                        return None;
                    }
                    // `hash(x)` of a value that hashes natively (a
                    // `__hash__`'s `return hash(self.a)`): its hash, with no
                    // call.
                    if let Callee::Native(b, _) = callee {
                        if n == 1 && self.is_builtin_hash_fn(b) {
                            if let Some(h) = hash_item(get!(first)) {
                                set!(at, V::I(h));
                                continue;
                            }
                        }
                    }
                    let fp = match callee {
                        Callee::Py(fp) => fp,
                        Callee::Native(..) | Callee::Ctor(_) => {
                            // A read-only builtin, on borrowed copies of the
                            // arguments: never dropped, so no reference moves.
                            let mut staged =
                                [const { std::mem::MaybeUninit::<Object>::uninit() }; 8];
                            #[allow(clippy::needless_range_loop)]
                            for k in 0..n {
                                let o = match get!(first + k as u8) {
                                    // SAFETY: as `norm`; the copy is forgotten.
                                    V::R(p) => unsafe { std::ptr::read(p) },
                                    V::I(i) => Object::Int(i),
                                    V::F(x) => Object::Float(x),
                                    V::B(b) => Object::Bool(b),
                                    V::N => Object::None,
                                    V::Fn(_) | V::Bi(_) | V::Null => return None,
                                };
                                staged[k].write(o);
                            }
                            // SAFETY: the first `n` entries were written.
                            let args = unsafe {
                                std::slice::from_raw_parts(staged.as_ptr().cast::<Object>(), n)
                            };
                            let r = match callee {
                                Callee::Native(b, rc) => {
                                    self.leaf_pure_builtin(code, usize::from(pc), b, rc, args)?
                                }
                                Callee::Ctor(t) if t.flags.is_builtin => {
                                    if crate::seqiter::leaf_ctor_leaves_traces(t, args) {
                                        return None;
                                    }
                                    crate::seqiter::builtin_ctor_pure(t, args)?
                                }
                                Callee::Ctor(t) => self.leaf_class_ctor(t, args)?,
                                Callee::Py(_) => return None,
                            };
                            set!(at, owned.own(r)?);
                            continue;
                        }
                    };
                    // SAFETY: the class or the namespace holds the callee,
                    // and nothing here runs code that could release it.
                    let callee = unsafe { &*fp };
                    // SAFETY: GIL-serialized raw read of the code cell.
                    let ccode: &Rc<CodeObject> = unsafe { &*callee.code.as_ptr() };
                    if !crate::code_nests_as_leaf(ccode)
                        || !Self::leaf_code_ok(ccode)
                        || !crate::leaf_binds(ccode, n)
                        || crate::recursion::current_depth() + usize::from(nest) + depth + 1
                            >= crate::recursion::recursion_limit()
                    {
                        return None;
                    }
                    let cext = crate::code_vm_ext(ccode)?;
                    // A tiny certified shape (a constant or field return,
                    // a field comparison) keeps its dedicated evaluator.
                    if !GETTER && cext.pure_leaf.load(std::sync::atomic::Ordering::Relaxed) < 3 {
                        // The callee runs as a frame of this evaluation:
                        // the caller's registers wait in its record, and
                        // the arguments (normalized already) become the
                        // callee's first registers.
                        let cplan = cext
                            .leaf_plan
                            .get_or_init(|| build(ccode, cext).map(Box::new))
                            .as_deref()?;
                        let mut cargs = [V::N; 8];
                        for (k, slot) in cargs.iter_mut().enumerate().take(n) {
                            let v = get!(first + k as u8);
                            if matches!(v, V::Fn(_) | V::Bi(_) | V::Null) {
                                return None;
                            }
                            *slot = v;
                        }
                        // SAFETY: `depth < NEST` (checked above).
                        let c = unsafe { callers.get_unchecked_mut(depth) }.as_mut_ptr();
                        // SAFETY: `c` is this frame's record; the saved
                        // registers are the caller plan's own, all below
                        // `REGS`.
                        unsafe {
                            std::ptr::addr_of_mut!((*c).ip).write(ip);
                            std::ptr::addr_of_mut!((*c).code).write(code);
                            std::ptr::addr_of_mut!((*c).ext).write(ext);
                            std::ptr::addr_of_mut!((*c).plan).write(plan);
                            std::ptr::addr_of_mut!((*c).f).write(f);
                            std::ptr::addr_of_mut!((*c).at).write(at);
                            std::ptr::copy_nonoverlapping(
                                regs.as_ptr(),
                                std::ptr::addr_of_mut!((*c).saved).cast(),
                                usize::from(plan.nregs),
                            );
                        }
                        for (k, &v) in cargs.iter().enumerate().take(n) {
                            regs[k].write(v);
                        }
                        depth += 1;
                        (code, ext, plan, f) = (&**ccode, cext, cplan, callee);
                        consts = &plan.consts;
                        stamps = ext.stamp_sites();
                        ops = &plan.ops;
                        ip = 0;
                        continue;
                    }
                    // Scalar arguments are staged as objects (no drop glue).
                    let mut staged = [const { std::mem::MaybeUninit::<Object>::uninit() }; 8];
                    let mut ptrs = [std::ptr::null::<Object>(); 8];
                    for k in 0..n {
                        let o = match get!(first + k as u8) {
                            V::R(p) => {
                                ptrs[k] = p;
                                continue;
                            }
                            V::I(i) => Object::Int(i),
                            V::F(x) => Object::Float(x),
                            V::B(b) => Object::Bool(b),
                            V::N => Object::None,
                            V::Fn(_) | V::Bi(_) | V::Null => return None,
                        };
                        ptrs[k] = staged[k].write(o);
                    }
                    match self.leaf_eval_nested(ccode, callee, &ptrs[..n], nest + 1)? {
                        // A constructor's stores land at once, so what it
                        // borrows from its fresh instance could move.
                        LeafRet::Borrowed(v) if !FRESH => set!(at, v),
                        LeafRet::Borrowed(v) => set!(at, owned.own(to_object(v)?)?),
                        LeafRet::Owned(r) => set!(at, owned.own(r)?),
                    }
                }
                Op::Return { src } => {
                    let v = get!(src);
                    if depth > 0 {
                        // Back to the caller's frame, the result in its
                        // register. A constructor's stores land at once,
                        // so what it borrows from its fresh instance could
                        // move: it holds its own reference.
                        let v = match v {
                            V::R(p) if FRESH && !owned.holds(p) => owned.own(to_object(v)?)?,
                            v => v,
                        };
                        depth -= 1;
                        // SAFETY: frame `depth`'s record was written at its
                        // call (its registers as far as its `nregs`).
                        let c = unsafe { &*callers.get_unchecked(depth).as_ptr() };
                        (ip, code, ext, plan, f) = (c.ip, c.code, c.ext, c.plan, c.f);
                        consts = &plan.consts;
                        stamps = ext.stamp_sites();
                        ops = &plan.ops;
                        // SAFETY: as above.
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                c.saved.as_ptr(),
                                regs.as_mut_ptr(),
                                usize::from(plan.nregs),
                            );
                        }
                        set!(c.at, v);
                        continue;
                    }
                    return self.plan_finish::<EFFECT>(code, ext, plan, &owned, &mut pend, v);
                }
                Op::StoreItem {
                    cont,
                    key,
                    val,
                    last,
                } => {
                    // (A callee's last act isn't the evaluation's: what
                    // its caller does next may still decline.)
                    if !EFFECT || !last || pend.n > 0 || depth > 0 {
                        return None;
                    }
                    store_item(&mut owned, get!(cont), get!(key), get!(val))?;
                }
                Op::StoreAttr {
                    recv,
                    val,
                    pc,
                    name,
                } => {
                    if !EFFECT {
                        return None;
                    }
                    let V::R(rp) = get!(recv) else {
                        return None;
                    };
                    // SAFETY: as `norm`.
                    let recv = unsafe { &*rp };
                    if FRESH && args.first().is_some_and(|&a| std::ptr::eq(a, rp)) {
                        let Object::Instance(inst) = recv else {
                            return None;
                        };
                        let value = std::mem::ManuallyDrop::new(to_object(get!(val))?);
                        // On `true` the value moved into the instance.
                        if !Self::leaf_attr_store(
                            code,
                            inst,
                            usize::from(pc),
                            u32::from(name),
                            &value,
                        ) {
                            drop(std::mem::ManuallyDrop::into_inner(value));
                            return None;
                        }
                        continue;
                    }
                    // A buffered store names its site and its attribute in
                    // the evaluated code, whose return commits it. A callee
                    // (one that stores nothing on some other path) is
                    // another code: its store would land under whatever name
                    // of its caller's has the same index.
                    if depth > 0 {
                        return None;
                    }
                    plan_store(args, &mut owned, &mut pend, rp, get!(val), pc, name)?;
                }
            }
        }
    }
}

/// `a.__class__ is b.__class__` for two instances whose classes keep
/// `object`'s `__class__` and `__getattribute__` (so each read is just the
/// class): whether the classes are one. `None` for anything else.
#[inline]
pub(super) fn same_plain_class(a: V, b: V) -> Option<bool> {
    let (V::R(p), V::R(q)) = (a, b) else {
        return None;
    };
    if crate::gil::free_threading_enabled() {
        return None;
    }
    // SAFETY: as `norm`.
    let (Object::Instance(x), Object::Instance(y)) = (unsafe { &*p }, unsafe { &*q }) else {
        return None;
    };
    let (cx, cy) = (x.cls_raw(), y.cls_raw());
    if std::ptr::eq(cx, cy) {
        return cx.class_attr_is_plain().then_some(true);
    }
    (cx.class_attr_is_plain() && cy.class_attr_is_plain()).then_some(false)
}

/// `a is b` on two leaf values.
#[inline(always)]
pub(crate) fn is_same(a: V, b: V) -> bool {
    match (a, b) {
        (V::N, V::N) => true,
        (V::B(x), V::B(y)) => x == y,
        (V::I(x), V::I(y)) => Object::Int(x).is_same(&Object::Int(y)),
        (V::F(x), V::F(y)) => Object::Float(x).is_same(&Object::Float(y)),
        // SAFETY: as `norm`.
        (V::R(p), V::R(q)) => unsafe { (*p).is_same(&*q) },
        _ => false,
    }
}

/// A unary operator on a scalar; `None` for any other operand.
#[inline(always)]
pub(crate) fn unary(v: V, kind: u8) -> Option<V> {
    Some(match kind {
        k if k == UnaryKind::Not as u8 => V::B(!truth(v)?),
        k if k == UnaryKind::Neg as u8 => match v {
            V::I(i) => V::I(i.checked_neg()?),
            V::F(x) => V::F(-x),
            _ => return None,
        },
        k if k == UnaryKind::Pos as u8 => match v {
            V::I(_) | V::F(_) => v,
            _ => return None,
        },
        k if k == UnaryKind::Invert as u8 => match v {
            V::I(i) => V::I(!i),
            _ => return None,
        },
        _ => return None,
    })
}

/// A binary operator on two scalars; `None` for any other operands or a
/// result the interpreter must produce (an overflow, a negative operand
/// of a floor division).
#[inline(always)]
/// `a + b` of two strings (what [`binary`] leaves): a new string, held
/// by `owned`. `None` for anything else.
fn str_add(owned: &mut Owned, a: V, b: V, kind: u8) -> Option<V> {
    let V::R(p) = a else {
        return None;
    };
    // SAFETY: as `norm`.
    let left = unsafe { &*p };
    let Object::Str(x) = left else {
        return None;
    };
    if kind == BinOpKind::Add as u8 {
        let V::R(q) = b else {
            return None;
        };
        // SAFETY: as `norm`.
        let Object::Str(y) = (unsafe { &*q }) else {
            return None;
        };
        return owned.own(Object::Str(crate::shared_value::SharedStr::concat(&[x, y])));
    }
    // `str % args` over scalars and strings (or a tuple of them) and a
    // short `str * int`, as the core loop's string arms run them (no code
    // runs; anything else, an error included, declines): a `__str__` or
    // `__repr__` that formats its fields (`"Q%d" % self.n`).
    let op = match kind {
        k if k == BinOpKind::Mod as u8 => BinOpKind::Mod,
        k if k == BinOpKind::Mult as u8 => BinOpKind::Mult,
        _ => return None,
    };
    let scalar;
    let right: &Object = match b {
        // SAFETY: as `norm`.
        V::R(q) => unsafe { &*q },
        V::I(i) => {
            scalar = Object::Int(i);
            &scalar
        }
        V::F(f) => {
            scalar = Object::Float(f);
            &scalar
        }
        V::B(t) => {
            scalar = Object::Bool(t);
            &scalar
        }
        V::N => {
            scalar = Object::None;
            &scalar
        }
        V::Fn(_) | V::Bi(_) | V::Null => return None,
    };
    owned.own(crate::Interpreter::core_str_binop(left, right, op)?)
}

/// `format(v, "")` (an f-string's plain `FORMAT_VALUE`) of a string
/// (itself), an int, a float, a bool or `None` (its `str()`); `None`
/// (declined) for anything else, whose `__format__` or `__str__` could run
/// code.
fn text(owned: &mut Owned, v: V) -> Option<V> {
    let s = match v {
        // SAFETY: as `norm`.
        V::R(p) => return matches!(unsafe { &*p }, Object::Str(_)).then_some(v),
        V::I(i) => i.to_string(),
        V::F(x) => crate::object::float_repr(x),
        V::B(true) => "True".to_owned(),
        V::B(false) => "False".to_owned(),
        V::N => "None".to_owned(),
        V::Fn(_) | V::Bi(_) | V::Null => return None,
    };
    owned.own(Object::from_str(s))
}

/// Whether nothing after op `i` of `ops` can decline the evaluation: every
/// later op is a move, a constant, a return or a forward jump.
fn infallible_after(ops: &[Op], i: usize) -> bool {
    ops.iter().enumerate().skip(i + 1).all(|(k, op)| match *op {
        Op::Move { .. } | Op::Const { .. } | Op::Return { .. } => true,
        Op::Jump { target } => usize::from(target) > k,
        _ => false,
    })
}

/// [`Op::StoreItem`]: `cont[key] = val` of an exact dict by a key that
/// compares natively, or of an exact list at an in-range int, as compiled
/// stores run it (`Interpreter::dict_set_hot`, `list_set_hot`: a value it
/// displaces is one whose release runs nothing). The displaced value is
/// held by the evaluation until it ends, not released: registers may
/// still borrow from inside it (`rc = self.first[1][0]` before
/// `self.first[1] = self.first[1][1]`, then `return rc`). `None`, nothing
/// done, for anything else (no room to hold it, say).
fn store_item(owned: &mut Owned, cont: V, key: V, val: V) -> Option<()> {
    let V::R(cp) = cont else {
        return None;
    };
    if !owned.has_room() {
        return None;
    }
    let v = to_object(val)?;
    // SAFETY: as `norm`; the stores run no code.
    let old = unsafe {
        match &*cp {
            Object::Dict(d) => {
                let k = to_object(key)?;
                Interpreter::dict_set_hot(d, &k, || v)?
            }
            Object::List(xs) => {
                let V::I(i) = key else {
                    return None;
                };
                Interpreter::list_set_hot(xs, i, || v)?
            }
            _ => return None,
        }
    };
    owned.own(old).map(|_| ())
}

/// The most items an `UNPACK_SEQUENCE` evaluates frameless (see
/// [`Op::Unpack`]).
pub(crate) const UNPACK_MAX: usize = 8;

/// [`Op::Convert`]: `!s` (`kind` 1) of what [`text`] takes, or `!r` (2) of
/// a string, an int, a float, a bool or `None` (its native repr); `None`
/// (declined) for anything else, whose `__repr__` could run code.
fn convert(owned: &mut Owned, v: V, kind: u8) -> Option<V> {
    if kind == 1 {
        return text(owned, v);
    }
    let r = match v {
        // SAFETY: as `norm`.
        V::R(p) => match unsafe { &*p } {
            s @ Object::Str(_) => s.repr(),
            _ => return None,
        },
        V::I(i) => i.to_string(),
        V::F(x) => crate::object::float_repr(x),
        V::B(true) => "True".to_owned(),
        V::B(false) => "False".to_owned(),
        V::N => "None".to_owned(),
        V::Fn(_) | V::Bi(_) | V::Null => return None,
    };
    owned.own(Object::from_str(r))
}

/// [`Op::Unpack`]'s check: `Some` when `v` is an exact tuple or list of
/// `n` items.
fn unpack_ok(v: V, n: u8) -> Option<()> {
    let V::R(p) = v else {
        return None;
    };
    // SAFETY: as `norm`; a length read between instructions.
    let len = match unsafe { &*p } {
        Object::Tuple(t) => t.len(),
        Object::List(l) => unsafe { l.peek() }?.len(),
        _ => return None,
    };
    (len == usize::from(n)).then_some(())
}

/// The most pieces an f-string's join evaluates frameless (see
/// [`Op::Join`]).
pub(crate) const JOIN_MAX: usize = 16;

/// [`Op::Join`]: the strings `pieces` (at most [`JOIN_MAX`]) joined into a
/// new string, held by the evaluation; `None` if any piece isn't a string.
fn join(owned: &mut Owned, pieces: &[V]) -> Option<V> {
    let mut parts = [""; JOIN_MAX];
    for (part, piece) in parts.iter_mut().zip(pieces) {
        let V::R(p) = *piece else {
            return None;
        };
        // SAFETY: as `norm`.
        let Object::Str(s) = (unsafe { &*p }) else {
            return None;
        };
        *part = s;
    }
    owned.own(Object::Str(crate::shared_value::SharedStr::concat(
        &parts[..pieces.len()],
    )))
}

/// [`binary`] with a `bool` operand, which takes part as its int value
/// (`(a > b) - (a < b)`, the comparison idiom a `cmp_to_key` function
/// returns), except that two bools' `&`, `|` and `^` stay a `bool`, as
/// Python's do.
#[cold]
#[inline(never)]
fn bool_binary(a: V, b: V, kind: u8) -> Option<V> {
    if let (V::B(x), V::B(y)) = (a, b) {
        match kind {
            k if k == BinOpKind::BitAnd as u8 => return Some(V::B(x & y)),
            k if k == BinOpKind::BitOr as u8 => return Some(V::B(x | y)),
            k if k == BinOpKind::BitXor as u8 => return Some(V::B(x ^ y)),
            _ => {}
        }
    }
    let int = |v: V| match v {
        V::B(t) => V::I(i64::from(t)),
        v => v,
    };
    match (int(a), int(b)) {
        (x @ (V::I(_) | V::F(_)), y @ (V::I(_) | V::F(_))) => binary(x, y, kind),
        _ => None,
    }
}

pub(crate) fn binary(a: V, b: V, kind: u8) -> Option<V> {
    Some(match (a, b) {
        // `int / int` of operands a double holds exactly (at most `2**53`
        // in magnitude): their quotient is correctly rounded, as CPython's
        // `long_true_divide` gives it (`Fraction.__float__`).
        (V::I(a), V::I(b)) if kind == BinOpKind::Div as u8 => {
            const EXACT: i64 = 1 << 53;
            if b == 0 || !(-EXACT..=EXACT).contains(&a) || !(-EXACT..=EXACT).contains(&b) {
                return None;
            }
            V::F(a as f64 / b as f64)
        }
        (V::I(a), V::I(b)) => V::I(match kind {
            k if k == BinOpKind::Add as u8 => a.checked_add(b)?,
            k if k == BinOpKind::Sub as u8 => a.checked_sub(b)?,
            k if k == BinOpKind::Mult as u8 => a.checked_mul(b)?,
            k if k == BinOpKind::BitAnd as u8 => a & b,
            k if k == BinOpKind::BitOr as u8 => a | b,
            k if k == BinOpKind::BitXor as u8 => a ^ b,
            k if k == BinOpKind::RShift as u8 && (0..64).contains(&b) => a >> b,
            k if k == BinOpKind::LShift as u8 && (0..63).contains(&b) && ((a << b) >> b) == a => {
                a << b
            }
            // Floored, as Python's are, for any signs (`-x % 3`); a zero
            // divisor (the raise) and `MIN // -1` decline.
            k if k == BinOpKind::FloorDiv as u8 => {
                let q = a.checked_div(b)?;
                if (a % b != 0) && ((a < 0) != (b < 0)) {
                    q - 1
                } else {
                    q
                }
            }
            k if k == BinOpKind::Mod as u8 => {
                let r = a.checked_rem(b)?;
                if r != 0 && ((r < 0) != (b < 0)) {
                    r + b
                } else {
                    r
                }
            }
            // (A negative exponent gives a float: the full arm's.)
            k if k == BinOpKind::Pow as u8 && (0..64).contains(&b) => a.checked_pow(b as u32)?,
            _ => return None,
        }),
        (x, y) => {
            let (x, y) = match (x, y) {
                (V::F(x), V::F(y)) => (x, y),
                (V::I(x), V::F(y)) => (x as f64, y),
                (V::F(x), V::I(y)) => (x, y as f64),
                (V::B(_), _) | (_, V::B(_)) => return bool_binary(x, y, kind),
                _ => return None,
            };
            // SAFETY: as the core loop's `BINARY_OP` arm (the compiler
            // emits only valid kinds).
            let kind: BinOpKind = unsafe { std::mem::transmute(kind) };
            match Interpreter::leaf_float_op(x, y, kind)? {
                Object::Float(x) => V::F(x),
                _ => return None,
            }
        }
    })
}

/// `a[b]` that can't run code or raise: a list's or tuple's item at an
/// int index (borrowed: a leaf mutates no container), a dict's value for
/// a `str` or `int` key (the core loop's probe, which compares no other
/// key type), or an ASCII string's character (held by `owned`). Anything
/// else, a miss included, declines.
#[inline]
/// `item in cont` when the test runs no code (see
/// `Interpreter::leaf_contains`): a native container, never an instance,
/// whose own `__contains__` could reach this evaluation again. `None`
/// declines.
pub(super) fn contains(item: V, cont: V) -> Option<bool> {
    let V::R(c) = cont else {
        return None;
    };
    // SAFETY: as `norm`.
    let c = unsafe { &*c };
    if matches!(c, Object::Instance(_)) {
        return None;
    }
    let scalar;
    let item: &Object = match item {
        // SAFETY: as above.
        V::R(p) => unsafe { &*p },
        V::I(i) => {
            scalar = Object::Int(i);
            &scalar
        }
        V::B(b) => {
            scalar = Object::Bool(b);
            &scalar
        }
        V::N => &Object::None,
        V::F(_) | V::Fn(_) | V::Bi(_) | V::Null => return None,
    };
    Interpreter::leaf_contains(c, item)
}

fn subscr(owned: &mut Owned, a: V, b: V) -> Option<V> {
    let V::R(c) = a else {
        return None;
    };
    // An item of a container the evaluation holds itself (the list
    // `s.split(".")` made): held too, since the container goes with the
    // scratch and a pointer into it would outlive it (a borrowed result
    // read after the evaluation, `return s.split(".")[0]`).
    let held = owned.holds(c);
    let item = |owned: &mut Owned, p: *const Object| {
        if held {
            // SAFETY: an item of a live held container.
            owned.own(crate::clone_hot(unsafe { &*p }))
        } else {
            Some(norm(p))
        }
    };
    let index = |i: i64, n: usize| {
        let n = n as i64;
        let i = if i < 0 { i + n } else { i };
        (0..n).contains(&i).then_some(i as usize)
    };
    // SAFETY: as `norm`; the borrows end before anything could change the
    // containers (no Python runs during an evaluation).
    let mut cont = unsafe { &*c };
    // A built-in subclass's instance that keeps its base's `__getitem__`
    // (`self[key]` in an attribute dict's `__getattr__`): its payload's
    // item, as the native subscript reads it. A dict's miss declines like
    // any other (the full path calls `__missing__` or raises).
    if let Object::Instance(inst) = cont {
        match inst.native.get() {
            Some(p @ (Object::Dict(_) | Object::List(_) | Object::Tuple(_)))
                if Interpreter::native_payload_getitem(inst) =>
            {
                cont = p;
            }
            _ => return None,
        }
    }
    match (cont, b) {
        (Object::List(l), V::I(i)) => {
            let xs = unsafe { l.peek() }?;
            let p = &raw const xs[index(i, xs.len())?];
            item(owned, p)
        }
        (Object::Tuple(t), V::I(i)) => {
            let p = &raw const t[index(i, t.len())?];
            item(owned, p)
        }
        (Object::Str(s), V::I(i)) => {
            if crate::object::str_char_len(s) != s.len() {
                return None;
            }
            owned.own(Object::from_char(s.as_bytes()[index(i, s.len())?] as char))
        }
        // A plain sequence sliced by a slice of plain bounds (as the core
        // loop's container step slices it).
        (Object::List(_) | Object::Tuple(_) | Object::Str(_) | Object::Bytes(_), V::R(k))
            if matches!(unsafe { &*k }, Object::Slice(_)) =>
        {
            let Object::Slice(sl) = (unsafe { &*k }) else {
                return None;
            };
            if ![&sl.start, &sl.stop, &sl.step]
                .iter()
                .all(|v| matches!(v, Object::None | Object::Int(_)))
                || matches!(sl.step, Object::Int(0))
            {
                return None;
            }
            owned.own(crate::Interpreter::core_slice(cont, sl)?)
        }
        // (Any key that hashes and compares natively, a tuple's items
        // included.)
        (Object::Dict(d), _) => {
            let scalar;
            let key = match b {
                // SAFETY: as above.
                V::R(k) => unsafe { &*k },
                V::I(i) => {
                    scalar = Object::Int(i);
                    &scalar
                }
                V::F(x) => {
                    scalar = Object::Float(x);
                    &scalar
                }
                V::B(x) => {
                    scalar = Object::Bool(x);
                    &scalar
                }
                V::N => &Object::None,
                V::Fn(_) | V::Bi(_) | V::Null => return None,
            };
            let probe = crate::object::LeafProbe::new(key)?;
            let v: *const Object = unsafe { d.peek() }?.get(&probe)?;
            item(owned, v)
        }
        _ => None,
    }
}

/// `BUILD_LIST 0` / `BUILD_MAP 0`: a new empty list or dict, tracked like
/// the core loop's and held by the owned scratch. An allocation that would
/// trigger a collection is left to the core loop.
#[inline(always)]
/// A tuple of the first `n` (one to three) of `items`, held by `owned`.
/// (Tuples are never collector-tracked at build time, as the core loop's
/// `BUILD_TUPLE` arm builds them.)
fn new_tuple(owned: &mut Owned, items: [V; 3], n: u8) -> Option<V> {
    if crate::stdlib::tracemalloc_real::is_tracking()
        || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
    {
        return None;
    }
    let [a, b, c] = items;
    let t = match n {
        1 => Object::new_tuple_array([to_object(a)?]),
        2 => Object::new_tuple_array([to_object(a)?, to_object(b)?]),
        3 => Object::new_tuple_array([to_object(a)?, to_object(b)?, to_object(c)?]),
        _ => return None,
    };
    owned.own(t)
}

fn new_slice(owned: &mut Owned, items: [V; 3], n: u8) -> Option<V> {
    let bound = |v: V| match v {
        V::I(i) => Some(Object::Int(i)),
        V::N => Some(Object::None),
        _ => None,
    };
    let [a, b, c] = items;
    let step = if n == 3 { bound(c)? } else { Object::None };
    owned.own(Object::Slice(Rc::new(crate::object::PySlice {
        start: bound(a)?,
        stop: bound(b)?,
        step,
    })))
}

/// The most items a list or tuple literal evaluates frameless (see
/// [`Op::Seq`]).
pub(crate) const SEQ_MAX: usize = 8;

/// [`Op::Seq`]: a new list (`list`) or tuple of `items`, held by the
/// evaluation (a list tracked as `BUILD_LIST` tracks one).
fn new_seq(owned: &mut Owned, items: &[V], list: bool) -> Option<V> {
    if crate::stdlib::tracemalloc_real::is_tracking()
        || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
        || (list && crate::gc_trace::auto_collect_due())
    {
        return None;
    }
    // (A plain loop: collecting through `Option` cost 35 instructions an
    // item.)
    let mut objs = Vec::with_capacity(items.len());
    for &v in items {
        objs.push(to_object(v)?);
    }
    let obj = if list {
        let l = Object::new_list(objs);
        crate::gc_trace::track(&l);
        l
    } else {
        Object::new_tuple(objs)
    };
    owned.own(obj)
}

/// The most pairs a dict literal evaluates frameless (see [`Op::Map`]).
pub(crate) const MAP_MAX: usize = 8;

/// [`Op::Map`]: a new dict of the key and value pairs `items` (alternating),
/// each key one a native probe hashes and compares (a string, a number,
/// ...: no `__hash__` or `__eq__` runs), a later duplicate's value
/// replacing the earlier's as a literal's does; `None` for any other key.
fn new_map(owned: &mut Owned, items: &[V]) -> Option<V> {
    let V::R(p) = new_container(owned, true)? else {
        return None;
    };
    // SAFETY: the new dict the evaluation holds; nothing else sees it.
    let Object::Dict(cell) = (unsafe { &*p }) else {
        return None;
    };
    // SAFETY: as above.
    let d = unsafe { cell.peek_mut() }?;
    for &[k, v] in items.as_chunks::<2>().0 {
        let key = to_object(k)?;
        let value = to_object(v)?;
        let probe = crate::object::LeafProbe::new(&key)?;
        match d.probe_entry(&probe) {
            crate::dictmap::ProbeEntry::Occupied(e) => {
                // (The first key stays, as a literal keeps it.)
                let slot = e.into_mut();
                let old = std::mem::replace(slot, value);
                crate::drop_hot(old);
                crate::drop_hot(key);
            }
            crate::dictmap::ProbeEntry::Vacant(e) => {
                if !probe.miss_is_exact() {
                    return None;
                }
                e.insert(crate::object::DictKey(key), value);
            }
        }
    }
    Some(V::R(p))
}

fn new_container(owned: &mut Owned, dict: bool) -> Option<V> {
    if crate::stdlib::tracemalloc_real::is_tracking()
        || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
        || crate::gc_trace::auto_collect_due()
    {
        return None;
    }
    let obj = if dict {
        Object::Dict(Rc::new(crate::sync::RefCell::new(
            crate::object::DictData::with_capacity_and_hasher(0, crate::fasthash::FxBuildHasher),
        )))
    } else {
        Object::new_list(Vec::new())
    };
    crate::gc_trace::track(&obj);
    owned.own(obj)
}

/// An effect leaf's `recv.name = val` (at store `pc`), buffered until the
/// return commits it. An argument receiver is used in place; any other (a
/// field's value) is held by the owned scratch.
#[inline(always)]
fn plan_store(
    args: &[*const Object],
    owned: &mut Owned,
    pend: &mut Pending,
    rp: *const Object,
    val: V,
    pc: u16,
    name: u16,
) -> Option<()> {
    // SAFETY: as `norm`.
    let recv = unsafe { &*rp };
    if !matches!(recv, Object::Instance(_)) || pend.n == PENDING {
        return None;
    }
    let value = to_object(val)?;
    let rp = if args.iter().any(|&a| std::ptr::eq(a, rp)) {
        rp
    } else {
        let V::R(held) = owned.own(crate::clone_hot(recv))? else {
            return None;
        };
        held
    };
    pend.buf[pend.n].write((rp, u32::from(pc), u32::from(name), value));
    pend.n += 1;
    Some(())
}

impl Interpreter {
    /// `LOAD_GLOBAL` at `pc` of `code` in `f`'s namespaces, stamp-validated
    /// as the core loop's arm.
    #[inline(always)]
    fn plan_global(
        &self,
        code: &CodeObject,
        stamps: crate::Sites<'_, crate::StampSlot>,
        f: &crate::object::PyFunction,
        pc: u16,
    ) -> Option<V> {
        self.plan_global_at(code, stamps.get(usize::from(pc))?, f, pc)
    }

    /// [`Self::plan_global`] with the site's stamp slot in hand.
    #[inline(always)]
    fn plan_global_at(
        &self,
        code: &CodeObject,
        slot: &crate::StampSlot,
        f: &crate::object::PyFunction,
        pc: u16,
    ) -> Option<V> {
        use weavepy_compiler::InlineCache as IC;
        let pc = usize::from(pc);
        let (gdict, bdict) = (f.globals.as_ptr(), f.builtins.as_ptr());
        let gid = crate::specialize::rc_id(&f.globals);
        // SAFETY (raw dict reads): nothing runs code here.
        let g_stamp = unsafe { (*gdict).mutation_stamp() };
        let hit = match code.caches.get(pc as u32) {
            IC::LoadGlobalModule {
                globals_id,
                key_idx,
            } if globals_id == gid && slot.get() == [gid, g_stamp, 0] => unsafe {
                (*gdict).get_index(key_idx as usize)
            },
            IC::LoadGlobalBuiltin {
                builtins_id,
                key_idx,
            } if builtins_id == crate::specialize::rc_id(&f.builtins)
                && !self.globals_missing_gate()
                && slot.get() == [gid, g_stamp, unsafe { (*bdict).mutation_stamp() }] =>
            unsafe { (*bdict).get_index(key_idx as usize) },
            _ => return None,
        };
        Some(norm(hit?.1))
    }

    /// `src.name` (the `LOAD_ATTR` at `pc`): the latest buffered store to
    /// it, a cached instance field, or what the site resolves; a value the
    /// read hands back owned is held by the owned scratch.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn plan_attr<const GETTER: bool, const EFFECT: bool>(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        stamps: crate::Sites<'_, crate::StampSlot>,
        owned: &mut Owned,
        pend: &Pending,
        src: V,
        pc: u16,
        name: u16,
        nest: u8,
    ) -> Option<V> {
        let V::R(p) = src else {
            return None;
        };
        let (pc, name) = (u32::from(pc), u32::from(name));
        // SAFETY: as `norm`.
        let recv = unsafe { &*p };
        if EFFECT && pend.n > 0 {
            // A buffered store to this attribute, the latest.
            // (Read back as the store left it only through `object`'s own
            // `__getattribute__`: another one's answer is the full call's.)
            if let Some(v) = pend.latest_to(recv, name) {
                return match recv {
                    Object::Instance(inst) if Self::default_getattribute(inst.cls_raw()) => {
                        Some(norm(v))
                    }
                    _ => None,
                };
            }
        }
        match recv {
            Object::Instance(inst) => {
                if GETTER && inst.cls_raw().native_kind.get() != 0 {
                    return None;
                }
                // SAFETY: the receiver remains rooted by an argument or
                // owned scratch; no Python runs.
                match unsafe { Self::leaf_cached_instance_field(ext, code, inst, pc, name) } {
                    Some(v) => Some(norm(v)),
                    None => {
                        // A method of the class the site bound before.
                        if let Some(v) =
                            Self::leaf_bound_method_via(ext, code, inst, recv, pc, name)
                        {
                            return owned.own(v);
                        }
                        // A class value the site read for this class
                        // version (`self.version` of an `ipaddress`
                        // network).
                        if let Some(v) = Self::leaf_class_value_via(ext, code, inst, pc, name) {
                            return owned.own(v);
                        }
                        // A stale or absent site cache resolves through the
                        // site's own entries (a property through its getter).
                        match self.plan_getter::<EFFECT>(ext, pend, inst, recv, pc, nest) {
                            Some(v) => owned.own(v),
                            None => {
                                let v = Self::leaf_attr_resolve_site(code, inst, recv, pc, name)?;
                                owned.own(v)
                            }
                        }
                    }
                }
            }
            Object::Type(cls) => {
                if GETTER && !Self::plain_metaclass(cls) {
                    return None;
                }
                match stamps
                    .get(pc as usize)
                    .and_then(|s| crate::class_attr_hit(s, cls))
                {
                    Some(v) => owned.own(v),
                    // An attribute of a class under a Python metaclass the
                    // site found before (an enum's `_member_map_`): its
                    // stamp is filled only past the checks below.
                    None if !Self::plain_metaclass(cls) => {
                        match crate::meta_entry_hit(code, cls, pc as usize) {
                            Some(v) => owned.own(v),
                            None => {
                                let v = Self::leaf_load_type_attr(code, cls, pc, name)?;
                                owned.own(v)
                            }
                        }
                    }
                    None => {
                        let v = Self::leaf_load_type_attr(code, cls, pc, name)?;
                        // A scalar is a plain class value (see
                        // `leaf_load_type_attr`): remembered for the next
                        // read, which native code makes in line.
                        crate::class_attr_fill(code, cls, pc as usize, &v);
                        owned.own(v)
                    }
                }
            }
            Object::Module(module) => {
                if GETTER
                    && (crate::object::module_class(module).is_some()
                        || code.names.get(name as usize)?.starts_with("__"))
                {
                    return None;
                }
                owned.own(Self::leaf_load_attr_recv(code, recv, pc, name)?)
            }
            Object::Function(_) => owned.own(Self::leaf_load_attr_recv(code, recv, pc, name)?),
            _ => None,
        }
    }

    /// `recv.name` through the property getter the `LOAD_ATTR` site at `pc`
    /// remembers for the receiver's class (see [`crate::MethodSlot`]): a
    /// pure-leaf getter, evaluated one level down as a pure-leaf call is,
    /// at call-nesting depth `nest`.
    #[inline(never)]
    fn plan_getter<const EFFECT: bool>(
        &self,
        ext: &CodeConstObjects,
        pend: &Pending,
        inst: &crate::types::PyInstance,
        recv: &Object,
        pc: u32,
        nest: u8,
    ) -> Option<Object> {
        // Only while no store is buffered (the getter would not see one).
        if (EFFECT && pend.n > 0) || nest >= NEST {
            return None;
        }
        let slot = ext.method_slot(pc as usize)?;
        let cls = inst.cls_raw();
        // SAFETY: GIL-serialized; nothing here runs Python, so nothing
        // rebinds the getter or its code, or changes the class.
        let (f, fcode) = unsafe { slot.getter_peek(cls.attr_version.peek().key()) }?;
        if !Self::default_getattribute(cls)
            || !crate::code_is_part_leaf(fcode)
            || !Self::leaf_code_ok(fcode)
            || !crate::leaf_binds(fcode, 1)
            || crate::recursion::current_depth() + usize::from(nest) + 1
                >= crate::recursion::recursion_limit()
        {
            return None;
        }
        // A getter returning one of the instance's fields (`return
        // a._numerator` of `Fraction.numerator`): the field at the
        // getter's cached place, past a nested evaluation of its body.
        if let Some(v) = Self::field_getter_value(fcode, inst) {
            return Some(v);
        }
        self.leaf_eval_nested(fcode, f, &[std::ptr::from_ref(recv)], nest + 1)?
            .into_object()
    }

    /// The method-form load of `src.name` off the site's slot: the function
    /// and the receiver, or a class's function and the empty self slot (as
    /// the core loop's arm).
    #[inline(always)]
    fn plan_method(&self, code: &CodeObject, src: V, pc: u16, name: u16) -> Option<(V, V)> {
        let ms = crate::code_method_slot(code, u32::from(pc))?;
        self.plan_method_at(code, ms, src, name)
    }

    /// [`Self::plan_method`] with the site's method slot in hand.
    #[inline(always)]
    fn plan_method_at(
        &self,
        code: &CodeObject,
        ms: &crate::MethodSlot,
        src: V,
        name: u16,
    ) -> Option<(V, V)> {
        let p = match src {
            V::R(p) => p,
            // An `int` held unboxed (`x.bit_length()`): its type's method,
            // the receiver staying unboxed (the call stages it).
            V::I(i) => {
                let b = self.leaf_builtin_method_ptr(ms, &Object::Int(i), code, name)?;
                return Some((V::Bi(b), src));
            }
            // Likewise a `float` (`x.as_integer_ratio()` in `statistics`'
            // `_exact_ratio`, `x.is_integer()`).
            V::F(x) => {
                let b = self.leaf_builtin_method_ptr(ms, &Object::Float(x), code, name)?;
                return Some((V::Bi(b), src));
            }
            _ => return None,
        };
        // SAFETY: as `norm`.
        match unsafe { &*p } {
            Object::Instance(inst) => {
                let cls = inst.cls_raw();
                if !Self::default_getattribute(cls) {
                    return None;
                }
                let fp = ms.peek_fn(cls.attr_version.peek().key())?;
                // The instance's attributes must not shadow the method.
                if crate::inst_may_shadow(inst, code, u32::from(name)) {
                    return None;
                }
                Some((V::Fn(fp), V::R(p)))
            }
            Object::Type(cls) => Some((
                V::Fn(ms.peek_unbound(cls.attr_version.peek().key())?),
                V::Null,
            )),
            recv => {
                let b = self.leaf_builtin_method_ptr(ms, recv, code, name)?;
                Some((V::Bi(b), V::R(p)))
            }
        }
    }

    /// The evaluation's return of `v`: borrowed when the evaluation's
    /// scratch doesn't hold it (a pure body stores nothing, so it outlives
    /// the evaluation), otherwise owned, with an effect leaf's buffered
    /// stores committed first. The latest store to each attribute is the
    /// one that lands; every one must go through before any does (a decline
    /// touched nothing, and the ordinary call runs the body instead). A
    /// lone store is its own check: it declines whole.
    #[inline(always)]
    fn plan_finish<const EFFECT: bool>(
        &self,
        code: &CodeObject,
        ext: &CodeConstObjects,
        plan: &LeafPlan,
        owned: &Owned,
        pend: &mut Pending,
        v: V,
    ) -> Option<LeafRet> {
        if !EFFECT && !matches!(v, V::R(p) if owned.holds(p)) {
            return Some(LeafRet::Borrowed(v));
        }
        let r = to_object(v)?;
        if EFFECT && pend.n > 0 {
            let unique = plan.unique_stores;
            if pend.n > 1 {
                // With one receiver, appends of new attributes land in
                // order: `cursor` is its split length once the earlier ones
                // have. A store the shortcut can't vouch for may move the
                // layout: the rest check in full.
                let mut cursor = None;
                let mut split_ok = unique;
                for k in 0..pend.n {
                    if !unique && !pend.latest(k) {
                        continue;
                    }
                    let (rp, spc, name, _) = pend.get(k);
                    // SAFETY: stable receivers (see `Store`).
                    let Object::Instance(inst) = (unsafe { &**rp }) else {
                        return None;
                    };
                    let (spc, name) = (*spc as usize, *name);
                    let ready = if split_ok {
                        Self::core_store_attr_ready_split(ext, inst, spc, &mut cursor)
                    } else {
                        None
                    };
                    split_ok &= ready.is_some();
                    if !ready.unwrap_or_else(|| Self::leaf_attr_store_ready(code, inst, spc, name))
                    {
                        return None;
                    }
                }
            }
            let n = pend.n;
            for k in 0..n {
                if !unique && !pend.latest(k) {
                    continue;
                }
                let (rp, spc, name, value) = pend.get(k);
                // SAFETY: stable receivers (see `Store`).
                let Object::Instance(inst) = (unsafe { &**rp }) else {
                    return None;
                };
                // On `true` the value moved into the dict.
                if Self::leaf_attr_store(code, inst, *spc as usize, *name, value) {
                    pend.moved |= 1 << k;
                } else if n == 1 {
                    // The lone store declined, untouched.
                    return None;
                } else {
                    debug_assert!(false, "a ready store declined");
                }
            }
        }
        Some(LeafRet::Owned(r))
    }
}
