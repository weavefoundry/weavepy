//! `PyList_*`, `PyTuple_*`, `PyDict_*`, `PySet_*`, `PyFrozenSet_*`.
//!
//! Containers wrap WeavePy's native [`Object::List`], [`Object::Tuple`],
//! [`Object::Dict`], [`Object::Set`], [`Object::FrozenSet`] variants
//! through the same boxing machinery as scalars. Mutating operations
//! borrow the inner `RefCell` for the duration of the call.

use crate::lock::GilMutex;
use crate::peek::{dict_find, keyed, Arg, DictArg};
use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::ptr;
use weavepy_vm::fasthash::FxHashMap;
use weavepy_vm::shared_value::SharedStr;
use weavepy_vm::sync::Rc;
use weavepy_vm::sync::RefCell;

use weavepy_vm::object::{DictData, DictKey, Object, SetData};

use crate::object::{PyHashT, PyObject, PySsizeT};

/// Interned `*mut PyObject` cache for `PyTuple_GetItem` /
/// `PyList_GetItem`'s "borrowed reference" contract. Without it
/// we'd either leak fresh boxes on every call or hand callers a
/// dangling pointer. The cache is keyed on the container's
/// pointer + index so repeated `PyTuple_GetItem(t, 0)` calls
/// return the same `*mut PyObject` (matching CPython).
///
/// Process-global (RFC 0047, wave 5): a container built on the main
/// thread is read from `threading.Thread` workers; a per-thread cache
/// would mint divergent "borrowed" pointers per thread and leak the
/// pinned boxes on thread exit. Stored as raw addresses in `usize`
/// (both key and value) so the `static` is `Send`.
///
/// Two-level (container → slot → box): [`crate::object::free_box`] runs
/// [`invalidate_borrowed_cache`] on *every* box free, so eviction must be
/// an O(1) `remove(&container)` — a flat `(container, idx)`-keyed map
/// forced a full-cache scan per free, which under pandas (thousands of
/// live entries) made every object free O(cache) and dominated entire
/// test-suite runs (84% of CPU in `free_box`).
static BORROWED_ITEM_CACHE: GilMutex<Option<FxHashMap<usize, FxHashMap<isize, usize>>>> =
    GilMutex::new(None);

/// The containers that have an entry in [`BORROWED_ITEM_CACHE`] or a table of
/// [`crate::dictbox`]'s, so that freeing any other object asks neither.
static CACHE_OWNERS: crate::ptrset::PtrBits = crate::ptrset::PtrBits::new();

/// Whether `container` may have lent a pointer to a box of its own.
#[inline]
pub(crate) fn has_borrowed(container: *mut PyObject) -> bool {
    CACHE_OWNERS.contains(container as usize)
}

/// Record that `container` has.
pub(crate) fn note_borrowed(container: *mut PyObject) {
    CACHE_OWNERS.insert(container as usize);
}

/// How many entries of the dict mirror `dict` have boxes that C borrowed, if
/// every box that belongs to it is of a plain value.
pub(crate) fn plain_dict_boxes(dict: *mut PyObject) -> Option<usize> {
    if !has_borrowed(dict) {
        return Some(0);
    }
    if let Some(items) = BORROWED_ITEM_CACHE.lock().ok()?.as_ref() {
        if items.contains_key(&(dict as usize)) {
            return None;
        }
    }
    crate::dictbox::plain_count(dict)
}

/// A dict entry's key as [`crate::dictbox`] knows it. A string and an integer
/// name themselves, whichever equal key the entry was looked up by; any other
/// key is named by the address of the object that the dict itself holds (see
/// [`names_itself`]), so that no `__eq__` or `__repr__` runs to find a box.
#[derive(Clone, Debug)]
pub(crate) enum KeyId {
    Str(SharedStr),
    /// Python dict keys unify across the numeric tower (`d[2]`, `d[2.0]`,
    /// and `d[True]`/`d[1]` all address one slot), so the borrowed boxes
    /// must too: pandas' `index.pyx` builds a position dict with an `int`
    /// key and reads it back with the equal `float`, and two ids would pin
    /// two diverging mirrors of the same list value.
    Int(i64),
    Of(u64),
}

impl PartialEq for KeyId {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Str(a), Self::Str(b)) => {
                SharedStr::ptr_eq(a, b)
                    || weavepy_vm::dictmap::key_bytes_eq(a.as_bytes(), b.as_bytes())
            }
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Of(a), Self::Of(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for KeyId {}

impl std::hash::Hash for KeyId {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(match self {
            // (The hash that the string keeps.)
            Self::Str(s) => SharedStr::hash_cached(s) as u64,
            Self::Int(i) => *i as u64,
            Self::Of(p) => *p >> 4,
        });
    }
}

/// The machine integer that `f` equals, if it does.
#[inline]
fn whole(f: f64) -> Option<i64> {
    // (The range is `i64`'s, whose upper end no float reaches from below.)
    ((-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f) && f.fract() == 0.0)
        .then_some(f as i64)
}

/// Whether [`LentKeyId::of`] gives the same for `key` as for any equal key a
/// dict may hold in its place. If not, it has to be asked of the dict's own.
#[inline]
pub(crate) fn names_itself(key: &Object) -> bool {
    match key {
        Object::Str(_) | Object::Int(_) | Object::Bool(_) => true,
        Object::Float(f) => whole(*f).is_some(),
        _ => false,
    }
}

/// The [`KeyId`] of a key that outlives it, whose string it only borrows.
pub(crate) struct LentKeyId(std::mem::ManuallyDrop<KeyId>);

impl LentKeyId {
    #[inline]
    pub(crate) fn id(&self) -> &KeyId {
        &self.0
    }

    #[inline]
    pub(crate) fn of(key: &Object) -> Self {
        let by_address = || KeyId::Of(weavepy_vm::weakref_registry::id_of(key));
        // (Never dropped: only a string would have anything to let go of, and
        // it isn't this one's.)
        Self(std::mem::ManuallyDrop::new(match key {
            // SAFETY: a second handle to the string, never dropped.
            Object::Str(s) => KeyId::Str(unsafe { ptr::read(s) }),
            Object::Int(i) => KeyId::Int(*i),
            Object::Bool(b) => KeyId::Int(i64::from(*b)),
            Object::Float(f) => whole(*f).map_or_else(by_address, KeyId::Int),
            _ => by_address(),
        }))
    }
}

/// Keep `value` (the *caller's* box, of `value_obj`) as the canonical C
/// reference of what `container`, a module or a dict, holds under `key`, in
/// place of any previous one: it outlives the caller's matching `Py_DECREF`.
pub(crate) fn dict_retain_value(
    container: *mut PyObject,
    key: &Object,
    value: *mut PyObject,
    value_obj: Object,
) {
    if !value.is_null() {
        dict_pin_value(container, crate::dictbox::ANYWHERE, key, value, value_obj);
    }
}

/// Diagnostic: log `_engine`/`_cache` dict operations (RFC 0045 body-reuse
/// debugging). Gated on `WEAVEPY_BODY_TRACE`.
#[inline(always)]
fn engine_dict_trace(
    tag: &str,
    dict: *mut PyObject,
    key: &Object,
    found: bool,
    boxp: *mut PyObject,
) {
    if crate::mirror::body_trace_enabled() {
        engine_dict_log(tag, dict, key, found, boxp);
    }
}

#[cold]
fn engine_dict_log(tag: &str, dict: *mut PyObject, key: &Object, found: bool, boxp: *mut PyObject) {
    let key_id = key.repr();
    if !key_id.contains("_engine") {
        return;
    }
    let ty = if boxp.is_null() {
        "<null>".to_string()
    } else {
        unsafe { crate::object::debug_type_name(boxp) }
    };
    eprintln!(
        "[EDICT] {} dict=0x{:x} key={} found={} box=0x{:x} boxtype={}",
        tag, dict as usize, key_id, found, boxp as usize, ty,
    );
}

/// Install or reuse the interned borrowed-reference pointer for the
/// `(container, index)` slot. Subsequent calls with the same
/// container pointer + index return the same `*mut PyObject`.
pub(crate) fn intern_borrowed_item(container: *mut PyObject, item: Object) -> *mut PyObject {
    intern_borrowed_at(container, isize::MIN /* sentinel */, item)
}

pub(crate) fn intern_borrowed_at(
    container: *mut PyObject,
    idx: isize,
    item: Object,
) -> *mut PyObject {
    let ckey = container as usize;
    if let Some(p) = BORROWED_ITEM_CACHE.lock().ok().and_then(|g| {
        g.as_ref()
            .and_then(|m| m.get(&ckey))
            .and_then(|slots| slots.get(&idx).copied())
    }) {
        return p as *mut PyObject;
    }
    // Mint outside the lock: `into_owned` can re-enter the C-API (and
    // this cache) through mirror seeding / dunder shims.
    let p = crate::object::into_owned(item);
    CACHE_OWNERS.insert(ckey);
    if let Ok(mut g) = BORROWED_ITEM_CACHE.lock() {
        // A racing thread may have minted its own box first; keep the
        // existing entry (callers already hold `p` for this call) so the
        // borrowed-pointer contract stays single-valued per slot.
        let slots = g
            .get_or_insert_with(FxHashMap::default)
            .entry(ckey)
            .or_default();
        if let Some(&existing) = slots.get(&idx) {
            drop(g);
            unsafe { crate::object::Py_DecRef(p) };
            return existing as *mut PyObject;
        }
        slots.insert(idx, p as usize);
    }
    p
}

/// Drop every cached borrowed-reference entry pinned to `container`.
/// Called from `free_box` when the container's refcount hits zero
/// so a later allocation that lands at the same address starts
/// with a clean slate.
#[inline]
pub(crate) fn invalidate_borrowed_cache(container: *mut crate::object::PyObject) {
    if CACHE_OWNERS.contains(container as usize) {
        invalidate_owner(container);
    }
}

#[cold]
#[inline(never)]
fn invalidate_owner(container: *mut crate::object::PyObject) {
    let key = container as usize;
    CACHE_OWNERS.remove(key);
    // O(1) eviction (see the cache doc comment): remove the container's
    // whole slot map. Collect-then-drop so we never hold the cache lock
    // while the recursive `Py_DecRef` walks back into the cache (the
    // freed item itself might be a container with cached entries).
    let drained: Option<FxHashMap<isize, usize>> = BORROWED_ITEM_CACHE
        .lock()
        .ok()
        .and_then(|mut g| g.as_mut().and_then(|map| map.remove(&key)));
    if let Some(slots) = drained {
        for (_, p) in slots {
            unsafe { crate::object::Py_DecRef(p as *mut crate::object::PyObject) };
        }
    }
    crate::dictbox::forget_all(container);
}

// ----------------------------------------------------------------
// PyList.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyList_New(size: PySsizeT) -> *mut PyObject {
    crate::interp::release_held();
    crate::bare::new_list(size.max(0) as usize)
}

#[no_mangle]
pub unsafe extern "C" fn PyList_Append(list: *mut PyObject, item: *mut PyObject) -> c_int {
    if list.is_null() || item.is_null() {
        return -1;
    }
    // RFC 0046 (wave 4): a faithful list stores its elements in the inline
    // `ob_item` buffer (the source of truth every read-back — including a
    // stock `PyList_GET_ITEM` macro — consults), so the append must land
    // there, not on the now-vestigial staged native list.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        unsafe { crate::mirror::list_append(list, item) };
        return 0;
    }
    // Defensive fallback for a (today unreachable) non-mirror list box.
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => {
            rc.borrow_mut()
                .push(unsafe { crate::object::clone_object(item) });
            0
        }
        _ => {
            crate::errors::set_type_error("expected list");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyList_Insert(
    list: *mut PyObject,
    index: PySsizeT,
    item: *mut PyObject,
) -> c_int {
    if list.is_null() || item.is_null() {
        return -1;
    }
    if unsafe { crate::mirror::is_faithful_list(list) } {
        unsafe { crate::mirror::list_insert(list, index, item) };
        return 0;
    }
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => {
            let mut v = rc.borrow_mut();
            let pos = index.clamp(0, v.len() as PySsizeT) as usize;
            v.insert(pos, unsafe { crate::object::clone_object(item) });
            0
        }
        _ => {
            crate::errors::set_type_error("expected list");
            -1
        }
    }
}

/// `PyList_SetItem` *steals* `item`'s reference (CPython convention).
#[no_mangle]
pub unsafe extern "C" fn PyList_SetItem(
    list: *mut PyObject,
    index: PySsizeT,
    item: *mut PyObject,
) -> c_int {
    if list.is_null() {
        return -1;
    }
    // RFC 0046 (wave 4): a faithful list stores elements inline; steal
    // `item` straight into the `ob_item` slot (CPython `PyList_SetItem`
    // takes ownership), releasing the prior occupant. This is the write
    // that keeps the inline buffer — the source of truth — coherent.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        if unsafe { crate::mirror::list_store(list, index, item) } {
            return 0;
        }
        if !item.is_null() {
            unsafe { crate::object::Py_DecRef(item) };
        }
        crate::errors::set_index_error("list assignment index out of range");
        return -1;
    }
    let result = match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => {
            let mut v = rc.borrow_mut();
            if index < 0 || index >= v.len() as PySsizeT {
                drop(v);
                if !item.is_null() {
                    unsafe { crate::object::Py_DecRef(item) };
                }
                crate::errors::set_index_error("list assignment index out of range");
                return -1;
            }
            v[index as usize] = unsafe { crate::object::clone_object(item) };
            0
        }
        _ => {
            crate::errors::set_type_error("expected list");
            -1
        }
    };
    if !item.is_null() {
        unsafe { crate::object::Py_DecRef(item) };
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn PyList_GetItem(list: *mut PyObject, index: PySsizeT) -> *mut PyObject {
    if list.is_null() {
        return ptr::null_mut();
    }
    // RFC 0046 (wave 4): hand back the actual `ob_item` slot (a borrowed
    // reference, per `PyList_GetItem`'s contract) so the pointer is the
    // exact one a prior `PyList_SetItem` / `PyList_Append` stored — stock
    // code compares list elements by identity.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        let n = unsafe { crate::mirror::list_size(list) };
        if index < 0 || index >= n {
            crate::errors::set_index_error("list index out of range");
            return ptr::null_mut();
        }
        return match unsafe { crate::mirror::list_slot(list, index) } {
            Some(slot) if !slot.is_null() => slot,
            // A NULL placeholder (`PyList_New(n)` slot never filled) reads
            // as the immortal `None`, matching CPython's NULL-slot handling.
            _ => crate::singletons::none_ptr(),
        };
    }
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => {
            let v = rc.borrow();
            if index < 0 || index >= v.len() as PySsizeT {
                crate::errors::set_index_error("list index out of range");
                ptr::null_mut()
            } else {
                // Borrowed reference: intern a stable pointer keyed
                // on the list pointer + index so callers get the
                // same `*mut PyObject` for repeated lookups.
                intern_borrowed_at(list, index as isize, v[index as usize].clone())
            }
        }
        _ => ptr::null_mut(),
    }
}

/// `PyList_GetItemRef` (3.13+) — like `PyList_GetItem` but returns a *new*
/// (strong) reference and sets IndexError on a bad index. numpy < 2.5 links
/// it directly in `PyUFunc_AddLoop`'s duplicate-loop scan; the missing
/// export left a NULL dyld stub and importing numpy 2.3.x/2.4.x segfaulted.
#[no_mangle]
pub unsafe extern "C" fn PyList_GetItemRef(list: *mut PyObject, index: PySsizeT) -> *mut PyObject {
    let p = unsafe { PyList_GetItem(list, index) };
    if !p.is_null() {
        unsafe { crate::object::Py_IncRef(p) };
    }
    p
}

#[no_mangle]
pub unsafe extern "C" fn PyList_Size(list: *mut PyObject) -> PySsizeT {
    if list.is_null() {
        return -1;
    }
    // Read `ob_size` straight off a faithful list — which since RFC 0047
    // (wave 5) includes list-subclass container bodies (`FrozenList`),
    // whose `clone_object` is an `Object::Instance` the match below would
    // reject.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        return unsafe { crate::mirror::list_size(list) };
    }
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => rc.borrow().len() as PySsizeT,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyList_AsTuple(list: *mut PyObject) -> *mut PyObject {
    if list.is_null() {
        return ptr::null_mut();
    }
    if let Some(of) = unsafe { crate::seqs::Seq::of_list(list) } {
        return unsafe { crate::seqs::tuple_of(of, 0, of.len()) };
    }
    // A list-subclass container body (RFC 0047, wave 5) reads back as an
    // `Object::Instance`; build the tuple from its authoritative `ob_item`
    // buffer instead.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        if let Object::List(rc) = unsafe { crate::mirror::read_list(list) } {
            return crate::object::into_owned(Object::new_tuple(rc.borrow().clone()));
        }
    }
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => crate::object::into_owned(Object::new_tuple(rc.borrow().clone())),
        _ => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyList_Reverse(list: *mut PyObject) -> c_int {
    if list.is_null() {
        return -1;
    }
    // RFC 0046 (wave 4): permute the inline `ob_item` pointers in place
    // (a pure reordering — no refcount change) so the source of truth is
    // reversed, not a throwaway reconstruction.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        let mut ptrs = unsafe { crate::mirror::list_ptrs(list) };
        ptrs.reverse();
        unsafe { crate::mirror::list_permute(list, &ptrs) };
        return 0;
    }
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => {
            rc.borrow_mut().reverse();
            0
        }
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyList_Sort(list: *mut PyObject) -> c_int {
    if list.is_null() {
        return -1;
    }
    // The VM's own sort, on the list that both sides have: the elements'
    // `__lt__` decides, and an error in one is the caller's to see.
    let faithful = unsafe { crate::mirror::is_faithful_list(list) };
    let items = if faithful {
        unsafe { crate::mirror::list_for_vm(list) }
    } else {
        Some(unsafe { crate::object::clone_object(list) })
    };
    let sort = items
        .filter(|o| matches!(o, Object::List(_)))
        .and_then(|o| {
            weavepy_vm::Interpreter::optional_attr_quick(&o, &crate::names::of(c"sort"))?
        });
    let Some(sort) = sort else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    };
    let done = crate::vectorcall::call_vm(&sort, None, 0, &[], |_| Object::None);
    if faithful {
        unsafe { crate::mirror::sync_list_ob_item(list) };
    }
    if done.is_null() {
        return -1;
    }
    unsafe { crate::object::Py_DecRef(done) };
    0
}

#[no_mangle]
pub unsafe extern "C" fn PyList_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(unsafe { crate::object::clone_object(o) }, Object::List(_)).into()
}

// ----------------------------------------------------------------
// PyTuple.
// ----------------------------------------------------------------
//
// Tuples are immutable, so we model an "in-flight" tuple as an
// `Object::List` until `PyTuple_SetItem` has finished initialising
// the slots, then convert at access time. This matches CPython's
// "tuples returned by `PyTuple_New(n)` start uninitialised, you
// must `PyTuple_SetItem` every slot before exposing them" rule.

/// The longest tuple that there may be memory for.
const LONGEST_TUPLE: usize = isize::MAX as usize / 16;

#[no_mangle]
pub unsafe extern "C" fn PyTuple_New(n: PySsizeT) -> *mut PyObject {
    // RFC 0046 (wave 4): mint a faithful tuple mirror whose inline
    // `ob_item` array is `n` immortal-`None` placeholders. A stock
    // extension fills it with the `PyTuple_SET_ITEM` macro — a direct
    // write into that inline array — and reads it back with
    // `PyTuple_GET_ITEM`; both touch the C body, so it must be a real
    // `PyTupleObject` (not the old `List`-staged stand-in, whose
    // out-of-line `ob_item` pointer sits exactly where the macro would
    // scribble element 0). `clone_object` reconstructs the native tuple
    // from this inline array on read.
    let len = n.max(0) as usize;
    if (1..=LONGEST_TUPLE).contains(&len) {
        let (p, slots) = crate::bare::unfilled(len);
        for i in 0..len {
            unsafe { *slots.add(i) = crate::singletons::none_ptr() };
        }
        return p;
    }
    if len == 0 {
        return crate::bare::no_items();
    }
    unsafe { crate::errors::PyErr_NoMemory() }
}

#[no_mangle]
pub unsafe extern "C" fn PyTuple_SetItem(
    tuple: *mut PyObject,
    pos: PySsizeT,
    item: *mut PyObject,
) -> c_int {
    if tuple.is_null() {
        return -1;
    }
    // RFC 0046 (wave 4): a faithful tuple stores its elements inline; steal
    // `item` into the slot (CPython's `PyTuple_SetItem` takes ownership)
    // and release the prior occupant. This is also what keeps the inline
    // array — the source of truth for every read — in sync.
    if unsafe { crate::mirror::is_faithful_tuple(tuple) } {
        if unsafe { crate::mirror::tuple_store(tuple, pos, item) } {
            return 0;
        }
        if !item.is_null() {
            unsafe { crate::object::Py_DecRef(item) };
        }
        crate::errors::set_index_error("tuple assignment index out of range");
        return -1;
    }
    // Use the raw payload here (not `clone_object`) so the
    // staged-list-with-PyTuple_Type backing isn't frozen mid-fill.
    let raw = unsafe { crate::object::raw_payload(tuple) };
    let Some(raw) = raw else {
        return -1;
    };
    let result = match raw {
        Object::List(rc) => {
            let mut v = rc.borrow_mut();
            if pos < 0 || pos >= v.len() as PySsizeT {
                drop(v);
                if !item.is_null() {
                    unsafe { crate::object::Py_DecRef(item) };
                }
                crate::errors::set_index_error("tuple assignment index out of range");
                return -1;
            }
            v[pos as usize] = unsafe { crate::object::clone_object(item) };
            0
        }
        Object::Tuple(items) => {
            // The tuple is immutable; build a new one and rewrite
            // the box's payload.
            let mut v: Vec<Object> = items.iter().cloned().collect();
            if pos < 0 || pos >= v.len() as PySsizeT {
                if !item.is_null() {
                    unsafe { crate::object::Py_DecRef(item) };
                }
                crate::errors::set_index_error("tuple assignment index out of range");
                return -1;
            }
            v[pos as usize] = unsafe { crate::object::clone_object(item) };
            unsafe {
                crate::object::set_payload(tuple, Object::new_tuple(v));
            }
            0
        }
        _ => {
            if !item.is_null() {
                unsafe { crate::object::Py_DecRef(item) };
            }
            crate::errors::set_type_error("expected tuple");
            return -1;
        }
    };
    if !item.is_null() {
        unsafe { crate::object::Py_DecRef(item) };
    }
    result
}

#[no_mangle]
pub unsafe extern "C" fn PyTuple_GetItem(tuple: *mut PyObject, pos: PySsizeT) -> *mut PyObject {
    if tuple.is_null() {
        return ptr::null_mut();
    }
    // RFC 0046 (wave 4): a faithful tuple's inline `ob_item` is the source
    // of truth; return the borrowed slot directly (as CPython does) so the
    // pointer numpy stored with `PyTuple_SET_ITEM` round-trips by identity.
    if unsafe { crate::mirror::is_faithful_tuple(tuple) } {
        return match unsafe { crate::mirror::tuple_slot(tuple, pos) } {
            Some(p) => p,
            None => {
                crate::errors::set_index_error("tuple index out of range");
                ptr::null_mut()
            }
        };
    }
    // Use the raw payload so a staged-list-backed tuple still works
    // when read mid-fill.
    let raw = match unsafe { crate::object::raw_payload(tuple) } {
        Some(r) => r,
        None => return ptr::null_mut(),
    };
    let item = match raw {
        Object::Tuple(items) => {
            if pos < 0 || pos >= items.len() as PySsizeT {
                None
            } else {
                Some(items[pos as usize].clone())
            }
        }
        Object::List(rc) => {
            let v = rc.borrow();
            if pos < 0 || pos >= v.len() as PySsizeT {
                None
            } else {
                Some(v[pos as usize].clone())
            }
        }
        _ => None,
    };
    let Some(item) = item else {
        crate::errors::set_index_error("tuple index out of range");
        return ptr::null_mut();
    };
    // CPython's `PyTuple_GetItem` returns a *borrowed* reference. We
    // don't have stable item pointers, so we materialise a fresh
    // box and intern it on the tuple's pointer so its lifetime
    // matches the tuple itself.
    intern_borrowed_at(tuple, pos as isize, item)
}

#[no_mangle]
pub unsafe extern "C" fn PyTuple_Size(tuple: *mut PyObject) -> PySsizeT {
    if tuple.is_null() {
        return -1;
    }
    // RFC 0046 (wave 4): read `ob_size` straight off a faithful tuple so we
    // don't materialise (and incref/decref) every element just to count.
    if unsafe { crate::mirror::is_faithful_tuple(tuple) } {
        let vo = tuple as *const crate::layout::PyVarObject;
        return unsafe { (*vo).ob_size };
    }
    match unsafe { crate::object::clone_object(tuple) } {
        Object::Tuple(items) => items.len() as PySsizeT,
        Object::List(rc) => rc.borrow().len() as PySsizeT,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyTuple_GetSlice(
    tuple: *mut PyObject,
    lo: PySsizeT,
    hi: PySsizeT,
) -> *mut PyObject {
    if tuple.is_null() {
        return ptr::null_mut();
    }
    let bounds = |n: usize| {
        let lo = lo.clamp(0, n as PySsizeT);
        (lo as usize, hi.clamp(lo, n as PySsizeT) as usize)
    };
    if ptr::eq(
        unsafe { (*tuple).ob_type },
        crate::types::PyTuple_Type.as_ptr(),
    ) {
        // (The items are C's own pointers; none of them runs any code.)
        let items = unsafe { crate::bare::pointers(tuple) };
        let (lo, hi) = bounds(items.len());
        let part = &items[lo..hi];
        if part.is_empty() {
            return crate::bare::no_items();
        }
        if part.len() == items.len() {
            unsafe { crate::object::Py_IncRef(tuple) };
            return tuple;
        }
        if part.iter().all(|p| !p.is_null()) {
            let (p, slots) = crate::bare::unfilled(part.len());
            for (i, &item) in part.iter().enumerate() {
                unsafe {
                    crate::object::Py_IncRef(item);
                    *slots.add(i) = item;
                }
            }
            return p;
        }
    }
    let part = |items: &[Object]| {
        let (lo, hi) = bounds(items.len());
        items[lo..hi].to_vec()
    };
    let items = match unsafe { crate::object::clone_object(tuple) } {
        Object::Tuple(items) => part(&items),
        Object::List(rc) => part(&rc.borrow()),
        _ => return ptr::null_mut(),
    };
    crate::object::into_owned(Object::new_tuple(items))
}

#[no_mangle]
pub unsafe extern "C" fn PyTuple_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(unsafe { crate::object::clone_object(o) }, Object::Tuple(_)).into()
}

// ----------------------------------------------------------------
// PyDict.
// ----------------------------------------------------------------

/// The concrete dict payload behind `o`: a plain `dict`, or the native
/// payload of a **dict-subclass instance** (RFC 0047, wave 5). CPython's
/// concrete `PyDict_*` API operates on subclasses too (the instance *is*
/// a `PyDictObject`), and pandas' ujson iterates dict subclasses through
/// `PyDict_Next` — without the unwrap they serialized as `{}`.
pub(crate) fn as_dict_rc(o: &Object) -> Option<Rc<RefCell<DictData>>> {
    match o {
        Object::Dict(rc) => Some(rc.clone()),
        Object::Instance(inst) => match inst.native.get() {
            Some(Object::Dict(rc)) => Some(rc.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// [`as_dict_rc`] of the object behind `d`, which for a dict's own mirror
/// is in its prefix.
///
/// # Safety
/// `d` must be live.
unsafe fn dict_of(d: *mut PyObject) -> Option<Rc<RefCell<DictData>>> {
    if std::ptr::eq(unsafe { (*d).ob_type }, crate::types::PyDict_Type.as_ptr())
        && crate::object::is_weavepy_owned(d)
    {
        if let Object::Dict(rc) = unsafe { &(*crate::mirror::prefix_of(d)).obj } {
            return Some(rc.clone());
        }
    }
    as_dict_rc(&unsafe { crate::object::clone_object(d) })
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_New() -> *mut PyObject {
    let new = Object::new_dict();
    if crate::mirror::watch_enabled() {
        return crate::object::into_owned(new);
    }
    crate::dicts::mint(new)
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_SetItem(
    d: *mut PyObject,
    k: *mut PyObject,
    v: *mut PyObject,
) -> c_int {
    if d.is_null() || k.is_null() || v.is_null() {
        return -1;
    }
    if let (Some(dict), Some(key)) =
        unsafe { (crate::peek::dict_value(d), crate::peek::value_of(k)) }
    {
        let key = &*key;
        if crate::peek::plain_key(key) {
            let val = unsafe { Arg::new(v) }.take();
            let Some(at) = dict_store(dict, key, val.clone()) else {
                return -1;
            };
            let n = dict.borrow().len() as PySsizeT;
            unsafe { (*d.cast::<crate::layout::PyDictObject>()).ma_used = n };
            dict_pin_value(d, at, key, v, val);
            return 0;
        }
    }
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        crate::errors::set_type_error("expected dict");
        return -1;
    };
    let key = unsafe { Arg::new(k) };
    let val = unsafe { Arg::new(v) }.take();
    if crate::mirror::listsync_trace_enabled() {
        if let Object::List(lrc) = &val {
            eprintln!(
                "[LISTSYNC] PyDict_SetItem dict={:p} key={} rc=0x{:x} len={}",
                d,
                key.repr(),
                weavepy_vm::sync::Rc::as_ptr(lrc) as usize,
                lrc.borrow().len()
            );
        }
    }
    engine_dict_trace("SET", d, &key, true, v);
    let Some(at) = (unsafe { dict_store_key(&dict, k, &key, val.clone()) }) else {
        return -1;
    };
    unsafe { dict.publish_len(d) };
    dict_pin_value(d, at, &dict_own_key(&dict, at, key), v, val);
    0
}

/// [`dict_store`] under the key `k`, whose value is `key`.
///
/// # Safety
/// `k` must be live.
#[inline]
unsafe fn dict_store_key(
    dict: &RefCell<DictData>,
    k: *mut PyObject,
    key: &Object,
    value: Object,
) -> Option<usize> {
    if unsafe { crate::peek::value_of(k) }.is_some() {
        return dict_store(dict, key, value);
    }
    let (at, old) = if let Some(hash) = unsafe { crate::ckeys::hash_for(k, "dict key") } {
        let hash = hash.ok()?;
        let at = unsafe { crate::ckeys::place(dict, k, hash) }?;
        weavepy_vm::keyed::note_hash(key, hash);
        weavepy_vm::keyed::dict_store_at(dict, key, value, hash, at)
    } else {
        match weavepy_vm::keyed::dict_store_quiet(dict, key, value) {
            Ok(done) => done,
            Err(value) => return dict_store(dict, key, value),
        }
    };
    drop(old);
    Some(at)
}

/// `dict[key] = value`, giving the entry's place: `None`, with the error
/// set, if the key can't be hashed or compared.
#[inline]
fn dict_store(dict: &RefCell<DictData>, key: &Object, value: Object) -> Option<usize> {
    let (at, old) = keyed(key, || weavepy_vm::keyed::dict_store(dict, key, value))?;
    // (The old value goes when the dictionary is no longer borrowed: that
    // may run a finalizer.)
    drop(old);
    Some(at)
}

/// The key that names the entry `at` of `dict`, which was stored under `key`.
#[inline]
fn dict_own_key(dict: &RefCell<DictData>, at: usize, key: Arg) -> Arg {
    if names_itself(&key) {
        return key;
    }
    match dict.borrow().get_index(at) {
        Some((own, _)) => Arg::own(own.0.clone()),
        None => key,
    }
}

/// [`dict_retain_value`] of the entry `at`. An immortal box needs no keeping,
/// nor does an object that the dictionary itself has, but a box that stood
/// there before it has to go.
#[inline]
fn dict_pin_value(
    dict: *mut PyObject,
    at: usize,
    key: &Object,
    value: *mut PyObject,
    value_obj: Object,
) {
    use crate::dictbox::{forget_value, keep, Side};
    let lasts = crate::object::is_immortal_refcnt(unsafe { (*value).ob_refcnt });
    if lasts || crate::direct::same(value, &value_obj) {
        forget_value(dict, at, key);
        return;
    }
    let id = LentKeyId::of(key);
    keep(dict, at, id.id(), Side::Value, value, value_obj);
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_SetItemString(
    d: *mut PyObject,
    k: *const c_char,
    v: *mut PyObject,
) -> c_int {
    if d.is_null() || k.is_null() || v.is_null() {
        return -1;
    }
    let Some(dict) = (unsafe { dict_or_module(d) }) else {
        return -1;
    };
    let key = unsafe { text_key(k) };
    let val = unsafe { Arg::new(v) }.take();
    let Some(at) = dict_store(&dict, &key, val.clone()) else {
        return -1;
    };
    unsafe { dict.publish_len(d) };
    dict_pin_value(d, at, &key, v, val);
    0
}

/// The dictionary behind `d`, or a module's: `PyDict_SetItemString` on a
/// module's is a common idiom.
///
/// # Safety
/// `d` must be live, and outlive the result.
unsafe fn dict_or_module<'a>(d: *mut PyObject) -> Option<DictArg<'a>> {
    if let Some(dict) = unsafe { DictArg::new(d) } {
        return Some(dict);
    }
    match unsafe { crate::object::clone_object(d) } {
        Object::Module(m) => Some(DictArg::Own(m.dict.clone())),
        _ => None,
    }
}

/// The key a C string names.
///
/// # Safety
/// `k` must point at a NUL-terminated string.
unsafe fn text_key(k: *const c_char) -> Object {
    Object::from_str(unsafe { CStr::from_ptr(k) }.to_string_lossy())
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_GetItem(d: *mut PyObject, k: *mut PyObject) -> *mut PyObject {
    // (No error comes of it, whatever goes wrong; one that is set stays.)
    let plain = unsafe { crate::peek::value_of(k) }.is_some_and(|k| crate::peek::plain_key(&k));
    if plain {
        return unsafe { dict_item(d, k) }.unwrap_or(ptr::null_mut());
    }
    let slot = crate::pystate::current_exception_slot();
    let saved = std::mem::replace(unsafe { &mut *slot }, ptr::null_mut());
    let found = unsafe { dict_item(d, k) }.unwrap_or(ptr::null_mut());
    crate::errors::clear_thread_local();
    unsafe { *crate::pystate::current_exception_slot() = saved };
    found
}

/// The value of `k` in the dictionary `d`, as a borrowed reference: null
/// without an error if it has no such key, and `None` with one.
///
/// # Safety
/// `d` and `k` must be null or live.
#[inline]
pub(crate) unsafe fn dict_item(d: *mut PyObject, k: *mut PyObject) -> Option<*mut PyObject> {
    unsafe { dict_item_as::<false>(d, k) }
}

/// [`dict_item`], but for a value found that isn't a borrowed reference if
/// `OWNED`: the dictionary keeps no box then for a number or a text. (For
/// anything else it does: C may know an object that is in the dictionary by
/// its address, as pydantic does in walking a schema, and no other object can
/// have that as long as this one is there.)
///
/// # Safety
/// `d` and `k` must be null or live.
#[inline]
pub(crate) unsafe fn dict_item_as<const OWNED: bool>(
    d: *mut PyObject,
    k: *mut PyObject,
) -> Option<*mut PyObject> {
    if d.is_null() || k.is_null() {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return None;
    }
    // A string or an integer, by far the most common keys.
    if let Some(key) = unsafe { crate::peek::value_of(k) } {
        let key = &*key;
        if crate::peek::plain_key(key) {
            if let Some(dict) = unsafe { crate::peek::dict_value(d) } {
                let found = in_dict::<OWNED>(d, dict, key).ok()?;
                return Some(handed_out::<OWNED>(d, key, found));
            }
        }
    }
    if let Some(p) = unsafe { crate::dictbox::known_by_type(d, k) } {
        if OWNED && !p.is_null() {
            unsafe { crate::object::Py_IncRef(p) };
        }
        return Some(p);
    }
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return None;
    };
    if let Some(at) = unsafe { c_key_place(&dict, k) } {
        // (NumPy asks for the same classes again and again.)
        let note = |found| {
            if unsafe { crate::peek::class_of(k) }.is_some() {
                unsafe { crate::dictbox::note_by_type(d, k, found) };
            }
        };
        let Some(at) = at? else {
            note(ptr::null_mut());
            return Some(ptr::null_mut());
        };
        let (own, value) = {
            let table = dict.borrow();
            let (own, value) = table.get_index(at)?;
            (own.0.clone(), value.clone())
        };
        let p = match boxed_value(d, at, &own, &value) {
            Some(p) => {
                note(p);
                p
            }
            None if OWNED && crate::dictbox::is_plain(&value) => {
                return Some(crate::object::into_owned(value));
            }
            None => dict_new_value(d, at, &own, value),
        };
        if OWNED {
            unsafe { crate::object::Py_IncRef(p) };
        }
        return Some(p);
    }
    let key = unsafe { Arg::new(k) };
    let found = in_dict::<OWNED>(d, &dict, &key).ok()?;
    Some(handed_out::<OWNED>(d, &key, found))
}

/// What C gets for `found`, which `d` holds under `key`.
#[inline]
fn handed_out<const OWNED: bool>(d: *mut PyObject, key: &Object, found: InDict) -> *mut PyObject {
    let p = match found {
        InDict::Missing => ptr::null_mut(),
        InDict::Owned(p) => p,
        InDict::Boxed(p) if OWNED => {
            unsafe { crate::object::Py_IncRef(p) };
            p
        }
        InDict::Boxed(p) => p,
        InDict::Value(_, _, value) if OWNED && crate::dictbox::is_plain(&value) => {
            crate::object::into_owned(value)
        }
        InDict::Value(at, own, value) => {
            let p = dict_new_value(d, at, own.as_ref().unwrap_or(key), value);
            if OWNED {
                unsafe { crate::object::Py_IncRef(p) };
            }
            p
        }
    };
    engine_dict_trace("GET", d, key, !p.is_null(), p);
    p
}

/// Where the key `k`, which C hashes, is in the dictionary (see [`ckeys`]):
/// `Some(None)` with the error set for one, and `None` for another key.
///
/// [`ckeys`]: crate::ckeys
///
/// # Safety
/// `k` must be live.
#[inline]
unsafe fn c_key_place(dict: &RefCell<DictData>, k: *mut PyObject) -> Option<Option<Option<usize>>> {
    if unsafe { crate::peek::value_of(k) }.is_some() {
        return None;
    }
    let hash = unsafe { crate::ckeys::hash_for(k, "dict key") }?;
    Some(match hash {
        Ok(hash) => unsafe { crate::ckeys::place(dict, k, hash) },
        Err(()) => None,
    })
}

/// What a dictionary holds under a key.
enum InDict {
    Missing,
    /// A box that lasts, or that is kept with the dictionary: borrowed.
    Boxed(*mut PyObject),
    /// The struct of an instance that has it for life: a new reference.
    Owned(*mut PyObject),
    /// The entry's place, its key if that isn't the one looked for, and the
    /// value, for which there's no box yet.
    Value(usize, Option<Object>, Object),
}

/// What `dict`, the dictionary behind `d`, holds under `key`: `Err` with the
/// error set. (No other answer is `Owned` unless `OWNED`.)
#[inline]
fn in_dict<const OWNED: bool>(
    d: *mut PyObject,
    dict: &RefCell<DictData>,
    key: &Object,
) -> Result<InDict, ()> {
    let (at, own, value) = {
        let table = dict.borrow();
        let found = match key {
            // A class (`dtype_of[type(x)]`): no other key is equal to it.
            Object::Type(t) if weavepy_vm::object::type_hash_is_identity(t) => {
                table.find_type_native(t)
            }
            _ if names_itself(key) => table.find_object_hashing(key).map(|(_, at)| at),
            _ => None,
        };
        match found {
            Some(Ok(at)) => {
                // SAFETY: an entry the lookup gave, of a table still borrowed.
                let value = unsafe { table.value_at_unchecked(at) };
                if let Some(p) = crate::mirror::standing_box(value) {
                    return Ok(InDict::Boxed(p));
                }
                if OWNED {
                    if let Some(p) = crate::object::out_for_life(value) {
                        return Ok(InDict::Owned(p));
                    }
                }
                if !matches!(value, Object::List(_)) {
                    if let Some(p) = crate::dictbox::lent(d, at, key, value) {
                        return Ok(InDict::Boxed(p));
                    }
                    return Ok(InDict::Value(at, None, value.clone()));
                }
                (at, None, value.clone())
            }
            Some(Err(_)) => return Ok(InDict::Missing),
            None => {
                drop(table);
                // (The dict's own key names the entry.)
                match crate::peek::dict_find_slow(dict, key)? {
                    Some((at, own, value)) => (at, Some(own), value),
                    None => return Ok(InDict::Missing),
                }
            }
        }
    };
    Ok(
        match boxed_value(d, at, own.as_ref().unwrap_or(key), &value) {
            Some(p) => InDict::Boxed(p),
            None => InDict::Value(at, own, value),
        },
    )
}

/// The box that lasts, or that is kept, for `value`, the entry `at`'s.
fn boxed_value(
    dict: *mut PyObject,
    at: usize,
    key: &Object,
    value: &Object,
) -> Option<*mut PyObject> {
    if let Some(p) = crate::mirror::standing_box(value) {
        return Some(p);
    }
    let p = crate::dictbox::lent(dict, at, key, value)?;
    Some(match value {
        Object::List(_) => reuse_box(p),
        _ => p,
    })
}

/// Return a *borrowed* (non-incref'd) box for a dict value: the canonical
/// box a C setter stored if one exists, otherwise a freshly minted box
/// kept with the dict so it lives as long (the borrowed-reference
/// contract). RFC 0046, wave 4.
fn dict_borrowed_box(dict: *mut PyObject, at: usize, key: &Object, value: Object) -> *mut PyObject {
    match boxed_value(dict, at, key, &value) {
        Some(p) => p,
        None => dict_new_value(dict, at, key, value),
    }
}

/// A box for `value`, the entry `at`'s, which is kept with the dictionary.
fn dict_new_value(dict: *mut PyObject, at: usize, key: &Object, value: Object) -> *mut PyObject {
    dict_new_box(dict, at, key, crate::dictbox::Side::Value, value)
}

/// The pinned box `p`, which still represents the value its slot holds.
///
/// CPython's `PyDict_GetItem*` return a borrowed reference to the live value,
/// so once a slot is rebound (e.g. a test monkeypatches a compiled module's
/// global: the VM writes straight into `module.dict`, bypassing the C setter
/// that seeded this cache) the old box is stale and must not be returned:
/// Cython would otherwise keep reading the pre-patch value through
/// `__Pyx_GetModuleGlobalName` → `_PyDict_GetItem_KnownHash`. (The table
/// answers only while the values are the same.)
///
/// A faithful-list box can be *stale*: several boxes share one native `Rc`,
/// and an append routed through a sibling box only rewrote that sibling's
/// `ob_item` (plus the shared `Rc`), and the VM-to-C flush that would repair
/// this one only runs at a VM-to-C boundary, not within a single C call. A
/// stock reader then consumes the short buffer through the `PyList_GET_ITEM`
/// macro (pandas' `IndexEngine.get_indexer_non_unique` dropped the trailing
/// duplicate positions). Re-publish from the shared `Rc` before handing the
/// box back; the fingerprint gate makes the unmutated case cheap.
pub(crate) fn reuse_box(p: *mut PyObject) -> *mut PyObject {
    unsafe {
        crate::mirror::wake_list(p);
        if !crate::mirror::list_is_current(p) {
            crate::mirror::sync_list_ob_item(p);
        }
    }
    p
}

/// Mint a box for `value`, one side of the entry `at`, and keep it for the
/// dict's lifetime.
fn dict_new_box(
    dict: *mut PyObject,
    at: usize,
    key: &Object,
    side: crate::dictbox::Side,
    value: Object,
) -> *mut PyObject {
    let of = value.clone();
    let p = crate::object::into_owned(value);
    if p.is_null() {
        return p;
    }
    let id = LentKeyId::of(key);
    // (The table takes a reference of its own.)
    crate::dictbox::keep(dict, at, id.id(), side, p, of);
    unsafe { crate::object::Py_DecRef(p) };
    p
}

/// `_PyDict_GetItem_KnownHash(dict, key, hash)` — a private dict lookup
/// that accepts a precomputed `key` hash to skip rehashing. WeavePy's dict
/// hashes the key internally, so the supplied hash is advisory; we delegate
/// to [`PyDict_GetItem`] (same borrowed-reference, error-suppressing
/// contract). Cython's `__Pyx_PyDict_GetItem` fast path links this.
#[no_mangle]
pub unsafe extern "C" fn _PyDict_GetItem_KnownHash(
    d: *mut PyObject,
    k: *mut PyObject,
    _hash: PyHashT,
) -> *mut PyObject {
    unsafe { PyDict_GetItem(d, k) }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_GetItemString(d: *mut PyObject, k: *const c_char) -> *mut PyObject {
    if d.is_null() || k.is_null() {
        return ptr::null_mut();
    }
    let Some(dict) = (unsafe { dict_or_module(d) }) else {
        return ptr::null_mut();
    };
    let key = unsafe { text_key(k) };
    match in_dict::<false>(d, &dict, &key) {
        Ok(InDict::Boxed(p)) => p,
        Ok(InDict::Value(at, own, value)) => {
            dict_new_value(d, at, own.as_ref().unwrap_or(&key), value)
        }
        // (No answer is `Owned` to who asks for a borrowed reference.)
        Ok(InDict::Missing | InDict::Owned(_)) | Err(()) => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_DelItem(d: *mut PyObject, k: *mut PyObject) -> c_int {
    if d.is_null() || k.is_null() {
        return -1;
    }
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    };
    let key = unsafe { Arg::new(k) };
    match unsafe { dict_delete(d, &dict, &key) } {
        Some(true) => 0,
        Some(false) => {
            crate::errors::set_key_error(key.take());
            -1
        }
        None => -1,
    }
}

/// `del dict[key]`, whether there was such a key: `None`, with the error
/// set, if it can't be hashed or compared.
///
/// # Safety
/// `d` must be live, and the object `dict` came from.
unsafe fn dict_delete(d: *mut PyObject, dict: &RefCell<DictData>, key: &Object) -> Option<bool> {
    let gone = keyed(key, || weavepy_vm::keyed::dict_take(dict, key))?;
    let Some((at, own, value)) = gone else {
        return Some(false);
    };
    crate::dictbox::forget_value(d, at, &own.0);
    unsafe { crate::mirror::sync_dict_ma_used(d) };
    drop((own, value));
    Some(true)
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_DelItemString(d: *mut PyObject, k: *const c_char) -> c_int {
    if d.is_null() || k.is_null() {
        return -1;
    }
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    };
    let key = unsafe { text_key(k) };
    match unsafe { dict_delete(d, &dict, &key) } {
        Some(true) => 0,
        Some(false) => {
            crate::errors::set_key_error(key);
            -1
        }
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Contains(d: *mut PyObject, k: *mut PyObject) -> c_int {
    if d.is_null() || k.is_null() {
        return -1;
    }
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    };
    if let Some(at) = unsafe { c_key_place(&dict, k) } {
        return at.map_or(-1, |at| c_int::from(at.is_some()));
    }
    let key = unsafe { Arg::new(k) };
    if let Some((_, found)) = dict.borrow().find_object_hashing(&key) {
        return c_int::from(found.is_ok());
    }
    match dict_find(&dict, &key) {
        Ok(found) => c_int::from(found.is_some()),
        Err(()) => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Size(d: *mut PyObject) -> PySsizeT {
    if d.is_null() {
        return -1;
    }
    match unsafe { DictArg::new(d) } {
        Some(dict) => dict.borrow().len() as PySsizeT,
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Next(
    d: *mut PyObject,
    ppos: *mut PySsizeT,
    pkey: *mut *mut PyObject,
    pvalue: *mut *mut PyObject,
) -> c_int {
    if d.is_null() || ppos.is_null() {
        return 0;
    }
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        return 0;
    };
    // (A negative position is past any end.)
    let pos = unsafe { *ppos } as usize;
    // The boxes are borrowed references that the dict keeps alive: the
    // caller may `Py_INCREF` them (as Cython's
    // `__Pyx_PyVectorcall_FastCallDict_kw` does for the `size=` kwarg), so
    // each is made once and kept with the dict.
    let (key, value) = {
        let data = dict.borrow();
        let Some((key, value)) = data.get_index(pos) else {
            return 0;
        };
        let (mut k, mut v) = (
            crate::mirror::standing_box(&key.0),
            crate::mirror::standing_box(value),
        );
        if k.is_none() || v.is_none() {
            let (own_k, own_v) = crate::dictbox::lent_both(d, pos, &key.0, value);
            k = k.or(own_k);
            v = v.or(own_v.filter(|_| !matches!(value, Object::List(_))));
        }
        if let (Some(k), Some(v)) = (k, v) {
            unsafe {
                *ppos = pos as PySsizeT + 1;
                if !pkey.is_null() {
                    *pkey = k;
                }
                if !pvalue.is_null() {
                    *pvalue = v;
                }
            }
            return 1;
        }
        (key.0.clone(), value.clone())
    };
    // (Past the borrow: making a box can come back to the dict.)
    unsafe { *ppos = pos as PySsizeT + 1 };
    if !pvalue.is_null() {
        unsafe { *pvalue = dict_borrowed_box(d, pos, &key, value) };
    }
    if !pkey.is_null() {
        let k = crate::mirror::standing_box(&key)
            .or_else(|| crate::dictbox::lent_both(d, pos, &key, &Object::None).0)
            .unwrap_or_else(|| dict_new_box(d, pos, &key, crate::dictbox::Side::Key, key.clone()));
        unsafe { *pkey = k };
    }
    1
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Keys(d: *mut PyObject) -> *mut PyObject {
    if d.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object(d) } {
        Object::Dict(rc) => {
            let keys: Vec<Object> = rc.borrow().keys().map(|k| k.0.clone()).collect();
            crate::bare::list_of(keys)
        }
        _ => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Values(d: *mut PyObject) -> *mut PyObject {
    if d.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object(d) } {
        Object::Dict(rc) => {
            // RFC 0046 (wave 4): hand back *new references to the dict's
            // canonical value boxes* (the very pointers `PyDict_GetItem`
            // returns, kept in its table for the dict's lifetime) —
            // never freshly-minted throwaway boxes. CPython's `PyDict_Values`
            // returns new refs to the same objects the dict still owns, and
            // numpy's `resolve_implementation_info` leans on that: it borrows
            // an element of `PyDict_Values(ufunc->_loops)` into `*out_info`,
            // then `Py_DECREF`s the values list. A throwaway box owned solely
            // by that list is freed by the decref and the borrowed pointer
            // dangles — a use-after-free that surfaces as a NULL `ob_type`
            // read deep in ufunc dispatch (`promote_and_get_info_and_ufuncimpl`).
            // The cache keeps each box alive until the dict itself is freed.
            let pairs: Vec<(Object, Object)> = rc
                .borrow()
                .iter()
                .map(|(k, v)| (k.0.clone(), v.clone()))
                .collect();
            let boxes: Vec<*mut PyObject> = pairs
                .into_iter()
                .enumerate()
                .map(|(at, (k, v))| {
                    let b = dict_borrowed_box(d, at, &k, v);
                    unsafe { crate::object::Py_IncRef(b) };
                    b
                })
                .collect();
            unsafe { list_owning_boxes(boxes) }
        }
        _ => ptr::null_mut(),
    }
}

/// Build a faithful list that *owns* the supplied boxes outright: each box
/// is written straight into the list's `ob_item` buffer — the buffer a
/// stock `PyList_GET_ITEM` / `PySequence_Fast_GET_ITEM` reads and that
/// WeavePy's `read_list` treats as authoritative — so the elements keep
/// their exact pointer identity (no per-crossing rebox). One reference per
/// box is consumed; `free_mirror` releases them when the list dies.
///
/// # Safety
/// Each pointer in `boxes` must be a live owned reference the caller hands
/// over.
unsafe fn list_owning_boxes(boxes: Vec<*mut PyObject>) -> *mut PyObject {
    let n = boxes.len();
    let list = unsafe { PyList_New(n as PySsizeT) };
    let ok = !list.is_null() && unsafe { crate::mirror::is_faithful_list(list) };
    let base = if ok {
        let lo = list as *mut crate::layout::PyListObject;
        unsafe { (*lo).ob_item }
    } else {
        ptr::null_mut()
    };
    if base.is_null() {
        for b in boxes {
            if !b.is_null() {
                unsafe { crate::object::Py_DecRef(b) };
            }
        }
        return list;
    }
    for (i, b) in boxes.into_iter().enumerate() {
        // The slot currently holds an immortal `None` placeholder from
        // `PyList_New` (no decref needed — `None` is immortal); overwrite it
        // so the buffer owns exactly the boxes handed in.
        unsafe { *base.add(i) = b };
    }
    list
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Items(d: *mut PyObject) -> *mut PyObject {
    if d.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object(d) } {
        Object::Dict(rc) => {
            let items: Vec<Object> = rc
                .borrow()
                .iter()
                .map(|(k, v)| Object::new_tuple(vec![k.0.clone(), v.clone()]))
                .collect();
            crate::bare::list_of(items)
        }
        _ => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Copy(d: *mut PyObject) -> *mut PyObject {
    if d.is_null() {
        return ptr::null_mut();
    }
    match unsafe { dict_of(d) } {
        Some(rc) => {
            let new_d: DictData = rc.borrow().clone();
            crate::object::into_owned(weavepy_vm::gc_trace::built(Object::Dict(Rc::new(
                RefCell::new(new_d),
            ))))
        }
        None => {
            crate::errors::set_type_error("expected dict");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Update(d: *mut PyObject, other: *mut PyObject) -> c_int {
    unsafe { PyDict_Merge(d, other, 1) }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Merge(
    a: *mut PyObject,
    b: *mut PyObject,
    override_: c_int,
) -> c_int {
    if a.is_null() || b.is_null() {
        // CPython's `dict_merge` raises through `PyErr_BadInternalCall`;
        // a bare -1 here left torch's `throw python_error()` with nothing
        // to restore ("returned NULL without setting an exception").
        crate::errors::set_runtime_error("PyDict_Merge: NULL argument");
        return -1;
    }
    let dst = match unsafe { dict_of(a) } {
        Some(rc) => rc,
        None => {
            crate::errors::set_type_error("expected dict");
            return -1;
        }
    };
    let src_dict = match unsafe { dict_of(b) } {
        Some(rc) => rc,
        None => {
            crate::errors::set_type_error("expected dict");
            return -1;
        }
    };
    let src_snapshot = src_dict.borrow().clone();
    {
        let mut dst_borrow = dst.borrow_mut();
        for (k, v) in src_snapshot {
            if override_ != 0 || !dst_borrow.contains_key(&k) {
                dst_borrow.insert(k, v);
            }
        }
    }
    unsafe { crate::mirror::sync_dict_ma_used(a) };
    0
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Clear(d: *mut PyObject) {
    if d.is_null() {
        return;
    }
    if let Some(rc) = unsafe { dict_of(d) } {
        // (What was in it goes when it is no longer borrowed.)
        let old = std::mem::take(&mut **rc.borrow_mut());
        unsafe { crate::mirror::sync_dict_ma_used(d) };
        drop(old);
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyDict_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(unsafe { crate::object::clone_object(o) }, Object::Dict(_)).into()
}

// ----------------------------------------------------------------
// PySet / PyFrozenSet.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PySet_New(iterable: *mut PyObject) -> *mut PyObject {
    crate::interp::release_held();
    let mut data = SetData::default();
    if !iterable.is_null() {
        let Some(filled) = seed_set(data, iterable) else {
            return ptr::null_mut();
        };
        data = filled;
    }
    crate::object::into_owned(weavepy_vm::gc_trace::built(Object::Set(Rc::new(
        RefCell::new(data),
    ))))
}

#[no_mangle]
pub unsafe extern "C" fn PyFrozenSet_New(iterable: *mut PyObject) -> *mut PyObject {
    let mut data = SetData::default();
    if !iterable.is_null() {
        // (A new one of a frozenset's items too: C may yet add to it.)
        let Some(filled) = seed_set(data, iterable) else {
            return ptr::null_mut();
        };
        data = filled;
    }
    crate::object::into_owned(Object::FrozenSet(Rc::new(
        weavepy_vm::object::FrozenSetObj::new(data),
    )))
}

/// Fill `data` with the items of `iterable`: `None` with the error set.
fn seed_set(data: SetData, iterable: *mut PyObject) -> Option<SetData> {
    let data = RefCell::new(data);
    // (Added by the pointers, for what C hashes; see `ckeys`.)
    let add = |item: *mut PyObject| {
        let done = unsafe { crate::ckeys::add(&data, item) };
        unsafe { crate::object::Py_DecRef(item) };
        done.map(|_| ())
    };
    if let Some(items) = unsafe { crate::seqs::Seq::of(iterable) } {
        // (Comparing two items may change the list.)
        let mut i = 0;
        while i < unsafe { items.len() } {
            add(unsafe { items.at(i) })?;
            i += 1;
        }
        return Some(data.into_inner());
    }
    match &*unsafe { Arg::new(iterable) } {
        // (A set's items are known to differ.)
        Object::Set(rc) => return Some(rc.borrow().clone()),
        Object::FrozenSet(fs) => return Some(SetData::clone(fs)),
        _ => {}
    }
    // Any other iterable (a dict's keys, a string, a generator, an
    // extension's own) by the iteration protocol, as CPython's
    // `set_update_internal` has it.
    let it = unsafe { crate::abstract_::PyObject_GetIter(iterable) };
    if it.is_null() {
        return None;
    }
    let done = loop {
        let item = unsafe { crate::abstract_::PyIter_Next(it) };
        if item.is_null() {
            break crate::errors::pending().is_none().then_some(());
        }
        if add(item).is_none() {
            break None;
        }
    };
    unsafe { crate::object::Py_DecRef(it) };
    done?;
    Some(data.into_inner())
}

/// The concrete set payload behind `o`: a plain `set`, or the native
/// payload of a **set-subclass instance**. CPython's concrete `PySet_*`
/// API operates on subclasses too (the instance *is* a `PySetObject`) —
/// sqlalchemy's Cython `OrderedSet(set)` calls `PySet_Add(self, …)`.
fn as_set_rc(o: &Object) -> Option<Rc<RefCell<SetData>>> {
    match o {
        Object::Set(rc) => Some(rc.clone()),
        Object::Instance(inst) => match inst.native.get() {
            Some(Object::Set(rc)) => Some(rc.clone()),
            _ => None,
        },
        _ => None,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PySet_Add(s: *mut PyObject, item: *mut PyObject) -> c_int {
    if s.is_null() || item.is_null() {
        return -1;
    }
    if let Some(rc) = unsafe { crate::peek::set_value(s) } {
        match unsafe { crate::ckeys::add(rc, item) } {
            None => return -1,
            Some(true) => {
                let n = rc.borrow().len() as PySsizeT;
                let so = s.cast::<crate::layout::PySetObject>();
                unsafe { ((*so).fill, (*so).used) = (n, n) };
            }
            Some(false) => {}
        }
        return 0;
    }
    let set = unsafe { Arg::new(s) };
    let add = |rc: &RefCell<SetData>| {
        match unsafe { crate::ckeys::add(rc, item) } {
            None => return -1,
            Some(true) => unsafe { crate::mirror::sync_set_used(s) },
            Some(false) => {}
        }
        0
    };
    match &*set {
        Object::Set(rc) => add(rc),
        // CPython's `PySet_Add` explicitly accepts a *frozenset* too: the
        // documented "fill it before it's exposed" idiom. mypyc's
        // `CPyStatics_Initialize` builds every frozenset literal with
        // `PyFrozenSet_New(NULL)` + `PySet_Add` (RFC 0055 WS5). The
        // payload is immutable, so rewrite the box with an extended copy.
        Object::FrozenSet(fs) => {
            match frozen_has(fs, item) {
                Some(false) => {}
                Some(true) => return 0,
                None => return -1,
            }
            // (One that others have stays as it is. All that are empty share
            // the VM's.)
            let others = !fs.is_empty() && Rc::strong_count(fs) > 1;
            if others || unsafe { (*s).ob_refcnt } != 1 {
                unsafe { crate::errors::PyErr_BadInternalCall() };
                return -1;
            }
            drop(set);
            let key = unsafe { Arg::new(item) }.take();
            unsafe { add_to_frozenset(s, DictKey(key)) }
        }
        other => {
            if let Some(rc) = as_set_rc(other) {
                return add(&rc);
            }
            crate::errors::set_type_error(format!(
                "PySet_Add: expected set, got {}",
                other.type_name()
            ));
            -1
        }
    }
}

/// Whether `item` is in a frozenset's data: `None` with an error set.
fn frozen_has(fs: &SetData, item: *mut PyObject) -> Option<bool> {
    unsafe { crate::ckeys::has(fs, item, |key| weavepy_vm::keyed::frozen_has(fs, key)) }
}

/// [`PySet_Add`] on the frozenset `s`.
///
/// # Safety
/// `s` must be live.
unsafe fn add_to_frozenset(s: *mut PyObject, key: DictKey) -> c_int {
    // One that no one else has is added to where it is.
    if crate::object::is_weavepy_owned(s) {
        if let Object::FrozenSet(rc) = unsafe { &mut (*crate::mirror::prefix_of(s)).obj } {
            if let Some(own) = Rc::get_mut(rc) {
                own.insert(key);
                unsafe { crate::mirror::sync_set_used(s) };
                return 0;
            }
        }
    }
    let Object::FrozenSet(fs) = (unsafe { crate::object::clone_object(s) }) else {
        return -1;
    };
    let mut data: SetData = SetData::clone(&fs);
    data.insert(key);
    unsafe {
        crate::object::set_payload(
            s,
            Object::FrozenSet(Rc::new(weavepy_vm::object::FrozenSetObj::new(data))),
        );
        crate::mirror::sync_set_used(s);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn PySet_Contains(s: *mut PyObject, item: *mut PyObject) -> c_int {
    if s.is_null() || item.is_null() {
        return -1;
    }
    let has = |rc: &RefCell<SetData>| {
        unsafe { crate::ckeys::has(rc, item, |key| weavepy_vm::keyed::set_has(rc, key)) }
            .map_or(-1, c_int::from)
    };
    if let Some(rc) = unsafe { crate::peek::set_value(s) } {
        return has(rc);
    }
    let set = unsafe { Arg::new(s) };
    match &*set {
        Object::Set(rc) => has(rc),
        Object::FrozenSet(fs) => frozen_has(fs, item).map_or(-1, c_int::from),
        other => match as_set_rc(other) {
            Some(rc) => has(&rc),
            None => {
                unsafe { crate::errors::PyErr_BadInternalCall() };
                -1
            }
        },
    }
}

/// Returns 1 when the item was found and removed, 0 when it was not
/// present, -1 on error — CPython's exact contract. Cython's
/// `set.remove` codegen raises `KeyError` on a 0 return (RFC 0072 WS3:
/// the old unconditional 0 made uvloop's `TimerHandle.cancel` —
/// `self._timers.remove(self)` on a `cdef set` — raise for every timer
/// it successfully removed).
#[no_mangle]
pub unsafe extern "C" fn PySet_Discard(s: *mut PyObject, item: *mut PyObject) -> c_int {
    if s.is_null() || item.is_null() {
        return -1;
    }
    let Some(rc) = as_set_rc(&*unsafe { Arg::new(s) }) else {
        crate::errors::set_type_error("PySet_Discard: expected set");
        return -1;
    };
    if unsafe { crate::peek::value_of(item) }.is_none() {
        if let Some(hash) = unsafe { crate::ckeys::hash_for(item, "set element") } {
            let Ok(hash) = hash else { return -1 };
            let at = match unsafe { crate::ckeys::place(&*rc, item, hash) } {
                Some(Some(at)) => at,
                Some(None) => return 0,
                None => return -1,
            };
            let gone = rc.borrow_mut().swap_remove_index(at);
            unsafe { crate::mirror::sync_set_used(s) };
            return c_int::from(gone.is_some());
        }
    }
    let key = unsafe { Arg::new(item) };
    let removed = keyed(&key, || weavepy_vm::keyed::set_take(&rc, &key));
    unsafe { crate::mirror::sync_set_used(s) };
    removed.map_or(-1, |gone| c_int::from(gone.is_some()))
}

#[no_mangle]
pub unsafe extern "C" fn PySet_Size(s: *mut PyObject) -> PySsizeT {
    if s.is_null() {
        return -1;
    }
    match &*unsafe { Arg::new(s) } {
        Object::Set(rc) => rc.borrow().len() as PySsizeT,
        Object::FrozenSet(fs) => fs.len() as PySsizeT,
        other => as_set_rc(other).map_or(-1, |rc| rc.borrow().len() as PySsizeT),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PySet_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(unsafe { crate::object::clone_object(o) }, Object::Set(_)).into()
}

#[no_mangle]
pub unsafe extern "C" fn PyFrozenSet_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(
        unsafe { crate::object::clone_object(o) },
        Object::FrozenSet(_)
    )
    .into()
}

/// `PyTuple_Pack(n, …)` — variadic helper supplied by the C shim.
/// We expose a non-variadic Rust core that the shim invokes with
/// the args already collected into a slice.
#[no_mangle]
pub unsafe extern "C" fn _WeavePy_TuplePackFromArray(
    n: PySsizeT,
    items: *const *mut PyObject,
) -> *mut PyObject {
    if n < 0 {
        return ptr::null_mut();
    }
    if n > 0 {
        let (p, slots) = crate::bare::unfilled(n as usize);
        for i in 0..n as usize {
            unsafe {
                let mut item = *items.add(i);
                if item.is_null() {
                    item = crate::singletons::none_ptr();
                }
                crate::object::Py_IncRef(item);
                *slots.add(i) = item;
            }
        }
        return p;
    }
    crate::bare::no_items()
}

// ----------------------------------------------------------------
// RFC 0029 — additional `PyDict_*` / `PyList_*` / `PyTuple_*` /
// `PySet_*` surface.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyDict_SetDefault(
    d: *mut PyObject,
    k: *mut PyObject,
    default: *mut PyObject,
) -> *mut PyObject {
    match unsafe { dict_item(d, k) } {
        Some(p) if !p.is_null() => return p,
        Some(_) => {}
        None => return ptr::null_mut(),
    }
    let default = if default.is_null() {
        crate::singletons::none_ptr()
    } else {
        default
    };
    // (The dictionary keeps the box: a borrowed reference too.)
    if unsafe { PyDict_SetItem(d, k, default) } < 0 {
        return ptr::null_mut();
    }
    default
}

/// Public CPython 3.13 API — `int PyDict_Pop(dict, key, PyObject **result)`.
///
/// Removes `key` from `dict`. On success writes the removed value to
/// `*result` (ownership transferred to the caller) and returns `1`; if the
/// key is absent writes `NULL` to `*result` and returns `0`; on error writes
/// `NULL` and returns `-1`. `result` may be `NULL`, in which case the popped
/// value is simply released.
///
/// The 3rd parameter is an **out-pointer**, *not* a default value — that is
/// the (older, private) `_PyDict_Pop` contract, exposed separately below.
/// Cython's keyword parser (`__Pyx_ParseKeywordDictToDict`) calls this
/// function with `&value` and reads back `*result`; getting the signature
/// wrong left every `**kwds` argument uninitialised (garbage), which crashed
/// e.g. `pandas.offsets.DateOffset(n=…)` on the following `self.__init__`.
///
/// # Safety
/// `result`, if non-null, must be a writable `*mut PyObject` slot.
#[no_mangle]
pub unsafe extern "C" fn PyDict_Pop(
    d: *mut PyObject,
    k: *mut PyObject,
    result: *mut *mut PyObject,
) -> c_int {
    unsafe {
        if !result.is_null() {
            *result = ptr::null_mut();
        }
    }
    if d.is_null() || k.is_null() {
        crate::errors::set_type_error("PyDict_Pop: NULL argument");
        return -1;
    }
    // (The box that C knows the value by, if it has one.)
    let p = match unsafe { dict_item(d, k) } {
        Some(p) if p.is_null() => return 0,
        Some(p) => p,
        None => return -1,
    };
    unsafe { crate::object::Py_IncRef(p) };
    let Some(dict) = (unsafe { DictArg::new(d) }) else {
        return -1;
    };
    let gone = unsafe { dict_delete(d, &dict, &Arg::new(k)) };
    if gone != Some(true) || result.is_null() {
        unsafe { crate::object::Py_DecRef(p) };
        return gone.map_or(-1, c_int::from);
    }
    unsafe { *result = p };
    1
}

/// Public CPython 3.13 API — `int PyDict_PopString(dict, const char *key,
/// PyObject **result)`. Identical to [`PyDict_Pop`] but takes the key as a
/// UTF-8 C string.
///
/// # Safety
/// `key` must be a valid NUL-terminated C string; `result`, if non-null,
/// must be a writable `*mut PyObject` slot.
#[no_mangle]
pub unsafe extern "C" fn PyDict_PopString(
    d: *mut PyObject,
    key: *const c_char,
    result: *mut *mut PyObject,
) -> c_int {
    unsafe {
        if !result.is_null() {
            *result = ptr::null_mut();
        }
    }
    if key.is_null() {
        crate::errors::set_type_error("PyDict_PopString: NULL key");
        return -1;
    }
    let s = match unsafe { CStr::from_ptr(key) }.to_str() {
        Ok(s) => s.to_owned(),
        Err(_) => {
            crate::errors::set_type_error("PyDict_PopString: key is not valid UTF-8");
            return -1;
        }
    };
    let key_obj = crate::texts::make(&s);
    let r = unsafe { PyDict_Pop(d, key_obj, result) };
    unsafe { crate::object::Py_DecRef(key_obj) };
    r
}

/// Private CPython API — `PyObject *_PyDict_Pop(dict, key, default_value)`.
///
/// Removes `key` and returns its value (ownership transferred). If the key is
/// absent, returns a new reference to `default_value` when it is non-null, or
/// sets `KeyError` and returns `NULL` when it is null. This is the historical
/// signature WeavePy exposed under the `PyDict_Pop` name before 3.13 promoted
/// the out-pointer form to public API.
///
/// # Safety
/// `d`/`k` must be valid `*mut PyObject`; `default_value` may be null.
#[no_mangle]
pub unsafe extern "C" fn _PyDict_Pop(
    d: *mut PyObject,
    k: *mut PyObject,
    default_value: *mut PyObject,
) -> *mut PyObject {
    if d.is_null() || k.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object(d) } {
        Object::Dict(rc) => {
            let key = DictKey(unsafe { crate::object::clone_object(k) });
            let popped = rc.borrow_mut().lazy_remove(&key);
            match popped {
                Some(v) => {
                    unsafe { crate::mirror::sync_dict_ma_used(d) };
                    crate::object::into_owned(v)
                }
                None => {
                    if default_value.is_null() {
                        crate::errors::set_pending(
                            Some(weavepy_vm::builtin_types::builtin_types().key_error.clone()),
                            key.0,
                        );
                        ptr::null_mut()
                    } else {
                        unsafe { crate::object::Py_IncRef(default_value) };
                        default_value
                    }
                }
            }
        }
        _ => ptr::null_mut(),
    }
}

// ----- PyList expanded -----

#[no_mangle]
pub unsafe extern "C" fn PyList_Extend(list: *mut PyObject, iterable: *mut PyObject) -> c_int {
    if list.is_null() || iterable.is_null() {
        return -1;
    }
    if unsafe { crate::mirror::is_faithful_list(list) } {
        if let Some(of) = unsafe { crate::seqs::Seq::of(iterable) } {
            unsafe { crate::seqs::extend(list, of) };
            return 0;
        }
    }
    let mut new_items: Vec<Object> = match unsafe { crate::object::clone_object(iterable) } {
        Object::List(rc) => rc.borrow().clone(),
        Object::Tuple(items) => items.iter().cloned().collect(),
        // Any other iterable drains through the iterator protocol, exactly
        // like CPython's `list_extend` (Cython's fused-signature dispatch
        // extends a list with a `dict_keys` view, generators appear in
        // `list.extend` fast paths, …), item by item and by the pointers.
        // `collect_iterable` leaves the TypeError pending when the object
        // isn't iterable at all.
        _ if unsafe { crate::mirror::is_faithful_list(list) } => {
            return unsafe { extend_from_iterable(list, iterable) };
        }
        _ => match unsafe { crate::abstract_::collect_iterable(iterable) } {
            Some(items) => items,
            None => return -1,
        },
    };
    // RFC 0046 (wave 4): append each element to the inline `ob_item`
    // buffer (the source of truth), materialising it as an owned C
    // reference and handing the list its own reference.
    if unsafe { crate::mirror::is_faithful_list(list) } {
        for item in new_items {
            let p = crate::object::into_owned(item);
            unsafe { crate::mirror::list_append(list, p) };
            unsafe { crate::object::Py_DecRef(p) };
        }
        return 0;
    }
    match unsafe { crate::object::clone_object(list) } {
        Object::List(rc) => {
            rc.borrow_mut().append(&mut new_items);
            0
        }
        _ => -1,
    }
}

/// Append what `iterable` gives to `list`, a list of ours: 0, or -1 with the
/// error set, and what came before it appended.
unsafe fn extend_from_iterable(list: *mut PyObject, iterable: *mut PyObject) -> c_int {
    let it = unsafe { crate::abstract_::PyObject_GetIter(iterable) };
    if it.is_null() {
        return -1;
    }
    loop {
        let item = unsafe { crate::abstract_::PyIter_Next(it) };
        if item.is_null() {
            break;
        }
        unsafe {
            crate::mirror::list_append(list, item);
            crate::object::Py_DecRef(item);
        }
    }
    unsafe { crate::object::Py_DecRef(it) };
    -c_int::from(crate::errors::has_pending())
}

/// [`PyList_Extend`] as CPython has it inside: `None`, or null with the error
/// set.
#[no_mangle]
pub unsafe extern "C" fn _PyList_Extend(
    list: *mut PyObject,
    iterable: *mut PyObject,
) -> *mut PyObject {
    if unsafe { PyList_Extend(list, iterable) } < 0 {
        return ptr::null_mut();
    }
    crate::singletons::none_ptr()
}

// ----- PyTuple expanded -----

#[no_mangle]
pub unsafe extern "C" fn _PyTuple_Resize(t: *mut *mut PyObject, new_size: PySsizeT) -> c_int {
    let old = unsafe { *t };
    let of_tuple = !old.is_null()
        && ptr::eq(
            unsafe { (*old).ob_type },
            crate::types::PyTuple_Type.as_ptr(),
        );
    let size = if of_tuple {
        unsafe { PyTuple_Size(old) }
    } else {
        0
    };
    // (Only a tuple that no one else has may change.)
    if !of_tuple || new_size < 0 || (size != 0 && unsafe { (*old).ob_refcnt } != 1) {
        unsafe {
            *t = ptr::null_mut();
            crate::object::Py_DecRef(old);
        }
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    }
    if size == new_size {
        return 0;
    }
    let new = unsafe { PyTuple_New(new_size) };
    if !new.is_null() {
        for i in 0..size.min(new_size) {
            // (A slot that C hasn't filled yet is null.)
            let item = unsafe { crate::bare::pointers(old) }[i as usize];
            if !item.is_null() {
                unsafe {
                    crate::object::Py_IncRef(item);
                    PyTuple_SetItem(new, i, item);
                }
            }
        }
    }
    unsafe {
        *t = new;
        crate::object::Py_DecRef(old);
    }
    if new.is_null() {
        -1
    } else {
        0
    }
}

// ----- PySet expanded -----

#[no_mangle]
pub unsafe extern "C" fn PySet_Pop(s: *mut PyObject) -> *mut PyObject {
    if s.is_null() {
        return ptr::null_mut();
    }
    match as_set_rc(&unsafe { crate::object::clone_object(s) }) {
        Some(rc) => {
            let popped = rc.borrow_mut().pop();
            match popped {
                Some(k) => {
                    unsafe { crate::mirror::sync_set_used(s) };
                    crate::object::into_owned(k.0)
                }
                None => {
                    crate::errors::set_pending(
                        Some(weavepy_vm::builtin_types::builtin_types().key_error.clone()),
                        Object::from_static("pop from an empty set"),
                    );
                    ptr::null_mut()
                }
            }
        }
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PySet_Clear(s: *mut PyObject) -> c_int {
    if s.is_null() {
        return -1;
    }
    match as_set_rc(&unsafe { crate::object::clone_object(s) }) {
        Some(rc) => {
            rc.borrow_mut().clear();
            unsafe { crate::mirror::sync_set_used(s) };
            0
        }
        None => -1,
    }
}

// ----- PySequence_Fast helpers -----
//
// CPython's `PySequence_Fast(o, msg)` returns an *owned reference*
// to a list/tuple "view" over `o`. Callers then call
// `PySequence_Fast_GET_ITEM` (a macro) and
// `PySequence_Fast_GET_SIZE` (also a macro) without needing
// further borrow-tracking. We expose function-shaped versions
// because macros don't bind to dlopen'd symbols.

#[no_mangle]
pub unsafe extern "C" fn PySequence_Fast(o: *mut PyObject, msg: *const c_char) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    let ty = unsafe { (*o).ob_type };
    if std::ptr::eq(ty, crate::types::PyTuple_Type.as_ptr())
        || (std::ptr::eq(ty, crate::types::PyList_Type.as_ptr())
            && crate::object::is_weavepy_owned(o)
            && unsafe { crate::bare::is_bare_list(o) || crate::mirror::watch_list_if_agreed(o) })
    {
        // (A list of C's own has nothing to be kept in agreement with.)
        unsafe { crate::object::Py_IncRef(o) };
        return o;
    }
    match unsafe { crate::object::clone_object(o) } {
        Object::List(_) | Object::Tuple(_) => unsafe {
            // Handing the same pointer back means the caller will read it
            // through the `PySequence_Fast_GET_SIZE`/`GET_ITEM` *macros* —
            // raw `ob_size`/`ob_item` loads — possibly after arbitrary
            // Python code has run. Seed + register the list mirror now so
            // the VM→C boundary flush republishes VM mutations into the
            // inline buffer; numpy's `PyArray_AssignFromCache` depends on
            // observing a mid-coercion `list.append` from a malicious
            // `__len__` to raise its "Content of sequences changed"
            // RuntimeError (RFC 0076 WS1, test_array_coercion
            // TestBadSequences).
            if crate::mirror::is_faithful_list(o) {
                crate::mirror::list_prefix_seed_once(o);
                crate::mirror::watch_list_for_macro_reads(o);
            }
            crate::object::Py_IncRef(o);
            o
        },
        // A str *is* a sequence to CPython's `PySequence_Fast` — the
        // non-fast path runs `PySequence_List`, yielding the list of
        // 1-char strings. numpy's dtype='c' coercion depends on it
        // (`np.array('abc1', dtype='c')` iterates the string's chars —
        // RFC 0076 WS1); the old hard TypeError predates the iterable
        // fallback below.
        Object::Str(s) => {
            let items: Vec<Object> = s.chars().map(|c| Object::from_str(c.to_string())).collect();
            crate::object::into_owned(Object::new_list(items))
        }
        _ => {
            // Try to coerce iterables into a list.
            match unsafe { crate::object::clone_object(o) } {
                Object::Set(rc) => {
                    let items: Vec<Object> = rc.borrow().iter().map(|k| k.0.clone()).collect();
                    crate::object::into_owned(Object::new_list(items))
                }
                Object::FrozenSet(s) => {
                    let items: Vec<Object> = s.iter().map(|k| k.0.clone()).collect();
                    crate::object::into_owned(Object::new_list(items))
                }
                Object::Dict(rc) => {
                    let items: Vec<Object> = rc.borrow().keys().map(|k| k.0.clone()).collect();
                    crate::object::into_owned(Object::new_list(items))
                }
                // Any other iterable (a `cdef class` instance, a foreign
                // extension object with `__iter__`, a generator, …) is
                // coerced through its iterator protocol, matching CPython's
                // `PySequence_Fast` (which calls `PySequence_List` for the
                // non-fast path). The previous hard error broke
                // `PySequence_Fast(cdef_instance)`.
                _ => {
                    let it = unsafe { crate::abstract_::PyObject_GetIter(o) };
                    if it.is_null() {
                        // The caller's message for what can't be iterated,
                        // as in CPython; what the items raise stays.
                        let type_error = unsafe {
                            crate::errors::PyErr_ExceptionMatches(crate::errors::PyExc_TypeError)
                        } != 0;
                        if !msg.is_null() && type_error {
                            crate::errors::clear_thread_local();
                            crate::errors::set_type_error(
                                unsafe { CStr::from_ptr(msg) }
                                    .to_string_lossy()
                                    .into_owned(),
                            );
                        }
                        return ptr::null_mut();
                    }
                    match unsafe { crate::abstract_::drain_pointers(it) } {
                        Some(items) => unsafe { crate::abstract_::list_of_pointers(&items) },
                        None => ptr::null_mut(),
                    }
                }
            }
        }
    }
}

/// `PySequence_Fast_GET_SIZE` — sized accessor companion.
#[no_mangle]
pub unsafe extern "C" fn PySequence_Fast_GET_SIZE(o: *mut PyObject) -> PySsizeT {
    if o.is_null() {
        return -1;
    }
    match unsafe { crate::object::clone_object(o) } {
        Object::List(rc) => rc.borrow().len() as PySsizeT,
        Object::Tuple(items) => items.len() as PySsizeT,
        _ => -1,
    }
}

/// `PySequence_Fast_GET_ITEM` — borrow accessor companion.
#[no_mangle]
pub unsafe extern "C" fn PySequence_Fast_GET_ITEM(
    o: *mut PyObject,
    idx: PySsizeT,
) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    let item = match unsafe { crate::object::clone_object(o) } {
        Object::List(rc) => rc.borrow().get(idx as usize).cloned(),
        Object::Tuple(items) => items.get(idx as usize).cloned(),
        _ => None,
    };
    match item {
        Some(v) => intern_borrowed_at(o, idx, v),
        None => ptr::null_mut(),
    }
}

/// `PySequence_Fast_ITEMS` — return a pointer to the items
/// array. Caller treats this as borrowed.
#[no_mangle]
pub unsafe extern "C" fn PySequence_Fast_ITEMS(o: *mut PyObject) -> *mut *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    // We can't safely hand out a pointer to our heap-stored
    // Object array. Return NULL — callers should fall back to
    // `PySequence_Fast_GET_ITEM(o, i)`.
    ptr::null_mut()
}

// ----- PyList_GET_ITEM / PyList_SET_ITEM / PyTuple_GET_ITEM /
// PyTuple_SET_ITEM as function exports. CPython exposes these
// as macros; we mirror the function-call ABI so dlopen'd
// extensions that #include <Python.h> see something to call.

#[no_mangle]
pub unsafe extern "C" fn _PyList_GET_ITEM(list: *mut PyObject, idx: PySsizeT) -> *mut PyObject {
    unsafe { PyList_GetItem(list, idx) }
}

#[no_mangle]
pub unsafe extern "C" fn _PyList_SET_ITEM(
    list: *mut PyObject,
    idx: PySsizeT,
    item: *mut PyObject,
) -> c_int {
    unsafe { PyList_SetItem(list, idx, item) }
}

#[no_mangle]
pub unsafe extern "C" fn _PyTuple_GET_ITEM(t: *mut PyObject, idx: PySsizeT) -> *mut PyObject {
    unsafe { PyTuple_GetItem(t, idx) }
}

#[no_mangle]
pub unsafe extern "C" fn _PyTuple_SET_ITEM(
    t: *mut PyObject,
    idx: PySsizeT,
    item: *mut PyObject,
) -> c_int {
    unsafe { PyTuple_SetItem(t, idx, item) }
}
