//! Binary-ABI side of the foreign-object proxy (RFC 0046, wave 4).
//!
//! [`weavepy_vm::foreign`] defines the opaque [`Object::Foreign`] proxy
//! and a table of operation hooks; this module *implements* those hooks
//! on top of the real C-API (`PyObject_Repr`, `PyObject_Call`,
//! `PyNumber_*`, …) and installs them at interpreter start. It is the
//! counterpart of the capsule / instance-body hooks: the VM stays
//! ignorant of cpyext, and every operation on a foreign `PyObject`
//! (numpy's `ndarray`, a static `PyArray_Descr`, a builtin ufunc)
//! round-trips through here.
//!
//! Each hook mirrors the dunder-shim pattern: marshal VM [`Object`]s to
//! `*mut PyObject` with [`into_owned`], run the C call under an active
//! interpreter context ([`ensure_active`]), then convert the result
//! (and any pending exception) back with [`unwrap`].

use std::ffi::CStr;
use weavepy_vm::shared_value::SharedStr;

use weavepy_compiler::{BinOpKind, CompareKind};
use weavepy_vm::error::{runtime_error, RuntimeError};
use weavepy_vm::foreign::{self, ForeignClass, ForeignHooks};
use weavepy_vm::object::Object;
use weavepy_vm::sync::Rc;

use crate::instance::Lent;
use crate::interp::ensure_active;
use crate::object::PyObject;

/// Wrap a foreign `*mut PyObject` into an [`Object::Foreign`] proxy,
/// caching its `tp_name` and pinning a reference. Called from
/// [`crate::object::clone_object`] for any pointer WeavePy did not mint.
///
/// # Safety
/// `p` must be a live, non-null `PyObject` whose `ob_type->tp_name` is a
/// valid C string (every real type sets it).
pub unsafe fn wrap_foreign(p: *mut PyObject) -> Object {
    let class = unsafe { class_of(p) };
    let tp_name = &class.tp_name;
    if crate::object::freebox_trace_enabled()
        && (tp_name.contains("Engine") || tp_name.contains("Index") || tp_name.contains("ndarray"))
    {
        eprintln!(
            "[FOREIGN-WRAP] p=0x{:x} type={} refcnt={}",
            p as usize,
            tp_name,
            unsafe { (*p).ob_refcnt }
        );
    }
    if foreign::debugging() {
        return Object::Foreign(foreign::wrap(p as usize, class));
    }
    let head = unsafe { &mut *p };
    if !crate::object::is_immortal_refcnt(head.ob_refcnt) {
        head.ob_refcnt += 1;
    }
    Object::Foreign(foreign::adopt(p as usize, class))
}

/// Whether the extension's object `p` is known to lack the attribute `name`
/// (see [`foreign::instances_lack`]), asked with no value made of it.
///
/// # Safety
/// `p` must be a live object of an extension's own.
pub(crate) unsafe fn known_to_lack(p: *mut PyObject, name: &Object) -> bool {
    let ty = unsafe { (*p).ob_type };
    let slot = class_slot(ty as usize);
    let kept = LASTING[slot].load(std::sync::atomic::Ordering::Acquire);
    // SAFETY: a published entry is never freed.
    unsafe { kept.as_ref() }
        .is_some_and(|(of, class)| *of == ty as usize && foreign::instances_lack(class, name))
}

/// [`wrap_foreign`] of a reference that goes with it.
///
/// # Safety
/// As [`wrap_foreign`]'s, `p` a reference of the caller's.
pub(crate) unsafe fn adopt_foreign(p: *mut PyObject) -> Object {
    let class = unsafe { class_of(p) };
    if foreign::debugging() {
        crate::object::soul_inc(p as usize);
    }
    Object::Foreign(foreign::adopt(p as usize, class))
}

/// How many types [`class_of`] remembers.
const CLASSES_KEPT: usize = 256;

/// The place of the type at `ty` among those. (The types of a module are
/// blocks of one size, whose addresses differ in few bits.)
#[inline]
fn class_slot(ty: usize) -> usize {
    ((ty >> 4) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize >> (usize::BITS - 8)
}
const _: () = assert!(CLASSES_KEPT == 1 << 8);

/// The types compiled into extensions whose instances were wrapped first at
/// their place, by their address: read without a lock.
static LASTING: [std::sync::atomic::AtomicPtr<(usize, Rc<ForeignClass>)>; CLASSES_KEPT] =
    [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; CLASSES_KEPT];

/// The other types whose instances were wrapped last, by their address.
static CLASSES: crate::lock::GilMutex<[Option<(usize, Rc<ForeignClass>)>; CLASSES_KEPT]> =
    crate::lock::GilMutex::new([const { None }; CLASSES_KEPT]);

/// The names of `Py_TYPE(p)`: `tp_name` as it stands, which is what CPython
/// uses in error messages, and its last component, which is `__name__`.
#[inline]
unsafe fn class_of(p: *mut PyObject) -> Rc<ForeignClass> {
    let ty = unsafe { (*p).ob_type };
    let slot = class_slot(ty as usize);
    // (A type compiled into an extension: its memory is its own for good.)
    let lasts = !ty.is_null() && unsafe { (*ty).tp_flags } & crate::layout::tpflags::HEAPTYPE == 0;
    if lasts {
        let kept = LASTING[slot].load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: a published entry is never freed.
        if let Some((of, class)) = unsafe { kept.as_ref() } {
            if *of == ty as usize {
                return class.clone();
            }
        }
    }
    unsafe { class_of_other(ty, slot, lasts) }
}

/// [`class_of`] of an object whose type isn't in [`LASTING`].
#[inline(never)]
unsafe fn class_of_other(
    ty: *mut crate::types::PyTypeObject,
    slot: usize,
    lasts: bool,
) -> Rc<ForeignClass> {
    let name = if ty.is_null() || unsafe { (*ty).tp_name }.is_null() {
        c"object"
    } else {
        unsafe { CStr::from_ptr((*ty).tp_name) }
    };
    if let Ok(known) = CLASSES.lock() {
        if let Some((of, class)) = &known[slot] {
            // (Another type's memory can become a heap type's.)
            if *of == ty as usize && class.tp_name.as_bytes() == name.to_bytes() {
                return class.clone();
            }
        }
    }
    let tp_name = SharedStr::from(name.to_string_lossy().as_ref());
    // `type(x).__name__` is the bare tail; CPython's `tp_name`-based error
    // messages keep the full dotted string (see `ForeignClass::tp_name`).
    let type_name = SharedStr::from(tp_name.rsplit('.').next().unwrap_or(&tp_name));
    let class = Rc::new(ForeignClass::new(ty as usize, type_name, tp_name));
    if lasts {
        let entry = Box::into_raw(Box::new((ty as usize, class.clone())));
        // (The first type at a place keeps it, or a program that uses two at
        // one place by turns would leave an entry behind each time.)
        let first = LASTING[slot].compare_exchange(
            std::ptr::null_mut(),
            entry,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        );
        if first.is_ok() {
            return class;
        }
        // SAFETY: made above, and published nowhere.
        drop(unsafe { Box::from_raw(entry) });
    }
    let old = CLASSES
        .lock()
        .ok()
        .and_then(|mut known| known[slot].replace((ty as usize, class.clone())));
    drop(old);
    class
}

/// Run `body` (a call into compiled extension/Cython code) after
/// re-publishing every seeded faithful list's `ob_item` from its prefix
/// `Rc`. This is the VM→C boundary: a Python-side `list.__setitem__` on a
/// C-resident `cdef public list` (pandas' `BlockManager.axes[0] = …`) only
/// updated the prefix `Rc`, but the extension reads the list back through
/// the inlined `PyList_GET_ITEM` macro, which consults the C `ob_item`
/// buffer. Flushing here keeps the two coherent. Gated on an atomic, so a
/// program that never crossed a list into C pays a single relaxed load.
#[inline]
fn c_call<R>(body: impl FnOnce() -> R) -> R {
    // `ensure_active` performs the seeded-list flush at the outermost VM→C
    // transition, so the foreign-hook path needs nothing extra here.
    ensure_active(body)
}

// --- result/error marshalling (mirrors dunder_shim's private helpers) ---

fn pending_or_default() -> RuntimeError {
    if let Some(p) = crate::errors::take_pending() {
        crate::errors::to_runtime_error(p)
    } else {
        runtime_error("foreign object operation failed without setting an exception")
    }
}

/// Convert an owned `*mut PyObject` result into an `Object`, consuming
/// the reference. NULL ⇒ the pending exception.
fn unwrap(raw: *mut PyObject) -> Result<Object, RuntimeError> {
    if raw.is_null() {
        return Err(pending_or_default());
    }
    Ok(unsafe { crate::object::take_object(raw) })
}

fn to_string(raw: *mut PyObject) -> Result<String, RuntimeError> {
    Ok(unwrap(raw)?.to_str())
}

// --- the hooks ---

fn fwd_incref(p: usize) {
    crate::object::soul_inc(p);
    unsafe { crate::object::Py_IncRef(p as *mut PyObject) };
    if weavepy_vm::foreign::soul_trace_enabled() {
        eprintln!("[SOUL-INCREF] ptr=0x{p:x} refcnt_after={}", unsafe {
            (*(p as *mut PyObject)).ob_refcnt
        });
    }
}

fn fwd_decref(p: usize) {
    if !foreign::debugging() {
        return unsafe { crate::object::release_foreign(p as *mut PyObject) };
    }
    if weavepy_vm::foreign::soul_trace_enabled() {
        eprintln!("[SOUL-DECREF] ptr=0x{p:x} refcnt_before={}", unsafe {
            (*(p as *mut PyObject)).ob_refcnt
        });
    }
    // Drop the live-soul count *before* the decref: the last soul's own
    // decref frees the box, and free_box must then see a zero count.
    crate::object::soul_dec(p);
    unsafe { crate::object::Py_DecRef(p as *mut PyObject) };
}

fn fwd_repr(p: usize) -> Result<String, RuntimeError> {
    let raw = c_call(|| unsafe { crate::abstract_::PyObject_Repr(p as *mut PyObject) });
    to_string(raw)
}

fn fwd_str(p: usize) -> Result<String, RuntimeError> {
    let raw = c_call(|| unsafe { crate::abstract_::PyObject_Str(p as *mut PyObject) });
    to_string(raw)
}

fn fwd_hash(p: usize) -> Result<i64, RuntimeError> {
    // Call the foreign type's own `tp_hash` slot, NOT `PyObject_Hash`: the
    // latter routes back through the VM (`hash_public`), and the VM routes a
    // foreign object right back here — an unbounded ping-pong that overflows
    // the stack (`hash(np.int64(0))`). `hash_via_slot` consults only the C
    // slot, so a numpy scalar hashes like the equal Python int.
    let o = p as *mut PyObject;
    match c_call(|| unsafe { crate::abstract_::hash_via_slot(o) }) {
        Some(h) => {
            if h == -1 {
                if let Some(pe) = crate::errors::take_pending() {
                    return Err(crate::errors::to_runtime_error(pe));
                }
            }
            Ok(h as i64)
        }
        // No `tp_hash` slot ⇒ an unhashable foreign type. Report failure so
        // the VM falls back to an identity hash (its prior behavior) rather
        // than mistaking a sentinel for a real hash value.
        None => Err(runtime_error("unhashable foreign type")),
    }
}

fn fwd_is_true(p: usize) -> Result<bool, RuntimeError> {
    let r = c_call(|| unsafe { crate::abstract_::PyObject_IsTrue(p as *mut PyObject) });
    if r < 0 {
        return Err(pending_or_default());
    }
    Ok(r != 0)
}

fn fwd_call(
    p: usize,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    if env_flag!("WEAVEPY_TRACE_CALL") {
        let keys: Vec<&str> = kwargs.iter().map(|(k, _)| k.as_str()).collect();
        eprintln!("[TRACE_FWDCALL] nargs={} kwargs={:?}", args.len(), keys);
    }
    let callable = p as *mut PyObject;
    // RFC 0047 (wave 5): marshal argument scalars through the canonical
    // pin cache — the callee may store an argument's pointer borrowed
    // (pandas' khash hashtable keys), which under CPython stays valid via
    // the caller's own reference. The elements pin; the outer tuple is a
    // per-call temporary and mints unpinned.
    let args_tuple = crate::mirror::args_tuple_out(args);
    let kw = if kwargs.is_empty() {
        std::ptr::null_mut()
    } else {
        let mut d = weavepy_vm::object::DictData::default();
        for (k, v) in kwargs {
            d.insert(
                weavepy_vm::object::DictKey(Object::from_str(k.clone())),
                v.clone(),
            );
        }
        crate::object::into_owned(weavepy_vm::gc_trace::built(Object::Dict(Rc::new(
            weavepy_vm::sync::RefCell::new(d),
        ))))
    };
    let raw = c_call(|| unsafe { crate::abstract_::PyObject_Call(callable, args_tuple, kw) });
    unsafe {
        crate::object::Py_DecRef(args_tuple);
        if !kw.is_null() {
            crate::object::Py_DecRef(kw);
        }
    }
    unwrap(raw)
}

fn fwd_getattr(p: usize, name: &str) -> Result<Object, RuntimeError> {
    if crate::object::freebox_trace_enabled() && (name == "is_unique" || name == "unique") {
        let tyname = unsafe { crate::object::debug_type_name(p as *mut PyObject) };
        let rc = unsafe { (*(p as *mut PyObject)).ob_refcnt };
        eprintln!(
            "[GETATTR] name={} p=0x{:x} type={} refcnt={}",
            name, p, tyname, rc
        );
    }
    let cname = std::ffi::CString::new(name)
        .map_err(|_| runtime_error("attribute name contains a NUL byte"))?;
    let raw = c_call(|| unsafe {
        crate::abstract_::PyObject_GetAttrString(p as *mut PyObject, cname.as_ptr())
    });
    unwrap(raw)
}

fn fwd_plain_getattr(ty: usize) -> bool {
    plain_getattr(ty)
}

/// See [`weavepy_vm::foreign::ForeignHooks::plain_getattr`].
pub(crate) fn plain_getattr(ty: usize) -> bool {
    // SAFETY: the type of a live object.
    let t = unsafe { &*(ty as *const crate::types::PyTypeObject) };
    generic_getattr(ty) && t.tp_flags & (1 << 4) == 0
}

/// See [`weavepy_vm::foreign::ForeignHooks::generic_getattr`].
fn generic_getattr(ty: usize) -> bool {
    let generic = crate::genericalloc::PyObject_GenericGetAttr
        as unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject
        as usize;
    // SAFETY: the type of a live object.
    let t = unsafe { &*(ty as *const crate::types::PyTypeObject) };
    t.tp_dictoffset == 0
        && t.tp_getattr.is_null()
        && (t.tp_getattro.is_null() || t.tp_getattro as usize == generic)
}

/// Where the type of the live object at `p` gives it room for a dictionary.
pub(crate) unsafe fn dict_place(p: *mut PyObject) -> Option<*mut *mut PyObject> {
    let t = unsafe { &*(*p).ob_type };
    let at = usize::try_from(t.tp_dictoffset).ok().filter(|at| *at > 0)?;
    (at + size_of::<*mut PyObject>() <= t.tp_basicsize as usize)
        .then(|| unsafe { p.byte_add(at).cast() })
}

fn fwd_set_in_dict(p: usize, name: &str, value: Option<&Object>) -> Result<bool, RuntimeError> {
    // SAFETY: a live object, whose type says where its dictionary is.
    let Some(place) = (unsafe { dict_place(p as *mut PyObject) }) else {
        return Ok(false);
    };
    unsafe {
        if (*place).is_null() {
            if value.is_none() {
                return Ok(false);
            }
            *place = crate::containers::PyDict_New();
        }
        let key = crate::texts::make(name);
        let done = match value {
            Some(v) => {
                let v = crate::object::into_owned(v.clone());
                let done = crate::containers::PyDict_SetItem(*place, key, v);
                crate::object::Py_DecRef(v);
                done
            }
            None => crate::containers::PyDict_DelItem(*place, key),
        };
        crate::object::Py_DecRef(key);
        if done < 0 {
            let missing = value.is_none();
            let e = pending_or_default();
            return if missing { Ok(false) } else { Err(e) };
        }
    }
    Ok(true)
}

fn fwd_getitem(p: usize, key: &Object) -> Result<Object, RuntimeError> {
    let kp = crate::object::into_owned(key.clone());
    let raw = c_call(|| unsafe { crate::abstract_::PyObject_GetItem(p as *mut PyObject, kp) });
    unsafe { crate::object::Py_DecRef(kp) };
    unwrap(raw)
}

fn fwd_setitem(p: usize, key: &Object, value: Option<&Object>) -> Result<(), RuntimeError> {
    let kp = crate::object::into_owned(key.clone());
    let rc = match value {
        Some(v) => {
            let vp = crate::object::into_owned(v.clone());
            let rc = c_call(|| unsafe {
                crate::abstract_::PyObject_SetItem(p as *mut PyObject, kp, vp)
            });
            unsafe { crate::object::Py_DecRef(vp) };
            rc
        }
        None => c_call(|| unsafe { crate::abstract_::PyObject_DelItem(p as *mut PyObject, kp) }),
    };
    unsafe { crate::object::Py_DecRef(kp) };
    if rc < 0 {
        return Err(pending_or_default());
    }
    Ok(())
}

fn fwd_length(p: usize) -> Result<isize, RuntimeError> {
    let n = c_call(|| unsafe { crate::abstract_::PyObject_Size(p as *mut PyObject) });
    if n < 0 {
        return Err(pending_or_default());
    }
    Ok(n)
}

fn fwd_sequence_check(p: usize) -> bool {
    // `PySequence_Check` — reads the C type's `tp_as_sequence->sq_item`. No
    // Python code runs, so no `c_call` guard is needed. Lets the VM's
    // `make_iter` replicate CPython's `PyObject_GetIter` fallback: a foreign
    // object with no `tp_iter` but a sequence `__getitem__` is iterable via
    // `PySeqIter` (numpy's `_array_converter`, `np.unique`/`np.quantile`).
    unsafe { crate::abstract_::PySequence_Check(p as *mut PyObject) == 1 }
}

fn fwd_iter(p: usize) -> Result<Object, RuntimeError> {
    let raw = c_call(|| unsafe { crate::abstract_::PyObject_GetIter(p as *mut PyObject) });
    unwrap(raw)
}

fn fwd_iternext(p: usize) -> Result<Option<Object>, RuntimeError> {
    let raw = c_call(|| unsafe { crate::abstract_::PyIter_Next(p as *mut PyObject) });
    if raw.is_null() {
        // NULL with no pending exception ⇒ normal exhaustion.
        if let Some(pe) = crate::errors::take_pending() {
            return Err(crate::errors::to_runtime_error(pe));
        }
        return Ok(None);
    }
    let obj = unsafe { crate::object::clone_object(raw) };
    unsafe { crate::object::Py_DecRef(raw) };
    Ok(Some(obj))
}

fn fwd_binop(op: BinOpKind, a: &Object, b: &Object) -> Result<Object, RuntimeError> {
    use crate::abstract_::BinOp;
    use BinOpKind as B;
    // (Which is why this is asked, as a rule: see `Interpreter::ext_binary`.)
    let foreign = matches!(a, Object::Foreign(_)) || matches!(b, Object::Foreign(_));
    let (a, b) = (Lent::new(a), Lent::new(b));
    let (ap, bp) = (a.ptr(), b.ptr());
    let kind = match op {
        B::Add => BinOp::Add,
        B::Sub => BinOp::Sub,
        B::Mult => BinOp::Mul,
        B::MatMult => BinOp::MatMul,
        B::Div => BinOp::TrueDiv,
        B::FloorDiv => BinOp::FloorDiv,
        B::Mod => BinOp::Rem,
        B::Pow => BinOp::Pow,
        B::LShift => BinOp::Lshift,
        B::RShift => BinOp::Rshift,
        B::BitOr => BinOp::Or,
        B::BitXor => BinOp::Xor,
        B::BitAnd => BinOp::And,
    };
    let raw = c_call(|| unsafe {
        match kind {
            // `**` takes a third (modulus) argument; pass None.
            BinOp::Pow => {
                let none = crate::singletons::none_ptr();
                crate::object::Py_IncRef(none);
                let r = crate::abstract_::PyNumber_Power(ap, bp, none);
                crate::object::Py_DecRef(none);
                r
            }
            kind if foreign => crate::abstract_::foreign_binop(ap, bp, kind),
            kind => crate::abstract_::binop(ap, bp, kind),
        }
    });
    drop((a, b));
    unwrap(raw)
}

/// [`ForeignHooks::seq_concat`] — `operator.concat`'s left-slot protocol
/// through the real `PySequence_Concat` (RFC 0076 WS1): a C type's
/// `sq_concat` (numpy's raise-only `array_concat`), the `nb_add`
/// fallback for `PySequence_Check` pairs, or the canonical
/// "can't be concatenated" TypeError.
fn fwd_seq_concat(a: &Object, b: &Object) -> Result<Object, RuntimeError> {
    let ap = crate::object::into_owned(a.clone());
    let bp = crate::object::into_owned(b.clone());
    let raw = c_call(|| unsafe { crate::abstract_::PySequence_Concat(ap, bp) });
    unsafe {
        crate::object::Py_DecRef(ap);
        crate::object::Py_DecRef(bp);
    }
    unwrap(raw)
}

/// [`ForeignHooks::type_flags`] — the raw `tp_flags` word of a readied
/// C extension type (RFC 0076 WS1).
fn fwd_type_flags(ptr: usize) -> u64 {
    if ptr == 0 {
        return 0;
    }
    unsafe { (*(ptr as *mut crate::layout::PyTypeObjectFull)).tp_flags }
}

/// [`ForeignHooks::number`]: the value in the struct at `ptr`.
fn fwd_number(ptr: usize) -> Option<Object> {
    let p = ptr as *mut PyObject;
    if p.is_null() {
        return None;
    }
    // SAFETY: a soul has a reference to its object, and a subtype's struct
    // starts with its base's.
    unsafe { number_at(p) }
}

/// The value of `p`, when its type is a subtype of `float` or `complex`.
///
/// # Safety
/// `p` must be live.
pub(crate) unsafe fn number_at(p: *mut PyObject) -> Option<Object> {
    use crate::layout::{PyComplexObject, PyFloatObject};
    unsafe {
        let ty = (*p).ob_type;
        if !crate::types::has_native_value_base(ty) {
            return None;
        }
        let is_a =
            |base: *mut crate::types::PyTypeObject| crate::types::PyType_IsSubtype(ty, base) != 0;
        if is_a(crate::types::PyFloat_Type.as_ptr()) {
            Some(Object::Float((*p.cast::<PyFloatObject>()).ob_fval))
        } else if is_a(crate::types::PyComplex_Type.as_ptr()) {
            let z = (*p.cast::<PyComplexObject>()).cval;
            Some(Object::new_complex(z.real, z.imag))
        } else {
            None
        }
    }
}

/// [`ForeignHooks::getset_live_doc`] — read the faithful getset box's
/// current `d_getset->doc` (RFC 0076 WS1).
fn fwd_getset_live_doc(prop: &Object) -> Option<String> {
    crate::object::getset_live_doc(prop)
}

fn fwd_compare(op: CompareKind, a: &Object, b: &Object) -> Result<Object, RuntimeError> {
    use CompareKind as C;
    // Mirror Python.h's Py_LT..Py_GE opcodes.
    let opid: std::os::raw::c_int = match op {
        C::Lt => 0,
        C::LtE => 1,
        C::Eq => 2,
        C::NotEq => 3,
        C::Gt => 4,
        C::GtE => 5,
    };
    let (a, b) = (Lent::new(a), Lent::new(b));
    let (ap, bp) = (a.ptr(), b.ptr());
    // This is the VM→C bridge: the VM's `rich_compare_obj` already decided
    // an operand is foreign and is asking the C side whether it can compare
    // the pair. Consult ONLY the operands' C `tp_richcompare` slots
    // (`richcompare_via_slot`) — NOT the full `PyObject_RichCompare`, which
    // on a slot decline falls back to `richcompare_via_vm` and re-enters the
    // VM for the *same* pair, producing an unbounded VM↔C ping-pong that
    // overflows the native stack (seen with pandas `pivot_table`, where two
    // foreign operands both carry declining/absent C compare slots). A
    // `NotImplemented` from the C slots is returned to the VM caller, which
    // then applies the native default (identity for `==`/`!=`, `TypeError`
    // for an ordering) exactly as CPython's `do_richcompare` does.
    //
    // The same re-entry hides one level deeper: a *VM-defined* class that
    // customises comparison (pandas `CategoricalDtype.__eq__`) wears the
    // VM-forwarding `synth_tp_richcompare` bridge as its C slot. Invoking
    // that bridge from here would re-enter `rich_compare_obj` for the same
    // pair (`CategoricalDtype == numpy dtype` overflowed the stack), so
    // mask it out — the VM caller is about to run those very dunders
    // itself when we return `NotImplemented`.
    let raw = c_call(|| unsafe {
        crate::abstract_::richcompare_via_slot_masked(
            ap,
            bp,
            opid,
            crate::types::synth_tp_richcompare_addr(),
        )
    });
    // (`float`'s own slot, which the type took over, answers for a number.)
    let numbers = (raw == crate::singletons::not_implemented_ptr())
        .then(|| {
            let slot = |t: &crate::layout::PyTypeObjectFull| t.tp_richcompare;
            unsafe { crate::abstract_::inherited_numbers(ap, bp, slot) }
        })
        .flatten();
    drop((a, b));
    if let Some((a, b)) = numbers {
        let r = crate::interp::with_interp_mut(|i| i.rich_compare_public(&a, &b, op));
        // (An order that the numbers don't have: the caller names the types.)
        if let Some(Ok(r)) = r {
            unsafe { crate::object::Py_DecRef(raw) };
            return Ok(r);
        }
    }
    unwrap(raw)
}

fn fwd_get_type(p: usize) -> Object {
    let ty = unsafe { (*(p as *mut PyObject)).ob_type };
    if ty.is_null() {
        return Object::None;
    }
    unsafe { crate::object::clone_object(ty as *mut PyObject) }
}

fn fwd_as_float(p: usize) -> Result<Object, RuntimeError> {
    // (The type's own slot, whose `float` is the answer.)
    let raw = c_call(|| unsafe { crate::abstract_::foreign_nb_float(p as *mut PyObject) });
    if !raw.is_null() {
        let v = unsafe { crate::object::take_object(raw) };
        if let Object::Float(f) = v {
            return Ok(Object::Float(weavepy_vm::object::tag_unpacked_nan(f)));
        }
    } else if crate::errors::pending().is_some() {
        return Err(pending_or_default());
    }
    let raw = c_call(|| unsafe { crate::abstract_::PyNumber_Float(p as *mut PyObject) });
    unwrap(raw)
}

fn fwd_as_int(p: usize) -> Result<Object, RuntimeError> {
    let raw = c_call(|| unsafe { crate::abstract_::PyNumber_Long(p as *mut PyObject) });
    unwrap(raw)
}

fn fwd_as_index(p: usize) -> Result<Object, RuntimeError> {
    let raw = c_call(|| unsafe { crate::abstract_::PyNumber_Index(p as *mut PyObject) });
    unwrap(raw)
}

/// `memoryview(foreign)` — wrap a foreign buffer exporter (numpy's
/// `ndarray`, a Cython `cdef class` with `__getbuffer__`, …) in a VM
/// memoryview. Routes through [`crate::memoryview::PyMemoryView_FromObject`]
/// which drives `PyObject_GetBuffer(PyBUF_FULL_RO)` and preserves the
/// exporter's faithful `format`/`itemsize`/`shape`/`strides`.
fn fwd_get_buffer(p: usize) -> Result<Object, RuntimeError> {
    let raw = c_call(|| unsafe { crate::memoryview::PyMemoryView_FromObject(p as *mut PyObject) });
    unwrap(raw)
}

/// `memoryview(obj)` for an arbitrary VM object — a numpy `ndarray` crosses
/// as a faithful [`Object::Instance`] (wearing its real C type), so it has no
/// foreign soul pointer. Marshal it to a `*mut PyObject` and drive
/// `PyMemoryView_FromObject`, which calls the exporter's `bf_getbuffer`. The
/// temporary cross-reference is released afterwards; the resulting memoryview
/// snapshots the buffer, so it does not depend on `p` staying alive.
fn fwd_get_buffer_obj(obj: &Object) -> Result<Object, RuntimeError> {
    let p = crate::object::into_owned(obj.clone());
    let raw = c_call(|| unsafe { crate::memoryview::PyMemoryView_FromObject(p) });
    unsafe { crate::object::Py_DecRef(p) };
    unwrap(raw)
}

/// ctypes `py_object` restype: the raw pointer a `pythonapi.*` call
/// returned is an *owned* reference; convert it to a VM object,
/// consuming the reference. NULL surfaces the pending C exception
/// (e.g. `PyBytes_FromFormat(b'%c', c_int(-1))` → OverflowError).
fn fwd_steal_object(p: usize) -> Result<Object, RuntimeError> {
    if p == 0 {
        // cfield.c `O_get`: a NULL result with no exception pending is a
        // ValueError, not a generic "operation failed" RuntimeError
        // (test_refcounts.test_restype_py_object_with_null_return).
        return Err(match crate::errors::take_pending() {
            Some(pending) => crate::errors::to_runtime_error(pending),
            None => weavepy_vm::error::value_error("PyObject is NULL"),
        });
    }
    unwrap(p as *mut PyObject)
}

/// ctypes `py_object` callback argument: the C caller keeps ownership of
/// the pointer, so clone the VM object without consuming a reference.
fn fwd_borrow_object(p: usize) -> Result<Object, RuntimeError> {
    if p == 0 {
        return Err(weavepy_vm::error::value_error("PyObject is NULL"));
    }
    Ok(unsafe { crate::object::clone_object(p as *mut PyObject) })
}

/// ctypes `py_object` argument: mint a new owned `PyObject*` for the VM
/// object so the callee can borrow (or steal) it. The ffi layer releases
/// it via [`fwd_release_object_ptr`] once the call has returned.
fn fwd_object_to_owned_ptr(obj: &Object) -> usize {
    crate::object::into_owned(obj.clone()) as usize
}

fn fwd_release_object_ptr(p: usize) {
    unsafe { crate::object::Py_DecRef(p as *mut PyObject) };
}

/// Bind a foreign descriptor through its C type's `tp_descr_get`
/// (RFC 0066 WS3). VM `None` for `instance` crosses as C `NULL`, exactly
/// CPython's `type_getattro` class-access convention. `Ok(None)` when the
/// foreign type carries no `tp_descr_get` — the caller passes the value
/// through unchanged.
fn fwd_descr_get(
    p: usize,
    instance: &Object,
    owner: &Object,
) -> Result<Option<Object>, RuntimeError> {
    let descr = p as *mut PyObject;
    let ty = unsafe { (*descr).ob_type };
    if ty.is_null() {
        return Ok(None);
    }
    let slot = unsafe { (*ty).tp_descr_get };
    if slot.is_null() {
        return Ok(None);
    }
    let f: unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject =
        unsafe { std::mem::transmute(slot) };
    let obj_ptr = if matches!(instance, Object::None) {
        std::ptr::null_mut()
    } else {
        crate::object::into_owned(instance.clone())
    };
    let owner_ptr = crate::object::into_owned(owner.clone());
    let raw = c_call(|| unsafe { f(descr, obj_ptr, owner_ptr) });
    unsafe {
        if !obj_ptr.is_null() {
            crate::object::Py_DecRef(obj_ptr);
        }
        crate::object::Py_DecRef(owner_ptr);
    }
    unwrap(raw).map(Some)
}

/// Install the foreign-object bridge into the VM. Idempotent.
pub fn install() {
    foreign::install(ForeignHooks {
        incref: fwd_incref,
        decref: fwd_decref,
        repr: fwd_repr,
        str: fwd_str,
        hash: fwd_hash,
        is_true: fwd_is_true,
        call: fwd_call,
        getattr: fwd_getattr,
        plain_getattr: fwd_plain_getattr,
        generic_getattr,
        set_in_dict: fwd_set_in_dict,
        getitem: fwd_getitem,
        setitem: fwd_setitem,
        length: fwd_length,
        sequence_check: fwd_sequence_check,
        iter: fwd_iter,
        iternext: fwd_iternext,
        binop: fwd_binop,
        seq_concat: fwd_seq_concat,
        type_flags: fwd_type_flags,
        number: fwd_number,
        getset_live_doc: fwd_getset_live_doc,
        compare: fwd_compare,
        get_type: fwd_get_type,
        as_float: fwd_as_float,
        as_int: fwd_as_int,
        as_index: fwd_as_index,
        get_buffer: fwd_get_buffer,
        get_buffer_obj: fwd_get_buffer_obj,
        steal_object: fwd_steal_object,
        borrow_object: fwd_borrow_object,
        object_to_owned_ptr: fwd_object_to_owned_ptr,
        release_object_ptr: fwd_release_object_ptr,
        descr_get: fwd_descr_get,
        handled_exception: fwd_handled_exception,
        take_pending_error: crate::errors::take_pending_error_runtime,
        class_changed: crate::instance::class_changed,
    });
    weavepy_vm::types::TypeObject::install_metaclass_drift_hook(
        crate::types::metaclass_drift_probe,
    );
    weavepy_vm::types::TypeObject::install_class_slots_hook(crate::types::class_slots_follow);
}

/// [`ForeignHooks::handled_exception`] — the C-API handled-exception slot
/// (`PyErr_SetHandledException`'s cell, which Cython's `__Pyx_GetException`
/// fills for every compiled `except` block) as a VM exception instance.
fn fwd_handled_exception() -> Option<Object> {
    let value = unsafe { *crate::pystate::exc_info_value_slot() };
    if value.is_null() {
        return None;
    }
    let obj = unsafe { crate::object::clone_object(value) };
    matches!(&obj, Object::Instance(_)).then_some(obj)
}
