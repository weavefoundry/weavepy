//! Coefficients of `decimal` past a `u128`, in limbs of nine decimal digits.
//!
//! A `Decimal` keeps its coefficient as decimal digits and rounds it at a
//! count of them. In limbs of a power of ten (libmpdec's way too), reading
//! the digits, writing them, adding, comparing, and dropping or appending
//! digits each take one pass, where a binary number has to be converted at
//! a cost that grows with the square of its length.

use std::cmp::Ordering;

use num_bigint::BigUint;
use num_traits::ToPrimitive;

/// The base of the limbs, and the decimal digits of one.
const BASE: u64 = 1_000_000_000;
const DIGITS: usize = 9;

const POW10: [u32; DIGITS + 1] = [
    1,
    10,
    100,
    1_000,
    10_000,
    100_000,
    1_000_000,
    10_000_000,
    100_000_000,
    1_000_000_000,
];

/// The length from which a product is split in halves (Karatsuba's way).
const KARATSUBA: usize = 96;

/// The length of a quotient, and of a divisor, from which a division is done
/// by halves of the quotient.
const RECURSIVE: usize = 40;

/// A natural number: its limbs from the lowest, the last of them not zero
/// (none for zero).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Limbs(Vec<u32>);

impl From<u128> for Limbs {
    fn from(mut v: u128) -> Self {
        const LOW: u128 = BASE as u128 * BASE as u128;
        let mut out = Vec::with_capacity(5);
        while v != 0 {
            // (Two limbs for each wide division.)
            let mut low = if let Ok(w) = u64::try_from(v) {
                v = u128::from(w / LOW as u64);
                w % LOW as u64
            } else {
                let low = (v % LOW) as u64;
                v /= LOW;
                low
            };
            for _ in 0..2 {
                out.push((low % BASE) as u32);
                low /= BASE;
            }
        }
        Self::trimmed(out)
    }
}

impl Limbs {
    fn trimmed(mut v: Vec<u32>) -> Self {
        while v.last() == Some(&0) {
            v.pop();
        }
        Self(v)
    }

    /// The number as a `u128`, if it fits.
    pub(super) fn to_u128(&self) -> Option<u128> {
        if self.0.len() > 5 {
            return None;
        }
        self.0.iter().rev().try_fold(0u128, |v, &limb| {
            v.checked_mul(u128::from(BASE))?
                .checked_add(u128::from(limb))
        })
    }

    pub(super) fn to_big(&self) -> BigUint {
        // (Two limbs at a time, a machine word's worth.)
        let mut v = BigUint::default();
        let chunks = self.0.chunks(2);
        for pair in chunks.rev() {
            let high = pair.get(1).copied().unwrap_or(0);
            v *= BASE * BASE;
            v += u64::from(high) * BASE + u64::from(pair[0]);
        }
        v
    }

    pub(super) fn from_big(v: &BigUint) -> Self {
        match v.to_u128() {
            Some(small) => Self::from(small),
            None => Self::parse(v.to_str_radix(10).as_bytes()),
        }
    }

    /// The value of the ASCII digits `text`.
    pub(super) fn parse(text: &[u8]) -> Self {
        let limbs = text.rchunks(DIGITS).map(|part| {
            if let [first, rest @ ..] = part {
                if let Ok(rest) = <[u8; 8]>::try_from(rest) {
                    return u32::from(first - b'0') * 100_000_000 + eight_digits(rest);
                }
            }
            part.iter().fold(0u32, |v, &c| v * 10 + u32::from(c - b'0'))
        });
        Self::trimmed(limbs.collect())
    }

    /// The decimal digits.
    pub(super) fn digits(&self) -> String {
        let Some((&top, rest)) = self.0.split_last() else {
            return "0".to_owned();
        };
        let mut out = Vec::with_capacity(self.0.len() * DIGITS);
        out.extend_from_slice(top.to_string().as_bytes());
        for &limb in rest.iter().rev() {
            let mut part = [b'0' + (limb / 100_000_000) as u8; DIGITS];
            part[1..].copy_from_slice(&eight_characters(limb % 100_000_000));
            out.extend_from_slice(&part);
        }
        String::from_utf8(out).expect("ASCII digits")
    }

    /// How many decimal digits there are (1 for zero).
    pub(super) fn ndigits(&self) -> u64 {
        match self.0.split_last() {
            Some((top, rest)) => (rest.len() * DIGITS) as u64 + u64::from(top.ilog10()) + 1,
            None => 1,
        }
    }

    /// How many zeros the digits of a number that isn't zero end in.
    pub(super) fn trailing_zeros(&self) -> u64 {
        let limbs = self.0.iter().take_while(|&&limb| limb == 0).count();
        let mut n = (limbs * DIGITS) as u64;
        let mut v = self.0.get(limbs).copied().unwrap_or(1);
        while v % 10 == 0 {
            v /= 10;
            n += 1;
        }
        n
    }

    /// `self % m`.
    pub(super) fn rem_word(&self, m: u64) -> u64 {
        if BASE.is_multiple_of(m) {
            return self.0.first().map_or(0, |&limb| u64::from(limb) % m);
        }
        let m = u128::from(m);
        let rem = self.0.iter().rev().fold(0u128, |r, &limb| {
            (r * u128::from(BASE) + u128::from(limb)) % m
        });
        rem as u64
    }

    /// `self * 10**k`.
    pub(super) fn mul_pow10(&self, k: u64) -> Self {
        if self.0.is_empty() {
            return self.clone();
        }
        let (whole, part) = (k as usize / DIGITS, k as usize % DIGITS);
        let mut out = Vec::with_capacity(whole + self.0.len() + 1);
        out.resize(whole, 0);
        if part == 0 {
            out.extend_from_slice(&self.0);
            return Self(out);
        }
        let by = u64::from(POW10[part]);
        let mut carry = 0;
        for &limb in &self.0 {
            let t = u64::from(limb) * by + carry;
            out.push((t % BASE) as u32);
            carry = t / BASE;
        }
        out.push(carry as u32);
        Self::trimmed(out)
    }

    /// `divmod(self, 10**k)`.
    pub(super) fn divrem_pow10(&self, k: u64) -> (Self, Self) {
        if k >= self.ndigits() {
            return (Self(Vec::new()), self.clone());
        }
        let (whole, part) = (k as usize / DIGITS, k as usize % DIGITS);
        let (low, high) = self.0.split_at(whole);
        if part == 0 {
            return (Self(high.to_vec()), Self::trimmed(low.to_vec()));
        }
        let (by, up) = (POW10[part], POW10[DIGITS - part]);
        let mut rest = low.to_vec();
        rest.push(high[0] % by);
        let quotient = (0..high.len())
            .map(|i| high[i] / by + high.get(i + 1).map_or(0, |next| next % by * up))
            .collect();
        (Self::trimmed(quotient), Self::trimmed(rest))
    }

    pub(super) fn add(&self, o: &Self) -> Self {
        let (a, b) = if self.0.len() < o.0.len() {
            (o, self)
        } else {
            (self, o)
        };
        let mut out = Vec::with_capacity(a.0.len() + 1);
        out.extend_from_slice(&a.0);
        if add_into(&mut out, &b.0) {
            out.push(1);
        }
        Self(out)
    }

    /// `self - o` for `self >= o`.
    pub(super) fn sub(&self, o: &Self) -> Self {
        let mut out = self.0.clone();
        sub_from(&mut out, &o.0);
        Self::trimmed(out)
    }

    pub(super) fn mul(&self, o: &Self) -> Self {
        Self::trimmed(product(&self.0, &o.0))
    }

    /// `divmod(self, o)` for an `o` that isn't zero.
    pub(super) fn divrem(&self, o: &Self) -> (Self, Self) {
        if self.0.len().saturating_sub(o.0.len()) < RECURSIVE || o.0.len() < RECURSIVE {
            return self.divrem_by_limb(o);
        }
        // By a factor that brings the divisor's top limb to half the base or
        // more, so that a quotient by its high half is at most two too large.
        let top = u64::from(o.0[o.0.len() - 1]);
        let by = Self(vec![(BASE / (top + 1)) as u32]);
        let (q, r) = self.mul(&by).divrem_by_halves(&o.mul(&by));
        (q, r.divrem_by_limb(&by).0)
    }

    /// The limbs from the `k`th up, and those below.
    fn cut(&self, k: usize) -> (Self, Self) {
        let (low, high) = self.0.split_at(k.min(self.0.len()));
        (Self(high.to_vec()), Self::trimmed(low.to_vec()))
    }

    /// `self * BASE**k + low`, for a `low` below that power.
    fn join(&self, k: usize, low: &Self) -> Self {
        let mut out = Vec::with_capacity(k + self.0.len());
        out.extend_from_slice(&low.0);
        out.resize(k, 0);
        out.extend_from_slice(&self.0);
        Self::trimmed(out)
    }

    /// [`Self::divrem`] by products: the high half of the quotient from the
    /// high limbs of both numbers, put right by a product with the divisor's
    /// other limbs, then the low half likewise (Burnikel and Ziegler).
    fn divrem_by_halves(&self, o: &Self) -> (Self, Self) {
        let n = o.0.len();
        let m = self.0.len().saturating_sub(n);
        if m < RECURSIVE || n < RECURSIVE {
            return self.divrem_by_limb(o);
        }
        if m > n {
            // As many limbs of the quotient at a time as the divisor has.
            let (high, low) = self.cut(m - n);
            let (q1, r) = high.divrem_by_halves(o);
            let (q0, r) = r.join(m - n, &low).divrem_by_halves(o);
            return (q1.join(m - n, &q0), r);
        }
        let k = m / 2;
        let (o1, o0) = o.cut(k);
        // `rest` less `q * o0`, with `q` and `rest` corrected by the divisor
        // (`o`, over the limbs that `rest` leaves out) while that is negative.
        let settle = |mut q: Self, mut rest: Self| {
            let product = q.mul(&o0);
            while Ord::cmp(&rest, &product) == Ordering::Less {
                q = q.sub(&Self(vec![1]));
                rest = rest.add(o);
            }
            (q, rest.sub(&product))
        };
        let (high, low) = self.cut(2 * k);
        let (middle, low) = low.cut(k);
        let (q1, r1) = high.divrem_by_halves(&o1);
        let (q1, rest) = settle(q1, r1.join(k, &middle));
        let (q0, r0) = rest.divrem_by_halves(&o1);
        let (q0, rest) = settle(q0, r0.join(k, &low));
        (q1.join(k, &q0), rest)
    }

    /// [`Self::divrem`] by long division (Knuth's Algorithm D) in the limbs'
    /// base.
    fn divrem_by_limb(&self, o: &Self) -> (Self, Self) {
        if Ord::cmp(self, o) == Ordering::Less {
            return (Self(Vec::new()), self.clone());
        }
        let scaled = |v: &[u32], by: u64| {
            let mut carry = 0;
            let mut out: Vec<u32> = Vec::with_capacity(v.len() + 1);
            for &limb in v {
                let t = u64::from(limb) * by + carry;
                out.push((t % BASE) as u32);
                carry = t / BASE;
            }
            out.push(carry as u32);
            out
        };
        // `out` over `by`, and the remainder.
        let unscaled = |out: &mut [u32], by: u64| {
            let mut rem = 0;
            for limb in out.iter_mut().rev() {
                let t = rem * BASE + u64::from(*limb);
                *limb = (t / by) as u32;
                rem = t % by;
            }
            rem as u32
        };
        let n = o.0.len();
        if n == 1 {
            let mut q = self.0.clone();
            let rem = unscaled(&mut q, u64::from(o.0[0]));
            return (Self::trimmed(q), Self::trimmed(vec![rem]));
        }
        // Both by a factor that brings the divisor's top limb to half the
        // base or more, so that a digit guessed from the top is at most two
        // too large.
        let by = BASE / (u64::from(o.0[n - 1]) + 1);
        let mut u = scaled(&self.0, by);
        let v = &scaled(&o.0, by)[..n];
        let (top, next) = (u64::from(v[n - 1]), u64::from(v[n - 2]));
        let mut q = vec![0u32; u.len() - n];
        for j in (0..q.len()).rev() {
            let part = &mut u[j..=j + n];
            let head = u64::from(part[n]) * BASE + u64::from(part[n - 1]);
            let (mut guess, mut left) = (head / top, head % top);
            while guess >= BASE || guess * next > left * BASE + u64::from(part[n - 2]) {
                guess -= 1;
                left += top;
                if left >= BASE {
                    break;
                }
            }
            if guess == 0 {
                continue;
            }
            let mut carry = 0;
            for (x, &y) in part.iter_mut().zip(v) {
                let t = guess * u64::from(y) + carry;
                let low = (t % BASE) as u32;
                carry = t / BASE;
                if *x >= low {
                    *x -= low;
                } else {
                    *x += BASE as u32 - low;
                    carry += 1;
                }
            }
            if u64::from(part[n]) >= carry {
                part[n] -= carry as u32;
            } else {
                // One too large: the divisor goes back once (the carry out
                // of it meets the borrow above).
                guess -= 1;
                add_into(&mut part[..n], v);
                part[n] = 0;
            }
            q[j] = guess as u32;
        }
        u.truncate(n);
        unscaled(&mut u, by);
        (Self::trimmed(q), Self::trimmed(u))
    }
}

impl PartialOrd for Limbs {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Limbs {
    fn cmp(&self, o: &Self) -> Ordering {
        let lengths = self.0.len().cmp(&o.0.len());
        lengths.then_with(|| self.0.iter().rev().cmp(o.0.iter().rev()))
    }
}

/// The value of eight ASCII digits, a word's bytes taken in pairs.
fn eight_digits(text: [u8; 8]) -> u32 {
    let v = u64::from_le_bytes(text) - 0x3030_3030_3030_3030;
    let v = (v * 10 + (v >> 8)) & 0x00ff_00ff_00ff_00ff;
    let v = (v * 100 + (v >> 16)) & 0x0000_ffff_0000_ffff;
    (v * 10_000 + (v >> 32)) as u32
}

/// The eight ASCII digits of `v` (below 10**8), likewise.
fn eight_characters(v: u32) -> [u8; 8] {
    let v = u64::from(v / 10_000) | u64::from(v % 10_000) << 32;
    let hundreds = ((v * 10_486) >> 20) & 0x0000_007f_0000_007f;
    let v = hundreds | (v - hundreds * 100) << 16;
    let tens = ((v * 103) >> 10) & 0x000f_000f_000f_000f;
    let v = tens | (v - tens * 10) << 8;
    (v + 0x3030_3030_3030_3030).to_le_bytes()
}

/// `a += b` for a `b` no longer than `a`: whether a carry is left over.
fn add_into(a: &mut [u32], b: &[u32]) -> bool {
    let (low, high) = a.split_at_mut(b.len());
    let mut carry = 0;
    for (x, &y) in low.iter_mut().zip(b) {
        let t = *x + y + carry;
        carry = u32::from(t >= BASE as u32);
        *x = t - carry * BASE as u32;
    }
    for x in high {
        if carry == 0 {
            return false;
        }
        carry = u32::from(*x == BASE as u32 - 1);
        *x = if carry == 1 { 0 } else { *x + 1 };
    }
    carry == 1
}

/// `a -= b` for `b <= a`.
fn sub_from(a: &mut [u32], b: &[u32]) {
    let (low, high) = a.split_at_mut(b.len());
    let mut borrow = 0;
    for (x, &y) in low.iter_mut().zip(b) {
        let t = y + borrow;
        borrow = u32::from(*x < t);
        *x = *x + borrow * BASE as u32 - t;
    }
    for x in high {
        if borrow == 0 {
            return;
        }
        borrow = u32::from(*x == 0);
        *x = if borrow == 1 { BASE as u32 - 1 } else { *x - 1 };
    }
}

/// `a * b`, in `a.len() + b.len()` limbs.
fn product(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (a, b) = if a.len() < b.len() { (b, a) } else { (a, b) };
    if b.len() < KARATSUBA {
        return product_by_columns(a, b);
    }
    let mut out = vec![0u32; a.len() + b.len()];
    if a.len() > b.len() {
        // The longer one in parts as long as the other.
        for (i, part) in a.chunks(b.len()).enumerate() {
            add_into(&mut out[i * b.len()..], &product(part, b));
        }
        return out;
    }
    // (a1 * x + a0) * (b1 * x + b0) with three products for four.
    let half = a.len() / 2;
    let ((a0, a1), (b0, b1)) = (a.split_at(half), b.split_at(half));
    let sum = |low: &[u32], high: &[u32]| {
        let mut s = high.to_vec();
        s.push(0);
        add_into(&mut s, low);
        s
    };
    let (low, high) = (product(a0, b0), product(a1, b1));
    let mut middle = product(&sum(a0, a1), &sum(b0, b1));
    sub_from(&mut middle, &low);
    sub_from(&mut middle, &high);
    while middle.last() == Some(&0) {
        middle.pop();
    }
    out[..low.len()].copy_from_slice(&low);
    out[low.len()..].copy_from_slice(&high);
    add_into(&mut out[half..], &middle);
    out
}

/// [`product`] limb by limb, the products added up by column and carried
/// once for every sixteen rows (a word holds eighteen of them).
fn product_by_columns(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut columns = vec![0u64; a.len() + b.len()];
    for (i, rows) in b.chunks(16).enumerate() {
        let columns = &mut columns[i * 16..];
        for (j, &y) in rows.iter().enumerate() {
            for (c, &x) in columns[j..].iter_mut().zip(a) {
                *c += u64::from(x) * u64::from(y);
            }
        }
        let mut carry = 0;
        for c in columns {
            let t = *c + carry;
            *c = t % BASE;
            carry = t / BASE;
        }
    }
    columns.into_iter().map(|c| c as u32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers of many shapes, the same ones every time.
    fn numbers() -> Vec<BigUint> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut out = vec![BigUint::from(1u8), BigUint::from(u128::MAX)];
        for digits in [1, 9, 10, 18, 27, 40, 90, 91, 300, 2000] {
            let ten = num_traits::pow(BigUint::from(10u8), digits);
            out.push(&ten - 1u8);
            out.push(&ten + 1u8);
            out.push(ten.clone());
            let words = (0..digits.div_ceil(9)).flat_map(|_| {
                let w = next();
                [w as u32, (w >> 32) as u32]
            });
            out.push(BigUint::new(words.collect()) % ten + 1u8);
        }
        out
    }

    #[test]
    fn limbs_agree_with_binary_numbers() {
        let all = numbers();
        for a in &all {
            let x = Limbs::from_big(a);
            assert_eq!(x.to_big(), *a);
            assert_eq!(x.digits(), a.to_str_radix(10));
            assert_eq!(x.ndigits() as usize, x.digits().len());
            assert_eq!(x.to_u128(), a.to_u128());
            assert_eq!(x.rem_word(10), (a % 10u8).to_u64().unwrap());
            assert_eq!(x.rem_word(1_234_567), (a % 1_234_567_u32).to_u64().unwrap());
            for k in [0u32, 1, 8, 9, 10, 25, 63, 300] {
                let power = num_traits::pow(BigUint::from(10u8), k as usize);
                let up = x.mul_pow10(u64::from(k));
                assert_eq!(up.to_big(), a * &power);
                assert_eq!(up.trailing_zeros(), x.trailing_zeros() + u64::from(k));
                let (q, r) = x.divrem_pow10(u64::from(k));
                assert_eq!((q.to_big(), r.to_big()), (a / &power, a % &power));
            }
            for b in &all {
                let y = Limbs::from_big(b);
                assert_eq!(x.cmp(&y), a.cmp(b));
                assert_eq!(x.add(&y).to_big(), a + b);
                assert_eq!(x.mul(&y).to_big(), a * b);
                if a >= b {
                    assert_eq!(x.sub(&y).to_big(), a - b);
                }
                let (q, r) = x.divrem(&y);
                assert_eq!((q.to_big(), r.to_big()), (a / b, a % b));
                let (q, r) = x.mul(&y).add(&y).divrem(&y);
                assert_eq!((q.to_big(), r.to_big()), (a + 1u8, BigUint::default()));
            }
        }
    }
}
