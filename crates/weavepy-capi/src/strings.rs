//! `PyUnicode_*` (str), `PyBytes_*`, `PyByteArray_*`.
//!
//! Strings are UTF-8 throughout. CPython's "raw `wchar_t` /
//! `PEP 393` compact representation" is hidden behind these helpers
//! — for the common path (ASCII / UTF-8) we expose the underlying
//! buffer directly via [`PyUnicode_AsUTF8`] without copying.

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::ptr;
use weavepy_vm::shared_value::{SharedSlice, SharedStr, ThinArc, WeakSlice};
use weavepy_vm::sync::Rc;

use weavepy_vm::object::Object;

use crate::object::{PyObject, PySsizeT};
use crate::peek::Arg;

// ----------------------------------------------------------------
// PyUnicode (str).
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromString(s: *const c_char) -> *mut PyObject {
    if s.is_null() {
        return ptr::null_mut();
    }
    text_of(unsafe { CStr::from_ptr(s) }.to_bytes())
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromStringAndSize(
    s: *const c_char,
    n: PySsizeT,
) -> *mut PyObject {
    if s.is_null() && n != 0 {
        return ptr::null_mut();
    }
    let len = n.max(0) as usize;
    let slice = if s.is_null() {
        b""
    } else {
        unsafe { std::slice::from_raw_parts(s as *const u8, len) }
    };
    text_of(slice)
}

/// The string of the UTF-8 `text`. CPython decodes strictly
/// (`PyUnicode_DecodeUTF8Stateful(u, size, NULL, NULL)`) and raises
/// `UnicodeDecodeError` on malformed input.
fn text_of(text: &[u8]) -> *mut PyObject {
    match crate::texts::utf8(text) {
        Some(text) => crate::texts::make(text),
        None => decode_capi(text, "utf-8", "strict"),
    }
}

/// Decode raw bytes through the VM codec engine and hand back an owned
/// `str` pointer — the engine honours every error handler (`surrogatepass`
/// produces a `WStr` carrying lone surrogates) and raises the faithful
/// `UnicodeDecodeError` on strict failures.
fn decode_capi(slice: &[u8], encoding: &str, errors: &str) -> *mut PyObject {
    match weavepy_vm::stdlib::codecs_mod::decode_bytes_obj(slice, encoding, errors) {
        Ok(o) => crate::object::into_owned(o),
        Err(e) => {
            crate::errors::set_pending_from_runtime(e);
            ptr::null_mut()
        }
    }
}

/// Non-null C string → owned `&str`-ish, with a default for NULL.
unsafe fn cstr_or(p: *const c_char, default: &str) -> std::borrow::Cow<'_, str> {
    if p.is_null() {
        std::borrow::Cow::Borrowed(default)
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy()
    }
}

// Cache of NUL-terminated copies so that `PyBytes_AsString` on a
// value-crossed bytes returns a stable pointer: a process-global table
// keyed by the VM `Rc`'s data pointer, holding a `Weak` liveness handle.
// (A string's own text ends with a NUL: `SharedStr::as_c_text`.)
//
// Process-global (RFC 0047, wave 5): C extensions retain the returned
// `char*` beyond the calling thread's lifetime, so a per-thread pin list
// would dangle every pointer minted on a `threading.Thread` when that
// thread exits.
//
// Bounded (RFC 0076 WS3): entries dedupe by `Rc` identity, and once the
// table holds more than [`CSTR_CACHE_BYTE_HWM`] payload bytes an insert
// first sweeps entries whose value has died (CPython would have freed
// those buffers with the object).
static CSTR_CACHE: std::sync::Mutex<Option<CStrCache>> = std::sync::Mutex::new(None);

/// Sweep threshold for [`CSTR_CACHE`] payload bytes.
const CSTR_CACHE_BYTE_HWM: usize = 512 * 1024;

struct CStrEntry {
    /// Liveness handle: the owning VM allocation.
    owner: WeakSlice<u8>,
    buf: Box<[u8]>,
}

#[derive(Default)]
struct CStrCache {
    /// Keyed by the owning `Rc`'s data pointer. A dead entry's key can be
    /// reused by a fresh allocation; the `owner` liveness check catches
    /// that and the stale entry is replaced.
    map: std::collections::HashMap<usize, CStrEntry>,
    /// Total payload bytes across `map` (sweep accounting).
    bytes: usize,
}

impl CStrCache {
    fn sweep(&mut self) {
        let bytes = &mut self.bytes;
        self.map.retain(|_, e| {
            if e.owner.strong_count() > 0 {
                true
            } else {
                *bytes -= e.buf.len();
                false
            }
        });
    }

    fn get_or_insert(&mut self, key: usize, data: &[u8], owner: WeakSlice<u8>) -> *const c_char {
        if let Some(e) = self.map.get(&key) {
            if e.owner.strong_count() > 0 {
                return e.buf.as_ptr() as *const c_char;
            }
        }
        let nbytes = data.len() + 1;
        if self.bytes + nbytes > CSTR_CACHE_BYTE_HWM {
            self.sweep();
        }
        let mut bytes: Vec<u8> = data.to_vec();
        bytes.push(0);
        let buf: Box<[u8]> = bytes.into_boxed_slice();
        let p = buf.as_ptr() as *const c_char;
        if let Some(old) = self.map.insert(key, CStrEntry { owner, buf }) {
            self.bytes -= old.buf.len();
        }
        self.bytes += nbytes;
        p
    }
}

/// The canonical NUL-terminated copy of `b`, valid while `b` is alive. On a
/// poisoned lock, leak a copy instead: never hand back a pointer that dies
/// with `b` at the end of the caller's scope.
fn cache_bytes_cstr(b: &SharedSlice<u8>) -> *const c_char {
    let key = ThinArc::as_ptr(b) as *const u8 as usize;
    match CSTR_CACHE.lock() {
        Ok(mut g) => {
            g.get_or_insert_with(CStrCache::default)
                .get_or_insert(key, b, ThinArc::downgrade(b))
        }
        Err(_) => {
            let mut bytes: Vec<u8> = b.to_vec();
            bytes.push(0);
            Box::leak(bytes.into_boxed_slice()).as_ptr() as *const c_char
        }
    }
}

/// Raise CPython's strict-UTF-8 `UnicodeEncodeError` for the first lone
/// surrogate in a `WStr` (a str carrying unpaired surrogate code points):
/// `'utf-8' codec can't encode character '\udXXX' in position N:
/// surrogates not allowed`. All `PyUnicode_AsUTF8*` variants funnel a
/// surrogate-carrying str through here — pandas' ujson encoder relies on
/// the raise (`test_encode_unicode_error`).
fn set_wstr_surrogate_error(cps: &[u32]) {
    let pos = cps
        .iter()
        .position(|c| (0xD800..=0xDFFF).contains(c))
        .unwrap_or(0);
    crate::errors::set_pending_from_runtime(weavepy_vm::error::unicode_encode_error_obj(
        "utf-8",
        Object::WStr(cps.into()),
        pos,
        pos + 1,
        "surrogates not allowed",
    ));
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUTF8(o: *mut PyObject) -> *const c_char {
    unsafe { PyUnicode_AsUTF8AndSize(o, ptr::null_mut()) }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUTF8AndSize(
    o: *mut PyObject,
    size: *mut PySsizeT,
) -> *const c_char {
    // (The length is the text's own: a str with embedded NULs isn't cut at
    // the first of them.)
    let give = |s: &SharedStr| {
        if !size.is_null() {
            unsafe { *size = s.len() as PySsizeT };
        }
        SharedStr::as_c_text(s)
    };
    if let Some(Object::Str(s)) = unsafe { crate::peek::value_of(o) } {
        return give(s);
    }
    if o.is_null() {
        return ptr::null();
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => {
            let p = give(&s);
            keep_text(s);
            p
        }
        Object::WStr(cps) => {
            set_wstr_surrogate_error(&cps);
            ptr::null()
        }
        _ => {
            crate::errors::set_type_error("expected str");
            ptr::null()
        }
    }
}

/// Texts read out of a C body for `PyUnicode_AsUTF8`, which nothing else
/// has: the newest ones, oldest first, and their size.
static KEPT_TEXTS: std::sync::Mutex<(std::collections::VecDeque<SharedStr>, usize)> =
    std::sync::Mutex::new((std::collections::VecDeque::new(), 0));

/// Keep `s`, whose text C has been given, if this is its last owner.
fn keep_text(s: SharedStr) {
    if SharedStr::strong_count(&s) > 1 {
        return;
    }
    let Ok(mut g) = KEPT_TEXTS.lock() else {
        std::mem::forget(s);
        return;
    };
    let (texts, bytes) = &mut *g;
    *bytes += s.len();
    texts.push_back(s);
    while *bytes > CSTR_CACHE_BYTE_HWM && texts.len() > 1 {
        if let Some(old) = texts.pop_front() {
            *bytes -= old.len();
        }
    }
}

fn libc_strlen(p: *const c_char) -> usize {
    if p.is_null() {
        return 0;
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    n
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_GetLength(o: *mut PyObject) -> PySsizeT {
    if o.is_null() {
        return -1;
    }
    if let Some(n) = unsafe { crate::mirror::unicode_len(o) } {
        return n as PySsizeT;
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => {
            let n = SharedStr::char_count(&s) as PySsizeT;
            if env_flag!("WEAVEPY_TRACE_UCS4") {
                eprintln!("[UCS4] GetLength({o:p}) = {n} value={s:?}");
            }
            n
        }
        other => {
            if env_flag!("WEAVEPY_TRACE_UCS4") {
                eprintln!("[UCS4] GetLength({o:p}) NOT-STR kind={}", other.type_name());
            }
            crate::errors::set_type_error("expected str");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Concat(a: *mut PyObject, b: *mut PyObject) -> *mut PyObject {
    if a.is_null() || b.is_null() {
        return ptr::null_mut();
    }
    if let (Some(Object::Str(sa)), Some(Object::Str(sb))) =
        unsafe { (crate::peek::value_of(a), crate::peek::value_of(b)) }
    {
        let mut room = [0u8; 48];
        let (n, len) = (sa.len(), sa.len() + sb.len());
        if len <= room.len() {
            room[..n].copy_from_slice(sa.as_bytes());
            room[n..len].copy_from_slice(sb.as_bytes());
            // SAFETY: two strings' bytes, one after the other.
            return crate::texts::make(unsafe { std::str::from_utf8_unchecked(&room[..len]) });
        }
    }
    let (sa, sb) = match (unsafe { crate::object::clone_object_value(a) }, unsafe {
        crate::object::clone_object_value(b)
    }) {
        (Object::Str(sa), Object::Str(sb)) => (sa, sb),
        _ => {
            crate::errors::set_type_error("PyUnicode_Concat: expected str");
            return ptr::null_mut();
        }
    };
    let mut combined = String::with_capacity(sa.len() + sb.len());
    combined.push_str(&sa);
    combined.push_str(&sb);
    crate::texts::make(&combined)
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(
        unsafe { crate::object::clone_object_value(o) },
        Object::Str(_) | Object::WStr(_)
    )
    .into()
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_CompareWithASCIIString(
    o: *mut PyObject,
    s: *const c_char,
) -> c_int {
    if o.is_null() || s.is_null() {
        return -1;
    }
    let cmp = unsafe { CStr::from_ptr(s) }.to_bytes();
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(rs) => match rs.as_bytes().cmp(cmp) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        },
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsEncodedString(
    o: *mut PyObject,
    enc: *const c_char,
    errors: *const c_char,
) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    let enc_s = if enc.is_null() {
        "utf-8".to_owned()
    } else {
        unsafe { CStr::from_ptr(enc) }
            .to_string_lossy()
            .into_owned()
    };
    let errors_s = if errors.is_null() {
        "strict".to_owned()
    } else {
        unsafe { CStr::from_ptr(errors) }
            .to_string_lossy()
            .into_owned()
    };
    let obj = unsafe { crate::object::clone_object_value(o) };
    if !matches!(obj, Object::Str(_) | Object::WStr(_)) {
        crate::errors::set_type_error("expected str");
        return ptr::null_mut();
    }
    // Route through the VM codec engine — it honours the errors handler
    // (`surrogatepass`/`surrogateescape`/`replace`/…) and non-UTF-8 codecs,
    // which Cython-generated `str.encode(enc, errors)` calls rely on
    // (pandas' TextReader re-encodes text-handle reads with the user's
    // `encoding_errors`).
    match weavepy_vm::stdlib::codecs_mod::encode_obj(&obj, &enc_s, &errors_s) {
        Ok(bytes) => {
            let rc: SharedSlice<u8> = bytes.into();
            crate::object::into_owned(Object::Bytes(rc))
        }
        Err(e) => {
            crate::errors::set_pending_from_runtime(e);
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUTF8String(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => crate::mirror::new_bytes(s.as_bytes().into()),
        Object::WStr(cps) => {
            set_wstr_surrogate_error(&cps);
            ptr::null_mut()
        }
        _ => {
            crate::errors::set_type_error("expected str");
            ptr::null_mut()
        }
    }
}

// ----------------------------------------------------------------
// PyBytes.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyBytes_FromString(s: *const c_char) -> *mut PyObject {
    if s.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(s) }.to_bytes();
    crate::mirror::new_bytes(bytes.into())
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_FromStringAndSize(s: *const c_char, n: PySsizeT) -> *mut PyObject {
    let len = n.max(0) as usize;
    if s.is_null() {
        // CPython contract: an *uninitialised* buffer the caller fills
        // through `PyBytes_AS_STRING` before exposing the object (orjson's
        // `dumps` writer). Mint a fresh, never-shared mirror — explicitly
        // outside the scalar-pin cache, see `mirror_out_unpinned` — and
        // mark it buffer-authoritative so the C-side writes to `ob_sval`
        // are adopted when the object crosses back into the VM.
        let rc: SharedSlice<u8> = vec![0u8; len].into();
        let p = crate::mirror::mirror_out_unpinned(Object::Bytes(rc));
        if !p.is_null() && unsafe { crate::mirror::is_mirror(p) } {
            unsafe { (*crate::mirror::prefix_of(p)).bytes_buffer = true };
        }
        return p;
    }
    let slice = unsafe { std::slice::from_raw_parts(s as *const u8, len) };
    crate::mirror::new_bytes(slice.into())
}

/// The storage of `o`, a `bytes`, and its length: where the struct has both.
///
/// CPython's contract is that the pointer aliases the object's storage, and
/// extensions write through it: Pillow's `_encode` fills a staging buffer of
/// `PyBytes_FromStringAndSize(NULL, n)` by it, then resizes that. For any
/// other type than `bytes`' subclasses, `None` with a `TypeError` set.
///
/// # Safety
/// `o` must be live.
#[inline]
unsafe fn bytes_storage(o: *mut PyObject) -> Option<(*mut c_char, PySsizeT)> {
    if std::ptr::eq(unsafe { (*o).ob_type }, crate::types::PyBytes_Type.as_ptr()) {
        let bytes = o as *mut crate::layout::PyBytesObject;
        return Some(unsafe {
            (
                std::ptr::addr_of_mut!((*bytes).ob_sval).cast(),
                (*bytes).ob_base.ob_size,
            )
        });
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Bytes(b) => Some((cache_bytes_cstr(&b) as *mut c_char, b.len() as PySsizeT)),
        other => {
            crate::errors::set_type_error(format!(
                "expected bytes, {} found",
                other.type_name_owned()
            ));
            None
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_AsString(o: *mut PyObject) -> *mut c_char {
    if o.is_null() {
        return ptr::null_mut();
    }
    unsafe { bytes_storage(o) }.map_or(ptr::null_mut(), |(p, _)| p)
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_AsStringAndSize(
    o: *mut PyObject,
    buffer: *mut *mut c_char,
    length: *mut PySsizeT,
) -> c_int {
    if o.is_null() || buffer.is_null() {
        return -1;
    }
    let Some((p, n)) = (unsafe { bytes_storage(o) }) else {
        return -1;
    };
    unsafe { *buffer = p };
    if !length.is_null() {
        unsafe { *length = n };
    } else if unsafe { std::slice::from_raw_parts(p.cast::<u8>(), n as usize) }.contains(&0) {
        // (Its caller takes the text to end at the first null.)
        crate::errors::set_value_error("embedded null byte");
        return -1;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_Size(o: *mut PyObject) -> PySsizeT {
    if o.is_null() {
        return -1;
    }
    unsafe { bytes_storage(o) }.map_or(-1, |(_, n)| n)
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(
        unsafe { crate::object::clone_object_value(o) },
        Object::Bytes(_)
    )
    .into()
}

// ----------------------------------------------------------------
// PyByteArray.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyByteArray_FromStringAndSize(
    s: *const c_char,
    n: PySsizeT,
) -> *mut PyObject {
    let len = n.max(0) as usize;
    let v = if s.is_null() {
        vec![0u8; len]
    } else {
        unsafe { std::slice::from_raw_parts(s as *const u8, len).to_vec() }
    };
    let inner = Rc::new(weavepy_vm::sync::RefCell::new(v));
    crate::object::into_owned(Object::ByteArray(inner))
}

/// The storage of `o`, if that is a `bytearray` itself.
///
/// # Safety
/// `o` must be live, and stay so for `'a`.
#[inline]
unsafe fn exact_bytearray<'a>(
    o: *mut PyObject,
) -> Option<&'a Rc<weavepy_vm::sync::RefCell<Vec<u8>>>> {
    if !ptr::eq(
        unsafe { (*o).ob_type },
        crate::types::PyByteArray_Type.as_ptr(),
    ) || !crate::object::is_weavepy_owned(o)
    {
        return None;
    }
    match unsafe { &(*crate::mirror::prefix_of(o)).obj } {
        Object::ByteArray(b) => Some(b),
        _ => None,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyByteArray_AsString(o: *mut PyObject) -> *mut c_char {
    if o.is_null() {
        return ptr::null_mut();
    }
    if let Some(b) = unsafe { exact_bytearray(o) } {
        let mut v = b.borrow_mut();
        // (As below; the struct's fields follow a buffer that moves.)
        if v.len() < v.capacity() {
            let len = v.len();
            let p = v.as_mut_ptr();
            unsafe { *p.add(len) = 0 };
            let bo = o as *mut crate::layout::PyByteArrayObject;
            if len != 0 && unsafe { (*bo).ob_start } == p.cast() {
                return p.cast();
            }
        }
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::ByteArray(b) => {
            // CPython contract: a pointer to the bytearray's *internal*
            // buffer, writable, NUL-terminated, valid until the next
            // resize. A copy is not enough — aiohttp's parser does
            // `PyByteArray_Resize(buf, n); memcpy(PyByteArray_AsString(buf)
            // + s, at, len)` and expects the bytes to land in the object.
            let mut v = b.borrow_mut();
            v.reserve(1);
            let p = v.as_mut_ptr();
            // NUL in the spare capacity (doesn't change `len`).
            unsafe { *p.add(v.len()) = 0 };
            drop(v);
            // `reserve` may have reallocated; keep the faithful struct
            // fields (which alias this buffer) current.
            if unsafe { crate::mirror::is_faithful_bytearray(o) } {
                unsafe { crate::mirror::sync_bytearray_fields(o) };
            }
            p as *mut c_char
        }
        _ => ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyByteArray_Size(o: *mut PyObject) -> PySsizeT {
    if o.is_null() {
        return -1;
    }
    if let Some(b) = unsafe { exact_bytearray(o) } {
        return b.borrow().len() as PySsizeT;
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::ByteArray(b) => b.borrow().len() as PySsizeT,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyByteArray_Check(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    matches!(
        unsafe { crate::object::clone_object_value(o) },
        Object::ByteArray(_)
    )
    .into()
}

// ----------------------------------------------------------------
// RFC 0029 — additional `PyUnicode_*` surface.
// ----------------------------------------------------------------

/// `PyUnicode_FromOrdinal(ord)` — build a single-character str
/// from a Unicode code point.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromOrdinal(ord: c_int) -> *mut PyObject {
    let cp = u32::try_from(ord).ok().and_then(char::from_u32);
    match cp {
        Some(c) => {
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            crate::texts::make(s)
        }
        None => {
            crate::errors::set_value_error("ordinal out of range for chr()");
            ptr::null_mut()
        }
    }
}

/// `PyUnicode_Decode(s, size, encoding, errors)` — build a str
/// from a raw byte buffer. We treat all encodings as UTF-8 for
/// now; codecs registry support is a future RFC.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Decode(
    s: *const c_char,
    size: PySsizeT,
    encoding: *const c_char,
    errors: *const c_char,
) -> *mut PyObject {
    if s.is_null() && size != 0 {
        return ptr::null_mut();
    }
    let len = size.max(0) as usize;
    let slice = if s.is_null() {
        b""
    } else {
        unsafe { std::slice::from_raw_parts(s as *const u8, len) }
    };
    let enc = unsafe { cstr_or(encoding, "utf-8") };
    if matches!(&*enc, "utf-8" | "utf8" | "UTF-8") {
        // (Well-formed text: no handler to ask.)
        if let Some(text) = crate::texts::utf8(slice) {
            return crate::texts::make(text);
        }
    }
    let err = unsafe { cstr_or(errors, "strict") };
    decode_capi(slice, &enc, &err)
}

/// `PyUnicode_DecodeUTF8(s, size, errors)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF8(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
) -> *mut PyObject {
    if !s.is_null() {
        // SAFETY: `size` readable bytes, per the caller.
        let slice = unsafe { std::slice::from_raw_parts(s as *const u8, size.max(0) as usize) };
        if let Some(text) = crate::texts::utf8(slice) {
            return crate::texts::make(text);
        }
    }
    unsafe { PyUnicode_Decode(s, size, ptr::null(), errors) }
}

/// `PyUnicode_DecodeASCII(s, size, errors)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeASCII(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
) -> *mut PyObject {
    if s.is_null() && size != 0 {
        return ptr::null_mut();
    }
    let len = size.max(0) as usize;
    let slice = if s.is_null() {
        b""
    } else {
        unsafe { std::slice::from_raw_parts(s as *const u8, len) }
    };
    if slice.is_ascii() {
        if let Some(text) = crate::texts::utf8(slice) {
            return crate::texts::make(text);
        }
    }
    let err = unsafe { cstr_or(errors, "strict") };
    decode_capi(slice, "ascii", &err)
}

/// `PyUnicode_DecodeLatin1(s, size, errors)` — Latin-1 source
/// bytes map 1:1 to U+0000..U+00FF.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeLatin1(
    s: *const c_char,
    size: PySsizeT,
    _errors: *const c_char,
) -> *mut PyObject {
    if s.is_null() && size != 0 {
        return ptr::null_mut();
    }
    let len = size.max(0) as usize;
    let slice = if s.is_null() {
        b""
    } else {
        unsafe { std::slice::from_raw_parts(s as *const u8, len) }
    };
    let mut out = String::with_capacity(len);
    for &b in slice {
        out.push(b as char);
    }
    crate::texts::make(&out)
}

/// `(s, size)` as a byte slice (`None`: a NULL pointer with a nonzero
/// size, which CPython would read through).
unsafe fn raw_bytes<'a>(s: *const c_char, size: PySsizeT) -> Option<&'a [u8]> {
    if s.is_null() {
        return (size == 0).then_some(&[][..]);
    }
    Some(unsafe { std::slice::from_raw_parts(s as *const u8, size.max(0) as usize) })
}

/// An engine decode's result as an owned `str` (or NULL with the error
/// pending).
fn decoded_or_null(r: Result<Object, weavepy_vm::error::RuntimeError>) -> *mut PyObject {
    match r {
        Ok(o) => crate::object::into_owned(o),
        Err(e) => {
            crate::errors::set_pending_from_runtime(e);
            ptr::null_mut()
        }
    }
}

type UtfDecode =
    fn(&[u8], &str, i32, bool) -> Result<(Object, usize, i32), weavepy_vm::error::RuntimeError>;

/// The UTF-16/UTF-32 decoders' shared protocol: `*byteorder` (NULL means
/// 0) picks the order, 0 sniffing a BOM, and gets the order in effect at
/// the end; with `consumed` NULL the input must end on a whole unit.
unsafe fn decode_utf_wide(
    decode: UtfDecode,
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
    byteorder: *mut c_int,
    consumed: *mut PySsizeT,
) -> *mut PyObject {
    let Some(data) = (unsafe { raw_bytes(s, size) }) else {
        crate::errors::set_type_error("NULL data with a nonzero size");
        return ptr::null_mut();
    };
    let err = unsafe { cstr_or(errors, "strict") };
    let bo = if byteorder.is_null() {
        0
    } else {
        unsafe { *byteorder }
    };
    let r = decode(data, &err, bo, consumed.is_null()).map(|(text, used, bo)| {
        if !byteorder.is_null() {
            unsafe { *byteorder = bo };
        }
        if !consumed.is_null() {
            unsafe { *consumed = used as PySsizeT };
        }
        text
    });
    decoded_or_null(r)
}

/// `PyUnicode_DecodeUTF16(s, size, errors, byteorder)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF16(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
    byteorder: *mut c_int,
) -> *mut PyObject {
    use weavepy_vm::stdlib::codecs_engine::utf16_decode;
    unsafe { decode_utf_wide(utf16_decode, s, size, errors, byteorder, ptr::null_mut()) }
}

/// `PyUnicode_DecodeUTF16Stateful(s, size, errors, byteorder, consumed)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF16Stateful(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
    byteorder: *mut c_int,
    consumed: *mut PySsizeT,
) -> *mut PyObject {
    use weavepy_vm::stdlib::codecs_engine::utf16_decode;
    unsafe { decode_utf_wide(utf16_decode, s, size, errors, byteorder, consumed) }
}

/// `PyUnicode_DecodeUTF32(s, size, errors, byteorder)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF32(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
    byteorder: *mut c_int,
) -> *mut PyObject {
    use weavepy_vm::stdlib::codecs_engine::utf32_decode;
    unsafe { decode_utf_wide(utf32_decode, s, size, errors, byteorder, ptr::null_mut()) }
}

/// `PyUnicode_DecodeUTF32Stateful(s, size, errors, byteorder, consumed)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF32Stateful(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
    byteorder: *mut c_int,
    consumed: *mut PySsizeT,
) -> *mut PyObject {
    use weavepy_vm::stdlib::codecs_engine::utf32_decode;
    unsafe { decode_utf_wide(utf32_decode, s, size, errors, byteorder, consumed) }
}

/// `PyUnicode_DecodeUTF7Stateful(s, size, errors, consumed)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF7Stateful(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
    consumed: *mut PySsizeT,
) -> *mut PyObject {
    let Some(data) = (unsafe { raw_bytes(s, size) }) else {
        crate::errors::set_type_error("NULL data with a nonzero size");
        return ptr::null_mut();
    };
    let err = unsafe { cstr_or(errors, "strict") };
    let r = weavepy_vm::stdlib::codecs_engine::utf7_decode(data, &err, consumed.is_null()).map(
        |(text, used)| {
            if !consumed.is_null() {
                unsafe { *consumed = used as PySsizeT };
            }
            text
        },
    );
    decoded_or_null(r)
}

/// `PyUnicode_DecodeUTF7(s, size, errors)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUTF7(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
) -> *mut PyObject {
    unsafe { PyUnicode_DecodeUTF7Stateful(s, size, errors, ptr::null_mut()) }
}

/// `PyUnicode_DecodeUnicodeEscape(s, size, errors)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeUnicodeEscape(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
) -> *mut PyObject {
    let Some(data) = (unsafe { raw_bytes(s, size) }) else {
        crate::errors::set_type_error("NULL data with a nonzero size");
        return ptr::null_mut();
    };
    let err = unsafe { cstr_or(errors, "strict") };
    decode_capi(data, "unicode_escape", &err)
}

/// `PyUnicode_DecodeRawUnicodeEscape(s, size, errors)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeRawUnicodeEscape(
    s: *const c_char,
    size: PySsizeT,
    errors: *const c_char,
) -> *mut PyObject {
    let Some(data) = (unsafe { raw_bytes(s, size) }) else {
        crate::errors::set_type_error("NULL data with a nonzero size");
        return ptr::null_mut();
    };
    let err = unsafe { cstr_or(errors, "strict") };
    decode_capi(data, "raw_unicode_escape", &err)
}

/// `PyUnicode_AsUTF16String(unicode)`: with a BOM, in native order.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUTF16String(o: *mut PyObject) -> *mut PyObject {
    unsafe { PyUnicode_AsEncodedString(o, c"utf-16".as_ptr(), ptr::null()) }
}

/// `PyUnicode_AsUTF32String(unicode)`: with a BOM, in native order.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUTF32String(o: *mut PyObject) -> *mut PyObject {
    unsafe { PyUnicode_AsEncodedString(o, c"utf-32".as_ptr(), ptr::null()) }
}

/// `PyUnicode_AsUnicodeEscapeString(unicode)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsUnicodeEscapeString(o: *mut PyObject) -> *mut PyObject {
    unsafe { PyUnicode_AsEncodedString(o, c"unicode_escape".as_ptr(), ptr::null()) }
}

/// `PyUnicode_AsRawUnicodeEscapeString(unicode)`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsRawUnicodeEscapeString(o: *mut PyObject) -> *mut PyObject {
    unsafe { PyUnicode_AsEncodedString(o, c"raw_unicode_escape".as_ptr(), ptr::null()) }
}

/// `PyUnicode_GetDefaultEncoding()`.
#[no_mangle]
pub extern "C" fn PyUnicode_GetDefaultEncoding() -> *const c_char {
    c"utf-8".as_ptr()
}

/// The code points of the `str` at `o` as `wchar_t` units (UTF-16 where
/// `wchar_t` is 16 bits), or NULL-and-`TypeError` for anything else.
unsafe fn wide_units(o: *mut PyObject) -> Option<Vec<libc::wchar_t>> {
    if o.is_null() {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return None;
    }
    let obj = unsafe { crate::object::clone_object_value(o) };
    let Some(cps) = weavepy_vm::stdlib::codecs_engine::str_codepoints(&obj) else {
        crate::errors::set_type_error("expected str");
        return None;
    };
    let mut out: Vec<libc::wchar_t> = Vec::with_capacity(cps.len() + 1);
    if std::mem::size_of::<libc::wchar_t>() == 2 {
        for cp in cps {
            if cp >= 0x10000 {
                let v = cp - 0x10000;
                out.push((0xD800 + (v >> 10)) as libc::wchar_t);
                out.push((0xDC00 + (v & 0x3FF)) as libc::wchar_t);
            } else {
                out.push(cp as libc::wchar_t);
            }
        }
    } else {
        out.extend(cps.into_iter().map(|cp| cp as libc::wchar_t));
    }
    Some(out)
}

/// The code points of `units`, UTF-16 where `wchar_t` is 16 bits; `None` with a
/// `ValueError` set for what is no character.
#[allow(clippy::unnecessary_cast)]
pub(crate) fn wide_codepoints(units: &[libc::wchar_t]) -> Option<Vec<u32>> {
    let mut out = Vec::with_capacity(units.len());
    if std::mem::size_of::<libc::wchar_t>() == 2 {
        let mut i = 0;
        while i < units.len() {
            let u = units[i] as u32 & 0xFFFF;
            i += 1;
            if (0xD800..0xDC00).contains(&u) && i < units.len() {
                let low = units[i] as u32 & 0xFFFF;
                if (0xDC00..0xE000).contains(&low) {
                    out.push(0x10000 + ((u - 0xD800) << 10) + (low - 0xDC00));
                    i += 1;
                    continue;
                }
            }
            out.push(u);
        }
        return Some(out);
    }
    for &u in units {
        let cp = u as u32;
        if cp > 0x10_FFFF {
            crate::errors::set_value_error("character is not in range [U+0000; U+10ffff]");
            return None;
        }
        out.push(cp);
    }
    Some(out)
}

/// `PyUnicode_FromWideChar(w, size)`: the `str` of a `wchar_t` array; with
/// `size` -1, up to its null.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromWideChar(
    w: *const libc::wchar_t,
    size: PySsizeT,
) -> *mut PyObject {
    if w.is_null() && size != 0 {
        unsafe { crate::errors::PyErr_BadInternalCall() };
        return ptr::null_mut();
    }
    let units = if size == 0 {
        &[]
    } else {
        // SAFETY: the caller's array of so many.
        unsafe {
            let n = if size < 0 {
                libc::wcslen(w)
            } else {
                size as usize
            };
            std::slice::from_raw_parts(w, n)
        }
    };
    let Some(cps) = wide_codepoints(units) else {
        return ptr::null_mut();
    };
    crate::object::into_owned(Object::str_from_codepoints(cps))
}

/// `PyUnicode_AsWideChar(unicode, w, size)`: copies at most `size` units
/// (a terminating NUL only if it fits) and returns how many it copied, or
/// with `w` NULL, the size the whole string needs, NUL included.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsWideChar(
    o: *mut PyObject,
    w: *mut libc::wchar_t,
    size: PySsizeT,
) -> PySsizeT {
    let Some(units) = (unsafe { wide_units(o) }) else {
        return -1;
    };
    if w.is_null() {
        return units.len() as PySsizeT + 1;
    }
    let size = size.max(0) as usize;
    let n = units.len().min(size);
    unsafe {
        ptr::copy_nonoverlapping(units.as_ptr(), w, n);
        if n < size {
            *w.add(n) = 0;
        }
    }
    n as PySsizeT
}

/// `PyUnicode_AsWideCharString(unicode, size)`: a NUL-terminated copy
/// from `PyMem_Malloc`, its length (NUL excluded) stored through `size`;
/// with `size` NULL an embedded NUL is a `ValueError`.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsWideCharString(
    o: *mut PyObject,
    size: *mut PySsizeT,
) -> *mut libc::wchar_t {
    let Some(mut units) = (unsafe { wide_units(o) }) else {
        return ptr::null_mut();
    };
    if size.is_null() && units.contains(&0) {
        crate::errors::set_value_error("embedded null character");
        return ptr::null_mut();
    }
    let len = units.len();
    units.push(0);
    let bytes = units.len() * std::mem::size_of::<libc::wchar_t>();
    let buf = unsafe { crate::memory::PyMem_Malloc(bytes) } as *mut libc::wchar_t;
    if buf.is_null() {
        unsafe { crate::errors::PyErr_NoMemory() };
        return ptr::null_mut();
    }
    unsafe { ptr::copy_nonoverlapping(units.as_ptr(), buf, units.len()) };
    if !size.is_null() {
        unsafe { *size = len as PySsizeT };
    }
    buf
}

/// What a `PyArg_Parse` converter returns to ask for a cleanup call.
const PY_CLEANUP_SUPPORTED: c_int = 0x20000;

/// The shared shape of `PyUnicode_FSConverter`/`PyUnicode_FSDecoder`:
/// NULL `arg` releases `*addr`; otherwise `os.fspath(arg)` is turned into
/// the wanted type by `convert` and stored in `*addr`.
unsafe fn fs_convert(
    arg: *mut PyObject,
    addr: *mut std::ffi::c_void,
    convert: impl FnOnce(Object) -> Result<Object, ()>,
) -> c_int {
    let slot = addr as *mut *mut PyObject;
    if arg.is_null() {
        unsafe {
            crate::object::Py_DecRef(*slot);
            *slot = ptr::null_mut();
        }
        return 1;
    }
    let path = unsafe { crate::wave4::PyOS_FSPath(arg) };
    if path.is_null() {
        return 0;
    }
    let value = unsafe { crate::object::clone_object_value(path) };
    unsafe { crate::object::Py_DecRef(path) };
    match convert(value) {
        Ok(out) => {
            unsafe { *slot = crate::object::into_owned(out) };
            PY_CLEANUP_SUPPORTED
        }
        Err(()) => 0,
    }
}

/// `PyUnicode_FSConverter(arg, addr)`: a path as `bytes` (str paths are
/// encoded with the filesystem encoding).
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FSConverter(
    arg: *mut PyObject,
    addr: *mut std::ffi::c_void,
) -> c_int {
    unsafe {
        fs_convert(arg, addr, |value| {
            let bytes = match &value {
                Object::Bytes(b) => b.to_vec(),
                Object::Str(_) | Object::WStr(_) => {
                    match weavepy_vm::stdlib::codecs_mod::encode_obj(
                        &value,
                        "utf-8",
                        "surrogateescape",
                    ) {
                        Ok(b) => b,
                        Err(e) => {
                            crate::errors::set_pending_from_runtime(e);
                            return Err(());
                        }
                    }
                }
                _ => {
                    crate::errors::set_type_error("expected str, bytes or os.PathLike object");
                    return Err(());
                }
            };
            if bytes.contains(&0) {
                crate::errors::set_value_error("embedded null byte");
                return Err(());
            }
            Ok(Object::Bytes(bytes.into()))
        })
    }
}

/// `PyUnicode_FSDecoder(arg, addr)`: a path as `str` (bytes paths are
/// decoded with the filesystem encoding).
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FSDecoder(
    arg: *mut PyObject,
    addr: *mut std::ffi::c_void,
) -> c_int {
    unsafe {
        fs_convert(arg, addr, |value| {
            let text = match &value {
                Object::Str(_) | Object::WStr(_) => value,
                Object::Bytes(b) => {
                    match weavepy_vm::stdlib::codecs_mod::decode_bytes_obj(
                        b,
                        "utf-8",
                        "surrogateescape",
                    ) {
                        Ok(t) => t,
                        Err(e) => {
                            crate::errors::set_pending_from_runtime(e);
                            return Err(());
                        }
                    }
                }
                _ => {
                    crate::errors::set_type_error("expected str, bytes or os.PathLike object");
                    return Err(());
                }
            };
            let has_nul = match weavepy_vm::stdlib::codecs_engine::str_codepoints(&text) {
                Some(cps) => cps.contains(&0),
                None => false,
            };
            if has_nul {
                crate::errors::set_value_error("embedded null character");
                return Err(());
            }
            Ok(text)
        })
    }
}

/// `PyUnicode_FromEncodedObject(obj, encoding, errors)` — accept
/// a bytes object or buffer-protocol exporter and decode it.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromEncodedObject(
    obj: *mut PyObject,
    encoding: *const c_char,
    errors: *const c_char,
) -> *mut PyObject {
    if obj.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object_value(obj) } {
        Object::Str(_) => unsafe {
            crate::object::Py_IncRef(obj);
            obj
        },
        Object::Bytes(b) => {
            let s = b.as_ptr() as *const c_char;
            unsafe { PyUnicode_Decode(s, b.len() as PySsizeT, encoding, errors) }
        }
        Object::ByteArray(b) => {
            let buf = b.borrow();
            let s = buf.as_ptr() as *const c_char;
            unsafe { PyUnicode_Decode(s, buf.len() as PySsizeT, encoding, errors) }
        }
        _ => {
            // CPython falls back to the PEP 3118 buffer protocol for any
            // bytes-like object that isn't an exact `bytes`/`bytearray`
            // (memoryview, array.array, mmap, and — crucially for numpy —
            // its `bytes_`/`str_` scalars and 0-d buffer exporters that
            // datetime64 array formatting hands to us). Mirror that instead
            // of rejecting everything non-native.
            let mut view = crate::buffer::Py_buffer::zeroed();
            // PyBUF_SIMPLE == 0
            let rc = unsafe { crate::buffer::PyObject_GetBuffer(obj, &mut view, 0) };
            if rc != 0 {
                // Replace the pending BufferError with the TypeError CPython
                // raises here (clearer for "needs a bytes-like object").
                crate::errors::set_type_error("decoding to str: need a bytes-like object");
                return ptr::null_mut();
            }
            let data = view.buf as *const c_char;
            let len = view.len;
            let out = if data.is_null() || len == 0 {
                unsafe { PyUnicode_Decode(b"".as_ptr() as *const c_char, 0, encoding, errors) }
            } else {
                unsafe { PyUnicode_Decode(data, len, encoding, errors) }
            };
            unsafe { crate::buffer::PyBuffer_Release(&mut view) };
            out
        }
    }
}

/// `PyUnicode_Substring(o, start, end)` — slice by code-point
/// offset (not byte offset).
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Substring(
    o: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => {
            let start = start.max(0) as usize;
            let end = end.max(0) as usize;
            if s.is_ascii() {
                let end = end.min(s.len());
                return crate::texts::make(&s[start.min(end)..end]);
            }
            let total = s.chars().count();
            let end = end.min(total);
            let start = start.min(end);
            let collected: String = s.chars().skip(start).take(end - start).collect();
            crate::texts::make(&collected)
        }
        _ => {
            crate::errors::set_type_error("PyUnicode_Substring: expected str");
            ptr::null_mut()
        }
    }
}

/// `PyUnicode_ReadChar(o, idx)` — read one code point.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_ReadChar(o: *mut PyObject, idx: PySsizeT) -> u32 {
    if o.is_null() {
        return u32::MAX;
    }
    // Fast path: a buffer-authoritative string reads straight from its
    // PEP 393 buffer (no per-call string rebuild).
    if idx >= 0 {
        if let Some(cp) = unsafe { crate::mirror::unicode_read_char(o, idx as usize) } {
            return cp;
        }
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => {
            let i = idx.max(0) as usize;
            match s.chars().nth(i) {
                Some(c) => c as u32,
                None => {
                    crate::errors::set_value_error("string index out of range");
                    u32::MAX
                }
            }
        }
        _ => {
            crate::errors::set_type_error("expected str");
            u32::MAX
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Compare(a: *mut PyObject, b: *mut PyObject) -> c_int {
    if a.is_null() || b.is_null() {
        return -1;
    }
    match (unsafe { crate::object::clone_object_value(a) }, unsafe {
        crate::object::clone_object_value(b)
    }) {
        (Object::Str(sa), Object::Str(sb)) => match sa.cmp(&sb) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        },
        _ => {
            crate::errors::set_type_error("PyUnicode_Compare: expected str");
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
    let cmp = unsafe { PyUnicode_Compare(a, b) };
    if cmp == -1 && crate::errors::pending().is_some() {
        return ptr::null_mut();
    }
    let result = match op {
        0 => cmp < 0,  // Py_LT
        1 => cmp <= 0, // Py_LE
        2 => cmp == 0, // Py_EQ
        3 => cmp != 0, // Py_NE
        4 => cmp > 0,  // Py_GT
        5 => cmp >= 0, // Py_GE
        _ => false,
    };
    if result {
        unsafe { crate::object::Py_IncRef(crate::singletons::true_ptr()) };
        crate::singletons::true_ptr()
    } else {
        unsafe { crate::object::Py_IncRef(crate::singletons::false_ptr()) };
        crate::singletons::false_ptr()
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_EqualToUTF8(o: *mut PyObject, s: *const c_char) -> c_int {
    if o.is_null() || s.is_null() {
        return 0;
    }
    let want = unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(rs) => i32::from(&*rs == want.as_str()),
        _ => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_EqualToUTF8AndSize(
    o: *mut PyObject,
    s: *const c_char,
    n: PySsizeT,
) -> c_int {
    if o.is_null() || s.is_null() {
        return 0;
    }
    let len = n.max(0) as usize;
    let want = unsafe { std::slice::from_raw_parts(s as *const u8, len) };
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(rs) => i32::from(rs.as_bytes() == want),
        _ => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_InternFromString(s: *const c_char) -> *mut PyObject {
    // Content-keyed interning (RFC 0056 WS5): the returned pointer must be
    // identity-stable for equal text, and must match the kwnames entries
    // WeavePy marshals for keyword calls — extensions dispatch keyword
    // arguments by comparing the two pointers (orjson's `option=`).
    let _intern = crate::mirror::enter_intern_scope();
    unsafe { PyUnicode_FromString(s) }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_InternInPlace(p: *mut *mut PyObject) {
    // Swap the caller's reference for the canonical interned box so later
    // identity comparisons against `PyUnicode_InternFromString` results
    // (and kwnames entries) hold.
    if p.is_null() || unsafe { *p }.is_null() {
        return;
    }
    let old = unsafe { *p };
    if let Object::Str(_) = unsafe { crate::object::clone_object_value(old) } {
        let interned = {
            let _intern = crate::mirror::enter_intern_scope();
            crate::object::into_owned(unsafe { crate::object::clone_object_value(old) })
        };
        if !interned.is_null() && interned != old {
            unsafe {
                crate::object::Py_DecRef(old);
                *p = interned;
            }
        } else if interned == old {
            unsafe { crate::object::Py_DecRef(interned) };
        }
    }
}

/// `PyUnicode_New(size, maxchar)` — mint a fresh, writable, zero-filled
/// unicode string of `size` code points at the PEP 393 kind implied by
/// `maxchar` (RFC 0047, wave 5). The result is a **buffer-authoritative**
/// mirror: a stock extension fills it with the inlined `PyUnicode_WRITE`
/// macro (a direct store at `PyUnicode_DATA(o) + i*kind`) and the bytes are
/// reconstructed when the string crosses back to the VM. This is the exact
/// idiom Cython's f-string / integer-format codegen uses.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_New(size: PySsizeT, maxchar: u32) -> *mut PyObject {
    let n = if size < 0 { 0 } else { size as usize };
    let r = crate::mirror::new_unicode_mirror(n, maxchar);
    if r.is_null() {
        // Match CPython: an oversize/failed allocation raises MemoryError
        // rather than returning NULL with no exception set.
        unsafe { crate::errors::PyErr_NoMemory() };
    }
    r
}

/// `PyUnicode_WriteChar(o, idx, ch)` — store one code point into a writable
/// string built by `PyUnicode_New`. Returns 0 on success, -1 (with an
/// exception set) for an out-of-range index, a too-wide code point, or a
/// non-writable target.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_WriteChar(o: *mut PyObject, idx: PySsizeT, ch: u32) -> c_int {
    if o.is_null() || idx < 0 {
        crate::errors::set_value_error("PyUnicode_WriteChar: invalid argument");
        return -1;
    }
    match unsafe { crate::mirror::unicode_write_char(o, idx as usize, ch) } {
        Ok(()) => 0,
        Err(msg) => {
            crate::errors::set_value_error(msg);
            -1
        }
    }
}

/// `PyUnicode_CopyCharacters(to, to_start, from, from_start, how_many)` —
/// copy `how_many` code points from `from` into the writable string `to`
/// (RFC 0047, wave 5). Returns the number copied, or -1 with an exception
/// set. Cython's in-place concatenation fast path calls this straight after
/// `PyUnicode_Resize` to append the right operand.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_CopyCharacters(
    to: *mut PyObject,
    to_start: PySsizeT,
    from: *mut PyObject,
    from_start: PySsizeT,
    how_many: PySsizeT,
) -> PySsizeT {
    if to.is_null() || from.is_null() {
        crate::errors::set_type_error("PyUnicode_CopyCharacters: expected str");
        return -1;
    }
    let ts = to_start.max(0) as usize;
    let fs = from_start.max(0) as usize;
    let hm = how_many.max(0) as usize;
    match unsafe { crate::mirror::unicode_copy_characters(to, ts, from, fs, hm) } {
        Ok(n) => n as PySsizeT,
        Err(msg) => {
            crate::errors::set_value_error(msg);
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Contains(
    haystack: *mut PyObject,
    needle: *mut PyObject,
) -> c_int {
    if haystack.is_null() || needle.is_null() {
        return -1;
    }
    match (
        unsafe { crate::object::clone_object_value(haystack) },
        unsafe { crate::object::clone_object_value(needle) },
    ) {
        (Object::Str(h), Object::Str(n)) => i32::from(h.contains(&*n)),
        _ => {
            crate::errors::set_type_error("PyUnicode_Contains: expected str");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_IsIdentifier(o: *mut PyObject) -> c_int {
    if o.is_null() {
        return 0;
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => {
            if s.is_empty() {
                return 0;
            }
            let mut chars = s.chars();
            let first = chars.next().unwrap();
            if !first.is_alphabetic() && first != '_' {
                return 0;
            }
            for c in chars {
                if !c.is_alphanumeric() && c != '_' {
                    return 0;
                }
            }
            1
        }
        _ => 0,
    }
}

/// `PyUnicode_Find(haystack, needle, start, end, direction)` —
/// return the index of `needle` in `haystack`, or -1 if missing,
/// or -2 on error.
/// CPython's `ADJUST_INDICES` (unicodeobject.c): negative indices count
/// from the end (numpy's `fix_name_if_typeerror` calls
/// `PyUnicode_Tailmatch(msg, name, 0, -1, -1)` and expects a prefix
/// match against `msg[:-1]`, not an empty window).
/// The code points of a string.
fn points(text: &Object) -> Option<Vec<u32>> {
    match text {
        Object::Str(s) => Some(s.chars().map(u32::from).collect()),
        Object::WStr(points) => Some(points.to_vec()),
        _ => None,
    }
}

fn adjust_indices(start: PySsizeT, end: PySsizeT, len: usize) -> (usize, usize) {
    let len = len as PySsizeT;
    let end = if end > len {
        len
    } else if end < 0 {
        (end + len).max(0)
    } else {
        end
    };
    let start = if start < 0 {
        (start + len).max(0)
    } else {
        start
    };
    (start as usize, end as usize)
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Find(
    haystack: *mut PyObject,
    needle: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
    direction: c_int,
) -> PySsizeT {
    if haystack.is_null() || needle.is_null() {
        return -2;
    }
    let (h, n) = match (
        unsafe { crate::object::clone_object_value(haystack) },
        unsafe { crate::object::clone_object_value(needle) },
    ) {
        (Object::Str(h), Object::Str(n)) => (h.to_string(), n.to_string()),
        _ => {
            crate::errors::set_type_error("PyUnicode_Find: expected str");
            return -2;
        }
    };
    let (start, end) = adjust_indices(start, end, h.chars().count());
    let slice: String = h
        .chars()
        .skip(start)
        .take(end.saturating_sub(start))
        .collect();
    let idx = if direction >= 0 {
        slice.find(&n)
    } else {
        slice.rfind(&n)
    };
    match idx {
        Some(byte_off) => {
            // Convert byte offset back to char offset.
            let char_off = slice[..byte_off].chars().count();
            (start + char_off) as PySsizeT
        }
        None => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FindChar(
    haystack: *mut PyObject,
    ch: u32,
    start: PySsizeT,
    end: PySsizeT,
    direction: c_int,
) -> PySsizeT {
    let needle = match char::from_u32(ch) {
        Some(c) => c.to_string(),
        None => return -1,
    };
    let needle_o = crate::texts::make(&needle);
    let r = unsafe { PyUnicode_Find(haystack, needle_o, start, end, direction) };
    unsafe { crate::object::Py_DecRef(needle_o) };
    r
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Tailmatch(
    o: *mut PyObject,
    substr: *mut PyObject,
    start: PySsizeT,
    end: PySsizeT,
    direction: c_int,
) -> PySsizeT {
    if o.is_null() || substr.is_null() {
        return -1;
    }
    let (text, part) = unsafe { (Arg::value(o), Arg::value(substr)) };
    let (Object::Str(text), Object::Str(part)) = (&*text, &*part) else {
        // (One of them has half of a surrogate pair.)
        if let (Some(text), Some(part)) = (points(&text), points(&part)) {
            let (start, end) = adjust_indices(start, end, text.len());
            let window = text.get(start..end);
            return PySsizeT::from(window.is_some_and(|window| {
                if direction > 0 {
                    window.ends_with(&part)
                } else {
                    window.starts_with(&part)
                }
            }));
        }
        let other = [&text, &part]
            .into_iter()
            .find(|v| !matches!(***v, Object::Str(_) | Object::WStr(_)));
        let name = other.map_or_else(String::new, |v| v.type_name_owned());
        crate::errors::set_type_error(format!("must be str, not {name}"));
        return -1;
    };
    let window = if start == 0 && end == PySsizeT::MAX {
        &**text
    } else {
        let (start, end) = adjust_indices(start, end, SharedStr::char_count(text));
        if start > end {
            return 0;
        }
        if SharedStr::is_ascii(text) {
            &text[start..end]
        } else {
            let mut at = text.char_indices().map(|(i, _)| i).chain([text.len()]);
            let from = at.nth(start).unwrap_or(text.len());
            let to = if end == start {
                from
            } else {
                at.nth(end - start - 1).unwrap_or(text.len())
            };
            &text[from..to]
        }
    };
    PySsizeT::from(if direction > 0 {
        window.ends_with(&**part)
    } else {
        window.starts_with(&**part)
    })
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Split(
    s: *mut PyObject,
    sep: *mut PyObject,
    max_split: PySsizeT,
) -> *mut PyObject {
    if s.is_null() {
        return ptr::null_mut();
    }
    let s_str = match unsafe { crate::object::clone_object_value(s) } {
        Object::Str(s) => s.to_string(),
        _ => {
            crate::errors::set_type_error("PyUnicode_Split: expected str");
            return ptr::null_mut();
        }
    };
    let sep_str = if sep.is_null() {
        None
    } else {
        match unsafe { crate::object::clone_object_value(sep) } {
            Object::Str(s) => Some(s.to_string()),
            Object::None => None,
            _ => {
                crate::errors::set_type_error("PyUnicode_Split: separator must be str or None");
                return ptr::null_mut();
            }
        }
    };
    let parts: Vec<Object> = match sep_str {
        Some(sep) => {
            let max = if max_split < 0 {
                usize::MAX
            } else {
                (max_split as usize) + 1
            };
            s_str
                .splitn(max, sep.as_str())
                .map(|p| Object::from_str(p))
                .collect()
        }
        None => s_str
            .split_whitespace()
            .map(|p| Object::from_str(p))
            .collect(),
    };
    crate::object::into_owned(Object::new_list(parts))
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Splitlines(s: *mut PyObject, keepends: c_int) -> *mut PyObject {
    if s.is_null() {
        return ptr::null_mut();
    }
    let s_str = match unsafe { crate::object::clone_object_value(s) } {
        Object::Str(s) => s.to_string(),
        _ => {
            crate::errors::set_type_error("expected str");
            return ptr::null_mut();
        }
    };
    let mut lines: Vec<Object> = Vec::new();
    let mut current = String::new();
    for ch in s_str.chars() {
        current.push(ch);
        if ch == '\n' || ch == '\r' {
            if keepends == 0 {
                current.pop();
            }
            lines.push(Object::from_str(current.clone()));
            current.clear();
        }
    }
    if !current.is_empty() {
        lines.push(Object::from_str(current));
    }
    crate::object::into_owned(Object::new_list(lines))
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Join(
    separator: *mut PyObject,
    seq: *mut PyObject,
) -> *mut PyObject {
    if separator.is_null() || seq.is_null() {
        return ptr::null_mut();
    }
    let sep_str = match unsafe { crate::object::clone_object_value(separator) } {
        Object::Str(s) => s.to_string(),
        _ => {
            crate::errors::set_type_error("separator must be str");
            return ptr::null_mut();
        }
    };

    // CPython's `PyUnicode_Join` runs `seq` through `PySequence_Fast`, so any
    // iterable (list, tuple, generator, set, dict-keys, list-subclass, …) is
    // accepted — not just the two builtin sequence types. Collect the elements
    // into a native `Vec<Object>`: use a direct borrow for the common
    // list/tuple fast paths and fall back to the iterator protocol otherwise.
    let elems: Vec<Object> = match unsafe { crate::object::clone_object_value(seq) } {
        Object::List(rc) => rc.borrow().iter().cloned().collect(),
        Object::Tuple(items) => items.iter().cloned().collect(),
        _ => {
            let it = unsafe { crate::abstract_::PyObject_GetIter(seq) };
            if it.is_null() {
                // Preserve CPython's message shape for non-iterables; the
                // iterator protocol already set a TypeError, but be explicit.
                if crate::errors::pending().is_none() {
                    crate::errors::set_type_error("can only join an iterable");
                }
                return ptr::null_mut();
            }
            let mut out: Vec<Object> = Vec::new();
            loop {
                let item = unsafe { crate::abstract_::PyIter_Next(it) };
                if item.is_null() {
                    break;
                }
                out.push(unsafe { crate::object::clone_object_value(item) });
                unsafe { crate::object::Py_DecRef(item) };
            }
            unsafe { crate::object::Py_DecRef(it) };
            if crate::errors::pending().is_some() {
                return ptr::null_mut();
            }
            out
        }
    };

    // Every element must be a `str`; mirror CPython's
    // "sequence item N: expected str instance, T found" TypeError otherwise.
    let mut items: Vec<String> = Vec::with_capacity(elems.len());
    for (i, o) in elems.iter().enumerate() {
        match o {
            Object::Str(s) => items.push(s.to_string()),
            other => {
                crate::errors::set_type_error(format!(
                    "sequence item {}: expected str instance, {} found",
                    i,
                    other.type_name()
                ));
                return ptr::null_mut();
            }
        }
    }
    crate::texts::make(&items.join(&sep_str))
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Replace(
    s: *mut PyObject,
    needle: *mut PyObject,
    replacement: *mut PyObject,
    max_count: PySsizeT,
) -> *mut PyObject {
    if s.is_null() || needle.is_null() || replacement.is_null() {
        return ptr::null_mut();
    }
    let (s_str, n_str, r_str) = match (
        unsafe { crate::object::clone_object_value(s) },
        unsafe { crate::object::clone_object_value(needle) },
        unsafe { crate::object::clone_object_value(replacement) },
    ) {
        (Object::Str(a), Object::Str(b), Object::Str(c)) => {
            (a.to_string(), b.to_string(), c.to_string())
        }
        _ => {
            crate::errors::set_type_error("PyUnicode_Replace: expected str");
            return ptr::null_mut();
        }
    };
    let count = if max_count < 0 {
        usize::MAX
    } else {
        max_count as usize
    };
    crate::texts::make(&s_str.replacen(&n_str, &r_str, count))
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_Fill(
    _o: *mut PyObject,
    _start: PySsizeT,
    _length: PySsizeT,
    _ch: u32,
) -> PySsizeT {
    -1
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_FromKindAndData(
    kind: c_int,
    buffer: *const std::ffi::c_void,
    size: PySsizeT,
) -> *mut PyObject {
    // PEP 393: `data` is an array of `size` code units whose width is
    // given by `kind` (1/2/4 bytes per code point). Each code unit is a
    // raw code point — for the 1-byte kind that means Latin-1, NOT
    // UTF-8. numpy's UNICODE_getitem reads array elements back via
    // `PyUnicode_FromKindAndData(PyUnicode_4BYTE_KIND, ucs4, len)`, so
    // honoring `kind` is required to avoid truncating multi-char strings.
    let len = size.max(0) as usize;
    if buffer.is_null() || len == 0 {
        return crate::texts::make("");
    }
    let mut s = String::with_capacity(len);
    match kind {
        2 => {
            let p = buffer as *const u16;
            for i in 0..len {
                let cp = unsafe { *p.add(i) } as u32;
                s.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
            }
        }
        4 => {
            let p = buffer as *const u32;
            for i in 0..len {
                let cp = unsafe { *p.add(i) };
                s.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
            }
        }
        // kind == 1 (Latin-1); also the fallback for the deprecated
        // wchar/0 kind. Each byte is a code point in 0..=255.
        _ => {
            let p = buffer as *const u8;
            for i in 0..len {
                let cp = unsafe { *p.add(i) } as u32;
                s.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
            }
        }
    }
    crate::texts::make(&s)
}

/// `PyUnicode_DecodeFSDefault` / `PyUnicode_EncodeFSDefault` —
/// pass-through to UTF-8 on every platform we support.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeFSDefault(s: *const c_char) -> *mut PyObject {
    unsafe { PyUnicode_FromString(s) }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_DecodeFSDefaultAndSize(
    s: *const c_char,
    n: PySsizeT,
) -> *mut PyObject {
    unsafe { PyUnicode_FromStringAndSize(s, n) }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_EncodeFSDefault(o: *mut PyObject) -> *mut PyObject {
    unsafe { PyUnicode_AsUTF8String(o) }
}

/// Codec aliases — we treat every encoding as UTF-8 for now;
/// the codecs registry is a future RFC.
#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsASCIIString(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    // Non-ASCII input is a UnicodeEncodeError, not silent UTF-8
    // (test_buffer's `get_contiguous(nd, PyBUF_READ, '\u2007')`).
    if let Object::Str(s) = unsafe { crate::object::clone_object_value(o) } {
        if s.as_bytes().is_ascii() {
            return crate::mirror::new_bytes(s.as_bytes().into());
        }
        if let Some(pos) = s.chars().position(|c| !c.is_ascii()) {
            crate::errors::set_pending(
                Some(
                    weavepy_vm::builtin_types::builtin_types()
                        .unicode_encode_error
                        .clone(),
                ),
                Object::from_str(format!(
                    "'ascii' codec can't encode character in position {pos}: ordinal not in range(128)"
                )),
            );
            return ptr::null_mut();
        }
    }
    unsafe { PyUnicode_AsUTF8String(o) }
}

#[no_mangle]
pub unsafe extern "C" fn PyUnicode_AsLatin1String(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Str(s) => {
            // Strict codec, like CPython: an out-of-range code point raises
            // UnicodeEncodeError (Pillow's bitmap-font path encodes text to
            // latin-1 and its tests assert the raise — issue #2826).
            let mut bytes: Vec<u8> = Vec::with_capacity(s.len());
            for (pos, c) in s.chars().enumerate() {
                if (c as u32) < 256 {
                    bytes.push(c as u8);
                } else {
                    crate::errors::set_pending_from_runtime(
                        weavepy_vm::error::unicode_encode_error_obj(
                            "latin-1",
                            Object::Str(s.clone()),
                            pos,
                            pos + 1,
                            "ordinal not in range(256)",
                        ),
                    );
                    return ptr::null_mut();
                }
            }
            let rc: SharedSlice<u8> = bytes.into();
            crate::object::into_owned(Object::Bytes(rc))
        }
        _ => {
            crate::errors::set_type_error("expected str");
            ptr::null_mut()
        }
    }
}

// ----------------------------------------------------------------
// RFC 0029 — additional `PyBytes_*` surface.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyBytes_FromObject(o: *mut PyObject) -> *mut PyObject {
    if o.is_null() {
        return ptr::null_mut();
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::Bytes(_) => unsafe {
            crate::object::Py_IncRef(o);
            o
        },
        Object::ByteArray(b) => {
            let snapshot = b.borrow().clone();
            let rc: SharedSlice<u8> = snapshot.into();
            crate::object::into_owned(Object::Bytes(rc))
        }
        Object::Str(s) => {
            let bytes: SharedSlice<u8> = s.as_bytes().into();
            crate::object::into_owned(Object::Bytes(bytes))
        }
        Object::List(rc) => {
            let inner: Vec<u8> = rc
                .borrow()
                .iter()
                .map(|o| match o {
                    Object::Int(i) => *i as u8,
                    _ => 0,
                })
                .collect();
            let arr: SharedSlice<u8> = inner.into();
            crate::object::into_owned(Object::Bytes(arr))
        }
        Object::Tuple(items) => {
            let inner: Vec<u8> = items
                .iter()
                .map(|o| match o {
                    Object::Int(i) => *i as u8,
                    _ => 0,
                })
                .collect();
            let arr: SharedSlice<u8> = inner.into();
            crate::object::into_owned(Object::Bytes(arr))
        }
        _ => {
            crate::errors::set_type_error("cannot convert to bytes");
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_Concat(p: *mut *mut PyObject, w: *mut PyObject) {
    if p.is_null() || w.is_null() {
        return;
    }
    let left = unsafe { *p };
    if left.is_null() {
        return;
    }
    if let Some(joined) = unsafe { crate::mirror::append_bytes(left, w) } {
        unsafe { *p = joined };
        return;
    }
    match (unsafe { crate::object::clone_object_value(left) }, unsafe {
        crate::object::clone_object_value(w)
    }) {
        (Object::Bytes(a), Object::Bytes(b)) => {
            let mut out = a.to_vec();
            out.extend_from_slice(&b);
            let rc: SharedSlice<u8> = out.into();
            let new_p = crate::object::into_owned(Object::Bytes(rc));
            unsafe {
                crate::object::Py_DecRef(left);
                *p = new_p;
            }
        }
        _ => {}
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyBytes_ConcatAndDel(p: *mut *mut PyObject, w: *mut PyObject) {
    unsafe { PyBytes_Concat(p, w) };
    unsafe { crate::object::Py_DecRef(w) };
}

// `PyBytes_FromFormat` / `PyBytes_FromFormatV` live in `varargs.c`:
// they are genuinely variadic (stable Rust cannot receive a `va_list`),
// and the C side implements CPython's full documented format-unit set
// (`%c %d %u %i %x %s %p %%` with `l`/`z` length flags and `%.Ns`
// precision — `test_bytes.test_from_format` exercises all of them).

// ----------------------------------------------------------------
// RFC 0029 — additional `PyByteArray_*` surface.
// ----------------------------------------------------------------

#[no_mangle]
pub unsafe extern "C" fn PyByteArray_Resize(o: *mut PyObject, size: PySsizeT) -> c_int {
    if o.is_null() || size < 0 {
        return -1;
    }
    if let Some(b) = unsafe { exact_bytearray(o) } {
        b.borrow_mut().resize(size as usize, 0);
        unsafe { crate::mirror::sync_bytearray_fields(o) };
        return 0;
    }
    match unsafe { crate::object::clone_object_value(o) } {
        Object::ByteArray(b) => {
            {
                let mut v = b.borrow_mut();
                v.resize(size as usize, 0);
            }
            // The resize likely reallocated; the faithful struct fields
            // (`ob_size`/`ob_bytes`) alias the buffer and must follow.
            if unsafe { crate::mirror::is_faithful_bytearray(o) } {
                unsafe { crate::mirror::sync_bytearray_fields(o) };
            }
            0
        }
        _ => {
            crate::errors::set_type_error("expected bytearray");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn PyByteArray_Concat(a: *mut PyObject, b: *mut PyObject) -> *mut PyObject {
    if a.is_null() || b.is_null() {
        return ptr::null_mut();
    }
    let mut out = match unsafe { crate::object::clone_object_value(a) } {
        Object::ByteArray(rc) => rc.borrow().clone(),
        Object::Bytes(rc) => rc.to_vec(),
        _ => {
            crate::errors::set_type_error("PyByteArray_Concat: expected bytes-like");
            return ptr::null_mut();
        }
    };
    match unsafe { crate::object::clone_object_value(b) } {
        Object::ByteArray(rc) => out.extend_from_slice(&rc.borrow()),
        Object::Bytes(rc) => out.extend_from_slice(&rc),
        _ => {}
    }
    let inner = Rc::new(weavepy_vm::sync::RefCell::new(out));
    crate::object::into_owned(Object::ByteArray(inner))
}

#[cfg(test)]
mod cache_ownership_tests {
    use super::*;

    #[test]
    fn a_text_is_followed_by_a_nul() {
        for n in 0..40 {
            let mut text = SharedStr::from("x".repeat(n).as_str());
            for _ in 0..2 {
                // SAFETY: the string lives, and its text ends with a NUL.
                let c = unsafe { CStr::from_ptr(SharedStr::as_c_text(&text)) };
                assert_eq!(c.to_bytes(), text.as_bytes());
                assert!(SharedStr::try_append(&mut text, "日本") || n == 0 || n == 1);
            }
        }
    }

    #[test]
    fn exported_buffers_survive_shared_owners_without_retaining_values() {
        let mut cache = CStrCache::default();
        let bytes = SharedSlice::from(&[0_u8, 1, 127, 255]);
        let key = bytes.as_ptr() as usize;
        let p = cache.get_or_insert(key, &bytes, ThinArc::downgrade(&bytes));
        assert_eq!(ThinArc::strong_count(&bytes), 1);
        let other = bytes.clone();
        drop(bytes);
        cache.sweep();
        assert_eq!(cache.map.len(), 1);
        // SAFETY: the value remains strongly owned. Sweeping preserves its
        // buffer, which holds the original bytes followed by a NUL byte.
        unsafe {
            assert_eq!(
                std::slice::from_raw_parts(p.cast::<u8>(), other.len() + 1),
                &[0, 1, 127, 255, 0],
            );
        }
        assert_eq!(
            cache.get_or_insert(key, &other, ThinArc::downgrade(&other)),
            p
        );
        drop(other);
        cache.sweep();
        assert!(cache.map.is_empty());
        assert_eq!(cache.bytes, 0);
    }
}
