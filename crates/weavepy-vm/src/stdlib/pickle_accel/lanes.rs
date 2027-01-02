//! The native engine behind `Pickler.dump`, `Unpickler.load` and the
//! module's `dump` and `load`: what `_pickle.py` checks of a pickler or
//! unpickler object before it hands a call to `try_dumps` / `try_loads`,
//! and the reads that take one pickle from a file without passing its
//! end, done here so that no Python frame runs for them (reading an
//! object's `__dict__` from Python also materializes it, which a fresh
//! pickler per call pays every time).

use std::collections::HashSet;

use crate::error::RuntimeError;
use crate::object::{BuiltinFn, FileBackend, IoKind, Object, PyFunction};
use crate::shared_value::SharedSlice;
use crate::sync::{Cell, Rc, Weak};
use crate::types::{PyInstance, TypeObject};
use crate::Interpreter;

/// Attribute `$name` of the instance `$inst`, read from its dict by the
/// position this site last found it at, past a search of the names (the
/// lanes read a dozen of a pickler's or unpickler's on every call; an
/// absent one is ruled out by its hash).
macro_rules! memo_attr {
    ($inst:expr, $name:literal) => {{
        static NAME: std::sync::OnceLock<(i64, crate::inst_dict::PosMemo)> =
            std::sync::OnceLock::new();
        let (hash, memo) = NAME.get_or_init(|| {
            (
                crate::object::py_str_hash($name),
                crate::inst_dict::PosMemo::new(),
            )
        });
        $inst.attr_get_memo($name, *hash, memo)
    }};
}

/// The largest pickle the C pickler writes with one `write` (a frame's
/// target size): anything longer goes out frame by frame, which
/// `_pickle._write_encoded` does.
const WHOLE_WRITE: usize = 64 * 1024;

fn interp<'a>() -> Result<&'a mut Interpreter, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| crate::error::type_error("no active interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    Ok(unsafe { &mut *ptr })
}

/// `make_lane(kind, native, cls, hooks[, pending])`: `try_dump(pickler, obj)` (`kind`
/// "dump") or `try_load(unpickler)` ("load") over the native `try_dumps` /
/// `try_loads` (`native`) made for the accelerator class `cls`. `hooks`
/// names what a subclass of the pickler class must leave alone for the
/// engine to stand in for its `dump`, and `pending` is the class of the
/// memo that a dump leaves.
pub(super) fn make_lane(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Str(kind), Object::Builtin(native), Object::Type(cls), Object::Tuple(hooks), pending @ ..] =
        args
    else {
        return Ok(Object::None);
    };
    let hooks = hooks
        .iter()
        .filter_map(|h| match h {
            Object::Str(s) => Some(s.to_string()),
            _ => None,
        })
        .collect();
    let lane = Lane {
        native: native.clone(),
        cls: Rc::downgrade(cls),
        pending: match pending {
            [Object::Type(pending)] => Rc::downgrade(pending),
            _ => Weak::new(),
        },
        hooks,
        approved: Cell::new(0),
        approved_version: Cell::new(0),
    };
    let b = match kind.as_ref() {
        "dump" => BuiltinFn {
            name: "try_dump",
            binds_instance: false,
            call: Box::new(move |a: &[Object]| match a {
                [pickler, obj] => lane.dump(pickler, obj),
                _ => Ok(Object::None),
            }),
            call_kw: None,
        },
        "load" => BuiltinFn {
            name: "try_load",
            binds_instance: false,
            call: Box::new(move |a: &[Object]| match a {
                [unpickler] => lane.load(unpickler),
                _ => Ok(Object::None),
            }),
            call_kw: None,
        },
        _ => return Ok(Object::None),
    };
    let b = Object::Builtin(Rc::new(b));
    crate::descr_registry::register_module(&b, "_weave_pickle");
    Ok(b)
}

struct Lane {
    native: Rc<BuiltinFn>,
    cls: Weak<TypeObject>,
    /// `_PendingMemo`, for a pickler.
    pending: Weak<TypeObject>,
    hooks: HashSet<String>,
    /// The subclass last found to add nothing the engine reads, and its
    /// version then (a base's change advances it too).
    approved: Cell<usize>,
    approved_version: Cell<u64>,
}

impl Lane {
    /// `inst`'s class is the accelerator class, or a subclass none of
    /// whose classes before it defines a hook.
    fn class_ok(&self, inst: &PyInstance, cls: &Rc<TypeObject>) -> bool {
        let own = inst.cls();
        if Rc::ptr_eq(&own, cls) {
            return true;
        }
        let key = (Rc::as_ptr(&own) as usize, own.attr_version.get());
        if key.1 != 0 && self.approved.get() == key.0 && self.approved_version.get() == key.1 {
            return true;
        }
        let Ok(mro) = own.mro.try_borrow() else {
            return false;
        };
        let Ok(engine) = cls.mro.try_borrow() else {
            return false;
        };
        for c in mro.iter() {
            // (The engine's own classes; another base may follow them.)
            if engine.iter().any(|own| Rc::ptr_eq(c, own)) {
                continue;
            }
            let Ok(dict) = c.dict.try_borrow() else {
                return false;
            };
            let hooked = dict.iter().any(|(k, _)| match &k.0 {
                Object::Str(s) => self.hooks.contains(s.as_ref()),
                _ => true,
            });
            if hooked {
                return false;
            }
        }
        if !mro.iter().any(|c| Rc::ptr_eq(c, cls)) {
            return false;
        }
        self.approved.set(key.0);
        self.approved_version.set(key.1);
        true
    }

    /// `pickler.dump(obj)`'s bytes and the objects it memoized, in memo
    /// order (or None, for a dump after the first, whose objects its memo
    /// has been given), for a pickler as its constructor or an earlier dump
    /// here left it: a memo nobody has asked for or set, no
    /// `fast` mode, no out-of-band buffers, no instance hooks, and a
    /// `dispatch_table` of its own only as a plain dict (which replaces
    /// `copyreg.dispatch_table`). `None` when the pure engine must run.
    fn dump(&self, pickler: &Object, obj: &Object) -> Result<Object, RuntimeError> {
        let (Object::Instance(inst), Some(cls)) = (pickler, self.cls.upgrade()) else {
            return Ok(Object::None);
        };
        if !self.class_ok(inst, &cls) {
            return Ok(Object::None);
        }
        let state = (
            memo_attr!(inst, "memo"),
            memo_attr!(inst, "fast"),
            memo_attr!(inst, "_buffer_callback"),
            memo_attr!(inst, "proto"),
        );
        let (Some(memo), Some(fast), Some(Object::None), Some(proto)) = state else {
            return Ok(Object::None);
        };
        // (Empty, or as the engine's own dumps left it.)
        let more = match &memo {
            Object::Dict(memo) if memo.try_borrow().is_ok_and(|m| m.is_empty()) => None,
            Object::Instance(memo) if std::ptr::eq(memo.cls_raw(), self.pending.as_ptr()) => {
                match self.further(memo) {
                    Some(more) => Some(more),
                    None => return Ok(Object::None),
                }
            }
            _ => return Ok(Object::None),
        };
        if !matches!(fast, Object::Int(0) | Object::Bool(false))
            || !matches!(proto, Object::Int(_))
            || memo_attr!(inst, "_file_write").is_none()
            || memo_attr!(inst, "persistent_id").is_some()
            || memo_attr!(inst, "reducer_override").is_some()
        {
            return Ok(Object::None);
        }
        let table = match memo_attr!(inst, "dispatch_table") {
            None => Object::None,
            Some(table @ Object::Dict(_)) => table,
            Some(_) => return Ok(Object::None),
        };
        // (`fix_imports and protocol < 3`, as the constructor stored it.)
        let Some(fix @ Object::Bool(_)) = memo_attr!(inst, "fix_imports") else {
            return Ok(Object::None);
        };
        if let Some((Object::Builtin(more), objs)) = more {
            let args = [
                obj.clone(),
                Object::Type(cls),
                proto,
                fix,
                Object::None,
                table,
            ];
            return Ok(match (more.call)(&args)? {
                data @ Object::Bytes(_) => {
                    // (A reduction that looked at the memo made a plain
                    // dict of it: the whole list again, for a new one.)
                    let pending = match &memo {
                        Object::Instance(memo) => memo.slot_get("_objs"),
                        _ => None,
                    };
                    let kept = pending.is_some_and(|now| now.is_same(&objs));
                    Object::new_tuple_array([data, if kept { Object::None } else { objs }])
                }
                _ => Object::None,
            });
        }
        (self.native.call)(&[
            obj.clone(),
            Object::Type(cls),
            proto,
            fix,
            Object::None,
            Object::Bool(true),
            table,
        ])
    }

    /// The function for a pickler's dumps after its first (see
    /// `super::DumpEngine::more`), which its memo, a `_PendingMemo`
    /// nobody has looked into, keeps; and that memo's objects.
    fn further(&self, memo: &PyInstance) -> Option<(Object, Object)> {
        let Some(objs @ Object::List(_)) = memo.slot_get("_objs") else {
            return None;
        };
        if let Some(more @ Object::Builtin(_)) = memo.slot_get("_more") {
            return Some((more, objs));
        }
        let more = (self.native.call)(std::slice::from_ref(&objs)).ok()?;
        memo.slot_set("_more", more.clone());
        Some((more, objs))
    }

    /// `unpickler.load()` for an unpickler of exactly the accelerator
    /// class as its constructor or an earlier load here left it (a memo
    /// nobody has asked for or set, no out-of-band buffers, no instance
    /// hooks): `(value, memo, protocol)` when the
    /// engine decoded the next pickle of its file, the memo in slot order; the
    /// bytes it took from the file when the pure engine must go on from
    /// them; `None` with nothing read.
    fn load(&self, unpickler: &Object) -> Result<Object, RuntimeError> {
        let (Object::Instance(inst), Some(cls)) = (unpickler, self.cls.upgrade()) else {
            return Ok(Object::None);
        };
        if !Rc::ptr_eq(&inst.cls(), &cls) {
            return Ok(Object::None);
        }
        // (A list is what the engine's own loads left, in slot order.)
        let memo = match memo_attr!(inst, "_weavepy_memo") {
            Some(Object::Dict(d)) if d.try_borrow().is_ok_and(|d| d.is_empty()) => {
                Object::Bool(true)
            }
            Some(memo @ Object::List(_)) => memo,
            _ => return Ok(Object::None),
        };
        let state = (
            memo_attr!(inst, "_file_read"),
            memo_attr!(inst, "_buffers"),
            memo_attr!(inst, "fix_imports"),
            memo_attr!(inst, "encoding"),
            memo_attr!(inst, "errors"),
        );
        let (
            Some(read),
            Some(Object::None),
            Some(fix @ Object::Bool(_)),
            Some(encoding @ Object::Str(_)),
            Some(errors @ Object::Str(_)),
        ) = state
        else {
            return Ok(Object::None);
        };
        if memo_attr!(inst, "persistent_load").is_some() || memo_attr!(inst, "find_class").is_some()
        {
            return Ok(Object::None);
        }
        let file = memo_attr!(inst, "_weavepy_file");
        let readline = memo_attr!(inst, "_file_readline");
        let (prefix, whole) = next_pickle(file.as_ref(), &read, readline.as_ref())?;
        if !whole {
            return Ok(prefix);
        }
        let decoded = (self.native.call)(&[
            prefix.clone(),
            Object::Type(cls),
            fix,
            encoding,
            errors,
            Object::None,
            memo,
        ])?;
        Ok(match (&decoded, &prefix) {
            // (With the protocol the stream declared, which the unpickler
            // keeps for `find_class`.)
            (Object::Tuple(t), Object::Bytes(data)) if t.len() == 2 => {
                let proto = match data.as_ref() {
                    [0x80, proto, ..] => i64::from(*proto),
                    _ => 0,
                };
                Object::new_tuple(vec![t[0].clone(), t[1].clone(), Object::Int(proto)])
            }
            _ => prefix,
        })
    }
}

/// How far an opcode's argument reaches, for [`walk`].
enum Arg {
    /// No argument.
    None,
    /// STOP.
    Stop,
    /// That many bytes.
    Fixed(usize),
    /// A little-endian length of that many bytes, then that many bytes.
    Sized(usize),
    /// FRAME: an eight-byte length, then the frame's own instructions.
    Frame,
    /// That many lines of text, each ending in a newline.
    Lines(usize),
    /// Not an instruction.
    Unknown,
}

fn arg(c: u8) -> Arg {
    match c {
        b'.' => Arg::Stop,
        b'('
        | b'0'
        | b'1'
        | b'2'
        | b'N'
        | b'Q'
        | b'R'
        | b']'
        | b')'
        | b'}'
        | b'a'
        | b'b'
        | b'd'
        | b'e'
        | b'l'
        | b'o'
        | b's'
        | b't'
        | b'u'
        | 0x81
        | 0x85..=0x89
        | 0x8f..=0x94
        | 0x97
        | 0x98 => Arg::None,
        // BININT1, BINGET, BINPUT, PROTO, EXT1.
        b'K' | b'h' | b'q' | 0x80 | 0x82 => Arg::Fixed(1),
        // BININT2, EXT2.
        b'M' | 0x83 => Arg::Fixed(2),
        // BININT, LONG_BINGET, LONG_BINPUT, EXT4.
        b'J' | b'j' | b'r' | 0x84 => Arg::Fixed(4),
        // BINFLOAT.
        b'G' => Arg::Fixed(8),
        // SHORT_BINSTRING, SHORT_BINBYTES, SHORT_BINUNICODE, LONG1.
        b'U' | b'C' | 0x8c | 0x8a => Arg::Sized(1),
        // BINSTRING, BINBYTES, BINUNICODE, LONG4.
        b'T' | b'B' | b'X' | 0x8b => Arg::Sized(4),
        // BINUNICODE8, BINBYTES8, BYTEARRAY8.
        0x8d | 0x8e | 0x96 => Arg::Sized(8),
        0x95 => Arg::Frame,
        // INT, LONG, FLOAT, STRING, UNICODE, PUT, GET, PERSID.
        b'I' | b'L' | b'F' | b'S' | b'V' | b'p' | b'g' | b'P' => Arg::Lines(1),
        // GLOBAL, INST.
        b'c' | b'i' => Arg::Lines(2),
        _ => Arg::Unknown,
    }
}

/// Where [`walk`] gets a pickle's bytes: a file's `read` and `readline`,
/// or an in-memory file's buffer.
trait Source {
    /// One `read(n)` appended to `buf`: whether it gave exactly `n` bytes.
    fn take(&mut self, n: usize, buf: &mut Vec<u8>) -> Result<bool, RuntimeError>;
    /// One `readline()` appended to `buf`: whether it gave a whole line.
    fn line(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError>;
    /// Called between instructions with all of `buf` walked: a source
    /// that can see bytes without taking them appends the whole
    /// instructions waiting (see [`span`]), sparing a read for each, and
    /// says whether they end the pickle.
    fn ahead(&mut self, _buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        Ok(false)
    }
}

/// How many of `run`'s leading bytes [`walk`] would take as whole
/// instructions, stopping where it stops: after a STOP or a frame that
/// ends in one (the pickle's end: `true`), and before an instruction
/// `run` doesn't hold all of.
fn span(run: &[u8]) -> (usize, bool) {
    let mut at = 0;
    loop {
        let Some(&c) = run.get(at) else {
            return (at, false);
        };
        let end = match arg(c) {
            Arg::Stop => return (at + 1, true),
            Arg::None => Some(at + 1),
            Arg::Fixed(n) => Some(at + 1 + n),
            shape @ (Arg::Sized(_) | Arg::Frame) => {
                let k = match shape {
                    Arg::Sized(k) => k,
                    _ => 8,
                };
                let Some(field) = run.get(at + 1..at + 1 + k) else {
                    return (at, false);
                };
                let mut size = [0u8; 8];
                size[..k].copy_from_slice(field);
                let end = usize::try_from(u64::from_le_bytes(size))
                    .ok()
                    .and_then(|n| n.checked_add(at + 1 + k));
                match end {
                    Some(end) if matches!(shape, Arg::Frame) => {
                        if end > at + 9 && run.get(end - 1) == Some(&b'.') {
                            return (end, true);
                        }
                        Some(end)
                    }
                    end => end,
                }
            }
            Arg::Lines(count) => {
                let mut end = at + 1;
                for _ in 0..count {
                    match run[end..].iter().position(|&b| b == b'\n') {
                        Some(i) => end += i + 1,
                        None => return (at, false),
                    }
                }
                Some(end)
            }
            Arg::Unknown => return (at, false),
        };
        match end {
            Some(end) if end <= run.len() => at = end,
            _ => return (at, false),
        }
    }
}

/// A file through its bound `read` and (when it has one) `readline`.
struct Reads<'a> {
    read: &'a Object,
    readline: Option<&'a Object>,
}

/// Append a `read` or `readline` result to `buf`: its length.
fn append(chunk: &Object, buf: &mut Vec<u8>) -> Result<usize, RuntimeError> {
    match chunk {
        Object::Bytes(b) => {
            buf.extend_from_slice(b);
            Ok(b.len())
        }
        Object::ByteArray(b) => {
            let b = b.borrow();
            buf.extend_from_slice(&b);
            Ok(b.len())
        }
        other => Err(crate::error::type_error(format!(
            "a bytes-like object is required, not '{}'",
            other.type_name_owned()
        ))),
    }
}

impl Source for Reads<'_> {
    fn take(&mut self, n: usize, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        let n_obj = Object::Int(i64::try_from(n).unwrap_or(i64::MAX));
        let chunk = interp()?.call_object(self.read.clone(), &[n_obj], &[])?;
        Ok(append(&chunk, buf)? == n)
    }

    fn line(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        let Some(readline) = self.readline else {
            return Ok(false);
        };
        let chunk = interp()?.call_object(readline.clone(), &[], &[])?;
        append(&chunk, buf)?;
        Ok(buf.last() == Some(&b'\n'))
    }
}

/// An in-memory file's bytes from `at` on.
struct Buffer<'a> {
    data: &'a [u8],
    at: usize,
}

impl Source for Buffer<'_> {
    fn take(&mut self, n: usize, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        let end = self.at.saturating_add(n).min(self.data.len());
        buf.extend_from_slice(&self.data[self.at..end]);
        let full = end - self.at == n;
        self.at = end;
        Ok(full)
    }

    fn line(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        let rest = &self.data[self.at..];
        let (end, full) = match rest.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (rest.len(), false),
        };
        buf.extend_from_slice(&rest[..end]);
        self.at += end;
        Ok(full)
    }

    fn ahead(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        let (k, done) = span(&self.data[self.at..]);
        buf.extend_from_slice(&self.data[self.at..self.at + k]);
        self.at += k;
        Ok(done)
    }
}

/// An open buffered binary disk file (`open(path, "rb")` itself, nothing
/// patched onto it) through its read-ahead, as its own `read` and
/// `readline` serve small reads, without a call for each; `reads` takes
/// what the read-ahead doesn't serve (a read of half a buffer or more).
struct Ahead<'a> {
    // (Read only where a file has a read-ahead to scan.)
    #[cfg_attr(not(unix), allow(dead_code))]
    file: &'a crate::object::PyFile,
    reads: Reads<'a>,
}

/// The most [`Ahead`] asks of the read-ahead at once: under half of the
/// smallest buffer a stream has.
#[cfg_attr(not(unix), allow(dead_code))]
const AHEAD: usize = 4096;

impl<'a> Ahead<'a> {
    fn new(file: &'a Object, read: &'a Object, readline: Option<&'a Object>) -> Option<Self> {
        let Object::File(f) = file else {
            return None;
        };
        let buffered = matches!(
            f.io_kind.get(),
            IoKind::BufferedReader | IoKind::BufferedRandom
        );
        if !buffered
            || !f.binary
            || !f.readable()
            || f.closed.try_borrow().map_or(true, |c| *c)
            || f.extra_attrs.try_borrow().map_or(true, |a| !a.is_empty())
            || !matches!(&*f.backend.try_borrow().ok()?, FileBackend::Disk(_))
        {
            return None;
        }
        Some(Self {
            file: f,
            reads: Reads { read, readline },
        })
    }
}

impl Source for Ahead<'_> {
    #[cfg(unix)]
    fn take(&mut self, n: usize, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        if n > AHEAD {
            return self.reads.take(n, buf);
        }
        let copied = self.file.readinto_buffered(n, |run| {
            buf.extend_from_slice(run);
            run.len()
        });
        match copied {
            Some(done) => Ok(done? == n),
            None => self.reads.take(n, buf),
        }
    }

    #[cfg(unix)]
    fn line(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        loop {
            // What is waiting, or the one byte that fills the read-ahead:
            // never a read past the bytes this line needs.
            let waiting = self.file.read_ahead.try_borrow().map_or(0, |r| r.pending());
            let mut found = false;
            let copied = self.file.readinto_buffered(waiting.clamp(1, AHEAD), |run| {
                match run.iter().position(|&b| b == b'\n') {
                    Some(i) => {
                        found = true;
                        buf.extend_from_slice(&run[..=i]);
                        i + 1
                    }
                    None => {
                        buf.extend_from_slice(run);
                        run.len()
                    }
                }
            });
            match copied {
                None => return self.reads.line(buf),
                Some(done) => {
                    if done? == 0 {
                        return Ok(false);
                    }
                    if found {
                        return Ok(true);
                    }
                }
            }
        }
    }

    #[cfg(unix)]
    fn ahead(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        let waiting = || self.file.read_ahead.try_borrow().map_or(0, |r| r.pending());
        if waiting() == 0 {
            // (One `read(2)` fills the read-ahead; nothing is taken.)
            if let Some(filled) = self.file.readinto_buffered(1, |_| 0) {
                filled?;
            }
        }
        let n = waiting().min(AHEAD);
        let mut done = false;
        if n != 0 {
            let copied = self.file.readinto_buffered(n, |run| {
                let (k, ends) = span(run);
                done = ends;
                buf.extend_from_slice(&run[..k]);
                k
            });
            if let Some(copied) = copied {
                copied?;
            }
        }
        Ok(done)
    }

    #[cfg(not(unix))]
    fn take(&mut self, n: usize, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        self.reads.take(n, buf)
    }

    #[cfg(not(unix))]
    fn line(&mut self, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
        self.reads.line(buf)
    }
}

/// Take one pickle's bytes from a file without reading past its end, by
/// the stream's own structure: instruction by instruction, each with the
/// argument its opcode says follows, and a frame (protocol 4 on) in one
/// read. `buf` holds what was read already (nothing, or the file's first
/// two bytes), which the walk goes through first. Returns whether the
/// bytes end the pickle (a STOP, or a frame that ends in one); anything
/// else (the file's end, bytes that are no instruction) stops the read
/// where it is, for the pure engine to go on from. A frame that only
/// happens to end in the STOP byte is a truncated pickle to the native
/// engine, which declines it.
fn walk(buf: &mut Vec<u8>, src: &mut dyn Source) -> Result<bool, RuntimeError> {
    // The bytes of `buf` before `at` are walked.
    let mut at = 0;
    // Have `n` bytes from `at` on: whether the file gave them all.
    let need = |buf: &mut Vec<u8>, at: usize, n: usize, src: &mut dyn Source| {
        let Some(end) = at.checked_add(n) else {
            return Ok(false);
        };
        if buf.len() >= end {
            return Ok(true);
        }
        let missing = end - buf.len();
        src.take(missing, buf)
    };
    loop {
        if buf.len() == at {
            if src.ahead(buf)? {
                return Ok(true);
            }
            at = buf.len();
        }
        if !need(buf, at, 1, src)? {
            return Ok(false);
        }
        let c = buf[at];
        at += 1;
        match arg(c) {
            Arg::None => {}
            Arg::Stop => return Ok(true),
            Arg::Fixed(n) => {
                if !need(buf, at, n, src)? {
                    return Ok(false);
                }
                at += n;
            }
            shape @ (Arg::Sized(_) | Arg::Frame) => {
                let k = match shape {
                    Arg::Sized(k) => k,
                    _ => 8,
                };
                if !need(buf, at, k, src)? {
                    return Ok(false);
                }
                let mut size = [0u8; 8];
                size[..k].copy_from_slice(&buf[at..at + k]);
                at += k;
                let Ok(n) = usize::try_from(u64::from_le_bytes(size)) else {
                    return Ok(false);
                };
                // (LONG4's length is signed: a negative one is no pickle.)
                if n > isize::MAX as usize || (c == 0x8b && n > i32::MAX as usize) {
                    return Ok(false);
                }
                if !need(buf, at, n, src)? {
                    return Ok(false);
                }
                at += n;
                if matches!(shape, Arg::Frame) && n != 0 && buf[at - 1] == b'.' {
                    return Ok(true);
                }
            }
            Arg::Lines(count) => {
                for _ in 0..count {
                    let end = match buf[at..].iter().position(|&b| b == b'\n') {
                        Some(i) => at + i + 1,
                        None => {
                            if !src.line(buf)? {
                                return Ok(false);
                            }
                            buf.len()
                        }
                    };
                    at = end;
                }
            }
            Arg::Unknown => return Ok(false),
        }
    }
}

/// [`walk`] through the file's `read` method (and `readline`, for a text
/// instruction): what was read (the first read's own result when it is
/// too short to open a pickle) and whether it ends the pickle.
fn read_pickle(read: &Object, readline: Option<&Object>) -> Result<(Object, bool), RuntimeError> {
    let head = interp()?.call_object(read.clone(), &[Object::Int(2)], &[])?;
    let mut buf = match &head {
        Object::Bytes(h) if h.len() == 2 => h.to_vec(),
        _ => return Ok((head, false)),
    };
    let whole = walk(&mut buf, &mut Reads { read, readline })?;
    Ok((Object::Bytes(SharedSlice::from(buf)), whole))
}

/// [`read_pickle`] for `file` an open `io.BytesIO` itself (no subclass,
/// nothing patched onto it): the same reads, taken from its buffer in
/// one step, its position left where they would leave it. `None` for any
/// other file, untouched.
fn take_pickle(file: &Object) -> Option<(Object, bool)> {
    let Object::File(f) = file else {
        return None;
    };
    if f.io_kind.get() != IoKind::BytesIO
        || f.closed.try_borrow().map_or(true, |c| *c)
        || f.extra_attrs.try_borrow().map_or(true, |a| !a.is_empty())
    {
        return None;
    }
    let mut backend = f.backend.try_borrow_mut().ok()?;
    let FileBackend::MemBytes { data, pos } = &mut *backend else {
        return None;
    };
    let data = data.try_borrow().ok()?;
    let mut src = Buffer {
        data: &data,
        at: (*pos).min(data.len()),
    };
    let mut buf = Vec::new();
    let whole = walk(&mut buf, &mut src).ok()?;
    // (A position past the end stays there, as a read leaves it.)
    if !buf.is_empty() {
        *pos = src.at;
    }
    Some((Object::Bytes(SharedSlice::from(buf)), whole))
}

/// The next pickle of an unpickler's or `load`'s file: from the file's
/// buffer when it is a plain `io.BytesIO` (`file`, if known), from its
/// read-ahead when it is a buffered disk file, else through `read` and
/// `readline`.
fn next_pickle(
    file: Option<&Object>,
    read: &Object,
    readline: Option<&Object>,
) -> Result<(Object, bool), RuntimeError> {
    if let Some(taken) = file.and_then(take_pickle) {
        return Ok(taken);
    }
    if let Some(mut ahead) = file.and_then(|file| Ahead::new(file, read, readline)) {
        let mut buf = Vec::new();
        let whole = walk(&mut buf, &mut ahead)?;
        return Ok((Object::Bytes(SharedSlice::from(buf)), whole));
    }
    read_pickle(read, readline)
}

/// `_pickle.dump` (`loads` false) or `_pickle.load` as a built-in
/// function (see `super::make_front`): a call the native `try_dumps` /
/// `try_loads` (`native`, made for the accelerator class `cls`) encodes
/// or decodes runs no Python frame beyond the file's own `write` or
/// `read`. One whose arguments it can't read runs `full` (the Python
/// function, which reports them); one the engine declines runs `rest`:
/// for `dump`, the same signature without the native attempt; for
/// `load`, `rest(file, prefix, fix_imports, encoding, errors)` with the
/// bytes already taken from the file. `aux` writes a pickle too long
/// for one `write` (`_write_encoded(write, data)`).
pub(super) struct FileFront {
    pub(super) loads: bool,
    pub(super) ascii: Object,
    pub(super) strict: Object,
    pub(super) native: Rc<BuiltinFn>,
    pub(super) cls: Weak<TypeObject>,
    pub(super) full: Weak<PyFunction>,
    pub(super) rest: Weak<PyFunction>,
    pub(super) aux: Option<Weak<PyFunction>>,
}

impl FileFront {
    pub(super) fn call(
        &self,
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Result<Object, RuntimeError> {
        let Some(cls) = self.cls.upgrade() else {
            return fall_back(&self.full, args, kwargs);
        };
        if self.loads {
            self.load(args, kwargs, cls)
        } else {
            self.dump(args, kwargs, cls)
        }
    }

    /// `dump(obj, file, protocol=None, *, fix_imports=True,
    /// buffer_callback=None)`.
    fn dump(
        &self,
        args: &[Object],
        kwargs: &[(String, Object)],
        cls: Rc<TypeObject>,
    ) -> Result<Object, RuntimeError> {
        let (obj, file, mut protocol) = match args {
            [obj, file] => (obj, file, None),
            [obj, file, protocol] => (obj, file, Some(protocol.clone())),
            _ => return fall_back(&self.full, args, kwargs),
        };
        let mut fix_imports = Object::Bool(true);
        for (name, value) in kwargs {
            match name.as_str() {
                "protocol" if protocol.is_none() => protocol = Some(value.clone()),
                "fix_imports" if matches!(value, Object::Bool(_)) => fix_imports = value.clone(),
                "buffer_callback" if matches!(value, Object::None) => {}
                _ => return fall_back(&self.full, args, kwargs),
            }
        }
        // (A file without `write` is the pickler's to report.)
        let Ok(write) = interp()?.load_attr_public(file, "write") else {
            return fall_back(&self.full, args, kwargs);
        };
        let encoded = (self.native.call)(&[
            obj.clone(),
            Object::Type(cls),
            protocol.unwrap_or(Object::None),
            fix_imports,
            Object::None,
        ])?;
        let Object::Bytes(data) = &encoded else {
            return fall_back(&self.rest, args, kwargs);
        };
        // (A stream below protocol 4 has no frames to write one by one.)
        if data.len() <= WHOLE_WRITE || data.get(1).is_some_and(|proto| *proto < 4) {
            interp()?.call_object(write, &[encoded], &[])?;
        } else {
            let aux = self
                .aux
                .as_ref()
                .and_then(Weak::upgrade)
                .ok_or_else(|| crate::error::type_error("the pickle module was torn down"))?;
            interp()?.call_object(Object::Function(aux), &[write, encoded], &[])?;
        }
        Ok(Object::None)
    }

    /// `load(file, *, fix_imports=True, encoding="ASCII", errors="strict",
    /// buffers=None)`.
    fn load(
        &self,
        args: &[Object],
        kwargs: &[(String, Object)],
        cls: Rc<TypeObject>,
    ) -> Result<Object, RuntimeError> {
        let [file] = args else {
            return fall_back(&self.full, args, kwargs);
        };
        let mut fix_imports = Object::Bool(true);
        let mut encoding = self.ascii.clone();
        let mut errors = self.strict.clone();
        for (name, value) in kwargs {
            match (name.as_str(), value) {
                ("fix_imports", Object::Bool(_)) => fix_imports = value.clone(),
                ("encoding", Object::Str(_)) => encoding = value.clone(),
                ("errors", Object::Str(_)) => errors = value.clone(),
                ("buffers", Object::None) => {}
                _ => return fall_back(&self.full, args, kwargs),
            }
        }
        // (A file without `read` and `readline` is the unpickler's to
        // report.)
        let Ok(read) = interp()?.load_attr_public(file, "read") else {
            return fall_back(&self.full, args, kwargs);
        };
        let Ok(readline) = interp()?.load_attr_public(file, "readline") else {
            return fall_back(&self.full, args, kwargs);
        };
        let (prefix, whole) = next_pickle(Some(file), &read, Some(&readline))?;
        if whole {
            let decoded = (self.native.call)(&[
                prefix.clone(),
                Object::Type(cls),
                fix_imports.clone(),
                encoding.clone(),
                errors.clone(),
                Object::None,
            ])?;
            if let Object::Tuple(t) = &decoded {
                if t.len() == 1 {
                    return Ok(t[0].clone());
                }
            }
        }
        fall_back(
            &self.rest,
            &[file.clone(), prefix, fix_imports, encoding, errors],
            &[],
        )
    }
}

fn fall_back(
    f: &Weak<PyFunction>,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    let f = f
        .upgrade()
        .ok_or_else(|| crate::error::type_error("the pickle module was torn down"))?;
    interp()?.call_object(Object::Function(f), args, kwargs)
}
