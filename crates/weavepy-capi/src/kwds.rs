//! The dictionaries of keywords that calls hand to C, which are used again.
//!
//! A function that parses its keywords from a dictionary is called with the
//! same names at each of its sites, so the dictionary of one call does for
//! the next with other values in it: nothing to allocate, hash, or register.
//! One that C kept, changed, or showed to Python stays what it is, and the
//! next call has a new one.

use weavepy_vm::object::{DictData, DictKey, Object};
use weavepy_vm::sync::{Rc, RefCell};

use crate::lock::GilMutex;
use crate::object::PyObject;

/// How many dictionaries wait for their next call, one for each place.
const SLOTS: usize = 64;

/// A dictionary, and what makes it that of the keywords `names`.
struct Spare {
    /// The tuple of the names, which its keys are, in order.
    names: Object,
    dict: Rc<RefCell<DictData>>,
    /// The dictionary's mirror, with a reference of our own.
    mirror: usize,
}

static SPARES: GilMutex<[Option<Spare>; SLOTS]> = GilMutex::new([const { None }; SLOTS]);

/// The keywords of a call under way, as C has them.
pub(crate) struct Kwds {
    mirror: *mut PyObject,
    /// What to keep it with, unless nothing is to be kept.
    of: Option<Spare>,
}

fn place(names: &[Object]) -> usize {
    let word = names.as_ptr() as usize;
    (word >> 4 ^ word >> 11) % SLOTS
}

impl Kwds {
    /// The dictionary of the keywords `names`, a tuple, with `values`.
    pub(crate) fn of(names: &Object, values: &[Object]) -> Self {
        let Object::Tuple(items) = names else {
            return Self::none();
        };
        if values.len() != items.len() {
            debug_assert!(false, "a value for each name");
            return Self::none();
        }
        let found = SPARES.lock().ok().and_then(|mut spares| {
            let slot = &mut spares[place(items)];
            if slot.as_ref().is_some_and(|s| s.names.is_same(names)) {
                slot.take()
            } else {
                None
            }
        });
        if let Some(spare) = found {
            {
                // (It has as many entries as names: see `drop`.)
                let mut d = spare.dict.borrow_mut();
                for (old, v) in d.values_mut().zip(values) {
                    *old = v.clone();
                }
            }
            return Self {
                mirror: spare.mirror as *mut PyObject,
                of: Some(spare),
            };
        }
        let mut d = DictData::default();
        for (k, v) in items.iter().zip(values) {
            d.insert(DictKey(k.clone()), v.clone());
        }
        // (A name given twice, as no call that Python makes does.)
        let keeps = d.len() == items.len();
        let dict = Rc::new(RefCell::new(d));
        let mirror = crate::object::into_owned(Object::Dict(dict.clone()));
        Self {
            mirror,
            of: keeps.then(|| Spare {
                names: names.clone(),
                dict,
                mirror: mirror as usize,
            }),
        }
    }

    /// Those of a call with none: a null pointer.
    pub(crate) fn none() -> Self {
        Self {
            mirror: std::ptr::null_mut(),
            of: None,
        }
    }

    #[inline]
    pub(crate) fn ptr(&self) -> *mut PyObject {
        self.mirror
    }
}

impl Drop for Kwds {
    fn drop(&mut self) {
        if self.mirror.is_null() {
            return;
        }
        let p = self.mirror;
        let Some(spare) = self.of.take() else {
            // SAFETY: our reference.
            unsafe { crate::object::Py_DecRef(p) };
            return;
        };
        // C has let go of it, and Python has never had it, or not any more:
        // the mirror's reference to it and ours are all.
        let own = unsafe { (*p).ob_refcnt } == 1
            && Rc::strong_count(&spare.dict) == 2
            && Rc::weak_count(&spare.dict) == 0;
        // (What it holds goes with nothing to show for it, or stays.)
        let quiet =
            own && weavepy_vm::vm_singletons::drop_shows_nothing(&Object::Dict(spare.dict.clone()));
        let same = quiet && {
            let d = spare.dict.borrow();
            let Object::Tuple(names) = &spare.names else {
                unreachable!("the names are a tuple");
            };
            d.len() == names.len()
                && (d.is_empty() || d.get_index_dense(0).is_some())
                && d.iter().zip(names.iter()).all(|((k, _), n)| k.0.is_same(n))
        };
        if !same {
            drop(spare);
            // SAFETY: our reference.
            unsafe { crate::object::Py_DecRef(p) };
            return;
        }
        // The boxes that C borrowed from it, then its values.
        crate::argparse::drop_tethered(p);
        crate::dictbox::forget_all(p);
        for v in spare.dict.borrow_mut().values_mut() {
            *v = Object::None;
        }
        let Object::Tuple(items) = &spare.names else {
            unreachable!("the names are a tuple");
        };
        let at = place(items);
        let old = match SPARES.lock() {
            Ok(mut spares) => spares[at].replace(spare),
            Err(()) => Some(spare),
        };
        if let Some(old) = old {
            // SAFETY: the reference that was kept with it.
            unsafe { crate::object::Py_DecRef(old.mirror as *mut PyObject) };
        }
    }
}
