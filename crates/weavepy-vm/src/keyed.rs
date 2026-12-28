//! Storing, finding, and removing a key of a dictionary or a set, for the C
//! API and the set methods.
//!
//! A key that compares without running any code is settled on the table where
//! it stands. Any other one goes through the probe that holds no borrow while
//! Python's `__eq__` runs (see [`crate::object::reentrant_probe_hashed`]):
//! that may read or change the same dictionary or set, or raise, which leaves
//! the table as it was.

use crate::dictmap::Probe;
use crate::error::RuntimeError;
use crate::object::{
    dict_mutation_event, dict_reentrant_probe, dict_watch_bump, reentrant_hash,
    reentrant_probe_hashed, DictData, DictKey, LeafProbe, Object, SetData,
};
use crate::sync::RefCell;

/// `dict[key] = value`: the entry's position, and the value it had.
///
/// # Errors
/// As `dict.__setitem__`: `TypeError` for a key with no hash, and whatever
/// its `__hash__` or an `__eq__` raises.
#[inline]
pub fn dict_store(
    d: &RefCell<DictData>,
    key: &Object,
    value: Object,
) -> Result<(usize, Option<Object>), RuntimeError> {
    let stored = d.borrow_mut().store_native(key, value);
    match stored {
        Ok((at, old)) => {
            // (Watched iterators hear of a key that's new.)
            if old.is_none() {
                dict_watch_bump(d);
            }
            dict_mutation_event(d);
            Ok((at, old))
        }
        Err(value) => dict_store_slow(d, key, value),
    }
}

#[inline(never)]
fn dict_store_slow(
    d: &RefCell<DictData>,
    key: &Object,
    value: Object,
) -> Result<(usize, Option<Object>), RuntimeError> {
    crate::builtins::ensure_dict_key(key)?;
    let probe = dict_reentrant_probe(d, key)?;
    let target = probe.stored.as_ref().unwrap_or(key);
    let mut m = d.borrow_mut();
    let done = match m.find_by_hash(probe.hash, |k| k.0.is_same(target)) {
        Some(i) => {
            let old = m
                .get_index_mut(i)
                .map(|(_, slot)| std::mem::replace(slot, value));
            (i, old)
        }
        None => {
            let i = m.insert_unique_hashed(probe.hash, DictKey(key.clone()), value);
            (i, None)
        }
    };
    drop(m);
    if done.1.is_none() {
        dict_watch_bump(d);
    }
    dict_mutation_event(d);
    Ok(done)
}

/// Where `key` is in the dictionary, if anywhere.
///
/// # Errors
/// As [`dict_store`]'s.
pub fn dict_place(d: &RefCell<DictData>, key: &Object) -> Result<Option<usize>, RuntimeError> {
    crate::builtins::ensure_dict_key(key)?;
    crate::object::dict_index_of(d, key)
}

/// `del dict[key]`: the position the entry had, and the entry, for the caller
/// to let go of; `None` if there was none.
///
/// # Errors
/// As [`dict_store`]'s.
pub fn dict_take(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<Option<(usize, DictKey, Object)>, RuntimeError> {
    let at = {
        let m = d.borrow();
        match m.find_object_hashing(key) {
            Some((_, Ok(p))) => Some(m.position_of(p)),
            Some((_, Err(_))) => return Ok(None),
            None => None,
        }
    };
    let at = match at {
        Some(at) => at,
        None => match dict_place(d, key)? {
            Some(at) => at,
            None => return Ok(None),
        },
    };
    let gone = d.borrow_mut().lazy_remove_index(at);
    dict_watch_bump(d);
    dict_mutation_event(d);
    Ok(gone.map(|(k, v)| (at, k, v)))
}

/// `key`, a set's, as the lookup without Python code takes it: where it is,
/// `Some(None)` for a miss that is certain, and `None` for one that isn't.
#[inline]
fn set_leaf_place(s: &SetData, key: &Object) -> Option<Option<usize>> {
    let probe = LeafProbe::new(key)?;
    if s.is_empty() {
        return Some(None);
    }
    match s.index_hashed_by(probe.probe_hash(), &probe) {
        Some(i) => Some(Some(i)),
        None => probe.miss_is_exact().then_some(None),
    }
}

/// [`dict_place`] for a key that is hashed and compared without running any
/// code but methods that only read; `None`, with nothing done, for others.
#[must_use]
pub fn dict_place_quiet(d: &RefCell<DictData>, key: &Object) -> Option<Option<usize>> {
    if let Some((_, at)) = d.borrow().find_object_hashing(key) {
        return Some(at.ok().map(|p| d.borrow().position_of(p)));
    }
    if let Some(probe) = LeafProbe::new(key) {
        let at = d.borrow().get_index_of(&probe);
        if at.is_some() || probe.miss_is_exact() {
            return Some(at);
        }
    }
    Some(crate::object::leaf_instance_place(d, key)?.1)
}

/// [`dict_store`] of a key that [`dict_place_quiet`] settles. `Err(value)`,
/// with nothing done, for any other.
pub fn dict_store_quiet(
    d: &RefCell<DictData>,
    key: &Object,
    value: Object,
) -> Result<(usize, Option<Object>), Object> {
    let value = match d.borrow_mut().store_native(key, value) {
        Ok((at, old)) => {
            if old.is_none() {
                dict_watch_bump(d);
            }
            dict_mutation_event(d);
            return Ok((at, old));
        }
        Err(value) => value,
    };
    let Some(probe) = LeafProbe::new(key) else {
        return Err(value);
    };
    let at = d.borrow().get_index_of(&probe);
    if at.is_none() && !probe.miss_is_exact() {
        return Err(value);
    }
    Ok(dict_store_at(d, key, value, probe.probe_hash(), at))
}

/// `dict[key] = value` for a key of the hash `hash` that is at `at`, or
/// isn't in the dictionary: the entry's position, and the value it had.
pub fn dict_store_at(
    d: &RefCell<DictData>,
    key: &Object,
    value: Object,
    hash: i64,
    at: Option<usize>,
) -> (usize, Option<Object>) {
    let mut m = d.borrow_mut();
    let done = match at {
        Some(i) => {
            let old = m
                .get_index_mut(i)
                .map(|(_, slot)| std::mem::replace(slot, value));
            (i, old)
        }
        None => (
            m.insert_unique_hashed(hash, DictKey(key.clone()), value),
            None,
        ),
    };
    drop(m);
    if done.1.is_none() {
        dict_watch_bump(d);
    }
    dict_mutation_event(d);
    done
}

/// What a table has at the hash of a key that was hashed by its owner.
#[derive(Debug)]
pub enum Met {
    /// The key itself, at this position.
    At(usize),
    /// No key of that hash.
    Nothing,
    /// Another key, for the caller to compare with it.
    Another {
        key: Object,
        at: usize,
        place: *const DictKey,
        stamp: (usize, usize, u32, i64),
    },
}

/// Look for `key`, whose hash is `hash`, as far as that takes no comparison.
pub fn meet(table: &impl crate::object::KeyTable, key: &Object, hash: i64) -> Met {
    let mut other = None;
    let at = table.find_by_hash(hash, |k| {
        if !k.0.is_same(key) {
            other = Some((k.0.clone(), std::ptr::from_ref(k)));
        }
        true
    });
    match (at, other) {
        (Some(at), Some((key, place))) => Met::Another {
            key,
            at,
            place,
            stamp: table.stamp(),
        },
        (Some(at), None) => Met::At(at),
        (None, _) => Met::Nothing,
    }
}

/// Whether the other key that [`meet`] found is still where it was, once it
/// was compared.
#[must_use]
pub fn still_met(table: &impl crate::object::KeyTable, met: &Met) -> bool {
    match met {
        Met::Another {
            key, place, stamp, ..
        } => table.stamp() == *stamp && table.key_is_at(*place, key),
        _ => true,
    }
}

/// Where `key` is in the dictionary, given its hash.
///
/// # Errors
/// Whatever an `__eq__` raises.
pub fn dict_place_hashed(
    d: &RefCell<DictData>,
    key: &Object,
    hash: i64,
) -> Result<Option<usize>, RuntimeError> {
    let probe = reentrant_probe_hashed(d, key, hash)?;
    Ok(probe
        .stored
        .and_then(|own| d.borrow().find_by_hash(hash, |k| k.0.is_same(&own))))
}

/// [`dict_place_hashed`] of a set.
///
/// # Errors
/// As its.
pub fn set_place_hashed(
    s: &RefCell<SetData>,
    key: &Object,
    hash: i64,
) -> Result<Option<usize>, RuntimeError> {
    let probe = reentrant_probe_hashed(s, key, hash)?;
    Ok(probe
        .stored
        .and_then(|own| s.borrow().find_by_hash(hash, |k| k.0.is_same(&own))))
}

/// `key` was hashed by its owner: what is recorded of a hash that the VM
/// asked for.
pub fn note_hash(key: &Object, hash: i64) {
    if let Object::Instance(inst) = key {
        inst.hash_cache.store(hash);
    }
}

/// Add `key`, whose hash is `hash` and which isn't in the set.
pub fn set_add_new(s: &RefCell<SetData>, key: &Object, hash: i64) {
    s.borrow_mut()
        .insert_unique_hashed(hash, DictKey(key.clone()));
}

/// [`set_has`], likewise.
#[must_use]
pub fn set_has_quiet(s: &SetData, key: &Object) -> Option<bool> {
    let at = match set_leaf_place(s, key) {
        Some(at) => at,
        None => crate::object::leaf_instance_in_set(s, key)?.1,
    };
    Some(at.is_some())
}

/// [`set_store`], likewise.
pub fn set_store_quiet(s: &RefCell<SetData>, key: &Object) -> Option<bool> {
    if matches!(key, Object::Str(_) | Object::Int(_)) {
        let added = s.borrow_mut().insert_native(key);
        if added.is_some() {
            return added;
        }
    }
    if let Some(probe) = LeafProbe::new(key) {
        let added = s
            .borrow_mut()
            .insert_probe_if(&probe, LeafProbe::miss_is_exact, || DictKey(key.clone()));
        if added.is_some() {
            return added;
        }
    }
    let place = crate::object::leaf_instance_in_set(&s.borrow(), key);
    let (hash, at) = place?;
    if at.is_none() {
        s.borrow_mut()
            .insert_unique_hashed(hash, DictKey(key.clone()));
    }
    Some(at.is_none())
}

/// Where `key`, which has a hash, is in the set, if anywhere.
fn set_place(s: &RefCell<SetData>, key: &Object) -> Result<Option<usize>, RuntimeError> {
    if let Some(at) = set_leaf_place(&s.borrow(), key) {
        return Ok(at);
    }
    crate::builtins::ensure_set_element(key)?;
    let hash = reentrant_hash(key)?;
    let probe = reentrant_probe_hashed(s, key, hash)?;
    Ok(probe
        .stored
        .and_then(|own| s.borrow().find_by_hash(hash, |k| k.0.is_same(&own))))
}

/// `set.add(key)`: whether it was new.
///
/// # Errors
/// As [`dict_store`]'s.
pub fn set_store(s: &RefCell<SetData>, key: &Object) -> Result<bool, RuntimeError> {
    if let Some(added) = set_store_quiet(s, key) {
        return Ok(added);
    }
    crate::builtins::ensure_set_element(key)?;
    let hash = reentrant_hash(key)?;
    let probe = reentrant_probe_hashed(s, key, hash)?;
    if probe.stored.is_some() {
        return Ok(false);
    }
    s.borrow_mut()
        .insert_unique_hashed(hash, DictKey(key.clone()));
    Ok(true)
}

/// Whether the set has `key` (a set as the key isn't taken as the frozenset
/// it's equal to: `in` does that).
///
/// # Errors
/// As [`dict_store`]'s.
pub fn set_has(s: &RefCell<SetData>, key: &Object) -> Result<bool, RuntimeError> {
    Ok(set_place(s, key)?.is_some())
}

/// Remove `key` from the set, and give what stood there.
///
/// # Errors
/// As [`dict_store`]'s.
pub fn set_take(s: &RefCell<SetData>, key: &Object) -> Result<Option<DictKey>, RuntimeError> {
    let Some(at) = set_place(s, key)? else {
        return Ok(None);
    };
    Ok(s.borrow_mut().swap_remove_index(at))
}

/// [`set_has`] of a frozenset, which nothing changes meanwhile.
///
/// # Errors
/// As [`dict_store`]'s.
pub fn frozen_has(s: &SetData, key: &Object) -> Result<bool, RuntimeError> {
    if let Some(at) = set_leaf_place(s, key) {
        return Ok(at.is_some());
    }
    crate::builtins::ensure_set_element(key)?;
    crate::object::with_key_errors(|| s.contains(DictKey::of(key)))
}
