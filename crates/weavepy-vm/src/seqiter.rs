//! The builtin `map`, `filter`, and `zip` types, and `enumerate` over a
//! source only the interpreter can step.
//!
//! CPython implements these in C: an exact instance is a small native
//! object whose `__next__` pushes no Python frame. WeavePy's exact
//! instances are [`Object::LazyIter`]s of the matching
//! [`LazyIterKind`], built and stepped here without running any Python
//! code of their own, so `for x in map(f, xs)` costs one call of `f` per
//! item. A subclass instance (`class M(map)`) is a `PyInstance` whose
//! native payload is such an adapter; the type's methods below serve
//! both forms, and a subclass's own `__next__` overrides them as usual.

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::builtin_types::{builtin_types, BuiltinTypes};
use crate::error::{type_error, value_error, RuntimeError};
use crate::object::{BuiltinFn, DictData, DictKey, LazyIterKind, Object, PyIterator, PyLazyIter};
use crate::types::{PyInstance, TypeObject};
use crate::{Interpreter, LeafKind};

mod quiet;
#[cfg(feature = "jit")]
pub(crate) use quiet::ends_quietly;
pub(crate) use quiet::{cursor_step, dies_quietly, drops_quietly, steps_quietly};

/// Which builtin adapter type a class is (or derives from).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeqType {
    Map,
    Filter,
    Zip,
}

impl SeqType {
    fn name(self) -> &'static str {
        match self {
            SeqType::Map => "map",
            SeqType::Filter => "filter",
            SeqType::Zip => "zip",
        }
    }

    fn type_object(self) -> Rc<TypeObject> {
        let bt = builtin_types();
        match self {
            SeqType::Map => bt.map_.clone(),
            SeqType::Filter => bt.filter_.clone(),
            SeqType::Zip => bt.zip_.clone(),
        }
    }

    /// The exact type `ty` is, if it is one of these.
    pub(crate) fn of_exact(ty: &Rc<TypeObject>) -> Option<Self> {
        let bt = builtin_types();
        if Rc::ptr_eq(ty, &bt.map_) {
            Some(SeqType::Map)
        } else if Rc::ptr_eq(ty, &bt.filter_) {
            Some(SeqType::Filter)
        } else if Rc::ptr_eq(ty, &bt.zip_) {
            Some(SeqType::Zip)
        } else {
            None
        }
    }

    /// The adapter type `ty` is or derives from, if any.
    fn of_class(ty: &Rc<TypeObject>) -> Option<Self> {
        let bt = builtin_types();
        if ty.is_subclass_of(&bt.map_) {
            Some(SeqType::Map)
        } else if ty.is_subclass_of(&bt.filter_) {
            Some(SeqType::Filter)
        } else if ty.is_subclass_of(&bt.zip_) {
            Some(SeqType::Zip)
        } else {
            None
        }
    }
}

fn lazy(kind: LazyIterKind) -> Object {
    Object::LazyIter(Rc::new(PyLazyIter::new(kind)))
}

/// The `zip` over `iters` as they stand (tier 2 rebuilding the one a
/// compiled loop stands for).
pub(crate) fn zip_over(iters: Vec<Object>) -> Object {
    lazy(LazyIterKind::Zip {
        iters,
        strict: false,
        result: None,
        spare: None,
        held: Vec::new(),
        distinct: None,
    })
}

/// `enumerate`'s object over the instance iterator `source`, its next
/// count `count`.
#[cfg(feature = "jit")]
pub(crate) fn enumerate_over(source: Object, count: i64) -> Object {
    lazy(LazyIterKind::Enumerate {
        source,
        count,
        count_big: None,
    })
}

/// `map(func, it)` over one iterator already made.
#[cfg(feature = "jit")]
pub(crate) fn lazy_map1(func: Object, it: Object) -> Object {
    lazy(LazyIterKind::Map {
        func,
        iters: vec![it],
        strict: false,
    })
}

/// `iter(obj)` for a constructor argument when it needs no interpreter:
/// an iterator is its own iterator, and the native containers build
/// theirs directly. `None` for anything that might run Python code.
pub(crate) fn pure_iter(obj: &Object) -> Option<Object> {
    match obj {
        Object::Iter(_) | Object::Generator(_) | Object::LazyIter(_) => Some(obj.clone()),
        Object::List(_)
        | Object::Tuple(_)
        | Object::Str(_)
        | Object::Range(_)
        | Object::Dict(_)
        | Object::Set(_)
        | Object::FrozenSet(_)
        | Object::Bytes(_)
        | Object::ByteArray(_)
        | Object::DictView(_)
        | Object::MappingProxy(_)
        | Object::MemoryView(_) => Some(Object::Iter(Rc::new(RefCell::new(obj.make_iter().ok()?)))),
        // A list or tuple subclass inheriting `__iter__` (a named tuple's
        // `_asdict`, `dict(zip(self._fields, self))`): its value's iterator,
        // as `h_get_iter` makes it.
        Object::Instance(inst) => {
            let native @ (Object::List(_) | Object::Tuple(_)) = (match inst.native.get() {
                Some(native) => native,
                None => return container_iter(obj),
            }) else {
                return container_iter(obj);
            };
            let cls = inst.cls_raw();
            if cls.native_kind.get() != 0
                || cls.c_ext_ptr.get() != 0
                || !cls.dunder(crate::types::Dunder::Iter).builtin_owner()
                || cls.instances_need_finalize()
            {
                return None;
            }
            Some(Object::Iter(Rc::new(RefCell::new(
                native.make_iter().ok()?,
            ))))
        }
        _ => None,
    }
}

/// `iter(v)` of an array, a deque, an `OrderedDict` or a view of one, or an
/// instance of another class over a built-in container, whose class keeps
/// the native `__iter__`: its iterator, made with no code run, and that of
/// an instance whose class's Python `__iter__` runs none either (see
/// [`Interpreter::user_iter`]). `None` for anything else.
fn container_iter(v: &Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    if let Some(payload) = plain_payload(v) {
        // (One with a `__del__` must live as long as its iterator.)
        if inst.cls_raw().instances_need_finalize() {
            return None;
        }
        return Some(Object::Iter(Rc::new(RefCell::new(
            payload.make_iter().ok()?,
        ))));
    }
    if let Some(it) = crate::stdlib::collections_native::deque_iter_lane(v) {
        return Some(it);
    }
    // (A tracer would see an array's `__iter__` run.)
    if !crate::trace::any_observers_active() {
        if let Some(it) = crate::stdlib::struct_mod::array_iter_lane(v) {
            return Some(it);
        }
    }
    let d = inst.class_dunder(crate::types::Dunder::Iter);
    if d.is_function() {
        // SAFETY: the running thread's interpreter; what it makes needs no
        // code run.
        return unsafe { &*crate::vm_singletons::current_interpreter_ptr()? }.user_iter(v);
    }
    if d.present() {
        return crate::stdlib::collections_odict::iter_lane(v);
    }
    None
}

/// `reversed(v)` of an instance of a class over a built-in sequence or
/// dict that keeps what its base reverses by, or of a deque: made with no
/// code run. `None` for anything else.
pub(crate) fn instance_reversed(v: &Object) -> Option<Object> {
    let Object::Instance(inst) = v else {
        return None;
    };
    let cls = inst.cls_raw();
    if let Some(payload) = plain_payload(v) {
        let bt = builtin_types();
        let (base, own) = match payload {
            Object::List(_) => (&bt.list_, true),
            Object::Dict(_) => (&bt.dict_, true),
            Object::Tuple(_) => (&bt.tuple_, false),
            Object::Str(_) => (&bt.str_, false),
            _ => return None,
        };
        let from_base = |name: &str| matches!(cls.lookup_with_owner(name), Some((_, owner)) if Rc::ptr_eq(&owner, base));
        // (A tuple or a string has no `__reversed__`: its items by their
        // places.)
        let plain = cls.memo_verdict(crate::types::Verdict::ReversePlain, "", || {
            if own {
                from_base("__reversed__")
            } else {
                cls.lookup("__reversed__").is_none() && from_base("__getitem__")
            }
        });
        if !plain || cls.instances_need_finalize() {
            return None;
        }
        return crate::builtins::b_reversed(std::slice::from_ref(payload)).ok();
    }
    if let Some(n) = crate::stdlib::struct_mod::array_native_len(inst) {
        return crate::seqiter_at(v, true, n as i64 - 1);
    }
    crate::stdlib::collections_native::deque_reversed_lane(v)
        .or_else(|| crate::stdlib::collections_odict::reversed_lane(v))
}

/// Whether `e` is a `StopIteration` (or a subclass's) being raised.
pub(crate) fn is_stop_iteration(e: &RuntimeError) -> bool {
    matches!(e, RuntimeError::PyException(exc) if is_stop_iteration_exc(exc))
}

/// [`is_stop_iteration`], of the exception itself.
pub(crate) fn is_stop_iteration_exc(exc: &crate::error::PyException) -> bool {
    matches!(&exc.instance,
        Object::Instance(i) if i.cls_raw().is_subclass_of(&builtin_types().stop_iteration))
}

/// `"argument 1"` / `"arguments 1-N"`: the strict-mode mismatch wording.
fn arg_range(count: usize) -> String {
    if count == 1 {
        "argument 1".to_owned()
    } else {
        format!("arguments 1-{count}")
    }
}

impl Interpreter {
    /// `next(it)` for an adapter's source: a native iterator steps in
    /// place, anything else through the iterator protocol. A `StopIteration`
    /// that says something comes back as an error, for the adapter's
    /// consumer (see [`Interpreter::iter_step`]).
    #[inline]
    pub(crate) fn seq_step_source(
        &mut self,
        it: &Object,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<Object>, RuntimeError> {
        if let Object::Iter(c) = it {
            let mut cur = c.borrow_mut();
            // (A list's, tuple's or range's cursor with an item left: the
            // item, in one view; the end and every other cursor, the full
            // step.)
            if let Some(v) = cur.pure_next() {
                return Ok(Some(v));
            }
            if let Some(v) = cur.pure_peek() {
                cur.pure_skip();
                return Ok(Some(v));
            }
            return cur.next_value_checked();
        }
        self.iter_step(it, globals)
    }

    /// `func(*args)` for a native driver's callback of several arguments
    /// (`map(f, xs, ys)`, `reduce`, `starmap`, `accumulate`): a Python
    /// function or a method bound to one in the activation its last call
    /// left (see [`Self::lean_callback`]), else the full call.
    pub(crate) fn callback_call(
        &mut self,
        func: &Object,
        args: Vec<Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Object, RuntimeError> {
        #[cfg(feature = "jit")]
        let args = {
            let (f, recv) = match func {
                Object::Function(f) => (Some(f), None),
                Object::BoundMethod(bm) if !bm.redispatch_descriptor => match &bm.function {
                    Object::Function(f) => (Some(f), Some(&bm.receiver)),
                    _ => (None, None),
                },
                _ => (None, None),
            };
            match f {
                Some(f) => match (<[Object; 2]>::try_from(args), recv) {
                    (Ok(args), None) => match self.lean_callback(f, args) {
                        Ok(r) => return r,
                        Err(args) => Vec::from(args),
                    },
                    (Ok([a, b]), Some(recv)) => match self.lean_callback(f, [recv.clone(), a, b]) {
                        Ok(r) => return r,
                        Err([_, a, b]) => vec![a, b],
                    },
                    (Err(args), None) => match <[Object; 3]>::try_from(args) {
                        Ok(args) => match self.lean_callback(f, args) {
                            Ok(r) => return r,
                            Err(args) => Vec::from(args),
                        },
                        Err(args) => args,
                    },
                    (Err(args), Some(_)) => args,
                },
                None => args,
            }
        };
        self.call(func, &args, &[], globals)
    }

    /// The next item of an adapter's source where taking it runs no code
    /// that could reach the adapter: [`quiet_source_step`]'s, or that of
    /// an instance whose class's Python `__next__` evaluates frameless
    /// (see [`Self::leaf_python_step`]). `None`, nothing consumed, for
    /// anything else, the end included (the source's full step answers
    /// it). The caller holds no view of the adapter's state.
    fn quiet_item(&self, src: &Object) -> Option<Object> {
        match src {
            Object::Instance(inst) => match self.leaf_python_step_with(src, inst, false) {
                Some(v) => v,
                None => quiet_source_step(src),
            },
            Object::Iter(_) => quiet_source_step(src),
            _ => None,
        }
    }

    /// The pair of a two-source `zip` or an `enumerate` over an instance
    /// that iterates by a Python `__next__` (see [`Self::quiet_item`]),
    /// the first item held where the second source needs the general step
    /// (which finishes with it, as it holds an item it took before the
    /// second ended). `None` for any other adapter.
    pub(crate) fn lazy_python_pair(&self, l: &PyLazyIter) -> Option<(Object, Object)> {
        let instance = |o: &Object| matches!(o, Object::Instance(_));
        // SAFETY: the view ends with the copy, before anything steps.
        let (a, b, x) = match unsafe { l.state.peek_mut() }? {
            LazyIterKind::Zip {
                iters,
                strict: false,
                held,
                ..
            } if held.len() <= 1 => match iters.as_slice() {
                [a, b] if instance(a) || instance(b) => (a.clone(), b.clone(), held.pop()),
                _ => return None,
            },
            LazyIterKind::Enumerate {
                source,
                count,
                count_big: None,
            } if instance(source) && *count < i64::MAX => {
                let source = source.clone();
                let v = self.quiet_item(&source)?;
                // SAFETY: a view of its own: the step is over.
                if let LazyIterKind::Enumerate { count, .. } = unsafe { l.state.peek_mut() }? {
                    let i = *count;
                    *count += 1;
                    return Some((Object::Int(i), v));
                }
                return None;
            }
            _ => return None,
        };
        let x = match x {
            Some(x) => x,
            None => self.quiet_item(&a)?,
        };
        if let Some(y) = self.quiet_item(&b) {
            return Some((x, y));
        }
        // SAFETY: as above.
        if let LazyIterKind::Zip { held, .. } = unsafe { l.state.peek_mut() }? {
            held.push(x);
        }
        None
    }

    /// The step of a `map` whose source gives its next item only by its
    /// own step (an `enumerate`, another adapter), where neither runs code:
    /// the item taken, and put back ahead of the source for a call that
    /// declines after all.
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn map_taken_step(&self, func: &Object, src: &mut Object) -> Option<Option<Object>> {
        let Some(v) = self.quiet_step(src)? else {
            return Some(None);
        };
        match self.pure_callback_fn(func, std::slice::from_ref(&v), true) {
            Some(r) => {
                self.release_item(v);
                Some(Some(r))
            }
            None => {
                put_ahead(src, v);
                None
            }
        }
    }

    /// [`Self::map_taken_step`] of `l`, a `map` over one source, for a
    /// compiled loop: `None` where the general step goes on.
    #[cfg(feature = "jit")]
    pub(crate) fn map_settled_step(&self, l: &PyLazyIter) -> Option<Option<Object>> {
        // SAFETY: nothing the step runs reaches the adapter.
        let LazyIterKind::Map { func, iters, .. } = unsafe { l.state.peek_mut() }? else {
            return None;
        };
        match iters.as_mut_slice() {
            [src] if self.callback_settled(func) => self.map_taken_step(func, src),
            _ => None,
        }
    }

    /// Whether [`Self::pure_callback`] is likely to take every item of an
    /// adapter's `func`: a leaf builtin or built-in method, or a Python
    /// function that is a pure leaf.
    #[cfg(feature = "jit")]
    fn callback_settled(&self, func: &Object) -> bool {
        match func {
            Object::Builtin(b) => self.leaf_call_kind(b).is_some(),
            Object::BoundMethod(bm) if !bm.redispatch_descriptor => match &bm.function {
                Object::Builtin(b) => self.leaf_call_kind(b).is_some(),
                _ => false,
            },
            // SAFETY: a function's code is only replaced under the GIL, and
            // the reference ends here.
            Object::Function(f) => crate::code_is_pure_leaf(unsafe { &*f.code.as_ptr() }),
            // (`map(type, xs)`, `map(tuple, enumerate(xs))`.)
            Object::Type(t) => t.flags.is_builtin,
            _ => false,
        }
    }

    /// The next item of an `islice` over an instance that iterates by a
    /// Python `__next__`, or of a `chain` whose current source is one (see
    /// [`Self::quiet_item`]). `None` for any other adapter, and for a step
    /// the general one takes, past the items an `islice` skipped here.
    #[inline(never)]
    fn lazy_python_item(&self, l: &PyLazyIter) -> Option<Object> {
        loop {
            // SAFETY: the view ends with the copy, before anything steps.
            let (src, skipping) = match unsafe { l.state.peek() }? {
                LazyIterKind::Islice {
                    source: source @ Object::Instance(_),
                    next_idx,
                    pos,
                    stop,
                    done: false,
                    ..
                } => {
                    let skipping = pos < next_idx;
                    if !skipping && stop.is_some_and(|s| *pos >= s) {
                        return None;
                    }
                    (source.clone(), skipping)
                }
                LazyIterKind::Chain {
                    active: Some(active @ Object::Instance(_)),
                    ..
                } => {
                    let active = active.clone();
                    return self.quiet_item(&active);
                }
                _ => return None,
            };
            let v = self.quiet_item(&src)?;
            // SAFETY: a view of its own: the step is over.
            let LazyIterKind::Islice {
                next_idx,
                pos,
                stop,
                step,
                ..
            } = unsafe { l.state.peek_mut() }?
            else {
                return None;
            };
            *pos += 1;
            if skipping {
                self.release_item(v);
                continue;
            }
            *next_idx = next_idx.saturating_add(*step);
            if let Some(s) = *stop {
                *next_idx = (*next_idx).min(s);
            }
            return Some(v);
        }
    }

    /// `func(v)` for an adapter's callback: a pure callback in place (see
    /// [`Self::pure_callback`]), a plain function or a method over one
    /// bound directly, else a full call.
    #[inline]
    pub(crate) fn seq_call1(
        &mut self,
        func: &Object,
        v: Object,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Object, RuntimeError> {
        // (A Python function that can't run as a pure callback, one whose
        // body calls something say, goes straight to its call; one with a
        // kept activation is such a function.)
        #[cfg(feature = "jit")]
        let v = match self.kept_callback1(func, v) {
            Ok(r) => return r,
            Err(v) => v,
        };
        // (A plain class: its instance, `__init__` in a kept activation.)
        if let Object::Type(cls) = func {
            if !cls.flags.is_builtin
                && cls.metaclass_is_type()
                && cls.c_ext_ptr.get() == 0
                && cls.native_kind.get() == 0
                && cls.lazy_ctor.get() == 0
                && cls.native_ext.get().is_none()
            {
                if let Some(r) = self.instantiate_plain_lean(cls, std::slice::from_ref(&v)) {
                    self.release(v);
                    return r;
                }
            }
        }
        if pure_callback_maybe(func) {
            if let Some(r) = self.pure_callback(func, std::slice::from_ref(&v), true) {
                self.release(v);
                return Ok(r);
            }
        }
        // (The arguments' vector comes from the scratch pool, which the
        // bound call returns it to.)
        match func {
            Object::Function(f) => return self.call_function1(f, v),
            Object::BoundMethod(bm) if !bm.redispatch_descriptor => {
                if let Object::Function(f) = &bm.function {
                    #[cfg(feature = "jit")]
                    let v = match self.lean_callback(f, [bm.receiver.clone(), v]) {
                        Ok(r) => return r,
                        Err([recv, v]) => {
                            drop(recv);
                            v
                        }
                    };
                    let mut args = self.pooled_scratch();
                    args.push(bm.receiver.clone());
                    args.push(v);
                    return self.call_python_owned(f, args, Vec::new());
                }
            }
            // A placeholder-free `functools.partial` with no stored
            // keywords (`map(partial(add, 3), xs)`): its function over the
            // stored positionals and `v`, as its native `__call__` makes
            // the call, without the bound `__call__` and its general call.
            Object::Instance(inst) if Self::is_plain_partial(inst) => {
                let parts = crate::stdlib::functools_mod::with_partial_call(inst, |f, args, kw| {
                    kw.is_empty().then(|| {
                        let mut all = Vec::with_capacity(args.len() + 1);
                        all.extend_from_slice(args);
                        (f.clone(), all)
                    })
                });
                if let Some((f, mut all)) = parts {
                    all.push(v);
                    if pure_callback_maybe(&f) {
                        if let Some(r) = self.pure_callback(&f, &all, true) {
                            return Ok(r);
                        }
                    }
                    if let Some(r) = self.lean_callback_of(&f, &all, false) {
                        return r;
                    }
                    return self.call(&f, &all, &[], globals);
                }
            }
            // An `operator.methodcaller` whose method is a Python function
            // of `v`'s plain class (`map(methodcaller('area'), shapes)`):
            // that function over `v` and the stored arguments, as its
            // native `__call__` calls it, frameless when a pure leaf.
            Object::Instance(inst) if Self::is_methodcaller(inst) => {
                if let Some((f, Object::Tuple(stored))) =
                    crate::stdlib::operator_accel::methodcaller_target(inst, &v)
                {
                    let mut args = self.pooled_scratch();
                    args.push(v);
                    args.extend(stored.iter().cloned());
                    let fo = Object::Function(f.clone());
                    if let Some(r) = self.pure_callback(&fo, &args, true) {
                        // (Released as the full call releases them.)
                        for a in args.drain(..).rev() {
                            self.release(a);
                        }
                        return Ok(r);
                    }
                    return self.call_python_owned(&f, args, Vec::new());
                }
            }
            // An instance whose class's `__call__` is a plain Python
            // function (`map(adder, xs)`): that function over the instance
            // and `v`, as a bound method's is called, with no bound
            // `__call__` made for the general call.
            Object::Instance(inst) => {
                if let Some(f) = Self::instance_call_function(inst) {
                    // (A pure leaf `__call__` evaluates frameless; one with
                    // a kept activation is no pure leaf.)
                    let fo = Object::Function(f.clone());
                    let pair = [func.clone(), v];
                    #[cfg(feature = "jit")]
                    let kept = self.lean_kept(&f);
                    #[cfg(not(feature = "jit"))]
                    let kept = false;
                    if !kept {
                        if let Some(r) = self.pure_callback(&fo, &pair, true) {
                            let [recv, v] = pair;
                            self.release(v);
                            drop(recv);
                            return Ok(r);
                        }
                    }
                    // (A compiled body, in the activation its last call
                    // left, as a bound method's.)
                    #[cfg(feature = "jit")]
                    let pair = match self.lean_callback(&f, pair) {
                        Ok(r) => return r,
                        Err(pair) => pair,
                    };
                    let mut args = self.pooled_scratch();
                    args.extend(pair);
                    return self.call_python_owned(&f, args, Vec::new());
                }
            }
            _ => {}
        }
        let r = self.call(func, std::slice::from_ref(&v), &[], globals);
        // A dead item's allocation is recycled (a tuple's, as CPython's
        // freelist does: `map(id, ((i, i) for ...))` sees one address).
        self.release(v);
        r
    }

    /// Whether calling `inst` is `operator.methodcaller`'s own native
    /// `__call__` (its class is `methodcaller` or a subclass that keeps
    /// it).
    fn is_methodcaller(inst: &crate::types::PyInstance) -> bool {
        // (The class's native `__call__`, remembered per class version.)
        Self::instance_call_native(inst).is_some_and(|b| b.name == ".methodcaller.__call__")
    }

    /// Whether calling `inst` is `functools.partial`'s own native
    /// `__call__` (its class is `partial` or a subclass that keeps it).
    pub(crate) fn is_plain_partial(inst: &crate::types::PyInstance) -> bool {
        Self::instance_call_native(inst)
            .is_some_and(|b| crate::stdlib::functools_mod::is_partial_call(&b))
    }

    /// [`Self::seq_drain`]'s `map(f, xs)` of the leaf builtin `b` (its
    /// kind `kind`) over the plain cursor `src`: each item through the
    /// builtin's body in place (one it declines or raises on takes the
    /// full call: a leaf runs no code, so nothing is observed twice), then
    /// the drain's end when the cursor's end lets go of its sequence
    /// quietly. `None` leaves the rest (a `str`'s cursor, an end that may
    /// run a finalizer) to the general drain, from where this one stopped.
    fn map_leaf_cursor_drain(
        &mut self,
        b: &Rc<crate::object::BuiltinFn>,
        kind: LeafKind,
        src: &Object,
        out: &mut Vec<Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Option<Result<bool, RuntimeError>> {
        use crate::object::PyIterator;
        let Object::Iter(c) = src else {
            return None;
        };
        // SAFETY: a read that runs no code, ending with the call.
        if let Some(n) = unsafe { c.peek() }.and_then(PyIterator::plain_remaining) {
            out.reserve(n);
        }
        loop {
            // SAFETY: a step that runs no code, ending here.
            let Some(v) = (unsafe { c.peek_mut() }).and_then(PyIterator::pure_next) else {
                break;
            };
            let r = match self.leaf_builtin_call(kind, b, std::slice::from_ref(&v)) {
                Some(Ok(r)) => {
                    self.release(v);
                    Ok(r)
                }
                _ => self.seq_call1(&Object::Builtin(b.clone()), v, globals),
            };
            match r {
                Ok(r) => out.push(r),
                // (A callback's `StopIteration` ends the drain, as it ends
                // a step.)
                Err(e) if is_stop_iteration(&e) => return Some(Ok(true)),
                Err(e) => return Some(Err(e)),
            }
        }
        cursor_end_quietly(src).map(|_| Ok(true))
    }

    /// [`Self::seq_drain`]'s `starmap(b, pairs)` of the leaf builtin `b`
    /// (of kind `kind`) over the cursor `src`: each tuple item's fields
    /// through the leaf half, the cursor stepped past it. `Some(true)` at
    /// the cursor's quiet end; `None` at the first item the half declines
    /// or raises on, or that isn't a tuple (left unstepped for the general
    /// drain, whose step makes the full call), or at an end whose release
    /// could run code. Before, each item took the adapter's general step
    /// (a peek, a classified callback and an advance: 250 instructions an
    /// item for `operator.add`).
    fn starmap_leaf_cursor_drain(
        &mut self,
        b: &Rc<crate::object::BuiltinFn>,
        kind: LeafKind,
        src: &Object,
        out: &mut Vec<Object>,
    ) -> Option<bool> {
        use crate::object::PyIterator;
        let Object::Iter(c) = src else {
            return None;
        };
        // SAFETY: a read that runs no code, ending with the call.
        if let Some(n) = unsafe { c.peek() }.and_then(PyIterator::plain_remaining) {
            out.reserve(n);
        }
        loop {
            let Some(v) = cursor_peek(c) else {
                return cursor_end_quietly(src).map(|_| true);
            };
            let Object::Tuple(t) = &v else {
                return None;
            };
            let Some(Ok(r)) = self.leaf_builtin_call(kind, b, t) else {
                return None;
            };
            cursor_advance(c)?;
            self.release(v);
            out.push(r);
        }
    }

    /// `list(map(f, xs, ys))` or `list(starmap(f, pairs))` of a leaf
    /// builtin over plain cursors, drained ahead of the caller's frame
    /// registration (nothing here runs code): `Some(true)` with every item
    /// in `out` and the adapter left where its own steps leave it at the
    /// end (the first cursor's item consumed when the second ends first,
    /// each ended cursor exhausted), and any other `itertools` object
    /// through its own native steps; `Some(false)` when an item or the end
    /// needs the general drain, which takes over after what `out` holds;
    /// `None`, nothing taken, for any other shape.
    pub(crate) fn pure_lazy_drain(
        &mut self,
        l: &Rc<PyLazyIter>,
        out: &mut Vec<Object>,
    ) -> Option<bool> {
        if crate::trace::any_watchers_active() {
            return None;
        }
        let _kept = settle_calls(l);
        // SAFETY: a read that runs no code, ending with the match.
        match unsafe { l.state.peek() }? {
            LazyIterKind::Map { strict, iters, .. } if iters.len() == 2 => {
                let strict = *strict;
                let (fast, a, b) = self.lazy_pair_leaf_hoist(l)?;
                while let Some(x) = pair_leaf_step(fast, &a, &b) {
                    out.push(x);
                }
                if strict {
                    return Some(false);
                }
                let (ao, bo) = (Object::Iter(a.clone()), Object::Iter(b.clone()));
                if cursor_at_end(&ao) && quiet_source(&ao) {
                    exhaust_cursor(&ao);
                    return Some(true);
                }
                if cursor_at_end(&bo) && quiet_source(&bo) {
                    // (The first source's item, taken before the second's
                    // end was found, is dropped, as the step drops it.)
                    let x = cursor_peek(&a)?;
                    cursor_advance(&a)?;
                    self.release(x);
                    exhaust_cursor(&bo);
                    return Some(true);
                }
                return Some(false);
            }
            // `map(f, xs)` over a list's, tuple's or range's cursor with a
            // callback that runs no code (a leaf builtin, a getter, a
            // partial over either, a pure-leaf function): each item
            // through the call settled once, or through `pure_callback`,
            // before the caller's frame is registered. The general drain
            // ran under the core loop, the frame registered for it
            // (`list(map(abs, xs))` of six items 5,650 instructions
            // against CPython's 3,050). The first item it declines and the
            // rest are the general drain's.
            LazyIterKind::Map {
                func,
                iters,
                strict,
            } if iters.len() == 1 && matches!(iters[0], Object::Iter(_)) => {
                // (A Python function that isn't a pure leaf runs code.)
                if !pure_callback_maybe(func) {
                    return None;
                }
                let (func, strict) = (func.clone(), *strict);
                let Object::Iter(c) = iters[0].clone() else {
                    return None;
                };
                // (Settled once: nothing between the items runs code that
                // could store to a getter's or partial's fields.)
                enum Step {
                    Fast(crate::leaf_builtins::Fast),
                    Part(PartRead),
                    How(MapCall),
                    Partial(Rc<BuiltinFn>, LeafKind, Vec<Object>),
                    PyPartial(Object, Vec<Object>),
                    Pure,
                }
                let step = match self.map_call_of(&func) {
                    Some(MapCall::Leaf(LeafKind::Fast(f), _)) => Step::Fast(f),
                    Some(MapCall::Part(shape)) => Step::Part(PartRead::new(shape)),
                    Some(how) => Step::How(how),
                    None => match &func {
                        Object::Function(f) => match crate::lambda_part(f) {
                            Some(shape) => Step::Part(PartRead::new(shape)),
                            None => Step::Pure,
                        },
                        Object::Instance(inst) if Self::is_plain_partial(inst) => {
                            crate::stdlib::functools_mod::with_partial_call(inst, |f, args, kw| {
                                (kw.is_empty() && args.len() < 8)
                                    .then(|| (f.clone(), args.to_vec()))
                            })
                            .and_then(|(f, args)| match f {
                                Object::Builtin(b) => {
                                    Some(Step::Partial(b.clone(), self.leaf_call_kind(&b)?, args))
                                }
                                f @ Object::Function(_) => Some(Step::PyPartial(f, args)),
                                _ => None,
                            })
                            .unwrap_or(Step::Pure)
                        }
                        _ => Step::Pure,
                    },
                };
                let mut step = step;
                let taken = out.len();
                #[cfg(feature = "jit")]
                if let (Step::Pure, Object::Function(f)) = (&step, &func) {
                    self.settled_leaf_drain(f, &c, out);
                }
                while let Some(v) = cursor_peek(&c) {
                    let r = match &mut step {
                        Step::Fast(f) => f(std::slice::from_ref(&v)).and_then(Result::ok),
                        Step::Part(part) => part.read(&v),
                        Step::How(how) => self.map_call_apply(how, &v),
                        Step::Partial(b, kind, all) => {
                            all.push(v.clone());
                            let r = self.leaf_builtin_call(*kind, b, all).and_then(Result::ok);
                            drop(all.pop());
                            r
                        }
                        Step::PyPartial(f, all) => {
                            all.push(v.clone());
                            let r = self.pure_callback_fn(f, all, true);
                            drop(all.pop());
                            r
                        }
                        Step::Pure => self.pure_callback_fn(&func, std::slice::from_ref(&v), true),
                    };
                    let Some(r) = r else {
                        break;
                    };
                    cursor_advance(&c)?;
                    drop(v);
                    out.push(r);
                }
                let src = Object::Iter(c);
                if !strict && cursor_at_end(&src) && quiet_source(&src) {
                    exhaust_cursor(&src);
                    return Some(true);
                }
                return (out.len() > taken).then_some(false);
            }
            // `filter(f, xs)` over such a cursor likewise: a predicate that
            // is a warm pure leaf (or reads one part of its item), or none.
            #[cfg(feature = "jit")]
            LazyIterKind::Filter {
                func: func @ (Object::Function(_) | Object::None),
                source: Object::Iter(c),
            } => {
                let (func, c) = (func.clone(), c.clone());
                let taken = out.len();
                match &func {
                    Object::Function(f) => self.settled_filter_drain(f, &c, out),
                    _ => {
                        while let Some(v) = cursor_step_with(&c, |v| {
                            item_truth(v).map(|keep| keep.then(|| crate::clone_hot(v)))
                        }) {
                            out.extend(v);
                        }
                    }
                }
                let src = Object::Iter(c);
                if cursor_at_end(&src) && quiet_source(&src) {
                    exhaust_cursor(&src);
                    return Some(true);
                }
                return (out.len() > taken).then_some(false);
            }
            // `list(g)` of a `groupby` group (`[(k, len(list(g))) for k, g
            // in groupby(words, key=len)]`): the general drain's own bulk
            // and pure-key steps, before the caller's frame is registered
            // (they ran under the core loop, the frame registered for each
            // group). A step they can't take is the general drain's.
            LazyIterKind::Grouper { .. } => {
                // (The bulk steps may take items before they stop.)
                let taken = out.len();
                if grouper_drain(l, out) || self.grouper_drain_keyed(l, out) {
                    return Some(true);
                }
                loop {
                    match self.grouper_peek(l) {
                        Some(Some(v)) => {
                            grouper_take(l);
                            out.push(v);
                        }
                        Some(None) => return Some(true),
                        None => return (out.len() > taken).then_some(false),
                    }
                }
            }
            LazyIterKind::StarMap {
                func: Object::Builtin(b),
                source: src @ Object::Iter(_),
            } => {
                let (b, src) = (b.clone(), src.clone());
                let kind = self.leaf_call_kind(&b)?;
                return Some(self.starmap_leaf_cursor_drain(&b, kind, &src, out) == Some(true));
            }
            // `list(islice(it, n))`, its end too.
            LazyIterKind::Islice {
                stop: Some(_),
                done: false,
                ..
            } => {
                let taken = out.len();
                if islice_drain(l, out) {
                    return Some(true);
                }
                return (out.len() > taken).then_some(false);
            }
            // (A `chain`'s bulk copy is `seq_drain`'s.)
            LazyIterKind::Map { .. }
            | LazyIterKind::StarMap { .. }
            | LazyIterKind::Chain { .. } => return None,
            _ => {}
        }
        // Any other kind through its own native step, item by item
        // (`list(compress(xs, flags))`, `list(chain.from_iterable(rows))`,
        // `list(pairwise(xs))`): what it took before a step that would run
        // code stays in `out`, the rest the general drain's.
        let taken = out.len();
        loop {
            match itertools_pure_next(l) {
                Some(Some(v)) => out.push(v),
                Some(None) => return Some(true),
                None => return (out.len() > taken).then_some(false),
            }
        }
    }

    /// [`Self::seq_drain`]'s `map(f, xs)` over the plain cursor or the
    /// adapter `src` for a callback settled once as `how` (see [`MapCall`]:
    /// `list(map(methodcaller("strip"), lines))`, `sorted(map(itemgetter(
    /// "v"), rows))`): each item through the settled call in place. The
    /// first item it declines (an instance, a method that isn't a leaf, a
    /// missing key) takes the full call, which may run code, and the rest
    /// go to the general drain from there (`None`). Before, each item read
    /// the callable's fields by name and classified it again: a
    /// methodcaller over strings cost 1,650 instructions an item against
    /// CPython's 750.
    fn map_settled_cursor_drain(
        &mut self,
        func: &Object,
        how: &MapCall,
        src: &Object,
        out: &mut Vec<Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Option<Result<bool, RuntimeError>> {
        use crate::object::PyIterator;
        if let Object::Iter(c) = src {
            if let Some(n) = c.try_borrow().ok().and_then(|c| c.remaining()) {
                out.reserve(n);
            }
            // (`map(itemgetter(i), rows)` over tuples: each part read off
            // the row where it stands.)
            if let MapCall::Part(crate::PartShape::Index(i)) = how {
                index_part_drain(c, *i, out);
            }
        }
        loop {
            let v = match src {
                // SAFETY: a step that runs no code, ending here.
                Object::Iter(c) => {
                    match (unsafe { c.peek_mut() }).and_then(PyIterator::pure_next) {
                        Some(v) => v,
                        None => break,
                    }
                }
                // Another adapter (`map(up, map(get, rows))`): its steps
                // that run no code, its end the drain's; a step that needs
                // the interpreter is the general drain's from here.
                Object::LazyIter(inner) => match self.lazy_core_next(inner) {
                    Some(Some(v)) => v,
                    Some(None) => return Some(Ok(true)),
                    None => return None,
                },
                _ => return None,
            };
            match self.map_call_apply(how, &v) {
                Some(r) => {
                    self.release(v);
                    out.push(r);
                }
                None => {
                    return match self.seq_call1(func, v, globals) {
                        Ok(r) => {
                            out.push(r);
                            None
                        }
                        // (A callback's `StopIteration` ends the drain, as
                        // it ends a step.)
                        Err(e) if is_stop_iteration(&e) => Some(Ok(true)),
                        Err(e) => Some(Err(e)),
                    };
                }
            }
        }
        cursor_end_quietly(src).map(|_| Ok(true))
    }

    /// `f` over the items of the plain cursor `c`, each result pushed on
    /// `out`, for as long as `f` is a warm pure leaf that takes them and
    /// `c` has them ready: nothing in it runs code, so `f` is looked at
    /// once (see [`crate::leaf_plan::SettledLeaf`]). The first item it
    /// declines, and the end, are the caller's.
    #[cfg(feature = "jit")]
    fn settled_leaf_drain(
        &self,
        f: &crate::object::PyFunction,
        c: &Rc<RefCell<PyIterator>>,
        out: &mut Vec<Object>,
    ) {
        if let Some(mut run) = self.settled_leaf(f) {
            while let Some(r) = cursor_step_with(c, |v| run.call(self, v)) {
                out.push(r);
            }
        }
    }

    /// `take` over the results of a `map` of a warm pure leaf (or of a
    /// lambda that reads one part of its item) over one plain cursor, for
    /// as long as it answers `Some(true)`: the function is looked at once,
    /// not per item (`all(map(f, xs))`, `sum(map(f, xs))`). `take` runs no
    /// code; the item whose result it declines (`None`) stays the cursor's.
    /// So do the first item the leaf declines, the end and any other
    /// adapter's items, all the caller's.
    #[cfg(feature = "jit")]
    pub(crate) fn settled_map_each(
        &self,
        l: &PyLazyIter,
        mut take: impl FnMut(&Object) -> Option<bool>,
    ) {
        // SAFETY: a read that runs no code; the view ends here.
        let (f, c) = match unsafe { l.state.peek() } {
            Some(LazyIterKind::Map {
                func: Object::Function(f),
                iters,
                ..
            }) => match iters.as_slice() {
                [Object::Iter(c)] => (f.clone(), c.clone()),
                _ => return,
            },
            _ => return,
        };
        let settled = self.settled_leaf(&f);
        if let Some(mut run) = settled {
            while cursor_step_with(&c, |v| take(&run.call(self, v)?)) == Some(true) {}
        } else if let Some(shape) = crate::lambda_part(&f) {
            if self.inline_calls_ok() {
                let mut part = PartRead::new(shape);
                while cursor_step_with(&c, |v| take(&part.read(v)?)) == Some(true) {}
            }
        }
    }

    /// `sum(map(f, xs))`, `any(...)` or `all(...)` (by `name`) of such a
    /// `map` of a list's or tuple's items, whole: `None` leaves the call to
    /// its general body, which goes on (from the start, for a sum) as if
    /// nothing had run.
    #[cfg(feature = "jit")]
    pub(crate) fn settled_map_fold(&self, l: &PyLazyIter, name: &str) -> Option<Object> {
        // SAFETY: a read that runs no code; the view ends here.
        let src = match unsafe { l.state.peek() }? {
            LazyIterKind::Map {
                func: Object::Function(_),
                iters,
                strict: false,
            } => match iters.as_slice() {
                [src @ Object::Iter(_)] => src.clone(),
                _ => return None,
            },
            _ => return None,
        };
        let Object::Iter(c) = &src else {
            return None;
        };
        // SAFETY: as above.
        let at = *seq_cursor(unsafe { c.peek_mut() }?)?.1;
        if name == "sum" {
            // (A sum that stops short starts over: only where the end is
            // sure to be taken here.)
            if !quiet_source(&src) {
                return None;
            }
            let mut total = 0i64;
            self.settled_map_each(l, |r| {
                let Object::Int(i) = r else {
                    return None;
                };
                total = total.checked_add(*i)?;
                Some(true)
            });
            if cursor_end_quietly(&src).is_some() {
                return Some(Object::Int(total));
            }
            // SAFETY: as above.
            *seq_cursor(unsafe { c.peek_mut() }?)?.1 = at;
            return None;
        }
        let want_any = name == "any";
        let mut found = false;
        self.settled_map_each(l, |r| {
            found = scalar_truth(r)? == want_any;
            Some(!found)
        });
        if found {
            return Some(Object::Bool(want_any));
        }
        cursor_end_quietly(&src).map(|_| Object::Bool(!want_any))
    }

    /// [`Self::settled_leaf_drain`] of a filter's predicate `f` (or of a
    /// lambda that reads one part of its item): each item whose result is
    /// true pushed on `out`. The first item `f` declines, or whose
    /// result's truth could run code, is the caller's.
    #[cfg(feature = "jit")]
    fn settled_filter_drain(
        &self,
        f: &crate::object::PyFunction,
        c: &Rc<RefCell<PyIterator>>,
        out: &mut Vec<Object>,
    ) {
        let mut run = self.settled_leaf(f);
        let mut part = match run {
            Some(_) => None,
            None => match crate::lambda_part(f) {
                Some(shape) => Some(PartRead::new(shape)),
                None => return,
            },
        };
        while let Some(kept) = cursor_step_with(c, |v| {
            let r = match (&mut run, &mut part) {
                (Some(run), _) => run.call(self, v),
                (None, Some(part)) => part.read(v),
                (None, None) => None,
            };
            scalar_truth(&r?).map(|keep| keep.then(|| crate::clone_hot(v)))
        }) {
            out.extend(kept);
        }
    }

    /// `func` as a `map`'s callback of one argument settled once for a
    /// drain or a fold (see [`MapCall`]); `None` for a callback that
    /// isn't one of its kinds.
    pub(crate) fn map_call_of(&self, func: &Object) -> Option<MapCall> {
        match func {
            Object::Builtin(b) => Some(MapCall::Leaf(self.leaf_call_kind(b)?, b.clone())),
            Object::Instance(inst) => {
                if let Some(shape) = Self::getter_part(inst) {
                    return Some(MapCall::Part(shape));
                }
                if !Self::is_methodcaller(inst) {
                    return None;
                }
                let (name @ Object::Str(_), stored) =
                    crate::stdlib::operator_accel::methodcaller_parts(inst)?
                else {
                    return None;
                };
                if !matches!(&stored, Object::Tuple(t) if t.len() <= 2) {
                    return None;
                }
                Some(MapCall::Method {
                    name,
                    stored,
                    found: std::cell::RefCell::new(None),
                })
            }
            _ => None,
        }
    }

    /// `how`'s call of `v`, run in place: `None`, nothing having happened,
    /// for an item the settled call declines or would raise on.
    #[inline]
    pub(crate) fn map_call_apply(&self, how: &MapCall, v: &Object) -> Option<Object> {
        match how {
            MapCall::Leaf(kind, b) => self
                .leaf_builtin_call(*kind, b, std::slice::from_ref(v))?
                .ok(),
            MapCall::Part(shape) => crate::part_value(shape, v),
            MapCall::Method {
                name,
                stored,
                found,
            } => {
                let (Object::Str(name), Object::Tuple(stored)) = (name, stored) else {
                    return None;
                };
                let kind_of = std::mem::discriminant(v);
                let mut found = found.try_borrow_mut().ok()?;
                if !matches!(&*found, Some((k, _, _)) if *k == kind_of) {
                    *found = self.leaf_builtin_method(v, name).and_then(|m| {
                        let kind = self.leaf_call_kind(&m)?;
                        Some((kind_of, m, kind))
                    });
                }
                let (_, m, kind) = found.as_ref()?;
                match &stored[..] {
                    [] => self.leaf_builtin_call(*kind, m, std::slice::from_ref(v)),
                    [a] => self.leaf_builtin_call(*kind, m, &[v.clone(), a.clone()]),
                    [a, b] => self.leaf_builtin_call(*kind, m, &[v.clone(), a.clone(), b.clone()]),
                    _ => None,
                }?
                .ok()
            }
        }
    }

    /// Items of the `map` or `filter` `l` over one source into `out` until
    /// it holds `upto` of them or the adapter ends, its callback and source
    /// read once (see [`Self::seq_drain`]). `Ok(false)` when `l` is another
    /// kind, nothing consumed.
    pub(crate) fn seq_take(
        &mut self,
        l: &Rc<PyLazyIter>,
        out: &mut Vec<Object>,
        upto: usize,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<bool, RuntimeError> {
        // SAFETY: a read that runs no code, ending with the match.
        let (func, source, filter) = match unsafe { l.state.peek() } {
            Some(LazyIterKind::Map {
                func,
                iters,
                strict: false,
            }) if iters.len() == 1 => (func.clone(), iters[0].clone(), false),
            Some(LazyIterKind::Filter { func, source }) => (func.clone(), source.clone(), true),
            _ => return Ok(false),
        };
        let mut take = || -> Result<(), RuntimeError> {
            while out.len() < upto {
                let v = if filter {
                    self.filter_next(&func, &source, globals)?
                } else {
                    match self.seq_step_source(&source, globals)? {
                        Some(v) => Some(self.seq_call1(&func, v, globals)?),
                        None => None,
                    }
                };
                match v {
                    Some(v) => out.push(v),
                    None => break,
                }
            }
            Ok(())
        };
        match take() {
            // (Raised by the callback, it ends the adapter's consumer.)
            Err(e) if is_stop_iteration(&e) => Ok(true),
            r => r.map(|()| true),
        }
    }

    /// Before a `map` or `filter` is drained: its source settled (see
    /// [`settle`]) where that is a deque's or an array's iterator with plain
    /// values, and the callback one that runs no code over those.
    fn settle_map(&self, l: &PyLazyIter) -> Vec<Object> {
        let mut kept = Vec::new();
        // SAFETY: nothing below runs code; the view ends with this call.
        let (func, source) = match unsafe { l.state.peek_mut() } {
            Some(LazyIterKind::Map { func, iters, .. }) => match iters.as_mut_slice() {
                [source] => (func, source),
                _ => return kept,
            },
            Some(LazyIterKind::Filter { func, source }) => (func, source),
            _ => return kept,
        };
        if !matches!(source, Object::Instance(_)) {
            return kept;
        }
        let quiet = match func {
            Object::None => true,
            Object::Type(t) => t.flags.is_builtin,
            Object::Builtin(b) => self.leaf_call_kind(b).is_some(),
            _ => false,
        };
        if quiet {
            let plain = |items: &[Object]| items.iter().all(plain_value);
            settle(source, usize::MAX, plain, &mut kept);
        }
        kept
    }

    /// Drain a builtin adapter into `out` (`list(map(f, xs))`, `sorted`,
    /// `sum`, ...): `false` when `l` is another kind, nothing consumed.
    /// A `map` or `filter` over one source can't change its callback or
    /// source while it runs, so both are read once for the whole drain.
    pub(crate) fn seq_drain(
        &mut self,
        l: &Rc<PyLazyIter>,
        out: &mut Vec<Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<bool, RuntimeError> {
        // A `map` or `filter` over one source, the commonest drains, read
        // once: the other kinds' bulk paths below, each behind a look at
        // the state of its own, are skipped for it (they cost a short
        // drain more than its items did).
        // SAFETY: a read that runs no code, ending with the match.
        let one_source = match unsafe { l.state.peek() } {
            Some(LazyIterKind::Map { iters, .. }) => iters.len() == 1,
            Some(LazyIterKind::Filter { .. }) => true,
            _ => false,
        };
        let _kept = if one_source {
            self.settle_map(l)
        } else {
            Vec::new()
        };
        if self.quiet_drain(l, out) {
            return Ok(true);
        }
        // `map(f, xs)` of a leaf builtin over a list's, tuple's or range's
        // own cursor (`list(map(len, words))`), the commonest drain: taken
        // ahead of the other kinds' checks, and ended at the cursor's end
        // (see `map_leaf_cursor_drain`).
        // SAFETY: a read that runs no code, ending with the match.
        let leaf_cursor = match unsafe { l.state.peek() } {
            Some(LazyIterKind::Map {
                func: Object::Builtin(b),
                iters,
                ..
            }) => match iters.as_slice() {
                [src @ Object::Iter(_)] => Some((b.clone(), src.clone())),
                _ => None,
            },
            _ => None,
        };
        if let Some((b, src)) = leaf_cursor {
            if let Some(kind) = self.leaf_call_kind(&b) {
                if let Some(done) = self.map_leaf_cursor_drain(&b, kind, &src, out, globals) {
                    return done;
                }
            }
        }
        // `starmap(f, pairs)` of a leaf builtin over a list's or tuple's
        // cursor of tuples (`list(starmap(operator.add, pairs))`), likewise.
        if !one_source {
            // SAFETY: a read that runs no code, ending with the match.
            let star_cursor = match unsafe { l.state.peek() } {
                Some(LazyIterKind::StarMap {
                    func: Object::Builtin(b),
                    source: src @ Object::Iter(_),
                }) => Some((b.clone(), src.clone())),
                _ => None,
            };
            if let Some((b, src)) = star_cursor {
                if let Some(kind) = self.leaf_call_kind(&b) {
                    if let Some(done) = self.starmap_leaf_cursor_drain(&b, kind, &src, out) {
                        return Ok(done);
                    }
                }
            }
        }
        // A leaf builtin of two arguments over two plain cursors
        // (`list(map(operator.add, xs, ys))`), and `accumulate(xs, f)` of
        // one (`list(accumulate(xs, operator.mul))`): the half run item by
        // item with the builtin and the cursors read once. Either leaves
        // the adapter where its own steps would, and the general drain
        // below takes the end, or the item a half declined.
        if one_source {
        } else if let Some((fast, a, b)) = self.lazy_pair_leaf_hoist(l) {
            while let Some(x) = pair_leaf_step(fast, &a, &b) {
                out.push(x);
            }
        } else {
            self.accumulate_leaf_drain(l, out);
        }
        // `map(f, xs)` of an `operator` getter or methodcaller over such
        // a cursor, its call settled once likewise.
        // SAFETY: a read that runs no code, ending with the match.
        let settled_cursor = match unsafe { l.state.peek() } {
            Some(LazyIterKind::Map {
                func: func @ Object::Instance(_),
                iters,
                ..
            }) => match iters.as_slice() {
                [src @ (Object::Iter(_) | Object::LazyIter(_))] => {
                    Some((func.clone(), src.clone()))
                }
                _ => None,
            },
            // (A leaf builtin over another adapter: `map(len, map(...))`.)
            Some(LazyIterKind::Map {
                func: func @ Object::Builtin(_),
                iters,
                ..
            }) => match iters.as_slice() {
                [src @ Object::LazyIter(_)] => Some((func.clone(), src.clone())),
                _ => None,
            },
            _ => None,
        };
        if let Some((func, src)) = settled_cursor {
            if let Some(how) = self.map_call_of(&func) {
                if let Some(done) = self.map_settled_cursor_drain(&func, &how, &src, out, globals) {
                    return done;
                }
            }
        }
        if !one_source {
            // `enumerate` over a generator (`list(enumerate(gen))`): the
            // generator's items taken as `list(gen)` takes them (its yields
            // folded straight into a vector rather than a resume each), then
            // numbered. The count moves past every item taken, a raise
            // included, as stepping it item by item moves it.
            // SAFETY: a read that runs no code, ending with the match.
            let gen_source = match unsafe { l.state.peek() } {
                Some(LazyIterKind::Enumerate {
                    source: Object::Generator(g),
                    count,
                    count_big: None,
                }) if *count <= i64::MAX >> 1 => Some((g.clone(), *count)),
                _ => None,
            };
            if let Some((g, start)) = gen_source {
                let mut items = Vec::new();
                let r = match self.gen_fast_collect(&g, &mut items) {
                    Some(v) => {
                        drop(v);
                        Ok(())
                    }
                    None => loop {
                        let sink = crate::FoldSink::Collect(std::ptr::from_mut(&mut items));
                        match self.gen_drain_next(&g, Some(sink)) {
                            Ok(Some(x)) => items.push(x),
                            Ok(None) => break Ok(()),
                            Err(e) => break Err(e),
                        }
                    },
                };
                // (A vector's length is below `i64::MAX >> 1`, so the count
                // stays a machine int.)
                let end = start + items.len() as i64;
                // SAFETY: as above; nothing runs code while the count moves.
                if let Some(LazyIterKind::Enumerate { count, .. }) = unsafe { l.state.peek_mut() } {
                    *count = end;
                }
                out.reserve(items.len());
                for (i, x) in (start..).zip(items) {
                    out.push(Object::new_tuple_array([Object::Int(i), x]));
                }
                return r.map(|()| true);
            }
            // (The adapter's kind read once, each bulk path tried only for its
            // own.)
            // SAFETY: a read that runs no code, ending with the match.
            let (chain, accumulate, zip, grouper) = match unsafe { l.state.peek() } {
                Some(LazyIterKind::Chain { .. }) => (true, false, false, false),
                Some(LazyIterKind::Accumulate { .. }) => (false, true, false, false),
                Some(LazyIterKind::Zip { .. }) => (false, false, true, false),
                Some(LazyIterKind::Grouper { .. }) => (false, false, false, true),
                _ => (false, false, false, false),
            };
            // SAFETY: as above.
            let islice = matches!(
                unsafe { l.state.peek() },
                Some(LazyIterKind::Islice {
                    stop: Some(_),
                    done: false,
                    ..
                })
            );
            if grouper {
                if grouper_drain(l, out) || self.grouper_drain_keyed(l, out) {
                    return Ok(true);
                }
                // A group under a pure key function (`groupby(xs, key=len)`):
                // its values a whole step at a time, the rest (a step these
                // can't take) left to the general drain below.
                loop {
                    match self.grouper_peek(l) {
                        Some(Some(v)) => {
                            grouper_take(l);
                            out.push(v);
                        }
                        Some(None) => return Ok(true),
                        None => break,
                    }
                }
            }
            if islice && islice_drain(l, out) {
                return Ok(true);
            }
            // `zip` over generators (`list(zip(gen_a, gen_b))`): each row's
            // items stepped from the sources in order, as the general step
            // takes them, until the first source's end (the row's earlier items
            // dropped, as CPython drops them). The adapter's own state stays as
            // the general steps leave it: nothing is held between rows.
            // SAFETY: a read that runs no code, ending with the match.
            let zip_gens = match unsafe { l.state.peek() } {
                Some(LazyIterKind::Zip {
                    iters,
                    strict: false,
                    held,
                    ..
                }) if held.is_empty()
                    && (2..=8).contains(&iters.len())
                    && iters.iter().any(|s| matches!(s, Object::Generator(_))) =>
                {
                    Some(iters.clone())
                }
                _ => None,
            };
            if let Some(srcs) = zip_gens {
                // (A list's or tuple's cursor with an item left is read in
                // place; its end, and every other source, by the general
                // step.)
                let mut step = |src: &Object| match src {
                    Object::Iter(c) => {
                        match cursor_peek(c).and_then(|v| cursor_advance(c).map(|()| v)) {
                            Some(v) => Ok(Some(v)),
                            None => self.iter_step(src, globals),
                        }
                    }
                    _ => self.iter_step(src, globals),
                };
                loop {
                    let mut row = Vec::with_capacity(srcs.len());
                    for src in &srcs {
                        match step(src) {
                            Ok(Some(v)) => row.push(v),
                            Ok(None) => return Ok(true),
                            Err(e) if is_stop_iteration(&e) => return Ok(true),
                            Err(e) => return Err(e),
                        }
                    }
                    out.push(Object::Tuple(crate::object::TupleStorage::from_vec(row)));
                }
            }
            // `islice(gen, ...)`: the generator stepped item after item as the
            // general step takes them (the skipped items first, then the stop
            // bound, then the item), with the adapter's state read once and
            // written back once (released source and all) at the end or a raise.
            // SAFETY: a read that runs no code, ending with the match.
            let islice_gen = match unsafe { l.state.peek() } {
                Some(LazyIterKind::Islice {
                    source: Object::Generator(g),
                    next_idx,
                    pos,
                    stop,
                    step,
                    done: false,
                }) => Some((g.clone(), *next_idx, *pos, *stop, *step)),
                _ => None,
            };
            if let Some((g, mut next_idx, mut pos, stop, step)) = islice_gen {
                // (The loop ends only once the slice is done.)
                let mut err = None;
                'items: loop {
                    while pos < next_idx {
                        match self.gen_step(&g) {
                            Ok(Some(skipped)) => {
                                drop(skipped);
                                pos += 1;
                            }
                            Ok(None) => break 'items,
                            Err(e) => {
                                err = Some(e);
                                break 'items;
                            }
                        }
                    }
                    if stop.is_some_and(|s| pos >= s) {
                        break;
                    }
                    match self.gen_step(&g) {
                        Ok(Some(item)) => {
                            out.push(item);
                            pos += 1;
                            next_idx = next_idx.saturating_add(step);
                            if let Some(s) = stop {
                                next_idx = next_idx.min(s);
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            err = Some(e);
                            break;
                        }
                    }
                }
                let released = if let LazyIterKind::Islice {
                    next_idx: ni,
                    pos: p,
                    done: d,
                    source,
                    ..
                } = &mut *l.state.borrow_mut()
                {
                    (*ni, *p, *d) = (next_idx, pos, true);
                    // (A finished slice releases its source, as CPython clears
                    // `lz->it`.)
                    Some(std::mem::replace(source, Object::None))
                } else {
                    None
                };
                drop(released);
                return match err {
                    Some(e) if !is_stop_iteration(&e) => Err(e),
                    _ => Ok(true),
                };
            }
            if chain {
                // `chain(gen, ...)`: a generator source drained whole, its
                // yields folded straight into `out` as `list(gen)` drains one,
                // then the chain moved on as a source's end moves it; plain
                // sources in bulk; anything else one general step at a time
                // while a generator follows. A raise leaves the generator
                // active, as stepping it would.
                loop {
                    // SAFETY: a read that runs no code, ending with the match.
                    let g = match unsafe { l.state.peek() } {
                        Some(LazyIterKind::Chain {
                            active: Some(Object::Generator(g)),
                            ..
                        }) => g.clone(),
                        // `chain(map(f, xs), ...)`: a `map` or `filter` source
                        // drained whole, as `list(map(f, xs))` drains one, then
                        // the chain moved on as a source's end moves it. (Only
                        // those two kinds: their own sources are stepped, never
                        // drained in turn, so no chain is entered twice.)
                        Some(LazyIterKind::Chain {
                            active: Some(Object::LazyIter(inner)),
                            ..
                        }) if matches!(
                            // SAFETY: a read that runs no code.
                            unsafe { inner.state.peek() },
                            Some(LazyIterKind::Map { .. } | LazyIterKind::Filter { .. })
                        ) =>
                        {
                            let inner = inner.clone();
                            #[cfg(feature = "jit")]
                            let ended = self.kept_collect(&inner, out, globals)?;
                            #[cfg(not(feature = "jit"))]
                            let ended = false;
                            if !ended && !self.seq_drain(&inner, out, globals)? {
                                return Ok(false);
                            }
                            // SAFETY: a step that runs no code; the view ends
                            // with it.
                            if let Some(LazyIterKind::Chain { active, .. }) =
                                unsafe { l.state.peek_mut() }
                            {
                                if matches!(active, Some(Object::LazyIter(a)) if Rc::ptr_eq(a, &inner))
                                {
                                    let old = active.take();
                                    drop(old);
                                    continue;
                                }
                            }
                            return Ok(false);
                        }
                        // Any other adapter's items, as far as they run no
                        // code.
                        Some(LazyIterKind::Chain {
                            active: Some(Object::LazyIter(inner)),
                            ..
                        }) if self.quiet_source_drain(l, &inner.clone(), out) => continue,
                        _ => {
                            if chain_drain(l, out) {
                                return Ok(true);
                            }
                            // A generator next among the sources: made the
                            // one in progress with no step, so that the lane
                            // above drains it from its start.
                            #[cfg(feature = "jit")]
                            if chain_move_on(l) {
                                continue;
                            }
                            // `chain.from_iterable(f(x) for x in xs)`.
                            match self.chain_open_next(l, globals)? {
                                Some(true) => continue,
                                Some(false) => return Ok(true),
                                None => {}
                            }
                            // The next source made active by one step.
                            match self.lazy_iter_step(l, globals)? {
                                Some(v) => out.push(v),
                                None => return Ok(true),
                            }
                            // SAFETY: as above.
                            match unsafe { l.state.peek() } {
                                Some(LazyIterKind::Chain {
                                    active: Some(Object::Generator(_)),
                                    ..
                                }) => continue,
                                // (A `map` or `filter` made active: the lane
                                // above drains it.)
                                Some(LazyIterKind::Chain {
                                    active: Some(Object::LazyIter(inner)),
                                    ..
                                }) if matches!(
                                    // SAFETY: a read that runs no code.
                                    unsafe { inner.state.peek() },
                                    Some(LazyIterKind::Map { .. } | LazyIterKind::Filter { .. })
                                ) =>
                                {
                                    continue
                                }
                                _ => return Ok(false),
                            }
                        }
                    };
                    match self.gen_fast_collect(&g, out) {
                        Some(v) => drop(v),
                        None => loop {
                            let sink = crate::FoldSink::Collect(std::ptr::from_mut(out));
                            match self.gen_drain_next(&g, Some(sink))? {
                                Some(x) => out.push(x),
                                None => break,
                            }
                        },
                    }
                    // SAFETY: a step that runs no code; the view ends with it.
                    if let Some(LazyIterKind::Chain { active, .. }) = unsafe { l.state.peek_mut() }
                    {
                        if matches!(active, Some(Object::Generator(a)) if Rc::ptr_eq(a, &g)) {
                            let old = active.take();
                            drop(old);
                            continue;
                        }
                    }
                    return Ok(false);
                }
            }
            if accumulate {
                if let Some(items) = accumulate_collect(l) {
                    out.extend(items);
                    return Ok(true);
                }
            }
            if zip && zip_seq_bulk(l, out, false) {
                return Ok(true);
            }
            // `map(f, xs, ys)` of a leaf builtin over two plain cursors
            // (`map(max, a, b)`): its kind resolved once, each pair through its
            // body in place while both cursors hold an item. The end (which
            // may consume the first source's item), and a pair the body
            // declines or raises on, go on through the general loop.
            let pair_leaf = match &*l.state.borrow() {
                LazyIterKind::Map {
                    func: Object::Builtin(b),
                    iters,
                    strict,
                    ..
                } => match iters.as_slice() {
                    [first @ Object::Iter(x), Object::Iter(y)] if !Rc::ptr_eq(x, y) => self
                        .leaf_call_kind(b)
                        .map(|k| (b.clone(), k, x.clone(), y.clone(), first.clone(), *strict)),
                    _ => None,
                },
                _ => None,
            };
            if let Some((b, kind, x, y, first, strict)) = pair_leaf {
                loop {
                    let args = match cursor_pair_next(&x, &y) {
                        Some((a, c)) => [a, c],
                        // (A `str`'s or `bytes`' cursor, peeked then stepped.)
                        None => match (cursor_peek(&x), cursor_peek(&y)) {
                            (Some(a), Some(c))
                                if cursor_advance(&x).is_some() && cursor_advance(&y).is_some() =>
                            {
                                [a, c]
                            }
                            _ => break,
                        },
                    };
                    let r = match self.leaf_builtin_call(kind, &b, &args) {
                        Some(Ok(r)) => {
                            let [a, c] = args;
                            self.release_item(a);
                            self.release_item(c);
                            Ok(r)
                        }
                        // (Both items are taken: the full call answers them.)
                        _ => self.call(&Object::Builtin(b.clone()), &args, &[], globals),
                    };
                    match r {
                        Ok(r) => out.push(r),
                        Err(e) if is_stop_iteration(&e) => return Ok(true),
                        Err(e) => return Err(e),
                    }
                }
                // (The first source's end, a plain cursor's, ends a map that
                // isn't strict, as `zip`'s does: see `lazy_stops_quietly`.
                // The cursor is exhausted, as the step that finds its end
                // leaves it, so it sees nothing appended later.)
                return Ok(!strict && cursor_end_quietly(&first).is_some());
            }
            // `map(f, xs, ys)` of a Python leaf function over two plain cursors
            // (`map(lambda a, b: a * b, xs, ys)`), as the builtin's lane above
            // runs: each pair through the leaf in place (its native code, once
            // warm), a pair it declines through the full call.
            let pair_fn = match &*l.state.borrow() {
                LazyIterKind::Map {
                    func: func @ (Object::Function(_) | Object::BoundMethod(_)),
                    iters,
                    strict,
                    ..
                } => match iters.as_slice() {
                    [first @ Object::Iter(x), Object::Iter(y)] if !Rc::ptr_eq(x, y) => {
                        Some((func.clone(), x.clone(), y.clone(), first.clone(), *strict))
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some((func, x, y, first, strict)) = pair_fn {
                let pure = pure_callback_maybe(&func);
                if let Some(n) = x.try_borrow().ok().and_then(|c| c.remaining()) {
                    out.reserve(n);
                }
                loop {
                    let args = match cursor_pair_next(&x, &y) {
                        Some((a, c)) => [a, c],
                        // (A `str`'s or `bytes`' cursor, peeked then stepped.)
                        None => match (cursor_peek(&x), cursor_peek(&y)) {
                            (Some(a), Some(c))
                                if cursor_advance(&x).is_some() && cursor_advance(&y).is_some() =>
                            {
                                [a, c]
                            }
                            _ => break,
                        },
                    };
                    let done = if pure {
                        self.pure_callback_fn(&func, &args, true)
                    } else {
                        None
                    };
                    let r = match done {
                        Some(r) => {
                            let [a, c] = args;
                            self.release_item(a);
                            self.release_item(c);
                            Ok(r)
                        }
                        // (Both items are taken: the full call answers them.)
                        None => self.callback_call(&func, Vec::from(args), globals),
                    };
                    match r {
                        Ok(r) => out.push(r),
                        Err(e) if is_stop_iteration(&e) => return Ok(true),
                        Err(e) => return Err(e),
                    }
                }
                return Ok(!strict && cursor_end_quietly(&first).is_some());
            }
        }
        let (func, source, filter) = match &*l.state.borrow() {
            LazyIterKind::Map { func, iters, .. } if iters.len() == 1 => {
                (func.clone(), iters[0].clone(), false)
            }
            LazyIterKind::Filter { func, source } => (func.clone(), source.clone(), true),
            LazyIterKind::Repeat { times: Some(n), .. } => {
                out.reserve(usize::try_from(*n).unwrap_or(0).min(1 << 16));
                return Ok(false);
            }
            _ => return Ok(false),
        };
        if let Object::Iter(c) = &source {
            if let Some(n) = c.try_borrow().ok().and_then(|c| c.remaining()) {
                out.reserve(if filter { n.min(64) } else { n });
            }
        }
        // (A callback's `StopIteration` ends the drain, as it ends a step:
        // see `Interpreter::lazy_iter_next`.)
        let stop = |e: RuntimeError| {
            if is_stop_iteration(&e) {
                Ok(true)
            } else {
                Err(e)
            }
        };
        if filter {
            if filter_seq_bulk(&func, &source, out) {
                return Ok(true);
            }
            // A leaf builtin predicate (`filter(str.isalpha, words)`), its
            // kind resolved once: each item through its body in place, as
            // the `map` lane below runs one; an item it declines or raises
            // on takes the full call. The item is taken first, so the
            // result's full truth test may run code.
            let leaf = match &func {
                Object::Builtin(b) => self.leaf_call_kind(b).map(|k| (b.clone(), k)),
                _ => None,
            };
            if let Some((b, kind)) = leaf {
                loop {
                    let v = match self.seq_step_source(&source, globals) {
                        Ok(Some(v)) => v,
                        Ok(None) => return Ok(true),
                        Err(e) => return stop(e),
                    };
                    let r = match self.leaf_builtin_call(kind, &b, std::slice::from_ref(&v)) {
                        Some(Ok(r)) => r,
                        _ => match self.seq_call1(&func, v.clone(), globals) {
                            Ok(r) => r,
                            Err(e) => return stop(e),
                        },
                    };
                    let keep = match scalar_truth(&r) {
                        Some(t) => t,
                        None => {
                            let t = self.obj_truthy(&r, globals);
                            self.release(r);
                            match t {
                                Ok(t) => t,
                                Err(e) => return stop(e),
                            }
                        }
                    };
                    if keep {
                        out.push(v);
                    } else {
                        self.release(v);
                    }
                }
            }
            #[cfg(feature = "jit")]
            if let (Object::Function(f), Object::Iter(c)) = (&func, &source) {
                self.settled_filter_drain(f, c, out);
            }
            loop {
                match self.filter_next(&func, &source, globals) {
                    Ok(Some(v)) => out.push(v),
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                }
            }
        }
        // `map(d.__getitem__, xs)` of a dict or a dict subclass's
        // (`urllib.parse.quote`'s byte quoter): each item found in the
        // table by the native probe, as `dict.__getitem__`'s leaf half finds
        // it; an item that misses (a subclass's `__missing__` may serve it)
        // or that the probe can't key takes the full call.
        let table = match &func {
            Object::BoundMethod(bm) if !bm.redispatch_descriptor => match &bm.function {
                Object::Builtin(b)
                    if matches!(self.leaf_call_kind(b), Some(LeafKind::Fast(f))
                        if f as usize
                            == crate::builtins::dict_getitem_leaf as crate::leaf_builtins::Fast as usize) =>
                {
                    crate::builtins::leaf_dict_of(&bm.receiver).cloned()
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(d) = table {
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                let hit = crate::object::LeafProbe::new(&v)
                    .and_then(|p| d.try_borrow().ok()?.get(&p).cloned());
                match hit {
                    Some(r) => {
                        self.release_item(v);
                        out.push(r);
                    }
                    None => match self.seq_call1(&func, v, globals) {
                        Ok(r) => out.push(r),
                        Err(e) => return stop(e),
                    },
                }
            }
        }
        // A callback that reads one part of each item
        // (`map(itemgetter(1), pairs)`, `map(attrgetter("x"), objs)`, a
        // lambda doing either), its shape read once: each item's part,
        // read with no call; an item whose part the read doesn't settle
        // takes the full call.
        let part = part_key(&func);
        if let Some(shape @ (crate::PartShape::Index(_) | crate::PartShape::Key(_))) = &part {
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                let r = match crate::part_value(shape, &v) {
                    Some(r) => {
                        self.release(v);
                        Ok(r)
                    }
                    None => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        if let Some(shape) = part {
            // An attribute's place among the shared names of the last
            // item's class, under that class's version (see
            // `attr_field_place`): a run of one class's instances reads
            // the value there, with no lookup of the name.
            let mut place: Option<(Rc<TypeObject>, u64, usize)> = None;
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                let placed = match (&v, &place) {
                    (Object::Instance(i), Some((cls, ver, idx)))
                        if std::ptr::eq(i.cls_raw(), Rc::as_ptr(cls))
                            && cls.attr_version.peek() == *ver
                            && i.native.get().is_none() =>
                    {
                        // SAFETY: a read that runs no code, the value
                        // cloned out at once.
                        unsafe { i.split_field(*idx) }.cloned()
                    }
                    _ => None,
                };
                let r = match placed.or_else(|| crate::part_value(&shape, &v)) {
                    Some(r) => {
                        if placed_miss(place.as_ref(), &v) {
                            if let crate::PartShape::Attr(Object::Str(name)) = &shape {
                                place = attr_field_place(&v, name);
                            }
                        }
                        self.release(v);
                        Ok(r)
                    }
                    None => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        // An `operator.methodcaller` with no stored keywords, its name
        // and arguments read once: each plain instance's method, a
        // Python function, called with the instance first (frameless
        // when a pure leaf), as `seq_call1` calls it. The function is
        // remembered for the last item's class and that class's version,
        // so a run of one class's instances looks it up once.
        let caller = match &func {
            Object::Instance(inst) if Self::is_methodcaller(inst) => {
                match crate::stdlib::operator_accel::methodcaller_parts(inst) {
                    Some((Object::Str(name), Object::Tuple(stored))) => Some((name, stored)),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((name, stored)) = caller {
            let mut last: Option<(Rc<TypeObject>, u64, Rc<crate::object::PyFunction>)> = None;
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                let method = match &v {
                    Object::Instance(i) => match &last {
                        // (The class's checks stand with its version;
                        // the instance's own are made again.)
                        Some((cls, ver, f))
                            if std::ptr::eq(i.cls_raw(), Rc::as_ptr(cls))
                                && cls.attr_version.peek() == *ver
                                && i.native.get().is_none()
                                && i.attr_get_str(&name).is_none() =>
                        {
                            Some(f.clone())
                        }
                        _ => {
                            let f = Interpreter::plain_instance_method_named(&v, &name);
                            if let Some(f) = &f {
                                let cls = i.cls();
                                let ver = cls.attr_version.get();
                                last = Some((cls, ver, f.clone()));
                            }
                            f
                        }
                    },
                    _ => None,
                };
                let r = match method {
                    Some(f) => {
                        let mut args = self.pooled_scratch();
                        args.push(v);
                        args.extend(stored.iter().cloned());
                        match self.call_pure_leaf(&f, &args) {
                            Some(r) => {
                                // (Released as the full call releases them.)
                                for a in args.drain(..).rev() {
                                    self.release(a);
                                }
                                Ok(r)
                            }
                            None => self.call_python_owned(&f, args, Vec::new()),
                        }
                    }
                    None => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        // A placeholder-free `partial` with no stored keywords, resolved
        // once (its function and stored arguments are read-only): each
        // item is its function's last argument (see `seq_call1`).
        let partial = match &func {
            Object::Instance(inst) if Self::is_plain_partial(inst) => {
                crate::stdlib::functools_mod::with_partial_call(inst, |f, args, kw| {
                    kw.is_empty().then(|| (f.clone(), args.to_vec()))
                })
            }
            _ => None,
        };
        if let Some((f, stored)) = partial {
            let mut all = stored;
            let at = all.len();
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                all.truncate(at);
                all.push(v);
                let r = match self.pure_callback(&f, &all, true) {
                    Some(r) => Ok(r),
                    None => self.call(&f, &all, &[], globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        // A leaf builtin callback (`map(str.upper, words)`, `map(abs, xs)`),
        // its kind resolved once: each item through its body in place; one
        // it declines or raises on takes the full call (a leaf runs no
        // code, so nothing is observed twice).
        let leaf = match &func {
            Object::Builtin(b) => self.leaf_call_kind(b).map(|k| (b.clone(), k)),
            _ => None,
        };
        if let Some((b, kind)) = leaf {
            // (A list's, tuple's or range's own cursor, `map(len, words)`:
            // each item stepped off it in place, with no checked borrow;
            // its end, the loop's below.)
            if let Object::Iter(c) = &source {
                loop {
                    // SAFETY: a step that runs no code, ending here.
                    let Some(v) = (unsafe { c.peek_mut() }).and_then(PyIterator::pure_next) else {
                        break;
                    };
                    let r = match self.leaf_builtin_call(kind, &b, std::slice::from_ref(&v)) {
                        Some(Ok(r)) => {
                            self.release(v);
                            Ok(r)
                        }
                        _ => self.seq_call1(&func, v, globals),
                    };
                    match r {
                        Ok(r) => out.push(r),
                        Err(e) => return stop(e),
                    }
                }
            }
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                let r = match self.leaf_builtin_call(kind, &b, std::slice::from_ref(&v)) {
                    Some(Ok(r)) => {
                        self.release(v);
                        Ok(r)
                    }
                    _ => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        // A leaf method's fast half bound to an instance of a built-in
        // subclass (`map(_Quoter(safe).__getitem__, bs)` in
        // `urllib.parse.quote`), resolved once: each item through it, on
        // views of the receiver and the item; one it declines takes the
        // full call.
        let bound_fast = match &func {
            Object::BoundMethod(bm)
                if !bm.redispatch_descriptor && matches!(bm.receiver, Object::Instance(_)) =>
            {
                match &bm.function {
                    Object::Builtin(b) if b.binds_instance => match self.leaf_call_kind(b) {
                        Some(LeafKind::Fast(f)) => Some((f, bm.receiver.clone())),
                        _ => None,
                    },
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some((fast, recv)) = bound_fast {
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                // SAFETY: bitwise views of the live receiver and item, never
                // dropped (the fast half clones what it keeps).
                let views = std::mem::ManuallyDrop::new(unsafe {
                    [
                        std::ptr::read(&raw const recv),
                        std::ptr::read(&raw const v),
                    ]
                });
                let r = match fast(&views[..]) {
                    Some(Ok(r)) => {
                        self.release(v);
                        Ok(r)
                    }
                    _ => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        // An instance whose class's native `__call__` has a fast half
        // (`map(itemgetter(0), pairs)`), resolved once: each item through
        // it with the instance first, on views; one it declines takes the
        // full call.
        let inst_fast = match &func {
            Object::Instance(inst) => {
                Self::instance_call_native(inst).and_then(|b| match self.leaf_call_kind(&b) {
                    Some(LeafKind::Fast(f)) => Some(f),
                    _ => None,
                })
            }
            _ => None,
        };
        if let Some(fast) = inst_fast {
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                // SAFETY: bitwise views of the live instance and item, never
                // dropped (the fast half clones what it keeps).
                let views = std::mem::ManuallyDrop::new(unsafe {
                    [
                        std::ptr::read(&raw const func),
                        std::ptr::read(&raw const v),
                    ]
                });
                let r = match fast(&views[..]) {
                    Some(Ok(r)) => {
                        self.release(v);
                        Ok(r)
                    }
                    _ => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        // A Python function (`list(map(f, xs))`): each item straight
        // through a warm leaf's native code; an item it declines takes
        // the full call, and a function that isn't such a leaf (now, or
        // any more) the general callback's lanes.
        #[cfg(feature = "jit")]
        if let Object::Function(f) = &func {
            if let Object::Iter(c) = &source {
                self.settled_leaf_drain(f, c, out);
            }
            loop {
                let v = match self.seq_step_source(&source, globals) {
                    Ok(Some(v)) => v,
                    Ok(None) => return Ok(true),
                    Err(e) => return stop(e),
                };
                let r = match self.leaf_fast_call(f, None, std::slice::from_ref(&v), true) {
                    Some(Some(r)) => {
                        self.release_item(v);
                        Ok(r)
                    }
                    Some(None) => {
                        let mut args = self.pooled_scratch();
                        args.push(v);
                        self.call_python_owned(f, args, Vec::new())
                    }
                    None => self.seq_call1(&func, v, globals),
                };
                match r {
                    Ok(r) => out.push(r),
                    Err(e) => return stop(e),
                }
            }
        }
        loop {
            let v = match self.seq_step_source(&source, globals) {
                Ok(Some(v)) => v,
                Ok(None) => return Ok(true),
                Err(e) => return stop(e),
            };
            match self.seq_call1(&func, v, globals) {
                Ok(r) => out.push(r),
                Err(e) => return stop(e),
            }
        }
    }

    /// An exact `map`/`filter`/`zip` built from positional arguments
    /// without the interpreter (the core loop's `CALL`): `None` when an
    /// argument needs `iter()` to run code, or the call would raise.
    pub(crate) fn seq_new_pure(ty: SeqType, args: &[Object]) -> Option<Object> {
        Self::seq_new_pure_strict(ty, args, false)
    }

    /// `zip(*its, strict=True)` and `map(f, *its, strict=True)` of a plain
    /// `bool` flag (compiled `CALL_KW`'s operands: the type, the empty self
    /// slot, the positionals, the flag, the names tuple), built as
    /// [`Self::seq_new_pure`] builds the positional call. `None` for any
    /// other shape.
    #[cfg(feature = "jit")]
    pub(crate) fn seq_new_strict_kw(ops: &[Object], argc: usize) -> Option<Object> {
        let bt = builtin_types();
        let (Object::Type(t), Object::Unbound, Some(Object::Tuple(names))) =
            (ops.first()?, ops.get(1)?, ops.last())
        else {
            return None;
        };
        let ty = if Rc::ptr_eq(t, &bt.zip_) {
            SeqType::Zip
        } else if Rc::ptr_eq(t, &bt.map_) {
            SeqType::Map
        } else {
            return None;
        };
        if ops.len() != argc + 4
            || !matches!(&names[..], [Object::Str(n)] if n.as_ref() == "strict")
        {
            return None;
        }
        let Object::Bool(strict) = ops[2 + argc] else {
            return None;
        };
        if !Self::core_all_droppable(ops) {
            return None;
        }
        Self::seq_new_pure_strict(ty, &ops[2..2 + argc], strict)
    }

    fn seq_new_pure_strict(ty: SeqType, args: &[Object], strict: bool) -> Option<Object> {
        Some(match ty {
            SeqType::Map => {
                let (func, sources) = args.split_first()?;
                if sources.is_empty() {
                    return None;
                }
                let iters = sources.iter().map(pure_iter).collect::<Option<Vec<_>>>()?;
                lazy(LazyIterKind::Map {
                    func: func.clone(),
                    iters,
                    strict,
                })
            }
            SeqType::Filter => {
                let [func, source] = args else {
                    return None;
                };
                lazy(LazyIterKind::Filter {
                    func: func.clone(),
                    source: pure_iter(source)?,
                })
            }
            SeqType::Zip => {
                let iters = args.iter().map(pure_iter).collect::<Option<Vec<_>>>()?;
                lazy(LazyIterKind::Zip {
                    iters,
                    strict,
                    result: None,
                    spare: None,
                    held: Vec::new(),
                    distinct: None,
                })
            }
        })
    }

    /// The `strict=` keyword of `map`/`zip` (`|$p` in CPython: truth of
    /// the value); any other keyword is rejected.
    fn seq_strict_kw(
        &mut self,
        ty: SeqType,
        kwargs: &[(String, Object)],
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<bool, RuntimeError> {
        let mut strict = false;
        for (k, v) in kwargs {
            if k != "strict" {
                return Err(type_error(format!(
                    "{}() got an unexpected keyword argument '{k}'",
                    ty.name()
                )));
            }
            strict = self.obj_truthy(v, globals)?;
        }
        Ok(strict)
    }

    /// `map(...)`, `filter(...)`, or `zip(...)`: the adapter state for
    /// `cls` (the exact type, or a subclass whose payload this becomes),
    /// with CPython's argument checks and `iter()` of every source at
    /// construction.
    fn seq_build(
        &mut self,
        ty: SeqType,
        cls: &Rc<TypeObject>,
        args: &[Object],
        kwargs: &[(String, Object)],
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Object, RuntimeError> {
        match ty {
            SeqType::Map => {
                let strict = self.seq_strict_kw(ty, kwargs, globals)?;
                if args.len() < 2 {
                    return Err(type_error("map() must have at least two arguments."));
                }
                let mut iters = Vec::with_capacity(args.len() - 1);
                for a in &args[1..] {
                    iters.push(self.make_iter(a, globals)?);
                }
                Ok(lazy(LazyIterKind::Map {
                    func: args[0].clone(),
                    iters,
                    strict,
                }))
            }
            SeqType::Filter => {
                // CPython's `filter_new`: keywords are an error unless a
                // subclass overrides `__init__` (which then owns them).
                if !kwargs.is_empty() {
                    let own_init = !Rc::ptr_eq(cls, &builtin_types().filter_)
                        && cls
                            .lookup("__init__")
                            .is_some_and(|i| !matches!(i, Object::Builtin(_)));
                    if !own_init {
                        return Err(type_error("filter() takes no keyword arguments"));
                    }
                }
                if args.len() != 2 {
                    return Err(type_error(format!(
                        "filter expected 2 arguments, got {}",
                        args.len()
                    )));
                }
                let source = self.make_iter(&args[1], globals)?;
                Ok(lazy(LazyIterKind::Filter {
                    func: args[0].clone(),
                    source,
                }))
            }
            SeqType::Zip => {
                let strict = self.seq_strict_kw(ty, kwargs, globals)?;
                let mut iters = Vec::with_capacity(args.len());
                for a in args {
                    iters.push(self.make_iter(a, globals)?);
                }
                Ok(lazy(LazyIterKind::Zip {
                    iters,
                    strict,
                    result: None,
                    spare: None,
                    held: Vec::new(),
                    distinct: None,
                }))
            }
        }
    }

    /// Call `map`, `filter`, or `zip` (the exact type).
    pub(crate) fn seq_new(
        &mut self,
        ty: SeqType,
        args: &[Object],
        kwargs: &[(String, Object)],
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Object, RuntimeError> {
        if kwargs.is_empty() {
            if let Some(obj) = Self::seq_new_pure(ty, args) {
                return Ok(obj);
            }
        }
        self.seq_build(ty, &ty.type_object(), args, kwargs, globals)
    }

    /// `enumerate(source, start)` over a source only the interpreter can
    /// iterate; `start` is already an index (`Int` or `Long`).
    pub(crate) fn enumerate_lazy(
        &mut self,
        iterable: &Object,
        start: Option<&Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Object, RuntimeError> {
        let source = self.make_iter(iterable, globals)?;
        let (count, count_big) = match start {
            None => (0, None),
            Some(s) => match crate::builtins::coerce_index_object(s)? {
                Object::Int(i) => (i, None),
                Object::Long(b) => match i64::try_from(&*b) {
                    Ok(i) => (i, None),
                    Err(_) => (0, Some(Object::Long(b))),
                },
                other => (0, Some(other)),
            },
        };
        Ok(lazy(LazyIterKind::Enumerate {
            source,
            count,
            count_big,
        }))
    }

    /// Step a `map`, `filter`, `zip`, or `enumerate` adapter: `None`
    /// when `l` is another kind.
    pub(crate) fn seq_lazy_next(
        &mut self,
        l: &Rc<PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        enum Step {
            Map1(Object, Object),
            MapN(Object, usize, bool),
            Filter(Object, Object),
            Zip(usize, bool),
            Enumerate(Object),
        }
        // Copy out what the step needs: the callbacks and sources may
        // re-enter this very adapter, so no borrow survives a call.
        let step = match &*l.state.borrow() {
            LazyIterKind::Map {
                func,
                iters,
                strict,
            } => {
                if iters.len() == 1 && !*strict {
                    Step::Map1(func.clone(), iters[0].clone())
                } else {
                    Step::MapN(func.clone(), iters.len(), *strict)
                }
            }
            LazyIterKind::Filter { func, source } => Step::Filter(func.clone(), source.clone()),
            LazyIterKind::Zip { iters, strict, .. } => Step::Zip(iters.len(), *strict),
            LazyIterKind::Enumerate { source, .. } => Step::Enumerate(source.clone()),
            _ => return None,
        };
        Some(match step {
            Step::Map1(func, it) => match self.seq_step_source(&it, globals) {
                Ok(Some(v)) => self.seq_call1(&func, v, globals).map(Some),
                other => other,
            },
            Step::MapN(func, n, strict) => match self.seq_pull_all(l, n, strict, "map", globals) {
                Ok(Some(args)) => self.callback_call(&func, args, globals).map(Some),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            },
            Step::Filter(func, source) => self.filter_next(&func, &source, globals),
            Step::Zip(n, strict) => {
                if n == 0 {
                    Ok(None)
                } else {
                    self.seq_pull_all(l, n, strict, "zip", globals)
                        .map(|r| r.map(Object::new_tuple))
                }
            }
            Step::Enumerate(source) => match self.seq_step_source(&source, globals) {
                Ok(Some(v)) => Ok(Some(Self::enumerate_advance(l, v))),
                other => other,
            },
        })
    }

    /// The pairs of a non-strict two-source `zip` (`dict(zip(ks, vs))`),
    /// stepped as the zip steps them: the first source, then the second,
    /// until either ends (an item the first gave is dropped when the second
    /// has none, as the zip drops it). `None`, nothing stepped, for any
    /// other iterable.
    pub(crate) fn zip2_pairs(
        &mut self,
        it: &Object,
        globals: &Rc<RefCell<DictData>>,
    ) -> Option<Result<Vec<(Object, Object)>, RuntimeError>> {
        let Object::LazyIter(l) = it else {
            return None;
        };
        let (a, b) = match &*l.state.try_borrow().ok()? {
            LazyIterKind::Zip {
                iters,
                strict: false,
                held,
                ..
            } if held.is_empty() && iters.len() == 2 => (iters[0].clone(), iters[1].clone()),
            _ => return None,
        };
        // Sources whose rows all read with no code run (lists, tuples,
        // ranges, strs, dicts and views over unchanged tables): at once.
        if let Some(rows) = zip_collect(l) {
            let pair = |row: Object| match &row {
                Object::Tuple(t) if t.len() == 2 => Some((t[0].clone(), t[1].clone())),
                _ => None,
            };
            // (A two-source zip's rows are pairs.)
            return Some(Ok(rows
                .into_iter()
                .map(|row| pair(row).expect("a two-source zip's row"))
                .collect()));
        }
        let mut out = Vec::new();
        // (As the consumer draining the zip, a source's `StopIteration`
        // is its end: an instance iterator's `__next__` raises one.)
        let step = |this: &mut Self, src: &Object| match this.seq_step_source(src, globals) {
            Err(e) if is_stop_iteration(&e) => Ok(None),
            r => r,
        };
        Some((|| loop {
            // (A callback's calls in a row, while the first source's steps
            // are plain: `dict(zip(xs, map(f, xs)))`.)
            #[cfg(feature = "jit")]
            if let (Object::Iter(first), Object::LazyIter(calls)) = (&a, &b) {
                match self.kept_pairs(first, calls, globals, &mut out) {
                    None => {}
                    Some(Err(e)) if is_stop_iteration(&e) => return Ok(out),
                    Some(Err(e)) => return Err(e),
                    Some(Ok(true)) => return Ok(out),
                    Some(Ok(false)) => {}
                }
            }
            let Some(x) = step(self, &a)? else {
                return Ok(out);
            };
            let Some(y) = step(self, &b)? else {
                self.release(x);
                return Ok(out);
            };
            out.push((x, y));
        })())
    }

    /// The `(index, value)` pair for `v`, advancing a lazy enumerate's
    /// counter (CPython counts only produced items).
    fn enumerate_advance(l: &PyLazyIter, v: Object) -> Object {
        let mut st = l.state.borrow_mut();
        let LazyIterKind::Enumerate {
            count, count_big, ..
        } = &mut *st
        else {
            return Object::new_tuple_array([Object::None, v]);
        };
        let idx = match count_big {
            Some(big) => {
                let cur = big.clone();
                let next = match &cur {
                    Object::Long(b) => Object::int_from_bigint((**b).clone() + 1),
                    Object::Int(i) => Object::int_from_bigint(num_bigint::BigInt::from(*i) + 1),
                    other => other.clone(),
                };
                *big = next;
                cur
            }
            None => {
                let i = *count;
                match count.checked_add(1) {
                    Some(n) => *count = n,
                    None => {
                        *count_big = Some(Object::int_from_bigint(num_bigint::BigInt::from(i) + 1))
                    }
                }
                Object::Int(i)
            }
        };
        Object::new_tuple_array([idx, v])
    }

    /// One item from each of the `n` sources of a `map`/`zip`, or `None`
    /// at the shortest's end, with the strict-mode length checks.
    fn seq_pull_all(
        &mut self,
        l: &PyLazyIter,
        n: usize,
        strict: bool,
        name: &str,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<Vec<Object>>, RuntimeError> {
        let source = |l: &PyLazyIter, i: usize| -> Option<Object> {
            match &*l.state.borrow() {
                LazyIterKind::Map { iters, .. } | LazyIterKind::Zip { iters, .. } => {
                    iters.get(i).cloned()
                }
                _ => None,
            }
        };
        // (What the frame JIT's direct step already took from the first
        // sources of this step, if it stopped partway: see
        // `Self::lazy_gen_pair`. Taken before anything runs, so a raise
        // below drops it, as CPython drops a step's items.)
        let mut items = match &mut *l.state.borrow_mut() {
            LazyIterKind::Zip { held, .. } if !held.is_empty() => std::mem::take(held),
            _ => Vec::with_capacity(n),
        };
        for i in items.len()..n {
            let Some(it) = source(l, i) else {
                return Ok(None);
            };
            // (Strict mode's checks clear a `StopIteration`, as they read on.)
            let step = if strict {
                self.iter_next(&it, globals)?
            } else {
                self.seq_step_source(&it, globals)?
            };
            match step {
                Some(v) => items.push(v),
                None if !strict => return Ok(None),
                None => {
                    if i > 0 {
                        return Err(value_error(format!(
                            "{name}() argument {} is shorter than {}",
                            i + 1,
                            arg_range(i)
                        )));
                    }
                    // The first source is exhausted: strict mode requires
                    // every other to be exhausted too.
                    for j in 1..n {
                        let Some(it) = source(l, j) else {
                            break;
                        };
                        if self.iter_next(&it, globals)?.is_some() {
                            return Err(value_error(format!(
                                "{name}() argument {} is longer than {}",
                                j + 1,
                                arg_range(j)
                            )));
                        }
                    }
                    return Ok(None);
                }
            }
        }
        Ok(Some(items))
    }

    /// CPython's `filter_next`: `None` and `bool` test items directly.
    fn filter_next(
        &mut self,
        func: &Object,
        source: &Object,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<Object>, RuntimeError> {
        let check_true = match func {
            Object::None => true,
            Object::Type(t) => Rc::ptr_eq(t, &builtin_types().bool_),
            _ => false,
        };
        // A plain sequence cursor's items whose truth is plain data, stepped
        // in place: anything else (an item whose `__bool__` could run code,
        // the end) is the general step's, from where this one stopped.
        if check_true {
            if let Object::Iter(it) = source {
                // SAFETY: nothing below runs code while the view lives (a
                // falsy item dropped here is a scalar or a `str`).
                if let Some(cursor) = unsafe { it.peek_mut() } {
                    while let Some(item) = cursor.pure_peek() {
                        match scalar_truth(&item) {
                            Some(true) => {
                                cursor.pure_skip();
                                return Ok(Some(item));
                            }
                            Some(false) => {
                                cursor.pure_skip();
                            }
                            None => break,
                        }
                    }
                }
            }
        }
        // A warm pure leaf's predicate (`lambda v: v & 1`) over a plain
        // cursor: each item stepped in place and the predicate's native
        // code entered from here, its plain result's truth read at once,
        // where every item went through the general step, the callback's
        // three layers and a release of the argument's copy. An item the
        // leaf declines takes the general call; the end is the general
        // step's to find.
        #[cfg(feature = "jit")]
        if let (Object::Function(f), Object::Iter(it)) = (func, source) {
            // (Settled once, while the predicate and its result's truth run
            // no code.)
            let mut run = self.settled_leaf(f);
            let mut part = match run {
                Some(_) => None,
                None => crate::lambda_part(f).map(PartRead::new),
            };
            loop {
                let item = {
                    // SAFETY: the view ends with this block, ahead of
                    // anything that could run code.
                    let Some(cursor) = (unsafe { it.peek_mut() }) else {
                        break;
                    };
                    let Some(item) = cursor.pure_peek() else {
                        break;
                    };
                    cursor.pure_skip();
                    item
                };
                if let Some(leaf) = &mut run {
                    if let Some(keep) = leaf.call(self, &item).and_then(|r| scalar_truth(&r)) {
                        if keep {
                            return Ok(Some(item));
                        }
                        continue;
                    }
                    run = None;
                }
                if let Some(read) = &mut part {
                    if let Some(keep) = read.read(&item).and_then(|r| scalar_truth(&r)) {
                        if keep {
                            return Ok(Some(item));
                        }
                        continue;
                    }
                    part = None;
                }
                let keep = match self.leaf_fast_call(f, None, std::slice::from_ref(&item), true) {
                    Some(Some(r)) => match scalar_truth(&r) {
                        Some(keep) => keep,
                        None => self.obj_truthy(&r, globals)?,
                    },
                    _ => {
                        let r = self.seq_call1(func, item.clone(), globals)?;
                        self.obj_truthy(&r, globals)?
                    }
                };
                if keep {
                    return Ok(Some(item));
                }
            }
        }
        loop {
            let Some(item) = self.seq_step_source(source, globals)? else {
                return Ok(None);
            };
            let keep = if check_true {
                self.obj_truthy(&item, globals)?
            } else {
                let r = self.seq_call1(func, item.clone(), globals)?;
                self.obj_truthy(&r, globals)?
            };
            if keep {
                return Ok(Some(item));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The types' methods. Each serves an exact instance (the adapter itself)
// and a subclass instance (whose native payload is the adapter).
// ---------------------------------------------------------------------------

/// The adapter behind `obj`, an exact instance or a subclass instance.
fn adapter_of(obj: &Object) -> Option<Rc<PyLazyIter>> {
    match obj {
        Object::LazyIter(l) => Some(l.clone()),
        Object::Instance(inst) => match inst.native.get() {
            Some(Object::LazyIter(l)) => Some(l.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn interp() -> Result<&'static mut Interpreter, RuntimeError> {
    crate::builtins::reentrant_interp()
}

fn descriptor_error(name: &str, ty: SeqType) -> RuntimeError {
    type_error(format!(
        "descriptor '{name}' requires a '{}' object",
        ty.name()
    ))
}

/// `type.__new__(cls, *args, **kwargs)`.
fn seq_type_new(
    ty: SeqType,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let Some(Object::Type(cls)) = args.first() else {
        return Err(type_error(format!(
            "{}.__new__(X): X is not a type object",
            ty.name()
        )));
    };
    if SeqType::of_class(cls) != Some(ty) {
        return Err(type_error(format!(
            "{}.__new__({}): {} is not a subtype of {}",
            ty.name(),
            cls.name,
            cls.name,
            ty.name()
        )));
    }
    let interp = interp()?;
    let globals = interp.builtins_dict();
    let adapter = interp.seq_build(ty, cls, &args[1..], kwargs, &globals)?;
    if Rc::ptr_eq(cls, &ty.type_object()) {
        return Ok(adapter);
    }
    let inst = Object::Instance(Rc::new(PyInstance::with_native(cls.clone(), adapter)));
    crate::gc_trace::track(&inst);
    Ok(inst)
}

/// `__iter__`: an adapter is its own iterator.
fn seq_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    args.first()
        .cloned()
        .ok_or_else(|| type_error("__iter__() missing self"))
}

/// `__next__`.
pub(crate) fn seq_next(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(l) = args.first().and_then(adapter_of) else {
        return Err(type_error("descriptor '__next__' requires an iterator"));
    };
    let interp = interp()?;
    let globals = interp.builtins_dict();
    // (A `StopIteration` its source raised goes on, value and all.)
    match interp.lazy_iter_step(&l, &globals)? {
        Some(v) => Ok(v),
        None => Err(crate::error::stop_iteration()),
    }
}

/// The class `__reduce__` names: the instance's own type.
fn reduce_class(obj: &Object) -> Object {
    Object::Type(crate::builtins::class_of(obj))
}

/// `__reduce__` of `map`, `filter`, and `zip` (CPython's `map_reduce`,
/// `filter_reduce`, `zip_reduce`).
fn seq_reduce(ty: SeqType, args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(slf) = args.first() else {
        return Err(descriptor_error("__reduce__", ty));
    };
    let Some(l) = adapter_of(slf) else {
        return Err(descriptor_error("__reduce__", ty));
    };
    let cls = reduce_class(slf);
    let st = l.state.borrow();
    Ok(match (&*st, ty) {
        (
            LazyIterKind::Map {
                func,
                iters,
                strict,
            },
            SeqType::Map,
        ) => {
            let mut a = Vec::with_capacity(iters.len() + 1);
            a.push(func.clone());
            a.extend(iters.iter().cloned());
            if *strict {
                Object::new_tuple_array([cls, Object::new_tuple(a), Object::Bool(true)])
            } else {
                Object::new_tuple_array([cls, Object::new_tuple(a)])
            }
        }
        (LazyIterKind::Filter { func, source }, SeqType::Filter) => {
            Object::new_tuple_array([cls, Object::new_tuple_array([func.clone(), source.clone()])])
        }
        (LazyIterKind::Zip { iters, strict, .. }, SeqType::Zip) => {
            let a = Object::new_tuple(iters.clone());
            if *strict {
                Object::new_tuple_array([cls, a, Object::Bool(true)])
            } else {
                Object::new_tuple_array([cls, a])
            }
        }
        _ => return Err(descriptor_error("__reduce__", ty)),
    })
}

/// `__setstate__` of `map` and `zip`: the strict flag.
fn seq_setstate(ty: SeqType, args: &[Object]) -> Result<Object, RuntimeError> {
    let [slf, state] = args else {
        return Err(type_error(format!(
            "__setstate__() takes exactly one argument ({} given)",
            args.len().saturating_sub(1)
        )));
    };
    let Some(l) = adapter_of(slf) else {
        return Err(descriptor_error("__setstate__", ty));
    };
    let interp = interp()?;
    let flag = interp.op_truth(state)?;
    match &mut *l.state.borrow_mut() {
        LazyIterKind::Map { strict, .. } | LazyIterKind::Zip { strict, .. } => *strict = flag,
        _ => return Err(descriptor_error("__setstate__", ty)),
    }
    Ok(Object::None)
}

/// `enumerate.__reduce__` of a lazy enumerate: `(enumerate, (it, index))`.
pub(crate) fn enumerate_reduce(l: &PyLazyIter, cls: Object) -> Option<Object> {
    let st = l.state.borrow();
    let LazyIterKind::Enumerate {
        source,
        count,
        count_big,
    } = &*st
    else {
        return None;
    };
    let index = count_big.clone().unwrap_or(Object::Int(*count));
    Some(Object::new_tuple_array([
        cls,
        Object::new_tuple_array([source.clone(), index]),
    ]))
}

fn method(name: &'static str, f: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(f),
        call_kw: None,
    }))
}

fn put(ty: &TypeObject, name: &'static str, value: Object) {
    ty.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static(name)), value);
}

/// Fill in the `map`, `filter`, and `zip` type dicts.
pub(crate) fn install(bt: &BuiltinTypes) {
    for (ty, which) in [
        (&bt.map_, SeqType::Map),
        (&bt.filter_, SeqType::Filter),
        (&bt.zip_, SeqType::Zip),
    ] {
        put(
            ty,
            "__new__",
            Object::Builtin(Rc::new(BuiltinFn {
                name: "__new__",
                binds_instance: false,
                call: Box::new(move |args| seq_type_new(which, args, &[])),
                call_kw: Some(Box::new(move |args, kwargs| {
                    seq_type_new(which, args, kwargs)
                })),
            })),
        );
        put(ty, "__iter__", method("__iter__", seq_iter));
        put(ty, "__next__", method("__next__", seq_next));
        put(
            ty,
            "__reduce__",
            Object::Builtin(Rc::new(BuiltinFn {
                name: "__reduce__",
                binds_instance: true,
                call: Box::new(move |args| seq_reduce(which, args)),
                call_kw: None,
            })),
        );
        if which != SeqType::Filter {
            put(
                ty,
                "__setstate__",
                Object::Builtin(Rc::new(BuiltinFn {
                    name: "__setstate__",
                    binds_instance: true,
                    call: Box::new(move |args| seq_setstate(which, args)),
                    call_kw: None,
                })),
            );
        }
    }
    // `callable_iterator`: no constructor (CPython's has no `tp_new`).
    let ci = &bt.callable_iterator_;
    put(
        ci,
        "__new__",
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__new__",
            binds_instance: false,
            call: Box::new(|_| Err(type_error("cannot create 'callable_iterator' instances"))),
            call_kw: None,
        })),
    );
    put(ci, "__iter__", method("__iter__", seq_iter));
    put(ci, "__next__", method("__next__", seq_next));
    put(ci, "__reduce__", method("__reduce__", calliter_reduce));
}

/// `iter(callable, sentinel)`: a `callable_iterator` (the caller checked
/// that `callable` is one).
pub(crate) fn callable_iter(callable: Object, sentinel: Object) -> Object {
    lazy(LazyIterKind::CallIter {
        pair: Some((callable, sentinel)),
    })
}

/// `callable_iterator.__reduce__`: `(iter, (callable, sentinel))`, or
/// `(iter, ((),))` once exhausted (CPython's `calliter_reduce`, which
/// looks `iter` up first: the lookup may run code that exhausts it).
fn calliter_reduce(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(Object::LazyIter(l)) = args.first() else {
        return Err(type_error(
            "descriptor '__reduce__' requires a 'callable_iterator'",
        ));
    };
    let iter = interp()?.reduce_builtin("iter")?;
    let pair = match &*l.state.borrow() {
        LazyIterKind::CallIter { pair } => pair.clone(),
        _ => {
            return Err(type_error(
                "descriptor '__reduce__' requires a 'callable_iterator'",
            ))
        }
    };
    let args = match pair {
        Some((callable, sentinel)) => Object::new_tuple_array([callable, sentinel]),
        None => Object::new_tuple_array([Object::new_tuple_array([])]),
    };
    Ok(Object::new_tuple_array([iter, args]))
}

/// `enumerate`'s `(iterable, start=0)` from a call's arguments, with
/// CPython's argument-clinic errors.
pub(crate) fn enumerate_args(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<(Object, Option<Object>), RuntimeError> {
    if args.len() > 2 {
        return Err(type_error(format!(
            "enumerate() takes at most 2 arguments ({} given)",
            args.len()
        )));
    }
    let mut iterable = args.first().cloned();
    let mut start = args.get(1).cloned();
    for (k, v) in kwargs {
        let (slot, pos) = match k.as_str() {
            "iterable" => (&mut iterable, 1),
            "start" => (&mut start, 2),
            other => {
                return Err(type_error(format!(
                    "enumerate() got an unexpected keyword argument '{other}'"
                )))
            }
        };
        if slot.is_some() {
            return Err(type_error(format!(
                "argument for enumerate() given by name ('{k}') and position ({pos})"
            )));
        }
        *slot = Some(v.clone());
    }
    let Some(iterable) = iterable else {
        return Err(type_error(
            "enumerate() missing required argument 'iterable' (pos 1)",
        ));
    };
    Ok((iterable, start))
}

/// `__reduce__` of a lazy `enumerate`.
fn lazy_enumerate_reduce(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(slf) = args.first() else {
        return Err(type_error(
            "descriptor '__reduce__' requires an 'enumerate' object",
        ));
    };
    adapter_of(slf)
        .and_then(|l| enumerate_reduce(&l, reduce_class(slf)))
        .ok_or_else(|| type_error("descriptor '__reduce__' requires an 'enumerate' object"))
}

/// The methods a native adapter answers itself, ahead of its type's
/// dict: the iterator protocol of a lazy `enumerate` (whose type's
/// methods step `Object::Iter`s) and of a classless `itertools` core.
/// Whether every attribute load off `l` resolves through its type (no
/// [`lazy_special_method`] stands in for the type's `__next__`): an exact
/// `itertools` object, or a `map`, `filter` or `zip`.
pub(crate) fn lazy_methods_from_type(l: &PyLazyIter) -> bool {
    l.cls.is_some()
        || matches!(
            l.state.try_borrow().as_deref(),
            Ok(LazyIterKind::CallIter { .. })
        )
        || (l.is_builtin_kind()
            && !matches!(
                l.state.try_borrow().as_deref(),
                Ok(LazyIterKind::Enumerate { .. })
            ))
}

pub(crate) fn lazy_special_method(l: &PyLazyIter, name: &str) -> Option<Object> {
    if l.cls.is_some() {
        return None;
    }
    let is_enumerate = matches!(
        l.state.try_borrow().as_deref(),
        Ok(LazyIterKind::Enumerate { .. })
    );
    // (An exact `map`, `filter` or `zip`, and a `callable_iterator`,
    // answer through their types.)
    if lazy_methods_from_type(l) {
        return None;
    }
    match name {
        "__next__" => Some(method("__next__", seq_next)),
        "__iter__" => Some(method("__iter__", seq_iter)),
        "__reduce__" if is_enumerate => Some(method("__reduce__", lazy_enumerate_reduce)),
        _ => None,
    }
}

/// Whether `it`'s next step yields an item without running code or
/// releasing anything (see [`PyIterator::pure_ready`]); `leaf` also
/// excludes iterators that step another (`enumerate`, shared handles),
/// for adapters that step several sources which could alias.
fn src_ready(it: &Object, leaf: bool) -> bool {
    match it {
        // SAFETY: a read that runs no code.
        Object::Iter(c) => unsafe { c.peek() }.is_some_and(|c| {
            c.pure_ready()
                && !(leaf && matches!(c, PyIterator::Enumerate { .. } | PyIterator::Shared(_)))
        }),
        // An unbounded counter or repeater (`zip(count(), xs)`).
        // SAFETY: as above.
        Object::LazyIter(l) => unsafe { l.state.peek() }.is_some_and(|st| match st {
            LazyIterKind::Count {
                current: Object::Int(a),
                step: Object::Int(b),
            } => a.checked_add(*b).is_some(),
            LazyIterKind::Repeat { times, .. } => times.is_none_or(|t| t > 0),
            // A `chain` whose current source is a plain cursor with an
            // item left (`islice(chain(xs, ys), n)`), for one-source
            // adapters only: a `zip` could hold that cursor as another
            // source, and the chain's step would exhaust it for that one.
            // (A cursor, never another adapter: a chain may come to step
            // itself.)
            LazyIterKind::Chain { source, active } => {
                !leaf && chain_pure_ready(source.as_ref(), active.as_ref())
            }
            // A `cycle` over a plain cursor with an item left, or replaying
            // the items it saved (`islice(cycle(xs), n)`), for one-source
            // adapters only, as for `chain` (a cursor, never another
            // adapter, as its source).
            LazyIterKind::Cycle { source, saved, .. } => {
                !leaf
                    && match source {
                        Some(src @ Object::Iter(_)) => src_ready(src, false),
                        Some(_) => false,
                        // SAFETY: as above (a distinct cell).
                        None => unsafe { saved.peek() }.is_some_and(|b| !b.is_empty()),
                    }
            }
            _ => false,
        }),
        // An array's iterator with an item left (`zip(a, b)`).
        Object::Instance(it) => crate::stdlib::struct_mod::array_iter_ready(it),
        _ => false,
    }
}

/// Whether [`chain_pure_next`] has an item for `chain`'s state.
fn chain_pure_ready(source: Option<&Object>, active: Option<&Object>) -> bool {
    match active {
        Some(a @ Object::Iter(_)) if src_ready(a, false) => true,
        // (A cursor, never another adapter: a chain may come to step
        // itself.)
        Some(a) if !spent_cursor_droppable(a) => false,
        _ => chain_next_source(source).is_some(),
    }
}

/// `chain`'s next item where no code runs: the current source's, a plain
/// cursor's; or, that one spent (or none begun), the first item of the
/// next source, an exact list or tuple or a machine range with items
/// that a plain cursor over the sources holds next. `None`, touching nothing, otherwise.
/// (Releasing a spent cursor frees nothing: its sequence is held
/// elsewhere.)
fn chain_pure_next(source: &mut Option<Object>, active: &mut Option<Object>) -> Option<Object> {
    // The common step: the active source a plain cursor with an item.
    if let Some(Object::Iter(c)) = active.as_ref() {
        // SAFETY: a step that runs no code; the view ends with it.
        if let Some(v) = unsafe { c.peek_mut() }.and_then(PyIterator::pure_next) {
            return Some(v);
        }
    }
    if let Some(a) = active.as_ref() {
        if let Object::Iter(c) = a {
            if let Some(v) = cursor_peek(c) {
                cursor_advance(c)?;
                return Some(v);
            }
        }
        if !spent_cursor_droppable(a) {
            return None;
        }
    }
    let (sources, next) = chain_next_source(source.as_ref())?;
    // A spent cursor nothing else holds, moving on to a list or tuple:
    // pointed at it in place, past its first item (its old sequence is
    // held elsewhere, `spent_cursor_droppable` found).
    if let Some(Object::Iter(c)) = active.as_ref() {
        if Rc::strong_count(c) == 1 {
            // SAFETY: the cell's own view, alone; replacing its cursor
            // releases a sequence another owner holds, running no code.
            if let Some(cur) = unsafe { c.peek_mut() } {
                let made =
                    match &next {
                        // SAFETY: a read that runs no code.
                        Object::List(l) => unsafe { l.peek() }
                            .and_then(|v| v.first().cloned())
                            .map(|v| {
                                let fresh = PyIterator::List {
                                    items: l.clone(),
                                    index: 1,
                                    owner: None,
                                };
                                (fresh, v)
                            }),
                        Object::Tuple(t) => t.first().cloned().map(|v| {
                            let fresh = PyIterator::Tuple {
                                items: t.clone(),
                                index: 1,
                            };
                            (fresh, v)
                        }),
                        _ => None,
                    };
                if let Some((fresh, v)) = made {
                    cursor_advance(sources)?;
                    let old = std::mem::replace(cur, fresh);
                    drop(old);
                    drop(next);
                    return Some(v);
                }
            }
        }
    }
    let it = Rc::new(RefCell::new(next.make_iter().ok()?));
    let v = cursor_peek(&it)?;
    cursor_advance(&it)?;
    cursor_advance(sources)?;
    let old = active.replace(Object::Iter(it));
    drop(old);
    Some(v)
}

/// `chain`'s next item when its step runs no code (see
/// [`chain_pure_next`]), for compiled code's `for` over it: `None` for its
/// end and anything else, which the general step takes.
pub(crate) fn chain_step(l: &PyLazyIter) -> Option<Object> {
    // SAFETY: nothing below runs code; the view ends with this call.
    match unsafe { l.state.peek_mut() }? {
        LazyIterKind::Chain { source, active } => chain_pure_next(source, active),
        _ => None,
    }
}

/// The `chain` `l` past an iterable that has ended, where that and what
/// comes next run no code: a generator becomes the iterable at hand, and a
/// finished generator is let go ahead of anything else. `false`, nothing
/// touched, otherwise.
#[cfg(feature = "jit")]
pub(crate) fn chain_move_on(l: &PyLazyIter) -> bool {
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(LazyIterKind::Chain { source, active }) = (unsafe { l.state.peek_mut() }) else {
        return false;
    };
    let over = match &*active {
        None => true,
        Some(a) if matches!(past_ahead(a), Some(Object::Generator(_))) => {
            matches!(past_ahead(a), Some(Object::Generator(g)) if g.is_finished())
        }
        Some(a) => spent_cursor_droppable(a),
    };
    if !over {
        return false;
    }
    if let Some(Object::Iter(c)) = &*source {
        if let Some(next @ Object::Generator(_)) = cursor_peek(c) {
            if cursor_advance(c).is_none() {
                return false;
            }
            let old = active.replace(next);
            drop(old);
            return true;
        }
    }
    if !matches!(
        active.as_ref().and_then(past_ahead),
        Some(Object::Generator(_))
    ) {
        return false;
    }
    let old = active.take();
    drop(old);
    true
}

impl Interpreter {
    /// The next iterable of the `chain` `l`, between two of them, whose
    /// sources a generator gives, made the one in progress: `Some(true)`,
    /// or `Some(false)` at the sources' end, the chain then finished (as it
    /// is when the generator or the iterable's `iter()` raises). `None`,
    /// with nothing done, for any other chain.
    fn chain_open_next(
        &mut self,
        l: &Rc<PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<bool>, RuntimeError> {
        // SAFETY: a read that runs no code, ending with the match.
        let g = match unsafe { l.state.peek() } {
            Some(LazyIterKind::Chain {
                source: Some(Object::Generator(g)),
                active: None,
            }) => g.clone(),
            _ => return Ok(None),
        };
        let next = match self.gen_drain_next(&g, None) {
            Ok(Some(it @ Object::Generator(_))) => Ok(Some(it)),
            Ok(Some(it)) => self.make_iter(&it, globals).map(Some),
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        };
        let (next, more) = match next {
            Ok(Some(it)) => (Ok(Some(true)), Some(it)),
            Ok(None) => (Ok(Some(false)), None),
            Err(e) => (Err(e), None),
        };
        let old = match &mut *l.state.borrow_mut() {
            LazyIterKind::Chain { source, active } => {
                let source = if more.is_none() { source.take() } else { None };
                (source, std::mem::replace(active, more))
            }
            _ => (None, None),
        };
        drop(old);
        next
    }
}

/// The cursor over `chain`'s sources and its next one, where that is an
/// exact list or tuple with items.
fn chain_next_source(source: Option<&Object>) -> Option<(&Rc<RefCell<PyIterator>>, Object)> {
    let Some(Object::Iter(sources)) = source else {
        return None;
    };
    let next = cursor_peek(sources)?;
    let nonempty = match &next {
        // SAFETY: a read that runs no code.
        Object::List(l) => unsafe { l.peek() }.is_some_and(|v| !v.is_empty()),
        Object::Tuple(t) => !t.is_empty(),
        // (A machine range, `chain(range(5), range(3))`: one with no item
        // gives the caller's peek none, and nothing is taken.)
        Object::Range(r) => r.big.is_none(),
        _ => false,
    };
    nonempty.then_some((sources, next))
}

/// Whether `a`, `chain`'s current source, is a spent plain cursor whose
/// release frees nothing (its sequence, if any, held elsewhere too).
fn spent_cursor_droppable(a: &Object) -> bool {
    let Object::Iter(c) = a else {
        return false;
    };
    // SAFETY: a read that runs no code.
    let Some(cur) = (unsafe { c.peek() }) else {
        return false;
    };
    if cur.pure_ready() {
        return false;
    }
    match cur {
        PyIterator::List {
            items, owner: None, ..
        } => Rc::strong_count(c) > 1 || Rc::strong_count(items) > 1,
        PyIterator::Tuple { items, .. } => {
            Rc::strong_count(c) > 1 || crate::object::SharedTuple::strong_count(items) > 1
        }
        PyIterator::Range { .. } | PyIterator::Str { .. } => true,
        _ => false,
    }
}

/// The next item of a source [`src_ready`] admitted.
fn src_step(it: &Object) -> Option<Object> {
    match it {
        // SAFETY: the step runs no code (the source was found ready).
        Object::Iter(c) => unsafe { c.peek_mut() }?.next_value(),
        Object::LazyIter(l) => itertools_pure_next(l)?,
        // (An array's iterator found ready: its item.)
        Object::Instance(it) => match crate::stdlib::struct_mod::array_for_step(it, false) {
            crate::stdlib::struct_mod::ArrayStep::Item(v) => Some(v),
            _ => None,
        },
        _ => None,
    }
}

/// Whether every source of a several-source adapter can step purely and
/// none is another's alias (which one step could exhaust for the next).
fn srcs_ready(iters: &[Object], distinct: &mut Option<bool>) -> bool {
    iters.iter().all(|it| src_ready(it, true))
        && *distinct.get_or_insert_with(|| srcs_distinct(iters))
}

/// Whether no two of `iters` are the same iterator. (Sorted addresses for
/// more than a few: `zip(*rows)` has a source per row.)
fn srcs_distinct(iters: &[Object]) -> bool {
    let addr = |it: &Object| match it {
        Object::Iter(c) => Some(Rc::as_ptr(c) as usize),
        Object::LazyIter(l) => Some(Rc::as_ptr(l) as usize),
        Object::Instance(i) => Some(Rc::as_ptr(i) as usize),
        _ => None,
    };
    if iters.len() <= 8 {
        return iters.iter().enumerate().all(|(i, a)| {
            let a = addr(a);
            a.is_none() || iters[..i].iter().all(|b| addr(b) != a)
        });
    }
    // (An iterator nothing else holds is one source only: a transpose's
    // cursors, made by the `zip` itself.)
    if iters.iter().all(|it| match it {
        Object::Iter(c) => Rc::strong_count(c) == 1,
        Object::LazyIter(l) => Rc::strong_count(l) == 1,
        Object::Instance(i) => Rc::strong_count(i) == 1,
        _ => true,
    }) {
        return true;
    }
    let mut addrs: Vec<usize> = iters.iter().filter_map(addr).collect();
    addrs.sort_unstable();
    addrs.windows(2).all(|w| w[0] != w[1])
}

/// A two-source `zip`'s result for `x` and `y`: the previous one
/// refilled when the adapter holds it alone, else a fresh one.
#[inline]
fn pair_result(
    result: &mut Option<crate::object::SharedTuple>,
    spare: &mut Option<crate::object::SharedTuple>,
    x: Object,
    y: Object,
) -> Option<Object> {
    if let Some(slots) = reusable_result(result, spare, 2) {
        let old = (
            std::mem::replace(&mut slots[0], x),
            std::mem::replace(&mut slots[1], y),
        );
        drop(old);
        return Some(Object::Tuple(result.clone()?));
    }
    Some(fresh_result(
        result,
        spare,
        crate::object::TupleStorage::from_array([x, y]),
    ))
}

/// `zip(xs, ys)`'s next pair over two list or tuple cursors, for compiled
/// code's `for` over it (ahead of the adapters' general lanes): `None`,
/// nothing taken, for any other step.
pub(crate) fn zip_pair_step(l: &PyLazyIter) -> Option<Object> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let LazyIterKind::Zip {
        iters,
        result,
        spare,
        held,
        ..
    } = (unsafe { l.state.peek_mut() })?
    else {
        return None;
    };
    let [a, b] = iters.as_slice() else {
        return None;
    };
    if !held.is_empty() {
        return None;
    }
    let (x, y) = cursor_pair(a, b)?;
    pair_result(result, spare, x, y)
}

/// One step of a native adapter that runs no code (the core loop's
/// `FOR_ITER`): `None` when the step needs the interpreter, nothing
/// having been consumed. Every source must have an item left, so the
/// step neither stops partway through the sources nor releases a
/// source's container (which could queue a finalizer). (So a strict
/// `zip` steps the same way: its end, where the strictness check is, is
/// the general step's.) A non-strict `zip` whose first source is a plain
/// cursor at its end ends here (see [`zip_first_end`]).
pub(crate) fn lazy_pure_next(l: &PyLazyIter) -> Option<Option<Object>> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let st = unsafe { l.state.peek_mut() }?;
    let LazyIterKind::Zip {
        iters,
        strict,
        result,
        spare,
        held,
        distinct,
    } = st
    else {
        return itertools_pure_next(l);
    };
    // (A step in progress is the general step's to finish.)
    if !held.is_empty() {
        return None;
    }
    let n = iters.len();
    // Two plain sequence cursors (`zip(xs, ys)`), the commonest shape.
    if let [a, b] = iters.as_slice() {
        if let Some((x, y)) = hot_pair(a, b) {
            return pair_result(result, spare, x, y).map(Some);
        }
    }
    // Up to eight plain sequence cursors (`zip(xs, ys, zs)`): their items,
    // into the previous result when this adapter holds it alone.
    if (3..=CURSORS_MAX).contains(&n) {
        // (Tuple and list cursors, straight into the result's slots, in
        // one pass over them.)
        if let Some(slots) = reusable_result(result, spare, n) {
            if seq_cursors_fill(iters, slots) {
                return Some(Some(Object::Tuple(result.clone()?)));
            }
        } else {
            let mut items = vec![Object::None; n];
            if seq_cursors_fill(iters, &mut items) {
                let t = crate::object::TupleStorage::from_vec(items);
                return Some(Some(fresh_result(result, spare, t)));
            }
        }
        if let Some(mut items) = cursors_next(iters) {
            if let Some(slots) = reusable_result(result, spare, n) {
                // (The old items leave in `items`, released below.)
                for (slot, x) in slots.iter_mut().zip(items.iter_mut()) {
                    std::mem::swap(slot, x);
                }
                drop(items);
                return Some(Some(Object::Tuple(result.clone()?)));
            }
            let t = crate::object::TupleStorage::from_vec(items[..n].to_vec());
            return Some(Some(fresh_result(result, spare, t)));
        }
    }
    // More plain sequence cursors than that (`zip(*rows)`, a transpose):
    // their items in a pass, once the sources are known distinct.
    if n > CURSORS_MAX && *distinct.get_or_insert_with(|| srcs_distinct(iters)) {
        // (The runs of all but the widest stay off the heap.)
        const STACK_RUNS: usize = 48;
        let mut stack = [(std::ptr::null::<Object>(), std::ptr::null_mut::<usize>()); STACK_RUNS];
        let mut heap;
        let runs: &mut [(*const Object, *mut usize)] = if n <= STACK_RUNS {
            &mut stack[..n]
        } else {
            heap = vec![(std::ptr::null::<Object>(), std::ptr::null_mut::<usize>()); n];
            &mut heap
        };
        if seq_cursor_runs(iters, runs) {
            let runs = &*runs;
            // SAFETY: each run names a live item of its sequence and its
            // cursor's position (see `seq_cursor_runs`); cloning an item
            // runs no code, and a released one only queues work for the
            // next safe point.
            let take = |&(item, at): &(*const Object, *mut usize)| unsafe {
                *at += 1;
                crate::clone_hot(&*item)
            };
            if let Some(slots) = reusable_result(result, spare, n) {
                for (slot, run) in slots.iter_mut().zip(runs) {
                    let old = std::mem::replace(slot, take(run));
                    drop(old);
                }
                return Some(Some(Object::Tuple(result.clone()?)));
            }
            let t = crate::object::TupleStorage::from_exact_iter(runs.iter().map(take));
            return Some(Some(fresh_result(result, spare, t)));
        }
    }
    // (Its first source's end, before the readiness checks; a strict
    // one's when every source ends with it.)
    if if *strict {
        zip_strict_end(iters)
    } else {
        iters.first().is_some_and(zip_first_end)
    } {
        return Some(None);
    }
    if !srcs_ready(iters, distinct) {
        return None;
    }
    if iters.is_empty() {
        return Some(None);
    }
    // The previous result, refilled when this adapter holds it alone.
    if let Some(slots) = reusable_result(result, spare, n) {
        for (slot, it) in slots.iter_mut().zip(iters.iter()) {
            *slot = src_step(it)?;
        }
        return Some(Some(Object::Tuple(result.clone()?)));
    }
    let t = match iters.as_slice() {
        [a, b] => crate::object::TupleStorage::from_array([src_step(a)?, src_step(b)?]),
        _ => crate::object::TupleStorage::from_vec(
            iters.iter().map(src_step).collect::<Option<Vec<_>>>()?,
        ),
    };
    Some(Some(fresh_result(result, spare, t)))
}

/// The slots of a `zip`'s result tuple of `n` items that only the adapter
/// holds: `result`'s, or else its spare's (which then becomes `result`).
#[inline]
fn reusable_result<'a>(
    result: &'a mut Option<crate::object::SharedTuple>,
    spare: &mut Option<crate::object::SharedTuple>,
    n: usize,
) -> Option<&'a mut [Object]> {
    let alone = |t: &mut Option<crate::object::SharedTuple>| {
        t.as_mut()
            .and_then(crate::shared_value::ThinArc::get_mut)
            .is_some_and(|slots| slots.len() == n)
    };
    if !alone(result) {
        if !alone(spare) {
            return None;
        }
        std::mem::swap(result, spare);
    }
    result
        .as_mut()
        .and_then(crate::shared_value::ThinArc::get_mut)
        .map(|slots| &mut slots[..])
}

/// A `zip`'s new result `t`, kept as `result` (the old one as the spare).
#[inline]
fn fresh_result(
    result: &mut Option<crate::object::SharedTuple>,
    spare: &mut Option<crate::object::SharedTuple>,
    t: crate::object::SharedTuple,
) -> Object {
    *spare = result.replace(t.clone());
    Object::Tuple(t)
}

/// [`lazy_pure_next`] for a `zip` of `n` (at most four) distinct plain
/// sequence cursors whose result is unpacked at once: each one's next item
/// written from `out` as the unpacking leaves them (the last lowest), no
/// tuple built, and `true`; `false` (nothing taken) unless every cursor
/// has one.
///
/// # Safety
///
/// `out` has `n` free slots.
pub(crate) unsafe fn lazy_pure_cursors_to(l: &PyLazyIter, out: *mut Object, n: usize) -> bool {
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(st) = (unsafe { l.state.peek() }) else {
        return false;
    };
    // (A strict `zip` too: its end is the general step's.)
    let LazyIterKind::Zip { iters, held, .. } = st else {
        return false;
    };
    if !held.is_empty() || iters.len() != n || n > 4 {
        return false;
    }
    let mut runs: [(*const Object, usize, *mut usize); 4] =
        [(std::ptr::null(), 0, std::ptr::null_mut()); 4];
    for (k, it) in iters.iter().enumerate() {
        let Object::Iter(c) = it else {
            return false;
        };
        // (Distinct cells, so the views never alias.)
        if iters[..k]
            .iter()
            .any(|d| matches!(d, Object::Iter(d) if Rc::ptr_eq(c, d)))
        {
            return false;
        }
        // SAFETY: distinct cells, each viewed once; nothing runs code until
        // the views end with this call.
        let Some((xs, i)) = (unsafe { c.peek_mut() }).and_then(seq_cursor) else {
            return false;
        };
        if *i >= xs.len() {
            return false;
        }
        runs[k] = (xs.as_ptr(), *i, std::ptr::from_mut(i));
    }
    for (k, &(xs, i, at)) in runs[..n].iter().enumerate() {
        // SAFETY: `i` is below its sequence's length (checked above), the
        // sequences live while their cursors do, and `out` has `n` slots.
        unsafe {
            out.add(n - 1 - k).write(crate::clone_hot(&*xs.add(i)));
            *at = i + 1;
        }
    }
    true
}

/// `pairwise`'s first step over a list's or tuple's cursor `c` with two
/// items left: both, the second kept in `old` for the next step. `None`
/// (nothing taken) otherwise; a source with fewer, which the step ends,
/// is the general step's.
///
/// # Safety
///
/// `c` is a cell no view borrows; nothing runs code while this one does.
unsafe fn pairwise_first(
    c: &Rc<crate::sync::RefCell<crate::object::PyIterator>>,
    old: &mut Option<Object>,
) -> Option<(Object, Object)> {
    // SAFETY: the caller's contract; the view ends with this call.
    let cur = unsafe { c.peek_mut() }?;
    let (xs, i) = seq_cursor(cur)?;
    let (a, b) = (xs.get(*i)?.clone(), xs.get(*i + 1)?.clone());
    *i += 2;
    *old = Some(b.clone());
    Some((a, b))
}

/// [`lazy_pure_next`] for a two-source `zip` whose pair is unpacked at
/// once: the two items, with no tuple built. `None` for a step the general
/// one takes, which may find the first source's item held (see the quiet
/// steps below).
pub(crate) fn lazy_pure_pair(l: &PyLazyIter) -> Option<(Object, Object)> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let st = unsafe { l.state.peek_mut() }?;
    // (A strict `zip` too: see `lazy_pure_next`.)
    let LazyIterKind::Zip {
        iters,
        strict,
        held,
        ..
    } = st
    else {
        // `pairwise` past its first step, over a cursor with an item left:
        // the previous item and the new one, which replaces it (its first
        // step and its end are the general step's).
        if let LazyIterKind::Pairwise {
            source: Some(Object::Iter(c)),
            old,
        } = st
        {
            let Some(old) = old else {
                // SAFETY: the source's own cell, under no other view.
                return unsafe { pairwise_first(c, old) };
            };
            // SAFETY: the source's own cell; nothing below runs code, and
            // the view ends with this block.
            let cur = unsafe { c.peek_mut() }?;
            // (A list's or tuple's cursor indexed directly.)
            let new = match seq_cursor(cur) {
                Some((xs, i)) => {
                    let v = xs.get(*i)?.clone();
                    *i += 1;
                    v
                }
                None => {
                    let v = cur.pure_peek()?;
                    cur.pure_skip();
                    v
                }
            };
            let prev = std::mem::replace(old, new.clone());
            return Some((prev, new));
        }
        // A two-source `zip_longest` with an item left in each of two
        // plain cursors, or in the one left after the other finished on an
        // earlier step (beside the fill value, as `lazy_pure_next` pairs
        // them). The step that finishes a source is the general step's.
        if let LazyIterKind::ZipLongest {
            iters, fillvalue, ..
        } = st
        {
            match iters.as_slice() {
                [Some(a), Some(b)] => return cursor_pair(a, b),
                [Some(Object::Iter(a)), None] => {
                    let x = cursor_peek(a)?;
                    cursor_advance(a)?;
                    return Some((x, fillvalue.clone()));
                }
                [None, Some(Object::Iter(b))] => {
                    let y = cursor_peek(b)?;
                    cursor_advance(b)?;
                    return Some((fillvalue.clone(), y));
                }
                _ => return None,
            }
        }
        // A `product` of two pools (`for a, b in product(xs, ys)`): the
        // next pair by its indices, the last index turning first, as
        // `machine_step` advances them (its end, and the first step of
        // an empty pool, are that step's). The tuple it built for each
        // pair was unpacked and dropped at once.
        if let LazyIterKind::Product {
            pools,
            indices,
            started,
            stopped: false,
        } = st
        {
            let [p, q] = pools.as_slice() else {
                return None;
            };
            if !*started {
                if p.is_empty() || q.is_empty() {
                    return None;
                }
                *started = true;
                indices.clear();
                indices.resize(2, 0);
            } else if indices[1] + 1 < q.len() {
                indices[1] += 1;
            } else if indices[0] + 1 < p.len() {
                indices[0] += 1;
                indices[1] = 0;
            } else {
                return None;
            }
            return Some((p[indices[0]].clone(), q[indices[1]].clone()));
        }
        // `combinations(xs, 2)`, likewise.
        if let LazyIterKind::Combinations {
            pool,
            r: 2,
            indices,
            started,
            stopped: false,
        } = st
        {
            let n = pool.len();
            if indices.len() != 2 || n < 2 {
                return None;
            }
            if !*started {
                *started = true;
            } else if indices[1] + 1 < n {
                indices[1] += 1;
            } else if indices[0] + 2 < n {
                indices[0] += 1;
                indices[1] = indices[0] + 1;
            } else {
                return None;
            }
            return Some((pool[indices[0]].clone(), pool[indices[1]].clone()));
        }
        return None;
    };
    if !held.is_empty() {
        return None;
    }
    let [a, b] = iters.as_slice() else {
        return None;
    };
    if let Some(pair) = hot_pair(a, b) {
        return Some(pair);
    }
    // (Two sources: compared outright, the state only being read here.)
    if !srcs_ready(iters, &mut None) {
        // Sources that step quietly one at a time (a dict's, array's or
        // deque's iterator): the first's item, then the second's; where the
        // second has none here, the first's is held for the general step to
        // finish with, as it holds an item it took before the second ended.
        // (A generator or an adapter second has lanes of its own, which
        // need nothing held.)
        if !*strict
            && matches!(a, Object::Iter(_) | Object::Instance(_))
            && matches!(b, Object::Iter(_) | Object::Instance(_))
            // (A plain cursor at its end is `lazy_stop_quietly`'s to find,
            // nothing held.)
            && !cursor_at_end(b)
        {
            if let Some(x) = quiet_source_step(a) {
                match quiet_source_step(b) {
                    Some(y) => return Some((x, y)),
                    None => {
                        held.push(x);
                        return None;
                    }
                }
            }
        }
        return None;
    }
    Some((src_step(a)?, src_step(b)?))
}

/// `next(it)`'s item when the iterator is a plain sequence cursor (a
/// list's, a tuple's, a range's, a string's) or an `enumerate` over one,
/// with an item left, stepped past; `None`, nothing changed, otherwise.
/// The frame JIT's leaf `next` lane takes these ahead of the general
/// leaf call's shapes.
#[inline(always)]
pub(crate) fn iter_quick_next(cur: &mut PyIterator) -> Option<Object> {
    if let Some(v) = cur.pure_next() {
        return Some(v);
    }
    iter_quick_next_rest(cur)
}

/// `next(it)`'s item for a native adapter of a kind whose step usually
/// runs no code (a `zip`, a `chain`, an `islice`, a `count`, a `filter`
/// and the `itertools` state machines), stepped as `next_fast` steps it;
/// `None`, nothing consumed, for any other kind or a step that needs the
/// general call (the kind is tested first: a `map`'s callback, say, would
/// have its quiet-step tests run twice).
#[inline]
pub(crate) fn lazy_quick_next(l: &PyLazyIter) -> Option<Object> {
    if !lazy_quick_kind(l) {
        return None;
    }
    lazy_hot_next(l).or_else(|| lazy_pure_next(l).flatten())
}

/// Whether `l` is of a kind [`lazy_quick_next`] steps.
#[inline(always)]
pub(crate) fn lazy_quick_kind(l: &PyLazyIter) -> bool {
    // SAFETY: a read of the kind that runs no code.
    matches!(
        unsafe { l.state.peek() },
        Some(
            LazyIterKind::Zip { .. }
                | LazyIterKind::Islice { .. }
                | LazyIterKind::Chain { .. }
                | LazyIterKind::Count { .. }
                | LazyIterKind::Cycle { .. }
                | LazyIterKind::Filter { .. }
                | LazyIterKind::Compress { .. }
                | LazyIterKind::Repeat { .. }
                | LazyIterKind::Product { .. }
                | LazyIterKind::Permutations { .. }
                | LazyIterKind::Combinations { .. }
                | LazyIterKind::Cwr { .. }
        )
    )
}

/// Whether `c` is an iterator of a kind [`iter_quick_next`] steps.
#[inline(always)]
pub(crate) fn iter_quick_kind(c: &RefCell<PyIterator>) -> bool {
    // SAFETY: a read of the variant that runs no code.
    matches!(
        unsafe { c.peek() },
        Some(
            PyIterator::List { owner: None, .. }
                | PyIterator::Tuple { .. }
                | PyIterator::Range { .. }
                | PyIterator::Str { .. }
                | PyIterator::Enumerate { .. }
                | PyIterator::DictKeys { odict: None, .. }
        )
    )
}

/// [`iter_quick_next`] past the cursors `pure_next` steps.
#[inline(never)]
fn iter_quick_next_rest(cur: &mut PyIterator) -> Option<Object> {
    match cur {
        PyIterator::Str { s, index } => crate::object::str_cursor_step(s, index),
        PyIterator::Enumerate { .. } => enumerate_quick_next(cur),
        // (A plain dict's iterator past its first step, its dict
        // unchanged, as `next_fast` steps it.)
        PyIterator::DictKeys { odict: None, .. } => {
            let v = cur.pure_peek()?;
            cur.pure_skip();
            Some(v)
        }
        _ => None,
    }
}

/// `next(enumerate(xs))` over a plain cursor with an item left: its index
/// and item (the general call cost a step some 1,500 instructions against
/// CPython's 400). `None`, nothing changed, otherwise (the end is the
/// full call's).
fn enumerate_quick_next(cur: &mut PyIterator) -> Option<Object> {
    let PyIterator::Enumerate {
        inner,
        count,
        count_big: None,
    } = cur
    else {
        return None;
    };
    let next = count.checked_add(1)?;
    // SAFETY: the source's own cell, distinct from the enumerate's; its
    // step runs no code.
    let v = unsafe { inner.peek_mut() }?.pure_next()?;
    let i = std::mem::replace(count, next);
    Some(Object::new_tuple_array([Object::Int(i), v]))
}

/// `next(it[, default])`'s fast half: the next item of a plain sequence
/// cursor or a native adapter that steps without running code. `None`
/// (nothing consumed) for anything else, an exhausted iterator included,
/// which the full call answers.
pub(crate) fn next_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let it = match args {
        [it] | [it, _] => it,
        _ => return None,
    };
    let v = match it {
        Object::Iter(c) => {
            // SAFETY: a view that runs no code and ends with the step.
            let cursor = unsafe { c.peek_mut() }?;
            match cursor.pure_peek() {
                Some(v) => {
                    cursor.pure_skip();
                    v
                }
                // `next(enumerate(xs))` over a plain cursor (see
                // `iter_quick_next`).
                None if matches!(cursor, PyIterator::Enumerate { .. }) => {
                    enumerate_quick_next(cursor)?
                }
                // A dict's or dict view's iterator, stepped as `for`
                // steps it (`next(iter(d))`, the first key): any change of
                // the dict, and the end, are the full call's to report.
                None if matches!(cursor, PyIterator::DictKeys { .. }) => {
                    crate::Interpreter::core_dict_next_item(cursor)?
                }
                // A plain cursor at its end: the step the full call takes
                // (which runs no code), then the default or the
                // `StopIteration` it answers.
                None if cursor.plain_at_end() => match cursor.next_value_checked() {
                    Ok(Some(v)) => v,
                    Ok(None) => {
                        return Some(match args {
                            [_, default] => Ok(default.clone()),
                            _ => Err(crate::error::stop_iteration()),
                        })
                    }
                    Err(e) => return Some(Err(e)),
                },
                None => return None,
            }
        }
        Object::LazyIter(l) => match lazy_hot_next(l) {
            Some(v) => v,
            None => lazy_pure_next(l)??,
        },
        // An `os.scandir` iterator (`os.walk`'s `next(scandir_it)`): its
        // `__next__`'s step, the default or `StopIteration` at the end.
        // An array's iterator with an item left (its end is the full
        // call's).
        Object::Instance(inst) if crate::stdlib::struct_mod::is_array_iter(inst) => {
            match crate::stdlib::struct_mod::array_for_step(inst, false) {
                crate::stdlib::struct_mod::ArrayStep::Item(v) => v,
                _ => return None,
            }
        }
        // An `xml.etree` element's or a deque's iterator with an item left.
        Object::Instance(inst) if !crate::stdlib::os::is_scandir(inst) => {
            if let crate::stdlib::elementtree_native::ForStep::Item(v) =
                crate::stdlib::elementtree_native::for_step(inst)
            {
                v
            } else {
                match crate::stdlib::collections_native::deque_for_step(inst) {
                    crate::stdlib::collections_native::DequeStep::Item(v) => v,
                    _ => return None,
                }
            }
        }
        Object::Instance(inst) => match crate::stdlib::os::scandir_step(inst)? {
            Some(v) => v,
            None => {
                return Some(match args {
                    [_, default] => Ok(default.clone()),
                    _ => Err(crate::error::stop_iteration()),
                })
            }
        },
        _ => return None,
    };
    Some(Ok(v))
}

/// The most sources [`cursors_next`] steps at once.
const CURSORS_MAX: usize = 8;

/// The next items of distinct tuple and list cursors, in one pass: when
/// every one of the distinct plain sequence cursors `iters` has an item left,
/// each steps, its item written over the matching slot of `out` (the old
/// one released), and `true`; otherwise `false`, nothing touched.
fn seq_cursors_fill(iters: &[Object], out: &mut [Object]) -> bool {
    let n = iters.len();
    if n > CURSORS_MAX || out.len() < n {
        return false;
    }
    // (Distinct cells first, so the views below never alias.)
    for (k, it) in iters.iter().enumerate() {
        let Object::Iter(c) = it else {
            return false;
        };
        if iters[..k]
            .iter()
            .any(|d| matches!(d, Object::Iter(d) if Rc::ptr_eq(c, d)))
        {
            return false;
        }
    }
    let mut runs: [(*const Object, usize, *mut usize); CURSORS_MAX] =
        [(std::ptr::null(), 0, std::ptr::null_mut()); CURSORS_MAX];
    for (run, it) in runs.iter_mut().zip(iters) {
        let Object::Iter(c) = it else {
            return false;
        };
        // SAFETY: distinct cells, each viewed once; nothing runs code until
        // the views end with this call.
        let Some((xs, i)) = (unsafe { c.peek_mut() }).and_then(seq_cursor) else {
            return false;
        };
        if *i >= xs.len() {
            return false;
        }
        *run = (xs.as_ptr(), *i, std::ptr::from_mut(i));
    }
    for (slot, &(xs, i, at)) in out.iter_mut().zip(&runs[..n]) {
        // SAFETY: `i` is below its sequence's length (checked above), and
        // the sequences live while their cursors do; an item's release only
        // queues work for the next safe point.
        unsafe {
            *slot = (*xs.add(i)).clone();
            *at = i + 1;
        }
    }
    true
}

/// Where the next item of each of any number of plain sequence cursors
/// lies, with the cursor's position to step, written to `runs` (a slot a
/// cursor) and `true` when every one has an item left: `false` otherwise,
/// no cursor touched. The caller knows the cursors distinct, and uses the
/// runs before anything else touches them.
fn seq_cursor_runs(iters: &[Object], runs: &mut [(*const Object, *mut usize)]) -> bool {
    for (run, it) in runs.iter_mut().zip(iters) {
        let Object::Iter(c) = it else {
            return false;
        };
        // SAFETY: distinct cells, each viewed once; nothing runs code
        // while the runs are in use.
        let Some((xs, i)) = (unsafe { c.peek_mut() }).and_then(seq_cursor) else {
            return false;
        };
        if *i >= xs.len() {
            return false;
        }
        // SAFETY: within the sequence (checked just above).
        *run = (unsafe { xs.as_ptr().add(*i) }, std::ptr::from_mut(i));
    }
    true
}

/// [`cursor_pair`] for up to [`CURSORS_MAX`] distinct plain sequence
/// cursors: every one's next item, all taken, in the first `iters.len()`
/// slots of the result; `None` (none taken) unless each has one.
fn cursors_next(iters: &[Object]) -> Option<[Object; CURSORS_MAX]> {
    let n = iters.len();
    if n > CURSORS_MAX {
        return None;
    }
    let mut cells: [Option<&Rc<crate::sync::RefCell<crate::object::PyIterator>>>; CURSORS_MAX] =
        [None; CURSORS_MAX];
    for (k, it) in iters.iter().enumerate() {
        let Object::Iter(c) = it else { return None };
        if cells[..k].iter().flatten().any(|d| Rc::ptr_eq(c, d)) {
            return None;
        }
        cells[k] = Some(c);
    }
    let mut items = [const { Object::None }; CURSORS_MAX];
    for (slot, c) in items.iter_mut().zip(cells.iter().flatten()) {
        // SAFETY: distinct cells, one viewed at a time; nothing here runs
        // code, and each view ends with its step.
        *slot = unsafe { c.peek_mut()? }.pure_peek()?;
    }
    for c in cells.iter().flatten() {
        // SAFETY: as above; `pure_skip` steps past exactly what
        // `pure_peek` found.
        unsafe { c.peek_mut()? }.pure_skip();
    }
    Some(items)
}

/// `list(islice(seq, ...))` and its kin: the rest of an `islice` over a
/// tuple or list cursor only it holds, taken at once in CPython's
/// `islice_next` order (the skipped items first, then the stop bound),
/// the adapter left finished with its source released. `None`, nothing
/// consumed, for any other `islice` or iterator.
/// `list(product(...))` and its kin: every row of a combinatoric machine
/// (`product`, `permutations`, `combinations`, `combinations_with_replacement`,
/// a bounded `repeat`) stepped straight to its end, as the items one at a
/// time would leave it (rows are built from the pools it holds, running no
/// code). `None` for any other iterator.
/// A native adapter's whole drain at once, each kind straight to its
/// collector (`filter` too when `with_filter`): `None`, nothing consumed,
/// for a kind or state none takes.
pub(crate) fn lazy_collect(l: &PyLazyIter, with_filter: bool) -> Option<Vec<Object>> {
    // SAFETY: a tag read that runs no code; the view ends with the match.
    match unsafe { l.state.peek() }? {
        LazyIterKind::Filter { .. } if with_filter => {
            let kept = settle_calls(l);
            let items = filter_collect(l);
            drop(kept);
            items
        }
        LazyIterKind::Islice { .. } => islice_collect(l),
        LazyIterKind::Accumulate { .. } => {
            let kept = settle_source(l);
            let items = accumulate_collect(l);
            drop(kept);
            items
        }
        LazyIterKind::Product { .. }
        | LazyIterKind::Permutations { .. }
        | LazyIterKind::Combinations { .. }
        | LazyIterKind::Cwr { .. }
        | LazyIterKind::Repeat { .. } => machine_collect(l),
        LazyIterKind::Pairwise { .. } | LazyIterKind::Batched { .. } => {
            let kept = settle_source(l);
            let items = window_collect(l);
            drop(kept);
            items
        }
        LazyIterKind::Zip { .. } => {
            let kept = settle_zip(l);
            let items = zip_collect(l);
            drop(kept);
            items
        }
        LazyIterKind::Chain { .. } => chain_collect(l),
        LazyIterKind::Enumerate { .. } => enumerate_collect(l),
        _ => None,
    }
}

/// `list(enumerate(source))` of a source [`sole_rest`] copies, with the
/// adapter left at its end.
fn enumerate_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    // SAFETY: nothing below runs code but the source's release, after the
    // view's last use.
    let Some(LazyIterKind::Enumerate {
        source,
        count,
        count_big: None,
    }) = (unsafe { l.state.peek_mut() })
    else {
        return None;
    };
    let items = sole_rest(source, usize::MAX)?;
    let end = count.checked_add(i64::try_from(items.len()).ok()?)?;
    let ended = seq_cursor_of(&Object::new_tuple(Vec::new()))?;
    let rows = (*count..end)
        .zip(items)
        .map(|(i, x)| Object::new_tuple_array([Object::Int(i), x]))
        .collect();
    *count = end;
    drop(std::mem::replace(
        source,
        Object::Iter(Rc::new(RefCell::new(ended))),
    ));
    Some(rows)
}

/// The items left to the iterator `it`, at most `limit` of them, when
/// nothing else holds it, so that nobody sees where it stops: a dict's, a
/// set's, a view's, a string's, a buffer's, a range's, a deque's, an
/// array's or a `reversed` list's, copied out with no code run. `None` for
/// any other, or for more than a million ints or characters.
fn sole_rest(it: &Object, limit: usize) -> Option<Vec<Object>> {
    const MOST: usize = 1 << 20;
    let ints = |b: &[u8], index: usize| {
        let rest = b.get(index..).unwrap_or(&[]);
        let rest = &rest[..rest.len().min(limit)];
        (rest.len() <= MOST).then(|| {
            rest.iter()
                .map(|&x| Object::Int(i64::from(x)))
                .collect::<Vec<_>>()
        })
    };
    match it {
        Object::Iter(c) if Rc::strong_count(c) == 1 => {
            // SAFETY: reads that run no code; the views end with the copy.
            match unsafe { c.peek() }? {
                PyIterator::Str { s, index } => {
                    let rest = s.get(*index..)?;
                    if limit >= rest.len() {
                        return (rest.len() <= MOST).then(|| Object::str_chars(rest));
                    }
                    (limit <= MOST)
                        .then(|| rest.chars().take(limit).map(Object::from_char).collect())
                }
                PyIterator::Bytes { data, index } => ints(data, *index),
                PyIterator::ByteArray { data, index } => ints(unsafe { data.peek() }?, *index),
                PyIterator::Range {
                    current,
                    stop,
                    step,
                } => {
                    let n = range_left(*current, *stop, *step)?.min(limit);
                    let item = |k: usize| current.wrapping_add((k as i64).wrapping_mul(*step));
                    (n <= MOST).then(|| (0..n).map(|k| Object::Int(item(k))).collect())
                }
                PyIterator::Reversed {
                    items,
                    index,
                    owner: None,
                } => {
                    let items = unsafe { items.peek() }?;
                    let left = match usize::try_from(*index) {
                        Ok(i) if i < items.len() => i + 1,
                        _ => 0,
                    };
                    Some(items[..left].iter().rev().take(limit).cloned().collect())
                }
                cur => cur.table_rest_upto(limit),
            }
        }
        Object::Instance(inst) if Rc::strong_count(inst) == 1 => {
            if let Some((array, at)) = crate::stdlib::struct_mod::array_iter_source(inst) {
                return crate::stdlib::struct_mod::array_part(&array, at, limit);
            }
            crate::stdlib::collections_native::deque_iter_left(inst, limit)
        }
        _ => None,
    }
}

/// `source`, an iterator [`sole_rest`] reads, changed for a tuple's cursor
/// over at most `limit` of the same items when `takes` has nothing against
/// them, which the drains copy at once. What the source was goes to `kept`
/// (it may hold the last reference to its container), and a second
/// reference to the cursor, whose end then lets go of nothing: for the
/// caller to let go of after the drain. The number of items, if changed.
fn settle(
    source: &mut Object,
    limit: usize,
    takes: impl FnOnce(&[Object]) -> bool,
    kept: &mut Vec<Object>,
) -> Option<usize> {
    if let Object::Iter(c) = &*source {
        // SAFETY: a read that runs no code, ending with the test.
        if matches!(
            unsafe { c.peek() }?,
            PyIterator::List { .. } | PyIterator::Tuple { .. } | PyIterator::Range { .. }
        ) {
            return None;
        }
    }
    let items = sole_rest(source, limit)?;
    if !takes(&items) {
        return None;
    }
    let n = items.len();
    let cursor = seq_cursor_of(&Object::new_tuple(items))?;
    let cursor = Object::Iter(Rc::new(RefCell::new(cursor)));
    kept.push(cursor.clone());
    kept.push(std::mem::replace(source, cursor));
    Some(n)
}

/// Before a `pairwise`, `batched` or `accumulate` is drained at once: its
/// source settled (see [`settle`]).
fn settle_source(l: &PyLazyIter) -> Vec<Object> {
    let mut kept = Vec::new();
    // SAFETY: nothing below runs code; the view ends with this call.
    match unsafe { l.state.peek_mut() } {
        Some(LazyIterKind::Pairwise {
            source: Some(source),
            old,
        }) if old.as_ref().is_none_or(plain_value) => {
            settle(source, usize::MAX, |_| true, &mut kept);
        }
        Some(LazyIterKind::Batched {
            source: Some(source),
            ..
        }) => {
            settle(source, usize::MAX, |_| true, &mut kept);
        }
        // (Sums of anything but numbers may run code that changes the
        // source, which its own cursor notices.)
        Some(LazyIterKind::Accumulate {
            source, func: None, ..
        }) => {
            let plain = |items: &[Object]| items.iter().all(plain_value);
            settle(source, usize::MAX, plain, &mut kept);
        }
        _ => {}
    }
    kept
}

/// Before a `map` or `filter` whose callback runs no code is drained: its
/// sources settled (see [`settle`]), where no item is more than plain data,
/// so that no call can change what a source reads.
fn settle_calls(l: &PyLazyIter) -> Vec<Object> {
    let mut kept = Vec::new();
    let calm = |f: &Object| match f {
        Object::None | Object::Builtin(_) => true,
        Object::Type(t) => t.flags.is_builtin,
        Object::BoundMethod(bm) => {
            matches!(bm.function, Object::Builtin(_)) && plain_value(&bm.receiver)
        }
        // SAFETY: a function's code is only replaced under the GIL, and
        // the reference ends here.
        Object::Function(f) => crate::code_is_pure_leaf(unsafe { &*f.code.as_ptr() }),
        _ => false,
    };
    let plain = |items: &[Object]| items.iter().all(plain_value);
    // SAFETY: nothing below runs code; the view ends with this call.
    match unsafe { l.state.peek_mut() } {
        Some(LazyIterKind::Map { func, iters, .. }) if calm(func) => {
            for it in iters {
                settle(it, usize::MAX, plain, &mut kept);
            }
        }
        Some(LazyIterKind::Filter { func, source }) if calm(func) => {
            settle(source, usize::MAX, plain, &mut kept);
        }
        _ => {}
    }
    kept
}

/// Before a `zip` is drained at once: the deques' and arrays' iterators
/// among its sources settled (see [`settle`]), no more of them copied than
/// a shorter source before them lets the rows reach.
fn settle_zip(l: &PyLazyIter) -> Vec<Object> {
    let mut kept = Vec::new();
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(LazyIterKind::Zip { iters, held, .. }) = (unsafe { l.state.peek_mut() }) else {
        return kept;
    };
    if !held.is_empty() || !iters.iter().any(|it| matches!(it, Object::Instance(_))) {
        return kept;
    }
    // (One item past the shortest: a strict `zip` looks for it.)
    let mut limit = usize::MAX;
    for it in iters.iter_mut() {
        let left = match &*it {
            Object::Iter(c) => match unsafe { c.peek() } {
                Some(
                    cur @ (PyIterator::List { .. }
                    | PyIterator::Tuple { .. }
                    | PyIterator::Range { .. }),
                ) => cur.remaining(),
                _ => None,
            },
            Object::Instance(_) => settle(it, limit, |_| true, &mut kept),
            _ => None,
        };
        if let Some(left) = left {
            limit = limit.min(left.saturating_add(1));
        }
    }
    kept
}

/// `list(chain.from_iterable(starmap(repeat, pairs)))`, the iterator
/// `Counter.elements()` returns: each pair's first item repeated its
/// count's times, in the pairs' order, when nothing else holds the
/// starmap or its cursor over the pairs (a dict's items, or a list's or
/// tuple's), each pair is a 2-tuple with a machine-int count, and there
/// are at most a million of them. The chain is left exhausted, as the
/// step-by-step drain leaves it; what it held is released after the view
/// of its state ends (the cursor may hold the last reference to the dict).
/// `None`, nothing taken, for any other shape.
fn chain_repeat_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    const MOST: usize = 1 << 20;
    let old = {
        // SAFETY: reads that run no code; the view ends with this block,
        // and what the swap takes out is dropped after it.
        let st = unsafe { l.state.peek_mut() }?;
        let LazyIterKind::Chain {
            source: Some(Object::LazyIter(sm)),
            active: None,
        } = &*st
        else {
            return None;
        };
        if Rc::strong_count(sm) != 1 {
            return None;
        }
        // SAFETY: as above.
        let LazyIterKind::StarMap {
            func: Object::Type(t),
            source: Object::Iter(src),
        } = (unsafe { sm.state.peek() })?
        else {
            return None;
        };
        if !crate::stdlib::itertools_mod::is_exact_repeat(t) || Rc::strong_count(src) != 1 {
            return None;
        }
        // SAFETY: as above.
        let pairs = match unsafe { src.peek() }? {
            // (A dict subclass's cursor too, `Counter.items()`: what pins
            // the instance is released with the rest, after the view.)
            PyIterator::DictKeys {
                kind: crate::object::DictViewKind::Items,
                index,
                dict: Some(d),
                len,
                watch,
                reverse: false,
                odict: None,
                ..
            } => {
                if watch
                    .as_ref()
                    .is_some_and(crate::object::DictWatch::changed)
                {
                    return None;
                }
                // SAFETY: as above.
                let data = unsafe { d.peek() }?;
                if data.len() != *len {
                    return None;
                }
                data.iter()
                    .skip(*index)
                    .map(|(k, v)| Object::new_tuple_array([k.0.clone(), v.clone()]))
                    .collect()
            }
            PyIterator::List {
                items,
                index,
                owner: None,
            } => unsafe { items.peek() }?.get(*index..)?.to_vec(),
            PyIterator::Tuple { items, index } => items.get(*index..)?.to_vec(),
            _ => return None,
        };
        let mut total = 0usize;
        for p in &pairs {
            let Object::Tuple(t) = p else {
                return None;
            };
            let [_, Object::Int(c)] = &t[..] else {
                return None;
            };
            total += usize::try_from(*c).unwrap_or(0);
            if total > MOST {
                return None;
            }
        }
        let mut out = Vec::with_capacity(total);
        for p in &pairs {
            if let Object::Tuple(t) = p {
                if let [k, Object::Int(c)] = &t[..] {
                    for _ in 0..usize::try_from(*c).unwrap_or(0) {
                        out.push(k.clone());
                    }
                }
            }
        }
        // (The pairs let go while the pairs' owner still holds them.)
        drop(pairs);
        let old = std::mem::replace(
            st,
            LazyIterKind::Chain {
                source: None,
                active: None,
            },
        );
        (old, out)
    };
    let (old, out) = old;
    drop(old);
    Some(out)
}

/// The items of a `chain` that [`chain_drain`] copies whole (`list(chain(xs,
/// ys))`, `list(chain.from_iterable(rows))`), when the drain can't stop
/// partway and its end lets go of nothing that could run code: the cursor
/// in progress is over a list, tuple or small range whose items another
/// owner keeps or are scalars, and the iterables still to come are lists,
/// tuples, strings and small ranges, read from a list or tuple held
/// elsewhere or whose items live on. `None`, nothing taken, for any other.
fn chain_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    const MOST: i128 = 1 << 20;
    if let Some(items) = chain_repeat_collect(l) {
        return Some(items);
    }
    // (Bounds that fit `i64`, as the drain's copy takes them.)
    let small_range = |r: &crate::object::Range| {
        let fits = |v: i128| i64::try_from(v).is_ok();
        r.big.is_none() && r.step != 0 && fits(r.start) && fits(r.stop) && fits(r.step) && {
            let (a, b, k) = (r.start, r.stop, r.step);
            let n = if k > 0 {
                (b - a + k - 1) / k
            } else {
                (a - b - k - 1) / -k
            };
            n <= MOST
        }
    };
    let copies = |v: &Object| match v {
        Object::List(items) => items.try_borrow().is_ok(),
        Object::Tuple(_) | Object::Str(_) | Object::FrozenSet(_) => true,
        Object::Range(r) => small_range(r),
        // SAFETY: reads that run no code, ending with each test.
        Object::Dict(d) => unsafe { d.peek() }.is_some(),
        Object::DictView(view) => unsafe { view.dict.peek() }.is_some(),
        Object::Set(s) => unsafe { s.peek() }.is_some(),
        Object::Bytes(b) => b.len() as i128 <= MOST,
        Object::ByteArray(b) => unsafe { b.peek() }.is_some_and(|b| b.len() as i128 <= MOST),
        Object::Instance(_) => {
            crate::stdlib::collections_native::deque_with_items(v, |_| ()).is_some()
                || crate::stdlib::struct_mod::array_part(v, 0, 0).is_some()
        }
        _ => false,
    };
    // SAFETY: reads that run no code; the view ends with the tests.
    let LazyIterKind::Chain { source, active } = (unsafe { l.state.peek() })? else {
        return None;
    };
    if let Some(a) = active {
        let Object::Iter(rc) = a else {
            return None;
        };
        // SAFETY: as above.
        let fits = match unsafe { rc.peek() }? {
            PyIterator::List { owner: None, .. } | PyIterator::Tuple { .. } => true,
            PyIterator::Range {
                current,
                stop,
                step,
            } => {
                let (a, b, k) = (i128::from(*current), i128::from(*stop), i128::from(*step));
                k != 0
                    && (if k > 0 {
                        (b - a + k - 1) / k
                    } else {
                        (a - b - k - 1) / -k
                    }) <= MOST
            }
            _ => false,
        };
        if !fits || !quiet_cursor_items(rc) {
            return None;
        }
    }
    if let Some(src) = source {
        let Object::Iter(rc) = src else {
            return None;
        };
        // SAFETY: as above.
        let rest_copies = match unsafe { rc.peek() }? {
            PyIterator::List { items, index, .. } => unsafe { items.peek() }
                .is_some_and(|v| v.get(*index..).unwrap_or(&[]).iter().all(copies)),
            PyIterator::Tuple { items, index } => {
                items.get(*index..).unwrap_or(&[]).iter().all(copies)
            }
            _ => false,
        };
        if !rest_copies
            || !(quiet_source(src) || sole_cursor_items(src).is_some_and(|v| items_survive(&[v])))
        {
            return None;
        }
    }
    let mut out = Vec::new();
    chain_drain(l, &mut out).then_some(out)
}

/// The rows of a `zip` over list and tuple cursors (see [`zip_seq_bulk`])
/// whose end step lets go of nothing that could run code: `None`, nothing
/// taken, for any other.
fn zip_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    zip_collect_as(l, false)
}

/// [`zip_collect`], each row a fresh list when `lists` (`map(list,
/// zip(*rows))`, the transpose) where it would be a tuple.
fn zip_collect_as(l: &PyLazyIter, lists: bool) -> Option<Vec<Object>> {
    // SAFETY: a read that runs no code; the view ends with the test.
    let LazyIterKind::Zip { iters, .. } = (unsafe { l.state.peek() })? else {
        return None;
    };
    // (A cursor over a dict or set that lives on elsewhere lets go of
    // nothing at its end.)
    let table = |o: &Object| {
        // SAFETY: a read that runs no code, ending with the test.
        matches!(o, Object::Iter(rc) if unsafe { rc.peek() }.is_some_and(table_ends_quietly))
    };
    if !iters.iter().all(|o| quiet_source(o) || table(o)) {
        return None;
    }
    let mut out = Vec::new();
    zip_seq_bulk(l, &mut out, lists).then_some(out)
}

pub(crate) fn machine_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let st = unsafe { l.state.peek_mut() }?;
    if !matches!(
        st,
        LazyIterKind::Product { .. }
            | LazyIterKind::Permutations { .. }
            | LazyIterKind::Combinations { .. }
            | LazyIterKind::Cwr { .. }
            | LazyIterKind::Repeat { times: Some(_), .. }
    ) {
        return None;
    }
    let mut out = Vec::new();
    // `combinations(pool, r)`, the commonest, in one loop (each step's
    // dispatch and the index walk's bounds checks cost as much as its
    // tuple).
    if let LazyIterKind::Combinations {
        pool,
        r,
        indices,
        started,
        stopped,
    } = st
    {
        let (n, r) = (pool.len(), *r);
        if *stopped {
            return Some(out);
        }
        if r <= n && indices.len() == r && indices.iter().all(|&ix| ix < n) {
            let idx = &mut indices[..];
            if !*started {
                *started = true;
                out.reserve(binomial_hint(n, r));
                out.push(Object::tuple_from_refs(idx.iter().map(|&ix| &pool[ix])));
            }
            loop {
                // The rightmost index short of its last place moves on,
                // and the ones after it follow it.
                let Some(k) = (0..r).rev().find(|&i| idx[i] != i + n - r) else {
                    *stopped = true;
                    return Some(out);
                };
                idx[k] += 1;
                for j in k + 1..r {
                    idx[j] = idx[j - 1] + 1;
                }
                out.push(Object::tuple_from_refs(idx.iter().map(|&ix| &pool[ix])));
            }
        }
    }
    // `product(xs, ys)`, likewise: the pairs left in two loops, each tuple
    // copied whole from the pools.
    if let LazyIterKind::Product {
        pools,
        indices,
        started,
        stopped,
    } = st
    {
        if let [p, q] = pools.as_slice() {
            if *stopped {
                return Some(out);
            }
            let (np, nq) = (p.len(), q.len());
            let resumable = indices.len() == 2 && indices[0] < np && indices[1] < nq;
            if np > 0 && nq > 0 && (!*started || resumable) {
                let (mut i, mut j) = match *started {
                    false => (0, 0),
                    true if indices[1] + 1 < nq => (indices[0], indices[1] + 1),
                    true => (indices[0] + 1, 0),
                };
                if i < np {
                    out.reserve(((np - i) * nq - j).min(1 << 16));
                }
                while i < np {
                    while j < nq {
                        let pair = crate::tuple_storage::TupleStorage::from_cloned_pair(
                            std::slice::from_ref(&p[i]),
                            std::slice::from_ref(&q[j]),
                        );
                        out.push(Object::Tuple(pair));
                        j += 1;
                    }
                    j = 0;
                    i += 1;
                }
                *started = true;
                // (As the step that finds the end leaves them.)
                indices.clear();
                indices.extend([0, 0]);
                *stopped = true;
                return Some(out);
            }
        }
    }
    while let Some(row) = machine_step(st)? {
        out.push(row);
    }
    Some(out)
}

/// `map(itemgetter(i), rows)`'s results while the rows left on the list's
/// or tuple's cursor `c` are tuples, or others that [`crate::part_value`]
/// reads, that have an item at `i` (counted from the end when negative): each item cloned into `out` and its row taken,
/// up to the first other row or the end (the general step goes on from
/// there). Reading runs no code.
fn index_part_drain(c: &RefCell<PyIterator>, i: i64, out: &mut Vec<Object>) {
    fn take(items: &[Object], index: &mut usize, i: i64, out: &mut Vec<Object>) {
        for row in items.get(*index..).unwrap_or_default() {
            if let Object::Tuple(t) = row {
                let k = if i < 0 { i + t.len() as i64 } else { i };
                let Some(v) = usize::try_from(k).ok().and_then(|k| t.get(k)) else {
                    return;
                };
                out.push(v.clone());
            } else {
                let Some(v) = crate::part_value(&crate::PartShape::Index(i), row) else {
                    return;
                };
                out.push(v);
            }
            *index += 1;
        }
    }
    let Ok(mut c) = c.try_borrow_mut() else {
        return;
    };
    match &mut *c {
        PyIterator::List { items, index, .. } => {
            if let Ok(items) = items.try_borrow() {
                take(&items, index, i, out);
            }
        }
        PyIterator::Tuple { items, index } => take(items, index, i, out),
        _ => {}
    }
}

/// `sum(map(len, xs))`'s items while their lengths read with no code run
/// (an exact `str`, `list`, `tuple`, `dict`, `bytes`, set or frozenset):
/// each length added to `acc` and the item taken off the list's or
/// tuple's cursor `c`, up to the first other item, an overflow or the
/// end (the general step goes on from there).
pub(crate) fn sum_item_lens(c: &RefCell<PyIterator>, acc: &mut i64) {
    fn plain_len(o: &Object) -> Option<usize> {
        Some(match o {
            Object::Str(s) => crate::object::str_char_len(s),
            Object::Tuple(t) => t.len(),
            Object::List(l) => l.try_borrow().ok()?.len(),
            Object::Dict(d) => d.try_borrow().ok()?.len(),
            Object::Bytes(b) => b.len(),
            _ => return None,
        })
    }
    let step = |items: &[Object], index: &mut usize, acc: &mut i64| {
        for item in items.get(*index..).unwrap_or_default() {
            let Some(n) = plain_len(item).and_then(|n| i64::try_from(n).ok()) else {
                return;
            };
            let Some(sum) = acc.checked_add(n) else {
                return;
            };
            *acc = sum;
            *index += 1;
        }
    };
    let Ok(mut c) = c.try_borrow_mut() else {
        return;
    };
    match &mut *c {
        PyIterator::List { items, index, .. } => {
            if let Ok(items) = items.try_borrow() {
                step(&items, index, acc);
            }
        }
        PyIterator::Tuple { items, index } => step(items, index, acc),
        _ => {}
    }
}

/// How many `r`-combinations `n` items have, for a reservation (at most
/// 4,096).
fn binomial_hint(n: usize, r: usize) -> usize {
    const CAP: usize = 4096;
    if r > n {
        return 0;
    }
    let r = r.min(n - r);
    let mut c: usize = 1;
    for i in 0..r {
        // (Exact at every step: a product of i + 1 consecutive numbers.)
        c = c.saturating_mul(n - i) / (i + 1);
        if c > CAP {
            return CAP;
        }
    }
    c
}

/// The items a list's or tuple's cursor has left, cloned (which runs no
/// code), the cursor moved past them (the step that finds its end still
/// to come). `None`, touching nothing, for any other source.
fn cursor_take_rest(source: &Object) -> Option<Vec<Object>> {
    use crate::object::PyIterator;
    let Object::Iter(c) = source else {
        return None;
    };
    // SAFETY: reads and an index move that run no code; the view ends here.
    match unsafe { c.peek_mut() }? {
        PyIterator::Tuple { items, index } => {
            let rest = items
                .get(*index..)
                .map_or_else(Vec::new, <[Object]>::to_vec);
            *index += rest.len();
            Some(rest)
        }
        PyIterator::List {
            items,
            index,
            owner: None,
        } => {
            let rest = unsafe { items.peek() }?
                .get(*index..)
                .map_or_else(Vec::new, <[Object]>::to_vec);
            *index += rest.len();
            Some(rest)
        }
        // (`pairwise(range(n))`: the ints left, the cursor moved past them
        // as stepping it would move it. A range too long to hold at once
        // is the general step's.)
        PyIterator::Range {
            current,
            stop,
            step,
        } => {
            let (cur, stop, step) = (i128::from(*current), i128::from(*stop), i128::from(*step));
            let left = match step {
                s if s > 0 && cur < stop => (stop - 1 - cur) / s + 1,
                s if s < 0 && cur > stop => (cur - 1 - stop) / -s + 1,
                0 => return None,
                _ => 0,
            };
            if left > 1 << 24 {
                return None;
            }
            let end = i64::try_from(cur + left * step).ok()?;
            // (Each item lies between the start and the stop: an i64.)
            let rest = (0..left)
                .map(|k| Object::Int((cur + k * step) as i64))
                .collect();
            *current = end;
            Some(rest)
        }
        _ => None,
    }
}

/// `pairwise(xs)` or a non-strict (or evenly dividing) `batched(xs, n)`
/// over a list's or tuple's cursor, drained at once: every pair or batch
/// left, the adapter left as its last step leaves it (its source stepped
/// to its end and let go). Only where letting go of the source runs
/// nothing; `None`, nothing consumed, for anything else.
pub(crate) fn window_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    use crate::object::PyIterator;
    // SAFETY: nothing below runs code (clones, tuples, quiet releases);
    // the view ends with this call.
    let st = unsafe { l.state.peek_mut() }?;
    let (source, rest_len) = match st {
        LazyIterKind::Pairwise { source, old } if old.as_ref().is_none_or(plain_value) => {
            (source, None)
        }
        LazyIterKind::Batched { source, n, strict } => (source, Some((*n, *strict))),
        _ => return None,
    };
    if !quiet_source(source.as_ref()?) {
        return None;
    }
    // (A strict batching whose last batch would be short raises: the
    // general step's.)
    if let Some((n, true)) = rest_len {
        let Some(Object::Iter(c)) = source.as_ref() else {
            return None;
        };
        // SAFETY: a read that runs no code.
        let left = match unsafe { c.peek() }? {
            PyIterator::Tuple { items, index } => items.len().saturating_sub(*index),
            PyIterator::List {
                items,
                index,
                owner: None,
            } => unsafe { items.peek() }?.len().saturating_sub(*index),
            _ => return None,
        };
        if left % n != 0 {
            return None;
        }
    }
    let rest = cursor_take_rest(source.as_ref()?)?;
    let src = source.take()?;
    exhaust_cursor(&src);
    let mut out = Vec::new();
    match st {
        LazyIterKind::Pairwise { old, .. } => {
            let mut it = rest.into_iter();
            let mut prev = old.take().or_else(|| it.next());
            out.reserve(it.len());
            for x in it {
                let p = prev.replace(x.clone()).expect("a previous item");
                out.push(Object::new_tuple_array([p, x]));
            }
            drop(prev);
        }
        LazyIterKind::Batched { n, .. } => {
            let n = *n;
            out.reserve(rest.len().div_ceil(n));
            let mut it = rest.into_iter();
            loop {
                let batch: Vec<Object> = it.by_ref().take(n).collect();
                if batch.is_empty() {
                    break;
                }
                out.push(Object::new_tuple(batch));
            }
        }
        _ => unreachable!("matched above"),
    }
    drop(src);
    Some(out)
}

/// Whether `cur` is a plain dict's, dict view's or set's cursor whose end
/// lets go of nothing that could run code: its dict or set lives on
/// elsewhere.
fn table_ends_quietly(cur: &PyIterator) -> bool {
    match cur {
        PyIterator::DictKeys {
            dict: Some(d),
            owner: None,
            odict: None,
            ..
        } => Rc::strong_count(d) > 1,
        PyIterator::Set { set, .. } => Rc::strong_count(set) > 1,
        _ => false,
    }
}

/// `accumulate(xs)` with no function over a plain list or tuple cursor:
/// every remaining running total (the initial value first, when one is
/// still to come), the adapter left as its last step leaves it: its total
/// the last, its cursor at the end (the end itself changes nothing).
/// Totals of machine ints (none overflowing) or floats, the first item
/// any object; `None`, nothing consumed, for anything else.
pub(crate) fn accumulate_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    // SAFETY: nothing below runs code (clones and native sums); the views
    // end with this call.
    let st = unsafe { l.state.peek_mut() }?;
    let LazyIterKind::Accumulate {
        source: Object::Iter(c),
        func: None,
        total,
        initial,
    } = st
    else {
        return None;
    };
    // SAFETY: the source's own cell, viewed alone.
    let cur = unsafe { c.peek_mut() }?;
    // A machine `range`'s cursor (`accumulate(range(n))`): its running
    // sums computed straight from the bounds, with an `int` total.
    if let PyIterator::Range {
        current,
        stop,
        step,
    } = cur
    {
        let n = range_left(*current, *stop, *step)?;
        let mut t = match (initial.as_ref(), total.as_ref()) {
            (Some(Object::Int(v)), _) | (None, Some(Object::Int(v))) => Some(*v),
            (None, None) => None,
            _ => return None,
        };
        let mut out = Vec::with_capacity(n + 1);
        if let Some(v) = initial.as_ref() {
            out.push(v.clone());
        }
        let mut x = *current;
        for _ in 0..n {
            let next = match t {
                None => x,
                Some(a) => a.checked_add(x)?,
            };
            out.push(Object::Int(next));
            t = Some(next);
            x = x.wrapping_add(*step);
        }
        // (Committed: the general steps would have left exactly this.)
        *current = *stop;
        *initial = None;
        let old = std::mem::replace(total, t.map(Object::Int));
        drop(old);
        return Some(out);
    }
    // (A dict's, view's or set's cursor over a table that lives on
    // elsewhere, `accumulate(d.values())`: what it has left, copied out.)
    let owned = if table_ends_quietly(cur) {
        cur.table_rest()
    } else {
        None
    };
    let rest: &[Object] = match &owned {
        Some(v) => v,
        None => {
            let (xs, idx) = seq_cursor(cur)?;
            xs.get(*idx..)?
        }
    };
    let number = |v: &Object| {
        matches!(
            v,
            Object::Int(_) | Object::Long(_) | Object::Bool(_) | Object::Float(_)
        )
    };
    let mut out = Vec::with_capacity(rest.len() + 1);
    let mut t = total.clone();
    if let Some(init) = initial.as_ref() {
        out.push(init.clone());
        t = Some(init.clone());
    }
    for item in rest {
        let next = match (&t, item) {
            (None, _) => item.clone(),
            (Some(Object::Int(a)), Object::Int(b)) if a.checked_add(*b).is_some() => {
                Object::Int(a + b)
            }
            (Some(Object::Float(a)), Object::Float(b)) => Object::Float(a + b),
            // (Big ints, bools, mixed numbers.)
            (Some(a), b) if number(a) && number(b) => {
                crate::binary_op(a, b, weavepy_compiler::BinOpKind::Add).ok()?
            }
            _ => return None,
        };
        out.push(next.clone());
        t = Some(next);
    }
    // (Committed: the general steps would have left exactly this.)
    let n = rest.len();
    *initial = None;
    // SAFETY: as above; the view of the items has ended.
    match unsafe { c.peek_mut() } {
        Some(PyIterator::List { index, .. } | PyIterator::Tuple { index, .. }) => *index += n,
        // (A table's cursor takes its end step too, which detaches it.)
        Some(other) => {
            other.table_rest_skip(n);
            if !dict_cursor_end(other) {
                drop(other.next_value());
            }
        }
        None => {}
    }
    let old = std::mem::replace(total, t);
    drop(old);
    Some(out)
}

pub(crate) fn islice_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    // SAFETY: nothing below runs code until the source's release, after
    // the views end.
    let st = unsafe { l.state.peek_mut() }?;
    let LazyIterKind::Islice {
        source,
        next_idx,
        pos,
        stop,
        step,
        done,
    } = st
    else {
        return None;
    };
    if *done || *step == 0 {
        return None;
    }
    // (A dict's, a string's, a deque's iterator, `islice(d.items(), n)`:
    // the items the slice can reach, copied out. Nothing else holds the
    // iterator, so where it stops goes unseen.)
    let reach = stop.map_or(usize::MAX, |s| {
        usize::try_from(s.saturating_sub(*pos)).unwrap_or(usize::MAX)
    });
    let in_place = match &*source {
        // SAFETY: a read that runs no code, ending with the test.
        Object::Iter(c) if Rc::strong_count(c) == 1 => {
            unsafe { c.peek_mut() }.and_then(seq_cursor).is_some()
        }
        _ => false,
    };
    let owned = if in_place {
        None
    } else {
        Some(sole_rest(source, reach)?)
    };
    let (xs, start): (&[Object], usize) = match (&owned, &*source) {
        (Some(v), _) => (v, 0),
        (None, Object::Iter(c)) => {
            // SAFETY: the source's own cell, viewed alone.
            let (xs, idx) = seq_cursor(unsafe { c.peek_mut() }?)?;
            (xs, *idx)
        }
        _ => return None,
    };
    let len = xs.len();
    let mut i = start;
    let mut out = Vec::new();
    loop {
        if *pos < *next_idx {
            let skip = *next_idx - *pos;
            let left = len.saturating_sub(i) as u64;
            if skip > left {
                *pos += left;
                break;
            }
            i += skip as usize;
            *pos += skip;
        }
        if stop.is_some_and(|s| *pos >= s) || i >= len {
            break;
        }
        out.push(xs[i].clone());
        i += 1;
        *pos += 1;
        *next_idx = next_idx.saturating_add(*step);
        if let Some(s) = *stop {
            *next_idx = (*next_idx).min(s);
        }
    }
    *done = true;
    // (CPython clears `lz->it`: the source and what only it holds go.)
    let released = std::mem::replace(source, Object::None);
    drop(released);
    Some(out)
}

/// Whether a native adapter stops now with nothing consumed and its
/// release, when this is the last reference, frees nothing that could
/// hold a finalizer: the core loop's `FOR_ITER` end, in place. A `zip`
/// whose first source, a tuple or list cursor, is at its end, and an
/// `accumulate` without a function over one (its end changes no state,
/// as CPython's doesn't).
/// The step of [`Interpreter`]'s that takes an adapter over a generator
/// in place (the steps that run no code can't resume one): see
/// [`lazy_gen_lane`].
#[cfg(feature = "jit")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum GenLane {
    /// None of them.
    No,
    /// [`Interpreter::lazy_gen_one`]: one source, one item a step.
    One,
    /// [`Interpreter::lazy_gen_pair`]: `enumerate`, or a two-source `zip`.
    Pair,
    /// [`Interpreter::lazy_gen_row`]: a wider `zip`, or a `zip_longest`.
    Row,
    /// A pair's adapter with a generator whose body no native step runs
    /// (it calls, see `gen_fast`): [`Interpreter::lazy_gen_pair`] declines
    /// its every step, which is [`Interpreter::gen_pair_step`]'s from the
    /// start.
    Never,
}

/// The widest row [`Interpreter::lazy_gen_row`] builds.
#[cfg(feature = "jit")]
const ROW_WIDTH: usize = 6;

/// Whether `src`, an adapter's source, is one a generator lane steps: a
/// generator a native step may run, or (unless the adapter is itself
/// `nested` as another's source: one level is as deep as the lanes go) an
/// adapter with a lane of its own. Run `ahead` of the adapter (see
/// [`ahead_at`]), any generator is, and so is a waiting item.
#[cfg(feature = "jit")]
#[inline]
fn gen_source(src: &Object, nested: bool, ahead: bool) -> bool {
    match past_ahead(src) {
        None => ahead,
        Some(Object::Generator(g)) => ahead || !crate::gen_fast::never_steps(g),
        Some(Object::LazyIter(inner)) if !nested => {
            let lane = if ahead {
                lazy_gen_lane_of(inner, true, true)
            } else {
                lazy_gen_lane(inner, true)
            };
            !matches!(lane, GenLane::No | GenLane::Never)
        }
        Some(_) => false,
    }
}

/// Whether `src`, an adapter's source, is a plain cursor a row's step
/// reads in place, or one [`gen_source`] admits.
#[cfg(feature = "jit")]
#[inline]
fn row_source(src: &Object, nested: bool, ahead: bool) -> bool {
    matches!(past_ahead(src), Some(Object::Iter(_))) || gen_source(src, nested, ahead)
}

/// Whether `func`, a predicate, is `None`, `bool`, or a callback whose
/// call may run no frame ([`quiet_callback_maybe`]).
#[cfg(feature = "jit")]
#[inline]
fn quiet_pred_maybe(func: &Object) -> bool {
    match func {
        Object::None => true,
        Object::Type(t) if Rc::ptr_eq(t, &builtin_types().bool_) => true,
        _ => quiet_callback_maybe(func),
    }
}

/// Which of the steps that step a generator in place takes `l`'s next
/// step, by its kind, sources and callback alone (the step itself may
/// yet decline): a `chain` at a generator, or an `islice`, `map` (of up
/// to six sources, one at least such a generator), `filter`,
/// `filterfalse`, `takewhile`, `dropwhile`, `starmap`, `accumulate` or
/// `pairwise` over one, any callback one that may run no frame
/// ([`GenLane::One`]); `enumerate` over one, or a two-source `zip`
/// with one ([`GenLane::Pair`], or [`GenLane::Never`] when its body is
/// one no native step runs); a wider `zip` or a `zip_longest` with one
/// ([`GenLane::Row`]). A source that is itself such an adapter counts as
/// a generator, unless `l` is `nested` as another's source already.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn lazy_gen_lane(l: &PyLazyIter, nested: bool) -> GenLane {
    use std::sync::atomic::Ordering::Relaxed;
    // The adapters of plain sequences, the common ones, leave at once:
    // on what an earlier step found, or (a `chain`, whose iterable
    // changes) on the iterable at hand.
    if l.no_gen_lane.load(Relaxed) {
        return GenLane::No;
    }
    // SAFETY: a read that runs no code, ending with the test.
    if let Some(LazyIterKind::Chain { active, .. }) = unsafe { l.state.peek() } {
        if !matches!(active, Some(Object::Generator(_) | Object::LazyIter(_))) {
            return GenLane::No;
        }
    }
    let lane = lazy_gen_lane_of(l, nested, false);
    if lane == GenLane::No {
        note_no_gen_lane(l);
    }
    lane
}

/// Whether `l` is a `chain` whose iterable at hand, and those left to it,
/// are plain containers and their cursors.
#[cfg(feature = "jit")]
fn chain_without_generators(l: &PyLazyIter) -> bool {
    let container = |s: &Object| {
        matches!(
            s,
            Object::Iter(_)
                | Object::List(_)
                | Object::Tuple(_)
                | Object::Str(_)
                | Object::Range(_)
                | Object::Dict(_)
                | Object::Set(_)
                | Object::FrozenSet(_)
        )
    };
    // SAFETY (both views): reads that run no code, ending with this call.
    let Some(LazyIterKind::Chain { source, active }) = (unsafe { l.state.peek() }) else {
        return false;
    };
    let rest = match source {
        None => true,
        Some(Object::Iter(c)) => match unsafe { c.peek() } {
            Some(PyIterator::Tuple { items, index }) => items
                .get(*index..)
                .is_none_or(|left| left.len() <= 16 && left.iter().all(container)),
            _ => false,
        },
        Some(_) => false,
    };
    rest && active.as_ref().is_none_or(container)
}

/// Mark `l`, which no generator lane took, as one none ever takes when
/// that is settled by its sources (see [`PyLazyIter::no_gen_lane`]):
/// none is a generator, and any that is itself an adapter is so marked.
/// A `chain` is settled once what it holds and the iterables left to it
/// are plain containers and their cursors (`chain(iterator, padding)`); any
/// other's iterable changes, and a put-back wrapper's isn't looked at.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn note_no_gen_lane(l: &PyLazyIter) {
    use std::sync::atomic::Ordering::Relaxed;
    let plain = |s: &Object| match s {
        Object::Generator(_) => false,
        // (A chain's own steps don't come here: `lazy_gen_lane` answers
        // them by the iterable at hand.)
        Object::LazyIter(inner) => {
            inner.no_gen_lane.load(Relaxed) || chain_without_generators(inner)
        }
        _ => true,
    };
    // SAFETY: a read that runs no code, ending with the match.
    let settled = match unsafe { l.state.peek() } {
        None | Some(LazyIterKind::Ahead { .. }) => false,
        Some(LazyIterKind::Chain { .. }) => chain_without_generators(l),
        Some(LazyIterKind::Map { iters, .. } | LazyIterKind::Zip { iters, .. }) => {
            iters.iter().all(plain)
        }
        Some(LazyIterKind::ZipLongest { iters, .. }) => iters.iter().flatten().all(plain),
        Some(
            LazyIterKind::Enumerate { source, .. }
            | LazyIterKind::Filter { source, .. }
            | LazyIterKind::FilterFalse { source, .. }
            | LazyIterKind::TakeWhile { source, .. }
            | LazyIterKind::DropWhile { source, .. }
            | LazyIterKind::StarMap { source, .. }
            | LazyIterKind::Accumulate { source, .. }
            | LazyIterKind::Islice { source, .. },
        ) => plain(source),
        Some(LazyIterKind::Pairwise { source, .. }) => source.as_ref().is_none_or(plain),
        // (No lane takes any other kind.)
        Some(_) => true,
    };
    if settled {
        l.no_gen_lane.store(true, Relaxed);
    }
}

/// [`lazy_gen_lane`], past its quick answers; with `ahead`, the lane that
/// takes an item a generator gave ahead of the adapter's step (see
/// [`ahead_at`]), whatever the generator's body does.
#[cfg(feature = "jit")]
#[inline(never)]
fn lazy_gen_lane_of(l: &PyLazyIter, nested: bool, ahead: bool) -> GenLane {
    let maybe = |s: &Object| matches!(s, Object::Generator(_) | Object::LazyIter(_));
    let one = |src: &Object, quiet: &dyn Fn() -> bool| {
        if maybe(src) && gen_source(src, nested, ahead) && quiet() {
            GenLane::One
        } else {
            GenLane::No
        }
    };
    // SAFETY: a read that runs no code, ending with this call.
    let Some(kind) = (unsafe { l.state.peek() }) else {
        return GenLane::No;
    };
    match kind {
        // (A strict `map` ends without its source's `StopIteration`,
        // value and all: the general step's.)
        LazyIterKind::Map {
            func,
            iters,
            strict: false,
        } => match iters.as_slice() {
            [src] => one(src, &|| quiet_callback_maybe(func)),
            // (`map(f, gen, xs)`: the arguments pulled as a row.)
            its if (2..=ROW_WIDTH).contains(&its.len())
                && its.iter().any(maybe)
                && its.iter().all(|s| row_source(s, nested, ahead))
                && quiet_callback_maybe(func) =>
            {
                GenLane::One
            }
            _ => GenLane::No,
        },
        LazyIterKind::Enumerate {
            source,
            count,
            count_big: None,
        } if *count < i64::MAX => match source {
            Object::Generator(g) if !ahead && crate::gen_fast::never_steps(g) => GenLane::Never,
            Object::Generator(_) => GenLane::Pair,
            src if gen_source(src, nested, ahead) => GenLane::Pair,
            _ => GenLane::No,
        },
        LazyIterKind::Zip {
            iters,
            strict: false,
            held,
            ..
        } if held.is_empty() => {
            if !iters.iter().any(maybe) {
                return GenLane::No;
            }
            let never = |s: &Object| {
                !ahead && matches!(s, Object::Generator(g) if crate::gen_fast::never_steps(g))
            };
            let plain = |s: &Object| matches!(s, Object::Generator(_) | Object::Iter(_));
            let row = |s: &Object| row_source(s, nested, ahead);
            match iters.as_slice() {
                [a, b] if plain(a) && plain(b) => {
                    if never(a) || never(b) {
                        GenLane::Never
                    } else {
                        GenLane::Pair
                    }
                }
                its if (2..=ROW_WIDTH).contains(&its.len()) && its.iter().all(row) => GenLane::Row,
                _ => GenLane::No,
            }
        }
        LazyIterKind::ZipLongest {
            iters, numactive, ..
        } if (2..=ROW_WIDTH).contains(&iters.len()) && *numactive == iters.len() => {
            let live = |s: &Option<Object>, f: &dyn Fn(&Object) -> bool| s.as_ref().is_some_and(f);
            let row = |s: &Object| row_source(s, nested, ahead);
            if iters.iter().any(|s| live(s, &maybe)) && iters.iter().all(|s| live(s, &row)) {
                GenLane::Row
            } else {
                GenLane::No
            }
        }
        LazyIterKind::Chain {
            active: Some(src), ..
        }
        | LazyIterKind::DropWhile {
            source: src,
            started: true,
            ..
        }
        | LazyIterKind::Pairwise {
            source: Some(src),
            old: Some(_),
        } => one(src, &|| true),
        LazyIterKind::Islice {
            source,
            next_idx,
            pos,
            stop,
            done: false,
            ..
        } if *pos <= *next_idx && stop.is_none_or(|s| *next_idx < s) => one(source, &|| true),
        LazyIterKind::Filter { func, source }
        | LazyIterKind::FilterFalse { func, source }
        | LazyIterKind::TakeWhile {
            func,
            source,
            stopped: false,
        }
        | LazyIterKind::DropWhile {
            func,
            source,
            started: false,
        } => one(source, &|| quiet_pred_maybe(func)),
        LazyIterKind::StarMap { func, source } => one(source, &|| quiet_callback_maybe(func)),
        LazyIterKind::Accumulate {
            source,
            func,
            initial: None,
            ..
        } => one(source, &|| func.as_ref().is_none_or(quiet_callback_maybe)),
        _ => GenLane::No,
    }
}

/// One step of the adapter `l`, another adapter's source, when its kind
/// steps without the interpreter (a `chain`, an `islice`, a `count`, a
/// `zip` of plain cursors, the `itertools` state machines): as
/// [`Interpreter::lazy_core_next`] routes those kinds. `None`, nothing
/// consumed, for a kind with a callback or a step that needs the general
/// path.
#[cfg(feature = "jit")]
fn nested_pure_next(l: &Rc<PyLazyIter>) -> Option<Option<Object>> {
    // SAFETY: the steps below run no code; `l` is a source's own cell,
    // distinct from the adapter's that the caller views.
    let st = unsafe { l.state.peek_mut() }?;
    match st {
        LazyIterKind::Islice { .. }
        | LazyIterKind::Chain { .. }
        | LazyIterKind::Count { .. }
        | LazyIterKind::Cycle { .. } => match lazy_hot_step(st) {
            Some(v) => Some(Some(v)),
            None => itertools_pure_next(l),
        },
        LazyIterKind::Zip { .. } => lazy_pure_next(l),
        LazyIterKind::Map { .. }
        | LazyIterKind::Filter { .. }
        | LazyIterKind::StarMap { .. }
        | LazyIterKind::TakeWhile { .. }
        | LazyIterKind::DropWhile { .. }
        | LazyIterKind::FilterFalse { .. }
        | LazyIterKind::Enumerate { .. }
        | LazyIterKind::GroupBy { .. }
        | LazyIterKind::Grouper { .. }
        | LazyIterKind::Accumulate { func: Some(_), .. }
        | LazyIterKind::CallIter { .. }
        | LazyIterKind::Ahead { .. } => None,
        _ => itertools_pure_next(l),
    }
}

/// Put `v`, an item taken from the adapter source at `src`, back ahead
/// of it: the source becomes a [`LazyIterKind::Ahead`] of the two (the
/// one already there, emptied by the step that took `v`, is refilled, so
/// the wrappers never nest), which gives `v` and then the source's own
/// steps, their end as it is.
fn put_ahead(src: &mut Object, v: Object) {
    if let Object::LazyIter(w) = &*src {
        if let LazyIterKind::Ahead {
            item: slot @ None, ..
        } = &mut *w.state.borrow_mut()
        {
            *slot = Some(v);
            return;
        }
    }
    let rest = std::mem::replace(src, Object::None);
    *src = lazy(LazyIterKind::Ahead {
        item: Some(v),
        rest,
    });
}

/// [`put_ahead`] for the one source of `l`, a `map`, a `filter`, a
/// `filterfalse`, a `starmap`, or an `accumulate`.
#[cfg(feature = "jit")]
#[inline(never)]
pub(crate) fn map_put_back(l: &PyLazyIter, v: Object) {
    match &mut *l.state.borrow_mut() {
        LazyIterKind::Map { iters, .. } => {
            if let Some(src) = iters.first_mut() {
                put_ahead(src, v);
            }
        }
        LazyIterKind::Filter { source, .. }
        | LazyIterKind::FilterFalse { source, .. }
        | LazyIterKind::TakeWhile { source, .. }
        | LazyIterKind::DropWhile { source, .. }
        | LazyIterKind::StarMap { source, .. }
        | LazyIterKind::Accumulate { source, .. } => {
            put_ahead(source, v);
        }
        _ => {}
    }
}

/// What the callback of `l`, a `takewhile` or a `dropwhile`, said of an item
/// (any other adapter has nothing to note): whether the loop keeps it.
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn predicate_told(l: &PyLazyIter, kept: bool) {
    match &mut *l.state.borrow_mut() {
        LazyIterKind::TakeWhile { stopped, .. } if !kept => *stopped = true,
        LazyIterKind::DropWhile { started, .. } if kept => *started = true,
        _ => {}
    }
}

/// `src`'s generator, `src` an adapter's source: itself one, or one that an
/// emptied [`LazyIterKind::Ahead`] wraps.
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn source_generator(src: &Object) -> Option<Rc<crate::object::PyGenerator>> {
    match past_ahead(src)? {
        Object::Generator(g) => Some(g.clone()),
        _ => None,
    }
}

/// Whether `l` is an `enumerate` over another adapter, or a `zip` of two
/// with one last.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn pairs_up(l: &PyLazyIter) -> bool {
    // SAFETY: a read that runs no code, ending with the test.
    match unsafe { l.state.peek() } {
        Some(LazyIterKind::Enumerate {
            source: Object::LazyIter(_),
            ..
        }) => true,
        Some(LazyIterKind::Zip { iters, .. }) => {
            matches!(iters.as_slice(), [_, Object::LazyIter(_)])
        }
        _ => false,
    }
}

/// `src`, an adapter's source, past a [`LazyIterKind::Ahead`] whose item
/// is gone (the source it wraps steps as if unwrapped); `None` while the
/// item waits, which is the general step's to give.
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn past_ahead(src: &Object) -> Option<&Object> {
    let Object::LazyIter(w) = src else {
        return Some(src);
    };
    // SAFETY: a read that runs no code; the caller's view ends before
    // anything that could reach the wrapper runs.
    match unsafe { w.state.peek() } {
        Some(LazyIterKind::Ahead { item: None, rest }) => Some(rest),
        Some(LazyIterKind::Ahead { .. }) => None,
        _ => Some(src),
    }
}

/// Whether `src` is a generator, or an item (or none) ahead of one.
fn over_generator(src: &Object) -> bool {
    let Object::LazyIter(w) = src else {
        return matches!(src, Object::Generator(_));
    };
    // SAFETY: a read that runs no code, ending with the match.
    matches!(
        unsafe { w.state.peek() },
        Some(LazyIterKind::Ahead {
            rest: Object::Generator(_),
            ..
        })
    )
}

/// Whether `l` may be an adapter over a generator, by what earlier steps
/// settled (see [`PyLazyIter::no_gen_lane`]).
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn ahead_maybe(l: &PyLazyIter) -> bool {
    !l.no_gen_lane.load(std::sync::atomic::Ordering::Relaxed)
}

/// The lane that takes an item a generator gave ahead of `l`'s step (see
/// [`ahead_at`]): [`GenLane::Never`] for an `enumerate`, a `chain` or an
/// `islice` right over the generator, whose own step is all it takes.
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn ahead_lane(l: &PyLazyIter) -> GenLane {
    // SAFETY: a read that runs no code, ending with the match.
    match unsafe { l.state.peek() } {
        Some(
            LazyIterKind::Enumerate {
                source,
                count_big: None,
                ..
            }
            | LazyIterKind::Chain {
                active: Some(source),
                ..
            }
            | LazyIterKind::Islice { source, .. },
        ) if over_generator(source) => GenLane::Never,
        _ => lazy_gen_lane_of(l, false, true),
    }
}

/// Whether `l` is a `zip` whose rows [`zip_ahead`] puts together: not
/// strict, of two to six sources, each a generator or a plain cursor, one
/// at least a generator.
#[cfg(feature = "jit")]
pub(crate) fn zip_runs_ahead(l: &PyLazyIter) -> bool {
    // SAFETY: a read that runs no code, ending with the match.
    match unsafe { l.state.peek() } {
        Some(LazyIterKind::Zip {
            iters,
            strict: false,
            ..
        }) => {
            let gen = |s: &Object| matches!(s, Object::Generator(_));
            (2..=ROW_WIDTH).contains(&iters.len())
                && iters.iter().any(gen)
                && iters.iter().all(|s| gen(s) || matches!(s, Object::Iter(_)))
        }
        _ => false,
    }
}

/// What a `zip`'s row waits for (see [`zip_ahead`]).
#[cfg(feature = "jit")]
pub(crate) enum ZipAt {
    /// This generator's next item.
    Gen(Rc<crate::object::PyGenerator>),
    /// Nothing: the row, two items or a tuple of more.
    Pair(Object, Object),
    Row(Object),
    /// The general step.
    No,
}

/// The step of `l`, a `zip` that [`zip_runs_ahead`], from the items it
/// holds on: its cursors' items taken in turn, up to the row's end or a
/// generator. What the sources before a generator gave is held while the
/// generator runs, which only a loop's own `zip` may do: a raise drops
/// the row, and nothing else sees the `zip` then.
#[cfg(feature = "jit")]
pub(crate) fn zip_ahead(l: &Rc<PyLazyIter>) -> ZipAt {
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(LazyIterKind::Zip {
        iters,
        held,
        strict: false,
        ..
    }) = (unsafe { l.state.peek_mut() })
    else {
        return ZipAt::No;
    };
    let n = iters.len();
    while let Some(src) = iters.get(held.len()) {
        match src {
            Object::Iter(c) => {
                let Some(v) = cursor_peek(c) else {
                    return ZipAt::No;
                };
                if cursor_advance(c).is_none() {
                    return ZipAt::No;
                }
                held.push(v);
            }
            Object::Generator(g) if held.is_empty() || Rc::strong_count(l) == 1 => {
                return ZipAt::Gen(g.clone());
            }
            _ => return ZipAt::No,
        }
    }
    if held.len() != n {
        return ZipAt::No;
    }
    if n == 2 {
        let (y, x) = (held.pop(), held.pop());
        return match (x, y) {
            (Some(x), Some(y)) => ZipAt::Pair(x, y),
            _ => ZipAt::No,
        };
    }
    ZipAt::Row(Object::new_tuple(std::mem::take(held)))
}

/// The slot of `l` that holds the source its next step steps first, when
/// that step does nothing before it: an adapter's source, or (unless `l`
/// is `nested` as another's) that adapter's own. (A `zip` of the loop's
/// own is [`zip_ahead`]'s.)
#[cfg(feature = "jit")]
fn ahead_slot(l: &Rc<PyLazyIter>, nested: bool) -> Option<*mut Object> {
    let sole = Rc::strong_count(l) == 1;
    // SAFETY: nothing here runs code; the slot is the caller's to read
    // before anything that could reach the adapter runs.
    let src: *mut Object = match unsafe { l.state.peek_mut() }? {
        LazyIterKind::Map {
            iters,
            strict: false,
            ..
        } => iters.first_mut()?,
        LazyIterKind::Zip {
            iters,
            strict: false,
            held,
            ..
        } if held.is_empty() => iters.first_mut()?,
        // (A raise ends it for good, which nothing sees of a loop's own.)
        LazyIterKind::ZipLongest {
            iters, numactive, ..
        } if !nested && sole && *numactive == iters.len() => iters.first_mut()?.as_mut()?,
        LazyIterKind::Islice {
            source,
            next_idx,
            pos,
            stop,
            done: false,
            ..
        } if *pos <= *next_idx && stop.is_none_or(|s| *next_idx < s) => source,
        LazyIterKind::Enumerate { source, .. }
        | LazyIterKind::Filter { source, .. }
        | LazyIterKind::FilterFalse { source, .. }
        | LazyIterKind::StarMap { source, .. }
        | LazyIterKind::TakeWhile {
            source,
            stopped: false,
            ..
        }
        | LazyIterKind::DropWhile { source, .. }
        | LazyIterKind::Accumulate {
            source,
            initial: None,
            ..
        }
        | LazyIterKind::Pairwise {
            source: Some(source),
            old: Some(_),
        }
        | LazyIterKind::Chain {
            active: Some(source),
            ..
        } => source,
        // (Between two iterables that a generator gives: see `chain_at`.)
        LazyIterKind::Chain {
            source: Some(source),
            active: None,
        } if !nested && over_generator(source) => source,
        _ => return None,
    };
    // SAFETY: as above.
    match past_ahead(unsafe { &*src }) {
        Some(Object::LazyIter(inner)) if !nested => ahead_slot(inner, true),
        _ => Some(src),
    }
}

/// Whether `l` is a `chain` whose iterables a generator gives
/// (`chain.from_iterable(f(x) for x in xs)`).
#[cfg(feature = "jit")]
#[inline]
pub(crate) fn chain_of_generator(l: &PyLazyIter) -> bool {
    // SAFETY: a read that runs no code, ending with the match.
    matches!(unsafe { l.state.peek() }, Some(LazyIterKind::Chain {
        source: Some(source),
        ..
    }) if over_generator(source))
}

/// Where the next step of a [`chain_of_generator`] stands.
#[cfg(feature = "jit")]
pub(crate) enum ChainAt {
    /// The step's item.
    Item(Object),
    /// The iterable at hand has ended, and left the chain: to release.
    Spent(Object),
    /// The generator that gives the next iterable, to run.
    Run(Rc<crate::object::PyGenerator>),
    /// The iterable at hand is itself a generator.
    Inner,
    /// The generator has ended, and the chain with it.
    End,
    /// Anything else: the general step's.
    Other,
}

/// [`ChainAt`] for `l`, a [`chain_of_generator`], with `next`, if any, the
/// iterable that its generator just gave. Runs no code.
#[cfg(feature = "jit")]
pub(crate) fn chain_at(l: &PyLazyIter, next: Option<Object>) -> ChainAt {
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(LazyIterKind::Chain {
        source: source @ Some(_),
        active,
    }) = (unsafe { l.state.peek_mut() })
    else {
        // (The generator's body drained the chain: as the general step,
        // whose chain forgets the iterable too.)
        return ChainAt::Other;
    };
    let mut next = next;
    loop {
        match active {
            Some(Object::Iter(c)) => {
                let sole = Rc::strong_count(c) == 1;
                // SAFETY: a step that runs no code; the view ends with it.
                let Some(cur) = (unsafe { c.peek_mut() }) else {
                    return ChainAt::Other;
                };
                if let Some(v) = cur.pure_next() {
                    return ChainAt::Item(v);
                }
                // (An iterator that something else holds too is left
                // exhausted, which is the general step's to do.)
                if !sole || !cur.plain_at_end() {
                    return ChainAt::Other;
                }
                return match active.take() {
                    Some(spent) => ChainAt::Spent(spent),
                    None => ChainAt::Other,
                };
            }
            Some(Object::Generator(_)) => return ChainAt::Inner,
            Some(_) => return ChainAt::Other,
            None => {}
        }
        let Some(src) = source else {
            return ChainAt::Other;
        };
        let Some(v) = next.take().or_else(|| take_waiting(src)) else {
            let g = match past_ahead(src) {
                Some(Object::Generator(g)) => g.clone(),
                _ => return ChainAt::Other,
            };
            if !g.is_finished() {
                return ChainAt::Run(g);
            }
            drop(source.take());
            return ChainAt::End;
        };
        *active = Some(match v {
            Object::List(_) | Object::Tuple(_) | Object::Str(_) | Object::Range(_) => {
                match v.make_iter() {
                    Ok(it) => Object::Iter(Rc::new(RefCell::new(it))),
                    Err(_) => {
                        put_ahead(src, v);
                        return ChainAt::Other;
                    }
                }
            }
            Object::Iter(_) | Object::Generator(_) => v,
            v => {
                put_ahead(src, v);
                return ChainAt::Other;
            }
        });
    }
}

/// Where the source that `l`'s next step steps first stands (see
/// [`ahead_at`]).
#[cfg(feature = "jit")]
pub(crate) enum AheadAt {
    /// A generator: running it is all that step does first.
    Gen(Rc<crate::object::PyGenerator>),
    /// An item it gave already waits ahead of it.
    Waiting,
    /// Anything else.
    No,
}

/// The generator a loop's adapter steps next, for the loop to run it
/// itself, as a loop over the generator would, and the adapter to take its
/// item (`Interpreter::ahead_step`): the adapter's own step runs its body
/// in a core loop of its own.
#[cfg(feature = "jit")]
pub(crate) fn ahead_at(l: &Rc<PyLazyIter>) -> AheadAt {
    let Some(slot) = ahead_slot(l, false) else {
        return AheadAt::No;
    };
    // SAFETY: as `ahead_slot`'s.
    match past_ahead(unsafe { &*slot }) {
        None => AheadAt::Waiting,
        Some(Object::Generator(g)) => AheadAt::Gen(g.clone()),
        Some(_) => AheadAt::No,
    }
}

/// [`ahead_at`]'s generator (or the one a `zip`'s row waits for), where
/// the adapter holds it.
#[cfg(feature = "jit")]
pub(crate) fn ahead_ref(l: &Rc<PyLazyIter>) -> Option<&Rc<crate::object::PyGenerator>> {
    if zip_runs_ahead(l) {
        // SAFETY: a read that runs no code; the caller's view ends before
        // the generator runs.
        if let Some(LazyIterKind::Zip { iters, held, .. }) = unsafe { l.state.peek() } {
            if let Some(Object::Generator(g)) = iters.get(held.len()) {
                return Some(g);
            }
        }
        return None;
    }
    let slot = ahead_slot(l, false)?;
    // SAFETY: as above.
    match past_ahead(unsafe { &*slot }) {
        Some(Object::Generator(g)) => Some(g),
        _ => None,
    }
}

/// [`ahead_ref`]'s generator, held.
#[cfg(feature = "jit")]
pub(crate) fn ahead_run(l: &Rc<PyLazyIter>) -> Option<Rc<crate::object::PyGenerator>> {
    ahead_ref(l).cloned()
}

/// `v`, which the generator [`ahead_at`] (or [`zip_ahead`]) found for `l`
/// gave, kept for the adapter's next step: ahead of the generator, or in
/// the row the `zip` holds. (If the generator's body changed the adapter's
/// state, `v` goes where a general step's would, nowhere.)
#[cfg(feature = "jit")]
pub(crate) fn ahead_put(l: &Rc<PyLazyIter>, v: Object) {
    if zip_runs_ahead(l) {
        if let LazyIterKind::Zip { held, .. } = &mut *l.state.borrow_mut() {
            held.push(v);
        }
        return;
    }
    if let Some(slot) = ahead_slot(l, false) {
        // SAFETY: as `ahead_slot`'s.
        put_ahead(unsafe { &mut *slot }, v);
    }
}

/// The item that waits ahead of `src` (see [`put_ahead`]), taken.
#[cfg(feature = "jit")]
#[inline]
fn take_waiting(src: &Object) -> Option<Object> {
    let Object::LazyIter(w) = src else {
        return None;
    };
    // SAFETY: nothing here runs code; the view ends with the take.
    match unsafe { w.state.peek_mut() } {
        Some(LazyIterKind::Ahead { item, .. }) => item.take(),
        _ => None,
    }
}

/// What [`Interpreter::ahead_step`] made of an item.
#[cfg(feature = "jit")]
pub(crate) enum AheadGot {
    /// The adapter's item, or its pair.
    Item(Object),
    Pair(Object, Object),
    /// The item is gone, and the adapter wants the next one (a `filter`
    /// turned it down).
    More,
    /// The general step goes on, the item waiting for it.
    No,
}

/// Whether `func`, an adapter's callback, may run as a call that runs no
/// frame (see [`Interpreter::pure_callback`]): anything but a Python
/// function (or a method bound to one) known to call or store.
#[cfg(feature = "jit")]
#[inline]
fn quiet_callback_maybe(func: &Object) -> bool {
    match func {
        Object::Function(_) => !callback_runs_code(func),
        f => pure_callback_maybe(f),
    }
}

/// The adapter whose sources [`Interpreter::gen_row_pull`] steps.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum RowOf {
    Zip,
    Longest,
    Map,
}

/// What [`Interpreter::lazy_gen_pred`] does with an item by its
/// predicate's verdict.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum GenPred {
    Filter,
    FilterFalse,
    TakeWhile,
    DropWhile,
}

/// Whether `func` is a Python function that can't run as a pure callback
/// (see [`pure_callback_maybe`]) by its recorded verdict: one load for a
/// pure leaf, ahead of the rest.
#[inline(always)]
pub(crate) fn callback_runs_code(func: &Object) -> bool {
    let f = match func {
        Object::Function(f) => f,
        Object::BoundMethod(bm) => match &bm.function {
            Object::Function(f) => f,
            _ => return false,
        },
        // (Its class's Python `__call__`, whose verdict decides it; a class's
        // Python `__new__`.)
        Object::Instance(_) | Object::Type(_) => return !pure_callback_maybe(func),
        _ => return false,
    };
    // SAFETY: a function's code is only replaced under the GIL, and the
    // reference ends here.
    let code = unsafe { &*f.code.as_ptr() };
    (code.jit_hint.pure_leaf() == Some(false) || code.has_varkeywords) && !pure_callback_maybe(func)
}

/// Whether `l` is a `map` or a `filter` (over anything but a generator)
/// whose callback is a Python function that can't run as a pure callback
/// (see [`pure_callback_maybe`]): one that calls or stores, say. No step
/// that runs no code takes one.
#[inline]
pub(crate) fn lazy_calls_python(l: &Rc<PyLazyIter>) -> bool {
    // SAFETY: a read that runs no code, ending with this call.
    match unsafe { l.state.peek() } {
        Some(LazyIterKind::Map { func, .. }) => callback_runs_code(func),
        Some(LazyIterKind::Filter { func, source }) => {
            !matches!(source, Object::Generator(_)) && callback_runs_code(func)
        }
        _ => false,
    }
}

/// Whether `l` is a `groupby` whose key is a Python function that runs
/// code, whose steps the general step takes ([`Interpreter::groupby_next`]).
pub(crate) fn groupby_calls(l: &Rc<PyLazyIter>) -> bool {
    // SAFETY: a read that runs no code, ending with this call.
    matches!(
        unsafe { l.state.peek() },
        Some(LazyIterKind::GroupBy { keyfunc: f @ Object::Function(_), .. })
            if !pure_callback_maybe(f)
    )
}

pub(crate) fn lazy_stops_quietly(l: &Rc<PyLazyIter>) -> bool {
    // SAFETY: reads that run no code, ending with this call.
    let Some(st) = (unsafe { l.state.peek() }) else {
        return false;
    };
    let last = Rc::strong_count(l) == 1;
    match st {
        LazyIterKind::Zip {
            iters,
            strict,
            result,
            spare,
            held,
            distinct: _,
        } => {
            // (The first source at its end stops the step: those ahead of
            // it are plain cursors with an item left, `zip(xs, xs[1:])`'s.)
            let Some(k) = iters.iter().position(cursor_at_end) else {
                return false;
            };
            // (A strict one's sources must all end together, or the
            // general step raises.)
            if !held.is_empty()
                || !iters[..k].iter().all(cursor_has_next)
                || (*strict && !iters.iter().all(|i| cursor_at_end(i) && quiet_source(i)))
            {
                return false;
            }
            !last || quiet_zip_parts(iters, &[result.as_ref(), spare.as_ref()])
        }
        LazyIterKind::Accumulate {
            source,
            func: None,
            total,
            initial: None,
        } => {
            cursor_at_end(source)
                && (!last || (quiet_source(source) && total.as_ref().is_none_or(plain_value)))
        }
        // An `enumerate` over such an adapter (`enumerate(zip(xs, ys))`):
        // its own state, a machine count, dies quietly.
        LazyIterKind::Enumerate {
            source: Object::LazyIter(src),
            count_big: None,
            ..
        } => lazy_stops_quietly(src),
        _ => false,
    }
}

/// The end of the dict or dict-view cursor `cur` (an
/// `enumerate`'s source: `for i, (k, v) in enumerate(d.items())`), as the
/// checked step finds it: the cursor exhausted, letting go of its hold on
/// the dict, and `true`, when that frees nothing that could run code (see
/// `Interpreter::core_dict_next`). `false`, nothing touched, for any
/// other iterator, an item left, a dict changed since the first step, or
/// an end the checked step must take.
pub(crate) fn dict_cursor_end(cur: &mut PyIterator) -> bool {
    let PyIterator::DictKeys {
        index,
        dict: Some(d),
        len,
        watch,
        reverse,
        odict,
        ..
    } = &*cur
    else {
        return false;
    };
    // (A reversed one ends at the bottom; an `OrderedDict`'s size is its
    // payload's.)
    if watch
        .as_ref()
        .is_some_and(crate::object::DictWatch::changed)
        // SAFETY: reads that run no code, ending with the test.
        || odict
            .as_ref()
            .is_some_and(|p| unsafe { p.peek() }.is_none_or(|p| p.len() != *len))
        || !unsafe { d.peek() }.is_some_and(|data| {
            (odict.is_some() || data.len() == *len)
                && if *reverse {
                    *index == 0
                } else {
                    data.get_index(*index).is_none()
                }
        })
    {
        return false;
    }
    matches!(
        crate::Interpreter::core_dict_next(cur, false, true),
        crate::DictStep::Exhausted
    )
}

/// [`gen_pair_end_quiet`] for the other adapters over one generator that
/// end with it (`map`, `filter`, `islice`, ...), and for a `zip` of any
/// number of sources: whether `l` ends where its source just finished, and
/// leaves the loop's stack with nothing run.
#[cfg(feature = "jit")]
pub(crate) fn gen_one_end_quiet(l: &Rc<PyLazyIter>) -> bool {
    let sole = Rc::strong_count(l) == 1;
    let finished =
        |s: &Object| matches!(past_ahead(s), Some(Object::Generator(g)) if g.is_finished());
    let quiet = |o: &Object| !sole || quiet::drops_quietly(o);
    let maybe = |o: &Option<Object>| o.as_ref().is_none_or(quiet);
    // SAFETY: nothing below runs code; the view ends with the match.
    match unsafe { l.state.peek() } {
        Some(LazyIterKind::Map {
            func,
            iters,
            strict: false,
        }) => matches!(iters.as_slice(), [s] if finished(s)) && quiet(func),
        Some(
            LazyIterKind::Filter { func, source }
            | LazyIterKind::FilterFalse { func, source }
            | LazyIterKind::StarMap { func, source }
            | LazyIterKind::TakeWhile { func, source, .. }
            | LazyIterKind::DropWhile { func, source, .. },
        ) => finished(source) && quiet(func),
        Some(LazyIterKind::Islice { source, .. }) => finished(source),
        Some(LazyIterKind::Accumulate {
            source,
            func,
            total,
            initial: None,
        }) => finished(source) && maybe(func) && maybe(total),
        Some(LazyIterKind::Pairwise {
            source: Some(source),
            old,
        }) => finished(source) && maybe(old),
        Some(LazyIterKind::Enumerate { .. } | LazyIterKind::Zip { .. }) => gen_pair_end_quiet(l),
        _ => false,
    }
}

/// Whether a loop's `enumerate(gen)` or two-source `zip`, under whose
/// step by `Interpreter::lazy_gen_pair` a source generator just finished
/// (see `Interpreter::gen_lane_ended`), ends there and leaves the loop's
/// stack with nothing run. The source that finished is the `enumerate`'s,
/// the `zip`'s first when it holds no item, or its second when it holds
/// the first's item and that item is plain; and the adapter is one
/// something else holds too (a count goes down), or one whose other source
/// is a finished generator, a generator or cursor held elsewhere, or a
/// cursor whose release is quiet (see [`quiet_sources`]). `true` with the
/// held item dropped, as `zip` drops it; nothing else needs settling for a
/// later step, which a finished generator ends again.
#[cfg(feature = "jit")]
pub(crate) fn gen_pair_end_quiet(l: &Rc<PyLazyIter>) -> bool {
    let sole = Rc::strong_count(l) == 1;
    let finished =
        |s: &Object| matches!(past_ahead(s), Some(Object::Generator(g)) if g.is_finished());
    let quiet = |s: &Object| {
        !sole
            || match s {
                Object::Generator(g) => Rc::strong_count(g) > 1 || g.is_finished(),
                other => quiet_sources(std::slice::from_ref(other)),
            }
    };
    // SAFETY: nothing below runs code; the view ends with the match.
    match unsafe { l.state.peek_mut() } {
        Some(LazyIterKind::Enumerate { source, .. }) => finished(source),
        Some(LazyIterKind::Zip {
            iters,
            held,
            strict: false,
            ..
        }) => {
            let [a, b] = iters.as_slice() else {
                return false;
            };
            let ended = match held.as_slice() {
                [] => finished(a),
                [x] => plain_value(x) && finished(b),
                _ => false,
            };
            if !(ended && quiet(a) && quiet(b)) {
                return false;
            }
            held.clear();
            true
        }
        _ => false,
    }
}

/// [`lazy_stops_quietly`]'s stop, made: the cursor whose end it found
/// (a `zip`'s first, an `accumulate`'s source, through an `enumerate`)
/// exhausted as the general step leaves it, so one someone else holds
/// sees no later appends. `false` (nothing touched) when the adapter
/// doesn't stop quietly, or when exhausting that cursor could release a
/// container whose items run code.
pub(crate) fn lazy_stop_quietly(l: &Rc<PyLazyIter>) -> bool {
    // SAFETY: a read that runs no code; the view ends with the test.
    if matches!(unsafe { l.state.peek() }, Some(LazyIterKind::Chain { .. })) {
        return chain_stop_quietly(l);
    }
    // (`lazy_stops_quietly` already found the release of an adapter no
    // one else holds quiet, sources and all; one held elsewhere too lets
    // go of only the cursor it exhausts, checked here.)
    fn ended(l: &Rc<PyLazyIter>) -> bool {
        let last = Rc::strong_count(l) == 1;
        let exhaust = |c: &Object| {
            if last {
                exhaust_cursor(c);
                true
            } else {
                exhaust_quietly(c)
            }
        };
        // SAFETY: reads that run no code; `exhaust_cursor` runs none
        // either once the release is known quiet, and the view ends here.
        match unsafe { l.state.peek() } {
            Some(LazyIterKind::Zip {
                iters,
                strict: true,
                ..
            }) => zip_strict_end(iters),
            // (The sources ahead of the one that ended each lose the item
            // the step took from them, which they still hold.)
            Some(LazyIterKind::Zip { iters, .. }) => {
                let Some(k) = iters.iter().position(cursor_at_end) else {
                    return false;
                };
                if !last && !quiet_sources(&iters[k..=k]) {
                    return false;
                }
                for i in iters {
                    if cursor_at_end(i) {
                        exhaust_cursor(i);
                        return true;
                    }
                    if let Object::Iter(c) = i {
                        // SAFETY: a step that runs no code.
                        let _ = unsafe { c.peek_mut() }.is_some_and(PyIterator::pure_skip);
                    }
                }
                false
            }
            Some(LazyIterKind::Accumulate { source, .. }) => exhaust(source),
            Some(LazyIterKind::Enumerate {
                source: Object::LazyIter(src),
                ..
            }) => ended(src),
            _ => false,
        }
    }
    fn exhaust_quietly(c: &Object) -> bool {
        if !quiet_sources(std::slice::from_ref(c)) {
            return false;
        }
        exhaust_cursor(c);
        true
    }
    lazy_stops_quietly(l) && ended(l)
}

/// Whether the adapter `l` ends at its next step because the source that
/// step asks first is at its end, found with no code run: a deque's or an
/// array's iterator, or a dict's over an unchanged dict (`for i, x in
/// enumerate(dq)`, `for x in map(f, d)`), left as the general step leaves
/// it. The loop lets the adapter go; `false`, nothing touched, for any
/// other.
#[cfg(feature = "jit")]
pub(crate) fn source_ended(l: &PyLazyIter) -> bool {
    use crate::stdlib::{collections_native::deque_ended, struct_mod};
    // SAFETY: nothing below runs code; the view ends with this call.
    let src = match unsafe { l.state.peek() } {
        Some(
            LazyIterKind::Enumerate { source, .. }
            | LazyIterKind::Filter { source, .. }
            | LazyIterKind::FilterFalse { source, .. }
            | LazyIterKind::StarMap { source, .. }
            | LazyIterKind::TakeWhile { source, .. }
            | LazyIterKind::DropWhile { source, .. },
        ) => source,
        Some(LazyIterKind::Map { iters, strict, .. }) if !*strict || iters.len() == 1 => {
            let Some(src) = iters.first() else {
                return false;
            };
            src
        }
        Some(LazyIterKind::Zip {
            iters,
            held,
            strict: false,
            ..
        }) if held.is_empty() => {
            let Some(src) = iters.first() else {
                return false;
            };
            src
        }
        _ => return false,
    };
    // (Its container dies with it, or what it holds: the general step's.)
    if matches!(src, Object::Instance(_)) && !drops_quietly(src) {
        return false;
    }
    match src {
        Object::Instance(inst) if struct_mod::is_array_iter(inst) => {
            struct_mod::array_iter_ended(inst)
                && match struct_mod::array_for_step(inst, true) {
                    struct_mod::ArrayStep::End(array) => {
                        drop(array);
                        true
                    }
                    _ => false,
                }
        }
        Object::Instance(inst) => deque_ended(inst),
        // SAFETY: as above.
        Object::Iter(c) => unsafe { c.peek_mut() }.is_some_and(dict_cursor_end),
        _ => false,
    }
}

/// `chain`'s end, as its general step finds it, where letting go of its
/// spent cursors frees nothing that could run code (`any(p(x) for x in
/// chain(xs, ys))`): the source in progress a plain cursor at its end
/// whose sequence lives on (or none), and the sources' cursor at its end,
/// each source plain or held elsewhere too. Both let go, as the general
/// step's end leaves them, and `true`; `false`, nothing touched,
/// otherwise.
fn chain_stop_quietly(l: &PyLazyIter) -> bool {
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(LazyIterKind::Chain { source, active }) = (unsafe { l.state.peek_mut() }) else {
        return false;
    };
    if !active.as_ref().is_none_or(spent_cursor_droppable) {
        return false;
    }
    let sources_quiet = match source.as_ref() {
        None => true,
        Some(Object::Iter(c)) => {
            // SAFETY: a read that runs no code.
            unsafe { c.peek() }.is_some_and(|cur| {
                cur.plain_at_end()
                    && (Rc::strong_count(c) > 1
                        || match cur {
                            PyIterator::Tuple { items, .. } => {
                                crate::shared_value::ThinArc::strong_count(items) > 1
                                    || items.iter().all(|x| {
                                        plain_value(x)
                                            || held_elsewhere(x)
                                            || matches!(x, Object::Range(_))
                                            || matches!(x, Object::Generator(g) if g.is_finished())
                                    })
                                    || chain_sources_survive(items, active.as_ref())
                            }
                            _ => quiet_cursor_items(c),
                        })
            })
        }
        Some(_) => false,
    };
    if !sources_quiet {
        return false;
    }
    let a = active.take();
    let s = source.take();
    drop(a);
    drop(s);
    true
}

/// Whether releasing `chain`'s spent sources, `items` (each a source
/// `chain(xs[:3], ys[:3])` was given), with `active`, its spent cursor
/// over the last of them, frees nothing that runs code: each source a
/// scalar or range, held by an owner outside them, or a list or tuple
/// that dies with them whose items all survive (see [`items_survive`]).
fn chain_sources_survive<'a>(items: &'a [Object], active: Option<&Object>) -> bool {
    // The list or tuple the spent cursor holds, when it dies with the
    // chain (by address: an empty tuple's may be shared, whose release
    // frees nothing either way).
    let mut act_list = std::ptr::null();
    let mut act_tuple = std::ptr::null();
    if let Some(Object::Iter(c)) = active {
        if Rc::strong_count(c) == 1 {
            // SAFETY: a read that runs no code, ending with this call.
            match unsafe { c.peek() } {
                Some(PyIterator::List {
                    items, owner: None, ..
                }) => act_list = Rc::as_ptr(items),
                Some(PyIterator::Tuple { items, .. }) => act_tuple = items.as_ptr(),
                _ => {}
            }
        }
    }
    // The source's own count, less the spent cursor's reference, and its
    // items when that leaves only the chain's.
    let dying = |x: &'a Object| -> (usize, Option<&'a [Object]>) {
        match x {
            Object::List(l) => {
                let n = Rc::strong_count(l) - usize::from(Rc::as_ptr(l) == act_list);
                // SAFETY: a read that runs no code; the borrow ends with
                // the test below, which runs none.
                (
                    n,
                    (n == 1)
                        .then(|| unsafe { l.peek() }.map(|v| &v[..]))
                        .flatten(),
                )
            }
            Object::Tuple(t) => {
                let n = crate::shared_value::ThinArc::strong_count(t)
                    - usize::from(t.as_ptr() == act_tuple);
                (n, (n == 1).then_some(&t[..]))
            }
            _ => (0, None),
        }
    };
    crate::sync::release_gates() == 0
        && items.iter().all(|x| {
            plain_value(x) || matches!(x, Object::Range(_)) || {
                let (n, seq) = dying(x);
                n > 1 || seq.is_some()
            }
        })
        && {
            let mut seqs: [&[Object]; 8] = [&[]; 8];
            let mut k = 0;
            for v in items.iter().filter_map(|x| dying(x).1) {
                if k == seqs.len() {
                    return false;
                }
                seqs[k] = v;
                k += 1;
            }
            items_survive(&seqs[..k])
        }
}

/// Whether every item of the sequences in `seqs` survives their release
/// together (short ones, `zip(xs[:5], ys[:5])`'s and `chain(xs[:3],
/// ys)`'s slices): a scalar, or one whose count is past its places in
/// them all (so some owner outside them keeps it), while nothing
/// observes releases.
fn items_survive(seqs: &[&[Object]]) -> bool {
    if crate::sync::release_gates() != 0 {
        return false;
    }
    // Each distinct counted item, and its places.
    let mut seen: [(*const std::sync::atomic::AtomicUsize, usize); 16] =
        [(std::ptr::null(), 0); 16];
    let mut n = 0;
    for &seq in seqs {
        for i in seq {
            if plain_value(i) {
                continue;
            }
            let Some(w) = i.strong_word() else {
                continue;
            };
            let mut k = 0;
            while k < n && seen[k].0 != w {
                k += 1;
            }
            if k < n {
                seen[k].1 += 1;
            } else if n < seen.len() {
                seen[n] = (w, 1);
                n += 1;
            } else {
                return false;
            }
        }
    }
    seen[..n].iter().all(|&(w, places)| {
        // SAFETY: an item of the live sequences owns a reference to it.
        unsafe { &*w }.load(std::sync::atomic::Ordering::Relaxed) > places
    })
}

/// The sequence a plain cursor no one else holds walks, when no one
/// else holds it either.
fn sole_cursor_items(c: &Object) -> Option<&[Object]> {
    let Object::Iter(rc) = c else {
        return None;
    };
    if Rc::strong_count(rc) != 1 {
        return None;
    }
    // SAFETY: a read that runs no code; the borrow ends with the caller's
    // test, which runs none.
    match unsafe { rc.peek() }? {
        PyIterator::List {
            items, owner: None, ..
        } if Rc::strong_count(items) == 1 => unsafe { items.peek() }.map(|v| &v[..]),
        PyIterator::Tuple { items, .. }
            if crate::shared_value::ThinArc::strong_count(items) == 1 =>
        {
            Some(items)
        }
        _ => None,
    }
}

/// Whether releasing the cursors `iters` (a `zip`'s sources) runs no
/// code: each one [`quiet_source`], or a cursor no one else holds over a
/// sequence no one else holds whose items all survive (see
/// [`items_survive`]).
fn quiet_sources(iters: &[Object]) -> bool {
    quiet_zip_parts(iters, &[])
}

/// [`quiet_sources`], with `tuples` (a `zip`'s kept result tuples)
/// released too: each one held elsewhere or of scalars, or else no one
/// else's, its items counted with the sources'.
fn quiet_zip_parts(iters: &[Object], tuples: &[Option<&crate::object::SharedTuple>]) -> bool {
    // The sequences that die with the adapter, holding more than scalars.
    let mut seqs: [&[Object]; 8] = [&[]; 8];
    let mut k = 0;
    for i in iters {
        match sole_cursor_items(i) {
            Some(v) if v.iter().all(quiet_item) => {}
            Some(v) if k < seqs.len() => {
                seqs[k] = v;
                k += 1;
            }
            Some(_) => return false,
            None if quiet_source(i) => {}
            None => return false,
        }
    }
    for t in tuples.iter().flatten() {
        if crate::shared_value::ThinArc::strong_count(t) > 1 || t.iter().all(plain_value) {
            continue;
        }
        if k == seqs.len() {
            return false;
        }
        seqs[k] = t;
        k += 1;
    }
    k == 0 || items_survive(&seqs[..k])
}

/// Whether another owner holds `v` too (so releasing this reference frees
/// nothing), while nothing observes releases.
fn held_elsewhere(v: &Object) -> bool {
    crate::sync::release_gates() == 0
        && v.strong_word()
            // SAFETY: `v` owns a reference to the live allocation.
            .is_some_and(|w| unsafe { &*w }.load(std::sync::atomic::Ordering::Relaxed) > 1)
}

/// Whether `it` is a plain cursor with an item left, which it gives
/// without running code.
fn cursor_has_next(it: &Object) -> bool {
    let Object::Iter(c) = it else {
        return false;
    };
    // SAFETY: reads that run no code, ending with this call.
    unsafe { c.peek() }.is_some_and(PyIterator::pure_has_next)
}

/// Whether `it` is a plain cursor (a tuple's, an unowned list's, a
/// range's, a string's or a byte string's) at its end.
pub(crate) fn cursor_at_end(it: &Object) -> bool {
    let Object::Iter(c) = it else {
        return false;
    };
    // SAFETY: reads that run no code, ending with this call.
    unsafe { c.peek() }.is_some_and(PyIterator::plain_at_end)
}

/// The step of a `map`, `filter` or `starmap` whose one source is the
/// plain cursor `src`, at the cursor's end: `Some(None)` (the cursor
/// exhausted, as the general step's own step leaves it) when it is at its
/// end and letting go of its sequence runs nothing; `None` (nothing done)
/// otherwise.
pub(crate) fn cursor_end_quietly(src: &Object) -> Option<Option<Object>> {
    let Object::Iter(c) = src else {
        return None;
    };
    // SAFETY: a read that runs no code; the view ends with the test.
    if !(unsafe { c.peek() }.is_some_and(|it| it.plain_at_end()) && quiet_source(src)) {
        return None;
    }
    exhaust_cursor(src);
    Some(None)
}

/// The end of a strict `zip` whose sources are all plain cursors at their
/// ends, as the general step finds it (each asked in turn, each finding its
/// end): all exhausted, and `true`. `false`, nothing touched, when any
/// source has an item left (the general step raises) or isn't such a
/// cursor, or letting one go could run code.
fn zip_strict_end(iters: &[Object]) -> bool {
    if !iters.iter().all(|i| cursor_at_end(i) && quiet_source(i)) {
        return false;
    }
    for i in iters {
        exhaust_cursor(i);
    }
    true
}

/// The end of a non-strict `zip` whose first source `a` is a plain cursor
/// at its end, as the general step finds it (the other sources untouched):
/// `a` exhausted as [`cursor_end_quietly`] leaves it, and `true`. `false`
/// (nothing touched) for anything else, an end whose release could
/// run code included. A step after this one finds the same end, so a
/// caller that declines it loses nothing. (An `enumerate` over the `zip`
/// ends with it, saving both adapters' general steps.)
fn zip_first_end(a: &Object) -> bool {
    let Object::Iter(c) = a else {
        return false;
    };
    // SAFETY: a read that runs no code; the view ends with the test.
    if !(unsafe { c.peek() }.is_some_and(|it| it.plain_at_end()) && quiet_source(a)) {
        return false;
    }
    exhaust_cursor(a);
    true
}

/// The step that finds the end of a cursor [`cursor_at_end`] found at its
/// end, so one someone else holds is exhausted as a general step leaves
/// it (a list's sees no later appends). Runs no code.
fn exhaust_cursor(it: &Object) {
    if let Object::Iter(c) = it {
        // SAFETY: a step that runs no code at the end; the view ends here.
        if let Some(cur) = unsafe { c.peek_mut() } {
            let end = cur.next_value();
            debug_assert!(end.is_none());
            drop(end);
        }
    }
}

/// Whether `xs.extend(src)` of exact list `dst` may take [`seq_cursor_extend`]:
/// `src` a tuple's or an unowned list's cursor (not over `dst`, whose
/// extend never ends), whose drop at the end runs no code.
pub(crate) fn seq_cursor_extend_ok(dst: &Rc<RefCell<Vec<Object>>>, src: &Object) -> bool {
    use crate::object::PyIterator;
    let Object::Iter(c) = src else {
        return false;
    };
    // SAFETY: a read that runs no code, ending with this call.
    match unsafe { c.peek() } {
        Some(PyIterator::Tuple { .. }) => {}
        Some(PyIterator::List {
            items, owner: None, ..
        }) if !Rc::ptr_eq(items, dst) => {}
        _ => return false,
    }
    quiet_source(src)
}

/// `xs.extend(it)` of a cursor [`seq_cursor_extend_ok`] admits: its
/// remaining items appended in one borrow, the cursor left exhausted as
/// its own steps leave it. `false` (nothing done) when it doesn't admit.
pub(crate) fn seq_cursor_extend(dst: &Rc<RefCell<Vec<Object>>>, src: &Object) -> bool {
    if !seq_cursor_extend_ok(dst, src) {
        return false;
    }
    let Object::Iter(c) = src else {
        return false;
    };
    {
        // SAFETY: reads and a copy that run no code; both views end here.
        let (Some(cur), Some(xs)) = (unsafe { c.peek_mut() }, unsafe { dst.peek_mut() }) else {
            return false;
        };
        let Some((items, i)) = seq_cursor(cur) else {
            return false;
        };
        if let Some(rest) = items.get(*i..) {
            xs.extend(rest.iter().map(crate::clone_hot));
        }
        *i = items.len();
    }
    exhaust_cursor(src);
    true
}

/// A scalar dies quietly.
pub(crate) fn plain_value(v: &Object) -> bool {
    matches!(
        v,
        Object::Int(_)
            | Object::Float(_)
            | Object::Bool(_)
            | Object::None
            | Object::Str(_)
            | Object::Bytes(_)
    )
}

impl Interpreter {
    /// `sep.join(m)` of `m = map(f, it)` over one `bytes`, tuple or list
    /// cursor, every remaining item's value settled without running code:
    /// `join` of those values (`None` declines), and the cursor then at
    /// its end, as draining the map leaves it. `f` is a dict's (or a dict
    /// subclass's) own `__getitem__`, each item a key the table holds
    /// (found by exact native equality) with an exact `str` value
    /// (`''.join(map(quoter, bs))` in `urllib.parse.quote_from_bytes`); a
    /// leaf builtin answering a `str` (`map(str.upper, words)`,
    /// `map(chr, codes)`); or `str` itself (`map(str, ints)`), each item
    /// an immutable scalar, so no value computed and then dropped on a
    /// decline was observed. `None`, nothing taken, otherwise: a miss (a
    /// subclass's `__missing__` may serve it), a value `str.join` takes
    /// another way, a source whose release could run code. (Without it,
    /// the call left compiled code to run the drain.)
    pub(crate) fn join_map_lookup(
        &self,
        m: &Object,
        join: impl FnOnce(&[Object]) -> Option<Object>,
    ) -> Option<Object> {
        let Object::LazyIter(l) = m else {
            return None;
        };
        // SAFETY: reads that run no code; the view ends with this call.
        let LazyIterKind::Map { func, iters, .. } = (unsafe { l.state.peek() })? else {
            return None;
        };
        let [src @ Object::Iter(c)] = iters.as_slice() else {
            return None;
        };
        if !quiet_source(src) {
            return None;
        }
        let one = std::slice::from_ref;
        let values = match func {
            Object::BoundMethod(bm) => {
                let Object::Builtin(b) = &bm.function else {
                    return None;
                };
                if bm.redispatch_descriptor
                    || !matches!(self.leaf_call_kind(b), Some(LeafKind::Fast(f))
                        if f as usize
                            == crate::builtins::dict_getitem_leaf as crate::leaf_builtins::Fast as usize)
                {
                    return None;
                }
                let d = crate::builtins::leaf_dict_of(&bm.receiver)?
                    .try_borrow()
                    .ok()?;
                cursor_rest_values(c, |key: &Object| {
                    let v = d.get(&crate::object::LeafProbe::new(key)?)?;
                    matches!(v, Object::Str(_)).then(|| v.clone())
                })?
            }
            Object::Builtin(b) => {
                let kind = self.leaf_call_kind(b)?;
                cursor_rest_values(c, |x: &Object| {
                    if !plain_value(x) {
                        return None;
                    }
                    match self.leaf_builtin_call(kind, b, one(x)) {
                        Some(Ok(v @ Object::Str(_))) => Some(v),
                        _ => None,
                    }
                })?
            }
            Object::Type(t) if Rc::ptr_eq(t, &crate::builtin_types::builtin_types().str_) => {
                cursor_rest_values(c, |x: &Object| match x {
                    Object::Str(_) => Some(x.clone()),
                    _ if plain_value(x) => match self.leaf_type_call(t, one(x)) {
                        Some(v @ Object::Str(_)) => Some(v),
                        _ => None,
                    },
                    _ => None,
                })?
            }
            _ => return None,
        };
        let joined = join(&values)?;
        // SAFETY: a step that runs no code (the source releases quietly);
        // the view ends here.
        if let Some(cur) = unsafe { c.peek_mut() } {
            match cur {
                PyIterator::Bytes { data, index } => *index = data.len(),
                PyIterator::Tuple { items, index } => *index = items.len(),
                PyIterator::List { items, index, .. } => {
                    // SAFETY: as above.
                    *index = unsafe { items.peek() }.map_or(*index, |v| v.len());
                }
                _ => {}
            }
        }
        exhaust_cursor(src);
        Some(joined)
    }
}

/// `value` of each item a `bytes`, tuple or list cursor has left (a
/// `bytes` item as its `int`), the cursor untouched: `None` when any
/// item's is, or for another cursor.
fn cursor_rest_values(
    c: &Rc<RefCell<PyIterator>>,
    value: impl Fn(&Object) -> Option<Object>,
) -> Option<Vec<Object>> {
    // SAFETY: reads that run no code (`value` runs none); the view ends
    // with this call.
    match unsafe { c.peek() }? {
        PyIterator::Bytes { data, index } => data
            .get(*index..)?
            .iter()
            .map(|&byte| value(&Object::Int(i64::from(byte))))
            .collect(),
        PyIterator::Tuple { items, index } => items.get(*index..)?.iter().map(value).collect(),
        PyIterator::List {
            items,
            index,
            owner: None,
        } => {
            // SAFETY: as above.
            let v = unsafe { items.peek() }?;
            v.get(*index..)?.iter().map(value).collect()
        }
        _ => None,
    }
}

/// Whether `src`, a tee's source, is a plain cursor at its end, which a
/// step past it (made here) finds with no code run.
fn tee_source_ends(src: &Object) -> bool {
    let Object::Iter(c) = src else {
        return false;
    };
    // SAFETY: a read that runs no code; the view ends with the test.
    if !unsafe { c.peek() }.is_some_and(|it| it.plain_at_end()) || !quiet_cursor_items(c) {
        return false;
    }
    exhaust_cursor(src);
    true
}

/// A `tee` branch at the end of the block it reads moved on to the next
/// one: `false`, with nothing done, when letting go of the old block may
/// run code (it holds an item's last reference, and the item is no plain
/// value).
pub(crate) fn tee_moves_on(block: &mut Rc<PyLazyIter>, index: &mut usize) -> bool {
    if Rc::strong_count(block) == 1 {
        // SAFETY: a view that runs no code, ending with this block; only
        // items that die quietly are dropped under it.
        let st = unsafe { block.state.peek_mut() };
        if let Some(LazyIterKind::TeeBlock { items, next, .. }) = st {
            if !items.iter().all(quiet::dies_quietly) {
                return false;
            }
            // (The last branch here: the block itself serves again.)
            if next.0.is_none() {
                items.clear();
                *index = 0;
                return true;
            }
        }
    }
    let Some(next) = tee_next_block(block) else {
        return false;
    };
    *block = next;
    *index = 0;
    true
}

/// The block after `block`, a full one, made if this is the first branch
/// to get there.
pub(crate) fn tee_next_block(block: &Rc<PyLazyIter>) -> Option<Rc<PyLazyIter>> {
    let mut st = block.state.try_borrow_mut().ok()?;
    let LazyIterKind::TeeBlock { source, next, .. } = &mut *st else {
        return None;
    };
    if let Some(next) = &next.0 {
        return Some(next.clone());
    }
    let mut made = PyLazyIter::new(LazyIterKind::TeeBlock {
        source: source.clone(),
        items: Vec::with_capacity(crate::object::TEE_BLOCK),
        next: crate::object::TeeLink(None),
        busy: false,
    });
    made.cls.clone_from(&block.cls);
    let made = Rc::new(made);
    next.0 = Some(made.clone());
    Some(made)
}

/// A source whose sequence another owner keeps (or that holds only
/// scalars) releases quietly.
fn quiet_source(o: &Object) -> bool {
    let Object::Iter(rc) = o else {
        return false;
    };
    Rc::strong_count(rc) > 1 || quiet_cursor_items(rc)
}

/// A cursor whose sequence another owner keeps, or that holds only
/// scalars (or none).
fn quiet_cursor_items(rc: &Rc<RefCell<PyIterator>>) -> bool {
    // SAFETY: reads that run no code, ending with this call.
    match unsafe { rc.peek() } {
        Some(PyIterator::Tuple { items, .. }) => {
            crate::shared_value::ThinArc::strong_count(items) > 1 || items.iter().all(quiet_item)
        }
        Some(PyIterator::List { items, .. }) => {
            Rc::strong_count(items) > 1
                || unsafe { items.peek() }.is_some_and(|v| v.iter().all(quiet_item))
        }
        Some(PyIterator::Range { .. } | PyIterator::Str { .. } | PyIterator::Bytes { .. }) => true,
        _ => false,
    }
}

/// A source's item that dies quietly: a scalar, or a tuple or list of
/// them (the records `starmap` and the unpacking loops walk, the rows of
/// `chain.from_iterable([[1, 2], [3]])`).
fn quiet_item(v: &Object) -> bool {
    match v {
        Object::Tuple(t) => t.iter().all(plain_value),
        // SAFETY: a read that runs no code, ending with the test.
        Object::List(l) => unsafe { l.peek() }.is_some_and(|xs| xs.iter().all(plain_value)),
        v => plain_value(v),
    }
}

/// A tuple's or an unowned list's cursor: the items, and the position.
#[inline(always)]
fn seq_cursor(it: &mut crate::object::PyIterator) -> Option<(&[Object], &mut usize)> {
    use crate::object::PyIterator;
    match it {
        PyIterator::Tuple { items, index } => Some((&items[..], index)),
        PyIterator::List {
            items,
            index,
            owner: None,
        } => {
            // SAFETY: a read that runs no code, ending before anything does.
            let v = unsafe { items.peek() }?;
            Some((&v[..], index))
        }
        _ => None,
    }
}

/// The next items of two distinct plain sequence cursors, both taken; `None`
/// (neither taken) unless both have one.
#[inline]
fn cursor_pair(a: &Object, b: &Object) -> Option<(Object, Object)> {
    let (Object::Iter(ca), Object::Iter(cb)) = (a, b) else {
        return None;
    };
    if Rc::ptr_eq(ca, cb) {
        return None;
    }
    // SAFETY: two distinct cells; nothing below runs code, and the views
    // end with this call.
    let (ia, ib) = unsafe { (ca.peek_mut()?, cb.peek_mut()?) };
    // Two tuple or list cursors (the commonest), indexed directly.
    if let (Some((xs, i)), Some((ys, j))) = (seq_cursor(ia), seq_cursor(ib)) {
        let pair = (xs.get(*i)?.clone(), ys.get(*j)?.clone());
        *i += 1;
        *j += 1;
        return Some(pair);
    }
    let x = ia.pure_peek()?;
    let y = ib.pure_peek()?;
    // (`pure_skip` steps past exactly what `pure_peek` found.)
    ia.pure_skip();
    ib.pure_skip();
    Some((x, y))
}

/// A machine-int `count` and a plain sequence cursor, both stepped: the
/// counter's value and the cursor's item; `None` (neither taken) unless
/// both have one.
#[inline]
fn count_cursor_pair(counter: &Object, cursor: &Object) -> Option<(Object, Object)> {
    let (Object::LazyIter(l), Object::Iter(c)) = (counter, cursor) else {
        return None;
    };
    // SAFETY: two cells of different kinds; nothing below runs code, and
    // the views end with this call.
    let state = unsafe { l.state.peek_mut() }?;
    let LazyIterKind::Count {
        current: Object::Int(cur),
        step: Object::Int(by),
    } = state
    else {
        return None;
    };
    let next = cur.checked_add(*by)?;
    // SAFETY: as above.
    let item = unsafe { c.peek_mut() }?.pure_next()?;
    Some((Object::Int(std::mem::replace(cur, next)), item))
}

/// The next items of an `enumerate` over a plain cursor, `e`, and of
/// another plain cursor, `c`, both taken (`zip(xs, enumerate(ys))`):
/// `None`, neither taken, for other iterators or unless both have one.
fn enumerate_cursor_pair(
    e: &Rc<RefCell<PyIterator>>,
    c: &Rc<RefCell<PyIterator>>,
) -> Option<(Object, Object)> {
    // SAFETY: nothing below runs code; the views are of distinct cells
    // (tested for the two that could be one) and end with this call.
    let PyIterator::Enumerate {
        inner,
        count,
        count_big: None,
    } = (unsafe { e.peek_mut() })?
    else {
        return None;
    };
    if Rc::ptr_eq(inner, c) || Rc::ptr_eq(e, c) {
        return None;
    }
    let next = count.checked_add(1)?;
    let v = cursor_peek(c)?;
    // SAFETY: as above.
    let item = unsafe { inner.peek_mut() }?.pure_next()?;
    cursor_advance(c)?;
    let i = Object::Int(std::mem::replace(count, next));
    Some((Object::new_tuple_array([i, item]), v))
}

/// The next items of a two-source `zip`'s commonest sources, both taken:
/// two plain sequence cursors ([`cursor_pair`]), a machine-int `count`
/// or an `enumerate` beside one (`zip(count(), xs)`, either way round), or
/// two arrays' iterators. `None` (neither taken) otherwise.
#[inline]
fn hot_pair(a: &Object, b: &Object) -> Option<(Object, Object)> {
    if let Some(pair) = cursor_pair(a, b) {
        return Some(pair);
    }
    match (a, b) {
        (Object::Instance(x), Object::Instance(y)) => {
            crate::stdlib::struct_mod::array_iter_pair(x, y)
        }
        (Object::Iter(x), Object::Iter(y)) => match enumerate_cursor_pair(y, x) {
            Some((pair, v)) => Some((v, pair)),
            None => enumerate_cursor_pair(x, y),
        },
        (Object::LazyIter(_), Object::Iter(_)) => count_cursor_pair(a, b),
        (Object::Iter(_), Object::LazyIter(_)) => count_cursor_pair(b, a).map(|(n, x)| (x, n)),
        _ => None,
    }
}

/// The `itertools` state machines that touch no other object (`repeat`,
/// `product`, `permutations`, `combinations`,
/// `combinations_with_replacement`), stepped under one borrow: `None`
/// for any other kind.
pub(crate) fn machine_step(st: &mut LazyIterKind) -> Option<Option<Object>> {
    match st {
        LazyIterKind::Repeat { obj, times } => match times {
            None => Some(Some(obj.clone())),
            Some(t) if *t <= 0 => Some(None),
            Some(t) => {
                *t -= 1;
                Some(Some(obj.clone()))
            }
        },
        LazyIterKind::Product {
            pools,
            indices,
            started,
            stopped,
        } => {
            if *stopped {
                return Some(None);
            }
            if !*started {
                if pools.iter().any(|p| p.is_empty()) {
                    *stopped = true;
                    return Some(None);
                }
                *started = true;
                indices.clear();
                indices.resize(pools.len(), 0);
                return Some(Some(Object::tuple_from_refs(pools.iter().map(|p| &p[0]))));
            }
            let n = pools.len();
            let mut i = n as i64 - 1;
            while i >= 0 {
                let k = i as usize;
                indices[k] += 1;
                if indices[k] < pools[k].len() {
                    break;
                }
                indices[k] = 0;
                i -= 1;
            }
            if i < 0 {
                *stopped = true;
                return Some(None);
            }
            Some(Some(Object::tuple_from_refs(
                pools.iter().zip(indices.iter()).map(|(p, &ix)| &p[ix]),
            )))
        }
        LazyIterKind::Permutations {
            pool,
            r,
            indices,
            cycles,
            started,
            stopped,
        } => {
            if *stopped {
                return Some(None);
            }
            let n = pool.len();
            let r = *r;
            if !*started {
                *started = true;
                return Some(Some(Object::tuple_from_refs(
                    indices[..r].iter().map(|&ix| &pool[ix]),
                )));
            }
            if n == 0 {
                *stopped = true;
                return Some(None);
            }
            let mut i = r as i64 - 1;
            while i >= 0 {
                let k = i as usize;
                cycles[k] -= 1;
                if cycles[k] == 0 {
                    indices[k..].rotate_left(1);
                    cycles[k] = n - k;
                } else {
                    let j = n - cycles[k];
                    indices.swap(k, j);
                    return Some(Some(Object::tuple_from_refs(
                        indices[..r].iter().map(|&ix| &pool[ix]),
                    )));
                }
                i -= 1;
            }
            *stopped = true;
            Some(None)
        }
        LazyIterKind::Combinations {
            pool,
            r,
            indices,
            started,
            stopped,
        } => {
            if *stopped {
                return Some(None);
            }
            let n = pool.len();
            let r = *r;
            if !*started {
                *started = true;
                return Some(Some(Object::tuple_from_refs(
                    indices.iter().map(|&ix| &pool[ix]),
                )));
            }
            let mut i = r as i64 - 1;
            while i >= 0 && indices[i as usize] == i as usize + n - r {
                i -= 1;
            }
            if i < 0 {
                *stopped = true;
                return Some(None);
            }
            let k = i as usize;
            indices[k] += 1;
            for j in k + 1..r {
                indices[j] = indices[j - 1] + 1;
            }
            Some(Some(Object::tuple_from_refs(
                indices.iter().map(|&ix| &pool[ix]),
            )))
        }
        LazyIterKind::Cwr {
            pool,
            r,
            indices,
            started,
            stopped,
        } => {
            if *stopped {
                return Some(None);
            }
            let n = pool.len();
            let r = *r;
            if !*started {
                *started = true;
                return Some(Some(Object::tuple_from_refs(
                    indices.iter().map(|&ix| &pool[ix]),
                )));
            }
            let mut i = r as i64 - 1;
            while i >= 0 && indices[i as usize] == n - 1 {
                i -= 1;
            }
            if i < 0 {
                *stopped = true;
                return Some(None);
            }
            let k = i as usize;
            let v = indices[k] + 1;
            for slot in indices[k..].iter_mut() {
                *slot = v;
            }
            Some(Some(Object::tuple_from_refs(
                indices.iter().map(|&ix| &pool[ix]),
            )))
        }
        _ => None,
    }
}

/// The commonest steps of `chain`, `count` and `cycle`, which step no
/// other adapter: a chain's current source a plain cursor with an item, a
/// counter of machine ints, a cycle replaying the items it saved. `None`,
/// touching nothing, for any other state.
#[inline(always)]
fn hot_flat_step(st: &mut LazyIterKind) -> Option<Object> {
    match st {
        LazyIterKind::Chain {
            active: Some(Object::Iter(c)),
            ..
        } => {
            // SAFETY: a step that runs no code; the view ends with it.
            unsafe { c.peek_mut() }?.pure_next()
        }
        LazyIterKind::Count {
            current: Object::Int(a),
            step: Object::Int(b),
        } => {
            let next = a.checked_add(*b)?;
            Some(Object::Int(std::mem::replace(a, next)))
        }
        LazyIterKind::Cycle {
            source: None,
            saved,
            index,
            ..
        } => {
            // SAFETY: a read that runs no code (a distinct cell).
            let buf = unsafe { saved.peek() }?;
            let i = (*index).min(buf.len().checked_sub(1)?);
            let item = crate::clone_hot(&buf[i]);
            *index = if i + 1 >= buf.len() { 0 } else { i + 1 };
            Some(item)
        }
        _ => None,
    }
}

/// An `islice` source's next item where taking it is a hot step: a plain
/// cursor's, or a `chain`'s, `count`'s or `cycle`'s own (never another
/// `islice`, so the nesting ends here; its cell is distinct, a source
/// being fixed when the `islice` is made).
#[inline(always)]
fn hot_take(source: &Object) -> Option<Object> {
    match source {
        // SAFETY: a step that runs no code; the view ends with it.
        Object::Iter(c) => unsafe { c.peek_mut() }?.pure_next(),
        // SAFETY: as above.
        Object::LazyIter(inner) => hot_flat_step(unsafe { inner.state.peek_mut() }?),
        _ => None,
    }
}

/// [`lazy_hot_next`]'s step on an adapter's state, in line (for the frame
/// JIT's `FOR_ITER` helper, which has no other use for a frame).
#[inline(always)]
pub(crate) fn lazy_hot_step_in_line(st: &mut LazyIterKind) -> Option<Object> {
    let LazyIterKind::Islice {
        source,
        next_idx,
        pos,
        stop,
        step,
        done: false,
    } = st
    else {
        return hot_flat_step(st);
    };
    // `islice_next`'s order: the skipped items first (each one something
    // its sequence still holds, or an int: dropping it runs nothing), then
    // the stop bound. A source that runs out, or stops stepping this way,
    // midway leaves the count where the general step picks it up.
    while *pos < *next_idx {
        hot_take(source)?;
        *pos += 1;
    }
    if stop.is_some_and(|s| *pos >= s) {
        return None;
    }
    let item = hot_take(source)?;
    *pos += 1;
    let next = next_idx.saturating_add(*step);
    *next_idx = match *stop {
        Some(s) if next > s => s,
        _ => next,
    };
    Some(item)
}

/// `list(islice(src, ..., stop))` over a source whose steps run no code (a
/// plain cursor, `count`, `cycle`, `chain`): every item up to the stop
/// taken as [`lazy_hot_step_in_line`] takes them, in one view, then the
/// end the general step reaches there (the adapter done, its source let
/// go, as CPython's `islice_next` clears it). `false` once a step needs
/// the general loop, the items taken so far in `out` and the state as
/// those steps left it.
fn islice_drain(l: &PyLazyIter, out: &mut Vec<Object>) -> bool {
    let source = {
        // SAFETY: nothing below runs code; the view ends with this block.
        let Some(st) = (unsafe { l.state.peek_mut() }) else {
            return false;
        };
        // (Room for the items the bound leaves, up to a cap: the source
        // may end sooner.)
        if let LazyIterKind::Islice {
            next_idx,
            stop: Some(stop),
            step,
            done: false,
            ..
        } = st
        {
            let left = stop.saturating_sub(*next_idx).div_ceil((*step).max(1));
            out.reserve(left.min(1024) as usize);
        }
        loop {
            let LazyIterKind::Islice {
                pos,
                next_idx,
                stop: Some(stop),
                done: false,
                ..
            } = st
            else {
                return false;
            };
            // (The general step's end: nothing left to skip, and the stop
            // reached.)
            if *pos >= *next_idx && *pos >= *stop {
                break;
            }
            if let Some(v) = lazy_hot_step_in_line(st) {
                out.push(v);
                continue;
            }
            // (The source at its end first: the end too, where letting
            // its sequence go runs nothing.)
            let LazyIterKind::Islice { source, .. } = st else {
                return false;
            };
            if cursor_end_quietly(source).is_none() {
                return false;
            }
            break;
        }
        let LazyIterKind::Islice { source, done, .. } = st else {
            return false;
        };
        *done = true;
        std::mem::replace(source, Object::None)
    };
    // (Released once the view has ended.)
    drop(source);
    true
}

/// The sort keys `key=d.__getitem__` (`get` false) or `key=d.get` gives
/// `items` over the exact dict `d`: each item's value, found by the native
/// probe under one view of the table (a `get` miss no stored key could
/// equal is `None`). `None` for an item whose lookup could run code, or a
/// `__getitem__` miss (its `KeyError` is the full call's).
fn dict_value_keys(d: &Rc<RefCell<DictData>>, items: &[Object], get: bool) -> Option<Vec<Object>> {
    if crate::trace::any_watchers_active() {
        return None;
    }
    // SAFETY: nothing below runs code (the probes compare natively, and a
    // decline drops only clones the table also holds); the view ends with
    // this call.
    let m = unsafe { d.peek() }?;
    let mut keys = Vec::with_capacity(items.len());
    for item in items {
        let probe = crate::object::LeafProbe::new(item)?;
        match m.get(&probe) {
            Some(v) => keys.push(crate::clone_hot(v)),
            None if get && probe.miss_is_exact() => keys.push(Object::None),
            None => return None,
        }
    }
    Some(keys)
}

/// [`lazy_hot_step_in_line`], out of line.
#[inline(never)]
fn lazy_hot_step(st: &mut LazyIterKind) -> Option<Object> {
    lazy_hot_step_in_line(st)
}

/// The commonest steps of `islice`, `chain`, `count` and `cycle` that run
/// no code, ahead of [`Interpreter::lazy_core_next`]'s dispatch (which
/// takes every step this declines, the ends among them): an `islice`
/// over a plain cursor or one of the other three, its skipped items
/// included, and [`hot_flat_step`]'s. Any other adapter costs a tag
/// test.
#[inline]
pub(crate) fn lazy_hot_next(l: &PyLazyIter) -> Option<Object> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let st = unsafe { l.state.peek_mut() }?;
    if !matches!(
        st,
        LazyIterKind::Islice { .. }
            | LazyIterKind::Chain { .. }
            | LazyIterKind::Count { .. }
            | LazyIterKind::Cycle { .. }
    ) {
        return None;
    }
    lazy_hot_step(st)
}

/// The next item of a native iterator source when taking it runs no
/// code and releases nothing (see [`PyIterator::pure_ready`]).
fn ready_next(it: &Object) -> Option<Object> {
    // A plain sequence cursor (`chain(xs, ys)`'s, `islice(xs, n)`'s), in
    // one view.
    if let Object::Iter(c) = it {
        // SAFETY: a step that runs no code; the view ends with this call.
        let cur = unsafe { c.peek_mut() }?;
        if let Some(v) = cur.pure_peek() {
            cur.pure_skip();
            return Some(v);
        }
    }
    if !src_ready(it, false) {
        return None;
    }
    src_step(it)
}

/// Whether `l` is an `islice` or a one-source `map` over an adapter that
/// the steps which run no code don't step for it (see
/// `Interpreter::lazy_layer_step`): any but the plain state machines and
/// `groupby`'s groups.
#[inline(always)]
pub(crate) fn lazy_layered(l: &PyLazyIter) -> bool {
    // SAFETY (both views): reads that run no code, ending with the test.
    let src = match unsafe { l.state.peek() } {
        Some(LazyIterKind::Islice { source, .. }) => source,
        Some(LazyIterKind::Map {
            iters,
            strict: false,
            ..
        }) => match iters.as_slice() {
            [src] => src,
            _ => return false,
        },
        _ => return false,
    };
    let Object::LazyIter(inner) = src else {
        return false;
    };
    let map = matches!(unsafe { l.state.peek() }, Some(LazyIterKind::Map { .. }));
    match unsafe { inner.state.peek() } {
        Some(LazyIterKind::Grouper { .. }) | None => false,
        Some(
            LazyIterKind::Islice { .. }
            | LazyIterKind::Chain { .. }
            | LazyIterKind::Count { .. }
            | LazyIterKind::Cycle { .. },
        ) => map,
        Some(_) => true,
    }
}

/// Whether `l` is a `zip`, `map`, `filter` or `enumerate` with a generator
/// among its sources, whose steps always run code (so its pure step,
/// [`Interpreter::lazy_core_next`], never takes one).
pub(crate) fn lazy_has_generator_source(l: &PyLazyIter) -> bool {
    let is_gen = |o: &Object| matches!(o, Object::Generator(_));
    // SAFETY: a read that runs no code, ending with the match.
    match unsafe { l.state.peek() } {
        Some(LazyIterKind::Zip { iters, .. } | LazyIterKind::Map { iters, .. }) => {
            iters.iter().any(is_gen)
        }
        Some(LazyIterKind::Filter { source, .. } | LazyIterKind::Enumerate { source, .. }) => {
            is_gen(source)
        }
        _ => false,
    }
}

/// Whether [`grouper_drain`] would take the group `l` whole: its groupby
/// has no key function and steps a plain list or tuple cursor whose items
/// up to the group's end (the current value's key and the next group's
/// first item among them) are exact `int`s, or exact `str`s, as the
/// group's key is, so each compares natively.
fn grouper_drains_whole(l: &Rc<PyLazyIter>) -> bool {
    // SAFETY: reads that run no code; the views end with this call.
    let Some(LazyIterKind::Grouper { parent, tgtkey }) = (unsafe { l.state.peek() }) else {
        return false;
    };
    let plain: fn(&Object) -> bool = match tgtkey {
        Object::Int(_) => |o| matches!(o, Object::Int(_)),
        Object::Str(_) => |o| matches!(o, Object::Str(_)),
        _ => return false,
    };
    let Some(LazyIterKind::GroupBy {
        source: source @ Object::Iter(c),
        keyfunc: Object::None,
        currkey,
        currgrouper,
        ..
    }) = (unsafe { parent.state.peek() })
    else {
        return false;
    };
    if !currgrouper
        .as_ref()
        .is_some_and(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(l)))
        || currkey.as_ref().is_some_and(|k| !plain(k))
    {
        return false;
    }
    // (Only the group's own items and the next one are read, so a long
    // source's many groups each cost their own length.)
    let reaches_end = {
        // SAFETY: as above.
        let Some(cur) = (unsafe { c.peek_mut() }) else {
            return false;
        };
        // (A string's cursor: its characters, each a plain `str`, compared
        // with the group's key as text.)
        if let PyIterator::Str { s, index } = cur {
            let (Object::Str(key), Some(rest)) = (tgtkey, s.get(*index..)) else {
                return false;
            };
            let key: &str = key;
            let ends = rest
                .chars()
                .all(|ch| key.len() == ch.len_utf8() && key.starts_with(ch));
            return !ends || quiet_source(source);
        }
        let Some((xs, i)) = seq_cursor(cur) else {
            return false;
        };
        let Some(rest) = xs.get(*i..) else {
            return false;
        };
        let mut ends = true;
        for x in rest {
            if !plain(x) {
                return false;
            }
            if native_key_eq(tgtkey, x) != Some(true) {
                ends = false;
                break;
            }
        }
        ends
    };
    // (A group that reaches the source's end lets the sequence go there,
    // which must run nothing: see `cursor_end_quietly`.)
    !reaches_end || quiet_source(source)
}

/// `list(g)` of a `groupby` group `l` whose groupby has no key function
/// and steps a plain list or tuple cursor: the group's items in one loop,
/// as `_grouper_next` takes them one at a time (the next group's first
/// item left as the groupby's current value and key). `false` once a step
/// needs the general loop (the source's end, a key that compares only by
/// running code), the items taken so far in `out` and the state as those
/// steps left it.
fn grouper_drain(l: &Rc<PyLazyIter>, out: &mut Vec<Object>) -> bool {
    // SAFETY: nothing below runs code (keys compare natively, and the
    // values released are held in `out`); each view ends before return.
    let Some(LazyIterKind::Grouper { parent, tgtkey }) = (unsafe { l.state.peek() }) else {
        return false;
    };
    let (parent, tgtkey) = (parent.clone(), tgtkey.clone());
    // SAFETY: as above (the parent's distinct cell).
    let Some(LazyIterKind::GroupBy {
        source,
        keyfunc: Object::None,
        currkey,
        currvalue,
        currgrouper,
        ..
    }) = (unsafe { parent.state.peek_mut() })
    else {
        return false;
    };
    let Object::Iter(c) = &*source else {
        return false;
    };
    if !currgrouper
        .as_ref()
        .is_some_and(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(l)))
    {
        return false;
    }
    loop {
        if currvalue.is_none() {
            let Some(v) = cursor_peek(c) else {
                // The source's end ends the group too, leaving the state
                // as the general step does (see `groupby_step_pure`).
                return cursor_end_quietly(source).is_some();
            };
            if cursor_advance(c).is_none() {
                return false;
            }
            let old = (currkey.replace(v.clone()), currvalue.replace(v));
            drop(old);
        }
        let Some(curr) = currkey.as_ref() else {
            return false;
        };
        match native_key_eq(&tgtkey, curr) {
            Some(true) => {
                let v = currvalue.take().expect("a current value");
                let old = currkey.take();
                drop(old);
                out.push(v);
            }
            // The group's end: the next group's first item stays current.
            Some(false) => return true,
            None => return false,
        }
    }
}

/// `list(g)` of a `groupby` group `l` whose key reads one part of each
/// item (`itemgetter(0)`, `attrgetter("x")`, `lambda t: t[0]`, or no key
/// function) over a plain list or tuple cursor: the rest of the group
/// scanned first, each key read and compared natively, then taken at once,
/// the next group's first item left as the groupby's current value and
/// key, as `_grouper_next` leaves them one step at a time. `None`, nothing
/// touched, when any step can't be taken so (a key read that needs the
/// full call, a key that compares only by running code, an end whose
/// release could run code).
fn grouper_drain_parts(l: &Rc<PyLazyIter>) -> Option<Vec<Object>> {
    // SAFETY: nothing below runs code (keys are read and compared
    // natively, and what's released is held elsewhere); each view ends
    // before return.
    let Some(LazyIterKind::Grouper { parent, tgtkey }) = (unsafe { l.state.peek() }) else {
        return None;
    };
    let (parent, tgtkey) = (parent.clone(), tgtkey.clone());
    // SAFETY: as above (the parent's distinct cell).
    let Some(LazyIterKind::GroupBy {
        source,
        keyfunc,
        currkey,
        currvalue,
        currgrouper,
        ..
    }) = (unsafe { parent.state.peek_mut() })
    else {
        return None;
    };
    let Object::Iter(c) = &*source else {
        return None;
    };
    if !currgrouper
        .as_ref()
        .is_some_and(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(l)))
    {
        return None;
    }
    let shape = match &*keyfunc {
        Object::None => None,
        Object::Instance(i) => Some(Interpreter::getter_part(i)?),
        Object::Function(f) => Some(crate::lambda_part(f)?),
        _ => return None,
    };
    // The value a step left current: the group's, or the next one's (the
    // group already over).
    let held = match (&*currvalue, &*currkey) {
        (Some(v), Some(k)) => {
            if !native_key_eq(&tgtkey, k)? {
                return Some(Vec::new());
            }
            Some(crate::clone_hot(v))
        }
        (None, _) => None,
        (Some(_), None) => return None,
    };
    let quiet_end = quiet_source(source);
    // SAFETY: as above (the cursor's distinct cell).
    let cur = unsafe { c.peek_mut() }?;
    let (xs, i) = seq_cursor(cur)?;
    let rest = xs.get(*i..)?;
    let mut out = Vec::with_capacity(rest.len().min(16) + 1);
    out.extend(held);
    let mut next = None;
    for (n, x) in rest.iter().enumerate() {
        let key = match &shape {
            None => crate::clone_hot(x),
            Some(s) => crate::part_value(s, x)?,
        };
        if native_key_eq(&tgtkey, &key)? {
            out.push(crate::clone_hot(x));
        } else {
            next = Some((crate::clone_hot(x), key, n + 1));
            break;
        }
    }
    // (The source's end lets the cursor go, as the general step's end
    // does, which must run nothing.)
    if next.is_none() && !quiet_end {
        return None;
    }
    // Committed: the cursor past what was read, the held value and its key
    // taken, the next group's first item made current.
    *i += next.as_ref().map_or(rest.len(), |&(_, _, n)| n);
    let old = if currvalue.is_some() {
        (currvalue.take(), currkey.take())
    } else {
        (None, None)
    };
    match next {
        Some((v, k, _)) => {
            *currvalue = Some(v);
            *currkey = Some(k);
        }
        None => exhaust_cursor(source),
    }
    drop(old);
    Some(out)
}

/// `zip`'s items over sources that are all list or tuple iterators, or
/// iterators of dicts, dict views and sets unchanged since they were made
/// (not `strict`, nothing held back), drained in one pass: as many tuples
/// as the shortest has items left, then the end step CPython's takes, one
/// more item from each source before the first exhausted one (dropped,
/// as it drops them) and that one stepped to its end. Cloning items runs
/// no code. `false`, touching nothing, for any other `zip`.
fn zip_seq_bulk(l: &PyLazyIter, out: &mut Vec<Object>, lists: bool) -> bool {
    // The widest `zip` whose bookkeeping stays off the heap (a transpose,
    // `zip(*rows)`, has a source a row).
    const WIDTH: usize = 8;
    // SAFETY: nothing runs code until the end step, which steps clones of
    // the cells after every view below has ended.
    let Some(LazyIterKind::Zip {
        iters,
        strict,
        held,
        ..
    }) = (unsafe { l.state.peek() })
    else {
        return false;
    };
    let strict = *strict;
    let width = iters.len();
    if !held.is_empty() || width < 2 {
        return false;
    }
    if width <= WIDTH {
        let mut cells: [Option<Rc<RefCell<PyIterator>>>; WIDTH] = Default::default();
        let mut left = [0usize; WIDTH];
        let mut bases = [std::ptr::null::<Object>(); WIDTH];
        zip_rows_bulk(
            iters,
            &mut cells[..width],
            &mut left[..width],
            &mut bases[..width],
            out,
            strict,
            lists,
        )
    } else {
        let mut cells: Vec<Option<Rc<RefCell<PyIterator>>>> = vec![None; width];
        let mut left = vec![0usize; width];
        let mut bases = vec![std::ptr::null::<Object>(); width];
        zip_rows_bulk(iters, &mut cells, &mut left, &mut bases, out, strict, lists)
    }
}

/// What one of a `zip`'s sources has left, read in place (see
/// [`zip_rows_bulk`]).
#[derive(Clone, Copy)]
enum ZipSrc<'a> {
    Seq(&'a [Object]),
    Table(crate::object::TableView<'a>),
}

/// [`zip_seq_bulk`] over its sources `iters`, with a slot a source in
/// each of the other slices for its bookkeeping. A `strict` zip's sources
/// must all have as many items left (else its end raises, the general
/// step's), and its end step tries every source, as CPython's does.
fn zip_rows_bulk(
    iters: &[Object],
    cells: &mut [Option<Rc<RefCell<PyIterator>>>],
    left: &mut [usize],
    bases: &mut [*const Object],
    out: &mut Vec<Object>,
    strict: bool,
    lists: bool,
) -> bool {
    let width = iters.len();
    // How many items each source has left, the rows that makes, and where
    // a list's or tuple's next item lies.
    let mut n = usize::MAX;
    let mut tables = false;
    // (A cursor something else holds may be another source too.)
    let mut shared = false;
    for (k, src) in iters.iter().enumerate() {
        let Object::Iter(c) = src else {
            return false;
        };
        shared |= Rc::strong_count(c) != 1;
        // SAFETY: a read that runs no code (see `zip_seq_bulk`).
        left[k] = match unsafe { c.peek() } {
            Some(PyIterator::List { items, index, .. }) => match unsafe { items.peek() } {
                Some(v) => {
                    let at = (*index).min(v.len());
                    // SAFETY: within the list, or one past its end.
                    bases[k] = unsafe { v.as_ptr().add(at) };
                    v.len() - at
                }
                None => return false,
            },
            Some(PyIterator::Tuple { items, index }) => {
                let at = (*index).min(items.len());
                // SAFETY: as above.
                bases[k] = unsafe { items.as_ptr().add(at) };
                items.len() - at
            }
            // (A range's or `str`'s cursor: its items made up front, with
            // the tables' copies, `zip(range(n), xs)`.)
            Some(cur @ PyIterator::Range { .. }) => {
                tables = true;
                match cur.remaining() {
                    Some(m) => m,
                    None => return false,
                }
            }
            Some(PyIterator::Str { s, index }) => {
                tables = true;
                s.get((*index).min(s.len())..)
                    .map_or(0, |t| t.chars().count())
            }
            // (A dict's, view's or set's cursor over an unchanged table:
            // `zip(d, e)`, `zip(d.values(), d)`.)
            Some(other) => match other.table_left() {
                Some(m) => {
                    tables = true;
                    m
                }
                None => return false,
            },
            None => return false,
        };
        n = n.min(left[k]);
    }
    if strict && left[..width].iter().any(|&m| m != n) {
        return false;
    }
    // (A source given twice steps twice a row: the general steps'.)
    if shared
        && !(if width <= 8 {
            iters.iter().enumerate().all(|(k, a)| {
                !iters[..k].iter().any(
                    |b| matches!((a, b), (Object::Iter(a), Object::Iter(b)) if Rc::ptr_eq(a, b)),
                )
            })
        } else {
            srcs_distinct(iters)
        })
    {
        return false;
    }
    for (cell, src) in cells.iter_mut().zip(iters) {
        if let Object::Iter(c) = src {
            *cell = Some(c.clone());
        }
    }
    out.reserve(n);
    if tables {
        zip_table_rows(iters, n, out, lists);
    } else {
        let bases = &*bases;
        for row in 0..n {
            // SAFETY: `row` is below every source's count of items left,
            // and nothing has run since they were read.
            let item = |k: usize| crate::clone_hot(unsafe { &*bases[k].add(row) });
            if lists {
                out.push(zip_list_row((0..width).map(item)));
                continue;
            }
            out.push(match width {
                2 => Object::new_tuple_array([item(0), item(1)]),
                3 => Object::new_tuple_array([item(0), item(1), item(2)]),
                // (Straight into the tuple's own allocation.)
                _ => Object::Tuple(crate::object::TupleStorage::from_exact_iter(
                    (0..width).map(item),
                )),
            });
        }
    }
    // The end step: each source before the first exhausted one gives one
    // more item, which the step drops.
    for c in cells.iter().flatten() {
        // SAFETY: the views above have ended; this runs no code.
        match unsafe { c.peek_mut() } {
            Some(PyIterator::List { index, .. } | PyIterator::Tuple { index, .. }) => *index += n,
            Some(cur @ (PyIterator::Range { .. } | PyIterator::Str { .. })) => {
                for _ in 0..n {
                    cur.pure_skip();
                }
            }
            Some(other) => other.table_rest_skip(n),
            None => unreachable!("checked above"),
        }
    }
    let mut dropped = Vec::new();
    for (k, c) in cells.iter().flatten().enumerate() {
        let ends = left[k] <= n;
        let mut cur = c.borrow_mut();
        // (A dict cursor's end where it lets go of nothing that runs code:
        // found without the watch its checked step would make.)
        let last = if ends && dict_cursor_end(&mut cur) {
            None
        } else {
            cur.next_value()
        };
        drop(cur);
        if ends {
            debug_assert!(last.is_none());
            // (A strict zip's end finds every source at its end.)
            if !strict {
                break;
            }
            continue;
        }
        dropped.extend(last);
    }
    drop(dropped);
    true
}

/// A `zip` row made a list (see [`zip_collect_as`]), tracked as a list
/// display's is.
fn zip_list_row(items: impl Iterator<Item = Object>) -> Object {
    let obj = Object::new_list(items.collect());
    crate::gc_trace::track(&obj);
    obj
}

/// [`zip_rows_bulk`]'s `n` rows where a source is a table's cursor: each
/// source's items from its position read in place, a table cursor's from
/// the table's own entries, or (a reversed one, a table with removed
/// entries in its list) the rows' worth copied out first. Reading either
/// runs no code; the caller has checked every source.
fn zip_table_rows(iters: &[Object], n: usize, out: &mut Vec<Object>, lists: bool) {
    let width = iters.len();
    fn cursor(src: &Object) -> Option<&PyIterator> {
        match src {
            // SAFETY: a read that runs no code (see `zip_seq_bulk`).
            Object::Iter(c) => unsafe { c.peek() },
            _ => None,
        }
    }
    let owned: Vec<Option<Vec<Object>>> = iters
        .iter()
        .map(|src| match cursor(src) {
            Some(PyIterator::List { .. } | PyIterator::Tuple { .. }) => None,
            Some(&PyIterator::Range {
                current,
                stop,
                step,
            }) => {
                let mut cur = PyIterator::Range {
                    current,
                    stop,
                    step,
                };
                Some((0..n).map_while(|_| cur.pure_next()).collect())
            }
            Some(PyIterator::Str { s, index }) => {
                let mut at = *index;
                Some(
                    (0..n)
                        .map_while(|_| crate::object::str_cursor_step(s, &mut at))
                        .collect(),
                )
            }
            Some(other) if other.table_view().is_some() => None,
            Some(other) => other.table_rest_upto(n),
            None => None,
        })
        .collect();
    let views: Vec<ZipSrc<'_>> = iters
        .iter()
        .zip(&owned)
        .map(|(src, owned)| match (owned, cursor(src)) {
            (Some(rest), _) => ZipSrc::Seq(rest),
            (None, Some(PyIterator::List { items, index, .. })) => {
                // SAFETY: as above.
                let v = unsafe { items.peek() }.map_or(&[][..], |v| v.as_slice());
                ZipSrc::Seq(&v[(*index).min(v.len())..])
            }
            (None, Some(PyIterator::Tuple { items, index })) => {
                ZipSrc::Seq(&items[(*index).min(items.len())..])
            }
            (None, Some(other)) => other.table_view().map_or(ZipSrc::Seq(&[]), ZipSrc::Table),
            (None, None) => ZipSrc::Seq(&[]),
        })
        .collect();
    for row in 0..n {
        let item = |k: usize| match &views[k] {
            ZipSrc::Seq(xs) => xs[row].clone(),
            ZipSrc::Table(view) => view.get(row),
        };
        if lists {
            out.push(zip_list_row((0..width).map(item)));
            continue;
        }
        out.push(match width {
            2 => Object::new_tuple_array([item(0), item(1)]),
            3 => Object::new_tuple_array([item(0), item(1), item(2)]),
            // (Straight into the tuple's own allocation.)
            _ => Object::Tuple(crate::object::TupleStorage::from_exact_iter(
                (0..width).map(item),
            )),
        });
    }
}

/// One step of an `itertools` adapter that runs no code and releases
/// nothing (the core loop's `FOR_ITER`, and the interpreter's fast path
/// ahead of the general one): `None` when the step needs the general
/// path, nothing having been consumed. Exhaustion of a source is left to
/// that path, which releases it.
/// [`Interpreter::seq_drain`] of an `itertools.chain` whose iterables are
/// lists and tuples, read from a list or tuple of them (`chain(xs, ys)`,
/// `chain.from_iterable([xs, ys])`): every remaining item is copied into
/// `out` at once, and the chain is exhausted (`true`). A chain reaching any
/// other iterable stops before it (`false`), the items copied so far
/// consumed, for the step-by-step drain to go on from. No Python code runs.
fn chain_drain(l: &PyLazyIter, out: &mut Vec<Object>) -> bool {
    // The items of a plain sequence (a list's, a tuple's) from `from`.
    fn copy_from(v: &Object, from: usize, out: &mut Vec<Object>) -> Option<()> {
        match v {
            Object::List(items) => {
                let items = items.try_borrow().ok()?;
                out.extend_from_slice(items.get(from..).unwrap_or(&[]));
            }
            Object::Tuple(items) => out.extend_from_slice(items.get(from..).unwrap_or(&[])),
            // A `str`'s characters (`chain(xs, "ab")`), from the start.
            Object::Str(t) if from == 0 => out.append(&mut Object::str_chars(t)),
            // A `range` of machine ints (`chain(range(a), range(b))`).
            Object::Range(r) if from == 0 && r.big.is_none() => {
                let (start, stop, step) = (
                    i64::try_from(r.start).ok()?,
                    i64::try_from(r.stop).ok()?,
                    i64::try_from(r.step).ok()?,
                );
                range_ints(start, stop, step, out)?;
            }
            // A dict's keys, a set's items or a view's (`chain(d, e)`,
            // `chain(d.values(), other)`), from the start.
            Object::Dict(_) | Object::Set(_) | Object::FrozenSet(_) | Object::DictView(_)
                if from == 0 =>
            {
                out.extend(plain_contents(v)?);
            }
            // A deque's, an array's or a buffer's, from the start.
            Object::Instance(_) | Object::Bytes(_) | Object::ByteArray(_) if from == 0 => {
                out.append(&mut source_items(v)?);
            }
            // An iterator's items (`chain(reversed(xs), iter(ys))`). Where
            // one declines, the rest are the chain's next step's.
            Object::Iter(c) => {
                while let Some(v) = quiet::cursor_step(c)? {
                    out.push(v);
                }
            }
            _ => return None,
        }
        Some(())
    }
    // `start` to `stop` by `step` (non-zero), at most a million of them.
    fn range_ints(start: i64, stop: i64, step: i64, out: &mut Vec<Object>) -> Option<()> {
        let n = if step > 0 && start < stop {
            (i128::from(stop) - i128::from(start) + i128::from(step) - 1) / i128::from(step)
        } else if step < 0 && start > stop {
            (i128::from(start) - i128::from(stop) - i128::from(step) - 1) / -i128::from(step)
        } else {
            0
        };
        if n > 1 << 20 {
            return None;
        }
        out.reserve(n as usize);
        let mut v = start;
        for _ in 0..n {
            out.push(Object::Int(v));
            v = v.wrapping_add(step);
        }
        Some(())
    }
    // SAFETY: nothing below runs code; the view ends with this call.
    let Some(LazyIterKind::Chain { source, active }) = (unsafe { l.state.peek_mut() }) else {
        return false;
    };
    // The iterable in progress, a list or tuple cursor, runs out first.
    if let Some(Object::Iter(c)) = &*active {
        let Ok(mut c) = c.try_borrow_mut() else {
            return false;
        };
        match &mut *c {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                {
                    let Ok(v) = items.try_borrow() else {
                        return false;
                    };
                    out.extend_from_slice(v.get(*index..).unwrap_or(&[]));
                }
                // Exhausted: detached from the list, as its own last step
                // leaves it (see `PyIterator::next_value`).
                let old = std::mem::replace(items, crate::object::detached_store());
                *index = 0;
                drop(old);
            }
            PyIterator::Tuple { items, index } => {
                out.extend_from_slice(items.get(*index..).unwrap_or(&[]));
                *index = items.len();
            }
            PyIterator::Range {
                current,
                stop,
                step,
            } => {
                if range_ints(*current, *stop, *step, out).is_none() {
                    return false;
                }
                *current = *stop;
            }
            _ => {
                drop(c);
                let Some(Object::Iter(c)) = &*active else {
                    return false;
                };
                loop {
                    match quiet::cursor_step(c) {
                        Some(Some(v)) => out.push(v),
                        Some(None) => break,
                        None => return false,
                    }
                }
                // (What it lets go of below.)
                if !active.as_ref().is_some_and(quiet::drops_quietly) {
                    return false;
                }
            }
        }
    } else if active.is_some() {
        return false;
    }
    let old_active = active.take();
    // Then the iterables still to come, each a list or tuple.
    let done = match source.as_ref() {
        None => true,
        Some(Object::Iter(c)) => {
            let Ok(mut c) = c.try_borrow_mut() else {
                *active = old_active;
                return false;
            };
            match &mut *c {
                PyIterator::List { items, index, .. } => match items.try_borrow() {
                    Ok(items) => loop {
                        match items.get(*index) {
                            Some(v) if copy_from(v, 0, out).is_some() => *index += 1,
                            Some(_) => break false,
                            None => break true,
                        }
                    },
                    Err(_) => false,
                },
                PyIterator::Tuple { items, index } => loop {
                    match items.get(*index) {
                        Some(v) if copy_from(v, 0, out).is_some() => *index += 1,
                        Some(_) => break false,
                        None => break true,
                    }
                },
                _ => false,
            }
        }
        Some(_) => false,
    };
    if done {
        // Exhausted, as the step's own end leaves it.
        let old_source = source.take();
        drop((old_source, old_active));
    } else {
        drop(old_active);
    }
    done
}

pub(crate) fn itertools_pure_next(l: &PyLazyIter) -> Option<Option<Object>> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let st = unsafe { l.state.peek_mut() }?;
    if matches!(
        st,
        LazyIterKind::Repeat { .. }
            | LazyIterKind::Product { .. }
            | LazyIterKind::Permutations { .. }
            | LazyIterKind::Combinations { .. }
            | LazyIterKind::Cwr { .. }
    ) {
        return machine_step(st);
    }
    match st {
        LazyIterKind::Chain { source, active } => chain_pure_next(source, active).map(Some),
        // `next(filter(None, xs))`: the next item of a plain sequence
        // cursor whose truth is plain data, the false ones skipped in
        // place (a step went through the general call, some 1,300
        // instructions against CPython's 330). Its end, and an item whose
        // truth could run code, take the general step.
        LazyIterKind::Filter { func, source } => {
            let plain = match &*func {
                Object::None => true,
                Object::Type(t) => Rc::ptr_eq(t, &builtin_types().bool_),
                _ => false,
            };
            let (true, Object::Iter(c)) = (plain, &*source) else {
                return None;
            };
            // SAFETY: a view that runs no code (the items skipped are
            // the sequence's, which holds them still) and ends here.
            let (xs, i) = (unsafe { c.peek_mut() }).and_then(seq_cursor)?;
            while let Some(v) = xs.get(*i) {
                let keep = item_truth(v)?;
                *i += 1;
                if keep {
                    return Some(Some(crate::clone_hot(v)));
                }
            }
            None
        }
        // `compress` over two distinct plain sequence cursors: the data
        // items whose selector is a plain bool, int or `None`, skipped or
        // taken in place (a dropped item is the sequence's too). Either
        // source's end, and any other selector, take the general step.
        LazyIterKind::Compress { data, selectors } => {
            let (Object::Iter(dc), Object::Iter(sc)) = (&*data, &*selectors) else {
                return None;
            };
            if Rc::ptr_eq(dc, sc) {
                return None;
            }
            // Two list or tuple cursors, read in place under one view each.
            {
                // SAFETY: two distinct cells; nothing below runs code, and
                // the views end with this block.
                let (id, is) = unsafe { (dc.peek_mut()?, sc.peek_mut()?) };
                if let (Some((ds, i)), Some((ss, j))) = (seq_cursor(id), seq_cursor(is)) {
                    // (Either end, below.)
                    while let (Some(d), Some(s)) = (ds.get(*i), ss.get(*j)) {
                        let keep = match s {
                            Object::Bool(b) => *b,
                            Object::Int(n) => *n != 0,
                            Object::None => false,
                            _ => return None,
                        };
                        *i += 1;
                        *j += 1;
                        if keep {
                            return Some(Some(crate::clone_hot(d)));
                        }
                    }
                }
            }
            loop {
                // (The data's end ends it, as does the selectors' once the
                // data's item is taken; each where letting the cursor go
                // runs no code.)
                let Some(d) = cursor_peek(dc) else {
                    return cursor_end_quietly(data);
                };
                let Some(s) = cursor_peek(sc) else {
                    // SAFETY: a read that runs no code.
                    if !(unsafe { sc.peek() }.is_some_and(|it| it.plain_at_end())
                        && quiet_source(selectors))
                    {
                        return None;
                    }
                    cursor_advance(dc)?;
                    drop(d);
                    exhaust_cursor(selectors);
                    return Some(None);
                };
                let keep = match s {
                    Object::Bool(b) => b,
                    Object::Int(i) => i != 0,
                    Object::None => false,
                    _ => return None,
                };
                cursor_advance(dc)?;
                cursor_advance(sc)?;
                if keep {
                    return Some(Some(d));
                }
            }
        }
        // A tee branch: the shared block's next item, or one pulled from
        // a source whose step runs no code (its end, and any other
        // source, take the general step).
        LazyIterKind::TeeBranch { block, index } => {
            if *index == crate::object::TEE_BLOCK && !tee_moves_on(block, index) {
                return None;
            }
            // SAFETY: as above (distinct cells).
            let LazyIterKind::TeeBlock {
                source,
                items,
                busy: false,
                ..
            } = unsafe { block.state.peek_mut() }?
            else {
                return None;
            };
            let item = match items.get(*index) {
                Some(v) => v.clone(),
                None => match ready_next(source) {
                    Some(v) => {
                        items.push(v.clone());
                        v
                    }
                    None if tee_source_ends(source) => return Some(None),
                    None => return None,
                },
            };
            *index += 1;
            Some(Some(item))
        }
        LazyIterKind::Count { current, step } => {
            let (Object::Int(a), Object::Int(b)) = (&*current, &*step) else {
                return None;
            };
            let next = a.checked_add(*b)?;
            Some(Some(std::mem::replace(current, Object::Int(next))))
        }
        LazyIterKind::Islice {
            source,
            next_idx,
            pos,
            stop,
            step,
            done: false,
        } => {
            // The next item is the source's next one (no elements to
            // skip) and within the stop bound.
            if *pos != *next_idx || stop.is_some_and(|s| *pos >= s) {
                return None;
            }
            let item = ready_next(source)?;
            *pos += 1;
            *next_idx = next_idx.saturating_add(*step);
            if let Some(s) = *stop {
                if *next_idx > s {
                    *next_idx = s;
                }
            }
            Some(Some(item))
        }
        LazyIterKind::Cycle {
            source,
            saved,
            index,
            firstpass,
        } => match source {
            Some(src) => {
                // SAFETY: as above (a distinct cell).
                let buf = unsafe { saved.peek_mut() }?;
                let item = ready_next(src)?;
                if !*firstpass {
                    buf.push(item.clone());
                }
                Some(Some(item))
            }
            None => {
                // SAFETY: as above (a distinct cell).
                let buf = unsafe { saved.peek() }?;
                if buf.is_empty() {
                    return None;
                }
                let item = buf[(*index).min(buf.len() - 1)].clone();
                let next = *index + 1;
                *index = if next >= buf.len() { 0 } else { next };
                Some(Some(item))
            }
        },
        // `accumulate` without a function over machine ints or floats.
        LazyIterKind::Accumulate {
            source,
            func: None,
            total,
            initial,
        } => {
            if let Some(init) = initial.take() {
                *total = Some(init.clone());
                return Some(Some(init));
            }
            // (A plain cursor's next item, peeked and skipped in one view
            // each. At its end this is the end, as the general step's
            // would be: nothing changes.)
            if cursor_at_end(source) {
                return Some(None);
            }
            // Over another adapter whose step runs no code
            // (`accumulate(chain(xs, ys))`): its item taken, and put back
            // ahead of it when the sum isn't one of these (the general
            // step then takes it as its own). Each total went through the
            // general step before, the chain's item through another:
            // 2,900 instructions an item against CPython's 700.
            #[cfg(feature = "jit")]
            if let Object::LazyIter(inner) = &*source {
                if matches!(total, Some(v) if !matches!(v, Object::Int(_) | Object::Float(_))) {
                    return None;
                }
                let item = match nested_pure_next(inner) {
                    Some(Some(v)) => v,
                    Some(None) => return Some(None),
                    // (A `chain` at its end, ended as its own step ends
                    // it when that runs nothing.)
                    None => {
                        // SAFETY: a read that runs no code.
                        let chain = matches!(
                            unsafe { inner.state.peek() },
                            Some(LazyIterKind::Chain { .. })
                        );
                        return (chain && chain_stop_quietly(inner)).then_some(None);
                    }
                };
                let next = match (&*total, &item) {
                    (None, _) => Some(item.clone()),
                    (Some(Object::Int(a)), Object::Int(b)) => a.checked_add(*b).map(Object::Int),
                    (Some(Object::Float(a)), Object::Float(b)) => Some(Object::Float(a + b)),
                    _ => None,
                };
                let Some(next) = next else {
                    put_ahead(source, item);
                    return None;
                };
                *total = Some(next.clone());
                return Some(Some(next));
            }
            let Object::Iter(c) = source else {
                return None;
            };
            let item = cursor_peek(c)?;
            let next = match (&*total, &item) {
                (None, _) => item,
                (Some(Object::Int(a)), Object::Int(b)) => Object::Int(a.checked_add(*b)?),
                (Some(Object::Float(a)), Object::Float(b)) => Object::Float(a + b),
                _ => return None,
            };
            cursor_advance(c)?;
            *total = Some(next.clone());
            Some(Some(next))
        }
        LazyIterKind::Pairwise {
            source: Some(Object::Iter(c)),
            old: old @ None,
        } => {
            // SAFETY: the source's own cell, under no other view.
            let (a, b) = unsafe { pairwise_first(c, old) }?;
            Some(Some(Object::new_tuple_array([a, b])))
        }
        LazyIterKind::Pairwise {
            source: Some(source),
            old: Some(old),
        } => {
            // At its source's end it lets go of both, as the general step
            // does, when releasing them runs nothing.
            if cursor_at_end(source) {
                if !(plain_value(old) && quiet_source(source)) {
                    return None;
                }
                exhaust_cursor(source);
                let (src, prev) = (std::mem::replace(source, Object::None), old.clone());
                *st = LazyIterKind::Pairwise {
                    source: None,
                    old: None,
                };
                drop((src, prev));
                return Some(None);
            }
            let new = ready_next(source)?;
            let prev = std::mem::replace(old, new.clone());
            Some(Some(Object::new_tuple_array([prev, new])))
        }
        // `batched` over a list's or tuple's cursor: the next `n` items (as
        // many as are left, at the end of a non-strict one), with no code
        // run. A short last batch, or the end itself, takes the step that
        // finds the cursor's end and lets go of the source, as the general
        // step does, when releasing it runs nothing; a strict one's short
        // batch is the general step's (it raises).
        LazyIterKind::Batched { source, n, strict } => {
            use crate::object::PyIterator;
            let (n, strict) = (*n, *strict);
            let Some(Object::Iter(c)) = source.as_ref() else {
                return None;
            };
            let left = {
                // SAFETY: a read that runs no code; the view ends here.
                match unsafe { c.peek() }? {
                    PyIterator::Tuple { items, index } => items.len().saturating_sub(*index),
                    PyIterator::List {
                        items,
                        index,
                        owner: None,
                    } => unsafe { items.peek() }?.len().saturating_sub(*index),
                    _ => return None,
                }
            };
            let last = left < n;
            if last && ((strict && left > 0) || !quiet_source(source.as_ref()?)) {
                return None;
            }
            let mut batch = Vec::with_capacity(left.min(n));
            {
                // SAFETY: steps that run no code; the view ends here.
                let cur = unsafe { c.peek_mut() }?;
                while batch.len() < n {
                    let Some(v) = cur.pure_peek() else {
                        break;
                    };
                    cur.pure_skip();
                    batch.push(v);
                }
                if last {
                    let end = cur.next_value();
                    debug_assert!(end.is_none());
                    drop(end);
                }
                // (A full batch that ends the cursor leaves the end for the
                // next step, as the general step does.)
            }
            if last {
                drop(source.take());
                if batch.is_empty() {
                    return Some(None);
                }
            }
            Some(Some(Object::new_tuple(batch)))
        }
        // `zip_longest` over plain sequence cursors: each active source's
        // next item, or the fill value for one finished before or now (a
        // source finishing now is let go, as the general step lets it go,
        // when releasing it runs nothing); the step that finishes the last
        // one ends it, as the general step does.
        LazyIterKind::ZipLongest {
            iters,
            fillvalue,
            numactive,
        } => {
            if iters.is_empty() || *numactive == 0 {
                return Some(None);
            }
            // Two plain cursors with an item left in each, the commonest
            // step.
            if let [Some(a), Some(b)] = iters.as_slice() {
                if let Some((x, y)) = cursor_pair(a, b) {
                    return Some(Some(Object::new_tuple_array([x, y])));
                }
            }
            // One of two sources finished on an earlier step: the other's
            // item beside the fill value.
            match iters.as_slice() {
                [Some(Object::Iter(a)), None] => {
                    if let Some(x) = cursor_peek(a) {
                        cursor_advance(a)?;
                        return Some(Some(Object::new_tuple_array([x, fillvalue.clone()])));
                    }
                }
                [None, Some(Object::Iter(b))] => {
                    if let Some(y) = cursor_peek(b) {
                        cursor_advance(b)?;
                        return Some(Some(Object::new_tuple_array([fillvalue.clone(), y])));
                    }
                }
                _ => {}
            }
            // (A source passed twice, `zip_longest(it, it)`, steps twice:
            // the general step's.)
            for (i, a) in iters.iter().enumerate() {
                if let Some(Object::Iter(a)) = a {
                    if iters[..i]
                        .iter()
                        .any(|b| matches!(b, Some(Object::Iter(b)) if Rc::ptr_eq(a, b)))
                    {
                        return None;
                    }
                }
            }
            // (Up to four sources in arrays, the row built in place.)
            if iters.len() <= 4 {
                let n = iters.len();
                let mut items: [Option<Object>; 4] = [None, None, None, None];
                let mut ending = 0usize;
                for (k, slot) in iters.iter().enumerate() {
                    items[k] = match slot {
                        None => None,
                        Some(src) if cursor_at_end(src) => {
                            if !quiet_source(src) {
                                return None;
                            }
                            exhaust_cursor(src);
                            ending += 1;
                            None
                        }
                        Some(Object::Iter(c)) => Some(cursor_peek(c)?),
                        Some(_) => return None,
                    };
                }
                if ending >= *numactive {
                    *numactive = 0;
                    return Some(None);
                }
                let mut row = [Object::None, Object::None, Object::None, Object::None];
                let mut done: [Option<Object>; 4] = [None, None, None, None];
                for (k, (slot, item)) in iters.iter_mut().zip(items).enumerate() {
                    row[k] = match item {
                        Some(v) => {
                            if let Some(Object::Iter(c)) = slot {
                                cursor_advance(c)?;
                            }
                            v
                        }
                        None => {
                            if let Some(src) = slot.take() {
                                done[k] = Some(src);
                                *numactive -= 1;
                            }
                            fillvalue.clone()
                        }
                    };
                }
                drop(done);
                let [a, b, c, d] = row;
                return Some(Some(match n {
                    1 => Object::new_tuple_array([a]),
                    2 => Object::new_tuple_array([a, b]),
                    3 => Object::new_tuple_array([a, b, c]),
                    _ => Object::new_tuple_array([a, b, c, d]),
                }));
            }
            let mut items: Vec<Option<Object>> = Vec::with_capacity(iters.len());
            let mut ending = 0usize;
            for slot in iters.iter() {
                items.push(match slot {
                    None => None,
                    Some(src) if cursor_at_end(src) => {
                        if !quiet_source(src) {
                            return None;
                        }
                        exhaust_cursor(src);
                        ending += 1;
                        None
                    }
                    Some(Object::Iter(c)) => Some(cursor_peek(c)?),
                    Some(_) => return None,
                });
            }
            // The end: the general step keeps its sources and counts none
            // active.
            if ending >= *numactive {
                *numactive = 0;
                return Some(None);
            }
            let mut result = Vec::with_capacity(iters.len());
            let mut done = Vec::new();
            for (slot, item) in iters.iter_mut().zip(items) {
                match item {
                    Some(v) => {
                        if let Some(Object::Iter(c)) = slot {
                            cursor_advance(c)?;
                        }
                        result.push(v);
                    }
                    None => {
                        if let Some(src) = slot.take() {
                            done.push(src);
                            *numactive -= 1;
                        }
                        result.push(fillvalue.clone());
                    }
                }
            }
            drop(done);
            Some(Some(Object::new_tuple(result)))
        }
        _ => None,
    }
}

/// A builtin adapter type's call (`map`, `filter`, `zip`, `enumerate`,
/// `reversed`), `type(x)`, a literal's `int(text)`/`float(text)`, or an
/// empty container, built without running any code (the core loop's
/// `CALL`): `None` for every shape that might.
pub(crate) fn builtin_ctor_pure(cls: &Rc<TypeObject>, args: &[Object]) -> Option<Object> {
    // The type's pure constructor (see `TypeObject::pure_new`): one of the
    // arms below for the builtin types they serve, or one of its own
    // (`io.BytesIO()`, `threading.Lock()`, `object()`).
    cls.pure_new.get()?(cls, args)
}

/// [`builtin_ctor_arms`]' `list(map(list, zip(*rows)))` (the transpose;
/// the tuple when `tuple`): `map(list, src)` or `map(tuple, src)` over an
/// adapter whose items are always exact tuples (`zip`, `pairwise`,
/// `batched`, the combinatoric machines) and whose whole drain runs no
/// code (see [`lazy_collect`]), each row made a list (or kept), as the
/// conversions would make it. `None`, nothing consumed, for anything else.
fn map_rows_pure(l: &Rc<PyLazyIter>, tuple: bool, bt: &BuiltinTypes) -> Option<Object> {
    // SAFETY: a read that runs no code, ending with the match.
    let (to_list, src) = match unsafe { l.state.peek() }? {
        LazyIterKind::Map {
            func: Object::Type(t),
            iters,
            ..
        } => match iters.as_slice() {
            [Object::LazyIter(src)] if Rc::ptr_eq(t, &bt.list_) => (true, src.clone()),
            [Object::LazyIter(src)] if Rc::ptr_eq(t, &bt.tuple_) => (false, src.clone()),
            _ => return None,
        },
        _ => return None,
    };
    // SAFETY: as above.
    if !matches!(
        unsafe { src.state.peek() }?,
        LazyIterKind::Zip { .. }
            | LazyIterKind::Pairwise { .. }
            | LazyIterKind::Batched { .. }
            | LazyIterKind::Product { .. }
            | LazyIterKind::Permutations { .. }
            | LazyIterKind::Combinations { .. }
            | LazyIterKind::Cwr { .. }
    ) || crate::stdlib::tracemalloc_real::is_tracking()
        || crate::gc_trace::auto_collect_due()
    {
        return None;
    }
    // (A `zip`'s rows made lists straight off its sources.)
    // SAFETY: as above.
    if to_list && matches!(unsafe { src.state.peek() }?, LazyIterKind::Zip { .. }) {
        let rows = zip_collect_as(&src, true)?;
        return Some(if tuple {
            Object::new_tuple(rows)
        } else {
            let obj = Object::new_list(rows);
            crate::gc_trace::track(&obj);
            obj
        });
    }
    let rows = lazy_collect(&src, false)?;
    let out: Vec<Object> = if to_list {
        rows.into_iter()
            .map(|row| {
                let items = match &row {
                    Object::Tuple(t) => t.to_vec(),
                    // (Unreachable: these adapters make tuples alone.)
                    _ => unreachable!("an adapter row is a tuple"),
                };
                let obj = Object::new_list(items);
                crate::gc_trace::track(&obj);
                obj
            })
            .collect()
    } else {
        rows
    };
    Some(if tuple {
        Object::new_tuple(out)
    } else {
        let obj = Object::new_list(out);
        crate::gc_trace::track(&obj);
        obj
    })
}

/// [`builtin_ctor_arms`]' `list(map(T, xs))` (or the tuple when `tuple`)
/// of a builtin type `T` with a pure constructor over a list's or tuple's
/// own cursor: every remaining item converted by the constructor before
/// any is taken, then the cursor run to its end as the drain leaves it.
/// `None`, nothing touched, when an item's conversion would run code (or
/// raise), or the cursor's end could. Before, the call published its
/// caller's frame and drained the map through the general lane (a
/// three-part `list(map(int, s.split(",")))` cost 1.57 times CPython's).
fn map_type_cursor_pure(l: &Rc<PyLazyIter>, tuple: bool) -> Option<Object> {
    // SAFETY: a read that runs no code, ending with the match.
    let (t, src) = match unsafe { l.state.peek() }? {
        LazyIterKind::Map {
            func: Object::Type(t),
            iters,
            ..
        } => match iters.as_slice() {
            [src @ Object::Iter(_)] => (t.clone(), src.clone()),
            _ => return None,
        },
        _ => return None,
    };
    if !t.flags.is_builtin || !quiet_source(&src) {
        return None;
    }
    let pure = t.pure_new.get()?;
    if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due() {
        return None;
    }
    let Object::Iter(c) = &src else {
        return None;
    };
    let mut out = Vec::new();
    {
        // SAFETY: a view that runs no code: the constructors below are
        // pure ones, which never reach this cursor.
        let (xs, i) = seq_cursor(unsafe { c.peek_mut() }?)?;
        let rest = xs.get(*i..)?;
        out.reserve(rest.len());
        for x in rest {
            out.push(pure(&t, std::slice::from_ref(x))?);
        }
        *i = xs.len();
    }
    // (At its end now: the sequence let go of quietly, checked above.)
    let ended = cursor_end_quietly(&src);
    debug_assert!(ended.is_some());
    Some(if tuple {
        Object::new_tuple(out)
    } else {
        let obj = Object::new_list(out);
        crate::gc_trace::track(&obj);
        obj
    })
}

/// Whether a leaf evaluation's construction of `cls` over `args` could leave
/// something behind: an evaluation may still decline after the construction,
/// and the ordinary call that then runs constructs again.
///
/// - It could step an iterator (`list(z)` of a `zip`), which that call would
///   find stepped. (Reference counts can't tell a fresh one: an evaluation
///   borrows what it loads.) An adapter's construction (`zip(it, ys)`,
///   `map(f, it)`) only holds its sources.
/// - A weak reference with a callback is one that its referent's death calls:
///   in an `__init__` that keeps `weakref.ref(obj, self)`, the abandoned
///   object would be called too, as far as it was made.
pub(crate) fn leaf_ctor_leaves_traces(cls: &Rc<TypeObject>, args: &[Object]) -> bool {
    if args.len() > 1 && crate::stdlib::weakref_real::is_ref_type(cls) {
        return !matches!(args[1], Object::None);
    }
    // (`struct.iter_unpack`'s iterator is an instance `list(it)` drains.)
    args.iter().any(|a| {
        matches!(
            a,
            Object::Iter(_) | Object::Generator(_) | Object::LazyIter(_)
        ) || crate::stdlib::struct_mod::is_unpack_iterator(a)
    }) && SeqType::of_exact(cls).is_none()
        && !Rc::ptr_eq(cls, &crate::builtin_types::builtin_types().enumerate_)
}

/// `map(...)`, `filter(...)` and `zip(...)` of the exact adapter types
/// (see [`Interpreter::seq_new_pure`]).
pub(crate) fn seq_ctor_pure(cls: &Rc<TypeObject>, args: &[Object]) -> Option<Object> {
    Interpreter::seq_new_pure(SeqType::of_exact(cls)?, args)
}

/// The value of an `int` subclass's instance whose class keeps `int`'s own
/// `__int__`, as `int(x)` returns it: an exact `int`. `None` for any other
/// instance.
fn int_subclass_value(
    inst: &crate::types::PyInstance,
    bt: &crate::builtin_types::BuiltinTypes,
) -> Option<Object> {
    let v @ (Object::Int(_) | Object::Long(_)) = inst.native.get()? else {
        return None;
    };
    let own = bt
        .int_
        .dict
        .try_borrow()
        .ok()?
        .get(&crate::object::StrKey("__int__"))
        .cloned()?;
    match inst.cls_raw().lookup("__int__") {
        Some(g) if g.is_same(&own) => Some(v.clone()),
        _ => None,
    }
}

/// `set(src)`, or `frozenset(src)` when `frozen`, of a source it builds
/// from with no code run: an exact set or frozenset (its table copied,
/// hashes and all; an exact frozenset's `frozenset(f)` is `f` itself, as
/// CPython's), a dict's keys when they compare natively (distinct already,
/// placed by the hashes the dict holds), or a short list, tuple, `str`,
/// range or dict view of plain hashable values (no element's hash or
/// comparison runs any code). `None` for anything else.
pub(crate) fn plain_set_ctor(src: &Object, frozen: bool) -> Option<Object> {
    if frozen && matches!(src, Object::FrozenSet(_)) {
        return Some(src.clone());
    }
    // (An instance that iterates as its built-in value does. A frozenset
    // subclass's makes a new frozenset, not its own value.)
    if let Some(value) = plain_payload(src) {
        if frozen && matches!(value, Object::FrozenSet(_)) {
            return None;
        }
        return plain_set_ctor(value, frozen);
    }
    if !matches!(
        src,
        Object::Set(_)
            | Object::FrozenSet(_)
            | Object::List(_)
            | Object::Tuple(_)
            | Object::Str(_)
            | Object::Dict(_)
            | Object::DictView(_)
            | Object::Range(_)
            | Object::Bytes(_)
            | Object::ByteArray(_)
            | Object::MemoryView(_)
            | Object::Instance(_)
    ) || crate::stdlib::tracemalloc_real::is_tracking()
        || crate::gc_trace::auto_collect_due()
    {
        return None;
    }
    let simple = |x: &Object| {
        matches!(
            x,
            Object::Int(_) | Object::Str(_) | Object::Bool(_) | Object::None
        ) || plain_hashable(x, 0)
    };
    let keys_of = match src {
        Object::Dict(d) => Some(d),
        Object::DictView(v) if matches!(v.kind, crate::object::DictViewKind::Keys) => Some(&v.dict),
        _ => None,
    };
    let data = if let Some(d) = keys_of {
        // SAFETY: a read between two instructions (the clones run no
        // code).
        let d = unsafe { d.peek() }?;
        // (Keys that compare natively: CPython's build compares keys of
        // one hash, which another key's `__eq__` would see.)
        if !d.keys().all(|k| simple(&k.0)) {
            return None;
        }
        let mut data = crate::object::SetData::with_capacity(d.len());
        for (hash, k) in d.hashed_keys() {
            data.insert_unique_hashed(hash, k.clone());
        }
        data
    } else if matches!(src, Object::Set(_) | Object::FrozenSet(_)) {
        crate::setalg::with_set(src, crate::object::SetData::clone)?
    } else if let Some(bytes) = match src {
        Object::Str(t) if t.len() <= 64 && t.is_ascii() => Some(t.as_bytes()),
        _ => None,
    } {
        // Short ASCII text (`set(word)`): its distinct characters, told by
        // a bit each, are the single characters' shared strings placed by
        // the hashes they keep, in the order they first stand, with no
        // probe for an equal key (every character was collected, checked
        // and inserted, a repeated one too: 300 instructions each).
        let mut seen = 0u128;
        for &b in bytes {
            seen |= 1 << b;
        }
        let mut data = crate::object::SetData::with_capacity(seen.count_ones() as usize);
        for &b in bytes {
            if seen & (1 << b) != 0 {
                seen &= !(1 << b);
                let ch = crate::shared_value::SharedStr::ascii_char(b);
                let hash = crate::shared_value::SharedStr::hash_cached(&ch);
                data.insert_unique_hashed(hash, crate::object::DictKey(Object::Str(ch)));
            }
        }
        data
    } else if let Some(units) = match src {
        // (Text within Latin-1, `set("cr\u{e8}me")`: the same, its code
        // points' shared strings told by a bit each of four words.)
        Object::Str(t) if t.len() <= 128 => crate::object::latin1_bytes(t),
        _ => None,
    } {
        let mut seen = [0u64; 4];
        for &b in &units {
            seen[usize::from(b >> 6)] |= 1 << (b & 63);
        }
        let n = seen.iter().map(|w| w.count_ones() as usize).sum();
        let mut data = crate::object::SetData::with_capacity(n);
        let table = crate::shared_value::small_table();
        for &b in &units {
            let (w, bit) = (usize::from(b >> 6), 1u64 << (b & 63));
            if seen[w] & bit != 0 {
                seen[w] &= !bit;
                let ch = table[usize::from(b)].clone();
                let hash = crate::shared_value::SharedStr::hash_cached(&ch);
                data.insert_unique_hashed(hash, crate::object::DictKey(Object::Str(ch)));
            }
        }
        data
    } else {
        let borrowed;
        let owned: Vec<Object>;
        let items: &[Object] = match src {
            Object::Tuple(t) => t,
            Object::List(l) => {
                borrowed = l.try_borrow().ok()?;
                &borrowed
            }
            // (A short `str`'s characters: `set(word)`.)
            Object::Str(t) if t.len() <= 64 => {
                owned = Object::str_chars(t);
                &owned
            }
            // (A short byte string's: `set(b"abc")`.)
            Object::Bytes(b) if b.len() <= 64 => {
                owned = b.iter().map(|&x| Object::Int(i64::from(x))).collect();
                &owned
            }
            // (Another container read with no code run: `set(deque)`.)
            Object::ByteArray(_) | Object::MemoryView(_) | Object::Instance(_) => {
                owned = source_items(src)?;
                &owned
            }
            // (A short range's ints: `set(range(n))`.)
            Object::Range(r) => {
                owned = crate::object::range_int_list(r, 64)?;
                &owned
            }
            // (A small view's values or pairs: `set(d.values())`.)
            Object::DictView(v) => {
                // SAFETY: a length read with no code run.
                if unsafe { v.dict.peek() }?.len() > 64 {
                    return None;
                }
                owned = plain_contents(src)?;
                &owned
            }
            _ => return None,
        };
        // (What this saves is the general call around the build, which a
        // long input doesn't notice: that one keeps the general
        // constructor's own bulk path.)
        if items.len() > 64 {
            return None;
        }
        // (Sized once, as the general constructor's simple-key path sizes
        // it: a set grown an item at a time rehashes as it goes.)
        let mut data = crate::object::SetData::with_capacity(items.len());
        if items.iter().all(simple) {
            for v in items {
                data.insert(crate::object::DictKey(v.clone()));
            }
        } else {
            // Objects hashed by identity among them (`set(nodes)`): each
            // probed as `seen.add(node)` probes it, and placed by the
            // probe's hash when no stored key could equal it. (The general
            // constructor looked up `__hash__` twice for each and hashed
            // it twice: 670 instructions an item.)
            for v in items {
                let probe = crate::object::LeafProbe::new(v)?;
                if data.get_index_of(&probe).is_none() {
                    if !probe.miss_is_exact() {
                        return None;
                    }
                    data.insert_unique_hashed(probe.hash, crate::object::DictKey(v.clone()));
                }
            }
        }
        data
    };
    let obj = if !frozen {
        Object::Set(Rc::new(crate::sync::RefCell::new(data)))
    } else if data.is_empty() {
        // (The shared empty frozenset.)
        Object::new_frozenset_from(std::iter::empty())
    } else {
        Object::FrozenSet(Rc::new(crate::object::FrozenSetObj::new(data)))
    };
    crate::gc_trace::track(&obj);
    Some(obj)
}

/// The tuple, list, `str`, dict or set that an instance of a class over one
/// iterates as: the class keeps its base's `__iter__` and `__len__` (which
/// a caller may ask for a hint), remembered per class version.
pub(crate) fn plain_payload(x: &Object) -> Option<&Object> {
    let Object::Instance(inst) = x else {
        return None;
    };
    let payload = inst.native.get()?;
    let cls = inst.cls_raw();
    if cls.native_kind.get() != 0 || cls.c_ext_ptr.get() != 0 {
        return None;
    }
    let bt = crate::builtin_types::builtin_types();
    let base = match payload {
        Object::Tuple(_) => &bt.tuple_,
        Object::List(_) => &bt.list_,
        Object::Str(_) => &bt.str_,
        Object::Dict(_) => &bt.dict_,
        Object::Set(_) => &bt.set_,
        Object::FrozenSet(_) => &bt.frozenset_,
        _ => return None,
    };
    cls.memo_verdict(crate::types::Verdict::IterPlain, "", || {
        ["__iter__", "__len__"].iter().all(|name| {
            matches!(cls.lookup_with_owner(name), Some((_, owner)) if Rc::ptr_eq(&owner, base))
        })
    })
    .then_some(payload)
}

/// What iterating an exact dict, set or dict view yields (`list(d)`,
/// `tuple(d.values())`, `list(d.items())`, `list(s)`), cloned out with no
/// code run and no iterator made, as [`Interpreter::collect_iterable`]
/// reads them. `None` for anything else, or a container being written.
pub(crate) fn plain_contents(x: &Object) -> Option<Vec<Object>> {
    // SAFETY (the views below): reads between two instructions; cloning
    // the entries and building the pairs runs no code.
    use crate::object::cloned_refs_vec as gather;
    Some(match x {
        Object::Dict(d) => {
            let d = unsafe { d.peek() }?;
            gather(d.len(), d.keys().map(|k| &k.0))
        }
        Object::Set(s) => {
            let s = unsafe { s.peek() }?;
            gather(s.len(), s.iter().map(|k| &k.0))
        }
        Object::FrozenSet(s) => gather(s.len(), s.iter().map(|k| &k.0)),
        // A named tuple, or another instance of a class over a built-in
        // container that iterates as that does: its value's.
        Object::Instance(inst) => match plain_payload(x) {
            Some(Object::Tuple(t)) => crate::object::cloned_vec(t),
            Some(Object::List(l)) => crate::object::cloned_vec(unsafe { l.peek() }?),
            Some(Object::Str(s)) => s.chars().map(Object::from_char).collect(),
            Some(payload) => return plain_contents(payload),
            // An `OrderedDict`'s keys, or what a view of one holds.
            None => return crate::stdlib::collections_odict::plain_items(inst),
        },
        Object::DictView(view) => {
            use crate::object::DictViewKind as K;
            let d = unsafe { view.dict.peek() }?;
            match view.kind {
                K::Keys => gather(d.len(), d.keys().map(|k| &k.0)),
                K::Values => gather(d.len(), d.values()),
                K::Items => item_pairs(d.len(), d.iter()),
            }
        }
        _ => return None,
    })
}

/// What iterating `src` yields, cloned out with no code run: a list's,
/// tuple's or machine range's items, what [`plain_contents`] reads, and a
/// string's, a buffer's, an array's or a deque's. `None` for anything else,
/// or for a string or range so long that a copy of its items would weigh on
/// the memory where stepping through them doesn't.
pub(crate) fn source_items(src: &Object) -> Option<Vec<Object>> {
    const MOST: usize = 1 << 20;
    let ints = |b: &[u8]| b.iter().map(|&x| Object::Int(i64::from(x))).collect();
    // SAFETY: reads that run no code, the views ending with each copy.
    Some(match src {
        Object::List(l) => crate::object::cloned_vec(unsafe { l.peek() }?),
        Object::Tuple(t) => crate::object::cloned_vec(t),
        Object::Range(r) => crate::object::range_int_list(r, MOST)?,
        Object::Str(s) if s.len() <= MOST => Object::str_chars(s),
        Object::Bytes(b) if b.len() <= MOST => ints(b),
        Object::ByteArray(b) => {
            let b = unsafe { b.peek() }?;
            if b.len() > MOST {
                return None;
            }
            ints(b)
        }
        Object::MemoryView(mv) if !mv.released.get() && mv.shape_dims().len() == 1 => {
            crate::mv_element_objects(mv).ok()?
        }
        Object::Instance(_) => {
            return crate::stdlib::collections_native::deque_items(src)
                .or_else(|| crate::stdlib::struct_mod::array_items(src))
                .or_else(|| plain_contents(src))
        }
        _ => return plain_contents(src),
    })
}

/// A dict's `(key, value)` pairs, in a vector of the dict's length `len`.
/// Cloning them runs no code.
pub(crate) fn item_pairs<'a>(
    len: usize,
    it: impl Iterator<Item = (&'a DictKey, &'a Object)>,
) -> Vec<Object> {
    let mut out = Vec::with_capacity(len);
    for (k, v) in it {
        out.push(Object::new_tuple_array([k.0.clone(), v.clone()]));
    }
    out
}

/// The one-argument constructor of the builtin type `cls` for the plain
/// arguments its call builds from with no code run, as
/// [`Interpreter::leaf_type_call`] and [`builtin_ctor_arms`] answer them
/// (`bool(xs)`, `int(text)`, `float(n)`, `str(n)`, `tuple(xs)`,
/// `list(xs)`): a compiled `CALL` site that settled on the type tries it
/// first, with no walk through the other types' arms. `None` for a type
/// with none; the function answers `None` for any other argument.
pub(crate) fn type_site_quick(cls: &Rc<TypeObject>) -> Option<fn(&Object) -> Option<Object>> {
    fn quick_bool(x: &Object) -> Option<Object> {
        // SAFETY (the views below): a length read between two
        // instructions, with no code run.
        Some(Object::Bool(match x {
            Object::Int(i) => *i != 0,
            Object::Bool(b) => *b,
            Object::None => false,
            Object::Float(f) => *f != 0.0,
            Object::Str(s) => !s.is_empty(),
            Object::Bytes(b) => !b.is_empty(),
            Object::Tuple(t) => !t.is_empty(),
            Object::List(l) => !unsafe { l.peek() }?.is_empty(),
            Object::Dict(d) => !unsafe { d.peek() }?.is_empty(),
            Object::Set(s) => !unsafe { s.peek() }?.is_empty(),
            x => item_truth(x)?,
        }))
    }
    fn quick_int(x: &Object) -> Option<Object> {
        match x {
            Object::Int(i) => Some(Object::Int(*i)),
            Object::Bool(b) => Some(Object::Int(i64::from(*b))),
            Object::Float(f) if f.is_finite() && f.abs() < 9.0e18 => Some(Object::Int(*f as i64)),
            Object::Str(text) => decimal_i64(text).map(Object::Int),
            _ => None,
        }
    }
    fn quick_float(x: &Object) -> Option<Object> {
        match x {
            Object::Float(f) => Some(Object::Float(*f)),
            Object::Int(i) => Some(Object::Float(*i as f64)),
            Object::Bool(b) => Some(Object::Float(f64::from(*b))),
            _ => None,
        }
    }
    fn quick_str(x: &Object) -> Option<Object> {
        match x {
            Object::Str(_) => Some(x.clone()),
            Object::Int(n) => Some(Object::from_str(itoa::Buffer::new().format(*n))),
            _ => None,
        }
    }
    fn quick_tuple(x: &Object) -> Option<Object> {
        match x {
            Object::Tuple(_) => Some(x.clone()),
            // SAFETY: a read between two instructions (cloning runs no
            // code).
            Object::List(l) => Some(Object::tuple_from_slice(unsafe { l.peek() }?)),
            Object::Dict(_) | Object::Set(_) | Object::FrozenSet(_) | Object::DictView(_)
                if !crate::stdlib::tracemalloc_real::is_tracking() =>
            {
                Some(Object::new_tuple(plain_contents(x)?))
            }
            // (`tuple(range(n))`: a range of machine ints.)
            Object::Range(r) if !crate::stdlib::tracemalloc_real::is_tracking() => Some(
                Object::new_tuple(crate::object::range_int_list(r, 1 << 20)?),
            ),
            // (`tuple(window)` of a deque.)
            Object::Instance(_) if !crate::stdlib::tracemalloc_real::is_tracking() => {
                crate::stdlib::collections_native::deque_with_items(x, Object::tuple_from_slice)
            }
            _ => None,
        }
    }
    fn quick_list(x: &Object) -> Option<Object> {
        if !matches!(
            x,
            Object::List(_)
                | Object::Tuple(_)
                | Object::Dict(_)
                | Object::Set(_)
                | Object::FrozenSet(_)
                | Object::DictView(_)
                | Object::Range(_)
                | Object::Instance(_)
        ) || crate::stdlib::tracemalloc_real::is_tracking()
            || crate::stdlib::testinternalcapi_mod::reftrace_print_active()
            || crate::gc_trace::auto_collect_due()
        {
            return None;
        }
        let items = match x {
            Object::Tuple(t) => crate::object::cloned_vec(t),
            // SAFETY: as above.
            Object::List(l) => crate::object::cloned_vec(unsafe { l.peek() }?),
            // (`list(range(n))`: a range of machine ints.)
            Object::Range(r) => crate::object::range_int_list(r, 1 << 20)?,
            // (`list(d)` of a deque.)
            Object::Instance(_) => {
                crate::stdlib::collections_native::deque_with_items(x, crate::object::cloned_vec)?
            }
            _ => plain_contents(x)?,
        };
        Some(crate::gc_trace::built_list(items))
    }
    // `enumerate(xs)` of a list or tuple: the counting iterator over its
    // cursor, as the constructor builds it.
    fn quick_enumerate(x: &Object) -> Option<Object> {
        let inner = seq_cursor_of(x)?;
        Some(Object::Iter(Rc::new(RefCell::new(
            crate::object::PyIterator::Enumerate {
                inner: Rc::new(RefCell::new(inner)),
                count: 0,
                count_big: None,
            },
        ))))
    }
    fn quick_set(x: &Object) -> Option<Object> {
        plain_set_ctor(x, false)
    }
    fn quick_frozenset(x: &Object) -> Option<Object> {
        plain_set_ctor(x, true)
    }
    let bt = builtin_types();
    let is = |t: &Rc<TypeObject>| Rc::ptr_eq(cls, t);
    Some(if is(&bt.set_) {
        quick_set
    } else if is(&bt.frozenset_) {
        quick_frozenset
    } else if is(&bt.bool_) {
        quick_bool
    } else if is(&bt.int_) {
        quick_int
    } else if is(&bt.float_) {
        quick_float
    } else if is(&bt.str_) {
        quick_str
    } else if is(&bt.tuple_) {
        quick_tuple
    } else if is(&bt.list_) {
        quick_list
    } else if is(&bt.enumerate_) {
        quick_enumerate
    } else {
        return None;
    })
}

/// A list's or tuple's fresh cursor, as `iter()` of it makes one; `None`
/// for anything else.
#[inline]
pub(crate) fn seq_cursor_of(x: &Object) -> Option<crate::object::PyIterator> {
    match x {
        Object::List(items) => Some(crate::object::PyIterator::List {
            items: items.clone(),
            index: 0,
            owner: None,
        }),
        Object::Tuple(items) => Some(crate::object::PyIterator::Tuple {
            items: items.clone(),
            index: 0,
        }),
        _ => None,
    }
}

/// [`type_site_quick`] for the builtin function `name` called with one
/// argument (`callable(x)`, `id(x)`, `hash(x)`, `abs(x)`, `ord(c)`,
/// `chr(i)`): its body where that runs no code and raises nothing, for a
/// compiled site that fuses the call with the function's load. The
/// function answers `None` for an argument it leaves to the full call (an
/// error among them: the full call raises it).
pub(crate) fn builtin_site_quick(name: &str) -> Option<fn(&Object) -> Option<Object>> {
    fn quick_callable(x: &Object) -> Option<Object> {
        Some(Object::Bool(crate::builtins::object_is_callable(x)))
    }
    fn quick_id(x: &Object) -> Option<Object> {
        Some(Object::Int(crate::builtins::object_identity(x)))
    }
    fn quick_hash(x: &Object) -> Option<Object> {
        hash_fast(std::slice::from_ref(x))?.ok()
    }
    fn quick_abs(x: &Object) -> Option<Object> {
        abs_fast(std::slice::from_ref(x))?.ok()
    }
    fn quick_ord(x: &Object) -> Option<Object> {
        ord_fast(std::slice::from_ref(x))?.ok()
    }
    fn quick_chr(x: &Object) -> Option<Object> {
        chr_fast(std::slice::from_ref(x))?.ok()
    }
    Some(match name {
        "callable" => quick_callable,
        "id" => quick_id,
        "hash" => quick_hash,
        "abs" => quick_abs,
        "ord" => quick_ord,
        "chr" => quick_chr,
        _ => return None,
    })
}

/// [`type_site_quick`] for a type called with two arguments: `zip(xs,
/// ys)` of two lists or tuples, built as [`Interpreter::seq_new_pure`]
/// builds it, with no walk through the general constructor's sources.
pub(crate) fn type_site_quick2(
    cls: &Rc<TypeObject>,
) -> Option<fn(&Object, &Object) -> Option<Object>> {
    fn quick_zip(x: &Object, y: &Object) -> Option<Object> {
        let (a, b) = (seq_cursor_of(x)?, seq_cursor_of(y)?);
        Some(lazy(LazyIterKind::Zip {
            iters: vec![
                Object::Iter(Rc::new(RefCell::new(a))),
                Object::Iter(Rc::new(RefCell::new(b))),
            ],
            strict: false,
            result: None,
            spare: None,
            held: Vec::new(),
            distinct: None,
        }))
    }
    Rc::ptr_eq(cls, &builtin_types().zip_).then_some(quick_zip)
}

/// Whether one of two lists' or tuples' cursors is at its end while both
/// sequences live on elsewhere, so a two-source `zip` nothing else holds,
/// over cursors of its own, ends here and its release frees nothing else
/// (the item its general step would take from the first before finding
/// the second's end goes unseen).
#[inline]
pub(crate) fn seq_cursor_pair_ended(
    ia: &mut crate::object::PyIterator,
    ib: &mut crate::object::PyIterator,
) -> bool {
    use crate::object::PyIterator;
    let live = |c: &PyIterator| match c {
        // (Or a short one of scalars, `zip(xs, xs[1:])`'s slice.)
        PyIterator::List { items, .. } => {
            Rc::strong_count(items) > 1
                // SAFETY: a read that runs no code.
                || unsafe { items.peek() }.is_some_and(|v| short_and_plain(v))
        }
        PyIterator::Tuple { items, .. } => {
            crate::shared_value::ThinArc::strong_count(items) > 1 || short_and_plain(items)
        }
        _ => false,
    };
    fn short_and_plain(v: &[Object]) -> bool {
        v.len() <= 32 && v.iter().all(plain_value)
    }
    if !live(ia) || !live(ib) {
        return false;
    }
    let (Some((xs, i)), Some((ys, j))) = (seq_cursor(ia), seq_cursor(ib)) else {
        return false;
    };
    xs.get(*i).is_none() || ys.get(*j).is_none()
}

/// The next item of a cursor that [`plain_cursor_skip`] steps past: a
/// list's, a tuple's or a range's in line, a string's, a `bytes`' or a
/// dict's, say, by [`cursor_peek`]. `None` at the end and for any other
/// iterator.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn plain_cursor_item(c: &Rc<RefCell<PyIterator>>) -> Option<Object> {
    // SAFETY: a read that runs no code; the view ends before the next one.
    let cur = unsafe { c.peek_mut() }?;
    if let PyIterator::Range {
        current,
        stop,
        step,
    } = cur
    {
        return ((*step > 0 && current < stop) || (*step < 0 && current > stop))
            .then_some(Object::Int(*current));
    }
    if let Some((xs, i)) = seq_cursor(cur) {
        return xs.get(*i).map(crate::clone_hot);
    }
    cursor_peek(c)
}

/// Whether `c` is an iterator whose items only its own step makes, which
/// runs no code (an `enumerate`'s pairs).
#[inline]
pub(crate) fn taken_whole(c: &Rc<RefCell<PyIterator>>) -> bool {
    // SAFETY: a read that runs no code, ending with this call.
    matches!(
        unsafe { c.peek() },
        Some(PyIterator::Enumerate { .. } | PyIterator::Shared(_))
    )
}

/// Step a cursor past the item [`plain_cursor_item`] found.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn plain_cursor_skip(c: &Rc<RefCell<PyIterator>>) {
    // SAFETY: as above.
    let Some(cur) = (unsafe { c.peek_mut() }) else {
        return;
    };
    if let Some((_, i)) = seq_cursor(cur) {
        *i += 1;
    } else {
        cur.pure_skip();
    }
}

/// The next item of a list's, a tuple's, or a range's cursor, stepped past,
/// and where the cursor stood (see [`PyIterator::pure_rewind`]).
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn plain_cursor_take(c: &Rc<RefCell<PyIterator>>) -> Option<(Object, i64)> {
    // SAFETY: a step that runs no code; the view ends with this call.
    let cur = unsafe { c.peek_mut() }?;
    if let PyIterator::Range {
        current,
        stop,
        step,
    } = cur
    {
        let at = *current;
        if !((*step > 0 && at < *stop) || (*step < 0 && at > *stop)) {
            return None;
        }
        *current = at.wrapping_add(*step);
        return Some((Object::Int(at), at));
    }
    let (xs, i) = seq_cursor(cur)?;
    let v = crate::clone_hot(xs.get(*i)?);
    *i += 1;
    Some((v, *i as i64 - 1))
}

/// The next items of two distinct lists' or tuples' cursors, both taken;
/// `None` (neither taken) unless both are such cursors with an item left.
#[inline(always)]
pub(crate) fn seq_cursor_pair(
    ia: &mut crate::object::PyIterator,
    ib: &mut crate::object::PyIterator,
) -> Option<(Object, Object)> {
    let (Some((xs, i)), Some((ys, j))) = (seq_cursor(ia), seq_cursor(ib)) else {
        return None;
    };
    let pair = (crate::clone_hot(xs.get(*i)?), crate::clone_hot(ys.get(*j)?));
    *i += 1;
    *j += 1;
    Some(pair)
}

/// `f` of the next items of two distinct lists' or tuples' cursors, read
/// where they lie, both stepped past once it answers `true`; `false`
/// (neither stepped) otherwise, and for any other cursors. `f` runs no
/// code.
#[inline(always)]
pub(crate) fn seq_cursor_pair_with(
    a: &Object,
    b: &Object,
    f: impl FnOnce(&Object, &Object) -> bool,
) -> bool {
    let (Object::Iter(ca), Object::Iter(cb)) = (a, b) else {
        return false;
    };
    if Rc::ptr_eq(ca, cb) {
        return false;
    }
    // SAFETY: two distinct cells; nothing below runs code, and the views
    // end with this call.
    let (Some(ia), Some(ib)) = (unsafe { ca.peek_mut() }, unsafe { cb.peek_mut() }) else {
        return false;
    };
    let (Some((xs, i)), Some((ys, j))) = (seq_cursor(ia), seq_cursor(ib)) else {
        return false;
    };
    let (Some(x), Some(y)) = (xs.get(*i), ys.get(*j)) else {
        return false;
    };
    if !f(x, y) {
        return false;
    }
    *i += 1;
    *j += 1;
    true
}

/// [`seq_cursor_pair_with`] of one list's or tuple's cursor.
#[inline(always)]
pub(crate) fn seq_cursor_with(it: &mut PyIterator, f: impl FnOnce(&Object) -> bool) -> bool {
    let Some((xs, i)) = seq_cursor(it) else {
        return false;
    };
    if !xs.get(*i).is_some_and(f) {
        return false;
    }
    *i += 1;
    true
}

/// [`builtin_ctor_pure`]'s arms for the builtin types `builtin_types`
/// registers it on.
pub(crate) fn builtin_ctor_arms(cls: &Rc<TypeObject>, args: &[Object]) -> Option<Object> {
    let bt = builtin_types();
    // A read-only view of an exact dict: as the dict itself.
    if let [Object::MappingProxy(d)] = args {
        let d = Object::Dict(d.clone());
        if Rc::ptr_eq(cls, &bt.list_) {
            if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due()
            {
                return None;
            }
            let obj = Object::new_list(plain_contents(&d)?);
            crate::gc_trace::track(&obj);
            return Some(obj);
        }
        if [&bt.tuple_, &bt.set_, &bt.frozenset_, &bt.dict_]
            .iter()
            .any(|t| Rc::ptr_eq(t, cls))
        {
            return builtin_ctor_arms(cls, &[d]);
        }
    }
    // `list(g)` of a `groupby` group the native drain takes whole (no key
    // function, a plain cursor source, keys that compare natively). A
    // drain that stops partway can't be undone, so it runs only for a
    // group whose items all compare natively (see `grouper_drain`).
    if let [Object::LazyIter(l)] = args {
        if Rc::ptr_eq(cls, &bt.list_) && grouper_drains_whole(l) {
            let mut out = Vec::new();
            if grouper_drain(l, &mut out) {
                return Some(Object::new_list(out));
            }
            // (Unreachable by the check; what was taken is kept.)
            debug_assert!(false, "a checked group's drain stopped");
        }
        if Rc::ptr_eq(cls, &bt.list_) {
            if let Some(out) = grouper_drain_parts(l) {
                return Some(Object::new_list(out));
            }
        }
    }
    // `list(map(T, xs))` and `tuple(map(T, xs))` of a builtin type whose
    // conversion of every item runs no code (`list(map(int, parts))`).
    if let [Object::LazyIter(l)] = args {
        let tuple = Rc::ptr_eq(cls, &bt.tuple_);
        if tuple || Rc::ptr_eq(cls, &bt.list_) {
            if let Some(v) = map_type_cursor_pure(l, tuple) {
                return Some(v);
            }
            if let Some(v) = map_rows_pure(l, tuple, bt) {
                return Some(v);
            }
        }
    }
    // `list(reversed(xs))` and `tuple(reversed(xs))` of an exact list:
    // its items up to the cursor's place, last first, and the cursor left
    // exhausted, as its steps leave it (the list let go of at the end, so
    // only when that runs nothing).
    if let [Object::Iter(c)] = args {
        let tuple = Rc::ptr_eq(cls, &bt.tuple_);
        if (tuple || Rc::ptr_eq(cls, &bt.list_))
            && !crate::stdlib::tracemalloc_real::is_tracking()
            && !crate::gc_trace::auto_collect_due()
        {
            let shared = Rc::strong_count(c) > 1;
            // SAFETY: reads and steps that run no code; the view ends
            // before the list is let go of.
            let mut cursor = unsafe { c.peek_mut() };
            if let Some(cursor) = &mut cursor {
                cursor.settle();
            }
            let taken = match cursor {
                Some(PyIterator::Reversed {
                    items,
                    index,
                    owner: None,
                }) => (|| {
                    let xs = unsafe { items.peek() }?;
                    let n = usize::try_from(*index + 1).ok()?;
                    let quiet = shared || Rc::strong_count(items) > 1 || xs.iter().all(quiet_item);
                    if n > xs.len() || !quiet {
                        return None;
                    }
                    let out: Vec<Object> = xs[..n].iter().rev().map(crate::clone_hot).collect();
                    *index = -1;
                    Some(out)
                })(),
                _ => None,
            };
            if let Some(out) = taken {
                // (The end, as the next step finds it: the list let go of.)
                // SAFETY: as above.
                if let Some(cur) = unsafe { c.peek_mut() } {
                    let end = cur.next_value();
                    debug_assert!(end.is_none());
                }
                return Some(if tuple {
                    Object::new_tuple(out)
                } else {
                    let obj = Object::new_list(out);
                    crate::gc_trace::track(&obj);
                    obj
                });
            }
        }
    }
    // `list(it)` and `tuple(it)` of a list's, tuple's or range's own
    // cursor (`list(reversed(range(n)))`, `list(iter(xs))`).
    if let [src @ Object::Iter(c)] = args {
        let tuple = Rc::ptr_eq(cls, &bt.tuple_);
        if (tuple || Rc::ptr_eq(cls, &bt.list_)) && quiet_source(src) {
            if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due()
            {
                return None;
            }
            let mut out = Vec::new();
            {
                // SAFETY: steps that run no code; the view ends here.
                let cur = unsafe { c.peek_mut() }?;
                // (Only the kinds `pure_next` steps.)
                let n = match cur {
                    PyIterator::Range { .. } => cur.remaining()?,
                    PyIterator::List { owner: None, .. } | PyIterator::Tuple { .. } => {
                        cur.plain_remaining()?
                    }
                    _ => return None,
                };
                out.reserve(n.min(1 << 20));
                while let Some(v) = cur.pure_next() {
                    out.push(v);
                }
            }
            // (Quiet, as checked: the sequence let go of at the end.)
            let ended = cursor_end_quietly(src);
            debug_assert!(ended.is_some());
            return Some(if tuple {
                Object::new_tuple(out)
            } else {
                let obj = Object::new_list(out);
                crate::gc_trace::track(&obj);
                obj
            });
        }
    }
    // (`list(x)` and `tuple(x)` take none of the other classes' arms
    // below: their tests cost each such call some 300 instructions, twice
    // for an instance drained through its `__iter__`.)
    let seq = Rc::ptr_eq(cls, &bt.list_) || Rc::ptr_eq(cls, &bt.tuple_);
    if !seq {
        // `bool(x)` of a plain value or exact container, ahead of the other
        // classes' arms.
        if let ([x], true) = (args, Rc::ptr_eq(cls, &bt.bool_)) {
            return match x {
                Object::Int(i) => Some(Object::Bool(*i != 0)),
                Object::Float(f) => Some(Object::Bool(*f != 0.0)),
                Object::Bool(b) => Some(Object::Bool(*b)),
                Object::None => Some(Object::Bool(false)),
                Object::Str(s) => Some(Object::Bool(!s.is_empty())),
                // An exact container is true when it holds anything
                // (`bool(items)`, as `if items:` reads it).
                Object::Bytes(b) => Some(Object::Bool(!b.is_empty())),
                Object::Tuple(t) => Some(Object::Bool(!t.is_empty())),
                Object::List(l) => Some(Object::Bool(!l.try_borrow().ok()?.is_empty())),
                Object::Dict(d) => Some(Object::Bool(!d.try_borrow().ok()?.is_empty())),
                Object::Set(s) => Some(Object::Bool(!s.try_borrow().ok()?.is_empty())),
                Object::FrozenSet(s) => Some(Object::Bool(s.iter().next().is_some())),
                _ => None,
            };
        }
        // `float(x)` and `int(x)` of a plain number or a well-formed `str`
        // (a malformed one raises through the full constructor).
        if Rc::ptr_eq(cls, &bt.float_) {
            return match args {
                [] => Some(Object::Float(0.0)),
                [Object::Float(f)] => Some(Object::Float(*f)),
                [Object::Int(i)] => Some(Object::Float(*i as f64)),
                // (One past a float's range raises through the full call.)
                [Object::Long(n)] => num_traits::ToPrimitive::to_f64(&**n)
                    .filter(|x| x.is_finite())
                    .map(Object::Float),
                [Object::Bool(b)] => Some(Object::Float(f64::from(*b))),
                [Object::Str(s)] => crate::builtins::parse_float_text(s).map(Object::Float),
                _ => None,
            };
        }
        if Rc::ptr_eq(cls, &bt.int_) {
            return match args {
                [] => Some(Object::Int(0)),
                [Object::Int(i)] => Some(Object::Int(*i)),
                // An `int` subclass's instance whose class keeps `int`'s own
                // `__int__` (`re`'s named opcode constants): its value, exact.
                [Object::Instance(inst)] => int_subclass_value(inst, bt),
                [Object::Bool(b)] => Some(Object::Int(i64::from(*b))),
                // (An exact big `int` is its own value.)
                [Object::Long(_)] => Some(args[0].clone()),
                // Truncated toward zero, inside the machine range.
                [Object::Float(f)] if f.is_finite() && f.abs() < 9.0e18 => {
                    Some(Object::Int(*f as i64))
                }
                [Object::Str(text)] => decimal_i64(text)
                    .map(Object::Int)
                    .or_else(|| big_from_digits(text, 10)),
                [Object::Str(text), Object::Int(base)] => int_of_digits(text, *base),
                _ => None,
            };
        }
        // `super(C, obj)` whose receiver passes the plain check (a failing
        // one, or a duck-typed `__class__`, goes the full way).
        if Rc::ptr_eq(cls, &bt.super_) {
            let [Object::Type(class), receiver] = args else {
                return None;
            };
            let receiver_class = crate::builtins::supercheck(class, receiver).ok()?;
            return Some(crate::builtins::build_super_proxy(
                cls.clone(),
                class.clone(),
                receiver.clone(),
                receiver_class,
            ));
        }
        // `str(x)` of an instance that renders with no code run (a `str`,
        // `int` or `float` subclass's payload, an enum member's name), as
        // `Interpreter::do_str_call` answers.
        if Rc::ptr_eq(cls, &bt.str_) {
            return match args {
                [Object::Str(_)] => Some(args[0].clone()),
                [Object::Instance(inst)] => Interpreter::quick_str(inst),
                // `str(data, "utf-8")`: `data.decode(...)`'s plain codecs
                // (what doesn't decode raises in the full constructor).
                [Object::Bytes(_) | Object::ByteArray(_) | Object::MemoryView(_), Object::Str(_)]
                | [Object::Bytes(_) | Object::ByteArray(_) | Object::MemoryView(_), Object::Str(_), Object::Str(_)] => {
                    crate::builtins::bytes_decode_leaf(args)?.ok()
                }
                _ => None,
            };
        }
        // `type(x)`: the object's class (`b_type`'s one-argument form).
        if Rc::ptr_eq(cls, &bt.type_) {
            return match args {
                [x] => Some(Object::Type(crate::builtins::class_of(x))),
                _ => None,
            };
        }
        // `weakref.ref(x)` and `weakref.ref(x, callback)`.
        if let [target, callback @ ..] = args {
            if callback.len() <= 1 && crate::stdlib::weakref_real::is_ref_type(cls) {
                return crate::stdlib::weakref_real::ref_pure(target, callback.first());
            }
        }
        // `dict(d)` of an exact dict, and `dict(zip(xs, ys))` of plain
        // sequences with simple keys.
        if let [src] = args {
            if Rc::ptr_eq(cls, &bt.dict_) {
                if crate::stdlib::tracemalloc_real::is_tracking()
                    || crate::gc_trace::auto_collect_due()
                {
                    return None;
                }
                let data = match src {
                    // SAFETY: a read between two instructions (cloning runs no
                    // code).
                    Object::Dict(d) => unsafe { d.peek() }?.clone(),
                    Object::LazyIter(l) => dict_from_zip_pure(l)?,
                    _ => return None,
                };
                let obj = Object::Dict(Rc::new(crate::sync::RefCell::new(data)));
                crate::gc_trace::track(&obj);
                return Some(obj);
            }
        }
        // `bytes(n)`, `bytes(b)`, `bytearray(n)` and `bytearray(b)` of a small
        // count or an exact `bytes` or `bytearray` (a copy that runs no code).
        let bytes = Rc::ptr_eq(cls, &bt.bytes_);
        if bytes || Rc::ptr_eq(cls, &bt.bytearray_) {
            let data = match args {
                [] => Vec::new(),
                [Object::Int(n)] if (0..=1 << 16).contains(n) => vec![0; *n as usize],
                // (An exact `bytes` is its own copy.)
                [Object::Bytes(_)] if bytes => return Some(args[0].clone()),
                // (A `bytearray`'s bytes go straight into the new `bytes`.)
                [Object::ByteArray(b)] if bytes => {
                    return Some(Object::new_bytes(&b.try_borrow().ok()?[..]));
                }
                // (Likewise a live contiguous view's.)
                [Object::MemoryView(mv)] if bytes && !mv.released.get() && mv.is_c_contiguous() => {
                    return Some(mv.with_bytes(|run| Object::new_bytes(run)));
                }
                [Object::Bytes(b)] => b.to_vec(),
                [Object::ByteArray(b)] => b.try_borrow().ok()?.clone(),
                // `bytes([1, 2, 3])`: a list, tuple or range of plain byte
                // values, packed in place (anything else among the items is
                // the full constructor's to convert or refuse).
                [src @ (Object::List(_) | Object::Tuple(_) | Object::Range(_))] => {
                    crate::builtins::bytes_of_plain_ints(src)?
                }
                // `bytes(text, "utf-8")`: `text.encode(...)`'s plain codecs,
                // every character encodable (anything else, the full
                // constructor's).
                [Object::Str(_), Object::Str(_)]
                | [Object::Str(_), Object::Str(_), Object::Str(_)] => {
                    match crate::builtins::str_encode_leaf(args)?.ok()? {
                        v @ Object::Bytes(_) if bytes => return Some(v),
                        Object::Bytes(b) => b.to_vec(),
                        _ => return None,
                    }
                }
                // (A `str` subclass's object encodes as its text.)
                [Object::Instance(s), Object::Str(_), ..] if args.len() <= 3 => {
                    let text @ Object::Str(_) = s.native.get()? else {
                        return None;
                    };
                    let mut own = args.to_vec();
                    own[0] = text.clone();
                    return builtin_ctor_arms(cls, &own);
                }
                // (An `int` subclass's instance is a count: its value's.)
                [Object::Instance(inst)] if matches!(inst.native.get(), Some(Object::Int(_))) => {
                    let n @ Object::Int(0..=65536) = inst.native.get()? else {
                        return None;
                    };
                    let sub = inst.cls_raw();
                    let count = sub.memo_verdict(crate::types::Verdict::BytesPlain, "int", || {
                        ["__bytes__", "__buffer__"]
                            .iter()
                            .all(|name| sub.lookup(name).is_none())
                    });
                    return if count {
                        builtin_ctor_arms(cls, std::slice::from_ref(n))
                    } else {
                        None
                    };
                }
                // `bytes(a)` of an `array`: its buffer's bytes; of another
                // container's instance that is neither a number nor made
                // into bytes by a method of its own, what it holds.
                [x @ Object::Instance(inst)] => match crate::stdlib::struct_mod::array_bytes(x) {
                    Some(data) => data,
                    None => {
                        let cls = inst.cls_raw();
                        let plain = cls.memo_verdict(crate::types::Verdict::BytesPlain, "", || {
                            ["__bytes__", "__index__", "__buffer__"]
                                .iter()
                                .all(|name| cls.lookup(name).is_none())
                        });
                        if !plain || matches!(inst.native.get(), Some(Object::Str(_))) {
                            return None;
                        }
                        crate::builtins::bytes_of_items(&source_items(x)?)?
                    }
                },
                [x @ (Object::Set(_)
                | Object::FrozenSet(_)
                | Object::Dict(_)
                | Object::DictView(_))] => crate::builtins::bytes_of_items(&source_items(x)?)?,
                _ => return None,
            };
            return Some(if bytes {
                Object::new_bytes(data)
            } else {
                Object::new_bytearray(data)
            });
        }
        // `types.MethodType(func, obj)`: `func` bound to `obj`, as the full
        // constructor binds it.
        if Rc::ptr_eq(cls, &bt.method_) {
            return match args {
                [func, obj] => Some(Object::BoundMethod(Rc::new(
                    crate::object::BoundMethod::py_method(obj.clone(), func.clone()),
                ))),
                _ => None,
            };
        }
    }
    // `set()`, `dict()`, `list()`, `tuple()`: an empty one (a container
    // tracked like the builtins' own, unless that would start a collection).
    if args.is_empty() {
        if Rc::ptr_eq(cls, &bt.tuple_) {
            return Some(Object::new_tuple(Vec::new()));
        }
        let obj = if Rc::ptr_eq(cls, &bt.set_) {
            Object::new_set()
        } else if Rc::ptr_eq(cls, &bt.dict_) {
            Object::new_dict()
        } else if Rc::ptr_eq(cls, &bt.list_) {
            Object::new_list(Vec::new())
        } else {
            return None;
        };
        if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due() {
            return None;
        }
        crate::gc_trace::track(&obj);
        return Some(obj);
    }
    // `tuple(xs)` and `list(xs)` of an exact list or tuple: a copy of its
    // items (an exact tuple is its own tuple), with nothing to iterate.
    // (`tuple(d)`, `tuple(d.values())`, `tuple(s)`: an exact dict's,
    // view's or set's contents, read where they lie.)
    if let [src @ (Object::Dict(_) | Object::Set(_) | Object::FrozenSet(_) | Object::DictView(_))] =
        args
    {
        if Rc::ptr_eq(cls, &bt.tuple_) {
            if crate::stdlib::tracemalloc_real::is_tracking() {
                return None;
            }
            return Some(Object::new_tuple(plain_contents(src)?));
        }
    }
    // (`tuple(range(n))`: a range of machine ints.)
    if let [Object::Range(r)] = args {
        if Rc::ptr_eq(cls, &bt.tuple_) {
            if crate::stdlib::tracemalloc_real::is_tracking() {
                return None;
            }
            return Some(Object::new_tuple(crate::object::range_int_list(
                r,
                1 << 20,
            )?));
        }
    }
    if let [src @ (Object::List(_) | Object::Tuple(_))] = args {
        if Rc::ptr_eq(cls, &bt.tuple_) {
            return match src {
                Object::Tuple(_) => Some(src.clone()),
                // SAFETY: a read between two instructions (cloning runs no
                // code).
                Object::List(l) => Some(Object::tuple_from_slice(unsafe { l.peek() }?)),
                _ => None,
            };
        }
        if Rc::ptr_eq(cls, &bt.list_) {
            if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due()
            {
                return None;
            }
            let items = match src {
                Object::Tuple(t) => crate::object::cloned_vec(t),
                // SAFETY: as above.
                Object::List(l) => crate::object::cloned_vec(unsafe { l.peek() }?),
                _ => return None,
            };
            let obj = Object::new_list(items);
            crate::gc_trace::track(&obj);
            return Some(obj);
        }
    }
    // `list(it)` and `tuple(it)` of a native adapter whose whole drain
    // runs no code (`filter(None, xs)`, `map` of a leaf builtin over a
    // list, `enumerate(xs)`): its items at once, as the general drain
    // would take them, with no lane between.
    if let [src @ (Object::LazyIter(_) | Object::Iter(_))] = args {
        let is_list = Rc::ptr_eq(cls, &bt.list_);
        if is_list || Rc::ptr_eq(cls, &bt.tuple_) {
            if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due()
            {
                return None;
            }
            let items = match src {
                Object::LazyIter(l) => lazy_collect(l, true)?,
                _ => enumerate_seq_collect(src)?,
            };
            if !is_list {
                return Some(Object::new_tuple(items));
            }
            let obj = Object::new_list(items);
            crate::gc_trace::track(&obj);
            return Some(obj);
        }
    }
    // The native instances whose items collect with no code run, as the
    // core loop's lane collects them (`list(struct.iter_unpack(f, b))`,
    // `list(arr)`, `tuple(dq)`): at once, with no lane between.
    if let [src @ Object::Instance(_)] = args {
        let is_list = Rc::ptr_eq(cls, &bt.list_);
        if is_list || Rc::ptr_eq(cls, &bt.tuple_) {
            if crate::stdlib::tracemalloc_real::is_tracking() || crate::gc_trace::auto_collect_due()
            {
                return None;
            }
            let items = crate::stdlib::struct_mod::unpack_iter_items(src)
                .or_else(|| crate::stdlib::struct_mod::array_items(src))
                .or_else(|| crate::stdlib::collections_native::deque_items(src))
                .or_else(|| plain_contents(src))?;
            if !is_list {
                return Some(Object::new_tuple(items));
            }
            let obj = Object::new_list(items);
            crate::gc_trace::track(&obj);
            return Some(obj);
        }
    }
    // `float(x)`, `bool(x)` and `str(x)` of a plain scalar (an int's float
    // is correctly rounded, as `int.__float__` is).
    if let [x] = args {
        if Rc::ptr_eq(cls, &bt.float_) {
            return match x {
                Object::Int(i) => Some(Object::Float(*i as f64)),
                Object::Float(f) => Some(Object::Float(*f)),
                Object::Bool(b) => Some(Object::Float(f64::from(u8::from(*b)))),
                _ => None,
            };
        }
        if Rc::ptr_eq(cls, &bt.str_) {
            return match x {
                Object::Int(i) => Some(Object::from_str(i.to_string())),
                // (At most 128 bits: no more digits than any limit allows.)
                Object::Long(n) => {
                    let mut text = [0u8; crate::object::SMALL_DECIMAL];
                    crate::object::small_bigint_decimal(n, &mut text).map(Object::from_str)
                }
                Object::Str(_) => Some(x.clone()),
                Object::Bool(b) => Some(Object::from_static(if *b { "True" } else { "False" })),
                _ => None,
            };
        }
    }
    // `slice(stop)`, `slice(start, stop)` and `slice(start, stop, step)`
    // of ints and `None`s: the slice object, which holds them as they are.
    if Rc::ptr_eq(cls, &bt.slice_)
        && (1..=3).contains(&args.len())
        && args
            .iter()
            .all(|a| matches!(a, Object::Int(_) | Object::None))
    {
        let part = |i: usize| args.get(i).cloned().unwrap_or(Object::None);
        let (start, stop, step) = match args.len() {
            1 => (Object::None, part(0), Object::None),
            _ => (part(0), part(1), part(2)),
        };
        return Some(Object::Slice(Rc::new(crate::object::PySlice {
            start,
            stop,
            step,
        })));
    }
    // `set(xs)` and `frozenset(xs)` of an exact set, list, tuple, dict or
    // view (see `plain_set_ctor`).
    if let [src] = args {
        let frozen = Rc::ptr_eq(cls, &bt.frozenset_);
        if frozen || Rc::ptr_eq(cls, &bt.set_) {
            return plain_set_ctor(src, frozen);
        }
    }
    // `int(x)` of an exact int, bool, or a finite float whose truncation
    // fits a machine word.
    if let [x @ (Object::Int(_) | Object::Bool(_) | Object::Float(_))] = args {
        if !Rc::ptr_eq(cls, &bt.int_) {
            return None;
        }
        return match x {
            Object::Int(i) => Some(Object::Int(*i)),
            Object::Bool(b) => Some(Object::Int(i64::from(*b))),
            Object::Float(f) => {
                let t = f.trunc();
                // (Both bounds are exact powers of two as floats.)
                (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0)
                    .contains(&t)
                    .then(|| Object::Int(t as i64))
            }
            _ => None,
        };
    }
    // `int(text, base)` of a plain ASCII literal: an optional sign, and
    // digits of an explicit base, or of the base a `0x`/`0o`/`0b` prefix
    // names for base 0 (where a decimal literal can't have a leading
    // zero). Underscores, spaces, and anything that would raise or not fit
    // a machine word take the full path.
    // (Another class's pair, `enumerate(text, 1)` say, goes on below.)
    if let ([Object::Str(text), Object::Int(base)], true) = (args, Rc::ptr_eq(cls, &bt.int_)) {
        let t: &str = text.as_ref();
        let (neg, body) = match t.as_bytes().first() {
            Some(b'-') => (true, &t[1..]),
            Some(b'+') => (false, &t[1..]),
            _ => (false, t),
        };
        let (radix, digits) = match *base {
            0 => match body.as_bytes() {
                [b'0', b'x' | b'X', ..] => (16, &body[2..]),
                [b'0', b'o' | b'O', ..] => (8, &body[2..]),
                [b'0', b'b' | b'B', ..] => (2, &body[2..]),
                [b'0', rest @ ..] if rest.iter().all(|&c| c == b'0') => (10, body),
                [b'0', ..] => return None,
                _ => (10, body),
            },
            b @ 2..=36 => (b as u32, body),
            _ => return None,
        };
        if digits.is_empty()
            || digits.len() > 15
            || !digits.bytes().all(|c| char::from(c).is_digit(radix))
        {
            return None;
        }
        let v = i64::from_str_radix(digits, radix).ok()?;
        return Some(Object::Int(if neg { -v } else { v }));
    }
    // `int(text)` and `float(text)` of a plain ASCII literal (an optional
    // sign and digits; for a float, also a point and an exponent). Any
    // other text, including one that would raise, takes the full path.
    if let [Object::Str(text)] = args {
        let t = text.as_ref();
        if Rc::ptr_eq(cls, &bt.int_) {
            let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
            if !digits.is_empty()
                && digits.len() <= 18
                && digits.bytes().all(|c| c.is_ascii_digit())
            {
                return t.parse::<i64>().ok().map(Object::Int);
            }
            return None;
        }
        if Rc::ptr_eq(cls, &bt.float_) {
            let ok = !t.is_empty()
                && t.len() <= 64
                && t.bytes().any(|c| c.is_ascii_digit())
                && t.bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-'));
            return if ok {
                t.parse::<f64>().ok().map(Object::Float)
            } else {
                None
            };
        }
    }
    let native = |o: &Object| {
        matches!(
            o,
            Object::List(_)
                | Object::Tuple(_)
                | Object::Str(_)
                | Object::Range(_)
                | Object::Iter(_)
                | Object::Dict(_)
                | Object::Set(_)
                | Object::FrozenSet(_)
                | Object::Bytes(_)
        )
    };
    if Rc::ptr_eq(cls, &bt.enumerate_) {
        return match args {
            [x] | [x, Object::Int(_)] if native(x) => crate::builtins::b_enumerate(args).ok(),
            // A native adapter or a generator, its own iterator
            // (`enumerate(zip(xs, ys))`): the lazy `enumerate` over it, as
            // the full constructor builds it.
            [src @ (Object::LazyIter(_) | Object::Generator(_))] => {
                Some(lazy(LazyIterKind::Enumerate {
                    source: src.clone(),
                    count: 0,
                    count_big: None,
                }))
            }
            [src @ (Object::LazyIter(_) | Object::Generator(_)), Object::Int(start)] => {
                Some(lazy(LazyIterKind::Enumerate {
                    source: src.clone(),
                    count: *start,
                    count_big: None,
                }))
            }
            // Another container: over its iterator.
            [x, start @ ..] if matches!(start, [] | [Object::Int(_)]) => {
                let count = match start {
                    [Object::Int(n)] => *n,
                    _ => 0,
                };
                match pure_iter(x)? {
                    it @ Object::Iter(_) => {
                        crate::builtins::b_enumerate(&[it, Object::Int(count)]).ok()
                    }
                    source => Some(lazy(LazyIterKind::Enumerate {
                        source,
                        count,
                        count_big: None,
                    })),
                }
            }
            _ => None,
        };
    }
    if Rc::ptr_eq(cls, &bt.reversed_) {
        return match args {
            [Object::List(_)
            | Object::Tuple(_)
            | Object::Range(_)
            | Object::Dict(_)
            | Object::Str(_)
            | Object::Bytes(_)
            | Object::ByteArray(_)
            | Object::MappingProxy(_)
            | Object::MemoryView(_)
            | Object::DictView(_)] => crate::builtins::b_reversed(args).ok(),
            [v @ Object::Instance(_)] => instance_reversed(v),
            _ => None,
        };
    }
    None
}

// ---------------------------------------------------------------------------
// Pure fast halves of the iteration builtins (the dispatch loop's leaf
// calls): each serves the argument shapes whose result needs no Python
// code and no error, and declines (`None`) everything else, which then
// takes the builtin's full path untouched.
// ---------------------------------------------------------------------------

/// `iter(x)` of a native container or an iterator, and `iter(f, sentinel)`
/// of a callable (a `callable_iterator`; testing `f` runs no code).
pub(crate) fn iter_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    if let [f, sentinel] = args {
        return crate::builtins::object_is_callable(f)
            .then(|| Ok(callable_iter(f.clone(), sentinel.clone())));
    }
    let [x] = args else {
        return None;
    };
    Some(Ok(match x {
        Object::Iter(_) | Object::LazyIter(_) | Object::Generator(_) => x.clone(),
        Object::List(_)
        | Object::Tuple(_)
        | Object::Str(_)
        | Object::Range(_)
        | Object::Dict(_)
        | Object::DictView(_)
        | Object::MappingProxy(_)
        | Object::Set(_)
        | Object::FrozenSet(_)
        | Object::Bytes(_) => Object::Iter(Rc::new(RefCell::new(x.make_iter().ok()?))),
        Object::Instance(_) | Object::ByteArray(_) | Object::MemoryView(_) => pure_iter(x)?,
        _ => return None,
    }))
}

/// The items `min`/`max`/`sum`/`any`/`all` scan: the positional
/// arguments, or a single list or tuple argument's items.
fn scan_items(args: &[Object], multi: bool) -> Option<std::borrow::Cow<'_, [Object]>> {
    use std::borrow::Cow;
    match args {
        // (Read where they are: the scan runs no code, so a list's plain
        // view outlives nothing that could change it.)
        [Object::Tuple(t)] => Some(Cow::Borrowed(&t[..])),
        // SAFETY: as above; the view ends with the scan.
        [Object::List(l)] => Some(Cow::Borrowed(unsafe { l.peek() }?)),
        [_] => None,
        // (The arguments themselves, read where they are.)
        _ if multi && args.len() > 1 => Some(Cow::Borrowed(args)),
        _ => None,
    }
}

/// `min(...)`/`max(...)` over plain ints, floats, or strs of one kind
/// (CPython's rich-comparison loop: a strict comparison keeps the first
/// extremum).
fn min_max_fast(args: &[Object], want_max: bool) -> Option<Result<Object, RuntimeError>> {
    // (A non-empty byte string's or buffer's extreme byte; an empty one
    // raises on the full path.)
    let extreme = |b: &[u8]| {
        let x = if want_max {
            b.iter().max()
        } else {
            b.iter().min()
        };
        x.map(|&x| Ok(Object::Int(i64::from(x))))
    };
    match args {
        // `max(a, b)` of two ints or two floats (NaNs ordered as the scan
        // below orders them: the first wins unless the second compares
        // greater), with no list of items gathered.
        [x @ Object::Int(a), y @ Object::Int(b)] => {
            let second = if want_max { b > a } else { b < a };
            return Some(Ok(if second { y.clone() } else { x.clone() }));
        }
        [x @ Object::Float(a), y @ Object::Float(b)] => {
            let second = if want_max { b > a } else { b < a };
            return Some(Ok(if second { y.clone() } else { x.clone() }));
        }
        [Object::Bytes(b)] => return extreme(b),
        // SAFETY: a read of the bytes, ended with the scan.
        [Object::ByteArray(b)] => return extreme(unsafe { b.peek() }?),
        [Object::Instance(_), Object::Instance(_)] => return min_max_leaf(args, want_max),
        _ => {}
    }
    let items = match (scan_items(args, true), args) {
        (Some(items), _) => items,
        // A string's extreme character, and what any other container's
        // iteration yields.
        (None, [Object::Str(s)]) => return extreme_char(s, want_max).map(Ok),
        (None, [x]) => std::borrow::Cow::Owned(source_items(x)?),
        _ => return None,
    };
    if items
        .iter()
        .all(|x| matches!(x, Object::Instance(i) if i.native.get().is_none()))
    {
        return min_max_leaf(&items, want_max);
    }
    let (first, rest) = items.split_first()?;
    // Ints, big ints and `int` subclasses that keep `int`'s ordering
    // (`re`'s `min(hi, MAXWIDTH)`, its widths against `1 << 64`): by value,
    // the first of equal ones winning.
    if items
        .iter()
        .any(|x| matches!(x, Object::Instance(_) | Object::Long(_)))
    {
        return min_max_integers(&items, want_max)
            .or_else(|| min_max_plain(&items, want_max))
            .map(Ok);
    }
    let mut best = first;
    match first {
        Object::Int(_) if rest.iter().all(|x| matches!(x, Object::Int(_))) => {
            for x in rest {
                let (Object::Int(a), Object::Int(b)) = (x, best) else {
                    return None;
                };
                if (want_max && a > b) || (!want_max && a < b) {
                    best = x;
                }
            }
        }
        // Ints and floats mixed (see the float arm).
        Object::Int(_) => {
            for x in rest {
                let (Some(a), Some(b)) = (exact_f64(x), exact_f64(best)) else {
                    return None;
                };
                if (want_max && a > b) || (!want_max && a < b) {
                    best = x;
                }
            }
        }
        Object::Float(_) => {
            for x in rest {
                // An int among floats compares by its exact value: as a
                // float only while that's exact.
                let (Some(a), Some(b)) = (exact_f64(x), exact_f64(best)) else {
                    return None;
                };
                if (want_max && a > b) || (!want_max && a < b) {
                    best = x;
                }
            }
        }
        Object::Str(_) => {
            for x in rest {
                let (Object::Str(a), Object::Str(b)) = (x, best) else {
                    return None;
                };
                let (a, b): (&str, &str) = (a, b);
                if (want_max && a > b) || (!want_max && a < b) {
                    best = x;
                }
            }
        }
        // Anything else whose comparisons run no code (`min(pairs)`).
        _ => return min_max_plain(&items, want_max).map(Ok),
    }
    Some(Ok(best.clone()))
}

/// The greatest or least character of `s`, when it has any.
fn extreme_char(s: &str, want_max: bool) -> Option<Object> {
    let c = if s.is_ascii() {
        let b = s.bytes();
        char::from(if want_max { b.max() } else { b.min() }?)
    } else if want_max {
        s.chars().max()?
    } else {
        s.chars().min()?
    };
    Some(Object::from_char(c))
}

/// [`min_max_fast`] over values of any kind, each of whose comparisons
/// with the best so far runs no code: `None` at the first that might, or
/// that isn't defined.
fn min_max_plain(items: &[Object], want_max: bool) -> Option<Object> {
    let (first, rest) = items.split_first()?;
    let mut best = first;
    for x in rest {
        if beyond_plain(x, best, want_max)? {
            best = x;
        }
    }
    Some(best.clone())
}

/// Whether `a` is strictly beyond `b` (above it for `max`), when that
/// comparison runs no code.
fn beyond_plain(a: &Object, b: &Object, want_max: bool) -> Option<bool> {
    let op = if want_max {
        crate::CompareKind::Gt
    } else {
        crate::CompareKind::Lt
    };
    crate::plain_compare(a, b, op).or_else(|| Interpreter::native_kind_compare(a, b, op))
}

/// [`min_max_fast`] over integers: machine ints, big ints, and instances
/// of `int` subclasses that keep `int`'s ordering (see
/// `object::int_order_value`). `None` if any item is anything else.
fn min_max_integers(items: &[Object], want_max: bool) -> Option<Object> {
    use std::cmp::Ordering;
    enum Key<'a> {
        Small(i64),
        Big(&'a num_bigint::BigInt),
    }
    fn key(o: &Object) -> Option<Key<'_>> {
        match o {
            Object::Long(b) => Some(Key::Big(b)),
            _ => crate::object::int_order_value(o).map(Key::Small),
        }
    }
    let cmp = |a: &Key<'_>, b: &Key<'_>| match (a, b) {
        (Key::Small(x), Key::Small(y)) => x.cmp(y),
        (Key::Small(x), Key::Big(y)) => num_bigint::BigInt::from(*x).cmp(y),
        (Key::Big(x), Key::Small(y)) => (*x).cmp(&num_bigint::BigInt::from(*y)),
        (Key::Big(x), Key::Big(y)) => x.cmp(y),
    };
    let (first, rest) = items.split_first()?;
    let mut best = (first, key(first)?);
    for x in rest {
        let k = key(x)?;
        let ord = cmp(&k, &best.1);
        if (want_max && ord == Ordering::Greater) || (!want_max && ord == Ordering::Less) {
            best = (x, k);
        }
    }
    Some(best.0.clone())
}

/// `int(text, radix)` for plain digits of the radix (an optional sign,
/// surrounding ASCII whitespace) whose value is past a machine int: the
/// big value, built here once. The full constructor, which the arms above
/// otherwise leave such text to, tries the machine parse again at each of
/// its layers before it builds the same value (a UUID's 32 hex digits
/// cost 7,300 instructions that way). `None` for anything malformed, and
/// for decimal-like text past the conversion limit, which the full
/// constructor reports.
fn big_from_digits(text: &str, radix: u32) -> Option<Object> {
    let t = text.trim_matches(|c: char| c.is_ascii_whitespace());
    let (negative, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    // (Digits of the radix, or the text is the full constructor's to
    // reject: `int("x12")` in a `try` is an everyday test, and it is tried
    // at each layer that reaches these arms.)
    if digits.is_empty() || !digits.bytes().all(|b| (b as char).is_digit(radix)) {
        return None;
    }
    big_of_digits(negative, digits, radix)
}

/// [`big_from_digits`] of digits that are all the radix's, at least one.
fn big_of_digits(negative: bool, digits: &str, radix: u32) -> Option<Object> {
    if !radix.is_power_of_two() {
        let max = crate::stdlib::sys::int_max_str_digits();
        if max > 0 && digits.len() > max as usize {
            return None;
        }
    }
    if radix == 16 {
        if let Some(v) = crate::builtins::int_from_plain_hex(digits.as_bytes()) {
            return if negative {
                v.as_bigint().map(|v| Object::int_from_bigint(-v))
            } else {
                Some(v)
            };
        }
    }
    if radix == 10 {
        if let Some(v) = crate::builtins::int_from_plain_decimal(negative, digits.as_bytes()) {
            return Some(v);
        }
    }
    let big = num_bigint::BigInt::parse_bytes(digits.as_bytes(), radix)?;
    Some(Object::int_from_bigint(if negative { -big } else { big }))
}

/// `int(text, base)` of plain digits of the base: an optional sign, the
/// base's prefix (`0x1f` of 16 or 0) and surrounding ASCII whitespace with
/// them. `None` for an underscore, for anything malformed, and for what the
/// full constructor limits.
fn int_of_digits(text: &str, base: i64) -> Option<Object> {
    // (Hex digits and nothing else, of any width: read once.)
    if base == 16 {
        if let Some(v) = crate::builtins::int_from_plain_hex(text.as_bytes()) {
            return Some(v);
        }
    }
    let t = text.trim_matches(|c: char| c.is_ascii_whitespace());
    let (negative, t) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    // (`0b1` is a number of base 16 too: a prefix counts for its own base.)
    let prefixed = match (t.as_bytes(), base) {
        ([b'0', b'x' | b'X', ..], 0 | 16) => 16,
        ([b'0', b'o' | b'O', ..], 0 | 8) => 8,
        ([b'0', b'b' | b'B', ..], 0 | 2) => 2,
        _ => 0,
    };
    let (radix, digits) = if prefixed != 0 {
        (prefixed, &t[2..])
    } else if base == 0 {
        // (`010` is no number, and `00` is.)
        if t.len() > 1 && t.starts_with('0') {
            return None;
        }
        (10, t)
    } else {
        (
            u32::try_from(base).ok().filter(|b| (2..=36).contains(b))?,
            t,
        )
    };
    if digits.is_empty() || !digits.bytes().all(|b| (b as char).is_digit(radix)) {
        return None;
    }
    // (Digits enough to pass 64 bits skip the machine parse, which would
    // read them all to find that out.)
    if digits.len() as u32 <= 64 / radix.ilog2() {
        if let Ok(v) = i64::from_str_radix(digits, radix) {
            return Some(Object::Int(if negative { -v } else { v }));
        }
    }
    big_of_digits(negative, digits, radix)
}

/// `int(text)` for plain decimal text (ASCII digits, an optional sign,
/// surrounding ASCII whitespace) that fits a machine int; `None` for
/// anything else, which the full constructor parses (or rejects).
fn decimal_i64(text: &str) -> Option<i64> {
    let t = text.trim_matches(|c: char| c.is_ascii_whitespace());
    let digits = t.strip_prefix(['+', '-']).unwrap_or(t);
    if digits.is_empty() || digits.len() > 18 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse().ok()
}

/// A float's value, or a machine int's when a float holds it exactly
/// (so comparing the two is comparing the numbers).
fn exact_f64(x: &Object) -> Option<f64> {
    match x {
        Object::Float(f) => Some(*f),
        Object::Int(i) if i.unsigned_abs() <= 1 << 53 => Some(*i as f64),
        _ => None,
    }
}

/// `round(x[, n])` of a plain number with a plain `int` (or no) digit
/// count: the builtin's own arithmetic, which runs no code for these.
pub(crate) fn round_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let num = |o: &Object| matches!(o, Object::Int(_) | Object::Float(_) | Object::Bool(_));
    match args {
        [x] | [x, Object::None] if num(x) => Some(crate::builtins::b_round(args)),
        [x, Object::Int(_)] if num(x) => Some(crate::builtins::b_round(args)),
        // A natively served value's own `__round__` (a `Decimal`'s),
        // where it runs no Python code.
        [Object::Instance(i)] | [Object::Instance(i), Object::Int(_)] => {
            if let Some(payload) = crate::Interpreter::number_kept(i, "__round__") {
                return match args {
                    [_, digits] => round_fast(&[payload.clone(), digits.clone()]),
                    _ => round_fast(std::slice::from_ref(payload)),
                };
            }
            crate::Interpreter::native_num_leaf(i, 3, "__round__")?(args)
        }
        _ => None,
    }
}

/// `repr(x)` of a value whose repr runs no code: a native scalar or a
/// `str`.
pub(crate) fn repr_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [x @ (Object::Int(_)
        | Object::Float(_)
        | Object::Bool(_)
        | Object::None
        | Object::Str(_))] => Some(Ok(Object::from_str(x.repr()))),
        _ => None,
    }
}

/// `ascii(x)` of such a value: its repr, the characters past ASCII of a
/// `str` escaped.
pub(crate) fn ascii_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [x @ (Object::Int(_) | Object::Float(_) | Object::Bool(_) | Object::None)] => {
            Some(Ok(Object::from_str(x.repr())))
        }
        [x @ Object::Str(s)] if s.is_ascii() => Some(Ok(Object::from_str(x.repr()))),
        [x @ Object::Str(_)] => Some(Ok(Object::from_str(crate::ascii_value(x)))),
        _ => None,
    }
}

/// `list.sort()` with no arguments of a list whose comparisons run no
/// code (see [`sort_plain`]): sorted in place.
pub(crate) fn list_sort_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::List(l)] = args else {
        return None;
    };
    let mut v = l.try_borrow_mut().ok()?;
    Some(sort_plain(&mut v, false)?.map(|()| Object::None))
}

/// `list.sort(*, key=None, reverse=...)`'s keyword half (see
/// `leaf_builtins::register_fast_kw`): the receiver, then `key` and
/// `reverse`, each `Unbound` when the call left it out. Only no key, and a
/// `bool` or `int` flag, of a list `list_sort_fast` sorts.
pub(crate) fn list_sort_kw_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::List(l), key, reverse] = args else {
        return None;
    };
    let reverse = plain_sort_flag(reverse)?;
    let mut v = l.try_borrow_mut().ok()?;
    Some(sort_maybe_keyed(&mut v, key, reverse)?.map(|()| Object::None))
}

/// `sorted(iterable, /, *, key=None, reverse=...)`'s keyword half, as
/// [`list_sort_kw_fast`] for a list's or tuple's items: a new list.
pub(crate) fn sorted_kw_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [iterable, key, reverse] = args else {
        return None;
    };
    let reverse = plain_sort_flag(reverse)?;
    // (Each copied whole, as `cloned_refs_vec` copies.)
    use crate::object::cloned_refs_vec as gather;
    let mut v = match iterable {
        Object::List(l) => crate::object::cloned_vec(&l.try_borrow().ok()?),
        Object::Tuple(t) => crate::object::cloned_vec(t),
        // A dict's keys, or a view's keys, values or `(key, value)` items,
        // in the dict's order (cloning them runs no code).
        Object::Dict(d) => {
            let d = d.try_borrow().ok()?;
            gather(d.len(), d.keys().map(|k| &k.0))
        }
        Object::DictView(view) => {
            let d = view.dict.try_borrow().ok()?;
            match view.kind {
                crate::object::DictViewKind::Keys => gather(d.len(), d.keys().map(|k| &k.0)),
                crate::object::DictViewKind::Values => gather(d.len(), d.values()),
                crate::object::DictViewKind::Items => item_pairs(d.len(), d.iter()),
            }
        }
        _ => return None,
    };
    Some(sort_maybe_keyed(&mut v, key, reverse)?.map(|()| {
        let obj = Object::new_list(v);
        crate::gc_trace::track(&obj);
        obj
    }))
}

/// The direction a keyword sort runs in (`None` for a flag whose truth
/// could run code).
fn plain_sort_flag(reverse: &Object) -> Option<bool> {
    match *reverse {
        Object::Unbound => Some(false),
        Object::Bool(b) => Some(b),
        Object::Int(i) => Some(i != 0),
        _ => None,
    }
}

/// [`sort_plain`] of `v`, or with `key` (not `None`) a key function whose
/// keys compute without running code (see [`native_sort_keys`]), the items
/// sorted by those keys as CPython's `list.sort` decorates them. `None`, `v`
/// untouched, for anything else.
fn sort_maybe_keyed(
    v: &mut [Object],
    key: &Object,
    reverse: bool,
) -> Option<Result<(), RuntimeError>> {
    if matches!(key, Object::Unbound | Object::None) {
        return sort_plain(v, reverse);
    }
    let keys = native_sort_keys(v, key)?;
    let kind = plain_kind(&keys)?;
    // (Int or str keys: the order sorted as compact pairs, then applied.)
    if sort_permuted(v, &keys, kind, reverse).is_some() {
        return Some(Ok(()));
    }
    // Each item moves beside its key (its slot left `None`) and back after.
    let mut pairs: Vec<(Object, Object)> = Vec::with_capacity(v.len());
    for (k, item) in keys.into_iter().zip(v.iter_mut()) {
        pairs.push((k, std::mem::replace(item, Object::None)));
    }
    if reverse {
        pairs.reverse();
    }
    let sorted = sort_by_kind(&mut pairs, kind, |p| &p.0);
    if reverse {
        pairs.reverse();
    }
    // (The keys are plain values, and the slots hold `None`: what drops here
    // runs no code.)
    for (slot, (_, item)) in v.iter_mut().zip(pairs) {
        *slot = item;
    }
    Some(sorted)
}

/// Sort `v` stably by `keys` (all exact ints, [`plain_kind`] 1, or all
/// exact strs, kind 0), descending for `reverse` with equal keys still in
/// their first order, as CPython's reversed sort leaves them: the pairs
/// of each key and its item's place sorted (the place breaking ties, which
/// makes the order unique, so an unstable sort gives the stable one), and
/// the items then moved to their places. `None`, nothing moved, for any
/// other kind. Comparing runs no code, and moving the items bitwise
/// neither.
fn sort_permuted(v: &mut [Object], keys: &[Object], kind: u8, reverse: bool) -> Option<()> {
    let n = v.len();
    if keys.len() != n || u32::try_from(n).is_err() {
        return None;
    }
    let order: Vec<u32> = match kind {
        1 => {
            let mut p = Vec::with_capacity(n);
            for (i, k) in keys.iter().enumerate() {
                let Object::Int(x) = k else { return None };
                p.push((*x, i as u32));
            }
            if reverse {
                p.sort_by_key(|e| std::cmp::Reverse(e.0));
            } else {
                p.sort_by_key(|e| e.0);
            }
            p.into_iter().map(|e| e.1).collect()
        }
        0 => {
            let mut p = Vec::with_capacity(n);
            for (i, k) in keys.iter().enumerate() {
                let Object::Str(x) = k else { return None };
                p.push((x.as_bytes(), i as u32));
            }
            if reverse {
                p.sort_by(|a, b| b.0.cmp(a.0));
            } else {
                p.sort_by(|a, b| a.0.cmp(b.0));
            }
            p.into_iter().map(|e| e.1).collect()
        }
        _ => return None,
    };
    let mut held: Vec<Object> = Vec::with_capacity(n);
    // SAFETY: the items move out bitwise into `held`'s room, and each slot
    // of `v` takes back the one `order` names: `order` is a permutation of
    // `0..n`, so every item lands once, and nothing between can panic.
    // `held` keeps length 0 and drops none of them.
    unsafe {
        std::ptr::copy_nonoverlapping(v.as_ptr(), held.as_mut_ptr(), n);
        for (i, &j) in order.iter().enumerate() {
            std::ptr::copy_nonoverlapping(held.as_ptr().add(j as usize), v.as_mut_ptr().add(i), 1);
        }
    }
    Some(())
}

/// Each item's key under `key` when computing it runs no code: `len` of a
/// string or built-in container, or an instance whose native `__call__`
/// has a leaf half (`itemgetter(1)`, `attrgetter("x")`). `None` for any
/// other key function, or an item it declines.
/// What a sort key reads from each item: the native getters' part, or a
/// lambda's (see [`crate::lambda_part`]).
fn part_key(key: &Object) -> Option<crate::PartShape> {
    match key {
        // (The class's native `__call__` by its per-version memo: three
        // walks of the class for it cost more than a short drain.)
        Object::Instance(inst) => Interpreter::getter_part(inst),
        Object::Function(f) => crate::lambda_part(f),
        _ => None,
    }
}

/// The index an `itemgetter(i)` or a `lambda x: x[i]` key reads from each
/// item (see [`part_key`]).
pub(crate) fn getter_index(key: &Object) -> Option<i64> {
    match part_key(key) {
        Some(crate::PartShape::Index(i)) => Some(i),
        _ => None,
    }
}

/// Whether `place` (see [`attr_field_place`]) is not `v`'s class's.
#[inline]
fn placed_miss(place: Option<&(Rc<TypeObject>, u64, usize)>, v: &Object) -> bool {
    match (place, v) {
        (Some((cls, ver, _)), Object::Instance(i)) => {
            !std::ptr::eq(i.cls_raw(), Rc::as_ptr(cls)) || cls.attr_version.peek() != *ver
        }
        (None, Object::Instance(_)) => true,
        _ => false,
    }
}

/// Where the plain instance `v` keeps the attribute `name` among its
/// class's shared names, when `getattr(v, name)` is that instance value
/// (the class supplies nothing for the name, as
/// `Interpreter::leaf_getattr_value` noted under the class's version):
/// the class, its version, and the position, at which every instance of
/// the class whose attributes are still split over those names holds the
/// attribute (see `PyInstance::split_field`).
fn attr_field_place(v: &Object, name: &str) -> Option<(Rc<TypeObject>, u64, usize)> {
    let Object::Instance(i) = v else { return None };
    let cls = i.cls_raw();
    if i.native.get().is_some()
        || cls.native_kind.get() != 0
        || !matches!(
            crate::instance_getattr_memo(cls, name),
            Some(crate::InstGetattrClass::Nothing | crate::InstGetattrClass::Shadowed)
        )
    {
        return None;
    }
    let idx = i.attr_position_str(name)? as usize;
    // SAFETY: a read that runs no code.
    unsafe { i.split_field(idx) }?;
    let cls = i.cls();
    let ver = cls.attr_version.get();
    Some((cls, ver, idx))
}

/// One part of each item of a run (see [`crate::part_value`]), an
/// attribute's place among the names its class shares remembered from item
/// to item (see [`attr_field_place`]).
pub(crate) struct PartRead {
    shape: crate::PartShape,
    place: Option<(Rc<TypeObject>, u64, usize)>,
    /// Whether an item was read already (a run of one learns no place).
    again: bool,
}

impl PartRead {
    pub(crate) fn new(shape: crate::PartShape) -> PartRead {
        PartRead {
            shape,
            place: None,
            again: false,
        }
    }

    /// `v`'s part; `None` for one the full call must read.
    #[inline]
    pub(crate) fn read(&mut self, v: &Object) -> Option<Object> {
        if let (Object::Instance(i), Some((cls, ver, idx))) = (v, &self.place) {
            if std::ptr::eq(i.cls_raw(), Rc::as_ptr(cls))
                && cls.attr_version.peek() == *ver
                && i.native.get().is_none()
            {
                // SAFETY: a read that runs no code, the value cloned out
                // at once.
                if let Some(v) = unsafe { i.split_field(*idx) } {
                    return Some(crate::clone_hot(v));
                }
            }
        }
        let r = crate::part_value(&self.shape, v)?;
        if let crate::PartShape::Attr(Object::Str(name)) = &self.shape {
            if std::mem::replace(&mut self.again, true) && placed_miss(self.place.as_ref(), v) {
                self.place = attr_field_place(v, name);
            }
        }
        Some(r)
    }
}

pub(crate) fn native_sort_keys(items: &[Object], key: &Object) -> Option<Vec<Object>> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: published by the enclosing VM frame on this thread; only its
    // tables are read.
    let interp = unsafe { &*ptr };
    let part = part_key(key);
    // `lambda p: (p.y, p.x)`: each item's tuple of parts, read natively
    // (an item whose part isn't settled so takes the full call's keys).
    if let Some(shape @ crate::PartShape::Tuple(_)) = &part {
        let mut keys = Vec::with_capacity(items.len());
        for item in items {
            keys.push(crate::part_value(shape, item)?);
        }
        return Some(keys);
    }
    // `itemgetter(i)` or `lambda x: x[i]` of tuples or lists: each item's
    // `i`th element.
    if let Some(crate::PartShape::Index(i)) = part {
        let at = |len: usize| {
            let k = if i < 0 { i + len as i64 } else { i };
            usize::try_from(k).ok().filter(|&k| k < len)
        };
        let mut keys = Vec::with_capacity(items.len());
        for item in items {
            keys.push(match item {
                Object::Tuple(t) => t.get(at(t.len())?)?.clone(),
                // SAFETY: a read that runs no code.
                Object::List(l) => {
                    let xs = unsafe { l.peek() }?;
                    xs.get(at(xs.len())?)?.clone()
                }
                _ => return None,
            });
        }
        return Some(keys);
    }
    // `lambda r: r["name"]` of exact dicts: each one's value for the key (a
    // miss is the full call's `KeyError`).
    if let Some(crate::PartShape::Key(k)) = &part {
        let probe = crate::object::LeafProbe::new(k)?;
        let mut keys = Vec::with_capacity(items.len());
        for item in items {
            let Object::Dict(d) = item else {
                return None;
            };
            // SAFETY: a read that runs no code.
            keys.push(unsafe { d.peek() }?.get(&probe)?.clone());
        }
        return Some(keys);
    }
    // `attrgetter(name)`: each item's attribute, as `getattr` reads it
    // natively; a `__slots__` member's straight from its laid-out place
    // once the class's first item has found it there.
    if let Some(crate::PartShape::Attr(name)) = part {
        let Object::Str(s) = &name else {
            return None;
        };
        let s: &str = s;
        // (And a plain instance's, from the place in its split dictionary
        // its class's first item found it at. Each class is looked up
        // once.)
        let mut keys = Vec::with_capacity(items.len());
        let mut slot: Option<(*const crate::types::TypeObject, usize)> = None;
        let mut place: Option<(*const crate::types::TypeObject, usize)> = None;
        let mut seen: *const crate::types::TypeObject = std::ptr::null();
        for item in items {
            if let (Object::Instance(inst), Some((cls, ix))) = (item, slot) {
                if std::ptr::eq(inst.cls_raw(), cls) {
                    // SAFETY: a read that runs no code.
                    let v = unsafe { inst.slots.peek() }
                        .and_then(|sl| sl.get_index(ix))
                        .filter(|(k, v)| {
                            matches!(&k.0, Object::Str(n) if { let n: &str = n; n == s })
                                && !matches!(v, Object::Unbound)
                        });
                    if let Some((_, v)) = v {
                        keys.push(v.clone());
                        continue;
                    }
                }
            }
            if let (Object::Instance(inst), Some((cls, at))) = (item, place) {
                if std::ptr::eq(inst.cls_raw(), cls) && inst.native.get().is_none() {
                    // SAFETY: a read that runs no code, cloned out.
                    if let Some(v) = unsafe { inst.split_field(at) } {
                        keys.push(v.clone());
                        continue;
                    }
                }
            }
            keys.push(crate::Interpreter::leaf_getattr_value(item, &name)?);
            if let Object::Instance(inst) = item {
                let cls = std::ptr::from_ref(inst.cls_raw());
                if !std::ptr::eq(cls, seen) {
                    seen = cls;
                    slot = crate::Interpreter::slot_member_position(inst, s).map(|ix| (cls, ix));
                    place = if slot.is_none() {
                        crate::Interpreter::split_member_place(inst, &name).map(|at| (cls, at))
                    } else {
                        None
                    };
                }
            }
        }
        return Some(keys);
    }
    let is_len =
        matches!(key, Object::Builtin(b) if Rc::as_ptr(b) as usize == interp.leaf_fns().len_ptr);
    // A builtin the leaf registry vouches runs no code (`abs`), or a bound
    // one over its receiver (`d.get`): its leaf half on each item.
    let leaf = match key {
        _ if is_len => None,
        Object::Builtin(b) => Some((b, None)),
        Object::BoundMethod(bm) if !bm.redispatch_descriptor => match &bm.function {
            Object::Builtin(b) => Some((b, Some(&bm.receiver))),
            _ => None,
        },
        _ => None,
    };
    if let Some((b, recv)) = leaf {
        if let Some(kind) = interp.leaf_call_kind(b) {
            // `key=d.__getitem__` or `key=d.get` of an exact dict
            // (`sorted(d, key=d.get)`): one view of its table, each item's
            // value found by the native probe.
            // (Or of a `Counter`, a `defaultdict` or another subclass, whose
            // `get`, and whose `__getitem__`'s hits, are its payload's.)
            let table = match recv {
                Some(Object::Dict(d)) => Some(d),
                Some(r @ Object::Instance(_)) => Interpreter::plain_dict_payload(r),
                _ => None,
            };
            if let Some(d) = table {
                let get = matches!(kind, LeafKind::DictGet);
                if get
                    || matches!(kind, LeafKind::Fast(f)
                        if f as usize == crate::builtins::dict_getitem_leaf as crate::leaf_builtins::Fast as usize)
                {
                    return dict_value_keys(d, items, get);
                }
            }
            let mut keys = Vec::with_capacity(items.len());
            for item in items {
                let k = match recv {
                    Some(r) => interp.leaf_builtin_call(kind, b, &[r.clone(), item.clone()]),
                    None => interp.leaf_builtin_call(kind, b, std::slice::from_ref(item)),
                };
                keys.push(k?.ok()?);
            }
            return Some(keys);
        }
    }
    // A pure-leaf Python key (`lambda kv: (-kv[1], kv[0])`): each item's
    // key evaluated in place, with no effect (a later item that declines
    // leaves every key to the full sort, which computes them again). The
    // sort declined, and its keyword lane registered the caller's frame
    // (`sorted(d.items(), key=...)` of four pairs 10,820 instructions
    // against CPython's 7,270).
    if matches!(key, Object::Function(_)) {
        let mut keys = Vec::with_capacity(items.len());
        for item in items {
            keys.push(interp.pure_callback_fn(key, std::slice::from_ref(item), false)?);
        }
        return Some(keys);
    }
    let call_fast = if is_len {
        None
    } else {
        Some(interp.instance_call_fast(key)?)
    };
    let mut keys = Vec::with_capacity(items.len());
    for item in items {
        let k = match call_fast {
            None => match item {
                Object::Str(_)
                | Object::List(_)
                | Object::Tuple(_)
                | Object::Dict(_)
                | Object::Set(_)
                | Object::FrozenSet(_)
                | Object::Bytes(_) => Object::Int(i64::try_from(item.len().ok()?).ok()?),
                _ => return None,
            },
            Some(fast) => {
                // SAFETY: bitwise views of the live key function and item,
                // never dropped (the half clones what it keeps).
                let views = std::mem::ManuallyDrop::new(unsafe {
                    [std::ptr::read(key), std::ptr::read(item)]
                });
                fast(&views[..])?.ok()?
            }
        };
        keys.push(k);
    }
    Some(keys)
}

/// Sort `v` in place, as the interpreter's sort does, when its items are
/// strings only, plain numbers only, or tuples of ints and strings
/// (comparisons that run no code);
/// `None`, `v` untouched, for any other items. A reverse sort reverses,
/// sorts and reverses again, as CPython's does, so equal items keep their
/// order.
fn sort_plain(v: &mut [Object], reverse: bool) -> Option<Result<(), RuntimeError>> {
    let kind = plain_kind(v)?;
    if reverse {
        v.reverse();
    }
    let sorted = sort_by_kind(v, kind, |o| o);
    if reverse {
        v.reverse();
    }
    Some(sorted)
}

/// Which plain kind every item of `v` is, for [`sort_by_kind`]: strings only
/// (0), ints only (1), floats only (4), plain numbers only (2), or tuples
/// of ints and strings (3); `None` for anything else.
fn plain_kind(v: &[Object]) -> Option<u8> {
    Some(if v.iter().all(|x| matches!(x, Object::Str(_))) {
        0
    } else if v.iter().all(|x| matches!(x, Object::Int(_))) {
        1
    } else if v.iter().all(|x| matches!(x, Object::Float(_))) {
        4
    } else if v
        .iter()
        .all(|x| matches!(x, Object::Int(_) | Object::Float(_) | Object::Bool(_)))
    {
        2
    } else if v.iter().all(|x| {
        matches!(x, Object::Tuple(t) if t.iter().all(|e| matches!(e, Object::Int(_) | Object::Bool(_) | Object::Str(_))))
    }) || distinct_plain_column(v)
    {
        3
    } else {
        return None;
    })
}

/// Whether `v` holds tuples whose first columns, up to one whose ints or
/// strings are all distinct, are plain values (ints, bools, floats,
/// strings) in every tuple: their order is settled within those columns,
/// so kind 3's comparison never reaches the items after them, whatever
/// they are (`heapq.nlargest`'s `(key, order, item)` records, whose
/// `order` is unique).
fn distinct_plain_column(v: &[Object]) -> bool {
    let tuples = || {
        v.iter().map(|x| match x {
            Object::Tuple(t) => &t[..],
            _ => &[],
        })
    };
    if v.len() < 2 || !v.iter().all(|x| matches!(x, Object::Tuple(_))) {
        return false;
    }
    let width = tuples().map(<[Object]>::len).min().unwrap_or(0);
    for c in 0..width.min(4) {
        let plain = |o: &Object| {
            matches!(
                o,
                Object::Int(_) | Object::Bool(_) | Object::Float(_) | Object::Str(_)
            )
        };
        if !tuples().all(|t| plain(&t[c])) {
            return false;
        }
        if tuples().all(|t| matches!(t[c], Object::Int(_))) {
            let mut col: Vec<i64> = tuples()
                .map(|t| match t[c] {
                    Object::Int(i) => i,
                    _ => 0,
                })
                .collect();
            col.sort_unstable();
            if col.windows(2).all(|w| w[0] != w[1]) {
                return true;
            }
        } else if tuples().all(|t| matches!(t[c], Object::Str(_))) {
            let mut col: Vec<&[u8]> = tuples()
                .map(|t| match &t[c] {
                    Object::Str(s) => s.as_bytes(),
                    _ => &[],
                })
                .collect();
            col.sort_unstable();
            if col.windows(2).all(|w| w[0] != w[1]) {
                return true;
            }
        }
    }
    false
}

/// Sort `v` stably by the values `value` gives, all of [`plain_kind`]
/// `kind`, as the interpreter's sort compares them, running no code:
/// code-point order for strings (which their UTF-8 bytes sort in), and
/// CPython's tuple order, the first unequal place deciding (an int against
/// a string raises as the interpreter's comparison does). Each kind's
/// comparison is its own closure.
fn sort_by_kind<T>(
    v: &mut [T],
    kind: u8,
    value: impl Fn(&T) -> &Object,
) -> Result<(), RuntimeError> {
    use weavepy_compiler::CompareKind as C;
    match kind {
        0 => crate::timsort::sort(v, |a, b| {
            Ok(match (value(a), value(b)) {
                (Object::Str(a), Object::Str(b)) => a.as_bytes() < b.as_bytes(),
                _ => false,
            })
        }),
        1 => crate::timsort::sort(v, |a, b| {
            Ok(match (value(a), value(b)) {
                (Object::Int(a), Object::Int(b)) => a < b,
                _ => false,
            })
        }),
        2 => crate::timsort::sort(v, |a, b| crate::compare_op(value(a), value(b), C::Lt)),
        // (`<` of two floats, a NaN on either side false, as the
        // interpreter's comparison gives it.)
        4 => crate::timsort::sort(v, |a, b| {
            Ok(match (value(a), value(b)) {
                (Object::Float(a), Object::Float(b)) => a < b,
                _ => false,
            })
        }),
        _ => crate::timsort::sort(v, |a, b| {
            let (Object::Tuple(a), Object::Tuple(b)) = (value(a), value(b)) else {
                return Ok(false);
            };
            for (x, y) in a.iter().zip(b.iter()) {
                match plain_elem_order(x, y) {
                    Some(std::cmp::Ordering::Equal) => {}
                    Some(o) => return Ok(o == std::cmp::Ordering::Less),
                    None => {
                        if !x.eq_value(y) {
                            return crate::compare_op(x, y, C::Lt);
                        }
                    }
                }
            }
            Ok(a.len() < b.len())
        }),
    }
}

/// How two of [`plain_kind`]'s tuple elements order when they're of one
/// kind: two ints or bools by value, two strings in code-point order
/// (their UTF-8 bytes'). `None` for a string beside a number, which the
/// interpreter's comparison settles (it raises).
#[inline]
fn plain_elem_order(x: &Object, y: &Object) -> Option<std::cmp::Ordering> {
    let int = |o: &Object| match o {
        Object::Int(i) => Some(*i),
        Object::Bool(b) => Some(i64::from(*b)),
        _ => None,
    };
    match (x, y) {
        (Object::Str(a), Object::Str(b)) => Some(a.as_bytes().cmp(b.as_bytes())),
        _ => Some(int(x)?.cmp(&int(y)?)),
    }
}

/// `abs(x)` of a plain number (an int's magnitude must fit).
pub(crate) fn abs_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    Some(Ok(match args {
        [Object::Int(i)] => Object::Int(i.checked_abs()?),
        // A big int: itself when it's already positive (CPython's
        // `long_abs` hands back the same object), else its negation.
        [Object::Long(b)] if b.sign() == num_bigint::Sign::Minus => {
            Object::int_from_bigint(-(**b).clone())
        }
        [Object::Long(b)] => Object::Long(b.clone()),
        [Object::Float(f)] => Object::Float(f.abs()),
        [Object::Bool(b)] => Object::Int(i64::from(*b)),
        // A complex number's magnitude (its overflow is the full path's).
        [Object::Complex(c)] => {
            let m = c.real.hypot(c.imag);
            if m.is_infinite() && c.real.is_finite() && c.imag.is_finite() {
                return None;
            }
            Object::Float(m)
        }
        // A natively served value's own `__abs__` (a `Decimal`'s, a
        // `timedelta`'s), where it runs no Python code.
        [Object::Instance(i)] => {
            if let Some(payload) = crate::Interpreter::number_kept(i, "__abs__") {
                return abs_fast(std::slice::from_ref(payload));
            }
            return crate::Interpreter::native_num_leaf(i, 2, "__abs__")?(args);
        }
        _ => return None,
    }))
}

/// Whether hashing `x` runs no Python code and can't fail: a native
/// scalar, a `str` or `bytes`, a range, or a tuple or slice of such (nested
/// a few levels at most). A NaN is left out: it hashes by identity.
pub(crate) fn plain_hashable(x: &Object, depth: u32) -> bool {
    match x {
        Object::Int(_) | Object::Bool(_) | Object::None | Object::Str(_) | Object::Bytes(_) => true,
        Object::Float(f) => !f.is_nan(),
        Object::Complex(c) => !(c.real.is_nan() || c.imag.is_nan()),
        Object::Long(_) | Object::WStr(_) | Object::Range(_) => true,
        Object::Slice(s) => {
            depth < 4
                && [&s.start, &s.stop, &s.step]
                    .into_iter()
                    .all(|e| plain_hashable(e, depth + 1))
        }
        // (An element that's a scalar or a string is settled here: only a
        // nested tuple or a float costs a call.)
        Object::Tuple(t) => {
            depth < 4
                && t.iter().all(|e| {
                    matches!(
                        e,
                        Object::Int(_)
                            | Object::Bool(_)
                            | Object::None
                            | Object::Str(_)
                            | Object::Bytes(_)
                    ) || plain_hashable(e, depth + 1)
                })
        }
        _ => false,
    }
}

/// How many values a machine `range`'s cursor at `current` has left.
pub(crate) fn range_left(current: i64, stop: i64, step: i64) -> Option<usize> {
    let (x, end, by) = (i128::from(current), i128::from(stop), i128::from(step));
    let n = if by > 0 && x < end {
        (end - x - 1) / by + 1
    } else if by < 0 && x > end {
        (x - end - 1) / -by + 1
    } else {
        0
    };
    usize::try_from(n).ok()
}

/// `dict(zip(xs, ys))` over two list, tuple, str or range cursors whose keys
/// hash and compare without running code ([`plain_hashable`]): the dict,
/// with both cursors left as the general `zip` step leaves them (the first
/// source one past the pairs when the second ran out first, and the source
/// that ran out finished). `None`, nothing consumed, for anything else, or
/// when finishing a source would free its list (which could run code).
pub(crate) fn dict_from_zip_pure(l: &PyLazyIter) -> Option<crate::object::DictData> {
    use crate::object::PyIterator;
    // (No more pairs than CPython's own loop would take without a look at
    // anything else in a few tens of milliseconds.)
    const MAX_PAIRS: usize = 1 << 20;
    // (Let go of when the views have ended.)
    let _kept = settle_zip(l);
    // SAFETY: nothing below runs code; the views end with this call.
    let st = unsafe { l.state.peek_mut() }?;
    let LazyIterKind::Zip {
        iters,
        strict: false,
        held,
        ..
    } = st
    else {
        return None;
    };
    if !held.is_empty() {
        return None;
    }
    let [Object::Iter(ca), Object::Iter(cb)] = iters.as_slice() else {
        return None;
    };
    if Rc::ptr_eq(ca, cb) {
        return None;
    }
    // SAFETY: two distinct cells, as above.
    let (ia, ib) = unsafe { (ca.peek_mut()?, cb.peek_mut()?) };
    // What a cursor has left: items, or a string's characters.
    #[derive(Clone, Copy)]
    enum Src<'a> {
        Items(&'a [Object]),
        Text(&'a str),
        // (A machine `range`'s cursor: its next value, step and count
        // left, `zip(keys, range(n))`.)
        Range(i64, i64, usize),
    }
    // A cursor's items from its position, and whether finishing it frees
    // nothing.
    fn rest(it: &PyIterator) -> Option<(Src<'_>, bool)> {
        match it {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                // SAFETY: a read that runs no code.
                let v = unsafe { items.peek() }?;
                Some((
                    Src::Items(v.get(*index..).unwrap_or(&[])),
                    Rc::strong_count(items) > 1,
                ))
            }
            PyIterator::Tuple { items, index } => {
                Some((Src::Items(items.get(*index..).unwrap_or(&[])), true))
            }
            // (`zip("abc", values)`: each character a one-character
            // string; finishing it frees only text.)
            PyIterator::Str { s, index } => Some((Src::Text(s.get(*index..)?), true)),
            PyIterator::Range {
                current,
                stop,
                step,
            } => Some((
                Src::Range(*current, *step, range_left(*current, *stop, *step)?),
                true,
            )),
            _ => None,
        }
    }
    // The items of a source, its characters made strings.
    enum Items<'a> {
        Slice(std::slice::Iter<'a, Object>),
        Chars(std::str::Chars<'a>),
        Ints(i64, i64),
    }
    impl Iterator for Items<'_> {
        type Item = Object;
        #[inline]
        fn next(&mut self) -> Option<Object> {
            match self {
                Items::Slice(it) => it.next().cloned(),
                Items::Chars(it) => it.next().map(Object::from_char),
                // (Taken no further than the range's count.)
                Items::Ints(x, by) => {
                    let v = *x;
                    *x = x.wrapping_add(*by);
                    Some(Object::Int(v))
                }
            }
        }
    }
    fn items(s: Src<'_>) -> Items<'_> {
        match s {
            Src::Items(v) => Items::Slice(v.iter()),
            Src::Text(t) => Items::Chars(t.chars()),
            Src::Range(x, by, _) => Items::Ints(x, by),
        }
    }
    let ((xs, a_free), (ys, b_free)) = (rest(ia)?, rest(ib)?);
    // (A string's characters counted only as far as the other source
    // reaches, and one past it.)
    let known = |s: Src<'_>| match s {
        Src::Items(v) => Some(v.len()),
        Src::Range(_, _, n) => Some(n),
        Src::Text(_) => None,
    };
    let bound = match (known(xs), known(ys)) {
        (Some(a), Some(b)) => a.min(b),
        (Some(a), None) | (None, Some(a)) => a,
        (None, None) => MAX_PAIRS,
    }
    .min(MAX_PAIRS);
    let len = |s: Src<'_>| match s {
        Src::Items(v) => v.len(),
        Src::Range(_, _, n) => n,
        Src::Text(t) => t.chars().take(bound + 1).count(),
    };
    let (la, lb) = (len(xs), len(ys));
    let n = la.min(lb);
    let first_ends = la <= lb;
    if n > MAX_PAIRS || !(if first_ends { a_free } else { b_free }) {
        return None;
    }
    if let Src::Items(v) = xs {
        if !v[..n].iter().all(|k| plain_hashable(k, 0)) {
            return None;
        }
    }
    let mut data = crate::object::DictData::default();
    data.reserve(n);
    for (k, v) in items(xs).zip(items(ys)).take(n) {
        data.insert(crate::object::DictKey(k), v);
    }
    // (Keys that mostly repeated leave most of the room unused.)
    if n > 64 && data.len() * 4 < n {
        data.shrink_to_fit();
    }
    // (The general step takes the first source's next item before it
    // finds the second finished.)
    let advance = |it: &mut PyIterator, by: usize| match it {
        PyIterator::List { index, .. } | PyIterator::Tuple { index, .. } => *index += by,
        PyIterator::Str { s, index } => {
            *index += s[*index..]
                .chars()
                .take(by)
                .map(char::len_utf8)
                .sum::<usize>();
        }
        // (At most its count left: no further than one step past its
        // last value, clamped to its stop.)
        PyIterator::Range {
            current,
            stop,
            step,
        } => {
            let to = i128::from(*current) + i128::from(*step) * by as i128;
            *current = i64::try_from(to).unwrap_or(*stop);
        }
        _ => {}
    };
    if first_ends {
        advance(ia, n);
        advance(ib, n);
        let _ = ia.next_value();
    } else {
        advance(ia, n + 1);
        advance(ib, n);
        let _ = ib.next_value();
    }
    Some(data)
}

/// `hash(x)` of a value whose hash runs no Python code and can't fail
/// ([`plain_hashable`]), or an instance's where that holds.
pub(crate) fn hash_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = args else {
        return None;
    };
    // A plain instance whose class keeps `object`'s `__hash__`: its identity
    // hash, as the dict probes hash it (`LeafProbe`). A plain weak
    // reference's remembered hash.
    if let Object::Instance(i) = x {
        if i.native.get().is_none() && i.class_dunder(crate::types::Dunder::Hash).object_owner() {
            return Some(Ok(Object::Int(crate::object::identity_hash(x))));
        }
        if let Some(h) = crate::stdlib::weakref_real::ref_cached_hash(i) {
            return Some(Ok(Object::Int(h)));
        }
    }
    // A tuple subclass that keeps `tuple`'s `__hash__` (a named tuple) over
    // plain items: its tuple's hash.
    if let Object::Instance(i) = x {
        if crate::object::tuple_like_value(i).is_some() {
            let payload = i.native.get()?;
            return plain_hashable(payload, 0)
                .then(|| crate::object::py_hash_value(payload).map(|h| Ok(Object::Int(h))))
                .flatten();
        }
    }
    // An instance whose Python `__hash__` evaluates as a pure leaf (a frozen
    // dataclass's `hash((self.a, self.b))`).
    if let Object::Instance(_) = x {
        // SAFETY: the running thread's interpreter, under the GIL; the
        // evaluation runs no Python and takes no frame.
        let interp = unsafe { &*crate::vm_singletons::current_interpreter_ptr()? };
        return interp.leaf_instance_hash(x).map(|h| Ok(Object::Int(h)));
    }
    // A function, a builtin, or a class whose metaclass is `type`: the
    // identity hash the full call ends in, with no method to dispatch. A
    // big int: its value's hash.
    match x {
        Object::Function(_) | Object::Builtin(_) | Object::Long(_) => {
            return Some(crate::builtins::hash_object(x));
        }
        Object::Type(t) if t.c_ext_ptr.get() == 0 && t.metaclass_is_type() => {
            return Some(crate::builtins::hash_object(x));
        }
        // A tuple whose hash is cached: no element's hash is called again
        // (only the hash: a cached hash says nothing of the items'
        // equality, so `plain_hashable` doesn't take it).
        Object::Tuple(t) => {
            if let Some(h) = t.cached_hash() {
                return Some(Ok(Object::Int(h)));
            }
        }
        // (Likewise a frozenset's.)
        Object::FrozenSet(s) => return s.cached_hash().map(|h| Ok(Object::Int(h))),
        _ => {}
    }
    if !plain_hashable(x, 0) {
        return None;
    }
    Some(Ok(Object::Int(crate::object::py_hash_value(x)?)))
}

/// `vars(obj)` of a plain instance whose `__dict__` nothing but the
/// default lookup answers: its attribute dictionary. (A class with a
/// `__dict__` of its own, a `__getattribute__`, or `__slots__` alone takes
/// the attribute protocol, as the full call does.)
pub(crate) fn vars_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst)] = args else {
        return None;
    };
    let cls = inst.cls_raw();
    if cls.native_kind.get() != 0
        || cls.is_super_proxy_type()
        || cls.weak_proxy.get()
        // (`self.__dict__ = self` of a dict's subclass.)
        || inst.dict_is_own_payload()
        // (A `__getattr__` is asked for what the lookup doesn't find, and
        // it finds this. Every class with instance dictionaries holds the
        // `__dict__` member descriptor, a class over `ABC` or `int` among
        // them; anything else under that name is the class's own.)
        || !Interpreter::managed_dict_attr(cls)
    {
        return None;
    }
    Some(Ok(Object::Dict(inst.dict_shared())))
}

/// `pow` of plain numbers: `pow(base, exp)` of machine ints while the
/// power fits (a negative exponent's is a float), or with a float operand,
/// as `**` computes them; and `pow(base, exp, mod)` of machine ints with a
/// non-negative exponent and a nonzero modulus (modular exponentiation by
/// squaring, the result taking the modulus's sign as `%` does).
pub(crate) fn pow_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    // `pow(base, exp)` of machine ints with a non-negative exponent, where
    // the power fits a machine int too.
    if let [Object::Int(base), Object::Int(exp)] = args {
        if *exp < 0 {
            // A negative exponent's power is the floats' (zero to one
            // raises there).
            return Some(crate::float_pow(*base as f64, *exp as f64));
        }
        let exp = u32::try_from(*exp).ok()?;
        return base.checked_pow(exp).map(|v| Ok(Object::Int(v)));
    }
    // A float operand: `float ** float`, with its errors and its complex
    // results.
    if let [x, y] = args {
        let (x, y) = match (x, y) {
            (Object::Float(x), Object::Float(y)) => (*x, *y),
            (Object::Float(x), Object::Int(y)) => (*x, *y as f64),
            (Object::Int(x), Object::Float(y)) => (*x as f64, *y),
            _ => return None,
        };
        return Some(crate::float_pow(x, y));
    }
    let [Object::Int(base), Object::Int(exp), Object::Int(modulus)] = args else {
        return None;
    };
    if *exp < 0 || *modulus == 0 {
        return None;
    }
    let m = i128::from(*modulus).unsigned_abs();
    let mut b = i128::from(*base).rem_euclid(m as i128) as u128;
    let mut e = *exp as u64;
    let mut r: u128 = 1 % m;
    while e != 0 {
        if e & 1 != 0 {
            r = r * b % m;
        }
        b = b * b % m;
        e >>= 1;
    }
    let r = r as i128;
    let r = if *modulus < 0 && r != 0 {
        r + i128::from(*modulus)
    } else {
        r
    };
    Some(Ok(Object::Int(r as i64)))
}

/// `ord(c)` of a one-character `str`.
pub(crate) fn ord_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Str(s)] = args else {
        return None;
    };
    // (One ASCII character, the commonest.)
    if let [b @ 0..0x80] = *s.as_bytes() {
        return Some(Ok(Object::Int(i64::from(b))));
    }
    let mut chars = s.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(Ok(Object::Int(i64::from(u32::from(c)))))
}

/// `chr(i)` of a code point a `str` holds (a surrogate takes the full
/// path).
pub(crate) fn chr_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Int(i)] = args else {
        return None;
    };
    let c = char::from_u32(u32::try_from(*i).ok()?)?;
    Some(Ok(Object::from_char(c)))
}

/// `divmod(a, b)` of plain ints, floored as Python's (a zero divisor
/// raises on the full path).
pub(crate) fn divmod_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    // A natively served value's own `__divmod__` (a `Decimal`'s), where
    // it settles the pair without running Python code (an operand it
    // doesn't take, a subclass's among them, is left to the full call).
    if let [Object::Instance(i), _] = args {
        return crate::Interpreter::native_num_leaf(i, 4, "__divmod__")?(args);
    }
    let [Object::Int(a), Object::Int(b)] = args else {
        let ([Object::Long(_), Object::Int(_) | Object::Long(_)]
        | [Object::Int(_), Object::Long(_)]) = args
        else {
            return None;
        };
        let (x, y) = (crate::int_ref(&args[0])?, crate::int_ref(&args[1])?);
        if y.sign() == num_bigint::Sign::NoSign {
            return None;
        }
        let (q, r) = crate::floor_divmod(&x, &y, true);
        return Some(Ok(Object::new_tuple_array([q?, r])));
    };
    if *b == 0 {
        return None;
    }
    let (mut q, mut r) = (a.checked_div(*b)?, a.checked_rem(*b)?);
    if r != 0 && ((r < 0) != (*b < 0)) {
        q -= 1;
        r += b;
    }
    Some(Ok(Object::new_tuple_array([
        Object::Int(q),
        Object::Int(r),
    ])))
}

/// [`min_max_fast`] over plain instances whose ordering method is a warm
/// pure leaf (see `Interpreter::leaf_compare_dunder`): each item against
/// the best so far as CPython's `min_max` compares them (`item < best`,
/// `item > best`), the first of equal ones winning. `None` when any
/// comparison declines (none has an effect, so the full path starts over).
fn min_max_leaf(items: &[Object], want_max: bool) -> Option<Result<Object, RuntimeError>> {
    let (first, rest) = items.split_first()?;
    // SAFETY: published by the enclosing VM frame on this thread; only
    // pure leaves run below.
    let interp = unsafe { &*crate::vm_singletons::current_interpreter_ptr()? };
    let op = if want_max {
        weavepy_compiler::CompareKind::Gt
    } else {
        weavepy_compiler::CompareKind::Lt
    };
    let mut best = first;
    for x in rest {
        // (Dates, times and `Decimal`s by their native comparison.)
        let beyond = Interpreter::native_kind_compare(x, best, op)
            .or_else(|| interp.leaf_compare_dunder(x, best, op))?;
        if beyond {
            best = x;
        }
    }
    Some(Ok(best.clone()))
}

pub(crate) fn min_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    min_max_fast(args, false)
}

pub(crate) fn max_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    min_max_fast(args, true)
}

/// `min(iterable, *, key=None, default=...)`'s keyword half (see
/// `leaf_builtins::register_fast_kw`): the iterable, then `key` and
/// `default`, each `Unbound` when the call left it out. No key: the
/// positional half's answer, or the default for an empty list or tuple.
/// (Two or three values to compare may take the iterable's place.)
pub(crate) fn min_kw_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    min_max_kw_fast(args, false)
}

/// [`min_kw_fast`] for `max`.
pub(crate) fn max_kw_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    min_max_kw_fast(args, true)
}

fn min_max_kw_fast(args: &[Object], want_max: bool) -> Option<Result<Object, RuntimeError>> {
    let [iterable, b, c, key, default] = args else {
        return None;
    };
    let keyed = !matches!(key, Object::Unbound | Object::None);
    if !matches!(b, Object::Unbound) {
        let values = if matches!(c, Object::Unbound) {
            &args[..2]
        } else {
            &args[..3]
        };
        return match default {
            Object::Unbound if keyed => min_max_by(values, key, want_max),
            Object::Unbound => min_max_fast(values, want_max),
            _ => None,
        };
    }
    if keyed {
        return min_max_keyed(iterable, key, default, want_max);
    }
    let empty = match iterable {
        Object::List(l) => l.try_borrow().ok()?.is_empty(),
        Object::Tuple(t) => t.is_empty(),
        _ => false,
    };
    if empty {
        return match default {
            Object::Unbound => None,
            d => Some(Ok(d.clone())),
        };
    }
    min_max_fast(std::slice::from_ref(iterable), want_max)
}

/// [`min_max_kw_fast`] with a key function [`native_sort_keys`] computes
/// without running code (`max(d, key=d.get)`), over a list's, a tuple's or
/// a dict's items whose keys are all ints, all floats or all strings: the
/// first item with the least (or greatest) key, as CPython keeps it.
fn min_max_keyed(
    iterable: &Object,
    key: &Object,
    default: &Object,
    want_max: bool,
) -> Option<Result<Object, RuntimeError>> {
    let items: Vec<Object> = match iterable {
        Object::List(l) => l.try_borrow().ok()?.clone(),
        Object::Tuple(t) => crate::object::cloned_vec(t),
        Object::Dict(d) => d.try_borrow().ok()?.keys().map(|k| k.0.clone()).collect(),
        // (A `Counter`'s or a `defaultdict`'s keys, `max(counts,
        // key=counts.get)`.)
        Object::Instance(_) => match Interpreter::plain_dict_payload(iterable) {
            Some(d) => d.try_borrow().ok()?.keys().map(|k| k.0.clone()).collect(),
            None => source_items(iterable)?,
        },
        Object::Set(s) => s.try_borrow().ok()?.iter().map(|k| k.0.clone()).collect(),
        Object::FrozenSet(s) => s.iter().map(|k| k.0.clone()).collect(),
        _ => source_items(iterable)?,
    };
    if items.is_empty() {
        return match default {
            Object::Unbound => None,
            d => Some(Ok(d.clone())),
        };
    }
    min_max_by(&items, key, want_max)
}

/// [`min_max_keyed`] over `items`, at least one.
fn min_max_by(
    items: &[Object],
    key: &Object,
    want_max: bool,
) -> Option<Result<Object, RuntimeError>> {
    // (Whether `a` replaces the best so far `b`: strictly beyond it.)
    let beyond = |a: &Object, b: &Object| -> Option<bool> {
        Some(match (a, b) {
            (Object::Int(x), Object::Int(y)) => {
                if want_max {
                    x > y
                } else {
                    x < y
                }
            }
            (Object::Float(x), Object::Float(y)) => {
                if want_max {
                    x > y
                } else {
                    x < y
                }
            }
            (Object::Str(x), Object::Str(y)) => {
                let (x, y): (&str, &str) = (x, y);
                if want_max {
                    x > y
                } else {
                    x < y
                }
            }
            // (`key=lambda p: (counts[p], p)`, or a key that's a date:
            // what compares with no code run.)
            _ => beyond_plain(a, b, want_max)?,
        })
    };
    // (The first item's key has to be one of the plain kinds: a function's
    // is looked at before it computes the rest.)
    if matches!(key, Object::Function(_)) && items.len() > 1 {
        let first = native_sort_keys(&items[..1], key)?;
        beyond(&first[0], &first[0])?;
    }
    let keys = native_sort_keys(items, key)?;
    beyond(&keys[0], &keys[0])?;
    let mut best = 0;
    for i in 1..keys.len() {
        if beyond(&keys[i], &keys[best])? {
            best = i;
        }
    }
    Some(Ok(items[best].clone()))
}

/// `sum(xs)` of plain ints that stays a machine int.
pub(crate) fn sum_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    // `sum(xs, start)` of a machine-int start (`sum(xs, 10)`,
    // `sum(xs, start=10)`): the total of the items, plus the start.
    if let [xs, Object::Int(start)] = args {
        // (A float total is summed again from the start, as the float
        // loop's compensation depends on where it begins.)
        return match sum_fast(std::slice::from_ref(xs))? {
            Ok(Object::Int(t)) => t.checked_add(*start).map(|v| Ok(Object::Int(v))),
            Ok(Object::Float(_)) => crate::builtins::sum_numeric_sequence(xs, &args[1]),
            _ => None,
        };
    }
    let mut total: i64 = 0;
    let mut add = |x: &Object| -> Option<()> {
        let Object::Int(i) = x else {
            return None;
        };
        total = total.checked_add(*i)?;
        Some(())
    };
    // (A byte string's or buffer's bytes: their total can't overflow.)
    let bytes_total = |b: &[u8]| b.iter().map(|&x| u64::from(x)).sum::<u64>() as i64;
    // (A list or tuple with floats, or past a machine int: the numeric
    // sum's int-then-float loops, which run no code either.)
    let numeric = || crate::builtins::sum_numeric_sequence(&args[0], &Object::Int(0));
    match args {
        [Object::Tuple(t)] => {
            if t.iter().try_for_each(&mut add).is_none() {
                return numeric();
            }
        }
        [Object::List(l)] => {
            // SAFETY: a read of plain ints that runs no code; the view
            // ends before the numeric fallback looks again.
            if unsafe { l.peek() }?.iter().try_for_each(&mut add).is_none() {
                return numeric();
            }
        }
        [Object::Bytes(b)] => return Some(Ok(Object::Int(bytes_total(b)))),
        // SAFETY: a read of the bytes, ended with the total.
        [Object::ByteArray(b)] => return Some(Ok(Object::Int(bytes_total(unsafe { b.peek() }?)))),
        [src] => return crate::builtins::sum_plain_source(src, &Object::Int(0)),
        _ => return None,
    }
    Some(Ok(Object::Int(total)))
}

/// `any(xs)` / `all(xs)` over values whose truth is plain data.
pub(crate) fn any_all_fast(
    args: &[Object],
    want_any: bool,
) -> Option<Result<Object, RuntimeError>> {
    let scan = |items: &[Object]| -> Option<bool> {
        for x in items {
            let truth = match x {
                Object::Bool(b) => *b,
                Object::Int(i) => *i != 0,
                Object::None => false,
                Object::Float(f) => *f != 0.0,
                Object::Str(s) => !s.is_empty(),
                x => item_truth(x)?,
            };
            if truth == want_any {
                return Some(want_any);
            }
        }
        Some(!want_any)
    };
    // (An exact dict's keys, a view's keys or values, a set's items:
    // `all(d.values())`, `any(flags)`, read where they lie. A view's pairs
    // are all true.)
    let walk = |items: &mut dyn Iterator<Item = &Object>| -> Option<bool> {
        for x in items {
            if item_truth(x)? == want_any {
                return Some(want_any);
            }
        }
        Some(!want_any)
    };
    let r = match args {
        [Object::Tuple(t)] => scan(t)?,
        // SAFETY (here and below): plain truths, read with no code run;
        // the view ends with the scan.
        [Object::List(l)] => scan(unsafe { l.peek() }?)?,
        [Object::Dict(d)] => walk(&mut unsafe { d.peek() }?.keys().map(|k| &k.0))?,
        [Object::Set(s)] => walk(&mut unsafe { s.peek() }?.iter().map(|k| &k.0))?,
        [Object::FrozenSet(s)] => walk(&mut s.iter().map(|k| &k.0))?,
        [Object::DictView(view)] => {
            use crate::object::DictViewKind as K;
            let d = unsafe { view.dict.peek() }?;
            match view.kind {
                K::Keys => walk(&mut d.keys().map(|k| &k.0))?,
                K::Values => walk(&mut d.values())?,
                K::Items => !want_any || !d.is_empty(),
            }
        }
        // (A string's characters are all true.)
        [Object::Str(s)] => !want_any || !s.is_empty(),
        [src] => {
            let (mut found, mut unknown) = (false, false);
            let read = crate::builtins::each_plain_item(src, |x| {
                match item_truth(x) {
                    Some(truth) => found = truth == want_any,
                    None => unknown = true,
                }
                (!found && !unknown).then_some(())
            });
            if unknown || (read.is_none() && !found) {
                return None;
            }
            found == want_any
        }
        _ => return None,
    };
    Some(Ok(Object::Bool(r)))
}

pub(crate) fn any_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    any_all_fast(args, true)
}

pub(crate) fn all_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    any_all_fast(args, false)
}

/// `list(enumerate(xs))` over a list or tuple iterator: the pairs of the
/// rest of the source at once, both cursors advanced past them and the
/// source detached as its end leaves it. `None`, nothing stepped, for any
/// other iterator or a count that would overflow.
pub(crate) fn enumerate_seq_collect(it: &Object) -> Option<Vec<Object>> {
    let (start, rest) = enumerate_seq_take(it)?;
    Some(
        rest.into_iter()
            .zip(start..)
            .map(|(x, k)| Object::new_tuple_array([Object::Int(k), x]))
            .collect(),
    )
}

/// [`enumerate_seq_collect`]'s rest of the source and the first count,
/// with no pair built (`dict(enumerate(xs))` takes them as its keys and
/// values).
pub(crate) fn enumerate_seq_take(it: &Object) -> Option<(i64, Vec<Object>)> {
    let Object::Iter(c) = it else {
        return None;
    };
    let mut e = c.try_borrow_mut().ok()?;
    let PyIterator::Enumerate {
        inner,
        count,
        count_big: None,
    } = &mut *e
    else {
        return None;
    };
    // (A count this near the machine's end may pass it: the general step
    // carries it on as a big int.)
    if *count > i64::MAX - (1 << 48) {
        return None;
    }
    let mut src = inner.try_borrow_mut().ok()?;
    // (A `str`'s or range's cursor steps as its items are taken.)
    let mut stepped = false;
    let rest: Vec<Object> = match &mut *src {
        PyIterator::Str { s, index } => {
            stepped = true;
            let mut out = Vec::with_capacity(s.len().saturating_sub(*index));
            while let Some(v) = crate::object::str_cursor_step(s, index) {
                out.push(v);
            }
            out
        }
        cur @ PyIterator::Range { .. } => {
            let n = cur.remaining()?;
            if n > 1 << 24 {
                return None;
            }
            stepped = true;
            let mut out = Vec::with_capacity(n);
            while let Some(v) = cur.pure_next() {
                out.push(v);
            }
            out
        }
        PyIterator::List {
            items,
            index,
            owner: None,
        } => items
            .try_borrow()
            .ok()?
            .get(*index..)
            .unwrap_or(&[])
            .to_vec(),
        PyIterator::Tuple { items, index } => items.get(*index..).unwrap_or(&[]).to_vec(),
        // (A dict's, view's or set's cursor over an unchanged table:
        // `enumerate(d)`.)
        other => other.table_rest()?,
    };
    let start = *count;
    *count = count.checked_add(i64::try_from(rest.len()).ok()?)?;
    match &mut *src {
        _ if stepped => {}
        PyIterator::List { index, .. } | PyIterator::Tuple { index, .. } => *index += rest.len(),
        other => other.table_rest_skip(rest.len()),
    }
    // (The step past the end detaches the source, as the last one does; a
    // dict cursor's end that frees nothing is found without the watch its
    // checked step would make.)
    let detached = if dict_cursor_end(&mut src) {
        None
    } else {
        src.next_value()
    };
    drop(src);
    drop(e);
    drop(detached);
    Some((start, rest))
}

/// The next item of an adapter's source where taking it runs no code: a
/// plain cursor's, a dict's or `OrderedDict`'s iterator over an unchanged
/// dict, or an array's or deque's iterator. `None`, nothing consumed, for
/// anything else, the end included (the source's full step answers it).
pub(crate) fn quiet_source_step(src: &Object) -> Option<Object> {
    match src {
        Object::Iter(c) => {
            // SAFETY: the step runs no code; the view ends with this call.
            let cur = unsafe { c.peek_mut() }?;
            if let Some(v) = cur.pure_peek() {
                cur.pure_skip();
                return Some(v);
            }
            if matches!(cur, PyIterator::DictKeys { .. }) {
                return crate::Interpreter::core_dict_next_item(cur);
            }
            // An `enumerate`'s pair (`zip(xs, enumerate(ys))`).
            if matches!(cur, PyIterator::Enumerate { .. } | PyIterator::Shared(_)) {
                return quiet::cursor_step(c).flatten();
            }
            // A file's (or `StringIO`'s) next line waiting in its buffer,
            // as a loop over the file reads it (`enumerate(f)`).
            if let PyIterator::File { file } = cur {
                let line = file.next_line_pure(None)?;
                if !file.binary {
                    file.telling.set(false);
                }
                return Some(line);
            }
            None
        }
        Object::Instance(inst) => {
            use crate::stdlib::collections_native::{deque_for_step, DequeStep};
            use crate::stdlib::struct_mod::{array_for_step, is_array_iter, ArrayStep};
            if is_array_iter(inst) {
                return match array_for_step(inst, false) {
                    ArrayStep::Item(v) => Some(v),
                    _ => None,
                };
            }
            if let crate::stdlib::elementtree_native::ForStep::Item(v) =
                crate::stdlib::elementtree_native::for_step(inst)
            {
                return Some(v);
            }
            match deque_for_step(inst) {
                DequeStep::Item(v) => Some(v),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The `(index, item)` step of an `enumerate` over a native iterator
/// whose step runs no code, without the tuple (a loop that unpacks it):
/// `None` for any other iterator or step.
pub(crate) fn enumerate_pure_pair(it: &Object) -> Option<(Object, Object)> {
    let Object::Iter(c) = it else {
        return None;
    };
    // SAFETY: the step runs no code; the view ends with this call.
    let PyIterator::Enumerate {
        inner,
        count,
        count_big: None,
    } = (unsafe { c.peek_mut() })?
    else {
        return None;
    };
    let next = count.checked_add(1)?;
    // SAFETY: as above; `inner` is a cell of its own.
    let src = unsafe { inner.peek_mut() }?;
    // A list's or tuple's next item, read in place (their end goes through
    // `next_value`, which detaches the source).
    let item = match src {
        PyIterator::List {
            items,
            index,
            owner: None,
        } => unsafe { items.peek() }
            .and_then(|xs| xs.get(*index))
            .map(crate::clone_hot),
        PyIterator::Tuple { items, index } => items.get(*index).map(crate::clone_hot),
        // (`enumerate(reversed(xs))`: the item below, read in place.)
        PyIterator::Reversed { items, index, .. } if *index >= 0 => unsafe { items.peek() }
            .and_then(|xs| xs.get(*index as usize))
            .map(crate::clone_hot),
        _ => None,
    };
    if let Some(v) = item {
        match src {
            PyIterator::List { index, .. } | PyIterator::Tuple { index, .. } => *index += 1,
            PyIterator::Reversed { index, .. } => *index -= 1,
            _ => {}
        }
        let i = std::mem::replace(count, next);
        return Some((Object::Int(i), v));
    }
    // A string's next character (`enumerate(s)`): its end goes through
    // `next_value`, which detaches the source.
    if let PyIterator::Str { s, index } = src {
        if let Some(v) = crate::object::str_cursor_step(s, index) {
            let i = std::mem::replace(count, next);
            return Some((Object::Int(i), v));
        }
    }
    // A dict's iterator over an unchanged dict (`enumerate(d)`).
    if matches!(src, PyIterator::DictKeys { .. }) {
        let v = crate::Interpreter::core_dict_next_item(src)?;
        let i = std::mem::replace(count, next);
        return Some((Object::Int(i), v));
    }
    // A file's (or `StringIO`'s) next line waiting in its buffer (`for i,
    // line in enumerate(f)`), as a loop over the file reads it.
    if let PyIterator::File { file } = src {
        let line = file.next_line_pure(None)?;
        if !file.binary {
            file.telling.set(false);
        }
        let i = std::mem::replace(count, next);
        return Some((Object::Int(i), line));
    }
    // Another `enumerate`'s pair.
    if matches!(src, PyIterator::Enumerate { .. }) {
        let v = enumerate_quick_next(src)?;
        let i = std::mem::replace(count, next);
        return Some((Object::Int(i), v));
    }
    if !src.pure_ready() {
        return None;
    }
    let v = src.next_value()?;
    let i = std::mem::replace(count, next);
    Some((Object::Int(i), v))
}

/// The rest of `filter(None, xs)` or `filter(bool, xs)` over a plain list
/// or tuple cursor whose items' truth runs no code, taken at once (see
/// [`filter_seq_bulk`]): `None`, nothing consumed, for anything else.
pub(crate) fn filter_collect(l: &PyLazyIter) -> Option<Vec<Object>> {
    // SAFETY: nothing below runs code; the view ends with this call.
    let st = unsafe { l.state.peek() }?;
    let LazyIterKind::Filter { func, source } = st else {
        return None;
    };
    let mut out = Vec::new();
    filter_seq_bulk(func, source, &mut out).then_some(out)
}

/// The truth of a value whose truth is plain data (`None` for anything
/// whose `__bool__`/`__len__` could run code).
/// `filter(None, xs)` or `filter(bool, xs)` drained over a plain list or
/// tuple cursor whose items left all have a truth that runs no code (see
/// [`scalar_truth`]): the items kept appended to `out` at once, and the
/// cursor stepped to its end and then past it, as stepping it item by item
/// leaves it. `false`, nothing consumed, for anything else.
fn filter_seq_bulk(func: &Object, source: &Object, out: &mut Vec<Object>) -> bool {
    let plain = match func {
        Object::None => true,
        Object::Type(t) => Rc::ptr_eq(t, &builtin_types().bool_),
        _ => false,
    };
    let Object::Iter(c) = source else {
        return false;
    };
    // `filter(str.isdigit, words)`: one of `str`'s own predicates over
    // exact strs.
    if let (false, Object::Builtin(b)) = (plain, func) {
        return str_predicate(b) && filter_seq_str_predicate(b, c, out);
    }
    if !plain {
        return false;
    }
    {
        // SAFETY: a view that runs no code (cloning a scalar or a string
        // runs none) and ends in this block.
        let Some((xs, idx)) = (unsafe { c.peek_mut() }).and_then(seq_cursor) else {
            return false;
        };
        let Some(rest) = xs.get(*idx..) else {
            return false;
        };
        if rest.is_empty() {
            return false;
        }
        let (mut kept, mut scalars) = (0, true);
        for x in rest {
            match item_truth(x) {
                Some(keep) => kept += usize::from(keep),
                None => return false,
            }
            scalars = scalars && plain_value(x);
        }
        // (Objects that die with the source could run finalizers.)
        if !scalars && !quiet_source(source) {
            return false;
        }
        out.reserve(kept);
        for x in rest {
            if item_truth(x) == Some(true) {
                out.push(x.clone());
            }
        }
        *idx = xs.len();
    }
    // (The step that finds the end, so the cursor records its exhaustion;
    // what that releases holds only scalars and strings, or lives on.)
    if let Ok(mut cursor) = c.try_borrow_mut() {
        let end = cursor.next_value();
        drop(cursor);
        drop(end);
    }
    true
}

/// Whether `b` is one of `str`'s own predicate methods, whose call on an
/// exact `str` runs no code and answers a `bool`.
fn str_predicate(b: &Rc<crate::object::BuiltinFn>) -> bool {
    const NAMES: [&str; 12] = [
        "isdigit",
        "isalpha",
        "isalnum",
        "isspace",
        "isupper",
        "islower",
        "isdecimal",
        "isnumeric",
        "isidentifier",
        "istitle",
        "isascii",
        "isprintable",
    ];
    b.binds_instance
        && NAMES.contains(&b.name)
        && matches!(builtin_types().str_.lookup(b.name), Some(Object::Builtin(m)) if Rc::ptr_eq(&m, b))
}

/// [`filter_seq_bulk`] with the `str` predicate `b` over a plain list or
/// tuple cursor whose items left are all exact strs: the items kept
/// appended to `out` at once, the cursor stepped to its end and then past
/// it. `false`, nothing consumed, for anything else.
fn filter_seq_str_predicate(
    b: &crate::object::BuiltinFn,
    c: &Rc<RefCell<PyIterator>>,
    out: &mut Vec<Object>,
) -> bool {
    {
        // SAFETY: a view that runs no code (the predicates read their
        // receiver alone) and ends in this block.
        let Some((xs, idx)) = (unsafe { c.peek_mut() }).and_then(seq_cursor) else {
            return false;
        };
        let Some(rest) = xs.get(*idx..) else {
            return false;
        };
        if rest.is_empty() || !rest.iter().all(|x| matches!(x, Object::Str(_))) {
            return false;
        }
        let mut keep = Vec::with_capacity(rest.len());
        for x in rest {
            match (b.call)(std::slice::from_ref(x)) {
                Ok(Object::Bool(k)) => keep.push(k),
                _ => return false,
            }
        }
        out.extend(
            rest.iter()
                .zip(keep)
                .filter(|(_, k)| *k)
                .map(|(x, _)| x.clone()),
        );
        *idx = xs.len();
    }
    // (The step that finds the end, as `filter_seq_bulk`'s: what it
    // releases holds only strs.)
    if let Ok(mut cursor) = c.try_borrow_mut() {
        let end = cursor.next_value();
        drop(cursor);
        drop(end);
    }
    true
}

/// [`scalar_truth`], and that of everything else whose truth runs no code:
/// big ints, containers, functions, instances of classes without a
/// `__bool__` or `__len__` of the program's. For an item that something
/// still holds: letting go of one could run a finalizer.
#[inline]
pub(crate) fn item_truth(v: &Object) -> Option<bool> {
    #[inline(never)]
    fn other(v: &Object) -> Option<bool> {
        match v {
            Object::Instance(inst) => crate::instance_truth(v, inst),
            Object::Foreign(_)
            | Object::Cell(_)
            | Object::MemoryView(_)
            | Object::MappingProxyObj(_) => None,
            v if v.truth_dispatches() => None,
            v => Some(v.is_truthy()),
        }
    }
    scalar_truth(v).or_else(|| other(v))
}

pub(crate) fn scalar_truth(v: &Object) -> Option<bool> {
    Some(match v {
        Object::Bool(b) => *b,
        Object::Int(i) => *i != 0,
        Object::None => false,
        Object::Float(f) => *f != 0.0,
        Object::Str(s) => !s.is_empty(),
        Object::Tuple(t) => !t.is_empty(),
        Object::Bytes(b) => !b.is_empty(),
        _ => return None,
    })
}

/// `a == b` for two `groupby` keys when it is settled natively (identity,
/// two machine ints, strings or floats, two classes that compare by
/// identity): `None` when it could need Python's `__eq__`.
fn native_key_eq(a: &Object, b: &Object) -> Option<bool> {
    if a.is_same(b) {
        return Some(true);
    }
    Some(match (a, b) {
        (Object::Int(x), Object::Int(y)) => x == y,
        (Object::Str(x), Object::Str(y)) => {
            crate::dictmap::key_bytes_eq(x.as_bytes(), y.as_bytes())
        }
        (Object::Float(x), Object::Float(y)) => x == y,
        (Object::Bool(x), Object::Bool(y)) => x == y,
        (Object::Type(x), Object::Type(y))
            if crate::object::type_hash_is_identity(x)
                && crate::object::type_hash_is_identity(y) =>
        {
            Rc::ptr_eq(x, y)
        }
        // (Tuples, containers, objects that compare by identity: where no
        // code of the program's has a say.)
        _ => return crate::plain_compare(a, b, crate::CompareKind::Eq),
    })
}

/// The next item of a plain sequence cursor, without taking it (see
/// [`PyIterator::pure_peek`]).
#[inline]
pub(crate) fn cursor_peek(c: &Rc<RefCell<PyIterator>>) -> Option<Object> {
    // SAFETY: a read that runs no code; the view ends with this call.
    let cur = unsafe { c.peek_mut() }?;
    // (A list's or tuple's cursor, the commonest, indexed directly.)
    if let Some(v) = seq_cursor(cur).and_then(|(xs, i)| xs.get(*i)) {
        return Some(crate::clone_hot(v));
    }
    // (A string's cursor: the character's string, past the general
    // peek's many arms.)
    if let PyIterator::Str { s, index } = cur {
        let lead = *s.as_bytes().get(*index)?;
        return Object::char_at_lead(s, *index, lead).map(|(ch, _)| ch);
    }
    cur.pure_peek()
}

/// The next items of two distinct plain cursors (a list's, a tuple's or a
/// range's each), both stepped past: `None`, neither touched, unless both
/// have one.
#[inline]
fn cursor_pair_next(
    x: &Rc<RefCell<PyIterator>>,
    y: &Rc<RefCell<PyIterator>>,
) -> Option<(Object, Object)> {
    // SAFETY: reads and steps that run no code, on two distinct cells (the
    // callers' check); the views end with this call.
    let (cx, cy) = unsafe { (x.peek_mut()?, y.peek_mut()?) };
    if !cy.pure_has_next() {
        return None;
    }
    let a = cx.pure_next()?;
    // (Promised just above.)
    let c = cy.pure_next().unwrap_or(Object::None);
    Some((a, c))
}

/// `f` of the plain cursor's next item, stepped past once `f` answers:
/// `None`, nothing consumed, at the end or where `f` declines. `f` runs no
/// code, so a list's or tuple's item is read where it lies.
#[inline]
pub(crate) fn cursor_step_with<R>(
    c: &Rc<RefCell<PyIterator>>,
    f: impl FnOnce(&Object) -> Option<R>,
) -> Option<R> {
    // SAFETY: a view of a cursor no code runs to reach.
    let cur = unsafe { c.peek_mut() }?;
    if let Some((xs, i)) = seq_cursor(cur) {
        let r = f(xs.get(*i)?)?;
        *i += 1;
        return Some(r);
    }
    let v = cursor_peek(c)?;
    let r = f(&v)?;
    cursor_advance(c)?;
    Some(r)
}

/// Step past the item [`cursor_peek`] found.
#[inline]
pub(crate) fn cursor_advance(c: &Rc<RefCell<PyIterator>>) -> Option<()> {
    // SAFETY: as above; the item was found ready.
    let cur = unsafe { c.peek_mut() }?;
    // (A list's or tuple's cursor, as `cursor_peek` reads it.)
    if let Some((xs, i)) = seq_cursor(cur) {
        if *i < xs.len() {
            *i += 1;
            return Some(());
        }
    }
    // (A string's cursor, as `cursor_peek` reads it.)
    if let PyIterator::Str { s, index } = cur {
        *index += crate::object::utf8_width(*s.as_bytes().get(*index)?);
        return Some(());
    }
    cur.pure_skip().then_some(())
}

/// The next result of a hoisted two-source call (see
/// `Interpreter::lazy_pair_leaf_hoist`): the half's answer for the two
/// cursors' items, both stepped past. `None`, neither stepped, at either
/// end or where the half declines or raises (the adapter's own step goes
/// on from there, and raises what the call raises).
#[inline]
pub(crate) fn pair_leaf_step(
    fast: crate::leaf_builtins::Fast,
    a: &Rc<RefCell<PyIterator>>,
    b: &Rc<RefCell<PyIterator>>,
) -> Option<Object> {
    let args = [cursor_peek(a)?, cursor_peek(b)?];
    let r = fast(&args)?.ok()?;
    cursor_advance(a)?;
    cursor_advance(b)?;
    Some(r)
}

/// A `map`'s callback of one argument, settled once for a whole drain or
/// fold instead of classified at every item
/// ([`Interpreter::map_call_of`]).
pub(crate) enum MapCall {
    /// A leaf builtin's body, by its kind (`len`, `str.upper`).
    Leaf(LeafKind, Rc<BuiltinFn>),
    /// The one part an `operator.itemgetter` or `attrgetter` reads.
    Part(crate::PartShape),
    /// An `operator.methodcaller` of a name and at most two positional
    /// arguments, no keywords: the builtin method's leaf body found for
    /// the last item's kind of value.
    Method {
        name: Object,
        stored: Object,
        found:
            std::cell::RefCell<Option<(std::mem::Discriminant<Object>, Rc<BuiltinFn>, LeafKind)>>,
    },
}

impl MapCall {
    /// Whether nothing a program does can change what the callback calls
    /// (a builtin's body; a getter's or methodcaller's fields are its
    /// instance's slots, which code that runs between items could store
    /// to).
    pub(crate) fn fixed(&self) -> bool {
        matches!(self, MapCall::Leaf(..))
    }
}

/// Whether the registered fast half `f` only reads its operands, so that a
/// caller may yet decline after it: a membership test's or a dictionary
/// look-up's.
fn fast_only_reads(f: crate::leaf_builtins::Fast) -> bool {
    let is = |g: crate::leaf_builtins::Fast| std::ptr::fn_addr_eq(f, g);
    is(crate::builtins::contains_leaf) || is(crate::builtins::dict_getitem_leaf)
}

/// Whether [`Interpreter::pure_callback`] could run `func` at all: not a
/// Python function (or a method over one) whose code isn't a pure leaf,
/// one load where that verdict is recorded.
#[inline]
pub(crate) fn pure_callback_maybe(func: &Object) -> bool {
    let called;
    let f = match func {
        Object::Function(f) => f,
        // (An instance called through its class's Python `__call__`.)
        Object::Instance(inst) => match Interpreter::instance_call_function(inst) {
            Some(f) => {
                called = f;
                &called
            }
            // (A partial, by what it calls.)
            None if crate::stdlib::functools_mod::is_partial_exact(func) => {
                let f = crate::stdlib::functools_mod::with_partial_call(inst, |f, _, _| {
                    // (One over another is asked as it is called.)
                    (!matches!(f, Object::Instance(_))).then(|| f.clone())
                });
                return f.is_none_or(|f| pure_callback_maybe(&f));
            }
            None => return true,
        },
        Object::BoundMethod(bm) => match &bm.function {
            Object::Function(f) => f,
            _ => return true,
        },
        // (A class whose Python `__new__` does more than allocate.)
        Object::Type(t) => {
            // SAFETY: a read that runs no code, ending with the match.
            return match unsafe { t.instance_plan.peek() } {
                Some(Some((_, plan))) => {
                    !matches!(plan.user_new, Some(Object::Function(_)))
                        || plan.tuple_new.is_some()
                        || plan.trivial_new.is_some()
                }
                _ => true,
            };
        }
        _ => return true,
    };
    // SAFETY: a function's code is only replaced under the GIL, and the
    // reference ends here.
    let code = unsafe { &*f.code.as_ptr() };
    // (No positional call of a leaf binds a `**kwargs` dictionary.)
    (crate::code_is_pure_leaf(code) && !code.has_varkeywords)
        || crate::code_forwards(code)
        || crate::code_reads_part(code)
}

/// Whether `l` is a `groupby` group's iterator.
fn is_grouper(l: &PyLazyIter) -> bool {
    // SAFETY: a read that runs no code, ending with the test.
    matches!(
        unsafe { l.state.peek() },
        Some(LazyIterKind::Grouper { .. })
    )
}

impl Interpreter {
    /// [`Self::pure_callback`] of a forwarding wrapper `f` (see
    /// [`crate::code_forwards`]: a decorator's `def w(*args, **kwargs):
    /// return fn(*args, **kwargs)`) called positionally: its target's
    /// pure call over the same arguments, with no frame for the wrapper.
    /// Nothing observes the elided frame: the target's evaluation runs no
    /// code and declines anything that would raise (the full call then
    /// raises it, through the wrapper), and no hook may be set. The
    /// target is a pure leaf or another pure callback, never a further
    /// wrapper.
    pub(crate) fn forward_pure_call(
        &self,
        f: &crate::object::PyFunction,
        args: &[Object],
        effects: bool,
    ) -> Option<Object> {
        // SAFETY: a function's code is only replaced under the GIL, and
        // nothing here runs code that could replace it.
        let code = unsafe { &*f.code.as_ptr() };
        if !crate::code_forwards(code)
            || crate::trace::any_observers_active()
            || crate::recursion::current_depth() + 1 >= crate::recursion::recursion_limit()
        {
            return None;
        }
        let Some(Object::Cell(cell)) = f.closure.first() else {
            return None;
        };
        // SAFETY: a read; the calls below run no code that could rebind
        // the cell.
        match unsafe { cell.peek() }? {
            Object::Function(g) => self.call_pure_leaf_with(g, None, args),
            Object::Unbound => None,
            target => self.pure_callback(target, args, effects),
        }
    }

    /// [`Self::release`] for an adapter's item: a scalar's is nothing,
    /// with no call.
    #[inline(always)]
    fn release_item(&self, v: Object) {
        if v.strong_word().is_none() {
            std::mem::forget(v);
        } else {
            self.release(v);
        }
    }

    /// One step of a one-source `map` over a plain cursor (see
    /// [`plain_cursor_item`]) with an item left, its callback run in place (a builtin's leaf
    /// body directly; any other as [`Self::pure_callback_fn`] runs it),
    /// for a compiled loop's `FOR_ITER`: the general quiet step's (see
    /// [`Self::lazy_core_next`]) without its layers. `None`, nothing
    /// taken, for every other state, source and callback, at the end,
    /// and for a call that declines or would raise.
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn map_seq_step(&self, st: &mut LazyIterKind) -> Option<Object> {
        let LazyIterKind::Map { func, iters, .. } = st else {
            return None;
        };
        let [Object::Iter(c)] = iters.as_slice() else {
            return None;
        };
        // (Each callback's own test first: a builtin's and a type's
        // need none.)
        let (v, r);
        match &*func {
            Object::Builtin(b) => {
                v = plain_cursor_item(c)?;
                r = self
                    .leaf_call_kind(b)
                    .and_then(|k| self.leaf_builtin_call(k, b, std::slice::from_ref(&v)))
                    .and_then(Result::ok)?;
            }
            Object::Type(_) => {
                v = plain_cursor_item(c)?;
                r = self.pure_callback(func, std::slice::from_ref(&v), true)?;
            }
            Object::Function(_) => {
                if callback_runs_code(func) {
                    return None;
                }
                v = plain_cursor_item(c)?;
                r = self.pure_callback_fn(func, std::slice::from_ref(&v), true)?;
            }
            f => {
                if !pure_callback_maybe(f) {
                    return None;
                }
                v = plain_cursor_item(c)?;
                r = self.pure_callback(f, std::slice::from_ref(&v), true)?;
            }
        }
        plain_cursor_skip(c);
        Some(r)
    }

    /// [`Self::pure_callback`] for an adapter's step, a Python function's
    /// warm leaf entered first and directly (see
    /// [`Self::leaf_fast_call`]).
    #[inline(always)]
    pub(crate) fn pure_callback_fn(
        &self,
        func: &Object,
        args: &[Object],
        effects: bool,
    ) -> Option<Object> {
        #[cfg(feature = "jit")]
        if let Object::Function(f) = func {
            if let Some(r) = self.leaf_fast_call(f, None, args, args.len() == 1) {
                return r;
            }
        }
        self.pure_callback(func, args, effects)
    }

    /// `func(*args)` for an adapter's callback when the call runs no Python
    /// code: a warm pure-leaf function or a bound method over one (evaluated
    /// in place, as the core loop calls one), a registered leaf builtin or a
    /// leaf builtin method bound to its receiver, or a builtin type whose
    /// native constructor builds the value (`int`, `str`, `type`, ...).
    /// `None` leaves the call to the full machinery, nothing having
    /// happened (a pure call that would raise declines too, so the full
    /// call raises it). Without `effects`, only callbacks with no effect
    /// beyond their result qualify (a caller that may yet decline after
    /// the call: no `list.append`, `set.pop`, or opaque registered leaf).
    pub(crate) fn pure_callback(
        &self,
        func: &Object,
        args: &[Object],
        effects: bool,
    ) -> Option<Object> {
        let admit = |kind: LeafKind| -> Option<LeafKind> {
            // (`filter(seen.__contains__, xs)`: a half that only reads.)
            if matches!(kind, LeafKind::Fast(f) if fast_only_reads(f)) {
                return Some(kind);
            }
            let effect = matches!(
                kind,
                LeafKind::ListAppend
                    | LeafKind::ListPop
                    | LeafKind::ListExtend
                    | LeafKind::ListInsert
                    | LeafKind::ListReverse
                    | LeafKind::ListRemove
                    | LeafKind::SetAdd
                    | LeafKind::SetDiscard
                    | LeafKind::SetRemove
                    | LeafKind::SetPop
                    | LeafKind::Opaque
                    | LeafKind::Scalar
                    | LeafKind::Fast(_)
            );
            (effects || !effect).then_some(kind)
        };
        match func {
            // (A lambda that reads one part of its argument, read here.)
            Object::Function(f) => match args {
                [x] => {
                    // (A warm leaf that reads no part: its native code.)
                    #[cfg(feature = "jit")]
                    if let Some(r) = self.leaf_fast_call(f, None, args, true) {
                        return r;
                    }
                    match crate::lambda_part(f) {
                        Some(shape) => {
                            crate::part_value(&shape, x).or_else(|| self.call_pure_leaf(f, args))
                        }
                        None => self
                            .call_pure_leaf(f, args)
                            .or_else(|| self.forward_pure_call(f, args, effects)),
                    }
                }
                _ => self
                    .call_pure_leaf(f, args)
                    .or_else(|| self.forward_pure_call(f, args, effects)),
            },
            // (As the core loop's leaf builtin lane admits them: a function,
            // or a method bound to its exact builtin receiver.)
            // (A method read off its type, `map(str.upper, xs)`, takes its
            // receiver first, as its kind expects.)
            Object::Builtin(b) if !b.binds_instance || !args.is_empty() => {
                let kind = admit(self.leaf_call_kind(b)?)?;
                self.leaf_builtin_call(kind, b, args)?.ok()
            }
            Object::Type(t) => match args {
                // (`groupby(xs, type)`'s key: the argument's class, ahead
                // of the constructor arms.)
                [x] if Rc::ptr_eq(t, &builtin_types().type_) => {
                    Some(Object::Type(crate::builtins::class_of(x)))
                }
                _ => self.leaf_type_call(t, args),
            },
            Object::BoundMethod(bm) if !bm.redispatch_descriptor => match &bm.function {
                Object::Function(f) => self.call_pure_leaf_with(f, Some(&bm.receiver), args),
                // (A class method takes its class first likewise:
                // `map(dict.fromkeys, maps)`.)
                Object::Builtin(b)
                    if matches!(bm.receiver, Object::Type(_))
                        || b.binds_instance
                            && crate::builtins::method_memo_tag(&bm.receiver).is_some() =>
                {
                    // (The receiver first, then up to two arguments:
                    // `iter(xs.pop, None)`, `starmap(d.get, pairs)`.)
                    if args.len() > 2 {
                        return None;
                    }
                    let kind = admit(self.leaf_call_kind(b)?)?;
                    let mut call = [const { Object::None }; 3];
                    call[0] = bm.receiver.clone();
                    for (slot, a) in call[1..].iter_mut().zip(args) {
                        *slot = a.clone();
                    }
                    self.leaf_builtin_call(kind, b, &call[..=args.len()])?.ok()
                }
                Object::Builtin(b)
                    if b.binds_instance && matches!(bm.receiver, Object::Instance(_)) =>
                {
                    let [a] = args else {
                        return None;
                    };
                    match self.leaf_call_kind(b)? {
                        // `d.get` of a dict subclass's instance that reads as
                        // its payload does (`max(counts, key=counts.get)`):
                        // the payload's own.
                        kind @ LeafKind::DictGet => {
                            let payload = Interpreter::plain_dict_payload(&bm.receiver)?;
                            let call = [Object::Dict(payload.clone()), a.clone()];
                            self.leaf_builtin_call(kind, b, &call)?.ok()
                        }
                        // A leaf method's fast half bound to an instance of
                        // a built-in subclass (`map(_Quoter(dict).__getitem__,
                        // bs)` in `urllib.parse.quote`), which settles what
                        // it can natively, or a method that is a leaf whole
                        // (`map(window.append, xs)` of a deque).
                        kind @ (LeafKind::Fast(_) | LeafKind::Opaque) => {
                            let kind = admit(kind)?;
                            let call = [bm.receiver.clone(), a.clone()];
                            self.leaf_builtin_call(kind, b, &call)?.ok()
                        }
                        _ => None,
                    }
                }
                _ => None,
            },
            // An instance whose class's `__call__` is a registered leaf
            // half (`key=attrgetter("x")`, `map(itemgetter(0), ...)`).
            // (Its half found once per class version; a half counts as an
            // effect, as `admit` counts one.)
            // An `operator` getter of one index, key or attribute name:
            // the item's part, a plain read (so a caller that allows no
            // effects takes it too: `filter(attrgetter("ok"), rows)`).
            Object::Instance(inst) => {
                // (A Python `__call__`: the leaf over the instance first.)
                if let Some(f) = Self::instance_call_function(inst) {
                    return self.call_pure_leaf_with(&f, Some(func), args);
                }
                let [a] = args else {
                    // (A `partial` takes any number: `reduce`'s pair.)
                    return if Self::is_plain_partial(inst) {
                        self.call_partial_leaf(inst, args)
                            .or_else(|| self.partial_native_pos(inst, args, admit))
                    } else {
                        None
                    };
                };
                if let Some(v) =
                    Self::getter_part(inst).and_then(|shape| crate::part_value(&shape, a))
                {
                    return Some(v);
                }
                // A placeholder-free `functools.partial` of a pure-leaf
                // Python function: evaluated in place over its stored
                // arguments, its stored keywords and the item.
                // (Or of a native leaf builtin: `map(partial(add, 1), xs)`.)
                if Self::is_plain_partial(inst) {
                    return self
                        .call_partial_leaf(inst, args)
                        .or_else(|| self.partial_native_pos(inst, args, admit));
                }
                // An `operator.methodcaller` whose method is a pure-leaf
                // Python function of the item's plain class: evaluated in
                // place with the item first, then the stored arguments.
                // (Any other item, a `str` or a list say, is the
                // registered half's below: its builtin method's leaf body.
                // Declining here sent `map(methodcaller("upper"), names)`
                // through the attribute read, a bound method and the
                // general call for every item.)
                if matches!(a, Object::Instance(_)) && Self::is_methodcaller(inst) {
                    let (f, stored) = crate::stdlib::operator_accel::methodcaller_target(inst, a)?;
                    let Object::Tuple(stored) = &stored else {
                        return None;
                    };
                    return self.call_pure_leaf_with(&f, Some(a), stored);
                }
                // An instance whose class's `__call__` is a registered leaf
                // half: its half found once per class version (a half
                // counts as an effect, as `admit` counts one).
                if !effects {
                    return None;
                }
                let f = self.instance_call_fast(func)?;
                // SAFETY: bitwise views of the live callable and argument,
                // never dropped (the half clones what it keeps).
                let views = std::mem::ManuallyDrop::new(unsafe {
                    [std::ptr::read(func), std::ptr::read(a)]
                });
                f(&views[..])?.ok()
            }
            _ => None,
        }
    }

    /// The part an `operator.itemgetter` of one int index or `str` key,
    /// or an `operator.attrgetter` of one dotless name, reads from its
    /// argument (the class's native `__call__` remembered per class
    /// version).
    fn getter_part(inst: &PyInstance) -> Option<crate::PartShape> {
        let call = Self::instance_call_native(inst)?;
        // SAFETY: a read that runs no code, what it finds cloned out.
        let slots = unsafe { inst.slots.peek() }?;
        match call.name {
            ".itemgetter.__call__" => match slots.get_hinted(0, "_items")? {
                Object::Tuple(items) => match &items[..] {
                    [Object::Int(i)] => Some(crate::PartShape::Index(*i)),
                    [key @ Object::Str(_)] => Some(crate::PartShape::Key(key.clone())),
                    _ => None,
                },
                _ => None,
            },
            ".attrgetter.__call__" => match slots.get_hinted(0, "_attrs")? {
                Object::Tuple(attrs) => match &attrs[..] {
                    [name @ Object::Str(s)] if !s.as_bytes().contains(&b'.') => {
                        Some(crate::PartShape::Attr(name.clone()))
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }

    /// The fast half of an instance's class's native `__call__`
    /// (`attrgetter("x")`, `itemgetter(0)`), for a caller that calls it per
    /// item (a sort's key) to resolve once; it takes the instance first.
    pub(crate) fn instance_call_fast(&self, func: &Object) -> Option<crate::leaf_builtins::Fast> {
        use crate::types::LeafAttrKind as K;
        let Object::Instance(i) = func else {
            return None;
        };
        if crate::gil::free_threading_enabled() {
            return None;
        }
        // (Found once per class version: a callback calls one key function
        // for every item.)
        let cls = i.cls_raw();
        let ver = cls.attr_version.get();
        let key = crate::types::AttrKey::vm(crate::types::vm_key::CALL_LEAF);
        match cls.leaf_attrs.get(key, ver) {
            Some(K::LeafFast(f)) => return Some(*f),
            Some(_) => return None,
            None => {}
        }
        if crate::object::exotic_str_keys_possible() {
            return None;
        }
        let fast = match cls.lookup("__call__") {
            Some(Object::Builtin(b)) => match self.leaf_call_kind(&b) {
                Some(LeafKind::Fast(f)) => Some(f),
                _ => None,
            },
            _ => None,
        };
        cls.leaf_attrs
            .set(key, ver, fast.map_or(K::Other, K::LeafFast));
        fast
    }

    /// `groupby_step` when taking the next value and computing its key
    /// run no code: the value and its key, the value taken, or `Some(None)`
    /// at a plain cursor's end that lets go of nothing loud. `None`
    /// (nothing consumed) otherwise.
    fn groupby_step_pure(
        &self,
        source: &mut Object,
        keyfunc: &Object,
    ) -> Option<Option<(Object, Object)>> {
        // (A key that takes a call skips the item's peek.)
        if matches!(keyfunc, Object::Function(_)) && !pure_callback_maybe(keyfunc) {
            return None;
        }
        // Over another adapter (`groupby(chain(xs, ys), key)`): its item
        // taken, and put back ahead of it for a key that declines.
        if quiet::steps_whole(source) {
            let Some(value) = self.quiet_step(source)? else {
                return Some(None);
            };
            let key = match keyfunc {
                Object::None => value.clone(),
                f => match self.pure_callback(f, std::slice::from_ref(&value), true) {
                    Some(key) => key,
                    None => {
                        put_ahead(source, value);
                        return None;
                    }
                },
            };
            return Some(Some((value, key)));
        }
        let Object::Iter(c) = &*source else {
            return None;
        };
        let Some(value) = cursor_peek(c) else {
            // The source's end, which leaves the state as it is.
            return cursor_end_quietly(source).map(|_| None);
        };
        let key = match keyfunc {
            Object::None => value.clone(),
            f => self.pure_callback(f, std::slice::from_ref(&value), true)?,
        };
        cursor_advance(c)?;
        Some(Some((value, key)))
    }

    /// The rest of the group `g` into `out` while its parent steps a plain
    /// cursor under a builtin key with a leaf half (`groupby(xs,
    /// key=len)`): each step as [`Self::grouper_peek`] and
    /// [`grouper_take`] take it, with the key's kind resolved once. `true`
    /// at the group's end (the next value held, or the source's quiet
    /// end); `false` where a step can't be taken here (left, as the steps
    /// before it left the state, to the per-step loop).
    fn grouper_drain_keyed(&self, g: &Rc<PyLazyIter>, out: &mut Vec<Object>) -> bool {
        // SAFETY: reads that run no code but the key's leaf half, which
        // can't reach either adapter; the views end here.
        let Some(LazyIterKind::Grouper { parent, tgtkey }) = (unsafe { g.state.peek() }) else {
            return false;
        };
        let Some(LazyIterKind::GroupBy {
            source,
            keyfunc: Object::Builtin(b),
            currkey,
            currvalue,
            currgrouper,
            ..
        }) = (unsafe { parent.state.peek_mut() })
        else {
            return false;
        };
        let source: &Object = source;
        let Object::Iter(c) = source else {
            return false;
        };
        if b.binds_instance
            || !currgrouper
                .as_ref()
                .is_some_and(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(g)))
        {
            return false;
        }
        let Some(kind) = self.leaf_call_kind(b) else {
            return false;
        };
        loop {
            if currvalue.is_none() {
                let Some(value) = cursor_peek(c) else {
                    // The source's end, which leaves the state as it is.
                    return cursor_end_quietly(source).is_some();
                };
                let Some(Ok(key)) = self.leaf_builtin_call(kind, b, std::slice::from_ref(&value))
                else {
                    return false;
                };
                if cursor_advance(c).is_none() {
                    return false;
                }
                let old = (currkey.replace(key), currvalue.replace(value));
                drop(old);
            }
            let Some(curr) = currkey.as_ref() else {
                return true;
            };
            match native_key_eq(tgtkey, curr) {
                Some(true) => {}
                Some(false) => return true,
                None => return false,
            }
            let (Some(v), old) = (currvalue.take(), currkey.take()) else {
                return false;
            };
            drop(old);
            out.push(v);
        }
    }

    /// A `groupby` group's next value, left held by its parent (a whole
    /// step, as the general one would leave it) for [`grouper_take`]:
    /// `Some(None)` at the group's end, `None` for a step these can't take.
    fn grouper_peek(&self, g: &Rc<PyLazyIter>) -> Option<Option<Object>> {
        // SAFETY: reads that run no code but the pure key function, which
        // can't reach either adapter; the views end here.
        let Some(LazyIterKind::Grouper { parent, tgtkey }) = (unsafe { g.state.peek() }) else {
            return None;
        };
        let LazyIterKind::GroupBy {
            source,
            keyfunc,
            currkey,
            currvalue,
            currgrouper,
            ..
        } = (unsafe { parent.state.peek_mut() })?
        else {
            return Some(None);
        };
        if !currgrouper
            .as_ref()
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(g)))
        {
            return Some(None);
        }
        if currvalue.is_none() {
            let Some((value, key)) = self.groupby_step_pure(source, keyfunc)? else {
                return Some(None);
            };
            let old = (currkey.replace(key), currvalue.replace(value));
            drop(old);
        }
        let Some(curr) = currkey.as_ref() else {
            return Some(None);
        };
        if !native_key_eq(tgtkey, curr)? {
            return Some(None);
        }
        Some(Some(currvalue.clone()?))
    }

    /// One item of `source` for [`Self::lazy_gen_pair`]: a generator's
    /// next yield by its native code ([`Self::gen_native_next`]), or a
    /// plain cursor's next item. `None` for anything else, and for a
    /// generator that didn't yield (finished, raised, stopped partway, or
    /// turned away untouched: the general step finds it as it is).
    #[cfg(feature = "jit")]
    #[inline]
    fn lazy_gen_pull(
        &mut self,
        source: &Object,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        match source {
            Object::Generator(g) => self.gen_lane_next(g, snap_gen, dead, depth_cell),
            Object::Iter(c) => {
                let v = cursor_peek(c)?;
                cursor_advance(c)?;
                Some(v)
            }
            Object::LazyIter(_) => self.gen_source_item(source, true, snap_gen, dead, depth_cell),
            _ => None,
        }
    }

    /// The sources of an adapter [`Self::lazy_gen_pair`] steps: an
    /// `enumerate` over a generator (the second `None`), or a non-strict
    /// two-source `zip` holding nothing with a generator among its sources
    /// and the other a generator or a cursor. `None` for anything else.
    pub(crate) fn gen_pair_sources(l: &PyLazyIter) -> Option<(Object, Option<Object>)> {
        let direct = |s: &Object| matches!(s, Object::Generator(_)) || matches!(s, Object::Iter(_));
        // SAFETY: a read that runs no code; the view ends with the match.
        match unsafe { l.state.peek() }? {
            // (Past what a loop ran ahead: see `ahead_at`.)
            LazyIterKind::Enumerate {
                source,
                count,
                count_big: None,
            } if *count < i64::MAX && over_generator(source) => Some((source.clone(), None)),
            LazyIterKind::Zip {
                iters,
                strict: false,
                held,
                ..
            } if held.is_empty() => match iters.as_slice() {
                [a, b]
                    if direct(a)
                        && direct(b)
                        && (matches!(a, Object::Generator(_))
                            || matches!(b, Object::Generator(_))) =>
                {
                    Some((a.clone(), Some(b.clone())))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// One step of the adapter `l` whose sources [`Self::gen_pair_sources`]
    /// gave (`a`, and for a `zip` `b`), each stepped through the iterator
    /// protocol as the adapter's general step steps it (the calling
    /// activation published by the caller): the pair, `None` at the end
    /// of either source (what a `zip`'s first gave is released, as the
    /// `zip` drops it), or a source's raise.
    pub(crate) fn gen_pair_step(
        &mut self,
        l: &Rc<PyLazyIter>,
        a: &Object,
        b: Option<&Object>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<(Object, Object)>, RuntimeError> {
        let Some(x) = self.seq_step_source(a, globals)? else {
            return Ok(None);
        };
        let Some(b) = b else {
            // `enumerate`: the index, counted now that the item is in hand.
            {
                let mut st = l.state.borrow_mut();
                if let LazyIterKind::Enumerate {
                    count,
                    count_big: None,
                    ..
                } = &mut *st
                {
                    if let Some(next) = count.checked_add(1) {
                        return Ok(Some((Object::Int(std::mem::replace(count, next)), x)));
                    }
                }
            }
            // (A count past the machine word, or a state the body replaced
            // under the step: the general pairing's.)
            let pair = Self::enumerate_advance(l, x);
            let Object::Tuple(t) = &pair else {
                unreachable!("a pair")
            };
            return Ok(Some((t[0].clone(), t[1].clone())));
        };
        match self.seq_step_source(b, globals) {
            Ok(Some(y)) => Ok(Some((x, y))),
            Ok(None) => {
                self.release(x);
                Ok(None)
            }
            Err(e) => {
                self.release(x);
                Err(e)
            }
        }
    }

    /// [`Self::ahead_step`] of an `enumerate`, a `chain` or an `islice`
    /// right over its generator.
    #[cfg(feature = "jit")]
    #[inline]
    fn ahead_direct(l: &Rc<PyLazyIter>, item: Option<Object>) -> AheadGot {
        let given = |item: Option<Object>, src: &Object| item.or_else(|| take_waiting(src));
        // SAFETY: nothing below runs code; the view ends with the match.
        let v = match unsafe { l.state.peek_mut() } {
            Some(LazyIterKind::Enumerate {
                source,
                count,
                count_big: None,
            }) => {
                let v = given(item, source);
                if let Some(next) = count.checked_add(1) {
                    let i = std::mem::replace(count, next);
                    return match v {
                        Some(v) => AheadGot::Pair(Object::Int(i), v),
                        None => {
                            *count = i;
                            AheadGot::No
                        }
                    };
                }
                v
            }
            Some(LazyIterKind::Chain {
                active: Some(source),
                ..
            }) => {
                return given(item, source).map_or(AheadGot::No, AheadGot::Item);
            }
            Some(LazyIterKind::Islice {
                source,
                next_idx,
                pos,
                stop,
                step,
                done: false,
            }) if *pos <= *next_idx && stop.is_none_or(|s| *next_idx < s) => {
                let Some(v) = given(item, source) else {
                    return AheadGot::No;
                };
                *pos += 1;
                if *pos <= *next_idx {
                    return AheadGot::More;
                }
                *next_idx = next_idx.saturating_add(*step);
                if let Some(s) = stop {
                    *next_idx = (*next_idx).min(*s);
                }
                return AheadGot::Item(v);
            }
            _ => item,
        };
        if let Some(v) = v {
            ahead_put(l, v);
        }
        AheadGot::No
    }

    /// The step of the adapter `l`, whose [`ahead_lane`] is `lane`, on
    /// `item`, which the generator at that address gave when the loop ran
    /// it (see [`ahead_at`]), or on the one waiting ahead of it.
    #[cfg(feature = "jit")]
    pub(crate) fn ahead_step(
        &mut self,
        l: &Rc<PyLazyIter>,
        lane: GenLane,
        item: Option<(usize, Object)>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> AheadGot {
        if lane == GenLane::Never {
            return Self::ahead_direct(l, item.map(|(_, v)| v));
        }
        self.gen_handoff = item;
        self.gen_ahead = true;
        let got = match lane {
            GenLane::One => self
                .lazy_gen_one(l, snap_gen, dead, depth_cell)
                .map(AheadGot::Item),
            GenLane::Row => self
                .lazy_gen_row(l, snap_gen, dead, depth_cell)
                .map(AheadGot::Item),
            GenLane::Pair => self
                .lazy_gen_pair(l, snap_gen, dead, depth_cell)
                .map(|(x, y)| AheadGot::Pair(x, y)),
            GenLane::No | GenLane::Never => None,
        };
        self.gen_ahead = false;
        let left = self.gen_handoff.take();
        match (got, left) {
            (Some(got), None) => got,
            (got, Some((_, v))) => {
                ahead_put(l, v);
                got.unwrap_or(AheadGot::No)
            }
            (None, None) if matches!(ahead_at(l), AheadAt::Waiting) => AheadGot::No,
            (None, None) => AheadGot::More,
        }
    }

    /// One step of `enumerate(gen)`, or of a two-source `zip` with a
    /// generator among its sources (the other a generator or a plain
    /// cursor), from a running activation whose recursion depth is at
    /// `depth_cell`: the pair's two items, each generator stepped by its
    /// native code where it stands. The general step of such an adapter
    /// runs in the core loop's lane, with the calling activation published
    /// and the generator resumed through three more layers: about 1,600
    /// instructions an item for `for i, x in enumerate(gen)`, against 550
    /// this way.
    ///
    /// `None` when the step isn't one of these or a source didn't give an
    /// item. Nothing is lost then: a `zip` holds what its first source gave
    /// (`LazyIterKind::Zip::held`) for the general step, which goes on
    /// from the second, and a generator that finished, raised or stopped
    /// partway is found as it is by that step.
    #[cfg(feature = "jit")]
    pub(crate) fn lazy_gen_pair(
        &mut self,
        l: &Rc<PyLazyIter>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<(Object, Object)> {
        // (A source generator that finishes under this step says so: see
        // `Self::gen_lane_ended`.)
        self.gen_lane_ended = false;
        // `enumerate` over another adapter that steps a generator
        // (`enumerate(zip(gen, xs))`, `enumerate(map(f, gen))`): that
        // adapter's own step here, one level down.
        // SAFETY: a read that runs no code; the view ends with the match.
        if let Some(LazyIterKind::Enumerate {
            source: source @ Object::LazyIter(inner),
            count,
            count_big: None,
        }) = unsafe { l.state.peek() }
        {
            if over_generator(source) {
                let source = source.clone();
                let x = self.gen_source_item(&source, true, snap_gen, dead, depth_cell)?;
                return Self::enumerate_counted(l, x);
            }
            if *count == i64::MAX {
                return None;
            }
            let inner = inner.clone();
            let x = self.lazy_gen_item(&inner, snap_gen, dead, depth_cell)?;
            return Self::enumerate_counted(l, x);
        }
        // The sources are copied out: a generator's body may reach this
        // very adapter, so no view of its state survives a step.
        let (a, b) = Self::gen_pair_sources(l)?;
        let x = self.lazy_gen_pull(&a, snap_gen, dead, depth_cell)?;
        let Some(b) = b else {
            return Self::enumerate_counted(l, x);
        };
        match self.lazy_gen_pull(&b, snap_gen, dead, depth_cell) {
            Some(y) => Some((x, y)),
            None => {
                if let LazyIterKind::Zip { held, .. } = &mut *l.state.borrow_mut() {
                    held.push(x);
                }
                None
            }
        }
    }

    /// `enumerate`'s pair for `x`, its source's item just taken: the index,
    /// counted now that the item is in hand.
    #[cfg(feature = "jit")]
    #[inline]
    fn enumerate_counted(l: &Rc<PyLazyIter>, x: Object) -> Option<(Object, Object)> {
        let mut st = l.state.borrow_mut();
        if let LazyIterKind::Enumerate {
            count,
            count_big: None,
            ..
        } = &mut *st
        {
            if let Some(next) = count.checked_add(1) {
                let i = std::mem::replace(count, next);
                return Some((Object::Int(i), x));
            }
        }
        // (A count past the machine word, or a state that the body replaced
        // under the step: the general pairing's.)
        drop(st);
        let pair = Self::enumerate_advance(l, x);
        let Object::Tuple(t) = &pair else {
            return None;
        };
        Some((t[0].clone(), t[1].clone()))
    }

    /// One item of the adapter `l`, itself another adapter's source (see
    /// [`gen_source`]), by the step of its own that steps a generator: a
    /// pair's or a row's tuple, or [`Self::lazy_gen_one`]'s item. `None`
    /// when none of them takes it, with what a step took kept where the
    /// general step finds it.
    #[cfg(feature = "jit")]
    fn lazy_gen_item(
        &mut self,
        l: &Rc<PyLazyIter>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        let lane = if self.gen_ahead {
            lazy_gen_lane_of(l, true, true)
        } else {
            lazy_gen_lane(l, true)
        };
        match lane {
            GenLane::No | GenLane::Never => None,
            GenLane::One => self.lazy_gen_one_at(l, true, snap_gen, dead, depth_cell),
            GenLane::Row => self.lazy_gen_row_at(l, true, snap_gen, dead, depth_cell),
            GenLane::Pair => {
                let (a, b) = Self::gen_pair_sources(l)?;
                let x = self.lazy_gen_pull(&a, snap_gen, dead, depth_cell)?;
                let Some(b) = b else {
                    let (i, x) = Self::enumerate_counted(l, x)?;
                    return Some(Object::new_tuple_array([i, x]));
                };
                match self.lazy_gen_pull(&b, snap_gen, dead, depth_cell) {
                    Some(y) => Some(Object::new_tuple_array([x, y])),
                    None => {
                        if let LazyIterKind::Zip { held, .. } = &mut *l.state.borrow_mut() {
                            held.push(x);
                        }
                        None
                    }
                }
            }
        }
    }

    /// `g`'s next yield by its native code ([`Self::gen_native_next`]),
    /// for an adapter's lane. `None` when it gave none; a value it
    /// returned instead is kept for the adapter's general step when that
    /// step's caller asked (see `gen_lane_stop`), and dropped otherwise
    /// (a loop's end has no use for it).
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn gen_lane_next(
        &mut self,
        g: &Rc<crate::object::PyGenerator>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        // (What the loop ran it for already: see `Self::ahead_step`.)
        if let Some((of, _)) = &self.gen_handoff {
            if *of == Rc::as_ptr(g) as usize {
                return self.gen_handoff.take().map(|(_, v)| v);
            }
        }
        match self.gen_native_next(g, snap_gen, dead, depth_cell, 0) {
            crate::gen_fast::GenNext::Yielded(v) => Some(v),
            crate::gen_fast::GenNext::Exhausted(v) => {
                self.gen_lane_ended = true;
                self.gen_lane_returned(v);
                None
            }
            // (Whatever a loop in its body left there isn't this step's.)
            _ => {
                self.gen_lane_ended = false;
                None
            }
        }
    }

    /// [`Self::gen_lane_next`]'s note of what a generator returned.
    #[cfg(feature = "jit")]
    #[cold]
    fn gen_lane_returned(&mut self, v: Object) {
        if self.gen_lane_stop.0 && !matches!(v, Object::None) {
            self.gen_lane_stop.1 = Some(v);
        }
    }

    /// Forget what a generator returned under a lane ([`Self::gen_lane_next`]):
    /// the adapter asking goes on past its source's end (`chain` to its
    /// next iterable, `zip_longest` to its fill value), as the
    /// `StopIteration` it clears would be gone.
    #[cfg(feature = "jit")]
    #[inline]
    fn gen_lane_forget(&mut self) {
        if self.gen_lane_stop.0 {
            self.gen_lane_stop.1 = None;
        }
    }

    /// One item of `src`, a source [`gen_source`] admits: a generator's
    /// next yield by its native code ([`Self::gen_native_next`]), or
    /// (unless the adapter asking is itself `nested`) an adapter's by its
    /// own lane ([`Self::lazy_gen_item`]). `None` when it gave none (the
    /// general step finds it as it stands).
    #[cfg(feature = "jit")]
    #[inline]
    fn gen_source_item(
        &mut self,
        src: &Object,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        // Past an emptied put-back wrapper, whose source is copied out.
        let through;
        let src = match src {
            // SAFETY: a read that runs no code; nothing of the wrapper is
            // viewed across the step.
            Object::LazyIter(w) => match unsafe { w.state.peek() } {
                Some(LazyIterKind::Ahead { item: None, rest }) => {
                    through = rest.clone();
                    &through
                }
                Some(LazyIterKind::Ahead { .. }) => return take_waiting(src),
                _ => src,
            },
            _ => src,
        };
        match src {
            Object::Generator(g) => self.gen_lane_next(g, snap_gen, dead, depth_cell),
            Object::LazyIter(inner) if !nested => {
                self.lazy_gen_item(inner, snap_gen, dead, depth_cell)
            }
            _ => None,
        }
    }

    /// One step of a `zip` of up to six sources (not strict, holding
    /// nothing), or of a `zip_longest` of up to six with every source
    /// live, each source a plain cursor or one [`gen_source`] admits and
    /// one at least the latter, from a running activation (see
    /// [`Self::lazy_gen_pair`]): the row's tuple, each generator stepped
    /// by its native code where it stands. `None` when the step isn't one
    /// of these or a source didn't give an item, and nothing is lost: a
    /// `zip` holds what its first sources gave for the general step, and
    /// a `zip_longest`'s items go back ahead of their sources (each
    /// becomes a `chain` of the two), which that step then finds first.
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn lazy_gen_row(
        &mut self,
        l: &Rc<PyLazyIter>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        self.lazy_gen_row_at(l, false, snap_gen, dead, depth_cell)
    }

    /// [`Self::lazy_gen_row`], for an adapter that may be `nested` as
    /// another's source. The caller has [`lazy_gen_lane`]'s
    /// [`GenLane::Row`] for `l` as it stands.
    #[cfg(feature = "jit")]
    fn lazy_gen_row_at(
        &mut self,
        l: &Rc<PyLazyIter>,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        use std::mem::MaybeUninit;
        // SAFETY: a read that runs no code; the view ends with the match.
        let (n, longest) = match unsafe { l.state.peek() }? {
            LazyIterKind::Zip {
                iters,
                strict: false,
                held,
                ..
            } if held.is_empty() => (iters.len(), false),
            LazyIterKind::ZipLongest {
                iters, numactive, ..
            } if *numactive == iters.len() => (iters.len(), true),
            _ => return None,
        };
        let mut row = [const { MaybeUninit::<Object>::uninit() }; ROW_WIDTH];
        let of = if longest { RowOf::Longest } else { RowOf::Zip };
        if !self.gen_row_pull(l, n, of, nested, &mut row, snap_gen, dead, depth_cell) {
            return None;
        }
        // SAFETY: all `n` slots were written, and each is read once.
        let at = |i: usize| unsafe { row[i].assume_init_read() };
        Some(match n {
            2 => Object::new_tuple_array([at(0), at(1)]),
            3 => Object::new_tuple_array([at(0), at(1), at(2)]),
            4 => Object::new_tuple_array([at(0), at(1), at(2), at(3)]),
            _ => Object::new_tuple((0..n).map(at).collect()),
        })
    }

    /// The next item of each of the first `n` sources of `l`, an adapter
    /// of the kind `of` (a `zip`, a `zip_longest` with every source live,
    /// or a `map`) whose sources are plain cursors and ones
    /// [`gen_source`] admits, into `row`: each cursor read in place, each
    /// generator stepped by its native code where it stands. `false`
    /// when a source didn't give one (or `n` is more than a row holds),
    /// with what the earlier ones gave kept for the general step
    /// ([`Self::row_put_back`]) and `row` empty again.
    #[cfg(feature = "jit")]
    #[allow(clippy::too_many_arguments)]
    fn gen_row_pull(
        &mut self,
        l: &Rc<PyLazyIter>,
        n: usize,
        of: RowOf,
        nested: bool,
        row: &mut [std::mem::MaybeUninit<Object>; ROW_WIDTH],
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> bool {
        if !(1..=ROW_WIDTH).contains(&n) {
            return false;
        }
        let mut got = 0;
        while got < n {
            // Each source is read afresh and nothing of the adapter's
            // state is viewed across a step: a generator's body may
            // reach this very adapter.
            // SAFETY: a read that runs no code, ending before the step.
            let src = match (unsafe { l.state.peek() }, of) {
                (Some(LazyIterKind::Zip { iters, .. }), RowOf::Zip)
                | (Some(LazyIterKind::Map { iters, .. }), RowOf::Map) => iters.get(got),
                (Some(LazyIterKind::ZipLongest { iters, .. }), RowOf::Longest) => {
                    iters.get(got).and_then(Option::as_ref)
                }
                _ => None,
            };
            if let Some(v) = src.and_then(take_waiting) {
                row[got].write(v);
                got += 1;
                continue;
            }
            let v = match src.and_then(past_ahead) {
                Some(Object::Iter(c)) => cursor_peek(c).and_then(|v| cursor_advance(c).map(|()| v)),
                Some(src @ (Object::Generator(_) | Object::LazyIter(_))) => {
                    let src = src.clone();
                    self.gen_source_item(&src, nested, snap_gen, dead, depth_cell)
                }
                _ => None,
            };
            let Some(v) = v else {
                // SAFETY: the first `got` slots were written.
                let taken = row[..got]
                    .iter()
                    .map(|s| unsafe { s.assume_init_read() })
                    .collect();
                Self::row_put_back(l, taken, of);
                // (A `zip_longest` goes on past a source's end.)
                if of == RowOf::Longest {
                    self.gen_lane_forget();
                }
                return false;
            };
            row[got].write(v);
            got += 1;
        }
        true
    }

    /// What [`Self::gen_row_pull`] took for a row it couldn't finish, kept
    /// for the general step: a `zip`'s held, a `zip_longest`'s or a
    /// `map`'s each ahead of its source (which becomes a `chain` of the
    /// two).
    #[cfg(feature = "jit")]
    #[cold]
    fn row_put_back(l: &Rc<PyLazyIter>, row: Vec<Object>, of: RowOf) {
        if row.is_empty() {
            return;
        }
        let ahead = put_ahead;
        let mut st = l.state.borrow_mut();
        match (&mut *st, of) {
            (LazyIterKind::Zip { held, .. }, RowOf::Zip) => held.extend(row),
            (LazyIterKind::ZipLongest { iters, .. }, RowOf::Longest) => {
                for (slot, v) in iters.iter_mut().zip(row) {
                    if let Some(src) = slot {
                        ahead(src, v);
                    }
                }
            }
            (LazyIterKind::Map { iters, .. }, RowOf::Map) => {
                for (src, v) in iters.iter_mut().zip(row) {
                    ahead(src, v);
                }
            }
            // (The body replaced the adapter's state: the items go where
            // a general step's would, nowhere. Dropping them runs nothing
            // here: a finalizer is queued.)
            _ => {}
        }
    }

    /// One step of an adapter with one source that [`gen_source`] admits
    /// (`itertools.chain` whose current iterable is a generator, `islice`,
    /// `filter`, `map`, `takewhile`, `accumulate`, ... over one: see
    /// [`lazy_gen_lane`]), from a running activation (see
    /// [`Self::lazy_gen_pair`]): the item, the generator stepped by its
    /// native code where it stands and any callback called in place.
    /// `None` for any other adapter, and whenever no item came of it: the
    /// general step finds the generator, and the adapter, as they are (an
    /// `islice`'s skipped items are counted as they're taken; an item a
    /// callback couldn't take in place goes back ahead of its source).
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn lazy_gen_one(
        &mut self,
        l: &Rc<PyLazyIter>,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        self.lazy_gen_one_at(l, false, snap_gen, dead, depth_cell)
    }

    /// [`Self::lazy_gen_one`], for an adapter that may be `nested` as
    /// another's source. The caller has [`lazy_gen_lane`]'s
    /// [`GenLane::One`] for `l` as it stands: the source is one
    /// [`gen_source`] admits and any callback one that may run no frame.
    #[cfg(feature = "jit")]
    fn lazy_gen_one_at(
        &mut self,
        l: &Rc<PyLazyIter>,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        // (The source and callback are copied out: the source's body may
        // reach this adapter.)
        // SAFETY: a read that runs no code; the view ends with the match.
        let (source, skip) = match unsafe { l.state.peek() }? {
            // `map(f, gen)` and `starmap(f, gen)`.
            LazyIterKind::Map { func, iters, .. } => {
                let f = func.clone();
                let [source] = iters.as_slice() else {
                    let n = iters.len();
                    return self.lazy_gen_map_row(l, &f, n, nested, snap_gen, dead, depth_cell);
                };
                let src = source.clone();
                return self.lazy_gen_map(l, &f, &src, false, nested, snap_gen, dead, depth_cell);
            }
            LazyIterKind::StarMap { func, source } => {
                let (f, src) = (func.clone(), source.clone());
                return self.lazy_gen_map(l, &f, &src, true, nested, snap_gen, dead, depth_cell);
            }
            // `filter(pred, gen)`, `filterfalse(pred, gen)`,
            // `takewhile(pred, gen)` and a `dropwhile(pred, gen)` still
            // dropping (`None` and `bool` test the item itself).
            LazyIterKind::Filter { func, source } => {
                let (f, src, how) = (func.clone(), source.clone(), GenPred::Filter);
                return self.lazy_gen_pred(l, &f, &src, how, nested, snap_gen, dead, depth_cell);
            }
            LazyIterKind::FilterFalse { func, source } => {
                let (f, src, how) = (func.clone(), source.clone(), GenPred::FilterFalse);
                return self.lazy_gen_pred(l, &f, &src, how, nested, snap_gen, dead, depth_cell);
            }
            LazyIterKind::TakeWhile {
                func,
                source,
                stopped: false,
            } => {
                let (f, src, how) = (func.clone(), source.clone(), GenPred::TakeWhile);
                return self.lazy_gen_pred(l, &f, &src, how, nested, snap_gen, dead, depth_cell);
            }
            LazyIterKind::DropWhile {
                func,
                source,
                started: false,
            } => {
                let (f, src, how) = (func.clone(), source.clone(), GenPred::DropWhile);
                return self.lazy_gen_pred(l, &f, &src, how, nested, snap_gen, dead, depth_cell);
            }
            // (Past what it dropped, its source's items as they come.)
            LazyIterKind::DropWhile {
                source,
                started: true,
                ..
            } => (source.clone(), None),
            // A `chain`'s current iterable's likewise; what it returns at
            // its end goes nowhere (the `chain` moves on).
            LazyIterKind::Chain {
                active: Some(source),
                ..
            } => {
                let mut source = source.clone();
                loop {
                    let v = self.gen_source_item(&source, nested, snap_gen, dead, depth_cell);
                    if v.is_some() {
                        return v;
                    }
                    self.gen_lane_forget();
                    self.gen_lane_ended = false;
                    // On to its next iterable.
                    // SAFETY: this thread's flag.
                    if unsafe { (*dead).get() }
                        || crate::hot_gates::loop_gen() != snap_gen
                        || !chain_move_on(l)
                    {
                        return None;
                    }
                    // SAFETY: a read that runs no code; the view ends with
                    // the copy.
                    source = match unsafe { l.state.peek() }? {
                        LazyIterKind::Chain {
                            active: Some(next @ Object::Generator(_)),
                            ..
                        } if gen_source(next, nested, self.gen_ahead) => next.clone(),
                        _ => return chain_step(l),
                    };
                }
            }
            // `accumulate(gen)` and `accumulate(gen, f)` past any initial
            // value.
            LazyIterKind::Accumulate {
                source,
                initial: None,
                ..
            } => {
                let source = source.clone();
                return self.lazy_gen_accumulate(l, &source, nested, snap_gen, dead, depth_cell);
            }
            // `pairwise(gen)` past its first pair.
            LazyIterKind::Pairwise {
                source: Some(source),
                old: Some(_),
            } => {
                let source = source.clone();
                let v = self.gen_source_item(&source, nested, snap_gen, dead, depth_cell)?;
                let old = match &mut *l.state.borrow_mut() {
                    LazyIterKind::Pairwise { old: Some(old), .. } => {
                        Some(std::mem::replace(old, v.clone()))
                    }
                    _ => None,
                };
                return match old {
                    Some(old) => Some(Object::new_tuple_array([old, v])),
                    // (The body changed the adapter under the step.)
                    None => {
                        Self::filter_put_back(l, v);
                        None
                    }
                };
            }
            LazyIterKind::Islice {
                source,
                next_idx,
                pos,
                stop,
                done: false,
                ..
            } if *pos <= *next_idx && stop.is_none_or(|s| *next_idx < s) => {
                (source.clone(), Some(*next_idx - *pos))
            }
            _ => return None,
        };
        let Some(skip) = skip else {
            return self.gen_source_item(&source, nested, snap_gen, dead, depth_cell);
        };
        // `islice`: the items before the next one to give are taken first.
        for _ in 0..skip {
            drop(self.gen_source_item(&source, nested, snap_gen, dead, depth_cell)?);
            if let LazyIterKind::Islice { pos, .. } = &mut *l.state.borrow_mut() {
                *pos += 1;
            }
        }
        let item = self.gen_source_item(&source, nested, snap_gen, dead, depth_cell)?;
        if let LazyIterKind::Islice {
            next_idx,
            pos,
            stop,
            step,
            ..
        } = &mut *l.state.borrow_mut()
        {
            *pos += 1;
            *next_idx = next_idx.saturating_add(*step);
            if let Some(s) = stop {
                *next_idx = (*next_idx).min(*s);
            }
        }
        Some(item)
    }

    /// Put `item`, taken from the generator an adapter steps (a `filter`'s
    /// source, a one-source `map`'s, ...), back ahead of it, the adapter's
    /// source becoming a `chain` of the two (see
    /// [`Self::lazy_gen_pred`]): the general step then finds the item
    /// first, as if nothing had taken it.
    #[cfg(feature = "jit")]
    #[cold]
    fn filter_put_back(l: &Rc<PyLazyIter>, item: Object) {
        let mut st = l.state.borrow_mut();
        let slot = match &mut *st {
            LazyIterKind::Filter { source, .. }
            | LazyIterKind::FilterFalse { source, .. }
            | LazyIterKind::TakeWhile { source, .. }
            | LazyIterKind::DropWhile { source, .. }
            | LazyIterKind::StarMap { source, .. }
            | LazyIterKind::Accumulate { source, .. }
            | LazyIterKind::Pairwise {
                source: Some(source),
                ..
            } => Some(source),
            LazyIterKind::Map { iters, .. } if iters.len() == 1 => iters.first_mut(),
            _ => None,
        };
        let Some(source) = slot else {
            // (The generator's body replaced the adapter's state: the
            // item goes where a general step's would, nowhere.)
            drop(st);
            drop(item);
            return;
        };
        put_ahead(source, item);
    }

    /// `func(v)` for an adapter's step over a generator, when the call
    /// runs no frame (see [`Self::pure_callback`]; a builtin's leaf body
    /// directly, as [`Self::map_seq_step`] calls it). `None`, nothing
    /// having happened, for a call that declines or would raise. Without
    /// `effects`, only for callbacks with no effect beyond their result
    /// (the caller may yet decline).
    #[cfg(feature = "jit")]
    #[inline]
    fn quiet_call(&self, func: &Object, args: &[Object], effects: bool) -> Option<Object> {
        match func {
            Object::Builtin(b) if effects => self
                .leaf_call_kind(b)
                .and_then(|k| self.leaf_builtin_call(k, b, args))
                .and_then(Result::ok),
            Object::Function(_) => self.pure_callback_fn(func, args, effects),
            f => self.pure_callback(f, args, effects),
        }
    }

    /// `v`'s truth when testing it runs no code (as
    /// [`Self::lazy_gen_pred`] tests an item).
    #[cfg(feature = "jit")]
    #[inline]
    fn quiet_truth(&self, v: &Object) -> Option<bool> {
        match v {
            Object::Bool(b) => Some(*b),
            Object::Instance(_) if !v.is_same(&crate::vm_singletons::not_implemented()) => {
                self.leaf_instance_truth(v)
            }
            Object::Instance(_) | Object::Foreign(_) | Object::MappingProxyObj(_) => None,
            o if o.truth_dispatches() => None,
            o => Some(o.is_truthy()),
        }
    }

    /// One step of `filter(pred, gen)`, `filterfalse(pred, gen)`,
    /// `takewhile(pred, gen)` or a `dropwhile(pred, gen)` still dropping
    /// (`how`), from a running activation (see [`Self::lazy_gen_one`];
    /// `func` and `source` are the caller's copies of the adapter's, a
    /// source [`gen_source`] admits): the source's items stepped where it
    /// stands
    /// and tested by `func` in place (`None` and `bool` test the item
    /// itself) until one is the step's. An item whose test would run a
    /// frame, or raise, is put back ahead of the source
    /// ([`Self::filter_put_back`]) for the general step. A `takewhile`'s
    /// first failing item is dropped and the adapter stopped, as its
    /// general step leaves it. `None` when no item came of it: the general
    /// step finds the adapter and the source as they stand.
    #[cfg(feature = "jit")]
    #[allow(clippy::too_many_arguments)]
    fn lazy_gen_pred(
        &mut self,
        l: &Rc<PyLazyIter>,
        func: &Object,
        source: &Object,
        how: GenPred,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        let itself = match func {
            Object::None => true,
            Object::Type(t) => Rc::ptr_eq(t, &builtin_types().bool_),
            _ => false,
        };
        loop {
            let v = self.gen_source_item(source, nested, snap_gen, dead, depth_cell)?;
            let truth = if itself {
                self.quiet_truth(&v)
            } else {
                // (The verdict's own truth may yet decline: no effects.)
                self.quiet_call(func, std::slice::from_ref(&v), false)
                    .and_then(|r| {
                        let t = scalar_truth(&r);
                        self.release_item(r);
                        t
                    })
            };
            let Some(truth) = truth else {
                Self::filter_put_back(l, v);
                return None;
            };
            match (how, truth) {
                (GenPred::Filter | GenPred::TakeWhile, true) | (GenPred::FilterFalse, false) => {
                    return Some(v)
                }
                (GenPred::Filter, false)
                | (GenPred::FilterFalse, true)
                | (GenPred::DropWhile, true) => self.release_item(v),
                (GenPred::TakeWhile, false) => {
                    if let LazyIterKind::TakeWhile { stopped, .. } = &mut *l.state.borrow_mut() {
                        *stopped = true;
                    }
                    self.release_item(v);
                    return None;
                }
                (GenPred::DropWhile, false) => {
                    if let LazyIterKind::DropWhile { started, .. } = &mut *l.state.borrow_mut() {
                        *started = true;
                    }
                    return Some(v);
                }
            }
        }
    }

    /// One step of `map(f, gen)` (or with `star`, of `starmap(f, gen)`,
    /// the item a tuple of the arguments) from a running activation (see
    /// [`Self::lazy_gen_one`]; `func` and `source` are the caller's copies
    /// of the adapter's, a source [`gen_source`] admits): the source's
    /// next item stepped where it stands, and `f` called on it in place.
    /// An item `f`'s call would run a frame for, or raise on, is put back
    /// ahead of the source ([`Self::filter_put_back`]) for the general
    /// step. `None` when no value came of it.
    #[cfg(feature = "jit")]
    #[allow(clippy::too_many_arguments)]
    fn lazy_gen_map(
        &mut self,
        l: &Rc<PyLazyIter>,
        func: &Object,
        source: &Object,
        star: bool,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        let v = self.gen_source_item(source, nested, snap_gen, dead, depth_cell)?;
        let r = match (&v, star) {
            (_, false) => self.quiet_call(func, std::slice::from_ref(&v), true),
            (Object::Tuple(t), true) => self.quiet_call(func, t, true),
            _ => None,
        };
        match r {
            Some(r) => {
                self.release_item(v);
                Some(r)
            }
            None => {
                Self::filter_put_back(l, v);
                None
            }
        }
    }

    /// One step of `map(f, gen, xs)`, a `map` of `n` sources (two to six,
    /// not strict), from a running activation (see
    /// [`Self::lazy_gen_one`]; `func` is the caller's copy of the
    /// adapter's): the next item of each source ([`Self::gen_row_pull`])
    /// and `f` called on them in place. Items `f`'s call would run a
    /// frame for, or raise on, go back ahead of their sources for the
    /// general step, as a short row's do. `None` when no value came of
    /// it.
    #[cfg(feature = "jit")]
    #[allow(clippy::too_many_arguments)]
    fn lazy_gen_map_row(
        &mut self,
        l: &Rc<PyLazyIter>,
        func: &Object,
        n: usize,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        use std::mem::MaybeUninit;
        let mut row = [const { MaybeUninit::<Object>::uninit() }; ROW_WIDTH];
        if !self.gen_row_pull(
            l,
            n,
            RowOf::Map,
            nested,
            &mut row,
            snap_gen,
            dead,
            depth_cell,
        ) {
            return None;
        }
        // SAFETY: the first `n` slots were written.
        let args = unsafe { std::slice::from_raw_parts(row.as_ptr().cast::<Object>(), n) };
        let r = self.quiet_call(func, args, true);
        // SAFETY: as above, and each is read once.
        let items = row[..n].iter().map(|s| unsafe { s.assume_init_read() });
        match r {
            Some(r) => {
                for v in items {
                    self.release_item(v);
                }
                Some(r)
            }
            None => {
                Self::row_put_back(l, items.collect(), RowOf::Map);
                None
            }
        }
    }

    /// One step of `accumulate(gen)` or `accumulate(gen, f)` from a
    /// running activation (see [`Self::lazy_gen_one`]): the generator's
    /// next item stepped by its native code where it stands, and the
    /// running value moved on by it: the first item itself, the sum of
    /// two machine ints or two floats, or `f`'s call on a plain running
    /// value when it runs no frame. Anything else (a sum that leaves the
    /// machine word, another type's `+`, a call that would raise) puts
    /// the item back ahead of the generator ([`Self::filter_put_back`])
    /// for the general step. `None` when no value came of it.
    #[cfg(feature = "jit")]
    fn lazy_gen_accumulate(
        &mut self,
        l: &Rc<PyLazyIter>,
        source: &Object,
        nested: bool,
        snap_gen: u64,
        dead: *const std::cell::Cell<bool>,
        depth_cell: *const std::cell::Cell<usize>,
    ) -> Option<Object> {
        let v = self.gen_source_item(source, nested, snap_gen, dead, depth_cell)?;
        let stepped = (|| {
            // SAFETY: nothing runs code until the view ends (a pure
            // callback calls nothing, and the value replaced is plain).
            let LazyIterKind::Accumulate {
                func,
                total,
                initial: None,
                ..
            } = (unsafe { l.state.peek_mut() })?
            else {
                return None;
            };
            let next = match (&*total, &*func, &v) {
                (None, _, _) => v.clone(),
                (Some(Object::Int(a)), None, Object::Int(b)) => Object::Int(a.checked_add(*b)?),
                (Some(Object::Float(a)), None, Object::Float(b)) => Object::Float(a + b),
                (Some(t), Some(f), _) if plain_value(t) && pure_callback_maybe(f) => {
                    self.pure_callback(f, &[t.clone(), v.clone()], true)?
                }
                _ => return None,
            };
            // (What it replaces is nothing or a plain value.)
            *total = Some(next.clone());
            Some(next)
        })();
        match stepped {
            Some(next) => {
                self.release_item(v);
                Some(next)
            }
            None => {
                Self::filter_put_back(l, v);
                None
            }
        }
    }

    /// [`Self::lazy_core_next`] of an `enumerate` over a native adapter
    /// whose pair is unpacked at once (`for i, (x, y) in enumerate(zip(xs,
    /// ys))`): the index and the source's item, with no pair built. `None`
    /// for any other adapter, and at the source's end (which the general
    /// step finds as this one left it).
    pub(crate) fn lazy_enumerate_pair(&self, l: &Rc<PyLazyIter>) -> Option<(Object, Object)> {
        // SAFETY: as `lazy_core_next`'s; the source is another adapter.
        let st = unsafe { l.state.peek_mut() }?;
        let LazyIterKind::Enumerate {
            source,
            count,
            count_big: None,
        } = st
        else {
            return None;
        };
        if *count == i64::MAX {
            return None;
        }
        let src = match source {
            Object::LazyIter(src) => src,
            // A dict's, array's or deque's iterator with an item left
            // (`enumerate(d)`, `enumerate(a)`).
            other => {
                let v = quiet_source_step(other)?;
                let i = *count;
                *count += 1;
                return Some((Object::Int(i), v));
            }
        };
        // A two-cursor `zip` (`enumerate(zip(xs, ys))`): its pair in a
        // tuple only the caller holds, which the unpacking after it takes
        // apart in place, rather than the result the `zip` keeps for reuse
        // (whose items the unpacking would copy).
        let zipped = {
            // SAFETY: a distinct cell (an adapter can't be its own source);
            // nothing below runs code, and the view ends with this block.
            match unsafe { src.state.peek() } {
                Some(LazyIterKind::Zip { iters, held, .. }) if held.is_empty() => {
                    match iters.as_slice() {
                        [a, b] => cursor_pair(a, b),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        if let Some((x, y)) = zipped {
            let i = *count;
            *count += 1;
            return Some((Object::Int(i), self.alloc_tuple_array([x, y])));
        }
        let v = self.nested_core_next(src)??;
        let i = *count;
        *count += 1;
        Some((Object::Int(i), v))
    }

    /// `any(it)` (`want_any`) or `all(it)` of a native adapter, stepped as
    /// [`Self::lazy_core_next`] steps it with each item's truth read
    /// natively: `Ok` with the answer once an item decides it or the
    /// adapter ends, `Err` with an item already taken whose truth needs
    /// the full test (the caller tests it, then may call again), `None`
    /// at the first step these can't take (nothing of it consumed). A
    /// `map` of a leaf builtin over one plain sequence (`map(str.isupper,
    /// words)`) settles the builtin's kind once, not per item.
    pub(crate) fn lazy_any_all(
        &self,
        l: &Rc<PyLazyIter>,
        want_any: bool,
    ) -> Option<Result<bool, Object>> {
        // SAFETY: a read that runs no code; the view ends here.
        let hoisted = match unsafe { l.state.peek() }? {
            LazyIterKind::Map {
                func: Object::Builtin(b),
                iters,
                ..
            } => match iters.as_slice() {
                [Object::Iter(c)] => Some((b.clone(), c.clone())),
                _ => None,
            },
            _ => None,
        };
        if let Some((b, c)) = hoisted {
            // (As `pure_callback` calls it for `map`, which admits every
            // kind; the end, or an item the call declines, is the general
            // step's below.)
            if let Some(kind) = self.leaf_call_kind(&b) {
                while let Some(v) = cursor_peek(&c) {
                    let Some(Ok(r)) = self.leaf_builtin_call(kind, &b, std::slice::from_ref(&v))
                    else {
                        break;
                    };
                    cursor_advance(&c)?;
                    match scalar_truth(&r) {
                        Some(t) if t == want_any => return Some(Ok(want_any)),
                        Some(_) => {}
                        None => return Some(Err(r)),
                    }
                }
            }
        }
        loop {
            match self.lazy_core_next(l)? {
                Some(r) => match scalar_truth(&r) {
                    Some(t) if t == want_any => return Some(Ok(want_any)),
                    Some(_) => {}
                    None => return Some(Err(r)),
                },
                None => return Some(Ok(!want_any)),
            }
        }
    }

    /// A `map` over one plain sequence cursor whose callback settles
    /// once (`sum(map(len, words))`, `sum(map(itemgetter("v"), rows))`),
    /// for [`Self::lazy_map_leaf_step`].
    pub(crate) fn lazy_map_leaf_hoist(
        &self,
        l: &PyLazyIter,
    ) -> Option<(MapCall, Rc<RefCell<PyIterator>>)> {
        // SAFETY: a read that runs no code; the view ends here.
        let (func, c) = match unsafe { l.state.peek() }? {
            LazyIterKind::Map {
                func: func @ (Object::Builtin(_) | Object::Instance(_)),
                iters,
                ..
            } => match iters.as_slice() {
                [Object::Iter(c)] => (func.clone(), c.clone()),
                _ => return None,
            },
            _ => return None,
        };
        Some((self.map_call_of(&func)?, c))
    }

    /// A `map` of a leaf builtin's fast half over two distinct plain
    /// sequence cursors (`map(operator.mul, xs, ys)`), or a `starmap` of
    /// one over a `zip` of two (`starmap(operator.mul, zip(xs, ys))`):
    /// the half and the cursors, for [`pair_leaf_step`]. The builtin and
    /// the adapter's sources never change, so they are read once for a
    /// whole fold.
    pub(crate) fn lazy_pair_leaf_hoist(
        &self,
        l: &PyLazyIter,
    ) -> Option<(
        crate::leaf_builtins::Fast,
        Rc<RefCell<PyIterator>>,
        Rc<RefCell<PyIterator>>,
    )> {
        // SAFETY: reads that run no code; the views end here.
        let (func, a, b) = match unsafe { l.state.peek() }? {
            LazyIterKind::Map {
                func: Object::Builtin(f),
                iters,
                ..
            } => match iters.as_slice() {
                [Object::Iter(a), Object::Iter(b)] => (f.clone(), a.clone(), b.clone()),
                _ => return None,
            },
            LazyIterKind::StarMap {
                func: Object::Builtin(f),
                source: Object::LazyIter(z),
            } => match unsafe { z.state.peek() }? {
                LazyIterKind::Zip { iters, held, .. } if held.is_empty() => {
                    match iters.as_slice() {
                        [Object::Iter(a), Object::Iter(b)] => (f.clone(), a.clone(), b.clone()),
                        _ => return None,
                    }
                }
                _ => return None,
            },
            _ => return None,
        };
        if Rc::ptr_eq(&a, &b) || func.binds_instance {
            return None;
        }
        match self.leaf_call_kind(&func)? {
            LeafKind::Fast(fast) => Some((fast, a, b)),
            _ => None,
        }
    }

    /// `accumulate(xs, f)` of a leaf builtin over a plain cursor, its
    /// running values pushed onto `out` while the builtin's body answers
    /// (`operator.mul`, `max`): the adapter is left as its own steps
    /// leave it, at the end or at the first item the body declines. The
    /// running value is a plain scalar throughout, as the single step
    /// asks (anything else may die with a step, which runs code).
    pub(crate) fn accumulate_leaf_drain(&self, l: &PyLazyIter, out: &mut Vec<Object>) {
        // SAFETY: nothing below runs code (a leaf builtin's body, clones
        // of plain values); the view ends with this call.
        let Some(LazyIterKind::Accumulate {
            source: Object::Iter(c),
            func: Some(Object::Builtin(f)),
            total,
            initial: None,
        }) = (unsafe { l.state.peek_mut() })
        else {
            return;
        };
        if f.binds_instance {
            return;
        }
        let Some(kind) = self.leaf_call_kind(f) else {
            return;
        };
        loop {
            let Some(item) = cursor_peek(c) else {
                return;
            };
            let next = match &*total {
                None => item,
                Some(t) if plain_value(t) => {
                    let args = [t.clone(), item];
                    let r = match kind {
                        LeafKind::Fast(fast) => fast(&args),
                        kind => self.leaf_builtin_call(kind, f, &args),
                    };
                    match r {
                        Some(Ok(v)) => v,
                        _ => return,
                    }
                }
                Some(_) => return,
            };
            if cursor_advance(c).is_none() {
                return;
            }
            *total = Some(next.clone());
            out.push(next);
        }
    }

    /// The next item of a hoisted `map` (see [`Self::lazy_map_leaf_hoist`]):
    /// the callback's result, its item taken; `None`, nothing taken, at the
    /// end or a call the settled one declines (the adapter's own step goes
    /// on from there).
    pub(crate) fn lazy_map_leaf_step(
        &self,
        h: &(MapCall, Rc<RefCell<PyIterator>>),
    ) -> Option<Object> {
        let (how, c) = h;
        // (`map(ord, s)`: the code point read off the cursor, with no
        // character made to be measured and dropped.)
        if let MapCall::Leaf(LeafKind::Fast(fast), _) = how {
            type Fast = fn(&[Object]) -> Option<Result<Object, RuntimeError>>;
            if std::ptr::fn_addr_eq(*fast, ord_fast as Fast) {
                // SAFETY: a read that runs no code; the view ends here.
                if let Some(PyIterator::Str { s, index }) = unsafe { c.peek_mut() } {
                    let bytes = s.as_bytes();
                    let lead = *bytes.get(*index)?;
                    let width = crate::object::utf8_width(lead);
                    let cp = if width == 1 {
                        u32::from(lead)
                    } else {
                        s.get(*index..*index + width)?
                            .chars()
                            .next()
                            .map(u32::from)?
                    };
                    *index += width;
                    return Some(Object::Int(i64::from(cp)));
                }
            }
        }
        let v = cursor_peek(c)?;
        // (A builtin's fast half, `ord` or `len`, called where it stands,
        // past the settled call's dispatch and the leaf table's.)
        let r = match how {
            MapCall::Leaf(LeafKind::Fast(fast), _) => fast(std::slice::from_ref(&v))?.ok()?,
            how => self.map_call_apply(how, &v)?,
        };
        cursor_advance(c)?;
        Some(r)
    }

    /// One step of a native adapter that runs no Python code, for every
    /// `FOR_ITER` (the core loop's, the frame JIT's, tier 2's) and ahead of
    /// the interpreter's general step: [`lazy_pure_next`]'s state machines,
    /// and a `map` or `filter` over plain sequence cursors whose callback
    /// is pure (see [`Self::pure_callback`]; the item is taken only once
    /// the callback has succeeded), an `enumerate` over such an adapter,
    /// and a `groupby` or grouper whose key function and key comparisons
    /// are native. `None` (nothing consumed, or only whole steps the
    /// general path would have taken the same way) for every other step.
    #[inline(always)]
    pub(crate) fn lazy_core_next(&self, l: &Rc<PyLazyIter>) -> Option<Option<Object>> {
        // Each kind straight to the step that takes it (one tag test here,
        // not one in each of them in turn).
        // SAFETY: the hot step runs no code, and the view ends before any
        // other step takes its own.
        let st = unsafe { l.state.peek_mut() }?;
        match st {
            LazyIterKind::Islice { .. }
            | LazyIterKind::Chain { .. }
            | LazyIterKind::Count { .. }
            | LazyIterKind::Cycle { .. } => match lazy_hot_step(st) {
                Some(v) => Some(Some(v)),
                None => match self.quiet_adapter(l) {
                    None => self.lazy_python_item(l).map(Some),
                    r => r,
                },
            },
            LazyIterKind::Zip { .. } => match lazy_pure_next(l) {
                None => match self.quiet_adapter(l) {
                    None => self
                        .lazy_python_pair(l)
                        .map(|(a, b)| Some(Object::new_tuple_array([a, b]))),
                    r => r,
                },
                r => r,
            },
            LazyIterKind::Enumerate {
                source: Object::Instance(_),
                ..
            } => match self.lazy_core_next_rest(l) {
                None => self
                    .lazy_python_pair(l)
                    .map(|(a, b)| Some(Object::new_tuple_array([a, b]))),
                r => r,
            },
            // (A Python function that can't run as a pure callback, one
            // that calls or stores say, declines here, past the rest's
            // frame.)
            LazyIterKind::Map { func, .. } | LazyIterKind::Filter { func, .. }
                if callback_runs_code(func) =>
            {
                None
            }
            LazyIterKind::Filter {
                source: Object::LazyIter(_) | Object::Instance(_),
                ..
            }
            | LazyIterKind::FilterFalse {
                source: Object::LazyIter(_) | Object::Instance(_),
                ..
            }
            | LazyIterKind::TakeWhile {
                source: Object::LazyIter(_) | Object::Instance(_),
                ..
            } => self.quiet_adapter(l),
            LazyIterKind::Map { .. }
            | LazyIterKind::Filter { .. }
            | LazyIterKind::StarMap { .. }
            | LazyIterKind::TakeWhile { .. }
            | LazyIterKind::DropWhile { .. }
            | LazyIterKind::FilterFalse { .. }
            | LazyIterKind::Enumerate { .. }
            | LazyIterKind::GroupBy { .. }
            | LazyIterKind::Grouper { .. }
            | LazyIterKind::Accumulate { func: Some(_), .. } => self.lazy_core_next_rest(l),
            // (Every step calls the callable: see `calliter_step`.)
            LazyIterKind::CallIter { .. } => None,
            _ => match itertools_pure_next(l) {
                None => self.quiet_adapter(l),
                r => r,
            },
        }
    }

    /// `groupby`'s step where it runs no code (see
    /// [`Self::lazy_core_next`]): the next group's key and grouper,
    /// `Some(None)` at the end, `None` for a step the general one takes
    /// (a decline midway leaves the state a general step would have
    /// left). `st` is `l`'s state, viewed by the caller.
    fn groupby_pair_in(
        &self,
        l: &Rc<PyLazyIter>,
        st: &mut LazyIterKind,
    ) -> Option<Option<(Object, Object)>> {
        let LazyIterKind::GroupBy {
            source,
            keyfunc,
            tgtkey,
            currkey,
            currvalue,
            currgrouper,
            grouper_cls,
        } = st
        else {
            return None;
        };
        // `groupby_next`: skip to the next group, a whole step at a
        // time (a decline midway leaves the state a general step
        // would have left).
        *currgrouper = None;
        loop {
            match (&*currkey, &*tgtkey) {
                (None, _) => {}
                (Some(_), None) => break,
                (Some(curr), Some(tgt)) => {
                    if !native_key_eq(tgt, curr)? {
                        break;
                    }
                }
            }
            let Some((value, key)) = self.groupby_step_pure(source, keyfunc)? else {
                return Some(None);
            };
            let old = (currkey.replace(key), currvalue.replace(value));
            drop(old);
        }
        let key = currkey.clone()?;
        let old = tgtkey.replace(key.clone());
        let grouper = Rc::new(PyLazyIter {
            state: RefCell::new(LazyIterKind::Grouper {
                parent: l.clone(),
                tgtkey: key.clone(),
            }),
            cls: grouper_cls.clone(),
            no_gen_lane: std::sync::atomic::AtomicBool::new(false),
        });
        *currgrouper = Some(Rc::downgrade(&grouper));
        drop(old);
        Some(Some((key, Object::LazyIter(grouper))))
    }

    /// `for k, g in groupby(...)` in compiled code: the next group's key
    /// and grouper as [`Self::groupby_pair_in`] gives them, without the
    /// pair's tuple. `None` at the end and for any step the general one
    /// takes.
    pub(crate) fn lazy_groupby_pair(&self, l: &Rc<PyLazyIter>) -> Option<(Object, Object)> {
        // SAFETY: as `lazy_core_next`'s: nothing below runs code that
        // could reach the adapter, and the view ends with this call.
        let st = unsafe { l.state.peek_mut() }?;
        self.groupby_pair_in(l, st)?
    }

    /// [`Self::lazy_core_next`]'s steps that may call a callback or step
    /// another adapter (`map`, `filter`, `enumerate`, `groupby`, ...).
    fn lazy_core_next_rest(&self, l: &Rc<PyLazyIter>) -> Option<Option<Object>> {
        // SAFETY: nothing below runs code that could reach the adapter
        // (pure callbacks call nothing); the view ends with this call.
        let st = unsafe { l.state.peek_mut() }?;
        match st {
            // (Any other callback that can't run as a pure leaf skips the
            // item's peek: `lazy_core_next` has declined a Python function.)
            LazyIterKind::Map { func, .. } | LazyIterKind::Filter { func, .. }
                if !matches!(func, Object::Function(_)) && !pure_callback_maybe(func) =>
            {
                None
            }
            // (A strict `map` of one source ends as any other does.)
            LazyIterKind::Map { func, iters, .. } => match iters.as_slice() {
                [src @ Object::Iter(c)] => {
                    let Some(v) = cursor_peek(c) else {
                        // (An `enumerate`'s item is made by its step.)
                        #[cfg(feature = "jit")]
                        if taken_whole(c) && self.callback_settled(func) {
                            return self.map_taken_step(func, &mut iters[0]);
                        }
                        return cursor_end_quietly(src);
                    };
                    let r = self.pure_callback_fn(func, std::slice::from_ref(&v), true)?;
                    cursor_advance(c)?;
                    Some(Some(r))
                }
                [Object::Iter(a), Object::Iter(b)] if !Rc::ptr_eq(a, b) => {
                    let args = [cursor_peek(a)?, cursor_peek(b)?];
                    let r = self.pure_callback_fn(func, &args, true)?;
                    cursor_advance(a)?;
                    cursor_advance(b)?;
                    Some(Some(r))
                }
                // `map(f, values)` over a `groupby` group (`statistics`'
                // `_sum`): the group's next value held by its parent, then
                // taken once the callback has run.
                [Object::LazyIter(g)] if is_grouper(g) => {
                    let Some(v) = self.grouper_peek(g)? else {
                        return Some(None);
                    };
                    let r = self.pure_callback_fn(func, std::slice::from_ref(&v), true)?;
                    grouper_take(g);
                    Some(Some(r))
                }
                // Over another adapter whose step runs no code
                // (`map(window.append, chain(it, padding))`): its item
                // taken, and put back ahead of it for a call that declines
                // after all.
                #[cfg(feature = "jit")]
                [Object::LazyIter(_) | Object::Instance(_)] if self.callback_settled(func) => {
                    self.map_taken_step(func, &mut iters[0])
                }
                _ => None,
            },
            LazyIterKind::Filter { func, source } if matches!(source, Object::Iter(_)) => loop {
                let Object::Iter(c) = &*source else {
                    return None;
                };
                let Some(v) = cursor_peek(c) else {
                    if taken_whole(c) {
                        return self.quiet_adapter(l);
                    }
                    return cursor_end_quietly(source);
                };
                let keep = match &*func {
                    Object::None => item_truth(&v)?,
                    Object::Type(t) if Rc::ptr_eq(t, &builtin_types().bool_) => item_truth(&v)?,
                    // (The truth test may yet decline: no effects.)
                    f => {
                        scalar_truth(&self.pure_callback_fn(f, std::slice::from_ref(&v), false)?)?
                    }
                };
                cursor_advance(c)?;
                if keep {
                    return Some(Some(v));
                }
            },
            // `starmap(f, pairs)` over a list or tuple of tuples, as `map`
            // over one source steps (the item's fields the arguments).
            LazyIterKind::StarMap { func, source }
                if matches!(source, Object::Iter(_)) && pure_callback_maybe(func) =>
            {
                let Object::Iter(c) = &*source else {
                    return None;
                };
                let Some(v) = cursor_peek(c) else {
                    return cursor_end_quietly(source);
                };
                let Object::Tuple(t) = &v else {
                    return None;
                };
                let r = self.pure_callback_fn(func, t, true)?;
                cursor_advance(c)?;
                Some(Some(r))
            }
            // `starmap(f, zip(xs, ys))` (a dot product's `starmap(mul,
            // zip(a, b))`): both items read, the callback run on them,
            // then both cursors stepped, with no pair built. An end, a
            // held item or a declining callback leaves both where they
            // were for the general step (which made the pair, cloned it
            // into a vector and went through the snapshot: 1,400
            // instructions a step against CPython's 400).
            LazyIterKind::StarMap {
                func,
                source: Object::LazyIter(z),
            } if pure_callback_maybe(func) => {
                // SAFETY: another adapter's state, read with no code run;
                // the view ends with this arm.
                let LazyIterKind::Zip { iters, held, .. } = unsafe { z.state.peek() }? else {
                    return None;
                };
                let [Object::Iter(a), Object::Iter(b)] = iters.as_slice() else {
                    return None;
                };
                if !held.is_empty() || Rc::ptr_eq(a, b) {
                    return None;
                }
                let args = [cursor_peek(a)?, cursor_peek(b)?];
                let r = self.pure_callback_fn(func, &args, true)?;
                cursor_advance(a)?;
                cursor_advance(b)?;
                Some(Some(r))
            }
            // `takewhile(pred, xs)` over a plain cursor: the item while the
            // predicate holds, the end (stopped) at the first that fails,
            // as the general step consumes it.
            LazyIterKind::TakeWhile {
                func,
                source: Object::Iter(c),
                stopped: stopped @ false,
            } if pure_callback_maybe(func) => {
                let v = cursor_peek(c)?;
                let keep =
                    scalar_truth(&self.pure_callback(func, std::slice::from_ref(&v), false)?)?;
                cursor_advance(c)?;
                if keep {
                    Some(Some(v))
                } else {
                    *stopped = true;
                    Some(None)
                }
            }
            // `dropwhile(pred, xs)` over a plain cursor: the items the
            // predicate holds for skipped (each a whole step), then the
            // rest as they are.
            LazyIterKind::DropWhile {
                func,
                source: Object::Iter(c),
                started,
            } => loop {
                let v = cursor_peek(c)?;
                if !*started {
                    if !pure_callback_maybe(func) {
                        return None;
                    }
                    let skip = scalar_truth(&self.pure_callback(
                        func,
                        std::slice::from_ref(&v),
                        false,
                    )?)?;
                    cursor_advance(c)?;
                    if skip {
                        continue;
                    }
                    *started = true;
                    return Some(Some(v));
                }
                cursor_advance(c)?;
                return Some(Some(v));
            },
            // `filterfalse(pred, xs)` over a plain cursor, as `filter`'s
            // step with the verdict inverted.
            LazyIterKind::FilterFalse {
                func,
                source: Object::Iter(c),
            } if matches!(func, Object::None) || pure_callback_maybe(func) => loop {
                let v = cursor_peek(c)?;
                let truthy = match &*func {
                    Object::None => item_truth(&v)?,
                    f => scalar_truth(&self.pure_callback(f, std::slice::from_ref(&v), false)?)?,
                };
                cursor_advance(c)?;
                if !truthy {
                    return Some(Some(v));
                }
            },
            // `accumulate(xs, f)` over a plain cursor with a pure callback
            // (`operator.add`, `max`, a leaf lambda): the running value
            // through the callback, the item taken once it has succeeded.
            // (A running value that isn't a plain scalar may die with the
            // step, which the general one lets it do.)
            LazyIterKind::Accumulate {
                source: Object::Iter(c),
                func: Some(f),
                total,
                initial: None,
            } if pure_callback_maybe(f) && total.as_ref().is_none_or(plain_value) => {
                let item = cursor_peek(c)?;
                let next = match &*total {
                    None => item,
                    Some(t) => self.pure_callback(f, &[t.clone(), item], true)?,
                };
                cursor_advance(c)?;
                *total = Some(next.clone());
                Some(Some(next))
            }
            // Over any other quiet source: its item taken, and put back
            // ahead of it for a call that declines.
            LazyIterKind::Accumulate {
                source,
                func: Some(f),
                total,
                initial: None,
            } if quiet::steps_whole(source)
                && pure_callback_maybe(f)
                && total.as_ref().is_none_or(plain_value) =>
            {
                let Some(item) = self.quiet_step(source)? else {
                    return Some(None);
                };
                let next = match &*total {
                    None => item,
                    Some(t) => {
                        let args = [t.clone(), item];
                        match self.pure_callback(f, &args, true) {
                            Some(next) => {
                                let [_, item] = args;
                                self.release_item(item);
                                next
                            }
                            None => {
                                let [_, item] = args;
                                put_ahead(source, item);
                                return None;
                            }
                        }
                    }
                };
                *total = Some(next.clone());
                Some(Some(next))
            }
            // `enumerate(x)` over a dict's, array's or deque's iterator
            // (or a file) with an item left: the item taken in place (the
            // end is the general step's).
            LazyIterKind::Enumerate {
                source: source @ (Object::Instance(_) | Object::Iter(_)),
                count,
                count_big: None,
            } if *count < i64::MAX => {
                let v = quiet_source_step(source)?;
                let i = *count;
                *count += 1;
                Some(Some(Object::new_tuple_array([Object::Int(i), v])))
            }
            // `enumerate(map(...))` and the like: the source's own pure step.
            LazyIterKind::Enumerate {
                source: Object::LazyIter(src),
                count,
                count_big: None,
            } if *count < i64::MAX => {
                let Some(v) = self.nested_core_next(src)? else {
                    return Some(None);
                };
                let i = *count;
                *count += 1;
                Some(Some(Object::new_tuple_array([Object::Int(i), v])))
            }
            LazyIterKind::GroupBy { .. } => match self.groupby_pair_in(l, st)? {
                Some((key, grouper)) => Some(Some(Object::new_tuple_array([key, grouper]))),
                None => Some(None),
            },
            LazyIterKind::Grouper { parent, tgtkey } => {
                // `_grouper_next`.
                // SAFETY: as above (the parent's distinct cell).
                let LazyIterKind::GroupBy {
                    source,
                    keyfunc,
                    currkey,
                    currvalue,
                    currgrouper,
                    ..
                } = (unsafe { parent.state.peek_mut() })?
                else {
                    return Some(None);
                };
                if !currgrouper
                    .as_ref()
                    .is_some_and(|w| std::ptr::eq(w.as_ptr(), Rc::as_ptr(l)))
                {
                    return Some(None);
                }
                if currvalue.is_none() {
                    let Some((value, key)) = self.groupby_step_pure(source, keyfunc)? else {
                        return Some(None);
                    };
                    let old = (currkey.replace(key), currvalue.replace(value));
                    drop(old);
                }
                let Some(curr) = currkey.as_ref() else {
                    return Some(None);
                };
                if !native_key_eq(tgtkey, curr)? {
                    return Some(None);
                }
                let value = currvalue.take()?;
                let old = currkey.take();
                drop(old);
                Some(Some(value))
            }
            // A `filter` or `enumerate` over a source only the
            // interpreter can step.
            LazyIterKind::Filter { .. } | LazyIterKind::Enumerate { .. } => None,
            // `chain(xs, ys)`: its active source's next item, a plain
            // cursor's read and stepped in one.
            LazyIterKind::Chain { source, active } => chain_pure_next(source, active).map(Some),
            _ => lazy_pure_next(l),
        }
    }
}

// ---------------------------------------------------------------------------
// `itertools.groupby` and its groupers (CPython's `groupby_next`,
// `groupby_step`, and `_grouper_next`). No borrow of an adapter's state
// survives a call into the key function or a key comparison: both may
// re-enter the groupby (gh-143543, gh-146613).
// ---------------------------------------------------------------------------

/// Take the value [`Interpreter::grouper_peek`] left held (the group's
/// step completed).
fn grouper_take(g: &PyLazyIter) {
    // SAFETY: as in `grouper_peek`; nothing ran since.
    let Some(LazyIterKind::Grouper { parent, .. }) = (unsafe { g.state.peek() }) else {
        return;
    };
    if let Some(LazyIterKind::GroupBy {
        currkey, currvalue, ..
    }) = unsafe { parent.state.peek_mut() }
    {
        let old = (currvalue.take(), currkey.take());
        drop(old);
    }
}

/// The key function of `parent`, a `groupby` with one, and its source.
#[cfg(feature = "jit")]
pub(crate) fn group_source(parent: &PyLazyIter) -> Option<(Object, Object)> {
    // SAFETY: a read that runs no code, ending with the copies.
    match unsafe { parent.state.peek() }? {
        LazyIterKind::GroupBy {
            source,
            keyfunc: f @ Object::Function(_),
            ..
        } => Some((f.clone(), source.clone())),
        _ => None,
    }
}

/// Whether the group `g`'s next step starts with its parent's: no value
/// waits, and the group is the one at hand.
#[cfg(feature = "jit")]
pub(crate) fn group_asks(parent: &PyLazyIter, g: &PyLazyIter) -> bool {
    is_current_grouper(parent, g)
        && matches!(
            &*parent.state.borrow(),
            LazyIterKind::GroupBy {
                currvalue: None,
                ..
            }
        )
}

/// Whether a value whose key is `key` is of the group whose key is `group`,
/// by a comparison that runs no code: the value is then the group's next, and
/// none waits in `parent`, its `groupby`.
#[cfg(feature = "jit")]
pub(crate) fn in_group(parent: &PyLazyIter, group: &Object, key: &Object) -> bool {
    if native_key_eq(group, key) != Some(true) {
        return false;
    }
    // (The key function may have stepped the `groupby`: what that left is
    // replaced, as the general step replaces it.)
    let old = match &mut *parent.state.borrow_mut() {
        LazyIterKind::GroupBy {
            currkey, currvalue, ..
        } => (currkey.take(), currvalue.take()),
        _ => (None, None),
    };
    drop(old);
    true
}

/// The next value and its key, as the step of `g`'s parent leaves them (`g`
/// a group): the group's next step goes on from there.
#[cfg(feature = "jit")]
pub(crate) fn group_told(g: &PyLazyIter, key: Object, value: Object) {
    let parent = match &*g.state.borrow() {
        LazyIterKind::Grouper { parent, .. } => parent.clone(),
        _ => return,
    };
    let old = match &mut *parent.state.borrow_mut() {
        LazyIterKind::GroupBy {
            currkey, currvalue, ..
        } => (currkey.replace(key), currvalue.replace(value)),
        _ => return,
    };
    drop(old);
}

/// `v`, which `g`'s parent's source gave (`g` a group), back ahead of it.
#[cfg(feature = "jit")]
pub(crate) fn group_put_back(g: &PyLazyIter, v: Object) {
    if let LazyIterKind::Grouper { parent, .. } = &*g.state.borrow() {
        if let LazyIterKind::GroupBy { source, .. } = &mut *parent.state.borrow_mut() {
            put_ahead(source, v);
        }
    }
}

/// Whether `obj` is `l` (`currgrouper is self`).
fn is_current_grouper(parent: &PyLazyIter, g: &PyLazyIter) -> bool {
    match &*parent.state.borrow() {
        LazyIterKind::GroupBy {
            currgrouper: Some(w),
            ..
        } => std::ptr::eq(w.as_ptr(), g),
        _ => false,
    }
}

impl Interpreter {
    /// Step a `groupby` or one of its groupers: `None` when `l` is
    /// another kind.
    pub(crate) fn groupby_lazy_next(
        &mut self,
        l: &Rc<PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        let parent = match &*l.state.borrow() {
            LazyIterKind::GroupBy { .. } => None,
            LazyIterKind::Grouper { parent, tgtkey } => Some((parent.clone(), tgtkey.clone())),
            _ => return None,
        };
        Some(match parent {
            None => self.groupby_next(l, globals),
            Some((parent, tgtkey)) => self.grouper_next(l, &parent, &tgtkey, globals),
        })
    }

    /// `groupby_step`: pull the next value and its key, storing both only
    /// once both are in hand. `Ok(false)` at the source's end.
    fn groupby_step(
        &mut self,
        l: &PyLazyIter,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<bool, RuntimeError> {
        // SAFETY: a view ended before any call.
        let ready = match unsafe { l.state.peek() } {
            // (A plain cursor's next item, taken here.)
            Some(LazyIterKind::GroupBy {
                source: Object::Iter(c),
                keyfunc,
                ..
            }) => cursor_peek(c)
                .and_then(|v| cursor_advance(c).map(|()| v))
                .map(|v| (v, keyfunc.clone())),
            _ => None,
        };
        let (value, keyfunc) = match ready {
            Some(ready) => ready,
            None => {
                let (source, keyfunc) = match &*l.state.borrow() {
                    LazyIterKind::GroupBy {
                        source, keyfunc, ..
                    } => (source.clone(), keyfunc.clone()),
                    _ => return Ok(false),
                };
                let Some(value) = self.iter_next(&source, globals)? else {
                    return Ok(false);
                };
                (value, keyfunc)
            }
        };
        let key = match keyfunc {
            Object::None => value.clone(),
            f => self.seq_call1(&f, value.clone(), globals)?,
        };
        if let LazyIterKind::GroupBy {
            currkey, currvalue, ..
        } = &mut *l.state.borrow_mut()
        {
            let old = (currkey.replace(key), currvalue.replace(value));
            drop(old);
        }
        Ok(true)
    }

    /// `tgtkey is currkey or tgtkey == currkey`.
    fn group_keys_equal(&mut self, a: &Object, b: &Object) -> Result<bool, RuntimeError> {
        if a.is_same(b) {
            return Ok(true);
        }
        self.op_compare(a, b, weavepy_compiler::CompareKind::Eq)
    }

    pub(crate) fn groupby_next(
        &mut self,
        l: &Rc<PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<Object>, RuntimeError> {
        if let LazyIterKind::GroupBy { currgrouper, .. } = &mut *l.state.borrow_mut() {
            *currgrouper = None;
        }
        // Skip to the next group.
        loop {
            let keys = match &*l.state.borrow() {
                LazyIterKind::GroupBy {
                    currkey, tgtkey, ..
                } => match (currkey, tgtkey) {
                    // (Two keys that compare natively, compared in place.)
                    (Some(curr), Some(tgt)) => match native_key_eq(tgt, curr) {
                        Some(true) => (None, None),
                        Some(false) => break,
                        None => (Some(curr.clone()), Some(tgt.clone())),
                    },
                    (None, _) => (None, None),
                    (Some(_), None) => break,
                },
                _ => return Ok(None),
            };
            match keys {
                (None, _) => {}
                (Some(_), None) => break,
                (Some(curr), Some(tgt)) => {
                    if !self.group_keys_equal(&tgt, &curr)? {
                        break;
                    }
                }
            }
            if !self.groupby_step(l, globals)? {
                return Ok(None);
            }
        }
        let mut st = l.state.borrow_mut();
        let LazyIterKind::GroupBy {
            currkey: Some(key),
            tgtkey,
            currgrouper,
            grouper_cls,
            ..
        } = &mut *st
        else {
            return Ok(None);
        };
        let key = key.clone();
        let old = tgtkey.replace(key.clone());
        let grouper = Rc::new(PyLazyIter {
            state: RefCell::new(LazyIterKind::Grouper {
                parent: l.clone(),
                tgtkey: key.clone(),
            }),
            cls: grouper_cls.clone(),
            no_gen_lane: std::sync::atomic::AtomicBool::new(false),
        });
        *currgrouper = Some(Rc::downgrade(&grouper));
        drop(st);
        drop(old);
        Ok(Some(Object::new_tuple_array([
            key,
            Object::LazyIter(grouper),
        ])))
    }

    fn grouper_next(
        &mut self,
        g: &Rc<PyLazyIter>,
        parent: &Rc<PyLazyIter>,
        tgtkey: &Object,
        globals: &Rc<RefCell<DictData>>,
    ) -> Result<Option<Object>, RuntimeError> {
        if !is_current_grouper(parent, g) {
            return Ok(None);
        }
        let need_step = matches!(
            &*parent.state.borrow(),
            LazyIterKind::GroupBy {
                currvalue: None,
                ..
            }
        );
        if need_step && !self.groupby_step(parent, globals)? {
            return Ok(None);
        }
        let curr = match &*parent.state.borrow() {
            LazyIterKind::GroupBy {
                currkey: Some(k), ..
            } => k.clone(),
            _ => return Ok(None),
        };
        if !self.group_keys_equal(tgtkey, &curr)? {
            return Ok(None);
        }
        // (The key function or the comparison may have re-entered and
        // advanced the groupby: CPython gives what is there all the same.)
        let mut st = parent.state.borrow_mut();
        let LazyIterKind::GroupBy {
            currkey, currvalue, ..
        } = &mut *st
        else {
            return Ok(None);
        };
        let Some(value) = currvalue.take() else {
            return Ok(None);
        };
        let old = currkey.take();
        drop(st);
        drop(old);
        Ok(Some(value))
    }
}

impl Interpreter {
    /// One step of a `callable_iterator` (CPython's `calliter_iternext`),
    /// `None` for any other adapter: the callable called (a pure leaf in
    /// place, else in full), its result compared with the sentinel
    /// (`sentinel == result`, identity first). A result equal to the
    /// sentinel, or a `StopIteration` the callable raises, ends the
    /// iteration and lets both go; a step re-entered while the call ran
    /// that ended it makes this result end it too (gh-101892).
    pub(crate) fn calliter_step(
        &mut self,
        l: &Rc<PyLazyIter>,
        globals: &Rc<RefCell<DictData>>,
    ) -> Option<Result<Option<Object>, RuntimeError>> {
        let callable = match &*l.state.borrow() {
            LazyIterKind::CallIter { pair } => pair.as_ref().map(|(c, _)| c.clone()),
            _ => return None,
        };
        let Some(callable) = callable else {
            return Some(Ok(None));
        };
        let end = |l: &PyLazyIter| {
            let old = match &mut *l.state.borrow_mut() {
                LazyIterKind::CallIter { pair } => pair.take(),
                _ => None,
            };
            drop(old);
        };
        let called = match self.kept_callback(&callable, &[]) {
            Some(r) => Err(r),
            None => self.pure_callback_fn(&callable, &[], true).ok_or_else(|| {
                self.lean_callback_of(&callable, &[], false)
                    .unwrap_or_else(|| self.call(&callable, &[], &[], globals))
            }),
        };
        let v = match called {
            Ok(v) => v,
            Err(called) => match called {
                Ok(v) => v,
                Err(e) if is_stop_iteration(&e) => {
                    end(l);
                    return Some(Ok(None));
                }
                Err(e) => return Some(Err(e)),
            },
        };
        drop(callable);
        let sentinel = match &*l.state.borrow() {
            LazyIterKind::CallIter { pair } => pair.as_ref().map(|(_, s)| s.clone()),
            _ => None,
        };
        let Some(sentinel) = sentinel else {
            return Some(Ok(None));
        };
        let equal = if v.is_same(&sentinel) {
            true
        } else {
            match self.dispatch_compare_op(
                &sentinel,
                &v,
                weavepy_compiler::CompareKind::Eq,
                globals,
            ) {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            }
        };
        if equal {
            end(l);
            return Some(Ok(None));
        }
        Some(Ok(Some(v)))
    }
}
