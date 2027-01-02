//! The native-call ABI: the `#[repr(C)]` [`JitFrame`] the VM fills
//! before entering compiled code and reads after it exits, plus the
//! side-exit status protocol.
//!
//! A compiled frame is a single native function with the signature
//!
//! ```text
//! extern "C" fn(frame: *mut JitFrame) -> i64   // an i64 JitStatus
//! ```
//!
//! On a [`JitStatus::Returned`] exit the function has written
//! [`JitFrame::ret_bits`] / [`JitFrame::ret_tag`]. On a
//! [`JitStatus::Deopt`] exit it has written [`JitFrame::deopt_pc`] and
//! spilled the live abstract operand stack into
//! [`JitFrame::stack_spill`] / [`JitFrame::stack_tags`] (bottom-to-top)
//! with [`JitFrame::stack_len`] entries, plus written back every
//! JIT-managed local into [`JitFrame::locals`]. The VM then rebuilds its
//! interpreter state and resumes at `deopt_pc`, bit-for-bit as though
//! the JIT had never run.

/// The status returned (as an `i64`) by a compiled frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum JitStatus {
    /// The frame ran to a `RETURN_VALUE`. The return value is in
    /// [`JitFrame::ret_bits`] / [`JitFrame::ret_tag`].
    Returned = 0,
    /// The frame took a side exit. The VM resumes interpretation at
    /// [`JitFrame::deopt_pc`] with the spilled stack + written-back
    /// locals.
    Deopt = 1,
    /// RFC 0059 WS3 — a native Python-to-Python call raised. The frame
    /// state is written back exactly as for [`JitStatus::Deopt`] (with
    /// the call's operands already consumed), [`JitFrame::deopt_pc`]
    /// names the `CALL` instruction for traceback attribution, and the
    /// exception itself travels through the embedder's side channel
    /// (the `wpjit_call_py` helper parked it before returning its
    /// raised status).
    Raised = 2,
    /// RFC 0070 WS2 — a generator body reached `YIELD_VALUE`. The
    /// frame state is written back exactly as for
    /// [`JitStatus::Deopt`], with [`JitFrame::deopt_pc`] naming the
    /// `YIELD_VALUE` instruction itself and the yielded value on top
    /// of the spilled stack: the embedder resumes interpretation *at*
    /// the yield, whose ordinary execution performs the suspension
    /// (park, `gi_frame` consistency, exception-state swap-out).
    /// Distinct from `Deopt` only so the embedder's deopt-backoff
    /// budget ignores it — yielding is the healthy exit of a
    /// generator activation, not a sign of shape trouble.
    Yielded = 3,
}

impl JitStatus {
    /// Decode the raw `i64` a compiled frame returns.
    #[inline]
    #[must_use]
    pub fn from_raw(v: i64) -> JitStatus {
        match v {
            0 => JitStatus::Returned,
            2 => JitStatus::Raised,
            3 => JitStatus::Yielded,
            _ => JitStatus::Deopt,
        }
    }
}

/// Status codes the embedder's `wpjit_call_py` helper returns to native
/// code (RFC 0059 WS3). Distinct from [`JitStatus`]: this is the
/// per-*call* protocol, which the compiled code translates into either
/// a pushed result, a `Deopt` exit (representation/guard trouble), or a
/// `Raised` exit (exception propagation).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum CallStatus {
    /// The callee returned a scalar; `out_bits`/`out_tag` hold it.
    Ok = 0,
    /// The callee raised; the embedder parked the exception. The caller
    /// must take its `Raised` exit at the call's pc.
    Raised = 1,
    /// The callee returned a value native code cannot represent (or a
    /// caller guard no longer holds); the embedder parked the *result*
    /// and set `out_tag` to [`SlotTag::Boxed`]. The caller must deopt
    /// *after* the call with the result spilled — the call must never
    /// re-execute.
    Boxed = 2,
    /// RFC 0069 WS1 — the call was *rejected before running* (a method
    /// guard mismatch: different class, mutated class version, rebound
    /// `__code__`). The caller must deopt **at** the call's pc with the
    /// receiver and arguments spilled, so the interpreter re-executes
    /// the call generically. Never returned once the callee has run.
    Reject = 3,
}

/// How to interpret a `u64` slot in [`JitFrame::locals`] /
/// [`JitFrame::stack_spill`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum SlotTag {
    /// `i64` bit pattern → `Object::Int`.
    Int = 0,
    /// `f64` bit pattern (via `to_bits`) → `Object::Float`.
    Float = 1,
    /// `0`/`1` → `Object::Bool`.
    Bool = 2,
    /// RFC 0059 WS3 — the value is a full Python object parked in the
    /// embedder's side channel (a native call's unrepresentable
    /// result). Only ever appears in a deopt spill, never in locals.
    Boxed = 3,
    /// RFC 0061 WS5 — the value is an index into the embedder's
    /// per-entry pinned-object table (a pinned `list`). The embedder
    /// rebuilds the real object from the table on deopt/return.
    ListPin = 4,
    /// RFC 0065 WS5 — the value is an index into the embedder's
    /// per-entry pinned-object table (a pinned *instance* receiver).
    /// Same reconstruction contract as [`SlotTag::ListPin`].
    ///
    /// RFC 0070 WS1 — the lane is nullable: the bits `-1` (`u64::MAX`,
    /// never a valid pin index) stand for the `None` singleton, and
    /// the embedder rebuilds `None` instead of a table lookup.
    ObjPin = 5,
    /// RFC 0069 WS1 — the Python `None` singleton (a `ReturnNone`
    /// exit, or a provably-`None` method-call result). The bits are
    /// ignored; the embedder rebuilds `Object::None`.
    None = 6,
    /// A call argument slot a keyword call skipped: the call helper
    /// binds the callee's default there before anything reads it. Only
    /// ever appears in a call marshal buffer under [`CALL_GAPS`].
    Default = 7,
    /// A code point → the `str` of that one character (see
    /// [`JitType::Char`]). Only in spills and locals.
    Char = 8,
}

/// Set in the element tag `wpjit_build_list` is given for a list of lists:
/// the rest is the tag of the rows' own elements.
pub const ROWS_OF: i64 = 1 << 8;

/// Set in the pin `wpjit_list_repeat` is given for a list only the
/// expression holds: the result may take its place.
pub const REPEAT_IN_PLACE: i64 = 1 << 32;

/// Set in a `wpjit_call_py` argument count when some marshaled slots
/// are tagged [`SlotTag::Default`].
pub const CALL_GAPS: u32 = 1 << 31;

/// Set in a [`crate::TOp::CallMethod`] token when a native method site's
/// guard runs at the call instead of at its load: nothing between the
/// two can run code (see `TOp::GuardMethod`), so the call helper checks
/// the receiver itself and resolves a miss generically.
pub const METHOD_GUARD_AT_CALL: u32 = 1 << 31;

/// Set in the token the in-line body lookup is asked with for a plain call
/// site: the rest is a callee token, not a method's.
pub const INLINE_CALLEE: u32 = 1 << 29;

/// Set in a [`crate::TOp::CallMethod`] token when the site resolved a
/// native leaf method: its helper never runs Python on this activation's
/// behalf (any call that would leaves through a side exit, which writes
/// the locals back itself), so the call skips the locals write-back.
pub const METHOD_NATIVE: u32 = 1 << 30;

/// Set in an attribute guard's index (see [`ObjLayout::guard_split_idx`])
/// when it names a member slot's position in its class's slot layout
/// rather than a split field's.
pub const SLOT_FIELD: u32 = 1 << 31;

impl SlotTag {
    /// Decode a raw tag written by native code.
    #[inline]
    #[must_use]
    pub fn from_raw(v: u32) -> SlotTag {
        match v {
            1 => SlotTag::Float,
            2 => SlotTag::Bool,
            3 => SlotTag::Boxed,
            4 => SlotTag::ListPin,
            5 => SlotTag::ObjPin,
            6 => SlotTag::None,
            7 => SlotTag::Default,
            8 => SlotTag::Char,
            _ => SlotTag::Int,
        }
    }
}

/// Where the embedder keeps what a pinned instance's field read or write
/// touches, so compiled code can do the common one in line: byte offsets
/// (from the pointer named in each field's doc), the object tags, and the
/// address of the flag that says borrow-free reads are off. The embedder
/// measures and checks them; compiled code falls back to its helpers on
/// anything else.
#[derive(Clone, Copy, Debug, Default)]
pub struct ObjLayout {
    /// [`JitFrame::ctx`] → the pin table's buffer pointer and length.
    pub ctx_pins_ptr: i32,
    pub ctx_pins_len: i32,
    /// A pin: its size, its discriminant byte and the object pin's value,
    /// and where that object sits in it.
    pub pin_size: i32,
    pub pin_tag: i32,
    pub pin_obj_tag: u8,
    pub pin_obj: i32,
    /// [`JitFrame::ctx`] → the attribute guards' shared pointer; that
    /// pointer → the guard array.
    pub ctx_guards: i32,
    pub guards_buf: i32,
    /// A guard: its size, its class version (`u64`), and the split-values
    /// index its name sits at (`u32`, `u32::MAX` for none), or, with
    /// [`SLOT_FIELD`] set, its member slot's position in the class's slot
    /// layout, whose address is then the guard's layout word.
    pub guard_size: i32,
    pub guard_ver: i32,
    pub guard_split_idx: i32,
    pub guard_slot_layout: i32,
    /// A guard's hint (a word): the pin that held the value its site last
    /// read into the object, `str` or `bytes` lane. A read that finds the
    /// same value in the field takes that pin again in line.
    pub guard_last_pin: i32,
    /// Object tags (the first byte of a value); a word payload is at 8, a
    /// `bool`'s at 1.
    pub tag_instance: u8,
    pub tag_int: u8,
    pub tag_float: u8,
    pub tag_bool: u8,
    pub tag_none: u8,
    pub tag_str: u8,
    pub tag_bytes: u8,
    pub tag_list: u8,
    /// A class value's tag (its payload pointer is the class pointer).
    pub tag_type: u8,
    /// An instance value's payload pointer → the instance's class pointer,
    /// its published dict pointer (null while split), its split values'
    /// borrow counter (`i32`) and block pointer (null while empty).
    pub inst_class: i32,
    pub inst_dict_lazy: i32,
    pub inst_split_borrow: i32,
    pub inst_split_block: i32,
    /// A class pointer → its attribute version (`u64`) and its shared
    /// names' pointer.
    pub type_attr_version: i32,
    pub type_shared_keys: i32,
    /// A split block → its names' pointer, its length (`u32`), its capacity
    /// (`u16`), and its first value.
    pub split_keys: i32,
    pub split_len: i32,
    pub split_cap: i32,
    pub split_values: i32,
    /// An instance value's payload pointer → whether it has a native body
    /// (a byte; zero for an ordinary instance).
    pub inst_c_body: i32,
    /// The byte that is nonzero once cells are shared between threads.
    pub cells_unguarded: usize,
    /// A list pin: its discriminant byte's value, where the list pointer
    /// and the element lane (a [`crate::JitType`] byte) sit in it.
    pub pin_list_tag: u8,
    pub pin_list: i32,
    pub pin_list_elem: i32,
    /// A list pointer → its cell's borrow counter (`i32`), and its items'
    /// buffer pointer, length and capacity.
    pub list_borrow: i32,
    pub list_ptr: i32,
    pub list_len: i32,
    pub list_cap: i32,
    /// [`JitFrame::ctx`] → the method entries' shared pointer; that
    /// pointer → the entry array and its length.
    pub ctx_methods: i32,
    pub methods_buf: i32,
    pub methods_len: i32,
    /// A method entry: its size, its class version (`u64`), and its
    /// in-line field update: the field's split index (`u32`, `u32::MAX`
    /// while unarmed), the most split values a receiver may hold without
    /// shadowing the method (`u32`), whether the increment is the call's
    /// argument (`u32`: `1`, else `0`), the literal increment (`i64`),
    /// where the function keeps its code pointer and the code pointer that
    /// must be there (words). The shadow bound and the code pair also
    /// guard a direct method call in line (the code address is null while
    /// they don't).
    pub method_size: i32,
    pub method_ver: i32,
    pub method_upd_idx: i32,
    pub method_upd_shadow: i32,
    pub method_upd_from_arg: i32,
    pub method_upd_inc: i32,
    pub method_upd_code_at: i32,
    pub method_upd_code: i32,
    /// The slot layout's word (a word) of an update whose field is a
    /// `__slots__` member: its index then carries [`SLOT_FIELD`] and is
    /// the member's position in that layout, as an attribute guard's.
    pub method_upd_layout: i32,
    /// Words (or a byte, for `dict_watchers`) that are nonzero while a
    /// call can't be skipped: an observer may be active, a dict watcher
    /// is, or a class may hold an exotic key.
    pub observers: usize,
    pub dict_watchers: usize,
    pub exotic_keys: usize,
    /// The interpreter's gate word (a `u32`, nonzero while it has work
    /// pending), the recursion limit (a word), and [`JitFrame::ctx`] →
    /// the pointer to this thread's call depth (a word), for a call
    /// compiled code runs in line.
    pub hot_gates: usize,
    pub recursion_limit: usize,
    pub ctx_depth_cell: i32,
    /// An instance value's payload pointer → its strong count (a word).
    pub inst_strong: i32,
    /// The byte that is nonzero while counts need atomic updates.
    pub counts_shared: usize,
    /// An instance value's payload pointer → its member slots' borrow
    /// counter (`i32`) and their storage word. While the slots are laid
    /// out over a class's names, the word's low three bits are clear and
    /// it points at the names' pointer, with the values
    /// [`Self::slots_values`] bytes on; every other form's word is a
    /// readable address whose first word isn't a layout's, or has a tag
    /// bit set. `slots_ok` is false when the embedder couldn't measure
    /// them (no slot reads run in line).
    pub slots_ok: bool,
    pub inst_slots_borrow: i32,
    pub inst_slots: i32,
    pub slots_values: i32,
    /// An unset member slot holds the "no value" object, whose tag this
    /// is.
    pub tag_unbound: u8,
}

static OBJ_LAYOUT: std::sync::OnceLock<ObjLayout> = std::sync::OnceLock::new();

/// Publish the embedder's object layout (once; later calls are ignored).
/// Frames compiled from then on read pinned instances' fields in line.
pub fn set_obj_layout(layout: ObjLayout) {
    let _ = OBJ_LAYOUT.set(layout);
}

/// The published object layout.
#[must_use]
pub(crate) fn obj_layout() -> Option<&'static ObjLayout> {
    OBJ_LAYOUT.get()
}

/// Whether an object layout is published, and if so whether it covers
/// member slots (see [`ObjLayout::slots_ok`]): what an embedder needs to
/// tell which attribute sites compiled code handles in line.
#[must_use]
pub fn obj_layout_published() -> Option<bool> {
    OBJ_LAYOUT.get().map(|l| l.slots_ok)
}

/// The exchange buffer the VM passes to a compiled frame.
///
/// The VM owns the backing storage (`Vec<u64>` / `Vec<u32>`); this
/// struct holds raw pointers to it for the duration of one native call.
/// All indices the native code touches are bounded by `n_locals` /
/// `stack_cap`, which the VM sizes from the compiled frame's analysis.
#[repr(C)]
#[derive(Debug)]
pub struct JitFrame {
    /// Slot-indexed local storage, one `u64` per code-object local.
    /// Holds `i64` / `f64`-bits / `bool` per the local's stable type.
    pub locals: *mut u64,
    /// Number of valid entries in [`Self::locals`].
    pub n_locals: u32,
    /// OSR entry: the bytecode pc to begin execution at. `0` enters at
    /// the function start; a recognized loop-header pc enters mid-frame
    /// through the entry dispatch (RFC 0059 WS3b).
    pub entry_pc: u32,

    /// `Returned`: the return value's bit pattern. Also serves as the
    /// out-slot the `wpjit_call_py` helper writes a call result into
    /// (it is dead between calls and only meaningful at `Returned`).
    pub ret_bits: u64,
    /// `Returned`: the return value's [`SlotTag`]. Doubles as the call
    /// helper's out-tag, as above.
    pub ret_tag: u32,

    /// `Deopt`: the bytecode pc to resume interpretation at.
    pub deopt_pc: u32,
    /// `Deopt`: spilled abstract operand stack, bottom-to-top.
    pub stack_spill: *mut u64,
    /// `Deopt`: matching [`SlotTag`]s for [`Self::stack_spill`].
    pub stack_tags: *mut u32,
    /// `Deopt`: number of spilled stack entries.
    pub stack_len: u32,
    /// Capacity of [`Self::stack_spill`] / [`Self::stack_tags`].
    pub stack_cap: u32,

    /// RFC 0059 WS3 — opaque embedder context for the `wpjit_call_py`
    /// helper (the VM's per-activation `CallCtx`: interpreter pointer,
    /// callee table, caller guards). Null when the frame makes no calls.
    pub ctx: *mut u8,
    /// Argument marshal buffer for native Python-to-Python calls, at
    /// least `max_call_args` wide.
    pub call_args: *mut u64,
    /// Matching [`SlotTag`]s for [`Self::call_args`].
    pub call_tags: *mut u32,
    /// The loop-header poll countdown at the last exit (see
    /// [`JIT_POLL_STRIDE`]): with the activation's poll count, how many
    /// loop iterations it ran natively. Left as seeded by code without
    /// loops.
    pub poll_left: i64,
}

impl JitFrame {
    /// Reinterpret an `f64` as the `u64` stored in a slot.
    #[inline]
    #[must_use]
    pub fn f64_to_bits(v: f64) -> u64 {
        v.to_bits()
    }

    /// Reinterpret a slot's `u64` as the `f64` it encodes.
    #[inline]
    #[must_use]
    pub fn bits_to_f64(bits: u64) -> f64 {
        f64::from_bits(bits)
    }
}

/// The embedder's Python-to-Python call helper (RFC 0059 WS3). Compiled
/// code marshals the arguments into [`JitFrame::call_args`] /
/// [`JitFrame::call_tags`] (bottom-to-top), then calls this with the
/// callee-table `token`, the argument count, and the [`SlotTag`] the
/// caller expects back. The helper performs the full call through the
/// interpreter and returns a [`CallStatus`]; on `Ok` it has written the
/// result into [`JitFrame::ret_bits`] / [`JitFrame::ret_tag`].
///
/// # Safety contract (for implementors)
///
/// `frame` is the same pointer the native function was entered with; it
/// and its buffers stay valid for the whole native activation. The
/// helper may run arbitrary Python (including re-entering compiled
/// code) but must not unwind across the FFI boundary.
pub type CallPyHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, token: u32, argc: u32, expect_tag: u32) -> i64;

/// The registered [`CallPyHelper`], as a `usize` so lowering can burn it
/// into compiled code as an absolute address. `0` = not registered
/// (frames containing calls then refuse to compile).
static CALL_PY_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide Python-call helper. Must be called before
/// the first frame containing a `CallPy` is compiled; later calls must
/// pass the same function (compiled code holds burned-in addresses).
pub fn register_call_py_helper(helper: CallPyHelper) {
    CALL_PY_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

/// The registered helper's address, or 0 when absent.
#[must_use]
pub(crate) fn call_py_helper_addr() -> usize {
    CALL_PY_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// The embedder's direct self-call helpers (see
/// `engine::self_direct_eligible`): a scalar frame calls itself natively,
/// its callee's [`JitFrame`] on the native stack and the caller's
/// embedder context shared.
///
/// - [`SelfEnterHelper`] charges one activation (recursion depth, GIL
///   countdown) before the call: `0` to call directly, non-zero to take
///   the ordinary `wpjit_call_py` path instead (nothing charged).
/// - [`SelfExitHelper`] releases the charge after the callee returns.
/// - [`SelfSlowHelper`] finishes a callee that did not return: its
///   [`JitStatus`] (`Deopt` or `Raised`) with its frame still live.
///   Returns a [`CallStatus`] for the caller, as the call helper does.
pub type SelfEnterHelper = unsafe extern "C" fn(frame: *mut JitFrame) -> i64;
/// See [`SelfEnterHelper`].
pub type SelfExitHelper = unsafe extern "C" fn(frame: *mut JitFrame) -> i64;
/// See [`SelfEnterHelper`].
pub type SelfSlowHelper = unsafe extern "C" fn(
    frame: *mut JitFrame,
    callee: *mut JitFrame,
    status: i64,
    token: i64,
    expect_tag: i64,
) -> i64;

static SELF_ENTER_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SELF_EXIT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SELF_SLOW_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the direct self-call helpers (see [`SelfEnterHelper`]).
pub fn register_self_call_helpers(
    enter: SelfEnterHelper,
    exit: SelfExitHelper,
    slow: SelfSlowHelper,
) {
    use std::sync::atomic::Ordering::Release;
    SELF_ENTER_HELPER.store(enter as usize, Release);
    SELF_EXIT_HELPER.store(exit as usize, Release);
    SELF_SLOW_HELPER.store(slow as usize, Release);
}

/// The registered self-call helpers' addresses (enter, exit, slow), or
/// `None` when any is absent.
#[must_use]
pub(crate) fn self_call_helper_addrs() -> Option<(usize, usize, usize)> {
    use std::sync::atomic::Ordering::Acquire;
    let a = SELF_ENTER_HELPER.load(Acquire);
    let b = SELF_EXIT_HELPER.load(Acquire);
    let c = SELF_SLOW_HELPER.load(Acquire);
    (a != 0 && b != 0 && c != 0).then_some((a, b, c))
}

/// RFC 0061 WS5 — the embedder's pinned-list *read* helper. `pin`
/// indexes the per-entry pinned-object table on the embedder context;
/// `idx` is the (possibly negative) Python index. Returns `0` (Ok) with
/// the element's bits written into [`JitFrame::ret_bits`], or non-zero
/// when the access must deopt (out of range, or the element no longer
/// matches the pinned lane — aliased mutation through a callee).
///
/// # Safety contract (for implementors)
///
/// Same as [`CallPyHelper`]: `frame`/`ctx` are the live buffers of the
/// current native activation. The helper must not run Python code and
/// must not unwind across the FFI boundary.
pub type ListGetHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, idx: i64) -> i64;

/// RFC 0061 WS5 — the embedder's pinned-list *write* helper. The value
/// to store is pre-staged in [`JitFrame::ret_bits`] (interpreted per
/// the pin's element lane); returns `0` (Ok) or non-zero to deopt
/// (out of range). Same safety contract as [`ListGetHelper`].
pub type ListSetHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, idx: i64) -> i64;

static LIST_GET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIST_SET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide pinned-list helpers (RFC 0061 WS5). Must
/// precede the first compile of a frame containing list ops; later
/// calls must pass the same functions.
pub fn register_list_helpers(get: ListGetHelper, set: ListSetHelper) {
    LIST_GET_HELPER.store(get as usize, std::sync::atomic::Ordering::Release);
    LIST_SET_HELPER.store(set as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn list_get_helper_addr() -> usize {
    LIST_GET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn list_set_helper_addr() -> usize {
    LIST_SET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0065 WS5 — the embedder's pinned-list *length* helper. Returns
/// the list's length (always `>= 0`), or a negative value on a
/// pin-table miss (defensive — deopts). Never runs Python code and
/// never drops a heap object; same safety contract as
/// [`ListGetHelper`].
pub type ListLenHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64) -> i64;

/// RFC 0065 WS5 — the embedder's pinned-list *append* helper. The
/// value to append is pre-staged in [`JitFrame::ret_bits`] with its
/// [`JitFrame::ret_tag`]. Generic lists accept native scalars or object
/// pins; typed lists require their exact element lane. Returns `0` (Ok) or
/// non-zero to deopt (defensive). Same safety contract as
/// [`ListGetHelper`].
pub type ListAppendHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64) -> i64;

static LIST_LEN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIST_APPEND_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide pinned-list length/append helpers
/// (RFC 0065 WS5). Must precede the first compile of a frame
/// containing `ListLen`/`ListAppend` ops.
pub fn register_list_extra_helpers(len: ListLenHelper, append: ListAppendHelper) {
    LIST_LEN_HELPER.store(len as usize, std::sync::atomic::Ordering::Release);
    LIST_APPEND_HELPER.store(append as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn list_len_helper_addr() -> usize {
    LIST_LEN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn list_append_helper_addr() -> usize {
    LIST_APPEND_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0076 WS6 — the embedder's closure-cell *read* helper. `idx`
/// indexes the activation's cell array (`cellvars` then `freevars`,
/// the interpreter's `LOAD_DEREF` layout) and `lane` is the site's
/// burned [`crate::value::JitType::cell_lane_code`] — both
/// compile-time constants. Returns `0` (Ok) with the cell value's bits in
/// [`JitFrame::ret_bits`], or non-zero to deopt — the cell is unbound
/// (the interpreter re-executes and raises the exact
/// `NameError`/`UnboundLocalError`) or its value left the burned lane
/// (an aliased write through another closure). Never runs Python code;
/// same safety contract as [`ListGetHelper`].
pub type CellGetHelper = unsafe extern "C" fn(frame: *mut JitFrame, idx: i64, lane: i64) -> i64;

/// RFC 0076 WS6 — the embedder's closure-cell *write* helper. The
/// value is pre-staged in [`JitFrame::ret_bits`], interpreted per the
/// site's burned `lane` code; returns `0` (Ok) or non-zero to deopt
/// (a displaced heap value must drop on the interpreter's store
/// path). Same safety contract as [`ListGetHelper`].
pub type CellSetHelper = unsafe extern "C" fn(frame: *mut JitFrame, idx: i64, lane: i64) -> i64;

static CELL_GET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static CELL_SET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide closure-cell helpers (RFC 0076 WS6).
/// Must precede the first compile of a frame containing
/// `CellGet`/`CellSet` ops.
pub fn register_cell_helpers(get: CellGetHelper, set: CellSetHelper) {
    CELL_GET_HELPER.store(get as usize, std::sync::atomic::Ordering::Release);
    CELL_SET_HELPER.store(set as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn cell_get_helper_addr() -> usize {
    CELL_GET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn cell_set_helper_addr() -> usize {
    CELL_SET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0071 WS4 — the embedder's list-loop *step* helper, called by
/// the [`crate::ir::TTerm::ForList`] terminator each iteration with
/// the pinned list and the current index. Re-checks the index against
/// the live length and re-validates the element lane. Returns:
///
/// - `0` — an element was yielded; its lane-typed bits are in
///   [`JitFrame::ret_bits`] (an object element was pinned; `None`
///   rides as `-1`);
/// - `1` — the list is exhausted (index ≥ live length);
/// - any other value — deopt at the header pc (element-shape
///   surprise, pin miss, or pin-cap pressure).
///
/// `own` is the pin the loop keeps for its elements (see
/// [`crate::lower::own_steps`]), which an object element is put in, or
/// `-1` for a step without one, whose object gets a pin of its own.
///
/// Never runs Python code; same safety contract as [`ListGetHelper`].
pub type ListNextHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, idx: i64, own: i64) -> i64;

static LIST_NEXT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide list-loop step helper (RFC 0071 WS4).
/// Must precede the first compile of a frame containing a `ForList`
/// terminator.
pub fn register_list_next_helper(next: ListNextHelper) {
    LIST_NEXT_HELPER.store(next as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn list_next_helper_addr() -> usize {
    LIST_NEXT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// The embedder's *pin copy* helper: another pin for what the pin `pin`
/// holds, a loop's own (see [`crate::lower::own_steps`]) that its next
/// step refills (`-1`, `None`, stays); `into`, one of a local's own, when
/// it isn't negative. Never fails, and never runs Python
/// code; same safety contract as [`ListGetHelper`].
pub type PinCopyHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, into: i64) -> i64;

static PIN_COPY_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide pin copy helper. Without one, no loop keeps
/// a pin of its own.
pub fn register_pin_copy_helper(copy: PinCopyHelper) {
    PIN_COPY_HELPER.store(copy as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn pin_copy_helper_addr() -> usize {
    PIN_COPY_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static PIN_SETTLE_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide pin settling helper, of [`PinCopyHelper`]'s
/// shape: `pin`, the result of the call just made, moves into the pin
/// `into` that the local it's stored in keeps, when the call pinned it
/// fresh, and what that held is let go of. Answers the pin that holds the
/// value then: `into`, or `pin` when it stays. Without one, no local keeps
/// a pin for the results of calls.
pub fn register_pin_settle_helper(settle: PinCopyHelper) {
    PIN_SETTLE_HELPER.store(settle as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn pin_settle_helper_addr() -> usize {
    PIN_SETTLE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0071 WS6 — the embedder's pinned-`str` equality helper. Both
/// operands are pin-table indices; identical pins and pointer-equal
/// payloads answer before any content compare. Returns `0` (unequal),
/// `1` (equal), or any other value to deopt (pin miss — defensive).
/// Never runs Python code; same safety contract as [`ListGetHelper`].
pub type StrEqHelper = unsafe extern "C" fn(frame: *mut JitFrame, a: i64, b: i64) -> i64;

/// RFC 0071 WS6 — the embedder's pinned-`str`/`bytes` *length* helper
/// (`str` answers the character count, `bytes` the byte count).
/// Returns the length (always `>= 0`) or a negative value to deopt
/// (pin miss). Same safety contract as [`ListGetHelper`].
pub type StrLenHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64) -> i64;

/// RFC 0071 WS6 — the embedder's pinned-`bytes` subscript helper.
/// Returns `0` with the byte value in [`JitFrame::ret_bits`], or
/// non-zero to deopt (out of range, pin miss); negative indices are
/// normalized against the length first. Same safety contract as
/// [`ListGetHelper`].
pub type BytesGetHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, idx: i64) -> i64;

static STR_EQ_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static IS_OBJ_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide object identity helper ([`crate::ir::TOp::IsObj`]):
/// `1` when the two object-lane values (pin indices, or `-1` for `None`)
/// name the same object, `0` when not, anything above `1` to deopt (a
/// pin miss). Never runs Python code. Shares the [`StrEqHelper`] shape.
/// Must precede the first compile of a frame containing `IsObj`.
pub fn register_is_obj_helper(f: StrEqHelper) {
    IS_OBJ_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn is_obj_helper_addr() -> usize {
    IS_OBJ_HELPER.load(std::sync::atomic::Ordering::Acquire)
}
static STR_LEN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide string/bytes read helpers (RFC 0071 WS6).
/// Must precede the first compile of a frame containing `StrEq`,
/// or `StrLen` ops.
pub fn register_str_helpers(eq: StrEqHelper, str_len: StrLenHelper) {
    STR_EQ_HELPER.store(eq as usize, std::sync::atomic::Ordering::Release);
    STR_LEN_HELPER.store(str_len as usize, std::sync::atomic::Ordering::Release);
}

static BUF_ITEMS_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide container-header helper: `(frame, pin,
/// kind) -> items`, the address of the items of the pinned container,
/// their count in `ret_bits`, or zero when the pin holds no container of
/// that [`crate::ir::BufKind`]. It runs no Python code. Must precede the
/// first compile of a frame containing `BufGet`, `BufSet` or `BufLen` ops.
pub fn register_buf_items_helper(items: BytesGetHelper) {
    BUF_ITEMS_HELPER.store(items as usize, std::sync::atomic::Ordering::Release);
}

/// Set in the kind passed to the container-header helper when what it's
/// given is the address of the container's value (an instance's field)
/// rather than a pin.
pub const BUF_AT_ADDRESS: i64 = 1 << 8;

#[must_use]
pub(crate) fn buf_items_helper_addr() -> usize {
    BUF_ITEMS_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// The `wpjit_char_str` helper (see [`crate::ir::TOp::CharToStr`]): the pin
/// of the one-character string of a code point. It never fails and runs no
/// Python code.
///
/// Beside it the `wpjit_char_is` helper: what a test of `str` (a
/// [`crate::ir::StrMethod`]'s number) says of a character that isn't ASCII,
/// 0 or 1, or the character a change of case makes it, negative where
/// that's no single one.
pub fn register_char_helpers(f: StrLenHelper, is: BytesGetHelper) {
    CHAR_IS_HELPER.store(is as usize, std::sync::atomic::Ordering::Release);
    CHAR_STR_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn char_str_helper_addr() -> usize {
    CHAR_STR_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn char_is_helper_addr() -> usize {
    CHAR_IS_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static CHAR_IS_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static CHAR_STR_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STR_ORD_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STR_ORD_AT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STR_CHR_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide character helpers: `ord` of a pinned `str`
/// (its one code point), `ord` of the character at an index of one, and
/// `chr` of an int (the new `str`'s pin). A negative answer deopts. Must
/// precede the first compile of a frame containing `StrOrd`, `StrOrdAt`
/// or `StrChr` ops.
pub fn register_str_char_helpers(ord: StrLenHelper, ord_at: BytesGetHelper, chr: StrLenHelper) {
    STR_ORD_AT_HELPER.store(ord_at as usize, std::sync::atomic::Ordering::Release);
    STR_CHR_HELPER.store(chr as usize, std::sync::atomic::Ordering::Release);
    STR_ORD_HELPER.store(ord as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn str_ord_helper_addr() -> usize {
    STR_ORD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn str_ord_at_helper_addr() -> usize {
    STR_ORD_AT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn str_chr_helper_addr() -> usize {
    STR_CHR_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn str_eq_helper_addr() -> usize {
    STR_EQ_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn str_len_helper_addr() -> usize {
    STR_LEN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0073 WS2 — key-lane discriminant passed to the dict helpers
/// (burned per site by the lowering): the key operand's bits are a
/// signed integer.
pub const DICT_KEY_INT: i64 = 0;
/// The key operand's bits are a pin-table index of an exact `str`.
pub const DICT_KEY_STR: i64 = 1;
/// RFC 0073 WS2 — value-lane discriminants for the dict helpers.
pub const DICT_VAL_INT: i64 = 0;
pub const DICT_VAL_FLOAT: i64 = 1;
/// The value rides the nullable object lane (pin index, `-1` = `None`).
pub const DICT_VAL_OBJ: i64 = 2;

/// RFC 0073 WS2 — the shared dict-access helper shape:
/// `(frame, pin, key_bits, key_tag, val_tag) -> status` with `status`
/// `0` = ok (result, if any, in `ret_bits`), `1` = deopt at the op's
/// pc, `2` = raised (the helper parked the exception — the missing-key
/// `KeyError`). For `set` the value is pre-staged in `ret_bits`; for
/// `contains` the `bool` result lands in `ret_bits` and `val_tag` is
/// ignored. Same safety contract as [`ListGetHelper`].
pub type DictAccessHelper = unsafe extern "C" fn(
    frame: *mut JitFrame,
    pin: i64,
    key_bits: i64,
    key_tag: i64,
    val_tag: i64,
) -> i64;

static DICT_GET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DICT_SET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DICT_CONTAINS_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static DICT_LEN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DICT_DEL_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the `DictDel` helper (same shape as the other dict-lane
/// helpers; the value tag is unused). Must precede the first compile of
/// a frame containing `DictDel` ops.
pub fn register_dict_del_helper(del: DictAccessHelper) {
    DICT_DEL_HELPER.store(del as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn dict_del_helper_addr() -> usize {
    DICT_DEL_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// Register the process-wide dict-lane helpers (RFC 0073 WS2). Must
/// precede the first compile of a frame containing `DictGet`,
/// `DictSet`, `DictContains`, or `DictLen` ops. `len` shares the
/// [`StrLenHelper`] `(frame, pin) -> status` shape.
pub fn register_dict_helpers(
    get: DictAccessHelper,
    set: DictAccessHelper,
    contains: DictAccessHelper,
    len: StrLenHelper,
) {
    DICT_GET_HELPER.store(get as usize, std::sync::atomic::Ordering::Release);
    DICT_SET_HELPER.store(set as usize, std::sync::atomic::Ordering::Release);
    DICT_CONTAINS_HELPER.store(contains as usize, std::sync::atomic::Ordering::Release);
    DICT_LEN_HELPER.store(len as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn dict_get_helper_addr() -> usize {
    DICT_GET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dict_set_helper_addr() -> usize {
    DICT_SET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dict_contains_helper_addr() -> usize {
    DICT_CONTAINS_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dict_len_helper_addr() -> usize {
    DICT_LEN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0071 WS4 — the embedder's opaque-iterator *capture* helper,
/// called by [`crate::ir::TOp::IterCapture`] behind an erased
/// `GET_ITER` whose operand rides the object lane. Admits only
/// objects where `iter(x) is x` (generators, builtin iterators);
/// returns `0` (the pin may be stored as the loop's iterator) or
/// non-zero to deopt (the interpreter executes the `GET_ITER` — and
/// the loop — generically). Never runs Python code; same safety
/// contract as [`ListGetHelper`].
pub type GetIterHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64) -> i64;

/// RFC 0071 WS4 — the embedder's opaque-iterator *step* helper,
/// called by the [`crate::ir::TTerm::ForIter`] terminator each
/// iteration with the pinned iterator and the compiled element lane
/// (a [`SlotTag`] discriminant). **Runs Python code** (the iterator
/// protocol through the interpreter core — generator bodies,
/// `__next__`). Returns:
///
/// - `0` — an element was yielded in the compiled lane; its bits are
///   in [`JitFrame::ret_bits`] (an object element was pinned; `None`
///   rides as `-1`);
/// - `1` — the iterator is exhausted (the pin stays — it may be
///   shared with a local slot — and dies with the activation under
///   RFC 0070's runtime-pin drain);
/// - `2` — deopt at the header pc, nothing consumed (pin miss);
/// - `3` — the element was consumed but is outside the compiled
///   lane: its raw object was pinned (index in `ret_bits`, `None` as
///   `-1`) and the deopt resumes at the fused store's pc with the
///   element spilled on top;
/// - `4` — the iterator raised; the exception is parked for the
///   ordinary `Raised` exit at the header pc.
pub type IterNextHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, elem_tag: i64) -> i64;

/// RFC 0071 WS4 — the embedder's `BUILD_LIST` helper: build a fresh
/// list from `n` elements staged in the marshal buffer (lane-tagged
/// per `elem_tag`; `none_fill` passes `n` with an empty buffer), pin
/// it, and return the pin index — or a negative value to deopt (cap
/// pressure). RFC 0073 WS1 — a *negative* `elem_tag` means the
/// elements carry per-slot [`SlotTag`]s in [`JitFrame::call_tags`]
/// (a mixed-lane literal); each element boxes by its own tag and the
/// result rides the object-element lane. Never runs Python code;
/// same safety contract as [`ListGetHelper`].
///
/// For an empty list (`n` of 0), `none_fill` of 2 or more is two more than
/// the items to make room for, and a negative one is less by one than the
/// complement of the pin of a list with as many items as will come.
pub type BuildListHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, n: i64, elem_tag: i64, none_fill: i64) -> i64;

/// RFC 0073 WS1 — the embedder's `BUILD_TUPLE` helper: build a fresh
/// tuple from `n` elements staged in the marshal buffer with per-slot
/// [`SlotTag`]s in [`JitFrame::call_tags`], pin it on the object
/// lane, and return the pin index — or a negative value to deopt
/// (cap pressure). Never runs Python code; same safety contract as
/// [`ListGetHelper`].
///
/// For a tuple literal, `n` holds the pin of a list to append the tuple to,
/// plus one, in its high half (0 for none); the answer is then 0.
pub type BuildTupleHelper = unsafe extern "C" fn(frame: *mut JitFrame, n: i64) -> i64;

/// RFC 0071 WS4 — the embedder's `list * int` helper: build the
/// repeated list (element `Arc`s shared, CPython's aliasing), pin it
/// on the same lane, and return the pin index — or a negative value
/// to deopt. Never runs Python code.
pub type ListRepeatHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, count: i64) -> i64;

/// RFC 0071 WS4 — the embedder's list *slice* helper (`xs[a:b]`,
/// unit step): bounds are pre-clamped CPython-style; `i64::MIN`
/// marks an absent bound. Returns the fresh pin index or a negative
/// value to deopt. Never runs Python code.
pub type ListSliceHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, start: i64, stop: i64) -> i64;

static GET_ITER_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ITER_NEXT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static BUILD_LIST_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static BUILD_TUPLE_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIST_REPEAT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIST_SLICE_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static LIST_FROM_RANGE_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The embedder's `list(range(start, stop))` helper: build the fresh
/// `int` list, pin it, and return the pin index — or a negative value
/// to deopt (cap pressure, or a length the interpreter should refuse).
/// Never runs Python code; shares the [`ListRepeatHelper`] shape.
pub type ListFromRangeHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, start: i64, stop: i64) -> i64;

/// Register the `list(range(...))` helper. Must precede the first
/// compile of a frame containing `ListFromRange`.
pub fn register_list_from_range_helper(f: ListFromRangeHelper) {
    LIST_FROM_RANGE_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn list_from_range_helper_addr() -> usize {
    LIST_FROM_RANGE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// Register the process-wide opaque-iterator and list/tuple
/// construction helpers (RFC 0071 WS4 / RFC 0073 WS1). Must precede
/// the first compile of a frame containing `ForIter`, `IterCapture`,
/// `BuildList`, `BuildTuple`, `ListRepeat`, or `ListSlice`.
pub fn register_iter_helpers(
    get_iter: GetIterHelper,
    next: IterNextHelper,
    build: BuildListHelper,
    build_tuple: BuildTupleHelper,
    repeat: ListRepeatHelper,
    slice: ListSliceHelper,
) {
    GET_ITER_HELPER.store(get_iter as usize, std::sync::atomic::Ordering::Release);
    ITER_NEXT_HELPER.store(next as usize, std::sync::atomic::Ordering::Release);
    BUILD_LIST_HELPER.store(build as usize, std::sync::atomic::Ordering::Release);
    BUILD_TUPLE_HELPER.store(build_tuple as usize, std::sync::atomic::Ordering::Release);
    LIST_REPEAT_HELPER.store(repeat as usize, std::sync::atomic::Ordering::Release);
    LIST_SLICE_HELPER.store(slice as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn get_iter_helper_addr() -> usize {
    GET_ITER_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn iter_next_helper_addr() -> usize {
    ITER_NEXT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn build_list_helper_addr() -> usize {
    BUILD_LIST_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn build_tuple_helper_addr() -> usize {
    BUILD_TUPLE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn list_repeat_helper_addr() -> usize {
    LIST_REPEAT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn list_slice_helper_addr() -> usize {
    LIST_SLICE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static BUILD_MAP_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide `BUILD_MAP` helper (RFC 0073 WS2): build
/// a fresh dict from `n` key/value pairs staged in the marshal buffer
/// (interleaved `k1, v1, …`, per-slot tags), pin it, and return the
/// pin index — or a negative value to deopt (cap pressure, or a key
/// outside the `str`/`int` lanes). Shares the [`BuildTupleHelper`]
/// `(frame, n) -> i64` shape (`n` counts *pairs*). Must precede the
/// first compile of a frame containing `BuildMap`.
pub fn register_build_map_helper(f: BuildTupleHelper) {
    BUILD_MAP_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn build_map_helper_addr() -> usize {
    BUILD_MAP_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static CONST_STR_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide `str`-constant helper (RFC 0073 WS2):
/// materialize the activation's code-object constant `idx` as an
/// exact `str` pin, memoized per `(activation, idx)` so loops reuse
/// one pin. Returns the pin index or a negative value to deopt (cap
/// pressure). Shares the [`StrLenHelper`] `(frame, i64) -> i64`
/// shape. Must precede the first compile of a frame containing
/// `PushConstStr`.
pub fn register_const_str_helper(f: StrLenHelper) {
    CONST_STR_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn const_str_helper_addr() -> usize {
    CONST_STR_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static CONST_TUPLE_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static TUPLE_LEN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register helpers for immutable tuple constants and exact-tuple length.
/// Both return a negative value to deopt without running Python code.
/// Registration must precede compilation of either operation.
pub fn register_tuple_read_helpers(constant: StrLenHelper, len: StrLenHelper) {
    CONST_TUPLE_HELPER.store(constant as usize, std::sync::atomic::Ordering::Release);
    TUPLE_LEN_HELPER.store(len as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn const_tuple_helper_addr() -> usize {
    CONST_TUPLE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn tuple_len_helper_addr() -> usize {
    TUPLE_LEN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static UNBOX_INT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the exact-integer pin guard. On success it writes the integer
/// to frame.ret_bits and returns zero. A nonzero status deopts without
/// invoking Python code or changing the pinned object.
pub fn register_unbox_int_helper(f: StrLenHelper) {
    UNBOX_INT_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn unbox_int_helper_addr() -> usize {
    UNBOX_INT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static UNBOX_FLOAT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the `float` pin guard ([`crate::ir::TOp::UnboxFloat`]). Its
/// argument packs the pin (low 32 bits) with the promotion mode (high
/// bits; a negative argument is the `None` pin). On success it writes
/// the `f64` bits to frame.ret_bits and returns zero; a nonzero status
/// deopts without invoking Python code.
pub fn register_unbox_float_helper(f: StrLenHelper) {
    UNBOX_FLOAT_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn unbox_float_helper_addr() -> usize {
    UNBOX_FLOAT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static DICT_ITER_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide dict-iterator capture helper (RFC 0073
/// WS2): materialize the pinned exact dict's real `DictKeys` iterator
/// and answer its fresh pin index — or a negative value to deopt
/// (pin surprise, cap pressure). Shares the [`StrLenHelper`]
/// `(frame, pin) -> i64` shape. Must precede the first compile of a
/// frame containing `DictIterNew`.
pub fn register_dict_iter_helper(f: StrLenHelper) {
    DICT_ITER_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn dict_iter_helper_addr() -> usize {
    DICT_ITER_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static STR_CONCAT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STR_GET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static BUILD_STRING_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide string write-lane helpers (RFC 0073
/// WS3): `concat` joins two `str` pins (`(frame, a_pin, b_pin) ->
/// pin-or-negative`, the [`ListGetHelper`] shape), `get` is ASCII-only
/// `s[i]` (`(frame, pin, idx) -> pin-or-negative`, same shape), and
/// `build` concatenates `n` staged `str` pins (`(frame, n) ->
/// pin-or-negative`, the [`BuildTupleHelper`] shape). Must precede the
/// first compile of a frame containing `StrConcat`, `StrGetItem`, or
/// `BuildString`.
pub fn register_str_write_helpers(
    concat: ListGetHelper,
    get: ListGetHelper,
    build: BuildTupleHelper,
) {
    STR_CONCAT_HELPER.store(concat as usize, std::sync::atomic::Ordering::Release);
    STR_GET_HELPER.store(get as usize, std::sync::atomic::Ordering::Release);
    BUILD_STRING_HELPER.store(build as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn str_concat_helper_addr() -> usize {
    STR_CONCAT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn str_get_helper_addr() -> usize {
    STR_GET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn build_string_helper_addr() -> usize {
    BUILD_STRING_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0073 WS2 — the `wpjit_iter_next` element discriminant for an
/// exact-`str` element lane (a dict-keys loop over str keys). The
/// [`SlotTag`] domain collapses `Str` into `ObjPin`, whose packing
/// only admits instances; this out-of-band value tells the step
/// helper to pin exact-`str` elements (anything else surrenders the
/// consumed element through the store-pc deopt).
pub const ITER_ELEM_STR: i64 = 100;

/// RFC 0067 WS2 — the embedder's eval-breaker poll. Called from loop
/// headers every `JIT_POLL_STRIDE` iterations: the embedder performs
/// its cooperative GIL hand-off inline (no interpreter state needed)
/// and returns non-zero iff pending work *requires* the interpreter
/// (signals, parked finalizers, async exceptions, finalization,
/// observer installation) — the caller then takes the standard deopt
/// exit at the loop-header pc so the interpreter's prologue handles
/// the work with full fidelity.
///
/// # Safety contract (for implementors)
///
/// Same as [`ListGetHelper`]: `frame` is the live buffer of the
/// current native activation. The helper may block (GIL hand-off) but
/// must not run Python code and must not unwind across the FFI
/// boundary.
pub type PollHelper = unsafe extern "C" fn(frame: *mut JitFrame) -> i64;

/// How many loop iterations run between two `PollHelper` calls. A
/// tight native loop covers a stride in single-digit microseconds —
/// far inside the 5 ms GIL switch interval — and the quiet-path cost
/// is one register decrement + predictable branch per iteration.
pub const JIT_POLL_STRIDE: i64 = 1024;

/// What the slot of a local that isn't bound holds, in any lane: an exit
/// leaves such a local unbound. (A quiet NaN whose payload no arithmetic
/// makes; no pin index; as an int, a number some 2^53 short of the largest,
/// which nothing arrives at but by chance, once in 2^64.)
pub const UNSET_BITS: u64 = 0x7ff8_6b1d_93c5_e2a7;

static POLL_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide eval-breaker poll helper (RFC 0067 WS2).
/// Should precede the first compile; frames compiled while it is
/// unregistered (e.g. this crate's standalone unit tests) simply emit
/// no polls — a liveness property, never a correctness one.
pub fn register_poll_helper(poll: PollHelper) {
    POLL_HELPER.store(poll as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn poll_helper_addr() -> usize {
    POLL_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0065 WS5 — the embedder's pinned-instance attribute *read*
/// helper. `pin` indexes the pinned-object table; `site` indexes the
/// compiled frame's attribute-site table (name, class fingerprint,
/// dict index, value lane). Returns `0` (Ok) with the value's bits in
/// [`JitFrame::ret_bits`], or non-zero to deopt (class changed, dict
/// reshaped, value left its lane). Never runs Python code; same
/// safety contract as [`CallPyHelper`].
pub type AttrGetHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, site: i64) -> i64;

/// RFC 0065 WS5 — the embedder's pinned-instance attribute *write*
/// helper. The value is pre-staged in [`JitFrame::ret_bits`]
/// (interpreted per the site's lane); returns `0` (Ok) or non-zero to
/// deopt — including when the *displaced* value is a heap object,
/// whose drop belongs to the interpreter's store path. Same safety
/// contract as [`AttrGetHelper`].
pub type AttrSetHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, site: i64) -> i64;

/// Maximum number of consecutive attribute reads in one callback-free helper.
/// Receiver provenance needs at most one fewer links to specialize this many
/// reads. Keep lowering and the VM's ABI validation on this shared bound.
pub const MAX_ATTR_CHAIN_LEN: usize = 8;

/// Optional fused read of two to eight consecutive attribute sites. A miss
/// must leave Python state unchanged: the caller resumes at the first read.
/// Intermediate values are borrowed; only the final result may acquire a pin.
/// The helper must never run Python. Same safety contract as [`AttrGetHelper`].
pub type AttrGetChainHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, first_site: i64, count: i64) -> i64;

static ATTR_GET_CHAIN_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Register optional attribute-chain fusion before compiling affected frames.
/// Without this registration, each attribute uses the ordinary read helper.
pub fn register_attr_get_chain_helper(helper: AttrGetChainHelper) {
    ATTR_GET_CHAIN_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn attr_get_chain_helper_addr() -> usize {
    ATTR_GET_CHAIN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// Bound for a callback-free walk combining guarded and cached reads.
/// This does not increase guarded receiver provenance or per-code metadata.
pub const MAX_CACHED_ATTR_CHAIN_LEN: usize = 32;

/// Optional mixed attribute-chain read. `guarded` consecutive sites start at
/// `first_site`; the remaining reads use the caches at the published bytecode
/// PC. `int_result` is 0 for an object pin or 1 for an exact integer result.
/// Success returns 0 with `ret_bits` set. Status 1 leaves pins, accounting,
/// and Python state unchanged. Status 2 completes only the guarded prefix,
/// using its ordinary result pin and pin-reuse policy; `ret_bits` holds that
/// object pin and lowering runs the remaining dynamic reads. No dynamic reads
/// are charged on either fallback. The helper never calls Python. Same safety
/// contract as [`AttrGetHelper`].
pub type CachedAttrChainHelper = unsafe extern "C" fn(
    frame: *mut JitFrame,
    pin: i64,
    first_site: i64,
    guarded: i64,
    total: i64,
    int_result: i64,
) -> i64;

static CACHED_ATTR_CHAIN_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Register optional mixed-chain fusion before compiling affected frames.
/// Without it, the existing guarded and dynamic helpers remain in use.
pub fn register_cached_attr_chain_helper(helper: CachedAttrChainHelper) {
    CACHED_ATTR_CHAIN_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn cached_attr_chain_helper_addr() -> usize {
    CACHED_ATTR_CHAIN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static ATTR_GET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ATTR_SET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide pinned-instance attribute helpers
/// (RFC 0065 WS5). Must precede the first compile of a frame
/// containing `AttrGet`/`AttrSet` ops.
pub fn register_attr_helpers(get: AttrGetHelper, set: AttrSetHelper) {
    ATTR_GET_HELPER.store(get as usize, std::sync::atomic::Ordering::Release);
    ATTR_SET_HELPER.store(set as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn attr_get_helper_addr() -> usize {
    ATTR_GET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn attr_set_helper_addr() -> usize {
    ATTR_SET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0069 WS1 — the embedder's guarded method-call helper. Compiled
/// code marshals `argc` scalar arguments into [`JitFrame::call_args`] /
/// [`JitFrame::call_tags`] (bottom-to-top, receiver *not* included),
/// then calls this with the method-table `token`, the receiver's pin
/// index, the argument count, and the expected result [`SlotTag`].
/// The helper re-validates the burned-in class fingerprint and
/// `__code__` identity against the live receiver, performs the call
/// (natively when the callee is compiled and shape-eligible, through
/// the interpreter otherwise), and returns a [`CallStatus`] — with
/// [`CallStatus::Reject`] when the guard failed and the call must be
/// re-executed by the interpreter at the call's pc.
///
/// # Safety contract (for implementors)
///
/// Same as [`CallPyHelper`].
pub type CallMethodHelper = unsafe extern "C" fn(
    frame: *mut JitFrame,
    token: u32,
    recv_pin: i64,
    argc: u32,
    expect_tag: u32,
) -> i64;

static CALL_METHOD_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide method-call helper (RFC 0069 WS1). Must
/// precede the first compile of a frame containing `CallMethod` ops.
pub fn register_call_method_helper(helper: CallMethodHelper) {
    CALL_METHOD_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn call_method_helper_addr() -> usize {
    CALL_METHOD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// The native method-site load guard (see [`crate::TOp::GuardMethod`]):
/// `0` when the receiver pin still matches the site's burned
/// resolution, anything else to deopt at the load.
pub type GuardMethodHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, token: i64) -> i64;

static GUARD_METHOD_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide native method-site load guard. Must precede
/// the first compile of a frame containing `GuardMethod` ops.
pub fn register_guard_method_helper(helper: GuardMethodHelper) {
    GUARD_METHOD_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn guard_method_helper_addr() -> usize {
    GUARD_METHOD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// The enter helper of a direct method call (see
/// [`crate::CompiledFrame::direct_method_leaf`]): the method site's
/// guard against the receiver pin plus the [`SelfEnterHelper`]'s charge
/// (GIL countdown, observer gate, recursion tick). `0` when the call may
/// enter the compiled method directly (the charge is then released by the
/// [`SelfExitHelper`]); anything else leaves the call to the
/// [`CallMethodHelper`] with nothing charged.
pub type MethodEnterHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, token: i64) -> i64;

static METHOD_ENTER_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide direct method-call enter helper. Frames
/// compiled before it is registered call their methods through the
/// [`CallMethodHelper`] alone.
pub fn register_method_enter_helper(helper: MethodEnterHelper) {
    METHOD_ENTER_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn method_enter_helper_addr() -> usize {
    METHOD_ENTER_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static CALL_NATIVE_METHOD_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide native method-call helper: the
/// [`CallMethodHelper`] for a [`crate::TOp::CallMethod`] whose token
/// carries [`METHOD_NATIVE`]. Must precede the first compile of a frame
/// containing such a call.
pub fn register_call_native_method_helper(helper: CallMethodHelper) {
    CALL_NATIVE_METHOD_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn call_native_method_helper_addr() -> usize {
    CALL_NATIVE_METHOD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static OBJ_GETITEM_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide native-subscript helper (see
/// [`crate::TOp::ObjGetItem`]). Shares [`CallMethodHelper`]'s shape: the
/// `token` names the burned `__getitem__` resolution and the index rides
/// the marshal buffer as the one argument. Must precede the first
/// compile of a frame containing `ObjGetItem` ops.
pub fn register_obj_getitem_helper(helper: CallMethodHelper) {
    OBJ_GETITEM_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn obj_getitem_helper_addr() -> usize {
    OBJ_GETITEM_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static STR_METHOD_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide native `str`-method helper (RFC 0073
/// WS3). Shares [`CallMethodHelper`]'s shape — the `token` parameter
/// carries the burned [`crate::ir::StrMethod`] discriminant instead
/// of a site token. Must precede the first compile of a frame
/// containing `CallStrMethod` ops.
pub fn register_str_method_helper(helper: CallMethodHelper) {
    STR_METHOD_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn str_method_helper_addr() -> usize {
    STR_METHOD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0069 WS2 — a unary libm-backed math helper (`sin`/`cos`),
/// bit-identical to what the interpreter's `math` module computes.
/// Never runs Python code, never unwinds across the FFI boundary.
pub type MathUnaryHelper = extern "C" fn(f64) -> f64;

/// RFC 0069 WS2 — a binary float helper carrying Python's floor-div /
/// mod semantics (result sign follows the divisor). The zero-divisor
/// case deopts *before* the helper is called, so implementations may
/// assume a non-zero divisor.
pub type MathBinaryHelper = extern "C" fn(f64, f64) -> f64;

static MATH_SIN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static MATH_COS_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FLOAT_FLOORDIV_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
static FLOAT_MOD_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static FLOAT_POW_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `a ** b` of two machine integers, for native code: [`i64::MIN`] when
/// the answer is the interpreter's to compute (a negative exponent's
/// float, a result wider than the machine word, or `i64::MIN` itself).
pub(crate) extern "C" fn int_pow(a: i64, b: i64) -> i64 {
    u32::try_from(b)
        .ok()
        .and_then(|e| a.checked_pow(e))
        .unwrap_or(i64::MIN)
}

/// Register the float `**` helper (libm `pow`, as the interpreter's
/// `float_pow`). Must precede the first compile of a frame containing
/// float `**` ops.
pub fn register_float_pow_helper(pow: MathBinaryHelper) {
    FLOAT_POW_HELPER.store(pow as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn float_pow_helper_addr() -> usize {
    FLOAT_POW_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// Register the process-wide math helpers (RFC 0069 WS2): the libm
/// `sin`/`cos` intrinsics and the Python-semantics float floor-div /
/// mod. Must precede the first compile of a frame containing
/// `MathIntrinsic` or float floor-div/mod ops.
pub fn register_math_helpers(
    sin: MathUnaryHelper,
    cos: MathUnaryHelper,
    floordiv: MathBinaryHelper,
    fmod: MathBinaryHelper,
) {
    MATH_SIN_HELPER.store(sin as usize, std::sync::atomic::Ordering::Release);
    MATH_COS_HELPER.store(cos as usize, std::sync::atomic::Ordering::Release);
    FLOAT_FLOORDIV_HELPER.store(floordiv as usize, std::sync::atomic::Ordering::Release);
    FLOAT_MOD_HELPER.store(fmod as usize, std::sync::atomic::Ordering::Release);
}

/// The libm helpers of [`crate::MathFunc`]s past `sin` and `cos`.
static MATH_UNARY_HELPERS: [std::sync::atomic::AtomicUsize; 4] =
    [const { std::sync::atomic::AtomicUsize::new(0) }; 4];

fn math_unary_slot(func: crate::ir::MathFunc) -> Option<&'static std::sync::atomic::AtomicUsize> {
    use crate::ir::MathFunc as M;
    let k = match func {
        M::Exp => 0,
        M::Log => 1,
        M::Tan => 2,
        M::Atan => 3,
        _ => return None,
    };
    Some(&MATH_UNARY_HELPERS[k])
}

/// Register the libm function behind `func` (`exp`, `log`, `tan` or
/// `atan`; the others have registrations of their own). Must precede the
/// first compile of a frame that calls it.
pub fn register_math_unary_helper(func: crate::ir::MathFunc, f: MathUnaryHelper) {
    if let Some(slot) = math_unary_slot(func) {
        slot.store(f as usize, std::sync::atomic::Ordering::Release);
    }
}

#[must_use]
pub(crate) fn math_unary_helper_addr(func: crate::ir::MathFunc) -> usize {
    math_unary_slot(func).map_or(0, |s| s.load(std::sync::atomic::Ordering::Acquire))
}

#[must_use]
pub(crate) fn math_sin_helper_addr() -> usize {
    MATH_SIN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn math_cos_helper_addr() -> usize {
    MATH_COS_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn float_floordiv_helper_addr() -> usize {
    FLOAT_FLOORDIV_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn float_mod_helper_addr() -> usize {
    FLOAT_MOD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0074 WS2 — the embedder's *opaque-call* helper
/// ([`crate::ir::TOp::CallDyn`]). Compiled code marshals the `argc`
/// positional (plus `kwc` keyword) values into [`JitFrame::call_args`]
/// / [`JitFrame::call_tags`] (bottom-to-top, callee *not* included),
/// then calls this with the callee's pin index, both counts, and —
/// for the keyword form — the constant-pool index of the interned
/// kwnames tuple. The helper boxes everything, runs the call through
/// the interpreter core (**arbitrary Python runs**; the dirtiness
/// discipline applies), and returns a [`CallStatus`]:
///
/// - `Ok` — the pinned result's index is in [`JitFrame::ret_bits`]
///   (`None` as `-1`); native execution continues;
/// - `Raised` — the exception is parked; exit `Raised` at the call pc;
/// - `Boxed` — the call *completed* but a caller guard was
///   invalidated (or pin-cap pressure): the result is parked and the
///   caller deopts *after* the call — never re-executed;
/// - `Reject` — the callee pin didn't resolve (defensive, before any
///   Python ran): deopt at the call pc and re-execute generically.
///
/// # Safety contract (for implementors)
///
/// Same as [`CallPyHelper`].
pub type CallDynHelper = unsafe extern "C" fn(
    frame: *mut JitFrame,
    callee_pin: i64,
    argc: u32,
    kwc: u32,
    names: u32,
) -> i64;

static CALL_DYN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static CALL_DYN_INT_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide opaque-call helper (RFC 0074 WS2). Must
/// precede the first compile of a frame containing `CallDyn` ops.
pub fn register_call_dyn_helper(helper: CallDynHelper) {
    CALL_DYN_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

/// Register a generic-call helper that returns exact integers unboxed.
/// Other completed results use `Boxed`, including booleans and subclasses.
/// Argument staging and exception/rejection statuses match [`CallDynHelper`].
pub fn register_call_dyn_int_helper(helper: CallDynHelper) {
    CALL_DYN_INT_HELPER.store(helper as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn call_dyn_int_helper_addr() -> usize {
    CALL_DYN_INT_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn call_dyn_helper_addr() -> usize {
    CALL_DYN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0074 WS2/WS4 — the embedder's *generic attribute* helpers
/// ([`crate::ir::TOp::DynAttrGet`] / [`crate::ir::TOp::DynAttrSet`]).
/// Shape: `(frame, pin, name_idx) -> status` (the [`ListGetHelper`]
/// signature). The embedder may complete an access or reject it before
/// dispatch so the interpreter retries it with a materialized frame.
/// If a helper runs arbitrary Python (descriptors, `__getattr__`, or
/// `__setattr__`), the dirtiness discipline applies. For the store,
/// the value is staged in `call_args[0]` / `call_tags[0]`. Status:
///
/// - `0` — ok; for the get, the loaded value's fresh pin index is in
///   [`JitFrame::ret_bits`] (`None` as `-1`);
/// - `1` — raised (exact `AttributeError` and friends): exit `Raised`
///   at this pc, receiver consumed;
/// - `2` — the access *completed* but a guard was invalidated (or,
///   for the get, pin-cap pressure): the result (get) is parked and
///   the caller deopts at the *next* pc — never re-executed;
/// - `3` — rejected before any Python ran (for example, a cache miss):
///   deopt at this pc and re-execute generically.
pub type DynAttrHelper = unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, name: i64) -> i64;

static DYN_ATTR_GET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DYN_ATTR_SET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide generic attribute helpers (RFC 0074
/// WS2/WS4). Must precede the first compile of a frame containing
/// `DynAttrGet`/`DynAttrSet` ops.
pub fn register_dyn_attr_helpers(get: DynAttrHelper, set: DynAttrHelper) {
    DYN_ATTR_GET_HELPER.store(get as usize, std::sync::atomic::Ordering::Release);
    DYN_ATTR_SET_HELPER.store(set as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn dyn_attr_get_helper_addr() -> usize {
    DYN_ATTR_GET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dyn_attr_set_helper_addr() -> usize {
    DYN_ATTR_SET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static RELEASE_FRESH_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide release helper ([`crate::ir::TOp::ReleaseFresh`]).
/// Shape: `(frame, pin, reserved) -> status` (the [`ListGetHelper`]
/// signature; `reserved` is unused, and so is the status). It gives the
/// pin back when the call just before pinned it fresh and releasing the
/// object runs no code; otherwise it leaves the pin. Must precede the
/// first compile of a frame containing `ReleaseFresh` ops.
pub fn register_release_fresh_helper(f: DynAttrHelper) {
    RELEASE_FRESH_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn release_fresh_helper_addr() -> usize {
    RELEASE_FRESH_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static TRUTH_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RFC 0076 WS8 — register the process-wide truthiness helper
/// ([`crate::ir::TOp::Truth`]). Shape: `(frame, pin, reserved) ->
/// status` (the [`ListGetHelper`] signature; `reserved` is unused).
/// The pure kinds (`None`, scalars, container emptiness) answer
/// without running Python; an instance carrying `__bool__`/`__len__`
/// (or a foreign value's `nb_bool`) dispatches the interpreter's
/// exact protocol — **arbitrary Python may run**, the dirtiness
/// discipline applies. Status protocol as [`DynAttrHelper`]: `0` ok
/// (the bool's bits in [`JitFrame::ret_bits`]), `1` raised, `2`
/// completed-but-guards-fell (parked bool, deopt at the *next* pc —
/// the dunder never re-runs), `3` rejected before any Python ran.
/// Must precede the first compile of a frame containing `Truth` ops.
pub fn register_truth_helper(f: DynAttrHelper) {
    TRUTH_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn truth_helper_addr() -> usize {
    TRUTH_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static CONTAINS_DYN_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RFC 0076 WS8 — register the process-wide generic membership helper
/// ([`crate::ir::TOp::ContainsDyn`]). Shape: `(frame, pin, negate) ->
/// status` (the [`DynAttrHelper`] signature). The item is staged
/// tag-typed in `call_args[0]` / `call_tags[0]`; the helper runs the
/// interpreter's exact `in` protocol (**arbitrary Python may run** —
/// `__contains__`, `__eq__` per element; the dirtiness discipline
/// applies) and answers the already-negated bool in
/// [`JitFrame::ret_bits`]. Status protocol as the truth helper. Must
/// precede the first compile of a frame containing `ContainsDyn` ops.
pub fn register_contains_dyn_helper(f: DynAttrHelper) {
    CONTAINS_DYN_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn contains_dyn_helper_addr() -> usize {
    CONTAINS_DYN_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static DYN_BINOP_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DYN_COMPARE_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the generic binary-operation and comparison helpers
/// ([`crate::ir::TOp::DynBinary`], [`crate::ir::TOp::DynCompare`]).
/// Shape: `(frame, oparg, 0) -> status`, the two operands staged in the
/// marshal buffer (slots 0 and 1, with tags). Status `0` writes the
/// result to `frame.ret_bits` (an object pin, or `0`/`1` for a to-`bool`
/// comparison); `1` raised; `2` completed but parked (deopt after the
/// pc); `3` declined before running anything (deopt at the pc).
pub fn register_dyn_op_helpers(binop: DynAttrHelper, compare: DynAttrHelper) {
    DYN_BINOP_HELPER.store(binop as usize, std::sync::atomic::Ordering::Release);
    DYN_COMPARE_HELPER.store(compare as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn dyn_binop_helper_addr() -> usize {
    DYN_BINOP_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dyn_compare_helper_addr() -> usize {
    DYN_COMPARE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static DYN_GETITEM_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DYN_SETITEM_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static DYN_UNARY_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the generic subscript and unary helpers
/// ([`crate::ir::TOp::DynGetItem`], [`crate::ir::TOp::DynSetItem`],
/// [`crate::ir::TOp::DynUnary`]), with the generic binary operation's
/// shape and statuses: operands staged in the marshal buffer (a store
/// stages value, container, index), `(frame, oparg, 0) -> status`.
pub fn register_dyn_item_helpers(
    getitem: DynAttrHelper,
    setitem: DynAttrHelper,
    unary: DynAttrHelper,
) {
    DYN_GETITEM_HELPER.store(getitem as usize, std::sync::atomic::Ordering::Release);
    DYN_SETITEM_HELPER.store(setitem as usize, std::sync::atomic::Ordering::Release);
    DYN_UNARY_HELPER.store(unary as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn dyn_getitem_helper_addr() -> usize {
    DYN_GETITEM_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dyn_setitem_helper_addr() -> usize {
    DYN_SETITEM_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn dyn_unary_helper_addr() -> usize {
    DYN_UNARY_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static BUILD_SET_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// RFC 0076 WS8 — register the process-wide set-construction helper
/// ([`crate::ir::TOp::BuildSet`]). Shares the [`BuildTupleHelper`]
/// `(frame, n) -> pin-or-negative` shape: `n` per-element-tagged
/// entries stage in the marshal buffer; the helper builds the fresh
/// set and answers its pin index — or negative to deopt (cap
/// pressure, or an element whose hashing could run Python — the
/// interpreter re-executes the `BUILD_SET` generically). Never runs
/// Python code. Must precede the first compile of a frame containing
/// `BuildSet` ops.
pub fn register_build_set_helper(f: BuildTupleHelper) {
    BUILD_SET_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn build_set_helper_addr() -> usize {
    BUILD_SET_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

static GLOBAL_OBJ_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide obj-global helper (RFC 0074 WS1,
/// [`crate::ir::TOp::PushGlobalObj`]): pin the snapshotted object
/// behind obj-global table index `token`, memoized per
/// `(activation, token)`, and return the pin index — or a negative
/// value to deopt (lane surprise — impossible while the identity
/// guard holds — or cap pressure). Never runs Python code. Shares the
/// [`StrLenHelper`] `(frame, i64) -> i64` shape. Must precede the
/// first compile of a frame containing `PushGlobalObj`.
pub fn register_global_obj_helper(f: StrLenHelper) {
    GLOBAL_OBJ_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn global_obj_helper_addr() -> usize {
    GLOBAL_OBJ_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// The obj-global helper's argument for `token` on `lane`: a pinned-list
/// lane's element lane rides the high word (`1` int, `2` float, `3`
/// object, `4` float list), so the helper pins the list as a list.
#[must_use]
pub(crate) fn global_obj_list_code(token: u32, lane: crate::JitType) -> i64 {
    use crate::JitType;
    let elem = match lane.elem_lane() {
        Some(JitType::Int) => 1,
        Some(JitType::Float) => 2,
        Some(JitType::Obj) => 3,
        Some(JitType::ListFloat) => 4,
        _ => 0,
    };
    i64::from(token) | (elem << 32)
}

/// Inverse of [`global_obj_list_code`]: the element lane a list-lane
/// global pins with, `None` for an object pin.
#[must_use]
pub fn global_obj_list_elem(code: i64) -> Option<crate::JitType> {
    use crate::JitType;
    match code >> 32 {
        1 => Some(JitType::Int),
        2 => Some(JitType::Float),
        3 => Some(JitType::Obj),
        4 => Some(JitType::ListFloat),
        _ => None,
    }
}

static ITER_NEW_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide *generic* iterator-capture helper (RFC
/// 0074 WS3, the materializing arm of [`crate::ir::TOp::IterCapture`]):
/// build `iter(x)` through the interpreter core for the pinned
/// iterable (**a user `__iter__` may run**; the dirtiness discipline
/// applies — invalidated guards report through the negative status)
/// and answer the fresh iterator's pin index — or a negative value to
/// deopt (non-iterable → the interpreter re-executes the `GET_ITER`
/// and raises exactly; dirty guards; cap pressure). Shares the
/// [`StrLenHelper`] `(frame, pin) -> i64` shape. Must precede the
/// first compile of a frame containing a materializing `IterCapture`.
pub fn register_iter_new_helper(f: StrLenHelper) {
    ITER_NEW_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn iter_new_helper_addr() -> usize {
    ITER_NEW_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0074 WS3 — the embedder's tuple-target *step* helper, called
/// by the [`crate::ir::TTerm::ForIterPair`] terminator each iteration
/// with the pinned iterator and both compiled element lanes
/// ([`SlotTag`] discriminants, [`ITER_ELEM_STR`] admitted). **Runs
/// Python code** (the iterator protocol through the interpreter
/// core). Returns:
///
/// - `0` — a 2-sequence element was yielded and unpacked in the
///   compiled lanes: the first element's bits are in
///   [`JitFrame::ret_bits`], the second's in `call_args[0]`;
/// - `1` — the iterator is exhausted;
/// - `2` — deopt at the header pc, nothing consumed (pin miss);
/// - `3` — the element was consumed but is not a 2-sequence in the
///   compiled lanes: its raw object was pinned (index in `ret_bits`)
///   and the deopt resumes at the erased `UNPACK_SEQUENCE`'s pc with
///   the element spilled on top (the interpreter re-executes the
///   unpack, raising the exact error when malformed);
/// - `4` — the iterator raised; the exception is parked for the
///   ordinary `Raised` exit at the header pc.
pub type IterNextPairHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, pin: i64, tag1: i64, tag2: i64) -> i64;

static ITER_NEXT_PAIR_HELPER: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide tuple-target step helper (RFC 0074 WS3).
/// Must precede the first compile of a frame containing a
/// `ForIterPair` terminator.
pub fn register_iter_next_pair_helper(f: IterNextPairHelper) {
    ITER_NEXT_PAIR_HELPER.store(f as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn iter_next_pair_helper_addr() -> usize {
    ITER_NEXT_PAIR_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

/// RFC 0074 WS5 — the embedder's `str % x` helper
/// ([`crate::ir::TOp::StrMod`]): `(frame, lhs_pin, rhs_bits,
/// rhs_tag) -> status`, running the interpreter's `%`-formatting
/// (**`__str__`/`__repr__` of the operands may run**; the dirtiness
/// discipline applies). Status: `0` = ok, the fresh exact-`str`
/// result's pin index in [`JitFrame::ret_bits`]; `1` = raised (exit
/// `Raised` at this pc); `2` = the format *completed* but the result
/// is not an exact `str`, a guard was invalidated, or cap pressure:
/// the result is parked and the caller deopts at the *next* pc —
/// formatting side effects never re-run; `3` = rejected before any
/// Python ran (pin/tag miss — defensive): deopt at this pc.
pub type StrModHelper =
    unsafe extern "C" fn(frame: *mut JitFrame, lhs_pin: i64, rhs_bits: i64, rhs_tag: i64) -> i64;

static STR_MOD_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static STR_SLICE_HELPER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Register the process-wide `str` formatting/slicing helpers (RFC
/// 0074 WS5). `slice` shares the [`ListSliceHelper`]
/// `(frame, pin, start, stop) -> pin-or-negative` shape (CPython
/// slice clamping, `i64::MIN` = absent bound; never runs Python
/// code). Must precede the first compile of a frame containing
/// `StrMod`/`StrSlice` ops.
pub fn register_str_format_helpers(mod_: StrModHelper, slice: ListSliceHelper) {
    STR_MOD_HELPER.store(mod_ as usize, std::sync::atomic::Ordering::Release);
    STR_SLICE_HELPER.store(slice as usize, std::sync::atomic::Ordering::Release);
}

#[must_use]
pub(crate) fn str_mod_helper_addr() -> usize {
    STR_MOD_HELPER.load(std::sync::atomic::Ordering::Acquire)
}

#[must_use]
pub(crate) fn str_slice_helper_addr() -> usize {
    STR_SLICE_HELPER.load(std::sync::atomic::Ordering::Acquire)
}
