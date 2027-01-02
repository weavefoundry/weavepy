//! Bridge layer between C-API type slots and Python-level dunder
//! dispatch.
//!
//! When `PyType_FromSpec` builds a heap type, we have two ways to
//! make a slot reachable:
//!
//! 1. **Direct**: store the slot pointer in the
//!    [`SlotTable`](crate::slottable::SlotTable) so call sites that
//!    bypass the dunder protocol (the buffer protocol, vectorcall,
//!    `PyObject_GenericGetAttr`'s descriptor chain) can dispatch
//!    through it. This is the only access path for a few slots
//!    (`bf_getbuffer`, `tp_traverse`, …).
//!
//! 2. **Dunder shim**: insert a synthesised method into the type's
//!    dict whose body forwards to the C slot. This is how the
//!    operator slots reach the VM dispatcher: when user code does
//!    `obj + other`, the VM looks up `__add__` on `type(obj)`, finds
//!    a `BuiltinFn` we installed at FromSpec time, and calls it. The
//!    BuiltinFn calls the original C `nb_add` slot.
//!
//! [`install_dunder_shims`] performs the second step: given a freshly
//! decoded [`SlotTable`], it returns a vector of `(name, Object)`
//! pairs to insert into the type's dict.

use crate::instance::Lent;
use std::os::raw::c_int;
use weavepy_vm::shared_value::SharedStr;

use weavepy_vm::error::{type_error, RuntimeError};
use weavepy_vm::object::{BuiltinFn, DictKey, Object};
use weavepy_vm::sync::Rc;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::object::PyObject;
use crate::slottable::{self as ids, SlotPtr, SlotTable};

// ----------------------------------------------------------------
// Calling-convention adapters.
// ----------------------------------------------------------------

type UnaryFunc = unsafe extern "C" fn(*mut PyObject) -> *mut PyObject;
type BinaryFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject;
type TernaryFunc =
    unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject;
type Inquiry = unsafe extern "C" fn(*mut PyObject) -> c_int;
type LenFunc = unsafe extern "C" fn(*mut PyObject) -> isize;
type SsizeArgFunc = unsafe extern "C" fn(*mut PyObject, isize) -> *mut PyObject;
type SsizeObjArgProc = unsafe extern "C" fn(*mut PyObject, isize, *mut PyObject) -> c_int;
type ObjObjProc = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> c_int;
type ObjObjArgProc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int;
type RichCmpFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, c_int) -> *mut PyObject;
type ReprFunc = unsafe extern "C" fn(*mut PyObject) -> *mut PyObject;
type GetIterFunc = unsafe extern "C" fn(*mut PyObject) -> *mut PyObject;
type IterNextFunc = unsafe extern "C" fn(*mut PyObject) -> *mut PyObject;
type GetAttroFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject;
type SetAttroFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int;
type HashFunc = unsafe extern "C" fn(*mut PyObject) -> isize;
type InitProc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int;
type DescrGetFunc =
    unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> *mut PyObject;
type DescrSetFunc = unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int;
type NewFunc = unsafe extern "C" fn(
    *mut crate::types::PyTypeObject,
    *mut PyObject,
    *mut PyObject,
) -> *mut PyObject;

/// The type whose slots a set of shims calls: its name, and the cell its
/// pointer is stored in once the type exists.
#[derive(Clone, Debug)]
struct ShimOwner {
    name: SharedStr,
    class: Arc<AtomicUsize>,
}

impl std::fmt::Display for ShimOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.name.fmt(f)
    }
}

impl ShimOwner {
    /// Refuse to have the type's `tp_new` make an instance of `cls`, if a
    /// built-in type has to (`tp_new_wrapper`).
    fn may_make(&self, cls: &Object) -> Result<(), RuntimeError> {
        let Object::Type(cls) = cls else {
            return Ok(());
        };
        let own = self.class.load(Ordering::Relaxed) as *mut crate::types::PyTypeObject;
        if own.is_null() || cls.flags.is_builtin {
            return Ok(());
        }
        let Some(of) = (unsafe { crate::types::bridge_ref(own) }) else {
            return Ok(());
        };
        match weavepy_vm::types::new_is_unsafe(of, cls) {
            Some(by) => Err(type_error(format!(
                "{self}.__new__({}) is not safe, use {}.__new__()",
                cls.name, by.name
            ))),
            None => Ok(()),
        }
    }

    /// The pointer of `args[0]`, the instance whose slot is to be called (a
    /// new reference): the slot reads its fields without asking what it is,
    /// so anything but an instance of the type is refused here, as
    /// CPython's slot wrapper refuses it.
    fn receiver<'a>(&self, args: &'a [Object], name: &str) -> Result<Lent<'a>, RuntimeError> {
        let Some(slf) = args.first() else {
            return Err(type_error(format!(
                "descriptor '{name}' of '{self}' object needs an argument"
            )));
        };
        let lent = Lent::new(slf);
        if crate::module::receiver_ok(self.class.load(Ordering::Relaxed), lent.ptr(), slf) {
            return Ok(lent);
        }
        Err(type_error(format!(
            "descriptor '{name}' requires a '{self}' object but received a '{}'",
            slf.type_name_owned()
        )))
    }
}

/// Refuse a call with other than `n` arguments past the instance, as
/// CPython's `check_num_args` words it.
fn check_num_args(args: &[Object], n: usize) -> Result<(), RuntimeError> {
    if args.len() == n + 1 || args.is_empty() {
        return Ok(());
    }
    Err(type_error(format!(
        "expected {n} argument{}, got {}",
        if n == 1 { "" } else { "s" },
        args.len() - 1
    )))
}

// ----------------------------------------------------------------
// Dunder synthesis.
// ----------------------------------------------------------------

/// Build the `(name, callable)` pairs to install into the type's
/// dict from a populated [`SlotTable`]. Returns an empty vec if the
/// table has no relevant slots.
pub fn install_dunder_shims(
    table: &SlotTable,
    type_name: String,
    defining_class: Arc<AtomicUsize>,
    new_null_raises: bool,
) -> Vec<(String, Object)> {
    let mut out = Vec::new();
    let name = ShimOwner {
        name: SharedStr::from(type_name.as_str()),
        class: defining_class,
    };

    // Numeric protocol → __add__ / __sub__ / __mul__ / __matmul__ / …
    install_binary(&mut out, table, ids::Py_nb_add, "__add__", &name);
    install_binary(&mut out, table, ids::Py_nb_subtract, "__sub__", &name);
    install_binary(&mut out, table, ids::Py_nb_multiply, "__mul__", &name);
    install_binary(&mut out, table, ids::Py_nb_remainder, "__mod__", &name);
    install_binary(&mut out, table, ids::Py_nb_divmod, "__divmod__", &name);
    install_binary(
        &mut out,
        table,
        ids::Py_nb_floor_divide,
        "__floordiv__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_true_divide,
        "__truediv__",
        &name,
    );
    install_binary(&mut out, table, ids::Py_nb_lshift, "__lshift__", &name);
    install_binary(&mut out, table, ids::Py_nb_rshift, "__rshift__", &name);
    install_binary(&mut out, table, ids::Py_nb_and, "__and__", &name);
    install_binary(&mut out, table, ids::Py_nb_xor, "__xor__", &name);
    install_binary(&mut out, table, ids::Py_nb_or, "__or__", &name);
    install_binary(
        &mut out,
        table,
        ids::Py_nb_matrix_multiply,
        "__matmul__",
        &name,
    );

    // Reflected numeric dunders (`__radd__`, `__rmul__`, …). CPython has no
    // dedicated reflected C slot — the *same* `nb_*` slot serves both
    // directions: `binary_op1` tries the right operand's `nb_*` with the
    // operands in their original order when the left operand's slot declines.
    // A numpy scalar/array defines `nb_multiply` but no Python-level
    // `__rmul__`, so `1 * np.float64(2)` — where the VM `int` on the left
    // cannot handle the numpy RHS — must still reach the RHS's `nb_multiply`.
    // The reflected shim forwards to the forward slot with the operands
    // swapped back into original (left, right) order (see
    // [`install_binary_reflected`]).
    install_binary_reflected(&mut out, table, ids::Py_nb_add, "__radd__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_subtract, "__rsub__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_multiply, "__rmul__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_remainder, "__rmod__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_divmod, "__rdivmod__", &name);
    install_binary_reflected(
        &mut out,
        table,
        ids::Py_nb_floor_divide,
        "__rfloordiv__",
        &name,
    );
    install_binary_reflected(
        &mut out,
        table,
        ids::Py_nb_true_divide,
        "__rtruediv__",
        &name,
    );
    install_binary_reflected(&mut out, table, ids::Py_nb_lshift, "__rlshift__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_rshift, "__rrshift__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_and, "__rand__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_xor, "__rxor__", &name);
    install_binary_reflected(&mut out, table, ids::Py_nb_or, "__ror__", &name);
    install_binary_reflected(
        &mut out,
        table,
        ids::Py_nb_matrix_multiply,
        "__rmatmul__",
        &name,
    );

    install_binary(&mut out, table, ids::Py_nb_inplace_add, "__iadd__", &name);
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_subtract,
        "__isub__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_multiply,
        "__imul__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_remainder,
        "__imod__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_floor_divide,
        "__ifloordiv__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_true_divide,
        "__itruediv__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_lshift,
        "__ilshift__",
        &name,
    );
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_rshift,
        "__irshift__",
        &name,
    );
    install_binary(&mut out, table, ids::Py_nb_inplace_and, "__iand__", &name);
    install_binary(&mut out, table, ids::Py_nb_inplace_xor, "__ixor__", &name);
    install_binary(&mut out, table, ids::Py_nb_inplace_or, "__ior__", &name);
    install_binary(
        &mut out,
        table,
        ids::Py_nb_inplace_matrix_multiply,
        "__imatmul__",
        &name,
    );

    install_unary(&mut out, table, ids::Py_nb_negative, "__neg__", &name);
    install_unary(&mut out, table, ids::Py_nb_positive, "__pos__", &name);
    install_unary(&mut out, table, ids::Py_nb_absolute, "__abs__", &name);
    install_unary(&mut out, table, ids::Py_nb_invert, "__invert__", &name);
    install_unary(&mut out, table, ids::Py_nb_int, "__int__", &name);
    install_unary(&mut out, table, ids::Py_nb_float, "__float__", &name);
    install_unary(&mut out, table, ids::Py_nb_index, "__index__", &name);

    install_inquiry(&mut out, table, ids::Py_nb_bool, "__bool__", &name);

    install_ternary(&mut out, table, ids::Py_nb_power, "__pow__", &name);
    install_ternary(&mut out, table, ids::Py_nb_inplace_power, "__ipow__", &name);
    // Reflected power. `nb_power` is the only reflectable numeric slot that is
    // a `ternaryfunc`, so `install_binary_reflected` (above) skips it and a
    // numpy ndarray/scalar ends up with `__pow__` but no `__rpow__`. Without
    // it `float ** ndarray` — pandas' `roperator.rpow` does `right ** left`
    // for masked-array reflected power — finds no reflected handler on the RHS
    // and raises `TypeError`. Synthesize `__rpow__` from the same slot with the
    // operands swapped and a `None` modulus (reflected power never carries one).
    install_ternary_reflected(&mut out, table, ids::Py_nb_power, "__rpow__", &name);

    // Sequence protocol → __len__ / __getitem__ / __setitem__ / …
    install_lenfunc(&mut out, table, ids::Py_sq_length, "__len__", &name);
    install_ssize_arg(&mut out, table, ids::Py_sq_item, "__getitem__", &name);
    install_ssize_obj_arg(&mut out, table, ids::Py_sq_ass_item, "__setitem__", &name);
    install_obj_obj(&mut out, table, ids::Py_sq_contains, "__contains__", &name);
    // `__add__`/`__mul__` (and their in-place forms) are shared between the
    // number and sequence protocols. CPython resolves the dunder to the
    // *number* slot when the type defines one, falling back to the sequence
    // slot only when it does not (`slot_nb_add` precedes `slot_sq_concat` in
    // `slotdefs`). A numpy ndarray defines BOTH `nb_add` (real elementwise
    // add) and `sq_concat` (`array_concat`, which deliberately raises
    // "Concatenation operation is not implemented"); installing the concat
    // shim unconditionally last would clobber the numeric one and make
    // `arr + arr` raise. Only install the sequence shim when the numeric
    // counterpart is absent.
    if table.get(ids::Py_nb_add).is_null() {
        install_binary(&mut out, table, ids::Py_sq_concat, "__add__", &name);
    }
    if table.get(ids::Py_nb_multiply).is_null() {
        install_ssize_arg(&mut out, table, ids::Py_sq_repeat, "__mul__", &name);
    }
    if table.get(ids::Py_nb_inplace_add).is_null() {
        install_binary(
            &mut out,
            table,
            ids::Py_sq_inplace_concat,
            "__iadd__",
            &name,
        );
    }
    if table.get(ids::Py_nb_inplace_multiply).is_null() {
        install_ssize_arg(
            &mut out,
            table,
            ids::Py_sq_inplace_repeat,
            "__imul__",
            &name,
        );
    }

    // Mapping protocol takes precedence over sq_item where both are
    // defined: install the mapping shim last so its dunder
    // overwrites the sq variant in `out`.
    install_lenfunc(&mut out, table, ids::Py_mp_length, "__len__", &name);
    install_binary(&mut out, table, ids::Py_mp_subscript, "__getitem__", &name);
    install_obj_obj_arg(
        &mut out,
        table,
        ids::Py_mp_ass_subscript,
        "__setitem__",
        &name,
    );
    install_delitem(&mut out, table, ids::Py_mp_ass_subscript, &name);

    // Type-level protocol.
    install_repr(&mut out, table, ids::Py_tp_repr, "__repr__", &name);
    install_repr(&mut out, table, ids::Py_tp_str, "__str__", &name);
    install_get_iter(&mut out, table, ids::Py_tp_iter, "__iter__", &name);
    install_iter_next(&mut out, table, ids::Py_tp_iternext, "__next__", &name);
    install_richcmp(&mut out, table, ids::Py_tp_richcompare, &name);
    install_call(&mut out, table, ids::Py_tp_call, "__call__", &name);
    install_init(&mut out, table, ids::Py_tp_init, "__init__", &name);
    install_hash(&mut out, table, ids::Py_tp_hash, "__hash__", &name);
    install_getattro(
        &mut out,
        table,
        ids::Py_tp_getattro,
        "__getattribute__",
        &name,
    );
    install_setattro(&mut out, table, ids::Py_tp_setattro, "__setattr__", &name);
    // CPython's `add_operators` derives *both* `__setattr__` and
    // `__delattr__` from `tp_setattro` (deletion calls the slot with a
    // NULL value). Without the delete half, `del root.c1` on lxml's
    // `ObjectifiedElement` (whose Cython `__delattr__` unlinks the child
    // element) fell through to the VM's generic instance-dict delete and
    // raised AttributeError (RFC 0076 WS3).
    install_delattro(&mut out, table, ids::Py_tp_setattro, "__delattr__", &name);

    // Descriptor protocol → __get__ / __set__ (RFC 0044, WS3).
    install_descr_get(&mut out, table, ids::Py_tp_descr_get, &name);
    install_descr_set(&mut out, table, ids::Py_tp_descr_set, &name);

    // Async protocol → __await__ / __aiter__ / __anext__ (RFC 0044, WS3).
    install_get_iter(&mut out, table, ids::Py_am_await, "__await__", &name);
    install_get_iter(&mut out, table, ids::Py_am_aiter, "__aiter__", &name);
    install_anext(&mut out, table, ids::Py_am_anext, "__anext__", &name);

    // Construction → __new__ (RFC 0044, WS3).
    install_new(&mut out, table, ids::Py_tp_new, &name, new_null_raises);

    // PEP 688 → __buffer__ / __release_buffer__ (RFC 0076 WS1). CPython
    // 3.12+ synthesizes these wrappers for every buffer-exporting type
    // (`add_operators`' bufferprocs slotdefs); numpy's thread-safety
    // tests call `arr.__buffer__(inspect.BufferFlags.WRITABLE)` directly.
    install_buffer_dunders(&mut out, table, &name);

    out
}

/// Install `__buffer__(flags)` (and a paired `__release_buffer__`) when
/// the type exports `bf_getbuffer`. The shim crosses `self` into C and
/// builds a memoryview honouring the caller's exact flags via
/// [`crate::memoryview::PyMemoryView_FromObjectAndFlags`] — precisely
/// CPython's `__buffer__` wrapper around the C slot.
fn install_buffer_dunders(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    type_name: &ShimOwner,
) {
    if table.get(ids::Py_bf_getbuffer).is_null() {
        return;
    }
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        if args.len() != 2 {
            return Err(type_error(format!(
                "{}.__buffer__() takes 2 args ({} given)",
                tn,
                args.len()
            )));
        }
        let flags: c_int = match &args[1] {
            Object::Int(i) => *i as c_int,
            Object::Bool(b) => c_int::from(*b),
            // `inspect.BufferFlags` is an IntFlag instance — unwrap the
            // native int payload.
            other => match other.native_value() {
                Some(Object::Int(i)) => i as c_int,
                _ => {
                    return Err(type_error(
                        "__buffer__: flags must be an integer".to_owned(),
                    ))
                }
            },
        };
        let slf = tn.receiver(args, "__buffer__")?;
        let self_p = slf.ptr();
        let raw = crate::interp::ensure_active_released(|| unsafe {
            crate::memoryview::PyMemoryView_FromObjectAndFlags(self_p, flags)
        });
        unwrap_pyobject(raw)
    };
    out.push((
        "__buffer__".to_owned(),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__buffer__",
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
    if table.get(ids::Py_bf_releasebuffer).is_null() {
        return;
    }
    let g = move |args: &[Object]| -> Result<Object, RuntimeError> {
        // `__release_buffer__(self, view)`: release the memoryview taken
        // by `__buffer__` (CPython forwards to `bf_releasebuffer`; our
        // memoryview owns its `Py_buffer`, so releasing the view is the
        // faithful equivalent).
        if args.len() != 2 {
            return Err(type_error("__release_buffer__ takes 2 args".to_owned()));
        }
        if let Object::MemoryView(mv) = &args[1] {
            mv.release();
        }
        Ok(Object::None)
    };
    out.push((
        "__release_buffer__".to_owned(),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__release_buffer__",
            binds_instance: true,
            call: Box::new(g),
            call_kw: None,
        })),
    ));
}

fn install_unary(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: UnaryFunc = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        invoke_unary(func, &slf)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_unary, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_binary(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: BinaryFunc = unsafe { slot.cast() };
        let (a, b) = binary_args(args, static_name, &tn)?;
        invoke_binary(func, &a, &b)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_binary, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

/// Reflected sibling of [`install_binary`]: installs `__radd__`-style
/// dunders that forward to a *forward* `nb_*` slot. A reflected dunder
/// `self.__rop__(other)` computes `other OP self`; the C slot computes
/// `left OP right`, so the operands — which arrive bound as `(self, other)`
/// — are swapped back to `(other, self)` before the call. CPython reaches
/// the same slot through `binary_op1` trying the right operand's `nb_*`
/// with the operands in their original order.
fn install_binary_reflected(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: BinaryFunc = unsafe { slot.cast() };
        let (slf, other) = binary_args(args, static_name, &tn)?;
        invoke_binary(func, &other, &slf)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_binary, slot.0 as usize, true, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_ternary(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: TernaryFunc = unsafe { slot.cast() };
        if args.len() < 2 || args.len() > 3 {
            return Err(type_error(format!(
                "{static_name}() takes 2 or 3 args ({} given)",
                args.len()
            )));
        }
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let b_p = crate::object::into_owned(args[1].clone());
        let c_p = if args.len() == 3 {
            crate::object::into_owned(args[2].clone())
        } else {
            unsafe { crate::object::Py_IncRef(crate::singletons::none_ptr()) };
            crate::singletons::none_ptr()
        };
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p, b_p, c_p) });
        unsafe {
            crate::object::Py_DecRef(b_p);
            crate::object::Py_DecRef(c_p);
        }
        unwrap_pyobject(raw)
    };
    out.push((
        mname,
        Object::Builtin(Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

/// Reflected sibling of [`install_ternary`] for `nb_power` → `__rpow__`.
/// `self.__rpow__(other)` computes `other ** self`, i.e. the ternary
/// `nb_power(other, self, None)`. Reflected power never carries a modulus —
/// the 3-arg `pow(base, exp, mod)` form only ever dispatches to the *forward*
/// `__pow__` — so the shim is effectively binary and always passes `None` for
/// the modulus. CPython reaches the same `nb_power` through `binary_op1`
/// trying the right operand's slot (with the operands in original order) when
/// the left operand declines; this shim reproduces that for a numpy
/// ndarray/scalar RHS, which exposes `nb_power` but no Python `__rpow__`.
fn install_ternary_reflected(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: TernaryFunc = unsafe { slot.cast() };
        // Bound as (self, other); reflected power computes `other ** self`.
        let (slf, other) = binary_args(args, static_name, &tn)?;
        let (self_p, other_p) = (slf.ptr(), other.ptr());
        let none = crate::singletons::none_ptr();
        unsafe { crate::object::Py_IncRef(none) };
        let raw = crate::interp::ensure_active_released(|| unsafe { func(other_p, self_p, none) });
        unsafe {
            crate::object::Py_DecRef(none);
        }
        unwrap_pyobject(raw)
    };
    out.push((
        mname,
        Object::Builtin(Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

fn install_inquiry(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: Inquiry = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        let self_p = slf.ptr();
        let r = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::Bool(r != 0))
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_inquiry, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_lenfunc(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: LenFunc = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        let self_p = slf.ptr();
        let n = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
        if n < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::Int(n as i64))
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_length, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

/// The index that a sequence's C slot takes for `index`: a negative one
/// counts from the end, by the type's `sq_length`, `length`, if it has one.
fn sequence_index(
    slf: *mut PyObject,
    index: &Object,
    length: SlotPtr,
) -> Result<isize, RuntimeError> {
    let i = match index {
        Object::Int(i) => *i as isize,
        Object::Bool(b) => isize::from(*b),
        _ => {
            let lent = Lent::new(index);
            let i = crate::interp::ensure_active_released(|| unsafe {
                if crate::wave4::PyIndex_Check(lent.ptr()) == 0 {
                    return None;
                }
                let i = crate::abstract_::PyNumber_AsSsize_t(
                    lent.ptr(),
                    crate::errors::PyExc_IndexError,
                );
                Some(i)
            });
            match i {
                None => {
                    return Err(type_error(format!(
                        "sequence index must be integer, not '{}'",
                        index.type_name_owned()
                    )))
                }
                Some(-1) if crate::errors::has_pending() => return Err(take_pending_or_default()),
                Some(i) => i,
            }
        }
    };
    if i >= 0 || length.is_null() {
        return Ok(i);
    }
    let func: LenFunc = unsafe { length.cast() };
    let n = crate::interp::ensure_active_released(|| unsafe { func(slf) });
    if n < 0 {
        return Err(take_pending_or_default());
    }
    Ok(i + n)
}

fn install_ssize_arg(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let length = table.get(ids::Py_sq_length);
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: SsizeArgFunc = unsafe { slot.cast() };
        check_num_args(args, 1)?;
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let idx = sequence_index(self_p, &args[1], length)?;
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p, idx) });
        unwrap_pyobject(raw)
    };
    out.push((
        mname,
        Object::Builtin(Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

fn install_ssize_obj_arg(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let length = table.get(ids::Py_sq_length);
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: SsizeObjArgProc = unsafe { slot.cast() };
        check_num_args(args, 2)?;
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let idx = sequence_index(self_p, &args[1], length)?;
        let value_p = crate::object::into_owned(args[2].clone());
        let r = crate::interp::ensure_active_released(|| unsafe { func(self_p, idx, value_p) });
        unsafe {
            crate::object::Py_DecRef(value_p);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    out.push((
        mname,
        Object::Builtin(Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

fn install_obj_obj(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: ObjObjProc = unsafe { slot.cast() };
        let (slf, other) = binary_args(args, static_name, &tn)?;
        let (a, b) = (slf.ptr(), other.ptr());
        let r = crate::interp::ensure_active_released(|| unsafe { func(a, b) });
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::Bool(r != 0))
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_contains, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_obj_obj_arg(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: ObjObjArgProc = unsafe { slot.cast() };
        check_num_args(args, 2)?;
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let key = Lent::new(&args[1]);
        let val = Lent::new(&args[2]);
        let r =
            crate::interp::ensure_active_released(|| unsafe { func(self_p, key.ptr(), val.ptr()) });
        drop((key, val));
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_store, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

/// `__delitem__` from `mp_ass_subscript`: CPython's slot wrapper calls the
/// same C function with a NULL value pointer (`del nd[k]` on a
/// `_testbuffer.ndarray` reaches `ndarray_ass_subscript(self, key, NULL)`,
/// which raises its own TypeError — test_buffer.test_ndarray_index_invalid).
fn install_delitem(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: ObjObjArgProc = unsafe { slot.cast() };
        check_num_args(args, 1)?;
        let slf = tn.receiver(args, "__delitem__")?;
        let self_p = slf.ptr();
        let key_p = crate::object::into_owned(args[1].clone());
        let r = crate::interp::ensure_active_released(|| unsafe {
            func(self_p, key_p, std::ptr::null_mut())
        });
        unsafe {
            crate::object::Py_DecRef(key_p);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    out.push((
        "__delitem__".to_string(),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__delitem__",
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

fn install_repr(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: ReprFunc = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        let self_p = slf.ptr();
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
        unwrap_pyobject(raw)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_unary, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_get_iter(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: GetIterFunc = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        let self_p = slf.ptr();
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
        unwrap_pyobject(raw)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_unary, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_iter_next(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        check_num_args(args, 0)?;
        // CPython convention: a NULL return without an exception means
        // StopIteration.
        iter_step(slot, &tn, static_name, args)?.ok_or_else(|| {
            weavepy_vm::error::RuntimeError::PyException(weavepy_vm::error::PyException::new(
                weavepy_vm::builtin_types::make_exception("StopIteration", String::new()),
            ))
        })
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    let known: &'static IterSlot = Box::leak(Box::new((slot, type_name.clone())));
    NEXT_OF.add(
        Rc::as_ptr(&shim) as usize,
        1,
        Some(std::ptr::from_ref(known) as usize),
    );
    std::mem::forget(shim.clone());
    note_static_next(type_name.class.load(Ordering::Relaxed), slot);
    out.push((mname, Object::Builtin(shim)));
}

/// The `tp_iternext` of each static type that has one of its own, by the
/// type's address: such a type never changes.
static STATIC_NEXT: crate::ptrset::TypeTable = crate::ptrset::TypeTable::new();

/// (`class` is 0 for a type made from a spec, whose pointer isn't known
/// yet.)
fn note_static_next(class: usize, slot: SlotPtr) {
    let ours = [
        crate::builtin_slots::tp_iternext_bridge as *const (),
        crate::types::synth_tp_iternext as *const (),
        crate::abstract_::PyIter_Next as *const (),
    ];
    if class != 0 && !ours.contains(&slot.0.cast_const().cast()) {
        STATIC_NEXT.add(class, 1, Some(slot.0 as usize));
    }
}

/// The next item of an instance of a static extension type, for C code
/// that asks: its `tp_iternext` called as CPython's `PyIter_Next` calls
/// it. `None` for any other iterator.
///
/// # Safety
/// `it` must be a valid `PyObject*`.
pub(crate) unsafe fn static_next(it: *mut PyObject) -> Option<*mut PyObject> {
    let (flags, slot) = STATIC_NEXT.get(unsafe { (*it).ob_type } as usize);
    if flags == 0 {
        return None;
    }
    let next: IterNextFunc = unsafe { SlotPtr(slot as *mut std::os::raw::c_void).cast() };
    let item = unsafe { next(it) };
    if item.is_null()
        && crate::errors::pending().is_some()
        && unsafe { crate::errors::PyErr_ExceptionMatches(crate::errors::PyExc_StopIteration) } != 0
    {
        unsafe { crate::errors::PyErr_Clear() };
    }
    Some(item)
}

/// A `tp_iternext` and the type it's of.
type IterSlot = (SlotPtr, ShimOwner);

/// The [`IterSlot`] behind each `__next__` shim, as [`SLOT_OF`] keeps them.
static NEXT_OF: crate::ptrset::TypeTable = crate::ptrset::TypeTable::new();

/// See [`weavepy_vm::types::register_ext_next`].
pub(crate) fn step(
    shim: &Rc<BuiltinFn>,
    it: &Object,
) -> Option<Result<Option<Object>, RuntimeError>> {
    let (flags, known) = NEXT_OF.get(Rc::as_ptr(shim) as usize);
    if flags == 0 {
        return None;
    }
    // SAFETY: leaked by `install_iter_next`.
    let (slot, owner) = unsafe { &*(known as *const IterSlot) };
    Some(iter_step(
        *slot,
        owner,
        "__next__",
        std::slice::from_ref(it),
    ))
}

/// See [`weavepy_vm::types::register_ext_item`].
pub(crate) fn item(seq: &Object, known: bool) -> Option<weavepy_vm::types::ExtDirect> {
    let Object::Instance(inst) = seq else {
        return None;
    };
    let ty = unsafe { (*(inst.c_body.get() as *mut PyObject)).ob_type };
    // (A type compiled into an extension: what stands for a class made in
    // Python has slots that ask the class.)
    if unsafe { (*ty).tp_flags } & crate::layout::tpflags::HEAPTYPE != 0 && !known {
        return None;
    }
    crate::types::readied_slot_table(ty)?;
    let suite = unsafe { (*ty.cast::<crate::layout::PyTypeObjectFull>()).tp_as_sequence }
        .cast::<crate::layout::PySequenceMethods>();
    if suite.is_null() || unsafe { (*suite).sq_item }.is_null() {
        return None;
    }
    Some(weavepy_vm::types::ExtDirect {
        run: run_item,
        slot: unsafe { (*suite).sq_item } as usize,
    })
}

/// The `sq_item` `slot` on a sequence and an index, `Unbound` past the end.
fn run_item(slot: usize, args: &[Object], _own: bool) -> Result<Object, RuntimeError> {
    let [seq, Object::Int(index)] = args else {
        return Err(wrong_operands(args, 1));
    };
    let func: SsizeArgFunc = unsafe { slot_fn(slot) };
    let lent = Lent::of(seq);
    let raw = crate::interp::call_released(|| unsafe { func(lent.ptr(), *index as isize) });
    drop(lent);
    if raw.is_null() && crate::errors::clear_end_of_sequence() {
        crate::interp::release_drops();
        return Ok(Object::Unbound);
    }
    made(raw)
}

/// The `tp_iternext` `slot` called on `args[0]`: `None` at the end, unless
/// the slot raised a `StopIteration` of its own.
fn iter_step(
    slot: SlotPtr,
    owner: &ShimOwner,
    name: &'static str,
    args: &[Object],
) -> Result<Option<Object>, RuntimeError> {
    let func: IterNextFunc = unsafe { slot.cast() };
    let slf = owner.receiver(args, name)?;
    let self_p = slf.ptr();
    let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
    if raw.is_null() {
        if crate::errors::clear_plain_stop() {
            crate::interp::release_drops();
            return Ok(None);
        }
        let raised = crate::errors::take_pending().map(crate::errors::to_runtime_error);
        crate::interp::release_drops();
        return raised.map_or(Ok(None), Err);
    }
    drop(slf);
    unwrap_pyobject(raw).map(Some)
}

fn install_richcmp(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    for (op, name) in [
        (0, "__lt__"),
        (1, "__le__"),
        (2, "__eq__"),
        (3, "__ne__"),
        (4, "__gt__"),
        (5, "__ge__"),
    ] {
        let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
        let tn = type_name.clone();
        let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
            let func: RichCmpFunc = unsafe { slot.cast() };
            let (slf, other) = binary_args(args, static_name, &tn)?;
            let (a, b) = (slf.ptr(), other.ptr());
            // TEMP diagnostic: catch dangling operands before numpy derefs them.
            if env_flag!("WEAVEPY_RCMP_DIAG") {
                wp_rcmp_diag(&args[0], a, "self");
                wp_rcmp_diag(&args[1], b, "other");
                if (a as usize) <= 0x10000 || (b as usize) <= 0x10000 {
                    eprintln!("[RCMP-BAD] skipping func call to avoid crash");
                    return Ok(weavepy_vm::vm_singletons::not_implemented());
                }
            }
            let raw = crate::interp::ensure_active_released(|| unsafe { func(a, b, op) });
            unwrap_pyobject(raw)
        };
        let shim = Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        });
        let run = [
            run_compare::<0>,
            run_compare::<1>,
            run_compare::<2>,
            run_compare::<3>,
            run_compare::<4>,
            run_compare::<5>,
        ][op as usize];
        note_direct(&shim, run, slot.0 as usize, false, type_name);
        out.push((name.to_owned(), Object::Builtin(shim)));
    }
}

/// `callable(*args, **kwargs)` through its vectorcall function `f`: C reads
/// the arguments where they are, with no tuple or dictionary of them.
fn call_vector(
    f: crate::vectorcall::VectorcallFunc,
    callable: *mut PyObject,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let v = crate::module::ArgVector::new(args, kwargs);
    let raw = crate::interp::ensure_active_released(|| unsafe {
        f(callable, v.as_slice().as_ptr(), args.len(), v.kwnames())
    });
    drop(v);
    unwrap_pyobject(raw)
}

fn install_call(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tname_pos: &'static str = Box::leak(type_name.to_string().into_boxed_str());
    let tname_kw = tname_pos;
    let (tn, tn_kw) = (type_name.clone(), type_name.clone());
    let f_pos = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: TernaryFunc = unsafe { slot.cast() };
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        if let Some(f) = crate::vectorcall::vector_of(self_p) {
            return call_vector(f, self_p, &args[1..], &[]);
        }
        // RFC 0047 (wave 5): argument scalars mint through the canonical
        // pin cache — the callee may store a pointer borrowed (pandas'
        // khash keys); see `mirror::ScalarPinKey`.
        let arg_tuple = crate::mirror::args_tuple_out(&args[1..]);
        // No keyword arguments → CPython hands the slot a NULL `kwds`.
        let kw: *mut PyObject = std::ptr::null_mut();
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p, arg_tuple, kw) });
        unsafe {
            crate::object::Py_DecRef(arg_tuple);
        }
        if raw.is_null() && env_flag!("WEAVEPY_TRACE_NULL") {
            eprintln!("[WEAVEPY_TRACE_NULL] __call__ NULL from type {tname_pos}");
        }
        unwrap_pyobject(raw)
    };
    let f_kw =
        move |args: &[Object], kwargs: &[(String, Object)]| -> Result<Object, RuntimeError> {
            let func: TernaryFunc = unsafe { slot.cast() };
            let slf = tn_kw.receiver(args, static_name)?;
            let self_p = slf.ptr();
            if let Some(f) = crate::vectorcall::vector_of(self_p) {
                return call_vector(f, self_p, &args[1..], kwargs);
            }
            let arg_tuple = crate::mirror::args_tuple_out(&args[1..]);
            let kw_p = kwds_ptr(kwargs);
            let raw =
                crate::interp::ensure_active_released(|| unsafe { func(self_p, arg_tuple, kw_p) });
            unsafe {
                crate::object::Py_DecRef(arg_tuple);
                crate::object::Py_DecRef(kw_p);
            }
            if raw.is_null() && env_flag!("WEAVEPY_TRACE_NULL") {
                eprintln!("[WEAVEPY_TRACE_NULL] __call__ NULL from type {tname_kw}");
            }
            unwrap_pyobject(raw)
        };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f_pos),
        call_kw: Some(Box::new(f_kw)),
    });
    note_direct(&shim, run_call, slot.0 as usize, false, type_name);
    let shim = Object::Builtin(shim);
    // CPython's slot wrapper for `tp_call` publishes the slotdef clinic
    // string, so `inspect.signature(np.ufunc.__call__)` resolves
    // (numpy test_ufunc_method_signatures — RFC 0075 WS8).
    weavepy_vm::descr_registry::register_text_signature(&shim, "($self, /, *args, **kwargs)");
    out.push((mname, shim));
}

fn install_init(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let (tn, tn_kw) = (type_name.clone(), type_name.clone());
    let f_pos = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: InitProc = unsafe { slot.cast() };
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let arg_tuple = args_out(&args[1..]);
        // No keyword arguments → CPython hands `tp_init` a NULL `kwds`.
        let kw: *mut PyObject = std::ptr::null_mut();
        let r = crate::interp::ensure_active_released(|| unsafe { func(self_p, arg_tuple, kw) });
        unsafe {
            crate::object::Py_DecRef(arg_tuple);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    let f_kw = move |args: &[Object],
                     kwargs: &[(String, Object)]|
          -> Result<Object, RuntimeError> {
        let func: InitProc = unsafe { slot.cast() };
        let slf = tn_kw.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let arg_tuple = args_out(&args[1..]);
        let kw_p = kwds_ptr(kwargs);
        let r = crate::interp::ensure_active_released(|| unsafe { func(self_p, arg_tuple, kw_p) });
        unsafe {
            crate::object::Py_DecRef(arg_tuple);
            crate::object::Py_DecRef(kw_p);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f_pos),
        call_kw: Some(Box::new(f_kw)),
    });
    if name == "__init__" {
        note_slot(&shim, slot);
    }
    out.push((mname, Object::Builtin(shim)));
}

fn install_hash(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: HashFunc = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        let self_p = slf.ptr();
        let h = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
        if h == -1 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::Int(h as i64))
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_hash, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_getattro(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    // A type whose `tp_getattro` is WeavePy's own generic getattr resolves
    // attributes through the default `object.__getattribute__` — which the
    // VM's `load_attr_instance` already performs natively. Installing a
    // `__getattribute__` shim that calls `PyObject_GenericGetAttr` would
    // re-enter the full dispatch (`load_attr_instance` → shim →
    // `PyObject_GenericGetAttr` → `PyObject_GetAttr` → `load_attr_instance`)
    // and recurse until the stack overflows. CPython likewise only wraps a
    // *custom* `tp_getattro`; the generic one is never exposed as a dict
    // `__getattribute__`. Mirrors [`crate::abstract_::foreign_getattr_dispatch`].
    let generic_getattro = crate::genericalloc::PyObject_GenericGetAttr
        as unsafe extern "C" fn(*mut PyObject, *mut PyObject) -> *mut PyObject
        as usize;
    if slot.as_void() as usize == generic_getattro {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: GetAttroFunc = unsafe { slot.cast() };
        check_num_args(args, 1)?;
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let name_p = crate::object::into_owned(args[1].clone());
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p, name_p) });
        unsafe {
            crate::object::Py_DecRef(name_p);
        }
        unwrap_pyobject(raw)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_getattro, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

fn install_setattro(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    // Symmetric to `install_getattro`: a type using WeavePy's generic
    // `tp_setattro` uses the default `object.__setattr__`; wrapping it
    // would recurse through `PyObject_GenericSetAttr` → `PyObject_SetAttr`.
    let generic_setattro = crate::genericalloc::PyObject_GenericSetAttr
        as unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int
        as usize;
    if slot.as_void() as usize == generic_setattro {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: SetAttroFunc = unsafe { slot.cast() };
        check_num_args(args, 2)?;
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let name_p = crate::object::into_owned(args[1].clone());
        let val_p = crate::object::into_owned(args[2].clone());
        let r = crate::interp::ensure_active_released(|| unsafe { func(self_p, name_p, val_p) });
        unsafe {
            crate::object::Py_DecRef(name_p);
            crate::object::Py_DecRef(val_p);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    let shim = Rc::new(BuiltinFn {
        name: static_name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    });
    note_direct(&shim, run_setattro, slot.0 as usize, false, type_name);
    out.push((mname, Object::Builtin(shim)));
}

/// `tp_setattro` → `__delattr__(self, name)`: the delete half of the
/// slot (CPython's `wrap_delattr` — the slot is invoked with a NULL
/// value). Installed alongside [`install_setattro`] from the same slot.
fn install_delattro(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    // Same guard as `install_setattro`: the generic default must not be
    // wrapped (it would recurse through `PyObject_SetAttr`).
    let generic_setattro = crate::genericalloc::PyObject_GenericSetAttr
        as unsafe extern "C" fn(*mut PyObject, *mut PyObject, *mut PyObject) -> c_int
        as usize;
    if slot.as_void() as usize == generic_setattro {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: SetAttroFunc = unsafe { slot.cast() };
        check_num_args(args, 1)?;
        let slf = tn.receiver(args, static_name)?;
        let self_p = slf.ptr();
        let name_p = crate::object::into_owned(args[1].clone());
        let r = crate::interp::ensure_active_released(|| unsafe {
            func(self_p, name_p, std::ptr::null_mut())
        });
        unsafe {
            crate::object::Py_DecRef(name_p);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    out.push((
        mname,
        Object::Builtin(Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

/// `tp_descr_get` → `__get__(self, obj, type)`. Following CPython's
/// `wrap_descr_get`, a `None` `obj`/`type` is passed to the C slot as
/// `NULL` (extension descriptors test `obj == NULL` to mean "accessed
/// on the class").
fn install_descr_get(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: DescrGetFunc = unsafe { slot.cast() };
        let slf = tn.receiver(args, "__get__")?;
        let self_p = slf.ptr();
        let obj_p = match args.get(1) {
            Some(Object::None) | None => std::ptr::null_mut(),
            Some(o) => crate::object::into_owned(o.clone()),
        };
        let type_p = match args.get(2) {
            Some(Object::None) | None => std::ptr::null_mut(),
            Some(o) => crate::object::into_owned(o.clone()),
        };
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p, obj_p, type_p) });
        unsafe {
            if !obj_p.is_null() {
                crate::object::Py_DecRef(obj_p);
            }
            if !type_p.is_null() {
                crate::object::Py_DecRef(type_p);
            }
        }
        let bound = unwrap_pyobject(raw)?;
        if let [f, obj, ..] = args {
            weavepy_vm::note_ext_method_bound(f, obj, &bound);
        }
        Ok(bound)
    };
    out.push((
        "__get__".to_owned(),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__get__",
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

/// `tp_descr_set` → `__set__(self, obj, value)`.
fn install_descr_set(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: DescrSetFunc = unsafe { slot.cast() };
        check_num_args(args, 2)?;
        let slf = tn.receiver(args, "__set__")?;
        let self_p = slf.ptr();
        let obj_p = crate::object::into_owned(args[1].clone());
        let val_p = crate::object::into_owned(args[2].clone());
        let r = crate::interp::ensure_active(|| unsafe { func(self_p, obj_p, val_p) });
        unsafe {
            crate::object::Py_DecRef(obj_p);
            crate::object::Py_DecRef(val_p);
        }
        if r < 0 {
            return Err(take_pending_or_default());
        }
        crate::interp::release_drops();
        Ok(Object::None)
    };
    out.push((
        "__set__".to_owned(),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__set__",
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

/// `am_anext` → `__anext__`. Like [`install_iter_next`] but a NULL
/// return without a pending exception raises `StopAsyncIteration`.
fn install_anext(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    name: &str,
    type_name: &ShimOwner,
) {
    let slot = table.get(slot_id);
    if slot.is_null() {
        return;
    }
    let mname = name.to_owned();
    let static_name: &'static str = Box::leak(name.to_string().into_boxed_str());
    let tn = type_name.clone();
    let f = move |args: &[Object]| -> Result<Object, RuntimeError> {
        let func: IterNextFunc = unsafe { slot.cast() };
        let slf = primary_self(args, static_name, &tn)?;
        let self_p = slf.ptr();
        let raw = crate::interp::ensure_active_released(|| unsafe { func(self_p) });
        if raw.is_null() {
            if let Some(p) = crate::errors::take_pending() {
                return Err(crate::errors::to_runtime_error(p));
            }
            return Err(weavepy_vm::error::RuntimeError::PyException(
                weavepy_vm::error::PyException::new(weavepy_vm::builtin_types::make_exception(
                    "StopAsyncIteration",
                    String::new(),
                )),
            ));
        }
        let out = unsafe { crate::object::clone_object(raw) };
        unsafe { crate::object::Py_DecRef(raw) };
        Ok(out)
    };
    out.push((
        mname,
        Object::Builtin(Rc::new(BuiltinFn {
            name: static_name,
            binds_instance: true,
            call: Box::new(f),
            call_kw: None,
        })),
    ));
}

/// `tp_new` → `__new__(cls, *args, **kwargs)`. Installed as a plain
/// `Builtin` (not a `staticmethod`-wrapped sentinel), so the VM's
/// construction path treats it as a user `__new__`: it is looked up on
/// the class and called with `cls` pushed in front of the constructor
/// args. The C `newfunc` receives the `*mut PyTypeObject` for `cls`.
/// Choose the `tp_new` to invoke for a `cls` resolved inside a `__new__`
/// shim, mirroring CPython's `type_call` (which calls `type->tp_new`).
///
/// A `__new__` shim is installed per bridged base type and captures *that
/// base's* `tp_new` (`captured`). Python-level `__new__` resolution walks
/// the MRO and picks the **first** base that carries a `__new__` — which,
/// for a class that multiply-inherits C extension types, need not be the
/// *solid base* (`best_base`, the base owning the widest inline instance
/// layout). CPython instead inherits `type->tp_new` from the solid base,
/// so its `cdef object` fields get initialised (Cython's `__pyx_tp_new`
/// zeroes them to `None`).
///
/// `install_user_type` / `synth_type_for_class` already bake the solid
/// base's faithful `tp_new` into the resolved `cls`'s own type struct. So
/// when `cls` is an inline-body type whose own `tp_new` is a real
/// (non-generic) slot differing from this shim's captured base slot, that
/// is the solid-base constructor — dispatch to it. This is the fix for
/// pandas' `MultiIndexUIntEngine(BaseMultiIndexCodesEngine, UInt64Engine)`,
/// whose MRO-first base leaves the inherited `IndexEngine` fields NULL.
///
/// In every other case (`cls` is the bridged base itself, or a
/// single-solid-base subclass, or a non-inline subclass) `cls->tp_new`
/// equals `captured` or is the generic allocator, so the captured slot is
/// kept and behaviour is unchanged.
fn effective_new_slot(type_ptr: *mut crate::types::PyTypeObject, captured: SlotPtr) -> SlotPtr {
    if type_ptr.is_null() {
        return captured;
    }
    let own = unsafe { (*type_ptr).tp_new };
    let generic: unsafe extern "C" fn(
        *mut crate::types::PyTypeObject,
        *mut PyObject,
        *mut PyObject,
    ) -> *mut PyObject = crate::genericalloc::PyType_GenericNew;
    let own_addr = own as usize;
    if own_addr != 0
        && own_addr != captured.0 as usize
        && own_addr != generic as usize
        && !crate::types::is_type_new(own)
        && crate::types::is_inline_instance_type(type_ptr)
    {
        SlotPtr(own)
    } else {
        captured
    }
}

/// The C slot behind each `__new__` and `__init__` shim, by the shim's
/// address, which is never used again: the shims noted here are kept.
static SLOT_OF: crate::ptrset::TypeTable = crate::ptrset::TypeTable::new();

fn note_slot(shim: &Rc<BuiltinFn>, slot: SlotPtr) {
    SLOT_OF.add(Rc::as_ptr(shim) as usize, 1, Some(slot.0 as usize));
    std::mem::forget(shim.clone());
}

pub(crate) fn slot_of(shim: &Rc<BuiltinFn>, name: &str) -> Option<SlotPtr> {
    if shim.name != name {
        return None;
    }
    match SLOT_OF.get(Rc::as_ptr(shim) as usize) {
        (0, _) => None,
        (_, slot) => Some(SlotPtr(slot as *mut std::os::raw::c_void)),
    }
}

/// See [`weavepy_vm::types::register_ext_new`].
pub(crate) fn is_new_shim(b: &Rc<BuiltinFn>) -> bool {
    slot_of(b, "__new__").is_some()
}

/// Whether `cls`'s `__new__`, an extension type's, refuses to make its
/// instances (see [`ShimOwner::may_make`], which then says so).
fn makes_no_value(cls: &Rc<weavepy_vm::types::TypeObject>) -> bool {
    !cls.flags.is_builtin
        && cls
            .lookup_with_owner("__new__")
            .is_some_and(|(_, of)| weavepy_vm::types::new_is_unsafe(&of, cls).is_some())
}

/// See [`weavepy_vm::types::register_ext_construct`].
pub(crate) fn construct(
    cls: &Rc<weavepy_vm::types::TypeObject>,
    new: &Rc<BuiltinFn>,
    init: Option<&Rc<BuiltinFn>>,
    args: &[Object],
    kwargs: weavepy_vm::types::ExtKw<'_>,
) -> Option<Result<weavepy_vm::types::ExtBuilt, RuntimeError>> {
    use weavepy_vm::types::{ExtBuilt, ExtKw};
    let captured = slot_of(new, "__new__")?;
    if captured.0.is_null() || makes_no_value(cls) {
        return None;
    }
    let init = match init {
        Some(b) => Some(slot_of(b, "__init__")?),
        None => None,
    };
    let ty = class_ptr(cls);
    let func: NewFunc = unsafe { effective_new_slot(ty, captured).cast() };
    let arg_tuple = args_out(args);
    let named = match kwargs {
        ExtKw::Named(names, values) => crate::kwds::Kwds::of(names, values),
        ExtKw::Pairs(_) => crate::kwds::Kwds::none(),
    };
    let kw = match kwargs {
        ExtKw::Pairs(pairs) => kwds_ptr(pairs),
        ExtKw::Named(..) => named.ptr(),
    };
    let (raw, ran) = crate::interp::ensure_active_released(|| unsafe {
        let raw = func(ty, arg_tuple, kw);
        // (An instance of another class has its own `tp_init`.)
        match init {
            Some(init) if !raw.is_null() && std::ptr::eq((*raw).ob_type, ty) => {
                let init: InitProc = init.cast();
                (raw, Some(init(raw, arg_tuple, kw)))
            }
            _ => (raw, None),
        }
    });
    unsafe {
        crate::object::Py_DecRef(arg_tuple);
        if matches!(kwargs, ExtKw::Pairs(_)) {
            crate::object::Py_DecRef(kw);
        }
    }
    drop(named);
    Some(match ran {
        Some(r) if r < 0 => {
            let err = take_pending_or_default();
            unsafe { crate::object::Py_DecRef(raw) };
            crate::interp::release_drops();
            Err(err)
        }
        Some(_) => unwrap_pyobject(raw).map(ExtBuilt::Done),
        None => unwrap_pyobject(raw).map(ExtBuilt::Made),
    })
}

/// What a call of the class `ty` depends on that C may change: its `tp_new`,
/// its type, and its type's `tp_call`.
///
/// # Safety
/// `ty` must be a live type.
#[inline]
unsafe fn ctor_seen(ty: *mut crate::types::PyTypeObject) -> [usize; 3] {
    unsafe {
        let meta = (*ty).head.ob_type;
        let call = if meta.is_null() {
            0
        } else {
            (*meta).tp_call as usize
        };
        [(*ty).tp_new as usize, meta as usize, call]
    }
}

/// See [`weavepy_vm::types::ExtCtorFns::find`].
pub(crate) fn find_ctor(
    cls: &Rc<weavepy_vm::types::TypeObject>,
    new: &Rc<BuiltinFn>,
    init: Option<&Rc<BuiltinFn>>,
    meta: weavepy_vm::types::MetaKind,
) -> Option<weavepy_vm::types::ExtCtor> {
    use weavepy_vm::types::MetaKind;
    let captured = slot_of(new, "__new__").filter(|s| !s.0.is_null())?;
    if makes_no_value(cls) {
        return None;
    }
    let init = match init {
        Some(b) => slot_of(b, "__init__").filter(|s| !s.0.is_null())?.0 as usize,
        None => 0,
    };
    let ty = class_ptr(cls);
    let plain = crate::types::PyType_Type.as_ptr();
    let seen = unsafe { ctor_seen(ty) };
    let calls_like_type = match meta {
        MetaKind::Type => seen[1] == plain as usize,
        MetaKind::Python => true,
        MetaKind::Foreign => seen[2] == unsafe { (*plain).tp_call } as usize,
    };
    calls_like_type.then(|| weavepy_vm::types::ExtCtor {
        ty: ty as usize,
        new: effective_new_slot(ty, captured).0 as usize,
        init,
        python_init: false,
        seen,
        meta_ver: 0,
    })
}

/// See [`weavepy_vm::types::ExtCtorFns::call`].
pub(crate) fn call_ctor(
    ctor: &weavepy_vm::types::ExtCtor,
    args: &[Object],
    names: Option<&Object>,
) -> Option<Result<weavepy_vm::types::ExtBuilt, RuntimeError>> {
    use weavepy_vm::types::ExtBuilt;
    let ty = ctor.ty as *mut crate::types::PyTypeObject;
    if unsafe { ctor_seen(ty) } != ctor.seen {
        return None;
    }
    // SAFETY: the functions behind a type's own two slots, as `find_ctor` has
    // them.
    let (new, init) = unsafe {
        (
            std::mem::transmute::<usize, NewFunc>(ctor.new),
            (ctor.init != 0).then(|| std::mem::transmute::<usize, InitProc>(ctor.init)),
        )
    };
    let (args, named) = match names {
        Some(names @ Object::Tuple(items)) => {
            let (args, values) = args.split_at(args.len() - items.len());
            (args, crate::kwds::Kwds::of(names, values))
        }
        _ => (args, crate::kwds::Kwds::none()),
    };
    let arg_tuple = args_out(args);
    let kw = named.ptr();
    let (raw, failed) = crate::interp::ensure_active_released(|| unsafe {
        let raw = new(ty, arg_tuple, kw);
        // (An instance of another class has its own `tp_init`.)
        match init {
            Some(init) if !raw.is_null() && std::ptr::eq((*raw).ob_type, ty) => {
                (raw, init(raw, arg_tuple, kw) < 0)
            }
            _ => (raw, false),
        }
    });
    unsafe { crate::object::Py_DecRef(arg_tuple) };
    drop(named);
    if failed {
        let err = take_pending_or_default();
        unsafe { crate::object::Py_DecRef(raw) };
        crate::interp::release_drops();
        return Some(Err(err));
    }
    let done = !ctor.python_init && !raw.is_null() && std::ptr::eq(unsafe { (*raw).ob_type }, ty);
    Some(unwrap_pyobject(raw).map(if done { ExtBuilt::Done } else { ExtBuilt::Made }))
}

/// Whether `ty`, a type that an extension readied, is built by its own
/// `tp_new` and `tp_init`, as far as the class's `__new__` and `__init__`
/// say: C can then call the two itself. (Neither changes: `ty` is static.)
pub(crate) unsafe fn builds_itself(ty: *mut crate::types::PyTypeObject) -> bool {
    let Object::Type(cls) = (unsafe { crate::object::clone_object(ty.cast()) }) else {
        return false;
    };
    let Some(Object::Builtin(new)) = cls.lookup("__new__") else {
        return false;
    };
    let Some(captured) = slot_of(&new, "__new__") else {
        return false;
    };
    if captured.0.is_null()
        || !std::ptr::eq(effective_new_slot(ty, captured).0, unsafe { (*ty).tp_new })
    {
        return false;
    }
    let slot = unsafe { (*ty).tp_init };
    match cls.lookup("__init__") {
        Some(Object::Builtin(init)) => match slot_of(&init, "__init__") {
            Some(own) => std::ptr::eq(own.0, slot),
            None => {
                crate::types::is_no_init(slot)
                    && matches!(
                        weavepy_vm::builtin_types::builtin_types().object_.lookup("__init__"),
                        Some(Object::Builtin(o)) if Rc::ptr_eq(&o, &init)
                    )
            }
        },
        None => crate::types::is_no_init(slot),
        _ => false,
    }
}

/// `cls`'s *canonical* C `PyTypeObject*`: the registered static, heap or
/// readied pointer, exactly as `crate::object::into_owned(Object::Type)`
/// resolves it. A bare `install_user_type` would mint a fresh generic mirror
/// that drops the real type's `tp_basicsize`/inline-storage/`tp_alloc`
/// setup, so a faithful `tp_new` (e.g. the datetime shells') would allocate a
/// plain box and write the subclass's inline fields over the box payload (RFC
/// 0029: pandas `_NaT.__new__(NaTType, …)`).
fn class_ptr(cls: &Rc<weavepy_vm::types::TypeObject>) -> *mut crate::types::PyTypeObject {
    crate::types::type_ptr_for_class(cls)
        .or_else(|| crate::types::synth_type_for_class(cls))
        .unwrap_or_else(|| crate::types::install_user_type(cls))
}

fn cls_ptr(arg: &Object, tn: &ShimOwner) -> Result<*mut crate::types::PyTypeObject, RuntimeError> {
    match arg {
        Object::Type(t) => Ok(class_ptr(t)),
        _ => Err(type_error(format!("{tn}.__new__(X): X is not a type"))),
    }
}

fn install_new(
    out: &mut Vec<(String, Object)>,
    table: &SlotTable,
    slot_id: c_int,
    type_name: &ShimOwner,
    new_null_raises: bool,
) {
    let slot = table.get(slot_id);
    // (`type`'s own, which a metaclass of C's names or has inherited, is the
    // VM's to run.)
    if crate::types::is_type_new(slot.0) {
        return;
    }
    if slot.is_null() {
        // CPython inherits `tp_new` from the base only when the base is
        // *not* `object` (`inherit_special` in `Objects/typeobject.c`), so
        // a readied extension type whose slot is still NULL *and* whose
        // base is `object` is genuinely non-instantiable: `type_call`
        // raises "cannot create ... instances". Falling through to
        // `object.__new__` minted a bare VM instance instead — Pillow's
        // `CmsProfile()` / `CmsTransform()` "does not segfault" typesafety
        // tests expect the TypeError (RFC 0075 WS9, Pillow selftest lane).
        // With a non-`object` base the caller passes `new_null_raises =
        // false` and we install nothing, so the VM's MRO lookup reaches
        // the base's usable `__new__` (pybind11's
        // `pybind11_static_property` extends `property` this way).
        if !new_null_raises {
            return;
        }
        let tn = type_name.clone();
        let msg = move || type_error(format!("cannot create '{tn}' instances"));
        let msg_kw = msg.clone();
        out.push((
            "__new__".to_owned(),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "__new__",
                binds_instance: false,
                call: Box::new(move |_args: &[Object]| Err(msg())),
                call_kw: Some(Box::new(
                    move |_args: &[Object], _kwargs: &[(String, Object)]| Err(msg_kw()),
                )),
            })),
        ));
        return;
    }
    let tn = type_name.clone();
    let f_pos = move |args: &[Object]| -> Result<Object, RuntimeError> {
        if slot.0.is_null() {
            return Err(type_error(format!(
                "{tn}.__new__: tp_new slot is NULL (unbound base constructor)"
            )));
        }
        if env_flag!("WEAVEPY_TRACE_NEW") {
            let a0 = match args.first() {
                Some(Object::Type(t)) => format!("Type({})", t.name),
                Some(other) => format!("{:?}", std::mem::discriminant(other)),
                None => "none".to_owned(),
            };
            eprintln!("[NEW] type={tn:?} slot={:p} args0={a0}", slot.0);
        }
        if args.is_empty() {
            return Err(type_error(
                "__new__() requires the type as its first argument",
            ));
        }
        tn.may_make(&args[0])?;
        let type_ptr = cls_ptr(&args[0], &tn)?;
        // Dispatch to `cls->tp_new` when it is the faithful solid-base slot
        // (mirrors CPython's `type_call`); falls back to this shim's captured
        // base slot otherwise (identical for single-solid-base subclasses).
        let func: NewFunc = unsafe { effective_new_slot(type_ptr, slot).cast() };
        let arg_tuple = args_out(&args[1..]);
        // No keyword arguments → CPython hands `tp_new` a NULL `kwds`.
        let kw: *mut PyObject = std::ptr::null_mut();
        let raw =
            crate::interp::ensure_active_released(|| unsafe { func(type_ptr, arg_tuple, kw) });
        unsafe {
            crate::object::Py_DecRef(arg_tuple);
        }
        unwrap_pyobject(raw)
    };
    let tn_kw = type_name.clone();
    let f_kw = move |args: &[Object],
                     kwargs: &[(String, Object)]|
          -> Result<Object, RuntimeError> {
        if slot.0.is_null() {
            return Err(type_error(format!(
                "{tn_kw}.__new__: tp_new slot is NULL (unbound base constructor)"
            )));
        }
        if env_flag!("WEAVEPY_TRACE_NEW") {
            eprintln!(
                "[NEW-KW] type={tn_kw:?} slot={:p} nargs={}",
                slot.0,
                args.len()
            );
        }
        if args.is_empty() {
            return Err(type_error(
                "__new__() requires the type as its first argument",
            ));
        }
        tn_kw.may_make(&args[0])?;
        let type_ptr = cls_ptr(&args[0], &tn_kw)?;
        let func: NewFunc = unsafe { effective_new_slot(type_ptr, slot).cast() };
        let arg_tuple = args_out(&args[1..]);
        let kw_p = kwds_ptr(kwargs);
        let raw =
            crate::interp::ensure_active_released(|| unsafe { func(type_ptr, arg_tuple, kw_p) });
        unsafe {
            crate::object::Py_DecRef(arg_tuple);
            crate::object::Py_DecRef(kw_p);
        }
        unwrap_pyobject(raw)
    };
    let shim = Rc::new(BuiltinFn {
        name: "__new__",
        binds_instance: false,
        call: Box::new(f_pos),
        call_kw: Some(Box::new(f_kw)),
    });
    note_slot(&shim, slot);
    out.push(("__new__".to_owned(), Object::Builtin(shim)));
}

// ----------------------------------------------------------------
// Helpers
// ----------------------------------------------------------------

fn primary_self<'a>(
    args: &'a [Object],
    name: &'static str,
    owner: &ShimOwner,
) -> Result<Lent<'a>, RuntimeError> {
    check_num_args(args, 0)?;
    owner.receiver(args, name)
}

/// TEMP diagnostic: describe an operand and its marshalled pointer,
/// flagging dangling/near-null pointers before a C slot dereferences them.
fn wp_rcmp_diag(obj: &Object, p: *mut PyObject, role: &str) {
    let kind = match obj {
        Object::Foreign(s) => format!("Foreign({}) ptr=0x{:x}", s.type_name, s.ptr),
        Object::Instance(i) => {
            format!(
                "Instance(cls={} c_body=0x{:x})",
                i.cls().name,
                i.c_body.get()
            )
        }
        Object::None => "None".to_string(),
        Object::Int(_) => "Int".to_string(),
        Object::Str(_) => "Str".to_string(),
        Object::List(_) => "List".to_string(),
        Object::Tuple(_) => "Tuple".to_string(),
        _ => "other".to_string(),
    };
    let pv = p as usize;
    if pv <= 0x10000 {
        eprintln!("[RCMP-BAD] {role} obj={kind} p=0x{pv:x} <near-null ptr>");
        return;
    }
    let rc = unsafe { (*p).ob_refcnt } as i64;
    if rc > 0 && rc < (1i64 << 40) {
        return; // looks healthy
    }
    let ty = unsafe { (*p).ob_type };
    let tyname = if (ty as usize) > 0x10000 {
        let np = unsafe { (*(ty as *mut crate::layout::PyTypeObjectFull)).tp_name };
        if np.is_null() {
            "<null>".to_string()
        } else {
            unsafe { std::ffi::CStr::from_ptr(np) }
                .to_string_lossy()
                .into_owned()
        }
    } else {
        format!("<bad ty 0x{:x}>", ty as usize)
    };
    eprintln!("[RCMP-BAD] {role} obj={kind} p=0x{pv:x} refcnt={rc} ty={tyname}");
}

fn binary_args<'a>(
    args: &'a [Object],
    name: &'static str,
    owner: &ShimOwner,
) -> Result<(Lent<'a>, Lent<'a>), RuntimeError> {
    check_num_args(args, 1)?;
    let slf = owner.receiver(args, name)?;
    Ok((slf, Lent::new(&args[1])))
}

fn invoke_unary(func: UnaryFunc, slf: &Lent<'_>) -> Result<Object, RuntimeError> {
    let raw = crate::interp::ensure_active_released(|| unsafe { func(slf.ptr()) });
    unwrap_pyobject(raw)
}

fn invoke_binary(func: BinaryFunc, a: &Lent<'_>, b: &Lent<'_>) -> Result<Object, RuntimeError> {
    let raw = crate::interp::ensure_active_released(|| unsafe { func(a.ptr(), b.ptr()) });
    unwrap_pyobject(raw)
}

/// What the VM may call in a shim's place: the C slot by the function here
/// for its shape, and the type it's of.
struct Direct {
    call: weavepy_vm::types::ExtDirect,
    /// Whether the shim is a reflected operator's, whose instance is C's
    /// second operand.
    reflected: bool,
    /// `None` where any instance will do.
    owner: Option<ShimOwner>,
}

/// The [`Direct`] behind each shim that has one, as [`SLOT_OF`] keeps them.
static DIRECT_OF: crate::ptrset::TypeTable = crate::ptrset::TypeTable::new();

fn note_direct(
    shim: &Rc<BuiltinFn>,
    run: weavepy_vm::types::ExtRun,
    slot: usize,
    reflected: bool,
    owner: &ShimOwner,
) {
    note_direct_for(shim, run, slot, reflected, Some(owner.clone()));
}

/// Note that `shim` is `run` of `slot` and of its arguments.
pub(crate) fn note_getter(shim: &Rc<BuiltinFn>, run: weavepy_vm::types::ExtRun, slot: usize) {
    note_direct_for(shim, run, slot, false, None);
}

fn note_direct_for(
    shim: &Rc<BuiltinFn>,
    run: weavepy_vm::types::ExtRun,
    slot: usize,
    reflected: bool,
    owner: Option<ShimOwner>,
) {
    if crate::types::is_builtin_slot(slot) {
        return;
    }
    let known: &'static Direct = Box::leak(Box::new(Direct {
        call: weavepy_vm::types::ExtDirect { run, slot },
        reflected,
        owner,
    }));
    DIRECT_OF.add(
        Rc::as_ptr(shim) as usize,
        1,
        Some(std::ptr::from_ref(known) as usize),
    );
    std::mem::forget(shim.clone());
}

/// See [`weavepy_vm::types::register_ext_direct`].
pub(crate) fn direct_of(
    shim: &Rc<BuiltinFn>,
    slf: &Object,
) -> Option<(weavepy_vm::types::ExtDirect, bool)> {
    let (flags, known) = DIRECT_OF.get(Rc::as_ptr(shim) as usize);
    if flags == 0 {
        return None;
    }
    // SAFETY: leaked by `note_direct_for`.
    let known = unsafe { &*(known as *const Direct) };
    if let Some(owner) = &known.owner {
        // (The slot reads the fields of its instance without asking what it
        // is. All instances of a class are of one C type.)
        let cls = owner.class.load(Ordering::Relaxed);
        let lent = Lent::new(slf);
        if cls == 0 || !crate::module::receiver_ok(cls, lent.ptr(), slf) {
            return None;
        }
    }
    Some((known.call, known.reflected))
}

/// The error of a slot called with other than the operands of its shape.
#[cold]
#[inline(never)]
fn wrong_operands(args: &[Object], n: usize) -> RuntimeError {
    match check_num_args(args, n) {
        Err(e) => e,
        Ok(()) => type_error("descriptor needs an argument".to_owned()),
    }
}

/// The C function `slot`, of the type `F`.
///
/// # Safety
/// `slot` is a function of that type.
#[inline(always)]
unsafe fn slot_fn<F: Copy>(slot: usize) -> F {
    unsafe { SlotPtr(slot as *mut std::os::raw::c_void).cast() }
}

/// What a C slot's status or number says: an error for `failed`.
#[inline(always)]
fn settled(failed: bool, value: Object) -> Result<Object, RuntimeError> {
    if failed {
        return Err(take_pending_or_default());
    }
    crate::interp::release_drops();
    Ok(value)
}

#[inline(always)]
pub(crate) fn made(raw: *mut PyObject) -> Result<Object, RuntimeError> {
    if raw.is_null() {
        return Err(take_pending_or_default());
    }
    let obj = unsafe { crate::object::take_object(raw) };
    crate::interp::release_drops();
    Ok(obj)
}

fn run_unary(slot: usize, args: &[Object], _own: bool) -> Result<Object, RuntimeError> {
    let [a] = args else {
        return Err(wrong_operands(args, 0));
    };
    let func: UnaryFunc = unsafe { slot_fn(slot) };
    let a = Lent::of(a);
    made(crate::interp::call_released(|| unsafe { func(a.ptr()) }))
}

fn run_binary(slot: usize, args: &[Object], own: bool) -> Result<Object, RuntimeError> {
    let [a, b] = args else {
        return Err(wrong_operands(args, 1));
    };
    let func: BinaryFunc = unsafe { slot_fn(slot) };
    let (a, b) = (Lent::given(a, own), Lent::given(b, own));
    made(crate::interp::call_released(|| unsafe {
        func(a.ptr(), b.ptr())
    }))
}

/// `tp_getattro`, with the object, the name, and perhaps what to answer in
/// place of raising an `AttributeError`.
fn run_getattro(slot: usize, args: &[Object], own: bool) -> Result<Object, RuntimeError> {
    let (a, name, default) = match args {
        [a, name] => (a, name, None),
        [a, name, default] => (a, name, Some(default)),
        _ => return Err(wrong_operands(args, 1)),
    };
    let func: GetAttroFunc = unsafe { slot_fn(slot) };
    let (a, name) = (Lent::of(a), Lent::given(name, own));
    let raw = crate::interp::call_released(|| unsafe { func(a.ptr(), name.ptr()) });
    if let Some(default) = default.filter(|_| raw.is_null()) {
        // SAFETY: called under the GIL, as the slot was.
        unsafe {
            if crate::errors::PyErr_ExceptionMatches(crate::errors::PyExc_AttributeError) == 1 {
                crate::errors::PyErr_Clear();
                crate::interp::release_drops();
                return Ok(default.clone());
            }
        }
    }
    made(raw)
}

/// `tp_setattro`, with the object, the name, and the value.
fn run_setattro(slot: usize, args: &[Object], own: bool) -> Result<Object, RuntimeError> {
    let [a, name, value] = args else {
        return Err(wrong_operands(args, 2));
    };
    let func: SetAttroFunc = unsafe { slot_fn(slot) };
    let (a, name) = (Lent::of(a), Lent::given(name, own));
    let value = Lent::given(value, own);
    let r = crate::interp::call_released(|| unsafe { func(a.ptr(), name.ptr(), value.ptr()) });
    settled(r < 0, Object::None)
}

fn run_compare<const OP: c_int>(
    slot: usize,
    args: &[Object],
    own: bool,
) -> Result<Object, RuntimeError> {
    let [a, b] = args else {
        return Err(wrong_operands(args, 1));
    };
    let func: RichCmpFunc = unsafe { slot_fn(slot) };
    let (a, b) = (Lent::given(a, own), Lent::given(b, own));
    made(crate::interp::call_released(|| unsafe {
        func(a.ptr(), b.ptr(), OP)
    }))
}

fn run_inquiry(slot: usize, args: &[Object], _own: bool) -> Result<Object, RuntimeError> {
    let [a] = args else {
        return Err(wrong_operands(args, 0));
    };
    let func: Inquiry = unsafe { slot_fn(slot) };
    let a = Lent::of(a);
    let r = crate::interp::call_released(|| unsafe { func(a.ptr()) });
    settled(r < 0, Object::Bool(r != 0))
}

fn run_contains(slot: usize, args: &[Object], own: bool) -> Result<Object, RuntimeError> {
    let [a, b] = args else {
        return Err(wrong_operands(args, 1));
    };
    let func: ObjObjProc = unsafe { slot_fn(slot) };
    let (a, b) = (Lent::given(a, own), Lent::given(b, own));
    let r = crate::interp::call_released(|| unsafe { func(a.ptr(), b.ptr()) });
    settled(r < 0, Object::Bool(r != 0))
}

fn run_length(slot: usize, args: &[Object], _own: bool) -> Result<Object, RuntimeError> {
    let [a] = args else {
        return Err(wrong_operands(args, 0));
    };
    let func: LenFunc = unsafe { slot_fn(slot) };
    let a = Lent::of(a);
    let n = crate::interp::call_released(|| unsafe { func(a.ptr()) });
    settled(n < 0, Object::Int(n as i64))
}

fn run_hash(slot: usize, args: &[Object], _own: bool) -> Result<Object, RuntimeError> {
    let [a] = args else {
        return Err(wrong_operands(args, 0));
    };
    let func: HashFunc = unsafe { slot_fn(slot) };
    let a = Lent::of(a);
    let h = crate::interp::call_released(|| unsafe { func(a.ptr()) });
    settled(h == -1, Object::Int(h as i64))
}

fn run_store(slot: usize, args: &[Object], own: bool) -> Result<Object, RuntimeError> {
    let [a, key, value] = args else {
        return Err(wrong_operands(args, 2));
    };
    let func: ObjObjArgProc = unsafe { slot_fn(slot) };
    let a = Lent::of(a);
    let (key, value) = (Lent::given(key, own), Lent::new(value));
    let r = crate::interp::call_released(|| unsafe { func(a.ptr(), key.ptr(), value.ptr()) });
    drop((key, value));
    settled(r < 0, Object::None)
}

/// `args[0](*args[1..])`.
fn run_call(slot: usize, args: &[Object], own: bool) -> Result<Object, RuntimeError> {
    let Some((callee, args)) = args.split_first() else {
        return Err(wrong_operands(args, 0));
    };
    let callee = Lent::of(callee);
    let p = callee.ptr();
    if let Some(f) = crate::vectorcall::vector_of(p) {
        if args.len() <= crate::module::FewArgs::MOST {
            let argv = <crate::module::FewArgs>::of(args, own);
            let raw = crate::interp::call_released(|| unsafe {
                f(p, argv.as_ptr(), args.len(), std::ptr::null_mut())
            });
            drop(argv);
            return made(raw);
        }
        return call_vector(f, p, args, &[]);
    }
    let func: TernaryFunc = unsafe { slot_fn(slot) };
    // (Its scalars pinned, as the shim has them.)
    let tuple = crate::mirror::args_tuple_out(args);
    let raw =
        crate::interp::ensure_active_released(|| unsafe { func(p, tuple, std::ptr::null_mut()) });
    unsafe { crate::object::Py_DecRef(tuple) };
    made(raw)
}

/// `callee(*args, **names)`, a type's C slot `slot` its `tp_call`: see
/// [`crate::module::call_with_names`].
pub(crate) fn call_object_with_names(
    slot: usize,
    callee: &Object,
    args: &[Object],
    names: &Object,
    kwc: usize,
) -> Result<Object, RuntimeError> {
    let callee = Lent::of(callee);
    let p = callee.ptr();
    let positional = args.len() - kwc;
    if let Some(f) = crate::vectorcall::vector_of(p) {
        let v = crate::module::ArgVector::new(args, &[]);
        let names = crate::module::CallNames::of(names);
        let raw = crate::interp::ensure_active_released(|| unsafe {
            f(p, v.as_slice().as_ptr(), positional, names.ptr())
        });
        drop(names);
        drop(v);
        return made(raw);
    }
    let func: TernaryFunc = unsafe { slot_fn(slot) };
    let tuple = crate::mirror::args_tuple_out(&args[..positional]);
    let kwds = crate::kwds::Kwds::of(names, &args[positional..]);
    let raw = crate::interp::ensure_active_released(|| unsafe { func(p, tuple, kwds.ptr()) });
    unsafe { crate::object::Py_DecRef(tuple) };
    drop(kwds);
    made(raw)
}

/// The tuple of the arguments of a constructor or a slot.
fn args_out(args: &[Object]) -> *mut PyObject {
    let p = crate::bare::of_args(args);
    if p.is_null() {
        crate::object::into_owned(Object::tuple_from_slice(args))
    } else {
        p
    }
}

fn unwrap_pyobject(raw: *mut PyObject) -> Result<Object, RuntimeError> {
    if raw.is_null() {
        return Err(take_pending_or_default());
    }
    let obj = unsafe { crate::object::take_object(raw) };
    crate::interp::release_drops();
    Ok(obj)
}

fn take_pending_or_default() -> RuntimeError {
    if let Some(p) = crate::errors::take_pending() {
        let err = crate::errors::to_runtime_error(p);
        crate::interp::release_drops();
        err
    } else {
        if env_flag!("WEAVEPY_TRACE_NULL") {
            eprintln!(
                "[WEAVEPY_TRACE_NULL] C slot returned NULL with no exception set\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
        crate::interp::release_drops();
        weavepy_vm::error::runtime_error(
            "C extension reported failure without setting an exception",
        )
    }
}

fn build_kw_dict(kwargs: &[(String, Object)]) -> weavepy_vm::object::DictData {
    let mut out = weavepy_vm::object::DictData::default();
    for (k, v) in kwargs {
        out.insert(DictKey(Object::from_str(k.clone())), v.clone());
    }
    out
}

/// Build the `kwds` argument for a C `(args, kwds)` slot (`tp_new`,
/// `tp_init`, ternary `METH_KEYWORDS`-style calls).
///
/// Returns **NULL** when there are no keyword arguments, exactly as
/// CPython's `type_call` / `PyObject_Call` hand the callee. Extensions
/// branch on `kwds != NULL` (numpy's `array_converter_new` raises
/// "Array creation helper doesn't support keywords." for any non-NULL,
/// non-empty `kwds`), and reading an *empty* WeavePy dict mirror through
/// the `PyDict_GET_SIZE` macro yields garbage — so a keyword-less call
/// must pass a genuine NULL, not a fresh empty dict.
fn kwds_ptr(kwargs: &[(String, Object)]) -> *mut PyObject {
    if kwargs.is_empty() {
        return std::ptr::null_mut();
    }
    let kw_dict = build_kw_dict(kwargs);
    crate::object::into_owned(weavepy_vm::gc_trace::built(Object::Dict(Rc::new(
        weavepy_vm::sync::RefCell::new(kw_dict),
    ))))
}

// Suppress dead-code on the unused SlotPtr re-export helper.
#[allow(dead_code)]
fn _slot_ptr_helper(p: SlotPtr) -> bool {
    p.is_null()
}
