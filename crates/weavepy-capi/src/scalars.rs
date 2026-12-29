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

use std::ffi::c_int;

use weavepy_vm::object::Object;
use weavepy_vm::sync::RefCell;

use crate::abstract_::BinOp;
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
        // (The product's top bits, which every bit of the number has a part
        // in: the low ones of 1/7 and 2/7, or of 0.1 and 0.2, are alike.)
        let h = bits.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut i = (h >> (self.slots.len().leading_zeros() + 1)) as usize & mask;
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
static SPARES: Stock<SPARES_KEPT> = Stock::new();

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
    if pre.body_size != BODY
        || !matches!(pre.obj, Object::Int(_) | Object::Float(_))
        || !pre.link.is_null()
    {
        return false;
    }
    SPARES.push(p)
}

/// An exact `int` of one digit or an exact `float`, as its C struct has it.
#[derive(Clone, Copy)]
pub(crate) enum Number {
    Int(i64),
    Float(f64),
}

/// The value of `p` when its type is `int` or `float` itself, whoever made
/// it: what CPython's own arithmetic reads. `None` for an integer of more
/// than one digit, a NaN (which has an identity for the VM), and anything
/// else.
///
/// # Safety
/// `p` must be a live object.
#[inline(always)]
pub(crate) unsafe fn number_of(p: *mut PyObject) -> Option<Number> {
    let ty = unsafe { (*p).ob_type };
    if std::ptr::eq(ty, types::PyLong_Type.as_ptr()) {
        let long = p.cast::<layout::PyLongObject>();
        let tag = unsafe { (*long).long_value.lv_tag };
        if tag >= 2 << layout::PYLONG_NON_SIZE_BITS {
            return None;
        }
        let digit = unsafe { *(&raw const (*long).long_value.ob_digit).cast::<layout::digit>() };
        // (The sign is 0, 1, or 2 for a value above, at, or below zero.)
        return Some(Number::Int((1 - (tag & 3) as i64) * i64::from(digit)));
    }
    if std::ptr::eq(ty, types::PyFloat_Type.as_ptr()) {
        let x = unsafe { (*p.cast::<layout::PyFloatObject>()).ob_fval };
        return (!x.is_nan()).then_some(Number::Float(x));
    }
    None
}

/// `a op b` of two small integers or floats, with a reference for the
/// caller. `None`, with nothing done, for other operands, and where the
/// general way has an error to raise or a NaN to make.
///
/// # Safety
/// `a` and `b` must be live objects.
#[inline]
pub(crate) unsafe fn binop(a: *mut PyObject, b: *mut PyObject, op: BinOp) -> Option<*mut PyObject> {
    let (x, y) = match unsafe { (number_of(a)?, number_of(b)?) } {
        (Number::Int(x), Number::Int(y)) => {
            // (Of 30 bits each: nothing here overflows.)
            return Some(mirror::int_out(match op {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::And => x & y,
                BinOp::Or => x | y,
                BinOp::Xor => x ^ y,
                BinOp::FloorDiv if y != 0 => x.div_euclid(y) - i64::from(y < 0 && x % y != 0),
                BinOp::Rem if y != 0 => {
                    let r = x % y;
                    if r != 0 && (r ^ y) < 0 {
                        r + y
                    } else {
                        r
                    }
                }
                BinOp::Rshift if y >= 0 => x >> y.min(63),
                BinOp::Lshift if (0..=32).contains(&y) => x << y,
                BinOp::TrueDiv if y != 0 => return Some(float_out(x as f64 / y as f64)),
                _ => return None,
            }));
        }
        (Number::Float(x), Number::Float(y)) => (x, y),
        (Number::Int(x), Number::Float(y)) => (x as f64, y),
        (Number::Float(x), Number::Int(y)) => (x, y as f64),
    };
    let r = match op {
        BinOp::Add => x + y,
        BinOp::Sub => x - y,
        BinOp::Mul => x * y,
        BinOp::TrueDiv if y != 0.0 => x / y,
        _ => return None,
    };
    (!r.is_nan()).then(|| float_out(r))
}

/// [`compare`] of two tuples by their items, as far as those are the same
/// objects, or are numbers, strings, `None`, or tuples of them. `None` for
/// anything else.
///
/// # Safety
/// `a` and `b` must be live objects.
pub(crate) unsafe fn compare_tuples(
    a: *mut PyObject,
    b: *mut PyObject,
    op: c_int,
    depth: usize,
) -> Option<bool> {
    let tuple =
        |p: *mut PyObject| unsafe { std::ptr::eq((*p).ob_type, types::PyTuple_Type.as_ptr()) };
    if depth == 0 || !tuple(a) || !tuple(b) {
        return None;
    }
    let (x, y) = unsafe { (crate::bare::pointers(a), crate::bare::pointers(b)) };
    let none = crate::singletons::none_ptr();
    for (&p, &q) in x.iter().zip(y) {
        if p.is_null() || q.is_null() {
            return None;
        }
        if p == q {
            continue;
        }
        let same = if p == none || q == none {
            let other = if p == none { q } else { p };
            if !unsafe { is_plain(other) } {
                return None;
            }
            false
        } else {
            unsafe { compare_items(p, q, 2, depth - 1) }?
        };
        if same {
            continue;
        }
        return match op {
            2 => Some(false),
            3 => Some(true),
            _ => unsafe { compare_items(p, q, op, depth - 1) },
        };
    }
    let (x, y) = (x.len(), y.len());
    Some(match op {
        0 => x < y,
        1 => x <= y,
        2 => x == y,
        3 => x != y,
        4 => x > y,
        5 => x >= y,
        _ => return None,
    })
}

/// Whether `p` is an exact string or number, which `None` never equals.
#[inline]
unsafe fn is_plain(p: *mut PyObject) -> bool {
    let ty = unsafe { (*p).ob_type };
    std::ptr::eq(ty, types::PyUnicode_Type.as_ptr()) || is_number_type(ty)
}

/// [`compare`] or [`compare_tuples`] of two items.
#[inline(never)]
unsafe fn compare_items(
    p: *mut PyObject,
    q: *mut PyObject,
    op: c_int,
    depth: usize,
) -> Option<bool> {
    unsafe { compare(p, q, op).or_else(|| compare_tuples(p, q, op, depth)) }
}

/// The answer of the comparison `op` (`Py_LT` and so on) of two small
/// integers or floats, or of two strings. `None` for anything else.
///
/// # Safety
/// `a` and `b` must be live objects.
#[inline(always)]
pub(crate) unsafe fn compare(a: *mut PyObject, b: *mut PyObject, op: c_int) -> Option<bool> {
    use std::cmp::Ordering;
    let string =
        |p: *mut PyObject| unsafe { std::ptr::eq((*p).ob_type, types::PyUnicode_Type.as_ptr()) };
    let order = if string(a) && string(b) {
        if a == b {
            return Some(matches!(op, 1 | 2 | 5));
        }
        let (x, y) = unsafe { (crate::peek::value_of(a)?, crate::peek::value_of(b)?) };
        let (Object::Str(x), Object::Str(y)) = (&*x, &*y) else {
            return None;
        };
        let (x, y): (&str, &str) = (x, y);
        match op {
            2 => return Some(x == y),
            3 => return Some(x != y),
            // (UTF-8 sorts as its characters do.)
            _ => x.cmp(y),
        }
    } else if string(a) || string(b) {
        // (A string and a number are never equal.)
        let (kind, other) = unsafe { ((*a).ob_type, (*b).ob_type) };
        return match op {
            2 | 3 if is_number_type(kind) || is_number_type(other) => Some(op == 3),
            _ => None,
        };
    } else {
        match unsafe { (number_of(a)?, number_of(b)?) } {
            (Number::Int(x), Number::Int(y)) => x.cmp(&y),
            // (No NaN is among them, and a digit is a float exactly.)
            (Number::Float(x), Number::Float(y)) => x.partial_cmp(&y)?,
            (Number::Int(x), Number::Float(y)) => (x as f64).partial_cmp(&y)?,
            (Number::Float(x), Number::Int(y)) => x.partial_cmp(&(y as f64))?,
        }
    };
    Some(match op {
        0 => order == Ordering::Less,
        1 => order != Ordering::Greater,
        2 => order == Ordering::Equal,
        3 => order != Ordering::Equal,
        4 => order == Ordering::Greater,
        5 => order != Ordering::Less,
        _ => return None,
    })
}
