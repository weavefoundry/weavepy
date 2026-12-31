//! Speculative encoding at every protocol for exact built-in data and for
//! instances of plain classes that use the default object reduction.
//! (Protocols below 4 write no frames, number their memo slots with a PUT,
//! name a class with `GLOBAL`, and give every string a four-byte length;
//! below 3 `bytes` is a call of `_codecs.encode`; below 2 an instance is a
//! call of `copyreg._reconstructor`, a long integer is text and a tuple
//! stands between MARK and TUPLE; protocol 0 is text throughout.)
//!
//! This module never invokes Python callbacks. Unsupported graphs discard the
//! private byte buffer and return to the existing pickler. The caller must first
//! verify the pickler's methods, dispatch table, and configuration.
//!
//! An instance is encoded only when type metadata alone proves that
//! `object.__reduce_ex__` would produce `copyreg.__newobj__(cls)` plus the
//! default state, and that `save_global` would find the class. The one side
//! effect of that reduction, the `__slotnames__` cache, is applied only after
//! the whole graph has been encoded.

pub(super) mod general;

use num_traits::ToPrimitive;

use super::classes;
use crate::builtins::object_identity;
use crate::fasthash::FxHashMap;
use crate::object::{DictData, DictKey, Object, StrKey};
use crate::sync::{Rc, RefCell};
use crate::types::{PyInstance, TypeObject};

const FRAME_TARGET: usize = 65_536;
/// [`Framer::frame_start`] at a protocol without frames: none ever opens.
const UNFRAMED: usize = usize::MAX;
const MAX_DEPTH: usize = 128;

#[inline(always)]
fn extend(output: &mut Vec<u8>, data: &[u8]) -> Option<()> {
    // (The fallible reservation only when the buffer is short.)
    if output.capacity() - output.len() < data.len() {
        output.try_reserve(data.len()).ok()?;
    }
    output.extend_from_slice(data);
    Some(())
}

#[derive(Default)]
struct Framer {
    output: Vec<u8>,
    frame_start: Option<usize>,
    /// Below protocol 4: no frames ([`UNFRAMED`]), and no one-byte or
    /// eight-byte string lengths.
    legacy: bool,
}

/// The memo identity of the string `"latin1"` that names the codec of a
/// `bytes` object below protocol 3 (one object in the pickler, so written
/// once), and of the one-character string for byte 0 (CPython keeps one
/// string per Latin-1 character; byte `b`'s is `LATIN1_CHAR - b`). No
/// object's address is negative.
const LATIN1_NAME: i64 = -1;
const LATIN1_CHAR: i64 = -2;

impl Framer {
    #[inline(always)]
    fn write(&mut self, data: &[u8]) -> Option<()> {
        if self.frame_start.is_none() {
            self.open()?;
        }
        extend(&mut self.output, data)
    }

    #[cold]
    fn open(&mut self) -> Option<()> {
        let start = self.output.len();
        extend(&mut self.output, &[0x95, 0, 0, 0, 0, 0, 0, 0, 0])?;
        self.frame_start = Some(start);
        Some(())
    }

    #[inline]
    fn commit(&mut self, force: bool) {
        let Some(start) = self.frame_start else {
            return;
        };
        if start == UNFRAMED {
            return;
        }
        if force || self.output.len() - (start + 9) >= FRAME_TARGET {
            self.end_frame(start);
        }
    }

    #[cold]
    fn end_frame(&mut self, start: usize) {
        let body = start + 9;
        let len = self.output.len() - body;
        if len >= 4 {
            self.output[start + 1..body].copy_from_slice(&(len as u64).to_le_bytes());
        } else {
            // Tiny terminal frames are emitted without a FRAME instruction.
            // At most three bytes move; ordinary frames stay in place.
            self.output.copy_within(body.., start);
            self.output.truncate(start + len);
        }
        self.frame_start = None;
    }

    /// Protocol 5's `BYTEARRAY8` (always the eight-byte length, as
    /// CPython's pickler writes it), a large one outside the frame.
    fn bytearray8(&mut self, value: &[u8]) -> Option<()> {
        let mut header = [0u8; 9];
        header[0] = 0x96;
        header[1..].copy_from_slice(&(value.len() as u64).to_le_bytes());
        if value.len() >= FRAME_TARGET {
            self.commit(true);
            extend(&mut self.output, &header)?;
            extend(&mut self.output, value)
        } else {
            self.write(&header)?;
            self.write(value)
        }
    }

    /// Protocol 0's UNICODE: the text in `raw-unicode-escape`, with the
    /// characters that form would lose or that end the line escaped too,
    /// as the C pickler writes it.
    #[cold]
    #[inline(never)]
    fn raw_unicode(&mut self, text: &str) -> Option<()> {
        use std::io::Write as _;
        let mut out = Vec::new();
        out.try_reserve(text.len() + 2).ok()?;
        out.push(b'V');
        for ch in text.chars() {
            let code = u32::from(ch);
            if code >= 0x1_0000 {
                write!(out, "\\U{code:08x}").ok()?;
            } else if code >= 256 || matches!(ch, '\\' | '\0' | '\n' | '\r' | '\x1a') {
                write!(out, "\\u{code:04x}").ok()?;
            } else {
                out.push(code as u8);
            }
        }
        out.push(b'\n');
        self.write(&out)
    }

    fn data(&mut self, value: &[u8], unicode: bool) -> Option<()> {
        let len = value.len();
        // (Protocols 2 and 3 have no SHORT_BINUNICODE.)
        if len <= 255 && !(unicode && self.legacy) {
            self.write(&[if unicode { 0x8c } else { b'C' }, len as u8])?;
            return self.write(value);
        }
        let mut header = [0u8; 9];
        let header_len = if let Ok(len) = u32::try_from(len) {
            header[0] = if unicode { b'X' } else { b'B' };
            header[1..5].copy_from_slice(&len.to_le_bytes());
            5
        } else if self.legacy {
            return None;
        } else {
            header[0] = if unicode { 0x8d } else { 0x8e };
            header[1..].copy_from_slice(&(len as u64).to_le_bytes());
            9
        };
        if len >= FRAME_TARGET {
            self.commit(true);
            extend(&mut self.output, &header[..header_len])?;
            extend(&mut self.output, value)
        } else {
            self.write(&header[..header_len])?;
            self.write(value)
        }
    }
}

/// The interpreter state that `save_global` and the reduction consult. It is
/// produced on demand so that built-in data never pays for it.
#[derive(Clone)]
pub(super) struct InstanceContext {
    pub(super) modules: Rc<RefCell<DictData>>,
    pub(super) dispatch_table: Rc<RefCell<DictData>>,
    /// `_compat_pickle`'s `REVERSE_NAME_MAPPING` and
    /// `REVERSE_IMPORT_MAPPING`, by which protocol 2 renames a class for
    /// Python 2 under `fix_imports`.
    pub(super) reverse: Option<[Rc<RefCell<DictData>>; 2]>,
    /// `copyreg._reconstructor`, by which protocols 0 and 1 rebuild an
    /// instance, when the pickler would find it under that name.
    pub(super) reconstructor: Option<Object>,
    /// `codecs.encode`, by which protocols below 3 rebuild `bytes`, when
    /// the pickler would find it as `_codecs.encode`.
    pub(super) encode: Option<Object>,
}

struct ClassPlan {
    module: Object,
    qualname: Object,
    slot_names: Vec<Object>,
    has_dict: bool,
    /// Below protocol 4, the class's `GLOBAL` instruction.
    global: Vec<u8>,
}

/// `GLOBAL module\nname\n` for an object a protocol below 4 names that
/// way, as `fix_imports` renames it for Python 2 below protocol 3; `None`
/// where the pickler writes something else or fails: a nested class (a
/// `getattr` reduction), or a name protocol 2 can't spell (not ASCII).
fn legacy_global(
    context: &InstanceContext,
    protocol: u8,
    fix_imports: bool,
    module: &str,
    name: &str,
) -> Option<Vec<u8>> {
    fn pair(value: &Object) -> Option<(&str, &str)> {
        let Object::Tuple(pair) = value else {
            return None;
        };
        let mut pair = pair.iter();
        match (pair.next(), pair.next(), pair.next()) {
            (Some(Object::Str(m)), Some(Object::Str(n)), None) => Some((m.as_ref(), n.as_ref())),
            _ => None,
        }
    }
    if name.contains('.') {
        return None;
    }
    let mut out = Vec::new();
    let mut spell = |module: &str, name: &str| {
        if module.contains('\n')
            || name.contains('\n')
            || (protocol < 3 && !(module.is_ascii() && name.is_ascii()))
        {
            return None;
        }
        out.try_reserve_exact(module.len() + name.len() + 3).ok()?;
        out.push(b'c');
        out.extend_from_slice(module.as_bytes());
        out.push(b'\n');
        out.extend_from_slice(name.as_bytes());
        out.push(b'\n');
        Some(())
    };
    if protocol < 3 && fix_imports {
        let [names, imports] = context.reverse.as_ref()?;
        let names = names.borrow();
        let mut renamed = None;
        for (key, value) in names.iter() {
            if pair(&key.0)? == (module, name) {
                renamed = Some(pair(value)?);
                break;
            }
        }
        match renamed {
            Some((module, name)) => spell(module, name)?,
            None => match classes::pure_get(&imports.borrow(), module)? {
                Some(Object::Str(mapped)) => spell(mapped.as_ref(), name)?,
                Some(_) => return None,
                None => spell(module, name)?,
            },
        }
    } else {
        spell(module, name)?;
    }
    Some(out)
}

struct Encoder<'a> {
    writer: Framer,
    // The protocol written (0 to 5).
    protocol: u8,
    // Protocol 2's `fix_imports`.
    fix_imports: bool,
    // Memo positions by object identity.
    memo: MemoTable,
    // Pins prevent another thread's container mutation from releasing an
    // already memoized value and reusing its address during this operation.
    // While only one thread runs, nothing else can mutate the graph,
    // so the values stay alive and unpinned.
    pins: Option<Vec<Object>>,
    // Memo positions less entries of `memo`: those taken by the default
    // state's temporary tuple and dictionary, to which no later object can
    // refer, less the second names of [`Kept::over`].
    anonymous: i64,
    // The memoized values in memo order, for a pickler object that keeps
    // its memo between dumps (`None` for an anonymous position).
    export: Option<Vec<Object>>,
    // A pickler's own `dispatch_table`, consulted in place of
    // `copyreg.dispatch_table`.
    table: Option<Rc<RefCell<DictData>>>,
    // Ancestors only, bounded by MAX_DEPTH; ordinary graphs keep this short.
    active: Vec<i64>,
    python_headroom: usize,
    context: &'a dyn Fn() -> Option<InstanceContext>,
    resolved: Option<InstanceContext>,
    classes: FxHashMap<usize, Rc<ClassPlan>>,
    slot_name_caches: Vec<(Rc<TypeObject>, Vec<Object>)>,
    // An empty vector for the next instance's slot state.
    spare_slots: Vec<(Object, Object)>,
}

/// The memo: memo positions by object identity (an address, never 0), in an
/// open-addressing table with linear probing. Each entry records the
/// generation of the call that wrote it, so the next call clears the table
/// by starting a new generation.
#[derive(Default)]
struct MemoTable {
    entries: Vec<MemoEntry>,
    len: usize,
    generation: u32,
}

#[derive(Clone, Copy, Default)]
struct MemoEntry {
    id: i64,
    index: u32,
    generation: u32,
}

impl MemoTable {
    const MIN_CAPACITY: usize = 64;

    /// The first slot to probe for `id`, in a table of `capacity` slots (a
    /// power of two): a multiplicative hash spreads aligned addresses.
    #[inline]
    fn home(id: i64, capacity: usize) -> usize {
        let hash = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (hash >> (64 - capacity.trailing_zeros())) as usize
    }

    #[inline]
    fn get(&self, id: i64) -> Option<u32> {
        if self.entries.is_empty() {
            return None;
        }
        let mask = self.entries.len() - 1;
        let mut slot = Self::home(id, self.entries.len());
        loop {
            let entry = &self.entries[slot];
            if entry.generation != self.generation {
                return None;
            }
            if entry.id == id {
                return Some(entry.index);
            }
            slot = (slot + 1) & mask;
        }
    }

    /// `id`'s memo position, or else the slot at which to insert it. Makes
    /// room for one more entry first; `None` only when that fails.
    #[inline]
    fn find(&mut self, id: i64) -> Option<Result<u32, usize>> {
        if (self.len + 1) * 2 > self.entries.len() {
            self.grow()?;
        }
        let mask = self.entries.len() - 1;
        let mut slot = Self::home(id, self.entries.len());
        loop {
            let entry = &self.entries[slot];
            if entry.generation != self.generation {
                return Some(Err(slot));
            }
            if entry.id == id {
                return Some(Ok(entry.index));
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Insert at a slot that [`Self::find`] returned.
    #[inline]
    fn insert(&mut self, slot: usize, id: i64, index: u32) {
        self.entries[slot] = MemoEntry {
            id,
            index,
            generation: self.generation,
        };
        self.len += 1;
    }

    #[cold]
    fn grow(&mut self) -> Option<()> {
        if self.generation == 0 {
            // A fresh table: generation 0 marks every slot empty.
            self.generation = 1;
        }
        let capacity = (self.entries.len() * 2).max(Self::MIN_CAPACITY);
        let mut entries = Vec::new();
        entries.try_reserve_exact(capacity).ok()?;
        entries.resize(capacity, MemoEntry::default());
        let old = std::mem::replace(&mut self.entries, entries);
        let mask = capacity - 1;
        for entry in old.into_iter().filter(|e| e.generation == self.generation) {
            let mut slot = Self::home(entry.id, capacity);
            while self.entries[slot].generation == self.generation {
                slot = (slot + 1) & mask;
            }
            self.entries[slot] = entry;
        }
        Some(())
    }

    /// Empty the table, keeping its storage.
    fn clear(&mut self) {
        self.len = 0;
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            // The generations wrapped: every stale entry must go.
            self.entries.fill(MemoEntry::default());
            self.generation = 1;
        }
    }
}

/// What a pickler object keeps of its memo from one dump to the next: the
/// table over the objects its dumps memoized, which `objs`, the pickler's
/// own list of them, keeps alive.
#[derive(Default)]
pub(super) struct Kept {
    memo: MemoTable,
    anonymous: i64,
}

impl Kept {
    /// Whether the table is of `objs`, as it stands after a dump that
    /// went through.
    pub(super) fn is_of(&self, objs: &[Object]) -> bool {
        self.memo.len as i64 + self.anonymous == objs.len() as i64
    }

    /// The table over `objs`, made afresh.
    #[cold]
    pub(super) fn over(objs: &[Object]) -> Option<Self> {
        let mut memo = MemoTable::default();
        for (index, value) in objs.iter().enumerate() {
            if matches!(value, Object::None) {
                continue;
            }
            // (A string that the pickler might have made is met again by
            // either name.)
            for id in [Some(identity(value)), made_identity(value)] {
                let Some(id) = id else { continue };
                if let Err(slot) = memo.find(id)? {
                    memo.insert(slot, id, u32::try_from(index).ok()?);
                }
            }
        }
        let anonymous = i64::try_from(objs.len()).ok()? - i64::try_from(memo.len).ok()?;
        Some(Self { memo, anonymous })
    }
}

/// The string that a memo position of a kept memo stands for when the
/// pickler made it for a `bytes` object: the interned one.
fn made_string(id: i64) -> Object {
    let text = match LATIN1_CHAR - id {
        byte @ 0..=255 => char::from(byte as u8).to_string(),
        _ => "latin1".to_owned(),
    };
    Object::Str(crate::stdlib::sys::intern_shared(&text.as_str().into()))
}

/// The identity under which [`made_string`]'s string was memoized, if
/// `value` is one.
fn made_identity(value: &Object) -> Option<i64> {
    let Object::Str(text) = value else {
        return None;
    };
    let id = if text.as_ref() == "latin1" {
        LATIN1_NAME
    } else {
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(ch), None) if u32::from(ch) < 256 => LATIN1_CHAR - i64::from(u32::from(ch)),
            _ => return None,
        }
    };
    matches!(made_string(id), Object::Str(made) if made.as_ptr() == text.as_ptr()).then_some(id)
}

/// `id(value)` for the kinds of value the encoder memoizes.
#[inline]
fn identity(value: &Object) -> i64 {
    match value {
        Object::Str(text) => text.as_ptr() as usize as i64,
        Object::Bytes(bytes) => bytes.as_ptr() as usize as i64,
        Object::ByteArray(bytes) => Rc::as_ptr(bytes) as usize as i64,
        Object::Tuple(items) => {
            crate::shared_value::ThinArc::as_ptr(items).cast::<()>() as usize as i64
        }
        Object::List(items) => Rc::as_ptr(items) as usize as i64,
        Object::Dict(items) => Rc::as_ptr(items) as usize as i64,
        Object::Instance(instance) => Rc::as_ptr(instance) as usize as i64,
        Object::Type(class) => Rc::as_ptr(class) as usize as i64,
        _ => object_identity(value),
    }
}

/// The slots of `instance` that hold something, by the names of `plan`, in
/// `slots`.
#[inline]
fn slot_state(
    instance: &PyInstance,
    plan: &ClassPlan,
    slots: &mut Vec<(Object, Object)>,
) -> Option<()> {
    if plan.slot_names.is_empty() {
        return Some(());
    }
    let storage = instance.slots.borrow();
    slots.try_reserve_exact(plan.slot_names.len()).ok()?;
    for (index, name) in plan.slot_names.iter().enumerate() {
        let Object::Str(text) = name else {
            return None;
        };
        let repeated = slots
            .iter()
            .any(|(seen, _)| matches!(seen, Object::Str(seen) if seen == text));
        if repeated {
            continue;
        }
        // Storage usually holds the slots in declaration order.
        let value = match storage.get_index(index) {
            Some((DictKey(Object::Str(stored)), value)) if stored == text => Some(value),
            _ => storage.get(text),
        };
        if let Some(value) = value {
            slots.push((name.clone(), value.clone()));
        }
    }
    Some(())
}

impl Encoder<'_> {
    fn next_index(&self) -> Option<u32> {
        u32::try_from(self.memo.len as i64 + self.anonymous).ok()
    }

    #[inline]
    fn pin(&mut self, value: &Object) -> Option<()> {
        if let Some(pins) = &mut self.pins {
            pins.try_reserve(1).ok()?;
            pins.push(value.clone());
        }
        if let Some(export) = &mut self.export {
            export.try_reserve(1).ok()?;
            export.push(value.clone());
        }
        Some(())
    }

    /// MEMOIZE for `value`, just written, whose identity is `id`.
    fn memoize(&mut self, value: &Object, id: i64) -> Option<()> {
        let index = self.next_index()?;
        if let Err(slot) = self.memo.find(id)? {
            self.memo.insert(slot, id, index);
        }
        self.pin(value)?;
        self.put(index)
    }

    /// MEMOIZE, or below protocol 4 the PUT of memo position `index` (the
    /// next one).
    #[inline(always)]
    fn put(&mut self, index: u32) -> Option<()> {
        if self.protocol >= 4 {
            return self.writer.write(&[0x94]);
        }
        self.put_legacy(index)
    }

    /// [`Self::put`] below protocol 4, out of line: the protocols 4 and 5
    /// writers that call it stay as small as they were.
    #[cold]
    #[inline(never)]
    fn put_legacy(&mut self, index: u32) -> Option<()> {
        if self.protocol == 0 {
            return self.writer.write(format!("p{index}\n").as_bytes());
        }
        if let Ok(index) = u8::try_from(index) {
            self.writer.write(&[b'q', index])
        } else {
            self.writer.write(b"r")?;
            self.writer.write(&index.to_le_bytes())
        }
    }

    /// Memoize a string the pickler makes for a `bytes` object below
    /// protocol 3, just written: under `id` when it is one of the strings
    /// that pickler would meet again, else at a position nothing refers to.
    fn memoize_made(&mut self, id: Option<i64>) -> Option<()> {
        let index = self.next_index()?;
        match id {
            Some(id) => {
                if let Err(slot) = self.memo.find(id)? {
                    self.memo.insert(slot, id, index);
                }
            }
            None => self.anonymous += 1,
        }
        if let Some(export) = &mut self.export {
            export.try_reserve(1).ok()?;
            export.push(id.map_or(Object::None, made_string));
        }
        self.put(index)
    }

    /// A string as a protocol below 4 writes one, unmemoized.
    fn text(&mut self, text: &str) -> Option<()> {
        if self.protocol == 0 {
            self.writer.raw_unicode(text)
        } else {
            self.writer.data(text.as_bytes(), true)
        }
    }

    /// `save_global` for `object`, which the pickler finds as
    /// `module.name`: a GET when it is memoized, else its `GLOBAL`.
    #[inline(never)]
    fn save_named(&mut self, object: &Object, module: &str, name: &str) -> Option<()> {
        let id = identity(object);
        if let Some(index) = self.memo.get(id) {
            return self.get(index);
        }
        if self.resolved.is_none() {
            self.resolved = Some((self.context)()?);
        }
        let global = legacy_global(
            self.resolved.as_ref()?,
            self.protocol,
            self.fix_imports,
            module,
            name,
        )?;
        self.writer.write(&global)?;
        self.memoize(object, id)
    }

    /// `bytes` below protocol 3, as the C pickler reduces it:
    /// `_codecs.encode(text, "latin1")`, or `bytes()` for an empty one.
    #[cold]
    #[inline(never)]
    fn save_bytes_legacy(&mut self, value: &Object, bytes: &[u8]) -> Option<()> {
        let id = identity(value);
        if let Some(index) = self.memo.get(id) {
            return self.get(index);
        }
        if self.resolved.is_none() {
            self.resolved = Some((self.context)()?);
        }
        if bytes.is_empty() {
            let kind = Object::Type(crate::builtin_types::builtin_types().bytes_.clone());
            self.save_named(&kind, "builtins", "bytes")?;
            self.writer.write(if self.protocol == 0 {
                &b"(t"[..]
            } else {
                &b")"[..]
            })?;
        } else {
            let encode = self.resolved.as_ref()?.encode.clone()?;
            self.save_named(&encode, "_codecs", "encode")?;
            if self.protocol < 2 {
                self.writer.write(b"(")?;
            }
            let made = match bytes {
                [byte] => Some(LATIN1_CHAR - i64::from(*byte)),
                _ => None,
            };
            match made.and_then(|id| self.memo.get(id)) {
                Some(index) => self.get(index)?,
                None => {
                    let text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
                    self.text(&text)?;
                    self.memoize_made(made)?;
                }
            }
            match self.memo.get(LATIN1_NAME) {
                Some(index) => self.get(index)?,
                None => {
                    self.text("latin1")?;
                    self.memoize_made(Some(LATIN1_NAME))?;
                }
            }
            self.writer
                .write(&[if self.protocol >= 2 { 0x86 } else { b't' }])?;
            self.memoize_anonymous()?;
        }
        self.writer.write(b"R")?;
        self.memoize(value, id)
    }

    /// GET for a memoized `value` (reporting `true`), or else `write` it
    /// and memoize it, with one table probe for both.
    #[inline]
    fn save_memoized(
        &mut self,
        value: &Object,
        id: i64,
        write: impl FnOnce(&mut Framer) -> Option<()>,
    ) -> Option<bool> {
        let next = self.next_index()?;
        match self.memo.find(id)? {
            Ok(index) => {
                self.get(index)?;
                Some(true)
            }
            Err(slot) => {
                write(&mut self.writer)?;
                self.memo.insert(slot, id, next);
                self.pin(value)?;
                self.put(next)?;
                Some(false)
            }
        }
    }

    /// The checks and the frame commit with which every `save` starts.
    #[inline]
    fn enter(&mut self, depth: usize) -> Option<()> {
        // Leave ample room for the Python pickler's constructor/descriptor
        // calls and save/handler/batch expansion at every graph level. A
        // low recursion budget retains its existing fallback behavior.
        if depth > MAX_DEPTH || depth.saturating_mul(8).saturating_add(32) >= self.python_headroom {
            return None;
        }
        self.writer.commit(false);
        Some(())
    }

    fn memoize_anonymous(&mut self) -> Option<()> {
        let index = self.next_index()?;
        self.anonymous += 1;
        if let Some(export) = &mut self.export {
            export.try_reserve(1).ok()?;
            export.push(Object::None);
        }
        self.put(index)
    }

    fn get(&mut self, index: u32) -> Option<()> {
        if self.protocol == 0 {
            return self.get_text(index);
        }
        if let Ok(index) = u8::try_from(index) {
            self.writer.write(&[b'h', index])
        } else {
            self.writer.write(b"j")?;
            self.writer.write(&index.to_le_bytes())
        }
    }

    /// Protocol 0's GET.
    #[cold]
    #[inline(never)]
    fn get_text(&mut self, index: u32) -> Option<()> {
        self.writer.write(format!("g{index}\n").as_bytes())
    }

    fn long(&mut self, data: &[u8]) -> Option<()> {
        if let Ok(len) = u8::try_from(data.len()) {
            self.writer.write(&[0x8a, len])?;
        } else {
            let len = i32::try_from(data.len()).ok()?;
            self.writer.write(&[0x8b])?;
            self.writer.write(&len.to_le_bytes())?;
        }
        self.writer.write(data)
    }

    /// A long integer below protocol 2: text. (Past the default limit on
    /// an integer's digits `repr` raises, which is the Python pickler's to
    /// do.)
    #[cold]
    #[inline(never)]
    fn long_text(&mut self, value: &num_bigint::BigInt) -> Option<()> {
        if value.bits() > 14_000 {
            return None;
        }
        self.writer.write(format!("L{value}L\n").as_bytes())
    }

    /// Protocol 0's FLOAT: the value's `repr`.
    #[cold]
    #[inline(never)]
    fn float_text(&mut self, value: f64) -> Option<()> {
        let mut text = String::from("F");
        crate::object::write_float_repr(&mut text, value).ok()?;
        text.push('\n');
        self.writer.write(text.as_bytes())
    }

    /// An integer below protocol 2 where it is text: INT within four
    /// signed bytes at protocol 0, and LONG beyond them at both. `None`
    /// for one written as the later protocols write it.
    #[cold]
    #[inline(never)]
    fn integer_text(&mut self, value: i64) -> Option<Option<()>> {
        let small = i32::try_from(value).is_ok();
        if self.protocol == 0 && small {
            return Some(self.writer.write(format!("I{value}\n").as_bytes()));
        }
        if !small {
            return Some(self.writer.write(format!("L{value}L\n").as_bytes()));
        }
        None
    }

    fn integer(&mut self, value: i64) -> Option<()> {
        if self.protocol < 2 {
            if let Some(done) = self.integer_text(value) {
                return done;
            }
        }
        if let Ok(value) = u8::try_from(value) {
            self.writer.write(&[b'K', value])
        } else if let Ok(value) = u16::try_from(value) {
            self.writer.write(b"M")?;
            self.writer.write(&value.to_le_bytes())
        } else if let Ok(value) = i32::try_from(value) {
            self.writer.write(b"J")?;
            self.writer.write(&value.to_le_bytes())
        } else {
            let bytes = value.to_le_bytes();
            let mut len = bytes.len();
            while len > 1
                && ((bytes[len - 1] == 0 && bytes[len - 2] & 0x80 == 0)
                    || (bytes[len - 1] == 0xff && bytes[len - 2] & 0x80 != 0))
            {
                len -= 1;
            }
            self.long(&bytes[..len])
        }
    }

    /// Whether `id`, a container's identity, is memoized (written as GET)
    /// or must be written. A container that is still being written means
    /// a cycle: recursive tuples require a POP/GET repair, so every cyclic
    /// graph retains the existing pickler.
    fn memoized_container(&mut self, id: i64) -> Option<bool> {
        if self.active.contains(&id) {
            return None;
        }
        match self.memo.get(id) {
            Some(index) => self.get(index).map(|()| true),
            None => Some(false),
        }
    }

    fn save(&mut self, value: &Object, depth: usize) -> Option<()> {
        self.enter(depth)?;
        match value {
            Object::None => self.writer.write(b"N"),
            Object::Bool(value) if self.protocol < 2 => {
                self.writer.write(if *value { b"I01\n" } else { b"I00\n" })
            }
            Object::Bool(value) => self.writer.write(&[if *value { 0x88 } else { 0x89 }]),
            Object::Int(value) => self.integer(*value),
            Object::Long(value) => match value.to_i64() {
                Some(value) => self.integer(value),
                // (Text below protocol 2; past the default limit on an
                // integer's digits `repr` raises, which is the Python
                // pickler's to do.)
                None if self.protocol < 2 => self.long_text(value),
                None => self.long(&value.to_signed_bytes_le()),
            },
            Object::Float(value) if self.protocol == 0 => self.float_text(*value),
            Object::Float(value) => {
                // A NaN carries an identity tag in its payload: the stream
                // holds the canonical bits, as `struct.pack` writes them.
                self.writer.write(b"G")?;
                self.writer
                    .write(&crate::object::untag_nan(*value).to_bits().to_be_bytes())
            }
            Object::Str(text) => {
                // (One writer for every protocol, so one copy of the
                // memoizing code around it.)
                let escaped = self.protocol == 0;
                self.save_memoized(value, identity(value), |writer| {
                    if escaped {
                        writer.raw_unicode(text)
                    } else {
                        writer.data(text.as_bytes(), true)
                    }
                })
                .map(drop)
            }
            Object::Bytes(bytes) if self.protocol >= 3 => self
                .save_memoized(value, identity(value), |writer| writer.data(bytes, false))
                .map(drop),
            Object::Bytes(bytes) => self.save_bytes_legacy(value, bytes),
            // (Protocol 4 reduces a bytearray through `copyreg`: the Python
            // pickler's.)
            Object::ByteArray(bytes) if self.protocol >= 5 => {
                // (A read that runs no code.)
                let data = bytes.try_borrow().ok()?;
                self.save_memoized(value, identity(value), |writer| writer.bytearray8(&data))
                    .map(drop)
            }
            // The empty tuple is never memoized.
            Object::Tuple(items) if items.is_empty() => self.writer.write(if self.protocol == 0 {
                &b"(t"[..]
            } else {
                &b")"[..]
            }),
            Object::Tuple(items) => {
                let id = identity(value);
                if self.memoized_container(id)? {
                    return Some(());
                }
                self.active.try_reserve(1).ok()?;
                self.active.push(id);
                // (TUPLE1 to TUPLE3 come with protocol 2.)
                let short = items.len() <= 3 && self.protocol >= 2;
                if !short {
                    self.writer.write(b"(")?;
                }
                for item in items.iter() {
                    self.save(item, depth + 1)?;
                }
                self.writer.write(&[match (short, items.len()) {
                    (true, 1) => 0x85,
                    (true, 2) => 0x86,
                    (true, 3) => 0x87,
                    _ => b't',
                }])?;
                self.memoize(value, id)?;
                self.active.pop();
                Some(())
            }
            Object::List(items) => {
                // (See `memoized_container`.)
                let id = identity(value);
                if self.active.contains(&id) {
                    return None;
                }
                // (Each a write of a constant length: a byte stored, not
                // a copy called.)
                let text = self.protocol == 0;
                if self.save_memoized(value, id, |writer| {
                    if text {
                        writer.write(b"(l")
                    } else {
                        writer.write(b"]")
                    }
                })? {
                    return Some(());
                }
                // Keep the original length as a bound; observed resizing
                // returns to the Python pickler before any callbacks run.
                let length = items.borrow().len();
                self.active.try_reserve(1).ok()?;
                self.active.push(id);
                // (As the C pickler batches an exact list: APPEND for a
                // list of one item, else every batch between MARK and
                // APPENDS, a last batch of one item too.)
                // (Protocol 0 has no APPENDS: one APPEND an item.)
                let batch = if self.protocol == 0 { 1 } else { 1000 };
                let single = length == 1 || batch == 1;
                // (No stepping iterator: its count is a division by a
                // step that is no longer a constant.)
                let mut start = 0;
                while start < length {
                    let end = start.saturating_add(batch).min(length);
                    if !single {
                        self.writer.write(b"(")?;
                    }
                    let mut index = start;
                    while index < end {
                        // Leaves are written under one borrow. The lock is
                        // released before recursing into a container, which
                        // a clone keeps alive meanwhile.
                        let next = {
                            let items = items.borrow();
                            if items.len() != length {
                                return None;
                            }
                            loop {
                                let Some(item) = items[..end].get(index) else {
                                    break None;
                                };
                                index += 1;
                                if !self.save_leaf(item, depth + 1)? {
                                    break Some(item.clone());
                                }
                            }
                        };
                        let Some(item) = next else {
                            break;
                        };
                        self.save(&item, depth + 1)?;
                    }
                    self.writer.write(if single { b"a" } else { b"e" })?;
                    start = end;
                }
                self.active.pop();
                Some(())
            }
            Object::Dict(items) => {
                let id = identity(value);
                if self.active.contains(&id) {
                    return None;
                }
                let text = self.protocol == 0;
                if self.save_memoized(value, id, |writer| {
                    if text {
                        writer.write(b"(d")
                    } else {
                        writer.write(b"}")
                    }
                })? {
                    return Some(());
                }
                self.active.try_reserve(1).ok()?;
                self.active.push(id);
                self.save_dict_items(items, depth + 1)?;
                self.active.pop();
                Some(())
            }
            Object::Instance(instance) => {
                let id = identity(value);
                if self.memoized_container(id)? {
                    return Some(());
                }
                // The instance is memoized before its state, but a graph
                // that returns to it is cyclic and keeps the full pickler.
                self.active.try_reserve(1).ok()?;
                self.active.push(id);
                self.save_instance(value, id, instance, depth)?;
                self.active.pop();
                Some(())
            }
            _ => None,
        }
    }

    /// `save` for a value that needs no recursion. `Some(false)` reports a
    /// value that isn't such a leaf, leaving it unsaved.
    #[inline]
    fn save_leaf(&mut self, value: &Object, depth: usize) -> Option<bool> {
        match value {
            Object::None
            | Object::Bool(_)
            | Object::Int(_)
            | Object::Long(_)
            | Object::Float(_)
            | Object::Str(_)
            | Object::Bytes(_) => {
                self.save(value, depth)?;
                Some(true)
            }
            _ => Some(false),
        }
    }

    /// `_batch_setitems` over a live dictionary, batched as lists are in
    /// [`Self::save`]. Any mutable access to the dictionary meanwhile,
    /// which draws a new stamp, returns to the Python pickler.
    fn save_dict_items(&mut self, dict: &RefCell<DictData>, depth: usize) -> Option<()> {
        let (length, stamp) = {
            let dict = dict.borrow();
            (dict.len(), dict.mutation_stamp())
        };
        // (As the C pickler batches an exact dictionary: SETITEM for one
        // entry, else every batch between MARK and SETITEMS, and after a
        // last batch that is full one more, empty.)
        // (Protocol 0 has no SETITEMS: one SETITEM an entry.)
        let batch = if self.protocol == 0 { 1 } else { 1000 };
        let single = length == 1 || batch == 1;
        let mut start = 0;
        while start < length {
            let end = start.saturating_add(batch).min(length);
            if !single {
                self.writer.write(b"(")?;
            }
            let mut index = start;
            while index < end {
                let next = {
                    let dict = dict.borrow();
                    if dict.mutation_stamp() != stamp || dict.len() != length {
                        return None;
                    }
                    loop {
                        if index == end {
                            break None;
                        }
                        let (key, value) = dict.get_index(index)?;
                        index += 1;
                        if !self.save_leaf(&key.0, depth)? {
                            break Some((Some(key.0.clone()), value.clone()));
                        }
                        if !self.save_leaf(value, depth)? {
                            break Some((None, value.clone()));
                        }
                    }
                };
                let Some((key, value)) = next else {
                    break;
                };
                if let Some(key) = key {
                    self.save(&key, depth)?;
                }
                self.save(&value, depth)?;
            }
            self.writer.write(if single { b"s" } else { b"u" })?;
            start = end;
        }
        if length >= 1000 && length % 1000 == 0 && batch != 1 {
            self.writer.write(b"(u")?;
        }
        Some(())
    }

    fn save_items(&mut self, items: &[(Object, Object)], depth: usize) -> Option<()> {
        // (Batched as `save_dict_items` batches.)
        let single = items.len() == 1;
        for batch in items.chunks(1000) {
            if !single {
                self.writer.write(b"(")?;
            }
            for (key, value) in batch {
                self.save(key, depth)?;
                self.save(value, depth)?;
            }
            self.writer.write(if single { b"s" } else { b"u" })?;
        }
        if !items.is_empty() && items.len().is_multiple_of(1000) {
            self.writer.write(b"(u")?;
        }
        Some(())
    }

    /// [`Self::save_instance`] below protocol 2, as `copyreg._reduce_ex`
    /// reduces an instance: `_reconstructor(cls, object, None)` and, when
    /// it isn't empty, the instance's `__dict__` (`dict`). (A class with
    /// `__slots__` can't be pickled this way: the Python pickler's error.)
    #[cold]
    #[inline(never)]
    fn save_instance_reconstructed(
        &mut self,
        value: &Object,
        id: i64,
        class: &Rc<TypeObject>,
        plan: &Rc<ClassPlan>,
        dict: Option<Rc<RefCell<DictData>>>,
        depth: usize,
    ) -> Option<()> {
        if !plan.slot_names.is_empty() {
            return None;
        }
        let reconstructor = self.resolved.as_ref()?.reconstructor.clone()?;
        self.save_named(&reconstructor, "copyreg", "_reconstructor")?;
        self.enter(depth + 1)?;
        self.writer.write(b"(")?;
        self.save_class(class, plan, depth + 1)?;
        let object = Object::Type(crate::builtin_types::builtin_types().object_.clone());
        self.save_named(&object, "builtins", "object")?;
        self.writer.write(b"Nt")?;
        self.memoize_anonymous()?;
        self.writer.write(b"R")?;
        self.memoize(value, id)?;
        if let Some(dict) = dict {
            self.save(&Object::Dict(dict), depth + 1)?;
            self.writer.write(b"b")?;
        }
        Some(())
    }

    /// `save_reduce(copyreg.__newobj__, (cls,), state)` for the default
    /// `object.__reduce_ex__`, in the pickler's exact `save` order.
    fn save_instance(
        &mut self,
        value: &Object,
        id: i64,
        instance: &Rc<PyInstance>,
        depth: usize,
    ) -> Option<()> {
        if instance.native.get().is_some() || instance.c_body.is_struct() {
            return None;
        }
        let class = instance.cls();
        let plan = self.class_plan(&class)?;
        let dict = match instance.dict.get_shared() {
            Some(dict) => {
                let nonempty = {
                    let dict = dict.borrow();
                    // A dunder entry can shadow a reduction hook, and a
                    // non-string key never comes from attribute assignment.
                    if !dict.keys().all(|key| {
                        matches!(&key.0, Object::Str(name)
                            if !(name.starts_with("__") && name.ends_with("__")))
                    }) {
                        return None;
                    }
                    !dict.is_empty()
                };
                nonempty.then_some(dict)
            }
            None => None,
        };
        if dict.is_some() && !plan.has_dict {
            return None;
        }
        if self.protocol < 2 {
            return self.save_instance_reconstructed(value, id, &class, &plan, dict, depth);
        }
        // (Nested instances take a new vector.)
        let mut slots = std::mem::take(&mut self.spare_slots);
        slot_state(instance, &plan, &mut slots)?;

        self.save_class(&class, &plan, depth + 1)?;
        // `save(())`
        self.enter(depth + 1)?;
        self.writer.write(b")")?;
        self.writer.write(&[0x81])?;
        self.memoize(value, id)?;
        match (dict, slots.is_empty()) {
            (None, true) => {
                self.spare_slots = slots;
                return Some(());
            }
            (Some(dict), true) => self.save(&Object::Dict(dict), depth + 1)?,
            (dict, false) => {
                // The state is the temporary `(dict or None, {slot: value})`.
                self.writer.commit(false);
                self.save(&dict.map_or(Object::None, Object::Dict), depth + 2)?;
                self.writer.commit(false);
                self.writer.write(b"}")?;
                self.memoize_anonymous()?;
                self.save_items(&slots, depth + 3)?;
                self.writer.write(&[0x86])?;
                self.memoize_anonymous()?;
            }
        }
        slots.clear();
        self.spare_slots = slots;
        self.writer.write(b"b")
    }

    /// `save_global` for a class that [`Self::class_plan`] accepted.
    fn save_class(&mut self, class: &Rc<TypeObject>, plan: &ClassPlan, depth: usize) -> Option<()> {
        self.writer.commit(false);
        let value = Object::Type(class.clone());
        let id = identity(&value);
        if let Some(index) = self.memo.get(id) {
            return self.get(index);
        }
        if self.protocol < 4 {
            self.writer.write(&plan.global)?;
            return self.memoize(&value, id);
        }
        self.save(&plan.module, depth + 1)?;
        self.save(&plan.qualname, depth + 1)?;
        self.writer.write(&[0x93])?;
        self.memoize(&value, id)
    }

    fn class_plan(&mut self, class: &Rc<TypeObject>) -> Option<Rc<ClassPlan>> {
        let key = Rc::as_ptr(class) as usize;
        if let Some(plan) = self.classes.get(&key) {
            return Some(plan.clone());
        }
        if self.resolved.is_none() {
            self.resolved = Some((self.context)()?);
        }
        let context = self.resolved.as_ref()?;
        let has_dict = classes::plain_layout(class, classes::ENCODE_HOOKS)?;
        if !classes::benign_metaclass(class) || class.immutable.get() {
            return None;
        }
        // `copyreg.dispatch_table` is consulted for the instance's class and,
        // when the class itself is saved, for its metaclass.
        let metaclass = class.metaclass.borrow().clone();
        let table = self.table.as_ref().unwrap_or(&context.dispatch_table);
        for (key, _) in table.borrow().iter() {
            let Object::Type(registered) = &key.0 else {
                return None;
            };
            if Rc::ptr_eq(registered, class)
                || metaclass
                    .as_ref()
                    .is_some_and(|meta| Rc::ptr_eq(registered, meta))
            {
                return None;
            }
        }
        // `getattr(cls, "__qualname__")` and `whichmodule`: both must name
        // the class itself through plain module and class dictionaries.
        let (module, own_qualname) = {
            let dict = class.dict.borrow();
            (
                dict.get(&StrKey("__module__")).cloned()?,
                dict.get(&StrKey("__qualname__")).cloned(),
            )
        };
        let Object::Str(module_name) = &module else {
            return None;
        };
        let qualname = match own_qualname {
            Some(name @ Object::Str(_)) => name,
            _ => Object::interned_str(class.qualname.borrow().as_deref().unwrap_or(&class.name)),
        };
        let Object::Str(qualified) = &qualname else {
            return None;
        };
        let found = classes::resolve_global(&context.modules, module_name, qualified)?;
        if !Rc::ptr_eq(&found, class) {
            return None;
        }
        let global = if self.protocol < 4 {
            legacy_global(
                context,
                self.protocol,
                self.fix_imports,
                module_name,
                qualified,
            )?
        } else {
            Vec::new()
        };
        // `copyreg._slotnames`: reuse the cached list when it is the one
        // that function would compute, else remember to publish it.
        let mut slot_names = classes::slot_names(class)?;
        let cached = class.dict.borrow().get(&StrKey("__slotnames__")).cloned();
        match cached {
            Some(Object::List(cached)) => {
                let cached = cached.borrow().clone();
                let same = cached.len() == slot_names.len()
                    && cached.iter().zip(&slot_names).all(|pair| {
                        matches!(pair, (Object::Str(left), Object::Str(right)) if left == right)
                    });
                if !same {
                    return None;
                }
                slot_names = cached;
            }
            Some(_) => return None,
            // (Below protocol 2 the reduction never computes the names.)
            None if self.protocol < 2 => {}
            None => {
                self.slot_name_caches.try_reserve(1).ok()?;
                self.slot_name_caches
                    .push((class.clone(), slot_names.clone()));
            }
        }
        let plan = Rc::new(ClassPlan {
            module,
            qualname,
            slot_names,
            has_dict,
            global,
        });
        self.classes.try_reserve(1).ok()?;
        self.classes.insert(key, plan.clone());
        Some(plan)
    }

    /// `cls.__slotnames__ = names`, the reduction's only side effect.
    fn publish_slot_name_caches(&mut self) {
        for (class, names) in self.slot_name_caches.drain(..) {
            let mut dict = class.dict.borrow_mut();
            if dict.contains_key(&StrKey("__slotnames__")) {
                continue;
            }
            let names = Object::new_list(names);
            crate::gc_trace::track(&names);
            dict.insert(DictKey(Object::from_static("__slotnames__")), names);
            drop(dict);
            class.bump_attr_version();
        }
    }
}

/// A pickle, the values its dump memoized (see [`encode_for`]), and the
/// pickler's memo when there was one before.
pub(super) type Encoded = (Vec<u8>, Vec<Object>, Option<Kept>);

/// `value`'s protocol-`protocol` pickle. With `export` (a pickler object's
/// dump), the values the dump memoized too, in memo order (`None` for a
/// position no later object can refer to: an instance's temporary state),
/// as the pickler's memo holds them after the dump; `table` is a pickler's
/// own `dispatch_table`, consulted in place of `copyreg.dispatch_table`.
/// `prior` is a pickler's memo so far, which comes back with what this dump
/// adds (the values given are those alone).
pub(super) fn encode_for(
    value: &Object,
    protocol: u8,
    fix_imports: bool,
    context: &dyn Fn() -> Option<InstanceContext>,
    export: bool,
    table: Option<Rc<RefCell<DictData>>>,
    prior: Option<Kept>,
) -> Option<Encoded> {
    encode_with_context(
        value,
        protocol,
        fix_imports,
        crate::recursion::recursion_limit().saturating_sub(crate::recursion::current_depth()),
        context,
        export,
        table,
        prior,
    )
}

#[cfg(test)]
fn encode_with_headroom(value: &Object, protocol: u8, python_headroom: usize) -> Option<Vec<u8>> {
    encode_with_context(
        value,
        protocol,
        true,
        python_headroom,
        &|| None,
        false,
        None,
        None,
    )
    .map(|(data, _, _)| data)
}

fn encode_with_context(
    value: &Object,
    protocol: u8,
    fix_imports: bool,
    python_headroom: usize,
    context: &dyn Fn() -> Option<InstanceContext>,
    export: bool,
    table: Option<Rc<RefCell<DictData>>>,
    prior: Option<Kept>,
) -> Option<Encoded> {
    if protocol > 5 {
        return None;
    }
    let legacy = protocol < 4;
    // The previous call's memo table (emptied, its capacity kept) and the
    // last two output sizes: a `dumps` loop, even one that alternates
    // between two values, then neither regrows the table nor copies the
    // output as it doubles.
    let keeps = prior.is_some();
    let Kept { memo, anonymous } = prior.unwrap_or_else(|| Kept {
        memo: SPARE_MEMO.with(std::cell::Cell::take).unwrap_or_default(),
        anonymous: 0,
    });
    let (last, before) = OUTPUT_HINT.with(std::cell::Cell::get);
    let hint = last.max(before);
    let mut encoder = Encoder {
        writer: Framer {
            output: Vec::new(),
            frame_start: legacy.then_some(UNFRAMED),
            legacy,
        },
        protocol,
        fix_imports,
        memo,
        pins: crate::sync::threads_started().then(Vec::new),
        anonymous,
        export: export.then(Vec::new),
        table,
        active: Vec::new(),
        python_headroom,
        context,
        resolved: None,
        classes: FxHashMap::default(),
        slot_name_caches: Vec::new(),
        spare_slots: Vec::new(),
    };
    let done = (|| {
        encoder
            .writer
            .output
            .try_reserve(hint.clamp(64, MAX_OUTPUT_HINT))
            .ok()?;
        if protocol >= 2 {
            extend(&mut encoder.writer.output, &[0x80, protocol])?;
        }
        encoder.save(value, 0)?;
        encoder.writer.write(b".")?;
        encoder.writer.commit(true);
        encoder.publish_slot_name_caches();
        Some(())
    })();
    let mut memo = std::mem::take(&mut encoder.memo);
    let kept = if keeps {
        Some(Kept {
            memo,
            anonymous: encoder.anonymous,
        })
    } else {
        if memo.entries.len() <= MAX_SPARE_MEMO {
            memo.clear();
            SPARE_MEMO.with(|spare| spare.set(Some(memo)));
        }
        None
    };
    done?;
    OUTPUT_HINT.with(|h| h.set((encoder.writer.output.len(), last)));
    Some((
        encoder.writer.output,
        encoder.export.take().unwrap_or_default(),
        kept,
    ))
}

/// The largest memo table and output reservation kept between calls.
const MAX_SPARE_MEMO: usize = 1 << 14;
const MAX_OUTPUT_HINT: usize = 1 << 20;

thread_local! {
    static SPARE_MEMO: std::cell::Cell<Option<MemoTable>> =
        const { std::cell::Cell::new(None) };
    static OUTPUT_HINT: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::Rc;
    use num_bigint::BigInt;

    #[test]
    fn list_batches_preserve_shared_children() {
        let _gil = crate::gil::hold_gil();
        let child = Object::new_list(vec![Object::Int(7)]);
        let value = Object::new_list(vec![child; 2001]);
        let bytes = encode_with_headroom(&value, 5, 1000).unwrap();
        let Object::List(decoded) = super::super::decode(&bytes, |_| true, &|| None).unwrap()
        else {
            panic!("expected decoded list");
        };
        let decoded = decoded.borrow();
        assert_eq!(decoded.len(), 2001);
        assert!(decoded.iter().all(|item| item.is_same(&decoded[0])));
    }

    #[test]
    fn list_encoding_tolerates_concurrent_resizing() {
        let _gil = crate::gil::hold_gil();
        // Two raw threads share a cell with no GIL between them: the
        // contract `GilCell` documents is that such threads announce
        // themselves before touching objects. (The bias alone is
        // revoked -- see `revoke_bias_for_test`.)
        crate::sync::revoke_bias_for_test();
        let items = Rc::new(crate::sync::RefCell::new(vec![Object::Int(7); 5001]));
        let value = Object::List(items.clone());
        let barrier = Rc::new(std::sync::Barrier::new(2));
        let worker_barrier = barrier.clone();
        let worker = std::thread::spawn(move || {
            worker_barrier.wait();
            for cycle in 0..2048 {
                items
                    .borrow_mut()
                    .resize(if cycle % 2 == 0 { 1001 } else { 5001 }, Object::Int(7));
                std::thread::yield_now();
            }
        });
        barrier.wait();
        for _ in 0..32 {
            // A resize may request fallback. Every accepted stream must be
            // complete and contain only the actual integer list elements.
            if let Some(bytes) = encode_with_headroom(&value, 5, 1000) {
                let Object::List(decoded) =
                    super::super::decode(&bytes, |_| true, &|| None).unwrap()
                else {
                    panic!("expected decoded list");
                };
                let decoded = decoded.borrow();
                assert!([1001, 5001].contains(&decoded.len()));
                assert!(decoded.iter().all(|item| matches!(item, Object::Int(7))));
            }
        }
        worker.join().unwrap();
        assert!(encode_with_headroom(&value, 5, 1000).is_some());
    }

    #[test]
    fn compact_integer_encoding_ignores_internal_bigint_representation() {
        for value in [
            i64::MIN,
            -2_147_483_649,
            -2_147_483_648,
            -1,
            0,
            255,
            256,
            65_535,
            65_536,
            i64::MAX,
        ] {
            assert_eq!(
                encode_with_headroom(&Object::Int(value), 5, 1000),
                encode_with_headroom(&Object::Long(Rc::new(BigInt::from(value))), 5, 1000)
            );
        }
        assert_eq!(
            encode_with_headroom(&Object::Long(Rc::new(BigInt::from(12))), 5, 1000),
            Some(vec![0x80, 5, b'K', 12, b'.'])
        );
    }

    #[test]
    fn frame_boundary_and_small_stream_bytes_match_the_reference() {
        assert_eq!(
            encode_with_headroom(&Object::None, 4, 1000),
            Some(vec![0x80, 4, b'N', b'.'])
        );
        assert_eq!(
            encode_with_headroom(&Object::Int(256), 5, 1000),
            Some(vec![
                0x80, 5, 0x95, 4, 0, 0, 0, 0, 0, 0, 0, b'M', 0, 1, b'.'
            ])
        );
        for size in [65_535usize, 65_536] {
            let value = Object::Bytes(crate::shared_value::SharedSlice::from(vec![b'x'; size]));
            let actual = encode_with_headroom(&value, 5, 1000).unwrap();
            let mut expected = vec![0x80, 5];
            if size < FRAME_TARGET {
                expected.push(0x95);
                expected.extend_from_slice(&(size as u64 + 7).to_le_bytes());
            }
            expected.push(b'B');
            expected.extend_from_slice(&(size as u32).to_le_bytes());
            expected.extend(std::iter::repeat_n(b'x', size));
            expected.extend_from_slice(&[0x94, b'.']);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn insufficient_python_headroom_uses_fallback() {
        assert!(encode_with_headroom(&Object::None, 5, 32).is_none());
        let value = Object::new_tuple_array([Object::None]);
        assert!(encode_with_headroom(&value, 5, 40).is_none());
        assert!(encode_with_headroom(&value, 5, 41).is_some());
        assert!(encode_with_headroom(&value, 6, 1000).is_none());
    }

    #[test]
    fn protocols_two_and_three_match_the_reference() {
        // `pickle.dumps({"a": [1, (2.5, None)], "b": "x" * 300}, 3)`'s shape,
        // spelled out: no frame, BINPUT after each memoized value, and a
        // four-byte length on every string.
        let text = Object::from_str("x".repeat(300));
        let inner = Object::new_tuple(vec![Object::Float(2.5), Object::None]);
        let list = Object::new_list(vec![Object::Int(1), inner]);
        let mut dict = DictData::default();
        dict.insert(DictKey(Object::from_static("a")), list);
        dict.insert(DictKey(Object::from_static("b")), text);
        let value = Object::Dict(Rc::new(crate::sync::RefCell::new(dict)));
        for protocol in [2u8, 3] {
            let mut expected = vec![0x80, protocol, b'}', b'q', 0, b'('];
            expected.extend_from_slice(&[b'X', 1, 0, 0, 0, b'a', b'q', 1]);
            expected.extend_from_slice(&[b']', b'q', 2, b'(', b'K', 1]);
            expected.push(b'G');
            expected.extend_from_slice(&2.5f64.to_bits().to_be_bytes());
            expected.extend_from_slice(&[b'N', 0x86, b'q', 3, b'e']);
            expected.extend_from_slice(&[b'X', 1, 0, 0, 0, b'b', b'q', 4]);
            expected.extend_from_slice(&[b'X', 44, 1, 0, 0]);
            expected.extend(std::iter::repeat_n(b'x', 300));
            expected.extend_from_slice(&[b'q', 5, b'u', b'.']);
            assert_eq!(encode_with_headroom(&value, protocol, 1000), Some(expected));
        }
        // `bytes` has an instruction of its own from protocol 3 on; below
        // it the reduction needs the interpreter's `codecs.encode`.
        let bytes = Object::Bytes(crate::shared_value::SharedSlice::from(vec![b'x'; 3]));
        assert!(encode_with_headroom(&bytes, 2, 1000).is_none());
        // Protocols 0 and 1: text integers, MARK and TUPLE, and no header.
        let pair = Object::new_tuple(vec![Object::Bool(true), Object::Int(1 << 40)]);
        assert_eq!(
            encode_with_headroom(&pair, 1, 1000),
            Some(b"(I01\nL1099511627776L\ntq\x00.".to_vec())
        );
        let list = Object::new_list(vec![Object::Int(7), Object::from_static("a\\b\n")]);
        assert_eq!(
            encode_with_headroom(&list, 0, 1000),
            Some(b"(lp0\nI7\naVa\\u005cb\\u000a\np1\na.".to_vec())
        );
        assert_eq!(
            encode_with_headroom(&bytes, 3, 1000),
            Some(vec![0x80, 3, b'C', 3, b'x', b'x', b'x', b'q', 0, b'.'])
        );
    }
}
