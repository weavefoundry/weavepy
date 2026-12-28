//! Which struct C has for an object.
//!
//! `x is y` in compiled code compares two pointers, so an object that C has
//! has to cross again as the struct that it has already. An instance knows
//! its own; what the other kinds have is looked up here by the address of
//! their value, which is no other's for as long as the struct holds it.

use weavepy_vm::object::Object;
use weavepy_vm::sync::Rc;

use crate::lock::GilMutex;
use crate::object::{PyObject, Py_IncRef};

/// Addresses of the VM's values, and of a struct for each.
///
/// Every list and function that crosses goes in one and out again, so it is
/// the least that a hash table can be: pairs in a row, one with an address of
/// zero being free, each no further from its place than what came before it
/// made necessary.
pub(crate) struct Table(GilMutex<Slots>);

struct Slots {
    /// A power of two of them, no more than half in use; or none.
    slots: Vec<(usize, usize)>,
    used: usize,
}

/// As many as a table has at the least, once it has any.
const LEAST: usize = 64;

impl Slots {
    #[inline]
    fn home(&self, key: usize) -> usize {
        let h = ((key >> 4) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // (The high bits are the best mixed.)
        (h >> 32) as usize & (self.slots.len() - 1)
    }

    /// Where `key` is, or the free slot where it would go.
    #[inline]
    fn find(&self, key: usize) -> usize {
        let last = self.slots.len() - 1;
        let mut at = self.home(key);
        loop {
            // SAFETY: `last` is the last slot there is, and all ones.
            let there = unsafe { self.slots.get_unchecked(at) }.0;
            if there == key || there == 0 {
                return at;
            }
            at = (at + 1) & last;
        }
    }

    #[inline]
    fn get(&self, key: usize) -> usize {
        if self.used == 0 {
            return 0;
        }
        // SAFETY: a slot, as `find` has it.
        unsafe { self.slots.get_unchecked(self.find(key)) }.1
    }

    #[inline]
    fn put(&mut self, key: usize, p: usize) {
        if (self.used + 1) * 2 > self.slots.len() {
            self.resize((self.slots.len() * 2).max(LEAST));
        }
        let at = self.find(key);
        // SAFETY: as in `get`.
        let slot = unsafe { self.slots.get_unchecked_mut(at) };
        self.used += usize::from(slot.0 == 0);
        *slot = (key, p);
    }

    #[cold]
    #[inline(never)]
    fn resize(&mut self, to: usize) {
        let old = std::mem::replace(&mut self.slots, vec![(0, 0); to]);
        for (key, p) in old {
            if key != 0 {
                let at = self.find(key);
                self.slots[at] = (key, p);
            }
        }
    }

    /// Take `key` out, if `p` is what it has.
    #[inline]
    fn take(&mut self, key: usize, p: usize) {
        if self.used == 0 {
            return;
        }
        let mut free = self.find(key);
        // SAFETY (here and below): `find` answers with a slot, and `last` is
        // the last one there is, and all ones.
        if unsafe { *self.slots.get_unchecked(free) } != (key, p) {
            return;
        }
        // Whoever is further from home than from here moves up.
        let last = self.slots.len() - 1;
        let mut at = free;
        loop {
            at = (at + 1) & last;
            let next = unsafe { *self.slots.get_unchecked(at) };
            if next.0 == 0 {
                break;
            }
            let from_home = at.wrapping_sub(self.home(next.0)) & last;
            if from_home >= at.wrapping_sub(free) & last {
                unsafe { *self.slots.get_unchecked_mut(free) = next };
                free = at;
            }
        }
        unsafe { *self.slots.get_unchecked_mut(free) = (0, 0) };
        self.used -= 1;
        if self.slots.len() > LEAST && self.used * 16 < self.slots.len() {
            self.resize((self.slots.len() / 4).max(LEAST));
        }
    }
}

impl Table {
    pub(crate) const fn new() -> Self {
        Self(GilMutex::new(Slots {
            slots: Vec::new(),
            used: 0,
        }))
    }

    /// Call `f`, which runs nothing but its own few lines, with the slots.
    #[inline(always)]
    fn with<R>(&self, f: impl FnOnce(&mut Slots) -> R) -> Option<R> {
        if let Some(slots) = self.0.alone() {
            // SAFETY: only the thread with the GIL is here, and `f` doesn't
            // come back.
            return Some(f(unsafe { &mut *slots }));
        }
        self.0.lock().ok().map(|mut t| f(&mut t))
    }

    /// The struct of the value at `key`, or 0.
    #[inline]
    pub(crate) fn get(&self, key: usize) -> usize {
        self.with(|t| t.get(key)).unwrap_or(0)
    }

    /// A new reference to the struct of the value at `key`.
    #[inline]
    pub(crate) fn again(&self, key: usize) -> Option<*mut PyObject> {
        let p = self.get(key) as *mut PyObject;
        if p.is_null() {
            return None;
        }
        // SAFETY: a struct leaves its table before it's freed.
        unsafe { Py_IncRef(p) };
        Some(p)
    }

    /// The value at `key` has the struct `p` from now on.
    #[inline]
    pub(crate) fn put(&self, key: usize, p: *mut PyObject) {
        self.with(|t| t.put(key, p as usize));
    }

    /// The struct `p` goes: the value at `key`, if it was that one's, has none.
    #[inline]
    pub(crate) fn take(&self, key: usize, p: *mut PyObject) {
        self.with(|t| t.take(key, p as usize));
    }

    /// Whether there's nothing in it.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().is_ok_and(|t| t.used == 0)
    }

    /// Call `f`, which may not come back here, with each struct.
    pub(crate) fn each(&self, mut f: impl FnMut(*mut PyObject)) {
        if let Ok(t) = self.0.lock() {
            for &(key, p) in &t.slots {
                if key != 0 {
                    f(p as *mut PyObject);
                }
            }
        }
    }
}

/// The structs of what has no table of its own.
static OTHERS: Table = Table::new();

/// The address that [`OTHERS`] has `obj` under, if that is the place for it.
#[inline]
fn key_of(obj: &Object) -> Option<usize> {
    #[inline(always)]
    fn at<T: ?Sized>(rc: &Rc<T>) -> usize {
        Rc::as_ptr(rc).cast::<u8>() as usize
    }
    Some(match obj {
        Object::Function(rc) => at(rc),
        Object::BoundMethod(rc) => at(rc),
        Object::Iter(rc) => at(rc),
        Object::LazyIter(rc) => at(rc),
        Object::Generator(rc) | Object::Coroutine(rc) | Object::AsyncGenerator(rc) => at(rc),
        Object::AsyncGenAwait(rc) => at(rc),
        Object::Cell(rc) => at(rc),
        Object::Range(rc) => at(rc),
        Object::File(rc) => at(rc),
        Object::StaticMethod(rc) | Object::ClassMethod(rc) => at(rc),
        Object::SlotDescriptor(rc) => at(rc),
        Object::Frame(rc) => at(rc),
        Object::Traceback(rc) => at(rc),
        Object::MemoryView(rc) => at(rc),
        // (A dictionary, a namespace that has it for its attributes, and a view
        // of either share the one value: an address is even.)
        Object::Dict(rc) => at(rc),
        Object::MappingProxy(rc) => at(rc) | 1,
        Object::SimpleNamespace(rc) => at(rc) | 2,
        Object::MappingProxyObj(rc) => at(rc),
        Object::DictView(rc) => at(rc),
        // (The empty one has the one struct.)
        Object::Tuple(t) if !t.is_empty() => {
            weavepy_vm::object::SharedTuple::as_ptr(t).cast::<u8>() as usize
        }
        _ => return None,
    })
}

/// A new reference to the struct that C has for `obj`, one of the kinds that
/// have no table of their own.
#[inline]
pub(crate) fn again(obj: &Object) -> Option<*mut PyObject> {
    OTHERS.again(key_of(obj)?)
}

/// `p` is the struct of `obj` from now on.
#[inline]
pub(crate) fn note(obj: &Object, p: *mut PyObject) {
    if let Some(key) = key_of(obj) {
        OTHERS.put(key, p);
    }
}

/// The struct `p` lets go of `obj`.
#[inline]
pub(crate) fn forget(obj: &Object, p: *mut PyObject) {
    if let Some(key) = key_of(obj) {
        OTHERS.take(key, p);
    }
}
