//! RFC 0032 — tier-2 JIT for WeavePy's unboxed numeric frames.
//!
//! This crate compiles the *unboxed numeric/control-flow core* of a
//! [`weavepy_compiler::CodeObject`] — `int`/`float`/`bool` arithmetic,
//! comparisons, the conditional and unconditional jumps, `range`
//! iteration, and `return` — to native machine code via `weavepy-codegen`.
//! Everything outside that subset (containers, attribute access, calls
//! out, exceptions, generators) stays in the interpreter; a frame whose
//! hot region touches an unsupported opcode is reported
//! [`JitStatus::NotJitable`] and never re-attempted.
//!
//! The crate deliberately does **not** depend on `weavepy-vm`: it speaks
//! only in `i64`/`f64`/`bool` lanes plus the side-exit protocol in
//! [`runtime`], so the VM owns the `Object` model and marshals values in
//! and out of a [`runtime::JitFrame`] around each native entry. That
//! keeps the unsafe FFI surface tiny and the dependency graph acyclic.
//!
//! # Safety
//!
//! Entering compiled code is `unsafe` by nature (an indirect call
//! through a function pointer with a `#[repr(C)]` argument). The unsafe
//! is confined to [`engine`] and [`runtime`]; callers interact through
//! the safe [`JitEngine`] API and the [`runtime::JitFrame`] struct.

mod analyze;
mod engine;
mod ir;
mod lower;
mod runtime;
mod value;

pub use analyze::{
    analyze, analyze_for_ret, analyze_frame, analyze_with_probe, analyze_with_probes,
    fills_once_a_turn, returns_none_syntactically, returns_self_syntactically, with_work_budget,
    work_short, CallArg, Carved, JitVerdict, MethodResolution, PathArena, Probes, ELEM_SENTINEL,
    MIN_REGION_TRIPS, OVER_BUDGET, PY_CALLEE_FRAMELESS, PY_CALLEE_GLOBAL,
};
pub use engine::{
    admit_attr_loops, admit_generic_loops, generic_loops_admitted, CompiledFrame, DirectLeaf,
    FieldAt, InlineMethod, JitEngine, OpMix, SiteLayout, NO_HOST_ENGINE,
};
pub use ir::{
    AdapterKind, ArithKind, AttrSiteMeta, BlockId, BufKind, BufSrc, CalleeSpanMeta, CmpKind,
    CompSavedMeta, CtorFieldSrc, GlobalGuard, IterLane, IterLoopMeta, ListLoopMeta, MathFunc,
    MathGuardMeta, MethodRet, MethodSiteMeta, MethodSpanMeta, OsrEntry, PureFn, RangeLoopMeta,
    RangeStep, ResolvedGlobal, SliceOrigin, StrMethod, TBlock, TFunc, TOp, TStmt, TTerm,
    UNBOX_FLOAT_ARITH, UNBOX_FLOAT_CMP, UNBOX_FLOAT_EXACT,
};
pub use runtime::{
    global_obj_list_elem, obj_layout_published, register_attr_get_chain_helper,
    register_attr_helpers, register_buf_items_helper, register_build_map_helper,
    register_build_set_helper, register_cached_attr_chain_helper, register_call_dyn_helper,
    register_call_dyn_int_helper, register_call_method_helper, register_call_native_method_helper,
    register_call_py_helper, register_cell_helpers, register_char_helpers,
    register_const_str_helper, register_contains_dyn_helper, register_dict_del_helper,
    register_dict_helpers, register_dict_iter_helper, register_dyn_attr_helpers,
    register_dyn_item_helpers, register_dyn_op_helpers, register_float_pow_helper,
    register_global_obj_helper, register_guard_method_helper, register_is_obj_helper,
    register_iter_helpers, register_iter_new_helper, register_iter_next_pair_helper,
    register_list_extra_helpers, register_list_from_range_helper, register_list_helpers,
    register_list_next_helper, register_math_helpers, register_math_unary_helper,
    register_method_enter_helper, register_obj_getitem_helper, register_pin_copy_helper,
    register_pin_settle_helper, register_poll_helper, register_release_fresh_helper,
    register_self_call_helpers, register_str_char_helpers, register_str_format_helpers,
    register_str_helpers, register_str_method_helper, register_str_write_helpers,
    register_truth_helper, register_tuple_read_helpers, register_unbox_float_helper,
    register_unbox_int_helper, set_obj_layout, AttrGetChainHelper, AttrGetHelper, AttrSetHelper,
    BuildListHelper, BuildTupleHelper, BytesGetHelper, CachedAttrChainHelper, CallDynHelper,
    CallMethodHelper, CallPyHelper, CallStatus, CellGetHelper, CellSetHelper, DictAccessHelper,
    DynAttrHelper, GetIterHelper, GuardMethodHelper, IterNextHelper, IterNextPairHelper, JitFrame,
    JitStatus, ListAppendHelper, ListFromRangeHelper, ListGetHelper, ListLenHelper, ListNextHelper,
    ListRepeatHelper, ListSetHelper, ListSliceHelper, MathBinaryHelper, MathUnaryHelper,
    MethodEnterHelper, ObjLayout, PinCopyHelper, PollHelper, SelfEnterHelper, SelfExitHelper,
    SelfSlowHelper, SlotTag, StrEqHelper, StrLenHelper, StrModHelper, BUF_AT_ADDRESS, CALL_GAPS,
    DICT_KEY_INT, DICT_KEY_STR, DICT_VAL_FLOAT, DICT_VAL_INT, DICT_VAL_OBJ, INLINE_CALLEE,
    ITER_ELEM_STR, JIT_POLL_STRIDE, MAX_ATTR_CHAIN_LEN, MAX_CACHED_ATTR_CHAIN_LEN,
    METHOD_GUARD_AT_CALL, METHOD_NATIVE, REPEAT_IN_PLACE, ROWS_OF, SLOT_FIELD, UNSET_BITS,
};
pub use value::JitType;

/// Outcome of attempting to compile a code object.
#[derive(Debug)]
pub enum CompileOutcome {
    /// The code object compiled; the engine cached the native function.
    /// Boxed: the frame metadata (spans, sites, guards) dwarfs the
    /// verdict arm.
    Compiled(Box<CompiledFrame>),
    /// The code object is outside the JITable subset. The caller should
    /// record this verdict and stop re-attempting compilation.
    NotJitable(JitVerdict),
}
