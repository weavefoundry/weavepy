//! Native fast paths for the `datetime` types.
//!
//! WeavePy's `datetime` classes are the pure-Python `_pydatetime` ones
//! (which also serve as `_datetime`). CPython runs their operations in C;
//! interpreted, one `datetime + timedelta` is a dozen Python calls. This
//! module gives the hot operations — arithmetic, comparisons, the field
//! getters, `weekday`/`toordinal`, `isoformat`, `strftime` with numeric
//! directives, `fromisoformat` for the common shapes, `date.replace` and
//! `datetime.date()` — native bodies that work directly on the classes'
//! `__slots__` storage.
//!
//! [`install`] (called at the end of `_pydatetime`'s module body) marks the
//! *exact* classes with a [`TypeObject::native_kind`], puts the native
//! callables in their class dicts, and records the resulting class
//! versions. A native body serves only exact-class operands whose fields
//! hold plain ints. A value keeps any `tzinfo` object; what needs its
//! offset is served for `None`, an exact `timezone`, and a
//! `zoneinfo.ZoneInfo` (whose data `stdlib::zoneinfo_native` reads in
//! place). Anything else — subclasses, other `tzinfo` classes' offsets,
//! unusual arguments, and every error whose message the Python code
//! owns — calls the original Python method it replaced, so observable
//! behavior is unchanged. The
//! pure fast halves are registered as leaf entries, so the dispatch loop
//! runs them inline; the loop's operator and field shortcuts
//! ([`leaf_binop`], [`leaf_compare`], [`leaf_field`]) apply only while a
//! class is in the state [`install`] left it in.
//!
//! The natives build exact `timedelta`, `date` and `datetime` instances
//! with packed storage ([`PackedSlots`]): the fields as two machine words
//! instead of a vector of objects, as CPython's C structs hold them. The
//! exact classes' constructors (keywords included), arithmetic, and
//! `fromisoformat` produce such values, and a dead one returns to its
//! class set's [`Pool`], so a value's life costs no allocation. Python
//! code reading a slot (`self._year`) sees field objects built on first
//! use; writing one turns the storage back into a plain field vector.
//!
//! Exact-class instances are never cycle-collector tracked: CPython's C
//! datetime types are not GC types either (a cycle through `tzinfo` is
//! uncollectable there too), and their fields are ints, `None` and the
//! `tzinfo` reference.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::{overflow_error, type_error, RuntimeError};
use crate::object::{BuiltinFn, DictKey, Object};
use crate::shared_value::{SharedSlice, SharedStr};
use crate::sync::{Rc, Weak};
use crate::types::{PyInstance, SlotStorage, TypeObject};

pub(crate) const KIND_TIMEDELTA: u8 = 1;
pub(crate) const KIND_DATE: u8 = 2;
pub(crate) const KIND_TIME: u8 = 3;
pub(crate) const KIND_DATETIME: u8 = 4;
pub(crate) const KIND_TIMEZONE: u8 = 5;
/// The `decimal` kind (see `stdlib::decimal_native`): every entry point
/// here hands it over before reading the `datetime` state.
use super::decimal_native::KIND_DECIMAL;

const MAX_ORDINAL: i64 = 3_652_059;
const MAX_DAYS: i128 = 999_999_999;
const US_PER_DAY: i128 = 86_400_000_000;

// Slot positions as the classes' `__new__` assigns them. They are hints:
// a lookup falls back to the name for an instance built another way
// (unpickling, `copy`).
const TD_DAYS: usize = 0;
const TD_SECONDS: usize = 1;
const TD_US: usize = 2;
const D_YEAR: usize = 0;
const D_MONTH: usize = 1;
const D_DAY: usize = 2;
const DT_HOUR: usize = 3;
const DT_MINUTE: usize = 4;
const DT_SECOND: usize = 5;
const DT_US: usize = 6;
const DT_TZINFO: usize = 7;
const DT_FOLD: usize = 9;
const TZ_OFFSET: usize = 0;
// A `time`'s slots, in the order its `__slots__` names them.
const T_HOUR: usize = 0;
const T_MINUTE: usize = 1;
const T_SECOND: usize = 2;
const T_US: usize = 3;
const T_TZINFO: usize = 4;
const T_FOLD: usize = 6;
const TIME_SLOTS: [&str; 7] = [
    "_hour",
    "_minute",
    "_second",
    "_microsecond",
    "_tzinfo",
    "_hashcode",
    "_fold",
];

// ---------------------------------------------------------------------
// Packed storage.

/// A natively built `timedelta`, `date` or `datetime`, packed into two
/// words: the instance's slot storage (see `SlotData::Packed`) instead
/// of a vector of field objects. CPython's C types store these as C
/// struct members; packing gets WeavePy the same allocation-free
/// representation, and the natives read a field with a shift.
///
/// - `datetime` and `date`: `word` holds the fields in chronological
///   significance (see [`pack_dt`]), so two naive values compare as
///   `word >> 1`; `aux` owns the `tzinfo` (an `Rc<PyInstance>` turned
///   into a raw pointer), or is `0` for `None`.
/// - `timedelta`: `word` is the days (as `i64`), `aux` the seconds and
///   microseconds (`seconds << 20 | microseconds`).
///
/// Code that reads a slot by reference (a slot descriptor serving
/// `self._year` in a Python method, `copy`, the collector) gets a copy
/// of the field objects built on first use and kept until the storage
/// dies or is written; every write first converts the storage to a
/// field vector (`SlotStorage::unpack`).
pub(crate) struct PackedSlots {
    word: u64,
    aux: usize,
    /// The kind (low three bits), and the lazily built field objects (a
    /// thin pointer to `layout().len()` objects; `0` until built).
    meta: AtomicUsize,
}

const META_KIND: usize = 7;

// Bit positions in a `datetime`/`date` word.
const W_FOLD: u32 = 0;
const W_US: u32 = 1;
const W_SS: u32 = 21;
const W_MM: u32 = 27;
const W_HH: u32 = 33;
const W_DAY: u32 = 38;
const W_MONTH: u32 = 43;
const W_YEAR: u32 = 47;

/// A validated `datetime`'s fields as a packed word.
#[inline]
fn pack_dt(f: &Dt) -> u64 {
    ((f.y as u64) << W_YEAR)
        | ((f.m as u64) << W_MONTH)
        | ((f.d as u64) << W_DAY)
        | ((f.hh as u64) << W_HH)
        | ((f.mm as u64) << W_MM)
        | ((f.ss as u64) << W_SS)
        | ((f.us as u64) << W_US)
        | ((f.fold as u64) << W_FOLD)
}

#[inline]
fn bits(word: u64, shift: u32, width: u32) -> i64 {
    ((word >> shift) & ((1 << width) - 1)) as i64
}

/// `(year, month, day)` of a packed `date`/`datetime` word.
#[inline]
fn word_ymd(w: u64) -> (i64, i64, i64) {
    (bits(w, W_YEAR, 14), bits(w, W_MONTH, 4), bits(w, W_DAY, 5))
}

/// `(hour, minute, second, microsecond, fold)` of a packed word.
#[inline]
fn word_time(w: u64) -> (i64, i64, i64, i64, i64) {
    (
        bits(w, W_HH, 5),
        bits(w, W_MM, 6),
        bits(w, W_SS, 6),
        bits(w, W_US, 20),
        bits(w, W_FOLD, 1),
    )
}

/// The packed kinds of a finite `decimal.Decimal` (see
/// `stdlib::decimal_native`); the kind carries the sign. A coefficient
/// that fits in a word is `word`, with `aux` the exponent (as `i64`);
/// the wide kinds hold a coefficient below 2**96 (every one of the
/// default context's 28 digits) as `word` and the high half of `aux`,
/// with a 32-bit exponent in its low half.
pub(crate) const PK_DECIMAL_POS: u8 = 6;
pub(crate) const PK_DECIMAL_NEG: u8 = 7;
pub(crate) const PK_DECIMAL_WIDE_POS: u8 = 3;
pub(crate) const PK_DECIMAL_WIDE_NEG: u8 = 5;

/// The slot layouts packed values describe themselves with, shared by
/// every interpreter: `[timedelta, date, datetime, Decimal]`, in the
/// order the classes' `__new__` (for `Decimal`, `_dec_from_triple`)
/// assigns the slots.
fn layouts() -> &'static [SharedSlice<DictKey>; 4] {
    static LAYOUTS: std::sync::OnceLock<[SharedSlice<DictKey>; 4]> = std::sync::OnceLock::new();
    LAYOUTS.get_or_init(|| {
        let layout = |names: &[&str]| -> SharedSlice<DictKey> {
            names
                .iter()
                .map(|n| DictKey(Object::Str(interned(n))))
                .collect::<Vec<_>>()
                .into()
        };
        [
            layout(&[
                "_days",
                "_seconds",
                "_microseconds",
                "_hashcode",
                "days",
                "seconds",
                "microseconds",
            ]),
            layout(&["_year", "_month", "_day", "_hashcode"]),
            layout(&[
                "_year",
                "_month",
                "_day",
                "_hour",
                "_minute",
                "_second",
                "_microsecond",
                "_tzinfo",
                "_hashcode",
                "_fold",
            ]),
            layout(&["_sign", "_int", "_exp", "_is_special"]),
        ]
    })
}

/// The slot layout of natively built `Decimal`s (packed or not).
pub(crate) fn decimal_layout() -> &'static SharedSlice<DictKey> {
    &layouts()[3]
}

#[inline]
fn layout_of(kind: u8) -> &'static SharedSlice<DictKey> {
    let l = layouts();
    match kind {
        KIND_TIMEDELTA => &l[0],
        KIND_DATE => &l[1],
        PK_DECIMAL_POS | PK_DECIMAL_NEG | PK_DECIMAL_WIDE_POS | PK_DECIMAL_WIDE_NEG => &l[3],
        _ => &l[2],
    }
}

impl PackedSlots {
    #[inline]
    fn new(kind: u8, word: u64, aux: usize) -> Self {
        Self {
            word,
            aux,
            meta: AtomicUsize::new(kind as usize),
        }
    }

    #[inline]
    pub(crate) fn kind(&self) -> u8 {
        (self.meta.load(Ordering::Relaxed) & META_KIND) as u8
    }

    #[inline]
    fn has_tz(&self) -> bool {
        self.kind() == KIND_DATETIME
    }

    /// The owned `tzinfo` pointer (`null` for `None` and other kinds).
    #[inline]
    fn tz_ptr(&self) -> *const PyInstance {
        if self.has_tz() {
            self.aux as *const PyInstance
        } else {
            std::ptr::null()
        }
    }

    /// A new reference to the `tzinfo`.
    #[inline]
    fn tz(&self) -> Object {
        let p = self.tz_ptr();
        if p.is_null() {
            return Object::None;
        }
        // SAFETY: `aux` owns one strong reference; this adds another.
        unsafe {
            Rc::increment_strong_count(p);
            Object::Instance(Rc::from_raw(p))
        }
    }

    pub(crate) fn layout(&self) -> &'static SharedSlice<DictKey> {
        layout_of(self.kind())
    }

    /// The field objects (built on first use; see the type docs).
    pub(crate) fn values(&self) -> &[Object] {
        let len = self.layout().len();
        let m = self.meta.load(Ordering::Acquire);
        let ptr = if m & !META_KIND != 0 {
            (m & !META_KIND) as *const Object
        } else {
            self.materialize()
        };
        // SAFETY: a built copy holds exactly `len` objects and lives until
        // the storage is dropped, cleared or unpacked (all `&mut self`).
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }

    #[cold]
    #[inline(never)]
    fn materialize(&self) -> *const Object {
        let vals = self.build_values().into_boxed_slice();
        let len = vals.len();
        let ptr = Box::into_raw(vals).cast::<Object>();
        let kind = self.kind() as usize;
        match self.meta.compare_exchange(
            kind,
            ptr as usize | kind,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => ptr,
            Err(cur) => {
                // Another reader built a copy first.
                // SAFETY: `ptr` came from `Box::into_raw` just above.
                drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
                (cur & !META_KIND) as *const Object
            }
        }
    }

    fn build_values(&self) -> Vec<Object> {
        let w = self.word;
        match self.kind() {
            PK_DECIMAL_POS | PK_DECIMAL_NEG | PK_DECIMAL_WIDE_POS | PK_DECIMAL_WIDE_NEG => {
                let (sign, coef, exp) = self.decimal().expect("a decimal kind");
                vec![
                    Object::Int(i64::from(sign)),
                    super::decimal_native::digits_object(coef),
                    Object::Int(exp),
                    Object::Bool(false),
                ]
            }
            KIND_TIMEDELTA => {
                let (d, s, us) = self.td();
                vec![
                    Object::Int(d),
                    Object::Int(s),
                    Object::Int(us),
                    Object::Int(-1),
                    Object::Int(d),
                    Object::Int(s),
                    Object::Int(us),
                ]
            }
            KIND_DATE => {
                let (y, m, d) = word_ymd(w);
                vec![
                    Object::Int(y),
                    Object::Int(m),
                    Object::Int(d),
                    Object::Int(-1),
                ]
            }
            _ => {
                let (y, m, d) = word_ymd(w);
                let (hh, mm, ss, us, fold) = word_time(w);
                vec![
                    Object::Int(y),
                    Object::Int(m),
                    Object::Int(d),
                    Object::Int(hh),
                    Object::Int(mm),
                    Object::Int(ss),
                    Object::Int(us),
                    self.tz(),
                    Object::Int(-1),
                    Object::Int(fold),
                ]
            }
        }
    }

    /// The packed form of the finite `Decimal` `(sign, coef, exp)`:
    /// `(kind, word, aux)`, or `None` when it does not pack.
    #[inline]
    pub(crate) fn decimal_parts(sign: u8, coef: u128, exp: i64) -> Option<(u8, u64, usize)> {
        // `aux` holds 64 bits.
        if usize::BITS != 64 {
            return None;
        }
        if let Ok(w) = u64::try_from(coef) {
            let kind = if sign == 1 {
                PK_DECIMAL_NEG
            } else {
                PK_DECIMAL_POS
            };
            return Some((kind, w, exp as usize));
        }
        let hi = u32::try_from(coef >> 64).ok()?;
        let e = i32::try_from(exp).ok()?;
        let kind = if sign == 1 {
            PK_DECIMAL_WIDE_NEG
        } else {
            PK_DECIMAL_WIDE_POS
        };
        Some((kind, coef as u64, (hi as usize) << 32 | e as u32 as usize))
    }

    /// A finite `Decimal` packed as [`Self::decimal_parts`] gave.
    #[inline]
    pub(crate) fn new_decimal((kind, word, aux): (u8, u64, usize)) -> Self {
        Self::new(kind, word, aux)
    }

    /// `(sign, coefficient, exponent)` of a packed `Decimal`.
    #[inline]
    pub(crate) fn decimal(&self) -> Option<(u8, u128, i64)> {
        match self.kind() {
            PK_DECIMAL_POS => Some((0, u128::from(self.word), self.aux as i64)),
            PK_DECIMAL_NEG => Some((1, u128::from(self.word), self.aux as i64)),
            kind @ (PK_DECIMAL_WIDE_POS | PK_DECIMAL_WIDE_NEG) => {
                let hi = (self.aux >> 32) as u128;
                Some((
                    u8::from(kind == PK_DECIMAL_WIDE_NEG),
                    hi << 64 | u128::from(self.word),
                    i64::from(self.aux as u32 as i32),
                ))
            }
            _ => None,
        }
    }

    /// Reuse a pooled packed `Decimal`'s storage for a new value, as
    /// [`Self::decimal_parts`] packs it (the old value's built copy, if
    /// any, was released by [`Self::clear_decimal`]).
    #[inline]
    pub(crate) fn set_decimal(&mut self, (kind, word, aux): (u8, u64, usize)) {
        *self.meta.get_mut() = kind as usize;
        self.word = word;
        self.aux = aux;
    }

    /// Release a dying packed `Decimal`'s built copy (see
    /// `decimal_native::recycle`).
    #[inline]
    pub(crate) fn clear_decimal(&mut self) {
        self.free_values();
    }

    /// `(days, seconds, microseconds)` of a packed `timedelta`.
    #[inline]
    fn td(&self) -> (i64, i64, i64) {
        (
            self.word as i64,
            (self.aux >> 20) as i64,
            (self.aux & 0xF_FFFF) as i64,
        )
    }

    /// Take the field objects, releasing the packed form.
    pub(crate) fn into_values(self) -> Box<[Object]> {
        let this = std::mem::ManuallyDrop::new(self);
        let len = this.layout().len();
        let m = this.meta.load(Ordering::Acquire);
        let vals = if m & !META_KIND != 0 {
            // SAFETY: a built copy of `len` objects (see `materialize`),
            // owned by the storage being consumed.
            unsafe {
                Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    (m & !META_KIND) as *mut Object,
                    len,
                ))
            }
        } else {
            this.build_values().into_boxed_slice()
        };
        this.release_aux();
        vals
    }

    /// Release the owned `tzinfo` reference (the caller forgets `aux`).
    #[inline]
    fn release_aux(&self) {
        let p = self.tz_ptr();
        if !p.is_null() {
            // SAFETY: `aux` owns one strong reference.
            drop(unsafe { Rc::from_raw(p) });
        }
    }

    /// Release the built copy, if any.
    #[inline]
    fn free_values(&mut self) {
        let m = *self.meta.get_mut();
        if m & !META_KIND != 0 {
            let len = self.layout().len();
            *self.meta.get_mut() = m & META_KIND;
            // SAFETY: see `into_values`.
            drop(unsafe {
                Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    (m & !META_KIND) as *mut Object,
                    len,
                ))
            });
        }
    }

    /// Release everything the value owns, keeping the kind (a pooled
    /// instance's storage; see [`recycle`]).
    fn clear(&mut self) {
        self.release_aux();
        self.aux = 0;
        self.free_values();
    }
}

impl Drop for PackedSlots {
    fn drop(&mut self) {
        self.release_aux();
        self.free_values();
    }
}

impl Clone for PackedSlots {
    fn clone(&self) -> Self {
        let p = self.tz_ptr();
        if !p.is_null() {
            // SAFETY: `aux` keeps the allocation alive; the clone owns the
            // added reference.
            unsafe { Rc::increment_strong_count(p) };
        }
        Self::new(self.kind(), self.word, self.aux)
    }
}

impl std::fmt::Debug for PackedSlots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackedSlots")
            .field("kind", &self.kind())
            .field("word", &self.word)
            .field("aux", &self.aux)
            .finish_non_exhaustive()
    }
}

/// The instance's slot storage for a read (no Python code may run while
/// `f` reads).
#[inline(always)]
fn with_slots<R>(i: &PyInstance, f: impl FnOnce(&SlotStorage) -> Option<R>) -> Option<R> {
    // SAFETY: the view is dropped when `f` returns, and `f` runs no code.
    if let Some(s) = unsafe { i.slots.peek() } {
        return f(s);
    }
    let s = i.slots.try_borrow().ok()?;
    f(&s)
}

/// Interned slot and field names.
struct Names {
    days: SharedStr,
    seconds: SharedStr,
    microseconds: SharedStr,
    year: SharedStr,
    month: SharedStr,
    day: SharedStr,
    hour: SharedStr,
    minute: SharedStr,
    second: SharedStr,
    microsecond: SharedStr,
    tzinfo: SharedStr,
    fold: SharedStr,
    offset: SharedStr,
    name: SharedStr,
    // Public field names served by the property getters.
    f_year: SharedStr,
    f_month: SharedStr,
    f_day: SharedStr,
    f_hour: SharedStr,
    f_minute: SharedStr,
    f_second: SharedStr,
    f_microsecond: SharedStr,
    f_tzinfo: SharedStr,
    f_fold: SharedStr,
    f_days: SharedStr,
    f_seconds: SharedStr,
    f_microseconds: SharedStr,
}

fn interned(s: &str) -> SharedStr {
    match crate::stdlib::sys::intern_name(s) {
        Object::Str(s) => s,
        _ => SharedStr::from(s),
    }
}

impl Names {
    fn new() -> Self {
        Self {
            days: interned("_days"),
            seconds: interned("_seconds"),
            microseconds: interned("_microseconds"),
            year: interned("_year"),
            month: interned("_month"),
            day: interned("_day"),
            hour: interned("_hour"),
            minute: interned("_minute"),
            second: interned("_second"),
            microsecond: interned("_microsecond"),
            tzinfo: interned("_tzinfo"),
            fold: interned("_fold"),
            offset: interned("_offset"),
            name: interned("_name"),
            f_year: interned("year"),
            f_month: interned("month"),
            f_day: interned("day"),
            f_hour: interned("hour"),
            f_minute: interned("minute"),
            f_second: interned("second"),
            f_microsecond: interned("microsecond"),
            f_tzinfo: interned("tzinfo"),
            f_fold: interned("fold"),
            f_days: interned("days"),
            f_seconds: interned("seconds"),
            f_microseconds: interned("microseconds"),
        }
    }
}

/// One interpreter's `_pydatetime` classes (held weakly: the natives live
/// in their dicts) and the Python methods the natives replaced.
struct State {
    timedelta: Weak<TypeObject>,
    date: Weak<TypeObject>,
    time: Weak<TypeObject>,
    datetime: Weak<TypeObject>,
    timezone: Weak<TypeObject>,
    /// `tzinfo`, the base of `timezone`.
    tzinfo: Weak<TypeObject>,
    utc: Weak<PyInstance>,
    /// The tuple class `isocalendar()` returns.
    iso_calendar_date: Weak<TypeObject>,
    names: Names,
    /// The slot layouts natively built instances share (see
    /// `SlotStorage::from_layout`), in the order `new_td` / `new_date` /
    /// `new_dt` fill them.
    td_layout: SharedSlice<DictKey>,
    date_layout: SharedSlice<DictKey>,
    dt_layout: SharedSlice<DictKey>,
    /// The `time` class's own slot layout, when it is the seven slots
    /// [`new_time`] fills (a `time` is built over it unpacked).
    time_layout: Option<SharedSlice<DictKey>>,
    /// The `datetime` class's own slot layout (an instance the Python
    /// `__new__` built is laid out over it), and where it holds each
    /// field `dt_fields_slow` reads, in that function's order.
    dt_own: Option<(SharedSlice<DictKey>, [u8; 9])>,
    /// `(kind, name)` → the replaced Python implementation.
    orig: HashMap<(u8, &'static str), Object>,
    /// The `attr_version` at which each exact class was last verified to
    /// resolve the shortcut names (see [`verified`]) to what [`install`]
    /// left there; `0` = never.
    sealed: [std::sync::atomic::AtomicU64; 6],
    /// `(kind, name)` → what the class resolved the name to after
    /// [`install`]: the natives, and the field properties.
    expect: std::sync::OnceLock<Vec<(u8, &'static str, Object)>>,
    /// Dead instances kept for reuse (see [`Pool`]).
    pool: Pool,
    /// The native class methods (`datetime.fromisoformat`, `now`,
    /// `fromtimestamp`, `date.today`): the class kind, the interned name,
    /// the function the `classmethod` wraps and its fast half.
    classmethods: std::sync::OnceLock<Vec<(u8, SharedStr, Object, Fast)>>,
}

/// The dunders and fields the dispatch-loop shortcuts serve without a
/// lookup, per class kind.
const SHORTCUT_NAMES: &[(u8, &str)] = &[
    (KIND_TIMEDELTA, "__add__"),
    (KIND_TIMEDELTA, "__sub__"),
    (KIND_TIMEDELTA, "__mul__"),
    (KIND_TIMEDELTA, "__eq__"),
    (KIND_TIMEDELTA, "__ne__"),
    (KIND_TIMEDELTA, "__lt__"),
    (KIND_TIMEDELTA, "__le__"),
    (KIND_TIMEDELTA, "__gt__"),
    (KIND_TIMEDELTA, "__ge__"),
    (KIND_TIMEDELTA, "__new__"),
    (KIND_TIMEDELTA, "__init__"),
    (KIND_TIMEDELTA, "days"),
    (KIND_TIMEDELTA, "seconds"),
    (KIND_TIMEDELTA, "microseconds"),
    (KIND_DATE, "__add__"),
    (KIND_DATE, "__sub__"),
    (KIND_DATE, "__eq__"),
    (KIND_DATE, "__ne__"),
    (KIND_DATE, "__lt__"),
    (KIND_DATE, "__le__"),
    (KIND_DATE, "__gt__"),
    (KIND_DATE, "__ge__"),
    (KIND_DATE, "__new__"),
    (KIND_DATE, "__init__"),
    (KIND_DATE, "year"),
    (KIND_DATE, "month"),
    (KIND_DATE, "day"),
    (KIND_DATETIME, "__add__"),
    (KIND_DATETIME, "__sub__"),
    (KIND_DATETIME, "__eq__"),
    (KIND_DATETIME, "__ne__"),
    (KIND_DATETIME, "__lt__"),
    (KIND_DATETIME, "__le__"),
    (KIND_DATETIME, "__gt__"),
    (KIND_DATETIME, "__ge__"),
    (KIND_DATETIME, "__new__"),
    (KIND_DATETIME, "__init__"),
    (KIND_DATETIME, "year"),
    (KIND_DATETIME, "month"),
    (KIND_DATETIME, "day"),
    (KIND_DATETIME, "hour"),
    (KIND_DATETIME, "minute"),
    (KIND_DATETIME, "second"),
    (KIND_DATETIME, "microsecond"),
    (KIND_DATETIME, "tzinfo"),
    (KIND_DATETIME, "fold"),
    (KIND_DATETIME, "fromisoformat"),
    (KIND_DATETIME, "strptime"),
    (KIND_DATETIME, "fromtimestamp"),
    (KIND_DATETIME, "now"),
    (KIND_DATE, "today"),
    (KIND_DATE, "fromisoformat"),
    (KIND_DATE, "strptime"),
    (KIND_DATE, "fromordinal"),
    (KIND_DATETIME, "combine"),
    (KIND_TIMEDELTA, "__hash__"),
    (KIND_DATE, "__hash__"),
    (KIND_DATETIME, "__hash__"),
    (KIND_TIME, "__hash__"),
    (KIND_TIME, "__eq__"),
    (KIND_TIME, "__ne__"),
    (KIND_TIME, "__lt__"),
    (KIND_TIME, "__le__"),
    (KIND_TIME, "__gt__"),
    (KIND_TIME, "__ge__"),
    (KIND_TIME, "__new__"),
    (KIND_TIME, "__init__"),
    (KIND_TIME, "hour"),
    (KIND_TIME, "minute"),
    (KIND_TIME, "second"),
    (KIND_TIME, "microsecond"),
    (KIND_TIME, "tzinfo"),
    (KIND_TIME, "fold"),
    (KIND_TIME, "_hour"),
    (KIND_TIME, "_minute"),
    (KIND_TIME, "_second"),
    (KIND_TIME, "_microsecond"),
    (KIND_TIME, "_tzinfo"),
    (KIND_TIME, "_fold"),
    // The slots behind the fields, which `leaf_field` reads by name too.
    (KIND_TIMEDELTA, "_days"),
    (KIND_TIMEDELTA, "_seconds"),
    (KIND_TIMEDELTA, "_microseconds"),
    (KIND_DATE, "_year"),
    (KIND_DATE, "_month"),
    (KIND_DATE, "_day"),
    (KIND_DATETIME, "_year"),
    (KIND_DATETIME, "_month"),
    (KIND_DATETIME, "_day"),
    (KIND_DATETIME, "_hour"),
    (KIND_DATETIME, "_minute"),
    (KIND_DATETIME, "_second"),
    (KIND_DATETIME, "_microsecond"),
    (KIND_DATETIME, "_tzinfo"),
    (KIND_DATETIME, "_fold"),
];

/// Whether `cls` (of `kind`) still resolves every shortcut name to what
/// [`install`] left there. Checked once per class version: a version
/// change re-verifies (other class-dict edits keep the shortcuts), a
/// replaced dunder or property turns them off for that version.
#[inline]
fn verified(st: &State, cls: &TypeObject, kind: u8) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    // (Another module's kind, a `Decimal`'s: `timedelta + Decimal`.)
    let Some(sealed) = st.sealed.get(kind as usize) else {
        return false;
    };
    let ver = cls.attr_version.get();
    if sealed.load(Relaxed) == ver {
        return true;
    }
    verify_slow(st, cls, kind, ver)
}

#[cold]
#[inline(never)]
fn verify_slow(st: &State, cls: &TypeObject, kind: u8, ver: u64) -> bool {
    let Some(expect) = st.expect.get() else {
        return false;
    };
    let ok = expect
        .iter()
        .filter(|(k, _, _)| *k == kind)
        .all(|(_, name, want)| cls.lookup(name).is_some_and(|got| got.is_same(want)));
    if ok {
        st.sealed[kind as usize].store(ver, std::sync::atomic::Ordering::Relaxed);
    }
    ok
}

/// The [`State`] a class marked by [`install`] carries in its
/// `native_ext` slot.
#[inline]
#[allow(clippy::cast_ptr_alignment)]
fn state_of_cls(cls: &TypeObject) -> Option<&State> {
    let ext = cls.native_ext.get()?;
    debug_assert!(ext.downcast_ref::<State>().is_some());
    // SAFETY: only `install` fills `native_ext`, always with a `State`
    // (checked above in debug builds), so the payload pointer is a
    // `State`'s, aligned for it; the cast drops the vtable.
    Some(unsafe { &*Rc::as_ptr(ext).cast::<State>() })
}

#[inline]
fn kind_of(o: &Object) -> u8 {
    match o {
        Object::Instance(i) => i.cls_raw().native_kind.get(),
        _ => 0,
    }
}

#[inline]
fn inst(o: &Object, kind: u8) -> Option<&Rc<PyInstance>> {
    match o {
        Object::Instance(i) if i.cls_raw().native_kind.get() == kind => Some(i),
        _ => None,
    }
}

#[inline]
fn state_of(o: &Object) -> Option<&State> {
    match o {
        Object::Instance(i) => state_of_cls(i.cls_raw()),
        _ => None,
    }
}

#[inline]
fn as_int(o: &Object) -> Option<i64> {
    match o {
        Object::Int(v) => Some(*v),
        Object::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

// The field readers take a natively built instance's values straight
// from the shared layout; any other storage is read by name.

#[allow(clippy::index_refutable_slice)]
#[inline]
fn td_fields(i: &PyInstance, st: &State) -> Option<(i64, i64, i64)> {
    with_slots(i, |s| {
        if let Some(p) = s.as_packed() {
            return (p.kind() == KIND_TIMEDELTA).then(|| p.td());
        }
        td_fields_slow(s, st)
    })
}

#[allow(clippy::index_refutable_slice)]
#[inline(never)]
fn td_fields_slow(s: &SlotStorage, st: &State) -> Option<(i64, i64, i64)> {
    let n = &st.names;
    if let Some(v) = s.values_for_layout(&st.td_layout) {
        return Some((
            as_int(&v[TD_DAYS])?,
            as_int(&v[TD_SECONDS])?,
            as_int(&v[TD_US])?,
        ));
    }
    Some((
        as_int(s.get_hinted(TD_DAYS, &n.days)?)?,
        as_int(s.get_hinted(TD_SECONDS, &n.seconds)?)?,
        as_int(s.get_hinted(TD_US, &n.microseconds)?)?,
    ))
}

fn td_us(f: (i64, i64, i64)) -> i128 {
    (i128::from(f.0) * 86_400 + i128::from(f.1)) * 1_000_000 + i128::from(f.2)
}

#[inline]
fn date_fields(i: &PyInstance, st: &State) -> Option<(i64, i64, i64)> {
    with_slots(i, |s| {
        if let Some(p) = s.as_packed() {
            return (p.kind() != KIND_TIMEDELTA).then(|| word_ymd(p.word));
        }
        date_fields_slow(s, st)
    })
}

#[allow(clippy::index_refutable_slice)]
#[inline(never)]
fn date_fields_slow(s: &SlotStorage, st: &State) -> Option<(i64, i64, i64)> {
    let n = &st.names;
    if let Some(v) = s
        .values_for_layout(&st.date_layout)
        .or_else(|| s.values_for_layout(&st.dt_layout))
    {
        return Some((
            as_int(&v[D_YEAR])?,
            as_int(&v[D_MONTH])?,
            as_int(&v[D_DAY])?,
        ));
    }
    Some((
        as_int(s.get_hinted(D_YEAR, &n.year)?)?,
        as_int(s.get_hinted(D_MONTH, &n.month)?)?,
        as_int(s.get_hinted(D_DAY, &n.day)?)?,
    ))
}

struct Dt {
    y: i64,
    m: i64,
    d: i64,
    hh: i64,
    mm: i64,
    ss: i64,
    us: i64,
    tz: Object,
    fold: i64,
}

impl Dt {
    /// The fields of a packed `datetime` word, with `tz`.
    #[inline]
    fn from_word(w: u64, tz: Object) -> Self {
        let (y, m, d) = word_ymd(w);
        let (hh, mm, ss, us, fold) = word_time(w);
        Dt {
            y,
            m,
            d,
            hh,
            mm,
            ss,
            us,
            tz,
            fold,
        }
    }
}

#[inline]
fn dt_fields(i: &PyInstance, st: &State) -> Option<Dt> {
    with_slots(i, |s| {
        if let Some(p) = s.as_packed() {
            return (p.kind() == KIND_DATETIME).then(|| Dt::from_word(p.word, p.tz()));
        }
        dt_fields_slow(s, st)
    })
}

/// A packed `datetime`'s word and borrowed `tzinfo` pointer (`null` for
/// `None`): the comparison and difference paths, which keep no field.
#[inline]
fn dt_packed(i: &PyInstance) -> Option<(u64, *const PyInstance)> {
    with_slots(i, |s| {
        let p = s.as_packed()?;
        (p.kind() == KIND_DATETIME).then(|| (p.word, p.tz_ptr()))
    })
}

#[inline(never)]
fn dt_fields_slow(s: &SlotStorage, st: &State) -> Option<Dt> {
    let n = &st.names;
    // An instance the Python `__new__` built (an aware value whose
    // `tzinfo` the natives don't build with): its slots by position.
    if let Some((layout, at)) = &st.dt_own {
        if let Some(v) = s.values_for_layout(layout) {
            let at = |k: usize| v.get(at[k] as usize);
            return Some(Dt {
                y: as_int(at(0)?)?,
                m: as_int(at(1)?)?,
                d: as_int(at(2)?)?,
                hh: as_int(at(3)?)?,
                mm: as_int(at(4)?)?,
                ss: as_int(at(5)?)?,
                us: as_int(at(6)?)?,
                tz: at(7)?.clone(),
                fold: as_int(at(8)?)?,
            });
        }
    }
    if let Some(v) = s.values_for_layout(&st.dt_layout) {
        return Some(Dt {
            y: as_int(&v[D_YEAR])?,
            m: as_int(&v[D_MONTH])?,
            d: as_int(&v[D_DAY])?,
            hh: as_int(&v[DT_HOUR])?,
            mm: as_int(&v[DT_MINUTE])?,
            ss: as_int(&v[DT_SECOND])?,
            us: as_int(&v[DT_US])?,
            tz: v[DT_TZINFO].clone(),
            fold: as_int(&v[DT_FOLD])?,
        });
    }
    Some(Dt {
        y: as_int(s.get_hinted(D_YEAR, &n.year)?)?,
        m: as_int(s.get_hinted(D_MONTH, &n.month)?)?,
        d: as_int(s.get_hinted(D_DAY, &n.day)?)?,
        hh: as_int(s.get_hinted(DT_HOUR, &n.hour)?)?,
        mm: as_int(s.get_hinted(DT_MINUTE, &n.minute)?)?,
        ss: as_int(s.get_hinted(DT_SECOND, &n.second)?)?,
        us: as_int(s.get_hinted(DT_US, &n.microsecond)?)?,
        tz: s.get_hinted(DT_TZINFO, &n.tzinfo)?.clone(),
        fold: as_int(s.get_hinted(DT_FOLD, &n.fold)?)?,
    })
}

/// A `tzinfo` the natives understand: none, or an exact `timezone`
/// (its fixed offset in microseconds). `None` for anything else.
enum Tz {
    Naive,
    Fixed(i128),
}

/// [`tz_of`] for a packed `tzinfo` pointer (`null` for `None`).
#[inline]
fn tz_of_ptr(p: *const PyInstance, st: &State) -> Option<Tz> {
    if p.is_null() {
        return Some(Tz::Naive);
    }
    if std::ptr::eq(p, st.utc.as_ptr()) {
        return Some(Tz::Fixed(0));
    }
    // SAFETY: a borrowed view of the owner's reference, never dropped.
    let o = std::mem::ManuallyDrop::new(Object::Instance(unsafe { Rc::from_raw(p) }));
    tz_of(&o, st)
}

fn tz_of(tz: &Object, st: &State) -> Option<Tz> {
    let n = &st.names;
    match tz {
        Object::None => Some(Tz::Naive),
        Object::Instance(i) if std::ptr::eq(Rc::as_ptr(i), st.utc.as_ptr()) => Some(Tz::Fixed(0)),
        o => {
            let i = inst(o, KIND_TIMEZONE)?;
            let off = {
                let s = i.slots.try_borrow().ok()?;
                s.get_hinted(TZ_OFFSET, &n.offset)?.clone()
            };
            let td = inst(&off, KIND_TIMEDELTA)?;
            Some(Tz::Fixed(td_us(td_fields(td, st)?)))
        }
    }
}

/// Whether the natives build a value with `tz` for its `tzinfo`: `None`,
/// or an instance of a `tzinfo` subclass (what `_check_tzinfo_arg`
/// takes). The value keeps the object; only what needs its offset asks
/// more of it ([`tz_at`]).
fn tz_ok(tz: &Object, st: &State) -> Option<()> {
    match tz {
        Object::None => Some(()),
        Object::Instance(i) => {
            let cls = i.cls_raw();
            let ok = std::ptr::eq(cls, st.timezone.as_ptr())
                || cls.mro.try_borrow().is_ok_and(|mro| {
                    mro.iter()
                        .any(|t| std::ptr::eq(Rc::as_ptr(t), st.tzinfo.as_ptr()))
                });
            ok.then_some(())
        }
        _ => None,
    }
}

/// An offset a zone handed back, in microseconds: an exact `timedelta`
/// strictly within a day (what `_check_utc_offset` lets through).
fn off_us(off: &Object, st: &State) -> Option<i128> {
    let us = td_us(td_fields(inst(off, KIND_TIMEDELTA)?, st)?);
    (us.abs() < US_PER_DAY).then_some(us)
}

/// What the zone of the aware value `f` (a `zoneinfo.ZoneInfo`, see
/// `stdlib::zoneinfo_native`) says of its local time, taken with `fold`.
fn zone_info(f: &Dt, fold: i64) -> Option<crate::stdlib::zoneinfo_native::Info> {
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    crate::stdlib::zoneinfo_native::local_info(
        &f.tz,
        ymd2ord(f.y, f.m, f.d),
        f.hh * 3600 + f.mm * 60 + f.ss,
        f.y,
        fold,
    )
}

/// `f.utcoffset()` in microseconds for a zone's value, taken with `fold`.
fn zone_off(f: &Dt, st: &State, fold: i64) -> Option<i128> {
    off_us(&zone_info(f, fold)?.utcoff()?, st)
}

/// [`tz_of`] for the `tzinfo` of the value `f` itself, a zone's offset at
/// `f`'s local time counting as fixed: what `f.utcoffset()` is.
fn tz_at(f: &Dt, st: &State) -> Option<Tz> {
    match tz_of(&f.tz, st) {
        Some(tz) => Some(tz),
        None => zone_off(f, st, f.fold).map(Tz::Fixed),
    }
}

/// The value `utc` (a UTC time) in the zone `tz`, as `tz.fromutc` gives
/// it: shifted by the offset in force, `fold` set for the second of two
/// equal local times.
fn zone_from_utc(st: &State, utc: Dt, tz: &Object) -> Option<Dt> {
    if !valid_date(utc.y, utc.m, utc.d) {
        return None;
    }
    let (info, fold) = crate::stdlib::zoneinfo_native::utc_info(
        tz,
        ymd2ord(utc.y, utc.m, utc.d),
        utc.hh * 3600 + utc.mm * 60 + utc.ss,
        utc.y,
        |off| off_us(off, st),
    )?;
    let mut g = dt_shift(utc, off_us(&info.utcoff()?, st)?)?;
    g.tz = tz.clone();
    g.fold = i64::from(fold);
    Some(g)
}

/// The exact `datetime` `dt`'s state and fields, while its class is as
/// [`install`] left it.
fn exact_dt(dt: &Object) -> Option<(&State, Dt)> {
    let i = inst(dt, KIND_DATETIME)?;
    let cls = i.cls_raw();
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(cls, st.datetime.as_ptr()) || !verified(st, cls, KIND_DATETIME) {
        return None;
    }
    let f = dt_fields(i, st)?;
    valid_date(f.y, f.m, f.d).then_some((st, f))
}

/// What a zone's lookup reads of `dt`, an exact `datetime` (see
/// `stdlib::zoneinfo_native`): its day's ordinal, the seconds into the
/// day, its year and its fold.
pub(crate) fn local_parts(dt: &Object) -> Option<(i64, i64, i64, i64)> {
    let (_, f) = exact_dt(dt)?;
    Some((
        ymd2ord(f.y, f.m, f.d),
        f.hh * 3600 + f.mm * 60 + f.ss,
        f.y,
        f.fold,
    ))
}

/// `tz.fromutc(dt)` for a zone `tz` and an exact `datetime` whose
/// `tzinfo` it is (any other raises in the Python method).
pub(crate) fn zone_fromutc(tz: &Object, dt: &Object) -> Option<Object> {
    let (st, f) = exact_dt(dt)?;
    if !f.tz.is_same(tz) {
        return None;
    }
    let g = zone_from_utc(st, f, tz)?;
    new_dt(st, g)
}

/// A `time`'s fields (its storage is never packed).
struct Tm {
    hh: i64,
    mm: i64,
    ss: i64,
    us: i64,
    tz: Object,
    fold: i64,
}

impl Tm {
    fn valid(&self) -> bool {
        (0..24).contains(&self.hh)
            && (0..60).contains(&self.mm)
            && (0..60).contains(&self.ss)
            && (0..1_000_000).contains(&self.us)
            && (0..=1).contains(&self.fold)
    }
}

fn time_fields(i: &PyInstance, st: &State) -> Option<Tm> {
    let n = &st.names;
    with_slots(i, |s| {
        if s.as_packed().is_some() {
            return None;
        }
        // (Laid out over the class's own slots, as every exact `time`
        // is: the fields at their positions, with no name compared.)
        if let Some(v) = st
            .time_layout
            .as_ref()
            .and_then(|layout| s.values_for_layout(layout))
        {
            let int = |o: &Object| match o {
                Object::Int(v) => Some(*v),
                _ => None,
            };
            return Some(Tm {
                hh: int(v.get(T_HOUR)?)?,
                mm: int(v.get(T_MINUTE)?)?,
                ss: int(v.get(T_SECOND)?)?,
                us: int(v.get(T_US)?)?,
                tz: v.get(T_TZINFO)?.clone(),
                fold: int(v.get(T_FOLD)?)?,
            });
        }
        let int = |ix: usize, name: &SharedStr| match s.get_hinted(ix, name)? {
            Object::Int(v) => Some(*v),
            _ => None,
        };
        Some(Tm {
            hh: int(T_HOUR, &n.hour)?,
            mm: int(T_MINUTE, &n.minute)?,
            ss: int(T_SECOND, &n.second)?,
            us: int(T_US, &n.microsecond)?,
            tz: s.get_hinted(T_TZINFO, &n.tzinfo)?.clone(),
            fold: int(T_FOLD, &n.fold)?,
        })
    })
}

/// An exact `time` with validated fields, laid out as its `__new__`
/// fills it (the hash not yet computed).
fn new_time(st: &State, f: Tm) -> Option<Object> {
    if !f.valid() {
        return None;
    }
    let cls = st.time.upgrade()?;
    Some(instance_fixed(
        cls,
        st.time_layout.as_ref()?,
        vec![
            Object::Int(f.hh),
            Object::Int(f.mm),
            Object::Int(f.ss),
            Object::Int(f.us),
            f.tz,
            Object::Int(-1),
            Object::Int(f.fold),
        ],
    ))
}

// ---------------------------------------------------------------------
// Calendar arithmetic (proleptic Gregorian, ordinal 1 = 0001-01-01).

const DAYS_IN_MONTH: [i64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
const DAYS_BEFORE_MONTH: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    DAYS_IN_MONTH[(m - 1) as usize] + i64::from(m == 2 && is_leap(y))
}

fn ymd2ord(y: i64, m: i64, d: i64) -> i64 {
    let y1 = y - 1;
    y1 * 365 + y1 / 4 - y1 / 100
        + y1 / 400
        + DAYS_BEFORE_MONTH[(m - 1) as usize]
        + i64::from(m > 2 && is_leap(y))
        + d
}

fn ord2ymd(n: i64) -> (i64, i64, i64) {
    let n = n - 1;
    let n400 = n / 146_097;
    let n = n % 146_097;
    let n100 = n / 36_524;
    let n = n % 36_524;
    let n4 = n / 1461;
    let n = n % 1461;
    let n1 = n / 365;
    let mut rem = n % 365;
    let mut year = n400 * 400 + n100 * 100 + n4 * 4 + n1 + 1;
    if n1 == 4 || n100 == 4 {
        year -= 1;
        return (year, 12, 31);
    }
    let leap = is_leap(year);
    let mut month = 1;
    for dim in DAYS_IN_MONTH {
        let dim = dim + i64::from(month == 2 && leap);
        if rem < dim {
            break;
        }
        rem -= dim;
        month += 1;
    }
    (year, month, rem + 1)
}

fn valid_date(y: i64, m: i64, d: i64) -> bool {
    (1..=9999).contains(&y) && (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)
}

// ---------------------------------------------------------------------
// Construction.

fn entry(k: &SharedStr, v: Object) -> (DictKey, Object) {
    (DictKey(Object::Str(k.clone())), v)
}

fn instance(cls: Rc<TypeObject>, entries: Vec<(DictKey, Object)>) -> Object {
    let i = PyInstance::with_slots(cls, SlotStorage::from_entries(entries));
    Object::Instance(Rc::new(i))
}

/// [`instance`] over one of the shared layouts (see `State`).
fn instance_fixed(
    cls: Rc<TypeObject>,
    layout: &SharedSlice<DictKey>,
    values: Vec<Object>,
) -> Object {
    let i = PyInstance::with_slots(cls, SlotStorage::from_layout(layout.clone(), values));
    Object::Instance(Rc::new(i))
}

/// `timedelta(...)`, `date(...)`, `time(...)` and `datetime(...)` of the exact classes
/// with plain `int` fields (by position or keyword) and, for `datetime`, a
/// naive or fixed-offset zone: the instance the replaced `__new__` builds,
/// built natively. `None` for every other shape, which the Python
/// constructor serves (and diagnoses).
pub(crate) fn construct(
    cls: &Rc<TypeObject>,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Option<Result<Object, RuntimeError>> {
    if cls.native_kind.get() == KIND_DECIMAL {
        return super::decimal_native::construct(cls, args, kwargs);
    }
    construct_with(cls, args, kwargs.len(), |i| {
        (kwargs[i].0.as_str(), &kwargs[i].1)
    })
}

/// [`construct`] with the keyword names as the call's names tuple
/// (`names[i]` names `values[i]`).
pub(crate) fn construct_names(
    cls: &TypeObject,
    args: &[Object],
    names: &[Object],
    values: &[Object],
) -> Option<Result<Object, RuntimeError>> {
    if cls.native_kind.get() == KIND_DECIMAL {
        return super::decimal_native::construct_names(cls, args, names, values);
    }
    if names.len() != values.len() {
        return None;
    }
    construct_with(cls, args, names.len(), |i| match &names[i] {
        Object::Str(s) => (s.as_ref(), &values[i]),
        _ => ("", &values[i]),
    })
}

/// The constructors' parameter names, by kind, in positional order.
const TD_PARAMS: [&str; 7] = [
    "days",
    "seconds",
    "microseconds",
    "milliseconds",
    "minutes",
    "hours",
    "weeks",
];
const DATE_PARAMS: [&str; 3] = ["year", "month", "day"];
const TIME_PARAMS: [&str; 6] = ["hour", "minute", "second", "microsecond", "tzinfo", "fold"];
const DT_PARAMS: [&str; 9] = [
    "year",
    "month",
    "day",
    "hour",
    "minute",
    "second",
    "microsecond",
    "tzinfo",
    "fold",
];

fn construct_with<'a>(
    cls: &TypeObject,
    args: &'a [Object],
    nkw: usize,
    kw: impl Fn(usize) -> (&'a str, &'a Object),
) -> Option<Result<Object, RuntimeError>> {
    let st = state_of_cls(cls)?;
    let kind = cls.native_kind.get();
    let (exact, params): (*const TypeObject, &[&str]) = match kind {
        KIND_TIMEDELTA => (st.timedelta.as_ptr(), &TD_PARAMS),
        KIND_DATE => (st.date.as_ptr(), &DATE_PARAMS),
        // `fold` is keyword-only.
        KIND_TIME => (st.time.as_ptr(), &TIME_PARAMS),
        KIND_DATETIME => (st.datetime.as_ptr(), &DT_PARAMS),
        _ => return None,
    };
    if !std::ptr::eq(cls, exact) || !verified(st, cls, kind) {
        return None;
    }
    let npos = match kind {
        KIND_DATETIME => 8,
        KIND_TIME => 5,
        _ => params.len(),
    };
    if args.len() > npos {
        return None;
    }
    // Each parameter's argument, by position then keyword.
    let mut slots: [Option<&'a Object>; 9] = [None; 9];
    for (slot, a) in slots.iter_mut().zip(args) {
        *slot = Some(a);
    }
    for i in 0..nkw {
        let (name, v) = kw(i);
        let ix = params.iter().position(|p| *p == name)?;
        if slots[ix].is_some() {
            // A duplicate: the Python constructor raises.
            return None;
        }
        slots[ix] = Some(v);
    }
    // (As `pickle` calls them, with what `__reduce__` gave.)
    if let (Some(Object::Bytes(packed)), 0) = (slots[0], nkw) {
        return from_pickled(st, kind, packed, &args[1..]).map(Ok);
    }
    let int = |ix: usize, default: Option<i64>| -> Option<i64> {
        match slots[ix] {
            Some(Object::Int(v)) => Some(*v),
            None => default,
            _ => None,
        }
    };
    match kind {
        KIND_TIMEDELTA if slots.iter().any(|s| matches!(s, Some(Object::Float(_)))) => {
            new_td(st, 0, 0, td_float_us(&slots)?)
        }
        KIND_TIMEDELTA => {
            let mut v = [0i128; 7];
            for (ix, slot) in v.iter_mut().enumerate() {
                *slot = i128::from(int(ix, Some(0))?);
            }
            let [days, seconds, us, ms, minutes, hours, weeks] = v;
            new_td(
                st,
                days + weeks * 7,
                seconds + minutes * 60 + hours * 3600,
                us + ms * 1000,
            )
        }
        KIND_DATE => {
            let (y, m, d) = (int(0, None)?, int(1, None)?, int(2, None)?);
            valid_date(y, m, d)
                .then(|| new_date(st, y, m, d))
                .flatten()
                .map(Ok)
        }
        KIND_TIME => {
            let f = Tm {
                hh: int(0, Some(0))?,
                mm: int(1, Some(0))?,
                ss: int(2, Some(0))?,
                us: int(3, Some(0))?,
                tz: slots[4].cloned().unwrap_or(Object::None),
                fold: int(5, Some(0))?,
            };
            tz_ok(&f.tz, st)?;
            new_time(st, f).map(Ok)
        }
        _ => {
            let f = Dt {
                y: int(0, None)?,
                m: int(1, None)?,
                d: int(2, None)?,
                hh: int(3, Some(0))?,
                mm: int(4, Some(0))?,
                ss: int(5, Some(0))?,
                us: int(6, Some(0))?,
                tz: slots[7].cloned().unwrap_or(Object::None),
                fold: int(8, Some(0))?,
            };
            let ok = valid_date(f.y, f.m, f.d)
                && (0..24).contains(&f.hh)
                && (0..60).contains(&f.mm)
                && (0..60).contains(&f.ss)
                && (0..1_000_000).contains(&f.us)
                && (0..=1).contains(&f.fold);
            if !ok {
                return None;
            }
            tz_ok(&f.tz, st)?;
            new_dt(st, f).map(Ok)
        }
    }
}

/// `date(packed)`, `time(packed[, tzinfo])`, or `datetime(packed[, tzinfo])`
/// of the bytes that `__reduce__` gives.
fn from_pickled(st: &State, kind: u8, packed: &[u8], zone: &[Object]) -> Option<Object> {
    let tz = match zone {
        [] => Object::None,
        [tz] => tz.clone(),
        _ => return None,
    };
    let of = |b: &[u8]| b.iter().fold(0i64, |n, b| n << 8 | i64::from(*b));
    // (The top bit of the month, or of a `time`'s hour, is the `fold`.)
    let folded = |b: u8| (i64::from(b & 0x7F), i64::from(b >> 7));
    match (kind, packed) {
        (KIND_DATE, [yh, yl, m, d]) if zone.is_empty() => {
            let (y, m, d) = (of(&[*yh, *yl]), i64::from(*m), i64::from(*d));
            valid_date(y, m, d).then(|| new_date(st, y, m, d)).flatten()
        }
        (KIND_TIME, [hh, mm, ss, us @ ..]) if us.len() == 3 => {
            tz_ok(&tz, st)?;
            let (hh, fold) = folded(*hh);
            let f = Tm {
                hh,
                mm: i64::from(*mm),
                ss: i64::from(*ss),
                us: of(us),
                tz,
                fold,
            };
            new_time(st, f)
        }
        (KIND_DATETIME, [yh, yl, m, d, hh, mm, ss, us @ ..]) if us.len() == 3 => {
            tz_ok(&tz, st)?;
            let (m, fold) = folded(*m);
            let f = Dt {
                y: of(&[*yh, *yl]),
                m,
                d: i64::from(*d),
                hh: i64::from(*hh),
                mm: i64::from(*mm),
                ss: i64::from(*ss),
                us: of(us),
                tz,
                fold,
            };
            let ok = valid_date(f.y, f.m, f.d)
                && (0..24).contains(&f.hh)
                && (0..60).contains(&f.mm)
                && (0..60).contains(&f.ss)
                && f.us < 1_000_000;
            ok.then(|| new_dt(st, f)).flatten()
        }
        _ => None,
    }
}

/// The microseconds of `timedelta(...)`'s components, some of them floats
/// (`timedelta(seconds=0.5)`), as CPython's `delta_new` adds them: each
/// whole part exactly, the fractions of a microsecond as floats and rounded
/// half to even once, at the end. `None` for a component that isn't a plain
/// number, or is out of any `timedelta`'s range.
fn td_float_us(slots: &[Option<&Object>; 9]) -> Option<i128> {
    // (Each parameter's size in microseconds, in the order they're added.)
    const UNITS: [(usize, i128); 7] = [
        (2, 1),
        (3, 1_000),
        (1, 1_000_000),
        (4, 60_000_000),
        (5, 3_600_000_000),
        (0, US_PER_DAY),
        (6, 7 * US_PER_DAY),
    ];
    let (mut total, mut left) = (0i128, 0f64);
    for (ix, unit) in UNITS {
        match slots[ix] {
            None => {}
            Some(Object::Int(v)) => total += i128::from(*v) * unit,
            Some(Object::Float(v)) if v.abs() < 1e18 => {
                let whole = v.trunc();
                total += whole as i128 * unit;
                let part = (v - whole) * unit as f64;
                total += part.trunc() as i128;
                left += part.fract();
            }
            _ => return None,
        }
    }
    let mut whole = left.round();
    if (whole - left).abs() == 0.5 {
        let odd = f64::from(u8::from(total & 1 != 0));
        whole = 2.0 * f64::midpoint(left, odd).round() - odd;
    }
    Some(total + whole as i128)
}

/// A normalized exact `timedelta` from unnormalized components.
fn new_td(st: &State, d: i128, s: i128, us: i128) -> Option<Result<Object, RuntimeError>> {
    let total = d * US_PER_DAY + s * 1_000_000 + us;
    // 64-bit division when it fits (128-bit division is a library call).
    let (days, rest) = match i64::try_from(total) {
        Ok(t) => {
            let per_day = US_PER_DAY as i64;
            (
                i128::from(t.div_euclid(per_day)),
                i128::from(t.rem_euclid(per_day)),
            )
        }
        Err(_) => (total.div_euclid(US_PER_DAY), total.rem_euclid(US_PER_DAY)),
    };
    if days.abs() > MAX_DAYS {
        return Some(Err(overflow_error(format!(
            "days={days}; must have magnitude <= 999999999"
        ))));
    }
    let (days, secs, us) = (
        days as i64,
        (rest / 1_000_000) as i64,
        (rest % 1_000_000) as i64,
    );
    let aux = ((secs as usize) << 20) | us as usize;
    Some(Ok(new_packed(
        st,
        &st.timedelta,
        KIND_TIMEDELTA,
        days as u64,
        aux,
    )?))
}

fn new_date(st: &State, y: i64, m: i64, d: i64) -> Option<Object> {
    if !valid_date(y, m, d) {
        let cls = st.date.upgrade()?;
        return Some(instance_fixed(
            cls,
            &st.date_layout,
            vec![
                Object::Int(y),
                Object::Int(m),
                Object::Int(d),
                Object::Int(-1),
            ],
        ));
    }
    let word = ((y as u64) << W_YEAR) | ((m as u64) << W_MONTH) | ((d as u64) << W_DAY);
    new_packed(st, &st.date, KIND_DATE, word, 0)
}

fn new_dt(st: &State, f: Dt) -> Option<Object> {
    let ok = valid_date(f.y, f.m, f.d)
        && (0..24).contains(&f.hh)
        && (0..60).contains(&f.mm)
        && (0..60).contains(&f.ss)
        && (0..1_000_000).contains(&f.us)
        && (0..=1).contains(&f.fold);
    if ok {
        let word = pack_dt(&f);
        match f.tz {
            Object::None => return new_packed(st, &st.datetime, KIND_DATETIME, word, 0),
            Object::Instance(tz) => {
                let aux = Rc::into_raw(tz) as usize;
                let r = new_packed(st, &st.datetime, KIND_DATETIME, word, aux);
                if r.is_none() {
                    // SAFETY: not adopted; release the reference taken above.
                    drop(unsafe { Rc::from_raw(aux as *const PyInstance) });
                }
                return r;
            }
            _ => {}
        }
    }
    let cls = st.datetime.upgrade()?;
    Some(instance_fixed(
        cls,
        &st.dt_layout,
        vec![
            Object::Int(f.y),
            Object::Int(f.m),
            Object::Int(f.d),
            Object::Int(f.hh),
            Object::Int(f.mm),
            Object::Int(f.ss),
            Object::Int(f.us),
            f.tz,
            Object::Int(-1),
            Object::Int(f.fold),
        ],
    ))
}

// ---------------------------------------------------------------------
// The instance pool: CPython's C types keep per-type freelists; a dead
// natively served instance keeps its allocation, class and packed
// storage here for the next value of its kind.

const POOL_CAP: usize = 64;

/// One class set's pooled instances, per kind (`timedelta`, `date`,
/// `datetime`). A pooled instance keeps its class, so the pool (in the
/// classes' shared [`State`]) and the classes keep each other alive, as
/// CPython's static types live for the whole process.
#[derive(Default)]
struct Pool(std::cell::UnsafeCell<[Vec<Rc<PyInstance>>; 3]>);

// SAFETY: the pool is touched only while `pool_ok()`: then every thread
// that reaches VM objects holds the GIL, which serializes the accesses
// (each is a push or a pop that runs no other code).
unsafe impl Sync for Pool {}
unsafe impl Send for Pool {}

/// Whether the pools may be used: under the GIL with no thread reaching
/// objects outside it (see `sync::cells_unguarded`). Debug builds (the
/// unit-test binary runs interpreters on concurrent threads with no GIL
/// between them) never pool.
#[inline]
pub(crate) fn pool_ok() -> bool {
    #[cfg(debug_assertions)]
    {
        false
    }
    #[cfg(not(debug_assertions))]
    {
        !crate::sync::cells_unguarded()
    }
}

impl Pool {
    #[inline(always)]
    fn with<R>(&self, kind: u8, f: impl FnOnce(&mut Vec<Rc<PyInstance>>) -> R) -> Option<R> {
        if !pool_ok() {
            return None;
        }
        let ix = match kind {
            KIND_TIMEDELTA => 0,
            KIND_DATE => 1,
            KIND_DATETIME => 2,
            _ => return None,
        };
        // SAFETY: see the `Sync` impl; `f` only pushes or pops.
        Some(f(unsafe { &mut (*self.0.get())[ix] }))
    }
}

/// An instance of `cls` (the exact class of `kind`) holding the packed
/// value `(word, aux)`; `aux` is adopted on success.
#[inline]
fn new_packed(
    st: &State,
    cls: &Weak<TypeObject>,
    kind: u8,
    word: u64,
    aux: usize,
) -> Option<Object> {
    if let Some(inst) = st.pool.with(kind, Vec::pop).flatten() {
        // SAFETY: pooled instances are unique (see `recycle`): nothing
        // else can observe the class or storage while they change.
        let m = unsafe { &mut *Rc::as_ptr(&inst).cast_mut() };
        if std::ptr::eq(Rc::as_ptr(m.class.get_mut()), cls.as_ptr()) {
            if let Some(p) = m.slots.get_mut().as_packed_mut() {
                p.word = word;
                p.aux = aux;
                return Some(Object::Instance(inst));
            }
        }
        // Not this class's (a `__class__` assignment cannot reach a pooled
        // instance, so this does not happen): free it outright.
        drop(Rc::into_arc(inst));
    }
    let cls = cls.upgrade()?;
    let i = PyInstance::with_slots(
        cls,
        SlotStorage::from_packed(PackedSlots::new(kind, word, aux)),
    );
    Some(Object::Instance(Rc::new(i)))
}

/// Whether `i`'s class keeps a pool (see [`recycle`]).
#[inline]
pub(crate) fn pooled_kind(i: &PyInstance) -> bool {
    // SAFETY: a read between two instructions (see `GilCell::peek`).
    unsafe { i.class.peek() }.is_some_and(|c| {
        matches!(
            c.native_kind.get(),
            KIND_TIMEDELTA | KIND_DATE | KIND_DATETIME | KIND_DECIMAL
        )
    })
}

/// Retire a dying natively served instance into its class set's pool
/// (see above). `Err` hands back an instance that must be freed normally
/// (dropped as an `Arc`, not through the finalizing `Rc` drop that may
/// have called here).
pub(crate) fn recycle(mut inst: Rc<PyInstance>) -> Result<(), Rc<PyInstance>> {
    if !pool_ok() {
        return Err(inst);
    }
    // SAFETY: a read of the dying instance's class.
    if unsafe { &*inst.class.as_ptr() }.native_kind.get() == KIND_DECIMAL {
        return super::decimal_native::recycle(inst);
    }
    // While the refcount bias holds, this thread owns every count.
    let unique = if crate::rc::refcounts_biased() {
        Rc::strong_count(&inst) == 1 && Rc::weak_count(&inst) == 0
    } else {
        Rc::get_mut(&mut inst).is_some()
    };
    // (One the collector holds keeps its place: it's freed, not reused.)
    if !unique || inst.gc_slot.get() != crate::gc_trace::NO_SLOT {
        return Err(inst);
    }
    // SAFETY: `inst` is the only reference (checked above).
    let m = unsafe { &mut *Rc::as_ptr(&inst).cast_mut() };
    let cls = m.class.get_mut();
    let kind = cls.native_kind.get();
    if !matches!(kind, KIND_TIMEDELTA | KIND_DATE | KIND_DATETIME) || cls.instances_need_finalize()
    {
        return Err(inst);
    }
    let Some(st) = state_of_cls(cls) else {
        return Err(inst);
    };
    if m.dict.published().is_some()
        || !m.dict.split_mut().is_empty()
        || m.native.get().is_some()
        || m.c_body.get() != 0
        || m.finalize_ran.get()
    {
        return Err(inst);
    }
    match m.slots.get_mut().as_packed_mut() {
        Some(p) if p.kind() == kind => {
            // Releasing the `tzinfo` runs no code (a dying one is queued
            // for finalization, not finalized here).
            p.clear();
        }
        _ => return Err(inst),
    }
    m.hash_cache = crate::sync::CachedHash::new(None);
    // SAFETY: `st` lives in the class `inst` holds.
    let st: &State = unsafe { &*std::ptr::from_ref(st) };
    let mut slot = Some(inst);
    st.pool.with(kind, |v| {
        if v.len() < POOL_CAP {
            v.extend(slot.take());
        }
    });
    match slot {
        None => Ok(()),
        Some(inst) => Err(inst),
    }
}

/// `datetime` fields shifted by `delta_us` (fold cleared, `tzinfo`
/// kept), or `None` past the representable range.
fn dt_shift(f: Dt, delta_us: i128) -> Option<Dt> {
    // Every representable datetime is under 2^59 microseconds, so a
    // delta that fits no `i64` lands out of range (the Python path
    // raises); the rest is 64-bit arithmetic over in-range fields.
    let in_range = (1..=9999).contains(&f.y)
        && valid_date(f.y, f.m, f.d)
        && (0..24).contains(&f.hh)
        && (0..60).contains(&f.mm)
        && (0..60).contains(&f.ss)
        && (0..1_000_000).contains(&f.us);
    if !in_range {
        return None;
    }
    let base =
        (ymd2ord(f.y, f.m, f.d) * 86_400 + f.hh * 3600 + f.mm * 60 + f.ss) * 1_000_000 + f.us;
    let total = base.checked_add(i64::try_from(delta_us).ok()?)?;
    let per_day = US_PER_DAY as i64;
    let ord = total.div_euclid(per_day);
    if !(1..=MAX_ORDINAL).contains(&ord) {
        return None;
    }
    let rest = total.rem_euclid(per_day);
    let (y, m, d) = ord2ymd(ord);
    let secs = (rest / 1_000_000) as i64;
    Some(Dt {
        y,
        m,
        d,
        hh: secs / 3600,
        mm: secs % 3600 / 60,
        ss: secs % 60,
        us: (rest % 1_000_000) as i64,
        tz: f.tz,
        fold: 0,
    })
}

/// Microseconds since 0001-01-01T00:00 of a packed (so valid) word.
#[inline]
fn word_us(w: u64) -> i64 {
    let (y, m, d) = word_ymd(w);
    let (hh, mm, ss, us, _) = word_time(w);
    (ymd2ord(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss) * 1_000_000 + us
}

/// Microseconds since 0001-01-01T00:00, naive.
fn dt_us(f: &Dt) -> i128 {
    (i128::from(ymd2ord(f.y, f.m, f.d)) * 86_400 + i128::from(f.hh * 3600 + f.mm * 60 + f.ss))
        * 1_000_000
        + i128::from(f.us)
}

// ---------------------------------------------------------------------
// The pure fast halves. `None` means "not this shape": the caller runs
// the replaced Python method (or, inline, the full dispatch path).

type Fast = fn(&[Object]) -> Option<Result<Object, RuntimeError>>;

fn td_add(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    let q = td_fields(inst(y, KIND_TIMEDELTA)?, st)?;
    new_td(
        st,
        i128::from(p.0) + i128::from(q.0),
        i128::from(p.1) + i128::from(q.1),
        i128::from(p.2) + i128::from(q.2),
    )
}

fn td_sub(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    let q = td_fields(inst(y, KIND_TIMEDELTA)?, st)?;
    new_td(
        st,
        i128::from(p.0) - i128::from(q.0),
        i128::from(p.1) - i128::from(q.1),
        i128::from(p.2) - i128::from(q.2),
    )
}

fn td_neg(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    new_td(st, -i128::from(p.0), -i128::from(p.1), -i128::from(p.2))
}

/// `td.total_seconds()`: the microseconds over a million, where both are
/// exact as floats (under 2**53 microseconds, 285 years: one correctly
/// rounded division, as the method's int division gives); a longer span
/// is the method's own.
fn td_total_seconds(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    let total = i128::from(p.0) * US_PER_DAY + i128::from(p.1) * 1_000_000 + i128::from(p.2);
    if total.unsigned_abs() >= 1 << 53 {
        return None;
    }
    Some(Ok(Object::Float(total as f64 / 1e6)))
}

fn td_mul(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, k] = a else { return None };
    let k = i128::from(as_int(k)?);
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    new_td(
        st,
        i128::from(p.0) * k,
        i128::from(p.1) * k,
        i128::from(p.2) * k,
    )
}

/// `delta * x` of a `float` (`times`), or `delta / x` of an `int` or a
/// `float`: the microseconds multiplied or divided exactly and rounded to
/// the nearest, ties to even, as `_divide_and_round` rounds them. `None`
/// where the exact value doesn't fit, or for a divisor of zero.
fn td_scale(a: &[Object], times: bool) -> Option<Result<Object, RuntimeError>> {
    let [x, k] = a else { return None };
    let st = state_of(x)?;
    let us = td_us(td_fields(inst(x, KIND_TIMEDELTA)?, st)?);
    let (n, d) = match k {
        Object::Float(f) => {
            // `f` as `p / 2**q`.
            if !f.is_finite() {
                return None;
            }
            let bits = f.to_bits();
            let biased = ((bits >> 52) & 0x7ff) as i32;
            if biased == 0 && *f != 0.0 {
                return None;
            }
            let mut p = i128::from((bits & ((1 << 52) - 1)) | 1 << 52);
            let mut q = 1075 - biased;
            if *f == 0.0 {
                (p, q) = (0, 0);
            }
            while q > 0 && p & 1 == 0 {
                p >>= 1;
                q -= 1;
            }
            let p = if *f < 0.0 { -p } else { p };
            let (num, den) = if q >= 0 {
                (p, 1i128.checked_shl(q as u32).filter(|_| q < 126)?)
            } else {
                (
                    p.checked_mul(1i128.checked_shl(-q as u32).filter(|_| q > -73)?)?,
                    1,
                )
            };
            if times {
                (us.checked_mul(num)?, den)
            } else {
                (us.checked_mul(den)?, num)
            }
        }
        _ if times => return None,
        _ => (us, i128::from(as_int(k)?)),
    };
    if d == 0 {
        return None;
    }
    let (n, d) = if d < 0 {
        (n.checked_neg()?, -d)
    } else {
        (n, d)
    };
    let (mut q, r) = match (i64::try_from(n), i64::try_from(d)) {
        (Ok(n), Ok(d)) => (i128::from(n.div_euclid(d)), i128::from(n.rem_euclid(d))),
        _ => (n.div_euclid(d), n.rem_euclid(d)),
    };
    if r > d - r || (r == d - r && q & 1 == 1) {
        q += 1;
    }
    new_td(st, 0, 0, q)
}

/// `delta / other`, `delta // other` and `delta % other` of two deltas,
/// and `delta // n` of an `int`. `None` for a divisor of zero, or where a
/// quotient needs more than a machine number.
fn td_divide(
    a: &[Object],
    op: weavepy_compiler::BinOpKind,
) -> Option<Result<Object, RuntimeError>> {
    use weavepy_compiler::BinOpKind as B;
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let n = td_us(td_fields(inst(x, KIND_TIMEDELTA)?, st)?);
    let (d, delta) = match y {
        Object::Instance(j) if kind_of(y) == KIND_TIMEDELTA => (td_us(td_fields(j, st)?), true),
        _ => (i128::from(as_int(y)?), false),
    };
    if d == 0 {
        return None;
    }
    // (Floor division: the quotient rounds down for either sign.)
    let floor = || {
        let (q, r) = (n / d, n % d);
        if r != 0 && (r < 0) != (d < 0) {
            (q - 1, r + d)
        } else {
            (q, r)
        }
    };
    match (op, delta) {
        (B::Div, true) => {
            // (Both exact as floats: one correctly rounded division.)
            let exact = |v: i128| (v.unsigned_abs() <= 1 << 53).then_some(v as f64);
            Some(Ok(Object::Float(exact(n)? / exact(d)?)))
        }
        (B::FloorDiv, true) => Some(Ok(Object::Int(i64::try_from(floor().0).ok()?))),
        (B::FloorDiv, false) => new_td(st, 0, 0, floor().0),
        (B::Mod, true) => new_td(st, 0, 0, floor().1),
        _ => None,
    }
}

fn td_bool(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    Some(Ok(Object::Bool(p != (0, 0, 0))))
}

/// `hash((days, seconds, microseconds))`: the replaced `__hash__`'s
/// value for a `timedelta` (`hash(self._getstate())`).
fn td_tuple_hash(d: i64, s: i64, us: i64) -> Option<i64> {
    let h = |v: i64| crate::object::numeric_hash(&Object::Int(v));
    Some(crate::object::combine_tuple_hash(&[h(d)?, h(s)?, h(us)?]))
}

fn td_hash(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let (d, s, us) = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    Some(Ok(Object::Int(td_tuple_hash(d, s, us)?)))
}

fn date_hash(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let (y, m, d) = date_fields(inst(x, KIND_DATE)?, st)?;
    if !valid_date(y, m, d) {
        return None;
    }
    // `hash(self._getstate())`: a one-tuple of the state bytes.
    let state = [(y / 256) as u8, (y % 256) as u8, m as u8, d as u8];
    let h = crate::object::py_bytes_hash(&state);
    Some(Ok(Object::Int(crate::object::combine_tuple_hash(&[h]))))
}

/// The replaced `datetime.__hash__` for a naive, fixed-offset or zone
/// value: the state bytes' hash when naive, else the hash of the UTC
/// value as a `timedelta` since 0001-01-01 (`fold` never changes a fixed
/// offset; a zone's is read as `fold=0` has it).
fn dt_hash(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    // (A zone's offset as `fold=0` has it, which the Python code hashes
    // by.)
    let tz = match tz_of(&f.tz, st) {
        Some(tz) => tz,
        None => Tz::Fixed(zone_off(&f, st, 0)?),
    };
    let h = match tz {
        Tz::Naive => {
            let state = [
                (f.y / 256) as u8,
                (f.y % 256) as u8,
                f.m as u8,
                f.d as u8,
                f.hh as u8,
                f.mm as u8,
                f.ss as u8,
                (f.us >> 16) as u8,
                (f.us >> 8 & 0xff) as u8,
                (f.us & 0xff) as u8,
            ];
            crate::object::py_bytes_hash(&state)
        }
        Tz::Fixed(off) => {
            let total = dt_us(&f) - off;
            let days = total.div_euclid(US_PER_DAY);
            let rest = total.rem_euclid(US_PER_DAY);
            td_tuple_hash(
                i64::try_from(days).ok()?,
                (rest / 1_000_000) as i64,
                (rest % 1_000_000) as i64,
            )?
        }
    };
    Some(Ok(Object::Int(h)))
}

fn td_cmp(a: &[Object]) -> Option<std::cmp::Ordering> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let p = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    let q = td_fields(inst(y, KIND_TIMEDELTA)?, st)?;
    Some(p.cmp(&q))
}

macro_rules! cmp_fast {
    ($name:ident, $cmp:ident, $pred:expr) => {
        fn $name(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
            let o = $cmp(a)?;
            let pred: fn(std::cmp::Ordering) -> bool = $pred;
            Some(Ok(Object::Bool(pred(o))))
        }
    };
}

cmp_fast!(td_eq, td_cmp, |o| o.is_eq());
cmp_fast!(td_lt, td_cmp, |o| o.is_lt());
cmp_fast!(td_le, td_cmp, |o| o.is_le());
cmp_fast!(td_gt, td_cmp, |o| o.is_gt());
cmp_fast!(td_ge, td_cmp, |o| o.is_ge());

/// The replaced `time.__hash__` for a naive value or one at a zero
/// fixed offset: the hash of its state bytes (`fold` never changes it).
/// Another offset is the Python method's.
fn time_hash(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let f = time_fields(inst(x, KIND_TIME)?, st)?;
    if !f.valid() || !matches!(tz_of(&f.tz, st)?, Tz::Naive | Tz::Fixed(0)) {
        return None;
    }
    let state = [
        f.hh as u8,
        f.mm as u8,
        f.ss as u8,
        (f.us >> 16) as u8,
        (f.us >> 8 & 0xff) as u8,
        (f.us & 0xff) as u8,
    ];
    Some(Ok(Object::Int(crate::object::py_bytes_hash(&state))))
}

/// `hash(x)` of a natively served `timedelta`, `date`, `time`,
/// `datetime`, `timezone` or `Decimal` whose class keeps the native
/// `__hash__`, for
/// the leaf hashing paths (`hash()`, a dict or set probe).
pub(crate) fn leaf_hash(x: &Object) -> Option<i64> {
    let Object::Instance(i) = x else {
        return None;
    };
    let cls = i.cls_raw();
    let kind = cls.native_kind.get();
    if kind == KIND_DECIMAL {
        return super::decimal_native::leaf_hash(i);
    }
    if !matches!(
        kind,
        KIND_TIMEDELTA | KIND_DATE | KIND_TIME | KIND_DATETIME | KIND_TIMEZONE
    ) {
        return None;
    }
    let st = state_of_cls(cls)?;
    if !verified(st, cls, kind) {
        return None;
    }
    // SAFETY: a shallow copy the fast halves only read; never dropped.
    let args = std::mem::ManuallyDrop::new(unsafe { [std::ptr::read(x)] });
    let r = match kind {
        KIND_TIMEDELTA => td_hash(&args[..]),
        KIND_DATE => date_hash(&args[..]),
        KIND_TIME => time_hash(&args[..]),
        KIND_TIMEZONE => tz_hash(&args[..]),
        _ => dt_hash(&args[..]),
    }?;
    match r {
        Ok(Object::Int(h)) => Some(h),
        _ => None,
    }
}

/// Two exact `time`s that are both naive or share one zone object, by
/// their fields (`fold` doesn't count). Other pairs compare offsets:
/// the Python method's.
fn time_cmp(a: &[Object]) -> Option<std::cmp::Ordering> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let p = time_fields(inst(x, KIND_TIME)?, st)?;
    let q = time_fields(inst(y, KIND_TIME)?, st)?;
    let same_zone = match (&p.tz, &q.tz) {
        (Object::None, Object::None) => true,
        (Object::Instance(a), Object::Instance(b)) => Rc::ptr_eq(a, b),
        _ => false,
    };
    same_zone.then(|| (p.hh, p.mm, p.ss, p.us).cmp(&(q.hh, q.mm, q.ss, q.us)))
}

cmp_fast!(time_eq, time_cmp, |o| o.is_eq());
cmp_fast!(time_lt, time_cmp, |o| o.is_lt());
cmp_fast!(time_le, time_cmp, |o| o.is_le());
cmp_fast!(time_gt, time_cmp, |o| o.is_gt());
cmp_fast!(time_ge, time_cmp, |o| o.is_ge());

/// `dt.time()`: the naive `time` of an exact `datetime`'s fields.
fn dt_time(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    dt_time_with(a, false)
}

/// `dt.timetz()`: as `dt.time()`, keeping the zone.
fn dt_timetz(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    dt_time_with(a, true)
}

fn dt_time_with(a: &[Object], zone: bool) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    tz_ok(&f.tz, st)?;
    let tz = if zone { f.tz } else { Object::None };
    new_time(
        st,
        Tm {
            hh: f.hh,
            mm: f.mm,
            ss: f.ss,
            us: f.us,
            tz,
            fold: f.fold,
        },
    )
    .map(Ok)
}

/// `datetime.combine(date, time)` of the exact classes (a `datetime`
/// counts as a date): the date's day at the time's fields, in the
/// time's zone. A `tzinfo` argument is the Python method's.
fn dt_combine(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls), d, t] = a else {
        return None;
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.datetime.as_ptr()) {
        return None;
    }
    let di = match kind_of(d) {
        KIND_DATE | KIND_DATETIME => match d {
            Object::Instance(i) => i,
            _ => return None,
        },
        _ => return None,
    };
    let (y, m, day) = date_fields(di, st)?;
    let f = time_fields(inst(t, KIND_TIME)?, st)?;
    if !valid_date(y, m, day) || !f.valid() {
        return None;
    }
    tz_ok(&f.tz, st)?;
    new_dt(
        st,
        Dt {
            y,
            m,
            d: day,
            hh: f.hh,
            mm: f.mm,
            ss: f.ss,
            us: f.us,
            tz: f.tz,
            fold: f.fold,
        },
    )
    .map(Ok)
}

/// `date.fromordinal(n)` of the exact class, for an ordinal in range.
fn date_fromordinal(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls), Object::Int(n)] = a else {
        return None;
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.date.as_ptr()) || !(1..=MAX_ORDINAL).contains(n) {
        return None;
    }
    let (y, m, d) = ord2ymd(*n);
    Some(Ok(new_date(st, y, m, d)?))
}

/// `str(dt)`: `dt.isoformat(sep=' ')`.
fn dt_str(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    dt_isoformat(&[x.clone(), Object::from_static(" ")])
}

fn date_toordinal(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let i = match kind_of(x) {
        KIND_DATE | KIND_DATETIME => match x {
            Object::Instance(i) => i,
            _ => return None,
        },
        _ => return None,
    };
    let (y, m, d) = date_fields(i, st)?;
    if !valid_date(y, m, d) {
        return None;
    }
    Some(Ok(Object::Int(ymd2ord(y, m, d))))
}

fn date_weekday(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let Ok(Object::Int(o)) = date_toordinal(a)? else {
        return None;
    };
    Some(Ok(Object::Int((o + 6) % 7)))
}

fn date_isoweekday(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let Ok(Object::Int(o)) = date_toordinal(a)? else {
        return None;
    };
    Some(Ok(Object::Int(match o % 7 {
        0 => 7,
        r => r,
    })))
}

/// `d.isocalendar()` of a `date` or `datetime` (a subclass's too): the
/// ISO year, week and weekday as an `IsoCalendarDate`, as the Python
/// method computes them.
fn date_isocalendar(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let Ok(Object::Int(today)) = date_toordinal(a)? else {
        return None;
    };
    let st = state_of(&a[0])?;
    let cls = st.iso_calendar_date.upgrade()?;
    let mut year = date_fields(inst_any_date(&a[0])?, st)?.0;
    let week1monday = |y: i64| {
        let first = ymd2ord(y, 1, 1);
        let wd = (first + 6) % 7;
        first - wd + if wd > 3 { 7 } else { 0 }
    };
    let mut mon = week1monday(year);
    let (mut week, mut day) = ((today - mon).div_euclid(7), (today - mon).rem_euclid(7));
    if week < 0 {
        year -= 1;
        mon = week1monday(year);
        (week, day) = ((today - mon).div_euclid(7), (today - mon).rem_euclid(7));
    } else if week >= 52 && today >= week1monday(year + 1) {
        year += 1;
        week = 0;
    }
    let t = Object::new_tuple_array([
        Object::Int(year),
        Object::Int(week + 1),
        Object::Int(day + 1),
    ]);
    Some(Ok(Object::Instance(Rc::new(PyInstance::with_native(
        cls, t,
    )))))
}

/// A `date` or `datetime` instance (a subclass's too).
fn inst_any_date(x: &Object) -> Option<&PyInstance> {
    match (kind_of(x), x) {
        (KIND_DATE | KIND_DATETIME, Object::Instance(i)) => Some(i),
        _ => None,
    }
}

/// `date + timedelta` / `date - timedelta` (only whole days count).
fn date_shift(a: &[Object], sign: i64) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let (yy, m, d) = date_fields(inst(x, KIND_DATE)?, st)?;
    let (days, _, _) = td_fields(inst(y, KIND_TIMEDELTA)?, st)?;
    if !valid_date(yy, m, d) {
        return None;
    }
    let o = ymd2ord(yy, m, d) + sign * days;
    if !(1..=MAX_ORDINAL).contains(&o) {
        return Some(Err(overflow_error("date value out of range")));
    }
    let (ny, nm, nd) = ord2ymd(o);
    Some(Ok(new_date(st, ny, nm, nd)?))
}

fn date_add(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    date_shift(a, 1)
}

fn date_sub(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    if kind_of(y) == KIND_TIMEDELTA {
        return date_shift(a, -1);
    }
    let st = state_of(x)?;
    let (y1, m1, d1) = date_fields(inst(x, KIND_DATE)?, st)?;
    let (y2, m2, d2) = date_fields(inst(y, KIND_DATE)?, st)?;
    if !valid_date(y1, m1, d1) || !valid_date(y2, m2, d2) {
        return None;
    }
    new_td(
        st,
        i128::from(ymd2ord(y1, m1, d1) - ymd2ord(y2, m2, d2)),
        0,
        0,
    )
}

fn date_cmp(a: &[Object]) -> Option<std::cmp::Ordering> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let p = date_fields(inst(x, KIND_DATE)?, st)?;
    let q = date_fields(inst(y, KIND_DATE)?, st)?;
    Some(p.cmp(&q))
}

cmp_fast!(date_eq, date_cmp, |o| o.is_eq());
cmp_fast!(date_lt, date_cmp, |o| o.is_lt());
cmp_fast!(date_le, date_cmp, |o| o.is_le());
cmp_fast!(date_gt, date_cmp, |o| o.is_gt());
cmp_fast!(date_ge, date_cmp, |o| o.is_ge());

fn date_isoformat(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let (y, m, d) = date_fields(inst(x, KIND_DATE)?, st)?;
    if !valid_date(y, m, d) {
        return None;
    }
    let mut out = Vec::with_capacity(10);
    push_ymd(&mut out, y, m, d);
    Some(Ok(text_object(&out)))
}

/// `repr(d)` of an exact `date`: `datetime.date(2024, 5, 17)`. A
/// subclass's (its own module and name) is the Python method's.
fn date_repr(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let i = inst(x, KIND_DATE)?;
    if !std::ptr::eq(i.cls_raw(), st.date.as_ptr()) {
        return None;
    }
    let (y, m, d) = date_fields(i, st)?;
    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(b"datetime.date(");
    for (k, v) in [y, m, d].into_iter().enumerate() {
        if k > 0 {
            out.extend_from_slice(b", ");
        }
        push_num(&mut out, v, 1);
    }
    out.push(b')');
    Some(Ok(text_object(&out)))
}

/// `repr(dt)` of an exact naive `datetime`: its fields, the microseconds
/// and then the seconds left out while zero, and `fold=1` when set. An
/// aware one (its `tzinfo`'s repr) or a subclass's is the Python
/// method's.
fn dt_repr(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let i = inst(x, KIND_DATETIME)?;
    if !std::ptr::eq(i.cls_raw(), st.datetime.as_ptr()) {
        return None;
    }
    let f = dt_fields(i, st)?;
    if !matches!(f.tz, Object::None) {
        return None;
    }
    let mut parts = [f.y, f.m, f.d, f.hh, f.mm, f.ss, f.us];
    let mut n = parts.len();
    if parts[n - 1] == 0 {
        n -= 1;
        if parts[n - 1] == 0 {
            n -= 1;
        }
    }
    let mut out = Vec::with_capacity(48);
    out.extend_from_slice(b"datetime.datetime(");
    for (k, v) in parts.iter_mut().take(n).enumerate() {
        if k > 0 {
            out.extend_from_slice(b", ");
        }
        push_num(&mut out, *v, 1);
    }
    if f.fold != 0 {
        out.extend_from_slice(b", fold=1");
    }
    out.push(b')');
    Some(Ok(text_object(&out)))
}

/// `str(td)`: `[D day[s], ]H:MM:SS[.UUUUUU]`.
fn td_str(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let (d, s, us) = td_fields(inst(x, KIND_TIMEDELTA)?, st)?;
    if !(0..86_400).contains(&s) || !(0..1_000_000).contains(&us) {
        return None;
    }
    let mut out = Vec::with_capacity(32);
    if d != 0 {
        push_num(&mut out, d, 1);
        out.extend_from_slice(if d.unsigned_abs() != 1 {
            b" days, "
        } else {
            b" day, "
        });
    }
    push_num(&mut out, s / 3600, 1);
    out.push(b':');
    push_num(&mut out, s / 60 % 60, 2);
    out.push(b':');
    push_num(&mut out, s % 60, 2);
    if us != 0 {
        out.push(b'.');
        push_num(&mut out, us, 6);
    }
    Some(Ok(text_object(&out)))
}

/// `repr(td)` of an exact `timedelta`: `datetime.timedelta(days=1,
/// seconds=3723)`, its zero fields left out (`datetime.timedelta(0)` for
/// none). A subclass's is the Python method's.
fn td_repr(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let i = inst(x, KIND_TIMEDELTA)?;
    if !std::ptr::eq(i.cls_raw(), st.timedelta.as_ptr()) {
        return None;
    }
    let (d, s, us) = td_fields(i, st)?;
    let mut out = Vec::with_capacity(48);
    out.extend_from_slice(b"datetime.timedelta(");
    let mut first = true;
    for (name, v) in [(&b"days="[..], d), (b"seconds=", s), (b"microseconds=", us)] {
        if v == 0 {
            continue;
        }
        if !first {
            out.extend_from_slice(b", ");
        }
        first = false;
        out.extend_from_slice(name);
        push_num(&mut out, v, 1);
    }
    if first {
        out.push(b'0');
    }
    out.push(b')');
    Some(Ok(text_object(&out)))
}

/// A `timezone`'s offset as its `timedelta`'s fields.
fn tz_offset_fields(o: &Object, st: &State) -> Option<(i64, i64, i64)> {
    let i = inst(o, KIND_TIMEZONE)?;
    let off = {
        let s = i.slots.try_borrow().ok()?;
        s.get_hinted(TZ_OFFSET, &st.names.offset)?.clone()
    };
    td_fields(inst(&off, KIND_TIMEDELTA)?, st)
}

/// `tz == other` of two `timezone`s: their offsets equal (the names don't
/// count). Anything else is the Python method's `NotImplemented`.
fn tz_eq(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let p = tz_offset_fields(x, st)?;
    let q = tz_offset_fields(y, st)?;
    Some(Ok(Object::Bool(p == q)))
}

/// `hash(tz)`: its offset's hash.
fn tz_hash(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let (d, s, us) = tz_offset_fields(x, st)?;
    Some(Ok(Object::Int(td_tuple_hash(d, s, us)?)))
}

/// Append `v` in decimal, zero-padded to `width` digits:
/// `format!("{v:0width$}")` without the formatting machinery.
#[inline]
fn push_num(out: &mut Vec<u8>, v: i64, width: usize) {
    const LIMIT: [i64; 7] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000];
    if width < LIMIT.len() && (0..LIMIT[width]).contains(&v) {
        // Exactly `width` digits.
        let start = out.len();
        out.resize(start + width, b'0');
        let mut n = v as u32;
        for b in out[start..].iter_mut().rev() {
            *b = b'0' + (n % 10) as u8;
            n /= 10;
        }
        return;
    }
    let mut buf = [b'0'; 20];
    let mut n = v.unsigned_abs();
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    let start = i.min(buf.len() - width.min(buf.len()));
    if v < 0 {
        out.push(b'-');
    }
    out.extend_from_slice(&buf[start..]);
}

/// `YYYY-MM-DD`.
#[inline]
fn push_ymd(out: &mut Vec<u8>, y: i64, m: i64, d: i64) {
    push_num(out, y, 4);
    out.push(b'-');
    push_num(out, m, 2);
    out.push(b'-');
    push_num(out, d, 2);
}

/// `HH:MM:SS`.
#[inline]
fn push_hms(out: &mut Vec<u8>, hh: i64, mm: i64, ss: i64) {
    push_num(out, hh, 2);
    out.push(b':');
    push_num(out, mm, 2);
    out.push(b':');
    push_num(out, ss, 2);
}

/// A `str` of `text` (UTF-8: ASCII fields around the caller's text).
#[inline]
fn text_object(text: &[u8]) -> Object {
    // SAFETY: the formatters write ASCII and copy whole UTF-8 sequences.
    let text = unsafe { std::str::from_utf8_unchecked(text) };
    if text.is_ascii() {
        Object::Str(SharedStr::from_ascii(text))
    } else {
        Object::Str(SharedStr::from(text))
    }
}

/// `date.replace(year=None, month=None, day=None)`, positional form.
fn date_replace(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (x, rest) = a.split_first()?;
    let st = state_of(x)?;
    let (mut y, mut m, mut d) = date_fields(inst(x, KIND_DATE)?, st)?;
    if rest.len() > 3 {
        return None;
    }
    for (i, v) in rest.iter().enumerate() {
        // (`Unbound`: a keyword call's gap.)
        if matches!(v, Object::None | Object::Unbound) {
            continue;
        }
        let v = as_int(v)?;
        match i {
            0 => y = v,
            1 => m = v,
            _ => d = v,
        }
    }
    if !valid_date(y, m, d) {
        return None;
    }
    Some(Ok(new_date(st, y, m, d)?))
}

/// A packed `datetime` shifted by `delta_us`: new fields straight from
/// its word (a day count that stays in the month moves only the day),
/// fold cleared, the `tzinfo` shared. `None` when `xi` is not packed or
/// the result leaves the representable range (the general path raises).
#[inline]
fn dt_shift_packed(st: &State, xi: &PyInstance, delta_us: i128) -> Option<Object> {
    let (w, tz) = dt_packed(xi)?;
    let delta = i64::try_from(delta_us).ok()?;
    let (hh, mm, ss, us, _) = word_time(w);
    let n = ((hh * 3600 + mm * 60 + ss) * 1_000_000 + us).checked_add(delta)?;
    let per_day = US_PER_DAY as i64;
    let days = n.div_euclid(per_day);
    let n = n.rem_euclid(per_day);
    let date = if days == 0 {
        w & !((1u64 << W_DAY) - 1)
    } else {
        let (y, m, d) = word_ymd(w);
        let nd = d + days;
        let (y, m, d) = if (1..=days_in_month(y, m)).contains(&nd) {
            (y, m, nd)
        } else {
            let ord = ymd2ord(y, m, d) + days;
            if !(1..=MAX_ORDINAL).contains(&ord) {
                return None;
            }
            ord2ymd(ord)
        };
        ((y as u64) << W_YEAR) | ((m as u64) << W_MONTH) | ((d as u64) << W_DAY)
    };
    let (secs, us) = (n / 1_000_000, n % 1_000_000);
    let word = date
        | (((secs / 3600) as u64) << W_HH)
        | (((secs % 3600 / 60) as u64) << W_MM)
        | (((secs % 60) as u64) << W_SS)
        | ((us as u64) << W_US);
    if !tz.is_null() {
        // SAFETY: `xi` holds a reference; the new value owns this one.
        unsafe { Rc::increment_strong_count(tz) };
    }
    let r = new_packed(st, &st.datetime, KIND_DATETIME, word, tz as usize);
    if r.is_none() && !tz.is_null() {
        // SAFETY: not adopted; release the reference taken above.
        drop(unsafe { Rc::from_raw(tz) });
    }
    r
}

fn dt_add(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let xi = inst(x, KIND_DATETIME)?;
    let delta = td_us(td_fields(inst(y, KIND_TIMEDELTA)?, st)?);
    if let Some(r) = dt_shift_packed(st, xi, delta) {
        return Some(Ok(r));
    }
    let f = dt_fields(xi, st)?;
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    match dt_shift(f, delta) {
        Some(g) => Some(Ok(new_dt(st, g)?)),
        None => Some(Err(overflow_error("date value out of range"))),
    }
}

fn dt_sub(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let xi = inst(x, KIND_DATETIME)?;
    match kind_of(y) {
        KIND_TIMEDELTA => {
            let delta = td_us(td_fields(inst(y, KIND_TIMEDELTA)?, st)?);
            if let Some(r) = dt_shift_packed(st, xi, -delta) {
                return Some(Ok(r));
            }
            let f = dt_fields(xi, st)?;
            if !valid_date(f.y, f.m, f.d) {
                return None;
            }
            match dt_shift(f, -delta) {
                Some(g) => Some(Ok(new_dt(st, g)?)),
                None => Some(Err(overflow_error("date value out of range"))),
            }
        }
        KIND_DATETIME => {
            let j = inst(y, KIND_DATETIME)?;
            if let (Some((wf, tf)), Some((wg, tg))) = (dt_packed(xi), dt_packed(j)) {
                let mut diff = i128::from(word_us(wf) - word_us(wg));
                // (A zone's offset is read with the fields, below.)
                let mut settled = true;
                if !std::ptr::eq(tf, tg) {
                    match (tz_of_ptr(tf, st), tz_of_ptr(tg, st)) {
                        (Some(Tz::Naive), Some(Tz::Naive)) => {}
                        (Some(Tz::Fixed(a)), Some(Tz::Fixed(b))) => diff += b - a,
                        (Some(Tz::Naive), _) | (_, Some(Tz::Naive)) => return None,
                        _ => settled = false,
                    }
                }
                if settled {
                    return new_td(st, 0, 0, diff);
                }
            }
            let f = dt_fields(xi, st)?;
            if !valid_date(f.y, f.m, f.d) {
                return None;
            }
            let g = dt_fields(j, st)?;
            if !valid_date(g.y, g.m, g.d) {
                return None;
            }
            let mut diff = dt_us(&f) - dt_us(&g);
            if !f.tz.is_same(&g.tz) {
                match (tz_at(&f, st)?, tz_at(&g, st)?) {
                    (Tz::Naive, Tz::Naive) => {}
                    (Tz::Fixed(a), Tz::Fixed(b)) => diff += b - a,
                    // The mixed case raises in the Python code.
                    _ => return None,
                }
            }
            new_td(st, 0, 0, diff)
        }
        _ => None,
    }
}

/// `datetime` ordering: `(ordering, comparable)`; `comparable` is false
/// for a naive/aware pair (equality says unequal, ordering raises) and,
/// for equality (`eq`), for a zone's value whose offset depends on its
/// `fold` (a time in a gap or a fold never equals one of another zone).
fn dt_cmp_raw(a: &[Object], eq: bool) -> Option<(std::cmp::Ordering, bool)> {
    let [x, y] = a else { return None };
    let st = state_of(x)?;
    let (xi, yi) = (inst(x, KIND_DATETIME)?, inst(y, KIND_DATETIME)?);
    if let (Some((wf, tf)), Some((wg, tg))) = (dt_packed(xi), dt_packed(yi)) {
        // The fields sit in significance order above the fold bit.
        if std::ptr::eq(tf, tg) {
            return Some(((wf >> 1).cmp(&(wg >> 1)), true));
        }
        match (tz_of_ptr(tf, st), tz_of_ptr(tg, st)) {
            (Some(Tz::Naive), Some(Tz::Naive)) => {
                return Some(((wf >> 1).cmp(&(wg >> 1)), true));
            }
            (Some(Tz::Fixed(a)), Some(Tz::Fixed(b))) => {
                return Some((
                    (i128::from(word_us(wf)) - a).cmp(&(i128::from(word_us(wg)) - b)),
                    true,
                ));
            }
            // (A zone's offset is read with the fields, below.)
            _ => {}
        }
    }
    let f = dt_fields(xi, st)?;
    let g = dt_fields(yi, st)?;
    if !valid_date(f.y, f.m, f.d) || !valid_date(g.y, g.m, g.d) {
        return None;
    }
    if f.tz.is_same(&g.tz) {
        return Some((dt_us(&f).cmp(&dt_us(&g)), true));
    }
    // Each side's offset; for equality, `None` inside when its `fold`
    // changes it.
    let side = |f: &Dt| -> Option<Option<Tz>> {
        match tz_of(&f.tz, st) {
            Some(tz) => Some(Some(tz)),
            None => {
                let off = zone_off(f, st, f.fold)?;
                if eq && zone_off(f, st, 1 - f.fold)? != off {
                    return Some(None);
                }
                Some(Some(Tz::Fixed(off)))
            }
        }
    };
    match (side(&f)?, side(&g)?) {
        (Some(Tz::Naive), Some(Tz::Naive)) => Some((dt_us(&f).cmp(&dt_us(&g)), true)),
        (Some(Tz::Fixed(a)), Some(Tz::Fixed(b))) => {
            Some(((dt_us(&f) - a).cmp(&(dt_us(&g) - b)), true))
        }
        _ => Some((std::cmp::Ordering::Equal, false)),
    }
}

fn dt_eq(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (o, comparable) = dt_cmp_raw(a, true)?;
    Some(Ok(Object::Bool(comparable && o.is_eq())))
}

macro_rules! dt_order {
    ($name:ident, $pred:expr) => {
        fn $name(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
            let (o, comparable) = dt_cmp_raw(a, false)?;
            if !comparable {
                // The Python code raises (with its own message).
                return None;
            }
            let pred: fn(std::cmp::Ordering) -> bool = $pred;
            Some(Ok(Object::Bool(pred(o))))
        }
    };
}

dt_order!(dt_lt, |o| o.is_lt());
dt_order!(dt_le, |o| o.is_le());
dt_order!(dt_gt, |o| o.is_gt());
dt_order!(dt_ge, |o| o.is_ge());

fn dt_date(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let (y, m, d) = date_fields(inst(x, KIND_DATETIME)?, st)?;
    if !valid_date(y, m, d) {
        return None;
    }
    Some(Ok(new_date(st, y, m, d)?))
}

/// `_format_offset(off, sep)` for a fixed offset in microseconds.
fn format_offset(out: &mut Vec<u8>, off: i128, sep: &[u8]) {
    let (sign, mut v) = if off < 0 { (b'-', -off) } else { (b'+', off) };
    let hh = (v / 3_600_000_000) as i64;
    v %= 3_600_000_000;
    let mm = (v / 60_000_000) as i64;
    v %= 60_000_000;
    out.push(sign);
    push_num(out, hh, 2);
    out.extend_from_slice(sep);
    push_num(out, mm, 2);
    if v != 0 {
        out.extend_from_slice(sep);
        push_num(out, (v / 1_000_000) as i64, 2);
        if v % 1_000_000 != 0 {
            out.push(b'.');
            push_num(out, (v % 1_000_000) as i64, 6);
        }
    }
}

/// The `timespec` names `isoformat` takes, the omitted one (`Unbound`, a
/// keyword call's gap) as `auto`.
fn timespec_of(v: Option<&Object>) -> Option<&'static str> {
    Some(match v {
        None | Some(Object::Unbound) => "auto",
        Some(Object::Str(s)) => match &**s {
            "auto" => "auto",
            "hours" => "hours",
            "minutes" => "minutes",
            "seconds" => "seconds",
            "milliseconds" => "milliseconds",
            "microseconds" => "microseconds",
            _ => return None,
        },
        Some(_) => return None,
    })
}

/// `_format_time(hh, mm, ss, us, timespec)`.
fn push_clock(out: &mut Vec<u8>, hh: i64, mm: i64, ss: i64, us: i64, spec: &str) {
    match spec {
        "hours" => push_num(out, hh, 2),
        "minutes" => {
            push_num(out, hh, 2);
            out.push(b':');
            push_num(out, mm, 2);
        }
        "milliseconds" => {
            push_hms(out, hh, mm, ss);
            out.push(b'.');
            push_num(out, us / 1000, 3);
        }
        "microseconds" => {
            push_hms(out, hh, mm, ss);
            out.push(b'.');
            push_num(out, us, 6);
        }
        "seconds" => push_hms(out, hh, mm, ss),
        _ => {
            push_hms(out, hh, mm, ss);
            if us != 0 {
                out.push(b'.');
                push_num(out, us, 6);
            }
        }
    }
}

/// `datetime.isoformat(sep='T', timespec='auto')`, positional form (an
/// `Unbound` argument is an omitted one).
fn dt_isoformat(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (x, rest) = a.split_first()?;
    let sep = match rest.first() {
        None | Some(Object::Unbound) => 'T',
        Some(Object::Str(s)) => {
            let mut cs = s.chars();
            let c = cs.next()?;
            if cs.next().is_some() {
                return None;
            }
            c
        }
        Some(_) => return None,
    };
    let spec = timespec_of(rest.get(1))?;
    if rest.len() > 2 {
        return None;
    }
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    let tz = tz_at(&f, st)?;
    let mut out = Vec::with_capacity(40);
    push_ymd(&mut out, f.y, f.m, f.d);
    out.extend_from_slice(sep.encode_utf8(&mut [0; 4]).as_bytes());
    push_clock(&mut out, f.hh, f.mm, f.ss, f.us, spec);
    if let Tz::Fixed(off) = tz {
        format_offset(&mut out, off, b":");
    }
    Some(Ok(text_object(&out)))
}

/// `str(t)`: [`time_isoformat_spec`] with the default `timespec`.
fn time_isoformat(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [_] = a else { return None };
    time_isoformat_spec(a)
}

/// `time.isoformat(timespec='auto')`, positional form (an `Unbound`
/// argument is an omitted one): the fields to the `timespec`, and a fixed
/// zone's offset.
fn time_isoformat_spec(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (x, rest) = a.split_first()?;
    if rest.len() > 1 {
        return None;
    }
    let spec = timespec_of(rest.first())?;
    let st = state_of(x)?;
    let f = time_fields(inst(x, KIND_TIME)?, st)?;
    if !f.valid() {
        return None;
    }
    let tz = tz_of(&f.tz, st)?;
    let mut out = Vec::with_capacity(24);
    push_clock(&mut out, f.hh, f.mm, f.ss, f.us, spec);
    if let Tz::Fixed(off) = tz {
        format_offset(&mut out, off, b":");
    }
    Some(Ok(text_object(&out)))
}

/// `strftime` over the fields a `date`, a `time` (on the first day of
/// 1900) or a `datetime` holds: numeric directives rendered here, a format
/// with names of days or months or another of the locale's directives by
/// the platform's `strftime`, as `_wrap_strftime` hands it over.
fn strftime_text(
    y: i64,
    m: i64,
    d: i64,
    time: Option<(i64, i64, i64, i64)>,
    tz: &Tz,
    fmt: &str,
) -> Option<Object> {
    if let Some(s) = strftime_numeric::<false>(y, m, d, time, tz, fmt) {
        return Some(text_object(&s));
    }
    #[cfg(unix)]
    {
        if !fmt.is_ascii() || fmt.as_bytes().contains(&0) {
            return None;
        }
        let left = strftime_numeric::<true>(y, m, d, time, tz, fmt)?;
        let (hh, mm, ss, _) = time.unwrap_or((0, 0, 0, 0));
        let yday = DAYS_BEFORE_MONTH[(m - 1) as usize] + i64::from(m > 2 && is_leap(y)) + d;
        // (Sunday is 0 here, and the ordinal 7 a Sunday.)
        let wday = ymd2ord(y, m, d) % 7;
        let out = super::time::strftime_fields(
            std::str::from_utf8(&left).ok()?,
            [y, m, d, hh, mm, ss, wday, yday],
        );
        Some(crate::builtins::bridge_to_object(&out))
    }
    #[cfg(not(unix))]
    None
}

/// The numeric directives of `fmt` (no locale involvement) rendered. With
/// `REST` the locale's own are left in place for the platform's `strftime`
/// to render, percent signs doubled; without, one of them declines, and
/// any other directive does either way. The result is UTF-8: literal text
/// is copied byte for byte, and a directive is ASCII.
fn strftime_numeric<const REST: bool>(
    y: i64,
    m: i64,
    d: i64,
    time: Option<(i64, i64, i64, i64)>,
    tz: &Tz,
    fmt: &str,
) -> Option<Vec<u8>> {
    let (hh, mm, ss, us) = time.unwrap_or((0, 0, 0, 0));
    let fmt = fmt.as_bytes();
    let mut out = Vec::with_capacity(fmt.len() + 16);
    let mut i = 0;
    while i < fmt.len() {
        let c = fmt[i];
        i += 1;
        if c != b'%' {
            out.push(c);
            continue;
        }
        let k = *fmt.get(i)?;
        i += 1;
        match k {
            b'Y' => push_num(&mut out, y, 4),
            b'm' => push_num(&mut out, m, 2),
            b'd' => push_num(&mut out, d, 2),
            b'H' => push_num(&mut out, hh, 2),
            b'M' => push_num(&mut out, mm, 2),
            b'S' => push_num(&mut out, ss, 2),
            b'f' => push_num(&mut out, us, 6),
            b'y' => push_num(&mut out, y % 100, 2),
            b'j' => {
                let doy = DAYS_BEFORE_MONTH[(m - 1) as usize] + i64::from(m > 2 && is_leap(y)) + d;
                push_num(&mut out, doy, 3);
            }
            b'I' => {
                let h12 = match hh % 12 {
                    0 => 12,
                    h => h,
                };
                push_num(&mut out, h12, 2);
            }
            b'F' => push_ymd(&mut out, y, m, d),
            b'T' => push_hms(&mut out, hh, mm, ss),
            b'%' => {
                out.push(b'%');
                if REST {
                    out.push(b'%');
                }
            }
            b'z' => match tz {
                Tz::Naive => {}
                Tz::Fixed(off) => format_offset(&mut out, *off, b""),
            },
            b':' => {
                if *fmt.get(i)? != b'z' {
                    return None;
                }
                i += 1;
                match tz {
                    Tz::Naive => {}
                    Tz::Fixed(off) => format_offset(&mut out, *off, b":"),
                }
            }
            // (A naive object's `%Z` is empty.)
            b'Z' if matches!(tz, Tz::Naive) => {}
            b'a' | b'A' | b'b' | b'B' | b'h' | b'p' | b'e' | b'D' | b'R' | b'U' | b'W' | b'V'
            | b'u' | b'w'
                if REST =>
            {
                out.extend_from_slice(&[b'%', k]);
            }
            // (Its century may need the zeros the platform leaves out, and
            // the locale's own forms may name the zone.)
            b'G' if REST && y > 1000 => out.extend_from_slice(b"%G"),
            b'c' | b'x' | b'X' | b'r' if REST && matches!(tz, Tz::Naive) => {
                out.extend_from_slice(&[b'%', k]);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// `time.strftime`, on the first day of 1900 as `_pydatetime` has it.
fn time_strftime(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, Object::Str(fmt)] = a else {
        return None;
    };
    let st = state_of(x)?;
    let f = time_fields(inst(x, KIND_TIME)?, st)?;
    if !f.valid() {
        return None;
    }
    let tz = tz_of(&f.tz, st)?;
    strftime_text(1900, 1, 1, Some((f.hh, f.mm, f.ss, f.us)), &tz, fmt).map(Ok)
}

fn dt_strftime(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, Object::Str(fmt)] = a else {
        return None;
    };
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    let tz = tz_at(&f, st)?;
    strftime_text(f.y, f.m, f.d, Some((f.hh, f.mm, f.ss, f.us)), &tz, fmt).map(Ok)
}

fn date_strftime(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x, Object::Str(fmt)] = a else {
        return None;
    };
    let st = state_of(x)?;
    let (y, m, d) = date_fields(inst(x, KIND_DATE)?, st)?;
    if !valid_date(y, m, d) {
        return None;
    }
    // A date has no time or offset: `%z` formats as empty, like CPython.
    strftime_text(y, m, d, None, &Tz::Naive, fmt).map(Ok)
}

fn digits(b: &[u8]) -> Option<i64> {
    if b.is_empty() || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(b.iter().fold(0, |n, c| n * 10 + i64::from(c - b'0')))
}

/// `datetime.fromisoformat` for `YYYY-MM-DD[?HH[:MM[:SS[.fff[fff]]]]]`
/// with an optional `Z` or `±HH:MM[:SS[.ffffff]]` offset. Any other
/// spelling (week dates, compact forms, hour 24, …) declines.
fn dt_fromisoformat(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls), Object::Str(s)] = a else {
        return None;
    };
    if cls.native_kind.get() != KIND_DATETIME {
        return None;
    }
    let st = state_of_cls(cls)?;
    let b = s.as_bytes();
    if b.len() < 10 || !s.is_ascii() || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d) = (digits(&b[0..4])?, digits(&b[5..7])?, digits(&b[8..10])?);
    if !valid_date(y, m, d) {
        return None;
    }
    let mut f = Dt {
        y,
        m,
        d,
        hh: 0,
        mm: 0,
        ss: 0,
        us: 0,
        tz: Object::None,
        fold: 0,
    };
    if b.len() > 10 {
        let t = &b[11..];
        if t.is_empty() {
            return None;
        }
        // Split off the offset.
        let tz_at = t.iter().position(|c| matches!(c, b'+' | b'-' | b'Z'));
        let (time, off) = match tz_at {
            Some(i) => (&t[..i], Some(&t[i..])),
            None => (t, None),
        };
        let (hh, mm, ss, us) = parse_hms(time)?;
        if hh > 23 || mm > 59 || ss > 59 {
            return None;
        }
        (f.hh, f.mm, f.ss, f.us) = (hh, mm, ss, us);
        if let Some(off) = off {
            f.tz = if off == b"Z" {
                Object::Instance(st.utc.upgrade()?)
            } else if off[0] == b'Z' {
                // Text after `Z` is malformed; the Python code raises.
                return None;
            } else {
                let sign: i128 = if off[0] == b'-' { -1 } else { 1 };
                let body = &off[1..];
                // `±HH:MM[:SS[.ffffff]]` only (the colon forms).
                if body.len() < 5 || body[2] != b':' {
                    return None;
                }
                let (oh, om, os, ous) = parse_hms(body)?;
                if om > 59 || os > 59 {
                    return None;
                }
                let us = sign
                    * ((i128::from(oh) * 3600 + i128::from(om) * 60 + i128::from(os)) * 1_000_000
                        + i128::from(ous));
                if us == 0 {
                    Object::Instance(st.utc.upgrade()?)
                } else if us.abs() >= US_PER_DAY {
                    return None;
                } else {
                    new_timezone(st, us)?
                }
            };
        }
    }
    Some(Ok(new_dt(st, f)?))
}

/// `datetime.strptime` for the usual formats (see `strptime_native`).
fn dt_strptime(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls), Object::Str(s), Object::Str(format)] = a else {
        return None;
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.datetime.as_ptr()) {
        return None;
    }
    let p = super::strptime_native::parse(s, format)?;
    if !valid_date(p.year, p.month, p.day) || p.second > 59 {
        return None;
    }
    let tz = match p.offset {
        None => Object::None,
        Some(0) => Object::Instance(st.utc.upgrade()?),
        Some(s) if s.abs() < 86400 => new_timezone(st, i128::from(s) * 1_000_000)?,
        Some(_) => return None,
    };
    Some(Ok(new_dt(
        st,
        Dt {
            y: p.year,
            m: p.month,
            d: p.day,
            hh: p.hour,
            mm: p.minute,
            ss: p.second,
            us: p.micro,
            tz,
            fold: 0,
        },
    )?))
}

/// `date.strptime`, likewise.
fn date_strptime(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls), Object::Str(s), Object::Str(format)] = a else {
        return None;
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.date.as_ptr()) {
        return None;
    }
    let p = super::strptime_native::parse(s, format)?;
    if !valid_date(p.year, p.month, p.day) {
        return None;
    }
    Some(Ok(new_date(st, p.year, p.month, p.day)?))
}

/// The day of the week (Monday is 0) and of the year of a valid date.
pub(crate) fn week_and_year_day(y: i64, m: i64, d: i64) -> Option<(i64, i64)> {
    valid_date(y, m, d).then(|| {
        let n = ymd2ord(y, m, d);
        ((n + 6) % 7, n - ymd2ord(y, 1, 1) + 1)
    })
}

/// `HH[:MM[:SS[.f{1,6}]]]` (colon-separated only).
fn parse_hms(t: &[u8]) -> Option<(i64, i64, i64, i64)> {
    let hh = digits(t.get(0..2)?)?;
    let mut rest = &t[2..];
    let mut mm = 0;
    let mut ss = 0;
    let mut us = 0;
    if !rest.is_empty() {
        if rest[0] != b':' {
            return None;
        }
        mm = digits(rest.get(1..3)?)?;
        rest = &rest[3..];
        if !rest.is_empty() {
            if rest[0] != b':' {
                return None;
            }
            ss = digits(rest.get(1..3)?)?;
            rest = &rest[3..];
            if !rest.is_empty() {
                if !matches!(rest[0], b'.' | b',') {
                    return None;
                }
                let frac = &rest[1..];
                if frac.is_empty() || !frac.iter().all(u8::is_ascii_digit) {
                    return None;
                }
                let take = frac.len().min(6);
                let mut v = digits(&frac[..take])?;
                for _ in take..6 {
                    v *= 10;
                }
                us = v;
            }
        }
    }
    Some((hh, mm, ss, us))
}

// ---------------------------------------------------------------------
// Local time: `_pydatetime`'s `_mktime` and `_local_timezone`, through
// the libc `localtime_r` that `time.localtime` uses.

/// Seconds since the epoch of naive wall-clock fields.
fn epoch_secs(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> i64 {
    (ymd2ord(y, m, d) - ymd2ord(1970, 1, 1)) * 86_400 + hh * 3600 + mm * 60 + ss
}

/// `time.localtime(u)`'s wall-clock fields, `tm_gmtoff` and `tm_zone`;
/// `None` where it would raise (or a leap second, which `datetime`
/// rejects).
#[cfg(unix)]
fn local_tm(u: i64) -> Option<([i64; 6], i64, Option<Vec<u8>>)> {
    let t = libc::time_t::try_from(u).ok()?;
    // SAFETY: plain C structs, filled by `localtime_r`.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&raw const t, &raw mut tm) }.is_null() || tm.tm_sec > 59 {
        return None;
    }
    let named = !tm.tm_zone.is_null();
    // SAFETY: a NUL-terminated name libc keeps for the process.
    let zone = named.then(|| unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) });
    let zone = zone.map(|z| z.to_bytes().to_vec());
    let f = [
        i64::from(tm.tm_year) + 1900,
        i64::from(tm.tm_mon) + 1,
        i64::from(tm.tm_mday),
        i64::from(tm.tm_hour),
        i64::from(tm.tm_min),
        i64::from(tm.tm_sec),
    ];
    Some((f, tm.tm_gmtoff as i64, zone))
}

#[cfg(not(unix))]
fn local_tm(_u: i64) -> Option<([i64; 6], i64, Option<Vec<u8>>)> {
    None
}

/// `_mktime()` of naive fields with `fold`: the POSIX timestamp whose
/// local time they are (`_pydatetime`'s search, step for step).
fn mktime(f: &Dt, fold: i64) -> Option<i64> {
    const MAX_FOLD_SECONDS: i64 = 24 * 3600;
    let t = epoch_secs(f.y, f.m, f.d, f.hh, f.mm, f.ss);
    let local = |u: i64| -> Option<i64> {
        let ([y, m, d, hh, mm, ss], _, _) = local_tm(u)?;
        Some(epoch_secs(y, m, d, hh, mm, ss))
    };
    let a = local(t)? - t;
    let u1 = t - a;
    let t1 = local(u1)?;
    let b = if t1 == t {
        let u2 = u1
            + if fold == 0 {
                -MAX_FOLD_SECONDS
            } else {
                MAX_FOLD_SECONDS
            };
        let b = local(u2)? - u2;
        if a == b {
            return Some(u1);
        }
        b
    } else {
        t1 - u1
    };
    let u2 = t - b;
    if local(u2)? == t {
        return Some(u2);
    }
    if t1 == t {
        return Some(u1);
    }
    // In a gap: neither offset solves it.
    Some(if fold == 0 { u1.max(u2) } else { u1.min(u2) })
}

/// The timestamp `_local_timezone` reads the local zone at, for naive
/// fields (`None` for an aware value, whose own offset decides).
fn local_ts(f: &Dt) -> Option<i64> {
    let ts = mktime(f, f.fold)?;
    let ts2 = mktime(f, 1 - f.fold)?;
    // A gap or a fold.
    Some(if ts2 != ts && (ts2 > ts) == (f.fold == 1) {
        ts2
    } else {
        ts
    })
}

/// Microseconds since the epoch of fields at a fixed UTC offset `off`.
fn epoch_us(f: &Dt, off: i128) -> i128 {
    dt_us(f) - off - i128::from(ymd2ord(1970, 1, 1)) * US_PER_DAY
}

/// `datetime.timestamp()` of a naive or fixed-offset value.
fn dt_timestamp(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    let secs = match tz_at(&f, st)? {
        Tz::Naive => mktime(&f, f.fold)? as f64 + f.us as f64 / 1e6,
        Tz::Fixed(off) => {
            // (Exact as a float, so the division rounds as the Python
            // code's integer true division does.)
            let n = epoch_us(&f, off);
            if n.unsigned_abs() >= 1 << 53 {
                return None;
            }
            n as f64 / 1e6
        }
    };
    Some(Ok(Object::Float(secs)))
}

/// `datetime.replace(...)` of the fields by position (`year` to `tzinfo`;
/// an absent or `Unbound` one keeps the value's, as does `None` for any
/// but `tzinfo`, whose own default is `True`), `tzinfo` `None` or an
/// instance of a `tzinfo` subclass. `fold` (keyword-only) is the Python
/// method's.
fn dt_replace(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (x, rest) = a.split_first()?;
    if rest.len() > 8 {
        return None;
    }
    let st = state_of(x)?;
    let mut f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    for (i, v) in rest.iter().enumerate() {
        if matches!(v, Object::Unbound) || (i < 7 && matches!(v, Object::None)) {
            continue;
        }
        if i == 7 {
            if !matches!(v, Object::Bool(true)) {
                tz_ok(v, st)?;
                f.tz = v.clone();
            }
            continue;
        }
        let v = as_int(v)?;
        match i {
            0 => f.y = v,
            1 => f.m = v,
            2 => f.d = v,
            3 => f.hh = v,
            4 => f.mm = v,
            5 => f.ss = v,
            _ => f.us = v,
        }
    }
    let ok = valid_date(f.y, f.m, f.d)
        && (0..24).contains(&f.hh)
        && (0..60).contains(&f.mm)
        && (0..60).contains(&f.ss)
        && (0..1_000_000).contains(&f.us);
    if !ok {
        return None;
    }
    Some(Ok(new_dt(st, f)?))
}

/// `datetime.astimezone(tz)` of a naive, fixed-offset or zone value, to
/// an exact `timezone`, a zone (see `stdlib::zoneinfo_native`) or (no
/// `tz`) the local zone.
fn dt_astimezone(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (x, rest) = a.split_first()?;
    let target = match rest {
        [] | [Object::None | Object::Unbound] => None,
        [t] => Some(t),
        _ => return None,
    };
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    if !valid_date(f.y, f.m, f.d) {
        return None;
    }
    let mine = tz_at(&f, st)?;
    let my_off = match mine {
        Tz::Fixed(off) => off,
        Tz::Naive => i128::from(local_tm(local_ts(&f)?)?.1) * 1_000_000,
    };
    // (A zone's offset, `None` here, is settled from the UTC value.)
    let (tz, tz_off) = match target {
        Some(t) => match tz_of(t, st) {
            Some(Tz::Fixed(off)) => (t.clone(), Some(off)),
            Some(Tz::Naive) => return None,
            None if crate::stdlib::zoneinfo_native::is_zone(t) => (t.clone(), None),
            None => return None,
        },
        None => {
            let ts = match mine {
                Tz::Naive => local_ts(&f)?,
                Tz::Fixed(off) => i64::try_from(epoch_us(&f, off).div_euclid(1_000_000)).ok()?,
            };
            let (_, gmtoff, zone) = local_tm(ts)?;
            let name = Object::from_str(String::from_utf8(zone?).ok()?);
            let off = i128::from(gmtoff) * 1_000_000;
            (new_named_timezone(st, off, name)?, Some(off))
        }
    };
    if matches!(mine, Tz::Fixed(_)) && f.tz.is_same(&tz) {
        return Some(Ok(x.clone()));
    }
    // (Two steps, as the Python code takes them, so an intermediate
    // overflow raises there.)
    let utc = dt_shift(f, -my_off)?;
    let g = match tz_off {
        Some(off) => {
            let mut g = dt_shift(utc, off)?;
            g.tz = tz;
            g
        }
        None => zone_from_utc(st, utc, &tz)?,
    };
    Some(Ok(new_dt(st, g)?))
}

/// `_fromtimestamp(t, tz is not None, tz)` of whole seconds `t` and
/// microseconds `us` (rounded and carried as `_fromtimestamp` does) into
/// an exact `datetime`, for no `tzinfo` (local time, its fold found as
/// the Python code finds it), an exact `timezone` (UTC, then
/// `timezone.fromutc`) or a zone (UTC, then what its `fromutc` settles).
/// `None` for anything the Python method must run.
fn dt_from_epoch(st: &State, t: i64, us: i64, tz: &Object) -> Option<Object> {
    // (A zone's offset, `None` here, is settled from the UTC value.)
    let off = match tz_of(tz, st) {
        Some(Tz::Naive) => return dt_from_epoch_local(st, t, us),
        Some(Tz::Fixed(off)) => Some(off),
        None if crate::stdlib::zoneinfo_native::is_zone(tz) => None,
        None => return None,
    };
    let ord = t.div_euclid(86_400) + ymd2ord(1970, 1, 1);
    if !(1..=MAX_ORDINAL).contains(&ord) {
        return None;
    }
    let (y, m, d) = ord2ymd(ord);
    let rest = t.rem_euclid(86_400);
    let f = Dt {
        y,
        m,
        d,
        hh: rest / 3600,
        mm: rest % 3600 / 60,
        ss: rest % 60,
        us,
        tz: Object::None,
        fold: 0,
    };
    let g = match off {
        Some(off) => {
            let mut g = dt_shift(f, off)?;
            g.tz = tz.clone();
            g
        }
        None => zone_from_utc(st, f, tz)?,
    };
    new_dt(st, g)
}

/// [`dt_from_epoch`] for no `tzinfo`: local time.
fn dt_from_epoch_local(st: &State, t: i64, us: i64) -> Option<Object> {
    // As of version 2015f max fold in IANA database is 23 hours
    // (`_fromtimestamp`'s probe a day back).
    const MAX_FOLD_SECONDS: i64 = 24 * 3600;
    // (A date out of range is the Python method's to reject.)
    let local = |u: i64| -> Option<Dt> {
        let ([y, m, d, hh, mm, ss], _, _) = local_tm(u)?;
        if !valid_date(y, m, d) {
            return None;
        }
        Some(Dt {
            y,
            m,
            d,
            hh,
            mm,
            ss,
            us,
            tz: Object::None,
            fold: 0,
        })
    };
    let mut f = local(t)?;
    if !(cfg!(windows) && t < MAX_FOLD_SECONDS) {
        let probe1 = local(t.checked_sub(MAX_FOLD_SECONDS)?)?;
        let trans = dt_us(&f) - dt_us(&probe1) - i128::from(MAX_FOLD_SECONDS) * 1_000_000;
        if trans < 0 {
            let t2 = t.checked_add(i64::try_from(trans.div_euclid(1_000_000)).ok()?)?;
            if dt_us(&local(t2)?) == dt_us(&f) {
                f.fold = 1;
            }
        }
    }
    new_dt(st, f)
}

/// `dt.utcoffset()` (`part` 0), `dt.dst()` (1) and `dt.tzname()` (2):
/// `None` for a naive value, a zone's answer for its local time (checked
/// as the Python methods check it), an exact `timezone`'s offset and its
/// lack of a daylight shift.
fn dt_zone_part(a: &[Object], part: u8) -> Option<Result<Object, RuntimeError>> {
    let [x] = a else { return None };
    let st = state_of(x)?;
    let f = dt_fields(inst(x, KIND_DATETIME)?, st)?;
    if matches!(f.tz, Object::None) {
        return Some(Ok(Object::None));
    }
    if let Some(tz) = inst(&f.tz, KIND_TIMEZONE) {
        if !std::ptr::eq(tz.cls_raw(), st.timezone.as_ptr()) {
            return None;
        }
        return match part {
            0 => {
                let off = tz
                    .slots
                    .try_borrow()
                    .ok()?
                    .get_hinted(TZ_OFFSET, &st.names.offset)?
                    .clone();
                off_us(&off, st)?;
                Some(Ok(off))
            }
            1 => Some(Ok(Object::None)),
            _ => None,
        };
    }
    let info = zone_info(&f, f.fold)?;
    match part {
        0 => {
            let off = info.utcoff()?;
            off_us(&off, st)?;
            Some(Ok(off))
        }
        1 => {
            let off = info.dstoff()?;
            if !matches!(off, Object::None) {
                off_us(&off, st)?;
            }
            Some(Ok(off))
        }
        _ => {
            let name = info.tzname()?;
            matches!(name, Object::None | Object::Str(_)).then_some(Ok(name))
        }
    }
}

fn dt_utcoffset(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    dt_zone_part(a, 0)
}

fn dt_dst(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    dt_zone_part(a, 1)
}

fn dt_tzname(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    dt_zone_part(a, 2)
}

/// A timestamp's whole seconds and microseconds as `_fromtimestamp`
/// splits a `float` (`modf`, the fraction rounded half to even, carried)
/// or takes an `int`; `None` for anything else or out of range.
fn epoch_parts(t: &Object) -> Option<(i64, i64)> {
    match *t {
        Object::Int(i) => Some((i, 0)),
        Object::Bool(b) => Some((i64::from(b), 0)),
        Object::Float(x) => {
            if !x.is_finite() || x.abs() >= 1e15 {
                return None;
            }
            let whole = x.trunc();
            let mut us = ((x - whole) * 1e6).round_ties_even() as i64;
            let mut secs = whole as i64;
            if us >= 1_000_000 {
                secs += 1;
                us -= 1_000_000;
            } else if us < 0 {
                secs -= 1;
                us += 1_000_000;
            }
            Some((secs, us))
        }
        _ => None,
    }
}

/// The system clock now: whole seconds and microseconds (the nanoseconds
/// rounded half to even, as `datetime.now()` in CPython rounds them).
fn clock_now() -> Option<(i64, i64)> {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    let mut secs = i64::try_from(d.as_secs()).ok()?;
    let nanos = i64::from(d.subsec_nanos());
    let (q, r) = (nanos / 1000, nanos % 1000);
    let mut us = q + i64::from(r > 500 || (r == 500 && q % 2 == 1));
    if us == 1_000_000 {
        secs += 1;
        us = 0;
    }
    Some((secs, us))
}

/// `datetime.fromtimestamp(t, tz=None)` of the exact class.
fn dt_fromtimestamp(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (cls, t, tz) = match a {
        [Object::Type(c), t] => (c, t, &Object::None),
        [Object::Type(c), t, tz] => (c, t, tz),
        _ => return None,
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.datetime.as_ptr()) {
        return None;
    }
    let (secs, us) = epoch_parts(t)?;
    Some(Ok(dt_from_epoch(st, secs, us, tz)?))
}

/// `datetime.now(tz=None)` of the exact class.
fn dt_now(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (cls, tz) = match a {
        [Object::Type(c)] => (c, &Object::None),
        [Object::Type(c), tz] => (c, tz),
        _ => return None,
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.datetime.as_ptr()) {
        return None;
    }
    let (secs, us) = clock_now()?;
    Some(Ok(dt_from_epoch(st, secs, us, tz)?))
}

/// `date.today()` of the exact class: `time.localtime()`'s date.
/// `date.fromisoformat` for an ASCII `YYYY-MM-DD` or `YYYYMMDD` naming a
/// real date, on the exact class. Anything else (week dates, a subclass,
/// a bad field) declines to the Python method, which raises its errors.
fn date_fromisoformat(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls), Object::Str(s)] = a else {
        return None;
    };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.date.as_ptr()) {
        return None;
    }
    let b = s.as_bytes();
    let (y, m, d) = match b.len() {
        10 if b[4] == b'-' && b[7] == b'-' => {
            (digits(&b[0..4])?, digits(&b[5..7])?, digits(&b[8..10])?)
        }
        8 => (digits(&b[0..4])?, digits(&b[4..6])?, digits(&b[6..8])?),
        _ => return None,
    };
    if !valid_date(y, m, d) {
        return None;
    }
    Some(Ok(new_date(st, y, m, d)?))
}

fn date_today(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Type(cls)] = a else { return None };
    let st = state_of_cls(cls)?;
    if !std::ptr::eq(Rc::as_ptr(cls), st.date.as_ptr()) {
        return None;
    }
    let (secs, _) = clock_now()?;
    let ([y, m, d, ..], _, _) = local_tm(secs)?;
    if !valid_date(y, m, d) {
        return None;
    }
    Some(Ok(new_date(st, y, m, d)?))
}

/// An exact `timezone` with the offset `us` and the name `name`, as
/// `timezone(offset, name)` builds it (even for a zero offset).
fn new_named_timezone(st: &State, us: i128, name: Object) -> Option<Object> {
    if us.unsigned_abs() >= US_PER_DAY as u128 {
        return None;
    }
    let off = new_td(st, 0, 0, us)?.ok()?;
    let cls = st.timezone.upgrade()?;
    let n = &st.names;
    Some(instance(
        cls,
        vec![entry(&n.offset, off), entry(&n.name, name)],
    ))
}

/// An exact `timezone` with the fixed offset `us` (non-zero, in range)
/// and no name.
fn new_timezone(st: &State, us: i128) -> Option<Object> {
    let off = new_td(st, 0, 0, us)?.ok()?;
    let cls = st.timezone.upgrade()?;
    let n = &st.names;
    Some(instance(
        cls,
        vec![entry(&n.offset, off), entry(&n.name, Object::None)],
    ))
}

/// Whether [`copied`] knows the instances of `cls`.
pub(crate) fn has_kind(cls: &TypeObject) -> bool {
    matches!(
        cls.native_kind.get(),
        KIND_TIMEDELTA | KIND_DATE | KIND_TIME | KIND_DATETIME | KIND_TIMEZONE
    )
}

/// The value `i` made again as `copy` makes it, from what its `__reduce__`
/// gives, the zone of a time as `zone` copies it. `None` for a value of an
/// unusual shape.
pub(crate) fn copied(
    i: &Rc<PyInstance>,
    zone: impl FnOnce(&Object) -> Option<Object>,
) -> Option<Object> {
    let cls = i.cls_raw();
    let st = state_of_cls(cls)?;
    let kind = cls.native_kind.get();
    if !verified(st, cls, kind) {
        return None;
    }
    match kind {
        KIND_TIMEDELTA => {
            let (d, s, us) = td_fields(i, st)?;
            new_td(st, d.into(), s.into(), us.into())?.ok()
        }
        KIND_DATE => {
            let (y, m, d) = date_fields(i, st)?;
            valid_date(y, m, d).then(|| new_date(st, y, m, d)).flatten()
        }
        KIND_DATETIME => {
            let mut f = dt_fields(i, st)?;
            f.tz = zone(&f.tz)?;
            tz_ok(&f.tz, st)?;
            valid_date(f.y, f.m, f.d).then(|| new_dt(st, f)).flatten()
        }
        KIND_TIME => {
            let mut f = time_fields(i, st)?;
            f.tz = zone(&f.tz)?;
            tz_ok(&f.tz, st)?;
            new_time(st, f)
        }
        KIND_TIMEZONE => {
            // (`timezone(timedelta(0))` is `timezone.utc`.)
            if std::ptr::eq(Rc::as_ptr(i), st.utc.as_ptr()) {
                return Some(Object::Instance(i.clone()));
            }
            let n = &st.names;
            let (off, name) = with_slots(i, |s| {
                Some((
                    s.get_hinted(TZ_OFFSET, &n.offset)?.clone(),
                    s.get_hinted(TZ_OFFSET + 1, &n.name)?.clone(),
                ))
            })?;
            let us = off_us(&off, st)?;
            match name {
                Object::None if us != 0 => new_timezone(st, us),
                Object::Str(_) => new_named_timezone(st, us, name),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether a dying natively served instance may simply be dropped: it is
/// never tracked and has no finalizer; what it references (ints, `None`,
/// strings, natively served `timedelta`s and `timezone`s) cannot start a
/// finalization either. A `datetime`/`time` holding any other `tzinfo`
/// keeps the careful path, which frees that object promptly.
pub(crate) fn plain_drop_ok(i: &PyInstance) -> bool {
    match i.cls_raw().native_kind.get() {
        kind @ (KIND_DATETIME | KIND_TIME) => with_slots(i, |s| {
            if let Some(p) = s.as_packed() {
                let tz = p.tz_ptr();
                // SAFETY: `tz` is owned by the packed value being read.
                return Some(
                    tz.is_null() || unsafe { &*tz }.cls_raw().native_kind.get() == KIND_TIMEZONE,
                );
            }
            let idx = if kind == KIND_DATETIME { DT_TZINFO } else { 4 };
            Some(match s.get_hinted(idx, "_tzinfo") {
                Some(Object::None) => true,
                Some(o @ Object::Instance(_)) => kind_of(o) == KIND_TIMEZONE,
                _ => false,
            })
        })
        .unwrap_or(false),
        KIND_TIMEDELTA | KIND_DATE | KIND_TIMEZONE => true,
        KIND_DECIMAL => super::decimal_native::plain_drop_ok(i),
        _ => false,
    }
}

// ---------------------------------------------------------------------
// The dispatch loop's shortcuts.

/// `a OP b` for a natively served left operand, or `None` (full path).
pub(crate) fn leaf_binop(
    op: weavepy_compiler::BinOpKind,
    a: &Object,
    b: &Object,
) -> Option<Result<Object, RuntimeError>> {
    use weavepy_compiler::BinOpKind as B;
    let Object::Instance(i) = a else {
        return leaf_rbinop(op, a, b);
    };
    let cls = i.cls_raw();
    let kind = cls.native_kind.get();
    if kind == 0 {
        return None;
    }
    if kind == KIND_DECIMAL {
        return super::decimal_native::leaf_binop(op, a, b);
    }
    let st = state_of_cls(cls)?;
    if !verified(st, cls, kind) {
        return None;
    }
    // The right operand's reflected method wins first only when its type
    // is a proper subclass of the left's; every natively served pair has
    // exact types, so that never applies.
    let mut other = 0;
    if let Object::Instance(j) = b {
        other = j.cls_raw().native_kind.get();
        if other == 0 || !verified(st, j.cls_raw(), other) {
            return None;
        }
    }
    // SAFETY: a shallow copy the fast halves only read; never dropped.
    let args = std::mem::ManuallyDrop::new(unsafe { [std::ptr::read(a), std::ptr::read(b)] });
    // `delta + day`: the day's reflected method, which adds as `day +
    // delta` does.
    if let (KIND_TIMEDELTA, B::Add, KIND_DATE | KIND_DATETIME) = (kind, op, other) {
        // SAFETY: as above.
        let args = std::mem::ManuallyDrop::new(unsafe { [std::ptr::read(b), std::ptr::read(a)] });
        return if other == KIND_DATE {
            date_add(&args[..])
        } else {
            dt_add(&args[..])
        };
    }
    match (kind, op) {
        (KIND_TIMEDELTA, B::Add) => td_add(&args[..]),
        (KIND_TIMEDELTA, B::Sub) => td_sub(&args[..]),
        (KIND_TIMEDELTA, B::Mult) => td_mul(&args[..]).or_else(|| td_scale(&args[..], true)),
        (KIND_TIMEDELTA, B::Div) if other == 0 => td_scale(&args[..], false),
        (KIND_TIMEDELTA, B::Div | B::FloorDiv | B::Mod) => td_divide(&args[..], op),
        (KIND_DATE, B::Add) => date_add(&args[..]),
        (KIND_DATE, B::Sub) => date_sub(&args[..]),
        (KIND_DATETIME, B::Add) => dt_add(&args[..]),
        (KIND_DATETIME, B::Sub) => dt_sub(&args[..]),
        _ => None,
    }
}

/// `a OP b` for a plain number left of a natively served value: the
/// value's reflected method (`2 * delta`, `1 - Decimal(x)`), the number's
/// own answering `NotImplemented`. `None` for anything else.
fn leaf_rbinop(
    op: weavepy_compiler::BinOpKind,
    a: &Object,
    b: &Object,
) -> Option<Result<Object, RuntimeError>> {
    let Object::Instance(j) = b else { return None };
    let cls = j.cls_raw();
    match cls.native_kind.get() {
        KIND_DECIMAL => super::decimal_native::leaf_rbinop(op, a, b),
        KIND_TIMEDELTA
            if op == weavepy_compiler::BinOpKind::Mult
                && matches!(a, Object::Int(_) | Object::Bool(_) | Object::Float(_))
                && verified(state_of_cls(cls)?, cls, KIND_TIMEDELTA) =>
        {
            // SAFETY: a shallow copy the halves only read; never dropped.
            let args =
                std::mem::ManuallyDrop::new(unsafe { [std::ptr::read(b), std::ptr::read(a)] });
            td_mul(&args[..]).or_else(|| td_scale(&args[..], true))
        }
        _ => None,
    }
}

/// The kind of an instance of `cls`, a natively served `timedelta`,
/// `date`, `time` or `datetime` class whose `==` and `!=` are the original
/// ones: they answer their own kind only. `None` for any other class.
pub(crate) fn plain_eq_kind(cls: &TypeObject) -> Option<u8> {
    let kind = cls.native_kind.get();
    if !matches!(kind, KIND_TIMEDELTA | KIND_DATE | KIND_TIME | KIND_DATETIME) {
        return None;
    }
    verified(state_of_cls(cls)?, cls, kind).then_some(kind)
}

/// `a OP b` comparison for natively served operands, or `None`.
pub(crate) fn leaf_compare(
    op: weavepy_compiler::CompareKind,
    a: &Object,
    b: &Object,
) -> Option<Result<Object, RuntimeError>> {
    use weavepy_compiler::CompareKind as C;
    let Object::Instance(i) = a else {
        // (A number left of a `Decimal`, whose own comparison knows
        // nothing of it: the `Decimal`'s, mirrored.)
        let mirrored = match op {
            C::Eq | C::NotEq => op,
            C::Lt => C::Gt,
            C::LtE => C::GtE,
            C::Gt => C::Lt,
            C::GtE => C::LtE,
        };
        return match b {
            Object::Instance(j)
                if j.cls_raw().native_kind.get() == KIND_DECIMAL
                    && matches!(
                        a,
                        Object::Int(_) | Object::Bool(_) | Object::Long(_) | Object::Float(_)
                    ) =>
            {
                super::decimal_native::leaf_compare(mirrored, b, a)
            }
            _ => None,
        };
    };
    let ci = i.cls_raw();
    let kind = ci.native_kind.get();
    // (A `Decimal` compares with numbers too.)
    if kind == KIND_DECIMAL {
        return super::decimal_native::leaf_compare(op, a, b);
    }
    let Object::Instance(j) = b else {
        return None;
    };
    let cj = j.cls_raw();
    if kind == 0 || cj.native_kind.get() != kind {
        return None;
    }
    let st = state_of_cls(ci)?;
    if !verified(st, ci, kind) || !verified(st, cj, kind) {
        return None;
    }
    // SAFETY: a shallow copy the fast halves only read; never dropped.
    let args = std::mem::ManuallyDrop::new(unsafe { [std::ptr::read(a), std::ptr::read(b)] });
    let r = match kind {
        KIND_TIMEDELTA => td_cmp(&args[..]).map(|o| (o, true)),
        KIND_DATE => date_cmp(&args[..]).map(|o| (o, true)),
        KIND_TIME => time_cmp(&args[..]).map(|o| (o, true)),
        KIND_DATETIME => dt_cmp_raw(&args[..], matches!(op, C::Eq | C::NotEq)),
        // (Two `timezone`s are equal by their offsets, and don't order.)
        KIND_TIMEZONE if matches!(op, C::Eq | C::NotEq) => {
            let same = tz_offset_fields(a, st)? == tz_offset_fields(b, st)?;
            Some((
                if same {
                    std::cmp::Ordering::Equal
                } else {
                    std::cmp::Ordering::Less
                },
                true,
            ))
        }
        _ => None,
    }?;
    let (o, comparable) = r;
    Some(Ok(Object::Bool(match op {
        C::Eq => comparable && o.is_eq(),
        C::NotEq => !(comparable && o.is_eq()),
        _ if !comparable => return None,
        C::Lt => o.is_lt(),
        C::LtE => o.is_le(),
        C::Gt => o.is_gt(),
        C::GtE => o.is_ge(),
    })))
}

/// The function under the native class method `name` of the exact class
/// `cls` while the class still has it (`datetime.fromisoformat`,
/// `datetime.now`, `date.today`, …), for the dispatch loop to bind to
/// `cls` without the descriptor protocol.
pub(crate) fn type_classmethod(cls: &TypeObject, name: &SharedStr) -> Option<Object> {
    let kind = cls.native_kind.get();
    if kind != KIND_DATETIME && kind != KIND_DATE {
        return None;
    }
    let st = state_of_cls(cls)?;
    let exact = if kind == KIND_DATETIME {
        st.datetime.as_ptr()
    } else {
        st.date.as_ptr()
    };
    if !std::ptr::eq(cls, exact) || !verified(st, cls, kind) {
        return None;
    }
    st.classmethods
        .get()?
        .iter()
        .find(|(k, n, _, _)| *k == kind && SharedStr::ptr_eq(name, n))
        .map(|(_, _, f, _)| f.clone())
}

/// The fast half of `function` bound to `receiver` when that is a native
/// class method of its exact class (see [`type_classmethod`]); the
/// caller passes the receiver first.
pub(crate) fn bound_fast(function: &Object, receiver: &Object) -> Option<Fast> {
    let (Object::Builtin(f), Object::Type(cls)) = (function, receiver) else {
        return None;
    };
    let kind = cls.native_kind.get();
    if kind != KIND_DATETIME && kind != KIND_DATE {
        return None;
    }
    state_of_cls(cls)?
        .classmethods
        .get()?
        .iter()
        .find(|(_, _, g, _)| matches!(g, Object::Builtin(g) if Rc::ptr_eq(f, g)))
        .map(|&(.., fast)| fast)
}

/// A public field (`dt.hour`, `d.year`, …) of a natively served instance
/// whose class still has its original property.
pub(crate) fn leaf_field(i: &PyInstance, name: &SharedStr) -> Option<Object> {
    let cls = i.cls_raw();
    let kind = cls.native_kind.get();
    if !matches!(kind, KIND_TIMEDELTA | KIND_DATE | KIND_TIME | KIND_DATETIME) {
        return None;
    }
    let st = state_of_cls(cls)?;
    if !verified(st, cls, kind) {
        return None;
    }
    let n = &st.names;
    // (A field by its public name or by its slot's own: `_pydatetime`'s
    // methods read `self._year`, and a packed value has no slot to read.)
    let is = |public: &SharedStr, private: &SharedStr| {
        SharedStr::ptr_eq(name, public) || SharedStr::ptr_eq(name, private)
    };
    if kind == KIND_TIME {
        let (idx, slot) = if is(&n.f_hour, &n.hour) {
            (T_HOUR, &n.hour)
        } else if is(&n.f_minute, &n.minute) {
            (T_MINUTE, &n.minute)
        } else if is(&n.f_second, &n.second) {
            (T_SECOND, &n.second)
        } else if is(&n.f_microsecond, &n.microsecond) {
            (T_US, &n.microsecond)
        } else if is(&n.f_tzinfo, &n.tzinfo) {
            (T_TZINFO, &n.tzinfo)
        } else if is(&n.f_fold, &n.fold) {
            (T_FOLD, &n.fold)
        } else {
            return None;
        };
        return with_slots(i, |s| match s.as_packed() {
            Some(_) => None,
            None => Some(s.get_hinted(idx, slot)?.clone()),
        });
    }
    if kind == KIND_TIMEDELTA {
        let ix = if is(&n.f_days, &n.days) {
            0
        } else if is(&n.f_seconds, &n.seconds) {
            1
        } else if is(&n.f_microseconds, &n.microseconds) {
            2
        } else {
            return None;
        };
        let private = [&n.days, &n.seconds, &n.microseconds]
            .iter()
            .any(|p| SharedStr::ptr_eq(name, p));
        // The public slots themselves (a Python-built value's are written
        // apart from the private ones).
        return with_slots(i, |s| match s.as_packed() {
            Some(p) if p.kind() == KIND_TIMEDELTA => {
                let (d, s, us) = p.td();
                Some(Object::Int([d, s, us][ix]))
            }
            Some(_) => None,
            None if private => Some(s.get_hinted(ix, name)?.clone()),
            None => Some(s.get_hinted(4 + ix, name)?.clone()),
        });
    }
    let (idx, slot) = if is(&n.f_year, &n.year) {
        (D_YEAR, &n.year)
    } else if is(&n.f_month, &n.month) {
        (D_MONTH, &n.month)
    } else if is(&n.f_day, &n.day) {
        (D_DAY, &n.day)
    } else if kind != KIND_DATETIME {
        return None;
    } else if is(&n.f_hour, &n.hour) {
        (DT_HOUR, &n.hour)
    } else if is(&n.f_minute, &n.minute) {
        (DT_MINUTE, &n.minute)
    } else if is(&n.f_second, &n.second) {
        (DT_SECOND, &n.second)
    } else if is(&n.f_microsecond, &n.microsecond) {
        (DT_US, &n.microsecond)
    } else if is(&n.f_tzinfo, &n.tzinfo) {
        (DT_TZINFO, &n.tzinfo)
    } else if is(&n.f_fold, &n.fold) {
        (DT_FOLD, &n.fold)
    } else {
        return None;
    };
    with_slots(i, |s| {
        if let Some(p) = s.as_packed() {
            let w = p.word;
            return Some(match idx {
                D_YEAR => Object::Int(bits(w, W_YEAR, 14)),
                D_MONTH => Object::Int(bits(w, W_MONTH, 4)),
                D_DAY => Object::Int(bits(w, W_DAY, 5)),
                DT_HOUR => Object::Int(bits(w, W_HH, 5)),
                DT_MINUTE => Object::Int(bits(w, W_MM, 6)),
                DT_SECOND => Object::Int(bits(w, W_SS, 6)),
                DT_US => Object::Int(bits(w, W_US, 20)),
                DT_FOLD => Object::Int(bits(w, W_FOLD, 1)),
                _ => p.tz(),
            });
        }
        Some(s.get_hinted(idx, slot)?.clone())
    })
}

// ---------------------------------------------------------------------
// Installation.

fn with_interp<R>(
    f: impl FnOnce(&mut crate::Interpreter) -> Result<R, RuntimeError>,
) -> Result<R, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("datetime: no active interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    f(unsafe { &mut *ptr })
}

/// One native method: its name, the class kind it lives on, and the
/// pure fast half.
/// A keyword call of a native method whose fast half takes its optional
/// parameters by position, `None` standing for an omitted one (`Unbound`
/// where the method tells an omitted one from `None`): `fast` on the
/// positional argument list (receiver first), built on the stack, or
/// `None` for the replaced Python method (unknown or repeated names,
/// other methods, or a fast half that declines).
fn kw_positional(
    key: (u8, &'static str),
    a: &[Object],
    kw: &[(String, Object)],
    fast: Fast,
) -> Option<Result<Object, RuntimeError>> {
    let params: &[&str] = match key {
        (KIND_DATE, "replace") => &["year", "month", "day"],
        (KIND_DATETIME, "replace") => &[
            "year",
            "month",
            "day",
            "hour",
            "minute",
            "second",
            "microsecond",
            "tzinfo",
        ],
        (KIND_DATETIME, "astimezone" | "now") => &["tz"],
        (KIND_DATETIME, "fromtimestamp") => &["timestamp", "tz"],
        (KIND_DATETIME, "isoformat") => &["sep", "timespec"],
        (KIND_TIME, "isoformat") => &["timespec"],
        _ => return None,
    };
    let (recv, pos) = a.split_first()?;
    let n = params.len() + 1;
    if pos.len() > params.len() || n > 9 {
        return None;
    }
    let mut out: [Object; 9] = std::array::from_fn(|_| Object::Unbound);
    out[0] = recv.clone();
    for (o, v) in out[1..].iter_mut().zip(pos) {
        *o = v.clone();
    }
    for (name, v) in kw {
        let ix = params.iter().position(|p| p == name)? + 1;
        if !matches!(out[ix], Object::Unbound) {
            return None;
        }
        out[ix] = v.clone();
    }
    // (A datetime's `replace` tells an omitted `tzinfo` from `None`, and
    // `isoformat` an omitted `sep` or `timespec` from a given `None`.)
    if !matches!(
        key,
        (KIND_DATETIME, "replace" | "isoformat") | (KIND_TIME, "isoformat")
    ) {
        for o in &mut out[..n] {
            if matches!(o, Object::Unbound) {
                *o = Object::None;
            }
        }
    }
    fast(&out[..n])
}

/// The parameters of a native method whose fast half takes keyword calls
/// with an omitted parameter `Unbound` (see `leaf_builtins::register_fast_kw`;
/// `?` marks an optional one). `fold`, keyword-only, isn't listed: a call
/// naming it takes the replaced Python method.
fn kw_names(key: (u8, &'static str)) -> Option<crate::leaf_builtins::KwNames> {
    Some(match key {
        (KIND_DATETIME, "isoformat") => &["?sep", "?timespec"],
        (KIND_TIME, "isoformat") => &["?timespec"],
        (KIND_DATE, "replace") => &["?year", "?month", "?day"],
        (KIND_DATETIME, "replace") => &[
            "?year",
            "?month",
            "?day",
            "?hour",
            "?minute",
            "?second",
            "?microsecond",
            "?tzinfo",
        ],
        (KIND_DATETIME, "astimezone") => &["?tz"],
        _ => return None,
    })
}

struct Spec {
    kind: u8,
    name: &'static str,
    fast: Fast,
    /// Stored as a `classmethod` (the fast half then gets the class).
    classmethod: bool,
}

const SPECS: &[Spec] = &[
    Spec {
        kind: KIND_DATE,
        name: "__repr__",
        fast: date_repr,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__repr__",
        fast: dt_repr,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__str__",
        fast: td_str,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__repr__",
        fast: td_repr,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEZONE,
        name: "__eq__",
        fast: tz_eq,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEZONE,
        name: "__hash__",
        fast: tz_hash,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__hash__",
        fast: time_hash,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__eq__",
        fast: time_eq,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__lt__",
        fast: time_lt,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__le__",
        fast: time_le,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__gt__",
        fast: time_gt,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__ge__",
        fast: time_ge,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "isoformat",
        fast: time_isoformat_spec,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "__str__",
        fast: time_isoformat,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIME,
        name: "strftime",
        fast: time_strftime,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "time",
        fast: dt_time,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "timetz",
        fast: dt_timetz,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "combine",
        fast: dt_combine,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATE,
        name: "fromordinal",
        fast: date_fromordinal,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATE,
        name: "__str__",
        fast: date_isoformat,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__str__",
        fast: dt_str,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__add__",
        fast: td_add,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__radd__",
        fast: td_add,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__sub__",
        fast: td_sub,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__neg__",
        fast: td_neg,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "total_seconds",
        fast: td_total_seconds,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__mul__",
        fast: td_mul,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__rmul__",
        fast: td_mul,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__bool__",
        fast: td_bool,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__hash__",
        fast: td_hash,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__hash__",
        fast: date_hash,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__hash__",
        fast: dt_hash,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "utcoffset",
        fast: dt_utcoffset,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "dst",
        fast: dt_dst,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "tzname",
        fast: dt_tzname,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__eq__",
        fast: td_eq,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__lt__",
        fast: td_lt,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__le__",
        fast: td_le,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__gt__",
        fast: td_gt,
        classmethod: false,
    },
    Spec {
        kind: KIND_TIMEDELTA,
        name: "__ge__",
        fast: td_ge,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "toordinal",
        fast: date_toordinal,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "weekday",
        fast: date_weekday,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "isoweekday",
        fast: date_isoweekday,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "isocalendar",
        fast: date_isocalendar,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__add__",
        fast: date_add,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__radd__",
        fast: date_add,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__sub__",
        fast: date_sub,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__eq__",
        fast: date_eq,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__lt__",
        fast: date_lt,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__le__",
        fast: date_le,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__gt__",
        fast: date_gt,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "__ge__",
        fast: date_ge,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "isoformat",
        fast: date_isoformat,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "strftime",
        fast: date_strftime,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATE,
        name: "replace",
        fast: date_replace,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__add__",
        fast: dt_add,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__radd__",
        fast: dt_add,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__sub__",
        fast: dt_sub,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__eq__",
        fast: dt_eq,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__lt__",
        fast: dt_lt,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__le__",
        fast: dt_le,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__gt__",
        fast: dt_gt,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "__ge__",
        fast: dt_ge,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "isoformat",
        fast: dt_isoformat,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "strftime",
        fast: dt_strftime,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "date",
        fast: dt_date,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "replace",
        fast: dt_replace,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "timestamp",
        fast: dt_timestamp,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "astimezone",
        fast: dt_astimezone,
        classmethod: false,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "fromisoformat",
        fast: dt_fromisoformat,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "strptime",
        fast: dt_strptime,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATE,
        name: "strptime",
        fast: date_strptime,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "fromtimestamp",
        fast: dt_fromtimestamp,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATETIME,
        name: "now",
        fast: dt_now,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATE,
        name: "today",
        fast: date_today,
        classmethod: true,
    },
    Spec {
        kind: KIND_DATE,
        name: "fromisoformat",
        fast: date_fromisoformat,
        classmethod: true,
    },
];

/// `install(timedelta, date, time, datetime, timezone)`: put the native
/// methods on the exact classes (see the module docs). Idempotent per
/// class set; returns `None`.
pub(crate) fn install(args: &[Object]) -> Result<Object, RuntimeError> {
    // (The sixth, `IsoCalendarDate`, optional.)
    let (
        [Object::Type(td), Object::Type(date), Object::Type(time), Object::Type(dt), Object::Type(tz)],
        rest,
    ) = args.split_at(args.len().min(5))
    else {
        return Err(type_error("install() expects the five datetime classes"));
    };
    let iso_calendar_date = match rest {
        [Object::Type(c)] => Rc::downgrade(c),
        _ => Weak::new(),
    };
    if dt.native_ext.get().is_some() {
        return Ok(Object::None);
    }
    let classes: [(u8, &Rc<TypeObject>); 5] = [
        (KIND_TIMEDELTA, td),
        (KIND_DATE, date),
        (KIND_TIME, time),
        (KIND_DATETIME, dt),
        (KIND_TIMEZONE, tz),
    ];
    let utc = match tz.dict.borrow().get(&crate::object::StrKey("utc")) {
        Some(Object::Instance(i)) => Rc::downgrade(i),
        _ => return Err(type_error("install(): timezone.utc missing")),
    };
    // The replaced Python implementations, read from each class's own
    // dict before anything changes.
    let mut orig = HashMap::new();
    for spec in SPECS {
        let cls = classes
            .iter()
            .find(|(k, _)| *k == spec.kind)
            .map(|(_, c)| *c)
            .expect("spec kinds are the five classes");
        // The class's own definition, else the inherited one (the native
        // then overrides it on this class only).
        let own = cls
            .dict
            .borrow()
            .get(&crate::object::StrKey(spec.name))
            .cloned();
        let Some(v) = own.or_else(|| cls.lookup(spec.name)) else {
            return Err(type_error(format!(
                "install(): {} has no {}",
                cls.name, spec.name
            )));
        };
        let v = match (&v, spec.classmethod) {
            (Object::ClassMethod(w), true) => w.func(),
            (_, true) => return Err(type_error("install(): expected a classmethod")),
            _ => v,
        };
        orig.insert((spec.kind, spec.name), v);
    }
    let names = Names::new();
    let [td_layout, date_layout, dt_layout, _] = layouts().clone();
    let time_layout = time.own_slot_layout().cloned().filter(|layout| {
        layout.len() == TIME_SLOTS.len()
            && layout
                .iter()
                .zip(TIME_SLOTS)
                .all(|(k, n)| matches!(&k.0, Object::Str(s) if s.as_ref() == n))
    });
    let dt_own = dt.own_slot_layout().cloned().and_then(|layout| {
        let at = |name: &str| {
            layout
                .iter()
                .position(|k| matches!(&k.0, Object::Str(s) if s.as_ref() == name))
                .and_then(|i| u8::try_from(i).ok())
        };
        let at = [
            at("_year")?,
            at("_month")?,
            at("_day")?,
            at("_hour")?,
            at("_minute")?,
            at("_second")?,
            at("_microsecond")?,
            at("_tzinfo")?,
            at("_fold")?,
        ];
        Some((layout, at))
    });
    // (`timezone`'s base.)
    let tzinfo = match tz.mro.borrow().get(1) {
        Some(t) => Rc::downgrade(t),
        None => return Err(type_error("install(): timezone has no base")),
    };
    let state = Rc::new(State {
        timedelta: Rc::downgrade(td),
        date: Rc::downgrade(date),
        time: Rc::downgrade(time),
        datetime: Rc::downgrade(dt),
        timezone: Rc::downgrade(tz),
        tzinfo,
        utc,
        iso_calendar_date,
        names,
        td_layout,
        date_layout,
        dt_layout,
        time_layout,
        dt_own,
        orig,
        sealed: Default::default(),
        expect: std::sync::OnceLock::new(),
        pool: Pool::default(),
        classmethods: std::sync::OnceLock::new(),
    });
    // Each class carries the state (a class in `native_ext` resolves to
    // it from any of its instances).
    for (kind, cls) in &classes {
        let _ = cls
            .native_ext
            .set(crate::rc_unsize!(state.clone() => dyn std::any::Any + Send + Sync));
        cls.native_kind.set(*kind);
    }
    let mut classmethods = Vec::new();
    for spec in SPECS {
        let cls = classes
            .iter()
            .find(|(k, _)| *k == spec.kind)
            .map(|(_, c)| *c)
            .expect("spec kinds are the five classes");
        let fast = spec.fast;
        let key = (spec.kind, spec.name);
        let st = state.clone();
        let st_kw = state.clone();
        let b = Rc::new(BuiltinFn {
            name: spec.name,
            binds_instance: !spec.classmethod,
            call: Box::new(move |a: &[Object]| match fast(a) {
                Some(r) => r,
                None => {
                    let f = st.orig.get(&key).cloned().unwrap_or(Object::None);
                    with_interp(|i| i.call_object(f, a, &[]))
                }
            }),
            call_kw: Some(Box::new(move |a: &[Object], kw: &[(String, Object)]| {
                if kw.is_empty() {
                    if let Some(r) = fast(a) {
                        return r;
                    }
                } else if let Some(r) = kw_positional(key, a, kw, fast) {
                    return r;
                }
                let f = st_kw.orig.get(&key).cloned().unwrap_or(Object::None);
                with_interp(|i| i.call_object(f, a, kw))
            })),
        });
        crate::leaf_builtins::register_fast(&b, fast);
        // (Its keyword calls bind in place, an omitted parameter
        // `Unbound`: see `Interpreter::core_native_kw_call`.)
        if let Some(names) = kw_names(key) {
            crate::leaf_builtins::register_fast_kw(&b, names, fast);
        }
        let value = if spec.classmethod {
            classmethods.push((
                spec.kind,
                interned(spec.name),
                Object::Builtin(b.clone()),
                fast,
            ));
            Object::ClassMethod(crate::object::MethodWrapper::new(Object::Builtin(b)))
        } else {
            Object::Builtin(b)
        };
        cls.dict
            .borrow_mut()
            .insert(DictKey(Object::Str(interned(spec.name))), value);
    }
    let _ = state.classmethods.set(classmethods);
    for (_, cls) in &classes {
        cls.bump_attr_version();
    }
    // What each shortcut name resolves to now (see `verified`).
    let expect: Vec<(u8, &'static str, Object)> = SHORTCUT_NAMES
        .iter()
        .filter_map(|(kind, name)| {
            let cls = classes.iter().find(|(k, _)| k == kind)?.1;
            Some((*kind, *name, cls.lookup(name)?))
        })
        .collect();
    let _ = state.expect.set(expect);
    for (_, cls) in &classes {
        let names: Vec<Object> = cls
            .dict
            .borrow()
            .iter()
            .filter_map(|(_, v)| match v {
                Object::Instance(i) if i.cls_raw().native_kind.get() != 0 => {
                    Some(Object::Instance(i.clone()))
                }
                _ => None,
            })
            .collect();
        for v in names {
            crate::gc_trace::untrack(&v);
            if let Object::Instance(i) = &v {
                let off = i
                    .slots
                    .try_borrow()
                    .ok()
                    .and_then(|s| s.get_hinted(TZ_OFFSET, "_offset").cloned());
                if let Some(off @ Object::Instance(_)) = off {
                    crate::gc_trace::untrack(&off);
                }
            }
        }
    }
    Ok(Object::None)
}
