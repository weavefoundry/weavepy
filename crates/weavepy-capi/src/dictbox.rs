//! The boxes a dictionary keeps for the pointers that C has borrowed from it.
//!
//! A C extension that `PyDict_New()`s a dict, stores it under a key, then
//! `Py_DECREF`s its own reference relies on the *parent* dict keeping the
//! value's `PyObject` alive, and frequently keeps the raw pointer (numpy
//! stashes module sub-dicts in `npy_static_pydata`). The VM's dict holds only
//! the native value, so the box would be freed by that `Py_DECREF`. This
//! holds one reference to the box of each value that C stored or read, and of
//! each key that `PyDict_Next` gave out, for as long as the dict's own box
//! lives.
//!
//! With a box goes the native [`Object`] it was made for: `PyDict_GetItem`
//! returns the value *currently* stored, so a box answers only while the slot
//! still holds that object. (A program may rebind a module's global that a
//! compiled module reads back: `pytest.monkeypatch` does.) Keeping the object,
//! rather than reading it from the box, keeps the pointer of a value that
//! didn't change stable.
//!
//! A `dict`'s table hangs off its mirror; that of anything else (a module, an
//! instance of a subclass) is found by the box's address. The entries stand in
//! the order they were made in, which is mostly the order of the dict's own,
//! so the place of the dict's entry is where the search starts.

use crate::lock::GilMutex;

use weavepy_vm::fasthash::FxHashMap;
use weavepy_vm::object::Object;

use crate::containers::{KeyId, LentKeyId};
use crate::object::PyObject;

/// The tables of the containers that aren't a `dict` proper. (Process-global,
/// as C keeps the pointers on any thread; the lock covers the others' too.)
static TABLES: GilMutex<Option<FxHashMap<usize, DictBoxes>>> = GilMutex::new(None);

/// A table this long is searched from end to end.
const SCANNED: usize = 8;

/// One dict's boxes.
#[derive(Default)]
struct DictBoxes {
    entries: Vec<EntryBoxes>,
    /// Where each key's entry is, once there are more than [`SCANNED`].
    places: Option<FxHashMap<KeyId, usize>>,
    /// One of them stands for something other than a plain value (see
    /// [`is_plain`]), or did.
    live: bool,
}

/// The boxes kept for a dict's entry, that of its value and (for
/// `PyDict_Next`) of its key: each with the native value it was made for.
struct EntryBoxes {
    id: KeyId,
    value: Option<(usize, Object)>,
    key: Option<(usize, Object)>,
}

/// Which of an entry's two boxes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Value,
    Key,
}

/// The place of an entry that isn't known.
pub(crate) const ANYWHERE: usize = usize::MAX;

impl DictBoxes {
    /// Where `id`'s entry is, `at` being the first guess.
    #[inline]
    fn place(&self, at: usize, id: &KeyId) -> Option<usize> {
        match self.entries.get(at) {
            Some(e) if e.id == *id => Some(at),
            _ => self.search(id),
        }
    }

    fn search(&self, id: &KeyId) -> Option<usize> {
        match &self.places {
            Some(places) => places.get(id).copied(),
            None => self.entries.iter().position(|e| e.id == *id),
        }
    }

    /// `id`'s entry, a new one if it has none.
    fn entry(&mut self, at: usize, id: &KeyId) -> &mut EntryBoxes {
        let i = self.place(at, id).unwrap_or_else(|| self.add(id));
        &mut self.entries[i]
    }

    fn add(&mut self, id: &KeyId) -> usize {
        let i = self.entries.len();
        if let Some(places) = &mut self.places {
            places.insert(id.clone(), i);
        } else if i == SCANNED {
            let known = self.entries.iter().enumerate();
            let mut places: FxHashMap<KeyId, usize> =
                known.map(|(i, e)| (e.id.clone(), i)).collect();
            places.insert(id.clone(), i);
            self.places = Some(places);
        }
        self.entries.push(EntryBoxes {
            id: id.clone(),
            value: None,
            key: None,
        });
        i
    }

    /// Drop the entry at `i`, the last one taking its place.
    fn remove(&mut self, i: usize) -> EntryBoxes {
        let gone = self.entries.swap_remove(i);
        if let Some(places) = &mut self.places {
            places.remove(&gone.id);
            if let Some(moved) = self.entries.get(i) {
                if let Some(place) = places.get_mut(&moved.id) {
                    *place = i;
                }
            }
        }
        gone
    }
}

/// Whether `o` is a value whose release no program can observe, and that
/// refers to no other object.
pub(crate) fn is_plain(o: &Object) -> bool {
    matches!(
        o,
        Object::None
            | Object::Bool(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Float(_)
            | Object::Complex(_)
            | Object::Str(_)
            | Object::WStr(_)
            | Object::Bytes(_)
    )
}

/// Whether `dict` is a `dict`'s own mirror, which has its table in its prefix.
///
/// # Safety
/// `dict` must be live.
#[inline]
unsafe fn has_own(dict: *mut PyObject) -> bool {
    std::ptr::eq(
        unsafe { (*dict).ob_type },
        crate::types::PyDict_Type.as_ptr(),
    )
}

/// Run `f` on `dict`'s table, if it has one. `f` must call nothing that can
/// come back here.
#[inline]
fn with_table<R>(dict: *mut PyObject, f: impl FnOnce(&mut DictBoxes) -> R) -> Option<R> {
    // SAFETY: a live container of the caller's. Its table is this module's
    // alone, under the lock.
    if unsafe { has_own(dict) } {
        let table = unsafe { (*crate::mirror::prefix_of(dict)).user_data }.cast::<DictBoxes>();
        if table.is_null() {
            return None;
        }
        let _guard = TABLES.lock().ok()?;
        return Some(f(unsafe { &mut *table }));
    }
    if !crate::containers::has_borrowed(dict) {
        return None;
    }
    let mut g = TABLES.lock().ok()?;
    g.as_mut()?.get_mut(&(dict as usize)).map(f)
}

/// [`with_table`], making a table if there's none.
fn with_new_table<R>(dict: *mut PyObject, f: impl FnOnce(&mut DictBoxes) -> R) -> Option<R> {
    let mut g = TABLES.lock().ok()?;
    // SAFETY: as in `with_table`.
    if unsafe { has_own(dict) } {
        let slot = unsafe { &raw mut (*crate::mirror::prefix_of(dict)).user_data };
        unsafe {
            if (*slot).is_null() {
                crate::containers::note_borrowed(dict);
                *slot = Box::into_raw(Box::<DictBoxes>::default()).cast();
            }
            return Some(f(&mut *(*slot).cast::<DictBoxes>()));
        }
    }
    crate::containers::note_borrowed(dict);
    let tables = g.get_or_insert_with(FxHashMap::default);
    Some(f(tables.entry(dict as usize).or_default()))
}

/// The box kept in `held`, if there is one and it still stands for `value`: a
/// *borrowed* reference.
#[inline]
fn still_for(held: Option<&(usize, Object)>, value: &Object) -> Option<*mut PyObject> {
    let (p, of) = held?;
    of.is_same(value).then_some(*p as *mut PyObject)
}

/// The box kept for `value`, what the entry `at` of `dict` holds under `key`:
/// a *borrowed* reference. (`key`, here and below, is one that the dict holds,
/// unless it [names itself](crate::containers::names_itself).)
#[inline]
pub(crate) fn lent(
    dict: *mut PyObject,
    at: usize,
    key: &Object,
    value: &Object,
) -> Option<*mut PyObject> {
    let id = LentKeyId::of(key);
    with_table(dict, |t| {
        let i = t.place(at, id.id())?;
        still_for(t.entries[i].value.as_ref(), value)
    })?
}

/// The boxes kept for `key` and for `value`, of the entry `at` of `dict`.
#[inline]
pub(crate) fn lent_both(
    dict: *mut PyObject,
    at: usize,
    key: &Object,
    value: &Object,
) -> (Option<*mut PyObject>, Option<*mut PyObject>) {
    let id = LentKeyId::of(key);
    with_table(dict, |t| {
        let e = &t.entries[t.place(at, id.id())?];
        Some((
            still_for(e.key.as_ref(), key),
            still_for(e.value.as_ref(), value),
        ))
    })
    .flatten()
    .unwrap_or((None, None))
}

/// Keep `p`, the box of `of`, as one side of the entry `at` of `dict`, whose
/// key is `id`: the box that stood there is let go of.
pub(crate) fn keep(
    dict: *mut PyObject,
    at: usize,
    id: &KeyId,
    side: Side,
    p: *mut PyObject,
    of: Object,
) {
    let plain = is_plain(&of);
    let old = with_new_table(dict, |t| {
        t.live |= !plain;
        let e = t.entry(at, id);
        let slot = match side {
            Side::Value => &mut e.value,
            Side::Key => &mut e.key,
        };
        // SAFETY: the caller's reference keeps the box.
        if slot.as_ref().is_none_or(|(had, _)| *had != p as usize) {
            unsafe {
                (*p).ob_refcnt += 1;
                crate::mirror::count_dict_reference(p, &of, true);
            }
            slot.replace((p as usize, of))
        } else {
            // (The same box again: it has its reference.)
            slot.replace((p as usize, of)).map(|(_, had)| (0, had))
        }
    });
    // (Released past the lock: it may run code.)
    if let Some(Some((old, had))) = old {
        if old != 0 {
            unsafe { let_go(old, &had) };
        }
        drop(had);
    }
}

/// Give back a table's reference to `p`, the box of `of`.
///
/// # Safety
/// `p` came out of a table.
#[inline]
unsafe fn let_go(p: usize, of: &Object) {
    let p = p as *mut PyObject;
    unsafe {
        crate::mirror::count_dict_reference(p, of, false);
        crate::object::Py_DecRef(p);
    }
}

/// Let go of the box kept for the value of `key`, the entry `at` of `dict`,
/// which C deleted, or gave a value that needs none.
#[inline]
pub(crate) fn forget_value(dict: *mut PyObject, at: usize, key: &Object) {
    // SAFETY: the caller's live container.
    if unsafe { has_own(dict) && (*crate::mirror::prefix_of(dict)).user_data.is_null() } {
        return;
    }
    let id = LentKeyId::of(key);
    let old = with_table(dict, |t| {
        let i = t.place(at, id.id())?;
        let value = t.entries[i].value.take()?;
        let entry = t.entries[i].key.is_none().then(|| t.remove(i));
        Some((value, entry))
    })
    .flatten();
    if let Some(((p, had), entry)) = old {
        unsafe { let_go(p, &had) };
        drop((had, entry));
    }
}

/// Let go of all the boxes of `dict`, which C has no reference to.
pub(crate) fn forget_all(dict: *mut PyObject) {
    // SAFETY: a container on its way out, whose block still stands.
    let boxes = if unsafe { has_own(dict) } {
        let slot = unsafe { &raw mut (*crate::mirror::prefix_of(dict)).user_data };
        let table = std::mem::replace(unsafe { &mut *slot }, std::ptr::null_mut());
        if table.is_null() {
            return;
        }
        *unsafe { Box::from_raw(table.cast::<DictBoxes>()) }
    } else {
        // (Taken out first: no `Py_DecRef` runs under the lock.)
        let drained = TABLES
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut()?.remove(&(dict as usize)));
        match drained {
            Some(boxes) => boxes,
            None => return,
        }
    };
    for e in boxes.entries {
        for (p, held) in e.value.into_iter().chain(e.key) {
            unsafe { let_go(p, &held) };
        }
    }
}

/// How many entries of the dict mirror `dict` have boxes, if every one that
/// belongs to it is of a plain value.
pub(crate) fn plain_count(dict: *mut PyObject) -> Option<usize> {
    with_table(dict, |t| (!t.live).then_some(t.entries.len())).unwrap_or(Some(0))
}
