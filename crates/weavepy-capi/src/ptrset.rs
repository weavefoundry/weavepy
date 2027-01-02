//! Tables keyed by a C pointer, read on every crossing of the bridge.
//!
//! Each object that goes to C or comes back is classified by its address
//! (is it one of ours?) and by its type's address (does the type keep its
//! instances inline, was it readied, ...). A crossing asks several of these
//! questions, so the answers come from two structures that are read without a
//! lock:
//!
//! * [`PtrBits`], a set of addresses kept as a bitmap in a three-level table;
//! * [`TypeTable`], an open-addressed table of the few hundred type pointers
//!   a program has, which only grows.

use std::collections::HashSet;
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Address bits covered by the table; every user-space address fits on the
/// 64-bit targets we run on. An address past them goes to a locked set.
const ADDR_BITS: u32 = 48;
const LEAF_BITS: u32 = 20;
const MID_BITS: u32 = 14;
const MID_LEN: usize = 1 << MID_BITS;
const ROOT_LEN: usize = 1 << (ADDR_BITS - LEAF_BITS - MID_BITS);
/// One bit for each 8 bytes of a leaf's 1 MiB.
const LEAF_WORDS: usize = 1 << (LEAF_BITS - 3 - 6);

type Leaf = [AtomicU64; LEAF_WORDS];
type Mid = [AtomicPtr<Leaf>; MID_LEN];

/// A set of 8-byte-aligned addresses.
///
/// A leaf (16 KiB) is allocated for each 1 MiB of address space the set has
/// ever held a member in, and is kept.
pub struct PtrBits {
    root: [AtomicPtr<Mid>; ROOT_LEN],
    /// Members that don't fit the table: an address past 2^48, or one that
    /// isn't a multiple of 8.
    odd: Mutex<Option<HashSet<usize>>>,
    odd_count: AtomicUsize,
}

#[inline]
fn fits(p: usize) -> bool {
    (p >> ADDR_BITS) == 0 && p.trailing_zeros() >= 3
}

#[inline]
fn split(p: usize) -> (usize, usize, usize, u64) {
    (
        p >> (LEAF_BITS + MID_BITS),
        (p >> LEAF_BITS) & (MID_LEN - 1),
        (p >> 9) & (LEAF_WORDS - 1),
        1u64 << ((p >> 3) & 63),
    )
}

/// Allocate a zeroed `T` for `slot`, or return the one another thread put
/// there first.
fn fill<T>(slot: &AtomicPtr<T>) -> *mut T {
    let layout = std::alloc::Layout::new::<T>();
    let fresh = unsafe { std::alloc::alloc_zeroed(layout) } as *mut T;
    assert!(!fresh.is_null(), "pointer table allocation failed");
    match slot.compare_exchange(
        std::ptr::null_mut(),
        fresh,
        Ordering::AcqRel,
        Ordering::Acquire,
    ) {
        Ok(_) => fresh,
        Err(theirs) => {
            unsafe { std::alloc::dealloc(fresh as *mut u8, layout) };
            theirs
        }
    }
}

impl PtrBits {
    // (For a static: the table is never on a stack.)
    #[allow(clippy::large_stack_arrays)]
    pub const fn new() -> Self {
        Self {
            root: [const { AtomicPtr::new(std::ptr::null_mut()) }; ROOT_LEN],
            odd: Mutex::new(None),
            odd_count: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn leaf(&self, p: usize) -> Option<&Leaf> {
        let (root, mid, _, _) = split(p);
        let m = self.root[root].load(Ordering::Acquire);
        if m.is_null() {
            return None;
        }
        let l = unsafe { &*m }[mid].load(Ordering::Acquire);
        if l.is_null() {
            return None;
        }
        Some(unsafe { &*l })
    }

    #[inline]
    pub fn contains(&self, p: usize) -> bool {
        if !fits(p) {
            return self.odd_contains(p);
        }
        match self.leaf(p) {
            Some(leaf) => {
                let (_, _, word, bit) = split(p);
                leaf[word].load(Ordering::Relaxed) & bit != 0
            }
            None => false,
        }
    }

    #[inline]
    pub fn insert(&self, p: usize) {
        if !fits(p) {
            self.odd_insert(p);
            return;
        }
        let (root, mid, word, bit) = split(p);
        let mut m = self.root[root].load(Ordering::Acquire);
        if m.is_null() {
            m = fill(&self.root[root]);
        }
        let slot = &unsafe { &*m }[mid];
        let mut l = slot.load(Ordering::Acquire);
        if l.is_null() {
            l = fill(slot);
        }
        let leaf = unsafe { &*l };
        leaf[word].fetch_or(bit, Ordering::Relaxed);
    }

    #[inline]
    pub fn remove(&self, p: usize) {
        if !fits(p) {
            self.odd_remove(p);
            return;
        }
        if let Some(leaf) = self.leaf(p) {
            let (_, _, word, bit) = split(p);
            leaf[word].fetch_and(!bit, Ordering::Relaxed);
        }
    }

    #[cold]
    fn odd_contains(&self, p: usize) -> bool {
        self.odd_count.load(Ordering::Acquire) != 0
            && self
                .odd
                .lock()
                .is_ok_and(|g| g.as_ref().is_some_and(|s| s.contains(&p)))
    }

    #[cold]
    fn odd_insert(&self, p: usize) {
        if let Ok(mut g) = self.odd.lock() {
            if g.get_or_insert_with(HashSet::new).insert(p) {
                self.odd_count.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    #[cold]
    fn odd_remove(&self, p: usize) {
        if let Ok(mut g) = self.odd.lock() {
            if g.as_mut().is_some_and(|s| s.remove(&p)) {
                self.odd_count.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

impl Default for PtrBits {
    fn default() -> Self {
        Self::new()
    }
}

struct TypeSlot {
    key: AtomicUsize,
    flags: AtomicUsize,
    data: AtomicUsize,
}

struct TypeSlots {
    /// A power of two.
    slots: Box<[TypeSlot]>,
    used: AtomicUsize,
}

impl TypeSlots {
    fn with_capacity(n: usize) -> Self {
        Self {
            slots: (0..n)
                .map(|_| TypeSlot {
                    key: AtomicUsize::new(0),
                    flags: AtomicUsize::new(0),
                    data: AtomicUsize::new(0),
                })
                .collect(),
            used: AtomicUsize::new(0),
        }
    }

    /// The slot that holds `key`, or the empty one where it would go.
    #[inline]
    fn slot(&self, key: usize) -> &TypeSlot {
        let mask = self.slots.len() - 1;
        let mut i = (key >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        loop {
            let s = &self.slots[i & mask];
            let k = s.key.load(Ordering::Acquire);
            if k == key || k == 0 {
                return s;
            }
            i += 1;
        }
    }
}

/// Flags and one word of data for each type pointer the bridge knows.
///
/// Types registered with the bridge live as long as the process, so entries
/// are only ever added. A table that has filled up is copied into a larger
/// one, and stays allocated for a thread that may still be reading it.
pub struct TypeTable {
    current: AtomicPtr<TypeSlots>,
    write: Mutex<()>,
}

impl TypeTable {
    pub const fn new() -> Self {
        Self {
            current: AtomicPtr::new(std::ptr::null_mut()),
            write: Mutex::new(()),
        }
    }

    /// The flags recorded for `ty` (0 when there are none) and its data.
    #[inline]
    pub fn get(&self, ty: usize) -> (usize, usize) {
        let t = self.current.load(Ordering::Acquire);
        if t.is_null() || ty == 0 {
            return (0, 0);
        }
        let s = unsafe { &*t }.slot(ty);
        if s.key.load(Ordering::Relaxed) == ty {
            let flags = s.flags.load(Ordering::Acquire);
            (flags, s.data.load(Ordering::Relaxed))
        } else {
            (0, 0)
        }
    }

    #[inline]
    pub fn flags(&self, ty: usize) -> usize {
        self.get(ty).0
    }

    /// Add `flags` to those of `ty`, with its data when one is given.
    /// Returns whether any of them is new.
    pub fn add(&self, ty: usize, flags: usize, data: Option<usize>) -> bool {
        if ty == 0 {
            return false;
        }
        let _g = self
            .write
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut t = self.current.load(Ordering::Acquire);
        if t.is_null()
            || unsafe { &*t }.used.load(Ordering::Relaxed) * 2 >= unsafe { &*t }.slots.len()
        {
            let len = if t.is_null() {
                512
            } else {
                unsafe { &*t }.slots.len() * 2
            };
            let bigger = TypeSlots::with_capacity(len);
            if !t.is_null() {
                for s in &unsafe { &*t }.slots {
                    let k = s.key.load(Ordering::Relaxed);
                    if k != 0 {
                        let n = bigger.slot(k);
                        n.data
                            .store(s.data.load(Ordering::Relaxed), Ordering::Relaxed);
                        n.flags
                            .store(s.flags.load(Ordering::Relaxed), Ordering::Relaxed);
                        n.key.store(k, Ordering::Relaxed);
                        bigger.used.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            t = Box::into_raw(Box::new(bigger));
            self.current.store(t, Ordering::Release);
        }
        let table = unsafe { &*t };
        let s = table.slot(ty);
        if let Some(d) = data {
            s.data.store(d, Ordering::Relaxed);
        }
        let old = s.flags.fetch_or(flags, Ordering::AcqRel);
        if s.key.load(Ordering::Relaxed) == 0 {
            s.key.store(ty, Ordering::Release);
            table.used.fetch_add(1, Ordering::Relaxed);
        }
        old & flags != flags
    }
}

impl Default for TypeTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether the environment variable `$name` is set, looked up once.
///
/// The bridge's diagnostics hang on such variables, and `getenv` takes a lock
/// and walks the environment.
#[macro_export]
macro_rules! env_flag {
    ($name:literal) => {{
        static ON: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        match ON.load(std::sync::atomic::Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => $crate::ptrset::read_env_flag($name, &ON),
        }
    }};
}

#[cold]
pub fn read_env_flag(name: &str, cell: &std::sync::atomic::AtomicU8) -> bool {
    let on = std::env::var_os(name).is_some();
    cell.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    on
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_bits_hold_what_was_put_in() {
        let set: Box<PtrBits> = Box::default();
        let mut all = Vec::new();
        for i in 0..2000usize {
            all.push(0x7f00_0000_0000 + i * 24_592);
            all.push(0x10_0000 + i * 8);
        }
        // One past the table's range, and one that isn't aligned.
        all.push(1 << 50);
        all.push(0x1003);
        for &p in &all {
            assert!(!set.contains(p));
        }
        for &p in &all {
            set.insert(p);
            set.insert(p);
        }
        for &p in &all {
            assert!(set.contains(p));
            assert!(!set.contains(p + (1 << 40)));
        }
        for &p in all.iter().step_by(2) {
            set.remove(p);
        }
        for (i, &p) in all.iter().enumerate() {
            assert_eq!(set.contains(p), i % 2 == 1);
        }
        assert!(!set.contains(0));
    }

    #[test]
    fn type_table_grows_and_keeps_its_flags() {
        let t = TypeTable::new();
        assert_eq!(t.get(16), (0, 0));
        for i in 1..5000usize {
            assert!(t.add(i * 16, 1 << (i % 3), None));
        }
        assert!(t.add(16, 8, Some(77)));
        assert!(!t.add(16, 8, None));
        assert_eq!(t.get(16), (2 | 8, 77));
        for i in 2..5000usize {
            assert_eq!(t.flags(i * 16), 1 << (i % 3));
        }
        assert_eq!(t.flags(5000 * 16), 0);
        assert_eq!(t.flags(0), 0);
    }
}
