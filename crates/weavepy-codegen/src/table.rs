//! Tables indexed by the function's own handles.

use std::ops::{Deref, DerefMut, Index, IndexMut, Range, RangeFrom};

/// A vector whose indexing is checked in debug builds only.
///
/// Every index into one is a handle's (an instruction's, a value's, a
/// block's) of the function the table is for, which its builder gave out
/// in order, or a range of the operand pool an instruction was made with:
/// nothing else makes a handle, so none is out of range. The generator's
/// passes do little but follow handles from one table to another, and the
/// checks were a quarter of what they ran. The crate's tests and its
/// fuzzer run with them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Table<T>(Vec<T>);

impl<T> Table<T> {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }
}

impl<T: Clone> Table<T> {
    /// `n` copies of `x`.
    pub(crate) fn of(x: T, n: usize) -> Self {
        Self(vec![x; n])
    }
}

impl<T> Default for Table<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> From<Vec<T>> for Table<T> {
    fn from(v: Vec<T>) -> Self {
        Self(v)
    }
}

impl<T> FromIterator<T> for Table<T> {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        Self(it.into_iter().collect())
    }
}

impl<T> Deref for Table<T> {
    type Target = Vec<T>;
    #[inline(always)]
    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T> DerefMut for Table<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.0
    }
}

impl<T> Index<usize> for Table<T> {
    type Output = T;
    #[inline(always)]
    fn index(&self, i: usize) -> &T {
        debug_assert!(i < self.0.len());
        // SAFETY: a handle of the table's function (see [`Table`]).
        unsafe { self.0.get_unchecked(i) }
    }
}

impl<T> IndexMut<usize> for Table<T> {
    #[inline(always)]
    fn index_mut(&mut self, i: usize) -> &mut T {
        debug_assert!(i < self.0.len());
        // SAFETY: as in `index`.
        unsafe { self.0.get_unchecked_mut(i) }
    }
}

impl<T> Index<Range<usize>> for Table<T> {
    type Output = [T];
    #[inline(always)]
    fn index(&self, r: Range<usize>) -> &[T] {
        debug_assert!(r.start <= r.end && r.end <= self.0.len());
        // SAFETY: a range an instruction, or a pass over all of them, made.
        unsafe { self.0.get_unchecked(r) }
    }
}

impl<T> IndexMut<Range<usize>> for Table<T> {
    #[inline(always)]
    fn index_mut(&mut self, r: Range<usize>) -> &mut [T] {
        debug_assert!(r.start <= r.end && r.end <= self.0.len());
        // SAFETY: as in `index`.
        unsafe { self.0.get_unchecked_mut(r) }
    }
}

impl<T> Index<RangeFrom<usize>> for Table<T> {
    type Output = [T];
    fn index(&self, r: RangeFrom<usize>) -> &[T] {
        &self.0[r]
    }
}

impl<T> IndexMut<RangeFrom<usize>> for Table<T> {
    fn index_mut(&mut self, r: RangeFrom<usize>) -> &mut [T] {
        &mut self.0[r]
    }
}

impl<'a, T> IntoIterator for &'a Table<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Table<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}
