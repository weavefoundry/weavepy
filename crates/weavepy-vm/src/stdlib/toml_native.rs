//! `tomllib.loads` for a valid document of plain values, in one native
//! pass: a port of `tomllib._parser`, rule for rule (the same table flags,
//! in the same order), that answers `None` for anything it would have to
//! raise about, and for what it doesn't take on (an integer past 64 bits,
//! deep nesting, a `str` holding lone surrogates). The Python parser then
//! reads the document again and raises with its own message and position.
//! Dates and times go through the module's own functions.

use crate::error::RuntimeError;
use crate::fasthash::FxHashMap;
use crate::object::{DictData, DictKey, Object, StrKey};
use crate::shared_value::SharedStr;
use crate::sync::{Rc, RefCell};

/// How deep arrays and inline tables nest before Python takes over.
const DEPTH: u32 = 100;
/// How many parts a key has before Python takes over.
const KEY_PARTS: usize = 200;

type Dict = Rc<RefCell<DictData>>;

const FROZEN: u8 = 1;
const EXPLICIT_NEST: u8 = 2;

#[derive(Default)]
struct Flag {
    flags: u8,
    recursive: u8,
    nested: Flags,
}

/// `_parser.Flags`: what the document has said about each key path.
#[derive(Default)]
struct Flags(FxHashMap<SharedStr, Flag>);

impl Flags {
    fn unset_all(&mut self, key: &[SharedStr]) {
        let Some((stem, parents)) = key.split_last() else {
            return;
        };
        let mut cont = &mut self.0;
        for k in parents {
            match cont.get_mut(k) {
                Some(f) => cont = &mut f.nested.0,
                None => return,
            }
        }
        cont.remove(stem);
    }

    fn set(&mut self, key: &[SharedStr], flag: u8, recursive: bool) {
        let Some((stem, parents)) = key.split_last() else {
            return;
        };
        let mut cont = &mut self.0;
        for k in parents {
            cont = &mut cont.entry(k.clone()).or_default().nested.0;
        }
        let f = cont.entry(stem.clone()).or_default();
        *(if recursive {
            &mut f.recursive
        } else {
            &mut f.flags
        }) |= flag;
    }

    fn is(&self, key: &[SharedStr], flag: u8) -> bool {
        let Some((stem, parents)) = key.split_last() else {
            return false;
        };
        let mut cont = &self.0;
        for k in parents {
            match cont.get(k) {
                Some(f) if f.recursive & flag != 0 => return true,
                Some(f) => cont = &f.nested.0,
                None => return false,
            }
        }
        cont.get(stem)
            .is_some_and(|f| (f.flags | f.recursive) & flag != 0)
    }
}

fn new_dict() -> Dict {
    let d = Rc::new(RefCell::new(DictData::default()));
    crate::gc_trace::track_built(&Object::Dict(d.clone()));
    d
}

fn new_list(items: Vec<Object>) -> Object {
    let list = Object::new_list(items);
    crate::gc_trace::track_built(&list);
    list
}

/// `NestedDict.get_or_create_nest`: the table at `key` under `root`, `None`
/// where a value is in the way.
fn nest(root: &Dict, key: &[SharedStr], access_lists: bool) -> Option<Dict> {
    let mut cont = root.clone();
    for k in key {
        let found = cont.borrow().get(&StrKey(k)).cloned();
        let next = match found {
            Some(v) => v,
            None => {
                let d = Object::Dict(new_dict());
                cont.borrow_mut()
                    .insert(DictKey(Object::Str(k.clone())), d.clone());
                d
            }
        };
        cont = match next {
            Object::Dict(d) => d,
            Object::List(l) if access_lists => match l.borrow().last() {
                Some(Object::Dict(d)) => d.clone(),
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(cont)
}

struct Parser<'a> {
    src: &'a str,
    b: &'a [u8],
    pos: usize,
    /// `_date_or_time(text)`: the object a date, a time or both stand for.
    date: &'a Object,
    /// The key texts seen so far, one `str` for each.
    keys: FxHashMap<&'a str, SharedStr>,
}

/// `_toml_loads(src, date_or_time)`: the document's table, or `None`.
pub(crate) fn toml_loads(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Str(src), date] = args else {
        return Ok(Object::None);
    };
    if crate::trace::any_observers_active() {
        return Ok(Object::None);
    }
    let text = if memchr::memchr(b'\r', src.as_bytes()).is_some() {
        std::borrow::Cow::Owned(src.replace("\r\n", "\n"))
    } else {
        std::borrow::Cow::Borrowed(&**src)
    };
    let mut p = Parser {
        src: &text,
        b: text.as_bytes(),
        pos: 0,
        date,
        keys: FxHashMap::default(),
    };
    Ok(p.document().map_or(Object::None, Object::Dict))
}

/// Whether TOML refuses `c` raw inside a one-line string or a comment.
fn illegal(c: u8) -> bool {
    (c < 0x20 && c != b'\t') || c == 0x7f
}

fn bare(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'-' || c == b'_'
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn at(&self, text: &[u8]) -> bool {
        self.b[self.pos..].starts_with(text)
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        self.pos += usize::from(hit);
        hit
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    fn skip_comment(&mut self) -> Option<()> {
        if self.peek() == Some(b'#') {
            let rest = &self.b[self.pos + 1..];
            let n = memchr::memchr(b'\n', rest).unwrap_or(rest.len());
            if rest[..n].iter().any(|&c| illegal(c)) {
                return None;
            }
            self.pos += 1 + n;
        }
        Some(())
    }

    fn skip_comments_and_array_ws(&mut self) -> Option<()> {
        loop {
            let before = self.pos;
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n')) {
                self.pos += 1;
            }
            self.skip_comment()?;
            if self.pos == before {
                return Some(());
            }
        }
    }

    fn document(&mut self) -> Option<Dict> {
        let out = new_dict();
        let mut flags = Flags::default();
        let mut pending: Vec<Vec<SharedStr>> = Vec::new();
        let mut header: Vec<SharedStr> = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => break,
                Some(b'\n') => {
                    self.pos += 1;
                    continue;
                }
                Some(b'[') => {
                    for key in pending.drain(..) {
                        flags.set(&key, EXPLICIT_NEST, false);
                    }
                    self.pos += 1;
                    let list = self.eat(b'[');
                    self.skip_ws();
                    let key = self.key()?;
                    if flags.is(&key, FROZEN) || (!list && flags.is(&key, EXPLICIT_NEST)) {
                        return None;
                    }
                    if list {
                        flags.unset_all(&key);
                    }
                    flags.set(&key, EXPLICIT_NEST, false);
                    if list {
                        let (stem, parents) = key.split_last()?;
                        let cont = nest(&out, parents, true)?;
                        let held = cont.borrow().get(&StrKey(stem)).cloned();
                        match held {
                            Some(Object::List(l)) => {
                                l.borrow_mut().push(Object::Dict(new_dict()));
                            }
                            Some(_) => return None,
                            None => {
                                let l = new_list(vec![Object::Dict(new_dict())]);
                                cont.borrow_mut()
                                    .insert(DictKey(Object::Str(stem.clone())), l);
                            }
                        }
                    } else {
                        nest(&out, &key, true)?;
                    }
                    if !self.eat(b']') || (list && !self.eat(b']')) {
                        return None;
                    }
                    header = key;
                    self.skip_ws();
                }
                Some(b'#') => {}
                Some(c) if bare(c) || c == b'"' || c == b'\'' => {
                    let (key, value) = self.pair(0)?;
                    let (stem, parents) = key.split_last()?;
                    let mut path = header.clone();
                    for k in parents {
                        path.push(k.clone());
                        if flags.is(&path, EXPLICIT_NEST) {
                            return None;
                        }
                        pending.push(path.clone());
                    }
                    if flags.is(&path, FROZEN) {
                        return None;
                    }
                    let cont = nest(&out, &path, true)?;
                    if matches!(value, Object::Dict(_) | Object::List(_)) {
                        path.push(stem.clone());
                        flags.set(&path, FROZEN, true);
                    }
                    let mut cont = cont.borrow_mut();
                    if cont
                        .insert(DictKey(Object::Str(stem.clone())), value)
                        .is_some()
                    {
                        return None;
                    }
                    drop(cont);
                    self.skip_ws();
                }
                Some(_) => return None,
            }
            self.skip_comment()?;
            match self.peek() {
                None => break,
                Some(b'\n') => self.pos += 1,
                Some(_) => return None,
            }
        }
        Some(out)
    }

    fn pair(&mut self, depth: u32) -> Option<(Vec<SharedStr>, Object)> {
        let key = self.key()?;
        if !self.eat(b'=') {
            return None;
        }
        self.skip_ws();
        Some((key, self.value(depth)?))
    }

    fn key(&mut self) -> Option<Vec<SharedStr>> {
        let mut key = vec![self.key_part()?];
        self.skip_ws();
        while self.eat(b'.') {
            self.skip_ws();
            key.push(self.key_part()?);
            if key.len() > KEY_PARTS {
                return None;
            }
            self.skip_ws();
        }
        Some(key)
    }

    fn key_part(&mut self) -> Option<SharedStr> {
        let start = self.pos;
        let text = match self.peek()? {
            b'"' => {
                self.pos += 1;
                return match self.basic(false)? {
                    Object::Str(s) => Some(s),
                    _ => None,
                };
            }
            b'\'' => {
                self.pos += 1;
                self.literal()?
            }
            _ => {
                while self.peek().is_some_and(bare) {
                    self.pos += 1;
                }
                if self.pos == start {
                    return None;
                }
                &self.src[start..self.pos]
            }
        };
        Some(
            self.keys
                .entry(text)
                .or_insert_with(|| SharedStr::from(text))
                .clone(),
        )
    }

    /// The text up to a `'`, the opening one passed.
    fn literal(&mut self) -> Option<&'a str> {
        let rest = &self.b[self.pos..];
        let n = memchr::memchr(b'\'', rest)?;
        if rest[..n].iter().any(|&c| illegal(c)) {
            return None;
        }
        let text = &self.src[self.pos..self.pos + n];
        self.pos += n + 1;
        Some(text)
    }

    /// A string in double quotes, the opening ones passed; one in triple
    /// quotes when `multiline`.
    fn basic(&mut self, multiline: bool) -> Option<Object> {
        let mut out: Option<String> = None;
        let mut start = self.pos;
        loop {
            let c = self.peek()?;
            match c {
                b'"' if !multiline || self.at(b"\"\"\"") => {
                    let last = &self.src[start..self.pos];
                    self.pos += if multiline { 3 } else { 1 };
                    // (Up to two quotes may sit before the closing ones.)
                    let mut extra = 0;
                    while multiline && extra < 2 && self.eat(b'"') {
                        extra += 1;
                    }
                    return Some(match out {
                        None if extra == 0 => Object::from_str(last),
                        out => {
                            let mut s = out.unwrap_or_default();
                            s.push_str(last);
                            s.push_str(&"\"\""[..extra]);
                            Object::from_str(s)
                        }
                    });
                }
                b'\\' => {
                    let out = out.get_or_insert_default();
                    out.push_str(&self.src[start..self.pos]);
                    self.escape(multiline, out)?;
                    start = self.pos;
                }
                b'\n' if multiline => self.pos += 1,
                c if illegal(c) => return None,
                _ => self.pos += 1,
            }
        }
    }

    fn escape(&mut self, multiline: bool, out: &mut String) -> Option<()> {
        let c = *self.b.get(self.pos + 1)?;
        self.pos += 2;
        let (hex, plain) = match c {
            b' ' | b'\t' | b'\n' if multiline => {
                if c != b'\n' {
                    self.skip_ws();
                    if !self.eat(b'\n') {
                        return None;
                    }
                }
                while matches!(self.peek(), Some(b' ' | b'\t' | b'\n')) {
                    self.pos += 1;
                }
                return Some(());
            }
            b'u' => (4, '\0'),
            b'U' => (8, '\0'),
            b'b' => (0, '\u{8}'),
            b't' => (0, '\t'),
            b'n' => (0, '\n'),
            b'f' => (0, '\u{c}'),
            b'r' => (0, '\r'),
            b'"' => (0, '"'),
            b'\\' => (0, '\\'),
            _ => return None,
        };
        if hex == 0 {
            out.push(plain);
            return Some(());
        }
        let digits = self.b.get(self.pos..self.pos + hex)?;
        let mut v = 0u32;
        for &d in digits {
            v = v << 4 | char::from(d).to_digit(16)?;
        }
        self.pos += hex;
        let c = char::from_u32(v)?;
        out.push(c);
        Some(())
    }

    fn value(&mut self, depth: u32) -> Option<Object> {
        if depth > DEPTH {
            return None;
        }
        match self.peek()? {
            b'"' => {
                let multiline = self.at(b"\"\"\"");
                self.pos += if multiline { 3 } else { 1 };
                if multiline {
                    self.eat(b'\n');
                }
                self.basic(multiline)
            }
            b'\'' if self.at(b"'''") => {
                self.pos += 3;
                self.eat(b'\n');
                let rest = &self.b[self.pos..];
                let n = memchr::memmem::find(rest, b"'''")?;
                if rest[..n].iter().any(|&c| illegal(c) && c != b'\n') {
                    return None;
                }
                let start = self.pos;
                let mut end = start + n;
                self.pos = end + 3;
                // (The quotes before the closing ones belong to the text.)
                for _ in 0..2 {
                    end += usize::from(self.eat(b'\''));
                }
                Some(Object::from_str(&self.src[start..end]))
            }
            b'\'' => {
                self.pos += 1;
                self.literal().map(Object::from_str)
            }
            b't' if self.at(b"true") => {
                self.pos += 4;
                Some(Object::Bool(true))
            }
            b'f' if self.at(b"false") => {
                self.pos += 5;
                Some(Object::Bool(false))
            }
            b'[' => self.array(depth),
            b'{' => self.inline_table(depth),
            b'0'..=b'9' if self.is_date() || self.is_time(self.pos) => self.date_or_time(),
            _ => self.number(),
        }
    }

    fn array(&mut self, depth: u32) -> Option<Object> {
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_comments_and_array_ws()?;
            if self.eat(b']') {
                return Some(new_list(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_comments_and_array_ws()?;
            if !self.eat(b',') {
                return self.eat(b']').then(|| new_list(items));
            }
        }
    }

    fn inline_table(&mut self, depth: u32) -> Option<Object> {
        self.pos += 1;
        let out = new_dict();
        let mut flags = Flags::default();
        self.skip_ws();
        if self.eat(b'}') {
            return Some(Object::Dict(out));
        }
        loop {
            let (key, value) = self.pair(depth + 1)?;
            if flags.is(&key, FROZEN) {
                return None;
            }
            let (stem, parents) = key.split_last()?;
            let cont = nest(&out, parents, false)?;
            let freeze = matches!(value, Object::Dict(_) | Object::List(_));
            if cont
                .borrow_mut()
                .insert(DictKey(Object::Str(stem.clone())), value)
                .is_some()
            {
                return None;
            }
            self.skip_ws();
            if self.eat(b'}') {
                return Some(Object::Dict(out));
            }
            if !self.eat(b',') {
                return None;
            }
            if freeze {
                flags.set(&key, FROZEN, true);
            }
            self.skip_ws();
        }
    }

    /// Whether the bytes from `at` match `shape`, `d` standing for a digit.
    fn shaped(&self, at: usize, shape: &[u8]) -> bool {
        self.b.get(at..at + shape.len()).is_some_and(|b| {
            b.iter().zip(shape).all(|(&c, &s)| {
                if s == b'd' {
                    c.is_ascii_digit()
                } else {
                    c == s
                }
            })
        })
    }

    fn two(&self, at: usize) -> u8 {
        (self.b[at] - b'0') * 10 + (self.b[at + 1] - b'0')
    }

    fn is_date(&self) -> bool {
        self.shaped(self.pos, b"dddd-dd-dd")
            && matches!(self.two(self.pos + 5), 1..=12)
            && matches!(self.two(self.pos + 8), 1..=31)
    }

    fn is_time(&self, at: usize) -> bool {
        self.shaped(at, b"dd:dd:dd")
            && self.two(at) < 24
            && self.two(at + 3) < 60
            && self.two(at + 6) < 60
    }

    /// The end of the time at `at`, its fraction included.
    fn time_end(&self, at: usize) -> usize {
        let mut end = at + 8;
        if self.b.get(end) == Some(&b'.') && self.b.get(end + 1).is_some_and(u8::is_ascii_digit) {
            end += 1;
            while self.b.get(end).is_some_and(u8::is_ascii_digit) {
                end += 1;
            }
        }
        end
    }

    fn date_or_time(&mut self) -> Option<Object> {
        let start = self.pos;
        let end = if self.is_date() {
            let end = start + 10;
            if matches!(self.b.get(end), Some(b'T' | b't' | b' ')) && self.is_time(end + 1) {
                let end = self.time_end(end + 1);
                match self.b.get(end) {
                    Some(b'Z' | b'z') => end + 1,
                    Some(b'+' | b'-')
                        if self.shaped(end + 1, b"dd:dd")
                            && self.two(end + 1) < 24
                            && self.two(end + 4) < 60 =>
                    {
                        end + 6
                    }
                    _ => end,
                }
            } else {
                end
            }
        } else {
            self.time_end(start)
        };
        self.pos = end;
        let ptr = crate::vm_singletons::current_interpreter_ptr()?;
        // SAFETY: published by the enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        // (An impossible date raises again in the Python parser.)
        interp
            .call_object(
                self.date.clone(),
                &[Object::from_str(&self.src[start..end])],
                &[],
            )
            .ok()
    }

    /// Digits `ok` takes from `at` on, single underscores between them:
    /// the end, or `None` without a first digit.
    fn digits(&self, at: usize, ok: fn(u8) -> bool) -> Option<usize> {
        let digit = |i: usize| self.b.get(i).is_some_and(|&c| ok(c));
        if !digit(at) {
            return None;
        }
        let mut i = at + 1;
        loop {
            if digit(i) {
                i += 1;
            } else if self.b.get(i) == Some(&b'_') && digit(i + 1) {
                i += 2;
            } else {
                return Some(i);
            }
        }
    }

    fn number(&mut self) -> Option<Object> {
        let start = self.pos;
        let plain = |from: usize, to: usize| -> std::borrow::Cow<'a, str> {
            let text = &self.src[from..to];
            if text.contains('_') {
                std::borrow::Cow::Owned(text.replace('_', ""))
            } else {
                std::borrow::Cow::Borrowed(text)
            }
        };
        if self.at(b"0") {
            let (radix, ok): (u32, fn(u8) -> bool) = match self.b.get(start + 1) {
                Some(b'x') => (16, |c| c.is_ascii_hexdigit()),
                Some(b'o') => (8, |c| (b'0'..=b'7').contains(&c)),
                Some(b'b') => (2, |c| c == b'0' || c == b'1'),
                _ => (0, |_| false),
            };
            if radix != 0 {
                let end = self.digits(start + 2, ok)?;
                let v = i64::from_str_radix(&plain(start + 2, end), radix).ok()?;
                self.pos = end;
                return Some(Object::Int(v));
            }
        }
        let digits = start + usize::from(matches!(self.peek(), Some(b'+' | b'-')));
        for (text, value) in [(&b"inf"[..], f64::INFINITY), (b"nan", f64::NAN)] {
            if self.b[digits..].starts_with(text) {
                let negative = self.b[start] == b'-';
                self.pos = digits + 3;
                return Some(Object::Float(if negative { -value } else { value }));
            }
        }
        let whole = if self.b.get(digits) == Some(&b'0') {
            digits + 1
        } else {
            self.digits(digits, |c| c.is_ascii_digit())?
        };
        let mut end = whole;
        if self.b.get(end) == Some(&b'.') {
            if let Some(e) = self.digits(end + 1, |c| c.is_ascii_digit()) {
                end = e;
            }
        }
        if matches!(self.b.get(end), Some(b'e' | b'E')) {
            let signed = end + 1 + usize::from(matches!(self.b.get(end + 1), Some(b'+' | b'-')));
            if let Some(e) = self.digits(signed, |c| c.is_ascii_digit()) {
                end = e;
            }
        }
        let text = plain(start, end);
        let v = if end == whole {
            Object::Int(text.parse().ok()?)
        } else {
            Object::Float(text.parse().ok()?)
        };
        self.pos = end;
        Some(v)
    }
}
