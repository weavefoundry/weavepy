//! Native forms of the `ctypes` operations programs repeat: reading and
//! storing fields, elements and values, making instances, following
//! pointers, and calling C functions.
//!
//! The frozen `_ctypes.py` defines the types and everything they do; it
//! keeps an object's storage in slots, where the functions here read and
//! write it. [`b_accelerate`] takes the module's classes and the Python
//! functions these replace, and gives back the natives, which the module
//! puts in their places. A native serves the usual shapes and calls the
//! function it replaced for any other, before it has changed anything: that
//! function also raises every error.

use crate::error::RuntimeError;
use crate::object::{BuiltinFn, DictData, DictKey, MemoryViewBuffer, Object};
use crate::shared_value::{SharedSlice, SharedStr};
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, TypeObject};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use super::ffi::ScalarCall;

/// `_CData`'s slots, which every instance's layout starts with.
const CDATA: [&str; 8] = [
    "_b_buffer",
    "_b_offset",
    "_b_addr",
    "_b_base_",
    "_b_index",
    "_b_size",
    "_objects",
    "_b_shadow",
];
const BUF: usize = 0;
const OFF: usize = 1;
const ADDR: usize = 2;
const BASE: usize = 3;
const INDEX: usize = 4;
const SIZE: usize = 5;
const OBJS: usize = 6;
const SHADOW: usize = 7;

/// `CFuncPtr`'s own, after those.
const FUNC: [&str; 9] = [
    "_handle_addr",
    "_callable",
    "_com_name",
    "_paramflags",
    "_i_restype",
    "_i_argtypes",
    "_i_errcheck",
    "_b_thunk",
    "_b_plan",
];
const HANDLE: usize = 8;
const PARAMFLAGS: usize = 11;
const RESTYPE: usize = 12;
const ARGTYPES: usize = 13;
const ERRCHECK: usize = 14;
const PLAN: usize = 16;

const CFIELD: [&str; 7] = [
    "name",
    "type",
    "byte_offset",
    "byte_size",
    "index",
    "_bitfield_size",
    "_bit_offset",
];
const F_TYPE: usize = 1;
const F_OFFSET: usize = 2;
const F_INDEX: usize = 4;
const F_BITS: usize = 5;
const F_BIT_OFFSET: usize = 6;

const STGINFO: [&str; 13] = [
    "size",
    "align",
    "length",
    "final",
    "code",
    "swapped",
    "proto",
    "fields",
    "flags",
    "format",
    "pointer_type",
    "ffi_descr",
    "kind",
];
const I_SIZE: usize = 0;
const I_ALIGN: usize = 1;
const I_LENGTH: usize = 2;
const I_FINAL: usize = 3;
const I_PROTO: usize = 6;
const I_FIELDS: usize = 7;
const I_POINTER_TYPE: usize = 10;
const I_KIND: usize = 12;

const CARG: [&str; 5] = ["tag", "_obj", "_value", "_shadow", "_offset"];

// `_StgInfo.kind`: a simple type's code (of an array, its elements', where
// that is `c` or `u`) in the low byte, and what the type is.
const K_CODE: u32 = 0xff;
const K_SWAPPED: u32 = 1 << 8;
/// A subclass of a simple type, which reads back as an instance.
const K_SUBCLASS: u32 = 1 << 9;
const K_ARRAY: u32 = 1 << 10;
const K_POINTER: u32 = 1 << 11;
const K_FUNC: u32 = 1 << 12;
const K_SIMPLE: u32 = 1 << 14;

/// A native's answer: `None` leaves the call to the Python function.
type Fast = Option<Result<Object, RuntimeError>>;
type Kwargs<'a> = &'a [(String, Object)];

/// The classes of one `_ctypes` module, and the functions replaced.
struct Ctypes {
    carg: Rc<TypeObject>,
    info_layout: SharedSlice<DictKey>,
    field_layout: SharedSlice<DictKey>,
    carg_layout: SharedSlice<DictKey>,
    /// The first and last of [`CDATA`], interned as a layout's names are.
    first: SharedStr,
    last: SharedStr,
    plan: SharedStr,
    k_info: DictKey,
    /// The numbers that stand for `string_at` and `cast` in the place of a
    /// function's address.
    string_at: i64,
    cast: i64,
    slow: Vec<Object>,
    /// Types' storage information, by the version of the type (which holds
    /// it for as long as the version stands).
    infos: [(AtomicU64, AtomicUsize); INFOS],
    /// The natives made for [`NATIVES`], and the one that makes whole
    /// instances (see [`construct`]).
    ours: std::sync::OnceLock<(Vec<usize>, Rc<BuiltinFn>)>,
    /// The entries of [`NATIVES`] that are the `__init__` of simple types,
    /// arrays, pointers, and structures.
    inits: [usize; 4],
    /// The version of the type last found not to be made that way.
    not_whole: AtomicU64,
    /// The array types made last, by the version of the element type and
    /// the length.
    arrays: RefCell<std::collections::HashMap<(u64, i64), Object>>,
    /// `_CData.__buffer__`.
    buffer: Object,
}
const INFOS: usize = 64;

/// Whether the module was imported.
static LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `f` of the module's state, if `i` is an instance of a type of `ctypes`.
fn with_state<R>(i: &PyInstance, f: impl FnOnce(&Ctypes) -> Option<R>) -> Option<R> {
    if !LOADED.load(Relaxed) || crate::gil::free_threading_enabled() {
        return None;
    }
    // (`_CData` holds it, the last base before `object`.)
    let mro = i.cls_raw().mro.try_borrow().ok()?;
    let cdata = mro.get(mro.len().checked_sub(2)?)?;
    let state = cdata.native_ext.get()?.downcast_ref::<Ctypes>()?;
    f(state)
}

/// The items of the `ctypes` array `v`, as iterating it reads them.
pub(crate) fn items(v: &Object) -> Option<Vec<Object>> {
    let Object::Instance(i) = v else { return None };
    with_state(i, |c| {
        let (_, info, proto) = array(c, v)?;
        let cls = i.cls_raw();
        let (ours, _) = c.ours.get()?;
        let get = match cls.lookup("__getitem__") {
            Some(Object::Builtin(b)) => Rc::as_ptr(&b) as usize,
            _ => return None,
        };
        if ours[ARRAY_GET] != get || cls.lookup("__iter__").is_some() {
            return None;
        }
        let each = c.info(&proto)?;
        let n = usize::try_from(info.length).ok()?;
        if each.direct() && each.size != 0 && each.size <= 8 {
            return c.read(i, 0, n.checked_mul(each.size)?, |m| {
                m.chunks_exact(each.size)
                    .map(|b| value_of(each.code(), each.size, load(b, each.swapped())))
                    .collect()
            })?;
        }
        (0..info.length)
            .map(|k| c.get(i, &proto, k * each.size as i64, k, false))
            .collect()
    })
}

/// What `bytes(v)` copies, `v` an instance of a type of `ctypes` whose
/// `__buffer__` is `method`.
pub(crate) fn raw_bytes(v: &Object, method: &Object) -> Option<Vec<u8>> {
    let (Object::Instance(i), Object::BoundMethod(m)) = (v, method) else {
        return None;
    };
    with_state(i, |c| {
        let (Object::Function(f), Object::Function(ours)) = (&m.function, &c.buffer) else {
            return None;
        };
        if !Rc::ptr_eq(f, ours) {
            return None;
        }
        c.cdata(i, |v| {
            if matches!(v[BUF], Object::None) {
                return None;
            }
            memory(v, 0, usize::try_from(int(&v[SIZE])?).ok()?, |b| b.to_vec())
        })
    })
}

fn interned(s: &str) -> SharedStr {
    match crate::stdlib::sys::intern_name(s) {
        Object::Str(s) => s,
        _ => SharedStr::from(s),
    }
}

fn named(key: &DictKey, name: &SharedStr) -> bool {
    matches!(&key.0, Object::Str(s) if SharedStr::ptr_eq(s, name) || **s == **name)
}

/// Whether `layout` starts with `names`.
fn leads(layout: &[DictKey], names: &[&str]) -> bool {
    layout.len() >= names.len()
        && layout
            .iter()
            .zip(names)
            .all(|(k, n)| matches!(&k.0, Object::Str(s) if **s == **n))
}

/// `i`'s slots, laid out over its class's layout.
#[inline]
fn slots<R>(
    i: &PyInstance,
    f: impl FnOnce(&SharedSlice<DictKey>, &[Object]) -> Option<R>,
) -> Option<R> {
    let held;
    let cls = if crate::gil::free_threading_enabled() {
        held = i.cls();
        &*held
    } else {
        i.cls_raw()
    };
    let layout = cls.own_slot_layout()?;
    let s = i.slots.try_borrow().ok()?;
    f(layout, s.values_for_layout(layout)?)
}

/// `i`'s class.
#[inline]
fn class_of(i: &PyInstance) -> Rc<TypeObject> {
    if crate::gil::free_threading_enabled() {
        i.cls()
    } else {
        i.cls_shared()
    }
}

/// `i`'s slots, laid out over `layout`.
#[inline]
fn slots_over<R>(
    i: &PyInstance,
    layout: &SharedSlice<DictKey>,
    f: impl FnOnce(&[Object]) -> Option<R>,
) -> Option<R> {
    let s = i.slots.try_borrow().ok()?;
    f(s.values_for_layout(layout)?)
}

fn int(o: &Object) -> Option<i64> {
    match o {
        Object::Int(v) => Some(*v),
        Object::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// An `int`'s low 64 bits, of its two's complement.
fn low64(o: &Object) -> Option<u64> {
    match o {
        Object::Int(v) => Some(*v as u64),
        Object::Bool(b) => Some(u64::from(*b)),
        Object::Long(b) => {
            let low = b.iter_u64_digits().next().unwrap_or(0);
            Some(if b.sign() == num_bigint::Sign::Minus {
                low.wrapping_neg()
            } else {
                low
            })
        }
        _ => None,
    }
}

/// The value `n` low-order bytes hold.
fn load(b: &[u8], swapped: bool) -> u64 {
    let mut w = [0u8; 8];
    let n = b.len();
    if cfg!(target_endian = "little") != swapped {
        w[..n].copy_from_slice(b);
        u64::from_le_bytes(w)
    } else {
        w[8 - n..].copy_from_slice(b);
        u64::from_be_bytes(w)
    }
}

/// Write the low-order bytes of `v` over `b`.
fn store(b: &mut [u8], v: u64, swapped: bool) {
    let n = b.len();
    if cfg!(target_endian = "little") != swapped {
        b.copy_from_slice(&v.to_le_bytes()[..n]);
    } else {
        b.copy_from_slice(&v.to_be_bytes()[8 - n..]);
    }
}

/// What a simple type's getter makes of the bits it holds.
fn value_of(code: u8, size: usize, bits: u64) -> Option<Object> {
    Some(match code {
        b'b' | b'h' | b'i' | b'l' | b'q' => {
            let shift = 64 - size * 8;
            Object::Int(((bits << shift) as i64) >> shift)
        }
        b'B' | b'H' | b'I' | b'L' | b'Q' => crate::object::int_from_i128(i128::from(bits)),
        b'd' => Object::Float(crate::object::tag_unpacked_nan(f64::from_bits(bits))),
        b'f' => Object::Float(crate::object::tag_unpacked_nan(f64::from(f32::from_bits(
            bits as u32,
        )))),
        b'c' => Object::new_bytes([bits as u8]),
        b'?' => Object::Bool(bits as u8 != 0),
        b'u' => {
            let c = char::from_u32(bits as u32)?;
            Object::from_str(c.encode_utf8(&mut [0u8; 4]))
        }
        b'P' if bits == 0 => Object::None,
        b'P' => crate::object::int_from_i128(i128::from(bits)),
        b'z' if bits == 0 => Object::None,
        // SAFETY: what reading a `char *` through ctypes means.
        b'z' => Object::new_bytes(
            unsafe { std::ffi::CStr::from_ptr(bits as usize as *const _) }.to_bytes(),
        ),
        _ => return None,
    })
}

/// The bits a simple type's setter stores for `value`, where that needs no
/// other object kept and runs no Python code.
fn bits_of(code: u8, size: usize, value: &Object) -> Option<u64> {
    match code {
        b'b' | b'h' | b'i' | b'l' | b'q' | b'B' | b'H' | b'I' | b'L' | b'Q' => low64(value),
        b'd' | b'f' => {
            let v = match value {
                Object::Float(v) => crate::object::untag_nan(*v),
                Object::Int(v) => *v as f64,
                Object::Bool(b) => f64::from(u8::from(*b)),
                _ => return None,
            };
            Some(if code == b'd' {
                v.to_bits()
            } else {
                u64::from((v as f32).to_bits())
            })
        }
        b'?' => Some(u64::from(match value {
            Object::Bool(b) => *b,
            Object::Int(v) => *v != 0,
            Object::None => false,
            Object::Float(v) => *v != 0.0,
            _ => return None,
        })),
        b'c' => match value {
            Object::Bytes(b) if b.len() == 1 => Some(u64::from(b[0])),
            Object::Int(v) => u8::try_from(*v).ok().map(u64::from),
            _ => None,
        },
        b'u' => match value {
            Object::Str(s) => {
                let mut chars = s.chars();
                let c = chars.next()?;
                (chars.next().is_none() && (size == 4 || c as u32 <= 0xffff)).then_some(c as u64)
            }
            _ => None,
        },
        b'P' | b'z' | b'Z' => match value {
            Object::None => Some(0),
            _ => low64(value),
        },
        _ => None,
    }
}

/// The `n` bytes at `off` of the memory the slots `v` describe.
#[inline]
fn memory<R>(v: &[Object], off: i64, n: usize, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
    match &v[BUF] {
        Object::ByteArray(b) => {
            let at = usize::try_from(int(&v[OFF])? + off).ok()?;
            let mut b = b.try_borrow_mut().ok()?;
            b.get_mut(at..at.checked_add(n)?).map(f)
        }
        Object::None => {
            let addr = low64(&v[ADDR])? as usize;
            if addr == 0 {
                return None;
            }
            let p = addr.wrapping_add(off as usize) as *mut u8;
            // SAFETY: what an instance over an address means: the program
            // says its type's memory is there.
            Some(f(unsafe { std::slice::from_raw_parts_mut(p, n) }))
        }
        Object::MemoryView(mv) => {
            if mv.released.get() || mv.readonly.get() || !mv.strides.borrow().is_empty() {
                return None;
            }
            let at = usize::try_from(int(&v[OFF])? + off).ok()?;
            if at.checked_add(n)? > mv.len.get() {
                return None;
            }
            let at = mv.start.get() + at;
            match &mv.buffer {
                MemoryViewBuffer::Bytes(_) => None,
                MemoryViewBuffer::ByteArray(b) => {
                    let mut b = b.try_borrow_mut().ok()?;
                    b.get_mut(at..at + n).map(f)
                }
                MemoryViewBuffer::Shared(b) => {
                    // SAFETY: a live export of a region at least as long.
                    let p = unsafe { b.data_ptr().add(at) };
                    Some(f(unsafe { std::slice::from_raw_parts_mut(p, n) }))
                }
            }
        }
        _ => None,
    }
}

/// Where the memory the slots `v` describe starts.
fn address(v: &[Object]) -> Option<u64> {
    let base = match &v[BUF] {
        Object::ByteArray(b) => b.try_borrow().ok()?.as_ptr() as u64,
        Object::None => return low64(&v[ADDR]),
        Object::MemoryView(mv) if !mv.released.get() => {
            (match &mv.buffer {
                MemoryViewBuffer::Bytes(b) => b.as_ptr() as u64,
                MemoryViewBuffer::ByteArray(b) => b.try_borrow().ok()?.as_ptr() as u64,
                MemoryViewBuffer::Shared(b) => b.data_ptr() as u64,
            }) + mv.start.get() as u64
        }
        _ => return None,
    };
    Some(base.wrapping_add(int(&v[OFF])? as u64))
}

/// Up to 64 bytes in place, more on the heap: a copy between two objects'
/// memory, which may overlap.
enum Copied {
    Small([u8; 64], usize),
    Large(Vec<u8>),
}

impl Copied {
    fn of(b: &[u8]) -> Self {
        if b.len() <= 64 {
            let mut small = [0u8; 64];
            small[..b.len()].copy_from_slice(b);
            Copied::Small(small, b.len())
        } else {
            Copied::Large(b.to_vec())
        }
    }
    fn bytes(&self) -> &[u8] {
        match self {
            Copied::Small(b, n) => &b[..*n],
            Copied::Large(b) => b,
        }
    }
}

fn until_nul(b: &[u8]) -> &[u8] {
    b.iter().position(|&c| c == 0).map_or(b, |n| &b[..n])
}

/// A type's storage information, its element type aside.
#[derive(Clone, Copy)]
struct Info {
    size: usize,
    length: i64,
    kind: u32,
    last: bool,
}

impl Info {
    fn code(self) -> u8 {
        (self.kind & K_CODE) as u8
    }
    /// A fundamental type, which reads back as a Python value.
    fn direct(self) -> bool {
        self.kind & (K_SIMPLE | K_SUBCLASS) == K_SIMPLE
    }
    fn swapped(self) -> bool {
        self.kind & K_SWAPPED != 0
    }
}

fn read_info(v: &[Object]) -> Option<Info> {
    Some(Info {
        size: usize::try_from(int(&v[I_SIZE])?).ok()?,
        length: int(&v[I_LENGTH])?,
        kind: u32::try_from(int(&v[I_KIND])?).ok()?,
        last: matches!(v[I_FINAL], Object::Bool(true)),
    })
}

/// The new instance's place in memory.
enum At {
    /// Fresh memory of its own, holding these bytes.
    Own(Vec<u8>),
    Address(u64),
    /// In the first eight slots of its parent, that many bytes on.
    Within([Object; 3], i64),
}

impl Ctypes {
    fn with_info<R>(&self, cls: &TypeObject, f: impl FnOnce(&[Object]) -> Option<R>) -> Option<R> {
        let ver = cls.attr_version.stamp();
        let known = &self.infos[ver as usize % INFOS];
        let shared = crate::gil::free_threading_enabled();
        if known.0.load(Relaxed) == ver && ver != 0 && !shared {
            // SAFETY: the type, as it was, holds the instance.
            let i = unsafe { &*(known.1.load(Relaxed) as *const PyInstance) };
            return slots_over(i, &self.info_layout, f);
        }
        let d = cls.dict.try_borrow().ok()?;
        let Some(Object::Instance(i)) = d.get(&self.k_info) else {
            return None;
        };
        if !shared {
            known.0.store(ver, Relaxed);
            known.1.store(Rc::as_ptr(i) as usize, Relaxed);
        }
        slots_over(i, &self.info_layout, f)
    }

    fn info(&self, cls: &TypeObject) -> Option<Info> {
        self.with_info(cls, read_info)
    }

    fn proto(&self, cls: &TypeObject) -> Option<Rc<TypeObject>> {
        self.with_info(cls, |v| match &v[I_PROTO] {
            Object::Type(t) => Some(t.clone()),
            _ => None,
        })
    }

    /// Whether `layout` is a ctypes object's.
    #[inline]
    fn cdata_layout(&self, layout: &[DictKey]) -> bool {
        layout.len() >= CDATA.len()
            && named(&layout[BUF], &self.first)
            && named(&layout[SHADOW], &self.last)
    }

    /// The slots of the ctypes object `i`.
    #[inline]
    fn cdata<R>(&self, i: &PyInstance, f: impl FnOnce(&[Object]) -> Option<R>) -> Option<R> {
        slots(i, |layout, v| {
            if self.cdata_layout(layout) {
                f(v)
            } else {
                None
            }
        })
    }

    /// `o`, if it is a ctypes object.
    fn object<'a>(&self, o: &'a Object) -> Option<&'a Rc<PyInstance>> {
        match o {
            Object::Instance(i) if self.cdata(i, |_| Some(())).is_some() => Some(i),
            _ => None,
        }
    }

    fn read<R>(&self, i: &PyInstance, off: i64, n: usize, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        self.cdata(i, |v| memory(v, off, n, |b| f(b)))
    }

    fn write(&self, i: &PyInstance, off: i64, data: &[u8]) -> Option<()> {
        self.cdata(i, |v| {
            memory(v, off, data.len(), |b| b.copy_from_slice(data))
        })
    }

    /// Set two of `i`'s slots, dropping what they held afterwards.
    fn set_slots(&self, i: &PyInstance, set: [(usize, Object); 2]) -> Option<()> {
        let atomic = set.iter().all(|(_, o)| crate::gc_trace::is_atomic(o));
        let cls = class_of(i);
        let layout = cls.own_slot_layout()?;
        let old = {
            let mut s = i.slots.try_borrow_mut().ok()?;
            let v = s.values_for_layout_mut(layout)?;
            set.map(|(at, o)| std::mem::replace(&mut v[at], o))
        };
        if !atomic {
            i.ensure_gc_tracked();
        }
        drop(old);
        Some(())
    }

    /// A new instance of `cls`, without calling its `__init__`.
    fn make(
        &self,
        cls: &Rc<TypeObject>,
        info: Info,
        at: At,
        base: Object,
        index: i64,
    ) -> Option<Object> {
        // (The first instance of a type settles it: the Python function's.)
        if !info.last && matches!(at, At::Own(_)) {
            return None;
        }
        if !crate::object_new_plain_memo(cls) {
            let vm = crate::vm_singletons::current_interpreter_ptr()?;
            // SAFETY: published by the frame that called this native.
            if !unsafe { &*vm }.instance_plan(cls).object_new_plain {
                return None;
            }
        }
        let layout = cls.own_slot_layout()?;
        if !self.cdata_layout(layout) {
            return None;
        }
        let o = crate::builtin_types::plain_instance(cls.clone());
        let Object::Instance(i) = &o else { return None };
        let (buf, off, addr) = match at {
            At::Own(b) => (
                Object::ByteArray(Rc::new(RefCell::new(b))),
                Object::Int(0),
                Object::Int(0),
            ),
            At::Address(a) => (
                Object::None,
                Object::Int(0),
                crate::object::int_from_i128(i128::from(a)),
            ),
            At::Within([buf, off, addr], by) => match buf {
                Object::None => (
                    buf,
                    Object::Int(0),
                    crate::object::int_from_i128(i128::from(low64(&addr)?.wrapping_add(by as u64))),
                ),
                _ => (buf, Object::Int(int(&off)? + by), Object::Int(0)),
            },
        };
        let atomic = crate::gc_trace::is_atomic(&buf) && crate::gc_trace::is_atomic(&base);
        {
            let mut s = i.slots.try_borrow_mut().ok()?;
            let v = s.values_for_layout_mut(layout)?;
            v[BUF] = buf;
            v[OFF] = off;
            v[ADDR] = addr;
            v[BASE] = base;
            v[INDEX] = Object::Int(index);
            v[SIZE] = Object::Int(info.size as i64);
            v[OBJS] = Object::None;
            v[SHADOW] = Object::None;
        }
        if !atomic {
            i.ensure_gc_tracked();
        }
        Some(o)
    }

    /// The object of type `ftype` that lies `off` bytes into `parent`.
    fn view(
        &self,
        parent: &Rc<PyInstance>,
        ftype: &Rc<TypeObject>,
        info: Info,
        off: i64,
        index: i64,
    ) -> Option<Object> {
        let place = self.cdata(parent, |v| {
            Some([v[BUF].clone(), v[OFF].clone(), v[ADDR].clone()])
        })?;
        self.make(
            ftype,
            info,
            At::Within(place, off),
            Object::Instance(parent.clone()),
            index,
        )
    }

    // -- What an object keeps alive ------------------------------------

    /// The object whose memory `i` shares, with a dict to keep others in
    /// if its type has parts (`_container_of`).
    fn container(&self, i: &Rc<PyInstance>) -> Option<Rc<PyInstance>> {
        let mut root = i.clone();
        while let Some(base) = self.cdata(&root, |v| match &v[BASE] {
            Object::None => Some(None),
            Object::Instance(b) => Some(Some(b.clone())),
            _ => None,
        })? {
            root = base;
        }
        let empty = self.cdata(&root, |v| Some(matches!(v[OBJS], Object::None)))?;
        if empty && self.info(&class_of(&root)).is_some_and(|i| i.length > 0) {
            let d = Object::Dict(Rc::new(RefCell::new(DictData::default())));
            crate::gc_trace::track(&d);
            let shadow = self.cdata(&root, |v| Some(v[SHADOW].clone()))?;
            self.set_slots(&root, [(OBJS, d), (SHADOW, shadow)])?;
        }
        Some(root)
    }

    /// What `i`'s container keeps (`_get_keeped`).
    fn kept(&self, i: &Rc<PyInstance>) -> Option<Object> {
        let root = self.container(i)?;
        self.cdata(&root, |v| Some(v[OBJS].clone()))
    }

    /// Keep `keep` alive as long as `target`'s memory (`_keep_ref`).
    fn keep(&self, target: &Rc<PyInstance>, index: i64, keep: Object) -> Option<()> {
        if matches!(keep, Object::None) {
            return Some(());
        }
        let root = self.container(target)?;
        let objs = self.cdata(&root, |v| Some(v[OBJS].clone()))?;
        let Object::Dict(d) = objs else {
            return self.set_slots(&root, [(OBJS, keep), (SHADOW, Object::None)]);
        };
        let mut key = String::new();
        hex(&mut key, index as u32);
        let mut at = target.clone();
        while let Some((base, index)) = self.cdata(&at, |v| match &v[BASE] {
            Object::Instance(b) => Some(Some((b.clone(), int(&v[INDEX])?))),
            _ => Some(None),
        })? {
            key.push(':');
            hex(&mut key, index as u32);
            at = base;
        }
        let old = d
            .try_borrow_mut()
            .ok()?
            .insert(DictKey(Object::from_str(key)), keep);
        drop(old);
        Some(())
    }

    // -- Reading and storing a part ------------------------------------

    /// The part of type `ftype` that lies `off` bytes into `obj`.
    fn get(
        &self,
        obj: &Rc<PyInstance>,
        ftype: &Rc<TypeObject>,
        off: i64,
        index: i64,
        field: bool,
    ) -> Option<Object> {
        let info = self.info(ftype)?;
        if info.direct() {
            let bits = self.read(obj, off, info.size.min(8), |b| load(b, info.swapped()))?;
            return value_of(info.code(), info.size, bits);
        }
        if field && info.kind & K_ARRAY != 0 && info.code() != 0 {
            // A field that is an array of characters reads as text.
            return if info.code() == b'c' {
                self.read(obj, off, info.size, |b| Object::new_bytes(until_nul(b)))
            } else {
                None
            };
        }
        self.view(obj, ftype, info, off, index)
    }

    /// Store `value` as the part of type `ftype` that lies `off` bytes into
    /// `obj`.
    fn set(
        &self,
        obj: &Rc<PyInstance>,
        ftype: &Rc<TypeObject>,
        off: i64,
        index: i64,
        value: &Object,
        field: bool,
    ) -> Option<()> {
        let info = self.info(ftype)?;
        if info.kind & K_SIMPLE != 0 {
            if info.size <= 8 {
                if let Some(bits) = bits_of(info.code(), info.size, value) {
                    return self.cdata(obj, |v| {
                        memory(v, off, info.size, |b| store(b, bits, info.swapped()))
                    });
                }
                if let (b'z', Object::Bytes(b)) = (info.code(), value) {
                    let at = SharedSlice::as_c_bytes(b) as u64;
                    self.cdata(obj, |v| memory(v, off, info.size, |m| store(m, at, false)))?;
                    return self.keep(obj, index, value.clone());
                }
            }
        } else if info.kind & K_POINTER != 0 {
            if matches!(value, Object::None) {
                return self.write(obj, off, &[0u8; size_of::<usize>()]);
            }
        } else if field && info.kind & K_ARRAY != 0 && info.code() != 0 {
            let (b'c', Object::Bytes(b)) = (info.code(), value) else {
                return None;
            };
            let text = until_nul(b);
            if text.len() > info.size {
                return None;
            }
            let ends = text.len() < info.size;
            return self.cdata(obj, |v| {
                memory(v, off, text.len() + usize::from(ends), |m| {
                    m[..text.len()].copy_from_slice(text);
                    if ends {
                        m[text.len()] = 0;
                    }
                })
            });
        }
        let Object::Instance(from) = value else {
            return None;
        };
        let cls = class_of(from);
        if cls.is_subclass_of(ftype) {
            let data = self.read(from, 0, info.size, Copied::of)?;
            self.write(obj, off, data.bytes())?;
            let kept = self.kept(from)?;
            return self.keep(obj, index, kept);
        }
        // An array for a pointer to its elements' type.
        if info.kind & K_POINTER != 0
            && self.info(&cls)?.kind & K_ARRAY != 0
            && Rc::ptr_eq(&self.proto(&cls)?, &self.proto(ftype)?)
        {
            let at = self.cdata(from, address)? as usize;
            self.write(obj, off, &at.to_ne_bytes())?;
            return self.keep(obj, index, value.clone());
        }
        None
    }

    fn field<R>(&self, f: &Object, with: impl FnOnce(&[Object]) -> Option<R>) -> Option<R> {
        let Object::Instance(f) = f else { return None };
        slots_over(f, &self.field_layout, with)
    }

    fn field_get(&self, field: &Object, obj: &Object) -> Option<Object> {
        let (ftype, off, index, bits, bit_off) = self.field_parts(field)?;
        let obj = self.object(obj)?;
        if bits == 0 {
            return self.get(obj, &ftype, off, index, true);
        }
        let info = self.info(&ftype)?;
        let unit = self.read(obj, off, info.size.min(8), |b| load(b, info.swapped()))?;
        let v = (unit >> bit_off) << (64 - bits);
        Some(if info.code().is_ascii_lowercase() {
            Object::Int((v as i64) >> (64 - bits))
        } else {
            crate::object::int_from_i128(i128::from(v >> (64 - bits)))
        })
    }

    fn field_set(&self, field: &Object, obj: &Object, value: &Object) -> Option<()> {
        let (ftype, off, index, bits, bit_off) = self.field_parts(field)?;
        let obj = self.object(obj)?;
        if bits == 0 {
            return self.set(obj, &ftype, off, index, value, true);
        }
        let value = low64(value)?;
        let info = self.info(&ftype)?;
        let mask = (u64::MAX >> (64 - bits)) << bit_off;
        self.cdata(obj, |v| {
            memory(v, off, info.size.min(8), |b| {
                let unit = load(b, info.swapped());
                let unit = unit & !mask | (value << bit_off) & mask;
                store(b, unit, info.swapped());
            })
        })
    }

    #[allow(clippy::type_complexity)]
    fn field_parts(&self, field: &Object) -> Option<(Rc<TypeObject>, i64, i64, u32, u32)> {
        self.field(field, |f| {
            let Object::Type(t) = &f[F_TYPE] else {
                return None;
            };
            Some((
                t.clone(),
                int(&f[F_OFFSET])?,
                int(&f[F_INDEX])?,
                int(&f[F_BITS])? as u32,
                int(&f[F_BIT_OFFSET])? as u32,
            ))
        })
    }

    /// The memory a pointer object holds the address of.
    fn target(&self, i: &PyInstance) -> Option<u64> {
        let at = self.read(i, 0, size_of::<usize>(), |b| load(b, false))?;
        (at != 0).then_some(at)
    }

    /// The function a native replaced.
    fn slow(&self, which: usize, args: &[Object], kw: Kwargs) -> Result<Object, RuntimeError> {
        let Some(vm) = crate::vm_singletons::current_interpreter_ptr() else {
            return Err(crate::error::runtime_error("no running interpreter"));
        };
        // SAFETY: published by the frame that called this native.
        unsafe { &mut *vm }.call_object(self.slow[which].clone(), args, kw)
    }
}

/// Add `v`'s hexadecimal digits to `out`.
fn hex(out: &mut String, v: u32) {
    let digits = (32 - v.leading_zeros()).div_ceil(4).max(1);
    for at in (0..digits).rev() {
        let digit = (v >> (4 * at)) & 15;
        out.push(char::from_digit(digit, 16).expect("less than 16"));
    }
}

fn done(r: Option<()>) -> Fast {
    r.map(|()| Ok(Object::None))
}

// ----------------------------------------------------------------------
// The natives, by the name of what each replaces
// ----------------------------------------------------------------------

fn field_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    c.field_get(a.first()?, a.get(1)?).map(Ok)
}

fn field_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [field, obj, value] = a else { return None };
    done(c.field_set(field, obj, value))
}

/// `_CData.__new__`: zeroed memory of the instance's own.
fn data_new(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let Object::Type(cls) = a.first()? else {
        return None;
    };
    let info = c.info(cls)?;
    let o = c.make(cls, info, At::Own(vec![0u8; info.size]), Object::None, 0)?;
    note_whole(c, cls, info);
    Some(Ok(o))
}

/// The entry of [`NATIVES`] that is the `__init__` of a type of this kind.
fn init_for(c: &Ctypes, info: Info) -> usize {
    c.inits[if info.kind & K_SIMPLE != 0 {
        0
    } else if info.kind & K_ARRAY != 0 {
        1
    } else if info.kind & K_POINTER != 0 {
        2
    } else {
        3
    }]
}

/// Have calls of `cls` go to [`construct`] if its `__new__` and `__init__`
/// are the natives here: an instance of it was just made.
fn note_whole(c: &Ctypes, cls: &TypeObject, info: Info) {
    let ver = cls.attr_version.stamp();
    if cls.native_ctor_ver.get() == ver
        || c.not_whole.load(Relaxed) == ver
        || info.kind & K_FUNC != 0
    {
        return;
    }
    let Some((ours, whole)) = c.ours.get() else {
        return;
    };
    let is = |name: &str, native: fn(&str) -> bool| {
        let f = match cls.lookup(name) {
            Some(Object::Builtin(b)) => b,
            Some(Object::StaticMethod(m)) => match &m.func() {
                Object::Builtin(b) => b.clone(),
                _ => return false,
            },
            _ => return false,
        };
        let at = Rc::as_ptr(&f) as usize;
        NATIVES
            .iter()
            .zip(ours)
            .any(|((key, ..), p)| *p == at && native(key))
    };
    if is("__new__", |k| k.ends_with(".__new__")) && is("__init__", |k| k.ends_with(".__init__")) {
        let _ = cls.native_ctor.set(whole.clone());
        cls.native_ctor_ver.set(ver);
    } else {
        c.not_whole.store(ver, Relaxed);
    }
}

/// `cls(*args, **kw)` for a type found by [`note_whole`].
fn construct(c: &Rc<Ctypes>, a: &[Object], kw: Kwargs) -> Result<Object, RuntimeError> {
    let whole = |cls: &Rc<TypeObject>| {
        let info = c.info(cls)?;
        let o = c.make(cls, info, At::Own(vec![0u8; info.size]), Object::None, 0)?;
        if a.len() == 1 && kw.is_empty() {
            return Some(Ok(o));
        }
        if let (true, [_, value], true) = (info.kind & K_SIMPLE != 0, a, kw.is_empty()) {
            if set_value(c, &o, value).is_some() {
                return Some(Ok(o));
            }
        }
        let which = init_for(c, info);
        let mut all = a.to_vec();
        all[0] = o.clone();
        let done = NATIVES[which].3(c, &all, kw).unwrap_or_else(|| c.slow(which, &all, kw));
        Some(done.map(|_| o))
    };
    let Some(Object::Type(cls)) = a.first() else {
        return Err(crate::error::type_error("a class is needed"));
    };
    if let Some(r) = whole(cls) {
        return r;
    }
    let Some(vm) = crate::vm_singletons::current_interpreter_ptr() else {
        return Err(crate::error::runtime_error("no running interpreter"));
    };
    // SAFETY: published by the frame that called this native.
    unsafe { &mut *vm }.type_call_default(cls, &a[1..], kw)
}

/// `_Pointer.__new__`: the same, of a type that says what it points to.
fn pointer_new(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    let Object::Type(cls) = a.first()? else {
        return None;
    };
    c.proto(cls)?;
    data_new(c, a, kw)
}

fn value_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let i = c.object(a.first()?)?;
    let info = c.info(&class_of(i))?;
    if info.kind & K_SIMPLE == 0 {
        return None;
    }
    let bits = c.read(i, 0, info.size.min(8), |b| load(b, info.swapped()))?;
    value_of(info.code(), info.size, bits).map(Ok)
}

fn set_value(c: &Ctypes, this: &Object, value: &Object) -> Option<()> {
    if matches!(value, Object::Instance(_)) {
        return None;
    }
    let i = c.object(this)?;
    c.set(i, &class_of(i), 0, 0, value, false)
}

fn value_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, value] = a else { return None };
    done(set_value(c, this, value))
}

fn simple_init(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    match a {
        [_] => Some(Ok(Object::None)),
        [this, value] => done(set_value(c, this, value)),
        _ => None,
    }
}

/// `T * n` and `n * T`: the array type, if it was made lately.
fn array_type(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [Object::Type(cls), Object::Int(n)] = a else {
        return None;
    };
    let ver = cls.attr_version.stamp();
    if ver == 0 || crate::gil::free_threading_enabled() {
        return None;
    }
    if let Some(t) = c.arrays.try_borrow().ok()?.get(&(ver, *n)) {
        return Some(Ok(t.clone()));
    }
    let made = c.slow(SLOW_ARRAY_TYPE, a, &[]);
    // (Making it may have changed the element type, which it settles.)
    let ver = cls.attr_version.stamp();
    if let (Ok(t @ Object::Type(_)), Ok(mut all)) = (&made, c.arrays.try_borrow_mut()) {
        if all.len() >= 1024 {
            all.clear();
        }
        all.insert((ver, *n), t.clone());
    }
    Some(made)
}

/// `T.__pointer_type__`, if there is one.
fn pointer_type(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [Object::Type(cls)] = a else { return None };
    c.with_info(cls, |v| match &v[I_POINTER_TYPE] {
        t @ Object::Type(_) => Some(Ok(t.clone())),
        _ => None,
    })
}

/// `Structure.__init__` and `Union.__init__`: fields by position, then by
/// name.
fn struct_init(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    let (this, args) = a.split_first()?;
    let obj = c.object(this)?;
    let cls = class_of(obj);
    if args.is_empty() && kw.is_empty() {
        return Some(Ok(Object::None));
    }
    // (Each is an attribute store, which a class may take over.)
    let (_, owner) = cls.lookup_with_owner("__setattr__")?;
    if !owner.flags.is_builtin {
        return None;
    }
    let mut stores: Vec<(SharedStr, Object, &Object)> = Vec::with_capacity(args.len() + kw.len());
    if !args.is_empty() {
        c.with_info(&cls, |v| {
            let Object::Dict(fields) = &v[I_FIELDS] else {
                return None;
            };
            let fields = fields.try_borrow().ok()?;
            // (A field that takes the name of a base's leaves fewer names
            // than fields.)
            if args.len() > fields.len() || int(&v[I_LENGTH])? != fields.len() as i64 {
                return None;
            }
            for ((name, field), value) in fields.iter().zip(args) {
                let Object::Str(name) = &name.0 else {
                    return None;
                };
                stores.push((name.clone(), field.clone(), value));
            }
            Some(())
        })?;
        if kw
            .iter()
            .any(|(k, _)| stores.iter().any(|(name, ..)| **name == **k))
        {
            return None;
        }
    }
    for (name, field, _) in &stores {
        // (What the attribute's store finds.)
        if !matches!((cls.lookup(name)?, field), (Object::Instance(found), Object::Instance(field)) if Rc::ptr_eq(&found, field))
        {
            return None;
        }
    }
    let vm = crate::vm_singletons::current_interpreter_ptr()?;
    // SAFETY: published by the frame that called this native.
    let vm = unsafe { &mut *vm };
    for (name, field, value) in stores {
        if c.field_set(&field, this, value).is_none() {
            if let Err(e) = vm.store_attr_public(this, &name, value.clone()) {
                return Some(Err(e));
            }
        }
    }
    for (name, value) in kw {
        if let Some(field) = cls.lookup(name) {
            if c.field_set(&field, this, value).is_some() {
                continue;
            }
        }
        if let Err(e) = vm.store_attr_public(this, name, value.clone()) {
            return Some(Err(e));
        }
    }
    Some(Ok(Object::None))
}

/// The array `o`, its type's information and element type.
fn array<'a>(c: &Ctypes, o: &'a Object) -> Option<(&'a Rc<PyInstance>, Info, Rc<TypeObject>)> {
    let i = c.object(o)?;
    let cls = class_of(i);
    let info = c.info(&cls)?;
    if info.kind & K_ARRAY == 0 {
        return None;
    }
    Some((i, info, c.proto(&cls)?))
}

fn array_len(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let (_, info, _) = array(c, a.first()?)?;
    Some(Ok(Object::Int(info.length)))
}

fn position(index: &Object, len: i64) -> Option<i64> {
    let at = int(index)?;
    let at = if at < 0 { at + len } else { at };
    (0..len).contains(&at).then_some(at)
}

/// The error of an `int` outside an array.
fn no_such_item(index: &Object) -> Fast {
    int(index).map(|_| Err(crate::error::index_error("invalid index")))
}

fn array_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, index] = a else { return None };
    let (i, info, proto) = array(c, this)?;
    let each = c.info(&proto)?;
    let size = each.size as i64;
    if let Object::Slice(s) = index {
        if !each.direct() || each.size > 8 {
            return None;
        }
        let plain = |o: &Object| matches!(o, Object::None | Object::Int(_));
        if !(plain(&s.start) && plain(&s.stop) && plain(&s.step)) {
            return None;
        }
        let at = crate::slice_indices(usize::try_from(info.length).ok()?, s).ok()?;
        return c
            .read(i, 0, info.size, |m| {
                if each.code() == b'c' {
                    return Some(Object::new_bytes(
                        at.iter().map(|&k| m[k]).collect::<Vec<_>>(),
                    ));
                }
                let mut out = Vec::with_capacity(at.len());
                for k in at {
                    let bits = load(&m[k * each.size..(k + 1) * each.size], each.swapped());
                    out.push(value_of(each.code(), each.size, bits)?);
                }
                if each.code() == b'u' {
                    return None;
                }
                Some(Object::new_list(out))
            })?
            .map(Ok);
    }
    let Some(at) = position(index, info.length) else {
        return no_such_item(index);
    };
    c.get(i, &proto, at * size, at, false).map(Ok)
}

fn array_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, index, value] = a else { return None };
    let (i, info, proto) = array(c, this)?;
    let each = c.info(&proto)?;
    if let Object::Slice(s) = index {
        // The whole of it, or a run, from a list or tuple of plain values.
        if each.kind & K_SIMPLE == 0
            || each.size > 8
            || !matches!(s.step, Object::None | Object::Int(1))
        {
            return None;
        }
        let n = usize::try_from(info.length).ok()?;
        let (from, to) = crate::Interpreter::slice_bounds(s, n)?;
        let to = to.max(from);
        let list;
        let values: &[Object] = match value {
            Object::Tuple(t) => t,
            Object::List(l) => {
                list = l.try_borrow().ok()?;
                &list
            }
            _ => return None,
        };
        if values.len() != to - from {
            return None;
        }
        let mut data = Vec::with_capacity(values.len() * each.size);
        for v in values {
            let bits = bits_of(each.code(), each.size, v)?;
            let at = data.len();
            data.resize(at + each.size, 0);
            store(&mut data[at..], bits, each.swapped());
        }
        return done(c.write(i, (from * each.size) as i64, &data));
    }
    let Some(at) = position(index, info.length) else {
        return no_such_item(index);
    };
    done(c.set(i, &proto, at * each.size as i64, at, value, false))
}

fn array_init(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    let (this, args) = a.split_first()?;
    let (i, info, proto) = array(c, this)?;
    if args.len() as i64 > info.length || !kw.is_empty() {
        return None;
    }
    let size = c.info(&proto)?.size as i64;
    for (k, value) in args.iter().enumerate() {
        let k = k as i64;
        if c.set(i, &proto, k * size, k, value, false).is_none() {
            let item = [this.clone(), Object::Int(k), value.clone()];
            if let Err(e) = c.slow(SLOW_ARRAY_SET, &item, &[]) {
                return Some(Err(e));
            }
        }
    }
    Some(Ok(Object::None))
}

/// A `c_char` array and its length in bytes.
fn chars<'a>(c: &Ctypes, o: &'a Object) -> Option<(&'a Rc<PyInstance>, usize)> {
    let i = c.object(o)?;
    let info = c.info(&class_of(i))?;
    if info.kind & K_ARRAY == 0 || info.code() != b'c' {
        return None;
    }
    // (`resize` may have grown it.)
    Some((i, c.cdata(i, |v| usize::try_from(int(&v[SIZE])?).ok())?))
}

fn text_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let (i, n) = chars(c, a.first()?)?;
    c.read(i, 0, n, |b| Object::new_bytes(until_nul(b))).map(Ok)
}

fn text_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, Object::Bytes(b)] = a else {
        return None;
    };
    let (i, n) = chars(c, this)?;
    if b.len() > n {
        return None;
    }
    let ends = b.len() < n;
    done(c.cdata(i, |v| {
        memory(v, 0, b.len() + usize::from(ends), |m| {
            m[..b.len()].copy_from_slice(b);
            if ends {
                m[b.len()] = 0;
            }
        })
    }))
}

fn raw_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let (i, n) = chars(c, a.first()?)?;
    c.read(i, 0, n, |b| Object::new_bytes(b)).map(Ok)
}

fn raw_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, Object::Bytes(b)] = a else {
        return None;
    };
    let (i, n) = chars(c, this)?;
    if b.len() > n {
        return None;
    }
    done(c.write(i, 0, b))
}

/// The pointer `o`, where it points and to what type.
fn pointer<'a>(
    c: &Ctypes,
    o: &'a Object,
) -> Option<(&'a Rc<PyInstance>, u64, Rc<TypeObject>, Info)> {
    let i = c.object(o)?;
    let cls = class_of(i);
    if c.info(&cls)?.kind & K_POINTER == 0 {
        return None;
    }
    let proto = c.proto(&cls)?;
    let info = c.info(&proto)?;
    Some((i, c.target(i)?, proto, info))
}

fn contents_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let this = a.first()?;
    let (_, at, proto, info) = pointer(c, this)?;
    c.make(&proto, info, At::Address(at), this.clone(), 0)
        .map(Ok)
}

fn set_contents(c: &Ctypes, this: &Object, value: &Object) -> Option<()> {
    let i = c.object(this)?;
    c.proto(&class_of(i))?;
    let to = c.object(value)?;
    let at = c.cdata(to, address)? as usize;
    c.write(i, 0, &at.to_ne_bytes())?;
    c.keep(i, 1, value.clone())?;
    let kept = c.kept(to)?;
    c.keep(i, 0, kept)
}

fn contents_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, value] = a else { return None };
    done(set_contents(c, this, value))
}

fn pointer_init(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    if !kw.is_empty() {
        return None;
    }
    match a {
        [_] | [_, Object::None] => Some(Ok(Object::None)),
        [this, value] => done(set_contents(c, this, value)),
        _ => None,
    }
}

fn pointer_get(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, index] = a else { return None };
    let (_, at, proto, info) = pointer(c, this)?;
    let index = int(index)?;
    let at = at.wrapping_add(index.wrapping_mul(info.size as i64) as u64);
    if info.direct() {
        if at == 0 || info.size > 8 {
            return None;
        }
        // SAFETY: what indexing a pointer means.
        let b = unsafe { std::slice::from_raw_parts(at as usize as *const u8, info.size) };
        return value_of(info.code(), info.size, load(b, info.swapped())).map(Ok);
    }
    c.make(&proto, info, At::Address(at), this.clone(), index)
        .map(Ok)
}

fn pointer_set(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let [this, index, value] = a else { return None };
    let (_, at, _, info) = pointer(c, this)?;
    if !info.direct() || info.size > 8 {
        return None;
    }
    let bits = bits_of(info.code(), info.size, value)?;
    let at = at.wrapping_add(int(index)?.wrapping_mul(info.size as i64) as u64);
    if at == 0 {
        return None;
    }
    // SAFETY: as above.
    let b = unsafe { std::slice::from_raw_parts_mut(at as usize as *mut u8, info.size) };
    store(b, bits, info.swapped());
    Some(Ok(Object::None))
}

fn pointer_bool(c: &Ctypes, a: &[Object], _: Kwargs) -> Fast {
    let i = c.object(a.first()?)?;
    c.read(i, 0, size_of::<usize>(), |b| load(b, false) != 0)
        .map(|set| Ok(Object::Bool(set)))
}

fn from_buffer_copy(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    if !kw.is_empty() {
        return None;
    }
    let (cls, source, offset) = match a {
        [Object::Type(cls), source] => (cls, source, 0),
        [Object::Type(cls), source, Object::Int(n)] => (cls, source, usize::try_from(*n).ok()?),
        _ => return None,
    };
    let info = c.info(cls)?;
    let part = |b: &[u8]| {
        b.get(offset..offset.checked_add(info.size)?)
            .map(<[u8]>::to_vec)
    };
    let data = match source {
        Object::Bytes(b) => part(b),
        Object::ByteArray(b) => part(&b.try_borrow().ok()?),
        _ => None,
    }?;
    c.make(cls, info, At::Own(data), Object::None, 0).map(Ok)
}

fn from_address(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    let [Object::Type(cls), Object::Int(at)] = a else {
        return None;
    };
    if !kw.is_empty() {
        return None;
    }
    let info = c.info(cls)?;
    c.make(cls, info, At::Address(*at as u64), Object::None, 0)
        .map(Ok)
}

fn byref(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    if !kw.is_empty() {
        return None;
    }
    let (obj, offset) = match a {
        [obj] => (obj, 0),
        [obj, Object::Int(n)] => (obj, *n),
        _ => return None,
    };
    c.object(obj)?;
    let o = crate::builtin_types::plain_instance(c.carg.clone());
    let Object::Instance(i) = &o else { return None };
    {
        let mut s = i.slots.try_borrow_mut().ok()?;
        let v = s.values_for_layout_mut(&c.carg_layout)?;
        v[0] = Object::from_static("P");
        v[1] = obj.clone();
        v[2] = Object::None;
        v[3] = Object::None;
        v[4] = Object::Int(offset);
    }
    i.ensure_gc_tracked();
    Some(Ok(o))
}

fn addressof(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    let ([obj], true) = (a, kw.is_empty()) else {
        return None;
    };
    let at = c.cdata(c.object(obj)?, address)?;
    Some(Ok(crate::object::int_from_i128(i128::from(at))))
}

fn sizeof(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    match (a, kw.is_empty()) {
        ([Object::Type(cls)], true) => Some(Ok(Object::Int(c.info(cls)?.size as i64))),
        ([obj], true) => c.cdata(c.object(obj)?, |v| Some(v[SIZE].clone())).map(Ok),
        _ => None,
    }
}

fn alignment(c: &Ctypes, a: &[Object], kw: Kwargs) -> Fast {
    let cls = match (a, kw.is_empty()) {
        ([Object::Type(cls)], true) => cls.clone(),
        ([obj], true) => class_of(c.object(obj)?),
        _ => return None,
    };
    c.with_info(&cls, |v| Some(v[I_ALIGN].clone())).map(Ok)
}

// ----------------------------------------------------------------------
// Calls
// ----------------------------------------------------------------------

/// How a declared argument type takes a value.
struct Param {
    cls: Rc<TypeObject>,
    info: Info,
    /// What a pointer type points to.
    to: Option<Rc<TypeObject>>,
}

/// What a call's result becomes.
enum Outcome {
    Nothing,
    Value(u8, usize),
    /// An instance holding the bits.
    Make(Rc<TypeObject>),
}

/// A function pointer whose calls need no Python: its prototype, read once
/// (its setters forget it).
struct Plan {
    params: Option<(Vec<Param>, ScalarCall)>,
    address: usize,
    out: Outcome,
    ret: char,
    flags: i64,
}

const PYTHONAPI: i64 = 0x4;
const MAX_ARGS: usize = 16;

fn plan(c: &Ctypes, i: &Rc<PyInstance>) -> Option<Plan> {
    let (address, own_ret, own_args) = slots(i, |layout, v| {
        if !leads(&layout[CDATA.len()..], &FUNC) {
            return None;
        }
        // (The first few addresses stand for `ctypes`'s own functions.)
        let at = low64(&v[HANDLE])? as usize;
        let unset = |o: &Object| matches!(o, Object::None | Object::Unbound);
        (at >= 4096 && unset(&v[PARAMFLAGS]) && unset(&v[ERRCHECK]))
            .then(|| (at, v[RESTYPE].clone(), v[ARGTYPES].clone()))
    })?;
    let cls = class_of(i);
    let or_class = |own: Object, name: &str| match own {
        Object::Unbound => cls.lookup(name),
        own => Some(own),
    };
    let flags = int(&cls.lookup("_flags_")?)?;
    let params = match or_class(own_args, "_argtypes_")? {
        Object::None => None,
        Object::Tuple(t) if t.is_empty() => None,
        Object::Tuple(t) if t.len() <= MAX_ARGS => {
            let mut params = Vec::with_capacity(t.len());
            let mut codes = Vec::with_capacity(t.len());
            for p in t.iter() {
                let Object::Type(p) = p else { return None };
                let info = c.info(p)?;
                // (A conversion of the class's own.)
                let own = DictKey(Object::from_static("from_param"));
                if p.mro
                    .try_borrow()
                    .ok()?
                    .iter()
                    .any(|t| !t.flags.is_builtin && t.dict.borrow().contains_key(&own))
                {
                    return None;
                }
                let to = if info.kind & K_POINTER != 0 {
                    Some(c.proto(p)?)
                } else {
                    None
                };
                codes.push(
                    match info.kind & (K_SIMPLE | K_POINTER | K_ARRAY | K_FUNC) {
                        K_SIMPLE
                            if !info.swapped()
                                && !matches!(info.code(), b'O' | b'v' | b'g' | b'X') =>
                        {
                            info.code() as char
                        }
                        K_POINTER | K_ARRAY | K_FUNC => 'P',
                        _ => return None,
                    },
                );
                params.push(Param {
                    cls: p.clone(),
                    info,
                    to,
                });
            }
            Some((params, ScalarCall::new(&codes)?))
        }
        _ => return None,
    };
    let (out, ret) = match or_class(own_ret, "_restype_")? {
        Object::None => (Outcome::Nothing, 'i'),
        Object::Type(t) => {
            let info = c.info(&t)?;
            if t.lookup("_check_retval_").is_some() || info.swapped() {
                return None;
            }
            if info.direct() && matches!(info.code(), b'O' | b'v' | b'g' | b'X' | b'Z') {
                return None;
            }
            if info.direct() {
                (Outcome::Value(info.code(), info.size), info.code() as char)
            } else if info.kind & K_POINTER != 0 {
                (Outcome::Make(t), 'P')
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(Plan {
        params,
        address,
        out,
        ret,
        flags,
    })
}

/// The bits `value` is passed as, for a parameter declared as `p`.
fn convert(c: &Ctypes, p: &Param, value: &Object) -> Option<u64> {
    if p.info.kind & K_SIMPLE != 0 {
        let code = p.info.code();
        if let Object::Instance(i) = value {
            if class_of(i).is_subclass_of(&p.cls) {
                return c.read(i, 0, p.info.size, |b| load(b, false));
            }
            if code == b'P' || code == b'z' {
                return match argument(c, value)? {
                    ('P', at) if code == b'P' => Some(at),
                    _ => None,
                };
            }
            return None;
        }
        return match (code, value) {
            // (A `char *` takes no address: only what is one.)
            (b'z' | b'P', Object::Bytes(b)) => Some(SharedSlice::as_c_bytes(b) as u64),
            (b'z' | b'Z', Object::None) => Some(0),
            (b'z' | b'Z', _) => None,
            _ => bits_of(code, p.info.size, value),
        };
    }
    let i = match value {
        Object::None if p.info.kind & K_POINTER != 0 => return Some(0),
        Object::Instance(i) => i,
        _ => return None,
    };
    let cls = class_of(i);
    if cls.is_subclass_of(&p.cls) {
        return if p.info.kind & K_ARRAY != 0 {
            c.cdata(i, address)
        } else {
            c.read(i, 0, size_of::<usize>(), |b| load(b, false))
        };
    }
    let to = p.to.as_ref()?;
    if cls.is_subclass_of(to) {
        return c.cdata(i, address);
    }
    if Rc::ptr_eq(&cls, &c.carg) {
        let (obj, at) = reference(c, i)?;
        return Rc::ptr_eq(&class_of(&obj), to).then_some(at);
    }
    let info = c.info(&cls)?;
    if info.kind & (K_ARRAY | K_POINTER) != 0 && Rc::ptr_eq(&c.proto(&cls)?, to) {
        return if info.kind & K_ARRAY != 0 {
            c.cdata(i, address)
        } else {
            c.read(i, 0, size_of::<usize>(), |b| load(b, false))
        };
    }
    None
}

/// The object a `byref()` refers to, and the address it passes.
fn reference(c: &Ctypes, i: &PyInstance) -> Option<(Rc<PyInstance>, u64)> {
    slots_over(i, &c.carg_layout, |v| {
        let Object::Instance(obj) = &v[1] else {
            return None;
        };
        if !matches!(&v[0], Object::Str(s) if &**s == "P") {
            return None;
        }
        let at = c.cdata(obj, address)?;
        Some((obj.clone(), at.wrapping_add(int(&v[4])? as u64)))
    })
}

/// How a value is passed where no type is declared for it.
fn argument(c: &Ctypes, value: &Object) -> Option<(char, u64)> {
    Some(match value {
        Object::Int(v) => ('q', *v as u64),
        Object::Bool(b) => ('i', u64::from(*b)),
        Object::None => ('P', 0),
        Object::Bytes(b) => ('P', SharedSlice::as_c_bytes(b) as u64),
        Object::Instance(i) => {
            let cls = class_of(i);
            if Rc::ptr_eq(&cls, &c.carg) {
                return reference(c, i).map(|(_, at)| ('P', at));
            }
            let info = c.info(&cls)?;
            let held = || c.read(i, 0, info.size.min(8), |b| load(b, info.swapped()));
            match info.kind & (K_SIMPLE | K_POINTER | K_ARRAY | K_FUNC) {
                K_ARRAY => ('P', c.cdata(i, address)?),
                K_POINTER | K_FUNC => ('P', held()?),
                K_SIMPLE => match info.code() {
                    b'P' | b'z' | b'Z' => ('P', held()?),
                    b'O' | b'v' | b'g' | b'X' => return None,
                    code => (code as char, held()?),
                },
                _ => return None,
            }
        }
        _ => return None,
    })
}

impl Plan {
    /// Call the function, or `None` for arguments the Python code converts
    /// (nothing has been called then).
    fn call(&self, c: &Ctypes, args: &[Object]) -> Fast {
        if args.len() > MAX_ARGS || crate::trace::any_audit_active() {
            return None;
        }
        let mut bits = [0u64; MAX_ARGS];
        let ad_hoc;
        let call = if let Some((params, call)) = &self.params {
            if args.len() != params.len() {
                return None;
            }
            for ((p, value), bits) in params.iter().zip(args).zip(&mut bits) {
                *bits = convert(c, p, value)?;
            }
            call
        } else {
            let mut codes = ['q'; MAX_ARGS];
            for (value, (code, bits)) in args.iter().zip(codes.iter_mut().zip(&mut bits)) {
                (*code, *bits) = argument(c, value)?;
            }
            ad_hoc = ScalarCall::new(&codes[..args.len()])?;
            &ad_hoc
        };
        let got = call.run(self.address, &bits[..args.len()], self.ret, self.flags);
        if self.flags & PYTHONAPI != 0 {
            if let Some(e) = crate::foreign::take_pending_error() {
                return Some(Err(e));
            }
        }
        Some(Ok(match &self.out {
            Outcome::Nothing => Object::None,
            Outcome::Value(code, size) => {
                let bits = if *size < 8 {
                    got & (u64::MAX >> (64 - size * 8))
                } else {
                    got
                };
                // (A `wchar_t` that is no character, the one value refused.)
                value_of(*code, *size, bits).unwrap_or_else(|| Object::from_static("\u{fffd}"))
            }
            Outcome::Make(cls) => {
                let held = (got as usize).to_ne_bytes();
                let made = c
                    .info(cls)
                    .and_then(|i| c.make(cls, i, At::Own(held.to_vec()), Object::None, 0));
                match made {
                    Some(o) => o,
                    // (The type's first instance.)
                    None => match c.slow(SLOW_NEW, &[Object::Type(cls.clone())], &[]) {
                        Ok(o) => {
                            if let Object::Instance(i) = &o {
                                let _ = c.write(i, 0, &held);
                            }
                            o
                        }
                        Err(e) => return Some(Err(e)),
                    },
                }
            }
        }))
    }
}

/// The address `value` stands for where C takes a `void *`.
fn place(c: &Ctypes, value: &Object) -> Option<u64> {
    match argument(c, value)? {
        ('P' | 'q', at) => Some(at),
        _ => None,
    }
}

/// `ctypes.string_at(ptr, size)`, the C half.
fn string_at(c: &Ctypes, args: &[Object]) -> Fast {
    let [from, Object::Int(size)] = args else {
        return None;
    };
    let at = place(c, from)? as usize;
    if at == 0 || !(-1..1 << 31).contains(size) {
        return None;
    }
    // SAFETY: what the call means.
    Some(Ok(Object::new_bytes(unsafe {
        if *size < 0 {
            std::ffi::CStr::from_ptr(at as *const _).to_bytes()
        } else {
            std::slice::from_raw_parts(at as *const u8, *size as usize)
        }
    })))
}

/// `ctypes.cast(obj, typ)`, the C half: `(obj, obj, typ)`.
fn cast(c: &Ctypes, args: &[Object]) -> Fast {
    let [_, obj, Object::Type(typ)] = args else {
        return None;
    };
    let info = c.info(typ)?;
    if info.kind & K_POINTER == 0
        && !(info.kind & K_SIMPLE != 0 && matches!(info.code(), b'P' | b'z' | b'Z'))
    {
        return None;
    }
    let from = match obj {
        Object::Int(_) | Object::None => None,
        // (A `byref()`'s is an object of its own.)
        Object::Instance(_) => Some(c.object(obj)?),
        _ => return None,
    };
    let held = (place(c, obj)? as usize).to_ne_bytes().to_vec();
    let made = c.make(typ, info, At::Own(held), Object::None, 0)?;
    if let (Some(from), Object::Instance(to)) = (from, &made) {
        let root = c.container(from)?;
        let (kept, shadow) = c.cdata(&root, |v| Some((v[OBJS].clone(), v[SHADOW].clone())))?;
        if let Object::Dict(d) = &kept {
            let id = Object::Int(crate::builtins::object_identity(obj));
            let old = d.try_borrow_mut().ok()?.insert(DictKey(id), obj.clone());
            drop(old);
        }
        c.set_slots(to, [(OBJS, kept), (SHADOW, shadow)])?;
    }
    Some(Ok(made))
}

/// `CFuncPtr.__call__`.
fn func_call(c: &Rc<Ctypes>, a: &[Object], kw: Kwargs) -> Fast {
    let (Object::Instance(i), args) = a.split_first()? else {
        return None;
    };
    if !kw.is_empty() {
        return None;
    }
    let planned = slots(i, |layout, v| {
        (layout.len() > PLAN && named(&layout[PLAN], &c.plan)).then(|| v[PLAN].clone())
    })?;
    let planned = match planned {
        Object::Builtin(b) => b,
        Object::Int(own) => {
            return if crate::trace::any_audit_active() {
                None
            } else if own == c.string_at {
                string_at(c, args)
            } else {
                cast(c, args)
            };
        }
        // (Tried, and left to the Python code.)
        Object::Bool(_) => return None,
        _ => {
            let own = slots(i, |_, v| {
                int(&v[HANDLE]).filter(|&h| h == c.string_at || h == c.cast)
            });
            if let Some(own) = own {
                let cls = class_of(i);
                let layout = cls.own_slot_layout()?;
                i.slots
                    .try_borrow_mut()
                    .ok()?
                    .values_for_layout_mut(layout)?[PLAN] = Object::Int(own);
                return func_call(c, a, kw);
            }
            let made = plan(c, i).map(|p| {
                let c = c.clone();
                Rc::new(BuiltinFn {
                    name: "ctypes call",
                    binds_instance: false,
                    // (`Unbound` for arguments the plan doesn't take.)
                    call: Box::new(move |args| p.call(&c, args).unwrap_or(Ok(Object::Unbound))),
                    call_kw: None,
                })
            });
            let note = made
                .as_ref()
                .map_or(Object::Bool(false), |b| Object::Builtin(b.clone()));
            let cls = class_of(i);
            let layout = cls.own_slot_layout()?;
            i.slots
                .try_borrow_mut()
                .ok()?
                .values_for_layout_mut(layout)?[PLAN] = note;
            made?
        }
    };
    match (planned.call)(args) {
        Ok(Object::Unbound) => None,
        r => Some(r),
    }
}

// ----------------------------------------------------------------------
// Callbacks
// ----------------------------------------------------------------------

/// `_callback(thunk, argtypes, restype)`: the function a closure calls with
/// the values C passed. It has the thunk, which owns the Python function,
/// by a weak reference only, as nothing sees what a closure refers to.
fn callback(c: &Rc<Ctypes>, a: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Instance(thunk), Object::Tuple(params), ret] = a else {
        return Err(crate::error::type_error(
            "a thunk, a tuple, and a type expected",
        ));
    };
    let owner = Rc::downgrade(thunk);
    let (c, ret) = (c.clone(), ret.clone());
    let params: Vec<(Object, Option<Info>)> = params
        .iter()
        .map(|p| match p {
            Object::Type(t) => (p.clone(), c.info(t)),
            _ => (p.clone(), None),
        })
        .collect();
    let returns = match &ret {
        Object::Type(t) => c.info(t).filter(|i| i.direct() && i.size <= 8),
        _ => None,
    };
    let call = move |raw: &[Object]| {
        let callable = owner.upgrade().and_then(|t| t.slot_get("_callable"));
        let failed = |e: RuntimeError, converting: bool| {
            let RuntimeError::PyException(exc) = &e else {
                return Err(e);
            };
            let f = callable.clone().unwrap_or(Object::None);
            c.slow(
                CLOSURE_FAILED,
                &[exc.instance.clone(), f, Object::Bool(converting)],
                &[],
            )
        };
        let Some(f) = &callable else {
            return failed(
                crate::error::runtime_error("ctypes callback function object is dead"),
                false,
            );
        };
        let mut args = Vec::with_capacity(raw.len());
        for (k, v) in raw.iter().enumerate() {
            args.push(match params.get(k) {
                Some((t, info)) => match c.closure_arg(t, *info, v) {
                    Some(o) => o,
                    None => match c.slow(CLOSURE_ARG, &[t.clone(), v.clone()], &[]) {
                        Ok(o) => o,
                        Err(e) => return failed(e, false),
                    },
                },
                None => v.clone(),
            });
        }
        let got = match crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: published by the frame that called this native.
            Some(vm) => unsafe { &mut *vm }.call_object(f.clone(), &args, &[]),
            None => Err(crate::error::runtime_error("no running interpreter")),
        };
        let got = match got {
            Ok(got) => got,
            Err(e) => return failed(e, false),
        };
        if matches!(ret, Object::None) {
            return Ok(Object::None);
        }
        if let Some(info) = returns {
            if let Some(bits) = bits_of(info.code(), info.size, &got) {
                return Ok(match info.code() {
                    b'c' | b'u' | b'P' | b'z' | b'Z' => crate::object::int_from_i128(bits.into()),
                    // (Always a value: only a `u` may be none.)
                    code => value_of(code, info.size, bits).unwrap_or(Object::Int(0)),
                });
            }
        }
        c.slow(CLOSURE_RESULT, &[ret.clone(), got], &[])
            .or_else(|e| failed(e, true))
    };
    Ok(Object::Builtin(Rc::new(BuiltinFn {
        name: "ctypes callback",
        binds_instance: false,
        call: Box::new(call),
        call_kw: None,
    })))
}

impl Ctypes {
    /// What a callback gets for the value `raw` of a parameter of type `t`.
    fn closure_arg(&self, t: &Object, info: Option<Info>, raw: &Object) -> Option<Object> {
        let info = info?;
        if info.direct() {
            return match (info.code(), raw) {
                (b'c', Object::Int(v)) => Some(Object::new_bytes([*v as u8])),
                (b'u', _) => None,
                (b'?', Object::Int(v)) => Some(Object::Bool(*v != 0)),
                _ => Some(raw.clone()),
            };
        }
        if info.kind & K_POINTER != 0 {
            let Object::Type(cls) = t else { return None };
            let held = (low64(raw)? as usize).to_ne_bytes().to_vec();
            // (Its type may have become final since.)
            return self.make(cls, self.info(cls)?, At::Own(held), Object::None, 0);
        }
        None
    }
}

// ----------------------------------------------------------------------
// Setting up
// ----------------------------------------------------------------------

type Native = fn(&Ctypes, &[Object], Kwargs) -> Fast;

/// The functions replaced: the name `_ctypes.py` gives each, its own, and
/// whether it is a method.
const NATIVES: &[(&str, &str, bool, Native)] = &[
    ("Array.__setitem__", "__setitem__", true, array_set),
    ("_CData.__new__", "__new__", false, data_new),
    ("_CDataMeta.__mul__", "__mul__", true, array_type),
    ("Array.__getitem__", "__getitem__", true, array_get),
    ("_CDataMeta.__rmul__", "__rmul__", true, array_type),
    (
        "_CDataMeta.__pointer_type__.get",
        "__pointer_type__",
        true,
        pointer_type,
    ),
    ("_Pointer.__new__", "__new__", false, pointer_new),
    ("CField.__get__", "__get__", true, field_get),
    ("CField.__set__", "__set__", true, field_set),
    ("_SimpleCData.__init__", "__init__", true, simple_init),
    ("_SimpleCData.value.get", "value", true, value_get),
    ("_SimpleCData.value.set", "value", true, value_set),
    ("Structure.__init__", "__init__", true, struct_init),
    ("Union.__init__", "__init__", true, struct_init),
    ("Array.__init__", "__init__", true, array_init),
    ("Array.__len__", "__len__", true, array_len),
    ("Array.value.get", "value", true, text_get),
    ("Array.value.set", "value", true, text_set),
    ("Array.raw.get", "raw", true, raw_get),
    ("Array.raw.set", "raw", true, raw_set),
    ("_Pointer.__init__", "__init__", true, pointer_init),
    ("_Pointer.contents.get", "contents", true, contents_get),
    ("_Pointer.contents.set", "contents", true, contents_set),
    ("_Pointer.__getitem__", "__getitem__", true, pointer_get),
    ("_Pointer.__setitem__", "__setitem__", true, pointer_set),
    ("_Pointer.__bool__", "__bool__", true, pointer_bool),
    (
        "_CDataMeta.from_buffer_copy",
        "from_buffer_copy",
        true,
        from_buffer_copy,
    ),
    (
        "_CDataMeta.from_address",
        "from_address",
        true,
        from_address,
    ),
    ("byref", "byref", false, byref),
    ("addressof", "addressof", false, addressof),
    ("sizeof", "sizeof", false, sizeof),
    ("alignment", "alignment", false, alignment),
];
const SLOW_ARRAY_SET: usize = 0;
const SLOW_NEW: usize = 1;
const SLOW_ARRAY_TYPE: usize = 2;
const ARRAY_GET: usize = 3;
/// After the functions replaced: `CFuncPtr.__call__`, then helpers.
const SLOW_CALL: usize = NATIVES.len();
const CLOSURE_ARG: usize = SLOW_CALL + 1;
const CLOSURE_RESULT: usize = SLOW_CALL + 2;
const CLOSURE_FAILED: usize = SLOW_CALL + 3;

/// `accelerate(names) -> dict`: the natives for the functions in the dict
/// `names`, which also holds the module's classes, by the same names.
pub(super) fn b_accelerate(args: &[Object]) -> Result<Object, RuntimeError> {
    let names = super::arg(args, 0)?;
    let out = crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(DictData::default()))));
    if let (Object::Dict(names), Object::Dict(out)) = (names, &out) {
        let names = names.borrow();
        let _ = natives(&names, &mut out.borrow_mut());
    }
    Ok(out)
}

fn natives(names: &DictData, out: &mut DictData) -> Option<()> {
    let get = |name: &str| names.get(&DictKey(Object::from_str(name))).cloned();
    let class = |name: &str| match get(name) {
        Some(Object::Type(t)) => Some(t),
        _ => None,
    };
    let layout = |cls: &TypeObject, names: &[&str]| {
        let layout = cls.own_slot_layout()?;
        leads(layout, names).then(|| layout.clone())
    };
    let cdata = class("_CData")?;
    layout(&cdata, &CDATA)?;
    let carg = class("_CArgObject")?;
    let c = Rc::new(Ctypes {
        info_layout: layout(&*class("_StgInfo")?, &STGINFO)?,
        field_layout: layout(&*class("CField")?, &CFIELD)?,
        carg_layout: layout(&carg, &CARG)?,
        carg,
        first: interned(CDATA[BUF]),
        last: interned(CDATA[SHADOW]),
        plan: interned(FUNC[PLAN - CDATA.len()]),
        k_info: DictKey(Object::Str(interned("_stginfo_"))),
        string_at: int(&get("_string_at_addr")?)?,
        cast: int(&get("_cast_addr")?)?,
        slow: NATIVES
            .iter()
            .map(|(name, ..)| get(name))
            .chain([
                get("CFuncPtr.__call__"),
                get("_from_closure_arg"),
                get("_to_closure_result"),
                get("_callback_failed"),
            ])
            .collect::<Option<_>>()?,
        infos: std::array::from_fn(|_| (AtomicU64::new(0), AtomicUsize::new(0))),
        ours: std::sync::OnceLock::new(),
        // (`Union.__init__` is `Structure.__init__`'s function too.)
        inits: ["_SimpleCData", "Array", "_Pointer", "Structure"].map(|owner| {
            let is = |key: &str| key.strip_suffix(".__init__") == Some(owner);
            NATIVES
                .iter()
                .position(|(key, ..)| is(key))
                .expect("a native of this name")
        }),
        not_whole: AtomicU64::new(0),
        arrays: RefCell::new(std::collections::HashMap::new()),
        buffer: get("_CData.__buffer__")?,
    });
    let _ = cdata
        .native_ext
        .set(crate::rc_unsize!(c.clone() => dyn std::any::Any + Send + Sync));
    LOADED.store(true, Relaxed);
    let mut ours = Vec::with_capacity(NATIVES.len());
    // Iterated by index: they have no `__iter__`, as in CPython.
    class("Array")?.c_sq_item.set(true);
    class("_Pointer")?.c_sq_item.set(true);
    let mut put =
        |which: usize,
         key: &str,
         name: &'static str,
         method: bool,
         f: Box<dyn Fn(&Rc<Ctypes>, &[Object], Kwargs) -> Fast + Send + Sync>| {
            let f = Rc::new(f);
            let (c1, c2, f2) = (c.clone(), c.clone(), f.clone());
            let native = Rc::new(BuiltinFn {
                name,
                binds_instance: method,
                call: Box::new(move |a| f(&c1, a, &[]).unwrap_or_else(|| c1.slow(which, a, &[]))),
                call_kw: Some(Box::new(move |a, kw| {
                    f2(&c2, a, kw).unwrap_or_else(|| c2.slow(which, a, kw))
                })),
            });
            ours.push(Rc::as_ptr(&native) as usize);
            let native = Object::Builtin(native);
            if let Some((cls, _)) = key.split_once('.') {
                use crate::descr_registry::{register, DescrKind};
                let kind = if !method {
                    DescrKind::StaticBuiltin
                } else if name.starts_with("__") {
                    DescrKind::Wrapper
                } else {
                    DescrKind::Method
                };
                if let Some(cls) = class(cls) {
                    register(&native, kind, cls, name, None);
                }
            } else {
                crate::descr_registry::register_module(&native, "_ctypes");
            }
            out.insert(DictKey(Object::from_str(key)), native);
        };
    for (which, &(key, name, method, f)) in NATIVES.iter().enumerate() {
        put(
            which,
            key,
            name,
            method,
            Box::new(move |c, a, kw| f(c, a, kw)),
        );
    }
    put(
        SLOW_CALL,
        "CFuncPtr.__call__",
        "__call__",
        true,
        Box::new(func_call),
    );
    let (c1, c2) = (c.clone(), c.clone());
    let whole = Rc::new(BuiltinFn {
        name: "__call__",
        binds_instance: true,
        call: Box::new(move |a| construct(&c1, a, &[])),
        call_kw: Some(Box::new(move |a, kw| construct(&c2, a, kw))),
    });
    let _ = c.ours.set((ours, whole));
    let made = c.clone();
    out.insert(
        DictKey(Object::from_static("_callback")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "_callback",
            binds_instance: false,
            call: Box::new(move |a| callback(&made, a)),
            call_kw: None,
        })),
    );
    Some(())
}
