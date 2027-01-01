//! Sums, differences, products and shifts of ints past 128 bits, worked out
//! on the stack.
//!
//! The big-integer library builds each result in a vector that it grows as
//! it goes, and the steps around it copied the operands, tried the value as
//! a machine int, and boxed it: three allocations and some 900 instructions
//! for the sum of two 256-bit ints. Here the 64-bit digits are read where
//! they lie, the result is written to an array, and it then takes the box of
//! a temporary operand (`(a + b) * c`) or one of its own.

use crate::object::Object;
use crate::sync::Rc;
use crate::BinOpKind;
use num_bigint::{BigInt, Sign};
use std::mem::MaybeUninit;

/// The most 64-bit digits an operand of a sum, a difference or a shift has.
const MOST: usize = 32;

/// The most digits a factor has. (The work of wider ones is all in the
/// product, which the library does in assembly.)
const FACTOR: usize = 8;

/// The room for a result: a shift by up to `MOST` digits.
const ROOM: usize = 2 * MOST + 2;

type Digits<const N: usize> = [MaybeUninit<u64>; N];

/// `o`'s magnitude written to `into`, least significant digit first: how
/// many digits, and whether it's negative. `None` for an int of more digits
/// than `most` and for anything that is no exact int.
#[inline(always)]
fn load<const N: usize>(o: &Object, into: &mut Digits<N>, most: usize) -> Option<(usize, bool)> {
    match o {
        Object::Int(i) => {
            into[0].write(i.unsigned_abs());
            Some((usize::from(*i != 0), *i < 0))
        }
        Object::Long(x) => {
            let digits = x.iter_u64_digits();
            let len = digits.len();
            if len > most.min(N) {
                return None;
            }
            for (to, d) in into.iter_mut().zip(digits) {
                to.write(d);
            }
            Some((len, x.sign() == Sign::Minus))
        }
        _ => None,
    }
}

/// The digits that `load` or an operation wrote.
///
/// # Safety
/// The first `len` are written.
#[inline(always)]
unsafe fn written(digits: &[MaybeUninit<u64>], len: usize) -> &[u64] {
    debug_assert!(len <= digits.len());
    // SAFETY: the caller's contract.
    unsafe { std::slice::from_raw_parts(digits.as_ptr().cast(), len) }
}

/// The sum of two magnitudes, `a` the longer: its length.
#[inline]
fn sum(a: &[u64], b: &[u64], out: &mut Digits<ROOM>) -> usize {
    let mut carry = false;
    let (low, high) = a.split_at(b.len());
    for ((to, &x), &y) in out.iter_mut().zip(low).zip(b) {
        let (r, c1) = x.overflowing_add(y);
        let (r, c2) = r.overflowing_add(u64::from(carry));
        to.write(r);
        carry = c1 | c2;
    }
    for (to, &x) in out[b.len()..].iter_mut().zip(high) {
        let (r, c) = x.overflowing_add(u64::from(carry));
        to.write(r);
        carry = c;
    }
    out[a.len()].write(u64::from(carry));
    a.len() + usize::from(carry)
}

/// The difference of two magnitudes, `a` the greater: its length, with any
/// zeros at the top.
#[inline]
fn difference(a: &[u64], b: &[u64], out: &mut Digits<ROOM>) -> usize {
    let mut borrow = false;
    let (low, high) = a.split_at(b.len());
    for ((to, &x), &y) in out.iter_mut().zip(low).zip(b) {
        let (r, c1) = x.overflowing_sub(y);
        let (r, c2) = r.overflowing_sub(u64::from(borrow));
        to.write(r);
        borrow = c1 | c2;
    }
    for (to, &x) in out[b.len()..].iter_mut().zip(high) {
        let (r, c) = x.overflowing_sub(u64::from(borrow));
        to.write(r);
        borrow = c;
    }
    debug_assert!(!borrow, "the greater is first");
    a.len()
}

/// Whether the magnitude `a` is less than `b`.
#[inline]
fn less(a: &[u64], b: &[u64]) -> bool {
    a.len() < b.len() || (a.len() == b.len() && a.iter().rev().lt(b.iter().rev()))
}

/// The product of two magnitudes that aren't zero: its length, perhaps with
/// a zero at the top.
#[inline]
fn product(a: &[u64], b: &[u64], out: &mut Digits<ROOM>) -> usize {
    let wide = |x: u64, y: u64, held: u64, carry: u64| {
        let r = u128::from(x) * u128::from(y) + u128::from(held) + u128::from(carry);
        (r as u64, (r >> 64) as u64)
    };
    let len = a.len() + b.len();
    for (j, &y) in b.iter().enumerate() {
        let mut carry = 0;
        for (i, &x) in a.iter().enumerate() {
            // SAFETY: the first row writes `a.len()` digits and each one
            // after it the digit above, so that every digit read below was
            // written by the row before.
            let held = if j == 0 {
                0
            } else {
                unsafe { out[i + j].assume_init() }
            };
            let (low, high) = wide(x, y, held, carry);
            out[i + j].write(low);
            carry = high;
        }
        out[a.len() + j].write(carry);
    }
    len
}

/// `a << by`: its length, perhaps with a zero at the top.
#[inline]
fn left(a: &[u64], by: usize, out: &mut Digits<ROOM>) -> usize {
    let (whole, bits) = (by / 64, (by % 64) as u32);
    for to in &mut out[..whole] {
        to.write(0);
    }
    let mut carry = 0;
    for (to, &x) in out[whole..].iter_mut().zip(a) {
        let wide = u128::from(x) << bits;
        to.write(wide as u64 | carry);
        carry = (wide >> 64) as u64;
    }
    out[whole + a.len()].write(carry);
    whole + a.len() + 1
}

/// `a >> by` rounded down in magnitude, and one more where `up` (a negative
/// int's) and a bit was lost: its length, perhaps with zeros at the top.
#[inline]
fn right(a: &[u64], by: usize, up: bool, out: &mut Digits<ROOM>) -> usize {
    let (whole, bits) = (by / 64, (by % 64) as u32);
    let kept = a.get(whole..).unwrap_or(&[]);
    let mut lost = up && a.iter().take(whole).any(|&d| d != 0);
    if let (true, Some(&d)) = (up, kept.first()) {
        lost |= d & ((1 << bits) - 1) != 0;
    }
    for (i, &x) in kept.iter().enumerate() {
        let above = kept.get(i + 1).copied().unwrap_or(0);
        let wide = u128::from(above) << 64 | u128::from(x);
        out[i].write((wide >> bits) as u64);
    }
    out[kept.len()].write(0);
    if lost {
        for to in &mut out[..=kept.len()] {
            // SAFETY: written above.
            let (r, c) = unsafe { to.assume_init() }.overflowing_add(1);
            to.write(r);
            if !c {
                break;
            }
        }
    }
    kept.len() + 1
}

/// `a op b` written to `out`: its length (zeros at the top left out) and
/// whether it's negative. `None` for another operation, for operands that
/// aren't exact ints of a moderate size, and for a shift count that is
/// negative or large.
#[inline]
fn apply(a: &Object, b: &Object, op: BinOpKind, out: &mut Digits<ROOM>) -> Option<(usize, bool)> {
    use BinOpKind as B;
    let most = match op {
        B::Add | B::Sub | B::LShift | B::RShift => MOST,
        B::Mult => FACTOR,
        _ => return None,
    };
    let mut xs = [const { MaybeUninit::<u64>::uninit() }; MOST];
    let (lx, nx) = load(a, &mut xs, most)?;
    // SAFETY: as loaded.
    let x = unsafe { written(&xs, lx) };
    let (len, neg) = if matches!(op, B::LShift | B::RShift) {
        let Object::Int(by) = b else {
            return None;
        };
        let by = usize::try_from(*by).ok()?;
        if matches!(op, B::RShift) {
            (right(x, by, nx, out), nx)
        } else if by <= MOST * 64 {
            (left(x, by, out), nx)
        } else {
            return None;
        }
    } else {
        let mut ys = [const { MaybeUninit::<u64>::uninit() }; MOST];
        let (ly, ny) = load(b, &mut ys, most)?;
        // SAFETY: as loaded.
        let y = unsafe { written(&ys, ly) };
        if matches!(op, B::Mult) {
            if lx == 0 || ly == 0 {
                return Some((0, false));
            }
            (product(x, y, out), nx != ny)
        } else {
            // (`x - y` is `x + -y`.)
            let ny = ny != matches!(op, B::Sub);
            if nx == ny {
                let (long, short) = if lx < ly { (y, x) } else { (x, y) };
                (sum(long, short, out), nx)
            } else if less(x, y) {
                (difference(y, x, out), ny)
            } else {
                (difference(x, y, out), nx)
            }
        }
    };
    // SAFETY: each operation wrote as many digits as it says.
    let zeros = unsafe { written(out, len) }
        .iter()
        .rev()
        .take_while(|&&d| d == 0)
        .count();
    Some((len - zeros, neg))
}

/// The machine int of a magnitude without zeros at the top, if it is one.
#[inline(always)]
fn machine(neg: bool, digits: &[u64]) -> Option<i64> {
    match *digits {
        [] => Some(0),
        [d] if neg => (d <= 1 << 63).then(|| (d as i64).wrapping_neg()),
        [d] => i64::try_from(d).ok(),
        _ => None,
    }
}

/// The 32-bit digits that `digits` are, as the library takes them.
#[inline(always)]
fn halves(digits: &[u64]) -> std::borrow::Cow<'_, [u32]> {
    if cfg!(target_endian = "little") {
        // SAFETY: the same bytes, of a lesser alignment; the lower half of
        // each digit lies first.
        std::borrow::Cow::Borrowed(unsafe {
            std::slice::from_raw_parts(digits.as_ptr().cast(), digits.len() * 2)
        })
    } else {
        std::borrow::Cow::Owned(
            digits
                .iter()
                .flat_map(|&d| [d as u32, (d >> 32) as u32])
                .collect(),
        )
    }
}

/// The int of a magnitude's 64-bit digits, least significant first, without
/// zeros at the top.
pub(crate) fn int_of(neg: bool, digits: &[u64]) -> Object {
    match machine(neg, digits) {
        Some(v) => Object::Int(v),
        None => {
            let sign = if neg { Sign::Minus } else { Sign::Plus };
            Object::Long(Rc::new(BigInt::from_slice(sign, &halves(digits))))
        }
    }
}

/// [`int_of`] written to `out`, the owned operands released: in the box of
/// one that nothing else holds, where there is one.
///
/// # Safety
/// As [`crate::wide_int_here`]'s; the operands are ints.
#[inline]
pub(crate) unsafe fn put(out: *mut Object, owned: u32, neg: bool, digits: &[u64]) {
    // SAFETY: the caller's contract; ints run nothing when released.
    unsafe {
        let release = |but: u32| {
            if owned & !but & 2 != 0 {
                crate::drop_hot_at(out.add(1));
            }
            if owned & !but & 1 != 0 {
                crate::drop_hot_at(out);
            }
        };
        if let Some(v) = machine(neg, digits) {
            release(0);
            out.write(Object::Int(v));
            return;
        }
        for k in 0..2usize {
            if owned & (1 << k) == 0 {
                continue;
            }
            if let Object::Long(x) = &mut *out.add(k) {
                if let Some(x) = Rc::get_mut(x) {
                    let sign = if neg { Sign::Minus } else { Sign::Plus };
                    x.assign_from_slice(sign, &halves(digits));
                    release(1 << k);
                    if k == 1 {
                        out.write(out.add(1).read());
                    }
                    return;
                }
            }
        }
        release(0);
        out.write(int_of(neg, digits));
    }
}

/// Whether the operation is one of those here.
#[inline(always)]
fn here(op: BinOpKind) -> bool {
    use BinOpKind as B;
    matches!(op, B::Add | B::Sub | B::Mult | B::LShift | B::RShift)
}

/// `a op b` of two exact ints of a moderate size (see [`apply`]).
#[inline(always)]
pub(crate) fn limbs_op(a: &Object, b: &Object, op: BinOpKind) -> Option<Object> {
    if !here(op) {
        return None;
    }
    limbs_value(a, b, op)
}

#[inline(never)]
fn limbs_value(a: &Object, b: &Object, op: BinOpKind) -> Option<Object> {
    let mut out = [const { MaybeUninit::<u64>::uninit() }; ROOM];
    let (len, neg) = apply(a, b, op, &mut out)?;
    // SAFETY: as `apply` says.
    Some(int_of(neg, unsafe { written(&out, len) }))
}

/// [`limbs_op`] of the operands at `pa` and `pb` written to `out`, the owned
/// ones released. `false`, touching nothing, for what it declines.
///
/// # Safety
/// As [`crate::wide_int_here`]'s.
#[inline(always)]
pub(crate) unsafe fn limbs_here(
    out: *mut Object,
    pa: *const Object,
    pb: *const Object,
    owned: u32,
    op: BinOpKind,
) -> bool {
    // SAFETY: the caller's contract.
    here(op) && unsafe { limbs_written(out, pa, pb, owned, op) }
}

/// [`limbs_here`] of an operation that is here.
///
/// # Safety
/// As [`limbs_here`]'s.
#[inline(never)]
unsafe fn limbs_written(
    out: *mut Object,
    pa: *const Object,
    pb: *const Object,
    owned: u32,
    op: BinOpKind,
) -> bool {
    let mut digits = [const { MaybeUninit::<u64>::uninit() }; ROOM];
    // SAFETY: the caller's contract; the digits are as `apply` says.
    unsafe {
        let Some((len, neg)) = apply(&*pa, &*pb, op, &mut digits) else {
            return false;
        };
        put(out, owned, neg, written(&digits, len));
    }
    true
}

/// Any operation of two exact ints, the library's where it isn't one of
/// those above, as [`limbs_here`] does it. `false`, touching nothing, for
/// one that raises.
///
/// # Safety
/// As [`crate::wide_int_here`]'s.
#[inline(never)]
pub(crate) unsafe fn library_here(
    out: *mut Object,
    pa: *const Object,
    pb: *const Object,
    owned: u32,
    op: BinOpKind,
) -> bool {
    // SAFETY: the caller's contract; ints run nothing when released.
    unsafe {
        let (a, b) = (&*pa, &*pb);
        // (Of two machine ints, as such first: `a / b`, `a ** b`.)
        let r = if matches!((a, b), (Object::Int(_), Object::Int(_))) {
            crate::core_bignum_op(a, b, op)
        } else {
            crate::library_int_op(a, b, op)
        };
        let Ok(r) = r else {
            return false;
        };
        if owned & 2 != 0 {
            crate::drop_hot_at(out.add(1));
        }
        if owned & 1 != 0 {
            crate::drop_hot_at(out);
        }
        out.write(r);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn big(o: &Object) -> BigInt {
        o.as_bigint().expect("an int")
    }

    /// Each operation against the library's, over values around the edges
    /// of the digits.
    #[test]
    fn as_the_library_has_it() {
        let mut values: Vec<BigInt> = Vec::new();
        for bits in [
            0u32, 1, 62, 63, 64, 65, 127, 128, 129, 191, 256, 700, 1023, 1024, 2047,
        ] {
            let p = BigInt::from(1) << bits;
            for d in [-1, 0, 1] {
                let v: BigInt = &p + d;
                values.push(-v.clone());
                values.push(&v / 3);
                values.push(v);
            }
        }
        let object = |v: &BigInt| Object::int_from_bigint(v.clone());
        let (mut done, mut small) = (0, 0);
        for a in &values {
            for b in &values {
                for (op, want) in [
                    (BinOpKind::Add, a + b),
                    (BinOpKind::Sub, a - b),
                    (BinOpKind::Mult, a * b),
                ] {
                    if let Some(got) = limbs_op(&object(a), &object(b), op) {
                        assert_eq!(big(&got), want, "{a} {b}");
                        // (A value a machine int holds is one.)
                        assert_eq!(
                            matches!(got, Object::Int(_)),
                            i64::try_from(&want).is_ok(),
                            "{want}"
                        );
                        done += 1;
                        small += usize::from(matches!(got, Object::Int(_)));
                    }
                }
            }
            for by in [0i64, 1, 31, 63, 64, 65, 128, 500, 2048, 5000] {
                let n = Object::Int(by);
                if let Some(got) = limbs_op(&object(a), &n, BinOpKind::LShift) {
                    assert_eq!(big(&got), a << by as usize, "{a} << {by}");
                }
                if let Some(got) = limbs_op(&object(a), &n, BinOpKind::RShift) {
                    assert_eq!(big(&got), a >> by as usize, "{a} >> {by}");
                }
            }
        }
        assert!(done > 10_000 && small > 1_000);
    }
}
