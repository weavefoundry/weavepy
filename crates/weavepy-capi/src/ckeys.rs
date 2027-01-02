//! Keys of a dictionary or a set that aren't a number or a string, found by
//! C's pointers.
//!
//! The VM hashes and compares a key by its class's methods. For an
//! extension's object those are the functions in its type's slots, so that
//! asking the VM means a way from C to the VM and back to C, for each hash
//! and for each comparison, with all that a change of sides takes. Here the
//! slots are called as they stand, and a tuple is hashed and compared item by
//! item where C has it, with no tuple of the VM's made for it.

use std::os::raw::c_int;

use weavepy_vm::object::{DictData, KeyTable, Object, SetData, TupleHasher};
use weavepy_vm::sync::{Rc, RefCell};

use crate::object::PyObject;
use crate::peek::{told, Arg};

/// The hash of the key `k`, or an error that's set. `None`, with nothing
/// done, for one that the VM hashes.
///
/// # Safety
/// As of all of these: live objects, under the GIL.
#[inline]
pub(crate) unsafe fn hash(k: *mut PyObject) -> Option<Result<i64, ()>> {
    if std::ptr::eq(unsafe { (*k).ob_type }, crate::types::PyTuple_Type.as_ptr()) {
        return Some(unsafe { hash_tuple(k) });
    }
    if let Some(class) = unsafe { crate::peek::class_of(k) } {
        return Some(Ok(weavepy_vm::object::class_hash(class)));
    }
    match unsafe { crate::own_slots::hash(k) }? {
        -1 => Some(Err(())),
        h => Some(Ok(h as i64)),
    }
}

/// [`hash`], with the error that a dictionary (`"dict key"`) or a set
/// (`"set element"`) raises for a key that has none.
///
/// # Safety
/// See [`hash`].
#[inline]
pub(crate) unsafe fn hash_for(k: *mut PyObject, what: &str) -> Option<Result<i64, ()>> {
    let hash = unsafe { hash(k) };
    if hash == Some(Err(())) {
        unsafe { reword(k, what) };
    }
    hash
}

#[cold]
unsafe fn reword(k: *mut PyObject, what: &str) {
    use weavepy_vm::error::RuntimeError;
    let Some(e) = crate::errors::take_pending_error_runtime() else {
        return;
    };
    let RuntimeError::PyException(raised) = &e else {
        crate::errors::set_pending_from_runtime(e);
        return;
    };
    if raised.type_name() != "TypeError" {
        crate::errors::set_pending_from_runtime(e);
        return;
    }
    let name = unsafe { crate::object::clone_object(k) }.type_name_owned();
    let said = raised.message();
    crate::errors::set_type_error(format!("cannot use '{name}' as a {what} ({said})"));
}

/// The hash of the exact tuple `t`, which its struct keeps.
///
/// # Safety
/// See [`hash`].
pub(crate) unsafe fn hash_tuple(t: *mut PyObject) -> Result<i64, ()> {
    let head = t.cast::<crate::layout::PyTupleObject>();
    let known = unsafe { (*head).ob_hash };
    if known != -1 {
        return Ok(known as i64);
    }
    if crate::abstract_::c_stack_exhausted(" while calling a Python object") {
        return Err(());
    }
    let mut hash = TupleHasher::new();
    let n = unsafe { crate::bare::pointers(t) }.len();
    for i in 0..n {
        // (Read one by one: a hash can be any code.)
        let item = unsafe { crate::bare::pointers(t) }.get(i).copied();
        let h = match item {
            Some(item) if !item.is_null() => match unsafe { crate::peek::class_of(item) } {
                Some(class) => weavepy_vm::object::class_hash(class) as _,
                None => unsafe { crate::abstract_::PyObject_Hash(item) },
            },
            _ => 0,
        };
        if h == -1 {
            return Err(());
        }
        hash.push(h as i64);
    }
    let hash = hash.finish(n);
    unsafe { (*head).ob_hash = hash as _ };
    Ok(hash)
}

/// Whether the key `own` of a table is equal to `k`, where that can be told
/// from the two as they stand.
unsafe fn told_apart(own: &Object, k: *mut PyObject) -> Option<bool> {
    match own {
        Object::Str(a) => match &*unsafe { crate::peek::value_of(k) }? {
            Object::Str(b) => Some(a == b),
            Object::Int(_) => Some(false),
            _ => None,
        },
        Object::Int(a) => match &*unsafe { crate::peek::value_of(k) }? {
            Object::Int(b) => Some(a == b),
            Object::Str(_) => Some(false),
            _ => None,
        },
        Object::None | Object::Bool(_) => {
            (crate::mirror::immortal_box(own) == Some(k)).then_some(true)
        }
        Object::Instance(_) => unsafe { crate::peek::instance_of(k) }
            .is_some_and(|o| o.is_same(own))
            .then_some(true),
        Object::Type(a) => unsafe { crate::peek::class_of(k) }.map(|b| Rc::ptr_eq(a, b)),
        Object::Tuple(items) => {
            if !std::ptr::eq(unsafe { (*k).ob_type }, crate::types::PyTuple_Type.as_ptr()) {
                return None;
            }
            let slots = unsafe { crate::bare::pointers(k) };
            if items.len() != slots.len() {
                return Some(false);
            }
            for (own, &p) in items.iter().zip(slots) {
                if p.is_null() || matches!(own, Object::Tuple(_)) {
                    return None;
                }
                if !unsafe { told_apart(own, p) }? {
                    return Some(false);
                }
            }
            Some(true)
        }
        _ => None,
    }
}

/// A table of keys, as it's read here.
pub(crate) trait Table {
    type Of: KeyTable;
    fn read<R>(&self, f: impl FnOnce(&Self::Of) -> R) -> R;
    /// Where `key` is, by the VM's way.
    fn ask(
        &self,
        key: &Object,
        hash: i64,
    ) -> Result<Option<usize>, weavepy_vm::error::RuntimeError>;
}

impl Table for RefCell<DictData> {
    type Of = DictData;
    fn read<R>(&self, f: impl FnOnce(&DictData) -> R) -> R {
        f(&self.borrow())
    }
    fn ask(
        &self,
        key: &Object,
        hash: i64,
    ) -> Result<Option<usize>, weavepy_vm::error::RuntimeError> {
        weavepy_vm::keyed::dict_place_hashed(self, key, hash)
    }
}

impl Table for RefCell<SetData> {
    type Of = SetData;
    fn read<R>(&self, f: impl FnOnce(&SetData) -> R) -> R {
        f(&self.borrow())
    }
    fn ask(
        &self,
        key: &Object,
        hash: i64,
    ) -> Result<Option<usize>, weavepy_vm::error::RuntimeError> {
        weavepy_vm::keyed::set_place_hashed(self, key, hash)
    }
}

/// (A frozenset's, which nothing changes. Only whether there is one matters.)
impl Table for SetData {
    type Of = Self;
    fn read<R>(&self, f: impl FnOnce(&Self) -> R) -> R {
        f(self)
    }
    fn ask(
        &self,
        key: &Object,
        _hash: i64,
    ) -> Result<Option<usize>, weavepy_vm::error::RuntimeError> {
        Ok(weavepy_vm::keyed::frozen_has(self, key)?.then_some(0))
    }
}

/// Where the key `k`, whose hash is `hash`, is in `table`: `None` with the
/// error set that a comparison raised.
///
/// # Safety
/// See [`hash`].
pub(crate) unsafe fn place(
    table: &impl Table,
    k: *mut PyObject,
    hash: i64,
) -> Option<Option<usize>> {
    let mut unsure = None;
    let at = table.read(|t| {
        t.find_by_hash(hash, |own| {
            unsafe { told_apart(&own.0, k) }.unwrap_or_else(|| {
                unsure = Some((own.0.clone(), std::ptr::from_ref(own), t.stamp()));
                true
            })
        })
    });
    let Some((own, at_key, stamp)) = unsure else {
        return Some(at);
    };
    let p = crate::object::into_owned(own.clone());
    let same: c_int = unsafe { crate::abstract_::PyObject_RichCompareBool(p, k, 2) };
    unsafe { crate::object::Py_DecRef(p) };
    if same < 0 {
        return None;
    }
    if same != 0 && table.read(|t| t.stamp() == stamp && t.key_is_at(at_key, &own)) {
        return Some(at);
    }
    // (Another key of the same hash, or the comparison changed the table.)
    let key = unsafe { Arg::new(k) };
    told(crate::interp::ensure_active(|| table.ask(&key, hash)))
}

/// Add `item` to the set: whether it was new, or `None` with an error set.
///
/// # Safety
/// See [`hash`].
#[inline]
pub(crate) unsafe fn add(set: &RefCell<SetData>, item: *mut PyObject) -> Option<bool> {
    let quiet = |key: &Object| {
        weavepy_vm::keyed::set_store_quiet(set, key)
            .or_else(|| crate::peek::keyed(key, || weavepy_vm::keyed::set_store(set, key)))
    };
    if let Some(key) = unsafe { crate::peek::value_of(item) } {
        quiet(&key)
    } else {
        if let Some(hash) = unsafe { hash_for(item, "set element") } {
            let hash = hash.ok()?;
            if unsafe { place(set, item, hash) }?.is_some() {
                return Some(false);
            }
            let key = unsafe { Arg::new(item) };
            weavepy_vm::keyed::note_hash(&key, hash);
            weavepy_vm::keyed::set_add_new(set, &key, hash);
            return Some(true);
        }
        let key = unsafe { Arg::new(item) };
        quiet(&key)
    }
}

/// Whether `item` is in the set: `None` with an error set.
///
/// # Safety
/// See [`hash`].
#[inline]
pub(crate) unsafe fn has(
    set: &impl Table<Of = SetData>,
    item: *mut PyObject,
    ask: impl FnOnce(&Object) -> Result<bool, weavepy_vm::error::RuntimeError>,
) -> Option<bool> {
    let quiet = |key: &Object| {
        set.read(|s| weavepy_vm::keyed::set_has_quiet(s, key))
            .or_else(|| crate::peek::keyed(key, || ask(key)))
    };
    if let Some(key) = unsafe { crate::peek::value_of(item) } {
        return quiet(&key);
    }
    if let Some(hash) = unsafe { hash_for(item, "set element") } {
        return Some(unsafe { place(set, item, hash.ok()?) }?.is_some());
    }
    let key = unsafe { Arg::new(item) };
    quiet(&key)
}
