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

/// `make_lane(kind, native, cls, hooks)`: `try_dump(pickler, obj)` (`kind`
/// "dump") or `try_load(unpickler)` ("load") over the native `try_dumps` /
/// `try_loads` (`native`) made for the accelerator class `cls`. `hooks`
/// names what a subclass of the pickler class must leave alone for the
/// engine to stand in for its `dump`.
pub(super) fn make_lane(args: &[Object]) -> Result<Object, RuntimeError> {
    let [Object::Str(kind), Object::Builtin(native), Object::Type(cls), Object::Tuple(hooks)] =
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
        for c in mro.iter() {
            if Rc::ptr_eq(c, cls) {
                self.approved.set(key.0);
                self.approved_version.set(key.1);
                return true;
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
        false
    }

    /// `pickler.dump(obj)`'s bytes and the objects it memoized, in memo
    /// order, for a pickler as its constructor left it: an empty memo, no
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
            inst.attr_get_str("memo"),
            inst.attr_get_str("fast"),
            inst.attr_get_str("_buffer_callback"),
            inst.attr_get_str("proto"),
        );
        let (Some(Object::Dict(memo)), Some(fast), Some(Object::None), Some(proto)) = state else {
            return Ok(Object::None);
        };
        let empty = memo.try_borrow().is_ok_and(|m| m.is_empty());
        if !empty
            || !matches!(fast, Object::Int(0) | Object::Bool(false))
            || !matches!(proto, Object::Int(_))
            || inst.attr_get_str("_file_write").is_none()
            || inst.attr_get_str("persistent_id").is_some()
            || inst.attr_get_str("reducer_override").is_some()
        {
            return Ok(Object::None);
        }
        let table = match inst.attr_get_str("dispatch_table") {
            None => Object::None,
            Some(table @ Object::Dict(_)) => table,
            Some(_) => return Ok(Object::None),
        };
        (self.native.call)(&[
            obj.clone(),
            Object::Type(cls),
            proto,
            Object::Bool(true),
            Object::None,
            Object::Bool(true),
            table,
        ])
    }

    /// `unpickler.load()` for an unpickler of exactly the accelerator
    /// class as its constructor left it (an empty memo, no out-of-band
    /// buffers, no instance hooks): `(value, memo, protocol)` when the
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
        let empty = match inst.attr_get_str("_weavepy_memo") {
            Some(Object::Dict(d)) => d.try_borrow().is_ok_and(|d| d.is_empty()),
            Some(Object::List(l)) => l.try_borrow().is_ok_and(|l| l.is_empty()),
            _ => false,
        };
        let state = (
            inst.attr_get_str("_file_read"),
            inst.attr_get_str("_buffers"),
            inst.attr_get_str("fix_imports"),
            inst.attr_get_str("encoding"),
            inst.attr_get_str("errors"),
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
        if !empty
            || inst.attr_get_str("persistent_load").is_some()
            || inst.attr_get_str("find_class").is_some()
        {
            return Ok(Object::None);
        }
        let file = inst.attr_get_str("_weavepy_file");
        let (prefix, whole) = next_pickle(file.as_ref(), &read)?;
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
            Object::Bool(true),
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

/// Whether reading past opcode `c`, which takes no argument, stays inside
/// the pickle.
fn argless(c: u8) -> bool {
    matches!(
        c,
        b'(' | b'0'
            | b'1'
            | b'2'
            | b'N'
            | b'R'
            | b']'
            | b')'
            | b'}'
            | b'a'
            | b'b'
            | b'e'
            | b's'
            | b't'
            | b'u'
            | 0x81
            | 0x85..=0x89
            | 0x8f..=0x94
    )
}

/// One `read(n)` of a file, appended to `buf`: whether it gave exactly `n`
/// bytes.
fn read_into(read: &Object, n: usize, buf: &mut Vec<u8>) -> Result<bool, RuntimeError> {
    let n_obj = Object::Int(i64::try_from(n).unwrap_or(i64::MAX));
    let chunk = interp()?.call_object(read.clone(), &[n_obj], &[])?;
    match &chunk {
        Object::Bytes(b) => {
            buf.extend_from_slice(b);
            Ok(b.len() == n)
        }
        Object::ByteArray(b) => {
            let b = b.borrow();
            buf.extend_from_slice(&b);
            Ok(b.len() == n)
        }
        other => Err(crate::error::type_error(format!(
            "a bytes-like object is required, not '{}'",
            other.type_name()
        ))),
    }
}

/// Take a protocol 4 or 5 pickle's bytes from a file without reading past
/// its end, by the stream's own structure: the frames, a large bytes-like
/// object's header and payload between them, and the few opcodes the
/// pickler leaves outside a frame. `take(n, buf)` is one `read(n)`
/// appended to `buf` (see [`read_into`]), which holds the two-byte
/// header already. Returns whether the bytes end the pickle (a frame
/// that ends in STOP, or a bare STOP); anything else stops the read where
/// it is, for the pure engine to go on from. A frame that only happens to
/// end in the STOP byte is a truncated pickle to the native engine, which
/// declines it.
fn walk(
    buf: &mut Vec<u8>,
    take: &mut dyn FnMut(usize, &mut Vec<u8>) -> Result<bool, RuntimeError>,
) -> Result<bool, RuntimeError> {
    loop {
        if !take(1, buf)? {
            return Ok(false);
        }
        let c = buf[buf.len() - 1];
        let k = match c {
            // FRAME; BINBYTES8, BINUNICODE8, BYTEARRAY8.
            0x95 | 0x8e | 0x8d | 0x96 => 8,
            // STOP.
            0x2e => return Ok(true),
            // BININT1.
            0x4b => {
                if !take(1, buf)? {
                    return Ok(false);
                }
                continue;
            }
            // BINBYTES, BINUNICODE.
            0x42 | 0x58 => 4,
            c if argless(c) => continue,
            _ => return Ok(false),
        };
        if !take(k, buf)? {
            return Ok(false);
        }
        let mut size = [0u8; 8];
        size[..k].copy_from_slice(&buf[buf.len() - k..]);
        let Ok(n) = usize::try_from(u64::from_le_bytes(size)) else {
            return Ok(false);
        };
        if n > isize::MAX as usize {
            return Ok(false);
        }
        if !take(n, buf)? {
            return Ok(false);
        }
        if c == 0x95 && n != 0 && buf[buf.len() - 1] == 0x2e {
            return Ok(true);
        }
    }
}

/// Whether `head`, a file's first two bytes, opens a pickle the native
/// engine decodes (protocol 4 or 5).
fn framed(head: &[u8]) -> bool {
    head.len() == 2 && head[0] == 0x80 && head[1] >= 4
}

/// [`walk`] through the file's `read` method: what was read (the first
/// read's own result when it opens no such pickle) and whether it ends
/// the pickle.
fn read_pickle(read: &Object) -> Result<(Object, bool), RuntimeError> {
    let head = interp()?.call_object(read.clone(), &[Object::Int(2)], &[])?;
    let mut buf = match &head {
        Object::Bytes(h) if framed(h) => h.to_vec(),
        _ => return Ok((head, false)),
    };
    let whole = walk(&mut buf, &mut |n, buf| read_into(read, n, buf))?;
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
    let mut at = (*pos).min(data.len());
    let mut take = |n: usize, buf: &mut Vec<u8>| {
        let end = at.saturating_add(n).min(data.len());
        buf.extend_from_slice(&data[at..end]);
        let full = end - at == n;
        at = end;
        Ok(full)
    };
    let mut buf = Vec::new();
    let whole = match take(2, &mut buf) {
        Ok(_) if framed(&buf) => walk(&mut buf, &mut take).ok()?,
        _ => false,
    };
    // (A position past the end stays there, as a read leaves it.)
    if !buf.is_empty() {
        *pos = at;
    }
    Some((Object::Bytes(SharedSlice::from(buf)), whole))
}

/// The next pickle of an unpickler's or `load`'s file: from the file's
/// buffer when it is a plain `io.BytesIO` (`file`, if known), else
/// through `read`.
fn next_pickle(file: Option<&Object>, read: &Object) -> Result<(Object, bool), RuntimeError> {
    match file.and_then(take_pickle) {
        Some(taken) => Ok(taken),
        None => read_pickle(read),
    }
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
        if data.len() <= WHOLE_WRITE {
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
        if interp()?.load_attr_public(file, "readline").is_err() {
            return fall_back(&self.full, args, kwargs);
        }
        let (prefix, whole) = next_pickle(Some(file), &read)?;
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
