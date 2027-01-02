//! The `binascii` built-in module.
//!
//! The CPython `binascii` API is a grab-bag of byte-level utilities
//! that grew up around uuencode / yEnc / quoted-printable / CRC-32.
//! We ship the modern-day subset everyday programs actually use:
//!
//! * `b2a_hex` / `hexlify` / `a2b_hex` / `unhexlify` (with the
//!   `sep`/`bytes_per_sep` grouping arguments)
//! * `b2a_base64` / `a2b_base64` (the keyword-only `newline=` /
//!   `strict_mode=` flags the verbatim `base64.py` port relies on, with
//!   the exact CPython padding/validation error messages)
//! * `b2a_uu` / `a2b_uu` (uuencode; line-length byte, `backtick=` zero
//!   padding, "Illegal char"/"Trailing garbage" diagnostics)
//! * `b2a_qp` / `a2b_qp` (quoted-printable; the 76-column soft-wrap,
//!   CRLF detection/normalisation, and `quotetabs=`/`istext=`/`header=`
//!   knobs, ported byte-for-byte from `Modules/binascii.c`)
//! * `crc32` / `crc_hqx`
//! * `Error` / `Incomplete`

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("binascii"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Conversions between binary data and various ASCII encodings."),
        );
        d.insert(
            DictKey(Object::from_static("Error")),
            Object::Type(crate::builtin_types::builtin_types().value_error.clone()),
        );
        d.insert(
            DictKey(Object::from_static("Incomplete")),
            Object::Type(crate::builtin_types::builtin_types().value_error.clone()),
        );
        // Plain positional-only helpers.
        for (name, body) in [
            (
                "a2b_hex",
                a2b_hex as fn(&[Object]) -> Result<Object, RuntimeError>,
            ),
            ("unhexlify", a2b_hex),
            ("a2b_uu", a2b_uu),
            ("crc32", crc32),
            ("crc_hqx", crc_hqx),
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
        // Keyword-aware helpers. `hexlify(data, sep, bytes_per_sep)`,
        // `b2a_base64(data, *, newline=True)`,
        // `a2b_base64(data, *, strict_mode=False)`, the uuencode/
        // quoted-printable pair, etc.
        register_kw(&mut d, "b2a_hex", b2a_hex_kw);
        register_kw(&mut d, "hexlify", b2a_hex_kw);
        // `hexlify(data)`/`b2a_hex(data)` of a `bytes` or `bytearray`: the
        // full body, which then runs no code.
        for name in ["hexlify", "b2a_hex"] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_fast(b, hex_fast);
            }
        }
        register_kw(&mut d, "b2a_base64", b2a_base64_kw);
        register_kw(&mut d, "a2b_base64", a2b_base64_kw);
        register_kw(&mut d, "b2a_uu", b2a_uu_kw);
        register_kw(&mut d, "a2b_qp", a2b_qp_kw);
        register_kw(&mut d, "b2a_qp", b2a_qp_kw);
        // The bodies over a `bytes`, `bytearray` or (for the decoders) `str`
        // argument run no code (only another object's buffer hook could):
        // their positional calls run in place.
        for (name, fast) in [
            ("b2a_base64", b2a_base64_fast as crate::leaf_builtins::Fast),
            ("a2b_base64", a2b_base64_fast),
            ("a2b_hex", a2b_hex_fast),
            ("unhexlify", a2b_hex_fast),
            ("crc32", crc32_fast),
        ] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_fast(b, fast);
            }
        }
        // (And their keyword calls, `b2a_base64(s, newline=False)` as
        // `base64.b64encode` makes it.)
        for (name, names, fast) in [
            (
                "b2a_base64",
                &["/data", "*newline"] as crate::leaf_builtins::KwNames,
                b2a_base64_kw_fast as crate::leaf_builtins::Fast,
            ),
            ("a2b_base64", &["/data", "*strict_mode"], a2b_base64_kw_fast),
        ] {
            if let Some(Object::Builtin(b)) = d.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_fast_kw(b, names, fast);
            }
        }
    }
    Rc::new(PyModule {
        name: "binascii".to_owned(),
        filename: None,
        dict,
    })
}

fn register_kw(
    d: &mut DictData,
    name: &'static str,
    body: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) {
    d.insert(
        DictKey(Object::from_static(name)),
        Object::Builtin(Rc::new(BuiltinFn {
            name,
            binds_instance: false,
            call: crate::plain_args::call(name, move |args| body(args, &[])),
            call_kw: Some(crate::plain_args::call_kw(name, body)),
        })),
    );
}

/// Strict bytes-like extraction for the *encode* (`b2a_*`, `crc*`) side:
/// bytes / bytearray / memoryview / any buffer-protocol object, but **not**
/// `str`. CPython's `b2a_base64`/`hexlify` reject `str` (test_base64's
/// `check_encode_type_errors` asserts `b64encode("")` raises `TypeError`).
fn buffer_bytes(arg: Option<&Object>) -> Result<Vec<u8>, RuntimeError> {
    let obj = match arg {
        Some(o) => o,
        None => {
            return Err(type_error(
                "a bytes-like object is required, not 'NoneType'",
            ))
        }
    };
    // CPython requests a C-contiguous buffer (`PyArg_Parse` `y*`); a strided
    // view such as `memoryview(bytearray(b'...'))[::-2]` raises `BufferError`
    // rather than being silently gathered.
    if let Object::MemoryView(mv) = obj {
        if !mv.is_c_contiguous() {
            return Err(crate::error::buffer_error(
                "memoryview: underlying buffer is not C-contiguous",
            ));
        }
    }
    if let Some(v) = obj.as_bytes_view() {
        return Ok(v);
    }
    if let Object::Instance(_) = obj {
        // A subclass of `bytes`/`bytearray` exposes the inherited buffer
        // through its native payload (CPython's `PyArg_ParseTuple` `t#`);
        // a non-buffer object that nonetheless implements the buffer
        // protocol in Python (`array.array`, custom readers) is read via
        // its `tobytes()` — the WeavePy stand-in for `bf_getbuffer`. This
        // lets `test_base64`/`test_binascii` feed `array('B', …)` and
        // `memoryview(...)` into every codec.
        if let Some(native) = obj.native_value() {
            if let Some(v) = native.as_bytes_view() {
                return Ok(v);
            }
        }
        if let Some(v) = buffer_via_tobytes(obj)? {
            return Ok(v);
        }
    }
    Err(type_error(format!(
        "a bytes-like object is required, not '{}'",
        obj.type_name_owned()
    )))
}

/// Bytes-like extraction for the *decode* (`a2b_*`) side, which also accepts
/// an ASCII `str` (CPython coerces it via the codec's `s#`/`y*` parsing).
fn input_bytes(arg: Option<&Object>) -> Result<Vec<u8>, RuntimeError> {
    if let Some(Object::Str(s)) = arg {
        if !s.is_ascii() {
            return Err(crate::error::value_error(
                "string argument should contain only ASCII characters",
            ));
        }
        return Ok(s.as_bytes().to_vec());
    }
    buffer_bytes(arg)
}

/// Buffer-protocol fallback: if `obj` has a `tobytes()` method (e.g.
/// `array.array`), call it through interpreter reentry — the same pattern
/// `coerce_index_i64` uses for `__index__`. Returns `Ok(None)` when there
/// is no such method so the caller can raise its own `TypeError`.
fn buffer_via_tobytes(obj: &Object) -> Result<Option<Vec<u8>>, RuntimeError> {
    let Some(method) = crate::instance_method(obj, "tobytes") else {
        return Ok(None);
    };
    let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() else {
        return Ok(None);
    };
    // SAFETY: the pointer was published by an enclosing VM frame still live
    // on this thread; the GIL keeps the access exclusive (mirrors
    // `coerce_index_i64`).
    let interp = unsafe { &mut *ptr };
    let globals = interp.builtins_dict();
    let result = interp.call_object_with_globals(&method, &[], &[], &globals)?;
    Ok(result.as_bytes_view())
}

fn truthy_kw(kwargs: &[(String, Object)], key: &str) -> Option<bool> {
    kwargs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.is_truthy())
}

// ---- hex ----

fn hex_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        // (With a separator, and a group size: `hexlify(mac, ":")`.)
        [Object::Bytes(_) | Object::ByteArray(_)]
        | [Object::Bytes(_) | Object::ByteArray(_), Object::Str(_) | Object::Bytes(_)]
        | [Object::Bytes(_) | Object::ByteArray(_), Object::Str(_) | Object::Bytes(_), Object::Int(_)] => {
            Some(b2a_hex_kw(args, &[]))
        }
        _ => None,
    }
}

/// Whether `o` is a `bytes` or `bytearray`, whose bytes the bodies read
/// with no code run.
fn plain_bytes(o: &Object) -> bool {
    matches!(o, Object::Bytes(_) | Object::ByteArray(_))
}

/// `b2a_base64(data)` of plain bytes.
fn b2a_base64_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [d] if plain_bytes(d) => d.with_bytes_view(|b| Ok(b2a_base64_bytes(b, true))),
        _ => None,
    }
}

/// `a2b_base64(data)` of plain bytes or a `str`.
fn a2b_base64_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [Object::Str(s)] if s.is_ascii() => Some(a2b_base64_bytes(s.as_bytes(), false)),
        [d] if plain_bytes(d) => d.with_bytes_view(|b| a2b_base64_bytes(b, false)),
        [Object::Str(_)] => Some(a2b_base64_kw(args, &[])),
        _ => None,
    }
}

/// The keyword half's call of `body` on `data` and its one keyword-only
/// flag (`Unbound` when the call left it out).
fn with_flag(
    data: &Object,
    flag: &Object,
    name: &str,
    body: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) -> Result<Object, RuntimeError> {
    let args = std::slice::from_ref(data);
    match flag {
        Object::Unbound => body(args, &[]),
        f => body(args, &[(name.to_owned(), f.clone())]),
    }
}

/// `b2a_base64(data, *, newline)`'s keyword half, as [`b2a_base64_fast`].
fn b2a_base64_kw_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        // (`b64encode`'s `newline=False`: the flag read in place, the
        // bytes encoded where they lie.)
        [d, nl @ (Object::Bool(_) | Object::Unbound)] if plain_bytes(d) => {
            let newline = !matches!(nl, Object::Bool(false));
            d.with_bytes_view(|b| Ok(b2a_base64_bytes(b, newline)))
        }
        [d, nl] if plain_bytes(d) => Some(with_flag(d, nl, "newline", b2a_base64_kw)),
        _ => None,
    }
}

/// `a2b_base64(data, *, strict_mode)`'s keyword half, as
/// [`a2b_base64_fast`].
fn a2b_base64_kw_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        // (`b64decode`'s `strict_mode=validate`: the flag read in place,
        // the bytes decoded where they lie.)
        [Object::Str(s), st @ (Object::Bool(_) | Object::Unbound)] if s.is_ascii() => Some(
            a2b_base64_bytes(s.as_bytes(), matches!(st, Object::Bool(true))),
        ),
        [d, st @ (Object::Bool(_) | Object::Unbound)] if plain_bytes(d) => {
            d.with_bytes_view(|b| a2b_base64_bytes(b, matches!(st, Object::Bool(true))))
        }
        [d, strict] if plain_bytes(d) || matches!(d, Object::Str(_)) => {
            Some(with_flag(d, strict, "strict_mode", a2b_base64_kw))
        }
        _ => None,
    }
}

/// `unhexlify(data)` of plain bytes or a `str`.
fn a2b_hex_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [d] if plain_bytes(d) || matches!(d, Object::Str(_)) => Some(a2b_hex(args)),
        _ => None,
    }
}

/// `crc32(data[, value])` of plain bytes and an `int`.
fn crc32_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    match args {
        [d] | [d, Object::Int(_)] if plain_bytes(d) => Some(crc32(args)),
        _ => None,
    }
}

/// Sixteen bytes' lowercase hex digits, worked out rather than looked up:
/// each loop is one or two vector operations.
#[inline(always)]
pub(crate) fn hex_digits_16(src: &[u8; 16]) -> [u8; 32] {
    let digit = |n: u8| n + b'0' + if n > 9 { b'a' - b'0' - 10 } else { 0 };
    let (mut hi, mut lo) = ([0u8; 16], [0u8; 16]);
    for k in 0..16 {
        hi[k] = digit(src[k] >> 4);
        lo[k] = digit(src[k] & 15);
    }
    let mut out = [0u8; 32];
    for k in 0..16 {
        out[2 * k] = hi[k];
        out[2 * k + 1] = lo[k];
    }
    out
}

/// `data` as lowercase hex digits, two a byte: sixteen bytes at a time,
/// the rest through a table.
fn hex_encode(data: &[u8]) -> Vec<u8> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = vec![0u8; data.len() * 2];
    let (blocks, rest) = data.as_chunks::<16>();
    let (wide, tail) = out.as_chunks_mut::<32>();
    for (dst, src) in wide.iter_mut().zip(blocks) {
        *dst = hex_digits_16(src);
    }
    // (Fewer than sixteen bytes are left, so their digits are all in the
    // tail.)
    for (pair, &b) in tail.as_chunks_mut::<2>().0.iter_mut().zip(rest) {
        pair[0] = DIGITS[usize::from(b >> 4)];
        pair[1] = DIGITS[usize::from(b & 0x0f)];
    }
    out
}

fn b2a_hex_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    // (A `bytes` or `bytearray` is encoded from its own buffer below, once
    // the separator is read; anything else is checked and copied first.)
    let first = args.first();
    let copied = match first {
        Some(Object::Bytes(_) | Object::ByteArray(_)) => None,
        _ => Some(buffer_bytes(first)?),
    };
    // sep / bytes_per_sep, positional or keyword. CPython:
    // `b2a_hex(data[, sep[, bytes_per_sep=1]])`.
    let sep_obj = args.get(1).cloned().or_else(|| {
        kwargs
            .iter()
            .find(|(k, _)| k == "sep")
            .map(|(_, v)| v.clone())
    });
    let bps = args
        .get(2)
        .cloned()
        .or_else(|| {
            kwargs
                .iter()
                .find(|(k, _)| k == "bytes_per_sep")
                .map(|(_, v)| v.clone())
        })
        .and_then(|o| o.as_i64())
        .unwrap_or(1);

    let sep = match sep_obj {
        None | Some(Object::None) => None,
        Some(o) => {
            // (As CPython's `_Py_strhex_impl` reads it: one character,
            // whose code point binascii takes as the byte up to U+00FF.)
            let one = || value_error("sep must be length 1.");
            let s = match &o {
                Object::Str(s) => {
                    let mut chars = s.chars();
                    match (chars.next(), chars.next()) {
                        (Some(c), None) => u8::try_from(u32::from(c))
                            .map_err(|_| value_error("sep must be ASCII."))?,
                        _ => return Err(one()),
                    }
                }
                Object::Bytes(b) if b.len() == 1 => b[0],
                Object::ByteArray(b) if b.borrow().len() == 1 => b.borrow()[0],
                Object::Bytes(_) | Object::ByteArray(_) => return Err(one()),
                _ => return Err(type_error("sep must be str or bytes.")),
            };
            Some(s)
        }
    };

    let encode = |data: &[u8]| match sep {
        // (A group size of zero leaves the separator out, as CPython's
        // `_Py_strhex_impl` does.)
        Some(sep) if bps != 0 => hex_with_sep(data, sep, bps),
        _ => hex_encode(data),
    };
    let out = match (&copied, first) {
        (Some(data), _) => encode(data),
        (None, Some(obj)) => obj.with_bytes_view(encode).unwrap_or_default(),
        (None, None) => Vec::new(),
    };
    Ok(Object::new_bytes(out))
}

/// `data` as hex digits with `sep` every `bytes_per_sep` *input* bytes
/// (two digits a byte), written once into a buffer of the exact size.
/// Positive groups count from the right, negative from the left, as
/// CPython's `binascii.hexlify` does.
fn hex_with_sep(data: &[u8], sep: u8, bytes_per_sep: i64) -> Vec<u8> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let n = data.len();
    let group = usize::try_from(bytes_per_sep.unsigned_abs()).unwrap_or(usize::MAX);
    if group >= n {
        return hex_encode(data);
    }
    let mut out = Vec::with_capacity(n * 2 + (n - 1) / group);
    // (The first group is the short one when counting from the right.)
    let head = if bytes_per_sep > 0 && !n.is_multiple_of(group) {
        n % group
    } else {
        group
    };
    let (first, rest) = data.split_at(head);
    for (k, chunk) in std::iter::once(first).chain(rest.chunks(group)).enumerate() {
        if k != 0 {
            out.push(sep);
        }
        for &b in chunk {
            out.extend_from_slice(&[DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 0x0f)]]);
        }
    }
    out
}

fn a2b_hex(args: &[Object]) -> Result<Object, RuntimeError> {
    let data = input_bytes(args.first())?;
    if !data.len().is_multiple_of(2) {
        return Err(value_error("Odd-length string"));
    }
    let mut out = vec![0u8; data.len() / 2];
    let (wide, rest) = data.as_chunks::<32>();
    let (blocks, tail) = out.as_chunks_mut::<16>();
    for (dst, src) in blocks.iter_mut().zip(wide) {
        *dst = hex_values_16(src).ok_or_else(bad_digit)?;
    }
    for (dst, pair) in tail.iter_mut().zip(rest.as_chunks::<2>().0) {
        *dst = (hex_value(pair[0])? << 4) | hex_value(pair[1])?;
    }
    Ok(Object::new_bytes(out))
}

fn bad_digit() -> RuntimeError {
    value_error("Non-hexadecimal digit found")
}

/// The sixteen bytes that thirty-two hex digits spell, `None` if one isn't
/// a digit: worked out for all of them together, as [`hex_digits_16`] does.
#[inline(always)]
fn hex_values_16(src: &[u8; 32]) -> Option<[u8; 16]> {
    let mut value = [0u8; 32];
    let mut bad = 0u8;
    for (v, &c) in value.iter_mut().zip(src) {
        let digit = c.wrapping_sub(b'0');
        let letter = (c | 0x20).wrapping_sub(b'a');
        let is_digit = 0u8.wrapping_sub(u8::from(digit < 10));
        let is_letter = 0u8.wrapping_sub(u8::from(letter < 6));
        *v = digit & is_digit | letter.wrapping_add(10) & is_letter;
        bad |= !(is_digit | is_letter);
    }
    let mut out = [0u8; 16];
    for (k, b) in out.iter_mut().enumerate() {
        *b = value[2 * k] << 4 | value[2 * k + 1];
    }
    (bad == 0).then_some(out)
}

fn hex_value(c: u8) -> Result<u8, RuntimeError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(bad_digit()),
    }
}

// ---- base64 ----

/// The standard base64 alphabet's decode table: a byte's 6-bit value, or
/// [`B64_INVALID`] for a byte that isn't a base64 digit (`=`, the pad,
/// included: it's handled separately).
const B64_DECODE: [u8; 256] = {
    let mut t = [B64_INVALID; 256];
    let mut i = 0;
    while i < 64 {
        t[B64_ENCODE[i] as usize] = i as u8;
        i += 1;
    }
    t
};

const B64_INVALID: u8 = 0xFF;

/// [`B64_DECODE`] shifted to each place of a quad, so that a quad's 24 bits
/// are the `|` of four reads; the top byte is set for a byte that isn't a
/// digit.
static B64_DECODE_AT: [[u32; 256]; 4] = {
    let mut t = [[0xFF00_0000; 256]; 4];
    let mut place = 0;
    while place < 4 {
        let mut i = 0;
        while i < 64 {
            t[place][B64_ENCODE[i] as usize] = (i as u32) << (18 - 6 * place);
            i += 1;
        }
        place += 1;
    }
    t
};

const B64_ENCODE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b2a_base64_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let data = buffer_bytes(args.first())?;
    // CPython: `b2a_base64(data, /, *, newline=True)`.
    let newline = truthy_kw(kwargs, "newline").unwrap_or(true);
    Ok(b2a_base64_bytes(&data, newline))
}

/// `data` in base64, with a closing newline when `newline`.
fn b2a_base64_bytes(data: &[u8], newline: bool) -> Object {
    // Whole groups of three bytes first, each written as one quad in
    // place, then the padded remainder.
    let groups = data.len() / 3;
    let mut out = vec![0u8; data.len().div_ceil(3) * 4 + usize::from(newline)];
    for (src, dst) in data
        .as_chunks::<3>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0)
    {
        let n = u32::from(src[0]) << 16 | u32::from(src[1]) << 8 | u32::from(src[2]);
        dst[0] = B64_ENCODE[(n >> 18) as usize];
        dst[1] = B64_ENCODE[(n >> 12 & 0x3f) as usize];
        dst[2] = B64_ENCODE[(n >> 6 & 0x3f) as usize];
        dst[3] = B64_ENCODE[(n & 0x3f) as usize];
    }
    let rest = &data[groups * 3..];
    if !rest.is_empty() {
        let b0 = rest[0];
        let b1 = rest.get(1).copied().unwrap_or(0);
        let dst = &mut out[groups * 4..groups * 4 + 4];
        dst[0] = B64_ENCODE[(b0 >> 2) as usize];
        dst[1] = B64_ENCODE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize];
        dst[2] = if rest.len() > 1 {
            B64_ENCODE[((b1 & 0x0f) << 2) as usize]
        } else {
            b'='
        };
        dst[3] = b'=';
    }
    if newline {
        *out.last_mut().expect("room for the newline") = b'\n';
    }
    Object::new_bytes(out)
}

/// Faithful port of CPython's `binascii_a2b_base64_impl` (Modules/binascii.c):
/// the quad/pad state machine plus the exact strict-mode error messages that
/// `test_binascii` and `base64.b64decode(validate=True)` assert on.
fn a2b_base64_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let data = input_bytes(args.first())?;
    let strict = truthy_kw(kwargs, "strict_mode").unwrap_or(false);
    a2b_base64_bytes(&data, strict)
}

/// `data`'s base64 decoded, strictly when `strict`.
fn a2b_base64_bytes(data: &[u8], strict: bool) -> Result<Object, RuntimeError> {
    // (Room for every quad's bytes, cut back to what was written below.)
    let mut out = vec![0u8; data.len().div_ceil(4) * 3];
    let mut quad_pos: i32 = 0;
    let mut leftchar: u8 = 0;
    let mut pads: i32 = 0;

    // The leading run of whole quads of base64 digits, the bulk of any
    // well-formed input, three bytes at a time; the state machine below
    // takes over at the first quad holding anything else.
    let mut done = 0;
    let at = &B64_DECODE_AT;
    for (quad, dst) in data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<3>().0)
    {
        let n = at[0][usize::from(quad[0])]
            | at[1][usize::from(quad[1])]
            | at[2][usize::from(quad[2])]
            | at[3][usize::from(quad[3])];
        if n > 0x00FF_FFFF {
            break;
        }
        let [_, a, b, c] = n.to_be_bytes();
        *dst = [a, b, c];
        done += 4;
    }
    out.truncate(done / 4 * 3);

    for (i, &this_ch) in data.iter().enumerate().skip(done) {
        if this_ch == b'=' {
            // Pad handling (RFC 4648 §3.3). A *valid* pad — one that closes
            // a quad that already holds ≥ 2 data chars — is consumed and we
            // keep going; lenient mode also silently swallows leading/excess
            // pads. Only strict mode rejects malformed padding.
            pads += 1;
            if quad_pos >= 2 && quad_pos + pads <= 4 {
                continue;
            }
            if !strict {
                continue;
            }
            if quad_pos == 1 {
                // Falls through to the length error below.
                break;
            }
            return Err(value_error(if quad_pos == 0 && i == 0 {
                "Leading padding not allowed"
            } else {
                "Excess padding not allowed"
            }));
        }

        let val = B64_DECODE[this_ch as usize];
        if val == B64_INVALID {
            if strict {
                return Err(value_error("Only base64 data is allowed"));
            }
            continue;
        }
        // A real data char following pad chars: in strict mode this is
        // either trailing data after a complete quad, or discontinuous
        // padding. Lenient mode just resumes decoding.
        if pads != 0 && strict {
            return Err(value_error(if quad_pos + pads == 4 {
                "Excess data after padding"
            } else {
                "Discontinuous padding not allowed"
            }));
        }
        pads = 0;
        match quad_pos {
            0 => {
                quad_pos = 1;
                leftchar = val;
            }
            1 => {
                quad_pos = 2;
                out.push((leftchar << 2) | (val >> 4));
                leftchar = val & 0x0f;
            }
            2 => {
                quad_pos = 3;
                out.push((leftchar << 4) | (val >> 2));
                leftchar = val & 0x03;
            }
            _ => {
                quad_pos = 0;
                out.push((leftchar << 6) | val);
                leftchar = 0;
            }
        }
    }

    if quad_pos == 1 {
        // Exactly one extra non-pad char: no byte string encodes to this.
        let ndata = out.len() as i64 / 3 * 4 + 1;
        return Err(value_error(format!(
            "Invalid base64-encoded string: number of data characters ({ndata}) cannot be 1 more than a multiple of 4"
        )));
    }
    if quad_pos != 0 && quad_pos + pads < 4 {
        return Err(value_error("Incorrect padding"));
    }
    Ok(Object::new_bytes(out))
}

// ---- CRC ----

fn crc32(args: &[Object]) -> Result<Object, RuntimeError> {
    let data = buffer_bytes(args.first())?;
    let init = match args.get(1) {
        Some(Object::Int(n)) => *n as u32,
        None | Some(Object::None) => 0,
        _ => return Err(type_error("crc32: seed must be int")),
    };
    let mut hasher = crc32fast::Hasher::new_with_initial(init);
    hasher.update(&data);
    Ok(Object::Int(i64::from(hasher.finalize())))
}

fn crc_hqx(args: &[Object]) -> Result<Object, RuntimeError> {
    // Mac BinHex CRC-16/HQX. Used by a handful of legacy formats; we
    // implement the canonical polynomial for completeness. Both arguments
    // are required (`test_crc_hqx` asserts `crc_hqx(b'')` — one arg — is a
    // `TypeError`).
    if args.len() < 2 {
        return Err(type_error(format!(
            "crc_hqx() takes exactly 2 arguments ({} given)",
            args.len()
        )));
    }
    let data = buffer_bytes(args.first())?;
    let init = match args.get(1) {
        Some(Object::Int(n)) => *n as u16,
        Some(Object::None) => 0,
        _ => return Err(type_error("crc_hqx: seed must be int")),
    };
    let mut crc = init;
    for &b in &data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            if crc & 0x8000 != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    Ok(Object::Int(i64::from(crc)))
}

// ---- uuencode (b2a_uu / a2b_uu) ----

/// Decode one uuencoded line. Faithful port of CPython's
/// `binascii_a2b_uu_impl`: the first byte carries the binary length
/// (`(c - ' ') & 0o77`); the remainder are 6-bit groups, with newlines and
/// short lines treated as zero padding. A data byte outside `[' ', '`']`
/// is an "Illegal char"; non-whitespace past the declared length is
/// "Trailing garbage".
fn a2b_uu(args: &[Object]) -> Result<Object, RuntimeError> {
    let data = input_bytes(args.first())?;
    // 3.14 (gh-129349): an empty input has no length byte and is an error
    // (3.13 decoded it to `b''`).
    if data.is_empty() {
        return Err(value_error("Missing length byte"));
    }
    let bin_len = i64::from(data[0].wrapping_sub(b' ') & 0o77);
    let rest = &data[1..];

    let mut out = Vec::with_capacity(bin_len.max(0) as usize);
    let mut leftchar: u32 = 0;
    let mut leftbits: i32 = 0;
    let mut produced: i64 = 0;
    let mut i = 0usize;
    while produced < bin_len {
        let have = i < rest.len();
        let c = if have { rest[i] } else { 0 };
        // Whitespace / end-of-data shifts in zero bits (CPython assumes
        // trailing spaces were eaten by some mailer); anything below ' '
        // or above '`' is rejected outright.
        let this_ch: u8 = if !have || c == b'\n' || c == b'\r' {
            0
        } else if !(b' '..=b' ' + 64).contains(&c) {
            return Err(value_error("Illegal char"));
        } else {
            c.wrapping_sub(b' ') & 0o77
        };
        i += 1;
        leftchar = (leftchar << 6) | u32::from(this_ch);
        leftbits += 6;
        if leftbits >= 8 {
            leftbits -= 8;
            out.push(((leftchar >> leftbits) & 0xff) as u8);
            leftchar &= (1u32 << leftbits) - 1;
            produced += 1;
        }
    }
    // Whatever remains on the line must be padding/whitespace.
    while i < rest.len() {
        let c = rest[i];
        if c != b' ' && c != b' ' + 64 && c != b'\n' && c != b'\r' {
            return Err(value_error("Trailing garbage"));
        }
        i += 1;
    }
    Ok(Object::new_bytes(out))
}

/// Uuencode a chunk (≤ 45 bytes). Faithful port of
/// `binascii_b2a_uu_impl`: emit the length byte, pack 8-bit input into
/// 6-bit output groups, and append a courtesy newline. With `backtick=True`
/// a zero group is written as `` ` `` instead of a space.
fn b2a_uu_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    reject_unknown_kwargs("b2a_uu", kwargs, &["backtick"])?;
    // `backtick` is keyword-only in CPython (`data: Py_buffer / *`), so a
    // second positional argument is a TypeError (`test_uu` asserts
    // `b2a_uu(b"", True)` raises).
    if args.len() > 1 {
        return Err(type_error(format!(
            "b2a_uu() takes at most 1 positional argument ({} given)",
            args.len()
        )));
    }
    let data = buffer_bytes(args.first())?;
    let backtick = truthy_kw(kwargs, "backtick").unwrap_or(false);

    let bin_len = data.len();
    if bin_len > 45 {
        return Err(value_error("At most 45 bytes at once"));
    }

    let mut out = Vec::with_capacity(2 + bin_len.div_ceil(3) * 4);
    if backtick && bin_len == 0 {
        out.push(b'`');
    } else {
        out.push(b' ' + bin_len as u8);
    }

    let mut leftchar: u32 = 0;
    let mut leftbits: i32 = 0;
    let mut idx = 0usize;
    let mut remaining = bin_len as i64;
    while remaining > 0 || leftbits != 0 {
        if remaining > 0 {
            leftchar = (leftchar << 8) | u32::from(data[idx]);
        } else {
            leftchar <<= 8;
        }
        leftbits += 8;
        while leftbits >= 6 {
            let this_ch = ((leftchar >> (leftbits - 6)) & 0x3f) as u8;
            leftbits -= 6;
            if backtick && this_ch == 0 {
                out.push(b'`');
            } else {
                out.push(this_ch + b' ');
            }
        }
        remaining -= 1;
        idx += 1;
    }
    out.push(b'\n');
    Ok(Object::new_bytes(out))
}

// ---- quoted-printable (b2a_qp / a2b_qp) ----

fn is_qp_hex(c: u8) -> bool {
    c.is_ascii_hexdigit()
}

fn qp_hex_val(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'A'..=b'F' => c - b'A' + 10,
        b'a'..=b'f' => c - b'a' + 10,
        _ => 0,
    }
}

fn qp_to_hex(ch: u8) -> [u8; 2] {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    [H[(ch >> 4) as usize], H[(ch & 0x0f) as usize]]
}

/// Decode quoted-printable. Faithful port of `binascii_a2b_qp_impl`,
/// including the quirky soft-break handling for a lone `=\r` (everything up
/// to and including the next `\n` is dropped) and the "broken python qp"
/// `==` case.
fn a2b_qp_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    reject_unknown_kwargs("a2b_qp", kwargs, &["data", "header"])?;
    let data_obj = positional_or_kw(args, kwargs, 0, "data");
    let data = input_bytes(data_obj.as_ref())?;
    let header = positional_or_kw(args, kwargs, 1, "header").is_some_and(|o| o.is_truthy());

    let n = data.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0usize;
    while i < n {
        let c = data[i];
        if c == b'=' {
            i += 1;
            if i >= n {
                break;
            }
            let d = data[i];
            if d == b'\n' || d == b'\r' {
                // Soft line break. A bare '\r' (no following '\n') makes
                // CPython skip everything up to the next newline.
                if d != b'\n' {
                    while i < n && data[i] != b'\n' {
                        i += 1;
                    }
                }
                if i < n {
                    i += 1;
                }
            } else if d == b'=' {
                out.push(b'=');
                i += 1;
            } else if i + 1 < n && is_qp_hex(d) && is_qp_hex(data[i + 1]) {
                out.push((qp_hex_val(d) << 4) | qp_hex_val(data[i + 1]));
                i += 2;
            } else {
                // Not a valid escape: emit a literal '=' and reprocess the
                // following character on the next iteration (note: `i` is
                // intentionally left pointing at it).
                out.push(b'=');
            }
        } else if header && c == b'_' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    Ok(Object::new_bytes(out))
}

/// Encode quoted-printable. Faithful port of `binascii_b2a_qp_impl`: detect
/// CRLF vs bare-LF line endings up front and normalise to it, soft-wrap at
/// 76 columns, quote end-of-line whitespace, and honour
/// `quotetabs`/`istext`/`header`.
fn b2a_qp_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    reject_unknown_kwargs("b2a_qp", kwargs, &["data", "quotetabs", "istext", "header"])?;
    let data_obj = positional_or_kw(args, kwargs, 0, "data");
    let data = buffer_bytes(data_obj.as_ref())?;
    let quotetabs = positional_or_kw(args, kwargs, 1, "quotetabs").is_some_and(|o| o.is_truthy());
    let istext = positional_or_kw(args, kwargs, 2, "istext").is_none_or(|o| o.is_truthy());
    let header = positional_or_kw(args, kwargs, 3, "header").is_some_and(|o| o.is_truthy());

    const MAXLINESIZE: i64 = 76;
    let n = data.len();
    // CRLF detection: the first '\n' immediately preceded by '\r' switches
    // the whole output to CRLF line ends (a CPython side effect).
    let crlf = data
        .iter()
        .position(|&b| b == b'\n')
        .is_some_and(|p| p > 0 && data[p - 1] == b'\r');

    let mut out: Vec<u8> = Vec::new();
    let mut linelen: i64 = 0;
    let mut i = 0usize;
    while i < n {
        let c = data[i];
        let needs_quote = c > 126
            || c == b'='
            || (header && c == b'_')
            || (c == b'.'
                && linelen == 0
                && (i + 1 == n
                    || data[i + 1] == b'\n'
                    || data[i + 1] == b'\r'
                    || data[i + 1] == 0))
            || (!istext && (c == b'\r' || c == b'\n'))
            || ((c == b'\t' || c == b' ') && i + 1 == n)
            || (c < 33 && c != b'\r' && c != b'\n' && (quotetabs || (c != b'\t' && c != b' ')));
        if needs_quote {
            if linelen + 3 >= MAXLINESIZE {
                out.push(b'=');
                if crlf {
                    out.push(b'\r');
                }
                out.push(b'\n');
                linelen = 0;
            }
            out.push(b'=');
            let h = qp_to_hex(c);
            out.push(h[0]);
            out.push(h[1]);
            i += 1;
            linelen += 3;
        } else if istext && (c == b'\n' || (i + 1 < n && c == b'\r' && data[i + 1] == b'\n')) {
            linelen = 0;
            // Protect against trailing whitespace by quoting the byte we
            // already emitted just before this newline.
            if let Some(&last) = out.last() {
                if last == b' ' || last == b'\t' {
                    let li = out.len() - 1;
                    out[li] = b'=';
                    let h = qp_to_hex(last);
                    out.push(h[0]);
                    out.push(h[1]);
                }
            }
            if crlf {
                out.push(b'\r');
            }
            out.push(b'\n');
            if c == b'\r' {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            if i + 1 != n && data[i + 1] != b'\n' && linelen + 1 >= MAXLINESIZE {
                out.push(b'=');
                if crlf {
                    out.push(b'\r');
                }
                out.push(b'\n');
                linelen = 0;
            }
            linelen += 1;
            if header && c == b' ' {
                out.push(b'_');
            } else {
                out.push(c);
            }
            i += 1;
        }
    }
    Ok(Object::new_bytes(out))
}

/// Fetch an argument that may be given positionally (at `pos`) or by keyword
/// (`name`), preferring the positional form.
fn positional_or_kw(
    args: &[Object],
    kwargs: &[(String, Object)],
    pos: usize,
    name: &str,
) -> Option<Object> {
    args.get(pos).cloned().or_else(|| {
        kwargs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    })
}

/// Reject any keyword not in `allowed` with a `TypeError`, matching the
/// CPython argument-clinic behaviour (`test_qp` feeds `b2a_qp(foo="bar")`
/// and `a2b_qp(**{1:1})` expecting `TypeError`).
fn reject_unknown_kwargs(
    func: &str,
    kwargs: &[(String, Object)],
    allowed: &[&str],
) -> Result<(), RuntimeError> {
    for (k, _) in kwargs {
        if !allowed.contains(&k.as_str()) {
            return Err(type_error(format!(
                "{func}() got an unexpected keyword argument '{k}'"
            )));
        }
    }
    Ok(())
}
