//! What is known of an address for as long as the program runs: a module's
//! state, the module of a definition or of a type.
//!
//! An extension asks for these in nearly every function it has, so an answer
//! is one read and one comparison: the entry stands at a place that the
//! address tells. Those that find their place taken are in a table behind a
//! lock.

use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, PoisonError};

use weavepy_vm::fasthash::FxHashMap;

const PLACES: usize = 256;

/// An address and what is known of it. It's never freed: a reader may have
/// it, and few are ever made.
type Entry = (usize, usize);

pub(crate) struct AddrMap {
    places: [AtomicPtr<Entry>; PLACES],
    all: Mutex<Option<FxHashMap<usize, usize>>>,
}

impl AddrMap {
    pub(crate) const fn new() -> Self {
        Self {
            places: [const { AtomicPtr::new(ptr::null_mut()) }; PLACES],
            all: Mutex::new(None),
        }
    }

    #[inline(always)]
    fn place(&self, key: usize) -> &AtomicPtr<Entry> {
        &self.places[(key >> 4 ^ key >> 12) % PLACES]
    }

    #[inline]
    pub(crate) fn get(&self, key: usize) -> Option<usize> {
        let at = self.place(key).load(Ordering::Acquire);
        // SAFETY: an entry is never freed or changed.
        match unsafe { at.as_ref() } {
            Some(&(k, v)) if k == key => Some(v),
            // (Every address goes to its place if that is empty.)
            None => None,
            _ => self.slow(key),
        }
    }

    #[cold]
    fn slow(&self, key: usize) -> Option<usize> {
        let all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        all.as_ref()?.get(&key).copied()
    }

    /// What is known of `key`, or what `make` says from now on.
    pub(crate) fn get_or_insert(&self, key: usize, make: impl FnOnce() -> usize) -> usize {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        let all = all.get_or_insert_with(FxHashMap::default);
        if let Some(&v) = all.get(&key) {
            return v;
        }
        let v = make();
        all.insert(key, v);
        let place = self.place(key);
        if place.load(Ordering::Relaxed).is_null() {
            place.store(Box::into_raw(Box::new((key, v))), Ordering::Release);
        }
        v
    }

    pub(crate) fn remove(&self, key: usize) {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(all) = all.as_mut() else {
            return;
        };
        all.remove(&key);
        let place = self.place(key);
        // SAFETY: as in `get`.
        if unsafe { place.load(Ordering::Relaxed).as_ref() }.is_some_and(|e| e.0 == key) {
            // (One of the others takes the place, so that an empty one goes
            // on meaning that there is nothing.)
            let next = all
                .iter()
                .find(|(&k, _)| ptr::eq(self.place(k), place))
                .map_or(ptr::null_mut(), |(&k, &v)| Box::into_raw(Box::new((k, v))));
            place.store(next, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_shares_a_place() {
        let m = AddrMap::new();
        // (Every one of these has the same place.)
        let keys: Vec<usize> = (1..200_000)
            .map(|k| k << 4)
            .filter(|&k| ptr::eq(m.place(k), m.place(16)))
            .take(5)
            .collect();
        assert_eq!(keys.len(), 5);
        assert_eq!(m.get(keys[0]), None);
        for (i, &k) in keys.iter().enumerate() {
            assert_eq!(m.get_or_insert(k, || i), i);
            assert_eq!(m.get_or_insert(k, || 99), i);
        }
        for gone in [1, 0, 3] {
            m.remove(keys[gone]);
            assert_eq!(m.get(keys[gone]), None);
        }
        assert_eq!((m.get(keys[2]), m.get(keys[4])), (Some(2), Some(4)));
        assert_eq!(m.get_or_insert(keys[0], || 7), 7);
        assert_eq!(m.get(keys[0]), Some(7));
    }
}
