//! Faithful inline instance bodies (RFC 0045, wave 3).
//!
//! Wave 1 gave WeavePy's *built-in* values layout-faithful mirrors so a
//! stock extension's inlined field reads (`PyFloat_AS_DOUBLE`, …) land on
//! real CPython-shaped memory. Wave 2 readied stock *types*, but stored
//! their instance state in `__dict__` (the side-allocated `_core_addr`
//! pattern) because a C struct field read at a fixed `tp_basicsize`
//! offset (`((MyType *)self)->field`) was not yet stable across the
//! boundary — every crossing minted a fresh box.
//!
//! This module closes that gap. An instance of an **inline-storage
//! extension type** ([`crate::types::is_inline_instance_type`] — a
//! `PyType_FromSpec` / `PyType_Ready` type that declares
//! `tp_basicsize > sizeof(PyObject)`) is materialised **once** into a
//! `tp_basicsize`-sized faithful body — `[PyObject head | inline fields |
//! inline var-data]` — via [`crate::mirror::alloc_instance_body`]. The
//! body is **owned by the native [`PyInstance`]** (recorded in its
//! `c_body` cell) and presents the **same pointer** on every crossing, so
//! `self->field` written in one C call is still there in the next, and
//! the Python view (`obj.field` via `tp_members`) reads the same bytes.
//!
//! ## Lifetime
//!
//! Two halves reference each other; exactly one edge is strong, so there
//! is no cycle:
//!
//! * The **instance owns the body.** [`PyInstance`]'s `Drop` frees the
//!   block (via the `register_instance_body_free` hook installed by
//!   [`install`]) — running the type's custom `tp_dealloc` first for
//!   faithful resource cleanup.
//! * The **body borrows the instance** through a `Weak<PyInstance>` in its
//!   [`MirrorPrefix`](crate::mirror::MirrorPrefix), so
//!   [`crate::mirror::native_of`] resolves the pointer back to *the same*
//!   instance without owning it.
//! * While **C holds at least one reference** (the body's `ob_refcnt` is
//!   positive) the prefix's `obj` pins the instance with a real `Rc`, so a
//!   pointer handed to C never dangles even if the VM drops its last
//!   reference first. When C's refcount reaches zero
//!   ([`release_c_ownership`]) that pin is dropped; the block survives as
//!   long as the VM still references the instance, and is reclaimed with
//!   the instance otherwise.

use weavepy_vm::object::Object;
use weavepy_vm::sync::Rc;
use weavepy_vm::types::PyInstance;

use crate::lock::GilMutex;
use crate::object::{PyObject, PySsizeT};
use crate::types::PyTypeObject;

// The pin that keeps an instance alive for C is the prefix's own `obj`
// field, which holds the instance exactly while the body's C refcount is
// positive. It is the strong edge that keeps the native instance (and
// therefore its faithful body) alive for C even after the VM has dropped its
// last reference; the prefix's other link, `inst`, is a `Weak`, so there is
// no ownership cycle. A pin is always moved out of the prefix before it's
// dropped, since dropping the last `Rc` runs `PyInstance::drop` and the free
// hook, which frees the prefix.

/// Install the VM hook that frees an instance's faithful body when the
/// instance is collected (RFC 0045, wave 3). Idempotent; called from
/// [`crate::interp::ensure_initialised`].
pub fn install() {
    weavepy_vm::types::register_instance_body_free(free_instance_body_hook);
    weavepy_vm::types::register_instance_body_keep(crate::object::keep_instance_for_c);
    weavepy_vm::park::register_pair_free(free_parked_body);
    weavepy_vm::types::register_ext_construct(crate::dunder_shim::construct);
    weavepy_vm::types::register_ext_ctor(weavepy_vm::types::ExtCtorFns {
        find: crate::dunder_shim::find_ctor,
        call: crate::dunder_shim::call_ctor,
    });
    weavepy_vm::types::register_ext_new(crate::dunder_shim::is_new_shim);
    weavepy_vm::types::register_ext_sizes(crate::types::sizes_of_ext);
    weavepy_vm::types::register_ext_next(crate::dunder_shim::step);
    weavepy_vm::types::register_ext_direct(crate::dunder_shim::direct_of);
    weavepy_vm::types::register_ext_item(crate::dunder_shim::item);
    weavepy_vm::types::register_ext_call_kw(crate::module::call_with_names);
    // RFC 0076 WS1: let `sys.getrefcount` discount clones held only by
    // the pin caches (parked identity boxes, dead scalar/tuple pins).
    weavepy_vm::gc_trace::register_pin_clone_count(crate::object::pin_clone_count_hook);
    // …and *add* raw C refs an extension took with the inline Py_INCREF
    // macro (no Rc clone to count — test_nditer test_iter_refcount).
    weavepy_vm::gc_trace::register_extra_c_refs(crate::object::extra_c_refs_hook);
    crate::mirror::register_away();
}

/// Hand `inst` to C as its single, stable faithful body (RFC 0045).
///
/// On the **first** crossing the body is allocated `tp_basicsize` bytes
/// wide (its `ob_refcnt` starts at 1, representing C's borrow) and
/// recorded in `inst.c_body`; subsequent crossings return that same
/// pointer. Either way C's borrow is pinned in the prefix for the
/// lifetime of the reference, and the returned pointer carries one C
/// reference the caller owns.
pub fn instance_body_out(inst: &Rc<PyInstance>, ty: *mut PyTypeObject) -> *mut PyObject {
    let existing = inst.c_body.get();
    if existing == 0 {
        // First crossing: mint the faithful body. `alloc_instance_body`
        // starts it at refcount 1 — that is C's borrow, so pin the
        // instance for as long as the reference lives.
        let basicsize =
            unsafe { (*ty).tp_basicsize }.max(std::mem::size_of::<PyObject>() as PySsizeT) as usize;
        let body = attach_body(inst, ty, basicsize);
        // RFC 0029 (wave 5): a `datetime`/`date`/`time`/`timedelta`
        // instance crossing into C is materialised into a byte-faithful
        // body so the inlined `PyDateTime_GET_*` accessor macros (which
        // pandas' tslibs read directly) see correct data. A no-op for
        // every other inline type.
        crate::datetime_api::maybe_pack_datetime_body(body, ty, inst);
        return body;
    }

    // Re-crossing: the body already exists and outlived any previous C
    // reference (the instance owns it). Re-establish C's borrow.
    let body = existing as *mut PyObject;
    if crate::mirror::body_trace_enabled() {
        // Verify the cached body still resolves back to *this* instance.
        let resolved = unsafe { crate::mirror::native_of(body) };
        let matches = matches!(&resolved, weavepy_vm::object::Object::Instance(other)
            if weavepy_vm::sync::Rc::ptr_eq(other, inst));
        if !matches {
            let tn = unsafe { crate::object::debug_type_name(body) };
            eprintln!(
                "[STALE-CBODY] inst=0x{:x} cls={} c_body=0x{:x} body-type={} resolved-to={}",
                weavepy_vm::sync::Rc::as_ptr(inst) as usize,
                inst.cls().name,
                body as usize,
                tn,
                resolved.type_name_owned(),
            );
        }
    }
    let head = unsafe { &mut *body };
    if head.ob_refcnt <= 0 {
        head.ob_refcnt = 1;
        strong_pin(body, inst);
    } else {
        head.ob_refcnt += 1;
    }
    body
}

/// Hand a **container-subclass** instance — a VM `class C(list)` /
/// `class C(tuple)` (pandas' `FrozenList`, every `namedtuple`) — to C as
/// a faithful `PyListObject`/`PyTupleObject`-shaped body (RFC 0047,
/// wave 5). CPython lays such instances out as real container structs
/// with the subclass in `ob_type`, and stock extensions classify with
/// `PyList_Check`/`PyTuple_Check` (a `tp_flags` bit test) then read the
/// layout through the `PyList_GET_ITEM`/`PyTuple_GET_ITEM`/`Py_SIZE`
/// macros — no function call to interpose. A plain identity box (Rust
/// payload where C expects `ob_item`) read that way is garbage: pandas'
/// ujson serializer walked `FrozenList`'s payload bytes as a pointer
/// array and segfaulted on `to_json(orient="table")`.
///
/// Same identity / caching / pinning contract as
/// [`instance_body_out`]. Returns `None` when `ty` is not a registered
/// container-body type — the caller falls through to the identity box.
pub fn container_body_out(inst: &Rc<PyInstance>, ty: *mut PyTypeObject) -> Option<*mut PyObject> {
    if !crate::types::is_container_body_type(ty) {
        return None;
    }
    let existing = inst.c_body.get();
    if existing != 0 {
        // Re-crossing: same pointer, re-establish C's borrow (mirrors
        // `instance_body_out`).
        let body = existing as *mut PyObject;
        let head = unsafe { &mut *body };
        if head.ob_refcnt <= 0 {
            head.ob_refcnt = 1;
            strong_pin(body, inst);
        } else {
            head.ob_refcnt += 1;
        }
        return Some(body);
    }
    use crate::layout::tpflags;
    let flags = unsafe { (*ty).tp_flags };
    let is_list = flags & tpflags::LIST_SUBCLASS != 0;
    let basicsize =
        unsafe { (*ty).tp_basicsize }.max(std::mem::size_of::<PyObject>() as PySsizeT) as usize;
    let body_bytes = if is_list {
        basicsize.max(std::mem::size_of::<crate::layout::PyListObject>())
    } else {
        // Tuple elements live inline after the var head.
        let n = match inst.native.get() {
            Some(weavepy_vm::object::Object::Tuple(t)) => t.len(),
            _ => 0,
        };
        basicsize.max(crate::layout::TUPLE_HEAD_BYTES + n * std::mem::size_of::<*mut PyObject>())
    };
    let body = attach_body(inst, ty, body_bytes);
    if is_list {
        unsafe { crate::mirror::pack_list_subclass_body(body) };
    } else {
        unsafe { crate::mirror::pack_tuple_subclass_body(body) };
    }
    Some(body)
}

/// Allocate a faithful, zeroed inline instance for `ty` directly from C
/// (RFC 0045) — the `PyType_GenericAlloc` path for inline-storage types.
/// Mints a fresh [`PyInstance`] bound to `ty`'s bridged class, gives it a
/// `tp_basicsize + nitems * tp_itemsize`-wide body (refcount 1), and pins
/// C's ownership. Returns null if `ty` is not a bridged type.
pub fn make_inline_instance(ty: *mut PyTypeObject, nitems: PySsizeT) -> *mut PyObject {
    let Some(cls) = (unsafe { crate::types::bridge_ref(ty) }) else {
        return std::ptr::null_mut();
    };
    if nitems == 0 {
        if let Some(body) = unparked(ty, cls) {
            return body;
        }
    }
    let cls = cls.clone();
    let basicsize =
        unsafe { (*ty).tp_basicsize }.max(std::mem::size_of::<PyObject>() as PySsizeT) as usize;
    let mut itemsize = unsafe { (*ty).tp_itemsize }.max(0) as usize;
    let mut min_body = 0usize;
    // A container-body type (RFC 0047, wave 5) needs at least the real
    // container struct: its synthesised `tp_basicsize`/`tp_itemsize` are
    // identity-box values, not CPython's.
    if crate::types::is_container_body_type(ty) {
        use crate::layout::tpflags;
        let flags = unsafe { (*ty).tp_flags };
        if flags & tpflags::LIST_SUBCLASS != 0 {
            min_body = std::mem::size_of::<crate::layout::PyListObject>();
        } else {
            min_body = crate::layout::TUPLE_HEAD_BYTES;
            itemsize = itemsize.max(std::mem::size_of::<*mut PyObject>());
        }
    }
    let body_bytes = (basicsize + nitems.max(0) as usize * itemsize).max(min_body);
    // A builtin-container subclass needs its native payload seeded at
    // allocation, matching the VM's own `instantiate` — sqlalchemy's
    // `cdef class immutabledict(dict)` allocates through this path and
    // `dict.__init__` then demands a real dict payload on the instance.
    let inst = {
        let bt = weavepy_vm::builtin_types::builtin_types();
        let native: Option<Object> = if !crate::types::has_container_base(ty, &cls) {
            None
        } else if cls.is_subclass_of(&bt.dict_) {
            Some(Object::Dict(weavepy_vm::sync::Rc::new(
                weavepy_vm::sync::RefCell::new(weavepy_vm::object::DictData::default()),
            )))
        } else if cls.is_subclass_of(&bt.list_) {
            Some(Object::List(weavepy_vm::sync::Rc::new(
                weavepy_vm::sync::RefCell::new(Vec::new()),
            )))
        } else if cls.is_subclass_of(&bt.set_) {
            Some(Object::Set(weavepy_vm::sync::Rc::new(
                weavepy_vm::sync::RefCell::new(weavepy_vm::object::SetData::default()),
            )))
        } else {
            None
        };
        match native {
            Some(n) => Rc::new(PyInstance::with_native(cls, n)),
            None => Rc::new(PyInstance::new(cls)),
        }
    };
    let traced = crate::gc_bridge::tracked_when_made(ty);
    if !traced && defers_tracking(ty) {
        inst.defer_tracking();
    }
    let body = attach_body(&inst, ty, body_bytes);
    if traced {
        weavepy_vm::gc_trace::track(&Object::Instance(inst));
    }
    // CPython's `PyType_GenericAlloc` initialises a var-sized instance with
    // `PyObject_InitVar`, which stamps `ob_size = nitems`. numpy's
    // `PyArray_Scalar` depends on this for STRING scalars: it calls
    // `type->tp_alloc(type, itemsize)` and then memcpys the payload into
    // `ob_sval` *without* touching the size — a zeroed `ob_size` reads back
    // as an empty `np.bytes_`.
    if !body.is_null() && unsafe { (*ty).tp_itemsize } != 0 {
        let vo = body as *mut crate::layout::PyVarObject;
        unsafe { (*vo).ob_size = nitems.max(0) };
    }
    // A tuple-shaped body (tuple subclass, struct sequence) carries the
    // 3.14 `ob_hash` cache ahead of `ob_item`; CPython's `tuple_alloc`
    // stamps it unset.
    if !body.is_null()
        && unsafe { (*ty).tp_flags } & crate::layout::tpflags::TUPLE_SUBCLASS != 0
        && body_bytes >= crate::layout::TUPLE_HEAD_BYTES
    {
        let to = body as *mut crate::layout::PyTupleObject;
        unsafe { (*to).ob_hash = -1 };
    }
    body
}

/// An instance for the struct at `p`, whose own is gone: C kept the struct in
/// a list of free ones, and has made another object of it, or it has a
/// reference that the instance's end didn't know of. The object is an
/// instance as any other from here on. `None` for a type whose instances
/// have a value of the VM's, which went with the first instance.
///
/// # Safety
/// `p` must be an instance's body whose instance is gone, and whose
/// `tp_dealloc` isn't running.
pub(crate) unsafe fn adopt(p: *mut PyObject) -> Option<Object> {
    let (ty, live) = unsafe { ((*p).ob_type, (*p).ob_refcnt) };
    let cls = unsafe { crate::types::bridge_ref(ty) }?;
    if live <= 0
        || crate::object::is_immortal_refcnt(live)
        || crate::types::is_container_body_type(ty)
        || crate::types::has_container_base(ty, cls)
        || (crate::types::has_native_value_base(ty) && !crate::types::is_number(ty))
        || cls.is_subclass_of(&weavepy_vm::builtin_types::builtin_types().base_exception)
    {
        return None;
    }
    let inst = Rc::new(PyInstance::new(cls.clone()));
    if defers_tracking(ty) {
        inst.defer_tracking();
    }
    inst.c_body.set(p as usize);
    if crate::types::has_native_value_base(ty) {
        unsafe { crate::mirror::seed_native_value(p, ty, &inst) };
    }
    let object = Object::Instance(inst.clone());
    unsafe {
        let pre = crate::mirror::prefix_of(p);
        (*pre).inst = Some(Rc::downgrade(&inst));
        (*pre).renew(object.clone());
        if crate::gc_bridge::tracked_when_made(ty) {
            weavepy_vm::gc_trace::track(&object);
        }
    }
    Some(object)
}

/// Allocate the faithful body, record it on `inst`, and pin C's borrow.
/// Shared by [`instance_body_out`] (first crossing) and
/// [`make_inline_instance`] (C-side alloc). The body's refcount is 1.
fn attach_body(inst: &Rc<PyInstance>, ty: *mut PyTypeObject, body_bytes: usize) -> *mut PyObject {
    let weak = Rc::downgrade(inst);
    let body = crate::mirror::alloc_instance_body(ty, body_bytes, weak);
    inst.c_body.set(body as usize);
    strong_pin(body, inst);
    body
}

/// The pointer C has of a value for the length of one call, whose caller
/// holds the value.
///
/// An instance that has a pointer of its own and that C has no other
/// reference to is lent as it is: nothing has to pin it, since it outlives
/// the call. Any other value
/// crosses as [`crate::object::into_owned`] has it.
///
/// An object of an extension's own has a reference more for the length of
/// the call: C may change in place what has only one, and any number of the
/// VM's values share the one that they have.
pub(crate) struct Lent<'a> {
    ptr: *mut PyObject,
    held: Held<'a>,
}

/// What a [`Lent`] pointer needs at the end of the call.
enum Held<'a> {
    /// Its reference released.
    Owned,
    /// The instance pinned, if C kept a reference to it.
    Unpinned(&'a Rc<PyInstance>),
    /// Its reference taken back.
    Foreign,
}

impl<'a> Lent<'a> {
    pub(crate) fn new(value: &'a Object) -> Self {
        Self::of(value)
    }

    /// [`Self::new`] in line.
    #[inline(always)]
    pub(crate) fn of(value: &'a Object) -> Self {
        if let Object::Instance(inst) = value {
            if inst.c_body.is_set() && !weavepy_vm::gil::free_threading_enabled() {
                let ptr = inst.c_body.get() as *mut PyObject;
                let head = unsafe { &mut *ptr };
                if head.ob_refcnt <= 0 && (is_inline(head) || crate::object::box_has_home(ptr)) {
                    head.ob_refcnt = 1;
                    return Self {
                        ptr,
                        held: Held::Unpinned(inst),
                    };
                }
            }
        } else if let Object::Foreign(soul) = value {
            let ptr = soul.ptr as *mut PyObject;
            unsafe { crate::object::Py_IncRef(ptr) };
            return Self {
                ptr,
                held: Held::Foreign,
            };
        }
        Self {
            ptr: crate::object::into_owned(value.clone()),
            held: Held::Owned,
        }
    }

    /// [`Self::of`], with less to do for a list or a tuple that only the
    /// call has (`own`: a reference in `value` is the call's).
    #[inline(always)]
    pub(crate) fn given(value: &'a Object, own: bool) -> Self {
        if own && matches!(value, Object::List(_) | Object::Tuple(_)) {
            if let Some(ptr) = crate::bare::of_alone(value) {
                return Self {
                    ptr,
                    held: Held::Owned,
                };
            }
        }
        Self::of(value)
    }

    #[inline]
    pub(crate) fn ptr(&self) -> *mut PyObject {
        self.ptr
    }

    /// The pointer, and whether it's for [`Self::give_back`] to release
    /// rather than `Py_DecRef`.
    pub(crate) fn into_raw(self) -> (*mut PyObject, bool) {
        let lent = std::mem::ManuallyDrop::new(self);
        (lent.ptr, matches!(lent.held, Held::Unpinned(_)))
    }

    /// Release `ptr`, which was lent unpinned for `value`.
    pub(crate) fn give_back(ptr: *mut PyObject, value: &'a Object) {
        let held = match value {
            Object::Instance(inst) => Held::Unpinned(inst),
            _ => Held::Owned,
        };
        drop(Self { ptr, held });
    }
}

#[inline]
fn is_inline(head: &PyObject) -> bool {
    crate::types::known_flags(head.ob_type) & crate::types::tyflag::INLINE != 0
}

impl Drop for Lent<'_> {
    #[inline]
    fn drop(&mut self) {
        let inst = match self.held {
            Held::Unpinned(inst) => inst,
            Held::Foreign => {
                // (The value has one still.)
                let head = unsafe { &mut *self.ptr };
                if head.ob_refcnt > 1 && !crate::object::is_immortal_refcnt(head.ob_refcnt) {
                    head.ob_refcnt -= 1;
                } else {
                    unsafe { crate::object::Py_DecRef(self.ptr) };
                }
                return;
            }
            Held::Owned => {
                unsafe { crate::object::Py_DecRef(self.ptr) };
                return;
            }
        };
        let head = unsafe { &mut *self.ptr };
        head.ob_refcnt -= 1;
        if head.ob_refcnt > 0 {
            // C kept a reference, which holds the instance from now on.
            if is_inline(head) {
                strong_pin(self.ptr, inst);
            } else {
                crate::object::pin_box(self.ptr, Some(inst));
            }
            return;
        }
        head.ob_refcnt = 0;
        if !is_inline(head) {
            crate::object::pin_box(self.ptr, None);
        }
        crate::containers::invalidate_borrowed_cache(self.ptr);
        crate::argparse::drop_tethered(self.ptr);
    }
}

/// Pin the instance in the prefix of its body. The previous value (if
/// any) is dropped last — dropping an `Rc<PyInstance>` can run
/// `PyInstance::drop` → the free hook, which reads the prefix.
pub(crate) fn strong_pin(body: *mut PyObject, inst: &Rc<PyInstance>) {
    if crate::mirror::body_trace_enabled() {
        let tn = unsafe { crate::object::debug_type_name(body) };
        if tn.contains("Engine") || tn.contains("BlockManager") {
            let rc = unsafe { (*body).ob_refcnt };
            eprintln!("[PIN] body=0x{:x} type={} refcnt={}", body as usize, tn, rc);
        }
    }
    let pre = unsafe { crate::mirror::prefix_of(body) };
    let previous = unsafe { std::mem::replace(&mut (*pre).obj, Object::Instance(inst.clone())) };
    drop(previous);
}

/// End C's borrow of an inline instance body (RFC 0045): its C refcount
/// has reached zero. Drops the pin — the block itself is owned
/// by the instance and is freed when the instance is collected (which may
/// happen synchronously here, if the VM also holds no further reference).
///
/// # Safety
/// `p` must be a faithful instance body
/// ([`crate::mirror::is_instance_body`]).
pub unsafe fn release_c_ownership(p: *mut PyObject) {
    if crate::mirror::body_trace_enabled() {
        let tn = unsafe { crate::object::debug_type_name(p) };
        if tn.contains("Engine") || tn.contains("BlockManager") {
            let rc = unsafe { (*p).ob_refcnt };
            eprintln!(
                "[RELEASE-C] body=0x{:x} type={} refcnt={}",
                p as usize, tn, rc
            );
        }
    }
    let pre = unsafe { crate::mirror::prefix_of(p) };
    let pinned = unsafe { std::mem::replace(&mut (*pre).obj, Object::None) };
    if matches!(pinned, Object::Instance(_)) {
        // C just dropped what may be this instance's last program-visible
        // reference; the plain `Rc` drop below reclaims it then (running
        // `tp_dealloc` through the free hook), as CPython's would.
    } else if unsafe { crate::mirror::is_orphaned_instance_body(p) }
        && !body_free_in_flight(p as usize)
    {
        if crate::mirror::body_trace_enabled() {
            eprintln!(
                "[ORPHAN-REAP] body=0x{:x} refcnt={} — deferred dealloc",
                p as usize,
                unsafe { (*p).ob_refcnt }
            );
        }
        // RFC 0075 WS9: no pin *and* the owning instance is already
        // collected — this is an orphaned body (the free hook deferred its
        // dealloc because C still held inline-acquired references; see the
        // orphan branch there). This zero-crossing is the last reference
        // anywhere, so run the deferred dealloc + free now. Both decref
        // routes land here: our exported `Py_DecRef` via `free_box`, and
        // the stock inlined `Py_DECREF` via `_Py_Dealloc` → `free_box`.
        // The in-flight guard breaks the re-entry loop: the dealloc's own
        // self-refcount guard (Cython increfs/decrefs `o` around
        // `__dealloc__`) crosses zero again and lands back here.
        unsafe { dealloc_and_free_body(p) };
        return;
    }
    drop(pinned);
}

/// [`release_c_ownership`] of an instance that may have no other owner: one
/// that hasn't goes to its class's spare ones, or is freed, from here.
///
/// # Safety
/// As [`release_c_ownership`]'s.
#[inline]
pub(crate) unsafe fn end_body(p: *mut PyObject) {
    let pinned = unsafe { &mut (*crate::mirror::prefix_of(p)).obj };
    if matches!(&*pinned, Object::Instance(inst) if Rc::strong_count(inst) == 1)
        && weavepy_vm::rc::enter_shallow_release()
    {
        if let Object::Instance(inst) = std::mem::replace(pinned, Object::None) {
            // (One given back dies as any other does.)
            drop(park_dead(p, inst));
        }
        weavepy_vm::rc::leave_release();
        return;
    }
    unsafe { release_c_ownership(p) };
}

thread_local! {
    /// Bodies whose deferred dealloc ([`dealloc_and_free_body`]) is
    /// currently on the stack (RFC 0075 WS9). A Cython `tp_dealloc`
    /// increfs/decrefs `self` around `__dealloc__`, re-crossing zero and
    /// re-entering [`release_c_ownership`]'s orphan arm — without this
    /// guard the same body deallocs recursively until the stack blows.
    static BODY_FREE_IN_FLIGHT: std::cell::RefCell<Vec<usize>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn body_free_in_flight(body: usize) -> bool {
    // `try_with`: this is reachable from `Object` drops that run while
    // the thread's own TLS is being destroyed (a parked
    // `PENDING_CEXT_DROPS` queue dying at thread exit) — `with` would
    // panic-abort inside a destructor. See [`tls_dead`].
    BODY_FREE_IN_FLIGHT
        .try_with(|s| s.borrow().contains(&body))
        .unwrap_or(false)
}

/// True when this thread's TLS has already been (or is being) torn
/// down. Extension `tp_dealloc` code must not run past that point —
/// the reentrancy/consent guards it depends on are gone, and the VM
/// state it may re-enter is dying with the thread. Callers leak the
/// body instead, matching CPython's own no-finalization-guarantee at
/// thread/process exit.
fn tls_dead() -> bool {
    BODY_FREE_IN_FLIGHT.try_with(|_| ()).is_err()
}

thread_local! {
    /// Consent window for [`free_instance_body_hook`]: while it runs an
    /// extension `tp_dealloc` for body `ptr`, this holds `(ptr, false)`.
    /// The absorbing `tp_free` entry points ([`crate::memory::
    /// PyObject_Free`], [`crate::gc_bridge::PyObject_GC_Del`]) flip the
    /// flag when they see that same body — proof the dealloc *released*
    /// the object rather than stashing its raw pointer in a freelist.
    static BODY_FREE_CONSENT: std::cell::Cell<(usize, bool)> =
        const { std::cell::Cell::new((0, false)) };
}

/// Called by the absorbing `tp_free` paths: record that the extension's
/// `tp_dealloc` explicitly released `body` (see [`BODY_FREE_CONSENT`]).
/// Whether `body` is the one being released.
pub(crate) fn note_body_free_consented(body: usize) -> bool {
    BODY_FREE_CONSENT
        .try_with(|c| {
            let ours = c.get().0 == body;
            if ours {
                c.set((body, true));
            }
            ours
        })
        .unwrap_or(false)
}

/// VM hook: free an instance's faithful body when the instance is
/// collected (registered by [`install`]). Runs the type's *custom*
/// `tp_dealloc` once for faithful resource cleanup (e.g. freeing a
/// `self->data` buffer), then releases the block. A stock dealloc's
/// `tp_free(self)` / `PyObject_Free(self)` / `PyObject_GC_Del(self)` on
/// this body is absorbed (see [`crate::memory::PyObject_Free`]).
fn free_instance_body_hook(body: usize) {
    if body == 0 {
        return;
    }
    let p = body as *mut PyObject;
    if crate::mirror::body_trace_enabled() {
        let tn = unsafe { crate::object::debug_type_name(p) };
        eprintln!("[FREE-HOOK] body=0x{body:x} type={tn}");
    }
    // A *non-inline* instance's `c_body` holds a plain identity
    // `PyObjectBox`, not a faithful mirror body.
    if !unsafe { crate::mirror::is_instance_body(p) } {
        unsafe { crate::object::free_instance_box(p) };
        return;
    }
    // The instance only reaches `Drop` once its strong count is zero, and
    // the prefix's pin *is* a strong count — so no pin can remain here.
    debug_assert!(
        matches!(unsafe { &(*crate::mirror::prefix_of(p)).obj }, Object::None),
        "RFC 0045: instance collected while C still owned its body"
    );

    // RFC 0075 WS9: the body's C refcount can be positive here even though
    // the pin is gone. The pin tracks references acquired through *our*
    // entry points, but an extension that keeps a borrowed registry of its
    // objects re-acquires one with the **inlined** `Py_INCREF` macro — a
    // direct field increment we never observe. lxml's per-document proxy
    // registry is the motivating case: the root `_Element` proxy's C refs
    // dropped to zero during iteration (pin released, body kept by the VM
    // instance), then `_FeedParser.close()`'s `getProxy()` re-increfed the
    // *same* body and Cython stored it in `iterparse.root`. Deallocating
    // now would leave that reference dangling — a use-after-free plus a
    // second dealloc when `iterparse` dies, the source of the lxml suite's
    // mid-run segfaults (`tostring(context.root)` jumped through a zeroed
    // `ob_type`). Orphan the block instead: it lives on as a C-owned
    // object (crossings proxy it as foreign — see `clone_object`), and the
    // deferred dealloc runs when C's refcount finally reaches zero
    // (`release_c_ownership`'s dead-`Weak` arm).
    let live = unsafe { (*p).ob_refcnt };
    if crate::mirror::body_trace_enabled() {
        eprintln!("[FREE-HOOK-RC] body=0x{body:x} refcnt={live}");
    }
    if live > 0 {
        if crate::mirror::body_trace_enabled() {
            eprintln!("[ORPHAN] body=0x{body:x} outlives its instance (C refcnt={live})");
        }
        return;
    }

    unsafe { dealloc_and_free_body(p) };
    release_what_it_held();
}

/// The instance that C has just made and gives its only reference to,
/// whose pointer is `p` and type `ty`: taken from its struct, where it's
/// pinned, rather than copied and the pin then dropped. `None` for any
/// other value.
///
/// # Safety
/// `p` is one of ours, with a reference count of one, which goes with it.
#[inline]
pub(crate) unsafe fn take_pinned(p: *mut PyObject, ty: *mut PyTypeObject) -> Option<Object> {
    use crate::types::tyflag;
    const KIND: usize = tyflag::FAITHFUL | tyflag::INLINE | tyflag::VALUE_BASE_KNOWN;
    let flags = crate::types::known_flags(ty);
    if flags & KIND != tyflag::INLINE | tyflag::VALUE_BASE_KNOWN {
        return None;
    }
    let pre = unsafe { &mut *crate::mirror::prefix_of(p) };
    let Object::Instance(inst) = &pre.obj else {
        return None;
    };
    if flags & tyflag::VALUE_BASE != 0 && inst.native.get().is_none() {
        unsafe { crate::mirror::seed_native_value(p, ty, inst) };
    }
    if pre.list_synced() || crate::mirror::watch_enabled() || crate::mirror::body_trace_enabled() {
        return None;
    }
    crate::containers::invalidate_borrowed_cache(p);
    crate::argparse::drop_tethered(p);
    unsafe { (*p).ob_refcnt = 0 };
    Some(std::mem::replace(&mut pre.obj, Object::None))
}

/// The bytes of `ty`'s instances' structs, when all are the same size.
#[inline]
fn fixed_size(ty: *mut PyTypeObject) -> Option<usize> {
    let ty = unsafe { &*ty };
    (ty.tp_itemsize == 0)
        .then(|| (ty.tp_basicsize.max(0) as usize).max(std::mem::size_of::<PyObject>()))
}

/// The VM's last reference to `inst`, whose pointer C has is `p`, is going,
/// and C has none: run its type's `tp_dealloc`, and keep the instance and
/// its struct together for the type's next one ([`unparked`]). `Err` gives
/// back an instance that dies as any other does.
pub(crate) fn park_dead(p: *mut PyObject, inst: Rc<PyInstance>) -> Result<(), Rc<PyInstance>> {
    use crate::types::tyflag;
    const KIND: usize = tyflag::INLINE
        | tyflag::CONTAINER
        | tyflag::VALUE_BASE_KNOWN
        | tyflag::VALUE_BASE
        | tyflag::CONTAINER_BASE_KNOWN
        | tyflag::CONTAINER_BASE;
    const PLAIN: usize = tyflag::INLINE | tyflag::VALUE_BASE_KNOWN | tyflag::CONTAINER_BASE_KNOWN;
    if !inst.c_body.is_struct() {
        return Err(inst);
    }
    const KNOWN: usize = tyflag::VALUE_BASE_KNOWN | tyflag::CONTAINER_BASE_KNOWN;
    let ty = unsafe { (*p).ob_type };
    let mut kind = crate::types::known_flags(ty) & KIND;
    if kind & KNOWN != KNOWN {
        // (A type whose instances C makes and drops by itself hasn't been
        // asked about yet.)
        crate::types::has_native_value_base(ty);
        crate::types::has_container_base(ty, &inst.class.borrow());
        kind = crate::types::known_flags(ty) & KIND;
    }
    // (A number's value goes as an attribute does.)
    if kind & !tyflag::VALUE_BASE != PLAIN {
        return Err(inst);
    }
    let pre = unsafe { &*crate::mirror::prefix_of(p) };
    if fixed_size(ty).is_none_or(|n| pre.body_size != n)
        || !pre.link.is_null()
        || !matches!(pre.obj, Object::None)
        || crate::mirror::body_trace_enabled()
        || tls_dead()
        || !weavepy_vm::park::pair_may_park(&inst)
    {
        return Err(inst);
    }
    crate::containers::invalidate_borrowed_cache(p);
    crate::argparse::drop_tethered(p);
    if !unsafe { run_dealloc(p) } {
        // The extension keeps the struct, which the instance gives up.
        inst.c_body.set(0);
        release_what_it_held();
        return Err(inst);
    }
    let parked = park_pair(p, inst);
    release_what_it_held();
    parked
}

/// What a `tp_dealloc` let go of goes with the object, unless a call into C is
/// under way, which may have borrowed it.
#[inline]
fn release_what_it_held() {
    if !weavepy_vm::vm_singletons::cext_call_active() {
        crate::interp::release_drops();
    }
}

/// The end of [`park_dead`], with `p`'s `tp_dealloc` run.
fn park_pair(p: *mut PyObject, inst: Rc<PyInstance>) -> Result<(), Rc<PyInstance>> {
    match weavepy_vm::park::park_pair(inst) {
        Ok(()) => {
            unsafe { (*p).ob_refcnt = 0 };
            Ok(())
        }
        Err(inst) => {
            if weavepy_vm::sync::Rc::strong_count(&inst) > 1 {
                // Its own `tp_dealloc` gave it away: whatever has it now has
                // an instance whose struct is spent, but not freed.
                std::mem::forget(inst);
                return Ok(());
            }
            inst.c_body.set(0);
            unsafe { crate::mirror::free_instance_body(p) };
            Err(inst)
        }
    }
}

/// A dead instance of `ty`, whose class is `cls`, with its struct
/// ([`park_dead`]), both as new: the struct's pointer, with one reference.
#[inline]
fn unparked(
    ty: *mut PyTypeObject,
    cls: &Rc<weavepy_vm::types::TypeObject>,
) -> Option<*mut PyObject> {
    let size = fixed_size(ty)?;
    let inst = weavepy_vm::park::take_pair(cls)?;
    let p = inst.c_body.get() as *mut PyObject;
    unsafe {
        let pre = crate::mirror::prefix_of(p);
        if (*pre).body_size != size {
            // (The type's size has changed.)
            inst.c_body.set(0);
            crate::mirror::free_instance_body(p);
            return None;
        }
        std::ptr::write_bytes(p.cast::<u8>(), 0, size);
        (*p).ob_refcnt = 1;
        (*p).ob_type = ty;
        let traced = crate::gc_bridge::tracked_when_made(ty);
        if !traced && defers_tracking(ty) {
            inst.defer_tracking();
        }
        let inst = Object::Instance(inst);
        if traced {
            weavepy_vm::gc_trace::track(&inst);
        }
        (*pre).renew(inst);
    }
    Some(p)
}

/// Whether an instance of `ty` is tracked by the cycle collector from the
/// first attribute it holds that could close a cycle: a class made in Python
/// over an extension's type that the collector knows nothing of. (Its
/// `tp_alloc` made the instance, and its own code tracks nothing.)
#[inline]
fn defers_tracking(ty: *mut PyTypeObject) -> bool {
    crate::types::known_flags(ty) & crate::types::tyflag::HEAP != 0
        && unsafe { (*ty).tp_traverse }.is_null()
}

/// Free the struct of a parked instance whose class is going.
fn free_parked_body(body: usize) {
    unsafe { crate::mirror::free_instance_body(body as *mut PyObject) };
}

/// Run the extension type's custom `tp_dealloc` (with the freelist
/// neutralisation + consent protocol) and release the body's storage.
/// Shared by [`free_instance_body_hook`] (instance collected, no C refs)
/// and [`release_c_ownership`]'s orphan arm (last C ref died *after* the
/// instance was collected — RFC 0075 WS9).
///
/// # Safety
/// `p` must be a faithful instance body with no remaining C references.
unsafe fn dealloc_and_free_body(p: *mut PyObject) {
    // Thread teardown: the guards below are TLS and already destroyed
    // (this drop is running from another TLS value's destructor — a
    // thread-exit `run_dtors` draining a parked drop queue). Running an
    // extension `tp_dealloc` here would re-enter the dying VM; leak the
    // body instead (CPython guarantees no finalization at exit either).
    if tls_dead() {
        return;
    }
    let _ = BODY_FREE_IN_FLIGHT.try_with(|s| s.borrow_mut().push(p as usize));
    // The block is released before this scope ends, so the guard entry is
    // popped via a drop guard rather than after the free (the free itself
    // can re-enter through the dealloc's decref chains).
    struct Unmark(usize);
    impl Drop for Unmark {
        fn drop(&mut self) {
            let _ = BODY_FREE_IN_FLIGHT.try_with(|s| {
                let mut v = s.borrow_mut();
                if let Some(i) = v.iter().rposition(|&b| b == self.0) {
                    v.remove(i);
                }
            });
        }
    }
    let _unmark = Unmark(p as usize);
    unsafe {
        if run_dealloc(p) {
            crate::mirror::free_instance_body(p);
        }
    }
}

/// The objects whose `tp_finalize` has run and that aren't gone, which
/// CPython notes in the head of an object that its collector tracks; and
/// whether the finalizer gave the object to someone, whose reference is yet
/// to go.
static FINALIZED: GilMutex<Vec<(usize, bool)>> = GilMutex::new(Vec::new());

/// Whether `p`'s `tp_finalize` has run.
pub(crate) fn is_finalized(p: *mut PyObject) -> bool {
    FINALIZED
        .lock()
        .is_ok_and(|g| g.iter().any(|&(q, _)| q == p as usize))
}

/// `p`'s `tp_dealloc` has run, and what is noted of it goes, unless the
/// object is someone's again.
pub(crate) fn forget_finalized(p: *mut PyObject) {
    if let Ok(mut g) = FINALIZED.lock() {
        g.retain(|&(q, risen)| q != p as usize || risen);
    }
}

/// Run the `tp_finalize` of `p`'s type, unless it has run.
///
/// # Safety
/// `p` must be a live object.
pub(crate) unsafe fn finalize(p: *mut PyObject) {
    if p.is_null() {
        return;
    }
    let ty = unsafe { (*p).ob_type };
    let call = unsafe { (*ty).tp_finalize };
    if call.is_null() || is_finalized(p) {
        return;
    }
    // (A class made in Python has its own `__del__` in that slot, which the
    // VM runs.)
    if unsafe { crate::types::bridge_ref(ty) }.is_some_and(|cls| cls.lookup("__del__").is_some()) {
        return;
    }
    if let Ok(mut g) = FINALIZED.lock() {
        g.push((p as usize, false));
    }
    // SAFETY: the slot holds a `destructor`.
    let call: crate::layout::destructor = unsafe { std::mem::transmute(call) };
    unsafe { call(p) };
}

/// [`finalize`] for `p`, whose last reference is gone: false if it has one
/// again.
///
/// # Safety
/// `p` must be an object whose `tp_dealloc` runs, or is about to.
pub(crate) unsafe fn finalize_dying(p: *mut PyObject) -> bool {
    if unsafe { (*(*p).ob_type).tp_finalize }.is_null() {
        return true;
    }
    let risen = unsafe {
        (*p).ob_refcnt = 1;
        finalize(p);
        (*p).ob_refcnt -= 1;
        (*p).ob_refcnt != 0
    };
    if let Ok(mut g) = FINALIZED.lock() {
        for (q, noted) in g.iter_mut() {
            if *q == p as usize {
                *noted = risen;
            }
        }
    }
    !risen
}

/// Call the `tp_dealloc` of the instance body `p`'s type, if it has one of
/// its own: whether the body is for the caller to free.
///
/// # Safety
/// As [`dealloc_and_free_body`]'s.
unsafe fn run_dealloc(p: *mut PyObject) -> bool {
    unsafe {
        let ty = (*p).ob_type;
        if !ty.is_null() {
            // CPython's `subtype_dealloc` semantics: a Python-defined
            // subclass of an extension type carries the *default* dealloc
            // on its own synthesised `PyTypeObject`, but its instances
            // still own C struct fields at the base's offsets (a pandas
            // `_iLocIndexer(NDFrameIndexerBase)` stores `self->obj` /
            // `self->_name` through Cython's `__init__`). Walk `tp_base`
            // to the first genuine extension `tp_dealloc` — exactly the
            // `while (basedealloc == subtype_dealloc) base = base->tp_base`
            // loop in `Objects/typeobject.c` — so those fields are
            // released when the instance dies rather than leaking their
            // referents until the next cyclic collection (RFC 0047: the
            // leaked `self->obj` pinned the intermediate DataFrame whose
            // weakref pandas' `_check_setitem_copy` needs cleared).
            let default_dealloc: unsafe extern "C" fn(*mut PyObject) =
                crate::object::_PyWeavePy_Dealloc;
            let mut dealloc_ty = ty;
            let mut chosen: Option<unsafe extern "C" fn(*mut PyObject)> = None;
            while !dealloc_ty.is_null() {
                match (*dealloc_ty).tp_dealloc {
                    Some(d) if d as usize != default_dealloc as usize => {
                        chosen = Some(d);
                        break;
                    }
                    Some(_) => dealloc_ty = (*dealloc_ty).tp_base,
                    None => break,
                }
            }
            if !(*ty).tp_finalize.is_null() {
                // (The default one runs the finalizer first.)
                if !std::ptr::eq(dealloc_ty, ty) || chosen.is_none() {
                    let _cext_guard = weavepy_vm::vm_singletons::enter_cext_call();
                    if !finalize_dying(p) {
                        return false;
                    }
                }
            }
            {
                if let Some(dealloc) = chosen {
                    // RFC 0045 (wave 5): neutralise a Cython `@cython.freelist`
                    // dealloc for the duration of this call. A `@cython.freelist`
                    // `cdef class` — pandas' `BlockManager`, `Block`,
                    // `BlockPlacement`, … — ends its `tp_dealloc` with
                    //
                    //   if (freecount < N & Py_TYPE(o)->tp_basicsize == sizeof)
                    //       freelist[freecount++] = o;      // stash raw pointer
                    //   else
                    //       Py_TYPE(o)->tp_free(o);         // release
                    //
                    // (verified by disassembling the pandas 2.3 wheel: the stash
                    // is gated *only* on `freecount < N` and the exact
                    // `tp_basicsize` — the `!HasFeature(IS_ABSTRACT | HEAPTYPE)`
                    // guard some Cython versions add is absent here, so flag
                    // manipulation does not divert it).
                    //
                    // The stash keeps a **raw** pointer to `o` past refcount
                    // zero, but WeavePy is about to `free_instance_body(p)` —
                    // returning that block to the allocator. The dangling
                    // freelist entry is then handed back by a later `tp_new`
                    // (`o = freelist[--freecount]; memset(o,…); PyObject_INIT`)
                    // *after* the block has been re-minted as an unrelated
                    // object, aliasing e.g. a `slice` onto a `BlockManager`
                    // (`'slice' object is not iterable`) or an `ndarray` onto an
                    // `IndexEngine` (`'ndarray' has no attribute 'is_unique'`).
                    // Faithful instance bodies are owned by the VM instance, not
                    // a C freelist.
                    //
                    // Perturbing `tp_basicsize` for the duration of the call
                    // fails the `tp_basicsize == sizeof` term, so the dealloc
                    // takes the `tp_free(o)` branch instead. Readied types wire
                    // `tp_free = PyObject_Free`, which *absorbs* the free of a
                    // body (`crate::memory::PyObject_Free`) because `ob_type`
                    // is untouched — the body is still recognised as an instance
                    // body. No entry is stashed, so `freecount` stays 0 and the
                    // matching `tp_new` reuse branch (`freecount > 0`) never
                    // fires either: every instance is minted afresh through
                    // `tp_alloc` (`PyType_GenericAlloc`), exactly as WeavePy's
                    // ownership model requires. `tp_basicsize` is restored
                    // immediately (before `free_instance_body` and before any
                    // subsequent allocation reads it).
                    let orig_basicsize = (*ty).tp_basicsize;
                    (*ty).tp_basicsize = orig_basicsize.wrapping_add(8);
                    // A `tp_dealloc` is extension code: its decref chains can
                    // re-enter the VM, and any bytecode that runs beneath it
                    // must see a live C frame (RFC 0047 — the borrowed-pointer
                    // window that defers parked C drops).
                    let _cext_guard = weavepy_vm::vm_singletons::enter_cext_call();
                    // Consent protocol: the dealloc must reach a `tp_free`
                    // (absorbed by `PyObject_Free`/`PyObject_GC_Del`, which
                    // flip this flag) for WeavePy to release the storage.
                    // A dealloc that *stashes* the raw pointer instead —
                    // mypyc's per-class freelist gates only on "slot empty",
                    // so the Cython `tp_basicsize` perturbation above cannot
                    // divert it — keeps the pointer live past this call, and
                    // freeing the block would hand the next reuse recycled
                    // garbage (charset-normalizer's `coherence_ratio_env`).
                    let saved_consent = BODY_FREE_CONSENT
                        .try_with(|c| c.replace((p as usize, false)))
                        .unwrap_or((0, false));
                    dealloc(p);
                    let consented = BODY_FREE_CONSENT
                        .try_with(|c| c.replace(saved_consent))
                        .map(|prev| prev.1)
                        .unwrap_or(false);
                    drop(_cext_guard);
                    (*ty).tp_basicsize = orig_basicsize;
                    if !consented {
                        // Disown the block: the extension holds a raw
                        // pointer to it (freelist stash), so the storage —
                        // prefix, body, and aux — leaks by design. Bounded:
                        // each such freelist caches at most a few instances.
                        if crate::mirror::body_trace_enabled() {
                            eprintln!("[ORPHAN] body=0x{:x} stashed by tp_dealloc", p as usize);
                        }
                        return false;
                    }
                }
            }
            if !(*ty).tp_finalize.is_null() {
                forget_finalized(p);
            }
        }
    }
    true
}

/// The instance `obj`, which has a struct, has another class now: its type is
/// that one's, as `Py_TYPE` and what the bridge keeps by the type read it.
pub(crate) fn class_changed(obj: &Object) {
    let Object::Instance(inst) = obj else {
        return;
    };
    let p = inst.c_body.get() as *mut PyObject;
    let ty = crate::types::type_for_object(obj);
    let old = unsafe { (*p).ob_type };
    let shape = |ty| {
        use crate::types::{known_flags, tyflag};
        known_flags(ty) & (tyflag::INLINE | tyflag::CONTAINER)
    };
    if ty.is_null() || ty == old || shape(ty) != shape(old) {
        return;
    }
    unsafe { (*p).ob_type = ty };
    // (A struct with a body of its own holds a reference to its type.)
    if shape(ty) & crate::types::tyflag::INLINE != 0 {
        unsafe {
            crate::object::Py_IncRef(ty.cast());
            crate::object::Py_DecRef(old.cast());
        }
    }
}
