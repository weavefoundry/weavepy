//! A map from an object's address to one word about it, read without a
//! lock.
//!
//! The few objects that have something the rest don't (an instance's C body)
//! would otherwise pay for a word in every object, or for a lock and a hash
//! at each lookup. The table has a word for each 64 bytes of the address
//! space that has ever held such an object, in three levels, so a lookup is
//! three loads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Address bits the table covers; an address past them goes to a locked
/// map.
const ADDR_BITS: u32 = 48;
/// Two keys are at least this many bytes apart (as a power of two).
const UNIT_BITS: u32 = 6;
const LEAF_BITS: u32 = 20;
const MID_BITS: u32 = 14;
const LEAF_LEN: usize = 1 << (LEAF_BITS - UNIT_BITS);
const MID_LEN: usize = 1 << MID_BITS;
const ROOT_LEN: usize = 1 << (ADDR_BITS - LEAF_BITS - MID_BITS);

type Leaf = [AtomicUsize; LEAF_LEN];
type Mid = [AtomicPtr<Leaf>; MID_LEN];

/// The bytes two keys of a [`PtrMap`] must be apart.
pub(crate) const KEY_SPACING: usize = 1 << UNIT_BITS;

/// Words by address, `0` for an address with none.
///
/// The keys are addresses in objects of at least [`KEY_SPACING`] bytes, at
/// one offset in each, so no two live ones share a unit. A leaf (128 KiB,
/// its untouched pages never backed) is allocated for each 1 MiB of address
/// space a key has ever been in, and is kept.
pub(crate) struct PtrMap {
    root: [AtomicPtr<Mid>; ROOT_LEN],
    far: Mutex<Option<HashMap<usize, usize>>>,
}

#[inline]
fn split(p: usize) -> (usize, usize, usize) {
    (
        p >> (LEAF_BITS + MID_BITS),
        (p >> LEAF_BITS) & (MID_LEN - 1),
        (p >> UNIT_BITS) & (LEAF_LEN - 1),
    )
}

#[inline]
fn fits(p: usize) -> bool {
    p as u64 >> ADDR_BITS == 0
}

/// Allocate a zeroed `T` for `slot`, or return the one another thread put
/// there first.
fn fill<T>(slot: &AtomicPtr<T>) -> *mut T {
    let layout = std::alloc::Layout::new::<T>();
    // SAFETY: `T` is an array of atomics, valid zeroed and not empty.
    let fresh = unsafe { std::alloc::alloc_zeroed(layout) }.cast::<T>();
    assert!(!fresh.is_null(), "pointer table allocation failed");
    match slot.compare_exchange(
        std::ptr::null_mut(),
        fresh,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => fresh,
        Err(theirs) => {
            // SAFETY: just allocated with this layout, and never shared.
            unsafe { std::alloc::dealloc(fresh.cast::<u8>(), layout) };
            theirs
        }
    }
}

impl PtrMap {
    // (For a static: the table is never on a stack.)
    #[allow(clippy::large_stack_arrays)]
    pub(crate) const fn new() -> Self {
        Self {
            root: [const { AtomicPtr::new(std::ptr::null_mut()) }; ROOT_LEN],
            far: Mutex::new(None),
        }
    }

    #[inline]
    pub(crate) fn get(&self, p: usize) -> usize {
        if !fits(p) {
            return self.far_get(p);
        }
        let (root, mid, unit) = split(p);
        let m = self.root[root].load(Ordering::Acquire);
        if m.is_null() {
            return 0;
        }
        // SAFETY: a published level is never freed.
        let l = unsafe { &*m }[mid].load(Ordering::Acquire);
        if l.is_null() {
            return 0;
        }
        // SAFETY: as above.
        let leaf = unsafe { &*l };
        leaf[unit].load(Ordering::Acquire)
    }

    pub(crate) fn set(&self, p: usize, word: usize) {
        if !fits(p) {
            let mut far = self.far.lock().unwrap_or_else(|e| e.into_inner());
            let far = far.get_or_insert_with(HashMap::new);
            if word == 0 {
                far.remove(&p);
            } else {
                far.insert(p, word);
            }
            return;
        }
        let (root, mid, unit) = split(p);
        let mut m = self.root[root].load(Ordering::Acquire);
        if m.is_null() {
            m = fill(&self.root[root]);
        }
        // SAFETY: a published level is never freed.
        let slot = &unsafe { &*m }[mid];
        let mut l = slot.load(Ordering::Acquire);
        if l.is_null() {
            l = fill(slot);
        }
        // SAFETY: as above.
        let leaf = unsafe { &*l };
        leaf[unit].store(word, Ordering::Release);
    }

    #[cold]
    fn far_get(&self, p: usize) -> usize {
        let far = self.far.lock().unwrap_or_else(|e| e.into_inner());
        far.as_ref()
            .and_then(|far| far.get(&p).copied())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_by_address() {
        static MAP: PtrMap = PtrMap::new();
        let keys: Vec<usize> = (0..5000)
            .map(|i| 0x7f12_3456_0011 + i * 96)
            .chain([0x11, 0x1_0011, (1 << 47) + 5])
            .collect();
        for (i, &k) in keys.iter().enumerate() {
            assert_eq!(MAP.get(k), 0);
            MAP.set(k, i + 1);
        }
        for (i, &k) in keys.iter().enumerate() {
            assert_eq!(MAP.get(k), i + 1);
        }
        MAP.set(keys[7], 0);
        assert_eq!((MAP.get(keys[7]), MAP.get(keys[8])), (0, 9));
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn addresses_past_the_table() {
        static MAP: PtrMap = PtrMap::new();
        let k = 1usize << 60;
        assert_eq!(MAP.get(k), 0);
        MAP.set(k, 3);
        assert_eq!(MAP.get(k), 3);
        MAP.set(k, 0);
        assert_eq!(MAP.get(k), 0);
    }
}
