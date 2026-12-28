//! Cycle-collector bridge for C extension types (RFC 0044, WS4).
//!
//! WeavePy's tracing collector already walks an instance's `__dict__`
//! and `__slots__`, so a stock GC type that parks its children there is
//! *already* collectable. The gap this module closes is the other kind
//! of edge: a `Py_TPFLAGS_HAVE_GC` type that stores child references in
//! **C-managed memory** — a side table, a malloc'd struct, anything the
//! VM cannot see. CPython surfaces those edges through the type's
//! `tp_traverse` (enumerate children) and `tp_clear` (drop them to break
//! a cycle) slots.
//!
//! We register one [`traverse`](weavepy_vm::gc_trace::register_traverse)
//! and one [`clear`](weavepy_vm::gc_trace::register_clear) callback with
//! the VM. They fire for any `Object::Instance` whose class is bridged
//! from a C `PyTypeObject` (static, `PyType_FromSpec`, or readied via
//! `PyType_Ready`) that carries the corresponding slot, marshal the
//! instance back into a borrowed `PyObject *`, and invoke the C slot:
//!
//!   * `tp_traverse(self, visit, arg)` — we hand it a [`gc_visit`]
//!     trampoline that turns each reported child `PyObject *` back into
//!     an [`Object`] and forwards it to the collector's visitor.
//!   * `tp_clear(self)` — called during the collector's clear phase so
//!     the extension drops the references it owns.
//!
//! The slot pointers live at fixed offsets (184 / 192) inside the
//! faithful 416-byte `PyTypeObject` prefix, so reading them is sound for
//! every bridged type pointer regardless of how the type was created.

use std::os::raw::{c_int, c_void};

use weavepy_vm::gc_trace::{CChild, CHooks};
use weavepy_vm::object::{DictViewKind, Object, PyDictView};
use weavepy_vm::sync::Rc;

use crate::object::{PyObject, PySsizeT};
use crate::types::PyTypeObject;

/// `int (*visitproc)(PyObject *object, void *arg)`.
type VisitProc = unsafe extern "C" fn(*mut PyObject, *mut c_void) -> c_int;
/// `int (*traverseproc)(PyObject *self, visitproc visit, void *arg)`.
type TraverseProc = unsafe extern "C" fn(*mut PyObject, VisitProc, *mut c_void) -> c_int;
/// `int (*inquiry)(PyObject *self)` — the shape of `tp_clear`.
type InquiryProc = unsafe extern "C" fn(*mut PyObject) -> c_int;

/// The live `PyTypeObject *` backing `obj`, if `obj` is an instance of a
/// C-bridged type. (`None` for built-in scalars and pure-Python
/// classes, which never appear as `Object::Instance` over a C type.)
fn instance_type_ptr(obj: &Object) -> Option<*mut PyTypeObject> {
    match obj {
        // An instance that never crossed into C (no box, no inline body)
        // has no C-held edges for `tp_traverse`/`tp_clear` to report or
        // drop: the VM traverses its own fields. This keeps the bridge —
        // a mint, a C call and a free per node — off every collection
        // that visits a native exception instance.
        Object::Instance(i) if i.c_body.get() != 0 => crate::types::type_ptr_for_class(&i.cls()),
        _ => None,
    }
}

/// The `tp_traverse` of `dict` and the other containers, which the slot of an
/// extension's type that derives from one calls after its own part: the
/// collector finds the items of the VM's own value by itself.
pub(crate) unsafe extern "C" fn container_traverse(
    _slf: *mut PyObject,
    _visit: VisitProc,
    _arg: *mut c_void,
) -> c_int {
    0
}

/// The `tp_clear` that goes with [`container_traverse`].
pub(crate) unsafe extern "C" fn container_clear(_slf: *mut PyObject) -> c_int {
    0
}

/// Whether `slot`, a `tp_traverse` or `tp_clear`, needn't be called: there is
/// none, or it's one of the two above.
#[inline]
fn says_nothing(slot: *mut c_void) -> bool {
    slot.is_null()
        || std::ptr::eq(slot, container_traverse as *mut c_void)
        || std::ptr::eq(slot, container_clear as *mut c_void)
}

/// Trampoline handed to `tp_traverse`. `arg` is a thin pointer to the
/// collector's `&mut dyn FnMut(&Object)` visitor (see [`traverse`]).
unsafe extern "C" fn gc_visit(child: *mut PyObject, arg: *mut c_void) -> c_int {
    if child.is_null() || arg.is_null() {
        return 0;
    }
    // `arg` points at the `&mut dyn FnMut(&Object)` parked on
    // `traverse`'s stack; reborrow it and forward the child.
    let visit = unsafe { &mut *(arg as *mut &mut dyn FnMut(&Object)) };
    let obj = unsafe { crate::object::clone_object(child) };
    (*visit)(&obj);
    0
}

/// VM traverse callback: invoke the C `tp_traverse` so children held in
/// C-managed memory are reported to the collector.
fn traverse(obj: &Object, visit: &mut dyn FnMut(&Object)) {
    let Some(ty) = instance_type_ptr(obj) else {
        return;
    };
    let slot = unsafe { (*ty).tp_traverse };
    if says_nothing(slot) {
        return;
    }
    let func: TraverseProc = unsafe { std::mem::transmute::<*mut c_void, TraverseProc>(slot) };

    // Borrow the instance into C as its declared type via a *fresh*,
    // uncached box (RFC 0046, wave 4): traverse must not touch the refcount
    // of the cached identity box that a C-held cycle edge points at, or the
    // subsequent `tp_clear` cascade that runs the extension `tp_dealloc`
    // would be throttled (see [`crate::object::into_owned_with_type_uncached`]).
    // The fresh box shares the same underlying `Object`, so an attribute read
    // inside `tp_traverse` (e.g. to locate this node's side-table slot) still
    // sees the genuine instance dict.
    let self_box = crate::object::into_owned_with_type_uncached(obj.clone(), ty);

    // Park the (fat) visitor behind a thin pointer we can smuggle through
    // the C `void *arg`.
    let mut visit_ref: &mut dyn FnMut(&Object) = visit;
    let arg = &mut visit_ref as *mut &mut dyn FnMut(&Object) as *mut c_void;

    crate::interp::ensure_active(|| unsafe {
        func(self_box, gc_visit, arg);
    });
    unsafe { crate::object::Py_DecRef(self_box) };
}

/// VM clear callback: invoke the C `tp_clear` so the extension drops the
/// child references it owns, breaking cycles routed through C memory.
fn clear(obj: &Object) {
    let Some(func) = clear_slot(obj) else {
        return;
    };
    let func: InquiryProc = unsafe { std::mem::transmute::<*mut c_void, InquiryProc>(func) };
    let lent = crate::instance::Lent::new(obj);
    crate::interp::ensure_active(|| unsafe {
        func(lent.ptr());
    });
}

/// The `tp_clear` of the instance `obj`, if C has a struct for it.
fn clear_slot(obj: &Object) -> Option<*mut c_void> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    let p = inst.c_body.get() as *mut PyObject;
    if p.is_null() {
        return None;
    }
    unsafe { slot_in_line((*p).ob_type, |ty| ty.tp_clear) }
}

/// True when `obj` is an instance whose C type carries a `tp_traverse`.
fn has_traverse(obj: &Object) -> bool {
    instance_type_ptr(obj).is_some_and(|ty| !says_nothing(unsafe { (*ty).tp_traverse }))
}

/// True when `obj` is an instance whose C type carries a `tp_clear`.
fn has_clear(obj: &Object) -> bool {
    clear_slot(obj).is_some()
}

/// Register the traverse/clear bridges with the VM collector. Called
/// once from [`crate::interp::ensure_initialised`], before any extension
/// code (hence any C GC type) can run.
pub fn install() {
    // (Both match instances only; see `instance_type_ptr`.)
    let kind = weavepy_vm::gc_trace::hook_kind::INSTANCE;
    weavepy_vm::gc_trace::register_traverse_for(kind, has_traverse, traverse);
    weavepy_vm::gc_trace::register_clear_for(kind, has_clear, clear);
    weavepy_vm::gc_trace::register_c_hooks(CHooks {
        scope: |body| {
            crate::interp::ensure_active(|| {
                crate::abstract_::class_reads::let_go();
                body();
            });
        },
        instance: |inst, visit| unsafe { instance_edges(inst, visit) },
        children: |p, visit| unsafe { struct_edges(p as *mut PyObject, visit) },
        refs: |p| unsafe { references(p as *mut PyObject) },
    });
}

// ====================================================================
// What the collector counts
//
// An object that C has is held by two counts: the VM's, and `ob_refcnt` in
// its struct. While that isn't zero, the struct has one of the VM's
// references for all of C's. So an instance has as many references as the
// two say together, less that one; and any other struct (a list's, a
// tuple's, a function's) is a node of its own, which refers to its value.
// What isn't known of leaves an object with a reference too many, never one
// too few: it is kept.
// ====================================================================

/// The visitor of [`CHooks`].
type Edges<'a> = &'a mut dyn FnMut(CChild<'_>);

/// How many references there are to the struct `p`.
///
/// # Safety
/// `p` must be live.
unsafe fn references(p: *mut PyObject) -> usize {
    let n = unsafe { (*p).ob_refcnt };
    if crate::object::is_immortal_refcnt(n) {
        1 << 20
    } else {
        n.max(0) as usize
    }
}

/// Visit the object `p`, which C has a reference to. (Not a class, which the
/// VM's side visits by its instances, nor an extension's own object, whose
/// memory only the extension knows.)
///
/// # Safety
/// `p` must be null or live.
unsafe fn visit_struct(p: *mut PyObject, visit: Edges<'_>) {
    use crate::types::tyflag;
    if !crate::object::is_weavepy_owned(p)
        || crate::object::is_immortal_refcnt(unsafe { (*p).ob_refcnt })
    {
        return;
    }
    let ty = unsafe { (*p).ob_type };
    let flags = crate::types::known_flags(ty);
    if flags & tyflag::FAITHFUL != 0 {
        if !crate::mirror::is_leaf_type(ty) {
            visit(CChild::C(p as usize));
        }
    } else if flags & (tyflag::INLINE | tyflag::CONTAINER) != 0 {
        let pre = unsafe { &*crate::mirror::prefix_of(p) };
        if pre.magic == crate::mirror::MIRROR_MAGIC && matches!(pre.obj, Object::Instance(_)) {
            visit(CChild::Vm(&pre.obj));
        }
    } else if unsafe {
        flags & tyflag::HEAP != 0
            || !(std::ptr::eq(ty, crate::types::PyGetSetDescr_Type.as_ptr())
                || crate::capsule::is_capsule(p)
                || crate::mirror::is_mirror(p))
    } {
        // (An iterator, a function, or a cell has a box too.)
        let value = unsafe { &(*p.cast::<crate::object::PyObjectBox>()).payload.obj };
        match value {
            Object::Instance(inst) if inst.c_body.get() == p as usize => {
                visit(CChild::Vm(value));
            }
            Object::None | Object::Type(_) => {}
            _ => visit(CChild::C(p as usize)),
        }
    }
}

/// Visit what the struct `p`, one that [`visit_struct`] gave as C's, refers
/// to.
///
/// # Safety
/// `p` must be live.
unsafe fn struct_edges(p: *mut PyObject, visit: Edges<'_>) {
    use crate::types::tyflag;
    let ty = unsafe { (*p).ob_type };
    if crate::types::known_flags(ty) & tyflag::FAITHFUL == 0 {
        let bx = unsafe { &*p.cast::<crate::object::PyObjectBox>() };
        visit(CChild::Vm(&bx.payload.obj));
        return;
    }
    let pre = unsafe { &*crate::mirror::prefix_of(p) };
    if !matches!(pre.obj, Object::None) {
        visit(CChild::Vm(&pre.obj));
    }
    unsafe { visit_slots(p, ty, visit) };
    if std::ptr::eq(ty, crate::types::PyDict_Type.as_ptr()) {
        visit_kept(p, visit);
    } else if std::ptr::eq(ty, crate::types::PyTuple_Type.as_ptr()) {
        // (What a tuple's items were when the VM's was made of them: a
        // reference more to each.)
        let n =
            unsafe { crate::mirror::link_size(pre.link) } / std::mem::size_of::<*mut PyObject>();
        for i in 0..n {
            let item = unsafe { *pre.link.cast::<*mut PyObject>().add(i) };
            unsafe { visit_struct(item, visit) };
        }
    } else if std::ptr::eq(ty, crate::types::PyMethod_Type.as_ptr()) {
        let method = unsafe { &*p.cast::<crate::layout::PyMethodObject>() };
        unsafe {
            visit_struct(method.im_func, visit);
            visit_struct(method.im_self, visit);
        }
    }
}

/// Visit what the dictionary `p` keeps for C, over what the VM's holds.
fn visit_kept(p: *mut PyObject, visit: Edges<'_>) {
    crate::dictbox::each_kept(p, &mut |item, of| {
        unsafe { visit_struct(item, visit) };
        if !crate::dictbox::is_plain(of) {
            visit(CChild::Vm(of));
        }
    });
}

/// Visit the items that the list or tuple `p` has for C, `ty` being its type
/// (nothing for any other object).
///
/// # Safety
/// `p` must be live.
unsafe fn visit_slots(p: *mut PyObject, ty: *mut PyTypeObject, visit: Edges<'_>) {
    use crate::layout::tpflags;
    let flags = unsafe { (*ty).tp_flags };
    let slots = if flags & tpflags::LIST_SUBCLASS != 0 {
        let list = unsafe { &*p.cast::<crate::layout::PyListObject>() };
        if list.ob_item.is_null() {
            return;
        }
        let n = list.ob_base.ob_size.max(0) as usize;
        unsafe { std::slice::from_raw_parts(list.ob_item, n) }
    } else if flags & tpflags::TUPLE_SUBCLASS != 0 {
        unsafe { crate::bare::pointers(p) }
    } else {
        return;
    };
    for &item in slots {
        unsafe { visit_struct(item, visit) };
    }
}

/// [`CHooks::instance`].
///
/// # Safety
/// The instance must be live, with a struct.
unsafe fn instance_edges(inst: &weavepy_vm::types::PyInstance, visit: Edges<'_>) -> usize {
    let p = inst.c_body.get() as *mut PyObject;
    let ty = unsafe { (*p).ob_type };
    let value = if unsafe { crate::mirror::is_instance_body(p) } {
        unsafe { &(*crate::mirror::prefix_of(p)).obj }
    } else {
        unsafe { &(*p.cast::<crate::object::PyObjectBox>()).payload.obj }
    };
    let pinned = usize::from(matches!(value, Object::Instance(_)));
    let extra = unsafe { references(p) }.saturating_sub(pinned);
    if crate::types::known_flags(ty) & crate::types::tyflag::CONTAINER != 0 {
        unsafe { visit_slots(p, ty, visit) };
    }
    if unsafe { (*ty).tp_flags } & crate::layout::tpflags::DICT_SUBCLASS != 0 {
        visit_kept(p, visit);
    }
    if let Some(func) = unsafe { slot_in_line(ty, |ty| ty.tp_traverse) } {
        let func: TraverseProc = unsafe { std::mem::transmute::<*mut c_void, TraverseProc>(func) };
        // (With a reference for the call: a type may read its attributes.)
        let live = unsafe { (*p).ob_refcnt };
        if live <= 0 {
            unsafe { (*p).ob_refcnt = 1 };
        }
        let mut visit = visit;
        let arg = std::ptr::from_mut::<Edges<'_>>(&mut visit).cast::<c_void>();
        unsafe { func(p, visit_edge, arg) };
        if live <= 0 {
            unsafe { (*p).ob_refcnt = live };
        }
    }
    extra
}

/// What `tp_traverse` is given: `arg` is the address of an [`Edges`].
unsafe extern "C" fn visit_edge(child: *mut PyObject, arg: *mut c_void) -> c_int {
    let visit = unsafe { &mut *arg.cast::<Edges<'_>>() };
    unsafe { visit_struct(child, visit) };
    0
}

/// The slot of `ty` or, for a class that has none, of the nearest base that
/// does: a class made in Python over an extension's has the fields of both.
///
/// # Safety
/// `ty` must be a live type.
unsafe fn slot_in_line(
    ty: *mut PyTypeObject,
    slot: impl Fn(&PyTypeObject) -> *mut c_void,
) -> Option<*mut c_void> {
    let mut at = ty;
    while let Some(ty) = unsafe { at.as_ref() } {
        let found = slot(ty);
        if !says_nothing(found) {
            return Some(found);
        }
        at = ty.tp_base;
    }
    None
}

/// Whether an instance of `ty` is tracked from its allocation, as CPython's
/// `PyType_GenericAlloc` has it: what an extension's struct refers to only
/// its `tp_traverse` tells. (An exception is found when it's met.)
#[inline]
pub(crate) fn tracked_when_made(ty: *mut PyTypeObject) -> bool {
    use crate::types::{known_flags, note_type_flag, tyflag};
    const KNOWN: usize = tyflag::TRAVERSE_KNOWN;
    let flags = known_flags(ty);
    if flags & KNOWN != 0 {
        return flags & tyflag::TRAVERSE != 0;
    }
    // (The class that has it says so in its flags. One made in Python over
    // it need not.)
    let traverse = |ty: &PyTypeObject| {
        if ty.tp_flags & u64::from(crate::types::PY_TPFLAGS_HAVE_GC) != 0 {
            ty.tp_traverse
        } else {
            std::ptr::null_mut()
        }
    };
    let traces = unsafe { slot_in_line(ty, traverse) }
        .is_some_and(|slot| !crate::errors::is_exception_traverse(slot));
    if traces {
        note_type_flag(ty, tyflag::TRAVERSE);
    }
    note_type_flag(ty, KNOWN);
    traces
}

// ====================================================================
// GC allocation + tracking C-API (RFC 0044, WS4)
//
// A `Py_TPFLAGS_HAVE_GC` extension type allocates its instances through
// `PyObject_GC_New` / `_PyObject_GC_New` (never the plain object
// allocator), then enrols them with the collector via
// `PyObject_GC_Track` once their fields are initialised, and finally
// frees them with `PyObject_GC_Del` from `tp_dealloc`. We back the whole
// family by the existing `PyType_GenericAlloc` storage model and the VM
// collector's `track` / `untrack` registry.
// ====================================================================

/// `_PyObject_GC_New(tp)` — allocate a GC-tracked-capable instance.
///
/// Allocation only: like CPython, the caller is responsible for the
/// follow-up `PyObject_GC_Track`. The storage and header are identical
/// to [`PyType_GenericAlloc`](crate::genericalloc::PyType_GenericAlloc),
/// so a readied type's instance is seeded with a real `Object::Instance`
/// payload.
///
/// # Safety
/// `tp` must be a valid `PyTypeObject *` (typically a static GC type
/// finalised through `PyType_Ready`).
#[no_mangle]
pub unsafe extern "C" fn _PyObject_GC_New(tp: *mut PyTypeObject) -> *mut PyObject {
    if dict_view_kind(tp).is_some() {
        // (Its value comes when it's tracked, see `finish_dict_view`.)
        return crate::object::into_owned_with_type(Object::None, tp);
    }
    unsafe { crate::genericalloc::PyType_GenericAlloc(tp, 0) }
}

/// `_PyObject_GC_NewVar(tp, nitems)` — variable-size GC allocation.
///
/// # Safety
/// Same contract as [`_PyObject_GC_New`].
#[no_mangle]
pub unsafe extern "C" fn _PyObject_GC_NewVar(
    tp: *mut PyTypeObject,
    nitems: PySsizeT,
) -> *mut PyObject {
    unsafe { crate::genericalloc::PyType_GenericAlloc(tp, nitems) }
}

/// `PyObject_GC_Track(op)` — start tracking `op` with the cycle
/// collector. Enrolling the bridged `Object::Instance` makes a cycle
/// routed through this object collectable, including edges that only its
/// `tp_traverse` can surface.
///
/// # Safety
/// `op` must be a live object pointer previously produced by the GC
/// allocator (or any WeavePy box / mirror).
#[no_mangle]
pub unsafe extern "C" fn PyObject_GC_Track(op: *mut c_void) {
    if op.is_null() {
        return;
    }
    // A *foreign* pointer is never enrolled in WeavePy's cycle tracker (only
    // `Object::Instance` is), and `clone_object` on a foreign pointer takes an
    // owning reference (incref, then decref on drop). When a foreign type's
    // `tp_dealloc` calls this at refcount 0, that transient toggle re-enters
    // `free_box` → `tp_dealloc` (infinite recursion, seen in pandas' Cython
    // `IndexEngine` dealloc). Skip foreign pointers entirely.
    if let Some(pre) = unsafe { crate::object::inline_prefix(op as *mut PyObject) } {
        if let Object::Instance(inst) = &pre.obj {
            // (As a rule it was tracked when it was allocated.)
            if !weavepy_vm::gc_trace::is_held(inst) {
                weavepy_vm::gc_trace::track(&pre.obj);
            }
            return;
        }
        if unsafe { crate::object::is_orphan(op as *mut PyObject) } {
            return;
        }
    } else if !crate::object::is_weavepy_owned(op as *mut PyObject) {
        return;
    }
    if let Some(kind) = dict_view_kind(unsafe { (*op.cast::<PyObject>()).ob_type }) {
        unsafe { finish_dict_view(op.cast(), kind) };
        return;
    }
    let obj = unsafe { crate::object::clone_object(op as *mut PyObject) };
    if matches!(obj, Object::Instance(_)) {
        weavepy_vm::gc_trace::track(&obj);
    }
}

/// The kind of dictionary view that `tp` is the type of.
#[inline]
fn dict_view_kind(tp: *mut PyTypeObject) -> Option<DictViewKind> {
    if std::ptr::eq(tp, crate::types::PyDictItems_Type.as_ptr()) {
        Some(DictViewKind::Items)
    } else if std::ptr::eq(tp, crate::types::PyDictKeys_Type.as_ptr()) {
        Some(DictViewKind::Keys)
    } else if std::ptr::eq(tp, crate::types::PyDictValues_Type.as_ptr()) {
        Some(DictViewKind::Values)
    } else {
        None
    }
}

/// Gives a view that C has made its value. mypyc's `d.items()` is a copy of
/// CPython's `_PyDictView_New`: it allocates an object of the view's type,
/// stores the dictionary in its first field (`dv_dict`) and tracks it.
///
/// # Safety
/// `op` is a live box of ours whose type is a dictionary view's.
unsafe fn finish_dict_view(op: *mut PyObject, kind: DictViewKind) {
    let bx = unsafe { &mut *op.cast::<crate::object::PyObjectBox>() };
    // (The box's first field after the head, which only an exception's uses.)
    let dict = bx.exc.dict;
    if dict.is_null() || !matches!(bx.payload.obj, Object::None) {
        return;
    }
    let of = unsafe { crate::object::clone_object(dict) };
    let (cells, owner) = match &of {
        Object::Dict(d) => (d.clone(), None),
        Object::Instance(inst) => match inst.native.get() {
            Some(Object::Dict(d)) => (d.clone(), Some(of.clone())),
            _ => return,
        },
        _ => return,
    };
    bx.payload.obj = Object::DictView(Rc::new(PyDictView {
        dict: cells,
        kind,
        owner,
    }));
    // (The reference that C gave the view is the value's now.)
    bx.exc.dict = std::ptr::null_mut();
    unsafe { crate::object::Py_DecRef(dict) };
}

/// `PyObject_GC_UnTrack(op)` — stop tracking `op` (the inverse of
/// [`PyObject_GC_Track`]). Idempotent and safe to call on an object that
/// was never tracked, matching CPython's contract for `tp_dealloc`.
///
/// # Safety
/// Same contract as [`PyObject_GC_Track`].
#[no_mangle]
pub unsafe extern "C" fn PyObject_GC_UnTrack(op: *mut c_void) {
    if op.is_null() {
        return;
    }
    // Foreign objects are never tracked (see [`PyObject_GC_Track`]), and
    // `clone_object`-ing one here takes/drops an owning reference — fatal when
    // a foreign `tp_dealloc` calls this at refcount 0 (re-entrant free →
    // infinite recursion). Untracking a foreign pointer is a guaranteed no-op.
    if let Some(pre) = unsafe { crate::object::inline_prefix(op as *mut PyObject) } {
        if matches!(pre.obj, Object::Instance(_)) {
            weavepy_vm::gc_trace::untrack(&pre.obj);
            return;
        }
        // (The `tp_dealloc` of an instance that is gone, or on its way.)
        if pre.inst.as_ref().is_some_and(|w| {
            w.strong_count() == 0 || !weavepy_vm::gc_trace::is_held(unsafe { &*w.as_ptr() })
        }) {
            return;
        }
    } else if !crate::object::is_weavepy_owned(op as *mut PyObject) {
        return;
    }
    let obj = unsafe { crate::object::clone_object(op as *mut PyObject) };
    // (`None`: an instance that is being dropped, whose own drop leaves the
    // collector's sets.)
    if !matches!(obj, Object::None) {
        weavepy_vm::gc_trace::untrack(&obj);
    }
}

/// `PyObject_GC_IsTracked(op)` — 1 if `op` is currently tracked by the
/// cycle collector, else 0 (CPython 3.9+ public API).
///
/// # Safety
/// Same contract as [`PyObject_GC_Track`].
#[no_mangle]
pub unsafe extern "C" fn PyObject_GC_IsTracked(op: *mut c_void) -> c_int {
    if op.is_null() {
        return 0;
    }
    // Foreign objects are never tracked; avoid the owning `clone_object`.
    if !crate::object::is_weavepy_owned(op as *mut PyObject) {
        return 0;
    }
    let p = op as *mut PyObject;
    if std::ptr::eq(unsafe { (*p).ob_type }, crate::types::PyList_Type.as_ptr()) {
        // (What is in it makes no difference, so it isn't looked through. One
        // that C has made is tracked from the start.)
        let obj = unsafe { &(*crate::mirror::prefix_of(p)).obj };
        return c_int::from(
            !matches!(obj, Object::List(_)) || weavepy_vm::gc_trace::is_tracked(obj),
        );
    }
    let obj = unsafe { crate::object::clone_object(p) };
    c_int::from(weavepy_vm::gc_trace::is_tracked(&obj))
}

/// `PyObject_GC_Del(op)` — free a GC object's storage (a GC type's
/// `tp_free`). Untracks defensively, then releases the box/mirror.
///
/// # Safety
/// `op` must be a live object whose refcount has reached zero (exactly
/// how `tp_dealloc` invokes `tp_free`).
#[no_mangle]
pub unsafe extern "C" fn PyObject_GC_Del(op: *mut c_void) {
    if op.is_null() {
        return;
    }
    let p = op as *mut PyObject;
    // RFC 0045 (wave 3): a faithful inline instance body is owned by its
    // native instance. A stock GC-type `tp_dealloc` that ends with
    // `PyObject_GC_Del(self)` is absorbed — the block is reclaimed when
    // the instance is collected, not here.
    if crate::instance::note_body_free_consented(p as usize) {
        return;
    }
    // A *foreign* object's storage is not ours to reclaim, and both
    // `clone_object` (which takes an owning reference) and
    // `_PyWeavePy_Dealloc` (which re-dispatches `tp_dealloc`) would re-enter
    // the very dealloc that called this `tp_free`, recursing until the stack
    // overflows (pandas' Cython `IndexEngine`). `tp_free` on a foreign block
    // is a no-op here (the extension keeps its own storage model).
    // (Asked before its type is read, which may be gone by now.)
    if !crate::object::is_weavepy_owned(p) || unsafe { crate::mirror::is_instance_body(p) } {
        return;
    }
    let obj = unsafe { crate::object::clone_object(p) };
    weavepy_vm::gc_trace::untrack(&obj);
    drop(obj);
    // Release the storage through the canonical box/mirror free path.
    unsafe { crate::object::_PyWeavePy_Dealloc(p) };
}
