//! `_cjk_runs`: the East Asian codecs' ordinary text, converted natively.
//!
//! The codecs' rules (designations and shifts, combining pairs, truncated
//! tails, error handlers) are the Python state machines of `_codec_cjk_dbcs`,
//! `_codec_cjk_ext` and `_codec_euc_jis_2004`, which take one character at a
//! time. Nearly every character of a text is one that such a machine would
//! treat as it did the last time it met it in the same state, so each codec
//! has a memo: for a state and the next bytes, the character they are and
//! the state after it, and for a state and a character, its bytes and the
//! state after them. [`decode`] and [`encode`] convert as far as the memo
//! goes, and the state machine takes the character they stop at, which
//! [`learn_dec`] or [`learn_enc`] then adds, unless how it was treated could
//! depend on more than its state (an error, a base that may combine with
//! what follows). Codecs that are a table of cells have the memo filled from
//! it in one go ([`fill_grid`], [`fill_cells`]).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::sync::Rc;
use crate::sync::RefCell;

/// A decoding's entry: known. Its low 21 bits are the character
/// ([`NO_CHAR`]: none, an escape or a shift), the 5 above them the state
/// after it.
const KNOWN: u32 = 1 << 31;
/// A first byte that isn't a character alone.
const MORE: u32 = 1 << 30;
const NO_CHAR: u32 = 0x1F_FFFF;
/// The states a memo can tell apart.
const MAX_STATES: usize = 32;
/// The bytes a character's encoding can have.
const MAX_OUT: usize = 6;

/// An encoding's entry: its bytes from the lowest up, their count from bit
/// 48, and the state after them from bit 56. Never `0`, which is an unknown
/// character's.
/// Set where the character makes one of a pair with some of those in
/// [`SECONDS`], if one comes next.
const PAIRS: u64 = 1 << 51;
/// What follows the first characters of the pairs in JIS X 0213 and HKSCS.
const SECONDS: [char; 7] = [
    '\u{2e5}', '\u{2e9}', '\u{300}', '\u{301}', '\u{304}', '\u{30c}', '\u{309a}',
];

fn out_entry(bytes: &[u8], next: usize) -> u64 {
    let mut e = (bytes.len() as u64) << 48 | (next as u64) << 56;
    for (i, b) in bytes.iter().enumerate() {
        e |= u64::from(*b) << (8 * i);
    }
    e
}

fn next_of(e: u64) -> usize {
    (e >> 56) as usize
}

fn push_entry(out: &mut Vec<u8>, e: u64) {
    out.extend_from_slice(&e.to_le_bytes()[..(e >> 48 & 7) as usize]);
}

/// What a codec does in one state.
struct State {
    /// By the first byte.
    one: Box<[u32; 256]>,
    /// By the first byte, then the second.
    two: Vec<Option<Box<[u32; 256]>>>,
    /// By three and four bytes, as a number from the first up, with their
    /// count above it.
    long: HashMap<u64, u32>,
    /// By the character's upper byte, then its lower.
    out: Vec<Option<Box<[u64; 256]>>>,
    /// The characters above U+FFFF.
    far: HashMap<u32, u64>,
}

impl State {
    fn new() -> State {
        State {
            one: Box::new([0; 256]),
            two: (0..256).map(|_| None).collect(),
            long: HashMap::new(),
            out: (0..256).map(|_| None).collect(),
            far: HashMap::new(),
        }
    }

    fn set_dec(&mut self, key: &[u8], entry: u32) {
        let first = usize::from(key[0]);
        if key.len() > 1 {
            if self.one[first] & KNOWN != 0 {
                return;
            }
            self.one[first] = MORE;
        }
        match key {
            [b] => {
                if self.one[usize::from(*b)] != MORE {
                    self.one[usize::from(*b)] = entry;
                }
            }
            [_, b] => {
                self.two[first].get_or_insert_with(|| Box::new([0; 256]))[usize::from(*b)] = entry;
            }
            _ => {
                self.long.insert(long_key(key), entry);
            }
        }
    }

    fn enc(&self, c: u32) -> u64 {
        if c > 0xFFFF {
            return self.far.get(&c).copied().unwrap_or(0);
        }
        match &self.out[(c >> 8) as usize] {
            Some(page) => page[(c & 0xFF) as usize],
            None => 0,
        }
    }

    fn set_enc(&mut self, c: u32, entry: u64) {
        if c > 0xFFFF {
            self.far.insert(c, entry);
        } else {
            self.out[(c >> 8) as usize].get_or_insert_with(|| Box::new([0; 256]))
                [(c & 0xFF) as usize] = entry;
        }
    }
}

fn long_key(key: &[u8]) -> u64 {
    key.iter()
        .fold(key.len() as u64, |k, b| k << 8 | u64::from(*b))
}

/// One codec's memo.
struct Runs {
    states: Vec<State>,
    /// The characters that a pair may start with.
    firsts: Vec<u32>,
}

impl Runs {
    fn state(&mut self, sid: usize) -> &mut State {
        while self.states.len() <= sid {
            self.states.push(State::new());
        }
        &mut self.states[sid]
    }
}

type Shared = Arc<RwLock<Runs>>;

/// The memos, by their handles. One a codec, for good.
fn all() -> &'static RwLock<Vec<Shared>> {
    static ALL: OnceLock<RwLock<Vec<Shared>>> = OnceLock::new();
    ALL.get_or_init(|| RwLock::new(Vec::new()))
}

fn runs_of(o: &Object) -> Result<Shared, RuntimeError> {
    let Object::Int(h) = o else {
        return Err(type_error("a memo's handle is an int"));
    };
    let all = all().read().unwrap_or_else(PoisonError::into_inner);
    usize::try_from(*h)
        .ok()
        .and_then(|h| all.get(h))
        .cloned()
        .ok_or_else(|| value_error("no such memo"))
}

fn index(o: &Object) -> Result<usize, RuntimeError> {
    match o {
        Object::Int(i) => usize::try_from(*i).map_err(|_| value_error("a negative index")),
        _ => Err(type_error("an index is an int")),
    }
}

fn state_index(o: &Object) -> Result<usize, RuntimeError> {
    let i = index(o)?;
    if i < MAX_STATES {
        Ok(i)
    } else {
        Err(value_error("no such state"))
    }
}

fn bytes(o: &Object) -> Result<&[u8], RuntimeError> {
    match o {
        Object::Bytes(b) => Ok(b),
        _ => Err(type_error("a bytes object is required")),
    }
}

fn int(n: usize) -> Object {
    Object::Int(n as i64)
}

fn arity<const N: usize>(args: &[Object]) -> Result<&[Object; N], RuntimeError> {
    args.try_into()
        .map_err(|_| type_error(format!("expected {N} arguments, got {}", args.len())))
}

/// `new()`: a new memo's handle.
fn new(args: &[Object]) -> Result<Object, RuntimeError> {
    let [] = arity(args)?;
    let mut all = all().write().unwrap_or_else(PoisonError::into_inner);
    all.push(Arc::new(RwLock::new(Runs {
        states: Vec::new(),
        firsts: Vec::new(),
    })));
    Ok(int(all.len() - 1))
}

/// `decode(memo, data, i, state)`: the text of `data` from `i` as far as the
/// memo goes, where it stops, and the state there.
fn decode(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, data, i, sid] = arity(args)?;
    let (runs, data) = (runs_of(h)?, bytes(data)?);
    let (mut i, mut sid) = (index(i)?, state_index(sid)?);
    let runs = runs.read().unwrap_or_else(PoisonError::into_inner);
    let mut text = String::new();
    if let Some(mut st) = runs.states.get(sid) {
        text.reserve((data.len().saturating_sub(i)).min(1 << 20) * 3 / 2);
        while let Some(&b) = data.get(i) {
            let mut e = st.one[usize::from(b)];
            let mut len = 1;
            if e & KNOWN == 0 {
                if e != MORE {
                    break;
                }
                e = match (&st.two[usize::from(b)], data.get(i + 1)) {
                    (Some(page), Some(&b)) => page[usize::from(b)],
                    _ => 0,
                };
                len = 2;
                while e == 0 && len < 4 && !st.long.is_empty() {
                    len += 1;
                    let Some(key) = data.get(i..i + len) else {
                        break;
                    };
                    e = st.long.get(&long_key(key)).copied().unwrap_or(0);
                }
                if e == 0 {
                    break;
                }
            }
            i += len;
            // (`NO_CHAR` is above the last character.)
            if let Some(c) = char::from_u32(e & NO_CHAR) {
                text.push(c);
            }
            let next = (e >> 21 & 31) as usize;
            if next != sid {
                sid = next;
                let Some(s) = runs.states.get(sid) else {
                    break;
                };
                st = s;
            }
        }
    }
    Ok(Object::new_tuple_array([
        Object::from_str(text),
        int(i),
        int(sid),
    ]))
}

/// `encode(memo, text, i, state, at, offset)`: the bytes of `text` from its
/// character `i` as far as the memo goes, the character it stops at, the
/// state there, and that character's offset. `offset` is that of the
/// character `at`, which spares a walk from the start. `None` for a text with
/// lone surrogates, which the memo has no place for, and for an object of a
/// class of its own.
fn encode(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, text, i, sid, at, off] = arity(args)?;
    let runs = runs_of(h)?;
    let text: &str = match text {
        Object::Str(s) => s,
        _ => return Ok(Object::None),
    };
    let (mut i, mut sid) = (index(i)?, state_index(sid)?);
    let (at, off) = (index(at)?, index(off)?);
    let (mut skip, mut off) = if at <= i && text.is_char_boundary(off) {
        (i - at, off)
    } else {
        (i, 0)
    };
    while skip > 0 {
        match text[off..].chars().next() {
            Some(c) => off += c.len_utf8(),
            None => break,
        }
        skip -= 1;
    }
    let runs = runs.read().unwrap_or_else(PoisonError::into_inner);
    let mut out = Vec::new();
    if let Some(mut st) = runs.states.get(sid) {
        let rest = &text[off..];
        out.reserve(rest.len().min(1 << 20));
        for c in rest.chars() {
            let e = st.enc(u32::from(c));
            if e == 0 {
                break;
            }
            if e & PAIRS != 0 {
                // (At the end of the text, more may come later.)
                let after = text[off + c.len_utf8()..].chars().next();
                if after.is_none_or(|c| SECONDS.contains(&c)) {
                    break;
                }
            }
            push_entry(&mut out, e);
            i += 1;
            off += c.len_utf8();
            if next_of(e) != sid {
                sid = next_of(e);
                let Some(s) = runs.states.get(sid) else {
                    break;
                };
                st = s;
            }
        }
    }
    Ok(Object::new_tuple_array([
        Object::new_bytes(out),
        int(i),
        int(sid),
        int(off),
    ]))
}

/// `learn_dec(memo, state, data, text, next)`: in `state`, `data` (up to
/// four bytes) is `text` (a character or nothing), and `next` the state
/// after it, whatever follows.
fn learn_dec(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, sid, key, text, next] = arity(args)?;
    let (runs, sid, key, next) = (
        runs_of(h)?,
        state_index(sid)?,
        bytes(key)?,
        state_index(next)?,
    );
    let Object::Str(text) = text else {
        return Ok(Object::None);
    };
    let mut chars = text.chars();
    let c = chars.next().map_or(NO_CHAR, u32::from);
    if !(1..=4).contains(&key.len()) || chars.next().is_some() {
        return Ok(Object::None);
    }
    runs.write()
        .unwrap_or_else(PoisonError::into_inner)
        .state(sid)
        .set_dec(key, KNOWN | (next as u32) << 21 | c);
    Ok(Object::None)
}

fn code_point(o: &Object) -> Result<u32, RuntimeError> {
    match o {
        Object::Int(c) => u32::try_from(*c).map_err(|_| value_error("not a code point")),
        _ => Err(type_error("a code point is an int")),
    }
}

/// `learn_enc(memo, state, c, out, next)`: in `state`, the character `c` is
/// the bytes `out`, and `next` the state after them, whatever follows.
fn learn_enc(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, sid, c, out, next] = arity(args)?;
    let (runs, sid, out, next) = (
        runs_of(h)?,
        state_index(sid)?,
        bytes(out)?,
        state_index(next)?,
    );
    let c = code_point(c)?;
    if (1..=MAX_OUT).contains(&out.len()) {
        let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
        let first = if runs.firsts.contains(&c) { PAIRS } else { 0 };
        runs.state(sid).set_enc(c, first | out_entry(out, next));
    }
    Ok(Object::None)
}

/// `encoded(memo, c)`: the bytes of the character `c` in the first state, or
/// `None` where the memo has none.
fn encoded(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, c] = arity(args)?;
    let (runs, c) = (runs_of(h)?, code_point(c)?);
    let runs = runs.read().unwrap_or_else(PoisonError::into_inner);
    let e = runs.states.first().map_or(0, |st| st.enc(c));
    if e == 0 {
        return Ok(Object::None);
    }
    let mut out = Vec::new();
    push_entry(&mut out, e);
    Ok(Object::new_bytes(out))
}

/// `ascii(memo, state, but)`: in `state`, the ASCII characters but those in
/// `but` are themselves.
fn ascii(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, sid, but] = arity(args)?;
    let (runs, sid, but) = (runs_of(h)?, state_index(sid)?, bytes(but)?);
    let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
    let st = runs.state(sid);
    for b in (0..0x80u8).filter(|b| !but.contains(b)) {
        st.set_dec(&[b], KNOWN | (sid as u32) << 21 | u32::from(b));
        st.set_enc(u32::from(b), out_entry(&[b], sid));
    }
    Ok(Object::None)
}

/// `pairs(memo, chars)`: the characters `chars` (code points) may start a pair
/// that is encoded as one, so that each needs a look at what follows it.
fn pairs(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, chars] = arity(args)?;
    let runs = runs_of(h)?;
    let Object::Tuple(chars) = chars else {
        return Err(type_error("a tuple is required"));
    };
    let firsts = chars
        .iter()
        .map(code_point)
        .collect::<Result<Vec<_>, _>>()?;
    let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
    for st in &mut runs.states {
        for &c in &firsts {
            let e = st.enc(c);
            if e != 0 {
                st.set_enc(c, e | PAIRS);
            }
        }
    }
    runs.firsts = firsts;
    Ok(Object::None)
}

/// `forget_enc(memo, chars)`: the characters `chars` (code points) aren't the
/// first state's to encode without a look at more.
fn forget_enc(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, chars] = arity(args)?;
    let runs = runs_of(h)?;
    let Object::Tuple(chars) = chars else {
        return Err(type_error("a tuple is required"));
    };
    let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
    let st = runs.state(0);
    for c in chars.iter() {
        let c = code_point(c)?;
        if st.enc(c) != 0 {
            st.set_enc(c, 0);
        }
    }
    Ok(Object::None)
}

/// `forget_dec(memo, keys)`: the pairs of bytes `keys` aren't the first
/// state's to decode without a look at more.
fn forget_dec(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, keys] = arity(args)?;
    let runs = runs_of(h)?;
    let Object::Tuple(keys) = keys else {
        return Err(type_error("a tuple is required"));
    };
    let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
    let st = runs.state(0);
    for key in keys.iter() {
        if let [a, b] = bytes(key)? {
            if let Some(page) = &mut st.two[usize::from(*a)] {
                page[usize::from(*b)] = 0;
            }
        }
    }
    Ok(Object::None)
}

/// `fill_grid(memo, grid, width, leads)`: the first state from a grid of
/// little-endian cells, `width` bytes each, for the lead bytes 0x81 to 0xFE
/// and the trailing bytes 0x40 to 0xFE. A cell above U+10FFFF, or all ones, is
/// none. Only the lead bytes in `leads` decode by it; each character encodes
/// as the first of its cells.
fn fill_grid(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, grid, width, leads] = arity(args)?;
    let (runs, grid, width, leads) = (runs_of(h)?, bytes(grid)?, index(width)?, bytes(leads)?);
    let none = match width {
        2 => 0xFFFF,
        3 => 0xFF_FFFF,
        _ => return Err(value_error("a cell has two or three bytes")),
    };
    if grid.len() != 126 * 191 * width {
        return Err(value_error("not a whole grid"));
    }
    let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
    let st = runs.state(0);
    for (at, cell) in grid.chunks_exact(width).enumerate() {
        let c = cell.iter().rev().fold(0u32, |c, b| c << 8 | u32::from(*b));
        if c == none || char::from_u32(c).is_none() {
            continue;
        }
        let key = [0x81 + (at / 191) as u8, 0x40 + (at % 191) as u8];
        if leads.contains(&key[0]) {
            st.set_dec(&key, KNOWN | c);
        }
        if st.enc(c) == 0 {
            st.set_enc(c, out_entry(&key, 0));
        }
    }
    Ok(Object::None)
}

/// A 94 by 94 plane's cells that hold a character, in order, with their
/// row's and column's bytes from 0x21 up: `width` bytes each, the lowest first
/// if there are two and last if there are three.
fn cells(raw: &[u8], width: usize) -> impl Iterator<Item = (u8, u8, u32)> + '_ {
    raw.chunks_exact(width)
        .take(94 * 94)
        .enumerate()
        .filter_map(move |(at, cell)| {
            let c = match cell {
                [a, b] => u32::from(*b) << 8 | u32::from(*a),
                [a, b, c] => u32::from(*a) << 16 | u32::from(*b) << 8 | u32::from(*c),
                _ => return None,
            };
            if width == 2 && c == 0xFFFF {
                return None;
            }
            char::from_u32(c)?;
            Some((0x21 + (at / 94) as u8, 0x21 + (at % 94) as u8, c))
        })
}

/// `fill_cells(memo, raw, width, prefix, replace)`: the first state's
/// encodings from a 94 by 94 plane (see [`cells`]), a cell's row and column
/// with their high bits set after `prefix`: each character's last cell, in
/// place of what it has, if `replace`, else its first, if it has nothing.
/// Without a prefix the cells decode too.
fn fill_cells(args: &[Object]) -> Result<Object, RuntimeError> {
    let [h, raw, width, prefix, replace] = arity(args)?;
    let (runs, raw, width, prefix) = (runs_of(h)?, bytes(raw)?, index(width)?, bytes(prefix)?);
    let replace = matches!(replace, Object::Bool(true));
    if !(2..=3).contains(&width) || prefix.len() > 1 {
        return Err(value_error("no such cells"));
    }
    let mut runs = runs.write().unwrap_or_else(PoisonError::into_inner);
    let st = runs.state(0);
    for (row, col, c) in cells(raw, width) {
        let mut key = prefix.to_vec();
        key.extend([row | 0x80, col | 0x80]);
        if replace || st.enc(c) == 0 {
            st.set_enc(c, out_entry(&key, 0));
        }
        if prefix.is_empty() {
            st.set_dec(&key, KNOWN | c);
        }
    }
    Ok(Object::None)
}

/// `cell_map(raw, rows, skip)`: a dictionary of a 94 by 94 plane's
/// characters (three bytes a cell, see [`cells`]) and the first cell of each,
/// a `(row, column)`, of those in the rows `rows` and not `skip`.
fn cell_map(args: &[Object]) -> Result<Object, RuntimeError> {
    let [raw, rows, skip] = arity(args)?;
    let (raw, rows, skip) = (bytes(raw)?, bytes(rows)?, bytes(skip)?);
    let mut d = DictData::default();
    for (row, col, c) in cells(raw, 3) {
        if !rows.contains(&row) || skip == [row, col] {
            continue;
        }
        let key = DictKey(Object::Int(i64::from(c)));
        if d.get(&key).is_none() {
            let cell = [Object::Int(i64::from(row)), Object::Int(i64::from(col))];
            d.insert(key, Object::new_tuple_array(cell));
        }
    }
    Ok(crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
        d,
    )))))
}

/// `u24s(raw)`: the numbers, three bytes each, highest first.
fn u24s(args: &[Object]) -> Result<Object, RuntimeError> {
    let [raw] = arity(args)?;
    let items = bytes(raw)?
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| Object::Int(i64::from(c[0]) << 16 | i64::from(c[1]) << 8 | i64::from(c[2])))
        .collect();
    Ok(Object::new_tuple(items))
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    type Body = fn(&[Object]) -> Result<Object, RuntimeError>;
    let mut d = DictData::default();
    d.insert(
        DictKey(Object::from_static("__name__")),
        Object::from_static("_cjk_runs"),
    );
    for (name, body) in [
        ("new", new as Body),
        ("decode", decode),
        ("encode", encode),
        ("learn_dec", learn_dec),
        ("learn_enc", learn_enc),
        ("encoded", encoded),
        ("ascii", ascii),
        ("pairs", pairs),
        ("forget_enc", forget_enc),
        ("forget_dec", forget_dec),
        ("fill_grid", fill_grid),
        ("fill_cells", fill_cells),
        ("cell_map", cell_map),
        ("u24s", u24s),
    ] {
        d.insert(
            DictKey(Object::from_static(name)),
            Object::Builtin(Rc::new(BuiltinFn {
                name,
                binds_instance: false,
                call: crate::plain_args::call(name, body),
                call_kw: None,
            })),
        );
    }
    Rc::new(PyModule {
        name: "_cjk_runs".to_owned(),
        filename: None,
        dict: Rc::new(RefCell::new(d)),
    })
}
