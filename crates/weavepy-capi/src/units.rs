//! What C asks of a string, answered with C's copy of it.
//!
//! C reads a string by the numbers of its characters, all of one width, so
//! that the one at an index is at hand; the VM's text is UTF-8, in which that
//! has to be counted off from the start. So a slice of a string, or the place
//! of one string in another, is taken from the characters that C has. What
//! comes of it is C's copy alone, until the VM asks for the text.

use std::borrow::Cow;
use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;

use memchr::memmem;

use weavepy_vm::builtins::text;
use weavepy_vm::error::RuntimeError;
use weavepy_vm::object::Object;
use weavepy_vm::shared_value::{SharedSlice, SharedStr};

use crate::errors::{set_index_error, set_type_error, set_value_error};
use crate::object::{PyObject, PySsizeT, Py_DecRef, Py_IncRef};

/// The longest text that [`crate::texts`] has blocks for.
const SHORT: usize = 55;

/// The characters of a string, or some of them.
#[derive(Clone, Copy)]
pub(crate) enum Chars<'a> {
    One(&'a [u8]),
    Two(&'a [u16]),
    Four(&'a [u32]),
}

/// `$e` with `$s` the slice in `$chars`, whatever its width.
macro_rules! each {
    ($chars:expr, $s:ident => $e:expr) => {
        match $chars {
            Chars::One($s) => $e,
            Chars::Two($s) => $e,
            Chars::Four($s) => $e,
        }
    };
}

/// A character's number in one of the three widths.
trait Unit: Copy + Eq + Into<u32> + 'static {
    /// `c`, which fits.
    fn cut(c: u32) -> Self;

    #[inline(always)]
    fn number(self) -> u32 {
        self.into()
    }
}
impl Unit for u8 {
    #[inline(always)]
    fn cut(c: u32) -> Self {
        c as Self
    }
}
impl Unit for u16 {
    #[inline(always)]
    fn cut(c: u32) -> Self {
        c as Self
    }
}
impl Unit for u32 {
    #[inline(always)]
    fn cut(c: u32) -> Self {
        c
    }
}

/// A number with as many bits as the largest in `s`.
#[inline]
fn bits<T: Unit>(s: &[T]) -> u32 {
    s.iter().fold(0, |all, &c| all | c.into())
}

/// Write `s` to `to`, in which there's room for it, and whose units are wide
/// enough.
///
/// # Safety
/// As said.
#[inline]
unsafe fn put<T: Unit, U: Unit>(s: &[T], to: *mut U) {
    if std::mem::size_of::<T>() == std::mem::size_of::<U>() {
        unsafe { ptr::copy_nonoverlapping(s.as_ptr().cast::<U>(), to, s.len()) };
        return;
    }
    for (i, &c) in s.iter().enumerate() {
        unsafe { *to.add(i) = U::cut(c.into()) };
    }
}

/// How many bytes of UTF-8 `s` takes.
fn utf8_len<T: Unit>(s: &[T]) -> usize {
    s.iter()
        .map(|&c| {
            let c: u32 = c.into();
            1 + usize::from(c >= 0x80) + usize::from(c >= 0x800) + usize::from(c >= 0x1_0000)
        })
        .sum()
}

/// Whether half of a surrogate pair is among `s`.
fn has_surrogate<T: Unit>(s: &[T]) -> bool {
    // (All of them at once, rather than up to the first.)
    s.iter().fold(0, |any, &c| {
        any | u8::from(c.number() & 0xFFFF_F800 == 0xD800)
    }) != 0
}

/// `s`, with no surrogates, in UTF-8.
fn text_of<T: Unit>(s: &[T]) -> SharedStr {
    const ROOM: usize = 256;
    let len = utf8_len(s);
    // SAFETY: each character's encoding, one after the other, of which there
    // are so many bytes and so many characters.
    unsafe {
        SharedStr::build_unchecked(len, Some(s.len()), |out| {
            let mut room = [0u8; ROOM];
            for part in s.chunks(ROOM / 4) {
                let mut n = 0;
                if bits(part) < 0x80 {
                    put(part, room.as_mut_ptr());
                    n = part.len();
                } else {
                    for &c in part {
                        let c: u32 = c.into();
                        if c < 0x80 {
                            room[n] = c as u8;
                            n += 1;
                        } else {
                            let c = char::from_u32(c).unwrap_or('\u{fffd}');
                            n += c.encode_utf8(&mut room[n..]).len();
                        }
                    }
                }
                out.push(&room[..n]);
            }
        })
    }
}

/// Write the characters of `text` to `to`, which has room for them and units
/// that are wide enough.
///
/// # Safety
/// As said.
unsafe fn spread_as<U: Unit>(text: &str, to: *mut U) {
    let mut at = 0;
    let mut rest = text;
    while !rest.is_empty() {
        let bytes = rest.as_bytes();
        // (The ASCII ahead, eight at a time.)
        let mut n = 0;
        for eight in bytes.as_chunks::<8>().0 {
            if !eight.is_ascii() {
                break;
            }
            unsafe { put(eight.as_slice(), to.add(at + n)) };
            n += 8;
        }
        at += n;
        // (Then what stopped that, or the end.)
        let mut stop = (n + 32).min(bytes.len());
        while !rest.is_char_boundary(stop) {
            stop += 1;
        }
        for c in rest[n..stop].chars() {
            unsafe { *to.add(at) = U::cut(c as u32) };
            at += 1;
        }
        rest = &rest[stop..];
    }
}

/// The bits of the characters of `text`: all that [`crate::mirror::unicode_form`]
/// is asked with.
pub(crate) fn bits_of_text(text: &str) -> u32 {
    // (The first byte of a character is above all that follow it.)
    let most = text.bytes().fold(0, u8::max);
    match most {
        0..=0x7F => 0x7F,
        0x80..=0xC3 => 0xFF,
        0xC4..=0xEF => 0xFFFF,
        _ => 0x10_FFFF,
    }
}

/// [`spread_as`] for units of `width` bytes.
///
/// # Safety
/// As [`spread_as`]'s.
pub(crate) unsafe fn spread(text: &str, width: usize, to: *mut u8) {
    unsafe {
        match width {
            1 => spread_as(text, to),
            2 => spread_as(text, to.cast::<u16>()),
            _ => spread_as(text, to.cast::<u32>()),
        }
    }
}

impl<'a> Chars<'a> {
    /// `len` units of `width` bytes at `data`.
    ///
    /// # Safety
    /// They must be there, and stay so and as they are for `'a`.
    #[inline]
    pub(crate) unsafe fn at(data: *const u8, width: u32, len: usize) -> Self {
        unsafe {
            match width {
                1 => Self::One(std::slice::from_raw_parts(data, len)),
                2 => Self::Two(std::slice::from_raw_parts(data.cast(), len)),
                _ => Self::Four(std::slice::from_raw_parts(data.cast(), len)),
            }
        }
    }

    #[inline]
    fn len(self) -> usize {
        each!(self, s => s.len())
    }

    #[inline]
    fn width(self) -> usize {
        match self {
            Self::One(_) => 1,
            Self::Two(_) => 2,
            Self::Four(_) => 4,
        }
    }

    /// Those from `from` to `to`, which is no less.
    #[inline]
    fn part(self, from: usize, to: usize) -> Self {
        match self {
            Self::One(s) => Self::One(&s[from..to]),
            Self::Two(s) => Self::Two(&s[from..to]),
            Self::Four(s) => Self::Four(&s[from..to]),
        }
    }

    #[inline]
    fn get(self, i: usize) -> u32 {
        each!(self, s => s[i].number())
    }

    fn bits(self) -> u32 {
        match self {
            Self::One(s) if s.is_ascii() => 0x7F,
            Self::One(_) => 0xFF,
            Self::Two(s) => bits(s),
            Self::Four(s) => bits(s),
        }
    }

    fn bytes(self) -> &'a [u8] {
        each!(self, s => {
            // SAFETY: numbers, read as the bytes they are.
            unsafe { std::slice::from_raw_parts(s.as_ptr().cast(), std::mem::size_of_val(s)) }
        })
    }

    /// The VM's string of these characters.
    pub(crate) fn value(self) -> Object {
        if self.len() == 0 {
            return Object::Str(SharedStr::from(""));
        }
        match self {
            Self::One(s) => {
                if let Some(text) = ascii(s) {
                    return Object::Str(SharedStr::from_ascii(text));
                }
                Object::Str(text_of(s))
            }
            _ if each!(self, s => has_surrogate(s)) => {
                let all: Vec<u32> = each!(self, s => s.iter().map(|&c| c.number()).collect());
                Object::WStr(SharedSlice::from(all.into_boxed_slice()))
            }
            Self::Two(s) => Object::Str(text_of(s)),
            Self::Four(s) => Object::Str(text_of(s)),
        }
    }

    /// Whether these are the characters of `text`.
    pub(crate) fn is(self, text: &str) -> bool {
        if let Self::One(s) = self {
            if let Some(s) = ascii(s) {
                return s == text;
            }
        }
        each!(self, s => {
            let mut chars = text.chars();
            s.iter().all(|&c| chars.next().map(u32::from) == Some(c.number())) && chars.next().is_none()
        })
    }

    /// Whether the two are equal.
    #[inline]
    fn same(self, other: Self) -> bool {
        self.len() == other.len()
            && if self.width() == other.width() {
                self.bytes() == other.bytes()
            } else {
                self.order(other).is_eq()
            }
    }

    fn order(self, other: Self) -> std::cmp::Ordering {
        if let (Self::One(a), Self::One(b)) = (self, other) {
            return a.cmp(b);
        }
        each!(self, a => each!(other, b => {
            a.iter().map(|&c| c.number()).cmp(b.iter().map(|&c| c.number()))
        }))
    }

    /// These in units as wide as those of `like`, or `None` if they're wider.
    fn like(self, like: Self) -> Option<Cow<'a, [u8]>> {
        if self.width() == like.width() {
            return Some(Cow::Borrowed(self.bytes()));
        }
        if self.width() > like.width() {
            return None;
        }
        let mut out = vec![0u8; self.len() * like.width()];
        for i in 0..self.len() {
            let c = self.get(i).to_ne_bytes();
            let to = &mut out[i * like.width()..][..like.width()];
            if cfg!(target_endian = "big") {
                to.copy_from_slice(&c[4 - like.width()..]);
            } else {
                to.copy_from_slice(&c[..like.width()]);
            }
        }
        Some(Cow::Owned(out))
    }

    /// Where `c` is, the first or the last time.
    fn find_one(self, c: u32, forward: bool) -> Option<usize> {
        fn wide<T: Unit>(s: &[T], c: T, forward: bool) -> Option<usize> {
            // (All of a block at once, which has it or hasn't.)
            const BLOCK: usize = 32;
            let hit = |part: &[T]| part.iter().fold(0, |any, &u| any | u8::from(u == c)) != 0;
            if forward {
                let mut at = 0;
                for part in s.chunks(BLOCK) {
                    if hit(part) {
                        return part.iter().position(|&u| u == c).map(|i| at + i);
                    }
                    at += part.len();
                }
                return None;
            }
            let mut at = s.len();
            for part in s.rchunks(BLOCK) {
                at -= part.len();
                if hit(part) {
                    return part.iter().rposition(|&u| u == c).map(|i| at + i);
                }
            }
            None
        }
        match self {
            Self::One(s) => {
                let c = u8::try_from(c).ok()?;
                if forward {
                    memchr::memchr(c, s)
                } else {
                    memchr::memrchr(c, s)
                }
            }
            Self::Two(s) => wide(s, u16::try_from(c).ok()?, forward),
            Self::Four(s) => wide(s, c, forward),
        }
    }

    /// Where `part` is among these, the first or the last time.
    fn find(self, part: Self, forward: bool) -> Option<usize> {
        match part.len() {
            0 => return Some(if forward { 0 } else { self.len() }),
            1 => return self.find_one(part.get(0), forward),
            n if n > self.len() => return None,
            _ => {}
        }
        let part = part.like(self)?;
        let (all, width) = (self.bytes(), self.width());
        // (A place in the bytes may be between two characters.)
        let (mut low, mut high) = (0, all.len());
        loop {
            let i = if forward {
                low + memmem::find(&all[low..high], &part)?
            } else {
                memmem::rfind(&all[low..high], &part)?
            };
            if i % width == 0 {
                return Some(i / width);
            }
            if forward {
                low = i + 1;
            } else {
                high = i + part.len() - 1;
            }
        }
    }

    /// How often `part` is among these, each time after the one before.
    fn count(self, part: Self) -> usize {
        match part.len() {
            0 => return self.len() + 1,
            1 => {
                let c = part.get(0);
                return match self {
                    Self::One(s) => {
                        u8::try_from(c).map_or(0, |c| memchr::memchr_iter(c, s).count())
                    }
                    Self::Two(s) => s.iter().filter(|&&u| u32::from(u) == c).count(),
                    Self::Four(s) => s.iter().filter(|&&u| u == c).count(),
                };
            }
            _ => {}
        }
        let mut n = 0;
        self.each_place(part, usize::MAX, |_| n += 1);
        n
    }

    /// Call `then` with the places of `part`, which isn't empty, up to `most`.
    fn each_place(self, part: Self, most: usize, mut then: impl FnMut(usize)) {
        let Some(bytes) = part.like(self) else {
            return;
        };
        let (all, width) = (self.bytes(), self.width());
        let finder = memmem::Finder::new(&*bytes);
        let (mut low, mut n) = (0, 0);
        while n < most {
            let Some(i) = finder.find(&all[low..]) else {
                return;
            };
            let i = low + i;
            if i % width == 0 {
                then(i / width);
                n += 1;
                low = i + bytes.len();
            } else {
                low = i + 1;
            }
        }
    }
}

/// `s` as text, if all of it is ASCII.
#[inline]
fn ascii(s: &[u8]) -> Option<&str> {
    // SAFETY: ASCII is UTF-8.
    s.is_ascii()
        .then(|| unsafe { std::str::from_utf8_unchecked(s) })
}

/// A string of the characters `parts`, which are `len` in all and of which
/// `bits` is at least the widest: a new reference.
fn build<'a>(len: usize, bits: u32, parts: impl Iterator<Item = Chars<'a>>) -> *mut PyObject {
    if len <= SHORT && bits < 0x80 {
        let mut room = [0u8; SHORT];
        let mut n = 0;
        for part in parts {
            // SAFETY: `len` in all, and each is ASCII.
            unsafe { each!(part, s => put(s, room.as_mut_ptr().add(n))) };
            n += part.len();
        }
        // (C may have written something else in a string that says it's ASCII.)
        return match ascii(&room[..n]) {
            Some(text) => crate::texts::make(text),
            None => make(Chars::One(&room[..n])),
        };
    }
    let (p, data, width) = crate::mirror::new_text(len, bits);
    if p.is_null() {
        unsafe { crate::errors::PyErr_NoMemory() };
        return p;
    }
    let mut n = 0;
    for part in parts {
        // SAFETY: there's room for `len`, each of which fits.
        unsafe {
            let to = data.add(n * width);
            match width {
                1 => each!(part, s => put(s, to)),
                2 => each!(part, s => put(s, to.cast::<u16>())),
                _ => each!(part, s => put(s, to.cast::<u32>())),
            }
        }
        n += part.len();
    }
    debug_assert_eq!(n, len);
    if crate::mirror::keeps_strings() {
        // (One to be found again by its text.)
        let value = unsafe { crate::object::clone_object(p) };
        unsafe { Py_DecRef(p) };
        return crate::object::into_owned(value);
    }
    p
}

/// A string of these characters: a new reference.
pub(crate) fn make(chars: Chars<'_>) -> *mut PyObject {
    build(chars.len(), chars.bits(), std::iter::once(chars))
}

/// A `str` that C passed, or a copy of one of a subclass.
struct Text {
    p: *mut PyObject,
    own: bool,
}

impl Text {
    /// # Safety
    /// `p` must be null or live, and outlive this.
    #[inline]
    unsafe fn new(p: *mut PyObject) -> Option<Self> {
        if p.is_null() {
            return None;
        }
        if unsafe { crate::mirror::unicode_len(p) }.is_some() {
            return Some(Self { p, own: false });
        }
        match unsafe { crate::object::clone_object_value(p) } {
            value @ (Object::Str(_) | Object::WStr(_)) => Some(Self {
                p: crate::object::into_owned(value),
                own: true,
            }),
            _ => None,
        }
    }

    /// [`Self::new`], with a `TypeError` for anything else.
    #[inline]
    unsafe fn get(p: *mut PyObject) -> Option<Self> {
        let text = unsafe { Self::new(p) };
        if text.is_none() {
            unsafe { not_text(p) };
        }
        text
    }

    #[inline]
    fn chars(&self) -> Chars<'_> {
        unsafe { crate::mirror::unicode_chars(self.p) }
    }

    /// The most that its characters can be, by its form.
    #[inline]
    fn most(&self) -> u32 {
        unsafe { crate::mirror::unicode_most(self.p) }
    }

    /// The string itself: a new reference.
    fn whole(&self) -> *mut PyObject {
        unsafe { Py_IncRef(self.p) };
        self.p
    }
}

impl Drop for Text {
    #[inline]
    fn drop(&mut self) {
        if self.own {
            unsafe { Py_DecRef(self.p) };
        }
    }
}

/// The name of the type of `p`, for an error.
unsafe fn name_of(p: *mut PyObject) -> String {
    unsafe { crate::object::clone_object(p) }.type_name_owned()
}

#[cold]
unsafe fn not_text(p: *mut PyObject) {
    if p.is_null() {
        unsafe { crate::errors::PyErr_BadInternalCall() };
    } else {
        set_type_error(format!("must be str, not {}", unsafe { name_of(p) }));
    }
}

fn system_error(text: String) {
    crate::errors::set_pending_system_error(text);
}

/// CPython's `ADJUST_INDICES`: bounds that count from the end if they're
/// negative, the second cut to what there is.
#[inline]
fn bounds(start: PySsizeT, end: PySsizeT, len: usize) -> (usize, usize) {
    let len = len as PySsizeT;
    let from_end = |i: PySsizeT| if i < 0 { (i + len).max(0) } else { i };
    (from_end(start) as usize, from_end(end.min(len)) as usize)
}

fn out(result: Result<Object, RuntimeError>) -> *mut PyObject {
    match result {
        Ok(Object::List(items)) => crate::bare::list_of(items.take()),
        Ok(value) => crate::object::into_owned(value),
        Err(e) => {
            crate::errors::set_pending_from_runtime(e);
            ptr::null_mut()
        }
    }
}

/// `PyUnicode_Substring(text, start, end)`: `text[start:end]`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Substring(
    text: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
) -> *mut PyObject {
    let Some(text) = (unsafe { Text::get(text) }) else {
        return ptr::null_mut();
    };
    let chars = text.chars();
    let end = end.min(chars.len() as PySsizeT);
    if start == 0 && end as usize == chars.len() {
        return text.whole();
    }
    if start < 0 || end < 0 {
        set_index_error("string index out of range");
        return ptr::null_mut();
    }
    if start >= end {
        return crate::texts::make("");
    }
    make(chars.part(start as usize, end as usize))
}

/// The character `i` of `text`, as `text[i]` is, for an `i` that isn't
/// negative; `None` if `text` isn't a `str`, or has no such character.
///
/// # Safety
/// `text` must be live.
pub(crate) unsafe fn item(text: *mut PyObject, i: usize) -> Option<*mut PyObject> {
    let n = unsafe { crate::mirror::unicode_len(text) }?;
    if i >= n {
        return None;
    }
    let chars = unsafe { crate::mirror::unicode_chars(text) };
    Some(make(chars.part(i, i + 1)))
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Concat(a: *mut PyObject, b: *mut PyObject) -> *mut PyObject {
    let (Some(left), Some(right)) = (unsafe { (Text::get(a), Text::new(b)) }) else {
        if crate::errors::pending().is_none() {
            let name = if b.is_null() {
                "NULL".to_owned()
            } else {
                unsafe { name_of(b) }
            };
            set_type_error(format!("can only concatenate str (not \"{name}\") to str"));
        }
        return ptr::null_mut();
    };
    let (x, y) = (left.chars(), right.chars());
    if y.len() == 0 {
        return left.whole();
    }
    if x.len() == 0 {
        return right.whole();
    }
    let most = left.most().max(right.most());
    build(x.len() + y.len(), most, [x, y].into_iter())
}

/// `text * times`, if that is a `str` and there may be room for it.
///
/// # Safety
/// `text` must be live.
pub(crate) unsafe fn repeat(text: *mut PyObject, times: usize) -> Option<*mut PyObject> {
    unsafe { crate::mirror::unicode_len(text) }?;
    let text = unsafe { Text::new(text) }?;
    let len = text.chars().len().checked_mul(times)?;
    if len > 1 << 30 {
        return None;
    }
    let most = if len == 0 { 0 } else { text.most() };
    Some(build(len, most, std::iter::repeat_n(text.chars(), times)))
}

/// `PyUnicode_FromObject(o)`: an exact `str` is itself, one of a subclass a
/// copy that is exact.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromObject(o: *mut PyObject) -> *mut PyObject {
    match unsafe { Text::new(o) } {
        Some(text) => text.whole(),
        None => {
            if o.is_null() {
                unsafe { crate::errors::PyErr_BadInternalCall() };
            } else {
                let name = unsafe { name_of(o) };
                set_type_error(format!("Can't convert '{name}' object to str implicitly"));
            }
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_CompareWithASCIIString(
    text: *mut PyObject,
    with: *const c_char,
) -> c_int {
    if with.is_null() {
        return -1;
    }
    let Some(text) = (unsafe { Text::new(text) }) else {
        return -1;
    };
    // (Which is read as Latin-1.)
    let with = Chars::One(unsafe { CStr::from_ptr(with) }.to_bytes());
    text.chars().order(with) as c_int
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Compare(a: *mut PyObject, b: *mut PyObject) -> c_int {
    match unsafe { (Text::new(a), Text::new(b)) } {
        (Some(_), Some(_)) if a == b => 0,
        (Some(x), Some(y)) => x.chars().order(y.chars()) as c_int,
        _ => {
            if a.is_null() || b.is_null() {
                unsafe { crate::errors::PyErr_BadInternalCall() };
            } else {
                let (a, b) = unsafe { (name_of(a), name_of(b)) };
                set_type_error(format!("Can't compare {a} and {b}"));
            }
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_RichCompare(
    a: *mut PyObject,
    b: *mut PyObject,
    op: c_int,
) -> *mut PyObject {
    let answer = |p: *mut PyObject| {
        unsafe { Py_IncRef(p) };
        p
    };
    let (Some(x), Some(y)) = (unsafe { (Text::new(a), Text::new(b)) }) else {
        return answer(crate::singletons::not_implemented_ptr());
    };
    let (x, y) = (x.chars(), y.chars());
    let holds = match op {
        2 => a == b || x.same(y),
        3 => a != b && !x.same(y),
        0 => x.order(y).is_lt(),
        1 => x.order(y).is_le(),
        4 => x.order(y).is_gt(),
        5 => x.order(y).is_ge(),
        _ => {
            unsafe { crate::errors::PyErr_BadArgument() };
            return ptr::null_mut();
        }
    };
    answer(if holds {
        crate::singletons::true_ptr()
    } else {
        crate::singletons::false_ptr()
    })
}

/// `_PyUnicode_Equal(a, b)`: whether two `str` are equal.
#[no_mangle]
pub unsafe extern "C" fn _PyUnicode_Equal(a: *mut PyObject, b: *mut PyObject) -> c_int {
    c_int::from(
        a == b
            || matches!(unsafe { (Text::new(a), Text::new(b)) }, (Some(x), Some(y))
                if x.chars().same(y.chars())),
    )
}

/// Whether `text` is the UTF-8 `with`.
unsafe fn equal_utf8(text: *mut PyObject, with: &[u8]) -> c_int {
    let Some(text) = (unsafe { Text::new(text) }) else {
        return 0;
    };
    let chars = text.chars();
    c_int::from(match (chars, text.most()) {
        (Chars::One(s), 0..=0x7F) => s == with,
        _ => std::str::from_utf8(with).is_ok_and(|with| chars.is(with)),
    })
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_EqualToUTF8(text: *mut PyObject, with: *const c_char) -> c_int {
    if with.is_null() {
        return 0;
    }
    unsafe { equal_utf8(text, CStr::from_ptr(with).to_bytes()) }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_EqualToUTF8AndSize(
    text: *mut PyObject,
    with: *const c_char,
    size: PySsizeT,
) -> c_int {
    if with.is_null() {
        return 0;
    }
    let with = unsafe { std::slice::from_raw_parts(with.cast::<u8>(), size.max(0) as usize) };
    unsafe { equal_utf8(text, with) }
}

/// `PyUnicode_CopyCharacters(to, to_start, from, from_start, how_many)`:
/// writes characters of `from` in a string that C is making, and returns how
/// many.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_CopyCharacters(
    to: *mut PyObject,
    to_start: PySsizeT,
    from: *mut PyObject,
    from_start: PySsizeT,
    how_many: PySsizeT,
) -> PySsizeT {
    let (Some(target), Some(source)) = (unsafe { (Text::new(to), Text::new(from)) }) else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    };
    let chars = source.chars();
    let room = target.chars().len() as PySsizeT;
    if from_start < 0 || from_start > chars.len() as PySsizeT {
        set_index_error("string index out of range");
        return -1;
    }
    if to_start < 0 || to_start > room {
        set_index_error("string index out of range");
        return -1;
    }
    if how_many < 0 {
        system_error("how_many cannot be negative".to_owned());
        return -1;
    }
    let n = how_many.min(chars.len() as PySsizeT - from_start);
    if to_start + n > room {
        system_error(format!(
            "Cannot write {n} characters at {to_start} in a string of {room} characters"
        ));
        return -1;
    }
    if n == 0 {
        return 0;
    }
    if !unsafe { crate::mirror::is_str_buffer(to) } {
        system_error("Cannot modify a string currently used".to_owned());
        return -1;
    }
    let part = chars.part(from_start as usize, (from_start + n) as usize);
    let (most, target_most) = (part.bits(), target.most());
    if most > target_most {
        system_error(format!(
            "Cannot copy {} characters into a string of {} characters",
            form(most),
            form(target_most)
        ));
        return -1;
    }
    // SAFETY: there's room for them, and each fits. (Where the two are one
    // string, the parts may overlap.)
    unsafe {
        let (data, width) = crate::mirror::unicode_data(to);
        let at = data.add(to_start as usize * width);
        if to == from {
            ptr::copy(part.bytes().as_ptr(), at, n as usize * width);
        } else {
            match width {
                1 => each!(part, s => put(s, at)),
                2 => each!(part, s => put(s, at.cast::<u16>())),
                _ => each!(part, s => put(s, at.cast::<u32>())),
            }
        }
    }
    n
}

/// The name of the form that holds characters of these bits.
fn form(bits: u32) -> &'static str {
    match bits {
        0..=0x7F => "ascii",
        0x80..=0xFF => "latin1",
        0x100..=0xFFFF => "UCS2",
        _ => "UCS4",
    }
}

/// `PyUnicode_Fill(text, start, length, c)`: writes `c` over characters of a
/// string that C is making, and returns how many.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Fill(
    text: *mut PyObject,
    start: PySsizeT,
    length: PySsizeT,
    c: u32,
) -> PySsizeT {
    let Some(target) = (unsafe { Text::new(text) }) else {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return -1;
    };
    if !unsafe { crate::mirror::is_str_buffer(text) } {
        system_error("Cannot modify a string currently used".to_owned());
        return -1;
    }
    if c > target.most() {
        set_value_error("fill character is bigger than the string maximum character");
        return -1;
    }
    if start < 0 {
        set_index_error("string index out of range");
        return -1;
    }
    let n = length.min(target.chars().len() as PySsizeT - start);
    if n <= 0 {
        return 0;
    }
    // SAFETY: the string has these, and `c` fits.
    unsafe {
        let (data, width) = crate::mirror::unicode_data(text);
        let (at, n) = (start as usize, n as usize);
        match width {
            1 => ptr::write_bytes(data.add(at), c as u8, n),
            2 => std::slice::from_raw_parts_mut(data.cast::<u16>().add(at), n).fill(c as u16),
            _ => std::slice::from_raw_parts_mut(data.cast::<u32>().add(at), n).fill(c),
        }
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Contains(text: *mut PyObject, part: *mut PyObject) -> c_int {
    let Some(sub) = (unsafe { Text::new(part) }) else {
        if part.is_null() {
            unsafe { crate::errors::PyErr_BadInternalCall() };
        } else {
            let name = unsafe { name_of(part) };
            set_type_error(format!(
                "'in <string>' requires string as left operand, not {name}"
            ));
        }
        return -1;
    };
    let Some(text) = (unsafe { Text::get(text) }) else {
        return -1;
    };
    c_int::from(text.chars().find(sub.chars(), true).is_some())
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_IsIdentifier(text: *mut PyObject) -> c_int {
    use weavepy_vm::unicode_case::{is_xid_continue, is_xid_start};
    let Some(text) = (unsafe { Text::new(text) }) else {
        return 0;
    };
    let chars = text.chars();
    let is = |i: usize, test: fn(char) -> bool| char::from_u32(chars.get(i)).is_some_and(test);
    c_int::from(
        chars.len() > 0
            && is(0, |c| c == '_' || is_xid_start(c))
            && (1..chars.len()).all(|i| is(i, is_xid_continue)),
    )
}

/// `PyUnicode_Find(text, part, start, end, direction)`: the place of `part`
/// in `text[start:end]`, the first or (for a negative direction) the last;
/// -1 if there is none, -2 with an error.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Find(
    text: *mut PyObject,
    part: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
    direction: c_int,
) -> PySsizeT {
    let (Some(text), Some(part)) = (unsafe { (Text::get(text), Text::get(part)) }) else {
        return -2;
    };
    let chars = text.chars();
    let (start, end) = bounds(start, end, chars.len());
    if start > end {
        return -1;
    }
    match chars.part(start, end).find(part.chars(), direction > 0) {
        Some(i) => (start + i) as PySsizeT,
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FindChar(
    text: *mut PyObject,
    c: u32,
    start: PySsizeT,
    end: PySsizeT,
    direction: c_int,
) -> PySsizeT {
    let Some(text) = (unsafe { Text::get(text) }) else {
        return -2;
    };
    let chars = text.chars();
    let (start, end) = bounds(start, end, chars.len());
    if start >= end {
        return -1;
    }
    match chars.part(start, end).find_one(c, direction > 0) {
        Some(i) => (start + i) as PySsizeT,
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Tailmatch(
    text: *mut PyObject,
    part: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
    direction: c_int,
) -> PySsizeT {
    let (Some(text), Some(part)) = (unsafe { (Text::get(text), Text::get(part)) }) else {
        return -1;
    };
    let (chars, part) = (text.chars(), part.chars());
    let (start, end) = bounds(start, end, chars.len());
    if start > end || part.len() > end - start {
        return 0;
    }
    let at = if direction > 0 {
        end - part.len()
    } else {
        start
    };
    PySsizeT::from(chars.part(at, at + part.len()).same(part))
}

/// `PyUnicode_Count(text, part, start, end)`: how often `part` is in
/// `text[start:end]`, each time after the one before.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Count(
    text: *mut PyObject,
    part: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
) -> PySsizeT {
    let (Some(text), Some(part)) = (unsafe { (Text::get(text), Text::get(part)) }) else {
        return -1;
    };
    let chars = text.chars();
    let (start, end) = bounds(start, end, chars.len());
    if start > end {
        return 0;
    }
    chars.part(start, end).count(part.chars()) as PySsizeT
}

/// The arguments of a method of `text`, one that takes another string (or
/// none, for a null one) and a number.
unsafe fn split_args(
    text: *mut PyObject,
    separator: *mut PyObject,
    most: PySsizeT,
) -> Option<[Object; 3]> {
    let check = |p| {
        unsafe { Text::get(p) }?;
        Some(unsafe { crate::object::clone_object_value(p) })
    };
    let text = check(text)?;
    let separator = if separator.is_null() {
        Object::None
    } else {
        check(separator)?
    };
    Some([text, separator, Object::Int(most as i64)])
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Split(
    s: *mut PyObject,
    sep: *mut PyObject,
    max_split: PySsizeT,
) -> *mut PyObject {
    match unsafe { split_args(s, sep, max_split) } {
        Some(args) => out(text::split(&args)),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_RSplit(
    s: *mut PyObject,
    sep: *mut PyObject,
    max_split: PySsizeT,
) -> *mut PyObject {
    match unsafe { split_args(s, sep, max_split) } {
        Some(args) => out(text::rsplit(&args)),
        None => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Splitlines(s: *mut PyObject, keepends: c_int) -> *mut PyObject {
    match unsafe { split_args(s, ptr::null_mut(), 0) } {
        Some([s, ..]) => out(text::splitlines(&[s, Object::Bool(keepends != 0)])),
        None => ptr::null_mut(),
    }
}

/// `text.partition(separator)`, or `rpartition`.
unsafe fn partition(text: *mut PyObject, separator: *mut PyObject, forward: bool) -> *mut PyObject {
    let (Some(text), Some(part)) = (unsafe { (Text::get(text), Text::get(separator)) }) else {
        return ptr::null_mut();
    };
    let (chars, by) = (text.chars(), part.chars());
    if by.len() == 0 {
        set_value_error("empty separator");
        return ptr::null_mut();
    }
    let empty = || crate::texts::make("");
    let three = match chars.find(by, forward) {
        Some(i) => [
            make(chars.part(0, i)),
            part.whole(),
            make(chars.part(i + by.len(), chars.len())),
        ],
        None if forward => [text.whole(), empty(), empty()],
        None => [empty(), empty(), text.whole()],
    };
    let (p, slots) = crate::bare::unfilled(3);
    for (i, item) in three.into_iter().enumerate() {
        unsafe { *slots.add(i) = item };
    }
    p
}

/// `PyUnicode_Partition(text, separator)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Partition(
    text: *mut PyObject,
    separator: *mut PyObject,
) -> *mut PyObject {
    unsafe { partition(text, separator, true) }
}

/// `PyUnicode_RPartition(text, separator)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_RPartition(
    text: *mut PyObject,
    separator: *mut PyObject,
) -> *mut PyObject {
    unsafe { partition(text, separator, false) }
}

/// `PyUnicode_Join(separator, items)`; a null separator is a space.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Join(
    separator: *mut PyObject,
    items: *mut PyObject,
) -> *mut PyObject {
    if items.is_null() {
        return ptr::null_mut();
    }
    /// New references, let go of when done.
    struct Held(Vec<*mut PyObject>);
    impl Drop for Held {
        fn drop(&mut self) {
            for p in self.0.drain(..) {
                unsafe { Py_DecRef(p) };
            }
        }
    }
    let mut held = Held(Vec::new());
    if let Some(of) = unsafe { crate::seqs::Seq::of(items) } {
        unsafe {
            held.0.reserve(of.len());
            let mut i = 0;
            while i < of.len() {
                held.0.push(of.at(i));
                i += 1;
            }
        }
    } else {
        let it = unsafe { crate::abstract_::PyObject_GetIter(items) };
        if it.is_null() {
            if unsafe { crate::errors::PyErr_ExceptionMatches(crate::errors::PyExc_TypeError) } != 0
            {
                set_type_error("can only join an iterable");
            }
            return ptr::null_mut();
        }
        loop {
            let item = unsafe { crate::abstract_::PyIter_Next(it) };
            if item.is_null() {
                break;
            }
            held.0.push(item);
        }
        unsafe { Py_DecRef(it) };
        if crate::errors::pending().is_some() {
            return ptr::null_mut();
        }
    }
    if held.0.is_empty() {
        return crate::texts::make("");
    }
    if let [item] = held.0[..] {
        if unsafe { crate::mirror::unicode_len(item) }.is_some() {
            unsafe { Py_IncRef(item) };
            return item;
        }
    }
    let between = if separator.is_null() {
        None
    } else {
        let Some(between) = (unsafe { Text::new(separator) }) else {
            let name = unsafe { name_of(separator) };
            set_type_error(format!("separator: expected str instance, {name} found"));
            return ptr::null_mut();
        };
        Some(between)
    };
    let space = Chars::One(b" ");
    let by = between.as_ref().map_or(space, Text::chars);
    let mut len = by.len() * (held.0.len() - 1);
    let mut most = match &between {
        Some(between) if len > 0 => between.most(),
        _ => 0,
    };
    let mut texts = Vec::with_capacity(held.0.len());
    for (i, &item) in held.0.iter().enumerate() {
        let Some(text) = (unsafe { Text::new(item) }) else {
            let name = unsafe { name_of(item) };
            set_type_error(format!(
                "sequence item {i}: expected str instance, {name} found"
            ));
            return ptr::null_mut();
        };
        len += text.chars().len();
        most = most.max(text.most());
        texts.push(text);
    }
    let empty = Chars::One(b"");
    build(
        len,
        most,
        texts
            .iter()
            .enumerate()
            .flat_map(|(i, text)| [if i == 0 { empty } else { by }, text.chars()]),
    )
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Replace(
    text: *mut PyObject,
    part: *mut PyObject,
    by: *mut PyObject,
    most: PySsizeT,
) -> *mut PyObject {
    let (Some(of), Some(old), Some(new)) =
        (unsafe { (Text::get(text), Text::get(part), Text::get(by)) })
    else {
        return ptr::null_mut();
    };
    let (chars, old, new) = (of.chars(), old.chars(), new.chars());
    if old.len() == 0 {
        // (Between any two characters, and at both ends.)
        let value = |p| unsafe { crate::object::clone_object_value(p) };
        let args = [
            value(text),
            value(part),
            value(by),
            Object::Int(most as i64),
        ];
        return out(text::replace(&args));
    }
    let mut places = Vec::new();
    let most = usize::try_from(most).unwrap_or(usize::MAX);
    if old.len() <= chars.len() {
        chars.each_place(old, most, |i| places.push(i));
    }
    if places.is_empty() || old.same(new) {
        return of.whole();
    }
    // (What goes may have been the widest, so that it takes a look at all.)
    let (mut parts, mut at) = (Vec::with_capacity(2 * places.len() + 1), 0);
    for i in places {
        parts.push(chars.part(at, i));
        parts.push(new);
        at = i + old.len();
    }
    parts.push(chars.part(at, chars.len()));
    let len = parts.iter().map(|part| part.len()).sum();
    let bits = parts.iter().fold(0, |all, part| all | part.bits());
    build(len, bits, parts.into_iter())
}

/// `PyUnicode_FromKindAndData(kind, data, size)`: a string of `size`
/// characters of `kind` bytes each. (One byte is a character of Latin-1.)
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromKindAndData(
    kind: c_int,
    data: *const c_void,
    size: PySsizeT,
) -> *mut PyObject {
    if size < 0 {
        set_value_error("size must be positive");
        return ptr::null_mut();
    }
    if !matches!(kind, 1 | 2 | 4) {
        system_error("invalid kind".to_owned());
        return ptr::null_mut();
    }
    if size == 0 || data.is_null() {
        return crate::texts::make("");
    }
    if !(data as usize).is_multiple_of(kind as usize) {
        // (A field of a packed struct, say.)
        let mut all = vec![0u32; size as usize];
        for (i, to) in all.iter_mut().enumerate() {
            *to = unsafe {
                match kind {
                    2 => u32::from(data.cast::<u16>().add(i).read_unaligned()),
                    _ => data.cast::<u32>().add(i).read_unaligned(),
                }
            };
        }
        return make(Chars::Four(&all));
    }
    make(unsafe { Chars::at(data.cast(), kind as u32, size as usize) })
}

/// Write the characters of `chars` as `wchar_t` to `to`, `room` at most, and
/// return how many units that is; with a null `to`, how many it would be.
/// (With 16 bits to a `wchar_t`, a character may take two.)
unsafe fn widen(chars: Chars<'_>, to: *mut libc::wchar_t, room: usize) -> usize {
    if std::mem::size_of::<libc::wchar_t>() == 4 || !matches!(chars, Chars::Four(_)) {
        let n = chars.len().min(room);
        if !to.is_null() {
            unsafe {
                if std::mem::size_of::<libc::wchar_t>() == 4 {
                    each!(chars.part(0, n), s => put(s, to.cast::<u32>()));
                } else {
                    each!(chars.part(0, n), s => put(s, to.cast::<u16>()));
                }
            }
        }
        return n;
    }
    let to = to.cast::<u16>();
    let mut n = 0;
    for i in 0..chars.len() {
        let c = chars.get(i);
        let pair = c >= 0x1_0000;
        let units = if pair {
            [
                0xD800 | ((c - 0x1_0000) >> 10) as u16,
                0xDC00 | (c & 0x3FF) as u16,
            ]
        } else {
            [c as u16, 0]
        };
        for &unit in &units[..=usize::from(pair)] {
            if n == room {
                return n;
            }
            if !to.is_null() {
                unsafe { *to.add(n) = unit };
            }
            n += 1;
        }
    }
    n
}

/// `PyUnicode_AsWideChar(text, to, size)`: writes at most `size` units (a null
/// after them only if there is room) and returns how many; with a null `to`,
/// what the whole string needs, with its null.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsWideChar(
    text: *mut PyObject,
    to: *mut libc::wchar_t,
    size: PySsizeT,
) -> PySsizeT {
    let Some(text) = (unsafe { Text::get(text) }) else {
        return -1;
    };
    if to.is_null() {
        return unsafe { widen(text.chars(), to, usize::MAX) } as PySsizeT + 1;
    }
    let room = size.max(0) as usize;
    let n = unsafe { widen(text.chars(), to, room) };
    if n < room {
        unsafe { *to.add(n) = 0 };
    }
    n as PySsizeT
}

/// `PyUnicode_AsWideCharString(text, size)`: a copy from `PyMem_Malloc` with a
/// null after it, whose length (without that) goes to `size`; with a null
/// `size`, a null character in the string is a `ValueError`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsWideCharString(
    text: *mut PyObject,
    size: *mut PySsizeT,
) -> *mut libc::wchar_t {
    let Some(text) = (unsafe { Text::get(text) }) else {
        return ptr::null_mut();
    };
    let chars = text.chars();
    if size.is_null() && chars.find_one(0, true).is_some() {
        set_value_error("embedded null character");
        return ptr::null_mut();
    }
    let n = unsafe { widen(chars, ptr::null_mut(), usize::MAX) };
    let bytes = (n + 1) * std::mem::size_of::<libc::wchar_t>();
    let to = unsafe { crate::memory::PyMem_Malloc(bytes) }.cast::<libc::wchar_t>();
    if to.is_null() {
        unsafe { crate::errors::PyErr_NoMemory() };
        return to;
    }
    unsafe {
        widen(chars, to, n);
        *to.add(n) = 0;
        if !size.is_null() {
            *size = n as PySsizeT;
        }
    }
    to
}

/// `PyUnicode_AsUCS4(text, to, size, copy_null)`: writes the characters to
/// `to`, and a null after them if asked for.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUCS4(
    text: *mut PyObject,
    to: *mut u32,
    size: PySsizeT,
    copy_null: c_int,
) -> *mut u32 {
    if to.is_null() || size < 0 {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let Some(text) = (unsafe { Text::get(text) }) else {
        return ptr::null_mut();
    };
    let chars = text.chars();
    if (size as usize) < chars.len() + usize::from(copy_null != 0) {
        system_error("string is longer than the buffer".to_owned());
        if copy_null != 0 && size > 0 {
            unsafe { *to = 0 };
        }
        return ptr::null_mut();
    }
    unsafe {
        each!(chars, s => put(s, to));
        if copy_null != 0 {
            *to.add(chars.len()) = 0;
        }
    }
    to
}

/// `PyUnicode_AsUCS4Copy(text)`: the same, in memory from `PyMem_Malloc`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUCS4Copy(text: *mut PyObject) -> *mut u32 {
    let Some(text) = (unsafe { Text::get(text) }) else {
        return ptr::null_mut();
    };
    let chars = text.chars();
    let to = unsafe { crate::memory::PyMem_Malloc((chars.len() + 1) * 4) }.cast::<u32>();
    if to.is_null() {
        unsafe { crate::errors::PyErr_NoMemory() };
        return to;
    }
    unsafe {
        each!(chars, s => put(s, to));
        *to.add(chars.len()) = 0;
    }
    to
}
