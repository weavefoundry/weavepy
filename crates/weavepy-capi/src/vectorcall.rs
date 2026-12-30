//! Vectorcall — fast calling protocol for the C-API.
//!
//! Vectorcall is the calling convention CPython 3.9+ uses to bypass
//! the cost of building an intermediate `args` tuple and a `kwargs`
//! dict for every call. Receivers register a `vectorcallfunc`
//! pointer (in the type's `tp_vectorcall` slot, or as a per-instance
//! cell projected through `tp_vectorcall_offset`) and consumers call
//! [`PyObject_Vectorcall`].
//!
//! ## Implementation strategy
//!
//! WeavePy's native dispatch is dunder-driven, so the vectorcall
//! "fast path" doesn't actually speed anything up internally — what
//! it gives us is **correctness**: extension code that emits
//! vectorcall sites needs to find a working entry point, otherwise
//! `PyObject_Vectorcall(meth, args, n, NULL)` panics.
//!
//! Our implementation:
//!
//! 1. If the callable's type carries a `tp_vectorcall` slot, route
//!    through it directly.
//! 2. Otherwise, decode the `(args, nargsf, kwnames)` triple into a
//!    `(args, kwargs)` pair and forward to [`PyObject_Call`].
//!
//! [`PY_VECTORCALL_ARGUMENTS_OFFSET`] is honoured per CPython's exact
//! contract: the bit does **not** shift `args`. `args[0]` is always the
//! first argument (the receiver, for [`PyObject_VectorcallMethod`]) and
//! the positional count `PyVectorcall_NARGS(nargsf)` counts the elements
//! at `args[0..nargs]`. The bit only tells the callee that the slot at
//! `args[-1]` is scratch space it may temporarily overwrite (CPython's
//! trick for prepending `self` without reallocating) — a guarantee we
//! never need to read, so it has no effect on our decoding.

use std::ptr;

use weavepy_vm::object::{DictKey, Object};

use crate::object::{PyObject, PySsizeT};

/// Top bit of `nargsf`. Indicates the caller left a scratch slot at
/// `args[-1]` that the callee may temporarily overwrite (e.g. to
/// prepend `self`). It does **not** shift `args`: `args[0]` is still
/// the first argument and `PyVectorcall_NARGS` still counts from there.
pub const PY_VECTORCALL_ARGUMENTS_OFFSET: usize = 1_usize << (usize::BITS - 1);

/// `PyVectorcall_NARGS(nargsf)` — strip the high `args-offset` bit.
#[no_mangle]
pub unsafe extern "C" fn PyVectorcall_NARGS(nargsf: usize) -> PySsizeT {
    (nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET) as PySsizeT
}

/// Vectorcall function signature: `(callable, args, nargsf, kwnames)
/// -> result`.
pub type VectorcallFunc = unsafe extern "C" fn(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject;

/// `Py_TPFLAGS_HAVE_VECTORCALL` — the type advertises a per-instance
/// `vectorcallfunc` projected through `tp_vectorcall_offset`.
const HAVE_VECTORCALL: u64 = 1 << 11;

/// Read the **per-instance** `vectorcallfunc` of `callable` the way
/// CPython's inlined `PyVectorcall_Function` does: require
/// `Py_TPFLAGS_HAVE_VECTORCALL` on the type, then load the function
/// pointer from `*(char *)callable + tp->tp_vectorcall_offset`.
///
/// This is the load-bearing piece for vectorcall types whose `tp_call`
/// is `PyVectorcall_Call` (the standard idiom — numpy's
/// `_ArrayFunctionDispatcher` stores `dispatcher_vectorcall` in a
/// per-instance `vectorcall` field). Routing such a call back through
/// `PyObject_Call` would re-enter `tp_call` and recurse forever.
///
/// # Safety
/// `callable` must be non-null and its `ob_type` a faithful `PyTypeObject`.
unsafe fn instance_vectorcall_func(callable: *mut PyObject) -> *mut std::ffi::c_void {
    let tp = unsafe { (*callable).ob_type } as *mut crate::types::PyTypeObject;
    if tp.is_null() {
        return ptr::null_mut();
    }
    let flags = unsafe { (*tp).tp_flags };
    if flags & HAVE_VECTORCALL == 0 {
        return ptr::null_mut();
    }
    let offset = unsafe { (*tp).tp_vectorcall_offset };
    if offset <= 0 {
        return ptr::null_mut();
    }
    let slot =
        unsafe { (callable as *const u8).offset(offset as isize) } as *const *mut std::ffi::c_void;
    unsafe { *slot }
}

/// `callable`'s own vectorcall function, which a call prefers to its type's
/// `tp_call`: that would only unpack the arguments for it.
pub(crate) fn vector_of(callable: *mut PyObject) -> Option<VectorcallFunc> {
    // SAFETY: the caller's `callable` is live.
    let f = unsafe { instance_vectorcall_func(callable) };
    (!f.is_null())
        .then(|| unsafe { std::mem::transmute::<*mut std::ffi::c_void, VectorcallFunc>(f) })
}

/// `PyVectorcall_Function(callable)`: the vectorcall entry point of
/// `callable`, or null if it has none. A type's `tp_vectorcall` is that of
/// the type, which makes instances, and none of theirs.
#[no_mangle]
pub unsafe extern "C" fn PyVectorcall_Function(callable: *mut PyObject) -> *mut std::ffi::c_void {
    if callable.is_null() {
        return ptr::null_mut();
    }
    let own = unsafe { instance_vectorcall_func(callable) };
    // (`Py_TPFLAGS_TYPE_SUBCLASS`)
    if own.is_null() && unsafe { (*(*callable).ob_type).tp_flags } & (1 << 31) != 0 {
        return unsafe { (*callable.cast::<crate::types::PyTypeObject>()).tp_vectorcall };
    }
    own
}

/// Invoke a per-instance `vectorcallfunc` with arguments supplied as a
/// CPython `(args_tuple, kwargs_dict)` pair, translating into the
/// vectorcall convention: a flat `args` array of positionals followed by
/// the keyword values, with `kwnames` a tuple of the keyword names and
/// `nargsf` the positional count.
///
/// # Safety
/// `func` must be a valid `vectorcallfunc`; `callable` non-null.
unsafe fn call_via_vectorcall(
    callable: *mut PyObject,
    func: *mut std::ffi::c_void,
    tuple: *mut PyObject,
    kw: *mut PyObject,
) -> *mut PyObject {
    let f: VectorcallFunc = unsafe { std::mem::transmute(func) };
    let nargs = if tuple.is_null() {
        0
    } else {
        unsafe { crate::containers::PyTuple_Size(tuple) }
    };
    let nargs = if nargs < 0 { 0usize } else { nargs as usize };
    let mut argvec: Vec<*mut PyObject> = Vec::with_capacity(nargs + 4);
    for i in 0..nargs {
        // Borrowed references owned by the tuple (alive across the call).
        argvec.push(unsafe { crate::containers::PyTuple_GetItem(tuple, i as PySsizeT) });
    }
    let mut kwnames: *mut PyObject = ptr::null_mut();
    let mut owned_values: Vec<*mut PyObject> = Vec::new();
    if !kw.is_null() {
        if let Object::Dict(d) = unsafe { crate::object::clone_object(kw) } {
            let items: Vec<(Object, Object)> = d
                .borrow()
                .iter()
                .map(|(k, v)| (k.0.clone(), v.clone()))
                .collect();
            if !items.is_empty() {
                let mut names = Vec::with_capacity(items.len());
                for (k, v) in items {
                    names.push(k);
                    let vp = crate::object::into_owned(v);
                    owned_values.push(vp);
                    argvec.push(vp);
                }
                // Interned like CPython's kwnames (extensions match by
                // pointer identity — see `mirror::enter_intern_scope`).
                let _intern = crate::mirror::enter_intern_scope();
                kwnames = crate::object::into_owned(Object::new_tuple(names));
            }
        }
    }
    let result = unsafe { f(callable, argvec.as_ptr(), nargs, kwnames) };
    for vp in owned_values {
        unsafe { crate::object::Py_DecRef(vp) };
    }
    if !kwnames.is_null() {
        unsafe { crate::object::Py_DecRef(kwnames) };
    }
    result
}

/// `PyObject_Vectorcall(callable, args, nargsf, kwnames)` — fast
/// invocation path.
#[no_mangle]
pub unsafe extern "C" fn PyObject_Vectorcall(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        crate::errors::set_type_error("PyObject_Vectorcall: NULL callable");
        return ptr::null_mut();
    }

    // One of the VM's own functions, by far the commonest: no slot of its
    // type's is C code's.
    if let Some(target) = unsafe { crate::peek::function(callable) } {
        let nargs = nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET;
        return unsafe { call_with(target, args, nargs, kwnames) };
    }
    if kwnames.is_null() {
        let nargs = nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET;
        if let Some(r) = unsafe { crate::leaves::call(callable, args, nargs) } {
            return r;
        }
    }

    // 1) Try the type's vectorcall slot.
    let slot = unsafe { PyVectorcall_Function(callable) };
    if env_flag!("WEAVEPY_TRACE_CALL") {
        let nkw = if kwnames.is_null() {
            0
        } else {
            match unsafe { crate::object::clone_object(kwnames) } {
                Object::Tuple(t) => t.len(),
                _ => 0,
            }
        };
        eprintln!(
            "[TRACE_VEC] nargs={} nkw={} slot_null={}",
            nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET,
            nkw,
            slot.is_null()
        );
    }
    if !slot.is_null() {
        let f: VectorcallFunc = unsafe { std::mem::transmute(slot) };
        return unsafe { f(callable, args, nargsf, kwnames) };
    }

    // 2) One of the VM's own callables: straight to the VM.
    if vm_calls(callable) {
        if let Some(r) = unsafe { call_bound_ext(callable, args, nargsf, kwnames) } {
            return r;
        }
        let nargs = nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET;
        if let Some(r) = unsafe { crate::module::call_from_c(callable, args, nargs, kwnames) } {
            return r;
        }
        // SAFETY: the caller's, which it holds until the call begins.
        let target = unsafe { crate::peek::callee(callable) };
        return unsafe { call_with(&target, args, nargs, kwnames) };
    }

    // 3) Fallback: decode and forward to PyObject_Call. A keyword-less
    //    call forwards a NULL `kwds` (CPython's convention) rather than a
    //    fresh empty dict — extensions branch on `kwds != NULL`.
    if kwnames.is_null() && !env_flag!("WEAVEPY_TRACE_CALL") {
        let nargs = nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET;
        if let Some(r) = unsafe { crate::types::call_class(callable, args, nargs) } {
            return r;
        }
        // (The tuple has the caller's own pointers.)
        let tuple =
            unsafe { crate::containers::_WeavePy_TuplePackFromArray(nargs as PySsizeT, args) };
        if tuple.is_null() {
            return ptr::null_mut();
        }
        let r = unsafe { crate::abstract_::PyObject_Call(callable, tuple, ptr::null_mut()) };
        unsafe { crate::object::Py_DecRef(tuple) };
        return r;
    }
    let (positional, kwargs) = unsafe { decode_vectorcall(args, nargsf, kwnames) };
    let arg_tuple = crate::object::into_owned(Object::new_tuple(positional));
    let kw_dict = if kwargs.is_empty() {
        ptr::null_mut()
    } else {
        crate::object::into_owned(Object::Dict(weavepy_vm::sync::Rc::new(
            weavepy_vm::sync::RefCell::new(kwargs),
        )))
    };
    let result = unsafe { crate::abstract_::PyObject_Call(callable, arg_tuple, kw_dict) };
    unsafe { crate::object::Py_DecRef(arg_tuple) };
    unsafe { crate::object::Py_DecRef(kw_dict) };
    result
}

/// `PyObject_VectorcallDict(callable, args, nargsf, kwdict)` —
/// vectorcall variant where keyword arguments come pre-packed in a
/// dict instead of a tuple of names.
#[no_mangle]
pub unsafe extern "C" fn PyObject_VectorcallDict(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwdict: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        crate::errors::set_type_error("PyObject_VectorcallDict: NULL callable");
        return ptr::null_mut();
    }
    if env_flag!("WEAVEPY_TRACE_CALL") {
        eprintln!("[TRACE_VCDICT] kwdict_null={}", kwdict.is_null());
    }
    // (Nothing but positional arguments, which stay where they are.)
    if kwdict.is_null()
        || unsafe { crate::peek::dict_value(kwdict) }.is_some_and(|d| d.borrow().is_empty())
    {
        return unsafe { PyObject_Vectorcall(callable, args, nargsf, ptr::null_mut()) };
    }
    let nargs = (nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET) as usize;
    let positional = unsafe { collect_positional(args, nargs) };
    let arg_tuple = crate::object::into_owned(Object::new_tuple(positional));
    let result = unsafe { crate::abstract_::PyObject_Call(callable, arg_tuple, kwdict) };
    unsafe { crate::object::Py_DecRef(arg_tuple) };
    result
}

/// `PyVectorcall_Call(callable, tuple, kw)` — forward a `(args, kwargs)`
/// pair through the vectorcall protocol.
///
/// CPython types that opt into vectorcall set `tp_call = PyVectorcall_Call`
/// and store the real `vectorcallfunc` per instance. We therefore read
/// that per-instance function and invoke it directly. Falling back to
/// `PyObject_Call` here (the previous behaviour) re-entered the same
/// `tp_call` slot and recursed without bound (numpy's
/// `_ArrayFunctionDispatcher`, called as `ones(...)`, overflowed the
/// stack). Only when the callable exposes no vectorcall do we forward to
/// the generic call machinery.
#[no_mangle]
pub unsafe extern "C" fn PyVectorcall_Call(
    callable: *mut PyObject,
    tuple: *mut PyObject,
    kw: *mut PyObject,
) -> *mut PyObject {
    if callable.is_null() {
        crate::errors::set_type_error("PyVectorcall_Call: NULL callable");
        return ptr::null_mut();
    }
    if env_flag!("WEAVEPY_TRACE_CALL") {
        eprintln!("[TRACE_PYVCALL] kw_null={}", kw.is_null());
    }
    let func = unsafe { instance_vectorcall_func(callable) };
    if !func.is_null() {
        return unsafe { call_via_vectorcall(callable, func, tuple, kw) };
    }
    unsafe { crate::abstract_::PyObject_Call(callable, tuple, kw) }
}

/// `PyObject_VectorcallMethod(name, args, nargsf, kwnames)` —
/// equivalent to `getattr(args[0], name)(*args[1:], **kw)`.
#[no_mangle]
pub unsafe extern "C" fn PyObject_VectorcallMethod(
    name: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    if name.is_null() || args.is_null() {
        crate::errors::set_type_error("PyObject_VectorcallMethod: NULL argument");
        return ptr::null_mut();
    }
    let nargs = (nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET) as usize;
    if nargs == 0 {
        crate::errors::set_type_error("PyObject_VectorcallMethod: empty args");
        return ptr::null_mut();
    }
    if unsafe { *args }.is_null() {
        return ptr::null_mut();
    }
    let name = unsafe { crate::peek::Arg::new(name) };
    unsafe { call_method(&name, args, nargs, kwnames) }
}

/// The arguments of a call, kept on the stack where they are few.
pub(crate) struct Args {
    few: [std::mem::MaybeUninit<Object>; Self::FEW],
    /// How many of `few` are set, all of them if `more` isn't empty.
    n: usize,
    more: Vec<Object>,
}

impl Args {
    const FEW: usize = 8;

    /// `n` arguments, each made by `arg` from its place.
    #[inline]
    pub(crate) fn collect(n: usize, arg: impl Fn(usize) -> Object) -> Self {
        let mut args = Self {
            few: [const { std::mem::MaybeUninit::uninit() }; Self::FEW],
            n: 0,
            more: Vec::new(),
        };
        if n > Self::FEW {
            args.more = (0..n).map(arg).collect();
            return args;
        }
        for k in 0..n {
            args.few[k].write(arg(k));
            args.n = k + 1;
        }
        args
    }
}

impl std::ops::Deref for Args {
    type Target = [Object];
    #[inline]
    fn deref(&self) -> &[Object] {
        if self.more.is_empty() {
            // SAFETY: the first `n` are set.
            unsafe { std::slice::from_raw_parts(self.few.as_ptr().cast(), self.n) }
        } else {
            &self.more
        }
    }
}

impl Drop for Args {
    #[inline]
    fn drop(&mut self) {
        for v in &mut self.few[..self.n] {
            // SAFETY: set, and dropped once.
            unsafe { v.assume_init_drop() };
        }
    }
}

/// Call `target`, one of the VM's own callables, on what C passes.
///
/// # Safety
/// As [`PyObject_Vectorcall`]'s, for a count with no flag.
#[inline]
unsafe fn call_with(
    target: &Object,
    args: *const *mut PyObject,
    nargs: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    let arg = |k| unsafe { crate::object::clone_object(*args.add(k)) };
    let result = if kwnames.is_null() {
        call_vm(target, None, nargs, &[], arg)
    } else {
        match unsafe { crate::object::clone_object(kwnames) } {
            Object::Tuple(names) => call_vm(target, None, nargs, &names, arg),
            _ => call_vm(target, None, nargs, &[], arg),
        }
    };
    unsafe { sync_sizes(args, nargs) };
    result
}

/// Whether `callable` is one of the VM's own, or an object of a class of
/// Python's: the VM calls it, not a slot of its type.
#[inline]
fn vm_calls(callable: *mut PyObject) -> bool {
    crate::object::is_weavepy_owned(callable)
        && crate::types::known_flags(unsafe { (*callable).ob_type }) & crate::types::tyflag::INLINE
            == 0
}

/// The names of a call's keywords, `kwnames` a tuple of them or null.
unsafe fn names_of(kwnames: *mut PyObject) -> Object {
    if kwnames.is_null() {
        Object::None
    } else {
        unsafe { crate::object::clone_object(kwnames) }
    }
}

/// Call `target`, with `recv` ahead of the arguments if it's a method found
/// on a class: `nargs` positional arguments and then the value of each of
/// `names`, all made by `arg` from their place.
///
/// (`target` may be one that only C holds, which what runs may let go of:
/// it's held here before anything does.)
pub(crate) fn call_vm(
    target: &Object,
    recv: Option<&Object>,
    nargs: usize,
    names: &[Object],
    arg: impl Fn(usize) -> Object + Copy,
) -> *mut PyObject {
    use weavepy_vm::VectorCallee;
    fn callee<'a>(target: &'a Object, recv: Option<&'a Object>) -> Option<VectorCallee<'a>> {
        match recv {
            Some(recv) => VectorCallee::method(target, recv),
            None => VectorCallee::of(target),
        }
    }
    if let Some(leaf) = callee(target, recv) {
        let kept = crate::interp::with_interp_mut(|interp| {
            // (Which runs no code but its own, and lets go of nothing.)
            if let Some(v) = interp.call_vector_leaf(leaf, nargs, names, arg) {
                return Some(Ok(v));
            }
            let held = target.clone();
            interp.call_vector_kept(callee(&held, recv)?, nargs, names, arg)
        });
        if let Some(Some(result)) = kept {
            return crate::abstract_::hand_result(result);
        }
    } else if names.is_empty() {
        let body = |interp: &mut weavepy_vm::Interpreter| {
            let held = target.clone();
            interp.call_native_body(&held, recv, nargs, arg)
        };
        // (A method of a text's, given texts and numbers, runs no code and
        // sees no list.)
        let plain = |o: &Object| {
            matches!(
                o,
                Object::Str(_) | Object::Int(_) | Object::Bool(_) | Object::None
            )
        };
        let of_text = match (target, recv) {
            (Object::BoundMethod(bm), None) => matches!(bm.receiver, Object::Str(_)),
            (_, recv) => matches!(recv, Some(Object::Str(_))),
        };
        let ran = if of_text && nargs <= 3 && (0..nargs).all(|k| plain(&arg(k))) {
            crate::interp::with_interp_quietly(body)
        } else {
            crate::interp::with_interp_mut(body)
        };
        if let Some(Some(result)) = ran {
            return crate::abstract_::hand_result(result);
        }
    }
    let target = match recv {
        Some(recv) => Object::BoundMethod(weavepy_vm::sync::Rc::new(
            weavepy_vm::object::BoundMethod::new(recv.clone(), target.clone()),
        )),
        None => target.clone(),
    };
    if names.is_empty() {
        return crate::abstract_::invoke_callable(target, &Args::collect(nargs, arg), &[]);
    }
    let positional = (0..nargs).map(arg).collect();
    let values = (0..names.len()).map(|k| arg(nargs + k)).collect();
    let ran = crate::interp::with_interp_mut(|interp| {
        interp.call_function_vector(&target, positional, names, values)
    });
    let (positional, values): (Vec<Object>, Vec<Object>) = match ran {
        Some(Ok(result)) => return crate::abstract_::hand_result(result),
        Some(Err(given)) => given,
        None => {
            crate::errors::set_type_error("PyObject_Vectorcall: no active interpreter");
            return ptr::null_mut();
        }
    };
    let kwargs: Vec<_> = names.iter().map(Object::to_str).zip(values).collect();
    crate::abstract_::invoke_callable(target, &positional, &kwargs)
}

/// `callable(*args, **kwargs)` of a tuple and a dictionary, for one of the
/// VM's own callables. `None`, with nothing done, for anything else.
///
/// # Safety
/// `callable` must be live, and `args` and `kwargs` null or live.
pub(crate) unsafe fn call_unpacked(
    callable: *mut PyObject,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> Option<*mut PyObject> {
    if !vm_calls(callable) {
        return None;
    }
    // The tuple's pointers, which the caller's reference to it keeps.
    let items: &[*mut PyObject] = if args.is_null() {
        &[]
    } else if ptr::eq(
        unsafe { (*args).ob_type },
        crate::types::PyTuple_Type.as_ptr(),
    ) {
        unsafe { crate::bare::pointers(args) }
    } else {
        return None;
    };
    if items.iter().any(|p| p.is_null()) {
        return None;
    }
    let item = |k: usize| unsafe { crate::object::clone_object(items[k]) };
    if kwargs.is_null() {
        let none = ptr::null_mut();
        let r = unsafe { crate::module::call_from_c(callable, items.as_ptr(), items.len(), none) };
        if r.is_some() {
            return r;
        }
        let target = unsafe { crate::peek::callee(callable) };
        return Some(call_vm(&target, None, items.len(), &[], item));
    }
    let target = unsafe { crate::peek::callee(callable) };
    unsafe { call_keywords(&target, None, items, kwargs) }
}

/// `target(*items, **kwargs)`, with `recv` ahead as [`call_vm`] has it.
/// `None`, with nothing done, if `kwargs` isn't a dictionary with strings
/// for its keys.
///
/// # Safety
/// `items` must be live pointers, and `kwargs` live.
unsafe fn call_keywords(
    target: &Object,
    recv: Option<&Object>,
    items: &[*mut PyObject],
    kwargs: *mut PyObject,
) -> Option<*mut PyObject> {
    let given = unsafe { crate::peek::Arg::new(kwargs) };
    let Object::Dict(given) = &*given else {
        return None;
    };
    let (names, values) = {
        let given = given.borrow();
        if !given.iter().all(|(k, _)| matches!(k.0, Object::Str(_))) {
            return None;
        }
        let names: Vec<Object> = given.iter().map(|(k, _)| k.0.clone()).collect();
        let values: Vec<Object> = given.iter().map(|(_, v)| v.clone()).collect();
        (names, values)
    };
    Some(call_vm(target, recv, items.len(), &names, |k| {
        match k.checked_sub(items.len()) {
            Some(k) => values[k].clone(),
            None => unsafe { crate::object::clone_object(items[k]) },
        }
    }))
}

/// `target(*args, **kwargs)`, `target` one of the VM's own callables, with
/// `recv` ahead as [`call_vm`] has it. `None`, with nothing done, for
/// arguments that aren't a tuple and a dictionary with strings for its keys.
///
/// # Safety
/// `args` and `kwargs` must be null or live.
pub(crate) unsafe fn call_spread(
    target: &Object,
    recv: Option<&Object>,
    args: *mut PyObject,
    kwargs: *mut PyObject,
) -> Option<*mut PyObject> {
    let tuple = crate::types::PyTuple_Type.as_ptr();
    let items: &[*mut PyObject] = if args.is_null() {
        &[]
    } else if ptr::eq(unsafe { (*args).ob_type }, tuple) {
        unsafe { crate::bare::pointers(args) }
    } else {
        return None;
    };
    if items.iter().any(|p| p.is_null()) {
        return None;
    }
    if !kwargs.is_null() {
        return unsafe { call_keywords(target, recv, items, kwargs) };
    }
    let item = |k: usize| unsafe { crate::object::clone_object(items[k]) };
    Some(call_vm(target, recv, items.len(), &[], item))
}

/// Tell C the sizes of the containers among a call's arguments, which the
/// call may have changed.
///
/// # Safety
/// `args` must hold `nargs` pointers, null or live.
pub(crate) unsafe fn sync_sizes(args: *const *mut PyObject, nargs: usize) {
    for i in 0..nargs {
        let arg = unsafe { *args.add(i) };
        if !arg.is_null()
            && arg != crate::singletons::none_ptr()
            && !crate::mirror::is_leaf_type(unsafe { (*arg).ob_type })
        {
            unsafe { crate::mirror::sync_container_size(arg) };
        }
    }
}

/// A call of `callable`, one of the VM's own, when that is a method that
/// binds an extension's function object: the function called on the receiver
/// and the arguments as C has them, as CPython's `method_vectorcall` does.
/// `None`, with nothing done, for anything else.
///
/// # Safety
/// As [`PyObject_Vectorcall`]'s.
unsafe fn call_bound_ext(
    callable: *mut PyObject,
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> Option<*mut PyObject> {
    const FEW: usize = 8;
    if !ptr::eq(
        unsafe { (*callable).ob_type },
        crate::types::PyMethod_Type.as_ptr(),
    ) {
        return None;
    }
    let (func, this) = unsafe {
        let mo = &*callable.cast::<crate::layout::PyMethodObject>();
        (mo.im_func, mo.im_self)
    };
    let calls_it = matches!(
        unsafe { &(*crate::mirror::prefix_of(callable)).obj },
        Object::BoundMethod(bm) if !bm.redispatch_descriptor
    );
    if func.is_null() || this.is_null() || !calls_it {
        return None;
    }
    let f = vector_of(func)?;
    let nargs = nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET;
    let total = nargs
        + if kwnames.is_null() {
            0
        } else {
            unsafe { (*kwnames.cast::<crate::layout::PyVarObject>()).ob_size as usize }
        };
    let mut few = [ptr::null_mut(); FEW + 1];
    let mut more = Vec::new();
    let all: &mut [*mut PyObject] = if total <= FEW {
        &mut few[..=total]
    } else {
        more.resize(total + 1, ptr::null_mut());
        &mut more
    };
    all[0] = this;
    if total > 0 {
        unsafe { ptr::copy_nonoverlapping(args, all.as_mut_ptr().add(1), total) };
    }
    // (The call may let go of the method.)
    unsafe {
        crate::object::Py_IncRef(callable);
        let r = f(func, all.as_ptr(), nargs + 1, kwnames);
        crate::object::Py_DecRef(callable);
        Some(r)
    }
}

/// `args[0].name(*args[1:])`, with the values of `kwnames` after those.
///
/// # Safety
/// `args` must hold `nargs` live pointers, one at least, and then one for
/// each of `kwnames`.
unsafe fn call_method(
    name: &Object,
    args: *const *mut PyObject,
    nargs: usize,
    kwnames: *mut PyObject,
) -> *mut PyObject {
    let receiver = unsafe { *args };
    if kwnames.is_null() {
        if let Some(r) =
            unsafe { crate::leaves::call_method(receiver, name, args.add(1), nargs - 1) }
        {
            return r;
        }
    }
    // (An object with nothing of C's in it has no method of C's either.)
    let boxed = unsafe { crate::peek::instance_of(receiver) }
        .filter(|_| unsafe { crate::peek::is_boxed(receiver) });
    if boxed.is_none() {
        if let Some(r) = unsafe { call_ext_method(receiver, name, args, nargs, kwnames) } {
            return r;
        }
    }
    if boxed.is_some()
        || crate::object::is_weavepy_owned(receiver)
        || unsafe { crate::direct::is(receiver) }
    {
        let recv = match boxed {
            Some(recv) => recv.clone(),
            None => unsafe { crate::object::clone_object(receiver) },
        };
        let arg = |k| unsafe { crate::object::clone_object(*args.add(k + 1)) };
        // A method of the class's in Python, called on the object with no
        // bound method made; and a built-in's, bound but not sent to C and
        // back.
        let found = match weavepy_vm::Interpreter::method_quick(&recv, name) {
            Some(f) => Some((f, true)),
            None if matches!(recv, Object::Instance(_) | Object::Foreign(_)) => None,
            None => match weavepy_vm::Interpreter::optional_attr_quick(&recv, name) {
                Some(Some(f @ (Object::BoundMethod(_) | Object::Builtin(_)))) => Some((f, false)),
                _ => None,
            },
        };
        if let Some((f, method)) = found {
            let names = unsafe { names_of(kwnames) };
            let names: &[Object] = match &names {
                Object::Tuple(items) => items,
                _ => &[],
            };
            let result = call_vm(&f, method.then_some(&recv), nargs - 1, names, arg);
            unsafe { sync_sizes(args, nargs) };
            return result;
        }
    }
    let method = crate::abstract_::getattr_named(receiver, name);
    if method.is_null() {
        return ptr::null_mut();
    }
    let result = unsafe { PyObject_Vectorcall(method, args.add(1), nargs - 1, kwnames) };
    unsafe { crate::object::Py_DecRef(method) };
    // `receiver.method(...)` may change the receiver (`s.add(x)`), which
    // isn't one of the arguments.
    unsafe { crate::mirror::sync_container_size(receiver) };
    result
}

/// [`call_method`] of a method that the type of `receiver`, an extension's
/// own, holds, one from its method table or a function object (Cython's):
/// called on the arguments as they are, the receiver first. `None`, with
/// nothing done, for anything else.
///
/// # Safety
/// As [`call_method`]'s.
unsafe fn call_ext_method(
    receiver: *mut PyObject,
    name: &Object,
    args: *const *mut PyObject,
    nargs: usize,
    kwnames: *mut PyObject,
) -> Option<*mut PyObject> {
    let Object::Str(name) = name else {
        return None;
    };
    let tp = unsafe { (*receiver).ob_type };
    let class = unsafe { crate::types::bridge_ref(tp) }?;
    if (class.c_ext_ptr.get() != tp as usize && !class.from_c_spec.get())
        || !crate::foreign::plain_getattr(tp as usize)
    {
        return None;
    }
    let found = unsafe { crate::wave5::type_lookup(tp, class, name) };
    if found.is_null() {
        return None;
    }
    let ty = unsafe { (*found).ob_type };
    if ptr::eq(ty, crate::types::PyCFunction_Type.as_ptr()) && vm_calls(found) {
        // (One that binds: a function that the class merely holds isn't
        // called on the receiver.)
        let binds = matches!(
            unsafe { &(*crate::mirror::prefix_of(found)).obj },
            Object::Builtin(f) if f.binds_instance
        );
        if !binds {
            return None;
        }
        if let Some(r) = unsafe { crate::module::call_from_c(found, args, nargs, kwnames) } {
            return Some(r);
        }
        // A method of the built-in type that it derives from.
        // SAFETY: as above; the class keeps `found`.
        let f = unsafe { (*crate::mirror::prefix_of(found)).obj.clone() };
        if kwnames.is_null() {
            let recv = unsafe { crate::object::clone_object(receiver) };
            let arg = |k| unsafe { crate::object::clone_object(*args.add(k + 1)) };
            let ran = crate::interp::with_interp_mut(|interp| {
                interp.call_native_body(&f, Some(&recv), nargs - 1, arg)
            });
            if let Some(Some(result)) = ran {
                let result = crate::abstract_::hand_result(result);
                unsafe { sync_sizes(args, nargs) };
                return Some(result);
            }
        }
        return None;
    }
    let of = unsafe { crate::types::bridge_ref(ty) }?;
    if of.c_method_descr.get() == 0 {
        return None;
    }
    let f = vector_of(found)?;
    unsafe {
        crate::object::Py_IncRef(found);
        let r = f(found, args, nargs, kwnames);
        crate::object::Py_DecRef(found);
        Some(r)
    }
}

/// `args[0].name(*args[1:])`, `name` a C string: what `PyObject_CallMethod`
/// comes down to, in `varargs.c`.
///
/// # Safety
/// `name` must be a C string, and `args` hold `nargs` live pointers, one at
/// least.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_CallMethodNamed(
    name: *const std::os::raw::c_char,
    args: *const *mut PyObject,
    nargs: usize,
) -> *mut PyObject {
    let name = crate::names::of(unsafe { std::ffi::CStr::from_ptr(name) });
    unsafe { call_method(&name, args, nargs, ptr::null_mut()) }
}

unsafe fn decode_vectorcall(
    args: *const *mut PyObject,
    nargsf: usize,
    kwnames: *mut PyObject,
) -> (Vec<Object>, weavepy_vm::object::DictData) {
    let nargs = (nargsf & !PY_VECTORCALL_ARGUMENTS_OFFSET) as usize;
    let positional = unsafe { collect_positional(args, nargs) };
    let kwargs = if kwnames.is_null() {
        weavepy_vm::object::DictData::default()
    } else {
        unsafe { kwnames_to_dict(kwnames, args, nargs) }
    };
    (positional, kwargs)
}

/// Decode the `nargs` positional arguments at `args[0..nargs]`.
///
/// `PY_VECTORCALL_ARGUMENTS_OFFSET` deliberately plays no part here: it
/// concerns only the scratch slot at `args[-1]`, never the index of the
/// first real argument (see the module docs).
unsafe fn collect_positional(args: *const *mut PyObject, nargs: usize) -> Vec<Object> {
    if args.is_null() || nargs == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(nargs);
    for i in 0..nargs {
        let p = unsafe { *args.add(i) };
        if p.is_null() {
            out.push(Object::None);
        } else {
            out.push(unsafe { crate::object::clone_object(p) });
        }
    }
    out
}

/// Decode keyword arguments: their values sit at `args[nargs..nargs+nkw]`,
/// immediately after every positional, with the names in the `kwnames`
/// tuple.
unsafe fn kwnames_to_dict(
    kwnames: *mut PyObject,
    args: *const *mut PyObject,
    nargs: usize,
) -> weavepy_vm::object::DictData {
    let mut out = weavepy_vm::object::DictData::default();
    if kwnames.is_null() {
        return out;
    }
    let names = unsafe { crate::object::clone_object(kwnames) };
    let names_vec = match names {
        Object::Tuple(items) => items.iter().cloned().collect::<Vec<_>>(),
        _ => return out,
    };
    for (i, name) in names_vec.into_iter().enumerate() {
        let p = unsafe { *args.add(nargs + i) };
        let value = if p.is_null() {
            Object::None
        } else {
            unsafe { crate::object::clone_object(p) }
        };
        out.insert(DictKey(name), value);
    }
    out
}

/// `PyObject_CallOneArg2(callable, arg)` — alternative entry point
/// extensions sometimes hit (CPython has it as a `_PyObject_CallOneArg`
/// internal). We forward to the single-arg path.
#[no_mangle]
pub unsafe extern "C" fn PyObject_CallOneArg2(
    callable: *mut PyObject,
    arg: *mut PyObject,
) -> *mut PyObject {
    unsafe { crate::abstract_::PyObject_CallOneArg(callable, arg) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nargs_strips_offset_bit() {
        assert_eq!(unsafe { PyVectorcall_NARGS(3) }, 3);
        assert_eq!(
            unsafe { PyVectorcall_NARGS(3 | PY_VECTORCALL_ARGUMENTS_OFFSET) },
            3
        );
    }
}
