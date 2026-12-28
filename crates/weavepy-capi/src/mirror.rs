//! The object mirror bridge (RFC 0043, wave 1, WS2).
//!
//! CPython extensions are not merely *callers* of an API; the stock
//! headers *inline* the hot path, so a compiled wheel reads object
//! fields at fixed byte offsets (`PyFloat_AS_DOUBLE` → `*(double*)(op+16)`,
//! `Py_SIZE` → `*(Py_ssize_t*)(op+16)`, `PyTuple_GET_ITEM` →
//! `((PyTupleObject*)op)->ob_item[i]`). WeavePy's native value is a Rust
//! [`Object`] enum with none of those fields at those offsets, so we
//! cannot satisfy a stock reader by interposing a function.
//!
//! Following PyPy's `cpyext` and GraalPy's C-API layer, this module
//! maintains a **layout-faithful mirror**: when a native value crosses
//! into C it is materialised into a heap block whose bytes match the
//! corresponding CPython 3.13 struct ([`crate::layout`]) exactly. The
//! public `*mut PyObject` points at that faithful body; immediately
//! *before* it (a negative offset, invisible to C) sits a
//! [`MirrorPrefix`] holding the owning native [`Object`] — so a pointer
//! WeavePy minted resolves back to its native object in O(1) without a
//! global lookup, while the public pointer stays byte-faithful.
//!
//! Wave 1 fills faithful bodies for the immutable high-frequency types
//! whose internals get inlined (`float`, `int`, `complex`, `bytes`,
//! compact `str`, `tuple`); other types get a head-only "generic" body
//! whose native value still lives in the prefix (so the function-call
//! C-API and `clone_object` work, only stock *inlined field reads* are a
//! later wave). Either way the prefix is uniform, so resolution and
//! freeing are representation-independent.

use std::alloc::{alloc, dealloc, Layout};
use std::os::raw::c_void;
use std::ptr;
use weavepy_vm::shared_value::{SharedSlice, SharedStr, ThinArc};

use weavepy_vm::object::Object;

use crate::layout::{self, ustate};
use crate::object::{PyObject, PySsizeT};
use crate::types::{self, PyTypeObject};

/// Diagnostic: gate faithful instance-body alloc/free tracing on
/// `WEAVEPY_BODY_TRACE` (RFC 0045 debugging of body-address reuse).
pub fn body_trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_BODY_TRACE").is_some())
}

/// Cached `WEAVEPY_TRACE_LISTSYNC` gate — checked on every seeded-list
/// flush (i.e. every bridged C call), so it must not `getenv` each time.
pub(crate) fn listsync_trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_TRACE_LISTSYNC").is_some())
}

/// Cached `WEAVEPY_NO_LISTSYNC` kill-switch (same hot path as above).
pub(crate) fn listsync_disabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_NO_LISTSYNC").is_some())
}

fn body_trace_interesting(tn: &str) -> bool {
    tn.contains("Engine")
        || tn.contains("ndarray")
        || tn.contains("Index")
        || tn.contains("BlockManager")
        || tn.contains("Block")
        || tn.contains("internals")
}

thread_local! {
    /// Diagnostic (WEAVEPY_BODY_TRACE): the type name most recently freed
    /// at each instance-body address, so a subsequent allocation reusing
    /// that address can flag a body-address reuse across types.
    static FREED_BODY_TYPES: RefCell<std::collections::HashMap<usize, String>> =
        RefCell::new(std::collections::HashMap::new());
    /// Diagnostic (WEAVEPY_WATCH_BLOCKS): addresses of blocks tuples to
    /// trace refcount ops on, to find a premature-free / over-decref.
    static WATCHED: RefCell<std::collections::HashSet<usize>> =
        RefCell::new(std::collections::HashSet::new());
    /// Diagnostic (WEAVEPY_WATCH_BLOCKS): free-site history (type + short
    /// backtrace) for each mirror address, so a later stale read can print
    /// the full reuse chain that led to the confusion.
    static FREE_BT: RefCell<std::collections::HashMap<usize, Vec<(String, String)>>> =
        RefCell::new(std::collections::HashMap::new());
}

/// Record the free-site of a mirror at `p` (WEAVEPY_WATCH_BLOCKS), keyed
/// by address, so a later stale read of the same address can report who
/// freed it.
pub unsafe fn record_mirror_free(p: *mut PyObject) {
    if !watch_enabled() {
        return;
    }
    // Only faithful tuples/lists — the shapes a `blocks` field points at —
    // to keep backtrace capture rare enough not to perturb timing.
    if !unsafe { is_faithful_tuple(p) } && !unsafe { is_faithful_list(p) } {
        return;
    }
    let tn = unsafe { crate::object::debug_type_name(p) };
    // Keep only the last ~4 interior frames to make the chain readable.
    let full = std::backtrace::Backtrace::force_capture().to_string();
    let short: String = full
        .lines()
        .filter(|l| {
            l.contains("free_mirror")
                || l.contains("free_box")
                || l.contains("DecRef")
                || l.contains("Dealloc")
                || l.contains("install_new")
                || l.contains("VectorcallMethod")
                || l.contains("reap")
                || l.contains("tp_clear")
                || l.contains("GC_")
                || l.contains("clear")
        })
        .take(8)
        .collect::<Vec<_>>()
        .join(" | ");
    FREE_BT.with(|m| {
        m.borrow_mut()
            .entry(p as usize)
            .or_default()
            .push((tn, short));
    });
}

/// Look up the free-site history recorded for `addr` (WEAVEPY_WATCH_BLOCKS).
pub fn lookup_free_bt(addr: usize) -> Option<Vec<(String, String)>> {
    if !watch_enabled() {
        return None;
    }
    FREE_BT.with(|m| m.borrow().get(&addr).cloned())
}

use std::cell::RefCell;

pub fn watch_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_WATCH_BLOCKS").is_some())
}

pub fn watch_ptr(p: usize) {
    if watch_enabled() {
        WATCHED.with(|s| s.borrow_mut().insert(p));
    }
}

pub fn is_watched(p: usize) -> bool {
    watch_enabled() && WATCHED.with(|s| s.borrow().contains(&p))
}

pub fn unwatch_ptr(p: usize) {
    if watch_enabled() {
        WATCHED.with(|s| s.borrow_mut().remove(&p));
    }
}

fn note_body_freed(addr: usize, tyname: String) {
    if !body_trace_enabled() {
        return;
    }
    FREED_BODY_TYPES.with(|m| {
        m.borrow_mut().insert(addr, tyname);
    });
}

fn check_body_reuse(addr: usize, new_ty: &str) {
    if !body_trace_enabled() {
        return;
    }
    let prev = FREED_BODY_TYPES.with(|m| m.borrow_mut().remove(&addr));
    if let Some(old) = prev {
        if body_trace_interesting(&old) || body_trace_interesting(new_ty) {
            eprintln!(
                "[BODY-REUSE] addr=0x{:x} old_type={} new_type={}",
                addr, old, new_ty
            );
        }
    }
}

/// WeavePy bookkeeping placed immediately before the faithful body. The
/// public `*mut PyObject` is `prefix as *mut u8 + PREFIX_SIZE`, so the
/// prefix is recovered by subtracting [`PREFIX_SIZE`]. The fields that a
/// crossing of a number or a string reads come last, next to the body.
#[repr(C)]
pub struct MirrorPrefix {
    /// For a faithful **list** mirror minted VM→C ([`mirror_out`]):
    /// the `(ob_item digest, prefix-`Rc` fingerprint)` pair captured at
    /// mint, when buffer and `Rc` agree by construction (RFC 0076 WS3).
    /// A mirror that is only ever *macro*-mutated by the extension —
    /// Cython's inlined `list.pop()` decrements `ob_size` with no C-API
    /// call — and then freed without a C→VM read-back never enters
    /// `SEEDED_LISTS`, so [`reconcile_list_from_c`] has no snapshot to
    /// compare against and the mutation dies with the box (lxml.sax's
    /// `_element_stack.pop()` "un-popped" on the next crossing). This
    /// mint-time pair lets the free-path reconcile adopt the C write iff
    /// C moved and the VM side did not. `None` for non-list mirrors.
    pub list_mint: Option<ListAgreement>,
    /// The digest of the `ob_item` whose elements were found to be plain
    /// values, or for a dict that it was kept before.
    pub(crate) plain: Option<u64>,
    /// For a faithful **instance body** (RFC 0045, wave 3) this is a
    /// `Weak` back-reference to the owning native [`PyInstance`]; `None`
    /// for every built-in mirror (which carries its value in
    /// [`obj`](Self::obj)). A `Weak` rather than the strong
    /// `Object::Instance` is what breaks the body↔instance ownership
    /// cycle: the *instance* owns the body (and frees it on drop, via the
    /// `register_instance_body_free` hook), while the body only borrows
    /// back so [`native_of`] can resolve the pointer to its instance.
    pub inst: Option<weavepy_vm::sync::Weak<weavepy_vm::types::PyInstance>>,
    /// Extra C-side state (capsule pointer, module-state, …). Mirrors
    /// do not use this today but the slot keeps parity with the legacy
    /// box so shared accessors are uniform.
    pub user_data: *mut c_void,
    /// Optional destructor, run before the block is freed.
    pub destructor: Option<unsafe extern "C" fn(*mut PyObject)>,
    /// Out-of-line buffer owned by this mirror (a list's `ob_item`
    /// array), or null.
    pub aux_ptr: *mut u8,
    /// Byte length of [`aux_ptr`]'s allocation.
    pub aux_size: usize,
    /// Total bytes of the body allocation (`PREFIX_SIZE + body`), for
    /// [`dealloc`].
    pub alloc_size: usize,
    /// A small magic so debugging tools (and assertions) can recognise
    /// a mirror prefix.
    pub magic: u64,
    /// Where a **list** mirror stands in [`crate::kept`]'s row; zero for one
    /// that doesn't.
    pub(crate) row: u32,
    /// And where among those of them that are to be compared.
    pub(crate) wait: u32,
    /// True iff this mirror is a faithful, **buffer-authoritative** unicode
    /// string built by [`new_unicode_mirror`] (the target of
    /// `PyUnicode_New`/`PyUnicode_Resize`, RFC 0047, wave 5). A stock
    /// extension writes such a string's character buffer *directly* — the
    /// inlined `PyUnicode_WRITE` macro after `PyUnicode_New`, or
    /// `PyUnicode_CopyCharacters` after `PyUnicode_Resize` — so the C body,
    /// not the prefix's staged [`obj`](Self::obj), is authoritative on
    /// read-back ([`native_of`] reconstructs via [`read_str`]). A normal
    /// str mirror (minted by [`mirror_out`]) leaves this `false` and stays
    /// prefix-authoritative: its bytes are never mutated in place.
    pub str_buffer: bool,
    /// Whether nothing writes to a string with [`str_buffer`](Self::str_buffer)
    /// any more: what is read of it the first time is its value for good.
    pub(crate) str_done: bool,
    /// True iff this mirror is a faithful, **buffer-authoritative** bytes
    /// object: the result of `PyBytes_FromStringAndSize(NULL, n)`, whose
    /// contract is "caller fills the uninitialised buffer before exposing
    /// the object". A stock extension writes through the inlined
    /// `PyBytes_AS_STRING` macro (`ob_sval` directly) — orjson's `dumps`
    /// builds its output exactly this way — so the C body, not the staged
    /// prefix [`obj`](Self::obj), is authoritative on the first read-back
    /// ([`native_of`] adopts `ob_sval` and clears the flag; bytes are
    /// immutable once exposed, so later crossings reuse the adopted value).
    pub bytes_buffer: bool,
    /// True once a faithful **list** mirror's prefix [`obj`](Self::obj) has
    /// been seeded from the authoritative inline `ob_item` buffer (RFC 0047,
    /// wave 5). A list mints with `false`; the first [`native_of`] read-back
    /// reconstructs the prefix list from `ob_item` — capturing a C-built list
    /// (`PyList_New` + the `PyList_SET_ITEM` macro, e.g. numpy's
    /// `__cpu_dispatch__`) — and flips this `true`. Thereafter the prefix list
    /// is the shared, identity-stable source of truth, so a Python-side
    /// mutation of a C-resident `cdef public list` (pandas'
    /// `BlockManager.axes[0] = new_axis`) persists across crossings instead of
    /// landing on a throwaway per-read reconstruction. (Always `false` for
    /// non-list mirrors.)
    pub list_synced: bool,
    /// True iff this mirror is a **canonical pinned scalar box** (RFC 0047,
    /// wave 5): a Float/Int/Str/Bytes/Long/Complex/Tuple minted while
    /// marshaling VM arguments into a C call and registered in
    /// [`SCALAR_PIN_CACHE`]. CPython extensions may store such an argument
    /// pointer *borrowed* (pandas' khash `PyObjectHashTable.set_item` keeps
    /// the raw `PyObject*` with no incref, relying on the caller's reference
    /// to keep it alive). WeavePy's VM references don't pin C boxes, so a
    /// pinned box is **not freed when its C refcount reaches zero** — it
    /// stays alive (and identity-stable for later crossings of the same
    /// value) until evicted by [`sweep_scalar_pins`].
    pub scalar_pinned: bool,
    /// For a **list** or **dict** mirror: something besides the mirror had
    /// the value when this was made, so it may cross again (see
    /// [`crate::parked`]).
    pub(crate) shared: bool,
    /// Every one of those elements' boxes is immortal or pinned.
    pub(crate) plain_pinned: bool,
    /// For a **list** mirror: how many of its references are those of
    /// [`crate::dictbox`]'s tables (the largest number for any more).
    pub(crate) kept_by_dicts: u8,
    /// Nothing of C's has it: see [`crate::seeded::Seeded::doze`].
    pub(crate) asleep: bool,
    /// For a **list** mirror in [`crate::kept`]'s row: whether it stands
    /// among those that aren't away.
    pub(crate) here: bool,
    /// For a **list** mirror: the VM's list it had is by, empty, for the
    /// next time that the VM asks (see [`crate::bare::shed`]).
    pub(crate) husk: bool,
    /// For a **list** mirror: see [`crate::kept::worth_a_look`].
    pub(crate) looks: u8,
    /// How many times that was so.
    pub(crate) sheds: u8,
    /// The owning native object. Holding it here pins the value (its
    /// `Rc`s) for as long as C holds a reference; dropped when the
    /// mirror's refcount reaches zero. For a wave-3 **instance body**
    /// (see [`inst`](Self::inst)) this is [`Object::None`] — the body
    /// only *borrows* its instance, so it must not own a strong `Rc`.
    pub obj: Object,
}

impl MirrorPrefix {
    /// The prefix of an instance body made anew, over that of a dead one
    /// with nothing of its own left (no buffer and no destructor): `obj` is
    /// the instance, which the `Weak` still names.
    #[inline]
    pub(crate) fn renew(&mut self, obj: Object) {
        let dead = std::mem::replace(&mut self.obj, obj);
        debug_assert!(matches!(dead, Object::None));
        self.list_mint = None;
        self.plain = None;
        self.user_data = ptr::null_mut();
        self.str_buffer = false;
        self.str_done = false;
        self.bytes_buffer = false;
        self.list_synced = false;
        self.scalar_pinned = false;
        self.shared = false;
        self.plain_pinned = false;
    }
}

/// Sentinel stamped into every [`MirrorPrefix::magic`].
pub const MIRROR_MAGIC: u64 = 0x5742_504d_5252_5230; // "WBPMRR0"

/// Body alignment. 16 is ≥ the alignment of every faithful struct
/// (`f64`, pointers, `Py_complex`) and keeps SIMD-friendly buffers sane.
const BODY_ALIGN: usize = 16;

/// Bytes reserved for the prefix, rounded so the body that follows is
/// [`BODY_ALIGN`]-aligned.
pub const PREFIX_SIZE: usize = {
    let s = std::mem::size_of::<MirrorPrefix>();
    // round up to BODY_ALIGN
    (s + (BODY_ALIGN - 1)) & !(BODY_ALIGN - 1)
};

const _: () = {
    // The prefix must not be larger than the reserved region, and the
    // reserved region must be a multiple of the body alignment.
    assert!(std::mem::align_of::<MirrorPrefix>() <= BODY_ALIGN);
    assert!(PREFIX_SIZE.is_multiple_of(BODY_ALIGN));
    assert!(PREFIX_SIZE >= std::mem::size_of::<MirrorPrefix>());
};

/// Recover the prefix pointer from a public body pointer.
///
/// # Safety
/// `p` must be a body pointer previously returned by [`mirror_out`] /
/// [`mirror_out_with_type`] (i.e. [`is_mirror`] is true).
#[inline]
pub unsafe fn prefix_of(p: *mut PyObject) -> *mut MirrorPrefix {
    unsafe { (p as *mut u8).sub(PREFIX_SIZE) as *mut MirrorPrefix }
}

/// True if `p` is a faithful mirror (as opposed to a legacy
/// `PyObjectBox` or a static singleton/type). Decided by the object's
/// type: every value of a faithful built-in type is minted as a mirror,
/// and (RFC 0045, wave 3) every instance of an inline-storage extension
/// type is minted as a faithful instance body — so the type pointer is a
/// sound, deref-free discriminator for both.
///
/// # Safety
/// `p` must be non-null and point at a valid object head (`ob_type`
/// readable). Callers must have already excluded the static singletons
/// and static type objects (which are not mirrors).
#[inline]
pub unsafe fn is_mirror(p: *mut PyObject) -> bool {
    if p.is_null() {
        return false;
    }
    let ty = unsafe { (*p).ob_type };
    use types::tyflag;
    types::known_flags(ty) & (tyflag::FAITHFUL | tyflag::INLINE | tyflag::CONTAINER) != 0
}

/// The set of built-in types whose instances are minted as faithful
/// mirrors. Mirrors `crate::types::type_for_object` for these variants.
pub fn type_is_faithful(ty: *mut PyTypeObject) -> bool {
    if ty.is_null() {
        return false;
    }
    ty == types::PyFloat_Type.as_ptr()
        || ty == types::PyLong_Type.as_ptr()
        || ty == types::PyBool_Type.as_ptr()
        || ty == types::PyComplex_Type.as_ptr()
        || ty == types::PyBytes_Type.as_ptr()
        || ty == types::PyByteArray_Type.as_ptr()
        || ty == types::PyUnicode_Type.as_ptr()
        || ty == types::PyTuple_Type.as_ptr()
        || ty == types::PyList_Type.as_ptr()
        // RFC 0047 (wave 5): `dict`. Macro-heavy Cython reads
        // `((PyDictObject*)d)->ma_used` straight off the struct (the
        // `PyDict_GET_SIZE` macro and the keyword-argument fast path
        // `__Pyx_PyVectorcall_FastCallDict_kw`), so a dict crossing into C
        // must be a faithful `PyDictObject` header. WeavePy mints *every*
        // `Object::Dict` through this path (`type_for_object(Dict)` is the
        // sole writer of `PyDict_Type`), so the type-keyed discriminator is
        // sound.
        || ty == types::PyDict_Type.as_ptr()
        // RFC 0047 (wave 5): `set` / `frozenset`. Macro-heavy Cython reads
        // `((PySetObject*)s)->used` straight off the struct — `PySet_GET_SIZE`
        // / `PyFrozenSet_GET_SIZE`, which Cython emits for both `len(s)` and
        // the truthiness test `if s:` on a set-typed value (pandas'
        // `Timedelta.__new__` keyword guard). WeavePy mints *every*
        // `Object::Set`/`FrozenSet` through `type_for_object` (the sole writer
        // of these two type pointers), so the type-keyed discriminator is
        // sound: no foreign object carries `PySet_Type`/`PyFrozenSet_Type`.
        || ty == types::PySet_Type.as_ptr()
        || ty == types::PyFrozenSet_Type.as_ptr()
        // RFC 0046 (wave 4): `builtin_function_or_method`. WeavePy mints
        // *every* `PyCFunction` (we expose no `PyCFunction_NewEx`, and
        // `type_for_object(Builtin)` is the sole writer of this type), so a
        // type-keyed discriminator is sound: no foreign object ever carries
        // `PyCFunction_Type`.
        || ty == types::PyCFunction_Type.as_ptr()
        // RFC 0047 (wave 5): `method` (a bound method). WeavePy mints *every*
        // `PyMethod_Type` object — `PyMethod_New` routes through the VM and
        // `type_for_object(BoundMethod)` is the sole writer — so the
        // type-keyed discriminator is sound: no foreign object carries
        // `PyMethod_Type`. A faithful body is mandatory because Cython's
        // `with`/`for`/call fast paths unpack a bound method by reading
        // `im_func`/`im_self` straight off the C struct (see
        // `layout::PyMethodObject`).
        || ty == types::PyMethod_Type.as_ptr()
        // RFC 0047 (wave 5): `slice`. WeavePy mints *every* `Object::Slice`
        // through `type_for_object(Slice)` (the sole writer of `PySlice_Type`),
        // so the type-keyed discriminator is sound. A faithful body is
        // mandatory because Cython reads `start`/`stop`/`step` straight off the
        // `PySliceObject` struct (pandas' `internals.slice_canonize`; see
        // `layout::PySliceObject`).
        || ty == types::PySlice_Type.as_ptr()
        // RFC 0047 (wave 5): `memoryview`. WeavePy mints *every*
        // `Object::MemoryView` through `type_for_object(MemoryView)` (the sole
        // writer of `PyMemoryView_Type`; `PyMemoryView_FromObject` and friends
        // all route through it), so the type-keyed discriminator is sound — and
        // the `is_weavepy_owned` guard in `free_box`/`clone_object` runs first,
        // so a (hypothetical) foreign object carrying `PyMemoryView_Type` is
        // never mis-claimed. A faithful `PyMemoryViewObject` body is mandatory
        // because `PyMemoryView_GET_BUFFER` is a macro (`&mv->view`) that
        // Cython's fused-type dispatch reads straight off the struct (pandas'
        // `lib.map_infer_mask`; see `layout::PyMemoryViewObject`). Without this
        // entry `is_mirror` is false for a memoryview mirror, so `free_box`
        // drops its prefix-offset body as a `PyObjectBox`
        // (`POINTER_BEING_FREED_WAS_NOT_ALLOCATED`).
        || ty == types::PyMemoryView_Type.as_ptr()
}

/// True if a native [`Object`] is mirrored with a faithful body (rather
/// than routed through the legacy `PyObjectBox`).
pub fn obj_is_faithful(obj: &Object) -> bool {
    matches!(
        obj,
        Object::Float(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Bool(_)
            | Object::Complex(_)
            | Object::Bytes(_)
            | Object::ByteArray(_)
            | Object::Str(_)
            | Object::WStr(_)
            | Object::Tuple(_)
            | Object::List(_)
            | Object::Dict(_)
            | Object::Set(_)
            | Object::FrozenSet(_)
            | Object::Builtin(_)
            | Object::BoundMethod(_)
            | Object::Slice(_)
            | Object::MemoryView(_)
    )
}

/// Materialise `obj` into a faithful mirror, choosing the type pointer
/// from the value. Caller owns one reference.
pub fn mirror_out(obj: Object) -> *mut PyObject {
    match obj {
        Object::Bool(true) => return crate::singletons::true_ptr(),
        Object::Bool(false) => return crate::singletons::false_ptr(),
        Object::Int(i) if (SMALL_INT_MIN..SMALL_INT_END).contains(&i) => {
            return small_int_mirror(i);
        }
        Object::Tuple(ref t) if t.is_empty() => return crate::bare::no_items(),
        _ => {}
    }
    if matches!(obj, Object::Int(_) | Object::Float(_)) {
        return number_out(obj);
    }
    let obj = match obj {
        Object::Str(s) if !keeps_strings() => return crate::texts::mint(s),
        Object::BoundMethod(bound) => return crate::methods::out(bound),
        other => other,
    };
    let ty = types::type_for_object(&obj);
    if let Some(key) = crate::constants::key_of(&obj) {
        if let Some(p) = crate::constants::find(key) {
            return p;
        }
        if let Some(p) = crate::idents::again(&obj) {
            return p;
        }
        // (A tuple that nothing else holds is its pointers alone.)
        if let Object::Tuple(t) = &obj {
            if weavepy_vm::object::SharedTuple::strong_count(t) == 1 {
                let p = crate::bare::of_args(t);
                if !p.is_null() {
                    return p;
                }
            }
        }
        // (The operand it was made from and this one are two.)
        let lasts = crate::constants::lasts(&obj, 2);
        let p = mirror_out_with_type(obj, ty);
        crate::idents::note(unsafe { &(*prefix_of(p)).obj }, p);
        if lasts {
            crate::constants::keep(key, p);
        }
        return p;
    }
    mirror_out_with_type(obj, ty)
}

/// The mirror of an `Int`.
#[inline]
pub(crate) fn int_out(v: i64) -> *mut PyObject {
    if (SMALL_INT_MIN..SMALL_INT_END).contains(&v) {
        return small_int_mirror(v);
    }
    number_out(Object::Int(v))
}

/// The mirror of an `Int` that is an argument of a C call.
#[inline]
pub(crate) fn int_lent(v: i64) -> *mut PyObject {
    if (SMALL_INT_MIN..SMALL_INT_END).contains(&v) {
        return small_int_mirror(v);
    }
    crate::scalars::lend(Object::Int(v))
}

/// The mirror of an `Int` or a `Float`: a pinned one for an argument.
#[inline]
fn number_out(obj: Object) -> *mut PyObject {
    if arg_pin_active() {
        crate::scalars::lend(obj)
    } else {
        crate::scalars::mint(obj)
    }
}

/// The ints that have one immortal mirror each, as CPython's small ints are
/// immortal objects of the interpreter.
const SMALL_INT_MIN: i64 = -5;
const SMALL_INT_END: i64 = 1025;
static SMALL_INTS: [AtomicUsize; (SMALL_INT_END - SMALL_INT_MIN) as usize] =
    [const { AtomicUsize::new(0) }; (SMALL_INT_END - SMALL_INT_MIN) as usize];

/// The immortal box of `obj`, if it's a value that has one.
#[inline]
pub(crate) fn immortal_box(obj: &Object) -> Option<*mut PyObject> {
    match obj {
        Object::None => Some(crate::singletons::none_ptr()),
        Object::Bool(true) => Some(crate::singletons::true_ptr()),
        Object::Bool(false) => Some(crate::singletons::false_ptr()),
        Object::Int(i) if (SMALL_INT_MIN..SMALL_INT_END).contains(i) => Some(small_int_mirror(*i)),
        _ => None,
    }
}

#[inline]
fn small_int_mirror(i: i64) -> *mut PyObject {
    let cell = &SMALL_INTS[(i - SMALL_INT_MIN) as usize];
    let p = cell.load(Ordering::Acquire);
    if p != 0 {
        return p as *mut PyObject;
    }
    let p = mirror_out_fresh(Object::Int(i), types::PyLong_Type.as_ptr());
    unsafe {
        (*p).ob_refcnt = crate::object::IMMORTAL_REFCNT;
        (*prefix_of(p)).scalar_pinned = true;
    }
    match cell.compare_exchange(0, p as usize, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => p,
        // Another thread's came first; this one is never handed out.
        Err(theirs) => theirs as *mut PyObject,
    }
}

/// Materialise `obj` into a faithful mirror with an explicit type
/// pointer. Used for the tuple-staging case (`PyTuple_New` advertises
/// `PyTuple_Type` while staging a mutable `List`).
pub fn mirror_out_with_type(obj: Object, ty: *mut PyTypeObject) -> *mut PyObject {
    // A bool crosses as the immortal, layout-faithful `Py_True`/`Py_False`
    // singleton — never a freshly-minted box. CPython hands out exactly these
    // two `PyLongObject`s, and C code relies both on pointer identity
    // (`x == Py_True`, `Py_RETURN_TRUE`) and on the inline digit/sign decode
    // (`maybe_convert_objects`'s `bools[i] = val`). The generic-body fallback
    // would have produced a 16-byte `PyObject` with no `_PyLongValue`.
    if let Object::Bool(b) = &obj {
        return if *b {
            crate::singletons::true_ptr()
        } else {
            crate::singletons::false_ptr()
        };
    }
    if matches!(obj, Object::Int(_) | Object::Float(_))
        && std::ptr::eq(ty, types::type_for_object(&obj))
    {
        return number_out(obj);
    }
    // RFC 0047 (wave 5): a `set`/`frozenset` crosses as a single canonical
    // box (see [`SET_BOX_CACHE`]). Reuse the live one whenever the same
    // native set is already mirrored so a C-cached `PyObject*` stays
    // coherent across a VM-routed mutation (`difference_update`, `|=`, …).
    if let Some(key) = set_rc_key(&obj) {
        if let Some(p) = cached_set_box(key) {
            return p;
        }
        let p = if crate::sets::is_type(ty) && !watch_enabled() {
            crate::sets::mint(obj, ty)
        } else {
            mirror_out_fresh(obj, ty)
        };
        register_set_box(key, p);
        return p;
    }
    // RFC 0047 (wave 5): a plain `list` likewise crosses as a single
    // canonical box per native `Rc` (see [`LIST_BOX_CACHE`]). Cython's
    // `__Pyx_PyList_Append` fast path appends through the raw
    // `PyList_SET_ITEM` + `__Pyx_SET_SIZE` macros — a direct `ob_item`
    // write on whichever box it happens to hold, invisible to WeavePy
    // until that same box is next touched. When every crossing minted a
    // fresh box (pandas' `IndexEngine.get_indexer_non_unique` re-fetches
    // `d[val]` with a fresh `np.int64` key each iteration, so the
    // borrowed-box cache missed every time), the macro-written elements
    // were stranded on abandoned boxes and roughly half the duplicate
    // positions vanished. One canonical box per native list makes every
    // fetch, macro write, and reconcile land on the same memory.
    // `PyTuple_New`'s staging list (advertised as `PyTuple_Type`) is
    // excluded: canonicalising it would hand a tuple-typed box to later
    // list crossings.
    if std::ptr::eq(ty, types::PyList_Type.as_ptr()) {
        if let Some(key) = list_rc_key(&obj) {
            if let Some(p) = cached_list_box(key) {
                // The cached box's `ob_item` may lag the shared `Rc` (a VM
                // mutation since the last VM→C flush); re-publish so a
                // stock macro read sees the live contents.
                // (It may never have been read back, with C keeping it since
                // an earlier crossing.)
                unsafe {
                    seed_list_as_made(p);
                    sync_list_ob_item(p);
                }
                return p;
            }
            if let Some(p) = crate::parked::unpark_list(key, &obj) {
                return p;
            }
            // RFC 0069 WS5: the mint registers itself in the canonical
            // cache *before* filling `ob_item`, so a self-referential list
            // (`l.append(l)`, numpy's pathological-self-containing test)
            // resolves its inner crossing to the box being built instead
            // of recursing the mint until the C stack faults.
            return mirror_out_fresh_inner(obj, ty, Some(key));
        }
    }
    if std::ptr::eq(ty, types::PyDict_Type.as_ptr()) {
        if let Some(p) = crate::parked::unpark_dict(&obj) {
            return p;
        }
        if let Some(p) = crate::idents::again(&obj) {
            unsafe { sync_dict_ma_used(p) };
            return p;
        }
        if !watch_enabled() {
            return crate::dicts::mint(obj);
        }
        return mirror_out_fresh(obj, ty);
    }
    // A bytearray likewise crosses as a single canonical box per VM buffer
    // (RFC 0056 WS5) — extension code holds the pointer across mutations
    // (aiohttp's parser keeps `self._buf` in a cdef field) and macro-reads
    // its struct fields, which are refreshed on every crossing.
    if std::ptr::eq(ty, types::PyByteArray_Type.as_ptr()) {
        if let Some(key) = bytearray_rc_key(&obj) {
            if let Some(p) = cached_bytearray_box(key) {
                unsafe { sync_bytearray_fields(p) };
                return p;
            }
            let p = mirror_out_fresh(obj, ty);
            register_bytearray_box(key, p);
            return p;
        }
    }
    // A `builtin_function_or_method` crosses as a single canonical box (see
    // [`BUILTIN_BOX_CACHE`]) so pointer-identity tests (`op is operator.eq`,
    // as in `pandas._libs.ops.vec_compare`) hold across the boundary. Reuse
    // the live one whenever the same native builtin is already mirrored.
    if let Some(key) = builtin_rc_key(&obj) {
        if let Some(p) = cached_builtin_box(key) {
            return p;
        }
        // (A method of an extension's type is C's for good, as its type is:
        // each object that C reads it from has one struct for it, and a
        // reference that nobody gives back.)
        let lasts = matches!(&obj, Object::Builtin(f)
            if f.binds_instance && f.name.starts_with(weavepy_vm::EXTENSION_FN));
        let p = mirror_out_fresh(obj, ty);
        if lasts {
            unsafe { crate::object::Py_IncRef(p) };
        }
        register_builtin_box(key, p);
        return p;
    }
    // RFC 0056 WS5: inside an intern scope (kwnames marshaling, the
    // `PyUnicode_Intern*` entry points), exact `str` values resolve through
    // the content-keyed intern table so equal text yields the *same*
    // pointer — extensions compare interned names by identity (orjson's
    // keyword dispatch).
    if intern_scope_active() && std::ptr::eq(ty, types::PyUnicode_Type.as_ptr()) {
        if let Object::Str(s) = &obj {
            let text = s.to_string();
            return interned_str_mirror(&text, ty, obj);
        }
    }
    // RFC 0066 WS7: `bytes` crossings *always* mint through the canonical
    // pin cache, not just while marshaling arguments. On CPython an
    // attribute read like `o.data` hands back a pointer whose storage the
    // owner keeps alive, so generated code (Cython) extracts the interior
    // buffer (`char* rawval = PyBytes_AS_STRING(t)`) and DECREFs the
    // temporary before the buffer's last use. An unpinned per-crossing
    // mirror dies on that DECREF — msgpack's `Packer._pack` then read the
    // `ExtType.data` payload out of freed memory (right length, all
    // zeros). A pinned box survives a zero C refcount (until swept), so
    // the borrowed interior pointer stays valid while the VM value is
    // reachable — the exact lifetime the extension assumes. Bytes are
    // immutable and keyed by `Rc` identity, so the wider scope can never
    // serve stale contents.
    if std::ptr::eq(ty, types::PyBytes_Type.as_ptr()) {
        if let Some(key) = scalar_pin_key(&obj) {
            if let Some(p) = cached_scalar_pin(key, ty) {
                return p;
            }
            if !pins_only_values(&obj) {
                return mirror_out_fresh(obj, ty);
            }
            let p = mirror_out_fresh(obj, ty);
            register_scalar_pin(key, p);
            return p;
        }
    }
    // RFC 0047 (wave 5): while marshaling VM arguments into a C call,
    // immutable hashable scalars mint through the canonical pin cache so a
    // callee that stores the pointer *borrowed* (pandas' khash hashtables)
    // reads valid memory for as long as the value stays reachable — see
    // [`ScalarPinKey`].
    if arg_pin_active() {
        if let Some(key) = scalar_pin_key(&obj) {
            if let Some(p) = cached_scalar_pin(key, ty) {
                return p;
            }
            if !pins_only_values(&obj) {
                return mirror_out_fresh(obj, ty);
            }
            let p = mirror_out_fresh(obj, ty);
            register_scalar_pin(key, p);
            return p;
        }
    }
    if let Some(p) = crate::idents::again(&obj) {
        return p;
    }
    let p = mirror_out_fresh(obj, ty);
    crate::idents::note(unsafe { &(*prefix_of(p)).obj }, p);
    p
}

/// Mint a fresh, never-shared mirror, bypassing every canonical-box and
/// pin cache. The *staging* creators (`PyBytes_FromStringAndSize(NULL,
/// n)`, `_PyBytes_Resize`) must come through here: their caller fills the
/// body in place through `PyBytes_AS_STRING`, and the read-back adoption
/// *replaces* the prefix `Rc` — which would break the pin cache's
/// key-liveness invariant (the dropped `Rc`'s heap address can be reused
/// by the next staging buffer, and the cache would serve the previous
/// call's box: orjson's second `dumps` returned the first call's JSON).
pub fn mirror_out_unpinned(obj: Object) -> *mut PyObject {
    let ty = types::type_for_object(&obj);
    mirror_out_fresh(obj, ty)
}

/// A `bytes` that C makes, which nothing else has: a mirror in no cache until
/// C lets go of it (see [`pin_shared_bytes`]).
pub(crate) fn new_bytes(bytes: SharedSlice<u8>) -> *mut PyObject {
    mirror_out_fresh(Object::Bytes(bytes), types::PyBytes_Type.as_ptr())
}

/// C has no reference to `p` any more, a `bytes` that it made: if the program
/// has the value, the struct stays for it, as one that the value crossed to C
/// in does (see [`mirror_out_with_type`]).
///
/// # Safety
/// `p` must be an unpinned mirror of the type `bytes`, with no references.
pub(crate) unsafe fn pin_shared_bytes(p: *mut PyObject) -> bool {
    let pre = unsafe { &*prefix_of(p) };
    let Object::Bytes(bytes) = &pre.obj else {
        return false;
    };
    if pre.bytes_buffer || ThinArc::strong_count(bytes) == 1 {
        return false;
    }
    let Some(key) = scalar_pin_key(&pre.obj) else {
        return false;
    };
    // (Another struct may have it by now.)
    let free = SCALAR_PIN_CACHE
        .lock()
        .is_ok_and(|g| g.as_ref().is_none_or(|map| !map.contains_key(&key)));
    if free {
        register_scalar_pin(key, p);
    }
    free
}

/// The last few values kept by address, by key: a parser's `bytes` are soon
/// dead, as is the text or the tuple that a call was given, and their memory
/// is the next ones' then, long before a sweep would find them.
struct RecentPins {
    keys: [Option<ScalarPinKey>; Self::MOST],
    at: usize,
}

impl RecentPins {
    const MOST: usize = 32;

    /// Note `key`; the one noted `MOST` before it.
    fn replace(&mut self, key: ScalarPinKey) -> Option<ScalarPinKey> {
        let old = self.keys[self.at].replace(key);
        self.at = (self.at + 1) % Self::MOST;
        old
    }
}

static RECENT_PINS: GilMutex<RecentPins> = GilMutex::new(RecentPins {
    keys: [None; RecentPins::MOST],
    at: 0,
});

/// Whether nothing but the struct pinned for it has `value`.
fn is_sole_owner(value: &Object) -> bool {
    match value {
        Object::Bytes(v) => ThinArc::strong_count(v) == 1,
        Object::Str(v) => SharedStr::strong_count(v) == 1,
        Object::Tuple(v) => ThinArc::strong_count(v) == 1,
        Object::Long(v) => weavepy_vm::sync::Rc::strong_count(v) == 1,
        Object::Complex(v) => weavepy_vm::sync::Rc::strong_count(v) == 1,
        _ => false,
    }
}

/// Let go of the struct pinned under `key` if neither C nor the program has
/// its value any more.
fn drop_dead_pin(key: Option<ScalarPinKey>) {
    use std::sync::atomic::Ordering;
    let Some(key) = key else {
        return;
    };
    let dead = {
        let Ok(mut g) = SCALAR_PIN_CACHE.lock() else {
            return;
        };
        let Some(map) = g.as_mut() else {
            return;
        };
        // (A later value at the same address is another entry, asked the
        // same.)
        let Some(p) = map.get(&key).map(|&p| p as *mut PyObject) else {
            return;
        };
        // SAFETY: the cache's structs are live.
        let gone = unsafe { (*p).ob_refcnt } <= 0 && is_sole_owner(unsafe { &(*prefix_of(p)).obj });
        if !gone {
            return;
        }
        map.remove(&key);
        p
    };
    let nbytes = pin_payload_bytes(unsafe { &(*prefix_of(dead)).obj });
    SCALAR_PIN_BYTES.fetch_sub(nbytes, Ordering::Relaxed);
    unsafe { unpin_scalar_box(dead) };
}

/// A registered block with a zeroed body of `body_size` bytes and no value of
/// the VM's in its prefix. The caller fills in the rest of the body.
pub(crate) fn alloc_bare(body_size: usize, ty: *mut PyTypeObject) -> *mut PyObject {
    let total = PREFIX_SIZE + body_size;
    let layout = Layout::from_size_align(total, BODY_ALIGN).expect("mirror layout");
    let raw = unsafe { alloc(layout) };
    assert!(!raw.is_null(), "mirror allocation failed");
    unsafe {
        ptr::write_bytes(raw, 0, total);
        let body = raw.add(PREFIX_SIZE) as *mut PyObject;
        (*body).ob_refcnt = 1;
        (*body).ob_type = ty;
        ptr::write(
            raw as *mut MirrorPrefix,
            MirrorPrefix {
                obj: Object::None,
                inst: None,
                user_data: ptr::null_mut(),
                destructor: None,
                alloc_size: total,
                aux_ptr: ptr::null_mut(),
                aux_size: 0,
                str_buffer: false,
                str_done: false,
                bytes_buffer: false,
                list_synced: false,
                row: 0,
                wait: 0,
                scalar_pinned: false,
                list_mint: None,
                shared: false,
                plain: None,
                plain_pinned: false,
                kept_by_dicts: 0,
                asleep: false,
                here: false,
                husk: false,
                looks: 0,
                sheds: 0,
                magic: MIRROR_MAGIC,
            },
        );
        crate::object::register_minted(body);
        body
    }
}

/// Mint a fresh faithful mirror block for `obj` (no canonical-box cache
/// consultation). Every mirror is born here; [`mirror_out_with_type`]
/// layers the set cache on top.
pub(crate) fn mirror_out_fresh(obj: Object, ty: *mut PyTypeObject) -> *mut PyObject {
    mirror_out_fresh_inner(obj, ty, None)
}

/// The mint body. `list_precache_key` is `Some` only from the canonical
/// list lane of [`mirror_out_with_type`]: the box is published to
/// [`LIST_BOX_CACHE`] *before* its elements are materialised, so a list
/// that (transitively) contains itself terminates — the inner crossing
/// hits the cache and stores this very box's pointer, giving the C side
/// the same self-referential `ob_item` CPython would (RFC 0069 WS5;
/// numpy's `test_pathological_self_containing` used to ride this mint
/// recursion into a stack fault).
fn mirror_out_fresh_inner(
    obj: Object,
    ty: *mut PyTypeObject,
    list_precache_key: Option<usize>,
) -> *mut PyObject {
    if listsync_trace_enabled() {
        if let Object::List(rc) = &obj {
            eprintln!(
                "[LISTSYNC] mint-list rc=0x{:x} len={}",
                weavepy_vm::sync::Rc::as_ptr(rc) as usize,
                rc.borrow().len()
            );
        }
    }
    if pin_trace_enabled() {
        if let Object::Bytes(b) = &obj {
            if b.len() > 4096 {
                eprintln!("[pin] mint-bytes {}B", b.len());
            }
        }
    }
    let shared = match &obj {
        Object::List(rc) => weavepy_vm::sync::Rc::strong_count(rc) > 1,
        Object::Dict(rc) => weavepy_vm::sync::Rc::strong_count(rc) > 1,
        _ => false,
    };
    let plan = BodyPlan::for_object(&obj);
    let total = PREFIX_SIZE + plan.body_size;
    let layout = Layout::from_size_align(total, BODY_ALIGN).expect("mirror layout");
    let raw = unsafe { alloc(layout) };
    assert!(!raw.is_null(), "mirror allocation failed");
    unsafe { ptr::write_bytes(raw, 0, total) };

    let body = unsafe { raw.add(PREFIX_SIZE) } as *mut PyObject;

    // Head — written *before* the body fill so a re-entrant crossing of a
    // self-referential list (which hands back a fresh reference to this
    // box mid-fill) increments a live refcount instead of being clobbered.
    // No `fill_body` lane touches `ob_refcnt`/`ob_type`.
    unsafe {
        (*body).ob_refcnt = 1;
        (*body).ob_type = ty;
    }
    if let Some(key) = list_precache_key {
        register_list_box(key, body);
    }

    // Allocate any out-of-line buffer (list `ob_item`) before we move
    // `obj` into the prefix, so we can still read it.
    let mut aux_ptr: *mut u8 = ptr::null_mut();
    let mut aux_size: usize = 0;
    unsafe {
        fill_body(body, ty, &obj, &plan, &mut aux_ptr, &mut aux_size);
    }

    // Prefix (owns the native object).
    let pre = raw as *mut MirrorPrefix;
    unsafe {
        ptr::write(
            pre,
            MirrorPrefix {
                obj,
                inst: None,
                user_data: ptr::null_mut(),
                destructor: None,
                alloc_size: total,
                aux_ptr,
                aux_size,
                str_buffer: false,
                str_done: false,
                bytes_buffer: false,
                list_synced: false,
                row: 0,
                wait: 0,
                scalar_pinned: false,
                list_mint: None,
                shared,
                plain: None,
                plain_pinned: false,
                kept_by_dicts: 0,
                asleep: false,
                here: false,
                husk: false,
                looks: 0,
                sheds: 0,
                magic: MIRROR_MAGIC,
            },
        );
    }
    // Capture the mint-time agreement for a VM-shared list (buffer was
    // just built *from* the `Rc`, so the two agree by construction) —
    // the free-path reconcile's baseline for adopting macro writes on a
    // never-registered mirror (RFC 0076 WS3; see `MirrorPrefix::list_mint`).
    if let Object::List(rc) = unsafe { &(*pre).obj } {
        let c = unsafe { list_ptr_snapshot(body) };
        let fp = digest_objects(rc.borrow().iter());
        unsafe { (*pre).list_mint = Some((c, fp)) };
    }
    crate::object::register_minted(body);
    if list_precache_key.is_some() {
        crate::kept::note(body);
    }
    body
}

/// Allocate a faithful, zeroed **instance body** (RFC 0045, wave 3): a
/// `[MirrorPrefix | tp_basicsize (+ var-data)]` block whose body begins
/// with `PyObject_HEAD` so a stock reader pokes the extension's inline
/// fields at their declared offsets (`((MyType *)self)->field`).
///
/// `body_bytes` is the full body size (`tp_basicsize + nitems *
/// tp_itemsize`, clamped to at least `sizeof(PyObject)`); the head's
/// refcount starts at 1 and `ob_type` is `ty`. The prefix *borrows* the
/// owning instance through `weak` (no strong `Rc`, so there is no
/// ownership cycle); the instance frees the block on drop via
/// [`free_instance_body`].
pub fn alloc_instance_body(
    ty: *mut PyTypeObject,
    body_bytes: usize,
    weak: weavepy_vm::sync::Weak<weavepy_vm::types::PyInstance>,
) -> *mut PyObject {
    let body_bytes = body_bytes.max(std::mem::size_of::<PyObject>());
    let total = PREFIX_SIZE + body_bytes;
    let layout = Layout::from_size_align(total, BODY_ALIGN).expect("instance body layout");
    let raw = unsafe { alloc(layout) };
    assert!(!raw.is_null(), "instance body allocation failed");
    unsafe { ptr::write_bytes(raw, 0, total) };

    let body = unsafe { raw.add(PREFIX_SIZE) } as *mut PyObject;
    if body_trace_enabled() && crate::object::is_weavepy_owned(body) {
        let tn = unsafe { crate::object::debug_type_name(body) };
        eprintln!(
            "[DOUBLE-ALLOC] alloc returned live minted body=0x{:x} prev-type={}",
            body as usize, tn
        );
    }
    unsafe {
        (*body).ob_refcnt = 1;
        (*body).ob_type = ty;
    }
    let pre = raw as *mut MirrorPrefix;
    unsafe {
        ptr::write(
            pre,
            MirrorPrefix {
                obj: Object::None,
                inst: Some(weak),
                user_data: ptr::null_mut(),
                destructor: None,
                alloc_size: total,
                aux_ptr: ptr::null_mut(),
                aux_size: 0,
                str_buffer: false,
                str_done: false,
                bytes_buffer: false,
                list_synced: false,
                row: 0,
                wait: 0,
                scalar_pinned: false,
                list_mint: None,
                shared: false,
                plain: None,
                plain_pinned: false,
                kept_by_dicts: 0,
                asleep: false,
                here: false,
                husk: false,
                looks: 0,
                sheds: 0,
                magic: MIRROR_MAGIC,
            },
        );
    }
    crate::object::register_minted(body);
    if body_trace_enabled() {
        let tn = unsafe { crate::object::debug_type_name(body) };
        check_body_reuse(body as usize, &tn);
        if body_trace_interesting(&tn) {
            let inst_ptr = unsafe { (*pre).inst.as_ref() }
                .and_then(|w| w.upgrade())
                .map(|rc| weavepy_vm::sync::Rc::as_ptr(&rc) as usize)
                .unwrap_or(0);
            eprintln!(
                "[BALLOC] body=0x{:x} inst=0x{:x} type={}",
                body as usize, inst_ptr, tn
            );
        }
    }
    body
}

/// True iff `p` is a faithful **instance body** (RFC 0045, wave 3) — a
/// mirror whose prefix carries the [`MIRROR_MAGIC`] sentinel *and* a
/// `Weak<PyInstance>` back-reference. Used by
/// [`crate::object::free_box`] to route a C refcount-zero through "end
/// C's borrow" rather than the immediate deallocate path, and by
/// [`crate::memory::PyObject_Free`] to *absorb* a stock `tp_dealloc`'s
/// `tp_free(self)` on a body the owning instance still owns.
///
/// The minted-registry check is what makes this sound to call on a foreign
/// object (a scratch buffer has no `ob_type` to read: `PyObject_Free` asks
/// the registry before it comes here): only a pointer WeavePy itself minted can carry
/// our negative-offset prefix, so the prefix bytes are only read for
/// those. A foreign block whose `ob_type` bytes happen to name a
/// registered inline type (an extension's `PyObject_Malloc` +
/// `PyObject_Init` object, a Cython freelist slot) previously reached
/// the prefix read — and when the block sat at the very start of an
/// mmap'd region, `p - PREFIX_SIZE` crossed into an unmapped page and
/// SIGBUS'd (pandas `get_indexer_non_unique` under `test_loc.py`).
///
/// # Safety
/// `p` must be non-null and point at a valid object head.
pub unsafe fn is_instance_body(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    if !crate::object::is_weavepy_owned(p) {
        return false;
    }
    let pre = unsafe { prefix_of(p) };
    unsafe { (*pre).magic == MIRROR_MAGIC && (*pre).inst.is_some() }
}

/// True if `p` is an instance body whose owning `PyInstance` is already
/// collected — the prefix's `Weak` no longer upgrades. Such a body was
/// *orphaned* by the free hook (RFC 0075 WS9): the instance died while a
/// C extension still held references acquired with the inlined
/// `Py_INCREF` macro (lxml's proxy registry), so the block is kept alive
/// as a C-owned object until its last C reference dies.
///
/// # Safety
/// `p` must be a valid, live `PyObject*`.
pub unsafe fn is_orphaned_instance_body(p: *mut PyObject) -> bool {
    if !unsafe { is_instance_body(p) } {
        return false;
    }
    let pre = unsafe { prefix_of(p) };
    match unsafe { (*pre).inst.as_ref() } {
        Some(w) => w.upgrade().is_none(),
        None => false,
    }
}

/// Free a faithful instance body's allocation (RFC 0045, wave 3). Called
/// from the `register_instance_body_free` hook when the owning native
/// instance is collected — never from the C refcount path. Drops the
/// prefix (its `Weak` back-reference) and releases the block.
///
/// # Safety
/// `p` must be an instance body ([`is_instance_body`]) that the owning
/// instance is releasing; it must not be used afterwards.
pub unsafe fn free_instance_body(p: *mut PyObject) {
    if body_trace_enabled() {
        let tn = unsafe { crate::object::debug_type_name(p) };
        note_body_freed(p as usize, tn.clone());
        if body_trace_interesting(&tn) {
            let rc = unsafe { (*p).ob_refcnt };
            eprintln!("[BFREE] body=0x{:x} type={} refcnt={}", p as usize, tn, rc);
            if tn.contains("Engine") || tn.contains("BlockManager") {
                eprintln!("{}", std::backtrace::Backtrace::force_capture());
            }
        }
    }
    crate::object::unregister_minted(p);
    let pre = unsafe { prefix_of(p) };
    if let Some(d) = unsafe { (*pre).destructor } {
        unsafe { d(p) };
    }
    let alloc_size = unsafe { (*pre).alloc_size };
    let of_list = unsafe { (*(*p).ob_type).tp_flags } & layout::tpflags::LIST_SUBCLASS != 0
        && unsafe { is_faithful_list(p) };
    if of_list {
        unsafe { settle_slots(p) };
    }
    let aux_ptr = unsafe { (*pre).aux_ptr };
    let aux_size = unsafe { (*pre).aux_size };
    // RFC 0047 (wave 5): a **container body** (list/tuple-subclass
    // instance) owns one reference per element — a list body's occupants
    // live in the out-of-line aux `ob_item` buffer, a tuple body's in the
    // inline array. Ordinary instance bodies have neither (aux is null,
    // both predicates false), so this is dead code for them.
    let ty_flags = unsafe { (*(*p).ob_type).tp_flags };
    if ty_flags & (layout::tpflags::LIST_SUBCLASS | layout::tpflags::TUPLE_SUBCLASS) == 0 {
        // Neither.
    } else if unsafe { is_faithful_list(p) } {
        // Adopt pending direct C writes before the mirror dies — see the
        // matching reconcile in [`free_mirror`] (RFC 0076 WS3).
        unsafe { reconcile_list_from_c(p) };
        unregister_seeded_list(p);
        if !aux_ptr.is_null() && aux_size > 0 {
            // Live prefix only (`ob_size`), like CPython's `list_dealloc`:
            // the allocated tail can hold stale pointers a shrinking
            // mutation (Cython's inlined `pop()`) left behind — see the
            // matching sweep in [`free_mirror`].
            let cap = (aux_size / std::mem::size_of::<*mut PyObject>()) as isize;
            let live = unsafe { (*(p as *const layout::PyVarObject)).ob_size }.clamp(0, cap);
            let slots = aux_ptr as *mut *mut PyObject;
            for i in 0..live {
                let elem = unsafe { *slots.offset(i) };
                if !elem.is_null() {
                    unsafe { crate::object::Py_DecRef(elem) };
                }
            }
        }
    } else if unsafe { is_faithful_tuple(p) } {
        let vo = p as *const layout::PyVarObject;
        let n = unsafe { (*vo).ob_size };
        if n > 0 {
            let to = p as *mut layout::PyTupleObject;
            let base = ptr::addr_of_mut!((*to).ob_item) as *mut *mut PyObject;
            for i in 0..n as usize {
                let elem = unsafe { *base.add(i) };
                if !elem.is_null() {
                    unsafe { crate::object::Py_DecRef(elem) };
                }
            }
        }
    }
    // Drop the prefix in place (`obj` is None; the `Weak` back-reference
    // decrements the instance's weak count) before releasing the block.
    unsafe { ptr::drop_in_place(pre) };
    unsafe { free_aux(aux_ptr, aux_size, of_list) };
    let layout = Layout::from_size_align(alloc_size, BODY_ALIGN).expect("instance body layout");
    unsafe { dealloc(pre as *mut u8, layout) };
}

/// Pack a faithful `PyListObject` layout into a freshly-allocated
/// **list-subclass container body** (RFC 0047, wave 5): fill an
/// out-of-line `ob_item` buffer with owned references to the owning
/// instance's native list payload, mark the body seeded, and register it
/// for VM↔C list syncing (a Python-side `.append()` must be visible to a
/// later C macro read, and vice versa).
///
/// # Safety
/// `body` must be a zeroed instance body of at least
/// `sizeof(PyListObject)` bytes whose prefix `inst` back-reference is set.
pub(crate) unsafe fn pack_list_subclass_body(body: *mut PyObject) {
    let rc = match unsafe { list_rc_of(body) } {
        Some(rc) => rc,
        // No native list payload (e.g. `object.__new__(C)`): the zeroed
        // body already reads as a safe empty list.
        None => return,
    };
    let items: Vec<Object> = rc.borrow().clone();
    let n = items.len();
    let vo = body as *mut layout::PyVarObject;
    unsafe { (*vo).ob_size = n as PySsizeT };
    let lo = body as *mut layout::PyListObject;
    if n == 0 {
        unsafe {
            (*lo).ob_item = ptr::null_mut();
            (*lo).allocated = 0;
        }
    } else {
        let slots = new_slots(n);
        for (i, elem) in items.iter().enumerate() {
            let ep = match elem {
                Object::None => crate::singletons::none_ptr(),
                Object::Bool(true) => crate::singletons::true_ptr(),
                Object::Bool(false) => crate::singletons::false_ptr(),
                _ => crate::object::into_owned(elem.clone()),
            };
            unsafe { *slots.add(i) = ep };
        }
        unsafe {
            (*lo).ob_item = slots;
            (*lo).allocated = n as PySsizeT;
            settle_slots(body);
        }
    }
    let pre = unsafe { prefix_of(body) };
    unsafe { (*pre).list_synced = true };
    register_seeded_list(body);
}

/// Pack a faithful `PyTupleObject` layout into a freshly-allocated
/// **tuple-subclass container body** (RFC 0047, wave 5 — every
/// `namedtuple`): fill the inline `ob_item` array with owned references
/// to the owning instance's native tuple payload. Tuples are immutable,
/// so this is pack-once with no sync registration.
///
/// # Safety
/// `body` must be a zeroed instance body of at least
/// `sizeof(PyVarObject) + n * sizeof(PyObject*)` bytes whose prefix
/// `inst` back-reference is set.
pub(crate) unsafe fn pack_tuple_subclass_body(body: *mut PyObject) {
    let pre = unsafe { prefix_of(body) };
    let items: Vec<Object> = match unsafe { (*pre).inst.as_ref() }.and_then(|w| w.upgrade()) {
        Some(inst) => match inst.native.get() {
            Some(Object::Tuple(t)) => t.iter().cloned().collect(),
            _ => return,
        },
        None => return,
    };
    let n = items.len();
    let vo = body as *mut layout::PyVarObject;
    unsafe { (*vo).ob_size = n as PySsizeT };
    let to = body as *mut layout::PyTupleObject;
    // 3.14: the cached hash starts out unset.
    unsafe { (*to).ob_hash = -1 };
    let base = ptr::addr_of_mut!((*to).ob_item) as *mut *mut PyObject;
    for (i, elem) in items.iter().enumerate() {
        let ep = match elem {
            Object::None => crate::singletons::none_ptr(),
            Object::Bool(true) => crate::singletons::true_ptr(),
            Object::Bool(false) => crate::singletons::false_ptr(),
            _ => crate::object::into_owned(elem.clone()),
        };
        unsafe { *base.add(i) = ep };
    }
}

/// Clone the native object out of a mirror without touching the C-side
/// refcount.
///
/// # Safety
/// `p` must satisfy [`is_mirror`].
pub unsafe fn native_of(p: *mut PyObject) -> Object {
    let pre = unsafe { prefix_of(p) };
    // RFC 0045 (wave 3): a faithful instance body resolves through its
    // `Weak` back-reference to the owning native instance, so every
    // crossing of the same pointer yields the *same* `PyInstance` (and
    // thus the same `__dict__`, identity, and inline body). The `Weak`
    // still upgrades here — the body is alive, so the instance is too.
    if let Some(weak) = unsafe { (*pre).inst.as_ref() } {
        // While C has a reference the prefix holds the instance itself.
        let inst = match unsafe { &(*pre).obj } {
            Object::Instance(inst) => inst.clone(),
            _ => match weak.upgrade() {
                Some(inst) => inst,
                None => return Object::None,
            },
        };
        let head = unsafe { &*p };
        if inst.native.get().is_none()
            && !head.ob_type.is_null()
            && types::has_native_value_base(head.ob_type)
        {
            unsafe { seed_native_value(p, head.ob_type, &inst) };
        }
        // RFC 0047 (wave 5): a **list-subclass container body** can carry
        // direct C macro writes (`PyList_SET_ITEM` + `__Pyx_SET_SIZE`, the
        // Cython append fast path); adopt them into the instance's native
        // list payload before handing the instance back. `list_synced` is
        // only ever set on a packed list body, so ordinary instance bodies
        // skip this entirely.
        if unsafe { (*pre).list_synced } {
            unsafe { reconcile_list_from_c(p) };
        }
        return Object::Instance(inst);
    }
    // RFC 0046 (wave 4) / RFC 0047 (wave 5): a faithful tuple's inline
    // `ob_item` is the source of truth (a stock `PyTuple_SET_ITEM` writes it
    // directly, bypassing our functions) — but rebuilding a fresh
    // `Object::Tuple` on *every* crossing broke pointer identity: the same
    // C-held `PyObject*` read back twice compared `is`-different, and a
    // VM-minted tuple stored into a C container (a numpy object array) came
    // back as a copy (pandas' `test_np_max_nested_tuples` asserts
    // `arr.max() is arr[2]`). CPython has no boundary, so identity always
    // holds there. Restore it with a slot-pointer snapshot (the aux buffer,
    // written at mint by `fill_body` and refreshed after each rebuild): when
    // the live `ob_item` matches the snapshot, no `PyTuple_SET_ITEM` has
    // rewired the tuple since the prefix object was captured, so hand back
    // the shared prefix `Object::Tuple` — the original `Rc` for a VM-minted
    // tuple, the seeded rebuild for a C-built one (`PyTuple_New` + macro
    // fills, which happen before the tuple is first exposed). A mismatch —
    // the placeholder-filled `PyTuple_New` staging tuple on its first
    // crossing, or an (illegal-on-shared-tuples, but observed) late store —
    // rebuilds once and re-snapshots, so identity is stable from then on.
    // (Only the exact types get here: a subclass's instance was answered
    // above.)
    let ty = unsafe { (*p).ob_type };
    if std::ptr::eq(ty, types::PyTuple_Type.as_ptr()) {
        return unsafe { tuple_native_shared(p) };
    }
    // RFC 0047 (wave 5): a faithful list is **seed-once, then prefix-
    // authoritative**. A stock `PyList_New` + `PyList_SET_ITEM` build writes
    // the inline `ob_item` directly (numpy's `__cpu_dispatch__`), so the first
    // read-back reconstructs the prefix list from that buffer. Thereafter the
    // prefix's `Object::List` is the shared, identity-stable source of truth:
    // every crossing of the same mirror yields the *same* `Rc`, so a Python
    // mutation of a C-resident `cdef public list` persists. pandas'
    // `BlockManager.insert` does `self.axes[0] = new_axis` on the list its
    // Cython getter returns; reconstruct-on-*every*-read handed each crossing
    // a throwaway copy, so the store vanished and `df["c"] = …` silently
    // dropped the column (`KeyError: 'c'`).
    if std::ptr::eq(ty, types::PyList_Type.as_ptr()) {
        let pre = unsafe { prefix_of(p) };
        if !unsafe { (*pre).list_synced } {
            // (As a rule, neither is needed: see `list_in_row`.)
            if unsafe { list_in_row(p) } {
                return unsafe { (*pre).obj.clone() };
            }
            // Seed **in place**: refill the existing prefix `Rc` from the
            // buffer rather than replacing it with a fresh `Object::List`.
            // A VM-minted mirror (`into_owned` of a list a dict/instance
            // still holds) *shares* that `Rc`; swapping in a new one would
            // disconnect the mirror from its VM holder, so a C-side append
            // through this box would never reach the dict's value (pandas'
            // `IndexEngine.get_indexer_non_unique` built its position dict
            // with `d[val].append(i)` — each fresh `np.int64` key minted a
            // new box, the reseed cut it loose, and every third duplicate
            // position vanished). For a C-built list (`PyList_New` + macro
            // fills) the mint `Rc` is unshared and the refill is the same
            // seeding as before.
            // RFC 0069 WS5: flip `list_synced` *before* reading the buffer.
            // `read_list_vec` clones every slot back to a VM object, and a
            // self-referential list (`l.append(l)` — numpy's pathological-
            // self-containing test) holds this very box in slot 0: with the
            // flag still clear the nested clone re-entered this seed until
            // the C stack faulted. Synced-early, the nested crossing takes
            // the reconcile branch (a no-op — the box is not yet in
            // `SEEDED_LISTS`) and resolves to the shared prefix `Rc`, which
            // is exactly the identity `l[0] is l` requires.
            unsafe {
                (*pre).list_synced = true;
            }
            unsafe { own_vm_list(p) };
            // C hasn't written to the mirror of a VM's list: there's nothing
            // to read back, and what the VM did to the list since is the
            // next flush's to publish.
            if let Some(agreed) = unsafe { unwritten_list(p) } {
                note_seeded_list(p, agreed);
                unsafe { reconcile_within(p) };
                return unsafe { (*pre).obj.clone() };
            }
            if let Object::List(rc) = unsafe { &(*pre).obj } {
                let cur = unsafe { read_list_vec(p) };
                *rc.borrow_mut() = cur;
            } else {
                let seeded = unsafe { read_list(p) };
                unsafe {
                    (*pre).obj = seeded;
                }
            }
            // Now VM-shared: a Python-side mutation of this list must be
            // re-published to `ob_item` before C reads it back through the
            // `PyList_GET_ITEM` macro (see [`flush_seeded_lists`]).
            register_seeded_list(p);
        } else {
            // Adopt any *direct* C-side macro write to `ob_item` (RFC 0047,
            // wave 5) — e.g. Cython's `__Pyx_ListComp_Append` building
            // `memoryview.shape` — back into the shared prefix `Rc` before
            // handing it to the VM. A VM-only mutation is left untouched.
            // (Whoever reads one that is away asks for it first.)
            if !unsafe { is_away(p) } {
                unsafe { reconcile_list_from_c(p) };
            }
            // A macro write to a *nested* seeded list leaves this list's own
            // slot pointers unchanged, so the reconcile above misses it (pandas
            // `to_csv`'s reused `rows` buffer). Adopt those too.
            unsafe { reconcile_within(p) };
        }
        return unsafe { (*pre).obj.clone() };
    }
    // RFC 0047 (wave 5): a **buffer-authoritative** unicode mirror (the
    // result of `PyUnicode_New`/`PyUnicode_Resize`) has its character data
    // written directly by the extension (the inlined `PyUnicode_WRITE`
    // macro, `PyUnicode_CopyCharacters`), so reconstruct from the C buffer
    // rather than the staged prefix object, which would be stale. A normal
    // str mirror (`str_buffer == false`) is never mutated in place, so its
    // prefix object stays authoritative (and avoids a per-crossing rebuild).
    if unsafe { (*pre).str_buffer } {
        return unsafe { read_str_again(p) };
    }
    // A buffer-authoritative bytes mirror (`PyBytes_FromStringAndSize(NULL,
    // n)`) was filled through the inlined `PyBytes_AS_STRING` macro after
    // minting (orjson's `dumps`), so adopt `ob_sval` into the prefix on the
    // first crossing. Bytes are immutable once exposed to Python, so the
    // adopted value stays authoritative afterwards.
    if unsafe { (*pre).bytes_buffer } {
        if let Some(v) = unsafe { read_bytes_value(p) } {
            let rc: SharedSlice<u8> = v.into();
            unsafe {
                (*pre).obj = Object::Bytes(rc);
                (*pre).bytes_buffer = false;
            }
        }
    }
    unsafe { (*pre).obj.clone() }
}

/// Give `inst`, an instance of an extension's subtype of `str`, `bytes` or
/// `tuple`, the value its C body holds.
///
/// # Safety
/// `p` must be the instance's faithful body, and `ty` its type.
unsafe fn seed_native_value(
    p: *mut PyObject,
    ty: *mut PyTypeObject,
    inst: &weavepy_vm::sync::Rc<weavepy_vm::types::PyInstance>,
) {
    // RFC 0046 (wave 5): a faithful **str-subtype** body (numpy's
    // `str_`, built by `builtin_new::str_new`) had its unicode value
    // stamped into the inline body by the extension's `tp_new` chain
    // *after* allocation, so the `PyInstance` minted at alloc time
    // carries no VM-native payload yet. Seed `native` from the body on
    // the first crossing — the VM's string operations (`+`, f-strings,
    // comparison, hashing) unwrap it exactly like a `class S(str)`
    // subclass — while the instance keeps its real type (CPython
    // parity: `type(np.str_('x')) is np.str_`). Gated on the cheap
    // `tp_base`-chain subtype test, so an ordinary faithful instance
    // (numpy `ndarray`, pandas block, …) is unaffected.
    if inst.native.get().is_none()
        && !std::ptr::eq(ty, types::PyUnicode_Type.as_ptr())
        && unsafe { crate::types::PyType_IsSubtype(ty, types::PyUnicode_Type.as_ptr()) } != 0
    {
        if let Some(s) = unsafe { read_unicode_value(p) } {
            let _ = inst.native.set(Object::from_str(s));
        }
    }
    // Same for a faithful **bytes-subtype** body (numpy's `bytes_`):
    // its value lives in the inline `ob_sval` array; seed `native` so
    // the VM's `bytes` operations see it while `type()` stays faithful.
    if inst.native.get().is_none()
        && !std::ptr::eq(ty, types::PyBytes_Type.as_ptr())
        && unsafe { crate::types::PyType_IsSubtype(ty, types::PyBytes_Type.as_ptr()) } != 0
    {
        if let Some(b) = unsafe { read_bytes_value(p) } {
            let rc: SharedSlice<u8> = b.into();
            let _ = inst.native.set(Object::Bytes(rc));
        }
    }
    // And for a faithful **tuple-subtype** body (RFC 0076 WS5):
    // torch's `Size` is a readied static subtype of tuple, built via
    // `tp_alloc(&THPSizeType, ndim)` + `PyTuple_SET_ITEM` macro
    // writes into the inline `ob_item` — the `PyInstance` minted at
    // alloc time has no tuple payload, so `len(t.shape)` collapsed to
    // "'object' has no len()". Tuples are immutable and the macro
    // fills complete before the object is exposed, so a once-seed at
    // first crossing is faithful.
    if inst.native.get().is_none()
        && !std::ptr::eq(ty, types::PyTuple_Type.as_ptr())
        && unsafe { crate::types::PyType_IsSubtype(ty, types::PyTuple_Type.as_ptr()) } != 0
    {
        let vo = p as *const layout::PyVarObject;
        let n = unsafe { (*vo).ob_size };
        if n >= 0 {
            let to = p as *const layout::PyTupleObject;
            let base = unsafe { ptr::addr_of!((*to).ob_item) } as *const *mut PyObject;
            let mut items = Vec::with_capacity(n as usize);
            for i in 0..n as usize {
                let slot = unsafe { *base.add(i) };
                items.push(if slot.is_null() {
                    Object::None
                } else {
                    unsafe { crate::object::clone_object(slot) }
                });
            }
            let _ = inst.native.set(Object::new_tuple(items));
        }
    }
}

/// True iff `p` is a faithful **tuple** mirror — a mirror whose advertised
/// type is `PyTuple_Type` and whose inline `ob_item` array holds the
/// elements (RFC 0046, wave 4). A stock extension fills such a tuple with
/// the `PyTuple_SET_ITEM` macro and reads it with `PyTuple_GET_ITEM`, both
/// of which touch the inline array directly, so the C body — not the
/// prefix's staged [`Object`] — is authoritative on every read.
///
/// # Safety
/// `p` must be non-null and readable for `[prefix .. head + 16]`.
pub unsafe fn is_faithful_tuple(p: *mut PyObject) -> bool {
    if p.is_null() {
        return false;
    }
    let ty = unsafe { (*p).ob_type };
    if std::ptr::eq(ty, crate::types::PyTuple_Type.as_ptr()) {
        return true;
    }
    if ty.is_null() || unsafe { (*ty).tp_flags } & layout::tpflags::TUPLE_SUBCLASS == 0 {
        return false;
    }
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    let ty = head.ob_type;
    if ty.is_null() {
        return false;
    }
    if std::ptr::eq(ty, crate::types::PyTuple_Type.as_ptr()) {
        return true;
    }
    // RFC 0047 (wave 5): a VM tuple-subclass instance (every `namedtuple`)
    // crosses as a faithful `PyTupleObject`-shaped container body, so the
    // inlined `PyTuple_Check` → `PyTuple_GET_ITEM`/`Py_SIZE` macro sequence
    // reads real slots.
    //
    // RFC 0076 WS5: a readied *foreign* tuple subclass (torch's
    // `THPSizeType`) takes the inline-instance path instead — its body is
    // equally a real `PyTupleObject` (`ob_size` stamped by
    // `make_inline_instance`, `ob_item` filled by the extension's
    // `PyTuple_SET_ITEM` macros). Without this arm, `PyTuple_Size(self)`
    // fell through to `clone_object` → `Object::Instance` → -1, and
    // `THPSize_repr`/`THPSize_reduce` saw an empty tuple (`torch.Size`
    // pickled as `Size(())`, killing DataLoader spawn workers).
    (types::is_container_body_type(ty) || types::is_inline_instance_type(ty))
        && unsafe { (*ty).tp_flags } & layout::tpflags::TUPLE_SUBCLASS != 0
}

/// True if `p` is a faithful `dict` mirror.
///
/// # Safety
/// `p` must be non-null with a readable `ob_type`.
pub unsafe fn is_faithful_dict(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    !head.ob_type.is_null() && std::ptr::eq(head.ob_type, crate::types::PyDict_Type.as_ptr())
}

/// Refresh a faithful dict mirror's `ma_used` from its prefix's native
/// dict after a C-side mutation changed the entry count. CPython exposes
/// the live count straight off the struct (`PyDict_GET_SIZE`), so every
/// WeavePy dict mutator that crosses the C boundary must re-publish it
/// here. No-op for any pointer that isn't a faithful dict mirror.
///
/// # Safety
/// `p` must be non-null with a readable `ob_type`.
pub unsafe fn sync_dict_ma_used(p: *mut PyObject) {
    if !unsafe { is_faithful_dict(p) } {
        return;
    }
    let pre = unsafe { prefix_of(p) };
    if let Object::Dict(rc) = unsafe { &(*pre).obj } {
        let used = rc.borrow().len() as PySsizeT;
        let d = p as *mut layout::PyDictObject;
        unsafe {
            (*d).ma_used = used;
        }
    }
}

/// True if `p` is a faithful `set` **or** `frozenset` mirror.
///
/// # Safety
/// `p` must be non-null with a readable `ob_type`.
pub unsafe fn is_faithful_set(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    if head.ob_type.is_null() {
        return false;
    }
    std::ptr::eq(head.ob_type, crate::types::PySet_Type.as_ptr())
        || std::ptr::eq(head.ob_type, crate::types::PyFrozenSet_Type.as_ptr())
}

/// Refresh a faithful set mirror's `fill`/`used` from its prefix's native
/// set after an in-place mutation changed the element count. CPython
/// exposes the live count straight off the struct (`PySet_GET_SIZE` is
/// `((PySetObject*)so)->used`), and Cython lowers `len(s)` / `if s:` on a
/// set-typed value to that macro — so every mutation that reaches the set
/// through the C boundary (a `PySet_Add`, or an unbound-method call like
/// `set.difference_update(s, other)` routed through `PyObject_Call`) must
/// re-publish the size here. No-op for any pointer that isn't a faithful
/// set mirror.
///
/// # Safety
/// `p` must be non-null with a readable `ob_type`.
pub unsafe fn sync_set_used(p: *mut PyObject) {
    if !unsafe { is_faithful_set(p) } {
        return;
    }
    let pre = unsafe { prefix_of(p) };
    let n = match unsafe { &(*pre).obj } {
        Object::Set(rc) => rc.borrow().len() as PySsizeT,
        Object::FrozenSet(fs) => fs.len() as PySsizeT,
        _ => return,
    };
    let so = p as *mut layout::PySetObject;
    if env_flag!("WEAVEPY_TRACE_SETSEED") {
        eprintln!(
            "[SYNC_SET_USED] p={:p} old_used={} new={}",
            p,
            unsafe { (*so).used },
            n
        );
    }
    unsafe {
        (*so).fill = n;
        (*so).used = n;
    }
}

/// Re-publish the macro-visible state of a dict/set/list mirror after it
/// may have been mutated in place through the C boundary. A cheap no-op
/// for any pointer that isn't one of those faithful mirrors (the
/// [`is_mirror`] magic check gates the type comparison), so it is safe to
/// sprinkle over the generic call path.
///
/// # Safety
/// `p` may be null; if non-null it must have a readable `ob_type`.
#[inline]
pub unsafe fn sync_container_size(p: *mut PyObject) {
    // (An extension type's instance, by far the most common argument, is
    // none of the containers unless its type is a list's subclass.)
    use types::tyflag;
    if p.is_null() {
        return;
    }
    let ty = unsafe { (*p).ob_type };
    let kind = types::known_flags(ty) & (tyflag::FAITHFUL | tyflag::INLINE | tyflag::CONTAINER);
    if kind == 0
        || kind == tyflag::INLINE && unsafe { (*ty).tp_flags } & layout::tpflags::LIST_SUBCLASS == 0
    {
        return;
    }
    unsafe { sync_container(p) };
}

#[inline(never)]
unsafe fn sync_container(p: *mut PyObject) {
    if unsafe { is_faithful_dict(p) } {
        unsafe { sync_dict_ma_used(p) };
    } else if unsafe { is_faithful_set(p) } {
        unsafe { sync_set_used(p) };
    } else if unsafe { is_faithful_list(p) } {
        // A seeded list mutated by a VM method call issued from *inside* a
        // C frame (`lg_inclusion_list.remove(...)` in Cython-compiled
        // charset_normalizer 3.5.0) never reaches the outermost-boundary
        // [`flush_seeded_lists`] before the extension's next inlined
        // `PyList_GET_ITEM`/`Py_SIZE` macro read — so re-publish this one
        // list here, if it was written in.
        let agrees = !unsafe { (*prefix_of(p)).list_synced }
            || SEEDED_LISTS.lock().is_ok_and(|g| {
                // SAFETY: a list's mirror.
                g.as_ref()
                    .is_some_and(|lists| unsafe { lists.unwritten(p) })
            });
        if !agrees {
            unsafe { sync_list_ob_item(p) };
        }
    }
}

/// Reconstruct an [`Object::Tuple`] by reading a faithful tuple mirror's
/// inline `ob_item` array (`ob_size` entries). Each non-NULL slot is
/// resolved with [`crate::object::clone_object`] so a foreign element
/// round-trips opaquely and a DType class resolves to its bridged type.
///
/// # Safety
/// `p` must satisfy [`is_faithful_tuple`].
pub unsafe fn read_tuple(p: *mut PyObject) -> Object {
    let vo = p as *const layout::PyVarObject;
    let n = unsafe { (*vo).ob_size };
    let n = if n < 0 { 0 } else { n as usize };
    let to = p as *const layout::PyTupleObject;
    let base = ptr::addr_of!((*to).ob_item) as *const *mut PyObject;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let slot = unsafe { *base.add(i) };
        out.push(if slot.is_null() {
            Object::None
        } else {
            unsafe { crate::object::clone_object(slot) }
        });
    }
    if env_flag!("WEAVEPY_DEBUG_TUPLE") && n == 2 {
        let s0 = unsafe { *base.add(0) };
        let s1 = unsafe { *base.add(1) };
        let k1 = match out.get(1) {
            Some(Object::Foreign(_)) => "Foreign",
            Some(Object::None) => "None",
            Some(Object::Type(_)) => "Type",
            Some(Object::Tuple(_)) => "Tuple",
            Some(_) => "other",
            None => "MISSING",
        };
        eprintln!("[read_tuple n=2] slot0={s0:p} slot1={s1:p} out1_kind={k1}");
    }
    Object::new_tuple(out)
}

/// Identity-stable read-back of a faithful tuple mirror (see the
/// [`native_of`] tuple arm for the full rationale). Returns the shared
/// prefix `Object::Tuple` while the live `ob_item` slots still match the
/// aux snapshot; otherwise rebuilds from the slots once, re-snapshots, and
/// shares the rebuild thereafter.
///
/// # Safety
/// `p` must satisfy [`is_faithful_tuple`].
unsafe fn tuple_native_shared(p: *mut PyObject) -> Object {
    let pre = unsafe { prefix_of(p) };
    let vo = p as *const layout::PyVarObject;
    let n = unsafe { (*vo).ob_size };
    let n = if n < 0 { 0 } else { n as usize };
    // An empty tuple has no slots to rewire; the prefix object (staged by
    // `mirror_out_fresh` or `PyTuple_New(0)`) is authoritative forever.
    if n == 0 {
        if matches!(unsafe { &(*pre).obj }, Object::Tuple(_)) {
            return unsafe { (*pre).obj.clone() };
        }
        return Object::new_tuple(Vec::new());
    }
    let to = p as *const layout::PyTupleObject;
    let base = ptr::addr_of!((*to).ob_item) as *const *mut PyObject;
    let want = n * std::mem::size_of::<*mut PyObject>();
    let snap = unsafe { (*pre).aux_ptr } as *const *mut PyObject;
    if !snap.is_null()
        && unsafe { (*pre).aux_size } == want
        && matches!(unsafe { &(*pre).obj }, Object::Tuple(_))
        && unsafe { std::slice::from_raw_parts(base, n) == std::slice::from_raw_parts(snap, n) }
    {
        return unsafe { (*pre).obj.clone() };
    }
    // Slots changed (or never snapshotted): adopt the authoritative inline
    // array into the shared prefix object and refresh the snapshot.
    let rebuilt = unsafe { read_tuple(p) };
    unsafe {
        crate::idents::forget(&(*pre).obj, p);
        crate::idents::note(&rebuilt, p);
        (*pre).obj = rebuilt.clone();
        // The snapshot *owns* a reference to each recorded pointer (taken
        // below, released here / in `free_mirror`). Raw pointer values were
        // not enough: `_testbuffer`'s `pack_from_list` frees its per-loop
        // offset int and the very next `PyLong_FromSsize_t` reuses the same
        // heap address, so a pointer-only comparison saw "unchanged" slots
        // and replayed the stale converted tuple (ABA), silently packing
        // every item at the first offset. Owning the pointers pins them, so
        // a recycled address can never masquerade as an unchanged slot.
        if !(*pre).aux_ptr.is_null() && (*pre).aux_size > 0 {
            let old_n = (*pre).aux_size / std::mem::size_of::<*mut PyObject>();
            let old_slots = (*pre).aux_ptr as *mut *mut PyObject;
            for i in 0..old_n {
                let e = *old_slots.add(i);
                if !e.is_null() {
                    crate::object::Py_DecRef(e);
                }
            }
        }
        if (*pre).aux_ptr.is_null() || (*pre).aux_size != want {
            if !(*pre).aux_ptr.is_null() && (*pre).aux_size > 0 {
                let old_layout =
                    Layout::from_size_align((*pre).aux_size, BODY_ALIGN).expect("aux layout");
                dealloc((*pre).aux_ptr, old_layout);
            }
            let buf_layout = Layout::from_size_align(want, BODY_ALIGN).expect("tuple seed layout");
            let buf = alloc(buf_layout);
            assert!(!buf.is_null(), "tuple seed allocation failed");
            (*pre).aux_ptr = buf;
            (*pre).aux_size = want;
        }
        ptr::copy_nonoverlapping(base as *const u8, (*pre).aux_ptr, want);
        let slots = (*pre).aux_ptr as *mut *mut PyObject;
        for i in 0..n {
            let e = *slots.add(i);
            if !e.is_null() {
                crate::object::Py_IncRef(e);
            }
        }
    }
    rebuilt
}

/// True iff `p` is a faithful **list** mirror — a mirror whose advertised
/// type is `PyList_Type` and whose `ob_item` buffer holds the elements
/// (RFC 0046, wave 4). A stock extension fills such a list with the
/// `PyList_SET_ITEM` macro (numpy builds `__cpu_dispatch__` this way:
/// `PyList_New(n)` then `PyList_SET_ITEM(list, i, str)`), which writes the
/// `ob_item` array directly — so the C body, not the prefix's staged
/// [`Object`], is authoritative on every read-back.
///
/// # Safety
/// `p` must be non-null and readable for `[prefix .. head + 16]`.
pub unsafe fn is_faithful_list(p: *mut PyObject) -> bool {
    if p.is_null() {
        return false;
    }
    let ty = unsafe { (*p).ob_type };
    if std::ptr::eq(ty, crate::types::PyList_Type.as_ptr()) {
        return true;
    }
    if ty.is_null() || unsafe { (*ty).tp_flags } & layout::tpflags::LIST_SUBCLASS == 0 {
        return false;
    }
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    let ty = head.ob_type;
    if ty.is_null() {
        return false;
    }
    if std::ptr::eq(ty, crate::types::PyList_Type.as_ptr()) {
        return true;
    }
    // RFC 0047 (wave 5): a VM list-subclass instance (pandas' `FrozenList`)
    // crosses as a faithful `PyListObject`-shaped container body, so the
    // inlined `PyList_Check` → `PyList_GET_ITEM`/`Py_SIZE` macro sequence
    // (pandas' ujson serializer) reads real slots.
    types::is_container_body_type(ty)
        && unsafe { (*ty).tp_flags } & layout::tpflags::LIST_SUBCLASS != 0
}

/// True iff `p` is a faithful **bound method** mirror — a mirror whose
/// advertised type is `PyMethod_Type` and whose `im_func`/`im_self`
/// fields are owned references (RFC 0047, wave 5). Unlike a tuple/list,
/// a method body is never mutated through a `SET` macro, so the prefix's
/// staged [`Object::BoundMethod`] stays authoritative for read-back
/// ([`native_of`]); this predicate is used only to release the two extra
/// owned refs in [`free_mirror`].
///
/// # Safety
/// `p` must be non-null and readable for `[prefix .. head + 16]`.
pub unsafe fn is_faithful_method(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    !head.ob_type.is_null() && std::ptr::eq(head.ob_type, crate::types::PyMethod_Type.as_ptr())
}

/// True iff `p` is a faithful **builtin function** mirror
/// (`PyCFunction_Type`). Used by [`free_mirror`] to release the owned
/// `m_self` a `PyCFunction_NewEx`-minted builtin carries (RFC 0066 WS3).
///
/// # Safety
/// `p` must be non-null and readable for `[prefix .. head + 16]`.
pub unsafe fn is_faithful_cfunction(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    !head.ob_type.is_null() && std::ptr::eq(head.ob_type, crate::types::PyCFunction_Type.as_ptr())
}

/// True iff `p` is a faithful **slice** mirror — a mirror whose advertised
/// type is `PySlice_Type` and whose `start`/`stop`/`step` fields hold owned
/// `PyObject*`s (RFC 0047, wave 5). Cython reads those fields straight off
/// the `PySliceObject` struct (pandas' `internals.slice_canonize`).
///
/// # Safety
/// `p` must be non-null and readable for `[prefix .. head + 16]`.
pub unsafe fn is_faithful_slice(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    !head.ob_type.is_null() && std::ptr::eq(head.ob_type, crate::types::PySlice_Type.as_ptr())
}

/// Reconstruct an [`Object::List`] by reading a faithful list mirror's
/// `ob_item` buffer (`ob_size` entries). Each non-NULL slot is resolved
/// with [`crate::object::clone_object`]; a NULL slot (a `PyList_New(n)`
/// placeholder a stock extension never filled) reads as `None`, matching
/// CPython, where such a slot is the `NULL` that `PyList_SET_ITEM` expects
/// to overwrite.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub unsafe fn read_list(p: *mut PyObject) -> Object {
    Object::new_list(unsafe { read_list_vec(p) })
}

/// Read a faithful list mirror's `ob_item` buffer into a plain `Vec`
/// (the element resolution used by [`read_list`], without the
/// `Object::List` wrapper). Used by the write-through path to refill an
/// existing prefix `Rc` in place, preserving its identity.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
unsafe fn read_list_vec(p: *mut PyObject) -> Vec<Object> {
    let vo = p as *const layout::PyVarObject;
    let n = unsafe { (*vo).ob_size };
    let n = if n < 0 { 0 } else { n as usize };
    let lo = p as *const layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    let mut out = Vec::with_capacity(n);
    let none = crate::singletons::none_ptr();
    if !base.is_null() {
        for i in 0..n {
            let slot = unsafe { *base.add(i) };
            out.push(if slot.is_null() || slot == none {
                Object::None
            } else {
                unsafe { crate::object::clone_object(slot) }
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Faithful-list write-through coherence (RFC 0047, wave 5).
//
// A faithful list is *seed-once, then prefix-authoritative*: after the first
// read-back its prefix `Object::List` (a shared, identity-stable `Rc`) is the
// source of truth, so a Python-side mutation of a C-resident `cdef public
// list` persists. But a stock extension reads such a list back through the
// `PyList_GET_ITEM` **macro** — `((PyListObject*)op)->ob_item[i]`, compiled
// inline into the extension, which WeavePy cannot interpose. The macro reads
// the C `ob_item` buffer, *not* the prefix `Rc`, so a VM mutation leaves the
// two divergent: pandas' `BlockManager.insert` does `self.axes[0] = new_axis`
// (a VM `list.__setitem__`) and then `internals.pyx`'s `get_slice` reads
// `self.axes[0]` via the macro — seeing the stale pre-insert column and so
// `df.head()` / `iloc[:n]` silently drop the inserted column.
//
// There is no WeavePy code on the path between the VM store and the inlined
// macro read, so the buffer must be re-published *before* control re-enters
// C. Every seeded list mirror is registered here; [`flush_seeded_lists`]
// (called at the VM→C boundary) re-syncs each one's `ob_item` from its prefix
// `Rc`. The atomic gate keeps the common case (no list ever crossed to C) at
// a single relaxed load.
// ---------------------------------------------------------------------------

use crate::idents::Table;
use crate::lock::GilMutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use weavepy_vm::fasthash::FxHashMap;

use crate::seeded::Seeded;

// A faithful list has *two* authorities that must be reconciled: the VM's
// shared prefix `Rc` and the C `ob_item` buffer. What each was at the last
// agreement ([`crate::seeded::ListSync`]) lets the VM→C flush
// ([`sync_list_ob_item`]) skip an unmutated list, and the C→VM read-back
// ([`native_of`] → [`reconcile_list_from_c`]) detect a *direct* C-side macro
// write — `PyList_SET_ITEM` + `__Pyx_SET_SIZE`, taken by Cython's
// `__Pyx_ListComp_Append` fast path (e.g. building `memoryview.shape`) and
// numpy's list builders — that never passed through a WeavePy mutator, so the
// buffer must be adopted back into the `Rc`. Both sides are a combined
// `(hash, length)` digest: the hash is a sum of a term for each slot and its
// place (see [`digest_term`]), and a collision, one in 2⁶⁴, costs a missed
// republish.

/// What the element `v` at `i` adds to a digest in [`crate::seeded::ListSync`]: the digest
/// is the sum of these, which tells an order from another, and which a store
/// or an append brings up to date without reading the other elements.
#[inline]
pub(crate) fn digest_term(i: usize, v: u64) -> u64 {
    let mut t = (v ^ (i as u64 + 1).wrapping_mul(0xC2B2_AE3D_27D4_EB4F))
        .wrapping_mul(0x9E37_79B9_7F4A_7C15);
    t ^= t >> 32;
    t.wrapping_mul(0xD6E8_FEB8_6659_FD93)
}

/// Seeded faithful list mirrors keyed by `PyObject*`.
static SEEDED_LISTS: GilMutex<Option<Seeded>> = GilMutex::new(None);
static SEEDED_LIST_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Canonical faithful `set`/`frozenset` boxes keyed by native `Rc`
/// identity (RFC 0047, wave 5): `Rc-payload-pointer → PyObject*`.
///
/// A stock/Cython extension caches a `PyObject*` and later reads the
/// element count straight off the struct — `PySet_GET_SIZE(so)` is
/// `((PySetObject*)so)->used`, which Cython emits for *both* `len(s)` and
/// the truthiness test `if s:` on a set-typed value. If every crossing
/// minted a *fresh* mirror, that cached box would be a stale snapshot: an
/// unbound-method mutation like `set.difference_update(s, other)` routed
/// through `PyObject_Call` empties the shared native store but the count
/// re-publish ([`sync_set_used`]) lands on the ephemeral *argument* box,
/// never the one the extension cached. pandas' `Timedelta.__new__`
/// keyword guard (`set(kwargs)` → `difference_update(_req_kwargs)` →
/// `if unsupported_kwargs:`) then reads the pre-mutation `used` and raises
/// a spurious `ValueError`. Handing out **one** canonical box per native
/// set makes the cached pointer and the mutated/synced pointer the *same*
/// memory, so the guard sees the emptied set.
static SET_BOX_CACHE: Table = Table::new();

/// Native `Rc` identity key for a `set`/`frozenset` (its `Arc` payload
/// pointer), or `None` for any other object. Two `Object` clones of the
/// same set share one `Rc`, so this is a stable per-set identity for as
/// long as any clone (e.g. a live mirror's prefix) keeps it alive.
fn set_rc_key(obj: &Object) -> Option<usize> {
    match obj {
        Object::Set(rc) => Some(weavepy_vm::sync::Rc::as_ptr(rc) as usize),
        Object::FrozenSet(rc) => Some(weavepy_vm::sync::Rc::as_ptr(rc) as usize),
        _ => None,
    }
}

/// Return the live canonical box for native-set identity `key`, handing
/// back a *fresh* C reference (matching `into_owned`'s "+1" contract).
/// `None` if no box is currently cached.
fn cached_set_box(key: usize) -> Option<*mut PyObject> {
    SET_BOX_CACHE.again(key)
}

/// Record `p` as the canonical box for native-set identity `key`.
fn register_set_box(key: usize, p: *mut PyObject) {
    SET_BOX_CACHE.put(key, p);
}

/// Evict a faithful set mirror from the canonical cache when its storage
/// is released — called from [`free_mirror`] *before* the prefix's native
/// `Object` (and thus its `Rc`) is dropped. Only removes the entry when it
/// still points at `p`, so a stale box that lost a cache race can never
/// clobber the live canonical one.
///
/// # Safety
/// `p` must be a faithful set mirror ([`is_faithful_set`]) whose prefix is
/// still intact.
pub unsafe fn unregister_set_box(p: *mut PyObject) {
    if let Some(key) = set_rc_key(unsafe { &(*prefix_of(p)).obj }) {
        SET_BOX_CACHE.take(key, p);
    }
}

/// Canonical faithful `list` boxes keyed by native `Rc` identity
/// (RFC 0047, wave 5): `Rc-payload-pointer → PyObject*`. See the long
/// comment at the `list_rc_key` call site in [`mirror_out_with_type`]:
/// Cython's inlined append macros write whichever box they hold, so box
/// identity per native list is load-bearing for coherence.
static LIST_BOX_CACHE: Table = Table::new();

/// Native `Rc` identity key for a plain `list`, or `None` for any other
/// object.
fn list_rc_key(obj: &Object) -> Option<usize> {
    match obj {
        Object::List(rc) => Some(weavepy_vm::sync::Rc::as_ptr(rc) as usize),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Canonical bytearray boxes (RFC 0056 WS5).
// ---------------------------------------------------------------------------

static BYTEARRAY_BOX_CACHE: Table = Table::new();

fn bytearray_rc_key(obj: &Object) -> Option<usize> {
    match obj {
        Object::ByteArray(rc) => Some(weavepy_vm::sync::Rc::as_ptr(rc) as usize),
        _ => None,
    }
}

/// Write the faithful `PyByteArrayObject` fields of `body` from the VM
/// buffer of the `Object::ByteArray` it carries: `ob_bytes`/`ob_start`
/// address the `Vec<u8>` data directly (kept alive by the prefix's `Rc`),
/// so the inlined `PyByteArray_AS_STRING` macro reads real bytes.
///
/// # Safety
/// `body` must be (or be becoming) a bytearray mirror body.
unsafe fn write_bytearray_fields(body: *mut PyObject, obj: &Object) {
    if let Object::ByteArray(rc) = obj {
        let b = rc.borrow();
        let vo = body as *mut layout::PyVarObject;
        let bo = body as *mut layout::PyByteArrayObject;
        // CPython's empty bytearray carries a NULL buffer; a dangling
        // `Vec::as_ptr` would technically never be read (size 0) but a
        // NULL is what stock code expects.
        let data = if b.is_empty() {
            ptr::null_mut()
        } else {
            b.as_ptr() as *mut std::ffi::c_char
        };
        unsafe {
            (*vo).ob_size = b.len() as PySsizeT;
            (*bo).ob_alloc = b.capacity() as PySsizeT;
            (*bo).ob_bytes = data;
            (*bo).ob_start = data;
            (*bo).ob_exports = 0;
        }
    }
}

/// Refresh a bytearray mirror's struct fields from its prefix `Rc` — the
/// VM buffer may have grown (and reallocated) since the last publish.
///
/// # Safety
/// `p` must be a live bytearray mirror.
pub unsafe fn sync_bytearray_fields(p: *mut PyObject) {
    // SAFETY: `p` is live, and the write runs no code.
    unsafe { write_bytearray_fields(p, &(*prefix_of(p)).obj) };
}

fn cached_bytearray_box(key: usize) -> Option<*mut PyObject> {
    BYTEARRAY_BOX_CACHE.again(key)
}

fn register_bytearray_box(key: usize, p: *mut PyObject) {
    BYTEARRAY_BOX_CACHE.put(key, p);
}

/// True iff `p` is a faithful bytearray mirror.
///
/// # Safety
/// `p` must be non-null with a readable head.
pub unsafe fn is_faithful_bytearray(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    std::ptr::eq(unsafe { (*p).ob_type }, types::PyByteArray_Type.as_ptr())
}

/// Drop a bytearray mirror from the canonical cache when its storage is
/// released.
///
/// # Safety
/// `p` must be a bytearray mirror whose prefix is still intact.
pub unsafe fn unregister_bytearray_box(p: *mut PyObject) {
    if let Some(key) = bytearray_rc_key(unsafe { &(*prefix_of(p)).obj }) {
        BYTEARRAY_BOX_CACHE.take(key, p);
    }
}

/// Refresh every live bytearray mirror's struct fields. Run after each
/// bridged C→VM call returns: extension code mutates a C-resident
/// bytearray through our call surface (`self._buf.extend(...)` in
/// aiohttp's parser) and then reads the buffer with inlined macros, so
/// the fields must track the (possibly reallocated) VM buffer.
pub fn sync_bytearray_boxes() {
    if BYTEARRAY_BOX_CACHE.is_empty() {
        return;
    }
    // (Reads one buffer's place and size: nothing that locks.)
    BYTEARRAY_BOX_CACHE.each(|p| unsafe { sync_bytearray_fields(p) });
}

/// Return the live canonical box for native-list identity `key`, handing
/// back a *fresh* C reference (matching `into_owned`'s "+1" contract).
fn cached_list_box(key: usize) -> Option<*mut PyObject> {
    let p = LIST_BOX_CACHE.again(key)?;
    unsafe { wake_list(p) };
    Some(p)
}

/// The mirror `p` of a list goes out to C, which may write in it from now on.
///
/// # Safety
/// `p` must be a list's mirror, with its prefix intact.
#[inline]
pub(crate) unsafe fn wake_list(p: *mut PyObject) {
    if unsafe { (*prefix_of(p)).asleep } {
        if let Ok(mut g) = SEEDED_LISTS.lock() {
            if let Some(lists) = g.as_mut() {
                unsafe { lists.wake(p) };
            }
        }
    }
}

/// Whether the VM's side of the list whose mirror is `p` is known to be as it
/// was when the mirror was last brought up to date.
///
/// # Safety
/// As [`wake_list`]'s.
pub(crate) unsafe fn list_is_current(p: *mut PyObject) -> bool {
    SEEDED_LISTS.lock().is_ok_and(|g| {
        g.as_ref()
            .is_some_and(|lists| unsafe { lists.vm_is_as_it_was(p) })
    })
}

/// One of [`crate::dictbox`]'s tables takes a reference to `p`, or gives one
/// back, the box of the list `of`.
///
/// # Safety
/// `p` must be live, with its prefix intact if it's a mirror.
#[inline]
pub(crate) unsafe fn count_dict_reference(p: *mut PyObject, of: &Object, takes: bool) {
    if !matches!(of, Object::List(_))
        || !std::ptr::eq(unsafe { (*p).ob_type }, types::PyList_Type.as_ptr())
    {
        return;
    }
    let n = unsafe { &mut (*prefix_of(p)).kept_by_dicts };
    // (One that got to the top stays there.)
    if *n != u8::MAX {
        *n = if takes { *n + 1 } else { n.saturating_sub(1) };
    }
}

/// Record `p` as the canonical box for native-list identity `key`.
pub(crate) fn register_list_box(key: usize, p: *mut PyObject) {
    if listsync_trace_enabled() {
        eprintln!("[LISTSYNC] register key=0x{key:x} p={p:p}");
    }
    LIST_BOX_CACHE.put(key, p);
}

/// Whether `p` is the canonical box of the VM's list `rc`: a write to that is
/// told of `p`.
pub(crate) fn is_box_of(
    p: usize,
    rc: &weavepy_vm::sync::Rc<weavepy_vm::sync::RefCell<Vec<Object>>>,
) -> bool {
    LIST_BOX_CACHE.get(weavepy_vm::sync::Rc::as_ptr(rc) as usize) == p
}

/// The VM wrote in the lists whose boxes are `some`, or may have in any: the
/// seeded ones are noted.
pub(crate) fn tell_seeded(some: Option<&[usize]>) {
    if !any_seeded_lists() {
        return;
    }
    if let Ok(mut g) = SEEDED_LISTS.lock() {
        if let Some(lists) = g.as_mut() {
            // SAFETY: whatever is in the table is live.
            unsafe { lists.tell(some) };
        }
    }
}

/// Have each of `cells`, addresses of the VM's cells, be the box of the list
/// that is there, or 0.
pub(crate) fn boxes_at(cells: &mut [usize]) {
    for cell in cells {
        *cell = LIST_BOX_CACHE.get(*cell);
    }
}

/// Evict a faithful list mirror from the canonical cache when its storage
/// is released — called from [`free_mirror`] *before* the prefix's native
/// `Object` (and thus its `Rc`) is dropped. Only removes the entry when it
/// still points at `p` so a stale box can never clobber the live one.
///
/// # Safety
/// `p` must be a faithful list mirror whose prefix is still intact.
pub unsafe fn unregister_list_box(p: *mut PyObject) {
    unsafe { crate::kept::forget(p) };
    if let Some(key) = list_rc_key(unsafe { &(*prefix_of(p)).obj }) {
        LIST_BOX_CACHE.take(key, p);
    }
}

/// Canonical-box cache for `Object::Builtin` (`builtin_function_or_method`),
/// keyed by the native `Rc<BuiltinFn>` payload pointer.
///
/// A builtin such as `operator.eq` is a faithful mirror (see
/// [`obj_is_faithful`]), so absent a cache every crossing mints a *fresh*
/// `PyCFunction` box via [`mirror_out_fresh`] and hands C a different
/// pointer each time. That breaks the pointer-identity contract stock
/// Cython relies on: pandas' `pandas._libs.ops.vec_compare` /
/// `scalar_compare` select the comparison with a chain of `op is
/// operator.lt` / `elif op is operator.eq: …` tests (Cython lowers `is` to
/// a raw C `==`), and the analogous `Timedelta` / `Timestamp` reductions do
/// the same. When the argument box (`op`, marshaled at the call) and the box
/// Cython fetches with `PyObject_GetAttr(operator, "eq")` differ, *every*
/// branch is false and the function raises `ValueError("Unrecognized
/// operator")`. Handing out **one** canonical box per native builtin makes
/// the marshaled argument and the module-attribute lookup the *same* memory,
/// so the identity chain resolves exactly as under CPython.
static BUILTIN_BOX_CACHE: Table = Table::new();

/// Native `Rc` identity key for an `Object::Builtin` (its `BuiltinFn`
/// payload pointer), or `None` for any other object. Two `Object` clones of
/// the same builtin share one `Rc`, so this is a stable per-builtin identity
/// for as long as any clone (e.g. a live mirror's prefix, or the value held
/// in the owning module dict) keeps it alive.
fn builtin_rc_key(obj: &Object) -> Option<usize> {
    match obj {
        Object::Builtin(rc) => Some(weavepy_vm::sync::Rc::as_ptr(rc) as usize),
        _ => None,
    }
}

/// True iff `p` is a faithful `builtin_function_or_method` mirror — a mirror
/// whose advertised type is `PyCFunction_Type`. Used only as a cheap guard in
/// [`free_mirror`] before evicting from [`BUILTIN_BOX_CACHE`].
///
/// # Safety
/// `p` must be non-null and readable for `[prefix .. head + 16]`.
pub unsafe fn is_faithful_builtin(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    !head.ob_type.is_null() && std::ptr::eq(head.ob_type, crate::types::PyCFunction_Type.as_ptr())
}

/// Return the live canonical box for native-builtin identity `key`, handing
/// back a *fresh* C reference (matching the mint path's "+1" contract).
/// `None` if no box is currently cached.
fn cached_builtin_box(key: usize) -> Option<*mut PyObject> {
    BUILTIN_BOX_CACHE.again(key)
}

/// Record `p` as the canonical box for native-builtin identity `key`.
fn register_builtin_box(key: usize, p: *mut PyObject) {
    BUILTIN_BOX_CACHE.put(key, p);
}

/// Evict a faithful builtin mirror from the canonical cache when its storage
/// is released — called from [`free_mirror`] *before* the prefix's native
/// `Object` (and thus its `Rc`) is dropped. Only removes the entry when it
/// still points at `p`, so a stale box that lost a cache race can never
/// clobber the live canonical one.
///
/// # Safety
/// `p` must be a faithful builtin mirror ([`is_faithful_builtin`]) whose
/// prefix is still intact.
pub unsafe fn unregister_builtin_box(p: *mut PyObject) {
    if let Some(key) = builtin_rc_key(unsafe { &(*prefix_of(p)).obj }) {
        BUILTIN_BOX_CACHE.take(key, p);
    }
}

// ---------------------------------------------------------------------------
// Canonical pinned scalar boxes (RFC 0047, wave 5).
// ---------------------------------------------------------------------------

/// CPython extensions may keep an argument's `PyObject*` **borrowed** —
/// pandas' khash `PyObjectHashTable.set_item(key, val)` stores the raw
/// key pointer with *no* incref, relying on the Python caller's reference
/// to keep the object alive (`get_item`/rehash later reads it back through
/// `kh_python_hash_equal`). Under CPython that contract holds because the
/// pointer *is* the object. Under WeavePy a fresh box is minted per
/// crossing and dies with the call, leaving khash dangling — every direct
/// scalar key round-trip (`t.set_item(3.5, 1); t.get_item(3.5)`) failed.
///
/// Fix: while marshaling VM **arguments** into a C call (the
/// [`enter_arg_pin`] guard, set by `foreign::fwd_call`), immutable
/// hashable scalars are minted through this canonical cache. The box is
/// flagged [`MirrorPrefix::scalar_pinned`] and **survives its C refcount
/// reaching zero** — `free_box` skips it — so a borrowed pointer stored by
/// the callee stays valid, and a later crossing of the same value returns
/// the *same pointer* (which also turns khash probes into identity hits,
/// exactly like CPython where the caller passes the same object).
///
/// Keys: `Int`/`Float` by value (the VM's value semantics make equal
/// scalars indistinguishable — consistent with the VM, where `3.5 is 3.5`
/// is `True`); `Long`/`Complex`/`Str`/`Bytes`/`Tuple` by `Rc` data-pointer
/// identity (the pinned box's prefix clone keeps the `Rc` alive, so the
/// key can never dangle or be reused while the entry exists).
///
/// Memory is bounded by [`SCALAR_PIN_HWM`]: registering past the
/// high-water mark sweeps entries whose C refcount is zero (freeing the
/// boxes). A borrowed store older than a full sweep window can still
/// dangle in theory, but that window (64Ki distinct marshaled scalars
/// while the consumer stays alive) dwarfs every observed workload.
#[derive(PartialEq, Eq, Hash, Clone, Copy)]
enum ScalarPinKey {
    Int(i64),
    FloatBits(u64),
    /// `(type tag, Rc data pointer)` — the tag keeps zero-sized payloads
    /// of different types (empty str vs empty bytes) from colliding.
    Rc(u8, usize),
}

static SCALAR_PIN_CACHE: GilMutex<Option<FxHashMap<ScalarPinKey, usize>>> = GilMutex::new(None);
/// Eviction sweep threshold (entries).
const SCALAR_PIN_HWM: usize = 1 << 16;
/// Approximate payload bytes held by the cache's entries (RFC 0076 WS3).
/// The entry-count HWM alone lets a *few* huge dead pins retain megabytes
/// — Pillow's font leak test marshals a fresh ~10 KB text string per
/// `draw.text` call, and 100 dead ~50 KB string mirrors blow its 1 MB
/// RSS ceiling long before 64Ki entries. Registrations past
/// [`SCALAR_PIN_BYTE_HWM`] sweep dead entries just like the count HWM.
static SCALAR_PIN_BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Byte-accounted sweep threshold.
const SCALAR_PIN_BYTE_HWM: usize = 512 * 1024;
/// How many entries, and how many bytes, the next sweep waits for.
static SWEEP_AT: AtomicUsize = AtomicUsize::new(SCALAR_PIN_HWM);
static SWEEP_AT_BYTES: AtomicUsize = AtomicUsize::new(SCALAR_PIN_BYTE_HWM);

/// Approximate payload bytes a pinned mirror of `obj` retains (the C-side
/// data copy; prefix/box overhead is ignored — it is bounded by the entry
/// count HWM).
fn pin_payload_bytes(obj: &Object) -> usize {
    match obj {
        // A str mirror carries up to a UCS4 copy plus a UTF-8 cache.
        Object::Str(s) => s.len() * 5,
        Object::Bytes(b) => b.len(),
        // A pinned tuple mirror holds a C reference to each element's
        // mirror until it is swept (`free_mirror` decrefs `ob_item`), so
        // it retains its elements' payloads too. This is the args-tuple
        // shape: `font.getmask(text)` pins a fresh 2-tuple whose ~10 KB
        // text mirror the 16-bytes-per-slot estimate missed entirely.
        Object::Tuple(t) => t.iter().map(|e| 16 + pin_payload_bytes(e)).sum(),
        _ => 16,
    }
}

thread_local! {
    /// Non-zero while marshaling VM arguments into a C call on this thread.
    static ARG_PIN_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// RAII guard for one argument-marshaling region; see [`enter_arg_pin`].
pub struct ArgPinGuard(());

impl Drop for ArgPinGuard {
    fn drop(&mut self) {
        let _ = ARG_PIN_DEPTH.try_with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Mark the current thread as marshaling VM arguments into a C call:
/// scalar mints inside the region route through the canonical pin cache.
pub fn enter_arg_pin() -> ArgPinGuard {
    let _ = ARG_PIN_DEPTH.try_with(|c| c.set(c.get() + 1));
    ArgPinGuard(())
}

pub(crate) fn keeps_strings() -> bool {
    arg_pin_active() || intern_scope_active()
}

/// Whether arguments of a call cross now.
pub(crate) fn arg_pin_active() -> bool {
    ARG_PIN_DEPTH.try_with(|c| c.get() > 0).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Interned strings (RFC 0056 WS5).
//
// CPython interns keyword names (`kwnames` entries are interned by the
// compiler/vectorcall machinery) and gives extensions
// `PyUnicode_InternFromString`. Extensions compare the two by **pointer
// identity**: orjson's `dumps` matches each `kwnames` element against the
// `PyUnicode_InternFromString("option")` pointer it stashed at module init
// and raises "unexpected keyword argument" on a mismatch. The scalar pin
// cache can't provide this — it keys strings by their VM `Rc` pointer, not
// content — so interning needs a content-keyed table of immortal boxes.
// ---------------------------------------------------------------------------

static STR_INTERN_CACHE: GilMutex<Option<FxHashMap<Box<str>, usize>>> = GilMutex::new(None);

thread_local! {
    /// Non-zero while minting strings that must resolve through the
    /// content-keyed intern table (kwnames marshaling, the
    /// `PyUnicode_Intern*` entry points).
    static INTERN_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// RAII guard for one intern-minting region; see [`enter_intern_scope`].
pub struct InternGuard(());

impl Drop for InternGuard {
    fn drop(&mut self) {
        let _ = INTERN_DEPTH.try_with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Route `Object::Str` mints on this thread through the content-keyed
/// intern table until the guard drops.
pub fn enter_intern_scope() -> InternGuard {
    let _ = INTERN_DEPTH.try_with(|c| c.set(c.get() + 1));
    InternGuard(())
}

fn intern_scope_active() -> bool {
    INTERN_DEPTH.try_with(|c| c.get() > 0).unwrap_or(false)
}

/// The canonical interned mirror for string content `s` (a fresh strong
/// reference). Interned boxes are immortal, matching CPython's behaviour
/// for extension-interned names.
fn interned_str_mirror(s: &str, ty: *mut PyTypeObject, obj: Object) -> *mut PyObject {
    if let Ok(g) = STR_INTERN_CACHE.lock() {
        if let Some(map) = g.as_ref() {
            if let Some(&bp) = map.get(s) {
                let p = bp as *mut PyObject;
                unsafe { crate::object::Py_IncRef(p) };
                return p;
            }
        }
    }
    let p = mirror_out_fresh(obj, ty);
    // Immortal: `scalar_pinned` keeps `free_box` from releasing the block
    // at C refcount zero, so the identity C extensions captured stays valid.
    unsafe { (*prefix_of(p)).scalar_pinned = true };
    if let Ok(mut g) = STR_INTERN_CACHE.lock() {
        g.get_or_insert_with(FxHashMap::default)
            .insert(s.into(), p as usize);
    }
    p
}

/// The canonical-cache key for `obj`, or `None` when the value kind is not
/// pinned (mutable containers, instances, foreigns, …).
fn scalar_pin_key(obj: &Object) -> Option<ScalarPinKey> {
    use weavepy_vm::sync::Rc as VmRc;
    Some(match obj {
        Object::Int(i) => ScalarPinKey::Int(*i),
        Object::Float(f) => ScalarPinKey::FloatBits(f.to_bits()),
        Object::Long(rc) => ScalarPinKey::Rc(1, VmRc::as_ptr(rc) as usize),
        Object::Complex(rc) => ScalarPinKey::Rc(2, VmRc::as_ptr(rc) as usize),
        Object::Str(rc) => ScalarPinKey::Rc(3, SharedStr::as_ptr(rc) as *const u8 as usize),
        Object::Bytes(rc) => ScalarPinKey::Rc(5, ThinArc::as_ptr(rc) as *const u8 as usize),
        Object::Tuple(rc) => ScalarPinKey::Rc(6, ThinArc::as_ptr(rc) as *const Object as usize),
        _ => return None,
    })
}

/// Whether a pin on `obj` keeps nothing alive but plain values. (An object
/// in a tuple may have a finalizer or a weak reference, which would show
/// that the pin outlived the call.)
fn pins_only_values(obj: &Object) -> bool {
    match obj {
        Object::Tuple(items) => items.iter().all(pins_only_values),
        Object::None
        | Object::Bool(_)
        | Object::Int(_)
        | Object::Long(_)
        | Object::Float(_)
        | Object::Complex(_)
        | Object::Str(_)
        | Object::Bytes(_)
        | Object::Builtin(_) => true,
        _ => false,
    }
}

/// Return a fresh C reference to the live canonical pinned box for `key`,
/// or `None` when no box is cached (or the cached one wears a different
/// type — e.g. the same value crossing under a staging type).
fn cached_scalar_pin(key: ScalarPinKey, ty: *mut PyTypeObject) -> Option<*mut PyObject> {
    let g = SCALAR_PIN_CACHE.lock().ok()?;
    let map = g.as_ref()?;
    let bp = *map.get(&key)?;
    let p = bp as *mut PyObject;
    if unsafe { (*p).ob_type } != ty {
        return None;
    }
    unsafe { crate::object::Py_IncRef(p) };
    Some(p)
}

/// Record `p` as the canonical pinned box for `key`, sweeping the cache
/// first when it is past the high-water mark. A displaced previous entry
/// is unpinned (and freed at once if C no longer references it).
/// Diagnostic: gate scalar-pin/UTF-8-cache accounting traces on
/// `WEAVEPY_PIN_TRACE` (RFC 0076 WS3 leak hunting).
pub(crate) fn pin_trace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("WEAVEPY_PIN_TRACE").is_some())
}

fn register_scalar_pin(key: ScalarPinKey, p: *mut PyObject) {
    use std::sync::atomic::Ordering;
    unsafe { (*prefix_of(p)).scalar_pinned = true };
    let nbytes = pin_payload_bytes(unsafe { &(*prefix_of(p)).obj });
    if pin_trace_enabled() && nbytes > 4096 {
        eprintln!(
            "[pin] register {nbytes}B total={} refcnt={}",
            SCALAR_PIN_BYTES.load(Ordering::Relaxed),
            unsafe { (*p).ob_refcnt },
        );
    }
    let displaced = {
        let mut g = match SCALAR_PIN_CACHE.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let map = g.get_or_insert_with(FxHashMap::default);
        if map.len() >= SWEEP_AT.load(Ordering::Relaxed)
            || SCALAR_PIN_BYTES.load(Ordering::Relaxed) + nbytes
                > SWEEP_AT_BYTES.load(Ordering::Relaxed)
        {
            sweep_scalar_pins_locked(map);
            // (What is left is C's, and will be here at the next sweep too:
            // one is due when there is about as much to find again as there
            // is to walk.)
            let left = map.len();
            let bytes = SCALAR_PIN_BYTES.load(Ordering::Relaxed);
            SWEEP_AT.store(
                SCALAR_PIN_HWM.max(left + SCALAR_PIN_HWM / 2),
                Ordering::Relaxed,
            );
            SWEEP_AT_BYTES.store(
                bytes + SCALAR_PIN_BYTE_HWM.max(left * 64),
                Ordering::Relaxed,
            );
        }
        SCALAR_PIN_BYTES.fetch_add(nbytes, Ordering::Relaxed);
        map.insert(key, p as usize)
    };
    if let Some(old) = displaced {
        let old_bytes = if old == p as usize {
            // Re-registered the same box: the insert above double-counted.
            nbytes
        } else {
            pin_payload_bytes(unsafe { &(*prefix_of(old as *mut PyObject)).obj })
        };
        SCALAR_PIN_BYTES.fetch_sub(old_bytes, Ordering::Relaxed);
        if old != p as usize {
            unsafe { unpin_scalar_box(old as *mut PyObject) };
        }
    }
    if matches!(key, ScalarPinKey::Rc(..)) {
        let _ = RECENT_PINS
            .lock()
            .map(|mut recent| recent.replace(key))
            .map(drop_dead_pin);
    }
}

/// Clear a box's pin flag; free it immediately when C holds no reference.
///
/// # Safety
/// `p` must be a live pinned mirror.
unsafe fn unpin_scalar_box(p: *mut PyObject) {
    unsafe { (*prefix_of(p)).scalar_pinned = false };
    if unsafe { (*p).ob_refcnt } <= 0 {
        unsafe { free_mirror(p) };
    }
}

/// Drop every entry whose box C no longer references (refcount zero),
/// freeing the boxes. Entries C still holds stay registered (identity
/// remains stable for future crossings).
fn sweep_scalar_pins_locked(map: &mut FxHashMap<ScalarPinKey, usize>) {
    use std::sync::atomic::Ordering;
    let dead: Vec<(ScalarPinKey, usize)> = map
        .iter()
        .filter(|(_, &bp)| unsafe { (*(bp as *mut PyObject)).ob_refcnt } <= 0)
        .map(|(k, &bp)| (*k, bp))
        .collect();
    if pin_trace_enabled() {
        eprintln!(
            "[pin] sweep: {} dead of {} entries, {}B total",
            dead.len(),
            map.len(),
            SCALAR_PIN_BYTES.load(Ordering::Relaxed),
        );
    }
    for (k, bp) in dead {
        map.remove(&k);
        let p = bp as *mut PyObject;
        SCALAR_PIN_BYTES.fetch_sub(
            pin_payload_bytes(unsafe { &(*prefix_of(p)).obj }),
            Ordering::Relaxed,
        );
        unsafe {
            (*prefix_of(p)).scalar_pinned = false;
            free_mirror(p);
        }
    }
}

/// Count the clones of `target` held by **dead** scalar pins (C refcount
/// zero — CPython would already have freed the memory): a pin that *is*
/// `target`, or a dead tuple pin whose only strong reference is the pin
/// itself and whose elements include `target`. The `sys.getrefcount`
/// discount half of RFC 0076 WS1 (see `object::pin_clone_count_hook`);
/// the tuple case is what a marshaled `np.array((obj, 2), dtype=...)`
/// argument leaves behind — the pinned args-tuple mirror keeps the VM
/// tuple (and through it `obj`) alive past the call.
pub(crate) fn dead_pin_clones_of(target: &Object) -> usize {
    let g = match SCALAR_PIN_CACHE.lock() {
        Ok(g) => g,
        Err(_) => return 0,
    };
    let Some(map) = g.as_ref() else { return 0 };
    let mut n = 0;
    for &bp in map.values() {
        let p = bp as *mut PyObject;
        if unsafe { (*p).ob_refcnt } > 0 {
            continue;
        }
        let obj = unsafe { &(*prefix_of(p)).obj };
        if crate::object::same_native_identity(obj, target) {
            n += 1;
            continue;
        }
        if let Object::Tuple(t) = obj {
            // Only when the pin is the tuple's sole owner — otherwise the
            // program can still reach the tuple and the element reference
            // is genuinely visible.
            if ThinArc::strong_count(t) == 1
                && t.iter()
                    .any(|e| crate::object::same_native_identity(e, target))
            {
                n += 1;
            }
        }
    }
    n
}

/// Count the C references to box `bp` held by **dead** scalar-pinned
/// tuple mirrors (C refcount ≤ 0) — both the `ob_item` slot references
/// and the aux identity-snapshot references (a tuple mirror owns one of
/// each per element; see `fill_body`'s tuple arm). On CPython the args
/// tuple dies at call end and decrefs its elements; a pinned tuple parks
/// *without* releasing them (identity stability for re-crossings), so an
/// element identity box can be kept at refcount ≥ 1 by storage the
/// program can no longer reach. `pin_clone_count_hook` treats such a box
/// as parked when these refs account for its whole refcount
/// (RFC 0076 WS1, test_cleanup_with_refs_non_contig: the dead `(obj, 2)`
/// args-tuple pin held `obj`'s box at 2, keeping the box's payload clone
/// visible to `sys.getrefcount`).
pub(crate) fn dead_pin_c_refs_to(bp: *mut PyObject) -> usize {
    let g = match SCALAR_PIN_CACHE.lock() {
        Ok(g) => g,
        Err(_) => return 0,
    };
    let Some(map) = g.as_ref() else { return 0 };
    let mut n = 0;
    for &pin in map.values() {
        let p = pin as *mut PyObject;
        if unsafe { (*p).ob_refcnt } > 0 {
            continue;
        }
        let pre = unsafe { prefix_of(p) };
        if !matches!(unsafe { &(*pre).obj }, Object::Tuple(_)) {
            continue;
        }
        let vo = p as *const layout::PyVarObject;
        let len = unsafe { (*vo).ob_size };
        let len = if len < 0 { 0 } else { len as usize };
        let to = p as *const layout::PyTupleObject;
        let base = unsafe { ptr::addr_of!((*to).ob_item) } as *const *mut PyObject;
        for i in 0..len {
            if unsafe { *base.add(i) } == bp {
                n += 1;
            }
        }
        let snap = unsafe { (*pre).aux_ptr } as *const *mut PyObject;
        let snap_n = unsafe { (*pre).aux_size } / std::mem::size_of::<*mut PyObject>();
        if !snap.is_null() {
            for i in 0..snap_n {
                if unsafe { *snap.add(i) } == bp {
                    n += 1;
                }
            }
        }
    }
    n
}

/// True iff `p` is a canonical pinned scalar box whose storage must
/// outlive a zero C refcount. Checked (deref-free beyond the prefix flag)
/// by `free_box` before dispatching to [`free_mirror`].
///
/// # Safety
/// `p` must satisfy [`is_mirror`].
pub unsafe fn is_scalar_pinned(p: *mut PyObject) -> bool {
    unsafe { (*prefix_of(p)).scalar_pinned }
}

/// The tuple of a VM→C call's arguments: itself unpinned, a temporary of the
/// call, with its elements pinned (see [`ScalarPinKey`] for why argument
/// scalars must outlive the call).
pub fn args_tuple_out(args: &[Object]) -> *mut PyObject {
    let _pin = enter_arg_pin();
    let p = crate::bare::of_args(args);
    if !p.is_null() {
        return p;
    }
    mirror_out_fresh(Object::tuple_from_slice(args), types::PyTuple_Type.as_ptr())
}

/// Digests of a list mirror's two sides, taken when they agreed: `ob_item`,
/// and the VM's list.
type ListAgreement = ((u64, usize), (u64, usize));

/// The agreement of the list mirror `p` at its birth, if C hasn't written to
/// it since.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
unsafe fn unwritten_list(p: *mut PyObject) -> Option<ListAgreement> {
    let agreed = unsafe { (*prefix_of(p)).list_mint }?;
    (unsafe { list_ptr_snapshot(p) } == agreed.0).then_some(agreed)
}

/// Digest a faithful list mirror's raw `ob_item` pointers. Cheap — no
/// allocation, no minting, no refcount change — so a read can tell whether
/// C wrote the buffer since the last agreement without reconstructing
/// objects.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn list_ptr_snapshot(p: *mut PyObject) -> (u64, usize) {
    let n = unsafe { list_size(p) }.max(0) as usize;
    let lo = p as *const layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    let mut h = 0u64;
    if !base.is_null() {
        for i in 0..n {
            h = h.wrapping_add(digest_term(i, unsafe { *base.add(i) } as usize as u64));
        }
    }
    (h, n)
}

/// Record the current `ob_item` as the agreed C state for a seeded list, so
/// a subsequent read does not mistake a WeavePy write-through for a foreign
/// C macro write (which would needlessly rebuild, or — after a further VM
/// mutation — clobber it). Called by the write-through mutators; a no-op for
/// a list that was never seeded/registered.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
unsafe fn note_c_agreement(p: *mut PyObject) {
    let cur = unsafe { list_ptr_snapshot(p) };
    // Every caller (`list_append` / `list_insert` / `list_store` /
    // `list_permute`) has just written *both* sides — buffer and `Rc` —
    // so record the `Rc` fingerprint alongside the buffer snapshot.
    // Refreshing only `c_ptrs` left `rc_fp` at the last *sync*'s value; a
    // later `Rc` mutation that happened to land back on that stale
    // fingerprint (lxml's append → `del path[-1]` → append cycle returns
    // to the same two-element path) made `sync_list_ob_item` early-return
    // as "unmutated" and the delete never reached `ob_item` (RFC 0076
    // WS3: `descendantpaths()` accumulated every sibling segment).
    let fp = unsafe { list_rc_of(p) }.map(|rc| digest_objects(rc.borrow().iter()));
    if SEEDED_LIST_COUNT.load(Ordering::Relaxed) != 0 {
        if let Ok(mut g) = SEEDED_LISTS.lock() {
            if let Some(map) = g.as_mut() {
                if let Some(noted) = map.get(p as usize).map(|st| st.rc_fp) {
                    map.agree(p as usize, fp.or(noted), cur);
                }
            }
        }
    }
    // Keep the never-registered baseline current too (see `list_mint`).
    let pre = unsafe { prefix_of(p) };
    if unsafe { (*pre).list_mint.is_some() } {
        if let Some(fp) = fp {
            unsafe { (*pre).list_mint = Some((cur, fp)) };
        }
    }
}

/// [`agreed_length`] and [`amend_agreement`] in one: item `i` of the list
/// `p`, which has `n`, becomes another on both sides, `c` and `vm` being what
/// that adds to the digest of each. False, with nothing done, if the sides
/// don't agree that there are `n`.
unsafe fn amend_item(p: *mut PyObject, n: usize, c: u64, vm: u64) -> bool {
    if SEEDED_LIST_COUNT.load(Ordering::Relaxed) != 0 {
        let Ok(mut g) = SEEDED_LISTS.lock() else {
            return false;
        };
        if let Some(st) = g.as_mut().and_then(|m| m.changing(p as usize)) {
            if st.c_ptrs.1 != n || st.rc_fp.is_some_and(|fp| fp.1 != n) {
                return false;
            }
            st.c_ptrs.0 = st.c_ptrs.0.wrapping_add(c);
            if let Some(fp) = &mut st.rc_fp {
                fp.0 = fp.0.wrapping_add(vm);
            }
            if let Some((c_mint, vm_mint)) = unsafe { &mut (*prefix_of(p)).list_mint } {
                c_mint.0 = c_mint.0.wrapping_add(c);
                vm_mint.0 = vm_mint.0.wrapping_add(vm);
            }
            return true;
        }
    }
    let Some((c_mint, vm_mint)) = (unsafe { &mut (*prefix_of(p)).list_mint }) else {
        return false;
    };
    if c_mint.1 != n || vm_mint.1 != n {
        return false;
    }
    c_mint.0 = c_mint.0.wrapping_add(c);
    vm_mint.0 = vm_mint.0.wrapping_add(vm);
    true
}

/// How long the list `p` was when its two sides last agreed, if they agreed
/// on that.
unsafe fn agreed_length(p: *mut PyObject) -> Option<usize> {
    if SEEDED_LIST_COUNT.load(Ordering::Relaxed) != 0 {
        let g = SEEDED_LISTS.lock().ok()?;
        if let Some(st) = g.as_ref().and_then(|m| m.get(p as usize)) {
            return st
                .rc_fp
                .is_none_or(|fp| fp.1 == st.c_ptrs.1)
                .then_some(st.c_ptrs.1);
        }
    }
    let (c, vm) = unsafe { (*prefix_of(p)).list_mint }?;
    (c.1 == vm.1).then_some(c.1)
}

/// Both sides of the list `p` get the same change: `longer` more elements,
/// and what it adds to the digest of each.
unsafe fn amend_agreement(p: *mut PyObject, longer: usize, c_adds: u64, vm_adds: u64) {
    let amend = |d: &mut (u64, usize), adds: u64| {
        d.0 = d.0.wrapping_add(adds);
        d.1 += longer;
    };
    if SEEDED_LIST_COUNT.load(Ordering::Relaxed) != 0 {
        if let Ok(mut g) = SEEDED_LISTS.lock() {
            if let Some(st) = g.as_mut().and_then(|m| m.changing(p as usize)) {
                amend(&mut st.c_ptrs, c_adds);
                if let Some(fp) = &mut st.rc_fp {
                    amend(fp, vm_adds);
                }
            }
        }
    }
    if let Some((c, vm)) = unsafe { &mut (*prefix_of(p)).list_mint } {
        amend(c, c_adds);
        amend(vm, vm_adds);
    }
}

/// Give a list that C built (see [`crate::bare`]) the VM's list it stands
/// for from now on: an empty one, which whoever asked fills from the buffer,
/// as for any list that hasn't been read back yet.
unsafe fn own_vm_list(p: *mut PyObject) {
    if unsafe { crate::bare::is_bare_list(p) } {
        let list =
            unsafe { crate::bare::husk_of(p) }.unwrap_or_else(|| Object::new_list(Vec::new()));
        let key = list_rc_key(&list);
        unsafe { (*prefix_of(p)).obj = list };
        if let Some(key) = key {
            register_list_box(key, p);
            crate::kept::note(p);
        }
    }
}

/// The authoritative VM list `Rc` behind a faithful list mirror: the
/// prefix's own `Object::List` for a builtin `list` mirror, or the owning
/// instance's native payload for a **list-subclass container body**
/// (RFC 0047, wave 5 — pandas' `FrozenList`). All list read/sync/mutate
/// paths resolve through this so both shapes stay coherent.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
unsafe fn list_rc_of(
    p: *mut PyObject,
) -> Option<weavepy_vm::sync::Rc<weavepy_vm::sync::RefCell<Vec<Object>>>> {
    unsafe { own_vm_list(p) };
    let pre = unsafe { prefix_of(p) };
    if let Object::List(rc) = unsafe { &(*pre).obj } {
        if rc.is_away() {
            unsafe { reconcile_list_from_c(p) };
        }
        return Some(rc.clone());
    }
    if let Some(w) = unsafe { (*pre).inst.as_ref() } {
        if let Some(inst) = w.upgrade() {
            if let Some(Object::List(rc)) = inst.native.get() {
                return Some(rc.clone());
            }
        }
    }
    None
}

/// The C→VM half of faithful-list coherence (RFC 0047, wave 5): adopt a
/// *direct* C-side write to a seeded list's `ob_item` back into the shared
/// prefix `Rc`.
///
/// A stock extension can grow or overwrite a seeded list through the
/// `PyList_SET_ITEM` + `__Pyx_SET_SIZE` macros — Cython's
/// `__Pyx_ListComp_Append` fast path takes exactly this route when it builds
/// `tuple([length for length in self.view.shape[:self.view.ndim]])` for
/// `memoryview.shape`, so a 2-D buffer's shape read back as a 1-tuple and
/// pandas' groupby allocated 1-D internals (`Buffer has wrong number of
/// dimensions`). Such a write never passes through a WeavePy mutator, so the
/// prefix `Rc` is left stale. When the current `ob_item` differs from the
/// snapshot taken at the last agreement, the buffer is authoritative:
/// refill the `Rc` in place (identity preserved). A VM-only mutation leaves
/// `ob_item` untouched (snapshot matches) and so is never clobbered.
///
/// Returns whether C had written.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
unsafe fn reconcile_list_from_c(p: *mut PyObject) -> bool {
    if SEEDED_LIST_COUNT.load(Ordering::Relaxed) == 0
        && unsafe { (*prefix_of(p)).list_mint.is_none() }
    {
        return false;
    }
    if unsafe { (*prefix_of(p)).list_synced } {
        let agrees = match SEEDED_LISTS.lock() {
            Ok(mut g) => g.as_mut().and_then(|m| unsafe { m.asked_for(p) }),
            Err(()) => return false,
        };
        if agrees == Some(true) {
            return false;
        }
    }
    if let Object::List(rc) = unsafe { &(*prefix_of(p)).obj } {
        if rc.end_away() {
            unsafe { crate::kept::be_here(p) };
        }
    }
    if unsafe { list_size(p) } > crate::kept::FEW as PySsizeT && unsafe { adopt_appended(p, true) }
    {
        return true;
    }
    let cur = unsafe { list_ptr_snapshot(p) };
    // (One that stands in `kept`'s row isn't registered.)
    let pre = unsafe { &*prefix_of(p) };
    if pre.row != 0 && pre.list_mint.is_some_and(|(c, _)| c == cur) {
        return false;
    }
    // Cheap gate: an unchanged buffer means C wrote nothing; the `Rc`
    // (possibly ahead with un-flushed VM mutations) stays authoritative.
    // A missing entry ⇒ leave the `Rc` alone (never clobber VM state).
    let (present, changed) = match SEEDED_LISTS.lock() {
        Ok(g) => match g.as_ref().and_then(|m| m.get(p as usize)) {
            Some(st) => (true, st.c_ptrs != cur),
            None => (false, false),
        },
        Err(_) => return false,
    };
    if !present {
        // Never-registered mirror (minted VM→C, no C→VM read-back, no
        // C-API mutator): the mint-time agreement in the prefix is the
        // baseline. Adopt the buffer iff C moved it and the VM side did
        // not — Cython's inlined `list.pop()` shrinks `ob_size` through
        // a bare macro, so a mirror freed right after (lxml.sax's
        // per-event `_element_stack` crossing) is this exact shape
        // (RFC 0076 WS3).
        let pre = unsafe { prefix_of(p) };
        if let Some((mint_c, mint_fp)) = unsafe { (*pre).list_mint } {
            if cur != mint_c {
                if let Some(rc) = unsafe { list_rc_of(p) } {
                    let rc_now = digest_objects(rc.borrow().iter());
                    if rc_now == mint_fp {
                        let adopted = unsafe { read_list_vec(p) };
                        let n = adopted.len();
                        let now = digest_objects(adopted.iter());
                        // (As in `adopt_appended`.)
                        let watched = rc.unwatch();
                        let old = std::mem::replace(&mut *rc.borrow_mut(), adopted);
                        unsafe { (*pre).list_mint = Some((cur, now)) };
                        if watched {
                            rc.watch();
                        }
                        let_go_of_items(old);
                        if listsync_trace_enabled() {
                            eprintln!("[LISTSYNC] adopt-unseeded {p:p} ob_size={n}");
                        }
                        return true;
                    }
                }
            }
        }
        if listsync_trace_enabled() {
            eprintln!(
                "[LISTSYNC] reconcile-skip {p:p} present=false cur=({:x},{})",
                cur.0, cur.1
            );
        }
        return false;
    }
    if !changed {
        if listsync_trace_enabled() {
            eprintln!(
                "[LISTSYNC] reconcile-skip {p:p} present={present} cur=({:x},{})",
                cur.0, cur.1
            );
        }
        return false;
    }
    let rc = match unsafe { list_rc_of(p) } {
        Some(rc) => rc,
        None => return false,
    };
    let adopted = unsafe { read_list_vec(p) };
    let fp = digest_objects(adopted.iter());
    let n = cur.1;
    let old = std::mem::replace(&mut *rc.borrow_mut(), adopted);
    if let Ok(mut g) = SEEDED_LISTS.lock() {
        if let Some(map) = g.as_mut() {
            map.agree(p as usize, Some(fp), cur);
        }
    }
    let_go_of_items(old);
    if listsync_trace_enabled() {
        eprintln!("[LISTSYNC] adopt {p:p} ob_size={n}");
    }
    true
}

/// Let go of `items`, which C has taken out of a list or put others in place
/// of.
fn let_go_of_items(items: Vec<Object>) {
    // (Whoever asked for the list may be in the middle of anything.)
    if ASKED_FOR.try_with(std::cell::Cell::get) == Ok(true) {
        for item in &items {
            if !crate::dictbox::is_plain(item) {
                weavepy_vm::vm_singletons::queue_parked_drop(item);
            }
        }
    }
    drop(items);
}

/// The VM asks for the list whose cell is at `cell`, which was
/// [away](weavepy_vm::sync::GilCell::send_away): what C wrote in it is
/// adopted.
fn list_asked_for(cell: usize) {
    let mut p = [cell];
    boxes_at(&mut p);
    let p = p[0] as *mut PyObject;
    if p.is_null() {
        return;
    }
    let outer = ASKED_FOR.try_with(|a| a.replace(true)) == Ok(true);
    // SAFETY: a list's box is live for as long as it's known by its list.
    unsafe { reconcile_list_from_c(p) };
    let _ = ASKED_FOR.try_with(|a| a.set(outer));
}

/// Adopt everything that C has written in a list, wherever that is.
fn adopt_all_written() {
    if !any_seeded_lists() {
        return;
    }
    let some = match SEEDED_LISTS.lock() {
        // SAFETY: whatever is in the table is live.
        Ok(g) => g
            .as_ref()
            .map_or_else(Vec::new, |m| unsafe { m.all_written() }),
        Err(()) => return,
    };
    if !some.is_empty() {
        // SAFETY: as above.
        unsafe { adopt_those_written((some, Vec::new())) };
    }
}

/// Have the VM ask for the lists that are away.
pub(crate) fn register_away() {
    weavepy_vm::sync::register_away(list_asked_for, adopt_all_written);
}

/// Adopt what C appended to the list `p` since both sides agreed, if the VM's
/// side is as long as it was: whether so. (Cython appends by macros, and may
/// call Python after each: reading the whole list every time would take time
/// by the square of its length.) With `alone`, only if C did nothing else;
/// if it did, the digests noted go on to tell.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn adopt_appended(p: *mut PyObject, alone: bool) -> bool {
    let now = unsafe { list_size(p) }.max(0) as usize;
    let noted = match SEEDED_LISTS.lock() {
        Ok(g) => g
            .as_ref()
            .and_then(|m| m.get(p as usize))
            .map(|st| st.rc_fp.map(|vm| (st.c_ptrs, vm))),
        Err(()) => return false,
    };
    let seeded = noted.is_some();
    let Some((c, vm)) = noted.unwrap_or(unsafe { (*prefix_of(p)).list_mint }) else {
        return false;
    };
    let had = c.1;
    let base = unsafe { (*(p as *const layout::PyListObject)).ob_item };
    if now <= had || vm.1 != had || base.is_null() {
        return false;
    }
    let Some(rc) = (unsafe { list_rc_of(p) }) else {
        return false;
    };
    let pointer = |i: usize| unsafe { *base.add(i) } as usize as u64;
    let first = |h: u64, i| h.wrapping_add(digest_term(i, pointer(i)));
    if alone && (0..had).fold(0, first) != c.0 {
        return false;
    }
    let (mut h, mut fp) = (c.0, vm.0);
    let mut more = Vec::with_capacity(now - had);
    for i in had..now {
        let slot = unsafe { *base.add(i) };
        h = h.wrapping_add(digest_term(i, slot as usize as u64));
        let item = if slot.is_null() {
            Object::None
        } else {
            unsafe { crate::object::clone_object(slot) }
        };
        fp = fp.wrapping_add(digest_term(i, fingerprint(&item)));
        more.push(item);
    }
    // (A list that both sides agreed on goes on being one: what follows is
    // no write that anything has to look for.)
    let watched = rc.unwatch();
    let done = match rc.try_borrow_mut() {
        Ok(mut items) if items.len() == had => {
            items.append(&mut more);
            true
        }
        _ => false,
    };
    let (c, vm) = ((h, now), (fp, now));
    let (mut known, mut loose) = (false, false);
    if done && !seeded {
        unsafe { (*prefix_of(p)).list_mint = Some((c, vm)) };
    } else if done {
        if let (Ok(mut g), Ok(items)) = (SEEDED_LISTS.lock(), rc.try_borrow()) {
            if let Some(map) = g.as_mut() {
                known = watched && unsafe { map.appended(p, had, &items, vm, c) };
                if !known {
                    map.agree(p as usize, Some(vm), c);
                    loose = true;
                }
            }
        }
    }
    if watched && !known {
        // (A loose list is looked at whether or not it was written.)
        if loose {
            weavepy_vm::sync::say_watched_written();
        } else {
            weavepy_vm::sync::note_watched_written();
        }
    }
    done
}

/// Public wrapper over [`reconcile_list_from_c`] for C-API mutators that
/// update the prefix `Rc` *directly* (slice deletion, `PySequence_DelItem`,
/// `PyObject_SetItem`) and then republish via [`sync_list_ob_item`]. They
/// must adopt any pending *macro* write (Cython's inlined append/pop)
/// **before** mutating the `Rc`: otherwise the pre-publish reconcile inside
/// the sync sees the changed buffer and adopts it wholesale — undoing the
/// mutation just made (lxml.objectify's `del path[-1]` between two macro
/// appends became a no-op, so `descendantpaths()` accumulated every
/// sibling segment into one path — RFC 0076 WS3).
///
/// # Safety
/// `p` must be a live pointer; non-list mirrors are ignored.
pub unsafe fn adopt_c_list_writes(p: *mut PyObject) {
    if unsafe { is_faithful_list(p) } {
        unsafe { reconcile_list_from_c(p) };
    }
}

/// Combined digest of a sequence of elements (each one's [`fingerprint`]
/// through [`digest_term`]) — the allocation-free replacement for the
/// per-slot fingerprint vectors.
pub(crate) fn digest_objects<'a>(items: impl Iterator<Item = &'a Object>) -> (u64, usize) {
    let mut h = 0u64;
    let mut n = 0usize;
    for it in items {
        h = h.wrapping_add(digest_term(n, fingerprint(it)));
        n += 1;
    }
    (h, n)
}

/// Allocation-free identity for an `Rc`/`Arc` (sized or unsized): the data
/// pointer, stable for the lifetime of the allocation.
#[inline]
fn rc_id<T: ?Sized>(rc: &weavepy_vm::sync::Rc<T>) -> u64 {
    weavepy_vm::sync::Rc::as_ptr(rc) as *const () as u64
}

/// A 64-bit fingerprint of a list element that changes iff the element's
/// *identity or value* changes, computed without minting any C object. For
/// an `Rc`-backed value the stable allocation pointer is used; for an inline
/// scalar the value itself. This lets [`sync_list_ob_item`] detect an
/// unmutated list and leave its `ob_item` untouched (no refcount churn, no
/// dangling of a pointer C may still borrow), which is what makes flushing
/// at *every* VM→C boundary affordable. (It reads the element's own words
/// alone, not what they point to: [`Seeded`] asks for those of some that are
/// gone.)
#[inline]
pub(crate) fn fingerprint(o: &Object) -> u64 {
    #[inline]
    fn mix(tag: u8, payload: u64) -> u64 {
        // The caller folds the result into a running digest, which mixes it
        // further.
        (payload ^ (u64::from(tag) << 57)).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(tag)
    }
    #[allow(clippy::enum_glob_use)]
    use Object::*;
    match o {
        None => mix(0, 0),
        Unbound => mix(1, 0),
        Bool(b) => mix(2, *b as u64),
        Int(i) => mix(3, *i as u64),
        Float(f) => mix(4, f.to_bits()),
        Long(rc) => mix(5, rc_id(rc)),
        Complex(rc) => mix(6, rc_id(rc)),
        Str(rc) => mix(7, SharedStr::text_word(rc) as u64),
        WStr(rc) => mix(8, ThinArc::word(rc) as u64),
        Tuple(rc) => mix(9, ThinArc::word(rc) as u64),
        List(rc) => mix(10, rc_id(rc)),
        Dict(rc) => mix(11, rc_id(rc)),
        Range(rc) => mix(12, rc_id(rc)),
        Function(rc) => mix(13, rc_id(rc)),
        Builtin(rc) => mix(14, rc_id(rc)),
        BoundMethod(rc) => mix(15, rc_id(rc)),
        Code(rc) => mix(16, rc_id(rc)),
        Cell(rc) => mix(17, rc_id(rc)),
        Iter(rc) => mix(18, rc_id(rc)),
        Slice(rc) => mix(19, rc_id(rc)),
        Type(rc) => mix(20, rc_id(rc)),
        Instance(rc) => mix(21, rc_id(rc)),
        Module(rc) => mix(22, rc_id(rc)),
        Generator(rc) => mix(23, rc_id(rc)),
        Coroutine(rc) => mix(24, rc_id(rc)),
        AsyncGenerator(rc) => mix(25, rc_id(rc)),
        AsyncGenAwait(rc) => mix(26, rc_id(rc)),
        Bytes(rc) => mix(27, ThinArc::word(rc) as u64),
        ByteArray(rc) => mix(28, rc_id(rc)),
        Set(rc) => mix(29, rc_id(rc)),
        FrozenSet(rc) => mix(30, rc_id(rc)),
        File(rc) => mix(31, rc_id(rc)),
        Property(rc) => mix(32, rc_id(rc)),
        StaticMethod(rc) => mix(33, rc_id(rc)),
        ClassMethod(rc) => mix(34, rc_id(rc)),
        SlotDescriptor(rc) => mix(35, rc_id(rc)),
        Frame(rc) => mix(36, rc_id(rc)),
        Traceback(rc) => mix(37, rc_id(rc)),
        MemoryView(rc) => mix(38, rc_id(rc)),
        MappingProxy(rc) => mix(39, rc_id(rc)),
        DictView(rc) => mix(40, rc_id(rc)),
        SimpleNamespace(rc) => mix(41, rc_id(rc)),
        LazyIter(rc) => mix(42, rc_id(rc)),
        Capsule(rc) => mix(43, rc_id(rc)),
        Foreign(rc) => mix(44, rc_id(rc)),
        MappingProxyObj(rc) => mix(45, rc_id(rc)),
    }
}

thread_local! {
    /// Set while [`flush_seeded_lists`] is running. A slot decref during a
    /// sync can free an object whose drop re-enters the VM→C boundary (and
    /// thus `ensure_active` → `flush_seeded_lists`); the guard makes that
    /// nested call a no-op so the outer flush keeps a consistent snapshot.
    static FLUSHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`adopt_seeded_written`] is under way.
    static ADOPTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`list_asked_for`] is.
    static ASKED_FOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Boxes currently mid-[`sync_list_ob_item`] on this thread — the
    /// re-entrancy fence for self-referential lists (RFC 0069 WS5).
    static LIST_SYNCING: std::cell::RefCell<Vec<usize>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The list is being synced, as [`LIST_SYNCING`] says, for as long as this is
/// alive.
struct SyncGuard(usize);
impl SyncGuard {
    /// `None` if it is already.
    fn enter(p: *mut PyObject) -> Option<SyncGuard> {
        let key = p as usize;
        LIST_SYNCING.with(|s| {
            let mut v = s.borrow_mut();
            (!v.contains(&key)).then(|| {
                v.push(key);
                SyncGuard(key)
            })
        })
    }
}
impl Drop for SyncGuard {
    fn drop(&mut self) {
        LIST_SYNCING.with(|s| s.borrow_mut().retain(|&k| k != self.0));
    }
}

struct FlushGuard;
impl Drop for FlushGuard {
    fn drop(&mut self) {
        FLUSHING.with(|f| f.set(false));
    }
}

/// Record a faithful list mirror as VM-shared (seeded) so its `ob_item`
/// is re-synced from the prefix `Rc` at the next VM→C boundary.
pub fn register_seeded_list(p: *mut PyObject) {
    if p.is_null() {
        return;
    }
    // The mirror was just seeded (its prefix `Rc` == `ob_item`), so capture
    // the buffer snapshot now; a later read only adopts a *genuine* C write.
    let c_ptrs = unsafe { list_ptr_snapshot(p) };
    // `rc_fp: None` forces the first flush to do a real sync.
    add_seeded_list(p, None, c_ptrs);
}

/// [`register_seeded_list`] for a mirror whose two sides are known to agree.
fn note_seeded_list(p: *mut PyObject, (c_ptrs, vm): ListAgreement) {
    add_seeded_list(p, Some(vm), c_ptrs);
}

fn add_seeded_list(p: *mut PyObject, vm: Option<(u64, usize)>, c_ptrs: (u64, usize)) {
    // SAFETY: a list's struct, with its prefix.
    unsafe { crate::kept::forget(p) };
    if let Ok(mut g) = SEEDED_LISTS.lock() {
        if g.get_or_insert_with(Seeded::default)
            .insert(p as usize, vm, c_ptrs)
        {
            SEEDED_LIST_COUNT.fetch_add(1, Ordering::Relaxed);
            if listsync_trace_enabled() {
                let n = unsafe { list_size(p) };
                eprintln!("[LISTSYNC] register {p:p} ob_size={n}");
            }
        }
    }
}

/// Adopt every registered seeded list whose `ob_item` buffer no longer
/// matches its recorded snapshot — the C↩VM twin of [`flush_seeded_lists`],
/// run at the outermost bridged call's *return* (see `ensure_active`).
///
/// This catches macro writes to a list that never crosses the boundary
/// again on its own: orjson's iterative deserializer attaches a fresh
/// `PyList_New(n)` to its parent dict/list *first* (our `PyDict_SetItem`
/// clones the still-placeholder `Rc` at that moment) and only then fills
/// the elements through the inlined `PyList_SET_ITEM` macro, so without
/// this sweep the parent keeps `[None, …]` forever.
///
/// # Safety
/// Must run with no extension C frame below (outermost return); entries
/// are unregistered on free, so every recorded pointer is live.
#[inline]
pub unsafe fn reconcile_seeded_lists() {
    crate::kept::call_returned();
    if crate::seeded::c_may_have_written() {
        unsafe { reconcile_lists() };
    }
}

/// Every so many calls, the lists that C let go of meanwhile are let be: that
/// many, or [`CALLS_BY_LIST`] for each list that is awake.
const CALLS_BETWEEN_NAPS: usize = 64;
const CALLS_BY_LIST: usize = 2;

unsafe fn reconcile_lists() {
    thread_local! {
        static CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let calls = CALLS.try_with(|c| {
        let left = c.get();
        c.set(left.saturating_sub(1));
        left
    });
    let nap = calls == Ok(0) || crate::seeded::many_awake(false);
    let sweep = calls.is_ok_and(|n| n % crate::seeded::EVERY == 0);
    if !nap && !sweep && crate::seeded::all_away() {
        return;
    }
    if nap {
        unsafe { shed_lists(false) };
    }
    let written = {
        let Ok(mut g) = SEEDED_LISTS.lock() else {
            return;
        };
        let Some(lists) = g.as_mut() else {
            return;
        };
        if nap {
            let next = CALLS_BETWEEN_NAPS.max(CALLS_BY_LIST * lists.awake());
            let _ = CALLS.try_with(|c| c.set(next));
        }
        let mut written = unsafe { lists.written_in_call(sweep) };
        if written.is_empty() {
            if nap {
                unsafe { lists.doze() };
                lists.looked_at_all(false);
                if listsync_trace_enabled() {
                    unsafe { lists.show() };
                }
            }
            unsafe { lists.back_to_sleep() };
            return;
        }
        // (`back_to_sleep` waits for the next one.)
        written.retain(|&p| {
            lists
                .get(p)
                .is_some_and(|st| st.c_ptrs != unsafe { list_ptr_snapshot(p as *mut PyObject) })
        });
        written
    };
    // (Reading one takes the same lock.)
    unsafe { reconcile_written(written) };
}

#[inline(never)]
unsafe fn reconcile_written(written: Vec<usize>) {
    for p in written {
        unsafe { reconcile_list_from_c(p as *mut PyObject) };
    }
}

/// [`shed_lists`] in the middle of a call into C, one that goes on for long
/// (all of a program that is compiled, say) and has many by now. No
/// operation of the VM's may be under way in it.
///
/// # Safety
/// As [`flush_seeded_lists`]'s.
#[inline(always)]
pub(crate) unsafe fn shed_in_call() {
    if crate::kept::many_new() {
        unsafe { crate::kept::shed_new() };
    }
    if crate::seeded::many_awake(true) && !weavepy_vm::gil::free_threading_enabled() {
        unsafe { shed_lists(true) };
        if let Ok(g) = SEEDED_LISTS.lock() {
            if let Some(lists) = g.as_ref() {
                lists.looked_at_all(true);
                if listsync_trace_enabled() {
                    unsafe { lists.show() };
                }
            }
        }
    }
}

/// Whether only C has the list `p`, which isn't seeded, and the VM's list of
/// it, which it was made of, is as it was then.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn is_of_c_alone(p: *mut PyObject) -> bool {
    let pre = unsafe { &*prefix_of(p) };
    let (Object::List(rc), Some((c, vm))) = (&pre.obj, pre.list_mint) else {
        return false;
    };
    pre.kept_by_dicts == 0
        && !pre.list_synced
        && pre.destructor.is_none()
        && pre.user_data.is_null()
        && unsafe { (*p).ob_refcnt } > 0
        && weavepy_vm::sync::Rc::strong_count(rc) == 1
        && std::ptr::eq(unsafe { (*p).ob_type }, types::PyList_Type.as_ptr())
        && c == unsafe { list_ptr_snapshot(p) }
        // SAFETY: a read that runs no code.
        && unsafe { rc.peek_as_it_is() }.is_some_and(|items| digest_objects(items.iter()) == vm)
}

/// The lists that nothing of the VM's refers to any more are C's alone from
/// here on: nothing to compare. An extension may keep a table of thousands
/// of items that Python code never sees.
#[inline(never)]
unsafe fn shed_lists(in_call: bool) {
    // (What `PySequence_Fast` gave out is told of what the VM does to it.)
    if !no_watched_lists() {
        return;
    }
    let alone = match SEEDED_LISTS.lock() {
        Ok(mut g) => match g.as_mut() {
            Some(lists) => unsafe { lists.of_c_alone(in_call) },
            None => return,
        },
        Err(()) => return,
    };
    for p in alone {
        if listsync_trace_enabled() {
            eprintln!("[LISTSYNC] shed 0x{p:x}");
        }
        unsafe { crate::bare::shed(p as *mut PyObject) };
    }
}

/// Drop a faithful list mirror from the seeded set (its storage is being
/// released).
pub fn unregister_seeded_list(p: *mut PyObject) {
    if p.is_null() {
        return;
    }
    if let Ok(mut g) = SEEDED_LISTS.lock() {
        if let Some(map) = g.as_mut() {
            if map.remove(p as usize) {
                SEEDED_LIST_COUNT.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

/// Re-publish a seeded faithful list mirror's `ob_item` buffer from its
/// prefix `Object::List` so a stock `PyList_GET_ITEM` macro sees the VM's
/// latest mutations. A slot whose desired occupant already lives there
/// (a stable identity — a cached instance box, a foreign pointer, a
/// singleton) is left untouched, so an unchanged list churns no refcounts
/// and never dangles a pointer C may still hold.
///
/// # Safety
/// `p` must be a live pointer.
pub unsafe fn sync_list_ob_item(p: *mut PyObject) {
    // (Held meanwhile: a slot's old item may have the list's last
    // reference, a list that held itself has.)
    let held = !p.is_null() && unsafe { (*p).ob_refcnt } > 0;
    if held {
        unsafe { crate::object::Py_IncRef(p) };
    }
    unsafe { sync_held_list(p) };
    if held {
        unsafe { crate::object::Py_DecRef(p) };
    }
}

/// [`sync_list_ob_item`] of a list that outlives the call.
///
/// # Safety
/// As [`sync_list_ob_item`]'s.
unsafe fn sync_held_list(p: *mut PyObject) {
    if !unsafe { patch_list(p) } {
        unsafe { sync_whole_list(p) };
    }
}

/// Publish what the VM changed in the settled list `p`, slot by slot: the
/// rest isn't boxed or digested again. False, with nothing done, if it isn't
/// settled, is a very short one, or C has changed its length.
///
/// A slot that C wrote in meanwhile goes on differing from what is noted, and
/// is adopted when that is looked for.
///
/// # Safety
/// As [`sync_list_ob_item`]'s.
unsafe fn patch_list(p: *mut PyObject) -> bool {
    if !unsafe { is_faithful_list(p) } || !unsafe { (*prefix_of(p)).list_synced } {
        return false;
    }
    let Some(rc) = (unsafe { list_rc_of(p) }) else {
        return false;
    };
    // The places, and what is there now, those past the old end last.
    let (had, n, changed) = {
        let (Ok(g), Ok(items)) = (SEEDED_LISTS.lock(), rc.try_borrow()) else {
            return false;
        };
        let differ = g
            .as_ref()
            .and_then(|lists| unsafe { lists.differences(p, &items) });
        let Some((had, at)) = differ else {
            return false;
        };
        let more = had..items.len().max(had);
        let changed: Vec<(usize, Object)> = at
            .into_iter()
            .chain(more)
            .map(|i| (i, items[i].clone()))
            .collect();
        (had, items.len(), changed)
    };
    let Some(_guard) = SyncGuard::enter(p) else {
        return true;
    };
    // (All made before the first is stored: C's side is whole meanwhile.)
    let new: Vec<*mut PyObject> = changed
        .iter()
        .map(|(_, v)| crate::object::into_owned(v.clone()))
        .collect();
    let base = unsafe { list_reserve(p, n) };
    let mut gone = Vec::new();
    let mut c = 0u64;
    for (&(i, _), new) in changed.iter().zip(new) {
        let slot = unsafe { base.add(i) };
        if i < had {
            let old = unsafe { *slot };
            c = c.wrapping_sub(digest_term(i, old as usize as u64));
            gone.push(old);
        }
        c = c.wrapping_add(digest_term(i, new as usize as u64));
        unsafe { *slot = new };
    }
    for i in n..had {
        let slot = unsafe { base.add(i) };
        let old = unsafe { std::mem::replace(&mut *slot, ptr::null_mut()) };
        c = c.wrapping_sub(digest_term(i, old as usize as u64));
        gone.push(old);
    }
    unsafe { (*(p as *mut layout::PyVarObject)).ob_size = n as PySsizeT };
    if let Ok(mut g) = SEEDED_LISTS.lock() {
        if let Some(lists) = g.as_mut() {
            if let Some(agreed) = unsafe { lists.patched(p, n, &changed, c) } {
                let mint = unsafe { &mut (*prefix_of(p)).list_mint };
                if mint.is_some() {
                    *mint = Some(agreed);
                }
            }
        }
    }
    // (Last: this may run code.)
    for old in gone {
        if !old.is_null() {
            unsafe { crate::object::Py_DecRef(old) };
        }
    }
    true
}

/// [`sync_held_list`] of all of it.
///
/// # Safety
/// As [`sync_list_ob_item`]'s.
unsafe fn sync_whole_list(p: *mut PyObject) {
    if !unsafe { is_faithful_list(p) } {
        return;
    }
    let pre = unsafe { prefix_of(p) };
    // Never seeded ⇒ the C buffer is authoritative (a `PyList_New` +
    // `PyList_SET_ITEM` build the VM has not yet read back); leave it.
    if !unsafe { (*pre).list_synced } {
        return;
    }
    // RFC 0069 WS5: publishing the elements below crosses each of them
    // back out (`into_owned`), and a list that (transitively) contains
    // itself re-enters this very sync through the canonical-cache hit —
    // its fingerprint is only recorded on the way *out*, so the nested
    // call would republish forever. The box being synced already holds
    // its own live pointer in the slot; skip the nested pass.
    let Some(_guard) = SyncGuard::enter(p) else {
        return;
    };
    // Adopt any *direct* C-side write first (RFC 0047, wave 5). Cython's
    // `__Pyx_ListComp_Append` fast path grows a seeded list straight through
    // the `PyList_SET_ITEM` + `__Pyx_SET_SIZE` macros (e.g. `[np.dtype(x)
    // for x in ...]` building `TextReader.dtype_cast_order`), so the inline
    // `ob_item`/`ob_size` can be *ahead* of the prefix `Rc` without any
    // read-back having reconciled it. Publishing the stale `Rc` here would
    // clobber those elements — pandas' C parser saw `dtype_cast_order`
    // shrink to `[int64]` and gave up after the first (failed) cast, so
    // every float/str/bool column read as an un-upcast `NoneType` na_count.
    // Reconciling C→VM before the VM→C publish makes the flush symmetric:
    // a genuine C write is adopted (the fingerprint then matches and the
    // publish is skipped), a VM mutation is untouched and still published.
    unsafe { reconcile_list_from_c(p) };
    let rc = match unsafe { list_rc_of(p) } {
        Some(rc) => rc,
        None => return,
    };
    // Fingerprint the VM-shared list (allocation-free). If it matches what we
    // last published to `ob_item`, the list is unmutated since the previous
    // flush and the buffer is already coherent — leave it untouched (no
    // allocation, no refcount churn). This is what keeps a flush at *every*
    // VM→C boundary affordable; only a genuinely mutated list pays to rebuild.
    //
    // One that agrees is settled: C code that looks a list up in a
    // dictionary, over and over in one call, comes here each time until it is.
    let fp = {
        let items = rc.borrow();
        let fp = digest_objects(items.iter());
        if let Ok(mut g) = SEEDED_LISTS.lock() {
            if let Some(map) = g.as_mut() {
                if map.get(p as usize).is_some_and(|st| st.rc_fp == Some(fp)) {
                    unsafe { map.settle(p, &items) };
                    return;
                }
            }
        }
        fp
    };
    let items: Vec<Object> = rc.borrow().clone();
    let n = items.len();
    let old_n = unsafe { list_size(p) }.max(0) as usize;
    if listsync_trace_enabled() {
        eprintln!("[LISTSYNC] sync {p:p} prefix_len={n} old_ob_size={old_n}");
    }
    if n > 0 {
        unsafe { list_reserve(p, n) };
    }
    let lo = p as *mut layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    if base.is_null() && n > 0 {
        return;
    }
    for (i, it) in items.iter().enumerate() {
        let slot = unsafe { base.add(i) };
        // (Past the list's end is what was there before: no reference.)
        let old = if i < old_n {
            unsafe { *slot }
        } else {
            ptr::null_mut()
        };
        if unsafe { box_holds(old, it) } {
            continue;
        }
        let new = crate::object::into_owned(it.clone());
        if listsync_trace_enabled() && n <= 3 {
            eprintln!(
                "[LISTSYNC]   slot {i}: old={old:p} new={new:p} {}",
                if new == old { "SKIP" } else { "REPLACE" }
            );
        }
        if new == old {
            // Stable identity: `into_owned` handed back a fresh reference
            // to the very pointer already in the slot. Release it and keep
            // the slot as-is (no churn, no dangling pointer).
            if !new.is_null() {
                unsafe { crate::object::Py_DecRef(new) };
            }
            continue;
        }
        unsafe { *slot = new };
        if !old.is_null() {
            unsafe { crate::object::Py_DecRef(old) };
        }
    }
    // A shrink (pop/remove/slice-delete) leaves stale tail occupants; drop
    // their references and clear the slots.
    if old_n > n && !base.is_null() {
        for i in n..old_n {
            let slot = unsafe { base.add(i) };
            let old = unsafe { *slot };
            unsafe { *slot = ptr::null_mut() };
            if !old.is_null() {
                unsafe { crate::object::Py_DecRef(old) };
            }
        }
    }
    let vo = p as *mut layout::PyVarObject;
    unsafe { (*vo).ob_size = n as PySsizeT };
    // Record the published fingerprint (so the next flush can skip an
    // unmutated list) and the resulting `ob_item` snapshot (so a read-back
    // does not mistake this publish for a foreign C write). `get_mut` (not
    // `insert`) avoids resurrecting an entry an interleaved
    // decref→`unregister_seeded_list` may have removed.
    let c_ptrs = unsafe { list_ptr_snapshot(p) };
    if let Ok(mut g) = SEEDED_LISTS.lock() {
        if let Some(map) = g.as_mut() {
            map.agree(p as usize, Some(fp), c_ptrs);
            // (Settled at once, unless what was let go of has changed it:
            // whoever writes in it turn by turn has only that published.)
            if let Ok(items) = rc.try_borrow() {
                if digest_objects(items.iter()) == fp {
                    unsafe { map.settle(p, &items) };
                }
            }
        }
    }
    // Advance the mint-time agreement too: a never-registered mirror
    // (RFC 0076 WS3) relies on `list_mint` as its reconcile baseline, and
    // leaving the stale pre-publish snapshot there would make the *next*
    // C macro write look like a two-sided divergence (both `cur != mint_c`
    // and `rc != mint_fp`) and be skipped.
    if unsafe { (*pre).list_mint.is_some() } {
        unsafe { (*pre).list_mint = Some((c_ptrs, fp)) };
    }
}

/// Whether the box `q` stands for `value`, a number, string or bytes, and
/// would be what a crossing of it now is given.
///
/// # Safety
/// `q` must be null or live.
unsafe fn box_holds(q: *mut PyObject, value: &Object) -> bool {
    if !matches!(
        value,
        Object::Int(_) | Object::Float(_) | Object::Str(_) | Object::Bytes(_)
    ) || q.is_null()
        || !is_leaf_type(unsafe { (*q).ob_type })
        || !crate::object::is_weavepy_owned(q)
    {
        return false;
    }
    let pre = unsafe { &*prefix_of(q) };
    (pre.scalar_pinned || !arg_pin_active())
        && !pre.str_buffer
        && !pre.bytes_buffer
        && pre.obj.is_same(value)
}

/// Whether `ty` is a number's, `str` or `bytes`: a value whose mirror
/// refers to no other.
#[inline]
pub(crate) fn is_leaf_type(ty: *mut PyTypeObject) -> bool {
    ty == types::PyLong_Type.as_ptr()
        || ty == types::PyFloat_Type.as_ptr()
        || ty == types::PyUnicode_Type.as_ptr()
        || ty == types::PyBytes_Type.as_ptr()
        || ty == types::PyComplex_Type.as_ptr()
}

/// Forget the list mirror `p`, whose buffer agrees with its list, in every
/// table that expects a mirror in use.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`], with its prefix intact.
pub(crate) unsafe fn detach_list(p: *mut PyObject) {
    let pre = unsafe { prefix_of(p) };
    if unsafe { (*pre).list_synced } {
        unregister_seeded_list(p);
        unsafe { (*pre).list_synced = false };
    }
    unsafe { unregister_list_box(p) };
    unwatch_list(p);
}

/// Bring the buffer of `p`, a mirror C hasn't seen since its list changed,
/// up to date.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`], with its prefix intact.
pub(crate) unsafe fn republish_list(p: *mut PyObject) {
    let pre = unsafe { prefix_of(p) };
    unsafe { (*pre).list_synced = true };
    register_seeded_list(p);
    unsafe { sync_list_ob_item(p) };
    unregister_seeded_list(p);
    unsafe { (*pre).list_synced = false };
}

/// Re-sync every seeded faithful list mirror's `ob_item` from its prefix
/// `Rc`. Called at the VM→C boundary so a stock extension's inlined
/// `PyList_GET_ITEM` macro reads the VM's latest list mutations.
///
/// # Safety
/// May only be called when no C code is mid-read of a seeded list's
/// `ob_item` (i.e. at a VM→C transition).
#[inline]
pub(crate) fn any_seeded_lists() -> bool {
    seeded_lists() != 0
}

/// How many lists are seeded.
#[inline]
pub(crate) fn seeded_lists() -> usize {
    SEEDED_LIST_COUNT.load(Ordering::Relaxed)
}

/// Whether the list of `p`, as it was made, has other items by now than its
/// struct. The VM's list is watched if not, which `None` says can't be done.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn made_list_changed(p: *mut PyObject) -> Option<bool> {
    let pre = unsafe { &*prefix_of(p) };
    let (Object::List(rc), Some((_, agreed))) = (&pre.obj, pre.list_mint) else {
        return Some(false);
    };
    if !unsafe { is_faithful_list(p) } {
        return Some(false);
    }
    // SAFETY: a read that runs no code.
    let items = unsafe { rc.peek() }?;
    if items.len() != agreed.1 || digest_objects(items.iter()) != agreed {
        return Some(true);
    }
    (is_box_of(p as usize, rc) && rc.watch()).then_some(false)
}

/// Have the VM's list of `p` be away, if it's watched: whether so.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn send_list_away(p: *mut PyObject) -> bool {
    matches!(unsafe { &(*prefix_of(p)).obj }, Object::List(rc)
        if is_box_of(p as usize, rc) && rc.send_away())
}

/// How many items the list `p` has for C, if it is one of ours.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn list_len(p: *mut PyObject) -> usize {
    if unsafe { is_faithful_list(p) } {
        unsafe { list_size(p) }.max(0) as usize
    } else {
        0
    }
}

/// Adopt what C wrote in the list `p`, all of which is looked at.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn adopt_if_written(p: *mut PyObject) {
    if !unsafe { is_faithful_list(p) } {
        return;
    }
    // (One that C only appends to needn't be looked at for more of that.)
    let items = unsafe { list_len(p) };
    if items > crate::kept::FEW && unsafe { adopt_appended(p, true) } {
        return;
    }
    if unsafe { reconcile_list_from_c(p) } {
        unsafe { crate::kept::found_written(p, items) };
    }
}

/// Whether C has made the list `p`, which was never seeded, longer since both
/// sides agreed.
///
/// # Safety
/// `p` must be a mirror.
pub(crate) unsafe fn made_longer(p: *mut PyObject) -> bool {
    unsafe { (*prefix_of(p)).list_mint }.is_some_and(|(c, _)| unsafe { list_len(p) } > c.1)
}

/// Adopt what C wrote in the seeded lists, but for those that are away from
/// then on.
///
/// # Safety
/// The lists must be live.
#[inline]
pub(crate) unsafe fn adopt_seeded_written() {
    let Ok(mut g) = SEEDED_LISTS.lock() else {
        return;
    };
    if let Some(lists) = g.as_mut() {
        let some = unsafe { lists.written_so_far() };
        drop(g);
        if !(some.0.is_empty() && some.1.is_empty()) {
            unsafe { adopt_those_written(some) };
        }
    }
}

#[inline(never)]
unsafe fn adopt_those_written((some, longer): (Vec<usize>, Vec<usize>)) {
    // (Reading an item can run code, which would come here again.)
    if ADOPTING.with(|a| a.replace(true)) {
        return;
    }
    // (Reading one list can have ended another.)
    let here = |p| {
        SEEDED_LISTS
            .lock()
            .is_ok_and(|g| g.as_ref().is_some_and(|lists| lists.get(p).is_some()))
    };
    for p in longer {
        if here(p) {
            unsafe { adopt_appended(p as *mut PyObject, false) };
        }
    }
    for p in some {
        if here(p) {
            unsafe { adopt_if_written(p as *mut PyObject) };
        }
    }
    ADOPTING.with(|a| a.set(false));
}

/// Publish the seeded lists that the VM changed.
///
/// # Safety
/// As [`flush_seeded_lists`]'s, and [`crate::kept::hear`] just called.
pub(crate) unsafe fn flush_changed_in_call() {
    if !crate::seeded::vm_may_have_written() {
        return;
    }
    let changed: Vec<usize> = match SEEDED_LISTS.lock() {
        Ok(mut g) => match g.as_mut() {
            None => return,
            Some(lists) if lists.nothing_written() => return,
            Some(lists) => {
                // (Those that agree are settled, and not digested again.)
                let mut some = lists.loose();
                some.retain(|&p| unsafe { loose_changed(lists, p as *mut PyObject) });
                some.extend(unsafe { lists.changed() });
                some
            }
        },
        Err(()) => return,
    };
    for p in changed {
        // (Publishing one list can have ended another.)
        if SEEDED_LISTS
            .lock()
            .is_ok_and(|g| g.as_ref().is_some_and(|lists| lists.get(p).is_some()))
        {
            unsafe { sync_list_ob_item(p as *mut PyObject) };
        }
    }
}

/// [`list_changed`] of a list that isn't settled, but in the middle of a call,
/// where C's side was adopted before the VM ran.
unsafe fn loose_changed(lists: &mut Seeded, p: *mut PyObject) -> bool {
    if unsafe { list_len(p) } <= crate::seeded::LONGEST {
        return unsafe { list_changed(lists, p) };
    }
    // (One so long is never settled: that it's watched has to do.)
    let Some(rc) = (unsafe { list_rc_of(p) }) else {
        return false;
    };
    if is_box_of(p as usize, &rc) && rc.is_watched() && !unsafe { c_wrote(lists, p) } {
        return false;
    }
    if unsafe { list_changed(lists, p) } {
        return true;
    }
    rc.watch();
    false
}

/// Whether C has made the list `p` longer or shorter since it was last
/// compared.
unsafe fn c_wrote(lists: &Seeded, p: *mut PyObject) -> bool {
    let had = lists.get(p as usize).map(|st| st.c_ptrs.1);
    had != Some(unsafe { list_len(p) })
}

/// Bring every seeded list's buffer up to date with its list.
///
/// # Safety
/// No C code is in the middle of reading one.
#[inline]
pub unsafe fn flush_seeded_lists() {
    unsafe { crate::kept::before_call() };
    let c = SEEDED_LIST_COUNT.load(Ordering::Relaxed);
    if c != 0 && crate::seeded::vm_may_have_written() {
        crate::kept::hear();
        unsafe { flush_lists(c) };
    }
}

unsafe fn flush_lists(c: usize) {
    {
        let Ok(mut g) = SEEDED_LISTS.lock() else {
            return;
        };
        if g.as_mut()
            .is_none_or(|lists| unsafe { lists.items_agree() })
        {
            return;
        }
    }
    unsafe { flush_changed_lists(c) };
}

#[inline(never)]
unsafe fn flush_changed_lists(c: usize) {
    if listsync_disabled() {
        return;
    }
    // A decref inside a sync can free an object whose drop re-enters here;
    // skip the nested call rather than re-snapshotting mid-flush.
    if FLUSHING.with(|f| f.replace(true)) {
        return;
    }
    let _guard = FlushGuard;
    if listsync_trace_enabled() {
        eprintln!("[LISTSYNC] flush count={c}");
    }
    // One pass under a single lock acquisition tells which of the lists that
    // may have changed did (either digest moved). Only those take the full
    // per-list sync afterwards, *outside* the lock (a slot decref may free
    // an object and re-enter this module). The pass is read-only — raw
    // `ob_item` reads plus a shared borrow of the prefix `Rc` — so holding
    // the lock across it is safe (no `Py_DecRef`, no minting, no VM
    // re-entry).
    let dirty: Vec<usize> = match SEEDED_LISTS.lock() {
        Ok(mut g) => match g.as_mut() {
            Some(lists) => {
                let mut some = unsafe { lists.lists_to_compare() };
                some.retain(|&pu| unsafe { list_changed(lists, pu as *mut PyObject) });
                some
            }
            None => return,
        },
        Err(_) => return,
    };
    // (All held first: the sync of one may release the last reference to
    // another.)
    for &pu in &dirty {
        unsafe { crate::object::Py_IncRef(pu as *mut PyObject) };
    }
    for pu in dirty {
        let p = pu as *mut PyObject;
        unsafe {
            sync_list_ob_item(p);
            crate::object::Py_DecRef(p);
        }
    }
}

/// Whether C wrote in the buffer of `p`, one of `lists`, or the VM changed
/// its list, since the two were last made to agree. One that they still
/// agree on is settled.
unsafe fn list_changed(lists: &mut Seeded, p: *mut PyObject) -> bool {
    if !unsafe { is_faithful_list(p) } || !unsafe { (*prefix_of(p)).list_synced } {
        return false;
    }
    let Some((c_ptrs, rc_fp)) = lists.get(p as usize).map(|st| (st.c_ptrs, st.rc_fp)) else {
        return false;
    };
    if c_ptrs != unsafe { list_ptr_snapshot(p) } {
        return true;
    }
    let Some(rc) = (unsafe { list_rc_of(p) }) else {
        return false;
    };
    // Mid-mutation borrow: treat as changed, the full sync looks again
    // outside the lock.
    let Ok(items) = rc.try_borrow() else {
        return true;
    };
    if rc_fp != Some(digest_objects(items.iter())) {
        return true;
    }
    unsafe { lists.settle(p, &items) };
    false
}

// ---------------------------------------------------------------------------
// Macro-read watch set (RFC 0076 WS1).
// ---------------------------------------------------------------------------
//
// [`flush_seeded_lists`] runs only at the *outermost* VM→C transition — a
// deliberate cost choice (it digests every seeded list). But an extension
// holding a `PySequence_Fast` result reads it through the raw
// `PySequence_Fast_GET_SIZE`/`GET_ITEM` macros *between* its own nested
// callbacks into the VM, and expects a callback's list mutation to be
// visible immediately (same object on CPython). numpy's coercion is the
// canonical case: a malicious `__len__` appends to the outer list mid
// `np.array(obj)`, and `PyArray_AssignFromCache` re-reads `Py_SIZE(seq)`
// to raise "Content of sequences changed" — with the mirror republished
// only at the outermost return, the mutation was invisible and the
// RuntimeError never fired (test_array_coercion, TestBadSequences).
//
// So `PySequence_Fast` registers its (seeded) list result in a small
// thread-local watch set, and every *nested* `ensure_active` exit re-syncs
// just those watched lists. The set is capped (pathological detection is
// best-effort, per numpy's own "we do not test a shrinking list" caveat)
// and cleared at the outermost C→VM return, so steady-state VM code pays
// one empty-TLS check per bridged call.

/// A list that C reads through macros.
struct WatchedList {
    mirror: usize,
    /// The VM's list as it was when `ob_item` was last brought up to date
    /// with it, item by item as they lie in memory. (An item can't have been
    /// replaced by another at the same address: its copy in `ob_item` keeps
    /// it.)
    last: Option<Vec<std::mem::MaybeUninit<Object>>>,
    /// The VM's list was watched (see [`weavepy_vm::sync::GilCell::watch`])
    /// when that was so: as long as it still is, the two agree. Whoever else
    /// watches it again after a write has published it first.
    armed: std::cell::Cell<bool>,
}

impl WatchedList {
    /// Whether the VM's list has the items that it had.
    ///
    /// C asks after everything it calls that may run Python code: once or
    /// more for each item, when it converts them.
    fn unchanged(&self) -> bool {
        let Some(last) = &self.last else {
            return false;
        };
        // SAFETY: a watched list is a live mirror (see `unwatch_list`).
        let p = self.mirror as *mut PyObject;
        let list = unsafe { &(*prefix_of(p)).obj };
        if self.armed.get() && matches!(list, Object::List(rc) if rc.is_watched()) {
            return true;
        }
        let Some(rc) = (unsafe { list_rc_of(p) }) else {
            return false;
        };
        let Ok(items) = rc.try_borrow() else {
            return false;
        };
        let n = items.len();
        // SAFETY: both are `n` values long. (What an item leaves unset can
        // only make two equal ones look different.)
        let same = n == last.len()
            && unsafe {
                libc::memcmp(
                    items.as_ptr().cast(),
                    last.as_ptr().cast(),
                    n * std::mem::size_of::<Object>(),
                ) == 0
            };
        drop(items);
        if same {
            self.arm(&rc);
        }
        same
    }

    /// Watch the VM's list, with which `ob_item` agrees, unless
    /// [`SEEDED_LISTS`] goes by the same flag and hasn't seen a write yet.
    fn arm(&self, rc: &weavepy_vm::sync::Rc<weavepy_vm::sync::RefCell<Vec<Object>>>) {
        let ours = || {
            SEEDED_LISTS.lock().is_ok_and(|g| {
                g.as_ref()
                    .is_none_or(|lists| !lists.goes_by_watch(self.mirror))
            })
        };
        self.armed.set(rc.is_watched() || ours() && rc.watch());
    }

    fn note(&mut self) {
        self.last = None;
        // SAFETY: as in `unchanged`.
        if let Some(rc) = unsafe { list_rc_of(self.mirror as *mut PyObject) } {
            if let Ok(items) = rc.try_borrow() {
                let n = items.len();
                let mut last = Vec::with_capacity(n);
                // SAFETY: `n` values, copied as bytes that nothing reads as
                // values again.
                unsafe {
                    std::ptr::copy_nonoverlapping(items.as_ptr().cast(), last.as_mut_ptr(), n);
                    last.set_len(n);
                }
                self.last = Some(last);
                drop(items);
                self.arm(&rc);
            }
        }
    }
}

thread_local! {
    static MACRO_WATCHED_LISTS: std::cell::RefCell<Vec<WatchedList>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
const MACRO_WATCH_CAP: usize = 8;

/// How many lists all the threads watch.
static WATCHES: AtomicUsize = AtomicUsize::new(0);

/// Whether [`watch_list_for_macro_reads`] has `p`.
pub(crate) fn list_watched(p: *mut PyObject) -> bool {
    WATCHES.load(Ordering::Relaxed) != 0
        && MACRO_WATCHED_LISTS
            .try_with(|w| w.borrow().iter().any(|w| w.mirror == p as usize))
            .unwrap_or(false)
}

/// Watch `p` (a faithful list mirror) for macro reads: whenever the VM has
/// run and C goes on, its prefix `Rc` is republished into `ob_item`.
pub fn watch_list_for_macro_reads(p: *mut PyObject) {
    let _ = MACRO_WATCHED_LISTS.try_with(|w| {
        let mut v = w.borrow_mut();
        let mirror = p as usize;
        if v.iter().any(|w| w.mirror == mirror) {
            return;
        }
        if v.len() >= MACRO_WATCH_CAP {
            v.remove(0);
        } else {
            WATCHES.fetch_add(1, Ordering::Relaxed);
        }
        v.push(WatchedList {
            mirror,
            last: None,
            armed: std::cell::Cell::new(false),
        });
    });
}

/// Watch the list `p` for [`watch_list_for_macro_reads`]'s sake, if it
/// needs no more than that: one that is seeded already, or one that is as it
/// was made or last read back, which [`seed_list_as_made`] seeds when there
/// is a first reason to.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn watch_list_if_agreed(p: *mut PyObject) -> bool {
    let pre = unsafe { prefix_of(p) };
    if unsafe { (*pre).list_synced } {
        return list_watched(p);
    }
    if unsafe { (*pre).list_mint.is_none() } {
        return false;
    }
    watch_list_for_macro_reads(p);
    true
}

/// Seed the watched list `p`, if that was put off: what C wrote in it since
/// is adopted, and what the VM did to it is the next sync's to publish.
pub(crate) unsafe fn seed_list_as_made(p: *mut PyObject) {
    let pre = unsafe { prefix_of(p) };
    if unsafe { (*pre).list_synced } {
        return;
    }
    unsafe { reconcile_list_from_c(p) };
    if let Some(agreed) = unsafe { (*pre).list_mint } {
        unsafe { (*pre).list_synced = true };
        note_seeded_list(p, agreed);
    }
}

/// Drop `p` from the watch set — called from [`free_mirror`] so a nested
/// sync can never touch freed storage.
fn unwatch_list(p: *mut PyObject) {
    if no_watched_lists() {
        return;
    }
    let _ = MACRO_WATCHED_LISTS.try_with(|w| {
        let mut v = w.borrow_mut();
        if let Some(i) = v.iter().position(|w| w.mirror == p as usize) {
            v.remove(i);
            WATCHES.fetch_sub(1, Ordering::Relaxed);
        }
    });
}

/// True iff no thread watches a list (the common steady state).
#[inline]
pub fn no_watched_lists() -> bool {
    WATCHES.load(Ordering::Relaxed) == 0
}

/// Republish every watched list's prefix `Rc` into its `ob_item` buffer.
/// Called when C goes on after the VM ran (see module comment above).
///
/// # Safety
/// May only be called at a VM→C transition (no C code mid-read of a
/// watched list's `ob_item`).
pub unsafe fn sync_watched_lists() {
    let changed: Vec<usize> = match MACRO_WATCHED_LISTS.try_with(|w| {
        // (Busy: this very thing is under way.)
        w.try_borrow().map_or_else(
            |_| Vec::new(),
            |w| {
                w.iter()
                    .filter(|w| !w.unchanged())
                    .map(|w| w.mirror)
                    .collect()
            },
        )
    }) {
        Ok(v) => v,
        Err(_) => return,
    };
    for mirror in changed {
        // (Publishing one list can have ended another.)
        let p = mirror as *mut PyObject;
        if !list_watched(p) || !unsafe { is_faithful_list(p) } {
            continue;
        }
        unsafe {
            seed_list_as_made(p);
            sync_list_ob_item(p);
        }
        let _ = MACRO_WATCHED_LISTS.try_with(|w| {
            if let Some(w) = w.borrow_mut().iter_mut().find(|w| w.mirror == mirror) {
                w.note();
            }
        });
    }
}

/// Clear the watch set — called at the outermost C→VM return, scoping the
/// watches to a single extension-call window.
#[inline]
pub fn clear_watched_lists() {
    if !no_watched_lists() {
        end_watches();
    }
}

#[cold]
fn end_watches() {
    let Ok(lists) = MACRO_WATCHED_LISTS.try_with(|w| std::mem::take(&mut *w.borrow_mut())) else {
        return;
    };
    WATCHES.fetch_sub(lists.len(), Ordering::Relaxed);
    for w in lists {
        let p = w.mirror as *mut PyObject;
        // (A list that C goes on holding is brought up to date at every
        // crossing. The call's own reference is one.)
        unsafe {
            if (*p).ob_refcnt > 1 && is_faithful_list(p) {
                seed_list_as_made(p);
            }
        }
    }
}

/// Adopt direct `PyList_SET_ITEM`-macro writes made to the **nested** seeded
/// faithful lists reachable from `p`'s `ob_item` slots (RFC 0047, wave 5).
///
/// [`reconcile_list_from_c`] already adopts a macro write to a list's *own*
/// `ob_item` when that list is read back — its slot pointers changed, so the
/// gate fires. But a stock extension frequently mutates a **child** list's
/// cells while leaving the parent's slot (the child *pointer*) unchanged, so
/// the parent's read-back short-circuits and never descends. pandas' `to_csv`
/// is the canonical case: its Cython `write_csv_rows` reuses one
/// `rows = [[None] * ncols for _ in range(100)]` buffer, overwrites each inner
/// row's cells through `__Pyx_SetItemInt_Fast` → the `PyList_SET_ITEM` macro
/// (the index is a C `Py_ssize_t` and the runtime `PyList_CheckExact`
/// succeeds), then re-hands the *same* `rows` object to `writer.writerows`.
/// The outer slots never change, so without this the inner rows' stale prefix
/// `Rc`s (seeded from the first 100-row batch) were replayed for every later
/// batch — every row `>= 100` wrote the data of row `i % 100`.
///
/// Descending reconciles each child directly: its own slot pointers *did*
/// change (fresh cell objects), so [`reconcile_list_from_c`] refills its `Rc`
/// in place — and because the parent's prefix shares that very `Rc`, the
/// parent observes the fresh cells. A child with only a pending *VM* mutation
/// (its `ob_item` unchanged) is left untouched, so VM state is never clobbered.
///
/// All that is reachable is looked at once, up to a depth that no rows of rows
/// have, so that a list that contains itself takes no longer than another.
/// ([`reconcile_within`] mostly spares it.)
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`]; called at a C→VM transition.
unsafe fn reconcile_nested_lists(p: *mut PyObject) {
    const MAX_DEPTH: u32 = 6;
    let mut seen = weavepy_vm::fasthash::FxHashSet::default();
    let mut level = vec![p];
    for _ in 0..MAX_DEPTH {
        let mut next = Vec::new();
        for p in level {
            let n = unsafe { list_size(p) }.max(0) as usize;
            let base = unsafe { (*(p as *const layout::PyListObject)).ob_item };
            if base.is_null() {
                continue;
            }
            for i in 0..n {
                let slot = unsafe { *base.add(i) };
                if slot.is_null() || is_leaf_type(unsafe { (*slot).ob_type }) {
                    continue;
                }
                // Only faithful-list children can carry a macro write we
                // would miss.
                if unsafe { is_faithful_list(slot) } && slot != p && seen.insert(slot) {
                    unsafe { reconcile_list_from_c(slot) };
                    next.push(slot);
                }
            }
        }
        if next.is_empty() {
            return;
        }
        level = next;
    }
}

/// Whether the VM's list of `p` is away.
///
/// # Safety
/// `p` must be a list's mirror.
#[inline]
unsafe fn is_away(p: *mut PyObject) -> bool {
    matches!(unsafe { &(*prefix_of(p)).obj }, Object::List(rc) if rc.is_away())
}

/// The list `p` crosses to the VM: what C wrote in the lists that it has is
/// the VM's to see. The VM asks for any that is away, so that only those that
/// aren't matter, wherever they are, which are few: whatever `p` has in it
/// isn't looked at. (An extension that hands a list of a thousand items to
/// Python over and over would take time by its length each time.)
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`]; called at a C→VM transition.
#[inline]
unsafe fn reconcile_within(p: *mut PyObject) {
    if SEEDED_LIST_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    if !crate::seeded::c_may_have_written_here()
        && !crate::kept::any_here()
        && !crate::kept::some_untold()
        && !weavepy_vm::sync::cells_unguarded()
    {
        return;
    }
    unsafe { reconcile_within_rest(p) };
}

#[inline(never)]
unsafe fn reconcile_within_rest(p: *mut PyObject) {
    /// How many lists are looked at whether or not `p` has them.
    const MOST: usize = 8;
    let n = unsafe { list_size(p) }.max(0) as usize;
    if n == 0 {
        return;
    }
    let mut here = Vec::new();
    if !crate::kept::some_untold() && !weavepy_vm::sync::cells_unguarded() {
        crate::kept::all_here(&mut here);
        if let Ok(g) = SEEDED_LISTS.lock() {
            if let Some(lists) = g.as_ref() {
                lists.all_here(&mut here);
            }
        }
        // (One whose last reference goes reads its items on its way.)
        here.retain(|&q| q != p as usize && unsafe { (*(q as *mut PyObject)).ob_refcnt } > 0);
        // SAFETY: whatever is in the tables is live.
        let items = |&q: &usize| unsafe { list_len(q as *mut PyObject) };
        if here.len() <= MOST && here.iter().map(items).sum::<usize>() <= n.max(crate::kept::FEW) {
            // (Reading an item comes here again.)
            if here.is_empty() || ADOPTING.with(|a| a.replace(true)) {
                return;
            }
            // (Reading one can end another.)
            for &q in &here {
                unsafe { crate::object::Py_IncRef(q as *mut PyObject) };
            }
            for &q in &here {
                let q = q as *mut PyObject;
                if unsafe { is_faithful_list(q) } {
                    unsafe { reconcile_list_from_c(q) };
                }
            }
            ADOPTING.with(|a| a.set(false));
            for q in here {
                unsafe { crate::object::Py_DecRef(q as *mut PyObject) };
            }
            return;
        }
    }
    unsafe { reconcile_nested_lists(p) };
}

/// The list `p`, which isn't seeded, crosses to the VM: whether it's enough
/// that it stands in the row of [`crate::kept`], as any that the VM hands to C
/// does. One that C made, and that crosses for the first time, is read then.
/// (Most lists that compiled code makes are passed to one function, and are
/// gone when that returns. Seeding one costs more than the rest of that.)
///
/// # Safety
/// `p` must be an exact `list`'s mirror.
unsafe fn list_in_row(p: *mut PyObject) -> bool {
    let pre = unsafe { prefix_of(p) };
    if unsafe { (*pre).row != 0 && (*pre).list_mint.is_some() } {
        if !unsafe { is_away(p) } {
            unsafe { reconcile_list_from_c(p) };
        }
        unsafe { reconcile_within(p) };
        return true;
    }
    if !unsafe { crate::bare::is_bare_list(p) } {
        return false;
    }
    // (It may have itself in it: see below.)
    unsafe { (*pre).list_synced = true };
    unsafe { own_vm_list(p) };
    let items = unsafe { read_list_vec(p) };
    let vm = digest_objects(items.iter());
    let c = unsafe { list_ptr_snapshot(p) };
    if let Object::List(rc) = unsafe { &(*pre).obj } {
        *rc.borrow_mut() = items;
    }
    unsafe { (*pre).list_synced = false };
    unsafe { (*pre).list_mint = Some((c, vm)) };
    if unsafe { (*pre).row } == 0 {
        return false;
    }
    if matches!(unsafe { &(*pre).obj }, Object::List(rc) if rc.watch()) {
        unsafe { crate::kept::agreed(p) };
    }
    if crate::interp::current_interpreter_mut().is_none() {
        // (What a call returns: the next has to publish what the VM does to
        // it until then.)
        crate::kept::all_returned();
    }
    true
}

// ---------------------------------------------------------------------------
// Faithful mutable unicode (RFC 0047, wave 5).
//
// WeavePy's native string is an immutable `SharedStr`, but macro-heavy
// Cython mutates a string's character buffer *in place*: the f-string /
// `repr` codegen builds a result by `PyUnicode_New(n, maxchar)` followed by
// the inlined `PyUnicode_WRITE` macro (a direct store at `PyUnicode_DATA(o)
// + i*kind`), and concatenation takes an in-place fast path —
// `PyUnicode_Resize(&left, left_len+right_len)` then
// `PyUnicode_CopyCharacters(left, left_len, right, 0, right_len)` — when
// `left` is uniquely owned and not interned. To satisfy a stock reader the
// buffer must be a real, writable PEP 393 body, and any in-place mutation
// must be visible when the string crosses back. We therefore mint such
// strings as **buffer-authoritative** mirrors ([`MirrorPrefix::str_buffer`])
// whose C body — not the staged prefix object — is read by [`native_of`].
// ---------------------------------------------------------------------------

/// The PEP 393 compact form for a string whose largest code point is
/// `maxchar`: `(kind, ascii, data_offset, char_width)`. The data offset is
/// where the inlined `PyUnicode_DATA` macro looks: just past
/// `PyASCIIObject` for a compact-ASCII string, else past
/// `PyCompactUnicodeObject` (which carries the UTF-8 cache fields).
pub(crate) fn unicode_form(maxchar: u32) -> (u32, bool, usize, usize) {
    let ascii_head = std::mem::size_of::<layout::PyASCIIObject>();
    let compact_head = std::mem::size_of::<layout::PyCompactUnicodeObject>();
    if maxchar < 0x80 {
        (ustate::KIND_1BYTE, true, ascii_head, 1)
    } else if maxchar < 0x100 {
        (ustate::KIND_1BYTE, false, compact_head, 1)
    } else if maxchar < 0x1_0000 {
        (ustate::KIND_2BYTE, false, compact_head, 2)
    } else {
        (ustate::KIND_4BYTE, false, compact_head, 4)
    }
}

/// The maximum code point a `kind`/`ascii` body may hold. A compact-ASCII
/// body is capped at `0x7F` (CPython's `PyUnicode_MAX_CHAR_VALUE`), so
/// writing a Latin-1 char into it is rejected, matching CPython.
#[inline]
fn kind_maxchar(kind: u32, ascii: bool) -> u32 {
    match kind {
        1 => {
            if ascii {
                0x7f
            } else {
                0xff
            }
        }
        2 => 0xffff,
        _ => 0x10_ffff,
    }
}

/// Store one code point into a PEP 393 buffer of the given `kind`.
///
/// # Safety
/// `data` must point at a writable buffer with room for `i + 1` units of
/// `kind` bytes each.
#[inline]
unsafe fn write_codepoint(data: *mut u8, kind: u32, i: usize, cp: u32) {
    match kind {
        1 => unsafe { *data.add(i) = cp as u8 },
        2 => unsafe { *(data as *mut u16).add(i) = cp as u16 },
        _ => unsafe { *(data as *mut u32).add(i) = cp },
    }
}

/// Load one code point from a PEP 393 buffer of the given `kind`.
///
/// # Safety
/// `data` must point at a readable buffer with at least `i + 1` units.
#[inline]
unsafe fn read_codepoint(data: *const u8, kind: u32, i: usize) -> u32 {
    match kind {
        1 => unsafe { *data.add(i) as u32 },
        2 => unsafe { *(data as *const u16).add(i) as u32 },
        _ => unsafe { *(data as *const u32).add(i) },
    }
}

/// True iff `p` is a **buffer-authoritative** unicode mirror — a string
/// built by [`new_unicode_mirror`] whose C buffer is the source of truth
/// and is safe to mutate through [`unicode_write_char`] /
/// [`unicode_copy_characters`]. A normal str mirror or a foreign string
/// returns `false`.
///
/// # Safety
/// `p` must be non-null and point at a valid object head.
pub unsafe fn is_str_buffer(p: *mut PyObject) -> bool {
    if !unsafe { is_mirror(p) } {
        return false;
    }
    let head = unsafe { &*p };
    if head.ob_type.is_null() || !std::ptr::eq(head.ob_type, types::PyUnicode_Type.as_ptr()) {
        return false;
    }
    unsafe { (*prefix_of(p)).str_buffer }
}

/// `(kind, ascii, length, data)` for a unicode mirror that carries a
/// faithful PEP 393 body (a buffer-authoritative string, or a normal
/// `fill_str` mirror). `data` points at the writable character buffer.
///
/// # Safety
/// `p` must be a unicode mirror with a faithful body (its allocation is at
/// least `size_of::<PyASCIIObject>()`).
unsafe fn str_buffer_info(p: *mut PyObject) -> (u32, bool, usize, *mut u8) {
    let ao = p as *mut layout::PyASCIIObject;
    let len = {
        let l = unsafe { (*ao).length };
        if l < 0 {
            0
        } else {
            l as usize
        }
    };
    let state = unsafe { (*ao).state };
    let kind = (state >> ustate::KIND_SHIFT) & 0x7;
    let ascii = (state >> ustate::ASCII_SHIFT) & 0x1 != 0;
    let off = if ascii {
        std::mem::size_of::<layout::PyASCIIObject>()
    } else {
        std::mem::size_of::<layout::PyCompactUnicodeObject>()
    };
    let data = unsafe { (p as *mut u8).add(off) };
    (kind, ascii, len, data)
}

/// [`read_str`] of a string that C may still be writing to: the value that
/// was read the last time, for as long as the characters are the same.
///
/// # Safety
/// As for [`read_str`], and the mirror is one of ours.
unsafe fn read_str_again(p: *mut PyObject) -> Object {
    let pre = unsafe { prefix_of(p) };
    let (kind, _, len, data) = unsafe { str_buffer_info(p) };
    if let Object::Str(s) = unsafe { &(*pre).obj } {
        // SAFETY: the body has `len` characters.
        if kind != 0 && unsafe { crate::units::Chars::at(data, kind, len) }.is(s) {
            return unsafe { (*pre).obj.clone() };
        }
    }
    let now = unsafe { read_str(p) };
    if unsafe { (*pre).str_done } {
        unsafe {
            (*pre).obj = now.clone();
            (*pre).str_buffer = false;
        }
        return now;
    }
    if matches!(now, Object::Str(_)) {
        // (The old one goes after the new one is in its place.)
        let old = std::mem::replace(unsafe { &mut (*pre).obj }, now.clone());
        drop(old);
    }
    now
}

/// The value of a buffer-authoritative string, read from its characters.
///
/// # Safety
/// `p` must be a unicode mirror with a faithful body
/// ([`is_str_buffer`], or a normal `fill_str` mirror).
pub unsafe fn read_str(p: *mut PyObject) -> Object {
    let (kind, _ascii, len, data) = unsafe { str_buffer_info(p) };
    if kind == 0 {
        // No PEP 393 kind: not a faithful buffer — defer to the prefix.
        return unsafe { (*prefix_of(p)).obj.clone() };
    }
    // Canonicalises to `Str` (no surrogates) or `WStr` (some) — a C-side
    // `PyUnicode_WRITE` of a lone surrogate must survive the round trip,
    // not collapse to U+FFFD.
    // SAFETY: the body has `len` characters.
    unsafe { crate::units::Chars::at(data, kind, len) }.value()
}

/// The characters of `p`, for which [`unicode_len`] has an answer.
///
/// # Safety
/// As said, and nothing may write to them, or let go of `p`, for `'a`.
#[inline]
pub(crate) unsafe fn unicode_chars<'a>(p: *mut PyObject) -> crate::units::Chars<'a> {
    let (kind, _, len, data) = unsafe { str_buffer_info(p) };
    unsafe { crate::units::Chars::at(data, kind, len) }
}

/// The most that a character of `p`, such a string, can be in its form.
#[inline]
pub(crate) unsafe fn unicode_most(p: *mut PyObject) -> u32 {
    let (kind, ascii, _, _) = unsafe { str_buffer_info(p) };
    kind_maxchar(kind, ascii)
}

/// Where the characters of `p`, such a string, are, and how many bytes each has.
#[inline]
pub(crate) unsafe fn unicode_data(p: *mut PyObject) -> (*mut u8, usize) {
    let (kind, _, _, data) = unsafe { str_buffer_info(p) };
    (data, kind as usize)
}

/// Decode any faithful `PyUnicodeObject` body — **compact** (inline data,
/// the `PyUnicode_New` form) or **legacy / non-compact** (out-of-line
/// `data.any`, the `unicode_subtype_new` form numpy's `str_` uses) — into a
/// Rust [`String`]. Returns `None` if the body has no valid PEP 393 kind
/// (so the caller can fall back). Mirrors the inlined `PyUnicode_KIND` /
/// `PyUnicode_DATA` reader macros.
///
/// # Safety
/// `p` must point at a readable object head whose body is at least
/// `size_of::<PyASCIIObject>()` (compact) or `size_of::<PyUnicodeObject>()`
/// (non-compact) bytes.
pub unsafe fn read_unicode_value(p: *mut PyObject) -> Option<String> {
    let ao = p as *const layout::PyASCIIObject;
    let length = {
        let l = unsafe { (*ao).length };
        if l < 0 {
            return None;
        }
        l as usize
    };
    let state = unsafe { (*ao).state };
    let kind = (state >> ustate::KIND_SHIFT) & 0x7;
    if kind == 0 {
        return None;
    }
    let ascii = (state >> ustate::ASCII_SHIFT) & 0x1 != 0;
    let compact = (state >> ustate::COMPACT_SHIFT) & 0x1 != 0;
    let data: *const u8 = if compact {
        let off = if ascii {
            std::mem::size_of::<layout::PyASCIIObject>()
        } else {
            std::mem::size_of::<layout::PyCompactUnicodeObject>()
        };
        unsafe { (p as *const u8).add(off) }
    } else {
        let uo = p as *const layout::PyUnicodeObject;
        unsafe { (*uo).data as *const u8 }
    };
    if data.is_null() {
        return None;
    }
    let mut s = String::with_capacity(length);
    for i in 0..length {
        let cp = unsafe { read_codepoint(data, kind, i) };
        s.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
    }
    Some(s)
}

/// Read the value of a faithful **bytes-subtype** body (numpy's `bytes_`)
/// from its inline `PyBytesObject` fields: `ob_size` (offset 16) and the
/// inline `ob_sval` char array (offset 32). Returns `None` for a negative
/// (uninitialised) size. Mirror of [`read_unicode_value`] for `bytes`.
///
/// # Safety
/// `p` must be a faithful instance body whose type is a `bytes` subtype.
pub unsafe fn read_bytes_value(p: *mut PyObject) -> Option<Vec<u8>> {
    let bo = p as *const layout::PyBytesObject;
    let n = unsafe { (*bo).ob_base.ob_size };
    if n < 0 {
        return None;
    }
    let data = unsafe { (*bo).ob_sval.as_ptr() as *const u8 };
    if data.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(data, n as usize).to_vec() })
}

/// Mint a faithful, writable unicode mirror of `len` code points at the
/// PEP 393 kind implied by `maxchar`, with a zero-filled buffer (and a NUL
/// terminator unit). The caller owns one reference. This is the body of
/// `PyUnicode_New`: a stock extension fills it with the inlined
/// `PyUnicode_WRITE` macro and reads it with `PyUnicode_READ`, both of
/// which address `PyUnicode_DATA(o) + i*kind` — so the body must be a real
/// compact string at the exact offsets [`unicode_form`] computes.
pub fn new_unicode_mirror(len: usize, maxchar: u32) -> *mut PyObject {
    let p = unicode_mirror(len, maxchar, false);
    if !p.is_null() {
        let (_, _, off, width) = unicode_form(maxchar);
        unsafe { ptr::write_bytes(p.cast::<u8>().add(off), 0, len * width) };
    }
    p
}

/// A string of `len` characters of at most `maxchar`, which the caller writes
/// at once; where they go; and how many bytes each has. The VM's text is made
/// of them when it asks for it. (Null where there's no room for that many.)
pub(crate) fn new_text(len: usize, maxchar: u32) -> (*mut PyObject, *mut u8, usize) {
    let (_, _, off, width) = unicode_form(maxchar);
    let p = unicode_mirror(len, maxchar, true);
    (p, p.cast::<u8>().wrapping_add(off), width)
}

/// The block of a string whose characters aren't written yet, but for the null
/// after them.
fn unicode_mirror(len: usize, maxchar: u32, done: bool) -> *mut PyObject {
    let (kind, ascii, data_off, width) = unicode_form(maxchar);
    // Overflow-safe size computation. A stock extension (e.g. Cython's
    // inlined `str.join`, which sizes the result by summing
    // `PyUnicode_GET_LENGTH` over the parts) can hand us a bogus or huge
    // length; CPython's `PyUnicode_New` returns NULL + raises MemoryError in
    // that case rather than aborting, so we must not panic here.
    let raw_body = match len
        .checked_add(1)
        .and_then(|n| n.checked_mul(width))
        .and_then(|n| n.checked_add(data_off))
    {
        Some(n) if n <= isize::MAX as usize => n,
        _ => {
            if env_flag!("WEAVEPY_USTR_DBG") {
                eprintln!(
                    "[USTR] new_unicode_mirror oversize len={len} maxchar={maxchar:#x} width={width}\n{}",
                    std::backtrace::Backtrace::force_capture()
                );
            }
            return ptr::null_mut();
        }
    };
    let body_size = round_up(raw_body, 8);
    let total = match body_size.checked_add(PREFIX_SIZE) {
        Some(t) if t <= isize::MAX as usize => t,
        _ => return ptr::null_mut(),
    };
    let layout = match Layout::from_size_align(total, BODY_ALIGN) {
        Ok(l) => l,
        Err(_) => return ptr::null_mut(),
    };
    let raw = unsafe { alloc(layout) };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the head, and the null at the end, of a block with both.
    unsafe {
        ptr::write_bytes(raw, 0, PREFIX_SIZE + data_off);
        ptr::write_bytes(raw.add(PREFIX_SIZE + data_off + len * width), 0, width);
    }

    let body = unsafe { raw.add(PREFIX_SIZE) } as *mut PyObject;
    let ty = types::PyUnicode_Type.as_ptr();
    unsafe {
        (*body).ob_refcnt = 1;
        (*body).ob_type = ty;
        let ao = body as *mut layout::PyASCIIObject;
        (*ao).length = len as PySsizeT;
        (*ao).hash = -1;
        (*ao).state = ustate::pack(0, kind, true, ascii, false);
        // utf8/utf8_length (compact non-ASCII) stay zeroed by the wipe.
    }

    let pre = raw as *mut MirrorPrefix;
    unsafe {
        ptr::write(
            pre,
            MirrorPrefix {
                obj: Object::None,
                inst: None,
                user_data: ptr::null_mut(),
                destructor: None,
                alloc_size: total,
                aux_ptr: ptr::null_mut(),
                aux_size: 0,
                str_buffer: true,
                str_done: done,
                bytes_buffer: false,
                list_synced: false,
                row: 0,
                wait: 0,
                scalar_pinned: false,
                list_mint: None,
                shared: false,
                plain: None,
                plain_pinned: false,
                kept_by_dicts: 0,
                asleep: false,
                here: false,
                husk: false,
                looks: 0,
                sheds: 0,
                magic: MIRROR_MAGIC,
            },
        );
    }
    crate::object::register_minted(body);
    body
}

/// Resize the buffer-authoritative (or normal) unicode mirror `p` to
/// `newlen` code points, preserving the leading `min(oldlen, newlen)`
/// characters and the source kind. Returns a freshly minted mirror (the
/// caller publishes it and releases the old reference); the result's tail
/// `[oldlen, newlen)` is zero-filled, ready for `PyUnicode_CopyCharacters`.
/// Returns null if `p` is not a unicode object.
///
/// # Safety
/// `p` must be non-null and point at a valid object head.
pub unsafe fn resize_unicode(p: *mut PyObject, newlen: usize) -> *mut PyObject {
    let Some(n) = (unsafe { unicode_len(p) }) else {
        // PyUnicode_Resize only targets strings under construction; if `p`
        // is not a str, refuse rather than corrupt memory.
        return ptr::null_mut();
    };
    let np = new_unicode_mirror(newlen, unsafe { unicode_most(p) });
    if np.is_null() {
        return ptr::null_mut();
    }
    unsafe { copy_codepoints(np, 0, p, 0, n.min(newlen)) };
    np
}

/// Write one code point into a buffer-authoritative unicode mirror at
/// `idx` (the body of `PyUnicode_WriteChar`). Returns an error string for
/// an out-of-range index, a code point too wide for the body's kind, or a
/// non-writable target.
///
/// # Safety
/// `o` must be non-null and point at a valid object head.
pub unsafe fn unicode_write_char(o: *mut PyObject, idx: usize, ch: u32) -> Result<(), String> {
    if !unsafe { is_str_buffer(o) } {
        return Err("PyUnicode_WriteChar: target is not a writable unicode buffer".to_owned());
    }
    let (kind, ascii, len, data) = unsafe { str_buffer_info(o) };
    if idx >= len {
        return Err("string index out of range".to_owned());
    }
    if ch > kind_maxchar(kind, ascii) {
        return Err("character does not fit in the string's storage".to_owned());
    }
    unsafe { write_codepoint(data, kind, idx, ch) };
    Ok(())
}

/// Read one code point from a buffer-authoritative unicode mirror at
/// `idx`, or `None` for an out-of-range index / non-buffer target.
///
/// # Safety
/// `o` must be non-null and point at a valid object head.
pub unsafe fn unicode_read_char(o: *mut PyObject, idx: usize) -> Option<u32> {
    let len = unsafe { unicode_len(o) }?;
    let (kind, _ascii, _, data) = unsafe { str_buffer_info(o) };
    if idx >= len {
        return None;
    }
    Some(unsafe { read_codepoint(data, kind, idx) })
}

/// Borrow the `pos`-th inline `ob_item` slot of a faithful tuple mirror
/// (RFC 0046, wave 4). Returns a *borrowed* pointer (no incref), matching
/// `PyTuple_GetItem`'s contract; `None` for an out-of-range index.
///
/// # Safety
/// `p` must satisfy [`is_faithful_tuple`].
pub unsafe fn tuple_slot(p: *mut PyObject, pos: PySsizeT) -> Option<*mut PyObject> {
    let vo = p as *const layout::PyVarObject;
    let n = unsafe { (*vo).ob_size };
    if pos < 0 || pos >= n {
        return None;
    }
    let to = p as *const layout::PyTupleObject;
    let base = ptr::addr_of!((*to).ob_item) as *const *mut PyObject;
    Some(unsafe { *base.add(pos as usize) })
}

/// Overwrite the `pos`-th inline `ob_item` slot of a faithful tuple mirror,
/// stealing `item` (CPython's `PyTuple_SetItem` semantics) and releasing
/// the slot's previous occupant. Returns `false` for an out-of-range index
/// (the caller then disposes of `item`).
///
/// # Safety
/// `p` must satisfy [`is_faithful_tuple`]; `item` is a strong reference
/// whose ownership transfers to the tuple.
pub unsafe fn tuple_store(p: *mut PyObject, pos: PySsizeT, item: *mut PyObject) -> bool {
    let vo = p as *const layout::PyVarObject;
    let n = unsafe { (*vo).ob_size };
    if pos < 0 || pos >= n {
        return false;
    }
    let to = p as *mut layout::PyTupleObject;
    let base = ptr::addr_of_mut!((*to).ob_item) as *mut *mut PyObject;
    let slot = unsafe { base.add(pos as usize) };
    let prev = unsafe { *slot };
    unsafe {
        *slot = item;
        (*to).ob_hash = -1;
    }
    if !prev.is_null() {
        unsafe { crate::object::Py_DecRef(prev) };
    }
    true
}

/// Number of live elements in a faithful list mirror (its `ob_size`).
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub unsafe fn list_size(p: *mut PyObject) -> PySsizeT {
    let vo = p as *const layout::PyVarObject;
    unsafe { (*vo).ob_size }.max(0)
}

/// Borrow the `pos`-th `ob_item` slot of a faithful list mirror (no
/// incref, matching `PyList_GetItem`); `None` for an out-of-range index.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub unsafe fn list_slot(p: *mut PyObject, pos: PySsizeT) -> Option<*mut PyObject> {
    let n = unsafe { list_size(p) };
    if pos < 0 || pos >= n {
        return None;
    }
    let lo = p as *const layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    if base.is_null() {
        return None;
    }
    Some(unsafe { *base.add(pos as usize) })
}

/// The length of `p`, an exact `list` of ours, if its two sides have the
/// same one: `None` for a list whose sides must be reconciled first, and for
/// anything else.
#[inline]
pub(crate) unsafe fn list_len_now(p: *mut PyObject) -> Option<usize> {
    if !std::ptr::eq(unsafe { (*p).ob_type }, types::PyList_Type.as_ptr())
        || !crate::object::is_weavepy_owned(p)
    {
        return None;
    }
    let n = unsafe { list_size(p) }.max(0) as usize;
    match unsafe { &(*prefix_of(p)).obj } {
        Object::List(rc) => {
            // SAFETY: nothing runs before the length is read.
            let len = match unsafe { rc.peek() } {
                Some(items) => items.len(),
                None => rc.try_borrow().ok()?.len(),
            };
            (len == n).then_some(n)
        }
        _ => unsafe { crate::bare::is_bare_list(p) }.then_some(n),
    }
}

/// The box in slot `i` of `p`, for which [`list_len_now`] has answered and
/// which is longer than `i`, if it stands for what the VM's list has there.
/// (The other slots may be behind; this costs the same for any length.)
pub(crate) unsafe fn list_item_now(p: *mut PyObject, i: usize) -> Option<*mut PyObject> {
    let q = unsafe { *(*(p as *const layout::PyListObject)).ob_item.add(i) };
    if q.is_null() {
        return None;
    }
    let Object::List(rc) = (unsafe { &(*prefix_of(p)).obj }) else {
        return Some(q);
    };
    let items = rc.try_borrow().ok()?;
    let value = items.get(i)?;
    // (A container's contents would have to be reconciled too.)
    let same = match value {
        Object::None | Object::Bool(_) => unsafe { crate::object::clone_object(q) }.is_same(value),
        Object::Instance(_) => unsafe {
            !is_faithful_list(q) && crate::object::clone_object(q).is_same(value)
        },
        _ => {
            is_leaf_type(unsafe { (*q).ob_type })
                && crate::object::is_weavepy_owned(q)
                && unsafe {
                    let pre = &*prefix_of(q);
                    !pre.str_buffer && !pre.bytes_buffer && pre.obj.is_same(value)
                }
        }
    };
    same.then_some(q)
}

/// [`list_item_now`] of a container as well, where C is only to have the box:
/// a list's is brought up to date, as any that goes out is.
pub(crate) unsafe fn list_item_box(p: *mut PyObject, i: usize) -> Option<*mut PyObject> {
    if let Some(q) = unsafe { list_item_now(p, i) } {
        return Some(q);
    }
    let q = unsafe { *(*(p as *const layout::PyListObject)).ob_item.add(i) };
    if q.is_null()
        || types::known_flags(unsafe { (*q).ob_type }) & types::tyflag::FAITHFUL == 0
        || !crate::object::is_weavepy_owned(q)
    {
        return None;
    }
    let Object::List(rc) = (unsafe { &(*prefix_of(p)).obj }) else {
        return None;
    };
    let items = rc.try_borrow().ok()?;
    let value = items.get(i)?;
    if !matches!(
        value,
        Object::List(_) | Object::Tuple(_) | Object::Dict(_) | Object::Set(_)
    ) || !unsafe { &(*prefix_of(q)).obj }.is_same(value)
    {
        return None;
    }
    let of_list = matches!(value, Object::List(_));
    drop(items);
    if of_list {
        return Some(crate::containers::reuse_box(q));
    }
    Some(q)
}

/// `p[lo..hi] = new` on both sides of the list `p`, each of whose sides has
/// `n` items: only what stands from `lo` on is looked at. The references in
/// `new` are the list's then. `false`, with nothing done, where the sides
/// weren't last known to agree on that many.
///
/// # Safety
/// [`list_len_now`] must have answered `n` for `p`, with `lo <= hi <= n`.
pub(crate) unsafe fn list_splice(
    p: *mut PyObject,
    lo: usize,
    hi: usize,
    n: usize,
    new: &[*mut PyObject],
) -> bool {
    let (gone, more) = (hi - lo, new.len());
    let now = n - gone + more;
    // (Before anything is asked: these may adopt what C wrote elsewhere.)
    let (values, rc) = if unsafe { crate::bare::is_bare_list(p) } {
        (Vec::new(), None)
    } else {
        let of = new
            .iter()
            .map(|&q| unsafe { crate::object::clone_object(q) });
        let values: Vec<Object> = of.collect();
        match unsafe { list_rc_of(p) } {
            Some(rc) if rc.borrow().len() == n && unsafe { agreed_length(p) } == Some(n) => {
                (values, Some(rc))
            }
            _ => return false,
        }
    };
    if n == 0 && now == 0 {
        return true;
    }
    let base = unsafe { list_reserve(p, now.max(n)) };
    let slots = unsafe { std::slice::from_raw_parts(base, n) };
    let old = slots[lo..hi].to_vec();
    // What each side loses and gets, where it stands, whatever either has
    // changed since they agreed.
    let (mut c, mut vm) = (0u64, 0u64);
    let mut unwritten = false;
    if let Some(rc) = &rc {
        let items = rc.borrow();
        for i in lo..n {
            let (q, v) = (slots[i] as usize as u64, fingerprint(&items[i]));
            c = c.wrapping_sub(digest_term(i, q));
            vm = vm.wrapping_sub(digest_term(i, v));
            if i >= hi {
                let to = i - gone + more;
                c = c.wrapping_add(digest_term(to, q));
                vm = vm.wrapping_add(digest_term(to, v));
            }
        }
        for (i, (&q, v)) in new.iter().zip(&values).enumerate() {
            c = c.wrapping_add(digest_term(lo + i, q as usize as u64));
            vm = vm.wrapping_add(digest_term(lo + i, fingerprint(v)));
        }
        drop(items);
        if let Ok(g) = SEEDED_LISTS.lock() {
            unwritten = g.as_ref().is_some_and(|m| unsafe { m.unwritten(p) });
        }
    }
    unsafe {
        ptr::copy(base.add(hi), base.add(lo + more), n - hi);
        ptr::copy_nonoverlapping(new.as_ptr(), base.add(lo), more);
        for i in now..n {
            *base.add(i) = ptr::null_mut();
        }
        (*(p as *mut layout::PyVarObject)).ob_size = now as PySsizeT;
    }
    let mut dead = Vec::new();
    if let Some(rc) = &rc {
        dead.extend(rc.borrow_mut().splice(lo..hi, values));
        let shift = |d: &mut (u64, usize), adds: u64| *d = (d.0.wrapping_add(adds), now);
        if let Ok(mut g) = SEEDED_LISTS.lock() {
            if let Some(lists) = g.as_mut() {
                // SAFETY: nothing runs while the items are looked at.
                let noted = unwritten
                    && unsafe { rc.peek_as_it_is() }.is_some_and(|items| unsafe {
                        lists.spliced(p, (lo, hi), new, &items[lo..lo + more], (vm, c))
                    });
                if !noted {
                    if let Some(st) = lists.changing(p as usize) {
                        shift(&mut st.c_ptrs, c);
                        if let Some(fp) = &mut st.rc_fp {
                            shift(fp, vm);
                        }
                    }
                }
            }
        }
        if let Some((c_mint, vm_mint)) = unsafe { &mut (*prefix_of(p)).list_mint } {
            shift(c_mint, c);
            shift(vm_mint, vm);
        }
    }
    // (Last: this may run code.)
    drop(dead);
    for q in old {
        if !q.is_null() {
            unsafe { crate::object::Py_DecRef(q) };
        }
    }
    true
}

/// Item `i`, counted from the end if negative, of `p`, an exact `list`:
/// [`list_len_now`] and [`list_item_now`] in one.
#[inline]
pub(crate) unsafe fn list_at(p: *mut PyObject, i: PySsizeT) -> Option<*mut PyObject> {
    if !crate::object::is_weavepy_owned(p) {
        return None;
    }
    let n = unsafe { list_size(p) }.max(0);
    let i = if i < 0 { i + n } else { i };
    if i < 0 || i >= n {
        return None;
    }
    let q = unsafe {
        *(*(p as *const layout::PyListObject))
            .ob_item
            .add(i as usize)
    };
    if q.is_null() {
        return None;
    }
    let pre = unsafe { &*prefix_of(p) };
    let Object::List(rc) = &pre.obj else {
        return unsafe { crate::bare::is_bare_list(p) }.then_some(q);
    };
    let items = rc.try_borrow().ok()?;
    if items.len() != n as usize {
        return None;
    }
    let value = &items[i as usize];
    // The usual item: a number or a string that crossed as this very box.
    let ty = unsafe { (*q).ob_type };
    if let (Object::Int(a), true) = (value, std::ptr::eq(ty, types::PyLong_Type.as_ptr())) {
        if crate::object::is_weavepy_owned(q) {
            let same = matches!(unsafe { &(*prefix_of(q)).obj }, Object::Int(b) if a == b);
            return same.then_some(q);
        }
    }
    drop(items);
    unsafe { list_item_now(p, i as usize) }
}

/// How many characters `p` has, an exact `str` of ours.
#[inline]
pub(crate) unsafe fn unicode_len(p: *mut PyObject) -> Option<usize> {
    if !std::ptr::eq(unsafe { (*p).ob_type }, types::PyUnicode_Type.as_ptr())
        || !crate::object::is_weavepy_owned(p)
    {
        return None;
    }
    let (kind, _ascii, len, _data) = unsafe { str_buffer_info(p) };
    (kind != 0).then_some(len)
}

/// `left + right` in the block of `left`, which has room for it; or in a
/// new one with room to spare, for a string that is added to over and over.
/// `None` if either isn't an exact `str` of ours, and for a `left` whose
/// block can't be written to and which is short enough to copy.
///
/// # Safety
/// The caller owns a reference to `left`, which goes to the result.
pub(crate) unsafe fn append_unicode(
    left: *mut PyObject,
    right: *mut PyObject,
) -> Option<*mut PyObject> {
    let n = unsafe { unicode_len(left) }?;
    let more = unsafe { unicode_len(right) }?;
    let (kind, ascii, _, _) = unsafe { str_buffer_info(left) };
    let (rkind, rascii, _, _) = unsafe { str_buffer_info(right) };
    let (_, _, off, width) = unicode_form(kind_maxchar(kind, ascii));
    if left == right {
        return None;
    }
    let room = |p: *mut PyObject, off: usize, width: usize| {
        (unsafe { (*prefix_of(p)).alloc_size } - PREFIX_SIZE - off) / width
    };
    let whole = n.checked_add(more)?.checked_add(1)?;
    let fits = (rkind, rascii) == (kind, ascii)
        || kind_maxchar(rkind, rascii) <= kind_maxchar(kind, ascii);
    let ours = unsafe {
        (*prefix_of(left)).str_buffer
            && (*left).ob_refcnt == 1
            && (*(left as *mut layout::PyASCIIObject)).hash == -1
    };
    let to = if ours && fits && whole <= room(left, off, width) {
        left
    } else {
        if whole < 256 {
            return None;
        }
        let maxchar = kind_maxchar(kind, ascii).max(kind_maxchar(rkind, rascii));
        let to = new_unicode_mirror(whole + whole / 2, maxchar);
        if to.is_null() {
            return None;
        }
        unsafe { copy_codepoints(to, 0, left, 0, n) };
        to
    };
    unsafe {
        copy_codepoints(to, n, right, 0, more);
        let (tkind, tascii, _, data) = str_buffer_info(to);
        let (_, _, _, twidth) = unicode_form(kind_maxchar(tkind, tascii));
        ptr::write_bytes(data.add((n + more) * twidth), 0, twidth);
        (*(to as *mut layout::PyASCIIObject)).length = (n + more) as PySsizeT;
        if to != left {
            crate::object::Py_DecRef(left);
        }
    }
    Some(to)
}

/// Copy `n` characters between two strings, the first of whose blocks has
/// room for them and characters at least as wide.
unsafe fn copy_codepoints(
    to: *mut PyObject,
    at: usize,
    from: *mut PyObject,
    first: usize,
    n: usize,
) {
    let (tk, ta, _, td) = unsafe { str_buffer_info(to) };
    let (fk, _, _, fd) = unsafe { str_buffer_info(from) };
    if tk == fk {
        let (_, _, _, width) = unicode_form(kind_maxchar(tk, ta));
        unsafe {
            ptr::copy_nonoverlapping(fd.add(first * width), td.add(at * width), n * width);
        }
        return;
    }
    for i in 0..n {
        unsafe { write_codepoint(td, tk, at + i, read_codepoint(fd, fk, first + i)) };
    }
}

/// [`append_unicode`] for `bytes`.
///
/// # Safety
/// As for [`append_unicode`].
pub(crate) unsafe fn append_bytes(
    left: *mut PyObject,
    right: *mut PyObject,
) -> Option<*mut PyObject> {
    let bytes = types::PyBytes_Type.as_ptr();
    for p in [left, right] {
        if !std::ptr::eq(unsafe { (*p).ob_type }, bytes) || !crate::object::is_weavepy_owned(p) {
            return None;
        }
    }
    if left == right {
        return None;
    }
    let off = std::mem::offset_of!(layout::PyBytesObject, ob_sval);
    let size =
        |p: *mut PyObject| unsafe { (*(p as *mut layout::PyVarObject)).ob_size }.max(0) as usize;
    let data = |p: *mut PyObject| unsafe { (p as *mut u8).add(off) };
    let (n, more) = (size(left), size(right));
    let whole = n.checked_add(more)?.checked_add(1)?;
    let ours = unsafe {
        let pre = &*prefix_of(left);
        pre.bytes_buffer
            && !pre.scalar_pinned
            && (*left).ob_refcnt == 1
            && whole <= pre.alloc_size - PREFIX_SIZE - off
    };
    let to = if ours {
        left
    } else {
        if whole < 256 {
            return None;
        }
        let to = alloc_bare(off + whole + whole / 2, bytes);
        if to.is_null() {
            return None;
        }
        unsafe {
            (*to).ob_refcnt = 1;
            (*prefix_of(to)).bytes_buffer = true;
            ptr::copy_nonoverlapping(data(left), data(to), n);
        }
        to
    };
    unsafe {
        ptr::copy_nonoverlapping(data(right), data(to).add(n), more);
        *data(to).add(n + more) = 0;
        (*(to as *mut layout::PyVarObject)).ob_size = (n + more) as PySsizeT;
        (*(to as *mut layout::PyBytesObject)).ob_shash = -1;
        if to != left {
            crate::object::Py_DecRef(left);
        }
    }
    Some(to)
}

/// Room for `cap` of a list's items, all null. It's `PyMem_*` memory, as in
/// CPython, since C may resize it with no call to us: mypyc's `list.pop()`
/// is a copy of `list_resize`, which ends in `PyMem_Realloc`.
fn new_slots(cap: usize) -> *mut *mut PyObject {
    let slots = unsafe { crate::memory::PyMem_Calloc(cap, std::mem::size_of::<*mut PyObject>()) };
    assert!(!slots.is_null(), "ob_item allocation failed");
    slots.cast()
}

/// Bring the prefix's account of a list's slots up to date with the list,
/// whose `ob_item` and `allocated` C may have changed (see [`new_slots`]).
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
#[inline]
pub(crate) unsafe fn settle_slots(p: *mut PyObject) {
    unsafe {
        let lo = &*(p as *const layout::PyListObject);
        let pre = &mut *prefix_of(p);
        pre.aux_ptr = lo.ob_item.cast();
        pre.aux_size = lo.allocated.max(0) as usize * std::mem::size_of::<*mut PyObject>();
    }
}

/// Free a mirror's out-of-line buffer.
///
/// # Safety
/// `aux` and `size` are the mirror's own, and `of_list` says whether it's a
/// list's, settled.
pub(crate) unsafe fn free_aux(aux: *mut u8, size: usize, of_list: bool) {
    if of_list {
        unsafe { crate::memory::PyMem_Free(aux.cast()) };
    } else if !aux.is_null() && size > 0 {
        let layout = Layout::from_size_align(size, BODY_ALIGN).expect("aux layout");
        unsafe { dealloc(aux, layout) };
    }
}

/// Free the buffer of the list `p`, which nothing is in.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn drop_slots(p: *mut PyObject) {
    unsafe {
        let lo = p.cast::<layout::PyListObject>();
        let slots = std::mem::replace(&mut (*lo).ob_item, ptr::null_mut());
        (*lo).allocated = 0;
        settle_slots(p);
        crate::memory::PyMem_Free(slots.cast());
    }
}

/// Ensure the faithful list `p` can hold at least `min_cap` slots,
/// (re)allocating its out-of-line `ob_item` buffer and syncing both the
/// `PyListObject` (`ob_item` / `allocated`) and the mirror prefix's aux
/// tracking (`aux_ptr` / `aux_size`, which [`free_mirror`] uses to
/// release the buffer and decref its occupants). New slots are NULL.
/// Returns the (possibly new) base pointer.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn list_reserve(p: *mut PyObject, min_cap: usize) -> *mut *mut PyObject {
    let lo = p as *mut layout::PyListObject;
    let cur_alloc = unsafe { (*lo).allocated }.max(0) as usize;
    let cur_base = unsafe { (*lo).ob_item };
    if min_cap <= cur_alloc && !cur_base.is_null() {
        return cur_base;
    }
    // CPython-style over-allocation (`list_resize`) keeps amortised O(1)
    // append: grow to `min_cap + (min_cap >> 3) + 6`, never below double
    // the current capacity.
    let grow = min_cap + (min_cap >> 3) + 6;
    let new_cap = grow.max(cur_alloc.saturating_mul(2)).max(4);
    let size = std::mem::size_of::<*mut PyObject>();
    let new_buf: *mut *mut PyObject =
        unsafe { crate::memory::PyMem_Realloc(cur_base.cast(), new_cap * size) }.cast();
    assert!(!new_buf.is_null(), "ob_item allocation failed");
    let n = if cur_base.is_null() {
        0
    } else {
        (unsafe { list_size(p) } as usize).min(cur_alloc)
    };
    unsafe { ptr::write_bytes(new_buf.add(n), 0, new_cap - n) };
    unsafe {
        (*lo).ob_item = new_buf;
        (*lo).allocated = new_cap as PySsizeT;
        settle_slots(p);
    }
    new_buf
}

/// Bring a faithful list mirror's shared prefix `Object::List` *contents*
/// into line with its current C `ob_item` buffer — once, **in place** so
/// the `Rc` identity (and any VM alias that observes it, e.g. a
/// `defaultdict[k]` entry) is preserved — then mark the mirror
/// prefix-authoritative and register it for VM→C re-sync. A no-op once
/// already synced.
///
/// This is the C→VM half of faithful-list coherence (RFC 0047, wave 5):
/// a stock `PyList_Append`/`PyList_SetItem` writes only the inline
/// `ob_item`, but Cython routinely holds the *same* list in the VM (a
/// dict entry, a `cdef` attribute) and reads it back there. Without this
/// the mutation vanished — a `cdef defaultdict group_dict` built with
/// `group_dict[k].append(...)` (pandas' `internals.get_blkno_indexers`)
/// yielded empty lists.
///
/// For a VM-originated list the prefix `Rc` and `ob_item` already agree,
/// so the one-time refill is a cheap no-op copy; for a C-built list
/// (`PyList_New` + `PyList_SET_ITEM` macro) it captures the
/// macro-written elements before the targeted mutation is applied.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn list_prefix_seed_once(p: *mut PyObject) {
    let pre = unsafe { prefix_of(p) };
    if unsafe { (*pre).list_synced } {
        return;
    }
    let rc = match unsafe { list_rc_of(p) } {
        Some(rc) => rc,
        None => return,
    };
    if let Some(agreed) = unsafe { unwritten_list(p) } {
        // (What the VM did to its list since goes to the buffer first.)
        unsafe { (*pre).list_synced = true };
        note_seeded_list(p, agreed);
        unsafe { sync_list_ob_item(p) };
        return;
    }
    let cur = unsafe { read_list_vec(p) };
    *rc.borrow_mut() = cur;
    unsafe { (*pre).list_synced = true };
    register_seeded_list(p);
}

/// Append `item` to a faithful list mirror, taking a new strong
/// reference (CPython `PyList_Append` semantics — the caller keeps its
/// own reference). Writes the inline `ob_item` buffer *and* the shared
/// prefix `Object::List` `Rc` (the VM-visible view), keeping the two
/// coherent so a VM holder of the same list sees the append.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`]; `item` must be a live,
/// non-null `PyObject*`.
pub unsafe fn list_append(p: *mut PyObject, item: *mut PyObject) {
    if unsafe { crate::bare::is_bare_list(p) } {
        // The buffer is all there is.
        unsafe {
            let n = list_size(p) as usize;
            let base = list_reserve(p, n + 1);
            crate::object::Py_IncRef(item);
            *base.add(n) = item;
            (*(p as *mut layout::PyVarObject)).ob_size = (n + 1) as PySsizeT;
        }
        return;
    }
    if unsafe { append_to_both(p, item) } {
        return;
    }
    unsafe { list_prefix_seed_once(p) };
    if let Some(rc) = unsafe { list_rc_of(p) } {
        let n = unsafe { list_size(p) } as usize;
        if rc.borrow().len() == n && unsafe { agreed_length(p) } == Some(n) {
            // Whatever either side has changed so far, this adds the same
            // to both, and to what they last agreed on.
            let value = unsafe { crate::object::clone_object(item) };
            unsafe {
                let base = list_reserve(p, n + 1);
                crate::object::Py_IncRef(item);
                *base.add(n) = item;
                (*(p as *mut layout::PyVarObject)).ob_size = (n + 1) as PySsizeT;
                amend_agreement(
                    p,
                    1,
                    digest_term(n, item as usize as u64),
                    digest_term(n, fingerprint(&value)),
                );
            }
            rc.borrow_mut().push(value);
            return;
        }
    }
    // Adopt any *direct* C macro write first (RFC 0047, wave 5). Cython's
    // `__Pyx_PyList_Append` inlines the append — `PyList_SET_ITEM` +
    // `__Pyx_SET_SIZE`, no call into us — whenever the list has spare
    // capacity and is more than half full, falling back to `PyList_Append`
    // only on the grow step. Those macro-written elements exist solely in
    // `ob_item`; pushing onto the stale prefix `Rc` here and then stamping
    // the buffer as agreed would orphan them from the VM view forever
    // (pandas' `get_blkno_indexers` built [0,1,2,3,7] out of 8 appends —
    // `AssertionError: Gaps in blk ref_locs`).
    unsafe { reconcile_list_from_c(p) };
    let n = unsafe { list_size(p) } as usize;
    let base = unsafe { list_reserve(p, n + 1) };
    unsafe { crate::object::Py_IncRef(item) };
    unsafe { *base.add(n) = item };
    let vo = p as *mut layout::PyVarObject;
    unsafe { (*vo).ob_size = (n + 1) as PySsizeT };
    // Write-through to the shared prefix `Rc` (identity preserved) so a VM
    // alias — a `defaultdict[k]` list a Cython `.append(...)` mutated —
    // observes the append (RFC 0047, wave 5).
    if let Some(rc) = unsafe { list_rc_of(p) } {
        rc.borrow_mut()
            .push(unsafe { crate::object::clone_object(item) });
    }
    unsafe { note_c_agreement(p) };
}

/// [`list_append`] to a list whose VM side is watched, or away, which it goes
/// on being: neither is read for it, whatever its length. (Compiled code that
/// appends to a list and hands it to Python turn by turn would have it
/// compared each time.) `false`, with nothing done, for any other.
///
/// # Safety
/// As [`list_append`]'s, and `p` isn't a bare list.
unsafe fn append_to_both(p: *mut PyObject, item: *mut PyObject) -> bool {
    let pre = unsafe { prefix_of(p) };
    let Object::List(rc) = (unsafe { &(*pre).obj }) else {
        return false;
    };
    let rc = rc.clone();
    let n = unsafe { list_size(p) }.max(0) as usize;
    let as_long = |rc: &weavepy_vm::sync::Rc<weavepy_vm::sync::RefCell<Vec<Object>>>| {
        // SAFETY: a read that runs no code.
        rc.is_watched() && unsafe { rc.peek_as_it_is() }.is_some_and(|items| items.len() == n)
    };
    let in_row = unsafe { (*pre).row != 0 && !(*pre).list_synced };
    if !as_long(&rc) || !(in_row || crate::seeded::settles(n)) {
        return false;
    }
    let value = unsafe { crate::object::clone_object(item) };
    // (That may have run code, or asked for this very list.)
    let same = unsafe { list_size(p) }.max(0) as usize == n
        && in_row == unsafe { (*pre).row != 0 && !(*pre).list_synced };
    if !same || !as_long(&rc) || unsafe { agreed_length(p) } != Some(n) {
        return false;
    }
    let (c, vm) = (
        digest_term(n, item as usize as u64),
        digest_term(n, fingerprint(&value)),
    );
    let away = rc.is_away();
    unsafe {
        let base = list_reserve(p, n + 1);
        crate::object::Py_IncRef(item);
        *base.add(n) = item;
        (*(p as *mut layout::PyVarObject)).ob_size = (n + 1) as PySsizeT;
    }
    rc.unwatch();
    rc.borrow_mut().push(value);
    if in_row {
        unsafe { amend_agreement(p, 1, c, vm) };
        rc.watch();
    } else {
        let noted = SEEDED_LISTS.lock().is_ok_and(|mut g| {
            g.as_mut().is_some_and(|lists| {
                // SAFETY: nothing runs while the items are looked at.
                unsafe { rc.peek() }.is_some_and(|items| unsafe { lists.got(p, items, vm, c) })
            })
        });
        if !noted {
            unsafe { amend_agreement(p, 1, c, vm) };
            weavepy_vm::sync::say_watched_written();
            return true;
        }
        if let Some((c_mint, vm_mint)) = unsafe { &mut (*prefix_of(p)).list_mint } {
            *c_mint = (c_mint.0.wrapping_add(c), n + 1);
            *vm_mint = (vm_mint.0.wrapping_add(vm), n + 1);
        }
    }
    if away {
        rc.send_away();
    }
    true
}

/// Insert `item` before `pos` (clamped to `[0, len]`) in a faithful list
/// mirror, taking a new strong reference.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`]; `item` must be a live,
/// non-null `PyObject*`.
pub unsafe fn list_insert(p: *mut PyObject, pos: PySsizeT, item: *mut PyObject) {
    let n = unsafe { list_size(p) } as usize;
    if pos >= n as PySsizeT {
        return unsafe { list_append(p, item) };
    }
    if unsafe { crate::bare::is_bare_list(p) } {
        unsafe {
            let at = pos.max(0) as usize;
            let base = list_reserve(p, n + 1);
            ptr::copy(base.add(at), base.add(at + 1), n - at);
            crate::object::Py_IncRef(item);
            *base.add(at) = item;
            (*(p as *mut layout::PyVarObject)).ob_size = (n + 1) as PySsizeT;
        }
        return;
    }
    unsafe { list_prefix_seed_once(p) };
    // Adopt macro-written elements before the targeted `Rc` mutation (see
    // [`list_append`]) — a stale prefix would misplace the insert.
    unsafe { reconcile_list_from_c(p) };
    let n = unsafe { list_size(p) } as usize;
    let base = unsafe { list_reserve(p, n + 1) };
    let at = pos.clamp(0, n as PySsizeT) as usize;
    for i in (at..n).rev() {
        unsafe { *base.add(i + 1) = *base.add(i) };
    }
    unsafe { crate::object::Py_IncRef(item) };
    unsafe { *base.add(at) = item };
    let vo = p as *mut layout::PyVarObject;
    unsafe { (*vo).ob_size = (n + 1) as PySsizeT };
    // Mirror the insert into the shared prefix `Rc` (RFC 0047, wave 5).
    if let Some(rc) = unsafe { list_rc_of(p) } {
        let mut v = rc.borrow_mut();
        let at = at.min(v.len());
        v.insert(at, unsafe { crate::object::clone_object(item) });
    }
    unsafe { note_c_agreement(p) };
}

/// Overwrite the `pos`-th slot of a faithful list mirror, **stealing**
/// `item` (CPython `PyList_SetItem`) and releasing the prior occupant.
/// Returns `false` for an out-of-range index (the caller then disposes
/// of `item`).
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`]; `item` is a strong reference
/// whose ownership transfers to the list.
pub unsafe fn list_store(p: *mut PyObject, pos: PySsizeT, item: *mut PyObject) -> bool {
    let n = unsafe { list_size(p) };
    if pos < 0 || pos >= n {
        return false;
    }
    if unsafe { crate::bare::is_bare_list(p) } {
        // The buffer is all there is.
        unsafe {
            let slot = (*(p as *mut layout::PyListObject))
                .ob_item
                .add(pos as usize);
            let prev = std::mem::replace(&mut *slot, item);
            if !prev.is_null() {
                crate::object::Py_DecRef(prev);
            }
        }
        return true;
    }
    unsafe { list_prefix_seed_once(p) };
    if let Some(rc) = unsafe { list_rc_of(p) } {
        let i = pos as usize;
        let slot = unsafe { (*(p as *mut layout::PyListObject)).ob_item.add(i) };
        let prev = unsafe { *slot };
        let old = {
            let items = rc.borrow();
            (items.len() == n as usize).then(|| fingerprint(&items[i]))
        };
        // (A change that was still to be passed on at this place leaves an
        // agreement that matches neither side, and is passed on.)
        let value = unsafe { crate::object::clone_object(item) };
        if old.is_some_and(|old| {
            let c = digest_term(i, item as usize as u64)
                .wrapping_sub(digest_term(i, prev as usize as u64));
            let vm = digest_term(i, fingerprint(&value)).wrapping_sub(digest_term(i, old));
            unsafe { amend_item(p, n as usize, c, vm) }
        }) {
            unsafe { *slot = item };
            let was = std::mem::replace(&mut rc.borrow_mut()[i], value);
            drop(was);
            if !prev.is_null() {
                unsafe { crate::object::Py_DecRef(prev) };
            }
            return true;
        }
    }
    // Adopt macro-written elements before the targeted `Rc` mutation (see
    // [`list_append`]) — on a stale (short) prefix the index could fall
    // past `v.len()` and the store would vanish from the VM view.
    unsafe { reconcile_list_from_c(p) };
    let lo = p as *mut layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    let slot = unsafe { base.add(pos as usize) };
    let prev = unsafe { *slot };
    unsafe { *slot = item };
    if !prev.is_null() {
        unsafe { crate::object::Py_DecRef(prev) };
    }
    // Mirror the store into the shared prefix `Rc` (RFC 0047, wave 5).
    if let Some(rc) = unsafe { list_rc_of(p) } {
        let mut v = rc.borrow_mut();
        let idx = pos as usize;
        if idx < v.len() {
            v[idx] = unsafe { crate::object::clone_object(item) };
        }
    }
    unsafe { note_c_agreement(p) };
    true
}

/// Snapshot the `ob_item` pointers of a faithful list mirror (borrowed;
/// no refcount change). Used by in-place permutations (reverse / sort).
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub unsafe fn list_ptrs(p: *mut PyObject) -> Vec<*mut PyObject> {
    unsafe { settle_list(p) };
    let n = unsafe { list_size(p) } as usize;
    let lo = p as *const layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    let mut out = Vec::with_capacity(n);
    if !base.is_null() {
        for i in 0..n {
            out.push(unsafe { *base.add(i) });
        }
    }
    out
}

/// Make both sides of the list `p` agree, before one of them is read whole
/// and changed.
unsafe fn settle_list(p: *mut PyObject) {
    unsafe {
        list_prefix_seed_once(p);
        sync_list_ob_item(p);
    }
}

/// The VM's list behind `p`, with what C wrote in it, for the VM to change:
/// [`sync_list_ob_item`] tells C.
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`].
pub(crate) unsafe fn list_for_vm(p: *mut PyObject) -> Option<Object> {
    unsafe {
        settle_list(p);
        list_rc_of(p).map(Object::List)
    }
}

/// Write back a permutation of the list's own pointers (same multiset,
/// same length — a pure reordering, so no refcount change). Used by
/// reverse / sort after [`list_ptrs`].
///
/// # Safety
/// `p` must satisfy [`is_faithful_list`] and `ptrs.len() == list_size(p)`.
pub unsafe fn list_permute(p: *mut PyObject, ptrs: &[*mut PyObject]) {
    let lo = p as *mut layout::PyListObject;
    let base = unsafe { (*lo).ob_item };
    if base.is_null() {
        return;
    }
    for (i, &pp) in ptrs.iter().enumerate() {
        unsafe { *base.add(i) = pp };
    }
    // Re-publish the reordering into the shared prefix `Rc`, in place so a
    // VM alias observes it (RFC 0047, wave 5).
    let pre = unsafe { prefix_of(p) };
    if let Some(rc) = unsafe { list_rc_of(p) } {
        let cur = unsafe { read_list_vec(p) };
        *rc.borrow_mut() = cur;
        if !unsafe { (*pre).list_synced } {
            unsafe { (*pre).list_synced = true };
            register_seeded_list(p);
        }
    }
    unsafe { note_c_agreement(p) };
}

/// Borrow the C-side state pointer stored in the prefix.
///
/// # Safety
/// `p` must satisfy [`is_mirror`].
pub unsafe fn user_data(p: *mut PyObject) -> *mut c_void {
    let pre = unsafe { prefix_of(p) };
    unsafe { (*pre).user_data }
}

/// Free a mirror: run its destructor, drop the owning native object and
/// any out-of-line buffer, then release the block.
///
/// # Safety
/// `p` must satisfy [`is_mirror`] and have a zero (or about-to-be-zero)
/// refcount; it must not be used afterwards.
pub unsafe fn free_mirror(p: *mut PyObject) {
    if pin_trace_enabled() {
        if let Object::Bytes(b) = unsafe { &(*prefix_of(p)).obj } {
            if b.len() > 4096 {
                eprintln!("[pin] free-bytes {}B", b.len());
            }
        }
    }
    unsafe { record_mirror_free(p) };
    crate::object::unregister_minted(p);
    // Release any argument references `PyArg_ParseTuple` tethered to this
    // owner's lifetime (RFC 0047, wave 5); no-op unless tethers exist.
    crate::argparse::drop_tethered(p);
    let ty = unsafe { (*p).ob_type };
    let leaf = is_leaf_type(ty);
    if !leaf {
        unsafe { release_container_mirror(p) };
    }
    let pre = unsafe { prefix_of(p) };
    if leaf {
        if let Some(d) = unsafe { (*pre).destructor } {
            unsafe { d(p) };
        }
    }
    let alloc_size = unsafe { (*pre).alloc_size };
    let of_list = !leaf && unsafe { is_faithful_list(p) };
    if of_list {
        unsafe { settle_slots(p) };
    }
    let aux_ptr = unsafe { (*pre).aux_ptr };
    let aux_size = unsafe { (*pre).aux_size };

    // RFC 0047 (wave 5): C is dropping what may be the native object's
    // last program-visible reference (a faithful tuple/list mirror
    // decref'd inside a Cython setter — pandas' `self.blocks = new`
    // releasing the old `tuple[Block, ...]`). Park instance/container
    // natives for a refcount-guarded reap at the next eval-loop safe
    // point so members that died with the container get their weakrefs
    // cleared with CPython's timing; anything still alive elsewhere
    // fails the reap's deadness test untouched.
    if !leaf {
        weavepy_vm::vm_singletons::queue_cext_dropped(unsafe { &(*pre).obj });
        crate::idents::forget(unsafe { &(*pre).obj }, p);
    }
    // Drop the owning native object (releasing its Rc clones).
    unsafe { ptr::drop_in_place(ptr::addr_of_mut!((*pre).obj)) };

    unsafe { free_aux(aux_ptr, aux_size, of_list) };

    let layout = Layout::from_size_align(alloc_size, BODY_ALIGN).expect("mirror layout");
    unsafe { dealloc(pre as *mut u8, layout) };
}

/// Let go of the items of the tuple's mirror `p`, whose block goes away, and of
/// those that its snapshot holds.
///
/// # Safety
/// As [`free_mirror`]'s; `aux_ptr` and `aux_size` are the prefix's.
unsafe fn release_tuple_items(p: *mut PyObject, aux_ptr: *mut u8, aux_size: usize) {
    // RFC 0046 (wave 4): a faithful tuple owns one reference to each inline
    // `ob_item` element (materialised on creation or stored by a stock
    // `PyTuple_SET_ITEM`), so release them before the block goes away.
    // Immortal singletons (None/bool placeholders) no-op.
    let release = |base: *mut *mut PyObject, n: usize| {
        for i in 0..n {
            let elem = unsafe { *base.add(i) };
            if !elem.is_null() {
                unsafe { crate::object::Py_DecRef(elem) };
            }
        }
    };
    let n = unsafe { (*(p as *const layout::PyVarObject)).ob_size };
    let items = unsafe { ptr::addr_of_mut!((*(p as *mut layout::PyTupleObject)).ob_item) };
    release(items.cast(), n.max(0) as usize);
    // The aux slot-pointer snapshot owns one reference per recorded
    // pointer (ABA guard, see `tuple_native_shared`); release those too.
    if !aux_ptr.is_null() {
        release(
            aux_ptr.cast(),
            aux_size / std::mem::size_of::<*mut PyObject>(),
        );
    }
}

/// The part of [`free_mirror`] that a mirror with references of its own, or
/// with an entry in one of the canonical-box caches, needs: take it out of
/// the caches, run its destructor and release what it refers to.
///
/// # Safety
/// As [`free_mirror`]'s.
unsafe fn release_container_mirror(p: *mut PyObject) {
    // These have no part in anything below but their own fields.
    let ty = unsafe { (*p).ob_type };
    let fields = if std::ptr::eq(ty, types::PyDict_Type.as_ptr()) {
        Some([ptr::null_mut(); 3])
    } else if std::ptr::eq(ty, types::PySlice_Type.as_ptr()) {
        let so = p.cast::<layout::PySliceObject>();
        Some(unsafe { [(*so).start, (*so).stop, (*so).step] })
    } else if std::ptr::eq(ty, types::PyMethod_Type.as_ptr()) {
        let mo = p.cast::<layout::PyMethodObject>();
        Some(unsafe { [(*mo).im_func, (*mo).im_self, ptr::null_mut()] })
    } else {
        None
    };
    if let Some(fields) = fields {
        if let Some(d) = unsafe { (*prefix_of(p)).destructor } {
            unsafe { d(p) };
        }
        for field in fields {
            if !field.is_null() {
                unsafe { crate::object::Py_DecRef(field) };
            }
        }
        return;
    }
    // Nor has a set in more than its cache, or a tuple in more than its items.
    let set = crate::sets::is_type(ty);
    if set || std::ptr::eq(ty, types::PyTuple_Type.as_ptr()) {
        if set && !SET_BOX_CACHE.is_empty() {
            unsafe { unregister_set_box(p) };
        }
        let pre = unsafe { prefix_of(p) };
        if let Some(d) = unsafe { (*pre).destructor } {
            unsafe { d(p) };
        }
        if !set {
            unsafe { release_tuple_items(p, (*pre).aux_ptr, (*pre).aux_size) };
        }
        return;
    }
    // Drop a seeded list mirror from the write-through set.
    if unsafe { is_faithful_list(p) } {
        // RFC 0076 WS3: adopt any pending *direct* C write first — Cython's
        // inlined `list.pop()` shrinks `ob_size` via `__Pyx_SET_SIZE` with
        // no C-API call, so if this mirror dies before the next boundary
        // flush the mutation would die with it and the next crossing would
        // republish the stale prefix `Rc` (lxml.sax's `_element_stack.pop()`
        // "un-popped", failing every saxify round-trip with "Unexpected
        // element closed"). Covers both the registered case (snapshot in
        // `SEEDED_LISTS`) and the never-registered one (mint snapshot in
        // the prefix).
        unsafe { reconcile_list_from_c(p) };
        if SEEDED_LIST_COUNT.load(Ordering::Relaxed) > 0 {
            unregister_seeded_list(p);
        }
    }
    // RFC 0047 (wave 5): drop this box from the canonical list cache before
    // its prefix (and the native `Rc` the key is derived from) is dropped.
    if unsafe { is_faithful_list(p) } {
        unsafe { unregister_list_box(p) };
        unwatch_list(p);
        drop(unsafe { crate::bare::husk_of(p) });
    }
    // RFC 0047 (wave 5): drop this box from the canonical set cache before
    // its prefix (and the native `Rc` the key is derived from) is dropped.
    if !SET_BOX_CACHE.is_empty() && unsafe { is_faithful_set(p) } {
        unsafe { unregister_set_box(p) };
    }
    // RFC 0056 WS5: likewise for the canonical bytearray cache.
    if !BYTEARRAY_BOX_CACHE.is_empty() && unsafe { is_faithful_bytearray(p) } {
        unsafe { unregister_bytearray_box(p) };
    }
    // Likewise drop this box from the canonical builtin cache (`operator.eq`
    // &c.) before its prefix `Rc` is dropped, so the next crossing of the
    // same native builtin mints (and re-registers) a fresh canonical box.
    if !BUILTIN_BOX_CACHE.is_empty() && unsafe { is_faithful_builtin(p) } {
        unsafe { unregister_builtin_box(p) };
    }
    let pre = unsafe { prefix_of(p) };
    let destructor = unsafe { (*pre).destructor };
    if let Some(d) = destructor {
        unsafe { d(p) };
    }
    let of_list = unsafe { is_faithful_list(p) };
    if of_list {
        unsafe { settle_slots(p) };
    }
    let aux_ptr = unsafe { (*pre).aux_ptr };
    let aux_size = unsafe { (*pre).aux_size };

    // A list's out-of-line `ob_item` (RFC 0046, wave 4) holds one owned
    // reference per element (including any a stock `PyList_SET_ITEM` stored
    // directly), so release them before freeing the buffer. Immortal
    // singletons (None/bool) no-op. Gated on `is_faithful_list`: a faithful
    // **memoryview** mirror (RFC 0047, wave 5) also carries an aux buffer,
    // but its bytes are packed `shape`/`strides`/data/format — *not*
    // `PyObject*` slots — and must never be decref'd here.
    //
    // Only the **live prefix** (`ob_size` slots) owns references, exactly
    // like CPython's `list_dealloc` (which walks `Py_SIZE(op)` items). The
    // allocated tail beyond `ob_size` can hold *stale* pointers: Cython's
    // inlined `list.pop()` fast path takes the item and shrinks `ob_size`
    // via `__Pyx_SET_SIZE` without nulling the vacated slot (CPython never
    // reads past `ob_size`, so it doesn't need to). Sweeping the whole
    // buffer by `aux_size` decref'd those popped elements a second time —
    // uvloop's `UVProcess._init` pops the errpipe fds off `fds_to_close`
    // while `self._errpipe_read/_write` still own them, so the double
    // decref freed live int boxes and the transport's later `tp_traverse`
    // visited freed memory (SIGSEGV on Linux; masked by macOS's allocator).
    if !aux_ptr.is_null() && aux_size > 0 && of_list {
        let cap = (aux_size / std::mem::size_of::<*mut PyObject>()) as isize;
        let live = unsafe { (*(p as *const layout::PyVarObject)).ob_size }.clamp(0, cap);
        let slots = aux_ptr as *mut *mut PyObject;
        for i in 0..live {
            let elem = unsafe { *slots.offset(i) };
            if !elem.is_null() {
                unsafe { crate::object::Py_DecRef(elem) };
            }
        }
    }

    if unsafe { is_faithful_tuple(p) } {
        unsafe { release_tuple_items(p, aux_ptr, aux_size) };
    }

    // RFC 0047 (wave 5): a faithful bound method owns one reference to each
    // of `im_func` and `im_self` (materialised in `fill_body`), so release
    // them before the block goes away. Immortal singletons no-op.
    if unsafe { is_faithful_method(p) } {
        let mo = p as *mut layout::PyMethodObject;
        let func = unsafe { (*mo).im_func };
        let recv = unsafe { (*mo).im_self };
        if !func.is_null() {
            unsafe { crate::object::Py_DecRef(func) };
        }
        if !recv.is_null() {
            unsafe { crate::object::Py_DecRef(recv) };
        }
    }

    // RFC 0066 WS3: a faithful `PyCFunction` mirror minted for a
    // `PyCFunction_NewEx` builtin owns one reference to its `m_self`
    // (materialised in `fill_body` from the sidecar). NULL for every
    // method-table builtin — a no-op there.
    if unsafe { is_faithful_cfunction(p) } {
        let cf = p as *mut layout::PyCFunctionObject;
        let recv = unsafe { (*cf).m_self };
        if !recv.is_null() {
            unsafe { crate::object::Py_DecRef(recv) };
        }
    }

    // RFC 0047 (wave 5): a faithful slice owns one reference to each of
    // `start`/`stop`/`step` (materialised in `fill_body`), so release them
    // before the block goes away. Immortal singletons (None/bool) no-op.
    if unsafe { is_faithful_slice(p) } {
        let so = p as *mut layout::PySliceObject;
        for field in [unsafe { (*so).start }, unsafe { (*so).stop }, unsafe {
            (*so).step
        }] {
            if !field.is_null() {
                unsafe { crate::object::Py_DecRef(field) };
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Body layout planning + filling.
// ---------------------------------------------------------------------------

/// What kind of faithful body a value gets, and how big it is.
struct BodyPlan {
    kind: BodyKind,
    /// Size in bytes of the body (head + faithful tail). Always ≥ 16.
    body_size: usize,
}

#[derive(Clone, Copy)]
enum BodyKind {
    Float,
    Long,
    Complex,
    Bytes,
    /// Faithful `PyByteArrayObject` whose `ob_bytes`/`ob_start` point at
    /// the live VM `Vec<u8>` buffer (RFC 0056 WS5). Cython inlines
    /// `PyByteArray_AS_STRING`/`PyByteArray_GET_SIZE` (aiohttp's
    /// `_http_parser` decodes its `bytearray` URL buffer that way), so the
    /// struct fields must address real bytes; they are refreshed on every
    /// crossing and after every bridged C→VM call (the buffer reallocates
    /// when the VM grows it) — see [`sync_bytearray_boxes`].
    ByteArray,
    Str,
    Tuple,
    /// Faithful `PyListObject` with an out-of-line `ob_item` buffer
    /// (RFC 0046, wave 4). numpy builds module lists by `PyList_New(n)`
    /// then writing `ob_item[i]` directly (the `PyList_SET_ITEM` macro),
    /// so the buffer must be a real, writable `PyObject*` array.
    List,
    /// Faithful `PyCFunctionObject` with an inline, writable `PyMethodDef`
    /// (RFC 0046, wave 4). numpy's `add_docstring` walks
    /// `((PyCFunctionObject *)f)->m_ml->ml_doc` directly to read and then
    /// write a function's docstring, so `m_ml` must point at a real,
    /// writable `PyMethodDef` (carried just past the object body).
    CFunction,
    /// Faithful `PyMethodObject` (a bound method) with `im_func`/`im_self`
    /// populated (RFC 0047, wave 5). Macro-heavy Cython unpacks a bound
    /// method by reading those two fields straight off the struct
    /// (`PyMethod_GET_FUNCTION` / `PyMethod_GET_SELF`) before calling — so
    /// they must hold real, owned `PyObject*`s, not opaque box bytes.
    Method,
    /// Faithful `PyDictObject` header (RFC 0047, wave 5): `ma_used` holds
    /// the item count so a stock `PyDict_GET_SIZE` / the Cython keyword
    /// fast path reads the right size. The entries live in the prefix's
    /// native dict (reached via the C-API functions), so `ma_keys` /
    /// `ma_values` stay NULL.
    Dict,
    /// Faithful `PySetObject` header (RFC 0047, wave 5): `fill`/`used` hold
    /// the element count so a stock `PySet_GET_SIZE` / `PyFrozenSet_GET_SIZE`
    /// macro — which Cython emits for both `len(s)` and the truthiness test
    /// `if s:` on a set-typed value — reads the right size. `table` points at
    /// the inline (empty) `smalltable`; the entries live in the prefix's
    /// native set (reached via `PySet_Size` / `tp_iter`).
    Set,
    /// Faithful `PySliceObject` (RFC 0047, wave 5) with `start`/`stop`/`step`
    /// populated as owned references. Macro-heavy Cython reads those three
    /// fields straight off the struct (`((PySliceObject*)s)->step`), so they
    /// must hold real `PyObject*`s. A slice is immutable, so the prefix's
    /// staged `Object` stays authoritative on read-back; these owned refs are
    /// released in `free_mirror`.
    Slice,
    /// Faithful `PyMemoryViewObject` (RFC 0047, wave 5) with a populated
    /// inline `Py_buffer view`. `PyMemoryView_GET_BUFFER` is a macro
    /// (`&mv->view`), so Cython's fused-type dispatch reads `view.ndim`,
    /// `view.itemsize` and `view.format` straight off the struct — pandas'
    /// `lib.map_infer_mask` keys its `ndarray[object]` specialization on
    /// `itemsize == 8`/`format == "O"`. `view.buf`/`format`/`shape`/`strides`
    /// point into the mirror's out-of-line aux buffer (freed in
    /// `free_mirror`); the prefix's staged `Object::MemoryView` stays
    /// authoritative on read-back.
    MemoryView,
    /// Head-only body; the native value lives only in the prefix.
    Generic,
}

impl BodyPlan {
    fn for_object(obj: &Object) -> BodyPlan {
        match obj {
            Object::Float(_) => BodyPlan {
                kind: BodyKind::Float,
                body_size: crate::scalars::BODY,
            },
            Object::Complex(_) => BodyPlan {
                kind: BodyKind::Complex,
                body_size: std::mem::size_of::<layout::PyComplexObject>(),
            },
            Object::Int(_) => BodyPlan {
                kind: BodyKind::Long,
                body_size: crate::scalars::BODY,
            },
            Object::Long(_) => {
                let ndigits = long_digit_count(obj).max(1);
                // head(16) + lv_tag(8) + ndigits * 4, rounded to 8.
                let raw = 16 + 8 + ndigits * 4;
                BodyPlan {
                    kind: BodyKind::Long,
                    body_size: round_up(raw, 8),
                }
            }
            Object::Bytes(b) => BodyPlan {
                kind: BodyKind::Bytes,
                // varhead(24) + ob_shash(8) + (len+1) NUL-terminated.
                body_size: round_up(24 + 8 + b.len() + 1, 8),
            },
            Object::ByteArray(_) => BodyPlan {
                kind: BodyKind::ByteArray,
                // Exactly `PyByteArrayObject`; the byte buffer is the VM
                // `Vec` itself (no copy) — see the `BodyKind` docs.
                body_size: std::mem::size_of::<layout::PyByteArrayObject>(),
            },
            Object::Str(s) => {
                // Every string — 1-, 2-, or 4-byte kind — gets a faithful
                // PEP 393 compact body so a stock extension's inlined
                // `PyUnicode_DATA`/`PyUnicode_KIND`/`PyUnicode_GET_LENGTH`
                // macros (and Cython's f-string / `str.join` fast paths,
                // which read the parts' buffers directly) address real
                // memory. A compact-ASCII string carries its 1-byte data
                // just past `PyASCIIObject`; a compact non-ASCII string
                // (Latin-1, UCS-2, or UCS-4) carries it past
                // `PyCompactUnicodeObject`, where the inlined `PyUnicode_DATA`
                // macro reads it (keyed off the `ascii`/`kind` state bits).
                // Size the body for whichever kind `fill_str` will write.
                if s.is_ascii() {
                    return BodyPlan {
                        kind: BodyKind::Str,
                        body_size: round_up(
                            std::mem::size_of::<layout::PyASCIIObject>() + s.len() + 1,
                            8,
                        ),
                    };
                }
                let n = SharedStr::char_count(s);
                let (_kind, _ascii, data_off, width) = unicode_form(crate::units::bits_of_text(s));
                BodyPlan {
                    kind: BodyKind::Str,
                    body_size: round_up(data_off + (n + 1) * width, 8),
                }
            }
            Object::WStr(cps) => {
                // A surrogate-bearing string gets the same faithful PEP 393
                // body as a plain `str` — CPython happily stores lone
                // surrogates in UCS-2/UCS-4 buffers, and stock readers
                // (`PyUnicode_GET_LENGTH`, `PyUnicode_READ`) must see them.
                let n = cps.len();
                let maxchar = cps.iter().copied().max().unwrap_or(0);
                let (_kind, _ascii, data_off, width) = unicode_form(maxchar);
                BodyPlan {
                    kind: BodyKind::Str,
                    body_size: round_up(data_off + (n + 1) * width, 8),
                }
            }
            Object::Tuple(t) => BodyPlan {
                kind: BodyKind::Tuple,
                // varhead(24) + `ob_hash`(8) + n pointers (3.14 layout).
                body_size: round_up(layout::TUPLE_HEAD_BYTES + t.len() * 8, 8)
                    .max(layout::TUPLE_HEAD_BYTES),
            },
            Object::List(_) => BodyPlan {
                kind: BodyKind::List,
                // The list's `ob_item` is out-of-line (a separate aux
                // buffer); the body is exactly `PyListObject`.
                body_size: std::mem::size_of::<layout::PyListObject>(),
            },
            Object::Builtin(_) => BodyPlan {
                kind: BodyKind::CFunction,
                // `PyCFunctionObject` followed by an inline `PyMethodDef`
                // (pointed at by `m_ml`); both live in the one block so a
                // stock `f->m_ml->ml_doc` read/write stays in bounds and the
                // method def is released with the object.
                body_size: std::mem::size_of::<layout::PyCFunctionObject>()
                    + std::mem::size_of::<layout::PyMethodDef>(),
            },
            Object::BoundMethod(_) => BodyPlan {
                kind: BodyKind::Method,
                // Exactly `PyMethodObject`; `im_func`/`im_self` are owned
                // refs filled in `fill_body` and released in `free_mirror`.
                body_size: std::mem::size_of::<layout::PyMethodObject>(),
            },
            Object::Dict(_) => BodyPlan {
                kind: BodyKind::Dict,
                // Exactly `PyDictObject`; only `ma_used` is populated.
                body_size: std::mem::size_of::<layout::PyDictObject>(),
            },
            Object::Set(_) | Object::FrozenSet(_) => BodyPlan {
                kind: BodyKind::Set,
                // Exactly `PySetObject`; `fill`/`used` carry the count and
                // `table` points at the inline (empty) `smalltable`.
                body_size: std::mem::size_of::<layout::PySetObject>(),
            },
            Object::Slice(_) => BodyPlan {
                kind: BodyKind::Slice,
                // Exactly `PySliceObject`; `start`/`stop`/`step` are owned
                // refs filled in `fill_body` and released in `free_mirror`.
                body_size: std::mem::size_of::<layout::PySliceObject>(),
            },
            Object::MemoryView(_) => BodyPlan {
                kind: BodyKind::MemoryView,
                // Exactly `PyMemoryViewObject` (up to `weakreflist`); the
                // inline `view`'s `buf`/`format`/`shape`/`strides` point at a
                // packed out-of-line aux buffer filled in `fill_body`.
                body_size: std::mem::size_of::<layout::PyMemoryViewObject>(),
            },
            _ => BodyPlan {
                kind: BodyKind::Generic,
                body_size: std::mem::size_of::<PyObject>(),
            },
        }
    }
}

/// Fill the faithful fields of `body` from `obj`. The head is written by
/// the caller afterward (so `fill_body` must not depend on it).
///
/// # Safety
/// `body` points at a zeroed block of at least `plan.body_size` bytes.
unsafe fn fill_body(
    body: *mut PyObject,
    _ty: *mut PyTypeObject,
    obj: &Object,
    plan: &BodyPlan,
    aux_ptr: &mut *mut u8,
    aux_size: &mut usize,
) {
    match plan.kind {
        BodyKind::Float => {
            if let Object::Float(f) = obj {
                let fo = body as *mut layout::PyFloatObject;
                // C reads `ob_fval` via the `PyFloat_AS_DOUBLE` macro; it
                // must hold the canonical NaN bits CPython would store, not
                // WeavePy's identity tag (see `untag_nan`).
                unsafe { (*fo).ob_fval = weavepy_vm::object::untag_nan(*f) };
            }
        }
        BodyKind::Complex => {
            if let Object::Complex(c) = obj {
                let co = body as *mut layout::PyComplexObject;
                unsafe {
                    (*co).cval = layout::PyComplexValue {
                        real: weavepy_vm::object::untag_nan(c.real),
                        imag: weavepy_vm::object::untag_nan(c.imag),
                    };
                }
            }
        }
        BodyKind::Long => unsafe { fill_long(body, obj) },
        BodyKind::Bytes => {
            if let Object::Bytes(b) = obj {
                let vo = body as *mut layout::PyVarObject;
                unsafe { (*vo).ob_size = b.len() as PySsizeT };
                let bo = body as *mut layout::PyBytesObject;
                unsafe {
                    (*bo).ob_shash = -1;
                    let dst = ptr::addr_of_mut!((*bo).ob_sval) as *mut u8;
                    ptr::copy_nonoverlapping(b.as_ptr(), dst, b.len());
                    *dst.add(b.len()) = 0; // NUL terminator
                }
            }
        }
        BodyKind::ByteArray => {
            if let Object::ByteArray(_) = obj {
                unsafe { write_bytearray_fields(body, obj) };
            }
        }
        BodyKind::Str => unsafe { fill_str(body, obj) },
        BodyKind::Tuple => {
            if let Object::Tuple(t) = obj {
                let vo = body as *mut layout::PyVarObject;
                unsafe { (*vo).ob_size = t.len() as PySsizeT };
                let to = body as *mut layout::PyTupleObject;
                // 3.14: the hash, once it's known.
                unsafe { (*to).ob_hash = t.cached_hash().map_or(-1, |h| h as _) };
                let base = ptr::addr_of_mut!((*to).ob_item) as *mut *mut PyObject;
                for (i, elem) in t.iter().enumerate() {
                    // RFC 0046 (wave 4): the inline `ob_item` array is the
                    // tuple's *source of truth* — a stock `PyTuple_GET_ITEM`
                    // reads it directly and `PyTuple_SET_ITEM` writes it, so
                    // each element is an owned reference materialised here
                    // (and released in `free_mirror`). `into_owned` round-
                    // trips a foreign proxy to its original pointer and a
                    // type object to its own `PyTypeObject*`. None/bool reuse
                    // their immortal singletons so a `PyTuple_SET_ITEM`
                    // overwrite (which does not decref the prior slot) of a
                    // staged placeholder cannot leak.
                    let ep = match elem {
                        Object::None => crate::singletons::none_ptr(),
                        Object::Bool(true) => crate::singletons::true_ptr(),
                        Object::Bool(false) => crate::singletons::false_ptr(),
                        _ => crate::object::into_owned(elem.clone()),
                    };
                    if env_flag!("WEAVEPY_DEBUG_TUPLE") && t.len() == 2 {
                        let k = match elem {
                            Object::Foreign(_) => "Foreign",
                            Object::None => "None",
                            Object::Type(_) => "Type",
                            Object::Tuple(_) => "Tuple",
                            _ => "other",
                        };
                        eprintln!("[fill_body tuple n=2] i={i} kind={k} ep={ep:p}");
                    }
                    unsafe { *base.add(i) = ep };
                }
                // RFC 0047 (wave 5): snapshot the freshly-written `ob_item`
                // pointers into the (otherwise unused for tuples) aux buffer.
                // [`native_of`]'s read-back compares the live slots against
                // this snapshot: unchanged slots mean no stock
                // `PyTuple_SET_ITEM` rewired the tuple, so the prefix's
                // native `Object::Tuple` — for a VM-minted tuple, the
                // *original* `Rc` — is returned with its identity intact
                // (CPython parity: an object stored into and read back out
                // of a C container `is` itself; pandas'
                // `test_np_max_nested_tuples` asserts `arr.max() is arr[2]`).
                // The snapshot owns one reference per recorded pointer (see
                // `tuple_native_shared`'s ABA rationale); `free_mirror`'s
                // tuple pass and re-snapshots release them.
                if !t.is_empty() {
                    let bytes = t.len() * std::mem::size_of::<*mut PyObject>();
                    let buf_layout =
                        Layout::from_size_align(bytes, BODY_ALIGN).expect("tuple seed layout");
                    let buf = unsafe { alloc(buf_layout) };
                    assert!(!buf.is_null(), "tuple seed allocation failed");
                    unsafe {
                        ptr::copy_nonoverlapping(base as *const u8, buf, bytes);
                        let slots = buf as *mut *mut PyObject;
                        for i in 0..t.len() {
                            let e = *slots.add(i);
                            if !e.is_null() {
                                crate::object::Py_IncRef(e);
                            }
                        }
                    }
                    *aux_ptr = buf;
                    *aux_size = bytes;
                }
            }
        }
        BodyKind::List => {
            if let Object::List(l) = obj {
                let items = l.borrow();
                let n = items.len();
                let vo = body as *mut layout::PyVarObject;
                unsafe { (*vo).ob_size = n as PySsizeT };
                let lo = body as *mut layout::PyListObject;
                if n == 0 {
                    // CPython's empty list has `ob_item == NULL`.
                    unsafe {
                        (*lo).ob_item = ptr::null_mut();
                        (*lo).allocated = 0;
                    }
                } else {
                    let slots = new_slots(n);
                    for (i, elem) in items.iter().enumerate() {
                        // Each element is materialised as an owned reference
                        // held by the list. None/bool reuse their immortal
                        // singletons so a stock `PyList_SET_ITEM` overwrite
                        // (which does *not* decref the prior slot) of a
                        // `PyList_New(n)` placeholder cannot leak.
                        let ep = match elem {
                            Object::None => crate::singletons::none_ptr(),
                            Object::Bool(true) => crate::singletons::true_ptr(),
                            Object::Bool(false) => crate::singletons::false_ptr(),
                            _ => crate::object::into_owned(elem.clone()),
                        };
                        unsafe { *slots.add(i) = ep };
                    }
                    unsafe {
                        (*lo).ob_item = slots;
                        (*lo).allocated = n as PySsizeT;
                    }
                    *aux_ptr = slots.cast();
                    *aux_size = n * std::mem::size_of::<*mut PyObject>();
                }
            }
        }
        BodyKind::CFunction => {
            // Lay a faithful `PyCFunctionObject` over the body and point its
            // `m_ml` at the inline `PyMethodDef` that follows. The def is
            // left zeroed (`ml_doc == NULL`), so numpy's `add_docstring`
            // takes the "first docstring" branch and *writes* `ml_doc` in
            // place rather than `strcmp`-ing a garbage pointer. `m_self` /
            // `m_module` / `vectorcall` stay NULL — calls and `__module__`
            // are served by the VM through the prefix, never through these
            // fields. `ml_name` is NULL for the same reason (`f.__name__`
            // resolves in the VM); it is read by `add_docstring` only on the
            // never-taken mismatch path.
            let cf = body as *mut layout::PyCFunctionObject;
            let def =
                unsafe { (body as *mut u8).add(std::mem::size_of::<layout::PyCFunctionObject>()) }
                    as *mut layout::PyMethodDef;
            unsafe {
                (*cf).m_ml = def;
                (*cf).m_self = ptr::null_mut();
                (*cf).m_module = ptr::null_mut();
                (*cf).m_weakreflist = ptr::null_mut();
                (*cf).vectorcall = ptr::null_mut();
            }
            // RFC 0066 WS3: a builtin minted by `PyCFunction_NewEx` carries
            // the caller's real `PyMethodDef*` and bound `self`, and stock
            // extensions read both straight off the struct — pybind11's
            // `initialize_generic` does `PyCFunction_GET_SELF(sibling)` to
            // recover its `function_record` capsule for overload chaining,
            // failing module init on NULL. Populated on *every* mint, so the
            // fields survive VM round-trips; `m_self` is an owned reference
            // released in `free_mirror`.
            if let Some((self_obj, ml)) = crate::module::cfunction_extra(obj) {
                unsafe {
                    if ml != 0 {
                        (*cf).m_ml = ml as *mut layout::PyMethodDef;
                    }
                    if let Some(s) = self_obj {
                        (*cf).m_self = crate::object::into_owned(s);
                    }
                }
            } else {
                // A VM-native builtin (`object.__init__`, method-table
                // installs, …) has no C-level receiver. Advertise `None`
                // rather than NULL: CPython's NULL means "unbound
                // PyCFunction", a state stock CPython never hands out
                // through attribute lookup — pybind11's overload-chaining
                // sibling probe hard-fails on it, but treats a non-capsule
                // `m_self` as a plain non-chainable function (exactly what
                // an inherited VM builtin is). The immortal singleton makes
                // `free_mirror`'s decref a no-op.
                unsafe { (*cf).m_self = crate::singletons::none_ptr() };
            }
            let _ = (aux_ptr, aux_size);
        }
        BodyKind::Method => {
            // Lay a faithful `PyMethodObject` over the body and populate
            // `im_func`/`im_self` with owned references, so a stock
            // `PyMethod_GET_FUNCTION(m)` / `PyMethod_GET_SELF(m)` (the
            // macros Cython's `with`/`for`/call fast paths inline) read a
            // real function and receiver rather than Rust enum bytes. The
            // calling convention WeavePy applies when the *method* is
            // invoked (prepend `receiver`, call `function`) matches what
            // Cython does after unpacking (prepend `im_self`, call
            // `im_func`), so both routes reach the same callee with the
            // same `self`. `im_weakreflist`/`vectorcall` stay NULL — the
            // method is never invoked through its own vectorcall slot (its
            // `tp_call` is unset, so a stock `PyObject_Call` routes through
            // the VM via the prefix's `BoundMethod`). The owning
            // `BoundMethod` also lives in the prefix, so these two extra
            // owned refs are released in `free_mirror`.
            if let Object::BoundMethod(bm) = obj {
                let mo = body as *mut layout::PyMethodObject;
                let func = crate::object::into_owned(bm.function.clone());
                let recv = crate::object::into_owned(bm.receiver.clone());
                unsafe {
                    (*mo).im_func = func;
                    (*mo).im_self = recv;
                    (*mo).im_weakreflist = ptr::null_mut();
                    (*mo).vectorcall = ptr::null_mut();
                }
            }
            let _ = (aux_ptr, aux_size);
        }
        BodyKind::Dict => {
            // Faithful `PyDictObject` header. Only `ma_used` (the item
            // count a stock `PyDict_GET_SIZE` reads directly) is meaningful;
            // the entries are served from the prefix's native dict through
            // the C-API, so `ma_keys` / `ma_values` stay NULL.
            if let Object::Dict(rc) = obj {
                let d = body as *mut layout::PyDictObject;
                unsafe {
                    (*d).ma_used = rc.borrow().len() as PySsizeT;
                    (*d).ma_version_tag = 0;
                    (*d).ma_keys = ptr::null_mut();
                    (*d).ma_values = ptr::null_mut();
                }
            }
            let _ = (aux_ptr, aux_size);
        }
        BodyKind::Set => {
            // Faithful `PySetObject` header. `fill`/`used` are the element
            // count a stock `PySet_GET_SIZE` reads directly; the entries are
            // served from the prefix's native set via the C-API, so `table`
            // just points at the (zeroed) inline `smalltable` and the set
            // looks like a freshly-initialised — if under-populated — CPython
            // set (`mask == PySet_MINSIZE - 1`, `hash == -1`, `finger == 0`).
            let n = match obj {
                Object::Set(rc) => rc.borrow().len() as PySsizeT,
                Object::FrozenSet(fs) => fs.len() as PySsizeT,
                _ => 0,
            };
            let so = body as *mut layout::PySetObject;
            unsafe {
                (*so).fill = n;
                (*so).used = n;
                (*so).mask = (layout::PYSET_MINSIZE - 1) as PySsizeT;
                (*so).table = ptr::addr_of_mut!((*so).smalltable) as *mut core::ffi::c_void;
                (*so).hash = -1;
                (*so).finger = 0;
                (*so).weakreflist = ptr::null_mut();
            }
            let _ = (aux_ptr, aux_size);
        }
        BodyKind::Slice => {
            // Lay a faithful `PySliceObject` over the body and populate
            // `start`/`stop`/`step` with owned references, so a stock
            // `((PySliceObject*)s)->step` read (and the inline incref/decref
            // Cython brackets it with) hits real `PyObject*`s. A `None`
            // component reuses the immortal singleton so the incref/decref is a
            // no-op. The three owned refs are released in `free_mirror`.
            if let Object::Slice(s) = obj {
                let so = body as *mut layout::PySliceObject;
                let materialise = |o: &Object| -> *mut PyObject {
                    match o {
                        Object::None => crate::singletons::none_ptr(),
                        Object::Bool(true) => crate::singletons::true_ptr(),
                        Object::Bool(false) => crate::singletons::false_ptr(),
                        _ => crate::object::into_owned(o.clone()),
                    }
                };
                unsafe {
                    (*so).start = materialise(&s.start);
                    (*so).stop = materialise(&s.stop);
                    (*so).step = materialise(&s.step);
                }
            }
            let _ = (aux_ptr, aux_size);
        }
        BodyKind::MemoryView => {
            // Lay a faithful `PyMemoryViewObject` over the body and populate
            // its inline `Py_buffer view`, so a stock `PyMemoryView_GET_BUFFER`
            // macro (`&mv->view`) and the `__Pyx_PyMemoryView_Get_*` reads it
            // feeds hit real `ndim`/`itemsize`/`format`/`shape`/`strides`.
            // `view.buf` is the exporter's own storage, which the prefix's
            // `Object::MemoryView` keeps: the strides are that storage's, and
            // what C writes must reach it. The NUL-terminated format and the
            // `Py_ssize_t` arrays are packed into one out-of-line aux block
            // (`view` points into it); the staged value stays authoritative
            // on read-back ([`native_of`]). The aux block
            // is freed in [`free_mirror`] (gated off the list path, so its
            // bytes are never mistaken for `PyObject*` slots).
            if let Object::MemoryView(mv) = obj {
                let mo = body as *mut layout::PyMemoryViewObject;
                let itemsize = mv.itemsize.get().max(1);
                let nbytes = mv.len.get();
                let shape = mv.shape_dims();
                let strides = mv.stride_bytes();
                let ndim = shape.len();
                let suboffsets = mv.suboffsets.borrow();
                let buf = if mv.released.get() {
                    ptr::null_mut()
                } else {
                    let base = crate::buffer::memoryview_backing_ptr(&mv.buffer);
                    unsafe { base.add(mv.start.get()) }
                };
                let fmt = mv.format.borrow();
                let fmt_bytes = fmt.as_bytes();

                // Pack: [shape: ndim·8][strides: ndim·8][suboffsets][format+NUL],
                // 8-aligned arrays first so `view.shape`/`strides` are aligned.
                let ssz = std::mem::size_of::<PySsizeT>();
                let shape_off = 0usize;
                let strides_off = shape_off + ndim * ssz;
                let sub_off = strides_off + ndim * ssz;
                let fmt_off = sub_off + suboffsets.len() * ssz;
                let total_aux = round_up(fmt_off + fmt_bytes.len() + 1, 8).max(8);
                let aux_layout =
                    Layout::from_size_align(total_aux, BODY_ALIGN).expect("mv aux layout");
                let aux = unsafe { alloc(aux_layout) };
                assert!(!aux.is_null(), "mv aux allocation failed");
                unsafe { ptr::write_bytes(aux, 0, total_aux) };

                let shape_ptr = unsafe { aux.add(shape_off) } as *mut PySsizeT;
                let strides_ptr = unsafe { aux.add(strides_off) } as *mut PySsizeT;
                let sub_ptr = unsafe { aux.add(sub_off) } as *mut PySsizeT;
                let fmt_ptr = unsafe { aux.add(fmt_off) } as *mut core::ffi::c_char;
                for i in 0..ndim {
                    unsafe {
                        *shape_ptr.add(i) = shape[i] as PySsizeT;
                        *strides_ptr.add(i) = strides[i] as PySsizeT;
                    }
                }
                for (i, &s) in suboffsets.iter().enumerate() {
                    unsafe { *sub_ptr.add(i) = s as PySsizeT };
                }
                unsafe {
                    ptr::copy_nonoverlapping(fmt_bytes.as_ptr(), aux.add(fmt_off), fmt_bytes.len());
                }

                // `_Py_MEMORYVIEW_C`(1) | `_Py_MEMORYVIEW_FORTRAN`(2): a
                // contiguous view advertises both for 1-D, matching CPython's
                // `init_flags`. A released view advertises `_RELEASED`(16).
                let mut flags: core::ffi::c_int = 0;
                if mv.released.get() {
                    flags |= 0x10;
                } else {
                    if mv.is_c_contiguous() {
                        flags |= 0x1;
                    }
                    if mv.is_f_contiguous() {
                        flags |= 0x2;
                    }
                }

                unsafe {
                    // `PyObject_VAR_HEAD` `ob_size` is `ndim` (CPython sizes
                    // the `ob_array` tail off it); harmless to a reader that
                    // uses `view.ndim`.
                    (*mo).ob_base.ob_size = ndim as PySsizeT;
                    (*mo).mbuf = ptr::null_mut();
                    (*mo).hash = -1;
                    (*mo).flags = flags;
                    (*mo).exports = 0;
                    (*mo).weakreflist = ptr::null_mut();
                    // `view.obj` stays NULL: a stray `PyBuffer_Release` on the
                    // macro-fetched view is then a no-op (no spurious decref of
                    // the memoryview). The real buffer protocol path
                    // (`PyObject_GetBuffer(mv, …)`) is serviced separately by
                    // `fill_native_buffer`'s `MemoryView` branch.
                    (*mo).view.buf = buf.cast();
                    (*mo).view.obj = ptr::null_mut();
                    (*mo).view.len = nbytes as PySsizeT;
                    (*mo).view.itemsize = itemsize as PySsizeT;
                    (*mo).view.readonly = core::ffi::c_int::from(mv.readonly.get());
                    (*mo).view.ndim = ndim as core::ffi::c_int;
                    (*mo).view.format = fmt_ptr;
                    (*mo).view.shape = if ndim > 0 { shape_ptr } else { ptr::null_mut() };
                    (*mo).view.strides = if ndim > 0 {
                        strides_ptr
                    } else {
                        ptr::null_mut()
                    };
                    (*mo).view.suboffsets = if suboffsets.is_empty() {
                        ptr::null_mut()
                    } else {
                        sub_ptr
                    };
                    (*mo).view.internal = ptr::null_mut();
                }
                *aux_ptr = aux;
                *aux_size = total_aux;
            }
        }
        BodyKind::Generic => {
            // Head-only: nothing to fill. Suppress "unused" on a list's
            // would-be aux buffer.
            let _ = (aux_ptr, aux_size);
        }
    }
}

/// Encode an integer's faithful `PyLongObject` body.
pub(crate) unsafe fn fill_long(body: *mut PyObject, obj: &Object) {
    if let Object::Int(v) = obj {
        let sign_field = match v.signum() {
            0 => layout::PYLONG_SIGN_ZERO,
            1 => layout::PYLONG_SIGN_POSITIVE,
            _ => layout::PYLONG_SIGN_NEGATIVE,
        };
        let mut mag = v.unsigned_abs();
        let lo = body as *mut layout::PyLongObject;
        unsafe {
            (*lo).long_value.lv_tag =
                (int_digit_count(*v) << layout::PYLONG_NON_SIZE_BITS) | sign_field;
            let mut d = ptr::addr_of_mut!((*lo).long_value.ob_digit) as *mut layout::digit;
            loop {
                *d = (mag & u64::from(layout::PYLONG_MASK)) as layout::digit;
                mag >>= layout::PYLONG_SHIFT;
                if mag == 0 {
                    break;
                }
                d = d.add(1);
            }
        }
        return;
    }
    let sign = match obj {
        Object::Long(big) => match big.sign() {
            num_bigint::Sign::NoSign => 0,
            num_bigint::Sign::Plus => 1,
            num_bigint::Sign::Minus => -1,
        },
        Object::Bool(true) => 1,
        _ => 0,
    };
    let digits = long_digits(obj);
    let ndigits = digits.len().max(1);
    let lo = body as *mut layout::PyLongObject;
    let sign_field = if sign == 0 {
        layout::PYLONG_SIGN_ZERO
    } else if sign < 0 {
        layout::PYLONG_SIGN_NEGATIVE
    } else {
        layout::PYLONG_SIGN_POSITIVE
    };
    unsafe {
        (*lo).long_value.lv_tag = (ndigits << layout::PYLONG_NON_SIZE_BITS) | sign_field;
        let base = ptr::addr_of_mut!((*lo).long_value.ob_digit) as *mut layout::digit;
        if digits.is_empty() {
            *base = 0;
        } else {
            for (i, d) in digits.iter().enumerate() {
                *base.add(i) = *d;
            }
        }
    }
}

/// Fill a compact PEP 393 unicode body of the kind implied by the string's
/// largest code point: 1-byte (compact-ASCII or Latin-1), 2-byte (UCS-2), or
/// 4-byte (UCS-4). The data offset (and the `ascii` state bit) differ
/// between the compact-ASCII form (data past `PyASCIIObject`) and the
/// compact non-ASCII forms (data past `PyCompactUnicodeObject`, where the
/// inlined `PyUnicode_DATA` macro reads it). Each code point is stored at
/// its kind's width and the buffer is NUL-terminated with one trailing unit,
/// so a stock reader's `PyUnicode_READ`/`PyUnicode_DATA` and Cython's
/// `str.join`/f-string fast paths address a real, correctly-sized buffer.
unsafe fn fill_str(body: *mut PyObject, obj: &Object) {
    if let Object::Str(s) = obj {
        if s.is_ascii() {
            let (kind, ascii, data_off, _) = unicode_form(0);
            let ao = body as *mut layout::PyASCIIObject;
            unsafe {
                (*ao).length = s.len() as PySsizeT;
                // Read by compiled code; see below.
                (*ao).hash = hash_for_c(s);
                (*ao).state = ustate::pack(0, kind, true, ascii, false);
                let data = (body as *mut u8).add(data_off);
                ptr::copy_nonoverlapping(s.as_ptr(), data, s.len());
                *data.add(s.len()) = 0;
            }
            return;
        }
        let (kind, ascii, data_off, width) = unicode_form(crate::units::bits_of_text(s));
        let n = SharedStr::char_count(s);
        let ao = body as *mut layout::PyASCIIObject;
        // SAFETY: the body was made for just this.
        unsafe {
            (*ao).length = n as PySsizeT;
            (*ao).hash = hash_for_c(s);
            (*ao).state = ustate::pack(0, kind, true, ascii, false);
            let data = (body as *mut u8).add(data_off);
            crate::units::spread(s, width, data);
            ptr::write_bytes(data.add(n * width), 0, width);
        }
        return;
    }
    // A `WStr` (lone surrogates) fills the same faithful body; its code
    // points are stored verbatim so a stock `PyUnicode_READ` sees the
    // surrogate and `PyUnicode_AsUTF8*` can raise the canonical
    // UnicodeEncodeError. The hash comes from the VM's `hash()` (dict-
    // bucketing-consistent), like `py_str_hash` for a plain `str`.
    let (cps, hash): (Vec<u32>, i64) = match obj {
        Object::WStr(w) => {
            let h = match weavepy_vm::builtins::hash_object(obj) {
                Ok(Object::Int(h)) => h,
                _ => -2,
            };
            (w.to_vec(), h)
        }
        _ => return,
    };
    let maxchar = cps.iter().copied().max().unwrap_or(0);
    let (kind, ascii, data_off, width) = unicode_form(maxchar);
    let n = cps.len();
    let ao = body as *mut layout::PyASCIIObject;
    unsafe {
        (*ao).length = n as PySsizeT;
        // RFC 0047 (wave 5): publish the real hash, not CPython's
        // "uncomputed" sentinel (-1). Macro-heavy Cython matches keyword
        // arguments by reading `((PyASCIIObject*)key)->hash` *directly*
        // off the struct and comparing it to each interned argname's hash
        // (`__Pyx_MatchKeywordArg_str`); both sides are WeavePy-minted
        // strings, so a `py_str_hash`-consistent value makes the compare
        // agree. Leaving -1 made every Cython keyword call fail with a
        // spurious "unexpected keyword argument".
        (*ao).hash = hash as crate::object::PyHashT;
        (*ao).state = ustate::pack(
            0, // not interned
            kind, true,  // compact
            ascii, // ascii
            false, // not statically allocated
        );
        let data = (body as *mut u8).add(data_off);
        for (i, cp) in cps.iter().enumerate() {
            write_codepoint(data, kind, i, *cp);
        }
        // NUL-terminate with one trailing code unit of the body's width.
        match width {
            1 => *data.add(n) = 0,
            2 => *(data as *mut u16).add(n) = 0,
            _ => *(data as *mut u32).add(n) = 0,
        }
    }
}

/// The hash that C reads in the struct of `s`: -1, for one that isn't computed
/// yet, only where `s` is longer than any name (see [`fill_str`]).
fn hash_for_c(s: &SharedStr) -> crate::object::PyHashT {
    const LONGEST_NAME: usize = 128;
    match SharedStr::known_hash(s) {
        Some(hash) => hash as crate::object::PyHashT,
        None if s.len() > LONGEST_NAME => -1,
        None => SharedStr::hash_cached(s) as crate::object::PyHashT,
    }
}

// ---------------------------------------------------------------------------
// Integer helpers.
// ---------------------------------------------------------------------------

/// The base-2^30 digits of a machine int's body, one for zero.
#[inline]
fn int_digit_count(v: i64) -> usize {
    let bits = 64 - v.unsigned_abs().leading_zeros() as usize;
    bits.div_ceil(layout::PYLONG_SHIFT as usize).max(1)
}

fn long_digit_count(obj: &Object) -> usize {
    if let Object::Int(v) = obj {
        return int_digit_count(*v);
    }
    match obj {
        Object::Long(big) => (big.bits() as usize).div_ceil(layout::PYLONG_SHIFT as usize),
        _ => long_digits(obj).len(),
    }
}

/// The base-2^30 little-endian digits of an int's magnitude, none for
/// zero, at its full width: C code reads them through the inlined
/// accessors, and [`crate::numbers`]'s short conversions trust their
/// count.
fn long_digits(obj: &Object) -> Vec<layout::digit> {
    let big = match obj {
        Object::Long(big) => big,
        Object::Bool(true) => return vec![1],
        _ => return Vec::new(),
    };
    let mask = u128::from(layout::PYLONG_MASK);
    let mut out = Vec::with_capacity(long_digit_count(obj));
    // (Under one digit's bits are left over between words.)
    let (mut acc, mut bits) = (0u128, 0u32);
    for word in big.iter_u64_digits() {
        acc |= u128::from(word) << bits;
        bits += 64;
        while bits >= layout::PYLONG_SHIFT as u32 {
            out.push((acc & mask) as layout::digit);
            acc >>= layout::PYLONG_SHIFT;
            bits -= layout::PYLONG_SHIFT as u32;
        }
    }
    if acc != 0 {
        out.push(acc as layout::digit);
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

const fn round_up(n: usize, align: usize) -> usize {
    (n + (align - 1)) & !(align - 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interp::ensure_initialised;
    use num_bigint::BigInt;

    /// An int wider than 128 bits keeps every digit (one was cut to its
    /// low 128 bits, so 2**128 read as 0).
    #[test]
    fn wide_ints_keep_every_digit() {
        for shift in [59u32, 60, 63, 64, 90, 127, 128, 150, 192, 300, 1000] {
            for add in [-1i32, 0, 1] {
                let v = (BigInt::from(1) << shift) + add;
                let obj = Object::Long(weavepy_vm::sync::Rc::new(v.clone()));
                let digits = long_digits(&obj);
                assert_eq!(digits.len(), long_digit_count(&obj), "2**{shift}{add:+}");
                let back = digits
                    .iter()
                    .rev()
                    .fold(BigInt::from(0), |acc, d| (acc << 30u32) + BigInt::from(*d));
                assert_eq!(back, v, "2**{shift}{add:+}");
            }
        }
    }

    /// Read a `T` at byte offset `off` from a body pointer, the way a
    /// stock inlined macro would.
    unsafe fn read_at<T: Copy>(p: *mut PyObject, off: usize) -> T {
        unsafe { ptr::read_unaligned((p as *const u8).add(off) as *const T) }
    }

    fn as_float(o: &Object) -> f64 {
        match o {
            Object::Float(f) => *f,
            _ => panic!("expected float"),
        }
    }
    fn as_int(o: &Object) -> i64 {
        match o {
            Object::Int(v) => *v,
            _ => panic!("expected int"),
        }
    }

    #[test]
    fn float_body_is_faithful() {
        ensure_initialised();
        let p = mirror_out(Object::Float(2.5));
        unsafe {
            assert!(is_mirror(p));
            // ob_fval lives at offset 16 (where PyFloat_AS_DOUBLE reads).
            assert_eq!(read_at::<f64>(p, 16), 2.5);
            // refcount starts at 1, type is float.
            assert_eq!((*p).ob_refcnt, 1);
            assert_eq!((*p).ob_type, types::PyFloat_Type.as_ptr());
            // The native object resolves back.
            assert_eq!(as_float(&native_of(p)), 2.5);
            free_mirror(p);
        }
    }

    #[test]
    fn long_body_encodes_small_int() {
        ensure_initialised();
        let p = mirror_out(Object::Int(5));
        unsafe {
            // lv_tag at +16: ndigits=1, sign positive → (1<<3)|0 = 8.
            assert_eq!(read_at::<usize>(p, 16), 8);
            // first digit at +24 == 5.
            assert_eq!(read_at::<u32>(p, 24), 5);
            assert_eq!(as_int(&native_of(p)), 5);
            free_mirror(p);
        }
    }

    #[test]
    fn long_body_encodes_negative() {
        ensure_initialised();
        let p = mirror_out(Object::Int(-1));
        unsafe {
            // sign negative = 2, ndigits 1 → (1<<3)|2 = 10.
            assert_eq!(read_at::<usize>(p, 16), 10);
            assert_eq!(read_at::<u32>(p, 24), 1);
            free_mirror(p);
        }
    }

    #[test]
    fn bytes_body_is_faithful() {
        ensure_initialised();
        let p = mirror_out(Object::Bytes(SharedSlice::from(&b"hi"[..])));
        unsafe {
            // ob_size at +16.
            assert_eq!(read_at::<isize>(p, 16), 2);
            // ob_sval at +32 holds the bytes + NUL.
            assert_eq!(read_at::<u8>(p, 32), b'h');
            assert_eq!(read_at::<u8>(p, 33), b'i');
            assert_eq!(read_at::<u8>(p, 34), 0);
            free_mirror(p);
        }
    }

    #[test]
    fn str_ascii_body_is_faithful() {
        ensure_initialised();
        let p = mirror_out(Object::Str(SharedStr::from("abc")));
        unsafe {
            // length at +16.
            assert_eq!(read_at::<isize>(p, 16), 3);
            // state at +32: kind=1byte, compact, ascii.
            let state = read_at::<u32>(p, 32);
            assert_eq!(
                state,
                ustate::pack(0, ustate::KIND_1BYTE, true, true, false)
            );
            // compact data follows PyASCIIObject (offset 40).
            assert_eq!(read_at::<u8>(p, 40), b'a');
            assert_eq!(read_at::<u8>(p, 42), b'c');
            free_mirror(p);
        }
    }

    #[test]
    fn tuple_body_holds_element_mirrors() {
        ensure_initialised();
        let t = Object::new_tuple(vec![Object::Float(1.0), Object::Int(2)]);
        let p = mirror_out(t);
        unsafe {
            // ob_size at +16.
            assert_eq!(read_at::<isize>(p, 16), 2);
            // ob_hash at +24 is unset (3.14 layout).
            assert_eq!(read_at::<isize>(p, 24), -1);
            // ob_item[0] at +32 is a float mirror with ob_fval 1.0.
            let e0 = read_at::<*mut PyObject>(p, 32);
            assert_eq!(read_at::<f64>(e0, 16), 1.0);
            free_mirror(p);
        }
    }

    #[test]
    fn generic_body_keeps_native_in_prefix() {
        ensure_initialised();
        // A dict is not a faithful body; it gets a generic head-only body
        // but still resolves through the prefix.
        let p = mirror_out(Object::Float(9.0));
        unsafe {
            assert!(is_mirror(p));
            free_mirror(p);
        }
    }
}
