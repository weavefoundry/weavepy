//! `_weave_zoneinfo`: native zone lookups over `zoneinfo`'s Python data.
//!
//! WeavePy runs `zoneinfo.ZoneInfo` as Python code (CPython has the
//! `_zoneinfo` C accelerator), so every offset an aware `datetime` asks
//! its zone for was thousands of interpreted instructions: the local
//! timestamp, a bisection of the transition list and, past the last
//! transition, the POSIX rule's two transition days for the year.
//!
//! [`install`] (called at the end of the `zoneinfo` module body) records
//! the module's classes and the methods the lookups go through. The
//! `datetime` natives then ask [`local_info`] and [`utc_info`] for what
//! `ZoneInfo._find_trans` and `ZoneInfo.fromutc` compute, with no Python
//! code run. The zone's data stays where the Python code keeps it and is
//! read from there on every lookup, so both always agree. The zone's own
//! `utcoffset`, `dst`, `tzname` and `fromutc` get native bodies over the
//! same lookups, for an exact `datetime` argument; they call the Python
//! methods they replaced for anything else.
//!
//! A lookup serves an instance only while its class resolves the zone
//! methods to the functions [`install`] found on the base class (a
//! subclass that overrides `utcoffset` isn't served), the helper classes
//! are as they were, and the instance's dictionary holds only the
//! attributes the module itself sets (so none shadows a method). Anything
//! else, and any value of an unexpected type, declines: the caller runs
//! the Python code.

use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use crate::error::{type_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule, StrKey};
use crate::shared_value::SharedStr;
use crate::sync::{Rc, RefCell, Weak};
use crate::types::{PyInstance, TypeObject};

/// `datetime(1970, 1, 1).toordinal()`.
const EPOCH_ORDINAL: i64 = 719_163;

/// The methods a lookup stands in for, which a served class must resolve
/// to the base class's own.
const METHODS: [&str; 6] = [
    "utcoffset",
    "dst",
    "tzname",
    "fromutc",
    "_find_trans",
    "_get_local_timestamp",
];

/// The attributes the module sets on a zone; the first five are the ones
/// the lookups read.
const FIELDS: [&str; 11] = [
    "_trans_utc",
    "_trans_local",
    "_ttinfos",
    "_tti_before",
    "_tz_after",
    "_key",
    "_file_path",
    "_file_repr",
    "_from_cache",
    "_fixed_offset",
    "__reduce__",
];
const F_TRANS_UTC: usize = 0;
const F_TRANS_LOCAL: usize = 1;
const F_TTINFOS: usize = 2;
const F_TTI_BEFORE: usize = 3;
const F_TZ_AFTER: usize = 4;

// The helper classes, in `State::aux` order.
const TTINFO: usize = 0;
const TZSTR: usize = 1;
const DAY_OFFSET: usize = 2;
const CALENDAR_OFFSET: usize = 3;

/// One `zoneinfo` module's classes and the functions its lookups run.
struct State {
    /// `_ZoneInfoBase`.
    base: Weak<TypeObject>,
    /// `_ttinfo`, `_TZStr`, `_DayOffset` and `_CalendarOffset`, with the
    /// class versions [`install`] saw (a later edit turns the lookups
    /// off).
    aux: [Weak<TypeObject>; 4],
    aux_ver: [u64; 4],
    /// [`METHODS`] as the base class holds them once [`install`] is done
    /// (the natives, and the two Python helpers).
    methods: Vec<Object>,
    /// `_TZStr._get_trans_info` and `_TZStr._get_trans_info_fromutc`.
    rule_fns: [Object; 2],
    fields: Vec<SharedStr>,
    /// Which of [`FIELDS`] each of a zone class's shared attribute names
    /// is (see [`KeyMap`]).
    keymap: KeyMap,
    /// The versions of the zone classes last verified (see
    /// [`State::serves`]).
    verified: [AtomicU64; 4],
    next: AtomicU64,
}

/// Which of [`FIELDS`] each shared attribute name of a zone class is
/// (see `crate::inst_dict`), for instances whose values are laid out over
/// them: names never move, so the map stays valid as the table grows.
#[derive(Default)]
struct KeyMap {
    /// The `SharedKeys` described (0 = none yet).
    keys: AtomicUsize,
    /// How many of its names are described.
    len: AtomicUsize,
    /// Four bits per name: the field index plus one (0 = not a field).
    map: AtomicU64,
}

impl KeyMap {
    #[inline]
    fn field_at(&self, pos: usize) -> usize {
        ((self.map.load(Ordering::Relaxed) >> (pos * 4)) & 15) as usize
    }

    #[cold]
    #[inline(never)]
    fn refresh(&self, keys: &crate::inst_dict::SharedKeys, fields: &[SharedStr]) {
        let n = keys.len().min(16);
        let mut m = 0u64;
        for pos in 0..n {
            if let Some(DictKey(Object::Str(s))) = keys.get(pos) {
                let j = fields
                    .iter()
                    .position(|f| SharedStr::ptr_eq(s, f) || **f == **s);
                if let Some(j) = j {
                    m |= (j as u64 + 1) << (pos * 4);
                }
            }
        }
        self.keys.store(0, Ordering::Relaxed);
        self.map.store(m, Ordering::Relaxed);
        self.len.store(n, Ordering::Relaxed);
        self.keys
            .store(std::ptr::from_ref(keys) as usize, Ordering::Relaxed);
    }
}

/// Every installed module's state (a fresh import of `zoneinfo` installs
/// its own), and the one that last served a lookup.
static STATES: std::sync::RwLock<Vec<&'static State>> = std::sync::RwLock::new(Vec::new());
static LAST: AtomicPtr<State> = AtomicPtr::new(std::ptr::null_mut());

fn interned(s: &str) -> SharedStr {
    match crate::stdlib::sys::intern_name(s) {
        Object::Str(s) => s,
        _ => SharedStr::from(s),
    }
}

#[inline]
fn class_of(i: &PyInstance) -> &TypeObject {
    i.cls_raw()
}

impl State {
    /// Whether `cls` (at version `ver`) was verified since it last
    /// changed.
    #[inline]
    fn knows(&self, ver: u64) -> bool {
        self.verified
            .iter()
            .any(|v| v.load(Ordering::Relaxed) == ver)
    }

    /// Whether this module's lookups serve instances of `cls`: a subclass
    /// of its base class that resolves every zone method to the base's
    /// own, while the helper classes are unchanged.
    #[cold]
    #[inline(never)]
    fn serves(&self, cls: &TypeObject, ver: u64) -> bool {
        let Some(base) = self.base.upgrade() else {
            return false;
        };
        let in_mro = cls
            .mro
            .try_borrow()
            .is_ok_and(|mro| mro.iter().any(|t| Rc::ptr_eq(t, &base)));
        let ok = in_mro
            && self
                .aux
                .iter()
                .zip(self.aux_ver)
                .all(|(c, v)| c.upgrade().is_some_and(|c| c.attr_version.peek() == v))
            && METHODS
                .iter()
                .zip(&self.methods)
                .all(|(name, want)| cls.lookup(name).is_some_and(|got| got.is_same(want)));
        if ok {
            let at = self.next.fetch_add(1, Ordering::Relaxed) as usize % self.verified.len();
            self.verified[at].store(ver, Ordering::Relaxed);
        }
        ok
    }

    /// `o` when it is an instance of helper class `k` (exact).
    #[inline]
    fn aux<'a>(&self, k: usize, o: &'a Object) -> Option<&'a PyInstance> {
        match o {
            Object::Instance(i) if std::ptr::eq(class_of(i), self.aux[k].as_ptr()) => Some(i),
            _ => None,
        }
    }

    /// Which of [`FIELDS`] the attribute name `s` is.
    #[inline]
    fn field(&self, s: &SharedStr) -> Option<usize> {
        self.fields
            .iter()
            .position(|f| SharedStr::ptr_eq(s, f))
            .or_else(|| self.fields.iter().position(|f| **f == **s))
    }
}

/// The state whose lookups serve the zone `tz`, when one does.
#[inline]
fn state_for(tz: &PyInstance) -> Option<&'static State> {
    let cls = class_of(tz);
    let ver = cls.attr_version.get();
    let last = LAST.load(Ordering::Relaxed);
    // SAFETY: states are leaked when installed, never freed.
    if let Some(st) = unsafe { last.as_ref() } {
        if st.knows(ver) {
            return Some(st);
        }
    }
    state_for_slow(cls, ver)
}

#[cold]
#[inline(never)]
fn state_for_slow(cls: &TypeObject, ver: u64) -> Option<&'static State> {
    let states = STATES.read().ok()?;
    let st = states
        .iter()
        .copied()
        .find(|st| st.knows(ver) || st.serves(cls, ver))?;
    LAST.store(std::ptr::from_ref(st).cast_mut(), Ordering::Relaxed);
    Some(st)
}

/// Whether `tz` is a zone the native lookups serve (its class only: the
/// instance is checked by each lookup).
#[inline]
pub(crate) fn is_zone(tz: &Object) -> bool {
    matches!(tz, Object::Instance(i) if state_for(i).is_some())
}

/// The zone data a lookup reads off an instance.
#[derive(Default)]
struct Zone {
    trans_utc: Option<Object>,
    trans_local: Option<Object>,
    ttinfos: Option<Object>,
    tti_before: Option<Object>,
    tz_after: Option<Object>,
}

/// The data of `tz`, when its dictionary holds only attributes the
/// module sets.
fn zone_of(st: &State, tz: &PyInstance) -> Option<Zone> {
    if let Some(z) = zone_split(st, tz) {
        return z;
    }
    let mut z = Zone::default();
    let mut plain = true;
    let mut visit = |k: &DictKey, v: &Object| match &k.0 {
        Object::Str(s) => match st.field(s) {
            Some(F_TRANS_UTC) => z.trans_utc = Some(v.clone()),
            Some(F_TRANS_LOCAL) => z.trans_local = Some(v.clone()),
            Some(F_TTINFOS) => z.ttinfos = Some(v.clone()),
            Some(F_TTI_BEFORE) => z.tti_before = Some(v.clone()),
            Some(F_TZ_AFTER) => z.tz_after = Some(v.clone()),
            Some(_) => {}
            None => plain = false,
        },
        _ => plain = false,
    };
    match tz.dict.published() {
        Some(d) => {
            let d = d.try_borrow().ok()?;
            for (k, v) in d.iter() {
                visit(k, v);
            }
        }
        None => {
            let s = tz.dict.split_cell().try_borrow().ok()?;
            for (k, v) in s.iter() {
                visit(k, v);
            }
        }
    }
    plain.then_some(z)
}

/// [`zone_of`] for an instance whose values lie over its class's shared
/// names, by position through the state's [`KeyMap`]; the outer `None`
/// for any other layout.
#[inline]
fn zone_split(st: &State, tz: &PyInstance) -> Option<Option<Zone>> {
    let keys = class_of(tz).shared_keys.get()?;
    let kp: *const crate::inst_dict::SharedKeys = keys;
    // SAFETY: nothing below runs code, so nothing stores an attribute
    // while the view is held.
    let split = unsafe { tz.dict.split_peek() }?;
    let vals = split.values();
    split.get_over(kp, 0)?;
    let km = &st.keymap;
    if km.keys.load(Ordering::Relaxed) != kp as usize || km.len.load(Ordering::Relaxed) < vals.len()
    {
        km.refresh(keys, &st.fields);
        if km.len.load(Ordering::Relaxed) < vals.len() {
            return None;
        }
    }
    let mut z = Zone::default();
    for (pos, v) in vals.iter().enumerate() {
        match km.field_at(pos) {
            0 => return Some(None),
            1 => z.trans_utc = Some(v.clone()),
            2 => z.trans_local = Some(v.clone()),
            3 => z.ttinfos = Some(v.clone()),
            4 => z.tti_before = Some(v.clone()),
            5 => z.tz_after = Some(v.clone()),
            _ => {}
        }
    }
    Some(Some(z))
}

/// A `_ttinfo` a lookup settled on; its fields are read when asked for.
pub(crate) struct Info(Object);

impl Info {
    /// `tti.utcoff`.
    #[inline]
    pub(crate) fn utcoff(&self) -> Option<Object> {
        self.slot(0, "utcoff")
    }

    /// `tti.dstoff`.
    #[inline]
    pub(crate) fn dstoff(&self) -> Option<Object> {
        self.slot(1, "dstoff")
    }

    /// `tti.tzname`.
    #[inline]
    pub(crate) fn tzname(&self) -> Option<Object> {
        self.slot(2, "tzname")
    }

    #[inline]
    fn slot(&self, hint: usize, name: &str) -> Option<Object> {
        match &self.0 {
            Object::Instance(i) => slot(i, hint, name),
            _ => None,
        }
    }
}

fn info_of(st: &State, tti: &Object) -> Option<Info> {
    st.aux(TTINFO, tti)?;
    Some(Info(tti.clone()))
}

/// Slot `name` (declared at `hint`) of `i`, an `int`.
#[inline]
fn int_slot(i: &PyInstance, hint: usize, name: &str) -> Option<i64> {
    match i.slots.try_borrow().ok()?.get_hinted(hint, name)? {
        Object::Int(v) => Some(*v),
        Object::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

#[inline]
fn slot(i: &PyInstance, hint: usize, name: &str) -> Option<Object> {
    i.slots.try_borrow().ok()?.get_hinted(hint, name).cloned()
}

/// A `list` or `tuple` of `int`s read in place.
fn with_ints<R>(seq: &Object, f: impl FnOnce(&[Object]) -> Option<R>) -> Option<R> {
    match seq {
        Object::List(l) => f(&l.try_borrow().ok()?),
        Object::Tuple(t) => f(t),
        _ => None,
    }
}

#[inline]
fn int_at(v: &[Object], i: usize) -> Option<i64> {
    match v.get(i)? {
        Object::Int(x) => Some(*x),
        _ => None,
    }
}

/// `bisect.bisect_right(v, ts)` over `int`s.
fn bisect_right(v: &[Object], ts: i64) -> Option<usize> {
    let (mut lo, mut hi) = (0, v.len());
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        if ts < int_at(v, mid)? {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo)
}

fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// `_post_epoch_days_before_year(year)`.
fn days_before_year(year: i64) -> i64 {
    let y = year - 1;
    y * 365 + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) - EPOCH_ORDINAL
}

/// `rule.year_to_epoch(year)` for a `_DayOffset` or `_CalendarOffset`.
fn year_to_epoch(st: &State, rule: &Object, year: i64) -> Option<i64> {
    if let Some(r) = st.aux(CALENDAR_OFFSET, rule) {
        let (m, w, d) = (
            int_slot(r, 0, "m")?,
            int_slot(r, 1, "w")?,
            int_slot(r, 2, "d")?,
        );
        let time = int_slot(r, 3, "hour")?
            .checked_mul(3600)?
            .checked_add(int_slot(r, 4, "minute")?.checked_mul(60)?)?
            .checked_add(int_slot(r, 5, "second")?)?;
        if !(1..=12).contains(&m) || !(1..=5).contains(&w) || !(0..=6).contains(&d) {
            return None;
        }
        // (`calendar.monthrange`: the first day's weekday, Monday 0, and
        // the month's length.)
        const BEFORE: [i64; 13] = [-1, 0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        const LENGTH: [i64; 13] = [0, 31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        let leap = is_leap(year);
        let late = i64::from(m > 2 && leap);
        let first = days_before_year(year) + BEFORE[m as usize] + late + 1;
        // (1970-01-01 was a Thursday; ordinals here count from it, day 1
        // of a month being `first`.)
        let first_day = (first + EPOCH_ORDINAL + 6).rem_euclid(7);
        let in_month = LENGTH[m as usize] + i64::from(m == 2 && leap);
        let mut month_day = (d - (first_day + 1)).rem_euclid(7) + 1 + (w - 1) * 7;
        if month_day > in_month {
            month_day -= 7;
        }
        let ordinal = days_before_year(year) + BEFORE[m as usize] + late + month_day;
        return ordinal.checked_mul(86_400)?.checked_add(time);
    }
    let r = st.aux(DAY_OFFSET, rule)?;
    let mut d = int_slot(r, 0, "d")?;
    let julian = match slot(r, 1, "julian")? {
        Object::Bool(b) => b,
        Object::Int(v) => v != 0,
        _ => return None,
    };
    let time = int_slot(r, 2, "hour")?
        .checked_mul(3600)?
        .checked_add(int_slot(r, 3, "minute")?.checked_mul(60)?)?
        .checked_add(int_slot(r, 4, "second")?)?;
    if julian && d >= 59 && is_leap(year) {
        d += 1;
    }
    days_before_year(year)
        .checked_add(d)?
        .checked_mul(86_400)?
        .checked_add(time)
}

/// A `_TZStr`'s rule for one year, read off its slots: the standard and
/// daylight `_ttinfo`s, the year's two transitions, and `dst_diff`.
struct Rule {
    std: Object,
    dst: Object,
    start: i64,
    end: i64,
    diff: i64,
}

/// The rule of `tzstr` for `year`, when its slot `which` still holds the
/// method [`install`] found (`get_trans_info` or
/// `get_trans_info_fromutc`, which `_TZStr.__init__` binds).
fn rule_of(st: &State, tzstr: &Object, year: i64, which: usize) -> Option<Rule> {
    let r = st.aux(TZSTR, tzstr)?;
    let (name, hint) = [("get_trans_info", 4), ("get_trans_info_fromutc", 5)][which];
    match slot(r, hint, name)? {
        Object::BoundMethod(bm)
            if bm.function.is_same(&st.rule_fns[which]) && bm.receiver.is_same(tzstr) => {}
        _ => return None,
    }
    Some(Rule {
        std: slot(r, 0, "std")?,
        dst: slot(r, 1, "dst")?,
        start: year_to_epoch(st, &slot(r, 2, "start")?, year)?,
        end: year_to_epoch(st, &slot(r, 3, "end")?, year)?,
        diff: int_slot(r, 6, "dst_diff")?,
    })
}

/// The zone `tz`, its state and its data, when the lookups serve it.
#[inline]
fn zone(tz: &Object) -> Option<(&'static State, Zone)> {
    let Object::Instance(i) = tz else {
        return None;
    };
    let st = state_for(i)?;
    Some((st, zone_of(st, i)?))
}

/// `tz._find_trans(dt)` for the local time `dt` holds: day `ordinal`
/// (`dt.toordinal()`), `secs` into it, in `year`, with `fold`. `None`
/// when the Python code must run (it isn't a zone the lookups serve, or
/// its data is unusual).
pub(crate) fn local_info(
    tz: &Object,
    ordinal: i64,
    secs: i64,
    year: i64,
    fold: i64,
) -> Option<Info> {
    let (st, z) = zone(tz)?;
    let ts = (ordinal - EPOCH_ORDINAL) * 86_400 + secs;
    let Object::List(sides) = z.trans_local.as_ref()? else {
        return None;
    };
    let lt = sides.try_borrow().ok()?.get(fold as usize)?.clone();
    // (`None`: past the last transition; `Some(None)`: before the first.)
    let at = with_ints(&lt, |v| {
        let n = v.len();
        if n > 0 && ts < int_at(v, 0)? {
            Some(Some(None))
        } else if n == 0 || ts > int_at(v, n - 1)? {
            Some(None)
        } else {
            Some(Some(Some(bisect_right(v, ts)?.checked_sub(1)?)))
        }
    })?;
    let tti = match at {
        Some(None) => z.tti_before?,
        Some(Some(idx)) => {
            let Object::List(infos) = z.ttinfos.as_ref()? else {
                return None;
            };
            let tti = infos.try_borrow().ok()?.get(idx)?.clone();
            tti
        }
        None => {
            let after = z.tz_after?;
            if st.aux(TTINFO, &after).is_some() {
                after
            } else {
                // `_TZStr._get_trans_info(ts, year, fold)`.
                let r = rule_of(st, &after, year, 0)?;
                let (mut start, mut end) = (r.start, r.end);
                if (fold == 1) == (r.diff >= 0) {
                    end -= r.diff;
                } else {
                    start += r.diff;
                }
                let isdst = if start < end {
                    start <= ts && ts < end
                } else {
                    !(end <= ts && ts < start)
                };
                if isdst {
                    r.dst
                } else {
                    r.std
                }
            }
        }
    };
    info_of(st, &tti)
}

/// What `tz.fromutc(dt)` settles for the UTC time `dt` holds (as
/// [`local_info`] takes a local one): the `_ttinfo` in force, and whether
/// the local time it gives is the second of two (`fold`). `offset_us`
/// reads a `_ttinfo`'s `utcoff` as microseconds.
pub(crate) fn utc_info(
    tz: &Object,
    ordinal: i64,
    secs: i64,
    year: i64,
    offset_us: impl Fn(&Object) -> Option<i128>,
) -> Option<(Info, bool)> {
    let (st, z) = zone(tz)?;
    let ts = (ordinal - EPOCH_ORDINAL) * 86_400 + secs;
    let after = z.tz_after?;
    let after_is_info = st.aux(TTINFO, &after).is_some();
    let trans = z.trans_utc.as_ref()?;
    let n = with_ints(trans, |v| Some(v.len()))?;
    let first = if n > 0 {
        Some(with_ints(trans, |v| int_at(v, 0))?)
    } else {
        None
    };
    let last = if n > 0 {
        Some(with_ints(trans, |v| int_at(v, n - 1))?)
    } else {
        None
    };
    let us = |tti: &Object| offset_us(&info_of(st, tti)?.utcoff()?);
    let (tti, fold) = if first.is_some_and(|t| ts < t) {
        (z.tti_before?, false)
    } else if last.is_none_or(|t| ts > t) && !after_is_info {
        // `_TZStr._get_trans_info_fromutc(ts, year)`, in microseconds.
        let r = rule_of(st, &after, year, 1)?;
        let m = 1_000_000_i128;
        let (ts, diff) = (i128::from(ts) * m, i128::from(r.diff) * m);
        let start = i128::from(r.start) * m - us(&r.std)?;
        let end = i128::from(r.end) * m - us(&r.dst)?;
        let isdst = if start < end {
            start <= ts && ts < end
        } else {
            !(end <= ts && ts < start)
        };
        let (ambig_start, ambig_end) = if diff > 0 {
            (end, end + diff)
        } else {
            (start, start - diff)
        };
        let fold = ambig_start <= ts && ts < ambig_end;
        (if isdst { r.dst } else { r.std }, fold)
    } else if n == 0 {
        (after, false)
    } else {
        let Object::List(infos) = z.ttinfos.as_ref()? else {
            return None;
        };
        let infos = infos.try_borrow().ok()?;
        let idx = with_ints(trans, |v| bisect_right(v, ts))?;
        let second = with_ints(trans, |v| {
            if n > 1 {
                int_at(v, 1).map(Some)
            } else {
                Some(None)
            }
        })?;
        let (prev, tti) = if second.is_some_and(|t| ts >= t) {
            (
                infos.get(idx.checked_sub(2)?)?.clone(),
                infos.get(idx - 1)?.clone(),
            )
        } else if last.is_some_and(|t| ts > t) {
            (infos.last()?.clone(), after)
        } else {
            (z.tti_before?, infos.first()?.clone())
        };
        let at = with_ints(trans, |v| int_at(v, idx.checked_sub(1)?))?;
        let shift = us(&prev)? - us(&tti)?;
        (tti, shift > i128::from(ts - at) * 1_000_000)
    };
    Some((info_of(st, &tti)?, fold))
}

fn with_interp<R>(
    f: impl FnOnce(&mut crate::Interpreter) -> Result<R, RuntimeError>,
) -> Result<R, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("zoneinfo: no active interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    f(unsafe { &mut *ptr })
}

type Fast = fn(&[Object]) -> Option<Result<Object, RuntimeError>>;

/// `tz.utcoffset(dt)` (`which` 0), `tz.dst(dt)` (1) and `tz.tzname(dt)`
/// (2) for an exact `datetime`: `tz._find_trans(dt)`'s field.
fn zone_part(a: &[Object], which: u8) -> Option<Result<Object, RuntimeError>> {
    let [tz, dt] = a else { return None };
    let (ordinal, secs, year, fold) = crate::stdlib::datetime_native::local_parts(dt)?;
    let info = local_info(tz, ordinal, secs, year, fold)?;
    match which {
        0 => info.utcoff(),
        1 => info.dstoff(),
        _ => info.tzname(),
    }
    .map(Ok)
}

fn zone_utcoffset(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    zone_part(a, 0)
}

fn zone_dst(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    zone_part(a, 1)
}

fn zone_tzname(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    zone_part(a, 2)
}

/// `tz.fromutc(dt)` for an exact `datetime` whose `tzinfo` is `tz`.
fn zone_fromutc(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [tz, dt] = a else { return None };
    crate::stdlib::datetime_native::zone_fromutc(tz, dt).map(Ok)
}

/// The zone methods with native bodies.
const NATIVES: [(&str, Fast); 4] = [
    ("utcoffset", zone_utcoffset),
    ("dst", zone_dst),
    ("tzname", zone_tzname),
    ("fromutc", zone_fromutc),
];

/// The builtin standing in for the Python method `orig`: `fast` when it
/// answers, else `orig` itself.
fn native_method(name: &'static str, fast: Fast, orig: Object) -> Object {
    let (o1, o2) = (orig.clone(), orig);
    let b = Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |a: &[Object]| match fast(a) {
            Some(r) => r,
            None => with_interp(|i| i.call_object(o1.clone(), a, &[])),
        }),
        call_kw: Some(Box::new(move |a: &[Object], kw: &[(String, Object)]| {
            if kw.is_empty() {
                if let Some(r) = fast(a) {
                    return r;
                }
            }
            with_interp(|i| i.call_object(o2.clone(), a, kw))
        })),
    });
    crate::leaf_builtins::register_fast(&b, fast);
    let f = Object::Builtin(b);
    crate::descr_registry::register_module(&f, "zoneinfo");
    f
}

/// `install(namespace)`: take note of the `zoneinfo` module's classes,
/// and give the zone methods their native bodies.
fn install(a: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Dict(ns)] = a else {
        return Err(type_error("install() takes the zoneinfo namespace"));
    };
    let class = |name: &str| match ns.borrow().get(&StrKey(name)) {
        Some(Object::Type(t)) => Ok(t.clone()),
        _ => Err(type_error(format!("install(): no class {name}"))),
    };
    let base = class("_ZoneInfoBase")?;
    let aux = [
        class("_ttinfo")?,
        class("_TZStr")?,
        class("_DayOffset")?,
        class("_CalendarOffset")?,
    ];
    let own = |cls: &TypeObject, name: &str| {
        cls.dict
            .borrow()
            .get(&StrKey(name))
            .cloned()
            .ok_or_else(|| type_error(format!("install(): {} has no {name}", cls.name)))
    };
    for (name, fast) in NATIVES {
        let native = native_method(name, fast, own(&base, name)?);
        base.dict
            .borrow_mut()
            .insert(DictKey(Object::Str(interned(name))), native);
    }
    base.bump_attr_version();
    let mut methods = Vec::new();
    for name in METHODS {
        methods.push(own(&base, name)?);
    }
    let rule_fns = [
        own(&aux[TZSTR], "_get_trans_info")?,
        own(&aux[TZSTR], "_get_trans_info_fromutc")?,
    ];
    let state: &'static State = Box::leak(Box::new(State {
        base: Rc::downgrade(&base),
        aux_ver: std::array::from_fn(|k| aux[k].attr_version.get()),
        aux: std::array::from_fn(|k| Rc::downgrade(&aux[k])),
        methods,
        rule_fns,
        fields: FIELDS.iter().map(|n| interned(n)).collect(),
        keymap: KeyMap::default(),
        verified: Default::default(),
        next: AtomicU64::new(0),
    }));
    if let Ok(mut states) = STATES.write() {
        // (A module that is gone leaves its state unused.)
        states.retain(|st| st.base.strong_count() > 0);
        states.push(state);
    }
    Ok(Object::None)
}

pub(crate) fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let mut dict = DictData::default();
    dict.insert(
        DictKey(Object::from_static("__name__")),
        Object::from_static("_weave_zoneinfo"),
    );
    dict.insert(
        DictKey(Object::from_static("install")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "install",
            binds_instance: false,
            call: crate::plain_args::call("install", install),
            call_kw: None,
        })),
    );
    Rc::new(PyModule {
        name: "_weave_zoneinfo".to_owned(),
        filename: None,
        dict: Rc::new(RefCell::new(dict)),
    })
}
