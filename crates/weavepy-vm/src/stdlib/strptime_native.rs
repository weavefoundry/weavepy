//! `strptime` for the usual formats: `datetime.strptime`, `date.strptime`,
//! and `time.strptime`.
//!
//! `_strptime.py` turns a format into a regular expression and works a
//! date out of its groups. For formats made of the directives below, over
//! ASCII text, this finds the same match directly: each directive's
//! spellings are tried in the order the expression has them, so what
//! follows decides between them as it does there. Everything else
//! declines to the Python code, which also raises every error.

/// What a format's directives read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Parsed {
    pub(crate) year: i64,
    pub(crate) month: i64,
    pub(crate) day: i64,
    pub(crate) hour: i64,
    pub(crate) minute: i64,
    pub(crate) second: i64,
    pub(crate) micro: i64,
    /// Monday is 0, when a day's name was read.
    pub(crate) weekday: Option<i64>,
    /// Seconds east of UTC, when an offset was read.
    pub(crate) offset: Option<i64>,
}

#[derive(Clone, Copy)]
enum Tok {
    Lit(u8),
    Space,
    Dir(u8),
}

/// The most literals, runs of spaces, and directives a format may have.
const MAX: usize = 48;

const MONTHS: [&[u8]; 12] = [
    b"january",
    b"february",
    b"march",
    b"april",
    b"may",
    b"june",
    b"july",
    b"august",
    b"september",
    b"october",
    b"november",
    b"december",
];
const DAYS: [&[u8]; 7] = [
    b"monday",
    b"tuesday",
    b"wednesday",
    b"thursday",
    b"friday",
    b"saturday",
    b"sunday",
];

/// The date `text` spells in the format `format`, or `None` for the
/// Python code to parse.
pub(crate) fn parse(text: &str, format: &str) -> Option<Parsed> {
    let plain = |s: &str| s.bytes().all(|c| (b' '..=b'~').contains(&c));
    if !plain(text) || !plain(format) {
        return None;
    }
    let mut toks = [Tok::Space; MAX];
    let mut n = 0;
    let mut seen = 0u128;
    let mut put = |t: Tok| -> Option<()> {
        if let Tok::Dir(d) = t {
            // (A directive given twice is an error.)
            if seen & (1 << d) != 0 {
                return None;
            }
            seen |= 1 << d;
        }
        *toks.get_mut(n)? = t;
        n += 1;
        Some(())
    };
    let mut names = false;
    let mut f = format.bytes().peekable();
    while let Some(c) = f.next() {
        match c {
            b' ' => {
                while f.peek() == Some(&b' ') {
                    f.next();
                }
                put(Tok::Space)?;
            }
            // (Also matches another character.)
            b'\'' => return None,
            b'%' => match f.next()? {
                b'%' => put(Tok::Lit(b'%'))?,
                d @ (b'Y' | b'y' | b'm' | b'd' | b'H' | b'I' | b'M' | b'S' | b'f' | b'z') => {
                    put(Tok::Dir(d))?;
                }
                b'e' => put(Tok::Dir(b'd'))?,
                d @ (b'a' | b'A' | b'b' | b'B' | b'p') => {
                    names = true;
                    put(Tok::Dir(d))?;
                }
                d @ (b'T' | b'R') => {
                    put(Tok::Dir(b'H'))?;
                    put(Tok::Lit(b':'))?;
                    put(Tok::Dir(b'M'))?;
                    if d == b'T' {
                        put(Tok::Lit(b':'))?;
                        put(Tok::Dir(b'S'))?;
                    }
                }
                _ => return None,
            },
            c => put(Tok::Lit(c))?,
        }
    }
    let has = |d: u8| seen & (1 << d) != 0;
    // Two directives for one thing: which wins depends on their order.
    let twice = |a: u8, b: u8| has(a) && has(b);
    if twice(b'Y', b'y')
        || twice(b'm', b'b')
        || twice(b'm', b'B')
        || twice(b'b', b'B')
        || twice(b'a', b'A')
        || twice(b'H', b'I')
        // A day without a year: a warning is due.
        || has(b'd') && !has(b'Y') && !has(b'y')
        || names && !english()
    {
        return None;
    }
    let mut got = [0i64; 128];
    if step(&toks[..n], text.as_bytes(), &mut got)? != 0 {
        return None;
    }
    let or = |d: u8, other: i64| if has(d) { got[d as usize] } else { other };
    let year = if has(b'y') {
        let y = got[b'y' as usize];
        y + if y <= 68 { 2000 } else { 1900 }
    } else {
        or(b'Y', 1900)
    };
    let hour = if has(b'I') {
        let h = got[b'I' as usize] % 12;
        h + if has(b'p') && got[b'p' as usize] == 1 {
            12
        } else {
            0
        }
    } else {
        or(b'H', 0)
    };
    Some(Parsed {
        year,
        month: or(b'm', or(b'b', or(b'B', 1))),
        day: or(b'd', 1),
        hour,
        minute: or(b'M', 0),
        second: or(b'S', 0),
        micro: or(b'f', 0),
        weekday: if has(b'a') {
            Some(got[b'a' as usize])
        } else if has(b'A') {
            Some(got[b'A' as usize])
        } else {
            None
        },
        offset: has(b'z').then(|| got[b'z' as usize]),
    })
}

/// Whether the names of days and months are English.
fn english() -> bool {
    // SAFETY: with no locale given, this only reads the current one's name.
    let name = unsafe {
        let p = libc::setlocale(super::locale_mod::LC_TIME as _, std::ptr::null());
        if p.is_null() {
            return false;
        }
        std::ffi::CStr::from_ptr(p).to_bytes()
    };
    matches!(name, b"C" | b"POSIX") || name.starts_with(b"C.") || name.starts_with(b"en_US")
}

/// Match `toks` at the start of `text`: how much of `text` is left. `None`
/// when they don't match, or for the Python code to decide.
fn step(toks: &[Tok], text: &[u8], got: &mut [i64; 128]) -> Option<usize> {
    let Some((&tok, rest)) = toks.split_first() else {
        return Some(text.len());
    };
    match tok {
        Tok::Lit(c) => {
            if !text.first()?.eq_ignore_ascii_case(&c) {
                return None;
            }
            step(rest, &text[1..], got)
        }
        Tok::Space => {
            let run = text.iter().take_while(|&&c| c == b' ').count();
            (1..=run).rev().find_map(|n| step(rest, &text[n..], got))
        }
        Tok::Dir(d) => {
            // The spellings: how long each is, and its value.
            let mut ways = [(0usize, 0i64); 3];
            let digit = |i: usize| {
                text.get(i)
                    .filter(|c| c.is_ascii_digit())
                    .map(|c| i64::from(c - b'0'))
            };
            let two = || Some(digit(0)? * 10 + digit(1)?);
            let within = |v: Option<i64>, from: i64, to: i64| v.filter(|v| (from..=to).contains(v));
            match d {
                b'Y' => {
                    let v = two()? * 100 + digit(2)? * 10 + digit(3)?;
                    ways[0] = (4, v);
                }
                b'y' => ways[0] = (2, two()?),
                b'm' | b'd' | b'H' | b'I' | b'M' | b'S' => {
                    let (from, to) = match d {
                        b'm' | b'I' => (1, 12),
                        b'd' => (1, 31),
                        b'H' => (0, 23),
                        b'M' => (0, 59),
                        _ => (0, 61),
                    };
                    if let Some(v) = within(two(), from, to) {
                        ways[0] = (2, v);
                    }
                    if let Some(v) = within(digit(0), from, 9) {
                        ways[1] = (1, v);
                    }
                    if matches!(d, b'd' | b'H' | b'I') && text.first() == Some(&b' ') {
                        if let Some(v) = within(digit(1), from, 9) {
                            ways[2] = (2, v);
                        }
                    }
                }
                b'f' => {
                    let most = (0..6).take_while(|&i| digit(i).is_some()).count();
                    return (1..=most).rev().find_map(|n| {
                        let v = (0..6).fold(0, |v, i| {
                            v * 10 + if i < n { digit(i).unwrap_or(0) } else { 0 }
                        });
                        let left = step(rest, &text[n..], got)?;
                        got[d as usize] = v;
                        Some(left)
                    });
                }
                b'z' => {
                    if text.first() == Some(&b'Z') {
                        ways[0] = (1, 0);
                    } else {
                        let sign = match text.first()? {
                            b'+' => 1,
                            b'-' => -1,
                            _ => return None,
                        };
                        let hours = digit(1)? * 10 + digit(2)?;
                        let at = 3 + usize::from(text.get(3) == Some(&b':'));
                        let minutes = within(digit(at), 0, 5)? * 10 + digit(at + 1)?;
                        // (Seconds may follow, or seem to.)
                        let more = at + 2 + usize::from(text.get(at + 2) == Some(&b':'));
                        if within(digit(more), 0, 5).is_some() && digit(more + 1).is_some() {
                            return None;
                        }
                        ways[0] = (at + 2, sign * (hours * 3600 + minutes * 60));
                    }
                }
                b'p' => {
                    let v = match text.first()? {
                        b'a' | b'A' => 0,
                        b'p' | b'P' => 1,
                        _ => return None,
                    };
                    if !text.get(1)?.eq_ignore_ascii_case(&b'm') {
                        return None;
                    }
                    ways[0] = (2, v);
                }
                _ => {
                    let (names, first): (&[&[u8]], i64) = match d {
                        b'a' | b'A' => (&DAYS, 0),
                        _ => (&MONTHS, 1),
                    };
                    let short = matches!(d, b'a' | b'b');
                    let k = names.iter().position(|name| {
                        let name = if short { &name[..3] } else { name };
                        text.get(..name.len())
                            .is_some_and(|t| t.eq_ignore_ascii_case(name))
                    })?;
                    let len = if short { 3 } else { names[k].len() };
                    ways[0] = (len, k as i64 + first);
                }
            }
            ways.into_iter().filter(|w| w.0 != 0).find_map(|(n, v)| {
                let left = step(rest, text.get(n..)?, got)?;
                got[d as usize] = v;
                Some(left)
            })
        }
    }
}
