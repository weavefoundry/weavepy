//! The runtime object model.
//!
//! Every Python value at runtime is an [`Object`]. The enum is a
//! tagged union over the immortal singletons (None, bool, small int)
//! and `Rc<…>` handles for the rest. Cloning an [`Object`] copies
//! the small inline payload or bumps an `Rc`; it never deep-copies.
//!
//! This is a placeholder representation. Identity (`is`) is computed
//! by [`Object::is_same`] using `Rc::ptr_eq` for the heap variants
//! and value equality for the value-type variants. RFC 0002 will
//! replace this with a proper type-slot-based object model.

pub use crate::tuple_storage::{SharedTuple, TupleStorage};

use crate::cells::Cells;
use crate::shared_value::{SharedSlice, SharedStr, ThinArc};
use crate::sync::Rc;
use crate::sync::Weak;
use crate::sync::{Cell, RefCell};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::io::{Read, Write};

use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};
use weavepy_compiler::CodeObject;

use crate::error::{os_error, runtime_error, type_error, value_error, RuntimeError};
use crate::types::{PyInstance, TypeObject};

/// RFC 0025 compile-time gate: every `Object` variant — and therefore
/// the heap closure can cross OS thread boundaries via
/// `_thread.start_new_thread`. The proof is that the Rust compiler
/// successfully derives `Object: Send + Sync` from this assertion;
/// if any future variant introduces a non-`Send` payload (a raw
/// pointer, a `Box<dyn Fn>` without the bounds, a `std::cell::Cell`,
/// etc.), this assertion fails to compile.
const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_sync<T: Sync>() {}
    assert_send::<Object>();
    assert_sync::<Object>();
};

/// Push `b` as two lowercase hex digits.
#[inline]
pub(crate) fn push_hex_byte(out: &mut String, b: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(b >> 4)]));
    out.push(char::from(HEX[usize::from(b & 15)]));
}

/// The lowercase hex text of `bytes` (a digest's `hexdigest()`).
pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        push_hex_byte(&mut out, b);
    }
    out
}

/// Code-point length of a `str`: O(1) from the count memoised in the
/// string itself (see [`SharedStr::char_count`]). WeavePy stores `str` as
/// UTF-8, so the first count is a scan; scanners and tokenisers that ask
/// for the length of the same large string repeatedly stay linear.
#[inline]
pub(crate) fn str_char_len(s: &SharedStr) -> usize {
    SharedStr::char_count(s)
}

/// `s[index]` (a code-point index) as a `char`, `None` past the end (see
/// [`str_byte_offset`]).
pub(crate) fn str_char_at(s: &SharedStr, index: usize) -> Option<char> {
    let bytes = s.as_bytes();
    if SharedStr::char_count(s) == bytes.len() {
        return bytes.get(index).map(|&b| b as char);
    }
    s.get(str_byte_offset(s, index)?..)?.chars().next()
}

/// `s[index]` (a code-point index in range) as its one-character `str`,
/// found and made in one pass (see [`str_byte_offset`] and
/// [`Object::char_at_lead`]): the decoded character, built again into a
/// string, took three calls.
#[inline]
pub(crate) fn str_item_at(s: &SharedStr, index: usize) -> Option<Object> {
    let at = str_byte_offset(s, index)?;
    let lead = *s.as_bytes().get(at)?;
    Object::char_at_lead(s, at, lead).map(|(ch, _)| ch)
}

/// The byte offset of code point `index` of `s` (`s.len()` for the
/// index just past the end), `None` beyond that. A pure-ASCII string's
/// offsets are its indices; any other walks its UTF-8 from the nearest
/// place this thread knows in the string: its start, its end, the code
/// point of the last lookup (so a scanner stepping through non-ASCII
/// text, `src[pos]`, `src[start:pos]`, `pos += 1`, pays O(1) per step
/// rather than O(pos)), or, once a lookup has had to walk far, one of
/// the string's marks, the offset of every 64th code point, built then
/// (so an index anywhere in a long text is a walk of under 64 code
/// points, where `text[len(text) // 2]` and `text[-20:]` walked from the
/// start at every use). The walks step eight bytes at a time. The entry
/// holds a weak reference to its string, which keeps the allocation (and
/// so its address) from being reused while the entry names it; this
/// thread keeps the last two strings' entries.
#[inline]
pub(crate) fn str_byte_offset(s: &SharedStr, index: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let count = SharedStr::char_count(s);
    if count == bytes.len() || index == 0 {
        return (index <= bytes.len()).then_some(index);
    }
    if index >= count {
        return (index == count).then_some(bytes.len());
    }
    // (Next to either end: the walk costs less than finding the entry.)
    if index <= STR_NEAR {
        return Some(str_walk(bytes, 0, 0, index));
    }
    if count - index <= STR_NEAR {
        return Some(str_walk(bytes, count, bytes.len(), index));
    }
    str_byte_offset_far(s, index, count)
}

/// [`str_byte_offset`] away from both ends, through this thread's cursor
/// entry for `s` (`count` its code points), out of line.
#[inline(never)]
fn str_byte_offset_far(s: &SharedStr, index: usize, count: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    STR_CURSOR.with(|cell| {
        let mut slots = cell.borrow_mut();
        let cur = str_cursor_entry(&mut slots, s);
        // The nearest known place: the start, the end, the last lookup's.
        let (mut ci, mut bo, mut dist) = (0, 0, index);
        if count - index < dist {
            (ci, bo, dist) = (count, bytes.len(), count - index);
        }
        if cur.ci.abs_diff(index) < dist {
            (ci, bo, dist) = (cur.ci, cur.bo, cur.ci.abs_diff(index));
        }
        if dist > STR_FAR_WALK && cur.marks.is_none() && u32::try_from(bytes.len()).is_ok() {
            cur.marks = Some(str_marks(bytes, count));
        }
        if let Some(marks) = &cur.marks {
            let k = index / STR_MARK_EVERY;
            if index - k * STR_MARK_EVERY < dist {
                (ci, bo) = (k * STR_MARK_EVERY, marks[k] as usize);
            }
        }
        let bo = str_walk(bytes, ci, bo, index);
        cur.ci = index;
        cur.bo = bo;
        Some(bo)
    })
}

/// The code point that starts at byte offset `byte` of `s` (a character
/// boundary; the count for the end): [`str_byte_offset`]'s inverse, from
/// the same known places, the bytes between counted a word at a time (a
/// match's index in text past ASCII counted the whole prefix).
pub(crate) fn str_char_index(s: &SharedStr, byte: usize) -> usize {
    let bytes = s.as_bytes();
    let count = SharedStr::char_count(s);
    if count == bytes.len() || byte == 0 {
        return byte.min(bytes.len());
    }
    if byte >= bytes.len() {
        return count;
    }
    // (The code points starting in a run that begins and ends on
    // boundaries.)
    let starts = |from: usize, to: usize| -> usize {
        bytes[from..to]
            .iter()
            .filter(|&&b| b & 0xC0 != 0x80)
            .count()
    };
    STR_CURSOR.with(|cell| {
        let mut slots = cell.borrow_mut();
        let cur = str_cursor_entry(&mut slots, s);
        let (mut ci, mut bo, mut dist) = (0, 0, byte);
        if bytes.len() - byte < dist {
            (ci, bo, dist) = (count, bytes.len(), bytes.len() - byte);
        }
        if cur.bo.abs_diff(byte) < dist {
            (ci, bo, dist) = (cur.ci, cur.bo, cur.bo.abs_diff(byte));
        }
        if dist > 4 * STR_FAR_WALK && cur.marks.is_none() && u32::try_from(bytes.len()).is_ok() {
            cur.marks = Some(str_marks(bytes, count));
        }
        if let Some(marks) = &cur.marks {
            // (The last mark at or before `byte`; the first is 0.)
            let k = marks.partition_point(|&m| m as usize <= byte) - 1;
            if byte - marks[k] as usize <= dist {
                (ci, bo) = (k * STR_MARK_EVERY, marks[k] as usize);
            }
        }
        let ci = if bo <= byte {
            ci + starts(bo, byte)
        } else {
            ci - starts(byte, bo)
        };
        cur.ci = ci;
        cur.bo = byte;
        ci
    })
}

/// `s`'s entry in the thread's two, moved to the front (a new one, at
/// the string's start, in place of the older when neither names it).
fn str_cursor_entry<'a>(slots: &'a mut [Option<StrCursor>; 2], s: &SharedStr) -> &'a mut StrCursor {
    let addr = SharedStr::addr(s);
    if !matches!(&slots[0], Some(c) if c.s.addr() == addr) {
        if matches!(&slots[1], Some(c) if c.s.addr() == addr) {
            slots.swap(0, 1);
        } else {
            slots[1] = slots[0].take();
            slots[0] = None;
        }
    }
    slots[0].get_or_insert_with(|| StrCursor {
        s: SharedStr::downgrade(s),
        ci: 0,
        bo: 0,
        marks: None,
    })
}

/// The byte offsets of code points `start` and `stop` of `s` (`start <=
/// stop <= ` its count): a slice's ends. A short run's end is walked to
/// from its start, with one lookup of the entry for both.
pub(crate) fn str_byte_range(s: &SharedStr, start: usize, stop: usize) -> (usize, usize) {
    let bytes = s.as_bytes();
    let count = SharedStr::char_count(s);
    let from = str_byte_offset(s, start).unwrap_or(bytes.len());
    if stop <= start {
        return (from, from);
    }
    if stop >= count {
        return (from, bytes.len());
    }
    if count == bytes.len() {
        return (from, stop);
    }
    if stop - start <= 32 {
        return (from, str_walk(bytes, start, from, stop));
    }
    (from, str_byte_offset(s, stop).unwrap_or(bytes.len()))
}

/// `s[::-1]` of text past ASCII: its bytes copied last to first into the
/// new string's own allocation, then each code point's bytes, which that
/// left trail first, turned back round (the decoding iterator re-encoded
/// each character, 20 instructions apiece).
pub(crate) fn str_reversed(s: &SharedStr) -> SharedStr {
    let bytes = s.as_bytes();
    let len = bytes.len();
    // SAFETY: the fill writes all `len` bytes, the string's code points
    // each whole and once: valid UTF-8 of the same count.
    unsafe {
        SharedStr::build_unchecked(len, Some(SharedStr::char_count(s)), |out| {
            out.push_with(len, |buf| {
                const HIGH: u64 = 0x8080_8080_8080_8080;
                let src = bytes.as_ptr();
                let dst = buf.as_mut_ptr().cast::<u8>();
                // (Eight bytes a step, each word's order turned round.)
                let mut to = 0;
                while to + 8 <= len {
                    let w = std::ptr::read_unaligned(src.add(len - to - 8).cast::<u64>());
                    std::ptr::write_unaligned(dst.add(to).cast::<u64>(), w.swap_bytes());
                    to += 8;
                }
                while to < len {
                    *dst.add(to) = bytes[len - 1 - to];
                    to += 1;
                }
                // (Every byte is written: the buffer as bytes.) Each code
                // point past ASCII now stands with its lead last: turned
                // back round eight bytes a step where the window holds
                // only ASCII and two-byte characters (a continuation byte
                // then its lead, swapped by masks), a byte at a time where
                // it holds a wider one. A window always starts at a code
                // point's first byte in this order.
                let buf = std::slice::from_raw_parts_mut(dst, len);
                let mut at = 0;
                while at < len {
                    if at + 8 <= len {
                        let w = std::ptr::read_unaligned(buf.as_ptr().add(at).cast::<u64>());
                        let top = w & HIGH;
                        // (Byte marks: continuation bytes, `10xxxxxx`, and
                        // two-byte leads, `110xxxxx`; a pair is a
                        // continuation byte with such a lead next.)
                        let cont = top & !(w << 1);
                        let lead2 = top & (w << 1) & !(w << 2);
                        let pairs = cont & (lead2 >> 8);
                        let rest = cont & !pairs;
                        // (Only a continuation byte last may stand
                        // unpaired: its lead is in the next window, where
                        // it starts. Any other belongs to a wider
                        // character.)
                        if rest & !(1 << 63) == 0 {
                            let step = if rest == 0 { 8 } else { 7 };
                            let m = (pairs >> 7) * 0xFF;
                            let swapped = (w & !(m | (m << 8))) | ((w & m) << 8) | ((w >> 8) & m);
                            std::ptr::write_unaligned(
                                buf.as_mut_ptr().add(at).cast::<u64>(),
                                swapped,
                            );
                            at += step;
                            continue;
                        }
                    }
                    // (Up to the end of this window a byte at a time; a
                    // sequence may run past it.)
                    let stop = (at + 8).min(len);
                    while at < stop {
                        if buf[at] < 0x80 {
                            at += 1;
                            continue;
                        }
                        let mut lead = at;
                        while buf[lead] & 0xC0 == 0x80 {
                            lead += 1;
                        }
                        buf[at..=lead].reverse();
                        at = lead + 1;
                    }
                }
            });
        })
    }
}

/// `len` code points of `s` (text past ASCII), every `step`th from the
/// one at byte offset `from` (which the text holds): `s[a:b:step]` going
/// forward, its bytes copied a code point at a time.
pub(crate) fn str_stepped(s: &SharedStr, from: usize, step: usize, len: usize) -> SharedStr {
    let bytes = s.as_bytes();
    let mut out = vec![0u8; (bytes.len() - from).min(4 * len)];
    let mut to = 0;
    if step <= 8 {
        // One pass over the bytes: each start counts down to the next
        // code point taken, whose bytes are copied as they pass.
        let mut left = len;
        let mut until = 0;
        let mut taking = false;
        for &b in &bytes[from..] {
            if b & 0xC0 != 0x80 {
                taking = until == 0;
                if taking {
                    if left == 0 {
                        break;
                    }
                    left -= 1;
                    until = step;
                }
                until -= 1;
            }
            if taking {
                out[to] = b;
                to += 1;
            }
        }
    } else {
        let mut at = from;
        for k in 0..len {
            if k > 0 {
                // (Past the `step - 1` between: `at` starts the first.)
                at = str_walk(bytes, 0, at, step - 1);
            }
            let width = utf8_width(bytes[at]);
            out[to..to + width].copy_from_slice(&bytes[at..at + width]);
            to += width;
            at += width;
        }
    }
    // SAFETY: whole code points of valid UTF-8, `len` of them.
    SharedStr::with_count(unsafe { std::str::from_utf8_unchecked(&out[..to]) }, len)
}

/// One string's entry in [`STR_CURSOR`]: the code point and byte offset
/// of this thread's last lookup in it, and its marks once built (see
/// [`str_byte_offset`]).
struct StrCursor {
    s: crate::shared_value::WeakStr,
    ci: usize,
    bo: usize,
    marks: Option<Box<[u32]>>,
}

/// An index within this many code points of an end is walked to from it.
const STR_NEAR: usize = 24;

/// A mark for every this many code points.
const STR_MARK_EVERY: usize = 64;

/// A walk of more code points than this builds the string's marks.
const STR_FAR_WALK: usize = 256;

/// The byte offset of every [`STR_MARK_EVERY`]th code point of `bytes`
/// (UTF-8 of `count` code points, under 4 GiB), the first included.
fn str_marks(bytes: &[u8], count: usize) -> Box<[u32]> {
    let mut marks = Vec::with_capacity(count.div_ceil(STR_MARK_EVERY));
    let mut ci = 0usize;
    for (bo, &b) in bytes.iter().enumerate() {
        if b & 0xC0 != 0x80 {
            if ci.is_multiple_of(STR_MARK_EVERY) {
                marks.push(bo as u32);
            }
            ci += 1;
        }
    }
    marks.into_boxed_slice()
}

/// A string cursor's step (`for c in s`): the character at byte `index`
/// of `s`, `index` moved past it, or `None` at the end.
#[inline(always)]
pub(crate) fn str_cursor_step(s: &SharedStr, index: &mut usize) -> Option<Object> {
    let lead = *s.as_bytes().get(*index)?;
    let (ch, width) = Object::char_at_lead(s, *index, lead)?;
    *index += width;
    Some(ch)
}

/// The byte offset of code point `index` of `bytes` (valid UTF-8 holding
/// more than `index` code points, or exactly `index` when `bo` starts at
/// the end), walked from code point `ci` at byte offset `bo` (or the end:
/// the count and the length), eight bytes a step: a word's code points
/// are its bytes that aren't continuation bytes, and the one wanted is
/// picked out of the word that holds it by clearing the marks of those
/// before it (a byte at a time decoded each lead, 16 instructions a code
/// point). The last bytes short of a word go one at a time.
pub(crate) fn str_walk(bytes: &[u8], mut ci: usize, mut bo: usize, index: usize) -> usize {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    // (A mark, its top bit, for each byte of the eight at `at` that starts
    // a code point: any but `10xxxxxx`.)
    let starts = |at: usize| -> u64 {
        let mut word = [0u8; 8];
        word.copy_from_slice(&bytes[at..at + 8]);
        let w = u64::from_le_bytes(word);
        (!w | (w << 1)) & HIGH
    };
    // (How many marks: their bits summed into the top byte, where the
    // general count, with no instruction for it in the baseline, took
    // fifteen.)
    let count = |marks: u64| ((marks >> 7).wrapping_mul(0x0101_0101_0101_0101) >> 56) as usize;
    // (The byte of a word's `k`th mark, counted from 0.)
    let pick = |mut marks: u64, k: usize| -> usize {
        for _ in 0..k {
            marks &= marks - 1;
        }
        (marks.trailing_zeros() / 8) as usize
    };
    // Throughout, `ci` code points start before `bo`.
    if ci <= index {
        while bo + 8 <= bytes.len() {
            let marks = starts(bo);
            let n = count(marks);
            if ci + n > index {
                return bo + pick(marks, index - ci);
            }
            ci += n;
            bo += 8;
        }
        while bo < bytes.len() {
            if bytes[bo] & 0xC0 != 0x80 {
                if ci == index {
                    return bo;
                }
                ci += 1;
            }
            bo += 1;
        }
        bo
    } else {
        while bo >= 8 {
            let marks = starts(bo - 8);
            let n = count(marks);
            if ci - n <= index {
                return bo - 8 + pick(marks, index - (ci - n));
            }
            ci -= n;
            bo -= 8;
        }
        while bo > 0 {
            bo -= 1;
            if bytes[bo] & 0xC0 != 0x80 {
                ci -= 1;
                if ci == index {
                    return bo;
                }
            }
        }
        0
    }
}

thread_local! {
    /// [`str_byte_offset`]'s entries: this thread's last two strings.
    static STR_CURSOR: std::cell::RefCell<[Option<StrCursor>; 2]> =
        const { std::cell::RefCell::new([None, None]) };
}

/// Forget this thread's [`str_byte_offset`] entry if one names `s`, so a
/// sole owner can grow `s` in place (see `SharedStr::try_append`).
/// Returns whether it did.
pub(crate) fn release_str_cursor(s: &SharedStr) -> bool {
    STR_CURSOR
        .try_with(|cell| {
            let Ok(mut slots) = cell.try_borrow_mut() else {
                return false;
            };
            let mut found = false;
            for slot in slots.iter_mut() {
                if matches!(slot, Some(c) if c.s.addr() == SharedStr::addr(s)) {
                    *slot = None;
                    found = true;
                }
            }
            found
        })
        .unwrap_or(false)
}

/// The byte length of the UTF-8 sequence that `lead` starts.
#[inline]
pub(crate) fn utf8_width(lead: u8) -> usize {
    // (Three compares and no branch: a walk's every step runs this.)
    1 + usize::from(lead >= 0xC0) + usize::from(lead >= 0xE0) + usize::from(lead >= 0xF0)
}

/// A Python value as seen by the interpreter.
///
/// `repr(u8)` fixes the layout native code relies on (see `frame_jit`):
/// the variant's index in a tag byte at offset 0, and each payload at its
/// natural alignment after it (every payload is one word or smaller).
/// The scalars come first, so a tag below [`PLAIN_TAGS`] is one test for
/// "owns nothing". Every other variant holds one counted pointer in its second
/// word, addressing the strong count, which `Clone` and
/// [`Object::strong_word`] rely on.
#[repr(u8)]
pub enum Object {
    None,
    /// The "no value" marker for local-variable slots — CPython's NULL
    /// fast-local. Never a Python-visible value: `LOAD_FAST` raises
    /// `UnboundLocalError` on it, and the `f_locals` provider skips it
    /// (which is what lets a local explicitly bound to `None` remain
    /// visible — the two states must be distinguishable).
    Unbound,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// Arbitrary-precision integer (RFC 0019). Created on i64 overflow,
    /// large literals, or explicit `int.from_bytes(...)` /
    /// `int(...)` parsing of large strings. `Object::int_from_bigint`
    /// auto-demotes to `Int(i64)` when the value fits.
    Long(Rc<BigInt>),
    /// Complex number with rectangular components (RFC 0019).
    Complex(Rc<PyComplex>),
    Str(SharedStr),
    /// A `str` containing at least one lone surrogate (U+D800..U+DFFF), which
    /// Rust's `str`/UTF-8 cannot represent. Stored as a sequence of code
    /// points — each a Unicode scalar value *or* a lone surrogate. Produced by
    /// `chr(surrogate)`, `'\udxxx'` escapes, and `surrogateescape`/
    /// `surrogatepass` decoding; consumed by the surrogate-aware encoders,
    /// `os.fsencode`, and `repr`. The invariant ">= 1 lone surrogate" keeps it
    /// disjoint from [`Object::Str`]: the two never compare equal, and any
    /// operation whose result is pure UTF-8 canonicalises back to `Str` (see
    /// [`Object::str_from_codepoints`]). This is WeavePy's WTF-8 string arc
    /// (RFC 0040) — CPython stores lone surrogates natively, so PEP 383
    /// `surrogateescape` filenames, `surrogatepass`, and `chr(0xD800)` all
    /// round-trip.
    WStr(SharedSlice<u32>),
    Tuple(crate::object::SharedTuple),
    List(Rc<RefCell<Vec<Object>>>),
    Dict(Rc<RefCell<DictData>>),
    Range(Rc<Range>),
    Function(Rc<PyFunction>),
    Builtin(Rc<BuiltinFn>),
    BoundMethod(Rc<BoundMethod>),
    Code(Rc<CodeObject>),
    Cell(Rc<RefCell<Object>>),
    Iter(Rc<RefCell<PyIterator>>),
    Slice(Rc<PySlice>),
    Type(Rc<TypeObject>),
    Instance(Rc<PyInstance>),
    /// A loaded module (`Object::Module(Rc<PyModule>)`). Attribute
    /// access goes through `module.dict`. Introduced in RFC 0012.
    Module(Rc<PyModule>),
    /// A live generator object (RFC 0006). Holds a suspended frame
    /// shared via `Rc<RefCell<…>>` so it can be resumed by `next()`,
    /// `.send(v)`, `.throw(e)`, and `.close()`.
    Generator(Rc<PyGenerator>),
    /// A live coroutine object (PEP 492, RFC 0016) — the value
    /// returned from calling an `async def`. Reuses [`PyGenerator`]'s
    /// suspended-frame machinery; the variant tag distinguishes it
    /// for the awaitable protocol and `isinstance` checks.
    Coroutine(Rc<PyGenerator>),
    /// A live async-generator object (PEP 525, RFC 0016) — the value
    /// returned from calling an `async def` that contains `yield`.
    /// Consumable via `async for`.
    AsyncGenerator(Rc<PyGenerator>),
    /// Deferred awaitable produced by `agen.asend()` / `.athrow()` /
    /// `.aclose()` (PEP 525). Awaiting it applies the operation to the
    /// underlying async generator. See [`AsyncGenAwait`].
    AsyncGenAwait(Rc<AsyncGenAwait>),
    /// Immutable byte string `b"..."`.
    Bytes(SharedSlice<u8>),
    /// Mutable byte string `bytearray(...)`.
    ByteArray(Rc<RefCell<Vec<u8>>>),
    /// Mutable set `{1, 2, 3}` / `set(...)`. Backed by a
    /// [`crate::dictmap::SetMap`], a compact hash table of its keys.
    Set(Rc<RefCell<SetData>>),
    /// Immutable set `frozenset(...)`. Wrapped in [`FrozenSetObj`] so the
    /// CPython `so_hash` cache (frozensets are immutable, so their hash is
    /// computed once) rides along with the element storage.
    FrozenSet(Rc<FrozenSetObj>),
    /// File-like object — opened by `open()`, returned by
    /// `io.StringIO`/`io.BytesIO`, and the values behind
    /// `sys.stdin`/`stdout`/`stderr`.
    File(Rc<PyFile>),
    /// `@property` descriptor (RFC 0015). Resolves through the
    /// data-descriptor path on attribute access.
    Property(Rc<PyProperty>),
    /// `@staticmethod` descriptor (RFC 0015). Returns the wrapped
    /// callable unchanged when accessed via instance or class.
    StaticMethod(Rc<MethodWrapper>),
    /// `@classmethod` descriptor (RFC 0015). Returns a method bound
    /// to the class (not the instance) on access.
    ClassMethod(Rc<MethodWrapper>),
    /// Slot descriptor created by `__slots__` (RFC 0015). Stores a
    /// per-instance value under the slot's name in `__dict__`,
    /// enforcing the slot-list at the class level.
    SlotDescriptor(Rc<SlotDescriptor>),
    /// Python-visible frame object (RFC 0018). Created on demand by
    /// `sys._getframe`, the `traceback` module, and the unwind
    /// machinery. Holds the locals snapshot, globals reference, and
    /// the chain of outer frames.
    Frame(Rc<PyFrame>),
    /// Python-visible traceback object (RFC 0018). Built as
    /// exceptions propagate so user code can walk `tb_next` /
    /// `tb_frame` / `tb_lineno` like CPython.
    Traceback(Rc<PyTraceback>),
    /// Memory view over a bytes-like object (RFC 0023). Supports the
    /// buffer protocol minimum: indexing, slicing, `len`, `cast`,
    /// `tobytes`, `tolist`, `release`, `nbytes`, `format`, `itemsize`,
    /// `ndim`, `shape`, `strides`, `readonly`, `c_contiguous`,
    /// `f_contiguous`, `contiguous`.
    MemoryView(Rc<PyMemoryView>),
    /// A read-only mapping view (RFC 0023). Used by `cls.__dict__`,
    /// `module.__dict__` reads through `vars()`, and dataclass
    /// `__match_args__` exposure. Backed by a shared `DictData`
    /// reference; mutations through this view raise `TypeError`.
    MappingProxy(Rc<RefCell<DictData>>),
    /// An *object-backed* `mappingproxy` (RFC 0068 WS5). CPython's
    /// `types.MappingProxyType(mapping)` accepts any mapping object and
    /// delegates every operation to it — overridden methods on a dict
    /// subclass (`__missing__`, custom `keys`, …) show through the view
    /// (test_types.MappingProxyTests). Plain-`dict` proxies stay on the
    /// [`Object::MappingProxy`] fast path; this variant carries the
    /// wrapped mapping for everything else, and all protocol dispatch
    /// routes through the interpreter.
    MappingProxyObj(Rc<Object>),
    /// A view over `dict.keys() / .values() / .items()` (RFC 0023).
    /// Keeps a reference to the source dict so the view stays live
    /// across mutations, matching CPython's dict view semantics.
    DictView(Rc<PyDictView>),
    /// `types.SimpleNamespace` instance (RFC 0023). Used by
    /// `sys.implementation`, `argparse.Namespace`-shaped fixtures, and
    /// the conformance harness.
    SimpleNamespace(Rc<RefCell<DictData>>),
    /// Native lazy iterator adapter (RFC 0037) — an `itertools` object or
    /// a builtin `map`/`filter`/`zip`/`enumerate`, which CPython
    /// implements in C. Wraps an arbitrary VM iterable, so it
    /// is stepped by the *interpreter* (`Interpreter::iter_next`),
    /// never by `PyIterator::next_value`: advancing the source may
    /// resume a generator or call a user-defined `__next__`. Being
    /// native matters beyond speed — stepping adds no Python frame,
    /// which `traceback.walk_stack`'s hardcoded `f_back` hop count
    /// relies on.
    LazyIter(Rc<PyLazyIter>),
    /// A C-API `PyCapsule` (RFC 0029 / RFC 0045, wave 3).
    ///
    /// A capsule is a *cpyext* concept — pure-Python code never mints one —
    /// but it routinely lives in a place the VM owns: a module dict
    /// (`module._API`, the numpy `import_array()` idiom) or an attribute
    /// (`obj.__array_struct__`). The VM therefore must hold *some* value
    /// for it. This is that value: an opaque, identity-stable token whose
    /// payload the VM never interprets. The binary-ABI layer
    /// (`weavepy-capi`) owns the capsule's C storage and registers a free
    /// callback (via [`register_capsule_free`]) that runs when the last
    /// reference here drops. See [`PyCapsuleSoul`].
    Capsule(Rc<PyCapsuleSoul>),
    /// A "foreign" `PyObject` minted by a C extension itself (a numpy
    /// builtin function, a static `PyArray_Descr`, a module-defined type
    /// object, …) rather than by WeavePy's binary-ABI allocator. The VM
    /// holds it as an opaque, identity-stable proxy and routes every
    /// operation back through the cpyext bridge (RFC 0046, wave 4). See
    /// [`crate::foreign::PyForeignSoul`].
    Foreign(Rc<crate::foreign::PyForeignSoul>),
}

/// VM-side soul of a C-API `PyCapsule` (see [`Object::Capsule`]).
///
/// The capsule's real state (the wrapped `void*`, its name, context, and
/// destructor) lives in `weavepy-capi`'s heap-allocated capsule box. This
/// struct is only the VM's *handle* onto it, so a capsule can round-trip
/// `C -> VM (module dict / attribute) -> C` as the **same** pointer: the
/// cpyext layer retains the box while a soul is alive and hands the very
/// same pointer back out on each crossing.
///
/// `handle` is stored as a `usize` (not a pointer) on purpose: it keeps
/// `Object: Send + Sync` (the compile-time assertion above), matching the
/// faithful-instance-body hook. The VM never dereferences it.
#[derive(Debug)]
pub struct PyCapsuleSoul {
    /// Capsule name (e.g. `"_stockarray._ARRAY_API"`), used only for
    /// `repr`. A capsule may be unnamed, hence `Option`.
    pub name: Option<SharedStr>,
    /// Opaque handle owned by the cpyext layer (the retained capsule
    /// `PyObject*`, as an integer). Never dereferenced by the VM.
    pub handle: usize,
}

impl Drop for PyCapsuleSoul {
    fn drop(&mut self) {
        if let Some(free) = CAPSULE_FREE.get() {
            free(self.handle);
        }
    }
}

/// Free hook for a capsule's cpyext-side storage, registered by
/// `weavepy-capi` during interpreter init (the same additive-hook pattern
/// as [`crate::types::register_instance_body_free`]). Inert in a pure-VM
/// build, where no capsule is ever created.
static CAPSULE_FREE: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

/// Register the capsule free hook (RFC 0045, wave 3). Idempotent — a
/// second registration is ignored.
pub fn register_capsule_free(f: fn(usize)) {
    let _ = CAPSULE_FREE.set(f);
}

impl fmt::Debug for Object {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Object::None => write!(f, "None"),
            Object::Unbound => write!(f, "<unbound>"),
            Object::Bool(b) => write!(f, "{}", if *b { "True" } else { "False" }),
            Object::Int(i) => write!(f, "{i}"),
            Object::Long(b) => write!(f, "{b}"),
            Object::Complex(c) => write!(f, "complex({}, {})", c.real, c.imag),
            Object::Float(x) => write!(f, "{x}"),
            Object::Str(s) => write!(f, "{s:?}"),
            Object::WStr(cps) => write!(f, "WStr({} code points)", cps.len()),
            Object::Tuple(items) => f.debug_list().entries(items.iter()).finish(),
            Object::List(items) => f.debug_list().entries(items.borrow().iter()).finish(),
            Object::Dict(d) => {
                let d = d.borrow();
                let mut m = f.debug_map();
                for (k, v) in d.iter() {
                    m.entry(&k.0, v);
                }
                m.finish()
            }
            Object::Range(r) => write!(f, "range({}, {}, {})", r.start, r.stop, r.step),
            Object::Function(func) => write!(f, "<function {}>", func.name),
            Object::Builtin(b) => write!(
                f,
                "<built-in function {}>",
                crate::builtin_display_name(b.name)
            ),
            Object::BoundMethod(bm) => write!(f, "<bound method {:?}>", bm.function),
            Object::Code(c) => write!(f, "<code object {}>", c.name),
            Object::Cell(c) => f.debug_tuple("Cell").field(&c.borrow()).finish(),
            Object::Iter(_) => write!(f, "<iterator>"),
            Object::Slice(s) => write!(f, "slice({:?}, {:?}, {:?})", s.start, s.stop, s.step),
            Object::Type(t) => write!(f, "<class '{}'>", t.name),
            Object::Instance(i) => write!(f, "<{} object>", i.cls().name),
            Object::Module(m) => write!(f, "<module {:?}>", m.name),
            Object::Generator(g) => write!(f, "<generator object {}>", g.name().to_str()),
            Object::Coroutine(g) => write!(f, "<coroutine object {}>", g.name().to_str()),
            Object::AsyncGenerator(g) => {
                write!(f, "<async_generator object {}>", g.name().to_str())
            }
            Object::AsyncGenAwait(a) => write!(f, "<{} object>", a.kind.type_name()),
            Object::Bytes(b) => write!(f, "Bytes({})", b.len()),
            Object::ByteArray(b) => write!(f, "ByteArray({})", b.borrow().len()),
            Object::Set(s) => f.debug_set().entries(s.borrow().iter()).finish(),
            Object::FrozenSet(s) => f.debug_set().entries(s.iter()).finish(),
            Object::File(file) => write!(f, "<file {:?}>", file.name),
            Object::Property(_) => write!(f, "<property>"),
            Object::StaticMethod(inner) => write!(f, "<staticmethod {:?}>", inner.func()),
            Object::ClassMethod(inner) => write!(f, "<classmethod {:?}>", inner.func()),
            Object::SlotDescriptor(sd) => write!(f, "<slot {:?} of {:?}>", sd.name, sd.class_name),
            Object::Frame(fr) => write!(f, "<frame at 0x{:x}>", Rc::as_ptr(fr) as usize),
            Object::Traceback(tb) => {
                write!(f, "<traceback object at 0x{:x}>", Rc::as_ptr(tb) as usize)
            }
            Object::MemoryView(mv) => {
                let state = if mv.released.get() {
                    "released memory"
                } else {
                    "memory"
                };
                write!(f, "<{state} at 0x{:x}>", Rc::as_ptr(mv) as usize)
            }
            Object::MappingProxy(d) => {
                let d = d.borrow();
                let mut m = f.debug_map();
                for (k, v) in d.iter() {
                    m.entry(&k.0, v);
                }
                m.finish()
            }
            Object::MappingProxyObj(inner) => {
                write!(f, "mappingproxy({:?})", inner.as_ref())
            }
            Object::DictView(v) => write!(f, "<{} {:?}>", v.kind.type_name(), v),
            Object::SimpleNamespace(d) => {
                let d = d.borrow();
                let mut m = f.debug_struct("namespace");
                for (k, v) in d.iter() {
                    m.field(&k.0.to_str(), v);
                }
                m.finish()
            }
            Object::LazyIter(l) => write!(f, "<{} object>", l.type_name()),
            Object::Capsule(c) => match &c.name {
                Some(n) => write!(f, "<capsule object \"{n}\" at 0x{:x}>", c.handle),
                None => write!(f, "<capsule object NULL at 0x{:x}>", c.handle),
            },
            Object::Foreign(s) => write!(f, "<foreign {} at 0x{:x}>", s.type_name, s.ptr),
        }
    }
}

/// Internal payload for [`Object::Frame`]. Captures the live state
/// of a frame at the point the snapshot is materialised — the VM
/// updates [`PyFrame::lasti`] before any opcode that may inspect
/// frames so `frame.f_lineno` reads correctly.
pub struct PyFrame {
    pub code: Rc<CodeObject>,
    pub globals: Rc<RefCell<DictData>>,
    pub builtins: Rc<RefCell<DictData>>,
    /// Index of the current instruction inside [`Self::code`]. While the
    /// activation is live its shell's mirror is the current one (see
    /// [`Self::live`]): read through [`Self::lasti_now`] and write through
    /// [`Self::set_lasti`].
    pub lasti: Cell<u32>,
    /// The spine shell of this frame's activation while it is live, null
    /// otherwise. The dispatch loops keep the shell's `lasti` current at
    /// every point where code may look at the frame (each call, each
    /// out-of-line attribute load, each hand-back to the general loop),
    /// so a frame object reads it from there instead of making its
    /// activation sync the object instruction by instruction. Set when
    /// the shell takes the object, cleared when the shell leaves the
    /// spine or dies.
    pub(crate) live: std::sync::atomic::AtomicPtr<FrameShell>,
    /// The enclosing frame (the next-outer in the call stack), `None`
    /// for the module frame.
    pub back: RefCell<Option<Rc<PyFrame>>>,
    /// Lazy snapshot of the locals dict. Built on first access to
    /// `frame.f_locals`. Subsequent accesses see the cached dict;
    /// CPython does the same. The cached dict is *not* a live view —
    /// writes to it don't propagate back to the frame's `locals`
    /// array.
    pub locals_cache: RefCell<Option<Object>>,
    /// Cell storage shared with the executing frame (cellvars first,
    /// then freevars) — read by [`Self::compute_locals`] so
    /// `f_locals` honours cell variables. RFC 0058 replaced the
    /// per-call provider *closure* with these plain fields: the
    /// closure was a separate allocation capturing seven `Rc` clones
    /// on every Python call.
    pub cells: RefCell<Cells>,
    /// Class-body namespace (see `Frame::class_namespace`): when set,
    /// `f_locals` is this dict rather than a fast-locals snapshot.
    pub class_namespace: Option<Rc<RefCell<DictData>>>,
    /// PEP 3115 custom class-body mapping; takes precedence over
    /// [`Self::class_namespace`] for `f_locals`.
    pub class_namespace_obj: Option<Object>,
    /// Module/exec scope: `f_locals is f_globals`.
    pub is_module_scope: bool,
    /// Shared, mutable mirror of the running frame's `locals` array.
    /// The VM updates this between steps so `f_locals` reflects live
    /// state. `None` once the frame has returned.
    pub locals_mirror: RefCell<Option<Rc<RefCell<Vec<Object>>>>>,
    /// Per-frame trace function. Returned by `sys.settrace`'s hook
    /// (or by a previous per-frame trace), this callable receives
    /// subsequent `'line'` / `'return'` / `'exception'` events on
    /// the frame. `Object::None` disables tracing for the frame.
    pub trace: RefCell<Object>,
    /// Backlink to the generator/coroutine that owns this frame
    /// (weak — the frame must not keep its generator alive). Set by
    /// the VM when the snapshot is cached on a generator frame; lets
    /// `frame.clear()` tear down the suspended generator like
    /// CPython's `frame_clear`.
    pub gen_owner: RefCell<Option<crate::sync::Weak<PyGenerator>>>,
    /// Per-frame `f_lineno` override. Set alongside a validated
    /// [`Self::pending_jump`] so reads report the jump target until
    /// the dispatch loop applies it (RFC 0050); cleared on apply.
    pub override_lineno: crate::sync::RefCell<Option<u32>>,
    /// The trace event this frame is currently dispatching. CPython's
    /// `frame_setlineno` gates `f_lineno` assignment on the event kind
    /// (`'line'` and yield events allow jumps; `'call'`/`'return'`/
    /// `'exception'`/`'opcode'` refuse). Set/cleared by the
    /// `fire_*_event` dispatchers (RFC 0050).
    pub trace_event: Cell<crate::linejump::TraceEvent>,
    /// A validated pending line-jump: the `f_lineno` setter runs the
    /// legality analysis (`linejump::compute_jump`) and parks the plan
    /// here; the dispatch loop applies it to the live frame right
    /// after the trace callback returns (RFC 0050).
    pub pending_jump: crate::sync::RefCell<Option<crate::linejump::PendingJump>>,
    /// Most recently observed source line on this frame, used by
    /// the dispatcher to know when to fire a `'line'` event. `None`
    /// means "no line event has fired on this frame yet" — the
    /// next `step` will fire one.
    pub last_line: crate::sync::RefCell<Option<u32>>,
    /// Mirrors CPython's `frame.f_trace_lines`. When `true` (the
    /// default) the dispatcher fires `'line'` events; debuggers set it
    /// `false` to suppress them.
    pub trace_lines: Cell<bool>,
    /// Mirrors CPython's `frame.f_trace_opcodes`. When `true` the
    /// dispatcher fires an `'opcode'` event before every instruction
    /// (used by `bdb`/`pdb` instruction stepping). Defaults to `false`.
    pub trace_opcodes: Cell<bool>,
    /// Count of live activations of this frame across *all*
    /// interpreter call stacks. Incremented on push, decremented on
    /// pop. `frame.clear()` consults it so a frame executing on a
    /// different OS thread (its `Rc` handed across via a traceback,
    /// `sys._current_frames()`, …) is refused like CPython's
    /// "cannot clear an executing frame" — the caller's own
    /// `frame_stack` can't see other threads' activations.
    pub on_stack: Cell<u32>,
    /// PEP 667 `f_extra_locals`: keys stored *through* the
    /// `FrameLocalsProxy` that don't name a fast local (including
    /// non-string keys). Created lazily on first such store —
    /// `test_frame.test_delete` distinguishes "before f_extra_locals
    /// is created". RFC 0060.
    pub extra_locals: RefCell<Option<Rc<RefCell<DictData>>>>,
    /// Set by `frame.clear()`: the frame's references are gone, so
    /// `f_locals` must present an empty mapping even though the cell
    /// vector (shared with closures) still holds values. Mirrors
    /// CPython clearing the cell slots out of `f_localsplus` while
    /// the cell objects live on in the closures that captured them.
    pub cleared: Cell<bool>,
    /// `f_back` while it is still a live activation nobody has looked at:
    /// a frame object materialized as its activation leaves the spine
    /// (for a traceback entry that outlives it) links its caller lazily,
    /// so the caller's own frame object is built only if `f_back` is read
    /// or the caller leaves the spine while this link lives. Resolved
    /// into [`Self::back`] by [`Self::back_frame`].
    pub(crate) lazy_back: RefCell<Option<LazyShellRef>>,
}

impl PyFrame {
    /// `f_back`, materializing a lazy link (see [`Self::lazy_back`]).
    pub fn back_frame(&self) -> Option<Rc<PyFrame>> {
        let shell = match self.lazy_back.borrow().as_ref() {
            None => return self.back.borrow().clone(),
            Some(lazy) => lazy.0.clone(),
        };
        let py = materialize_shell(&shell);
        *self.back.borrow_mut() = Some(py.clone());
        *self.lazy_back.borrow_mut() = None;
        Some(py)
    }

    /// `f_back` for the collector: what [`Self::back_frame`] gives, unless
    /// the caller is still running and nobody has looked at it.
    pub(crate) fn back_if_ready(&self) -> Option<Rc<PyFrame>> {
        let shell = match self.lazy_back.try_borrow().ok()?.as_ref() {
            None => return self.back.try_borrow().ok()?.clone(),
            Some(lazy) => lazy.0.clone(),
        };
        let py = shell.settled_frame()?;
        *self.back.borrow_mut() = Some(py.clone());
        *self.lazy_back.borrow_mut() = None;
        Some(py)
    }

    /// Replace `f_back` (dropping any lazy link).
    pub fn set_back(&self, back: Option<Rc<PyFrame>>) {
        *self.back.borrow_mut() = back;
        if self.lazy_back.borrow().is_some() {
            *self.lazy_back.borrow_mut() = None;
        }
    }
}

impl fmt::Debug for PyFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "<frame code={:?} lineno={}>",
            self.code.name,
            self.current_lineno()
        )
    }
}

impl PyFrame {
    /// Release the values this frame object holds, in the order a finished
    /// frame releases them (see
    /// [`crate::frame_slots::release_cells_and_locals`]): the locals' live
    /// storage and the cells, then a snapshot the frame took ownership of as
    /// it returned, the last entry first. (The snapshot lists the locals,
    /// then the cells that aren't arguments and the free variables, as a
    /// frame's slots are laid out; it holds the cells' values, so the cells
    /// can go first.) Storage or a snapshot something else also holds is left
    /// to its other holder, unless `shared_too` (`frame.clear()`) empties it
    /// in place for everyone.
    pub(crate) fn release_held_values(&self, shared_too: bool) {
        let mut cells = self.cells.replace(Cells::none().clone());
        let mirror = self.locals_mirror.borrow().clone();
        if let Some(mirror) = mirror {
            // (This clone and the object's handle.)
            if shared_too || Rc::strong_count(&mirror) == 2 {
                // Out of the cell first: no borrow is held while they go.
                let mut values = mirror.try_borrow_mut().map(|mut v| std::mem::take(&mut *v));
                if let Ok(values) = &mut values {
                    crate::frame_slots::release_cells_and_locals(&self.code, &mut cells, values);
                }
            }
        }
        drop(cells);
        let cache = self.locals_cache.borrow().clone();
        if let Some(Object::Dict(d)) = cache {
            // (This clone and the object's handle.)
            if shared_too || Rc::strong_count(&d) == 2 {
                loop {
                    // (Bound first: the borrow ends before the entry goes.)
                    let entry = d.borrow_mut().pop();
                    if entry.is_none() {
                        break;
                    }
                }
            }
        }
    }
}

impl Drop for PyFrame {
    fn drop(&mut self) {
        // A dead frame's locals die with its frame object, and CPython's
        // `frame_dealloc` releases them from the top of the value stack
        // down, before `f_back`: finalizers observe that order (the
        // innermost frame of a dropped traceback frees its last local
        // first).
        self.release_held_values(false);
        // Iteratively tear down the `back` chain. A plain recursive drop
        // would drop this frame's `back` Arc, whose own drop drops the
        // *next* frame's `back`, and so on — one native stack frame per
        // link. A deep traceback that pins the whole call chain (e.g. a
        // `RecursionError` raised ~1000 frames down) then overflows the
        // native stack and `abort()`s the process the moment the
        // exception is finally released. Walking the list here keeps
        // teardown O(depth) in heap but O(1) in native stack: each frame
        // we unwrap has its own `back` detached *before* it falls out of
        // scope, so its Drop sees an empty chain and never recurses.
        let mut link = self.back.borrow_mut().take();
        while let Some(frame) = link {
            match Rc::try_unwrap(frame) {
                Ok(inner) => link = inner.back.borrow_mut().take(),
                // Still referenced elsewhere (an alive generator frame, a
                // retained `f_back`): that owner keeps the tail alive.
                Err(_) => break,
            }
        }
    }
}

impl PyFrame {
    pub fn current_lineno(&self) -> u32 {
        if let Some(v) = self.override_lineno.get() {
            return v;
        }
        let pc = self.lasti_now() as usize;
        self.code.linetable.get(pc).copied().unwrap_or(0)
    }

    /// The current instruction index: the live shell's mirror while the
    /// activation runs (see [`Self::live`]), unless a trace function's
    /// line jump or `f_lineno` override owns the value.
    pub fn lasti_now(&self) -> u32 {
        let live = self.live.load(std::sync::atomic::Ordering::Relaxed);
        // (A pending jump always comes with its line override.)
        if !live.is_null() && self.override_lineno.get().is_none() {
            // SAFETY: a linked shell is alive: the link is cleared when the
            // shell leaves its spine and again when it is dropped.
            let at = unsafe { (*live).lasti.load(std::sync::atomic::Ordering::Relaxed) };
            self.lasti.set(at);
            return at;
        }
        self.lasti.get()
    }

    /// The offset of the current instruction as CPython counts it:
    /// `f_lasti`.
    pub fn c_lasti(&self) -> u32 {
        self.code.cpython_lasti(self.lasti_now())
    }

    /// Set the current instruction index, in the live shell's mirror too.
    pub fn set_lasti(&self, at: u32) {
        self.lasti.set(at);
        let live = self.live.load(std::sync::atomic::Ordering::Relaxed);
        if !live.is_null() {
            // SAFETY: as in `lasti_now`.
            unsafe {
                (*live)
                    .lasti
                    .store(at, std::sync::atomic::Ordering::Relaxed)
            };
        }
    }

    /// Settle the frame as its activation leaves the spine on `shell`:
    /// the shell's last instruction becomes the object's own.
    pub(crate) fn unlink_live(&self, shell: &FrameShell) {
        if std::ptr::eq(self.live.load(std::sync::atomic::Ordering::Relaxed), shell) {
            shell.refresh_materialized(self);
            self.live
                .store(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Compute a fresh locals mapping from the live frame state —
    /// the class/module namespace itself for those scopes, or a
    /// fast-locals snapshot dict for function scopes. This replaces
    /// the RFC 0047 per-call provider closure (RFC 0058): same
    /// logic, but reading plain fields instead of captured clones.
    /// Returns `None` when the live mirror has been severed (the
    /// frame returned and ownership was not taken).
    pub fn compute_locals(&self) -> Option<Object> {
        // For module / class bodies the user-visible locals are the
        // corresponding namespace dict (class_ns when set, otherwise
        // globals). PEP 3115 custom class namespaces hand back the
        // live mapping object itself, exactly as CPython does.
        if let Some(ns_obj) = self.class_namespace_obj.as_ref() {
            return Some(ns_obj.clone());
        }
        if let Some(ns) = self.class_namespace.as_ref() {
            return Some(Object::Dict(ns.clone()));
        }
        if self.is_module_scope {
            return Some(Object::Dict(self.globals.clone()));
        }
        // A cleared frame holds no references: report an empty mapping
        // even though the (closure-shared) cells still carry values.
        if self.cleared.get() {
            return Some(Object::new_dict());
        }
        let mirror = self.locals_mirror.borrow().clone()?;
        let mut d = function_locals(&self.code, &mirror.borrow(), &self.cells.borrow());
        // PEP 667: keys stored through the FrameLocalsProxy that don't
        // name a fast local land in `f_extra_locals` and are part of
        // every snapshot (`locals()`, `PyEval_GetFrameLocals`).
        if let Some(extra) = self.extra_locals.borrow().as_ref() {
            for (k, v) in extra.borrow().iter() {
                d.insert(k.clone(), v.clone());
            }
        }
        Some(crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
            d,
        )))))
    }

    /// All user-visible fast-local names for this frame, in CPython's
    /// `co_localsplusnames` order (varnames, then cellvars, then
    /// freevars) without duplicates or compiler temporaries
    /// (`.retval0`-style dot names). RFC 0060 — enumeration base for
    /// the PEP 667 `FrameLocalsProxy`.
    pub fn fast_names(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for name in self
            .code
            .varnames
            .iter()
            .chain(self.code.cellvars.iter())
            .chain(self.code.freevars.iter())
        {
            if name.starts_with('.') || out.iter().any(|n| n == name) {
                continue;
            }
            out.push(name.to_string());
        }
        out
    }

    /// Whether `name` names a fast local (bound or not) of this frame.
    /// Dot-names (a genexpr's `.0` argument, compiler temporaries) are
    /// included: CPython's `FrameLocalsProxy` reads/writes them by key
    /// even though they never appear in the enumeration
    /// (`test_generators.test_modify_f_locals` replaces `.0`).
    pub fn has_fast(&self, name: &str) -> bool {
        self.code.varnames.iter().any(|n| n == name)
            || self.code.cellvars.iter().any(|n| n == name)
            || self.code.freevars.iter().any(|n| n == name)
    }

    /// Read a fast local by name, cell-aware. `None` when the name is
    /// not a fast local of this frame or the slot is unbound (never
    /// assigned, `del`eted, or wiped by `frame.clear()`).
    pub fn fast_get(&self, name: &str) -> Option<Object> {
        if self.cleared.get() {
            return None;
        }
        // Cell variables (cellvars + freevars) live in the cell; the
        // fast slot for a captured argument is Unbound after entry.
        if let Some(idx) = self
            .code
            .cellvars
            .iter()
            .chain(self.code.freevars.iter())
            .position(|n| n == name)
        {
            if let Some(slot) = self.comprehension_slot(name) {
                return self
                    .locals_mirror
                    .borrow()
                    .as_ref()
                    .and_then(|m| m.borrow().get(slot).cloned());
            }
            let v = self.cells.borrow().get(idx)?.borrow().clone();
            return match v {
                Object::Unbound => None,
                other => Some(other),
            };
        }
        let slot = self.code.varnames.iter().position(|n| n == name)?;
        if let Some(mirror) = self.locals_mirror.borrow().as_ref() {
            return match mirror.borrow().get(slot) {
                Some(Object::Unbound) | None => None,
                Some(other) => Some(other.clone()),
            };
        }
        // Mirror severed (the frame returned and `take_ownership`
        // froze a snapshot): serve reads from that snapshot.
        if let Some(Object::Dict(d)) = self.locals_cache.borrow().as_ref() {
            return d.borrow().get(&StrKey(name)).cloned();
        }
        None
    }

    /// The local slot of the cell variable `name` while a comprehension
    /// compiled in place runs whose variable has the same name: the slot
    /// holds a value only then.
    fn comprehension_slot(&self, name: &str) -> Option<usize> {
        let slot = self.code.varnames.iter().position(|n| n == name)?;
        let mirror = self.locals_mirror.borrow();
        let held = mirror.as_ref()?.borrow();
        (!matches!(held.get(slot)?, Object::Unbound)).then_some(slot)
    }

    /// Write a fast local by name, cell-aware. Returns `false` when
    /// `name` is not a writable fast local of this frame (the caller
    /// stores it in `f_extra_locals` instead).
    pub fn fast_set(&self, name: &str, value: Object) -> bool {
        if self.cleared.get() {
            return false;
        }
        if let Some(idx) = self
            .code
            .cellvars
            .iter()
            .chain(self.code.freevars.iter())
            .position(|n| n == name)
        {
            if let Some(slot) = self.comprehension_slot(name) {
                if let Some(m) = self.locals_mirror.borrow().as_ref() {
                    m.borrow_mut()[slot] = value;
                }
                return true;
            }
            if let Some(cell) = self.cells.borrow().get(idx) {
                *cell.borrow_mut() = value;
                return true;
            }
            return false;
        }
        let Some(slot) = self.code.varnames.iter().position(|n| n == name) else {
            return false;
        };
        if let Some(mirror) = self.locals_mirror.borrow().as_ref() {
            let mut m = mirror.borrow_mut();
            if slot < m.len() {
                m[slot] = value;
                return true;
            }
            return false;
        }
        if let Some(Object::Dict(d)) = self.locals_cache.borrow().as_ref() {
            d.borrow_mut()
                .insert(DictKey(Object::from_str(name)), value);
            return true;
        }
        false
    }

    /// The `f_extra_locals` dict, creating it when `create` is set.
    pub fn extra_locals_dict(&self, create: bool) -> Option<Rc<RefCell<DictData>>> {
        if let Some(d) = self.extra_locals.borrow().as_ref() {
            return Some(d.clone());
        }
        if !create {
            return None;
        }
        let d = Rc::new(RefCell::new(DictData::default()));
        *self.extra_locals.borrow_mut() = Some(d.clone());
        Some(d)
    }

    /// Materialise the locals dict, caching the result. Subsequent
    /// calls return the same dict object so `id(frame.f_locals)` is
    /// stable.
    pub fn locals(&self) -> Object {
        if self.locals_cache.borrow().is_some() {
            self.refresh_locals();
            if let Some(v) = self.locals_cache.borrow().as_ref() {
                return v.clone();
            }
        }
        let dict = self.compute_locals().unwrap_or_else(Object::new_dict);
        *self.locals_cache.borrow_mut() = Some(dict.clone());
        dict
    }

    /// Is this a non-optimized (module / class / exec) scope, i.e. one
    /// whose names live in a namespace mapping instead of fast slots?
    pub fn is_unoptimized_scope(&self) -> bool {
        self.is_module_scope || self.class_namespace.is_some() || self.class_namespace_obj.is_some()
    }

    /// PEP 709: a *non-optimized* frame currently holding a bound fast
    /// local. Only inlined comprehensions give module/exec frames fast
    /// slots (their iteration variables — CPython's "hidden" fast
    /// locals), and only while the loop runs (LOAD_FAST_AND_CLEAR
    /// unbinds them on exit). While true, `locals()` / `f_locals` must
    /// expose the hidden names (test_listcomps scope='module').
    pub fn has_live_hidden_locals(&self) -> bool {
        if !self.is_unoptimized_scope() || self.cleared.get() {
            return false;
        }
        let mirror = self.locals_mirror.borrow().clone();
        let Some(mirror) = mirror else {
            return false;
        };
        let m = mirror.borrow();
        self.code
            .varnames
            .iter()
            .zip(m.iter())
            .any(|(n, v)| !n.starts_with('.') && !matches!(v, Object::Unbound))
    }

    /// The dict backing this non-optimized frame's namespace (module
    /// globals or a plain-dict class/exec namespace); `None` for
    /// optimized frames and custom mapping namespaces.
    fn namespace_dict(&self) -> Option<Rc<RefCell<DictData>>> {
        if self.class_namespace_obj.is_some() {
            return None;
        }
        if let Some(ns) = self.class_namespace.as_ref() {
            return Some(ns.clone());
        }
        if self.is_module_scope {
            return Some(self.globals.clone());
        }
        None
    }

    /// The `locals()` builtin, PEP 667 split: function (optimized)
    /// scopes return an *independent snapshot* per call — mutating it
    /// never affects the frame, and later calls return new dicts
    /// (test_patma_204: `out = locals(); del out["w"]`). Module, class,
    /// and exec scopes return the live namespace itself — except while
    /// an inlined comprehension's hidden fast locals are live, when
    /// CPython's `_PyEval_GetFrameLocals` dict-ifies the frame's
    /// `FrameLocalsProxy`: a fresh snapshot of the namespace with the
    /// bound hidden names merged over it (test_listcomps
    /// `locals()["x"]` at module scope). The identity-stable
    /// [`Self::locals`] cache stays reserved for `frame.f_locals`.
    pub fn locals_snapshot(&self) -> Object {
        if self.has_live_hidden_locals() {
            if let Some(ns) = self.namespace_dict() {
                let mut d = ns.borrow().clone();
                if let Some(mirror) = self.locals_mirror.borrow().as_ref() {
                    for (name, value) in self.code.varnames.iter().zip(mirror.borrow().iter()) {
                        if !name.starts_with('.') && !matches!(value, Object::Unbound) {
                            d.insert(DictKey(Object::from_str(name.clone())), value.clone());
                        }
                    }
                }
                return crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(d))));
            }
        }
        match self.compute_locals() {
            Some(dict) => dict,
            None => self.locals(),
        }
    }

    /// Refresh the materialised `f_locals` dict *in place*, keeping
    /// its identity stable (PEP 667: a handle obtained earlier
    /// observes later execution of the frame). Frame names are
    /// rewritten from the live state; user-added extra keys are
    /// preserved.
    pub fn refresh_locals(&self) {
        let cached = self.locals_cache.borrow().clone();
        let Some(Object::Dict(cached_rc)) = cached else {
            return;
        };
        let Some(Object::Dict(fresh_rc)) = self.compute_locals() else {
            return;
        };
        // Module/class scopes hand back the namespace dict itself —
        // already live, nothing to merge.
        if Rc::ptr_eq(&cached_rc, &fresh_rc) {
            return;
        }
        // (A snapshot of its own, which nothing else holds.)
        let mut out = std::mem::take(&mut *fresh_rc.borrow_mut());
        {
            let old = cached_rc.borrow();
            for (k, v) in old.iter() {
                let is_frame_name = match &k.0 {
                    Object::Str(s) => {
                        let name = s.as_ref();
                        self.code.varnames.iter().any(|n| n == name)
                            || self.code.cellvars.iter().any(|n| n == name)
                            || self.code.freevars.iter().any(|n| n == name)
                    }
                    _ => false,
                };
                if !is_frame_name && !out.contains_key(k) {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        *cached_rc.borrow_mut() = out;
    }

    /// Bring the materialised snapshot (if any) up to date with the
    /// frame's live state. Used by the VM after the frame has executed
    /// enough to make the cached contents stale (function entry,
    /// generator resume). The dict's identity is preserved.
    pub fn invalidate_locals(&self) {
        self.refresh_locals();
    }

    /// CPython `take_ownership`: when a frame returns but its frame object
    /// outlives the activation (a live traceback or an explicit
    /// `sys._getframe`/`gi_frame` handle still references it), the
    /// running fast-locals are *moved into* the frame object so
    /// `frame.f_locals` stays readable for as long as that reference
    /// lives (`traceback.TracebackException(..., capture_locals=True)`).
    ///
    /// We materialise the current live mirror into the `f_locals` cache,
    /// then sever the live mirror/provider so the cache is the
    /// authoritative, stable snapshot. The cache pins only what the frame
    /// genuinely captured and dies together with the frame object — so a
    /// frame referenced only by the (about-to-be-dropped) call stack, or
    /// by garbage, is *not* given ownership (the caller keeps clearing the
    /// mirror there) and prompt refcount finalization is preserved.
    pub fn take_ownership_of_locals(&self) {
        let Some(dict) = self.compute_locals() else {
            // Already detached: nothing to own.
            return;
        };
        // What the frame holds may lead back to it: a traceback or an
        // exception kept in a local variable, or the frame itself. (A
        // module's namespace isn't the frame's own.)
        if !self.is_module_scope {
            crate::gc_trace::track_built(&dict);
        }
        *self.locals_cache.borrow_mut() = Some(dict);
        // Sever the live link: future reads return the frozen snapshot
        // (`refresh_locals` early-returns once the mirror is `None`),
        // and dropping the mirror releases the frame's share of the
        // locals storage.
        *self.locals_mirror.borrow_mut() = None;
    }
}

/// RFC 0058 (WS2) — one entry of the interpreter's Python-visible
/// call-stack spine.
///
/// Pushing a call used to construct a full [`PyFrame`] (17 fields, a
/// provider closure, and an eagerly linked `back` chain) for every
/// activation, though almost no call is ever introspected. A shell
/// carries just the cheap `Rc` handles needed to *materialise* the
/// real `PyFrame` on demand — `sys._getframe`, tracing, traceback
/// capture, `gi_frame` — plus a relaxed-atomic `lasti` mirror the
/// dispatch loop keeps current.
///
/// Invariants:
///
/// - `materialized` frames obtained through [`materialize_stack_at`]
///   have their `back` chain linked for everything below them at the
///   moment of the call. Callers cannot change while a frame is on
///   the stack, so the chain stays correct for the frame's lifetime.
/// - A shell pushed with a pre-materialised frame (generator resume)
///   may carry a stale/None `back` until the next walk refreshes it;
///   direct `f_back` reads on the current thread route through the
///   walk (see the `f_back` attribute handler).
#[derive(Debug)]
pub struct FrameShell {
    pub code: FrameSlot<Rc<CodeObject>>,
    pub locals: FrameSlot<Rc<RefCell<Vec<Object>>>>,
    pub cells: FrameSlot<Cells>,
    pub globals: FrameSlot<Rc<RefCell<DictData>>>,
    pub builtins: FrameSlot<Rc<RefCell<DictData>>>,
    /// Mapping-object `__builtins__` (see `Frame::builtins_obj`) — a
    /// sandboxed exec/eval frame resolves builtin names by item access
    /// on this object; `_PyEval_GetBuiltin`-style helpers (e.g.
    /// `iterator.__reduce__`) must consult it too.
    pub builtins_obj: Option<Object>,
    pub class_namespace: Option<Rc<RefCell<DictData>>>,
    pub class_namespace_obj: Option<Object>,
    /// Generator/coroutine/async-generator frame?
    pub is_gen: bool,
    /// Backlink to the owning generator, when this activation is a
    /// generator resume (lets `gi_frame` find the executing frame).
    pub gen_owner: RefCell<Option<crate::sync::Weak<PyGenerator>>>,
    /// Live mirror of the executing frame's `pc`, stored relaxed by
    /// the dispatch loop each instruction so materialisation at any
    /// point reports the correct `f_lineno`.
    pub lasti: std::sync::atomic::AtomicU32,
    /// Fast gate for [`Self::materialized`]: one relaxed load tells
    /// the dispatch loop whether it must also sync the materialised
    /// frame's `lasti` cell each instruction.
    pub has_materialized: std::sync::atomic::AtomicBool,
    /// The real Python frame object, once someone asked for it.
    pub materialized: RefCell<Option<Rc<PyFrame>>>,
    /// Live traceback entries that recorded this activation without
    /// materializing it (see `PyTraceback::new_lazy`). The pop
    /// materializes a shell that still has some, unless the activation
    /// departs (see [`Self::depart`]). Zero for a parked shell.
    pub tb_refs: std::sync::atomic::AtomicU32,
    /// Whether an exception ended the activation while lazy references to
    /// it lived, and its caller (see [`Self::depart`]).
    pub(crate) departed: Departed,
}

/// [`FrameShell::departed`].
#[derive(Debug, Default)]
pub(crate) struct Departed {
    flag: std::sync::atomic::AtomicBool,
    back: RefCell<DepartedBack>,
}

/// A departed activation's caller, for its frame object's `f_back` (see
/// [`FrameShell::depart`]).
#[derive(Debug, Default)]
pub(crate) enum DepartedBack {
    #[default]
    /// No caller, or the link was handed to the frame object.
    None,
    Frame(Rc<PyFrame>),
    Lazy(LazyShellRef),
}

/// Metadata in a live frame shell. Recycled shells leave these slots
/// empty so recycling doesn't clone and later drop shared placeholders.
/// Only a live shell may be read; the pool is private to the interpreter.
///
/// A slot either *owns* its value or *borrows* the executing frame's own
/// copy. An ordinary call's shell is popped and parked before its frame
/// dies, and almost no activation is ever introspected, so taking (and
/// later releasing) five atomic reference counts per call bought
/// nothing. A borrowed slot is a bitwise copy of the frame's handle
/// without a count of its own; [`FrameSlot::upgrade`] converts it to an
/// owning one in place. The interpreter upgrades a popped shell that
/// anything else still references, so a slot never outlives the frame it
/// borrows from while still borrowed.
pub struct FrameSlot<T> {
    value: Option<std::mem::ManuallyDrop<T>>,
    owned: std::sync::atomic::AtomicBool,
}

impl<T: fmt::Debug> fmt::Debug for FrameSlot<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("FrameSlot")
            .field(&self.value.as_deref())
            .finish()
    }
}

impl<T> FrameSlot<T> {
    pub(crate) fn new(value: T) -> Self {
        Self {
            value: Some(std::mem::ManuallyDrop::new(value)),
            owned: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// A slot that reads through `value` without owning a count.
    ///
    /// # Safety
    ///
    /// `*value` must stay alive until this slot is cleared, dropped, or
    /// [upgraded](Self::upgrade).
    pub(crate) unsafe fn borrowed(value: &T) -> Self {
        Self {
            // SAFETY: the copy is never dropped while `owned` is false, and
            // the caller keeps the original alive for as long as it is read.
            value: Some(std::mem::ManuallyDrop::new(unsafe {
                std::ptr::read(value)
            })),
            owned: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The value, if this slot holds a count on it.
    fn owned_mut(&mut self) -> Option<&mut T> {
        if *self.owned.get_mut() {
            self.value.as_deref_mut()
        } else {
            None
        }
    }

    /// [`Self::owned_mut`], to read.
    pub(crate) fn owned(&self) -> Option<&T> {
        self.value
            .as_deref()
            .filter(|_| self.owned.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The value, when this slot owns it, taken out (a borrowed one is
    /// forgotten); the slot is left empty.
    pub(crate) fn take_owned(&mut self) -> Option<T> {
        let value = self.value.take();
        let owned = std::mem::replace(self.owned.get_mut(), true);
        value
            .filter(|_| owned)
            .map(std::mem::ManuallyDrop::into_inner)
    }

    pub(crate) fn clear(&mut self) {
        if let Some(mut value) = self.value.take() {
            if *self.owned.get_mut() {
                // SAFETY: an owned slot holds its own count, released once.
                unsafe { std::mem::ManuallyDrop::drop(&mut value) };
            }
        }
        *self.owned.get_mut() = true;
    }
}

impl<T: Clone> FrameSlot<T> {
    /// Turn a borrowed slot into an owning one. Idempotent.
    pub(crate) fn upgrade(&self) {
        if let Some(value) = &self.value {
            // (With the reference-count bias held only this thread touches
            // the flag: a plain test and store instead of a locked swap.)
            let was_owned = if crate::rc::refcounts_biased() {
                let owned = self.owned.load(std::sync::atomic::Ordering::Relaxed);
                self.owned.store(true, std::sync::atomic::Ordering::Relaxed);
                owned
            } else {
                self.owned.swap(true, std::sync::atomic::Ordering::AcqRel)
            };
            if !was_owned {
                // The slot's bitwise copy becomes a real handle by taking
                // the count it never had.
                std::mem::forget(T::clone(value));
            }
        }
    }
}

impl<T> Drop for FrameSlot<T> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl<T> std::ops::Deref for FrameSlot<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.value.as_deref().expect("live frame shell metadata")
    }
}

impl Drop for FrameShell {
    fn drop(&mut self) {
        // A frame object outliving its shell (a spine dropped whole) must
        // not read through a dead link.
        if let Some(py) = self.materialized.get_mut().take() {
            py.unlink_live(self);
            // The object may be the frame's last holder but for these, and
            // releases its values in order as it dies (a traceback's entry
            // that kept the shell).
            self.cells.clear();
            self.locals.clear();
            return;
        }
        self.release_departed_values();
    }
}

impl FrameShell {
    /// A departed activation's values (see [`Self::depart`]), when this
    /// shell turned out to be their last holder, as the frame object it
    /// stood for would have released them.
    fn release_departed_values(&mut self) {
        let Some(locals) = self.locals.owned_mut() else {
            return;
        };
        if Rc::strong_count(locals) != 1 {
            return;
        }
        // SAFETY: the last handle: nothing else reaches the vector.
        let values = unsafe { &mut *locals.as_ptr() };
        match (self.code.value.as_deref(), self.cells.owned_mut()) {
            (Some(code), Some(cells)) => {
                crate::frame_slots::release_cells_and_locals(code, cells, values);
            }
            _ => crate::frame_slots::release_values(values),
        }
    }

    /// Make every borrowed slot own its value (see [`FrameSlot`]).
    pub(crate) fn upgrade_slots(&self) {
        self.code.upgrade();
        self.locals.upgrade();
        self.cells.upgrade();
        self.globals.upgrade();
        self.builtins.upgrade();
    }

    /// Wrap an already-materialised frame (generator resume, event
    /// dispatch around throw/unwind) in a shell for the spine.
    pub fn from_py_frame(py: &Rc<PyFrame>) -> Self {
        FrameShell {
            code: FrameSlot::new(py.code.clone()),
            locals: FrameSlot::new(
                py.locals_mirror
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| Rc::new(RefCell::new(Vec::new()))),
            ),
            cells: FrameSlot::new(py.cells.borrow().clone()),
            globals: FrameSlot::new(py.globals.clone()),
            builtins: FrameSlot::new(py.builtins.clone()),
            builtins_obj: None,
            class_namespace: py.class_namespace.clone(),
            class_namespace_obj: py.class_namespace_obj.clone(),
            is_gen: py.code.is_generator || py.code.is_coroutine || py.code.is_async_generator,
            gen_owner: RefCell::new(py.gen_owner.borrow().clone()),
            lasti: std::sync::atomic::AtomicU32::new(py.lasti.get()),
            has_materialized: std::sync::atomic::AtomicBool::new(true),
            materialized: RefCell::new(Some(py.clone())),
            tb_refs: std::sync::atomic::AtomicU32::new(0),
            departed: Departed::default(),
        }
    }

    /// Bring an existing frame object's `lasti` up to this shell's: the
    /// dispatch loops sync only the shell (see [`PyFrame::live`]). A trace
    /// function's pending line jump owns the value and is left alone.
    pub fn refresh_materialized(&self, py: &PyFrame) {
        // (A pending jump always comes with its line override.)
        if py.override_lineno.get().is_none() {
            py.lasti
                .set(self.lasti.load(std::sync::atomic::Ordering::Relaxed));
        }
    }

    /// Make `py` read its `lasti` from this shell, which is on its spine
    /// and keeps `py` as its frame object (see [`PyFrame::live`]).
    pub(crate) fn link(&self, py: &PyFrame) {
        py.live.store(
            std::ptr::from_ref(self).cast_mut(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    /// Build the real [`PyFrame`] for this shell, which is on its spine,
    /// with the given `back` pointer, caching it. Bumps `on_stack` exactly
    /// once per materialisation — the pop path decrements it for shells
    /// whose `materialized` is set.
    pub fn materialize(&self, back: Option<Rc<PyFrame>>) -> Rc<PyFrame> {
        self.materialize_departing(back)
    }

    /// [`Self::materialize`] for an activation that is leaving the spine.
    pub fn materialize_departing(&self, back: Option<Rc<PyFrame>>) -> Rc<PyFrame> {
        if let Some(existing) = self.materialized.borrow().as_ref() {
            self.refresh_materialized(existing);
            return existing.clone();
        }
        let py = Rc::new(PyFrame {
            code: self.code.clone(),
            globals: self.globals.clone(),
            builtins: self.builtins.clone(),
            lasti: Cell::new(self.lasti.load(std::sync::atomic::Ordering::Relaxed)),
            back: RefCell::new(back),
            locals_cache: RefCell::new(None),
            cells: RefCell::new(self.cells.clone()),
            class_namespace: self.class_namespace.clone(),
            class_namespace_obj: self.class_namespace_obj.clone(),
            is_module_scope: self.code.name == "<module>",
            locals_mirror: RefCell::new(Some(self.locals.clone())),
            trace: RefCell::new(Object::None),
            gen_owner: RefCell::new(self.gen_owner.borrow().clone()),
            override_lineno: crate::sync::RefCell::new(None),
            trace_event: Cell::new(crate::linejump::TraceEvent::None),
            pending_jump: crate::sync::RefCell::new(None),
            last_line: crate::sync::RefCell::new(None),
            trace_lines: Cell::new(true),
            trace_opcodes: Cell::new(false),
            on_stack: Cell::new(1),
            extra_locals: RefCell::new(None),
            cleared: Cell::new(false),
            lazy_back: RefCell::new(None),
            live: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
        });
        self.link(&py);
        *self.materialized.borrow_mut() = Some(py.clone());
        self.has_materialized
            .store(true, std::sync::atomic::Ordering::Release);
        py
    }

    /// An exception is ending this activation, the top of its spine above
    /// `caller`, while lazy references to it live (a traceback entry, a
    /// callee frame's `f_back`) and it has no frame object: instead of
    /// building the object now, as the pop otherwise would, keep the shell
    /// as its source. The pop upgrades the borrowed slots, so the shell
    /// holds what the object would (the code, the locals storage, the
    /// cells, the namespaces, the last instruction), and the object is
    /// built on first use (see [`Self::materialize_departed`]), as the pop
    /// would have built it. An exception caught and dropped in the caller
    /// (`try: f() except E: pass`) then builds none.
    pub(crate) fn depart(&self, caller: Option<&Rc<FrameShell>>) {
        let back = match caller {
            None => DepartedBack::None,
            Some(c)
                if !c
                    .has_materialized
                    .load(std::sync::atomic::Ordering::Relaxed) =>
            {
                DepartedBack::Lazy(LazyShellRef::new(c.clone()))
            }
            Some(c) => match c.materialized.borrow().as_ref() {
                Some(py) => DepartedBack::Frame(py.clone()),
                None => DepartedBack::Lazy(LazyShellRef::new(c.clone())),
            },
        };
        *self.departed.back.borrow_mut() = back;
        self.departed
            .flag
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if self.keeps_a_traceback() {
            self.materialize_departed().take_ownership_of_locals();
        }
    }

    /// Whether a local variable holds a traceback or a frame, alone or in a
    /// tuple (`sys.exc_info()`'s). It may lead back to this activation, and
    /// the collector finds such a cycle through the frame object's own
    /// locals (see [`PyFrame::take_ownership_of_locals`]). An exception that
    /// Python code could keep is tracked itself.
    pub(crate) fn keeps_a_traceback(&self) -> bool {
        fn is_one(v: &Object) -> bool {
            matches!(v, Object::Traceback(_) | Object::Frame(_))
        }
        self.locals.try_borrow().is_ok_and(|locals| {
            locals.iter().any(|v| match v {
                Object::Tuple(t) => t.len() <= 3 && t.iter().any(is_one),
                v => is_one(v),
            })
        })
    }

    /// Give the values of an activation that is over to its frame object,
    /// `py` (see [`PyFrame::take_ownership_of_locals`]). What else holds this
    /// shell (a traceback's entry, a callee frame's `f_back`) holds the object
    /// by it, and not the values a second time, which the collector would
    /// take for references from outside.
    pub(crate) fn hand_over_locals(&self, py: &PyFrame) {
        py.take_ownership_of_locals();
        if self.is_gen || self.tb_refs.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            return;
        }
        let Ok(mut locals) = self.locals.try_borrow_mut() else {
            return;
        };
        let values: Vec<Object> = locals
            .iter_mut()
            .map(|v| std::mem::replace(v, Object::Unbound))
            .collect();
        drop(locals);
        drop(values);
    }

    /// Whether the activation departed (see [`Self::depart`]).
    #[inline]
    pub(crate) fn has_departed(&self) -> bool {
        self.departed
            .flag
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The frame object of a departed activation (see [`Self::depart`]):
    /// what the pop would have left, off the spine at its last
    /// instruction, its `f_back` the caller's.
    pub(crate) fn materialize_departed(&self) -> Rc<PyFrame> {
        if let Some(py) = self.materialized.borrow().as_ref() {
            return py.clone();
        }
        let py = self.materialize_departing(None);
        py.live
            .store(std::ptr::null_mut(), std::sync::atomic::Ordering::Relaxed);
        py.on_stack.set(0);
        let back = std::mem::take(&mut *self.departed.back.borrow_mut());
        match back {
            DepartedBack::Frame(b) => py.set_back(Some(b)),
            DepartedBack::Lazy(l) => *py.lazy_back.borrow_mut() = Some(l),
            DepartedBack::None => {}
        }
        py
    }

    /// The frame object of an activation that is over, whether it returned
    /// (the pop built the object then) or departed, for a holder of this
    /// shell to hold in its place.
    fn settled_frame(&self) -> Option<Rc<PyFrame>> {
        if self.has_departed() {
            return Some(self.materialize_departed());
        }
        let py = self.materialized.borrow().clone()?;
        (py.on_stack.get() == 0).then_some(py)
    }

    /// The current instruction index, preferring the shell's live
    /// mirror (kept current by the dispatch loop).
    pub fn current_lasti(&self) -> u32 {
        self.lasti.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The source line currently executing, honouring a materialised
    /// frame's `f_lineno` override when one exists. Cheap enough for
    /// consumers that only need file/line (warnings' `stacklevel`
    /// walk, faulthandler dumps) to skip materialisation entirely.
    pub fn current_lineno(&self) -> u32 {
        // `try_borrow`: faulthandler calls this from crash context,
        // where a panic on a live mutable borrow would be fatal.
        if let Ok(m) = self.materialized.try_borrow() {
            if let Some(py) = m.as_ref() {
                // A trace function's `f_lineno` override or pending
                // jump owns the value. Otherwise the shell's mirror is
                // the current one: a quiet loop syncs only the shell.
                let traced = py.override_lineno.get().is_some()
                    || py.pending_jump.try_borrow().map_or(true, |j| j.is_some());
                if traced {
                    return py.current_lineno();
                }
            }
        }
        let pc = self.current_lasti() as usize;
        self.code.linetable.get(pc).copied().unwrap_or(0)
    }
}

/// The interpreter call-stack spine: one shell per live activation.
pub type FrameStack = Rc<RefCell<Vec<Rc<FrameShell>>>>;

/// A function's fast locals and cells by name, as `locals()` gives them:
/// `snapshot` its locals array, `cells` its cells and free variables.
fn function_locals(code: &CodeObject, snapshot: &[Object], cells: &Cells) -> DictData {
    let varnames = &code.varnames;
    let cell_names: Vec<&weavepy_compiler::Name> =
        code.cellvars.iter().chain(code.freevars.iter()).collect();
    // Function frames: copy the locals array into a dict so user
    // code can read by name. Cell variables live in the cell, not
    // the local slot.
    let mut d = DictData::default();
    // (The names as the interpreter's own strings, their hashes known.)
    let key = |name: &weavepy_compiler::Name| DictKey(crate::stdlib::sys::intern_code_name(name));
    for (name, value) in varnames.iter().zip(snapshot.iter()) {
        // Compiler-synthesized temporaries (`.retval0`,
        // `.eg_remaining0`, …) are implementation detail —
        // CPython keeps its equivalents on the value stack, so
        // they never appear in `f_locals`.
        if name.starts_with('.') {
            continue;
        }
        if matches!(value, Object::Unbound) {
            if let Some(idx) = cell_names.iter().position(|c| *c == name) {
                if let Some(cell) = cells.get(idx) {
                    let v = cell.borrow().clone();
                    if !matches!(v, Object::Unbound) {
                        d.insert(key(name), v);
                    }
                    continue;
                }
            }
        }
        // Unbound slots (never assigned, or `del`eted) are absent
        // from `f_locals`; a local that *is* bound to `None`
        // stays visible (NameError suggestions rely on this).
        if !matches!(value, Object::Unbound) {
            d.insert(key(name), value.clone());
        }
    }
    // Cellvars not present in varnames (e.g. `__class__`).
    for (i, name) in cell_names.iter().enumerate() {
        if varnames.iter().any(|v| v == *name) {
            continue;
        }
        if let Some(cell) = cells.get(i) {
            let v = cell.borrow().clone();
            if !matches!(v, Object::Unbound) {
                d.insert(key(name), v);
            }
        }
    }
    d
}

/// `locals()` in the function on top of `stack`, read off its activation,
/// which needs no frame object for that: neither one for each caller, which
/// a call deep down paid for each time. `None` when the activation has a
/// frame object already (names added to its `f_locals` count too), or runs
/// a module's or a class's body, whose namespace it is.
pub fn stack_top_locals(stack: &FrameStack) -> Option<Object> {
    let s = stack.borrow();
    let shell = s.last()?;
    if shell
        .has_materialized
        .load(std::sync::atomic::Ordering::Relaxed)
        || shell.class_namespace.is_some()
        || shell.class_namespace_obj.is_some()
        || shell.code.name == "<module>"
    {
        return None;
    }
    let locals = shell.locals.try_borrow().ok()?;
    let d = function_locals(&shell.code, &locals, &shell.cells);
    Some(crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(
        d,
    )))))
}

/// Materialise the frame at `idx` (0 = outermost) together with
/// everything below it, linking `back` pointers bottom-up, and return
/// it. Refreshes `back` on already-materialised entries too, so a
/// generator frame re-pushed with a stale link is corrected.
pub fn materialize_stack_at(stack: &FrameStack, idx: usize) -> Option<Rc<PyFrame>> {
    // Walked under the spine's own borrow: nothing below runs Python or
    // touches the stack, and copying the shells out (a `Vec` plus one
    // reference count per level) was paid by every raise, `sys._getframe`
    // and traceback entry.
    let s = stack.borrow();
    if idx >= s.len() {
        return None;
    }
    let mut back: Option<Rc<PyFrame>> = None;
    for shell in &s[..=idx] {
        let existing = shell.materialized.borrow().clone();
        let py = match existing {
            Some(py) => {
                shell.refresh_materialized(&py);
                shell.link(&py);
                py.set_back(back);
                py
            }
            None => {
                // Materialised while live on the stack: count the
                // activation so `frame.clear()` refuses it.
                shell.materialize(back)
            }
        };
        back = Some(py);
    }
    back
}

/// [`materialize_stack_at`] for the one frame at `idx`: its `f_back` is
/// its caller's frame object when one exists, else a lazy link to the
/// caller's shell (see [`PyFrame::lazy_back`]), so the frames below are
/// built only if something walks to them (`logging`'s `findCaller` reads
/// two or three `f_back`s of a much deeper stack). A generator-family
/// activation or caller, whose frame objects' links its resumes manage,
/// takes the eager walk.
pub fn materialize_stack_at_lazy(stack: &FrameStack, idx: usize) -> Option<Rc<PyFrame>> {
    let s = stack.borrow();
    let shell = s.get(idx)?;
    let caller = idx.checked_sub(1).map(|i| &s[i]);
    if shell.is_gen || caller.is_some_and(|c| c.is_gen) {
        drop(s);
        return materialize_stack_at(stack, idx);
    }
    let existing = shell.materialized.borrow().clone();
    let py = match existing {
        Some(py) => {
            shell.refresh_materialized(&py);
            shell.link(&py);
            py
        }
        // Counted as live on the stack, as the eager walk counts it.
        None => shell.materialize(None),
    };
    match caller {
        None => py.set_back(None),
        Some(c) => {
            let caller_py = c.materialized.borrow().clone();
            match caller_py {
                Some(back) => {
                    c.refresh_materialized(&back);
                    c.link(&back);
                    let linked = py.lazy_back.borrow().is_none()
                        && py
                            .back
                            .borrow()
                            .as_ref()
                            .is_some_and(|b| Rc::ptr_eq(b, &back));
                    if !linked {
                        py.set_back(Some(back));
                    }
                }
                None => {
                    let linked = py.back.borrow().is_none()
                        && py
                            .lazy_back
                            .borrow()
                            .as_ref()
                            .is_some_and(|l| Rc::ptr_eq(&l.0, c));
                    if !linked {
                        *py.back.borrow_mut() = None;
                        *py.lazy_back.borrow_mut() = Some(LazyShellRef::new(c.clone()));
                    }
                }
            }
        }
    }
    Some(py)
}

/// Materialise and return the top frame of a stack, or `None` when
/// the stack is empty.
pub fn materialize_stack_top(stack: &FrameStack) -> Option<Rc<PyFrame>> {
    let len = stack.borrow().len();
    if len == 0 {
        return None;
    }
    materialize_stack_at(stack, len - 1)
}

/// Internal payload for [`Object::Traceback`]. Built lazily by the
/// unwind machinery and chained outward through [`Self::next`].
#[derive(Debug)]
pub struct PyTraceback {
    /// The frame this entry records: the frame object, or the live
    /// activation's spine shell until something asks for the object
    /// (see [`TbFrame`]). Read through [`Self::frame`].
    /// (Taken by the entry's drop, which may keep a departed activation's
    /// shell for reuse: see [`spare_departed_shell`].)
    frame: std::mem::ManuallyDrop<RefCell<TbFrame>>,
    pub lineno: u32,
    pub lasti: u32,
    /// `types.TracebackType(…)` stores the caller-supplied `tb_lasti`
    /// verbatim; interpreter-raised tracebacks leave this `None` and map
    /// the instruction index through `cpython_lasti` on read.
    pub raw_lasti: Option<i64>,
    pub next: RefCell<Option<Rc<PyTraceback>>>,
}

/// A traceback entry's frame.
///
/// CPython creates the frame object for every traceback entry, but its
/// frame objects are cheap; WeavePy's materialization links the whole
/// `f_back` chain and takes the running activation off its quiet path.
/// An exception caught and dropped in the frame that raised it (the
/// `try: d[k] except KeyError:` idiom) never shows anyone that frame,
/// so an entry recorded while its activation runs keeps the spine
/// shell instead and materializes from it on first use. While the
/// activation is live, materializing then is what materializing at the
/// raise would have produced by now (the object tracks the running
/// frame either way); when the activation leaves the spine with lazy
/// entries still alive, `pop_frame_shell` materializes it on the way
/// out, so the object exists exactly as CPython's would.
///
/// An entry recorded while its activation ran without registering (a
/// frame-JIT callee that caught an exception, see
/// `frame_jit::catch_pending`) has no shell yet: it waits on the
/// activation's [`PendingTb`], which the activation's registration
/// gives its shell. The activation registers before it returns while
/// such an entry lives, and anything that asks for the frame object
/// first registers it (see [`PyTraceback::frame`]).
#[derive(Debug)]
enum TbFrame {
    Ready(Rc<PyFrame>),
    Lazy(LazyShellRef),
    Pending(PendingRef),
}

/// How many entries of the traceback list `tb` are pending on `p`, each
/// entry past the first held by the one before alone: `None` where one is
/// held elsewhere too, or its frame or link is borrowed.
pub(crate) fn pending_entries(tb: &Rc<PyTraceback>, p: &Rc<PendingTb>) -> Option<usize> {
    let mut n = 0;
    let mut cur: *const PyTraceback = Rc::as_ptr(tb);
    for _ in 0..4096 {
        // SAFETY: `cur` is `tb` or an entry the list holds, while nothing
        // runs.
        let entry = unsafe { &*cur };
        if matches!(&*entry.frame.try_borrow().ok()?, TbFrame::Pending(q) if Rc::ptr_eq(&q.0, p)) {
            n += 1;
        }
        match &*entry.next.try_borrow().ok()? {
            None => return Some(n),
            Some(next) if Rc::strong_count(next) == 1 => cur = Rc::as_ptr(next),
            Some(_) => return None,
        }
    }
    None
}

/// The activation that pending traceback entries (see [`TbFrame`])
/// record: its code, and its spine shell once it registered. The
/// activation holds one reference until then; each entry holds one.
#[derive(Debug)]
pub(crate) struct PendingTb {
    code: Rc<CodeObject>,
    shell: RefCell<Option<Rc<FrameShell>>>,
}

impl PendingTb {
    pub(crate) fn new(code: Rc<CodeObject>) -> Rc<Self> {
        Rc::new(Self {
            code,
            shell: RefCell::new(None),
        })
    }

    /// Whether `this` is the activation's for `code`.
    pub(crate) fn is_for(this: &Rc<Self>, code: &Rc<CodeObject>) -> bool {
        Rc::ptr_eq(&this.code, code)
    }

    /// Whether some entry still records the activation (`this` being the
    /// activation's own reference).
    #[inline]
    pub(crate) fn is_held(this: &Rc<Self>) -> bool {
        Rc::strong_count(this) > 1
    }

    /// The activation, registered, has `shell`: every live entry holds
    /// it as a lazy entry would (counted in its `tb_refs`, so the shell's
    /// pop builds the frame object they need). `this` is the activation's
    /// own reference, given up.
    pub(crate) fn adopt(this: Rc<Self>, shell: &Rc<FrameShell>) {
        let entries = Rc::strong_count(&this) - 1;
        if entries > 0 {
            for _ in 0..entries {
                LazyShellRef::count(shell, 1);
            }
            *this.shell.borrow_mut() = Some(shell.clone());
        }
    }
}

/// A pending entry's hold on its [`PendingTb`] (see [`TbFrame`]).
#[derive(Debug)]
struct PendingRef(Rc<PendingTb>);

impl PendingRef {
    /// The entry as a lazy one on the shell its activation got, the
    /// count taken on its behalf carried over.
    fn into_lazy(self) -> Option<LazyShellRef> {
        let this = std::mem::ManuallyDrop::new(self);
        // SAFETY: read once; the wrapper is never dropped.
        let p = unsafe { std::ptr::read(&raw const this.0) };
        let shell = p.shell.borrow().clone();
        match shell {
            Some(shell) => Some(LazyShellRef(shell)),
            None => {
                // (Not adopted: no count was taken.)
                drop(p);
                None
            }
        }
    }
}

impl Drop for PendingRef {
    fn drop(&mut self) {
        if let Some(shell) = self.0.shell.borrow().as_ref() {
            LazyShellRef::count(shell, -1);
        }
    }
}

/// A hold on a live activation's shell standing for its frame object
/// until someone asks for it: a lazy traceback entry (see [`TbFrame`]) or
/// a frame's lazy `f_back` (see [`PyFrame::lazy_back`]). Counted in
/// [`FrameShell::tb_refs`] so the activation's pop knows to materialize.
#[derive(Debug)]
pub(crate) struct LazyShellRef(Rc<FrameShell>);

impl LazyShellRef {
    pub(crate) fn new(shell: Rc<FrameShell>) -> Self {
        Self::count(&shell, 1);
        Self(shell)
    }

    /// Add `by` (plus or minus one) to `shell`'s count of holds: a plain
    /// load and store with the reference-count bias held (only this thread
    /// touches the count then), a locked update otherwise.
    #[inline]
    fn count(shell: &FrameShell, by: i32) {
        use std::sync::atomic::Ordering::Relaxed;
        if crate::rc::refcounts_biased() {
            let n = shell.tb_refs.load(Relaxed);
            shell.tb_refs.store(n.wrapping_add_signed(by), Relaxed);
        } else if by > 0 {
            shell.tb_refs.fetch_add(1, Relaxed);
        } else {
            shell.tb_refs.fetch_sub(1, Relaxed);
        }
    }
}

impl Drop for LazyShellRef {
    fn drop(&mut self) {
        Self::count(&self.0, -1);
    }
}

impl PyTraceback {
    /// An entry for an existing frame object.
    pub fn new(frame: Rc<PyFrame>, lineno: u32, lasti: u32, raw_lasti: Option<i64>) -> Self {
        Self {
            frame: std::mem::ManuallyDrop::new(RefCell::new(TbFrame::Ready(frame))),
            lineno,
            lasti,
            raw_lasti,
            next: RefCell::new(None),
        }
    }

    /// An entry for the activation `shell` stands for, which must be
    /// live on this thread's spine and not yet materialized (see
    /// [`TbFrame`]).
    pub fn new_lazy(shell: Rc<FrameShell>, lineno: u32, lasti: u32) -> Self {
        Self {
            frame: std::mem::ManuallyDrop::new(RefCell::new(TbFrame::Lazy(LazyShellRef::new(
                shell,
            )))),
            lineno,
            lasti,
            raw_lasti: None,
            next: RefCell::new(None),
        }
    }

    /// An entry for the activation `pending` stands for, which runs
    /// without registering (see [`TbFrame`]).
    pub(crate) fn new_pending(pending: Rc<PendingTb>, lineno: u32, lasti: u32) -> Self {
        Self {
            frame: std::mem::ManuallyDrop::new(RefCell::new(TbFrame::Pending(PendingRef(pending)))),
            lineno,
            lasti,
            raw_lasti: None,
            next: RefCell::new(None),
        }
    }

    /// A pending entry's shell: its activation registers first if it
    /// hasn't (anything running now is a newer activation that it waits
    /// on), and the entry becomes a lazy one. `None` for an entry that
    /// isn't pending.
    fn settle_pending(&self) -> Option<Rc<FrameShell>> {
        let unadopted = match &*self.frame.borrow() {
            TbFrame::Pending(p) => p.0.shell.borrow().is_none(),
            _ => return None,
        };
        if unadopted {
            if let Some(interp) = crate::vm_singletons::current_interpreter_ptr() {
                // SAFETY: this thread's interpreter, under the GIL;
                // registering runs no Python code.
                unsafe { (*interp).settle_lazy() };
            }
        }
        let mut slot = self.frame.borrow_mut();
        let TbFrame::Pending(_) = &*slot else {
            return None;
        };
        let code = match &*slot {
            TbFrame::Pending(p) => p.0.code.clone(),
            _ => unreachable!(),
        };
        // (A placeholder while the entry changes kind.)
        let old = std::mem::replace(
            &mut *slot,
            TbFrame::Lazy(LazyShellRef::new(orphan_shell(code))),
        );
        let TbFrame::Pending(p) = old else {
            unreachable!()
        };
        match p.into_lazy() {
            Some(lazy) => {
                let shell = lazy.0.clone();
                *slot = TbFrame::Lazy(lazy);
                Some(shell)
            }
            None => {
                // Another thread's activation, which this thread can't
                // register (it still runs the handler that made the
                // entry): the entry keeps a frame object with its code
                // alone, its line the entry's own.
                match &*slot {
                    TbFrame::Lazy(lazy) => Some(lazy.0.clone()),
                    _ => None,
                }
            }
        }
    }

    /// `tb_frame`: the frame object, materialized on first use.
    pub fn frame(&self) -> Rc<PyFrame> {
        let pending = self.settle_pending();
        let shell = match &*self.frame.borrow() {
            TbFrame::Ready(py) => return py.clone(),
            TbFrame::Lazy(lazy) => lazy.0.clone(),
            TbFrame::Pending(_) => pending.expect("a settled entry"),
        };
        let py = materialize_shell(&shell);
        *self.frame.borrow_mut() = TbFrame::Ready(py.clone());
        py
    }

    /// The frame object if one exists already, or the activation departed
    /// (see [`FrameShell::depart`]): the collector's view, which finds a
    /// departed activation's locals through its object as it would had
    /// the pop built it. A live activation's object isn't built.
    ///
    /// Such an entry holds the object from then on, as [`Self::frame`]
    /// leaves it: the shell has handles of its own on the object and on the
    /// cells, which the collector would take for references from outside.
    pub fn frame_if_ready(&self) -> Option<Rc<PyFrame>> {
        let shell = match &*self.frame.borrow() {
            TbFrame::Ready(py) => return Some(py.clone()),
            TbFrame::Lazy(lazy) => lazy.0.clone(),
            // (A running activation's, as a live lazy entry's.)
            TbFrame::Pending(p) => p.0.shell.borrow().clone()?,
        };
        let Some(py) = shell.settled_frame() else {
            return shell.materialized.borrow().clone();
        };
        if let Ok(mut slot) = self.frame.try_borrow_mut() {
            *slot = TbFrame::Ready(py.clone());
        }
        Some(py)
    }

    /// The entry's code object, without materializing its frame.
    pub fn code(&self) -> Rc<CodeObject> {
        match &*self.frame.borrow() {
            TbFrame::Ready(py) => py.code.clone(),
            TbFrame::Lazy(lazy) => (*lazy.0.code).clone(),
            TbFrame::Pending(p) => p.0.code.clone(),
        }
    }
}

/// A shell standing for an activation nothing else records: its code,
/// with empty namespaces (see [`PyTraceback::settle_pending`]).
#[cold]
fn orphan_shell(code: Rc<CodeObject>) -> Rc<FrameShell> {
    let empty = || Rc::new(RefCell::new(DictData::default()));
    Rc::new(FrameShell {
        code: FrameSlot::new(code),
        locals: FrameSlot::new(Rc::new(RefCell::new(Vec::new()))),
        cells: FrameSlot::new(Cells::none().clone()),
        globals: FrameSlot::new(empty()),
        builtins: FrameSlot::new(empty()),
        builtins_obj: None,
        class_namespace: None,
        class_namespace_obj: None,
        is_gen: false,
        gen_owner: RefCell::new(None),
        lasti: std::sync::atomic::AtomicU32::new(0),
        has_materialized: std::sync::atomic::AtomicBool::new(false),
        materialized: RefCell::new(None),
        tb_refs: std::sync::atomic::AtomicU32::new(0),
        departed: Departed::default(),
    })
}

/// The frame object for `shell`, a lazy traceback entry's activation:
/// the one it already has, else materialized where it sits on this
/// thread's spine (linking `f_back` like any other materialization).
pub(crate) fn materialize_shell(shell: &Rc<FrameShell>) -> Rc<PyFrame> {
    if shell.has_departed() {
        return shell.materialize_departed();
    }
    if let Some(frame_stack) = crate::vm_singletons::current_frame_stack() {
        let idx = frame_stack
            .borrow()
            .iter()
            .rposition(|s| Rc::ptr_eq(s, shell));
        if let Some(idx) = idx {
            if let Some(py) = materialize_stack_at_lazy(&frame_stack, idx) {
                return py;
            }
        }
    }
    if let Some(py) = shell.materialized.borrow().as_ref() {
        shell.refresh_materialized(py);
        return py.clone();
    }
    // Live on another thread's spine (an exception from
    // `sys._current_exceptions()`): materialize it there, as
    // `sys._current_frames()` does; peer threads are parked under the GIL.
    for (_, stack, _) in crate::stdlib::faulthandler_mod::thread_snapshots() {
        let idx = stack
            .try_borrow()
            .ok()
            .and_then(|s| s.iter().rposition(|s| Rc::ptr_eq(s, shell)));
        if let Some(idx) = idx {
            if let Some(py) = materialize_stack_at_lazy(&stack, idx) {
                return py;
            }
        }
    }
    // A greenlet's parked spine: the shell's slots are valid while the
    // activation lives, but the `f_back` chain belongs to that stack. Its
    // pop decrements `on_stack` as for any materialization.
    shell.materialize(None)
}

impl Drop for PyTraceback {
    fn drop(&mut self) {
        // Same unbounded-recursion hazard as `PyFrame::drop`: a traceback
        // is a `tb_next` linked list one node per stack level, so a
        // ~1000-deep traceback (a `RecursionError`) would drop recursively
        // and overflow the native stack. Tear the chain down iteratively.
        // (The last owner of each link detaches its successor in place,
        // then frees a node with nothing left to chain to.)
        let mut link = self.next.get_mut().take();
        while let Some(tb) = link {
            if Rc::strong_count(&tb) != 1 {
                break;
            }
            // SAFETY: the last owner: nothing else can reach the link.
            link = unsafe { (*tb.next.as_ptr()).take() };
            drop(tb);
        }
        // SAFETY: taken once, here, and never read again.
        let frame = unsafe { std::mem::ManuallyDrop::take(&mut self.frame) }.into_inner();
        if let TbFrame::Lazy(lazy) = frame {
            spare_departed_shell(lazy);
        }
    }
}

/// Shells of departed activations (see [`FrameShell::depart`]) and their
/// locals storage, emptied when the last traceback entry holding them
/// died, for the next activations' spine shells and locals. An exception
/// unwinding through calls departs every activation it leaves, and the
/// traceback is their shells' last holder: without these, every level of
/// every such unwinding allocated a shell and a locals vector (grown from
/// empty) and freed both again with the traceback.
struct DepartedSpares {
    shells: Vec<Rc<FrameShell>>,
    locals: Vec<Rc<RefCell<Vec<Object>>>>,
}

const DEPARTED_SPARES_CAP: usize = 32;

thread_local! {
    static DEPARTED_SPARES: std::cell::RefCell<DepartedSpares> = const {
        std::cell::RefCell::new(DepartedSpares {
            shells: Vec::new(),
            locals: Vec::new(),
        })
    };
}

/// A departed activation's emptied shell (see [`DepartedSpares`]), sole
/// owned, its slots empty and nothing materialized.
pub(crate) fn take_spare_shell() -> Option<Rc<FrameShell>> {
    DEPARTED_SPARES
        .try_with(|s| s.borrow_mut().shells.pop())
        .ok()
        .flatten()
}

/// A departed activation's emptied locals vector (see
/// [`DepartedSpares`]), sole owned.
pub(crate) fn take_spare_locals() -> Option<Rc<RefCell<Vec<Object>>>> {
    DEPARTED_SPARES
        .try_with(|s| s.borrow_mut().locals.pop())
        .ok()
        .flatten()
}

/// A traceback entry's hold on `lazy`'s shell is ending. When that was the
/// last hold on a departed activation's shell, release what the shell
/// kept, as its drop would (the values first, as the frame object would
/// have released them), and keep the emptied shell and locals vector for
/// reuse (see [`DepartedSpares`]).
fn spare_departed_shell(lazy: LazyShellRef) {
    // A departed shell's caller link (see [`FrameShell::depart`]) is
    // often the last hold on the caller's departed shell: the chain is
    // walked here, not recursively (a `RecursionError`'s is ~1000 deep).
    let mut next = Some(lazy);
    while let Some(lazy) = next.take() {
        let mut shell = lazy.0.clone();
        drop(lazy);
        if shell.is_gen || !shell.has_departed() {
            return;
        }
        let Some(m) = Rc::get_mut(&mut shell) else {
            return;
        };
        if m.materialized.get_mut().is_some() || *m.tb_refs.get_mut() != 0 {
            return;
        }
        m.release_departed_values();
        let locals = m.locals.take_owned();
        m.code.clear();
        m.cells.clear();
        m.globals.clear();
        m.builtins.clear();
        m.builtins_obj = None;
        m.class_namespace = None;
        m.class_namespace_obj = None;
        *m.gen_owner.get_mut() = None;
        let back = std::mem::take(m.departed.back.get_mut());
        m.departed = Departed::default();
        *m.has_materialized.get_mut() = false;
        // SAFETY: a sole owner's vector: nothing else reaches it.
        let locals =
            locals.filter(|l| Rc::strong_count(l) == 1 && unsafe { (*l.as_ptr()).is_empty() });
        // What the spares can't take drops outside their borrow.
        let mut rejected = (Some(shell), locals);
        let _ = DEPARTED_SPARES.try_with(|s| {
            let mut s = s.borrow_mut();
            if s.shells.len() < DEPARTED_SPARES_CAP {
                s.shells.extend(rejected.0.take());
            }
            if s.locals.len() < DEPARTED_SPARES_CAP {
                s.locals.extend(rejected.1.take());
            }
        });
        drop(rejected);
        if let DepartedBack::Lazy(caller) = back {
            next = Some(caller);
        }
    }
}

// ---- bytearray buffer-export accounting ----
//
// CPython forbids resizing a `bytearray` while its buffer is exported
// (`ob_exports > 0`): a live `memoryview`, or a native method holding
// the buffer across a re-entrant callback (gh-142560). We track live
// exports per backing buffer in a side table. The hot-path cost for
// non-exporting programs is a single relaxed atomic load.

static BYTEARRAY_EXPORT_TOTAL: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

type ExportMap = crate::fasthash::FxHashMap<usize, (crate::sync::Weak<RefCell<Vec<u8>>>, usize)>;

fn bytearray_export_map() -> &'static std::sync::Mutex<ExportMap> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<ExportMap>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(ExportMap::default()))
}

/// Register a live export of `buf`. Pair with
/// [`bytearray_export_release`] (or use [`ByteArrayExportGuard`]).
pub fn bytearray_export_acquire(buf: &Rc<RefCell<Vec<u8>>>) {
    let key = Rc::as_ptr(buf) as usize;
    let mut map = bytearray_export_map().lock().unwrap();
    let entry = map.entry(key);
    match entry {
        std::collections::hash_map::Entry::Occupied(mut o) => {
            // A recycled allocation address must not inherit the stale
            // count from a dead buffer.
            let stale = o
                .get()
                .0
                .upgrade()
                .is_none_or(|live| !Rc::ptr_eq(&live, buf));
            if stale {
                let removed = o.get().1;
                BYTEARRAY_EXPORT_TOTAL.fetch_sub(removed, std::sync::atomic::Ordering::AcqRel);
                *o.get_mut() = (Rc::downgrade(buf), 1);
            } else {
                o.get_mut().1 += 1;
            }
        }
        std::collections::hash_map::Entry::Vacant(v) => {
            v.insert((Rc::downgrade(buf), 1));
        }
    }
    BYTEARRAY_EXPORT_TOTAL.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Drop one live export of `buf`.
pub fn bytearray_export_release(buf: &Rc<RefCell<Vec<u8>>>) {
    let key = Rc::as_ptr(buf) as usize;
    let mut map = bytearray_export_map().lock().unwrap();
    if let Some((weak, count)) = map.get_mut(&key) {
        let live = weak.upgrade().is_some_and(|live| Rc::ptr_eq(&live, buf));
        if live {
            *count -= 1;
            BYTEARRAY_EXPORT_TOTAL.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
            if *count == 0 {
                map.remove(&key);
            }
        }
    }
}

/// Does `buf` have any live exports?
pub fn bytearray_is_exported(buf: &Rc<RefCell<Vec<u8>>>) -> bool {
    if BYTEARRAY_EXPORT_TOTAL.load(std::sync::atomic::Ordering::Acquire) == 0 {
        return false;
    }
    let key = Rc::as_ptr(buf) as usize;
    let map = bytearray_export_map().lock().unwrap();
    map.get(&key).is_some_and(|(weak, count)| {
        *count > 0 && weak.upgrade().is_some_and(|live| Rc::ptr_eq(&live, buf))
    })
}

/// Gate for length-changing `bytearray` operations — CPython's
/// `_canresize`. Same-length writes are always fine; the callers only
/// invoke this when the operation would change `len`.
pub fn bytearray_check_resizable(buf: &Rc<RefCell<Vec<u8>>>) -> Result<(), RuntimeError> {
    if bytearray_is_exported(buf) {
        return Err(RuntimeError::PyException(
            crate::error::PyException::from_builtin(
                "BufferError",
                "Existing exports of data: object cannot be re-sized",
            ),
        ));
    }
    Ok(())
}

/// RAII export of a bytearray buffer — what a CPython C method holds
/// (via `PyObject_GetBuffer` on `self`) while it converts arguments
/// that may call back into Python.
#[derive(Debug)]
pub struct ByteArrayExportGuard {
    buf: Rc<RefCell<Vec<u8>>>,
}

impl ByteArrayExportGuard {
    pub fn new(buf: Rc<RefCell<Vec<u8>>>) -> Self {
        bytearray_export_acquire(&buf);
        Self { buf }
    }
}

impl Drop for ByteArrayExportGuard {
    fn drop(&mut self) {
        bytearray_export_release(&self.buf);
    }
}

/// A raw, externally-owned memory region a [`PyMemoryView`] can window
/// over — an `mmap.mmap` mapping or a `multiprocessing.shared_memory`
/// block. The region is kept alive by the `Arc` held in
/// [`MemoryViewBuffer::Shared`]; access is by raw pointer because the
/// memory is genuinely aliased (shared across OS threads, and across
/// processes for a file/anon shared mapping), exactly like CPython's
/// mmap/shared-memory buffer export. Writes through the view land in the
/// shared region. Serialisation of concurrent access is the caller's job
/// (the GIL plus, for `multiprocessing`, the heap/semaphore locks).
pub trait SharedMemBuffer: std::fmt::Debug + Send + Sync {
    /// Region length in bytes.
    fn byte_len(&self) -> usize;
    /// Pointer to the first byte of the region (stable for the region's
    /// lifetime — `mmap`/shared memory never moves).
    fn data_ptr(&self) -> *mut u8;
    /// Whether the region is read-only (an `ACCESS_READ` mapping).
    fn is_readonly(&self) -> bool;
    /// Called when a memoryview over the region is explicitly `release()`d,
    /// with the region's current strong count (`holders`). A C-buffer
    /// region counts these and forwards to `PyBuffer_Release` once every
    /// remaining holder is a released view (CPython releases the
    /// `_PyManagedBuffer` as soon as its export count hits zero, without
    /// waiting for GC — `_testbuffer.ndarray.pop()` depends on it). Plain
    /// mmap/shared-memory regions don't care.
    fn on_view_release(&self, holders: usize) {
        let _ = holders;
    }
    /// Called when a memoryview over the region goes, which was released
    /// before or just now.
    fn on_view_gone(&self) {}
}

/// Backing buffer for a [`PyMemoryView`].
#[derive(Debug)]
pub enum MemoryViewBuffer {
    /// Immutable bytes; the view exposes them read-only.
    Bytes(SharedSlice<u8>),
    /// Mutable bytearray; the view participates in `bytearray`'s
    /// shared-state semantics so writes through the view land in
    /// the underlying buffer.
    ByteArray(Rc<RefCell<Vec<u8>>>),
    /// A raw shared-memory region (`mmap`, `shared_memory`). Writes land
    /// in the region so other threads/processes mapping it observe them.
    Shared(Rc<dyn SharedMemBuffer>),
}

impl MemoryViewBuffer {
    /// A read-only slice over the *entire* backing region. For `Shared`
    /// this aliases the live mapping; for `Bytes`/`ByteArray` it borrows
    /// the owned buffer. The returned slice is valid for `'a` because the
    /// backing is kept alive by `self`.
    ///
    /// # Safety / aliasing
    /// For `Shared`, the region is intentionally aliased shared memory; do
    /// not hold the returned slice across a write through the same view.
    pub fn with_read<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        match self {
            MemoryViewBuffer::Bytes(b) => f(b),
            MemoryViewBuffer::ByteArray(b) => f(&b.borrow()),
            MemoryViewBuffer::Shared(s) => {
                let slice = unsafe { std::slice::from_raw_parts(s.data_ptr(), s.byte_len()) };
                f(slice)
            }
        }
    }

    /// A mutable slice over the entire backing region, or `None` for a
    /// read-only backing (`Bytes`, or an `ACCESS_READ` `Shared`).
    pub fn with_write<R>(&self, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        match self {
            MemoryViewBuffer::Bytes(_) => None,
            MemoryViewBuffer::ByteArray(b) => Some(f(&mut b.borrow_mut())),
            MemoryViewBuffer::Shared(s) => {
                if s.is_readonly() {
                    return None;
                }
                let slice = unsafe { std::slice::from_raw_parts_mut(s.data_ptr(), s.byte_len()) };
                Some(f(slice))
            }
        }
    }
}

/// `memoryview(obj)` — a thin window into another bytes-like object.
/// We only implement the byte-format minimum CPython itself ships
/// (`format='B'`, `itemsize=1`, `ndim=1`). NumPy-style N-dimensional
/// views are RFC 0023 future work; the surface is enough for
/// `pickle.PickleBuffer`, `socket.recv_into`, and the standard
/// `memoryview(b'hello').tobytes()` patterns.
/// The unsigned-byte format `"B"`, one shared string for every view.
fn unsigned_byte_format() -> SharedStr {
    match Object::from_static("B") {
        Object::Str(s) => s,
        _ => SharedStr::from("B"),
    }
}

#[derive(Debug)]
pub struct PyMemoryView {
    pub buffer: MemoryViewBuffer,
    /// Inclusive start offset into the buffer (in bytes).
    pub start: Cell<usize>,
    /// Logical size of the view, in bytes (`nbytes` == `product(shape) *
    /// itemsize`). For a contiguous view this is also the width of the
    /// `[start..start+len]` window; for a strided view it is the number of
    /// bytes `tobytes()` materialises, not the span of the buffer it walks.
    pub len: Cell<usize>,
    pub readonly: Cell<bool>,
    pub released: Cell<bool>,
    pub format: RefCell<SharedStr>,
    pub itemsize: Cell<usize>,
    /// Logical dimensions, in *elements*. Empty means "derive a 1-D
    /// `[len / itemsize]` shape", which keeps every simple constructor a
    /// plain literal — only `cast(shape=…)` and strided slicing store an
    /// explicit shape.
    pub shape: RefCell<Vec<usize>>,
    /// Per-dimension stride, in *bytes*. Empty means "derive the
    /// C-contiguous strides for `shape`". A negative stride (from a
    /// `seq[::-1]`-style slice) marks the view non-contiguous.
    pub strides: RefCell<Vec<isize>>,
    /// PEP 3118 suboffsets, in bytes. Empty means "no indirection"
    /// (CPython's all-`-1` case). An entry `>= 0` marks a PIL-style
    /// indirect dimension: after adding `index * stride`, the pointer at
    /// that address is dereferenced and `suboffsets[dim]` added. Only a
    /// [`MemoryViewBuffer::Shared`] backing (a live C exporter's memory)
    /// can carry suboffsets — element access chases raw pointers, which
    /// may land outside the root allocation.
    pub suboffsets: RefCell<Vec<isize>>,
    /// The object the buffer was exported from — CPython's `mv.obj`
    /// (`view->obj`). `None` when unknown; the attribute getter then
    /// reconstructs a bytes-like from the backing buffer.
    pub exporter: RefCell<Option<Object>>,
    /// True for a 0-dimensional (scalar) view — PEP 3118 `ndim == 0`, as
    /// exported by ctypes scalars. Distinguished from an empty stored
    /// `shape`, which means "derive the 1-D layout".
    pub zero_dim: Cell<bool>,
    /// Cached content hash (CPython `mv->hash`), `-1` when not yet computed.
    /// Once set, `hash(mv)` keeps answering it even after `release()` —
    /// "releasing the memoryview keeps the stored hash value (as with
    /// weakrefs)" (test_memoryview.test_hash).
    pub hash: Cell<i64>,
    /// Re-entrancy guard for `memory_hash` (CPython `mv->exports`, gh-142664):
    /// while the exporter's `__hash__` runs, `release()` must fail with
    /// BufferError instead of freeing the buffer out from under the hash.
    pub exports: Cell<u32>,
    /// PEP 688: the memoryview object a Python-level `__buffer__` returned
    /// when this view was constructed (`memoryview(obj)` over a class with
    /// `def __buffer__`). Kept so releasing this view can hand the *same
    /// object* to the exporter's `__release_buffer__`
    /// (test_buffer.test_same_buffer_returned asserts identity). `None`
    /// for views over native buffers. Views of this view share it: the last
    /// one to be released gives it back.
    pub release_inner: RefCell<Option<std::sync::Arc<Object>>>,
    /// CPython's `_Py_MEMORYVIEW_RESTRICTED` (PEP 688): set on the view
    /// passed to `__release_buffer__` — further exports (`memoryview(mv)`,
    /// `cast`, `toreadonly`, slicing, `__buffer__`) raise ValueError,
    /// while reads (`tobytes`) and `release` stay legal.
    pub restricted: Cell<bool>,
}

impl PyMemoryView {
    pub fn from_bytes(b: SharedSlice<u8>) -> Self {
        let len = b.len();
        Self {
            buffer: MemoryViewBuffer::Bytes(b),
            start: Cell::new(0),
            len: Cell::new(len),
            readonly: Cell::new(true),
            released: Cell::new(false),
            format: RefCell::new(unsigned_byte_format()),
            itemsize: Cell::new(1),
            shape: RefCell::new(Vec::new()),
            strides: RefCell::new(Vec::new()),
            suboffsets: RefCell::new(Vec::new()),
            exporter: RefCell::new(None),
            zero_dim: Cell::new(false),
            hash: Cell::new(-1),
            exports: Cell::new(0),
            release_inner: RefCell::new(None),
            restricted: Cell::new(false),
        }
    }

    /// `memoryview(mmap_or_shm)` — a window over a raw shared-memory
    /// region. Writable unless the region is `ACCESS_READ`.
    pub fn from_shared(buf: Rc<dyn SharedMemBuffer>) -> Self {
        let len = buf.byte_len();
        let readonly = buf.is_readonly();
        Self {
            buffer: MemoryViewBuffer::Shared(buf),
            start: Cell::new(0),
            len: Cell::new(len),
            readonly: Cell::new(readonly),
            released: Cell::new(false),
            format: RefCell::new(unsigned_byte_format()),
            itemsize: Cell::new(1),
            shape: RefCell::new(Vec::new()),
            strides: RefCell::new(Vec::new()),
            suboffsets: RefCell::new(Vec::new()),
            exporter: RefCell::new(None),
            zero_dim: Cell::new(false),
            hash: Cell::new(-1),
            exports: Cell::new(0),
            release_inner: RefCell::new(None),
            restricted: Cell::new(false),
        }
    }

    pub fn from_bytearray(b: Rc<RefCell<Vec<u8>>>) -> Self {
        let len = b.borrow().len();
        // The view is a live buffer export: the bytearray cannot be
        // resized until this view is released/dropped (CPython
        // `ob_exports`).
        bytearray_export_acquire(&b);
        Self {
            buffer: MemoryViewBuffer::ByteArray(b),
            start: Cell::new(0),
            len: Cell::new(len),
            readonly: Cell::new(false),
            released: Cell::new(false),
            format: RefCell::new(unsigned_byte_format()),
            itemsize: Cell::new(1),
            shape: RefCell::new(Vec::new()),
            strides: RefCell::new(Vec::new()),
            suboffsets: RefCell::new(Vec::new()),
            exporter: RefCell::new(None),
            zero_dim: Cell::new(false),
            hash: Cell::new(-1),
            exports: Cell::new(0),
            release_inner: RefCell::new(None),
            restricted: Cell::new(false),
        }
    }

    /// 1-D contiguous view over an already-materialised buffer. Used by the
    /// C-API `PyMemoryView_*` constructors, which copy the exporter's bytes
    /// into a fresh, flat buffer (so there is no external bytearray export to
    /// account for). `shape`/`strides` are left empty to derive the 1-D
    /// layout from `len`/`itemsize`.
    pub fn contiguous_1d(
        buffer: MemoryViewBuffer,
        len: usize,
        readonly: bool,
        format: String,
        itemsize: usize,
    ) -> Self {
        Self {
            buffer,
            start: Cell::new(0),
            len: Cell::new(len),
            readonly: Cell::new(readonly),
            released: Cell::new(false),
            format: RefCell::new(SharedStr::from(format)),
            itemsize: Cell::new(itemsize),
            shape: RefCell::new(Vec::new()),
            strides: RefCell::new(Vec::new()),
            suboffsets: RefCell::new(Vec::new()),
            exporter: RefCell::new(None),
            zero_dim: Cell::new(false),
            hash: Cell::new(-1),
            exports: Cell::new(0),
            release_inner: RefCell::new(None),
            restricted: Cell::new(false),
        }
    }

    /// Same backing buffer, same window — `memoryview(mv)`. Takes its
    /// own buffer export, like CPython.
    pub fn shallow_clone(&self) -> Self {
        let buffer = match &self.buffer {
            MemoryViewBuffer::Bytes(b) => MemoryViewBuffer::Bytes(b.clone()),
            MemoryViewBuffer::ByteArray(b) => {
                if !self.released.get() {
                    bytearray_export_acquire(b);
                }
                MemoryViewBuffer::ByteArray(b.clone())
            }
            MemoryViewBuffer::Shared(s) => MemoryViewBuffer::Shared(s.clone()),
        };
        // (Guard-free reads where no borrow is live: cloning these runs no
        // code. A cell borrowed mutably takes the checked borrow, which
        // reports it.)
        fn read<T: Clone>(cell: &RefCell<T>) -> T {
            // SAFETY: the view ends with the clone, which runs no code.
            match unsafe { cell.peek() } {
                Some(v) => v.clone(),
                None => cell.borrow().clone(),
            }
        }
        Self {
            buffer,
            start: Cell::new(self.start.get()),
            len: Cell::new(self.len.get()),
            readonly: Cell::new(self.readonly.get()),
            released: Cell::new(self.released.get()),
            format: RefCell::new(read(&self.format)),
            itemsize: Cell::new(self.itemsize.get()),
            shape: RefCell::new(read(&self.shape)),
            strides: RefCell::new(read(&self.strides)),
            suboffsets: RefCell::new(read(&self.suboffsets)),
            exporter: RefCell::new(read(&self.exporter)),
            zero_dim: Cell::new(self.zero_dim.get()),
            // A fresh object: the hash cache and re-entrancy guard are
            // per-view state, not shared with the source.
            hash: Cell::new(-1),
            exports: Cell::new(0),
            release_inner: RefCell::new(read(&self.release_inner)),
            restricted: Cell::new(false),
        }
    }

    /// A live view of `len` bytes from `start` of this one's buffer, for a
    /// view in the derived one-dimensional layout (no stored shape,
    /// strides or suboffsets): `mv[i:j]`. As [`Self::shallow_clone`], with
    /// the empty layout vectors made new rather than copied.
    pub(crate) fn plain_subview(&self, start: usize, len: usize) -> Self {
        let buffer = match &self.buffer {
            MemoryViewBuffer::Bytes(b) => MemoryViewBuffer::Bytes(b.clone()),
            MemoryViewBuffer::ByteArray(b) => {
                bytearray_export_acquire(b);
                MemoryViewBuffer::ByteArray(b.clone())
            }
            MemoryViewBuffer::Shared(s) => MemoryViewBuffer::Shared(s.clone()),
        };
        // SAFETY: the views end with the clones, which run no code.
        let (format, exporter) = unsafe {
            (
                match self.format.peek() {
                    Some(f) => f.clone(),
                    None => self.format.borrow().clone(),
                },
                match self.exporter.peek() {
                    Some(e) => e.clone(),
                    None => self.exporter.borrow().clone(),
                },
            )
        };
        Self {
            buffer,
            start: Cell::new(start),
            len: Cell::new(len),
            readonly: Cell::new(self.readonly.get()),
            released: Cell::new(false),
            format: RefCell::new(format),
            itemsize: Cell::new(self.itemsize.get()),
            shape: RefCell::new(Vec::new()),
            strides: RefCell::new(Vec::new()),
            suboffsets: RefCell::new(Vec::new()),
            exporter: RefCell::new(exporter),
            zero_dim: Cell::new(false),
            hash: Cell::new(-1),
            exports: Cell::new(0),
            release_inner: RefCell::new(self.release_inner.borrow().clone()),
            restricted: Cell::new(false),
        }
    }

    /// Whether two views window the same backing buffer (identity, not
    /// content) — `bytearray.__release_buffer__` validation.
    pub fn shares_buffer(&self, other: &PyMemoryView) -> bool {
        match (&self.buffer, &other.buffer) {
            (MemoryViewBuffer::Bytes(a), MemoryViewBuffer::Bytes(b)) => ThinArc::ptr_eq(a, b),
            (MemoryViewBuffer::ByteArray(a), MemoryViewBuffer::ByteArray(b)) => Rc::ptr_eq(a, b),
            (MemoryViewBuffer::Shared(a), MemoryViewBuffer::Shared(b)) => {
                std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b))
            }
            _ => false,
        }
    }

    /// `memoryview.release()` — drop the buffer export and mark the
    /// view unusable. Idempotent.
    pub fn release(&self) {
        if !self.released.replace(true) {
            // Drop the exporter reference now: CPython's `memory_release`
            // decrefs `view.obj` immediately, and test_buffer's chained
            // release test relies on the exporter deallocating (and thus
            // releasing *its* consumed buffers) before outer views exit.
            let exporter = self.exporter.borrow_mut().take();
            let lent = self.release_inner.borrow_mut().take();
            if let (Some(lent), Some(exporter)) = (lent, &exporter) {
                if let Some(lent) = std::sync::Arc::into_inner(lent) {
                    give_back(lent, exporter);
                }
            }
            drop(exporter);
            match &self.buffer {
                MemoryViewBuffer::ByteArray(b) => bytearray_export_release(b),
                // Notify the shared region so it can release its underlying
                // export as soon as no *unreleased* view remains
                // (`_testbuffer.ndarray` counts exports and refuses
                // `push`/`pop` until they drop).
                MemoryViewBuffer::Shared(r) => {
                    r.on_view_release(Rc::strong_count(r));
                }
                MemoryViewBuffer::Bytes(_) => {}
            }
        }
    }

    /// Logical dimensions in elements. An empty stored `shape` derives the
    /// 1-D `[nbytes / itemsize]` layout that every plain constructor uses.
    pub fn shape_dims(&self) -> Vec<usize> {
        if self.zero_dim.get() {
            return Vec::new();
        }
        let stored = self.shape.borrow();
        if !stored.is_empty() {
            return stored.clone();
        }
        let itemsize = self.itemsize.get().max(1);
        vec![self.len.get() / itemsize]
    }

    /// Per-dimension stride in bytes. An empty stored `strides` derives the
    /// C-contiguous layout for the current `shape`.
    pub fn stride_bytes(&self) -> Vec<isize> {
        let stored = self.strides.borrow();
        if !stored.is_empty() {
            return stored.clone();
        }
        c_contiguous_strides(&self.shape_dims(), self.itemsize.get().max(1))
    }

    pub fn ndim(&self) -> usize {
        self.shape_dims().len()
    }

    /// True when any dimension carries a PEP 3118 suboffset (a PIL-style
    /// indirect view over a C exporter) — element access must chase
    /// pointers instead of computing a linear byte offset.
    pub fn has_suboffsets(&self) -> bool {
        self.suboffsets.borrow().iter().any(|&s| s >= 0)
    }

    /// True when the elements sit back-to-back in C (row-major) order, so a
    /// plain `[start..start+nbytes]` slice yields them. Anything with a
    /// negative or gapped stride (e.g. `mv[::-1]`, `mv[::2]`) or with
    /// suboffsets is not.
    pub fn is_c_contiguous(&self) -> bool {
        // (The derived layout, no suboffsets or stored strides, read
        // guard-free: the common one-dimensional view.)
        // SAFETY: views that end at once; nothing here runs code.
        if unsafe { self.suboffsets.peek() }.is_some_and(Vec::is_empty)
            && unsafe { self.strides.peek() }.is_some_and(Vec::is_empty)
        {
            return true;
        }
        if self.has_suboffsets() {
            return false;
        }
        let stored = self.strides.borrow();
        if stored.is_empty() {
            return true; // derived strides are C-contiguous by construction
        }
        drop(stored);
        // CPython `_IsCContiguous`: zero-length buffers are trivially
        // contiguous; axes of length 0/1 impose no stride constraint.
        let shape = self.shape_dims();
        if shape.iter().product::<usize>() == 0 {
            return true;
        }
        let strides = self.stride_bytes();
        let mut sd = self.itemsize.get().max(1) as isize;
        for d in (0..shape.len()).rev() {
            let dim = shape[d];
            if dim > 1 && strides[d] != sd {
                return false;
            }
            sd *= dim as isize;
        }
        true
    }

    /// Fortran (column-major) contiguity, per CPython's
    /// `_IsFortranContiguous`: the *first* axis has stride
    /// `itemsize`, each later axis multiplies up. Axes of length 0/1
    /// impose no constraint.
    pub fn is_f_contiguous(&self) -> bool {
        if self.has_suboffsets() {
            return false;
        }
        let shape = self.shape_dims();
        if shape.iter().product::<usize>() == 0 {
            return true;
        }
        let strides = self.stride_bytes();
        let mut sd = self.itemsize.get().max(1) as isize;
        for (d, &dim) in shape.iter().enumerate() {
            if dim > 1 && strides[d] != sd {
                return false;
            }
            sd *= dim as isize;
        }
        true
    }

    /// Linear byte offset (into the backing buffer) of the element at the
    /// already-normalized multi-index `idxs`. Only meaningful when the
    /// view has no suboffsets.
    fn element_linear_offset(&self, idxs: &[usize]) -> usize {
        let strides = self.stride_bytes();
        let mut off = self.start.get() as isize;
        for (d, &i) in idxs.iter().enumerate() {
            off += i as isize * strides[d];
        }
        off.max(0) as usize
    }

    /// PEP 3118 `PyBuffer_GetPointer` for an indirect (suboffsets) view:
    /// walk each dimension adding `index * stride`, dereferencing through
    /// the stored pointer (plus `suboffsets[dim]`) whenever the dimension
    /// is indirect. Requires a `Shared` backing — the pointers reference
    /// live C exporter memory outside the linear window model.
    fn element_indirect_ptr(&self, idxs: &[usize]) -> Option<*mut u8> {
        let MemoryViewBuffer::Shared(s) = &self.buffer else {
            return None;
        };
        let strides = self.stride_bytes();
        let subs = self.suboffsets.borrow();
        let mut ptr = unsafe { s.data_ptr().add(self.start.get()) };
        for (d, &i) in idxs.iter().enumerate() {
            ptr = unsafe { ptr.offset(i as isize * strides[d]) };
            if subs.get(d).copied().unwrap_or(-1) >= 0 {
                // The exporter stores a pointer at this element address; the
                // address is only guaranteed byte-aligned, so read unaligned.
                let deref = unsafe { ptr.cast::<*mut u8>().read_unaligned() };
                if deref.is_null() {
                    return None;
                }
                ptr = unsafe { deref.offset(subs[d]) };
            }
        }
        Some(ptr)
    }

    /// Pass the `itemsize` bytes of the element at (normalized)
    /// multi-index `idxs` to `f`. Handles both linear (strided) and
    /// indirect (suboffsets) views. `None` means the address could not be
    /// resolved (out-of-window offset or a NULL indirect pointer) — an
    /// exporter-side inconsistency, not a user error.
    pub fn read_element<R>(&self, idxs: &[usize], f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let itemsize = self.itemsize.get().max(1);
        if self.has_suboffsets() {
            let ptr = self.element_indirect_ptr(idxs)?;
            let slice = unsafe { std::slice::from_raw_parts(ptr, itemsize) };
            return Some(f(slice));
        }
        let off = self.element_linear_offset(idxs);
        self.buffer.with_read(|all| {
            if off + itemsize <= all.len() {
                Some(f(&all[off..off + itemsize]))
            } else {
                None
            }
        })
    }

    /// Write `data` (exactly `itemsize` bytes) over the element at
    /// (normalized) multi-index `idxs`. `None` means the backing is
    /// read-only or the address could not be resolved.
    pub fn write_element(&self, idxs: &[usize], data: &[u8]) -> Option<()> {
        if self.has_suboffsets() {
            if let MemoryViewBuffer::Shared(s) = &self.buffer {
                if s.is_readonly() {
                    return None;
                }
            }
            let ptr = self.element_indirect_ptr(idxs)?;
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
            return Some(());
        }
        let off = self.element_linear_offset(idxs);
        self.buffer
            .with_write(|all| {
                if off + data.len() <= all.len() {
                    all[off..off + data.len()].copy_from_slice(data);
                    true
                } else {
                    false
                }
            })
            .and_then(|ok| ok.then_some(()))
    }

    /// Materialise the view's elements in C order. Contiguous views take the
    /// fast `[start..start+nbytes]` path; strided/reversed views are gathered
    /// element-by-element following `strides`, exactly like CPython's
    /// `memoryview.tobytes()`.
    /// `f` on the view's bytes: where they are for a C-contiguous view,
    /// gathered first for any other (see [`Self::to_bytes`]).
    pub fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        if self.is_c_contiguous() {
            let start = self.start.get();
            let end = start + self.len.get();
            return self.buffer.with_read(|all| f(&all[start..end]));
        }
        f(&self.to_bytes())
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let itemsize = self.itemsize.get().max(1);
        if self.is_c_contiguous() {
            let start = self.start.get();
            let end = start + self.len.get();
            return self.buffer.with_read(|all| all[start..end].to_vec());
        }
        let shape = self.shape_dims();
        // A one-dimensional strided view: its elements gathered in one
        // read of the buffer (any element outside it takes the walk below,
        // which skips such elements).
        if let ([n], false) = (shape.as_slice(), self.has_suboffsets()) {
            let (n, start) = (*n, self.start.get() as isize);
            let stride = self
                .stride_bytes()
                .first()
                .copied()
                .unwrap_or(itemsize as isize);
            let gathered = self.buffer.with_read(|all| {
                let mut out = Vec::with_capacity(n * itemsize);
                for i in 0..n {
                    let off = usize::try_from(start + i as isize * stride).ok()?;
                    out.extend_from_slice(all.get(off..off + itemsize)?);
                }
                Some(out)
            });
            if let Some(out) = gathered {
                return out;
            }
        }
        let total: usize = shape.iter().product();
        let mut out = Vec::with_capacity(total * itemsize);
        let mut index = vec![0usize; shape.len()];
        for _ in 0..total {
            // `read_element` handles both linear (strided) and indirect
            // (suboffsets) addressing; unresolvable elements are skipped,
            // matching the old out-of-window behaviour.
            self.read_element(&index, |b| out.extend_from_slice(b));
            // Increment the multi-index (last axis fastest = C order).
            for d in (0..shape.len()).rev() {
                index[d] += 1;
                if index[d] < shape[d] {
                    break;
                }
                index[d] = 0;
            }
        }
        out
    }

    /// Format string with a leading native-order `@` stripped, matching
    /// CPython's `cmp_structure` (which compares `format+1` when the first
    /// byte is `@`). `memoryview(b'x')` is `"B"`; `bytes`/`bytearray` buffers
    /// are also `"B"`.
    fn norm_format(&self) -> String {
        let f = self.format.borrow();
        let f: &str = &f;
        f.strip_prefix('@').unwrap_or(f).to_owned()
    }

    /// `memoryview == memoryview` per CPython's `memory_richcompare`:
    /// equal when ndim and shape match and each element's *unpacked
    /// value* compares equal. Formats may differ (`'<i'` vs `'>h'` with
    /// the same values are equal); multi-member struct formats compare
    /// as tuples; float comparison is by value, so NaN elements are
    /// never equal (CPython `unpack_cmp` / `struct_get_unpacker`).
    /// (Released views are handled by the caller as identity
    /// comparison.)
    pub fn buffer_eq(&self, other: &PyMemoryView) -> bool {
        if self.released.get() || other.released.get() {
            return false;
        }
        let shape = self.shape_dims();
        if shape != other.shape_dims() || self.zero_dim.get() != other.zero_dim.get() {
            return false;
        }
        let fmt_a = self.norm_format();
        let fmt_b = other.norm_format();
        // Byte fast path: identical unsigned-byte views compare by raw
        // content (the only format whose value order equals byte order
        // regardless of layout).
        if fmt_a == "B" && fmt_b == "B" {
            return self.with_bytes(|a| other.with_bytes(|b| a == b));
        }
        // (Ints of one native kind are equal as their bytes are.)
        let same = fmt_a == fmt_b && self.itemsize.get() == other.itemsize.get();
        if same
            && matches!(
                fmt_a.as_str(),
                "b" | "h" | "H" | "i" | "I" | "l" | "L" | "q" | "Q" | "n" | "N" | "c"
            )
        {
            return self.with_bytes(|a| other.with_bytes(|b| a == b));
        }
        // (One dimension of one-item formats: each side's items at once.)
        if shape.len() == 1 && !self.has_suboffsets() && !other.has_suboffsets() {
            let plain =
                |f: &str| f.len() == 1 && f.bytes().all(|c| b"bBhHiIlLqQnNfde?".contains(&c));
            if plain(&fmt_a) && plain(&fmt_b) {
                if let (Ok(a), Ok(b)) = (
                    crate::mv_element_objects(self),
                    crate::mv_element_objects(other),
                ) {
                    return a.len() == b.len() && a.iter().zip(&b).all(|(x, y)| x.eq_value(y));
                }
            }
        }
        let total: usize = shape.iter().product();
        let mut index = vec![0usize; shape.len()];
        for _ in 0..total {
            let va = self.read_element(&index, |b| {
                crate::stdlib::struct_mod::unpack_element(&fmt_a, b)
            });
            let vb = other.read_element(&index, |b| {
                crate::stdlib::struct_mod::unpack_element(&fmt_b, b)
            });
            let (Some(Ok(va)), Some(Ok(vb))) = (va, vb) else {
                // Unresolvable address or a format the struct module
                // can't unpack — CPython returns NotImplemented, which
                // grades as "not equal" here.
                return false;
            };
            if va.len() != vb.len() {
                return false;
            }
            // (By value, so that a NaN's bytes aren't equal to themselves.)
            if !va.iter().zip(&vb).all(|(x, y)| x.eq_value(y)) {
                return false;
            }
            for d in (0..shape.len()).rev() {
                index[d] += 1;
                if index[d] < shape[d] {
                    break;
                }
                index[d] = 0;
            }
        }
        true
    }

    /// `memoryview == bytes`/`bytearray`. A bytes-like exposes a 1-D `"B"`,
    /// itemsize-1 buffer, so the view is only equal when it has that same
    /// shape and its bytes match.
    pub fn eq_byte_slice(&self, bytes: &[u8]) -> bool {
        if self.released.get() {
            return false;
        }
        self.norm_format() == "B" && self.itemsize.get() == 1 && self.ndim() == 1 && {
            self.to_bytes() == bytes
        }
    }
}

/// C-contiguous (row-major) byte strides for `shape` at the given itemsize:
/// the last axis has stride `itemsize`, each earlier axis multiplies up.
pub fn c_contiguous_strides(shape: &[usize], itemsize: usize) -> Vec<isize> {
    let mut strides = vec![itemsize as isize; shape.len()];
    let mut acc = itemsize as isize;
    for d in (0..shape.len()).rev() {
        strides[d] = acc;
        acc *= shape[d] as isize;
    }
    strides
}

/// The last view of the memory that `exporter`'s `__buffer__` lent as the
/// memoryview `lent` is gone: its `__release_buffer__`, if a class made in
/// Python has one, runs at the next point where code can run.
#[cold]
#[inline(never)]
fn give_back(lent: Object, exporter: &Object) {
    let Object::Instance(inst) = exporter else {
        return;
    };
    match inst.cls().lookup("__release_buffer__") {
        None => {}
        Some(Object::Builtin(_)) => {
            if let Object::MemoryView(view) = &lent {
                view.release();
            }
        }
        Some(_) => {
            let owed = PyMemoryView::from_bytes(SharedSlice::from(Vec::new()));
            owed.exporter.replace(Some(exporter.clone()));
            owed.release_inner.replace(Some(std::sync::Arc::new(lent)));
            crate::vm_singletons::try_push_pending_finalizer(Object::MemoryView(Rc::new(owed)));
        }
    }
}

impl Drop for PyMemoryView {
    fn drop(&mut self) {
        self.release();
        if let MemoryViewBuffer::Shared(r) = &self.buffer {
            r.on_view_gone();
        }
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
    }
}

/// Discriminator carried on [`Object::DictView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictViewKind {
    Keys,
    Values,
    Items,
}

impl DictViewKind {
    pub fn type_name(self) -> &'static str {
        match self {
            DictViewKind::Keys => "dict_keys",
            DictViewKind::Values => "dict_values",
            DictViewKind::Items => "dict_items",
        }
    }
}

/// Live view over a backing `dict`. Iteration order mirrors the
/// underlying table. Mutations to the dict propagate through
/// the view (CPython invariant).
#[derive(Debug)]
pub struct PyDictView {
    pub dict: Rc<RefCell<DictData>>,
    pub kind: DictViewKind,
    /// Keepalive for a dict-*subclass* receiver: the view holds only the
    /// native `DictData` payload, so without this the subclass instance
    /// (and its `__del__`) would fire as soon as `A(dict)().keys()`
    /// returns (test_dict test_free_after_iterating).
    pub owner: Option<Object>,
}

/// Set-like equality for `dict_keys` / `dict_items` views (CPython
/// `dictview_richcompare`). A `dict_keys` view equals another keys view
/// when they hold the same *set* of keys (order-independent); a
/// `dict_items` view equals another items view when they hold the same set
/// of `(key, value)` pairs — i.e. dict equality. `dict_values` views are
/// **not** set-like and only ever compare equal by identity, so they fall
/// through to the caller's identity tail.
fn dict_view_set_eq(a: &PyDictView, b: &PyDictView) -> bool {
    if a.kind != b.kind {
        return false;
    }
    match a.kind {
        DictViewKind::Values => false,
        DictViewKind::Keys => {
            let da = a.dict.borrow();
            let db = b.dict.borrow();
            da.len() == db.len() && da.iter().all(|(k, _)| db.contains_key(k))
        }
        DictViewKind::Items => {
            let da = a.dict.borrow();
            let db = b.dict.borrow();
            da.len() == db.len()
                && da.iter().all(|(k, v)| match db.get(k) {
                    Some(v2) => v.is_same(v2) || v.eq_value(v2),
                    None => false,
                })
        }
    }
}

/// Internal payload for [`Object::StaticMethod`] / [`Object::ClassMethod`].
///
/// Besides the wrapped callable, CPython's `classmethod` and
/// `staticmethod` objects carry a real instance `__dict__` which the
/// constructor seeds with the functools-wrapper attributes copied from
/// the wrapped function (bpo-43682). Arbitrary attributes can be set on
/// the wrapper afterwards (`cm.x = 42`).
#[derive(Debug)]
pub struct MethodWrapper {
    /// The wrapped callable. Interior-mutable because CPython's
    /// `classmethod`/`staticmethod` set `sm_callable`/`cm_callable` in
    /// `__init__` (not `__new__`), so a subclass that overrides
    /// `__init__` without chaining leaves `__func__` as `None`
    /// (test_descr `test_classmethod_new` / `test_staticmethod_new`).
    func: RefCell<Object>,
    pub dict: Rc<RefCell<DictData>>,
}

impl MethodWrapper {
    pub fn new(func: Object) -> Rc<Self> {
        let dict = Self::wrapper_dict_for(&func);
        Rc::new(Self {
            func: RefCell::new(func),
            dict: Rc::new(RefCell::new(dict)),
        })
    }

    /// CPython's `functools.WRAPPER_ASSIGNMENTS` copy that `cm_init` /
    /// `sm_init` perform: seed the wrapper's instance dict from the
    /// wrapped callable.
    fn wrapper_dict_for(func: &Object) -> DictData {
        match func {
            // Copy `functools.WRAPPER_ASSIGNMENTS` from a plain function
            // (CPython skips attributes the callable doesn't have, and
            // only functions are guaranteed to carry all five).
            Object::Function(f) => {
                let code = f.code();
                // The function's own objects, so that `wrapper.__name__ is
                // func.__name__` (CPython stores one object per
                // attribute): what a slot that was never set reads as is
                // laid down in the function too.
                let pinned = |name: &'static str, compute: &dyn Fn() -> Object| {
                    f.slot(name).unwrap_or_else(|| {
                        let v = compute();
                        f.set_slot(name, v.clone());
                        v
                    })
                };
                let name = pinned("__name__", &|| Object::from_str(f.name.clone()));
                let qualname = pinned("__qualname__", &|| Object::from_str(code.qualname.clone()));
                let module = pinned("__module__", &|| {
                    f.globals
                        .borrow()
                        .get(&DictKey(Object::from_static("__name__")))
                        .cloned()
                        .unwrap_or(Object::None)
                });
                // (`None` is one object wherever it is read.)
                let doc = match f.slot("__doc__") {
                    Some(doc) => doc,
                    None if !code.has_docstring => Object::None,
                    None => pinned("__doc__", &|| {
                        crate::builtins::code_docstring(&code).unwrap_or(Object::None)
                    }),
                };
                // 3.14 (PEP 749, gh-125017): `__annotations__` and
                // `__annotate__` are no longer copied eagerly; they are
                // getsets that lazily pull from the wrapped callable and
                // cache the result in the wrapper's dict (see `load_attr`).
                let mut map = DictMap::with_capacity_and_hasher(4, crate::fasthash::FxBuildHasher);
                for (k, v) in [
                    ("__module__", module),
                    ("__name__", name),
                    ("__qualname__", qualname),
                    ("__doc__", doc),
                ] {
                    let key = crate::fn_slot_key(k).expect("a function slot");
                    map.insert(DictKey(key.clone()), v);
                }
                DictData::from(map)
            }
            // Builtin callables: no seeding. (Also load-bearing: these
            // wrappers are built *during* `builtin_types()` init, so
            // this arm must not call back into the type registry.)
            Object::Builtin(_) => DictData::default(),
            // Non-function callables only carry the attributes they
            // actually have; for builtin singletons/values that is just
            // the type docstring (`staticmethod(None).__dict__` ==
            // `{'__doc__': None.__doc__}`).
            other => {
                let cls = crate::builtins::class_of(other);
                match crate::builtin_type_doc(&cls.name) {
                    Some(doc) if cls.flags.is_builtin => [(
                        DictKey(Object::from_static("__doc__")),
                        Object::from_static(doc),
                    )]
                    .into_iter()
                    .collect(),
                    _ => DictData::default(),
                }
            }
        }
    }

    /// The wrapped callable (a clone of the current value).
    pub fn func(&self) -> Object {
        self.func.borrow().clone()
    }

    /// Replace the wrapped callable and re-seed the wrapper dict from it,
    /// matching CPython's `cm_init`/`sm_init` (which set the callable and
    /// run the functools-wraps copy). A subclass that overrides
    /// `__init__` without chaining never reaches here, so its `__func__`
    /// stays `None`.
    pub fn set_func(&self, func: Object) {
        *self.dict.borrow_mut() = Self::wrapper_dict_for(&func);
        *self.func.borrow_mut() = func;
    }
}

/// Internal payload for [`Object::Property`].
///
/// All four members are interior-mutable: CPython's `property.__doc__`
/// is a writable member (`namedtuple` field docs are patched in place:
/// `Point.x.__doc__ = …`), and `property_init` *re-initialises the
/// existing object* — a `property` subclass whose `__init__` chains
/// `super().__init__(fget, doc=doc)` (werkzeug's `cached_property`)
/// mutates the descriptor that `type.__call__` already allocated.
#[derive(Debug)]
pub struct PyProperty {
    pub fget: RefCell<Object>,
    pub fset: RefCell<Object>,
    pub fdel: RefCell<Object>,
    pub doc: RefCell<Object>,
    /// CPython 3.13 `prop_name` (gh-98963): recorded by `__set_name__`
    /// during class creation and surfaced as `prop.__name__` and in the
    /// "property 'x' of 'C' object has no getter" error family. `None`
    /// means *unset* (distinct from an explicit `p.__name__ = None`,
    /// which stores `Some(Object::None)`).
    pub name: RefCell<Option<Object>>,
    /// CPython `getter_doc`: whether `doc` was harvested from the
    /// getter's `__doc__` (as opposed to passed explicitly). Drives
    /// `property_copy`: a getter-derived doc is *not* carried over to
    /// the copy, so the new getter's own docstring wins.
    pub getter_doc: Cell<bool>,
}

impl Drop for PyProperty {
    fn drop(&mut self) {
        // See `BuiltinFn::drop`.
        crate::descr_registry::forget(std::ptr::from_ref(self).cast::<()>() as usize);
    }
}

impl PyProperty {
    pub fn new(fget: Object, fset: Object, fdel: Object, doc: Object) -> Self {
        Self {
            fget: RefCell::new(fget),
            fset: RefCell::new(fset),
            fdel: RefCell::new(fdel),
            doc: RefCell::new(doc),
            name: RefCell::new(None),
            getter_doc: Cell::new(false),
        }
    }

    /// Current getter.
    pub fn fget(&self) -> Object {
        self.fget.borrow().clone()
    }

    /// The getter, viewed in place.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`]: the view ends before anything
    /// that could replace the getter runs (the caller keeps what it
    /// calls alive itself).
    #[inline]
    pub(crate) unsafe fn fget_peek(&self) -> Option<&Object> {
        // SAFETY: forwarded contract.
        unsafe { self.fget.peek() }
    }

    /// Current setter.
    pub fn fset(&self) -> Object {
        self.fset.borrow().clone()
    }

    /// Current deleter.
    pub fn fdel(&self) -> Object {
        self.fdel.borrow().clone()
    }

    /// Current `__doc__` value.
    pub fn doc(&self) -> Object {
        self.doc.borrow().clone()
    }

    /// CPython `property_init`: replace all four members in place and
    /// forget any `__set_name__`-recorded name (re-initialisation makes
    /// the descriptor anonymous again).
    pub fn reinit(&self, fget: Object, fset: Object, fdel: Object, doc: Object) {
        *self.fget.borrow_mut() = fget;
        *self.fset.borrow_mut() = fset;
        *self.fdel.borrow_mut() = fdel;
        *self.doc.borrow_mut() = doc;
        *self.name.borrow_mut() = None;
        self.getter_doc.set(false);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyAttr {
    Get,
    Set,
    Del,
}

/// Internal payload for [`Object::SlotDescriptor`].
#[derive(Debug)]
pub struct SlotDescriptor {
    /// The attribute name this slot guards. Used both for storage in
    /// the instance dict and for error messages.
    pub name: String,
    /// The class that declared this slot, kept by name for nicer
    /// error messages (we do not need a hard reference back to the
    /// type for correctness).
    pub class_name: String,
    /// Value reported when the slot is unset. `__slots__` members have
    /// none (an unset slot raises `AttributeError`); the exception
    /// pseudo-slots (`BaseException.args`/`__context__`/`errno`/…)
    /// mirror CPython's getset/member defaults — `()`, `None`, `False`
    /// — so a freshly constructed, never-raised instance still answers.
    pub default: Option<Object>,
    /// CPython `Py_READONLY` members (`BaseExceptionGroup.message` /
    /// `.exceptions`): attribute assignment and deletion raise
    /// `AttributeError("readonly attribute")`; only internal
    /// `slot_set` writes land.
    pub readonly: bool,
    /// Docstring surfaced as `__doc__` — the `__dict__`/`__weakref__`
    /// getsets carry CPython's fixed text ("dictionary for instance
    /// variables", …); plain `__slots__` members have none. pydoc
    /// renders it under the descriptor's summary line.
    pub doc: Option<&'static str>,
    /// The declaring type, for `__objclass__`. Weak: the type's dict
    /// owns the descriptor, so a strong ref would be a guaranteed
    /// cycle. `None` for descriptors built before their type exists
    /// (exception pseudo-slots), which resolve by `class_name` instead.
    pub objclass: RefCell<Option<crate::sync::Weak<crate::types::TypeObject>>>,
}

impl SlotDescriptor {
    /// Whether this is the `__dict__` or `__weakref__` that a class gives
    /// its instances: a `getset_descriptor`, as CPython's `type_new` makes
    /// them, where a name listed in `__slots__` is a `member_descriptor`.
    pub fn is_getset(&self) -> bool {
        matches!(self.name.as_str(), "__dict__" | "__weakref__")
    }
}

/// Set backing for [`Object::Set`] and [`Object::FrozenSet`]: the dict
/// table's layout without values (see [`crate::dictmap::SetMap`]).
pub type SetData = crate::dictmap::SetMap;

/// Backing object for [`Object::FrozenSet`]: the element storage plus a
/// lazily-computed hash cache.
///
/// CPython caches `frozenset_hash` in the object's `so_hash` field
/// (`Objects/setobject.c`) because a frozenset is immutable, so its hash
/// never changes. Without that cache, `hash()` re-walks the whole
/// structure every call — and for *nested* frozensets (e.g. the von
/// Neumann ordinals built by `test_set`'s `test_hash_effectiveness`) the
/// recursion is exponential, turning a sub-second test into minutes.
///
/// [`Deref`](std::ops::Deref)s to [`SetData`] so the many read sites that
/// call `.iter()`/`.len()`/`.contains()` keep working unchanged.
pub struct FrozenSetObj {
    data: SetData,
    /// `None` until the first `hash()`; then the bit-exact CPython hash.
    hash: crate::sync::CachedHash,
}

impl FrozenSetObj {
    pub fn new(data: SetData) -> Self {
        Self {
            data,
            hash: crate::sync::CachedHash::new(None),
        }
    }

    /// Add `key`, before any program has seen the set.
    pub fn insert(&mut self, key: DictKey) {
        self.hash = crate::sync::CachedHash::new(None);
        self.data.insert(key);
    }

    /// The cached hash, if it has already been computed.
    pub fn cached_hash(&self) -> Option<i64> {
        self.hash.get()
    }

    /// Memoise the computed hash for subsequent `hash()` calls.
    pub fn store_hash(&self, value: i64) {
        self.hash.store(value);
    }
}

impl Drop for FrozenSetObj {
    fn drop(&mut self) {
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
    }
}

impl std::ops::Deref for FrozenSetObj {
    type Target = SetData;
    fn deref(&self) -> &SetData {
        &self.data
    }
}

impl std::fmt::Debug for FrozenSetObj {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.data.iter()).finish()
    }
}

// ---------- supporting types ----------

/// Rectangular-form complex number (RFC 0019). CPython's
/// `complex` is also stored as `(double real, double imag)`; we
/// match the layout for compatibility.
#[derive(Debug, Clone, Copy)]
pub struct PyComplex {
    pub real: f64,
    pub imag: f64,
}

impl PyComplex {
    pub fn new(real: f64, imag: f64) -> Self {
        Self { real, imag }
    }

    /// Construct from a `(real, imag)` tuple. Convenience for the
    /// many call sites that build one inline.
    pub fn from_tuple(t: (f64, f64)) -> Self {
        Self {
            real: t.0,
            imag: t.1,
        }
    }
}

/// `range(...)` bounds. `i128` so ranges straddling the `i64` boundary
/// (`range(sys.maxsize - 5, sys.maxsize + 5)`) still work; elements that
/// don't fit `i64` materialise as `Object::Long`. CPython supports
/// arbitrary ints here; bounds past `i128` (test_range's `2**200` /
/// `sys.maxsize**10` cases) spill into `big`, keeping the in-range
/// iteration fast path allocation-free for every realistic range.
#[derive(Debug, Clone)]
pub struct Range {
    pub start: i128,
    pub stop: i128,
    pub step: i128,
    /// Arbitrary-precision `(start, stop, step)` when any bound exceeds
    /// `i128`. The `i128` mirrors then hold *saturated* values (clamped
    /// to the `i128` limits) so direction/emptiness checks that only
    /// compare signs stay truthful; every value-producing operation must
    /// consult this triple first (via [`Range::bounds`] and friends).
    pub big: Option<Box<(BigInt, BigInt, BigInt)>>,
}

impl Range {
    pub fn new(start: i128, stop: i128, step: i128) -> Self {
        Self {
            start,
            stop,
            step,
            big: None,
        }
    }

    pub fn from_bigints(start: BigInt, stop: BigInt, step: BigInt) -> Self {
        use num_traits::ToPrimitive;
        match (start.to_i128(), stop.to_i128(), step.to_i128()) {
            (Some(a), Some(b), Some(c)) => Self::new(a, b, c),
            _ => {
                let clamp = |b: &BigInt| -> i128 {
                    b.to_i128()
                        .unwrap_or(if b.sign() == num_bigint::Sign::Minus {
                            i128::MIN
                        } else {
                            i128::MAX
                        })
                };
                Self {
                    start: clamp(&start),
                    stop: clamp(&stop),
                    step: clamp(&step),
                    big: Some(Box::new((start, stop, step))),
                }
            }
        }
    }

    /// The `(start, stop, step)` triple at full precision.
    pub fn bounds(&self) -> (BigInt, BigInt, BigInt) {
        match &self.big {
            Some(b) => (b.0.clone(), b.1.clone(), b.2.clone()),
            None => (
                BigInt::from(self.start),
                BigInt::from(self.stop),
                BigInt::from(self.step),
            ),
        }
    }

    pub fn start_obj(&self) -> Object {
        match &self.big {
            Some(b) => Object::int_from_bigint(b.0.clone()),
            None => int_from_i128(self.start),
        }
    }

    pub fn stop_obj(&self) -> Object {
        match &self.big {
            Some(b) => Object::int_from_bigint(b.1.clone()),
            None => int_from_i128(self.stop),
        }
    }

    pub fn step_obj(&self) -> Object {
        match &self.big {
            Some(b) => Object::int_from_bigint(b.2.clone()),
            None => int_from_i128(self.step),
        }
    }
}

/// The ints of a range whose bounds and step are machine ints, at most
/// `cap` of them, in a list sized once: `None` for any other range.
pub(crate) fn range_int_list(r: &Range, cap: usize) -> Option<Vec<Object>> {
    if r.big.is_some() {
        return None;
    }
    let start = i64::try_from(r.start).ok()?;
    let stop = i64::try_from(r.stop).ok()?;
    let step = i64::try_from(r.step).ok()?;
    // (The span of two machine ints fits a `u64`.)
    let n: u64 = if step > 0 && start < stop {
        (stop.wrapping_sub(start) as u64 - 1) / step as u64 + 1
    } else if step < 0 && start > stop {
        (start.wrapping_sub(stop) as u64 - 1) / step.unsigned_abs() + 1
    } else {
        0
    };
    if n > cap as u64 {
        return None;
    }
    let n = n as usize;
    let mut items = Vec::with_capacity(n);
    // (Every item lies between the bounds, so none overflows.)
    items.extend((0..n).map(|k| Object::Int(start.wrapping_add((k as i64).wrapping_mul(step)))));
    Some(items)
}

/// Collect an exact range whose bounds fit the inline integer lane.
/// Wider bounds and iterator objects keep their existing collection paths.
pub(crate) fn collect_small_int_range(value: &Object) -> Option<Result<Vec<Object>, RuntimeError>> {
    let Object::Range(range) = value else {
        return None;
    };
    if range.big.is_some() || range.step == 0 {
        return None;
    }
    let start = i128::from(i64::try_from(range.start).ok()?);
    let stop = i128::from(i64::try_from(range.stop).ok()?);
    let step = i128::from(i64::try_from(range.step).ok()?);
    // The widened arithmetic also handles opposite i64 endpoints and
    // i64::MIN steps without overflowing the span or its absolute step.
    let len = if step > 0 && start < stop {
        (stop - start - 1) / step + 1
    } else if step < 0 && start > stop {
        (start - stop - 1) / -step + 1
    } else {
        0
    };
    let Ok(len) = isize::try_from(len) else {
        return Some(Err(crate::error::overflow_error(
            "Python int too large to convert to C ssize_t",
        )));
    };
    let len = len as usize;
    let mut items = Vec::new();
    if items.try_reserve_exact(len).is_err() {
        return Some(Err(crate::error::memory_error(String::new())));
    }
    let mut current = start;
    for _ in 0..len {
        // Every yielded value lies between the checked i64 bounds.
        // The final advance may cross an endpoint, so keep it in i128.
        items.push(Object::Int(current as i64));
        current += step;
    }
    Some(Ok(items))
}

/// Full-precision element count of `r` (CPython `compute_range_length`
/// without the `Py_ssize_t` clamp). The `big`-aware sibling of
/// [`range_len_i128`]; used wherever a big-bounded range can reach.
pub(crate) fn range_len_bigint(r: &Range) -> BigInt {
    let (start, stop, step) = r.bounds();
    let zero = BigInt::from(0);
    let span = if step > zero {
        (stop - &start).max(zero.clone())
    } else if step < zero {
        (start - &stop).max(zero.clone())
    } else {
        return zero;
    };
    if span == zero {
        return zero;
    }
    let step_abs = step.magnitude().clone();
    let step_abs = BigInt::from(step_abs);
    (span + &step_abs - 1) / step_abs
}

/// An int object from an `i128`: machine `Int` when it fits, `Long`
/// otherwise.
pub fn int_from_i128(v: i128) -> Object {
    match i64::try_from(v) {
        Ok(x) => Object::Int(x),
        Err(_) => Object::Long(Rc::new(num_bigint::BigInt::from(v))),
    }
}

/// Number of elements a `range` yields, as an `i128` (never negative;
/// `0` for an empty or zero-step range). Mirrors CPython's
/// `compute_range_length` and is shared by `range` equality *and*
/// hashing so the two always agree (`hash` must match `==`).
pub(crate) fn range_len_i128(r: &Range) -> i128 {
    let span = if r.step > 0 {
        (r.stop - r.start).max(0)
    } else if r.step < 0 {
        (r.start - r.stop).max(0)
    } else {
        return 0;
    };
    if span == 0 {
        return 0;
    }
    let step = r.step.unsigned_abs() as i128;
    (span + step - 1) / step
}

/// Run any tripped Python signal handler on the main thread, mirroring
/// `os::service_pending_signals`. Used by the buffered-write flush so an
/// `EINTR` from a blocking `write(2)` runs the handler before retrying
/// (PEP 475). A handler that raises (e.g. a `SIGALRM` doing `1/0`) returns
/// that error here, so the flush abandons the write instead of looping.
#[cfg(unix)]
fn service_pending_signals_io() -> Result<(), RuntimeError> {
    if !crate::gil::is_main_thread() || !crate::stdlib::signal_mod::signals_pending() {
        return Ok(());
    }
    if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: published by the active builtin call on this (main) thread;
        // the interpreter outlives this synchronous re-entrant call, matching
        // the `os`/`select`/`_thread` blocking-signal pattern.
        let interp = unsafe { &mut *ptr };
        interp.run_pending_signals_public()?;
    }
    Ok(())
}

/// Acquire a [`PyFile::fd_syscall_lock`], immune to poisoning (a panicking
/// holder can't corrupt a `()` payload). Must only be called with the GIL
/// released: a holder may be blocked in a syscall (pipe read/full-pipe write)
/// indefinitely, and waiting for it while holding the GIL would stall every
/// thread. This is CPython's `ENTER_BUFFERED` (grab the buffered object's
/// lock under `Py_BEGIN_ALLOW_THREADS`).
#[cfg(unix)]
fn fd_lock(lock: &std::sync::Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// Blocking `read(2)` from a raw descriptor honouring PEP 475: release the
/// GIL across the (possibly blocking) syscall, and on `EINTR` run any tripped
/// Python signal handler and retry instead of surfacing `InterruptedError`
/// (test_io `check_interrupted_read_retry`: a `SIGALRM` handler feeds the
/// pipe and the interrupted read must resume and deliver those bytes). A
/// handler that raises propagates and abandons the read. `n = None` reads to
/// EOF. The borrow on the file's backend is *not* held here, so a handler
/// touching the same stream can't trip a `BorrowMutError`. The `read(2)`
/// itself runs under the stream's [`PyFile::fd_syscall_lock`] so it can never
/// interleave with a concurrent `write(2)`/`lseek(2)` on the same file
/// description (see the field's doc for the offset race this prevents).
#[cfg(unix)]
fn read_fd_intr(
    fd: std::os::unix::io::RawFd,
    n: Option<usize>,
    lock: &std::sync::Mutex<()>,
) -> Result<Vec<u8>, RuntimeError> {
    // (Into a vector's spare capacity: nothing is zeroed first, and the
    // length grows by what the call read.)
    let read_once = |buf: &mut Vec<u8>, want: usize| -> Result<usize, RuntimeError> {
        buf.reserve(want);
        let dst = buf.spare_capacity_mut().as_mut_ptr() as usize;
        loop {
            let r = crate::gil::allow_threads_then(|| {
                let _serialized = fd_lock(lock);
                // SAFETY: `dst` has room for `want` bytes, reserved above.
                unsafe { libc::read(fd, dst as *mut libc::c_void, want) }
            });
            if r >= 0 {
                let k = r as usize;
                // SAFETY: `read(2)` wrote the first `k` (at most `want`)
                // bytes of the spare capacity.
                unsafe { buf.set_len(buf.len() + k) };
                return Ok(k);
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EINTR) {
                service_pending_signals_io()?;
                continue;
            }
            // Carry the errno so a stale descriptor surfaces as
            // `OSError(EBADF)` (test_fileio `testErrnoOnClosedRead`).
            return Err(crate::error::io_error_to_py(&err));
        }
    };
    match n {
        Some(0) => Ok(Vec::new()),
        Some(n) => {
            let mut buf = Vec::new();
            read_once(&mut buf, n)?;
            Ok(buf)
        }
        None => {
            // Reads into the room left, grown (by what has come so far,
            // 8 KB to 64 KB) once under 4 KB is left, until one reads
            // nothing.
            let mut out = Vec::new();
            loop {
                if out.capacity() - out.len() < 4 * 1024 {
                    out.reserve(out.len().clamp(8 * 1024, 64 * 1024));
                }
                let want = out.capacity() - out.len();
                if read_once(&mut out, want)? == 0 {
                    return Ok(out);
                }
            }
        }
    }
}

/// One `read(2)` of at most `want` bytes for `read(n)`: the bytes (none at
/// end of stream), or `None` when a non-blocking descriptor has nothing yet
/// (CPython's raw `read` returns `None` there). PEP 475 as [`read_fd_intr`]:
/// the GIL released across the call, a tripped signal handler run on
/// `EINTR` before the retry.
#[cfg(unix)]
fn read_fd_sized(
    fd: std::os::unix::io::RawFd,
    want: usize,
    lock: &std::sync::Mutex<()>,
) -> Result<Option<Vec<u8>>, RuntimeError> {
    let mut buf: Vec<u8> = Vec::with_capacity(want);
    if want == 0 {
        return Ok(Some(buf));
    }
    let dst = buf.as_mut_ptr();
    loop {
        let r = crate::gil::allow_threads_then(|| {
            let _serialized = fd_lock(lock);
            unsafe { libc::read(fd, dst.cast(), want) }
        });
        if r >= 0 {
            // SAFETY: the kernel wrote `r` bytes, at most `want`, into the
            // vector's capacity.
            unsafe { buf.set_len(r as usize) };
            return Ok(Some(buf));
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => service_pending_signals_io()?,
            Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => return Ok(None),
            // Carry the errno, so that a stale descriptor surfaces as
            // `OSError(EBADF)` (test_fileio `testErrnoOnClosedRead`).
            _ => return Err(crate::error::io_error_to_py(&err)),
        }
    }
}

/// [`read_fd_intr`] for a line read's block: one `read(2)` of at most `room`
/// bytes, appended to `buf`, whose spare capacity the caller has reserved.
/// Returns how many bytes came; zero is end of stream.
#[cfg(unix)]
fn read_fd_into(
    fd: std::os::unix::io::RawFd,
    buf: &mut Vec<u8>,
    room: usize,
    lock: &std::sync::Mutex<()>,
) -> Result<usize, RuntimeError> {
    let spare = buf.spare_capacity_mut();
    let room = room.min(spare.len());
    let dst = spare.as_mut_ptr();
    loop {
        let r = crate::gil::allow_threads_then(|| {
            let _serialized = fd_lock(lock);
            unsafe { libc::read(fd, dst.cast(), room) }
        });
        if r >= 0 {
            // SAFETY: the kernel wrote `r` bytes, at most `room`, into the
            // spare capacity starting at the vector's length.
            unsafe { buf.set_len(buf.len() + r as usize) };
            return Ok(r as usize);
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            service_pending_signals_io()?;
            continue;
        }
        return Err(crate::error::io_error_to_py(&err));
    }
}

/// Drain `pending` to a raw descriptor, removing the written prefix in place,
/// and honouring PEP 475: release the GIL across each (possibly blocking)
/// `write(2)` so peers run, and on `EINTR` run any tripped Python signal
/// handler before retrying. A `SIGALRM` handler that raises then abandons a
/// write blocked on a full pipe instead of looping forever — exactly what
/// `test_io`'s `SignalsTest.test_interrupted_write_buffered` exercises (a
/// buffered flush is one big `write` to a saturated pipe).
///
/// On a non-blocking would-block (`EAGAIN`/`EWOULDBLOCK`) it stops, leaves the
/// unwritten remainder in `pending`, and returns the canonical
/// `BlockingIOError(EAGAIN, …, 0)`; the caller restores the remainder and
/// reports `characters_written` (`_pyio.BufferedWriter._flush_unlocked` →
/// `BufferedWriter.write`, `test_io.test_nonblock_pipe_write_*`). The written
/// prefix is always drained from `pending` first — including when a signal
/// handler raises mid-flush — so the remainder is never double-written. The
/// descriptor is borrowed, not owned, so the backing `File` must outlive it.
/// Each `write(2)` runs under the stream's [`PyFile::fd_syscall_lock`] so it
/// can never interleave with a concurrent `read(2)`/`lseek(2)` on the same
/// file description (see the field's doc for the offset race this prevents).
#[cfg(unix)]
fn write_drain_fd_intr(
    fd: std::os::unix::io::RawFd,
    pending: &mut Vec<u8>,
    lock: &std::sync::Mutex<()>,
) -> Result<(), RuntimeError> {
    let (off, res) = write_slice_fd_intr(fd, pending, lock);
    pending.drain(..off.min(pending.len()));
    res
}

/// [`write_drain_fd_intr`] over a slice: how much of it was written, and how
/// the writing ended.
#[cfg(unix)]
fn write_slice_fd_intr(
    fd: std::os::unix::io::RawFd,
    pending: &[u8],
    lock: &std::sync::Mutex<()>,
) -> (usize, Result<(), RuntimeError>) {
    let mut off = 0usize;
    let res = loop {
        if off >= pending.len() {
            break Ok(());
        }
        let chunk = &pending[off..];
        let r = crate::gil::allow_threads_then(|| {
            let _serialized = fd_lock(lock);
            unsafe { libc::write(fd, chunk.as_ptr().cast(), chunk.len()) }
        });
        if r < 0 {
            let err = std::io::Error::last_os_error();
            let code = err.raw_os_error();
            if code == Some(libc::EINTR) {
                if let Err(e) = service_pending_signals_io() {
                    break Err(e);
                }
                continue;
            }
            if code == Some(libc::EAGAIN) || code == Some(libc::EWOULDBLOCK) {
                break Err(crate::error::blocking_io_error_written(
                    libc::EAGAIN,
                    "write could not complete without blocking",
                    0,
                ));
            }
            break Err(crate::error::io_error_to_py(&err));
        }
        // A 0-length `write` only happens for an empty `chunk`, which the loop
        // guard already excludes; treat a defensive 0 as completion.
        if r == 0 {
            break Ok(());
        }
        off += r as usize;
        // Run pending Python signal handlers after *every* partial write, not
        // just on `EINTR`. When a reader frees one byte of a saturated pipe,
        // the blocked `write` returns a successful *partial* result rather
        // than `EINTR` (see `test_io` `check_interrupted_write`); the buffered
        // layer must still check signals so a `SIGALRM` handler that raises
        // (`1/0`) surfaces here instead of re-blocking on the full pipe
        // forever. A handler that raises returns its error and abandons the
        // remaining write, exactly like CPython's buffered-writer flush.
        if let Err(e) = service_pending_signals_io() {
            break Err(e);
        }
    };
    (off, res)
}

/// EAGAIN value to default to when a `BlockingIOError` lacks an explicit
/// `errno` (it never should — the flush always sets it — but be defensive).
#[cfg(unix)]
const EAGAIN_FALLBACK: i32 = libc::EAGAIN;
#[cfg(not(unix))]
const EAGAIN_FALLBACK: i32 = 11;

/// True when `err` is a `BlockingIOError` instance (so the buffered-writer
/// `write` can mirror `_pyio.BufferedWriter.write`'s `except BlockingIOError`
/// partial-write accounting).
fn runtime_err_is_blocking(err: &RuntimeError) -> bool {
    if let RuntimeError::PyException(pe) = err {
        if let Object::Instance(inst) = &pe.instance {
            return inst
                .cls()
                .is_subclass_of(&crate::builtin_types::builtin_types().blocking_io_error);
        }
    }
    false
}

/// Read `e.errno` / `e.strerror` off a `BlockingIOError` so a re-raised
/// 3-arg `BlockingIOError(errno, strerror, characters_written)` preserves them.
fn runtime_err_eagain_info(err: &RuntimeError) -> (i32, String) {
    if let RuntimeError::PyException(pe) = err {
        if let Object::Instance(inst) = &pe.instance {
            let errno = crate::builtin_types::exc_attr(inst, "errno")
                .as_ref()
                .and_then(Object::as_i64)
                .unwrap_or(i64::from(EAGAIN_FALLBACK)) as i32;
            let strerror = match crate::builtin_types::exc_attr(inst, "strerror") {
                Some(Object::Str(s)) => s.to_string(),
                _ => "write could not complete without blocking".to_owned(),
            };
            return (errno, strerror);
        }
    }
    (
        EAGAIN_FALLBACK,
        "write could not complete without blocking".to_owned(),
    )
}

/// Whether a descriptor is in non-blocking mode (`O_NONBLOCK`). Used to keep
/// the common blocking-file read path untouched: only a non-blocking fd needs
/// the would-block → `None` handling below.
#[cfg(unix)]
fn fd_is_nonblocking(fd: std::os::unix::io::RawFd) -> bool {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    flags >= 0 && (flags & libc::O_NONBLOCK) != 0
}

/// Read from a *non-blocking* descriptor, mapping a would-block
/// (`EAGAIN`/`EWOULDBLOCK`) to CPython's raw-`read` semantics: `Ok(None)` when
/// nothing could be read yet, `Ok(Some(data))` for a (possibly partial) read,
/// and `Ok(Some(b""))` at EOF. PEP 475: a tripped signal handler runs on
/// `EINTR` / after each chunk and may abandon the read by raising.
/// (`test_io.test_nonblock_pipe_write_*` reads a saturated pipe to drain it,
/// then relies on `iter(rf.read, None)` terminating on the would-block `None`.)
#[cfg(unix)]
fn read_fd_nonblock(
    fd: std::os::unix::io::RawFd,
    n: Option<usize>,
    lock: &std::sync::Mutex<()>,
) -> Result<Option<Vec<u8>>, RuntimeError> {
    match n {
        Some(want) => {
            if want == 0 {
                return Ok(Some(Vec::new()));
            }
            let mut buf = vec![0u8; want];
            loop {
                let r = crate::gil::allow_threads_then(|| {
                    let _serialized = fd_lock(lock);
                    unsafe { libc::read(fd, buf.as_mut_ptr().cast(), want) }
                });
                if r < 0 {
                    let err = std::io::Error::last_os_error();
                    let code = err.raw_os_error();
                    if code == Some(libc::EINTR) {
                        service_pending_signals_io()?;
                        continue;
                    }
                    if code == Some(libc::EAGAIN) || code == Some(libc::EWOULDBLOCK) {
                        return Ok(None);
                    }
                    return Err(os_error(format!("read: {err}")));
                }
                buf.truncate(r as usize);
                return Ok(Some(buf));
            }
        }
        None => {
            // read-all: drain until EOF or would-block, returning the bytes
            // gathered so far (or `None` if the very first read would block).
            let mut out = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let r = crate::gil::allow_threads_then(|| {
                    let _serialized = fd_lock(lock);
                    unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) }
                });
                if r < 0 {
                    let err = std::io::Error::last_os_error();
                    let code = err.raw_os_error();
                    if code == Some(libc::EINTR) {
                        service_pending_signals_io()?;
                        continue;
                    }
                    if code == Some(libc::EAGAIN) || code == Some(libc::EWOULDBLOCK) {
                        return Ok(if out.is_empty() { None } else { Some(out) });
                    }
                    return Err(os_error(format!("read: {err}")));
                }
                if r == 0 {
                    return Ok(Some(out));
                }
                out.extend_from_slice(&chunk[..r as usize]);
                service_pending_signals_io()?;
            }
        }
    }
}

/// A loaded Python module: a name, an optional source filename, and
/// a dict that doubles as `module.__dict__` and the globals namespace
/// of code that runs *inside* the module.
///
/// Built-in modules (`sys`, `math`, …) have `filename = None`; modules
/// loaded from a `.py` file carry the path used to find them. Modules
/// are cheap-to-clone via the wrapping `Rc`, and identity (`is`)
/// reduces to pointer equality on that `Rc`.
pub struct PyModule {
    pub name: String,
    pub filename: Option<String>,
    pub dict: Rc<RefCell<DictData>>,
}

impl PyModule {
    /// The `filename` of a module that a call of `ModuleType` made: it isn't
    /// a built-in, and what its namespace lacks it doesn't have.
    pub const MADE_BY_HAND: &'static str = "";

    /// Whether a call of `ModuleType` made this module.
    pub fn made_by_hand(&self) -> bool {
        self.filename.as_deref() == Some(Self::MADE_BY_HAND)
    }
}

/// A dying PyModule clears the weak references watching it.
impl Drop for PyModule {
    fn drop(&mut self) {
        let at = std::ptr::from_ref(self) as usize;
        crate::weakref_registry::on_death(at as u64);
        if module_classes_possible() {
            // (The next module at this address has a class of its own.)
            let class = MODULE_CLASS.write().remove(&at);
            drop(class);
        }
    }
}

impl fmt::Debug for PyModule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<module {:?}>", self.name)
    }
}

/// `module.__class__ = ModuleSubclass` support (RFC 0076 WS5). CPython's
/// `object_set_class` waives the layout guard when both classes are
/// `ModuleType` subtypes, and torch's config system leans on it:
/// `install_config_module` re-points every `torch.*.config` module at a
/// `ConfigModule` subclass whose `__getattr__`/`__setattr__` serve the
/// config entries. `PyModule` has no class field (modules predate the
/// feature and are built in ~100 places), so the assigned class lives in
/// this side registry keyed by `Rc` identity. Process-global: modules
/// cross threads through the import cache, and a worker thread's
/// `torch._dynamo` import must observe the class the main thread set.
/// A dying module takes its entry along.
static MODULE_CLASS: std::sync::LazyLock<
    parking_lot::RwLock<std::collections::HashMap<usize, Object>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(std::collections::HashMap::new()));

/// Record `m.__class__ = cls`. The caller validates that `cls` is a
/// `ModuleType` subclass (or `ModuleType` itself, which ends an earlier
/// assignment, as `importlib.util.LazyLoader` does once the module is
/// loaded).
pub fn set_module_class(m: &Rc<PyModule>, cls: Object) {
    let at = Rc::as_ptr(m) as usize;
    let plain = matches!(&cls, Object::Type(t)
        if Rc::ptr_eq(t, &crate::builtin_types::builtin_types().module_));
    let old = if plain {
        MODULE_CLASS.write().remove(&at)
    } else {
        MODULE_CLASSES_SET.store(true, std::sync::atomic::Ordering::Release);
        MODULE_CLASS.write().insert(at, cls)
    };
    drop(old);
    // (What sites remember of the module's names, they check by its
    // dictionary's stamp: the class may answer for them now.)
    if let Ok(mut d) = m.dict.try_borrow_mut() {
        let _ = d.map_mut_atomic_store();
    }
}

/// Whether reading `m`'s attributes is reading its dictionary: it has no
/// class of its own, which might have a `__getattribute__` or a property.
#[inline]
pub fn module_reads_plainly(m: &PyModule) -> bool {
    !module_classes_possible()
        || !MODULE_CLASS
            .read()
            .contains_key(&(std::ptr::from_ref(m) as usize))
}

/// Whether any module ever got a class of its own (see
/// [`set_module_class`]): until then every module's attributes are its
/// dictionary's, `ModuleType`'s own descriptors aside.
static MODULE_CLASSES_SET: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// [`MODULE_CLASSES_SET`].
#[inline]
pub fn module_classes_possible() -> bool {
    MODULE_CLASSES_SET.load(std::sync::atomic::Ordering::Acquire)
}

/// The class assigned via [`set_module_class`], if any. `None` means the
/// stock `types.ModuleType`.
pub fn module_class(m: &Rc<PyModule>) -> Option<Rc<crate::types::TypeObject>> {
    match MODULE_CLASS.read().get(&(Rc::as_ptr(m) as usize)) {
        Some(Object::Type(t)) => Some(t.clone()),
        _ => None,
    }
}

/// Dictionary key: a hashable [`Object`] wrapped to satisfy the
/// `Hash + Eq` requirements of `HashMap`, and the stored key type of a
/// dict's [`crate::dictmap::DictMap`] and a set's
/// [`crate::dictmap::SetMap`].
#[derive(Clone, Debug)]
#[repr(transparent)]
pub struct DictKey(pub Object);

impl DictKey {
    /// `key` as a key, where it is.
    #[inline]
    pub fn of(key: &Object) -> &Self {
        // SAFETY: a transparent wrapper.
        unsafe { &*std::ptr::from_ref(key).cast::<Self>() }
    }
}

/// The hash a dict or set files `key` under, for the C API; `None` for a key
/// that has none. Its `__hash__` may raise: see [`with_key_errors`].
#[inline]
pub fn key_hash(key: &Object) -> Option<i64> {
    py_hash_value(key)
}

/// Run `f`, which hashes or compares keys, for the C API: the first error
/// that a `__hash__` or an `__eq__` it called raised.
pub fn with_key_errors<T>(f: impl FnOnce() -> T) -> Result<T, RuntimeError> {
    key_cmp_scope(f)
}

/// Zero-allocation probe key for `str`-keyed [`DictData`] lookups.
///
/// `map.get(&StrKey(name))` replaces the historic
/// `map.get(&crate::object::StrKey(name))`, which heap-allocated a
/// fresh `SharedStr` *per probe* — measurable on every attribute/global
/// lookup. Hash must mirror [`DictKey`]'s exactly for `Object::Str`
/// (the canonical Python hash fed to the table hasher), so a probe
/// lands in the same bucket as the stored key.
///
/// Equality is *faithful* to [`DictKey`]'s: the overwhelmingly common
/// stored plain `Object::Str` compares natively (pure, never re-enters
/// Python), and only a hash-colliding exotic stored key (a `str`
/// subclass instance, a hash-mimicking object) falls back to the full
/// `DictKey` comparison — allocating the temporary `Object::Str` and
/// possibly dispatching Python `__eq__`, exactly as the old probe did.
/// Callers holding sensitive borrows across a probe can consult
/// [`exotic_str_keys_possible`] to know whether the re-entrant branch
/// is reachable for class dicts.
#[derive(Debug, Clone, Copy)]
pub struct StrKey<'a>(pub &'a str);

impl crate::dictmap::Probe for StrKey<'_> {
    #[inline]
    fn probe_hash(&self) -> i64 {
        // Bit-for-bit the `DictKey` hash of `Object::Str(self.0)`.
        py_str_hash(self.0)
    }

    #[inline]
    fn probe_eq_unhashed(&self, key: &DictKey) -> Option<bool> {
        // Comparing a name with a small table's stored strings costs less
        // than hashing it.
        match &key.0 {
            Object::Str(s) => Some(
                std::ptr::eq(s.as_ptr(), self.0.as_ptr())
                    || crate::dictmap::key_bytes_eq(s.as_bytes(), self.0.as_bytes()),
            ),
            Object::WStr(_) => Some(false),
            _ => None,
        }
    }

    #[inline]
    fn probe_eq(&self, key: &DictKey) -> bool {
        match &key.0 {
            // Interned names probe with the stored key's own bytes: the
            // pointer settles it before any byte compare.
            Object::Str(s) => {
                std::ptr::eq(s.as_ptr(), self.0.as_ptr())
                    || crate::dictmap::key_bytes_eq(s.as_bytes(), self.0.as_bytes())
            }
            // A `WStr` always carries a lone surrogate (module invariant),
            // so it can never equal a valid `&str`.
            Object::WStr(_) => false,
            // Exotic stored key sharing the bucket: defer to the full
            // `DictKey` comparison (identity, native value, Python
            // `__eq__`). Rare enough that the temporary allocation is
            // irrelevant.
            _ => DictKey(Object::from_str(self.0)) == *key,
        }
    }
}

/// [`StrKey`] for a probe of several tables (an MRO walk): the name's hash
/// is computed on first need and kept, so the walk hashes it at most once,
/// and not at all while it meets only small tables (which compare names
/// directly; see [`crate::dictmap::Probe::probe_eq_unhashed`]).
#[derive(Debug)]
pub struct StrKeyLazy<'a> {
    pub s: &'a str,
    hash: std::cell::Cell<Option<i64>>,
}

impl<'a> StrKeyLazy<'a> {
    #[inline]
    pub fn new(s: &'a str) -> Self {
        Self {
            s,
            hash: std::cell::Cell::new(None),
        }
    }
}

impl crate::dictmap::Probe for StrKeyLazy<'_> {
    #[inline]
    fn probe_hash(&self) -> i64 {
        if let Some(h) = self.hash.get() {
            return h;
        }
        let h = py_str_hash(self.s);
        self.hash.set(Some(h));
        h
    }

    #[inline]
    fn probe_eq(&self, key: &DictKey) -> bool {
        crate::dictmap::Probe::probe_eq(&StrKey(self.s), key)
    }

    #[inline]
    fn probe_eq_unhashed(&self, key: &DictKey) -> Option<bool> {
        crate::dictmap::Probe::probe_eq_unhashed(&StrKey(self.s), key)
    }
}

/// [`StrKey`] with its Python hash precomputed (RFC 0077 WS4). The
/// interpreter's attribute-name probes hash the same `co_names` entry on
/// every execution of a site — a siphash per probe — so the VM memoises
/// `py_str_hash` per code object (see `code_name_key` in the eval loop)
/// and probes with this key instead. Hash and equality are bit-for-bit
/// those of `StrKey`; the caller is responsible for `hash ==
/// py_str_hash(s)`.
#[derive(Debug, Clone, Copy)]
pub struct StrKeyHashed<'a> {
    pub s: &'a str,
    pub hash: i64,
}

impl crate::dictmap::Probe for StrKeyHashed<'_> {
    #[inline]
    fn probe_hash(&self) -> i64 {
        self.hash
    }

    #[inline]
    fn probe_eq(&self, key: &DictKey) -> bool {
        crate::dictmap::Probe::probe_eq(&StrKey(self.s), key)
    }
}

/// A probe for a `str` attribute name that never runs Python: a stored
/// key in the probed bucket that is not a plain `str` (one that could
/// equate only through a user `__eq__`) is skipped and recorded, and the
/// caller declines when [`LeafNameProbe::saw_exotic`] reports it.
#[derive(Debug)]
pub struct LeafNameProbe<'a> {
    pub s: &'a str,
    pub hash: i64,
    exotic: std::cell::Cell<bool>,
}

impl<'a> LeafNameProbe<'a> {
    /// `hash` must be `py_str_hash(s)`.
    #[inline]
    pub fn new(s: &'a str, hash: i64) -> Self {
        Self {
            s,
            hash,
            exotic: std::cell::Cell::new(false),
        }
    }

    /// Whether a probe met a key it could not compare natively.
    #[inline]
    pub fn saw_exotic(&self) -> bool {
        self.exotic.get()
    }
}

impl crate::dictmap::Probe for LeafNameProbe<'_> {
    #[inline]
    fn probe_hash(&self) -> i64 {
        self.hash
    }

    #[inline]
    fn probe_eq(&self, key: &DictKey) -> bool {
        match &key.0 {
            Object::Str(k) => {
                std::ptr::eq(k.as_ptr(), self.s.as_ptr())
                    || crate::dictmap::key_bytes_eq(k.as_bytes(), self.s.as_bytes())
            }
            // A lone surrogate never equals a valid `&str`.
            Object::WStr(_) => false,
            _ => {
                self.exotic.set(true);
                false
            }
        }
    }
}

/// A dict probe for the leaf burst: a `str` or `int` key that matches a
/// stored key only by exact native equality. It never runs Python — an
/// exotic stored key sharing the bucket (a `__eq__` that could equate)
/// reads as a miss, and the burst leaves every miss to the full path
/// unless [`LeafProbe::miss_is_exact`] proves no such key was seen.
#[derive(Debug)]
pub struct LeafProbe<'a> {
    pub key: &'a Object,
    pub hash: i64,
    /// Set when the table compared this probe with a stored key of another
    /// kind, whose equality to the probe might need Python (`1.0`, `True`,
    /// a `str` subclass, an instance with `__eq__`).
    foreign: std::cell::Cell<bool>,
}

impl<'a> LeafProbe<'a> {
    /// `None` unless `key` is a `str`, a machine `int`, a plain instance
    /// hashed by identity (its `__hash__` is `object`'s), a class whose
    /// metaclass keeps `type`'s `__hash__` and `__eq__`, a function,
    /// generator-family object or module, a `bytes`, a big `int`, a `float`
    /// other than a NaN, or a tuple of those values.
    #[inline(always)]
    pub fn new(key: &'a Object) -> Option<Self> {
        let hash = match key {
            Object::Str(s) => SharedStr::hash_cached(s),
            Object::Int(i) => py_hash_long_i64(*i),
            // A class under a metaclass that keeps `type`'s hash (a
            // dispatch table's `d[type(x)]`): its address's, as
            // `identity_hash` hashes it, without `other_hash`'s ladder.
            Object::Type(t) if type_hash_is_identity(t) => pointer_hash(Rc::as_ptr(t).cast()),
            // A plain instance hashed by identity (`seen.add(node)`,
            // `memo[node]`): its address's, likewise (the ladder below
            // took 170 instructions to reach it).
            Object::Instance(i)
                if i.native.get().is_none()
                    && i.class_dunder(crate::types::Dunder::Hash).object_owner() =>
            {
                pointer_hash(Rc::as_ptr(i).cast())
            }
            _ => Self::other_hash(key)?,
        };
        Some(Self {
            key,
            hash,
            foreign: std::cell::Cell::new(false),
        })
    }

    /// [`Self::new`]'s probe for a `key` it accepts, whose Python hash
    /// `hash` the caller already computed.
    #[inline(always)]
    pub(crate) fn with_hash(key: &'a Object, hash: i64) -> Self {
        Self {
            key,
            hash,
            foreign: std::cell::Cell::new(false),
        }
    }

    /// A probe for a class that hashes and compares by identity (see
    /// [`type_hash_is_identity`]), checked by the caller.
    #[inline(always)]
    pub(crate) fn identity_type(key: &'a Object) -> Self {
        let hash = match key {
            // (As `identity_hash` hashes a class.)
            Object::Type(t) => pointer_hash(Rc::as_ptr(t).cast()),
            _ => identity_hash(key),
        };
        Self {
            key,
            hash,
            foreign: std::cell::Cell::new(false),
        }
    }

    /// A probe for an instance hashed by identity (no native value, and
    /// its class keeps `object`'s `__hash__`), or `None`.
    #[inline(always)]
    pub(crate) fn identity_instance(key: &'a Object) -> Option<Self> {
        let Object::Instance(i) = key else {
            return None;
        };
        (i.native.get().is_none() && i.class_dunder(crate::types::Dunder::Hash).object_owner())
            .then(|| Self::with_hash(key, pointer_hash(Rc::as_ptr(i).cast())))
    }

    /// [`Self::new`]'s hash for a key other than a `str` or an `int`.
    #[inline(never)]
    fn other_hash(key: &Object) -> Option<i64> {
        // A tuple of machine ints, strings, `None` and objects hashed by
        // identity (`memo[(a, b)]` of two nodes), hashed in one pass: the
        // general hash looked up each object's `__hash__` under a scope
        // of its own, 290 instructions an object.
        if let Object::Tuple(t) = key {
            if let Some(h) = t.cached_hash().or_else(|| identity_tuple_hash(t)) {
                return Some(h);
            }
        }
        Some(match key {
            // An `int` subclass keeping `int`'s hash: its value's.
            Object::Instance(i) if int_like_value(i).is_some() => {
                py_hash_long_i64(int_like_value(i)?)
            }
            Object::Instance(i)
                if i.native.get().is_none()
                    && i.class_dunder(crate::types::Dunder::Hash).object_owner() =>
            {
                identity_hash(key)
            }
            // A `str` subclass keeping `str`'s hash and equality: its text's.
            Object::Instance(i) if str_like_value(i).is_some() => {
                SharedStr::hash_cached(str_like_value(i)?)
            }
            Object::Type(t) if type_hash_is_identity(t) => identity_hash(key),
            // A tuple subclass keeping `tuple`'s hash and equality (a named
            // tuple): its tuple's, when that is one of the tuples below.
            Object::Instance(i) if tuple_like_value(i).is_some() => {
                Self::other_hash(i.native.get()?)?
            }
            // A plain weak reference to an object hashed by identity (a
            // `WeakKeyDictionary`'s or `WeakSet`'s entry).
            Object::Instance(i) if i.native.get().is_none() => {
                crate::stdlib::weakref_real::ref_key_hash(i)?
            }
            // A tuple of machine ints and strings (the usual composite
            // key), hashed in one pass.
            Object::Tuple(t) if t.cached_hash().is_some() => t.cached_hash()?,
            Object::Tuple(t) if plain_tuple_hash(t).is_some() => plain_tuple_hash(t)?,
            // A tuple of machine ints, strings and bytes: its (cached)
            // hash, with no item's `__hash__` to run. (A bytes key too.)
            Object::Tuple(t)
                if t.iter()
                    .all(|x| matches!(x, Object::Int(_) | Object::Str(_) | Object::Bytes(_))) =>
            {
                py_hash_value(key)?
            }
            // A tuple of those, `None`, `int`-like instances and such tuples
            // (`re`'s `(LITERAL, 97)` and `(RANGE, (48, 57))`): the same.
            Object::Tuple(t) if t.iter().all(|x| leaf_tuple_item(x, 0)) => py_hash_value(key)?,
            Object::Bytes(_) => py_hash_value(key)?,
            // `None` and the `bool`s (a key of another kind with an equal
            // hash, `1` against `True`, marks the probe foreign).
            Object::None | Object::Bool(_) => py_hash_value(key)?,
            // An `int` past the machine's (likewise).
            Object::Long(_) => py_hash_value(key)?,
            // A float but a NaN, which hashes by identity (an `int` of
            // equal value marks the probe foreign, as above).
            Object::Float(f) if !f.is_nan() => py_hash_double(*f),
            // A frozenset: by the hashes that its table holds.
            Object::FrozenSet(_) => py_hash_value(key)?,
            // A generic alias whose parts hash and compare natively
            // (`dict[str, int]`).
            Object::SimpleNamespace(d) if leaf_alias(d, 0) => {
                let d = d.try_borrow().ok()?;
                let hash = alias_hash(&alias_parts(&d)?);
                hash
            }
            // Kinds that hash and compare by identity alone.
            Object::Function(_)
            | Object::Builtin(_)
            | Object::Generator(_)
            | Object::Coroutine(_)
            | Object::AsyncGenerator(_)
            | Object::Module(_) => identity_hash(key),
            // A method bound to a plain object (`callbacks[obj.on_event]`):
            // by the object that it's bound to and its function.
            Object::BoundMethod(m)
                if matches!(m.receiver, Object::Instance(_) | Object::Type(_))
                    && matches!(m.function, Object::Function(_)) =>
            {
                identity_hash(key)
            }
            // A range, a slice, a complex number.
            _ if crate::seqiter::plain_hashable(key, 0) => py_hash_value(key)?,
            _ => return None,
        })
    }

    /// After a lookup that found nothing: whether no stored key can equal
    /// this one, so inserting it natively is exact. Any key that Python
    /// would compare with the probe has an equal hash, so the table
    /// compared it with the probe, and a key of another kind set
    /// `foreign`.
    #[inline]
    pub fn miss_is_exact(&self) -> bool {
        !self.foreign.get()
    }
}

/// The tuple of an instance of a `tuple` subclass that keeps `tuple`'s
/// `__hash__`, `__eq__` and `__ne__` (a named tuple): it hashes and
/// compares as that tuple, running no Python code of its own.
#[inline]
pub(crate) fn tuple_like_value(i: &crate::types::PyInstance) -> Option<&SharedTuple> {
    use crate::types::Dunder;
    let Some(Object::Tuple(t)) = i.native.get() else {
        return None;
    };
    let cls = i.cls_raw();
    (cls.native_kind.get() == 0
        && cls.c_ext_ptr.get() == 0
        && cls.dunder(Dunder::Hash).builtin_owner()
        && cls.dunder(Dunder::Eq).builtin_owner()
        && cls.dunder(Dunder::Ne).builtin_owner())
    .then_some(t)
}

/// An exact tuple, or [`tuple_like_value`]'s of an instance.
#[inline]
fn tuple_like(o: &Object) -> Option<&SharedTuple> {
    match o {
        Object::Tuple(t) => Some(t),
        Object::Instance(i) => tuple_like_value(i),
        _ => None,
    }
}

/// The value of an instance of an `int` subclass that keeps `int`'s
/// `__hash__`, `__eq__` and `__ne__` (`re`'s `_NamedIntConstant` opcodes;
/// not an `IntEnum` member, whose `Enum` defines `__hash__`): it hashes and
/// compares as that value, running no Python code.
#[inline]
pub(crate) fn int_like_value(i: &crate::types::PyInstance) -> Option<i64> {
    use crate::types::Dunder;
    let Some(Object::Int(v)) = i.native.get() else {
        return None;
    };
    let cls = i.cls_raw();
    (cls.native_kind.get() == 0
        && cls.c_ext_ptr.get() == 0
        && cls.dunder(Dunder::Hash).builtin_owner()
        && cls.dunder(Dunder::Eq).builtin_owner()
        && cls.dunder(Dunder::Ne).builtin_owner())
    .then_some(*v)
}

/// The text of an instance of a `str` subclass that keeps `str`'s
/// `__hash__`, `__eq__` and `__ne__` (SQLAlchemy's `quoted_name`; not a
/// `StrEnum` member, whose `Enum` defines `__hash__`): it hashes and compares
/// as that text, running no Python code.
#[inline]
pub(crate) fn str_like_value(i: &crate::types::PyInstance) -> Option<&SharedStr> {
    use crate::types::Dunder;
    let Some(Object::Str(s)) = i.native.get() else {
        return None;
    };
    let cls = i.cls_raw();
    (cls.native_kind.get() == 0
        && cls.c_ext_ptr.get() == 0
        && cls.dunder(Dunder::Hash).builtin_owner()
        && cls.dunder(Dunder::Eq).builtin_owner()
        && cls.dunder(Dunder::Ne).builtin_owner())
    .then_some(s)
}

/// An exact `str`, or [`str_like_value`]'s of an instance.
#[inline]
fn str_like(o: &Object) -> Option<&SharedStr> {
    match o {
        Object::Str(s) => Some(s),
        Object::Instance(i) => str_like_value(i),
        _ => None,
    }
}

/// The value a machine `int`, or an instance of an `int` subclass that
/// keeps `int`'s ordering (`__lt__`, `__le__`, `__gt__`, `__ge__`), orders
/// by: `min(hi, MAXWIDTH)` of `re`'s opcodes runs no Python code.
pub(crate) fn int_order_value(o: &Object) -> Option<i64> {
    match o {
        Object::Int(v) => Some(*v),
        Object::Instance(i) => {
            let Some(Object::Int(v)) = i.native.get() else {
                return None;
            };
            let cls = i.cls_raw();
            (cls.native_kind.get() == 0
                && cls.c_ext_ptr.get() == 0
                && cls.memo_verdict(crate::types::Verdict::IntOrder, "", || {
                    let int = &crate::builtin_types::builtin_types().int_;
                    ["__lt__", "__le__", "__gt__", "__ge__"].iter().all(|n| {
                        cls.lookup_with_owner(n)
                            .is_some_and(|(_, owner)| Rc::ptr_eq(&owner, int))
                    })
                }))
            .then_some(*v)
        }
        _ => None,
    }
}

/// Whether `o` may sit in a tuple key [`LeafProbe`] hashes and compares
/// natively: a machine `int`, a `str`, `bytes`, `None`, an
/// [`int_like_value`] instance, or a (shallowly nested) tuple of those.
fn leaf_tuple_item(o: &Object, depth: u32) -> bool {
    match o {
        Object::SimpleNamespace(d) => depth < 3 && leaf_alias(d, depth + 1),
        Object::Int(_)
        | Object::Long(_)
        | Object::Str(_)
        | Object::Bytes(_)
        | Object::None
        | Object::Bool(_) => true,
        Object::Float(f) => !f.is_nan(),
        // (A compiled pattern hashes natively, and equals only itself
        // here: `re._compile`'s `(type(p), p, flags)` cache key.)
        Object::Instance(i) => {
            int_like_value(i).is_some()
                || identity_instance(i)
                || crate::stdlib::sre_objects::native_hash(i).is_some()
                || crate::stdlib::weakref_real::plain_ref_key_hash(i).is_some()
        }
        Object::Type(t) => type_hash_is_identity(t),
        Object::Tuple(t) => depth < 3 && t.iter().all(|x| leaf_tuple_item(x, depth + 1)),
        _ => false,
    }
}

/// What a generic alias (`dict[str, int]`, which a namespace holds)
/// compares and hashes by, as CPython's `ga_richcompare` and `ga_hash` do:
/// its origin, its arguments, and whether it's an unpacked one
/// (`*tuple[int]`).
pub(crate) struct AliasParts<'a> {
    pub(crate) origin: &'a Object,
    pub(crate) args: &'a Object,
    pub(crate) unpacked: bool,
}

/// The parts of the alias whose namespace is `d`, read where
/// `make_generic_alias` puts them, with no lookup. `None` for any other
/// namespace, or an alias made another way.
#[inline]
pub(crate) fn alias_parts(d: &DictData) -> Option<AliasParts<'_>> {
    let at = |i: usize, name: &str| match d.get_index(i) {
        Some((DictKey(Object::Str(k)), v)) if **k == *name => Some(v),
        _ => None,
    };
    Some(AliasParts {
        origin: at(0, "__origin__")?,
        args: at(1, "__args__")?,
        unpacked: matches!(at(3, "__unpacked__")?, Object::Bool(true)),
    })
}

/// The hash of an alias of these parts (`ga_hash`).
fn alias_hash(p: &AliasParts<'_>) -> i64 {
    let hash = |o: &Object| py_hash_value(o).unwrap_or_else(|| identity_hash(o));
    match hash(p.origin) ^ hash(p.args) {
        -1 => -2,
        h => h,
    }
}

/// Whether the alias whose namespace is `d` hashes and compares natively:
/// of a class that does so by identity, over arguments that
/// [`leaf_tuple_item`] takes.
fn leaf_alias(d: &RefCell<DictData>, depth: u32) -> bool {
    d.try_borrow().is_ok_and(|d| {
        alias_parts(&d).is_some_and(|p| {
            leaf_tuple_item(p.origin, depth)
                && matches!(p.args, Object::Tuple(t)
                    if t.iter().all(|x| leaf_tuple_item(x, depth)))
        })
    })
}

/// Equality of two aliases as [`leaf_tuples_eq`] decides it.
fn leaf_aliases_eq(
    a: &Rc<RefCell<DictData>>,
    b: &Rc<RefCell<DictData>>,
    depth: u32,
) -> Option<bool> {
    if Rc::ptr_eq(a, b) {
        return Some(true);
    }
    let (a, b) = (a.try_borrow().ok()?, b.try_borrow().ok()?);
    let (p, q) = (alias_parts(&a)?, alias_parts(&b)?);
    let (Object::Tuple(x), Object::Tuple(y)) = (p.args, q.args) else {
        return None;
    };
    if p.unpacked != q.unpacked || x.len() != y.len() {
        return Some(false);
    }
    let origins = leaf_tuples_eq(
        std::slice::from_ref(p.origin),
        std::slice::from_ref(q.origin),
        depth,
    )?;
    Some(origins && leaf_tuples_eq(x, y, depth)?)
}

/// Whether two floats are one key: by value, or one NaN by its identity
/// (its bits, see [`tag_nan`]). A NaN comes this far when the caller
/// brought its tuple's hash.
#[inline]
fn float_keys_eq(a: f64, b: f64) -> bool {
    a == b || a.to_bits() == b.to_bits()
}

/// Item-by-item equality of two tuples as Python decides it, where every
/// pairing settles natively (see [`leaf_tuple_item`]); `None` when one
/// might need an `__eq__` (an equal `True` or `1.0`, say), or pairs an
/// `int`-like instance with anything but itself.
fn leaf_tuples_eq(a: &[Object], b: &[Object], depth: u32) -> Option<bool> {
    let mut equal = true;
    for (x, y) in a.iter().zip(b.iter()) {
        equal &= match (x, y) {
            (Object::Int(p), Object::Int(q)) => p == q,
            // (The same string, as interned names and constants are,
            // without reading it.)
            (Object::Str(p), Object::Str(q)) => {
                let (p, q) = (p.as_bytes(), q.as_bytes());
                std::ptr::eq(p.as_ptr(), q.as_ptr()) && p.len() == q.len() || p == q
            }
            (Object::Bytes(p), Object::Bytes(q)) => p[..] == q[..],
            (Object::Long(p), Object::Long(q)) => p == q,
            (Object::None, Object::None) => true,
            (Object::Bool(p), Object::Bool(q)) => p == q,
            (Object::Float(p), Object::Float(q)) => float_keys_eq(*p, *q),
            (Object::Instance(p), Object::Instance(q)) if Rc::ptr_eq(p, q) => true,
            // Objects that compare by identity alone: only themselves.
            (Object::Instance(p), Object::Instance(q))
                if identity_instance(p) && identity_instance(q) =>
            {
                false
            }
            (Object::Type(p), Object::Type(q))
                if type_hash_is_identity(p) && type_hash_is_identity(q) =>
            {
                Rc::ptr_eq(p, q)
            }
            (Object::Tuple(p), Object::Tuple(q)) if depth < 3 => {
                p.len() == q.len() && leaf_tuples_eq(p, q, depth + 1)?
            }
            (Object::SimpleNamespace(p), Object::SimpleNamespace(q)) if depth < 3 => {
                leaf_aliases_eq(p, q, depth + 1)?
            }
            // (An `int`-like instance inside a tuple equals only itself
            // here: the native `lru_cache` trusts a native match not to be
            // a subclass's, whose stored owner it guards.)
            _ => return None,
        };
    }
    Some(equal)
}

/// Whether `i` hashes and compares by identity alone: a plain instance
/// (no native payload) whose class keeps `object`'s `__hash__`, `__eq__`
/// and `__ne__`.
#[inline]
pub(crate) fn identity_instance(i: &crate::types::PyInstance) -> bool {
    use crate::types::Dunder;
    i.native.get().is_none()
        && i.class_dunder(Dunder::Hash).object_owner()
        && i.class_dunder(Dunder::Eq).object_owner()
        && i.class_dunder(Dunder::Ne).object_owner()
}

/// A machine `int`'s value, or an [`int_like_value`] instance's.
#[inline]
fn int_like(o: &Object) -> Option<i64> {
    match o {
        Object::Int(v) => Some(*v),
        Object::Instance(i) => int_like_value(i),
        _ => None,
    }
}

/// The hash of the class `t`, for which [`type_hash_is_identity`].
#[inline]
pub fn class_hash(t: &Rc<crate::types::TypeObject>) -> i64 {
    pointer_hash(Rc::as_ptr(t).cast())
}

/// Whether class `t` hashes and compares by identity: its metaclass
/// keeps `type`'s `__hash__` and `__eq__` (no Python runs for either).
#[inline]
pub fn type_hash_is_identity(t: &crate::types::TypeObject) -> bool {
    // SAFETY: a GIL-serialized read of the metaclass cell, ended before
    // anything runs.
    let meta = unsafe { t.metaclass.peek() };
    if t.c_ext_ptr.get() != 0 {
        // (An extension's class: a metaclass of the extension's own may hash
        // in C, unless both slots are `type`'s, as those of NumPy's are.)
        return meta.is_some_and(|m| {
            m.as_ref().is_none_or(|m| {
                let own = |d: crate::types::DunderInfo| !(d.object_owner() || d.type_owner());
                crate::Rc::ptr_eq(m, &crate::builtin_types::builtin_types().type_)
                    || !(own(m.dunder(crate::types::Dunder::Hash))
                        || own(m.dunder(crate::types::Dunder::Eq)))
            })
        });
    }
    let Some(meta) = meta else {
        return t
            .metaclass
            .borrow()
            .as_ref()
            .is_none_or(meta_hash_is_identity);
    };
    meta.as_ref().is_none_or(meta_hash_is_identity)
}

/// Whether metaclass `m` keeps `type`'s `__hash__` and `__eq__`.
#[inline]
fn meta_hash_is_identity(m: &crate::Rc<crate::types::TypeObject>) -> bool {
    crate::Rc::ptr_eq(m, &crate::builtin_types::builtin_types().type_) || {
        let hash = m.dunder(crate::types::Dunder::Hash);
        !(hash.user_defined() || hash.is_none())
            && !m.dunder(crate::types::Dunder::Eq).user_defined()
    }
}

impl crate::dictmap::Probe for LeafProbe<'_> {
    #[inline(always)]
    fn probe_hash(&self) -> i64 {
        self.hash
    }

    #[inline(always)]
    fn probe_eq(&self, key: &DictKey) -> bool {
        match (self.key, &key.0) {
            // (The same string object, an interned name's usual case,
            // settles before any byte compare.)
            (Object::Str(a), Object::Str(b)) => {
                SharedStr::ptr_eq(a, b) || crate::dictmap::key_bytes_eq(a.as_bytes(), b.as_bytes())
            }
            (Object::Int(a), Object::Int(b)) => a == b,
            // The same class (a class probe meets its own entry).
            (Object::Type(a), Object::Type(b)) if Rc::ptr_eq(a, b) => true,
            // The same instance (CPython compares keys with `is` first).
            (Object::Instance(a), Object::Instance(b)) if Rc::ptr_eq(a, b) => true,
            _ => self.other_eq(key),
        }
    }
}

impl LeafProbe<'_> {
    /// [`crate::dictmap::Probe::probe_eq`] for any pairing but two `str`s
    /// or two `int`s.
    #[inline(never)]
    fn other_eq(&self, key: &DictKey) -> bool {
        match (self.key, &key.0) {
            // Identity settles an instance probe (CPython compares keys
            // with `is` first); any other pairing may need `__eq__`.
            (Object::Instance(a), Object::Instance(b)) if Rc::ptr_eq(a, b) => true,
            // Two weak references whose referents compare by identity.
            (Object::Instance(a), Object::Instance(b))
                if a.native.get().is_none()
                    && crate::stdlib::weakref_real::is_ref_type_raw(a.cls_raw()) =>
            {
                match crate::stdlib::weakref_real::ref_keys_eq(a, b) {
                    Some(equal) => equal,
                    None => {
                        self.foreign.set(true);
                        false
                    }
                }
            }
            // `int`'s equality, which an `int` subclass that keeps it shares
            // (`re`'s opcodes against each other and against plain ints).
            (Object::Instance(_) | Object::Int(_), Object::Instance(_) | Object::Int(_))
                if int_like(self.key).is_some() && int_like(&key.0).is_some() =>
            {
                int_like(self.key) == int_like(&key.0)
            }
            // `str`'s, likewise.
            (Object::Instance(_) | Object::Str(_), Object::Instance(_) | Object::Str(_))
                if str_like(self.key).is_some() && str_like(&key.0).is_some() =>
            {
                str_like(self.key).map(|s| s.as_bytes()) == str_like(&key.0).map(|s| s.as_bytes())
            }
            (Object::Type(a), Object::Type(b)) if Rc::ptr_eq(a, b) => true,
            (Object::Function(a), Object::Function(b)) => Rc::ptr_eq(a, b),
            (Object::Builtin(a), Object::Builtin(b)) => Rc::ptr_eq(a, b),
            (Object::BoundMethod(a), Object::BoundMethod(b))
                if matches!(
                    (&a.function, &b.function),
                    (Object::Function(_), Object::Function(_))
                ) =>
            {
                a.function.is_same(&b.function) && a.receiver.is_same(&b.receiver)
            }
            (Object::Generator(a), Object::Generator(b))
            | (Object::Coroutine(a), Object::Coroutine(b))
            | (Object::AsyncGenerator(a), Object::AsyncGenerator(b)) => Rc::ptr_eq(a, b),
            (Object::Module(a), Object::Module(b)) => Rc::ptr_eq(a, b),
            (Object::Bytes(a), Object::Bytes(b)) => a[..] == b[..],
            (Object::Long(a), Object::Long(b)) => a == b,
            (Object::None, Object::None) => true,
            (Object::Bool(a), Object::Bool(b)) => a == b,
            (Object::Float(a), Object::Float(b)) => float_keys_eq(*a, *b),
            // The same tuple: equal, as CPython's `is` test finds it first.
            (Object::Tuple(a), Object::Tuple(b)) if crate::shared_value::ThinArc::ptr_eq(a, b) => {
                true
            }
            // Item by item; any item pairing other than int-int or str-str
            // (an equal `True` or `1.0`, say) may need Python's equality.
            (Object::Tuple(a), Object::Tuple(b)) if a.len() == b.len() => {
                match leaf_tuples_eq(a, b, 0) {
                    Some(equal) => equal,
                    None => {
                        self.foreign.set(true);
                        false
                    }
                }
            }
            // Two frozensets, as far as their items compare natively.
            (Object::FrozenSet(a), Object::FrozenSet(b)) => {
                Rc::ptr_eq(a, b)
                    || crate::setalg::pure(|| crate::setalg::equal(a, b)).unwrap_or_else(|| {
                        self.foreign.set(true);
                        false
                    })
            }
            (Object::SimpleNamespace(a), Object::SimpleNamespace(b)) => {
                match leaf_aliases_eq(a, b, 0) {
                    Some(equal) => equal,
                    None => {
                        self.foreign.set(true);
                        false
                    }
                }
            }
            // `tuple`'s equality, which a tuple subclass that keeps it
            // shares (named tuples against each other and against plain
            // tuples): the same, on the tuples they hold.
            (Object::Instance(_) | Object::Tuple(_), Object::Instance(_) | Object::Tuple(_))
                if tuple_like(self.key).is_some() && tuple_like(&key.0).is_some() =>
            {
                let (Some(a), Some(b)) = (tuple_like(self.key), tuple_like(&key.0)) else {
                    return false;
                };
                if a.len() != b.len() {
                    return false;
                }
                match leaf_tuples_eq(a, b, 0) {
                    Some(equal) => equal,
                    None => {
                        self.foreign.set(true);
                        false
                    }
                }
            }
            // Any other pair a comparison settles with no code run
            // (`2 ** 70` against `2.0 ** 70`, two ranges).
            (a, b) => {
                crate::plain_compare(a, b, weavepy_compiler::CompareKind::Eq).unwrap_or_else(|| {
                    self.foreign.set(true);
                    false
                })
            }
        }
    }
}

/// Count of "exotic" keys ever inserted into a *class* dict: any key
/// that is not a plain `Object::Str`. While zero (every real-world
/// program), `TypeObject::lookup`'s native [`StrKey`] walk is
/// authoritative and the Python-`__eq__` fallback probe is skipped
/// entirely. Bumped by the class-creation seams that can accept an
/// arbitrary mapping namespace (`type(name, bases, ns)`, class bodies
/// with computed keys); monotone, never reset.
static EXOTIC_CLASS_KEYS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Record that `key` is entering a class dict; bumps the global exotic
/// counter when it is not a plain interned-string key.
#[inline]
pub fn note_class_dict_key(key: &DictKey) {
    if !matches!(key.0, Object::Str(_)) {
        EXOTIC_CLASS_KEYS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// True once any class dict anywhere has held a non-`str` key, i.e.
/// the moment `StrKey`-only MRO walks stop being authoritative for
/// misses.
#[inline]
pub fn exotic_str_keys_possible() -> bool {
    EXOTIC_CLASS_KEYS.load(std::sync::atomic::Ordering::Acquire) != 0
}

/// The counter [`exotic_str_keys_possible`] reads, for native code that
/// reads it in line (a `usize`: nonzero once exotic keys are possible).
pub(crate) fn exotic_str_keys_flag() -> *const usize {
    EXOTIC_CLASS_KEYS.as_ptr()
}

/// Reach for the running interpreter to compute a user instance's Python
/// `__hash__`. `DictKey`'s `Hash`/`Eq` impls have no interpreter handle, so
/// they borrow the thread's published interpreter pointer — the same bridge
/// `_imp`/`_thread`/the C-API iterator use. Returns `None` when no
/// interpreter is active (e.g. a dict built from pure-Rust setup), so the
/// caller falls back to the native structural behaviour.
fn current_interp_hash(obj: &Object) -> Option<i64> {
    if let Some(h) = current_kept_hash(obj) {
        return h.map_err(stash_key_cmp_error).ok();
    }
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: the pointer is published by the bytecode dispatch loop for the
    // running thread and used only to re-enter the interpreter synchronously,
    // mirroring the established reentrant-callback pattern in `_imp`/`_thread`.
    let interp = unsafe { &mut *ptr };
    // RFC 0039 (WS5): this re-entrant `__hash__` may run while a `set`/`dict`
    // holds its `GilCell` mutex (we were called from `DictKey::hash` during an
    // insert/lookup). Suppress the cooperative GIL hand-off for its duration so
    // another thread can't take the GIL and then deadlock on that same mutex.
    let _no_yield = crate::gil::no_gil_handoff();
    interp.reentrant_py_hash(obj)
}

/// `hash(obj)` of a plain instance whose class's `__hash__` is a Python
/// function with a kept activation waiting (see
/// `Interpreter::kept_key_hash`), which it runs in, ahead of the native
/// kinds and the leaf evaluation: none of them has one. `None`, nothing
/// run, for any other.
#[inline]
fn current_kept_hash(obj: &Object) -> Option<Result<i64, RuntimeError>> {
    let Object::Instance(inst) = obj else {
        return None;
    };
    if inst.native.get().is_some() {
        return None;
    }
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: see `current_interp_hash`.
    unsafe { &mut *ptr }.kept_key_hash(inst, obj)
}

/// `a == b` (its truth) of two plain instances by `a`'s class's Python
/// `__eq__`, when that has a kept activation waiting (see
/// `Interpreter::kept_key_eq`). `None`, nothing run, for any other pair.
#[inline]
fn current_kept_eq(a: &Object, b: &Object) -> Option<Result<bool, RuntimeError>> {
    if !matches!((a, b), (Object::Instance(_), Object::Instance(_))) {
        return None;
    }
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: see `current_interp_hash`.
    unsafe { &mut *ptr }.kept_key_eq(a, b)
}

/// `a == b` (its truth) of two objects of one type that C allocated: the
/// type's own comparison, which is all that CPython asks. `None` for any
/// other pair, and if the type's answer is no `bool`.
#[inline]
fn extension_eq(a: &Object, b: &Object) -> Option<Result<bool, RuntimeError>> {
    let (Object::Foreign(x), Object::Foreign(y)) = (a, b) else {
        return None;
    };
    if !Rc::ptr_eq(&x.class, &y.class) {
        return None;
    }
    match crate::foreign::compare(weavepy_compiler::CompareKind::Eq, a, b) {
        Ok(Object::Bool(eq)) => Some(Ok(eq)),
        Ok(_) => None,
        Err(e) => Some(Err(e)),
    }
}

/// `a == b` of two plain instances of one class whose Python `__eq__`
/// evaluates as a pure leaf (see `Interpreter::leaf_instance_eq`).
#[inline]
fn current_leaf_eq(a: &Object, b: &Object) -> Option<bool> {
    if !matches!((a, b), (Object::Instance(_), Object::Instance(_))) {
        return None;
    }
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: see `current_interp_hash`; the evaluation reads only.
    unsafe { &*ptr }.leaf_instance_eq(a, b)
}

/// [`current_interp_hash`] for an instance whose `__hash__` evaluates as a
/// pure leaf (see `Interpreter::leaf_instance_hash`): no reentrant call,
/// and no code run. `None` when it doesn't apply.
fn current_interp_pure_hash(obj: &Object) -> Option<i64> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: see `current_interp_hash`; the evaluation reads only.
    unsafe { &*ptr }.leaf_instance_hash(obj)
}

/// Companion to [`current_interp_hash`] for `a == b` via Python `__eq__`.
fn current_interp_eq(a: &Object, b: &Object) -> Option<bool> {
    if let Some(eq) = current_kept_eq(a, b) {
        return eq.map_err(stash_key_cmp_error).ok();
    }
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: see `current_interp_hash`.
    let interp = unsafe { &mut *ptr };
    // RFC 0039 (WS5): same GIL ↔ cell-mutex hazard as `current_interp_hash` —
    // this `__eq__` can run while a container holds its borrow during a
    // collision check, so hold off the cooperative hand-off until it returns.
    let _no_yield = crate::gil::no_gil_handoff();
    interp.reentrant_py_eq(a, b)
}

/// True when `obj` is a user instance whose class supplies a *callable*
/// `name` dunder (a real Python `def`, not the inherited identity default).
/// Used to gate the reentrant `__eq__` dispatch so plain instances keep the
/// native identity fast path.
///
/// So is a class whose metaclass defines it in Python.
pub(crate) fn instance_has_custom_dunder(obj: &Object, dunder: crate::types::Dunder) -> bool {
    let inst = match obj {
        Object::Instance(inst) => inst,
        Object::Type(t) => return class_has_custom_dunder(t, dunder),
        _ => return false,
    };
    let info = inst.class_dunder(dunder);
    if !info.present() || info.is_none() {
        return false;
    }
    // A Python function, or any other object a user class supplies (e.g.
    // `unittest.mock` installs `Mock` instances as `__hash__` / `__eq__`
    // on per-instance subclasses), needs Python dispatch.
    if info.is_function() || !info.builtin_owner() {
        return true;
    }
    // A built-in type that *overrides* the dunder in its own dict rather
    // than inheriting `object`'s identity default needs Python dispatch
    // too: `weakref` compares/hashes by referent, so its `ref` objects
    // can't be keyed by the native identity path (`test_weakref`/
    // `test_weakset` rely on `ref(a) == ref(a)` and matching hashes
    // finding the same set slot). `object`'s own `__eq__`/`__hash__` —
    // where every *plain* instance resolves — stay native so ordinary
    // objects keep identity semantics, and value-wrapping subclasses
    // (`class C(int)`, struct sequences) keep their native structural
    // comparison via `native`.
    inst.native.get().is_none() && !info.object_owner()
}

/// Whether class `t`'s metaclass defines `dunder` in Python, for `t` itself
/// to hash or compare by. (A metaclass with an `__eq__` often says `__hash__ =
/// type.__hash__`, the identity hash, which `Interpreter::do_hash_call` takes
/// natively too.)
#[inline]
fn class_has_custom_dunder(t: &crate::types::TypeObject, dunder: crate::types::Dunder) -> bool {
    if type_hash_is_identity(t) {
        return false;
    }
    let info = t.metaclass_or_type().dunder(dunder);
    info.user_defined() && info.is_function()
}

/// A plain instance compared by identity: no native payload, and its
/// `__eq__` is `object`'s.
#[inline]
pub(crate) fn plain_identity_eq(inst: &crate::types::PyInstance) -> bool {
    inst.native.get().is_none() && inst.class_dunder(crate::types::Dunder::Eq).object_owner()
}

/// Whether `==` and `!=` ask `inst` nothing but whether it's the same object:
/// it has no value of its own, and neither method is its class's.
#[inline]
pub fn compares_by_identity(inst: &crate::types::PyInstance) -> bool {
    plain_identity_eq(inst) && inst.class_dunder(crate::types::Dunder::Ne).object_owner()
}

/// The needle of a scan (`node in nodes`, `nodes.index(node)`) when it is
/// a plain instance compared by identity: its class's answer is read
/// once, and serves every item of that class. (Asking
/// [`eq_is_identity`] of each pair cost 106 instructions an item.)
pub(crate) struct IdentityNeedle<'a>(&'a crate::types::PyInstance);

impl<'a> IdentityNeedle<'a> {
    /// `None` unless `needle` is a plain instance (no native payload)
    /// whose class has no `__eq__` of its own.
    #[inline]
    pub(crate) fn new(needle: &'a Object) -> Option<Self> {
        match needle {
            // (The classes are compared where they lie, which a build
            // without the GIL doesn't allow.)
            Object::Instance(i)
                if i.native.get().is_none()
                    && !crate::gil::free_threading_enabled()
                    && !instance_has_custom_eq(needle) =>
            {
                Some(Self(i))
            }
            _ => None,
        }
    }

    /// `x == needle` where it is settled here: `true` for the needle
    /// itself, `false` for another plain instance of the needle's class
    /// or a native scalar (every `__eq__` the protocol would try answers
    /// `NotImplemented`). `None` for any other item.
    #[inline(always)]
    pub(crate) fn eq(&self, x: &Object) -> Option<bool> {
        match x {
            Object::Instance(i) => {
                if std::ptr::eq(Rc::as_ptr(i), self.0) {
                    Some(true)
                } else if std::ptr::eq(i.cls_raw(), self.0.cls_raw()) && i.native.get().is_none() {
                    Some(false)
                } else {
                    None
                }
            }
            Object::None | Object::Bool(_) | Object::Int(_) | Object::Float(_) | Object::Str(_) => {
                Some(false)
            }
            _ => None,
        }
    }
}

/// [`instance_has_custom_dunder`] for `__eq__`: membership tests and
/// `list.remove`/`index`/`count` ask it for every element they compare.
pub(crate) fn instance_has_custom_eq(obj: &Object) -> bool {
    instance_has_custom_dunder(obj, crate::types::Dunder::Eq)
}

/// `a == b` can only be `object`'s identity default: each side is a
/// plain instance (no native payload, no `__eq__` override) or a native
/// scalar, and at least one is such an instance, so every `__eq__` the
/// protocol would try returns `NotImplemented` for the pair.
pub(crate) fn eq_is_identity(a: &Object, b: &Object) -> bool {
    fn plain(o: &Object) -> bool {
        matches!(o, Object::Instance(i) if i.native.get().is_none()) && !instance_has_custom_eq(o)
    }
    fn scalar(o: &Object) -> bool {
        matches!(
            o,
            Object::None
                | Object::Bool(_)
                | Object::Int(_)
                | Object::Long(_)
                | Object::Float(_)
                | Object::Complex(_)
                | Object::Str(_)
                | Object::WStr(_)
                | Object::Bytes(_)
        )
    }
    match (plain(a), plain(b)) {
        (true, true) => true,
        (true, false) => scalar(b),
        (false, true) => scalar(a),
        (false, false) => false,
    }
}

/// True when a `set`/`dict` key needs Python-level `__eq__` dispatch rather
/// than the native [`Object::eq_value`] fast path: a foreign extension
/// scalar (numpy `int64`/`float64`/…), a user instance with a custom
/// `__eq__`, or a *hashable container* (`tuple`/`frozenset`) that
/// transitively holds one. `eq_value` compares only native pairs, so it
/// returns `false` for two distinct foreign scalars even when numpy's
/// `tp_richcompare` deems them equal; a `tuple` such as
/// `(np.int64(0), np.int64(1))` therefore never matched an equal stored key
/// (its hash *does* match — see [`DictKey::hash`]). That silently broke
/// `pd.IntervalIndex` uniqueness/dedup: `is_unique` keys `(left, right)`
/// numpy-scalar pairs in a `set`, and `intersection`/`_is_strictly_
/// monotonic_increasing` build on it. Recursion is bounded because only
/// immutable, bottom-up-built containers are hashable enough to be keys.
pub(crate) fn key_needs_interp_eq(obj: &Object) -> bool {
    match obj {
        Object::Foreign(_) => true,
        Object::Tuple(items) => items.iter().any(key_needs_interp_eq),
        Object::FrozenSet(s) => s.iter().any(|k| key_needs_interp_eq(&k.0)),
        // A PEP 604 union compares as a *set* of members (CPython
        // `union_richcompare`), including against typing's
        // `_UnionGenericAlias` — structural namespace equality can't
        // express either (RFC 0076 WS5).
        Object::SimpleNamespace(_) => crate::is_pep604_union(obj).is_some(),
        // (A tuple's subclass, a named tuple's class too, compares as the
        // tuple it holds.)
        Object::Instance(inst)
            if matches!(
                inst.native.get(),
                Some(Object::Tuple(_) | Object::FrozenSet(_))
            ) =>
        {
            instance_has_custom_dunder(obj, crate::types::Dunder::Eq)
                || inst.native.get().is_some_and(key_needs_interp_eq)
        }
        _ => instance_has_custom_dunder(obj, crate::types::Dunder::Eq),
    }
}

/// `a == b` with CPython's `PyObject_RichCompareBool(a, b, Py_EQ)`
/// semantics, for sequence membership / `count` / `index`:
///
/// 1. identity first — `x is y` ⇒ equal (so `nan in [nan]` for the same
///    nan is `True`), then
/// 2. when either operand carries a user `__eq__`, dispatch the *full*
///    Python comparison (both directions, reflected `__eq__`), and
///    **propagate** any exception it raises (CPython's `list.count` /
///    `.index` let a `__eq__` exception escape), otherwise
/// 3. fall back to native structural equality.
///
/// The interpreter is reached through the published per-thread pointer —
/// the same bridge `DictKey`/`_thread`/the C-API use — so a plain
/// `fn(&[Object])` builtin can honour Python comparisons. With no active
/// interpreter (pure-Rust setup) it degrades to `eq_value`.
pub(crate) fn member_eq(a: &Object, b: &Object) -> Result<bool, RuntimeError> {
    if a.is_same(b) {
        return Ok(true);
    }
    // Two distinct plain instances (`object.__eq__` on both sides) are
    // unequal: both comparisons return `NotImplemented`. Settled before
    // the general path, which resolves each side's `__eq__` twice.
    if let (Object::Instance(x), Object::Instance(y)) = (a, b) {
        if plain_identity_eq(x) && plain_identity_eq(y) {
            return Ok(false);
        }
    }
    // Dispatch the full Python comparison whenever an operand can carry
    // custom `__eq__` semantics: a pure-Python instance with a user dunder,
    // OR a foreign (C-extension) object whose `tp_richcompare` the native
    // `eq_value` fast path cannot see. Without the foreign case, `dtype in
    // (a, b)` / `[dtype].count(other)` compare a numpy dtype/scalar against a
    // primitive via `eq_value` (always unequal) even though `dtype == "int8"`
    // is `True` through the reflected richcompare. A matching *container*
    // pair can carry such an element at any depth (`[(1, Timestamp), …]
    // .index((1, Timestamp))` in pandas' `test_factorize`), so a
    // container-vs-container pair dispatches too — `deep_equal_collection`
    // recurses per element through the interpreter.
    // (A subclass's instance, a named tuple included, as the container it
    // holds.)
    fn deep_dispatch(o: &Object) -> bool {
        match o {
            Object::Tuple(_)
            | Object::List(_)
            | Object::Dict(_)
            | Object::Set(_)
            | Object::FrozenSet(_)
            | Object::Slice(_)
            | Object::DictView(_)
            | Object::MappingProxy(_) => true,
            Object::Instance(inst) => matches!(
                inst.native.get(),
                Some(
                    Object::Tuple(_)
                        | Object::List(_)
                        | Object::Dict(_)
                        | Object::Set(_)
                        | Object::FrozenSet(_)
                )
            ),
            _ => false,
        }
    }
    if instance_has_custom_eq(a)
        || instance_has_custom_eq(b)
        || matches!(a, Object::Foreign(_))
        || matches!(b, Object::Foreign(_))
        || (deep_dispatch(a) && deep_dispatch(b))
    {
        if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: see `current_interp_eq`.
            let interp = unsafe { &mut *ptr };
            let _no_yield = crate::gil::no_gil_handoff();
            return interp.reentrant_py_eq_bool(a, b);
        }
    }
    Ok(a.eq_value(b))
}

// ---- recursive-`repr` guard (CPython `Py_ReprEnter`/`Py_ReprLeave`) ----

struct ReprGuardState {
    /// Ids of containers whose `repr` is currently being rendered on this
    /// thread, so a self-referential container yields `[...]`/`{...}` rather
    /// than recursing forever.
    stack: Vec<usize>,
    /// Set when nesting reached `sys.getrecursionlimit()`; the outermost
    /// `repr`/`str` boundary turns it into a `RecursionError`.
    overflow: bool,
}

thread_local! {
    static REPR_GUARD: RefCell<ReprGuardState> =
        const { RefCell::new(ReprGuardState { stack: Vec::new(), overflow: false }) };
}

/// Begin rendering container `id`. Returns `false` when `id` is already being
/// rendered (a reference cycle — the caller emits its `…` marker) or when the
/// nesting depth has hit `sys.getrecursionlimit()` (sets the overflow flag, so
/// the boundary raises `RecursionError` instead of blowing the native stack).
fn repr_enter(id: usize) -> bool {
    // `try_with`: a leaked stream can drop during thread-local *destruction*
    // (its `Drop` renders a repr for the unclosed-file ResourceWarning); the
    // guard TLS may already be gone, and `with` would abort the process.
    // No guard means no cycle in flight — admit.
    REPR_GUARD
        .try_with(|g| {
            let mut b = g.borrow_mut();
            if b.stack.contains(&id) {
                return false;
            }
            if b.stack.len() >= crate::recursion::recursion_limit() {
                b.overflow = true;
                return false;
            }
            b.stack.push(id);
            true
        })
        .unwrap_or(true)
}

/// Finish rendering the container most recently admitted by [`repr_enter`].
fn repr_leave() {
    let _ = REPR_GUARD.try_with(|g| {
        g.borrow_mut().stack.pop();
    });
}

/// Render `f` at a Python-visible `repr()`/`str()` boundary, mapping a
/// recursion-limit overflow to `Err(())` (the caller raises `RecursionError`).
/// Only the *outermost* boundary clears/inspects the overflow flag, so a
/// user `__repr__` that itself calls `repr()` still shares one cycle stack.
pub(crate) fn repr_guarded<F: FnOnce() -> String>(f: F) -> Result<String, ()> {
    let outer = REPR_GUARD.with(|g| g.borrow().stack.is_empty());
    if outer {
        REPR_GUARD.with(|g| g.borrow_mut().overflow = false);
    }
    let s = f();
    let overflowed = outer && REPR_GUARD.with(|g| std::mem::take(&mut g.borrow_mut().overflow));
    if overflowed {
        Err(())
    } else {
        Ok(s)
    }
}

thread_local! {
    /// First exception raised by a user `__repr__` invoked from the
    /// *infallible* native renderer ([`Object::repr`] — container reprs,
    /// `%`-formatting, the `Debug` impl). Rust's `repr()` returns a plain
    /// `String`, so the error can't propagate the way CPython's
    /// `PyObject_Repr` does (returning NULL); it is parked here and the
    /// fallible boundary (`Vm::repr_of`, `str()`) re-raises it
    /// (test_dict `test_repr`: `repr({1: BadRepr()})` must surface `Exc`).
    static REPR_ERROR: RefCell<Option<RuntimeError>> = const { RefCell::new(None) };
}

/// Park `err` as the pending repr error (first one wins, matching CPython
/// aborting the whole repr on the first failing element).
pub(crate) fn stash_repr_error(err: RuntimeError) {
    REPR_ERROR.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    });
}

/// Take the pending repr error, if any. Called at fallible repr/str
/// boundaries; also used to *clear* stale state before rendering.
pub(crate) fn take_repr_error() -> Option<RuntimeError> {
    REPR_ERROR.with(|slot| slot.borrow_mut().take())
}

impl PartialEq for DictKey {
    fn eq(&self, other: &Self) -> bool {
        // Two plain strings or machine ints, the common keys, are equal by
        // value alone (a string by identity first), before the general
        // identity test below.
        match (&self.0, &other.0) {
            (Object::Str(a), Object::Str(b)) => {
                return SharedStr::ptr_eq(a, b)
                    || crate::dictmap::key_bytes_eq(a.as_bytes(), b.as_bytes());
            }
            (Object::Int(a), Object::Int(b)) => return a == b,
            _ => {}
        }
        // CPython compares dict/set keys with `a is b or a == b`; the identity
        // half makes a stored `nan` findable by itself (`{nan}` contains its
        // own nan even though `nan != nan`).
        if self.0.is_same(&other.0) {
            return true;
        }
        // Native fast path also covers instance *identity* (`Rc::ptr_eq`),
        // which is the `a is b` half of CPython's dict-key comparison.
        if self.0.eq_value(&other.0) {
            return true;
        }
        // Distinct user instances with a custom `__eq__` compare through it
        // so a class defining `__eq__`/`__hash__` works as a `set`/`dict`
        // key. Plain instances (no custom `__eq__`) keep identity semantics,
        // already decided by the `eq_value` fast path above.
        //
        // A foreign extension scalar (numpy `int64`/…) compares to the equal
        // Python scalar only through its `tp_richcompare` — `eq_value` above
        // knows only native pairs — so route it through the interpreter too.
        // With the shared `tp_hash` (see `py_hash_value`) this is what lets
        // `d[np.int64(0)]` find the `0` key (numpy's `np.roll` shifts dict).
        // The same holds for a `tuple`/`frozenset` *containing* such a scalar
        // (`key_needs_interp_eq` recurses): a native element-wise `eq_value`
        // can't equate two distinct numpy scalars, so the whole container is
        // compared via Python `==` (`pd.IntervalIndex` dedup keys `(left,
        // right)` numpy pairs in a `set`).
        if key_needs_interp_eq(&self.0) || key_needs_interp_eq(&other.0) {
            // Two plain weak references (a `WeakSet`'s probe and member)
            // whose referents compare natively: no Python to run.
            if let Some(eq) = crate::stdlib::weakref_real::plain_refs_eq(&self.0, &other.0) {
                return eq;
            }
            // Deferred-dispatch probe: report the need for a Python
            // comparison instead of running it under the table's borrow
            // (gh-140551: that user code may mutate the very dict being
            // walked); the caller retries on the borrow-free path.
            if key_eq_defer_active() {
                KEY_COMPARISON.with(|state| state.deferred.set(true));
                return false;
            }
            // CPython dispatches `__eq__` only between keys in the *same
            // hash bucket*; unequal hashes mean "not equal" without any
            // user code. The tables compare stored hashes first, but a
            // caller comparing two keys directly does not, so enforce
            // the bucket precondition here — sqlalchemy's
            // `constraints.discard(ColumnSet())` probes a 1-element set
            // with a key whose `__eq__` returns a SQL clause that *raises*
            // on truthiness, and CPython never invokes it (hashes differ).
            //
            // Consult the recorded hash first (the value the table stored
            // when the key was hashed — CPython's `ep->me_hash`), so the
            // check never re-dispatches a stored key's `__hash__`:
            // `test_setdefault_atomic` counts exactly one call per key.
            let h_self = recorded_key_hash(&self.0).unwrap_or_else(|| {
                py_hash_value(&self.0).unwrap_or_else(|| identity_hash(&self.0))
            });
            let h_other = recorded_key_hash(&other.0).unwrap_or_else(|| {
                py_hash_value(&other.0).unwrap_or_else(|| identity_hash(&other.0))
            });
            if h_self != h_other {
                return false;
            }
            // (The stored key's `__eq__` first, CPython's argument order:
            // a table's probe compares as `probe == stored`.)
            if let Some(eq) = current_interp_eq(&other.0, &self.0) {
                return eq;
            }
        }
        false
    }
}

impl Eq for DictKey {}

struct KeyComparisonState {
    /// First exception raised by a Python `__hash__`/`__eq__` invoked from
    /// `DictKey`'s `Hash`/`Eq` while a `set`/`dict` probed the hash table.
    /// Those Rust traits are infallible, so they can't return the error the
    /// way CPython's `PyObject_Hash`/`PyObject_RichCompareBool` do (returning
    /// -1 to abort the operation). Instead the error is parked here and the
    /// surrounding set/dict operation re-raises it via [`key_cmp_scope`]
    /// (`test_set` `test_badcmp` / `test_8420_set_merge`).
    error: std::cell::RefCell<Option<RuntimeError>>,
    /// Depth of active `with_key_eq_deferred` scopes.
    defer_depth: std::cell::Cell<usize>,
    /// A stored key needs a Python comparison outside the table borrow.
    deferred: std::cell::Cell<bool>,
}

thread_local! {
    // Only this thread accesses the bookkeeping, and no borrow survives
    // a Python callback. Keep related fields together so each scope needs
    // one TLS lookup and no cross-thread lock.
    static KEY_COMPARISON: KeyComparisonState = const { KeyComparisonState {
        error: std::cell::RefCell::new(None),
        defer_depth: std::cell::Cell::new(0),
        deferred: std::cell::Cell::new(false),
    } };
}

/// Park `err` as the pending key-comparison error (first one wins, matching
/// CPython aborting on the first failed compare). Called from the reentrant
/// `__hash__`/`__eq__` bridges when the callback raises.
pub(crate) fn stash_key_cmp_error(err: RuntimeError) {
    KEY_COMPARISON.with(|state| {
        let mut slot = state.error.borrow_mut();
        if slot.is_none() {
            *slot = Some(err);
        }
    });
}

#[inline]
fn key_cmp_error_pending() -> bool {
    KEY_COMPARISON.with(|state| state.error.borrow().is_some())
}

/// Run `f` — a closure that performs set or dict probes which may
/// re-enter a Python `__hash__`/`__eq__` — and surface any exception those
/// callbacks raised. The pending error of an *outer* scope is saved across
/// the call and restored afterwards, so a re-entrant set/dict mutation from
/// inside a comparison (`bad_eq.__eq__` calling `set2.clear()`) neither loses
/// nor steals the outer operation's error.
pub(crate) fn key_cmp_scope<T>(f: impl FnOnce() -> T) -> Result<T, RuntimeError> {
    KEY_COMPARISON.with(|state| {
        // (An error is rarely parked: the large value moves only then.)
        let saved = if state.error.borrow().is_some() {
            state.error.borrow_mut().take()
        } else {
            None
        };
        let out = f();
        let mine = if state.error.borrow().is_some() || saved.is_some() {
            state.error.replace(saved)
        } else {
            None
        };
        match mine {
            Some(err) => Err(err),
            None => Ok(out),
        }
    })
}

/// Run a native dict-table probe with Python `__eq__` dispatch *deferred*:
/// inside `f`, `DictKey::eq` never re-enters the interpreter — it reports
/// "not equal" and raises a flag instead. Returns `(result, deferred)`;
/// a `true` flag means the probe was inconclusive (some stored key needed a
/// Python comparison) and the caller must retry on the borrow-free
/// [`dict_reentrant_find`] path. This is what protects the *stored*-key
/// side of gh-140551/bpo-40489: a plain `'test' in d` probe can hit a
/// stored `str` subclass whose `__eq__` clears the dict mid-walk.
pub(crate) fn with_key_eq_deferred<T>(f: impl FnOnce() -> T) -> (T, bool) {
    KEY_COMPARISON.with(|state| {
        state.defer_depth.set(state.defer_depth.get() + 1);
        let saved = state.deferred.replace(false);
        let out = f();
        let deferred = state.deferred.replace(saved);
        state.defer_depth.set(state.defer_depth.get() - 1);
        (out, deferred)
    })
}

/// [`with_key_eq_deferred`] around [`key_cmp_scope`], in one visit to the
/// thread's comparison state.
pub(crate) fn key_cmp_deferred<T>(f: impl FnOnce() -> T) -> (Result<T, RuntimeError>, bool) {
    KEY_COMPARISON.with(|state| {
        state.defer_depth.set(state.defer_depth.get() + 1);
        let saved_deferred = state.deferred.replace(false);
        // (An error is rarely parked: the large value moves only then.)
        let saved_error = if state.error.borrow().is_some() {
            state.error.borrow_mut().take()
        } else {
            None
        };
        let out = f();
        let mine = if state.error.borrow().is_some() || saved_error.is_some() {
            state.error.replace(saved_error)
        } else {
            None
        };
        let deferred = state.deferred.replace(saved_deferred);
        state.defer_depth.set(state.defer_depth.get() - 1);
        (mine.map_or(Ok(out), Err), deferred)
    })
}

fn key_eq_defer_active() -> bool {
    KEY_COMPARISON.with(|state| state.defer_depth.get() > 0)
}

/// True when a dict operation keyed by `key` can run *user Python* during
/// the hash-table walk — its class (or a tuple element's class) supplies a
/// non-builtin `__eq__` or `__hash__`. Such operations must take the
/// borrow-free two-phase path ([`dict_reentrant_find`] + pinned mutation)
/// because that user code may raise, or re-enter the interpreter and mutate
/// the same dict (gh-140551), and because CPython invokes `__hash__`
/// exactly once per operation (`test_setdefault_atomic`). So must one whose
/// type is an extension's with a comparison of its own. Builtin-owned
/// overrides (`weakref` comparing by referent) stay on the fast path: they
/// cannot re-enter user code.
#[inline]
pub(crate) fn dict_key_is_reentrant(key: &Object) -> bool {
    match key {
        Object::Instance(inst) => {
            inst.class_dunder(crate::types::Dunder::Eq).user_defined()
                || inst.class_dunder(crate::types::Dunder::Hash).user_defined()
                || (inst.cls_raw().c_ext_ptr.get() != 0
                    && instance_has_custom_dunder(key, crate::types::Dunder::Eq))
                || match inst.native.get() {
                    Some(Object::Tuple(items)) => items.iter().any(dict_key_is_reentrant),
                    _ => false,
                }
        }
        // (C code compares it.)
        Object::Foreign(_) => true,
        Object::Tuple(items) => items.iter().any(dict_key_is_reentrant),
        Object::Type(t) => {
            class_has_custom_dunder(t, crate::types::Dunder::Eq)
                || class_has_custom_dunder(t, crate::types::Dunder::Hash)
        }
        _ => false,
    }
}

/// Probe result of [`dict_reentrant_probe`]: the key's Python hash plus
/// the equal *stored* key, if any.
pub(crate) struct ReentrantProbe {
    pub(crate) hash: i64,
    pub(crate) stored: Option<Object>,
}

/// What a table of keys, a dictionary's or a set's, tells the borrow-free
/// probe.
pub trait KeyTable {
    fn find_by_hash(&self, hash: i64, eq: impl FnMut(&DictKey) -> bool) -> Option<usize>;
    fn stamp(&self) -> (usize, usize, u32, i64);
    fn key_is_at(&self, place: *const DictKey, key: &Object) -> bool;
}

impl KeyTable for DictData {
    #[inline]
    fn find_by_hash(&self, hash: i64, eq: impl FnMut(&DictKey) -> bool) -> Option<usize> {
        (**self).find_by_hash(hash, eq)
    }
    #[inline]
    fn stamp(&self) -> (usize, usize, u32, i64) {
        (**self).stamp()
    }
    #[inline]
    fn key_is_at(&self, place: *const DictKey, key: &Object) -> bool {
        (**self).key_is_at(place, key)
    }
}

impl KeyTable for SetData {
    fn find_by_hash(&self, hash: i64, eq: impl FnMut(&DictKey) -> bool) -> Option<usize> {
        self.find_by_hash(hash, eq)
    }
    fn stamp(&self) -> (usize, usize, u32, i64) {
        self.stamp()
    }
    fn key_is_at(&self, place: *const DictKey, key: &Object) -> bool {
        self.key_is_at(place, key)
    }
}

/// The hash of `key`, computed once with no borrow held.
pub(crate) fn reentrant_hash(key: &Object) -> Result<i64, RuntimeError> {
    if let Some(hash) = current_kept_hash(key) {
        let hash = hash?;
        if let Object::Instance(inst) = key {
            inst.hash_cache.store(hash);
        }
        return Ok(hash);
    }
    Ok(key_cmp_scope(|| py_hash_value(key))?.unwrap_or_else(|| identity_hash(key)))
}

/// Borrow-free dict lookup for a key whose `__hash__`/`__eq__` can run user
/// Python.
///
/// The Python hash is computed exactly once, up front, with no borrow held
/// (CPython's `PyObject_Hash` runs before the table walk — a raising
/// `__hash__` surfaces here, and `test_setdefault_atomic` counts one call
/// per operation). Python `__eq__` likewise only ever runs with no borrow
/// held on `d`; if it re-enters and mutates the dict (its
/// [`crate::dictmap::Table::stamp`] tells, and whether the key just
/// compared is still in its place), the walk restarts against a fresh
/// same-hash snapshot with prior comparison results memoised — the restart
/// CPython's `lookdict` performs when it detects a mutated table
/// (gh-140551, dict `test_clear_at_lookup`).
pub(crate) fn dict_reentrant_probe(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<ReentrantProbe, RuntimeError> {
    let kh = match current_kept_hash(key) {
        // (Recorded, as `py_hash_value` records it.)
        Some(hash) => {
            let hash = hash?;
            if let Object::Instance(inst) = key {
                inst.hash_cache.store(hash);
            }
            hash
        }
        None => match leaf_instance_probe(d, key) {
            Ok((hash, i)) => {
                let stored = i.and_then(|i| d.borrow().get_index(i).map(|(k, _)| k.0.clone()));
                return Ok(ReentrantProbe { hash, stored });
            }
            // (A pure `__hash__`'s answer, as the full call would give it.)
            Err(Some(hash)) => hash,
            Err(None) => {
                key_cmp_scope(|| py_hash_value(key))?.unwrap_or_else(|| identity_hash(key))
            }
        },
    };
    dict_reentrant_probe_hashed(d, key, kh)
}

/// [`dict_reentrant_probe`] of a key whose hash is known: `kh`.
#[inline]
pub(crate) fn dict_reentrant_probe_hashed(
    d: &RefCell<DictData>,
    key: &Object,
    kh: i64,
) -> Result<ReentrantProbe, RuntimeError> {
    reentrant_probe_hashed(d, key, kh)
}

/// [`dict_reentrant_probe_hashed`] of a dictionary or a set.
pub(crate) fn reentrant_probe_hashed<T: KeyTable>(
    d: &RefCell<T>,
    key: &Object,
    kh: i64,
) -> Result<ReentrantProbe, RuntimeError> {
    let mut memo: Vec<(Object, bool)> = Vec::new();
    // No stored key of that hash, the key itself, or one other instance
    // compared by a method with a kept activation, the commonest probes:
    // settled here, with nothing collected.
    {
        let (mut first, mut more) = (None, false);
        let (at, stamp) = {
            let m = d.borrow();
            let at = m.find_by_hash(kh, |k| {
                if k.0.is_same(key) {
                    return true;
                }
                more = first.is_some();
                if !more {
                    first = Some((k.0.clone(), std::ptr::from_ref(k)));
                }
                more
            });
            (at, m.stamp())
        };
        let Some((stored, place)) = first else {
            return Ok(ReentrantProbe {
                hash: kh,
                stored: at.map(|_| key.clone()),
            });
        };
        if !more && at.is_none() {
            // (A `__eq__` that evaluates as a pure leaf runs no code.)
            let eq = if let Some(eq) = current_leaf_eq(&stored, key) {
                eq
            } else if let Some(eq) = current_kept_eq(&stored, key) {
                eq?
            } else if let Some(eq) = extension_eq(&stored, key) {
                eq?
            } else {
                stored.eq_value(key)
                    || ((key_needs_interp_eq(key) || key_needs_interp_eq(&stored))
                        && key_cmp_scope(|| current_interp_eq(&stored, key))?.unwrap_or(false))
            };
            let m = d.borrow();
            if m.stamp() == stamp && m.key_is_at(place, &stored) {
                drop(m);
                return Ok(ReentrantProbe {
                    hash: kh,
                    stored: eq.then_some(stored),
                });
            }
            drop(m);
            // (The table changed meanwhile: the walk starts over, with
            // this answer.)
            memo.push((stored, eq));
        }
    }
    loop {
        // Same-hash candidates, collected under a short borrow with a
        // never-matching predicate (no user code runs inside it).
        let mut cands: Vec<Object> = Vec::new();
        let mut places: Vec<*const DictKey> = Vec::new();
        let stamp = {
            let m = d.borrow();
            let _ = m.find_by_hash(kh, |k| {
                cands.push(k.0.clone());
                places.push(k);
                false
            });
            m.stamp()
        };
        // (The stamp alone misses a table cleared and filled again in a
        // block of the same address; the candidate, which `cands` holds,
        // can't be another object.)
        let in_place = |at: usize| {
            let m = d.borrow();
            m.stamp() == stamp && m.key_is_at(places[at], &cands[at])
        };
        let mut mutated = false;
        let mut found = None;
        for (at, stored) in cands.iter().enumerate() {
            if at > 0 && !in_place(at) {
                memo.extend(cands[..at].iter().map(|c| (c.clone(), false)));
                mutated = true;
                break;
            }
            // Identity and native-value equality never run user code.
            if stored.is_same(key) || stored.eq_value(key) {
                found = Some(stored.clone());
                break;
            }
            if !(key_needs_interp_eq(key) || key_needs_interp_eq(stored)) {
                continue;
            }
            // Memo first: a restarted snapshot walk must not re-run *any*
            // user code (hash or eq) for a candidate it already settled.
            if let Some((_, eq)) = memo.iter().find(|(o, _)| o.is_same(stored)) {
                if *eq {
                    found = Some(stored.clone());
                    break;
                }
                continue;
            }
            // (The table hands over only keys whose stored hash equals the
            // probe's, CPython's `me_hash` check, so no hash is recomputed.)
            // Python `__eq__` (stored first, CPython's argument order) with
            // no borrow held; it may mutate `d` re-entrantly.
            let eq = key_cmp_scope(|| current_interp_eq(stored, key))?.unwrap_or(false);
            if !in_place(at) {
                // Restart against a fresh snapshot, what is settled so far
                // remembered.
                memo.extend(cands[..at].iter().map(|c| (c.clone(), false)));
                memo.push((stored.clone(), eq));
                mutated = true;
                break;
            }
            if eq {
                found = Some(stored.clone());
                break;
            }
        }
        if found.is_some() || !mutated {
            return Ok(ReentrantProbe {
                hash: kh,
                stored: found,
            });
        }
    }
}

/// [`dict_reentrant_probe`], reduced to the stored key (membership tests).
pub(crate) fn dict_reentrant_find(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<Option<Object>, RuntimeError> {
    Ok(dict_reentrant_probe(d, key)?.stored)
}

/// Reentrant-safe `d[key] = value`. Returns the replaced value, if any.
///
/// The mutation itself is performed through the raw-entry API with an
/// identity-only predicate and the pre-computed hash, so no user
/// `__hash__`/`__eq__` ever runs while the table holds its borrow.
pub(crate) fn dict_reentrant_insert(
    d: &RefCell<DictData>,
    key: Object,
    value: Object,
) -> Result<Option<Object>, RuntimeError> {
    let probe = dict_reentrant_probe(d, &key)?;
    Ok(dict_insert_probed(d, key, value, &probe))
}

/// [`dict_reentrant_insert`] of a key whose hash is known: `hash` (a merge's,
/// from the table the key comes from, which CPython doesn't hash again).
pub(crate) fn dict_reentrant_insert_hashed(
    d: &RefCell<DictData>,
    key: Object,
    hash: i64,
    value: Object,
) -> Result<Option<Object>, RuntimeError> {
    let probe = dict_reentrant_probe_hashed(d, &key, hash)?;
    Ok(dict_insert_probed(d, key, value, &probe))
}

/// Store `value` under `key` where `probe` found it.
fn dict_insert_probed(
    d: &RefCell<DictData>,
    key: Object,
    value: Object,
    probe: &ReentrantProbe,
) -> Option<Object> {
    let target = probe.stored.as_ref().unwrap_or(&key);
    let mut m = d.borrow_mut();
    match m.find_by_hash(probe.hash, |k| k.0.is_same(target)) {
        Some(i) => {
            let (_, slot) = m.get_index_mut(i).expect("found above");
            let same = slot.is_same(&value);
            let old = std::mem::replace(slot, value);
            drop(m);
            if !same {
                dict_mutation_event(d);
            }
            Some(old)
        }
        None => {
            m.insert_unique_hashed(probe.hash, DictKey(key), value);
            drop(m);
            dict_watch_bump(d);
            dict_mutation_event(d);
            None
        }
    }
}

/// Reentrant-safe `d[key] = d.get(key, 0) + 1` (a `Counter`'s tally of an
/// instance with a Python `__hash__`): one probe, so one `__hash__` call,
/// as CPython's `_count_elements` hashes a key once. A count that is
/// absent or a machine int below the largest is stored in place; any
/// other is `add`'s answer for it (which may run code), stored at the key
/// found, or under `key` when that key has gone meanwhile.
pub(crate) fn dict_reentrant_tally(
    d: &RefCell<DictData>,
    key: &Object,
    add: &mut dyn FnMut(&Object) -> Result<Object, RuntimeError>,
) -> Result<(), RuntimeError> {
    let probe = dict_reentrant_probe(d, key)?;
    let target = probe.stored.as_ref().unwrap_or(key);
    let old = {
        let mut m = d.borrow_mut();
        match m.find_by_hash(probe.hash, |k| k.0.is_same(target)) {
            Some(i) => match m.get_index_mut(i) {
                Some((_, Object::Int(n))) if *n < i64::MAX => {
                    *n += 1;
                    drop(m);
                    dict_mutation_event(d);
                    return Ok(());
                }
                Some((_, v)) => v.clone(),
                None => return Ok(()),
            },
            None => {
                m.insert_unique_hashed(probe.hash, DictKey(key.clone()), Object::Int(1));
                drop(m);
                dict_watch_bump(d);
                dict_mutation_event(d);
                return Ok(());
            }
        }
    };
    let new = add(&old)?;
    drop(old);
    let mut m = d.borrow_mut();
    match m.find_by_hash(probe.hash, |k| k.0.is_same(target)) {
        Some(i) => {
            let Some((_, slot)) = m.get_index_mut(i) else {
                return Ok(());
            };
            let old = std::mem::replace(slot, new);
            drop(m);
            // (The count replaced dies with no borrow held.)
            drop(old);
        }
        None => {
            m.insert_unique_hashed(probe.hash, DictKey(key.clone()), new);
            drop(m);
            dict_watch_bump(d);
        }
    }
    dict_mutation_event(d);
    Ok(())
}

/// Reentrant-safe `d.setdefault(key, default)`: one probe, one `__hash__`
/// call (`test_setdefault_atomic` counts them). Returns the stored value
/// (existing, or the freshly inserted default).
pub(crate) fn dict_reentrant_setdefault(
    d: &RefCell<DictData>,
    key: Object,
    default: Object,
) -> Result<Object, RuntimeError> {
    let probe = dict_reentrant_probe(d, &key)?;
    let target = probe.stored.as_ref().unwrap_or(&key);
    let mut m = d.borrow_mut();
    match m.find_by_hash(probe.hash, |k| k.0.is_same(target)) {
        Some(i) => Ok(m.get_index(i).expect("found above").1.clone()),
        None => {
            m.insert_unique_hashed(probe.hash, DictKey(key), default.clone());
            drop(m);
            dict_watch_bump(d);
            dict_mutation_event(d);
            Ok(default)
        }
    }
}

/// Reentrant-safe `d[key]` read. Returns the stored value, if any.
pub(crate) fn dict_reentrant_get(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<Option<Object>, RuntimeError> {
    // (An instance key's pure-leaf phase runs inside the probe.)
    let probe = dict_reentrant_probe(d, key)?;
    match probe.stored {
        Some(stored) => {
            let m = d.borrow();
            Ok(m.find_by_hash(probe.hash, |k| k.0.is_same(&stored))
                .and_then(|i| m.get_index(i))
                .map(|(_, v)| v.clone()))
        }
        None => Ok(None),
    }
}

/// [`dict_reentrant_get`] of an instance whose class's Python `__hash__`
/// evaluates as a pure leaf (see `Interpreter::leaf_instance_hash`): the
/// stored value, or (`Some(None)`) none when no stored key is equal. `None`
/// when a stored key with that hash needs a comparison that isn't settled
/// natively, or the hash isn't.
pub(crate) fn leaf_hashed_instance_get(
    d: &RefCell<DictData>,
    key: &Object,
) -> Option<Option<Object>> {
    let (_, i) = leaf_instance_probe(d, key).ok()?;
    let m = d.try_borrow().ok()?;
    Some(i.and_then(|i| m.get_index(i)).map(|(_, v)| v.clone()))
}

/// Where a store keyed by an instance whose class's Python `__hash__`
/// and `__eq__` evaluate as pure leaves lands (see
/// [`leaf_instance_probe`]): the key's hash, and the position of the
/// stored key equal to it, if one is. `None` when the hash or a stored
/// key's comparison is the full path's. Nothing ran meanwhile, so the
/// position holds until the caller's next operation on `d`.
pub(crate) fn leaf_instance_place(
    d: &RefCell<DictData>,
    key: &Object,
) -> Option<(i64, Option<usize>)> {
    leaf_instance_probe(d, key).ok()
}

/// The pure-leaf phase of a probe for an instance key: its hash, as
/// `Interpreter::leaf_instance_hash` evaluates it, and the position of the
/// stored key it matches, found as itself (CPython's probe tries identity
/// first) or, for another instance of its class, by a `__eq__` that
/// evaluates as a pure leaf (`Interpreter::leaf_instance_eq`). `Err` with
/// the hash, when one was found, for a probe a stored key's comparison
/// leaves to the full path.
fn leaf_instance_probe(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<(i64, Option<usize>), Option<i64>> {
    if !matches!(key, Object::Instance(_)) {
        return Err(None);
    }
    // SAFETY: the running thread's interpreter, under the GIL; the
    // evaluations run no Python and take no frame.
    let interp = unsafe { &*crate::vm_singletons::current_interpreter_ptr().ok_or(None)? };
    let hash = interp.leaf_instance_hash(key).ok_or(None)?;
    let probe = LeafProbe::with_hash(key, hash);
    let m = d.try_borrow().map_err(|_| Some(hash))?;
    if let Some(i) = m.get_index_of(&probe) {
        return Ok((hash, Some(i)));
    }
    if probe.miss_is_exact() {
        return Ok((hash, None));
    }
    // (A pure `__eq__` reads, and never writes, what the table holds.)
    let declined = Cell::new(false);
    let i = m.find_by_hash(hash, |k| {
        if declined.get() {
            return false;
        }
        if k.0.is_same(key) {
            return true;
        }
        interp.leaf_instance_eq(&k.0, key).unwrap_or_else(|| {
            declined.set(true);
            false
        })
    });
    if declined.get() {
        return Err(Some(hash));
    }
    Ok((hash, i))
}

/// [`leaf_instance_place`] of a set.
pub(crate) fn leaf_instance_in_set(s: &SetData, key: &Object) -> Option<(i64, Option<usize>)> {
    if !matches!(key, Object::Instance(_)) {
        return None;
    }
    // SAFETY: as in `leaf_instance_probe`.
    let interp = unsafe { &*crate::vm_singletons::current_interpreter_ptr()? };
    let hash = interp.leaf_instance_hash(key)?;
    let probe = LeafProbe::with_hash(key, hash);
    if let Some(i) = s.index_hashed_by(hash, &probe) {
        return Some((hash, Some(i)));
    }
    if probe.miss_is_exact() {
        return Some((hash, None));
    }
    let declined = Cell::new(false);
    let i = s.find_by_hash(hash, |k| {
        !declined.get()
            && (k.0.is_same(key)
                || interp.leaf_instance_eq(&k.0, key).unwrap_or_else(|| {
                    declined.set(true);
                    false
                }))
    });
    (!declined.get()).then_some((hash, i))
}

/// The hash of `key` where finding it runs no code that a caller could
/// notice: a plain value's, that of an object hashed by identity or by a
/// `__hash__` that only reads, or of a tuple of such.
#[must_use]
pub fn quiet_hash(key: &Object) -> Option<i64> {
    if let Some(probe) = LeafProbe::new(key) {
        return Some(crate::dictmap::Probe::probe_hash(&probe));
    }
    match key {
        Object::Instance(_) => {
            // SAFETY: as in `leaf_instance_probe`.
            let interp = unsafe { &*crate::vm_singletons::current_interpreter_ptr()? };
            interp.leaf_instance_hash(key)
        }
        // (A union of plain classes, `int | None`.)
        Object::SimpleNamespace(_) => crate::plain_class_union_hash(key),
        Object::FrozenSet(_) => py_hash_value(key),
        Object::Tuple(items) => {
            if let Some(hash) = items.cached_hash() {
                return Some(hash);
            }
            let mut hash = TupleHasher::new();
            for item in items.iter() {
                // (Not a tuple's in a tuple, which may go deep.)
                if matches!(item, Object::Tuple(_)) {
                    hash.push(LeafProbe::new(item).map(|p| p.hash)?);
                } else {
                    hash.push(quiet_hash(item)?);
                }
            }
            let hash = hash.finish(items.len());
            items.store_hash(hash);
            Some(hash)
        }
        _ => None,
    }
}

/// The position of `key` in `d`, honouring keys whose `__hash__`/`__eq__`
/// run Python (the borrow-free probe, then an identity match on the stored
/// key).
pub(crate) fn dict_index_of(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<Option<usize>, RuntimeError> {
    let probe = dict_reentrant_probe(d, key)?;
    match probe.stored {
        Some(stored) => Ok(d
            .borrow()
            .find_by_hash(probe.hash, |k| k.0.is_same(&stored))),
        None => Ok(None),
    }
}

/// Reentrant-safe `del d[key]` / `d.pop(key)`. Returns the evicted entry.
pub(crate) fn dict_reentrant_remove(
    d: &RefCell<DictData>,
    key: &Object,
) -> Result<Option<(Object, Object)>, RuntimeError> {
    let probe = dict_reentrant_probe(d, key)?;
    match probe.stored {
        Some(stored) => {
            let mut m = d.borrow_mut();
            match m.find_by_hash(probe.hash, |k| k.0.is_same(&stored)) {
                Some(i) => {
                    let (k, v) = m.lazy_remove_index(i).expect("found above");
                    drop(m);
                    dict_watch_bump(d);
                    dict_mutation_event(d);
                    Ok(Some((k.0, v)))
                }
                None => Ok(None),
            }
        }
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Dict structural-version watches (mutation-during-iteration detection).
//
// CPython's compact dict detects `del d[k]; d[k] = v` during iteration —
// same `ma_used`, so the size trip-wire stays silent — because the delete
// leaves a tombstone and the reinsert *appends*: the iterator then finds an
// entry beyond the `di->len` elements it expected and raises `RuntimeError:
// dictionary keys changed during iteration`. Our table keeps positions
// dense (a removal moves the later keys' positions down, whether or not it
// leaves a tombstone in the entry list), so an iterator's position carries
// no trace of the churn. Instead, dict iterators register a *watch* on their
// source dict; the centralized structural mutators (`dict_insert` on a new
// key, `dict_remove`, `clear`, `popitem`) bump the watched dict's version,
// and the iterator's checked `__next__` raises on a version change.
//
// The registry is keyed by the dict's heap address and only ever holds
// dicts with a live watcher (the watcher holds the dict's `Rc`, so the
// address cannot be recycled while the entry exists). `DICT_WATCH_COUNT`
// gates the mutator-side lookup: with no active iterator it's a single
// thread-local read, keeping `d[k] = v` hot paths unaffected.
// ---------------------------------------------------------------------------

/// The live dict watches of a thread (see the section notes): a few in a
/// vector scanned in place (one or two dict loops running at a time is
/// the rule, and each registration through a hash map cost about a
/// hundred instructions), the rest in a map beside it.
#[derive(Default)]
struct DictWatches {
    /// dict address, shared structural version, live watcher count.
    small: Vec<(usize, Rc<Cell<u64>>, usize)>,
    big: std::collections::HashMap<usize, (Rc<Cell<u64>>, usize), crate::fasthash::FxBuildHasher>,
    /// The version cell of the entry last dropped, for the next fresh
    /// watch to reuse once its last watcher has let go of it (a loop over
    /// a small dict otherwise allocates and frees one a run).
    spare: Option<Rc<Cell<u64>>>,
}

/// How many watched dicts the scanned vector holds before the map takes
/// the rest.
const SMALL_WATCHES: usize = 8;

impl DictWatches {
    /// Count one more watcher of `ptr`, its version shared (a fresh one,
    /// `fresh`'s, when the dict had none).
    fn enter(&mut self, ptr: usize, fresh: impl FnOnce() -> Rc<Cell<u64>>) -> Rc<Cell<u64>> {
        if let Some(e) = self.small.iter_mut().find(|e| e.0 == ptr) {
            e.2 += 1;
            return e.1.clone();
        }
        if let Some(e) = self.big.get_mut(&ptr) {
            e.1 += 1;
            return e.0.clone();
        }
        let version = fresh();
        if self.small.len() < SMALL_WATCHES {
            self.small.push((ptr, version.clone(), 1));
        } else {
            self.big.insert(ptr, (version.clone(), 1));
        }
        version
    }

    /// Count one watcher of `ptr` fewer, dropping the entry at none.
    fn leave(&mut self, ptr: usize) {
        if let Some(i) = self.small.iter().position(|e| e.0 == ptr) {
            let e = &mut self.small[i];
            e.2 = e.2.saturating_sub(1);
            if e.2 == 0 {
                self.spare = Some(self.small.swap_remove(i).1);
            }
            return;
        }
        if let Some(e) = self.big.get_mut(&ptr) {
            e.1 = e.1.saturating_sub(1);
            if e.1 == 0 {
                self.spare = self.big.remove(&ptr).map(|e| e.0);
            }
        }
    }

    fn version(&self, ptr: usize) -> Option<&Rc<Cell<u64>>> {
        match self.small.iter().find(|e| e.0 == ptr) {
            Some(e) => Some(&e.1),
            None if self.big.is_empty() => None,
            None => self.big.get(&ptr).map(|e| &e.0),
        }
    }

    fn len(&self) -> usize {
        self.small.len() + self.big.len()
    }
}

/// What a dict's, dict view's or set's forward iterator has left, as the
/// table's own entries (see [`PyIterator::table_view`]).
#[derive(Clone, Copy)]
pub(crate) enum TableView<'a> {
    Keys(&'a [crate::dictmap::Bucket<Object>]),
    Values(&'a [crate::dictmap::Bucket<Object>]),
    Items(&'a [crate::dictmap::Bucket<Object>]),
    Set(&'a [crate::dictmap::Bucket<()>]),
}

impl TableView<'_> {
    /// The item `i` steps ahead (within what is left), as the iterator
    /// would yield it.
    #[inline(always)]
    pub(crate) fn get(&self, i: usize) -> Object {
        match self {
            TableView::Keys(e) => crate::clone_hot(&e[i].key.0),
            TableView::Values(e) => crate::clone_hot(&e[i].value),
            TableView::Items(e) => Object::new_tuple_array([
                crate::clone_hot(&e[i].key.0),
                crate::clone_hot(&e[i].value),
            ]),
            TableView::Set(e) => crate::clone_hot(&e[i].key.0),
        }
    }
}

thread_local! {
    static DICT_WATCHES: crate::gil::ReleaseUnderGil<std::cell::RefCell<DictWatches>> =
        crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new(DictWatches::default()));
    /// Number of entries in `DICT_WATCHES` (fast gate for mutators).
    static DICT_WATCH_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A live subscription to one dict's structural version. Created by a dict
/// iterator's first user-visible `__next__`; dropped with the iterator.
#[derive(Debug)]
pub struct DictWatch {
    ptr: usize,
    version: Rc<Cell<u64>>,
    start: u64,
}

impl DictWatch {
    pub(crate) fn new(d: &Rc<RefCell<DictData>>) -> DictWatch {
        let ptr = std::ptr::from_ref::<RefCell<DictData>>(&**d) as usize;
        let version = DICT_WATCHES.with(|w| {
            let mut w = w.borrow_mut();
            // (The spare cell, when its last watcher is gone: no other
            // watch reads it.)
            let mut spare = w.spare.take();
            let v = w.enter(ptr, || match spare.take() {
                Some(v) if Rc::strong_count(&v) == 1 => {
                    v.set(0);
                    v
                }
                _ => Rc::new(Cell::new(0)),
            });
            if spare.is_some() {
                w.spare = spare;
            }
            DICT_WATCH_COUNT.with(|c| c.set(w.len()));
            v
        });
        let start = version.get();
        DictWatch {
            ptr,
            version,
            start,
        }
    }

    /// True when the watched dict changed structurally (a key added or
    /// removed) since this watch was created.
    pub(crate) fn changed(&self) -> bool {
        self.version.get() != self.start
    }
}

impl Clone for DictWatch {
    fn clone(&self) -> DictWatch {
        // Re-register so the entry's watcher count matches the number of
        // live handles (a cloned iterator — `__reduce__`, copy — must keep
        // the watch alive after the original drops).
        DICT_WATCHES.with(|w| {
            let mut w = w.borrow_mut();
            w.enter(self.ptr, || self.version.clone());
            DICT_WATCH_COUNT.with(|c| c.set(w.len()));
        });
        DictWatch {
            ptr: self.ptr,
            version: self.version.clone(),
            start: self.start,
        }
    }
}

impl Drop for DictWatch {
    fn drop(&mut self) {
        DICT_WATCHES.with(|w| {
            let mut w = w.borrow_mut();
            w.leave(self.ptr);
            DICT_WATCH_COUNT.with(|c| c.set(w.len()));
        });
    }
}

/// Record a structural change (key added/removed) to `d`. O(1) no-op unless
/// some iterator is watching a dict on this thread.
pub(crate) fn dict_watch_bump(d: &RefCell<DictData>) {
    if DICT_WATCH_COUNT.with(std::cell::Cell::get) == 0 {
        return;
    }
    let ptr = std::ptr::from_ref::<RefCell<DictData>>(d) as usize;
    DICT_WATCHES.with(|w| {
        if let Some(version) = w.borrow().version(ptr) {
            version.set(version.get() + 1);
        }
    });
}

// ---------------------------------------------------------------------------
// PEP 509 dict version tags (RFC 0060).
//
// CPython stamps every dict with `ma_version_tag`, drawn from one global
// monotonically increasing counter: fresh dicts get a unique tag and every
// *effective* mutation (key added/removed, or a value replaced by a
// different object — identity, not equality) draws a new one.
// `_testcapi.dict_get_version` exposes it and `test_dict_version` asserts
// the full semantics.
//
// WeavePy's `DictData` has no room for a per-dict PEP 509 field, so
// versions live in a side registry keyed by the dict's heap
// address and assigned lazily: the first `dict_version_get` on a dict
// registers it with a fresh tag; the centralized mutators
// (`dict_insert`/`dict_remove`/`clear`/`popitem`/`setdefault` and the
// reentrant variants) then advance registered dicts through
// [`dict_version_bump`]. Unregistered dicts skip all bookkeeping — an
// unobserved dict's next `dict_version_get` draws a fresh (hence changed
// and unique) tag anyway, which is indistinguishable from eager stamping.
//
// The registry stores a `Weak` per entry: the weak count keeps the
// allocation's address from being recycled while the entry exists, so a
// present key always denotes the same dict. `PEP509_ACTIVE` gates the
// mutator-side hook to a single relaxed load until the first
// `dict_get_version` call (only test code ever calls it).
// ---------------------------------------------------------------------------

static PEP509_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The global version source. Starts at 1 so no dict ever reports tag 0
/// (CPython reserves 0 for "never assigned").
static PEP509_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
#[allow(clippy::type_complexity)]
static PEP509_VERSIONS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<usize, (Weak<RefCell<DictData>>, u64)>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

fn pep509_next() -> u64 {
    PEP509_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// `_testcapi.dict_get_version(d)` — the dict's current PEP 509 tag,
/// registering the dict for mutation tracking on first sight.
pub fn dict_version_get(d: &Rc<RefCell<DictData>>) -> u64 {
    PEP509_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
    let ptr = Rc::as_ptr(d) as usize;
    let mut reg = PEP509_VERSIONS.lock();
    if let Some((_, v)) = reg.get(&ptr) {
        return *v;
    }
    // Bound the registry: entries whose dict died keep their address
    // reserved (via the Weak) but serve no further purpose.
    if reg.len() >= 4096 {
        reg.retain(|_, (w, _)| w.strong_count() > 0);
    }
    let v = pep509_next();
    reg.insert(ptr, (Rc::downgrade(d), v));
    v
}

/// Advance a registered dict's PEP 509 tag after an effective mutation.
/// One relaxed load when no `dict_get_version` call has ever happened.
#[inline]
pub(crate) fn dict_version_bump(d: &RefCell<DictData>) {
    if !PEP509_ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let ptr = std::ptr::from_ref::<RefCell<DictData>>(d) as usize;
    let mut reg = PEP509_VERSIONS.lock();
    if let Some(entry) = reg.get_mut(&ptr) {
        entry.1 = pep509_next();
    }
}

/// The shared post-mutation hook for the centralized dict mutators: feeds
/// both the PEP 509 registry and the `builtin_dict` rare-event counter.
/// Call only for *effective* changes (a key added or removed, or a value
/// replaced by a non-identical object).
#[inline]
pub(crate) fn dict_mutation_event(d: &RefCell<DictData>) {
    crate::rare_events::note_dict_mutation(d);
    dict_version_bump(d);
}

impl Hash for DictKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Bucket every key by its single canonical Python hash value, so any
        // two keys Python deems equal-and-hashable collide here regardless of
        // their Rust representation: equal numeric types (`1 == 1.0 == True`),
        // an `int`/`str`/… subclass and its wrapped value, and — crucially —
        // a custom `__hash__` that returns a built-in value (e.g.
        // `hash('halibut')`) and the string itself. `DictKey::eq` then decides
        // actual equality within the bucket. Identity-hashable objects
        // (functions, types, plain instances, …) fold in their allocation
        // identity; truly unhashable keys share a constant bucket and the
        // runtime raises lazily when used.
        dict_key_hash(&self.0).hash(state);
    }
}

/// The Python hash a dict or set stores for key `k`: its `hash()`, or its
/// identity hash for an unhashable key (the runtime raises before such a
/// key is stored).
#[inline]
pub(crate) fn dict_key_hash(k: &Object) -> i64 {
    match k {
        // (The commonest keys, without the general dispatch.)
        Object::Str(s) => SharedStr::hash_cached(s),
        Object::Int(i) => py_hash_long_i64(*i),
        other => py_hash_value(other).unwrap_or_else(|| identity_hash(other)),
    }
}

/// Backing store of every Python dict / instance `__dict__` / class dict.
///
/// Keyed by the *Python* hash ([`DictKey`]'s `Hash` feeds the canonical
/// `py_hash_value` into the table hasher), so the table hasher itself only
/// ever sees one pre-mixed 64-bit word — [`crate::fasthash::FxBuildHasher`]
/// (one multiply) instead of SipHash, which profiled as a top-ten CPU
/// consumer under pandas. Not attacker-relevant: collision resistance
/// comes from the Python-level hash, exactly as in CPython's own tables.
pub type DictMap = crate::dictmap::DictMap;

/// The global source of [`DictData::mutation_stamp`] values: one
/// monotonically increasing counter for every dict in the process, so a
/// stamp names one state of one dict and is never reused, even by a dict
/// replaced in place.
static DICT_STAMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Advanced by every global rebinding that replaces a value in place
/// without stamping the dict (see `STORE_GLOBAL`): caches that burn in a
/// global's *value* rather than its position watch it alongside the stamps.
static GLOBAL_VALUE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The current [`GLOBAL_VALUE_EPOCH`].
#[inline]
pub fn global_value_epoch() -> u64 {
    GLOBAL_VALUE_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

/// Where [`GLOBAL_VALUE_EPOCH`] lives (native code reads it in line).
pub(crate) fn global_value_epoch_ptr() -> *const u64 {
    GLOBAL_VALUE_EPOCH.as_ptr()
}

/// Advance [`GLOBAL_VALUE_EPOCH`].
#[inline]
pub fn bump_global_value_epoch() {
    GLOBAL_VALUE_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
fn next_dict_stamp() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    // Dict mutation is serialized by the GIL, so a plain load and store
    // hands out unique stamps without a locked read-modify-write (drawn on
    // every mutable dict access). Free-threaded mode needs the real one,
    // and so does the debug unit-test binary, whose tests run separate
    // interpreters on concurrent threads with no GIL between them.
    if cfg!(debug_assertions) || crate::gil::free_threading_enabled() {
        return DICT_STAMP.fetch_add(1, Relaxed);
    }
    let v = DICT_STAMP.load(Relaxed);
    DICT_STAMP.store(v + 1, Relaxed);
    v
}

/// A [`DictMap`] with a mutation stamp: every mutable access (any
/// `DerefMut`) draws a fresh process-unique stamp, so an inline cache can
/// guard "this dict is exactly as I last saw it" with one integer compare
/// instead of re-probing the table. The stamp is conservative — it also
/// advances on mutable accesses that change nothing — and it is not the
/// PEP 509 version tag (which counts effective changes only; see
/// [`dict_version_get`]).
pub struct DictData {
    map: DictMap,
    stamp: u64,
    /// Deferred cycle-collector tracking (see
    /// [`crate::gc_trace::track_deferred_owner`]): the address of the
    /// `PyInstance` whose `__dict__` this is while that instance is not
    /// yet tracked, else 0. Any mutation that could store a non-atomic
    /// value (every `DerefMut`) tracks the owner first; the owner clears
    /// it when it is tracked by other means or dies.
    deferred_owner: std::sync::atomic::AtomicUsize,
    /// A one-bit-per-hash-class summary of the `str` keys (see
    /// [`Self::may_hold_str_hash`]); `0` until built, and reset by every
    /// access that stamps.
    key_filter: std::sync::atomic::AtomicU64,
}

impl Drop for DictData {
    fn drop(&mut self) {
        self.map.clear_entries_inline();
    }
}

impl Clone for DictData {
    fn clone(&self) -> Self {
        Self {
            map: self.map.clone(),
            stamp: self.stamp,
            deferred_owner: std::sync::atomic::AtomicUsize::new(0),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl DictData {
    /// Room for `additional` more entries without growing.
    pub(crate) fn reserve(&mut self, additional: usize) {
        self.map.reserve(additional);
    }

    #[inline]
    pub fn with_capacity_and_hasher(n: usize, h: crate::fasthash::FxBuildHasher) -> Self {
        Self {
            map: DictMap::with_capacity_and_hasher(n, h),
            stamp: next_dict_stamp(),
            deferred_owner: std::sync::atomic::AtomicUsize::new(0),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// An empty instance `__dict__` guarding the deferred tracking of the
    /// instance at `owner`.
    pub(crate) fn deferred_for(owner: usize) -> Self {
        Self {
            map: DictMap::default(),
            stamp: next_dict_stamp(),
            deferred_owner: std::sync::atomic::AtomicUsize::new(owner),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// [`Self::deferred_for`] with room for `n` keys.
    pub(crate) fn deferred_for_capacity(owner: usize, n: usize) -> Self {
        if n == 0 {
            return Self::deferred_for(owner);
        }
        Self {
            map: DictMap::with_capacity_and_hasher(n, crate::fasthash::FxBuildHasher),
            stamp: next_dict_stamp(),
            deferred_owner: std::sync::atomic::AtomicUsize::new(owner),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// An instance `__dict__` holding `map`, guarding the deferred
    /// tracking of the instance at `owner` (`0`: none).
    pub(crate) fn from_map_for(owner: usize, map: DictMap) -> Self {
        Self {
            map,
            stamp: next_dict_stamp(),
            deferred_owner: std::sync::atomic::AtomicUsize::new(owner),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Re-arm the owner record on a recycled (empty) instance dict.
    #[inline]
    pub(crate) fn reset_deferred_owner(&mut self, owner: usize) {
        *self.deferred_owner.get_mut() = owner;
    }

    /// Whether this dict still guards a deferred-tracking owner.
    #[inline]
    pub(crate) fn has_deferred_owner(&self) -> bool {
        self.deferred_owner
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
    }

    /// Take the deferred owner (0 when none). The caller tracks it.
    #[inline]
    pub(crate) fn take_deferred_owner(&self) -> usize {
        if !self.has_deferred_owner() {
            return 0;
        }
        self.deferred_owner
            .swap(0, std::sync::atomic::Ordering::AcqRel)
    }

    /// Mutable access for a store whose value is atomic (cannot take part
    /// in a reference cycle): stamps the dict but leaves a deferred owner
    /// untracked.
    #[inline]
    pub fn map_mut_atomic_store(&mut self) -> &mut DictMap {
        self.stamp = next_dict_stamp();
        *self.key_filter.get_mut() = 0;
        &mut self.map
    }

    #[cold]
    #[inline(never)]
    fn track_deferred_owner(&mut self) {
        let owner = std::mem::replace(self.deferred_owner.get_mut(), 0);
        crate::gc_trace::track_deferred_owner(owner);
    }

    /// Where the stamp sits in a dict (native code reads it in line).
    pub(crate) const STAMP_OFFSET: usize = std::mem::offset_of!(DictData, stamp);

    /// [`Self::mutation_stamp`] of a dict that other threads may be changing.
    ///
    /// # Safety
    ///
    /// `this` is a live dict's.
    #[inline(always)]
    pub(crate) unsafe fn stamp_shared(this: *const Self) -> u64 {
        // SAFETY: the caller's; one aligned word, read as an atomic.
        unsafe {
            std::sync::atomic::AtomicU64::from_ptr((&raw const (*this).stamp).cast_mut())
                .load(std::sync::atomic::Ordering::Acquire)
        }
    }

    /// The stamp of the dict's current state (see the type docs).
    #[inline]
    pub fn mutation_stamp(&self) -> u64 {
        self.stamp
    }

    /// Whether a `str` key with Python hash `hash` may be present: `false`
    /// proves it absent. The summary is built once per key layout (value
    /// stores in place leave it standing, so an instance dict's summary
    /// survives its attribute updates). Bit 63 marks a built summary, so
    /// the hash class it shares always answers "maybe"; a non-`str` key
    /// makes every hash possible.
    #[inline]
    pub fn may_hold_str_hash(&self, hash: i64) -> bool {
        let mut bits = self.key_filter.load(std::sync::atomic::Ordering::Relaxed);
        if bits == 0 {
            bits = self.build_key_filter();
        }
        bits & (1u64 << (hash as u64 & 63)) != 0
    }

    #[cold]
    #[inline(never)]
    fn build_key_filter(&self) -> u64 {
        let mut bits = 1u64 << 63;
        for k in self.map.keys() {
            match &k.0 {
                Object::Str(s) => bits |= 1u64 << (SharedStr::hash_cached(s) as u64 & 63),
                _ => {
                    bits = u64::MAX;
                    break;
                }
            }
        }
        self.key_filter
            .store(bits, std::sync::atomic::Ordering::Relaxed);
        bits
    }

    /// Mutable access for replacing an existing key's value in place: the
    /// keys do not move, and only key layout is what the stamp's readers
    /// (the global/builtin load caches) watch, so it stays put. A
    /// deferred-tracking owner still starts tracking, as for any heap
    /// value stored into it. (Without the GIL it does draw a stamp: threads
    /// then remember values by it. See `free_loop`.)
    #[inline]
    pub fn map_mut_value_store(&mut self) -> &mut DictMap {
        if crate::gil::free_threading_enabled() {
            self.stamp = next_dict_stamp();
        }
        if *self.deferred_owner.get_mut() != 0 {
            self.track_deferred_owner();
        }
        &mut self.map
    }

    /// Mutable access that does *not* advance the stamp: for callers that
    /// change a value in place without adding or removing a key and whose
    /// caches are keyed on keys alone (but see
    /// [`Self::map_mut_value_store`]). Use with care.
    #[inline]
    pub fn map_mut_unstamped(&mut self) -> &mut DictMap {
        if crate::gil::free_threading_enabled() {
            self.stamp = next_dict_stamp();
        }
        &mut self.map
    }
}

impl Default for DictData {
    #[inline]
    fn default() -> Self {
        Self {
            map: DictMap::default(),
            stamp: next_dict_stamp(),
            deferred_owner: std::sync::atomic::AtomicUsize::new(0),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl std::ops::Deref for DictData {
    type Target = DictMap;

    #[inline]
    fn deref(&self) -> &DictMap {
        &self.map
    }
}

impl std::ops::DerefMut for DictData {
    #[inline]
    fn deref_mut(&mut self) -> &mut DictMap {
        if *self.deferred_owner.get_mut() != 0 {
            self.track_deferred_owner();
        }
        self.stamp = next_dict_stamp();
        *self.key_filter.get_mut() = 0;
        &mut self.map
    }
}

impl fmt::Debug for DictData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.map.fmt(f)
    }
}

impl From<DictMap> for DictData {
    fn from(map: DictMap) -> Self {
        Self {
            map,
            stamp: next_dict_stamp(),
            deferred_owner: std::sync::atomic::AtomicUsize::new(0),
            key_filter: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

impl FromIterator<(DictKey, Object)> for DictData {
    fn from_iter<I: IntoIterator<Item = (DictKey, Object)>>(iter: I) -> Self {
        Self::from(DictMap::from_iter(iter))
    }
}

impl Extend<(DictKey, Object)> for DictData {
    fn extend<I: IntoIterator<Item = (DictKey, Object)>>(&mut self, iter: I) {
        (**self).extend(iter);
    }
}

impl IntoIterator for DictData {
    type Item = (DictKey, Object);
    type IntoIter = crate::dictmap::IntoIter;

    fn into_iter(mut self) -> Self::IntoIter {
        std::mem::take(&mut self.map).into_iter()
    }
}

impl<'a> IntoIterator for &'a DictData {
    type Item = (&'a DictKey, &'a Object);
    type IntoIter = crate::dictmap::Iter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

impl<'a> IntoIterator for &'a mut DictData {
    type Item = (&'a DictKey, &'a mut Object);
    type IntoIter = crate::dictmap::IterMut<'a>;

    fn into_iter(self) -> Self::IntoIter {
        (**self).iter_mut()
    }
}

#[derive(Clone)]
pub struct PyFunction {
    pub name: weavepy_compiler::Name,
    /// The code object executed on call. Interior-mutable because
    /// `f.__code__ = other.__code__` rebinds it at runtime (CPython's
    /// `func_set_code`); every call reads the *current* value.
    pub code: RefCell<Rc<CodeObject>>,
    /// Module-level globals shared with the defining module.
    pub globals: Rc<RefCell<DictData>>,
    /// CPython `func_builtins`: the builtins mapping this function's
    /// frames resolve names against. Resolved from
    /// `globals['__builtins__']` once, at function creation, and never
    /// re-read — rebinding `globals()['__builtins__']` between calls
    /// must not change resolution (test_dynamic's
    /// `test_cannot_replace_builtins_dict_between_calls`).
    pub builtins: Rc<RefCell<DictData>>,
    pub defaults: crate::compact_vec::CompactVec<Object>,
    pub kw_defaults: crate::compact_vec::CompactVec<(String, Object)>,
    /// Closure cells matching `code.freevars` in order.
    pub closure: Closure,
    /// `__dict__` for arbitrary attribute assignment on the
    /// function — e.g. `@functools.wraps`, `@abstractmethod`'s
    /// `__isabstractmethod__`, or any decorator that stashes
    /// per-callable metadata. The outer `RefCell` exists because
    /// CPython's `func_set_dict` *aliases* the assigned dict
    /// (`f.__dict__ = d; f.__dict__ is d` — test_funcattrs), so the
    /// whole payload must be swappable, not just its contents.
    /// Allocated on first use: most functions never get a `__dict__`.
    pub attrs: RefCell<Option<Rc<RefCell<DictData>>>>,
    /// CPython function *getset/member slots* (`__name__`,
    /// `__qualname__`, `__doc__`, `__module__`, `__annotations__`,
    /// `__type_params__`, …). These live outside `__dict__`: they're
    /// data descriptors on the `function` type, so `f.__name__ = x`
    /// must never appear in `f.__dict__` (functools.update_wrapper
    /// copies `__dict__` and asserts the wrapper's annotations are
    /// untouched by the wrapped function's slots). Read through
    /// [`Self::slots`], which first copies in [`Self::slot_seed`]. Boxed
    /// on first use: most functions never have their slots read, and an
    /// inline table made every function 80 bytes larger.
    pub slots_raw: crate::sync::OnceBox<RefCell<DictData>>,
    /// The slots a new function starts with, built on first access to
    /// [`Self::slots`] (most functions never read theirs): `__module__`
    /// from the defining globals' `__name__`, kept here, and `__name__`
    /// and `__qualname__` from the code's interned names, which every
    /// function one `def` makes shares, as CPython's do.
    pub slot_seed: RefCell<Option<LazySlots>>,
    /// Set (never cleared) once `__defaults__` or `__kwdefaults__` has
    /// been stored into [`Self::slots`], so the call paths can skip the
    /// slot-store probe for the overwhelmingly common function that never
    /// had them overridden.
    pub defaults_override: OverrideFlag,
    /// The [`Self::slots`] state (its mutation stamp, `0` for none) in
    /// which `__name__` and `__qualname__` were last found to be the
    /// current code's own interned names (see [`Self::code_names_kept`]).
    /// Cleared when `__code__` is rebound.
    pub names_kept: crate::sync::Cell<u64>,
    /// Whether the compiled keyword-only defaults line up with the current
    /// code's keyword-only parameters (see
    /// `Interpreter::kwonly_aligned`): 1 aligned, 2 not, 0 not yet asked
    /// (and again whenever the code is replaced). A byte, in the padding
    /// beside [`Self::defaults_override`].
    pub kwonly_memo: crate::sync::Cell<u8>,
    /// Where the cycle collector holds the function (see
    /// [`crate::gc_trace::GcSlot`]).
    pub gc_slot: crate::gc_trace::GcSlot,
}

// With the reference counts, the 192-byte allocation class (a program holds
// thousands of functions).
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PyFunction>() <= 176);

/// A function's getset slots before their first read (see
/// [`PyFunction::slot_seed`]): the defining globals' `__name__`, if set.
#[derive(Debug, Clone)]
pub enum LazySlots {
    /// `__module__` alone.
    Plain(Option<Object>),
    Annotated(Box<AnnotatedSeed>),
}

/// The seed of a function with annotations, or of the `__annotate__`
/// function that computes them: a program that imports typed packages makes
/// thousands of both, and reads few.
#[derive(Debug, Clone)]
pub struct AnnotatedSeed {
    pub module: Option<Object>,
    /// The function's `__annotate__`.
    pub annotate: Option<Object>,
    /// For an `__annotate__` function, its owner's qualified name, which
    /// its own starts with (its code keeps the one its scope gives).
    pub owner: Option<weavepy_compiler::Name>,
}

impl LazySlots {
    fn into_parts(self) -> AnnotatedSeed {
        match self {
            LazySlots::Plain(module) => AnnotatedSeed {
                module,
                annotate: None,
                owner: None,
            },
            LazySlots::Annotated(seed) => *seed,
        }
    }

    /// Have `change` note something for a function to start with.
    pub fn note(&mut self, change: impl FnOnce(&mut AnnotatedSeed)) {
        let mut seed = std::mem::replace(self, LazySlots::Plain(None)).into_parts();
        change(&mut seed);
        *self = LazySlots::Annotated(Box::new(seed));
    }

    /// The function's `__annotate__`, if it waits here.
    pub fn annotate(&self) -> Option<&Object> {
        match self {
            LazySlots::Plain(_) => None,
            LazySlots::Annotated(seed) => seed.annotate.as_ref(),
        }
    }
}

/// A function's closure: the tuple of cells it was made with, as CPython's
/// `func_closure` is, or `None`.
#[derive(Debug, Clone)]
pub struct Closure(Object);

impl Closure {
    /// The closure as `__closure__` gives it: the tuple, or `None`.
    pub fn object(&self) -> &Object {
        &self.0
    }

    /// The closure as the cells of a frame whose code has `n` free
    /// variables, if it is `n` cells.
    #[inline]
    pub(crate) fn cells(&self, n: usize) -> Option<&Cells> {
        match &self.0 {
            Object::Tuple(cells) if cells.len() == n => Cells::of(cells),
            Object::Tuple(_) => None,
            _ => (n == 0).then(Cells::none),
        }
    }
}

impl Default for Closure {
    fn default() -> Self {
        Self(Object::None)
    }
}

impl std::ops::Deref for Closure {
    type Target = [Object];

    #[inline]
    fn deref(&self) -> &[Object] {
        match &self.0 {
            Object::Tuple(cells) => cells,
            _ => &[],
        }
    }
}

impl From<SharedTuple> for Closure {
    #[inline]
    fn from(cells: SharedTuple) -> Self {
        if cells.is_empty() {
            Self::default()
        } else {
            Self(Object::Tuple(cells))
        }
    }
}

impl From<Vec<Object>> for Closure {
    fn from(cells: Vec<Object>) -> Self {
        TupleStorage::from_vec(cells).into()
    }
}

/// A dying PyFunction clears the weak references watching it.
impl Drop for PyFunction {
    fn drop(&mut self) {
        crate::gc_trace::forget_dying_function(self);
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
        // The closure goes the last cell first, as CPython's tuple does.
        if !self.closure.is_empty() {
            if let Object::Tuple(cells) = &mut self.closure.0 {
                if let Some(cells) = crate::shared_value::ThinArc::get_mut(cells) {
                    for cell in cells.iter_mut().rev() {
                        drop(std::mem::replace(cell, Object::None));
                    }
                }
            }
            drop(std::mem::take(&mut self.closure));
        }
    }
}

/// A clonable set-once flag (see [`PyFunction::defaults_override`]).
#[derive(Debug, Default)]
pub struct OverrideFlag(std::sync::atomic::AtomicBool);

impl OverrideFlag {
    pub const fn new(v: bool) -> Self {
        Self(std::sync::atomic::AtomicBool::new(v))
    }
}

impl Clone for OverrideFlag {
    fn clone(&self) -> Self {
        Self::new(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }
}

impl PyFunction {
    /// Whether `__defaults__`/`__kwdefaults__` may have been overridden
    /// (see [`Self::defaults_override`]).
    #[inline]
    pub fn defaults_maybe_overridden(&self) -> bool {
        self.defaults_override
            .0
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A function of the shape of one that ran `code` and is gone (a closure
    /// made anew for each use), for a compile to plan its call by: `missing`
    /// defaults, a cell for each free variable, with nothing in any of them,
    /// and namespaces of its own. It's never called.
    #[cfg(feature = "jit")]
    pub(crate) fn stand_in(code: Rc<CodeObject>, missing: usize) -> Rc<Self> {
        let cell = || Object::Cell(Rc::new(RefCell::new(Object::Unbound)));
        let closure: Vec<Object> = code.freevars.iter().map(|_| cell()).collect();
        Rc::new(Self {
            name: code.name.clone(),
            code: RefCell::new(code),
            globals: Rc::default(),
            builtins: Rc::default(),
            defaults: vec![Object::None; missing].into(),
            kw_defaults: Vec::new().into(),
            closure: closure.into(),
            attrs: RefCell::new(None),
            slots_raw: crate::sync::OnceBox::new(),
            slot_seed: RefCell::new(None),
            gc_slot: crate::gc_trace::GcSlot::new(),
            defaults_override: OverrideFlag::new(false),
            names_kept: Cell::new(0),
            kwonly_memo: Cell::new(0),
        })
    }

    /// The frame `cells` for a lean activation of this function, by
    /// reference (the closure's tuple, which lives as long as the function,
    /// or the shared empty one): `None` when the code defines cell variables
    /// of its own (fresh cells per call), or the closure isn't a cell for
    /// each free variable.
    #[inline]
    pub fn lean_cells_ref(&self, code: &CodeObject) -> Option<&Cells> {
        if !code.cellvars.is_empty() {
            return None;
        }
        self.closure.cells(code.freevars.len())
    }
}

/// Attribute names backed by function slots rather than `__dict__`.
/// `__code__` is *not* here: it rebinds `PyFunction::code` directly so
/// calls observe the swap (see the function setattr path).
pub fn is_function_slot(name: &str) -> bool {
    matches!(
        name,
        "__name__"
            | "__qualname__"
            | "__doc__"
            | "__module__"
            | "__annotations__"
            | "__annotate__"
            | "__type_params__"
            | "__defaults__"
            | "__kwdefaults__"
    )
}

/// `GET_ITER` of a list, a tuple, a dict, or a set at `at`, whose iterator
/// takes its place and its reference: no count changes, and nothing is
/// released. `false` for anything else, untouched.
///
/// # Safety
///
/// `at` is an initialized operand that nothing else borrows.
#[inline(never)]
pub(crate) unsafe fn iterate_in_place(at: *mut Object) -> bool {
    // SAFETY: the caller's contract; each value read out is written back in
    // its iterator, and no code runs in between.
    unsafe {
        let len = match &*at {
            Object::List(_) | Object::Tuple(_) => 0,
            Object::Dict(d) => match d.peek() {
                Some(d) => d.len(),
                None => return false,
            },
            Object::Set(s) => match s.peek() {
                Some(s) => s.len(),
                None => return false,
            },
            _ => return false,
        };
        let it = match at.read() {
            Object::List(items) => PyIterator::List {
                items,
                index: 0,
                owner: None,
            },
            Object::Tuple(items) => PyIterator::Tuple { items, index: 0 },
            Object::Dict(d) => PyIterator::DictKeys {
                kind: DictViewKind::Keys,
                index: 0,
                dict: Some(d),
                len,
                watch: None,
                reverse: false,
                owner: None,
                odict: None,
            },
            Object::Set(set) => PyIterator::Set { set, index: 0, len },
            _ => unreachable!("matched above"),
        };
        at.write(Object::Iter(Rc::new(RefCell::new(it))));
        true
    }
}

/// Whether `name` is one of the function type's own fields that no slot
/// stores (`__code__`, `__closure__`, ...): data descriptors in CPython,
/// so a `__dict__` entry of the same name never shadows them.
pub fn is_function_field(name: &str) -> bool {
    matches!(
        name,
        "__code__" | "__globals__" | "__closure__" | "__builtins__" | "__dict__"
    )
}

impl PyFunction {
    /// The current code object (honours `f.__code__ = …` rebinding).
    pub fn code(&self) -> Rc<CodeObject> {
        use std::sync::atomic::{AtomicPtr, Ordering::Acquire};
        const _: () = assert!(size_of::<Rc<CodeObject>>() == size_of::<usize>());
        // SAFETY: with the GIL enabled every reader and the one writer
        // (`f.__code__ = …`) run GIL-serialized. Without it, the writer
        // stores one word, which is loaded once here, and the code it
        // replaces is never freed (see `frame_jit::retire_code`): the count
        // goes to a live code object, the one returned. The cell lock this
        // skips is two thread-local reads and a compare-exchange on every
        // Python call.
        unsafe {
            let word = AtomicPtr::<()>::from_ptr(self.code.as_ptr().cast()).load(Acquire);
            let held =
                std::mem::ManuallyDrop::new(std::mem::transmute::<*mut (), Rc<CodeObject>>(word));
            Rc::clone_shared(&held)
        }
    }

    /// Whether the current code's qualified name starts with `prefix`.
    pub fn qualname_starts_with(&self, prefix: &str) -> bool {
        self.code().qualname.starts_with(prefix)
    }

    /// The live `__dict__` payload (honours `f.__dict__ = d` swapping).
    pub fn attrs(&self) -> Rc<RefCell<DictData>> {
        if let Some(d) = self.attrs.borrow().as_ref() {
            return d.clone();
        }
        // (Asked again under the lock: without the GIL, another thread may
        // have made it since.)
        self.attrs
            .borrow_mut()
            .get_or_insert_with(|| Rc::new(RefCell::new(DictData::default())))
            .clone()
    }

    /// A `__dict__` entry, without allocating an empty dictionary.
    pub fn attr_get(&self, name: &str) -> Option<Object> {
        self.attrs
            .borrow()
            .as_ref()?
            .borrow()
            .get(&StrKey(name))
            .cloned()
    }

    /// The function's getset slots (see [`Self::slots_raw`]), with the
    /// seed it was made with copied in.
    #[inline]
    pub fn slots(&self) -> &RefCell<DictData> {
        // SAFETY: a read of the seed's presence with nothing running.
        if unsafe { (*self.slot_seed.as_ptr()).is_some() } {
            self.plant_slot_seed();
        }
        self.slots_cell()
    }

    /// [`Self::slots_raw`]'s table, made empty on first use.
    #[inline]
    fn slots_cell(&self) -> &RefCell<DictData> {
        if let Some(slots) = self.slots_raw.get() {
            return slots;
        }
        let _ = self.slots_raw.set(RefCell::new(DictData::default()));
        self.slots_raw.get().expect("set above")
    }

    #[cold]
    #[inline(never)]
    fn plant_slot_seed(&self) {
        let Some(seed) = self.slot_seed.borrow_mut().take() else {
            return;
        };
        let AnnotatedSeed {
            module,
            annotate,
            owner,
        } = seed.into_parts();
        let code = self.code();
        let [module_key, name_key, qualname_key, _] = crate::fn_slot_keys();
        // (Room for the three more a decorator's `update_wrapper` stores:
        // `__doc__`, `__annotate__` and `__type_params__`.)
        let mut map = DictMap::with_capacity_and_hasher(6, crate::fasthash::FxBuildHasher);
        if let Some(m) = module {
            map.insert(DictKey(module_key.clone()), m);
        }
        map.insert(
            DictKey(name_key.clone()),
            crate::stdlib::sys::intern_code_name(&code.name),
        );
        map.insert(
            DictKey(qualname_key.clone()),
            match owner {
                Some(owner) => Object::from_str(format!("{}.__annotate__", &*owner)),
                None => crate::stdlib::sys::intern_code_name(&code.qualname),
            },
        );
        if let Some(annotate) = annotate {
            let key = crate::fn_slot_key("__annotate__").expect("a function slot");
            map.insert(DictKey(key.clone()), annotate);
        }
        let mut slots = self.slots_cell().borrow_mut();
        // Every store goes through `slots()`, which plants the seed
        // first: nothing is there yet to keep.
        debug_assert!(slots.is_empty());
        *slots = DictData::from(map);
    }

    /// The function's current `__name__` and `__qualname__` objects (a
    /// generator snapshots them at call time); a function whose slots
    /// were never touched still has its code's interned names.
    pub fn name_objects(&self) -> (Option<Object>, Option<Object>) {
        if self.names_seeded() {
            let code = self.code();
            return (
                Some(crate::stdlib::sys::intern_code_name(&code.name)),
                Some(crate::stdlib::sys::intern_code_name(&code.qualname)),
            );
        }
        // SAFETY: a read of the seed's presence with nothing running.
        if unsafe { (*self.slot_seed.as_ptr()).is_some() } {
            self.plant_slot_seed();
        }
        let Some(slots) = self.slots_raw.get() else {
            return (None, None);
        };
        // The two names' hashes, computed once.
        static HASHES: std::sync::OnceLock<(i64, i64)> = std::sync::OnceLock::new();
        let (name_hash, qualname_hash) =
            *HASHES.get_or_init(|| (py_str_hash("__name__"), py_str_hash("__qualname__")));
        let slots = slots.borrow();
        let attr_str = |s: &'static str, hash: i64| match slots.get(&StrKeyHashed { s, hash }) {
            Some(o @ Object::Str(_)) => Some(o.clone()),
            _ => None,
        };
        (
            attr_str("__name__", name_hash),
            attr_str("__qualname__", qualname_hash),
        )
    }

    /// Whether `__name__` and `__qualname__` are the very objects `names`
    /// gives (the current code's interned names, which a generator made
    /// by this function then reports by default): the slots' seed, or
    /// slots in a state already found to hold them, answer without a
    /// probe.
    pub fn code_names_kept(&self, names: impl FnOnce() -> (Object, Object)) -> bool {
        if self.names_seeded() {
            return true;
        }
        let Some(slots) = self.slots_raw.get() else {
            return false;
        };
        // (The state last looked at, and whether it kept the names.)
        let stamp = match slots.try_borrow() {
            Ok(s) => s.mutation_stamp() << 1,
            Err(_) => return false,
        };
        let known = self.names_kept.get();
        if known & !1 == stamp && stamp != 0 {
            return known & 1 != 0;
        }
        let (name, qualname) = self.name_objects();
        let (code_name, code_qualname) = names();
        let kept = name.is_some_and(|n| n.is_same(&code_name))
            && qualname.is_some_and(|q| q.is_same(&code_qualname));
        self.names_kept.set(stamp | u64::from(kept));
        kept
    }

    /// Whether the function's slots are still its definition-time seed
    /// (so `__name__` and `__qualname__` are its code's).
    pub fn names_seeded(&self) -> bool {
        // SAFETY: a read of the seed with nothing running.
        match unsafe { &*self.slot_seed.as_ptr() } {
            Some(LazySlots::Plain(_)) => true,
            Some(LazySlots::Annotated(seed)) => seed.owner.is_none(),
            None => false,
        }
    }

    /// Read a slot value if one has been stored (explicitly assigned or
    /// stamped at definition time). Computed fallbacks live at the
    /// attribute-access sites.
    pub fn slot(&self, name: &str) -> Option<Object> {
        self.slots()
            .borrow()
            .get(&crate::object::StrKey(name))
            .cloned()
    }

    pub fn set_slot(&self, name: &str, value: Object) {
        if matches!(name, "__defaults__" | "__kwdefaults__") {
            self.defaults_override
                .0
                .store(true, std::sync::atomic::Ordering::Relaxed);
            crate::rare_events::note_func_edit();
        }
        let key = match crate::fn_slot_key(name) {
            Some(k) => k.clone(),
            None => Object::from_str(name),
        };
        self.slots().borrow_mut().insert(DictKey(key), value);
    }
}

impl fmt::Debug for PyFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<function {}>", self.name)
    }
}

#[derive(Clone)]
pub struct BoundMethod {
    pub receiver: Object,
    pub function: Object,
    /// When `true`, this is *not* a fully-bound CPython `method` but a
    /// *deferred special-method dispatch* (`instance_method` /
    /// `metaclass_method`): if `function` turns out to be a descriptor
    /// instance (a class attribute with `__get__`, e.g.
    /// `class X: __iter__ = SomeDescriptor()`), its `__get__(receiver,
    /// type(receiver))` is invoked at call time and the result is
    /// called — mirroring CPython's `_PyObject_LookupSpecial`.
    ///
    /// When `false` (the default for a real bound method), calling
    /// prepends `receiver` and calls `function` directly, with **no**
    /// further descriptor resolution. This is what `classmethod.__get__`
    /// / `function.__get__` produce: CPython 3.13 removed chained
    /// `classmethod` descriptors, so `classmethod(partial)` must call the
    /// wrapped `partial` with the class prepended rather than re-invoking
    /// `partial.__get__`.
    pub redispatch_descriptor: bool,
    /// A genuine CPython `PyMethod_Type` object over a *builtin*
    /// callable: `classmethod(repr).__get__(None, C)`,
    /// `types.MethodType(len, obj)`. Attribute lookup on a builtin
    /// type's method (`[].append`, `object().__repr__`) instead yields a
    /// C-level bound object (`builtin_function_or_method` /
    /// `method-wrapper`), which CPython's instrumentation never expands
    /// (`_MAYBE_EXPAND_METHOD` checks `PyMethod_Type`). Irrelevant when
    /// `function` is a Python function (always `method`).
    pub py_method: bool,
}

/// A dying BoundMethod clears the weak references watching it.
impl Drop for BoundMethod {
    fn drop(&mut self) {
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
    }
}

impl BoundMethod {
    /// A fully-bound method (CPython `method`): calling it prepends
    /// `receiver` and calls `function` directly.
    pub fn new(receiver: Object, function: Object) -> Self {
        BoundMethod {
            receiver,
            function,
            redispatch_descriptor: false,
            py_method: false,
        }
    }

    /// A `PyMethod_Type` object built by `classmethod.__get__` /
    /// `types.MethodType`, so a builtin `function` still reports as
    /// `method` and expands under instrumentation (see [`Self::py_method`]).
    pub fn py_method(receiver: Object, function: Object) -> Self {
        BoundMethod {
            receiver,
            function,
            redispatch_descriptor: false,
            py_method: true,
        }
    }

    /// Would CPython represent this as a `PyMethod_Type` object? Always
    /// for a Python function; for a builtin only when built by
    /// `classmethod.__get__` / `types.MethodType` over a *non-native*
    /// callable (a C `classmethod_descriptor` such as `int.from_bytes`
    /// binds to a `builtin_function_or_method`).
    pub fn is_pymethod_type(&self) -> bool {
        match &self.function {
            Object::Builtin(_) => {
                self.py_method && crate::descr_registry::lookup(&self.function).is_none()
            }
            _ => true,
        }
    }

    /// A *deferred* special-method dispatch: if `function` is itself a
    /// descriptor instance, its `__get__` is honoured at call time. Only
    /// the implicit special-method lookup helpers (`instance_method` /
    /// `metaclass_method`) build these.
    pub fn dispatch(receiver: Object, function: Object) -> Self {
        BoundMethod {
            receiver,
            function,
            redispatch_descriptor: true,
            py_method: false,
        }
    }
}

impl fmt::Debug for BoundMethod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<bound method>")
    }
}

/// A Rust function exposed to Python code.
///
/// The `Send + Sync` bound on the closure is what makes `Object` itself
/// `Send + Sync` (RFC 0025). Every stdlib factory that builds a
/// `BuiltinFn` captures only `Send + Sync` state — a property the
/// audit checks at construction time.
pub struct BuiltinFn {
    pub name: &'static str,
    /// CPython's type split: type-dict *method descriptors* (and slot
    /// wrappers) bind `self` on instance attribute access; module-level
    /// `builtin_function_or_method`s are **not** descriptors and are
    /// returned as-is (`class C: f = len` leaves `c.f` unbound).
    pub binds_instance: bool,
    pub call: Box<dyn Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync>,
    /// Kwargs-aware entry point. When `Some`, the VM dispatch loop
    /// calls this with both positional and keyword arguments instead
    /// of falling through the legacy positional-only path. Builtins
    /// that don't accept kwargs leave this as `None`; the dispatcher
    /// then errors on any kwargs the caller passes.
    pub call_kw: Option<
        Box<dyn Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError> + Send + Sync>,
    >,
}

impl Drop for BuiltinFn {
    fn drop(&mut self) {
        // The descriptor side tables key on this allocation's address;
        // a reused address must not inherit its tags.
        let address = std::ptr::from_ref(self).cast::<()>() as usize;
        crate::descr_registry::forget(address);
        crate::gc_trace::forget_builtin_referents(address);
    }
}

impl BuiltinFn {
    /// Build a positional-only builtin (the common case).
    pub fn new<F>(name: &'static str, body: F) -> Self
    where
        F: Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
    {
        Self {
            name,
            binds_instance: false,
            call: crate::plain_args::call(name, body),
            call_kw: None,
        }
    }

    /// Build a kwargs-aware builtin. The positional-only `call` field
    /// stays wired (using a body that ignores kwargs) so dispatchers
    /// that don't bother to check `call_kw` still work.
    pub fn with_kwargs<F>(name: &'static str, body: F) -> Self
    where
        F: Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>
            + Send
            + Sync
            + Clone
            + 'static,
    {
        let body_pos = body.clone();
        Self {
            name,
            binds_instance: false,
            call: crate::plain_args::call(name, move |args| body_pos(args, &[])),
            call_kw: Some(crate::plain_args::call_kw(name, body)),
        }
    }
}

impl fmt::Debug for BuiltinFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<built-in function {}>", self.name)
    }
}

#[derive(Debug, Clone)]
pub struct PySlice {
    pub start: Object,
    pub stop: Object,
    pub step: Object,
}

/// A live Python generator (RFC 0006). Each generator wraps a frame
/// that the interpreter resumes from the last `YIELD_VALUE`. The frame
/// itself is opaque to outside code — it's owned by the VM module via
/// `state` and only legal to inspect via interpreter methods.
pub struct PyGenerator {
    /// Whether this is a plain generator, a coroutine, or an async
    /// generator. Needed so the shared send/throw machinery can apply
    /// PEP 479 (a `StopIteration` escaping the *body* becomes a
    /// `RuntimeError`) with the right wording per flavour.
    pub kind: CoroutineKind,
    /// `gi_code` — held on the generator itself (CPython keeps a
    /// strong reference) so it stays readable after the generator
    /// finishes and the frame is dropped. Read through [`Self::code`].
    code: Option<Rc<CodeObject>>,
    /// The execution state, read through [`Self::state`].
    gen_state: RefCell<GeneratorState>,
    /// [`Self::name`] and [`Self::qualname`] when they aren't the code's,
    /// [`Self::origin`] and [`Self::finalizer`]: the state few generators
    /// carry, allocated when first set (and kept: a generator that has
    /// them is never pooled).
    extras: crate::sync::OnceBox<RefCell<GenExtras>>,
    /// PEP 525 `sys.set_asyncgen_hooks` bookkeeping (async generators
    /// only). `hooks_inited` flips on the first `__anext__`/`asend`/
    /// `athrow`/`aclose`, at which point the thread's *finalizer* hook
    /// is captured (see [`Self::finalizer`]) so finalization can route
    /// through the event loop that first iterated the generator.
    pub hooks_inited: crate::sync::Cell<bool>,
    /// CPython's "tp_finalize already ran" GC bit: `invoke_finalizer`
    /// sets it before finalizing so a generator left suspended by its
    /// finalizer (e.g. a PEP 525 hook that declined to close it) is
    /// not resurrected and re-finalized forever on the next drop.
    pub finalize_ran: crate::sync::Cell<bool>,
    /// Where the cycle collector holds the generator (see
    /// [`crate::gc_trace::GcSlot`]): its registry slot, or its place in its
    /// young set.
    pub gc_slot: crate::gc_trace::GcSlot,
    /// Not yet handed to the collector: a coroutine an `await` started
    /// as it was made runs on the spine (its frame's referents are
    /// roots), so it can close no unreachable cycle until it first
    /// suspends, which tracks it (see `Interpreter::park_suspended_boxed`).
    /// One that finishes first is never tracked.
    pub track_deferred: crate::sync::Cell<bool>,
    /// The collapsed `yield from` chain this generator is a level of (the
    /// address of its `ChainRec`, see `Interpreter::core_send_collapse`),
    /// or 0. A level of a parked chain is in
    /// [`GeneratorState::Delegating`] although nothing runs it:
    /// [`Self::state`] puts the chain back as running it would have left
    /// it before anything sees the state.
    pub(crate) chain: crate::sync::Cell<usize>,
    /// A generator expression's generator its `MAKE_FUNCTION` made, whose
    /// `CALL 0` hasn't yet handed it its iterator (its `.0`): only that
    /// call's operand stack holds it (see `Interpreter::make_genexp`).
    pub(crate) genexp_pending: crate::sync::Cell<bool>,
    /// A coroutine that an `await` drives directly though its operand was
    /// the `coroutine_wrapper` that `__await__()` gives: `cr_await` of the
    /// awaiting one is a wrapper again.
    pub(crate) by_wrapper: crate::sync::Cell<bool>,
    /// How the generator's next resume may go with none of the checks a
    /// resume makes, its last one having made them and nothing having
    /// looked at its state since (see `Interpreter::gen_armed_next`): `0`
    /// it may not, `1` by its body's native code, `2 + v` by its `for`
    /// walk's step on local `v`. [`Self::state`] and [`Self::state_run`],
    /// the ways to the state for everything that can change it, clear it.
    pub(crate) armed: crate::sync::Cell<u8>,
}

// Four words of fields and a word of flags: with the reference counts, the
// 80-byte allocation class. (A suspended task tree holds tens of thousands.)
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PyGenerator>() == 64);

/// The state of a [`PyGenerator`] that few carry.
struct GenExtras {
    name: Option<Object>,
    qualname: Option<Object>,
    origin: Object,
    finalizer: Object,
}

/// A [`GenExtras`] field.
trait ExtraField {
    /// Whether this is the field's unset value.
    fn is_unset(&self) -> bool;
}

impl ExtraField for Object {
    fn is_unset(&self) -> bool {
        matches!(self, Object::None)
    }
}

impl ExtraField for Option<Object> {
    fn is_unset(&self) -> bool {
        self.is_none()
    }
}

impl Default for GenExtras {
    fn default() -> Self {
        Self {
            name: None,
            qualname: None,
            origin: Object::None,
            finalizer: Object::None,
        }
    }
}

impl PyGenerator {
    /// `gi_name`. Seeded from the function's `__name__` at call time;
    /// user code may reassign it (`gen.__name__ = ...`). Held as the
    /// *string object* so repeated reads return the identical object —
    /// CPython stores `gi_name` as a `PyObject*` and
    /// `gen.__name__ is gen.__name__` holds (test_types
    /// CoroutineTests.test_gen reads it through two paths and
    /// asserts `is`). Unless set otherwise, the code's interned name.
    pub fn name(&self) -> Object {
        if let Some(name) = self.extras.get().and_then(|e| e.borrow().name.clone()) {
            return name;
        }
        self.code_names().0
    }

    /// `gi_qualname` (PEP 3155). Seeded from the function's
    /// `__qualname__` at call time; reassignable like [`Self::name`].
    pub fn qualname(&self) -> Object {
        if let Some(name) = self.extras.get().and_then(|e| e.borrow().qualname.clone()) {
            return name;
        }
        self.code_names().1
    }

    /// Set [`Self::name`].
    pub fn set_name(&self, name: Object) {
        self.set_extra(Some(name), |e| &mut e.name);
    }

    /// Set [`Self::qualname`].
    pub fn set_qualname(&self, qualname: Object) {
        self.set_extra(Some(qualname), |e| &mut e.qualname);
    }

    /// The code's interned name and qualified name, the default
    /// [`Self::name`] and [`Self::qualname`].
    fn code_names(&self) -> (Object, Object) {
        match &self.code {
            Some(code) => crate::code_gen_names(code),
            None => (Object::from_static(""), Object::from_static("")),
        }
    }

    /// `cr_origin` — for coroutines created while
    /// `sys.set_coroutine_origin_tracking_depth(n)` is active: a tuple
    /// of `(filename, lineno, funcname)` triples for the creation call
    /// stack (most recent first). `None` when tracking is off.
    pub fn origin(&self) -> Object {
        self.extras
            .get()
            .map_or(Object::None, |e| e.borrow().origin.clone())
    }

    /// Set [`Self::origin`].
    pub fn set_origin(&self, origin: Object) {
        self.set_extra(origin, |e| &mut e.origin);
    }

    /// The PEP 525 finalizer hook captured at the first iteration (see
    /// [`Self::hooks_inited`]); `None` when there was none.
    pub fn finalizer(&self) -> Object {
        self.extras
            .get()
            .map_or(Object::None, |e| e.borrow().finalizer.clone())
    }

    /// Set [`Self::finalizer`].
    pub fn set_finalizer(&self, finalizer: Object) {
        self.set_extra(finalizer, |e| &mut e.finalizer);
    }

    fn set_extra<T: ExtraField>(&self, value: T, field: impl FnOnce(&mut GenExtras) -> &mut T) {
        let extras = match self.extras.get() {
            Some(extras) => extras,
            None if value.is_unset() => return,
            None => {
                // (A racing set leaves the other thread's, equally empty.)
                let _ = self.extras.set(RefCell::new(GenExtras::default()));
                self.extras.get().expect("just set")
            }
        };
        let old = std::mem::replace(field(&mut extras.borrow_mut()), value);
        // (Released outside the borrow: dropping it can run code.)
        drop(old);
    }

    /// A generator of `kind` over `frame`, running `code`, named after
    /// its code.
    pub fn new(kind: CoroutineKind, code: Object, frame: Box<crate::Frame>) -> Self {
        Self {
            kind,
            code: match code {
                Object::Code(code) => Some(code),
                _ => None,
            },
            gen_state: RefCell::new(GeneratorState::Created(frame)),
            extras: crate::sync::OnceBox::new(),
            hooks_inited: crate::sync::Cell::new(false),
            finalize_ran: crate::sync::Cell::new(false),
            gc_slot: crate::gc_trace::GcSlot::new(),
            track_deferred: crate::sync::Cell::new(false),
            chain: crate::sync::Cell::new(0),
            genexp_pending: crate::sync::Cell::new(false),
            by_wrapper: crate::sync::Cell::new(false),
            armed: crate::sync::Cell::new(0),
        }
    }

    /// The generator's state. A level of a parked `yield from` chain (see
    /// [`Self::chain`]) is first suspended in its `yield from`, with the
    /// rest of the chain, as resuming the chain level by level leaves it.
    #[inline(always)]
    pub fn state(&self) -> &RefCell<GeneratorState> {
        self.armed.set(0);
        let chain = self.chain.get();
        if chain != 0 {
            crate::settle_parked_chain(chain);
        }
        &self.gen_state
    }

    /// The state as it is, a parked chain's level still `Delegating`: for
    /// the chain machinery, and for reads that treat a delegating frame
    /// as a suspended one (the collector's traversal).
    #[inline(always)]
    pub(crate) fn state_raw(&self) -> &RefCell<GeneratorState> {
        &self.gen_state
    }

    /// [`Self::state_raw`] for the resumes and for whatever else moves the
    /// generator on: the next resume makes its checks anew.
    #[inline(always)]
    pub(crate) fn state_run(&self) -> &RefCell<GeneratorState> {
        self.armed.set(0);
        &self.gen_state
    }

    /// [`Self::new`] with the name objects already built (a function's
    /// pinned `__name__`/`__qualname__`, shared rather than copied).
    pub fn with_names(
        name: Object,
        qualname: Object,
        kind: CoroutineKind,
        code: Object,
        frame: Box<crate::Frame>,
    ) -> Self {
        let gen = Self::new(kind, code, frame);
        // (The code's own names, the common case, aren't stored.)
        let (code_name, code_qualname) = gen.code_names();
        if !name.is_same(&code_name) {
            gen.set_name(name);
        }
        if !qualname.is_same(&code_qualname) {
            gen.set_qualname(qualname);
        }
        gen
    }

    /// Whether it's over. (A look that leaves it as it stands: a parked
    /// chain's level, and one armed for its next resume, aren't.)
    pub fn is_finished(&self) -> bool {
        matches!(&*self.state_raw().borrow(), GeneratorState::Finished)
    }

    /// `gi_code`: the code the generator runs (`None` once a pooled
    /// generator has let it go).
    pub fn code(&self) -> Object {
        self.code.clone().map_or(Object::None, Object::Code)
    }

    /// [`Self::code`], borrowed.
    #[inline(always)]
    pub fn code_ref(&self) -> Option<&Rc<CodeObject>> {
        self.code.as_ref()
    }

    /// Has the body run at all? A generator still in `Created` has
    /// executed nothing, so closing it runs nothing either — CPython's
    /// `gen_close` marks such a generator closed without throwing
    /// `GeneratorExit` at it, and `gen_dealloc` frees it outright.
    pub fn is_unstarted(&self) -> bool {
        self.state()
            .try_borrow()
            .is_ok_and(|s| matches!(&*s, GeneratorState::Created(_)))
    }
}

impl fmt::Debug for PyGenerator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<generator {}>", self.name().to_str())
    }
}

/// Dead generators kept for the next ones (see [`recycle_generator`]): a
/// generator's object costs an allocation, its construction and its
/// release, and most generators finish and die young.
struct GenPool(std::cell::UnsafeCell<Vec<Rc<PyGenerator>>>);

// SAFETY: the pool is touched only while `datetime_native::pool_ok()`:
// then every thread that reaches VM objects holds the GIL, which
// serializes the accesses (each is a push or a pop that runs no other
// code).
unsafe impl Sync for GenPool {}

static GEN_POOL: GenPool = GenPool(std::cell::UnsafeCell::new(Vec::new()));

/// Keep `g`, the last reference to a finished generator or coroutine, for
/// the next one (see [`pooled_generator`]) when nothing could tell: no
/// weak reference (a weakref callback, a frame's backlink), no registry
/// entry, no state beyond its code. `Err` hands it back, to be released
/// as usual.
pub(crate) fn recycle_generator(
    g: std::sync::Arc<PyGenerator>,
) -> Result<(), std::sync::Arc<PyGenerator>> {
    if !crate::stdlib::datetime_native::pool_ok()
        || std::sync::Arc::weak_count(&g) != 0
        || g.kind == CoroutineKind::AsyncGenerator
        || g.chain.get() != 0
        || g.gc_slot.get() != crate::gc_trace::NO_SLOT
        || crate::weakref_registry::may_have_weakrefs(std::sync::Arc::as_ptr(&g) as usize as u64)
    {
        return Err(g);
    }
    // SAFETY: the last reference, with no weak one (checked above):
    // nothing else can observe the generator while it changes.
    let m = unsafe { &mut *std::sync::Arc::as_ptr(&g).cast_mut() };
    if !matches!(m.gen_state.get_mut(), GeneratorState::Finished) || m.extras.get().is_some() {
        return Err(g);
    }
    // SAFETY: the pool's accesses are serialized (see `GenPool`).
    let pool = unsafe { &mut *GEN_POOL.0.get() };
    if pool.len() >= 64 {
        return Err(g);
    }
    // (A code object's release runs no Python code.)
    m.code = None;
    pool.push(Rc::from_arc(g));
    Ok(())
}

/// A pooled generator (see [`recycle_generator`]) remade as one of `kind`
/// over `frame`, running `code` and named after it, whose frame's
/// backlink it stamps; `None` when the pool is empty.
#[inline]
pub(crate) fn pooled_generator(
    kind: CoroutineKind,
    code: Object,
    mut frame: Box<crate::Frame>,
) -> Result<Rc<PyGenerator>, (Object, Box<crate::Frame>)> {
    if !crate::stdlib::datetime_native::pool_ok() {
        return Err((code, frame));
    }
    // SAFETY: as in `recycle_generator`.
    let Some(g) = (unsafe { &mut *GEN_POOL.0.get() }).pop() else {
        return Err((code, frame));
    };
    frame.gen_owner = crate::GenOwner::of(&g);
    // SAFETY: a pooled generator is unique (see `recycle_generator`), and
    // the backlink just made can't be used before the generator is
    // returned.
    let m = unsafe { &mut *Rc::as_ptr(&g).cast_mut() };
    m.kind = kind;
    m.code = match code {
        Object::Code(code) => Some(code),
        _ => None,
    };
    // (The displaced `Finished` owns nothing.)
    *m.gen_state.get_mut() = GeneratorState::Created(frame);
    m.hooks_inited.set(false);
    m.finalize_ran.set(false);
    m.track_deferred.set(false);
    m.genexp_pending.set(false);
    m.by_wrapper.set(false);
    m.armed.set(0);
    Ok(g)
}

impl Drop for PyGenerator {
    fn drop(&mut self) {
        crate::gc_trace::forget_dying_generator(self);
        // A suspended generator's `close()` (and a never-awaited
        // coroutine's warning) already ran: `rc::Rc`'s `Drop` queued the
        // generator for it at its last release. A created or suspended
        // frame still owns locals that can hold the *next* generator of a
        // pipeline (`chain(chain(chain(…)))`); dropping it inline recurses
        // one native stack frame per link and overflows on long chains, so
        // route it through the iterative trampoline below.
        // A parked chain's level settles first (its levels are alive: each
        // is held by the one above, the outermost by this generator's
        // owners, and this one's frame is still here).
        let chain = self.chain.get();
        if chain != 0 {
            crate::settle_parked_chain(chain);
        }
        // (Exclusive: no borrow of the state can be live.)
        let state = self.gen_state.get_mut();
        if matches!(
            state,
            GeneratorState::Suspended(_)
                | GeneratorState::Created(_)
                | GeneratorState::Delegating(_)
        ) {
            defer_generator_state_drop(std::mem::replace(state, GeneratorState::Finished));
        }
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
    }
}

/// Flavour of a `PyGenerator`. Stored alongside the suspended frame
/// so the same suspension machinery serves all three async-shaped
/// objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoroutineKind {
    Generator,
    Coroutine,
    AsyncGenerator,
}

impl CoroutineKind {
    /// The flavour word CPython uses in error messages
    /// ("generator already executing", "coroutine ignored
    /// GeneratorExit", "async generator ...").
    pub fn word(self) -> &'static str {
        match self {
            Self::Generator => "generator",
            Self::Coroutine => "coroutine",
            Self::AsyncGenerator => "async generator",
        }
    }
}

/// State machine for an active or exhausted generator. The frame is
/// stored as `Box<dyn Any>` because `PyGenerator` lives in the
/// `object` module but `Frame` lives in `vm::lib`.
pub enum GeneratorState {
    /// Created but not yet started — body hasn't executed past the
    /// initial `RETURN_GENERATOR`.
    Created(Box<crate::Frame>),
    /// Paused at a `YIELD_VALUE`.
    Suspended(Box<crate::Frame>),
    /// Body returned (cleanly or via exception). Subsequent
    /// `next`/`send` raise `StopIteration`.
    Finished,
    /// Currently executing — re-entry would be illegal.
    Running,
    /// Executing as far as Python can tell, but its frame stays here: a
    /// generator suspended in a `yield from` or `await` whose innermost
    /// delegate runs on its behalf (a collapsed chain, see
    /// `Interpreter::core_send_collapse`). The frame is parked in the
    /// `SEND` that resumed the delegate.
    Delegating(Box<crate::Frame>),
}

thread_local! {
    /// Worklist for [`defer_generator_state_drop`].
    static GEN_DROP_QUEUE: std::cell::RefCell<Vec<GeneratorState>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// True while the outermost deferred drop is draining the queue.
    static GEN_DROP_DRAINING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Drop a generator's frame payload *iteratively*. A generator pipeline
/// (`a = gen(); b = wrap(a); c = wrap(b); …`) dies as a linked chain:
/// dropping the head frame drops the next `Arc<PyGenerator>`, whose
/// `Drop` would drop *its* frame, one native stack frame per link —
/// thousands of links overflow the stack. Instead every generator drop
/// pushes its frame here and only the outermost call drains, so chain
/// teardown runs in constant stack space.
fn defer_generator_state_drop(state: GeneratorState) {
    // `try_with`: during thread teardown our own TLS may already be
    // destroyed; fall back to the inline (recursive) drop then — by
    // that point GcState::drop has already flattened tracked chains.
    let queued = GEN_DROP_QUEUE.try_with(|q| q.borrow_mut().push(state));
    let Ok(()) = queued else {
        return;
    };
    let _ = GEN_DROP_DRAINING.try_with(|flag| {
        if flag.get() {
            // An outer drop is draining; it will pick up our entry.
            return;
        }
        flag.set(true);
        loop {
            let next = GEN_DROP_QUEUE.with(|q| q.borrow_mut().pop());
            match next {
                Some(
                    GeneratorState::Created(frame)
                    | GeneratorState::Suspended(frame)
                    | GeneratorState::Delegating(frame),
                ) => {
                    // (A parked native activation's values go as a frame's.)
                    #[allow(unused_mut)]
                    let mut frame = frame;
                    #[cfg(feature = "jit")]
                    crate::tier2::materialize_parked(&mut frame);
                    crate::Interpreter::retire_detached_frame(frame);
                }
                Some(_) => {}
                None => break,
            }
        }
        flag.set(false);
    });
}

impl fmt::Debug for GeneratorState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Created(_) => write!(f, "Created"),
            Self::Suspended(_) => write!(f, "Suspended"),
            Self::Finished => write!(f, "Finished"),
            Self::Running => write!(f, "Running"),
            Self::Delegating(_) => write!(f, "Delegating"),
        }
    }
}

/// The deferred operation carried by an [`AsyncGenAwait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgenAwaitKind {
    /// `agen.asend(value)` — resume the agen, sending `value` in.
    Send,
    /// `agen.athrow(exc[, val[, tb]])` — throw into the agen.
    Throw,
    /// `agen.aclose()` — throw `GeneratorExit` into the agen.
    Close,
}

impl AgenAwaitKind {
    /// CPython type name of the awaitable this op produces: `asend`
    /// yields `async_generator_asend`; `athrow`/`aclose` both yield
    /// `async_generator_athrow`.
    pub fn type_name(self) -> &'static str {
        match self {
            AgenAwaitKind::Send => "async_generator_asend",
            AgenAwaitKind::Throw | AgenAwaitKind::Close => "async_generator_athrow",
        }
    }
}

/// Deferred awaitable returned by `agen.asend(v)` / `agen.athrow(e)` /
/// `agen.aclose()` (PEP 525). Mirrors CPython's `async_generator_asend`
/// and `async_generator_athrow`: the operation on the underlying async
/// generator is *deferred* until the awaitable is driven (`await`ed),
/// rather than running eagerly at call time. WeavePy's cooperative async
/// model has no real suspension inside the agen body, so a single drive
/// applies the op and completes the await — but routing through an
/// awaitable (instead of executing inside `asend`/`athrow`/`aclose`) is
/// exactly what makes `await agen.aclose()` legal rather than the bug it
/// replaces (`await None`).
pub struct AsyncGenAwait {
    /// The `Object::AsyncGenerator` this operation targets.
    pub agen: Object,
    pub kind: AgenAwaitKind,
    /// Operation payload: `asend` -> `[value]`, `athrow` -> the throw
    /// args (`[exc, val?, tb?]`), `aclose` -> empty.
    pub args: Vec<Object>,
    /// Set once the awaitable has been driven, so a second pull behaves
    /// like an exhausted iterator (`StopIteration`) instead of replaying
    /// the operation.
    pub consumed: Cell<bool>,
    /// Set on the first drive. The first drive applies the operation payload
    /// (`args`); later drives — reached only when the agen suspended on an
    /// inner `await` and we passed its value through — forward the caller's
    /// sent value to resume that inner await.
    pub started: Cell<bool>,
}

impl fmt::Debug for AsyncGenAwait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} object>", self.kind.type_name())
    }
}

/// File-like object exposed to Python. Wraps a [`FileBackend`] so
/// the same wrapper can talk to a real file, an in-memory buffer
/// (`io.StringIO`/`io.BytesIO`), or the interpreter's stdout/stderr
/// sinks.
/// Default Python-level buffer size for a buffered file stream
/// (`io.DEFAULT_BUFFER_SIZE`): 128 KiB since CPython 3.14 (gh-117151).
pub const DEFAULT_BUFFER_SIZE: usize = 128 * 1024;

/// States of [`PyFile::line_buffering`].
const LINE_BUFFER_UNDECIDED: u8 = 0;
const LINE_BUFFER_ON: u8 = 1;
const LINE_BUFFER_OFF: u8 = 2;

/// Streams holding written bytes they haven't pushed to their descriptors,
/// by address. A stream flushes when it's closed or dropped, but one that's
/// still alive when the interpreter shuts down (held by a reference cycle, or
/// by an object that outlives the modules) is flushed from here, as CPython's
/// last collection flushes it. A stream is listed from its first buffered
/// write until a flush empties its buffer, or until it drops.
static PENDING_WRITERS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

fn pending_writers() -> std::sync::MutexGuard<'static, Vec<usize>> {
    PENDING_WRITERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Flush every stream that still holds written bytes. Runs at interpreter
/// shutdown, on the thread that holds the GIL; errors are dropped, as they
/// are for a stream flushed by its destructor.
pub fn flush_pending_writers() {
    let addrs = std::mem::take(&mut *pending_writers());
    for addr in addrs {
        // SAFETY: a listed stream is alive and at its listed address:
        // `Drop for PyFile` unlists it, and a stream doesn't move once it's
        // shared, which it is by the time anything writes to it.
        let file = unsafe { &*(addr as *const PyFile) };
        file.write_listed.set(0);
        let _ = file.flush_write_buf();
    }
}

/// `TextIOWrapper._CHUNK_SIZE`, which stayed at 8 KiB when
/// `DEFAULT_BUFFER_SIZE` grew in 3.14.
pub const TEXT_CHUNK_SIZE: usize = 8192;

/// The CPython io-stack layer a [`PyFile`] presents to Python: its
/// `type()` identity and which `io` ABC it answers `isinstance` for.
/// WeavePy backs every file with one monolithic `PyFile`, but reports the
/// faithful layered class (`FileIO`/`BufferedReader`/…/`TextIOWrapper`,
/// `BytesIO`/`StringIO`) so `type(open(p,'rb')) is io.BufferedReader` and
/// `isinstance(io.FileIO(fd), io.RawIOBase)` hold like CPython.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IoKind {
    /// Unbuffered raw binary file — `io.FileIO` (a `RawIOBase`).
    Raw,
    /// Buffered binary reader — `io.BufferedReader`.
    BufferedReader,
    /// Buffered binary writer — `io.BufferedWriter`.
    BufferedWriter,
    /// Buffered binary read+write — `io.BufferedRandom`.
    BufferedRandom,
    /// Text stream — `io.TextIOWrapper`.
    Text,
    /// In-memory bytes — `io.BytesIO`.
    BytesIO,
    /// In-memory text — `io.StringIO`.
    StringIO,
}

impl IoKind {
    /// Derive the default layer for a freshly opened file from its mode
    /// string (CPython's `open()` buffering rules: text → `TextIOWrapper`,
    /// binary read → `BufferedReader`, binary write/append →
    /// `BufferedWriter`, binary update (`+`) → `BufferedRandom`).
    pub fn from_mode(mode: &str) -> Self {
        if mode.contains('b') {
            if mode.contains('+') {
                IoKind::BufferedRandom
            } else if mode.contains('w') || mode.contains('a') || mode.contains('x') {
                IoKind::BufferedWriter
            } else {
                IoKind::BufferedReader
            }
        } else {
            IoKind::Text
        }
    }
}

/// A stream's read-ahead: bytes already taken from the backend that the
/// stream hasn't handed out yet. `buf[pos..]` is what's pending.
#[derive(Debug, Default)]
pub struct ReadAhead {
    buf: Vec<u8>,
    pos: usize,
    /// `buf[..plain]` is known to hold only ASCII bytes other than `\r`
    /// (see [`Self::plain_prefix`]); reset whenever `buf` is replaced.
    plain: usize,
}

/// A text line that is ASCII without a `\r`: its bytes are its text in
/// every codec a text plan serves, and only a `\n` end is there to tally
/// in `seennl`.
#[inline(always)]
fn plain_text_line(seennl: &crate::sync::Cell<u8>, bytes: &[u8]) -> Object {
    if seennl.get() & 2 == 0 && bytes.last() == Some(&b'\n') {
        seennl.set(seennl.get() | 2);
    }
    // SAFETY: the callers checked the bytes are ASCII, so UTF-8.
    let text = unsafe { std::str::from_utf8_unchecked(bytes) };
    if bytes.len() <= 2 {
        Object::from_str(text)
    } else {
        Object::Str(crate::shared_value::SharedStr::from_ascii(text))
    }
}

/// The length of the longest prefix of `bytes` that is ASCII without a
/// `\r`, a word at a time.
fn plain_ascii_len(bytes: &[u8]) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const CR: u64 = 0x0d0d_0d0d_0d0d_0d0d;
    let mut at = 0;
    while let Some(chunk) = bytes.get(at..at + 8) {
        let w = u64::from_le_bytes(chunk.try_into().expect("eight bytes"));
        let x = w ^ CR;
        // (A high bit, or a byte equal to `\r`: zero after the xor.)
        if (w | (x.wrapping_sub(LO) & !x)) & HI != 0 {
            break;
        }
        at += 8;
    }
    at + bytes[at..]
        .iter()
        .position(|&b| b >= 0x80 || b == b'\r')
        .unwrap_or(bytes.len() - at)
}

impl ReadAhead {
    /// How many bytes are waiting.
    #[inline]
    pub fn pending(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// The waiting bytes.
    #[inline]
    fn rest(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// Hand out the next `n` waiting bytes.
    fn take(&mut self, n: usize) -> Vec<u8> {
        let out = self.buf[self.pos..self.pos + n].to_vec();
        self.consume(n);
        out
    }

    /// Drop the next `n` waiting bytes.
    fn consume(&mut self, n: usize) {
        self.pos += n;
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
            self.plain = 0;
        }
    }

    /// Whether the next `n` waiting bytes are ASCII without a `\r`: text
    /// in every codec a text plan serves, with no line end to translate.
    /// The waiting bytes are scanned once, up to the first that isn't.
    #[inline]
    fn plain_prefix(&mut self, n: usize) -> bool {
        let end = self.pos + n;
        if end > self.plain {
            let from = self.plain.max(self.pos);
            self.plain = from + plain_ascii_len(&self.buf[from..]);
        }
        end <= self.plain
    }

    /// Hand out everything that's waiting, keeping no storage.
    fn take_all(&mut self) -> Vec<u8> {
        let mut buf = std::mem::take(&mut self.buf);
        if self.pos > 0 {
            buf.drain(..self.pos);
            self.pos = 0;
        }
        self.plain = 0;
        buf
    }

    /// Drop everything that's waiting, keeping no storage (and moving no
    /// unread bytes, as [`Self::take_all`] does to hand them out).
    fn discard(&mut self) {
        self.buf = Vec::new();
        self.pos = 0;
        self.plain = 0;
    }

    /// Put `bytes` ahead of whatever is waiting.
    fn put_back(&mut self, mut bytes: Vec<u8>) {
        bytes.extend_from_slice(self.rest());
        self.buf = bytes;
        self.pos = 0;
        self.plain = 0;
    }

    /// Storage to read the next block into: the waiting bytes, moved to the
    /// front, with room for `room` more.
    #[cfg(unix)]
    fn begin_fill(&mut self, room: usize) -> Vec<u8> {
        let mut buf = self.take_all();
        buf.reserve(room);
        buf
    }
}

/// The longest prefix of `buf` that is at most `want` whole UTF-8 characters:
/// its length in bytes and in characters. A character whose bytes `buf` ends
/// inside is left out; a stray continuation or invalid lead byte counts as a
/// character of its own, for the stream's error handler to deal with.
fn utf8_prefix(buf: &[u8], want: usize) -> (usize, usize) {
    let ascii = want.min(buf.len());
    if buf[..ascii].is_ascii() {
        return (ascii, ascii);
    }
    let (mut at, mut count) = (0, 0);
    while count < want && at < buf.len() {
        let width = match buf[at] {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        if at + width > buf.len() {
            break;
        }
        at += width;
        count += 1;
    }
    (at, count)
}

/// How a sized text read finds whole characters in the bytes waiting.
#[derive(Debug, Clone, Copy)]
enum CharWidths {
    /// UTF-8's, by each lead byte ([`utf8_prefix`]).
    Utf8,
    /// A byte each.
    One,
    /// The codec's own business: it's asked what decodes.
    Ask,
}

/// What a text stream's configuration means for the text passing through
/// it, so that the per-line and per-write paths needn't read the encoding,
/// error handler and newline strings again.
#[derive(Debug, Clone, Copy)]
struct TextPlan {
    /// How bytes and text correspond, where that needs no codec.
    codec: TextCodec,
    /// The error handler is `strict`: valid UTF-8 is the text. Under any
    /// other handler only ASCII is known to pass through UTF-8 unchanged.
    strict: bool,
    /// Where a line ends on a read.
    end: LineEnd,
    /// A read's `\r` and `\r\n` become `\n` (the universal-newline
    /// default on a byte-backed stream).
    translate: bool,
    /// What a write's `\n` becomes.
    write_end: WriteEnd,
}

/// The codecs whose work the stream's own paths can do in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextCodec {
    /// UTF-8, with no incremental decoder in the way.
    Utf8,
    /// ISO 8859-1: each byte is the code point of its value.
    Latin1,
    /// ASCII: only ASCII text and bytes pass (anything else is the codec's
    /// to refuse or to hand to an error handler).
    Ascii,
    /// Anything else: the codec's own.
    Other,
}

/// What a text stream writes for a `\n`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteEnd {
    /// The `\n` itself.
    AsIs,
    Cr,
    CrLf,
    /// Not a substitution the plan describes (`StringIO(newline=None)`
    /// collapses line ends as it's written to).
    Other,
}

impl TextPlan {
    /// The packed form of "not worked out yet".
    const UNKNOWN: u16 = 0;

    /// One word for the stream's cell: a set low bit, then the fields.
    fn pack(self) -> u16 {
        let codec = match self.codec {
            TextCodec::Utf8 => 0,
            TextCodec::Latin1 => 1,
            TextCodec::Ascii => 2,
            TextCodec::Other => 3,
        };
        let end = match self.end {
            LineEnd::Lf => 0,
            LineEnd::Cr => 1,
            LineEnd::CrLf => 2,
            LineEnd::Universal => 3,
        };
        let write_end = match self.write_end {
            WriteEnd::AsIs => 0,
            WriteEnd::Cr => 1,
            WriteEnd::CrLf => 2,
            WriteEnd::Other => 3,
        };
        1 | codec << 1
            | u16::from(self.strict) << 3
            | end << 4
            | u16::from(self.translate) << 6
            | write_end << 7
    }

    fn unpack(bits: u16) -> Option<Self> {
        (bits & 1 != 0).then(|| Self {
            codec: match bits >> 1 & 3 {
                0 => TextCodec::Utf8,
                1 => TextCodec::Latin1,
                2 => TextCodec::Ascii,
                _ => TextCodec::Other,
            },
            strict: bits & 8 != 0,
            end: match bits >> 4 & 3 {
                0 => LineEnd::Lf,
                1 => LineEnd::Cr,
                2 => LineEnd::CrLf,
                _ => LineEnd::Universal,
            },
            translate: bits & 64 != 0,
            write_end: match bits >> 7 & 3 {
                0 => WriteEnd::AsIs,
                1 => WriteEnd::Cr,
                2 => WriteEnd::CrLf,
                _ => WriteEnd::Other,
            },
        })
    }

    /// The text `bytes` decode to, when that takes no decoder: `None` for
    /// bytes this codec's own decoder must see (malformed UTF-8, non-ASCII
    /// under a handler that may rewrite it).
    fn decode(self, bytes: &[u8]) -> Option<std::borrow::Cow<'_, str>> {
        use std::borrow::Cow;
        fn ascii(b: &[u8]) -> &str {
            // SAFETY: the callers checked `b` is ASCII, which is UTF-8.
            unsafe { std::str::from_utf8_unchecked(b) }
        }
        match self.codec {
            TextCodec::Utf8 if self.strict => std::str::from_utf8(bytes).ok().map(Cow::Borrowed),
            TextCodec::Utf8 | TextCodec::Ascii => {
                bytes.is_ascii().then(|| Cow::Borrowed(ascii(bytes)))
            }
            TextCodec::Latin1 if bytes.is_ascii() => Some(Cow::Borrowed(ascii(bytes))),
            TextCodec::Latin1 => Some(Cow::Owned(latin1_string(bytes))),
            TextCodec::Other => None,
        }
    }

    /// The bytes `text` encodes to, when that takes no encoder: `None` for
    /// text this codec's own encoder must see.
    fn encode(self, text: &str) -> Option<std::borrow::Cow<'_, [u8]>> {
        use std::borrow::Cow;
        match self.codec {
            TextCodec::Utf8 if self.strict => Some(Cow::Borrowed(text.as_bytes())),
            TextCodec::Utf8 | TextCodec::Ascii => {
                text.is_ascii().then(|| Cow::Borrowed(text.as_bytes()))
            }
            TextCodec::Latin1 if text.is_ascii() => Some(Cow::Borrowed(text.as_bytes())),
            TextCodec::Latin1 => text
                .chars()
                .map(|c| u8::try_from(u32::from(c)).ok())
                .collect::<Option<Vec<u8>>>()
                .map(Cow::Owned),
            TextCodec::Other => None,
        }
    }
}

/// A `readline` limit of `limit` characters of UTF-8 text, as a limit in
/// bytes of `rest`: `None` (no limit yet) while `rest` holds fewer whole
/// characters than that, so that the line's end or the next block decides.
fn utf8_limit(rest: &[u8], limit: Option<usize>) -> Option<usize> {
    let want = limit?;
    let (len, count) = utf8_prefix(rest, want);
    (count == want).then_some(len)
}

/// Where a line ends, for [`PyFile::read_line_bytes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineEnd {
    Lf,
    Cr,
    CrLf,
    Universal,
}

/// What [`line_len`] found in the bytes it was given.
enum LineScan {
    /// A whole line of this many bytes, terminator included.
    Line(usize),
    /// No terminator in these bytes.
    Open,
    /// The bytes end in a `\r` that the next byte may complete to `\r\n`.
    OpenAfterCr,
}

/// Find the first line in `buf` under the `end` policy.
fn line_len(buf: &[u8], end: LineEnd) -> LineScan {
    match end {
        LineEnd::Lf => match memchr::memchr(b'\n', buf) {
            Some(i) => LineScan::Line(i + 1),
            None => LineScan::Open,
        },
        LineEnd::Cr => match memchr::memchr(b'\r', buf) {
            Some(i) => LineScan::Line(i + 1),
            None => LineScan::Open,
        },
        LineEnd::CrLf => match memchr::memmem::find(buf, b"\r\n") {
            Some(i) => LineScan::Line(i + 2),
            None => LineScan::Open,
        },
        LineEnd::Universal => match memchr::memchr2(b'\r', b'\n', buf) {
            None => LineScan::Open,
            Some(i) if buf[i] == b'\n' => LineScan::Line(i + 1),
            Some(i) => match buf.get(i + 1) {
                Some(b'\n') => LineScan::Line(i + 2),
                Some(_) => LineScan::Line(i + 1),
                None => LineScan::OpenAfterCr,
            },
        },
    }
}

/// How many of the bytes in `buf` the next `readline(limit)` hands out, or
/// `None` if that takes bytes the stream hasn't supplied yet. A limit counts
/// bytes, and stops a line short; a `\r\n` the limit would split after the
/// `\r` stays whole in universal mode, as the newline decoder holds a `\r`
/// back until the next byte settles it.
fn line_take(buf: &[u8], end: LineEnd, limit: Option<usize>) -> Option<usize> {
    let cut = limit.unwrap_or(usize::MAX);
    match line_len(buf, end) {
        LineScan::Line(n) => {
            let whole = n <= cut
                || (n >= 2 && n == cut + 1 && end == LineEnd::Universal && buf[n - 2] == b'\r');
            Some(if whole { n } else { cut })
        }
        LineScan::Open => (buf.len() >= cut).then_some(cut),
        LineScan::OpenAfterCr => (buf.len() > cut).then_some(cut),
    }
}

/// Faithful incremental text-decode state for a text stream whose codec
/// demands CPython's `TextIOWrapper` incremental machinery (its one-shot
/// `decode` is `None` — a custom incremental-only codec, e.g. test_io's
/// `test_decoder`). The common stateless codecs (utf-8/ascii/latin-1/
/// euc_jp/…) keep the fast one-shot path and never allocate this.
///
/// Mirrors the `_decoder`/`_decoded_chars`/`_snapshot`/`_b2cratio`
/// ADT in `_pyio.TextIOWrapper`: the decoder is driven a chunk at a
/// time, decoded characters are buffered here until the client consumes
/// them, and `_snapshot = (dec_flags, next_input)` records a point where
/// the decoder's input buffer was empty so `tell()`/`seek()` can pack and
/// replay an opaque cookie.
#[derive(Debug)]
pub struct TextIncr {
    /// The (newline-wrapped) Python `IncrementalDecoder` instance.
    pub decoder: Object,
    /// Decoded characters buffered from the last chunk (`_decoded_chars`),
    /// held as a `char` vector so the `_get_decoded_chars(n)` ADT can slice
    /// by *character* count exactly like CPython.
    pub decoded: Vec<char>,
    /// How many of [`TextIncr::decoded`] characters have been handed to the
    /// client (`_decoded_chars_used`).
    pub decoded_used: usize,
    /// `(_snapshot)` — the decoder flags and the not-yet-decoded input
    /// bytes at the last empty-buffer snapshot point. `None` until the
    /// first chunk is read.
    pub snapshot: Option<(Object, Vec<u8>)>,
    /// Running bytes-to-chars ratio used to seed the `tell()` decoder walk
    /// (`_b2cratio`).
    pub b2cratio: f64,
}

// --- Reentrant interpreter bridge for the incremental text-decode path -----
//
// The incremental `TextIOWrapper` machinery drives a *Python* decoder object
// (its `decode`/`getstate`/`setstate`/`reset` methods) and reaches for the
// frozen `codecs`/`_io` modules. Like the rest of `object.rs`'s reentrant
// callbacks (`current_interp_hash`, the `__repr__` bridge), these borrow the
// thread's published interpreter pointer.

fn pf_with_interp<T>(
    f: impl FnOnce(&mut crate::Interpreter) -> Result<T, RuntimeError>,
) -> Result<T, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| value_error("no running interpreter for text decode"))?;
    // SAFETY: published by the enclosing VM frame on this thread; the GIL keeps
    // the reentrant access exclusive (same contract as `current_interp_hash`).
    let interp = unsafe { &mut *ptr };
    f(interp)
}

/// Call `<module>.<func>(*args)` through the running interpreter.
fn pf_mod_call(module: &str, func: &str, args: &[Object]) -> Result<Object, RuntimeError> {
    pf_with_interp(|interp| {
        let m = interp.import_path(module)?;
        let f = interp.load_attr_public(&m, func)?;
        interp.call_object(f, args, &[])
    })
}

/// Call a plain callable `callable(*args)`.
fn pf_call_value(callable: &Object, args: &[Object]) -> Result<Object, RuntimeError> {
    pf_with_interp(|interp| interp.call_object(callable.clone(), args, &[]))
}

/// Call `obj.<name>(*args)` (a bound method) through the running interpreter.
fn pf_call_method(obj: &Object, name: &str, args: &[Object]) -> Result<Object, RuntimeError> {
    pf_with_interp(|interp| {
        let m = interp.load_attr_public(obj, name)?;
        interp.call_object(m, args, &[])
    })
}

/// Split a decoder `getstate()` result `(bytes, flags)` into its parts.
fn decoder_state_parts(state: &Object) -> Result<(Vec<u8>, Object), RuntimeError> {
    if let Object::Tuple(items) = state {
        if items.len() == 2 {
            let buf = match &items[0] {
                Object::Bytes(b) => b.to_vec(),
                Object::ByteArray(b) => b.borrow().clone(),
                _ => Vec::new(),
            };
            return Ok((buf, items[1].clone()));
        }
    }
    Err(type_error("illegal decoder state"))
}

/// Coerce an int-like `Object` to a `BigInt` (decoder flags / cookie input).
fn obj_to_bigint(o: &Object) -> BigInt {
    match o {
        Object::Int(i) => BigInt::from(*i),
        Object::Long(b) => (**b).clone(),
        Object::Bool(b) => BigInt::from(i64::from(*b)),
        _ => BigInt::from(0),
    }
}

/// Build the `(b'', dec_flags)` tuple a decoder `setstate` expects.
fn make_state_tuple(dec_flags: &BigInt) -> Object {
    Object::new_tuple_array([
        Object::new_bytes(Vec::new()),
        Object::int_from_bigint(dec_flags.clone()),
    ])
}

/// Pack a `TextIOWrapper` cookie, matching CPython's bit layout exactly:
/// `position | (dec_flags<<64) | (bytes_to_feed<<128) | (chars_to_skip<<192)
/// | (need_eof<<256)`.
fn pack_text_cookie(
    position: u64,
    dec_flags: &BigInt,
    bytes_to_feed: u64,
    need_eof: bool,
    chars_to_skip: u64,
) -> Object {
    let mut c = BigInt::from(position);
    c |= dec_flags.clone() << 64usize;
    c |= BigInt::from(bytes_to_feed) << 128usize;
    c |= BigInt::from(chars_to_skip) << 192usize;
    if need_eof {
        c |= BigInt::from(1u64) << 256usize;
    }
    Object::int_from_bigint(c)
}

/// Inverse of [`pack_text_cookie`].
fn unpack_text_cookie(cookie: &BigInt) -> (u64, BigInt, u64, bool, u64) {
    let mask: BigInt = (BigInt::from(1u64) << 64usize) - 1;
    let position = (cookie & &mask).to_u64().unwrap_or(0);
    let rest = cookie >> 64usize;
    let dec_flags = &rest & &mask;
    let rest = rest >> 64usize;
    let bytes_to_feed = (&rest & &mask).to_u64().unwrap_or(0);
    let rest = rest >> 64usize;
    let chars_to_skip = (&rest & &mask).to_u64().unwrap_or(0);
    let rest = rest >> 64usize;
    let need_eof = !(&rest & &mask).is_zero();
    (position, dec_flags, bytes_to_feed, need_eof, chars_to_skip)
}

pub struct PyFile {
    pub name: std::borrow::Cow<'static, str>,
    pub mode: std::borrow::Cow<'static, str>,
    pub binary: bool,
    /// The faithful CPython io layer this stream presents (`type()` and
    /// `isinstance` identity); see [`IoKind`].
    pub io_kind: crate::sync::Cell<IoKind>,
    pub backend: RefCell<FileBackend>,
    pub closed: RefCell<bool>,
    /// Text-mode codec (`open(..., encoding=...)`); `None` means the
    /// UTF-8 default.
    pub encoding: RefCell<Option<String>>,
    /// The *verbatim* `encoding=` spelling for `.encoding` reporting.
    /// CPython echoes the caller's string back exactly (`open(...,
    /// encoding='utf-8').encoding == 'utf-8'`, test_tempfile
    /// SpooledTemporaryFile), while [`Self::encoding`] collapses UTF-8
    /// spellings to `None` for the codec fast path. `None` here means no
    /// explicit encoding — report the locale codeset.
    pub encoding_name: RefCell<Option<String>>,
    /// Text-mode error handler (`open(..., errors=...)`); `None` → "strict".
    pub errors: RefCell<Option<String>>,
    /// Text-mode newline policy (`open(..., newline=...)`). A `None` field
    /// value selects CPython's universal-newline default: `\r\n`/`\r`→`\n`
    /// on read and `\n`→`os.linesep` on write. `Some("")` disables all
    /// translation; `Some("\n"|"\r"|"\r\n")` pins an explicit line ending
    /// (`\n`→that ending on write; no input translation).
    pub newline: RefCell<Option<String>>,
    /// Python-visible `name` override. Files opened from a descriptor
    /// start out named by their fd integer; `tempfile` (and user code)
    /// reassign `f.name` to the real path — or, for an anonymous temp file,
    /// back to the integer fd. Stored as an arbitrary object so the override
    /// faithfully round-trips `str`, `bytes`, and `int` (CPython's `FileIO`
    /// exposes a plain writable `name`). The Rust-internal `name` (used for
    /// error messages, etc.) stays put.
    pub name_override: RefCell<Option<Object>>,
    /// The file was opened with a `bytes`/`bytearray` filename, so the
    /// Python-visible `f.name` must read back as `bytes` (CPython keeps the
    /// original object type).
    pub name_is_bytes: crate::sync::Cell<bool>,
    /// The file was opened directly from an integer file descriptor
    /// (`open(fd)`), so — absent a later override — `f.name` must read back as
    /// that `int`, exactly like CPython's `FileIO` (`test_int_name_attribute`).
    pub name_is_fd: crate::sync::Cell<bool>,
    /// The stream has no filesystem name (`io.BytesIO`/`io.StringIO`): reading
    /// `f.name` raises `AttributeError`, like CPython's in-memory streams.
    pub no_name: crate::sync::Cell<bool>,
    /// An in-memory text buffer (`io.StringIO`) received *bridged* lone
    /// surrogates (PUA window, see `builtins::BRIDGE_BASE`) via `write()`
    /// or its initial value. Read paths un-bridge only when set, so a
    /// genuine plane-16 PUA character (U+10F800..U+10FFFF) written to a
    /// surrogate-free buffer round-trips verbatim
    /// (test_capi.test_file `test_pyfile_writestring`).
    pub mem_bridged: crate::sync::Cell<bool>,
    /// CPython `FileIO(fd, closefd=...)`: when `false`, closing the stream
    /// must *not* close the wrapped OS descriptor (the caller still owns it —
    /// e.g. wrapping `sys.stdin`'s fd). Defaults to `true`.
    pub closefd: crate::sync::Cell<bool>,
    /// Per-instance attribute store (CPython's file objects carry a
    /// `__dict__`). Lets user code monkeypatch methods/attributes on a live
    /// stream — e.g. `bio.seekable = lambda: False` (test_bz2 `testSeekable`).
    /// Empty by default (no allocation); checked after the fixed data
    /// attributes but before native methods, so it shadows methods like
    /// CPython's non-data-descriptor instance-dict rule.
    pub extra_attrs: RefCell<Vec<(String, Object)>>,
    /// Memoised binary underlayer for a *text* standard stream (`f.buffer`).
    /// CPython exposes a single, stable `sys.stdin.buffer` object: repeated
    /// accesses return the *same* `BufferedReader`, so identity/`==` holds
    /// (argparse's `FileType('-')` round-trips it). Minted lazily on first
    /// `.buffer` access; `None` until then and for streams that are their own
    /// buffer.
    pub binary_buffer_cache: RefCell<Option<Object>>,
    /// The last `BytesIO.getvalue()` result, handed out again while the
    /// buffer is unchanged (CPython shares its bytes object the same way).
    /// Every write, truncate, re-init, `__setstate__` and `getbuffer()`
    /// clears it; see [`Self::mem_changed`].
    pub mem_value: RefCell<Option<SharedSlice<u8>>>,
    /// Observed line endings, as CPython's `IncrementalNewlineDecoder` tracks
    /// them for the text-mode `.newlines` attribute. Bit flags: `1`=`\r`,
    /// `2`=`\n`, `4`=`\r\n`. Updated on every text-mode read (regardless of the
    /// `newline=` translation policy); `0` reads back as `None`.
    pub seennl: crate::sync::Cell<u8>,
    /// Pending bytes for a binary [`IoKind::BufferedWriter`] over a real
    /// descriptor: CPython's `BufferedWriter` holds writes in a Python-level
    /// buffer until it fills, an explicit `flush()`, or `close()` — *not*
    /// `fileno()`. This is what lets `os.close(f.fileno())` discard unflushed
    /// data (`test_subprocess.test_bufsize_equal_one_binary_mode`) and a
    /// large buffered write surface its `BrokenPipeError` only at flush
    /// (`test_broken_pipe_cleanup`). Empty for every other stream kind.
    pub write_buf: RefCell<Vec<u8>>,
    /// Whether a text stream pushes its buffer out at every line end
    /// (CPython's `line_buffering`): `open(..., buffering=1)`, or a stream on
    /// a terminal. [`LINE_BUFFER_UNDECIDED`] until the first write asks, since
    /// only `open()` knows the `buffering` argument and every other
    /// constructor wants the terminal check.
    pub line_buffering: crate::sync::Cell<u8>,
    /// The address this stream is listed under in [`PENDING_WRITERS`], or
    /// zero when it isn't listed.
    write_listed: crate::sync::Cell<usize>,
    /// How this text stream's configuration lets text through, worked out by
    /// [`PyFile::text_plan`] and dropped whenever the encoding, error
    /// handler, newline mode or io layer changes.
    text_plan: crate::sync::Cell<u16>,
    /// The buffer-full threshold for [`PyFile::write_buf`] (`open(...,
    /// buffering=N)`; `DEFAULT_BUFFER_SIZE` otherwise).
    pub buf_size: crate::sync::Cell<usize>,
    /// BOM-once bookkeeping for a text stream using a BOM-prefixing codec
    /// (`utf-16`/`utf-32`/`utf-8-sig`): `true` while the encoder is at the
    /// start of the stream and the next write must emit the BOM. Cleared by the
    /// first write (and re-set by `seek(0)`), so the BOM is written exactly once
    /// — CPython's `encoding_start_of_stream` (`test_io` BOM/seek cases).
    pub text_start_of_stream: crate::sync::Cell<bool>,
    /// CPython `TextIOWrapper`'s `telling` flag. `next(f)` / `for line in f`
    /// drives `__next__`, which disables `tell()` (it would otherwise have to
    /// unwind the readahead snapshot): `tell()` raises
    /// `OSError("telling position disabled by next() call")` until the iterator
    /// is exhausted or an explicit `seek()` re-enables it. Text streams only —
    /// a binary stream's `tell()` stays live during iteration
    /// (`test_io.test_telling`). Defaults to `true`.
    pub telling: crate::sync::Cell<bool>,
    /// Tri-state gate for the faithful incremental text-decode path:
    /// `None` = undecided (compute on first text read), `Some(false)` =
    /// the codec has a one-shot `decode` so the fast path is used,
    /// `Some(true)` = the codec is incremental-only and reads/seeks route
    /// through [`PyFile::text_incr`]. Decided once and cached so the hot
    /// read path never re-probes `codecs.lookup`.
    pub text_incr_gate: crate::sync::Cell<Option<bool>>,
    /// Lazily-built incremental decoder + cookie state (see [`TextIncr`]).
    /// `None` until the incremental path activates.
    pub text_incr: RefCell<Option<TextIncr>>,
    /// CPython `FileIO._blksize`: the filesystem's preferred block size,
    /// captured from `fstat` at open time (falling back to
    /// `io.DEFAULT_BUFFER_SIZE` when the stat has no useful `st_blksize`).
    /// `open()` seeds it; other constructors keep the default.
    pub blksize: crate::sync::Cell<i64>,
    /// The class name to render in `repr()` for a `FileIO` *subclass*
    /// instance (CPython's `fileio_repr` prints `Py_TYPE(self)->tp_name`, so
    /// `<TestSubclass name=...>`). `None` renders the base `_io.FileIO`.
    pub repr_class: RefCell<Option<String>>,
    /// Serializes the raw descriptor syscalls (`read`/`write`/`lseek`) this
    /// stream issues with the GIL released. CPython's buffered objects
    /// (`BufferedReader`/`Writer`/`Random`, which `TextIOWrapper` stacks on)
    /// guard every raw op with a per-object lock acquired GIL-free
    /// (`ENTER_BUFFERED`), so two threads never have a `read(2)` and a
    /// `write(2)` in flight on the same file description at once. Without
    /// that, the kernel's read path can observe the shared offset *before* a
    /// concurrent write publishes its offset advance, letting an iterating
    /// reader steal a just-written byte and desync the offset from EOF
    /// (test_io.test_write_readline_races). `Arc` so the dup-ed `.buffer`
    /// sibling — which shares the OS file description and offset — shares the
    /// lock too.
    pub fd_syscall_lock: FdSyscallLock,
    /// Bytes read ahead of the logical stream position, served back before the
    /// backend on the next read: line reads fill it a block at a time (see
    /// [`PyFile::read_line_bytes`]), so the descriptor's offset runs ahead of
    /// the stream's by [`ReadAhead::pending`] bytes, as it does under
    /// CPython's `BufferedReader`. A seekable descriptor gets the bytes back
    /// (an `lseek` over them) before anything but a line read looks at the
    /// offset; a pipe can't take them back, so there they stay parked until a
    /// read consumes them (test_file_eintr.test_readlines: SIGINT splits the
    /// pipe read between `\r` and `\n`).
    pub read_ahead: RefCell<ReadAhead>,
}

/// A stream's [`PyFile::fd_syscall_lock`], made at its first use: an
/// in-memory stream (`io.BytesIO()`, `io.StringIO()`) never issues a
/// descriptor syscall, so it never pays for the shared allocation.
#[derive(Default, Debug)]
pub struct FdSyscallLock(std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<()>>>);

impl FdSyscallLock {
    /// The same lock, for a sibling stream over the same file description.
    pub fn share(&self) -> Self {
        let cell = std::sync::OnceLock::new();
        let _ = cell.set(self.0.get_or_init(Default::default).clone());
        Self(cell)
    }
}

impl std::ops::Deref for FdSyscallLock {
    type Target = std::sync::Mutex<()>;
    fn deref(&self) -> &std::sync::Mutex<()> {
        self.0.get_or_init(Default::default)
    }
}

impl PyFile {
    pub fn new(
        name: impl Into<std::borrow::Cow<'static, str>>,
        mode: impl Into<std::borrow::Cow<'static, str>>,
        backend: FileBackend,
    ) -> Self {
        let mode_s = mode.into();
        let binary = mode_s.contains('b');
        let io_kind = IoKind::from_mode(&mode_s);
        Self {
            name: name.into(),
            mode: mode_s,
            binary,
            io_kind: crate::sync::Cell::new(io_kind),
            backend: RefCell::new(backend),
            closed: RefCell::new(false),
            encoding: RefCell::new(None),
            encoding_name: RefCell::new(None),
            errors: RefCell::new(None),
            newline: RefCell::new(None),
            name_override: RefCell::new(None),
            name_is_bytes: crate::sync::Cell::new(false),
            name_is_fd: crate::sync::Cell::new(false),
            no_name: crate::sync::Cell::new(false),
            mem_bridged: crate::sync::Cell::new(false),
            closefd: crate::sync::Cell::new(true),
            extra_attrs: RefCell::new(Vec::new()),
            binary_buffer_cache: RefCell::new(None),
            mem_value: RefCell::new(None),
            seennl: crate::sync::Cell::new(0),
            write_buf: RefCell::new(Vec::new()),
            line_buffering: crate::sync::Cell::new(LINE_BUFFER_UNDECIDED),
            write_listed: crate::sync::Cell::new(0),
            text_plan: crate::sync::Cell::new(TextPlan::UNKNOWN),
            buf_size: crate::sync::Cell::new(DEFAULT_BUFFER_SIZE),
            text_start_of_stream: crate::sync::Cell::new(true),
            telling: crate::sync::Cell::new(true),
            text_incr_gate: crate::sync::Cell::new(None),
            text_incr: RefCell::new(None),
            blksize: crate::sync::Cell::new(DEFAULT_BUFFER_SIZE as i64),
            repr_class: RefCell::new(None),
            fd_syscall_lock: FdSyscallLock::default(),
            read_ahead: RefCell::new(ReadAhead::default()),
        }
    }

    /// Whether writes are held in [`PyFile::write_buf`] rather than going
    /// straight to the OS: every stream over a real descriptor but a raw
    /// `FileIO`, as in CPython, where `open()` puts a `BufferedWriter` or
    /// `BufferedRandom` under everything else. In-memory streams are their
    /// own buffer.
    pub fn is_write_buffered(&self) -> bool {
        self.io_kind.get() != IoKind::Raw && matches!(&*self.backend.borrow(), FileBackend::Disk(_))
    }

    /// What this text stream's `.buffer` sibling holds: bytes written but not
    /// flushed, and bytes read ahead. `None` when no sibling was minted.
    fn sibling_offsets(&self) -> Option<(usize, usize)> {
        match self.binary_buffer_cache.borrow().as_ref() {
            Some(Object::File(buf)) => Some((
                buf.write_buf.borrow().len(),
                buf.read_ahead.borrow().pending(),
            )),
            _ => None,
        }
    }

    /// Take this stream off [`PENDING_WRITERS`]: its buffer is empty, or the
    /// stream is going away.
    fn unlist_writer(&self) {
        let addr = self.write_listed.replace(0);
        if addr != 0 {
            let mut listed = pending_writers();
            if let Some(i) = listed.iter().rposition(|&a| a == addr) {
                listed.swap_remove(i);
            }
        }
    }

    /// Whether this text stream's buffer goes out at every line end. Decided
    /// at the first write unless `open()` or `reconfigure()` said.
    fn is_line_buffered(&self) -> bool {
        match self.line_buffering.get() {
            LINE_BUFFER_UNDECIDED => {
                let line = self.isatty();
                self.line_buffering.set(if line {
                    LINE_BUFFER_ON
                } else {
                    LINE_BUFFER_OFF
                });
                line
            }
            state => state == LINE_BUFFER_ON,
        }
    }

    /// Whether `open(..., buffering=1)` or `reconfigure()` turned line
    /// buffering on: what the `line_buffering` attribute reports.
    pub fn line_buffering_set(&self) -> bool {
        self.line_buffering.get() == LINE_BUFFER_ON && !self.isatty()
            || self
                .get_extra_attr("line_buffering")
                .is_some_and(|v| v.is_truthy())
    }

    /// Set CPython's `line_buffering` for this text stream.
    pub fn set_line_buffering(&self, on: bool) {
        self.line_buffering
            .set(if on { LINE_BUFFER_ON } else { LINE_BUFFER_OFF });
        // (Every writer of standard output shares one buffer, `print` too.)
        if matches!(&*self.backend.borrow(), FileBackend::Stdout(_)) {
            crate::vm_singletons::set_host_stdout_lines(on);
        }
    }

    /// Flush the pending [`PyFile::write_buf`] to the backing descriptor.
    /// Drains the buffer first so a failed write (e.g. `EPIPE` to a child
    /// that already exited) leaves nothing to re-flush, then surfaces the
    /// error like CPython's `BufferedWriter._flush_unlocked`.
    pub fn flush_write_buf(&self) -> Result<(), RuntimeError> {
        // A text stream's `.buffer` is the layer under it in CPython: what was
        // written there reaches the descriptor before anything the text layer
        // still holds, and before the text layer reads or seeks. Here the two
        // are siblings over one file description, so settle the sibling
        // first; every operation of this stream that touches the descriptor
        // passes through this flush.
        if let Some((pending, ahead)) = self.sibling_offsets() {
            if pending != 0 || ahead != 0 {
                let sibling = self.binary_buffer_cache.borrow().clone();
                if let Some(Object::File(buf)) = sibling {
                    buf.flush_write_buf()?;
                    buf.rewind_read_ahead();
                }
            }
        }
        // `pending` is mutated only on the Unix drain path below; off Unix it is
        // write-only-once, so suppress the spurious `unused_mut` there.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut pending = {
            let mut wb = self.write_buf.borrow_mut();
            if wb.is_empty() {
                return Ok(());
            }
            std::mem::take(&mut *wb)
        };
        // On Unix, drain to the descriptor through the PEP 475-aware loop:
        // snapshot the raw fd under a *short* borrow, release it, then do the
        // (possibly blocking, GIL-released) write. Holding `backend` across the
        // write would deadlock a signal handler that touches the same file, and
        // `write_all` would silently retry `EINTR` — never letting a `SIGALRM`
        // handler raise — which is the `test_interrupted_write_buffered` hang.
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let raw_fd = match &*self.backend.borrow() {
                FileBackend::Disk(f) => Some(f.as_raw_fd()),
                _ => None,
            };
            if let Some(fd) = raw_fd {
                let res = write_drain_fd_intr(fd, &mut pending, &self.fd_syscall_lock);
                // A partial / would-block flush (or a signal-handler raise)
                // leaves the unwritten remainder in `pending`; put it back into
                // `write_buf` so it isn't lost and a later flush can finish it.
                // Re-prepend it ahead of any bytes a reentrant `write()` staged
                // while the GIL was released during the drain.
                if !pending.is_empty() {
                    let mut wb = self.write_buf.borrow_mut();
                    if wb.is_empty() {
                        *wb = pending;
                    } else {
                        pending.extend_from_slice(&wb);
                        *wb = pending;
                    }
                } else if self.write_buf.borrow().is_empty() {
                    self.unlist_writer();
                }
                return res;
            }
        }
        let mut backend = self.backend.borrow_mut();
        if let FileBackend::Disk(f) = &mut *backend {
            use std::io::Write;
            f.write_all(&pending)
                .map_err(|e| crate::error::io_error_to_py(&e))?;
        }
        Ok(())
    }

    /// `close()` that first flushes the write buffer, mirroring `_pyio`'s
    /// `try: self.flush() finally: self.raw.close()`: the descriptor is
    /// always released, but a flush error (a broken pipe) still propagates.
    pub fn close_with_flush(&self) -> Result<(), RuntimeError> {
        if *self.closed.borrow() {
            return Ok(());
        }
        // A standard stream flushes its shared sink too: `with sys.stdout:`
        // around a pipe whose reader left raises `BrokenPipeError` here, as
        // CPython's `TextIOWrapper.close` does.
        let std_stream = matches!(
            &*self.backend.borrow(),
            FileBackend::Stdout(_) | FileBackend::Stderr(_)
        );
        let flush_res = if std_stream {
            self.flush()
        } else {
            self.flush_write_buf()
        };
        // `close(2)` can itself fail — CPython's `FileIO.close` raises
        // `OSError(EBADF)` when the descriptor was already closed out from
        // under the object (`os.close(f.fileno())`; test_fileio
        // `testErrnoOnClose`). The object still transitions to closed.
        let close_res = self.close_report();
        flush_res?;
        close_res.map_err(|e| crate::error::io_error_to_py(&e))
    }

    /// Read a monkeypatched per-instance attribute, if set.
    pub fn get_extra_attr(&self, name: &str) -> Option<Object> {
        self.extra_attrs
            .borrow()
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    /// Set a per-instance attribute (insert or overwrite).
    pub fn set_extra_attr(&self, name: &str, value: Object) {
        let mut attrs = self.extra_attrs.borrow_mut();
        if let Some(slot) = attrs.iter_mut().find(|(k, _)| k == name) {
            slot.1 = value;
        } else {
            attrs.push((name.to_owned(), value));
        }
    }

    /// Delete a per-instance attribute (`del f.attr`); returns whether the
    /// name was present. CPython's file objects carry a `__dict__`, so an
    /// attribute set via `setattr` is removable again — `test.support.swap_attr`
    /// relies on `delattr` succeeding (or raising `AttributeError`, never
    /// `TypeError`) when restoring a monkeypatched method/`name`.
    pub fn delete_extra_attr(&self, name: &str) -> bool {
        let mut attrs = self.extra_attrs.borrow_mut();
        if let Some(pos) = attrs.iter().position(|(k, _)| k == name) {
            attrs.remove(pos);
            true
        } else {
            false
        }
    }

    /// Remove a user-assigned `f.name` override (`del f.name`); returns whether
    /// an override was present. Only the *user* override is cleared — a real
    /// `FileIO`'s intrinsic path/fd name is not user-deletable (CPython's
    /// `FileIO.name` getset has no deleter), so this leaves intrinsic names in
    /// place and the caller raises `AttributeError`.
    pub fn clear_name_override(&self) -> bool {
        let had = self.name_override.borrow().is_some();
        *self.name_override.borrow_mut() = None;
        had
    }

    /// Reassign the Python-visible `name` (`f.name = ...`). Accepts any
    /// object so an fd integer round-trips faithfully (CPython's `tempfile`
    /// rewrites `raw.name` to the fd for anonymous temp files).
    pub fn set_name(&self, name: Object) {
        *self.name_override.borrow_mut() = Some(name);
    }

    /// Override the presented io layer (`io.FileIO(fd)` → `Raw`,
    /// `io.BytesIO()` → `BytesIO`, `open(..., buffering=0)` → `Raw`).
    pub fn set_io_kind(&self, kind: IoKind) {
        self.io_kind.set(kind);
        self.text_plan.set(TextPlan::UNKNOWN);
    }

    /// Forget what [`PyFile::text_plan`] worked out: the stream's text
    /// configuration is changing.
    pub fn text_config_changed(&self) {
        self.text_plan.set(TextPlan::UNKNOWN);
    }

    /// The Python-visible `name` *object*: `str` normally, `bytes` when the
    /// file was opened with a bytes filename, or `None` for in-memory streams
    /// (where the caller raises `AttributeError`). A user-set override always
    /// wins and is returned as `str`.
    pub fn name_obj(&self) -> Option<Object> {
        if let Some(n) = self.name_override.borrow().clone() {
            return Some(n);
        }
        if self.no_name.get() {
            return None;
        }
        if self.name_is_fd.get() {
            // Opened from a bare fd: `name` is the integer descriptor.
            if let Ok(fd) = self.name.parse::<i64>() {
                return Some(Object::Int(fd));
            }
        }
        if self.name_is_bytes.get() {
            Some(Object::new_bytes(self.name.as_bytes()))
        } else {
            Some(Object::from_str(self.name.clone()))
        }
    }

    /// The binary underlayer exposed as `f.buffer` / `f.raw`. CPython's
    /// `sys.stdin` is a text `TextIOWrapper` whose `.buffer` is a *distinct*
    /// binary `BufferedReader`; collapsing them onto one text-mode object made
    /// `sys.stdin.buffer.read()` hand back `str`. For a text-mode standard
    /// input we therefore mint a binary view over the same backend (stdin is a
    /// process-global resource, so sharing the fd is correct). Every other
    /// stream already round-trips raw bytes through `read`/`write`, so it can
    /// serve as its own buffer — signalled here by returning `None`.
    pub fn binary_buffer(&self) -> Option<Object> {
        if self.binary {
            return None;
        }
        // A stable, memoised object: CPython's `sys.stdin.buffer` is the same
        // `BufferedReader` every access (so `buf is sys.stdin.buffer` and
        // argparse's `FileType('rb')('-')` round-trip hold). Mint once, cache.
        if let Some(buf) = self.binary_buffer_cache.borrow().as_ref() {
            return Some(buf.clone());
        }
        // `sys.stdin/stdout/stderr.buffer` is the underlying *binary* stream
        // sharing the same OS sink/source, so `print` (text) and
        // `sys.stdout.buffer.write(b"...")` (raw bytes, e.g. `python -m
        // base64`/`gzip`) both reach the same descriptor.
        let backend = self.backend.borrow();
        let buf = match &*backend {
            FileBackend::Stdin => Some(Object::File(Rc::new(PyFile::new(
                "<stdin>",
                "rb",
                FileBackend::Stdin,
            )))),
            FileBackend::Stdout(w) => Some(Object::File(Rc::new(PyFile::new(
                "<stdout>",
                "wb",
                FileBackend::Stdout(w.clone()),
            )))),
            FileBackend::Stderr(w) => Some(Object::File(Rc::new(PyFile::new(
                "<stderr>",
                "wb",
                FileBackend::Stderr(w.clone()),
            )))),
            // A *text* disk file (CPython's `TextIOWrapper`) exposes its binary
            // underlayer (`BufferedRandom`). We collapse the buffer/raw layers
            // into one `PyFile`, so mint a binary sibling over a `dup`-ed
            // descriptor: a duplicated fd shares the OS file *description*, so
            // the two stay in lock-step on the seek offset (which is what
            // `SpooledTemporaryFile.rollover`'s `buffer.write` + `seek` relies
            // on). `try_clone` failing simply means no `.buffer`.
            FileBackend::Disk(file) => file.try_clone().ok().map(|dup| {
                let mut binmode = self.mode.replace('t', "");
                if !binmode.contains('b') {
                    binmode.push('b');
                }
                let mut bf = PyFile::new(self.name.clone(), binmode, FileBackend::Disk(dup));
                // The dup-ed descriptor shares the OS file *description* —
                // and thus the seek offset — with this stream, so raw
                // syscalls on either object must serialize on one lock.
                bf.fd_syscall_lock = self.fd_syscall_lock.share();
                if let Some(n) = self.name_override.borrow().as_ref() {
                    *bf.name_override.borrow_mut() = Some(n.clone());
                }
                bf.name_is_bytes.set(self.name_is_bytes.get());
                // `f.buffer.raw.closefd` must report the same ownership flag as
                // the text wrapper it came from (`test_io.test_closefd_attr`):
                // a stream opened `open(fd, ..., closefd=False)` does not own
                // its descriptor.
                bf.closefd.set(self.closefd.get());
                bf.name_is_fd.set(self.name_is_fd.get());
                Object::File(Rc::new(bf))
            }),
            _ => None,
        };
        if let Some(b) = &buf {
            *self.binary_buffer_cache.borrow_mut() = Some(b.clone());
        }
        buf
    }

    /// The stream's `mode` attribute as CPython reports it. A binary stream
    /// (CPython `FileIO`/`Buffered*`) normalises to canonical form, so
    /// `open(p, 'w+b').mode == 'rb+'` and `open(p, 'wb').mode == 'wb'`. A text
    /// stream (`TextIOWrapper`) reports the mode string it was opened with.
    pub fn reported_mode(&self) -> String {
        if !self.binary {
            return self.mode.to_string();
        }
        let m = &self.mode;
        let created = m.contains('x');
        let appending = m.contains('a');
        let plus = m.contains('+');
        let readable = m.contains('r') || plus;
        let writable = m.contains('w') || appending || created || plus;
        if created {
            if readable {
                "xb+"
            } else {
                "xb"
            }
        } else if appending {
            if readable {
                "ab+"
            } else {
                "ab"
            }
        } else if readable {
            if writable {
                "rb+"
            } else {
                "rb"
            }
        } else {
            "wb"
        }
        .to_string()
    }

    /// The CPython `tp_repr` string for this stream — the `<_io.… >` form keyed
    /// on the presented io layer ([`IoKind`]). Shared by [`Object::repr`] and
    /// the unclosed-file `ResourceWarning` emitted from [`Drop`], so the two
    /// render byte-identically (`test_io.test_warn_on_dealloc` checks that the
    /// pre-drop `repr(f)` is a substring of the warning message). `self_addr`
    /// supplies the object address for the in-memory (`BytesIO`/`StringIO`)
    /// variants that render `at 0x…`; OS-backed streams ignore it.
    pub fn repr_with_addr(&self, self_addr: usize) -> String {
        match self.io_kind.get() {
            IoKind::BytesIO => format!("<_io.BytesIO object at 0x{self_addr:x}>"),
            IoKind::StringIO => format!("<_io.StringIO object at 0x{self_addr:x}>"),
            kind => {
                // A `FileIO` subclass instance renders its own class name
                // (CPython prints `Py_TYPE(self)->tp_name`).
                let cls: String = self
                    .repr_class
                    .borrow()
                    .clone()
                    .unwrap_or_else(|| "_io.FileIO".to_owned());
                // CPython's `fileio_repr`: a closed raw file (fd < 0) prints
                // no name/mode at all (test_fileio `testRepr`).
                if kind == IoKind::Raw && self.is_closed() {
                    return format!("<{cls} [closed]>");
                }
                // CPython's `fileio_repr`/`textiowrapper_repr` guard the
                // `name` render with `Py_ReprEnter`: a `name` that leads back
                // to this stream raises RuntimeError instead of recursing
                // (test_fileio `testRecursiveRepr`). Infallible context, so
                // the error is parked for the fallible repr boundary.
                if !repr_enter(self_addr) {
                    stash_repr_error(crate::error::runtime_error(
                        "reentrant call inside _io stream __repr__".to_owned(),
                    ));
                    return "<...>".to_owned();
                }
                // A raw file whose `name` was deleted (`del f.name`) falls
                // back to `fd=N` (CPython keeps `name` in the instance dict;
                // `fileio_repr` catches the AttributeError and prints the fd).
                let deleted_name = kind == IoKind::Raw && self.name_obj().is_none();
                let name = self
                    .name_obj()
                    .map(|o| o.repr())
                    .unwrap_or_else(|| format!("'{}'", self.name));
                repr_leave();
                match kind {
                    IoKind::Raw if deleted_name => format!(
                        "<{} fd={} mode='{}' closefd={}>",
                        cls,
                        self.fileno().unwrap_or(-1),
                        self.reported_mode(),
                        if self.closefd.get() { "True" } else { "False" }
                    ),
                    IoKind::Raw => format!(
                        "<{} name={} mode='{}' closefd={}>",
                        cls,
                        name,
                        self.reported_mode(),
                        if self.closefd.get() { "True" } else { "False" }
                    ),
                    IoKind::BufferedReader => format!("<_io.BufferedReader name={name}>"),
                    IoKind::BufferedWriter => format!("<_io.BufferedWriter name={name}>"),
                    IoKind::BufferedRandom => format!("<_io.BufferedRandom name={name}>"),
                    _ => {
                        // Echo the caller's exact `encoding=` spelling, as
                        // CPython's TextIOWrapper repr does.
                        let enc = self
                            .encoding_name
                            .borrow()
                            .clone()
                            .unwrap_or_else(|| "utf-8".to_owned());
                        format!(
                            "<_io.TextIOWrapper name={} mode='{}' encoding='{}'>",
                            name, self.mode, enc
                        )
                    }
                }
            }
        }
    }

    /// Whether this stream is an in-memory `BytesIO`/`StringIO` buffer rather
    /// than a real disk file or standard stream. CPython's in-memory streams
    /// do not carry the `mode`/`name` attributes that OS-backed file objects
    /// do, so callers gate those attributes on this.
    pub fn is_memory(&self) -> bool {
        let memory = |b: &FileBackend| {
            matches!(
                b,
                FileBackend::MemBytes { .. } | FileBackend::MemText { .. }
            )
        };
        // SAFETY: the variant is read and the view dropped at once.
        if let Some(b) = unsafe { self.backend.peek() } {
            return memory(b);
        }
        memory(&self.backend.borrow())
    }

    /// Whether the stream is attached to a terminal (`f.isatty()`). The
    /// standard streams defer to the real process handles (so a piped or
    /// redirected `sys.stdin` reports `False`); in-memory `BytesIO`/
    /// `StringIO` buffers are never ttys.
    pub fn isatty(&self) -> bool {
        use std::io::IsTerminal;
        match &*self.backend.borrow() {
            FileBackend::Disk(f) => f.is_terminal(),
            FileBackend::Stdin => std::io::stdin().is_terminal(),
            FileBackend::Stdout(_) => std::io::stdout().is_terminal(),
            FileBackend::Stderr(_) => std::io::stderr().is_terminal(),
            FileBackend::MemBytes { .. } | FileBackend::MemText { .. } => false,
        }
    }

    /// `f.fileno()` — the underlying OS file descriptor. Disk files expose
    /// their real fd; the standard streams report 0/1/2; in-memory
    /// `BytesIO`/`StringIO` have no descriptor and return `None` (the caller
    /// raises `io.UnsupportedOperation`). Mirrors `io.IOBase.fileno`.
    pub fn fileno(&self) -> Option<i64> {
        match &*self.backend.borrow() {
            #[cfg(unix)]
            FileBackend::Disk(f) => {
                use std::os::unix::io::AsRawFd;
                Some(i64::from(f.as_raw_fd()))
            }
            #[cfg(windows)]
            FileBackend::Disk(f) => {
                // RFC 0063: the CRT fd model. Python-visible descriptors on
                // Windows are CRT fds (CPython opens through `_wopen` and
                // exposes the fd), never raw HANDLEs — `msvcrt.get_osfhandle
                // (f.fileno())`, `os.fstat(f.fileno())`, and `mmap(f.fileno())`
                // all consume the CRT domain. The registry mints one fd per
                // handle on first use and transfers handle ownership to it;
                // the close path (below) releases through the fd.
                crate::stdlib::nt_support::fileno_for_disk_file(f)
                    .ok()
                    .map(i64::from)
            }
            #[cfg(not(any(unix, windows)))]
            FileBackend::Disk(_) => None,
            FileBackend::Stdin => Some(0),
            FileBackend::Stdout(_) => Some(1),
            FileBackend::Stderr(_) => Some(2),
            FileBackend::MemBytes { .. } | FileBackend::MemText { .. } => None,
        }
    }

    /// `f.readable()` — whether reads are permitted. Disk files derive it
    /// from the mode (`r`/`+`); the std streams and in-memory buffers
    /// report their fixed capability. Mirrors `io.IOBase.readable`.
    pub fn readable(&self) -> bool {
        match &*self.backend.borrow() {
            FileBackend::Stdin => true,
            FileBackend::Stdout(_) | FileBackend::Stderr(_) => false,
            FileBackend::MemBytes { .. } | FileBackend::MemText { .. } => true,
            FileBackend::Disk(_) => self.mode.bytes().any(|b| b == b'r' || b == b'+'),
        }
    }

    /// `f.writable()` — whether writes are permitted.
    pub fn writable(&self) -> bool {
        match &*self.backend.borrow() {
            FileBackend::Stdin => false,
            FileBackend::Stdout(_) | FileBackend::Stderr(_) => true,
            FileBackend::MemBytes { .. } | FileBackend::MemText { .. } => true,
            FileBackend::Disk(_) => self
                .mode
                .bytes()
                .any(|b| matches!(b, b'w' | b'a' | b'x' | b'+')),
        }
    }

    /// `f.seekable()` — in-memory buffers always support random access; a
    /// disk-backed stream is seekable only if the underlying descriptor is
    /// (a regular file is, a pipe/FIFO/socket is not). CPython's `FileIO`
    /// probes this with `lseek(fd, 0, SEEK_CUR)` and treats `ESPIPE` as
    /// "not seekable" (`test_io.test_optional_abilities` over `os.pipe()`).
    pub fn seekable(&self) -> bool {
        match &*self.backend.borrow() {
            FileBackend::MemBytes { .. } | FileBackend::MemText { .. } => true,
            FileBackend::Disk(f) => {
                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd;
                    let fd = f.as_raw_fd();
                    // SEEK_CUR with a zero offset reports the position without
                    // moving it, so this is a side-effect-free probe.
                    unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) >= 0 }
                }
                #[cfg(not(unix))]
                {
                    let _ = f;
                    true
                }
            }
            _ => false,
        }
    }

    /// Set the text-mode codec. UTF-8 spellings collapse to the
    /// `None` fast path.
    pub fn set_encoding(&self, enc: &str) {
        let norm = enc.to_ascii_lowercase().replace(['-', '_'], "");
        *self.encoding_name.borrow_mut() = Some(enc.to_owned());
        *self.encoding.borrow_mut() = if norm == "utf8" {
            None
        } else {
            Some(enc.to_owned())
        };
        self.text_plan.set(TextPlan::UNKNOWN);
    }

    /// Set the text-mode error handler (`open(..., errors=...)`). A
    /// `"strict"` handler keeps the `None` fast path.
    pub fn set_errors(&self, errors: &str) {
        *self.errors.borrow_mut() = if errors == "strict" {
            None
        } else {
            Some(errors.to_owned())
        };
        self.text_plan.set(TextPlan::UNKNOWN);
    }

    /// Set the text-mode newline policy (`open(..., newline=...)`). The
    /// Python value `None` leaves the field unset (universal newlines).
    pub fn set_newline(&self, newline: Option<&str>) {
        *self.newline.borrow_mut() = newline.map(str::to_owned);
        self.text_plan.set(TextPlan::UNKNOWN);
    }

    /// This text stream's [`TextPlan`], worked out on first use. Deciding
    /// whether a codec needs the incremental decoder can run Python code, so
    /// only the general paths call this; the pure steps read the cell.
    fn text_plan(&self) -> TextPlan {
        if let Some(plan) = TextPlan::unpack(self.text_plan.get()) {
            return plan;
        }
        let named = match self.encoding.borrow().as_deref() {
            None => TextCodec::Utf8,
            Some(enc) => match enc.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
                "utf8" => TextCodec::Utf8,
                "latin1" | "iso88591" | "l1" | "8859" | "cp819" => TextCodec::Latin1,
                "ascii" | "usascii" | "646" => TextCodec::Ascii,
                _ => TextCodec::Other,
            },
        };
        // (A codec the plan doesn't serve needn't be asked how it decodes.)
        let codec = if named != TextCodec::Other && self.text_incr_active_gate() {
            TextCodec::Other
        } else {
            named
        };
        let strict = self
            .errors
            .borrow()
            .as_deref()
            .is_none_or(|e| e == "strict");
        let memory = self.io_kind.get() == IoKind::StringIO;
        let (end, translate, write_end) = match self.newline.borrow().as_deref() {
            None if memory => (LineEnd::Universal, false, WriteEnd::Other),
            None if self.writes_crlf() => (LineEnd::Universal, true, WriteEnd::CrLf),
            None => (LineEnd::Universal, true, WriteEnd::AsIs),
            Some("") => (LineEnd::Universal, false, WriteEnd::AsIs),
            Some("\n") => (LineEnd::Lf, false, WriteEnd::AsIs),
            Some("\r") => (LineEnd::Cr, false, WriteEnd::Cr),
            Some("\r\n") => (LineEnd::CrLf, false, WriteEnd::CrLf),
            Some(_) => (LineEnd::Universal, false, WriteEnd::Other),
        };
        let plan = TextPlan {
            codec,
            strict,
            end,
            translate,
            write_end,
        };
        // (The gate above drops the cell when it first decides.)
        self.text_plan.set(plan.pack());
        plan
    }

    /// Whether this open `io.StringIO` has been read to the end of its
    /// text: its `__next__` hands out nothing more (as `file_iter_next`
    /// finds it), and nothing is touched to tell.
    pub(crate) fn mem_text_at_end(&self) -> bool {
        if self.binary || *self.closed.borrow() || self.mem_bridged.get() {
            return false;
        }
        let Ok(backend) = self.backend.try_borrow() else {
            return false;
        };
        matches!(&*backend, FileBackend::MemText { data, pos } if *pos >= data.len())
    }

    /// Work out this text stream's plan, for the pure steps to read.
    pub(crate) fn prepare_text_plan(&self) {
        if self.text_plan.get() == TextPlan::UNKNOWN {
            self.text_plan();
        }
    }

    /// The next line, when handing it out is nothing but a copy: it's whole
    /// in the read-ahead (or the in-memory buffer), and its bytes are its
    /// text. `None` otherwise, having touched nothing: the stream is closed
    /// or exhausted, the line needs the next block, a decoder, or newline
    /// translation, or this stream hasn't been through the general path yet.
    /// Runs no code, so a loop can take it without publishing its frame.
    pub(crate) fn next_line_pure(&self, limit: Option<usize>) -> Option<Object> {
        self.next_line_pure_with(limit, Some)
    }

    /// [`PyFile::next_line_pure`] handed to `take`, the line consumed only
    /// when `take` accepts it (the stream is as it was when it declines).
    /// `take` runs with the stream's buffer borrowed, so it must not touch
    /// the stream.
    pub(crate) fn next_line_pure_with<R>(
        &self,
        limit: Option<usize>,
        take: impl FnOnce(Object) -> Option<R>,
    ) -> Option<R> {
        // (A zero limit reads nothing, which isn't a line to hand out.)
        if limit == Some(0) {
            return None;
        }
        let plan = if self.binary {
            None
        } else {
            let plan = TextPlan::unpack(self.text_plan.get())?;
            if plan.codec == TextCodec::Other {
                return None;
            }
            Some(plan)
        };
        let end = plan.map_or(LineEnd::Lf, |p| p.end);
        // A line's object: `bytes`, or the `str` its bytes spell, with its
        // line end tallied and, in universal mode, turned into `\n`.
        let make = |line: &[u8]| -> Option<Object> {
            let Some(plan) = plan else {
                // (Never empty: a line is at least its terminator, and an
                // exhausted stream isn't asked.)
                return Some(Object::Bytes(SharedSlice::from(line)));
            };
            let text = plan.decode(line)?;
            let Some(cr) = memchr::memchr(b'\r', line) else {
                if self.seennl.get() & 2 == 0 && line.last() == Some(&b'\n') {
                    self.seennl.set(self.seennl.get() | 2);
                }
                return Some(Object::from_str(&*text));
            };
            if plan.end != LineEnd::Universal {
                // An explicit line end: a `\r` is tallied and stays.
                self.record_seen_newlines(&text);
                return Some(Object::from_str(&*text));
            }
            // Universal mode ends the line at its first `\r` or `\n`, so
            // the `\r` opens the terminator: itself, or `\r\n`.
            let ending = line.len() - cr;
            self.seennl
                .set(self.seennl.get() | if ending == 2 { 4 } else { 1 });
            if !plan.translate {
                return Some(Object::from_str(&*text));
            }
            let body = &text[..text.len() - ending];
            let mut out = String::with_capacity(body.len() + 1);
            out.push_str(body);
            out.push('\n');
            Some(Object::from_str(out))
        };
        let plain = |bytes: &[u8]| plain_text_line(&self.seennl, bytes);
        // A text limit counts characters: UTF-8's as a byte limit on what's
        // buffered, the single-byte codecs' as it is.
        let cut = |rest: &[u8]| match plan {
            Some(p) if p.codec == TextCodec::Utf8 => utf8_limit(rest, limit),
            _ => limit,
        };
        let mut backend = self.backend.try_borrow_mut().ok()?;
        match &mut *backend {
            FileBackend::Disk(_) | FileBackend::Stdin => {
                // Bytes wait here only on an open stream that has been read.
                let mut ra = self.read_ahead.try_borrow_mut().ok()?;
                let n = line_take(ra.rest(), end, cut(ra.rest()))?;
                let line = if plan.is_some() && ra.plain_prefix(n) {
                    take(plain(&ra.rest()[..n]))?
                } else {
                    take(make(&ra.rest()[..n])?)?
                };
                ra.consume(n);
                Some(line)
            }
            FileBackend::MemBytes { data, pos } => {
                if *self.closed.borrow() {
                    return None;
                }
                let d = data.try_borrow().ok()?;
                let rest = d.get(*pos..).filter(|r| !r.is_empty())?;
                let n = line_take(rest, end, cut(rest)).unwrap_or(rest.len());
                let line = take(make(&rest[..n])?)?;
                *pos += n;
                Some(line)
            }
            FileBackend::MemText { data, pos } => {
                if *self.closed.borrow() || self.mem_bridged.get() {
                    return None;
                }
                let rest = data.as_bytes().get(*pos..).filter(|r| !r.is_empty())?;
                let n = line_take(rest, end, utf8_limit(rest, limit)).unwrap_or(rest.len());
                let bytes = &rest[..n];
                let line = if plan.is_some() && plain_ascii_len(bytes) == n {
                    take(plain(bytes))?
                } else {
                    take(make(bytes)?)?
                };
                *pos += n;
                Some(line)
            }
            _ => None,
        }
    }

    /// `write(s)` on a text stream, when that's nothing but appending `s` to
    /// a buffer that already holds writes: the stream is block-buffered,
    /// its bytes are its text, and the buffer has room. `false` otherwise,
    /// having touched nothing.
    pub(crate) fn write_str_pure(&self, s: &str) -> bool {
        // Listed: an open, buffered stream over a descriptor with writes
        // pending, so nothing is read ahead either.
        if self.write_listed.get() == 0
            || self.binary
            || self.line_buffering.get() != LINE_BUFFER_OFF
            || self.io_kind.get() != IoKind::Text
            || *self.closed.borrow()
        {
            return false;
        }
        let Some(plan) = TextPlan::unpack(self.text_plan.get()) else {
            return false;
        };
        let Some(bytes) = plan.encode(s) else {
            return false;
        };
        let ending: &[u8] = match plan.write_end {
            WriteEnd::AsIs => b"\n",
            WriteEnd::Cr => b"\r",
            WriteEnd::CrLf => b"\r\n",
            WriteEnd::Other => return false,
        };
        let Ok(mut held) = self.write_buf.try_borrow_mut() else {
            return false;
        };
        // (Room for every byte to be a `\n` that doubles.)
        if held.is_empty() || held.len() + 2 * bytes.len() >= self.buf_size.get() {
            return false;
        }
        if plan.write_end == WriteEnd::AsIs {
            held.extend_from_slice(&bytes);
        } else {
            // (`\n` is one byte, and no other character's, in each of
            // these codecs.)
            let mut rest: &[u8] = &bytes;
            while let Some(at) = memchr::memchr(b'\n', rest) {
                held.extend_from_slice(&rest[..at]);
                held.extend_from_slice(ending);
                rest = &rest[at + 1..];
            }
            held.extend_from_slice(rest);
        }
        true
    }

    /// `write(data)` on a binary stream, when that's nothing but appending to
    /// a buffer that already holds writes and has room. `false` otherwise,
    /// having touched nothing.
    pub(crate) fn write_bytes_pure(&self, data: &[u8]) -> bool {
        if self.write_listed.get() == 0
            || !self.binary
            || !matches!(
                self.io_kind.get(),
                IoKind::BufferedWriter | IoKind::BufferedRandom
            )
            || *self.closed.borrow()
        {
            return false;
        }
        let Ok(mut held) = self.write_buf.try_borrow_mut() else {
            return false;
        };
        if held.is_empty() || held.len() + data.len() >= self.buf_size.get() {
            return false;
        }
        held.extend_from_slice(data);
        true
    }

    /// `BytesIO.write(data)` at the stream's end with nothing exported (a
    /// `getbuffer()` view would make it raise): the bytes appended, as
    /// the full write appends them. `false`, touching nothing, otherwise.
    pub(crate) fn mem_bytes_append(&self, data: &[u8]) -> bool {
        if self.io_kind.get() != IoKind::BytesIO || data.is_empty() {
            return false;
        }
        // SAFETY: guard-free views, each dropped at once (nothing here
        // runs code).
        if unsafe { self.closed.peek() }.is_none_or(|c| *c) {
            return false;
        }
        // SAFETY: as above (the cache's release only frees bytes).
        let Some(FileBackend::MemBytes { data: buf, pos }) = (unsafe { self.backend.peek_mut() })
        else {
            return false;
        };
        if bytearray_is_exported(buf) {
            return false;
        }
        // SAFETY: as above.
        let Some(b) = (unsafe { buf.peek_mut() }) else {
            return false;
        };
        // SAFETY: as above.
        if let Some(m) = unsafe { self.mem_value.peek_mut() } {
            *m = None;
        } else {
            return false;
        }
        // (At the end: appended. Inside the buffer, after a seek: written
        // over what is there, the buffer growing if the data runs past its
        // end. Past the end is the full method's, which fills the gap.)
        let at = *pos;
        if at > b.len() {
            return false;
        }
        let over = data.len().min(b.len() - at);
        b[at..at + over].copy_from_slice(&data[..over]);
        b.extend_from_slice(&data[over..]);
        *pos = at + data.len();
        true
    }

    /// The stream holds just what `data` does, which was written to it a
    /// moment ago: `getvalue()` hands back that object (as CPython's stream,
    /// which shares its buffer, needs no copy).
    pub(crate) fn mem_bytes_hold(&self, data: &SharedSlice<u8>) {
        // SAFETY: guard-free views, each dropped at once (nothing here runs
        // code).
        unsafe {
            let Some(FileBackend::MemBytes { data: buf, .. }) = self.backend.peek() else {
                return;
            };
            if buf.peek().is_some_and(|b| b.len() == data.len()) {
                if let Some(m) = self.mem_value.peek_mut() {
                    *m = Some(data.clone());
                }
            }
        }
    }

    /// `StringIO.read(n)` (all with `None`) when the characters to read
    /// are ASCII with no `\r` (so no newline translation or surrogate
    /// bridge touches them): the `str` copied from the buffer, the position
    /// moved past it. `None`, having changed nothing, otherwise.
    pub(crate) fn mem_text_read_ascii(&self, n: Option<usize>) -> Option<Object> {
        if self.io_kind.get() != IoKind::StringIO || self.binary {
            return None;
        }
        // SAFETY: guard-free views, each dropped at once (nothing here
        // runs code).
        if unsafe { self.closed.peek() }.is_none_or(|c| *c)
            || unsafe { self.read_ahead.peek() }.is_none_or(|ra| ra.pending() != 0)
        {
            return None;
        }
        let mut backend = self.backend.try_borrow_mut().ok()?;
        let FileBackend::MemText { data, pos } = &mut *backend else {
            return None;
        };
        let bytes = data.as_bytes();
        // (At or past the end: nothing, the position kept where a seek
        // left it.)
        if *pos >= bytes.len() {
            return Some(Object::from_static(""));
        }
        let start = *pos;
        let end = n.map_or(bytes.len(), |n| start.saturating_add(n).min(bytes.len()));
        let run = &bytes[start..end];
        if !run.is_ascii() || run.contains(&b'\r') {
            return None;
        }
        // SAFETY: an ASCII run of valid UTF-8 is valid UTF-8.
        let text = unsafe { std::str::from_utf8_unchecked(run) };
        let out = Object::from_str(text);
        *pos = end;
        Some(out)
    }

    /// The open `BytesIO`'s bytes at its position, where they are: `f` on
    /// up to `n` of them (all of them with `None`), the position then moved
    /// past the `f`'s count. `None` for any other stream, a closed one, or
    /// one with bytes parked ahead of it.
    pub(crate) fn mem_bytes_read_with<R>(
        &self,
        n: Option<usize>,
        f: impl FnOnce(&[u8]) -> (R, usize),
    ) -> Option<R> {
        if self.io_kind.get() != IoKind::BytesIO {
            return None;
        }
        // SAFETY: guard-free views, each dropped at once (nothing here
        // runs code).
        if unsafe { self.closed.peek() }.is_none_or(|c| *c)
            || unsafe { self.read_ahead.peek() }.is_none_or(|ra| ra.pending() != 0)
        {
            return None;
        }
        let mut backend = self.backend.try_borrow_mut().ok()?;
        let FileBackend::MemBytes { data, pos } = &mut *backend else {
            return None;
        };
        let d = data.try_borrow().ok()?;
        let start = (*pos).min(d.len());
        let end = n.map_or(d.len(), |n| start.saturating_add(n).min(d.len()));
        let (r, used) = f(&d[start..end]);
        if used > 0 {
            *pos = start + used;
        }
        Some(r)
    }

    /// `sys.stdout.write(s)` when the text's bytes go to the shared sink as
    /// they are: `None` for any other stream or text, having touched nothing.
    /// Runs no Python code (a full buffer is written out with the handlers
    /// waiting, as the general path writes it).
    #[cfg(not(windows))]
    pub(crate) fn stdout_write_pure(&self, s: &str) -> Option<Result<(), RuntimeError>> {
        let plan = TextPlan::unpack(self.text_plan.get())?;
        if self.binary
            || plan.write_end != WriteEnd::AsIs
            || *self.closed.borrow()
            || crate::vm_singletons::stdio_unbuffered()
        {
            return None;
        }
        let backend = self.backend.try_borrow().ok()?;
        let FileBackend::Stdout(sink) = &*backend else {
            return None;
        };
        let bytes = plan.encode(s)?;
        let mut sink = sink.try_borrow_mut().ok()?;
        let res = sink
            .write_all(&bytes)
            .map_err(|e| crate::error::io_error_to_py(&e));
        crate::vm_singletons::note_stdout_write(&bytes);
        Some(res)
    }

    #[cfg(windows)]
    pub(crate) fn stdout_write_pure(&self, _s: &str) -> Option<Result<(), RuntimeError>> {
        // A console takes the UTF-16 bridge: the general path's.
        None
    }

    /// Whether `text` passes between `str` and this stream's bytes unchanged:
    /// the stream is UTF-8, and either strict (the default when `open()`
    /// names neither an encoding nor an error handler) or the text is ASCII,
    /// which no error handler touches.
    fn utf8_identity(&self, text: &[u8]) -> bool {
        matches!(
            self.encoding.borrow().as_deref(),
            None | Some("utf-8" | "UTF-8" | "utf8")
        ) && (self
            .errors
            .borrow()
            .as_deref()
            .is_none_or(|e| e == "strict")
            || text.is_ascii())
    }

    /// The error-handler name to feed the codec layer (`"strict"` default).
    pub(crate) fn errors_name(&self) -> String {
        self.errors
            .borrow()
            .clone()
            .unwrap_or_else(|| "strict".to_owned())
    }

    /// CPython newline translation applied to text-mode *output*: `\n` is
    /// rewritten to the configured line ending. Universal mode maps `\n`→
    /// `os.linesep` (a no-op on WeavePy's Unix targets); `''`/`'\n'` are
    /// pass-through.
    /// `StringIO.write(s)` at the end of the buffer with nothing to
    /// translate or encode (the common logging-handler shape): appends `s`
    /// and returns `true`. `false` touches nothing; the general path then
    /// runs (overwrites, newline translation, an explicit codec).
    pub fn mem_text_append(&self, s: &str) -> bool {
        if self.io_kind.get() != IoKind::StringIO {
            return false;
        }
        // The settings are read through guard-free views, each dropped at
        // once (nothing here runs code), and a borrow when one is live.
        fn read<T, R>(c: &RefCell<T>, f: impl FnOnce(&T) -> R) -> R {
            // SAFETY: as above.
            match unsafe { c.peek() } {
                Some(v) => f(v),
                None => f(&c.borrow()),
            }
        }
        if read(&self.closed, |c| *c)
            || read(&self.encoding, Option::is_some)
            || read(&self.errors, |e| {
                e.as_deref().is_some_and(|e| e != "strict")
            })
        {
            return false;
        }
        let collapse = match read(&self.newline, |n| match n.as_deref() {
            Some("\n" | "") => Some(false),
            None => Some(true),
            _ => None,
        }) {
            Some(c) => c,
            None => return false,
        };
        if collapse && s.as_bytes().contains(&b'\r') {
            return false;
        }
        let append = |backend: &mut FileBackend| {
            let FileBackend::MemText { data, pos } = backend else {
                return false;
            };
            if *pos != data.len() {
                return false;
            }
            data.push_str(s);
            *pos = data.len();
            true
        };
        // SAFETY: the buffer is extended and the view dropped at once.
        let done = match unsafe { self.backend.peek_mut() } {
            Some(b) => append(b),
            None => match self.backend.try_borrow_mut() {
                Ok(mut b) => append(&mut b),
                Err(_) => false,
            },
        };
        if done && collapse {
            self.record_seen_newlines(s);
        }
        done
    }

    /// Whether `\n` goes out as `\r\n` with no `newline` given, which it
    /// does on Windows. (The standard streams write it as it is.)
    fn writes_crlf(&self) -> bool {
        cfg!(windows)
            && self.io_kind.get() != IoKind::StringIO
            && self
                .backend
                .try_borrow()
                .map_or(true, |b| matches!(&*b, FileBackend::Disk(_)))
    }

    fn translate_newlines_write(&self, s: &str) -> String {
        match self.newline.borrow().as_deref() {
            Some("\r") => s.replace('\n', "\r"),
            Some("\r\n") => s.replace('\n', "\r\n"),
            // `StringIO(newline=None)` translates *on write* (CPython's
            // `_io.StringIO.write` drives the incremental newline decoder over
            // the incoming text), so the buffer — and thus `getvalue()` —
            // holds the collapsed form. Byte-backed text files translate on
            // *read* instead (`translate_newlines_read`). Because the raw
            // `\r`/`\r\n` endings are gone once collapsed, the `.newlines`
            // tally must be taken *here*, pre-translation
            // (test_memoryio.test_newlines_property).
            None if self.io_kind.get() == IoKind::StringIO => {
                self.record_seen_newlines(s);
                if s.as_bytes().contains(&b'\r') {
                    s.replace("\r\n", "\n").replace('\r', "\n")
                } else {
                    s.to_owned()
                }
            }
            None if self.writes_crlf() => s.replace('\n', "\r\n"),
            _ => s.to_owned(),
        }
    }

    /// CPython newline translation applied to text-mode *input*: only the
    /// universal mode (`newline=None`) collapses `\r\n` and lone `\r` to
    /// `\n`. Any explicit `newline=` (including `''`) leaves input untouched.
    fn translate_newlines_read(&self, s: String) -> String {
        // CPython's `IncrementalNewlineDecoder` records observed line endings
        // on every read for the `.newlines` attribute, *independent* of whether
        // translation is enabled — so update the tally before translating.
        if memchr::memchr(b'\r', s.as_bytes()).is_none() {
            // Only `\n` can be here, and there's nothing to translate.
            if self.seennl.get() & 2 == 0 && memchr::memchr(b'\n', s.as_bytes()).is_some() {
                self.seennl.set(self.seennl.get() | 2);
            }
            return s;
        }
        self.record_seen_newlines(&s);
        if self.newline.borrow().is_none() {
            s.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            s
        }
    }

    /// Fold the line endings present in a freshly decoded chunk into `seennl`.
    fn record_seen_newlines(&self, s: &str) {
        let bytes = s.as_bytes();
        let mut flags = self.seennl.get();
        // One pass over the line ends, done as soon as all three kinds
        // have been seen.
        let mut ends = memchr::memchr2_iter(b'\r', b'\n', bytes).peekable();
        while let Some(at) = ends.next() {
            if flags == 7 {
                break;
            }
            if bytes[at] == b'\n' {
                flags |= 2;
            } else if ends.peek() == Some(&(at + 1)) && bytes[at + 1] == b'\n' {
                flags |= 4;
                ends.next();
            } else {
                flags |= 1;
            }
        }
        self.seennl.set(flags);
    }

    /// The Python-visible text-mode `.newlines`: `None` when nothing has been
    /// read yet, a single string when one kind of ending was seen, or a tuple
    /// of all kinds seen — matching CPython's `IncrementalNewlineDecoder`.
    pub fn newlines_obj(&self) -> Object {
        let tup = |parts: &[&'static str]| {
            Object::new_tuple(parts.iter().map(|p| Object::from_static(p)).collect())
        };
        match self.seennl.get() {
            1 => Object::from_static("\r"),
            2 => Object::from_static("\n"),
            3 => tup(&["\r", "\n"]),
            4 => Object::from_static("\r\n"),
            5 => tup(&["\r", "\r\n"]),
            6 => tup(&["\n", "\r\n"]),
            7 => tup(&["\r", "\n", "\r\n"]),
            _ => Object::None,
        }
    }

    /// Encode a text-mode write through the file's codec, honouring the
    /// configured `errors=` handler and `newline=` translation.
    pub fn encode_text<'a>(&self, s: &'a str) -> Result<std::borrow::Cow<'a, [u8]>, RuntimeError> {
        use std::borrow::Cow;
        // Strict UTF-8 with nothing to translate (what `open(path, "w")`
        // gives): the string's own bytes.
        if self.utf8_identity(s.as_bytes()) && self.text_plan().write_end == WriteEnd::AsIs {
            return Ok(Cow::Borrowed(s.as_bytes()));
        }
        let translated = self.translate_newlines_write(s);
        let errors = self.errors_name();
        let enc = match &*self.encoding.borrow() {
            Some(enc) => enc.clone(),
            None if errors == "strict" => return Ok(Cow::Owned(translated.into_bytes())),
            None => "utf-8".to_owned(),
        };
        // BOM-once: a BOM-prefixing codec emits the BOM only on the first write
        // to a stream positioned at its start; subsequent writes (and any write
        // to a stream seeked off byte 0, e.g. append mode) use the BOM-less
        // continuation codec (CPython `encoding_start_of_stream`).
        let effective = match crate::stdlib::codecs_mod::bom_continuation(&enc) {
            Some(cont) if !self.text_start_of_stream.get() => cont.to_owned(),
            _ => enc.clone(),
        };
        // Text-model codec check happened at wrapper construction; per-write
        // codec calls must not repeat it (`test_io.test_illegal_encoder`).
        let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
        let out = crate::stdlib::codecs_mod::encode_str(&translated, &effective, &errors)?;
        self.text_start_of_stream.set(false);
        Ok(Cow::Owned(out))
    }

    /// Encode a surrogate-bearing `str` (code points, possibly containing lone
    /// surrogates) for a text-mode write, honouring the file's codec and
    /// `errors=` handler. Mirrors [`Self::encode_text`] for the `WStr` case:
    /// a strict UTF-8 stream raises `UnicodeEncodeError` on a lone surrogate,
    /// while `surrogateescape`/`surrogatepass` round-trip it. Newline
    /// translation is skipped — `\n`/`\r` are scalar values unaffected by the
    /// surrogate payload, and a `WStr` only exists because of the surrogates.
    pub fn encode_text_codepoints(&self, cps: &[u32]) -> Result<Vec<u8>, RuntimeError> {
        let errors = self.errors_name();
        let enc = match &*self.encoding.borrow() {
            Some(enc) => enc.clone(),
            None => "utf-8".to_owned(),
        };
        crate::stdlib::codecs_mod::encode_codepoints(cps, &enc, &errors)
    }

    /// Decode a text-mode read through the file's codec, honouring the
    /// configured `errors=` handler and universal-newline translation.
    pub fn decode_text(&self, bytes: Vec<u8>) -> Result<String, RuntimeError> {
        // `surrogateescape`/`surrogatepass` can decode to *lone surrogates*,
        // which a Rust `String` cannot hold — route those through the
        // Object-producing decoder and bridge surrogates into the PUA window
        // (the same scheme `StringIO` uses); `stream_text_object` un-bridges
        // on the way out.
        fn decode_or_bridge(bytes: &[u8], enc: &str, errors: &str) -> Result<String, RuntimeError> {
            if matches!(errors, "surrogateescape" | "surrogatepass") {
                let obj = crate::stdlib::codecs_mod::decode_bytes_obj(bytes, enc, errors)?;
                return crate::builtins::bridge_str_of(&obj)
                    .ok_or_else(|| value_error("codec did not return a str"));
            }
            crate::stdlib::codecs_mod::decode_bytes(bytes, enc, errors)
        }
        // The overwhelmingly common case, valid UTF-8 under the defaults:
        // the bytes become the string as they are. Anything else, malformed
        // input included, goes on to the codec below.
        let bytes = if self.utf8_identity(&bytes) {
            match String::from_utf8(bytes) {
                Ok(s) => return Ok(self.translate_newlines_read(s)),
                Err(e) => e.into_bytes(),
            }
        } else {
            bytes
        };
        let errors = self.errors_name();
        // Text-model codec check happened at wrapper construction; per-read
        // codec calls must not repeat it (`test_io.test_illegal_decoder`).
        let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
        let decoded = match &*self.encoding.borrow() {
            Some(enc) => decode_or_bridge(&bytes, enc, &errors)?,
            None if errors == "strict" => {
                // Fast, zero-copy path for the overwhelmingly common valid-UTF-8
                // case; on malformed input fall back to the codec so the failure
                // surfaces as a CPython-faithful `UnicodeDecodeError` ("'utf-8'
                // codec can't decode byte …") rather than a Rust `Utf8Error`
                // string wrapped in a bare `ValueError` — pandas' `read_csv`/
                // `read_json` (GH39450) match on the former.
                match String::from_utf8(bytes) {
                    Ok(s) => s,
                    Err(e) => {
                        crate::stdlib::codecs_mod::decode_bytes(&e.into_bytes(), "utf-8", &errors)?
                    }
                }
            }
            None => decode_or_bridge(&bytes, "utf-8", &errors)?,
        };
        Ok(self.translate_newlines_read(decoded))
    }

    /// Read up to `n` Unicode *characters* from a text-mode stream (CPython
    /// `TextIOWrapper.read(size)` / `StringIO.read(size)` count code points,
    /// not bytes). In-memory text is already code-point addressed, so a single
    /// sized `read_bytes` returns exactly `n` chars' worth of bytes; a byte
    /// descriptor (`open(p)` over disk, stdin) is decoded one code point at a
    /// time so a multibyte character is never split across the `n`-char
    /// boundary — `open(p, encoding="utf-8").read(2)` over "héllo" yields "hé",
    /// not a half-decoded 2-byte slice that raises a UTF-8 error.
    pub fn read_text_n(&self, n: usize) -> Result<String, RuntimeError> {
        let mem_text_bytes = {
            if let FileBackend::MemText { data, pos } = &mut *self.backend.borrow_mut() {
                // `pos` is a byte offset into valid UTF-8; advance it by `n`
                // whole characters so a multibyte char is never split
                // (`StringIO("h\u00e9llo").read(2)` == "h\u00e9"). The raw
                // `read_bytes` path deliberately counts *bytes*, not chars.
                // A position seeked past the end reads as EOF.
                let s = data.get(*pos..).unwrap_or("");
                let end_rel = s.char_indices().nth(n).map(|(i, _)| i).unwrap_or(s.len());
                let out = s.as_bytes()[..end_rel].to_vec();
                *pos += end_rel;
                Some(out)
            } else {
                None
            }
        };
        if let Some(bytes) = mem_text_bytes {
            return self.decode_text(bytes);
        }
        // Whole characters come out of the read-ahead, which the backend
        // fills a block at a time. A piece can decode to fewer characters
        // than it was taken for (a `\r\n` read as one `\n`, a byte-order
        // mark, bytes an error handler drops), so pieces are taken until
        // the count is met or the stream ends.
        let plan = self.text_plan();
        let widths = match plan.codec {
            TextCodec::Utf8 => CharWidths::Utf8,
            TextCodec::Latin1 | TextCodec::Ascii => CharWidths::One,
            TextCodec::Other => match self.encoding.borrow().as_deref() {
                Some(enc) if enc.to_ascii_lowercase().replace(['-', '_'], "") == "utf8sig" => {
                    CharWidths::Utf8
                }
                _ => CharWidths::Ask,
            },
        };
        let mut out = String::new();
        let mut chars = 0usize;
        while chars < n {
            let mut bytes = self.take_chars(n - chars, widths)?;
            if bytes.is_empty() {
                break;
            }
            // A `\r` that ends the piece may be the first half of a `\r\n`,
            // which a translating stream reads as one `\n`.
            if plan.translate && bytes.last() == Some(&b'\r') {
                if self.read_ahead.borrow().rest().is_empty() {
                    self.fill_read_ahead()?;
                }
                let mut ra = self.read_ahead.borrow_mut();
                if ra.rest().first() == Some(&b'\n') {
                    bytes.push(b'\n');
                    ra.consume(1);
                }
            }
            let piece = self.decode_text(bytes)?;
            chars += if piece.is_ascii() {
                piece.len()
            } else {
                piece.chars().count()
            };
            if out.is_empty() {
                out = piece;
            } else {
                out.push_str(&piece);
            }
        }
        Ok(out)
    }

    /// Take the bytes of at most `want` whole characters from the front of
    /// this byte-backed text stream, filling the read-ahead as needed: fewer
    /// only at the end of the stream, where a character cut short comes too
    /// (for the codec to refuse).
    fn take_chars(&self, want: usize, widths: CharWidths) -> Result<Vec<u8>, RuntimeError> {
        let mut bytes: Vec<u8> = Vec::new();
        let mut chars = 0usize;
        while chars < want {
            let left = want - chars;
            let found = match widths {
                CharWidths::Utf8 => Some(utf8_prefix(self.read_ahead.borrow().rest(), left)),
                CharWidths::One => {
                    let len = left.min(self.read_ahead.borrow().rest().len());
                    Some((len, len))
                }
                CharWidths::Ask => self.decodable_prefix(left),
            };
            match found {
                Some((len, count)) if len > 0 => {
                    let mut ra = self.read_ahead.borrow_mut();
                    // (Asking the codec may have run code that read on.)
                    let len = len.min(ra.rest().len());
                    bytes.extend_from_slice(&ra.rest()[..len]);
                    ra.consume(len);
                    chars += count;
                }
                // Nothing waiting, or only the front of a character.
                _ => {
                    if !self.fill_read_ahead()? {
                        bytes.extend(self.read_ahead.borrow_mut().take_all());
                        break;
                    }
                }
            }
        }
        Ok(bytes)
    }

    /// [`PyFile::take_chars`] for a codec whose characters' widths only it
    /// knows: how much of the read-ahead's front holds at most `want` whole
    /// characters, and a count no smaller than theirs. A character is a byte
    /// at least, so `want` bytes hold no more than `want` of them; where
    /// they end inside a character (the codec refuses them), its remaining
    /// bytes, three at most, come along. `None` when the read-ahead must
    /// grow before that can be told.
    fn decodable_prefix(&self, want: usize) -> Option<(usize, usize)> {
        /// The longest character of a codec CPython ships, in bytes.
        const LONGEST: usize = 4;
        let (window, whole) = {
            let ra = self.read_ahead.borrow();
            let rest = ra.rest();
            let window = rest[..rest.len().min(want + LONGEST - 1)].to_vec();
            (window, rest.len() >= want + LONGEST - 1)
        };
        if window.is_empty() {
            return None;
        }
        let base = want.min(window.len());
        let enc = self.encoding.borrow().clone()?;
        let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
        let decodes = |end: usize| {
            crate::stdlib::codecs_mod::decode_bytes(&window[..end], &enc, "strict").is_ok()
        };
        match (base..=window.len()).find(|&end| decodes(end)) {
            Some(end) => Some((end, base)),
            // Malformed, with every byte that could complete a character
            // in hand: the stream's error handler has it.
            None if whole => Some((base, base)),
            None => None,
        }
    }

    // -- Faithful incremental text-decode path (CPython `TextIOWrapper`) -----
    //
    // WeavePy's fast text read path one-shot-decodes the common stateless
    // codecs. CPython's `TextIOWrapper`, by contrast, *always* drives an
    // `IncrementalDecoder` and exposes opaque `tell()`/`seek()` cookies that
    // snapshot the decoder's state. The two behave identically for stateless
    // codecs (a cookie is just a byte offset), so the fast path stays. But a
    // custom incremental-only codec — one whose one-shot `decode` is `None`,
    // e.g. test_io's `test_decoder`/`StatefulIncrementalDecoder` — can only be
    // read through the incremental machinery. These methods port
    // `_pyio.TextIOWrapper`'s `_read_chunk`/`read`/`tell`/`seek` ADT, driving
    // the Python decoder object, and activate only when the gate below trips.

    /// `_CHUNK_SIZE` for the incremental reader — honours a user-set
    /// `f._CHUNK_SIZE` (test_io pokes it directly) and otherwise uses the
    /// default buffer size.
    fn text_chunk_size(&self) -> usize {
        for (k, v) in self.extra_attrs.borrow().iter() {
            if k == "_CHUNK_SIZE" {
                if let Object::Int(n) = v {
                    if *n > 0 {
                        return *n as usize;
                    }
                }
            }
        }
        TEXT_CHUNK_SIZE
    }

    /// Decide — once, lazily, and cached — whether this text stream must use
    /// the incremental decoder path. True iff the configured codec's one-shot
    /// `decode` is `None` (a custom incremental-only codec). For every normal
    /// codec this is `false` and the fast one-shot path is taken.
    pub fn text_incr_active_gate(&self) -> bool {
        if self.binary {
            return false;
        }
        if matches!(&*self.backend.borrow(), FileBackend::MemText { .. }) {
            // In-memory `StringIO` is already code-point addressed; the
            // incremental machinery is only for byte-backed text streams.
            return false;
        }
        if let Some(decided) = self.text_incr_gate.get() {
            return decided;
        }
        // The overwhelmingly common case — a stream opened without an explicit
        // `encoding=` (the UTF-8 default) — always has a one-shot decoder, so
        // skip the `codecs.lookup` probe entirely and pin the fast path.
        let decided = match &*self.encoding.borrow() {
            None => false,
            Some(enc) => {
                // Two reasons a byte-backed text stream must use the incremental
                // decoder: (1) a custom incremental-only codec whose one-shot
                // `decode` is `None`, and (2) a "newline-unsafe" codec
                // (UTF-16/32) where the encoded newline spans multiple bytes, so
                // line boundaries can only be found in *decoded* text — CPython's
                // `TextIOWrapper` always drives the incremental decoder for these.
                crate::stdlib::codecs_mod::codec_one_shot_decode_is_none(enc)
                    || crate::stdlib::codecs_mod::codec_is_newline_unsafe(enc)
            }
        };
        self.text_incr_gate.set(Some(decided));
        self.text_plan.set(TextPlan::UNKNOWN);
        decided
    }

    /// Lazily build the (newline-wrapped) Python `IncrementalDecoder` and the
    /// [`TextIncr`] state. Mirrors `_pyio.TextIOWrapper._get_decoder`.
    fn ensure_text_decoder(&self) -> Result<(), RuntimeError> {
        if self.text_incr.borrow().is_some() {
            return Ok(());
        }
        let enc = self
            .encoding
            .borrow()
            .clone()
            .unwrap_or_else(|| "utf-8".to_owned());
        let errors = self.errors_name();
        let factory = pf_mod_call("codecs", "getincrementaldecoder", &[Object::from_str(&enc)])?;
        let raw = pf_call_value(&factory, &[Object::from_str(&errors)])?;
        // Universal-newline wrapping, exactly like `_get_decoder`:
        // `newline=None` → recognise + translate; `newline=''` → recognise
        // only; an explicit ending → no wrapping.
        let newline = self.newline.borrow().clone();
        let readuniversal = matches!(newline.as_deref(), None | Some(""));
        let translate = newline.is_none();
        let decoder = if readuniversal {
            pf_mod_call(
                "_io",
                "IncrementalNewlineDecoder",
                &[raw, Object::Bool(translate)],
            )?
        } else {
            raw
        };
        *self.text_incr.borrow_mut() = Some(TextIncr {
            decoder,
            decoded: Vec::new(),
            decoded_used: 0,
            snapshot: None,
            b2cratio: 0.0,
        });
        Ok(())
    }

    /// Clone the live decoder handle (cheap — it's an `Rc`-backed `Object`).
    fn text_decoder(&self) -> Result<Object, RuntimeError> {
        self.text_incr
            .borrow()
            .as_ref()
            .map(|t| t.decoder.clone())
            .ok_or_else(|| value_error("no decoder"))
    }

    /// `_get_decoded_chars(n)` — advance into the decoded-char buffer.
    fn text_get_decoded_chars(&self, n: Option<usize>) -> String {
        let mut guard = self.text_incr.borrow_mut();
        let Some(t) = guard.as_mut() else {
            return String::new();
        };
        let offset = t.decoded_used.min(t.decoded.len());
        let end = match n {
            None => t.decoded.len(),
            Some(n) => offset.saturating_add(n).min(t.decoded.len()),
        };
        let chars: String = t.decoded[offset..end].iter().collect();
        t.decoded_used = end;
        chars
    }

    /// `_rewind_decoded_chars(n)` — push `n` already-handed-out characters back
    /// into the decoded buffer (used by `readline` to un-consume the tail past
    /// the line ending). Saturates rather than panicking on an out-of-range `n`.
    fn text_rewind_decoded_chars(&self, n: usize) {
        if let Some(t) = self.text_incr.borrow_mut().as_mut() {
            t.decoded_used = t.decoded_used.saturating_sub(n);
        }
    }

    /// Whether the current decoded-char buffer is empty (mirrors CPython's
    /// `if self._decoded_chars:` truthiness test on the whole buffer).
    fn text_decoded_is_empty(&self) -> bool {
        self.text_incr
            .borrow()
            .as_ref()
            .map(|t| t.decoded.is_empty())
            .unwrap_or(true)
    }

    /// `_set_decoded_chars('')` + `_snapshot = None` — the EOF reset performed
    /// by `read`/`readline` when the stream is exhausted.
    fn text_set_decoded_empty(&self) {
        if let Some(t) = self.text_incr.borrow_mut().as_mut() {
            t.decoded.clear();
            t.decoded_used = 0;
            t.snapshot = None;
        }
    }

    /// `_read_chunk` — read and decode the next raw chunk, replacing the
    /// decoded-char buffer and (when telling) recording a snapshot point.
    /// Returns `false` at EOF.
    fn text_read_chunk(&self) -> Result<bool, RuntimeError> {
        let decoder = self.text_decoder()?;
        let telling = self.telling.get();

        // Snapshot prep: a point where the decoder's input buffer is empty.
        let (dec_buffer, dec_flags) = if telling {
            let st = pf_call_method(&decoder, "getstate", &[])?;
            let (b, f) = decoder_state_parts(&st)?;
            (b, f)
        } else {
            (Vec::new(), Object::None)
        };

        let chunk_size = self.text_chunk_size();
        let input_chunk = self.read_bytes(Some(chunk_size))?;
        let eof = input_chunk.is_empty();
        let decoded_obj = pf_call_method(
            &decoder,
            "decode",
            &[Object::new_bytes(input_chunk.clone()), Object::Bool(eof)],
        )?;
        let decoded: Vec<char> = decoded_obj.to_str().chars().collect();
        let b2cratio = if decoded.is_empty() {
            0.0
        } else {
            input_chunk.len() as f64 / decoded.len() as f64
        };

        let mut guard = self.text_incr.borrow_mut();
        let t = guard.as_mut().ok_or_else(|| value_error("no decoder"))?;
        t.decoded = decoded;
        t.decoded_used = 0;
        t.b2cratio = b2cratio;
        if telling {
            let mut next_input = dec_buffer;
            next_input.extend_from_slice(&input_chunk);
            t.snapshot = Some((dec_flags, next_input));
        }
        Ok(!eof)
    }

    /// `TextIOWrapper.read(size)` over the incremental decoder. `None` size
    /// reads to EOF.
    pub fn read_text_incr(&self, size: Option<usize>) -> Result<String, RuntimeError> {
        self.ensure_text_decoder()?;
        match size {
            None => {
                // Read everything: drain the buffer then decode the rest
                // with `final=True`.
                let decoder = self.text_decoder()?;
                let mut result = self.text_get_decoded_chars(None);
                let rest = self.read_bytes(None)?;
                let tail = pf_call_method(
                    &decoder,
                    "decode",
                    &[Object::new_bytes(rest), Object::Bool(true)],
                )?;
                result.push_str(&tail.to_str());
                let mut guard = self.text_incr.borrow_mut();
                if let Some(t) = guard.as_mut() {
                    if t.snapshot.is_some() {
                        t.decoded.clear();
                        t.decoded_used = 0;
                        t.snapshot = None;
                    }
                }
                Ok(result)
            }
            Some(size) => {
                let mut result = self.text_get_decoded_chars(Some(size));
                let mut eof = false;
                while result.chars().count() < size && !eof {
                    eof = !self.text_read_chunk()?;
                    let need = size - result.chars().count();
                    result.push_str(&self.text_get_decoded_chars(Some(need)));
                }
                Ok(result)
            }
        }
    }

    /// `TextIOWrapper.readline(size)` over the incremental decoder — a faithful
    /// port of `_pyio.TextIOWrapper.readline`. The crucial difference from the
    /// fast [`read_line_bytes`](Self::read_line_bytes) path is that the line
    /// boundary is located in the *decoded* character buffer, never in raw
    /// bytes, so it is correct for the newline-unsafe UTF-16/UTF-32 codecs
    /// whose encoded newline occupies several bytes (and where a `0x0A`/`0x0D`
    /// byte can appear inside an unrelated code unit). `size` is `None` for
    /// "no cap", `Some(n)` to stop after `n` characters.
    pub fn readline_text_incr(&self, size: Option<usize>) -> Result<String, RuntimeError> {
        self.ensure_text_decoder()?;
        // Newline policy, mirroring `_pyio`'s `_readtranslate`/`_readuniversal`/
        // `_readnl` derived from the `newline=` argument.
        let newline = self.newline.borrow().clone();
        let readtranslate = newline.is_none();
        let readuniversal = matches!(newline.as_deref(), None | Some(""));
        let readnl: Vec<char> = newline.as_deref().unwrap_or("").chars().collect();

        // Grab all currently-decoded text (any extra past the line end is
        // rewound below).
        let mut line: Vec<char> = self.text_get_decoded_chars(None).chars().collect();
        let mut start = 0usize;
        let endpos: usize;
        loop {
            let mut found: Option<usize> = None;
            if readtranslate {
                // Newlines already translated to `\n` by the newline decoder.
                if let Some(rel) = line[start..].iter().position(|&c| c == '\n') {
                    found = Some(start + rel + 1);
                } else {
                    start = line.len();
                }
            } else if readuniversal {
                // Search for any of `\r`, `\r\n`, `\n`; the newline decoder
                // guarantees a `\r\n` pair is never split across chunks.
                let nlpos = line[start..]
                    .iter()
                    .position(|&c| c == '\n')
                    .map(|p| start + p);
                let crpos = line[start..]
                    .iter()
                    .position(|&c| c == '\r')
                    .map(|p| start + p);
                match (crpos, nlpos) {
                    (None, None) => start = line.len(),
                    (None, Some(nl)) => found = Some(nl + 1),
                    (Some(cr), None) => found = Some(cr + 1),
                    (Some(cr), Some(nl)) if nl < cr => found = Some(nl + 1),
                    (Some(cr), Some(nl)) if nl == cr + 1 => found = Some(cr + 2),
                    (Some(cr), Some(_)) => found = Some(cr + 1),
                }
            } else if !readnl.is_empty() {
                // Non-universal: an exact line-terminator string.
                if let Some(pos) = line
                    .windows(readnl.len())
                    .position(|w| w == readnl.as_slice())
                {
                    found = Some(pos + readnl.len());
                }
            }
            if let Some(e) = found {
                endpos = e;
                break;
            }
            if let Some(sz) = size {
                if line.len() >= sz {
                    endpos = sz;
                    break;
                }
            }
            // No line ending seen yet — pull the next decoded chunk(s).
            let mut have = false;
            while self.text_read_chunk()? {
                if !self.text_decoded_is_empty() {
                    have = true;
                    break;
                }
            }
            if !have {
                // A final-flush chunk at EOF can still yield decoded chars.
                have = !self.text_decoded_is_empty();
            }
            if have {
                let more = self.text_get_decoded_chars(None);
                line.extend(more.chars());
            } else {
                // End of file.
                self.text_set_decoded_empty();
                return Ok(line.into_iter().collect());
            }
        }
        let mut endpos = endpos;
        if let Some(sz) = size {
            if endpos > sz {
                endpos = sz;
            }
        }
        // Rewind the decoded buffer to just past the line ending we returned.
        self.text_rewind_decoded_chars(line.len() - endpos);
        Ok(line[..endpos].iter().collect())
    }

    /// `TextIOWrapper.tell()` over the incremental decoder — packs the opaque
    /// cookie (a direct port of `_pyio.TextIOWrapper.tell`). The cookie's only
    /// contract is that `seek(tell())` round-trips, but we match CPython's bit
    /// layout exactly so it is indistinguishable from the reference.
    pub fn tell_text_incr(&self) -> Result<Object, RuntimeError> {
        self.flush()?;
        let mut position = self.tell()? as u64;

        // No snapshot yet → the decoder hasn't consumed anything; the cookie
        // is just the byte position.
        let (dec_flags, next_input, chars_to_skip) = {
            let guard = self.text_incr.borrow();
            match guard.as_ref().and_then(|t| {
                t.snapshot
                    .as_ref()
                    .map(|(f, n)| (f.clone(), n.clone(), t.decoded_used))
            }) {
                Some(v) => v,
                None => return Ok(Object::int_from_i128(i128::from(position))),
            }
        };
        let decoder = self.text_decoder()?;

        // Skip back to the snapshot point.
        position -= next_input.len() as u64;
        let dec_flags_bi = obj_to_bigint(&dec_flags);
        let mut chars_to_skip = chars_to_skip;
        if chars_to_skip == 0 {
            return Ok(pack_text_cookie(position, &dec_flags_bi, 0, false, 0));
        }

        // Walk the decoder forward from the snapshot to the current location,
        // tracking the nearest safe (empty-buffer) start point.
        let saved_state = pf_call_method(&decoder, "getstate", &[])?;
        let result = (|| -> Result<Object, RuntimeError> {
            let mut dec_flags_bi = dec_flags_bi.clone();
            // Fast search: seed `skip_bytes` from the running byte/char ratio.
            let b2cratio = self
                .text_incr
                .borrow()
                .as_ref()
                .map(|t| t.b2cratio)
                .unwrap_or(0.0);
            let mut skip_bytes = (b2cratio * chars_to_skip as f64) as i64;
            let mut skip_back = 1i64;
            if skip_bytes > next_input.len() as i64 {
                // Defensive clamp (CPython asserts this holds).
                skip_bytes = next_input.len() as i64;
            }
            let mut broke = false;
            while skip_bytes > 0 {
                pf_call_method(&decoder, "setstate", &[make_state_tuple(&dec_flags_bi)])?;
                let upto = &next_input[..skip_bytes as usize];
                let dec = pf_call_method(&decoder, "decode", &[Object::new_bytes(upto)])?;
                let n = dec.to_str().chars().count();
                if n <= chars_to_skip {
                    let st = pf_call_method(&decoder, "getstate", &[])?;
                    let (b, d) = decoder_state_parts(&st)?;
                    if b.is_empty() {
                        dec_flags_bi = obj_to_bigint(&d);
                        chars_to_skip -= n;
                        broke = true;
                        break;
                    }
                    skip_bytes -= b.len() as i64;
                    skip_back = 1;
                } else {
                    skip_bytes -= skip_back;
                    skip_back *= 2;
                }
            }
            if !broke {
                skip_bytes = 0;
                pf_call_method(&decoder, "setstate", &[make_state_tuple(&dec_flags_bi)])?;
            }

            let mut start_pos = position + skip_bytes as u64;
            let mut start_flags = dec_flags_bi.clone();
            if chars_to_skip == 0 {
                return Ok(pack_text_cookie(start_pos, &start_flags, 0, false, 0));
            }

            // Feed one byte at a time, noting safe restart points.
            let mut bytes_fed = 0u64;
            let mut need_eof = false;
            let mut chars_decoded = 0usize;
            let mut reached = false;
            for i in (skip_bytes as usize)..next_input.len() {
                bytes_fed += 1;
                let dec =
                    pf_call_method(&decoder, "decode", &[Object::new_bytes(&next_input[i..=i])])?;
                chars_decoded += dec.to_str().chars().count();
                let st = pf_call_method(&decoder, "getstate", &[])?;
                let (b, d) = decoder_state_parts(&st)?;
                if b.is_empty() && chars_decoded <= chars_to_skip {
                    start_pos += bytes_fed;
                    chars_to_skip -= chars_decoded;
                    start_flags = obj_to_bigint(&d);
                    bytes_fed = 0;
                    chars_decoded = 0;
                }
                if chars_decoded >= chars_to_skip {
                    reached = true;
                    break;
                }
            }
            if !reached {
                // Need EOF to surface the remaining characters.
                let dec = pf_call_method(
                    &decoder,
                    "decode",
                    &[Object::new_bytes(Vec::new()), Object::Bool(true)],
                )?;
                chars_decoded += dec.to_str().chars().count();
                need_eof = true;
                if chars_decoded < chars_to_skip {
                    return Err(os_error("can't reconstruct logical file position"));
                }
            }
            Ok(pack_text_cookie(
                start_pos,
                &start_flags,
                bytes_fed,
                need_eof,
                chars_to_skip as u64,
            ))
        })();
        // Always restore the decoder's live state.
        pf_call_method(&decoder, "setstate", &[saved_state])?;
        result
    }

    /// `TextIOWrapper.seek(cookie)` over the incremental decoder — unpacks the
    /// cookie and replays `read(chars_to_skip)` from the safe start point
    /// (a direct port of `_pyio.TextIOWrapper.seek`, absolute `whence=0`).
    pub fn seek_text_incr(&self, cookie: &Object) -> Result<Object, RuntimeError> {
        let cookie_bi = obj_to_bigint(cookie);
        if cookie_bi.is_negative() {
            return Err(value_error("negative seek position"));
        }
        self.flush()?;
        let (start_pos, dec_flags, bytes_to_feed, need_eof, chars_to_skip) =
            unpack_text_cookie(&cookie_bi);

        // Seek the underlying buffer to the safe start point and reset state.
        self.seek(start_pos as isize, 0)?;
        {
            let mut guard = self.text_incr.borrow_mut();
            if let Some(t) = guard.as_mut() {
                t.decoded.clear();
                t.decoded_used = 0;
                t.snapshot = None;
            }
        }

        let zero = num_bigint::BigInt::from(0u32);
        let has_incr = self.text_incr.borrow().is_some();
        if cookie_bi == zero {
            self.ensure_text_decoder()?;
            let decoder = self.text_decoder()?;
            pf_call_method(&decoder, "reset", &[])?;
        } else if has_incr || dec_flags != zero || chars_to_skip != 0 {
            self.ensure_text_decoder()?;
            let decoder = self.text_decoder()?;
            pf_call_method(&decoder, "setstate", &[make_state_tuple(&dec_flags)])?;
            if let Some(t) = self.text_incr.borrow_mut().as_mut() {
                t.snapshot = Some((Object::int_from_bigint(dec_flags.clone()), Vec::new()));
            }
        }

        if chars_to_skip != 0 {
            let decoder = self.text_decoder()?;
            let input_chunk = self.read_bytes(Some(bytes_to_feed as usize))?;
            let decoded_obj = pf_call_method(
                &decoder,
                "decode",
                &[
                    Object::new_bytes(input_chunk.clone()),
                    Object::Bool(need_eof),
                ],
            )?;
            let decoded: Vec<char> = decoded_obj.to_str().chars().collect();
            if decoded.len() < chars_to_skip as usize {
                return Err(os_error("can't restore logical file position"));
            }
            if let Some(t) = self.text_incr.borrow_mut().as_mut() {
                t.decoded = decoded;
                t.decoded_used = chars_to_skip as usize;
                t.snapshot = Some((Object::int_from_bigint(dec_flags.clone()), input_chunk));
            }
        }
        Ok(cookie.clone())
    }

    /// `TextIOWrapper.seek(cookie, whence)` over the incremental decoder,
    /// dispatching the three whence modes exactly like CPython: absolute
    /// (cookie replay), current (only `0` → re-sync to `tell()`), and end
    /// (only `0` → reset to EOF).
    pub fn seek_text(&self, cookie: &Object, whence: i32) -> Result<Object, RuntimeError> {
        match whence {
            0 => self.seek_text_incr(cookie),
            1 => {
                if !obj_to_bigint(cookie).is_zero() {
                    return Err(crate::stdlib::io::unsupported_op(
                        "can't do nonzero cur-relative seeks",
                    ));
                }
                let cur = self.tell_text_incr()?;
                self.seek_text_incr(&cur)
            }
            2 => {
                if !obj_to_bigint(cookie).is_zero() {
                    return Err(crate::stdlib::io::unsupported_op(
                        "can't do nonzero end-relative seeks",
                    ));
                }
                self.flush()?;
                let pos = self.seek(0, 2)?;
                {
                    let mut guard = self.text_incr.borrow_mut();
                    if let Some(t) = guard.as_mut() {
                        t.decoded.clear();
                        t.decoded_used = 0;
                        t.snapshot = None;
                    }
                }
                if self.text_incr.borrow().is_some() {
                    let decoder = self.text_decoder()?;
                    pf_call_method(&decoder, "reset", &[])?;
                }
                Ok(Object::int_from_i128(pos as i128))
            }
            _ => Err(value_error("invalid whence")),
        }
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub fn check_open(&self) -> Result<(), RuntimeError> {
        if self.is_closed() {
            Err(value_error("I/O operation on closed file."))
        } else {
            Ok(())
        }
    }

    pub fn close(&self) {
        let _ = self.close_report();
    }

    /// [`PyFile::close`] that reports the `close(2)` result instead of
    /// swallowing it. The stream always transitions to closed and the backend
    /// is always released; only the syscall's verdict is returned (a stale
    /// descriptor yields `EBADF`). Drop paths and internal callers ignore it;
    /// the Python-level `close()` raises it as `OSError`.
    pub fn close_report(&self) -> std::io::Result<()> {
        *self.closed.borrow_mut() = true;
        self.read_ahead.borrow_mut().discard();
        // CPython's `TextIOWrapper.close()` closes its underlying buffer
        // layer. The collapsed `PyFile` mints `.buffer` as a memoised
        // *sibling* stream over a dup-ed descriptor (see
        // [`PyFile::binary_buffer`]); without closing it in lock-step, the
        // sibling stays "open" after the text stream closes and its
        // finalizer later emits `ResourceWarning("unclosed file
        // <_io.BufferedRandom ...>")` — surfacing inside whatever
        // unrelated `check_warnings` block runs the next collection
        // (test_tempfile.test_warnings_on_cleanup). The sibling's close
        // verdict is secondary (the text layer's own close below is the
        // reported one), so errors are swallowed like other drop paths.
        let sibling = self.binary_buffer_cache.borrow().clone();
        if let Some(Object::File(buf)) = sibling {
            if !*buf.closed.borrow() {
                let _ = buf.flush_write_buf();
                let _ = buf.close_report();
            }
        }
        // Release OS-backed resources promptly. Dropping a real fd (a disk
        // file, or a subprocess pipe re-wrapped as a `Disk` backend) closes
        // the descriptor — and closing the write end of a child's `stdin`
        // pipe is exactly what signals EOF so the child can finish reading.
        // In-memory buffers are left intact so a post-close `getvalue()` still
        // works, matching our existing `BytesIO`/`StringIO` semantics.
        let mut backend = self.backend.borrow_mut();
        if matches!(&*backend, FileBackend::Disk(_)) {
            let old = std::mem::replace(
                &mut *backend,
                FileBackend::MemBytes {
                    data: Rc::new(RefCell::new(Vec::new())),
                    pos: 0,
                },
            );
            if let FileBackend::Disk(f) = old {
                #[cfg(unix)]
                {
                    // Always detach the fd from Rust's `File` (an `OwnedFd`)
                    // before closing. User code can legitimately close the
                    // descriptor out from under us — e.g.
                    // `os.close(f.fileno())` in CPython's
                    // `test_subprocess` — and letting `File`'s checked drop
                    // run `close(2)` on an already-closed fd aborts the whole
                    // process ("IO Safety violation: owned file descriptor
                    // already closed"). CPython models fds as plain ints, so a
                    // double close is merely `EBADF`; we mirror that by
                    // closing the raw fd ourselves and swallowing the error.
                    //
                    // `closefd=False` (`FileIO(fd, closefd=False)`): the caller
                    // keeps ownership, so we detach without closing.
                    use std::os::unix::io::IntoRawFd;
                    let fd = f.into_raw_fd();
                    if self.closefd.get() && unsafe { libc::close(fd) } != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                #[cfg(windows)]
                {
                    // RFC 0063: mirror the Unix detach-then-close discipline
                    // in the CRT fd model. `close_disk_file` defuses the
                    // `File`'s checked drop (`into_raw_handle`) and releases
                    // through the adopted CRT fd when `fileno()` minted one
                    // (the fd owns the handle), else `CloseHandle` directly.
                    // A stale handle/fd reports like Unix's `EBADF` instead
                    // of double closing.
                    use std::os::windows::io::IntoRawHandle;
                    if self.closefd.get() {
                        crate::stdlib::nt_support::close_disk_file(f)?;
                    } else {
                        // `closefd=False`: the caller keeps ownership; detach
                        // without closing (the registry entry, if any, stays
                        // keyed to the still-live handle).
                        let _ = f.into_raw_handle();
                    }
                }
                #[cfg(not(any(unix, windows)))]
                {
                    // No portable raw-fd detach here; closing is unavoidable.
                    drop(f);
                }
            }
        }
        Ok(())
    }

    /// Re-initialise a `FileIO` in place over a new descriptor. CPython's
    /// `FileIO.__init__` may be called again on a live object to re-point it
    /// at another fd (`test_io.test_fileio_closefd`). We first release the
    /// current descriptor honouring the *current* `closefd` (so a
    /// `closefd=False` stream never closes a borrowed fd), then adopt
    /// `new_backend` under the supplied `closefd`. `mode`/`binary` are fixed
    /// at construction, so a re-init that changes the access mode keeps the
    /// original mode string (FileIO is always binary, so this only matters for
    /// the rare read↔write re-init, which CPython itself rejects mid-stream).
    pub fn reinit_fileio(&self, new_backend: FileBackend, closefd: bool) {
        self.close();
        self.mem_changed();
        *self.backend.borrow_mut() = new_backend;
        self.closefd.set(closefd);
        *self.closed.borrow_mut() = false;
        self.write_buf.borrow_mut().clear();
        self.unlist_writer();
        self.read_ahead.borrow_mut().discard();
        self.text_plan.set(TextPlan::UNKNOWN);
        self.text_start_of_stream.set(true);
        *self.binary_buffer_cache.borrow_mut() = None;
    }

    /// The position of an open `BytesIO` with nothing read ahead or written
    /// to flush (its `tell()`), read guard-free; `None` for anything else.
    pub(crate) fn mem_bytes_tell(&self) -> Option<usize> {
        if self.io_kind.get() != IoKind::BytesIO {
            return None;
        }
        // SAFETY: guard-free views, each dropped at once (nothing here runs
        // code).
        unsafe {
            if self.closed.peek().is_none_or(|c| *c)
                || self.read_ahead.peek().is_none_or(|r| r.pending() != 0)
                || self.write_buf.peek().is_none_or(|w| !w.is_empty())
            {
                return None;
            }
            match self.backend.peek()? {
                FileBackend::MemBytes { pos, .. } => Some(*pos),
                _ => None,
            }
        }
    }

    /// `seek(at)` (from the start, `at` not negative) of such a stream: the
    /// position set as the full method sets it (past the end too), and
    /// `tell()` enabled. `None`, nothing touched, for anything else.
    pub(crate) fn mem_bytes_seek(&self, at: usize) -> Option<()> {
        self.mem_bytes_tell()?;
        let mut backend = self.backend.try_borrow_mut().ok()?;
        let FileBackend::MemBytes { pos, .. } = &mut *backend else {
            return None;
        };
        *pos = at;
        drop(backend);
        self.telling.set(true);
        Some(())
    }

    /// `read(want)` of an open, readable, buffered binary disk stream with
    /// nothing written to flush and no text sibling, when its read-ahead
    /// holds all `want` bytes: those bytes, consumed, with no system call
    /// and no code run (a leaf half's read). `None`, nothing touched, for
    /// anything else.
    pub(crate) fn read_ahead_pure(&self, want: usize) -> Option<Object> {
        if want == 0 || !self.binary || self.io_kind.get() == IoKind::Raw {
            return None;
        }
        // SAFETY: guard-free views, each dropped at once (nothing here runs
        // code).
        unsafe {
            if self.closed.peek().is_none_or(|c| *c)
                || self.write_buf.peek().is_none_or(|w| !w.is_empty())
                || self.binary_buffer_cache.peek().is_none_or(Option::is_some)
                || !matches!(self.backend.peek()?, FileBackend::Disk(_))
            {
                return None;
            }
        }
        if !self.mode.bytes().any(|b| b == b'r' || b == b'+') {
            return None;
        }
        let mut ra = self.read_ahead.try_borrow_mut().ok()?;
        if ra.pending() < want {
            return None;
        }
        let out = SharedSlice::from(&ra.rest()[..want]);
        ra.consume(want);
        Some(Object::Bytes(out))
    }

    /// `readinto` of `want` bytes into `copy`, when the read-ahead of an
    /// open, readable, buffered binary disk stream with nothing written to
    /// flush and no text sibling holds them all: `copy` is handed them and
    /// they are consumed, with no system call and no code run (a leaf
    /// half's read). `None`, nothing touched, for anything else.
    pub(crate) fn read_ahead_into(&self, want: usize, copy: impl FnOnce(&[u8])) -> Option<()> {
        if want == 0 || !self.binary || self.io_kind.get() == IoKind::Raw {
            return None;
        }
        // SAFETY: guard-free views, each dropped at once (nothing here runs
        // code).
        unsafe {
            if self.closed.peek().is_none_or(|c| *c)
                || self.write_buf.peek().is_none_or(|w| !w.is_empty())
                || self.binary_buffer_cache.peek().is_none_or(Option::is_some)
                || !matches!(self.backend.peek()?, FileBackend::Disk(_))
            {
                return None;
            }
        }
        if !self.mode.bytes().any(|b| b == b'r' || b == b'+') {
            return None;
        }
        let mut ra = self.read_ahead.try_borrow_mut().ok()?;
        if ra.pending() < want {
            return None;
        }
        copy(&ra.rest()[..want]);
        ra.consume(want);
        Some(())
    }

    /// `readinto` of up to `want` bytes from a buffered binary disk file
    /// through its read-ahead, as CPython's `BufferedReader` serves a read
    /// of less than half its buffer: `copy` is handed each run taken from
    /// the read-ahead (which one `read(2)` of a buffer's worth refills, with
    /// the GIL released and nothing of the caller's borrowed) and returns
    /// how much of it it took, until `want` bytes are taken or the file
    /// ends. The count taken, or `None` when another path must serve it
    /// (another backend or kind of stream, a larger read, a non-blocking
    /// descriptor with nothing taken yet).
    #[cfg(unix)]
    pub fn readinto_buffered(
        &self,
        want: usize,
        mut copy: impl FnMut(&[u8]) -> usize,
    ) -> Option<Result<usize, RuntimeError>> {
        use std::os::unix::io::AsRawFd;
        if want == 0 || !self.binary {
            return None;
        }
        let fd = match &*self.backend.borrow() {
            FileBackend::Disk(f) if self.io_kind.get() != IoKind::Raw => f.as_raw_fd(),
            _ => return None,
        };
        let room = self.buf_size.get().clamp(8192, 8192 * 1024);
        if want * 2 > room {
            return None;
        }
        if let Err(e) = self.check_open().and_then(|()| self.flush_write_buf()) {
            return Some(Err(e));
        }
        let lock = &self.fd_syscall_lock;
        let mut done = 0;
        while done < want {
            if self.read_ahead.borrow().pending() == 0 {
                if fd_is_nonblocking(fd) {
                    return (done != 0).then_some(Ok(done));
                }
                // (The storage leaves the cell for the read, as in
                // `fill_read_ahead`.)
                let mut buf = self.read_ahead.borrow_mut().begin_fill(room);
                let got = read_fd_into(fd, &mut buf, room, lock);
                self.read_ahead.borrow_mut().put_back(buf);
                match got {
                    Err(e) => return Some(Err(e)),
                    Ok(0) => break,
                    Ok(_) => {}
                }
            }
            let mut ra = self.read_ahead.borrow_mut();
            let k = (want - done).min(ra.pending());
            let took = copy(&ra.rest()[..k]).min(k);
            ra.consume(took);
            done += took;
            if took < k {
                break;
            }
        }
        Some(Ok(done))
    }

    /// Have `parse` take a value from the front of this buffered binary disk
    /// stream, through its read-ahead: it is handed the bytes waiting and
    /// says how many it used, or `None` when the value goes on past them,
    /// and is then called again with more. What it leaves stays in the
    /// read-ahead. `whole` tells from the first bytes whether the value is
    /// likely the rest of the file. `None` for another kind of stream, with
    /// nothing read.
    pub(crate) fn parse_ahead<T>(
        &self,
        whole: impl Fn(&[u8]) -> bool,
        mut parse: impl FnMut(&[u8], bool) -> Option<(usize, T)>,
    ) -> Option<Result<T, RuntimeError>> {
        if !self.binary || self.io_kind.get() == IoKind::Raw {
            return None;
        }
        #[cfg(unix)]
        let fd = {
            use std::os::unix::io::AsRawFd;
            match &*self.backend.borrow() {
                FileBackend::Disk(f) => f.as_raw_fd(),
                _ => return None,
            }
        };
        #[cfg(unix)]
        if fd_is_nonblocking(fd) {
            return None;
        }
        if !matches!(&*self.backend.borrow(), FileBackend::Disk(_)) {
            return None;
        }
        if let Err(e) = self.check_open().and_then(|()| self.flush_write_buf()) {
            return Some(Err(e));
        }
        let least = self.buf_size.get().clamp(8192, 8192 * 1024);
        // (The storage leaves the cell meanwhile, as in `fill_read_ahead`.)
        let mut ahead = std::mem::take(&mut *self.read_ahead.borrow_mut());
        let mut sized = false;
        let mut ended = false;
        let out = loop {
            let mut room = least.max(ahead.pending());
            let mut more = ahead.pending() == 0;
            if !more && !sized && whole(ahead.rest()) {
                sized = true;
                let len = match &*self.backend.borrow() {
                    FileBackend::Disk(f) => f.metadata().map_or(0, |m| m.len()),
                    _ => 0,
                };
                // (Only what is certain to be in the file's length: a value
                // short of it is parsed again, and one past it goes on.)
                if len > ahead.pending() as u64 && len <= 1 << 24 {
                    room = room.max(len as usize);
                    more = true;
                }
            }
            if !more || ended {
                match parse(ahead.rest(), ended) {
                    Some((used, value)) => {
                        ahead.consume(used);
                        break Ok(value);
                    }
                    None if ended => break Err(value_error("marshal data too short")),
                    None => {}
                }
            }
            if ahead.pos > 0 {
                ahead.buf.drain(..ahead.pos);
                ahead.pos = 0;
                ahead.plain = 0;
            }
            #[cfg(unix)]
            let got = {
                ahead.buf.reserve(room);
                read_fd_into(fd, &mut ahead.buf, room, &self.fd_syscall_lock)
            };
            #[cfg(not(unix))]
            let got = self.read_backend(Some(room)).map(|b| {
                ahead.buf.extend_from_slice(&b);
                b.len()
            });
            match got {
                Ok(n) => ended = n == 0,
                Err(e) => break Err(e),
            }
        };
        let mut cell = self.read_ahead.borrow_mut();
        if cell.pending() == 0 {
            *cell = ahead;
        } else {
            cell.put_back(ahead.take_all());
        }
        Some(out)
    }

    /// A sized binary read of a disk file with nothing parked, read straight
    /// into the `bytes` object's own storage: `Ok(Ok(bytes))` when one
    /// `read(2)` filled all `want` bytes, `Ok(Err(partial))` with what it
    /// read otherwise (end of file or a short read, for the caller to carry
    /// on with). `None` when another path must serve the read (another
    /// backend, read-ahead waiting, a would-block). The first read of the
    /// stream sets `PyFile`'s pre-read state as `read_bytes_opt` does.
    #[cfg(unix)]
    pub fn read_sized_shared(
        &self,
        want: usize,
    ) -> Option<Result<Result<Object, Vec<u8>>, RuntimeError>> {
        use std::os::unix::io::AsRawFd;
        if !(1..=1 << 24).contains(&want) {
            return None;
        }
        let fd = match &*self.backend.borrow() {
            FileBackend::Disk(f) if self.io_kind.get() != IoKind::Raw => f.as_raw_fd(),
            _ => return None,
        };
        if let Err(e) = self.check_open().and_then(|()| self.flush_write_buf()) {
            return Some(Err(e));
        }
        let lock = &self.fd_syscall_lock;
        // A read of less than half a buffer is served from the read-ahead,
        // which one `read(2)` of a buffer's worth fills, as CPython's
        // `BufferedReader` serves it (line reads share it).
        let room = self.buf_size.get().clamp(8192, 8192 * 1024);
        if want * 2 <= room {
            if self.read_ahead.borrow().pending() == 0 {
                if fd_is_nonblocking(fd) {
                    return None;
                }
                // (The storage leaves the cell for the read, as in
                // `fill_read_ahead`.)
                let mut buf = self.read_ahead.borrow_mut().begin_fill(room);
                let got = read_fd_into(fd, &mut buf, room, lock);
                self.read_ahead.borrow_mut().put_back(buf);
                match got {
                    Err(e) => return Some(Err(e)),
                    Ok(0) => return Some(Ok(Err(Vec::new()))),
                    Ok(_) => {}
                }
            }
            let mut ra = self.read_ahead.borrow_mut();
            let k = want.min(ra.pending());
            let out = SharedSlice::from(&ra.rest()[..k]);
            ra.consume(k);
            return Some(Ok(if k == want {
                Ok(Object::Bytes(out))
            } else {
                Err(out.to_vec())
            }));
        }
        if self.read_ahead.borrow().pending() != 0 {
            return None;
        }
        // One `read(2)` (retried on a signal): the count, or `usize::MAX`
        // for a would-block.
        let read = |dst: *mut u8| -> Result<usize, RuntimeError> {
            loop {
                let r = crate::gil::allow_threads_then(|| {
                    let _serialized = fd_lock(lock);
                    // SAFETY: `dst` has room for `want` bytes.
                    unsafe { libc::read(fd, dst.cast(), want) }
                });
                if r >= 0 {
                    return Ok(r as usize);
                }
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::EINTR) => service_pending_signals_io()?,
                    Some(code) if code == libc::EAGAIN || code == libc::EWOULDBLOCK => {
                        return Ok(usize::MAX)
                    }
                    _ => return Err(crate::error::io_error_to_py(&err)),
                }
            }
        };
        let mut got: Result<usize, RuntimeError> = Ok(0);
        let mut partial = Vec::new();
        // SAFETY: a full read writes all `want` bytes; after anything less
        // what came is copied out and the slice zeroed whole before it
        // drops unread.
        let full = unsafe {
            SharedSlice::<u8>::build_uninit(want, |dst| {
                got = read(dst);
                match got {
                    Ok(k) if k == want => {}
                    Ok(k) => {
                        if k < want {
                            partial = std::slice::from_raw_parts(dst, k).to_vec();
                        }
                        std::ptr::write_bytes(dst, 0, want);
                    }
                    Err(_) => std::ptr::write_bytes(dst, 0, want),
                }
            })
        };
        match got {
            Ok(k) if k == want => Some(Ok(Ok(Object::Bytes(full)))),
            Ok(usize::MAX) => None,
            Ok(_) => Some(Ok(Err(partial))),
            Err(e) => Some(Err(e)),
        }
    }

    /// A binary read to the end of a regular disk file, straight into the
    /// `bytes` object's own storage, sized by what `fstat` says is left: the
    /// bytes, or `None` when another path must serve it (another backend or
    /// kind of file, read-ahead waiting, a non-blocking descriptor, an empty
    /// or very large remainder). A file that grew or shrank meanwhile is
    /// read on to its end and copied.
    #[cfg(unix)]
    pub fn read_all_shared(&self) -> Option<Result<Object, RuntimeError>> {
        use std::os::unix::io::AsRawFd;
        let fd = match &*self.backend.borrow() {
            FileBackend::Disk(f) => f.as_raw_fd(),
            _ => return None,
        };
        if let Err(e) = self.check_open().and_then(|()| self.flush_write_buf()) {
            return Some(Err(e));
        }
        self.rewind_read_ahead();
        if self.read_ahead.borrow().pending() != 0 || fd_is_nonblocking(fd) {
            return None;
        }
        // SAFETY: plain queries of our own descriptor.
        let est = unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &raw mut st) != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return None;
            }
            let pos = libc::lseek(fd, 0, libc::SEEK_CUR);
            if pos < 0 || st.st_size <= pos as libc::off_t {
                return None;
            }
            (st.st_size - pos as libc::off_t) as usize
        };
        if est > 1 << 30 {
            return None;
        }
        let lock = &self.fd_syscall_lock;
        let read = |dst: *mut u8, room: usize| -> Result<usize, RuntimeError> {
            loop {
                let r = crate::gil::allow_threads_then(|| {
                    let _serialized = fd_lock(lock);
                    // SAFETY: `dst` has room for `room` bytes.
                    unsafe { libc::read(fd, dst.cast(), room) }
                });
                if r >= 0 {
                    return Ok(r as usize);
                }
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    service_pending_signals_io()?;
                    continue;
                }
                return Err(crate::error::io_error_to_py(&err));
            }
        };
        let mut done = 0usize;
        let mut failed: Option<RuntimeError> = None;
        // SAFETY: the bytes past `done` are zeroed before the slice can be
        // read; when it's kept, `done` is all of it.
        let full = unsafe {
            SharedSlice::<u8>::build_uninit(est, |dst| {
                while done < est {
                    match read(dst.add(done), est - done) {
                        Ok(0) => break,
                        Ok(k) => done += k,
                        Err(e) => {
                            failed = Some(e);
                            break;
                        }
                    }
                }
                std::ptr::write_bytes(dst.add(done), 0, est - done);
            })
        };
        if let Some(e) = failed {
            return Some(Err(e));
        }
        // The end of the file, or whatever it has gained since.
        let mut more = [0u8; 1];
        let extra = match read(more.as_mut_ptr(), 1) {
            Ok(k) => k,
            Err(e) => return Some(Err(e)),
        };
        if done == est && extra == 0 {
            return Some(Ok(Object::Bytes(full)));
        }
        let mut out = full[..done].to_vec();
        if extra > 0 {
            out.push(more[0]);
            match read_fd_intr(fd, None, lock) {
                Ok(rest) => out.extend_from_slice(&rest),
                Err(e) => return Some(Err(e)),
            }
        }
        Some(Ok(Object::new_bytes(out)))
    }

    /// Read up to `n` bytes from the backend; `None` reads everything.
    /// Returns bytes regardless of mode — the caller decides whether
    /// to wrap them as `str` (text mode) or `bytes` (binary mode).
    /// Non-blocking-aware variant of [`PyFile::read_bytes`] for the file
    /// `read()` method: a would-block on a non-blocking descriptor returns
    /// `Ok(None)` (so `BufferedReader.read()` yields `None` instead of raising
    /// `OSError(EAGAIN)`), while blocking descriptors and in-memory streams
    /// keep the exact `read_bytes` behaviour. Only descriptor-backed streams in
    /// `O_NONBLOCK` mode take the special path.
    pub fn read_bytes_opt(&self, n: Option<usize>) -> Result<Option<Vec<u8>>, RuntimeError> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            self.check_open()?;
            self.flush_write_buf()?;
            self.rewind_read_ahead();
            let parked = self.take_pushback(n);
            // A sized read is served by what's parked alone; a read to the
            // end goes on to the backend's remainder.
            if parked.is_some() && n.is_some() {
                return Ok(parked);
            }
            let raw_fd = match &*self.backend.borrow() {
                FileBackend::Disk(f) => Some(f.as_raw_fd()),
                _ => None,
            };
            if let (Some(fd), Some(want), None) = (raw_fd, n, &parked) {
                // A sized read is one `read(2)` whatever the descriptor's
                // mode: only a non-blocking one can answer "would block",
                // so there's no need to ask which it is first.
                return read_fd_sized(fd, want, &self.fd_syscall_lock);
            }
            if let Some(fd) = raw_fd {
                if fd_is_nonblocking(fd) {
                    let more = read_fd_nonblock(fd, n, &self.fd_syscall_lock)?;
                    return Ok(match (parked, more) {
                        (Some(mut parked), Some(more)) => {
                            parked.extend(more);
                            Some(parked)
                        }
                        (parked @ Some(_), None) => parked,
                        (None, more) => more,
                    });
                }
            }
            if let Some(mut parked) = parked {
                parked.extend(self.read_backend(None)?);
                return Ok(Some(parked));
            }
            self.read_backend(n).map(Some)
        }
        #[cfg(not(unix))]
        self.read_bytes(n).map(Some)
    }

    /// Serve bytes from the read-ahead. `Some(bytes)` is a complete short read
    /// (never mixed with a backend read: a pipe read returning fewer bytes
    /// than asked is always legal, and a seekable stream's read-ahead was
    /// given back before this is asked); `None` means nothing is waiting. A
    /// `None` size request drains all of it, and the caller appends the
    /// backend's remainder.
    fn take_pushback(&self, n: Option<usize>) -> Option<Vec<u8>> {
        let mut ra = self.read_ahead.borrow_mut();
        let pending = ra.pending();
        if pending == 0 {
            return None;
        }
        match n {
            Some(k) => Some(ra.take(k.min(pending))),
            None => Some(ra.take_all()),
        }
    }

    /// Give the read-ahead back to a seekable descriptor, so that its offset
    /// is the stream's position again. Everything that reads, writes or moves
    /// the offset other than a line read starts here. A descriptor that can't
    /// seek keeps its read-ahead, and reads drain it first.
    fn rewind_read_ahead(&self) {
        if self.read_ahead.borrow().pending() == 0 {
            return;
        }
        // Take the bytes out before the offset moves: the seek below waits
        // for the descriptor's lock with the GIL released, and another thread
        // reading this stream must not be served bytes the descriptor is
        // about to serve again.
        let parked = self.read_ahead.borrow_mut().take_all();
        let back = parked.len() as i64;
        #[cfg(unix)]
        let rewound = {
            use std::os::unix::io::AsRawFd;
            let fd = match &*self.backend.borrow() {
                FileBackend::Disk(f) => Some(f.as_raw_fd()),
                _ => None,
            };
            fd.is_some_and(|fd| {
                let lock = &self.fd_syscall_lock;
                crate::gil::allow_threads_then(|| {
                    let _serialized = fd_lock(lock);
                    unsafe { libc::lseek(fd, -(back as libc::off_t), libc::SEEK_CUR) >= 0 }
                })
            })
        };
        #[cfg(not(unix))]
        let rewound = match &mut *self.backend.borrow_mut() {
            FileBackend::Disk(f) => {
                use std::io::Seek;
                f.seek(std::io::SeekFrom::Current(-back)).is_ok()
            }
            _ => false,
        };
        if !rewound {
            self.read_ahead.borrow_mut().put_back(parked);
        }
    }

    /// Read the next block from the backend into the read-ahead, for a line
    /// read. Returns `false` at end of stream. A buffered stream over a
    /// descriptor asks for a buffer's worth in one `read(2)` and takes what
    /// comes, as CPython's `BufferedReader` does; a raw `FileIO` reads a byte,
    /// because its `readline` must leave the rest of a pipe to other readers.
    /// Standard input takes what the process's buffer for it holds: one
    /// `read(2)`'s worth, a line on a terminal.
    fn fill_read_ahead(&self) -> Result<bool, RuntimeError> {
        self.check_open()?;
        self.flush_write_buf()?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            enum Source {
                Fd(std::os::unix::io::RawFd),
                Stdin,
                Other,
            }
            let source = match &*self.backend.borrow() {
                FileBackend::Disk(f) if self.io_kind.get() != IoKind::Raw => {
                    Source::Fd(f.as_raw_fd())
                }
                FileBackend::Stdin => Source::Stdin,
                _ => Source::Other,
            };
            match source {
                Source::Fd(fd) => {
                    let room = self.buf_size.get().clamp(8192, 8192 * 1024);
                    // The storage leaves the cell for the read: the GIL is
                    // released across it, and a signal handler or another
                    // thread may read this stream meanwhile.
                    let mut buf = self.read_ahead.borrow_mut().begin_fill(room);
                    let got = read_fd_into(fd, &mut buf, room, &self.fd_syscall_lock);
                    self.read_ahead.borrow_mut().put_back(buf);
                    return got.map(|n| n > 0);
                }
                Source::Stdin => {
                    use std::io::BufRead;
                    let stdin = std::io::stdin();
                    let mut handle = stdin.lock();
                    let avail = handle
                        .fill_buf()
                        .map_err(|e| os_error(format!("read: {e}")))?;
                    if avail.is_empty() {
                        return Ok(false);
                    }
                    let take = avail.len();
                    let mut ra = self.read_ahead.borrow_mut();
                    let mut buf = ra.take_all();
                    buf.extend_from_slice(avail);
                    ra.put_back(buf);
                    handle.consume(take);
                    return Ok(true);
                }
                Source::Other => {}
            }
        }
        let byte = self.read_backend(Some(1))?;
        if byte.is_empty() {
            return Ok(false);
        }
        let mut ra = self.read_ahead.borrow_mut();
        let mut buf = ra.take_all();
        buf.extend_from_slice(&byte);
        ra.put_back(buf);
        Ok(true)
    }

    /// The next line of an in-memory stream, taken straight from its buffer;
    /// `None` for any other backend.
    fn mem_read_line(&self, end: LineEnd, limit: Option<usize>) -> Option<Vec<u8>> {
        fn cut(rest: &[u8], end: LineEnd, limit: Option<usize>) -> Vec<u8> {
            let n = line_take(rest, end, limit).unwrap_or(rest.len());
            rest[..n].to_vec()
        }
        // (A `StringIO`'s limit counts characters.)
        fn cut_text(rest: &[u8], end: LineEnd, limit: Option<usize>) -> Vec<u8> {
            cut(rest, end, utf8_limit(rest, limit))
        }
        match &mut *self.backend.borrow_mut() {
            FileBackend::MemBytes { data, pos } => {
                let d = data.borrow();
                let line = cut(d.get(*pos..).unwrap_or(&[]), end, limit);
                *pos += line.len();
                Some(line)
            }
            FileBackend::MemText { data, pos } => {
                let line = cut_text(data.as_bytes().get(*pos..).unwrap_or(&[]), end, limit);
                *pos += line.len();
                Some(line)
            }
            _ => None,
        }
    }

    pub fn read_bytes(&self, n: Option<usize>) -> Result<Vec<u8>, RuntimeError> {
        self.check_open()?;
        // Any staged writes must reach the descriptor before a read observes
        // the stream position (defensive; a pure `BufferedWriter` is not
        // readable, but keeps read-after-write coherent).
        self.flush_write_buf()?;
        self.rewind_read_ahead();
        if let Some(mut parked) = self.take_pushback(n) {
            // A read-to-EOF must not stop at the parked bytes.
            if n.is_none() {
                parked.extend(self.read_backend(None)?);
            }
            return Ok(parked);
        }
        self.read_backend(n)
    }

    /// [`PyFile::read_bytes`] past the read-ahead: read from the backend
    /// itself. The caller has checked the stream and flushed its writes.
    fn read_backend(&self, n: Option<usize>) -> Result<Vec<u8>, RuntimeError> {
        // Unix disk/pipe descriptors go through the PEP 475-aware raw read:
        // snapshot the fd under a short borrow, then read with the backend
        // released so a signal handler can run (and even touch this stream)
        // mid-call.
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let raw_fd = match &*self.backend.borrow() {
                FileBackend::Disk(f) => Some(f.as_raw_fd()),
                _ => None,
            };
            if let Some(fd) = raw_fd {
                return read_fd_intr(fd, n, &self.fd_syscall_lock);
            }
        }
        let mut backend = self.backend.borrow_mut();
        let mut buf = Vec::new();
        match (&mut *backend, n) {
            (FileBackend::Disk(f), Some(n)) => {
                buf.resize(n, 0);
                let read = f
                    .read(&mut buf)
                    .map_err(|e| crate::error::io_error_to_py(&e))?;
                buf.truncate(read);
            }
            (FileBackend::Disk(f), None) => {
                f.read_to_end(&mut buf)
                    .map_err(|e| crate::error::io_error_to_py(&e))?;
            }
            (FileBackend::MemBytes { data, pos }, None) => {
                let d = data.borrow();
                // The position can sit *past* the end after a seek beyond
                // EOF (legal for BytesIO); reading there yields b'' and
                // leaves the position untouched — never slice out of range.
                if *pos < d.len() {
                    buf.extend_from_slice(&d[*pos..]);
                    *pos = d.len();
                }
            }
            (FileBackend::MemBytes { data, pos }, Some(n)) => {
                let d = data.borrow();
                if *pos < d.len() {
                    let end = (*pos + n).min(d.len());
                    buf.extend_from_slice(&d[*pos..end]);
                    *pos = end;
                }
            }
            (FileBackend::MemText { data, pos }, None) => {
                let bytes = data.as_bytes();
                if *pos < bytes.len() {
                    buf.extend_from_slice(&bytes[*pos..]);
                    *pos = bytes.len();
                }
            }
            (FileBackend::MemText { data, pos }, Some(n)) => {
                // Raw *byte* semantics — callers that need character counts
                // (`read_text_n`) handle MemText themselves. Line iteration
                // (`read_line_bytes`) probes one byte at a time and would
                // drop trailing bytes of a multibyte char if this grouped by
                // character.
                let bytes = data.as_bytes();
                if *pos < bytes.len() {
                    let end = (*pos + n).min(bytes.len());
                    buf.extend_from_slice(&bytes[*pos..end]);
                    *pos = end;
                }
            }
            (FileBackend::Stdout(_) | FileBackend::Stderr(_), _) => {
                return Err(os_error("not readable"));
            }
            (FileBackend::Stdin, None) => {
                // RFC 0064 WS4 — a real console reads through the
                // UTF-16 bridge (`ReadConsoleW` + Ctrl-Z EOF), so
                // interactive input carries the full Unicode range
                // regardless of the console codepage.
                #[cfg(windows)]
                if let Some(result) = crate::stdlib::win_console::stdin_console_read(None) {
                    return result;
                }
                // Raw bytes (not `read_to_string`, which would reject non-UTF-8
                // binary data piped to `sys.stdin.buffer`). Text-mode callers
                // decode the result via `decode_text`.
                std::io::stdin()
                    .read_to_end(&mut buf)
                    .map_err(|e| os_error(format!("read: {e}")))?;
            }
            (FileBackend::Stdin, Some(n)) => {
                #[cfg(windows)]
                if let Some(result) = crate::stdlib::win_console::stdin_console_read(Some(n)) {
                    return result;
                }
                // Read up to `n` bytes, looping past short reads (pipes deliver
                // data in fragments) until we have `n` or hit EOF — matching
                // `BufferedReader.read(n)`. Honouring `n` (instead of draining
                // all of stdin) is what makes `sys.stdin.buffer.read(size)`
                // usable, e.g. `python -m gzip -d` over a pipe.
                let stdin = std::io::stdin();
                let mut handle = stdin.lock();
                buf.resize(n, 0);
                let mut filled = 0;
                while filled < n {
                    let got = handle
                        .read(&mut buf[filled..])
                        .map_err(|e| os_error(format!("read: {e}")))?;
                    if got == 0 {
                        break;
                    }
                    filled += got;
                }
                buf.truncate(filled);
            }
        }
        Ok(buf)
    }

    /// Read one raw, *untranslated* line's bytes, honoring the stream's
    /// `newline` policy for where a line ends — newline *translation* is
    /// applied later by [`decode_text`](Self::decode_text). An optional
    /// `limit` caps the bytes read (CPython `readline(size)`); a returned
    /// empty `Vec` means end-of-stream.
    ///
    /// Binary streams (and text pinned to `\n`) split on `\n` only; an
    /// explicit `\r`/`\r\n` newline pins that terminator; universal mode
    /// (`newline=None`) and the no-translation mode (`newline=""`) both split
    /// on `\r`, `\n`, *and* `\r\n` (CPython's `IncrementalNewlineDecoder`).
    /// `\r`/`\n` are ASCII and never occur as UTF-8 continuation bytes, so
    /// byte-level scanning never splits mid-character.
    pub fn read_line_bytes(&self, limit: Option<usize>) -> Result<Vec<u8>, RuntimeError> {
        let end = if self.binary {
            LineEnd::Lf
        } else {
            match self.newline.borrow().as_deref() {
                Some("\n") => LineEnd::Lf,
                Some("\r") => LineEnd::Cr,
                Some("\r\n") => LineEnd::CrLf,
                _ => LineEnd::Universal,
            }
        };
        self.check_open()?;
        if let Some(line) = self.mem_read_line(end, limit) {
            return Ok(line);
        }
        // Lines come out of the read-ahead, which the backend fills a block
        // at a time. A line the read-ahead doesn't finish needs the next
        // block: so does one ending in a `\r` at the block's edge in
        // universal mode, where a `\n` that follows belongs to it (CPython's
        // incremental newline decoder holds the `\r` back until the next
        // byte settles it, even across an EINTR-split pipe read:
        // test_file_eintr.test_readlines).
        // A text stream's limit counts characters, as CPython's does: for
        // UTF-8 that's a byte limit worked out on what's buffered. (The
        // single-byte codecs' characters are their bytes; a multi-byte
        // codec read through this path keeps the byte limit it had.)
        let chars = !self.binary
            && matches!(
                self.encoding.borrow().as_deref(),
                None | Some("utf-8" | "UTF-8" | "utf8")
            );
        loop {
            {
                let mut ra = self.read_ahead.borrow_mut();
                let cut = if chars {
                    utf8_limit(ra.rest(), limit)
                } else {
                    limit
                };
                if let Some(n) = line_take(ra.rest(), end, cut) {
                    return Ok(ra.take(n));
                }
            }
            if !self.fill_read_ahead()? {
                return Ok(self.read_ahead.borrow_mut().take_all());
            }
        }
    }

    /// Read one line and return it as a `bytes` object (binary mode) or a
    /// `str` (text mode), or `None` at EOF. Backs lazy file iteration
    /// (`for line in f`) for *both* modes — CPython's file object is its
    /// own iterator and a binary file yields `bytes` lines.
    pub fn readline_obj(&self) -> Result<Option<Object>, RuntimeError> {
        // Native file iteration (`for line in f`) must honour the same
        // incremental-decoder gate as explicit `readline()`, or a UTF-16/32
        // stream would be byte-scanned for newlines and mis-decoded (this is
        // the path the CSV parser and `readlines()` iterate through).
        if !self.binary && self.text_incr_active_gate() {
            let line = self.readline_text_incr(None)?;
            return Ok(if line.is_empty() {
                None
            } else {
                Some(Object::from_str(line))
            });
        }
        let out = self.read_line_bytes(None)?;
        if out.is_empty() {
            return Ok(None);
        }
        if self.binary {
            Ok(Some(Object::new_bytes(out)))
        } else {
            // Un-bridge PUA-window code points back to lone surrogates
            // (StringIO buffers that received surrogates, and
            // surrogate-producing error handlers). Gated so a genuine
            // plane-16 PUA character in a surrogate-free stream is not
            // misread as a bridged surrogate.
            let text = self.decode_text(out)?;
            if self.unbridge_on_read() {
                Ok(Some(crate::builtins::bridge_to_object(&text)))
            } else {
                Ok(Some(Object::from_str(text)))
            }
        }
    }

    /// Whether read paths must un-bridge PUA-window code points back to
    /// lone surrogates: an in-memory buffer that actually *received*
    /// bridged surrogates, or a decode error handler that can produce
    /// them. See [`Self::mem_bridged`].
    pub fn unbridge_on_read(&self) -> bool {
        if matches!(&*self.backend.borrow(), FileBackend::MemText { .. }) {
            return self.mem_bridged.get();
        }
        matches!(
            self.errors.borrow().as_deref(),
            Some("surrogateescape" | "surrogatepass")
        )
    }

    /// Write **all** of `data`, blocking as needed — the text-layer commit
    /// path. CPython's `TextIOWrapper.write` reports the full character count
    /// and pushes every encoded byte through the buffered layer, retrying
    /// partial writes and `EINTR` (running tripped signal handlers between
    /// attempts — test_io `check_interrupted_write_retry`). A raw single
    /// `write(2)` that a signal cuts short must therefore be resumed here,
    /// not surfaced as a short write.
    pub fn write_text_all(&self, data: &[u8]) -> Result<(), RuntimeError> {
        self.rewind_read_ahead();
        if self.is_write_buffered() {
            self.write_bytes(data)?;
            // CPython's `TextIOWrapper.write`: a line-buffered stream flushes
            // when the text holds a line end. (`write_through` only skips the
            // text layer's own pending list there; the buffered layer under
            // it still holds the bytes, as this one buffer does.)
            if !self.binary
                && self.is_line_buffered()
                && memchr::memchr2(b'\n', b'\r', data).is_some()
            {
                self.flush_write_buf()?;
            }
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            self.check_open()?;
            let raw_fd = match &*self.backend.borrow() {
                FileBackend::Disk(f) => Some(f.as_raw_fd()),
                _ => None,
            };
            if let Some(fd) = raw_fd {
                let mut pending = data.to_vec();
                return write_drain_fd_intr(fd, &mut pending, &self.fd_syscall_lock);
            }
        }
        let mut off = 0;
        while off < data.len() {
            let k = self.write_bytes(&data[off..])?;
            if k == 0 {
                break;
            }
            off += k;
        }
        Ok(())
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<usize, RuntimeError> {
        self.check_open()?;
        self.rewind_read_ahead();
        // Binary `BufferedWriter`: stage the write in the Python-level buffer
        // and only push to the descriptor once it fills (CPython
        // `BufferedWriter.write`). The bytes are *not* on the fd yet, so
        // `os.close(fileno())` discards them and a flush to a broken pipe
        // raises only here / at close.
        if self.is_write_buffered() {
            let bufsize = self.buf_size.get();
            // A write of at least a buffer's worth with nothing staged goes
            // to a blocking descriptor directly, as CPython's
            // `BufferedWriter` writes it, instead of through the buffer.
            #[cfg(unix)]
            if data.len() >= bufsize && self.write_buf.borrow().is_empty() {
                use std::os::unix::io::AsRawFd;
                let fd = match &*self.backend.borrow() {
                    FileBackend::Disk(f) => Some(f.as_raw_fd()),
                    _ => None,
                };
                if let Some(fd) = fd.filter(|&fd| !fd_is_nonblocking(fd)) {
                    // (Settles a text stream's `.buffer` sibling first.)
                    self.flush_write_buf()?;
                    if self.write_buf.borrow().is_empty() {
                        let (off, res) = write_slice_fd_intr(fd, data, &self.fd_syscall_lock);
                        if res.is_err() && off < data.len() {
                            // What a raising signal handler cut short waits
                            // in the buffer, as a flush leaves it.
                            self.write_buf.borrow_mut().extend_from_slice(&data[off..]);
                            let addr = std::ptr::from_ref(self) as usize;
                            if self.write_listed.get() != addr {
                                self.unlist_writer();
                                self.write_listed.set(addr);
                                pending_writers().push(addr);
                            }
                        }
                        res?;
                        return Ok(data.len());
                    }
                }
            }
            // Pre-flush if the buffer is already over size (a prior partial
            // non-blocking flush left it full). A `BlockingIOError` here means
            // none of `data` has been accepted yet, so it re-raises with
            // `characters_written == 0` (`_pyio.BufferedWriter.write`).
            if self.write_buf.borrow().len() > bufsize {
                if let Err(e) = self.flush_write_buf() {
                    if runtime_err_is_blocking(&e) {
                        let (errno, strerror) = runtime_err_eagain_info(&e);
                        return Err(crate::error::blocking_io_error_written(errno, &strerror, 0));
                    }
                    return Err(e);
                }
            }
            let before = self.write_buf.borrow().len();
            {
                let mut wb = self.write_buf.borrow_mut();
                wb.extend_from_slice(data);
            }
            let addr = std::ptr::from_ref(self) as usize;
            if self.write_listed.get() != addr && !data.is_empty() {
                // (A stream written before it reached its shared home is
                // listed under where it was: list it under where it is.)
                self.unlist_writer();
                self.write_listed.set(addr);
                pending_writers().push(addr);
            }
            let mut written = (self.write_buf.borrow().len() - before) as i64;
            if self.write_buf.borrow().len() >= bufsize {
                if let Err(e) = self.flush_write_buf() {
                    if runtime_err_is_blocking(&e) {
                        // Partial non-blocking write. If the (partially drained)
                        // buffer still exceeds the buffer size, accept what fits,
                        // discard the overage, and report `characters_written`;
                        // otherwise everything in `data` is committed and will be
                        // flushed later, so swallow the error and report the full
                        // write (`_pyio.BufferedWriter.write`,
                        // `test_io.test_nonblock_pipe_write_*`).
                        let cur = self.write_buf.borrow().len();
                        if cur > bufsize {
                            let overage = (cur - bufsize) as i64;
                            written -= overage;
                            self.write_buf.borrow_mut().truncate(bufsize);
                            let (errno, strerror) = runtime_err_eagain_info(&e);
                            return Err(crate::error::blocking_io_error_written(
                                errno, &strerror, written,
                            ));
                        }
                    } else {
                        return Err(e);
                    }
                }
            }
            return Ok(written.max(0) as usize);
        }
        let mut backend = self.backend.borrow_mut();
        let n = match &mut *backend {
            FileBackend::Disk(f) => f
                .write(data)
                .map_err(|e| crate::error::io_error_to_py(&e))?,
            FileBackend::MemBytes { data: buf, pos } => {
                // CPython's `bytesio.c` `write` runs `check_exports` first: a
                // `BytesIO` with a live `getbuffer()` export refuses *any*
                // write (it might re-size the shared buffer).
                bytearray_check_resizable(buf)?;
                // Writing nothing is a no-op — in particular it must not
                // zero-fill an overseek gap (test_memoryio.test_overseek:
                // `write(b'')` past EOF leaves getvalue() unchanged).
                if data.is_empty() {
                    return Ok(0);
                }
                self.mem_changed();
                let mut b = buf.borrow_mut();
                if *pos > b.len() {
                    // Seeked past EOF: writing zero-fills the gap (CPython
                    // `BytesIO`/`FileIO` sparse-write semantics).
                    b.resize(*pos, 0);
                }
                if *pos == b.len() {
                    b.extend_from_slice(data);
                } else {
                    let end = (*pos + data.len()).min(b.len());
                    b[*pos..end].copy_from_slice(&data[..end - *pos]);
                    if data.len() > end - *pos {
                        b.extend_from_slice(&data[end - *pos..]);
                    }
                }
                *pos += data.len();
                data.len()
            }
            FileBackend::MemText { data: buf, pos } => {
                let s = std::str::from_utf8(data)
                    .map_err(|_| value_error("StringIO requires utf-8 bytes"))?;
                // CPython `StringIO.write` overwrites *in place*, keeping any
                // tail beyond the written region ('h' over "Hello world"
                // yields "hello world", test_memoryio.write_ops), and pads a
                // past-the-end position with '\0' (test_overseek). Writing
                // nothing must not pad. The return value counts *bytes*
                // consumed — `write_text_all` loops on it; the char count
                // CPython reports is computed by the `file_write` surface.
                if s.is_empty() {
                    return Ok(0);
                }
                let n_chars = s.chars().count();
                if *pos > buf.len() {
                    let gap = *pos - buf.len();
                    buf.push_str(&"\0".repeat(gap));
                }
                buf.overwrite(*pos, s, n_chars);
                *pos += s.len();
                s.len()
            }
            FileBackend::Stdout(sink) => {
                // RFC 0064 WS4 — a real console gets the UTF-16 bridge
                // (`WriteConsoleW`), so the full Unicode range renders
                // regardless of the console codepage; redirected fds
                // keep the byte sink below.
                #[cfg(windows)]
                if let Some(result) = crate::stdlib::win_console::console_write(1, data) {
                    return result;
                }
                let mut s = sink.borrow_mut();
                let n = s
                    .write(data)
                    .map_err(|e| crate::error::io_error_to_py(&e))?;
                // `-u` / `PYTHONUNBUFFERED`: every write reaches the fd
                // immediately (Rust's stdout is otherwise line-buffered,
                // which would lose bytes on `os._exit`).
                if crate::vm_singletons::stdio_unbuffered() {
                    s.flush().map_err(|e| crate::error::io_error_to_py(&e))?;
                } else {
                    crate::vm_singletons::note_stdout_write(&data[..n]);
                }
                n
            }
            FileBackend::Stderr(sink) => {
                #[cfg(windows)]
                if let Some(result) = crate::stdlib::win_console::console_write(2, data) {
                    return result;
                }
                let mut s = sink.borrow_mut();
                let n = s
                    .write(data)
                    .map_err(|e| crate::error::io_error_to_py(&e))?;
                if crate::vm_singletons::stdio_unbuffered() {
                    s.flush().map_err(|e| crate::error::io_error_to_py(&e))?;
                }
                n
            }
            FileBackend::Stdin => return Err(os_error("not writable")),
        };
        Ok(n)
    }

    pub fn flush(&self) -> Result<(), RuntimeError> {
        self.check_open()?;
        // Drain the staged `BufferedWriter` bytes to the descriptor first.
        self.flush_write_buf()?;
        self.rewind_read_ahead();
        let mut backend = self.backend.borrow_mut();
        match &mut *backend {
            FileBackend::Disk(f) => f.flush().map_err(|e| crate::error::io_error_to_py(&e))?,
            FileBackend::Stdout(sink) => {
                sink.borrow_mut()
                    .flush()
                    .map_err(|e| crate::error::io_error_to_py(&e))?;
                // Rust's stdout swallows `EBADF` (std's `handle_ebadf`), so
                // a "successful" flush to a closed fd 1 silently dropped
                // any buffered tail. Surface it as the `OSError` CPython
                // raises (shutdown then reports "Exception ignored on
                // flushing sys.stdout" and exits 120).
                #[cfg(unix)]
                if crate::vm_singletons::take_stdout_pending()
                    && unsafe { libc::fcntl(1, libc::F_GETFD) } == -1
                {
                    let e = std::io::Error::from_raw_os_error(libc::EBADF);
                    return Err(crate::error::io_error_to_py(&e));
                }
            }
            FileBackend::Stderr(sink) => sink
                .borrow_mut()
                .flush()
                .map_err(|e| crate::error::io_error_to_py(&e))?,
            _ => {}
        }
        Ok(())
    }

    /// Read every byte remaining and decode as UTF-8. Convenience for
    /// stdlib helpers (e.g. `json.load`) that want text regardless of
    /// the file's nominal mode.
    pub fn read_text_all(&self) -> Result<String, RuntimeError> {
        let bytes = self.read_bytes(None)?;
        String::from_utf8(bytes).map_err(|_| value_error("invalid UTF-8 in input"))
    }

    /// Write a UTF-8 string as bytes. Mirrors `read_text_all` and is
    /// safe to call on any mode supporting writes.
    pub fn write_text(&self, s: &str) -> Result<usize, RuntimeError> {
        self.write_bytes(s.as_bytes())
    }

    /// Current position. Works for both in-memory buffers and disk files.
    ///
    /// `StringIO` positions are *character* counts at the Python surface
    /// (CPython addresses the UCS payload directly); the `MemText` backend
    /// stores a byte offset into its UTF-8 buffer, translated at this
    /// boundary by [`crate::text_buf::TextBuf`].
    pub fn position(&self) -> usize {
        // Staged `BufferedWriter` bytes sit logically after the descriptor
        // offset, so `tell()` counts them (CPython's `BufferedWriter.tell`
        // returns `raw.tell() + len(buffer)`).
        let (sib_pending, sib_ahead) = self.sibling_offsets().unwrap_or((0, 0));
        let pending = self.write_buf.borrow().len() + sib_pending;
        let ahead = self.read_ahead.borrow().pending() + sib_ahead;
        match &mut *self.backend.borrow_mut() {
            FileBackend::MemBytes { pos, .. } => *pos,
            // Public StringIO positions count characters, not bytes.
            FileBackend::MemText { data, pos } => data.char_of_byte(*pos),
            FileBackend::Disk(f) => {
                use std::io::Seek;
                (f.stream_position().map(|n| n as usize).unwrap_or(0) + pending)
                    .saturating_sub(ahead)
            }
            _ => 0,
        }
    }

    /// `f.tell()` — like [`position`](Self::position) but surfaces the OS error
    /// instead of swallowing it. CPython's `FileIO.tell` does an `lseek` and a
    /// pipe/FIFO descriptor raises `OSError(ESPIPE)`, which
    /// `test_io.test_optional_abilities` asserts for a non-seekable stream.
    pub fn tell(&self) -> Result<usize, RuntimeError> {
        let (sib_pending, sib_ahead) = self.sibling_offsets().unwrap_or((0, 0));
        let pending = self.write_buf.borrow().len() + sib_pending;
        // Bytes a line read took ahead of the stream's position (CPython's
        // `BufferedReader.tell` subtracts its unread buffer the same way).
        let ahead = self.read_ahead.borrow().pending() + sib_ahead;
        match &mut *self.backend.borrow_mut() {
            FileBackend::MemBytes { pos, .. } => Ok(*pos),
            FileBackend::MemText { data, pos } => Ok(data.char_of_byte(*pos)),
            FileBackend::Disk(f) => {
                use std::io::Seek;
                let p = f
                    .stream_position()
                    .map_err(|e| crate::error::io_error_to_py(&e))?;
                Ok((p as usize + pending).saturating_sub(ahead))
            }
            _ => Ok(0),
        }
    }

    /// Seek to absolute position. Returns the new position.
    pub fn seek(&self, offset: isize, whence: i32) -> Result<usize, RuntimeError> {
        self.check_open()?;
        // CPython's `BufferedWriter.seek` flushes the write buffer first so the
        // descriptor offset the seek is relative to is current.
        self.flush_write_buf()?;
        self.rewind_read_ahead();
        // Unix disk descriptors: serialize the offset move against this
        // file's in-flight GIL-released raw reads/writes (see
        // `fd_syscall_lock`) — an `lseek` interleaving with a concurrent
        // `write(2)`'s deposit/offset-advance window would desync the offset
        // from EOF just like the read/write race. The fd is snapshotted
        // under a short borrow (dropped before the GIL release, so a thread
        // we yield to can touch this stream without tripping the `RefCell`),
        // and the lock is only taken with the GIL released — its holder may
        // be blocked in a syscall indefinitely.
        #[cfg(unix)]
        let disk_fd = {
            use std::os::unix::io::AsRawFd;
            match &*self.backend.borrow() {
                FileBackend::Disk(f) => Some(f.as_raw_fd()),
                _ => None,
            }
        };
        #[cfg(unix)]
        if let Some(fd) = disk_fd {
            let lseek_whence = match whence {
                0 => libc::SEEK_SET,
                1 => libc::SEEK_CUR,
                2 => libc::SEEK_END,
                _ => return Err(value_error("invalid whence")),
            };
            let target = if whence == 0 {
                offset.max(0) as libc::off_t
            } else {
                offset as libc::off_t
            };
            let lock = &self.fd_syscall_lock;
            let r = crate::gil::allow_threads_then(|| {
                let _serialized = fd_lock(lock);
                unsafe { libc::lseek(fd, target, lseek_whence) }
            });
            if r < 0 {
                return Err(crate::error::io_error_to_py(
                    &std::io::Error::last_os_error(),
                ));
            }
            let result = r as usize;
            if !self.binary {
                self.text_start_of_stream.set(result == 0);
            }
            return Ok(result);
        }
        let result = {
            let mut backend = self.backend.borrow_mut();
            match &mut *backend {
                FileBackend::MemBytes { data, pos } => {
                    let dlen = data.borrow().len();
                    let new_pos = match whence {
                        // An absolute negative position is an error
                        // (`bytesio.c`); relative seeks clamp to 0 instead
                        // (test_memoryio.test_seek).
                        0 if offset < 0 => {
                            return Err(value_error(format!("negative seek value {offset}")))
                        }
                        0 => offset as usize,
                        1 => (*pos as isize + offset).max(0) as usize,
                        2 => (dlen as isize + offset).max(0) as usize,
                        _ => {
                            return Err(value_error(format!(
                                "invalid whence ({whence}, should be 0, 1 or 2)"
                            )))
                        }
                    };
                    // CPython's in-memory streams allow seeking *past* the end
                    // (the next write zero-fills the gap); don't clamp to `dlen`.
                    *pos = new_pos;
                    *pos
                }
                FileBackend::MemText { data, pos } => {
                    // Public positions are in *characters* (CPython
                    // `StringIO`); the stored `pos` stays a byte offset —
                    // see `TextBuf::byte_of_char`. Seeking past the end is
                    // legal (the next write pads with '\0', one byte per
                    // padded char, so the mapping stays consistent).
                    let new_char = match whence {
                        0 if offset < 0 => {
                            return Err(value_error(format!("Negative seek position {offset}")))
                        }
                        0 => offset as usize,
                        1 => (data.char_of_byte(*pos) as isize + offset).max(0) as usize,
                        2 => (data.count() as isize + offset).max(0) as usize,
                        _ => {
                            return Err(value_error(format!(
                                "Invalid whence ({whence}, should be 0, 1 or 2)"
                            )))
                        }
                    };
                    *pos = data.byte_of_char(new_char);
                    new_char
                }
                // Unix disk descriptors take the lock-serialized `lseek`
                // early-exit above; this arm serves the other platforms.
                FileBackend::Disk(f) => {
                    use std::io::Seek;
                    let whence_pos = match whence {
                        0 => std::io::SeekFrom::Start(offset.max(0) as u64),
                        1 => std::io::SeekFrom::Current(offset as i64),
                        2 => std::io::SeekFrom::End(offset as i64),
                        _ => return Err(value_error("invalid whence")),
                    };
                    f.seek(whence_pos)
                        .map_err(|e| crate::error::io_error_to_py(&e))? as usize
                }
                _ => return Err(os_error("stream is not seekable")),
            }
        };
        // BOM-once: seeking back to byte 0 returns a BOM-prefixing text encoder
        // to the start of the stream (so the next write re-emits the BOM); any
        // other position suppresses it (CPython's seek `encoding_start_of_stream`).
        if !self.binary {
            self.text_start_of_stream.set(result == 0);
        }
        Ok(result)
    }

    /// `truncate(size=None)` — resize the stream to `size` bytes (or the
    /// current position when `None`), returning the new size. The stream
    /// position is left unchanged, matching CPython's `IOBase.truncate`.
    /// Growing only extends an in-memory buffer; on disk it delegates to
    /// `ftruncate(2)` via `File::set_len`.
    pub fn truncate(&self, size: Option<u64>) -> Result<u64, RuntimeError> {
        self.check_open()?;
        self.flush()?;
        let mut backend = self.backend.borrow_mut();
        match &mut *backend {
            FileBackend::MemBytes { data, pos } => {
                // `truncate` re-sizes; refused while a `getbuffer()` view is
                // live (CPython `bytesio.c` `check_exports`).
                bytearray_check_resizable(data)?;
                let n = size.unwrap_or(*pos as u64) as usize;
                self.mem_changed();
                let mut d = data.borrow_mut();
                // `bytesio.c` only ever *shrinks*: a size beyond the end
                // leaves the buffer untouched, and the requested size is
                // returned either way (test_memoryio.test_truncate).
                if n < d.len() {
                    d.truncate(n);
                }
                Ok(n as u64)
            }
            FileBackend::MemText { data, pos } => {
                // `size` counts characters (StringIO); shrink-only and
                // return the requested size, like the bytes form.
                let n = size.unwrap_or_else(|| data.char_of_byte(*pos) as u64) as usize;
                let cut = data.byte_of_char(n);
                if cut < data.len() {
                    // (The position, in characters, stays where it is, past
                    // the new end or not.)
                    let at = data.char_of_byte(*pos);
                    data.truncate(cut);
                    *pos = data.byte_of_char(at);
                }
                Ok(n as u64)
            }
            FileBackend::Disk(f) => {
                use std::io::Seek;
                let n = match size {
                    Some(s) => s,
                    None => f
                        .stream_position()
                        .map_err(|e| crate::error::io_error_to_py(&e))?,
                };
                f.set_len(n).map_err(|e| crate::error::io_error_to_py(&e))?;
                Ok(n)
            }
            _ => Err(os_error("File or stream is not seekable")),
        }
    }

    /// Drop the cached `getvalue()` result: the in-memory buffer changed
    /// (or may change through a `getbuffer()` view).
    #[inline]
    pub(crate) fn mem_changed(&self) {
        // SAFETY: a guard-free view, dropped at once.
        if unsafe { self.mem_value.peek() }.is_some_and(|v| v.is_some()) {
            *self.mem_value.borrow_mut() = None;
        }
    }

    /// Seed the cached `getvalue()` result with the initial bytes object,
    /// so `BytesIO(b).getvalue()` returns `b` itself, as in CPython.
    pub(crate) fn mem_seed(&self, v: SharedSlice<u8>) {
        *self.mem_value.borrow_mut() = Some(v);
    }

    /// Extract the entire buffer of an in-memory StringIO/BytesIO.
    /// Used by `StringIO.getvalue()` / `BytesIO.getvalue()`.
    /// `getvalue()` of an open `BytesIO` when the value cached at the last
    /// call is still the buffer's: shared again, read through guard-free
    /// views. `None` otherwise (nothing cached, a buffer changed since or
    /// with a live `getbuffer()` view, a closed or other stream).
    pub(crate) fn mem_value_cached(&self) -> Option<Object> {
        // SAFETY: guard-free views, each dropped at once (nothing here runs
        // code).
        unsafe {
            if self.closed.peek().is_none_or(|c| *c) {
                return None;
            }
            let FileBackend::MemBytes { data, .. } = self.backend.peek()? else {
                return None;
            };
            let v = self.mem_value.peek()?.as_ref()?;
            if v.len() != data.peek()?.len() || bytearray_is_exported(data) {
                return None;
            }
            Some(Object::Bytes(v.clone()))
        }
    }

    pub fn getvalue(&self) -> Option<Object> {
        // (A `BytesIO`'s value read through views: nothing here runs code.)
        // SAFETY: the views end with this block; the cache store only
        // releases bytes.
        unsafe {
            if let Some(FileBackend::MemBytes { data, .. }) = self.backend.peek() {
                if let Some(d) = data.peek() {
                    let exported = bytearray_is_exported(data);
                    if !exported {
                        if let Some(Some(v)) = self.mem_value.peek() {
                            if v.len() == d.len() {
                                return Some(Object::Bytes(v.clone()));
                            }
                        }
                    }
                    let v = SharedSlice::from(d.as_slice());
                    if !exported {
                        if let Some(m) = self.mem_value.peek_mut() {
                            *m = Some(v.clone());
                        }
                    }
                    return Some(Object::Bytes(v));
                }
            }
        }
        match &*self.backend.borrow() {
            FileBackend::MemBytes { data, .. } => {
                let d = data.borrow();
                // A cached value is good while nothing has changed the
                // buffer: the mutators clear it, and a live `getbuffer()`
                // view (which can write in place) bypasses it.
                let exported = bytearray_is_exported(data);
                if !exported {
                    if let Some(v) = self.mem_value.borrow().as_ref() {
                        if v.len() == d.len() {
                            return Some(Object::Bytes(v.clone()));
                        }
                    }
                }
                let v = SharedSlice::from(d.as_slice());
                if !exported {
                    *self.mem_value.borrow_mut() = Some(v.clone());
                }
                Some(Object::Bytes(v))
            }
            // The buffer stores lone surrogates as bridged PUA code points
            // (so a Rust `String` can hold them); map them back to a `str`/
            // `WStr` here — but only when surrogates were actually written
            // (`mem_bridged`), so a genuine plane-16 PUA character
            // round-trips verbatim.
            FileBackend::MemText { data, .. } => Some(if self.mem_bridged.get() {
                crate::builtins::bridge_to_object(data)
            } else {
                Object::from_str(&**data)
            }),
            _ => None,
        }
    }

    /// `BytesIO.getbuffer()` — a *writable* `memoryview` aliasing the
    /// in-memory buffer (CPython's `bytesio_getbuffer`). Sharing the
    /// `Rc<RefCell<Vec<u8>>>` means writes through the view land in the
    /// stream, and the export keeps the buffer pinned (a subsequent
    /// `write`/`truncate` raises `BufferError`) until the view is released.
    pub fn getbuffer(&self) -> Result<Object, RuntimeError> {
        self.mem_changed();
        match &*self.backend.borrow() {
            FileBackend::MemBytes { data, .. } => Ok(Object::MemoryView(Rc::new(
                PyMemoryView::from_bytearray(data.clone()),
            ))),
            _ => Err(type_error("getbuffer() requires a BytesIO")),
        }
    }
}

impl fmt::Debug for PyFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<file {:?} mode={:?}>", self.name, self.mode)
    }
}

impl Drop for PyFile {
    fn drop(&mut self) {
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
        // An in-memory stream with nothing staged and no `.buffer` sibling
        // (every `io.BytesIO()`/`io.StringIO()`) has no descriptor to warn
        // about or close and nothing to flush. (`&mut self`: no borrow
        // bookkeeping needed to look.)
        if !matches!(self.backend.get_mut(), FileBackend::Disk(_))
            && self.write_buf.get_mut().is_empty()
            && self.binary_buffer_cache.get_mut().is_none()
            && self.write_listed.get() == 0
        {
            return;
        }
        // CPython's fileio/buffered/textio deallocators emit a
        // `ResourceWarning("unclosed file %R")` when an *open*, fd-backed
        // stream is reclaimed without an explicit `close()`/`with`
        // (`test_io.test_warn_on_dealloc{,_fd}`). Mirror it here, since a
        // leaked `PyFile`'s last `Rc` drop *is* its deallocation. Gates:
        //   * not finalizing — the interpreter-shutdown sweep tears down the
        //     `warnings` machinery and would otherwise re-enter a half-dead VM;
        //   * `!closed` — an explicit `close()` latches `closed=true` (and
        //     swaps the backend to an in-memory buffer), so a properly closed
        //     stream stays silent;
        //   * `closefd` — a borrowed descriptor (`FileIO(fd, closefd=False)`)
        //     is not ours to warn about;
        //   * a live `Disk` backend — in-memory `BytesIO`/`StringIO` and the
        //     std streams never carry an OS fd to leak.
        // The `closed`/backend gates also make this idempotent against the
        // fd close below and any re-entrant drop. The message is *enqueued*,
        // not emitted in place: a destructor runs at an arbitrary point (an
        // `Rc` can hit zero mid-instruction while a container is borrowed), so
        // synthesising the Python warning here would re-enter `warnings.warn`
        // and panic with `BorrowMutError`. The eval loop drains the queue at
        // its between-bytecodes safe point, matching CPython's dealloc timing;
        // during shutdown the module sweep in `run_shutdown_finalizers` drains
        // one last time (CPython's late "<sys>:0: ResourceWarning").
        if !*self.closed.borrow()
            && self.closefd.get()
            && matches!(&*self.backend.borrow(), FileBackend::Disk(_))
        {
            let addr = std::ptr::from_ref(self) as usize;
            let repr = self.repr_with_addr(addr);
            crate::vm_singletons::push_pending_resource_warning_with_source(
                format!("unclosed file {repr}"),
                addr,
            );
        }
        // Close any still-open OS descriptor *ourselves* rather than letting
        // Rust's `File` (an `OwnedFd`) run its checked drop. User code can
        // close the fd out from under us (`os.close(f.fileno())`), and Rust's
        // checked close aborts the whole process on a double close ("IO Safety
        // violation"). CPython models fds as plain ints where that is just
        // `EBADF`, so we close the raw fd and swallow the error. If `close()`
        // already ran the backend is an in-memory buffer (no-op here);
        // `closefd=False` detaches without closing.
        // Best-effort flush of any staged `BufferedWriter` bytes before the
        // descriptor is dropped, so data written but never explicitly flushed
        // still reaches disk (CPython relies on the buffer's deallocator).
        let _ = self.flush_write_buf();
        self.unlist_writer();
        #[cfg(unix)]
        {
            let Ok(mut backend) = self.backend.try_borrow_mut() else {
                return;
            };
            if matches!(&*backend, FileBackend::Disk(_)) {
                let old = std::mem::replace(
                    &mut *backend,
                    FileBackend::MemBytes {
                        data: Rc::new(RefCell::new(Vec::new())),
                        pos: 0,
                    },
                );
                if let FileBackend::Disk(f) = old {
                    use std::os::unix::io::IntoRawFd;
                    let fd = f.into_raw_fd();
                    if self.closefd.get() {
                        unsafe {
                            libc::close(fd);
                        }
                    }
                }
            }
        }
        #[cfg(windows)]
        {
            // RFC 0063: the Windows twin of the Unix drop path above —
            // detach the handle from the `File`, then release through the
            // adopted CRT fd (when `fileno()` minted one) or `CloseHandle`,
            // swallowing stale-descriptor errors like CPython's plain-int
            // fd model does.
            let Ok(mut backend) = self.backend.try_borrow_mut() else {
                return;
            };
            if matches!(&*backend, FileBackend::Disk(_)) {
                let old = std::mem::replace(
                    &mut *backend,
                    FileBackend::MemBytes {
                        data: Rc::new(RefCell::new(Vec::new())),
                        pos: 0,
                    },
                );
                if let FileBackend::Disk(f) = old {
                    if self.closefd.get() {
                        let _ = crate::stdlib::nt_support::close_disk_file(f);
                    } else {
                        use std::os::windows::io::IntoRawHandle;
                        let _ = f.into_raw_handle();
                    }
                }
            }
        }
    }
}

/// Concrete backing store for a [`PyFile`].
pub enum FileBackend {
    /// A real file on disk.
    Disk(std::fs::File),
    /// In-memory byte buffer (`io.BytesIO`). The data lives behind a shared
    /// `Rc<RefCell<Vec<u8>>>` (the same store a `bytearray`/`memoryview`
    /// uses) so `BytesIO.getbuffer()` can hand out a *writable* view that
    /// aliases the buffer — and the export-tracking machinery
    /// (`bytearray_is_exported`) makes resize-while-exported raise
    /// `BufferError`, matching CPython's `bytesio.c` `check_exports`.
    MemBytes {
        data: Rc<RefCell<Vec<u8>>>,
        pos: usize,
    },
    /// In-memory UTF-8 buffer (`io.StringIO`).
    MemText {
        data: crate::text_buf::TextBuf,
        pos: usize,
    },
    /// The interpreter's process stdout sink.
    Stdout(Rc<RefCell<dyn Write + Send + Sync>>),
    /// The interpreter's process stderr sink.
    Stderr(Rc<RefCell<dyn Write + Send + Sync>>),
    /// Process stdin (read-only).
    Stdin,
}

impl fmt::Debug for FileBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disk(_) => write!(f, "Disk"),
            Self::MemBytes { .. } => write!(f, "MemBytes"),
            Self::MemText { .. } => write!(f, "MemText"),
            Self::Stdout(_) => write!(f, "Stdout"),
            Self::Stderr(_) => write!(f, "Stderr"),
            Self::Stdin => write!(f, "Stdin"),
        }
    }
}

/// State of an [`Object::LazyIter`]. A separate struct (rather than
/// `PyIterator` variants) because stepping needs the interpreter, and
/// `PyIterator::next_value`'s 30+ call sites step without one — a lazy
/// adapter reaching them would silently read as exhausted.
#[derive(Debug)]
pub struct PyLazyIter {
    pub state: RefCell<LazyIterKind>,
    /// The Python class an exact `itertools` object reports
    /// (`type(chain(...)) is itertools.chain`). `None` for the builtin
    /// kinds (`map`, `filter`, `zip`, `enumerate`), whose types are
    /// native, and for the cores held by subclass instances.
    pub cls: Option<Rc<crate::types::TypeObject>>,
    /// Set once the frame JIT's classifier has found that none of the
    /// steps that step a generator in place can ever take this adapter
    /// (no generator among its sources, nor among theirs: see
    /// `seqiter::lazy_gen_lane`), so a loop over a plain adapter asks
    /// only this. A hint: a stale one costs a lane, never a result.
    pub no_gen_lane: std::sync::atomic::AtomicBool,
}

impl PyLazyIter {
    /// A classless adapter in `kind`'s initial state.
    pub fn new(kind: LazyIterKind) -> Self {
        Self {
            state: RefCell::new(kind),
            cls: None,
            no_gen_lane: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Whether this is one of the builtin adapters (`map`, `filter`,
    /// `zip`, `enumerate`) rather than an `itertools` object.
    pub fn is_builtin_kind(&self) -> bool {
        matches!(
            self.state.try_borrow().as_deref(),
            Ok(LazyIterKind::Map { .. }
                | LazyIterKind::Filter { .. }
                | LazyIterKind::Zip { .. }
                | LazyIterKind::Enumerate { .. })
        )
    }

    /// Whether this is a branch of an `itertools.tee`.
    pub fn is_tee(&self) -> bool {
        matches!(
            self.state.try_borrow().as_deref(),
            Ok(LazyIterKind::TeeBranch { .. })
        )
    }

    /// Visit every object the adapter keeps alive (the cycle GC's
    /// `tp_traverse`).
    pub fn gc_referents(&self, visit: &mut dyn FnMut(&Object)) {
        let Ok(state) = self.state.try_borrow() else {
            return;
        };
        let opt = |o: &Option<Object>, visit: &mut dyn FnMut(&Object)| {
            if let Some(o) = o {
                visit(o);
            }
        };
        match &*state {
            LazyIterKind::Islice { source, .. } => visit(source),
            LazyIterKind::Compress { data, selectors } => {
                visit(data);
                visit(selectors);
            }
            LazyIterKind::Repeat { obj, .. } => visit(obj),
            LazyIterKind::TeeBranch { block, .. } => visit(&Object::LazyIter(block.clone())),
            LazyIterKind::TeeBlock {
                source,
                items,
                next,
                ..
            } => {
                visit(source);
                for item in items {
                    visit(item);
                }
                if let Some(next) = &next.0 {
                    visit(&Object::LazyIter(next.clone()));
                }
            }
            LazyIterKind::Count { current, step } => {
                visit(current);
                visit(step);
            }
            LazyIterKind::Cycle { source, saved, .. } => {
                opt(source, visit);
                visit(&Object::List(saved.clone()));
            }
            LazyIterKind::Chain { source, active } => {
                opt(source, visit);
                opt(active, visit);
            }
            LazyIterKind::DropWhile { func, source, .. }
            | LazyIterKind::TakeWhile { func, source, .. }
            | LazyIterKind::FilterFalse { func, source }
            | LazyIterKind::StarMap { func, source }
            | LazyIterKind::Filter { func, source } => {
                visit(func);
                visit(source);
            }
            LazyIterKind::Pairwise { source, old } => {
                opt(source, visit);
                opt(old, visit);
            }
            LazyIterKind::Ahead { item, rest } => {
                opt(item, visit);
                visit(rest);
            }
            LazyIterKind::ZipLongest {
                iters, fillvalue, ..
            } => {
                for it in iters {
                    opt(it, visit);
                }
                visit(fillvalue);
            }
            LazyIterKind::Accumulate {
                source,
                func,
                total,
                initial,
            } => {
                visit(source);
                opt(func, visit);
                opt(total, visit);
                opt(initial, visit);
            }
            LazyIterKind::Product { pools, .. } => {
                // (The tuples, which may be the program's own: their items
                // are theirs, not the adapter's.)
                for p in pools {
                    visit(&Object::Tuple(p.clone()));
                }
            }
            LazyIterKind::Permutations { pool, .. }
            | LazyIterKind::Combinations { pool, .. }
            | LazyIterKind::Cwr { pool, .. } => visit(&Object::Tuple(pool.clone())),
            LazyIterKind::Batched { source, .. } => opt(source, visit),
            LazyIterKind::Map { func, iters, .. } => {
                visit(func);
                for it in iters {
                    visit(it);
                }
            }
            LazyIterKind::Zip {
                iters,
                result,
                spare,
                held,
                ..
            } => {
                for it in iters.iter().chain(held.iter()) {
                    visit(it);
                }
                for t in result.iter().chain(spare.iter()) {
                    visit(&Object::Tuple(t.clone()));
                }
            }
            LazyIterKind::Enumerate {
                source, count_big, ..
            } => {
                visit(source);
                opt(count_big, visit);
            }
            LazyIterKind::GroupBy {
                source,
                keyfunc,
                tgtkey,
                currkey,
                currvalue,
                ..
            } => {
                visit(source);
                visit(keyfunc);
                opt(tgtkey, visit);
                opt(currkey, visit);
                opt(currvalue, visit);
            }
            LazyIterKind::Grouper { parent, tgtkey } => {
                visit(&Object::LazyIter(parent.clone()));
                visit(tgtkey);
            }
            LazyIterKind::CallIter { pair } => {
                if let Some((callable, sentinel)) = pair {
                    visit(callable);
                    visit(sentinel);
                }
            }
        }
    }

    /// Python-visible type name (`type(islice(...)).__name__`).
    pub fn type_name(&self) -> &'static str {
        // A step in progress holds the state borrowed; the kind of a
        // builtin adapter never changes, so any name is as good there.
        let Ok(state) = self.state.try_borrow() else {
            return "iterator";
        };
        match &*state {
            LazyIterKind::Map { .. } => "map",
            LazyIterKind::Filter { .. } => "filter",
            LazyIterKind::Zip { .. } => "zip",
            LazyIterKind::Enumerate { .. } => "enumerate",
            LazyIterKind::Islice { .. } => "islice",
            LazyIterKind::Repeat { .. } => "repeat",
            LazyIterKind::TeeBranch { .. } => "_tee",
            LazyIterKind::TeeBlock { .. } => "_tee_dataobject",
            LazyIterKind::Count { .. } => "count",
            LazyIterKind::Cycle { .. } => "cycle",
            LazyIterKind::Chain { .. } => "chain",
            LazyIterKind::Ahead { .. } => "_ahead",
            LazyIterKind::Compress { .. } => "compress",
            LazyIterKind::DropWhile { .. } => "dropwhile",
            LazyIterKind::TakeWhile { .. } => "takewhile",
            LazyIterKind::FilterFalse { .. } => "filterfalse",
            LazyIterKind::StarMap { .. } => "starmap",
            LazyIterKind::Pairwise { .. } => "pairwise",
            LazyIterKind::ZipLongest { .. } => "zip_longest",
            LazyIterKind::Accumulate { .. } => "accumulate",
            LazyIterKind::Product { .. } => "product",
            LazyIterKind::Permutations { .. } => "permutations",
            LazyIterKind::Combinations { .. } => "combinations",
            LazyIterKind::Cwr { .. } => "combinations_with_replacement",
            LazyIterKind::Batched { .. } => "batched",
            LazyIterKind::GroupBy { .. } => "groupby",
            LazyIterKind::Grouper { .. } => "_grouper",
            LazyIterKind::CallIter { .. } => "callable_iterator",
        }
    }
}

/// How many items a block of a `tee` holds (CPython's `LINKCELLS`).
pub const TEE_BLOCK: usize = 57;

/// The block after another in a `tee`'s chain of them, once a branch has
/// gone past the first. Dropping a chain nobody walks any more frees its
/// blocks one after another, never one inside another.
#[derive(Debug, Default)]
pub struct TeeLink(pub Option<Rc<PyLazyIter>>);

impl Drop for TeeLink {
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(block) = next {
            next = if Rc::strong_count(&block) == 1 {
                match block.state.try_borrow_mut().as_deref_mut() {
                    Ok(LazyIterKind::TeeBlock { next, .. }) => next.0.take(),
                    _ => None,
                }
            } else {
                None
            };
        }
    }
}

#[derive(Debug)]
pub enum LazyIterKind {
    /// `itertools.islice(source, start, stop, step)` mid-iteration.
    /// `next_idx` is the source index of the next element to emit and
    /// `pos` the source index the underlying iterator will yield next;
    /// the gap between them is skipped on demand (CPython consumes
    /// skipped elements lazily, not at construction).
    Islice {
        source: Object,
        next_idx: u64,
        pos: u64,
        stop: Option<u64>,
        step: u64,
        done: bool,
    },
    /// Core of `itertools.repeat`: yield `obj` forever (`times` None)
    /// or `times` more times.
    Repeat { obj: Object, times: Option<i64> },
    /// One branch of `itertools.tee`: the [`Self::TeeBlock`] it reads and
    /// its next item's place there ([`TEE_BLOCK`] once it's done with it).
    TeeBranch { block: Rc<PyLazyIter>, index: usize },
    /// Some of the items that the branches of one `tee` share (CPython's
    /// `teedataobject`), itself held as an adapter so that the cycle
    /// collector meets it as one object, however many branches read it.
    /// Each branch holds the block it reads and a full block the next, so
    /// that items every branch has passed are let go.
    TeeBlock {
        source: Object,
        items: Vec<Object>,
        next: TeeLink,
        /// The source is being asked for an item: another branch that asks
        /// meanwhile is an error.
        busy: bool,
    },
    /// `itertools.count(current, step)` — values can be any numeric
    /// type (float, Decimal, Fraction), stepping goes through the
    /// interpreter's `+`.
    Count { current: Object, step: Object },
    /// `itertools.cycle`. `saved` aliases the Python wrapper's saved
    /// list storage; `firstpass` set means elements are already saved
    /// (don't re-append while draining `source`).
    Cycle {
        source: Option<Object>,
        saved: Rc<RefCell<Vec<Object>>>,
        index: usize,
        firstpass: bool,
    },
    /// `itertools.chain`: `source` iterates the iterables, `active`
    /// the current one. `source` None means fully exhausted.
    Chain {
        source: Option<Object>,
        active: Option<Object>,
    },
    /// An adapter's source with an item taken from it put back ahead
    /// (the frame JIT's in-place steps hand a step they can't finish to
    /// the general one this way, see `Interpreter::filter_put_back`):
    /// `item` first, then `rest`'s own steps as they are, its end and
    /// what that carries (`StopIteration(value)`) included. Only ever
    /// another adapter's source, never a value Python code holds.
    Ahead { item: Option<Object>, rest: Object },
    /// `itertools.compress(data, selectors)`.
    Compress { data: Object, selectors: Object },
    /// `itertools.dropwhile(func, source)`; `started` once the
    /// predicate has failed.
    DropWhile {
        func: Object,
        source: Object,
        started: bool,
    },
    /// `itertools.takewhile(func, source)`.
    TakeWhile {
        func: Object,
        source: Object,
        stopped: bool,
    },
    /// `itertools.filterfalse(func_or_None, source)`.
    FilterFalse { func: Object, source: Object },
    /// `itertools.starmap(func, source)`.
    StarMap { func: Object, source: Object },
    /// `itertools.pairwise(source)`.
    Pairwise {
        source: Option<Object>,
        old: Option<Object>,
    },
    /// `itertools.zip_longest(*iters, fillvalue=...)`; exhausted slots
    /// become `None`.
    ZipLongest {
        iters: Vec<Option<Object>>,
        fillvalue: Object,
        numactive: usize,
    },
    /// `itertools.accumulate(source, func, initial=...)`.
    Accumulate {
        source: Object,
        func: Option<Object>,
        total: Option<Object>,
        initial: Option<Object>,
    },
    /// `itertools.product` over materialised pools.
    Product {
        pools: Vec<crate::object::SharedTuple>,
        indices: Vec<usize>,
        started: bool,
        stopped: bool,
    },
    /// `itertools.permutations(pool, r)` (Sedgewick's cycles algorithm,
    /// like CPython).
    Permutations {
        pool: crate::object::SharedTuple,
        r: usize,
        indices: Vec<usize>,
        cycles: Vec<usize>,
        started: bool,
        stopped: bool,
    },
    /// `itertools.combinations(pool, r)`.
    Combinations {
        pool: crate::object::SharedTuple,
        r: usize,
        indices: Vec<usize>,
        started: bool,
        stopped: bool,
    },
    /// `itertools.combinations_with_replacement(pool, r)`.
    Cwr {
        pool: crate::object::SharedTuple,
        r: usize,
        indices: Vec<usize>,
        started: bool,
        stopped: bool,
    },
    /// `itertools.batched(source, n, strict)`.
    Batched {
        source: Option<Object>,
        n: usize,
        strict: bool,
    },
    /// The builtin `map(func, *iterables)`: `iters` holds each
    /// argument's iterator; `strict` is 3.14's `strict=True`.
    Map {
        func: Object,
        iters: Vec<Object>,
        strict: bool,
    },
    /// The builtin `filter(func_or_None, iterable)`.
    Filter { func: Object, source: Object },
    /// The builtin `zip(*iterables, strict=...)`. `result` is the last
    /// tuple produced, refilled in place when nothing else holds it
    /// (CPython's `zip_next` reuses its result tuple the same way).
    /// `held` is what a step in progress already took from the first
    /// sources: the frame JIT's direct step leaves it when a later source
    /// needs the general step (see `Interpreter::lazy_gen_pair`), which
    /// takes it at once.
    Zip {
        iters: Vec<Object>,
        strict: bool,
        result: Option<SharedTuple>,
        /// The result before `result`, kept to refill once its holder
        /// lets go: a loop that binds each tuple (`for t in zip(xs, ys)`)
        /// still holds `result` when it asks for the next, so the two
        /// take turns and no step allocates.
        spare: Option<SharedTuple>,
        held: Vec<Object>,
        /// Whether no source is another's alias (the same iterator passed
        /// twice), decided at the first native step: the sources never
        /// change, and comparing every pair at every step made
        /// `zip(*rows)` quadratic in its rows.
        distinct: Option<bool>,
    },
    /// The builtin `enumerate(iterable, start)` over a source only the
    /// interpreter can step (a generator, a user iterator); a native
    /// source is a `PyIterator::Enumerate`. `count_big` is engaged once
    /// the counter leaves `i64` (it then holds the next index).
    Enumerate {
        source: Object,
        count: i64,
        count_big: Option<Object>,
    },
    /// `itertools.groupby(source, key)`. `None` fields are CPython's
    /// cleared (NULL) ones; `currgrouper` identifies the live group
    /// (held weakly: a grouper holds its parent). `grouper_cls` is the
    /// class new groupers report.
    GroupBy {
        source: Object,
        keyfunc: Object,
        tgtkey: Option<Object>,
        currkey: Option<Object>,
        currvalue: Option<Object>,
        currgrouper: Option<crate::sync::Weak<PyLazyIter>>,
        grouper_cls: Option<Rc<crate::types::TypeObject>>,
    },
    /// One group of a `groupby` (`itertools._grouper`).
    Grouper {
        parent: Rc<PyLazyIter>,
        tgtkey: Object,
    },
    /// `iter(callable, sentinel)` (CPython's `callable_iterator`): the
    /// callable and the sentinel, both let go once a result equals the
    /// sentinel or the callable raises `StopIteration` (CPython's
    /// `calliter_iternext` clears them).
    CallIter { pair: Option<(Object, Object)> },
}

/// State of an active iterator. Slim by design — every iterable
/// type implements its own iteration here (no Python-level iterator
/// protocol yet).
///
/// (`repr(u8)`: the discriminant is the first byte, which the frame JIT's
/// in-line `FOR_ITER` steps test; see `frame_jit::iter_layout`.)
#[derive(Debug, Clone)]
#[repr(u8)]
pub enum PyIterator {
    List {
        items: Rc<RefCell<Vec<Object>>>,
        index: usize,
        /// Keepalive for a list-*subclass* source: `items` is only the
        /// native payload, so the subclass instance (and its `__del__`)
        /// is pinned here while the iterator lives (test_list
        /// test_free_after_iterating). Boxed to keep the variant small.
        owner: Option<Box<Object>>,
    },
    Tuple {
        items: crate::object::SharedTuple,
        index: usize,
    },
    Str {
        s: SharedStr,
        index: usize,
    },
    Range {
        current: i64,
        stop: i64,
        step: i64,
    },
    /// Range whose bounds don't all fit `i64` — the slow sibling of
    /// `Range` (which stays `i64` so the FOR_ITER inline cache pushes
    /// machine ints without conversion checks).
    RangeHuge {
        current: i128,
        stop: i128,
        step: i128,
    },
    /// Range with bounds past `i128` (CPython's `longrange_iterator`,
    /// e.g. `iter(range(1 << 1000))` — test_range). Boxed to keep the
    /// `PyIterator` enum small for the common variants.
    RangeBig {
        current: Box<BigInt>,
        stop: Box<BigInt>,
        step: Box<BigInt>,
    },
    /// Live iterator over a dict (CPython's `dictiterobject`): walks the
    /// table by entry index rather than snapshotting, so it pins no
    /// key/value `Rc`s of its own — an overwritten value is freed promptly
    /// even mid-loop (`test_oob_indexing_dictiter_iternextitem` relies on
    /// `d[k] = None` firing the old value's `__del__` during iteration),
    /// and the cycle GC can trace `iter -> dict -> elements`
    /// (`test_container_iterator`).
    DictKeys {
        /// What each step yields: the key, the value, or a `(key, value)`
        /// tuple — one iterator shape backs `iter(d)`, `iter(d.keys())`,
        /// `iter(d.values())` and `iter(d.items())` so all of them share
        /// the mutation trip-wires below.
        kind: DictViewKind,
        index: usize,
        /// The live source dict. Detached (set to `None`) on exhaustion,
        /// like CPython clearing `di_dict` on the first StopIteration, so
        /// a later mutation can't resurrect the iterator or trip its
        /// guards.
        dict: Option<Rc<RefCell<DictData>>>,
        /// `len()` of `dict` at iterator creation; a later mismatch trips
        /// the "changed size during iteration" error (CPython's
        /// `di_used != ma_used` guard).
        len: usize,
        /// Structural-version subscription, established lazily by the
        /// first checked `__next__` (internal drains that use the
        /// unchecked path never pay for it). A version change with the
        /// *same* size — `del d[k]; d[k] = v` mid-loop — raises
        /// `RuntimeError: dictionary keys changed during iteration`,
        /// matching CPython's tombstone-based detection.
        watch: Option<DictWatch>,
        /// Keepalive for a dict-*subclass* source: `dict` above is only
        /// the native payload, so the subclass instance (and its
        /// `__del__`) must be pinned here for the iterator's lifetime
        /// (test_dict test_free_after_iterating).
        owner: Option<Object>,
        /// `reversed(d)` / `reversed(d.items())` …: `index` then counts
        /// *down* (it holds the number of entries still to yield). The
        /// watch is taken eagerly so a `clear()` + refill before the
        /// first step exhausts the cursor silently, like CPython's
        /// `di_pos >= dk_nentries` bail-out
        /// (test_dict.test_reversed_dict_after_clear_and_restore).
        reverse: bool,
        /// An `OrderedDict` iterator (see `stdlib::collections_odict`):
        /// `dict` is the od's order (keys only) and this its dict payload,
        /// from which the values and items kinds read each key's value (a
        /// key the payload lost raises `KeyError`, as in CPython). The
        /// watch is taken at creation, and a structural change of the
        /// order raises `OrderedDict mutated during iteration` in either
        /// direction. `len` is then the payload's size at creation, as
        /// CPython's `di_size` is `PyODict_SIZE`.
        odict: Option<Rc<RefCell<DictData>>>,
    },
    Bytes {
        data: SharedSlice<u8>,
        index: usize,
    },
    /// Live view over a bytearray (CPython's `bytearray_iterator`
    /// tracks the buffer, so clearing the bytearray exhausts a
    /// half-consumed iterator — issue 27443).
    ByteArray {
        data: Rc<RefCell<Vec<u8>>>,
        index: usize,
    },
    /// Lazy `enumerate(...)`. Holds a *shared* handle to the wrapped
    /// iterator so consuming the enumerate also advances the original
    /// (CPython: `enumerate(it)` yields from the same `it`, leaving it
    /// positioned right after the last item produced).
    Enumerate {
        inner: Rc<RefCell<PyIterator>>,
        count: i64,
        /// Engaged when the counter can't ride in an `i64` — a big
        /// `start` (`enumerate(x, sys.maxsize + 1)`) or an overflowing
        /// increment. `count` is ignored while this is `Some`.
        count_big: Option<Box<BigInt>>,
    },
    /// `reversed(seq)` — yields `items[index]`, `items[index-1]`, … down
    /// to `items[0]`. `items` is held in *forward* order (matching
    /// CPython's `list_reverseiterator`, whose `__reduce__` is
    /// `(reversed, (forward_seq,), index)`); `index` counts down and the
    /// backing vector is detached on exhaustion.
    Reversed {
        items: Rc<RefCell<Vec<Object>>>,
        index: i64,
        /// Keepalive for a list-*subclass* source (see [`Self::List`]).
        owner: Option<Box<Object>>,
    },
    /// Shared handle onto an existing `Object::Iter`'s cursor: `iter(it)
    /// is it` in Python, so any consumer draining the handle must advance
    /// the original object too (`heapq.nlargest` zips a prefix off `it`
    /// and then scans the tail with `for elem in it`). Cloning the cursor
    /// instead would silently fork the position.
    Shared(Rc<RefCell<PyIterator>>),
    /// Generic subclass keepalive: `inner` iterates a builtin-container
    /// *subclass*'s native payload, and `owner` pins the subclass
    /// instance so its `__del__` can't fire while the iterator is live;
    /// the pin drops on exhaustion, running the finalizer at CPython's
    /// timing (support.check_free_after_iterating — tuple / str / bytes
    /// / bytearray / set subclasses; `List`/`Reversed`/`DictKeys` carry
    /// dedicated `owner` slots instead).
    KeepAlive {
        inner: Rc<RefCell<PyIterator>>,
        owner: Option<Object>,
    },
    /// Live iterator over a mutable `set` (CPython's `setiterobject`).
    /// Unlike the snapshot iterators above it keeps the *set object*
    /// alive and walks it by slot index, so (a) the cycle GC can trace
    /// `iter -> set -> elements` (`test_container_iterator`) and (b) a
    /// size change between `__next__` calls is detected against the
    /// `len` snapshot and raises `RuntimeError: Set changed size during
    /// iteration` (`test_changingSizeWhileIterating`), exactly like
    /// `setiter_iternext` comparing `si_used` to `so->used`.
    Set {
        set: Rc<RefCell<SetData>>,
        index: usize,
        /// `so->used` at iterator creation; a later mismatch is the
        /// "changed size during iteration" trip-wire.
        len: usize,
    },
    /// Lazy line iterator over an open file object. In CPython a file *is*
    /// its own iterator and reads exactly one line per `__next__`, so we
    /// hold the `PyFile` and stream line-by-line rather than draining the
    /// whole stream up front. This is required for (a) pipes / growing
    /// files / `sys.stdin` where eager draining would block until EOF, and
    /// (b) binary-mode files, which must yield `bytes` lines (CPython makes
    /// binary files iterable too — `multiprocessing.resource_tracker.main`
    /// does `for line in open(fd, 'rb')`).
    File {
        file: Rc<PyFile>,
    },
    /// The first steps over a sequence whose lasting cursor needs a copy of
    /// it: a frozenset's items, or a tuple's, `str`'s, `bytes`', or
    /// `bytearray`'s read back to front. `next(iter(s))` and a loop left
    /// early copy nothing; a longer walk turns into the copy's cursor (see
    /// [`Self::settle`]).
    Early {
        /// A `FrozenSet`, walked forward, or the sequence `reversed` got.
        src: Object,
        /// The next item's place in a frozenset; for the others, how much of
        /// `src` is left before the cursor, in items (a `str`'s, in bytes).
        at: usize,
        steps: u8,
    },
}

/// The steps an [`PyIterator::Early`] takes before it settles.
const EARLY_STEPS: u8 = 2;

/// The longest sequence that is copied at once: below it a loop's own lanes
/// from the first step on are worth more than the copy.
pub(crate) const EARLY_LEN: usize = 256;

/// The item [`PyIterator::Early`]'s next step yields, and where that step
/// leaves its cursor.
fn early_step(src: &Object, at: usize) -> Option<(Object, usize)> {
    if let Object::FrozenSet(s) = src {
        return s.get_index(at).map(|k| (k.0.clone(), at + 1));
    }
    let i = at.checked_sub(1)?;
    let byte = |b: u8| Object::Int(i64::from(b));
    Some(match src {
        Object::Tuple(t) => (t.get(i)?.clone(), i),
        Object::Bytes(b) => (byte(*b.get(i)?), i),
        // (Read as it now is, as CPython reads any sequence.)
        Object::ByteArray(b) => (byte(*b.borrow().get(i)?), i),
        Object::Str(s) => {
            let ch = s.get(..at)?.chars().next_back()?;
            (Object::from_char(ch), at - ch.len_utf8())
        }
        Object::WStr(cps) => (Object::str_from_codepoints(vec![*cps.get(i)?]), i),
        _ => return None,
    })
}

/// The empty store an exhausted list or reverse iterator detaches to:
/// one per thread, shared, so a loop's end allocates nothing (CPython
/// clears `it_seq`). Nothing writes to a detached iterator's store, and
/// `__reduce__` reports a fresh list for an empty one, so no one sees it
/// shared. (Never dropped: its thread's exit runs no destructor.)
#[inline]
pub(crate) fn detached_store() -> Rc<RefCell<Vec<Object>>> {
    thread_local! {
        static EMPTY: std::mem::ManuallyDrop<Rc<RefCell<Vec<Object>>>> =
            std::mem::ManuallyDrop::new(Rc::new(RefCell::new(Vec::new())));
    }
    EMPTY.with(|e| Rc::clone(e))
}

/// An `enumerate` iterator's next index, its count then stepped (past a
/// machine word, into `count_big`).
fn enumerate_index(count: &mut i64, count_big: &mut Option<Box<BigInt>>) -> Object {
    if let Some(b) = count_big {
        let cur = (**b).clone();
        **b += 1;
        return Object::Long(Rc::new(cur));
    }
    let i = *count;
    match count.checked_add(1) {
        Some(n) => *count = n,
        None => *count_big = Some(Box::new(BigInt::from(i) + 1)),
    }
    Object::Int(i)
}

impl PyIterator {
    /// An iterator over the sequence `src` from its end (`src` one of the
    /// kinds [`Self::Early`] names).
    pub(crate) fn early_reversed(src: Object) -> Self {
        let at = match &src {
            Object::Tuple(t) => t.len(),
            Object::Bytes(b) => b.len(),
            Object::ByteArray(b) => b.borrow().len(),
            Object::Str(s) => s.len(),
            Object::WStr(cps) => cps.len(),
            _ => 0,
        };
        PyIterator::Early { src, at, steps: 0 }
    }

    /// Whether this is what `reversed(seq)` returned.
    pub(crate) fn is_reversed(&self) -> bool {
        match self {
            PyIterator::Reversed { .. } => true,
            PyIterator::Early { src, .. } => !matches!(src, Object::FrozenSet(_)),
            _ => false,
        }
    }

    /// Turn an [`Self::Early`] into the cursor over a copy that the loops'
    /// own lanes step (a `bytearray`, which may change, keeps being read
    /// where it is). Any other iterator is left as it is.
    pub(crate) fn settle(&mut self) {
        let PyIterator::Early { src, at, .. } = &*self else {
            return;
        };
        let at = *at;
        let settled = match src {
            Object::ByteArray(_) => return,
            Object::FrozenSet(s) => PyIterator::List {
                items: Rc::new(RefCell::new(s.iter().map(|k| k.0.clone()).collect())),
                index: at,
                owner: None,
            },
            src => {
                let items: Vec<Object> = match src {
                    Object::Tuple(t) => t.get(..at).unwrap_or(&[]).to_vec(),
                    Object::Bytes(b) => b
                        .get(..at)
                        .unwrap_or(&[])
                        .iter()
                        .map(|&b| Object::Int(i64::from(b)))
                        .collect(),
                    Object::Str(s) => s
                        .get(..at)
                        .unwrap_or("")
                        .chars()
                        .map(Object::from_char)
                        .collect(),
                    Object::WStr(cps) => cps
                        .get(..at)
                        .unwrap_or(&[])
                        .iter()
                        .map(|&c| Object::str_from_codepoints(vec![c]))
                        .collect(),
                    _ => Vec::new(),
                };
                PyIterator::Reversed {
                    index: items.len() as i64 - 1,
                    items: Rc::new(RefCell::new(items)),
                    owner: None,
                }
            }
        };
        // (The copy holds every item, so the sequence's release runs
        // nothing.)
        *self = settled;
    }

    /// The sequence of an [`Self::Early`] from `reversed`, and the index of
    /// its next item (-1 past the last).
    pub(crate) fn early_place(&self) -> Option<(Object, i64)> {
        let PyIterator::Early { src, at, .. } = self else {
            return None;
        };
        let left = match src {
            Object::FrozenSet(_) => return None,
            Object::Str(s) => s.get(..*at).map_or(0, |s| s.chars().count()),
            _ => *at,
        };
        Some((src.clone(), left as i64 - 1))
    }

    /// Whether the next step runs no code, whatever it finds: one of a
    /// built-in container's own cursors, whose end lets go of no container
    /// that nothing else holds.
    #[must_use]
    pub fn steps_quietly(&self) -> bool {
        match self {
            PyIterator::List {
                items, owner: None, ..
            } => Rc::strong_count(items) > 1,
            PyIterator::DictKeys {
                dict: Some(d),
                owner: None,
                odict: None,
                ..
            } => Rc::strong_count(d) > 1,
            PyIterator::Reversed {
                items, owner: None, ..
            } => Rc::strong_count(items) > 1,
            PyIterator::Set { set, .. } => Rc::strong_count(set) > 1,
            PyIterator::Tuple { .. } | PyIterator::Range { .. } | PyIterator::Str { .. } => true,
            _ => false,
        }
    }

    /// Pull the next value out of the iterator, or `None` if exhausted.
    pub fn next_value(&mut self) -> Option<Object> {
        // A plain cursor with an item left (a list's, a tuple's, a
        // range's), ahead of the general step, whose dispatch over every
        // kind of iterator cost each item some 70 instructions.
        if let Some(v) = self.pure_next() {
            return Some(v);
        }
        self.next_value_slow()
    }

    /// [`Self::next_value`] past a plain cursor's item.
    #[inline(never)]
    fn next_value_slow(&mut self) -> Option<Object> {
        match self {
            PyIterator::List {
                items,
                index,
                owner,
            } => {
                let next = items.borrow().get(*index).cloned();
                match next {
                    Some(v) => {
                        *index += 1;
                        Some(v)
                    }
                    None => {
                        // Exhausted. Detach from the backing list so a
                        // later `append`/`extend` can't resurrect the
                        // iterator — CPython clears `it_seq` on the first
                        // StopIteration and the iterator stays empty. The
                        // subclass keepalive drops with it, running its
                        // `__del__` here like CPython freeing the list
                        // (test_free_after_iterating).
                        *items = crate::object::detached_store();
                        *owner = None;
                        None
                    }
                }
            }
            PyIterator::Tuple { items, index } => {
                let v = items.get(*index).cloned()?;
                *index += 1;
                Some(v)
            }
            PyIterator::Str { s, index } => str_cursor_step(s, index),
            PyIterator::Range {
                current,
                stop,
                step,
            } => {
                let exhausted = if *step > 0 {
                    *current >= *stop
                } else if *step < 0 {
                    *current <= *stop
                } else {
                    true
                };
                if exhausted {
                    return None;
                }
                let v = *current;
                *current += *step;
                Some(Object::Int(v))
            }
            PyIterator::RangeHuge {
                current,
                stop,
                step,
            } => {
                let exhausted = if *step > 0 {
                    *current >= *stop
                } else if *step < 0 {
                    *current <= *stop
                } else {
                    true
                };
                if exhausted {
                    return None;
                }
                let v = *current;
                // Advancing past the final value can cross i128's boundary
                // even though every yielded value and the stop are valid.
                // Such an advance is necessarily beyond the stop, so exhaust.
                *current = current.checked_add(*step).unwrap_or(*stop);
                Some(int_from_i128(v))
            }
            PyIterator::RangeBig {
                current,
                stop,
                step,
            } => {
                let zero = BigInt::from(0);
                let exhausted = if **step > zero {
                    **current >= **stop
                } else if **step < zero {
                    **current <= **stop
                } else {
                    true
                };
                if exhausted {
                    return None;
                }
                let v = (**current).clone();
                **current += &**step;
                Some(Object::int_from_bigint(v))
            }
            PyIterator::DictKeys {
                kind,
                index,
                dict,
                owner,
                reverse,
                odict,
                ..
            } => {
                let d = dict.as_ref()?;
                // An `OrderedDict`'s values or items: each value comes from
                // the payload by key (unchecked, a lost key ends the walk;
                // the checked step raises instead — `od_step`).
                if let (Some(payload), DictViewKind::Values | DictViewKind::Items) = (odict, *kind)
                {
                    let i = if *reverse {
                        index.checked_sub(1)
                    } else {
                        Some(*index)
                    };
                    let key = i.and_then(|i| d.borrow().get_index(i).map(|(k, _)| k.0.clone()));
                    let Some(key) = key else {
                        *dict = None;
                        *owner = None;
                        return None;
                    };
                    let value = crate::builtins::dict_lookup(payload, &key).ok().flatten()?;
                    if *reverse {
                        *index -= 1;
                    } else {
                        *index += 1;
                    }
                    return Some(match kind {
                        DictViewKind::Values => value,
                        _ => Object::new_tuple_array([key, value]),
                    });
                }
                let entry = if *reverse {
                    if *index == 0 {
                        None
                    } else {
                        d.borrow()
                            .get_index(*index - 1)
                            .map(|(k, v)| (k.0.clone(), v.clone()))
                    }
                } else {
                    d.borrow()
                        .get_index(*index)
                        .map(|(k, v)| (k.0.clone(), v.clone()))
                };
                match entry {
                    Some((k, v)) => {
                        if *reverse {
                            *index -= 1;
                        } else {
                            *index += 1;
                        }
                        Some(match kind {
                            DictViewKind::Keys => k,
                            DictViewKind::Values => v,
                            DictViewKind::Items => Object::new_tuple_array([k, v]),
                        })
                    }
                    None => {
                        // Exhausted: detach from the dict (CPython clears
                        // `di_dict` on the first StopIteration) so a later
                        // mutation can't resurrect the cursor or trip the
                        // mutation guards. The subclass keepalive drops
                        // with it — CPython frees the dict object here,
                        // running its `__del__` (test_free_after_iterating
                        // expects that ordering).
                        *dict = None;
                        *owner = None;
                        None
                    }
                }
            }
            PyIterator::Bytes { data, index } => {
                let v = data.get(*index).copied()?;
                *index += 1;
                Some(Object::Int(i64::from(v)))
            }
            PyIterator::ByteArray { data, index } => {
                let v = data.borrow().get(*index).copied();
                match v {
                    Some(v) => {
                        *index += 1;
                        Some(Object::Int(i64::from(v)))
                    }
                    None => {
                        // Exhausted. Detach from the buffer so a later
                        // `append` can't resurrect the iterator —
                        // CPython clears `it_seq` on first StopIteration.
                        // `usize::MAX` marks the detached state so
                        // `__reduce__` emits the exhausted form.
                        *data = Rc::new(RefCell::new(Vec::new()));
                        *index = usize::MAX;
                        None
                    }
                }
            }
            PyIterator::Enumerate {
                inner,
                count,
                count_big,
            } => {
                let v = inner.borrow_mut().next_value()?;
                Some(Object::new_tuple_array([
                    enumerate_index(count, count_big),
                    v,
                ]))
            }
            PyIterator::Shared(inner) => inner.borrow_mut().next_value(),
            PyIterator::KeepAlive { inner, owner } => {
                let v = inner.borrow_mut().next_value();
                if v.is_none() {
                    // Exhausted: drop the subclass pin so its `__del__`
                    // runs now, like CPython freeing the container on
                    // the iterator's first StopIteration.
                    *owner = None;
                }
                v
            }
            // Lazy file line. The error channel is `next_value_checked`
            // (used by FOR_ITER / `next()`); the rare internal drain that
            // calls `next_value` treats a read error as end-of-stream.
            PyIterator::File { file } => {
                let is_text = !file.binary;
                if is_text {
                    file.telling.set(false);
                    // What the in-place step reads next time (as the
                    // general `readline` works it out).
                    file.prepare_text_plan();
                }
                let line = file.readline_obj().ok().flatten();
                if is_text && line.is_none() {
                    file.telling.set(file.seekable());
                }
                line
            }
            PyIterator::Set { set, index, .. } => {
                let v = set.borrow().get_index(*index).map(|k| k.0.clone());
                match v {
                    Some(v) => {
                        *index += 1;
                        Some(v)
                    }
                    None => None,
                }
            }
            PyIterator::Early { src, at, steps } => {
                let Some((v, next)) = early_step(src, *at) else {
                    // (A frozenset's end stays the end; the others' too,
                    // `bytearray`s that grow included.)
                    // The sequence is let go, as CPython lets it go: no
                    // `__setstate__` starts it over.
                    if !matches!(src, Object::FrozenSet(_)) {
                        *at = 0;
                        *src = Object::new_bytes(Vec::new());
                    }
                    return None;
                };
                *at = next;
                *steps = steps.saturating_add(1);
                if *steps == EARLY_STEPS {
                    self.settle();
                }
                Some(v)
            }
            PyIterator::Reversed {
                items,
                index,
                owner,
            } => {
                if *index < 0 {
                    *items = crate::object::detached_store();
                    *owner = None;
                    return None;
                }
                let v = items.borrow().get(*index as usize).cloned();
                match v {
                    Some(val) => {
                        *index -= 1;
                        Some(val)
                    }
                    None => {
                        // Index out of range (list shrank): exhaust + detach.
                        *items = crate::object::detached_store();
                        *index = -1;
                        *owner = None;
                        None
                    }
                }
            }
        }
    }

    /// Whether the next step yields an item without running code or
    /// failing: no mutation guard to trip, no subclass keepalive or
    /// container to release, no stream to read, and an item left.
    pub fn pure_ready(&self) -> bool {
        match self {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => items.try_borrow().is_ok_and(|v| *index < v.len()),
            PyIterator::Tuple { items, index } => *index < items.len(),
            PyIterator::Str { s, index } => *index < s.len(),
            PyIterator::Range {
                current,
                stop,
                step,
            } => (*step > 0 && current < stop) || (*step < 0 && current > stop),
            PyIterator::Bytes { data, index } => *index < data.len(),
            PyIterator::ByteArray { data, index } => {
                data.try_borrow().is_ok_and(|d| *index < d.len())
            }
            PyIterator::Reversed {
                items,
                index,
                owner: None,
            } => {
                *index >= 0
                    && items
                        .try_borrow()
                        .is_ok_and(|v| (*index as usize) < v.len())
            }
            PyIterator::Early { src, at, .. } => early_step(src, *at).is_some(),
            PyIterator::Enumerate { inner, .. }
            | PyIterator::Shared(inner)
            | PyIterator::KeepAlive { inner, .. } => {
                inner.try_borrow().is_ok_and(|i| i.pure_ready())
            }
            // A set's next element while the set keeps its size (a change
            // is the checked step's to raise).
            PyIterator::Set { set, index, len } => set
                .try_borrow()
                .is_ok_and(|s| s.len() == *len && s.get_index(*index).is_some()),
            // A plain dict's forward iterator past its first (checked) step,
            // its dict unchanged and an entry left: the step `next_value`
            // takes is the checked one's.
            PyIterator::DictKeys {
                index,
                dict: Some(d),
                len,
                watch: Some(w),
                reverse: false,
                odict: None,
                ..
            } => {
                !w.changed()
                    && d.try_borrow()
                        .is_ok_and(|data| data.len() == *len && data.get_index(*index).is_some())
            }
            // An `OrderedDict`'s forward iterator whose next key the payload
            // finds natively (see `od_peek`).
            PyIterator::DictKeys { odict: Some(_), .. } => self.od_peek_with(|_, _| ()).is_some(),
            _ => false,
        }
    }

    /// An `OrderedDict` forward iterator's next key and, for its values
    /// and items, the key's value in the payload, handed to `f`: while
    /// the order is as the iterator saw it at creation and the key a
    /// `str` or `int` the payload finds by native equality, the entry
    /// `od_step` would take, read with nothing that runs code. `None`
    /// otherwise.
    #[inline]
    fn od_peek_with<R>(&self, f: impl FnOnce(&Object, Option<&Object>) -> R) -> Option<R> {
        let PyIterator::DictKeys {
            kind,
            index,
            dict: Some(d),
            len,
            watch: Some(w),
            reverse: false,
            odict: Some(main),
            ..
        } = self
        else {
            return None;
        };
        if w.changed() {
            return None;
        }
        // SAFETY: reads that run no code, ending with this call.
        let order = unsafe { d.peek() }?;
        // SAFETY: as above.
        let main = unsafe { main.peek() }?;
        if main.len() != *len {
            return None;
        }
        let (k, _) = order.get_index(*index)?;
        if matches!(kind, DictViewKind::Keys) {
            return Some(f(&k.0, None));
        }
        let probe = LeafProbe::new(&k.0)?;
        let v = main.get_hot(&probe)?;
        Some(f(&k.0, Some(v)))
    }

    /// [`Self::pure_peek`] of an `OrderedDict`'s forward iterator (see
    /// [`Self::od_peek_with`]).
    #[inline(never)]
    fn od_peek(&self) -> Option<Object> {
        let PyIterator::DictKeys { kind, .. } = self else {
            return None;
        };
        let kind = *kind;
        self.od_peek_with(|k, v| match (kind, v) {
            (DictViewKind::Values, Some(v)) => Some(crate::clone_hot(v)),
            (DictViewKind::Items, Some(v)) => Some(Object::new_tuple_array([
                crate::clone_hot(k),
                crate::clone_hot(v),
            ])),
            (DictViewKind::Keys, _) => Some(crate::clone_hot(k)),
            _ => None,
        })
        .flatten()
    }

    /// The item [`Self::pure_ready`] promises, without taking it: the
    /// plain sequence cursors and a checked dict iterator over an
    /// unchanged dict only (`None` for any other iterator).
    #[inline]
    pub fn pure_peek(&self) -> Option<Object> {
        // (A dict's cursor by itself: the many-armed match below costs
        // twice its read.)
        if matches!(self, PyIterator::DictKeys { odict: None, .. }) {
            self.dict_peek()
        } else if matches!(self, PyIterator::DictKeys { .. }) {
            self.od_peek()
        } else {
            self.pure_peek_general()
        }
    }

    /// [`Self::pure_peek`] of a plain dict's forward iterator past its
    /// first (checked) step, its dict unchanged (as `pure_ready` takes
    /// it): the item `next_value` would take.
    #[inline(never)]
    fn dict_peek(&self) -> Option<Object> {
        let PyIterator::DictKeys {
            kind,
            index,
            dict: Some(d),
            len,
            watch: Some(w),
            reverse: false,
            odict: None,
            ..
        } = self
        else {
            return None;
        };
        if w.changed() {
            return None;
        }
        // SAFETY: a read that runs no code.
        let data = unsafe { d.peek() }?;
        if data.len() != *len {
            return None;
        }
        let (k, v) = match data.get_index_dense(*index) {
            Some(entry) => entry,
            None => data.get_index(*index)?,
        };
        Some(match kind {
            DictViewKind::Keys => crate::clone_hot(&k.0),
            DictViewKind::Values => crate::clone_hot(v),
            DictViewKind::Items => {
                Object::new_tuple_array([crate::clone_hot(&k.0), crate::clone_hot(v)])
            }
        })
    }

    fn pure_peek_general(&self) -> Option<Object> {
        match self {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                // SAFETY: a read that runs no code.
                unsafe { items.peek() }?.get(*index).cloned()
            }
            PyIterator::Tuple { items, index } => items.get(*index).cloned(),
            PyIterator::Range {
                current,
                stop,
                step,
            } => ((*step > 0 && current < stop) || (*step < 0 && current > stop))
                .then_some(Object::Int(*current)),
            // (An ASCII byte is a whole character wherever it stands: the
            // table's string for it, with no slice checked or decoded.)
            PyIterator::Str { s, index } => {
                let lead = *s.as_bytes().get(*index)?;
                Object::char_at_lead(s, *index, lead).map(|(ch, _)| ch)
            }
            // (A `bytes` object's items are small ints.)
            PyIterator::Bytes { data, index } => {
                data.get(*index).map(|&b| Object::Int(i64::from(b)))
            }
            // (A `bytearray`'s byte as the buffer now holds it.)
            PyIterator::ByteArray { data, index } => {
                // SAFETY: as above.
                let b = *unsafe { data.peek() }?.get(*index)?;
                Some(Object::Int(i64::from(b)))
            }
            PyIterator::Reversed {
                items,
                index,
                owner: None,
            } if *index >= 0 => {
                // SAFETY: as above.
                unsafe { items.peek() }?.get(*index as usize).cloned()
            }
            // A set's, as `pure_ready` takes it.
            PyIterator::Set { set, index, len } => {
                // SAFETY: as above.
                let s = unsafe { set.peek() }?;
                if s.len() != *len {
                    return None;
                }
                s.get_index(*index).map(|k| k.0.clone())
            }
            // (A subclass's instance: its value's cursor.)
            // SAFETY: as above.
            PyIterator::KeepAlive { inner, .. } => unsafe { inner.peek() }?.pure_peek_general(),
            _ => None,
        }
    }

    /// How many items a plain dict's, dict view's or set's iterator has
    /// left (forward or reversed), where taking them runs no code: `None`
    /// for any other iterator, an `OrderedDict`'s or a subclass instance's,
    /// and one whose dict or set changed since it was made (its checked
    /// step raises).
    pub(crate) fn table_left(&self) -> Option<usize> {
        match self {
            PyIterator::DictKeys {
                index,
                dict: Some(d),
                len,
                watch,
                reverse,
                owner: None,
                odict: None,
                ..
            } => {
                if watch.as_ref().is_some_and(DictWatch::changed) {
                    return None;
                }
                // SAFETY: a read that runs no code.
                let data = unsafe { d.peek() }?;
                if data.len() != *len {
                    return None;
                }
                Some(if *reverse {
                    (*index).min(*len)
                } else {
                    len.saturating_sub(*index)
                })
            }
            PyIterator::Set { set, index, len } => {
                // SAFETY: as above.
                let s = unsafe { set.peek() }?;
                if s.len() != *len {
                    return None;
                }
                Some(len.saturating_sub(*index))
            }
            _ => None,
        }
    }

    /// The entries a forward cursor [`Self::table_left`] counts has left,
    /// read where they lie: `None` for a reversed one, for a table with
    /// removed entries in its list (see [`Self::table_rest_upto`]), and
    /// wherever `table_left` is.
    pub(crate) fn table_view(&self) -> Option<TableView<'_>> {
        self.table_left()?;
        match self {
            PyIterator::DictKeys {
                kind,
                index,
                dict: Some(d),
                reverse: false,
                ..
            } => {
                // SAFETY: a read that runs no code.
                let rest = unsafe { d.peek() }?.dense_entries()?.get(*index..)?;
                Some(match kind {
                    DictViewKind::Keys => TableView::Keys(rest),
                    DictViewKind::Values => TableView::Values(rest),
                    DictViewKind::Items => TableView::Items(rest),
                })
            }
            PyIterator::Set { set, index, .. } => {
                // SAFETY: as above.
                let rest = unsafe { set.peek() }?.dense_entries()?.get(*index..)?;
                Some(TableView::Set(rest))
            }
            _ => None,
        }
    }

    /// Move past the items that a plain cursor (of a list, a tuple, a text,
    /// a range, or an unchanged dict or set) has left: its next step finds
    /// the end. Any other is left as it was.
    pub(crate) fn skip_rest(&mut self) {
        self.settle();
        match self {
            Self::List {
                items,
                index,
                owner: None,
            } => {
                if let Ok(xs) = items.try_borrow() {
                    *index = xs.len().max(*index);
                }
            }
            Self::Tuple { items, index } => *index = items.len().max(*index),
            Self::Str { s, index } => *index = s.len().max(*index),
            Self::Bytes { data, index } => *index = data.len().max(*index),
            Self::Range {
                current,
                stop,
                step,
            } if (*step > 0 && *current < *stop) || (*step < 0 && *current > *stop) => {
                let (c, s, by) = (i128::from(*current), i128::from(*stop), i128::from(*step));
                let n = ((s - c).abs() - 1) / by.abs() + 1;
                if let Ok(end) = i64::try_from(c + n * by) {
                    *current = end;
                }
            }
            _ => {
                if let Some(n) = self.table_left() {
                    self.table_rest_skip(n);
                }
            }
        }
    }

    /// Every item [`Self::table_left`] counts, as the iterator's steps
    /// would yield them, the iterator untouched (see
    /// [`Self::table_rest_skip`]).
    pub(crate) fn table_rest(&self) -> Option<Vec<Object>> {
        self.table_rest_upto(usize::MAX)
    }

    /// The first `limit` of the items [`Self::table_rest`] returns.
    pub(crate) fn table_rest_upto(&self, limit: usize) -> Option<Vec<Object>> {
        let left = self.table_left()?.min(limit);
        match self {
            PyIterator::DictKeys {
                kind,
                index,
                dict: Some(d),
                reverse,
                ..
            } => {
                // SAFETY: a read that runs no code (the clones run none).
                let data = unsafe { d.peek() }?;
                let item = |(k, v): (&DictKey, &Object)| match kind {
                    DictViewKind::Keys => k.0.clone(),
                    DictViewKind::Values => v.clone(),
                    DictViewKind::Items => Object::new_tuple_array([k.0.clone(), v.clone()]),
                };
                // (Sized once: the adapters below don't report a length.)
                let mut out = Vec::with_capacity(left);
                if *reverse {
                    // (Down from the entry below its position.)
                    let top = (*index).min(data.len());
                    out.extend(data.iter().take(top).skip(top - left).map(item));
                    out.reverse();
                } else {
                    out.extend(data.iter().skip(*index).take(left).map(item));
                }
                Some(out)
            }
            PyIterator::Set { set, index, .. } => {
                // SAFETY: as above.
                let s = unsafe { set.peek() }?;
                let mut out = Vec::with_capacity(left);
                out.extend(s.iter().skip(*index).take(left).map(|k| k.0.clone()));
                Some(out)
            }
            _ => None,
        }
    }

    /// The keys an `OrderedDict` key iterator (`iter(od)`, `reversed(od)`)
    /// has left over an order unchanged since it was made, in the order
    /// its steps yield them (step past them with [`Self::table_rest_skip`]):
    /// `None` for any other iterator, or once the order or the dict
    /// changed (its checked step's error).
    pub(crate) fn odict_keys_rest(&self) -> Option<Vec<Object>> {
        let PyIterator::DictKeys {
            kind: DictViewKind::Keys,
            index,
            dict: Some(d),
            len,
            watch: Some(w),
            reverse,
            odict: Some(main),
            ..
        } = self
        else {
            return None;
        };
        if w.changed() {
            return None;
        }
        // SAFETY: reads that run no code (the clones run none).
        let (data, main) = unsafe { (d.peek()?, main.peek()?) };
        if main.len() != *len || data.len() != *len {
            return None;
        }
        let keys = |i: usize, n: usize| data.iter().skip(i).take(n).map(|(k, _)| k.0.clone());
        Some(if *reverse {
            let top = (*index).min(*len);
            let mut out: Vec<Object> = Vec::with_capacity(top);
            out.extend(keys(0, top));
            out.reverse();
            out
        } else {
            let left = len.saturating_sub(*index);
            let mut out: Vec<Object> = Vec::with_capacity(left);
            out.extend(keys(*index, left));
            out
        })
    }

    /// Step past the first `n` of the items [`Self::table_rest`] returned.
    pub(crate) fn table_rest_skip(&mut self, n: usize) {
        match self {
            PyIterator::DictKeys {
                index,
                reverse: true,
                ..
            } => *index = index.saturating_sub(n),
            PyIterator::DictKeys { index, .. } | PyIterator::Set { index, .. } => {
                *index = index.saturating_add(n);
            }
            _ => {}
        }
    }

    /// Whether this is a plain cursor (a list's with no owner, a tuple's,
    /// a range's, a `str`'s or `bytes`') with no item left: its next step
    /// runs no code and reports the end.
    /// The items a plain list, tuple or small range cursor has left, as
    /// [`Self::remaining`] counts them, read with no borrow; `None` for
    /// any other cursor. (A reservation hint for a drain: `remaining`'s
    /// general match cost a three-item `list(map(abs, xs))` 52
    /// instructions.)
    #[inline]
    pub(crate) fn plain_remaining(&self) -> Option<usize> {
        match self {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                // SAFETY: a read that runs no code.
                unsafe { items.peek() }.map(|xs| xs.len().saturating_sub(*index))
            }
            PyIterator::Tuple { items, index } => Some(items.len().saturating_sub(*index)),
            _ => None,
        }
    }

    pub(crate) fn plain_at_end(&self) -> bool {
        match self {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                // SAFETY: a read that runs no code.
                unsafe { items.peek() }.is_some_and(|xs| *index >= xs.len())
            }
            PyIterator::Tuple { items, index } => *index >= items.len(),
            PyIterator::Range {
                current,
                stop,
                step,
            } => !((*step > 0 && current < stop) || (*step < 0 && current > stop)),
            PyIterator::Str { s, index } => *index >= s.len(),
            PyIterator::Bytes { data, index } => *index >= data.len(),
            _ => false,
        }
    }

    /// Whether [`Self::pure_next`] has an item to give.
    #[inline(always)]
    pub fn pure_has_next(&self) -> bool {
        match self {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                // SAFETY: a read that runs no code.
                unsafe { items.peek() }.is_some_and(|xs| *index < xs.len())
            }
            PyIterator::Tuple { items, index } => *index < items.len(),
            PyIterator::Range {
                current,
                stop,
                step,
            } => (*step > 0 && current < stop) || (*step < 0 && current > stop),
            _ => false,
        }
    }

    /// [`Self::pure_peek`] and [`Self::pure_skip`] in one, for the plain
    /// cursors (a list's with no owner, a tuple's, a range's): the next
    /// item, stepped past. `None`, changing nothing, when there is none or
    /// for any other iterator.
    #[inline(always)]
    pub fn pure_next(&mut self) -> Option<Object> {
        match self {
            PyIterator::List {
                items,
                index,
                owner: None,
            } => {
                // SAFETY: a read that runs no code.
                let v = crate::clone_hot(unsafe { items.peek() }?.get(*index)?);
                *index += 1;
                Some(v)
            }
            PyIterator::Tuple { items, index } => {
                let v = crate::clone_hot(items.get(*index)?);
                *index += 1;
                Some(v)
            }
            PyIterator::Range {
                current,
                stop,
                step,
            } => {
                if !((*step > 0 && current < stop) || (*step < 0 && current > stop)) {
                    return None;
                }
                let v = *current;
                *current = current.wrapping_add(*step);
                Some(Object::Int(v))
            }
            _ => None,
        }
    }

    /// Step past the item [`Self::pure_peek`] returned (as `next` steps a
    /// sequence iterator, whatever the sequence holds now): `false` for
    /// any other iterator, untouched.
    #[inline]
    pub fn pure_skip(&mut self) -> bool {
        match self {
            PyIterator::List {
                index, owner: None, ..
            }
            | PyIterator::Tuple { index, .. }
            | PyIterator::Bytes { index, .. }
            | PyIterator::ByteArray { index, .. } => *index += 1,
            PyIterator::Range { current, step, .. } => *current = current.wrapping_add(*step),
            PyIterator::Str { s, index } => match s.as_bytes().get(*index) {
                Some(&b) => *index += utf8_width(b),
                None => return false,
            },
            PyIterator::Reversed {
                index, owner: None, ..
            } if *index >= 0 => *index -= 1,
            // (Past the item `pure_peek` found.)
            PyIterator::DictKeys {
                index,
                dict: Some(_),
                watch: Some(_),
                reverse: false,
                ..
            } => *index += 1,
            PyIterator::Set { index, .. } => *index += 1,
            // SAFETY: a step that runs no code, in a cell of its own.
            PyIterator::KeepAlive { inner, .. } => {
                return unsafe { inner.peek_mut() }.is_some_and(Self::pure_skip);
            }
            _ => return false,
        }
        true
    }

    /// Where a cursor stands that [`Self::pure_skip`] steps, for
    /// [`Self::pure_rewind`].
    #[inline]
    pub(crate) fn pure_position(&self) -> i64 {
        match self {
            PyIterator::List { index, .. }
            | PyIterator::Tuple { index, .. }
            | PyIterator::Bytes { index, .. }
            | PyIterator::ByteArray { index, .. }
            | PyIterator::Str { index, .. }
            | PyIterator::DictKeys { index, .. }
            | PyIterator::Set { index, .. } => *index as i64,
            PyIterator::Range { current, .. } => *current,
            PyIterator::Reversed { index, .. } => *index as i64,
            // SAFETY: a read that runs no code.
            PyIterator::KeepAlive { inner, .. } => {
                unsafe { inner.peek() }.map_or(0, Self::pure_position)
            }
            _ => 0,
        }
    }

    /// Step back to `at` ([`Self::pure_position`]) over the item that
    /// [`Self::pure_skip`] stepped past, nothing having run since.
    pub(crate) fn pure_rewind(&mut self, at: i64) {
        match self {
            PyIterator::List { index, .. }
            | PyIterator::Tuple { index, .. }
            | PyIterator::Bytes { index, .. }
            | PyIterator::ByteArray { index, .. }
            | PyIterator::Str { index, .. }
            | PyIterator::DictKeys { index, .. }
            | PyIterator::Set { index, .. } => *index = at as usize,
            PyIterator::Range { current, .. } => *current = at,
            PyIterator::Reversed { index, .. } => *index = at as _,
            PyIterator::KeepAlive { inner, .. } => {
                // SAFETY: as [`Self::pure_skip`]'s.
                if let Some(inner) = unsafe { inner.peek_mut() } {
                    inner.pure_rewind(at);
                }
            }
            _ => {}
        }
    }

    /// Whether this iterator can participate in a reference cycle and so
    /// should be enrolled with the cycle GC when created (CPython tracks
    /// these `*_iterator` objects). Scalar iterators (`range`, `str`,
    /// `bytes`, `bytearray`) buffer no `Object`s and can never close a
    /// cycle, so they stay off the GC's books — keeping the hot
    /// `for i in range(...)` path allocation-light.
    pub fn can_cycle(&self) -> bool {
        matches!(
            self,
            PyIterator::List { .. }
                | PyIterator::Tuple { .. }
                | PyIterator::DictKeys { .. }
                | PyIterator::Set { .. }
                | PyIterator::Reversed { .. }
                | PyIterator::Early {
                    src: Object::Tuple(_) | Object::FrozenSet(_),
                    ..
                }
                | PyIterator::Enumerate { .. }
                | PyIterator::Shared(_)
                | PyIterator::KeepAlive { .. }
        )
    }

    /// Visit every [`Object`] this iterator keeps alive, for the cycle
    /// GC's `tp_traverse`. CPython implements `*_iterator.tp_traverse`
    /// for exactly this reason (bug #3680 — a set iterator stored on an
    /// element of the set it iterates is an uncollectable cycle without
    /// it). The snapshot iterators expose their buffered items; the live
    /// `Set` iterator exposes the set's current elements.
    pub fn gc_referents(&self, visit: &mut dyn FnMut(&Object)) {
        match self {
            PyIterator::List { items, owner, .. } | PyIterator::Reversed { items, owner, .. } => {
                // A list-subclass keepalive is a real edge — the
                // free-after-iterating cycle (`iter -> instance -> class
                // -> __del__ cell -> iter`) must be traceable.
                if let Some(o) = owner {
                    visit(o);
                }
                // `iter(list)` shares the *live* list's backing buffer (the
                // same `Rc<RefCell<Vec>>`), so the referent edge to subtract is
                // `iter -> list`, not `iter -> elements`: the list object is a
                // GC candidate in its own right and accounts `list -> elements`
                // via `traverse_object`. Visiting the elements here instead
                // would leave the list's internal refcount unsubtracted,
                // stranding it as a false root (and pinning the cycle).
                // Snapshot iterators (`frozenset`/`dict.values()`/file) hold a
                // *private* buffer that no tracked list shares; the collector's
                // transient-promotion step treats that buffer as a temporary
                // candidate so its `-> elements` edges are still accounted.
                visit(&Object::List(items.clone()));
            }
            PyIterator::Tuple { items, .. } => {
                for v in items.iter() {
                    visit(v);
                }
            }
            PyIterator::Early { src, .. } => visit(src),
            PyIterator::DictKeys { dict, owner, .. } => {
                // A live cursor: the iterator holds only the *dict* (a
                // shared `Rc`), so the cycle edge to subtract is
                // `iter -> dict`; the dict's own `tp_traverse` accounts
                // `dict -> items` (bug #3680's dict-iterator analogue).
                if let Some(d) = dict {
                    visit(&Object::Dict(d.clone()));
                }
                // A dict-subclass keepalive is a real edge too — the
                // free-after-iterating cycle (`iter -> instance -> class
                // -> __del__ cell -> iter`) must be traceable.
                if let Some(o) = owner {
                    visit(o);
                }
            }
            PyIterator::Set { set, .. } => {
                // The iterator holds the *set* (a shared `Rc`), and the set
                // holds the element `Rc`s — so the cycle edge to subtract is
                // `iter -> set`, with the set's own `tp_traverse` accounting
                // `set -> elements`. Visiting the elements directly here would
                // leave the set's internal refcount unsubtracted, stranding it
                // (and everything it reaches) as a false root.
                visit(&Object::Set(set.clone()));
            }
            PyIterator::Enumerate { inner, .. } | PyIterator::Shared(inner) => {
                if let Ok(inner) = inner.try_borrow() {
                    inner.gc_referents(visit);
                }
            }
            PyIterator::KeepAlive { inner, owner } => {
                // The subclass pin is a real edge — the
                // free-after-iterating cycle (`iter -> instance -> class
                // -> __del__ cell -> iter`) must be traceable.
                if let Some(o) = owner {
                    visit(o);
                }
                if let Ok(inner) = inner.try_borrow() {
                    inner.gc_referents(visit);
                }
            }
            // No `Object` referents: the payload is plain bytes / scalars,
            // or (for `File`) an OS handle that buffers no Python objects.
            PyIterator::Str { .. }
            | PyIterator::Bytes { .. }
            | PyIterator::ByteArray { .. }
            | PyIterator::Range { .. }
            | PyIterator::RangeHuge { .. }
            | PyIterator::RangeBig { .. }
            | PyIterator::File { .. } => {}
        }
    }

    /// A dict iterator's mutation guards, before each checked step:
    /// `Ok(true)` when the step must end silently; an error once the dict
    /// changed under it. Nothing for any other iterator.
    fn dict_iter_guard(&mut self) -> Result<bool, RuntimeError> {
        if let PyIterator::DictKeys {
            dict: dict @ Some(_),
            len,
            watch,
            index,
            reverse,
            owner,
            odict: Some(main),
            ..
        } = self
        {
            // An `OrderedDict` order (see `stdlib::collections_odict`): its
            // watch was taken at creation and counts every structural
            // change (CPython's `od_state`), which ends the iterator; a size
            // change the order didn't see is sticky. (The size is the
            // dict's, as `odictiter_nextkey` reads `PyODict_SIZE`: a
            // `dict.__delitem__(od, k)` changes it and not the order.)
            debug_assert!(dict.is_some());
            if watch.as_ref().is_some_and(DictWatch::changed) {
                *dict = None;
                *owner = None;
                return Err(runtime_error("OrderedDict mutated during iteration"));
            }
            if main.borrow().len() != *len {
                *len = usize::MAX;
                *index = if *reverse { 0 } else { usize::MAX };
                return Err(runtime_error("OrderedDict changed size during iteration"));
            }
            return Ok(false);
        }
        if let PyIterator::DictKeys {
            dict: Some(d),
            len,
            watch,
            index,
            reverse,
            ..
        } = self
        {
            // `dictiter_iternext`: a size change since creation is fatal,
            // mirroring CPython's `di_used != ma_used` guard. Triggers even
            // on the step that would otherwise raise StopIteration.
            if d.borrow().len() != *len {
                // Sticky (`di_used = -1`): further `next()` calls keep
                // raising and `__length_hint__` reports 0.
                *len = usize::MAX;
                *index = if *reverse { 0 } else { usize::MAX };
                return Err(runtime_error("dictionary changed size during iteration"));
            }
            // Same size but keys churned (`del d[k]; d[k] = v` between
            // steps): CPython's iterator walks past the delete's tombstone
            // into the appended entry and raises. We detect the same churn
            // through the structural-version watch (value overwrites don't
            // bump it, so `d[k] = new` over an existing key stays legal).
            match watch {
                Some(w) if w.changed() => {
                    if *reverse {
                        // `dictreviter_iter_lock_held`: a rebuilt entry
                        // array leaves `di_pos` past `dk_nentries`, which
                        // is a silent StopIteration, not an error.
                        *index = 0;
                        return Ok(true);
                    }
                    return Err(runtime_error("dictionary keys changed during iteration"));
                }
                None => *watch = Some(DictWatch::new(d)),
                _ => {}
            }
        }
        Ok(false)
    }

    /// The checked step of a forward `dict.items()` iterator without its
    /// `(key, value)` tuple, for a consumer that unpacks it at once (a
    /// native tuple-target loop). `None` for any other iterator.
    pub fn next_item_pair(&mut self) -> Option<Result<Option<(Object, Object)>, RuntimeError>> {
        if !matches!(
            self,
            PyIterator::DictKeys {
                kind: DictViewKind::Items,
                reverse: false,
                odict: None,
                ..
            }
        ) {
            return None;
        }
        match self.dict_iter_guard() {
            Err(e) => return Some(Err(e)),
            Ok(true) => return Some(Ok(None)),
            Ok(false) => {}
        }
        let PyIterator::DictKeys {
            index, dict, owner, ..
        } = self
        else {
            return None;
        };
        let Some(d) = dict.as_ref() else {
            return Some(Ok(None));
        };
        let entry = d
            .borrow()
            .get_index(*index)
            .map(|(k, v)| (k.0.clone(), v.clone()));
        if entry.is_some() {
            *index += 1;
        } else {
            // Exhausted: detached, as `next_value` leaves it.
            *dict = None;
            *owner = None;
        }
        Some(Ok(entry))
    }

    /// The checked step of an `OrderedDict` values or items iterator (see
    /// `PyIterator::DictKeys::odict`): the next key's value read from the
    /// payload, or the `KeyError` CPython's `odictiter_iternext` raises
    /// for a key the payload lost. `None` for any other iterator.
    fn od_step(&mut self) -> Option<Result<Option<Object>, RuntimeError>> {
        let PyIterator::DictKeys {
            kind: kind @ (DictViewKind::Values | DictViewKind::Items),
            index,
            dict,
            owner,
            reverse,
            odict: Some(payload),
            ..
        } = self
        else {
            return None;
        };
        let Some(d) = dict.as_ref() else {
            return Some(Ok(None));
        };
        let i = if *reverse {
            index.checked_sub(1)
        } else {
            Some(*index)
        };
        let key = i.and_then(|i| d.borrow().get_index(i).map(|(k, _)| k.0.clone()));
        let Some(key) = key else {
            *dict = None;
            *owner = None;
            return Some(Ok(None));
        };
        if *reverse {
            *index -= 1;
        } else {
            *index += 1;
        }
        let kind = *kind;
        let payload = payload.clone();
        Some(match crate::builtins::dict_lookup(&payload, &key) {
            Ok(Some(value)) => Ok(Some(match kind {
                DictViewKind::Values => value,
                _ => Object::new_tuple_array([key, value]),
            })),
            Ok(None) => Err(crate::error::key_error_object(key)),
            Err(e) => Err(e),
        })
    }

    /// The checked step of a plain dict's forward iterator (not an
    /// `OrderedDict`'s) when it can't raise and frees nothing: the dict is
    /// as the iterator last saw it, so the step is its next entry, or,
    /// with `end_too`, its end while someone else holds the dict too (the
    /// reference the end lets go is then not the last). `None`, nothing
    /// done, for any other iterator or state: a `yield from`'s or a view
    /// generator's native step, which may run no code.
    pub fn dict_step_quiet(&mut self, end_too: bool) -> Option<Option<Object>> {
        let PyIterator::DictKeys {
            dict: Some(d),
            len,
            watch,
            index,
            reverse: false,
            odict: None,
            ..
        } = &*self
        else {
            return None;
        };
        let left = {
            let data = d.try_borrow().ok()?;
            if data.len() != *len || watch.as_ref().is_some_and(DictWatch::changed) {
                return None;
            }
            data.get_index(*index).is_some()
        };
        if !left && (!end_too || Rc::strong_count(d) < 2) {
            return None;
        }
        match self.next_value_checked() {
            Ok(Some(v)) => Some(Some(v)),
            Ok(None) if !left => Some(None),
            _ => None,
        }
    }

    /// Like [`next_value`], but enforces CPython's "container changed
    /// size during iteration" invariant before yielding. Used on the
    /// *user-visible* `__next__` boundaries (`FOR_ITER`, the `next()`
    /// builtin, `iter.__next__()`); the many internal consumers that
    /// drain a freshly-built iterator without mutating its source can
    /// keep calling the cheaper [`next_value`].
    pub fn next_value_checked(&mut self) -> Result<Option<Object>, RuntimeError> {
        // (A plain cursor's item: no guard below is its.)
        if let Some(v) = self.pure_next() {
            return Ok(Some(v));
        }
        self.next_value_checked_slow()
    }

    /// [`Self::next_value_checked`] past a plain cursor's item.
    #[inline(never)]
    fn next_value_checked_slow(&mut self) -> Result<Option<Object>, RuntimeError> {
        if let PyIterator::Set { set, len, index } = self {
            // `setiter_iternext`: a size change since creation is fatal,
            // even on the step that would otherwise raise StopIteration.
            if set.borrow().len() != *len {
                // Sticky, like CPython's `si_used = -1`: every further
                // `next()` keeps raising, and `__length_hint__` reports 0
                // (test_iterlen.test_immutable_during_iteration).
                *len = usize::MAX;
                *index = usize::MAX;
                return Err(runtime_error("Set changed size during iteration"));
            }
        }
        if self.dict_iter_guard()? {
            return Ok(None);
        }
        if let Some(step) = self.od_step() {
            return step;
        }
        if let PyIterator::File { file } = self {
            // Surface read errors (OSError, decode errors) at the
            // user-visible `__next__` boundary instead of swallowing them.
            // CPython's `TextIOWrapper.__next__` disables `tell()` for the
            // duration of the iteration and restores it (to `seekable`) at
            // EOF (`test_io.test_telling`); binary streams keep `tell()` live.
            let is_text = !file.binary;
            if is_text {
                file.telling.set(false);
                // What the in-place step reads next time (as the general
                // `readline` works it out).
                file.prepare_text_plan();
            }
            let line = file.readline_obj()?;
            if is_text && line.is_none() {
                file.telling.set(file.seekable());
            }
            return Ok(line);
        }
        // (An `enumerate` or a shared cursor: its source's guards, as
        // for the wrapper below.)
        if let PyIterator::Enumerate {
            inner,
            count,
            count_big,
        } = self
        {
            let Some(v) = inner.borrow_mut().next_value_checked()? else {
                return Ok(None);
            };
            return Ok(Some(Object::new_tuple_array([
                enumerate_index(count, count_big),
                v,
            ])));
        }
        if let PyIterator::Shared(inner) = self {
            return inner.borrow_mut().next_value_checked();
        }
        if let PyIterator::KeepAlive { inner, owner } = self {
            // Delegate so the inner cursor's mutation guards (set/dict
            // size checks above) still fire through the wrapper.
            let r = inner.borrow_mut().next_value_checked();
            if matches!(r, Ok(None)) {
                // Exhausted: drop the subclass pin (see `next_value`).
                *owner = None;
            }
            return r;
        }
        Ok(self.next_value())
    }

    /// Number of items remaining, when cheaply known. Backs the
    /// `__length_hint__` slot CPython's built-in iterators expose
    /// (`operator.length_hint`, list pre-sizing, …). Returns `None`
    /// for sources whose remaining length isn't known in O(1).
    pub fn remaining(&self) -> Option<usize> {
        match self {
            PyIterator::List { items, index, .. } => {
                Some(items.borrow().len().saturating_sub(*index))
            }
            PyIterator::Tuple { items, index } => Some(items.len().saturating_sub(*index)),
            PyIterator::Early { src, at, .. } => Some(match src {
                Object::FrozenSet(s) => s.len().saturating_sub(*at),
                Object::Str(s) => s.get(..*at).map_or(0, |s| s.chars().count()),
                // (None left once it's shorter than that, as `reversed`
                // counts.)
                Object::ByteArray(b) if b.borrow().len() < *at => 0,
                _ => *at,
            }),
            PyIterator::Str { s, index } => Some(s[(*index).min(s.len())..].chars().count()),
            PyIterator::DictKeys {
                dict,
                index,
                reverse,
                ..
            } => Some(dict.as_ref().map_or(0, |d| {
                if *reverse {
                    (*index).min(d.borrow().len())
                } else {
                    d.borrow().len().saturating_sub(*index)
                }
            })),
            PyIterator::Bytes { data, index } => Some(data.len().saturating_sub(*index)),
            PyIterator::ByteArray { data, index } => {
                Some(data.borrow().len().saturating_sub(*index))
            }
            PyIterator::Enumerate { inner, .. } => inner.borrow().remaining(),
            PyIterator::Shared(inner) => inner.borrow().remaining(),
            PyIterator::KeepAlive { inner, .. } => inner.borrow().remaining(),
            PyIterator::Set { set, index, .. } => Some(set.borrow().len().saturating_sub(*index)),
            // CPython `listreviter_len`: `index + 1`, but 0 when the live
            // list shrank below the cursor (test_iterlen
            // TestListReversed.test_mutation).
            PyIterator::Reversed { items, index, .. } => {
                let len = (*index + 1).max(0) as usize;
                if items.borrow().len() < len {
                    Some(0)
                } else {
                    Some(len)
                }
            }
            PyIterator::Range {
                current,
                stop,
                step,
            } => {
                if *step > 0 && *current < *stop {
                    Some(
                        ((i128::from(*stop) - i128::from(*current) + i128::from(*step) - 1)
                            / i128::from(*step)) as usize,
                    )
                } else if *step < 0 && *current > *stop {
                    Some(
                        ((i128::from(*current) - i128::from(*stop) - i128::from(*step) - 1)
                            / -i128::from(*step)) as usize,
                    )
                } else {
                    Some(0)
                }
            }
            PyIterator::RangeHuge {
                current,
                stop,
                step,
            } => range_len_bigint(&Range::new(*current, *stop, *step)).to_usize(),
            PyIterator::RangeBig {
                current,
                stop,
                step,
            } => {
                use num_traits::ToPrimitive;
                let zero = BigInt::from(0);
                let one = BigInt::from(1);
                if **step > zero && **current < **stop {
                    ((&**stop - &**current + &**step - &one) / &**step).to_usize()
                } else if **step < zero && **current > **stop {
                    ((&**current - &**stop - &**step - &one) / (-&**step)).to_usize()
                } else {
                    Some(0)
                }
            }
            // A stream's remaining length isn't known without reading it.
            PyIterator::File { .. } => None,
        }
    }

    /// Snapshot the items the iterator would still yield, *without*
    /// consuming it. Backs the built-in iterator's `__reduce__`
    /// (pickling): CPython reduces e.g. a list-iterator to
    /// `(iter, (remaining_list,))`, so a freshly-unpickled iterator
    /// replays exactly the not-yet-seen elements. A shared
    /// (`Enumerate`) inner is read through its `RefCell` borrow, never
    /// advanced.
    pub fn remaining_items(&self) -> Vec<Object> {
        match self {
            PyIterator::List { items, index, .. } => items
                .borrow()
                .get(*index..)
                .map(<[_]>::to_vec)
                .unwrap_or_default(),
            PyIterator::Tuple { items, index } => {
                items.get(*index..).map(<[_]>::to_vec).unwrap_or_default()
            }
            PyIterator::Str { s, index } => {
                let start = (*index).min(s.len());
                Object::str_chars(&s[start..])
            }
            PyIterator::DictKeys {
                kind,
                index,
                dict,
                reverse,
                odict,
                ..
            } => match dict {
                // An `OrderedDict`'s values or items, read from its payload.
                Some(d) if odict.is_some() && !matches!(kind, DictViewKind::Keys) => {
                    let payload = odict.as_ref().expect("checked");
                    let keys: Vec<Object> = {
                        let d = d.borrow();
                        let range: Box<dyn Iterator<Item = usize>> = if *reverse {
                            Box::new((0..(*index).min(d.len())).rev())
                        } else {
                            Box::new((*index).min(d.len())..d.len())
                        };
                        range
                            .filter_map(|i| d.get_index(i))
                            .map(|(k, _)| k.0.clone())
                            .collect()
                    };
                    keys.into_iter()
                        .filter_map(|k| {
                            let v = crate::builtins::dict_lookup(payload, &k).ok().flatten()?;
                            Some(match kind {
                                DictViewKind::Values => v,
                                _ => Object::new_tuple_array([k, v]),
                            })
                        })
                        .collect()
                }
                Some(d) => {
                    let d = d.borrow();
                    let range: Box<dyn Iterator<Item = usize>> = if *reverse {
                        Box::new((0..(*index).min(d.len())).rev())
                    } else {
                        Box::new((*index).min(d.len())..d.len())
                    };
                    range
                        .filter_map(|i| d.get_index(i))
                        .map(|(k, v)| match kind {
                            DictViewKind::Keys => k.0.clone(),
                            DictViewKind::Values => v.clone(),
                            DictViewKind::Items => {
                                Object::new_tuple_array([k.0.clone(), v.clone()])
                            }
                        })
                        .collect()
                }
                None => Vec::new(),
            },
            PyIterator::Bytes { data, index } => data
                .get(*index..)
                .map(|rest| rest.iter().map(|b| Object::Int(i64::from(*b))).collect())
                .unwrap_or_default(),
            PyIterator::ByteArray { data, index } => data
                .borrow()
                .get(*index..)
                .map(|rest| rest.iter().map(|b| Object::Int(i64::from(*b))).collect())
                .unwrap_or_default(),
            PyIterator::Range {
                current,
                stop,
                step,
            } => {
                let mut out = Vec::new();
                let (mut c, st, sp) = (*current, *stop, *step);
                if sp > 0 {
                    while c < st {
                        out.push(Object::Int(c));
                        c += sp;
                    }
                } else if sp < 0 {
                    while c > st {
                        out.push(Object::Int(c));
                        c += sp;
                    }
                }
                out
            }
            PyIterator::RangeHuge {
                current,
                stop,
                step,
            } => {
                let mut out = Vec::new();
                let (mut c, st, sp) = (*current, *stop, *step);
                if sp > 0 {
                    while c < st {
                        out.push(int_from_i128(c));
                        let Some(next) = c.checked_add(sp) else {
                            break;
                        };
                        c = next;
                    }
                } else if sp < 0 {
                    while c > st {
                        out.push(int_from_i128(c));
                        let Some(next) = c.checked_add(sp) else {
                            break;
                        };
                        c = next;
                    }
                }
                out
            }
            PyIterator::RangeBig {
                current,
                stop,
                step,
            } => {
                // Materialisable only when the remaining count fits memory
                // anyway; an astronomically long iterator snapshots empty
                // (pickling it is impossible in CPython too — MemoryError).
                let mut out = Vec::new();
                if self.remaining().is_some() {
                    let (mut c, st, sp) = ((**current).clone(), &**stop, &**step);
                    let zero = BigInt::from(0);
                    if *sp > zero {
                        while c < *st {
                            out.push(Object::int_from_bigint(c.clone()));
                            c += sp;
                        }
                    } else if *sp < zero {
                        while c > *st {
                            out.push(Object::int_from_bigint(c.clone()));
                            c += sp;
                        }
                    }
                }
                out
            }
            PyIterator::Enumerate {
                inner,
                count,
                count_big,
            } => {
                let rest = inner.borrow().remaining_items();
                let mut out = Vec::with_capacity(rest.len());
                match count_big {
                    Some(b) => {
                        let mut i = (**b).clone();
                        for v in rest {
                            out.push(Object::new_tuple_array([
                                Object::Long(Rc::new(i.clone())),
                                v,
                            ]));
                            i += 1;
                        }
                    }
                    None => {
                        for (i, v) in (*count..).zip(rest) {
                            out.push(Object::new_tuple_array([Object::Int(i), v]));
                        }
                    }
                }
                out
            }
            PyIterator::Shared(inner) => inner.borrow().remaining_items(),
            PyIterator::KeepAlive { inner, .. } => inner.borrow().remaining_items(),
            PyIterator::Set { set, index, .. } => set
                .borrow()
                .iter()
                .skip(*index)
                .map(|k| k.0.clone())
                .collect(),
            PyIterator::Early { src, at, .. } => {
                let (mut at, mut out) = (*at, Vec::new());
                while let Some((v, next)) = early_step(src, at) {
                    out.push(v);
                    at = next;
                }
                out
            }
            PyIterator::Reversed { items, index, .. } => {
                // Not-yet-yielded values, in yield order: items[index]..items[0].
                let items = items.borrow();
                let mut out = Vec::new();
                let mut i = *index;
                while i >= 0 {
                    if let Some(v) = items.get(i as usize) {
                        out.push(v.clone());
                    }
                    i -= 1;
                }
                out
            }
            // A file iterator can't be snapshotted without consuming the
            // stream; file objects aren't picklable, so `__reduce__` never
            // reaches here in practice. Empty keeps it side-effect-free.
            PyIterator::File { .. } => Vec::new(),
        }
    }

    /// The forward slice a `reversed`-iterator reduces with: re-applying
    /// `reversed` to it reproduces the not-yet-yielded values in order.
    /// Empty when exhausted, giving CPython's `(reversed, ([],))`.
    pub fn reversed_reduce_arg(&self) -> Option<Object> {
        match self {
            PyIterator::Reversed { items, index, .. } => {
                let items = items.borrow();
                let end = ((*index).max(-1) + 1) as usize;
                let slice = items.get(..end.min(items.len())).unwrap_or(&[]);
                Some(Object::new_list(slice.to_vec()))
            }
            _ => None,
        }
    }

    /// The remaining items packaged in the *native container type*
    /// CPython uses for that iterator's `__reduce__` argument, so the
    /// reduction tuple compares equal to CPython's: a string-iterator
    /// reduces with a `str`, a tuple-iterator with a `tuple`, a
    /// list-iterator with a `list`. (Bytes and the generic seqiter use a
    /// `tuple`, so an exhausted one reduces to `(iter, ((),))`.)
    /// Re-applying `iter` to this value replays exactly the not-yet-seen
    /// elements.
    pub fn reduce_remaining(&self) -> Object {
        match self {
            PyIterator::Tuple { .. } | PyIterator::Bytes { .. } | PyIterator::ByteArray { .. } => {
                Object::new_tuple(self.remaining_items())
            }
            PyIterator::Str { s, index } => {
                let start = (*index).min(s.len());
                Object::from_str(&s[start..])
            }
            // list / dict / range / enumerate reduce through a plain list
            // (dict iterators explicitly unpickle as list iterators).
            _ => Object::new_list(self.remaining_items()),
        }
    }
}

// ---------- behavior ----------

/// The variants whose second word is not a counted pointer (`None`,
/// `Unbound`, `Bool`, `Int`, `Float`), the first of them all: one compare
/// tells them apart from the rest, here and in compiled code.
pub(crate) const PLAIN_TAGS: u8 = 5;

/// The variants below this tag (the plain ones, `Long`, `Complex`, `Str`
/// and `WStr`) are all [`Object::is_gc_atomic`]: one compare in compiled
/// code's write barrier.
pub(crate) const ATOMIC_TAGS: u8 = 9;

/// The bytes from a counted variant's pointer to its payload: an `Rc`'s
/// `Arc` and a [`ThinArc`] both address the allocation's start, strong
/// count first, then the weak count, then the payload (aligned to at most
/// 16).
const PAYLOAD_OFFSET: usize = 16;

/// The counted variants that hold no objects and have no weak handle the
/// collector tracks them by (`Str`, `WStr`, `Bytes`), by tag.
const TEXT_TAGS: u64 = 1 << 7 | 1 << 8 | 1 << 27;

/// Clones of `src`'s elements written to the `src.len()` slots at `dst`:
/// the elements copied whole, then their counts taken in a second pass.
/// (A clone moved through an iterator or `Vec::clone` goes by way of the
/// stack in two unaligned halves, about twenty instructions an element.)
///
/// # Safety
///
/// `dst` is valid for `src.len()` writes and doesn't overlap `src`; the
/// slots hold nothing that needs dropping.
#[inline]
pub(crate) unsafe fn clone_objects_into(src: &[Object], dst: *mut Object) {
    // SAFETY: per the caller; each copied element's count is taken before
    // anything can release the copy (nothing here runs code or unwinds,
    // and the bias can't change hands meanwhile).
    unsafe {
        std::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len());
        if crate::rc::refcounts_biased() {
            for item in src {
                if let Some(word) = item.strong_word() {
                    crate::rc::plain_increment(word);
                }
            }
        } else {
            for item in src {
                if let Some(word) = item.strong_word() {
                    crate::rc::increment_word(word);
                }
            }
        }
    }
}

/// Clones of the objects `items` yields, written to `dst` one after
/// another: each copied whole and its count taken, as
/// [`clone_objects_into`] does for a slice (a gather by index moves no
/// object through the iterator, only its address).
///
/// # Safety
///
/// As [`clone_objects_into`]: `dst` has room for every item `items` yields.
pub(crate) unsafe fn clone_refs_into<'a>(
    items: impl Iterator<Item = &'a Object>,
    dst: *mut Object,
) {
    // SAFETY: per the caller; as `clone_objects_into`'s.
    unsafe {
        let biased = crate::rc::refcounts_biased();
        for (at, item) in items.enumerate() {
            std::ptr::copy_nonoverlapping(item, dst.add(at), 1);
            if let Some(word) = item.strong_word() {
                if biased {
                    crate::rc::plain_increment(word);
                } else {
                    crate::rc::increment_word(word);
                }
            }
        }
    }
}

/// A vector of clones of the first `len` objects `items` yields (fewer if
/// it ends first), each copied whole and its count taken (see
/// [`clone_refs_into`]): for a container's entries, whose count is known,
/// where `.cloned().collect()` moves each clone through the stack and
/// checks the capacity at every push.
pub(crate) fn cloned_refs_vec<'a>(
    len: usize,
    items: impl Iterator<Item = &'a Object>,
) -> Vec<Object> {
    let mut out = Vec::<Object>::with_capacity(len);
    let dst = out.as_mut_ptr();
    let biased = crate::rc::refcounts_biased();
    let mut n = 0;
    // SAFETY: at most `len` items are written, each before the length
    // covers it; nothing here runs code or unwinds while a copy's count is
    // still to take.
    unsafe {
        for item in items.take(len) {
            std::ptr::copy_nonoverlapping(item, dst.add(n), 1);
            if let Some(word) = item.strong_word() {
                if biased {
                    crate::rc::plain_increment(word);
                } else {
                    crate::rc::increment_word(word);
                }
            }
            n += 1;
        }
        out.set_len(n);
    }
    out
}

/// The text of Latin-1 `bytes` (each byte the code point of its value),
/// written as UTF-8 byte by byte: an ASCII run copied whole, any other
/// byte as its two-byte sequence (where collecting `char`s encodes each
/// one through the general encoder).
pub(crate) fn latin1_string(bytes: &[u8]) -> String {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let (words, tail) = bytes.as_chunks::<8>();
    // (The bytes at 0x80 and up, eight at a time.)
    let high = words
        .iter()
        .map(|w| (u64::from_ne_bytes(*w) & HIGH).count_ones() as usize)
        .sum::<usize>()
        + tail.iter().filter(|&&b| b >= 0x80).count();
    let total = bytes.len() + high;
    if high == 0 {
        // SAFETY: ASCII only.
        return unsafe { String::from_utf8_unchecked(bytes.to_vec()) };
    }
    // (One spare byte: each byte writes two, the second overwritten by
    // the next unless it belongs.)
    let mut out = Vec::<u8>::with_capacity(total + 1);
    let dst = out.as_mut_ptr();
    let mut j = 0;
    // (The byte's encoding at `dst + j`, written without a branch, and
    // the position after it.)
    #[inline(always)]
    unsafe fn put(dst: *mut u8, j: usize, b: u8) -> usize {
        let hi = b >> 7;
        let lead = 0xC0 | (b >> 6);
        // SAFETY: per the caller, room for two bytes at `j`.
        unsafe {
            *dst.add(j) = if hi != 0 { lead } else { b };
            *dst.add(j + 1) = 0x80 | (b & 0x3F);
        }
        j + 1 + usize::from(hi)
    }
    // SAFETY: `total + 1` bytes were reserved; each byte advances one (two
    // at 0x80 and up, counted in `high`) and writes at most one past that.
    unsafe {
        for w in words {
            // (Eight ASCII bytes copied at once.)
            if u64::from_ne_bytes(*w) & HIGH == 0 {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst.add(j), 8);
                j += 8;
            } else {
                for &b in w {
                    j = put(dst, j, b);
                }
            }
        }
        for &b in tail {
            j = put(dst, j, b);
        }
        debug_assert_eq!(j, total);
        out.set_len(total);
        // ASCII bytes and well-formed two-byte sequences only.
        String::from_utf8_unchecked(out)
    }
}

/// Clones of `src`'s elements appended to `dst` (see
/// [`clone_objects_into`]).
#[inline]
pub(crate) fn extend_cloned(dst: &mut Vec<Object>, src: &[Object]) {
    dst.reserve(src.len());
    // SAFETY: the reservation leaves room for `src.len()` more elements,
    // all of them written before the length covers them.
    unsafe {
        clone_objects_into(src, dst.as_mut_ptr().add(dst.len()));
        dst.set_len(dst.len() + src.len());
    }
}

/// A vector of clones of `src`'s elements (see [`clone_objects_into`]).
#[inline]
pub(crate) fn cloned_vec(src: &[Object]) -> Vec<Object> {
    let mut items = Vec::with_capacity(src.len());
    extend_cloned(&mut items, src);
    items
}

/// Whether two items of sequences being compared are equal: the same
/// object, or equal values. (Two machine ints, the commonest pair, are
/// settled in line, without the two calls.)
#[inline(always)]
fn items_equal(x: &Object, y: &Object) -> bool {
    if let (Object::Int(a), Object::Int(b)) = (x, y) {
        return a == b;
    }
    x.is_same(y) || x.eq_value(y)
}

impl Clone for Object {
    /// A new owner: the strong count (if any) bumped in place and the two
    /// words copied, with no per-variant dispatch.
    #[inline(always)]
    fn clone(&self) -> Self {
        if let Some(word) = self.strong_word() {
            // SAFETY: `self` owns a reference to the live allocation.
            unsafe { crate::rc::increment_word(word) };
        }
        // SAFETY: the count now accounts for the copy.
        unsafe { std::ptr::read(self) }
    }
}

impl Object {
    /// The variant's tag byte.
    #[inline(always)]
    pub(crate) fn tag(&self) -> u8 {
        // SAFETY: `repr(u8)`: the tag is the first byte.
        unsafe { *std::ptr::from_ref(self).cast::<u8>() }
    }

    /// The strong count of the allocation a counted variant holds; `None`
    /// for a scalar.
    #[inline(always)]
    pub(crate) fn strong_word(&self) -> Option<*const std::sync::atomic::AtomicUsize> {
        if self.tag() < PLAIN_TAGS {
            return None;
        }
        // SAFETY: a counted variant's second word is its pointer, at its
        // allocation's strong count.
        Some(unsafe {
            *std::ptr::from_ref(self)
                .cast::<*const std::sync::atomic::AtomicUsize>()
                .add(1)
        })
    }

    /// The address of a counted variant's payload (what `id()` reports):
    /// its allocation holds it after the two counts. `None` for a scalar.
    #[inline(always)]
    pub(crate) fn payload_addr(&self) -> Option<usize> {
        if self.tag() < PLAIN_TAGS {
            return None;
        }
        // SAFETY: a counted variant's second word is its pointer.
        let p = unsafe { *std::ptr::from_ref(self).cast::<usize>().add(1) };
        Some(p + PAYLOAD_OFFSET)
    }

    /// Whether the value is one the cycle collector never holds as a
    /// candidate: a scalar, or a string or bytes (which have no weak
    /// handle to track them by).
    #[inline(always)]
    pub(crate) fn never_gc_candidate(&self) -> bool {
        let tag = self.tag();
        tag < PLAIN_TAGS || (TEXT_TAGS >> tag) & 1 != 0
    }

    /// Whether the value can never (transitively) reference another
    /// object — so a container holding only such values cannot be part
    /// of a reference cycle. Used by deferred instance tracking.
    #[inline]
    pub fn is_gc_atomic(&self) -> bool {
        matches!(
            self,
            Object::None
                | Object::Unbound
                | Object::Bool(_)
                | Object::Int(_)
                | Object::Long(_)
                | Object::Float(_)
                | Object::Complex(_)
                | Object::Str(_)
                | Object::WStr(_)
                | Object::Bytes(_)
                | Object::ByteArray(_)
                | Object::Range(_)
        )
    }

    /// Whether this value's truth needs the interpreter
    /// (`Interpreter::obj_truthy`): an instance (its `__bool__` or
    /// `__len__`), an object-backed mapping proxy (its mapping's length),
    /// or a class whose metaclass isn't `type` (the metaclass's `__bool__`
    /// or `__len__`). Anything else's is [`Self::is_truthy`].
    #[inline]
    pub fn truth_dispatches(&self) -> bool {
        match self {
            Object::Instance(_) | Object::MappingProxyObj(_) => true,
            Object::Type(t) => !t.metaclass_is_type(),
            _ => false,
        }
    }

    /// Python truthiness.
    pub fn is_truthy(&self) -> bool {
        match self {
            Object::None => false,
            Object::Unbound => false,
            Object::Bool(b) => *b,
            Object::Int(i) => *i != 0,
            Object::Long(b) => !b.is_zero(),
            Object::Complex(c) => c.real != 0.0 || c.imag != 0.0,
            // IEEE 754: NaN != 0.0, so NaN is truthy (CPython agrees).
            Object::Float(f) => *f != 0.0,
            Object::Str(s) => !s.is_empty(),
            // A `WStr` always holds >= 1 code point (the surrogate), so it is
            // never the empty string and is always truthy.
            Object::WStr(_) => true,
            Object::Tuple(items) => !items.is_empty(),
            Object::List(items) => !items.borrow().is_empty(),
            Object::Dict(d) => !d.borrow().is_empty(),
            Object::Range(r) => {
                if let Some(b) = &r.big {
                    // Both saturated mirrors can clamp to the same extreme
                    // (`range(2**200, 2**201)`), so compare at full width.
                    let zero = BigInt::from(0);
                    if b.2 > zero {
                        b.0 < b.1
                    } else {
                        b.2 < zero && b.0 > b.1
                    }
                } else if r.step > 0 {
                    r.start < r.stop
                } else {
                    r.step < 0 && r.start > r.stop
                }
            }
            Object::Function(_)
            | Object::Builtin(_)
            | Object::BoundMethod(_)
            | Object::Code(_)
            | Object::Iter(_)
            | Object::Slice(_)
            | Object::Type(_)
            | Object::Module(_)
            | Object::Generator(_)
            | Object::Coroutine(_)
            | Object::AsyncGenerator(_)
            | Object::AsyncGenAwait(_)
            | Object::File(_)
            | Object::Property(_)
            | Object::StaticMethod(_)
            | Object::ClassMethod(_)
            | Object::SlotDescriptor(_)
            | Object::Frame(_)
            | Object::Traceback(_)
            | Object::Capsule(_) => true,
            // Foreign proxies route truthiness through the extension's
            // `nb_bool`/`sq_length` (numpy: a 0-d/1-elem array's truth).
            Object::Foreign(s) => crate::foreign::is_true(s),
            Object::MemoryView(mv) => mv.len.get() > 0,
            Object::MappingProxy(d) => !d.borrow().is_empty(),
            // Static fallback; the VM's truthiness path delegates to the
            // wrapped mapping's `__len__` before reaching here.
            Object::MappingProxyObj(inner) => inner.is_truthy(),
            Object::DictView(v) => !v.dict.borrow().is_empty(),
            Object::SimpleNamespace(_) => true,
            Object::LazyIter(_) => true,
            Object::Bytes(b) => !b.is_empty(),
            Object::ByteArray(b) => !b.borrow().is_empty(),
            Object::Set(s) => !s.borrow().is_empty(),
            Object::FrozenSet(s) => !s.is_empty(),
            Object::Cell(inner) => inner.borrow().is_truthy(),
            Object::Instance(inst) => {
                // int/str/… subclass instances are truthy per their
                // wrapped value unless the class overrides __bool__/__len__.
                if inst.cls().lookup("__bool__").is_none() && inst.cls().lookup("__len__").is_none()
                {
                    if let Some(native) = inst.native.get() {
                        return native.is_truthy();
                    }
                }
                // Honour __bool__ then __len__ before defaulting to True.
                if let Some(m) = inst.cls().lookup("__bool__") {
                    // Caller dispatches; we cannot run Python here.
                    // Default to True; the dispatch site handles the
                    // dunder dispatch when it has interpreter access.
                    let _ = m;
                    true
                } else if let Some(m) = inst.cls().lookup("__len__") {
                    let _ = m;
                    true
                } else {
                    true
                }
            }
        }
    }

    /// `is` operator semantics.
    pub fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Object::None, Object::None) => true,
            (Object::Bool(a), Object::Bool(b)) => a == b,
            (Object::Int(a), Object::Int(b)) => a == b,
            (Object::Long(a), Object::Long(b)) => Rc::ptr_eq(a, b) || **a == **b,
            // Cross-type identity: Int and Long with the same value
            // are *equal* but not the *same* object — `is` checks
            // identity, not value. Mirror CPython by reporting only
            // structural identity, never cross-representation
            // identity. A future RFC may intern the small-int range
            // explicitly.
            (Object::Complex(a), Object::Complex(b)) => {
                // Bit-equality as an identity proxy is safe only for non-NaN
                // parts: a NaN-bearing complex is observable through the
                // `a is b or a == b` container rule (`==` is False), so two
                // distinct allocations must stay distinct — Rc identity only,
                // exactly like CPython's pointer identity.
                Rc::ptr_eq(a, b)
                    || (!a.real.is_nan()
                        && !a.imag.is_nan()
                        && a.real.to_bits() == b.real.to_bits()
                        && a.imag.to_bits() == b.imag.to_bits())
            }
            (Object::Float(a), Object::Float(b)) => a.to_bits() == b.to_bits(),
            (Object::Str(a), Object::Str(b)) => SharedStr::ptr_eq(a, b),
            (Object::WStr(a), Object::WStr(b)) => SharedSlice::ptr_eq(a, b),
            (Object::Tuple(a), Object::Tuple(b)) => ThinArc::ptr_eq(a, b),
            (Object::List(a), Object::List(b)) => Rc::ptr_eq(a, b),
            (Object::Dict(a), Object::Dict(b)) => Rc::ptr_eq(a, b),
            (Object::Range(a), Object::Range(b)) => Rc::ptr_eq(a, b),
            (Object::Function(a), Object::Function(b)) => Rc::ptr_eq(a, b),
            (Object::Builtin(a), Object::Builtin(b)) => Rc::ptr_eq(a, b),
            (Object::BoundMethod(a), Object::BoundMethod(b)) => Rc::ptr_eq(a, b),
            (Object::Code(a), Object::Code(b)) => Rc::ptr_eq(a, b),
            (Object::Iter(a), Object::Iter(b)) => Rc::ptr_eq(a, b),
            (Object::Slice(a), Object::Slice(b)) => Rc::ptr_eq(a, b),
            (Object::Cell(a), Object::Cell(b)) => Rc::ptr_eq(a, b),
            (Object::Type(a), Object::Type(b)) => Rc::ptr_eq(a, b),
            (Object::Instance(a), Object::Instance(b)) => Rc::ptr_eq(a, b),
            (Object::Module(a), Object::Module(b)) => Rc::ptr_eq(a, b),
            (Object::Generator(a), Object::Generator(b)) => Rc::ptr_eq(a, b),
            (Object::Coroutine(a), Object::Coroutine(b)) => Rc::ptr_eq(a, b),
            (Object::AsyncGenerator(a), Object::AsyncGenerator(b)) => Rc::ptr_eq(a, b),
            (Object::AsyncGenAwait(a), Object::AsyncGenAwait(b)) => Rc::ptr_eq(a, b),
            (Object::Bytes(a), Object::Bytes(b)) => SharedSlice::ptr_eq(a, b),
            (Object::ByteArray(a), Object::ByteArray(b)) => Rc::ptr_eq(a, b),
            (Object::Set(a), Object::Set(b)) => Rc::ptr_eq(a, b),
            (Object::FrozenSet(a), Object::FrozenSet(b)) => Rc::ptr_eq(a, b),
            (Object::File(a), Object::File(b)) => Rc::ptr_eq(a, b),
            (Object::Property(a), Object::Property(b)) => Rc::ptr_eq(a, b),
            (Object::StaticMethod(a), Object::StaticMethod(b)) => Rc::ptr_eq(a, b),
            (Object::ClassMethod(a), Object::ClassMethod(b)) => Rc::ptr_eq(a, b),
            (Object::SlotDescriptor(a), Object::SlotDescriptor(b)) => Rc::ptr_eq(a, b),
            (Object::Frame(a), Object::Frame(b)) => Rc::ptr_eq(a, b),
            (Object::Traceback(a), Object::Traceback(b)) => Rc::ptr_eq(a, b),
            (Object::MemoryView(a), Object::MemoryView(b)) => Rc::ptr_eq(a, b),
            (Object::MappingProxy(a), Object::MappingProxy(b)) => Rc::ptr_eq(a, b),
            (Object::MappingProxyObj(a), Object::MappingProxyObj(b)) => Rc::ptr_eq(a, b),
            (Object::DictView(a), Object::DictView(b)) => Rc::ptr_eq(a, b),
            (Object::SimpleNamespace(a), Object::SimpleNamespace(b)) => Rc::ptr_eq(a, b),
            (Object::LazyIter(a), Object::LazyIter(b)) => Rc::ptr_eq(a, b),
            (Object::Capsule(a), Object::Capsule(b)) => Rc::ptr_eq(a, b),
            // Two foreign proxies are the *same* object iff they wrap the
            // same `PyObject*` (cpyext identity), even across distinct souls.
            (Object::Foreign(a), Object::Foreign(b)) => a.ptr == b.ptr,
            (Object::Unbound, Object::Unbound) => true,
            _ => false,
        }
    }

    /// `==` operator semantics — recursive value equality.
    pub fn eq_value(&self, other: &Self) -> bool {
        // The commonest pairs, ahead of the instance and set checks (the
        // arms below repeat them for a wrapped value).
        match (self, other) {
            (Object::Int(a), Object::Int(b)) => return a == b,
            (Object::Str(a), Object::Str(b)) => return a == b,
            (Object::Float(a), Object::Float(b)) => return a == b,
            _ => {}
        }
        // Subclasses of immutable built-ins (`class C(int)`,
        // `enum.IntEnum`, `_NamedIntConstant`, …) compare by the value
        // they wrap, so `C(5) == 5` and two distinct instances with the
        // same value are equal — exactly like CPython.
        let lhs_native = self.native_value();
        let rhs_native = other.native_value();
        if lhs_native.is_some() || rhs_native.is_some() {
            let l = lhs_native.as_ref().unwrap_or(self);
            let r = rhs_native.as_ref().unwrap_or(other);
            return l.eq_value(r);
        }
        // Two sets: on the sets themselves, with their stored hashes and
        // any Python comparison deferred (see `setalg`); the arms below
        // compare snapshots when that leaves it undecided.
        if matches!(self, Object::Set(_) | Object::FrozenSet(_))
            && matches!(other, Object::Set(_) | Object::FrozenSet(_))
        {
            let eq = crate::setalg::with_sets(self, other, |x, y| {
                crate::setalg::pure(|| crate::setalg::equal(x, y))
            });
            if let Some(Some(eq)) = eq {
                return eq;
            }
        }
        match (self, other) {
            (Object::None, Object::None) => true,
            (Object::Bool(a), Object::Bool(b)) => a == b,
            (Object::Int(a), Object::Int(b)) => a == b,
            (Object::Long(a), Object::Long(b)) => **a == **b,
            (Object::Int(a), Object::Long(b)) | (Object::Long(b), Object::Int(a)) => {
                **b == BigInt::from(*a)
            }
            (Object::Bool(a), Object::Int(b)) | (Object::Int(b), Object::Bool(a)) => {
                i64::from(*a) == *b
            }
            (Object::Bool(a), Object::Long(b)) | (Object::Long(b), Object::Bool(a)) => {
                **b == BigInt::from(i64::from(*a))
            }
            (Object::Float(a), Object::Float(b)) => a == b,
            (Object::Int(a), Object::Float(b)) | (Object::Float(b), Object::Int(a)) => {
                i64_eq_f64(*a, *b)
            }
            (Object::Long(a), Object::Float(b)) | (Object::Float(b), Object::Long(a)) => {
                bigint_eq_f64(a, *b)
            }
            (Object::Bool(a), Object::Float(b)) | (Object::Float(b), Object::Bool(a)) => {
                f64::from(i64::from(*a) as i32) == *b
            }
            (Object::Complex(a), Object::Complex(b)) => a.real == b.real && a.imag == b.imag,
            (Object::Complex(c), Object::Int(i)) | (Object::Int(i), Object::Complex(c)) => {
                c.imag == 0.0 && i64_eq_f64(*i, c.real)
            }
            (Object::Complex(c), Object::Float(f)) | (Object::Float(f), Object::Complex(c)) => {
                c.imag == 0.0 && c.real == *f
            }
            (Object::Complex(c), Object::Long(b)) | (Object::Long(b), Object::Complex(c)) => {
                c.imag == 0.0 && bigint_eq_f64(b, c.real)
            }
            // `complex_richcompare` folds bools through the numeric tower:
            // `0j == False` and `1+0j == True` (test_bool `test_complex`).
            (Object::Complex(c), Object::Bool(b)) | (Object::Bool(b), Object::Complex(c)) => {
                c.imag == 0.0 && c.real == f64::from(u8::from(*b))
            }
            (Object::Str(a), Object::Str(b)) => a == b,
            // Two surrogate-bearing strings compare code-point-wise. A `WStr`
            // never equals a plain `Str`: the invariant guarantees a `WStr`
            // holds >= 1 lone surrogate that no UTF-8 `Str` can contain, so the
            // mixed pair correctly falls through to the `_ => false` tail.
            (Object::WStr(a), Object::WStr(b)) => a == b,
            // Sequence comparison is element-wise `PyObject_RichCompareBool`,
            // which is identity-first — so `[nan] == [nan]` (same nan) is true.
            (Object::Tuple(a), Object::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| items_equal(x, y))
            }
            (Object::List(a), Object::List(b)) => {
                let a = a.borrow();
                let b = b.borrow();
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| items_equal(x, y))
            }
            (Object::Dict(a), Object::Dict(b)) => {
                let a = a.borrow();
                let b = b.borrow();
                if a.len() != b.len() {
                    return false;
                }
                for (k, v) in a.iter() {
                    match b.get(k) {
                        Some(v2) if v.eq_value(v2) => {}
                        _ => return false,
                    }
                }
                true
            }
            (Object::Bytes(a), Object::Bytes(b)) => a[..] == b[..],
            (Object::ByteArray(a), Object::ByteArray(b)) => *a.borrow() == *b.borrow(),
            (Object::Bytes(a), Object::ByteArray(b)) | (Object::ByteArray(b), Object::Bytes(a)) => {
                a[..] == *b.borrow()
            }
            // Snapshot mutable `set` operands before comparing: the element
            // `__eq__` invoked during the membership probe can re-enter and
            // clear the operand (bpo-46615), and holding a live `borrow()`
            // across that callback would panic with `BorrowMutError`.
            (Object::Set(a), Object::Set(b)) => {
                let (a, b) = (a.borrow().clone(), b.borrow().clone());
                sets_equal(&a, &b)
            }
            (Object::FrozenSet(a), Object::FrozenSet(b)) => sets_equal(a, b),
            (Object::Set(a), Object::FrozenSet(b)) | (Object::FrozenSet(b), Object::Set(a)) => {
                let a = a.borrow().clone();
                sets_equal(&a, b)
            }
            // `memoryview` compares by buffer contents (CPython
            // `memory_richcompare`): structural match on format/itemsize/
            // shape plus byte-identical elements. A released view falls back
            // to object identity, exactly like CPython's `BASE_INACCESSIBLE`.
            (Object::MemoryView(a), Object::MemoryView(b)) => {
                if a.released.get() || b.released.get() {
                    Rc::ptr_eq(a, b)
                } else {
                    a.buffer_eq(b)
                }
            }
            // A released view compares unequal to any buffer (CPython
            // `BASE_INACCESSIBLE` short-circuits to NotEqual).
            (Object::MemoryView(a), Object::Bytes(b))
            | (Object::Bytes(b), Object::MemoryView(a)) => !a.released.get() && a.eq_byte_slice(b),
            (Object::MemoryView(a), Object::ByteArray(b))
            | (Object::ByteArray(b), Object::MemoryView(a)) => {
                !a.released.get() && a.eq_byte_slice(&b.borrow())
            }
            // Any other buffer exporter (`array.array`, a PEP 688
            // `__buffer__` class) compares structurally through its exported
            // view — format/shape plus contents, like CPython's
            // `memory_richcompare` (test_memoryview.test_compare with
            // `array('i', …)`).
            (Object::MemoryView(a), other @ Object::Instance(_))
            | (other @ Object::Instance(_), Object::MemoryView(a)) => {
                if a.released.get() {
                    return false;
                }
                if let Some(b) =
                    crate::builtins::buffer_exported_view(other, crate::builtins::PYBUF_FULL_RO)
                {
                    return a.buffer_eq(&b);
                }
                // A C-extension exporter (`_testbuffer.ndarray`, numpy)
                // crosses as an `Instance` wearing its C class and exports
                // through `bf_getbuffer`, not a PEP 688 `__buffer__` — take
                // its buffer via the C-API bridge and compare values.
                match crate::foreign::get_buffer_obj(other) {
                    Ok(Object::MemoryView(b)) => a.buffer_eq(&b),
                    _ => false,
                }
            }
            // A C-extension exporter (`_testbuffer.ndarray`, numpy):
            // CPython's `memory_richcompare` takes the other operand's
            // buffer and compares element values, so `memoryview == nd`
            // works for any exporter (test_buffer's compare matrix).
            (Object::MemoryView(a), Object::Foreign(soul))
            | (Object::Foreign(soul), Object::MemoryView(a)) => {
                if a.released.get() {
                    return false;
                }
                match crate::foreign::get_buffer(soul) {
                    Ok(Object::MemoryView(b)) => a.buffer_eq(&b),
                    _ => false,
                }
            }
            // `slice` objects compare as the `(start, stop, step)` triple
            // (CPython's `slice_richcompare`), identity-first per field so
            // `slice(None)` fields (NaN-free here, but consistent) match.
            (Object::Slice(a), Object::Slice(b)) => {
                (a.start.is_same(&b.start) || a.start.eq_value(&b.start))
                    && (a.stop.is_same(&b.stop) || a.stop.eq_value(&b.stop))
                    && (a.step.is_same(&b.step) || a.step.eq_value(&b.step))
            }
            // Namespace-shaped values: `types.SimpleNamespace` compares
            // `vars(a) == vars(b)`, and PEP 585 generic aliases (also
            // carried in this representation, keyed by `__origin__` /
            // `__args__` / `__parameters__`) compare those fields — both
            // reduce to dict-content equality (`list[int] == list[int]`).
            (Object::SimpleNamespace(a), Object::SimpleNamespace(b)) => {
                Rc::ptr_eq(a, b) || {
                    let (a, b) = (a.borrow(), b.borrow());
                    if let (Some(p), Some(q)) = (alias_parts(&a), alias_parts(&b)) {
                        return p.unpacked == q.unpacked
                            && (p.origin.is_same(q.origin) || p.origin.eq_value(q.origin))
                            && (p.args.is_same(q.args) || p.args.eq_value(q.args));
                    }
                    a.len() == b.len()
                        && a.iter()
                            .all(|(k, v)| b.get(k).is_some_and(|w| v.is_same(w) || v.eq_value(w)))
                }
            }
            // Reference-identity equality for class / module / function
            // / builtin / method values. CPython falls back to identity
            // here, and our `in` / dict-key checks rely on it.
            (Object::Type(a), Object::Type(b)) => Rc::ptr_eq(a, b),
            (Object::Module(a), Object::Module(b)) => Rc::ptr_eq(a, b),
            (Object::Function(a), Object::Function(b)) => Rc::ptr_eq(a, b),
            (Object::Builtin(a), Object::Builtin(b)) => Rc::ptr_eq(a, b),
            (Object::Instance(a), Object::Instance(b)) => Rc::ptr_eq(a, b),
            // Bound methods compare like CPython's `method_richcompare`:
            // `__func__` by equality, `__self__` by identity. Two freshly
            // bound references to the same method on the same object are
            // therefore equal even though they're distinct allocations.
            (Object::BoundMethod(a), Object::BoundMethod(b)) => {
                let func_eq = match (&a.function, &b.function) {
                    // Built-in methods are materialized fresh on each
                    // attribute access; CPython's `meth_richcompare`
                    // compares the C method def — same receiver + same
                    // name resolves to the same def here.
                    (Object::Builtin(x), Object::Builtin(y)) => {
                        Rc::ptr_eq(x, y) || x.name == y.name
                    }
                    _ => a.function.eq_value(&b.function),
                };
                func_eq && a.receiver.is_same(&b.receiver)
            }
            // `dict_keys` / `dict_items` views are set-like (CPython
            // `dictview_richcompare`): equal when they hold the same set of
            // keys / `(key, value)` pairs, regardless of insertion order or
            // which backing dict they came from.
            (Object::DictView(a), Object::DictView(b)) => {
                Rc::ptr_eq(a, b) || dict_view_set_eq(a, b)
            }
            // `range` compares by the *sequence it generates*, not the raw
            // `(start, stop, step)` triple (CPython `range_equals`): equal
            // iff the lengths match, and — when non-empty — the starts match,
            // and — when length > 1 — the steps match. So `range(0, 3, 2) ==
            // range(0, 4, 2)` (both yield `[0, 2]`) and every empty range
            // compares equal (`range(0) == range(5, 5)`), while `range(3) !=
            // range(4)`. `pandas.RangeIndex.equals` (and thus `DataFrame`
            // round-trip equality) rides on this. Kept bit-for-bit consistent
            // with the `range` hash in `py_hash_value`.
            (Object::Range(a), Object::Range(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                if a.big.is_some() || b.big.is_some() {
                    // Full-width comparison (test_range's `2**200` bounds).
                    let la = range_len_bigint(a);
                    let zero = BigInt::from(0);
                    if la != range_len_bigint(b) {
                        return false;
                    }
                    if la == zero {
                        return true;
                    }
                    let (sa, _, ta) = a.bounds();
                    let (sb, _, tb) = b.bounds();
                    if sa != sb {
                        return false;
                    }
                    return la == BigInt::from(1) || ta == tb;
                }
                let la = range_len_i128(a);
                if la != range_len_i128(b) {
                    false
                } else if la == 0 {
                    true
                } else if a.start != b.start {
                    false
                } else {
                    la == 1 || a.step == b.step
                }
            }
            // Code objects compare *by value* in CPython (`code_richcompare`
            // walks name/bytecode/consts/names/…): `compile(s) ==
            // compile(s)` is True (test_codeop compares `compile_command`
            // output against a fresh `compile`).
            (Object::Code(a), Object::Code(b)) => Rc::ptr_eq(a, b) || code_value_eq(a, b),
            // CPython's default `tp_richcompare` (no user `__eq__`) falls
            // back to *identity*: `x == x` is True and `x == y` is False
            // for distinct objects. This covers reference types without
            // value semantics — frames, generators, tracebacks, cells,
            // … — where `bdb`/`pdb` rely on `frame ==
            // self.returnframe`. Returning a flat `false` here would make
            // even `frame == frame` False.
            _ => self.is_same(other),
        }
    }

    /// Total-order comparison for the (small) set of orderable
    /// types: ints, floats, strings, tuples, lists. Other
    /// combinations return [`Err`] mapping to Python's `TypeError`.
    pub fn cmp(&self, other: &Self) -> Result<Ordering, RuntimeError> {
        use Object as O;
        // Order `int`/`str`/… subclass instances by the value they wrap.
        let lhs_native = self.native_value();
        let rhs_native = other.native_value();
        if lhs_native.is_some() || rhs_native.is_some() {
            let l = lhs_native.as_ref().unwrap_or(self);
            let r = rhs_native.as_ref().unwrap_or(other);
            return l.cmp(r);
        }
        match (self, other) {
            (O::Int(a), O::Int(b)) => Ok(a.cmp(b)),
            (O::Long(a), O::Long(b)) => Ok((**a).cmp(b)),
            (O::Int(a), O::Long(b)) => Ok(BigInt::from(*a).cmp(b)),
            (O::Long(a), O::Int(b)) => Ok((**a).cmp(&BigInt::from(*b))),
            // NaN is unordered: CPython's sort/min/max only ever ask `a < b`,
            // which is False both ways for NaN — observationally `Equal`
            // (stable sort keeps original order, test_sort
            // test_unsafe_tuple_compare).
            (O::Float(a), O::Float(b)) => Ok(a.partial_cmp(b).unwrap_or(Ordering::Equal)),
            (O::Int(a), O::Float(b)) => i64_cmp_f64(*a, *b),
            (O::Float(a), O::Int(b)) => Ok(i64_cmp_f64(*b, *a)?.reverse()),
            (O::Long(a), O::Float(b)) => Ok(bigint_cmp_f64(a, *b)?),
            (O::Float(a), O::Long(b)) => Ok(bigint_cmp_f64(b, *a)?.reverse()),
            (O::Bool(a), O::Bool(b)) => Ok(a.cmp(b)),
            (O::Bool(a), O::Int(b)) => Ok(i64::from(*a).cmp(b)),
            (O::Int(a), O::Bool(b)) => Ok(a.cmp(&i64::from(*b))),
            (O::Bool(a), O::Long(b)) => Ok(BigInt::from(i64::from(*a)).cmp(b)),
            (O::Long(a), O::Bool(b)) => Ok((**a).cmp(&BigInt::from(i64::from(*b)))),
            (O::Bool(a), O::Float(b)) => Ok((i64::from(*a) as f64)
                .partial_cmp(b)
                .unwrap_or(Ordering::Equal)),
            (O::Float(a), O::Bool(b)) => Ok(a
                .partial_cmp(&(i64::from(*b) as f64))
                .unwrap_or(Ordering::Equal)),
            (O::Str(a), O::Str(b)) => Ok(a.cmp(b)),
            // Any comparison involving a surrogate-bearing string orders by
            // code point (CPython compares `str` by code point; UTF-8 byte
            // order already matches that for the pure-`Str` fast path above).
            // A lone surrogate (U+D800..U+DFFF) thus sorts between U+D7FF and
            // U+E000, exactly as in CPython.
            (O::Str(_), O::WStr(_)) | (O::WStr(_), O::Str(_)) | (O::WStr(_), O::WStr(_)) => {
                let a = self.str_codepoints().unwrap();
                let b = other.str_codepoints().unwrap();
                Ok(a.cmp(&b))
            }
            // bytes/bytearray order lexicographically by byte value;
            // the four mixed combinations all compare (CPython's
            // shared `bytes_richcompare` buffer path).
            (O::Bytes(a), O::Bytes(b)) => Ok(a.as_ref().cmp(b.as_ref())),
            (O::Bytes(a), O::ByteArray(b)) => Ok(a.as_ref()[..].cmp(&b.borrow()[..])),
            (O::ByteArray(a), O::Bytes(b)) => Ok(a.borrow()[..].cmp(b.as_ref())),
            (O::ByteArray(a), O::ByteArray(b)) => {
                let bv = b.borrow().clone();
                Ok(a.borrow()[..].cmp(&bv[..]))
            }
            (O::Tuple(a), O::Tuple(b)) => seq_cmp(a, b),
            (O::Slice(a), O::Slice(b)) => seq_cmp(
                &[a.start.clone(), a.stop.clone(), a.step.clone()],
                &[b.start.clone(), b.stop.clone(), b.step.clone()],
            ),
            (O::List(a), O::List(b)) => {
                let a = a.borrow();
                let b = b.borrow();
                seq_cmp(&a, &b)
            }
            _ => {
                if crate::hot_gates::env_flags::cmp_bt() {
                    eprintln!(
                        "[CMP_BT vm-lt] '{}' vs '{}'\n{:?}",
                        self.type_name_owned(),
                        other.type_name_owned(),
                        std::backtrace::Backtrace::force_capture()
                    );
                }
                Err(type_error(format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    self.type_name_owned(),
                    other.type_name_owned()
                )))
            }
        }
    }

    /// `item in self` for a string and what isn't one itself: an instance of
    /// a subclass of `str` stands for its text.
    #[cold]
    fn contains_text_of(&self, item: &Self) -> Result<bool, RuntimeError> {
        if let Object::Instance(inst) = item {
            if let Some(text @ (Object::Str(_) | Object::WStr(_))) = inst.native.get() {
                return self.contains(text);
            }
        }
        Err(type_error(format!(
            "'in <string>' requires string as left operand, not {}",
            item.type_name_owned()
        )))
    }

    /// Membership: `x in container`.
    pub fn contains(&self, item: &Self) -> Result<bool, RuntimeError> {
        match self {
            // CPython's `PyObject_RichCompareBool` short-circuits on identity
            // before `==` (so `nan in [nan]` for the same nan is `True`) and
            // otherwise dispatches Python `__eq__` (both directions),
            // propagating any exception it raises.
            Object::Tuple(items) => {
                for x in items.iter() {
                    if member_eq(x, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Object::List(items) => {
                // (Each item read as the comparison before it left the list,
                // with no borrow held while an `__eq__` runs.)
                let found = crate::builtins::list_find_live(items, item, 0, usize::MAX)?;
                Ok(found.is_some())
            }
            Object::Str(haystack) => match item {
                // Short-needle search without the two-way searcher's
                // per-call preprocessing (see `builtins::substr_find`).
                Object::Str(needle) => Ok(crate::builtins::substr_find(haystack, needle).is_some()),
                // `"..." in wstr`: a surrogate-bearing needle can never be a
                // substring of a pure-UTF-8 haystack, so this is always false.
                Object::WStr(_) => Ok(false),
                _ => self.contains_text_of(item),
            },
            // Substring search over a surrogate-bearing haystack works on code
            // points so a lone surrogate matches itself.
            Object::WStr(_) => match item {
                Object::Str(_) | Object::WStr(_) => {
                    let hay = self.str_codepoints().unwrap();
                    let needle = item.str_codepoints().unwrap();
                    Ok(codepoint_subslice_contains(&hay, &needle))
                }
                _ => self.contains_text_of(item),
            },
            Object::Dict(d) => {
                // `unhashable in {…}` raises TypeError, exactly like a
                // direct `d[unhashable]` lookup (CPython `PyDict_Contains`).
                crate::builtins::ensure_dict_key(item)?;
                if dict_key_is_reentrant(item) {
                    // A key with user `__eq__` compares through Python (which
                    // may raise, or mutate `d` mid-probe — gh-140551).
                    return Ok(dict_reentrant_find(d, item)?.is_some());
                }
                let (hit, deferred) = with_key_eq_deferred(|| {
                    key_cmp_scope(|| d.borrow().contains_key(&DictKey(item.clone())))
                });
                let hit = hit?;
                if hit {
                    return Ok(true);
                }
                if deferred {
                    // A *stored* key needed a Python comparison (bpo-40489:
                    // `'test' in d` hitting a `str` subclass whose `__eq__`
                    // clears `d`); retry borrow-free.
                    return Ok(dict_reentrant_find(d, item)?.is_some());
                }
                Ok(false)
            }
            // Set membership retries an unhashable `set` operand as a
            // frozenset (CPython `set_lookkey`); a `list`/etc. still raises.
            Object::Set(s) => {
                let key = crate::builtins::set_membership_key(item)?;
                // A custom `__eq__` raising during a hash collision aborts the
                // lookup in CPython (test_badcmp `s.__contains__(BadCmp())`),
                // and one may change the set.
                crate::keyed::set_has(s, &key.0)
            }
            Object::FrozenSet(s) => {
                let key = crate::builtins::set_membership_key(item)?;
                key_cmp_scope(|| s.contains(&key))
            }
            Object::Bytes(haystack) => bytes_membership(haystack, item),
            Object::ByteArray(haystack) => {
                // (A plain needle converts without running code: the
                // bytes are searched where they are.)
                if matches!(
                    item,
                    Object::Int(_)
                        | Object::Bool(_)
                        | Object::Long(_)
                        | Object::Bytes(_)
                        | Object::ByteArray(_)
                ) {
                    return bytes_membership(&haystack.borrow(), item);
                }
                // Hold a buffer export: converting `item` can reenter
                // Python (a user `__index__`/`__buffer__`) that tries to
                // resize this bytearray; the resize then raises
                // BufferError at the mutation site (gh-142560).
                let _guard = ByteArrayExportGuard::new(haystack.clone());
                let hay: Vec<u8> = haystack.borrow().clone();
                bytes_membership(&hay, item)
            }
            Object::Range(r) => {
                use num_traits::ToPrimitive;
                let big_item: Option<BigInt> = match item {
                    Object::Bool(b) => Some(BigInt::from(i64::from(*b))),
                    Object::Int(i) => Some(BigInt::from(*i)),
                    Object::Long(b) => Some((**b).clone()),
                    _ => None,
                };
                if r.big.is_some() {
                    if let Some(i) = big_item.clone() {
                        let (start, stop, step) = r.bounds();
                        let zero = BigInt::from(0);
                        return if step > zero {
                            Ok(i >= start && i < stop && (i - start) % step == zero)
                        } else if step < zero {
                            Ok(i <= start && i > stop && (start - i) % (-step) == zero)
                        } else {
                            Ok(false)
                        };
                    }
                }
                let i: Option<i128> = match item {
                    Object::Bool(b) => Some(i128::from(*b)),
                    Object::Int(i) => Some(i128::from(*i)),
                    Object::Long(b) => b.to_i128(),
                    _ => None,
                };
                // A `Long` outside i128 can't be a member of a non-big
                // range... unless the fallthrough below finds it via `==`
                // scan — but a pure-int probe is exactly CPython's
                // arithmetic fast path, so answer directly.
                if big_item.is_some() && i.is_none() && r.big.is_none() {
                    return Ok(false);
                }
                if let Some(i) = i {
                    if r.step > 0 {
                        Ok(i >= r.start && i < r.stop && (i - r.start) % r.step == 0)
                    } else if r.step < 0 {
                        Ok(i <= r.start && i > r.stop && (r.start - i) % (-r.step) == 0)
                    } else {
                        Ok(false)
                    }
                } else {
                    // CPython's `range_contains` fast-paths only exact
                    // ints/bools; every other type falls back to
                    // `_PySequence_IterSearch`, so `5.0 in range(10)` and an
                    // always-equal object are found through per-element `==`
                    // (test_range.test_contains / test_types).
                    let mut cur = r.start;
                    while (r.step > 0 && cur < r.stop) || (r.step < 0 && cur > r.stop) {
                        if member_eq(&int_from_i128(cur), item)? {
                            return Ok(true);
                        }
                        cur += r.step;
                    }
                    Ok(false)
                }
            }
            Object::MappingProxy(d) => Ok(d.borrow().contains_key(&DictKey(item.clone()))),
            // Static fallback; the VM's `in` dispatch delegates to the
            // wrapped mapping's own `__contains__` first.
            Object::MappingProxyObj(inner) => inner.contains(item),
            // View membership matches the dict's own: user `__hash__`/
            // `__eq__` dispatch through Python and their exceptions
            // propagate (test_dictviews.test_compare_error).
            Object::DictView(v) => match v.kind {
                DictViewKind::Keys => Object::Dict(v.dict.clone()).contains(item),
                DictViewKind::Values => {
                    let snapshot: Vec<Object> = v.dict.borrow().values().cloned().collect();
                    for x in &snapshot {
                        if member_eq(x, item)? {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                }
                DictViewKind::Items => {
                    if let Object::Tuple(t) = item {
                        if t.len() == 2 {
                            crate::builtins::ensure_dict_key(&t[0])?;
                            if let Some(stored) = crate::builtins::dict_lookup(&v.dict, &t[0])? {
                                return member_eq(&stored, &t[1]);
                            }
                            return Ok(false);
                        }
                    }
                    Ok(false)
                }
            },
            // CPython has no `sq_contains` for memoryview, so `x in m` walks
            // the sequence protocol: released views raise ValueError, 0-dim
            // TypeError, deeper views NotImplementedError, and a 1-D view
            // compares its unpacked elements by value (`1.0 in m` works for
            // a float view — test_buffer.test_memoryview_sequence).
            Object::MemoryView(mv) => {
                if mv.released.get() {
                    return Err(crate::value_error(
                        "operation forbidden on released memoryview object",
                    ));
                }
                let elems = crate::mv_element_objects(mv)?;
                for x in &elems {
                    if member_eq(x, item)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // A built-in-subclass instance (`class C(dict)`, …) contains
            // through its wrapped native payload — the receiver-side
            // analogue of CPython dispatching `sq_contains` on the base.
            Object::Instance(inst) => match inst.native.get() {
                Some(native) => native.contains(item),
                None => Err(type_error(format!(
                    "argument of type '{}' is not a container or iterable",
                    self.type_name_owned()
                ))),
            },
            _ => Err(type_error(format!(
                "argument of type '{}' is not a container or iterable",
                self.type_name_owned()
            ))),
        }
    }

    /// Make an iterator over `self`. The returned [`PyIterator`]
    /// drains the source on each `next_value` call.
    pub fn make_iter(&self) -> Result<PyIterator, RuntimeError> {
        match self {
            Object::List(items) => Ok(PyIterator::List {
                items: items.clone(),
                index: 0,
                owner: None,
            }),
            Object::Tuple(items) => Ok(PyIterator::Tuple {
                items: items.clone(),
                index: 0,
            }),
            Object::Str(s) => Ok(PyIterator::Str {
                s: s.clone(),
                index: 0,
            }),
            // Iterating a surrogate-bearing string yields one length-1 string
            // per code point (a lone surrogate becomes a length-1 `WStr`).
            Object::WStr(cps) => Ok(PyIterator::List {
                items: Rc::new(RefCell::new(
                    cps.iter()
                        .map(|&c| Object::str_from_codepoints(vec![c]))
                        .collect(),
                )),
                index: 0,
                owner: None,
            }),
            Object::Range(r) => Ok({
                if let Some(b) = &r.big {
                    // CPython's `longrange_iterator`: bounds past i128.
                    PyIterator::RangeBig {
                        current: Box::new(b.0.clone()),
                        stop: Box::new(b.1.clone()),
                        step: Box::new(b.2.clone()),
                    }
                } else {
                    match (
                        i64::try_from(r.start),
                        i64::try_from(r.stop),
                        i64::try_from(r.step),
                    ) {
                        // `current += step` must not overflow after the last
                        // yielded element (current peaks at stop-1+step for
                        // positive step, bottoms at stop+1+step for negative),
                        // so boundary-hugging ranges take the i128 variant too.
                        (Ok(current), Ok(stop), Ok(step)) if stop.checked_add(step).is_some() => {
                            PyIterator::Range {
                                current,
                                stop,
                                step,
                            }
                        }
                        _ => PyIterator::RangeHuge {
                            current: r.start,
                            stop: r.stop,
                            step: r.step,
                        },
                    }
                }
            }),
            Object::Dict(d) => {
                let len = d.borrow().len();
                Ok(PyIterator::DictKeys {
                    kind: DictViewKind::Keys,
                    index: 0,
                    dict: Some(d.clone()),
                    len,
                    watch: None,
                    reverse: false,
                    owner: None,
                    odict: None,
                })
            }
            Object::Set(s) => {
                // A *live* iterator (not a snapshot): keep the set alive for
                // the cycle GC to trace and detect size changes mid-iteration.
                Ok(PyIterator::Set {
                    set: s.clone(),
                    index: 0,
                    len: s.borrow().len(),
                })
            }
            Object::FrozenSet(s) => {
                if s.len() > EARLY_LEN {
                    return Ok(PyIterator::Early {
                        src: self.clone(),
                        at: 0,
                        steps: 0,
                    });
                }
                let items: Vec<Object> = s.iter().map(|k| k.0.clone()).collect();
                Ok(PyIterator::List {
                    items: Rc::new(RefCell::new(items)),
                    index: 0,
                    owner: None,
                })
            }
            Object::Bytes(b) => Ok(PyIterator::Bytes {
                data: b.clone(),
                index: 0,
            }),
            Object::ByteArray(b) => Ok(PyIterator::ByteArray {
                data: b.clone(),
                index: 0,
            }),
            Object::MemoryView(mv) => {
                if mv.released.get() {
                    return Err(value_error(
                        "operation forbidden on released memoryview object",
                    ));
                }
                // CPython's `memoryiter` yields *format-unpacked elements*
                // (an `int64` exporter iterates as Python ints, `'d'` as
                // floats), not raw bytes — pandas' `Index(memoryview(arr))`
                // takes `list(data)` and depends on it. Multi-dimensional
                // iteration would yield sub-views; CPython raises
                // NotImplementedError there and so do we.
                let shape = mv.shape_dims();
                if shape.len() > 1 {
                    return Err(crate::error::not_implemented_error(
                        "multi-dimensional sub-views are not implemented",
                    ));
                }
                // A plain byte view of a `bytes` object: its bytes, which
                // can't change, stepped as the `bytes` object's would be
                // (no object made for each element first).
                if let (Some((start, len)), MemoryViewBuffer::Bytes(all)) =
                    (crate::mv_plain_bytes(mv), &mv.buffer)
                {
                    // (The whole object shares its storage; a window is
                    // copied.)
                    let data = if start == 0 && len == all.len() {
                        Some(all.clone())
                    } else {
                        all.get(start..start + len).map(SharedSlice::from)
                    };
                    if let Some(data) = data {
                        return Ok(PyIterator::Bytes { data, index: 0 });
                    }
                }
                // A plain byte view over a whole `bytearray` (which can't
                // be resized while the view exports it): the bytearray's
                // live iterator, which sees a store made mid-loop, as
                // CPython's `memoryiter` does.
                if let (Some((0, len)), MemoryViewBuffer::ByteArray(data)) =
                    (crate::mv_plain_bytes(mv), &mv.buffer)
                {
                    if data.try_borrow().is_ok_and(|d| d.len() == len) {
                        return Ok(PyIterator::ByteArray {
                            data: data.clone(),
                            index: 0,
                        });
                    }
                }
                let items = crate::mv_element_objects(mv)?;
                Ok(PyIterator::List {
                    items: Rc::new(RefCell::new(items)),
                    index: 0,
                    owner: None,
                })
            }
            Object::DictView(v) => {
                // All three view kinds iterate through the same guarded
                // live cursor so a mid-loop structural mutation of the
                // source dict raises RuntimeError from any of them
                // (CPython's `dictiter_iternextvalue`/`iternextitem`
                // share the key-iterator's trip-wires).
                let len = v.dict.borrow().len();
                Ok(PyIterator::DictKeys {
                    kind: v.kind,
                    index: 0,
                    dict: Some(v.dict.clone()),
                    len,
                    watch: None,
                    reverse: false,
                    owner: v.owner.clone(),
                    odict: None,
                })
            }
            Object::MappingProxy(d) => {
                let len = d.borrow().len();
                Ok(PyIterator::DictKeys {
                    kind: DictViewKind::Keys,
                    index: 0,
                    dict: Some(d.clone()),
                    len,
                    watch: None,
                    reverse: false,
                    owner: None,
                    odict: None,
                })
            }
            // Static fallback; the VM's iteration dispatch delegates to
            // the wrapped mapping's own `__iter__` first.
            Object::MappingProxyObj(inner) => inner.make_iter(),
            Object::File(file) => {
                // CPython's file object is its own iterator: each step calls
                // ``readline`` and yields the line, raising StopIteration at
                // EOF. We stream lazily (one line per `next`) rather than
                // draining up front — eager draining would block on pipes /
                // `sys.stdin` until EOF and breaks binary-mode files, which
                // must yield ``bytes`` lines.
                Ok(PyIterator::File { file: file.clone() })
            }
            // A native iterator is its own iterable: `iter(it) is it` in
            // Python, and passing one to a plain builtin (`zip`,
            // `dict.fromkeys`, `set`, …) must drain *the same cursor* —
            // partial consumption (`zip(range(n), it)`) must leave `it`
            // positioned at the first unconsumed element.
            Object::Iter(it) => Ok(PyIterator::Shared(it.clone())),
            // Iterables the object-level factory can't build a `PyIterator`
            // for on its own — they need the running interpreter to drive
            // their `__iter__`/`__next__` (or `tp_iter`/`tp_iternext`):
            //   * `Instance`  — a user/extension class (incl. a bridged
            //     Cython generator or generator-expression, which crosses
            //     into the VM as an `Instance` of its bridged type).
            //   * `Foreign`   — an opaque C object (numpy array iterator,
            //     any C `tp_iter` type).
            //   * `Generator` / `Coroutine` — VM generators driven by
            //     `send`.
            // A builtin invoked from C reaches here (Cython compiles
            // `sum(stop - start for start, stop in slices)` in pandas'
            // `get_blkno_indexers`, reached by `merge`/`reindex`/`drop`, to
            // a C `sum()` over a generator object). Drive it through the
            // active interpreter's iterator protocol and materialise the
            // elements — every builtin routed here (`sum`/`min`/`max`/
            // `sorted`/`list`/`tuple`/`any`/`all`/…) consumes the iterable
            // in full, so eager collection matches their semantics.
            Object::Instance(_)
            | Object::Foreign(_)
            | Object::Generator(_)
            | Object::Coroutine(_)
            | Object::LazyIter(_) => {
                let ptr = crate::vm_singletons::current_interpreter_ptr().ok_or_else(|| {
                    type_error(format!(
                        "'{}' object is not iterable",
                        self.type_name_owned()
                    ))
                })?;
                // SAFETY: published by the enclosing VM frame still live on
                // this thread; the GIL keeps the access exclusive. Same
                // reentrant-callback pattern as `current_interp_eq` above.
                let interp = unsafe { &mut *ptr };
                let iter = interp.iter_object(self.clone())?;
                let mut items = Vec::new();
                while let Some(v) = interp.iter_next_object(iter.clone())? {
                    items.push(v);
                }
                Ok(PyIterator::List {
                    items: Rc::new(RefCell::new(items)),
                    index: 0,
                    owner: None,
                })
            }
            _ => Err(type_error(format!(
                "'{}' object is not iterable",
                self.type_name_owned()
            ))),
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Object::None => "NoneType",
            Object::Unbound => "NoneType",
            Object::Bool(_) => "bool",
            Object::Int(_) => "int",
            Object::Long(_) => "int",
            Object::Complex(_) => "complex",
            Object::Float(_) => "float",
            Object::Str(_) => "str",
            // A surrogate-bearing string is still a `str` to Python.
            Object::WStr(_) => "str",
            Object::Tuple(_) => "tuple",
            Object::List(_) => "list",
            Object::Dict(_) => "dict",
            Object::Range(_) => "range",
            Object::Function(_) => "function",
            Object::Builtin(_) => "builtin_function_or_method",
            Object::BoundMethod(_) => "method",
            Object::Code(_) => "code",
            // `enumerate` / `reversed` objects are instances of their own
            // real types in CPython; anything else reports the generic
            // iterator name (`try_borrow` in case the cursor is mid-step).
            Object::Iter(it) => match it.try_borrow().as_deref() {
                Ok(PyIterator::Enumerate { .. }) => "enumerate",
                Ok(c) if c.is_reversed() => "reversed",
                _ => "iterator",
            },
            Object::Slice(_) => "slice",
            Object::Cell(_) => "cell",
            Object::Type(_) => "type",
            // For Instance we'd ideally return the class name, but
            // type_name returns &'static; callers that need the real
            // name use Object::type_name_owned below.
            Object::Instance(_) => "object",
            Object::Module(_) => "module",
            Object::Generator(_) => "generator",
            Object::Coroutine(_) => "coroutine",
            Object::AsyncGenerator(_) => "async_generator",
            Object::AsyncGenAwait(a) => a.kind.type_name(),
            Object::Bytes(_) => "bytes",
            Object::ByteArray(_) => "bytearray",
            Object::Set(_) => "set",
            Object::FrozenSet(_) => "frozenset",
            Object::File(_) => "file",
            Object::Property(_) => "property",
            Object::StaticMethod(_) => "staticmethod",
            Object::ClassMethod(_) => "classmethod",
            Object::SlotDescriptor(sd) if sd.is_getset() => "getset_descriptor",
            Object::SlotDescriptor(_) => "member_descriptor",
            Object::Frame(_) => "frame",
            Object::Traceback(_) => "traceback",
            Object::MemoryView(_) => "memoryview",
            Object::MappingProxy(_) | Object::MappingProxyObj(_) => "mappingproxy",
            Object::DictView(v) => v.kind.type_name(),
            Object::SimpleNamespace(_) => "SimpleNamespace",
            Object::LazyIter(l) => l.type_name(),
            Object::Capsule(_) => "PyCapsule",
            // The real (dynamic) `tp_name` is only available via
            // type_name_owned; this static placeholder mirrors Instance.
            Object::Foreign(_) => "object",
        }
    }

    /// Like [`type_name`], but returns the user-class name for
    /// `Object::Instance` instead of the static placeholder.
    /// CPython's `%T` format unit: `type(obj).__module__.__qualname__`
    /// with the `builtins` prefix dropped (`test.test_str.PseudoFloat`,
    /// `float`). Built-in and bridged types fall back to
    /// [`Self::type_name_owned`].
    pub fn type_name_fq(&self) -> String {
        if let Object::Instance(inst) = self {
            let cls = inst.cls();
            if cls.c_tp_name.get().is_none() {
                return cls.fully_qualified_name();
            }
        }
        self.type_name_owned()
    }

    pub fn type_name_owned(&self) -> String {
        match self {
            // A bridged extension class renders its C `tp_name`
            // (`'numpy.ndarray'`), exactly as CPython's `tp_name`-based
            // `TypeError` text does; pure-Python classes keep the bare name.
            Object::Instance(inst) => {
                let cls = inst.cls();
                match cls.c_tp_name.get() {
                    Some(full) => full.to_owned(),
                    None => cls.name.clone(),
                }
            }
            // `type_name_owned` is `type(obj).__name__`. For a *class* object
            // that is its metaclass (`type` for a plain class, `ABCMeta`/an
            // `EnumMeta`, … otherwise) — never a `type[<name>]` alias. CPython's
            // error text ("'<' not supported between instances of 'type' and
            // 'type'", which pandas' groupby idxmax/idxmin over an object column
            // matches on) depends on this being the bare metaclass name.
            Object::Type(t) => t
                .metaclass
                .try_borrow()
                .ok()
                .and_then(|m| m.as_ref().map(|mc| mc.name.clone()))
                .unwrap_or_else(|| "type".to_string()),
            // `type_name_owned` feeds CPython-style `TypeError` text, which
            // uses the raw `tp_name` (`'numpy.float64'`,
            // `'pandas._libs.tslibs.offsets.Nano'`) — not the bare `__name__`.
            Object::Foreign(s) => s.tp_name.to_string(),
            other => other.type_name().to_owned(),
        }
    }

    /// Python `repr()` — produces a string that, when fed back, would
    /// round-trip to the same value for the basic types we support.
    pub fn repr(&self) -> String {
        match self {
            Object::None => "None".to_owned(),
            Object::Unbound => "<unbound>".to_owned(),
            Object::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
            Object::Int(i) => i.to_string(),
            Object::Long(b) => bigint_decimal(b),
            Object::Complex(c) => complex_repr(c.real, c.imag),
            Object::Float(f) => float_repr(*f),
            Object::Str(s) => {
                // CPython quote selection (Objects/unicodeobject.c
                // `unicode_repr`): use '\'' unless the string contains a
                // single quote and no double quote, in which case use '"'
                // so the single quotes need not be escaped.
                // (The quotes found by vector scans, and the text copied
                // a run of plain bytes at a time: printable ASCII other
                // than the backslash and the quote. A byte at a time,
                // each tested on its own, cost 30 instructions a byte;
                // a character at a time, decoded and encoded again, 65.)
                let bytes = s.as_bytes();
                let has_single = memchr::memchr(b'\'', bytes).is_some();
                let has_double = has_single && memchr::memchr(b'"', bytes).is_some();
                let quote = if has_single && !has_double {
                    b'"'
                } else {
                    b'\''
                };
                let mut out = Vec::with_capacity(bytes.len() + 2);
                out.push(quote);
                let mut at = 0;
                while at < bytes.len() {
                    let run = bytes[at..]
                        .iter()
                        .position(|&b| REPR_ATTENTION[usize::from(b)] || b == quote)
                        .unwrap_or(bytes.len() - at);
                    out.extend_from_slice(&bytes[at..at + run]);
                    at += run;
                    let Some(&b) = bytes.get(at) else {
                        break;
                    };
                    // (U+00C0 to U+00FF, the accented Latin-1 letters and
                    // the two signs among them, are all printable.)
                    if b == 0xC3 {
                        out.extend_from_slice(&bytes[at..at + 2]);
                        at += 2;
                        continue;
                    }
                    let Some(c) = s[at..].chars().next() else {
                        break;
                    };
                    let width = c.len_utf8();
                    match c {
                        '\\' => out.extend_from_slice(b"\\\\"),
                        '\n' => out.extend_from_slice(b"\\n"),
                        '\r' => out.extend_from_slice(b"\\r"),
                        '\t' => out.extend_from_slice(b"\\t"),
                        c if c as u32 == u32::from(quote) => {
                            out.push(b'\\');
                            out.push(quote);
                        }
                        c if char_is_printable(c) => {
                            out.extend_from_slice(&bytes[at..at + width]);
                        }
                        // Non-printable code points are escaped the way
                        // CPython's `unicode_repr` does: \xNN, \uNNNN or
                        // \UNNNNNNNN depending on the code-point width.
                        c => {
                            const HEX: &[u8; 16] = b"0123456789abcdef";
                            let n = c as u32;
                            let (tag, digits) = if n <= 0xff {
                                (b'x', 2)
                            } else if n <= 0xffff {
                                (b'u', 4)
                            } else {
                                (b'U', 8)
                            };
                            out.push(b'\\');
                            out.push(tag);
                            for k in (0..digits).rev() {
                                out.push(HEX[((n >> (4 * k)) & 0xF) as usize]);
                            }
                        }
                    }
                    at += width;
                }
                out.push(quote);
                // SAFETY: the quotes and the escapes are ASCII, and every
                // other byte is a whole character of `s` copied in order.
                unsafe { String::from_utf8_unchecked(out) }
            }
            Object::WStr(cps) => {
                // Same algorithm as the `Str` arm, but over raw code points so
                // lone surrogates (which cannot be a Rust `char`) round-trip as
                // `\udXXX`. CPython's `unicode_repr` shows lone surrogates with
                // the same `\uXXXX` escape used for any non-printable BMP point.
                let has_single = cps.contains(&0x27);
                let has_double = cps.contains(&0x22);
                let quote: char = if has_single && !has_double { '"' } else { '\'' };
                let quote_cp = quote as u32;
                let mut out = String::with_capacity(cps.len() + 2);
                out.push(quote);
                for &n in cps.iter() {
                    match char::from_u32(n) {
                        Some('\\') => out.push_str("\\\\"),
                        Some('\n') => out.push_str("\\n"),
                        Some('\r') => out.push_str("\\r"),
                        Some('\t') => out.push_str("\\t"),
                        _ if n == quote_cp => {
                            out.push('\\');
                            out.push(quote);
                        }
                        Some(c) if char_is_printable(c) => out.push(c),
                        // Both lone surrogates (`from_u32` == None) and
                        // non-printable scalars escape by code-point width.
                        _ => {
                            if n <= 0xff {
                                out.push_str("\\x");
                                push_hex_byte(&mut out, n as u8);
                            } else if n <= 0xffff {
                                out.push_str(&format!("\\u{n:04x}"));
                            } else {
                                out.push_str(&format!("\\U{n:08x}"));
                            }
                        }
                    }
                }
                out.push(quote);
                out
            }
            Object::Tuple(items) => {
                let id = ThinArc::as_ptr(items).cast::<()>() as usize;
                if !repr_enter(id) {
                    return "(...)".to_owned();
                }
                let mut s = String::with_capacity(2 + 4 * items.len());
                s.push('(');
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    push_item_repr(&mut s, x);
                }
                if items.len() == 1 {
                    s.push(',');
                }
                s.push(')');
                repr_leave();
                s
            }
            Object::List(items) => {
                let id = Rc::as_ptr(items).cast::<()>() as usize;
                if !repr_enter(id) {
                    return "[...]".to_owned();
                }
                // Index with a fresh length check each step, cloning the
                // element and releasing the borrow *before* rendering it:
                // an element's `__repr__` may mutate this very list
                // (test_list.test_repr_mutate pops it), which CPython's
                // index-based `list_repr` tolerates — holding the borrow
                // across the call would instead panic the cell.
                let mut s = String::with_capacity(2 + 4 * items.borrow().len());
                s.push('[');
                let mut i = 0usize;
                loop {
                    let x = {
                        let borrowed = items.borrow();
                        if i >= borrowed.len() {
                            break;
                        }
                        borrowed[i].clone()
                    };
                    if i > 0 {
                        s.push_str(", ");
                    }
                    push_item_repr(&mut s, &x);
                    i += 1;
                }
                s.push(']');
                repr_leave();
                s
            }
            Object::Dict(d) => {
                let id = Rc::as_ptr(d).cast::<()>() as usize;
                if !repr_enter(id) {
                    return "{...}".to_owned();
                }
                // Snapshot the entries so a key/value `__repr__` that mutates
                // this dict can't panic the borrowed cell mid-render.
                let pairs: Vec<(Object, Object)> = {
                    let borrowed = d.borrow();
                    borrowed
                        .iter()
                        .map(|(k, v)| (k.0.clone(), v.clone()))
                        .collect()
                };
                let mut s = String::with_capacity(2 + 8 * pairs.len());
                s.push('{');
                for (i, (k, v)) in pairs.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    push_item_repr(&mut s, k);
                    s.push_str(": ");
                    push_item_repr(&mut s, v);
                }
                s.push('}');
                repr_leave();
                s
            }
            Object::Range(r) => {
                let (start, stop, step) = r.bounds();
                if step == BigInt::from(1) {
                    format!("range({start}, {stop})")
                } else {
                    format!("range({start}, {stop}, {step})")
                }
            }
            Object::Function(f) => {
                // CPython shows the *qualname* (with any user override
                // via `f.__qualname__ = …` taking priority).
                let qual = f
                    .slot("__qualname__")
                    .as_ref()
                    .map(Object::to_str)
                    .unwrap_or_else(|| f.code().qualname.to_string());
                format!("<function {} at 0x{:x}>", qual, Rc::as_ptr(f) as usize)
            }
            Object::Builtin(b) => {
                // A registered descriptor reprs per its CPython kind
                // (test_reprlib.test_descriptors): `dict.items` is
                // `<method 'items' of 'dict' objects>`, `int.__add__` a
                // slot wrapper, and so on. Untagged builtins (and
                // staticmethod-wrapped C functions, whose type stays
                // `builtin_function_or_method`) keep the plain form.
                match crate::descr_registry::lookup(self).and_then(|meta| meta.repr()) {
                    Some(text) => text,
                    None => format!(
                        "<built-in function {}>",
                        crate::builtin_display_name(b.name)
                    ),
                }
            }
            // CPython `method_repr`: `<bound method qualname of repr(self)>`.
            // The name is `func.__qualname__` then `func.__name__`, and
            // finally `?` when the wrapped callable carries neither — e.g.
            // a `types.MethodType` bound over an arbitrary callable object.
            Object::BoundMethod(bm) => {
                let qual = match &bm.function {
                    Object::Function(f) => f
                        .slot("__qualname__")
                        .as_ref()
                        .map(Object::to_str)
                        .unwrap_or_else(|| f.code().qualname.to_string()),
                    // A C function bound to its receiver is CPython's
                    // `builtin_function_or_method`, whose repr is
                    // `<built-in method split of str object at 0x…>`
                    // (test_reprlib.test_builtin_function).
                    Object::Builtin(b) => {
                        return format!(
                            "<built-in method {} of {} object at 0x{:x}>",
                            crate::builtin_display_name(b.name),
                            bm.receiver.type_name_owned(),
                            crate::builtins::object_identity(&bm.receiver)
                        )
                    }
                    Object::Instance(i) => {
                        let pick = |key: &str| -> Option<String> {
                            if let Some(Object::Str(s)) =
                                i.dict_cell().borrow().get(&crate::object::StrKey(key))
                            {
                                return Some(s.to_string());
                            }
                            match i.cls().lookup(key) {
                                Some(Object::Str(s)) => Some(s.to_string()),
                                _ => None,
                            }
                        };
                        pick("__qualname__")
                            .or_else(|| pick("__name__"))
                            .unwrap_or_else(|| "?".to_owned())
                    }
                    other => other.repr(),
                };
                format!("<bound method {} of {}>", qual, bm.receiver.repr())
            }
            // CPython `code_repr`: name, heap address, filename, and the
            // first line (test_dis normalizes the address but asserts the
            // file/line tail verbatim).
            Object::Code(c) => {
                let firstlineno = if c.name == "<module>" {
                    1
                } else {
                    c.linetable.iter().copied().find(|l| *l > 0).unwrap_or(1)
                };
                format!(
                    "<code object {} at 0x{:x}, file \"{}\", line {}>",
                    c.name,
                    Rc::as_ptr(c) as usize,
                    c.filename,
                    firstlineno
                )
            }
            Object::Iter(_) => "<iterator>".to_owned(),
            Object::Slice(s) => format!(
                "slice({}, {}, {})",
                s.start.repr(),
                s.stop.repr(),
                s.step.repr()
            ),
            // CPython `cell_repr`: address of the cell plus the type and
            // address of its referent (or "empty" for an unbound cell).
            Object::Cell(inner) => {
                let addr = crate::sync::Rc::as_ptr(inner) as usize;
                let v = inner.borrow();
                match &*v {
                    Object::Unbound => format!("<cell at 0x{addr:x}: empty>"),
                    other => format!(
                        "<cell at 0x{:x}: {} object at 0x{:x}>",
                        addr,
                        other.type_name_owned(),
                        crate::builtins::object_identity(other)
                    ),
                }
            }
            Object::Type(t) => {
                // A metaclass's own `__repr__` (`EnumType`'s `<enum 'E'>`),
                // as an instance's is run below.
                if !t.metaclass_is_type() {
                    if let (Some(method @ Object::BoundMethod(_)), Some(ptr)) = (
                        crate::metaclass_method(self, "__repr__"),
                        crate::vm_singletons::current_interpreter_ptr(),
                    ) {
                        if !crate::bound_is_native_builtin(&method, "__repr__") {
                            // SAFETY: published by an enclosing VM frame still
                            // live on this thread; the GIL keeps it exclusive.
                            let interp = unsafe { &mut *ptr };
                            let globals = interp.builtins_dict();
                            match interp.call_object_with_globals(&method, &[], &[], &globals) {
                                Ok(r) => return r.to_str(),
                                Err(e) => stash_repr_error(e),
                            }
                        }
                    }
                }
                format!("<class '{}'>", t.qualified_display_name())
            }
            Object::Module(m) => match &m.filename {
                // A module whose only identity is the `<frozen name>`
                // pseudo-filename reprs as CPython's FrozenImporter
                // modules do (`_module_repr_from_spec` with
                // origin='frozen' and no location): `<module 'x'
                // (frozen)>`, not `from '<frozen x>'`.
                Some(path) if *path == format!("<frozen {}>", m.name) => {
                    format!("<module '{}' (frozen)>", m.name)
                }
                Some(_) if m.made_by_hand() => format!("<module '{}'>", m.name),
                Some(path) => format!("<module '{}' from '{}'>", m.name, path),
                None => format!("<module '{}' (built-in)>", m.name),
            },
            // CPython's repr shows the qualified name (PEP 3155).
            Object::Generator(g) => format!(
                "<generator object {} at 0x{:x}>",
                g.qualname().to_str(),
                Rc::as_ptr(g) as usize
            ),
            Object::Coroutine(g) => format!(
                "<coroutine object {} at 0x{:x}>",
                g.qualname().to_str(),
                Rc::as_ptr(g) as usize
            ),
            Object::AsyncGenerator(g) => format!(
                "<async_generator object {} at 0x{:x}>",
                g.qualname().to_str(),
                Rc::as_ptr(g) as usize
            ),
            Object::AsyncGenAwait(a) => format!(
                "<{} object at 0x{:x}>",
                a.kind.type_name(),
                Rc::as_ptr(a) as usize
            ),
            Object::Bytes(b) => bytes_repr(b),
            Object::ByteArray(b) => {
                format!("bytearray({})", bytes_repr_inner(&b.borrow(), false))
            }
            Object::Set(s) => set_repr(
                &set_items(&s.borrow()),
                "set",
                Rc::as_ptr(s).cast::<()>() as usize,
            ),
            Object::FrozenSet(s) => set_repr(
                &set_items(s),
                "frozenset",
                Rc::as_ptr(s).cast::<()>() as usize,
            ),
            Object::File(file) => {
                // Faithful CPython `tp_repr` per io layer (`IoKind`):
                //   BytesIO/StringIO  -> `<_io.BytesIO object at 0x..>` (no name)
                //   FileIO            -> `<_io.FileIO name=.. mode='rb' closefd=True>`
                //   Buffered*         -> `<_io.BufferedReader name=..>`
                //   TextIOWrapper     -> `<_io.TextIOWrapper name=.. mode='r' encoding='..'>`
                // The name is formatted with `repr` (`%R`): an fd is an
                // unquoted int (`name=6`), a path a quoted str (`name='f'`).
                // Shared with the `Drop` unclosed-file `ResourceWarning`.
                file.repr_with_addr(Rc::as_ptr(file) as usize)
            }
            Object::Instance(inst) => {
                // A class whose `__repr__` is a Python function: called
                // directly through the live interpreter (as below, with the
                // same error handling).
                if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
                    // SAFETY: published by an enclosing VM frame still live on
                    // this thread; the GIL keeps it exclusive.
                    let interp = unsafe { &mut *ptr };
                    if let Some(r) = interp.instance_python_repr(self) {
                        return match r {
                            Ok(r) => r.to_str(),
                            Err(e) => {
                                stash_repr_error(e);
                                format!("<{} object>", inst.cls().name)
                            }
                        };
                    }
                }
                // The `Ellipsis` / `NotImplemented` singletons render as
                // fixed text — CPython's `ellipsis`/`NotImplementedType`
                // `tp_repr`. We supply it here, keyed on the registry type
                // identity, rather than via a `__repr__` dict entry that
                // would otherwise leak into `dir()` (test_descr test_dir
                // requires `dir(Ellipsis) == dir(object())`).
                {
                    let cls = inst.cls();
                    if cls.name == "ellipsis" || cls.name == "NotImplementedType" {
                        let bt = crate::builtin_types::builtin_types();
                        if Rc::ptr_eq(&cls, &bt.ellipsis_) {
                            return "Ellipsis".to_owned();
                        }
                        if Rc::ptr_eq(&cls, &bt.not_implemented_type_) {
                            return "NotImplemented".to_owned();
                        }
                    }
                }
                // A subclass of `set`/`frozenset` that doesn't override
                // `__repr__` renders with its *own* type name —
                // `set2({7})`, not `{7}` — exactly like CPython's
                // `set_repr` (`Py_TYPE(so) != &PySet_Type`). The native
                // payload carries the elements; the class name comes from
                // the instance's type.
                if let Some(native_set @ (Object::Set(_) | Object::FrozenSet(_))) =
                    inst.native.get()
                {
                    let repr_key = DictKey(Object::from_static("__repr__"));
                    let bt = crate::builtin_types::builtin_types();
                    // CPython's `set_repr` keys off `Py_TYPE(so) != &PySet_Type`,
                    // so a bare subclass renders as `set2({7})`. A *user* override
                    // anywhere below the builtin `set`/`frozenset` (object's
                    // inherited slot doesn't count) takes precedence and is run
                    // through the normal re-dispatch path below.
                    let has_user_repr = inst.cls().mro.borrow().iter().any(|t| {
                        !Rc::ptr_eq(t, &bt.set_)
                            && !Rc::ptr_eq(t, &bt.frozenset_)
                            && !Rc::ptr_eq(t, &bt.object_)
                            && t.dict.borrow().contains_key(&repr_key)
                    });
                    if !has_user_repr {
                        let name = inst.cls().name.clone();
                        let short = name.rsplit('.').next().unwrap_or(&name);
                        return match native_set {
                            Object::Set(s) => set_repr(
                                &set_items(&s.borrow()),
                                short,
                                Rc::as_ptr(s).cast::<()>() as usize,
                            ),
                            Object::FrozenSet(s) => {
                                set_repr(&set_items(s), short, Rc::as_ptr(s).cast::<()>() as usize)
                            }
                            _ => unreachable!(),
                        };
                    }
                }
                // Defer to __repr__ on the class when present. This path
                // is reached from *native* rendering (container reprs,
                // error messages, the Debug impl), so the user `__repr__`
                // must be run by re-entering the live interpreter — the
                // same reentry the dunder coercions use. Without it,
                // `repr([Color.RED])` would render the elements as
                // `<Color object>` instead of `<Color.RED: 1>`.
                let key = DictKey(Object::from_static("__repr__"));
                let has_user_repr = inst.cls().mro.borrow().iter().any(|t| {
                    t.dict.borrow().get(&key).is_some_and(|v| {
                        // Introspection-only mirrors in builtin dicts (the
                        // docs surface pass puts `object.__repr__` in
                        // `vars(object)`, RFC 0056 WS4) are not user reprs —
                        // the default `<module.qualname object at 0x…>`
                        // rendering below must keep winning.
                        !(t.flags.is_builtin && crate::descr_registry::is_surface_only(v))
                    })
                });
                if has_user_repr {
                    if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
                        // SAFETY: published by an enclosing VM frame still
                        // live on this thread; the GIL keeps it exclusive.
                        let interp = unsafe { &mut *ptr };
                        if let Some(method) = crate::instance_method(self, "__repr__") {
                            let globals = interp.builtins_dict();
                            match interp.call_object_with_globals(&method, &[], &[], &globals) {
                                Ok(r) => return r.to_str(),
                                // Park the error for the fallible boundary
                                // (`repr(d)` on a dict whose element's
                                // `__repr__` raises must surface the
                                // exception, not render a placeholder).
                                Err(e) => stash_repr_error(e),
                            }
                        }
                    }
                    format!("<{} object>", inst.cls().name)
                } else if let Some(
                    payload @ (Object::List(_)
                    | Object::Dict(_)
                    | Object::Tuple(_)
                    | Object::Str(_)
                    | Object::WStr(_)
                    | Object::Int(_)
                    | Object::Long(_)
                    | Object::Float(_)
                    | Object::Complex(_)
                    | Object::Bytes(_)),
                ) = inst.native.get()
                {
                    // A subclass of a value or container built-in that
                    // doesn't override `__repr__` renders as its base does
                    // (CPython's `list_repr`, `dict_repr`, … ignore the
                    // exact type): `[9]` inside `(None, L([9]))`, not the
                    // identity repr. (`set` subclasses are handled above.)
                    payload.repr()
                } else {
                    // CPython's `object.__repr__`: `<module.qualname object
                    // at 0x…>` (module omitted for builtins).
                    format!(
                        "<{} object at 0x{:x}>",
                        inst.cls().qualified_display_name(),
                        Rc::as_ptr(inst) as usize
                    )
                }
            }
            Object::Property(p) => match crate::descr_registry::lookup(self) {
                // (A getter or a field of C's.)
                Some(meta) => meta.repr(),
                None => None,
            }
            .unwrap_or_else(|| format!("<property object at 0x{:x}>", Rc::as_ptr(p) as usize)),
            // CPython 3.10+: `<staticmethod(<function f at 0x..>)>` — the
            // wrapped callable's repr is embedded so the address matches
            // `'{!r}'.format(func)`.
            Object::StaticMethod(inner) => format!("<staticmethod({})>", inner.func().repr()),
            Object::ClassMethod(inner) => format!("<classmethod({})>", inner.func().repr()),
            Object::SlotDescriptor(sd) => {
                let kind = if sd.is_getset() {
                    "attribute"
                } else {
                    "member"
                };
                format!("<{kind} '{}' of '{}' objects>", sd.name, sd.class_name)
            }
            // CPython `frame_repr`: address, file, current line, code name.
            Object::Frame(fr) => format!(
                "<frame at 0x{:x}, file {}, line {}, code {}>",
                Rc::as_ptr(fr) as usize,
                Object::from_str(&*fr.code.filename).repr(),
                fr.current_lineno(),
                fr.code.name
            ),
            Object::Traceback(tb) => {
                format!("<traceback object at 0x{:x}>", Rc::as_ptr(tb) as usize)
            }
            Object::MemoryView(mv) => {
                // A released view reprs distinctly (CPython `memory_repr`);
                // str()/repr() must keep working after release.
                let state = if mv.released.get() {
                    "released memory"
                } else {
                    "memory"
                };
                format!("<{state} at 0x{:x}>", Rc::as_ptr(mv) as usize)
            }
            Object::MappingProxy(d) => {
                let body = Object::Dict(d.clone()).repr();
                format!("mappingproxy({body})")
            }
            // Static fallback; the VM's `repr_of` delegates to the wrapped
            // mapping's own `__repr__` first.
            Object::MappingProxyObj(inner) => {
                format!("mappingproxy({})", inner.repr())
            }
            Object::DictView(v) => {
                // CPython `dictview_repr` guards with `Py_ReprEnter`: a view
                // over a dict that contains the view renders `...` instead of
                // recursing (test_dictviews `test_recursive_repr`).
                let id = Rc::as_ptr(v).cast::<()>() as usize;
                if !repr_enter(id) {
                    return "...".to_owned();
                }
                let d = v.dict.borrow();
                let body: Vec<String> = match v.kind {
                    DictViewKind::Keys => d.keys().map(|k| k.0.repr()).collect(),
                    DictViewKind::Values => d.values().map(|v| v.repr()).collect(),
                    DictViewKind::Items => d
                        .iter()
                        .map(|(k, v)| format!("({}, {})", k.0.repr(), v.repr()))
                        .collect(),
                };
                repr_leave();
                format!("{}([{}])", v.kind.type_name(), body.join(", "))
            }
            Object::LazyIter(l) => {
                let name = l.type_name();
                let module = if l.is_builtin_kind() {
                    ""
                } else {
                    "itertools."
                };
                format!("<{module}{name} object at {:#x}>", Rc::as_ptr(l) as usize)
            }
            Object::Capsule(c) => match &c.name {
                Some(n) => format!("<capsule object \"{n}\" at 0x{:x}>", c.handle),
                None => format!("<capsule object NULL at 0x{:x}>", c.handle),
            },
            // Infallible fallback; the VM's `repr_of` routes a foreign
            // proxy through the extension's `tp_repr` (numpy array repr).
            Object::Foreign(s) => crate::foreign::repr(s)
                .unwrap_or_else(|_| format!("<{} object at 0x{:x}>", s.type_name, s.ptr)),
            Object::SimpleNamespace(d) => {
                let dict = d.borrow();
                // PEP 585/604 runtime forms repr as type expressions
                // (CPython: `repr(list[int])` is "list[int]", `repr(int |
                // str)` is "int | str"), not as namespace literals.
                let is_ellipsis = |o: &Object| {
                    matches!(o, Object::Instance(inst)
                        if Rc::ptr_eq(&inst.cls(), &crate::builtin_types::builtin_types().ellipsis_))
                };
                fn type_param_repr(o: &Object) -> String {
                    let is_ellipsis = |o: &Object| {
                        matches!(o, Object::Instance(inst)
                            if Rc::ptr_eq(&inst.cls(), &crate::builtin_types::builtin_types().ellipsis_))
                    };
                    match o {
                        Object::Type(t) => t.qualified_display_name(),
                        Object::None => "None".to_owned(),
                        // CPython `ga_repr` renders an Ellipsis argument as
                        // the literal `...` (`repr(tuple[int, ...])`).
                        _ if is_ellipsis(o) => "...".to_owned(),
                        // A list argument (a ParamSpec parameter list,
                        // `Alias[int, [float, object]]`) reprs each element
                        // with the same type-expression rule (CPython
                        // `ga_repr`'s PyList special case). Indexed access
                        // without holding the borrow: an element's user
                        // `__repr__` may mutate the list, which CPython
                        // surfaces as IndexError (gh-143823,
                        // test_genericalias.test_evil_repr3).
                        Object::List(items) => {
                            let len = items.borrow().len();
                            let mut parts: Vec<String> = Vec::with_capacity(len);
                            for idx in 0..len {
                                let item = items.borrow().get(idx).cloned();
                                match item {
                                    Some(it) => parts.push(type_param_repr(&it)),
                                    None => {
                                        stash_repr_error(crate::error::index_error(
                                            "list index out of range".to_owned(),
                                        ));
                                        break;
                                    }
                                }
                            }
                            format!("[{}]", parts.join(", "))
                        }
                        // CPython `_Py_typing_type_repr`: anything with a
                        // `__qualname__` and a `__module__` renders as
                        // `module.qualname` (bare `qualname` for builtins),
                        // so `repr(Union[fun, int])` is
                        // `"__main__.fun | int"` (test_typing
                        // test_function_repr_union), and `list[len]` is
                        // `"list[len]"`.
                        Object::Function(f) => {
                            let qual = f
                                .slot("__qualname__")
                                .as_ref()
                                .map(Object::to_str)
                                .unwrap_or_else(|| f.code().qualname.to_string());
                            let module = f
                                .slot("__module__")
                                .or_else(|| {
                                    f.globals
                                        .borrow()
                                        .get(&DictKey(Object::from_static("__name__")))
                                        .cloned()
                                })
                                .unwrap_or(Object::None);
                            match module {
                                Object::None => o.repr(),
                                m => {
                                    let m = m.to_str();
                                    if m == "builtins" {
                                        qual
                                    } else {
                                        format!("{m}.{qual}")
                                    }
                                }
                            }
                        }
                        Object::Builtin(b) => {
                            let qual = crate::builtin_display_name(b.name);
                            match crate::descr_registry::module_of(o) {
                                Some(m) if m != "builtins" => format!("{m}.{qual}"),
                                _ => qual.to_owned(),
                            }
                        }
                        other => other.repr(),
                    }
                }
                let args = dict.get(&DictKey(Object::from_static("__args__"))).cloned();
                if dict
                    .get(&DictKey(Object::from_static("__is_pep604_union__")))
                    .is_some()
                {
                    if let Some(Object::Tuple(items)) = &args {
                        // CPython's `union_repr` prints `NoneType` as
                        // `None` (`repr(int | None)` == "int | None");
                        // `GenericAlias` repr does not.
                        let parts: Vec<String> = items
                            .iter()
                            .map(|o| match o {
                                Object::Type(t) if t.name == "NoneType" => "None".to_owned(),
                                other => type_param_repr(other),
                            })
                            .collect();
                        return parts.join(" | ");
                    }
                }
                if let (Some(origin), Some(Object::Tuple(items))) =
                    (dict.get(&DictKey(Object::from_static("__origin__"))), &args)
                {
                    // The PEP 646 starred form (`__unpacked__ = True`, what
                    // `iter(tuple[str])` yields) reprs with a `*` prefix
                    // (CPython `ga_repr`: `*tuple[str]`).
                    let star = if matches!(
                        dict.get(&DictKey(Object::from_static("__unpacked__"))),
                        Some(Object::Bool(true))
                    ) {
                        "*"
                    } else {
                        ""
                    };
                    // `collections.abc.Callable[...]` stores its args
                    // *flattened* `(arg1, .., argN, ret)`; the repr restores
                    // the CPython `_CallableGenericAlias` bracket form
                    // `Callable[[arg1, .., argN], ret]` unless the parameter
                    // slot is `...`/a ParamSpec (which reprs bare).
                    let is_param_expr = |o: &Object| {
                        is_ellipsis(o)
                            || matches!(o, Object::Instance(inst)
                            if inst.cls().mro.borrow().iter().any(|t| matches!(
                                t.name.as_str(),
                                "ParamSpec" | "_ConcatenateGenericAlias"
                            )))
                    };
                    if matches!(origin, Object::Type(t) if t.name == "Callable")
                        && !items.is_empty()
                        && !(items.len() == 2 && is_param_expr(&items[0]))
                    {
                        let (ret, params) = items.split_last().expect("non-empty args");
                        let parts: Vec<String> = params.iter().map(type_param_repr).collect();
                        return format!(
                            "{}{}[[{}], {}]",
                            star,
                            type_param_repr(origin),
                            parts.join(", "),
                            type_param_repr(ret)
                        );
                    }
                    // CPython `ga_repr` writes a literal `()` for an
                    // empty args tuple (`repr(list[()])` == "list[()]").
                    if items.is_empty() {
                        return format!("{}{}[()]", star, type_param_repr(origin));
                    }
                    let parts: Vec<String> = items.iter().map(type_param_repr).collect();
                    return format!("{}{}[{}]", star, type_param_repr(origin), parts.join(", "));
                }
                // CPython's `namespace_repr` is `Py_ReprEnter`-guarded:
                // a self-referencing namespace renders as `namespace(...)`
                // (test_types.test_recursive_repr).
                thread_local! {
                    static IN_REPR: RefCell<std::collections::HashSet<usize>> =
                        RefCell::new(std::collections::HashSet::new());
                }
                let key = Rc::as_ptr(d) as usize;
                if !IN_REPR.with(|s| s.borrow_mut().insert(key)) {
                    return "namespace(...)".to_owned();
                }
                let parts: Vec<String> = dict
                    .iter()
                    .map(|(k, v)| format!("{}={}", k.0.to_str(), v.repr()))
                    .collect();
                IN_REPR.with(|s| {
                    s.borrow_mut().remove(&key);
                });
                format!("namespace({})", parts.join(", "))
            }
        }
    }

    /// Python `str()` — like [`repr`] but strings render without
    /// surrounding quotes.
    pub fn to_str(&self) -> String {
        match self {
            Object::Str(s) => s.to_string(),
            // A `String` cannot hold lone surrogates, so this lossy view maps
            // them to U+FFFD. Fidelity-critical consumers (encoders,
            // `os.fsencode`, `repr`) take [`Object::str_codepoints`] instead;
            // `to_str` is for display/diagnostic text where loss is acceptable.
            Object::WStr(cps) => cps
                .iter()
                .map(|&c| char::from_u32(c).unwrap_or('\u{FFFD}'))
                .collect(),
            _ => self.repr(),
        }
    }

    /// Length, where defined. Returns `Err(TypeError)` otherwise.
    pub fn len(&self) -> Result<usize, RuntimeError> {
        match self {
            Object::Str(s) => Ok(str_char_len(s)),
            // Length in code points: a lone surrogate counts as one, matching
            // CPython where `len(chr(0xD800)) == 1`.
            Object::WStr(cps) => Ok(cps.len()),
            Object::Tuple(items) => Ok(items.len()),
            Object::List(items) => Ok(items.borrow().len()),
            Object::Dict(d) => Ok(d.borrow().len()),
            Object::Range(r) => {
                if r.big.is_some() {
                    use num_traits::ToPrimitive;
                    let len = range_len_bigint(r);
                    return match len.to_i64() {
                        Some(n) if n >= 0 => Ok(n as usize),
                        _ => Err(crate::error::overflow_error(
                            "Python int too large to convert to C ssize_t",
                        )),
                    };
                }
                let span = if r.step > 0 {
                    (r.stop - r.start).max(0)
                } else if r.step < 0 {
                    (r.start - r.stop).max(0)
                } else {
                    return Err(value_error("range step cannot be zero"));
                };
                let step = r.step.unsigned_abs() as i128;
                let len = ((span + step - 1) / step).max(0);
                // CPython's `range_length` computes a `Py_ssize_t`; a range
                // longer than that (`range(-maxsize, maxsize)`) raises
                // OverflowError from `len()` (test_range.test_large_range).
                if len > i128::from(i64::MAX) {
                    return Err(crate::error::overflow_error(
                        "Python int too large to convert to C ssize_t",
                    ));
                }
                Ok(len as usize)
            }
            Object::Bytes(b) => Ok(b.len()),
            Object::ByteArray(b) => Ok(b.borrow().len()),
            Object::Set(s) => Ok(s.borrow().len()),
            Object::FrozenSet(s) => Ok(s.len()),
            // `len(mv)` is the first-dimension element count, not the byte
            // size — they differ once `cast` sets `itemsize > 1` or adds
            // dimensions (`len(memoryview(b'1234').cast('I')) == 1`).
            Object::MemoryView(mv) => {
                // A released view refuses (CPython `memory_length`,
                // test_memoryview._check_released).
                if mv.released.get() {
                    return Err(value_error(
                        "operation forbidden on released memoryview object",
                    ));
                }
                if mv.zero_dim.get() {
                    return Err(crate::error::type_error(
                        "0-dim memory has no length".to_owned(),
                    ));
                }
                Ok(mv.shape_dims().first().copied().unwrap_or(0))
            }
            Object::MappingProxy(d) => Ok(d.borrow().len()),
            // Static fallback; the VM's `len()` delegates to the wrapped
            // mapping's own `__len__` first.
            Object::MappingProxyObj(inner) => inner.len(),
            Object::DictView(v) => Ok(v.dict.borrow().len()),
            // A subclass of a built-in container (`class C(list)`, …)
            // measures the length of the native payload it wraps.
            Object::Instance(inst) => match inst.native.get() {
                Some(native) => native.len(),
                None => {
                    if crate::hot_gates::env_flags::len_dbg() {
                        eprintln!(
                            "[LEN_DBG] Instance cls={} c_body={:#x} native=None",
                            inst.cls().name,
                            inst.c_body.get()
                        );
                    }
                    Err(type_error(format!(
                        "object of type '{}' has no len()",
                        self.type_name_owned()
                    )))
                }
            },
            // A foreign extension object (an ndarray slice handed to the
            // *builtin* `len` by Cython's `roll_apply`) carries its length
            // in its C `sq_length`/`mp_length` slot — consult the bridge,
            // exactly as CPython's `PyObject_Size` slot dispatch would.
            // The bridge propagates the C-side error (including its
            // faithful "object of type '…' has no len()" TypeError).
            Object::Foreign(s) => Ok(crate::foreign::length(s)?.max(0) as usize),
            _ => Err(type_error(format!(
                "object of type '{}' has no len()",
                self.type_name_owned()
            ))),
        }
    }
}

fn sets_equal(a: &SetData, b: &SetData) -> bool {
    a.len() == b.len() && a.iter().all(|k| b.contains(k))
}

/// CPython `code_richcompare`: two code objects are equal when their
/// semantic surface matches — name, arities, flags-ish shape, bytecode,
/// constants (recursively, code constants use this same comparison),
/// and the name tables. Deliberately *excludes* line/column tables,
/// filename, and the interior-mutable inline-cache table (CPython
/// ignores `co_linetable` too, and warmed caches must not make an
/// executed code object unequal to a fresh compile of the same source).
/// `co_firstlineno` as the attribute surface reports it (first tracked
/// line; module bodies always report 1).
fn code_firstlineno(c: &CodeObject) -> u32 {
    if c.name == "<module>" {
        1
    } else {
        c.linetable.iter().copied().find(|l| *l > 0).unwrap_or(1)
    }
}

/// The location table as `co_linetable` reports it: a pinned raw
/// override wins, otherwise the encoded wire form.
fn code_effective_linetable(c: &CodeObject) -> Vec<u8> {
    if let Some(b) = c.wire.as_ref().and_then(|w| w.co_linetable.as_ref()) {
        return b.clone();
    }
    c.to_cpython().co_linetable.clone()
}

/// The bytecode as `co_code` reports it: a pinned raw override wins,
/// otherwise the encoded wire form.
fn code_effective_code(c: &CodeObject) -> Vec<u8> {
    if let Some(b) = c.wire.as_ref().and_then(|w| w.co_code.as_ref()) {
        return b.clone();
    }
    c.to_cpython().co_code.clone()
}

/// The exception table as `co_exceptiontable` reports it.
fn code_effective_exceptiontable(c: &CodeObject) -> Vec<u8> {
    if let Some(b) = c.wire.as_ref().and_then(|w| w.co_exceptiontable.as_ref()) {
        return b.clone();
    }
    c.to_cpython().co_exceptiontable.clone()
}

/// Value hash for code objects, consistent with `code_value_eq` (equal
/// codes must land in the same set/dict bucket — CPython `code_hash`;
/// test_marshal round-trips sets of code objects).
pub(crate) fn code_value_hash(c: &CodeObject) -> i64 {
    let mut lanes: Vec<i64> = vec![
        py_str_hash(&c.name),
        py_str_hash(&c.qualname),
        i64::from(c.arg_count),
        i64::from(c.posonly_count),
        i64::from(c.kwonly_count),
        i64::from(c.has_varargs)
            | (i64::from(c.has_varkeywords) << 1)
            | (i64::from(c.is_generator) << 2),
        py_hash_bytes_slice(&code_effective_code(c)),
        i64::from(code_firstlineno(c)),
        py_hash_bytes_slice(&code_effective_linetable(c)),
        py_hash_bytes_slice(&code_effective_exceptiontable(c)),
    ];
    for group in [&c.names, &c.varnames, &c.freevars, &c.cellvars] {
        for n in group.iter() {
            lanes.push(py_str_hash(n));
        }
    }
    for k in c.constants.iter() {
        // Consts hash through their runtime objects so numeric aliasing
        // (0.0 vs -0.0) and nested code objects stay consistent with
        // `const_eq`.
        let o = crate::constant_to_object_public(k.clone());
        lanes.push(py_hash_value(&o).unwrap_or_else(|| identity_hash(&o)));
    }
    let v = combine_tuple_hash(&lanes);
    if v == -1 {
        -2
    } else {
        v
    }
}

fn code_value_eq(a: &CodeObject, b: &CodeObject) -> bool {
    use weavepy_compiler::Constant;
    fn const_eq(x: &Constant, y: &Constant) -> bool {
        match (x, y) {
            (Constant::Code(cx), Constant::Code(cy)) => code_value_eq(cx, cy),
            _ => x == y,
        }
    }
    a.name == b.name
        && a.qualname == b.qualname
        && a.arg_count == b.arg_count
        && a.posonly_count == b.posonly_count
        && a.kwonly_count == b.kwonly_count
        && a.has_varargs == b.has_varargs
        && a.has_varkeywords == b.has_varkeywords
        && a.is_generator == b.is_generator
        // Bytecode is compared through the encoded CPython wire form, not
        // the internal instruction vectors: the compiler and the marshal
        // decoder can pick different (equivalent) internal encodings for
        // the same program, and CPython's code_richcompare works on the
        // normalized wire stream anyway.
        && code_effective_code(a) == code_effective_code(b)
        && a.names == b.names
        && a.varnames == b.varnames
        && a.freevars == b.freevars
        && a.cellvars == b.cellvars
        // CPython's code_richcompare covers location and exception info
        // too: replacing co_linetable/co_exceptiontable produces an
        // *unequal* code object, and two otherwise-identical lambdas on
        // different source lines differ (test_code.test_code_equality /
        // test_code_hash_uses_firstlineno). Compared through the *encoded*
        // wire tables (plus co_firstlineno, which the relative line deltas
        // don't capture) so a marshal round-trip — whose per-instruction
        // vectors are representationally different but semantically
        // identical — still compares equal (test_marshal.testModule).
        && code_firstlineno(a) == code_firstlineno(b)
        && code_effective_linetable(a) == code_effective_linetable(b)
        && code_effective_exceptiontable(a) == code_effective_exceptiontable(b)
        && a.wire == b.wire
        && a.constants.len() == b.constants.len()
        && a.constants
            .iter()
            .zip(b.constants.iter())
            .all(|(x, y)| const_eq(x, y))
}

/// Substring test over code-point sequences (the WTF-8 analogue of
/// `str::contains`). The empty needle matches anywhere (`"" in s` is `True`).
pub(crate) fn codepoint_subslice_contains(haystack: &[u32], needle: &[u32]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Compare a BigInt against a float.  Mirrors CPython: `inf` always
/// compares greater than any int, `-inf` always less, NaN is
/// uncomparable.
pub(crate) fn bigint_cmp_f64(a: &BigInt, b: f64) -> Result<Ordering, RuntimeError> {
    if b.is_nan() {
        // Unordered (`<` is False both ways); see `Object::cmp`'s float arm.
        return Ok(Ordering::Equal);
    }
    if b == f64::INFINITY {
        return Ok(Ordering::Less);
    }
    if b == f64::NEG_INFINITY {
        return Ok(Ordering::Greater);
    }
    // Compare integer parts first by comparing the BigInt to floor(b)
    // converted to BigInt; tie-break on fractional part.
    let trunc = b.trunc();
    let bi_trunc = bigint_from_f64_trunc(trunc);
    match a.cmp(&bi_trunc) {
        Ordering::Equal => {
            let frac = b - trunc;
            if frac == 0.0 {
                Ok(Ordering::Equal)
            } else if frac > 0.0 {
                Ok(Ordering::Less)
            } else {
                Ok(Ordering::Greater)
            }
        }
        other => Ok(other),
    }
}

pub(crate) fn bigint_eq_f64(a: &BigInt, b: f64) -> bool {
    if !b.is_finite() {
        return false;
    }
    if b.fract() != 0.0 {
        return false;
    }
    let bi = bigint_from_f64_trunc(b);
    *a == bi
}

/// Smallest power of two that is *not* exactly representable beyond the
/// f64 integer-precision boundary; `2f64.powi(63)` as a literal so the
/// i64-range checks below stay branch-cheap.
const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;

/// Exact `i64 == f64`. A plain `a as f64 == b` loses precision for
/// `|a| > 2**53`, making e.g. `float(2**53 + 1) == 2**53 + 1` wrongly
/// `True`. CPython compares an int and a float *exactly*; this mirrors
/// that without allocating a `BigInt` for the common in-range case.
pub(crate) fn i64_eq_f64(a: i64, b: f64) -> bool {
    if !b.is_finite() || b.fract() != 0.0 {
        return false;
    }
    // `b` is integral; it can equal an `i64` only inside `[-2**63, 2**63)`.
    (-TWO_POW_63..TWO_POW_63).contains(&b) && (b as i64) == a
}

/// Exact `i64` vs `f64` ordering (see [`i64_eq_f64`]).
pub(crate) fn i64_cmp_f64(a: i64, b: f64) -> Result<Ordering, RuntimeError> {
    if b.is_nan() {
        // Unordered (`<` is False both ways); see `Object::cmp`'s float arm.
        return Ok(Ordering::Equal);
    }
    if b == f64::INFINITY {
        return Ok(Ordering::Less);
    }
    if b == f64::NEG_INFINITY {
        return Ok(Ordering::Greater);
    }
    let trunc = b.trunc();
    if (-TWO_POW_63..TWO_POW_63).contains(&trunc) {
        let ti = trunc as i64;
        match a.cmp(&ti) {
            Ordering::Equal => {
                let frac = b - trunc;
                if frac == 0.0 {
                    Ok(Ordering::Equal)
                } else if frac > 0.0 {
                    Ok(Ordering::Less)
                } else {
                    Ok(Ordering::Greater)
                }
            }
            other => Ok(other),
        }
    } else if trunc > 0.0 {
        // |b| ≥ 2**63 is larger in magnitude than any i64.
        Ok(Ordering::Less)
    } else {
        Ok(Ordering::Greater)
    }
}

// ---------------------------------------------------------------------------
// NaN identity tags
// ---------------------------------------------------------------------------
//
// CPython heap-allocates every `float`, so two separately created NaNs are
// distinct *objects*: `float('nan') is float('nan')` is False, `hash(nan)`
// is pointer-derived per object (3.10+, gh-43475), and a `set`/`dict` keeps
// separately created NaNs apart (the `a is b or a == b` key rule finds only
// the *same* NaN). WeavePy's `Object::Float` is an unboxed `f64`, where all
// canonical NaNs are bit-identical — collapsing that distinction (pandas'
// `IntervalIndex._intersection_non_unique` deliberately exploits it to keep
// one NaN row; CPython's own float tests pin `hash(nan)` to the object).
//
// Identity is restored by *tagging*: every seam where CPython would allocate
// a fresh float object for a NaN (literal parse, `PyFloat_FromDouble`,
// arithmetic producing NaN) stamps a unique counter into the mantissa.
// Bit 51 (quiet) stays set, bit 50 marks "WeavePy tag", bits 29..50 carry
// the counter, bits 0..29 hold a fixed magic (see `NAN_TAG_MAGIC`), and
// the sign bit is preserved. `is_same` (bit
// comparison) then separates distinct NaNs exactly like CPython pointer
// identity, and `py_hash_double` hashes the bits — stable per object,
// different across objects.
//
// The tag must never leak where CPython would expose *canonical* NaN bits:
// `struct.pack`, `PyFloat_AsDouble` (numpy ingests array elements through
// it; `pandas.util.hash_pandas_object` hashes the raw buffer), pickle /
// marshal payloads, and mirror float bodies (`ob_fval` is read by the
// `PyFloat_AS_DOUBLE` macro). Those seams call [`untag_nan`], which strips
// only marker-and-magic-bearing tags and leaves genuine payloads — e.g.
// from `struct.unpack` of exotic bytes — untouched, so byte-level
// round-trips stay faithful.

/// Marker bit distinguishing WeavePy identity tags from genuine NaN
/// payloads that entered through byte-level APIs.
const NAN_TAG_MARKER: u64 = 1 << 50;
/// The tag's low field is a fixed magic, not counter bits. A NaN widened
/// from a 2- or 4-byte encoding (`PyFloat_Unpack2/4`, `struct.unpack('e'
/// / 'f')`) carries its payload in the top of the mantissa and has bits
/// 0..29 clear, so requiring this nonzero magic there means no such
/// payload can ever be mistaken for a tag and canonicalized on the way
/// back out (test_capi.test_float's random-payload round trips at every
/// size). An 8-byte payload collides only with probability 2^-29.
const NAN_TAG_MAGIC_MASK: u64 = (1 << 29) - 1;
const NAN_TAG_MAGIC: u64 = 0x0A5C_3D71;
/// The identity counter lives in bits 29..50.
const NAN_TAG_COUNTER_SHIFT: u32 = 29;
const NAN_TAG_COUNTER_MASK: u64 = (1 << (50 - NAN_TAG_COUNTER_SHIFT)) - 1;

/// Whether `v` carries a WeavePy identity tag (as opposed to a genuine
/// payload that entered through a byte-level API).
#[inline]
fn is_tagged_nan(v: f64) -> bool {
    let bits = v.to_bits();
    v.is_nan() && bits & NAN_TAG_MARKER != 0 && bits & NAN_TAG_MAGIC_MASK == NAN_TAG_MAGIC
}

/// Stamp a fresh identity tag into a NaN, preserving its sign. Non-NaN
/// values pass through unchanged. Each call yields a distinct bit pattern,
/// mirroring CPython allocating a distinct object.
#[inline]
pub fn tag_nan(v: f64) -> f64 {
    if !v.is_nan() {
        return v;
    }
    fresh_nan_bits(v)
}

#[cold]
fn fresh_nan_bits(v: f64) -> f64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_NAN_TAG: AtomicU64 = AtomicU64::new(1);
    let counter = NEXT_NAN_TAG.fetch_add(1, Ordering::Relaxed) & NAN_TAG_COUNTER_MASK;
    let sign = v.to_bits() & (1u64 << 63);
    // Exponent all-ones + quiet bit keeps it a quiet NaN on every platform.
    f64::from_bits(
        sign | 0x7ff8_0000_0000_0000
            | NAN_TAG_MARKER
            | (counter << NAN_TAG_COUNTER_SHIFT)
            | NAN_TAG_MAGIC,
    )
}

/// Construct an `Object::Float`, giving a NaN result a fresh identity —
/// used at every seam where CPython would allocate a new float object.
#[inline]
pub fn fresh_float(v: f64) -> Object {
    // Built as two whole words: the enum's constructor writes the tag as
    // a byte, and the 16-byte move that reads the value back stalls on
    // store forwarding. `repr(u8)`: `Float` is variant 4, its payload in
    // the second word.
    const FLOAT_TAG: u64 = 4;
    // SAFETY: two initialized words in exactly `Object::Float`'s layout.
    unsafe { std::mem::transmute::<[u64; 2], Object>([FLOAT_TAG, tag_nan(v).to_bits()]) }
}

/// Strip a WeavePy identity tag, restoring the canonical quiet NaN (sign
/// preserved) CPython would expose. Genuine payloads (marker bit clear) and
/// non-NaN values pass through unchanged.
#[inline]
pub fn untag_nan(v: f64) -> f64 {
    if is_tagged_nan(v) {
        let sign = v.to_bits() & (1u64 << 63);
        return f64::from_bits(sign | 0x7ff8_0000_0000_0000);
    }
    v
}

/// Re-tag a NaN read back from a byte-level API (`struct.unpack`, pickle,
/// marshal). A *canonical* payload gets a fresh identity — CPython builds a
/// new object whose canonical bits round-trip anyway — while an exotic
/// payload is preserved verbatim so `pack(unpack(bytes)) == bytes` holds
/// bit-for-bit (identity fidelity yields to byte fidelity there).
#[inline]
pub fn tag_unpacked_nan(v: f64) -> f64 {
    if v.is_nan() && v.to_bits() & !(1u64 << 63) == 0x7ff8_0000_0000_0000 {
        return fresh_nan_bits(v);
    }
    v
}

/// Width of the Python numeric hash reduction: `_PyHASH_BITS` (61 on
/// 64-bit, so the modulus is the Mersenne prime `2**61 - 1`).
const PY_HASH_BITS: u32 = 61;
/// `sys.hash_info.inf` — the hash of `±inf` (CPython `_PyHASH_INF`).
pub(crate) const PY_HASH_INF: i64 = 314_159;
/// `sys.hash_info.imag` — the multiplier for a complex's imaginary part.
const PY_HASH_IMAG: u64 = 1_000_003;

/// CPython `_Py_HashDouble`: the canonical hash of a finite double via
/// reduction modulo `2**61 - 1`, so an integer-valued float hashes equal
/// to the corresponding `int` and a `Fraction`/`Decimal` of equal value.
pub(crate) fn py_hash_double(v: f64) -> i64 {
    const MOD: u64 = (1u64 << PY_HASH_BITS) - 1;
    if !v.is_finite() {
        if v.is_infinite() {
            return if v > 0.0 { PY_HASH_INF } else { -PY_HASH_INF };
        }
        // NaN. CPython 3.10+ (gh-43475) derives the hash from the object's
        // *identity* so distinct NaNs land in different buckets. WeavePy's
        // identity for a NaN float is its (tagged) bit pattern — see
        // [`tag_nan`] — so hash the bits: stable for the same object, unique
        // per creation, exactly the property `object.__hash__` gives CPython.
        let v = (v.to_bits().rotate_right(4) as i64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64 as i64);
        return if v == -1 { -2 } else { v };
    }
    // The value is `mant * 2**e` with a 53-bit integer `mant`, already
    // below the modulus; a power of two times it is a rotation of the
    // 61-bit field (`2**61` is 1 there). (The C loop takes the mantissa 28
    // bits at a time to the same number.)
    let bits = v.to_bits();
    let raw = (bits >> 52) & 0x7ff;
    let frac = bits & ((1 << 52) - 1);
    let (mant, e) = if raw == 0 {
        (frac, -1074)
    } else {
        (frac | 1 << 52, raw as i32 - 1075)
    };
    let e = e.rem_euclid(PY_HASH_BITS as i32) as u32;
    let x = ((mant << e) & MOD) | (mant >> (PY_HASH_BITS - e));
    let sign: i64 = if v < 0.0 { -1 } else { 1 };
    let mut res = (x as i64) * sign;
    if res == -1 {
        res = -2;
    }
    res
}

/// CPython `long_hash` for a machine int: `sign * (|n| mod (2**61-1))`,
/// with the reserved `-1` remapped to `-2`.
#[inline]
pub(crate) fn py_hash_long_i64(n: i64) -> i64 {
    // The modulus is the Mersenne prime `2**61 - 1`, so `|n| mod P` folds
    // the high bits onto the low ones instead of dividing: `|n| < 2**64`
    // leaves at most one subtraction.
    const MOD: u64 = (1u64 << PY_HASH_BITS) - 1;
    // (A non-negative int below the modulus is its own hash.)
    if (n as u64) < MOD {
        return n;
    }
    let a = n.unsigned_abs();
    let mut r = (a & MOD) + (a >> PY_HASH_BITS);
    if r >= MOD {
        r -= MOD;
    }
    let mut x = r as i64;
    if n < 0 {
        x = -x;
    }
    if x == -1 {
        x = -2;
    }
    x
}

/// CPython `long_hash` for a big int. `BigInt %` is truncating, so it
/// already carries the dividend's sign with magnitude `|n| mod P`.
/// `str(n)` of a big integer: its magnitude's 32-bit limbs folded, most
/// significant first, into base `10**9` digits, as CPython's
/// `long_to_decimal_string` does (a division by the constant `10**9`
/// compiles to a multiply, where num-bigint divides by `10**19` with the
/// 128-by-64-bit hardware division: 7,500 cycles to 2,900 for a 634-bit
/// value). The quadratic fold is kept to values of at most 8,192 bits;
/// larger ones take num-bigint's conversion.
pub(crate) fn bigint_decimal(b: &BigInt) -> String {
    const BASE: u64 = 1_000_000_000;
    let mut small = [0u8; SMALL_DECIMAL];
    if let Some(text) = small_bigint_decimal(b, &mut small) {
        return text.to_owned();
    }
    let mag = b.magnitude();
    if mag.bits() > 8192 {
        return b.to_string();
    }
    let limbs: Vec<u32> = mag.iter_u32_digits().collect();
    // (Each 32-bit limb adds at most 1.07 base-10**9 digits.)
    let mut out: Vec<u32> = Vec::with_capacity(limbs.len() + limbs.len() / 8 + 2);
    for &d in limbs.iter().rev() {
        let mut carry = u64::from(d);
        for o in &mut out {
            let z = (u64::from(*o) << 32) + carry;
            *o = (z % BASE) as u32;
            carry = z / BASE;
        }
        while carry != 0 {
            out.push((carry % BASE) as u32);
            carry /= BASE;
        }
    }
    let mut s = String::with_capacity(out.len() * 9 + 1);
    if b.sign() == num_bigint::Sign::Minus {
        s.push('-');
    }
    let Some((&top, rest)) = out.split_last() else {
        s.push('0');
        return s;
    };
    use std::fmt::Write as _;
    let _ = write!(s, "{top}");
    // (Two digits a division, from a table of the pairs.)
    const PAIRS: &[u8; 200] = b"0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";
    let mut buf = [b'0'; 9];
    for &d in rest.iter().rev() {
        let mut v = d;
        for at in [7usize, 5, 3, 1] {
            let p = (v % 100) as usize * 2;
            buf[at] = PAIRS[p];
            buf[at + 1] = PAIRS[p + 1];
            v /= 100;
        }
        buf[0] = b'0' + v as u8;
        // SAFETY: ASCII digits.
        s.push_str(unsafe { std::str::from_utf8_unchecked(&buf) });
    }
    s
}

pub(crate) fn py_hash_long_bigint(value: &BigInt) -> i64 {
    // `|value| mod P` (P = 2**61 - 1) folded over the magnitude's 64-bit
    // limbs, most significant first, with shifts and adds instead of a
    // big division: 2**64 is 8 (mod P), and a word's residue is its low
    // 61 bits plus its top 3. The sign then applies as CPython's
    // `long_hash` applies it.
    const P: u64 = (1u64 << PY_HASH_BITS) - 1;
    #[inline(always)]
    fn reduce(v: u64) -> u64 {
        let r = (v & P) + (v >> PY_HASH_BITS);
        if r >= P {
            r - P
        } else {
            r
        }
    }
    let mut x: u64 = 0;
    for d in value.magnitude().iter_u64_digits().rev() {
        x = reduce(reduce(x << 3) + reduce(d));
    }
    let mut x = x as i64;
    if value.sign() == num_bigint::Sign::Minus {
        x = -x;
    }
    if x == -1 {
        x = -2;
    }
    x
}

/// CPython `complex_hash`: `hash(real) + _PyHASH_IMAG * hash(imag)` in
/// wrapping (mod 2**64) arithmetic, with `-1` remapped to `-2`. A
/// zero-imaginary complex therefore hashes equal to the bare float.
pub(crate) fn py_hash_complex(re: f64, im: f64) -> i64 {
    let hr = py_hash_double(re) as u64;
    let hi = py_hash_double(im) as u64;
    let combined = hr.wrapping_add(PY_HASH_IMAG.wrapping_mul(hi));
    let res = combined as i64;
    if res == -1 {
        -2
    } else {
        res
    }
}

/// Exact CPython `hash()` for the built-in numeric types, so that equal
/// values across `bool`/`int`/`float`/`complex` (and the pure-Python
/// `Fraction`/`Decimal`, which implement the same reduction) all agree.
/// Returns `None` for non-numeric objects.
pub(crate) fn numeric_hash(obj: &Object) -> Option<i64> {
    match obj {
        Object::Bool(b) => Some(py_hash_long_i64(i64::from(*b))),
        Object::Int(i) => Some(py_hash_long_i64(*i)),
        Object::Long(b) => Some(py_hash_long_bigint(b)),
        Object::Float(f) => Some(py_hash_double(*f)),
        Object::Complex(c) => {
            // CPython 3.10+ `complex_hash` runs `_Py_HashDouble((PyObject*)v,
            // part)`, so a NaN part contributes the *object's* pointer hash —
            // distinct complex allocations with NaN parts hash apart. Our
            // `Object::Complex` carries Rc identity; fold that in for the NaN
            // case (both parts see the same identity, as in CPython).
            if c.real.is_nan() || c.imag.is_nan() {
                let ident = (Rc::as_ptr(c) as usize as u64).rotate_right(4) as i64;
                let re_h = if c.real.is_nan() {
                    ident
                } else {
                    py_hash_double(c.real)
                };
                let im_h = if c.imag.is_nan() {
                    ident
                } else {
                    py_hash_double(c.imag)
                };
                let combined =
                    (re_h as u64).wrapping_add(PY_HASH_IMAG.wrapping_mul(im_h as u64)) as i64;
                return Some(if combined == -1 { -2 } else { combined });
            }
            Some(py_hash_complex(c.real, c.imag))
        }
        _ => None,
    }
}

/// `hash(None)` — CPython 3.12 returns this fixed constant rather than a
/// pointer-derived value.
const PY_HASH_NONE: i64 = 0xFCA8_6420;

/// Per-process `str`/`bytes`/`memoryview` hash algorithm (PEP 456).
///
/// Randomized (default) hashing carries no cross-process stability contract,
/// so it uses the internal Fx fold: this function sits under *every*
/// string-keyed dict probe (attribute lookups, globals, keyword matching),
/// where profiling showed SipHash itself as a top-ten CPU consumer. When
/// `PYTHONHASHSEED` is pinned, though, the *values* are the contract —
/// test_hash spawns children with a fixed seed and compares `hash('abc')`
/// bit-for-bit — so the pinned mode is CPython's exact SipHash-1-3 keyed by
/// the LCG-expanded seed. Both modes agree that `hash("") == hash(b"") == 0`
/// and remap the reserved `-1` to `-2`.
enum HashAlgo {
    /// Randomized default: Fx fold salted with per-process OS entropy,
    /// finished with a murmur3 avalanche so the low bits distribute
    /// (dict-slot quality; test_hash's `hash(prefix + chr(c)) & 0xf`).
    Fx { salt: u64 },
    /// `PYTHONHASHSEED=n` pinned: CPython-exact SipHash-1-3.
    Sip { k0: u64, k1: u64 },
}

static HASH_ALGO: std::sync::OnceLock<HashAlgo> = std::sync::OnceLock::new();

/// Pin the hash secret from `PYTHONHASHSEED`. Must run before the first
/// `str`/`bytes` hash of the process (the CLI calls it first thing);
/// a later call is a no-op, matching CPython where the seed is fixed
/// at startup.
pub fn set_hash_seed(seed: u32) {
    let (k0, k1) = if seed == 0 {
        // `PYTHONHASHSEED=0` zeroes `_Py_HashSecret` outright.
        (0, 0)
    } else {
        // CPython `lcg_urandom` (bootstrap_hash.c): an MSVC-style LCG
        // expands the 32-bit seed byte-by-byte into `_Py_HashSecret`;
        // the first 16 bytes are SipHash's k0/k1, little-endian.
        let mut buf = [0u8; 16];
        let mut x: u32 = seed;
        for b in &mut buf {
            x = x.wrapping_mul(214_013).wrapping_add(2_531_011);
            *b = (x >> 16) as u8;
        }
        (
            u64::from_le_bytes(buf[..8].try_into().unwrap()),
            u64::from_le_bytes(buf[8..].try_into().unwrap()),
        )
    };
    let _ = HASH_ALGO.set(HashAlgo::Sip { k0, k1 });
}

fn hash_algo() -> &'static HashAlgo {
    HASH_ALGO.get_or_init(|| {
        use std::hash::{BuildHasher, Hasher};
        // `RandomState` is seeded from OS entropy once per process.
        HashAlgo::Fx {
            salt: std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish(),
        }
    })
}

/// CPython's SipHash-1-3 (`pysiphash` in Python/pyhash.c): one compression
/// round per 8-byte word, three finalization rounds, keyed by the two
/// 64-bit halves of `_Py_HashSecret`.
fn siphash13(k0: u64, k1: u64, data: &[u8]) -> u64 {
    #[inline(always)]
    fn round(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
        *v0 = v0.wrapping_add(*v1);
        *v2 = v2.wrapping_add(*v3);
        *v1 = v1.rotate_left(13) ^ *v0;
        *v3 = v3.rotate_left(16) ^ *v2;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v1);
        *v0 = v0.wrapping_add(*v3);
        *v1 = v1.rotate_left(17) ^ *v2;
        *v3 = v3.rotate_left(21) ^ *v0;
        *v2 = v2.rotate_left(32);
    }
    let mut v0 = k0 ^ 0x736f_6d65_7073_6575;
    let mut v1 = k1 ^ 0x646f_7261_6e64_6f6d;
    let mut v2 = k0 ^ 0x6c79_6765_6e65_7261;
    let mut v3 = k1 ^ 0x7465_6462_7974_6573;
    let (chunks, rem) = data.as_chunks::<8>();
    for chunk in chunks {
        let mi = u64::from_le_bytes(*chunk);
        v3 ^= mi;
        round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= mi;
    }
    // Little-endian assemble of the 0..7 tail bytes with fixed-width
    // loads: byte `i` of the tail lands at bits `8*i`, exactly as
    // `u64::from_le_bytes` of a zero-padded buffer would place it, but
    // without the variable-length `copy_from_slice` (a `memcpy` call that
    // the RFC 0077 census showed under every short-string hash).
    let mut tail: u64 = 0;
    let mut rest = rem;
    let mut shift = 0u32;
    if rest.len() >= 4 {
        tail |= u64::from(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]));
        rest = &rest[4..];
        shift = 32;
    }
    if rest.len() >= 2 {
        tail |= u64::from(u16::from_le_bytes([rest[0], rest[1]])) << shift;
        rest = &rest[2..];
        shift += 16;
    }
    if let Some(&byte) = rest.first() {
        tail |= u64::from(byte) << shift;
    }
    let b = ((data.len() as u64) << 56) | tail;
    v3 ^= b;
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;
    v2 ^= 0xff;
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    (v0 ^ v1) ^ (v2 ^ v3)
}

/// The longest byte string [`sip_memo`] remembers.
const SIP_MEMO_MAX: usize = 32;

/// One remembered SipHash result: the bytes (`len` of them; `0` marks an
/// empty slot) and their hash.
#[derive(Clone, Copy)]
struct SipMemoEntry {
    len: u8,
    hash: i64,
    bytes: [u8; SIP_MEMO_MAX],
}

const SIP_MEMO_SLOTS: usize = 512;

/// A thread's SipHash memo, allocated when first used: every thread gets a
/// copy of every thread-local's storage, whether it runs Python or not.
struct SipMemo(std::cell::Cell<*mut SipMemoEntry>);

impl SipMemo {
    /// The memo's `SIP_MEMO_SLOTS` entries, or null when out of memory.
    #[inline]
    fn entries(&self) -> *mut SipMemoEntry {
        let entries = self.0.get();
        if entries.is_null() {
            return self.allocate();
        }
        entries
    }

    #[cold]
    #[inline(never)]
    fn allocate(&self) -> *mut SipMemoEntry {
        // An exited thread's memo, when one is parked: its entries hash
        // with the process's key, so they stand on any thread (a thread's
        // start paid for zeroing a fresh one, at its first name hash).
        let parked = SIP_MEMO_POOL.lock().ok().and_then(|mut v| v.pop());
        let entries =
            match parked {
                Some(p) => p as *mut SipMemoEntry,
                // SAFETY: the layout has a non-zero size, and zeroed bytes are
                // empty entries (`len` is `0`).
                // (The layout is the entries' own, so the block is aligned for
                // them.)
                #[allow(clippy::cast_ptr_alignment)]
                None => unsafe {
                    std::alloc::alloc_zeroed(std::alloc::Layout::new::<
                        [SipMemoEntry; SIP_MEMO_SLOTS],
                    >())
                }
                .cast::<SipMemoEntry>(),
            };
        self.0.set(entries);
        entries
    }
}

/// Memos of exited threads (see [`SipMemo::allocate`]), each owned by the
/// pool until a new thread takes it; at most [`SIP_MEMO_POOLED`].
static SIP_MEMO_POOL: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
const SIP_MEMO_POOLED: usize = 4;

impl Drop for SipMemo {
    fn drop(&mut self) {
        let entries = self.0.get();
        if !entries.is_null() {
            if let Ok(mut v) = SIP_MEMO_POOL.lock() {
                if v.len() < SIP_MEMO_POOLED {
                    v.push(entries as usize);
                    return;
                }
            }
            // SAFETY: allocated in `allocate` with this layout.
            unsafe {
                std::alloc::dealloc(
                    entries.cast(),
                    std::alloc::Layout::new::<[SipMemoEntry; SIP_MEMO_SLOTS]>(),
                );
            }
        }
    }
}

thread_local! {
    /// A direct-mapped memo of the SipHash of short byte strings, by
    /// content. With the seed pinned, a name hashed from a `&str` (a
    /// probe of a large dict by `StrKey`, a fresh string's first hash)
    /// costs a short compare instead of a SipHash run on a repeat; CPython
    /// gets the same effect from the hash cached in each interned name.
    static SIP_MEMO: SipMemo = const { SipMemo(std::cell::Cell::new(std::ptr::null_mut())) };
}

/// `compute(bytes)`, remembered per thread for `bytes` of 1 to
/// [`SIP_MEMO_MAX`] bytes.
#[inline]
fn sip_memo(bytes: &[u8], compute: impl FnOnce(&[u8]) -> i64) -> i64 {
    let n = bytes.len();
    debug_assert!((1..=SIP_MEMO_MAX).contains(&n));
    // SAFETY: the loads stay inside `bytes` (overlapping for short ones).
    let fold = unsafe {
        let p = bytes.as_ptr();
        if n >= 8 {
            p.cast::<u64>().read_unaligned()
                ^ p.add(n - 8).cast::<u64>().read_unaligned().rotate_left(29)
        } else if n >= 4 {
            u64::from(p.cast::<u32>().read_unaligned())
                | u64::from(p.add(n - 4).cast::<u32>().read_unaligned()) << 32
        } else {
            u64::from(*p) | u64::from(*p.add(n / 2)) << 8 | u64::from(*p.add(n - 1)) << 16
        }
    };
    let slot = ((fold ^ n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 55) as usize;
    // SAFETY (both accesses): this thread's memo, borrowed only for the
    // statement (nothing inside runs code that could reach it).
    let entries = SIP_MEMO
        .try_with(SipMemo::entries)
        .unwrap_or(std::ptr::null_mut());
    if entries.is_null() {
        return compute(bytes);
    }
    let e = unsafe { &mut *entries.add(slot) };
    if usize::from(e.len) == n && crate::dictmap::key_bytes_eq(bytes, &e.bytes[..n]) {
        return e.hash;
    }
    let h = compute(bytes);
    e.len = n as u8;
    e.hash = h;
    e.bytes[..n].copy_from_slice(bytes);
    h
}

pub(crate) fn py_hash_bytes_slice(bytes: &[u8]) -> i64 {
    if bytes.is_empty() {
        return 0;
    }
    let v = match hash_algo() {
        HashAlgo::Sip { k0, k1 } if bytes.len() <= SIP_MEMO_MAX => {
            sip_memo(bytes, |b| siphash13(*k0, *k1, b) as i64)
        }
        HashAlgo::Sip { k0, k1 } => siphash13(*k0, *k1, bytes) as i64,
        HashAlgo::Fx { salt } => {
            use std::hash::Hasher;
            let mut h = crate::fasthash::FxHasher::default();
            h.write_u64(*salt);
            h.write(bytes);
            h.write_usize(bytes.len());
            // murmur3 fmix64: the Fx fold alone avalanches poorly into the
            // low bits, which is where dict slots (and test_hash's
            // distribution check) look.
            let mut x = h.finish();
            x ^= x >> 33;
            x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
            x ^= x >> 33;
            x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            x ^= x >> 33;
            x as i64
        }
    };
    if v == -1 {
        -2
    } else {
        v
    }
}

/// [`py_str_hash`] of a name written in the VM's own source, remembered by
/// its address (a thread's own memo, so that no other can see half of one).
pub(crate) fn literal_hash(name: &'static str) -> i64 {
    const PLACES: usize = 64;
    /// A name's address, its length, and its hash.
    type Known = std::cell::Cell<(usize, usize, i64)>;
    thread_local! {
        static KNOWN: [Known; PLACES] = const { [const { std::cell::Cell::new((0, 0, 0)) }; PLACES] };
    }
    let (at, len) = (name.as_ptr() as usize, name.len());
    KNOWN.with(|known| {
        let place = &known[(at ^ (at >> 6) ^ len) % PLACES];
        let (a, n, hash) = place.get();
        if a == at && n == len {
            return hash;
        }
        let hash = py_str_hash(name);
        place.set((at, len, hash));
        hash
    })
}

/// Interpreter-independent hash of a `str` — the exact value `hash(s)`
/// yields (the same one [`py_hash_value`] computes for `Object::Str`).
///
/// The C-API layer mirrors this into a faithful `str`'s `hash` field so
/// that macro-heavy Cython, which reads `((PyASCIIObject*)s)->hash`
/// *directly* off the struct to match keyword arguments
/// (`__Pyx_MatchKeywordArg_str`), sees the same value WeavePy would
/// compute — without it every Cython call with a keyword argument fails
/// with a spurious "unexpected keyword argument".
pub fn py_str_hash(s: &str) -> i64 {
    if s.is_ascii() || matches!(hash_algo(), HashAlgo::Fx { .. }) {
        return py_hash_bytes_slice(s.as_bytes());
    }
    // (Text within Latin-1, CPython's one-byte kind: its code points
    // taken off the UTF-8 into a buffer sized once, where the general
    // path below scanned for the widest and grew an unsized collection,
    // 16 instructions a character.)
    if let Some(units) = latin1_bytes(s) {
        return py_hash_bytes_slice(&units);
    }
    // Pinned seed: CPython hashes the *compact-unicode payload* — one byte
    // per char through U+00FF, two through U+FFFF, four beyond, in native
    // endianness (test_hash pins the UCS2 values per endianness) — so the
    // unit buffer must be rebuilt from the UTF-8 storage.
    let max = s.chars().map(u32::from).max().unwrap_or(0);
    let buf: Vec<u8> = if max <= 0xff {
        s.chars().map(|c| c as u32 as u8).collect()
    } else if max <= 0xffff {
        s.chars()
            .flat_map(|c| (c as u32 as u16).to_ne_bytes())
            .collect()
    } else {
        s.chars().flat_map(|c| (c as u32).to_ne_bytes()).collect()
    };
    py_hash_bytes_slice(&buf)
}

/// The code points of `s` as one byte each, when every one is within
/// Latin-1 (the `latin-1` codec's output, and CPython's one-byte kind):
/// UTF-8 holds those as ASCII bytes and the two-byte sequences that
/// `0xC2` and `0xC3` lead. `None` for any wider code point.
pub(crate) fn latin1_bytes(s: &str) -> Option<Vec<u8>> {
    const HIGH: u64 = 0x8080_8080_8080_8080;
    let bytes = s.as_bytes();
    let n = bytes.len();
    // (Never longer than the text: each character takes one byte.)
    let mut out = Vec::<u8>::with_capacity(n);
    let dst = out.as_mut_ptr();
    let (mut at, mut j) = (0, 0);
    // SAFETY: `j <= at <= n` throughout (each step writes one byte per
    // character it consumes, at least one byte of text), so every write
    // lands inside the reserved room; a two-byte lead in valid UTF-8 has
    // its continuation byte.
    unsafe {
        while at < n {
            // (Eight ASCII bytes copied at once; a window with a wider
            // character walked a character at a time to its end, the test
            // made once for it.)
            let mut end = n;
            if let Some(w) = bytes.get(at..at + 8) {
                let mut word = [0u8; 8];
                word.copy_from_slice(w);
                if u64::from_ne_bytes(word) & HIGH == 0 {
                    std::ptr::copy_nonoverlapping(word.as_ptr(), dst.add(j), 8);
                    at += 8;
                    j += 8;
                    continue;
                }
                end = at + 8;
            }
            while at < end {
                let b = *bytes.get_unchecked(at);
                if b < 0x80 {
                    *dst.add(j) = b;
                    at += 1;
                } else if b == 0xC2 || b == 0xC3 {
                    *dst.add(j) = ((b & 0x03) << 6) | (*bytes.get_unchecked(at + 1) & 0x3F);
                    at += 2;
                } else {
                    return None;
                }
                j += 1;
            }
        }
        out.set_len(j);
    }
    Some(out)
}

/// Interpreter-independent hash of a `bytes` value — the exact value
/// `hash(b)` yields (the same one [`py_hash_value`] computes for
/// `Object::Bytes`). Used by the C-API's faithful `PyBytes_Type.tp_hash`.
pub fn py_bytes_hash(b: &[u8]) -> i64 {
    py_hash_bytes_slice(b)
}

/// Interpreter-independent hash of a surrogate-bearing `WStr` — the exact
/// value [`py_hash_value`] computes for `Object::WStr`. Used by the
/// C-API's faithful `PyUnicode_Type.tp_hash`.
pub fn py_wstr_hash(cps: &[u32]) -> i64 {
    if matches!(hash_algo(), HashAlgo::Fx { .. }) {
        let mut bytes = Vec::with_capacity(cps.len() * 4);
        for &c in cps {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
        return py_hash_bytes_slice(&bytes);
    }
    // Pinned seed: same compact-payload layout as [`py_str_hash`]. Lone
    // surrogates are ordinary BMP code points here, so a surrogate-bearing
    // string hashes over 2-byte units exactly as CPython's UCS2 kind does.
    let max = cps.iter().copied().max().unwrap_or(0);
    let buf: Vec<u8> = if max <= 0xff {
        cps.iter().map(|&c| c as u8).collect()
    } else if max <= 0xffff {
        cps.iter().flat_map(|&c| (c as u16).to_ne_bytes()).collect()
    } else {
        cps.iter().flat_map(|&c| c.to_ne_bytes()).collect()
    };
    py_hash_bytes_slice(&buf)
}

/// CPython's pointer hash of the allocation at `p` (see [`identity_hash`]).
#[inline(always)]
pub(crate) fn pointer_hash(p: *const ()) -> i64 {
    let u = p as usize as u64;
    let v = u.rotate_right(4) as i64;
    if v == -1 {
        -2
    } else {
        v
    }
}

/// Identity-based hash for objects that hash by allocation identity in
/// CPython (functions, types, modules, plain instances without a custom
/// `__hash__`, …). Mirrors CPython's pointer hash: rotate so the low
/// alignment zero-bits don't waste bucket entropy, remapping `-1` to `-2`.
pub(crate) fn identity_hash(obj: &Object) -> i64 {
    let rot = pointer_hash;
    match obj {
        Object::Function(r) => rot(Rc::as_ptr(r).cast()),
        Object::Builtin(r) => rot(Rc::as_ptr(r).cast()),
        // CPython `method_hash`: combine `hash(__self__)` with
        // `hash(__func__)` so two bindings of the same method on the
        // same object hash (and compare) equal. Built-in functions are
        // materialized fresh per access; hash their *name* so the hash
        // agrees with `eq_value`.
        // The receiver hashes as the object that it is, whatever its own
        // `__hash__`, which CPython doesn't call either.
        Object::BoundMethod(r) => {
            let self_h = match &r.receiver {
                o @ (Object::List(_) | Object::Dict(_) | Object::Set(_) | Object::ByteArray(_)) => {
                    pointer_hash(std::ptr::without_provenance(o.payload_addr().unwrap_or(0)))
                }
                Object::Instance(i) => rot(Rc::as_ptr(i).cast()),
                o @ (Object::Type(_) | Object::Module(_) | Object::Foreign(_)) => identity_hash(o),
                o => py_hash_value(o).unwrap_or_else(|| identity_hash(o)),
            };
            let func_h = match &r.function {
                Object::Builtin(b) => py_hash_bytes_slice(b.name.as_bytes()),
                f => py_hash_value(f).unwrap_or_else(|| identity_hash(f)),
            };
            let v = self_h ^ func_h.rotate_left(13);
            if v == -1 {
                -2
            } else {
                v
            }
        }
        Object::Code(r) => rot(Rc::as_ptr(r).cast()),
        Object::Cell(r) => rot(Rc::as_ptr(r).cast()),
        Object::Iter(r) => rot(Rc::as_ptr(r).cast()),
        Object::Slice(r) => rot(Rc::as_ptr(r).cast()),
        Object::Type(r) => rot(Rc::as_ptr(r).cast()),
        // A float-subclass instance wrapping a NaN payload hashes like the
        // payload (`hash(F('nan')) == object.__hash__(F('nan'))`,
        // test_float test_hash_nan): WeavePy's NaN identity is the tagged
        // bit pattern (see `tag_nan`), not the wrapper allocation.
        Object::Instance(r) => match r.native.get() {
            Some(f @ Object::Float(v)) if v.is_nan() => identity_hash(f),
            _ => rot(Rc::as_ptr(r).cast()),
        },
        Object::Module(r) => rot(Rc::as_ptr(r).cast()),
        Object::Generator(r) | Object::Coroutine(r) | Object::AsyncGenerator(r) => {
            rot(Rc::as_ptr(r).cast())
        }
        Object::AsyncGenAwait(r) => rot(Rc::as_ptr(r).cast()),
        Object::File(r) => rot(Rc::as_ptr(r).cast()),
        Object::Property(r) => rot(Rc::as_ptr(r).cast()),
        Object::StaticMethod(r) => rot(Rc::as_ptr(r).cast()),
        Object::ClassMethod(r) => rot(Rc::as_ptr(r).cast()),
        Object::SlotDescriptor(r) => rot(Rc::as_ptr(r).cast()),
        Object::Frame(r) => rot(Rc::as_ptr(r).cast()),
        Object::Traceback(r) => rot(Rc::as_ptr(r).cast()),
        Object::MemoryView(r) => rot(Rc::as_ptr(r).cast()),
        // A PEP 585 generic alias hashes by *value* (CPython `ga_hash`:
        // `hash(__origin__) ^ hash(__args__)`), keeping hash consistent
        // with `eq_value`'s content comparison so `{Callable[[int], int],
        // Callable[[int], int]}` dedups. Plain namespaces keep identity.
        Object::SimpleNamespace(r) => {
            let d = r.borrow();
            if let Some(p) = alias_parts(&d) {
                return alias_hash(&p);
            }
            let is_union = d
                .get(&DictKey(Object::from_static("__is_pep604_union__")))
                .is_some();
            let origin = d.get(&DictKey(Object::from_static("__origin__")));
            let args = d.get(&DictKey(Object::from_static("__args__")));
            if is_union {
                // CPython `union_hash`: hash of the frozenset of args, so
                // `int | str` and `str | int` collide as required by `==`
                // (as `Interpreter::do_hash_call` computes it).
                match args {
                    Some(Object::Tuple(items)) => frozenset_style_hash(
                        items
                            .iter()
                            .map(|it| py_hash_value(it).unwrap_or_else(|| identity_hash(it))),
                    ),
                    _ => 0,
                }
            } else if let (Some(origin), Some(args)) = (origin, args) {
                let h1 = py_hash_value(origin).unwrap_or_else(|| identity_hash(origin));
                let h2 = py_hash_value(args).unwrap_or_else(|| identity_hash(args));
                let v = h1 ^ h2;
                if v == -1 {
                    -2
                } else {
                    v
                }
            } else {
                rot(Rc::as_ptr(r).cast())
            }
        }
        Object::LazyIter(r) => rot(Rc::as_ptr(r).cast()),
        Object::Capsule(r) => rot(Rc::as_ptr(r).cast()),
        // Identity hash keyed on the foreign `PyObject*` (matches the
        // `is`-identity used by `eq`/`id`). A value-hashable foreign
        // object (numpy scalar) is handled earlier via the hash hook.
        Object::Foreign(s) => rot((s.ptr as *const u8).cast()),
        // A float's "identity" is its (NaN-tagged) bit pattern — the same
        // derivation `py_hash_double` uses for NaN, so
        // `object.__hash__(nan) == hash(nan)` (test_float test_hash_nan,
        // CPython gh-43475 hashes NaN by object identity).
        Object::Float(v) => {
            let h =
                (v.to_bits().rotate_right(4) as i64).wrapping_mul(0x9E37_79B9_7F4A_7C15u64 as i64);
            if h == -1 {
                -2
            } else {
                h
            }
        }
        // Value-hashable variants never reach here (handled by
        // `py_hash_value`); anything else gets a stable constant.
        _ => 0,
    }
}

/// Whether an instance's wrapped `native` value (the primitive an
/// `int`/`str`/… subclass *is*) is one of the **immutable** builtins, so a
/// custom `__hash__` derived from it is constant and safe to memoise on the
/// instance. Mutable wrappers (`list`/`dict`/`set`/`bytearray`) and the
/// `None`/absent case are excluded — see [`PyInstance::hash_cache`].
fn native_is_immutable(native: Option<&Object>) -> bool {
    matches!(
        native,
        Some(
            Object::Int(_)
                | Object::Long(_)
                | Object::Bool(_)
                | Object::Float(_)
                | Object::Complex(_)
                | Object::Str(_)
                | Object::Bytes(_)
                | Object::Tuple(_)
                | Object::FrozenSet(_)
        )
    )
}

/// Canonical Python `hash(obj)` value, shared by the `hash()` builtin and
/// the [`DictKey`] hasher. Bucketing every key by this single value (rather
/// than a type-tagged structural hash) is what lets objects Python considers
/// equal-and-hashable collide regardless of Rust representation — e.g. a
/// custom `__hash__` returning `hash('halibut')` buckets with the actual
/// string, so a `set`/`dict` can dedup them via [`DictKey::eq`].
///
/// Returns `None` for objects with no *value* hash (identity-hashable or
/// unhashable); callers fall back to [`identity_hash`].
/// CPython 3.13 `tuplehash` (Objects/tupleobject.c), bit-exact: an
/// xxHash-derived mix over the element hashes. `test_tuple`'s
/// `test_hash_exact` pins specific 64-bit results, so the constants and the
/// rotate/multiply order must match CPython exactly. Shared by the value
/// hasher below and the interpreter's `hash()` (which dispatches each lane's
/// `__hash__` so element errors propagate).
#[derive(Debug)]
pub struct TupleHasher {
    acc: u64,
}

impl TupleHasher {
    const PRIME_1: u64 = 11_400_714_785_074_694_791;
    const PRIME_2: u64 = 14_029_467_366_897_019_727;
    const PRIME_5: u64 = 2_870_177_450_012_600_261;

    #[allow(clippy::new_without_default)]
    #[must_use]
    pub fn new() -> Self {
        Self { acc: Self::PRIME_5 }
    }

    pub fn push(&mut self, lane: i64) {
        self.acc = self
            .acc
            .wrapping_add((lane as u64).wrapping_mul(Self::PRIME_2));
        self.acc = self.acc.rotate_left(31).wrapping_mul(Self::PRIME_1);
    }

    #[must_use]
    pub fn finish(self, len: usize) -> i64 {
        let value = self
            .acc
            .wrapping_add((len as u64) ^ (Self::PRIME_5 ^ 3_527_539)) as i64;
        if value == -1 {
            1_546_275_796
        } else {
            value
        }
    }
}

pub(crate) fn combine_tuple_hash(lanes: &[i64]) -> i64 {
    let mut hash = TupleHasher::new();
    for &lane in lanes {
        hash.push(lane);
    }
    hash.finish(lanes.len())
}

/// The hash previously *recorded* for `obj` when it was hashed for a keyed
/// table — the WeavePy stand-in for CPython's per-entry `ep->me_hash`. Only
/// instances carry a record (the `hash_cache` cell, written by every
/// [`py_hash_value`] dispatch of a custom `__hash__`); everything else
/// hashes purely, so `None` just means "compute it".
///
/// Used by the same-bucket preconditions in [`DictKey::eq`] and
/// [`dict_reentrant_probe`]: CPython compares the probe hash against the
/// *stored entry's* hash and never re-invokes a stored key's `__hash__`
/// (`test_dict.test_setdefault_atomic` counts the dispatches).
pub(crate) fn recorded_key_hash(obj: &Object) -> Option<i64> {
    match obj {
        Object::Instance(inst) => inst.hash_cache.get(),
        _ => None,
    }
}

/// CPython's `frozenset_hash` mixing (Objects/setobject.c) over
/// pre-computed element hashes. Shared by the frozenset arm of
/// [`py_hash_value`] and the PEP 604 union arm (`union_hash` is defined
/// as `hash(frozenset(args))`).
pub(crate) fn frozenset_style_hash<I: Iterator<Item = i64>>(lanes: I) -> i64 {
    let mut acc: u64 = 0;
    let mut n: u64 = 0;
    for eh in lanes {
        let eh = eh as u64;
        acc ^= (eh ^ (eh << 16) ^ 89_869_747).wrapping_mul(3_644_798_167);
        n += 1;
    }
    acc ^= n.wrapping_add(1).wrapping_mul(1_927_868_237);
    acc ^= (acc >> 11) ^ (acc >> 25);
    acc = acc.wrapping_mul(69_069).wrapping_add(907_133_923);
    let v = acc as i64;
    if v == -1 {
        590_923_713
    } else {
        v
    }
}

/// The hash of a tuple of numbers, strings, `None`, and instances that
/// hash by identity (their class keeps `object`'s `__hash__`), as
/// [`py_hash_value`] computes it: `None` for a tuple holding anything
/// else. Nothing is cached. (One whose class has an `__eq__` of its own
/// matches natively as itself alone; see [`leaf_tuples_eq`].)
fn identity_tuple_hash(items: &crate::tuple_storage::SharedTuple) -> Option<i64> {
    let mut hash = TupleHasher::new();
    for item in items.iter() {
        hash.push(match item {
            Object::Int(i) => py_hash_long_i64(*i),
            Object::Str(s) => SharedStr::hash_cached(s),
            Object::None => PY_HASH_NONE,
            Object::Bool(b) => i64::from(*b),
            Object::Float(f) if !f.is_nan() => py_hash_double(*f),
            Object::Instance(i)
                if i.native.get().is_none()
                    && i.class_dunder(crate::types::Dunder::Hash).object_owner() =>
            {
                pointer_hash(Rc::as_ptr(i).cast())
            }
            _ => return None,
        });
    }
    Some(hash.finish(items.len()))
}

/// The hash of a tuple of machine ints and strings, cached on it: `None`
/// for a tuple holding anything else (nothing cached).
#[inline]
pub(crate) fn plain_tuple_hash(items: &crate::tuple_storage::SharedTuple) -> Option<i64> {
    if let Some(hash) = items.cached_hash() {
        return Some(hash);
    }
    let mut hash = TupleHasher::new();
    for item in items.iter() {
        hash.push(match item {
            Object::Int(i) => py_hash_long_i64(*i),
            Object::Str(s) => SharedStr::hash_cached(s),
            _ => return None,
        });
    }
    let hash = hash.finish(items.len());
    items.store_hash(hash);
    Some(hash)
}

pub(crate) fn py_hash_value(obj: &Object) -> Option<i64> {
    // The commonest keys first, in line.
    match obj {
        Object::Int(i) => return Some(py_hash_long_i64(*i)),
        Object::Str(s) => return Some(SharedStr::hash_cached(s)),
        _ => {}
    }
    if let Some(h) = numeric_hash(obj) {
        return Some(h);
    }
    match obj {
        Object::None => Some(PY_HASH_NONE),
        Object::Str(s) => Some(SharedStr::hash_cached(s)),
        // Code objects compare by value (`code_value_eq`), so they must
        // also hash by value or value-equal codes land in different
        // set/dict buckets (CPython `code_hash`).
        Object::Code(c) => Some(code_value_hash(c)),
        // Surrogate-bearing string: hash the code-point sequence. Need only be
        // deterministic and self-consistent — a `WStr` never equals a `Str`
        // (disjoint by invariant), so cross-representation hash agreement is
        // unnecessary; collisions only cost a probe, never correctness.
        Object::WStr(cps) => Some(py_wstr_hash(cps)),
        Object::Bytes(b) => Some(crate::shared_value::SharedSlice::hash_cached(
            b,
            py_hash_bytes_slice,
        )),
        // A read-only byte-format view hashes as its contents — equal to the
        // hash of `tobytes()` regardless of alignment or strides (CPython
        // `memory_hash`; test_hash.test_unaligned_buffers). The value is
        // computed once and cached, so a released view keeps answering it.
        // The error cases (released / writable / non-byte format) are
        // rejected up front by `ensure_hashable`; a view that reaches here
        // unvetted falls back to identity below.
        Object::MemoryView(mv) if mv.hash.get() != -1 => Some(mv.hash.get()),
        Object::MemoryView(mv)
            if !mv.released.get()
                && mv.readonly.get()
                && matches!(mv.format.borrow().as_str(), "B" | "b" | "c") =>
        {
            let h = py_hash_bytes_slice(&mv.to_bytes());
            mv.hash.set(h);
            Some(h)
        }
        Object::Tuple(items) => {
            if let Some(hash) = items.cached_hash() {
                return Some(hash);
            }
            // Ints and strings (the usual composite key): their hashes can
            // neither fail nor run code, so no error scope is needed.
            // (One pass: anything else ends it, and the general walk below
            // starts over.)
            let mut hash = TupleHasher::new();
            let mut plain = true;
            for item in items.iter() {
                hash.push(match item {
                    Object::Int(i) => py_hash_long_i64(*i),
                    Object::Str(s) => SharedStr::hash_cached(s),
                    // (`(type(self), self.name)`.)
                    Object::Type(t) if type_hash_is_identity(t) => identity_hash(item),
                    _ => {
                        plain = false;
                        break;
                    }
                });
            }
            if plain {
                let hash = hash.finish(items.len());
                items.store_hash(hash);
                return Some(hash);
            }
            // Hash table callbacks communicate errors through the ambient
            // scope. Isolate this walk so a failed lane is never cached,
            // and stop before invoking any later element's hash method.
            match key_cmp_scope(|| {
                let mut hash = TupleHasher::new();
                for item in items.iter() {
                    if let Err(error) = crate::builtins::ensure_hashable(item) {
                        stash_key_cmp_error(error);
                        return None;
                    }
                    let lane = py_hash_value(item).unwrap_or_else(|| identity_hash(item));
                    if key_cmp_error_pending() {
                        return None;
                    }
                    hash.push(lane);
                }
                Some(hash.finish(items.len()))
            }) {
                Ok(hash) => {
                    if let Some(hash) = hash {
                        // Rust bootstrap code can build keyed tables before
                        // an interpreter exists. A custom hash then falls
                        // back to identity; don't memoize that placeholder.
                        if crate::vm_singletons::current_interpreter_ptr().is_some()
                            || items.iter().all(|item| {
                                matches!(
                                    item,
                                    Object::Int(_)
                                        | Object::Long(_)
                                        | Object::Float(_)
                                        | Object::Complex(_)
                                        | Object::Bool(_)
                                        | Object::None
                                        | Object::Str(_)
                                        | Object::WStr(_)
                                        | Object::Bytes(_)
                                        | Object::Range(_)
                                )
                            })
                        {
                            items.store_hash(hash);
                        }
                    }
                    hash
                }
                Err(error) => {
                    stash_key_cmp_error(error);
                    None
                }
            }
        }
        // Slices hash since 3.12 (gh-101335): CPython `slicehash` builds
        // the `(start, stop, step)` tuple and hashes that. Unhashable
        // members are rejected earlier by `ensure_hashable`.
        Object::Slice(s) => {
            let lanes: Vec<i64> = [&s.start, &s.stop, &s.step]
                .into_iter()
                .map(|x| py_hash_value(x).unwrap_or_else(|| identity_hash(x)))
                .collect();
            Some(combine_tuple_hash(&lanes))
        }
        Object::FrozenSet(s) => {
            // A frozenset is immutable, so its hash is computed once and
            // cached (CPython's `so_hash`). This is not just an optimisation:
            // nested frozensets would otherwise re-hash their whole
            // sub-structure on every call (exponential for von Neumann
            // ordinals — see `FrozenSetObj`).
            if let Some(h) = s.cached_hash() {
                return Some(h);
            }
            // CPython's `frozenset_hash` (Objects/setobject.c), bit-exact:
            // `collections.abc.Set._hash` reimplements the same algorithm
            // in Python and the two must agree (`hash(fs) == Set._hash(fs)`).
            // (The table has each item's hash, as CPython's does.)
            let v = frozenset_style_hash((0..s.len()).filter_map(|i| s.hash_at(i)));
            s.store_hash(v);
            Some(v)
        }
        // A class whose metaclass has a Python `__hash__`.
        Object::Type(t) if class_has_custom_dunder(t, crate::types::Dunder::Hash) => {
            current_interp_hash(obj)
        }
        // A PEP 604 union hashes as `hash(frozenset(__args__))` (CPython
        // `union_hash`) — the same value typing's `_UnionGenericAlias.
        // __hash__` computes, so `d[typing.Optional[T]]` is findable with
        // the `T | None` spelling (RFC 0076 WS5: torch's `infer_schema`
        // keys `SUPPORTED_PARAM_TYPES` by the typing forms and probes
        // with the annotation as written). Without this arm the union
        // fell to `identity_hash` and the probe landed in the wrong
        // bucket even though `==` and builtin `hash()` both agreed.
        Object::SimpleNamespace(_) => {
            let members = crate::is_pep604_union(obj)?;
            Some(frozenset_style_hash(members.iter().map(|m| {
                py_hash_value(m).unwrap_or_else(|| identity_hash(m))
            })))
        }
        Object::Instance(inst) => {
            // The common case first: a plain instance whose `__hash__` is
            // `object`'s hashes by identity, with no interpreter round trip.
            if inst.native.get().is_none()
                && inst.class_dunder(crate::types::Dunder::Hash).object_owner()
            {
                return Some(identity_hash(obj));
            }
            // A plain weak reference hashed before (an `lru_cache` key of
            // weak references, as `inspect._shadowed_dict` passes): its
            // referent's hash, remembered.
            if let Some(h) = crate::stdlib::weakref_real::ref_cached_hash(inst) {
                return Some(h);
            }
            // A plain instance whose Python `__hash__` has an activation
            // waiting: none of the kinds below has one.
            if let Some(h) = current_kept_hash(obj) {
                return match h {
                    Ok(h) => {
                        inst.hash_cache.store(h);
                        Some(h)
                    }
                    Err(e) => {
                        stash_key_cmp_error(e);
                        None
                    }
                };
            }
            // An immutable value's subclass instance (a named tuple, a
            // `str` or `int` subclass) hashed before: the same hash (its
            // own `__hash__`'s, or its payload's, remembered below).
            if native_is_immutable(inst.native.get()) {
                if let Some(h) = inst.hash_cache.get() {
                    return Some(h);
                }
            }
            // A Python `__hash__` that evaluates as a pure leaf (an `Enum`
            // member's, a frozen dataclass's): in place, ahead of the native
            // kinds below, none of which has one. (Recorded as the dispatch
            // below records its result.)
            if inst.native.get().is_none() {
                if let Some(h) = current_interp_pure_hash(obj) {
                    inst.hash_cache.store(h);
                    return Some(h);
                }
            }
            // A compiled pattern hashes natively (see
            // `stdlib::sre_objects::native_hash`).
            if let Some(h) = crate::stdlib::sre_objects::native_hash(inst) {
                return Some(h);
            }
            // An exact `decimal.Decimal` hashes natively (see
            // `stdlib::decimal_native`).
            if crate::stdlib::decimal_native::is_decimal_instance(inst) {
                if let Some(h) = crate::stdlib::decimal_native::leaf_hash(inst) {
                    return Some(h);
                }
            }
            // A `weakref.ref` hashes as its referent (CPython `weakref_hash`),
            // computed natively and memoised so the hot `DictKey` path never
            // pays a reentrant `__hash__` dispatch — see `weakref_native_hash`.
            if let Some(h) = crate::stdlib::weakref_real::weakref_native_hash(obj) {
                return Some(h);
            }
            // A user-defined `__hash__` outranks the wrapped value's hash —
            // e.g. functools' `_HashedSeq(list)` caches its hash precisely so
            // the (unhashable) list payload is never consulted.
            if instance_has_custom_dunder(obj, crate::types::Dunder::Hash) {
                // When the instance wraps an *immutable* builtin value (an
                // `int`/`str`/`tuple`/… subclass), the value can't change, so
                // a custom `__hash__` is genuinely constant and may be
                // memoised. This is what makes CPython's hash-table reuse
                // (`set(dict)`, `dict.fromkeys(set)`, `s.difference(d)`, …)
                // observe exactly **one** `__hash__` call per element
                // (`test_set`/`test_dict::test_do_not_rehash_dict_keys`).
                //
                // A plain `object` subclass with a side-effecting or
                // conditionally-raising `__hash__` (test_dict's `BadHash`)
                // wraps no native value, so it is *never* cached and is
                // re-invoked on every probe exactly like CPython.
                if native_is_immutable(inst.native.get()) {
                    if let Some(h) = inst.hash_cache.get() {
                        return Some(h);
                    }
                    let h = current_interp_hash(obj);
                    if let Some(h) = h {
                        inst.hash_cache.store(h);
                    }
                    return h;
                }
                // Mutable wrapper (or plain object subclass): dispatch on
                // every call, but *record* the result. The record is never
                // read back here — it stands in for CPython's entry-stored
                // hash (`ep->me_hash`): when a table probe needs the hash of
                // an already-*stored* key for the same-bucket precondition
                // (`DictKey::eq` / `dict_reentrant_probe`), CPython reads the
                // entry, never re-invoking `__hash__` — `test_dict`'s
                // `test_setdefault_atomic` counts exactly one call per key.
                // (A `__hash__` that evaluates as a pure leaf, an `Enum`
                // member's, in place: the same value with no call.)
                let h = current_interp_pure_hash(obj).or_else(|| current_interp_hash(obj));
                if let Some(hv) = h {
                    inst.hash_cache.store(hv);
                }
                return h;
            }
            if let Some(native) = inst.native.get() {
                // int/str/… subclass instance hashes as the wrapped value
                // (remembered for one that can't change).
                let h = py_hash_value(native);
                if let (Some(h), true) = (h, native_is_immutable(Some(native))) {
                    inst.hash_cache.store(h);
                }
                return h;
            }
            // Custom `__hash__` via the interpreter; `None` (no active
            // interpreter or only the inherited identity hash) falls through
            // to `identity_hash` at the call site.
            current_interp_hash(obj)
        }
        // A foreign extension scalar (numpy `int64`/`float64`/`bool_`, …)
        // hashes through its own `tp_hash` slot so it collides with the equal
        // Python scalar in a dict/set — CPython guarantees
        // `hash(np.int64(0)) == hash(0)`. numpy's `np.roll` keys its `shifts`
        // dict by axis with numpy ints, then looks it up with the Python-int
        // axis; without the shared hash the lookup raises `KeyError`. The
        // `no_gil_handoff` guard mirrors `current_interp_hash`: this may run
        // while a container holds its cell mutex during a probe.
        Object::Foreign(s) => {
            let _no_yield = crate::gil::no_gil_handoff();
            match crate::foreign::hash(s) {
                Ok(hash) => Some(hash),
                Err(error) => {
                    stash_key_cmp_error(error);
                    None
                }
            }
        }
        // `range` hashes as CPython's `range_hash`: the hash of the
        // `(length, start | None, step | None)` triple. Collapsing start/step
        // to `None` for empty / length-1 ranges keeps the hash in lock-step
        // with `eq_value` above — equal ranges (same generated sequence) share
        // a hash and can therefore key a `dict`/`set` (or a pandas index).
        Object::Range(r) => {
            if let Some(h) = small_range_hash(r) {
                return Some(h);
            }
            let len = range_len_bigint(r);
            let zero = BigInt::from(0);
            let (start_obj, step_obj) = if len == zero {
                (Object::None, Object::None)
            } else if len == BigInt::from(1) {
                (r.start_obj(), Object::None)
            } else {
                (r.start_obj(), r.step_obj())
            };
            let triple =
                Object::new_tuple_array([Object::int_from_bigint(len), start_obj, step_obj]);
            py_hash_value(&triple)
        }
        _ => None,
    }
}

/// A `range`'s hash where its length and bounds are machine ints.
fn small_range_hash(r: &Range) -> Option<i64> {
    if r.big.is_some() || r.step == 0 {
        return None;
    }
    let n = if r.step > 0 {
        r.stop.checked_sub(r.start)?.checked_add(r.step - 1)?.max(0) / r.step
    } else {
        r.start
            .checked_sub(r.stop)?
            .checked_add(r.step.checked_neg()? - 1)?
            .max(0)
            / -r.step
    };
    let part = |v: i128| i64::try_from(v).ok().map(py_hash_long_i64);
    let mut hash = TupleHasher::new();
    hash.push(part(n)?);
    hash.push(if n == 0 { PY_HASH_NONE } else { part(r.start)? });
    hash.push(if n <= 1 { PY_HASH_NONE } else { part(r.step)? });
    Some(hash.finish(3))
}

pub(crate) fn bigint_from_f64_trunc(f: f64) -> BigInt {
    // 32-bit-sized chunks; works for any finite float.
    if f == 0.0 {
        return BigInt::from(0);
    }
    let neg = f < 0.0;
    let mut x = f.abs();
    let mut bytes: Vec<u8> = Vec::new();
    while x >= 1.0 {
        let lo = (x % 256.0) as u8;
        bytes.push(lo);
        x = (x / 256.0).floor();
    }
    bytes.reverse();
    let bi = BigInt::from_bytes_be(num_bigint::Sign::Plus, &bytes);
    if neg {
        -bi
    } else {
        bi
    }
}

/// Python's shortest float representation, including ties-to-even
/// decimal rounding and its fixed/scientific notation boundaries.
pub fn float_repr(f: f64) -> String {
    let mut out = String::with_capacity(24);
    write_float_repr(&mut out, f).expect("writing to a String cannot fail");
    out
}

/// Write directly into the caller's output without temporary heap strings.
pub(crate) fn write_float_repr(out: &mut impl fmt::Write, f: f64) -> fmt::Result {
    if f.is_nan() {
        return out.write_str("nan");
    }
    if f.is_infinite() {
        return out.write_str(if f < 0.0 { "-inf" } else { "inf" });
    }
    if f.is_sign_negative() {
        out.write_char('-')?;
    }
    // Zmij supplies shortest, correctly rounded digits in a stack buffer.
    // Its fixed notation includes exponent -5; Python switches at -4.
    // Python also pads single-digit scientific exponents with a zero.
    let mut buffer = zmij::Buffer::new();
    let text = buffer.format_finite(f.abs());
    if let Some((mantissa, exponent)) = text.split_once('e') {
        out.write_str(mantissa)?;
        out.write_char('e')?;
        if exponent.len() == 2 {
            out.write_str(&exponent[..1])?;
            out.write_char('0')?;
            out.write_str(&exponent[1..])
        } else {
            out.write_str(exponent)
        }
    } else if let Some(digits) = text.strip_prefix("0.0000") {
        out.write_str(&digits[..1])?;
        if digits.len() > 1 {
            out.write_char('.')?;
            out.write_str(&digits[1..])?;
        }
        out.write_str("e-05")
    } else {
        out.write_str(text)
    }
}

/// Fixed-capacity text for native scalar spellings. Appending complete
/// strings keeps the initialized prefix valid UTF-8 without unsafe code.
struct StackText<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> StackText<N> {
    fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).expect("complete UTF-8 fragments")
    }
}

impl<const N: usize> fmt::Write for StackText<N> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(text.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Room for [`small_bigint_decimal`]'s text: a sign and five base-`10**9`
/// digits.
pub(crate) const SMALL_DECIMAL: usize = 48;

/// [`bigint_decimal`] of a value of at most 128 bits (a product or sum of
/// machine ints, a nanosecond count, a 128-bit identifier), written into
/// `buf` with no allocation: the same fold, over arrays. `None` for a
/// wider value.
pub(crate) fn small_bigint_decimal<'a>(
    b: &BigInt,
    buf: &'a mut [u8; SMALL_DECIMAL],
) -> Option<&'a str> {
    let digits = b.magnitude().iter_u32_digits();
    if digits.len() > 4 {
        return None;
    }
    // (The magnitude as one 128-bit word, written by the integer
    // formatter two digits a step; the fold over nine-digit limbs cost
    // twenty instructions a digit.)
    let mut v = 0u128;
    for (k, d) in digits.enumerate() {
        v |= u128::from(d) << (32 * k);
    }
    let mut text = itoa::Buffer::new();
    let text = text.format(v).as_bytes();
    let mut at = buf.len() - text.len();
    buf[at..].copy_from_slice(text);
    if b.sign() == num_bigint::Sign::Minus {
        at -= 1;
        buf[at] = b'-';
    }
    // SAFETY: ASCII digits and a sign.
    Some(unsafe { std::str::from_utf8_unchecked(&buf[at..]) })
}

/// Exact native scalars have the same `str` and `repr`. Build their Python
/// string directly, avoiding an intermediate heap-allocated Rust String.
/// Subclasses and large integers retain their protocol and digit-limit paths.
pub(crate) fn native_scalar_repr(value: &Object) -> Option<Object> {
    Some(match value {
        Object::Int(value) => Object::Str(SharedStr::from(itoa::Buffer::new().format(*value))),
        Object::Float(value) => {
            let mut text = StackText::<32>::new();
            write_float_repr(&mut text, *value).expect("float text fits in 32 bytes");
            Object::Str(SharedStr::from(text.as_str()))
        }
        Object::Complex(value) => {
            let mut text = StackText::<64>::new();
            write_complex_repr(&mut text, value.real, value.imag)
                .expect("complex text fits in 64 bytes");
            Object::Str(SharedStr::from(text.as_str()))
        }
        Object::Bool(true) => Object::from_static("True"),
        Object::Bool(false) => Object::from_static("False"),
        Object::None => Object::from_static("None"),
        // (At most 39 digits: under any digit limit that can be set.)
        Object::Long(b) => {
            let mut buf = [0u8; SMALL_DECIMAL];
            Object::Str(SharedStr::from(small_bigint_decimal(b, &mut buf)?))
        }
        _ => return None,
    })
}

/// `repr`-shortest rendering of a single complex component. Unlike
/// `float`, CPython renders integer-valued complex components without a
/// trailing `.0` (e.g. `4j`, not `4.0j`), but otherwise uses the same
/// shortest/exponential rules.
pub(crate) fn complex_component_repr(p: f64) -> String {
    let mut text = StackText::<32>::new();
    write_float_repr(&mut text, p).expect("float text fits in 32 bytes");
    text.as_str()
        .strip_suffix(".0")
        .unwrap_or(text.as_str())
        .to_owned()
}

pub(crate) fn complex_repr(real: f64, imag: f64) -> String {
    let mut text = String::with_capacity(52);
    write_complex_repr(&mut text, real, imag).expect("writing to a String cannot fail");
    text
}

fn write_complex_repr(out: &mut impl fmt::Write, real: f64, imag: f64) -> fmt::Result {
    let mut im = StackText::<32>::new();
    write_float_repr(&mut im, imag)?;
    let im = im.as_str().strip_suffix(".0").unwrap_or(im.as_str());
    if real == 0.0 && real.is_sign_positive() {
        out.write_str(im)?;
        out.write_char('j')
    } else {
        // Insert the joining sign based on the *rendered* imaginary part,
        // not its raw sign bit: `-nan` keeps a set sign bit yet renders as
        // "nan" (no leading '-'), so CPython prints `(nan+nanj)`, and a
        // genuine negative like -2.0 renders "-2" and needs no extra '+'.
        let mut re = StackText::<32>::new();
        write_float_repr(&mut re, real)?;
        let re = re.as_str().strip_suffix(".0").unwrap_or(re.as_str());
        out.write_char('(')?;
        out.write_str(re)?;
        if !im.starts_with('-') {
            out.write_char('+')?;
        }
        out.write_str(im)?;
        out.write_str("j)")
    }
}

fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    memchr::memmem::find(haystack, needle).is_some()
}

/// `x in bytes` / `x in bytearray`: a byte value (int in
/// `range(0, 256)`, out-of-range is `ValueError`) or a bytes-like
/// needle. Anything else is the CPython `TypeError`.
fn bytes_membership(haystack: &[u8], item: &Object) -> Result<bool, RuntimeError> {
    let native = item.native_value();
    match native.as_ref().unwrap_or(item) {
        Object::Bool(v) => Ok(haystack.contains(&u8::from(*v))),
        Object::Int(i) => {
            if (0..=255).contains(i) {
                Ok(haystack.contains(&(*i as u8)))
            } else {
                Err(value_error("byte must be in range(0, 256)"))
            }
        }
        Object::Long(_) => Err(value_error("byte must be in range(0, 256)")),
        Object::Bytes(needle) => Ok(bytes_contains(haystack, needle)),
        Object::ByteArray(needle) => Ok(bytes_contains(haystack, &needle.borrow())),
        Object::MemoryView(mv) => Ok(bytes_contains(haystack, &mv.to_bytes())),
        inst @ Object::Instance(_) if crate::instance_method(inst, "__index__").is_some() => {
            let v = crate::builtins::coerce_index_i64(inst)?;
            if (0..=255).contains(&v) {
                Ok(haystack.contains(&(v as u8)))
            } else {
                Err(value_error("byte must be in range(0, 256)"))
            }
        }
        _ => match item.as_bytes_view() {
            Some(needle) => Ok(bytes_contains(haystack, &needle)),
            None => Err(type_error(format!(
                "a bytes-like object is required, not '{}'",
                item.type_name_owned()
            ))),
        },
    }
}

/// CPython's `Py_UNICODE_ISPRINTABLE`: every character is printable
/// except those in the "Other" (Cc, Cf, Cs, Co, Cn) and "Separator"
/// (Zl, Zp, Zs) general categories, with U+0020 (space) treated as
/// printable. Used by `repr(str)` (and `str.isprintable`).
/// `Py_UNICODE_ISPRINTABLE`, from the generated UCD 16.0.0 tables (the
/// `unicode_properties` crate tracks a newer UCD and drifts on newly
/// assigned code points).
/// The bytes a `str` repr can't copy as they stand: ASCII control
/// characters, DEL, the backslash and every byte past ASCII (the quote is
/// tested on its own).
static REPR_ATTENTION: [bool; 256] = {
    let mut t = [false; 256];
    let mut b = 0;
    while b < 256 {
        t[b] = b < 0x20 || b >= 0x7f || b == b'\\' as usize;
        b += 1;
    }
    t
};

pub(crate) fn char_is_printable(c: char) -> bool {
    crate::unicode_case::is_printable(c)
}

fn bytes_repr(b: &[u8]) -> String {
    bytes_repr_inner(b, true)
}

/// `smartquotes`: `bytes` repr only escapes the active quote character
/// (PyBytes_Repr with smartquotes=1); `bytearray`'s body always
/// backslash-escapes single quotes regardless of the chosen delimiter
/// (Objects/bytearrayobject.c `bytearray_repr`) — so
/// `repr(bytearray(b"'"))` is `bytearray(b"\'")`.
fn bytes_repr_inner(b: &[u8], smartquotes: bool) -> String {
    // CPython prefers single quotes, switching to double quotes when
    // the data contains a single quote but no double quote.
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::with_capacity(b.len() + 3);
    out.push('b');
    out.push(quote as char);
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            c if c == quote || (!smartquotes && c == b'\'') => {
                out.push('\\');
                out.push(c as char);
            }
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7E => out.push(c as char),
            _ => {
                out.push_str("\\x");
                push_hex_byte(&mut out, c);
            }
        }
    }
    out.push(quote as char);
    out
}

/// Render a native `set`/`frozenset` payload tagged with `type_name`,
/// reproducing CPython `set_repr`'s `Py_TYPE(so) != &PySet_Type` branch.
/// The `set.__repr__`/`frozenset.__repr__` slot wrappers use this so an
/// explicit `set.__repr__(subclass_instance)` (as in `class S(set): def
/// __repr__(self): return set.__repr__(self)`) still spells the subclass
/// name rather than the base `{…}` form. Returns `None` for non-set payloads.
pub(crate) fn set_repr_tagged(native: &Object, type_name: &str) -> Option<String> {
    match native {
        Object::Set(s) => Some(set_repr(
            &set_items(&s.borrow()),
            type_name,
            Rc::as_ptr(s).cast::<()>() as usize,
        )),
        Object::FrozenSet(s) => Some(set_repr(
            &set_items(s),
            type_name,
            Rc::as_ptr(s).cast::<()>() as usize,
        )),
        _ => None,
    }
}

/// Snapshot a set payload's elements as owned `Object`s. CPython's
/// `set_repr` first materialises the keys (`PySequence_List`) so the set's
/// own borrow is released before any element `__repr__` runs — an element
/// that mutates the set then can't panic the `RefCell`.
fn set_items(s: &SetData) -> Vec<Object> {
    s.iter().map(|k| k.0.clone()).collect()
}

/// Render a `set`/`frozenset`/subclass whose (already-snapshotted) elements
/// are `items`, tagged with `name` (the type's name). `id` is the payload's
/// identity for the recursive-`repr` guard, so a self-referential set renders
/// `name(...)` — exactly CPython `set_repr`'s `Py_ReprEnter` returning the
/// `"%s(...)"` marker keyed on `Py_TYPE(so)->tp_name`.
fn set_repr(items: &[Object], name: &str, id: usize) -> String {
    if !repr_enter(id) {
        return format!("{name}(...)");
    }
    if items.is_empty() {
        repr_leave();
        return format!("{name}()");
    }
    let mut out = String::new();
    let use_braces = name == "set";
    if !use_braces {
        out.push_str(name);
        out.push('(');
    }
    out.push('{');
    for (i, k) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&k.repr());
    }
    out.push('}');
    if !use_braces {
        out.push(')');
    }
    repr_leave();
    out
}

fn seq_cmp(a: &[Object], b: &[Object]) -> Result<Ordering, RuntimeError> {
    for (x, y) in a.iter().zip(b.iter()) {
        // CPython's sequence comparison first scans for the first *non-equal*
        // pair (identity-shortcut `==` via `PyObject_RichCompareBool`), and
        // only that pair is ordered with `<`. Identical-but-unorderable
        // elements therefore never see the ordering op: sorting
        // `[(Timestamp, "day"), (Timestamp, "floor")]` compares the two type
        // objects for equality only (pandas' `test_nat` builds exactly this).
        // The old `cmp`-first walk raised `'<' not supported` on the tie.
        if member_eq(x, y)? {
            continue;
        }
        return x.cmp(y);
    }
    Ok(a.len().cmp(&b.len()))
}

// ---------- factory helpers ----------

impl Object {
    pub fn from_str(s: impl AsRef<str>) -> Self {
        Object::Str(SharedStr::from(s.as_ref()))
    }

    /// The one-character `str` of the code point that starts at byte
    /// `at` of `s` and the bytes it takes, its lead `lead` (see
    /// [`str_cursor_step`]).
    #[inline(always)]
    pub(crate) fn char_at_lead(s: &str, at: usize, lead: u8) -> Option<(Self, usize)> {
        if lead < 0x80 {
            return Some((Object::Str(SharedStr::ascii_char(lead)), 1));
        }
        Self::char_at_wide_lead(s, at, lead)
    }

    /// [`Self::char_at_lead`] past ASCII, out of line.
    #[inline(never)]
    fn char_at_wide_lead(s: &str, at: usize, lead: u8) -> Option<(Self, usize)> {
        let bytes = s.as_bytes();
        // (A Latin-1 character, `0xC2` or `0xC3` and one continuation
        // byte: the shared table's string by its code point.)
        if lead & 0xFE == 0xC2 {
            let cp = usize::from(((lead & 3) << 6) | (*bytes.get(at + 1)? & 0x3F));
            return Some((
                Object::Str(crate::shared_value::small_table()[cp].clone()),
                2,
            ));
        }
        // (A wider one: its own bytes, one code point.)
        let width = utf8_width(lead);
        let text = s.get(at..at + width)?;
        Some((Object::Str(SharedStr::with_count(text, 1)), width))
    }

    /// A one-character `str`. Latin-1 characters come from a shared table
    /// (CPython caches the same 256), so iterating or indexing a string
    /// allocates nothing for them.
    #[inline]
    pub fn from_char(ch: char) -> Self {
        // (Latin-1 characters come out of `SharedStr::small`'s table; an
        // ASCII one is its table entry by index.)
        if ch.is_ascii() {
            return Object::Str(SharedStr::ascii_char(ch as u8));
        }
        if (ch as u32) < 0x100 {
            return Object::Str(crate::shared_value::small_table()[ch as usize].clone());
        }
        Object::Str(SharedStr::with_count(&*ch.encode_utf8(&mut [0; 4]), 1))
    }

    /// The characters of `s`, each a one-character `str` (what iterating
    /// the string yields), sized once: the ASCII ones are the shared
    /// table's entries taken a byte at a time, where collecting the
    /// decoder's output grew the vector three times for a dozen
    /// characters and decoded each (`list("hello world")` spent 900 of its
    /// 2,500 instructions there).
    pub fn str_chars(s: &str) -> Vec<Object> {
        let bytes = s.as_bytes();
        if bytes.is_ascii() {
            // (The table found once; the slice's known length sizes the
            // vector and spares each push its room check.)
            let table = crate::shared_value::small_table();
            return bytes
                .iter()
                .map(|&b| Object::Str(table[usize::from(b)].clone()))
                .collect();
        }
        let mut out = Vec::with_capacity(s.chars().count());
        out.extend(s.chars().map(Object::from_char));
        out
    }

    /// Build a `str` from a sequence of code points, each a Unicode scalar
    /// value *or* a lone surrogate (U+D800..U+DFFF). Canonicalises: if no lone
    /// surrogate is present the result is a normal [`Object::Str`] (so the
    /// common path keeps the compact `SharedStr` representation and ordinary
    /// `str` fast paths); only a genuinely surrogate-bearing string becomes an
    /// [`Object::WStr`]. This is the single chokepoint that preserves the
    /// "`WStr` always holds >= 1 surrogate" invariant.
    pub fn str_from_codepoints(cps: Vec<u32>) -> Self {
        if cps.iter().any(|&c| (0xD800..=0xDFFF).contains(&c)) {
            Object::WStr(SharedSlice::from(cps.into_boxed_slice()))
        } else {
            // No surrogates: every code point is a valid scalar value.
            let mut s = String::with_capacity(cps.len());
            for c in cps {
                // Safe: the surrogate range was just excluded, and code points
                // are produced by `char`-range-checked callers.
                if let Some(ch) = char::from_u32(c) {
                    s.push(ch);
                }
            }
            Object::Str(SharedStr::from(s.as_str()))
        }
    }

    /// Code points of a `str`/`WStr` as `u32`s (scalar values, plus lone
    /// surrogates for `WStr`). Returns `None` for non-string objects.
    pub fn str_codepoints(&self) -> Option<Vec<u32>> {
        match self {
            Object::Str(s) => Some(s.chars().map(|c| c as u32).collect()),
            Object::WStr(cps) => Some(cps.to_vec()),
            _ => None,
        }
    }

    /// True for either string representation (`str` or surrogate-bearing
    /// `WStr`). Use at "is this a str?" dispatch points so a `WStr` is treated
    /// as the `str` it is.
    pub fn is_str(&self) -> bool {
        matches!(self, Object::Str(_) | Object::WStr(_))
    }

    /// Identity-stable string: repeated calls with the same text return
    /// the *same* `SharedStr` allocation. Used where CPython exposes a
    /// stored string with stable identity — e.g. `cls.__name__`, which
    /// `inspect.classify_class_attrs` compares with `is`.
    pub fn interned_str(s: &str) -> Self {
        use crate::fasthash::FxHashSet;
        use std::sync::{Mutex, OnceLock};
        // The canonical string is also the key; don't duplicate its text.
        static TABLE: OnceLock<Mutex<FxHashSet<SharedStr>>> = OnceLock::new();
        let table = TABLE.get_or_init(|| Mutex::new(FxHashSet::default()));
        let mut t = table.lock().unwrap();
        if let Some(rc) = t.get(s) {
            return Object::Str(rc.clone());
        }
        let rc: SharedStr = SharedStr::from(s);
        t.insert(rc.clone());
        Object::Str(rc)
    }

    /// A `str` of a literal's text, shared per thread through a small
    /// direct-mapped cache keyed by the literal's address and length: code
    /// that builds keys from literals over and over (`os.stat`'s fields,
    /// attribute names) gets the same hash-caching string back instead of
    /// allocating and rehashing it. A collision just replaces the entry.
    pub fn from_static(s: &'static str) -> Self {
        const SLOTS: usize = 1024;
        type Slot = Option<((usize, usize), SharedStr)>;
        /// A thread's table, which an exiting thread leaves to the next
        /// (a literal's address and text are the process's, so an entry
        /// holds on any thread) instead of building and dropping its own.
        struct Statics(Option<Box<[Slot]>>);
        static POOL: std::sync::Mutex<Vec<Box<[Slot]>>> = std::sync::Mutex::new(Vec::new());
        impl Drop for Statics {
            fn drop(&mut self) {
                if let (Some(t), Ok(mut pool)) = (self.0.take(), POOL.lock()) {
                    if pool.len() < 4 {
                        pool.push(t);
                    }
                }
            }
        }
        thread_local! {
            // (Released under the GIL at its thread's exit: a table the
            // pool has no room for drops its strings.)
            static STATICS: crate::gil::ReleaseUnderGil<std::cell::RefCell<Statics>> =
                const { crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new(Statics(None))) };
        }
        // (One character is the shared table's; two ASCII ones, as
        // `unicodedata.category` answers, go through the table below,
        // where each allocated a fresh string.)
        if s.len() <= 2 {
            if let Some(small) = SharedStr::small(s) {
                return Object::Str(small);
            }
        }
        let key = (s.as_ptr() as usize, s.len());
        let ix = ((key.0 >> 3) ^ (key.0 >> 13) ^ key.1) & (SLOTS - 1);
        let hit = STATICS.try_with(|t| {
            let Ok(mut t) = t.try_borrow_mut() else {
                return SharedStr::from(s);
            };
            let table = t.0.get_or_insert_with(|| {
                POOL.lock()
                    .ok()
                    .and_then(|mut p| p.pop())
                    .unwrap_or_else(|| (0..SLOTS).map(|_| None).collect())
            });
            match &table[ix] {
                Some((k, v)) if *k == key => v.clone(),
                // (From `sys.intern`'s pool, as CPython interns its C code's
                // identifiers, so that the text keeps one identity through
                // replacements: `int.__module__ is str.__module__`, by
                // which a pickler in Python tells what it has written.)
                _ => {
                    let v = crate::stdlib::sys::intern_static(s);
                    table[ix] = Some((key, v.clone()));
                    v
                }
            }
        });
        Object::Str(hit.unwrap_or_else(|_| SharedStr::from(s)))
    }

    pub fn new_list(items: Vec<Object>) -> Self {
        crate::gc_trace::built(Object::List(Rc::new(RefCell::new(items))))
    }

    pub fn new_tuple(items: Vec<Object>) -> Self {
        if items.is_empty() {
            // CPython interns the empty tuple (`() is ()`);
            // `functools.update_wrapper` asserts identity on copied
            // `__type_params__` and similar empty-tuple attributes.
            thread_local! {
                // (Released under the GIL at its thread's exit, as any
                // other reference to it is.)
                static EMPTY_TUPLE: crate::gil::ReleaseUnderGil<crate::object::SharedTuple> =
                    crate::gil::ReleaseUnderGil::new(TupleStorage::from_array([]));
            }
            return Object::Tuple(EMPTY_TUPLE.with(|t| crate::object::SharedTuple::clone(t)));
        }
        Object::Tuple(TupleStorage::from_vec(items))
    }

    /// A tuple of `items`, moved into its storage without an intermediate
    /// vector (the empty tuple is the interned one).
    pub fn tuple_from_exact(items: impl ExactSizeIterator<Item = Object>) -> Self {
        if items.len() == 0 {
            return Self::new_tuple(Vec::new());
        }
        Object::Tuple(TupleStorage::from_exact_iter(items))
    }

    /// A tuple of clones of the objects `items` yields (a gather from a
    /// pool by index), each copied into its storage whole (the empty
    /// tuple is the interned one). `items` yields exactly its length.
    pub fn tuple_from_refs<'a>(items: impl ExactSizeIterator<Item = &'a Object>) -> Self {
        if items.len() == 0 {
            return Self::new_tuple(Vec::new());
        }
        Object::Tuple(TupleStorage::from_cloned_refs(items))
    }

    /// A tuple of clones of `items`, copied into its storage in one pass
    /// (the empty tuple is the interned one).
    pub fn tuple_from_slice(items: &[Object]) -> Self {
        if items.is_empty() {
            return Self::new_tuple(Vec::new());
        }
        Object::Tuple(TupleStorage::from_cloned_slice(items))
    }

    /// Build a fixed-size tuple directly in reference-counted storage,
    /// avoiding an intermediate vector allocation. Empty arrays retain
    /// the ordinary constructor's interned empty tuple.
    #[inline]
    pub fn new_tuple_array<const N: usize>(items: [Object; N]) -> Self {
        if N == 0 {
            return Self::new_tuple(Vec::new());
        }
        Object::Tuple(TupleStorage::from_array(items))
    }

    pub fn new_dict() -> Self {
        crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(DictData::default()))))
    }

    /// A new dictionary of `data`.
    pub fn new_dict_of(data: DictData) -> Self {
        crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(data))))
    }

    /// Build a fresh module value whose dict is empty.
    pub fn new_module(name: impl Into<String>, filename: Option<String>) -> Self {
        Object::Module(Rc::new(PyModule {
            name: name.into(),
            filename,
            dict: Rc::new(RefCell::new(DictData::default())),
        }))
    }

    pub fn new_set() -> Self {
        crate::gc_trace::built(Object::Set(Rc::new(RefCell::new(SetData::default()))))
    }

    pub fn new_set_from(iter: impl IntoIterator<Item = Object>) -> Self {
        let mut s = SetData::default();
        for v in iter {
            s.insert(DictKey(v));
        }
        crate::gc_trace::built(Object::Set(Rc::new(RefCell::new(s))))
    }

    pub fn new_frozenset_from(iter: impl IntoIterator<Item = Object>) -> Self {
        let mut s = SetData::default();
        for v in iter {
            s.insert(DictKey(v));
        }
        if s.is_empty() {
            // CPython serves a shared empty-frozenset singleton:
            // `frozenset() is frozenset()` and the compiled constant
            // `frozenset()` are the same object (test_ast
            // ConstantTests.test_singletons).
            static EMPTY: std::sync::OnceLock<Rc<FrozenSetObj>> = std::sync::OnceLock::new();
            return Object::FrozenSet(
                EMPTY
                    .get_or_init(|| Rc::new(FrozenSetObj::new(SetData::default())))
                    .clone(),
            );
        }
        Object::FrozenSet(Rc::new(FrozenSetObj::new(s)))
    }

    /// A `bytes` of `data`, copied once into its own allocation (a slice
    /// isn't gathered into a vector first).
    pub fn new_bytes(data: impl AsRef<[u8]>) -> Self {
        let v = data.as_ref();
        if v.is_empty() {
            // CPython caches the empty bytes object (`b"" is b""` across
            // compiles — test_ast ConstantTests.test_singletons).
            static EMPTY: std::sync::OnceLock<SharedSlice<u8>> = std::sync::OnceLock::new();
            return Object::Bytes(EMPTY.get_or_init(|| SharedSlice::from(&[][..])).clone());
        }
        if let [b] = v {
            // And each one-byte object (CPython's `characters` table:
            // `bytes([97]) is b"a"`), made once.
            static ONE: std::sync::OnceLock<Vec<SharedSlice<u8>>> = std::sync::OnceLock::new();
            let table =
                ONE.get_or_init(|| (0..=255u8).map(|b| SharedSlice::from(&[b][..])).collect());
            return Object::Bytes(table[usize::from(*b)].clone());
        }
        Object::Bytes(SharedSlice::from(v))
    }

    /// The `bytes` that a call reads: `read` writes at most `room` bytes at the
    /// pointer it is given and says how many. When it fills the room (a
    /// message of a known length, a file's next block), the bytes stay where
    /// they were written; a shorter result is copied out.
    pub(crate) fn bytes_read_with<E>(
        room: usize,
        read: impl FnOnce(*mut u8) -> Result<usize, E>,
    ) -> Result<Self, E> {
        let mut got = Ok(0);
        // SAFETY: `read` initializes the first `got` bytes. When that isn't
        // all of them, only those are read before the slice goes.
        let whole = unsafe { SharedSlice::<u8>::build_uninit(room, |dst| got = read(dst)) };
        let got = got?.min(room);
        if got == room && got > 1 {
            return Ok(Object::Bytes(whole));
        }
        Ok(Self::new_bytes(&whole[..got]))
    }

    /// The `bytes` of `head` followed by `tail`, each copied once into the
    /// result's allocation.
    pub fn bytes_concat(head: &[u8], tail: &[u8]) -> Self {
        let len = head.len() + tail.len();
        if len == 0 {
            return Self::new_bytes([]);
        }
        // SAFETY: the two copies initialize all `len` bytes.
        Object::Bytes(unsafe {
            SharedSlice::build_uninit(len, |dst| {
                std::ptr::copy_nonoverlapping(head.as_ptr(), dst, head.len());
                std::ptr::copy_nonoverlapping(tail.as_ptr(), dst.add(head.len()), tail.len());
            })
        })
    }

    pub fn new_bytearray(data: impl Into<Vec<u8>>) -> Self {
        Object::ByteArray(Rc::new(RefCell::new(data.into())))
    }

    /// Construct an integer object from a `BigInt`. Auto-demotes to
    /// `Object::Int(i64)` when the value fits, preserving the
    /// small-int fast path.
    pub fn int_from_bigint(b: BigInt) -> Self {
        match b.to_i64() {
            Some(v) => Object::Int(v),
            None => Object::Long(Rc::new(b)),
        }
    }

    /// Construct an integer from an i128, promoting to `Long` when
    /// the value doesn't fit in `i64`.
    pub fn int_from_i128(v: i128) -> Self {
        if let Ok(small) = i64::try_from(v) {
            Object::Int(small)
        } else {
            Object::Long(Rc::new(BigInt::from(v)))
        }
    }

    /// Construct a complex number.
    pub fn new_complex(real: f64, imag: f64) -> Self {
        Object::Complex(Rc::new(PyComplex::new(real, imag)))
    }

    /// View this object as a `BigInt`, treating `Bool`/`Int`/`Long`
    /// uniformly. Returns `None` for any other type.
    pub fn as_bigint(&self) -> Option<BigInt> {
        match self {
            Object::Bool(b) => Some(BigInt::from(i64::from(*b))),
            Object::Int(i) => Some(BigInt::from(*i)),
            Object::Long(b) => Some((**b).clone()),
            _ => None,
        }
    }

    /// View this object as `i64`, succeeding only when the value
    /// genuinely fits in 64 bits. Returns `None` for `Long`s that
    /// don't fit, and for non-integer types.
    /// For an instance of a subclass of a primitive built-in
    /// (`int`, `str`, …) return a clone of the underlying value the
    /// instance wraps; `None` for everything else. The wrapped value
    /// is always itself a primitive (never another `Instance`), so
    /// callers can recurse exactly once.
    #[inline]
    pub fn native_value(&self) -> Option<Object> {
        match self {
            Object::Instance(inst) => inst.native.get().cloned(),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Object::Bool(b) => Some(i64::from(*b)),
            Object::Int(i) => Some(*i),
            Object::Long(b) => b.to_i64(),
            Object::Instance(inst) => inst.native.get().and_then(Object::as_i64),
            _ => None,
        }
    }

    /// View this object as a non-negative `usize`, returning `None`
    /// for negative or out-of-range values.
    pub fn as_usize(&self) -> Option<usize> {
        match self {
            Object::Bool(b) => Some(usize::from(*b)),
            Object::Int(i) if *i >= 0 => usize::try_from(*i).ok(),
            Object::Long(b) if !b.is_negative() => b.to_usize(),
            Object::Instance(inst) => inst.native.get().and_then(Object::as_usize),
            _ => None,
        }
    }

    /// Test whether this object is `int`-flavoured (Bool, Int, or
    /// Long). Useful in the VM where the slot machinery treats all
    /// three uniformly.
    pub fn is_int_like(&self) -> bool {
        matches!(self, Object::Bool(_) | Object::Int(_) | Object::Long(_))
    }

    /// View this object as `f64`, with float / int / bool / long all
    /// converting losslessly-where-possible.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Object::Bool(b) => Some(f64::from(i32::from(*b))),
            Object::Int(i) => Some(*i as f64),
            Object::Long(b) => b.to_f64(),
            Object::Float(f) => Some(*f),
            _ => None,
        }
    }

    /// View as `(real, imag)`. Includes int → real promotion.
    pub fn as_complex(&self) -> Option<(f64, f64)> {
        match self {
            Object::Complex(c) => Some((c.real, c.imag)),
            other => other.as_f64().map(|r| (r, 0.0)),
        }
    }

    /// `f` on this value's bytes where they are (a `bytes`, a `bytearray`,
    /// a contiguous `memoryview`; any other view's are gathered first), or
    /// `None` for any other type. The buffer is borrowed while `f` runs:
    /// it must not run Python code or touch the buffer's owner. (A caller
    /// that needs a few bytes of a large buffer shouldn't pay for a copy of
    /// all of it, which is what [`Self::as_bytes_view`] makes.)
    /// For a `memoryview`, CPython's errors for a buffer taken as one
    /// contiguous run (`PyBUF_SIMPLE`, as `zlib` and `hashlib` take one):
    /// a released view's `ValueError`, a strided view's `BufferError`.
    /// `Ok` for anything else.
    pub fn check_simple_buffer(&self) -> Result<(), crate::RuntimeError> {
        if let Object::MemoryView(mv) = self {
            if mv.released.get() {
                return Err(crate::error::value_error(
                    "operation forbidden on released memoryview object",
                ));
            }
            if !mv.is_c_contiguous() {
                return Err(crate::error::buffer_error(
                    "memoryview: underlying buffer is not C-contiguous",
                ));
            }
        }
        Ok(())
    }

    pub fn with_bytes_view<R>(&self, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        match self {
            Object::Bytes(b) => Some(f(b)),
            Object::ByteArray(b) => Some(f(&b.borrow())),
            Object::MemoryView(mv) => Some(mv.with_bytes(f)),
            _ => self.exported_view().map(|mv| mv.with_bytes(f)),
        }
    }

    /// A view of what an instance exports as its buffer (an `mmap`, an
    /// `array`, a `ctypes` structure, a class with `__buffer__`, or a
    /// subclass of a bytes type). `None` for any other value, or if the
    /// export fails.
    #[cold]
    #[inline(never)]
    pub(crate) fn exported_view(&self) -> Option<Rc<PyMemoryView>> {
        if !matches!(self, Object::Instance(_)) {
            return None;
        }
        let ptr = crate::vm_singletons::current_interpreter_ptr()?;
        // SAFETY: published by an enclosing VM frame still live on this
        // thread; the GIL keeps the access exclusive.
        let interp = unsafe { &mut *ptr };
        let globals = interp.builtins_dict();
        match interp.memoryview_from_object_and_flags(self, 0, &globals) {
            Ok(Some(Object::MemoryView(mv))) => Some(mv),
            // (An `mmap`, or an extension's object: no Python hook.)
            Ok(None) => match crate::builtins::b_memoryview(std::slice::from_ref(self)) {
                Ok(Object::MemoryView(mv)) => Some(mv),
                _ => None,
            },
            _ => None,
        }
    }

    /// This value's bytes for a caller that only reads them: a `bytes`
    /// object's own, borrowed; a copy of a `bytearray`'s or a
    /// `memoryview`'s (which can change, or be borrowed, while the caller
    /// works), or of what else exports a buffer. `None` for any other type.
    pub fn bytes_cow(&self) -> Option<std::borrow::Cow<'_, [u8]>> {
        match self {
            Object::Bytes(b) => Some(std::borrow::Cow::Borrowed(&b[..])),
            Object::ByteArray(b) => Some(std::borrow::Cow::Owned(b.borrow().clone())),
            Object::MemoryView(mv) => Some(std::borrow::Cow::Owned(mv.to_bytes())),
            _ => self.as_bytes_view().map(std::borrow::Cow::Owned),
        }
    }

    /// Try to view this value as bytes (works for `bytes`, `bytearray`,
    /// contiguous `memoryview`, and whatever exports a buffer). Returns
    /// `None` for any other type.
    pub fn as_bytes_view(&self) -> Option<Vec<u8>> {
        match self {
            Object::Bytes(b) => Some(b.to_vec()),
            Object::ByteArray(b) => Some(b.borrow().clone()),
            Object::MemoryView(mv) => Some(mv.to_bytes()),
            _ => self.exported_view().map(|mv| mv.to_bytes()),
        }
    }
}

// Every payload is one word or smaller, so a value is a tag and a word.
const _: () = assert!(std::mem::size_of::<Object>() == 16);
const _: () = assert!(std::mem::size_of::<Option<Object>>() == 16);

/// A container item's repr appended to `out`: an `int`, `bool` or `None`
/// written in place, anything else through its own [`Object::repr`].
fn push_item_repr(out: &mut String, x: &Object) {
    match x {
        Object::Int(i) => {
            let mut buf = [0u8; 20];
            let mut at = buf.len();
            let mut n = i.unsigned_abs();
            loop {
                at -= 1;
                buf[at] = b'0' + (n % 10) as u8;
                n /= 10;
                if n == 0 {
                    break;
                }
            }
            if *i < 0 {
                out.push('-');
            }
            // SAFETY: the digits are ASCII.
            out.push_str(unsafe { std::str::from_utf8_unchecked(&buf[at..]) });
        }
        Object::Bool(b) => out.push_str(if *b { "True" } else { "False" }),
        Object::None => out.push_str("None"),
        // Printable ASCII with no quote or backslash: single-quoted as is.
        Object::Str(t)
            if t.as_bytes()
                .iter()
                .all(|&c| (0x20..0x7f).contains(&c) && c != b'\'' && c != b'\\') =>
        {
            out.push('\'');
            out.push_str(t);
            out.push('\'');
        }
        _ => out.push_str(&x.repr()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn atomic_tags_are_gc_atomic() {
        use super::{Object, ATOMIC_TAGS};
        let below = [
            Object::None,
            Object::Bool(true),
            Object::Int(1),
            Object::Float(1.0),
            Object::Long(crate::Rc::new(num_bigint::BigInt::from(1) << 80)),
            Object::from_str("s"),
        ];
        for o in &below {
            assert!(o.tag() < ATOMIC_TAGS && o.is_gc_atomic());
        }
        assert_eq!(Object::from_str("s").tag(), ATOMIC_TAGS - 2);
        assert_eq!(Object::new_tuple(vec![Object::Int(1)]).tag(), ATOMIC_TAGS);
    }

    #[test]
    fn int_hash_folds_like_the_modulus() {
        let reference = |n: i64| -> i64 {
            let m = (1u128 << 61) - 1;
            let mut x = (i128::from(n).unsigned_abs() % m) as i64;
            if n < 0 {
                x = -x;
            }
            if x == -1 {
                -2
            } else {
                x
            }
        };
        let p = (1i64 << 61) - 1;
        let mut cases = vec![0, 1, -1, -2, 2, i64::MAX, i64::MIN, i64::MIN + 1];
        for base in [p, 2 * p, 3 * p, 1 << 61, 1 << 62, i64::MAX] {
            for d in -3..=3 {
                cases.push(base.wrapping_add(d));
                cases.push(base.wrapping_add(d).wrapping_neg());
            }
        }
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..10_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            cases.push(x as i64);
        }
        for n in cases {
            assert_eq!(super::py_hash_long_i64(n), reference(n), "hash({n})");
        }
    }

    #[test]
    fn clone_counts_every_layout() {
        let _gil = crate::gil::hold_gil();
        use crate::object::Object;
        let tags = [
            (Object::None, 0),
            (Object::Unbound, 1),
            (Object::Bool(true), 2),
            (Object::Int(7), 3),
            (Object::Float(1.5), 4),
            (Object::from_str("a fresh string"), 7),
            (Object::new_tuple(vec![Object::Int(1), Object::None]), 9),
            (Object::new_bytes(vec![1, 2, 3]), 27),
            (Object::new_list(vec![Object::Int(1)]), 10),
            (Object::new_dict(), 11),
            (
                Object::int_from_bigint(num_bigint::BigInt::from(1u8) << 100),
                5,
            ),
        ];
        for (v, tag) in &tags {
            assert_eq!(v.tag(), *tag);
        }
        let count = |v: &Object| -> usize {
            match v {
                Object::Str(s) => SharedStr::strong_count(s),
                Object::Tuple(t) => ThinArc::strong_count(t),
                Object::Bytes(b) => ThinArc::strong_count(b),
                Object::List(l) => Rc::strong_count(l),
                Object::Dict(d) => Rc::strong_count(d),
                Object::Long(b) => Rc::strong_count(b),
                _ => 0,
            }
        };
        for (v, _) in &tags {
            let before = count(v);
            let c = v.clone();
            assert!(c.is_same(v) || before == 0);
            if before != 0 {
                assert_eq!(count(v), before + 1);
                drop(c);
                assert_eq!(count(v), before);
            }
        }
    }

    use super::*;

    #[test]
    fn small_int_range_collection_preserves_boundary_values() {
        let _gil = crate::gil::hold_gil();
        for (start, stop, step, expected) in [
            (i64::MAX, i64::MIN, i64::MIN, vec![i64::MAX, -1]),
            (
                i64::MIN,
                i64::MAX,
                i64::MAX,
                vec![i64::MIN, -1, i64::MAX - 1],
            ),
            (9, 2, 3, vec![]),
            (2, 9, -3, vec![]),
            (11, -1, -3, vec![11, 8, 5, 2]),
        ] {
            let range = Object::Range(Rc::new(Range::new(start.into(), stop.into(), step.into())));
            let result = collect_small_int_range(&range).unwrap().unwrap();
            let ints: Vec<_> = result
                .iter()
                .map(|value| match value {
                    Object::Int(n) => *n,
                    _ => panic!("range value left the inline integer lane"),
                })
                .collect();
            assert_eq!(ints, expected);
        }
        let wide = Object::Range(Rc::new(Range::new(i64::MAX.into(), i128::MAX, 1)));
        assert!(collect_small_int_range(&wide).is_none());
        let huge = BigInt::from(1) << 200;
        let big = Object::Range(Rc::new(Range::from_bigints(
            huge,
            BigInt::from(1) << 201,
            BigInt::from(1),
        )));
        assert!(collect_small_int_range(&big).is_none());
        let iterator = Object::Iter(Rc::new(RefCell::new(PyIterator::Range {
            current: 0,
            stop: 5,
            step: 1,
        })));
        assert!(collect_small_int_range(&iterator).is_none());
    }

    #[test]
    fn small_int_range_collection_rejects_impossible_capacities() {
        let _gil = crate::gil::hold_gil();
        // Neither case can attempt a large allocation: the first fails
        // length conversion, and the second exceeds Vec's layout limit.
        for (range, expected) in [
            (
                Range::new(i64::MIN.into(), i64::MAX.into(), 1),
                "OverflowError",
            ),
            (Range::new(0, isize::MAX as i128, 1), "MemoryError"),
        ] {
            let result = collect_small_int_range(&Object::Range(Rc::new(range))).unwrap();
            match result {
                Err(RuntimeError::PyException(error)) => assert_eq!(error.type_name(), expected),
                other => panic!("expected {expected}, got {other:?}"),
            }
        }
    }

    #[test]
    fn empty_tuple_arrays_use_the_interned_tuple() {
        let empty = Object::new_tuple(Vec::new());
        assert!(Object::new_tuple_array([]).is_same(&empty));
    }

    #[test]
    fn tuple_arrays_preserve_order_identity_and_ownership() {
        let text: SharedStr = SharedStr::from("owned by the tuple");
        let weak = SharedStr::downgrade(&text);
        let tuple =
            Object::new_tuple_array([Object::Str(text.clone()), Object::Int(-7), Object::None]);
        let Object::Tuple(items) = &tuple else {
            unreachable!()
        };
        assert!(matches!(
            &items[..],
            [Object::Str(_), Object::Int(-7), Object::None]
        ));
        assert!(items[0].is_same(&Object::Str(text.clone())));
        drop(text);
        assert!(weak.upgrade().is_some());
        drop(tuple);
        assert!(weak.upgrade().is_none());
    }

    /// `hash(b"...")` under `PYTHONHASHSEED=0` on CPython 3.13 (an all-zero
    /// siphash13 key), one value per tail length 0..=7 plus two multi-chunk
    /// inputs, so every branch of the fixed-width tail assembly is pinned
    /// bit-for-bit against the reference implementation.
    #[test]
    fn siphash13_tail_lengths_match_cpython() {
        let pinned: [(&[u8], u64); 9] = [
            (b"a", 4_644_417_185_603_328_019),
            (b"ab", 6_148_830_537_548_944_441),
            (b"abc", 13_851_880_170_939_887_858),
            (b"abcd", 16_416_137_402_921_954_953),
            (b"abcde", 2_674_923_165_546_153_122),
            (b"abcdef", 7_070_790_388_344_807_208),
            (b"abcdefg", 7_904_145_750_247_929_094),
            (b"abcdefgh", 4_574_395_652_268_504_554),
            (b"abcdefghijk", 1_450_545_860_578_130_900),
        ];
        for (data, want) in pinned.iter() {
            assert_eq!(siphash13(0, 0, data), *want, "{data:?}");
        }
    }

    #[test]
    fn truthiness_matches_python_basics() {
        let _gil = crate::gil::hold_gil();
        assert!(!Object::None.is_truthy());
        assert!(!Object::Bool(false).is_truthy());
        assert!(Object::Bool(true).is_truthy());
        assert!(!Object::Int(0).is_truthy());
        assert!(Object::Int(1).is_truthy());
        assert!(!Object::Float(0.0).is_truthy());
        // NaN is truthy in Python: bool(float('nan')) is True.
        assert!(Object::Float(f64::NAN).is_truthy());
        assert!(Object::Float(1.5).is_truthy());
        assert!(!Object::from_str("").is_truthy());
        assert!(Object::from_str("x").is_truthy());
        assert!(!Object::new_list(vec![]).is_truthy());
        assert!(Object::new_list(vec![Object::Int(1)]).is_truthy());
    }

    #[test]
    fn equality_handles_numeric_coercion() {
        assert!(Object::Int(1).eq_value(&Object::Bool(true)));
        assert!(Object::Float(1.0).eq_value(&Object::Int(1)));
        assert!(!Object::Int(1).eq_value(&Object::Int(2)));
    }

    #[test]
    fn identity_of_same_list_handle() {
        let _gil = crate::gil::hold_gil();
        let a = Object::new_list(vec![Object::Int(1)]);
        let b = a.clone();
        let c = Object::new_list(vec![Object::Int(1)]);
        assert!(a.is_same(&b));
        assert!(!a.is_same(&c));
    }

    #[test]
    fn list_iter_yields_elements_in_order() {
        let _gil = crate::gil::hold_gil();
        let lst = Object::new_list(vec![Object::Int(1), Object::Int(2), Object::Int(3)]);
        let mut it = lst.make_iter().expect("iter");
        let a = it.next_value().and_then(|x| match x {
            Object::Int(i) => Some(i),
            _ => None,
        });
        let b = it.next_value().and_then(|x| match x {
            Object::Int(i) => Some(i),
            _ => None,
        });
        let c = it.next_value().and_then(|x| match x {
            Object::Int(i) => Some(i),
            _ => None,
        });
        let d = it.next_value();
        assert_eq!(a, Some(1));
        assert_eq!(b, Some(2));
        assert_eq!(c, Some(3));
        assert!(d.is_none());
    }
}
