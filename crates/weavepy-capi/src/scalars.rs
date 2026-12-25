//! The mirrors of `int` and `float` values.
//!
//! Numbers are what crosses the bridge most, and a mirror of one is as good
//! as another once its value is written: they all have one size, and one
//! that C has let go of is used for the next number, with nothing to
//! allocate, clear or register.
//!
//! A number that is an *argument* of a C call is pinned as well: the callee
//! may keep its pointer without a reference of its own, as CPython lets it
//! while the caller holds the object (see `mirror::ScalarPinKey`). The pins
//! have a table of their own here, keyed by the value, so that the same
//! number crosses as the same pointer.

use weavepy_vm::object::Object;
use weavepy_vm::sync::RefCell;

use crate::layout;
use crate::mirror::{self, prefix_of};
use crate::object::PyObject;
use crate::stock::Stock;
use crate::types;

/// The body of every number's mirror: room for the three digits of the
/// widest [`Object::Int`], which is more than a `float` needs.
pub(crate) const BODY: usize = 40;

/// How many unreferenced pins are kept before they are swept.
const PINS_KEPT: usize = 1 << 15;
/// How many blocks wait for their next number.
const SPARES_KEPT: usize = 1 << 15;

/// The pinned mirrors of the numbers of one type, by the bits of the value:
/// an open-addressed table with no removal but a sweep.
struct Pins {
    /// A power of two of `(bits, pointer)`, the pointer 0 in an empty slot.
    slots: Vec<(u64, usize)>,
    used: usize,
    /// The sweep comes when this many are used.
    limit: usize,
}

impl Pins {
    const fn new() -> Self {
        Pins {
            slots: Vec::new(),
            used: 0,
            limit: PINS_KEPT,
        }
    }

    /// The slot of `bits`, or the empty one where it would go.
    #[inline]
    fn slot(&mut self, bits: u64) -> &mut (u64, usize) {
        let mask = self.slots.len() - 1;
        let mut i = (bits.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as usize & mask;
        loop {
            let (key, p) = self.slots[i];
            if p == 0 || key == bits {
                return &mut self.slots[i];
            }
            i = (i + 1) & mask;
        }
    }

    /// Make room for one more: a table twice the size, or, at the limit, one
    /// without the pins C has no reference to, which are given back.
    #[cold]
    #[inline(never)]
    fn make_room(&mut self) -> Vec<usize> {
        let mut dead = Vec::new();
        let old = std::mem::take(&mut self.slots);
        let mut live = old;
        live.retain(|&(_, p)| p != 0);
        if live.len() >= self.limit {
            live.retain(|&(_, p)| {
                let held = unsafe { (*(p as *mut PyObject)).ob_refcnt } > 0;
                if !held {
                    dead.push(p);
                }
                held
            });
            self.limit = (live.len() * 2).max(PINS_KEPT);
        }
        self.slots = vec![(0, 0); ((live.len() + 1) * 4).next_power_of_two().max(64)];
        self.used = live.len();
        for (bits, p) in live {
            *self.slot(bits) = (bits, p);
        }
        dead
    }
}

/// Blocks that no one refers to.
static SPARES: Stock = Stock::new(SPARES_KEPT);

struct Numbers {
    ints: Pins,
    floats: Pins,
}

static NUMBERS: RefCell<Numbers> = RefCell::new(Numbers {
    ints: Pins::new(),
    floats: Pins::new(),
});

/// Whether `ty` is `int` or `float` itself.
#[inline]
pub(crate) fn is_number_type(ty: *mut types::PyTypeObject) -> bool {
    std::ptr::eq(ty, types::PyLong_Type.as_ptr()) || std::ptr::eq(ty, types::PyFloat_Type.as_ptr())
}

/// Write `value` into the spare block `p`, whose prefix is as it was made
/// but for the value.
#[inline]
unsafe fn renew(p: *mut PyObject, value: Object, pinned: bool) {
    unsafe {
        match &value {
            Object::Float(f) => {
                (*p).ob_type = types::PyFloat_Type.as_ptr();
                // (See `mirror::fill_body`.)
                (*(p as *mut layout::PyFloatObject)).ob_fval = weavepy_vm::object::untag_nan(*f);
            }
            _ => {
                (*p).ob_type = types::PyLong_Type.as_ptr();
                match value {
                    // One digit, as most have.
                    Object::Int(v) if v.unsigned_abs() >> layout::PYLONG_SHIFT == 0 => {
                        let long = p.cast::<layout::PyLongObject>();
                        (*long).long_value.lv_tag = match v.cmp(&0) {
                            std::cmp::Ordering::Equal => layout::PYLONG_SIGN_ZERO,
                            std::cmp::Ordering::Greater => {
                                (1 << layout::PYLONG_NON_SIZE_BITS) | layout::PYLONG_SIGN_POSITIVE
                            }
                            std::cmp::Ordering::Less => {
                                (1 << layout::PYLONG_NON_SIZE_BITS) | layout::PYLONG_SIGN_NEGATIVE
                            }
                        };
                        *(&raw mut (*long).long_value.ob_digit).cast::<layout::digit>() =
                            v.unsigned_abs() as layout::digit;
                    }
                    _ => mirror::fill_long(p, &value),
                }
            }
        }
        (*p).ob_refcnt = 1;
        let pre = prefix_of(p);
        // (The old value is a number too: there's nothing to drop.)
        std::ptr::write(std::ptr::addr_of_mut!((*pre).obj), value);
        (*pre).scalar_pinned = pinned;
    }
}

/// A mirror of `value`, an `Int` or a `Float`, with a reference for the
/// caller.
#[inline]
pub(crate) fn mint(value: Object) -> *mut PyObject {
    match SPARES.pop() {
        Some(p) => {
            unsafe { renew(p, value, false) };
            p
        }
        None => mirror::mirror_out_unpinned(value),
    }
}

/// The pinned mirror of `value`, an `Int` or a `Float`, with a reference for
/// the caller.
pub(crate) fn lend(value: Object) -> *mut PyObject {
    let (bits, float) = match &value {
        Object::Int(i) => (*i as u64, false),
        Object::Float(f) => (f.to_bits(), true),
        _ => return mirror::mirror_out_unpinned(value),
    };
    let Ok(mut guard) = NUMBERS.try_borrow_mut() else {
        return mint(value);
    };
    let n = &mut *guard;
    let pins = if float { &mut n.floats } else { &mut n.ints };
    let mut dead = Vec::new();
    if pins.used * 2 >= pins.slots.len() {
        dead = pins.make_room();
    }
    let slot = pins.slot(bits);
    if slot.1 != 0 {
        let p = slot.1 as *mut PyObject;
        unsafe { crate::object::Py_IncRef(p) };
        return p;
    }
    dead.retain(|&p| !SPARES.push(p as *mut PyObject));
    let p = match SPARES.pop() {
        Some(p) => {
            unsafe { renew(p, value, true) };
            p
        }
        None => {
            let p = mirror::mirror_out_unpinned(value);
            unsafe { (*prefix_of(p)).scalar_pinned = true };
            p
        }
    };
    *slot = (bits, p as usize);
    pins.used += 1;
    drop(guard);
    for p in dead {
        let p = p as *mut PyObject;
        unsafe {
            (*prefix_of(p)).scalar_pinned = false;
            mirror::free_mirror(p);
        }
    }
    p
}

/// The value of `p`, a mirror of a number that only the caller refers to, who
/// gives it up: the block is kept as [`keep`] keeps one. `None` leaves `p` as
/// it was.
///
/// # Safety
/// As [`keep`]'s, but for the one reference.
#[inline]
pub(crate) unsafe fn take(p: *mut PyObject) -> Option<Object> {
    let pre = unsafe { &*prefix_of(p) };
    if pre.scalar_pinned {
        return None;
    }
    let value = match &pre.obj {
        Object::Int(i) => Object::Int(*i),
        Object::Float(f) => Object::Float(*f),
        _ => return None,
    };
    if !unsafe { keep(p) } {
        return None;
    }
    unsafe { (*p).ob_refcnt = 0 };
    Some(value)
}

/// A number for C to own, as [`crate::object::into_owned`] makes it.
#[inline]
pub(crate) fn float_out(value: f64) -> *mut PyObject {
    if mirror::arg_pin_active() {
        lend(Object::Float(value))
    } else {
        mint(Object::Float(value))
    }
}

/// Keep `p`, the unpinned mirror of a number that C has let go of, for
/// another number. False if it has to be freed.
///
/// # Safety
/// `p` must be one of the bridge's own mirrors with no reference left, and
/// not be used afterwards if this returns true.
#[inline]
pub(crate) unsafe fn keep(p: *mut PyObject) -> bool {
    let pre = unsafe { &*prefix_of(p) };
    if pre.alloc_size != mirror::PREFIX_SIZE + BODY
        || !matches!(pre.obj, Object::Int(_) | Object::Float(_))
        || pre.destructor.is_some()
        || !pre.user_data.is_null()
    {
        return false;
    }
    SPARES.push(p)
}

/// Let go of `p`, which C has no reference to, if it's the mirror of a
/// number: false, with nothing done, for anything else. A pinned one stays.
///
/// # Safety
/// `p` must be an object whose count has reached zero, and not be used
/// afterwards if this returns true.
#[inline]
pub(crate) unsafe fn release(p: *mut PyObject) -> bool {
    if !is_number_type(unsafe { (*p).ob_type })
        || !crate::object::is_weavepy_owned(p)
        || mirror::watch_enabled()
    {
        return false;
    }
    crate::argparse::drop_tethered(p);
    if !unsafe { (*prefix_of(p)).scalar_pinned } && !unsafe { keep(p) } {
        unsafe { mirror::free_mirror(p) };
    }
    true
}
