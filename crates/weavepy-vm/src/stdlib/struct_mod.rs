//! `_struct` — binary packing / unpacking (RFC 0019).
//!
//! Implements the full CPython `struct` module surface:
//!
//! * Format strings with the `<>=!@` byte-order/alignment prefix and
//!   the per-character type table (`bBhHiIlLqQfdcs?eExNn` plus the
//!   pointer character `P`).
//! * `pack`, `unpack`, `pack_into`, `unpack_from`, `iter_unpack`,
//!   `calcsize`.
//! * `Struct` class (precompiled format) with `pack`,
//!   `unpack`, `pack_into`, `unpack_from`, `iter_unpack`,
//!   `format`, `size`.
//! * `error` class (alias of `struct.error`, an `Exception`
//!   subclass).
//!
//! Frozen `python/struct.py` re-exports this surface as the
//! public `struct` module so user code can `from struct import
//! pack`. The frozen wrapper also exposes the `Struct.__init__`
//! glue that calls `_struct.compile(...)` and stashes the result
//! on the instance.

use crate::sync::Rc;
use crate::sync::RefCell;

use byteorder::{BigEndian, ByteOrder, LittleEndian, NativeEndian};

use crate::error::{overflow_error, type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};

/// Upper bound on a computed struct size, mirroring CPython's
/// `PY_SSIZE_T_MAX` guard in `_struct` (`prepare_s`). Beyond this we
/// raise `struct.error: total struct size too long` rather than letting
/// the repeat-count arithmetic overflow and panic the `Vec` allocator.
const MAX_STRUCT_SIZE: usize = isize::MAX as usize;

/// Format-string byte-order prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endian {
    /// `@` — native order, native size, native alignment.
    Native,
    /// `=` — native order, standard size, no alignment.
    Standard,
    /// `<` — little-endian, standard size, no alignment.
    Little,
    /// `>` / `!` — big-endian, standard size, no alignment.
    Big,
}

/// One field in a parsed format string.
#[derive(Debug, Clone, Copy)]
struct Field {
    /// CPython format character (e.g. `b`, `H`, `s`).
    code: char,
    /// Repeat count. For `s`/`p` this is a string length; for the
    /// other codes it's a multiplier.
    count: usize,
}

/// Unpack one element's worth of `fmt` from `buf` (which must be
/// exactly `calcsize(fmt)` bytes). Used by memoryview's rich
/// comparison, which unpacks elements per each view's full
/// struct-syntax format and compares the *values* (CPython
/// `memory_richcompare` → `struct_get_unpacker`, RFC 0066 WS1).
pub(crate) fn unpack_element(fmt: &str, buf: &[u8]) -> Result<Vec<Object>, RuntimeError> {
    let cf = CompiledFormat::parse(fmt)?;
    if buf.len() != cf.size {
        return Err(struct_error(format!(
            "unpack requires a buffer of {} bytes",
            cf.size
        )));
    }
    cf.unpack(buf)
}

/// A pre-compiled format string ready for repeated pack/unpack.
#[derive(Debug, Clone)]
struct CompiledFormat {
    endian: Endian,
    fields: Vec<Field>,
    size: usize,
    /// How many values an unpack yields (padding none, a string one).
    values: usize,
}

impl CompiledFormat {
    /// Parse a CPython-shaped format string.
    fn parse(fmt: &str) -> Result<Self, RuntimeError> {
        // CPython treats the format as a C string, so an embedded NUL
        // terminates it early and is reported up front
        // (test_struct.test_issue35714), rather than falling through to
        // the generic "bad char" diagnostic.
        if fmt.contains('\0') {
            return Err(struct_error("embedded null character"));
        }
        let mut chars = fmt.chars().peekable();
        let endian = match chars.peek() {
            Some('@') => {
                chars.next();
                Endian::Native
            }
            Some('=') => {
                chars.next();
                Endian::Standard
            }
            Some('<') => {
                chars.next();
                Endian::Little
            }
            Some('>') | Some('!') => {
                chars.next();
                Endian::Big
            }
            _ => Endian::Native,
        };
        let mut fields = Vec::new();
        let mut size = 0usize;
        while let Some(&c) = chars.peek() {
            if c.is_ascii_whitespace() {
                chars.next();
                continue;
            }
            // Optional repeat count.
            let mut n: usize = 0;
            let mut had_count = false;
            while let Some(&d) = chars.peek() {
                if let Some(digit) = d.to_digit(10) {
                    n = n
                        .checked_mul(10)
                        .and_then(|v| v.checked_add(digit as usize))
                        .ok_or_else(|| value_error("repeat count overflow"))?;
                    chars.next();
                    had_count = true;
                } else {
                    break;
                }
            }
            let code = chars
                .next()
                .ok_or_else(|| value_error("repeat count without format code"))?;
            if !had_count {
                n = 1;
            }
            // Treat 'x' (pad byte) and the other CPython codes
            // uniformly. Sanity-check the code itself.
            let unit = element_size(code, endian)?;
            // For 's' / 'p' the count is the byte count of the string;
            // each field is a single value but consumes `n` bytes.
            // Use checked arithmetic so a pathological repeat count
            // (e.g. `struct.calcsize('999999999999s')`) raises CPython's
            // `struct.error: total struct size too long` instead of
            // overflowing and panicking the `Vec` allocator.
            let bytes = unit
                .checked_mul(n)
                .filter(|b| *b <= MAX_STRUCT_SIZE)
                .ok_or_else(|| struct_error("total struct size too long"))?;
            // Native alignment: pad to alignment if @ mode.
            if endian == Endian::Native {
                let align = native_align(code);
                if align > 1 {
                    let pad = (align - (size % align)) % align;
                    size += pad;
                    if pad > 0 {
                        fields.push(Field {
                            code: 'x',
                            count: pad,
                        });
                    }
                }
            }
            fields.push(Field { code, count: n });
            size = size
                .checked_add(bytes)
                .filter(|s| *s <= MAX_STRUCT_SIZE)
                .ok_or_else(|| struct_error("total struct size too long"))?;
        }
        let values = fields
            .iter()
            .map(|f| match f.code {
                'x' => 0,
                's' | 'p' => 1,
                _ => f.count,
            })
            .sum();
        Ok(Self {
            endian,
            fields,
            size,
            values,
        })
    }

    fn pack(&self, values: &[Object]) -> Result<Vec<u8>, RuntimeError> {
        let needed_args: usize = self
            .fields
            .iter()
            .map(|f| match f.code {
                'x' => 0,
                's' | 'p' => 1,
                _ => f.count,
            })
            .sum();
        if values.len() != needed_args {
            return Err(struct_error(format!(
                "pack expected {} items for packing (got {})",
                needed_args,
                values.len()
            )));
        }
        // Cap the up-front reservation: `self.size` is already bounded by
        // `MAX_STRUCT_SIZE`, but a multi-gigabyte format shouldn't pre-
        // allocate everything at once — let the buffer grow as we write.
        let mut out = Vec::with_capacity(self.size.min(1 << 20));
        let mut idx = 0usize;
        for f in &self.fields {
            match f.code {
                'x' => {
                    out.extend(std::iter::repeat_n(0u8, f.count));
                }
                's' => {
                    let v = &values[idx];
                    idx += 1;
                    // The data's first `count` bytes, zero-padded to `count`,
                    // written straight from the operand.
                    let mut put = |data: &[u8]| {
                        let take = data.len().min(f.count);
                        out.extend_from_slice(&data[..take]);
                        out.resize(out.len() + (f.count - take), 0);
                    };
                    match &crate::plain_args::plain(v) {
                        Object::Bytes(b) => put(b),
                        Object::ByteArray(b) => put(&b.borrow()),
                        Object::Str(s) => put(s.as_bytes()),
                        _ => {
                            return Err(struct_error(
                                "argument for 's' must be a bytes-like or str".to_owned(),
                            ))
                        }
                    }
                }
                'p' => {
                    // Pascal-style: first byte is length, up to count-1 bytes follow.
                    let v = &values[idx];
                    idx += 1;
                    let data = match v {
                        Object::Bytes(b) => b.to_vec(),
                        Object::ByteArray(b) => b.borrow().clone(),
                        Object::Str(s) => s.as_bytes().to_vec(),
                        _ => {
                            return Err(struct_error(
                                "argument for 'p' must be a bytes-like or str".to_owned(),
                            ))
                        }
                    };
                    let mut buf = vec![0u8; f.count];
                    if f.count > 0 {
                        // CPython copies up to `count - 1` data bytes, but the
                        // leading length byte saturates at 255 (the most a
                        // single byte can encode). For e.g. `1000p` of 1000
                        // bytes the buffer holds 999 data bytes yet the length
                        // prefix reads 255 (test_struct.test_p_code).
                        let copy = data.len().min(f.count - 1);
                        buf[0] = copy.min(255) as u8;
                        if copy > 0 {
                            buf[1..=copy].copy_from_slice(&data[..copy]);
                        }
                    }
                    out.extend_from_slice(&buf);
                }
                code => {
                    for _ in 0..f.count {
                        let v = &values[idx];
                        idx += 1;
                        if !encode_plain(code, self.endian, v, &mut out) {
                            encode_one(code, self.endian, v, &mut out)?;
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn unpack(&self, buf: &[u8]) -> Result<Vec<Object>, RuntimeError> {
        if buf.len() != self.size {
            return Err(struct_error(format!(
                "unpack requires a buffer of {} bytes",
                self.size
            )));
        }
        self.unpack_from_offset(buf, 0).map(|(v, _)| v)
    }

    /// [`Self::unpack`] as a tuple (see [`Self::unpack_tuple_at`]).
    fn unpack_tuple(&self, buf: &[u8]) -> Result<Object, RuntimeError> {
        if buf.len() != self.size {
            return Err(struct_error(format!(
                "unpack requires a buffer of {} bytes",
                self.size
            )));
        }
        self.unpack_tuple_at(buf, 0)
    }

    fn iter_unpack(&self, buf: &[u8]) -> Result<Vec<Vec<Object>>, RuntimeError> {
        if !buf.len().is_multiple_of(self.size) {
            return Err(struct_error(format!(
                "iterative unpacking requires a buffer of a multiple of {} bytes",
                self.size
            )));
        }
        let mut out = Vec::with_capacity(buf.len() / self.size.max(1));
        let mut offset = 0;
        while offset < buf.len() {
            let (vals, consumed) = self.unpack_from_offset(buf, offset)?;
            out.push(vals);
            offset += consumed;
        }
        Ok(out)
    }

    fn unpack_from_offset(
        &self,
        buf: &[u8],
        start: usize,
    ) -> Result<(Vec<Object>, usize), RuntimeError> {
        let mut out = Vec::with_capacity(self.values);
        let mut pos = start;
        for f in &self.fields {
            let at = pos;
            match f.code {
                'x' => {
                    pos += f.count;
                }
                's' => {
                    let bytes = &buf[pos..pos + f.count];
                    out.push(Object::new_bytes(bytes));
                    pos += f.count;
                }
                'p' => {
                    if f.count == 0 {
                        out.push(Object::new_bytes(Vec::new()));
                        continue;
                    }
                    let len = buf[pos] as usize;
                    let take = len.min(f.count - 1);
                    let bytes = &buf[pos + 1..pos + 1 + take];
                    out.push(Object::new_bytes(bytes));
                    pos += f.count;
                }
                // (A tar header's checksum reads 504 bytes twice.)
                'B' => {
                    let bytes = &buf[pos..pos + f.count];
                    out.extend(bytes.iter().map(|&b| Object::Int(i64::from(b))));
                    pos += f.count;
                }
                'b' => {
                    let bytes = &buf[pos..pos + f.count];
                    out.extend(bytes.iter().map(|&b| Object::Int(i64::from(b as i8))));
                    pos += f.count;
                }
                code => {
                    // A run of one common code, with the code known to the
                    // loop.
                    if f.count > 2 {
                        let run = &buf[pos..];
                        let e = self.endian;
                        pos += match code {
                            'H' => decode_run::<'H'>(run, e, f.count, &mut out),
                            'h' => decode_run::<'h'>(run, e, f.count, &mut out),
                            'I' => decode_run::<'I'>(run, e, f.count, &mut out),
                            'i' => decode_run::<'i'>(run, e, f.count, &mut out),
                            'q' => decode_run::<'q'>(run, e, f.count, &mut out),
                            'd' => decode_run::<'d'>(run, e, f.count, &mut out),
                            'f' => decode_run::<'f'>(run, e, f.count, &mut out),
                            _ => 0,
                        };
                        if pos != at {
                            continue;
                        }
                    }
                    for _ in 0..f.count {
                        let rest = &buf[pos..];
                        let (val, consumed) = match decode_plain(code, self.endian, rest) {
                            Some(plain) => plain,
                            None => decode_one(code, self.endian, rest)?,
                        };
                        pos += consumed;
                        out.push(val);
                    }
                }
            }
        }
        Ok((out, pos - start))
    }

    /// [`Self::unpack_from_offset`]'s values as a tuple: one or two
    /// numbers of a single field built in place, with no list between.
    fn unpack_tuple_at(&self, buf: &[u8], start: usize) -> Result<Object, RuntimeError> {
        if let [f] = self.fields.as_slice() {
            if !matches!(f.code, 'x' | 's' | 'p') && matches!(f.count, 1 | 2) {
                let read = |at: usize| match decode_plain(f.code, self.endian, &buf[at..]) {
                    Some(plain) => Ok(plain),
                    None => decode_one(f.code, self.endian, &buf[at..]),
                };
                let (a, n) = read(start)?;
                if f.count == 1 {
                    return Ok(Object::new_tuple_array([a]));
                }
                let (b, _) = read(start + n)?;
                return Ok(Object::new_tuple_array([a, b]));
            }
        }
        if let Some(t) = self.unpack_few_at(buf, start) {
            return Ok(t);
        }
        self.unpack_from_offset(buf, start)
            .map(|(vals, _)| Object::new_tuple(vals))
    }

    /// [`Self::unpack_tuple_at`] for up to four items of codes that
    /// [`decode_plain`] reads (`<HH`, `<IHHd`): the tuple built from the
    /// items in place, with no vector. `None` for any other format, and
    /// for native alignment (`@`), which may pad between items.
    #[inline]
    fn unpack_few_at(&self, buf: &[u8], start: usize) -> Option<Object> {
        if matches!(self.endian, Endian::Native) {
            return None;
        }
        let mut items = [Object::None, Object::None, Object::None, Object::None];
        let mut n = 0;
        let mut at = start;
        for f in &self.fields {
            for _ in 0..f.count {
                let slot = items.get_mut(n)?;
                let (v, size) = decode_plain(f.code, self.endian, buf.get(at..)?)?;
                *slot = v;
                n += 1;
                at += size;
            }
        }
        let [a, b, c, d] = items;
        Some(match n {
            1 => Object::new_tuple_array([a]),
            2 => Object::new_tuple_array([a, b]),
            3 => Object::new_tuple_array([a, b, c]),
            4 => Object::new_tuple_array([a, b, c, d]),
            _ => return None,
        })
    }
}

/// Element size in bytes for a single repeat unit of `code`.
/// Returns an error for unknown codes.
/// Whether `l` and `L` take eight bytes: C's `long` in native mode where it
/// has them, which it hasn't on Windows.
fn long_is_64(endian: Endian) -> bool {
    matches!(endian, Endian::Native) && std::mem::size_of::<libc::c_long>() == 8
}

fn element_size(code: char, endian: Endian) -> Result<usize, RuntimeError> {
    Ok(match code {
        'x' | 'b' | 'B' | 'c' | 's' | 'p' | '?' => 1,
        'h' | 'H' | 'e' => 2,
        'i' | 'I' | 'f' => 4,
        // C `long` is the one code whose native size differs from its
        // standard size: 8 bytes on an LP64 target (native/`@` mode), 4
        // bytes in the standard/explicit-endian modes. This must match
        // `sizeof(c_long)` so `ctypes._check_size(c_long)` agrees.
        'l' | 'L' => match endian {
            Endian::Native => std::mem::size_of::<libc::c_long>(),
            _ => 4,
        },
        // 3.14: `F` is a C `float complex` (two binary32), `D` a
        // `double complex` (two binary64), in every mode.
        'q' | 'Q' | 'd' | 'F' => 8,
        'D' => 16,
        'n' | 'N' => match endian {
            Endian::Native => std::mem::size_of::<isize>(),
            // In standard / explicit-endian modes `n`/`N` simply aren't
            // recognised; CPython reports the same "bad char" diagnostic as
            // for any other unknown code (test_struct.test_nN_code).
            _ => return Err(struct_error(format!("bad char in struct format: '{code}'"))),
        },
        'P' => match endian {
            Endian::Native => std::mem::size_of::<usize>(),
            _ => return Err(struct_error(format!("bad char in struct format: '{code}'"))),
        },
        _ => return Err(struct_error(format!("bad char in struct format: '{code}'"))),
    })
}

fn native_align(code: char) -> usize {
    match code {
        'x' | 'b' | 'B' | 'c' | 's' | 'p' | '?' => 1,
        'h' | 'H' | 'e' => 2,
        'i' | 'I' | 'f' | 'F' => 4,
        'l' | 'L' => std::mem::align_of::<libc::c_long>(),
        'q' | 'Q' | 'd' | 'D' => 8,
        'n' | 'N' => std::mem::size_of::<isize>(),
        'P' => std::mem::size_of::<usize>(),
        _ => 1,
    }
}

#[allow(clippy::cast_lossless)]
fn encode_one(
    code: char,
    endian: Endian,
    value: &Object,
    out: &mut Vec<u8>,
) -> Result<(), RuntimeError> {
    macro_rules! write_int {
        ($t:ty, $set:ident, $signed:expr) => {{
            let n = require_int(value)?;
            let lo = <$t>::MIN as i128;
            let hi = <$t>::MAX as i128;
            if !($signed) {
                if n < 0 {
                    return Err(struct_error(format!(
                        "argument out of range for '{code}'"
                    )));
                }
            }
            if n < lo || n > hi {
                return Err(struct_error(format!(
                    "argument out of range for '{code}'"
                )));
            }
            let mut buf = [0u8; std::mem::size_of::<$t>()];
            match endian {
                Endian::Native => NativeEndian::$set(&mut buf, n as $t),
                Endian::Standard => LittleEndian::$set(&mut buf, n as $t), // standard = LE on most platforms;
                                                                            // we override below for explicit endians
                Endian::Little => LittleEndian::$set(&mut buf, n as $t),
                Endian::Big => BigEndian::$set(&mut buf, n as $t),
            };
            out.extend_from_slice(&buf);
            Ok(())
        }};
    }
    match code {
        'b' => {
            let n = require_int(value)?;
            if !(-128..=127).contains(&n) {
                return Err(struct_error("argument out of range for 'b'".to_owned()));
            }
            out.push(n as i8 as u8);
            Ok(())
        }
        'B' => {
            let n = require_int(value)?;
            if !(0..=255).contains(&n) {
                return Err(struct_error("argument out of range for 'B'".to_owned()));
            }
            out.push(n as u8);
            Ok(())
        }
        'c' => {
            // CPython: only a length-1 bytes object packs — a str (even of
            // length 1) or bytearray is a struct.error
            // (test_memoryview_struct_module asserts struct and memoryview
            // agree on refusing 'a').
            let bytes = match value {
                Object::Bytes(b) if b.len() == 1 => b.to_vec(),
                _ => {
                    return Err(struct_error(
                        "char format requires a bytes object of length 1".to_owned(),
                    ))
                }
            };
            out.push(bytes[0]);
            Ok(())
        }
        '?' => {
            let v = u8::from(value.is_truthy());
            out.push(v);
            Ok(())
        }
        'h' => write_int!(i16, write_i16, true),
        'H' => write_int!(u16, write_u16, false),
        'i' => write_int!(i32, write_i32, true),
        'I' => write_int!(u32, write_u32, false),
        // Native `long`/`unsigned long` are 8-byte on LP64; standard modes
        // keep them 4-byte (see `element_size`), as Windows does.
        'l' => {
            if long_is_64(endian) {
                write_int!(i64, write_i64, true)
            } else {
                write_int!(i32, write_i32, true)
            }
        }
        'L' => {
            if long_is_64(endian) {
                write_int!(u64, write_u64, false)
            } else {
                write_int!(u32, write_u32, false)
            }
        }
        'q' => write_int!(i64, write_i64, true),
        'Q' => write_int!(u64, write_u64, false),
        'f' => {
            // Strip the WeavePy NaN identity tag — CPython packs the
            // object's canonical `ob_fval` bits (see `untag_nan`).
            let f = crate::object::untag_nan(require_float(value)?);
            // A finite double whose magnitude rounds above `FLT_MAX`
            // overflows binary32. CPython's `_PyFloat_Pack4` reports this
            // as `OverflowError` (not `struct.error`), so the frozen
            // wrapper lets it propagate (test_struct.test_705836).
            let f32v = f as f32;
            if f.is_finite() && f32v.is_infinite() {
                return Err(overflow_error("float too large to pack with f format"));
            }
            let mut buf = [0u8; 4];
            match endian {
                Endian::Native => NativeEndian::write_f32(&mut buf, f32v),
                Endian::Standard | Endian::Little => LittleEndian::write_f32(&mut buf, f32v),
                Endian::Big => BigEndian::write_f32(&mut buf, f32v),
            }
            out.extend_from_slice(&buf);
            Ok(())
        }
        'd' => {
            let f = crate::object::untag_nan(require_float(value)?);
            let mut buf = [0u8; 8];
            match endian {
                Endian::Native => NativeEndian::write_f64(&mut buf, f),
                Endian::Standard | Endian::Little => LittleEndian::write_f64(&mut buf, f),
                Endian::Big => BigEndian::write_f64(&mut buf, f),
            }
            out.extend_from_slice(&buf);
            Ok(())
        }
        'F' => {
            // `np_float_complex`: real then imaginary, each packed like
            // `f` (so a component above FLT_MAX is the same OverflowError).
            let (re, im) = require_complex(value)?;
            let mut buf = [0u8; 4];
            for part in [re, im] {
                let f32v = part as f32;
                if part.is_finite() && f32v.is_infinite() {
                    return Err(overflow_error("float too large to pack with f format"));
                }
                match endian {
                    Endian::Native => NativeEndian::write_f32(&mut buf, f32v),
                    Endian::Standard | Endian::Little => LittleEndian::write_f32(&mut buf, f32v),
                    Endian::Big => BigEndian::write_f32(&mut buf, f32v),
                }
                out.extend_from_slice(&buf);
            }
            Ok(())
        }
        'D' => {
            let (re, im) = require_complex(value)?;
            let mut buf = [0u8; 8];
            for part in [re, im] {
                match endian {
                    Endian::Native => NativeEndian::write_f64(&mut buf, part),
                    Endian::Standard | Endian::Little => LittleEndian::write_f64(&mut buf, part),
                    Endian::Big => BigEndian::write_f64(&mut buf, part),
                }
                out.extend_from_slice(&buf);
            }
            Ok(())
        }
        'e' => {
            // Half-precision IEEE 754, converted from the double with
            // round-half-to-even (CPython `_PyFloat_Pack2`), not via an
            // intermediate `f32` truncation.
            let f = crate::object::untag_nan(require_float(value)?);
            let half = f64_to_half(f)?;
            let mut buf = [0u8; 2];
            match endian {
                Endian::Native => NativeEndian::write_u16(&mut buf, half),
                Endian::Standard | Endian::Little => LittleEndian::write_u16(&mut buf, half),
                Endian::Big => BigEndian::write_u16(&mut buf, half),
            }
            out.extend_from_slice(&buf);
            Ok(())
        }
        'n' => {
            let n = require_int(value)?;
            let v =
                isize::try_from(n).map_err(|_| struct_error("argument out of range for 'n'"))?;
            let mut buf = vec![0u8; std::mem::size_of::<isize>()];
            NativeEndian::write_int(&mut buf, v as i64, std::mem::size_of::<isize>());
            out.extend_from_slice(&buf);
            Ok(())
        }
        'N' | 'P' => {
            let n = require_int(value)?;
            let v = u64::try_from(n).map_err(|_| struct_error("argument out of range"))?;
            let mut buf = vec![0u8; std::mem::size_of::<usize>()];
            NativeEndian::write_uint(&mut buf, v, std::mem::size_of::<usize>());
            out.extend_from_slice(&buf);
            Ok(())
        }
        _ => Err(struct_error(format!("bad char in struct format: '{code}'"))),
    }
}

/// Whether `endian`'s byte order is little-endian on this host.
#[inline(always)]
fn little_endian(endian: Endian) -> bool {
    match endian {
        Endian::Little => true,
        Endian::Big => false,
        // (`=` is written as little-endian throughout this module.)
        Endian::Standard => true,
        Endian::Native => cfg!(target_endian = "little"),
    }
}

/// `count` items of the code `C` from the start of `buf`, which holds them
/// all, pushed to `out`: the bytes they took.
fn decode_run<const C: char>(
    buf: &[u8],
    endian: Endian,
    count: usize,
    out: &mut Vec<Object>,
) -> usize {
    let mut at = 0;
    out.extend((0..count).map_while(|_| {
        let (v, n) = decode_plain(C, endian, buf.get(at..)?)?;
        at += n;
        Some(v)
    }));
    at
}

/// [`decode_one`] for the fixed-width integers and floats, read straight
/// from the buffer's first bytes: the value and its width. `None` for any
/// other code (and for a short buffer, whose error is `decode_one`'s).
#[inline(always)]
fn decode_plain(code: char, endian: Endian, buf: &[u8]) -> Option<(Object, usize)> {
    let little = little_endian(endian);
    macro_rules! read {
        ($t:ty) => {{
            const N: usize = std::mem::size_of::<$t>();
            let raw: [u8; N] = buf.get(..N)?.try_into().ok()?;
            let value = if little {
                <$t>::from_le_bytes(raw)
            } else {
                <$t>::from_be_bytes(raw)
            };
            (value, N)
        }};
    }
    macro_rules! int {
        ($t:ty) => {{
            let (value, n) = read!($t);
            (Object::Int(i64::from(value)), n)
        }};
    }
    // (A native `long` is as wide as the host's.)
    let native = matches!(endian, Endian::Native);
    Some(match code {
        'B' => (Object::Int(i64::from(*buf.first()?)), 1),
        'b' => (Object::Int(i64::from(*buf.first()? as i8)), 1),
        'H' => int!(u16),
        'h' => int!(i16),
        'I' => int!(u32),
        'i' => int!(i32),
        'L' if !native => int!(u32),
        'l' if !native => int!(i32),
        'q' => int!(i64),
        'Q' => {
            let (value, n) = read!(u64);
            (Object::Int(i64::try_from(value).ok()?), n)
        }
        'd' => {
            let (bits, n) = read!(u64);
            let value = crate::object::tag_unpacked_nan(f64::from_bits(bits));
            (Object::Float(value), n)
        }
        'f' => {
            let (bits, n) = read!(u32);
            let value = crate::object::tag_unpacked_nan(f64::from(f32::from_bits(bits)));
            (Object::Float(value), n)
        }
        _ => return None,
    })
}

/// [`encode_one`] for a machine integer the code's width holds, or a
/// float under `d`, written straight to `out`: whether it was written.
/// Anything else (another code, a value out of range, one to coerce) is
/// `encode_one`'s, errors included.
#[inline(always)]
fn encode_plain(code: char, endian: Endian, value: &Object, out: &mut Vec<u8>) -> bool {
    let little = little_endian(endian);
    macro_rules! put {
        ($t:ty, $value:expr) => {{
            let Ok(value) = <$t>::try_from($value) else {
                return false;
            };
            if little {
                out.extend_from_slice(&value.to_le_bytes());
            } else {
                out.extend_from_slice(&value.to_be_bytes());
            }
            true
        }};
    }
    let native = matches!(endian, Endian::Native);
    match (code, value) {
        ('B', Object::Int(v)) => put!(u8, *v),
        ('b', Object::Int(v)) => put!(i8, *v),
        ('H', Object::Int(v)) => put!(u16, *v),
        ('h', Object::Int(v)) => put!(i16, *v),
        ('I', Object::Int(v)) => put!(u32, *v),
        ('i', Object::Int(v)) => put!(i32, *v),
        ('L', Object::Int(v)) if !native => put!(u32, *v),
        ('l', Object::Int(v)) if !native => put!(i32, *v),
        ('q', Object::Int(v)) => {
            if little {
                out.extend_from_slice(&v.to_le_bytes());
            } else {
                out.extend_from_slice(&v.to_be_bytes());
            }
            true
        }
        ('Q', Object::Int(v)) => put!(u64, *v),
        ('d', Object::Float(v)) => {
            let bits = crate::object::untag_nan(*v).to_bits();
            if little {
                out.extend_from_slice(&bits.to_le_bytes());
            } else {
                out.extend_from_slice(&bits.to_be_bytes());
            }
            true
        }
        _ => false,
    }
}

fn decode_one(code: char, endian: Endian, buf: &[u8]) -> Result<(Object, usize), RuntimeError> {
    let n = element_size(code, endian)?;
    if buf.len() < n {
        return Err(struct_error("buffer too short"));
    }
    let val = match code {
        'b' => Object::Int(i64::from(buf[0] as i8)),
        'B' => Object::Int(i64::from(buf[0])),
        'c' => Object::new_bytes(vec![buf[0]]),
        '?' => Object::Bool(buf[0] != 0),
        'h' => Object::Int(i64::from(read_i16(endian, &buf[..2]))),
        'H' => Object::Int(i64::from(read_u16(endian, &buf[..2]))),
        'i' => Object::Int(i64::from(read_i32(endian, &buf[..4]))),
        'I' => Object::Int(i64::from(read_u32(endian, &buf[..4]))),
        // Native `long` is 8-byte on LP64; standard modes keep it 4-byte.
        'l' => {
            if long_is_64(endian) {
                Object::Int(read_i64(endian, &buf[..8]))
            } else {
                Object::Int(i64::from(read_i32(endian, &buf[..4])))
            }
        }
        'L' => {
            if long_is_64(endian) {
                let v = read_u64(endian, &buf[..8]);
                if i64::try_from(v).is_ok() {
                    Object::Int(v as i64)
                } else {
                    Object::int_from_bigint(num_bigint::BigInt::from(v))
                }
            } else {
                Object::Int(i64::from(read_u32(endian, &buf[..4])))
            }
        }
        'q' => Object::Int(read_i64(endian, &buf[..8])),
        'Q' => {
            let v = read_u64(endian, &buf[..8]);
            if i64::try_from(v).is_ok() {
                Object::Int(v as i64)
            } else {
                Object::int_from_bigint(num_bigint::BigInt::from(v))
            }
        }
        // A canonical NaN read from bytes gets a fresh identity (CPython
        // allocates a new object); an exotic payload is kept verbatim so
        // `pack(unpack(b)) == b` round-trips — see `tag_unpacked_nan`.
        'f' => Object::Float(crate::object::tag_unpacked_nan(f64::from(read_f32(
            endian,
            &buf[..4],
        )))),
        'd' => Object::Float(crate::object::tag_unpacked_nan(read_f64(endian, &buf[..8]))),
        'F' => Object::Complex(Rc::new(crate::object::PyComplex::new(
            f64::from(read_f32(endian, &buf[..4])),
            f64::from(read_f32(endian, &buf[4..8])),
        ))),
        'D' => Object::Complex(Rc::new(crate::object::PyComplex::new(
            read_f64(endian, &buf[..8]),
            read_f64(endian, &buf[8..16]),
        ))),
        'e' => Object::Float(crate::object::tag_unpacked_nan(f64::from(half_to_f32(
            read_u16(endian, &buf[..2]),
        )))),
        'n' => {
            let v = NativeEndian::read_int(
                &buf[..std::mem::size_of::<isize>()],
                std::mem::size_of::<isize>(),
            );
            Object::Int(v)
        }
        'N' | 'P' => {
            let v = NativeEndian::read_uint(
                &buf[..std::mem::size_of::<usize>()],
                std::mem::size_of::<usize>(),
            );
            if i64::try_from(v).is_ok() {
                Object::Int(v as i64)
            } else {
                Object::int_from_bigint(num_bigint::BigInt::from(v))
            }
        }
        _ => return Err(struct_error(format!("bad char in struct format: '{code}'"))),
    };
    Ok((val, n))
}

fn read_i16(endian: Endian, b: &[u8]) -> i16 {
    match endian {
        Endian::Native => NativeEndian::read_i16(b),
        Endian::Standard | Endian::Little => LittleEndian::read_i16(b),
        Endian::Big => BigEndian::read_i16(b),
    }
}
fn read_u16(endian: Endian, b: &[u8]) -> u16 {
    match endian {
        Endian::Native => NativeEndian::read_u16(b),
        Endian::Standard | Endian::Little => LittleEndian::read_u16(b),
        Endian::Big => BigEndian::read_u16(b),
    }
}
fn read_i32(endian: Endian, b: &[u8]) -> i32 {
    match endian {
        Endian::Native => NativeEndian::read_i32(b),
        Endian::Standard | Endian::Little => LittleEndian::read_i32(b),
        Endian::Big => BigEndian::read_i32(b),
    }
}
fn read_u32(endian: Endian, b: &[u8]) -> u32 {
    match endian {
        Endian::Native => NativeEndian::read_u32(b),
        Endian::Standard | Endian::Little => LittleEndian::read_u32(b),
        Endian::Big => BigEndian::read_u32(b),
    }
}
fn read_i64(endian: Endian, b: &[u8]) -> i64 {
    match endian {
        Endian::Native => NativeEndian::read_i64(b),
        Endian::Standard | Endian::Little => LittleEndian::read_i64(b),
        Endian::Big => BigEndian::read_i64(b),
    }
}
fn read_u64(endian: Endian, b: &[u8]) -> u64 {
    match endian {
        Endian::Native => NativeEndian::read_u64(b),
        Endian::Standard | Endian::Little => LittleEndian::read_u64(b),
        Endian::Big => BigEndian::read_u64(b),
    }
}
fn read_f32(endian: Endian, b: &[u8]) -> f32 {
    match endian {
        Endian::Native => NativeEndian::read_f32(b),
        Endian::Standard | Endian::Little => LittleEndian::read_f32(b),
        Endian::Big => BigEndian::read_f32(b),
    }
}
fn read_f64(endian: Endian, b: &[u8]) -> f64 {
    match endian {
        Endian::Native => NativeEndian::read_f64(b),
        Endian::Standard | Endian::Little => LittleEndian::read_f64(b),
        Endian::Big => BigEndian::read_f64(b),
    }
}

/// `frexp`: decompose a finite, non-NaN `x` into `(m, e)` with
/// `x == m * 2**e` and `0.5 <= |m| < 1` (or `m == 0` for `x == 0`).
/// std doesn't ship `frexp`, so we do it by exponent-field surgery.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || x.is_nan() || x.is_infinite() {
        return (x, 0);
    }
    let exp_field = ((x.to_bits() >> 52) & 0x7ff) as i32;
    if exp_field == 0 {
        // Subnormal: scale into the normal range first, then correct `e`.
        let scaled = x * f64::from_bits(0x43f0_0000_0000_0000); // * 2**64
        let exp_s = ((scaled.to_bits() >> 52) & 0x7ff) as i32 - 64;
        let m_bits = (scaled.to_bits() & !(0x7ffu64 << 52)) | (1022u64 << 52);
        (f64::from_bits(m_bits), exp_s - 1022)
    } else {
        let m_bits = (x.to_bits() & !(0x7ffu64 << 52)) | (1022u64 << 52);
        (f64::from_bits(m_bits), exp_field - 1022)
    }
}

#[inline]
fn ldexp(f: f64, n: i32) -> f64 {
    f * 2f64.powi(n)
}

/// Port of CPython's `_PyFloat_Pack2` (`Objects/floatobject.c`):
/// convert a double to an IEEE 754 binary16 bit pattern with
/// round-half-to-even, returning the value in host order. Raises
/// `OverflowError` on overflow, exactly like CPython
/// (test_struct.test_705836 / test_half_float assert `OverflowError`,
/// which is *not* a `struct.error`).
fn f64_to_half(x: f64) -> Result<u16, RuntimeError> {
    let sign: u16;
    let mut e: i32;
    let mut bits: u16;
    if x == 0.0 {
        sign = u16::from(x.is_sign_negative());
        e = 0;
        bits = 0;
    } else if x.is_infinite() {
        sign = u16::from(x < 0.0);
        e = 0x1f;
        bits = 0;
    } else if x.is_nan() {
        sign = u16::from(x.is_sign_negative());
        e = 0x1f;
        bits = 512;
    } else {
        sign = u16::from(x < 0.0);
        let ax = x.abs();
        let (mut f, fe) = frexp(ax);
        e = fe;
        // Normalize f to [1.0, 2.0).
        f *= 2.0;
        e -= 1;
        if e >= 16 {
            return Err(overflow_error("float too large to pack with e format"));
        } else if e < -25 {
            // |x| < 2**-25 — underflow to (signed) zero.
            f = 0.0;
            e = 0;
        } else if e < -14 {
            // Gradual underflow (subnormal half).
            f = ldexp(f, 14 + e);
            e = 0;
        } else {
            e += 15;
            f -= 1.0; // strip the implicit leading 1
        }
        f *= 1024.0; // 2**10
        bits = f as u16; // truncating cast
                         // Round half to even.
        let frac = f - f64::from(bits);
        if frac > 0.5 || (frac == 0.5 && (bits & 1) == 1) {
            bits += 1;
            if bits == 1024 {
                // Carry rippled out of the 10-bit mantissa.
                bits = 0;
                e += 1;
                if e == 31 {
                    return Err(overflow_error("float too large to pack with e format"));
                }
            }
        }
    }
    Ok(bits | ((e as u16) << 10) | (sign << 15))
}

fn half_to_f32(half: u16) -> f32 {
    let sign = u32::from(half & 0x8000);
    let exp = i32::from((half >> 10) & 0x1F);
    let mantissa = u32::from(half & 0x03FF);
    let bits: u32 = if exp == 0 {
        if mantissa == 0 {
            sign << 16
        } else {
            // Subnormal — normalise.
            let mut e = 1;
            let mut m = mantissa;
            while m & 0x0400 == 0 {
                m <<= 1;
                e -= 1;
            }
            let new_exp = (e + 127 - 15) as u32;
            (sign << 16) | (new_exp << 23) | ((m & 0x03FF) << 13)
        }
    } else if exp == 0x1F {
        let new_mantissa = mantissa << 13;
        (sign << 16) | (0xFFu32 << 23) | new_mantissa
    } else {
        let new_exp = (exp + 127 - 15) as u32;
        (sign << 16) | (new_exp << 23) | (mantissa << 13)
    };
    f32::from_bits(bits)
}

fn require_int(v: &Object) -> Result<i128, RuntimeError> {
    match v {
        Object::Int(i) => Ok(i128::from(*i)),
        Object::Long(b) => num_traits::ToPrimitive::to_i128(&**b)
            .ok_or_else(|| struct_error("int too large to pack")),
        Object::Bool(b) => Ok(i128::from(i64::from(*b))),
        // CPython's `_struct` runs a non-int through `PyNumber_Index`
        // (`__index__`) for the integer formats, so a numpy integer scalar
        // (`np.int64`, as produced by pandas `Tick` offset arithmetic) or any
        // `__index__`-bearing object packs correctly. A float or an object
        // with no `__index__` still errors below.
        _ => match crate::builtins::try_coerce_index_i64(v) {
            Some(r) => r.map(i128::from),
            None => Err(struct_error(format!(
                "required argument is not an integer (got '{}')",
                v.type_name_owned()
            ))),
        },
    }
}

/// Coerce a `struct.pack` float-format argument (`f`/`d`/`e`) to `f64`.
/// CPython's `_struct` runs these through `PyFloat_AsDouble`, honouring
/// `__float__`/`nb_float` (then `__index__`), so a numpy float scalar
/// (`np.float64`) or any real-number-like object packs correctly instead
/// of being rejected as "not a float".
/// `PyComplex_AsCComplex` for the `F`/`D` codes: a complex passes
/// through, a real coerces with a zero imaginary part (the frozen
/// wrapper has already run `__complex__`/`__float__`/`__index__`).
fn require_complex(v: &Object) -> Result<(f64, f64), RuntimeError> {
    if let Object::Complex(c) = v {
        return Ok((
            crate::object::untag_nan(c.real),
            crate::object::untag_nan(c.imag),
        ));
    }
    match crate::builtins::coerce_f64_opt(v)? {
        Some(f) => Ok((crate::object::untag_nan(f), 0.0)),
        None => Err(struct_error("required argument is not a complex")),
    }
}

fn require_float(v: &Object) -> Result<f64, RuntimeError> {
    match crate::builtins::coerce_f64_opt(v)? {
        Some(f) => Ok(f),
        None => Err(struct_error("required argument is not a float")),
    }
}

fn struct_error(msg: impl Into<String>) -> RuntimeError {
    // We expose a `struct.error` type via the frozen Python wrapper;
    // here we produce a `ValueError` and the wrapper rewraps it. The
    // CPython convention is `struct.error` is itself an Exception,
    // not a `ValueError` subclass — when we run in pure-Rust mode,
    // value_error is the closest signal.
    value_error(msg.into())
}

// ---------- public API surface ----------

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_struct"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Binary data packing/unpacking (RFC 0019 core)."),
        );
        register(&mut d, "calcsize", b_calcsize);
        register(&mut d, "_value_codes", b_value_codes);
        register(&mut d, "pack", b_pack);
        register(&mut d, "_pack_plain", b_pack_plain);
        register(&mut d, "_native_pack", b_native_pack);
        register(&mut d, "_native_unpack", b_native_unpack);
        register(&mut d, "_native_unpack_from", b_native_unpack_from);
        register(&mut d, "_native_pack_into", b_native_pack_into);
        register(&mut d, "_native_calcsize", b_native_calcsize);
        register(&mut d, "_clearcache", b_clearcache);
        register(&mut d, "unpack", b_unpack);
        register(&mut d, "pack_into", b_pack_into);
        register(&mut d, "unpack_from", b_unpack_from);
        register(&mut d, "iter_unpack", b_iter_unpack);
        let install = Rc::new(BuiltinFn {
            name: "_install_struct",
            binds_instance: false,
            call: crate::plain_args::call("_install_struct", install_struct),
            call_kw: None,
        });
        d.insert(
            DictKey(Object::from_static("_install_struct")),
            Object::Builtin(install),
        );
        register(&mut d, "_array_methods", array_methods);
        register(&mut d, "_array_range_error", array_raise_range);
        register(&mut d, "_array_check_resize", array_check_resize);
        register(&mut d, "_unpack_iterator_methods", unpack_iterator_methods);
        register(&mut d, "_native_iter_unpack", b_native_iter_unpack);
        register(&mut d, "_all_exact", all_exact);
        register(&mut d, "_byteswap", byteswap);
    }
    Rc::new(PyModule {
        name: "_struct".to_owned(),
        filename: None,
        dict,
    })
}

/// `_byteswap(buf, size)`: the bytes of each item of `size` bytes in the
/// `bytearray` `buf` in reverse, in place (`array.byteswap`).
fn byteswap(args: &[Object]) -> Result<Object, RuntimeError> {
    fn swap<const N: usize>(buf: &mut [u8]) {
        for item in buf.as_chunks_mut::<N>().0 {
            item.reverse();
        }
    }
    let [Object::ByteArray(buf), Object::Int(size)] = args else {
        return Err(type_error("_byteswap() takes a bytearray and a size"));
    };
    let mut buf = buf.borrow_mut();
    match size {
        2 => swap::<2>(&mut buf),
        4 => swap::<4>(&mut buf),
        8 => swap::<8>(&mut buf),
        _ => {}
    }
    Ok(Object::None)
}

fn register(
    d: &mut DictData,
    name: &'static str,
    body: impl Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync + 'static,
) {
    let bf = Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    });
    // The core reads and writes plain values only (the Python wrapper
    // coerces first): no Python runs, so the dispatch loop calls it in
    // place.
    crate::leaf_builtins::register(&bf);
    d.insert(DictKey(Object::from_static(name)), Object::Builtin(bf));
}

thread_local! {
    /// Compiled formats by their text (CPython's `_struct` cache, flushed
    /// by `_clearcache` and bounded as CPython bounds its own).
    static FORMATS: std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<CompiledFormat>>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// How many compiled formats [`FORMATS`] keeps before starting over.
const MAX_FORMATS: usize = 100;

/// `fmt` compiled, from the cache when it was compiled before.
fn compiled(fmt: &str) -> Result<std::rc::Rc<CompiledFormat>, RuntimeError> {
    if let Some(cf) = FORMATS.with(|c| c.borrow().get(fmt).cloned()) {
        return Ok(cf);
    }
    let cf = std::rc::Rc::new(CompiledFormat::parse(fmt)?);
    FORMATS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= MAX_FORMATS {
            c.clear();
        }
        c.insert(fmt.to_owned(), cf.clone());
    });
    Ok(cf)
}

/// `_clearcache()`: flush the compiled formats.
fn b_clearcache(_args: &[Object]) -> Result<Object, RuntimeError> {
    FORMATS.with(|c| c.borrow_mut().clear());
    BY_STRING.with(|c| c.borrow_mut().clear());
    Ok(Object::None)
}

/// The address of the exact `struct.Struct` class [`install_struct`]
/// last served (its native methods keep it alive).
static STRUCT_CLASS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

thread_local! {
    /// Compiled formats by the identity of a `Struct`'s format string
    /// (each held here, so an address names one string), most recent
    /// first: a `Struct` hands its methods the same string every call.
    static BY_STRING: crate::gil::ReleaseUnderGil<std::cell::RefCell<Vec<(crate::shared_value::SharedStr, std::rc::Rc<CompiledFormat>)>>> = const { crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new(Vec::new())) };
}

/// How many format strings [`BY_STRING`] remembers.
const BY_STRING_MAX: usize = 8;

/// The compiled format of a `Struct`'s format string `fmt`.
fn compiled_for(fmt: &crate::shared_value::SharedStr) -> Option<std::rc::Rc<CompiledFormat>> {
    let addr = crate::shared_value::SharedStr::addr(fmt);
    let hit = BY_STRING.with(|c| {
        c.try_borrow().ok().and_then(|c| {
            c.iter()
                .find(|(s, _)| crate::shared_value::SharedStr::addr(s) == addr)
                .map(|(_, cf)| cf.clone())
        })
    });
    if hit.is_some() {
        return hit;
    }
    let cf = compiled(fmt).ok()?;
    BY_STRING.with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            c.truncate(BY_STRING_MAX - 1);
            c.insert(0, (fmt.clone(), cf.clone()));
        }
    });
    Some(cf)
}

/// The compiled format of `recv` when it is an exact, initialized
/// `struct.Struct` whose `_fmt` is a plain `str` in its own dictionary
/// (anything else is the Python method's to serve).
fn struct_format(recv: &Object) -> Option<std::rc::Rc<CompiledFormat>> {
    match struct_fmt(recv)? {
        Object::Str(fmt) => compiled_for(&fmt),
        _ => None,
    }
}

/// The format string of `recv` when it is an exact, initialized
/// `struct.Struct`.
fn struct_fmt(recv: &Object) -> Option<Object> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    let class = std::ptr::from_ref(inst.cls_raw()) as usize;
    if class != STRUCT_CLASS.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    // (The name's hash computed once, its position remembered.)
    struct FmtName {
        hash: i64,
        memo: crate::inst_dict::PosMemo,
    }
    static NAME: std::sync::OnceLock<FmtName> = std::sync::OnceLock::new();
    let n = NAME.get_or_init(|| FmtName {
        hash: crate::object::py_str_hash("_fmt"),
        memo: crate::inst_dict::PosMemo::new(),
    });
    match inst.attr_get_memo("_fmt", n.hash, &n.memo)? {
        fmt @ Object::Str(_) => Some(fmt),
        _ => None,
    }
}

/// `Struct.unpack_from(self, buffer, offset=0)` where the module's
/// `unpack_from` reads in place (see [`unpack_from_fast`]), or `None` for
/// the Python method.
fn struct_unpack_from_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (recv, rest) = args.split_first()?;
    match rest {
        [buffer] => unpack_from_fast(&[struct_fmt(recv)?, buffer.clone()]),
        [buffer, offset] => unpack_from_fast(&[struct_fmt(recv)?, buffer.clone(), offset.clone()]),
        _ => None,
    }
}

/// `Struct.pack_into(self, buffer, offset, *values)` where the module's
/// `pack_into` writes in place (see [`pack_into_fast`]), or `None` for the
/// Python method.
fn struct_pack_into_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (recv, rest) = args.split_first()?;
    if rest.len() < 2 {
        return None;
    }
    let mut all = Vec::with_capacity(args.len());
    all.push(struct_fmt(recv)?);
    all.extend_from_slice(rest);
    pack_into_fast(&all)
}

/// `Struct.iter_unpack(self, buffer)` where the module's `iter_unpack`
/// builds its iterator in place (see [`iter_unpack_fast`]), or `None` for
/// the Python method.
fn struct_iter_unpack_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, buffer] = args else {
        return None;
    };
    iter_unpack_fast(&[struct_fmt(recv)?, buffer.clone()])
}

/// `Struct.pack(self, *values)` over plain values (what `_pack_plain`
/// packs), or `None` for the Python method, which also owns every error.
fn struct_pack_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (recv, values) = args.split_first()?;
    let plain = values.iter().all(|v| {
        matches!(
            v,
            Object::Int(_)
                | Object::Long(_)
                | Object::Bool(_)
                | Object::Float(_)
                | Object::Complex(_)
                | Object::Str(_)
                | Object::Bytes(_)
                | Object::ByteArray(_)
        )
    });
    if !plain {
        return None;
    }
    let cf = struct_format(recv)?;
    let bytes = cf.pack(values).ok()?;
    Some(Ok(Object::new_bytes(bytes)))
}

/// `Struct.unpack(self, buffer)` of a `bytes` buffer, or `None` for the
/// Python method, which also owns every error.
fn struct_unpack_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, Object::Bytes(buf)] = args else {
        return None;
    };
    let cf = struct_format(recv)?;
    Some(Ok(cf.unpack_tuple(buf).ok()?))
}

pub(crate) type Fast = fn(&[Object]) -> Option<Result<Object, RuntimeError>>;

/// A native method `name` for `cls`: it serves what `fast` takes and
/// calls the Python method `orig` (the one it replaces) for everything
/// else. With `keywords` it takes keyword arguments (for `orig`); without,
/// it is positional only, as a special method's slot is (the subscript
/// lanes take only such methods).
pub(crate) fn fast_method(
    cls: &Rc<crate::types::TypeObject>,
    name: &'static str,
    fast: Fast,
    orig: Object,
    keywords: bool,
) -> Object {
    // (The native keeps the class alive: its address stays its own.)
    let class = cls.clone();
    let fallback = move |a: &[Object], kw: &[(String, Object)]| {
        let _ = &class;
        let f = orig.clone();
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| type_error("no active interpreter"))?;
        // SAFETY: published by the enclosing VM frame on this thread.
        unsafe { &mut *ptr }.call_object(f, a, kw)
    };
    let fallback = Rc::new(fallback);
    let fallback_kw = fallback.clone();
    let b = Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: Box::new(move |a: &[Object]| match fast(a) {
            Some(r) => r,
            None => fallback(a, &[]),
        }),
        call_kw: keywords.then(|| -> KwCall {
            Box::new(move |a: &[Object], kw: &[(String, Object)]| {
                if kw.is_empty() {
                    if let Some(r) = fast(a) {
                        return r;
                    }
                }
                fallback_kw(a, kw)
            })
        }),
    });
    crate::leaf_builtins::register_fast(&b, fast);
    Object::Builtin(b)
}

type KwCall =
    Box<dyn Fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError> + Send + Sync>;

/// Put a [`fast_method`] in `cls`'s dictionary for each `(name, fast,
/// original)`.
pub(crate) fn install_fast_methods<const N: usize>(
    cls: &Rc<crate::types::TypeObject>,
    methods: [(&'static str, Fast, Object); N],
) {
    for (name, fast, orig) in methods {
        let method = fast_method(cls, name, fast, orig, true);
        cls.dict
            .borrow_mut()
            .insert(DictKey(Object::from_static(name)), method);
    }
    cls.bump_attr_version();
}

// ---------------------------------------------------------------------
// `array.array` item access. The class is Python (`array_mod.py`, over a
// `bytearray` of packed items); its item methods are served here for the
// plain cases, as CPython's C type serves them, and fall back to the
// Python methods for everything else (other index and value types, every
// error).

/// An `array.array` instance's typecode and buffer.
fn array_parts(recv: &Object) -> Option<(u8, Rc<RefCell<Vec<u8>>>)> {
    with_array(recv, |typecode, buf| Some((typecode, buf.clone())))
}

/// The slot layouts of the `array` class and its iterator class (their
/// addresses), set when `_array_methods` serves them: an instance laid out
/// over one of these has its slots at known places.
static ARRAY_LAYOUT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ARRAY_ITER_LAYOUT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static UNPACK_ITER_LAYOUT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The `unpack_iterator` class's address and its native `__next__`'s, set
/// when `_unpack_iterator_methods` serves them (see [`unpack_iter_items`]).
static UNPACK_ITER_CLASS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static UNPACK_ITER_NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `inst`'s slot values when it is laid out over the layout `known` names.
fn known_slots<'a>(
    inst: &crate::types::PyInstance,
    slots: &'a crate::types::SlotStorage,
    known: &std::sync::atomic::AtomicUsize,
) -> Option<&'a [Object]> {
    let layout = inst.cls_raw().own_slot_layout()?;
    if crate::shared_value::SharedSlice::word(layout)
        != known.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    slots.values_for_layout(layout)
}

/// `f` on an `array.array` instance's typecode and buffer, the slots read
/// in place.
fn with_array<R>(
    recv: &Object,
    f: impl FnOnce(u8, &Rc<RefCell<Vec<u8>>>) -> Option<R>,
) -> Option<R> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    let slots = inst.slots.try_borrow().ok()?;
    let (code, buf) = match known_slots(inst, &slots, &ARRAY_LAYOUT) {
        Some(values) => (values.first()?, values.get(3)?),
        None => (
            slots.get_hinted(0, "_typecode")?,
            slots.get_hinted(3, "_buf")?,
        ),
    };
    match (code, buf) {
        (Object::Str(s), Object::ByteArray(b)) if s.len() == 1 => f(s.as_bytes()[0], b),
        _ => None,
    }
}

/// The size in bytes of a numeric typecode's items (the unicode arrays,
/// whose items are characters, are the Python methods').
fn array_item_size(typecode: u8) -> Option<usize> {
    Some(match typecode {
        b'b' | b'B' => 1,
        b'h' | b'H' => 2,
        b'i' | b'I' | b'f' => 4,
        b'l' | b'L' => std::mem::size_of::<std::ffi::c_long>(),
        b'q' | b'Q' | b'd' => 8,
        b'w' => 4,
        // (C's `wchar_t`.)
        b'u' => WCHAR,
        _ => return None,
    })
}

/// The bytes of a `'u'` array's items.
const WCHAR: usize = if cfg!(windows) { 2 } else { 4 };

/// The character in an item of a unicode array: `None` for one no text
/// holds (half of a surrogate pair, a code past the last), which the
/// Python method has.
fn array_char(raw: &[u8]) -> Option<Object> {
    let code = match raw.len() {
        2 => u32::from(u16::from_ne_bytes(raw.try_into().ok()?)),
        _ => u32::from_ne_bytes(raw.try_into().ok()?),
    };
    let mut utf8 = [0; 4];
    let text: &str = char::from_u32(code)?.encode_utf8(&mut utf8);
    Some(Object::Str(
        crate::shared_value::SharedStr::small(text)
            .unwrap_or_else(|| crate::shared_value::SharedStr::with_count(text, 1)),
    ))
}

/// Whether every item in a unicode array's buffer is a character (see
/// [`array_char`]); true of any other array's.
fn array_all_chars(typecode: u8, buf: &[u8]) -> bool {
    match (typecode, WCHAR) {
        (b'u', 2) => buf
            .as_chunks::<2>()
            .0
            .iter()
            .all(|raw| !(0xd800..0xe000).contains(&u16::from_ne_bytes(*raw))),
        (b'w' | b'u', _) => buf
            .as_chunks::<4>()
            .0
            .iter()
            .all(|raw| char::from_u32(u32::from_ne_bytes(*raw)).is_some()),
        _ => true,
    }
}

/// The item packed in `raw` (its typecode's size, native order), when it
/// is a machine int or a float.
fn array_item_read(typecode: u8, raw: &[u8]) -> Option<Object> {
    let signed = |raw: &[u8]| match raw.len() {
        4 => Some(i64::from(i32::from_ne_bytes(raw.try_into().ok()?))),
        8 => Some(i64::from_ne_bytes(raw.try_into().ok()?)),
        _ => None,
    };
    let unsigned = |raw: &[u8]| match raw.len() {
        4 => Some(i64::from(u32::from_ne_bytes(raw.try_into().ok()?))),
        // (One past the machine range is a big int: the Python method's.)
        8 => i64::try_from(u64::from_ne_bytes(raw.try_into().ok()?)).ok(),
        _ => None,
    };
    Some(match typecode {
        b'b' => Object::Int(i64::from(raw[0] as i8)),
        b'B' => Object::Int(i64::from(raw[0])),
        b'h' => Object::Int(i64::from(i16::from_ne_bytes(raw.try_into().ok()?))),
        b'H' => Object::Int(i64::from(u16::from_ne_bytes(raw.try_into().ok()?))),
        b'i' | b'l' | b'q' => Object::Int(signed(raw)?),
        b'I' | b'L' | b'Q' => Object::Int(unsigned(raw)?),
        b'f' => Object::Float(f64::from(f32::from_ne_bytes(raw.try_into().ok()?))),
        b'd' => Object::Float(f64::from_ne_bytes(raw.try_into().ok()?)),
        b'w' | b'u' => return array_char(raw),
        _ => return None,
    })
}

/// `value` packed as an item of `typecode` into `out`: its size, for a
/// plain `int` in the item's range or a `float` the item holds (a `float`
/// too large for an `'f'` item, like every other value, is the Python
/// method's, which converts or refuses it as CPython's setters do).
fn array_item_write(typecode: u8, value: &Object, out: &mut [u8; 8]) -> Option<usize> {
    let size = array_item_size(typecode)?;
    match (typecode, value) {
        (b'f', Object::Float(v)) => {
            // (One too large for a C `float` is infinite there, as C
            // converts it.)
            out[..4].copy_from_slice(&(*v as f32).to_ne_bytes());
        }
        (b'd', Object::Float(v)) => out.copy_from_slice(&v.to_ne_bytes()),
        // An int (or bool) stored in a float array: its `float()`, as the
        // setter converts it (and narrowed from that for `'f'`).
        (b'f' | b'd', Object::Int(_) | Object::Bool(_)) => {
            let v = match value {
                Object::Int(i) => *i as f64,
                _ => f64::from(u8::from(matches!(value, Object::Bool(true)))),
            };
            return array_item_write(typecode, &Object::Float(v), out);
        }
        (b'w' | b'u', Object::Str(s)) => {
            let mut chars = s.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return None;
            };
            let code = u32::from(c);
            if size == 2 {
                out[..2].copy_from_slice(&u16::try_from(code).ok()?.to_ne_bytes());
            } else {
                out[..4].copy_from_slice(&code.to_ne_bytes());
            }
        }
        (b'w' | b'u', _) => return None,
        (_, Object::Bool(b)) => {
            return array_item_write(typecode, &Object::Int(i64::from(*b)), out);
        }
        (b'b' | b'h' | b'i' | b'l' | b'q', Object::Int(v)) => {
            let bits = 8 * size as u32;
            if bits < 64 && !(-(1i64 << (bits - 1))..(1i64 << (bits - 1))).contains(v) {
                return None;
            }
            out[..size].copy_from_slice(low_bytes(&v.to_ne_bytes(), size));
        }
        (b'B' | b'H' | b'I' | b'L' | b'Q', Object::Int(v)) => {
            let bits = 8 * size as u32;
            if *v < 0 || (bits < 64 && *v >= (1i64 << bits)) {
                return None;
            }
            out[..size].copy_from_slice(low_bytes(&v.to_ne_bytes(), size));
        }
        // (The upper half of an unsigned 64-bit item's range.)
        (b'L' | b'Q', Object::Long(v)) if size == 8 => {
            out.copy_from_slice(&num_traits::ToPrimitive::to_u64(&**v)?.to_ne_bytes());
        }
        _ => return None,
    }
    Some(size)
}

/// The `size` low-order bytes of a native-order 64-bit value, in native
/// order.
fn low_bytes(bytes: &[u8; 8], size: usize) -> &[u8] {
    if cfg!(target_endian = "big") {
        &bytes[8 - size..]
    } else {
        &bytes[..size]
    }
}

/// The class `_array_methods` served last (its address): slices of its own
/// instances are built natively.
static ARRAY_CLASS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether `i` is an instance of the `array` class itself, with the
/// comparisons it came with.
pub(crate) fn is_plain_array(i: &crate::types::PyInstance) -> bool {
    use crate::types::Dunder;
    let cls = i.cls_raw();
    let native = |d: Dunder| cls.dunder(d).present() && !cls.dunder(d).is_function();
    std::ptr::from_ref(cls) as usize == ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed)
        && native(Dunder::Eq)
        && native(Dunder::Ne)
}

/// `memoryview(a)` of an exact numeric `array.array`: its own bytes, in its
/// items' format.
pub(crate) fn array_view(recv: &Object) -> Option<crate::object::PyMemoryView> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    let class = Rc::as_ptr(&inst.cls()) as usize;
    if class != ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    with_array(recv, |code, buf| {
        let size = array_item_size(code)?;
        let view = crate::object::PyMemoryView::from_bytearray(buf.clone());
        view.itemsize.set(size);
        *view.format.borrow_mut() = crate::shared_value::SharedStr::ascii_char(code);
        view.exporter.replace(Some(recv.clone()));
        Some(view)
    })
}

/// `bytes(a)` of an exact numeric `array.array`: its buffer's bytes.
pub(crate) fn array_bytes(recv: &Object) -> Option<Vec<u8>> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    if std::ptr::from_ref(inst.cls_raw()) as usize
        != ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    with_array(recv, |code, buf| {
        array_item_size(code)?;
        Some(buf.try_borrow().ok()?.clone())
    })
}

/// The byte range `sl` names in an array of `size`-byte items holding
/// `len` bytes, for a slice with plain bounds and a step of one.
fn array_byte_run(sl: &crate::object::PySlice, len: usize, size: usize) -> Option<(usize, usize)> {
    if ![&sl.start, &sl.stop, &sl.step]
        .iter()
        .all(|v| matches!(v, Object::None | Object::Int(_)))
    {
        return None;
    }
    let (start, stop, step, _) = crate::adjust_slice((len / size) as i64, sl).ok()?;
    if step != 1 {
        return None;
    }
    let lo = start as usize * size;
    Some((lo, (stop as usize * size).max(lo)))
}

/// The seven slot values of an instance of the `array` class itself
/// (`_typecode`, `_fmt`, `_itemsize`, `_buf`, `_kind`, `_lo`, `_hi`), read
/// in place when it is laid out over the class's layout with all of them
/// set.
fn array_values<'a>(
    inst: &crate::types::PyInstance,
    slots: &'a crate::types::SlotStorage,
) -> Option<&'a [Object; 7]> {
    if std::ptr::from_ref(inst.cls_raw()) as usize
        != ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    let values: &[Object; 7] = known_slots(inst, slots, &ARRAY_LAYOUT)?.try_into().ok()?;
    (!values.iter().any(|v| matches!(v, Object::Unbound))).then_some(values)
}

/// A new instance of the `array` class with `values`' fields (see
/// [`array_values`]) over the bytes `run`, laid out as `_make_array` lays
/// one out (its slots written at once, in the class's layout).
fn array_over(
    inst: &crate::types::PyInstance,
    values: &[Object; 7],
    run: Object,
) -> Option<Object> {
    let layout = inst.cls_raw().own_slot_layout()?;
    let out = [
        values[0].clone(),
        values[1].clone(),
        values[2].clone(),
        run,
        values[4].clone(),
        values[5].clone(),
        values[6].clone(),
    ];
    Some(Object::Instance(Rc::new(
        crate::types::PyInstance::with_slots(
            inst.cls(),
            crate::types::SlotStorage::from_layout_array(layout.clone(), out),
        ),
    )))
}

/// The numeric typecode and buffer among [`array_values`]' fields.
fn array_code_buf(values: &[Object; 7]) -> Option<(u8, &Rc<RefCell<Vec<u8>>>)> {
    match (&values[0], &values[3]) {
        (Object::Str(code), Object::ByteArray(buf)) => match code.as_bytes() {
            [typecode] if array_item_size(*typecode).is_some() => Some((*typecode, buf)),
            _ => None,
        },
        _ => None,
    }
}

/// `a[i:j]` or `a[i:j:k]` of an instance of the `array` class itself: a
/// new array over a copy of the run's bytes, or of the stepped items'.
fn array_slice_fast(recv: &Object, sl: &crate::object::PySlice) -> Option<Object> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    let slots = inst.slots.try_borrow().ok()?;
    let values = array_values(inst, &slots)?;
    let (typecode, buf) = array_code_buf(values)?;
    let size = array_item_size(typecode)?;
    let run = {
        let buf = buf.try_borrow().ok()?;
        if let Some((lo, hi)) = array_byte_run(sl, buf.len(), size) {
            Object::new_bytearray(&buf[lo..hi])
        } else {
            if ![&sl.start, &sl.stop, &sl.step]
                .iter()
                .all(|v| matches!(v, Object::None | Object::Int(_)))
            {
                return None;
            }
            let (start, _, step, count) =
                crate::adjust_slice((buf.len() / size) as i64, sl).ok()?;
            let mut out = Vec::with_capacity(count as usize * size);
            let mut at = start;
            for _ in 0..count {
                let lo = usize::try_from(at).ok()? * size;
                out.extend_from_slice(buf.get(lo..lo + size)?);
                at = at.wrapping_add(step);
            }
            Object::new_bytearray(out)
        }
    };
    array_over(inst, values, run)
}

/// `array(typecode)` or `array(typecode, items)` of a list of plain ints
/// or floats that the typecode holds, for a numeric typecode and the
/// `array` class itself while its `__new__` and `__init__` are the
/// module's own (a verdict kept per class version): the instance laid
/// out as `_setup` lays one out, over the packed items, as `__new__`
/// leaves it. `None` for any other call (a `'u'` or `'w'` array, which
/// may warn, another initializer, a value out of range), or while a
/// tracer or profiler would see the methods.
fn array_pure_new(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    let (code, items) = match args {
        [Object::Str(code)] => (code, None),
        [Object::Str(code), items @ (Object::List(_)
        | Object::Tuple(_)
        | Object::Bytes(_)
        | Object::ByteArray(_)
        | Object::Str(_)
        | Object::Instance(_))] => (code, Some(items)),
        _ => return None,
    };
    let [typecode] = *code.as_bytes() else {
        return None;
    };
    // (`'u'` warns.)
    if typecode == b'u' {
        return None;
    }
    let size = array_item_size(typecode)?;
    if Rc::as_ptr(cls) as usize != ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed)
        || crate::trace::any_watchers_active()
    {
        return None;
    }
    let own = |name: &str| match cls.dict.borrow().get(&crate::object::StrKey(name)) {
        Some(Object::Function(f)) => f.code().qualname == format!("array.{name}"),
        Some(Object::StaticMethod(m)) => {
            matches!(m.func(), Object::Function(f) if f.code().qualname == format!("array.{name}"))
        }
        _ => false,
    };
    if !cls.memo_verdict(crate::types::Verdict::ArrayPlainNew, "", || {
        own("__new__") && own("__init__")
    }) {
        return None;
    }
    let layout = cls.own_slot_layout()?;
    if crate::shared_value::SharedSlice::word(layout)
        != ARRAY_LAYOUT.load(std::sync::atomic::Ordering::Relaxed)
    {
        return None;
    }
    let mut buf = Vec::new();
    let mut pack_all = |items: &[Object]| -> Option<()> {
        buf.reserve(items.len() * size);
        let mut packed = [0u8; 8];
        for v in items {
            let n = array_item_write(typecode, v, &mut packed)?;
            buf.extend_from_slice(&packed[..n]);
        }
        Some(())
    };
    match items {
        Some(Object::List(items)) => pack_all(&items.try_borrow().ok()?)?,
        Some(Object::Tuple(items)) => pack_all(items)?,
        Some(Object::Str(text)) if typecode == b'w' => {
            buf.reserve(text.len() * size);
            for c in text.chars() {
                buf.extend_from_slice(&u32::from(c).to_ne_bytes());
            }
        }
        // Whole items' bytes, as `frombytes` takes them (a ragged length
        // is the method's error to raise).
        Some(Object::Bytes(data)) if data.len() % size == 0 => buf = data.to_vec(),
        Some(Object::ByteArray(data)) => {
            let data = data.try_borrow().ok()?;
            if data.len() % size != 0 {
                return None;
            }
            buf = data.clone();
        }
        // An array of the same typecode: a copy of its bytes.
        Some(Object::Instance(source)) => {
            let slots = source.slots.try_borrow().ok()?;
            let (other, data) = array_code_buf(array_values(source, &slots)?)?;
            if other != typecode {
                return None;
            }
            buf = data.try_borrow().ok()?.clone();
        }
        Some(_) => return None,
        None => {}
    }
    // (`_KINDS` and `_INT_RANGES`: an int's range by width and sign.)
    let (kind, lo, hi) = match typecode {
        b'f' | b'd' => (1, Object::Int(0), Object::Int(0)),
        b'w' => (2, Object::Int(0), Object::Int(0)),
        _ => {
            let shift = 64 - 8 * size as u32;
            if typecode.is_ascii_lowercase() {
                (
                    0,
                    Object::Int(i64::MIN >> shift),
                    Object::Int(i64::MAX >> shift),
                )
            } else if shift == 0 {
                (
                    0,
                    Object::Int(0),
                    Object::Long(Rc::new(num_bigint::BigInt::from(u64::MAX))),
                )
            } else {
                (0, Object::Int(0), Object::Int((1i64 << (8 * size)) - 1))
            }
        }
    };
    // (`struct`'s code for an item: its own, or a C `unsigned int`'s for a
    // character.)
    let format = if typecode == b'w' {
        Object::from_static("I")
    } else {
        Object::Str(code.clone())
    };
    let values = [
        Object::Str(code.clone()),
        format,
        Object::Int(size as i64),
        Object::new_bytearray(buf),
        Object::Int(kind),
        lo,
        hi,
    ];
    Some(Object::Instance(Rc::new(
        crate::types::PyInstance::with_slots(
            cls.clone(),
            crate::types::SlotStorage::from_layout_array(layout.clone(), values),
        ),
    )))
}

/// `a.__copy__()` (`copy.copy(a)`) of an instance of the `array` class
/// itself with a numeric typecode: a new array over a copy of its bytes.
fn array_copy_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(inst)] = args else {
        return None;
    };
    let slots = inst.slots.try_borrow().ok()?;
    let values = array_values(inst, &slots)?;
    let (_, buf) = array_code_buf(values)?;
    let run = Object::new_bytearray(buf.try_borrow().ok()?.as_slice());
    array_over(inst, values, run).map(Ok)
}

/// `a + b` of two instances of the `array` class itself with one numeric
/// typecode: a new array over both runs of bytes. (Anything else is the
/// Python method's, which raises for another typecode or type.)
fn array_add_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(a), Object::Instance(b)] = args else {
        return None;
    };
    let (sa, sb) = (a.slots.try_borrow().ok()?, b.slots.try_borrow().ok()?);
    let (va, vb) = (array_values(a, &sa)?, array_values(b, &sb)?);
    let ((ca, ba), (cb, bb)) = (array_code_buf(va)?, array_code_buf(vb)?);
    if ca != cb {
        return None;
    }
    let run = {
        let (x, y) = (ba.try_borrow().ok()?, bb.try_borrow().ok()?);
        let mut joined = Vec::with_capacity(x.len() + y.len());
        joined.extend_from_slice(&x);
        joined.extend_from_slice(&y);
        Object::new_bytearray(joined)
    };
    array_over(a, va, run).map(Ok)
}

/// `a * n` (or `n * a`) of an `array` and a machine int: a new array of
/// its items `n` times over. `None` for a result over a mebibyte, for the
/// Python method to make or refuse.
fn array_mul_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(a), Object::Int(n)] = args else {
        return None;
    };
    let slots = a.slots.try_borrow().ok()?;
    let v = array_values(a, &slots)?;
    let (_, buf) = array_code_buf(v)?;
    let n = usize::try_from((*n).max(0)).ok()?;
    let run = {
        let items = buf.try_borrow().ok()?;
        if items.len().checked_mul(n)? > 1 << 20 {
            return None;
        }
        Object::new_bytearray(items.repeat(n))
    };
    array_over(a, v, run).map(Ok)
}

/// The class version [`unpack_iter_items`] last found the module's own
/// `unpack_iterator` class keeping its own `__iter__` and native
/// `__next__` at.
static UNPACK_ITEMS_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `obj` is an instance of `struct`'s own unpack iterator class
/// (`struct.iter_unpack(fmt, buf)`), which a collection consumes.
pub(crate) fn is_unpack_iterator(obj: &Object) -> bool {
    matches!(obj, Object::Instance(it)
        if std::ptr::from_ref(it.cls_raw()) as usize
            == UNPACK_ITER_CLASS.load(std::sync::atomic::Ordering::Relaxed))
}

/// The chunks still to come of an `unpack_iterator` whose class keeps its
/// own `__iter__` and native `__next__`, as stepping it to its end would
/// give them, for the containers that collect an iterable
/// (`list(struct.iter_unpack(...))`): read in one pass, the iterator left
/// at its end. `None` (the iterator untouched) for anything else.
pub(crate) fn unpack_iter_items(recv: &Object) -> Option<Vec<Object>> {
    use std::sync::atomic::Ordering::Relaxed;
    let Object::Instance(it) = recv else {
        return None;
    };
    let cls = it.cls_raw();
    if std::ptr::from_ref(cls) as usize != UNPACK_ITER_CLASS.load(Relaxed) {
        return None;
    }
    // (Both looked up once per class version.)
    let ver = cls.attr_version.get();
    if ver == 0 || ver != UNPACK_ITEMS_VER.load(Relaxed) {
        match cls.lookup("__iter__") {
            Some(Object::Function(f)) if f.code().qualname == "unpack_iterator.__iter__" => {}
            _ => return None,
        }
        match cls.lookup("__next__") {
            Some(Object::Builtin(b))
                if Rc::as_ptr(&b) as usize == UNPACK_ITER_NEXT.load(Relaxed) => {}
            _ => return None,
        }
        if ver != 0 && !crate::gil::free_threading_enabled() {
            UNPACK_ITEMS_VER.store(ver, Relaxed);
        }
    }
    let layout = cls.own_slot_layout().filter(|layout| {
        crate::shared_value::SharedSlice::word(layout) == UNPACK_ITER_LAYOUT.load(Relaxed)
    })?;
    let mut slots = it.slots.try_borrow_mut().ok()?;
    let [Object::Str(fmt), buffer, _, Object::Int(offset), Object::Int(len)] =
        slots.values_for_layout_mut(layout)?
    else {
        return None;
    };
    let cf = compiled_for(fmt)?;
    let (start, end) = (usize::try_from(*offset).ok()?, usize::try_from(*len).ok()?);
    if cf.size == 0 {
        return None;
    }
    let read = |buf: &[u8]| -> Option<Vec<Object>> {
        if end > buf.len() {
            return None;
        }
        let mut out = Vec::with_capacity(end.saturating_sub(start) / cf.size);
        let mut at = start;
        while at < end {
            if at.checked_add(cf.size)? > buf.len() {
                return None;
            }
            out.push(cf.unpack_tuple_at(buf, at).ok()?);
            at += cf.size;
        }
        Some(out)
    };
    let items = match &*buffer {
        Object::Bytes(b) => read(b)?,
        Object::ByteArray(b) => read(&b.try_borrow().ok()?)?,
        Object::MemoryView(mv) if !mv.released.get() && mv.is_c_contiguous() => {
            mv.with_bytes(read)?
        }
        _ => return None,
    };
    if start < end {
        *offset += (items.len() * cf.size) as i64;
    }
    // (At its end: the buffer's export ends, as the step that finds the
    // end ends it.)
    if !matches!(buffer, Object::Bytes(_)) {
        *buffer = Object::new_bytes(Vec::new());
    }
    Some(items)
}

/// The items of an instance of the `array` class itself (whose `__iter__`
/// is its own), as iterating it would give them, for the containers that
/// collect an iterable (`list(a)`, `tuple(a)`, `sorted(a)`).
pub(crate) fn array_items(recv: &Object) -> Option<Vec<Object>> {
    if !iterates_as_array(recv) {
        return None;
    }
    with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let buf = buf.try_borrow().ok()?;
        buffer_items(typecode, size, &buf)
    })
}

/// The items [`array_items`] gives from the index `at`, at most `limit` of
/// them.
pub(crate) fn array_part(recv: &Object, at: usize, limit: usize) -> Option<Vec<Object>> {
    if !iterates_as_array(recv) {
        return None;
    }
    with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let buf = buf.try_borrow().ok()?;
        let n = buf.len() / size;
        let at = at.min(n);
        let end = at.saturating_add(limit).min(n);
        buffer_items(typecode, size, &buf[at * size..end * size])
    })
}

/// The number of items [`array_part`] has to give.
pub(crate) fn array_len(recv: &Object) -> Option<usize> {
    if !iterates_as_array(recv) {
        return None;
    }
    with_array(recv, |typecode, buf| {
        Some(buf.try_borrow().ok()?.len() / array_item_size(typecode)?)
    })
}

/// Whether `recv` is an instance of the `array` class itself whose
/// `__iter__` is its own (nothing has replaced it).
fn iterates_as_array(recv: &Object) -> bool {
    let Object::Instance(inst) = recv else {
        return false;
    };
    if std::ptr::from_ref(inst.cls_raw()) as usize
        != ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed)
    {
        return false;
    }
    matches!(
        inst.cls_raw().lookup("__iter__"),
        Some(Object::Function(f)) if f.code().qualname == "array.__iter__"
    )
}

/// `sum(a, start)` of an array of machine ints (as [`array_items`] would
/// give them) and an `int` start whose total fits a machine int: added
/// off the buffer, with no item built. `None` for anything else (a float
/// or unicode array, an item or total past the machine range).
///
/// An array of floats (`'d'`, `'f'`) with an `int` or `float` start sums
/// as CPython's float loop does (see [`crate::builtins::neumaier_sum`]):
/// an `int` start and the first item added as `int + float` adds them,
/// the rest compensated, and the total a new float (as CPython's, even
/// for an empty array and a float start).
pub(crate) fn array_int_sum(recv: &Object, start: &Object) -> Option<Object> {
    if !matches!(start, Object::Int(_) | Object::Float(_)) || !iterates_as_array(recv) {
        return None;
    }
    with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let buf = buf.try_borrow().ok()?;
        if matches!(typecode, b'd' | b'f') {
            let item = |raw: &[u8]| match array_item_read(typecode, raw) {
                Some(Object::Float(v)) => Some(v),
                _ => None,
            };
            let mut raws = buf.chunks_exact(size);
            let high = match start {
                Object::Int(i) => *i as f64 + item(raws.next()?)?,
                Object::Float(f) => *f,
                _ => return None,
            };
            // (Every chunk reads: `ok` is a formality.)
            let mut ok = true;
            let values = raws.map(|raw| {
                item(raw).unwrap_or_else(|| {
                    ok = false;
                    0.0
                })
            });
            let total = crate::builtins::neumaier_sum(high, values);
            return ok.then(|| crate::object::fresh_float(total));
        }
        let Object::Int(start) = start else {
            return None;
        };
        let mut total = i128::from(*start);
        for raw in buf.chunks_exact(size) {
            let Object::Int(v) = array_item_read(typecode, raw)? else {
                return None;
            };
            total += i128::from(v);
        }
        Some(Object::Int(i64::try_from(total).ok()?))
    })
}

/// The typecode and buffer of an instance of the `array` class or of a
/// subclass of it (the methods below read the buffer itself, as
/// CPython's C methods do, whatever a subclass overrides).
fn array_instance_parts(recv: &Object) -> Option<(u8, Rc<RefCell<Vec<u8>>>)> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    let array = ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed);
    let cls = inst.cls_raw();
    if std::ptr::from_ref(cls) as usize != array
        && !cls
            .mro
            .borrow()
            .iter()
            .any(|t| Rc::as_ptr(t) as usize == array)
    {
        return None;
    }
    array_parts(recv)
}

/// `on_match(i)` for each item of a numeric array equal to the plain
/// number `value`, in order, until it answers `true`. `None` (having
/// called nothing that matters) when the array or the value isn't one
/// the comparison settles natively.
fn array_matches(
    recv: &Object,
    value: &Object,
    mut on_match: impl FnMut(usize) -> bool,
) -> Option<()> {
    let (typecode, buf) = array_instance_parts(recv)?;
    if !matches!(typecode, b'w' | b'u') && never_a_number(value) {
        return Some(());
    }
    // (Text in an array of characters, a number in one of numbers.)
    if !match value {
        Object::Int(_) | Object::Float(_) | Object::Bool(_) => !matches!(typecode, b'w' | b'u'),
        Object::Str(_) => matches!(typecode, b'w' | b'u'),
        _ => false,
    } {
        return None;
    }
    let size = array_item_size(typecode)?;
    let buf = buf.try_borrow().ok()?;
    // (A caller's answer counts only when the whole scan settles: an
    // item this can't read, or compare, declines it.)
    for (i, raw) in buf.chunks_exact(size).enumerate() {
        let item = array_item_read(typecode, raw)?;
        let equal = match (&item, value) {
            (Object::Int(x), Object::Int(y)) => x == y,
            (Object::Float(x), Object::Float(y)) => x == y,
            _ => crate::plain_compare(&item, value, weavepy_compiler::CompareKind::Eq)?,
        };
        if equal && on_match(i) {
            break;
        }
    }
    Some(())
}

/// Whether `value` is of a built-in type none of whose values equals a
/// number, whoever compares them.
fn never_a_number(value: &Object) -> bool {
    match value {
        Object::None
        | Object::Str(_)
        | Object::Bytes(_)
        | Object::List(_)
        | Object::Tuple(_)
        | Object::Dict(_)
        | Object::Set(_)
        | Object::FrozenSet(_)
        | Object::Range(_)
        | Object::Slice(_) => true,
        Object::Instance(i) => is_plain_array(i),
        _ => false,
    }
}

/// The array class's native `__contains__` (its address), and the class
/// version at which the class was last found to keep it.
static ARRAY_CONTAINS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ARRAY_CONTAINS_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `item in a` for the membership test in compiled code: a plain number
/// in an instance of the `array` class itself, while the class keeps its
/// native `__contains__`. `None` for anything else.
pub(crate) fn array_contains_leaf(
    inst: &crate::types::PyInstance,
    recv: &Object,
    item: &Object,
) -> Option<bool> {
    use std::sync::atomic::Ordering::Relaxed;
    let cls = inst.cls_raw();
    if std::ptr::from_ref(cls) as usize != ARRAY_CLASS.load(Relaxed) {
        return None;
    }
    let ver = cls.attr_version.get();
    if ver == 0 || ver != ARRAY_CONTAINS_VER.load(Relaxed) {
        let want = ARRAY_CONTAINS.load(Relaxed);
        if want == 0
            || !matches!(cls.lookup("__contains__"), Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == want)
        {
            return None;
        }
        ARRAY_CONTAINS_VER.store(ver, Relaxed);
    }
    let mut found = false;
    array_matches(recv, item, |_| {
        found = true;
        true
    })?;
    Some(found)
}

/// The addresses of the native `__getitem__`, `__setitem__` and `__len__`
/// installed on the array class, and the class version all were last
/// found at.
static ARRAY_GETITEM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ARRAY_SETITEM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ARRAY_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ARRAY_GETITEM_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The values of an instance of the `array` class itself while its
/// `__getitem__` and `__len__` are the native ones: its numeric typecode
/// and its buffer, viewed in place.
///
/// # Safety
///
/// No code runs while the views are held.
#[inline(always)]
unsafe fn array_native_buf(
    inst: &crate::types::PyInstance,
) -> Option<(u8, &Rc<crate::sync::RefCell<Vec<u8>>>)> {
    use std::sync::atomic::Ordering::Relaxed;
    let cls = inst.cls_raw();
    if std::ptr::from_ref(cls) as usize != ARRAY_CLASS.load(Relaxed) {
        return None;
    }
    let ver = cls.attr_version.get();
    if ver == 0 || ver != ARRAY_GETITEM_VER.load(Relaxed) {
        array_getitem_still_native(cls, ver)?;
    }
    let layout = cls.own_slot_layout()?;
    if crate::shared_value::SharedSlice::word(layout) != ARRAY_LAYOUT.load(Relaxed) {
        return None;
    }
    // SAFETY: the caller's contract; the array and its buffer are
    // distinct objects.
    let values = unsafe { inst.slots.peek() }?.values_for_layout(layout)?;
    let (Some(Object::Str(code)), Some(Object::ByteArray(buf))) = (values.first(), values.get(3))
    else {
        return None;
    };
    let [typecode] = code.as_bytes() else {
        return None;
    };
    Some((*typecode, buf))
}

/// [`array_native_buf`]'s typecode and buffer.
///
/// # Safety
///
/// No code runs while the view is held.
#[inline(always)]
unsafe fn array_native_view(inst: &crate::types::PyInstance) -> Option<(u8, &[u8])> {
    // SAFETY: the caller's contract.
    unsafe {
        let (typecode, buf) = array_native_buf(inst)?;
        Some((typecode, buf.peek()?))
    }
}

/// How compiled code indexes an instance of the `array` class itself,
/// while its item methods are the native ones: `None` for anything else,
/// or for a typecode it has no loads for (`f`, `u`, `w`).
#[cfg(feature = "jit")]
pub(crate) fn array_buf_kind(inst: &crate::types::PyInstance) -> Option<weavepy_jit::BufKind> {
    use weavepy_jit::BufKind;
    // SAFETY: nothing runs code below.
    let (typecode, _) = unsafe { array_native_buf(inst) }?;
    let wide = array_item_size(typecode)? == 8;
    Some(match typecode {
        b'b' => BufKind::I8,
        b'B' => BufKind::U8,
        b'h' => BufKind::I16,
        b'H' => BufKind::U16,
        b'i' | b'l' | b'q' if !wide => BufKind::I32,
        b'I' | b'L' | b'Q' if !wide => BufKind::U32,
        b'l' | b'q' => BufKind::I64,
        b'L' | b'Q' => BufKind::U64,
        b'd' => BufKind::F64,
        _ => return None,
    })
}

/// The address and count of the items of such an array, if it holds them
/// as `kind`.
///
/// # Safety
///
/// No code runs while the address is held.
#[cfg(feature = "jit")]
pub(crate) unsafe fn array_buf_items(
    inst: &crate::types::PyInstance,
    kind: weavepy_jit::BufKind,
) -> Option<(*const u8, usize)> {
    if array_buf_kind(inst)? != kind {
        return None;
    }
    // SAFETY: the caller's contract.
    let (typecode, buf) = unsafe { array_native_buf(inst) }?;
    let buf = unsafe { buf.peek_mut() }?;
    let len = buf.len() / array_item_size(typecode)?;
    Some((buf.as_mut_ptr().cast_const(), len))
}

/// `len(a)` of an instance of the `array` class itself while its
/// `__len__` is the native one. `None` for anything else.
#[inline]
pub(crate) fn array_len_lane(inst: &crate::types::PyInstance) -> Option<i64> {
    // SAFETY: nothing runs code below.
    let (typecode, buf) = unsafe { array_native_view(inst) }?;
    Some((buf.len() / array_item_size(typecode)?) as i64)
}

/// `a[i]` of an instance of the `array` class itself while its
/// `__getitem__` is the native one, for a numeric item at a plain index
/// in range: the item read off the buffer, as the method reads it.
/// `None`, touching nothing, for anything else (an index out of range
/// included, whose error is the full subscript's).
#[inline]
pub(crate) fn array_index_lane(inst: &crate::types::PyInstance, index: i64) -> Option<Object> {
    // SAFETY: nothing runs code below.
    let (typecode, buf) = unsafe { array_native_view(inst) }?;
    let at = if index < 0 {
        index.checked_add((buf.len() / array_item_size(typecode)?) as i64)?
    } else {
        index
    };
    array_item_at(typecode, buf, usize::try_from(at).ok()?)?
}

/// `a[i] = v` of an instance of the `array` class itself while its
/// `__setitem__` is the native one, for a plain index in range and a
/// plain number the item holds. `None`, touching nothing, for anything
/// else.
#[inline]
pub(crate) fn array_store_lane(
    inst: &crate::types::PyInstance,
    index: i64,
    value: &Object,
) -> Option<()> {
    // SAFETY: nothing runs code below, and the buffer is no other
    // borrow's (`peek_mut` checks).
    let (typecode, buf) = unsafe { array_native_buf(inst) }?;
    let buf = unsafe { buf.peek_mut() }?;
    let mut packed = [0u8; 8];
    let size = match (typecode, value) {
        (b'd', Object::Float(v)) => {
            packed = v.to_ne_bytes();
            8
        }
        _ => array_item_write(typecode, value, &mut packed)?,
    };
    let at = if index < 0 {
        index.checked_add((buf.len() / size) as i64)?
    } else {
        index
    };
    let off = usize::try_from(at).ok()?.checked_mul(size)?;
    buf.get_mut(off..)?
        .get_mut(..size)?
        .copy_from_slice(&packed[..size]);
    Some(())
}

#[cold]
#[inline(never)]
fn array_getitem_still_native(cls: &crate::types::TypeObject, ver: u64) -> Option<()> {
    use std::sync::atomic::Ordering::Relaxed;
    let native = |name: &str, want: usize| {
        want != 0
            && matches!(cls.lookup(name), Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == want)
    };
    if ver == 0
        || crate::gil::free_threading_enabled()
        || !native("__getitem__", ARRAY_GETITEM.load(Relaxed))
        || !native("__setitem__", ARRAY_SETITEM.load(Relaxed))
        || !native("__len__", ARRAY_LEN.load(Relaxed))
    {
        return None;
    }
    ARRAY_GETITEM_VER.store(ver, Relaxed);
    Some(())
}

/// `v in a` for a plain number.
fn array_contains_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, value] = args else {
        return None;
    };
    let mut found = false;
    array_matches(recv, value, |_| {
        found = true;
        true
    })?;
    Some(Ok(Object::Bool(found)))
}

/// `a.count(v)` for a plain number.
fn array_count_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, value] = args else {
        return None;
    };
    let mut n = 0i64;
    array_matches(recv, value, |_| {
        n += 1;
        false
    })?;
    Some(Ok(Object::Int(n)))
}

/// The first index of the plain number `value` in `recv`.
fn array_first_index(recv: &Object, value: &Object) -> Option<Option<usize>> {
    let mut at = None;
    array_matches(recv, value, |i| {
        at = Some(i);
        true
    })?;
    Some(at)
}

/// `a.index(v)` for a plain number the array holds (a miss, and the
/// bounded forms, are the Python method's).
fn array_index_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, value] = args else {
        return None;
    };
    let at = array_first_index(recv, value)??;
    Some(Ok(Object::Int(at as i64)))
}

/// The bytes `lo..hi` of an unexported array's buffer removed.
fn array_drain(buf: &Rc<RefCell<Vec<u8>>>, lo: usize, hi: usize) -> Option<()> {
    if crate::object::bytearray_is_exported(buf) {
        return None;
    }
    buf.try_borrow_mut().ok()?.drain(lo..hi);
    Some(())
}

/// `a.remove(v)` for a plain number the array holds, while no view of
/// it is exported.
fn array_remove_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, value] = args else {
        return None;
    };
    let at = array_first_index(recv, value)??;
    let (typecode, buf) = array_instance_parts(recv)?;
    let size = array_item_size(typecode)?;
    array_drain(&buf, at * size, at * size + size)?;
    Some(Ok(Object::None))
}

/// `a.pop()` and `a.pop(i)` for a plain index in range, while no view
/// of the array is exported.
fn array_pop_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (recv, index) = match args {
        [recv] => (recv, -1),
        [recv, Object::Int(i)] => (recv, *i),
        _ => return None,
    };
    let (typecode, buf) = array_instance_parts(recv)?;
    let size = array_item_size(typecode)?;
    let (off, item) = {
        let b = buf.try_borrow().ok()?;
        let n = (b.len() / size) as i64;
        let at = if index < 0 { index + n } else { index };
        if !(0..n).contains(&at) {
            return None;
        }
        let off = at as usize * size;
        (off, array_item_read(typecode, &b[off..off + size])?)
    };
    array_drain(&buf, off, off + size)?;
    Some(Ok(item))
}

/// `a.insert(i, v)` for a plain index and a plain value the item holds,
/// while no view of the array is exported.
fn array_insert_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, Object::Int(index), value] = args else {
        return None;
    };
    let (typecode, buf) = array_instance_parts(recv)?;
    let mut packed = [0u8; 8];
    let size = array_item_write(typecode, value, &mut packed)?;
    if crate::object::bytearray_is_exported(&buf) {
        return None;
    }
    let mut b = buf.try_borrow_mut().ok()?;
    let n = (b.len() / size) as i64;
    let at = if *index < 0 {
        (*index + n).max(0)
    } else {
        (*index).min(n)
    };
    let off = at as usize * size;
    b.splice(off..off, packed[..size].iter().copied());
    Some(Ok(Object::None))
}

/// `del a[i]` for a plain index in range and `del a[i:j]`, while no view
/// of the array is exported.
fn array_delitem_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, key] = args else {
        return None;
    };
    let (typecode, buf) = array_instance_parts(recv)?;
    let size = array_item_size(typecode)?;
    let len = buf.try_borrow().ok()?.len();
    let (lo, hi) = match key {
        Object::Int(i) => {
            let n = (len / size) as i64;
            let at = if *i < 0 { *i + n } else { *i };
            if !(0..n).contains(&at) {
                return None;
            }
            (at as usize * size, at as usize * size + size)
        }
        Object::Slice(sl) => match array_byte_run(sl, len, size) {
            Some(run) => run,
            None => {
                return array_drop_places_fast(&buf, sl, size).map(|()| Ok(Object::None));
            }
        },
        _ => return None,
    };
    array_drain(&buf, lo, hi)?;
    Some(Ok(Object::None))
}

/// `a.extend(b)` for another array of the same typecode, while no view
/// of `a` is exported.
fn array_extend_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, other] = args else {
        return None;
    };
    let (typecode, buf) = array_instance_parts(recv)?;
    let (other_code, source) = array_instance_parts(other)?;
    if typecode != other_code || crate::object::bytearray_is_exported(&buf) {
        return None;
    }
    // (`a.extend(a)` reads its own bytes first.)
    let data = source.try_borrow().ok()?.clone();
    buf.try_borrow_mut().ok()?.extend_from_slice(&data);
    Some(Ok(Object::None))
}

/// `a.reverse()` of a numeric array: its items swapped end for end, in
/// place.
fn array_reverse_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let (typecode, buf) = array_instance_parts(recv)?;
    let size = array_item_size(typecode)?;
    let mut b = buf.try_borrow_mut().ok()?;
    let n = b.len() / size;
    for i in 0..n / 2 {
        let (lo, hi) = (i * size, (n - 1 - i) * size);
        for k in 0..size {
            b.swap(lo + k, hi + k);
        }
    }
    Some(Ok(Object::None))
}

/// `a.tobytes()`: a copy of the buffer.
fn array_tobytes_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let (_, buf) = array_instance_parts(recv)?;
    let bytes = Object::new_bytes(buf.try_borrow().ok()?.as_slice());
    Some(Ok(bytes))
}

/// Whether two arrays of the `array` class itself with one numeric
/// typecode hold equal items: ints by their bytes, floats by value (a
/// NaN equals nothing, the zeros equal each other).
fn array_items_equal(a: &Object, b: &Object) -> Option<bool> {
    let (typecode, x) = array_instance_parts(a)?;
    let (other_code, y) = array_instance_parts(b)?;
    if typecode != other_code {
        return None;
    }
    array_item_size(typecode)?;
    let (x, y) = (x.try_borrow().ok()?, y.try_borrow().ok()?);
    if !array_all_chars(typecode, &x) || !array_all_chars(typecode, &y) {
        return None;
    }
    Some(match typecode {
        b'f' => {
            let (p, q) = (x.as_chunks::<4>().0, y.as_chunks::<4>().0);
            x.len() == y.len()
                && p.iter()
                    .zip(q)
                    .all(|(p, q)| f32::from_ne_bytes(*p) == f32::from_ne_bytes(*q))
        }
        b'd' => {
            let (p, q) = (x.as_chunks::<8>().0, y.as_chunks::<8>().0);
            x.len() == y.len()
                && p.iter()
                    .zip(q)
                    .all(|(p, q)| f64::from_ne_bytes(*p) == f64::from_ne_bytes(*q))
        }
        _ => *x == *y,
    })
}

/// `a == b` of two arrays (see [`array_items_equal`]).
fn array_eq_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [a, b] = args else {
        return None;
    };
    array_items_equal(a, b).map(|eq| Ok(Object::Bool(eq)))
}

/// `a != b` of two arrays (see [`array_items_equal`]).
fn array_ne_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [a, b] = args else {
        return None;
    };
    array_items_equal(a, b).map(|eq| Ok(Object::Bool(!eq)))
}

/// An item of a numeric array, for [`array_order`]'s comparisons.
#[derive(Clone, Copy)]
enum ArrayNum {
    Int(i128),
    Float(f64),
}

/// The item `raw` holds in an array of `typecode` (a numeric one).
// (A C `long` is 64 bits wide on some targets and 32 on others.)
#[allow(clippy::useless_conversion)]
fn array_num(typecode: u8, raw: &[u8]) -> Option<ArrayNum> {
    use ArrayNum::{Float, Int};
    Some(match typecode {
        b'b' => Int(i8::from_ne_bytes(raw.try_into().ok()?).into()),
        b'B' => Int(u8::from_ne_bytes(raw.try_into().ok()?).into()),
        b'h' => Int(i16::from_ne_bytes(raw.try_into().ok()?).into()),
        b'H' => Int(u16::from_ne_bytes(raw.try_into().ok()?).into()),
        b'i' => Int(i32::from_ne_bytes(raw.try_into().ok()?).into()),
        b'I' => Int(u32::from_ne_bytes(raw.try_into().ok()?).into()),
        b'l' => Int(i64::from(std::ffi::c_long::from_ne_bytes(raw.try_into().ok()?)).into()),
        b'L' => Int(u64::from(std::ffi::c_ulong::from_ne_bytes(raw.try_into().ok()?)).into()),
        b'q' => Int(i64::from_ne_bytes(raw.try_into().ok()?).into()),
        b'Q' => Int(u64::from_ne_bytes(raw.try_into().ok()?).into()),
        b'f' => Float(f32::from_ne_bytes(raw.try_into().ok()?).into()),
        b'd' => Float(f64::from_ne_bytes(raw.try_into().ok()?)),
        b'u' if WCHAR == 2 => Int(u16::from_ne_bytes(raw.try_into().ok()?).into()),
        b'w' | b'u' => Int(u32::from_ne_bytes(raw.try_into().ok()?).into()),
        _ => return None,
    })
}

/// `a < b`, `a <= b`, `a > b` or `a >= b` (`op` 0 to 3) of two numeric
/// arrays of one typecode, as CPython's `array_richcompare` orders them:
/// by the first items that aren't equal (a NaN is unequal to everything
/// and orders no way), else by length. `None` for anything else.
fn array_order(args: &[Object], op: u8) -> Option<Result<Object, RuntimeError>> {
    let [a, b] = args else {
        return None;
    };
    let (typecode, x) = array_instance_parts(a)?;
    let (other_code, y) = array_instance_parts(b)?;
    if typecode != other_code {
        return None;
    }
    let size = array_item_size(typecode)?;
    let (x, y) = (x.try_borrow().ok()?, y.try_borrow().ok()?);
    if !array_all_chars(typecode, &x) || !array_all_chars(typecode, &y) {
        return None;
    }
    let decide = |ord: Option<std::cmp::Ordering>| {
        use std::cmp::Ordering::{Greater, Less};
        Some(Ok(Object::Bool(match (op, ord) {
            (_, None) => false,
            (0, Some(o)) => o == Less,
            (1, Some(o)) => o != Greater,
            (2, Some(o)) => o == Greater,
            (_, Some(o)) => o != Less,
        })))
    };
    // (Integer items are equal exactly when their bytes are: the first
    // differing byte finds the deciding pair. A float's bytes can be
    // equal while it isn't, a NaN, or differ while it is, a zero.)
    let from = if matches!(typecode, b'f' | b'd') {
        0
    } else {
        let n = x.len().min(y.len());
        if std::ptr::eq(x.as_ptr(), y.as_ptr()) {
            n
        } else {
            // (Eight bytes a step to the first differing word.)
            let words = x[..n]
                .as_chunks::<8>()
                .0
                .iter()
                .zip(y[..n].as_chunks::<8>().0);
            let start = words.take_while(|(p, q)| p == q).count() * 8;
            match x[start..n]
                .iter()
                .zip(&y[start..n])
                .position(|(p, q)| p != q)
            {
                Some(at) => (start + at) / size * size,
                None => n,
            }
        }
    };
    for (p, q) in x[from..]
        .chunks_exact(size)
        .zip(y[from..].chunks_exact(size))
    {
        let ord = match (array_num(typecode, p)?, array_num(typecode, q)?) {
            (ArrayNum::Int(p), ArrayNum::Int(q)) if p != q => p.partial_cmp(&q),
            (ArrayNum::Float(p), ArrayNum::Float(q)) if p != q => p.partial_cmp(&q),
            _ => continue,
        };
        return decide(ord);
    }
    decide((x.len() / size).partial_cmp(&(y.len() / size)))
}

/// `a <op> b` of two instances of the `array` class itself with one
/// typecode, off their buffers; `None` for anything else.
pub(crate) fn array_compare(
    a: &Object,
    b: &Object,
    op: weavepy_compiler::CompareKind,
) -> Option<bool> {
    use weavepy_compiler::CompareKind as K;
    let (Object::Instance(x), Object::Instance(y)) = (a, b) else {
        return None;
    };
    if !is_plain_array(x) || !std::ptr::eq(x.cls_raw(), y.cls_raw()) {
        return None;
    }
    let order = match op {
        K::Eq => return array_items_equal(a, b),
        K::NotEq => return array_items_equal(a, b).map(|eq| !eq),
        K::Lt => 0,
        K::LtE => 1,
        K::Gt => 2,
        K::GtE => 3,
    };
    match array_order(&[a.clone(), b.clone()], order)? {
        Ok(Object::Bool(r)) => Some(r),
        _ => None,
    }
}

/// `a += b` of an array and another of its typecode, while no view of `a`
/// is exported: `a` itself, extended.
fn array_iadd_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match array_extend_fast(args)? {
        Ok(_) => Some(Ok(args[0].clone())),
        Err(e) => Some(Err(e)),
    }
}

/// The item at `index` of an instance of the `array` class itself whose
/// item methods are the native ones, `Some(None)` past its end: for the
/// iterators that go through a sequence by index.
pub(crate) fn array_step(seq: &Object, index: usize) -> Option<Option<Object>> {
    let Object::Instance(inst) = seq else {
        return None;
    };
    // SAFETY: nothing runs code while the view is held.
    let (typecode, buf) = unsafe { array_native_view(inst) }?;
    array_item_at(typecode, buf, index)
}

/// The number of items of an instance of the `array` class itself whose
/// item methods are the native ones.
pub(crate) fn array_native_len(inst: &crate::types::PyInstance) -> Option<usize> {
    // SAFETY: nothing runs code while the view is held.
    let (typecode, buf) = unsafe { array_native_view(inst) }?;
    Some(buf.len() / array_item_size(typecode)?)
}

/// `a.buffer_info()` of a numeric array: its buffer's address and its
/// length in items, as the Python method answers through
/// `_ctypes_native.addressof_buffer`.
fn array_buffer_info_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let (addr, n) = with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let buf = buf.try_borrow().ok()?;
        Some((i64::try_from(buf.as_ptr() as usize).ok()?, buf.len() / size))
    })?;
    Some(Ok(Object::new_tuple_array([
        Object::Int(addr),
        Object::Int(n as i64),
    ])))
}

fn array_lt_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    array_order(args, 0)
}

fn array_le_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    array_order(args, 1)
}

fn array_gt_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    array_order(args, 2)
}

fn array_ge_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    array_order(args, 3)
}

/// `a.tolist()` of an array of machine ints or floats: its items read
/// off the buffer into a list. (A unicode array's characters, and an
/// item past the machine range, are the Python method's.)
fn array_tolist_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let items: Vec<Object> = with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let buf = buf.try_borrow().ok()?;
        buffer_items(typecode, size, &buf)
    })?;
    Some(Ok(Object::new_list(items)))
}

/// Every item of an array's buffer `buf` (items of `typecode`, `size`
/// bytes each), as `array_item_read` reads each: the commonest typecodes
/// in loops of their own, into a vector of the exact length. `None` for
/// an item it can't read.
fn buffer_items(typecode: u8, size: usize, buf: &[u8]) -> Option<Vec<Object>> {
    fn each<const N: usize>(buf: &[u8], read: impl Fn([u8; N]) -> Object) -> Vec<Object> {
        let (items, _) = buf.as_chunks::<N>();
        let mut out = Vec::with_capacity(items.len());
        for raw in items {
            out.push(read(*raw));
        }
        out
    }
    Some(match (typecode, size) {
        (b'i' | b'l' | b'q', 4) => each(buf, |b| Object::Int(i64::from(i32::from_ne_bytes(b)))),
        (b'i' | b'l' | b'q', 8) => each(buf, |b| Object::Int(i64::from_ne_bytes(b))),
        (b'I' | b'L', 4) => each(buf, |b| Object::Int(i64::from(u32::from_ne_bytes(b)))),
        (b'B', 1) => each(buf, |b: [u8; 1]| Object::Int(i64::from(b[0]))),
        (b'd', 8) => each(buf, |b| Object::Float(f64::from_ne_bytes(b))),
        (b'f', 4) => each(buf, |b| Object::Float(f64::from(f32::from_ne_bytes(b)))),
        _ => {
            let mut out = Vec::with_capacity(buf.len() / size.max(1));
            for raw in buf.chunks_exact(size) {
                out.push(array_item_read(typecode, raw)?);
            }
            out
        }
    })
}

/// The array iterator class `_array_methods` served last (its address),
/// and the native `__next__` it was given (its address).
static ARRAY_ITER_CLASS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static ARRAY_ITER_NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The version token of the array iterator class when it was last found
/// to keep its native `__next__`.
static ARRAY_NEXT_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// The `array` class version last found to keep its own `__iter__`,
    /// with the iterator class that method makes and the version at which
    /// that class kept its own `__init__`.
    static ARRAY_ITER_MEMO: RefCell<Option<(u64, Rc<crate::types::TypeObject>, u64)>> =
        const { RefCell::new(None) };
}

/// The array iterator class, when `inst`'s class (the `array` class
/// itself, at version `ver`) keeps the `__iter__` that makes one and the
/// iterator class its own `__init__` and two slots.
#[cold]
#[inline(never)]
fn array_iter_class_slow(
    inst: &crate::types::PyInstance,
    ver: u64,
) -> Option<Rc<crate::types::TypeObject>> {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(Object::Function(f)) = inst.cls_raw().lookup("__iter__") else {
        return None;
    };
    if f.code().qualname != "array.__iter__" {
        return None;
    }
    let it_cls = match f
        .globals
        .borrow()
        .get(&crate::object::StrKey("_array_iterator"))
    {
        Some(Object::Type(t)) => t.clone(),
        _ => return None,
    };
    if Rc::as_ptr(&it_cls) as usize != ARRAY_ITER_CLASS.load(Relaxed) {
        return None;
    }
    match it_cls.lookup("__init__") {
        Some(Object::Function(f)) if f.code().qualname == "_array_iterator.__init__" => {}
        _ => return None,
    }
    let layout = it_cls.own_slot_layout()?;
    if layout.len() != 2
        || crate::shared_value::SharedSlice::word(layout) != ARRAY_ITER_LAYOUT.load(Relaxed)
    {
        return None;
    }
    let it_ver = it_cls.attr_version.get();
    ARRAY_ITER_MEMO.with(|m| *m.borrow_mut() = Some((ver, it_cls.clone(), it_ver)));
    Some(it_cls)
}

/// `iter(a)` of an instance of the `array` class itself, for a `for`
/// loop's `GET_ITER` in compiled code: the iterator its `__iter__` makes
/// (over `a` at index 0), built with no Python code running. `None` for
/// anything else.
pub(crate) fn array_iter_lane(v: &Object) -> Option<Object> {
    array_iter_at(v, 0)
}

/// [`array_iter_lane`]'s iterator, at `index`.
pub(crate) fn array_iter_at(v: &Object, index: i64) -> Option<Object> {
    use std::sync::atomic::Ordering::Relaxed;
    let Object::Instance(inst) = v else {
        return None;
    };
    let cls = inst.cls_raw();
    if std::ptr::from_ref(cls) as usize != ARRAY_CLASS.load(Relaxed) {
        return None;
    }
    let ver = cls.attr_version.get();
    let memo = ARRAY_ITER_MEMO.with(|m| match &*m.borrow() {
        Some((v, it_cls, it_ver)) if *v == ver && it_cls.attr_version.peek() == *it_ver => {
            Some(it_cls.clone())
        }
        _ => None,
    });
    let it_cls = match memo {
        Some(it_cls) => it_cls,
        None => array_iter_class_slow(inst, ver)?,
    };
    let layout = it_cls.own_slot_layout()?.clone();
    let slots =
        crate::types::SlotStorage::from_layout_array(layout, [v.clone(), Object::Int(index)]);
    let obj = Object::Instance(Rc::new(crate::types::PyInstance::with_slots(it_cls, slots)));
    crate::gc_trace::track(&obj);
    Some(obj)
}

/// One step of a `for` loop over an instance iterator, where it is an
/// array's.
pub(crate) enum ArrayStep {
    /// The next item, the iterator stepped past it.
    Item(Object),
    /// The end of the array: the iterator gave up its array (handed
    /// over here for the loop to release), as its `__next__` does before
    /// raising `StopIteration`, so it stays exhausted.
    End(Object),
    /// Not an array iterator, or a step for its full `__next__` (a
    /// unicode array's, an item past the machine range, a guarded cell).
    Other,
}

#[cold]
#[inline(never)]
fn array_steps_natively_slow(cls: &crate::types::TypeObject, ver: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let want = ARRAY_ITER_NEXT.load(Relaxed);
    let ok = want != 0
        && matches!(cls.lookup("__next__"), Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == want);
    if ok {
        ARRAY_NEXT_VER.store(ver, Relaxed);
    }
    ok
}

/// A `for` loop's step over `it` in compiled code: an array iterator's
/// next item or its end, read in place off the array's buffer, when its
/// class keeps the native `__next__`. The array is read as it is now (an
/// item appended during the loop is reached, as the method reaches it).
/// Without `may_end`, the end is the full `__next__`'s.
#[inline]
pub(crate) fn array_for_step(it: &crate::types::PyInstance, may_end: bool) -> ArrayStep {
    use std::sync::atomic::Ordering::Relaxed;
    let cls = it.cls_raw();
    if std::ptr::from_ref(cls) as usize != ARRAY_ITER_CLASS.load(Relaxed) {
        return ArrayStep::Other;
    }
    let ver = cls.attr_version.get();
    if ver != ARRAY_NEXT_VER.load(Relaxed)
        && (crate::gil::free_threading_enabled() || !array_steps_natively_slow(cls, ver))
    {
        return ArrayStep::Other;
    }
    array_step_in_place(it, may_end).unwrap_or(ArrayStep::Other)
}

/// Whether `it` is an instance of the array iterator class (one pointer
/// test, before [`array_for_step`]'s own).
#[inline(always)]
pub(crate) fn is_array_iter(it: &crate::types::PyInstance) -> bool {
    std::ptr::from_ref(it.cls_raw()) as usize
        == ARRAY_ITER_CLASS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `it`'s class is the array iterator class while it keeps the
/// native `__next__` ([`array_for_step`]'s checks).
#[inline(always)]
fn array_iter_class_ok(it: &crate::types::PyInstance) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let cls = it.cls_raw();
    if std::ptr::from_ref(cls) as usize != ARRAY_ITER_CLASS.load(Relaxed) {
        return false;
    }
    let ver = cls.attr_version.get();
    ver == ARRAY_NEXT_VER.load(Relaxed)
        || (!crate::gil::free_threading_enabled() && array_steps_natively_slow(cls, ver))
}

/// The next item of an array iterator that [`array_iter_class_ok`]
/// passed, and the index to advance past it, without the step; `None`
/// at the end or for anything the full step takes.
///
/// # Safety
///
/// No Python runs while the index is held, and nothing else views the
/// iterator's cells meanwhile.
// (The index lives in the iterator's slot cell: interior state.)
#[allow(clippy::mut_from_ref)]
#[inline(always)]
unsafe fn array_iter_peek(it: &crate::types::PyInstance) -> Option<(Object, &mut i64)> {
    use std::sync::atomic::Ordering::Relaxed;
    let layout = it.cls_raw().own_slot_layout()?;
    // SAFETY: the caller's contract; the iterator, its array and the
    // array's buffer are distinct objects.
    let its = unsafe { it.slots.peek_mut() }?;
    let [Object::Instance(array), Object::Int(i)] = its.values_for_layout_mut(layout)? else {
        return None;
    };
    let array_layout = array.cls_raw().own_slot_layout()?;
    if crate::shared_value::SharedSlice::word(array_layout) != ARRAY_LAYOUT.load(Relaxed) {
        return None;
    }
    // SAFETY: as above.
    let values = unsafe { array.slots.peek() }?.values_for_layout(array_layout)?;
    let (Some(Object::Str(code)), Some(Object::ByteArray(buf))) = (values.first(), values.get(3))
    else {
        return None;
    };
    let [typecode] = code.as_bytes() else {
        return None;
    };
    // SAFETY: as above.
    let buf = unsafe { buf.peek() }?;
    let v = array_item_at(*typecode, buf, usize::try_from(*i).ok()?)??;
    Some((v, i))
}

/// The array an array iterator steps and the index it is at, when its
/// class keeps the native step; `None` for one that has ended.
pub(crate) fn array_iter_source(it: &crate::types::PyInstance) -> Option<(Object, usize)> {
    if !array_iter_class_ok(it) {
        return None;
    }
    let layout = it.cls_raw().own_slot_layout()?;
    // SAFETY: a read that runs no code and keeps nothing.
    match unsafe { it.slots.peek() }?.values_for_layout(layout)? {
        [array @ Object::Instance(_), Object::Int(i)] => {
            Some((array.clone(), usize::try_from(*i).ok()?))
        }
        _ => None,
    }
}

/// Whether the array iterator `it` is at the end of an array it still
/// holds.
#[cfg(feature = "jit")]
pub(crate) fn array_iter_ended(it: &crate::types::PyInstance) -> bool {
    array_iter_source(it).is_some_and(|(array, at)| {
        with_array(&array, |typecode, buf| {
            // SAFETY: a read that runs no code, ending with the count.
            let n = unsafe { buf.peek() }?.len() / array_item_size(typecode)?;
            Some(at >= n)
        }) == Some(true)
    })
}

/// Whether [`array_for_step`] would give `it`'s next item (not its end)
/// in place: an adapter with several sources (`zip(a, b)`) checks every
/// source before it steps any.
#[inline]
pub(crate) fn array_iter_ready(it: &crate::types::PyInstance) -> bool {
    // SAFETY: a read that runs no code; the index isn't kept.
    array_iter_class_ok(it) && unsafe { array_iter_peek(it) }.is_some()
}

/// `zip(a, b)`'s step over two distinct array iterators that both have an
/// item left: both items, each iterator stepped past its own. `None`,
/// nothing stepped, otherwise.
#[inline]
pub(crate) fn array_iter_pair(
    a: &crate::types::PyInstance,
    b: &crate::types::PyInstance,
) -> Option<(Object, Object)> {
    if std::ptr::eq(a, b) || !array_iter_class_ok(a) || !array_iter_class_ok(b) {
        return None;
    }
    // SAFETY: nothing runs code below; the two iterators are distinct
    // objects, so the two views are of different cells.
    unsafe {
        let (x, i) = array_iter_peek(a)?;
        let (y, j) = array_iter_peek(b)?;
        *i += 1;
        *j += 1;
        Some((x, y))
    }
}

/// The `index`th item of a numeric array's buffer, as
/// [`array_item_read`] reads it, in one dispatch on the typecode:
/// `Some(None)` past the end, `None` for a typecode or an item that
/// read doesn't take.
// (A C `long` is 64 bits wide on some targets and 32 on others.)
#[allow(clippy::useless_conversion)]
#[inline(always)]
fn array_item_at(typecode: u8, buf: &[u8], index: usize) -> Option<Option<Object>> {
    macro_rules! item {
        ($t:ty) => {{
            const SIZE: usize = std::mem::size_of::<$t>();
            let Some(raw) = index
                .checked_mul(SIZE)
                .and_then(|off| buf.get(off..)?.first_chunk::<SIZE>())
            else {
                return Some(None);
            };
            <$t>::from_ne_bytes(*raw)
        }};
    }
    Some(Some(match typecode {
        b'b' => Object::Int(i64::from(item!(i8))),
        b'B' => Object::Int(i64::from(item!(u8))),
        b'h' => Object::Int(i64::from(item!(i16))),
        b'H' => Object::Int(i64::from(item!(u16))),
        b'i' => Object::Int(i64::from(item!(i32))),
        b'I' => Object::Int(i64::from(item!(u32))),
        b'l' => Object::Int(i64::from(item!(std::ffi::c_long))),
        b'q' => Object::Int(item!(i64)),
        // (One past the machine range is a big int: the method's.)
        b'L' => Object::Int(i64::try_from(u64::from(item!(std::ffi::c_ulong))).ok()?),
        b'Q' => Object::Int(i64::try_from(item!(u64)).ok()?),
        b'f' => Object::Float(f64::from(item!(f32))),
        b'd' => Object::Float(item!(f64)),
        b'u' if WCHAR == 2 => array_char(&item!(u16).to_ne_bytes())?,
        b'w' | b'u' => array_char(&item!(u32).to_ne_bytes())?,
        _ => return None,
    }))
}

#[inline(always)]
fn array_step_in_place(it: &crate::types::PyInstance, may_end: bool) -> Option<ArrayStep> {
    use std::sync::atomic::Ordering::Relaxed;
    let layout = it.cls_raw().own_slot_layout()?;
    // SAFETY: no guard is live on the cells (`peek`/`peek_mut` check), no
    // Python runs before the last use, and the iterator, its array and
    // the array's buffer are distinct objects.
    let its = unsafe { it.slots.peek_mut() }?;
    let [held, index] = its.values_for_layout_mut(layout)? else {
        return None;
    };
    let (Object::Instance(array), Object::Int(i)) = (&*held, index) else {
        return None;
    };
    let array_layout = array.cls_raw().own_slot_layout()?;
    if crate::shared_value::SharedSlice::word(array_layout) != ARRAY_LAYOUT.load(Relaxed) {
        return None;
    }
    // SAFETY: as above.
    let values = unsafe { array.slots.peek() }?.values_for_layout(array_layout)?;
    let (Some(Object::Str(code)), Some(Object::ByteArray(buf))) = (values.first(), values.get(3))
    else {
        return None;
    };
    let [typecode] = code.as_bytes() else {
        return None;
    };
    // SAFETY: as above.
    let buf = unsafe { buf.peek() }?;
    match array_item_at(*typecode, buf, usize::try_from(*i).ok()?)? {
        Some(v) => {
            *i += 1;
            Some(ArrayStep::Item(v))
        }
        None if may_end => Some(ArrayStep::End(std::mem::replace(held, Object::None))),
        None => None,
    }
}

/// `a[i]` for a plain index in range, and `a[i:j]` (see
/// [`array_slice_fast`]).
fn array_getitem_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    if let [recv, Object::Slice(sl)] = args {
        return array_slice_fast(recv, sl).map(Ok);
    }
    let [recv, Object::Int(index)] = args else {
        // (What has no `__index__`, refused as the Python method does.)
        return match args {
            [Object::Instance(i), key]
                if never_a_number(key)
                    && std::ptr::from_ref(i.cls_raw()) as usize
                        == ARRAY_CLASS.load(std::sync::atomic::Ordering::Relaxed) =>
            {
                Some(Err(type_error("array indices must be integers")))
            }
            _ => None,
        };
    };
    // (The buffer borrowed where the slots hold it: no count taken.)
    with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let buf = buf.try_borrow().ok()?;
        let n = (buf.len() / size) as i64;
        let at = if *index < 0 { *index + n } else { *index };
        if !(0..n).contains(&at) {
            return None;
        }
        let off = at as usize * size;
        array_item_read(typecode, &buf[off..off + size])
    })
    .map(Ok)
}

/// CPython's error for an int that an item of the array's typecode can't
/// hold: the conversions of its setters have their own words.
fn array_range_error(typecode: u8, value: &Object) -> Option<RuntimeError> {
    use num_traits::{Signed, ToPrimitive};
    // (Whether it's below zero, and its value as a C `long` and as an
    // `unsigned long`, where it has them.)
    let (negative, long, ulong) = match value {
        Object::Int(v) => (*v < 0, Some(*v), u64::try_from(*v).ok()),
        Object::Long(v) => (v.is_negative(), v.to_i64(), v.to_u64()),
        _ => return None,
    };
    const NO_LONG: &str = "Python int too large to convert to C long";
    let side = |v: i64, name: &str| {
        let end = if v < 0 {
            "less than minimum"
        } else {
            "greater than maximum"
        };
        format!("{name} is {end}")
    };
    let words = match (typecode, long) {
        (b'b' | b'B' | b'h' | b'H' | b'i' | b'l', None) => NO_LONG.to_owned(),
        (b'l', _) => NO_LONG.to_owned(),
        (b'b', Some(v)) if i16::try_from(v).is_err() => side(v, "signed short integer"),
        (b'b', Some(v)) => side(v, "signed char"),
        (b'B', Some(v)) => side(v, "unsigned byte integer"),
        (b'h', Some(v)) => side(v, "signed short integer"),
        (b'H', Some(v)) if i32::try_from(v).is_err() => side(v, "signed integer"),
        (b'H', Some(v)) => side(v, "unsigned short"),
        (b'i', Some(v)) => side(v, "signed integer"),
        (b'I' | b'L', _) if negative => "can't convert negative value to unsigned int".to_owned(),
        (b'I', _) if ulong.is_some() => "unsigned int is greater than maximum".to_owned(),
        (b'I' | b'L', _) => "Python int too large to convert to C unsigned long".to_owned(),
        (b'Q', _) if negative => "can't convert negative int to unsigned".to_owned(),
        (b'q' | b'Q', _) => "int too big to convert".to_owned(),
        _ => return None,
    };
    Some(crate::error::overflow_error(words))
}

/// `_array_range_error(typecode, value)`: raises [`array_range_error`].
fn array_raise_range(args: &[Object]) -> Result<Object, RuntimeError> {
    let error = match args {
        [Object::Str(code), value] => match code.as_bytes() {
            [typecode] => array_range_error(*typecode, value),
            _ => None,
        },
        _ => None,
    };
    Err(error.unwrap_or_else(|| crate::error::overflow_error("array item out of range")))
}

/// `_array_check_resize(buffer)`: raises CPython's `BufferError` while a
/// view of the array's `bytearray` is exported.
fn array_check_resize(args: &[Object]) -> Result<Object, RuntimeError> {
    match args {
        [Object::ByteArray(buf)] if crate::object::bytearray_is_exported(buf) => Err(
            crate::error::buffer_error("cannot resize an array that is exporting buffers"),
        ),
        _ => Ok(Object::None),
    }
}

/// Where the items of an extended slice are, of `n`: the first, the step
/// to the next, and how many. `None` for bounds that run code.
fn array_slice_places(sl: &crate::object::PySlice, n: usize) -> Option<(i64, i64, usize)> {
    if ![&sl.start, &sl.stop, &sl.step]
        .iter()
        .all(|v| matches!(v, Object::None | Object::Int(_)))
    {
        return None;
    }
    let (start, _, step, count) = crate::adjust_slice(n as i64, sl).ok()?;
    Some((start, step, count as usize))
}

/// `a[i:j:k] = b` for another array of the same typecode, or `a` itself,
/// with as many items as the slice.
fn array_store_places_fast(
    recv: &Object,
    sl: &crate::object::PySlice,
    value: &Object,
) -> Option<()> {
    let (typecode, buf) = array_parts(recv)?;
    let (other_code, other) = array_parts(value)?;
    if typecode != other_code {
        return None;
    }
    let size = array_item_size(typecode)?;
    // (Read first: it may be the array stored to.)
    let source = other.try_borrow().ok()?.clone();
    let mut target = buf.try_borrow_mut().ok()?;
    let (start, step, count) = array_slice_places(sl, target.len() / size)?;
    if step == 1 || count != source.len() / size {
        return None;
    }
    let mut at = start;
    for item in source.chunks_exact(size) {
        let lo = usize::try_from(at).ok()? * size;
        target.get_mut(lo..lo + size)?.copy_from_slice(item);
        at = at.wrapping_add(step);
    }
    Some(())
}

/// `del a[i:j:k]`, while no view of the array is exported: the items that
/// stay moved down over those that go.
fn array_drop_places_fast(
    buf: &Rc<RefCell<Vec<u8>>>,
    sl: &crate::object::PySlice,
    size: usize,
) -> Option<()> {
    if crate::object::bytearray_is_exported(buf) {
        return None;
    }
    let mut buf = buf.try_borrow_mut().ok()?;
    let (start, step, count) = array_slice_places(sl, buf.len() / size)?;
    if count == 0 {
        return Some(());
    }
    // (From the lowest up, whichever way the slice goes.)
    let first = if step < 0 {
        start + (count as i64 - 1) * step
    } else {
        start
    };
    let (first, step) = (
        usize::try_from(first).ok()?,
        usize::try_from(step.unsigned_abs()).ok()?,
    );
    let mut to = first * size;
    for k in 0..count {
        let from = (first + k * step + 1) * size;
        let until = if k + 1 == count {
            buf.len()
        } else {
            from + (step - 1) * size
        };
        buf.copy_within(from..until, to);
        to += until - from;
    }
    buf.truncate(to);
    Some(())
}

/// `a[i:j] = b` for another array of the same typecode: the run's bytes
/// replaced by `b`'s, in place when the lengths match, and otherwise only
/// while no view of `a` is exported.
fn array_store_run_fast(recv: &Object, sl: &crate::object::PySlice, value: &Object) -> Option<()> {
    let (typecode, buf) = array_parts(recv)?;
    let (other_code, other) = array_parts(value)?;
    if typecode != other_code || Rc::ptr_eq(&buf, &other) {
        return None;
    }
    let size = array_item_size(typecode)?;
    let source = other.try_borrow().ok()?;
    let mut target = buf.try_borrow_mut().ok()?;
    let (lo, hi) = array_byte_run(sl, target.len(), size)?;
    if hi - lo == source.len() && !source.is_empty() {
        target[lo..hi].copy_from_slice(&source);
    } else {
        // (The export registry doesn't read the buffer: checking under the
        // borrow is safe.)
        if crate::object::bytearray_is_exported(&buf) {
            return None;
        }
        target.splice(lo..hi, source.iter().copied());
    }
    Some(())
}

/// `a[i] = v` for a plain index in range and a plain value the item
/// holds: written where it goes. And `a[i:j] = b` (see
/// [`array_store_run_fast`]).
fn array_setitem_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    if let [recv, Object::Slice(sl), value @ Object::Instance(_)] = args {
        return array_store_run_fast(recv, sl, value)
            .or_else(|| array_store_places_fast(recv, sl, value))
            .map(|()| Ok(Object::None));
    }
    let [recv, Object::Int(index), value] = args else {
        return None;
    };
    with_array(recv, |typecode, buf| {
        let mut packed = [0u8; 8];
        let size = array_item_size(typecode)?;
        let mut buf = buf.try_borrow_mut().ok()?;
        let n = (buf.len() / size) as i64;
        let at = if *index < 0 { *index + n } else { *index };
        if !(0..n).contains(&at) {
            return None;
        }
        if array_item_write(typecode, value, &mut packed).is_none() {
            return array_range_error(typecode, value).map(Err);
        }
        let off = at as usize * size;
        buf[off..off + size].copy_from_slice(&packed[..size]);
        Some(Ok(Object::None))
    })
}

/// `a.append(v)` for a plain value: added, or refused with CPython's error
/// (one the item can't hold, or while a view of the array is exported).
fn array_append_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, value] = args else {
        return None;
    };
    let (typecode, buf) = array_parts(recv)?;
    let mut packed = [0u8; 8];
    let Some(size) = array_item_write(typecode, value, &mut packed) else {
        return array_range_error(typecode, value).map(Err);
    };
    if crate::object::bytearray_is_exported(&buf) {
        return Some(array_check_resize(&[Object::ByteArray(buf)]));
    }
    buf.try_borrow_mut()
        .ok()?
        .extend_from_slice(&packed[..size]);
    Some(Ok(Object::None))
}

/// `len(a)`.
fn array_len_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    with_array(recv, |typecode, buf| {
        let size = array_item_size(typecode)?;
        let n = buf.try_borrow().ok()?.len() / size;
        Some(Ok(Object::Int(n as i64)))
    })
}

/// An array iterator's next item while it has one (its end, and an
/// iterator already finished, are the Python method's).
fn array_next_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(it)] = args else {
        return None;
    };
    let read = |array: &Object, index: i64| {
        with_array(array, |typecode, buf| {
            let size = array_item_size(typecode)?;
            let buf = buf.try_borrow().ok()?;
            let off = usize::try_from(index).ok()?.checked_mul(size)?;
            array_item_read(typecode, buf.get(off..off + size)?)
        })
    };
    let mut slots = it.slots.try_borrow_mut().ok()?;
    // (Laid out as the class declares them: read and advanced in place.)
    let layout = it.cls_raw().own_slot_layout()?;
    if crate::shared_value::SharedSlice::word(layout)
        == ARRAY_ITER_LAYOUT.load(std::sync::atomic::Ordering::Relaxed)
    {
        let values = slots.values_for_layout_mut(layout)?;
        let [array, index @ Object::Int(_), ..] = values else {
            return None;
        };
        let Object::Int(i) = *index else {
            return None;
        };
        let item = read(array, i)?;
        *index = Object::Int(i + 1);
        return Some(Ok(item));
    }
    let Object::Int(i) = *slots.get_hinted(1, "_index")? else {
        return None;
    };
    let item = read(slots.get_hinted(0, "_ao")?, i)?;
    *slots.get_hinted_mut(1, "_index")? = Object::Int(i + 1);
    Some(Ok(item))
}

/// An `unpack_iterator`'s next tuple while it has one, or its end's
/// `StopIteration`: the format's fields read at the iterator's offset,
/// which then moves on by the format's size.
fn unpack_iter_next_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(it)] = args else {
        return None;
    };
    match unpack_iter_step_laid(it) {
        Some(Some(v)) => Some(Ok(v)),
        // (The end raises natively: the Python method's raise is a frame
        // and an exception unwound through it.)
        Some(None) => Some(Err(crate::error::stop_iteration())),
        None => unpack_iter_next_named(it),
    }
}

/// The step of the cached `__next__` version of the module's own
/// `unpack_iterator` class (see [`unpack_for_step`]).
static UNPACK_NEXT_VER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A `for` loop's step over `it` in compiled code: an `unpack_iterator`'s
/// next tuple, or `Some(None)` at its end (its buffer let go), when `it`
/// is the module's own iterator class and that class keeps the native
/// `__next__`; `None` (nothing done) otherwise.
#[inline]
pub(crate) fn unpack_for_step(it: &crate::types::PyInstance) -> Option<Option<Object>> {
    use std::sync::atomic::Ordering::Relaxed;
    let cls = it.cls_raw();
    if std::ptr::from_ref(cls) as usize != UNPACK_ITER_CLASS.load(Relaxed) {
        return None;
    }
    let ver = cls.attr_version.get();
    if ver == 0 || ver != UNPACK_NEXT_VER.load(Relaxed) {
        if crate::gil::free_threading_enabled() || !unpack_steps_natively_slow(cls, ver) {
            return None;
        }
    }
    unpack_iter_step_laid(it)
}

#[cold]
#[inline(never)]
fn unpack_steps_natively_slow(cls: &crate::types::TypeObject, ver: u64) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let want = UNPACK_ITER_NEXT.load(Relaxed);
    let ok = ver != 0
        && want != 0
        && matches!(cls.lookup("__next__"), Some(Object::Builtin(b)) if Rc::as_ptr(&b) as usize == want);
    if ok {
        UNPACK_NEXT_VER.store(ver, Relaxed);
    }
    ok
}

/// [`unpack_iter_next_fast`]'s step for an iterator laid out as the
/// module's own class: the next tuple, or `Some(None)` at the end (the
/// buffer's export then let go); `None` (nothing done) for any other
/// layout or a read this doesn't take.
fn unpack_iter_step_laid(it: &crate::types::PyInstance) -> Option<Option<Object>> {
    // The class's own layout, `_fmt, _buffer, _size, _offset, _len`: the
    // slots read and the offset moved in place, under one borrow (nothing
    // below runs code).
    let laid = it.cls_raw().own_slot_layout().filter(|layout| {
        crate::shared_value::SharedSlice::word(layout)
            == UNPACK_ITER_LAYOUT.load(std::sync::atomic::Ordering::Relaxed)
    });
    let layout = laid?;
    let mut slots = it.slots.try_borrow_mut().ok()?;
    let [Object::Str(fmt), buffer, _, Object::Int(offset), Object::Int(len)] =
        slots.values_for_layout_mut(layout)?
    else {
        return None;
    };
    if *offset >= *len {
        // The buffer's export ends with the iteration, as CPython's
        // iterator releases it.
        if !matches!(buffer, Object::Bytes(_)) {
            *buffer = Object::new_bytes(Vec::new());
        }
        return Some(None);
    }
    let cf = compiled_for(fmt)?;
    let off = usize::try_from(*offset).ok()?;
    let read = |buf: &[u8]| {
        if off.checked_add(cf.size)? > buf.len() {
            return None;
        }
        cf.unpack_tuple_at(buf, off).ok()
    };
    let vals = match &*buffer {
        Object::Bytes(b) => read(b)?,
        Object::ByteArray(b) => read(&b.try_borrow().ok()?)?,
        Object::MemoryView(mv) if !mv.released.get() && mv.is_c_contiguous() => {
            mv.with_bytes(read)?
        }
        _ => return None,
    };
    *offset += cf.size as i64;
    Some(Some(vals))
}

/// [`unpack_iter_next_fast`] for an iterator whose class isn't laid out as
/// the module's own: its slots by name.
fn unpack_iter_next_named(it: &crate::types::PyInstance) -> Option<Result<Object, RuntimeError>> {
    // (The class's own layout, `_fmt, _buffer, _size, _offset, _len`, is
    // read at its places; anything else by name.)
    let (fmt, buffer, offset) = {
        let slots = it.slots.try_borrow().ok()?;
        let laid = known_slots(it, &slots, &UNPACK_ITER_LAYOUT);
        let (fmt, offset, len) = match laid {
            Some([f, _, _, o, l]) => (f, o, l),
            _ => (
                slots.get_hinted(0, "_fmt")?,
                slots.get_hinted(3, "_offset")?,
                slots.get_hinted(4, "_len")?,
            ),
        };
        let (Object::Str(fmt), Object::Int(offset), Object::Int(len)) = (fmt, offset, len) else {
            return None;
        };
        if offset >= len {
            return Some(Err(crate::error::stop_iteration()));
        }
        let buffer = match laid {
            Some([_, b, ..]) => b,
            _ => slots.get_hinted(1, "_buffer")?,
        };
        (fmt.clone(), buffer.clone(), *offset)
    };
    let cf = compiled_for(&fmt)?;
    let read = |buf: &[u8]| {
        let off = usize::try_from(offset).ok()?;
        if off.checked_add(cf.size)? > buf.len() {
            return None;
        }
        cf.unpack_tuple_at(buf, off).ok()
    };
    let vals = match &buffer {
        Object::Bytes(b) => read(b)?,
        Object::ByteArray(b) => read(&b.try_borrow().ok()?)?,
        Object::MemoryView(mv) if !mv.released.get() && mv.is_c_contiguous() => {
            mv.with_bytes(read)?
        }
        _ => return None,
    };
    let next = Object::Int(offset + cf.size as i64);
    let mut slots = it.slots.try_borrow_mut().ok()?;
    let laid = it.cls_raw().own_slot_layout().filter(|layout| {
        crate::shared_value::SharedSlice::word(layout)
            == UNPACK_ITER_LAYOUT.load(std::sync::atomic::Ordering::Relaxed)
    });
    let at = match laid {
        Some(layout) => slots.values_for_layout_mut(layout)?.get_mut(3)?,
        None => slots.get_hinted_mut(3, "_offset")?,
    };
    *at = next;
    drop(slots);
    Some(Ok(vals))
}

/// `_all_exact(items, cls)`: whether every item of the list is exactly of
/// the builtin class `cls` (`int` or `float`: `array.fromlist` packs such
/// a list in one call). `False` for any other class or argument.
fn all_exact(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::List(items), Object::Type(cls)] = args else {
        return Ok(Object::Bool(false));
    };
    let bt = crate::builtin_types::builtin_types();
    let items = items.borrow();
    let all = if Rc::ptr_eq(cls, &bt.int_) {
        items
            .iter()
            .all(|v| matches!(v, Object::Int(_) | Object::Long(_)))
    } else {
        Rc::ptr_eq(cls, &bt.float_) && items.iter().all(|v| matches!(v, Object::Float(_)))
    };
    Ok(Object::Bool(all))
}

/// `_unpack_iterator_methods(unpack_iterator)`: the iterator's native
/// step, as `(class, name, method)` triples for the module to assign.
fn unpack_iterator_methods(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls)] = args else {
        return Err(type_error(
            "_unpack_iterator_methods() expects the iterator class",
        ));
    };
    let orig = cls
        .dict
        .borrow()
        .get(&crate::object::StrKey("__next__"))
        .cloned()
        .ok_or_else(|| type_error("_unpack_iterator_methods(): no __next__ to replace"))?;
    if let Some(layout) = cls.own_slot_layout() {
        UNPACK_ITER_LAYOUT.store(
            crate::shared_value::SharedSlice::word(layout),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let next = fast_method(cls, "__next__", unpack_iter_next_fast, orig, false);
    if let Object::Builtin(b) = &next {
        UNPACK_ITER_NEXT.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        UNPACK_ITER_CLASS.store(
            Rc::as_ptr(cls) as usize,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let mut out = vec![Object::new_tuple(vec![
        Object::Type(cls.clone()),
        Object::from_static("__next__"),
        next,
    ])];
    let hint = cls
        .dict
        .borrow()
        .get(&crate::object::StrKey("__length_hint__"))
        .cloned();
    if let Some(hint) = hint {
        out.push(Object::new_tuple(vec![
            Object::Type(cls.clone()),
            Object::from_static("__length_hint__"),
            fast_method(
                cls,
                "__length_hint__",
                unpack_iter_length_hint_fast,
                hint,
                false,
            ),
        ]));
    }
    Ok(Object::new_list(out))
}

/// An `unpack_iterator`'s `__length_hint__`, the chunks still to come, from
/// its own layout's slots (anything else is the Python method's).
fn unpack_iter_length_hint_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Instance(it)] = args else {
        return None;
    };
    let layout = it.cls_raw().own_slot_layout().filter(|layout| {
        crate::shared_value::SharedSlice::word(layout)
            == UNPACK_ITER_LAYOUT.load(std::sync::atomic::Ordering::Relaxed)
    })?;
    let slots = it.slots.try_borrow().ok()?;
    let [_, _, Object::Int(size), Object::Int(offset), Object::Int(len)] =
        slots.values_for_layout(layout)?
    else {
        return None;
    };
    if *size <= 0 {
        return None;
    }
    Some(Ok(Object::Int((len - offset).div_euclid(*size))))
}

/// `_array_methods(array, array_iterator)`: the native item methods of
/// the `array` class and its iterator's native step, as `(class, name,
/// method)` triples for the module to assign (a class attribute
/// assignment keeps the special-method caches right).
fn array_methods(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls), Object::Type(iter_cls)] = args else {
        return Err(type_error(
            "_array_methods() expects the array class and its iterator's",
        ));
    };
    let table: [(&Rc<crate::types::TypeObject>, &'static str, Fast); 28] = [
        (cls, "pop", array_pop_fast),
        (cls, "insert", array_insert_fast),
        (cls, "remove", array_remove_fast),
        (cls, "extend", array_extend_fast),
        (cls, "reverse", array_reverse_fast),
        (cls, "count", array_count_fast),
        (cls, "index", array_index_fast),
        (cls, "tobytes", array_tobytes_fast),
        (cls, "__contains__", array_contains_fast),
        (cls, "__delitem__", array_delitem_fast),
        (cls, "__eq__", array_eq_fast),
        (cls, "__ne__", array_ne_fast),
        (cls, "__lt__", array_lt_fast),
        (cls, "buffer_info", array_buffer_info_fast),
        (cls, "__le__", array_le_fast),
        (cls, "__gt__", array_gt_fast),
        (cls, "__ge__", array_ge_fast),
        (cls, "tolist", array_tolist_fast),
        (cls, "__getitem__", array_getitem_fast),
        (cls, "__add__", array_add_fast),
        (cls, "__iadd__", array_iadd_fast),
        (cls, "__mul__", array_mul_fast),
        (cls, "__rmul__", array_mul_fast),
        (cls, "__copy__", array_copy_fast),
        (cls, "__setitem__", array_setitem_fast),
        (cls, "__len__", array_len_fast),
        (cls, "append", array_append_fast),
        (iter_cls, "__next__", array_next_fast),
    ];
    ARRAY_CLASS.store(
        Rc::as_ptr(cls) as usize,
        std::sync::atomic::Ordering::Relaxed,
    );
    ARRAY_ITER_CLASS.store(
        Rc::as_ptr(iter_cls) as usize,
        std::sync::atomic::Ordering::Relaxed,
    );
    // (Plain constructions build in place: see `array_pure_new`.)
    cls.pure_new.set(Some(array_pure_new));
    for (owner, known) in [(cls, &ARRAY_LAYOUT), (iter_cls, &ARRAY_ITER_LAYOUT)] {
        if let Some(layout) = owner.own_slot_layout() {
            known.store(
                crate::shared_value::SharedSlice::word(layout),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }
    let mut out = Vec::with_capacity(table.len());
    for (owner, name, fast) in table {
        let orig = owner
            .dict
            .borrow()
            .get(&crate::object::StrKey(name))
            .cloned()
            .ok_or_else(|| type_error(format!("_array_methods(): no {name} to replace")))?;
        let method = fast_method(owner, name, fast, orig, false);
        if let ("__next__", Object::Builtin(b)) = (name, &method) {
            ARRAY_ITER_NEXT.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        if let ("__contains__", Object::Builtin(b)) = (name, &method) {
            ARRAY_CONTAINS.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        if let ("__getitem__", Object::Builtin(b)) = (name, &method) {
            ARRAY_GETITEM.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        if let ("__setitem__", Object::Builtin(b)) = (name, &method) {
            ARRAY_SETITEM.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        if let ("__len__", Object::Builtin(b)) = (name, &method) {
            ARRAY_LEN.store(Rc::as_ptr(b) as usize, std::sync::atomic::Ordering::Relaxed);
        }
        out.push(Object::new_tuple(vec![
            Object::Type(owner.clone()),
            Object::from_static(name),
            method,
        ]));
    }
    Ok(Object::new_list(out))
}

/// `_install_struct(Struct)`: serve the exact class's `pack` and
/// `unpack` natively (CPython's `Struct` is a C type), each falling back
/// to the Python method it replaces for every other shape.
fn install_struct(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Type(cls)] = args else {
        return Err(type_error("_install_struct() expects the Struct class"));
    };
    let own = |name: &str| cls.dict.borrow().get(&crate::object::StrKey(name)).cloned();
    let (Some(pack), Some(unpack)) = (own("pack"), own("unpack")) else {
        return Err(type_error("_install_struct(): Struct lacks pack/unpack"));
    };
    install_fast_methods(
        cls,
        [
            ("pack", struct_pack_fast as Fast, pack),
            ("unpack", struct_unpack_fast as Fast, unpack),
        ],
    );
    for (name, fast) in [
        ("unpack_from", struct_unpack_from_fast as Fast),
        ("pack_into", struct_pack_into_fast as Fast),
        ("iter_unpack", struct_iter_unpack_fast as Fast),
    ] {
        if let Some(original) = own(name) {
            install_fast_methods(cls, [(name, fast, original)]);
        }
    }
    cls.bump_attr_version();
    STRUCT_CLASS.store(
        Rc::as_ptr(cls) as usize,
        std::sync::atomic::Ordering::Relaxed,
    );
    Ok(Object::None)
}

/// `pack(fmt, *values)` when every value is one the packer reads directly
/// (a plain int, float, complex, bool, str, bytes or bytearray), else
/// `None` for the wrapper's coercing path, having done nothing.
fn b_pack_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    if !args.get(1..).unwrap_or(&[]).iter().all(|v| {
        matches!(
            v,
            Object::Int(_)
                | Object::Long(_)
                | Object::Bool(_)
                | Object::Float(_)
                | Object::Complex(_)
                | Object::Str(_)
                | Object::Bytes(_)
                | Object::ByteArray(_)
        )
    }) {
        return Ok(Object::None);
    }
    b_pack(args)
}

fn fmt_arg(args: &[Object], idx: usize) -> Result<String, RuntimeError> {
    match args.get(idx) {
        Some(Object::Str(s)) => Ok(s.to_string()),
        Some(Object::Bytes(b)) => Ok(String::from_utf8_lossy(b).into_owned()),
        _ => Err(type_error("format must be a str or bytes-like".to_owned())),
    }
}

/// `f` on the bytes of the bytes-like argument `o`, read where they are
/// (unpacking a few bytes of a large buffer copies none of it).
fn with_buffer<R>(o: &Object, f: impl FnOnce(&[u8]) -> R) -> Result<R, RuntimeError> {
    // (CPython asks for a C-contiguous buffer: a strided view is refused,
    // not gathered.)
    if let Object::MemoryView(mv) = o {
        if mv.released.get() {
            return Err(value_error(
                "operation forbidden on released memoryview object",
            ));
        }
        if !mv.is_c_contiguous() {
            return Err(crate::error::buffer_error(
                "memoryview: underlying buffer is not C-contiguous",
            ));
        }
    }
    o.with_bytes_view(f)
        .ok_or_else(|| type_error("argument must be bytes-like".to_owned()))
}

fn b_calcsize(args: &[Object]) -> Result<Object, RuntimeError> {
    let fmt = fmt_arg(args, 0)?;
    let cf = compiled(&fmt)?;
    Ok(Object::Int(cf.size as i64))
}

/// Return one format character per *value slot* the format consumes, in
/// order (`x` pad bytes contribute nothing; `s`/`p` contribute a single
/// slot; numeric codes contribute `count` slots). The frozen wrapper uses
/// this to coerce each argument through the right protocol (`__index__`
/// for integer codes, `__float__` for floats, `__bool__` for `?`) before
/// handing concrete `int`/`float`/`bool` values to the Rust packer, which
/// has no interpreter access of its own.
fn b_value_codes(args: &[Object]) -> Result<Object, RuntimeError> {
    let fmt = fmt_arg(args, 0)?;
    let cf = compiled(&fmt)?;
    let mut s = String::new();
    for f in &cf.fields {
        match f.code {
            'x' => {}
            's' | 'p' => s.push(f.code),
            c => {
                for _ in 0..f.count {
                    s.push(c);
                }
            }
        }
    }
    Ok(Object::from_str(s))
}

fn b_pack(args: &[Object]) -> Result<Object, RuntimeError> {
    let cf = format_of(args)?;
    let bytes = cf.pack(&args[1..])?;
    Ok(Object::new_bytes(bytes))
}

/// The compiled format `args[0]` names: a `str` by its identity (a call
/// site's literal is one string every call), a bytes-like one by text.
fn format_of(args: &[Object]) -> Result<std::rc::Rc<CompiledFormat>, RuntimeError> {
    if let Some(Object::Str(s)) = args.first() {
        if let Some(cf) = compiled_for(s) {
            return Ok(cf);
        }
    }
    compiled(&fmt_arg(args, 0)?)
}

/// `struct.pack(format, *v)`'s fast half: a `str` format and plain values
/// packed at once; `None` (nothing done) for anything else or any error,
/// which the Python function raises as `struct.error`.
fn pack_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (Some(Object::Str(fmt)), Some(values)) = (args.first(), args.get(1..)) else {
        return None;
    };
    let plain = values.iter().all(|v| {
        matches!(
            v,
            Object::Int(_)
                | Object::Long(_)
                | Object::Bool(_)
                | Object::Float(_)
                | Object::Complex(_)
                | Object::Str(_)
                | Object::Bytes(_)
                | Object::ByteArray(_)
        )
    });
    if !plain {
        return None;
    }
    let bytes = compiled_for(fmt)?.pack(values).ok()?;
    Some(Ok(Object::new_bytes(bytes)))
}

/// The core's answer `r` as the public functions give it: a `ValueError`
/// of its own is a `struct.error` (`error`) with the same words.
fn as_struct_error(
    error: &Rc<crate::types::TypeObject>,
    r: Result<Object, RuntimeError>,
) -> Result<Object, RuntimeError> {
    let Err(RuntimeError::PyException(e)) = &r else {
        return r;
    };
    if e.type_name() != "ValueError" {
        return r;
    }
    let words = Object::from_str(e.message());
    let interp = crate::builtins::reentrant_interp()?;
    let error = interp.build_exception_instance(error.clone(), &[words]);
    Err(RuntimeError::PyException(crate::error::PyException::new(
        error,
    )))
}

/// `_native_pack(python_pack, error)`: the public `struct.pack`, which packs
/// plain values in place (see [`pack_fast`]), raises `error` for those that
/// don't fit, and calls the Python function `python_pack` for anything
/// else.
fn b_native_pack(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback, Object::Type(error)] = args else {
        return Err(type_error(
            "_native_pack() takes the Python pack and struct.error",
        ));
    };
    let (fallback, error) = (fallback.clone(), error.clone());
    let b = Rc::new(BuiltinFn {
        name: "pack",
        binds_instance: false,
        call: Box::new(move |a: &[Object]| match pack_fast(a) {
            Some(r) => r,
            None => {
                if matches!(a.first(), Some(Object::Str(_))) {
                    match b_pack_plain(a) {
                        Ok(Object::None) => {}
                        r => return as_struct_error(&error, r),
                    }
                }
                let interp = crate::builtins::reentrant_interp()?;
                let globals = interp.builtins_dict();
                interp.call(&fallback, a, &[], &globals)
            }
        }),
        call_kw: None,
    });
    crate::leaf_builtins::register_fast(&b, pack_fast);
    Ok(Object::Builtin(b))
}

/// `struct.unpack(format, buffer)`'s fast half: a `str` format over a
/// `bytes` or `bytearray` buffer, read at once; `None` (nothing done) for anything else
/// or any error, which the Python function raises as `struct.error`.
fn unpack_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Str(fmt), buffer] = args else {
        return None;
    };
    let vals = match buffer {
        Object::Bytes(b) => compiled_for(fmt)?.unpack_tuple(b).ok()?,
        Object::ByteArray(b) => compiled_for(fmt)?
            .unpack_tuple(&b.try_borrow().ok()?)
            .ok()?,
        _ => return None,
    };
    Some(Ok(vals))
}

/// `_native_unpack(python_unpack, error)`: the public `struct.unpack`, which
/// reads a `bytes` buffer in place (see [`unpack_fast`]), raises `error`
/// for one of another size, and calls the Python function `python_unpack`
/// for anything else.
fn b_native_unpack(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback, Object::Type(error)] = args else {
        return Err(type_error(
            "_native_unpack() takes the Python unpack and struct.error",
        ));
    };
    let (fallback, error) = (fallback.clone(), error.clone());
    let b = Rc::new(BuiltinFn {
        name: "unpack",
        binds_instance: false,
        call: Box::new(move |a: &[Object]| match unpack_fast(a) {
            Some(r) => r,
            None => {
                if matches!(a, [Object::Str(_), Object::Bytes(_)]) {
                    return as_struct_error(&error, b_unpack(a));
                }
                let interp = crate::builtins::reentrant_interp()?;
                let globals = interp.builtins_dict();
                interp.call(&fallback, a, &[], &globals)
            }
        }),
        call_kw: None,
    });
    crate::leaf_builtins::register_fast(&b, unpack_fast);
    let obj = Object::Builtin(b);
    crate::descr_registry::register_text_signature(&obj, "(format, buffer, /)");
    Ok(obj)
}

fn b_unpack(args: &[Object]) -> Result<Object, RuntimeError> {
    let cf = format_of(args)?;
    // (A `bytes` buffer is read in place.)
    let vals = match &args[1] {
        Object::Bytes(b) => cf.unpack(b)?,
        other => with_buffer(other, |buf| cf.unpack(buf))??,
    };
    Ok(Object::new_tuple(vals))
}

/// Resolve a `pack_into`/`unpack_from` byte offset, matching CPython's
/// `Py_ssize_t` coercion: ints (and `bool`) pass through, an int too big
/// for the platform word is `OverflowError`, and any non-integer is a
/// `TypeError` (test_struct.test_pack_into's bogus-offset cases).
fn ssize_offset(o: &Object) -> Result<i64, RuntimeError> {
    match o {
        Object::Int(n) => Ok(*n),
        Object::Bool(b) => Ok(i64::from(*b)),
        Object::Long(_) => Err(overflow_error(
            "Python int too large to convert to C ssize_t",
        )),
        // (Anything else through `__index__`, as CPython's `n` converter
        // takes it; an object without one is a `TypeError`.)
        other => crate::builtins::coerce_index_i64(other),
    }
}

fn b_pack_into(args: &[Object]) -> Result<Object, RuntimeError> {
    if args.len() < 3 {
        return Err(type_error("pack_into() requires at least 3 arguments"));
    }
    let fmt = fmt_arg(args, 0)?;
    let cf = compiled(&fmt)?;
    let offset = ssize_offset(&args[2])?;
    let bytes = cf.pack(&args[3..])?;
    match &args[1] {
        Object::ByteArray(buf) => {
            let mut buf = buf.borrow_mut();
            // Resolve the (possibly negative) offset against the buffer
            // and bounds-check without growing it — CPython's
            // `pack_into` writes in place and never resizes.
            let off = resolve_buffer_offset(offset, buf.len(), cf.size, "pack_into", true)?;
            buf[off..off + bytes.len()].copy_from_slice(&bytes);
            Ok(Object::None)
        }
        Object::MemoryView(mv) => {
            // Writable buffer-protocol target (e.g. `memoryview(array(...))`).
            if mv.readonly.get() {
                return Err(type_error("cannot modify read-only memory".to_owned()));
            }
            let off = resolve_buffer_offset(offset, mv.len.get(), cf.size, "pack_into", true)?;
            let base = mv.start.get();
            mv.buffer
                .with_write(|b| b[base + off..base + off + bytes.len()].copy_from_slice(&bytes))
                .map(|()| Object::None)
                .ok_or_else(|| type_error("cannot modify read-only memory".to_owned()))
        }
        _ => Err(type_error(
            "argument must be a read-write bytes-like object".to_owned(),
        )),
    }
}

/// Resolve a `pack_into`/`unpack_from` offset against a buffer of
/// `buf_len` bytes, matching CPython's `_struct` boundary diagnostics.
/// `size` is the struct's byte size; `for_pack` toggles the
/// pack- vs unpack-flavoured messages. Returns the non-negative byte
/// offset to start at, or a `struct.error` describing the overflow.
fn resolve_buffer_offset(
    offset: i64,
    buf_len: usize,
    size: usize,
    op: &str,
    for_pack: bool,
) -> Result<usize, RuntimeError> {
    let size_i = size as i128;
    let len_i = buf_len as i128;
    let off = i128::from(offset);
    let resolved = if off < 0 {
        if off + size_i > 0 {
            let verb = if for_pack { "pack" } else { "unpack" };
            let lead = if for_pack {
                "no space to"
            } else {
                "not enough data to"
            };
            return Err(struct_error(format!(
                "{lead} {verb} {size} bytes at offset {offset}"
            )));
        }
        if off + len_i < 0 {
            return Err(struct_error(format!(
                "offset {offset} out of range for {buf_len}-byte buffer"
            )));
        }
        off + len_i
    } else {
        off
    };
    // `resolved` is now non-negative. Check that `size` bytes fit.
    if len_i - resolved < size_i {
        let needed = (resolved as u128) + (size as u128);
        let verb = if for_pack { "packing" } else { "unpacking" };
        return Err(struct_error(format!(
            "{op} requires a buffer of at least {needed} bytes for \
             {verb} {size} bytes at offset {resolved} \
             (actual buffer size is {buf_len})"
        )));
    }
    Ok(resolved as usize)
}

fn b_unpack_from(args: &[Object]) -> Result<Object, RuntimeError> {
    if args.len() < 2 {
        return Err(type_error("unpack_from() requires at least 2 arguments"));
    }
    let fmt = fmt_arg(args, 0)?;
    let cf = compiled(&fmt)?;
    let offset = match args.get(2) {
        Some(o) => ssize_offset(o)?,
        None => 0,
    };
    let vals = with_buffer(&args[1], |buf| {
        let off = resolve_buffer_offset(offset, buf.len(), cf.size, "unpack_from", false)?;
        cf.unpack_from_offset(buf, off).map(|(vals, _)| vals)
    })??;
    Ok(Object::new_tuple(vals))
}

/// `struct.unpack_from(format, buffer, offset=0)`'s fast half: a `str`
/// format over a `bytes`, `bytearray` or live contiguous `memoryview`
/// with a plain `int` offset, read where the bytes are; `None` (nothing
/// done) for anything else or any error, which the Python function raises
/// as `struct.error`.
fn unpack_from_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let (fmt, buffer, offset) = match args {
        [Object::Str(fmt), buffer] => (fmt, buffer, 0),
        [Object::Str(fmt), buffer, Object::Int(offset)] => (fmt, buffer, *offset),
        _ => return None,
    };
    let read = |buf: &[u8]| {
        let cf = compiled_for(fmt)?;
        let off = resolve_buffer_offset(offset, buf.len(), cf.size, "unpack_from", false).ok()?;
        cf.unpack_tuple_at(buf, off).ok()
    };
    let vals = match buffer {
        Object::Bytes(b) => read(b)?,
        Object::ByteArray(b) => read(&b.try_borrow().ok()?)?,
        Object::MemoryView(mv) if !mv.released.get() && mv.is_c_contiguous() => {
            mv.with_bytes(read)?
        }
        // (An `array`'s own bytes.)
        Object::Instance(_) => with_array(buffer, |_, b| read(&b.try_borrow().ok()?))?,
        _ => return None,
    };
    Some(Ok(vals))
}

/// `struct.pack_into(format, buffer, offset, *v)`'s fast half: a `str`
/// format and plain values written into a `bytearray` or a live, writable,
/// contiguous `memoryview` at a plain `int` offset; `None` (nothing done)
/// for anything else or any error.
fn pack_into_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Str(fmt), target, Object::Int(offset), values @ ..] = args else {
        return None;
    };
    if !values
        .iter()
        .all(|v| matches!(v, Object::Int(_) | Object::Bool(_) | Object::Float(_)))
    {
        return None;
    }
    let cf = compiled_for(fmt)?;
    let bytes = cf.pack(values).ok()?;
    let write = |buf: &mut [u8]| {
        let off = resolve_buffer_offset(*offset, buf.len(), cf.size, "pack_into", true).ok()?;
        buf[off..off + bytes.len()].copy_from_slice(&bytes);
        Some(())
    };
    match target {
        Object::ByteArray(b) => write(&mut b.try_borrow_mut().ok()?)?,
        Object::MemoryView(mv)
            if !mv.released.get() && !mv.readonly.get() && mv.is_c_contiguous() =>
        {
            let (start, len) = (mv.start.get(), mv.len.get());
            mv.buffer
                .with_write(|all| write(all.get_mut(start..start + len)?))??;
        }
        _ => return None,
    }
    Some(Ok(Object::None))
}

/// A module function `name` that tries `fast` and calls the Python
/// function `fallback` (with the same arguments) for anything `fast`
/// leaves: the public `struct.unpack_from` and `struct.pack_into`.
fn native_with_fallback(
    name: &'static str,
    fast: fn(&[Object]) -> Option<Result<Object, RuntimeError>>,
    fallback: &Object,
) -> Object {
    let (plain, keyed) = (fallback.clone(), fallback.clone());
    let b = Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: Box::new(move |a: &[Object]| match fast(a) {
            Some(r) => r,
            None => {
                let interp = crate::builtins::reentrant_interp()?;
                let globals = interp.builtins_dict();
                interp.call(&plain, a, &[], &globals)
            }
        }),
        call_kw: Some(Box::new(move |a: &[Object], kw: &[(String, Object)]| {
            if kw.is_empty() {
                if let Some(r) = fast(a) {
                    return r;
                }
            }
            // `unpack_from(fmt, buf, offset=4)`: the offset in its place.
            if let ("unpack_from", [fmt, buf], [(k, offset)]) = (name, a, kw) {
                if k == "offset" {
                    if let Some(r) = fast(&[fmt.clone(), buf.clone(), offset.clone()]) {
                        return r;
                    }
                }
            }
            let interp = crate::builtins::reentrant_interp()?;
            let globals = interp.builtins_dict();
            interp.call(&keyed, a, kw, &globals)
        })),
    });
    crate::leaf_builtins::register_fast(&b, fast);
    if name == "unpack_from" {
        crate::leaf_builtins::register_fast_kw(&b, &["/format", "buffer", "offset"], fast);
    }
    Object::Builtin(b)
}

/// `_native_unpack_from(python_unpack_from)`: the public
/// `struct.unpack_from` (see [`unpack_from_fast`]).
/// `struct.calcsize(format)`'s fast half: a `str` format that compiles.
/// `None` for anything else, whose error the Python function raises.
fn calcsize_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [Object::Str(fmt)] = args else {
        return None;
    };
    let size = i64::try_from(compiled_for(fmt)?.size).ok()?;
    Some(Ok(Object::Int(size)))
}

/// `_native_calcsize(python_calcsize)`: the public `struct.calcsize` (see
/// [`calcsize_fast`]).
fn b_native_calcsize(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback] = args else {
        return Err(type_error("_native_calcsize() takes the Python calcsize"));
    };
    let obj = native_with_fallback("calcsize", calcsize_fast, fallback);
    crate::descr_registry::register_text_signature(&obj, "(format, /)");
    Ok(obj)
}

fn b_native_unpack_from(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback] = args else {
        return Err(type_error(
            "_native_unpack_from() takes the Python unpack_from",
        ));
    };
    let obj = native_with_fallback("unpack_from", unpack_from_fast, fallback);
    crate::descr_registry::register_text_signature(&obj, "(format, /, buffer, offset=0)");
    Ok(obj)
}

/// `_native_pack_into(python_pack_into)`: the public `struct.pack_into`
/// (see [`pack_into_fast`]).
fn b_native_pack_into(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback] = args else {
        return Err(type_error("_native_pack_into() takes the Python pack_into"));
    };
    let obj = native_with_fallback("pack_into", pack_into_fast, fallback);
    crate::descr_registry::register_text_signature(&obj, "(format, buffer, offset, /, *v)");
    Ok(obj)
}

thread_local! {
    /// Each interpreter's `unpack_iterator` class and its slot layout, by
    /// the interpreter's address (see [`b_native_iter_unpack`]); the class
    /// held weakly, so a torn-down interpreter's entry never answers.
    static UNPACK_ITER_CLASSES: std::cell::RefCell<
        Vec<(
            usize,
            crate::sync::Weak<crate::types::TypeObject>,
            crate::shared_value::SharedSlice<DictKey>,
        )>,
    > = const { std::cell::RefCell::new(Vec::new()) };
}

/// `_native_iter_unpack(python_iter_unpack, unpack_iterator)`: the public
/// `struct.iter_unpack` (see [`iter_unpack_fast`]), with the running
/// interpreter's iterator class noted for it.
fn b_native_iter_unpack(args: &[Object]) -> Result<Object, RuntimeError> {
    let [fallback, Object::Type(cls)] = args else {
        return Err(type_error(
            "_native_iter_unpack() takes the Python iter_unpack and the iterator class",
        ));
    };
    let (Some(layout), Some(interp)) = (
        cls.own_slot_layout().cloned(),
        crate::vm_singletons::current_interpreter_ptr(),
    ) else {
        return Ok(fallback.clone());
    };
    UNPACK_ITER_CLASSES.with(|c| {
        let mut c = c.borrow_mut();
        c.retain(|(p, w, _)| *p != interp as usize && w.strong_count() > 0);
        c.push((interp as usize, Rc::downgrade(cls), layout));
    });
    let obj = native_with_fallback("iter_unpack", iter_unpack_fast, fallback);
    crate::descr_registry::register_text_signature(&obj, "(format, buffer, /)");
    Ok(obj)
}

/// `iter_unpack(format, buffer)` over an exact `bytes` or `bytearray`
/// whose length the format's size divides: the iterator built in place, as
/// the Python function's `_make_unpack_iterator` builds it. Anything else
/// (a view, another buffer, an error to raise) is the Python function's.
fn iter_unpack_fast(a: &[Object]) -> Option<Result<Object, RuntimeError>> {
    // (A `bytearray` is the Python constructor's: it holds the buffer
    // through a view, an export that keeps it from being resized.)
    let [Object::Str(fmt), buffer @ Object::Bytes(b)] = a else {
        return None;
    };
    let len = b.len();
    let size = compiled_for(fmt)?.size;
    if size == 0 || len % size != 0 {
        return None;
    }
    let interp = crate::vm_singletons::current_interpreter_ptr()? as usize;
    let (cls, layout) = UNPACK_ITER_CLASSES.with(|c| {
        let c = c.try_borrow().ok()?;
        let (_, w, layout) = c.iter().find(|(p, _, _)| *p == interp)?;
        Some((w.upgrade()?, layout.clone()))
    })?;
    if layout.len() != 5 {
        return None;
    }
    let values = vec![
        Object::Str(fmt.clone()),
        buffer.clone(),
        Object::Int(i64::try_from(size).ok()?),
        Object::Int(0),
        Object::Int(i64::try_from(len).ok()?),
    ];
    let slots = crate::types::SlotStorage::from_layout(layout, values);
    Some(Ok(Object::Instance(Rc::new(
        crate::types::PyInstance::with_slots(cls, slots),
    ))))
}

fn b_iter_unpack(args: &[Object]) -> Result<Object, RuntimeError> {
    let fmt = fmt_arg(args, 0)?;
    let cf = compiled(&fmt)?;
    let groups = with_buffer(&args[1], |buf| cf.iter_unpack(buf))??;
    let items: Vec<Object> = groups.into_iter().map(Object::new_tuple).collect();
    // Frozen wrapper turns this into an iterator; for now we hand
    // back a list so the Python side can `iter(...)` over it.
    Ok(Object::new_list(items))
}
