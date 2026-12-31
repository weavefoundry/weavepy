//! JITability analysis: bytecode → [`TFunc`], or a [`JitVerdict`]
//! explaining why a code object is outside the v1 subset.
//!
//! The pipeline is:
//!
//! 1. **Block construction** — split the instruction stream into basic
//!    blocks at jump targets / after control-flow ops, resolving
//!    WeavePy's relative jumps to absolute instruction indices.
//! 2. **Reachability** — keep only blocks reachable from entry.
//! 3. **Definite assignment** — a forward must-analysis whose only job
//!    is to compute the *live-in* local set (slots read before written)
//!    that the VM type-guards before entering native code.
//! 4. **Type inference fixpoint** — abstract-interpret each block (with
//!    an empty entry stack) to assign each local slot one stable
//!    [`JitType`], bailing on any unsupported opcode, unrepresentable
//!    constant, mixed-lane arithmetic, non-uniform local, or non-empty
//!    block-boundary stack.
//! 5. **Emission** — once types converge, re-walk and emit [`TStmt`]s /
//!    [`TBlock`]s into a [`TFunc`].

use std::collections::{BTreeSet, VecDeque};
use weavepy_codegen::fxhash::{FxHashMap as HashMap, FxHashSet as HashSet};

use weavepy_compiler::{
    BinOpKind, CodeObject, CompareKind, Constant, OpCode, UnaryKind, BINARY_OP_INPLACE_FLAG,
    COMPARE_OP_TO_BOOL_FLAG,
};

use crate::ir::{
    AdapterKind, ArithKind, AttrSiteMeta, BlockId, BufKind, BufSrc, CalleeSpanMeta, CmpKind,
    CompSavedMeta, CtorFieldSrc, GlobalGuard, IntRound, IterLane, IterLoopMeta, ListLoopMeta,
    MathFunc, MathGuardMeta, MethodRet, MethodSiteMeta, MethodSpanMeta, OsrEntry, PureFn,
    RangeLoopMeta, RangeStep, ResolvedGlobal, SliceOrigin, StrMethod, TBlock, TFunc, TOp, TStmt,
    TTerm, Turns, MAX_ZIP, UNBOX_FLOAT_ARITH, UNBOX_FLOAT_CMP, UNBOX_FLOAT_EXACT,
};
use crate::value::JitType;

/// RFC 0069 WS1 — the embedder's resolution of one `(slot, name)`
/// method probe: the class-resolved plain Python function's token in
/// the embedder's method table (which the embedder must keep parallel
/// to [`TFunc::method_sites`]), its positional arity (`self`
/// included), the arity minus trailing defaults, and its result
/// typing. The resolution is a prediction — the call helper
/// re-validates the class fingerprint and `__code__` identity per
/// call — but the *token assignment* must be stable across repeated
/// probes of the same `(slot, name)` pair (the analyzer probes during
/// both inference and emission).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MethodResolution {
    pub token: u32,
    pub arg_count: u32,
    pub min_args: u32,
    pub ret: MethodRet,
    /// The callee is a native accelerator's leaf method (`deque.pop`).
    pub native: bool,
    /// The native callee's object-lane result is a container element, so
    /// arithmetic on it speculates the integer lane (see
    /// [`SE::num_hint`]).
    pub elem: bool,
    /// The callee is a small pure leaf, which tier 2 calls through the
    /// leaf evaluator where the frame JIT puts its body in line (see
    /// [`TFunc::leaf_calls`]).
    pub leaf: bool,
}

/// Maximum receiver path retained by analysis. The final attribute read adds
/// one field, matching the largest chain the native helper can consume.
/// Deeper reads lose provenance and use the existing dynamic fallback.
const MAX_ATTR_PATH: usize = crate::runtime::MAX_ATTR_CHAIN_LEN - 1;

/// RFC 0071 WS3 — interned attribute-path provenance. An `Obj`-lane
/// value produced by an attribute load carries `(root local, chain of
/// names)` so a later access *through* it can be probed against the
/// live object the chain currently reaches. Segments form a parent-
/// linked interning tree; stack entries carry a segment index (they
/// must stay `Copy`).
#[derive(Debug, Default)]
pub struct PathArena {
    /// `(parent segment, root local slot, attribute name)`.
    segs: Vec<(Option<u32>, u32, String)>,
}

impl PathArena {
    /// Intern one more link on `parent` (rooted at `root`). `None`
    /// when the chain would exceed [`MAX_ATTR_PATH`].
    fn seg(&mut self, parent: Option<u32>, root: u32, name: &str) -> Option<u32> {
        if let Some(idx) = self
            .segs
            .iter()
            .position(|(p, r, n)| *p == parent && *r == root && n == name)
        {
            return Some(idx as u32);
        }
        if self.names(parent).len() >= MAX_ATTR_PATH {
            return None;
        }
        self.segs.push((parent, root, name.to_owned()));
        Some((self.segs.len() - 1) as u32)
    }

    /// The root local slot of a segment chain.
    fn root(&self, idx: u32) -> u32 {
        self.segs[idx as usize].1
    }

    /// The chain's names, root-first.
    fn names(&self, idx: Option<u32>) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = idx;
        while let Some(i) = cur {
            let (parent, _, name) = &self.segs[i as usize];
            out.push(name.clone());
            cur = *parent;
        }
        out.reverse();
        out
    }
}

#[cfg(test)]
mod path_tests {
    use super::{PathArena, MAX_ATTR_PATH};

    #[test]
    fn interning_reuses_paths_and_rejects_unbounded_growth() {
        let mut arena = PathArena::default();
        for root in [0, 1] {
            let mut parent = None;
            for depth in 1..=MAX_ATTR_PATH {
                let next = arena.seg(parent, root, "next").expect("bounded path");
                assert_eq!(arena.seg(parent, root, "next"), Some(next));
                assert_eq!(arena.root(next), root);
                assert_eq!(arena.names(Some(next)), vec!["next"; depth]);
                parent = Some(next);
            }
            for _ in 0..100 {
                assert_eq!(arena.seg(parent, root, "next"), None);
            }
        }
        assert_eq!(arena.segs.len(), 2 * MAX_ATTR_PATH);
    }
}

/// RFC 0073 WS1 — the *element residue* path segment: a probe path
/// whose first step is this sentinel roots at a **list** local and
/// walks into an *exemplar element* (the first instance the embedder
/// finds scanning the live list) instead of a real attribute. Used
/// when a receiver local has no live value at compile time but its
/// values provably come from elements of a live list local (a loop
/// target over that list, or a subscript result bound from it). Like
/// every probe this is a prediction: the burned fingerprints
/// re-validate `(type_id, ver)` per access, so an element of an
/// unexpected class deopts, never misbehaves. The name is not a
/// legal identifier, and probe paths only ever contain names the
/// analyzer read from `LOAD_ATTR`, so no collision can arise.
pub const ELEM_SENTINEL: &str = "[elem]";

/// The embedder's shape probes (RFC 0061/0065 WS5, 0069 WS1/WS2),
/// bundled so the inference and emission passes share one source of
/// truth.
#[allow(missing_debug_implementations)]
pub struct Probes<'a> {
    /// Element lane of a local currently holding a homogeneous `int`/
    /// `float` list (`Some(Unknown)` = an *empty* list: definitely a
    /// list, but with no lane evidence — only `append` can pin it).
    pub list: &'a mut dyn FnMut(u32) -> Option<JitType>,
    /// RFC 0073 WS2 — `(key lane, value lane)` of a local currently
    /// holding an *exact* `dict` whose sampled keys are uniformly
    /// exact-`str` or `int` and whose sampled values are uniformly
    /// `Int`/`Float`/`Obj` (instances and `None`).
    /// `Some((Unknown, Unknown))` = an *empty* dict (definitely a
    /// dict, but with no lane evidence — stores still admit, their
    /// lanes come from the operands). The lanes are burned *per site*
    /// and every helper re-validates per access, so a heterogeneous
    /// tail costs a deopt, never correctness.
    pub dict: &'a mut dyn FnMut(u32) -> Option<(JitType, JitType)>,
    /// `(slot, path, name, store)` → the value lane of an eligible
    /// instance attribute on the object reached by walking `path` from
    /// the local currently in `slot` (RFC 0065 WS5; RFC 0071 WS3 adds
    /// the chain walk). Eligibility mirrors the tier-1 inline-cache
    /// predicate: no `__getattr__`/`__getattribute__`, no shadowing
    /// data descriptor, name present in the instance dict — plus,
    /// RFC 0071 WS2, the store-only new-key shape reported as
    /// `Some(Unknown)`.
    pub attr: &'a mut dyn FnMut(u32, &[String], &str, bool) -> Option<JitType>,
    /// RFC 0069 WS1 — `(slot, path, name)` → the class-resolved method
    /// on the instance reached by walking `path` from the local
    /// currently in `slot`, when the shape is eligible (plain function
    /// on the class, not shadowed by an instance attribute, receiver
    /// an instance with a pinnable class).
    pub method: &'a mut dyn FnMut(u32, &[String], &str) -> Option<MethodResolution>,
    /// RFC 0069 WS2 — `(global_name, attr)` → `true` when the global
    /// currently resolves to the canonical `math` module *and* its
    /// `attr` is the canonical intrinsic function (the embedder
    /// snapshots both as entry guards).
    pub math: &'a mut dyn FnMut(&str, &str) -> bool,
    /// RFC 0073 WS1 — `(class global name, attr)` → the field's index
    /// in the class's post-construction canonical shape and its value
    /// source, when the class's `__init__` is the pure store prologue.
    /// Consulted only when the live probe fails on a local (re)bound
    /// from that class's burned-in constructor call. A prediction like
    /// every probe: the guard snapshot re-resolves and the runtime
    /// helpers re-validate per access.
    pub ctor_field: &'a mut dyn FnMut(&str, &str) -> Option<(u32, CtorFieldSrc)>,
    /// RFC 0069 WS3 — the *observed* scalar lane of a parameter slot in
    /// the requesting activation (`None` = not a managed scalar, or no
    /// live activation to observe). Purely a prediction: every typed
    /// parameter slot is entry-guarded, so a call with a differently-
    /// typed argument falls back to the interpreter. The embedder
    /// supplies this only on a *retry* after an unseeded analysis
    /// failed with [`JitVerdict::TypeUnknown`], so shapes the fixpoint
    /// can type on its own never pick up extra guards or conflicts.
    pub param: &'a mut dyn FnMut(u32) -> Option<JitType>,
    /// RFC 0073 WS5 — `(callee token, keyword name)` → the parameter
    /// slot the keyword binds in that callee's signature, or `None`
    /// when it doesn't bind cleanly (unknown name, positional-only
    /// parameter, or a constructor callee — those keyword sites stay
    /// interpreted). The token is the same callee-table index carried
    /// by [`crate::ir::ResolvedGlobal::PyFunc`]; the embedder's
    /// per-call code-identity guard keeps a rebound `__code__` (with
    /// renamed parameters) from ever reaching the burned permutation.
    pub kw_slot: &'a mut dyn FnMut(u32, &str) -> Option<u32>,
    /// RFC 0074 WS1 — `name` → the obj-global token and graded lane
    /// for a `LOAD_GLOBAL` the specialized resolutions don't burn
    /// (an arbitrary object, or a specialized resolution used
    /// outside its recognized shape — `range` as a value). The
    /// embedder assigns tokens in first-probe order (memoized per
    /// name, parallel to its obj-global table) and snapshots the
    /// resolved object behind the ordinary identity guard. `None`
    /// only when the name doesn't resolve at all (a genuine
    /// `NameError` shape — the frame stays interpreted).
    pub obj_global: &'a mut dyn FnMut(&str) -> Option<(u32, JitType)>,
    /// RFC 0076 WS6 — the *observed* lane of closure cell `idx` (the
    /// interpreter's `cellvars` ++ `freevars` layout) in the
    /// requesting activation: an unboxed scalar lane, or the nullable
    /// object lane for any other bound payload (re-read and freshly
    /// pinned per access — no burn-in). `None` = unbound or no live
    /// activation to observe. A prediction like every probe: the
    /// cell helpers re-validate the lane per access (cells are shared
    /// mutable state — another closure can rebind between accesses),
    /// so a lane surprise deopts, never misbehaves.
    pub cell: &'a mut dyn FnMut(u32) -> Option<JitType>,
    /// RFC 0076 WS8 — whether local `slot` currently holds *some* live
    /// value in the requesting activation (any object at all; no
    /// grading). Consulted only by the generic-attribute fallback to
    /// separate the residue classes: a live receiver whose shape
    /// grading failed (a shadowed slot, a version-tag miss on a
    /// long-lived instance, a non-instance object) rides the
    /// object lane and the eager [`TOp::DynAttrGet`] helper; an
    /// *unbound* slot keeps the retriable probe-miss verdict, so a
    /// later training point can still specialize.
    pub obj: &'a mut dyn FnMut(u32) -> bool,
    /// Whether local `slot` holds a plain Python function, or a method
    /// bound to one, in the requesting activation: a dynamic call of it
    /// runs Python through the generic call helper (see
    /// [`TFunc::py_dyn_calls`]).
    /// (A global's name index with [`PY_CALLEE_GLOBAL`] set asks the same
    /// of the global that name resolves to.)
    pub py_callee: &'a mut dyn FnMut(u32) -> bool,
    /// Whether the `BINARY_SUBSCR` or `COMPARE_OP` at this pc has called a
    /// plain Python method (`__getitem__`, `__lt__`) or seen instance
    /// operands, whose method the frame JIT calls in line or directly where
    /// tier 2 goes through the interpreter's subscript or comparison: such
    /// an operation of the object lane counts as a dynamic Python call
    /// (see [`TFunc::py_dyn_calls`]).
    pub py_operator: &'a mut dyn FnMut(u32) -> bool,
    /// The lane a call of callee `token` at this pc returns when it's
    /// passed these arguments, scalars and instances alone, for a callee
    /// whose body runs in line at such a call (see
    /// [`crate::InlineMethod::of_function`]): the site types by what it
    /// passes, not by what the callee was compiled for. (A scalar lane, or
    /// the object lane for `None`.)
    pub call_ret: &'a mut dyn FnMut(u32, u32, &[CallArg]) -> Option<JitType>,
    /// The observed lane of local `slot` in the requesting activation,
    /// graded like [`Self::param`] (scalars, `str`, `bytes`, and the
    /// object lane; lists and dicts stay `None` for their use-site
    /// probes) but for any slot and on every attempt. A region compile
    /// (see `Carve`) seeds the locals an OSR-only loop reads before it
    /// writes them from here, since the code that assigned them never
    /// runs natively.
    pub local: &'a mut dyn FnMut(u32) -> Option<JitType>,
    /// What the live loop iterator at interpreter-stack index `depth` in
    /// the requesting activation steps, `None` when the slot holds no
    /// iterator.
    /// Consulted only for an OSR-only loop that contains
    /// [`Self::entry_pc`] (so the stack is that loop's own).
    pub stack_iter: &'a mut dyn FnMut(u32, u32) -> Option<IterLane>,
    /// The element lanes of local `slot`'s live value in the requesting
    /// activation when it's a list or tuple of 2-tuples (a sparse row
    /// of `(index, weight)` pairs): each component is `Int` or `Float`
    /// when every sampled pair agrees, `Obj` otherwise. Trains a
    /// `for a, b in <local>:` loop's variable lanes; the step helper
    /// re-validates every element, so it's only a prediction.
    pub pairs: &'a mut dyn FnMut(u32) -> Option<(JitType, JitType)>,
    /// How the object reached by walking `path` from local `slot` (or the
    /// global of a name index with [`PY_CALLEE_GLOBAL`] set) holds its
    /// items, when compiled code can index it directly (see
    /// [`TOp::BufGet`]). The code asks again for the items' address before
    /// it uses it, so it's only a prediction.
    pub buf: &'a mut dyn FnMut(u32, &[String]) -> Option<BufKind>,
    /// The pc the requesting activation stands at (a loop header for an
    /// OSR request, `0` for a fresh call), `None` without an activation.
    pub entry_pc: Option<u32>,
    /// Whether an *environmental* failure (a value the requesting
    /// activation doesn't have yet) may carve its loop out of the region
    /// rather than fail the analysis. The embedder sets it on its final,
    /// seeded attempt, so an unseeded first attempt still fails with the
    /// verdict that asks for seeding.
    pub carve_env: bool,
    /// What earlier analyses of this code object carved out (see
    /// [`Carved`]), for this one to start from and add to; `None` to
    /// start from nothing.
    pub carved: Option<&'a mut Carved>,
    /// RFC 0071 WS3 — the analysis-local attribute-path interner (the
    /// analyzer owns the entries; it lives here so both passes and the
    /// probe adapters share it without threading another parameter).
    pub paths: &'a mut PathArena,
}

/// Why a code object could not be compiled by the v1 JIT. Carried back
/// to the VM so it can mark the frame `NotJitable` and stop retrying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitVerdict {
    /// An opcode outside the supported subset (named for diagnostics).
    UnsupportedOpcode(&'static str),
    /// A `LOAD_CONST` of a non-`int`/`float`/`bool` constant.
    UnsupportedConst,
    /// A local slot is assigned two different lanes across the region.
    NonUniformLocal(u32),
    /// An operand's type could not be resolved to a representable lane.
    TypeUnknown,
    /// The operand stack is non-empty at a basic-block boundary
    /// (short-circuit / ternary in the hot region).
    NonEmptyBoundaryStack,
    /// Arithmetic / comparison mixing `int` and `float` lanes.
    MixedArithTypes,
    /// The abstract stack underflowed (malformed or unsupported shape).
    StackUnderflow,
    /// A jump resolved outside the instruction stream.
    BadJumpTarget,
    /// Signature / kind the whole-function JIT doesn't handle
    /// (generators, `*args`, class bodies, …).
    UnsupportedSignature,
    /// Trivial / empty body — not worth compiling.
    Trivial,
    /// Type inference did not converge within the iteration budget.
    NotConverged,
    /// RFC 0073 WS1 — an *environmental* failure: a live-value probe
    /// (attribute shape, method resolution, receiver provenance)
    /// found no value to inspect, typically because the receiver
    /// local is still unbound in the activation that triggered the
    /// compile (an OSR entry from an earlier loop). Unlike the
    /// structural verdicts this one is retriable: a later attempt —
    /// when the local is live — may succeed, so the embedder should
    /// not retire the code object on it.
    ProbeMiss(&'static str),
    /// RFC 0076 WS7 — a burned `LOAD_GLOBAL`-born callee marker
    /// escaped into data flow (stored, passed as an argument, tested,
    /// returned). Carries the escaping load's name index; the
    /// analyzer's demotion retry consumes it internally — re-planning
    /// the frame with that name's loads riding identity-guarded
    /// object pins ([`crate::ir::TOp::PushGlobalObj`]) so the value
    /// is plain and its uses (including a `CALL` through the
    /// opaque-call lane) admit. It surfaces to the embedder only when
    /// the retry budget is exhausted, and is then terminal like any
    /// `UnsupportedOpcode`.
    CalleeEscapes(u32),
    /// A local that held a character (see [`JitType::Char`]) is given
    /// something else too: it holds the string from then on. Consumed by
    /// the analyzer's retries, like [`Self::CalleeEscapes`].
    CharLocal(u32),
}

/// A raw basic block over the original instruction indices.
#[derive(Debug, Clone)]
struct RawBlock {
    start: usize,
    end: usize,
    succs: Vec<usize>,
}

/// Maximum type-inference iterations before giving up.
const MAX_INFER_ITERS: usize = 64;

/// The bytecode rewrite plan computed before block construction
/// (RFC 0058 WS4): which pcs become no-ops, which `CALL`s store range
/// bounds into synthetic slots, which `FOR_ITER`s become counted-loop
/// terminators, and which `LOAD_GLOBAL`s burn in as constants.
#[derive(Default)]
struct Plan {
    /// pcs erased from the rewritten program: the `LOAD_GLOBAL range`,
    /// `GET_ITER`, `END_FOR`, and an explicit unit-step `LOAD_CONST 1`.
    nop: HashSet<usize>,
    /// `CALL` pcs → (values to pop, cur slot, stop slot). One popped
    /// value means `range(stop)` (cur seeds to 0); two means
    /// `range(start, stop)`; three, that the step goes into the slot after
    /// the stop's.
    calls: HashMap<usize, (u8, u32, u32)>,
    /// `FOR_ITER` pcs → (cur slot, stop slot, loop variable slot).
    headers: HashMap<usize, (u32, u32, u32)>,
    /// The fused `STORE_FAST` pc directly after each `FOR_ITER` → its
    /// slot. The `ForRange` terminator performs this store.
    fused_store: HashMap<usize, u32>,
    /// The stores of a loop over a constant tuple (see [`const_table`]):
    /// their pcs → the slot the step leaves its index in, the table of
    /// [`Self::tables`] the variable's value comes from, and its lane.
    table_store: HashMap<usize, (u32, u32, JitType)>,
    tables: Vec<std::sync::Arc<[u64]>>,
    /// Such a loop's `GET_ITER` → its two slots and how many items it
    /// steps.
    table_iter: HashMap<usize, (u32, u32, i64)>,
    /// `LOAD_GLOBAL` name index → resolution (resolved once up front so
    /// the inference fixpoint doesn't re-query the embedder).
    globals: HashMap<u32, ResolvedGlobal>,
    /// Entry guards, deduplicated by name.
    guards: Vec<GlobalGuard>,
    /// Rewritten loops, outermost-first.
    loops: Vec<RangeLoopMeta>,
    /// RFC 0071 WS4 — rewritten `GET_ITER` pcs of recognized list
    /// loops → (seq synthetic slot, index synthetic slot). The op pops
    /// the pinned list into the seq slot and zeroes the index.
    get_iter: HashMap<usize, (u32, u32)>,
    /// RFC 0071 WS4 — list-loop `FOR_ITER` pcs → (seq slot, index
    /// slot, loop variable slot).
    iter_headers: HashMap<usize, (u32, u32, u32)>,
    /// RFC 0071 WS4 — the fused `STORE_FAST` pc after each list-loop
    /// `FOR_ITER` → its slot (the `ForList` terminator performs this
    /// store; the variable's lane comes from the header's element
    /// lane, not a forced `Int`).
    fused_store_iter: HashMap<usize, u32>,
    /// RFC 0071 WS4 — rewritten list loops, ascending `live_from`.
    list_loops: Vec<ListLoopMeta>,
    /// RFC 0073 WS1 — recognized inlined-comprehension loops, keyed
    /// by their `FOR_ITER` pc.
    comp_headers: HashMap<usize, CompHeaderPlan>,
    /// The comprehensions' first `FOR_ITER`s by their `GET_ITER`s.
    comp_heads: HashMap<usize, usize>,
    /// RFC 0073 WS1 — comprehension accumulator `BUILD_LIST 0` pcs →
    /// the synthetic slot carrying the accumulator's element lane
    /// through the inference fixpoint.
    comp_acc: HashMap<usize, u32>,
    /// CPython 3.14 folds a literal list of three or more constants
    /// into `BUILD_LIST 0; LOAD_CONST (c0, ..); LIST_EXTEND 1`. The
    /// `BUILD_LIST` pc → the tuple constant's index; the two trailing
    /// instructions erase (`nop`) and the build arm reads the elements
    /// straight from the constant pool.
    const_list: HashMap<usize, u32>,
    /// RFC 0073 WS5 — recognized `CALL_KW` pcs → the names-tuple
    /// constant index. The preceding `LOAD_CONST` (the names tuple) is
    /// erased from the trace (`nop`); the call arm reads the names
    /// straight from the constant pool.
    call_kw: HashMap<usize, u32>,
    /// RFC 0074 WS1 — `LOAD_GLOBAL` name index → `(obj-global token,
    /// graded lane)` for names the specialized resolutions don't burn
    /// (or specialized resolutions used outside their recognized,
    /// erased shapes — `range` as a value). Consulted by the
    /// `LOAD_GLOBAL` arms *before* [`Self::globals`]; erased pcs never
    /// consult either.
    obj_globals: HashMap<u32, (u32, JitType)>,
    /// RFC 0074 WS3 — tuple-target loop `FOR_ITER` pcs → the second
    /// loop-variable slot (the first rides
    /// [`Self::fused_store_iter`]); the `UNPACK_SEQUENCE 2` and both
    /// `STORE_FAST`s are erased, performed by the `ForIterPair`
    /// terminator.
    pair_headers: HashMap<usize, u32>,
    /// RFC 0074 WS3 — tuple-target loop `GET_ITER` pcs → the statically
    /// recognized pair *source*, so the capture can train the element
    /// lanes from the live container probes (`for k, v in d.items():`
    /// and `for i, x in enumerate(xs):`). Purely a lane prediction: the
    /// ops still emit generically (`DynAttrGet`/`CallDyn`/the
    /// materializing capture) and the step helper re-validates each
    /// element's lane, so a surprise deopts at the erased
    /// `UNPACK_SEQUENCE`, never miscompiles.
    pair_src: HashMap<usize, PairSrc>,
    /// `LOAD_GLOBAL` pcs of builtins that read their *caller's frame*
    /// (`eval`/`exec`/`locals`/`vars`/`dir` without arguments, the
    /// zero-argument `super`, `breakpoint`): native locals live in the
    /// JIT's buffer, not the interpreter frame those builtins inspect.
    frame_readers: HashSet<usize>,
    /// Cold exits: statement-start pcs where native code hands the rest of
    /// the activation to the interpreter (see `carve_step`).
    cold: HashSet<usize>,
    /// Typed `[]` accumulators: a `BUILD_LIST 0` pc → the local it is
    /// stored into. When that local is assigned nothing but empty-list
    /// literals, its list lane is the lane its appends pin (see
    /// `infer_append`), and the literal takes it.
    lane_lists: HashMap<usize, u32>,
    /// `list(range(...))` sites: the outer `CALL` pc → (bounds to pop,
    /// the erased `LOAD_GLOBAL list` pc — the deopt point). The callee
    /// loads, their `PUSH_NULL`s, the inner `CALL` and a unit step erase.
    list_range: HashMap<usize, (u8, usize)>,
    /// The iterators of `for` loops whose code stays interpreted around
    /// a native root (see [`Region`]): seq synthetic slot → the
    /// iterator's interpreter-stack depth. Native code never steps one;
    /// it rides the object lane from the root's entry to its exits.
    passthrough: HashMap<u32, u32>,
    /// Numeric speculation: the locals an opaque value stored into may
    /// take the scalar lane the live activation holds in them, guarded at
    /// each such store (see `num_spec_lane`). Locals the code reads into
    /// arithmetic or a comparison, never tests against `None`, and no
    /// earlier attempt found stored on another lane.
    num_slots: HashSet<u32>,
    /// The locals a character is stored into as a string: some other store
    /// gives them another lane (see [`JitVerdict::CharLocal`]).
    no_chars: HashSet<u32>,
    /// How many of the locals are parameters, which hold strings: callers
    /// pass them.
    params: u32,
    /// Counted ranges whose bounds are expressions (see
    /// [`range_prefix`]): the erased `range` load's pc → its `CALL`'s
    /// pc. A side exit between them rebuilds the callee (a span like a
    /// `len` callee's).
    range_spans: HashMap<usize, usize>,
    /// The tuple-target loops over `enumerate(..)` or `zip(..)` stepped as
    /// indexed lists (see [`TTerm::ForLists`]), by their `FOR_ITER` pc.
    adapters: HashMap<usize, AdapterLoop>,
    /// Synthetic slots appended after the code object's real locals.
    n_synth: u32,
}

/// One loop of [`Plan::adapters`]. Its arguments stay ordinary stack
/// values, taken into the loop's slots at the `GET_ITER`; the callee's
/// load, the `CALL`, the unpack and the stores erase. One whose arguments
/// aren't all lists demotes the callee's name, and the loop is planned
/// again over the real iterator.
#[derive(Debug, Clone, Copy)]
struct AdapterLoop {
    kind: AdapterKind,
    /// The callee's name index.
    name: u32,
    seq_slot: u32,
    /// The elements' variables, a list each.
    var_slots: [u32; MAX_ZIP],
    /// `enumerate`'s counter variable.
    count_slot: Option<u32>,
}

impl AdapterLoop {
    /// The list lanes inference settled on, or `None` before it has.
    fn lanes(&self, local_types: &[Option<JitType>]) -> Option<[JitType; MAX_ZIP]> {
        let mut out = [JitType::Unknown; MAX_ZIP];
        for k in 0..self.kind.lists() {
            let slot = AdapterKind::list_slot(self.seq_slot, k);
            out[k as usize] = local_types.get(slot as usize).copied().flatten()?;
        }
        Some(out)
    }
}

/// RFC 0074 WS3 — a statically recognized tuple-target loop source
/// (the local slot the container probes inspect).
#[derive(Debug, Clone, Copy)]
enum PairSrc {
    /// `<local>.items()` — key/value lanes from the dict probe.
    DictItems(u32),
    /// `enumerate(<local>)` over a certified canonical `enumerate` —
    /// `Int` index, element lane from a list or exact-bytes source.
    Enumerate(u32),
    /// `<local>` itself, a list or tuple of pairs — lanes from the
    /// pair probe.
    Local(u32),
}

/// RFC 0073 WS1 — one recognized inlined comprehension (PEP 709
/// shape): `GET_ITER; LOAD_FAST_AND_CLEAR t; SWAP 2; BUILD_LIST 0;
/// SWAP 2; FOR_ITER; STORE_FAST t; …; JUMP_BACKWARD; END_FOR;
/// POP_TOP; SWAP 2; STORE_FAST t`, with a `LOAD_FAST_AND_CLEAR` and a
/// restoring store for each of its targets (those of all its `for`
/// clauses, and of the comprehensions in it). The saves/restores and the
/// iterator plumbing erase; the accumulator stays a real stack value
/// across the loop.
#[derive(Debug, Clone)]
struct CompHeaderPlan {
    /// The comprehension's targets' local slots, proven unbound at the
    /// prologue (no store to one exists outside recognized comprehension
    /// loops).
    saved: Vec<u32>,
    /// The first `LOAD_FAST_AND_CLEAR` pc — from here the parked
    /// `Unbound`s ride the interpreter stack.
    saved_from: u32,
    /// The epilogue's last restoring `STORE_FAST` pc (exclusive end).
    saved_to: u32,
    /// The `END_FOR` pc (loop exit; body is `(header, exit)`).
    exit: usize,
    /// Synthetic inference-only slot carrying the accumulator's
    /// element lane (never materialized at runtime).
    acc_lane_slot: u32,
}

impl Plan {
    /// `true` when the interpreter would have a live iterator on its
    /// stack at `pc` — i.e. `pc` is inside some rewritten loop (range
    /// or list).
    fn in_loop_span(&self, pc: usize) -> bool {
        self.loops
            .iter()
            .any(|l| (l.live_from as usize) <= pc && pc < l.live_to as usize)
            || self
                .list_loops
                .iter()
                .any(|l| (l.live_from as usize) <= pc && pc < l.live_to as usize)
    }

    /// How many rewritten-loop iterators the *interpreter's* stack
    /// holds at `pc` (range and list loops both park one erased
    /// iterator there for their whole span).
    fn live_iters_at(&self, pc: usize) -> u32 {
        let ranges = self
            .loops
            .iter()
            .filter(|l| (l.live_from as usize) <= pc && pc < l.live_to as usize)
            .count();
        let lists = self
            .list_loops
            .iter()
            .filter(|l| (l.live_from as usize) <= pc && pc < l.live_to as usize)
            .count();
        (ranges + lists) as u32
    }

    /// RFC 0073 WS1 — how many *hidden* entries the interpreter's
    /// stack holds at `pc` beyond the analyzer's model stack: live
    /// loop iterators, the parked saved-target values of live inlined
    /// comprehensions, and the erased `range` callee and its null
    /// marker while expression bounds evaluate above them. This is the
    /// model-to-physical depth correction for every recorded
    /// `interp_depth`.
    fn hidden_at(&self, pc: usize) -> u32 {
        let saved: usize = self
            .comp_headers
            .values()
            .filter(|c| (c.saved_from as usize) <= pc && pc < c.saved_to as usize)
            .map(|c| c.saved.len())
            .sum();
        // The callee loads at `callee` and its `PUSH_NULL` follows; both
        // stay until the `CALL` consumes them.
        let range_callees: usize = self
            .range_spans
            .iter()
            .filter(|&(&callee, &call)| callee < pc && pc <= call)
            .map(|(&callee, _)| 1 + usize::from(pc > callee + 1))
            .sum();
        self.live_iters_at(pc) + (saved + range_callees) as u32
    }

    /// What the comprehension whose loop is at `head` makes an item for each
    /// of, where that's known as it starts: the numbers of a range, or a
    /// list's items.
    fn turns(
        &self,
        code: &CodeObject,
        head: usize,
        local_types: &[Option<JitType>],
    ) -> Option<Turns> {
        if !fills_once_a_turn(code, head) {
            return None;
        }
        if let Some(&(cur, stop, _)) = self.headers.get(&head) {
            let counted = self
                .loops
                .iter()
                .any(|l| l.cur_slot == cur && l.step == RangeStep::Const(1));
            return counted.then_some(Turns::Range { cur, stop });
        }
        let &(seq, _, _) = self.iter_headers.get(&head)?;
        let lane = local_types.get(seq as usize).copied().flatten()?;
        lane.is_list().then_some(Turns::List(seq))
    }

    /// The `FOR_ITER` of the loop whose `GET_ITER` is at `pc`: right after
    /// it, or past a comprehension's start.
    fn header_after(&self, pc: usize) -> usize {
        self.comp_heads.get(&pc).copied().unwrap_or(pc + 1)
    }

    /// Whether the `FOR_ITER` at `pc` is a list comprehension's, of any of
    /// its clauses: values lie under its iterator (the list it makes, at
    /// least).
    fn in_comp(&self, pc: usize) -> bool {
        self.comp_headers.contains_key(&pc) || self.comp_lane_for_body(pc).is_some()
    }

    /// RFC 0073 WS1 — the accumulator lane slot of the innermost
    /// comprehension whose loop body contains `pc`, if any.
    fn comp_lane_for_body(&self, pc: usize) -> Option<u32> {
        self.comp_headers
            .iter()
            .filter(|(&h, c)| h < pc && pc < c.exit)
            .max_by_key(|(&h, _)| h)
            .map(|(_, c)| c.acc_lane_slot)
    }
}

/// Analyze a code object. `resolve` maps a `LOAD_GLOBAL` name to what it
/// currently resolves to (the embedder re-validates every resolution as
/// an entry guard). Returns the typed IR on success or a [`JitVerdict`]
/// describing the first disqualifying property found.
///
/// Convenience wrapper over [`analyze_with_probe`] with no pinned-list
/// probing (RFC 0061 WS5) — subscripted locals disqualify the frame.
pub fn analyze(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
) -> Result<TFunc, JitVerdict> {
    analyze_with_probe(code, resolve, &mut |_| None)
}

/// [`analyze`] with a pinned-list lane probe (RFC 0061 WS5). When a
/// local slot is subscripted before any other typing evidence exists,
/// `probe_list` reports the slot's *observed* shape in the requesting
/// activation — `Some(Int)`/`Some(Float)` for a homogeneous `int`/
/// `float` list, `None` otherwise. A probed lane is only a prediction:
/// the embedder re-validates it as an entry guard on every native
/// entry, and the list helpers re-check shape per access.
pub fn analyze_with_probe(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    probe_list: &mut dyn FnMut(u32) -> Option<JitType>,
) -> Result<TFunc, JitVerdict> {
    analyze_with_probes(code, resolve, probe_list, &mut |_, _, _| None)
}

/// [`analyze_with_probe`] with an attribute-site probe (RFC 0065 WS5).
/// `probe_attr(slot, name, store)` reports the observed scalar value
/// lane of an instance-dict attribute on the local currently in
/// `slot`, or `None` when the receiver shape is ineligible. Like the
/// list probe it is only a prediction: the embedder snapshots a guard
/// fingerprint per site and its access helpers re-validate per access.
pub fn analyze_with_probes(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    probe_list: &mut dyn FnMut(u32) -> Option<JitType>,
    probe_attr: &mut dyn FnMut(u32, &str, bool) -> Option<JitType>,
) -> Result<TFunc, JitVerdict> {
    // Adapt the path-less probe shape: only direct local receivers
    // resolve (RFC 0071 WS3 chains need the full-bundle entry).
    let mut attr = |slot: u32, path: &[String], name: &str, store: bool| {
        if path.is_empty() {
            probe_attr(slot, name, store)
        } else {
            None
        }
    };
    let mut arena = PathArena::default();
    let mut probes = Probes {
        list: probe_list,
        dict: &mut |_| None,
        attr: &mut attr,
        method: &mut |_, _, _| None,
        math: &mut |_, _| false,
        ctor_field: &mut |_, _| None,
        param: &mut |_| None,
        kw_slot: &mut |_, _| None,
        obj_global: &mut |_| None,
        cell: &mut |_| None,
        obj: &mut |_| false,
        py_callee: &mut |_| false,
        py_operator: &mut |_| false,
        call_ret: &mut |_, _, _| None,
        local: &mut |_| None,
        stack_iter: &mut |_, _| None,
        pairs: &mut |_| None,
        buf: &mut |_, _| None,
        entry_pc: None,
        carve_env: false,
        carved: None,
        paths: &mut arena,
    };
    analyze_impl(code, resolve, &mut probes)
}

/// A callee's return-lane analysis: [`analyze`] plus an object-global
/// probe (`name` → its graded lane when it resolves), so bodies whose
/// globals are used as plain values or opaque callees still type their
/// returns. Tokens are irrelevant here (the result is never compiled).
pub fn analyze_for_ret(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    obj_global: &mut dyn FnMut(&str) -> Option<JitType>,
) -> Result<TFunc, JitVerdict> {
    let mut arena = PathArena::default();
    let mut obj = |name: &str| obj_global(name).map(|lane| (0u32, lane));
    let mut probes = Probes {
        list: &mut |_| None,
        dict: &mut |_| None,
        attr: &mut |_, _, _, _| None,
        method: &mut |_, _, _| None,
        math: &mut |_, _| false,
        ctor_field: &mut |_, _| None,
        param: &mut |_| None,
        kw_slot: &mut |_, _| None,
        obj_global: &mut obj,
        cell: &mut |_| None,
        obj: &mut |_| false,
        py_callee: &mut |_| false,
        py_operator: &mut |_| false,
        call_ret: &mut |_, _, _| None,
        local: &mut |_| None,
        stack_iter: &mut |_, _| None,
        pairs: &mut |_| None,
        buf: &mut |_, _| None,
        entry_pc: None,
        carve_env: false,
        carved: None,
        paths: &mut arena,
    };
    analyze_impl(code, resolve, &mut probes)
}

/// [`analyze_with_probes`] with the full probe bundle (RFC 0069 WS1/
/// WS2 adds the method-resolution and math-module probes).
pub fn analyze_frame(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    probes: &mut Probes<'_>,
) -> Result<TFunc, JitVerdict> {
    analyze_impl(code, resolve, probes)
}

thread_local! {
    /// The instruction the last failed inference/emission step stopped
    /// at (see `carve_step`).
    static FAIL_PC: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    /// The analysis work this thread may still do (see [`with_work_budget`]).
    static WORK_LEFT: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    /// Whether an analysis stopped for want of work budget since the
    /// budget was set (see [`with_work_budget`]).
    static WORK_SHORT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The [`JitVerdict::ProbeMiss`] reason of an analysis that ran out of
/// its work budget (see [`with_work_budget`]).
pub const OVER_BUDGET: &str = "analysis budget";

/// Run `f` with at most `budget` units of analysis work: one unit is one
/// instruction of a code object passed over once, and an analysis passes
/// over its code once for each attempt (each carving step, each retry
/// with other assumptions) and over each callee it types the same way.
/// An analysis that would exceed the budget fails as a
/// [`JitVerdict::ProbeMiss`] of [`OVER_BUDGET`], as does every analysis
/// after it. Returns `f`'s result, the work done, and whether any
/// analysis stopped short: a result reached after one did (a callee left
/// untyped, say) reflects the budget, not the code, so the embedder
/// treats the whole attempt as out of budget.
pub fn with_work_budget<R>(budget: u64, f: impl FnOnce() -> R) -> (R, u64, bool) {
    let prev = (WORK_LEFT.replace(budget), WORK_SHORT.replace(false));
    let r = f();
    let left = WORK_LEFT.replace(prev.0);
    let short = WORK_SHORT.replace(prev.1);
    (r, budget - left, short)
}

/// Whether an analysis has stopped for want of work budget since the
/// budget was set (see [`with_work_budget`]).
pub fn work_short() -> bool {
    WORK_SHORT.get()
}

/// Charge one pass over `code` to the work budget; `false` when the
/// budget doesn't cover it (see [`with_work_budget`]).
fn charge_pass(code: &CodeObject) -> bool {
    let cost = code.instructions.len() as u64;
    let left = WORK_LEFT.get();
    if left < cost {
        WORK_LEFT.set(0);
        WORK_SHORT.set(true);
        return false;
    }
    WORK_LEFT.set(left - cost);
    true
}

/// One loop of a code object's (structured) loop nest.
#[derive(Debug, Clone, Copy)]
struct LoopInfo {
    /// The header pc, the target of every back edge of the loop.
    head: usize,
    /// The last pc of the loop's extent, inclusive: its last back edge,
    /// or for a `for` loop the `END_FOR`/`POP_ITER` epilogue after it.
    end: usize,
    /// The innermost enclosing loop (an index into the forest).
    parent: Option<usize>,
    /// A `while` loop, or a `for` loop whose iterator is all it keeps on
    /// the interpreter stack (a statement, not a comprehension): native
    /// code can enter it mid-frame with an empty operand stack.
    plain: bool,
}

/// The loops of `code`, outermost first (ascending header pc). Only back
/// edges normal control flow reaches count: an exception handler's jump
/// back to a loop header (a `with` block's exit path) is not part of the
/// loop's code. Empty when the loops don't nest (nothing is carved then).
fn loop_forest(code: &CodeObject) -> Vec<LoopInfo> {
    let ins = &code.instructions;
    let n = ins.len();
    let mut reached = vec![false; n];
    let mut work = vec![0usize];
    while let Some(pc) = work.pop() {
        if pc >= n || reached[pc] {
            continue;
        }
        reached[pc] = true;
        work.extend(control_succs(code, pc));
    }
    let mut last_edge: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for (j, x) in ins.iter().enumerate() {
        if x.op == OpCode::JumpBackward && reached[j] {
            if let Some(t) = backward_target(j, x.arg) {
                let e = last_edge.entry(t).or_insert(j);
                *e = (*e).max(j);
            }
        }
    }
    let mut loops: Vec<LoopInfo> = Vec::with_capacity(last_edge.len());
    for (&head, &edge) in &last_edge {
        let is_for = ins[head].op == OpCode::ForIter;
        let mut end = edge;
        if is_for {
            let exit = forward_target(head, ins[head].arg);
            if exit < n {
                end = end.max(exit);
                if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                    end = end.max(exit + 1);
                }
            }
        }
        let plain = !is_for || (head >= 1 && ins[head - 1].op == OpCode::GetIter);
        loops.push(LoopInfo {
            head,
            end,
            parent: None,
            plain,
        });
    }
    for k in 0..loops.len() {
        let (h, e) = (loops[k].head, loops[k].end);
        // Extents either nest or are disjoint.
        if loops.iter().any(|o| o.head < h && h <= o.end && o.end < e) {
            return Vec::new();
        }
        loops[k].parent = (0..loops.len())
            .filter(|&o| o != k && loops[o].head < h && e <= loops[o].end)
            .max_by_key(|&o| loops[o].head);
    }
    loops
}

/// The innermost loop of `loops` whose extent contains `pc`.
fn innermost_loop(loops: &[LoopInfo], pc: usize) -> Option<usize> {
    (0..loops.len())
        .filter(|&k| loops[k].head <= pc && pc <= loops[k].end)
        .max_by_key(|&k| loops[k].head)
}

/// [`innermost_loop`] of every pc below `n`, filled loop by loop over
/// each extent instead of searching the forest per pc.
fn innermost_loops(loops: &[LoopInfo], n: usize) -> Vec<Option<usize>> {
    let mut out: Vec<Option<usize>> = vec![None; n];
    for (k, lp) in loops.iter().enumerate() {
        if lp.head >= n {
            continue;
        }
        for slot in &mut out[lp.head..=lp.end.min(n - 1)] {
            // The innermost is the containing loop with the latest head
            // (the later one on a tie, as `max_by_key` picks).
            if slot.is_none_or(|j| loops[j].head <= lp.head) {
                *slot = Some(k);
            }
        }
    }
    debug_assert!((0..n).all(|pc| out[pc] == innermost_loop(loops, pc)));
    out
}

/// The start of the statement holding the top-level (loop-free) `p`:
/// the first instruction of its source line (a statement's internal
/// jumps, a comprehension's loop say, stay inside the cut). For a loop
/// header, the start of the `for` statement's iterable setup.
fn stmt_start(code: &CodeObject, p: usize, for_setup: bool) -> Option<usize> {
    let ins = &code.instructions;
    let p = if for_setup { p.checked_sub(1)? } else { p };
    let line = code.linetable.get(p).copied()?;
    let mut q = p;
    while q > 0 && code.linetable.get(q - 1) == Some(&line) && ins[q - 1].op != OpCode::Resume {
        q -= 1;
    }
    (q > 0).then_some(q)
}

/// Where the `raise` statement ending at `pc` starts, when it computes its
/// exception in a straight line (`raise ValueError(f"bad {x}")`).
fn raise_start(code: &CodeObject, pc: usize) -> Option<usize> {
    let ins = &code.instructions;
    if ins[pc].op != OpCode::RaiseVarargs || ins[pc].arg == 0 {
        return None;
    }
    // Backward until what the statement consumes has been pushed.
    let mut want = ins[pc].arg as i32;
    for q in (0..pc).rev() {
        let arg = ins[q].arg as i32;
        want -= match ins[q].op {
            OpCode::Nop => 0,
            OpCode::LoadConst => 1,
            OpCode::LoadMethodAttr => 1,
            OpCode::BinarySubscr | OpCode::CompareOp => -1,
            OpCode::ConvertValue => 0,
            OpCode::FormatValue => -i32::from(arg & 4 != 0),
            OpCode::BuildString | OpCode::BuildTuple => 1 - arg,
            _ => bound_expr_effect(code, ins[q])?,
        };
        if want == 0 {
            return (q > 0).then_some(q);
        }
    }
    None
}

/// The region carving state (see [`analyze_impl`]): loops whose code
/// stays with the interpreter, and why.
#[derive(Debug, Default, Clone)]
struct Carve {
    /// Header pcs of the excluded loops. An excluded loop's own code
    /// runs interpreted; each loop nested in it that is not excluded
    /// itself compiles as an OSR-only region (see `region_roots`).
    excluded: HashSet<usize>,
    /// The excluded headers whose exclusion is *environmental*: their
    /// code failed only for want of live values (an unbound local or
    /// receiver, an unseeded iterator), so a later request from inside
    /// the loop may compile it.
    env: HashSet<usize>,
}

/// The carving a code object needs before its plan can be made at all: the
/// loops whose shape tier 2 doesn't compile (see `plan_rewrite`). Carving
/// finds them one re-analysis at a time, and a code object is analyzed
/// again for each kind of attempt (unseeded, then seeded, each with and
/// without typed `[]` accumulators) and for each loop that asks to enter
/// it. The plan reads the code and its globals, not the requesting
/// activation, so every one of those analyses would carve the same loops
/// first: the embedder keeps this with the code object and each starts
/// from it (see [`Probes::carved`]). Steps taken for what inference found
/// aren't kept, nor any step after one. Apart from that, it keeps the
/// headers of the loops carved out for an opcode tier 2 never compiles,
/// whatever the steps around them.
#[derive(Debug, Default)]
pub struct Carved(Option<Box<CarveState>>, Vec<usize>);

impl Carved {
    /// How many carving steps are kept.
    pub fn steps(&self) -> usize {
        self.0.as_ref().map_or(0, |state| state.steps)
    }

    /// Whether the loop headed at `head` was carved out for an opcode tier
    /// 2 never compiles: no later analysis compiles it.
    pub fn excludes_for_code(&self, head: usize) -> bool {
        self.1.contains(&head)
    }

    /// The headers [`Self::excludes_for_code`] answers for.
    pub fn code_heads(&self) -> &[usize] {
        &self.1
    }
}

/// Where a carving stands (see [`analyze_impl`]): the cold exits, the
/// loops left to the interpreter, the steps taken, and the verdict that
/// started it.
#[derive(Debug, Default, Clone)]
struct CarveState {
    cold: HashSet<usize>,
    carve: Carve,
    steps: usize,
    first_err: Option<JitVerdict>,
}

/// Where an analysis's carving starts.
fn carve_start(probes: &Probes<'_>) -> CarveState {
    probes
        .carved
        .as_deref()
        .and_then(|carved| carved.0.as_deref().cloned())
        .unwrap_or_default()
}

/// The native region one analysis attempt compiles, derived from the
/// carving state: which loops run natively, and which of those are
/// *roots* entered only through OSR because the code around them stays
/// interpreted.
struct Region {
    /// Per loop of the forest: its code stays with the interpreter. A
    /// carved loop, or one nested in a stayed loop that can't be entered
    /// on its own (a comprehension, or under a comprehension).
    stays: Vec<bool>,
    /// Per pc: the innermost loop whose extent contains it.
    innermost: Vec<Option<usize>>,
    /// Native loops whose parent stays: entered only at their headers.
    roots: Vec<usize>,
}

impl Region {
    fn new(code: &CodeObject, loops: &[LoopInfo], carve: &Carve) -> Region {
        // Parents precede children (ascending headers, nested extents).
        let mut stays = vec![false; loops.len()];
        let mut plain_chain = vec![false; loops.len()];
        for k in 0..loops.len() {
            let lp = loops[k];
            plain_chain[k] = lp.plain && lp.parent.is_none_or(|p| plain_chain[p]);
            // A loop over a short constant tuple would enter and leave
            // native code every few iterations: not worth a region.
            stays[k] = carve.excluded.contains(&lp.head)
                || lp.parent.is_some_and(|p| {
                    stays[p] && (!plain_chain[k] || short_const_loop(code, lp.head))
                });
        }
        let roots = (0..loops.len())
            .filter(|&k| !stays[k] && loops[k].parent.is_some_and(|p| stays[p]))
            .collect();
        let innermost = innermost_loops(loops, code.instructions.len());
        Region {
            stays,
            innermost,
            roots,
        }
    }

    /// Whether the code at `pc` can run natively (top-level cuts are
    /// separate: the cold points).
    fn native(&self, pc: usize) -> bool {
        self.innermost
            .get(pc)
            .copied()
            .flatten()
            .is_none_or(|k| !self.stays[k])
    }

    /// The forest index of the loop headed at `head`.
    fn loop_at(loops: &[LoopInfo], head: usize) -> Option<usize> {
        loops.iter().position(|l| l.head == head)
    }

    /// Interpreter-stack depth of a staying `for` loop's iterator: its
    /// enclosing loops each hold one below it (they're all plain when a
    /// native root sits inside, the only case the depth matters).
    fn depth(loops: &[LoopInfo], k: usize) -> u32 {
        let mut d = 0;
        let mut cur = loops[k].parent;
        while let Some(p) = cur {
            d += 1;
            cur = loops[p].parent;
        }
        d
    }
}

/// The flag that marks a [`Probes::py_callee`] argument as a global's name
/// index rather than a local slot.
pub const PY_CALLEE_GLOBAL: u32 = 1 << 31;

/// With [`PY_CALLEE_GLOBAL`], asks instead whether a guarded call of the
/// global (a `CallPy`) runs its callee through the embedder's frameless
/// evaluator: a short function that tier 2 hasn't compiled. Such a call
/// costs several hundred instructions, as a dynamic one does (see
/// [`crate::engine`]'s `call_bound`).
pub const PY_CALLEE_FRAMELESS: u32 = 1 << 30;

/// Whether the callee of a dynamic call is a Python function: a local's
/// value the probe answers for, or (`f` from a `LOAD_GLOBAL` whose
/// self-or-null slot follows it) the global's.
fn dyn_callee_is_py(
    ins: &[weavepy_compiler::Instruction],
    src: Option<u32>,
    null_pc: u32,
    probes: &mut Probes<'_>,
) -> bool {
    if let Some(slot) = src {
        return (probes.py_callee)(slot);
    }
    let Some(load) = (null_pc as usize).checked_sub(1).and_then(|i| ins.get(i)) else {
        return false;
    };
    matches!(load.op, OpCode::LoadGlobal) && (probes.py_callee)(PY_CALLEE_GLOBAL | load.arg)
}

/// Whether tier 2 compiles code of this kind and signature at all. Sync
/// generator bodies are admitted (RFC 0070 WS2: yields become `Yielded`
/// side exits; entry is OSR-only); coroutines and async generators aren't.
fn signature_admitted(code: &CodeObject) -> bool {
    !(code.is_coroutine
        || code.is_async_generator
        || code.is_class_body
        || code.has_varargs
        || code.has_varkeywords)
}

/// How many local slots the call binds before the body runs: the
/// positional parameters, then the keyword-only ones (`*args` and
/// `**kwargs` frames aren't admitted). Keyword-only parameters are plain
/// locals the caller's binding fills, so a frame entered with them bound
/// compiles like any other; a direct native call never takes them (see
/// the embedder's `py_callee_ok`).
fn param_slots(code: &CodeObject) -> u32 {
    code.arg_count + code.kwonly_count
}

/// Whether a failure verdict depends on the activation the compile ran
/// for rather than on the code alone.
fn environmental(v: &JitVerdict) -> bool {
    matches!(v, JitVerdict::TypeUnknown | JitVerdict::ProbeMiss(_))
}

fn analyze_impl(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    probes: &mut Probes<'_>,
) -> Result<TFunc, JitVerdict> {
    if !signature_admitted(code) {
        return Err(JitVerdict::UnsupportedSignature);
    }
    // RFC 0076 WS7 — the demotion retry: a burned global-callee
    // marker that escapes into data flow (stored, passed as an
    // argument, tested, returned) re-plans with that name's loads
    // riding identity-guarded object pins, so the value is plain and
    // its uses — including a `CALL` through the opaque-call lane —
    // admit. Each retry demotes one more name; the budget bounds
    // pathological frames (every retry is a full re-analysis).
    let mut demote: HashSet<u32> = HashSet::default();
    // Typed `[]` accumulators are a prediction: any failure under them
    // re-analyzes with the literal on the object lane, as before.
    let mut lane_lists = has_empty_list_store(code);
    // Region carving: an unsupported construct no longer rejects the
    // whole frame. A failure at top level (outside every loop) becomes
    // a cold exit at the start of its statement; a failure inside a loop
    // excludes that loop and every loop around it, and the loops nested
    // in an excluded loop compile on their own as OSR-only regions (see
    // `Carve`). Each step re-analyzes, so the steps are budgeted.
    // (`first_err` is the verdict that started the carving, reported when
    // carving leaves nothing native.)
    let CarveState {
        mut cold,
        mut carve,
        mut steps,
        mut first_err,
    } = carve_start(probes);
    // Whether every step so far was for a failure to plan (see [`Carved`]).
    let mut planning = true;
    let forest = loop_forest(code);
    // Numeric speculation (see `Plan::num_slots`), backed off one local at
    // a time when another store gives the local a different lane.
    let mut num_slots = numeric_slots(code);
    let mut backoffs = 0usize;
    let mut no_chars: HashSet<u32> = HashSet::default();
    loop {
        if !charge_pass(code) {
            return Err(JitVerdict::ProbeMiss(OVER_BUDGET));
        }
        FAIL_PC.with(|c| c.set(None));
        let mut in_plan = false;
        match analyze_once(
            code,
            resolve,
            probes,
            &demote,
            lane_lists,
            &cold,
            &carve,
            &forest,
            &num_slots,
            &no_chars,
            &mut in_plan,
        ) {
            // A region that only lacked live values, compiled for a request
            // it can't even enter (a comprehension's header, say): wait for
            // a request from inside the loop that lacked them.
            Ok(tf)
                if !carve.env.is_empty()
                    && probes.entry_pc.is_some_and(|pc| {
                        pc != 0 && !tf.osr_entries.iter().any(|e| e.pc == pc)
                    }) =>
            {
                return Err(JitVerdict::ProbeMiss("region (entry)"));
            }
            Err(JitVerdict::NonUniformLocal(slot)) if backoffs < 8 && num_slots.remove(&slot) => {
                if std::env::var_os("WEAVEPY_JIT_TRACE").is_some() {
                    eprintln!("jit numeric backoff {:?} local {}", code.name, slot);
                }
                backoffs += 1;
            }
            Err(JitVerdict::CharLocal(slot)) if no_chars.insert(slot) => {
                if std::env::var_os("WEAVEPY_JIT_TRACE").is_some() {
                    eprintln!("jit char backoff {:?} local {}", code.name, slot);
                }
            }
            Err(JitVerdict::CalleeEscapes(name_idx)) => {
                if std::env::var_os("WEAVEPY_JIT_TRACE").is_some() {
                    eprintln!(
                        "jit demote {:?} name {:?} (set {:?})",
                        code.name,
                        code.names.get(name_idx as usize),
                        demote
                    );
                }
                if demote.len() >= 8 || !demote.insert(name_idx) {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
                }
                // (A demoted name plans differently.)
                planning = false;
            }
            Err(e)
                if steps < MAX_CARVE_STEPS
                    && carve_step(code, &forest, &mut carve, &mut cold, &e, probes.carve_env) =>
            {
                if let (JitVerdict::UnsupportedOpcode(_), Some(carved), Some(p)) = (
                    &e,
                    probes.carved.as_deref_mut(),
                    FAIL_PC.with(std::cell::Cell::get),
                ) {
                    if let Some(k) = innermost_loop(&forest, p) {
                        let head = forest[k].head;
                        if !carve.env.contains(&head) && !carved.1.contains(&head) {
                            carved.1.push(head);
                        }
                    }
                }
                steps += 1;
                planning &= in_plan;
                first_err.get_or_insert(e);
                if planning {
                    if let Some(carved) = probes.carved.as_deref_mut() {
                        carved.0 = Some(Box::new(CarveState {
                            cold: cold.clone(),
                            carve: carve.clone(),
                            steps,
                            first_err: first_err.clone(),
                        }));
                    }
                }
            }
            // Carving left no native loop: report the verdict that started
            // it, or, when live values were missing, a retriable miss (a
            // request from inside a loop may find them).
            Err(JitVerdict::Trivial) if first_err.is_some() => {
                if !carve.env.is_empty() {
                    return Err(JitVerdict::ProbeMiss("region (live values)"));
                }
                return Err(first_err.expect("checked by the guard"));
            }
            Err(e) if !carve.env.is_empty() && !matches!(e, JitVerdict::CalleeEscapes(_)) => {
                if std::env::var_os("WEAVEPY_JIT_TRACE").is_some() {
                    eprintln!("jit region miss {:?}: {:?}", code.name, e);
                }
                return Err(JitVerdict::ProbeMiss("region (live values)"));
            }
            Err(e) if lane_lists => {
                if std::env::var_os("WEAVEPY_JIT_TRACE").is_some() {
                    eprintln!("jit lane-list retry {:?}: {:?}", code.name, e);
                }
                lane_lists = false;
                CarveState {
                    cold,
                    carve,
                    steps,
                    first_err,
                } = carve_start(probes);
                planning = true;
            }
            other => {
                if let Err(e) = &other {
                    if std::env::var_os("WEAVEPY_JIT_TRACE").is_some() {
                        if let Some(p) = FAIL_PC.with(std::cell::Cell::get) {
                            eprintln!(
                                "jit fail {:?} pc {} ({:?}, line {:?}): {:?}",
                                code.name,
                                p,
                                code.instructions.get(p).map(|i| i.op),
                                code.linetable.get(p),
                                e
                            );
                        }
                    }
                }
                return other;
            }
        }
    }
}

/// The most carving steps one analysis takes (each is a re-analysis).
const MAX_CARVE_STEPS: usize = 10;

/// One carving step for the failure `e` at the recorded failing pc:
/// exclude the innermost loop around it (and every loop around that),
/// or cut the top-level statement holding it. Returns whether anything
/// changed (otherwise the failure stands). `env_ok` admits carving on
/// an environmental verdict (the embedder's seeded, final attempt).
fn carve_step(
    code: &CodeObject,
    forest: &[LoopInfo],
    carve: &mut Carve,
    cold: &mut HashSet<usize>,
    e: &JitVerdict,
    env_ok: bool,
) -> bool {
    let env = environmental(e);
    let carvable = env
        || matches!(
            e,
            JitVerdict::UnsupportedOpcode(_)
                | JitVerdict::UnsupportedConst
                | JitVerdict::MixedArithTypes
                | JitVerdict::NonUniformLocal(_)
        );
    // A loop-free body has no region worth carving out.
    if !carvable || (env && !env_ok) || forest.is_empty() {
        return false;
    }
    let Some(p) = FAIL_PC.with(std::cell::Cell::get) else {
        return false;
    };
    let trace = std::env::var_os("WEAVEPY_JIT_TRACE").is_some();
    match innermost_loop(forest, p) {
        Some(k) if !carve.excluded.contains(&forest[k].head) => {
            let mut top = k;
            let mut cur = Some(k);
            while let Some(c) = cur {
                carve.excluded.insert(forest[c].head);
                if env {
                    carve.env.insert(forest[c].head);
                }
                top = c;
                cur = forest[c].parent;
            }
            // The pc-0 flow stops before an excluded top-level loop sets
            // up its iterator.
            let lp = forest[top];
            let cut = if code.instructions[lp.head].op == OpCode::ForIter {
                stmt_start(code, lp.head, true)
            } else {
                Some(lp.head)
            };
            if let Some(q) = cut {
                cold.insert(q);
            }
            if trace {
                eprintln!(
                    "jit carve {:?} loop at pc {} (fail pc {}): {:?}",
                    code.name, forest[k].head, p, e
                );
            }
            true
        }
        Some(_) => false,
        None => match stmt_start(code, p, false) {
            Some(q) if !cold.contains(&q) && innermost_loop(forest, q).is_none() => {
                if trace {
                    eprintln!("jit cold exit {:?} pc {}: {:?}", code.name, q, e);
                }
                cold.insert(q);
                true
            }
            _ => false,
        },
    }
}

/// The speculated scalar lane of a `STORE_FAST slot` of a `ty` value
/// (see [`Plan::num_slots`]): an opaque value stored into a numeric local
/// that holds a `float` or `int` in the requesting activation, when no
/// store has given the local another lane.
fn num_spec_lane(
    code: &CodeObject,
    plan: &Plan,
    slot: u32,
    ty: JitType,
    local_types: &[Option<JitType>],
    probes: &mut Probes<'_>,
) -> Option<JitType> {
    if ty != JitType::Obj || slot >= code.varnames.len() as u32 || !plan.num_slots.contains(&slot) {
        return None;
    }
    let lane = (probes.local)(slot).filter(|t| matches!(t, JitType::Float | JitType::Int))?;
    local_types
        .get(slot as usize)
        .copied()
        .flatten()
        .is_none_or(|cur| cur == lane)
        .then_some(lane)
}

/// The locals [`Plan::num_slots`] admits, before backing off: read
/// straight into a `BINARY_OP` or `COMPARE_OP` (as either operand), and
/// never tested against `None` (a local that can hold `None` would miss
/// a scalar guard).
fn numeric_slots(code: &CodeObject) -> HashSet<u32> {
    let ins = &code.instructions;
    let simple = |k: usize| {
        matches!(
            ins[k].op,
            OpCode::LoadFast | OpCode::LoadConst | OpCode::LoadSmallInt
        )
    };
    let mut num: HashSet<u32> = HashSet::default();
    let mut none_tested: HashSet<u32> = HashSet::default();
    for i in 0..ins.len() {
        match ins[i].op {
            OpCode::BinaryOp | OpCode::CompareOp => {
                for k in [i.checked_sub(1), i.checked_sub(2)].into_iter().flatten() {
                    if ins[k].op == OpCode::LoadFast {
                        num.insert(ins[k].arg);
                    }
                    if !simple(k) {
                        break;
                    }
                }
            }
            OpCode::PopJumpIfNone | OpCode::PopJumpIfNotNone | OpCode::IsOp => {
                for k in [i.checked_sub(1), i.checked_sub(2)].into_iter().flatten() {
                    if ins[k].op == OpCode::LoadFast {
                        none_tested.insert(ins[k].arg);
                    }
                    if !simple(k) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    num.retain(|s| !none_tested.contains(s));
    num
}

/// Whether `code` stores an empty-list literal straight into a local
/// (a candidate typed accumulator, see `Plan::lane_lists`).
fn has_empty_list_store(code: &CodeObject) -> bool {
    code.instructions.windows(2).any(|w| {
        matches!(w[0].op, OpCode::BuildList)
            && w[0].arg == 0
            && matches!(w[1].op, OpCode::StoreFast)
    })
}

fn analyze_once(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    probes: &mut Probes<'_>,
    demote: &HashSet<u32>,
    lane_lists: bool,
    cold: &HashSet<usize>,
    carve: &Carve,
    loops: &[LoopInfo],
    num_slots: &HashSet<u32>,
    no_chars: &HashSet<u32>,
    in_plan: &mut bool,
) -> Result<TFunc, JitVerdict> {
    let n = code.instructions.len();
    if n < 2 {
        return Err(JitVerdict::Trivial);
    }

    let region = Region::new(code, loops, carve);
    let mut plan = plan_rewrite(
        code,
        resolve,
        probes.obj_global,
        demote,
        lane_lists,
        loops,
        &region,
    )
    .inspect_err(|_| *in_plan = true)?;
    plan.num_slots = num_slots.clone();
    plan.no_chars = no_chars.clone();
    plan.params = code.arg_count
        + code.kwonly_count
        + u32::from(code.has_varargs)
        + u32::from(code.has_varkeywords);
    // Region exits: where native code would step into code that stays
    // interpreted, it hands the activation over instead (a cold exit at
    // that pc). Blocks split wherever nativeness changes.
    let mut leaders: BTreeSet<usize> = BTreeSet::new();
    let mut exits: BTreeSet<usize> = BTreeSet::new();
    for pc in 0..n {
        if pc > 0 && region.native(pc) != region.native(pc - 1) {
            leaders.insert(pc);
        }
        if region.native(pc) {
            for q in control_succs(code, pc) {
                if q < n && !region.native(q) {
                    exits.insert(q);
                }
            }
        }
    }
    plan.cold = cold.clone();
    let region_exits: Vec<u32> = exits
        .iter()
        .filter(|q| !cold.contains(q))
        .map(|&q| q as u32)
        .collect();
    plan.cold.extend(exits.iter().copied());
    // A `raise` statement ends native code before it builds its exception.
    // (Not a cold exit to the embedder: one taken often is a deopt.)
    let raises: Vec<usize> = (0..n)
        .filter_map(|pc| raise_start(code, pc))
        .filter(|q| !plan.cold.contains(q))
        .collect();
    plan.cold.extend(raises.iter().copied());

    let raw = build_blocks(code, &plan.cold, &leaders)?;
    let block0 = block_index_at(&raw, 0);
    let reach0 = reachable_blocks(&raw, &[block0]);
    // OSR-only roots: native loops whose surroundings stay interpreted,
    // and top-level loops a cut leaves unreachable from the entry.
    let reach0_set: HashSet<usize> = reach0.iter().copied().collect();
    let osr_roots: Vec<usize> = (0..loops.len())
        .filter(|&k| {
            !region.stays[k]
                && (region.roots.contains(&k)
                    || (loops[k].parent.is_none()
                        && loops[k].plain
                        && !reach0_set.contains(&block_index_at(&raw, loops[k].head))))
        })
        .collect();
    let mut roots: Vec<usize> = vec![block0];
    roots.extend(
        osr_roots
            .iter()
            .map(|&k| block_index_at(&raw, loops[k].head)),
    );
    let reachable = reachable_blocks(&raw, &roots);
    if reachable.is_empty() {
        return Err(JitVerdict::Trivial);
    }
    // Carving that leaves no loop native leaves nothing worth compiling.
    if !carve.excluded.is_empty() {
        let reach: HashSet<usize> = reachable.iter().copied().collect();
        let native_loop = (0..loops.len())
            .any(|k| !region.stays[k] && reach.contains(&block_index_at(&raw, loops[k].head)));
        if !native_loop {
            return Err(JitVerdict::Trivial);
        }
    }
    // Whether a fresh activation gains anything natively: with roots,
    // only when its own flow reaches a loop before any cut.
    let pc0_entry = osr_roots.is_empty()
        || loops
            .iter()
            .any(|l| reach0_set.contains(&block_index_at(&raw, l.head)));

    let n_locals = code.varnames.len() as u32 + plan.n_synth;
    let livein = compute_livein(code, &raw, &reachable, code.varnames.len() as u32);

    // Type inference fixpoint. `ret` tracks the function's own return
    // typing, fed back into self-recursive `CallPy` results (RFC 0059
    // WS3) — fib-shaped recursion converges in two passes. RFC 0069
    // WS2 adds per-block *entry stacks*: a block seeded `None` has not
    // been reached yet and is skipped until a predecessor seeds it
    // (the entry block starts empty); boundary stacks merge
    // elementwise, refining `Unknown` lanes and requiring marker
    // identity.
    let mut local_types: Vec<Option<JitType>> = vec![None; n_locals as usize];
    // RFC 0069 WS3 — seed parameter lanes from the requesting
    // activation's live argument values (scalar lanes only; the probe
    // is a no-op unless the embedder opted into seeding, see
    // [`Probes::param`]). A seeded slot behaves exactly like one typed
    // by an assignment: conflicting evidence still rejects, and the
    // final `TFunc` entry-guards it.
    for slot in 0..param_slots(code) {
        if local_types[slot as usize].is_none() {
            if let Some(t) = (probes.param)(slot) {
                // RFC 0071 — `Str`/`Bytes` (WS6) and the nullable
                // object lane (WS1) join the seedable lanes: entry
                // packing pins exact-typed values (the guard rejects
                // subclasses), and an `Obj` seed admits parameters
                // whose only use is flowing into a call.
                if matches!(
                    t,
                    JitType::Int
                        | JitType::Float
                        | JitType::Bool
                        | JitType::Obj
                        | JitType::Str
                        | JitType::Bytes
                ) {
                    local_types[slot as usize] = Some(t);
                }
            }
        }
    }
    // A passed-through iterator rides the object lane (see
    // `Plan::passthrough`).
    for &seq in plan.passthrough.keys() {
        local_types[seq as usize] = Some(JitType::Obj);
    }
    // RFC 0073 WS1 — constructor provenance: populated by the fixpoint,
    // read (converged) by the emission pass.
    let mut ctor = CtorState::default();
    // An OSR-only root's iterator was set up by code that stays
    // interpreted: type its synthetic slots from the shape (a counted
    // range) or from the live iterator the requesting activation holds
    // for it. An unseeded list loop fails at its header (environmental),
    // and carving leaves it for a request from inside it.
    for &k in &osr_roots {
        let head = loops[k].head;
        if let Some(&(cur, stop, _)) = plan.headers.get(&head) {
            local_types[cur as usize] = Some(JitType::Int);
            local_types[stop as usize] = Some(JitType::Int);
            let slots = plan.loops.iter().find(|l| l.cur_slot == cur);
            if let Some(RangeStep::Slot(step)) = slots.map(|l| l.step) {
                local_types[step as usize] = Some(JitType::Int);
            }
        } else if let Some(&ad) = plan.adapters.get(&head) {
            let inside = probes
                .entry_pc
                .is_some_and(|pc| head <= pc as usize && pc as usize <= loops[k].end);
            if !inside {
                continue;
            }
            local_types[ad.seq_slot as usize + 1] = Some(JitType::Int);
            for j in 0..ad.kind.lists() {
                match (probes.stack_iter)(Region::depth(loops, k), j) {
                    Some(IterLane::Lane(lane)) if lane.is_list() => {
                        let slot = AdapterKind::list_slot(ad.seq_slot, j);
                        local_types[slot as usize] = Some(lane);
                    }
                    Some(IterLane::Buf(kind)) => {
                        let slot = AdapterKind::list_slot(ad.seq_slot, j);
                        ctor.buf_iter.insert(slot, kind);
                        local_types[slot as usize] = Some(JitType::Obj);
                    }
                    _ => return Err(JitVerdict::CalleeEscapes(ad.name)),
                }
            }
        } else if let Some(&(seq, idx, _)) = plan.iter_headers.get(&head) {
            if plan.pair_headers.contains_key(&head) {
                local_types[seq as usize] = Some(JitType::Obj);
                continue;
            }
            let inside = probes
                .entry_pc
                .is_some_and(|pc| head <= pc as usize && pc as usize <= loops[k].end);
            if !inside {
                continue;
            }
            match (probes.stack_iter)(Region::depth(loops, k), 0) {
                Some(IterLane::Lane(lane)) if lane.is_list() => {
                    local_types[seq as usize] = Some(lane);
                    local_types[idx as usize] = Some(JitType::Int);
                }
                Some(IterLane::Buf(kind)) => {
                    ctor.buf_iter.insert(seq, kind);
                    local_types[seq as usize] = Some(JitType::Obj);
                    local_types[idx as usize] = Some(JitType::Int);
                }
                Some(IterLane::Lane(JitType::Obj | JitType::Int)) => {
                    local_types[seq as usize] = Some(JitType::Obj);
                }
                _ => {}
            }
        }
    }
    // The locals an OSR-only root may read before writing them were
    // assigned by interpreted code: seed them from the live activation.
    if !osr_roots.is_empty() {
        let root_blocks: HashSet<usize> = roots[1..].iter().copied().collect();
        for slot in root_livein(code, &raw, &reachable, &root_blocks) {
            if local_types[slot as usize].is_some() {
                continue;
            }
            if let Some(t) = (probes.local)(slot) {
                if matches!(
                    t,
                    JitType::Int
                        | JitType::Float
                        | JitType::Bool
                        | JitType::Obj
                        | JitType::Str
                        | JitType::Bytes
                ) {
                    local_types[slot as usize] = Some(t);
                }
            }
        }
    }
    let mut ret = RetInfo::default();
    let mut entry_stacks: Vec<Option<Vec<SE>>> = vec![None; raw.len()];
    let entry_raw = block0;
    for &r in &roots {
        entry_stacks[r] = Some(Vec::new());
    }
    let mut iters = 0;
    loop {
        let mut changed = false;
        for &bi in &reachable {
            let Some(entry) = entry_stacks[bi].clone() else {
                continue;
            };
            let outs = infer_block(
                code,
                &raw[bi],
                &plan,
                entry,
                &mut local_types,
                &mut ret,
                &mut changed,
                probes,
                &mut ctor,
            )
            .inspect_err(|_| {
                // A failure in the block's terminator (a loop header's
                // variable lane, say) names the terminator.
                FAIL_PC.with(|c| {
                    if c.get().is_none() {
                        c.set(Some(raw[bi].end - 1));
                    }
                });
            })?;
            for (succ, stack) in outs {
                if succ == entry_raw && !stack.is_empty() {
                    return Err(JitVerdict::NonEmptyBoundaryStack);
                }
                merge_entry(&mut entry_stacks[succ], stack, &mut changed)?;
            }
        }
        if !changed {
            break;
        }
        iters += 1;
        if iters > MAX_INFER_ITERS {
            return Err(JitVerdict::NotConverged);
        }
    }
    // A reachable block never seeded means its only in-edges carry a
    // stack shape inference refused; treat as non-analyzable.
    if reachable.iter().any(|&bi| entry_stacks[bi].is_none()) {
        return Err(JitVerdict::NonEmptyBoundaryStack);
    }
    let ret_lane = ret.final_lane();
    let ret_none = ret.saw_none && !ret.saw_scalar;

    // Compact block ids over reachable blocks (entry first is convenient
    // but not required — we record the entry id explicitly).
    let mut compact: HashMap<usize, BlockId> = HashMap::default();
    for (idx, &bi) in reachable.iter().enumerate() {
        compact.insert(bi, idx);
    }
    let entry_block = *compact
        .get(&block_index_at(&raw, 0))
        .ok_or(JitVerdict::Trivial)?;

    // Emission pass. Entry ESlot stacks propagate forward along the
    // same edges inference walked: a block is emittable once any
    // predecessor has seeded its entry (all predecessors agree — the
    // fixpoint proved it), so a worklist over seeded blocks visits
    // every reachable block exactly once regardless of index order.
    let mut out = EmitOut {
        max_stack: 0,
        callee_spans: Vec::new(),
        len_spans: Vec::new(),
        method_spans: Vec::new(),
        attr_sites: Vec::new(),
        method_sites: Vec::new(),
        str_method_sites: Vec::new(),
        str_method_spans: Vec::new(),
        math_guards: Vec::new(),
        math_spans: Vec::new(),
        null_spans: Vec::new(),
        py_dyn_calls: Vec::new(),
        leaf_calls: Vec::new(),
        max_call_args: 0,
        loop_depths: HashMap::default(),
        comp_saved: HashMap::default(),
        range_depths: HashMap::default(),
    };
    let mut emit_entries: Vec<Option<Vec<ESlot>>> = vec![None; raw.len()];
    for &r in &roots {
        emit_entries[r] = Some(Vec::new());
    }
    let mut blocks_opt: Vec<Option<TBlock>> = vec![None; reachable.len()];
    let mut queue: VecDeque<usize> = reachable.iter().copied().collect();
    let mut stalled = 0usize;
    while let Some(bi) = queue.pop_front() {
        let Some(entry) = emit_entries[bi].clone() else {
            // Not seeded yet — requeue. A full lap without progress
            // means an unreachable-by-seeding block, which inference
            // would already have rejected (defensive).
            stalled += 1;
            if stalled > queue.len() {
                return Err(JitVerdict::NonEmptyBoundaryStack);
            }
            queue.push_back(bi);
            continue;
        };
        stalled = 0;
        let tb = emit_block(
            code,
            &raw[bi],
            &plan,
            &local_types,
            ret_lane,
            &compact,
            entry,
            &mut emit_entries,
            &mut out,
            probes,
            &ctor,
        )
        .inspect_err(|_| {
            // A failure in the block's terminator names the terminator.
            FAIL_PC.with(|c| {
                if c.get().is_none() {
                    c.set(Some(raw[bi].end - 1));
                }
            });
        })?;
        blocks_opt[compact[&bi]] = Some(tb);
    }
    let mut blocks: Vec<TBlock> = Vec::with_capacity(reachable.len());
    for tb in blocks_opt {
        blocks.push(tb.ok_or(JitVerdict::NonEmptyBoundaryStack)?);
    }
    // A token with no site was probed for code an earlier carving step
    // left to the interpreter: no statement names it, so a placeholder
    // keeps the table parallel to the embedder's.
    let method_sites: Vec<MethodSiteMeta> = out
        .method_sites
        .into_iter()
        .map(|s| {
            s.unwrap_or_else(|| MethodSiteMeta {
                slot: u32::MAX,
                name: String::new(),
                arg_count: 0,
                min_args: 0,
                ret: MethodRet::None,
            })
        })
        .collect();

    // OSR entry points (RFC 0059 WS3b): every backward-jump target
    // with an *empty* boundary stack is enterable mid-frame once the
    // VM packs the locals (and decomposes any live range iterators
    // into their synthetic slots). RFC 0069 WS2 — a target carrying
    // boundary values is simply not OSR-enterable.
    let mut osr_entries: Vec<OsrEntry> = Vec::new();
    let mut osr_seen: HashSet<usize> = HashSet::default();
    let mut unassigned: Option<UnassignedReads> = None;
    for (i, ins) in code.instructions.iter().enumerate() {
        if matches!(ins.op, OpCode::JumpBackward) {
            let t = backward_target(i, ins.arg).ok_or(JitVerdict::BadJumpTarget)?;
            if osr_seen.insert(t) {
                let raw_idx = block_index_at(&raw, t);
                let empty_entry = entry_stacks[raw_idx]
                    .as_ref()
                    .is_some_and(std::vec::Vec::is_empty);
                if !empty_entry {
                    continue;
                }
                if let Some(&bid) = compact.get(&raw_idx) {
                    osr_entries.push(OsrEntry {
                        pc: t as u32,
                        block: bid,
                        unassigned_reads: unassigned
                            .get_or_insert_with(|| UnassignedReads::new(&blocks, n_locals))
                            .of(bid),
                    });
                }
            }
        }
    }
    osr_entries.sort_unstable_by_key(|e| e.pc);

    // RFC 0071 WS5 — generator resume entries: for every yield whose
    // continuation block's boundary stack is exactly `[Obj]` (the sent
    // value and nothing beneath it), the embedder may enter natively
    // at the resume pc, passing the sent value through `ret_bits`.
    // A yield buried in a wider expression stack keeps the interpreted
    // resume (the dispatch preamble cannot materialize the deeper
    // spilled values).
    let mut resume_entries: Vec<OsrEntry> = Vec::new();
    if code.is_generator {
        for (i, ins) in code.instructions.iter().enumerate() {
            if !matches!(ins.op, OpCode::YieldValue) || i + 1 >= code.instructions.len() {
                continue;
            }
            let raw_idx = block_index_at(&raw, i + 1);
            if raw[raw_idx].start != i + 1 {
                continue;
            }
            if let Some(&bid) = compact.get(&raw_idx) {
                if blocks[bid].entry_stack == [JitType::Obj] {
                    resume_entries.push(OsrEntry {
                        pc: (i + 1) as u32,
                        block: bid,
                        unassigned_reads: unassigned
                            .get_or_insert_with(|| UnassignedReads::new(&blocks, n_locals))
                            .of(bid),
                    });
                }
            }
        }
    }
    resume_entries.sort_unstable_by_key(|e| e.pc);

    // RFC 0070 WS2 — generator profitability gate. A generator body
    // only ever enters natively at an OSR pc, and every yield pays the
    // full deopt-shaped round trip (entry guards + marshal in, spill +
    // interpreted suspension out). That round trip is only worth it
    // when real work runs natively *between* suspensions — i.e. when
    // the compiled CFG contains a cycle. Yield blocks have no
    // successors, so any cycle here is by construction yield-free: an
    // inner loop that runs to completion per resume. A body with no
    // native cycle (the classic trailing-yield loop — `while ...:
    // yield x; ...` — whose back edge is only reachable *through* the
    // interpreted resume) would execute a bounded straight-line
    // stretch per entry and lose to the interpreter, so it is ruled
    // not worth compiling. Same verdict when no OSR entry survived:
    // with fresh pc-0 entry gated off for generators, an entry-less
    // body could never run natively at all.
    // RFC 0071 WS5 ruled that resume entries do *not* relax the cycle
    // requirement: pre-parking, each resume of a trailing-yield loop
    // (`while ...: yield x`) executed a bounded straight-line stretch
    // and paid the full native entry + spill round trip per element —
    // a measured net loss against the interpreter's resume path.
    // RFC 0073 WS4 changed those economics: a parked native
    // activation resumes with its buffers intact (no marshal-in, no
    // spill-out, no repacking — only guard revalidation), so a
    // yield-dense body with a resume entry now amortizes across the
    // generator's lifetime. Admit when a resume entry exists; keep
    // the rejection for OSR-only bodies with no cycle (those still
    // execute one bounded stretch per entry with no park to reuse).
    if code.is_generator {
        if osr_entries.is_empty() && resume_entries.is_empty() {
            return Err(JitVerdict::Trivial);
        }
        if resume_entries.is_empty() && !has_native_cycle(&blocks) {
            return Err(JitVerdict::Trivial);
        }
    }
    // A fresh activation whose entry block is only a cold exit (the code
    // before the loops is cut) leaves native code at once, paying an entry
    // and a frame rebuild for nothing; with no loop or resume entry either,
    // nothing would run natively at all (`textwrap`'s `_split`, whose one
    // loop is a comprehension, entered on every call).
    let entry_cold = {
        let mut b = entry_block;
        for _ in 0..8 {
            match blocks[b].term {
                TTerm::Jump(t) if blocks[b].stmts.is_empty() => b = t,
                _ => break,
            }
        }
        blocks[b].stmts.is_empty()
            && matches!(blocks[b].term,
                TTerm::Deopt { pc } if plan.cold.contains(&(pc as usize)))
    };
    if entry_cold && osr_entries.is_empty() && resume_entries.is_empty() {
        return Err(JitVerdict::Trivial);
    }
    let pc0_entry = pc0_entry && !entry_cold;

    // Parameters flow in from the caller, so every *typed* parameter
    // slot must be entry-guarded even though the definite-assignment
    // analysis treats it as already assigned. (Without this, a hot
    // kernel first called with ints and later with a float would pack
    // the float as 0 and silently compute garbage.)
    let mut livein = livein;
    for slot in 0..param_slots(code) {
        if local_types.get(slot as usize).copied().flatten().is_some() {
            livein.insert(slot);
        }
    }
    let mut livein_vec: Vec<u32> = livein.into_iter().collect();
    livein_vec.sort_unstable();

    // RFC 0073 WS1 — stamp every loop span with the interpreter depth
    // its erased iterator occupies, recorded at the `FOR_ITER`
    // emission and keyed by the span's `live_from` (a comprehension's
    // pre-header stub span is keyed by its own start). A span whose
    // header was never emitted (dead code) keeps depth 0 — it can
    // never be live at a deopt pc.
    let depth_of = |live_from: u32| out.loop_depths.get(&live_from).copied().unwrap_or(0);
    let range_loops: Vec<RangeLoopMeta> = plan
        .loops
        .iter()
        .map(|l| RangeLoopMeta {
            interp_depth: depth_of(l.live_from),
            ..*l
        })
        .collect();

    // RFC 0071 WS4 — split the plan-time GET_ITER loops by the seq
    // slot's final lane: pinned-list loops keep the (list, index)
    // reconstruction; object-lane loops rebuild the pinned iterator
    // itself.
    let list_loops: Vec<ListLoopMeta> = plan
        .list_loops
        .iter()
        .filter(|l| {
            local_types
                .get(l.seq_slot as usize)
                .copied()
                .flatten()
                .is_some_and(JitType::is_list)
                || ctor.buf_iter.contains_key(&l.seq_slot)
        })
        .map(|l| ListLoopMeta {
            interp_depth: depth_of(l.live_from),
            ..*l
        })
        .collect();
    let iter_loops: Vec<IterLoopMeta> = plan
        .list_loops
        .iter()
        .filter(|l| {
            local_types.get(l.seq_slot as usize).copied().flatten() == Some(JitType::Obj)
                && !ctor.buf_iter.contains_key(&l.seq_slot)
        })
        .map(|l| {
            let pass = plan.passthrough.get(&l.seq_slot).copied();
            IterLoopMeta {
                iter_slot: l.seq_slot,
                live_from: l.live_from,
                live_to: l.live_to,
                interp_depth: pass.unwrap_or_else(|| depth_of(l.live_from)),
                passthrough: pass.is_some(),
            }
        })
        .collect();
    let mut comp_saved: Vec<CompSavedMeta> = out.comp_saved.values().copied().collect();
    comp_saved.sort_unstable_by_key(|s| (s.live_from, s.interp_depth));

    // An admitted explicit error exit has no pending call markers: emission
    // requires every operand to be a plain value (or materialized None).
    // Conditional expressions can duplicate a consuming CALL across arms,
    // leaving one arm's lexical span overlapping the other's raise. Exclude
    // these known marker-free exits without changing reconstruction at the
    // calls themselves or erasing enclosing loop iterators.
    for block in &blocks {
        if let TTerm::Deopt { pc } = block.term {
            // A cold exit rebuilds every open span like any deopt.
            if plan.cold.contains(&(pc as usize)) {
                continue;
            }
            for spans in [
                &mut out.callee_spans,
                &mut out.len_spans,
                &mut out.math_spans,
                &mut out.null_spans,
            ] {
                exclude_span_pc(spans, pc, |s| (&mut s.live_from, &mut s.live_to));
            }
            for spans in [&mut out.method_spans, &mut out.str_method_spans] {
                exclude_span_pc(spans, pc, |s| (&mut s.live_from, &mut s.live_to));
            }
        }
    }

    let n_params = code.arg_count
        + code.kwonly_count
        + u32::from(code.has_varargs)
        + u32::from(code.has_varkeywords);
    let unset_locals = (n_params..code.varnames.len() as u32)
        .filter(|&s| local_types[s as usize].is_some() && !livein_vec.contains(&s))
        .collect();
    Ok(TFunc {
        leaves_in_line: false,
        n_locals,
        local_types,
        livein_locals: livein_vec,
        unset_locals,
        max_stack: out.max_stack,
        blocks,
        entry_block,
        global_guards: plan.guards,
        range_loops,
        tables: plan.tables,
        list_loops,
        buf_slots: ctor
            .buf_iter
            .iter()
            .map(|(&slot, &kind)| (slot, kind))
            .collect(),
        iter_loops,
        comp_saved,
        cold_exits: {
            let cold = plan.cold.iter().filter(|q| !raises.contains(q));
            let mut v: Vec<u32> = cold.map(|&pc| pc as u32).collect();
            v.sort_unstable();
            v
        },
        region_exits,
        region_roots: osr_roots.iter().map(|&k| loops[k].head as u32).collect(),
        stayed_heads: (0..loops.len())
            .filter(|&k| region.stays[k])
            .map(|k| loops[k].head as u32)
            .collect(),
        env_heads: {
            let mut v: Vec<u32> = carve.env.iter().map(|&pc| pc as u32).collect();
            v.sort_unstable();
            v
        },
        pc0_entry,
        comp_target_slots: {
            let saved = plan.comp_headers.values().flat_map(|c| &c.saved);
            let mut v: Vec<u32> = saved.copied().collect();
            v.sort_unstable();
            v.dedup();
            v
        },
        callee_spans: out.callee_spans,
        len_spans: out.len_spans,
        method_spans: out.method_spans,
        attr_sites: out.attr_sites,
        method_sites,
        str_method_sites: out.str_method_sites,
        str_method_spans: out.str_method_spans,
        math_guards: out.math_guards,
        math_spans: out.math_spans,
        null_spans: out.null_spans,
        py_dyn_calls: {
            let mut v = out.py_dyn_calls;
            v.sort_unstable();
            v.dedup();
            v
        },
        leaf_calls: {
            let mut v = out.leaf_calls;
            v.sort_unstable();
            v.dedup();
            v
        },
        osr_entries,
        resume_entries,
        max_call_args: out.max_call_args,
        ret_lane: ret_lane.filter(|t| t.is_representable()),
        ret_none,
    })
}

/// Remove one proven inactive PC from open reconstruction intervals.
fn exclude_span_pc<T: Copy + PartialEq>(
    spans: &mut Vec<T>,
    pc: u32,
    bounds: fn(&mut T) -> (&mut u32, &mut u32),
) {
    for index in 0..spans.len() {
        let mut span = spans[index];
        let (from, to) = bounds(&mut span);
        if *from < pc && pc < *to {
            let original_end = *to;
            *to = pc;
            spans[index] = span;
            let (from, to) = bounds(&mut span);
            *from = pc;
            *to = original_end;
            spans.push(span);
        }
    }
    // Splitting two arms can produce identical intervals for their shared
    // argument prefix. The interpreter has only one marker at that depth.
    let mut index = 0;
    while index < spans.len() {
        let mut span = spans[index];
        let (from, to) = bounds(&mut span);
        if to.saturating_sub(*from) <= 1 || spans[..index].contains(&span) {
            spans.remove(index);
        } else {
            index += 1;
        }
    }
}

/// RFC 0069 WS1 — the function's return typing accumulated across
/// return sites: the scalar lane fixpoint (RFC 0059 WS3), plus
/// whether any site returned the `None` constant or a value.
#[derive(Default)]
struct RetInfo {
    lane: Option<JitType>,
    saw_none: bool,
    saw_scalar: bool,
}

impl RetInfo {
    /// The function-wide scalar return lane: only meaningful when no
    /// return site was the `None` constant (mixed None/scalar returns
    /// cannot be typed for callers) — except the *object* lane (RFC
    /// 0071 WS1), which is nullable: a `return None` site joins
    /// object-returning sites, crossing the call as the lane's `-1`.
    fn final_lane(&self) -> Option<JitType> {
        if self.saw_none && self.lane != Some(JitType::Obj) {
            None
        } else {
            self.lane
        }
    }
}

/// Merge one block's computed boundary stack into a successor's entry
/// (RFC 0069 WS2). A `None` destination is seeded outright; otherwise
/// the stacks must agree elementwise — identical markers, joinable
/// lanes (`Unknown` refines to a concrete lane; two distinct concrete
/// lanes disqualify), and provenance kept only when both sides agree.
fn merge_entry(
    dst: &mut Option<Vec<SE>>,
    new: Vec<SE>,
    changed: &mut bool,
) -> Result<(), JitVerdict> {
    let Some(cur) = dst else {
        *changed = true;
        *dst = Some(new);
        return Ok(());
    };
    if cur.len() != new.len() {
        return Err(JitVerdict::NonEmptyBoundaryStack);
    }
    for (c, n) in cur.iter_mut().zip(new) {
        if c.callee != n.callee
            || c.recv != n.recv
            || c.method != n.method
            || c.math_mod != n.math_mod
            || c.poison != n.poison
            || c.null != n.null
            || c.none_const != n.none_const
            || c.slice != n.slice
        {
            return Err(JitVerdict::NonEmptyBoundaryStack);
        }
        if c.ty != n.ty {
            if c.ty == JitType::Unknown {
                c.ty = n.ty;
                *changed = true;
            } else if n.ty != JitType::Unknown {
                return Err(JitVerdict::NonEmptyBoundaryStack);
            }
        }
        if c.src != n.src && c.src.is_some() {
            c.src = None;
            *changed = true;
        }
        // RFC 0071 WS3 — attribute-path provenance is kept only when
        // both sides walked the identical chain.
        if c.path != n.path && c.path.is_some() {
            c.path = None;
            *changed = true;
        }
        // RFC 0073 WS1 — constructor provenance, same discipline.
        if c.ctor != n.ctor && c.ctor.is_some() {
            c.ctor = None;
            *changed = true;
        }
        // RFC 0073 WS1 — element provenance, same discipline.
        if c.elem_of != n.elem_of && c.elem_of.is_some() {
            c.elem_of = None;
            *changed = true;
        }
    }
    Ok(())
}

/// The jump-landing pcs of a code object ([`plan_rewrite`]'s), as a
/// bitmap: the planner asks about a few pcs around each candidate site,
/// once per analysis of every code tier 2 looks at.
struct JumpTargets(Vec<bool>);

impl JumpTargets {
    fn new(n: usize) -> Self {
        Self(vec![false; n + 1])
    }

    /// (A target past the code's end lands on nothing the planner asks
    /// about.)
    fn insert(&mut self, pc: usize) {
        if let Some(slot) = self.0.get_mut(pc) {
            *slot = true;
        }
    }

    fn contains(&self, pc: usize) -> bool {
        self.0.get(pc).copied().unwrap_or(false)
    }

    /// Whether some target lies in `lo..=hi`, `except` aside (none when
    /// `lo` wrapped below zero: the site is too near the code's start).
    fn any_in(&self, lo: usize, hi: usize, except: usize) -> bool {
        let hi = hi.min(self.0.len().saturating_sub(1));
        (lo..=hi).any(|pc| pc != except && self.0[pc])
    }
}

/// Recognize every `FOR_ITER` as the canonical counted `range` loop and
/// build the rewrite [`Plan`]. Any `FOR_ITER` that doesn't match the
/// shape disqualifies the whole frame (there is no generic iterator
/// support in the tier-2 subset), as does any `LOAD_GLOBAL` that neither
/// feeds a recognized loop nor resolves to a burnable constant.
fn plan_rewrite(
    code: &CodeObject,
    resolve: &mut dyn FnMut(&str) -> ResolvedGlobal,
    obj_global: &mut dyn FnMut(&str) -> Option<(u32, JitType)>,
    demote: &HashSet<u32>,
    lane_lists: bool,
    loops: &[LoopInfo],
    region: &Region,
) -> Result<Plan, JitVerdict> {
    let ins = &code.instructions;
    let n = ins.len();
    let n_real = code.varnames.len() as u32;
    let mut plan = Plan::default();

    // All jump-landing pcs, to reject jumps into the middle of a
    // recognized `range(...)` prefix.
    let mut targets = JumpTargets::new(n);
    for (i, item) in ins.iter().enumerate() {
        match item.op {
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::JumpForward
            | OpCode::ForIter => {
                targets.insert(forward_target(i, item.arg));
            }
            OpCode::JumpBackward => {
                targets.insert(backward_target(i, item.arg).ok_or(JitVerdict::BadJumpTarget)?);
            }
            _ => {}
        }
    }

    // Resolve every LOAD_GLOBAL name once.
    for item in ins.iter() {
        if matches!(item.op, OpCode::LoadGlobal) {
            if let std::collections::hash_map::Entry::Vacant(e) = plan.globals.entry(item.arg) {
                let name = code
                    .names
                    .get(item.arg as usize)
                    .ok_or(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL bad name"))?;
                e.insert(resolve(name));
            }
        }
    }

    for i in 0..n {
        if !matches!(ins[i].op, OpCode::ForIter) {
            continue;
        }
        // A loop whose code stays interpreted keeps its iterator on the
        // interpreter stack, where a native root nested in it finds it:
        // the root's entry pins it whole and its exits put it back (see
        // `Plan::passthrough`).
        if let Some(k) = Region::loop_at(loops, i).filter(|&k| region.stays[k]) {
            let exit = forward_target(i, ins[i].arg);
            let live_to = if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter) {
                exit + 2
            } else {
                exit + 1
            };
            let seq_slot = n_real + plan.n_synth;
            plan.n_synth += 2;
            plan.list_loops.push(ListLoopMeta {
                seq_slot,
                idx_slot: seq_slot + 1,
                live_from: i as u32,
                live_to: live_to.min(loops[k].end + 1) as u32,
                interp_depth: 0,
                kind: AdapterKind::List,
            });
            plan.passthrough.insert(seq_slot, Region::depth(loops, k));
            continue;
        }
        let bail = || {
            FAIL_PC.with(|c| c.set(Some(i)));
            JitVerdict::UnsupportedOpcode("FOR_ITER (non-range shape)")
        };
        let exit = forward_target(i, ins[i].arg);
        if exit >= n || !matches!(ins[exit].op, OpCode::EndFor) {
            return Err(bail());
        }
        // The iterator stays on the interpreter's operand stack across
        // the loop epilogue: `END_FOR` leaves it and `POP_ITER` consumes
        // it. Both are nops in the compiled plan, so a deopt landing
        // there resumes an interpreter that still pops the iterator --
        // the live range therefore has to end *after* its consumer, the
        // convention every other span family records. Ending it at
        // `END_FOR` dropped the iterator from the rebuild and the resumed
        // `POP_ITER` underflowed the stack.
        let iter_live_to =
            if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                exit + 2
            } else {
                exit + 1
            };
        // RFC 0073 WS1 — a PEP 709 inlined list comprehension: its saved
        // targets and its iterator are erased from the model (the exits'
        // spans put them back); the list it makes stays a real stack value
        // across the loop. What it iterates over is before `g`, as it is
        // before a statement's header.
        let comp = comp_shape(ins, &targets, i, exit);
        let g = comp.as_ref().map_or(i, |c| c.saved_from as usize);
        // The interpreter holds a comprehension's iterator from right after
        // the capture (its `BUILD_LIST` can deopt in that window, where the
        // iterator sits one slot lower, with no list beneath it yet) and
        // then across the loop proper: two spans.
        let spans = [(g as u32, i as u32), (i as u32, iter_live_to as u32)];
        let spans = &spans[usize::from(comp.is_none())..];
        if let Some(mut comp) = comp {
            comp.acc_lane_slot = n_real + plan.n_synth;
            plan.n_synth += 1;
            plan.nop.extend(g..i - 2);
            plan.nop.insert(i - 1);
            // (The store of the list itself stays, where it comes before
            // the restores.)
            let restores = exit + 2..=comp.saved_to as usize;
            plan.nop.extend(
                restores
                    .filter(|&pc| ins[pc].op == OpCode::Swap || comp.saved.contains(&ins[pc].arg)),
            );
            plan.comp_acc.insert(i - 2, comp.acc_lane_slot);
            plan.comp_heads.insert(g - 1, i);
            plan.comp_headers.insert(i, comp);
        }
        if let Some((shape, callee, start_pc)) =
            adapter_prefix(code, &plan, demote, &targets, (g, i))
        {
            let seq_slot = n_real + plan.n_synth;
            plan.n_synth += shape.kind.lists() + 1;
            plan.adapters.insert(i, AdapterLoop { seq_slot, ..shape });
            let name = code.names[ins[callee].arg as usize].to_string();
            if !plan.guards.iter().any(|g| g.name == name) {
                plan.guards.push(GlobalGuard {
                    name,
                    expect: plan.globals[&ins[callee].arg],
                });
            }
            let targets_end = i + 1 + ins[i + 1].arg as usize;
            plan.nop.extend([callee, callee + 1, g - 2, exit]);
            plan.nop.extend(start_pc);
            plan.nop.extend(i + 1..=targets_end);
            if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                plan.nop.insert(exit + 1);
            }
            plan.range_spans.insert(callee, g - 2);
            plan.get_iter.insert(g - 1, (seq_slot, seq_slot + 1));
            for &(live_from, live_to) in spans {
                plan.list_loops.push(ListLoopMeta {
                    seq_slot,
                    idx_slot: seq_slot + 1,
                    live_from,
                    live_to,
                    interp_depth: 0,
                    kind: shape.kind,
                });
            }
            continue;
        }
        // RFC 0074 WS3 — the tuple-target shape (`for a, b in it:`):
        // `GET_ITER; FOR_ITER; UNPACK_SEQUENCE 2; STORE_FAST a;
        // STORE_FAST b`. The unpack and both stores erase — the
        // `ForIterPair` terminator performs them — and the header is
        // the only allowed landing point in the erased window.
        if g >= 1
            && matches!(ins[g - 1].op, OpCode::GetIter)
            && i + 3 < n
            && matches!(ins[i + 1].op, OpCode::UnpackSequence)
            && ins[i + 1].arg == 2
            && matches!(ins[i + 2].op, OpCode::StoreFast)
            && matches!(ins[i + 3].op, OpCode::StoreFast)
        {
            if targets.any_in(g.wrapping_sub(1), i + 3, i) {
                return Err(bail());
            }
            let seq_slot = n_real + plan.n_synth;
            let idx_slot = seq_slot + 1;
            plan.n_synth += 2;
            plan.get_iter.insert(g - 1, (seq_slot, idx_slot));
            plan.nop.insert(i + 1);
            plan.nop.insert(i + 2);
            plan.nop.insert(i + 3);
            plan.nop.insert(exit);
            if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                plan.nop.insert(exit + 1);
            }
            plan.iter_headers
                .insert(i, (seq_slot, idx_slot, ins[i + 2].arg));
            plan.pair_headers.insert(i, ins[i + 3].arg);
            // RFC 0074 WS3 — statically recognized pair sources (lane
            // training only; nothing else erases):
            //   LOAD_FAST d; LOAD_ATTR items (method form); CALL 0
            //   LOAD_GLOBAL enumerate; PUSH_NULL; LOAD_FAST xs; CALL 1
            if g >= 4
                && matches!(ins[g - 2].op, OpCode::Call)
                && ins[g - 2].arg == 0
                && matches!(ins[g - 3].op, OpCode::LoadMethodAttr)
                && matches!(ins[g - 4].op, OpCode::LoadFast)
                && code.names.get(ins[g - 3].arg as usize).map(|n| n.as_str()) == Some("items")
            {
                plan.pair_src
                    .insert(g - 1, PairSrc::DictItems(ins[g - 4].arg));
            } else if g >= 5
                && matches!(ins[g - 2].op, OpCode::Call)
                && ins[g - 2].arg == 1
                && matches!(ins[g - 3].op, OpCode::LoadFast)
                && matches!(ins[g - 4].op, OpCode::PushNull)
                && matches!(ins[g - 5].op, OpCode::LoadGlobal)
                && plan.globals.get(&ins[g - 5].arg) == Some(&ResolvedGlobal::EnumerateBuiltin)
            {
                plan.pair_src
                    .insert(g - 1, PairSrc::Enumerate(ins[g - 3].arg));
            } else if g >= 2 && matches!(ins[g - 2].op, OpCode::LoadFast) {
                plan.pair_src.insert(g - 1, PairSrc::Local(ins[g - 2].arg));
            }
            for &(live_from, live_to) in spans {
                plan.list_loops.push(ListLoopMeta {
                    seq_slot,
                    idx_slot,
                    live_from,
                    live_to,
                    interp_depth: 0,
                    kind: AdapterKind::List,
                });
            }
            continue;
        }
        if let Some(columns) = const_table(code, g, i) {
            let first_store = i + 1 + usize::from(columns.len() > 1);
            let last_store = first_store + columns.len() - 1;
            if targets.any_in(g.wrapping_sub(1), last_store, i) {
                return Err(bail());
            }
            let cur_slot = n_real + plan.n_synth;
            let (stop_slot, at_slot) = (cur_slot + 1, cur_slot + 2);
            plan.n_synth += 3;
            plan.nop.extend([g - 2, exit]);
            if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                plan.nop.insert(exit + 1);
            }
            if first_store > i + 1 {
                plan.nop.insert(i + 1);
            }
            let count = columns[0].1.len() as i64;
            plan.table_iter.insert(g - 1, (cur_slot, stop_slot, count));
            for (k, (ty, items)) in columns.into_iter().enumerate() {
                let table = plan.tables.len() as u32;
                plan.tables.push(items.into());
                plan.table_store
                    .insert(first_store + k, (at_slot, table, ty));
            }
            plan.headers.insert(i, (cur_slot, stop_slot, at_slot));
            for &(live_from, live_to) in spans {
                plan.loops.push(RangeLoopMeta {
                    cur_slot,
                    stop_slot,
                    step: RangeStep::Const(1),
                    live_from,
                    live_to,
                    interp_depth: 0,
                    items: Some(ins[g - 2].arg),
                });
            }
            continue;
        }
        // Fused loop-variable store.
        if i + 1 >= n || !matches!(ins[i + 1].op, OpCode::StoreFast) {
            return Err(bail());
        }
        let var_slot = ins[i + 1].arg;
        // Recognize the counted `range` shape first — walk the prefix
        // backwards: GET_ITER, CALL k, k simple args, PUSH_NULL,
        // LOAD_GLOBAL <range>.
        if let Some((callee, push_null, step, step_nop, pops)) =
            range_prefix(code, &plan, &targets, g)
        {
            let name = code.names[ins[callee].arg as usize].to_string();
            if !plan.guards.iter().any(|g| g.name == name) {
                plan.guards.push(GlobalGuard {
                    name,
                    expect: ResolvedGlobal::RangeBuiltin,
                });
            }

            let cur_slot = n_real + plan.n_synth;
            let stop_slot = cur_slot + 1;
            plan.n_synth += 2;
            let step = step.map_or(RangeStep::Slot(stop_slot + 1), RangeStep::Const);
            if pops == 3 {
                plan.n_synth += 1;
            }
            if let Some(step_pc) = step_nop {
                plan.nop.insert(step_pc);
            }
            plan.nop.insert(callee);
            plan.nop.insert(push_null);
            plan.nop.insert(g - 1);
            plan.nop.insert(exit);
            // The POP_TOP paired with END_FOR (CPython 3.13 loop-exit
            // shape) is equally dead in the compiled trace.
            if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                plan.nop.insert(exit + 1);
            }
            plan.calls.insert(g - 2, (pops, cur_slot, stop_slot));
            // Bounds that can leave native code (an overflow, a guard)
            // rebuild the erased `range` and its null marker there.
            if pops == 3 || !simple_bounds(code, push_null + 1, g - 2) {
                plan.range_spans.insert(callee, g - 2);
            }
            plan.headers.insert(i, (cur_slot, stop_slot, var_slot));
            plan.fused_store.insert(i + 1, var_slot);
            for &(live_from, live_to) in spans {
                plan.loops.push(RangeLoopMeta {
                    cur_slot,
                    stop_slot,
                    step,
                    live_from,
                    live_to,
                    interp_depth: 0,
                    items: None,
                });
            }
            continue;
        }
        // RFC 0071 WS4 — the list-loop shape: `<iterable expr>,
        // GET_ITER, FOR_ITER`. The iterable stays an ordinary stack
        // value (any expression); the rewritten `GET_ITER` captures it
        // into the seq synthetic slot (so rebinding the source local
        // mid-loop cannot retarget the iteration) and zeroes the index
        // slot. Whether the captured value is actually a pinned list
        // is decided by type inference at the `GET_ITER`; a non-list
        // disqualifies there.
        if g >= 1 && matches!(ins[g - 1].op, OpCode::GetIter) {
            // No jump may land on the `GET_ITER` or the fused store —
            // the header itself is the only allowed landing point.
            if targets.any_in(g.wrapping_sub(1), i + 1, i) {
                return Err(bail());
            }
            let seq_slot = n_real + plan.n_synth;
            let idx_slot = seq_slot + 1;
            plan.n_synth += 2;
            plan.get_iter.insert(g - 1, (seq_slot, idx_slot));
            plan.nop.insert(exit);
            if exit + 1 < n && matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
                plan.nop.insert(exit + 1);
            }
            plan.iter_headers.insert(i, (seq_slot, idx_slot, var_slot));
            plan.fused_store_iter.insert(i + 1, var_slot);
            for &(live_from, live_to) in spans {
                plan.list_loops.push(ListLoopMeta {
                    seq_slot,
                    idx_slot,
                    live_from,
                    live_to,
                    interp_depth: 0,
                    kind: AdapterKind::List,
                });
            }
            continue;
        }
        return Err(bail());
    }

    // RFC 0073 WS1 — the saved-target discipline: a comprehension
    // admits only when its target local is *provably unbound* at the
    // prologue, so the parked value the deopt spans re-insert is
    // exactly `Object::Unbound`. Sufficient condition, checked over
    // the whole code object: the slot is not a parameter, every store
    // to it belongs to a recognized comprehension of that slot (the
    // fused loop store or the erased epilogue restore), every load of
    // it sits inside such a comprehension's body, and it is never
    // `del`ed. By induction the slot is unbound outside comprehension
    // bodies, so each save parks `Unbound` and each restore re-clears.
    if !plan.comp_headers.is_empty() {
        let comps = &plan.comp_headers;
        // The failure names the comprehension, so carving excludes it.
        let comp_target_bail = |slot: u32| {
            let head = comps
                .iter()
                .filter(|(_, c)| c.saved.contains(&slot))
                .map(|(h, _)| *h)
                .min();
            FAIL_PC.with(|c| c.set(head));
            JitVerdict::UnsupportedOpcode("FOR_ITER (comprehension target escapes)")
        };
        let is_comp_slot = |slot: u32| comps.values().any(|c| c.saved.contains(&slot));
        // Parameter slots are stored by the caller at entry, so a
        // parameter target can never be proven unbound. (`*args`/
        // `**kwargs` frames are rejected wholesale elsewhere; counted
        // here anyway so this check never depends on that ordering.)
        let n_params = code.arg_count
            + code.kwonly_count
            + u32::from(code.has_varargs)
            + u32::from(code.has_varkeywords);
        for &slot in comps.values().flat_map(|c| &c.saved) {
            if slot < n_params {
                return Err(comp_target_bail(slot));
            }
        }
        // The compiler protects each inlined comprehension with a
        // cleanup handler (`SWAP 2; POP_TOP; SWAP 2; STORE_FAST t;
        // RERAISE`, with a store for each target) that drops the
        // accumulator and restores the saved targets before re-raising.
        // Those restoring stores are part of the save/restore discipline,
        // not an escape — but only when they sit in the handler of an
        // exception-table entry covering this comprehension's loop. The
        // handler itself is unreachable from normal flow (a reachable
        // RERAISE block is rejected by the abstract pass), so the JIT
        // never compiles it: an in-loop raise deopts and the interpreter
        // runs the cleanup.
        let mut handler_stores: HashSet<usize> = HashSet::default();
        for (h, c) in comps {
            for eh in &code.exception_table {
                let hp = eh.handler as usize;
                let covers = (eh.start as usize) <= *h && *h < eh.end as usize;
                let stores = hp + 3..hp + 3 + c.saved.len();
                if covers
                    && stores.end < n
                    && ins[hp].op == OpCode::Swap
                    && ins[hp].arg == 2
                    && ins[hp + 1].op == OpCode::PopTop
                    && ins[hp + 2].op == OpCode::Swap
                    && ins[hp + 2].arg as usize == c.saved.len() + 1
                    && ins[stores.clone()]
                        .iter()
                        .all(|x| x.op == OpCode::StoreFast && c.saved.contains(&x.arg))
                    && ins[stores.end].op == OpCode::Reraise
                {
                    handler_stores.extend(stores);
                }
            }
        }
        // The innermost comprehension that saves `slot` and has `pc` in its
        // loop: a store there is one of its own (its clauses').
        let owner = |slot: u32, pc: usize| {
            comps
                .iter()
                .filter(|&(&h, c)| c.saved.contains(&slot) && h < pc && pc < c.exit)
                .max_by_key(|&(&h, _)| h)
                .map(|(&h, _)| h)
        };
        let mut owners: HashSet<(usize, u32)> = HashSet::default();
        for (pc, item) in ins.iter().enumerate() {
            let slot = item.arg;
            match item.op {
                OpCode::StoreFast if is_comp_slot(slot) => {
                    let restores = comps.iter().any(|(_, c)| {
                        c.saved.contains(&slot) && c.exit < pc && pc <= c.saved_to as usize
                    });
                    if restores || handler_stores.contains(&pc) {
                        continue;
                    }
                    match owner(slot, pc) {
                        Some(h) => owners.insert((h, slot)),
                        None => return Err(comp_target_bail(slot)),
                    };
                }
                OpCode::LoadFast if is_comp_slot(slot) && owner(slot, pc).is_none() => {
                    return Err(comp_target_bail(slot));
                }
                OpCode::LoadFastAndClear if is_comp_slot(slot) => {
                    let ok = comps.iter().any(|(&h, c)| {
                        c.saved.contains(&slot) && (c.saved_from as usize..h).contains(&pc)
                    });
                    if !ok {
                        return Err(comp_target_bail(slot));
                    }
                }
                OpCode::DeleteFast if is_comp_slot(slot) => {
                    return Err(comp_target_bail(slot));
                }
                _ => {}
            }
        }
        // A comprehension within another whose own clause assigns the same
        // name would find it bound at its prologue, and has to put it back.
        for (&h, c) in comps {
            for &slot in &c.saved {
                let shadows = comps
                    .iter()
                    .any(|(&o, d)| o < h && h < d.exit && owners.contains(&(o, slot)));
                if shadows {
                    return Err(comp_target_bail(slot));
                }
            }
        }
    }

    // The folded constant-list literal (see `Plan::const_list`): the
    // three instructions must be straight-line (no landing pc inside
    // the erased tail) and every element a scalar constant the lanes
    // represent; anything else leaves `LIST_EXTEND` to reject.
    for i in 0..n {
        if !matches!(ins[i].op, OpCode::BuildList)
            || ins[i].arg != 0
            || plan.comp_acc.contains_key(&i)
            || i + 2 >= n
            || !matches!(ins[i + 1].op, OpCode::LoadConst)
            || !matches!(ins[i + 2].op, OpCode::ListExtend)
            || ins[i + 2].arg != 1
            || targets.contains(i + 1)
            || targets.contains(i + 2)
        {
            continue;
        }
        let Some(Constant::Tuple(items)) = code.constants.get(ins[i + 1].arg as usize) else {
            continue;
        };
        if items.is_empty() || !items.iter().all(|c| const_type(c).is_some()) {
            continue;
        }
        plan.const_list.insert(i, ins[i + 1].arg);
        plan.nop.insert(i + 1);
        plan.nop.insert(i + 2);
    }

    for (i, item) in ins.iter().enumerate() {
        if matches!(item.op, OpCode::LoadGlobal)
            && matches!(
                code.names.get(item.arg as usize).map(|n| n.as_str()),
                Some("eval" | "exec" | "locals" | "vars" | "dir" | "super" | "breakpoint")
            )
        {
            plan.frame_readers.insert(i);
        }
    }

    // Typed `[]` accumulators: a local assigned only empty-list literals
    // (`BUILD_LIST 0; STORE_FAST s` everywhere it is stored, never a
    // parameter, never deleted).
    if lane_lists {
        let n_params = code.arg_count
            + code.kwonly_count
            + u32::from(code.has_varargs)
            + u32::from(code.has_varkeywords);
        let mut sites: HashMap<u32, Vec<usize>> = HashMap::default();
        let mut other_store: HashSet<u32> = HashSet::default();
        for i in 0..n {
            match ins[i].op {
                OpCode::StoreFast => {
                    let lit = i >= 1
                        && matches!(ins[i - 1].op, OpCode::BuildList)
                        && ins[i - 1].arg == 0
                        && !plan.comp_acc.contains_key(&(i - 1))
                        && !plan.const_list.contains_key(&(i - 1))
                        && !plan.nop.contains(&(i - 1))
                        && !plan.nop.contains(&i)
                        && !targets.contains(i);
                    if lit {
                        sites.entry(ins[i].arg).or_default().push(i - 1);
                    } else {
                        other_store.insert(ins[i].arg);
                    }
                }
                OpCode::DeleteFast | OpCode::LoadFastAndClear => {
                    other_store.insert(ins[i].arg);
                }
                _ => {}
            }
        }
        for (slot, pcs) in sites {
            if slot < n_params || other_store.contains(&slot) {
                continue;
            }
            for pc in pcs {
                plan.lane_lists.insert(pc, slot);
            }
        }
    }

    // `list(range(...))`: `LOAD_GLOBAL list; PUSH_NULL; LOAD_GLOBAL
    // range; PUSH_NULL; <k simple int args>; CALL k; CALL 1`, both
    // callees canonical (identity-guarded). Everything but the argument
    // loads erases; the outer `CALL` becomes `ListFromRange`.
    for c in 1..n {
        if !matches!(ins[c].op, OpCode::Call)
            || ins[c].arg != 1
            || !matches!(ins[c - 1].op, OpCode::Call)
        {
            continue;
        }
        let k = ins[c - 1].arg as usize;
        if !(1..=3).contains(&k) || c < 5 + k {
            continue;
        }
        let mut args_start = c - 1 - k;
        let simple = ins[args_start..c - 1].iter().all(|a| match a.op {
            OpCode::LoadFast | OpCode::LoadSmallInt => true,
            OpCode::LoadConst => {
                matches!(code.constants.get(a.arg as usize), Some(Constant::Int(_)))
            }
            _ => false,
        });
        // (Any other bounds are evaluated once: what leaves in or after them
        // rebuilds the two calls around them.)
        if !simple {
            match call_args_start(code, c - 1) {
                Some(at) if k < 3 && at >= 4 => args_start = at,
                _ => continue,
            }
        }
        // An explicit step is only admitted as the constant 1 (erased).
        let mut pops = k as u8;
        let mut step_pc = None;
        if k == 3 {
            let sp = c - 2;
            let unit = match ins[sp].op {
                OpCode::LoadSmallInt => ins[sp].arg == 1,
                OpCode::LoadConst => matches!(
                    code.constants.get(ins[sp].arg as usize),
                    Some(Constant::Int(1))
                ),
                _ => false,
            };
            if !unit {
                continue;
            }
            step_pc = Some(sp);
            pops = 2;
        }
        let range_null = args_start - 1;
        let range_load = args_start - 2;
        let list_null = args_start - 3;
        let list_load = args_start - 4;
        if !matches!(ins[range_null].op, OpCode::PushNull)
            || !matches!(ins[list_null].op, OpCode::PushNull)
            || !matches!(ins[range_load].op, OpCode::LoadGlobal)
            || !matches!(ins[list_load].op, OpCode::LoadGlobal)
            || plan.globals.get(&ins[range_load].arg) != Some(&ResolvedGlobal::RangeBuiltin)
            || plan.globals.get(&ins[list_load].arg) != Some(&ResolvedGlobal::ListBuiltin)
        {
            continue;
        }
        // Nothing may land inside the erased window (the list load
        // itself starts the expression and may be a landing point).
        if targets.any_in(list_load + 1, c, usize::MAX)
            || (list_load..c).any(|p| plan.nop.contains(&p))
        {
            continue;
        }
        for p in [list_load, list_null, range_load, range_null, c - 1] {
            plan.nop.insert(p);
        }
        if let Some(sp) = step_pc {
            plan.nop.insert(sp);
        }
        plan.list_range.insert(c, (pops, list_load));
        if !simple {
            plan.range_spans.insert(list_load, c);
            plan.range_spans.insert(range_load, c - 1);
        }
        for (pc, expect) in [
            (list_load, ResolvedGlobal::ListBuiltin),
            (range_load, ResolvedGlobal::RangeBuiltin),
        ] {
            let name = &code.names[ins[pc].arg as usize];
            if !plan.guards.iter().any(|g| g.name == *name) {
                plan.guards.push(GlobalGuard {
                    name: name.to_string(),
                    expect,
                });
            }
        }
    }

    // `q, r = divmod(a, b)`: the unpack erases with the tuple (see
    // [`PureFn::DivMod`]).
    for (i, item) in ins.iter().enumerate().skip(4) {
        if item.op == OpCode::UnpackSequence
            && item.arg == 2
            && ins[i - 1].op == OpCode::Call
            && ins[i - 1].arg == 2
            && !targets.contains(i)
        {
            let callee = call_args_start(code, i - 1).and_then(|at| at.checked_sub(2));
            if callee.is_some_and(|c| {
                ins[c].op == OpCode::LoadGlobal
                    && !demote.contains(&ins[c].arg)
                    && plan.globals.get(&ins[c].arg)
                        == Some(&ResolvedGlobal::PureBuiltin(PureFn::DivMod))
            }) {
                plan.nop.insert(i);
            }
        }
    }

    // Burnable globals: every LOAD_GLOBAL that is not a recognized range
    // callee must resolve to a scalar constant or a callable Python
    // function (RFC 0059 WS3), and needs an identity guard either way.
    // RFC 0074 WS1 — anything else that *resolves* burns as an
    // identity-guarded object-lane pin (the obj-global probe assigns
    // the token and grades the lane); only a name that doesn't resolve
    // at all still disqualifies the frame.
    let raises: Vec<(usize, usize)> = (0..ins.len())
        .filter_map(|pc| Some((raise_start(code, pc)?, pc)))
        .collect();
    for (i, item) in ins.iter().enumerate() {
        if !matches!(item.op, OpCode::LoadGlobal) || plan.nop.contains(&i) {
            continue;
        }
        // (Native code stops before a `raise` statement's own loads.)
        if raises.iter().any(|&(from, to)| (from..to).contains(&i)) {
            continue;
        }
        let resolved = plan.globals[&item.arg];
        // RFC 0076 WS7 — a demoted name (its burned marker escaped
        // into data flow on an earlier attempt) skips the specialized
        // resolutions and rides an identity-guarded object pin: the
        // value is then plain, and a `CALL` on it dispatches through
        // the opaque-call lane.
        match resolved {
            // (So does a typed builtin that is ever a value rather than
            // the callee of a plain call: `isinstance(x, int)`.)
            _ if demote.contains(&item.arg)
                || (matches!(resolved, ResolvedGlobal::PureBuiltin(_))
                    && ins.iter().enumerate().any(|(k, other)| {
                        other.op == OpCode::LoadGlobal
                            && other.arg == item.arg
                            && ins.get(k + 1).is_none_or(|n| n.op != OpCode::PushNull)
                    })) =>
            {
                let name = &code.names[item.arg as usize];
                let Some((token, lane)) = obj_global(name) else {
                    FAIL_PC.with(|c| c.set(Some(i)));
                    return Err(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL"));
                };
                plan.obj_globals.insert(item.arg, (token, lane));
                if !plan.guards.iter().any(|g| g.name == *name) {
                    plan.guards.push(GlobalGuard {
                        name: name.to_string(),
                        expect: ResolvedGlobal::ObjGlobal { token, lane },
                    });
                }
            }
            ResolvedGlobal::ConstInt(_)
            | ResolvedGlobal::ConstFloat(_)
            | ResolvedGlobal::ConstBool(_)
            | ResolvedGlobal::LenBuiltin
            | ResolvedGlobal::MathGlobal(_)
            | ResolvedGlobal::PureBuiltin(_)
            | ResolvedGlobal::PyFunc { .. }
            | ResolvedGlobal::MathModule => {
                let name = &code.names[item.arg as usize];
                if !plan.guards.iter().any(|g| g.name == *name) {
                    plan.guards.push(GlobalGuard {
                        name: name.to_string(),
                        expect: resolved,
                    });
                }
            }
            _ => {
                let name = &code.names[item.arg as usize];
                let Some((token, lane)) = obj_global(name) else {
                    FAIL_PC.with(|c| c.set(Some(i)));
                    return Err(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL"));
                };
                plan.obj_globals.insert(item.arg, (token, lane));
                if !plan.guards.iter().any(|g| g.name == *name) {
                    plan.guards.push(GlobalGuard {
                        name: name.to_string(),
                        expect: ResolvedGlobal::ObjGlobal { token, lane },
                    });
                }
            }
        }
    }

    // RFC 0073 WS5 — recognize the `CALL_KW` shape: the names tuple is
    // always a `LOAD_CONST` immediately before the call (compiler
    // invariant). Erase the load and record the constant index; the
    // call arms validate the callee and the keyword permutation. A
    // jump landing on either pc (only reachable through shapes the
    // boundary-stack rule rejects anyway) leaves the pair unrecognized,
    // and the tuple constant then disqualifies the frame as before.
    // Up to 8 keywords fit tier-1's 4-bit permutation packing.
    for i in 1..n {
        if !matches!(ins[i].op, OpCode::CallKw)
            || !matches!(ins[i - 1].op, OpCode::LoadConst)
            || targets.contains(i)
            || targets.contains(i - 1)
        {
            continue;
        }
        let cidx = ins[i - 1].arg;
        let Some(Constant::Tuple(items)) = code.constants.get(cidx as usize) else {
            continue;
        };
        let all_str = items.iter().all(|c| matches!(c, Constant::Str(_)));
        if items.is_empty() || items.len() > 8 || !all_str {
            continue;
        }
        plan.call_kw.insert(i, cidx);
        plan.nop.insert(i - 1);
    }

    Ok(plan)
}

/// The list comprehension whose first clause's `FOR_ITER` is at `i` and
/// `END_FOR` at `exit`, if it's one: the pushes of its targets' values, the
/// list, and the loop at its start, and the values put back at its end. (Its
/// `acc_lane_slot` is the caller's to give.)
fn comp_shape(
    ins: &[weavepy_compiler::Instruction],
    targets: &JumpTargets,
    i: usize,
    exit: usize,
) -> Option<CompHeaderPlan> {
    let swap = |pc: usize, n: usize| ins[pc].op == OpCode::Swap && ins[pc].arg as usize == n;
    if i < 5 || !swap(i - 1, 2) || ins[i - 2].op != OpCode::BuildList || ins[i - 2].arg != 0 {
        return None;
    }
    let cleared = ins[..i - 3].iter().rev();
    let cleared = cleared.take_while(|x| x.op == OpCode::LoadFastAndClear);
    let mut saved: Vec<u32> = cleared.map(|x| x.arg).collect();
    let from = i - 3 - saved.len();
    if saved.is_empty()
        || !swap(i - 3, saved.len() + 1)
        || from == 0
        || ins[from - 1].op != OpCode::GetIter
    {
        return None;
    }
    // The end: `END_FOR; POP_ITER; SWAP; STORE_FAST t` (a store for each
    // target) or, when the comprehension's value is stored straight into a
    // local, CPython 3.14's swap-folded `END_FOR; POP_ITER; STORE_FAST r;
    // STORE_FAST t` (the flowgraph's static-swap pass rewrote the `SWAP`).
    let to = exit + 2 + saved.len();
    if to >= ins.len() || !matches!(ins[exit + 1].op, OpCode::PopIter | OpCode::PopTop) {
        return None;
    }
    let first = ins[exit + 2];
    let folded = first.op == OpCode::StoreFast && !saved.contains(&first.arg);
    let mut back: Vec<u32> = Vec::with_capacity(saved.len());
    for x in &ins[exit + 3..=to] {
        if x.op != OpCode::StoreFast {
            return None;
        }
        back.push(x.arg);
    }
    back.sort_unstable();
    saved.sort_unstable();
    if back != saved || !(folded || swap(exit + 2, saved.len() + 1)) {
        return None;
    }
    // The header is the only place in the prologue a jump may land on, and
    // nothing may land in the erased end (the `FOR_ITER`'s own exit lands on
    // `END_FOR`, which starts a block of pure no-ops).
    if targets.any_in(from - 1, i + 1, i) || targets.any_in(exit + 1, to, usize::MAX) {
        return None;
    }
    Some(CompHeaderPlan {
        saved,
        saved_from: from as u32,
        saved_to: to as u32,
        exit,
        acc_lane_slot: 0,
    })
}

/// Whether the loop at `head` is a list comprehension's that appends one
/// item in each turn (no `if`, and no second `for`): every way back to the
/// header comes from the append.
#[must_use]
pub fn fills_once_a_turn(code: &CodeObject, head: usize) -> bool {
    let ins = &code.instructions;
    let Some(x) = ins.get(head).filter(|x| x.op == OpCode::ForIter) else {
        return false;
    };
    let exit = forward_target(head, x.arg).min(ins.len());
    let mut back = (head + 1..exit).filter(|&j| {
        ins[j].op == OpCode::JumpBackward && backward_target(j, ins[j].arg) == Some(head)
    });
    let append = back.next().and_then(|j| ins.get(j.wrapping_sub(1)));
    append.is_some_and(|x| x.op == OpCode::ListAppend && x.arg == 2) && back.next().is_none()
}

/// The most items of a constant tuple a loop steps from a table.
const MAX_TABLE: usize = 256;

/// The loop at `FOR_ITER` `i` over a constant tuple (`for d in (-1, 0, 1)`,
/// `for dy, dx in ((0, 1), (1, 0))`) whose `GET_ITER` is just before `g`: each loop variable's lane and the
/// values it takes in turn. The items are all numbers of one type, or
/// tuples of as many numbers as the loop has variables, each place of one
/// type.
fn const_table(code: &CodeObject, g: usize, i: usize) -> Option<Vec<(JitType, Vec<u64>)>> {
    let ins = &code.instructions;
    if g < 2 || ins[g - 1].op != OpCode::GetIter || ins[g - 2].op != OpCode::LoadConst {
        return None;
    }
    let Some(Constant::Tuple(items)) = code.constants.get(ins[g - 2].arg as usize) else {
        return None;
    };
    if items.is_empty() || items.len() > MAX_TABLE {
        return None;
    }
    let first = ins.get(i + 1)?;
    let (vars, stores) = match first.op {
        OpCode::StoreFast => (1, i + 1),
        OpCode::UnpackSequence if (2..=MAX_ZIP).contains(&(first.arg as usize)) => {
            (first.arg as usize, i + 2)
        }
        _ => return None,
    };
    if stores + vars > ins.len()
        || ins[stores..stores + vars]
            .iter()
            .any(|x| x.op != OpCode::StoreFast)
    {
        return None;
    }
    let mut columns: Vec<(JitType, Vec<u64>)> = Vec::with_capacity(vars);
    for item in items {
        let row = match item {
            Constant::Tuple(row) if vars > 1 && row.len() == vars => row.as_slice(),
            _ if vars == 1 => std::slice::from_ref(item),
            _ => return None,
        };
        for (k, v) in row.iter().enumerate() {
            let (ty, bits) = match v {
                Constant::Int(v) => (JitType::Int, *v as u64),
                Constant::Float(v) => (JitType::Float, v.to_bits()),
                Constant::Bool(v) => (JitType::Bool, u64::from(*v)),
                _ => return None,
            };
            match columns.get_mut(k) {
                Some((lane, values)) if *lane == ty => values.push(bits),
                Some(_) => return None,
                None => columns.push((ty, vec![bits])),
            }
        }
    }
    Some(columns)
}

/// Recognize the counted-`range` prefix of the `FOR_ITER` at `i`
/// (RFC 0058 WS4): `LOAD_GLOBAL <range>, PUSH_NULL, k simple args,
/// CALL k, GET_ITER`, with no jump landing inside the prefix or on the
/// fused store. Returns `(callee pc, push_null pc, constant step, its
/// erased pc, bound pops)` on a match, `None` when the shape doesn't apply (the
/// caller then tries the list-loop shape).
fn range_prefix(
    code: &CodeObject,
    plan: &Plan,
    targets: &JumpTargets,
    i: usize,
) -> Option<(usize, usize, Option<i64>, Option<usize>, u8)> {
    let ins = &code.instructions;
    if i < 2 || !matches!(ins[i - 1].op, OpCode::GetIter) || !matches!(ins[i - 2].op, OpCode::Call)
    {
        return None;
    }
    let k = ins[i - 2].arg as usize;
    if !(1..=3).contains(&k) || i < 4 + k {
        return None;
    }
    // The bounds are any expressions over locals, cells, constants,
    // globals, attributes, arithmetic, and calls (`range(1, n - 1)`,
    // `range(len(xs))`): walk back from the `CALL` to where they start,
    // `k` complete values earlier.
    let call = i - 2;
    let mut acc = 0i32;
    let mut args_start = None;
    for q in (0..call).rev() {
        acc += bound_expr_effect(code, ins[q])?;
        if acc == k as i32 {
            args_start = Some(q);
            break;
        }
    }
    let args_start = args_start?;
    let mut depth = 0i32;
    for &arg in &ins[args_start..call] {
        depth += bound_expr_effect(code, arg)?;
        if depth < 0 {
            return None;
        }
    }
    if args_start < 2 {
        return None;
    }
    // A constant step is erased, so the call effectively becomes
    // `range(start, stop)`; any other is a third bound.
    let mut pops = k as u8;
    let mut step_nop = None;
    let mut step = Some(1);
    if k == 3 {
        let step_pc = i - 3;
        step = match ins[step_pc].op {
            OpCode::LoadSmallInt => Some(i64::from(ins[step_pc].arg)),
            OpCode::LoadConst => match code.constants.get(ins[step_pc].arg as usize) {
                Some(Constant::Int(k)) => Some(*k),
                _ => return None,
            },
            _ => None,
        };
        if step == Some(0) {
            return None;
        }
        // (The constant is a whole bound: nothing before it needs it.)
        if step.is_some() {
            step_nop = Some(step_pc);
            pops = 2;
        }
    }
    let push_null = args_start - 1;
    if !matches!(ins[push_null].op, OpCode::PushNull) {
        return None;
    }
    let callee = args_start - 2;
    if !matches!(ins[callee].op, OpCode::LoadGlobal) {
        return None;
    }
    if plan.globals.get(&ins[callee].arg) != Some(&ResolvedGlobal::RangeBuiltin) {
        return None;
    }
    // No jump may land inside the prefix or on the fused store — the
    // header itself (a JUMP_BACKWARD target) is the only allowed
    // landing point.
    if targets.any_in(callee + 1, i + 1, i) {
        return None;
    }
    Some((callee, push_null, step, step_nop, pops))
}

/// Where the arguments of the `CALL` at `call` start, walking back over
/// the instructions [`bound_expr_effect`] knows, slices, and any constant;
/// `None` for anything else among them.
fn call_args_start(code: &CodeObject, call: usize) -> Option<usize> {
    let ins = &code.instructions;
    let effect = |x: weavepy_compiler::Instruction| match x.op {
        OpCode::BinarySlice => Some(-2),
        OpCode::LoadConst => Some(1),
        _ => bound_expr_effect(code, x),
    };
    let argc = ins[call].arg as i32;
    let mut acc = 0;
    let mut at = call;
    while acc != argc {
        at = at.checked_sub(1)?;
        acc += effect(ins[at])?;
    }
    let mut depth = 0;
    for &arg in &ins[at..call] {
        depth += effect(arg)?;
        if depth <= 0 {
            return None;
        }
    }
    Some(at)
}

/// Recognize `for a, b in zip(xs, ys):` and `for i, x in enumerate(xs):`
/// at the `FOR_ITER` at `i`: the callee canonical and not demoted, the
/// arguments any expressions of the kinds [`bound_expr_effect`] knows and
/// slices, the targets distinct locals, and no jump into any of it but the
/// header. Returns the loop (its slots yet to be numbered), the callee's
/// load pc and the erased constant start's, if there is one.
fn adapter_prefix(
    code: &CodeObject,
    plan: &Plan,
    demote: &HashSet<u32>,
    targets: &JumpTargets,
    (g, i): (usize, usize),
) -> Option<(AdapterLoop, usize, Option<usize>)> {
    let ins = &code.instructions;
    if g < 5
        || ins[g - 1].op != OpCode::GetIter
        || ins[g - 2].op != OpCode::Call
        || ins.get(i + 1)?.op != OpCode::UnpackSequence
    {
        return None;
    }
    let width = ins[i + 1].arg as usize;
    if !(2..=MAX_ZIP).contains(&width) {
        return None;
    }
    let mut vars = [u32::MAX; MAX_ZIP];
    for (k, var) in vars.iter_mut().enumerate().take(width) {
        let store = ins.get(i + 2 + k)?;
        if store.op != OpCode::StoreFast {
            return None;
        }
        *var = store.arg;
    }
    if (1..width).any(|k| vars[..k].contains(&vars[k])) {
        return None;
    }
    let argc = ins[g - 2].arg as i32;
    let at = call_args_start(code, g - 2)?;
    let callee = at.checked_sub(2)?;
    if ins[callee].op != OpCode::LoadGlobal
        || ins[callee + 1].op != OpCode::PushNull
        || demote.contains(&ins[callee].arg)
        || targets.any_in(callee + 1, i + 1 + width, i)
    {
        return None;
    }
    let name = ins[callee].arg;
    let (kind, count_slot, var_slots, start_pc) = match (plan.globals.get(&name)?, argc) {
        (ResolvedGlobal::ZipBuiltin, 2..) if argc as usize == width => {
            (AdapterKind::Zip(width as u8), None, vars, None)
        }
        (ResolvedGlobal::EnumerateBuiltin, 1 | 2) if width == 2 => {
            let (start, start_pc) = if argc == 1 {
                (0, None)
            } else {
                let x = ins[g - 3];
                let start = match x.op {
                    OpCode::LoadSmallInt => i64::from(x.arg),
                    OpCode::LoadConst => match code.constants.get(x.arg as usize)? {
                        // (Far from where the count could overflow.)
                        Constant::Int(v) if v.unsigned_abs() < 1 << 40 => *v,
                        _ => return None,
                    },
                    _ => return None,
                };
                (start, Some(g - 3))
            };
            let mut elem = [u32::MAX; MAX_ZIP];
            elem[0] = vars[1];
            (
                AdapterKind::Enumerate { start },
                Some(vars[0]),
                elem,
                start_pc,
            )
        }
        _ => return None,
    };
    let shape = AdapterLoop {
        kind,
        name,
        seq_slot: 0,
        var_slots,
        count_slot,
    };
    Some((shape, callee, start_pc))
}

/// The stack effect (pushes less pops) of an instruction a counted
/// range's bound expressions may contain (see [`range_prefix`]), `None`
/// for anything else.
fn bound_expr_effect(code: &CodeObject, ins: weavepy_compiler::Instruction) -> Option<i32> {
    match ins.op {
        OpCode::LoadFast
        | OpCode::LoadSmallInt
        | OpCode::LoadDeref
        | OpCode::LoadGlobal
        | OpCode::PushNull => Some(1),
        OpCode::LoadConst
            if matches!(code.constants.get(ins.arg as usize), Some(Constant::Int(_))) =>
        {
            Some(1)
        }
        OpCode::BinaryOp | OpCode::BinarySubscr => Some(-1),
        OpCode::UnaryOp | OpCode::LoadAttr => Some(0),
        OpCode::Call => Some(-(ins.arg as i32) - 1),
        _ => None,
    }
}

/// Whether a counted range's bounds, from `start` up to the `CALL` at
/// `call`, are bare loads (nothing between the erased `range` load and
/// the `CALL` can leave native code).
fn simple_bounds(code: &CodeObject, start: usize, call: usize) -> bool {
    code.instructions[start..call].iter().all(|x| {
        matches!(x.op, OpCode::LoadFast | OpCode::LoadSmallInt)
            || (x.op == OpCode::LoadConst
                && matches!(code.constants.get(x.arg as usize), Some(Constant::Int(_))))
    })
}

/// Resolve a forward branch/jump target instruction index.
#[inline]
fn forward_target(i: usize, arg: u32) -> usize {
    i + 1 + arg as usize
}

/// Resolve a backward jump target instruction index.
#[inline]
fn backward_target(i: usize, arg: u32) -> Option<usize> {
    (i + 1).checked_sub(arg as usize)
}

/// RFC 0069 WS1 — a cheap syntactic scan for the procedure shape:
/// `true` when every `RETURN_VALUE` in `code` returns the `None`
/// constant loaded by the immediately preceding instruction and no
/// recognized jump lands on a `RETURN_VALUE` directly (something
/// other than the `None` load could flow in). Lets the embedder
/// *predict* [`crate::ir::MethodRet::None`] for callees whose bodies
/// the analyzer cannot type. The prediction is validated per call
/// (the call helper checks the actual result), so a misprediction —
/// e.g. an exception-handler edge this scan cannot see — costs a
/// deopt, never correctness.
#[must_use]
pub fn returns_none_syntactically(code: &CodeObject) -> bool {
    let n = code.instructions.len();
    let mut saw_return = false;
    for (i, ins) in code.instructions.iter().enumerate() {
        if !matches!(ins.op, OpCode::ReturnValue) {
            continue;
        }
        saw_return = true;
        let none_load = i > 0
            && matches!(code.instructions[i - 1].op, OpCode::LoadConst)
            && matches!(
                code.constants.get(code.instructions[i - 1].arg as usize),
                Some(Constant::None)
            );
        if !none_load {
            return false;
        }
    }
    if !saw_return {
        return false;
    }
    for (i, ins) in code.instructions.iter().enumerate() {
        let target = match ins.op {
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::JumpForward
            | OpCode::ForIter => Some(forward_target(i, ins.arg)),
            OpCode::JumpBackward => backward_target(i, ins.arg),
            _ => None,
        };
        if let Some(t) = target {
            if t < n && matches!(code.instructions[t].op, OpCode::ReturnValue) {
                return false;
            }
        }
    }
    true
}

/// RFC 0073 WS1 — the fluent-method counterpart of
/// [`returns_none_syntactically`]: `true` when every `RETURN_VALUE`
/// in `code` returns local 0 (`self`) loaded by the immediately
/// preceding instruction, and no recognized jump lands on a
/// `RETURN_VALUE` directly. Lets the embedder predict an object-lane
/// return ([`crate::ir::MethodRet::Scalar`]`(Obj)`) for `return self`
/// bodies whose full analysis fails — typically because the body
/// reads attributes off a non-`self` parameter the nested view has no
/// live value for. The prediction is *unconditionally* sound: an
/// object-lane result crosses the call boundary as a fresh pin, and
/// every Python value pins (even a rebound local 0).
#[must_use]
pub fn returns_self_syntactically(code: &CodeObject) -> bool {
    if code.arg_count == 0 {
        return false;
    }
    let n = code.instructions.len();
    let mut saw_return = false;
    for (i, ins) in code.instructions.iter().enumerate() {
        if !matches!(ins.op, OpCode::ReturnValue) {
            continue;
        }
        saw_return = true;
        let self_load = i > 0
            && matches!(code.instructions[i - 1].op, OpCode::LoadFast)
            && code.instructions[i - 1].arg == 0;
        if !self_load {
            return false;
        }
    }
    if !saw_return {
        return false;
    }
    for (i, ins) in code.instructions.iter().enumerate() {
        let target = match ins.op {
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone
            | OpCode::JumpForward
            | OpCode::ForIter => Some(forward_target(i, ins.arg)),
            OpCode::JumpBackward => backward_target(i, ins.arg),
            _ => None,
        };
        if let Some(t) = target {
            if t < n && matches!(code.instructions[t].op, OpCode::ReturnValue) {
                return false;
            }
        }
    }
    true
}

/// The interpreter materializes canonical exception classes at these exits.
/// Other common constants retain their existing analysis and fallback behavior.
fn common_error_constant(ins: weavepy_compiler::Instruction) -> bool {
    use weavepy_compiler::bytecode::{
        COMMON_CONSTANT_ASSERTION_ERROR, COMMON_CONSTANT_NOT_IMPLEMENTED_ERROR,
    };
    ins.op == OpCode::LoadCommonConstant
        && matches!(
            ins.arg,
            COMMON_CONSTANT_ASSERTION_ERROR | COMMON_CONSTANT_NOT_IMPLEMENTED_ERROR
        )
}

/// Build the basic blocks, resolving relative jumps to absolute indices.
fn build_blocks(
    code: &CodeObject,
    cold: &HashSet<usize>,
    extra: &BTreeSet<usize>,
) -> Result<Vec<RawBlock>, JitVerdict> {
    let n = code.instructions.len();
    let mut leaders: BTreeSet<usize> = extra.iter().copied().filter(|&pc| pc < n).collect();
    leaders.insert(0);
    // A cold exit starts its own block, which ends native control.
    for &pc in cold {
        if pc < n {
            leaders.insert(pc);
        }
    }
    for (i, ins) in code.instructions.iter().enumerate() {
        match ins.op {
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone => {
                let t = forward_target(i, ins.arg);
                if t > n {
                    return Err(JitVerdict::BadJumpTarget);
                }
                leaders.insert(t);
                if i + 1 < n {
                    leaders.insert(i + 1);
                }
            }
            OpCode::JumpForward => {
                let t = forward_target(i, ins.arg);
                if t > n {
                    return Err(JitVerdict::BadJumpTarget);
                }
                leaders.insert(t);
                if i + 1 < n {
                    leaders.insert(i + 1);
                }
            }
            OpCode::JumpBackward => {
                let t = backward_target(i, ins.arg).ok_or(JitVerdict::BadJumpTarget)?;
                leaders.insert(t);
                if i + 1 < n {
                    leaders.insert(i + 1);
                }
            }
            // A rewritten range loop's header: branches to the body
            // (fallthrough) or the exit (`END_FOR`) when exhausted.
            OpCode::ForIter => {
                let t = forward_target(i, ins.arg);
                if t > n {
                    return Err(JitVerdict::BadJumpTarget);
                }
                leaders.insert(t);
                if i + 1 < n {
                    leaders.insert(i + 1);
                }
            }
            OpCode::ReturnValue | OpCode::RaiseVarargs if i + 1 < n => {
                leaders.insert(i + 1);
            }
            OpCode::LoadCommonConstant if common_error_constant(*ins) && i + 1 < n => {
                leaders.insert(i + 1);
            }
            // RFC 0070 WS2 — a yield ends its block (the suspension
            // is a side exit); the continuation is a fresh block the
            // interpreter resumes into.
            OpCode::YieldValue if i + 1 < n => {
                leaders.insert(i + 1);
            }
            _ => {}
        }
    }

    let leader_vec: Vec<usize> = leaders.iter().copied().collect();
    let index_of: HashMap<usize, usize> = leader_vec
        .iter()
        .enumerate()
        .map(|(idx, &pc)| (pc, idx))
        .collect();

    let mut blocks: Vec<RawBlock> = Vec::with_capacity(leader_vec.len());
    for (bi, &start) in leader_vec.iter().enumerate() {
        let end = leader_vec.get(bi + 1).copied().unwrap_or(n);
        let last = end - 1;
        let ins = code.instructions[last];
        if cold.contains(&start) {
            blocks.push(RawBlock {
                start,
                end,
                succs: Vec::new(),
            });
            continue;
        }
        let succs = match ins.op {
            OpCode::ReturnValue | OpCode::RaiseVarargs => Vec::new(),
            OpCode::LoadCommonConstant if common_error_constant(ins) => Vec::new(),
            // RFC 0070 WS2 — control leaves native code at a yield.
            // RFC 0071 WS5 — the continuation block is still a
            // *dataflow* successor (the yielded value replaced by the
            // sent value on the boundary stack): it compiles so a
            // resume entry can jump straight to it. `TTerm::Yield`
            // itself keeps no CFG edge — the suspension always exits.
            OpCode::YieldValue => match index_of.get(&end) {
                Some(&fall) => vec![fall],
                None => Vec::new(),
            },
            // RFC 0070 WS2 — `RERAISE` never falls through. It closes
            // the generator epilogue's unreachable `StopIterationError`
            // trailer (past the final `RETURN_VALUE`); a *reachable*
            // block ending in it is still rejected by the abstract
            // pass (unsupported opcode), exactly as before.
            OpCode::Reraise => Vec::new(),
            OpCode::JumpForward => vec![index_of[&forward_target(last, ins.arg)]],
            OpCode::JumpBackward => {
                vec![index_of[&backward_target(last, ins.arg).ok_or(JitVerdict::BadJumpTarget)?]]
            }
            OpCode::PopJumpIfFalse
            | OpCode::PopJumpIfTrue
            | OpCode::PopJumpIfNone
            | OpCode::PopJumpIfNotNone => {
                let t = index_of[&forward_target(last, ins.arg)];
                let f = index_of
                    .get(&(last + 1))
                    .copied()
                    .ok_or(JitVerdict::BadJumpTarget)?;
                vec![f, t]
            }
            // succs[0] = body (fallthrough), succs[1] = exit.
            OpCode::ForIter => {
                let t = index_of[&forward_target(last, ins.arg)];
                let f = index_of
                    .get(&(last + 1))
                    .copied()
                    .ok_or(JitVerdict::BadJumpTarget)?;
                vec![f, t]
            }
            // Falls through to the next block.
            _ => {
                let fall = index_of
                    .get(&end)
                    .copied()
                    .ok_or(JitVerdict::BadJumpTarget)?;
                vec![fall]
            }
        };
        blocks.push(RawBlock { start, end, succs });
    }
    Ok(blocks)
}

/// Index of the block whose `start == pc` (pc must be a leader).
fn block_index_at(raw: &[RawBlock], pc: usize) -> usize {
    raw.iter().position(|b| b.start == pc).unwrap_or(0)
}

/// RFC 0073 WS1 — for every block, the local slots that MAY be read
/// before being written on some native path from it: those live where it
/// starts. `StoreLocal` defines a slot, `LoadLocal` reads it, and a loop's
/// terminator (`ForRange`/`ForList`/`ForIter`) defines its `var_slot` on
/// the *body* edge only. `Yield` ends the native path (locals are written
/// back; re-entry re-validates). Lets the embedder admit an *unbound*
/// object-lane local at an OSR entry when its slot is not reported: the
/// seeded `Unbound` pin is provably overwritten before any native read.
///
/// One walk for all the entries: each block has a row of `words` words,
/// a bit a slot.
struct UnassignedReads {
    live: Vec<u64>,
    words: usize,
}

impl UnassignedReads {
    fn new(blocks: &[TBlock], n_locals: u32) -> Self {
        let words = (n_locals as usize).div_ceil(64).max(1);
        let bit = |slot: u32| (slot as usize / 64, 1u64 << (slot % 64));
        // What each block reads before it writes it, and what it writes.
        let mut live = vec![0u64; blocks.len() * words];
        let mut writes = vec![0u64; blocks.len() * words];
        let mut preds: Vec<Vec<u32>> = vec![Vec::new(); blocks.len()];
        for (b, block) in blocks.iter().enumerate() {
            for s in &block.stmts {
                match s.op {
                    TOp::LoadLocal(slot) => {
                        let (w, m) = bit(slot);
                        if writes[b * words + w] & m == 0 {
                            live[b * words + w] |= m;
                        }
                    }
                    TOp::StoreLocal(slot) => {
                        let (w, m) = bit(slot);
                        writes[b * words + w] |= m;
                    }
                    _ => {}
                }
            }
            for (t, _) in edges(&block.term) {
                preds[t].push(b as u32);
            }
        }
        let mut waiting = vec![true; blocks.len()];
        let mut work: Vec<usize> = (0..blocks.len()).collect();
        let mut row = vec![0u64; words];
        while let Some(t) = work.pop() {
            waiting[t] = false;
            for &b in &preds[t] {
                let b = b as usize;
                let mut changed = false;
                for (to, defs) in edges(&blocks[b].term) {
                    if to != t {
                        continue;
                    }
                    row.copy_from_slice(&live[t * words..(t + 1) * words]);
                    for slot in defs {
                        let (w, m) = bit(slot);
                        row[w] &= !m;
                    }
                    for (w, &r) in row.iter().enumerate() {
                        let at = b * words + w;
                        let more = r & !writes[at];
                        changed |= more & !live[at] != 0;
                        live[at] |= more;
                    }
                }
                if changed && !waiting[b] {
                    waiting[b] = true;
                    work.push(b);
                }
            }
        }
        Self { live, words }
    }

    /// The slots of `entry`, ascending.
    fn of(&self, entry: BlockId) -> Vec<u32> {
        let row = &self.live[entry * self.words..(entry + 1) * self.words];
        let mut out = Vec::new();
        for (w, &bits) in row.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                out.push((w * 64) as u32 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
        out
    }
}

/// The successors of a terminator, each with the local slots its edge
/// defines.
fn edges(term: &TTerm) -> impl Iterator<Item = (BlockId, impl Iterator<Item = u32> + use<>)> {
    const NONE: [Option<u32>; MAX_ZIP + 1] = [None; MAX_ZIP + 1];
    let mut defs = NONE;
    let (first, second) = match *term {
        TTerm::Jump(t) => (Some(t), None),
        TTerm::BranchFalse {
            target,
            fallthrough,
        }
        | TTerm::BranchTrue {
            target,
            fallthrough,
        } => (Some(target), Some(fallthrough)),
        TTerm::ForRange {
            var_slot,
            body,
            exit,
            ..
        }
        | TTerm::ForList {
            var_slot,
            body,
            exit,
            ..
        }
        | TTerm::ForIter {
            var_slot,
            body,
            exit,
            ..
        } => {
            defs[0] = Some(var_slot);
            (Some(body), Some(exit))
        }
        TTerm::ForLists {
            n,
            var_slots,
            count,
            body,
            exit,
            ..
        } => {
            for (def, &slot) in defs.iter_mut().zip(&var_slots[..usize::from(n)]) {
                *def = Some(slot);
            }
            defs[MAX_ZIP] = count.map(|c| c.0);
            (Some(body), Some(exit))
        }
        // RFC 0074 WS3 — the pair loop defines both variables on its body
        // edge.
        TTerm::ForIterPair {
            var1_slot,
            var2_slot,
            body,
            exit,
            ..
        } => {
            defs[0] = Some(var1_slot);
            defs[1] = Some(var2_slot);
            (Some(body), Some(exit))
        }
        TTerm::Return | TTerm::ReturnNone | TTerm::Yield { .. } | TTerm::Deopt { .. } => {
            (None, None)
        }
    };
    [first.map(|t| (t, defs)), second.map(|t| (t, NONE))]
        .into_iter()
        .flatten()
        .map(|(t, defs)| (t, defs.into_iter().flatten()))
}

/// Whether the compiled CFG contains any cycle (RFC 0070 WS2 —
/// generator profitability). Yield terminators have no successors, so
/// a cycle is always a fully native inner loop. Iterative three-color
/// DFS over the terminator edges of every block (all compiled blocks
/// are reachable by construction).
fn has_native_cycle(blocks: &[TBlock]) -> bool {
    // 0 = unvisited, 1 = on the DFS stack, 2 = done.
    let mut color = vec![0u8; blocks.len()];
    for start in 0..blocks.len() {
        if color[start] != 0 {
            continue;
        }
        // Stack of (block, next successor slot to explore).
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        color[start] = 1;
        while let Some(&(b, next)) = stack.last() {
            let ss = blocks[b].term.successors();
            if next >= ss.len() {
                color[b] = 2;
                stack.pop();
                continue;
            }
            stack.last_mut().expect("non-empty DFS stack").1 += 1;
            if let Some(s) = ss[next] {
                match color[s] {
                    1 => return true,
                    0 => {
                        color[s] = 1;
                        stack.push((s, 0));
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

/// Blocks reachable from `roots` (the entry block, plus any OSR-only
/// region roots), in deterministic order.
fn reachable_blocks(raw: &[RawBlock], roots: &[usize]) -> Vec<usize> {
    let mut seen = vec![false; raw.len()];
    let mut order = Vec::new();
    let mut q = VecDeque::new();
    for &r in roots {
        if r < raw.len() && !seen[r] {
            q.push_back(r);
            seen[r] = true;
        }
    }
    while let Some(b) = q.pop_front() {
        order.push(b);
        for &s in &raw[b].succs {
            if !seen[s] {
                seen[s] = true;
                q.push_back(s);
            }
        }
    }
    order.sort_unstable();
    order
}

/// A set of local slots, a bit each (the definite-assignment analyses'
/// sets: their fixpoints intersect and compare them over and over).
#[derive(Clone, PartialEq, Eq)]
struct SlotBits(Vec<u64>);

impl SlotBits {
    fn empty(width: u32) -> SlotBits {
        SlotBits(vec![0; (width as usize).div_ceil(64)])
    }

    /// Slots `0..n` (of a set `width` wide).
    fn prefix(width: u32, n: u32) -> SlotBits {
        let mut bits = SlotBits::empty(width);
        for s in 0..n.min(width) {
            bits.insert(s);
        }
        bits
    }

    fn insert(&mut self, slot: u32) {
        if let Some(w) = self.0.get_mut(slot as usize / 64) {
            *w |= 1 << (slot % 64);
        }
    }

    fn contains(&self, slot: u32) -> bool {
        self.0
            .get(slot as usize / 64)
            .is_some_and(|w| w & (1 << (slot % 64)) != 0)
    }
}

/// For each of `reachable`'s blocks, the local slots every path from the
/// entry (or from one of `roots`, which assign nothing) has stored on
/// entering it: the greatest fixpoint, from every slot, of the meet over
/// a block's predecessors of what each leaves assigned. The sets are
/// `width` slots wide.
fn assigned_on_entry(
    code: &CodeObject,
    raw: &[RawBlock],
    reachable: &[usize],
    roots: Option<&HashSet<usize>>,
    params: u32,
    full: u32,
    width: u32,
) -> Vec<SlotBits> {
    let mut is_reachable = vec![false; raw.len()];
    for &b in reachable {
        is_reachable[b] = true;
    }
    // Predecessors among reachable blocks.
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); raw.len()];
    for &b in reachable {
        for &s in &raw[b].succs {
            if is_reachable.get(s).copied().unwrap_or(false) {
                preds[s].push(b);
            }
        }
    }
    // What each block stores.
    let stores: Vec<SlotBits> = (0..raw.len())
        .map(|b| {
            let mut bits = SlotBits::empty(width);
            if is_reachable[b] {
                for &ins in &code.instructions[raw[b].start..raw[b].end] {
                    if ins.op == OpCode::StoreFast {
                        bits.insert(ins.arg);
                    }
                }
            }
            bits
        })
        .collect();
    let entry = block_index_at(raw, 0);
    let param_bits = SlotBits::prefix(width, params);
    let mut assigned_in: Vec<SlotBits> = vec![SlotBits::prefix(width, full); raw.len()];
    let mut acc = SlotBits::empty(width);
    loop {
        let mut changed = false;
        for &b in reachable {
            if roots.is_some_and(|r| r.contains(&b)) {
                acc.0.fill(0);
            } else if b == entry {
                acc.0.copy_from_slice(&param_bits.0);
            } else if preds[b].is_empty() {
                // Unreachable-but-listed guard; treat as empty.
                acc.0.fill(0);
            } else {
                for (k, &p) in preds[b].iter().enumerate() {
                    let (pin, pst) = (&assigned_in[p].0, &stores[p].0);
                    for (w, (i, s)) in acc.0.iter_mut().zip(pin.iter().zip(pst)) {
                        *w = if k == 0 { i | s } else { *w & (i | s) };
                    }
                }
            }
            if acc != assigned_in[b] {
                std::mem::swap(&mut assigned_in[b], &mut acc);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    assigned_in
}

/// The width of the slot sets for `code`: its locals, and any slot an
/// instruction names past them.
fn slot_width(code: &CodeObject, n_locals: u32) -> u32 {
    code.instructions
        .iter()
        .filter(|i| {
            matches!(
                i.op,
                OpCode::LoadFast | OpCode::StoreFast | OpCode::DeleteFast
            )
        })
        .map(|i| i.arg + 1)
        .fold(n_locals, u32::max)
}

/// Compute the live-in local set via a definite-assignment must-analysis.
fn compute_livein(
    code: &CodeObject,
    raw: &[RawBlock],
    reachable: &[usize],
    n_locals: u32,
) -> HashSet<u32> {
    let width = slot_width(code, n_locals.max(param_slots(code)));
    let assigned_in = assigned_on_entry(
        code,
        raw,
        reachable,
        None,
        param_slots(code),
        n_locals,
        width,
    );
    // Collect live-in: a load of a slot not definitely assigned yet.
    let mut livein = HashSet::default();
    let mut cur = SlotBits::empty(width);
    for &b in reachable {
        cur.0.copy_from_slice(&assigned_in[b].0);
        for &ins in &code.instructions[raw[b].start..raw[b].end] {
            match ins.op {
                OpCode::LoadFast if !cur.contains(ins.arg) => {
                    livein.insert(ins.arg);
                }
                OpCode::StoreFast => {
                    cur.insert(ins.arg);
                }
                _ => {}
            }
        }
    }
    livein
}

/// The local slots some path from an OSR-only root (`roots`, whose
/// entries assign nothing) may read before writing: what the interpreted
/// code around a region leaves for the region to read.
fn root_livein(
    code: &CodeObject,
    raw: &[RawBlock],
    reachable: &[usize],
    roots: &HashSet<usize>,
) -> Vec<u32> {
    let n_real = code.varnames.len() as u32;
    let width = slot_width(code, n_real);
    let assigned_in = assigned_on_entry(
        code,
        raw,
        reachable,
        Some(roots),
        param_slots(code).min(n_real),
        n_real,
        width,
    );
    let mut live: BTreeSet<u32> = BTreeSet::new();
    let mut cur = SlotBits::empty(width);
    for &b in reachable {
        cur.0.copy_from_slice(&assigned_in[b].0);
        for &ins in &code.instructions[raw[b].start..raw[b].end] {
            match ins.op {
                OpCode::LoadFast | OpCode::DeleteFast if !cur.contains(ins.arg) => {
                    live.insert(ins.arg);
                }
                OpCode::StoreFast => {
                    cur.insert(ins.arg);
                }
                _ => {}
            }
        }
    }
    live.into_iter().filter(|&s| s < n_real).collect()
}

/// The pcs control can reach from the instruction at `pc` (a block
/// boundary's successors; an instruction that ends native control has
/// none).
fn control_succs(code: &CodeObject, pc: usize) -> Vec<usize> {
    let ins = code.instructions[pc];
    match ins.op {
        OpCode::ReturnValue | OpCode::RaiseVarargs | OpCode::Reraise => Vec::new(),
        OpCode::LoadCommonConstant if common_error_constant(ins) => Vec::new(),
        OpCode::JumpForward => vec![forward_target(pc, ins.arg)],
        OpCode::JumpBackward => backward_target(pc, ins.arg).into_iter().collect(),
        OpCode::PopJumpIfFalse
        | OpCode::PopJumpIfTrue
        | OpCode::PopJumpIfNone
        | OpCode::PopJumpIfNotNone
        | OpCode::ForIter => vec![pc + 1, forward_target(pc, ins.arg)],
        _ => vec![pc + 1],
    }
}

/// What a callee marker stands for (RFC 0065 WS5): a burned-in Python
/// function, the erased `len` builtin (lowered to `ListLen`, never a
/// real call), or an erased `math` intrinsic (RFC 0069 WS2, lowered
/// to [`TOp::MathIntrinsic`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkKind {
    Py,
    Len,
    Math(MathFunc),
    /// A `math` intrinsic bound to a global (see
    /// [`ResolvedGlobal::MathGlobal`]); spans like `Len`.
    MathGlobal(MathFunc),
    /// A builtin with typed forms (see [`PureFn`]); spans like `Len`.
    Pure(PureFn),
}

/// A `LOAD_GLOBAL`-resolved Python callee riding the *abstract* stack
/// between its load and its `CALL` (RFC 0059 WS3). The object itself
/// never reaches the native stack — the marker only carries what the
/// `CALL` site and the deopt metadata need.
#[derive(Clone, Copy, PartialEq)]
struct CalleeMark {
    kind: MarkKind,
    token: u32,
    arg_count: u32,
    /// RFC 0069 WS3 — arity minus trailing defaults; call sites
    /// passing `min_args..=arg_count` positionals are admitted.
    min_args: u32,
    is_self: bool,
    ret: Option<JitType>,
    /// RFC 0073 WS1 — the callee is a burned-in class constructor
    /// (see [`ResolvedGlobal::PyFunc::ctor`]).
    ctor: bool,
    /// The erased `LOAD_GLOBAL` pc.
    load_pc: u32,
    /// Interpreter-stack index of the callee object at load time
    /// (emission only; 0 during inference).
    interp_depth: u32,
}

/// RFC 0073 WS1 — per-analysis constructor-provenance state, shared by
/// the inference fixpoint (which populates it) and the emission pass
/// (which reads the converged bindings). Everything here is a
/// *prediction*: the guard snapshot re-resolves the class by name, and
/// the runtime attribute helpers re-validate `(rc_id, attr_version,
/// key-at-index, value lane)` per access — a rebound local or a
/// differently-shaped instance deopts, never misbehaves.
#[derive(Default)]
struct CtorState {
    /// Call pc → `(class global-name index, positional arg lanes)`.
    sites: HashMap<u32, (u32, Vec<JitType>)>,
    /// Local slot → the ctor call pc it was last (textually) bound
    /// from. A non-ctor store to the slot clears the binding.
    locals: HashMap<u32, u32>,
    /// RFC 0073 WS1 (self-body residue) — `(receiver slot, name)` →
    /// the last-known value lane of a same-body attribute store that
    /// trained the *new-key* shape (an `__init__`-style body probed
    /// mid-construction, before its own stores exist).
    stored: HashMap<(u32, String), JitType>,
    /// Receiver slot → the body's first-store name order (the
    /// predicted instance-dict insertion order).
    order: HashMap<u32, Vec<String>>,
    /// RFC 0073 WS1 (element residue) — local slot → the *list local*
    /// whose elements flow into it (a recognized loop target over
    /// that list, or a subscript result bound from it). Sticky for
    /// the whole analysis — first binding wins — mirroring the
    /// slot-keyed live-value probes, which are equally insensitive to
    /// dataflow rebinding. Consulted only when the live probe finds
    /// no value; the exemplar fingerprint re-validates per access.
    /// The list may be one an attribute chain off the local reaches
    /// (`for p in self.parts`).
    elems: HashMap<u32, (u32, Option<u32>)>,
    /// Synthetic seq slot → the source *local* its `GET_ITER`
    /// captured (when the iterable was a direct local load), so the
    /// loop header can bind the loop variable's element provenance.
    iter_src: HashMap<u32, (u32, Option<u32>)>,
    /// Synthetic seq slot → the kind of container the loop steps, when it
    /// isn't a list (the slot then rides the object lane).
    buf_iter: HashMap<u32, BufKind>,
    /// RFC 0073 WS2 — synthetic seq slot → the trained *key lane* of
    /// a dict iterable (`for k in d:`). The loop rides the opaque-
    /// iterator machinery over a materialized `DictKeys` iterator;
    /// this map only tells the header what lane the loop variable
    /// wears (instead of the opaque default `Int`).
    dict_iter: HashMap<u32, JitType>,
    /// RFC 0074 WS3 — seq synthetic slot → the trained element lanes of
    /// a tuple-target loop with a recognized [`PairSrc`] (`d.items()`,
    /// `enumerate(xs)`). Absent entries default to `(Obj, Obj)`; the
    /// step helper re-validates each element's lane at runtime.
    pair_lanes: HashMap<u32, (JitType, JitType)>,
}

impl CtorState {
    /// Record a `STORE_FAST` of `v` into `slot`: a ctor-marked value
    /// binds the slot to its construction site; any other plain value
    /// clears a stale binding.
    fn note_store(&mut self, slot: u32, v: &SE) {
        match v.ctor {
            Some(pc) => {
                self.locals.insert(slot, pc);
            }
            None => {
                self.locals.remove(&slot);
            }
        }
        // Element provenance is sticky (first binding wins) — see
        // the `elems` field doc.
        if let Some(k) = v.elem_of {
            if k != slot {
                self.elems.entry(slot).or_insert((k, None));
            }
        }
    }

    /// RFC 0073 WS1 (element residue) — the list local an
    /// element-derived receiver slot roots at, for the exemplar-probe
    /// fallback.
    fn elem_root(&self, slot: u32, paths: &PathArena) -> Option<(u32, Vec<String>)> {
        let &(root, path) = self.elems.get(&slot)?;
        let mut names = paths.names(path);
        names.push(ELEM_SENTINEL.to_owned());
        Some((root, names))
    }

    /// The attribute-probe fallback (RFC 0073 WS1): resolve `name`
    /// against the post-construction canonical shape of the class
    /// whose burned-in constructor call last bound `slot`. Returns
    /// `(class name, field index, value lane)`; a `lane` of `Unknown`
    /// means the field exists but its source argument hasn't typed
    /// yet (transient — a later fixpoint iteration may resolve it).
    fn field_lane(
        &self,
        code: &CodeObject,
        slot: u32,
        name: &str,
        probes: &mut Probes<'_>,
    ) -> Option<(String, u32, JitType)> {
        let pc = self.locals.get(&slot)?;
        let (name_idx, arg_lanes) = self.sites.get(pc)?;
        let cls = code.names.get(*name_idx as usize)?;
        let (field_idx, src) = (probes.ctor_field)(cls, name)?;
        let lane = match src {
            CtorFieldSrc::Param(j) => arg_lanes.get(j as usize).copied()?,
            CtorFieldSrc::Lane(l) => l,
        };
        Some((cls.to_string(), field_idx, lane))
    }

    /// Record one same-body new-key attribute store on a direct local
    /// receiver: first stores fix the predicted insertion order, and
    /// the lane tracks the latest value.
    fn note_attr_store(&mut self, slot: u32, name: &str, lane: JitType) {
        let names = self.order.entry(slot).or_default();
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
        let cell = self.stored.entry((slot, name.to_owned())).or_insert(lane);
        // Monotone: a transiently-untyped value never erases a lane a
        // later fixpoint iteration already resolved.
        if lane != JitType::Unknown {
            *cell = lane;
        }
    }

    /// The self-body fallback: `(store-order index, value lane)` when
    /// the body itself new-key-stored `name` on the receiver local.
    fn stored_field(&self, slot: u32, name: &str) -> Option<(u32, JitType)> {
        let lane = *self.stored.get(&(slot, name.to_owned()))?;
        let idx = self.order.get(&slot)?.iter().position(|n| n == name)?;
        Some((idx as u32, lane))
    }
}

/// RFC 0069 WS1 — a resolved method riding on its *receiver's* stack
/// entry between the method-form `LOAD_ATTR` and the `CALL`: the
/// receiver's pin stays the native value while the interpreter holds
/// the bound method (plus the self-or-null marker above it).
#[derive(Clone, Copy, PartialEq)]
struct MethodMark {
    token: u32,
    /// Callee arity, `self` included.
    arg_count: u32,
    /// Arity minus trailing defaults, `self` included.
    min_args: u32,
    ret: MethodRet,
    /// The method-form `LOAD_ATTR` pc.
    load_pc: u32,
    /// See [`MethodResolution::native`].
    native: bool,
    /// See [`MethodResolution::elem`].
    elem: bool,
    /// See [`MethodResolution::leaf`].
    leaf: bool,
}

/// RFC 0073 WS3 — a burned-in native `str` method riding on its
/// pinned exact-`str` receiver between the method-form `LOAD_ATTR`
/// and the `CALL` (the [`MethodMark`] discipline, but static: `str`'s
/// method table is immutable, so no embedder token or fingerprint).
#[derive(Clone, Copy, PartialEq)]
struct StrMethodMark {
    method: StrMethod,
    /// The method-form `LOAD_ATTR` pc.
    load_pc: u32,
}

/// One operand-stack entry during analysis, with provenance for the
/// live-in inference (`src` is the slot of an as-yet-untyped load) and
/// an optional callee marker (`ty` is `Unknown` when `callee` is set —
/// the marker is consumed by `CALL`, never by a value op).
///
/// RFC 0065 WS5 adds two more flavours: `recv` marks a pinned-list
/// receiver of an erased `.append` load (the native value stays the
/// pin; the interpreter holds the bound method), and `poison` marks
/// `append`'s `None` result, which exists only on the interpreter
/// stack and may only be consumed by an immediate `POP_TOP`.
#[derive(Clone, Copy)]
struct SE {
    ty: JitType,
    src: Option<u32>,
    /// RFC 0071 WS3 — attribute-path provenance: this `Obj`-lane value
    /// was produced by walking the interned chain from a root local
    /// (an index into the analysis's [`PathArena`]).
    path: Option<u32>,
    callee: Option<CalleeMark>,
    /// `Some(load_pc)` when this is a `.append` receiver (the
    /// `LOAD_ATTR`'s pc, for the method-span deopt metadata).
    recv: Option<u32>,
    /// RFC 0069 WS1 — a pinned receiver carrying a resolved method
    /// (the native value stays the pin; the interpreter holds the
    /// bound method + self-or-null marker).
    method: Option<MethodMark>,
    /// RFC 0069 WS2 — the `math` module (`(name_idx, load_pc)`),
    /// interpreter-stack only, consumable solely by an immediately
    /// following method-form intrinsic load.
    math_mod: Option<(u32, u32)>,
    poison: bool,
    /// RFC 0068 — a `PUSH_NULL` self-or-null marker (`Unbound` on the
    /// interpreter stack, never native), consumed by its `CALL`.
    null: bool,
    /// RFC 0069 WS1 — the `None` constant (interpreter-stack only),
    /// consumable solely by `RETURN_VALUE` (the `return None` shape).
    none_const: bool,
    /// RFC 0071 WS4 — an erased `BUILD_SLICE` result
    /// (`(has_start, has_stop)`; unit step), consumable solely by an
    /// immediately following `BINARY_SUBSCR` on a pinned list. The
    /// present bounds occupy native stack slots below this marker.
    slice: Option<(bool, bool)>,
    /// RFC 0073 WS1 — the value is the fresh instance produced by the
    /// burned-in class-constructor call at this pc (an index into
    /// [`CtorState::sites`]). Plain-value provenance, like `src`: a
    /// `STORE_FAST` of a marked value predicts the destination local's
    /// construction site for the attribute-probe fallback.
    ctor: Option<u32>,
    /// RFC 0073 WS1 (element residue) — the value is an element read
    /// from the list currently in this local slot (a subscript
    /// result). A `STORE_FAST` of a marked value records the
    /// destination local as element-derived for the exemplar-probe
    /// fallback (see [`ELEM_SENTINEL`]).
    elem_of: Option<u32>,
    /// RFC 0073 WS3 — a pinned `str` receiver carrying a burned-in
    /// native method (the [`Self::method`] discipline, statically
    /// resolved).
    str_method: Option<StrMethodMark>,
    /// An object-lane element read from a native accelerator's container
    /// (a `deque` subscript or end operation). Arithmetic combining two
    /// object-lane operands speculates the integer lane when either
    /// carries this hint: each operand is guarded exactly like the
    /// integral-peer case, so a miss resumes at the operation itself.
    num_hint: bool,
    /// The name index of the obj-global the value was loaded from.
    global: Option<u32>,
}

impl SE {
    fn known(ty: JitType) -> SE {
        SE {
            ty,
            src: None,
            path: None,
            callee: None,
            recv: None,
            method: None,
            math_mod: None,
            poison: false,
            null: false,
            none_const: false,
            slice: None,
            ctor: None,
            elem_of: None,
            str_method: None,
            num_hint: false,
            global: None,
        }
    }

    /// `true` when a plain value operation may consume this entry.
    fn is_plain(&self) -> bool {
        self.callee.is_none()
            && self.recv.is_none()
            && self.method.is_none()
            && self.str_method.is_none()
            && self.math_mod.is_none()
            && !self.poison
            && !self.null
            && !self.none_const
            && self.slice.is_none()
    }

    /// `true` when this entry may cross a basic-block boundary
    /// (RFC 0069 WS2): plain values and the marker kinds whose
    /// reconstruction metadata is position-independent. `poison`,
    /// `none_const`, the slice marker, and the math-module marker
    /// never cross (their consumers are required to be adjacent).
    fn boundary_ok(&self) -> bool {
        !self.poison && !self.none_const && self.math_mod.is_none() && self.slice.is_none()
    }
}

/// RFC 0076 WS7 — the verdict for a marker consumed by a value op. A
/// `LOAD_GLOBAL`-born marker — a burned callee (a Python function, a
/// class, `len`) or the math module — *demotes*: the retry re-plans
/// the frame with that name's loads riding identity-guarded object
/// pins (`PushGlobalObj`), so the value is plain and its uses
/// (including a `CALL` through the opaque-call lane) admit. Every
/// other marker kind (bound-method receivers, poison, null, slice,
/// `None`) keeps the static verdict — their reconstruction metadata
/// has no object-pin equivalent.
fn escape_verdict(code: &CodeObject, vs: &[&SE], what: &'static str) -> JitVerdict {
    for v in vs {
        if v.is_plain() {
            continue;
        }
        if let Some((name_idx, _)) = v.math_mod {
            return JitVerdict::CalleeEscapes(name_idx);
        }
        let Some(mark) = v.callee else { continue };
        if let Some(load) = code.instructions.get(mark.load_pc as usize) {
            if matches!(load.op, OpCode::LoadGlobal) {
                return JitVerdict::CalleeEscapes(load.arg);
            }
        }
    }
    JitVerdict::UnsupportedOpcode(what)
}

/// RFC 0073 WS5 — the keyword names of a recognized `CALL_KW` site.
/// The plan scan admitted only a non-empty all-`Str` tuple constant.
fn kw_call_names(code: &CodeObject, cidx: u32) -> Vec<&str> {
    let Some(Constant::Tuple(items)) = code.constants.get(cidx as usize) else {
        unreachable!("plan scan admits only tuple constants");
    };
    items
        .iter()
        .map(|c| match c {
            Constant::Str(s) => s.as_str(),
            _ => unreachable!("plan scan admits only str tuples"),
        })
        .collect()
}

/// An argument of a call (see [`Probes::call_ret`]): its lane, and for an
/// object the local it comes from and the attributes (or the item, see
/// [`ELEM_SENTINEL`]) that lead to it.
#[derive(Clone, Debug)]
pub struct CallArg {
    pub lane: JitType,
    pub from: Option<(u32, Vec<String>)>,
}

/// What a call of `mark`'s callee at `pc` passing `args` (each its lane,
/// source and path) returns, when its body runs in line there (see
/// [`Probes::call_ret`]).
fn in_line_ret(
    mark: &CalleeMark,
    pc: u32,
    args: &[(JitType, Option<u32>, Option<u32>)],
    ctor: &CtorState,
    probes: &mut Probes<'_>,
) -> Option<JitType> {
    if mark.kind != MarkKind::Py || mark.ctor || mark.is_self || args.is_empty() {
        return None;
    }
    let args: Vec<CallArg> = args
        .iter()
        .map(|&(lane, src, path)| {
            let from = match lane {
                JitType::Int | JitType::Float | JitType::Bool => None,
                JitType::Obj => {
                    let (slot, path) = obj_recv_ref(lane, src, path, probes.paths)?;
                    // (A loop's variable stands for an item of its list,
                    // which it may not be bound to yet.)
                    let item = path
                        .is_none()
                        .then(|| ctor.elem_root(slot, probes.paths))
                        .flatten();
                    Some(item.unwrap_or_else(|| (slot, probes.paths.names(path))))
                }
                _ => return None,
            };
            Some(CallArg { lane, from })
        })
        .collect::<Option<_>>()?;
    (probes.call_ret)(mark.token, pc, &args)
}

/// RFC 0073 WS5 — resolve a `CALL_KW` site's keyword permutation
/// against the burned callee: keyword value `j` binds parameter slot
/// `(perm >> 4j) & 0xF` (tier-1's `CallPyKwNames` packing). The filled
/// set — the positional prefix plus the keyword slots — must reach
/// every parameter without a default; a defaulted parameter it skips
/// (`f(x, c=1)` over `def f(a, b=0, c=0)`) is a *gap* the call helper
/// fills from the callee's current defaults, so the marshaled call is
/// a positional prefix of `k` slots through `wpjit_call_py`, whose
/// trailing-defaults window binds any remaining tail. Returns
/// `(perm, k, gap mask)`.
fn resolve_kw_perm(
    mark: &CalleeMark,
    names: &[&str],
    argc: usize,
    kw_slot: &mut dyn FnMut(u32, &str) -> Option<u32>,
) -> Result<(u32, usize, u32), JitVerdict> {
    if mark.kind != MarkKind::Py || mark.ctor {
        return Err(JitVerdict::UnsupportedOpcode("CALL_KW (callee kind)"));
    }
    let k = argc + names.len();
    // `arg_count <= 16` keeps every slot in one 4-bit nibble (and the
    // covered-set shifts in range); the plan scan bounded `kwc <= 8`.
    if k > 16 || mark.arg_count > 16 {
        return Err(JitVerdict::UnsupportedOpcode("CALL_KW (arity)"));
    }
    let mut covered: u32 = (1u32 << argc) - 1;
    let mut perm: u32 = 0;
    for (j, name) in names.iter().enumerate() {
        let Some(slot) = kw_slot(mark.token, name) else {
            return Err(JitVerdict::UnsupportedOpcode("CALL_KW (keyword)"));
        };
        if slot >= mark.arg_count || covered & (1 << slot) != 0 {
            return Err(JitVerdict::UnsupportedOpcode("CALL_KW (keyword)"));
        }
        perm |= slot << (4 * j);
        covered |= 1 << slot;
    }
    // The highest filled slot bounds the marshaled prefix; the slots
    // it skips must all have defaults.
    let k = (32 - covered.leading_zeros()) as usize;
    let gaps = ((1u32 << k) - 1) & !covered;
    if gaps & ((1u32 << mark.min_args.min(16)) - 1) != 0 {
        return Err(JitVerdict::UnsupportedOpcode("CALL_KW (keyword gap)"));
    }
    // The uncovered tail binds trailing defaults, exactly like the
    // positional defaults window (RFC 0069 WS3 / RFC 0073 WS5).
    if k < mark.min_args as usize || k > mark.arg_count as usize {
        return Err(JitVerdict::UnsupportedOpcode("CALL (arity)"));
    }
    Ok((perm, k, gaps))
}

/// Map a representable [`Constant`] to its lane, or `None`.
/// CPython 3.14 folds `x[a:b]` with constant bounds into `LOAD_CONST
/// slice(a, b, None)` + `BINARY_OP NB_SUBSCR`. Returns the erased
/// marker shape `(has_start, has_stop)` when the constant is such a
/// unit-step slice with `int`/`None` bounds, plus the bounds
/// themselves.
fn const_slice_shape(c: &Constant) -> Option<(Option<i64>, Option<i64>)> {
    let Constant::Slice(parts) = c else {
        return None;
    };
    let (start, stop, step) = &**parts;
    if !matches!(step, Constant::None) {
        return None;
    }
    let bound = |b: &Constant| -> Option<Option<i64>> {
        match b {
            Constant::None => Some(None),
            Constant::Int(v) => Some(Some(*v)),
            _ => None,
        }
    };
    Some((bound(start)?, bound(stop)?))
}

fn const_type(c: &Constant) -> Option<JitType> {
    match c {
        Constant::Int(_) => Some(JitType::Int),
        Constant::Bool(_) => Some(JitType::Bool),
        Constant::Float(_) => Some(JitType::Float),
        // RFC 0073 WS2 — exact-`str` constants ride the pinned `Str`
        // lane through the memoizing `wpjit_const_str` helper
        // (surrogate-bearing literals are `Constant::WStr` and stay
        // out).
        Constant::Str(_) => Some(JitType::Str),
        _ => None,
    }
}

/// The widest boundary stack the analyzer carries across a block edge
/// (RFC 0069 WS2). Deopt spill buffers grow with it; no real
/// predicate/ternary shape comes close to the cap.
const MAX_BOUNDARY_STACK: usize = 8;

/// Validate a stack about to cross a block boundary and hand it to
/// the caller for the successor merge.
fn boundary_stack(stack: Vec<SE>) -> Result<Vec<SE>, JitVerdict> {
    if stack.len() > MAX_BOUNDARY_STACK {
        return Err(JitVerdict::NonEmptyBoundaryStack);
    }
    if !stack.iter().all(SE::boundary_ok) {
        return Err(JitVerdict::NonEmptyBoundaryStack);
    }
    Ok(stack)
}

/// Infer/validate one block during the fixpoint, starting from its
/// merged entry stack. Mutates `local_types` (setting `changed` when
/// it grows), bails on hard errors, and returns the per-successor
/// boundary stacks. Transient `Unknown` operands are tolerated — a
/// later iteration may resolve them.
#[allow(clippy::too_many_arguments)]
fn infer_block(
    code: &CodeObject,
    b: &RawBlock,
    plan: &Plan,
    entry: Vec<SE>,
    local_types: &mut [Option<JitType>],
    ret: &mut RetInfo,
    changed: &mut bool,
    probes: &mut Probes<'_>,
    ctor: &mut CtorState,
) -> Result<Vec<(usize, Vec<SE>)>, JitVerdict> {
    // A cold exit: the entry stack spills as-is (plain values only).
    if plan.cold.contains(&b.start) {
        if entry
            .iter()
            .any(|v| !v.is_plain() || !v.ty.is_representable())
        {
            FAIL_PC.with(|c| c.set(Some(b.start)));
            return Err(JitVerdict::TypeUnknown);
        }
        return Ok(Vec::new());
    }
    let mut stack: Vec<SE> = entry;
    for i in b.start..(b.end - 1) {
        step_abstract(
            code,
            i,
            &mut stack,
            plan,
            local_types,
            ret.final_lane(),
            changed,
            probes,
            ctor,
        )
        .inspect_err(|e| {
            FAIL_PC.with(|c| c.set(Some(i)));
            if std::env::var_os("WEAVEPY_JIT_TRACE_PC").is_some() {
                eprintln!(
                    "jit infer fail {:?} pc {} {:?}: {:?}",
                    code.name, i, code.instructions[i].op, e
                );
            }
        })?;
    }
    // Terminator stack-shape validation + successor boundary stacks.
    let last = b.end - 1;
    let ins = code.instructions[last];
    chars_to_strs(&mut stack, no_chars_after(code, last));
    let outs = match ins.op {
        OpCode::ReturnValue => {
            let v = *stack.last().ok_or(JitVerdict::StackUnderflow)?;
            if v.none_const {
                // RFC 0069 WS1 — `return None` (incl. the implicit
                // function-tail return).
                if !ret.saw_none {
                    ret.saw_none = true;
                    *changed = true;
                }
            } else {
                if !v.is_plain() {
                    return Err(escape_verdict(code, &[&v], "CALL (callee escapes)"));
                }
                if !ret.saw_scalar {
                    ret.saw_scalar = true;
                    *changed = true;
                }
                merge_ret_lane(&mut ret.lane, v.ty, changed);
            }
            Vec::new()
        }
        OpCode::RaiseVarargs | OpCode::LoadCommonConstant
            if ins.op == OpCode::RaiseVarargs || common_error_constant(ins) =>
        {
            if ins.op == OpCode::RaiseVarargs {
                if ins.arg > 2 {
                    return Err(JitVerdict::UnsupportedOpcode("RAISE_VARARGS (arity)"));
                }
                if stack.len() < ins.arg as usize {
                    return Err(JitVerdict::StackUnderflow);
                }
            }
            // No operand is consumed before the interpreter resumes. A top
            // None (raise None, or raise exc from None) can be materialized;
            // deeper None markers retain the existing interpreted path.
            for (index, value) in stack.iter().enumerate() {
                if value.none_const && index + 1 == stack.len() {
                    continue;
                }
                if !value.is_plain() {
                    return Err(escape_verdict(code, &[value], "error exit (operand shape)"));
                }
            }
            Vec::new()
        }
        OpCode::JumpForward | OpCode::JumpBackward => {
            vec![(b.succs[0], boundary_stack(stack)?)]
        }
        // A rewritten range/list header operates purely on its
        // synthetic slots; the operand stack must be empty (the
        // interpreter holds only the erased iterator there) — except
        // an inlined-comprehension header (RFC 0073 WS1), whose
        // accumulator (and any surrounding expression stack) rides
        // the boundary into both successors.
        OpCode::ForIter => {
            if !stack.is_empty() {
                if !plan.in_comp(last) {
                    return Err(JitVerdict::NonEmptyBoundaryStack);
                }
                // RFC 0073 WS1 — a comprehension boundary stack must
                // be all plain values: an erased-callee marker under
                // the loop occupies *two* interpreter slots, which the
                // recorded depths deliberately do not model (the
                // wrapping shapes are unburnable globals today anyway).
                if !stack.iter().all(SE::is_plain) {
                    return Err(JitVerdict::NonEmptyBoundaryStack);
                }
            }
            // RFC 0071 WS4 — a list loop's variable wears the seq
            // slot's element lane (the seq slot is typed by the
            // dominating `GET_ITER`; until the fixpoint reaches it,
            // contribute nothing). An *opaque* iterator (seq slot on
            // the object lane) yields `Int` elements in v1 — the step
            // helper re-validates each element and a lane surprise
            // deopts with the element preserved; a body that needs a
            // different lane conflicts here and stays interpreted.
            if let Some(ad) = plan.adapters.get(&last) {
                if let Some(count) = ad.count_slot {
                    set_local(local_types, count, JitType::Int, changed)?;
                }
                for k in 0..ad.kind.lists() {
                    let slot = AdapterKind::list_slot(ad.seq_slot, k);
                    let Some(lane) = local_types.get(slot as usize).copied().flatten() else {
                        continue;
                    };
                    let var = ad.var_slots[k as usize];
                    let elem = ctor
                        .buf_iter
                        .get(&slot)
                        .map(|&kind| plan.step_lane(kind, var))
                        .or_else(|| lane.elem_lane())
                        .ok_or(JitVerdict::CalleeEscapes(ad.name))?;
                    if elem == JitType::Obj {
                        if let Some(&src) = ctor.iter_src.get(&slot) {
                            if src.0 != var {
                                ctor.elems.entry(var).or_insert(src);
                            }
                        }
                    }
                    set_local(local_types, var, elem, changed)?;
                }
            }
            if let Some(&(seq_slot, _idx, var)) = plan.iter_headers.get(&last) {
                if let Some(lane) = local_types.get(seq_slot as usize).copied().flatten() {
                    if let Some(&var2) = plan.pair_headers.get(&last) {
                        // RFC 0074 WS3 — a tuple-target loop: the
                        // variables wear the trained pair lanes when a
                        // recognized source provided them, the object
                        // lane otherwise (the step helper unpacks and
                        // re-validates each element; a malformed
                        // element or lane surprise deopts at the
                        // erased `UNPACK_SEQUENCE`).
                        // Without a trained source, a variable already
                        // on a scalar lane (an index reused from a
                        // `while` counter, say) keeps it: the step
                        // helper validates each unpacked element
                        // against it and deopts on a surprise.
                        let settled = |slot: u32| match local_types.get(slot as usize) {
                            Some(Some(t @ (JitType::Int | JitType::Float))) => *t,
                            _ => JitType::Obj,
                        };
                        let (e1, e2) = ctor
                            .pair_lanes
                            .get(&seq_slot)
                            .copied()
                            .unwrap_or_else(|| (settled(var), settled(var2)));
                        set_local(local_types, var, e1, changed)?;
                        set_local(local_types, var2, e2, changed)?;
                    } else if let Some(&kind) = ctor.buf_iter.get(&seq_slot) {
                        set_local(local_types, var, plan.step_lane(kind, var), changed)?;
                    } else if lane == JitType::Obj {
                        // RFC 0073 WS2 — a dict-keys loop's variable
                        // wears the trained key lane; other opaque
                        // iterators yield `Int` elements in v1.
                        let elem = ctor
                            .dict_iter
                            .get(&seq_slot)
                            .copied()
                            .unwrap_or(JitType::Int);
                        set_local(local_types, var, elem, changed)?;
                    } else {
                        let elem = lane.elem_lane().ok_or(JitVerdict::UnsupportedOpcode(
                            "FOR_ITER (unsupported iterable)",
                        ))?;
                        // RFC 0073 WS1 (element residue) — an object-
                        // lane loop variable over a list *local*: bind
                        // its element provenance for the exemplar-
                        // probe fallback.
                        if elem == JitType::Obj {
                            if let Some(&src) = ctor.iter_src.get(&seq_slot) {
                                if src.0 != var {
                                    ctor.elems.entry(var).or_insert(src);
                                }
                            }
                        }
                        set_local(local_types, var, elem, changed)?;
                    }
                }
            }
            let out = boundary_stack(stack)?;
            vec![(b.succs[0], out.clone()), (b.succs[1], out)]
        }
        OpCode::PopJumpIfFalse | OpCode::PopJumpIfTrue => {
            let c = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !c.is_plain() {
                return Err(escape_verdict(code, &[&c], "CALL (callee escapes)"));
            }
            // RFC 0061/0065 WS5 — a pinned value's truth (list length,
            // instance `__bool__`) is not expressible on the pin-index
            // machine value.
            if c.ty.is_pinned() {
                return Err(JitVerdict::UnsupportedOpcode("truth test on pinned value"));
            }
            if !c.ty.is_representable() && c.src.is_none() {
                return Err(JitVerdict::TypeUnknown);
            }
            let out = boundary_stack(stack)?;
            vec![(b.succs[0], out.clone()), (b.succs[1], out)]
        }
        // CPython 3.14's flowgraph fuses `LOAD_CONST None; IS_OP;
        // POP_JUMP_IF_*` into `POP_JUMP_IF_[NOT_]NONE`: the same
        // nullable object-lane fence as `IS_OP` (RFC 0070 WS1),
        // consumed directly by the branch.
        OpCode::PopJumpIfNone | OpCode::PopJumpIfNotNone => {
            let c = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !c.is_plain() {
                return Err(escape_verdict(code, &[&c], "CALL (callee escapes)"));
            }
            match c.ty {
                JitType::Obj => {}
                JitType::Unknown => {
                    if let Some(slot) = c.src {
                        set_local(local_types, slot, JitType::Obj, changed)?;
                    }
                }
                _ => return Err(JitVerdict::UnsupportedOpcode("IS_OP operand lane")),
            }
            let out = boundary_stack(stack)?;
            vec![(b.succs[0], out.clone()), (b.succs[1], out)]
        }
        // RFC 0070 WS2 — a yield is an unconditional deopt-shaped
        // exit re-executing `YIELD_VALUE` in the interpreter: the
        // yielded value must exist on the *native* stack for the
        // spill (a `None` constant materializes through `PushNone`
        // at emission). RFC 0071 WS5 — the continuation block flows
        // as a dataflow successor: the yielded value replaced by the
        // sent value on the *object* lane (a resume entry provides
        // it; `next()`'s `None` rides as `-1`).
        OpCode::YieldValue => {
            if !code.is_generator {
                return Err(JitVerdict::UnsupportedOpcode(
                    "YIELD_VALUE (non-generator shape)",
                ));
            }
            let v = *stack.last().ok_or(JitVerdict::StackUnderflow)?;
            if !v.none_const {
                if !v.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "YIELD_VALUE (marker operand)",
                    ));
                }
                if !v.ty.is_representable() && v.src.is_none() {
                    return Err(JitVerdict::TypeUnknown);
                }
            }
            match b.succs.first() {
                Some(&succ) => {
                    stack.pop();
                    stack.push(SE::known(JitType::Obj));
                    vec![(succ, boundary_stack(stack)?)]
                }
                None => Vec::new(),
            }
        }
        // Fall-through terminator: the remaining stack flows to the
        // lone successor.
        _ => {
            step_abstract(
                code,
                last,
                &mut stack,
                plan,
                local_types,
                ret.final_lane(),
                changed,
                probes,
                ctor,
            )?;
            chars_to_strs(&mut stack, usize::MAX);
            vec![(b.succs[0], boundary_stack(stack)?)]
        }
    };
    Ok(outs)
}

/// Merge one `return` site's lane into the function-wide return lane
/// (RFC 0059 WS3). Two *concrete* conflicting lanes poison the lane to
/// `Unknown` (sticky — the function still compiles, but `CallPy` sites
/// targeting it bail). An `Unknown` return value contributes nothing:
/// either a later iteration types it, or emission bails on the
/// untypable value anyway.
fn merge_ret_lane(ret_lane: &mut Option<JitType>, ty: JitType, changed: &mut bool) {
    if !ty.is_representable() {
        return;
    }
    match *ret_lane {
        None => {
            *ret_lane = Some(ty);
            *changed = true;
        }
        Some(existing) if existing == ty || existing == JitType::Unknown => {}
        Some(_) => {
            *ret_lane = Some(JitType::Unknown);
            *changed = true;
        }
    }
}

/// RFC 0065 WS5 — the `STORE_ATTR` grading (the scalar attribute
/// write on a pinned instance receiver), split out of the arm so the
/// RFC 0074 WS4 generic fallback can convert its structural failures
/// without duplicating the pop/marker validation.
#[allow(clippy::too_many_arguments)]
fn infer_store_attr(
    code: &CodeObject,
    name: &str,
    recv: SE,
    val: SE,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
    probes: &mut Probes<'_>,
    ctor: &mut CtorState,
) -> Result<(), JitVerdict> {
    let Some((slot, path)) = obj_recv_ref(recv.ty, recv.src, recv.path, probes.paths) else {
        if !recv.ty.is_representable() {
            // Transient — a later iteration may type it.
            return Ok(());
        }
        return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR receiver"));
    };
    let names = probes.paths.names(path);
    let lane = match (probes.attr)(slot, &names, name, true) {
        Some(l) => l,
        // RFC 0073 WS1 — the receiver residue, store form: no
        // live value to probe, but the local is bound from a
        // burned-in constructor call. The class's canonical
        // shape gives the site's lane.
        None => match if path.is_none() {
            ctor.field_lane(code, slot, name, probes)
        } else {
            None
        } {
            Some((_, _, l)) => l,
            None => return Err(JitVerdict::ProbeMiss("STORE_ATTR shape")),
        },
    };
    // RFC 0071 WS6 is read-only: `str`/`bytes`-lane attribute
    // *stores* stay interpreted.
    if matches!(lane, JitType::Str | JitType::Bytes) {
        return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR (value lane)"));
    }
    if path.is_none() {
        set_local(local_types, slot, JitType::Obj, changed)?;
    }
    // RFC 0071 WS2 — an `Unknown` store lane is the *new-key*
    // shape (the constructor pattern): the attribute doesn't
    // exist yet, so the stored value's own lane defines the
    // site. Any marshalable lane is admissible.
    if lane == JitType::Unknown {
        if !val.none_const
            && val.ty.is_representable()
            && val.ty.is_pinned()
            && val.ty != JitType::Obj
        {
            return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR (value lane)"));
        }
        // RFC 0073 WS1 — the self-body residue: a new-key
        // store on a direct local receiver predicts the
        // instance-dict insertion order and the field's lane
        // for same-body loads (an `__init__` compiled at
        // entry probes a still-empty instance).
        if path.is_none() {
            let vlane = if val.none_const {
                JitType::Obj
            } else if val.ty.is_representable() {
                val.ty
            } else {
                val.src
                    .and_then(|vs| local_types.get(vs as usize).copied().flatten())
                    .unwrap_or(JitType::Unknown)
            };
            ctor.note_attr_store(slot, name, vlane);
        }
    } else if val.none_const {
        if lane != JitType::Obj {
            return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR (value lane)"));
        }
    } else if val.ty.is_representable() {
        if val.ty != lane {
            return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR (value lane)"));
        }
    } else if let Some(vs) = val.src {
        set_local(local_types, vs, lane, changed)?;
    }
    Ok(())
}

/// RFC 0074 WS2/WS4 — whether a failed attribute grading may fall
/// back to the eager generic lane ([`TOp::DynAttrGet`]/
/// [`TOp::DynAttrSet`]): the receiver must be a plain value on a
/// concrete *pinned* lane (the pin is what the runtime helper
/// resolves), and the failure must be structural
/// (`UnsupportedOpcode`) or an environmental probe miss — transient
/// typing gaps (`TypeUnknown`, `NonUniformLocal`, …) keep their
/// original retry/reject semantics — with container training: an
/// *untyped* direct-local
/// receiver whose live value probes as a pinned container (a dict —
/// `d.items()` — or a list) picks up that lane and takes the generic
/// fallback too. Without this the attribute failure aborts the pass
/// before the container's own consumer (a `GET_ITER`, a subscript)
/// ever gets to train the slot — the classic `for k, v in d.items():`
/// chicken-and-egg. Training happens only on the fallback path, so
/// shapes the fixpoint types by itself never pick up extra guards.
fn dyn_attr_fallback(
    recv: &SE,
    v: &JitVerdict,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
    probes: &mut Probes<'_>,
) -> Result<bool, JitVerdict> {
    if !recv.is_plain()
        || !matches!(
            v,
            JitVerdict::UnsupportedOpcode(_) | JitVerdict::ProbeMiss(_)
        )
    {
        return Ok(false);
    }
    if recv.ty.is_pinned() {
        return Ok(true);
    }
    if !recv.ty.is_representable() {
        if let Some(s) = recv.src {
            if (probes.dict)(s).is_some() {
                set_local(local_types, s, JitType::Dict, changed)?;
                return Ok(true);
            }
            if let Some(l) = (probes.list)(s).and_then(JitType::list_of) {
                set_local(local_types, s, l, changed)?;
                return Ok(true);
            }
            // RFC 0076 WS8 — the probe-miss residue: the slot holds a
            // live value the shape grading couldn't specialize (a
            // shadowed slot, a version-tag miss on a long-lived
            // instance, a non-instance receiver). It rides the object
            // lane and the generic helper. An *unbound* slot falls
            // through — the miss stays retriable so a later training
            // point can still specialize.
            if (probes.obj)(s) {
                set_local(local_types, s, JitType::Obj, changed)?;
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Abstract-execute one non-terminator instruction, updating the type
/// stack and (via inference) `local_types`.
#[allow(clippy::too_many_arguments)]
fn step_abstract(
    code: &CodeObject,
    i: usize,
    stack: &mut Vec<SE>,
    plan: &Plan,
    local_types: &mut [Option<JitType>],
    ret_lane: Option<JitType>,
    changed: &mut bool,
    probes: &mut Probes<'_>,
    ctor: &mut CtorState,
) -> Result<(), JitVerdict> {
    let ins = code.instructions[i];
    // RFC 0058 WS4 — rewritten range-loop pcs.
    if plan.nop.contains(&i) {
        return Ok(());
    }
    if let Some(top) = stack.last_mut() {
        if let (JitType::Char, Some(method)) = (top.ty, char_test(code, i)) {
            *top = SE::known(char_test_lane(method));
            return Ok(());
        }
        // (The call of such a method, done with its load.)
        let done = i > 0 && top.is_plain();
        if done && char_test(code, i - 1).is_some_and(|m| char_test_lane(m) == top.ty) {
            return Ok(());
        }
    }
    let n = plan.no_char_operands(ins, stack.iter().rev().map(|v| v.callee));
    chars_to_strs(stack, n);
    if plan.frame_readers.contains(&i) {
        return Err(JitVerdict::UnsupportedOpcode(
            "LOAD_GLOBAL (frame-reading builtin)",
        ));
    }
    if let Some(&(pops, cur, stop)) = plan.calls.get(&i) {
        for _ in 0..pops {
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if v.ty.is_representable() {
                if !v.ty.is_integral() {
                    return Err(JitVerdict::TypeUnknown);
                }
            } else if let Some(slot) = v.src {
                // A live-in feeding a range bound must be an int.
                set_local(local_types, slot, JitType::Int, changed)?;
            }
        }
        set_local(local_types, cur, JitType::Int, changed)?;
        set_local(local_types, stop, JitType::Int, changed)?;
        if pops == 3 {
            set_local(local_types, stop + 1, JitType::Int, changed)?;
        }
        return Ok(());
    }
    if let Some(&(pops, _)) = plan.list_range.get(&i) {
        for _ in 0..pops {
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if v.ty.is_representable() {
                if !v.ty.is_integral() {
                    return Err(JitVerdict::TypeUnknown);
                }
            } else if let Some(slot) = v.src {
                // A live-in feeding a range bound must be an int.
                set_local(local_types, slot, JitType::Int, changed)?;
            }
        }
        stack.push(SE::known(JitType::ListInt));
        return Ok(());
    }
    if let Some(&var) = plan.fused_store.get(&i) {
        // Performed by the `ForRange` terminator; no stack effect here.
        set_local(local_types, var, JitType::Int, changed)?;
        return Ok(());
    }
    if let Some(&(at, _, ty)) = plan.table_store.get(&i) {
        set_local(local_types, at, JitType::Int, changed)?;
        set_local(local_types, ins.arg, ty, changed)?;
        return Ok(());
    }
    if let Some(&(cur, stop, _)) = plan.table_iter.get(&i) {
        set_local(local_types, cur, JitType::Int, changed)?;
        set_local(local_types, stop, JitType::Int, changed)?;
        return Ok(());
    }
    // RFC 0071 WS4 — performed by the `ForList` terminator; the
    // variable's lane comes from the header's element lane (typed at
    // the `FOR_ITER` inference), not here.
    if plan.fused_store_iter.contains_key(&i) {
        return Ok(());
    }
    match ins.op {
        OpCode::Nop | OpCode::Resume | OpCode::NotTaken => {}
        // RFC 0076 WS6 — cell-array setup is a no-op in the VM (cells
        // are prebuilt at frame creation; `MAKE_CELL` is a bounds
        // check, `COPY_FREE_VARS` does nothing), so both admit as
        // nops. `LOAD_CLOSURE`/`MAKE_FUNCTION` still reject, so a
        // closure-*defining* body only compiles once its function
        // construction does. A `MAKE_CELL` past the prologue is a
        // PEP 709 comprehension minting a fresh cell (RFC 0077 WS9):
        // that one does real work, so it rejects.
        OpCode::MakeCell
            if code.instructions[..i]
                .iter()
                .any(|x| x.op == OpCode::Resume) =>
        {
            return Err(JitVerdict::UnsupportedOpcode(
                "MAKE_CELL (comprehension cell)",
            ));
        }
        OpCode::MakeCell | OpCode::CopyFreeVars => {}
        // RFC 0071 WS4 — a recognized list-loop `GET_ITER`: pop the
        // iterable (it must be, or probe as, a pinned list) into the
        // seq synthetic slot and type the index slot. Anything
        // non-list disqualifies the frame here.
        OpCode::GetIter => {
            let &(seq_slot, idx_slot) = plan
                .get_iter
                .get(&i)
                .ok_or(JitVerdict::UnsupportedOpcode("GET_ITER (unplanned)"))?;
            if let Some(ad) = plan.adapters.get(&plan.header_after(i)) {
                for k in (0..ad.kind.lists()).rev() {
                    let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                    let other = JitVerdict::CalleeEscapes(ad.name);
                    if !v.is_plain() {
                        return Err(other);
                    }
                    let slot = AdapterKind::list_slot(seq_slot, k);
                    if let Some(kind) = steppable(code, &v, probes) {
                        settle_buf(&v, kind, local_types, changed)?;
                        set_local(local_types, slot, JitType::Obj, changed)?;
                        ctor.buf_iter.insert(slot, kind);
                        continue;
                    }
                    if v.ty.is_representable() && !v.ty.is_list() {
                        return Err(other);
                    }
                    let lane = if v.ty.is_list() {
                        v.ty
                    } else {
                        let elem = match resolve_list_container(&v, local_types, changed, probes) {
                            Ok(elem) => elem,
                            Err(_) => return Err(other),
                        };
                        let Some(elem) = elem else {
                            // A local that holds something else, or one a
                            // later iteration may type.
                            if v.src.is_some_and(|s| (probes.obj)(s)) {
                                return Err(other);
                            }
                            continue;
                        };
                        JitType::list_of(elem).ok_or(other)?
                    };
                    if let Some(src) = list_source(&v, probes.paths) {
                        ctor.iter_src.entry(slot).or_insert(src);
                    }
                    set_local(local_types, slot, lane, changed)?;
                }
                set_local(local_types, idx_slot, JitType::Int, changed)?;
                return Ok(());
            }
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !v.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("GET_ITER (marker operand)"));
            }
            // RFC 0074 WS3 — a tuple-target loop's capture always
            // takes the generic materializing path (the runtime
            // capture builds `iter(x)` through the interpreter core
            // for *any* pinned iterable — dict views, `enumerate`/
            // `zip` objects, lists of pairs): the seq slot rides Obj
            // and the idx slot stays unused. An untyped operand local
            // still picks up its probed container lane so entry
            // guards stay sound.
            if plan.pair_headers.contains_key(&plan.header_after(i)) {
                if !v.ty.is_representable() {
                    if let Some(s) = v.src {
                        if let Some(elem) = (probes.list)(s) {
                            if let Some(l) = JitType::list_of(elem) {
                                set_local(local_types, s, l, changed)?;
                            }
                        } else if (probes.dict)(s).is_some() {
                            set_local(local_types, s, JitType::Dict, changed)?;
                        } else if (probes.param)(s) == Some(JitType::Obj) {
                            set_local(local_types, s, JitType::Obj, changed)?;
                        }
                    }
                }
                // RFC 0074 WS3 — a recognized pair source trains the
                // element lanes from the live container probes (and
                // entry-guards the container local); the step helper
                // re-validates per element, so this is a prediction.
                if let Some(&src) = plan.pair_src.get(&i) {
                    match src {
                        PairSrc::DictItems(s) => {
                            if let Some((k, val)) = (probes.dict)(s) {
                                set_local(local_types, s, JitType::Dict, changed)?;
                                let k = if matches!(k, JitType::Int | JitType::Str) {
                                    k
                                } else {
                                    JitType::Obj
                                };
                                let val = if matches!(val, JitType::Int | JitType::Float) {
                                    val
                                } else {
                                    JitType::Obj
                                };
                                ctor.pair_lanes.insert(seq_slot, (k, val));
                            }
                        }
                        PairSrc::Enumerate(s) => {
                            if let Some(elem) = (probes.list)(s) {
                                if let Some(l) = JitType::list_of(elem) {
                                    set_local(local_types, s, l, changed)?;
                                    let elem = if matches!(elem, JitType::Int | JitType::Float) {
                                        elem
                                    } else {
                                        JitType::Obj
                                    };
                                    ctor.pair_lanes.insert(seq_slot, (JitType::Int, elem));
                                }
                            } else {
                                // Retry with observed parameter lanes if the
                                // unseeded pass has no source information.
                                // Exact bytes always yield ints. The pair
                                // helper still validates each consumed value
                                // before storing it in an unboxed local.
                                let source = match local_types.get(s as usize) {
                                    Some(Some(source)) => *source,
                                    _ => {
                                        // Any other live iterable (a list of
                                        // lists, say) rides the object lane.
                                        let lane = (probes.param)(s)
                                            .or_else(|| (probes.obj)(s).then_some(JitType::Obj))
                                            .ok_or(JitVerdict::TypeUnknown)?;
                                        if lane == JitType::Obj {
                                            set_local(local_types, s, lane, changed)?;
                                        }
                                        lane
                                    }
                                };
                                let elem = if source == JitType::Bytes {
                                    set_local(local_types, s, JitType::Bytes, changed)?;
                                    JitType::Int
                                } else {
                                    JitType::Obj
                                };
                                ctor.pair_lanes.insert(seq_slot, (JitType::Int, elem));
                            }
                        }
                        PairSrc::Local(s) => {
                            if let Some(lanes) = (probes.pairs)(s) {
                                ctor.pair_lanes.insert(seq_slot, lanes);
                            }
                        }
                    }
                }
                set_local(local_types, seq_slot, JitType::Obj, changed)?;
                return Ok(());
            }
            // A buffer, or a tuple of numbers: stepped by an index, as a
            // list is.
            if let Some(kind) = steppable(code, &v, probes) {
                settle_buf(&v, kind, local_types, changed)?;
                set_local(local_types, seq_slot, JitType::Obj, changed)?;
                set_local(local_types, idx_slot, JitType::Int, changed)?;
                ctor.buf_iter.insert(seq_slot, kind);
                return Ok(());
            }
            // RFC 0071 WS4 — an object-lane iterable takes the
            // *opaque-iterator* path: the seq slot wears `Obj` (the
            // runtime capture verifies `iter(x) is x` and deopts
            // otherwise) and the idx slot stays unused.
            if v.ty == JitType::Obj {
                set_local(local_types, seq_slot, JitType::Obj, changed)?;
                return Ok(());
            }
            // RFC 0073 WS2 — a dict iterable: `for k in d` iterates
            // keys through a materialized `DictKeys` iterator riding
            // the object lane (the opaque-loop machinery — its step
            // helper raises the exact mutation `RuntimeError`). The
            // trained key lane types the loop variable at the header;
            // an empty dict defaults to `Int` (the body never runs).
            let dict_lanes = if v.ty == JitType::Dict {
                Some(
                    v.src
                        .and_then(|s| (probes.dict)(s))
                        .unwrap_or((JitType::Unknown, JitType::Unknown)),
                )
            } else if !v.ty.is_representable() {
                v.src
                    .and_then(|s| {
                        let lanes = (probes.dict)(s)?;
                        Some((s, lanes))
                    })
                    .map(|(s, lanes)| {
                        set_local(local_types, s, JitType::Dict, changed).map(|()| lanes)
                    })
                    .transpose()?
            } else {
                None
            };
            if let Some((k, _)) = dict_lanes {
                let key = if matches!(k, JitType::Int | JitType::Str) {
                    k
                } else {
                    JitType::Int
                };
                ctor.dict_iter.insert(seq_slot, key);
                set_local(local_types, seq_slot, JitType::Obj, changed)?;
                return Ok(());
            }
            let lane = if v.ty.is_list() {
                v.ty
            } else if !v.ty.is_representable() {
                // A list shape wins when the live value probes as one;
                // a generator/iterator parameter probes onto the
                // object lane instead.
                match resolve_list_container(&v, local_types, changed, probes) {
                    Ok(Some(elem)) => JitType::list_of(elem)
                        .ok_or(JitVerdict::UnsupportedOpcode("FOR_ITER (iterable lane)"))?,
                    Ok(None) => {
                        if let Some(slot) = v.src {
                            if (probes.param)(slot) == Some(JitType::Obj) {
                                set_local(local_types, slot, JitType::Obj, changed)?;
                                set_local(local_types, seq_slot, JitType::Obj, changed)?;
                                return Ok(());
                            }
                        }
                        // A plain local assigned in this body (a
                        // comprehension result, say) may be typed by a
                        // later fixpoint iteration: transient.
                        if v.src.is_some_and(|slot| slot >= param_slots(code)) {
                            return Ok(());
                        }
                        // The param probe is a no-op on the unseeded
                        // pass: surface `TypeUnknown` so the seeded
                        // retry gets to classify the slot (an
                        // identity-iterable argument takes the opaque
                        // path above; anything else rejects there for
                        // real).
                        return Err(JitVerdict::TypeUnknown);
                    }
                    Err(e) => return Err(e),
                }
            } else {
                return Err(JitVerdict::UnsupportedOpcode(
                    "FOR_ITER (unsupported iterable)",
                ));
            };
            // RFC 0073 WS1 (element residue) — remember which local
            // the captured list came from, so the loop header can
            // bind the loop variable's element provenance.
            if let Some(src) = list_source(&v, probes.paths) {
                ctor.iter_src.entry(seq_slot).or_insert(src);
            }
            set_local(local_types, seq_slot, lane, changed)?;
            set_local(local_types, idx_slot, JitType::Int, changed)?;
        }
        OpCode::LoadGlobal => {
            // RFC 0074 WS1 — an obj-global is a plain value on its
            // graded lane (an identity-guarded pin at runtime); a
            // callee use flows into the opaque-call lane at `CALL`.
            if let Some(&(_token, lane)) = plan.obj_globals.get(&ins.arg) {
                stack.push(SE {
                    global: Some(ins.arg),
                    ..SE::known(lane)
                });
                return Ok(());
            }
            let ty = match plan.globals.get(&ins.arg) {
                Some(ResolvedGlobal::ConstInt(_)) => JitType::Int,
                Some(ResolvedGlobal::ConstFloat(_)) => JitType::Float,
                Some(ResolvedGlobal::ConstBool(_)) => JitType::Bool,
                Some(&ResolvedGlobal::PyFunc {
                    token,
                    arg_count,
                    min_args,
                    is_self,
                    ret,
                    ctor,
                }) => {
                    // RFC 0059 WS3: the callee rides the abstract stack
                    // as a marker until its CALL consumes it.
                    stack.push(SE {
                        callee: Some(CalleeMark {
                            kind: MarkKind::Py,
                            token,
                            arg_count,
                            min_args,
                            is_self,
                            ret,
                            ctor,
                            load_pc: i as u32,
                            interp_depth: 0,
                        }),
                        ..SE::known(JitType::Unknown)
                    });
                    return Ok(());
                }
                // RFC 0065 WS5: `len` rides the abstract stack the same
                // way; its CALL lowers to `ListLen`, never a real call.
                Some(ResolvedGlobal::MathGlobal(func)) => {
                    stack.push(SE {
                        callee: Some(CalleeMark {
                            kind: MarkKind::MathGlobal(*func),
                            token: ins.arg,
                            arg_count: 1,
                            min_args: 1,
                            is_self: false,
                            ret: Some(func.ret()),
                            ctor: false,
                            load_pc: i as u32,
                            interp_depth: 0,
                        }),
                        ..SE::known(JitType::Unknown)
                    });
                    return Ok(());
                }
                Some(&ResolvedGlobal::PureBuiltin(func)) => {
                    stack.push(SE {
                        callee: Some(CalleeMark {
                            kind: MarkKind::Pure(func),
                            token: ins.arg,
                            arg_count: 4,
                            min_args: 1,
                            is_self: false,
                            ret: None,
                            ctor: false,
                            load_pc: i as u32,
                            interp_depth: 0,
                        }),
                        ..SE::known(JitType::Unknown)
                    });
                    return Ok(());
                }
                Some(ResolvedGlobal::LenBuiltin) => {
                    stack.push(SE {
                        callee: Some(CalleeMark {
                            kind: MarkKind::Len,
                            token: ins.arg,
                            arg_count: 1,
                            min_args: 1,
                            is_self: false,
                            ret: Some(JitType::Int),
                            ctor: false,
                            load_pc: i as u32,
                            interp_depth: 0,
                        }),
                        ..SE::known(JitType::Unknown)
                    });
                    return Ok(());
                }
                // RFC 0069 WS2: the math module rides the abstract
                // stack until the immediately following method-form
                // intrinsic load consumes it.
                Some(ResolvedGlobal::MathModule) => {
                    stack.push(SE {
                        math_mod: Some((ins.arg, i as u32)),
                        ..SE::known(JitType::Unknown)
                    });
                    return Ok(());
                }
                _ => return Err(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL")),
            };
            stack.push(SE::known(ty));
        }
        OpCode::LoadConst => {
            let c = code
                .constants
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedConst)?;
            // RFC 0069 WS1 — the `None` constant is admitted as a
            // marker whose only legal consumer is `RETURN_VALUE`.
            if matches!(c, Constant::None) {
                stack.push(SE {
                    none_const: true,
                    ..SE::known(JitType::Unknown)
                });
                return Ok(());
            }
            // CPython 3.14's folded `slice(a, b, None)` constant: the
            // same erased-slice marker `BUILD_SLICE` produces (RFC 0071
            // WS4), consumable solely by the next `BINARY_SUBSCR`.
            if let Some((start, stop)) = const_slice_shape(c) {
                stack.push(SE {
                    slice: Some((start.is_some(), stop.is_some())),
                    ..SE::known(JitType::Unknown)
                });
                return Ok(());
            }
            let ty = if matches!(c, Constant::Tuple(_)) {
                // A tuple constant is immutable and can share its code
                // object's materialized value on the generic pin lane.
                JitType::Obj
            } else {
                const_type(c).ok_or(JitVerdict::UnsupportedConst)?
            };
            stack.push(SE::known(ty));
        }
        // CPython 3.14 LOAD_SMALL_INT: the constant rides in the oparg.
        OpCode::LoadSmallInt => {
            stack.push(SE::known(JitType::Int));
        }
        OpCode::LoadFast => {
            // `src` is kept even for typed loads: RFC 0065 WS5 attribute
            // sites need the slot the receiver was loaded from. All
            // other consumers only read `src` when `ty` is `Unknown`.
            let slot = ins.arg as usize;
            let ty = local_types
                .get(slot)
                .copied()
                .flatten()
                .unwrap_or(JitType::Unknown);
            stack.push(SE {
                ty,
                src: Some(ins.arg),
                ..SE::known(JitType::Unknown)
            });
        }
        // RFC 0070 WS2 — the generator prologue. The interpreted
        // bootstrap executes this once (creating the generator and
        // parking the frame); the *first resume* pushes the sent
        // `None` that the following `POP_TOP` discards. Modeling it
        // as an Obj-lane `None` push keeps abstract flow (and thus
        // loop-header typing for the OSR entries) alive through the
        // prologue. Native code never actually enters here — the
        // embedder gates fresh pc-0 entries off generator code.
        OpCode::ReturnGenerator => {
            if !code.is_generator {
                return Err(JitVerdict::UnsupportedOpcode(
                    "RETURN_GENERATOR (non-generator shape)",
                ));
            }
            stack.push(SE::known(JitType::Obj));
        }
        OpCode::StoreFast => {
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            // RFC 0070 WS1 — `x = None` stores the unboxed `None` into
            // a nullable object-lane local (machine value `-1`).
            if v.none_const {
                set_local(local_types, ins.arg, JitType::Obj, changed)?;
                ctor.note_store(ins.arg, &v);
                return Ok(());
            }
            if !v.is_plain() {
                return Err(escape_verdict(code, &[&v], "CALL (callee escapes)"));
            }
            // RFC 0073 WS1 — track constructor provenance for the
            // attribute-probe fallback.
            ctor.note_store(ins.arg, &v);
            // Numeric speculation (see `Plan::num_slots`): an opaque value
            // stored into a local the live activation holds a `float` or
            // `int` in gives the local that scalar lane, guarded at the
            // store.
            if let Some(t) = num_spec_lane(code, plan, ins.arg, v.ty, local_types, probes) {
                set_local(local_types, ins.arg, t, changed)?;
                return Ok(());
            }
            if v.ty.is_representable() {
                set_local(local_types, ins.arg, v.ty, changed)?;
            } else if let Some(src) = v.src {
                // RFC 0070 WS1 — back-propagate a known destination
                // lane to an untyped source local (`cur = head` where
                // `cur` is typed by later uses): the copy asserts both
                // slots share one lane, and a conflict rejects the
                // frame exactly like a forward mismatch.
                if let Some(dst_ty) = local_types.get(ins.arg as usize).copied().flatten() {
                    set_local(local_types, src, dst_ty, changed)?;
                }
            }
        }
        // RFC 0076 WS6 — closure-cell access. The lane comes from the
        // embedder's live-cell probe (the unboxed scalars, or the
        // nullable object lane for any other bound payload); the
        // runtime helpers re-validate it per access, because cells are
        // shared mutable state — another closure can rebind between
        // accesses.
        OpCode::LoadDeref => {
            let lane =
                (probes.cell)(ins.arg).ok_or(JitVerdict::ProbeMiss("LOAD_DEREF (cell lane)"))?;
            stack.push(SE::known(lane));
        }
        OpCode::StoreDeref => {
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !v.is_plain() {
                return Err(escape_verdict(code, &[&v], "CALL (callee escapes)"));
            }
            let lane = (probes.cell)(ins.arg)
                .filter(|lane| !lane.is_list())
                .ok_or(JitVerdict::UnsupportedOpcode("STORE_DEREF (cell lane)"))?;
            if v.ty == lane {
                // Typed and matching — nothing to learn.
            } else if v.ty == JitType::Unknown {
                if let Some(src) = v.src {
                    // Back-propagate the cell's lane to the untyped
                    // source local, the `StoreFast` copy discipline.
                    set_local(local_types, src, lane, changed)?;
                }
                // No provenance: transient — a later iteration may
                // type it; emission bails if it never resolves.
            } else {
                // Exact-lane stores only, so every native store keeps
                // the cell on its observed lane — a `bool` into an
                // int-observed cell would silently retype the cell for
                // every other reader's burned `CellGet` lane.
                return Err(JitVerdict::UnsupportedOpcode("STORE_DEREF (lane mismatch)"));
            }
        }
        OpCode::BinaryOp => {
            let kind = bin_kind(ins.arg)?;
            let b = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let a = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !a.is_plain() || !b.is_plain() {
                return Err(escape_verdict(code, &[&a, &b], "CALL (callee escapes)"));
            }
            // RFC 0071 WS4 — `list * int` repeats a pinned list on the
            // same lane (`[None] * n`, padding shapes).
            if matches!(kind, ArithKind::Mul) && a.ty.is_list() {
                check_subscr_index(&b, local_types, changed)?;
                stack.push(SE::known(a.ty));
                return Ok(());
            }
            let hinted = a.num_hint || b.num_hint;
            let (a, b) = resolve_pair(a, b, local_types, changed);
            // Two native container elements (`q[0] + q[-1]`): both
            // operands are guarded as integers at emission.
            let res = if repeats_buffer(code, i, &a, &b, probes) {
                JitType::Obj
            } else if hinted && a.ty == JitType::Obj && b.ty == JitType::Obj {
                bin_result_type(kind, JitType::Int, JitType::Int)?
            } else {
                match bin_result_type(kind, a.ty, b.ty) {
                    Ok(t) => t,
                    // No typed lane: the interpreter's own dispatch runs it
                    // (`TOp::DynBinary`), producing an object.
                    Err(_) if dyn_op_ok(a.ty, b.ty) => dyn_binary_lane(kind, a.ty, b.ty),
                    Err(e) => return Err(e),
                }
            };
            stack.push(SE::known(res));
        }
        OpCode::CompareOp => {
            let kind = cmp_kind(ins.arg)?;
            let b = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let a = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !a.is_plain() || !b.is_plain() {
                return Err(escape_verdict(code, &[&a, &b], "CALL (callee escapes)"));
            }
            let (a, b) = resolve_pair(a, b, local_types, changed);
            match cmp_check(kind, a.ty, b.ty) {
                Ok(()) => stack.push(SE::known(JitType::Bool)),
                // The interpreter's rich comparison (`TOp::DynCompare`).
                Err(_) if dyn_op_ok(a.ty, b.ty) => {
                    stack.push(SE::known(dyn_compare_lane(ins.arg)));
                }
                Err(e) => return Err(e),
            }
        }
        // RFC 0070 WS1 — `x is None` / `x is not None` on a nullable
        // object lane. Exactly one operand must be the `None` constant
        // (interpreter-stack only); the other must be (or infer as) an
        // `Obj`-lane value. Lowers to the native `IsNone` fence.
        OpCode::IsOp => {
            if ins.arg > 1 {
                return Err(JitVerdict::UnsupportedOpcode("IS_OP kind"));
            }
            let b = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let a = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            // Two object operands (`c is not determining`): both on the
            // object lane, compared by identity.
            let vals = match (a.none_const, b.none_const) {
                (false, true) => vec![a],
                (true, false) => vec![b],
                (false, false) => vec![a, b],
                _ => return Err(JitVerdict::UnsupportedOpcode("IS_OP shape")),
            };
            for val in vals {
                if !val.is_plain() {
                    return Err(escape_verdict(code, &[&val], "CALL (callee escapes)"));
                }
                match val.ty {
                    JitType::Obj => {}
                    JitType::Unknown => {
                        if let Some(slot) = val.src {
                            set_local(local_types, slot, JitType::Obj, changed)?;
                        }
                        // No provenance: transient — a later iteration
                        // may type it; emission bails if it never
                        // resolves.
                    }
                    _ => return Err(JitVerdict::UnsupportedOpcode("IS_OP operand lane")),
                }
            }
            stack.push(SE::known(JitType::Bool));
        }
        OpCode::UnaryOp => {
            let kind = unary_kind(ins.arg)?;
            let a = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !a.is_plain() {
                return Err(escape_verdict(code, &[&a], "CALL (callee escapes)"));
            }
            let res = unary_result_type(kind, a.ty)?;
            stack.push(SE::known(res));
        }
        // CPython 3.13's `TO_BOOL` — the exact-bool coercion inserted
        // before a branch (or `not`) on a non-bool operand. Scalar
        // lanes lower to native negations; RFC 0076 WS8 — the pinned
        // lanes ride the `wpjit_truth` helper (pure for container
        // emptiness, the `__bool__`/`__len__` protocol for
        // instances). A transient `Unknown` is tolerated for a later
        // iteration.
        OpCode::ToBool => {
            let a = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !a.is_plain() {
                return Err(escape_verdict(code, &[&a], "CALL (callee escapes)"));
            }
            if a.ty.is_representable()
                && !matches!(a.ty, JitType::Int | JitType::Float | JitType::Bool)
                && !a.ty.is_pinned()
            {
                return Err(JitVerdict::UnsupportedOpcode("TO_BOOL lane"));
            }
            stack.push(SE::known(JitType::Bool));
        }
        // RFC 0065 WS5 — attribute load: either the erased `.append`
        // method load on a pinned list (the receiver stays on the
        // abstract stack, re-marked), or a scalar attribute read on a
        // pinned instance receiver. RFC 0069 WS2 — a `math.<intrinsic>`
        // load consumes the module marker (the compiler pairs the
        // plain form with an explicit `PUSH_NULL`, so no implicit null
        // is pushed here).
        OpCode::LoadAttr => {
            let name = code
                .names
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedOpcode("LOAD_ATTR bad name"))?
                .as_str();
            let recv = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if let Some((name_idx, load_pc)) = recv.math_mod {
                infer_math_load(code, name, name_idx, load_pc, stack, probes)?;
                return Ok(());
            }
            if !recv.is_plain() {
                return Err(escape_verdict(code, &[&recv], "CALL (callee escapes)"));
            }
            match infer_load_attr(
                code,
                name,
                recv,
                i,
                stack,
                local_types,
                changed,
                probes,
                ctor,
            ) {
                Ok(()) => {}
                // RFC 0074 WS4 — the eager generic fallback: the
                // load runs through the interpreter core at this pc
                // and the result rides the object lane.
                Err(v) => {
                    if !dyn_attr_fallback(&recv, &v, local_types, changed, probes)? {
                        return Err(v);
                    }
                    stack.push(SE::known(JitType::Obj));
                }
            }
        }
        // RFC 0068 — the self-or-null slot of the CPython calling
        // convention: `Unbound` on the interpreter stack, never native.
        OpCode::PushNull => {
            stack.push(SE {
                null: true,
                ..SE::known(JitType::Unknown)
            });
        }
        // RFC 0068 — method-form attribute load: same load as
        // `LOAD_ATTR`, plus the implicit self-or-null marker on top.
        // RFC 0069 adds the `math.<intrinsic>` (WS2) and resolved
        // instance-method (WS1) forms.
        OpCode::LoadMethodAttr => {
            let name = code
                .names
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedOpcode("LOAD_ATTR bad name"))?
                .as_str();
            let recv = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            // RFC 0069 WS2 — the math-module marker's only legal
            // consumer: an intrinsic load, riding on as a callee mark
            // (with the method form's implicit self-or-null on top).
            if let Some((name_idx, load_pc)) = recv.math_mod {
                infer_math_load(code, name, name_idx, load_pc, stack, probes)?;
                stack.push(SE {
                    null: true,
                    ..SE::known(JitType::Unknown)
                });
                return Ok(());
            }
            if !recv.is_plain() {
                return Err(escape_verdict(code, &[&recv], "CALL (callee escapes)"));
            }
            // RFC 0073 WS3 — a native `str` method on a pinned
            // exact-`str` receiver: statically resolved (the builtin
            // type's table is immutable), the receiver stays on the
            // abstract stack re-marked. RFC 0074 WS4 — a name outside
            // the burned set falls through to the generic lane.
            if recv.ty == JitType::Str {
                if let Some(method) = StrMethod::from_name(name) {
                    stack.push(SE {
                        str_method: Some(StrMethodMark {
                            method,
                            load_pc: i as u32,
                        }),
                        ..recv
                    });
                    stack.push(SE {
                        null: true,
                        ..SE::known(JitType::Unknown)
                    });
                    return Ok(());
                }
            }
            // RFC 0069 WS1 — a class-resolved method on a pinned
            // instance receiver: the receiver stays on the abstract
            // stack (its pin is the native value), re-marked with the
            // resolution. `.append` keeps its dedicated list path (a
            // list receiver never resolves here: the probe answers
            // instances only). RFC 0071 WS3 admits attribute-chain
            // receivers.
            if name != "append" || !recv.ty.is_list() {
                if let Some((slot, path)) = obj_recv_ref(recv.ty, recv.src, recv.path, probes.paths)
                {
                    let names = probes.paths.names(path);
                    // RFC 0073 WS1 (element residue) — a receiver
                    // local with no live value resolves the method
                    // against an exemplar element of its source list.
                    let res = (probes.method)(slot, &names, name).or_else(|| {
                        if path.is_some() {
                            return None;
                        }
                        let (root, names) = ctor.elem_root(slot, probes.paths)?;
                        (probes.method)(root, &names, name)
                    });
                    if let Some(res) = res {
                        if path.is_none() {
                            set_local(local_types, slot, JitType::Obj, changed)?;
                        }
                        stack.push(SE {
                            ty: JitType::Obj,
                            method: Some(MethodMark {
                                token: res.token,
                                arg_count: res.arg_count,
                                min_args: res.min_args,
                                ret: res.ret,
                                load_pc: i as u32,
                                native: res.native,
                                elem: res.elem,
                                leaf: res.leaf,
                            }),
                            ..recv
                        });
                        stack.push(SE {
                            null: true,
                            ..SE::known(JitType::Unknown)
                        });
                        return Ok(());
                    }
                    // RFC 0073 WS3 — an unresolved method wearing a
                    // native `str`-method name on a still-untyped
                    // direct-local receiver: the live value may be an
                    // exact `str` (typically a parameter the unseeded
                    // pass can't type). Probe it; with no live
                    // evidence, surface `TypeUnknown` so the embedder
                    // retries with parameter seeding (which types the
                    // receiver and takes the `Str`-lane arm above).
                    if !recv.ty.is_representable() && path.is_none() {
                        if let Some(method) = StrMethod::from_name(name) {
                            match (probes.param)(slot) {
                                Some(JitType::Str) => {
                                    set_local(local_types, slot, JitType::Str, changed)?;
                                    stack.push(SE {
                                        ty: JitType::Str,
                                        str_method: Some(StrMethodMark {
                                            method,
                                            load_pc: i as u32,
                                        }),
                                        ..recv
                                    });
                                    stack.push(SE {
                                        null: true,
                                        ..SE::known(JitType::Unknown)
                                    });
                                    return Ok(());
                                }
                                None => return Err(JitVerdict::TypeUnknown),
                                Some(_) => {}
                            }
                        }
                    }
                }
            }
            match infer_load_attr(
                code,
                name,
                recv,
                i,
                stack,
                local_types,
                changed,
                probes,
                ctor,
            ) {
                Ok(()) => {}
                // RFC 0074 WS2 — the eager generic fallback (the
                // method form): the load materializes the bound
                // method through the interpreter core at this pc;
                // the following `CALL` consumes it through the
                // opaque-call lane.
                Err(v) => {
                    if !dyn_attr_fallback(&recv, &v, local_types, changed, probes)? {
                        return Err(v);
                    }
                    stack.push(SE::known(JitType::Obj));
                }
            }
            stack.push(SE {
                null: true,
                ..SE::known(JitType::Unknown)
            });
        }
        // RFC 0065 WS5 — scalar attribute write on a pinned instance
        // receiver. Stack is `[.., value, receiver]`.
        OpCode::StoreAttr => {
            let name = code
                .names
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedOpcode("STORE_ATTR bad name"))?
                .as_str();
            let recv = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let val = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !recv.is_plain() {
                return Err(escape_verdict(code, &[&recv], "CALL (callee escapes)"));
            }
            // RFC 0070 WS1 — `x.attr = None` is legal on an object-lane
            // site (the unboxed `None` is the machine value `-1`).
            if !val.is_plain() && !val.none_const {
                return Err(escape_verdict(code, &[&val], "CALL (callee escapes)"));
            }
            match infer_store_attr(code, name, recv, val, local_types, changed, probes, ctor) {
                Ok(()) => {}
                // RFC 0074 WS4 — the eager generic fallback: the
                // store runs through the interpreter core at this pc
                // (`__setattr__` dispatch included). No stack effect.
                Err(v) => {
                    if !dyn_attr_fallback(&recv, &v, local_types, changed, probes)? {
                        return Err(v);
                    }
                }
            }
        }
        // RFC 0059 WS3 — a Python-to-Python call: the marker beneath the
        // arguments names the callee. Nested calls compose (an inner
        // call's marker sits above the outer one and is consumed first).
        // RFC 0065 WS5 adds the `len(list)` and `list.append(v)` shapes.
        OpCode::Call => {
            let argc = ins.arg as usize;
            if stack.len() < argc + 2 {
                return Err(JitVerdict::StackUnderflow);
            }
            let mut args: Vec<SE> = Vec::with_capacity(argc);
            for _ in 0..argc {
                let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                if !v.is_plain() {
                    return Err(escape_verdict(code, &[&v], "CALL (callee as argument)"));
                }
                args.push(v);
            }
            // RFC 0068 — the self-or-null slot below the arguments: only
            // the NULL form is supported (a bound self would mean a
            // method call shape the JIT doesn't model).
            let slot = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !slot.null {
                return Err(JitVerdict::UnsupportedOpcode("CALL (self slot)"));
            }
            let f = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if f.recv.is_some() {
                // `x.append(v)` — the receiver rode the stack re-marked.
                if argc != 1 {
                    return Err(JitVerdict::UnsupportedOpcode("append (arity)"));
                }
                infer_append(&f, &args[0], local_types, changed)?;
                stack.push(SE {
                    poison: true,
                    ..SE::known(JitType::Unknown)
                });
                return Ok(());
            }
            // RFC 0069 WS1 — a resolved method call: `self` rides as
            // the receiver's pin, so the effective arity is `argc + 1`.
            if let Some(m) = f.method {
                let total = argc + 1;
                if total < m.min_args as usize || total > m.arg_count as usize {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (method arity)"));
                }
                match m.ret {
                    // Procedure shape: the `None` result exists only on
                    // the interpreter stack (consumed by `POP_TOP`).
                    MethodRet::None => stack.push(SE {
                        poison: true,
                        ..SE::known(JitType::Unknown)
                    }),
                    MethodRet::Scalar(ty) => stack.push(SE {
                        num_hint: m.elem && ty == JitType::Obj,
                        ..SE::known(ty)
                    }),
                }
                return Ok(());
            }
            // RFC 0073 WS3 — a native `str`-method call: arity and
            // argument validation belong to the builtin body itself
            // (raises are exact), so only marshalability matters —
            // checked at emission when the arg lanes are concrete.
            if let Some(m) = f.str_method {
                stack.push(SE::known(m.method.ret()));
                return Ok(());
            }
            let Some(mark) = f.callee else {
                // RFC 0074 WS2 — the opaque-call lane: any *plain*
                // callee value (an obj-global pin, a dyn-loaded bound
                // method, any expression result) calls through the
                // interpreter core. The result rides the object lane
                // and native execution continues; argument lanes are
                // validated at emission (they marshal by tag).
                if !f.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL"));
                }
                stack.push(SE::known(JitType::Obj));
                return Ok(());
            };
            // RFC 0069 WS2 — a burned-in math intrinsic: one operand,
            // `float` (an integral operand promotes with the guarded
            // exact-range conversion, like mixed arithmetic).
            if let MarkKind::Pure(func) = mark.kind {
                if args.iter().any(|a| !a.ty.is_representable()) {
                    // (Transient, as an intrinsic's operand is.)
                    stack.push(SE::known(JitType::Unknown));
                    return Ok(());
                }
                let lanes: Vec<JitType> = args.iter().rev().map(|a| a.ty).collect();
                let Some(ty) = func.ret(&lanes) else {
                    return Err(escape_verdict(code, &[&f], "builtin (operand lanes)"));
                };
                if func == PureFn::DivMod {
                    if !plan.nop.contains(&(i + 1)) {
                        return Err(escape_verdict(code, &[&f], "divmod (its tuple)"));
                    }
                    stack.push(SE::known(ty));
                }
                stack.push(SE::known(ty));
                return Ok(());
            }
            if let MarkKind::Math(func) | MarkKind::MathGlobal(func) = mark.kind {
                if argc != 1 {
                    return Err(JitVerdict::UnsupportedOpcode("math (arity)"));
                }
                let a = &args[0];
                if a.ty.is_representable() {
                    // An object operand is guarded as a float (or a
                    // promoted int) at emission.
                    if !(a.ty == JitType::Float || a.ty == JitType::Obj || a.ty.is_integral()) {
                        return Err(JitVerdict::UnsupportedOpcode("math (operand lane)"));
                    }
                }
                // Untyped-with-src stays transient: the operand could
                // legitimately be int or float, so nothing is pinned
                // here; emission bails if it never resolves.
                stack.push(SE::known(func.ret()));
                return Ok(());
            }
            // Positional arity within the defaults window (RFC 0069
            // WS3): `min_args..=arg_count` positionals are admitted —
            // the call helper binds the snapshotted defaults for the
            // tail. Anything else disqualifies.
            if argc < mark.min_args as usize || argc > mark.arg_count as usize {
                return Err(JitVerdict::UnsupportedOpcode("CALL (arity)"));
            }
            if mark.kind == MarkKind::Len {
                // `len(x)` on a pinned list (or — RFC 0071 WS6 — a
                // pinned `str`/`bytes`) → an `int`, no real call.
                let arg = &args[0];
                if arg.ty.is_list()
                    || matches!(
                        arg.ty,
                        JitType::Str | JitType::Bytes | JitType::Dict | JitType::Obj
                    )
                {
                    // fine
                } else if !arg.ty.is_representable() {
                    if let Some(slot) = arg.src {
                        if let Some(elem) = (probes.list)(slot) {
                            let lty = JitType::list_of(elem)
                                .ok_or(JitVerdict::UnsupportedOpcode("len (elem lane)"))?;
                            set_local(local_types, slot, lty, changed)?;
                        } else if let Some(kind) = buf_container(code, arg, probes) {
                            settle_buf(arg, kind, local_types, changed)?;
                        } else if (probes.dict)(slot).is_some() {
                            // RFC 0073 WS2 — `len(d)` on an exact dict.
                            set_local(local_types, slot, JitType::Dict, changed)?;
                        } else if slot >= param_slots(code) {
                            // A plain local assigned in this body: a
                            // later fixpoint iteration may type it.
                        } else {
                            // Neither — fail as `TypeUnknown` so the
                            // seeded retry can type a `str`/`bytes`
                            // *parameter* (RFC 0071 WS6); a genuinely
                            // unsupported shape fails the retry too.
                            return Err(JitVerdict::TypeUnknown);
                        }
                    }
                    // No src: transient — tolerate for this iteration.
                } else {
                    return Err(JitVerdict::UnsupportedOpcode("len (argument lane)"));
                }
                stack.push(SE::known(JitType::Int));
                return Ok(());
            }
            let passed: Vec<_> = args.iter().rev().map(|a| (a.ty, a.src, a.path)).collect();
            let ret = if mark.is_self {
                ret_lane
            } else {
                in_line_ret(&mark, i as u32, &passed, ctor, probes).or(mark.ret)
            };
            let mut res = SE::known(ret.unwrap_or(JitType::Unknown));
            // RFC 0073 WS1 — a burned-in class-constructor call:
            // record the site (class name index + positional arg
            // lanes, best known this iteration) and mark the fresh
            // instance with its construction provenance.
            if mark.ctor {
                let name_idx = code.instructions[mark.load_pc as usize].arg;
                let lanes: Vec<JitType> = args
                    .iter()
                    .rev()
                    .map(|a| {
                        if a.ty.is_representable() {
                            a.ty
                        } else {
                            a.src
                                .and_then(|s| local_types.get(s as usize).copied().flatten())
                                .unwrap_or(JitType::Unknown)
                        }
                    })
                    .collect();
                ctor.sites.insert(i as u32, (name_idx, lanes));
                res.ctor = Some(i as u32);
            }
            stack.push(res);
        }
        // RFC 0073 WS5 — a keyword call on a burned-in Python callee:
        // each keyword resolved to its parameter slot at analysis time
        // (the names tuple's `LOAD_CONST` is erased), so the site
        // types exactly like the positional form.
        OpCode::CallKw => {
            let Some(&cidx) = plan.call_kw.get(&i) else {
                return Err(JitVerdict::UnsupportedOpcode("CALL_KW (names shape)"));
            };
            let names = kw_call_names(code, cidx);
            let argc = ins.arg as usize;
            let n = argc + names.len();
            if stack.len() < n + 2 {
                return Err(JitVerdict::StackUnderflow);
            }
            for _ in 0..n {
                let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                if !v.is_plain() {
                    return Err(escape_verdict(code, &[&v], "CALL (callee as argument)"));
                }
            }
            let slot = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !slot.null {
                return Err(JitVerdict::UnsupportedOpcode("CALL (self slot)"));
            }
            let f = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let Some(mark) = f.callee else {
                // RFC 0074 WS2 — a keyword call on an opaque callee:
                // the interpreter core binds the keywords (no burned
                // permutation), so any plain callee value admits.
                if !f.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL_KW"));
                }
                stack.push(SE::known(JitType::Obj));
                return Ok(());
            };
            match resolve_kw_perm(&mark, &names, argc, probes.kw_slot) {
                Ok(_) => {}
                Err(JitVerdict::UnsupportedOpcode(
                    reason @ ("CALL_KW (keyword gap)" | "CALL_KW (callee kind)"),
                )) => {
                    // A positional prefix cannot bind skipped defaults or
                    // a constructor's keyword arguments. Re-plan this global
                    // as a real object so CallDyn uses normal keyword binding.
                    return Err(escape_verdict(code, &[&f], reason));
                }
                Err(error) => return Err(error),
            }
            let ret = if mark.is_self { ret_lane } else { mark.ret };
            stack.push(SE::known(ret.unwrap_or(JitType::Unknown)));
        }
        OpCode::PopTop | OpCode::PopIter => {
            // `break` inside a rewritten range loop pops the *iterator*,
            // which the rewrite never pushed — erase the pop. (When the
            // rewritten stack is empty inside a loop span, the
            // interpreter's stack holds exactly the live iterators.)
            if stack.is_empty() && plan.in_loop_span(i) {
                return Ok(());
            }
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            // RFC 0065 WS5 — `append`'s `None` result exists only on
            // the interpreter stack; this pop consumes it silently.
            if v.poison {
                return Ok(());
            }
            if !v.is_plain() {
                return Err(escape_verdict(code, &[&v], "CALL (callee escapes)"));
            }
        }
        OpCode::CopyTop => {
            // `COPY n` pushes the n-th entry from the top (CPython
            // 3.14's chained comparison is `SWAP 2; COPY 2; COMPARE_OP`).
            let depth = copy_depth(ins.arg, stack.len())?;
            let v = stack[stack.len() - depth];
            if !v.is_plain() {
                return Err(escape_verdict(code, &[&v], "CALL (callee escapes)"));
            }
            stack.push(v);
        }
        OpCode::Swap => {
            let n = ins.arg as usize;
            if !(2..=8).contains(&n) {
                return Err(JitVerdict::UnsupportedOpcode("SWAP n"));
            }
            let len = stack.len();
            if len < n {
                return Err(JitVerdict::StackUnderflow);
            }
            // A marker's recorded interp-stack position must stay fixed
            // between load and call; reordering it disqualifies (the
            // entries between the swapped pair stay put).
            if !stack[len - 1].is_plain() || !stack[len - n].is_plain() {
                let (a, b) = (stack[len - 1], stack[len - n]);
                return Err(escape_verdict(code, &[&a, &b], "CALL (callee escapes)"));
            }
            stack.swap(len - 1, len - n);
        }
        // RFC 0061 WS5 — pinned-list element read. The container must
        // be (or probe as) a homogeneous int/float list local; the
        // index must be an `int`.
        OpCode::BinarySubscr => {
            let idx = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let cont = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            // RFC 0071 WS4 — `xs[a:b]` through an erased `BUILD_SLICE`
            // marker: the result is a fresh list on the *same* lane.
            if idx.slice.is_some() {
                if !cont.is_plain() {
                    return Err(escape_verdict(code, &[&cont], "CALL (callee escapes)"));
                }
                // RFC 0074 WS5 — `s[a:b]` on a pinned exact `str`
                // (unit step): a fresh `str` pin.
                if cont.ty == JitType::Str {
                    stack.push(SE::known(JitType::Str));
                    return Ok(());
                }
                let elem = resolve_list_container(&cont, local_types, changed, probes)?
                    .ok_or(JitVerdict::TypeUnknown)?;
                let lane = JitType::list_of(elem)
                    .ok_or(JitVerdict::UnsupportedOpcode("slice container lane"))?;
                stack.push(SE::known(lane));
                return Ok(());
            }
            if !idx.is_plain() || !cont.is_plain() {
                return Err(escape_verdict(
                    code,
                    &[&idx, &cont],
                    "CALL (callee escapes)",
                ));
            }
            // RFC 0073 WS2 — dict subscript, resolved *before* the int
            // index check (a str key must not be forced into the int
            // index lane). The value lane may still be `Unknown` this
            // iteration (an empty dict) — tolerated like any transient.
            if let Some((pk, pv)) = resolve_dict_container(&cont, local_types, changed, probes)? {
                // Any other key (a tuple, say) takes the interpreter's
                // own subscript (`TOp::DynGetItem`).
                if idx.ty.is_representable() && !matches!(idx.ty, JitType::Int | JitType::Str) {
                    stack.push(SE::known(JitType::Obj));
                    return Ok(());
                }
                check_dict_key(&idx, pk, local_types, changed)?;
                if pv.is_representable() && !dict_val_ok(pv) {
                    stack.push(SE::known(JitType::Obj));
                    return Ok(());
                }
                stack.push(SE::known(pv));
                return Ok(());
            }
            // The numbers of a buffer or tuple, read directly.
            if matches!(idx.ty, JitType::Int | JitType::Obj | JitType::Unknown) {
                if let Some(kind) = buf_container(code, &cont, probes) {
                    if !idx.ty.is_representable() {
                        check_subscr_index(&idx, local_types, changed)?;
                    }
                    settle_buf(&cont, kind, local_types, changed)?;
                    stack.push(SE::known(kind.elem()));
                    return Ok(());
                }
            }
            // An index on another lane than `int` (an object guarded as an
            // `int` for a sequence, or anything else for the generic
            // subscript).
            if idx.ty.is_representable() && idx.ty != JitType::Int {
                // An untyped container local may probe as a list, whose
                // object index is then guarded as an `int`.
                let list_elem = if idx.ty == JitType::Obj && !cont.ty.is_representable() {
                    resolve_list_container(&cont, local_types, changed, probes).unwrap_or(None)
                } else {
                    None
                };
                if list_elem.is_none()
                    && (idx.ty != JitType::Obj || !subscr_speculates_int(cont.ty))
                {
                    if !cont.ty.is_representable() {
                        if let Some(slot) = cont.src {
                            settle_container(slot, true, local_types, changed, probes)?;
                        }
                        stack.push(SE::known(JitType::Unknown));
                        return Ok(());
                    }
                    stack.push(SE::known(JitType::Obj));
                    return Ok(());
                }
            } else {
                check_subscr_index(&idx, local_types, changed)?;
            }
            // RFC 0071 WS6 — `bytes[i]` reads a byte as an `Int`.
            if cont.ty == JitType::Bytes {
                stack.push(SE::known(JitType::Int));
                return Ok(());
            }
            // A native container element (`q[0]` on a `deque`): the
            // container's class resolves `__getitem__` to a native leaf
            // method (see `TOp::ObjGetItem`).
            if native_getitem(&cont, probes).is_some() {
                if cont.path.is_none() && cont.ty == JitType::Unknown {
                    if let Some(slot) = cont.src {
                        set_local(local_types, slot, JitType::Obj, changed)?;
                    }
                }
                stack.push(SE {
                    num_hint: true,
                    ..SE::known(JitType::Obj)
                });
                return Ok(());
            }
            // RFC 0073 WS3 — `s[i]` reads a single-codepoint `str`
            // (ASCII fast path; the helper deopts on anything else).
            if cont.ty == JitType::Str {
                stack.push(SE::known(JitType::Str));
                return Ok(());
            }
            // A container on any other lane takes the interpreter's own
            // subscript (`TOp::DynGetItem`).
            if cont.ty.is_representable() && cont.ty.elem_lane().is_none() {
                stack.push(SE::known(JitType::Obj));
                return Ok(());
            }
            let elem = resolve_list_container(&cont, local_types, changed, probes)?;
            if elem.is_none() {
                if let Some(slot) = cont.src {
                    settle_container(slot, true, local_types, changed, probes)?;
                }
            }
            stack.push(match elem {
                // RFC 0073 WS1 (element residue) — an object-lane
                // element read from a list *local* carries the list's
                // slot as provenance for the exemplar-probe fallback.
                Some(JitType::Obj) if cont.src.is_some() => SE {
                    elem_of: cont.src,
                    ..SE::known(JitType::Obj)
                },
                Some(l) => SE::known(l),
                None => SE::known(JitType::Unknown),
            });
        }
        // RFC 0071 WS4 — `BUILD_LIST k` with uniform-lane elements (or
        // all-`None`, the `[None] * n` seed): a fresh pinned list.
        // `BUILD_LIST 0` has no lane evidence and stays interpreted.
        // RFC 0073 WS1 — `LIST_APPEND depth` inside a recognized
        // inlined comprehension: pops the element and accumulates its
        // lane into the comprehension's synthetic lane slot; the
        // accumulator itself (model TOS after the pop — the erased
        // iterator is the only interpreter entry above it, so the
        // bytecode's depth is always 2 here) stays on the stack.
        OpCode::ListAppend => {
            let lane_slot = plan
                .comp_lane_for_body(i)
                .filter(|_| ins.arg >= 2)
                .ok_or(JitVerdict::UnsupportedOpcode("LIST_APPEND (shape)"))?;
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !v.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode(
                    "LIST_APPEND (marker element)",
                ));
            }
            if stack.is_empty() {
                return Err(JitVerdict::StackUnderflow);
            }
            if v.ty.is_representable() {
                // Only element types with a list lane accumulate.
                let elem = appended_lane(v.ty);
                if JitType::list_of(elem).is_none() {
                    return Err(JitVerdict::UnsupportedOpcode("LIST_APPEND (element lane)"));
                }
                set_local(local_types, lane_slot, elem, changed)?;
            } else if let Some(slot) = v.src {
                // An untyped live-in feeding the accumulator: adopt
                // the lane slot's evidence when it exists (the guard
                // validates at entry), as arithmetic operands do.
                if let Some(lane) = local_types.get(lane_slot as usize).copied().flatten() {
                    set_local(local_types, slot, lane, changed)?;
                }
            }
        }
        OpCode::BuildList => {
            // RFC 0073 WS1 — a comprehension accumulator: pushes the
            // empty list on the lane the loop's appends accumulate in
            // the synthetic lane slot (`Unknown` until the fixpoint
            // types the first append).
            if let Some(&lane_slot) = plan.comp_acc.get(&i) {
                let ty = local_types
                    .get(lane_slot as usize)
                    .copied()
                    .flatten()
                    .and_then(JitType::list_of)
                    .unwrap_or(JitType::Unknown);
                stack.push(SE::known(ty));
                return Ok(());
            }
            let mut k = ins.arg as usize;
            // The folded constant literal: its elements come from the
            // constant pool, typed like any pushed constant.
            if let Some(&cidx) = plan.const_list.get(&i) {
                let Some(Constant::Tuple(items)) = code.constants.get(cidx as usize) else {
                    return Err(JitVerdict::UnsupportedConst);
                };
                for c in items {
                    let ty = const_type(c).ok_or(JitVerdict::UnsupportedConst)?;
                    stack.push(SE::known(ty));
                }
                k = items.len();
            }
            if k == 0 {
                // A typed accumulator takes its local's list lane once an
                // append has pinned it (transient until then).
                if let Some(&slot) = plan.lane_lists.get(&i) {
                    let ty = local_types
                        .get(slot as usize)
                        .copied()
                        .flatten()
                        .filter(|t| t.is_list())
                        .unwrap_or(JitType::Unknown);
                    stack.push(SE::known(ty));
                    return Ok(());
                }
                // RFC 0076 WS8 — the `[]` literal: an empty list on the
                // object-element lane (`self.xs = []` prologues, list
                // accumulators the appends type later).
                stack.push(SE::known(JitType::ListObj));
                return Ok(());
            }
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            let elems: Vec<SE> = stack.drain(base..).collect();
            if elems.iter().all(|e| e.none_const) {
                stack.push(SE::known(JitType::ListObj));
                return Ok(());
            }
            let mut lane: Option<JitType> = None;
            let mut mixed = false;
            for e in &elems {
                if !e.is_plain() {
                    return Err(escape_verdict(code, &[e], "BUILD_LIST (marker element)"));
                }
                if !e.ty.is_representable() {
                    // Transient — a later iteration may type it.
                    stack.push(SE::known(JitType::Unknown));
                    return Ok(());
                }
                match lane {
                    None => lane = Some(e.ty),
                    Some(l) if l == e.ty => {}
                    // RFC 0073 WS1 — mixed lanes box per element and
                    // ride the object-element lane.
                    Some(_) => mixed = true,
                }
            }
            let elem = lane.ok_or(JitVerdict::TypeUnknown)?;
            let list = if mixed {
                JitType::ListObj
            } else {
                // A uniform lane without a list form (`bool`, a
                // nested pin lane) also boxes per element.
                JitType::list_of(elem).unwrap_or(JitType::ListObj)
            };
            stack.push(SE::known(list));
        }
        // RFC 0073 WS1 — `BUILD_TUPLE k`: elements box per their own
        // lanes (tags ride the marshal buffer); the fresh tuple pins
        // on the object lane. Element lanes need no agreement — the
        // tuple is opaque past construction.
        OpCode::BuildTuple => {
            let k = ins.arg as usize;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for e in &stack[base..] {
                if !e.is_plain() {
                    return Err(escape_verdict(code, &[e], "BUILD_TUPLE (marker element)"));
                }
            }
            stack.truncate(base);
            stack.push(SE::known(JitType::Obj));
        }
        // RFC 0076 WS8 — `BUILD_SET k`: elements box per their own
        // lanes like a tuple literal; the fresh set pins on the
        // object lane (construction admits at runtime only when no
        // element's hashing runs Python).
        OpCode::BuildSet => {
            let k = ins.arg as usize;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for e in &stack[base..] {
                if !e.is_plain() {
                    return Err(escape_verdict(code, &[e], "BUILD_SET (marker element)"));
                }
            }
            stack.truncate(base);
            stack.push(SE::known(JitType::Obj));
        }
        // RFC 0073 WS3 — `BUILD_STRING n` (the f-string join): every
        // part must wear (or transiently resolve to) the `Str` lane.
        OpCode::BuildString => {
            let k = ins.arg as usize;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for e in &stack[base..] {
                if !e.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "BUILD_STRING (marker element)",
                    ));
                }
                if e.ty.is_representable() && e.ty != JitType::Str {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_STRING (part lane)"));
                }
            }
            stack.truncate(base);
            stack.push(SE::known(JitType::Str));
        }
        // RFC 0073 WS3 — `FORMAT_SIMPLE` (arg 0: no conversion, no
        // spec) on an exact-`str` operand is an identity: `str(s) is
        // s` in the interpreter's `format_value`. Anything else
        // (conversions, specs, non-str lanes) stays interpreted this
        // wave.
        OpCode::FormatValue => {
            if ins.arg != 0 {
                return Err(JitVerdict::UnsupportedOpcode("FORMAT_VALUE (conversion)"));
            }
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !v.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode(
                    "FORMAT_VALUE (marker operand)",
                ));
            }
            if v.ty.is_representable() && v.ty != JitType::Str {
                return Err(JitVerdict::UnsupportedOpcode("FORMAT_VALUE (operand lane)"));
            }
            stack.push(SE::known(JitType::Str));
        }
        // RFC 0073 WS2 — `BUILD_MAP n` (`n` pairs, interleaved
        // `k1, v1, …`): keys must wear the `str`/`int` lanes, values
        // box per their own lanes. The fresh dict pins on the dict
        // lane (`BUILD_MAP 0` is the `{}` literal).
        OpCode::BuildMap => {
            let k = (ins.arg as usize) * 2;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for (j, e) in stack[base..].iter().enumerate() {
                if !e.is_plain() {
                    return Err(escape_verdict(code, &[e], "BUILD_MAP (marker element)"));
                }
                // Even offsets are keys.
                if j % 2 == 0
                    && e.ty.is_representable()
                    && !matches!(e.ty, JitType::Int | JitType::Str)
                {
                    return Err(JitVerdict::UnsupportedOpcode("dict key lane"));
                }
            }
            stack.truncate(base);
            stack.push(SE::known(JitType::Dict));
        }
        // RFC 0071 WS4 — `BUILD_SLICE` with a `None` step: erased into
        // a marker consumable only by the immediately following
        // `BINARY_SUBSCR` on a pinned list. Bounds are `int`s or the
        // `None` constant.
        OpCode::BuildSlice => {
            if ins.arg != 3 && ins.arg != 2 {
                return Err(JitVerdict::UnsupportedOpcode("BUILD_SLICE (shape)"));
            }
            if ins.arg == 3 {
                let step = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                if !step.none_const {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_SLICE (step)"));
                }
            }
            let stop = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let start = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let mut bound = |e: &SE| -> Result<bool, JitVerdict> {
                if e.none_const {
                    return Ok(false);
                }
                if !e.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_SLICE (bound)"));
                }
                check_subscr_index(e, local_types, changed)?;
                Ok(true)
            };
            let has_start = bound(&start)?;
            let has_stop = bound(&stop)?;
            stack.push(SE {
                slice: Some((has_start, has_stop)),
                ..SE::known(JitType::Unknown)
            });
        }
        // RFC 0061 WS5 — pinned-list element write. The stored value's
        // lane must equal the pinned element lane exactly (a `bool`
        // into an int list, say, would change list shape).
        OpCode::StoreSubscr => {
            let idx = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let cont = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let val = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !idx.is_plain() || !cont.is_plain() || !val.is_plain() {
                return Err(escape_verdict(
                    code,
                    &[&idx, &cont, &val],
                    "CALL (callee escapes)",
                ));
            }
            // RFC 0073 WS2 — dict store: the key lane comes from the
            // key operand (or the trained lane), the value lane from
            // the value operand — an empty dict admits stores with no
            // lane evidence at all.
            if let Some((pk, _)) = resolve_dict_container(&cont, local_types, changed, probes)? {
                // Other keys or values take the interpreter's own store
                // (`TOp::DynSetItem`).
                if idx.ty.is_representable() && !matches!(idx.ty, JitType::Int | JitType::Str) {
                    return Ok(());
                }
                check_dict_key(&idx, pk, local_types, changed)?;
                return Ok(());
            }
            if matches!(idx.ty, JitType::Int | JitType::Obj | JitType::Unknown) {
                if let Some(kind) = buf_container(code, &cont, probes).filter(|k| k.writable()) {
                    if !idx.ty.is_representable() {
                        check_subscr_index(&idx, local_types, changed)?;
                    }
                    settle_buf(&cont, kind, local_types, changed)?;
                    if let (JitType::Unknown, Some(slot)) = (val.ty, val.src) {
                        set_local(local_types, slot, kind.elem(), changed)?;
                    }
                    return Ok(());
                }
            }
            if idx.ty.is_representable() && idx.ty != JitType::Int {
                let list_elem = if idx.ty == JitType::Obj && !cont.ty.is_representable() {
                    resolve_list_container(&cont, local_types, changed, probes).unwrap_or(None)
                } else {
                    None
                };
                if list_elem.is_none() && (idx.ty != JitType::Obj || !cont.ty.is_list()) {
                    if !cont.ty.is_representable() {
                        if let Some(slot) = cont.src {
                            settle_container(slot, false, local_types, changed, probes)?;
                        }
                    }
                    return Ok(());
                }
            } else {
                check_subscr_index(&idx, local_types, changed)?;
            }
            if cont.ty.is_representable() && !cont.ty.is_list() {
                return Ok(());
            }
            let elem = resolve_list_container(&cont, local_types, changed, probes)?;
            if let Some(el) = elem {
                if !val.ty.is_representable() {
                    if let Some(slot) = val.src {
                        set_local(local_types, slot, el, changed)?;
                    }
                }
            } else if let Some(slot) = cont.src {
                settle_container(slot, false, local_types, changed, probes)?;
            }
        }
        // `del d[k]` on an exact dict (the key lane as a store's).
        OpCode::DeleteSubscr => {
            let idx = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let cont = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !idx.is_plain() || !cont.is_plain() {
                return Err(escape_verdict(
                    code,
                    &[&idx, &cont],
                    "CALL (callee escapes)",
                ));
            }
            let Some((pk, _)) = resolve_dict_container(&cont, local_types, changed, probes)? else {
                return Err(JitVerdict::UnsupportedOpcode("DELETE_SUBSCR"));
            };
            check_dict_key(&idx, pk, local_types, changed)?;
        }
        // RFC 0073 WS2 — `k in d` / `k not in d` on an exact dict.
        // RFC 0076 WS8 — any other *pinned* container (a set through
        // the object lane, a list, a str, an instance) rides the
        // generic membership helper. A container that never resolves
        // rejects at emission.
        OpCode::ContainsOp => {
            let cont = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let item = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !cont.is_plain() || !item.is_plain() {
                return Err(escape_verdict(
                    code,
                    &[&cont, &item],
                    "CALL (callee escapes)",
                ));
            }
            if cont.ty.is_representable() && cont.ty != JitType::Dict {
                if !cont.ty.is_pinned() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "CONTAINS_OP (container lane)",
                    ));
                }
                // The generic lane: any plain item, `Bool` result.
                stack.push(SE::known(JitType::Bool));
                return Ok(());
            }
            if let Some((pk, _)) = resolve_dict_container(&cont, local_types, changed, probes)? {
                check_dict_key(&item, pk, local_types, changed)?;
            } else if !cont.ty.is_representable() {
                // RFC 0076 WS8 — an untyped local container that isn't
                // a dict (a set, a tuple): a live value pins the slot
                // to the object lane and the site rides the generic
                // membership helper; an unbound slot stays transient.
                if let Some(s) = cont.src {
                    if (probes.obj)(s) {
                        set_local(local_types, s, JitType::Obj, changed)?;
                    }
                }
            }
            stack.push(SE::known(JitType::Bool));
        }
        other => return Err(JitVerdict::UnsupportedOpcode(other.name())),
    }
    Ok(())
}

/// RFC 0061 WS5 — validate a subscript index operand: a concrete lane
/// must be exactly `Int`; an untyped live-in load is inferred as `Int`;
/// a transient `Unknown` is tolerated for a later iteration.
fn check_subscr_index(
    idx: &SE,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
) -> Result<(), JitVerdict> {
    if idx.ty.is_representable() {
        if idx.ty != JitType::Int {
            return Err(JitVerdict::UnsupportedOpcode("subscript index lane"));
        }
        Ok(())
    } else if let Some(slot) = idx.src {
        set_local(local_types, slot, JitType::Int, changed)
    } else {
        Ok(())
    }
}

/// RFC 0061 WS5 — resolve a subscript container operand to a pinned
/// element lane. An untyped local load consults the embedder's shape
/// probe and pins the slot; a concrete non-list lane disqualifies;
/// a transient `Unknown` yields `None` (tolerated during inference,
/// bailed at emission if never resolved).
fn resolve_list_container(
    cont: &SE,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
    probes: &mut Probes<'_>,
) -> Result<Option<JitType>, JitVerdict> {
    if let Some(el) = cont.ty.elem_lane() {
        return Ok(Some(el));
    }
    if cont.ty.is_representable() {
        return Err(JitVerdict::UnsupportedOpcode("subscript container lane"));
    }
    if let Some(slot) = cont.src {
        let Some(elem) = (probes.list)(slot) else {
            // RFC 0073 WS1 — a probe miss is *transient*, not fatal: a
            // comprehension accumulator stored into this slot types it
            // on a later fixpoint iteration (the training frame sits at
            // entry, where the local doesn't exist yet, so the probe
            // has nothing to inspect). A slot that never resolves still
            // rejects — emission bails on the unknown container lane.
            return Ok(None);
        };
        // `Some(Unknown)` = an empty list: no lane evidence, and any
        // subscript on it would raise anyway.
        let list_ty =
            JitType::list_of(elem).ok_or(JitVerdict::UnsupportedOpcode("subscript elem lane"))?;
        set_local(local_types, slot, list_ty, changed)?;
        return Ok(Some(elem));
    }
    Ok(None)
}

/// Whether a subscript on a `cont` container guards an object index as
/// an `int` (a sequence the typed lanes index natively).
fn subscr_speculates_int(cont: JitType) -> bool {
    cont.is_list() || matches!(cont, JitType::Str | JitType::Bytes)
}

/// Type an untyped container local no list or dict probe matched: any
/// other live value rides the object lane (its subscripts run through
/// the interpreter's own), except that an exact `str` or `bytes` being
/// `read` keeps its indexed lane; an unbound one stays transient.
fn settle_container(
    slot: u32,
    read: bool,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
    probes: &mut Probes<'_>,
) -> Result<(), JitVerdict> {
    if local_types.get(slot as usize).copied().flatten().is_some() {
        return Ok(());
    }
    if (probes.list)(slot).is_none() && (probes.dict)(slot).is_none() && (probes.obj)(slot) {
        // A read from an exact `str` or `bytes` keeps its own indexed
        // lane.
        let lane = match (probes.local)(slot) {
            Some(t @ (JitType::Str | JitType::Bytes)) if read => t,
            _ => JitType::Obj,
        };
        set_local(local_types, slot, lane, changed)?;
    }
    Ok(())
}

/// RFC 0073 WS2 — resolve a subscript/membership container operand to
/// the dict lane. `Ok(Some((key, value)))` = the container *is* (or
/// probes as) an exact dict, with its trained lanes (`Unknown` lanes =
/// an empty dict: no evidence, stores still admit); `Ok(None)` = not a
/// dict (the caller falls through to the list path). An untyped local
/// that probes as a dict pins the slot to [`JitType::Dict`].
fn resolve_dict_container(
    cont: &SE,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
    probes: &mut Probes<'_>,
) -> Result<Option<(JitType, JitType)>, JitVerdict> {
    if cont.ty == JitType::Dict {
        let lanes = cont
            .src
            .and_then(|s| (probes.dict)(s))
            .unwrap_or((JitType::Unknown, JitType::Unknown));
        return Ok(Some(lanes));
    }
    if cont.ty.is_representable() {
        return Ok(None);
    }
    if let Some(slot) = cont.src {
        // The dict and list probes are mutually exclusive on a live
        // value, so probing dict here never shadows a list resolution.
        if let Some((k, v)) = (probes.dict)(slot) {
            set_local(local_types, slot, JitType::Dict, changed)?;
            return Ok(Some((k, v)));
        }
    }
    Ok(None)
}

/// RFC 0073 WS2 — validate a dict key operand: a concrete lane must be
/// `Int` or `Str`; an untyped live-in load is inferred as the trained
/// key lane when one exists; a transient `Unknown` is tolerated for a
/// later iteration (emission requires a concrete lane).
fn check_dict_key(
    idx: &SE,
    trained: JitType,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
) -> Result<(), JitVerdict> {
    if idx.ty.is_representable() {
        if !matches!(idx.ty, JitType::Int | JitType::Str) {
            return Err(JitVerdict::UnsupportedOpcode("dict key lane"));
        }
        return Ok(());
    }
    if let Some(slot) = idx.src {
        if matches!(trained, JitType::Int | JitType::Str) {
            return set_local(local_types, slot, trained, changed);
        }
    }
    Ok(())
}

/// RFC 0073 WS2 — `true` for the value lanes the dict helpers can
/// marshal (`Int`/`Float` bits, or the nullable object lane).
fn dict_val_ok(ty: JitType) -> bool {
    matches!(ty, JitType::Int | JitType::Float | JitType::Obj)
}

/// RFC 0065 WS5 / RFC 0071 WS3 — the receiver reference of an
/// attribute access: `(root slot, interned path)` for an `Obj`-lane
/// (or as-yet-untyped) receiver with local or attribute-chain
/// provenance. `None` when the receiver has neither, or wears an
/// incompatible concrete lane.
fn obj_recv_ref(
    ty: JitType,
    src: Option<u32>,
    path: Option<u32>,
    arena: &PathArena,
) -> Option<(u32, Option<u32>)> {
    if !matches!(ty, JitType::Obj | JitType::Unknown) {
        return None;
    }
    if let Some(p) = path {
        return Some((arena.root(p), Some(p)));
    }
    src.map(|s| (s, None))
}

/// RFC 0069 WS2 — infer a `math.<intrinsic>` load: the module marker
/// was popped by the caller; validate the attribute against
/// [`MathFunc`] and the embedder's probe, and push the callee mark
/// (the caller adds the self-or-null marker in the method form; the
/// plain form's explicit `PUSH_NULL` follows in the bytecode).
fn infer_math_load(
    code: &CodeObject,
    name: &str,
    name_idx: u32,
    load_pc: u32,
    stack: &mut Vec<SE>,
    probes: &mut Probes<'_>,
) -> Result<(), JitVerdict> {
    let global_name = code
        .names
        .get(name_idx as usize)
        .ok_or(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL bad name"))?
        .as_str();
    let func = MathFunc::from_attr(name).ok_or(JitVerdict::UnsupportedOpcode("math (attr)"))?;
    if !(probes.math)(global_name, name) {
        return Err(JitVerdict::UnsupportedOpcode("math (shape)"));
    }
    stack.push(SE {
        callee: Some(CalleeMark {
            kind: MarkKind::Math(func),
            token: name_idx,
            arg_count: 1,
            min_args: 1,
            is_self: false,
            ret: Some(func.ret()),
            ctor: false,
            load_pc,
            interp_depth: 0,
        }),
        ..SE::known(JitType::Unknown)
    });
    Ok(())
}

/// RFC 0069 WS2 — [`infer_math_load`]'s emission twin: validate the
/// pair again (the probe must agree with inference — nothing ran in
/// between), intern the guard token, and push the callee mark.
#[allow(clippy::too_many_arguments)]
fn emit_math_load(
    code: &CodeObject,
    name: &str,
    name_idx: u32,
    load_pc: u32,
    interp_depth: u32,
    stack: &mut Vec<ESlot>,
    math_guards: &mut Vec<MathGuardMeta>,
    probes: &mut Probes<'_>,
) -> Result<(), JitVerdict> {
    let global_name = code
        .names
        .get(name_idx as usize)
        .ok_or(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL bad name"))?
        .as_str();
    let func = MathFunc::from_attr(name).ok_or(JitVerdict::UnsupportedOpcode("math (attr)"))?;
    if !(probes.math)(global_name, name) {
        return Err(JitVerdict::UnsupportedOpcode("math (shape)"));
    }
    let token = match math_guards
        .iter()
        .position(|g| g.name == global_name && g.attr == name)
    {
        Some(idx) => idx as u32,
        None => {
            math_guards.push(MathGuardMeta {
                name: global_name.to_owned(),
                attr: name.to_owned(),
                kind: func,
            });
            (math_guards.len() - 1) as u32
        }
    };
    stack.push(ESlot {
        callee: Some(CalleeMark {
            kind: MarkKind::Math(func),
            token,
            arg_count: 1,
            min_args: 1,
            is_self: false,
            ret: Some(func.ret()),
            ctor: false,
            load_pc,
            interp_depth,
        }),
        ..ESlot::val(JitType::Unknown)
    });
    Ok(())
}

/// RFC 0065 WS5 — infer one `LOAD_ATTR`. Order of resolution:
///
/// 1. `.append` on a (known or probed) list receiver → re-mark the
///    receiver in place; the following `CALL 1` lowers to `ListAppend`.
/// 2. Any other name on an instance receiver whose probe reports an
///    eligible scalar instance-dict attribute → pin the slot as `Obj`
///    and push the value lane (lowered to `AttrGet`).
/// 3. Anything else disqualifies (a transient untyped receiver is
///    tolerated for a later iteration).
#[allow(clippy::too_many_arguments)]
fn infer_load_attr(
    code: &CodeObject,
    name: &str,
    recv: SE,
    i: usize,
    stack: &mut Vec<SE>,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
    probes: &mut Probes<'_>,
    ctor: &CtorState,
) -> Result<(), JitVerdict> {
    if name == "append" {
        if recv.ty.is_list() {
            stack.push(SE {
                recv: Some(i as u32),
                ..recv
            });
            return Ok(());
        }
        if !recv.ty.is_representable() {
            if let Some(slot) = recv.src {
                match (probes.list)(slot) {
                    // Empty list: definitely a list, lane pinned by the
                    // appended value at the CALL.
                    Some(JitType::Unknown) => {
                        stack.push(SE {
                            recv: Some(i as u32),
                            ..recv
                        });
                        return Ok(());
                    }
                    Some(elem) => {
                        let lty = JitType::list_of(elem)
                            .ok_or(JitVerdict::UnsupportedOpcode("append (elem lane)"))?;
                        set_local(local_types, slot, lty, changed)?;
                        stack.push(SE {
                            ty: lty,
                            recv: Some(i as u32),
                            ..recv
                        });
                        return Ok(());
                    }
                    // Not a list — fall through to the attribute path
                    // (an instance attribute literally named "append").
                    None => {}
                }
            }
        }
    }
    let Some((slot, path)) = obj_recv_ref(recv.ty, recv.src, recv.path, probes.paths) else {
        if !recv.ty.is_representable() {
            // Transient — tolerate; emission bails if never resolved.
            stack.push(SE::known(JitType::Unknown));
            return Ok(());
        }
        return Err(JitVerdict::UnsupportedOpcode("LOAD_ATTR receiver"));
    };
    let names = probes.paths.names(path);
    let probed = match (probes.attr)(slot, &names, name, false) {
        Some(l) if l != JitType::Unknown => Some(loaded_lane(code, i, l)),
        _ => None,
    };
    let lane = match probed {
        Some(l) => l,
        None => {
            // RFC 0073 WS1 — the receiver residue: the local has no
            // live (fully constructed) value to probe, but it was
            // bound from a burned-in constructor call. Resolve the
            // attribute against the class's post-construction
            // canonical shape; the value lane comes from the call's
            // own argument lanes.
            let fallback = if path.is_none() {
                ctor.field_lane(code, slot, name, probes)
                    .map(|(_, _, l)| l)
                    .or_else(|| ctor.stored_field(slot, name).map(|(_, l)| l))
                    .or_else(|| {
                        // RFC 0073 WS1 (element residue) — the local
                        // is element-derived from a live list: probe
                        // an exemplar element instead. `Unknown`
                        // (store-only new-key) is no evidence for a
                        // load.
                        let (root, names) = ctor.elem_root(slot, probes.paths)?;
                        (probes.attr)(root, &names, name, false)
                            .filter(|&l| l != JitType::Unknown)
                            .map(|l| loaded_lane(code, i, l))
                    })
            } else {
                None
            };
            match fallback {
                Some(JitType::Unknown) => {
                    // Field exists; its source value hasn't typed
                    // yet. Transient — tolerate for this iteration.
                    stack.push(SE::known(JitType::Unknown));
                    return Ok(());
                }
                Some(lane) => {
                    set_local(local_types, slot, JitType::Obj, changed)?;
                    stack.push(SE::known(lane));
                    return Ok(());
                }
                // Retriable: the probe found nothing to inspect (the
                // receiver local may simply be unbound in the
                // triggering activation).
                None => return Err(JitVerdict::ProbeMiss("LOAD_ATTR shape")),
            }
        }
    };
    if path.is_none() {
        set_local(local_types, slot, JitType::Obj, changed)?;
    }
    // RFC 0071 WS3 — an object-lane result extends the provenance
    // chain, so a later access through it can be probed (a chain past
    // the depth cap simply carries no provenance).
    let out_path = if matches!(lane, JitType::Obj | JitType::ListObj) {
        probes.paths.seg(path, slot, name)
    } else {
        None
    };
    stack.push(SE {
        path: out_path,
        ..SE::known(lane)
    });
    Ok(())
}

/// The lane an attribute load at `i` gives a value the probe found on
/// `lane`: a list keeps its own only where a typed access is what uses it
/// (see [`container_use`]), and is any object elsewhere.
fn loaded_lane(code: &CodeObject, i: usize, lane: JitType) -> JitType {
    let kept = match lane {
        // (A list of objects, where a loop steps it: see `iterated`.)
        JitType::ListObj => iterated(code, i),
        _ => !lane.is_list() || container_use(code, i),
    };
    if kept {
        lane
    } else {
        JitType::Obj
    }
}

/// Whether a loop steps what the instruction at `i` loads, itself or
/// through `enumerate`.
fn iterated(code: &CodeObject, i: usize) -> bool {
    let ins = &code.instructions;
    let op = |k: usize| ins.get(k).map(|x| x.op);
    match op(i + 1) {
        Some(OpCode::GetIter) => true,
        Some(OpCode::Call) => {
            ins[i + 1].arg == 1
                && op(i + 2) == Some(OpCode::GetIter)
                && i >= 3
                && ins[i - 2].op == OpCode::PushNull
                && ins[i - 3].op == OpCode::LoadGlobal
                && code
                    .names
                    .get(ins[i - 3].arg as usize)
                    .is_some_and(|n| n == "enumerate")
        }
        _ => false,
    }
}

/// Where the list `v` that a loop steps comes from: a local, or the
/// attribute chain off one that reaches it.
fn list_source(v: &SE, paths: &PathArena) -> Option<(u32, Option<u32>)> {
    match (v.path, v.src) {
        (Some(p), _) => Some((paths.root(p), Some(p))),
        (None, Some(src)) => Some((src, None)),
        (None, None) => None,
    }
}

/// Whether what the instruction at `i` loads is used as a container right
/// after: indexed, stored into, iterated, appended to, measured, or put in
/// a local.
fn container_use(code: &CodeObject, i: usize) -> bool {
    let ins = &code.instructions;
    // How many values stand over the loaded one, itself counted.
    let mut depth = 1i32;
    for (q, &x) in ins.iter().enumerate().skip(i + 1).take(24) {
        match x.op {
            OpCode::Nop => continue,
            OpCode::GetIter | OpCode::StoreFast if depth == 1 => return true,
            // (`self.xs[i] += v` copies the list and the index.)
            OpCode::CopyTop if depth == 2 && x.arg == 2 => return true,
            OpCode::BinarySubscr | OpCode::StoreSubscr if depth == 2 => return true,
            OpCode::LoadAttr | OpCode::LoadMethodAttr if depth == 1 => {
                return code
                    .names
                    .get(x.arg as usize)
                    .is_some_and(|n| n == "append");
            }
            OpCode::Call if depth == 1 => {
                // `len(self.xs)`: the callee and its null under the one
                // argument, whose load is an attribute's of a local.
                return x.arg == 1
                    && q == i + 1
                    && i >= 3
                    && ins[i - 2].op == OpCode::PushNull
                    && ins[i - 3].op == OpCode::LoadGlobal
                    && code
                        .names
                        .get(ins[i - 3].arg as usize)
                        .is_some_and(|n| n == "len");
            }
            _ => {}
        }
        match bound_expr_effect(code, x) {
            Some(effect) => depth += effect,
            None => return false,
        }
        if depth < 1 {
            return false;
        }
    }
    false
}

/// A generic list can box native scalars on append, and holds strings,
/// bytes, dictionaries and lists as they are. Typed lists keep their exact
/// element lane so later reads retain their existing guards.
fn append_lane_matches(elem: JitType, value: JitType) -> bool {
    elem == value || (elem == JitType::Obj && value.is_representable())
}

/// The element lane of a list that `value`s are appended to.
fn appended_lane(value: JitType) -> JitType {
    match value {
        JitType::Str | JitType::Bytes | JitType::Dict | JitType::Char => JitType::Obj,
        value => value,
    }
}

/// Have a tuple just made for the append that would come next go straight
/// into the list (see [`TOp::AppendTuple`]), and say whether it did.
fn append_tuple(stmts: &mut [TStmt], elem: JitType, keep: bool) -> bool {
    match stmts.last_mut() {
        Some(s) if elem == JitType::Obj => match s.op {
            TOp::BuildTuple { n } => {
                s.op = TOp::AppendTuple { n, keep };
                true
            }
            _ => false,
        },
        _ => false,
    }
}

/// Have an append whose value is a character just made a string make the
/// string itself, in one step.
fn append_char(stack: &mut [ESlot], stmts: &mut Vec<TStmt>, elem: JitType) {
    let made = stmts
        .last()
        .is_some_and(|s| matches!(s.op, TOp::CharToStr { depth: 0 }));
    if let (true, JitType::Obj, Some(v)) = (made, elem, stack.last_mut()) {
        if v.ty == JitType::Str {
            stmts.pop();
            v.ty = JitType::Char;
        }
    }
}

/// Infer one `list.append(v)` call. An untyped receiver (an empty
/// parameter list) is pinned by the value's lane; a fresh generic list
/// keeps its object element lane across scalar appends.
fn infer_append(
    recv: &SE,
    val: &SE,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
) -> Result<(), JitVerdict> {
    if let Some(elem) = recv.ty.elem_lane() {
        if val.ty.is_representable() {
            if !append_lane_matches(elem, val.ty) {
                return Err(JitVerdict::UnsupportedOpcode("append (value lane)"));
            }
        } else if let (Some(vs), true) = (val.src, elem != JitType::Obj) {
            set_local(local_types, vs, elem, changed)?;
        }
        return Ok(());
    }
    // Receiver lane pending (empty-list probe): pin it from the value.
    if val.ty.is_representable() {
        let lty = JitType::list_of(appended_lane(val.ty))
            .ok_or(JitVerdict::UnsupportedOpcode("append (value lane)"))?;
        if let Some(slot) = recv.src {
            set_local(local_types, slot, lty, changed)?;
        }
    }
    // Both untyped: transient; a later iteration resolves or emission
    // bails.
    Ok(())
}

/// If exactly one operand is an untyped live-in load and the other is a
/// concrete lane, infer the live-in's type.
fn resolve_pair(
    mut a: SE,
    mut b: SE,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
) -> (SE, SE) {
    if a.ty.is_representable() && !b.ty.is_representable() {
        if let Some(slot) = b.src {
            let _ = set_local(local_types, slot, a.ty, changed);
            b.ty = a.ty;
            b.src = None;
        }
    } else if b.ty.is_representable() && !a.ty.is_representable() {
        if let Some(slot) = a.src {
            let _ = set_local(local_types, slot, b.ty, changed);
            a.ty = b.ty;
            a.src = None;
        }
    }
    (a, b)
}

impl Plan {
    /// Whether local `slot` may hold a character as such.
    fn char_local(&self, slot: u32) -> bool {
        slot >= self.params && !self.no_chars.contains(&slot)
    }

    /// The lane of the variable `var` of a loop over a container of `kind`.
    fn step_lane(&self, kind: BufKind, var: u32) -> JitType {
        match kind.elem() {
            JitType::Char if !self.char_local(var) => JitType::Str,
            lane => lane,
        }
    }

    /// How many of the top entries `ins` can't take as characters: an
    /// operation that isn't listed takes none.
    /// (`marks`, from the top down: `ord()` does.)
    fn no_char_operands(
        &self,
        ins: weavepy_compiler::Instruction,
        mut marks: impl Iterator<Item = Option<CalleeMark>>,
    ) -> usize {
        let arg = ins.arg as usize;
        match ins.op {
            OpCode::Nop
            | OpCode::Resume
            | OpCode::NotTaken
            | OpCode::LoadConst
            | OpCode::LoadSmallInt
            | OpCode::LoadGlobal
            | OpCode::LoadFast
            | OpCode::LoadDeref
            | OpCode::PushNull
            | OpCode::CopyTop
            | OpCode::Swap
            | OpCode::PopTop
            | OpCode::EndFor
            | OpCode::PopIter => 0,
            OpCode::StoreFast => usize::from(!self.char_local(ins.arg)),
            OpCode::UnaryOp | OpCode::ToBool | OpCode::LoadAttr | OpCode::LoadMethodAttr => 1,
            OpCode::CompareOp
            | OpCode::BinaryOp
            | OpCode::BinarySubscr
            | OpCode::IsOp
            | OpCode::ContainsOp => 2,
            OpCode::StoreSubscr => 3,
            OpCode::Call
                if arg == 1
                    && marks
                        .by_ref()
                        .take(3)
                        .flatten()
                        .any(|m| m.kind == MarkKind::Pure(PureFn::Ord)) =>
            {
                0
            }
            OpCode::Call => arg + 2,
            OpCode::CallKw => arg + 3,
            _ => usize::MAX,
        }
    }
}

/// How many of the top entries the terminator at `last` takes, or hands to
/// the blocks after it, as strings where they're characters: all of them,
/// but for the branch of a comparison, which leaves what's below its
/// condition as it is on both ways (`'a' <= s[i] <= 'z'`).
fn no_chars_after(code: &CodeObject, last: usize) -> usize {
    let ins = &code.instructions;
    match ins[last].op {
        OpCode::PopJumpIfFalse | OpCode::PopJumpIfTrue
            if last > 0 && ins[last - 1].op == OpCode::CompareOp =>
        {
            1
        }
        OpCode::ReturnValue
        | OpCode::PopJumpIfFalse
        | OpCode::PopJumpIfTrue
        | OpCode::PopJumpIfNone
        | OpCode::PopJumpIfNotNone
        | OpCode::JumpForward
        | OpCode::JumpBackward
        | OpCode::ForIter
        | OpCode::RaiseVarargs
        | OpCode::LoadCommonConstant
        | OpCode::YieldValue => usize::MAX,
        // (Not a terminator: its own operands, then what it leaves.)
        _ => 0,
    }
}

/// Type the characters among the top `n` entries as the strings emission
/// makes of them (see [`emit_chars_to_strs`]).
fn chars_to_strs(stack: &mut [SE], n: usize) {
    for v in stack.iter_mut().rev().take(n) {
        if v.ty == JitType::Char {
            *v = SE::known(JitType::Str);
        }
    }
}

/// Make strings of the characters among the top `n` entries.
fn emit_chars_to_strs(stack: &mut [ESlot], stmts: &mut Vec<TStmt>, pc: u32, n: usize) {
    let mut depth = 0u8;
    for v in stack.iter_mut().rev().take(n) {
        if v.ty == JitType::Char {
            *v = ESlot::val(JitType::Str);
            stmts.push(TStmt {
                pc,
                op: TOp::CharToStr { depth },
            });
        }
        depth = depth.saturating_add(u8::from(v.has_native()));
    }
}

/// The method that compiled code runs on a character itself, a test
/// (`c.isdigit()`) or a change of case, that the instruction at `i` loads
/// for the call right after it.
fn char_test(code: &CodeObject, i: usize) -> Option<StrMethod> {
    let [load, call] = code.instructions.get(i..i + 2)? else {
        return None;
    };
    if load.op != OpCode::LoadMethodAttr || call.op != OpCode::Call || call.arg != 0 {
        return None;
    }
    let method = StrMethod::from_name(code.names.get(load.arg as usize)?)?;
    let cases = matches!(method, StrMethod::Upper | StrMethod::Lower);
    (cases || method.ascii_set().is_some()).then_some(method)
}

/// The lane of what [`char_test`]'s method gives.
fn char_test_lane(method: StrMethod) -> JitType {
    match method {
        StrMethod::Upper | StrMethod::Lower => JitType::Char,
        _ => JitType::Bool,
    }
}

/// The ASCII characters in the constant that the `CONTAINS_OP` at `i` looks
/// a character up in: a string, or a tuple of values. (`None` too where the
/// constant holds other characters.)
fn char_set(code: &CodeObject, i: usize, stack: &[ESlot], stmts: &[TStmt]) -> Option<[u64; 2]> {
    let [.., item, _] = stack else {
        return None;
    };
    if code.instructions[i].op != OpCode::ContainsOp || item.ty != JitType::Char {
        return None;
    }
    let last = stmts.last().filter(|s| s.pc as usize + 1 == i)?;
    let mut set = [0u64; 2];
    let mut add = |c: char| {
        let c = u32::from(c);
        *set.get_mut(c as usize / 64)? |= 1 << (c % 64);
        Some(())
    };
    match last.op {
        TOp::PushConstStr { idx } => {
            let Some(Constant::Str(text)) = code.constants.get(idx as usize) else {
                return None;
            };
            text.chars().try_for_each(add)?;
        }
        TOp::PushConstTuple { idx } => {
            let Some(Constant::Tuple(items)) = code.constants.get(idx as usize) else {
                return None;
            };
            for item in items {
                // (No other constant equals a string of one character.)
                if let Constant::Str(text) = item {
                    let mut chars = text.chars();
                    if let (Some(c), None) = (chars.next(), chars.next()) {
                        add(c)?;
                    }
                }
            }
        }
        _ => return None,
    }
    Some(set)
}

/// Whether the two operands of a comparison are characters, at least one of
/// them read as one: the other may be a one-character constant, which
/// becomes its code point where it was pushed. Characters order as strings
/// do.
fn char_operands(code: &CodeObject, stack: &[ESlot], stmts: &mut [TStmt]) -> bool {
    let [.., a, b] = stack else {
        return false;
    };
    let as_char = |s: &ESlot| -> Option<Option<(usize, u32)>> {
        if s.ty == JitType::Char {
            return Some(None);
        }
        let at = s.char_const? as usize;
        let TOp::PushConstStr { idx } = stmts.get(at)?.op else {
            return None;
        };
        match code.constants.get(idx as usize)? {
            Constant::Str(text) => Some(Some((at, u32::from(text.chars().next()?)))),
            _ => None,
        }
    };
    if a.ty != JitType::Char && b.ty != JitType::Char {
        return false;
    }
    let (Some(a), Some(b)) = (as_char(a), as_char(b)) else {
        return false;
    };
    for (at, c) in [a, b].into_iter().flatten() {
        stmts[at].op = TOp::PushConstChar(c);
    }
    true
}

/// Assign a local's lane, enforcing single-type stability.
fn set_local(
    local_types: &mut [Option<JitType>],
    slot: u32,
    ty: JitType,
    changed: &mut bool,
) -> Result<(), JitVerdict> {
    let cell = local_types
        .get_mut(slot as usize)
        .ok_or(JitVerdict::TypeUnknown)?;
    match *cell {
        None => {
            *cell = Some(ty);
            *changed = true;
            Ok(())
        }
        Some(existing) if existing == ty => Ok(()),
        Some(existing) if existing == JitType::Char || ty == JitType::Char => {
            Err(JitVerdict::CharLocal(slot))
        }
        Some(_) => Err(JitVerdict::NonUniformLocal(slot)),
    }
}

/// Result lane of a binary arithmetic op, given operand lanes. An
/// `Unknown` operand yields `Unknown` — a later inference iteration may
/// resolve it, and emission bails if it never does.
fn bin_result_type(kind: ArithKind, a: JitType, b: JitType) -> Result<JitType, JitVerdict> {
    if !a.is_representable() || !b.is_representable() {
        return Ok(JitType::Unknown);
    }
    if let Some(depth) = integer_operand_guard(a, b) {
        // The generic operand must be an exact machine-sized integer.
        // Emission guards it at BINARY_OP, after any producing call.
        return bin_result_type(
            kind,
            if depth == 1 { JitType::Int } else { a },
            if depth == 0 { JitType::Int } else { b },
        );
    }
    if float_operand_guard(a, b).is_some() {
        // The opaque operand is guarded as a float (or a promoted int)
        // at emission, so the operation runs on the float lanes.
        return bin_result_type(kind, JitType::Float, JitType::Float);
    }
    let a_int = a.is_integral();
    let b_int = b.is_integral();
    if a_int && b_int {
        match kind {
            // (`int ** int` that goes big, or float for a negative
            // exponent, leaves for the interpreter: see
            // `runtime::int_pow`.)
            ArithKind::TrueDiv => Ok(JitType::Float),
            ArithKind::And | ArithKind::Or | ArithKind::Xor => {
                // bool∘bool stays a bool in Python (the lanes' 0 and 1
                // combine to 0 or 1).
                if a == JitType::Bool && b == JitType::Bool {
                    Ok(JitType::Bool)
                } else {
                    Ok(JitType::Int)
                }
            }
            _ => Ok(JitType::Int),
        }
    } else if a == JitType::Float && b == JitType::Float {
        // Float∘float: RFC 0069 WS2 adds floor-div / mod (lowered
        // through the Python-semantics helpers with a zero-divisor
        // deopt); bit ops stay illegal on floats.
        match kind {
            ArithKind::Add
            | ArithKind::Sub
            | ArithKind::Mul
            | ArithKind::TrueDiv
            | ArithKind::FloorDiv
            | ArithKind::Mod
            | ArithKind::Pow => Ok(JitType::Float),
            _ => Err(JitVerdict::UnsupportedOpcode("float bitop")),
        }
    } else if (a.is_integral() && b == JitType::Float) || (a == JitType::Float && b.is_integral()) {
        // Mixed integral/float (RFC 0058 WS4): the integral operand is
        // promoted with the same `as f64` cast the interpreter
        // applies, so only the unguarded-promotion op set is legal.
        match kind {
            ArithKind::Add
            | ArithKind::Sub
            | ArithKind::Mul
            | ArithKind::TrueDiv
            | ArithKind::Pow => Ok(JitType::Float),
            _ => Err(JitVerdict::UnsupportedOpcode("mixed floordiv/mod/bitop")),
        }
    } else if a == JitType::Str {
        // RFC 0073 WS3 — guarded exact-`str` `+` (the
        // `BINARY_OP_ADD_UNICODE` shape). RFC 0074 WS5 — `str % x`
        // formats through the interpreter core; any plain rhs lane
        // admits (a tuple literal rides an Obj pin), and the result
        // is required exact-`str` (a surprise parks and deopts after
        // the op — formatting side effects never re-run).
        match kind {
            ArithKind::Add if b == JitType::Str => Ok(JitType::Str),
            ArithKind::Mod => Ok(JitType::Str),
            _ => Err(JitVerdict::UnsupportedOpcode("str binop")),
        }
    } else {
        Err(JitVerdict::MixedArithTypes)
    }
}

/// Move a native method site's load guard to its call: when every
/// statement emitted since the site's `GuardMethod` (at `load_pc`, in
/// this block) is a plain local, constant, or scalar-arithmetic
/// operation, no code can have run between the load and the call, so the
/// call helper may check the receiver itself. The load keeps only the
/// inline `None` fence. Returns whether the guard moved.
fn defer_method_guard(stmts: &mut [TStmt], load_pc: u32) -> bool {
    for k in (0..stmts.len()).rev() {
        match stmts[k].op {
            TOp::GuardMethod { .. } if stmts[k].pc == load_pc => {
                stmts[k].op = TOp::GuardNotNone;
                return true;
            }
            TOp::LoadLocal(_)
            | TOp::PushConstInt(_)
            | TOp::PushConstFloat(_)
            | TOp::PushConstBool(_)
            | TOp::PushNone
            | TOp::IntArith(_)
            | TOp::FloatArith(_)
            | TOp::IntNeg
            | TOp::FloatNeg
            | TOp::IntInvert
            | TOp::IntToFloatTos { .. }
            | TOp::IntToFloatSecond { .. }
            | TOp::UnboxInt { .. } => {}
            _ => return false,
        }
    }
    false
}

/// How a container operand of `code` holds its items, when compiled code
/// can index it directly (see [`Probes::buf`]).
///
/// A tuple's numbers are a property of the value, not of its type, so one
/// in a local counts only where nothing in a loop assigns the local: a
/// `for row in rows:` over rows of ints and floats would leave compiled
/// code at every other row.
fn buf_container(code: &CodeObject, cont: &SE, probes: &mut Probes<'_>) -> Option<BufKind> {
    if cont.ty == JitType::Bytes {
        return Some(BufKind::Bytes);
    }
    if cont.ty == JitType::Str {
        return Some(BufKind::Str);
    }
    if !matches!(cont.ty, JitType::Obj | JitType::Unknown) {
        return None;
    }
    if let Some(name) = cont.global {
        return (probes.buf)(PY_CALLEE_GLOBAL | name, &[]);
    }
    let (slot, path) = obj_recv_ref(cont.ty, cont.src, cont.path, probes.paths)?;
    let names = probes.paths.names(path);
    let kind = (probes.buf)(slot, &names)?;
    if kind.is_tuple() && assigned_in_loop(code, slot) {
        return None;
    }
    Some(kind)
}

/// [`buf_container`] of what a loop is about to step.
fn steppable(code: &CodeObject, v: &SE, probes: &mut Probes<'_>) -> Option<BufKind> {
    buf_container(code, v, probes).filter(|k| k.steps())
}

/// Whether an instruction inside a loop of `code` stores local `slot`.
fn assigned_in_loop(code: &CodeObject, slot: u32) -> bool {
    let ins = &code.instructions;
    ins.iter().enumerate().any(|(i, x)| {
        x.op == OpCode::StoreFast
            && x.arg == slot
            && ins.iter().enumerate().skip(i).any(|(j, back)| {
                back.op == OpCode::JumpBackward
                    && backward_target(j, back.arg).is_some_and(|to| to <= i)
            })
    })
}

/// An emission-time operand's lane and where it's from, as inference has
/// them.
fn se_of(cont: &ESlot) -> SE {
    SE {
        src: cont.src,
        path: cont.path,
        global: cont.global,
        ..SE::known(cont.ty)
    }
}

/// [`buf_container`] of an emission-time operand, and where it's from.
fn buf_operand(
    code: &CodeObject,
    plan: &Plan,
    cont: &ESlot,
    probes: &mut Probes<'_>,
) -> Option<(BufKind, BufSrc)> {
    let kind = buf_container(code, &se_of(cont), probes)?;
    let src = match (cont.global, cont.path, cont.src) {
        (Some(name), ..) => plan
            .obj_globals
            .get(&name)
            .map_or(BufSrc::Other, |&(token, _)| BufSrc::Global(token)),
        (None, None, Some(slot)) => BufSrc::Local(slot),
        _ => BufSrc::Other,
    };
    Some((kind, src))
}

/// Type the untyped local a [`buf_container`] operand came from.
fn settle_buf(
    cont: &SE,
    kind: BufKind,
    local_types: &mut [Option<JitType>],
    changed: &mut bool,
) -> Result<(), JitVerdict> {
    if let (JitType::Unknown, None, None, Some(slot)) = (cont.ty, cont.path, cont.global, cont.src)
    {
        let lane = match kind {
            BufKind::Bytes => JitType::Bytes,
            BufKind::Str => JitType::Str,
            _ => JitType::Obj,
        };
        set_local(local_types, slot, lane, changed)?;
    }
    Ok(())
}

/// The burned `__getitem__` resolution for a subscript container on the
/// object lane (or an untyped local): the root local and the embedder's
/// method probe, when the class resolves the dunder to a native leaf
/// method (`deque.__getitem__`). Python-level `__getitem__` methods stay
/// out: the helper calls the native body directly.
fn native_getitem(cont: &SE, probes: &mut Probes<'_>) -> Option<(u32, MethodResolution)> {
    if !matches!(cont.ty, JitType::Obj | JitType::Unknown) {
        return None;
    }
    let (slot, path) = obj_recv_ref(cont.ty, cont.src, cont.path, probes.paths)?;
    let names = probes.paths.names(path);
    let res = (probes.method)(slot, &names, "__getitem__")?;
    res.native.then_some((slot, res))
}

/// Fuse an integer consumer at `pc` into the object-lane producer that
/// ran immediately before it (the instruction at `pc - 1`): the producer
/// then hands over an exact `int` unboxed, and anything else leaves
/// through the producer's own completed-result exit (a generic call or a
/// native method parks its result and resumes here; a pure native
/// subscript is simply re-executed by the interpreter). Returns whether
/// the producer took the consumer's guard. `native` admits a burned-in
/// method call, which only a native method's hinted result asks for.
fn fuse_int_result(stmts: &mut [TStmt], pc: u32, native: bool) -> bool {
    let Some(previous) = stmts.last_mut() else {
        return false;
    };
    if previous.pc.checked_add(1) != Some(pc) {
        return false;
    }
    match &mut previous.op {
        TOp::CallDyn { int_result, .. } | TOp::ObjGetItem { int_result, .. } => {
            *int_result = true;
            true
        }
        TOp::CallMethod { ret, .. } if native && *ret == MethodRet::Scalar(JitType::Obj) => {
            *ret = MethodRet::Scalar(JitType::Int);
            true
        }
        _ => false,
    }
}

/// [`fuse_int_result`]'s float counterpart: a method call immediately
/// before a float guard at `pc` hands over an exact `float` unboxed
/// (stricter than the guard's promotion, never looser), and anything
/// else leaves through the call's completed-result exit.
fn fuse_float_result(stmts: &mut [TStmt], pc: u32) -> bool {
    let Some(previous) = stmts.last_mut() else {
        return false;
    };
    if previous.pc.checked_add(1) != Some(pc) {
        return false;
    }
    match &mut previous.op {
        TOp::CallMethod { ret, .. } if *ret == MethodRet::Scalar(JitType::Obj) => {
            *ret = MethodRet::Scalar(JitType::Float);
            true
        }
        _ => false,
    }
}

/// Whether `a op b` at `i`, an object by an integer, isn't a number's
/// arithmetic after all: the object is a buffer now, or the local the
/// result goes into holds one (`buf = self.pad * n`).
fn repeats_buffer(code: &CodeObject, i: usize, a: &SE, b: &SE, probes: &mut Probes<'_>) -> bool {
    let object = match integer_operand_guard(a.ty, b.ty) {
        Some(0) => b,
        Some(_) => a,
        None => return false,
    };
    buf_container(code, object, probes).is_some()
        || code
            .instructions
            .get(i + 1)
            .is_some_and(|x| x.op == OpCode::StoreFast && (probes.buf)(x.arg, &[]).is_some())
}

/// The lane of a [`TOp::DynBinary`]'s result: an object, but for the
/// operators whose operands' lanes settle its type.
fn dyn_binary_lane(kind: ArithKind, a: JitType, b: JitType) -> JitType {
    match (kind, a, b) {
        (ArithKind::Mul, seq @ (JitType::Bytes | JitType::Str), n)
        | (ArithKind::Mul, n, seq @ (JitType::Bytes | JitType::Str))
            if n.is_integral() =>
        {
            seq
        }
        (ArithKind::Add, JitType::Bytes, JitType::Bytes) => JitType::Bytes,
        _ => JitType::Obj,
    }
}

/// An integral peer provides a useful speculative lane for an opaque
/// operand. Two opaque operands have no such evidence and stay generic
/// unless one is a native container element (see [`SE::num_hint`]).
/// The depth is measured from TOS, so only 0 and 1 can be returned.
fn integer_operand_guard(a: JitType, b: JitType) -> Option<u8> {
    if a.is_integral() && b == JitType::Obj {
        Some(0)
    } else if a == JitType::Obj && b.is_integral() {
        Some(1)
    } else {
        None
    }
}

/// A `float` peer gives an opaque operand a float lane to speculate on:
/// emission guards it with [`TOp::UnboxFloat`], which also promotes an
/// exact `int` the way Python's mixed arithmetic does. The depth is
/// measured from TOS.
fn float_operand_guard(a: JitType, b: JitType) -> Option<u8> {
    if a == JitType::Float && b == JitType::Obj {
        Some(0)
    } else if a == JitType::Obj && b == JitType::Float {
        Some(1)
    } else {
        None
    }
}

/// Whether the `for` loop headed at `head` iterates a constant tuple of
/// fewer than [`MIN_REGION_TRIPS`] items.
fn short_const_loop(code: &CodeObject, head: usize) -> bool {
    let ins = &code.instructions;
    head >= 2
        && ins[head - 1].op == OpCode::GetIter
        && ins[head - 2].op == OpCode::LoadConst
        && matches!(
            code.constants.get(ins[head - 2].arg as usize),
            Some(Constant::Tuple(items)) if items.len() < MIN_REGION_TRIPS
        )
}

/// The fewest iterations an OSR-only region loop is worth entering for
/// (the embedder checks the live iterator against it, see
/// [`TFunc::region_roots`]).
pub const MIN_REGION_TRIPS: usize = 8;

/// Whether operands on lanes `a` and `b` can take the generic operation
/// lanes ([`TOp::DynBinary`], [`TOp::DynCompare`]): both marshal into the
/// helper's buffer.
fn dyn_op_ok(a: JitType, b: JitType) -> bool {
    a.is_representable() && b.is_representable()
}

/// The result lane of a generic comparison: `bool` when the oparg asks
/// for the truth of the result, the object itself otherwise.
fn dyn_compare_lane(arg: u32) -> JitType {
    if arg & COMPARE_OP_TO_BOOL_FLAG != 0 {
        JitType::Bool
    } else {
        JitType::Obj
    }
}

/// Validate comparison operand lanes. Same-lane always works; mixed
/// integral/float works via a *guarded* promotion (the interpreter
/// compares exactly, so the JIT deopts when the int exceeds ±2^53).
fn cmp_check(kind: CmpKind, a: JitType, b: JitType) -> Result<(), JitVerdict> {
    if !a.is_representable() || !b.is_representable() {
        return Ok(());
    }
    // An object compared with an integral operand is guarded to be an
    // exact machine-sized `int` (see `integer_operand_guard`).
    if integer_operand_guard(a, b).is_some() || float_operand_guard(a, b).is_some() {
        return Ok(());
    }
    if (a.is_integral() || a == JitType::Float) && (b.is_integral() || b == JitType::Float) {
        return Ok(());
    }
    // RFC 0071 WS6 — `str` equality (only) rides the pinned lane.
    if a == JitType::Str && b == JitType::Str && matches!(kind, CmpKind::Eq | CmpKind::Ne) {
        return Ok(());
    }
    Err(JitVerdict::MixedArithTypes)
}

/// Result lane of a unary op.
fn unary_result_type(kind: UnaryKind, a: JitType) -> Result<JitType, JitVerdict> {
    if !a.is_representable() {
        return Ok(JitType::Unknown);
    }
    match kind {
        UnaryKind::Not => Ok(JitType::Bool),
        UnaryKind::Neg | UnaryKind::Invert => {
            if a.is_integral() {
                Ok(JitType::Int)
            } else if matches!(kind, UnaryKind::Neg) && a == JitType::Float {
                Ok(JitType::Float)
            } else {
                // The interpreter's own unary operation (`TOp::DynUnary`).
                Ok(JitType::Obj)
            }
        }
        UnaryKind::Pos => {
            if a == JitType::Float {
                Ok(JitType::Float)
            } else if a == JitType::Int {
                Ok(JitType::Int)
            } else {
                Ok(JitType::Obj)
            }
        }
    }
}

fn bin_kind(arg: u32) -> Result<ArithKind, JitVerdict> {
    // RFC 0069: augmented assignments (`x += y`) set BINARY_OP_INPLACE_FLAG
    // on the same operator byte. Every lane the JIT actually lowers
    // arithmetic for is an immutable scalar (int / float / bool — anything
    // else is rejected by `bin_result_type` / `lower_bin`), and immutable
    // scalars have no `__iadd__`: the interpreter's in-place dispatch falls
    // back to the plain operator. Stripping the flag is therefore exact.
    let k = match arg & !BINARY_OP_INPLACE_FLAG {
        x if x == BinOpKind::Add as u32 => ArithKind::Add,
        x if x == BinOpKind::Sub as u32 => ArithKind::Sub,
        x if x == BinOpKind::Mult as u32 => ArithKind::Mul,
        x if x == BinOpKind::Div as u32 => ArithKind::TrueDiv,
        x if x == BinOpKind::FloorDiv as u32 => ArithKind::FloorDiv,
        x if x == BinOpKind::Mod as u32 => ArithKind::Mod,
        x if x == BinOpKind::BitOr as u32 => ArithKind::Or,
        x if x == BinOpKind::BitXor as u32 => ArithKind::Xor,
        x if x == BinOpKind::BitAnd as u32 => ArithKind::And,
        x if x == BinOpKind::Pow as u32 => ArithKind::Pow,
        x if x == BinOpKind::LShift as u32 => ArithKind::Shl,
        x if x == BinOpKind::RShift as u32 => ArithKind::Shr,
        _ => return Err(JitVerdict::UnsupportedOpcode("BINARY_OP kind")),
    };
    Ok(k)
}

/// The stack depth a `COPY n` reads (1 = TOS), checked against the
/// modeled stack. The interpreter treats `COPY 0` like `COPY 1`.
fn copy_depth(arg: u32, stack_len: usize) -> Result<usize, JitVerdict> {
    let depth = (arg.max(1)) as usize;
    if depth > stack_len {
        return Err(JitVerdict::StackUnderflow);
    }
    Ok(depth)
}

fn cmp_kind(arg: u32) -> Result<CmpKind, JitVerdict> {
    // Bit 4 asks for a `bool` result; the typed comparisons the JIT
    // emits already produce one.
    let k = match arg & !COMPARE_OP_TO_BOOL_FLAG {
        x if x == CompareKind::Lt as u32 => CmpKind::Lt,
        x if x == CompareKind::LtE as u32 => CmpKind::Le,
        x if x == CompareKind::Eq as u32 => CmpKind::Eq,
        x if x == CompareKind::NotEq as u32 => CmpKind::Ne,
        x if x == CompareKind::Gt as u32 => CmpKind::Gt,
        x if x == CompareKind::GtE as u32 => CmpKind::Ge,
        _ => return Err(JitVerdict::UnsupportedOpcode("COMPARE_OP kind")),
    };
    Ok(k)
}

fn unary_kind(arg: u32) -> Result<UnaryKind, JitVerdict> {
    let k = match arg {
        x if x == UnaryKind::Pos as u32 => UnaryKind::Pos,
        x if x == UnaryKind::Neg as u32 => UnaryKind::Neg,
        x if x == UnaryKind::Not as u32 => UnaryKind::Not,
        x if x == UnaryKind::Invert as u32 => UnaryKind::Invert,
        _ => return Err(JitVerdict::UnsupportedOpcode("UNARY_OP kind")),
    };
    Ok(k)
}

/// One emission-stack entry: a native lane, or an open callee marker
/// (present on the *interpreter's* stack but never the native one).
/// RFC 0065 WS5 adds `src` (receiver-slot provenance for attribute
/// sites), `recv` (an erased `.append` receiver: native holds the pin,
/// the interpreter holds the bound method), and `poison` (`append`'s
/// `None` result: on the interpreter stack only, consumed by
/// `POP_TOP`). RFC 0069 adds `method` (WS1 — a receiver pin carrying
/// its resolved method), `math_mod` (WS2 — the erased `math` module),
/// and `none_const` (WS1 — the `None` constant feeding a
/// `RETURN_VALUE`).
#[derive(Clone, Copy)]
struct ESlot {
    ty: JitType,
    callee: Option<CalleeMark>,
    src: Option<u32>,
    /// RFC 0071 WS3 — attribute-path provenance (see [`SE::path`]).
    path: Option<u32>,
    recv: Option<u32>,
    /// RFC 0069 WS1 — a pinned receiver re-marked with its resolved
    /// method between the method-form load and the `CALL`.
    method: Option<MethodMark>,
    /// RFC 0069 WS2 — the erased `math` module:
    /// `(name_idx, load_pc, interp_depth)`. Interpreter-stack only,
    /// consumed by the immediately following intrinsic load.
    math_mod: Option<(u32, u32, u32)>,
    poison: bool,
    /// RFC 0068 — a `PUSH_NULL` self-or-null marker (`Unbound` on the
    /// interpreter stack, never native), consumed by its `CALL`.
    /// RFC 0074 WS2 — carries `(birth pc, interp depth)` so an
    /// opaque-call consumer can record the null span (burned-mark
    /// consumers rebuild their marker through their own spans and
    /// ignore it).
    null: Option<(u32, u32)>,
    /// RFC 0069 WS1 — the `None` constant, consumable solely by
    /// `RETURN_VALUE`.
    none_const: bool,
    /// RFC 0071 WS4 — an erased `BUILD_SLICE` result (see
    /// [`SE::slice`]).
    slice: Option<(bool, bool)>,
    /// The slice marker came from CPython 3.14's folded `LOAD_CONST
    /// slice(...)` rather than a `BUILD_SLICE`: the deopt spill at
    /// the consumer carries no bounds (see [`TOp::ListSlice`]).
    const_slice: bool,
    /// RFC 0073 WS3 — a pinned `str` receiver carrying a burned-in
    /// native method (see [`SE::str_method`]).
    str_method: Option<StrMethodMark>,
    /// See [`SE::num_hint`].
    num_hint: bool,
    /// See [`SE::global`].
    global: Option<u32>,
    /// The statement of this block that pushed the entry, a one-character
    /// string constant: comparing it with a character makes it one.
    char_const: Option<u32>,
}

impl ESlot {
    fn val(ty: JitType) -> ESlot {
        ESlot {
            ty,
            callee: None,
            src: None,
            path: None,
            recv: None,
            method: None,
            math_mod: None,
            poison: false,
            null: None,
            none_const: false,
            slice: None,
            const_slice: false,
            str_method: None,
            num_hint: false,
            global: None,
            char_const: None,
        }
    }

    fn is_plain(&self) -> bool {
        self.callee.is_none()
            && self.recv.is_none()
            && self.method.is_none()
            && self.str_method.is_none()
            && self.math_mod.is_none()
            && !self.poison
            && self.null.is_none()
            && !self.none_const
            && self.slice.is_none()
    }

    /// `true` when this entry occupies a *native* stack position
    /// (plain values, plus the `.append`/method receiver pins). The
    /// other marker kinds live only on the interpreter's stack.
    fn has_native(&self) -> bool {
        self.is_plain() || self.recv.is_some() || self.method.is_some() || self.str_method.is_some()
    }
}

/// Pop an emission-stack value that must be a plain lane (not a callee
/// marker, an `.append` receiver, or `append`'s poison result).
fn pop_val(stack: &mut Vec<ESlot>) -> Result<JitType, JitVerdict> {
    let s = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
    if !s.is_plain() {
        return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
    }
    Ok(s.ty)
}

/// Mutable side outputs of the emission pass shared across blocks.
struct EmitOut {
    max_stack: u32,
    callee_spans: Vec<CalleeSpanMeta>,
    /// RFC 0065 WS5 — erased `len` builtins (guard-snapshot object,
    /// `live_to` = pc after the `CALL`).
    len_spans: Vec<CalleeSpanMeta>,
    /// RFC 0065 WS5 / RFC 0069 WS1 — erased bound-method receivers
    /// (`.append` and burned-in method sites).
    method_spans: Vec<MethodSpanMeta>,
    /// RFC 0065 WS5 — burned-in attribute-access sites, in `site`
    /// token order.
    attr_sites: Vec<AttrSiteMeta>,
    /// RFC 0069 WS1 — burned-in method-call sites, indexed by the
    /// embedder's probe token (a gap means a token the probe issued
    /// but no surviving site uses — rejected after emission).
    method_sites: Vec<Option<MethodSiteMeta>>,
    /// RFC 0073 WS3 — burned-in native `str`-method sites,
    /// deduplicated by method (statically resolved — no probe
    /// tokens).
    str_method_sites: Vec<StrMethod>,
    /// RFC 0073 WS3 — erased `str`-method receiver spans (`token`
    /// indexes [`Self::str_method_sites`]).
    str_method_spans: Vec<MethodSpanMeta>,
    /// RFC 0069 WS2 — math-intrinsic guards, deduplicated by
    /// `(name, attr)`, in first-use order ([`TOp::MathIntrinsic`]
    /// spans index this).
    math_guards: Vec<MathGuardMeta>,
    /// RFC 0069 WS2 — erased math-intrinsic callables (`token`
    /// indexes [`Self::math_guards`], `live_to` = pc after the
    /// `CALL`).
    math_spans: Vec<CalleeSpanMeta>,
    /// RFC 0074 WS2 — self-or-null `Unbound` markers of opaque-call
    /// sites (`token` unused, `live_to` = the consuming `CALL` pc).
    null_spans: Vec<CalleeSpanMeta>,
    /// The pcs of `CallDyn`s whose callee is a Python function (see
    /// [`TFunc::py_dyn_calls`]).
    py_dyn_calls: Vec<u32>,
    /// See [`TFunc::leaf_calls`].
    leaf_calls: Vec<u32>,
    max_call_args: u32,
    /// RFC 0073 WS1 — per-loop interpreter depth of the erased
    /// iterator, keyed by the loop span's `live_from` pc (recorded at
    /// the `FOR_ITER` emission; the comprehension pre-header stub span
    /// records one slot lower). Keyed so block re-emission stays
    /// idempotent.
    loop_depths: HashMap<u32, u32>,
    /// Interpreter depths of erased `range` loads ahead of expression
    /// bounds (see `Plan::range_spans`), by pc.
    range_depths: HashMap<usize, u32>,
    /// RFC 0073 WS1 — inlined-comprehension saved-target spans, keyed
    /// by the comprehension's `FOR_ITER` pc.
    comp_saved: HashMap<(u32, u32), CompSavedMeta>,
}

/// Seed a successor's emission entry stack (first predecessor wins —
/// the inference fixpoint already proved every in-edge agrees on the
/// boundary shape, so later predecessors are redundant).
fn seed_entry(emit_entries: &mut [Option<Vec<ESlot>>], succ: usize, stack: &[ESlot]) {
    if emit_entries[succ].is_none() {
        let mut stack = stack.to_vec();
        stack.iter_mut().for_each(|s| s.char_const = None);
        emit_entries[succ] = Some(stack);
    }
}

/// Emit the typed IR for one block, starting from its (propagated)
/// entry stack, with all local types now known. Seeds each successor's
/// entry stack in `emit_entries` (RFC 0069 WS2 — boundary values).
#[allow(clippy::too_many_arguments)]
fn emit_block(
    code: &CodeObject,
    b: &RawBlock,
    plan: &Plan,
    local_types: &[Option<JitType>],
    ret_lane: Option<JitType>,
    compact: &HashMap<usize, BlockId>,
    entry: Vec<ESlot>,
    emit_entries: &mut [Option<Vec<ESlot>>],
    out: &mut EmitOut,
    probes: &mut Probes<'_>,
    ctor: &CtorState,
) -> Result<TBlock, JitVerdict> {
    // The lowered block parameters: one per *native* entry value
    // (interpreter-only markers occupy no machine slot).
    let mut entry_stack: Vec<JitType> = Vec::with_capacity(entry.len());
    for s in &entry {
        if s.has_native() {
            if !s.ty.is_representable() {
                FAIL_PC.with(|c| c.set(Some(b.start)));
                return Err(JitVerdict::TypeUnknown);
            }
            entry_stack.push(s.ty);
        }
    }
    if plan.cold.contains(&b.start) {
        out.max_stack = out.max_stack.max(entry.len() as u32);
        return Ok(TBlock {
            entry_stack,
            stmts: Vec::new(),
            term: TTerm::Deopt { pc: b.start as u32 },
        });
    }
    let mut stack: Vec<ESlot> = entry;
    let mut stmts: Vec<TStmt> = Vec::new();
    out.max_stack = out.max_stack.max(stack.len() as u32);

    for i in b.start..(b.end - 1) {
        emit_instr(
            code,
            i,
            plan,
            local_types,
            ret_lane,
            &mut stack,
            &mut stmts,
            out,
            probes,
            ctor,
        )
        .inspect_err(|e| {
            FAIL_PC.with(|c| c.set(Some(i)));
            if std::env::var_os("WEAVEPY_JIT_TRACE_PC").is_some() {
                eprintln!(
                    "jit emit fail {:?} pc {} {:?}: {:?}",
                    code.name, i, code.instructions[i].op, e
                );
            }
        })?;
    }

    let last = b.end - 1;
    let ins = code.instructions[last];
    let n = no_chars_after(code, last);
    emit_chars_to_strs(&mut stack, &mut stmts, last as u32, n);
    let term = match ins.op {
        OpCode::ReturnValue => {
            // Lowering pops the return value off its own type stack at
            // the `Return` terminator; no statement is emitted here.
            let top = stack.last().ok_or(JitVerdict::StackUnderflow)?;
            if top.none_const {
                // RFC 0069 WS1 — `return None` (incl. the implicit
                // tail return): nothing native to pop.
                TTerm::ReturnNone
            } else {
                if !top.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
                }
                TTerm::Return
            }
        }
        OpCode::JumpForward | OpCode::JumpBackward => {
            seed_entry(emit_entries, block_succ(b, 0), &stack);
            TTerm::Jump(compact[&block_succ(b, 0)])
        }
        OpCode::PopJumpIfFalse | OpCode::PopJumpIfTrue => {
            let c = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !c.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            seed_entry(emit_entries, block_succ(b, 0), &stack);
            seed_entry(emit_entries, block_succ(b, 1), &stack);
            if matches!(ins.op, OpCode::PopJumpIfFalse) {
                TTerm::BranchFalse {
                    fallthrough: compact[&block_succ(b, 0)],
                    target: compact[&block_succ(b, 1)],
                }
            } else {
                TTerm::BranchTrue {
                    fallthrough: compact[&block_succ(b, 0)],
                    target: compact[&block_succ(b, 1)],
                }
            }
        }
        // CPython 3.14's fused `POP_JUMP_IF_[NOT_]NONE`: the `IsNone`
        // fence (RFC 0070 WS1) feeding the branch directly. The fence
        // statement lands in this block; the terminator consumes its
        // native `Bool`.
        OpCode::PopJumpIfNone | OpCode::PopJumpIfNotNone => {
            let c = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !c.is_plain() || c.ty != JitType::Obj {
                return Err(JitVerdict::UnsupportedOpcode("IS_OP operand lane"));
            }
            stmts.push(TStmt {
                pc: last as u32,
                op: TOp::IsNone { negate: false },
            });
            seed_entry(emit_entries, block_succ(b, 0), &stack);
            seed_entry(emit_entries, block_succ(b, 1), &stack);
            if matches!(ins.op, OpCode::PopJumpIfNone) {
                TTerm::BranchTrue {
                    fallthrough: compact[&block_succ(b, 0)],
                    target: compact[&block_succ(b, 1)],
                }
            } else {
                TTerm::BranchFalse {
                    fallthrough: compact[&block_succ(b, 0)],
                    target: compact[&block_succ(b, 1)],
                }
            }
        }
        OpCode::ForIter => {
            let comp = plan.comp_headers.get(&last);
            if !stack.is_empty() {
                if !plan.in_comp(last) {
                    return Err(JitVerdict::NonEmptyBoundaryStack);
                }
                // See the inference-side check: only plain values may
                // ride a comprehension boundary (markers are two
                // interpreter slots wide).
                if !stack.iter().all(ESlot::is_plain) {
                    return Err(JitVerdict::NonEmptyBoundaryStack);
                }
            }
            // RFC 0073 WS1 — record where the interpreter's stack
            // holds this loop's erased iterator: enclosing hidden
            // entries (`hidden_at` counts this loop's own span, hence
            // the `- 1`) plus the model stack (empty for statement
            // loops; the accumulator and any surrounding expression
            // stack for a comprehension). A comprehension additionally
            // records its saved-target span two slots below the
            // iterator, and its pre-header stub span (the window
            // between capture and header, before the accumulator
            // exists) one slot below.
            let iter_depth = (plan.hidden_at(last) - 1) + stack.len() as u32;
            out.loop_depths.insert(last as u32, iter_depth);
            if let Some(ch) = comp {
                out.loop_depths.insert(ch.saved_from, iter_depth - 1);
                for k in 0..ch.saved.len() as u32 {
                    out.comp_saved.insert(
                        (last as u32, k),
                        CompSavedMeta {
                            live_from: ch.saved_from,
                            live_to: ch.saved_to,
                            interp_depth: iter_depth - 2 - k,
                        },
                    );
                }
            }
            if let Some(&(cur_slot, stop_slot, var_slot)) = plan.headers.get(&last) {
                seed_entry(emit_entries, block_succ(b, 0), &stack);
                seed_entry(emit_entries, block_succ(b, 1), &stack);
                TTerm::ForRange {
                    cur_slot,
                    stop_slot,
                    step: plan
                        .loops
                        .iter()
                        .find(|l| l.cur_slot == cur_slot)
                        .map_or(RangeStep::Const(1), |l| l.step),
                    var_slot,
                    body: compact[&block_succ(b, 0)],
                    exit: compact[&block_succ(b, 1)],
                }
            } else if let Some(ad) = plan.adapters.get(&last) {
                let lanes = ad
                    .lanes(local_types)
                    .ok_or(JitVerdict::CalleeEscapes(ad.name))?;
                let n = ad.kind.lists();
                let mut elems = [JitType::Unknown; MAX_ZIP];
                let mut bufs = [None; MAX_ZIP];
                for k in 0..n as usize {
                    let slot = AdapterKind::list_slot(ad.seq_slot, k as u32);
                    bufs[k] = ctor.buf_iter.get(&slot).copied();
                    elems[k] = bufs[k]
                        .map(|kind| plan.step_lane(kind, ad.var_slots[k]))
                        .or_else(|| lanes[k].elem_lane())
                        .filter(|e| e.is_representable())
                        .ok_or(JitVerdict::CalleeEscapes(ad.name))?;
                }
                seed_entry(emit_entries, block_succ(b, 0), &stack);
                seed_entry(emit_entries, block_succ(b, 1), &stack);
                let start = match ad.kind {
                    AdapterKind::Enumerate { start } => start,
                    _ => 0,
                };
                TTerm::ForLists {
                    seq_slot: ad.seq_slot,
                    n: n as u8,
                    var_slots: ad.var_slots,
                    elems,
                    bufs,
                    count: ad.count_slot.map(|slot| (slot, start)),
                    pc: last as u32,
                    body: compact[&block_succ(b, 0)],
                    exit: compact[&block_succ(b, 1)],
                }
            } else if let Some(&(seq_slot, idx_slot, var_slot)) = plan.iter_headers.get(&last) {
                // RFC 0071 WS4 — the list-loop header steps through
                // the registered helper; the element lane comes from
                // the seq slot's inferred list lane. An `Obj` seq slot
                // is the *opaque-iterator* loop: the step helper
                // advances the pinned iterator through the interpreter
                // core, and the element lane is the loop variable's.
                let lane = local_types
                    .get(seq_slot as usize)
                    .copied()
                    .flatten()
                    .ok_or(JitVerdict::TypeUnknown)?;
                seed_entry(emit_entries, block_succ(b, 0), &stack);
                seed_entry(emit_entries, block_succ(b, 1), &stack);
                let buf = ctor.buf_iter.get(&seq_slot).copied();
                if lane == JitType::Obj && buf.is_none() {
                    let elem = local_types
                        .get(var_slot as usize)
                        .copied()
                        .flatten()
                        .ok_or(JitVerdict::TypeUnknown)?;
                    // RFC 0074 WS3 — the tuple-target loop: step the
                    // materialized iterator and unpack each yielded
                    // 2-sequence into both variable slots (a
                    // malformed element deopts at the erased
                    // `UNPACK_SEQUENCE` with the element spilled).
                    if let Some(&var2) = plan.pair_headers.get(&last) {
                        let elem2 = local_types
                            .get(var2 as usize)
                            .copied()
                            .flatten()
                            .ok_or(JitVerdict::TypeUnknown)?;
                        TTerm::ForIterPair {
                            iter_slot: seq_slot,
                            var1_slot: var_slot,
                            var2_slot: var2,
                            elem1: elem,
                            elem2,
                            pc: last as u32,
                            store_pc: (last + 1) as u32,
                            body: compact[&block_succ(b, 0)],
                            exit: compact[&block_succ(b, 1)],
                        }
                    } else {
                        TTerm::ForIter {
                            iter_slot: seq_slot,
                            var_slot,
                            elem,
                            pc: last as u32,
                            store_pc: (last + 1) as u32,
                            body: compact[&block_succ(b, 0)],
                            exit: compact[&block_succ(b, 1)],
                        }
                    }
                } else {
                    let elem = buf
                        .map(|kind| plan.step_lane(kind, var_slot))
                        .or_else(|| lane.elem_lane())
                        .ok_or(JitVerdict::UnsupportedOpcode(
                            "FOR_ITER (unsupported iterable)",
                        ))?;
                    TTerm::ForList {
                        seq_slot,
                        idx_slot,
                        var_slot,
                        elem,
                        buf,
                        pc: last as u32,
                        body: compact[&block_succ(b, 0)],
                        exit: compact[&block_succ(b, 1)],
                    }
                }
            } else {
                return Err(JitVerdict::UnsupportedOpcode("FOR_ITER (unplanned)"));
            }
        }
        // RFC 0070 WS2 — the yield's unconditional side exit. A
        // `None` yield (`yield`, `yield None`) materializes through
        // `PushNone` so the spilled stack top rebuilds as the real
        // singleton; anything else must already be a plain native
        // lane. RFC 0071 WS5 — the continuation block is seeded with
        // the yielded value replaced by the sent value (object lane),
        // so a resume entry can jump straight to it.
        OpCode::YieldValue => {
            if !code.is_generator {
                return Err(JitVerdict::UnsupportedOpcode(
                    "YIELD_VALUE (non-generator shape)",
                ));
            }
            let top = *stack.last().ok_or(JitVerdict::StackUnderflow)?;
            if top.none_const {
                stack.pop();
                stmts.push(TStmt {
                    pc: last as u32,
                    op: TOp::PushNone,
                });
                stack.push(ESlot::val(JitType::Obj));
                out.max_stack = out.max_stack.max(stack.len() as u32);
            } else {
                if !top.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "YIELD_VALUE (marker operand)",
                    ));
                }
                if !top.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
            }
            if let Some(&succ) = b.succs.first() {
                let mut cont = stack.clone();
                cont.pop();
                cont.push(ESlot::val(JitType::Obj));
                seed_entry(emit_entries, succ, &cont);
            }
            TTerm::Yield { pc: last as u32 }
        }
        OpCode::RaiseVarargs | OpCode::LoadCommonConstant
            if ins.op == OpCode::RaiseVarargs || common_error_constant(ins) =>
        {
            for (index, value) in stack.iter().enumerate() {
                if value.none_const && index + 1 == stack.len() {
                    stmts.push(TStmt {
                        pc: last as u32,
                        op: TOp::PushNone,
                    });
                } else if !value.is_plain() || !value.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
            }
            out.max_stack = out.max_stack.max(stack.len() as u32);
            TTerm::Deopt { pc: last as u32 }
        }
        _ => {
            emit_instr(
                code,
                last,
                plan,
                local_types,
                ret_lane,
                &mut stack,
                &mut stmts,
                out,
                probes,
                ctor,
            )?;
            emit_chars_to_strs(&mut stack, &mut stmts, last as u32, usize::MAX);
            seed_entry(emit_entries, block_succ(b, 0), &stack);
            TTerm::Jump(compact[&block_succ(b, 0)])
        }
    };

    Ok(TBlock {
        entry_stack,
        stmts,
        term,
    })
}

/// The raw successor block index at position `k`.
fn block_succ(b: &RawBlock, k: usize) -> usize {
    b.succs[k]
}

/// RFC 0073 WS1 — resolve an attribute-*load* site's lane in the
/// emission pass: the live probe first, then the constructor-shape
/// fallbacks for a direct-local receiver with no live (finished)
/// value to probe. Returns the lane plus the residue markers for the
/// [`AttrSiteMeta`] — `(class name, field index)` when the burned-in
/// constructor call resolved it, or the self-body store-order index
/// when the body's own new-key stores did (the embedder's guard
/// snapshot burns the indexed fingerprint from the class either way).
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn emit_attr_lane(
    code: &CodeObject,
    slot: u32,
    path: Option<u32>,
    names: &[String],
    name: &str,
    store: bool,
    probes: &mut Probes<'_>,
    ctor: &CtorState,
) -> Result<
    (
        JitType,
        Option<(String, u32)>,
        Option<u32>,
        Option<(u32, Vec<String>)>,
    ),
    JitVerdict,
> {
    match (probes.attr)(slot, names, name, store) {
        Some(l) if l != JitType::Unknown => Ok((l, None, None, None)),
        _ => {
            if path.is_some() {
                return Err(JitVerdict::ProbeMiss("LOAD_ATTR shape"));
            }
            if let Some((cls, idx, l)) = ctor.field_lane(code, slot, name, probes) {
                if l == JitType::Unknown {
                    return Err(JitVerdict::TypeUnknown);
                }
                return Ok((l, Some((cls, idx)), None, None));
            }
            if let Some((idx, l)) = ctor.stored_field(slot, name) {
                if l == JitType::Unknown {
                    return Err(JitVerdict::TypeUnknown);
                }
                return Ok((l, None, Some(idx), None));
            }
            // RFC 0073 WS1 (element residue) — probe an exemplar
            // element of the receiver's source list; the site burns
            // the sentinel path so the guard snapshot walks the same
            // way.
            if !store {
                if let Some((root, names)) = ctor.elem_root(slot, probes.paths) {
                    if let Some(l) =
                        (probes.attr)(root, &names, name, false).filter(|&l| l != JitType::Unknown)
                    {
                        return Ok((l, None, None, Some((root, names))));
                    }
                }
            }
            Err(JitVerdict::ProbeMiss("LOAD_ATTR shape"))
        }
    }
}

/// Emit one instruction's [`TStmt`](s), tracking the type stack so
/// result lanes match what lowering will reconstruct.
#[allow(clippy::too_many_arguments)]
fn emit_instr(
    code: &CodeObject,
    i: usize,
    plan: &Plan,
    local_types: &[Option<JitType>],
    ret_lane: Option<JitType>,
    stack: &mut Vec<ESlot>,
    stmts: &mut Vec<TStmt>,
    out: &mut EmitOut,
    probes: &mut Probes<'_>,
    ctor: &CtorState,
) -> Result<(), JitVerdict> {
    let ins = code.instructions[i];
    let pc = i as u32;
    let EmitOut {
        max_stack,
        callee_spans,
        len_spans,
        method_spans,
        attr_sites,
        method_sites,
        str_method_sites,
        str_method_spans,
        math_guards,
        math_spans,
        null_spans,
        max_call_args,
        range_depths,
        ..
    } = out;
    // Note: `max_stack` counts markers too — a harmless overestimate of
    // the native spill depth (markers are never spilled).
    let mut push =
        |op: TOp, ty: Option<JitType>, stack: &mut Vec<ESlot>, stmts: &mut Vec<TStmt>| {
            stmts.push(TStmt { pc, op });
            if let Some(t) = ty {
                stack.push(ESlot::val(t));
            }
            *max_stack = (*max_stack).max(stack.len() as u32);
        };
    // An erased `range` load ahead of expression bounds: the depth its
    // span rebuilds the callee at.
    if plan.range_spans.contains_key(&i) {
        range_depths.insert(i, plan.hidden_at(i) + stack.len() as u32);
    }
    // An `enumerate` or `zip` whose arguments the loop takes: rebuilt while
    // they're evaluated.
    if let (OpCode::Call, Some(ad)) = (ins.op, plan.adapters.get(&plan.header_after(i + 1))) {
        // (Before an erased constant start, which the interpreter then
        // loads.)
        let started =
            matches!(ad.kind, AdapterKind::Enumerate { .. }) && plan.nop.contains(&(i - 1));
        let pc = pc - u32::from(started);
        let n = ad.kind.lists();
        for k in 0..n {
            let slot = AdapterKind::list_slot(ad.seq_slot, k);
            if let Some(&kind) = ctor.buf_iter.get(&slot) {
                let depth = (n - 1 - k) as u8;
                stmts.push(TStmt {
                    pc,
                    op: TOp::GuardBuf { kind, depth },
                });
            }
        }
        let callee = plan
            .range_spans
            .iter()
            .find(|&(_, &call)| call == i)
            .map(|(&callee, _)| callee)
            .ok_or(JitVerdict::UnsupportedOpcode("CALL (adapter span)"))?;
        let interp_depth = range_depths
            .get(&callee)
            .copied()
            .ok_or(JitVerdict::UnsupportedOpcode("CALL (adapter span)"))?;
        len_spans.push(CalleeSpanMeta {
            token: code.instructions[callee].arg,
            live_from: callee as u32,
            live_to: i as u32 + 1,
            interp_depth,
        });
    }
    // RFC 0058 WS4 — rewritten range-loop pcs (RFC 0071 WS4 adds the
    // list-loop fused store, performed by the `ForList` terminator).
    if plan.nop.contains(&i)
        || plan.fused_store.contains_key(&i)
        || plan.fused_store_iter.contains_key(&i)
    {
        return Ok(());
    }
    if ins.op == OpCode::CompareOp && char_operands(code, stack, stmts) {
        let kind = cmp_kind(ins.arg)?;
        pop_val(stack)?;
        pop_val(stack)?;
        push(TOp::IntCmp(kind), Some(JitType::Bool), stack, stmts);
        return Ok(());
    }
    if let Some(top) = stack.last() {
        if let (JitType::Char, Some(method)) = (top.ty, char_test(code, i)) {
            stack.pop();
            let op = match method {
                StrMethod::Upper | StrMethod::Lower => TOp::CharCase {
                    upper: method == StrMethod::Upper,
                },
                test => TOp::CharIs(test),
            };
            push(op, Some(char_test_lane(method)), stack, stmts);
            return Ok(());
        }
        let done = i > 0 && top.is_plain();
        if done && char_test(code, i - 1).is_some_and(|m| char_test_lane(m) == top.ty) {
            return Ok(());
        }
    }
    if let Some(set) = char_set(code, i, stack, stmts) {
        stmts.pop();
        stack.pop();
        stack.pop();
        let negate = ins.arg == 1;
        push(
            TOp::CharIn { set, negate },
            Some(JitType::Bool),
            stack,
            stmts,
        );
        return Ok(());
    }
    let n = plan.no_char_operands(ins, stack.iter().rev().map(|v| v.callee));
    emit_chars_to_strs(stack, stmts, pc, n);
    if let Some(&(at, table, out)) = plan.table_store.get(&i) {
        push(TOp::LoadLocal(at), Some(JitType::Int), stack, stmts);
        stack.pop();
        push(TOp::ConstItem { table, out }, Some(out), stack, stmts);
        stack.pop();
        push(TOp::StoreLocal(ins.arg), None, stack, stmts);
        return Ok(());
    }
    if let Some(&(cur, stop, count)) = plan.table_iter.get(&i) {
        for (v, slot) in [(0, cur), (count, stop)] {
            push(TOp::PushConstInt(v), Some(JitType::Int), stack, stmts);
            stack.pop();
            push(TOp::StoreLocal(slot), None, stack, stmts);
        }
        return Ok(());
    }
    if let Some(&(pops, cur_slot, stop_slot)) = plan.calls.get(&i) {
        if let Some((&callee, _)) = plan.range_spans.iter().find(|&(_, &c)| c == i) {
            let interp_depth = range_depths
                .get(&callee)
                .copied()
                .ok_or(JitVerdict::UnsupportedOpcode("range (bounds span)"))?;
            len_spans.push(CalleeSpanMeta {
                token: code.instructions[callee].arg,
                live_from: callee as u32,
                live_to: i as u32 + 1,
                interp_depth,
            });
        }
        // Stack is [.., start?, stop]; store the bounds into the
        // synthetic slots (one arg seeds `cur` with 0).
        if pops == 3 {
            // (Its zero is the `ValueError` the interpreter raises.)
            push(TOp::GuardNonZero, None, stack, stmts);
            stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            push(TOp::StoreLocal(stop_slot + 1), None, stack, stmts);
        }
        stack.pop().ok_or(JitVerdict::StackUnderflow)?;
        push(TOp::StoreLocal(stop_slot), None, stack, stmts);
        if pops >= 2 {
            stack.pop().ok_or(JitVerdict::StackUnderflow)?;
        } else {
            push(TOp::PushConstInt(0), Some(JitType::Int), stack, stmts);
            stack.pop();
        }
        push(TOp::StoreLocal(cur_slot), None, stack, stmts);
        return Ok(());
    }
    if let Some(&(pops, list_load)) = plan.list_range.get(&i) {
        for _ in 0..pops {
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !v.ty.is_integral() {
                return Err(JitVerdict::TypeUnknown);
            }
        }
        // (Bounds that aren't loaded again stay for the inner `CALL`, with
        // the two callees below them.)
        let kept = plan.range_spans.contains_key(&list_load);
        if kept {
            let range_load = plan
                .range_spans
                .iter()
                .find(|&(_, &call)| call == i - 1)
                .map(|(&callee, _)| callee);
            for (callee, call) in [(Some(list_load), i), (range_load, i - 1)] {
                let missing = JitVerdict::UnsupportedOpcode("list(range) (bounds span)");
                let callee = callee.ok_or(missing.clone())?;
                len_spans.push(CalleeSpanMeta {
                    token: code.instructions[callee].arg,
                    live_from: callee as u32,
                    live_to: call as u32 + 1,
                    interp_depth: range_depths.get(&callee).copied().ok_or(missing)?,
                });
            }
        }
        push(
            TOp::ListFromRange {
                pops,
                deopt_pc: if kept { pc - 1 } else { list_load as u32 },
            },
            Some(JitType::ListInt),
            stack,
            stmts,
        );
        return Ok(());
    }
    // `break` inside a rewritten loop: erase the phantom iterator pop.
    if matches!(ins.op, OpCode::PopTop) && stack.is_empty() && plan.in_loop_span(i) {
        return Ok(());
    }
    match ins.op {
        OpCode::Nop | OpCode::Resume | OpCode::NotTaken => {}
        // RFC 0076 WS6 — no-op cell-array setup (see inference pass,
        // which already rejected a post-prologue `MAKE_CELL`).
        OpCode::MakeCell | OpCode::CopyFreeVars => {}
        // RFC 0071 WS4 — a recognized list-loop `GET_ITER`: capture
        // the pinned list into the seq synthetic slot and zero the
        // index slot (inference already typed both).
        OpCode::GetIter => {
            let &(seq_slot, idx_slot) = plan
                .get_iter
                .get(&i)
                .ok_or(JitVerdict::UnsupportedOpcode("GET_ITER (unplanned)"))?;
            if let Some(ad) = plan.adapters.get(&plan.header_after(i)) {
                let lanes = ad
                    .lanes(local_types)
                    .ok_or(JitVerdict::CalleeEscapes(ad.name))?;
                for k in (0..ad.kind.lists()).rev() {
                    let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                    let slot = AdapterKind::list_slot(seq_slot, k);
                    let fits = if ctor.buf_iter.contains_key(&slot) {
                        matches!(v.ty, JitType::Obj | JitType::Bytes | JitType::Str)
                    } else {
                        v.ty == lanes[k as usize]
                    };
                    if !fits {
                        return Err(JitVerdict::CalleeEscapes(ad.name));
                    }
                    push(TOp::StoreLocal(slot), None, stack, stmts);
                }
                push(TOp::PushConstInt(0), Some(JitType::Int), stack, stmts);
                stack.pop();
                push(TOp::StoreLocal(idx_slot), None, stack, stmts);
                return Ok(());
            }
            if let Some(&kind) = ctor.buf_iter.get(&seq_slot) {
                push(TOp::GuardBuf { kind, depth: 0 }, None, stack, stmts);
                let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                if !matches!(v.ty, JitType::Obj | JitType::Bytes | JitType::Str) {
                    return Err(JitVerdict::TypeUnknown);
                }
                push(TOp::StoreLocal(seq_slot), None, stack, stmts);
                push(TOp::PushConstInt(0), Some(JitType::Int), stack, stmts);
                stack.pop();
                push(TOp::StoreLocal(idx_slot), None, stack, stmts);
                return Ok(());
            }
            // RFC 0071 WS4 — the opaque-iterator capture: the runtime
            // helper verifies `iter(x) is x` (deopting otherwise) and
            // the pin lands in the seq slot; the idx slot is unused.
            if local_types.get(seq_slot as usize).copied().flatten() == Some(JitType::Obj) {
                let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                // RFC 0073 WS2 — a pinned exact dict materializes its
                // real `DictKeys` iterator (the same object the
                // interpreter's `GET_ITER` builds) into the iter slot.
                // RFC 0074 WS3 — a tuple-target loop takes the
                // *generic* materializing capture (dict views,
                // `enumerate`/`zip` objects, lists of pairs all
                // admit). RFC 0076 WS8 — the single-target loop
                // materializes too: `iter(x)` is the identity for a
                // generator/iterator operand (the historic capture)
                // and builds the real iterator for any other
                // non-Python-dispatching iterable on the object lane
                // (a set, a tuple), instead of deopting per entry.
                let op = if v.ty == JitType::Dict {
                    TOp::DictIterNew {
                        iter_slot: seq_slot,
                    }
                } else {
                    TOp::IterCapture {
                        iter_slot: seq_slot,
                        materialize: true,
                    }
                };
                push(op, None, stack, stmts);
                return Ok(());
            }
            stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            push(TOp::StoreLocal(seq_slot), None, stack, stmts);
            push(TOp::PushConstInt(0), Some(JitType::Int), stack, stmts);
            stack.pop();
            push(TOp::StoreLocal(idx_slot), None, stack, stmts);
        }
        OpCode::LoadGlobal => {
            // RFC 0074 WS1 — an obj-global pushes its identity-guarded
            // pin on its graded lane (memoized per activation by the
            // helper).
            if let Some(&(token, lane)) = plan.obj_globals.get(&ins.arg) {
                push(TOp::PushGlobalObj { token, lane }, Some(lane), stack, stmts);
                if let Some(top) = stack.last_mut() {
                    top.global = Some(ins.arg);
                }
                return Ok(());
            }
            let (op, ty) = match plan.globals.get(&ins.arg) {
                Some(&ResolvedGlobal::ConstInt(v)) => (TOp::PushConstInt(v), JitType::Int),
                Some(&ResolvedGlobal::ConstFloat(bits)) => {
                    (TOp::PushConstFloat(bits), JitType::Float)
                }
                Some(&ResolvedGlobal::ConstBool(v)) => (TOp::PushConstBool(v), JitType::Bool),
                Some(&ResolvedGlobal::PyFunc {
                    token,
                    arg_count,
                    min_args,
                    is_self,
                    ret,
                    ctor,
                }) => {
                    // RFC 0059 WS3: the callee never reaches the native
                    // stack — push a marker and record where the
                    // *interpreter's* stack would hold the object (below
                    // any values already pushed, above the live
                    // iterators of enclosing rewritten loops).
                    let n_iters = plan.hidden_at(i);
                    stack.push(ESlot {
                        callee: Some(CalleeMark {
                            kind: MarkKind::Py,
                            token,
                            arg_count,
                            min_args,
                            is_self,
                            ret,
                            ctor,
                            load_pc: pc,
                            interp_depth: n_iters + stack.len() as u32,
                        }),
                        ..ESlot::val(JitType::Unknown)
                    });
                    return Ok(());
                }
                // RFC 0065 WS5: `len` rides the interpreter stack the
                // same way; the `CALL` lowers to `ListLen`.
                Some(ResolvedGlobal::MathGlobal(func)) => {
                    let n_iters = plan.hidden_at(i);
                    stack.push(ESlot {
                        callee: Some(CalleeMark {
                            kind: MarkKind::MathGlobal(*func),
                            token: ins.arg,
                            arg_count: 1,
                            min_args: 1,
                            is_self: false,
                            ret: Some(func.ret()),
                            ctor: false,
                            load_pc: pc,
                            interp_depth: n_iters + stack.len() as u32,
                        }),
                        ..ESlot::val(JitType::Unknown)
                    });
                    return Ok(());
                }
                Some(&ResolvedGlobal::PureBuiltin(func)) => {
                    let n_iters = plan.hidden_at(i);
                    stack.push(ESlot {
                        callee: Some(CalleeMark {
                            kind: MarkKind::Pure(func),
                            token: ins.arg,
                            arg_count: 4,
                            min_args: 1,
                            is_self: false,
                            ret: None,
                            ctor: false,
                            load_pc: pc,
                            interp_depth: n_iters + stack.len() as u32,
                        }),
                        ..ESlot::val(JitType::Unknown)
                    });
                    return Ok(());
                }
                Some(ResolvedGlobal::LenBuiltin) => {
                    let n_iters = plan.hidden_at(i);
                    stack.push(ESlot {
                        callee: Some(CalleeMark {
                            kind: MarkKind::Len,
                            token: ins.arg,
                            arg_count: 1,
                            min_args: 1,
                            is_self: false,
                            ret: Some(JitType::Int),
                            ctor: false,
                            load_pc: pc,
                            interp_depth: n_iters + stack.len() as u32,
                        }),
                        ..ESlot::val(JitType::Unknown)
                    });
                    return Ok(());
                }
                // RFC 0069 WS2 — the math module: interpreter-stack
                // only, consumed by the following intrinsic load.
                Some(ResolvedGlobal::MathModule) => {
                    let n_iters = plan.hidden_at(i);
                    stack.push(ESlot {
                        math_mod: Some((ins.arg, pc, n_iters + stack.len() as u32)),
                        ..ESlot::val(JitType::Unknown)
                    });
                    return Ok(());
                }
                _ => return Err(JitVerdict::UnsupportedOpcode("LOAD_GLOBAL")),
            };
            push(op, Some(ty), stack, stmts);
        }
        OpCode::LoadConst => {
            let c = &code.constants[ins.arg as usize];
            // RFC 0069 WS1 — the `None` constant: interpreter-stack
            // only, consumed by `RETURN_VALUE`.
            if matches!(c, Constant::None) {
                stack.push(ESlot {
                    none_const: true,
                    ..ESlot::val(JitType::Unknown)
                });
                return Ok(());
            }
            // CPython 3.14's folded `slice(a, b, None)`: the present
            // bounds take native slots below the marker (start-then-
            // stop, what the `ListSlice`/`StrSlice` lowering pops),
            // exactly as the erased `BUILD_SLICE` leaves them.
            if let Some((start, stop)) = const_slice_shape(c) {
                if let Some(v) = start {
                    push(TOp::PushConstInt(v), Some(JitType::Int), stack, stmts);
                }
                if let Some(v) = stop {
                    push(TOp::PushConstInt(v), Some(JitType::Int), stack, stmts);
                }
                stack.push(ESlot {
                    slice: Some((start.is_some(), stop.is_some())),
                    const_slice: true,
                    ..ESlot::val(JitType::Unknown)
                });
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            let (op, ty) = match c {
                Constant::Int(v) => (TOp::PushConstInt(*v), JitType::Int),
                Constant::Bool(v) => (TOp::PushConstBool(*v), JitType::Bool),
                Constant::Float(v) => (TOp::PushConstFloat(v.to_bits()), JitType::Float),
                // RFC 0073 WS2 — an exact-`str` constant pins through
                // the memoizing helper (one pin per constant per
                // activation).
                Constant::Str(_) => (TOp::PushConstStr { idx: ins.arg }, JitType::Str),
                Constant::Tuple(_) => (TOp::PushConstTuple { idx: ins.arg }, JitType::Obj),
                _ => return Err(JitVerdict::UnsupportedConst),
            };
            push(op, Some(ty), stack, stmts);
            if matches!(c, Constant::Str(s) if s.chars().nth(1).is_none() && !s.is_empty()) {
                if let Some(top) = stack.last_mut() {
                    top.char_const = Some(stmts.len() as u32 - 1);
                }
            }
        }
        OpCode::LoadSmallInt => {
            push(
                TOp::PushConstInt(i64::from(ins.arg)),
                Some(JitType::Int),
                stack,
                stmts,
            );
        }
        OpCode::LoadFast => {
            let ty = local_types
                .get(ins.arg as usize)
                .copied()
                .flatten()
                .ok_or(JitVerdict::TypeUnknown)
                .inspect_err(|_| {
                    if std::env::var_os("WEAVEPY_JIT_TRACE_PC").is_some() {
                        eprintln!(
                            "jit untyped local {:?} {:?}",
                            code.name,
                            code.varnames.get(ins.arg as usize)
                        );
                    }
                })?;
            // Push manually so the slot provenance rides along (RFC
            // 0065 WS5 attribute sites re-probe by slot).
            stmts.push(TStmt {
                pc,
                op: TOp::LoadLocal(ins.arg),
            });
            stack.push(ESlot {
                src: Some(ins.arg),
                ..ESlot::val(ty)
            });
            *max_stack = (*max_stack).max(stack.len() as u32);
        }
        OpCode::StoreFast => {
            let top = *stack.last().ok_or(JitVerdict::StackUnderflow)?;
            // A store the fixpoint never typed (its value has no lane: an
            // operation that only ever raised before it, say) has no
            // managed variable to store into.
            if local_types
                .get(ins.arg as usize)
                .copied()
                .flatten()
                .is_none()
            {
                return Err(JitVerdict::TypeUnknown);
            }
            // RFC 0070 WS1 — `x = None` on an object-lane local: the
            // `None` constant never had a native slot, so materialize
            // it (machine value `-1`) and store it like any value.
            if top.none_const {
                let lt = local_types.get(ins.arg as usize).copied().flatten();
                if lt != Some(JitType::Obj) {
                    return Err(JitVerdict::UnsupportedOpcode("STORE_FAST (None lane)"));
                }
                stack.pop();
                push(TOp::PushNone, Some(JitType::Obj), stack, stmts);
                stack.pop();
                push(TOp::StoreLocal(ins.arg), None, stack, stmts);
                return Ok(());
            }
            // A speculated scalar local (see `num_spec_lane`) unboxes the
            // opaque value at the store; a miss resumes at `STORE_FAST`.
            if top.ty == JitType::Obj && top.is_plain() {
                match local_types.get(ins.arg as usize).copied().flatten() {
                    Some(JitType::Float) if !fuse_float_result(stmts, pc) => push(
                        TOp::UnboxFloat {
                            depth: 0,
                            promote: UNBOX_FLOAT_EXACT,
                        },
                        None,
                        stack,
                        stmts,
                    ),
                    Some(JitType::Float) => {}
                    Some(JitType::Int) => push(TOp::UnboxInt { depth: 0 }, None, stack, stmts),
                    _ => {}
                }
            }
            pop_val(stack)?;
            push(TOp::StoreLocal(ins.arg), None, stack, stmts);
        }
        // RFC 0076 WS6 — closure-cell access. The lane was probed
        // (and stability-checked) by the fixpoint; re-probe here so
        // the burned lane matches the converged typing.
        OpCode::LoadDeref => {
            let lane =
                (probes.cell)(ins.arg).ok_or(JitVerdict::ProbeMiss("LOAD_DEREF (cell lane)"))?;
            push(
                TOp::CellGet { idx: ins.arg, lane },
                Some(lane),
                stack,
                stmts,
            );
        }
        OpCode::StoreDeref => {
            let lane = (probes.cell)(ins.arg)
                .filter(|lane| !lane.is_list())
                .ok_or(JitVerdict::UnsupportedOpcode("STORE_DEREF (cell lane)"))?;
            let v = pop_val(stack)?;
            if v != lane {
                return Err(JitVerdict::UnsupportedOpcode("STORE_DEREF (lane mismatch)"));
            }
            push(TOp::CellSet { idx: ins.arg, lane }, None, stack, stmts);
        }
        OpCode::BinaryOp => {
            let kind = bin_kind(ins.arg)?;
            let b_hint = stack.last().is_some_and(|s| s.num_hint);
            let hinted = b_hint || (stack.len() >= 2 && stack[stack.len() - 2].num_hint);
            let boxed = match stack.as_slice() {
                [.., a, b] => repeats_buffer(code, i, &se_of(a), &se_of(b), probes),
                _ => false,
            };
            let mut b = pop_val(stack)?;
            let mut a = pop_val(stack)?;
            if boxed {
                *max_call_args = (*max_call_args).max(2);
                push(
                    TOp::DynBinary { arg: ins.arg },
                    Some(JitType::Obj),
                    stack,
                    stmts,
                );
                return Ok(());
            }
            // Two native container elements (see `SE::num_hint`): the top
            // operand is guarded (or its producer fused) like the
            // integral-peer case below, then the lower one at depth 1.
            if hinted && a == JitType::Obj && b == JitType::Obj {
                if !fuse_int_result(stmts, pc, b_hint) {
                    stack.push(ESlot::val(a));
                    stack.push(ESlot::val(b));
                    push(TOp::UnboxInt { depth: 0 }, None, stack, stmts);
                    stack.pop();
                    stack.pop();
                }
                b = JitType::Int;
                stack.push(ESlot::val(a));
                stack.push(ESlot::val(b));
                push(TOp::UnboxInt { depth: 1 }, None, stack, stmts);
                stack.pop();
                stack.pop();
                a = JitType::Int;
            }
            if let Some(depth) = integer_operand_guard(a, b) {
                let fused = depth == 0 && fuse_int_result(stmts, pc, b_hint);
                // Re-model both original operands for the guard. A miss
                // restores the boxed value at this BINARY_OP, never its
                // producer, so calls and callbacks aren't repeated.
                if !fused {
                    stack.push(ESlot::val(a));
                    stack.push(ESlot::val(b));
                    push(TOp::UnboxInt { depth }, None, stack, stmts);
                    stack.pop();
                    stack.pop();
                }
                if depth == 0 {
                    b = JitType::Int;
                } else {
                    a = JitType::Int;
                }
            }
            // An object with a float peer is guarded as a float (an exact
            // `int` promotes, as Python's mixed arithmetic does); a miss
            // restores the boxed value at this BINARY_OP.
            if let Some(depth) = float_operand_guard(a, b) {
                if depth != 0 || !fuse_float_result(stmts, pc) {
                    stack.push(ESlot::val(a));
                    stack.push(ESlot::val(b));
                    push(
                        TOp::UnboxFloat {
                            depth,
                            promote: UNBOX_FLOAT_ARITH,
                        },
                        None,
                        stack,
                        stmts,
                    );
                    stack.pop();
                    stack.pop();
                }
                if depth == 0 {
                    b = JitType::Float;
                } else {
                    a = JitType::Float;
                }
            }
            // RFC 0071 WS4 — `list * int` repeats the pinned list on
            // the same lane through `wpjit_list_repeat`.
            if matches!(kind, ArithKind::Mul) && a.is_list() {
                if b != JitType::Int {
                    return Err(JitVerdict::UnsupportedOpcode("list repeat (count lane)"));
                }
                push(TOp::ListRepeat, Some(a), stack, stmts);
                return Ok(());
            }
            if (a.is_integral() && b == JitType::Float) || (a == JitType::Float && b.is_integral())
            {
                // Mixed integral/float (RFC 0058 WS4): promote the
                // integral operand exactly like the interpreter's
                // `as f64` cast, then run the float-lane op. Only the
                // float-supported op set is legal.
                if !matches!(
                    kind,
                    ArithKind::Add
                        | ArithKind::Sub
                        | ArithKind::Mul
                        | ArithKind::TrueDiv
                        | ArithKind::Pow
                ) {
                    return Err(JitVerdict::UnsupportedOpcode("mixed floordiv/mod/bitop"));
                }
                // Both operands are conceptually back on the stack for
                // the promotion op (they only left the *model*).
                stack.push(ESlot::val(a));
                stack.push(ESlot::val(b));
                let promote = if b == JitType::Float {
                    TOp::IntToFloatSecond { guarded: false }
                } else {
                    TOp::IntToFloatTos { guarded: false }
                };
                push(promote, None, stack, stmts);
                stack.pop();
                stack.pop();
                push(TOp::FloatArith(kind), Some(JitType::Float), stack, stmts);
            } else {
                if matches!(kind, ArithKind::Add) && a == JitType::Str && str_accumulator(code, i) {
                    return Err(JitVerdict::UnsupportedOpcode("str accumulator"));
                }
                match lower_bin(kind, a, b) {
                    Ok((op, ty)) => push(op, Some(ty), stack, stmts),
                    Err(_) if dyn_op_ok(a, b) => {
                        *max_call_args = (*max_call_args).max(2);
                        push(
                            TOp::DynBinary { arg: ins.arg },
                            Some(dyn_binary_lane(kind, a, b)),
                            stack,
                            stmts,
                        );
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        OpCode::CompareOp => {
            let kind = cmp_kind(ins.arg)?;
            let mut b = pop_val(stack)?;
            let mut a = pop_val(stack)?;
            // An object compared with an integral operand (a constant on
            // a class, a field read generically) must be an exact
            // machine-sized `int`; a miss restores both operands at this
            // `COMPARE_OP` and the interpreter compares them.
            if let Some(depth) = integer_operand_guard(a, b) {
                stack.push(ESlot::val(a));
                stack.push(ESlot::val(b));
                push(TOp::UnboxInt { depth }, None, stack, stmts);
                stack.pop();
                stack.pop();
                if depth == 0 {
                    b = JitType::Int;
                } else {
                    a = JitType::Int;
                }
            }
            // An object compared with a float is guarded as a float, or an
            // `int` the conversion keeps exact.
            if let Some(depth) = float_operand_guard(a, b) {
                if depth != 0 || !fuse_float_result(stmts, pc) {
                    stack.push(ESlot::val(a));
                    stack.push(ESlot::val(b));
                    push(
                        TOp::UnboxFloat {
                            depth,
                            promote: UNBOX_FLOAT_CMP,
                        },
                        None,
                        stack,
                        stmts,
                    );
                    stack.pop();
                    stack.pop();
                }
                if depth == 0 {
                    b = JitType::Float;
                } else {
                    a = JitType::Float;
                }
            }
            if a.is_integral() && b.is_integral() {
                push(TOp::IntCmp(kind), Some(JitType::Bool), stack, stmts);
            } else if a == JitType::Float && b == JitType::Float {
                push(TOp::FloatCmp(kind), Some(JitType::Bool), stack, stmts);
            } else if (a.is_integral() && b == JitType::Float)
                || (a == JitType::Float && b.is_integral())
            {
                // Mixed comparison is mathematically exact in the
                // interpreter, so the promotion is *guarded*: outside
                // ±2^53 (where f64 stops being exact) it deopts.
                stack.push(ESlot::val(a));
                stack.push(ESlot::val(b));
                let promote = if b == JitType::Float {
                    TOp::IntToFloatSecond { guarded: true }
                } else {
                    TOp::IntToFloatTos { guarded: true }
                };
                push(promote, None, stack, stmts);
                stack.pop();
                stack.pop();
                push(TOp::FloatCmp(kind), Some(JitType::Bool), stack, stmts);
            } else if a == JitType::Str && b == JitType::Str {
                // RFC 0071 WS6 — `str` equality through the registered
                // helper; ordering compares stay non-JITable.
                match kind {
                    CmpKind::Eq | CmpKind::Ne => push(
                        TOp::StrEq {
                            negate: kind == CmpKind::Ne,
                        },
                        Some(JitType::Bool),
                        stack,
                        stmts,
                    ),
                    // Ordering runs through the interpreter's comparison.
                    _ => {
                        *max_call_args = (*max_call_args).max(2);
                        push(
                            TOp::DynCompare { arg: ins.arg },
                            Some(dyn_compare_lane(ins.arg)),
                            stack,
                            stmts,
                        );
                    }
                }
            } else if dyn_op_ok(a, b) {
                *max_call_args = (*max_call_args).max(2);
                if (a == JitType::Obj || b == JitType::Obj) && (probes.py_operator)(pc) {
                    out.py_dyn_calls.push(pc);
                }
                push(
                    TOp::DynCompare { arg: ins.arg },
                    Some(dyn_compare_lane(ins.arg)),
                    stack,
                    stmts,
                );
            } else {
                return Err(JitVerdict::MixedArithTypes);
            }
        }
        // RFC 0070 WS1 — `x is None` / `x is not None` on a nullable
        // object lane. The `None` constant rides the interpreter stack
        // only (no native slot), so the native effect is pop-Obj /
        // push-Bool regardless of operand order.
        OpCode::IsOp => {
            if ins.arg > 1 {
                return Err(JitVerdict::UnsupportedOpcode("IS_OP kind"));
            }
            let b = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let a = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let val = match (a.none_const, b.none_const) {
                (false, true) => a,
                (true, false) => b,
                (false, false) => {
                    // Two object operands: identity through the pins.
                    for v in [&a, &b] {
                        if !v.is_plain() || v.ty != JitType::Obj {
                            return Err(JitVerdict::UnsupportedOpcode("IS_OP operand lane"));
                        }
                    }
                    push(
                        TOp::IsObj {
                            negate: ins.arg == 1,
                        },
                        Some(JitType::Bool),
                        stack,
                        stmts,
                    );
                    return Ok(());
                }
                _ => return Err(JitVerdict::UnsupportedOpcode("IS_OP shape")),
            };
            if !val.is_plain() || val.ty != JitType::Obj {
                return Err(JitVerdict::UnsupportedOpcode("IS_OP operand lane"));
            }
            push(
                TOp::IsNone {
                    negate: ins.arg == 1,
                },
                Some(JitType::Bool),
                stack,
                stmts,
            );
        }
        OpCode::UnaryOp => {
            let kind = unary_kind(ins.arg)?;
            let a = pop_val(stack)?;
            match (kind, a) {
                (UnaryKind::Pos, JitType::Int | JitType::Float) => {
                    // Identity; re-push same lane, emit nothing.
                    stack.push(ESlot::val(a));
                }
                (UnaryKind::Neg, t) if t.is_integral() => {
                    push(TOp::IntNeg, Some(JitType::Int), stack, stmts)
                }
                (UnaryKind::Neg, JitType::Float) => {
                    push(TOp::FloatNeg, Some(JitType::Float), stack, stmts);
                }
                (UnaryKind::Invert, t) if t.is_integral() => {
                    push(TOp::IntInvert, Some(JitType::Int), stack, stmts);
                }
                (UnaryKind::Not, t) if t.is_integral() => {
                    push(TOp::IntNot, Some(JitType::Bool), stack, stmts);
                }
                (UnaryKind::Not, JitType::Float) => {
                    push(TOp::FloatNot, Some(JitType::Bool), stack, stmts);
                }
                (UnaryKind::Neg | UnaryKind::Pos | UnaryKind::Invert, t)
                    if t.is_representable() =>
                {
                    push(
                        TOp::DynUnary { arg: ins.arg },
                        Some(JitType::Obj),
                        stack,
                        stmts,
                    );
                    *max_call_args = (*max_call_args).max(1);
                }
                _ => return Err(JitVerdict::UnsupportedOpcode("UNARY_OP lane")),
            }
        }
        // CPython 3.13's `TO_BOOL`: `bool` is the identity;
        // `int`/`float` lower as a double negation (`x != 0`) on the
        // existing `Not` ops — two cheap native instructions, no new
        // IR. RFC 0076 WS8 — the pinned lanes ride the `wpjit_truth`
        // helper (see [`TOp::Truth`]).
        OpCode::ToBool => {
            let a = pop_val(stack)?;
            match a {
                JitType::Bool => stack.push(ESlot::val(JitType::Bool)),
                t if t.is_integral() => {
                    push(TOp::IntNot, Some(JitType::Bool), stack, stmts);
                    stack.pop();
                    push(TOp::IntNot, Some(JitType::Bool), stack, stmts);
                }
                JitType::Float => {
                    push(TOp::FloatNot, Some(JitType::Bool), stack, stmts);
                    stack.pop();
                    push(TOp::IntNot, Some(JitType::Bool), stack, stmts);
                }
                t if t.is_pinned() => {
                    push(TOp::Truth, Some(JitType::Bool), stack, stmts);
                }
                _ => return Err(JitVerdict::UnsupportedOpcode("TO_BOOL lane")),
            }
        }
        // RFC 0065 WS5 — attribute load: erased `.append` method load
        // (re-mark the receiver in place; no native op), or a pinned-
        // instance scalar attribute read (an `AttrGet` site).
        OpCode::LoadAttr => {
            let name = code
                .names
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedOpcode("LOAD_ATTR bad name"))?
                .as_str();
            let top = stack.last().copied().ok_or(JitVerdict::StackUnderflow)?;
            // RFC 0069 WS2 — plain-form `math.<intrinsic>` (the
            // explicit `PUSH_NULL` follows in the bytecode).
            if let Some((name_idx, load_pc, interp_depth)) = top.math_mod {
                stack.pop();
                emit_math_load(
                    code,
                    name,
                    name_idx,
                    load_pc,
                    interp_depth,
                    stack,
                    math_guards,
                    probes,
                )?;
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            if !top.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            if name == "append" && top.ty.is_list() {
                let last = stack.len() - 1;
                stack[last].recv = Some(pc);
                return Ok(());
            }
            // RFC 0074 WS4 — the eager generic load on any pinned
            // receiver outside the burned vocabularies (mirroring the
            // inference pass's `dyn_attr_ok` conversions): the helper
            // pops the pin, runs the interpreter's exact lookup at
            // this pc, and pushes the result as a fresh Obj pin.
            if top.ty != JitType::Obj {
                if top.ty.is_pinned() {
                    push(TOp::DynAttrGet { name: ins.arg }, None, stack, stmts);
                    stack.pop();
                    stack.push(ESlot::val(JitType::Obj));
                    *max_stack = (*max_stack).max(stack.len() as u32);
                    return Ok(());
                }
                return Err(JitVerdict::UnsupportedOpcode("LOAD_ATTR receiver"));
            }
            let Some((slot, path)) = obj_recv_ref(top.ty, top.src, top.path, probes.paths) else {
                push(TOp::DynAttrGet { name: ins.arg }, None, stack, stmts);
                stack.pop();
                stack.push(ESlot::val(JitType::Obj));
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            };
            let names = probes.paths.names(path);
            let (lane, ctor_site, self_site, elem_site) =
                match emit_attr_lane(code, slot, path, &names, name, false, probes, ctor) {
                    Ok(r) => r,
                    // Structural failure / probe miss → the generic
                    // lane (the inference pass agreed: it typed this
                    // site's result Obj through the same conversion).
                    Err(JitVerdict::UnsupportedOpcode(_) | JitVerdict::ProbeMiss(_)) => {
                        push(TOp::DynAttrGet { name: ins.arg }, None, stack, stmts);
                        stack.pop();
                        stack.push(ESlot::val(JitType::Obj));
                        *max_stack = (*max_stack).max(stack.len() as u32);
                        return Ok(());
                    }
                    Err(v) => return Err(v),
                };
            let lane = loaded_lane(code, i, lane);
            stack.pop();
            let site = attr_sites.len() as u32;
            // RFC 0073 WS1 (element residue) — an exemplar-resolved
            // site roots its probe path at the source *list* local
            // via the sentinel, so the guard snapshot walks the same
            // element the emission probe did.
            let var = elem_site.is_some().then_some(slot);
            let (site_slot, site_path) = elem_site.unwrap_or((slot, names));
            attr_sites.push(AttrSiteMeta {
                slot: site_slot,
                path: site_path,
                var,
                name: name.to_owned(),
                lane,
                store: false,
                new_key: false,
                ctor: ctor_site,
                self_ctor: self_site,
                slot_member: false,
                in_line: false,
                buf: None,
                position: None,
            });
            push(TOp::AttrGet { site, out: lane }, Some(lane), stack, stmts);
            // RFC 0071 WS3 — extend the provenance chain on the result.
            if lane == JitType::Obj {
                if let Some(last) = stack.last_mut() {
                    last.path = probes.paths.seg(path, slot, name);
                    let last = *last;
                    if container_use(code, i) {
                        attr_sites[site as usize].buf = buf_container(code, &se_of(&last), probes)
                            .filter(|&k| k != BufKind::Str);
                    }
                }
            }
        }
        // RFC 0068 — the self-or-null slot: interpreter-stack only,
        // never a native value.
        OpCode::PushNull => {
            stack.push(ESlot {
                null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                ..ESlot::val(JitType::Unknown)
            });
        }
        // RFC 0068 — method-form attribute load: the erased `.append`
        // load (re-mark the receiver, no native op), with the implicit
        // self-or-null marker on top. RFC 0069 adds the math-intrinsic
        // (WS2) and resolved instance-method (WS1) forms.
        OpCode::LoadMethodAttr => {
            let name = code
                .names
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedOpcode("LOAD_ATTR bad name"))?
                .as_str();
            let top = stack.last().copied().ok_or(JitVerdict::StackUnderflow)?;
            // RFC 0069 WS2 — `math.<intrinsic>`: replace the module
            // marker with a callee mark carrying the guard token (plus
            // the method form's implicit self-or-null on top).
            if let Some((name_idx, load_pc, interp_depth)) = top.math_mod {
                stack.pop();
                emit_math_load(
                    code,
                    name,
                    name_idx,
                    load_pc,
                    interp_depth,
                    stack,
                    math_guards,
                    probes,
                )?;
                stack.push(ESlot {
                    null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                    ..ESlot::val(JitType::Unknown)
                });
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            if !top.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            if name == "append" && top.ty.is_list() {
                let last = stack.len() - 1;
                stack[last].recv = Some(pc);
                stack.push(ESlot {
                    null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                    ..ESlot::val(JitType::Unknown)
                });
                return Ok(());
            }
            // RFC 0073 WS3 — a native `str` method: re-mark the pinned
            // receiver in place (static resolution, no probe).
            // RFC 0074 WS4 — a name outside the burned set falls
            // through to the eager generic load.
            if top.ty == JitType::Str {
                if let Some(method) = StrMethod::from_name(name) {
                    let last = stack.len() - 1;
                    stack[last].str_method = Some(StrMethodMark {
                        method,
                        load_pc: pc,
                    });
                    stack.push(ESlot {
                        null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                        ..ESlot::val(JitType::Unknown)
                    });
                    *max_stack = (*max_stack).max(stack.len() as u32);
                    return Ok(());
                }
            }
            // RFC 0074 WS2 — the eager generic method-form load on any
            // pinned receiver outside the burned vocabularies: the
            // helper materializes the bound value as a fresh Obj pin
            // at this pc; the null marker above it carries its span
            // info for an opaque-call consumer.
            if top.ty != JitType::Obj {
                if top.ty.is_pinned() {
                    push(TOp::DynAttrGet { name: ins.arg }, None, stack, stmts);
                    stack.pop();
                    stack.push(ESlot::val(JitType::Obj));
                    stack.push(ESlot {
                        null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                        ..ESlot::val(JitType::Unknown)
                    });
                    *max_stack = (*max_stack).max(stack.len() as u32);
                    return Ok(());
                }
                return Err(JitVerdict::UnsupportedOpcode("LOAD_ATTR receiver"));
            }
            let Some((slot, path)) = obj_recv_ref(top.ty, top.src, top.path, probes.paths) else {
                push(TOp::DynAttrGet { name: ins.arg }, None, stack, stmts);
                stack.pop();
                stack.push(ESlot::val(JitType::Obj));
                stack.push(ESlot {
                    null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                    ..ESlot::val(JitType::Unknown)
                });
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            };
            // A method of a local the requesting activation hasn't bound
            // yet (a later loop's receiver, compiled for an entry into an
            // earlier loop): carved out as a retriable miss, so that loop
            // compiles from its own entry with the receiver live and its
            // methods resolved rather than through the generic helpers. (A
            // list element's residue resolves against its source list
            // below.)
            if path.is_none()
                && probes.entry_pc.is_some_and(|pc| pc != 0)
                && !(probes.obj)(slot)
                && (probes.local)(slot).is_none()
                && (probes.list)(slot).is_none()
                && (probes.dict)(slot).is_none()
                && ctor.elem_root(slot, probes.paths).is_none()
            {
                return Err(JitVerdict::ProbeMiss(
                    "method of a local the entry hasn't bound",
                ));
            }
            let names = probes.paths.names(path);
            // RFC 0069 WS1 — a class-resolved method: re-mark the
            // receiver in place (its pin stays the native value) and
            // record the site under the probe's token (an object-lane
            // `.append`, such as `deque.append`, included: the list
            // shape returned above).
            if name != "append" || !top.ty.is_list() {
                // RFC 0073 WS1 (element residue) — mirror the
                // inference fallback: an unbound receiver local
                // resolves against an exemplar element of its source
                // list. The token key includes the sentinel path, so
                // inference and emission agree.
                let mut site_slot = slot;
                let res = (probes.method)(slot, &names, name).or_else(|| {
                    if path.is_some() {
                        return None;
                    }
                    let (root, names) = ctor.elem_root(slot, probes.paths)?;
                    let res = (probes.method)(root, &names, name)?;
                    site_slot = root;
                    Some(res)
                });
                if let Some(res) = res {
                    let meta = MethodSiteMeta {
                        slot: site_slot,
                        name: name.to_owned(),
                        arg_count: res.arg_count,
                        min_args: res.min_args,
                        ret: res.ret,
                    };
                    let idx = res.token as usize;
                    if method_sites.len() <= idx {
                        method_sites.resize(idx + 1, None);
                    }
                    method_sites[idx] = Some(meta);
                    // RFC 0070 WS1 — the burned-in resolution assumed
                    // an *instance* receiver, but the lane is nullable:
                    // fence out `None` here (deopt at this pc, receiver
                    // still on the stack) so the interpreter re-executes
                    // the load and raises the exact `AttributeError`.
                    // A native method binds at this load: its whole guard
                    // (class version, no instance shadowing, `None`
                    // fenced) runs here, and the call then uses the
                    // builtin bound here even when argument evaluation
                    // rebinds the class attribute, exactly as the
                    // interpreter's bound method would.
                    if res.native {
                        push(TOp::GuardMethod { token: res.token }, None, stack, stmts);
                    } else {
                        push(TOp::GuardNotNone, None, stack, stmts);
                    }
                    let last = stack.len() - 1;
                    stack[last].method = Some(MethodMark {
                        token: res.token,
                        arg_count: res.arg_count,
                        min_args: res.min_args,
                        ret: res.ret,
                        load_pc: pc,
                        native: res.native,
                        elem: res.elem,
                        leaf: res.leaf,
                    });
                    stack.push(ESlot {
                        null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                        ..ESlot::val(JitType::Unknown)
                    });
                    *max_stack = (*max_stack).max(stack.len() as u32);
                    return Ok(());
                }
            }
            let (lane, ctor_site, self_site, elem_site) =
                match emit_attr_lane(code, slot, path, &names, name, false, probes, ctor) {
                    Ok(r) => r,
                    // RFC 0074 WS2 — structural failure / probe miss →
                    // the generic method-form load (see `LOAD_ATTR`).
                    Err(JitVerdict::UnsupportedOpcode(_) | JitVerdict::ProbeMiss(_)) => {
                        push(TOp::DynAttrGet { name: ins.arg }, None, stack, stmts);
                        stack.pop();
                        stack.push(ESlot::val(JitType::Obj));
                        stack.push(ESlot {
                            null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                            ..ESlot::val(JitType::Unknown)
                        });
                        *max_stack = (*max_stack).max(stack.len() as u32);
                        return Ok(());
                    }
                    Err(v) => return Err(v),
                };
            let lane = loaded_lane(code, i, lane);
            stack.pop();
            let site = attr_sites.len() as u32;
            // RFC 0073 WS1 (element residue) — see the `LOAD_ATTR`
            // arm: exemplar-resolved sites burn the sentinel path.
            let var = elem_site.is_some().then_some(slot);
            let (site_slot, site_path) = elem_site.unwrap_or((slot, names));
            attr_sites.push(AttrSiteMeta {
                slot: site_slot,
                path: site_path,
                var,
                name: name.to_owned(),
                lane,
                store: false,
                new_key: false,
                ctor: ctor_site,
                self_ctor: self_site,
                slot_member: false,
                in_line: false,
                buf: None,
                position: None,
            });
            push(TOp::AttrGet { site, out: lane }, Some(lane), stack, stmts);
            // RFC 0071 WS3 — extend the provenance chain on the result.
            if lane == JitType::Obj {
                if let Some(last) = stack.last_mut() {
                    last.path = probes.paths.seg(path, slot, name);
                    let last = *last;
                    if container_use(code, i) {
                        attr_sites[site as usize].buf = buf_container(code, &se_of(&last), probes)
                            .filter(|&k| k != BufKind::Str);
                    }
                }
            }
            stack.push(ESlot {
                null: Some((pc, plan.hidden_at(i) + stack.len() as u32)),
                ..ESlot::val(JitType::Unknown)
            });
            *max_stack = (*max_stack).max(stack.len() as u32);
        }
        // RFC 0065 WS5 — pinned-instance scalar attribute write (an
        // `AttrSet` site). Stack is `[.., value, receiver]`.
        OpCode::StoreAttr => {
            let name = code
                .names
                .get(ins.arg as usize)
                .ok_or(JitVerdict::UnsupportedOpcode("STORE_ATTR bad name"))?
                .as_str();
            if stack.len() < 2 {
                return Err(JitVerdict::StackUnderflow);
            }
            let recv = stack[stack.len() - 1];
            let val = stack[stack.len() - 2];
            if !recv.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR receiver"));
            }
            if !val.is_plain() && !val.none_const {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            // Resolve the burned site (RFC 0065 WS5 / RFC 0071 WS2 /
            // RFC 0073 WS1). RFC 0074 WS4 — a structural failure at
            // any step (receiver outside the fingerprint vocabulary,
            // probe miss, value lane outside the site's storable set)
            // leaves `burned` empty and falls back to the eager
            // generic store — legal in either direction, because
            // neither path has a stack effect the inference pass
            // could disagree on.
            let mut burned: Option<(u32, Vec<String>, JitType, Option<(String, u32)>, bool)> = None;
            let mut var = None;
            if recv.ty == JitType::Obj {
                if let Some((slot, path)) = obj_recv_ref(recv.ty, recv.src, recv.path, probes.paths)
                {
                    let mut names = probes.paths.names(path);
                    let mut slot = slot;
                    // A probe *miss* (no live value) falls back to the
                    // constructor-shape resolution; a probe returning
                    // `Unknown` is the distinct new-key shape below.
                    let resolved = match (probes.attr)(slot, &names, name, true) {
                        Some(l) => Some((l, None)),
                        None => {
                            let fallback = if path.is_none() {
                                ctor.field_lane(code, slot, name, probes)
                            } else {
                                None
                            };
                            match fallback {
                                Some((_, _, JitType::Unknown)) => {
                                    return Err(JitVerdict::TypeUnknown)
                                }
                                Some((cls, idx, l)) => Some((l, Some((cls, idx)))),
                                // An item of a list, as for a load: a
                                // field it has already.
                                None if path.is_none() => {
                                    ctor.elem_root(slot, probes.paths).and_then(|(root, elem)| {
                                        let l = (probes.attr)(root, &elem, name, true)
                                            .filter(|&l| l != JitType::Unknown)?;
                                        var = Some(slot);
                                        (slot, names) = (root, elem);
                                        Some((l, None))
                                    })
                                }
                                None => None,
                            }
                        }
                    };
                    if let Some((probe_lane, ctor_site)) = resolved {
                        // RFC 0071 WS2 — the new-key shape: the value's
                        // own lane defines the site (the fingerprint
                        // records the insert-or-replace storage mode).
                        let new_key = probe_lane == JitType::Unknown;
                        let lane = if new_key {
                            if val.none_const {
                                JitType::Obj
                            } else {
                                val.ty
                            }
                        } else {
                            probe_lane
                        };
                        // A storable lane: scalars and the object lane;
                        // other pinned lanes have no cross-store
                        // meaning (→ generic fallback).
                        let val_ok = if val.none_const {
                            lane == JitType::Obj
                        } else if !lane.is_representable() {
                            return Err(JitVerdict::TypeUnknown);
                        } else {
                            val.ty == lane && !(lane.is_pinned() && lane != JitType::Obj)
                        };
                        if val_ok {
                            burned = Some((slot, names, lane, ctor_site, new_key));
                        }
                    }
                }
            } else if !recv.ty.is_pinned() {
                return Err(JitVerdict::UnsupportedOpcode("STORE_ATTR receiver"));
            }
            let Some((slot, names, lane, ctor_site, new_key)) = burned else {
                // RFC 0074 WS4 — the eager generic store: the helper
                // pops the receiver pin and the tag-staged value and
                // runs the interpreter's exact `__setattr__` dispatch
                // at this pc.
                if !val.none_const && !val.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                stack.pop();
                stack.pop();
                if val.none_const {
                    // RFC 0070 WS1 — materialize the slotless `None`
                    // above the receiver and swap into the
                    // interpreter's `[value, receiver]` order.
                    stack.push(val);
                    stack.push(recv);
                    push(TOp::PushNone, Some(JitType::Obj), stack, stmts);
                    push(TOp::Swap2, None, stack, stmts);
                    push(TOp::DynAttrSet { name: ins.arg }, None, stack, stmts);
                    stack.pop();
                    stack.pop();
                    stack.pop();
                } else {
                    stack.push(val);
                    stack.push(recv);
                    push(TOp::DynAttrSet { name: ins.arg }, None, stack, stmts);
                    stack.pop();
                    stack.pop();
                }
                return Ok(());
            };
            stack.pop();
            stack.pop();
            if val.none_const {
                // RFC 0070 WS1 — `x.attr = None`: the `None` never had
                // a native slot, so materialize it above the receiver
                // and swap into the interpreter's `[value, receiver]`
                // order (`Swap2` is a free lowering-stack rotation).
                stack.push(recv);
                push(TOp::PushNone, Some(JitType::Obj), stack, stmts);
                push(TOp::Swap2, None, stack, stmts);
                stack.pop();
                stack.pop();
            }
            let site = attr_sites.len() as u32;
            attr_sites.push(AttrSiteMeta {
                slot,
                path: names,
                var,
                name: name.to_owned(),
                lane,
                store: true,
                new_key,
                ctor: ctor_site,
                self_ctor: None,
                slot_member: false,
                in_line: false,
                buf: None,
                position: None,
            });
            // Native stack order matches the interpreter: value below,
            // receiver on top. Lowering pops receiver then value.
            stack.push(recv);
            push(TOp::AttrSet { site }, None, stack, stmts);
            stack.pop();
        }
        // RFC 0059 WS3 — Python-to-Python call: pop the scalar args and
        // the callee marker, close the deopt span, and emit `CallPy`.
        // RFC 0065 WS5 adds the `len(list)` and `list.append(v)` shapes.
        OpCode::Call => {
            let argc = ins.arg as usize;
            if stack.len() < argc + 2 {
                return Err(JitVerdict::StackUnderflow);
            }
            let measured = stack.last().copied();
            let passed: Vec<_> = stack[stack.len() - argc..]
                .iter()
                .map(|a| (a.ty, a.src, a.path))
                .collect();
            let mut arg_tys: Vec<JitType> = Vec::with_capacity(argc);
            for _ in 0..argc {
                arg_tys.push(pop_val(stack)?);
            }
            // RFC 0068 — the self-or-null slot below the arguments.
            let slot = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let Some((null_pc, null_depth)) = slot.null else {
                return Err(JitVerdict::UnsupportedOpcode("CALL (self slot)"));
            };
            let f = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            // `x.append(v)` — the pin stayed on the native stack under
            // the argument; no callee object was ever native.
            if let Some(load_pc) = f.recv {
                if argc != 1 {
                    return Err(JitVerdict::UnsupportedOpcode("append (arity)"));
                }
                let elem =
                    f.ty.elem_lane()
                        .ok_or(JitVerdict::UnsupportedOpcode("append (receiver lane)"))?;
                if !append_lane_matches(elem, arg_tys[0]) {
                    return Err(JitVerdict::UnsupportedOpcode("append (value lane)"));
                }
                // The receiver's bottom-based native-stack index equals
                // its spill index: everything below it that carries a
                // native value (interpreter-only markers don't).
                let native_index = stack.iter().filter(|s| s.has_native()).count() as u32;
                method_spans.push(MethodSpanMeta {
                    native_index,
                    live_from: load_pc,
                    live_to: pc + 1,
                    token: None,
                });
                // Re-model the operands for the statement, then emit:
                // `ListAppend` pops the value and the pin natively.
                stack.push(ESlot::val(f.ty));
                stack.push(ESlot::val(arg_tys[0]));
                append_char(stack, stmts, elem);
                if !append_tuple(stmts, elem, false) {
                    push(TOp::ListAppend, None, stack, stmts);
                }
                stack.pop();
                stack.pop();
                // `append` returns `None` — interpreter-stack only.
                stack.push(ESlot {
                    poison: true,
                    ..ESlot::val(JitType::Unknown)
                });
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            // RFC 0069 WS1 — a burned-in method call: the receiver pin
            // is the callee's `self`, popped natively by `CallMethod`.
            if let Some(m) = f.method {
                let total = argc + 1;
                if total < m.min_args as usize || total > m.arg_count as usize {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (method arity)"));
                }
                for &ty in &arg_tys {
                    if !ty.is_representable() {
                        return Err(JitVerdict::TypeUnknown);
                    }
                    // RFC 0071 WS1 — object-lane values marshal across
                    // the call as `ObjPin` entries (the helper resolves
                    // them against this activation's pin table). Other
                    // pinned lanes still stay put.
                    if ty.is_pinned() && ty != JitType::Obj {
                        return Err(JitVerdict::UnsupportedOpcode("CALL (pinned argument)"));
                    }
                }
                let native_index = stack.iter().filter(|s| s.has_native()).count() as u32;
                method_spans.push(MethodSpanMeta {
                    native_index,
                    live_from: m.load_pc,
                    live_to: pc + 1,
                    token: Some(m.token),
                });
                *max_call_args = (*max_call_args).max(argc as u32);
                // A native site whose arguments ran no code since the load
                // checks its guard at the call (one helper call, not two).
                if m.leaf {
                    out.leaf_calls.push(pc);
                }
                let mut token = m.token;
                if m.native {
                    token |= crate::runtime::METHOD_NATIVE;
                    if defer_method_guard(stmts, m.load_pc) {
                        token |= crate::runtime::METHOD_GUARD_AT_CALL;
                    }
                }
                // Re-model the receiver + args for the statement
                // (`CallMethod` pops `argc` scalars and the pin).
                stack.push(ESlot::val(f.ty));
                for &ty in arg_tys.iter().rev() {
                    stack.push(ESlot::val(ty));
                }
                push(
                    TOp::CallMethod {
                        token,
                        argc: argc as u8,
                        ret: m.ret,
                    },
                    None,
                    stack,
                    stmts,
                );
                for _ in 0..=argc {
                    stack.pop();
                }
                match m.ret {
                    // Procedure shape: `None` exists only on the
                    // interpreter stack (consumed by `POP_TOP`).
                    MethodRet::None => stack.push(ESlot {
                        poison: true,
                        ..ESlot::val(JitType::Unknown)
                    }),
                    MethodRet::Scalar(ty) => {
                        // RFC 0071 WS1 — an `Obj`-lane result arrives as
                        // a fresh pin in this activation's table.
                        if !ty.is_representable() || (ty.is_pinned() && ty != JitType::Obj) {
                            return Err(JitVerdict::TypeUnknown);
                        }
                        stack.push(ESlot {
                            num_hint: m.elem && ty == JitType::Obj,
                            ..ESlot::val(ty)
                        });
                    }
                }
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            // RFC 0073 WS3 — a burned-in native `str`-method call: the
            // receiver pin pops natively; arguments stage through the
            // marshal buffer with per-slot tags (any representable
            // lane boxes — the builtin body performs the exact
            // argument validation and raises the interpreter's own
            // errors).
            if let Some(m) = f.str_method {
                for &ty in &arg_tys {
                    if !ty.is_representable() {
                        return Err(JitVerdict::TypeUnknown);
                    }
                }
                let site = str_method_sites
                    .iter()
                    .position(|&s| s == m.method)
                    .unwrap_or_else(|| {
                        str_method_sites.push(m.method);
                        str_method_sites.len() - 1
                    }) as u32;
                let native_index = stack.iter().filter(|s| s.has_native()).count() as u32;
                str_method_spans.push(MethodSpanMeta {
                    native_index,
                    live_from: m.load_pc,
                    live_to: pc + 1,
                    token: Some(site),
                });
                *max_call_args = (*max_call_args).max(argc as u32);
                let ret = m.method.ret();
                // Re-model the receiver + args for the statement
                // (`CallStrMethod` pops `argc` values and the pin).
                stack.push(ESlot::val(f.ty));
                for &ty in arg_tys.iter().rev() {
                    stack.push(ESlot::val(ty));
                }
                push(
                    TOp::CallStrMethod {
                        site,
                        argc: argc as u8,
                        ret,
                    },
                    None,
                    stack,
                    stmts,
                );
                for _ in 0..=argc {
                    stack.pop();
                }
                stack.push(ESlot::val(ret));
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            let Some(mark) = f.callee else {
                // RFC 0074 WS2 — the opaque-call lane: any plain
                // native callee (an obj-global pin, a dyn-loaded
                // bound method, any expression result) calls through
                // the interpreter core; the pinned result rides the
                // object lane and native execution continues. The
                // self-or-null marker's span re-inserts `Unbound` on
                // a deopt between its birth and this call.
                if !f.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL"));
                }
                if !f.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                // The helper receives the callee as *pin bits* — a
                // scalar-lane callee (calling an `int`: always a
                // `TypeError`) has no pin and stays interpreted.
                if !f.ty.is_pinned() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (callee lane)"));
                }
                if dyn_callee_is_py(&code.instructions, f.src, null_pc, probes) {
                    out.py_dyn_calls.push(pc);
                }
                for &ty in &arg_tys {
                    // Any representable lane stages by tag — pins are
                    // meaningful here (the marshal never leaves this
                    // activation).
                    if !ty.is_representable() {
                        return Err(JitVerdict::TypeUnknown);
                    }
                }
                null_spans.push(CalleeSpanMeta {
                    token: 0,
                    live_from: null_pc,
                    live_to: pc + 1,
                    interp_depth: null_depth,
                });
                *max_call_args = (*max_call_args).max(argc as u32);
                // Re-model the callee + args for the statement
                // (`CallDyn` pops the staged args and the callee pin).
                stack.push(ESlot::val(f.ty));
                for &ty in arg_tys.iter().rev() {
                    stack.push(ESlot::val(ty));
                }
                push(
                    TOp::CallDyn {
                        argc: argc as u8,
                        kwc: 0,
                        names: 0,
                        int_result: false,
                    },
                    None,
                    stack,
                    stmts,
                );
                for _ in 0..=argc {
                    stack.pop();
                }
                stack.push(ESlot::val(JitType::Obj));
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            };
            // RFC 0069 WS2 — a burned-in math intrinsic: one float
            // operand (an integral operand converts exactly — i64 →
            // f64 is correctly rounded for the whole lane, matching
            // the interpreter's conversion).
            if let MarkKind::Pure(func) = mark.kind {
                if arg_tys.iter().any(|t| !t.is_representable()) {
                    return Err(JitVerdict::TypeUnknown);
                }
                let lanes: Vec<JitType> = arg_tys.iter().rev().copied().collect();
                let ret = func
                    .ret(&lanes)
                    .ok_or(JitVerdict::UnsupportedOpcode("builtin (operand lanes)"))?;
                len_spans.push(CalleeSpanMeta {
                    token: mark.token,
                    live_from: mark.load_pc,
                    live_to: pc + 1,
                    interp_depth: mark.interp_depth,
                });
                let float = lanes[0] == JitType::Float;
                let op = match func {
                    PureFn::Abs if float => TOp::MathIntrinsic(MathFunc::Fabs),
                    PureFn::Abs => TOp::IntAbs,
                    PureFn::Min | PureFn::Max => TOp::MinMax {
                        max: func == PureFn::Max,
                        n: lanes.len() as u8,
                        float,
                    },
                    PureFn::Int if float => TOp::FloatToInt(IntRound::Trunc),
                    PureFn::Round if float => TOp::FloatToInt(IntRound::Nearest),
                    PureFn::Int | PureFn::Round => TOp::AsInt,
                    // (`float(x)` of a float is itself.)
                    PureFn::Float if float => {
                        stack.push(ESlot::val(ret));
                        return Ok(());
                    }
                    PureFn::Float => TOp::IntToFloatTos { guarded: false },
                    PureFn::Ord if lanes[0] == JitType::Char => TOp::AsInt,
                    PureFn::Ord => {
                        // `ord(s[i])`: no string in between.
                        if let Some(last) = stmts.last_mut() {
                            if last.op == TOp::StrGetItem {
                                last.op = TOp::StrOrdAt;
                                stack.push(ESlot::val(ret));
                                return Ok(());
                            }
                        }
                        TOp::StrOrd
                    }
                    PureFn::Chr => TOp::StrChr,
                    PureFn::DivMod => {
                        push(TOp::IntDivMod, Some(ret), stack, stmts);
                        stack.push(ESlot::val(ret));
                        return Ok(());
                    }
                };
                push(op, Some(ret), stack, stmts);
                return Ok(());
            }
            if let MarkKind::Math(func) | MarkKind::MathGlobal(func) = mark.kind {
                if argc != 1 {
                    return Err(JitVerdict::UnsupportedOpcode("math (arity)"));
                }
                // An integer's floor or ceiling is itself, however large.
                let whole = func.ret() == JitType::Int && arg_tys[0].is_integral();
                if whole {
                } else if arg_tys[0].is_integral() {
                    stack.push(ESlot::val(arg_tys[0]));
                    push(TOp::IntToFloatTos { guarded: false }, None, stack, stmts);
                    stack.pop();
                } else if arg_tys[0] == JitType::Obj {
                    // Guarded as a float, or an exact int converted (the
                    // function's own conversion); a miss resumes at CALL.
                    stack.push(ESlot::val(JitType::Obj));
                    if func.ret() == JitType::Int || !fuse_float_result(stmts, pc) {
                        push(
                            TOp::UnboxFloat {
                                depth: 0,
                                promote: if func.ret() == JitType::Int {
                                    UNBOX_FLOAT_EXACT
                                } else {
                                    UNBOX_FLOAT_ARITH
                                },
                            },
                            None,
                            stack,
                            stmts,
                        );
                    }
                    stack.pop();
                } else if arg_tys[0] != JitType::Float {
                    return Err(JitVerdict::UnsupportedOpcode("math (operand lane)"));
                }
                let span = CalleeSpanMeta {
                    token: mark.token,
                    live_from: mark.load_pc,
                    live_to: pc + 1,
                    interp_depth: mark.interp_depth,
                };
                if let MarkKind::MathGlobal(_) = mark.kind {
                    len_spans.push(span);
                } else {
                    math_spans.push(span);
                }
                let op = if whole {
                    TOp::AsInt
                } else {
                    TOp::MathIntrinsic(func)
                };
                push(op, Some(func.ret()), stack, stmts);
                return Ok(());
            }
            // Positional arity within the defaults window (RFC 0069
            // WS3): the call helper binds the snapshotted defaults for
            // the `argc..arg_count` tail.
            if argc < mark.min_args as usize || argc > mark.arg_count as usize {
                return Err(JitVerdict::UnsupportedOpcode("CALL (arity)"));
            }
            // `len(x)` on a pinned list / `str` / `bytes` (RFC 0071
            // WS6) — no real call, no deopt-able argument window
            // (only loads can produce a pinned value).
            if mark.kind == MarkKind::Len {
                let sized = [JitType::Obj, JitType::Bytes, JitType::Str].contains(&arg_tys[0]);
                let buf = measured
                    .filter(|_| sized)
                    .and_then(|top| buf_operand(code, plan, &top, probes))
                    // (A string without a header kept has its own helper.)
                    .filter(|(kind, src)| *kind != BufKind::Str || *src != BufSrc::Other);
                let op = if let Some((kind, src)) = buf {
                    TOp::BufLen { kind, src }
                } else if arg_tys[0].is_list() {
                    TOp::ListLen
                } else if arg_tys[0] == JitType::Str {
                    TOp::StrLen
                } else if arg_tys[0] == JitType::Dict {
                    // RFC 0073 WS2 — `len(d)` on a pinned exact dict.
                    TOp::DictLen
                } else if arg_tys[0] == JitType::Obj {
                    // The helper guards the exact tuple shape. Other
                    // objects resume at CALL for ordinary __len__ dispatch.
                    TOp::TupleLen
                } else {
                    return Err(JitVerdict::UnsupportedOpcode("len (argument lane)"));
                };
                len_spans.push(CalleeSpanMeta {
                    token: mark.token,
                    live_from: mark.load_pc,
                    live_to: pc + 1,
                    interp_depth: mark.interp_depth,
                });
                // Re-model the pin for the statement (the len op pops it).
                stack.push(ESlot::val(arg_tys[0]));
                push(op, None, stack, stmts);
                stack.pop();
                stack.push(ESlot::val(JitType::Int));
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            }
            for &ty in &arg_tys {
                if !ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                // RFC 0061/0065 WS5 — a raw pin index is meaningless
                // outside this activation. RFC 0071 WS1 carves out the
                // object lane: it marshals as an `ObjPin` entry the call
                // helper resolves (and re-pins on the callee side).
                if ty.is_pinned() && ty != JitType::Obj {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (pinned argument)"));
                }
            }
            let in_line = in_line_ret(&mark, pc, &passed, ctor, probes);
            if in_line.is_some() && arg_tys.contains(&JitType::Obj) {
                out.leaf_calls.push(pc);
            }
            let ret = match if mark.is_self {
                ret_lane
            } else {
                in_line.or(mark.ret)
            } {
                Some(t) if t.is_representable() => t,
                _ => return Err(JitVerdict::TypeUnknown),
            };
            // RFC 0061/0065 WS5 — a pin index is only meaningful within
            // its own activation's pinned-object table; RFC 0071 WS1
            // lets an object-lane result cross as a fresh caller pin.
            if ret.is_pinned() && ret != JitType::Obj {
                return Err(JitVerdict::UnsupportedOpcode("CALL (pinned return)"));
            }
            // `live_to: pc + 1` — the span *includes* the consuming
            // CALL pc, matching the null/math/len span convention: an
            // inner call's parked-result deopt resumes exactly at this
            // CALL's pc, and the pending callee + `Unbound` marker
            // must rebuild for it to execute (measured: attrs'
            // generated `__init__`, converter over a factory call,
            // underflowed here when the factory's lane guard broke).
            callee_spans.push(CalleeSpanMeta {
                token: mark.token,
                live_from: mark.load_pc,
                live_to: pc + 1,
                interp_depth: mark.interp_depth,
            });
            *max_call_args = (*max_call_args).max(argc as u32);
            if mark.kind == MarkKind::Py && !mark.is_self && in_line.is_none() {
                let load = code.instructions.get(mark.load_pc as usize);
                if load.is_some_and(|l| {
                    l.op == OpCode::LoadGlobal
                        && (probes.py_callee)(PY_CALLEE_GLOBAL | PY_CALLEE_FRAMELESS | l.arg)
                }) {
                    out.py_dyn_calls.push(pc);
                }
            }
            push(
                TOp::CallPy {
                    token: mark.token,
                    argc: argc as u8,
                    ret,
                    is_self: mark.is_self,
                },
                Some(ret),
                stack,
                stmts,
            );
        }
        // RFC 0073 WS5 — keyword call: pop the positional and keyword
        // values (interpreter stack order — lowering shuffles them
        // into parameter slots by the burned permutation), close the
        // callee's deopt span, and emit `CallPyKw`.
        OpCode::CallKw => {
            let Some(&cidx) = plan.call_kw.get(&i) else {
                return Err(JitVerdict::UnsupportedOpcode("CALL_KW (names shape)"));
            };
            let names = kw_call_names(code, cidx);
            let argc = ins.arg as usize;
            let kwc = names.len();
            let n = argc + kwc;
            if stack.len() < n + 2 {
                return Err(JitVerdict::StackUnderflow);
            }
            let mut arg_tys: Vec<JitType> = Vec::with_capacity(n);
            for _ in 0..n {
                arg_tys.push(pop_val(stack)?);
            }
            let slot = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let Some((null_pc, null_depth)) = slot.null else {
                return Err(JitVerdict::UnsupportedOpcode("CALL (self slot)"));
            };
            let f = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let Some(mark) = f.callee else {
                // RFC 0074 WS2 — a keyword call on an opaque callee:
                // the interpreter core binds the keywords from the
                // interned names tuple (no burned permutation).
                if !f.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL_KW"));
                }
                if !f.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                // See `CALL`: the helper receives pin bits.
                if !f.ty.is_pinned() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL_KW (callee lane)"));
                }
                if dyn_callee_is_py(&code.instructions, f.src, null_pc, probes) {
                    out.py_dyn_calls.push(pc);
                }
                for &ty in &arg_tys {
                    if !ty.is_representable() {
                        return Err(JitVerdict::TypeUnknown);
                    }
                }
                null_spans.push(CalleeSpanMeta {
                    token: 0,
                    live_from: null_pc,
                    live_to: pc + 1,
                    interp_depth: null_depth,
                });
                *max_call_args = (*max_call_args).max(n as u32);
                stack.push(ESlot::val(f.ty));
                for &ty in arg_tys.iter().rev() {
                    stack.push(ESlot::val(ty));
                }
                push(
                    TOp::CallDyn {
                        argc: argc as u8,
                        kwc: kwc as u8,
                        names: cidx,
                        int_result: false,
                    },
                    None,
                    stack,
                    stmts,
                );
                for _ in 0..=n {
                    stack.pop();
                }
                stack.push(ESlot::val(JitType::Obj));
                *max_stack = (*max_stack).max(stack.len() as u32);
                return Ok(());
            };
            let (perm, k, gaps) = resolve_kw_perm(&mark, &names, argc, probes.kw_slot)?;
            for &ty in &arg_tys {
                if !ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                // Same lane rules as the positional form: the object
                // lane marshals as `ObjPin`; other pinned lanes have no
                // cross-activation meaning.
                if ty.is_pinned() && ty != JitType::Obj {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (pinned argument)"));
                }
            }
            let ret = match if mark.is_self { ret_lane } else { mark.ret } {
                Some(t) if t.is_representable() => t,
                _ => return Err(JitVerdict::TypeUnknown),
            };
            if ret.is_pinned() && ret != JitType::Obj {
                return Err(JitVerdict::UnsupportedOpcode("CALL (pinned return)"));
            }
            // `live_to: pc + 1` — includes the consuming CALL_KW pc
            // (same rationale as the `CallPy` span above).
            callee_spans.push(CalleeSpanMeta {
                token: mark.token,
                live_from: mark.load_pc,
                live_to: pc + 1,
                interp_depth: mark.interp_depth,
            });
            // The marshaled prefix, skipped defaulted slots included.
            *max_call_args = (*max_call_args).max(k as u32);
            push(
                TOp::CallPyKw {
                    token: mark.token,
                    argc: argc as u8,
                    kwc: kwc as u8,
                    perm,
                    gaps,
                    ret,
                },
                Some(ret),
                stack,
                stmts,
            );
        }
        OpCode::PopTop | OpCode::PopIter => {
            // RFC 0065 WS5 — `append`'s poison result never existed on
            // the native stack; consume it silently.
            if stack.last().is_some_and(|s| s.poison) {
                stack.pop();
                return Ok(());
            }
            let ty = pop_val(stack)?;
            // A statement call's discarded object: released at once when
            // the call pinned it fresh (see `TOp::ReleaseFresh`).
            let fresh_call = ty == JitType::Obj
                && ins.op == OpCode::PopTop
                && stmts.last().is_some_and(|s| {
                    s.pc + 1 == i as u32
                        && matches!(
                            s.op,
                            TOp::CallPy {
                                ret: JitType::Obj,
                                is_self: false,
                                ..
                            } | TOp::CallPyKw {
                                ret: JitType::Obj,
                                ..
                            }
                        )
                });
            push(
                if fresh_call {
                    TOp::ReleaseFresh
                } else {
                    TOp::Pop
                },
                None,
                stack,
                stmts,
            );
        }
        // RFC 0070 WS2 — the generator prologue's bootstrap-sent
        // `None` (see the abstract pass): a real Obj-lane push so the
        // following `POP_TOP` pops a native value. Dead code in
        // practice — native entry only happens at OSR pcs past it.
        OpCode::ReturnGenerator => {
            if !code.is_generator {
                return Err(JitVerdict::UnsupportedOpcode(
                    "RETURN_GENERATOR (non-generator shape)",
                ));
            }
            push(TOp::PushNone, Some(JitType::Obj), stack, stmts);
        }
        OpCode::CopyTop => {
            let depth = copy_depth(ins.arg, stack.len())?;
            let at = stack.len() - depth;
            stack[at].char_const = None;
            let t = stack[at];
            if !t.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            // Manual push: the copy keeps the slot provenance so an
            // augmented attribute assignment (`p.a += 1`, which dups
            // the receiver) still knows its receiver slot.
            stmts.push(TStmt {
                pc,
                op: TOp::Dup {
                    depth: depth as u32,
                },
            });
            stack.push(t);
            *max_stack = (*max_stack).max(stack.len() as u32);
        }
        OpCode::Swap => {
            let n = ins.arg as usize;
            if !(2..=8).contains(&n) {
                return Err(JitVerdict::UnsupportedOpcode("SWAP n"));
            }
            let len = stack.len();
            if len < n {
                return Err(JitVerdict::StackUnderflow);
            }
            if !stack[len - 1].is_plain() || !stack[len - n].is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            stack.swap(len - 1, len - n);
            if n == 2 {
                push(TOp::Swap2, None, stack, stmts);
            } else {
                push(TOp::SwapN { depth: n as u32 }, None, stack, stmts);
            }
        }
        // RFC 0071 WS4 — `BUILD_LIST k` (uniform lane or all-`None`).
        OpCode::BuildList => {
            // RFC 0073 WS1 — a comprehension accumulator: the empty
            // list on the element lane the loop's appends settled in
            // the inference fixpoint.
            if let Some(&lane_slot) = plan.comp_acc.get(&i) {
                let elem = local_types
                    .get(lane_slot as usize)
                    .copied()
                    .flatten()
                    .ok_or(JitVerdict::TypeUnknown)?;
                let list = JitType::list_of(elem)
                    .ok_or(JitVerdict::UnsupportedOpcode("BUILD_LIST (element lane)"))?;
                if let Some(turns) = plan.turns(code, i + 2, local_types) {
                    push(TOp::RoomFor(turns), None, stack, stmts);
                }
                push(
                    TOp::BuildList {
                        n: 0,
                        elem,
                        none_fill: false,
                        mixed: false,
                        konst: false,
                    },
                    Some(list),
                    stack,
                    stmts,
                );
                return Ok(());
            }
            let mut k = ins.arg as usize;
            // The folded constant literal (see `Plan::const_list`): push
            // the elements as constants, then build as `BUILD_LIST k`;
            // the deopt re-executes `BUILD_LIST 0`, so the spill must
            // not carry them (`konst`).
            let konst = plan.const_list.contains_key(&i);
            if let Some(&cidx) = plan.const_list.get(&i) {
                let Some(Constant::Tuple(items)) = code.constants.get(cidx as usize) else {
                    return Err(JitVerdict::UnsupportedConst);
                };
                for c in items {
                    let (op, ty) = match c {
                        Constant::Int(v) => (TOp::PushConstInt(*v), JitType::Int),
                        Constant::Bool(v) => (TOp::PushConstBool(*v), JitType::Bool),
                        Constant::Float(v) => (TOp::PushConstFloat(v.to_bits()), JitType::Float),
                        _ => return Err(JitVerdict::UnsupportedConst),
                    };
                    push(op, Some(ty), stack, stmts);
                }
                k = items.len();
            }
            if k == 0 {
                // RFC 0076 WS8 — the `[]` literal (see inference); a typed
                // accumulator builds on its local's element lane.
                let list = match plan.lane_lists.get(&i) {
                    Some(&slot) => local_types
                        .get(slot as usize)
                        .copied()
                        .flatten()
                        .filter(|t| t.is_list())
                        .ok_or(JitVerdict::TypeUnknown)?,
                    None => JitType::ListObj,
                };
                let elem = list.elem_lane().ok_or(JitVerdict::TypeUnknown)?;
                push(
                    TOp::BuildList {
                        n: 0,
                        elem,
                        none_fill: false,
                        mixed: false,
                        konst: false,
                    },
                    Some(list),
                    stack,
                    stmts,
                );
                return Ok(());
            }
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            let none_fill = stack[base..].iter().all(|e| e.none_const);
            let (elem, mixed) = if none_fill {
                (JitType::Obj, false)
            } else {
                let mut lane: Option<JitType> = None;
                let mut uniform = true;
                for e in &stack[base..] {
                    if !e.is_plain() {
                        return Err(JitVerdict::UnsupportedOpcode("BUILD_LIST (marker element)"));
                    }
                    if !e.ty.is_representable() {
                        return Err(JitVerdict::TypeUnknown);
                    }
                    match lane {
                        None => lane = Some(e.ty),
                        Some(l) if l == e.ty => {}
                        Some(_) => uniform = false,
                    }
                }
                let lane = lane.ok_or(JitVerdict::TypeUnknown)?;
                // RFC 0073 WS1 — differing lanes, or a uniform lane
                // without a list form (`bool`, a nested pin lane),
                // stage per-element tags and box element-wise onto
                // the object lane.
                if uniform && JitType::list_of(lane).is_some() {
                    (lane, false)
                } else {
                    (JitType::Obj, true)
                }
            };
            let list = JitType::list_of(elem)
                .ok_or(JitVerdict::UnsupportedOpcode("BUILD_LIST (element lane)"))?;
            stack.truncate(base);
            // The elements stage through the call-arg marshal buffer,
            // which must be wide enough for them (`none_fill` stages
            // nothing).
            if !none_fill {
                *max_call_args = (*max_call_args).max(k as u32);
            }
            push(
                TOp::BuildList {
                    n: k as u32,
                    elem,
                    none_fill,
                    mixed,
                    konst,
                },
                Some(list),
                stack,
                stmts,
            );
        }
        // RFC 0073 WS1 — `BUILD_TUPLE k`: per-element tags, object-lane
        // pin result.
        OpCode::BuildTuple => {
            let k = ins.arg as usize;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for e in &stack[base..] {
                if !e.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "BUILD_TUPLE (marker element)",
                    ));
                }
                if !e.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
            }
            stack.truncate(base);
            *max_call_args = (*max_call_args).max(k as u32);
            push(
                TOp::BuildTuple { n: k as u32 },
                Some(JitType::Obj),
                stack,
                stmts,
            );
        }
        // RFC 0076 WS8 — `BUILD_SET k`: per-element tags, object-lane
        // pin result. The helper admits only elements whose hashing
        // never runs Python; anything else deopts back to the
        // interpreter's `BUILD_SET`.
        OpCode::BuildSet => {
            let k = ins.arg as usize;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for e in &stack[base..] {
                if !e.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_SET (marker element)"));
                }
                if !e.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
            }
            stack.truncate(base);
            *max_call_args = (*max_call_args).max(k as u32);
            push(
                TOp::BuildSet { n: k as u32 },
                Some(JitType::Obj),
                stack,
                stmts,
            );
        }
        // RFC 0073 WS3 — `BUILD_STRING n`: `str`-lane parts staged
        // through the marshal buffer, fresh pin result.
        OpCode::BuildString => {
            let k = ins.arg as usize;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for e in &stack[base..] {
                if !e.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "BUILD_STRING (marker element)",
                    ));
                }
                if e.ty != JitType::Str {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_STRING (part lane)"));
                }
            }
            stack.truncate(base);
            *max_call_args = (*max_call_args).max(k as u32);
            push(
                TOp::BuildString { n: ins.arg },
                Some(JitType::Str),
                stack,
                stmts,
            );
        }
        // RFC 0073 WS3 — `FORMAT_SIMPLE` on an exact-`str` operand:
        // an identity — the pin stays on the native stack untouched.
        OpCode::FormatValue => {
            if ins.arg != 0 {
                return Err(JitVerdict::UnsupportedOpcode("FORMAT_VALUE (conversion)"));
            }
            let top = stack.last().ok_or(JitVerdict::StackUnderflow)?;
            if !top.is_plain() || top.ty != JitType::Str {
                return Err(JitVerdict::UnsupportedOpcode("FORMAT_VALUE (operand lane)"));
            }
        }
        // RFC 0073 WS2 — `BUILD_MAP n`: per-element tags, dict-lane
        // pin result.
        OpCode::BuildMap => {
            let k = (ins.arg as usize) * 2;
            let base = stack
                .len()
                .checked_sub(k)
                .ok_or(JitVerdict::StackUnderflow)?;
            for (j, e) in stack[base..].iter().enumerate() {
                if !e.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_MAP (marker element)"));
                }
                if !e.ty.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                if j % 2 == 0 && !matches!(e.ty, JitType::Int | JitType::Str) {
                    return Err(JitVerdict::UnsupportedOpcode("dict key lane"));
                }
            }
            stack.truncate(base);
            *max_call_args = (*max_call_args).max(k as u32);
            push(
                TOp::BuildMap { n: ins.arg },
                Some(JitType::Dict),
                stack,
                stmts,
            );
        }
        // RFC 0073 WS1 — `LIST_APPEND` inside a recognized inlined
        // comprehension: pop the element (staged through `ret_bits`
        // by the lowering) and append into the accumulator pin under
        // it, which stays on the stack.
        OpCode::ListAppend => {
            let lane_slot = plan
                .comp_lane_for_body(i)
                .filter(|_| ins.arg >= 2)
                .ok_or(JitVerdict::UnsupportedOpcode("LIST_APPEND (shape)"))?;
            let elem = local_types
                .get(lane_slot as usize)
                .copied()
                .flatten()
                .ok_or(JitVerdict::TypeUnknown)?;
            append_char(stack, stmts, elem);
            let v = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !v.is_plain() || !append_lane_matches(elem, v.ty) {
                return Err(JitVerdict::UnsupportedOpcode("LIST_APPEND (element lane)"));
            }
            let acc = stack.last().ok_or(JitVerdict::StackUnderflow)?;
            if !acc.is_plain() || acc.ty != JitType::list_of(elem).unwrap_or(JitType::Unknown) {
                return Err(JitVerdict::UnsupportedOpcode(
                    "LIST_APPEND (accumulator lane)",
                ));
            }
            if !append_tuple(stmts, elem, true) {
                push(TOp::ListAppendKeep, None, stack, stmts);
            }
        }
        // RFC 0071 WS4 — erased `BUILD_SLICE` (unit step): the marker
        // rides the emission stack; the present bounds keep their
        // native slots below it.
        OpCode::BuildSlice => {
            if ins.arg != 3 && ins.arg != 2 {
                return Err(JitVerdict::UnsupportedOpcode("BUILD_SLICE (shape)"));
            }
            if ins.arg == 3 {
                let step = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
                if !step.none_const {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_SLICE (step)"));
                }
            }
            let stop = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let start = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            let bound = |e: &ESlot| -> Result<bool, JitVerdict> {
                if e.none_const {
                    return Ok(false);
                }
                if !e.is_plain() || e.ty != JitType::Int {
                    return Err(JitVerdict::UnsupportedOpcode("BUILD_SLICE (bound)"));
                }
                Ok(true)
            };
            let has_start = bound(&start)?;
            let has_stop = bound(&stop)?;
            // The native bounds stay on the model stack *below* the
            // marker, in start-then-stop order (matching what the
            // `ListSlice` lowering pops).
            if has_start {
                stack.push(start);
            }
            if has_stop {
                stack.push(stop);
            }
            stack.push(ESlot {
                slice: Some((has_start, has_stop)),
                ..ESlot::val(JitType::Unknown)
            });
            *max_stack = (*max_stack).max(stack.len() as u32);
        }
        // RFC 0061 WS5 — pinned-list element read/write. Inference
        // already pinned the container slot's lane; emission just
        // re-validates the operand lanes it sees.
        OpCode::BinarySubscr => {
            // RFC 0071 WS4 — the slice marker's only consumer: the
            // fresh sliced list on the container's own lane. The
            // deopt point is the erased `BUILD_SLICE` (must be the
            // immediately preceding instruction).
            if let Some(&marker) = stack.last() {
                if let Some((has_start, has_stop)) = marker.slice {
                    let producer = if marker.const_slice {
                        OpCode::LoadConst
                    } else {
                        OpCode::BuildSlice
                    };
                    if i == 0 || code.instructions[i - 1].op != producer {
                        return Err(JitVerdict::UnsupportedOpcode("slice (non-adjacent)"));
                    }
                    let origin = if marker.const_slice {
                        SliceOrigin::Constant
                    } else {
                        match code.instructions[i - 1].arg {
                            2 => SliceOrigin::TwoBounds,
                            3 => SliceOrigin::ThreeBounds,
                            _ => return Err(JitVerdict::UnsupportedOpcode("slice producer arity")),
                        }
                    };
                    stack.pop();
                    if has_stop {
                        pop_val(stack)?;
                    }
                    if has_start {
                        pop_val(stack)?;
                    }
                    let cont = pop_val(stack)?;
                    // RFC 0074 WS5 — `s[a:b]` on a pinned exact `str`
                    // (unit step): a fresh `str` pin through the
                    // registered helper.
                    if cont == JitType::Str {
                        stmts.push(TStmt {
                            pc: (i - 1) as u32,
                            op: TOp::StrSlice {
                                start: has_start,
                                stop: has_stop,
                                origin,
                            },
                        });
                        stack.push(ESlot::val(JitType::Str));
                        *max_stack = (*max_stack).max(stack.len() as u32);
                        return Ok(());
                    }
                    if cont.elem_lane().is_none() {
                        return Err(JitVerdict::UnsupportedOpcode("slice container lane"));
                    }
                    stmts.push(TStmt {
                        pc: (i - 1) as u32,
                        op: TOp::ListSlice {
                            start: has_start,
                            stop: has_stop,
                            origin,
                        },
                    });
                    stack.push(ESlot::val(cont));
                    *max_stack = (*max_stack).max(stack.len() as u32);
                    return Ok(());
                }
            }
            let idx_slot = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !idx_slot.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            let idx = idx_slot.ty;
            let cont_slot = stack.pop().ok_or(JitVerdict::StackUnderflow)?;
            if !cont_slot.is_plain() {
                return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
            }
            let cont = cont_slot.ty;
            // RFC 0073 WS2 — `d[k]` on a pinned exact dict: the key
            // lane comes from the operand, the value lane from a fresh
            // probe on the container local (inference resolved it on
            // the same live frame, so a miss here is environmental).
            // The interpreter's own subscript for whatever no typed lane
            // covers (`TOp::DynGetItem`).
            macro_rules! dyn_get {
                () => {{
                    if !dyn_op_ok(cont, idx_slot.ty) {
                        return Err(JitVerdict::TypeUnknown);
                    }
                    if cont == JitType::Obj && (probes.py_operator)(pc) {
                        out.py_dyn_calls.push(pc);
                    }
                    *max_call_args = (*max_call_args).max(2);
                    push(TOp::DynGetItem, Some(JitType::Obj), stack, stmts);
                    return Ok(());
                }};
            }
            if cont == JitType::Dict {
                if !matches!(idx, JitType::Int | JitType::Str) {
                    dyn_get!();
                }
                let (_, pv) = cont_slot
                    .src
                    .and_then(|s| (probes.dict)(s))
                    .ok_or(JitVerdict::ProbeMiss("dict value lane"))?;
                if !dict_val_ok(pv) {
                    dyn_get!();
                }
                push(TOp::DictGet { key: idx, val: pv }, Some(pv), stack, stmts);
                return Ok(());
            }
            let mut idx = idx;
            if matches!(idx, JitType::Int | JitType::Obj) {
                if let Some((kind, src)) = buf_operand(code, plan, &cont_slot, probes) {
                    if idx == JitType::Obj {
                        stack.push(cont_slot);
                        stack.push(idx_slot);
                        push(TOp::UnboxInt { depth: 0 }, None, stack, stmts);
                        stack.truncate(stack.len() - 2);
                    }
                    push(TOp::BufGet { kind, src }, Some(kind.elem()), stack, stmts);
                    return Ok(());
                }
            }
            if idx == JitType::Obj && subscr_speculates_int(cont) {
                // A sequence index is guarded as an exact `int`; a miss
                // resumes at the subscript with both operands.
                stack.push(cont_slot);
                stack.push(idx_slot);
                push(TOp::UnboxInt { depth: 0 }, None, stack, stmts);
                stack.pop();
                stack.pop();
                idx = JitType::Int;
            }
            if idx != JitType::Int {
                dyn_get!();
            }
            // A native container element (see the inference arm): the
            // site records the burned `__getitem__` resolution under its
            // probe token, like a method site.
            if cont == JitType::Obj {
                let probe = SE {
                    src: cont_slot.src,
                    path: cont_slot.path,
                    ..SE::known(cont)
                };
                if let Some((slot, res)) = native_getitem(&probe, probes) {
                    let idx = res.token as usize;
                    if method_sites.len() <= idx {
                        method_sites.resize(idx + 1, None);
                    }
                    method_sites[idx] = Some(MethodSiteMeta {
                        slot,
                        name: "__getitem__".to_owned(),
                        arg_count: res.arg_count,
                        min_args: res.min_args,
                        ret: res.ret,
                    });
                    *max_call_args = (*max_call_args).max(1);
                    push(
                        TOp::ObjGetItem {
                            token: res.token,
                            int_result: false,
                        },
                        None,
                        stack,
                        stmts,
                    );
                    stack.push(ESlot {
                        num_hint: true,
                        ..ESlot::val(JitType::Obj)
                    });
                    *max_stack = (*max_stack).max(stack.len() as u32);
                    return Ok(());
                }
            }
            // RFC 0073 WS3 — `s[i]` through the registered helper
            // (ASCII-only O(1); anything else deopts there).
            if cont == JitType::Str {
                push(TOp::StrGetItem, Some(JitType::Str), stack, stmts);
                return Ok(());
            }
            let Some(elem) = cont.elem_lane() else {
                dyn_get!();
            };
            push(TOp::ListGet { elem }, Some(elem), stack, stmts);
        }
        OpCode::StoreSubscr => {
            let n = stack.len();
            if n < 3 {
                return Err(JitVerdict::StackUnderflow);
            }
            let (val, cont, mut idx) = (stack[n - 3].ty, stack[n - 2].ty, stack[n - 1].ty);
            for s in &stack[n - 3..] {
                if !s.is_plain() {
                    return Err(JitVerdict::UnsupportedOpcode("CALL (callee escapes)"));
                }
            }
            if matches!(idx, JitType::Int | JitType::Obj) {
                let to = stack[n - 2];
                if let Some((kind, src)) =
                    buf_operand(code, plan, &to, probes).filter(|(k, _)| k.writable())
                {
                    let fits = val.is_integral()
                        || val == JitType::Obj
                        || (val == JitType::Float && kind.elem() == JitType::Float);
                    if fits {
                        // (An object index or value is guarded as a number
                        // first; a miss resumes at the store.)
                        if idx == JitType::Obj {
                            push(TOp::UnboxInt { depth: 0 }, None, stack, stmts);
                        }
                        if val == JitType::Obj {
                            push(
                                if kind.elem() == JitType::Float {
                                    TOp::UnboxFloat {
                                        depth: 2,
                                        promote: UNBOX_FLOAT_EXACT,
                                    }
                                } else {
                                    TOp::UnboxInt { depth: 2 }
                                },
                                None,
                                stack,
                                stmts,
                            );
                        }
                        stack.truncate(n - 3);
                        push(TOp::BufSet { kind, src }, None, stack, stmts);
                        return Ok(());
                    }
                }
            }
            if idx == JitType::Obj && cont.is_list() {
                // A list index is guarded as an exact `int` (see
                // `BINARY_SUBSCR`).
                push(TOp::UnboxInt { depth: 0 }, None, stack, stmts);
                idx = JitType::Int;
            }
            stack.truncate(n - 3);
            // RFC 0073 WS2 — `d[k] = v` on a pinned exact dict: both
            // lanes come from the operands (an empty dict admits with
            // no probe evidence at all).
            let typed = if cont == JitType::Dict {
                matches!(idx, JitType::Int | JitType::Str) && dict_val_ok(val)
            } else {
                idx == JitType::Int && cont.elem_lane() == Some(val)
            };
            if !typed {
                // The interpreter's own item store (`TOp::DynSetItem`).
                if !dyn_op_ok(val, cont) || !idx.is_representable() {
                    return Err(JitVerdict::TypeUnknown);
                }
                *max_call_args = (*max_call_args).max(3);
                push(TOp::DynSetItem, None, stack, stmts);
                return Ok(());
            }
            if cont == JitType::Dict {
                push(TOp::DictSet { key: idx, val }, None, stack, stmts);
                return Ok(());
            }
            push(TOp::ListSet, None, stack, stmts);
        }
        OpCode::DeleteSubscr => {
            let idx = pop_val(stack)?;
            let cont = pop_val(stack)?;
            if cont != JitType::Dict || !matches!(idx, JitType::Int | JitType::Str) {
                return Err(JitVerdict::UnsupportedOpcode("DELETE_SUBSCR"));
            }
            push(TOp::DictDel { key: idx }, None, stack, stmts);
        }
        // RFC 0073 WS2 — `k in d` / `k not in d` on a pinned exact
        // dict. RFC 0076 WS8 — any other pinned container rides the
        // generic membership helper (`ContainsDyn`).
        OpCode::ContainsOp => {
            let cont = pop_val(stack)?;
            let key = pop_val(stack)?;
            if cont != JitType::Dict {
                if !cont.is_pinned() {
                    return Err(JitVerdict::UnsupportedOpcode(
                        "CONTAINS_OP (container lane)",
                    ));
                }
                *max_call_args = (*max_call_args).max(1);
                push(
                    TOp::ContainsDyn {
                        negate: ins.arg == 1,
                    },
                    Some(JitType::Bool),
                    stack,
                    stmts,
                );
                return Ok(());
            }
            if !matches!(key, JitType::Int | JitType::Str) {
                return Err(JitVerdict::UnsupportedOpcode("dict key lane"));
            }
            push(
                TOp::DictContains {
                    negate: ins.arg == 1,
                    key,
                },
                Some(JitType::Bool),
                stack,
                stmts,
            );
        }
        other => return Err(JitVerdict::UnsupportedOpcode(other.name())),
    }
    Ok(())
}

/// `s = s + t` / `s += t` rebinding the local it read: the interpreter
/// grows such a string in place (the local lets go of its lone
/// reference), where the pinned result here would be copied every time —
/// a loop building a string this way is left interpreted.
fn str_accumulator(code: &CodeObject, i: usize) -> bool {
    let Some(next) = code.instructions.get(i + 1) else {
        return false;
    };
    next.op == OpCode::StoreFast
        && code.instructions[i.saturating_sub(16)..i]
            .iter()
            .any(|p| p.op == OpCode::LoadFast && p.arg == next.arg)
}

/// Choose the IR op + result lane for a binary arithmetic op at emission
/// time (types are all known).
fn lower_bin(kind: ArithKind, a: JitType, b: JitType) -> Result<(TOp, JitType), JitVerdict> {
    if a.is_integral() && b.is_integral() {
        match kind {
            ArithKind::TrueDiv => Ok((TOp::IntTrueDiv, JitType::Float)),
            ArithKind::And | ArithKind::Or | ArithKind::Xor => {
                if a == JitType::Bool && b == JitType::Bool {
                    Ok((TOp::IntArith(kind), JitType::Bool))
                } else {
                    Ok((TOp::IntArith(kind), JitType::Int))
                }
            }
            _ => Ok((TOp::IntArith(kind), JitType::Int)),
        }
    } else if a == JitType::Float && b == JitType::Float {
        match kind {
            ArithKind::Add
            | ArithKind::Sub
            | ArithKind::Mul
            | ArithKind::TrueDiv
            | ArithKind::FloorDiv
            | ArithKind::Mod
            | ArithKind::Pow => Ok((TOp::FloatArith(kind), JitType::Float)),
            _ => Err(JitVerdict::UnsupportedOpcode("float bitop")),
        }
    } else if a == JitType::Str {
        // RFC 0073 WS3 — guarded exact-`str` `+` through the
        // registered `wpjit_str_concat` helper. RFC 0074 WS5 —
        // `str % x` through the registered `wpjit_str_mod` helper
        // (the rhs marshals by tag).
        match kind {
            ArithKind::Add if b == JitType::Str => Ok((TOp::StrConcat, JitType::Str)),
            ArithKind::Mod => Ok((TOp::StrMod, JitType::Str)),
            _ => Err(JitVerdict::UnsupportedOpcode("str binop")),
        }
    } else {
        Err(JitVerdict::MixedArithTypes)
    }
}
