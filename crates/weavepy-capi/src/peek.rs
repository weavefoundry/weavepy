//! The value behind an argument of a C API function, read where it stands.
//!
//! [`crate::object::clone_object`] answers for every kind of object, and
//! hands out a reference that is let go of again; a function called in a
//! loop on strings, numbers, and dictionaries spends most of its time there.
//! Those are their value, or have it in the prefix of their mirror, which the
//! caller's own reference keeps alive for as long as the function runs.

use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;

use weavepy_vm::object::{DictData, Object, SetData};
use weavepy_vm::sync::{Rc, RefCell};
use weavepy_vm::types::TypeObject;

use crate::object::PyObject;

/// The value of an object, for as long as the object is C's: a handle that
/// has no reference of its own.
pub(crate) struct Lent<'a>(ManuallyDrop<Object>, PhantomData<&'a Object>);

impl Lent<'_> {
    /// Of a value in a box.
    #[inline(always)]
    fn of(o: &Object) -> Self {
        // SAFETY: a second handle to the box's value, never dropped, which
        // the box outlives.
        Self(ManuallyDrop::new(unsafe { std::ptr::read(o) }), PhantomData)
    }
}

impl Deref for Lent<'_> {
    type Target = Object;
    #[inline(always)]
    fn deref(&self) -> &Object {
        &self.0
    }
}

/// The value of `p`, a string, a number, bytes, a dictionary, or a set of
/// ours that no C code is still filling in; `None` for anything else.
///
/// # Safety
/// `p` must be null or live, and stay so for `'a`.
#[inline(always)]
pub(crate) unsafe fn value_of<'a>(p: *mut PyObject) -> Option<Lent<'a>> {
    if p.is_null() {
        return None;
    }
    let ty = unsafe { (*p).ob_type };
    // (Strings, and the dictionaries that are asked about them, come first.)
    if let Some(kind) = unsafe { crate::direct::kind_of(p, ty) } {
        // SAFETY: never dropped.
        let value = unsafe { crate::direct::value(p, kind) }?;
        return Some(Lent(ManuallyDrop::new(value), PhantomData));
    }
    unsafe { other_value(p, ty) }.map(Lent::of)
}

/// [`value_of`] of anything but bytes and an ASCII string, `ty` its type.
#[inline(never)]
unsafe fn other_value<'a>(
    p: *mut PyObject,
    ty: *mut crate::types::PyTypeObject,
) -> Option<&'a Object> {
    // (Most of what is asked for and isn't a string is an instance.)
    if crate::types::known_flags(ty) & crate::types::tyflag::FAITHFUL == 0
        || !crate::object::is_weavepy_owned(p)
    {
        return None;
    }
    let pre = unsafe { &*crate::mirror::prefix_of(p) };
    match &pre.obj {
        Object::Str(_) | Object::WStr(_) if !pre.str_buffer() => Some(&pre.obj),
        Object::Int(_)
        | Object::Float(_)
        | Object::Long(_)
        | Object::Complex(_)
        | Object::Dict(_)
        | Object::Set(_)
        | Object::FrozenSet(_)
        | Object::ByteArray(_) => Some(&pre.obj),
        _ => None,
    }
}

/// The class whose type `p` is, if classes with its metaclass are hashed and
/// compared by identity.
///
/// # Safety
/// `p` must be live. (A type that the bridge knows lives on.)
#[inline]
pub(crate) unsafe fn class_of<'a>(p: *mut PyObject) -> Option<&'a Rc<TypeObject>> {
    if unsafe { (*(*p).ob_type).tp_flags } & crate::layout::tpflags::TYPE_SUBCLASS == 0 {
        return None;
    }
    unsafe { crate::types::bridge_ref(p.cast()) }
        .filter(|t| weavepy_vm::object::type_hash_is_identity(t))
}

/// The instance `p` of a class, where its box or its body holds it for C's
/// references; `None` for anything else, and for what is more than that (a
/// value that C may have changed, an instance that's only lent to C).
///
/// # Safety
/// `p` must be live, and stay so for `'a`: the caller's reference is one of
/// those that it's held for.
#[inline]
pub(crate) unsafe fn instance_of<'a>(p: *mut PyObject) -> Option<&'a Object> {
    use crate::types::{known_flags, tyflag};
    let flags = known_flags(unsafe { (*p).ob_type });
    if flags & (tyflag::FAITHFUL | tyflag::CONTAINER) != 0 || !crate::object::is_weavepy_owned(p) {
        return None;
    }
    let obj = if flags & tyflag::INLINE != 0 {
        let pre = unsafe { &*crate::mirror::prefix_of(p) };
        // (A value's is there once it has been read from the struct.)
        if (flags & (tyflag::VALUE_BASE_KNOWN | tyflag::VALUE_BASE) != tyflag::VALUE_BASE_KNOWN
            && !matches!(&pre.obj, Object::Instance(i) if i.native.get().is_some()))
            || pre.list_synced()
        {
            return None;
        }
        &pre.obj
    } else if flags & tyflag::HEAP != 0 {
        unsafe { &(*p.cast::<crate::object::PyObjectBox>()).payload.obj }
    } else {
        return None;
    };
    matches!(obj, Object::Instance(_)).then_some(obj)
}

/// Whether `p`, for which [`instance_of`] has an instance, is a box: a struct
/// made for C of an object that has none itself.
///
/// # Safety
/// As [`instance_of`]'s.
#[inline]
pub(crate) unsafe fn is_boxed(p: *mut PyObject) -> bool {
    use crate::types::{known_flags, tyflag};
    known_flags(unsafe { (*p).ob_type }) & tyflag::INLINE == 0
}

/// The dictionary of `p`, if that is a `dict`. (No C code can make one but
/// through the bridge, so the type says that it's one of ours.)
///
/// # Safety
/// As [`value_of`]'s.
#[inline]
pub(crate) unsafe fn dict_value<'a>(p: *mut PyObject) -> Option<&'a Rc<RefCell<DictData>>> {
    if p.is_null() || !std::ptr::eq(unsafe { (*p).ob_type }, crate::types::PyDict_Type.as_ptr()) {
        return None;
    }
    match unsafe { &(*crate::mirror::prefix_of(p)).obj } {
        Object::Dict(rc) => Some(rc),
        _ => None,
    }
}

/// The set of `p`, if that is a `set` itself. (As in [`dict_value`].)
///
/// # Safety
/// As [`value_of`]'s, for a `p` that isn't null.
#[inline]
pub(crate) unsafe fn set_value<'a>(p: *mut PyObject) -> Option<&'a Rc<RefCell<SetData>>> {
    if !std::ptr::eq(unsafe { (*p).ob_type }, crate::types::PySet_Type.as_ptr()) {
        return None;
    }
    match unsafe { &(*crate::mirror::prefix_of(p)).obj } {
        Object::Set(rc) => Some(rc),
        _ => None,
    }
}

/// The function `p`, if it's one of the VM's own.
///
/// # Safety
/// As [`value_of`]'s, for a `p` that isn't null.
#[inline]
pub(crate) unsafe fn function<'a>(p: *mut PyObject) -> Option<&'a Object> {
    if !std::ptr::eq(
        unsafe { (*p).ob_type },
        crate::types::PyFunction_Type.as_ptr(),
    ) || !crate::object::is_weavepy_owned(p)
    {
        return None;
    }
    let obj = unsafe { &(*p.cast::<crate::object::PyObjectBox>()).payload.obj };
    matches!(obj, Object::Function(_)).then_some(obj)
}

/// The VM's own callable `p`: a function or a method is lent by its box.
///
/// # Safety
/// As [`Arg::new`]'s.
pub(crate) unsafe fn callee(p: *mut PyObject) -> Arg {
    let lent = if std::ptr::eq(
        unsafe { (*p).ob_type },
        crate::types::PyMethod_Type.as_ptr(),
    ) {
        // (One of these types has a prefix.)
        let obj = unsafe { &(*crate::mirror::prefix_of(p)).obj };
        matches!(obj, Object::BoundMethod(_)).then_some(obj)
    } else {
        unsafe { function(p) }
    };
    match lent {
        Some(o) => Arg {
            // SAFETY: a second handle to the box's value, never dropped,
            // that the box outlives (the caller's word).
            obj: ManuallyDrop::new(unsafe { std::ptr::read(o) }),
            own: false,
        },
        None => Arg::own(unsafe { crate::object::clone_object(p) }),
    }
}

/// An argument's object: lent by its box where [`value_of`] has it, and a
/// reference of its own otherwise.
pub(crate) struct Arg {
    obj: ManuallyDrop<Object>,
    own: bool,
}

impl Arg {
    /// # Safety
    /// `p` must be null (which reads as `None`) or live, and outlive this.
    #[inline]
    pub(crate) unsafe fn new(p: *mut PyObject) -> Self {
        let lent = match unsafe { value_of(p) } {
            None if !p.is_null() => unsafe { instance_of(p) }.map(Lent::of),
            lent => lent,
        };
        match lent {
            Some(Lent(obj, _)) => Self { obj, own: false },
            None => Self {
                obj: ManuallyDrop::new(unsafe { crate::object::clone_object(p) }),
                own: true,
            },
        }
    }

    /// The value of `p`, which is that of its base for an instance of a
    /// subclass of a built-in type.
    ///
    /// # Safety
    /// As [`Self::new`]'s.
    #[inline]
    pub(crate) unsafe fn value(p: *mut PyObject) -> Self {
        match unsafe { value_of(p) } {
            Some(Lent(obj, _)) => Self { obj, own: false },
            None => Self::own(unsafe { crate::object::clone_object_value(p) }),
        }
    }

    /// An object with a reference of its own.
    #[inline]
    pub(crate) fn own(obj: Object) -> Self {
        Self {
            obj: ManuallyDrop::new(obj),
            own: true,
        }
    }

    /// The object, which is to be dropped if the flag says that it has a
    /// reference of its own, and else isn't.
    #[inline(always)]
    pub(crate) fn into_parts(self) -> (ManuallyDrop<Object>, bool) {
        let this = ManuallyDrop::new(self);
        // SAFETY: `this`, which isn't dropped, gives its handle away.
        (unsafe { std::ptr::read(&this.obj) }, this.own)
    }

    /// The object, with a reference of its own.
    #[inline]
    pub(crate) fn take(mut self) -> Object {
        if self.own {
            self.own = false;
            // SAFETY: not dropped again, now that it isn't this one's own.
            unsafe { ManuallyDrop::take(&mut self.obj) }
        } else {
            Object::clone(&self.obj)
        }
    }
}

impl Drop for Arg {
    #[inline]
    fn drop(&mut self) {
        if self.own {
            // SAFETY: its own, dropped once.
            unsafe { ManuallyDrop::drop(&mut self.obj) };
        }
    }
}

impl Deref for Arg {
    type Target = Object;
    #[inline]
    fn deref(&self) -> &Object {
        &self.obj
    }
}

/// The dictionary behind an argument.
pub(crate) enum DictArg<'a> {
    Lent(&'a Rc<RefCell<DictData>>),
    /// An instance's.
    Inner(&'a Rc<RefCell<DictData>>),
    Own(Rc<RefCell<DictData>>),
}

impl DictArg<'_> {
    /// The concrete dictionary behind `p`: a `dict`, or the native value of
    /// an instance of a subclass.
    ///
    /// # Safety
    /// `p` must be live, and outlive this.
    #[inline]
    pub(crate) unsafe fn new(p: *mut PyObject) -> Option<Self> {
        match unsafe { dict_value(p) } {
            Some(rc) => Some(Self::Lent(rc)),
            None => match unsafe { instance_of(p) } {
                Some(Object::Instance(inst)) => match inst.native.get() {
                    Some(Object::Dict(rc)) => Some(Self::Inner(rc)),
                    _ => None,
                },
                _ => unsafe { Self::of_other(p) },
            },
        }
    }

    #[inline(never)]
    unsafe fn of_other(p: *mut PyObject) -> Option<Self> {
        crate::containers::as_dict_rc(&unsafe { crate::object::clone_object(p) }).map(Self::Own)
    }

    /// Write the length into `p`, the object this is of, where C's
    /// `PyDict_GET_SIZE` reads it.
    ///
    /// # Safety
    /// `p` must be live.
    #[inline]
    pub(crate) unsafe fn publish_len(&self, p: *mut PyObject) {
        match self {
            Self::Lent(rc) => {
                let used = rc.borrow().len() as crate::object::PySsizeT;
                unsafe { (*p.cast::<crate::layout::PyDictObject>()).ma_used = used };
            }
            Self::Inner(_) | Self::Own(_) => unsafe { crate::mirror::sync_dict_ma_used(p) },
        }
    }
}

impl Deref for DictArg<'_> {
    type Target = RefCell<DictData>;
    #[inline]
    fn deref(&self) -> &RefCell<DictData> {
        match self {
            Self::Lent(rc) | Self::Inner(rc) => rc,
            Self::Own(rc) => rc,
        }
    }
}

/// Whether `key` is hashed and compared without running any Python code,
/// against any key of the same kind.
#[inline]
pub(crate) fn plain_key(key: &Object) -> bool {
    matches!(key, Object::Str(_) | Object::Int(_))
}

/// `r`, or `None` with its error set.
#[inline]
pub(crate) fn told<T>(r: Result<T, weavepy_vm::error::RuntimeError>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            crate::errors::set_pending_from_runtime(e);
            None
        }
    }
}

/// [`told`] of `f`, which may run a `__hash__` or an `__eq__` for `key`.
#[inline]
pub(crate) fn keyed<T>(
    key: &Object,
    f: impl FnOnce() -> Result<T, weavepy_vm::error::RuntimeError>,
) -> Option<T> {
    if plain_key(key) {
        return told(f());
    }
    told(crate::interp::ensure_active(f))
}

/// The value of `key` in `dict`: `Err` with the error set, and `Ok(None)`
/// without one if it has no such key.
#[inline]
pub(crate) fn dict_find(dict: &RefCell<DictData>, key: &Object) -> Result<Option<Object>, ()> {
    {
        let d = dict.borrow();
        if let Some((_, found)) = d.find_object_hashing(key) {
            // SAFETY: an entry the lookup gave, of a table still borrowed.
            return Ok(found
                .ok()
                .map(|p| unsafe { d.value_at_unchecked(p) }.clone()));
        }
    }
    Ok(dict_find_slow(dict, key)?.map(|(_, _, value)| value))
}

/// An entry of a dictionary: its place, the key it has there, and its value.
type Entry = (usize, Object, Object);

#[inline(never)]
pub(crate) fn dict_find_slow(dict: &RefCell<DictData>, key: &Object) -> Result<Option<Entry>, ()> {
    let at = match weavepy_vm::keyed::dict_place_quiet(dict, key) {
        Some(at) => at,
        None => keyed(key, || weavepy_vm::keyed::dict_place(dict, key)).ok_or(())?,
    };
    Ok(at.and_then(|i| {
        let d = dict.borrow();
        d.get_index(i).map(|(k, v)| (i, k.0.clone(), v.clone()))
    }))
}
