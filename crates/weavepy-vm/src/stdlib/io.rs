//! The `io` built-in module.
//!
//! Ships in-memory text and byte streams plus a path-based `open()`
//! that mirrors the top-level builtin. Real file objects live in
//! [`crate::object::PyFile`]; this module just exposes the factory
//! callables that wrap them.

use crate::shared_value::{SharedSlice, SharedStr};
use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, FileBackend, Object, PyFile, PyModule};

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("io"),
        );
        d.insert(
            DictKey(Object::from_static("__package__")),
            Object::from_static(""),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Core tools for working with streams."),
        );
        d.insert(
            DictKey(Object::from_static("DEFAULT_BUFFER_SIZE")),
            Object::Int(crate::object::DEFAULT_BUFFER_SIZE as i64),
        );
        d.insert(DictKey(Object::from_static("SEEK_SET")), Object::Int(0));
        d.insert(DictKey(Object::from_static("SEEK_CUR")), Object::Int(1));
        d.insert(DictKey(Object::from_static("SEEK_END")), Object::Int(2));
        // `io.BlockingIOError` is the builtin exception re-exported (CPython
        // lists it first in `io.__all__`); `test_io` reads it at import time.
        d.insert(
            DictKey(Object::from_static("BlockingIOError")),
            Object::Type(
                crate::builtin_types::builtin_types()
                    .blocking_io_error
                    .clone(),
            ),
        );
        d.insert(
            DictKey(Object::from_static("text_encoding")),
            builtin("text_encoding", io_text_encoding),
        );
        // `io.open` is the canonical `open()`; `tempfile` and friends call
        // `io.open(...)` (often aliased `import io as _io`) with keyword
        // arguments. Share the `_io` implementation so both module faces
        // behave identically.
        d.insert(
            DictKey(Object::from_static("open")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "open",
                binds_instance: false,
                call: crate::plain_args::call("open", crate::stdlib::io_full::io_open),
                call_kw: Some(crate::plain_args::call_kw(
                    "open",
                    crate::stdlib::io_full::io_open_kw,
                )),
            })),
        );
        // `io.open_code(path)` forces binary mode (`open(path, 'rb')`) so
        // `runpy`/`pkgutil.read_code` can read a `.pyc`'s raw magic header.
        d.insert(
            DictKey(Object::from_static("open_code")),
            Object::Builtin(Rc::new(BuiltinFn {
                name: "open_code",
                binds_instance: false,
                call: crate::plain_args::call("open_code", crate::stdlib::io_full::io_open_code),
                call_kw: Some(crate::plain_args::call_kw(
                    "open_code",
                    crate::stdlib::io_full::io_open_code_kw,
                )),
            })),
        );
        // CPython's `io.__all__`; consumers (and `test_io`) read it directly.
        d.insert(
            DictKey(Object::from_static("__all__")),
            Object::new_list(
                [
                    "BlockingIOError",
                    "open",
                    "open_code",
                    "IOBase",
                    "RawIOBase",
                    "FileIO",
                    "BytesIO",
                    "StringIO",
                    "BufferedIOBase",
                    "BufferedReader",
                    "BufferedWriter",
                    "BufferedRWPair",
                    "BufferedRandom",
                    "TextIOBase",
                    "TextIOWrapper",
                    "UnsupportedOperation",
                    "SEEK_SET",
                    "SEEK_CUR",
                    "SEEK_END",
                    "DEFAULT_BUFFER_SIZE",
                    "IncrementalNewlineDecoder",
                    "text_encoding",
                ]
                .into_iter()
                .map(Object::from_static)
                .collect(),
            ),
        );
        // RFC 0023/0038 — the real IOBase hierarchy with working mixin
        // methods (`__enter__`/`__exit__`/`__iter__`/`__next__`/
        // `writelines`/…) so Python subclasses (the `gzip`/`bz2`/`lzma`
        // wrappers, user `io.RawIOBase`/`BufferedIOBase` subclasses, the
        // `_compression` reader) inherit a usable stream protocol.
        let fam = build_iobase_family();
        for (name, cls) in [
            ("IOBase", &fam.iobase),
            ("RawIOBase", &fam.raw),
            ("BufferedIOBase", &fam.buffered),
            ("TextIOBase", &fam.text),
            ("FileIO", &fam.fileio),
        ] {
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Type(cls.clone()),
            );
        }
        // `BytesIO`/`StringIO` are real subclassable types backed by a
        // native in-memory file (MRO: BytesIO → BufferedIOBase → IOBase →
        // object, StringIO → TextIOBase → IOBase → object), so the stdlib
        // and tests can `class C(io.BytesIO)`. Exported from the memoised
        // family so they are the same objects `class_of` reports for a native
        // `io.BytesIO()`/`io.StringIO()` (`type(io.BytesIO()) is io.BytesIO`).
        d.insert(
            DictKey(Object::from_static("BytesIO")),
            Object::Type(fam.bytes_io.clone()),
        );
        d.insert(
            DictKey(Object::from_static("StringIO")),
            Object::Type(fam.string_io.clone()),
        );
        d.insert(
            DictKey(Object::from_static("IncrementalNewlineDecoder")),
            Object::Type(make_incremental_newline_decoder()),
        );
        // `io.UnsupportedOperation` is a real exception inheriting both
        // `OSError` and `ValueError` (CPython), so `except OSError`/
        // `except ValueError` catch it and it never escapes the test runner.
        d.insert(
            DictKey(Object::from_static("UnsupportedOperation")),
            Object::Type(unsupported_operation_class()),
        );
        // Functional buffered wrappers: a thin buffering layer over a raw
        // binary stream (e.g. `io.BufferedWriter(io.BytesIO())`). `.raw`
        // re-exposes the wrapped stream; read/write/seek delegate through.
        // `BufferedReader`/`BufferedWriter`/`BufferedRandom` come from the
        // memoised family (shared with `class_of`); only `BufferedRWPair`
        // (which no native `Object::File` maps to) is minted here.
        let buffered_rw_pair = make_buffered("BufferedRWPair", fam.buffered.clone());
        set_type_module(&buffered_rw_pair, "_io");
        for (name, cls) in [
            ("BufferedReader", fam.buffered_reader.clone()),
            ("BufferedWriter", fam.buffered_writer.clone()),
            ("BufferedRandom", fam.buffered_random.clone()),
            ("BufferedRWPair", buffered_rw_pair),
        ] {
            d.insert(DictKey(Object::from_static(name)), Object::Type(cls));
        }
        // A functional `TextIOWrapper`: a text layer over a binary buffer
        // (e.g. `io.TextIOWrapper(io.BytesIO())`). `write` encodes through to
        // the wrapped buffer; `.buffer` exposes it again. Shared with
        // `class_of` (`type(open(p,'r')) is io.TextIOWrapper`).
        d.insert(
            DictKey(Object::from_static("TextIOWrapper")),
            Object::Type(fam.text_io_wrapper.clone()),
        );
    }
    Rc::new(PyModule {
        name: "io".to_owned(),
        filename: None,
        dict,
    })
}

fn builtin(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    }))
}

/// `io.text_encoding(encoding, stacklevel=2)` — return a usable encoding
/// name. CPython (PEP 597 / bpo-47000) returns the sentinel `"locale"` for a
/// `None` argument unless UTF-8 mode is active, in which case it returns
/// `"utf-8"`. The `"locale"` sentinel is resolved by the text layer through
/// `resolve_locale_encoding` (→ the host locale encoding). `tempfile` and many
/// stdlib call sites pass the result straight through to `TextIOWrapper`.
///
/// When the argument is `None` and `-X warn_default_encoding` is active, this
/// also emits an `EncodingWarning`, exactly like the C `_io.text_encoding`
/// (`PyErr_WarnEx(PyExc_EncodingWarning, …, stacklevel)`). The `stacklevel`
/// (second positional argument, default `2`) is forwarded so a wrapper such as
/// `pathlib.Path.read_text` attributes the warning to *its* caller's line
/// (`test_io.test_check_encoding_warning`).
pub(crate) fn io_text_encoding(args: &[Object]) -> Result<Object, RuntimeError> {
    match args.first() {
        None | Some(Object::None) => {
            let stacklevel = match args.get(1) {
                Some(Object::Int(n)) => *n,
                _ => 2,
            };
            if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
                // SAFETY: published by the enclosing VM frame on this thread;
                // the GIL keeps the pointer exclusive.
                let interp = unsafe { &mut *ptr };
                interp.warn_encoding_default_from_builtin(stacklevel)?;
            }
            if crate::vm_singletons::utf8_mode() {
                Ok(Object::from_static("utf-8"))
            } else {
                Ok(Object::from_static("locale"))
            }
        }
        Some(Object::Str(s)) => Ok(Object::Str(s.clone())),
        Some(_) => Err(type_error("text_encoding() argument must be str or None")),
    }
}

// ---------------------------------------------------------------------------
// TextIOWrapper — a text layer over a binary buffer.
//
// `io.TextIOWrapper(buffer, encoding=None, errors=None, newline=None, ...)`
// wraps a binary stream (e.g. `io.BytesIO`) and presents a text interface:
// `write(str)` encodes through to the buffer, `read()` decodes back, and
// `.buffer` re-exposes the wrapped stream. We store the buffer + codec
// settings on the instance `__dict__` so the methods (Rust builtins) can
// recover them from `self`.
// ---------------------------------------------------------------------------

/// Wrap an io-class unbound-method body so a *native* stream receiver
/// (`Object::File` — the collapsed stream `open()` returns, whose
/// `type(f)` still reports this class) delegates to the equivalent
/// native file method. CPython code calls these unbound —
/// `contextlib.ExitStack.enter_context(file)` binds `type(cm).__exit__`
/// and later invokes it as `__exit__(cm, *exc)` (test_regrtest's worker
/// stdout-file cleanup) — so the class-dict methods must accept the
/// native stream, not only Python-level wrapper instances. Sentinel
/// dispatch names (leading `.`, e.g. `.file_writelines`) need the
/// interpreter loop and fall through to the class body instead.
fn file_delegating(
    name: &'static str,
    body: fn(&[Object]) -> Result<Object, RuntimeError>,
) -> impl Fn(&[Object]) -> Result<Object, RuntimeError> + Send + Sync {
    move |args: &[Object]| {
        if let Some(recv @ Object::File(_)) = args.first() {
            if let Some(Object::Builtin(native)) = crate::builtins::lookup_method(recv, name) {
                if !native.name.starts_with('.') {
                    return (native.call)(args);
                }
            }
        }
        body(args)
    }
}

pub(crate) fn make_text_io_wrapper(
    base: Rc<crate::types::TypeObject>,
) -> Rc<crate::types::TypeObject> {
    use crate::types::{TypeFlags, TypeObject};
    let mut dict = DictData::default();
    let mut method = |name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>| {
        dict.insert(
            DictKey(Object::from_static(name)),
            Object::Builtin(Rc::new(BuiltinFn {
                name,
                binds_instance: true,
                call: Box::new(file_delegating(name, body)),
                call_kw: None,
            })),
        );
    };
    method("write", tw_write);
    method("writelines", iobase_writelines);
    method("read", tw_read);
    method("readline", tw_readline);
    method("readlines", iobase_readlines);
    method("flush", tw_flush);
    method("close", tw_close);
    method("seek", tw_seek);
    method("tell", tw_tell);
    method("truncate", tw_truncate);
    method("fileno", tw_fileno);
    method("isatty", tw_false);
    method("readable", tw_readable);
    method("writable", tw_writable);
    method("seekable", tw_seekable);
    method("detach", tw_detach);
    method("__iter__", tw_iter);
    method("__next__", tw_next);
    method("__enter__", tw_enter);
    method("__exit__", tw_exit);
    method("__repr__", tw_repr);
    method("__del__", tw_del);
    // `reconfigure(*, encoding, errors, newline, line_buffering, write_through)`
    // is keyword-only in CPython — register with a `call_kw` so the kwargs form
    // (`reconfigure(newline='')`, `reconfigure(encoding='utf-8')`) works.
    dict.insert(
        DictKey(Object::from_static("reconfigure")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "reconfigure",
            binds_instance: true,
            call: crate::plain_args::call("reconfigure", tw_reconfigure),
            call_kw: Some(crate::plain_args::call_kw("reconfigure", tw_reconfigure_kw)),
        })),
    );
    // `__new__` only allocates (CPython `textiowrapper_new`); `__init__` binds
    // the buffer. Keeping them separate lets `tp.__new__(tp)` yield an
    // uninitialized object whose methods raise `ValueError`
    // (`test_uninitialized`) instead of eagerly requiring `buffer`.
    dict.insert(
        DictKey(Object::from_static("__new__")),
        Object::StaticMethod(crate::object::MethodWrapper::new(Object::Builtin(Rc::new(
            BuiltinFn {
                name: "TextIOWrapper.__new__",
                binds_instance: false,
                call: Box::new(bw_new),
                call_kw: Some(Box::new(|args, _kw| bw_new(args))),
            },
        )))),
    );
    // `__init__` needs keyword arguments (encoding=, errors=, newline=, …).
    dict.insert(
        DictKey(Object::from_static("__init__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__init__",
            binds_instance: true,
            call: crate::plain_args::call("__init__", |args| tw_init(args, &[])),
            call_kw: Some(crate::plain_args::call_kw("__init__", tw_init)),
        })),
    );
    let ty = TypeObject::new_with_flags(
        "TextIOWrapper",
        vec![base],
        dict,
        TypeFlags {
            is_exception: false,
            is_builtin: true,
        },
    )
    .expect("TextIOWrapper type");
    install_delegating_closed(&ty, tw_closed);
    // `TextIOWrapper.buffer` is a read-only getset in CPython
    // (`textiowrapper_buffer`), so `txt.buffer = b` raises `AttributeError`
    // (`test_readonly_attributes`); reading it after `detach()` raises
    // `ValueError` (`CHECK_ATTACHED`).
    install_delegating_attr(&ty, "buffer", "The underlying buffer", tw_buffer_get);
    install_delegating_attr(&ty, "name", "Name of the underlying stream", tw_name);
    ty
}

/// `TextIOWrapper.buffer` getter — returns the wrapped buffer, raising
/// `ValueError` once detached. Installed read-only so assignment is rejected.
fn tw_buffer_get(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    tw_field(&inst, TwHot::Buffer).ok_or_else(|| value_error("underlying buffer has been detached"))
}

/// `TextIOWrapper.name` getter — delegates to the wrapped buffer's `name`
/// (CPython's `textiowrapper_name_get`), raising `AttributeError` when neither
/// the wrapper nor the buffer carries one.
fn tw_name(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    let buffer = tw_field(&inst, TwHot::Buffer)
        .ok_or_else(|| crate::error::attribute_error("'name'".to_owned()))?;
    py_get_attr(&buffer, "name")
}

/// Whether `o` is a bare descriptor/callable object — used to filter the
/// attribute-lookup leak where an in-memory stream returns its type's unbound
/// `name`/`mode` property object instead of raising `AttributeError`.
fn is_descriptor_object(o: &Object) -> bool {
    matches!(
        o,
        Object::Property(_)
            | Object::Function(_)
            | Object::Builtin(_)
            | Object::ClassMethod(_)
            | Object::StaticMethod(_)
            | Object::SlotDescriptor(_)
            | Object::BoundMethod(_)
    )
}

// ---------------------------------------------------------------------------
// BytesIO / StringIO — real, subclassable in-memory streams.
//
// A direct `io.BytesIO()` returns the native `Object::File` fast path the
// rest of the VM understands (`BufferedReader` wrapping, `TextIOWrapper`
// targets, `matches!(x, Object::File(_))` sites). A *subclass* instance
// (`class UnseekableIO(io.BytesIO)`, the `gzip`/`test_io` idiom) is a real
// `PyInstance` whose `native` payload is that file, so every inherited
// stream method (read/write/seek/getvalue/…) operates on the live buffer
// via `crate::builtins::file_self`, while user overrides win through the
// MRO. This is what lets the stdlib subclass `io.BytesIO` at all.
// ---------------------------------------------------------------------------

/// Construct the backing in-memory `PyFile` for a `BytesIO`, reading the
/// optional initial buffer from positionals/`initial_bytes=`.
fn bytesio_file(args: &[Object], kwargs: &[(String, Object)]) -> Result<Rc<PyFile>, RuntimeError> {
    // `initial_bytes` is the only keyword `BytesIO(...)` accepts
    // (test_memoryio.test_issue5449: `BytesIO(buf, foo=None)` → TypeError).
    if let Some((k, _)) = kwargs.iter().find(|(k, _)| k != "initial_bytes") {
        return Err(type_error(format!(
            "'{k}' is an invalid keyword argument for BytesIO()"
        )));
    }
    let initial = args
        .get(1)
        .cloned()
        .or_else(|| kw_get(kwargs, "initial_bytes"));
    let seed = match &initial {
        Some(Object::Bytes(b)) => Some(b.clone()),
        _ => None,
    };
    let data = match initial {
        Some(Object::Bytes(b)) => b.to_vec(),
        Some(Object::ByteArray(b)) => b.borrow().clone(),
        // CPython's `BytesIO(initial_bytes=None)` is explicitly allowed and
        // means "start empty" (the C arg is `O` with a NULL default that the
        // init treats as no data) — `test_tarfile`'s filter helper relies on
        // `io.BytesIO(None)`.
        Some(Object::None) | None => Vec::new(),
        // Anything else goes through the full buffer protocol —
        // `array.array` and PEP 688 `__buffer__` exporters are accepted
        // (test_memoryio.test_bytes_array).
        Some(o) => crate::builtins::bytes_argview(&o).map_err(|_| {
            type_error(format!(
                "a bytes-like object is required, not '{}'",
                o.type_name_owned()
            ))
        })?,
    };
    let f = PyFile::new(
        "<bytes>",
        "rb+",
        FileBackend::MemBytes {
            data: Rc::new(crate::sync::RefCell::new(data)),
            pos: 0,
        },
    );
    f.no_name.set(true);
    if let Some(b) = seed {
        f.mem_seed(b);
    }
    Ok(Rc::new(f))
}

/// Construct the backing in-memory `PyFile` for a `StringIO`, reading the
/// optional initial value from positionals/`initial_value=`.
/// Parse and validate `StringIO`'s `newline=` argument (positional index 2 of
/// the `(cls/self, initial_value, newline)` layout, or keyword). Returns
/// `Ok(None)` for Python `None` (universal mode) and `Ok(Some(nl))` for one of
/// the four legal explicit values; an absent argument is the `'\n'` default.
fn stringio_newline_arg(
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Option<String>, RuntimeError> {
    let arg = args.get(2).cloned().or_else(|| kw_get(kwargs, "newline"));
    match arg.as_ref().map(crate::plain_args::plain) {
        None => Ok(Some("\n".to_owned())),
        Some(Object::None) => Ok(None),
        Some(Object::Str(s)) => {
            let v = s.to_string();
            if !matches!(v.as_str(), "" | "\n" | "\r" | "\r\n") {
                return Err(crate::error::value_error(format!(
                    "illegal newline value: '{}'",
                    v.escape_default()
                )));
            }
            Ok(Some(v))
        }
        Some(o) => Err(type_error(format!(
            "newline must be str or None, not {}",
            o.type_name_owned()
        ))),
    }
}

/// The write-time newline translation `StringIO` applies to incoming text
/// (CPython `_io.StringIO.write`): universal mode (`newline=None`) collapses
/// `\r\n`/`\r` to `\n`; `'\r'`/`'\r\n'` rewrite `\n`; `''`/`'\n'` pass through.
/// The buffer therefore always stores the *translated* text, which is exactly
/// what `read`/`getvalue` return.
fn stringio_translate(data: String, newline: Option<&str>) -> String {
    match newline {
        None if data.as_bytes().contains(&b'\r') => data.replace("\r\n", "\n").replace('\r', "\n"),
        Some("\r") => data.replace('\n', "\r"),
        Some("\r\n") => data.replace('\n', "\r\n"),
        _ => data,
    }
}

fn stringio_file(args: &[Object], kwargs: &[(String, Object)]) -> Result<Rc<PyFile>, RuntimeError> {
    // Keyword surface mirrors CPython's `StringIO(initial_value, newline)`.
    if let Some((k, _)) = kwargs
        .iter()
        .find(|(k, _)| k != "initial_value" && k != "newline")
    {
        return Err(type_error(format!(
            "'{k}' is an invalid keyword argument for StringIO()"
        )));
    }
    let newline = stringio_newline_arg(args, kwargs)?;
    let initial = args
        .get(1)
        .cloned()
        .or_else(|| kw_get(kwargs, "initial_value"));
    let mut has_surrogates = false;
    let data = match initial.as_ref().map(crate::plain_args::plain) {
        Some(Object::Str(s)) => s.to_string(),
        // A surrogate-bearing initial value is stored bridged (lone surrogates
        // → PUA window) so it round-trips through `getvalue`/`read`.
        Some(Object::WStr(cps)) => {
            has_surrogates = true;
            crate::builtins::bridge_encode_cps(&cps)
        }
        Some(Object::None) | None => String::new(),
        Some(_) => return Err(type_error("initial_value must be str or None, not int")),
    };
    // The initial value takes the same write-path translation as `write()`
    // (CPython routes it through `self.write(initial_value)`).
    let data = stringio_translate(data, newline.as_deref());
    let f = PyFile::new(
        "<string>",
        "r+",
        FileBackend::MemText {
            data: data.into(),
            pos: 0,
        },
    );
    f.set_newline(newline.as_deref());
    f.no_name.set(true);
    f.mem_bridged.set(has_surrogates);
    Ok(Rc::new(f))
}

fn kw_get(kwargs: &[(String, Object)], name: &str) -> Option<Object> {
    kwargs
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

/// `BytesIO.__new__(cls, initial_bytes=b'')` — native `File` for the base
/// type, a `native`-wrapping instance for a subclass.
///
/// CPython's `bytesio_new` *ignores* its arguments (the optional initial buffer
/// is consumed by `bytesio_init`). We honour the initial buffer here only for
/// the canonical `io.BytesIO(...)`, whose native-`File` return never runs
/// `__init__`; a *subclass* gets an empty buffer and its (possibly inherited)
/// `__init__` fills it. That way a subclass with a custom `__init__` taking
/// unrelated arguments — e.g. test_pathlib's `DummyPathIO(files, path)` — is
/// never handed those as bogus "initial bytes".
fn bytesio_new(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let cls = match args.first() {
        Some(Object::Type(t)) => t.clone(),
        _ => return Err(type_error("BytesIO.__new__(X): X is not a type object")),
    };
    let file = if cls.flags.is_builtin {
        bytesio_file(args, kwargs)?
    } else {
        empty_mem_file(
            "<bytes>",
            "rb+",
            FileBackend::MemBytes {
                data: Rc::new(crate::sync::RefCell::new(Vec::new())),
                pos: 0,
            },
        )
    };
    file.set_io_kind(crate::object::IoKind::BytesIO);
    Ok(wrap_memory_stream(&cls, file))
}

/// `StringIO.__new__(cls, initial_value='', newline='\n')`. See `bytesio_new`
/// for why subclasses get an empty buffer here.
fn stringio_new(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let cls = match args.first() {
        Some(Object::Type(t)) => t.clone(),
        _ => return Err(type_error("StringIO.__new__(X): X is not a type object")),
    };
    let file = if cls.flags.is_builtin {
        stringio_file(args, kwargs)?
    } else {
        let f = empty_mem_file(
            "<string>",
            "r+",
            FileBackend::MemText {
                data: crate::text_buf::TextBuf::default(),
                pos: 0,
            },
        );
        // The `'\n'` default means *no* translation; `stringio_init` (run
        // next, with the real arguments) overrides it when `newline=` given.
        f.set_newline(Some("\n"));
        f
    };
    file.set_io_kind(crate::object::IoKind::StringIO);
    Ok(wrap_memory_stream(&cls, file))
}

/// Validate a `FileIO` mode string (CPython `_io.FileIO` rules) and return the
/// equivalent binary mode for the `open()` machinery. `FileIO` is always
/// binary: exactly one of `r`/`w`/`x`/`a` is required, at most one `+`, and a
/// `b` is accepted (and implied). Anything else — including `t` — is a
/// `ValueError`, so `argparse.FileType('b')('-x')` raises like CPython.
fn normalize_fileio_mode(mode: &str) -> Result<String, RuntimeError> {
    let mut rwxa = 0u32;
    let mut plus = 0u32;
    let mut base = 'r';
    for ch in mode.chars() {
        match ch {
            'r' | 'w' | 'x' | 'a' => {
                rwxa += 1;
                base = ch;
            }
            '+' => plus += 1,
            'b' => {}
            _ => return Err(crate::error::value_error(format!("invalid mode: '{mode}'"))),
        }
    }
    if rwxa != 1 || plus > 1 {
        return Err(crate::error::value_error(
            "Must have exactly one of create/read/write/append mode and at most one plus",
        ));
    }
    let mut out = String::with_capacity(3);
    out.push(base);
    if plus == 1 {
        out.push('+');
    }
    out.push('b');
    Ok(out)
}

/// `FileIO.__new__(cls, file, mode='r', closefd=True, opener=None)` — the raw,
/// always-binary file layer. WeavePy represents it with the same native
/// `Object::File` that `open()` returns, so the `(fd, mode)` form the stdlib's
/// pipe/socket code and `test_io` rely on (`io.FileIO(fd, "w")`) works and its
/// `close()` releases the descriptor.
fn fileio_new(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let cls = match args.first() {
        Some(Object::Type(t)) => t.clone(),
        _ => return Err(type_error("FileIO.__new__(X): X is not a type object")),
    };
    let file = args
        .get(1)
        .cloned()
        .or_else(|| kw_get(kwargs, "file"))
        .ok_or_else(|| type_error("FileIO() missing required argument 'file' (pos 1)"))?;
    let mode = match args.get(2).cloned().or_else(|| kw_get(kwargs, "mode")) {
        None | Some(Object::None) => "rb".to_string(),
        Some(Object::Str(s)) => s.to_string(),
        Some(o) => {
            return Err(type_error(format!(
                "FileIO() argument 'mode' must be str, not {}",
                o.type_name_owned()
            )))
        }
    };
    let closefd = match args.get(3).cloned().or_else(|| kw_get(kwargs, "closefd")) {
        None | Some(Object::None) => true,
        Some(Object::Bool(b)) => b,
        Some(Object::Int(n)) => n != 0,
        Some(_) => true,
    };
    let opener = args
        .get(4)
        .cloned()
        .or_else(|| kw_get(kwargs, "opener"))
        .filter(|o| !matches!(o, Object::None));
    let binmode = normalize_fileio_mode(&mode)?;
    let is_fd = matches!(file, Object::Int(_) | Object::Bool(_));
    if !closefd && !is_fd {
        return Err(crate::error::value_error(
            "Cannot use closefd=False with file name",
        ));
    }
    let raw = fileio_open_raw(&file, &binmode, opener.as_ref())?;
    match raw {
        Object::File(f) => {
            f.closefd.set(closefd);
            // `io.FileIO` is the raw, unbuffered layer (a `RawIOBase`).
            f.set_io_kind(crate::object::IoKind::Raw);
            // A subclass instance repr()s with its own class name (CPython
            // prints `Py_TYPE(self)->tp_name`; test_fileio
            // `test_subclass_repr`).
            if !cls.flags.is_builtin {
                *f.repr_class.borrow_mut() = Some(cls.name.clone());
            }
            Ok(wrap_memory_stream(&cls, f))
        }
        other => Ok(other),
    }
}

/// Open the raw descriptor for a `FileIO` from `(file, binmode, opener)` —
/// shared by `FileIO.__new__` and the in-place `FileIO.__init__`. With an
/// `opener` it calls `opener(file, flags) -> fd` and adopts the fd; otherwise
/// it opens the path/fd directly through the builtin `open`.
fn fileio_open_raw(
    file: &Object,
    binmode: &str,
    opener: Option<&Object>,
) -> Result<Object, RuntimeError> {
    match opener {
        Some(opener) => {
            // CPython calls `opener(file, flags)` → fd, then adopts that fd.
            let ptr = crate::vm_singletons::current_interpreter_ptr()
                .ok_or_else(|| crate::error::runtime_error("FileIO: no running interpreter"))?;
            // SAFETY: published by an enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            let globals = interp.builtins_dict();
            let flags = fileio_open_flags(binmode);
            let fd = interp.call_object_with_globals(
                opener,
                &[file.clone(), Object::Int(flags)],
                &[],
                &globals,
            )?;
            crate::builtins::b_open(&[fd, Object::from_str(binmode)])
        }
        None => crate::builtins::b_open(&[file.clone(), Object::from_str(binmode)]),
    }
}

/// `FileIO.__init__(file, mode='r', closefd=True, opener=None)` — CPython's
/// raw file constructor may be *re-run* on a live object to re-point it at a
/// new descriptor (`test_io.test_fileio_closefd`). We open the replacement
/// stream and transplant its descriptor into the existing instance, releasing
/// the old fd per the instance's current `closefd`.
fn fileio_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let f = match args.first() {
        Some(Object::File(f)) => f.clone(),
        Some(Object::Instance(i)) => match i.native.get() {
            Some(Object::File(f)) => f.clone(),
            _ => return Err(type_error("FileIO.__init__() requires a FileIO instance")),
        },
        _ => return Err(type_error("FileIO.__init__() requires a FileIO instance")),
    };
    let file = args
        .get(1)
        .cloned()
        .or_else(|| kw_get(kwargs, "file"))
        .ok_or_else(|| type_error("FileIO() missing required argument 'file' (pos 1)"))?;
    let mode = match args.get(2).cloned().or_else(|| kw_get(kwargs, "mode")) {
        None | Some(Object::None) => "rb".to_string(),
        Some(Object::Str(s)) => s.to_string(),
        Some(o) => {
            return Err(type_error(format!(
                "FileIO() argument 'mode' must be str, not {}",
                o.type_name_owned()
            )))
        }
    };
    let closefd = match args.get(3).cloned().or_else(|| kw_get(kwargs, "closefd")) {
        None | Some(Object::None) => true,
        Some(Object::Bool(b)) => b,
        Some(Object::Int(n)) => n != 0,
        Some(_) => true,
    };
    let opener = args
        .get(4)
        .cloned()
        .or_else(|| kw_get(kwargs, "opener"))
        .filter(|o| !matches!(o, Object::None));
    let binmode = normalize_fileio_mode(&mode)?;
    let is_fd = matches!(file, Object::Int(_) | Object::Bool(_));
    if !closefd && !is_fd {
        return Err(crate::error::value_error(
            "Cannot use closefd=False with file name",
        ));
    }
    // `__new__` already opened this very descriptor for a subclass
    // construction (`TestSubclass(fd)`): `__init__` runs right after with the
    // same fd. Re-opening would adopt the fd a second time and the re-init
    // would close it from under the fresh backend — skip the reopen and just
    // apply the ownership flag.
    let same_fd = match &file {
        Object::Int(n) => f.fileno() == Some(*n) && !f.is_closed(),
        Object::Bool(b) => f.fileno() == Some(i64::from(*b)) && !f.is_closed(),
        _ => false,
    };
    if !same_fd {
        let raw = fileio_open_raw(&file, &binmode, opener.as_ref())?;
        let new_pf = match raw {
            Object::File(nf) => nf,
            _ => return Err(type_error("FileIO.__init__(): could not open file")),
        };
        // Steal the freshly-opened descriptor out of the temporary `PyFile`
        // (so its drop won't close the fd) and move it into the existing
        // instance.
        let new_backend = std::mem::replace(
            &mut *new_pf.backend.borrow_mut(),
            crate::object::FileBackend::MemBytes {
                data: Rc::new(RefCell::new(Vec::new())),
                pos: 0,
            },
        );
        f.reinit_fileio(new_backend, closefd);
    } else {
        f.closefd.set(closefd);
    }
    f.set_io_kind(crate::object::IoKind::Raw);
    // CPython's `_io_FileIO___init___impl` finishes with
    // `PyObject_SetAttr(self, 'name', nameobj)` — a *virtual* assignment, so
    // a subclass `__setattr__` runs and may veto the construction. On
    // failure a caller-owned descriptor (the fd form) must NOT be closed
    // (test_fileio `testUnclosedFDOnException`); a path-opened fd is ours and
    // is released. Only subclass instances need the dispatch — the base
    // `Object::File` serves `name` natively.
    if let Some(self_obj @ Object::Instance(_)) = args.first() {
        let ptr = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| crate::error::runtime_error("FileIO: no running interpreter"))?;
        // SAFETY: published by an enclosing VM frame on this thread.
        let interp = unsafe { &mut *ptr };
        if let Err(e) = interp.store_attr_public(self_obj, "name", file.clone()) {
            let fd_form = matches!(file, Object::Int(_) | Object::Bool(_));
            if fd_form {
                f.closefd.set(false);
            }
            f.close();
            return Err(e);
        }
    }
    Ok(Object::None)
}

/// `os.open` flag bits for a normalized binary `FileIO` mode — only used to
/// hand a plausible `flags` value to a user `opener` callback. Delegates to the
/// shared host-platform builder so the bits match the `os.O_*` constants.
fn fileio_open_flags(mode: &str) -> i64 {
    crate::stdlib::os::open_flags_for_mode(mode)
}

/// `FileIO.__enter__` — return self after CPython's closed check (a closed
/// raw file refuses to enter a `with` block).
fn fileio_enter(args: &[Object]) -> Result<Object, RuntimeError> {
    let f = crate::builtins::file_self(args)?;
    crate::builtins::file_check_open(&f)?;
    args.first()
        .cloned()
        .ok_or_else(|| type_error("expected stream receiver"))
}

/// Install `FileIO.__new__` so `io.FileIO(name|fd, mode, closefd, opener)` is
/// constructible (CPython's raw file). Done once, on the shared type.
///
/// The native method suite is installed alongside (CPython's `FileIO` defines
/// its own `close`/`read`/`seek`/… rather than inheriting the `IOBase`
/// mixins). Without them a *subclass* instance resolved `close` to
/// `IOBase.close`, which only flips the mixin's closed flag — the real
/// descriptor stayed open (`with TestSubclass(fn): ...` leaked the fd).
fn install_fileio_ctor(ty: &Rc<crate::types::TypeObject>) {
    use crate::object::MethodWrapper;
    {
        let mut dict = ty.dict.borrow_mut();
        let mut method = |n: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>| {
            dict.insert(
                DictKey(Object::from_static(n)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: n,
                    binds_instance: true,
                    call: crate::plain_args::call(n, body),
                    call_kw: None,
                })),
            );
        };
        method("read", crate::builtins::file_read);
        method("readall", crate::builtins::file_readall);
        method("readline", crate::builtins::file_readline);
        method("readlines", crate::builtins::file_readlines);
        method("readinto", crate::builtins::file_readinto);
        method("write", crate::builtins::file_write);
        method("writelines", crate::builtins::file_writelines);
        method("seek", crate::builtins::file_seek);
        method("tell", crate::builtins::file_tell);
        method("truncate", crate::builtins::file_truncate);
        method("flush", crate::builtins::file_flush);
        method("close", crate::builtins::file_close);
        method("readable", crate::builtins::file_readable);
        method("writable", crate::builtins::file_writable);
        method("seekable", crate::builtins::file_seekable);
        method("isatty", crate::builtins::file_isatty);
        method("fileno", crate::builtins::file_fileno);
        method("__next__", crate::builtins::file_next);
        method("__iter__", mem_return_self);
        method("__enter__", fileio_enter);
        method("__exit__", crate::builtins::file_exit);
    }
    ty.dict.borrow_mut().insert(
        DictKey(Object::from_static("__new__")),
        Object::StaticMethod(MethodWrapper::new(Object::Builtin(Rc::new(BuiltinFn {
            name: "FileIO.__new__",
            binds_instance: false,
            call: Box::new(|a| fileio_new(a, &[])),
            call_kw: Some(Box::new(fileio_new)),
        })))),
    );
    // CPython's `FileIO.__init__` is callable again on a live object to
    // re-point it at a new descriptor (`test_io.test_fileio_closefd`); install
    // it so the call doesn't fall through to `object.__init__` (which rejects
    // the `file`/`closefd` arguments).
    ty.dict.borrow_mut().insert(
        DictKey(Object::from_static("__init__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "FileIO.__init__",
            binds_instance: true,
            call: Box::new(|a| fileio_init(a, &[])),
            call_kw: Some(Box::new(fileio_init)),
        })),
    );
}

/// An empty in-memory backing file for a memory-stream *subclass* (the base
/// type's buffer is built directly in `__new__`).
fn empty_mem_file(name: &'static str, mode: &'static str, backend: FileBackend) -> Rc<PyFile> {
    let f = PyFile::new(name, mode, backend);
    f.no_name.set(true);
    Rc::new(f)
}

/// `BytesIO.__init__(self, initial_bytes=b'')` — fill the (empty) backing
/// buffer of a freshly-`__new__`'d stream and rewind to position 0. A no-op
/// when no initial buffer is supplied (the `super().__init__()` chain in
/// custom subclass `__init__`s).
fn bytesio_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let initial = args
        .get(1)
        .cloned()
        .or_else(|| kw_get(kwargs, "initial_bytes"));
    let initial = match initial.as_ref().map(crate::plain_args::plain) {
        None | Some(Object::None) => return Ok(Object::None),
        Some(o) => o,
    };
    let is_bytes_like = matches!(initial, Object::Bytes(_) | Object::ByteArray(_))
        || initial.as_bytes_view().is_some()
        // PEP 688 `__buffer__` exporters (`array.array`, …) are bytes-like;
        // the `file_write` below extracts the actual bytes.
        || crate::instance_method(&initial, "__buffer__").is_some();
    if !is_bytes_like {
        return Err(type_error(format!(
            "a bytes-like object is required, not '{}'",
            initial.type_name_owned()
        )));
    }
    let me = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("BytesIO.__init__ requires a stream"))?;
    // Re-`__init__` resets the stream before writing the new value
    // (CPython `bytesio_init` zeroes `string_size`/`pos` first;
    // test_memoryio.test_init re-inits a filled stream).
    if let Ok(f) = crate::builtins::file_self(args) {
        if let FileBackend::MemBytes { data, pos } = &mut *f.backend.borrow_mut() {
            crate::object::bytearray_check_resizable(data)?;
            f.mem_changed();
            data.borrow_mut().clear();
            *pos = 0;
        }
    }
    crate::builtins::file_write(&[me.clone(), initial])?;
    crate::builtins::file_seek(&[me, Object::Int(0)])?;
    Ok(Object::None)
}

/// `StringIO.__init__(self, initial_value='', newline='\n')`. See
/// `bytesio_init`; the `newline=` policy is installed on the backing text
/// file *before* the initial value is written, so the write applies the
/// right translation.
fn stringio_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let newline = stringio_newline_arg(args, kwargs)?;
    if let Ok(f) = crate::builtins::file_self(args) {
        f.set_newline(newline.as_deref());
    }
    let initial = args
        .get(1)
        .cloned()
        .or_else(|| kw_get(kwargs, "initial_value"));
    let initial = match initial.as_ref().map(crate::plain_args::plain) {
        None | Some(Object::None) => return Ok(Object::None),
        Some(s @ Object::Str(_)) => s,
        Some(o) => {
            return Err(type_error(format!(
                "initial_value must be str or None, not {}",
                o.type_name_owned()
            )))
        }
    };
    let me = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("StringIO.__init__ requires a stream"))?;
    // Same reset-then-fill discipline as `bytesio_init`.
    if let Ok(f) = crate::builtins::file_self(args) {
        if let FileBackend::MemText { data, pos } = &mut *f.backend.borrow_mut() {
            data.clear();
            *pos = 0;
        }
    }
    crate::builtins::file_write(&[me.clone(), initial])?;
    crate::builtins::file_seek(&[me, Object::Int(0)])?;
    Ok(Object::None)
}

/// Return the native `File` directly for the canonical built-in type, or a
/// `PyInstance` carrying it as `native` for a user subclass.
fn wrap_memory_stream(cls: &Rc<crate::types::TypeObject>, file: Rc<PyFile>) -> Object {
    if cls.flags.is_builtin {
        Object::File(file)
    } else {
        let inst = Object::Instance(Rc::new(crate::types::PyInstance::with_native(
            cls.clone(),
            Object::File(file),
        )));
        // (Its attributes may lead back to it.)
        crate::gc_trace::track(&inst);
        inst
    }
}

/// `__enter__` / `__iter__` for a memory stream subclass: return `self`
/// (CPython returns the stream itself, preserving the subclass identity —
/// the native `file_*` helpers would otherwise hand back a bare `File`).
fn mem_return_self(args: &[Object]) -> Result<Object, RuntimeError> {
    args.first()
        .cloned()
        .ok_or_else(|| type_error("expected stream receiver"))
}

/// Install a `closed` property whose getter reads the native backing
/// file (shadowing the IOBase `_iobase_closed`-flag property via MRO).
fn install_mem_closed_property(ty: &Rc<crate::types::TypeObject>) {
    fn closed_get(args: &[Object]) -> Result<Object, RuntimeError> {
        match crate::builtins::file_self(args) {
            Ok(f) => Ok(Object::Bool(*f.closed.borrow())),
            Err(_) => Ok(Object::Bool(false)),
        }
    }
    let prop = Object::Property(Rc::new(crate::object::PyProperty::new(
        Object::Builtin(Rc::new(BuiltinFn {
            name: "closed",
            binds_instance: true,
            call: crate::plain_args::call("closed", closed_get),
            call_kw: None,
        })),
        Object::None,
        Object::None,
        Object::from_static("True if the stream is closed"),
    )));
    crate::descr_registry::register(
        &prop,
        crate::descr_registry::DescrKind::GetSet,
        ty.clone(),
        "closed",
        None,
    );
    ty.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static("closed")), prop);
}

/// Install a read-only property `attr` whose getter is `getter`. Used for the
/// stream attributes (`closed`/`name`/`mode`) that CPython's `Buffered*` /
/// `TextIOWrapper` expose by delegating to the wrapped stream.
fn install_delegating_attr(
    ty: &Rc<crate::types::TypeObject>,
    attr: &'static str,
    doc: &'static str,
    getter: fn(&[Object]) -> Result<Object, RuntimeError>,
) {
    let prop = Object::Property(Rc::new(crate::object::PyProperty::new(
        Object::Builtin(Rc::new(BuiltinFn {
            name: attr,
            binds_instance: true,
            call: crate::plain_args::call(attr, getter),
            call_kw: None,
        })),
        Object::None,
        Object::None,
        Object::from_static(doc),
    )));
    crate::descr_registry::register(
        &prop,
        crate::descr_registry::DescrKind::GetSet,
        ty.clone(),
        attr,
        None,
    );
    ty.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static(attr)), prop);
}

/// Install a `closed` property whose getter is `getter` (delegates to the
/// wrapped raw/buffer stream for the `Buffered*`/`TextIOWrapper` types,
/// which CPython exposes as `closed`).
fn install_delegating_closed(
    ty: &Rc<crate::types::TypeObject>,
    getter: fn(&[Object]) -> Result<Object, RuntimeError>,
) {
    install_delegating_attr(ty, "closed", "True if the stream is closed", getter);
}

/// `Buffered*.closed` — delegates to the wrapped raw stream (CPython
/// `buffered_closed_get` reads `self.raw.closed`). `BufferedRWPair.closed`
/// reads `self.writer.closed` instead (`test_writer_close_error_on_close`).
fn bw_closed(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let target = if bw_typename(&inst) == "BufferedRWPair" {
        bw_writer_target(&inst)
    } else {
        bw_target(&inst)
    };
    match target {
        Ok(RawTarget::Native(raw)) => Ok(Object::Bool(*raw.closed.borrow())),
        // (`IOBase`'s own flag: see `py_closed`. Any other `closed` gives
        // its own value back, a bool or not.)
        Ok(RawTarget::Py(raw)) if py_closed_is_plain(&raw) => Ok(Object::Bool(py_closed(&raw)?)),
        Ok(RawTarget::Py(raw)) => py_get_attr(&raw, "closed"),
        Err(_) => Ok(Object::Bool(true)),
    }
}

/// `TextIOWrapper.closed` — delegates to the wrapped buffer's `closed`.
fn tw_closed(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    match tw_field(&inst, TwHot::Buffer) {
        Some(buf) => py_get_attr(&buf, "closed"),
        None => Ok(Object::Bool(true)),
    }
}

/// CPython's `CHECK_INITIALIZED`: a `TextIOWrapper` produced by `__new__`
/// without a following `__init__` has no `encoding` recorded, and every I/O
/// method (and `repr`) raises `ValueError("I/O operation on uninitialized
/// object")` (`test_io.test_uninitialized`). A *detached* wrapper keeps its
/// `encoding` (only `buffer` is removed), so this guard does not fire for it.
fn tw_require_init(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    if !matches!(tw_field(inst, TwHot::Init), Some(Object::Bool(true))) {
        return Err(value_error("I/O operation on uninitialized object"));
    }
    Ok(())
}

/// Invoke `self.flush()` *virtually* so a monkeypatched instance-level `flush`
/// runs (CPython's `IOBase.close` calls `self.flush()` through the type slot).
/// `test_io.test_flush_error_on_close` assigns `txt.flush = bad_flush` and
/// expects `close()` to run it and re-raise its `OSError`.
fn tw_virtual_flush(me: &Object) -> Result<Object, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| crate::error::runtime_error("no running interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    let flush_fn = interp.load_attr_public(me, "flush")?;
    interp.call_object(flush_fn, &[], &[])
}

/// CPython's `_checkReadable`: `TextIOWrapper.read*` first asserts the wrapped
/// buffer is readable, raising `io.UnsupportedOperation` (an `OSError`) if not
/// (`test_io.test_unreadable`).
fn tw_check_readable(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    let readable = match tw_buffer_target(inst) {
        Ok(RawTarget::Native(file)) => file.readable(),
        Ok(RawTarget::Py(buffer)) => {
            matches!(py_call(&buffer, "readable", &[]), Ok(Object::Bool(true)))
        }
        Err(_) => false,
    };
    if !readable {
        return Err(unsupported_op("not readable"));
    }
    Ok(())
}

/// Raise `ValueError` if the text layer (or its wrapped buffer) is closed —
/// CPython's `CHECK_CLOSED` / `CHECK_INITIALIZED` guard on read/write methods.
fn tw_check_open(inst: &crate::types::PyInstance, _what: &str) -> Result<(), RuntimeError> {
    let closed = match tw_field(inst, TwHot::Buffer) {
        Some(buf) => {
            !stream_open(&buf)
                && py_get_attr(&buf, "closed")
                    .map(|c| c.is_truthy())
                    .unwrap_or(false)
        }
        None => return Err(value_error("underlying buffer has been detached")),
    };
    if closed {
        return Err(value_error("I/O operation on closed file."));
    }
    Ok(())
}

/// Build a subclassable in-memory stream type (`BytesIO`/`StringIO`).
#[allow(clippy::type_complexity)]
fn make_memory_stream(
    name: &'static str,
    base: Rc<crate::types::TypeObject>,
    new_fn: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
    new_name: &'static str,
    init_fn: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
    init_name: &'static str,
) -> Rc<crate::types::TypeObject> {
    use crate::object::MethodWrapper;
    use crate::types::{TypeFlags, TypeObject};
    let mut dict = DictData::default();
    let mut method = |n: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>| {
        dict.insert(
            DictKey(Object::from_static(n)),
            Object::Builtin(Rc::new(BuiltinFn {
                name: n,
                binds_instance: true,
                call: crate::plain_args::call(n, body),
                call_kw: None,
            })),
        );
    };
    method("read", crate::builtins::file_read);
    method("read1", crate::builtins::file_read1);
    method("readline", crate::builtins::file_readline);
    method("readlines", crate::builtins::file_readlines);
    method("readinto", crate::builtins::file_readinto);
    method("readinto1", crate::builtins::file_readinto);
    method("write", crate::builtins::file_write);
    method("writelines", crate::builtins::file_writelines);
    method("seek", crate::builtins::file_seek);
    method("tell", crate::builtins::file_tell);
    method("truncate", crate::builtins::file_truncate);
    method("flush", crate::builtins::file_flush);
    method("close", crate::builtins::file_close);
    method("getvalue", crate::builtins::file_getvalue);
    // `getbuffer()` is a binary-stream method only — `StringIO` lacks it.
    if name == "BytesIO" {
        method("getbuffer", crate::builtins::file_getbuffer);
    }
    method("readable", crate::builtins::file_readable);
    method("writable", crate::builtins::file_writable);
    method("seekable", crate::builtins::file_seekable);
    method("isatty", crate::builtins::file_isatty);
    method("fileno", crate::builtins::file_fileno);
    method("__next__", crate::builtins::file_next);
    method("__iter__", mem_return_self);
    method("__enter__", mem_return_self);
    method("__exit__", crate::builtins::file_exit);
    // Pickling/copy support, inherited by user subclasses. A subclass instance
    // reduces through `object.__reduce_ex__`'s `__newobj__` path (which calls
    // `cls.__new__(cls)`, not `__init__`, so a subclass whose `__init__` takes
    // required args — test_memoryio's `PickleTestMemIO` — still round-trips):
    // it calls these `__getstate__`/`__setstate__` hooks to capture/restore the
    // buffer, position, newline, and instance `__dict__`.
    method("__getstate__", crate::builtins::file_getstate_mem);
    method("__setstate__", crate::builtins::file_setstate_mem);
    dict.insert(
        DictKey(Object::from_static("__new__")),
        Object::StaticMethod(MethodWrapper::new(Object::Builtin(Rc::new(BuiltinFn {
            name: new_name,
            binds_instance: false,
            call: Box::new(move |a| new_fn(a, &[])),
            call_kw: Some(Box::new(new_fn)),
        })))),
    );
    // A real `__init__` (CPython `bytesio_init`/`stringio_init`): `__new__`
    // ignores the initial buffer for subclasses, so `__init__` is what applies
    // it — both for `class C(BytesIO): pass; C(b'x')` (inherited) and for the
    // base type's own `super().__init__()` chains.
    dict.insert(
        DictKey(Object::from_static("__init__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: init_name,
            binds_instance: true,
            call: Box::new(move |a| init_fn(a, &[])),
            call_kw: Some(Box::new(init_fn)),
        })),
    );
    let ty = TypeObject::new_with_flags(
        name,
        vec![base],
        dict,
        TypeFlags {
            is_exception: false,
            is_builtin: true,
        },
    )
    .expect("memory stream type");
    install_mem_closed_property(&ty);
    ty
}

// ===========================================================================
// IncrementalNewlineDecoder — CPython's `_io.IncrementalNewlineDecoder`.
//
// A faithful native port of `_pyio.IncrementalNewlineDecoder`: it wraps an
// underlying incremental decoder (or `None`, for direct `str` input) and
// performs universal-newline translation, carrying a pending lone `\r` across
// `decode()` calls so a `\r\n` split over a buffer boundary still collapses to
// one `\n`. `test_io`'s `CIncrementalNewlineDecoderTest` exercises
// `decode`/`getstate`/`setstate`/`reset`/`newlines` against this directly, and
// `TextIOWrapper` uses the same algorithm internally.
// ===========================================================================

const IND_LF: i64 = 1;
const IND_CR: i64 = 2;
const IND_CRLF: i64 = 4;

fn ind_self(args: &[Object]) -> Result<Rc<crate::types::PyInstance>, RuntimeError> {
    match args.first() {
        Some(Object::Instance(i)) => Ok(i.clone()),
        _ => Err(type_error(
            "unbound method IncrementalNewlineDecoder requires an instance",
        )),
    }
}

/// Methods raise `ValueError` on an instance produced by a bare `__new__`
/// without a following `__init__` (CPython `test_uninitialized`).
fn ind_check_init(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    if matches!(tw_get(inst, "_ind_init"), Some(Object::Bool(true))) {
        Ok(())
    } else {
        Err(value_error(
            "IncrementalNewlineDecoder.__init__() not called",
        ))
    }
}

/// Decompose a 2-tuple `(buffer, flag)`; anything else is a `TypeError`
/// (`decoder.setstate(42)` must raise, per `test_newline_decoder`).
fn ind_tuple2(obj: &Object) -> Result<(Object, Object), RuntimeError> {
    match obj {
        Object::Tuple(items) if items.len() == 2 => Ok((items[0].clone(), items[1].clone())),
        _ => Err(type_error("a tuple of length 2 is required")),
    }
}

fn ind_newlines_value(seennl: i64) -> Object {
    let s = |x| Object::from_static(x);
    let pair = |a, b| Object::new_tuple_array([Object::from_static(a), Object::from_static(b)]);
    match seennl {
        x if x == IND_LF => s("\n"),
        x if x == IND_CR => s("\r"),
        x if x == IND_CR | IND_LF => pair("\r", "\n"),
        x if x == IND_CRLF => s("\r\n"),
        x if x == IND_LF | IND_CRLF => pair("\n", "\r\n"),
        x if x == IND_CR | IND_CRLF => pair("\r", "\r\n"),
        x if x == IND_CR | IND_LF | IND_CRLF => Object::new_tuple_array([
            Object::from_static("\r"),
            Object::from_static("\n"),
            Object::from_static("\r\n"),
        ]),
        _ => Object::None,
    }
}

fn ind_new(args: &[Object]) -> Result<Object, RuntimeError> {
    let cls = match args.first() {
        Some(Object::Type(t)) => t.clone(),
        _ => {
            return Err(type_error(
                "IncrementalNewlineDecoder.__new__(X): X is not a type object",
            ))
        }
    };
    let inst = Object::Instance(Rc::new(crate::types::PyInstance::new(cls)));
    crate::gc_trace::track(&inst);
    Ok(inst)
}

fn ind_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let inst = ind_self(args)?;
    let positional = &args[1..];
    let kw = |name: &str| {
        kwargs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let decoder = positional
        .first()
        .cloned()
        .or_else(|| kw("decoder"))
        .ok_or_else(|| {
            type_error("IncrementalNewlineDecoder() missing required argument 'decoder' (pos 1)")
        })?;
    let translate = positional
        .get(1)
        .cloned()
        .or_else(|| kw("translate"))
        .ok_or_else(|| {
            type_error("IncrementalNewlineDecoder() missing required argument 'translate' (pos 2)")
        })?;
    let errors = positional
        .get(2)
        .cloned()
        .or_else(|| kw("errors"))
        .unwrap_or_else(|| Object::from_static("strict"));
    let errors_s = match errors {
        Object::Str(s) => s.to_string(),
        Object::None => "strict".to_owned(),
        other => {
            return Err(type_error(format!(
                "errors must be str, not {}",
                other.type_name_owned()
            )))
        }
    };
    tw_set(&inst, "_ind_decoder", decoder);
    tw_set(&inst, "_ind_translate", Object::Bool(translate.is_truthy()));
    tw_set(&inst, "_ind_errors", Object::from_str(errors_s));
    tw_set(&inst, "_ind_seennl", Object::Int(0));
    tw_set(&inst, "_ind_pendingcr", Object::Bool(false));
    tw_set(&inst, "_ind_init", Object::Bool(true));
    Ok(Object::None)
}

fn ind_decode(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let inst = ind_self(args)?;
    ind_check_init(&inst)?;
    let input = args
        .get(1)
        .cloned()
        .ok_or_else(|| type_error("decode() missing 1 required positional argument: 'input'"))?;
    let final_ = kwargs
        .iter()
        .find(|(k, _)| k == "final")
        .map(|(_, v)| v.is_truthy())
        .or_else(|| args.get(2).map(|v| v.is_truthy()))
        .unwrap_or(false);
    let decoder = tw_get(&inst, "_ind_decoder").unwrap_or(Object::None);
    // With no underlying decoder the input is already text; otherwise route it
    // through the wrapped incremental decoder (passing `final` positionally,
    // matching `codecs.IncrementalDecoder.decode(input, final=False)`).
    let mut output = if matches!(decoder, Object::None) {
        match input {
            Object::Str(s) => s.to_string(),
            other => {
                return Err(type_error(format!(
                    "decode() argument must be str when no decoder is set, not {}",
                    other.type_name_owned()
                )))
            }
        }
    } else {
        match py_call(&decoder, "decode", &[input, Object::Bool(final_)])? {
            Object::Str(s) => s.to_string(),
            other => {
                return Err(type_error(format!(
                    "decoder.decode() should return str, not {}",
                    other.type_name_owned()
                )))
            }
        }
    };
    let pendingcr = matches!(tw_get(&inst, "_ind_pendingcr"), Some(Object::Bool(true)));
    if pendingcr && (!output.is_empty() || final_) {
        output.insert(0, '\r');
        tw_set(&inst, "_ind_pendingcr", Object::Bool(false));
    }
    // Retain a trailing `\r` (not final) so the next pass can see a `\r\n`
    // straddling the boundary as a unit.
    if !final_ && output.ends_with('\r') {
        output.pop();
        tw_set(&inst, "_ind_pendingcr", Object::Bool(true));
    }
    let crlf = output.matches("\r\n").count() as i64;
    let cr = output.matches('\r').count() as i64 - crlf;
    let lf = output.matches('\n').count() as i64 - crlf;
    let mut seennl = match tw_get(&inst, "_ind_seennl") {
        Some(Object::Int(n)) => n,
        _ => 0,
    };
    if lf != 0 {
        seennl |= IND_LF;
    }
    if cr != 0 {
        seennl |= IND_CR;
    }
    if crlf != 0 {
        seennl |= IND_CRLF;
    }
    tw_set(&inst, "_ind_seennl", Object::Int(seennl));
    if matches!(tw_get(&inst, "_ind_translate"), Some(Object::Bool(true))) {
        if crlf != 0 {
            output = output.replace("\r\n", "\n");
        }
        if cr != 0 {
            output = output.replace('\r', "\n");
        }
    }
    Ok(Object::from_str(output))
}

fn ind_getstate(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = ind_self(args)?;
    ind_check_init(&inst)?;
    let decoder = tw_get(&inst, "_ind_decoder").unwrap_or(Object::None);
    let (buf, flag) = if matches!(decoder, Object::None) {
        (Object::Bytes(SharedSlice::from(&b""[..])), 0i64)
    } else {
        let st = py_call(&decoder, "getstate", &[])?;
        let (b, f) = ind_tuple2(&st)?;
        let f = match f {
            Object::Int(n) => n,
            other => {
                return Err(type_error(format!(
                    "getstate() flag should be int, not {}",
                    other.type_name_owned()
                )))
            }
        };
        (b, f)
    };
    let mut flag = flag << 1;
    if matches!(tw_get(&inst, "_ind_pendingcr"), Some(Object::Bool(true))) {
        flag |= 1;
    }
    Ok(Object::new_tuple_array([buf, Object::Int(flag)]))
}

fn ind_setstate(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = ind_self(args)?;
    ind_check_init(&inst)?;
    let state = args
        .get(1)
        .ok_or_else(|| type_error("setstate() missing 1 required positional argument: 'state'"))?;
    let (buf, flag) = ind_tuple2(state)?;
    let flag = match flag {
        Object::Int(n) => n,
        other => {
            return Err(type_error(format!(
                "setstate() flag should be int, not {}",
                other.type_name_owned()
            )))
        }
    };
    tw_set(&inst, "_ind_pendingcr", Object::Bool(flag & 1 != 0));
    let decoder = tw_get(&inst, "_ind_decoder").unwrap_or(Object::None);
    if !matches!(decoder, Object::None) {
        let inner = Object::new_tuple_array([buf, Object::Int(flag >> 1)]);
        py_call(&decoder, "setstate", &[inner])?;
    }
    Ok(Object::None)
}

fn ind_reset(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = ind_self(args)?;
    ind_check_init(&inst)?;
    tw_set(&inst, "_ind_seennl", Object::Int(0));
    tw_set(&inst, "_ind_pendingcr", Object::Bool(false));
    let decoder = tw_get(&inst, "_ind_decoder").unwrap_or(Object::None);
    if !matches!(decoder, Object::None) {
        py_call(&decoder, "reset", &[])?;
    }
    Ok(Object::None)
}

fn ind_newlines_get(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = ind_self(args)?;
    let seennl = match tw_get(&inst, "_ind_seennl") {
        Some(Object::Int(n)) => n,
        _ => 0,
    };
    Ok(ind_newlines_value(seennl))
}

/// Build the functional `IncrementalNewlineDecoder` type (`_io`/`io`). Mirrors
/// CPython's C accelerator: a real, subclassable type with working
/// `decode`/`getstate`/`setstate`/`reset` methods and a `newlines` property.
pub(crate) fn make_incremental_newline_decoder() -> Rc<crate::types::TypeObject> {
    use crate::object::MethodWrapper;
    use crate::types::{TypeFlags, TypeObject};
    let bt = crate::builtin_types::builtin_types();
    let mut dict = DictData::default();
    let mut method = |n: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>| {
        dict.insert(
            DictKey(Object::from_static(n)),
            Object::Builtin(Rc::new(BuiltinFn {
                name: n,
                binds_instance: true,
                call: crate::plain_args::call(n, body),
                call_kw: None,
            })),
        );
    };
    method("getstate", ind_getstate);
    method("setstate", ind_setstate);
    method("reset", ind_reset);
    dict.insert(
        DictKey(Object::from_static("decode")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "decode",
            binds_instance: true,
            call: Box::new(|a| ind_decode(a, &[])),
            call_kw: Some(Box::new(ind_decode)),
        })),
    );
    dict.insert(
        DictKey(Object::from_static("__new__")),
        Object::StaticMethod(MethodWrapper::new(Object::Builtin(Rc::new(BuiltinFn {
            name: "__new__",
            binds_instance: false,
            call: Box::new(ind_new),
            call_kw: Some(Box::new(|a, _kw| ind_new(a))),
        })))),
    );
    dict.insert(
        DictKey(Object::from_static("__init__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__init__",
            binds_instance: true,
            call: Box::new(|a| ind_init(a, &[])),
            call_kw: Some(Box::new(ind_init)),
        })),
    );
    let ty = TypeObject::new_with_flags(
        "IncrementalNewlineDecoder",
        vec![bt.object_.clone()],
        dict,
        TypeFlags {
            is_exception: false,
            is_builtin: true,
        },
    )
    .expect("IncrementalNewlineDecoder type");
    let prop = Object::Property(Rc::new(crate::object::PyProperty::new(
        Object::Builtin(Rc::new(BuiltinFn {
            name: "newlines",
            binds_instance: true,
            call: crate::plain_args::call("newlines", ind_newlines_get),
            call_kw: None,
        })),
        Object::None,
        Object::None,
        Object::from_static("The newlines seen so far (None / str / tuple)."),
    )));
    crate::descr_registry::register(
        &prop,
        crate::descr_registry::DescrKind::GetSet,
        ty.clone(),
        "newlines",
        None,
    );
    ty.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static("newlines")), prop);
    set_type_module(&ty, "_io");
    ty
}

/// Pull `self` (a `TextIOWrapper` instance) out of the argument list.
fn tw_self(args: &[Object]) -> Result<Rc<crate::types::PyInstance>, RuntimeError> {
    match args.first() {
        Some(Object::Instance(i)) => Ok(i.clone()),
        _ => Err(type_error(
            "unbound method TextIOWrapper requires a TextIOWrapper instance",
        )),
    }
}

/// The Python hash of a wrapper field name and the position a wrapper's
/// state last had it at, remembered per thread by the literal's address
/// (the names are a fixed set of literals, so the state reads and stores
/// neither hash nor build a key each time; a wrapper gains its fields in
/// one order, so the position mostly holds for the next one too). `f`
/// answers with the position to remember.
#[inline]
fn tw_named<R>(name: &str, f: impl FnOnce(i64, usize) -> (usize, R)) -> R {
    const SLOTS: usize = 64;
    type Slot = std::cell::Cell<(usize, usize, i64, usize)>;
    thread_local! {
        static NAMES: [Slot; SLOTS] = const { [const { Slot::new((0, 0, 0, 0)) }; SLOTS] };
    }
    let key = (name.as_ptr() as usize, name.len());
    let ix = ((key.0 >> 3) ^ (key.0 >> 9) ^ key.1) & (SLOTS - 1);
    let known = NAMES.try_with(|t| t[ix].get()).unwrap_or_default();
    let (hash, pos) = if (known.0, known.1) == key {
        (known.2, known.3)
    } else {
        (crate::object::py_str_hash(name), usize::MAX)
    };
    let (at, r) = f(hash, pos);
    if at != pos {
        let _ = NAMES.try_with(|t| t[ix].set((key.0, key.1, hash, at)));
    }
    r
}

/// Whether the entry at `pos` of a wrapper's state is the field `name`.
#[inline]
fn tw_at(d: &DictData, pos: usize, name: &str) -> bool {
    d.get_index(pos).is_some_and(|(k, _)| match &k.0 {
        Object::Str(s) => {
            std::ptr::eq(s.as_ptr(), name.as_ptr()) && s.len() == name.len() || **s == *name
        }
        _ => false,
    })
}

fn tw_get(inst: &crate::types::PyInstance, name: &str) -> Option<Object> {
    tw_named(name, |hash, pos| {
        let d = inst.dict_cell().borrow();
        let at = if tw_at(&d, pos, name) {
            pos
        } else {
            match d.get_index_of(&crate::object::StrKeyHashed { s: name, hash }) {
                Some(at) => at,
                None => return (pos, None),
            }
        };
        (at, d.get_index(at).map(|(_, v)| v.clone()))
    })
}

fn tw_set(inst: &crate::types::PyInstance, name: &'static str, value: Object) {
    // An existing field's value is replaced in place (the keys stay put);
    // the old value drops once the dict is released, since dropping it
    // can run a finalizer.
    let old = tw_named(name, |hash, pos| {
        let mut d = inst.dict_cell().borrow_mut();
        let at = if tw_at(&d, pos, name) {
            Some(pos)
        } else {
            d.get_index_of(&crate::object::StrKeyHashed { s: name, hash })
        };
        match at {
            Some(at) => (
                at,
                d.map_mut_value_store()
                    .get_index_mut(at)
                    .map(|(_, slot)| std::mem::replace(slot, value)),
            ),
            None => {
                d.insert_hashed(hash, DictKey(Object::from_static(name)), value);
                (pos, None)
            }
        }
    });
    drop(old);
}

/// The fields a line's read or write goes through in a `TextIOWrapper` or
/// a buffered stream, as indices into [`TW_HOT`].
#[derive(Clone, Copy)]
enum TwHot {
    Init,
    Buffer,
    Newline,
    DecBuf,
    DecPos,
    DecDone,
    DecWstr,
    Seen,
    Pending,
    Encoding,
    LineBuffering,
    WriteThrough,
    Chunk,
    Start,
    // (A buffered stream's.)
    Ok,
    Raw,
    BufSize,
    ReadAhead,
    WriteBuf,
}

const TW_HOT: [&str; 19] = [
    "_initialized",
    "buffer",
    "newline",
    "_dec_buf",
    "_dec_pos",
    "_dec_done",
    "_dec_wstr",
    "_newlines_seen",
    "_pending",
    "encoding",
    "line_buffering",
    "write_through",
    "_CHUNK_SIZE",
    "_start_of_stream",
    "_ok",
    "raw",
    "_bufsize",
    "_rdbuf",
    "_wrbuf",
];

/// The [`TW_HOT`] fields' keys, which every wrapper's state shares (a key
/// is told by its address), with their hashes.
fn tw_hot_keys() -> &'static [(SharedStr, i64); TW_HOT.len()] {
    static KEYS: std::sync::OnceLock<[(SharedStr, i64); TW_HOT.len()]> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        TW_HOT.map(|name| (SharedStr::from(name), crate::object::py_str_hash(name)))
    })
}

/// Where a wrapper's state last had each of the [`TW_HOT`] fields.
struct TwPlaces {
    at: [u16; TW_HOT.len()],
    keys: &'static [(SharedStr, i64); TW_HOT.len()],
}

impl TwPlaces {
    /// `f` over the thread's places, kept for the next wrapper.
    #[inline]
    fn with<R>(f: impl FnOnce(&mut Self) -> R) -> R {
        thread_local! {
            static AT: std::cell::Cell<[u16; TW_HOT.len()]> =
                const { std::cell::Cell::new([0; TW_HOT.len()]) };
        }
        let mut places = TwPlaces {
            at: AT.try_with(std::cell::Cell::get).unwrap_or_default(),
            keys: tw_hot_keys(),
        };
        let r = f(&mut places);
        let _ = AT.try_with(|at| at.set(places.at));
        r
    }

    /// The position of `field` in the state `d`.
    #[inline(always)]
    fn of(&mut self, d: &DictData, field: TwHot) -> Option<usize> {
        let at = usize::from(self.at[field as usize]);
        let key = self.keys[field as usize].0.as_ptr();
        match d.get_index(at) {
            Some((DictKey(Object::Str(k)), _)) if std::ptr::eq(k.as_ptr(), key) => Some(at),
            _ => self.find(d, field),
        }
    }

    #[inline(never)]
    fn find(&mut self, d: &DictData, field: TwHot) -> Option<usize> {
        let (s, hash) = &self.keys[field as usize];
        let at = d.get_index_of(&crate::object::StrKeyHashed { s, hash: *hash })?;
        self.at[field as usize] = u16::try_from(at).ok()?;
        Some(at)
    }

    #[inline(always)]
    fn get<'a>(&mut self, d: &'a DictData, field: TwHot) -> Option<&'a Object> {
        d.get_index(self.of(d, field)?).map(|(_, v)| v)
    }
}

/// A hot field of the wrapper's state.
fn tw_field(inst: &crate::types::PyInstance, field: TwHot) -> Option<Object> {
    let d = inst.dict_cell().borrow();
    TwPlaces::with(|at| at.get(&d, field).cloned())
}

/// Store a hot field of the wrapper's state, under its shared key where it
/// has none yet.
fn tw_put(inst: &crate::types::PyInstance, field: TwHot, value: Object) {
    let mut d = inst.dict_cell().borrow_mut();
    let old = TwPlaces::with(|at| match at.of(&d, field) {
        Some(at) => d
            .map_mut_value_store()
            .get_index_mut(at)
            .map(|(_, slot)| std::mem::replace(slot, value)),
        None => {
            let (key, hash) = &at.keys[field as usize];
            d.insert_hashed(*hash, DictKey(Object::Str(key.clone())), value);
            None
        }
    });
    // (The old value drops once the dict is released, since dropping it
    // can run a finalizer.)
    drop(d);
    drop(old);
}

/// Why a line or a write isn't taken in place.
enum TwMiss {
    /// The stream underneath isn't a native file: it goes on when its
    /// `closed`, which may run code, says it's open.
    Ask(Object),
    /// The general path has it.
    Other,
}

/// `f`, one attempt at a read or a write in place: told whether the stream
/// underneath is known to be open, and made again once that has been asked
/// of a stream which is no native file (as CPython's `CHECK_CLOSED` asks).
#[inline(always)]
fn tw_in_place<R>(
    closed: fn(&Object) -> Result<bool, RuntimeError>,
    mut f: impl FnMut(bool) -> Result<R, TwMiss>,
) -> Option<R> {
    match f(false) {
        Ok(r) => Some(r),
        Err(TwMiss::Other) => None,
        Err(TwMiss::Ask(under)) => match closed(&under) {
            Ok(false) => f(true).ok(),
            _ => None,
        },
    }
}

/// Whether the stream `s` is open, where that can be told without running
/// code: a native file, a stream that keeps `IOBase`'s own `closed` (a
/// socket's), or a `BufferedReader` or `BufferedWriter` over one.
fn stream_open(s: &Object) -> bool {
    match s {
        Object::File(f) => !f.is_closed(),
        Object::Instance(i)
            if is_class_at(i, &BUFFERED_READER_AT) || is_class_at(i, &BUFFERED_WRITER_AT) =>
        {
            let Ok(d) = i.dict_cell().try_borrow() else {
                return false;
            };
            TwPlaces::with(|at| at.get(&d, TwHot::Raw)).is_some_and(|raw| match raw {
                Object::File(f) => !f.is_closed(),
                raw => py_open_here(raw),
            })
        }
        s => py_open_here(s),
    }
}

fn tw_buffer_closed(buffer: &Object) -> Result<bool, RuntimeError> {
    py_get_attr(buffer, "closed").map(|c| c.is_truthy())
}

/// `readline()` where the decoded text already holds the line up to a
/// `\n` that ends it as it is, with no `\r` to translate or count before
/// it: the usual line of a stream that has been read from. `None`, with
/// nothing changed, for anything else.
fn tw_line_ready(inst: &crate::types::PyInstance) -> Option<Object> {
    tw_in_place(tw_buffer_closed, |open| tw_line_try(inst, open))
}

/// [`tw_line_ready`], once: `open` when the buffer is known to be.
fn tw_line_try(inst: &crate::types::PyInstance, open: bool) -> Result<Object, TwMiss> {
    let Ok(mut d) = inst.dict_cell().try_borrow_mut() else {
        return Err(TwMiss::Other);
    };
    let line = TwPlaces::with(|at| {
        // (The text first: a stream not read from yet has none.)
        let (Object::Str(text), Object::Int(pos)) =
            (at.get(&d, TwHot::DecBuf)?, at.get(&d, TwHot::DecPos)?)
        else {
            return None;
        };
        if !matches!(at.get(&d, TwHot::Init)?, Object::Bool(true))
            || !matches!(at.get(&d, TwHot::DecWstr)?, Object::Bool(false))
        {
            return None;
        }
        match at.get(&d, TwHot::Buffer)? {
            // (A file open for writing only has no line to give.)
            Object::File(f) if !f.is_closed() && f.readable() => {}
            Object::File(_) => return None,
            other if open || stream_open(other) => {}
            other => return Some(Err(TwMiss::Ask(other.clone()))),
        }
        let (universal, translated) = match at.get(&d, TwHot::Newline)? {
            Object::None => (true, true),
            Object::Str(s) if s.is_empty() => (true, false),
            Object::Str(s) if &**s == "\n" => (false, false),
            _ => return None,
        };
        let pos = usize::try_from(*pos).ok()?;
        let rest = text.as_bytes().get(pos..)?;
        let end = if universal {
            memchr::memchr2(b'\n', b'\r', rest)
        } else {
            memchr::memchr(b'\n', rest)
        }?;
        // (A carriage return that ends the text may be half of a `\r\n`.)
        let (width, kind) = match (rest[end], rest.get(end + 1)) {
            (b'\n', _) => (1, SEEN_LF),
            (_, Some(b'\n')) => (2, SEEN_CRLF),
            (_, Some(_)) => (1, SEEN_CR),
            (_, None) => return None,
        };
        if universal && !matches!(at.get(&d, TwHot::Seen)?, Object::Int(seen) if seen & kind != 0) {
            return None;
        }
        let stop = pos + end;
        let end = stop + width;
        let line = Object::Str(if translated && kind != SEEN_LF {
            SharedStr::concat(&[text.get(pos..stop)?, "\n"])
        } else {
            SharedStr::from(text.get(pos..end)?)
        });
        let at = at.of(&d, TwHot::DecPos)?;
        *d.map_mut_value_store().get_index_mut(at)?.1 = Object::Int(end as i64);
        Some(Ok(line))
    });
    line.unwrap_or(Err(TwMiss::Other))
}

/// The `BufferedReader` and `BufferedWriter` classes' addresses (they live
/// as long as the process).
static BUFFERED_READER_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static BUFFERED_WRITER_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[inline]
fn is_class_at(inst: &crate::types::PyInstance, at: &std::sync::atomic::AtomicUsize) -> bool {
    at.load(std::sync::atomic::Ordering::Relaxed) == std::ptr::from_ref(inst.cls_raw()) as usize
}

/// `readline()` of a `BufferedReader` whose read-ahead holds the whole
/// line. `None`, with nothing changed, for anything else.
fn bw_line_ready(inst: &crate::types::PyInstance) -> Option<Object> {
    if !is_class_at(inst, &BUFFERED_READER_AT) {
        return None;
    }
    tw_in_place(py_closed, |open| bw_line_try(inst, open))
}

/// [`bw_line_ready`], once: `open` when the raw stream is known to be.
fn bw_line_try(inst: &crate::types::PyInstance, open: bool) -> Result<Object, TwMiss> {
    let Ok(d) = inst.dict_cell().try_borrow() else {
        return Err(TwMiss::Other);
    };
    let line = TwPlaces::with(|at| {
        let Object::ByteArray(ahead) = at.get(&d, TwHot::ReadAhead)? else {
            return None;
        };
        let mut ahead = ahead.try_borrow_mut().ok()?;
        let unread = rd_unread(&ahead);
        let n = memchr::memchr(b'\n', unread)? + 1;
        if !matches!(at.get(&d, TwHot::Ok)?, Object::Bool(true)) {
            return None;
        }
        match at.get(&d, TwHot::Raw)? {
            Object::File(f) if !f.is_closed() => {}
            Object::File(_) => return None,
            other if open || stream_open(other) => {}
            other => return Some(Err(TwMiss::Ask(other.clone()))),
        }
        let line = Object::new_bytes(&unread[..n]);
        rd_take(&mut ahead, n);
        Some(Ok(line))
    });
    line.unwrap_or(Err(TwMiss::Other))
}

/// How many threads are in a buffered stream's locked part (see
/// [`BwWriteGuard`]).
static BW_LOCKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `write(data)` of a `BufferedWriter` where the bytes join the pending
/// ones with room to spare, no stream's lock held (one held over a slow
/// flush or close has the write wait for it) and the GIL keeping it so.
/// `None`, with nothing changed, for anything else.
fn bw_write_pending(inst: &crate::types::PyInstance, data: &[u8]) -> Option<Object> {
    if !is_class_at(inst, &BUFFERED_WRITER_AT)
        || BW_LOCKED.load(std::sync::atomic::Ordering::Acquire) != 0
        || crate::gil::free_threading_enabled()
    {
        return None;
    }
    tw_in_place(py_closed, |open| {
        let Ok(d) = inst.dict_cell().try_borrow() else {
            return Err(TwMiss::Other);
        };
        let n = TwPlaces::with(|at| {
            let Object::ByteArray(pending) = at.get(&d, TwHot::WriteBuf)? else {
                return None;
            };
            let mut pending = pending.try_borrow_mut().ok()?;
            let Object::Int(size) = at.get(&d, TwHot::BufSize)? else {
                return None;
            };
            if (pending.len() + data.len()) as i64 > *size
                || !matches!(at.get(&d, TwHot::Ok)?, Object::Bool(true))
            {
                return None;
            }
            match at.get(&d, TwHot::Raw)? {
                Object::File(f) if !f.is_closed() => {}
                Object::File(_) => return None,
                other if open || stream_open(other) => {}
                other => return Some(Err(TwMiss::Ask(other.clone()))),
            }
            pending.extend_from_slice(data);
            Some(Ok(Object::Int(data.len() as i64)))
        });
        n.unwrap_or(Err(TwMiss::Other))
    })
}

/// Whether `inst` is a `TextIOWrapper` itself, whose iterator is the stream
/// and steps by lines.
#[inline]
pub(crate) fn is_text_wrapper(inst: &crate::types::PyInstance) -> bool {
    TEXT_WRAPPER_AT.load(std::sync::atomic::Ordering::Relaxed)
        == std::ptr::from_ref(inst.cls_raw()) as usize
}

/// The `TextIOWrapper` class's address (it lives as long as the process).
static TEXT_WRAPPER_AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `next(t)` of a `TextIOWrapper` or a `BufferedReader` over a native file
/// whose next line is at hand (see [`tw_line_ready`], [`bw_line_ready`]):
/// it runs no code. `None`, with nothing changed, for anything else.
#[inline]
pub(crate) fn stream_line_step(inst: &crate::types::PyInstance) -> Option<Object> {
    if is_text_wrapper(inst) {
        tw_line_try(inst, false).ok()
    } else if is_class_at(inst, &BUFFERED_READER_AT) {
        bw_line_try(inst, false).ok()
    } else {
        None
    }
}

/// `write(text)` where the encoded text is the string's own bytes and joins
/// the pending ones without filling a chunk: the usual small write. `None`,
/// with nothing changed, for anything else.
fn tw_write_pending(inst: &crate::types::PyInstance, text: &SharedStr) -> Option<Object> {
    tw_in_place(tw_buffer_closed, |open| tw_write_try(inst, text, open))
}

/// [`tw_write_pending`], once: `open` when the buffer is known to be.
fn tw_write_try(
    inst: &crate::types::PyInstance,
    text: &SharedStr,
    open: bool,
) -> Result<Object, TwMiss> {
    let Ok(mut d) = inst.dict_cell().try_borrow_mut() else {
        return Err(TwMiss::Other);
    };
    let n = TwPlaces::with(|at| {
        match at.get(&d, TwHot::Buffer)? {
            Object::File(f) if !f.is_closed() => {}
            Object::File(_) => return None,
            other if open || stream_open(other) => {}
            other => return Some(Err(TwMiss::Ask(other.clone()))),
        }
        if !matches!(at.get(&d, TwHot::Init)?, Object::Bool(true))
            || matches!(at.get(&d, TwHot::DecDone), Some(Object::Bool(true)))
            || !matches!(at.get(&d, TwHot::WriteThrough)?, Object::Bool(false))
        {
            return None;
        }
        let bytes = text.as_bytes();
        match at.get(&d, TwHot::Encoding)? {
            Object::Str(e) => match &**e {
                "utf-8" | "UTF-8" | "utf8" => {}
                "ascii" | "latin-1" | "iso-8859-1" if bytes.is_ascii() => {}
                _ => return None,
            },
            _ => return None,
        }
        let kept = match at.get(&d, TwHot::Newline)? {
            Object::None => true,
            Object::Str(s) => !s.starts_with('\r'),
            _ => return None,
        };
        if !(kept && matches!(at.get(&d, TwHot::LineBuffering)?, Object::Bool(false)))
            && memchr::memchr2(b'\n', b'\r', bytes).is_some()
        {
            return None;
        }
        let Object::Int(chunk) = at.get(&d, TwHot::Chunk)? else {
            return None;
        };
        let Object::ByteArray(pending) = at.get(&d, TwHot::Pending)? else {
            return None;
        };
        let mut pending = pending.try_borrow_mut().ok()?;
        if (pending.len() + bytes.len()) as i64 >= *chunk {
            return None;
        }
        // (Before the first bytes go in, where a missing field declines.)
        let start = at.of(&d, TwHot::Start)?;
        pending.extend_from_slice(bytes);
        drop(pending);
        if let Some((_, v)) = d.map_mut_value_store().get_index_mut(start) {
            *v = Object::Bool(false);
        }
        Some(Ok(Object::Int(SharedStr::char_count(text) as i64)))
    });
    n.unwrap_or(Err(TwMiss::Other))
}

fn tw_encoding(inst: &crate::types::PyInstance) -> String {
    match tw_field(inst, TwHot::Encoding) {
        Some(Object::Str(s)) => s.to_string(),
        _ => "utf-8".to_owned(),
    }
}

fn tw_errors(inst: &crate::types::PyInstance) -> String {
    match tw_get(inst, "errors") {
        Some(Object::Str(s)) => s.to_string(),
        _ => "strict".to_owned(),
    }
}

/// Resolve the wrapped binary buffer to the underlying `PyFile`. The buffer
/// may be a raw `BytesIO`/`FileIO` (`Object::File`) directly, or a
/// `Buffered*` wrapper instance whose `.raw` resolves (recursively) to one —
/// so `TextIOWrapper(BufferedWriter(BytesIO()))` works like CPython's stack.
#[allow(dead_code)]
fn tw_buffer(inst: &crate::types::PyInstance) -> Result<Rc<PyFile>, RuntimeError> {
    match tw_field(inst, TwHot::Buffer) {
        Some(obj) => resolve_raw_pyfile(&obj)
            .map_err(|_| crate::error::value_error("underlying buffer has been detached")),
        None => Err(crate::error::value_error(
            "underlying buffer has been detached",
        )),
    }
}

/// Resolve the wrapped buffer to either the native `PyFile` or an arbitrary
/// Python binary stream object (e.g. a `BZ2File`) to delegate to.
/// CPython's `io.open`/`TextIOWrapper` accept the special encoding name
/// `"locale"`, which resolves to the current locale's encoding (the result of
/// `locale.getpreferredencoding(False)`); `codecs.lookup("locale")` itself
/// raises (`test_io.test_reconfigure_locale`).
fn resolve_locale_encoding(name: &str) -> String {
    if name.eq_ignore_ascii_case("locale") {
        crate::stdlib::locale_mod::current_codeset()
    } else {
        name.to_owned()
    }
}

fn tw_buffer_target(inst: &crate::types::PyInstance) -> Result<RawTarget, RuntimeError> {
    let buf = tw_field(inst, TwHot::Buffer)
        .ok_or_else(|| value_error("underlying buffer has been detached"))?;
    // Address the *immediate* buffer, never reaching *through* an intermediate
    // `Buffered*` layer to the concrete `PyFile`. CPython's `TextIOWrapper`
    // calls `self.buffer.write/read/flush`, so a `TextIOWrapper(BufferedWriter(
    // BytesIO()))` must route writes through the `BufferedWriter`'s own buffer
    // (`test_io.test_detach`/`test_internal_buffer_size`/`test_bufio_write_through`)
    // rather than landing bytes straight in the `BytesIO`.
    bw_raw_target(&buf).map_err(|_| value_error("underlying buffer has been detached"))
}

/// Follow `Object::File` directly, or a `Buffered*` instance's `.raw`
/// attribute (recursively) down to the concrete backing `PyFile`.
fn resolve_raw_pyfile(obj: &Object) -> Result<Rc<PyFile>, RuntimeError> {
    match obj {
        Object::File(f) => Ok(f.clone()),
        Object::Instance(i) => {
            let raw = tw_field(i, TwHot::Raw)
                .ok_or_else(|| crate::error::value_error("raw stream unavailable"))?;
            resolve_raw_pyfile(&raw)
        }
        _ => Err(crate::error::value_error("raw stream unavailable")),
    }
}

// ===========================================================================
// IOBase hierarchy + Python-object stream delegation (RFC 0038)
//
// CPython's `io` ABCs (`IOBase`/`RawIOBase`/`BufferedIOBase`/`TextIOBase`)
// ship a pile of *mixin* methods — `__enter__`/`__exit__`/`__iter__`/
// `__next__`/`writelines`/`readlines`/`flush`/`close`/`seekable`/… — that
// every Python stream subclass inherits. The frozen `gzip`/`bz2`/`lzma`
// wrappers (and `_compression`) subclass these and rely on the mixins, and
// they wrap pure-Python raw streams (`_compression.DecompressReader`) in
// `io.BufferedReader`. So WeavePy's `io` needs (1) a real IOBase hierarchy
// carrying those mixins and (2) `Buffered*`/`TextIOWrapper` that delegate to
// an arbitrary Python stream object — not just the native `PyFile` fast path.
// ===========================================================================

#[derive(Clone)]
pub(crate) struct IoFamily {
    pub iobase: Rc<crate::types::TypeObject>,
    pub raw: Rc<crate::types::TypeObject>,
    pub buffered: Rc<crate::types::TypeObject>,
    pub text: Rc<crate::types::TypeObject>,
    pub fileio: Rc<crate::types::TypeObject>,
    // The concrete, instantiable stream classes. These are the very objects
    // the `io`/`_io` module exposes *and* the classes `class_of` reports for a
    // native `Object::File` (keyed by its `IoKind`), so `type(open(p,'rb')) is
    // io.BufferedReader`, `type(io.BytesIO()) is io.BytesIO`, and
    // `isinstance(open(p,'rb'), io.BufferedReader)` all hold like CPython.
    pub buffered_reader: Rc<crate::types::TypeObject>,
    pub buffered_writer: Rc<crate::types::TypeObject>,
    pub buffered_random: Rc<crate::types::TypeObject>,
    pub text_io_wrapper: Rc<crate::types::TypeObject>,
    pub bytes_io: Rc<crate::types::TypeObject>,
    pub string_io: Rc<crate::types::TypeObject>,
}

/// The process-wide `io`/`_io` ABC hierarchy, built once. Memoising it is
/// load-bearing for *identity*: CPython exposes the very same type objects on
/// both `io` and `_io` (`io.IOBase is _io.IOBase`), and `isinstance` of a
/// native stream against `io.BufferedIOBase`/`TextIOBase` (the `pathlib`/`io`
/// suites) compares against these exact objects.
pub(crate) fn build_iobase_family() -> IoFamily {
    // Process-global, not per-thread (RFC 0047, wave 5): a `BytesIO`
    // minted on a `threading.Thread` must be an `isinstance` of the
    // `io.BufferedIOBase` the main thread imported — pandas'
    // multi-thread `read_csv` routes every worker's handle through
    // that check. A per-thread family gave each thread its own class
    // objects, so cross-thread `isinstance` silently failed.
    //
    // Plain `Mutex<Option<…>>` rather than `OnceLock::get_or_init` so a
    // re-entrant call during construction (class_of on a stream built
    // inside the family constructor) degrades to building a transient
    // extra family — the first one stored still wins — instead of
    // deadlocking.
    static IO_FAMILY: std::sync::Mutex<Option<IoFamily>> = std::sync::Mutex::new(None);
    if let Some(f) = IO_FAMILY.lock().ok().and_then(|g| g.clone()) {
        return f;
    }
    let fam = build_iobase_family_inner();
    if let Ok(mut g) = IO_FAMILY.lock() {
        if let Some(existing) = g.as_ref() {
            return existing.clone();
        }
        *g = Some(fam.clone());
    }
    fam
}

/// `io.BytesIO()` / `io.BytesIO(b)` of the exact type with plain `bytes`:
/// the stream its `__new__` builds, which its `__init__` would leave as it
/// is. `None` for other arguments, for the full constructor.
fn bytesio_new_pure(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    match args {
        [] => bytesio_new(&[Object::Type(cls.clone())], &[]).ok(),
        [b @ Object::Bytes(_)] => bytesio_new(&[Object::Type(cls.clone()), b.clone()], &[]).ok(),
        _ => None,
    }
}

/// `io.StringIO()` / `io.StringIO(s)` of the exact type with a plain `str`
/// (see [`bytesio_new_pure`]).
fn stringio_new_pure(cls: &Rc<crate::types::TypeObject>, args: &[Object]) -> Option<Object> {
    match args {
        [] => stringio_new(&[Object::Type(cls.clone())], &[]).ok(),
        [s @ Object::Str(_)] => stringio_new(&[Object::Type(cls.clone()), s.clone()], &[]).ok(),
        _ => None,
    }
}

/// Whether a native [`PyFile`] should be considered an instance of one of the
/// `io` ABCs (`info` is the candidate class). `None` means "not an io ABC"
/// (the caller falls back to ordinary MRO matching). A native binary stream is
/// reported as a `BufferedIOBase` (the common `open('rb')`/`io.BytesIO` shape);
/// a text stream as `TextIOBase`; every stream as `IOBase`.
pub(crate) fn file_io_abc_match(
    file: &crate::object::PyFile,
    info: &Rc<crate::types::TypeObject>,
) -> Option<bool> {
    use crate::object::IoKind;
    let fam = build_iobase_family();
    let is = |t: &Rc<crate::types::TypeObject>| Rc::ptr_eq(t, info);
    let kind = file.io_kind.get();
    if is(&fam.iobase) {
        return Some(true);
    }
    if is(&fam.raw) || is(&fam.fileio) {
        // Only an unbuffered `FileIO` (`open(..., buffering=0)`,
        // `io.FileIO(fd)`) is a `RawIOBase`; the buffered/text layers are not.
        return Some(kind == IoKind::Raw);
    }
    if is(&fam.buffered) {
        // `BufferedIOBase`: the buffered binary layers and `BytesIO`.
        return Some(matches!(
            kind,
            IoKind::BufferedReader
                | IoKind::BufferedWriter
                | IoKind::BufferedRandom
                | IoKind::BytesIO
        ));
    }
    if is(&fam.text) {
        // `TextIOBase`: `TextIOWrapper` and `StringIO`.
        return Some(matches!(kind, IoKind::Text | IoKind::StringIO));
    }
    None
}

/// Build the `IOBase → {RawIOBase, BufferedIOBase, TextIOBase} → FileIO`
/// hierarchy with the CPython mixin methods installed on the root.
fn build_iobase_family_inner() -> IoFamily {
    use crate::types::{TypeFlags, TypeObject};
    let bt = crate::builtin_types::builtin_types();
    let mut dict = DictData::default();
    install_iobase_mixins(&mut dict);
    let flags = || TypeFlags {
        is_exception: false,
        is_builtin: true,
    };
    let iobase = TypeObject::new_with_flags("IOBase", vec![bt.object_.clone()], dict, flags())
        .expect("IOBase must linearise");
    install_closed_property(&iobase);
    let child = |name: &'static str, base: &Rc<TypeObject>| {
        TypeObject::new_with_flags(name, vec![base.clone()], DictData::default(), flags())
            .expect("io child type must linearise")
    };
    // `RawIOBase` carries the default `read`/`readall` that delegate to the
    // subclass `readinto` (CPython's `_pyio.RawIOBase.read`/`readall`), so a
    // pure-Python subclass that only implements `readinto` still supports
    // `read()`/`readall()` — and the layered `_pyio.BufferedReader` can call
    // `raw.readall()` on such a raw.
    let raw = {
        let mut rd = DictData::default();
        iobase_method(&mut rd, "read", rawiobase_read);
        iobase_method(&mut rd, "readall", rawiobase_readall);
        TypeObject::new_with_flags("RawIOBase", vec![iobase.clone()], rd, flags())
            .expect("io child type must linearise")
    };
    // `BufferedIOBase` carries the default `readinto`/`readinto1` that delegate
    // to `read`/`read1` (CPython's `_bufferediobase_readinto_generic`), so a
    // pure-Python subclass that only implements `read`/`read1` still supports
    // `readinto`.
    let buffered = {
        let mut bd = DictData::default();
        iobase_method(&mut bd, "readinto", bufferediobase_readinto);
        iobase_method(&mut bd, "readinto1", bufferediobase_readinto1);
        // The abstract `read`/`read1`/`write`/`detach` (CPython
        // `_io.BufferedIOBase`): default bodies raise `io.UnsupportedOperation`
        // and are overridden by every concrete `Buffered*`/`BytesIO`. They must
        // exist on the ABC so a subclass can alias them (`test_optional_abilities`
        // does `write = self.BufferedIOBase.write` to make a read-only stream).
        iobase_method(&mut bd, "read", bufferediobase_read_unsup);
        iobase_method(&mut bd, "read1", bufferediobase_read1_unsup);
        iobase_method(&mut bd, "write", bufferediobase_write_unsup);
        iobase_method(&mut bd, "detach", bufferediobase_detach_unsup);
        TypeObject::new_with_flags("BufferedIOBase", vec![iobase.clone()], bd, flags())
            .expect("io child type must linearise")
    };
    // `TextIOBase` carries the abstract `read`/`readline`/`write`/`detach`
    // stubs (CPython `_io._TextIOBase`): default bodies raise
    // `io.UnsupportedOperation` and every concrete text stream overrides
    // them. They must exist on the ABC so `_io._TextIOBase.read.__get__`
    // works (test_types test_method_descriptor_crash).
    let text = {
        let mut td = DictData::default();
        iobase_method(&mut td, "read", textiobase_read_unsup);
        iobase_method(&mut td, "readline", textiobase_readline_unsup);
        iobase_method(&mut td, "write", textiobase_write_unsup);
        iobase_method(&mut td, "detach", textiobase_detach_unsup);
        TypeObject::new_with_flags("TextIOBase", vec![iobase.clone()], td, flags())
            .expect("io child type must linearise")
    };
    // CPython `_io._TextIOBase` carries default `encoding`/`errors`/
    // `newlines` getsets that report `None`; concrete wrappers shadow them
    // with real values (TextIOWrapper via its instance state). Plain class
    // attributes give the same reads without a data descriptor that would
    // beat TextIOWrapper's instance-dict entries. `StringIO().encoding is
    // None` is load-bearing: doctest's `DocTestRunner.run` reads
    // `sys.stdout.encoding` while stdout is a `_SpoofOut` StringIO.
    {
        let mut td = text.dict.borrow_mut();
        for name in ["encoding", "errors", "newlines"] {
            td.insert(DictKey(Object::from_static(name)), Object::None);
        }
    }
    let fileio = child("FileIO", &raw);
    install_fileio_ctor(&fileio);
    // The concrete, instantiable stream classes, built once and memoised on the
    // family so the module export and `class_of` share one identity each
    // (`type(open(p,'rb')) is io.BufferedReader`). Their MRO descends from the
    // matching ABC (`BufferedReader → BufferedIOBase → IOBase → object`, etc.),
    // which is what makes `isinstance` against the ABCs hold via ordinary MRO.
    let buffered_reader = make_buffered("BufferedReader", buffered.clone());
    let buffered_writer = make_buffered("BufferedWriter", buffered.clone());
    let buffered_random = make_buffered("BufferedRandom", buffered.clone());
    for (at, cls) in [
        (&BUFFERED_READER_AT, &buffered_reader),
        (&BUFFERED_WRITER_AT, &buffered_writer),
    ] {
        at.store(
            Rc::as_ptr(cls) as usize,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    let text_io_wrapper = make_text_io_wrapper(text.clone());
    TEXT_WRAPPER_AT.store(
        Rc::as_ptr(&text_io_wrapper) as usize,
        std::sync::atomic::Ordering::Relaxed,
    );
    let bytes_io = make_memory_stream(
        "BytesIO",
        buffered.clone(),
        bytesio_new,
        "BytesIO.__new__",
        bytesio_init,
        "BytesIO.__init__",
    );
    let string_io = make_memory_stream(
        "StringIO",
        text.clone(),
        stringio_new,
        "StringIO.__new__",
        stringio_init,
        "StringIO.__init__",
    );
    // CPython reports the io ABCs as living in `io` and the concrete C
    // accelerator types in `_io` (`io.IOBase.__module__ == 'io'`,
    // `io.BytesIO.__module__ == '_io'`). This drives `type(x).__module__`,
    // the class repr (`<class '_io.BytesIO'>`), and — load-bearing — lets
    // `pickle` find `_io.BytesIO` by reference so `BytesIO`/`StringIO`
    // instances round-trip.
    for abc in [&iobase, &raw, &buffered, &text] {
        set_type_module(abc, "io");
    }
    for conc in [
        &fileio,
        &buffered_reader,
        &buffered_writer,
        &buffered_random,
        &text_io_wrapper,
        &bytes_io,
        &string_io,
    ] {
        set_type_module(conc, "_io");
    }
    bytes_io.pure_new.set(Some(bytesio_new_pure));
    string_io.pure_new.set(Some(stringio_new_pure));
    IoFamily {
        iobase,
        raw,
        buffered,
        text,
        fileio,
        buffered_reader,
        buffered_writer,
        buffered_random,
        text_io_wrapper,
        bytes_io,
        string_io,
    }
}

/// Tag a type with its CPython `__module__` (`io` for the ABCs, `_io` for the
/// concrete accelerator classes). Stored as a string dict entry, which is what
/// `qualified_display_name`, `type.__module__`, and `pickle`'s global lookup
/// all read.
pub(crate) fn set_type_module(ty: &Rc<crate::types::TypeObject>, module: &'static str) {
    ty.dict.borrow_mut().insert(
        DictKey(Object::from_static("__module__")),
        Object::from_static(module),
    );
}

fn iobase_method(
    dict: &mut DictData,
    name: &'static str,
    body: fn(&[Object]) -> Result<Object, RuntimeError>,
) {
    dict.insert(
        DictKey(Object::from_static(name)),
        Object::Builtin(Rc::new(BuiltinFn {
            name,
            binds_instance: true,
            call: crate::plain_args::call(name, body),
            call_kw: None,
        })),
    );
}

/// Install the `io.IOBase` mixin methods onto a fresh type dict.
fn install_iobase_mixins(dict: &mut DictData) {
    iobase_method(dict, "__enter__", iobase_enter);
    iobase_method(dict, "__exit__", iobase_exit);
    iobase_method(dict, "__iter__", iobase_iter);
    iobase_method(dict, "__next__", iobase_next);
    iobase_method(dict, "writelines", iobase_writelines);
    iobase_method(dict, "readline", iobase_readline);
    iobase_method(dict, "readlines", iobase_readlines);
    iobase_method(dict, "flush", iobase_flush);
    iobase_method(dict, "close", iobase_close);
    iobase_method(dict, "__del__", iobase_del);
    iobase_method(dict, "seekable", iobase_false);
    iobase_method(dict, "readable", iobase_false);
    iobase_method(dict, "writable", iobase_false);
    iobase_method(dict, "isatty", iobase_false);
    iobase_method(dict, "tell", iobase_tell);
    iobase_method(dict, "seek", iobase_unsupported);
    iobase_method(dict, "truncate", iobase_unsupported);
    iobase_method(dict, "fileno", iobase_unsupported);
    iobase_method(dict, "_checkClosed", iobase_check_closed);
    iobase_method(dict, "_checkReadable", iobase_check_readable);
    iobase_method(dict, "_checkWritable", iobase_check_writable);
    iobase_method(dict, "_checkSeekable", iobase_check_seekable);
}

/// The address of `IOBase.closed`'s property object once
/// [`install_closed_property`] made it (`0` before).
static IOBASE_CLOSED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether [`py_closed`] reads `obj`'s flag itself.
fn py_closed_is_plain(obj: &Object) -> bool {
    let Object::Instance(i) = obj else {
        return false;
    };
    let cls = i.cls();
    let own = IOBASE_CLOSED.load(std::sync::atomic::Ordering::Relaxed);
    own != 0
        && crate::Interpreter::default_getattribute(&cls)
        && matches!(cls.lookup("closed"), Some(Object::Property(p)) if Rc::as_ptr(&p) as usize == own)
}

/// How a stream's class answers `closed`.
#[derive(Clone)]
enum ClosedBy {
    /// `IOBase`'s own property (see [`py_closed_is_plain`]).
    Flag,
    /// A property that only says whether a field is `None` (`GzipFile`'s,
    /// `BZ2File`'s, and `LZMAFile`'s), with the field's name and its hash.
    NoneIn(SharedStr, i64),
    /// Anything else.
    Asking,
}

/// Whether the stream `obj` is open, where its class answers `closed` in a
/// way that can be read here ([`ClosedBy`], remembered for the class last
/// asked about). `false` where it can't.
fn py_open_here(obj: &Object) -> bool {
    thread_local! {
        static LAST: RefCell<Option<(usize, u64, ClosedBy)>> = const { RefCell::new(None) };
    }
    let Object::Instance(i) = obj else {
        return false;
    };
    let cls = i.cls_raw();
    // (A version is never used again, by another class at the same address
    // least of all.)
    let (at, ver) = (std::ptr::from_ref(cls) as usize, cls.attr_version.stamp());
    let open = |by: &ClosedBy| match by {
        ClosedBy::Flag => matches!(py_closed(obj), Ok(false)),
        // (A tracer sees the property's call.)
        ClosedBy::NoneIn(name, hash) => {
            !crate::trace::any_observers_active()
                && matches!(i.attr_get_hashed(name, *hash), Some(v) if !matches!(v, Object::None))
        }
        ClosedBy::Asking => false,
    };
    LAST.with(|last| {
        if let Ok(last) = last.try_borrow() {
            if let Some((a, v, by)) = &*last {
                if *a == at && *v == ver {
                    return open(by);
                }
            }
        }
        let by = closed_by(obj, cls);
        let answer = open(&by);
        if let Ok(mut last) = last.try_borrow_mut() {
            *last = Some((at, ver, by));
        }
        answer
    })
}

/// How the class `cls` of the stream `obj` answers `closed`.
fn closed_by(obj: &Object, cls: &crate::types::TypeObject) -> ClosedBy {
    use weavepy_compiler::{Constant, OpCode};
    if py_closed_is_plain(obj) {
        return ClosedBy::Flag;
    }
    let field = || {
        let plain =
            |i: &crate::types::PyInstance| crate::Interpreter::default_getattribute(&i.cls());
        if !matches!(obj, Object::Instance(i) if plain(i)) {
            return None;
        }
        let Some(Object::Property(p)) = cls.lookup("closed") else {
            return None;
        };
        let Object::Function(f) = p.fget.borrow().clone() else {
            return None;
        };
        let code = f.code();
        let [resume, this, attr, none, is, ret] = code.instructions.as_slice() else {
            return None;
        };
        let shape = resume.op == OpCode::Resume
            && matches!(this.op, OpCode::LoadFast | OpCode::LoadFastBorrow)
            && this.arg == 0
            && attr.op == OpCode::LoadAttr
            && none.op == OpCode::LoadConst
            && matches!(code.constants.get(none.arg as usize), Some(Constant::None))
            && is.op == OpCode::IsOp
            && is.arg == 0
            && ret.op == OpCode::ReturnValue
            && code.arg_count == 1;
        let name = code.names.get(attr.arg as usize)?;
        // (A name the class has too could be a descriptor's.)
        (shape && cls.lookup(name).is_none()).then(|| SharedStr::from(&**name))
    };
    match field() {
        Some(name) => {
            let hash = crate::object::py_str_hash(&name);
            ClosedBy::NoneIn(name, hash)
        }
        None => ClosedBy::Asking,
    }
}

/// `obj.closed` as the stream delegations test it: an instance whose class
/// answers `closed` with `IOBase`'s own property under the default lookup
/// (a `RawIOBase` subclass that doesn't define its own, as `SocketIO`)
/// reads its flag here; anything else is read through the interpreter. A
/// buffered wrapper asks its raw stream this on every call.
fn py_closed(obj: &Object) -> Result<bool, RuntimeError> {
    if let Object::Instance(i) = obj {
        if py_closed_is_plain(obj) {
            return Ok(matches!(
                tw_get(i, "_iobase_closed"),
                Some(Object::Bool(true))
            ));
        }
    }
    Ok(py_get_attr(obj, "closed")?.is_truthy())
}

/// `IOBase.closed` — reads the `_iobase_closed` flag set by `close()`
/// (subclasses with their own `closed` property override this via MRO).
fn install_closed_property(ty: &Rc<crate::types::TypeObject>) {
    fn closed_get(args: &[Object]) -> Result<Object, RuntimeError> {
        match args.first() {
            Some(Object::Instance(i)) => Ok(Object::Bool(matches!(
                tw_get(i, "_iobase_closed"),
                Some(Object::Bool(true))
            ))),
            Some(Object::File(f)) => Ok(Object::Bool(*f.closed.borrow())),
            _ => Ok(Object::Bool(false)),
        }
    }
    let prop = Object::Property(Rc::new(crate::object::PyProperty::new(
        Object::Builtin(Rc::new(BuiltinFn {
            name: "closed",
            binds_instance: true,
            call: crate::plain_args::call("closed", closed_get),
            call_kw: None,
        })),
        Object::None,
        Object::None,
        Object::from_static("True if the stream is closed"),
    )));
    if let Object::Property(p) = &prop {
        IOBASE_CLOSED.store(Rc::as_ptr(p) as usize, std::sync::atomic::Ordering::Relaxed);
    }
    crate::descr_registry::register(
        &prop,
        crate::descr_registry::DescrKind::GetSet,
        ty.clone(),
        "closed",
        None,
    );
    ty.dict
        .borrow_mut()
        .insert(DictKey(Object::from_static("closed")), prop);
}

/// Invoke `obj.<name>(*args)` through the running interpreter. Used by the
/// IOBase mixins and the Python-stream delegation paths.
fn py_call(obj: &Object, name: &str, args: &[Object]) -> Result<Object, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| value_error("no running interpreter for stream delegation"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    // A method written in Python that nothing hides: its function, called
    // with the object first, as the bound method would call it.
    if let (Object::Instance(i), [] | [_]) = (obj, args) {
        let cls = i.cls_raw();
        if crate::Interpreter::default_getattribute(cls) && i.attr_get_str(name).is_none() {
            if let Some(f @ Object::Function(_)) = cls.lookup(name) {
                return match args {
                    [a] => interp.call_object(f, &[obj.clone(), a.clone()], &[]),
                    _ => interp.call_object(f, std::slice::from_ref(obj), &[]),
                };
            }
        }
    }
    let method = interp.load_attr_public(obj, name)?;
    interp.call_object(method, args, &[])
}

/// Read `obj.<name>` through the running interpreter (evaluating any
/// descriptor / property). Unlike [`py_call`] this does *not* call the
/// result — used for property reads like `closed`.
fn py_get_attr(obj: &Object, name: &str) -> Result<Object, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| value_error("no running interpreter for stream delegation"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    interp.load_attr_public(obj, name)
}

fn obj_is_empty(o: &Object) -> bool {
    match o {
        Object::Bytes(b) => b.is_empty(),
        Object::ByteArray(b) => b.borrow().is_empty(),
        Object::Str(s) => s.is_empty(),
        Object::None => true,
        _ => false,
    }
}

fn iobase_self(args: &[Object]) -> Result<Object, RuntimeError> {
    args.first()
        .cloned()
        .ok_or_else(|| type_error("unbound IOBase method requires an instance"))
}

fn iobase_enter(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    iobase_check_closed(args)?;
    Ok(me)
}

fn iobase_exit(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    py_call(&me, "close", &[])?;
    Ok(Object::Bool(false))
}

fn iobase_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    iobase_check_closed(args)?;
    Ok(me)
}

fn iobase_next(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let line = py_call(&me, "readline", &[])?;
    if obj_is_empty(&line) {
        return Err(crate::error::stop_iteration());
    }
    Ok(line)
}

fn iobase_writelines(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let lines = args
        .get(1)
        .cloned()
        .ok_or_else(|| type_error("writelines() takes exactly one argument"))?;
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| value_error("no running interpreter for stream delegation"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    let iter = interp.iter_object(lines)?;
    while let Some(item) = interp.iter_next_object(iter.clone())? {
        let write = interp.load_attr_public(&me, "write")?;
        interp.call_object(write, &[item], &[])?;
    }
    Ok(Object::None)
}

/// Default `IOBase.readline(size=-1)` — reads a byte/char at a time via
/// `self.read(1)`. Concrete streams (`BufferedReader`, `BZ2File`) override
/// this; it only backs bare IOBase subclasses.
fn iobase_readline(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let limit = match args.get(1) {
        Some(Object::Int(n)) => Some(*n),
        _ => None,
    };
    let mut out: Vec<u8> = Vec::new();
    loop {
        if let Some(l) = limit {
            if l >= 0 && out.len() as i64 >= l {
                break;
            }
        }
        let chunk = py_call(&me, "read", &[Object::Int(1)])?;
        let bytes = chunk.as_bytes_view().unwrap_or_default();
        if bytes.is_empty() {
            break;
        }
        let nl = bytes[0] == b'\n';
        out.extend_from_slice(&bytes);
        if nl {
            break;
        }
    }
    Ok(Object::new_bytes(out))
}

/// `RawIOBase.read(size=-1)` — CPython's default: a negative size delegates to
/// `readall()`; otherwise allocate a `bytearray(size)`, fill it with one
/// `self.readinto(b)`, and return `bytes(b[:n])` (or `None` for a non-blocking
/// `readinto` that returned `None`).
fn rawiobase_read(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let size = match args.get(1) {
        Some(Object::Int(n)) => *n,
        Some(Object::None) | None => -1,
        Some(Object::Bool(b)) => i64::from(*b),
        Some(_) => return Err(type_error("read() argument must be an integer")),
    };
    if size < 0 {
        return py_call(&me, "readall", &[]);
    }
    let buf = Object::new_bytearray(vec![0u8; size as usize]);
    let n = py_call(&me, "readinto", std::slice::from_ref(&buf))?;
    let n_i = match n {
        Object::None => return Ok(Object::None),
        Object::Int(n) => n,
        Object::Bool(b) => i64::from(b),
        _ => {
            return Err(type_error(
                "readinto() should return a non-negative integer",
            ))
        }
    };
    // gh-129830: a `readinto` whose return falls outside `[0, len(buffer)]` is a
    // `ValueError`, not a silent buffer overrun or a `TypeError`
    // (`test_io.test_RawIOBase_read_bounds_checking` covers a too-large *and*
    // negative return). CPython's C `RawIOBase.read` bounds-checks
    // `n < 0 || n > size`.
    if n_i < 0 || n_i > size {
        return Err(value_error(format!(
            "readinto returned {n_i} outside buffer size {size}"
        )));
    }
    let n = n_i as usize;
    let bytes = buf.as_bytes_view().unwrap_or_default();
    Ok(Object::new_bytes(&bytes[..n.min(bytes.len())]))
}

/// `RawIOBase.readall()` — read and return all bytes until EOF by repeatedly
/// calling `self.read(DEFAULT_BUFFER_SIZE)` (CPython's `_pyio.RawIOBase.readall`).
fn rawiobase_readall(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let mut res: Vec<u8> = Vec::new();
    let mut got_any = false;
    loop {
        let data = py_call(&me, "read", &[Object::Int(8192)])?;
        if matches!(data, Object::None) {
            if got_any {
                break;
            }
            return Ok(Object::None);
        }
        let bytes = data.as_bytes_view().unwrap_or_default();
        if bytes.is_empty() {
            break;
        }
        got_any = true;
        res.extend_from_slice(&bytes);
    }
    Ok(Object::new_bytes(res))
}

fn iobase_readlines(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let hint = match args.get(1) {
        Some(Object::Int(n)) => *n,
        Some(Object::Bool(b)) => i64::from(*b),
        Some(Object::None) | None => -1,
        Some(other) => {
            return Err(type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                other.type_name_owned()
            )))
        }
    };
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| value_error("no running interpreter for stream delegation"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    // Mirror CPython's `IOBase.readlines`: iterate `self` through the iterator
    // protocol (`for line in self`) rather than calling `readline` directly, so
    // a subclass overriding `__next__` is honoured, and accumulate `len(line)`
    // — which raises `TypeError` for a line with no `__len__`
    // (`test_next_nonsizeable` returns `None` from `__next__`).
    let iter = interp.iter_object(me.clone())?;
    let mut lines: Vec<Object> = Vec::new();
    let mut total: i64 = 0;
    // (A text file that is its own iterator, with the built-in
    // `__next__`, gives the lines it has decoded in place.)
    let text = match (&me, &iter) {
        (Object::Instance(a), Object::Instance(b))
            if Rc::ptr_eq(a, b)
                && (is_text_wrapper(a)
                    || crate::Interpreter::instance_native_next(a).is_some()
                        && !overrides_readline(a)) =>
        {
            Some(a.clone())
        }
        _ => None,
    };
    loop {
        let ready = text.as_deref().and_then(tw_line_ready);
        let Some(line) = (match ready {
            Some(line) => Some(line),
            None => interp.iter_next_object(iter.clone())?,
        }) else {
            break;
        };
        if hint > 0 {
            total += match &line {
                Object::Str(s) => s.chars().count() as i64,
                Object::Bytes(b) => b.len() as i64,
                Object::ByteArray(b) => b.borrow().len() as i64,
                other => {
                    let lenf = interp.load_attr_public(other, "__len__").map_err(|_| {
                        type_error(format!(
                            "object of type '{}' has no len()",
                            other.type_name_owned()
                        ))
                    })?;
                    match interp.call_object(lenf, &[], &[])? {
                        Object::Int(n) => n,
                        _ => return Err(type_error("__len__() should return >= 0")),
                    }
                }
            };
        }
        lines.push(line);
        if hint > 0 && total >= hint {
            break;
        }
    }
    Ok(Object::new_list(lines))
}

/// Extract a writable byte buffer (`bytearray` or a writable, contiguous
/// `memoryview` over one) as `(storage, start, capacity)` — the argument shape
/// CPython's `readinto`/`readinto1` accept. `pub(crate)`:
/// `_WindowsConsoleIO.readinto` (RFC 0064 WS4) shares it.
pub(crate) fn readinto_writable_buffer(
    arg: Option<&Object>,
) -> Result<(Rc<RefCell<Vec<u8>>>, usize, usize), RuntimeError> {
    match arg {
        Some(Object::ByteArray(dst)) => {
            let cap = dst.borrow().len();
            Ok((dst.clone(), 0, cap))
        }
        Some(Object::MemoryView(mv)) => memoryview_writable_buffer(mv),
        Some(other) => instance_writable_buffer(other).unwrap_or_else(|| {
            Err(type_error(
                "readinto() argument must be a writable bytes-like object",
            ))
        }),
        None => Err(type_error(
            "readinto() argument must be a writable bytes-like object",
        )),
    }
}

/// Default `BufferedIOBase.readinto(b)` / `readinto1(b)` (CPython's
/// `_bufferediobase_readinto_generic`): read up to `len(b)` bytes via the
/// stream's own `read`/`read1` and copy them into the buffer, returning the
/// count. Only used by subclasses that implement `read`/`read1` but not
/// `readinto` (concrete native streams register their own).
fn bufferediobase_readinto_via(args: &[Object], read_method: &str) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    let (dst, start, cap) = readinto_writable_buffer(args.get(1))?;
    let data = py_call(&me, read_method, &[Object::Int(cap as i64)])?;
    let bytes = data
        .as_bytes_view()
        .ok_or_else(|| type_error(format!("{read_method}() should return bytes")))?;
    // CPython's `BufferedIOBase._readinto` assigns `b[:n] = data`; a `read()`
    // that overruns the destination buffer is a `ValueError` (the memoryview
    // slice-assignment size mismatch), not a silent truncation
    // (`test_io.test_readinto_buffer_overflow`).
    if bytes.len() > cap {
        return Err(value_error(format!(
            "{read_method}() returned too much data: {} bytes requested, {} returned",
            cap,
            bytes.len()
        )));
    }
    let n = bytes.len();
    dst.borrow_mut()[start..start + n].copy_from_slice(&bytes[..n]);
    Ok(Object::Int(n as i64))
}

fn bufferediobase_readinto(args: &[Object]) -> Result<Object, RuntimeError> {
    bufferediobase_readinto_via(args, "read")
}

fn bufferediobase_readinto1(args: &[Object]) -> Result<Object, RuntimeError> {
    bufferediobase_readinto_via(args, "read1")
}

// The abstract `BufferedIOBase` operations: each raises `io.UnsupportedOperation`
// (CPython's default bodies), overridden by every concrete buffered stream.
fn bufferediobase_read_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("read"))
}

fn bufferediobase_read1_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("read1"))
}

fn bufferediobase_write_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("write"))
}

fn textiobase_read_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("read"))
}

fn textiobase_readline_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("readline"))
}

fn textiobase_write_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("write"))
}

fn textiobase_detach_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("detach"))
}

fn bufferediobase_detach_unsup(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(unsupported_op("detach"))
}

fn iobase_flush(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::None)
}

fn iobase_close(args: &[Object]) -> Result<Object, RuntimeError> {
    if let Some(Object::Instance(i)) = args.first() {
        if matches!(tw_get(i, "_iobase_closed"), Some(Object::Bool(true))) {
            return Ok(Object::None);
        }
        let me = Object::Instance(i.clone());
        // CPython's `IOBase.close` flushes, then marks the stream closed
        // *whether or not* the flush succeeded, then re-raises the flush
        // error (`_io__IOBase_close_impl` fetches/chains the exception around
        // setting `__IOBase_closed`). `test_io.test_close_assert` relies on a
        // failing `flush()` propagating out of `close()`.
        let flush_res = py_call(&me, "flush", &[]);
        tw_set(i, "_iobase_closed", Object::Bool(true));
        flush_res?;
    }
    Ok(Object::None)
}

fn iobase_false(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(false))
}

/// `IOBase.__del__` — CPython's `_PyIOBase_finalize` / `_pyio.IOBase.__del__`:
/// if the stream isn't already closed, close it (which flushes). The call is
/// virtually dispatched so a subclass `close`/`flush` override runs
/// (`test_override_destructor`), and a failure from `close()` propagates to the
/// finalizer driver, which reports it via `sys.unraisablehook`
/// (`test_error_through_destructor`). Exposing it here also makes every io
/// object a GC finalization candidate, so an abandoned `BufferedWriter` flushes
/// its buffer to disk when collected (`test_garbage_collection`).
fn iobase_del(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    // If reading `closed` fails the object is in an unusable, half-built state
    // (CPython swallows the `AttributeError` and returns).
    let closed = match py_get_attr(&me, "closed") {
        Ok(c) => c.is_truthy(),
        Err(_) => return Ok(Object::None),
    };
    if closed {
        return Ok(Object::None);
    }
    // CPython's `fileio_dealloc_warn`: an OS-backed file that reaches
    // finalization still open emits `ResourceWarning("unclosed file %R")`
    // *before* the close runs (test_io `test_destructor` asserts the warning
    // even though `__del__` then closes cleanly). Only descriptor-owning
    // streams warn — in-memory buffers and `closefd=False` wrappers don't.
    if let Ok(f) = crate::builtins::file_self(args) {
        if !f.is_closed()
            && f.closefd.get()
            && matches!(&*f.backend.borrow(), crate::object::FileBackend::Disk(_))
        {
            if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
                // SAFETY: published by the enclosing VM frame on this thread.
                let interp = unsafe { &mut *ptr };
                let addr = Rc::as_ptr(&f) as usize;
                let repr = f.repr_with_addr(addr);
                let _ = interp.warn_resource_with_source(format!("unclosed file {repr}"), None);
            }
        }
    }
    py_call(&me, "close", &[])?;
    Ok(Object::None)
}

fn iobase_tell(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    py_call(&me, "seek", &[Object::Int(0), Object::Int(1)])
}

fn iobase_unsupported(_args: &[Object]) -> Result<Object, RuntimeError> {
    // CPython's `IOBase.{seek,truncate,fileno}` raise `io.UnsupportedOperation`
    // (a subclass of both OSError and ValueError), not a plain OSError — code
    // does `self.assertRaises(io.UnsupportedOperation, fid.fileno)`.
    Err(unsupported_op("I/O operation not supported on this stream"))
}

fn iobase_check_closed(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    // `closed` is usually a property — read (don't call) it.
    let is_closed = match py_closed(&me) {
        Ok(v) => v,
        Err(_) => match &me {
            Object::Instance(i) => matches!(tw_get(i, "_iobase_closed"), Some(Object::Bool(true))),
            _ => false,
        },
    };
    if is_closed {
        return Err(value_error("I/O operation on closed file."));
    }
    Ok(Object::None)
}

fn iobase_check_readable(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    if !matches!(py_call(&me, "readable", &[])?, Object::Bool(true)) {
        return Err(unsupported_op("File or stream is not readable."));
    }
    Ok(Object::None)
}

fn iobase_check_writable(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    if !matches!(py_call(&me, "writable", &[])?, Object::Bool(true)) {
        return Err(unsupported_op("File or stream is not writable."));
    }
    Ok(Object::None)
}

fn iobase_check_seekable(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = iobase_self(args)?;
    if !matches!(py_call(&me, "seekable", &[])?, Object::Bool(true)) {
        return Err(unsupported_op("File or stream is not seekable."));
    }
    Ok(Object::None)
}

/// The shared `io.UnsupportedOperation` type (an exception inheriting both
/// `OSError` and `ValueError`, as in CPython). Memoised so the same type
/// identity is reused across module rebuilds and reachable from core builtins.
pub fn unsupported_operation_class() -> Rc<crate::types::TypeObject> {
    static CLS: std::sync::OnceLock<Rc<crate::types::TypeObject>> = std::sync::OnceLock::new();
    CLS.get_or_init(|| {
        let bt = crate::builtin_types::builtin_types();
        let ty = crate::types::TypeObject::new_with_flags(
            "UnsupportedOperation",
            vec![bt.os_error.clone(), bt.value_error.clone()],
            DictData::default(),
            crate::types::TypeFlags {
                is_exception: true,
                is_builtin: true,
            },
        )
        .expect("UnsupportedOperation must linearise");
        // CPython creates this as `io.UnsupportedOperation` (via
        // `PyType_Type("io.UnsupportedOperation", …)`), so `__module__` is
        // `"io"` — `test_io.test___all__` builds the expected export set from
        // `dir(io)` filtered by `__module__ in ("io", "_io")`.
        set_type_module(&ty, "io");
        ty
    })
    .clone()
}

/// Raise an `io.UnsupportedOperation` instance with `msg`.
pub fn unsupported_op(msg: &str) -> RuntimeError {
    let inst = crate::builtin_types::make_exception_with_class(unsupported_operation_class(), msg);
    RuntimeError::PyException(crate::error::PyException::new(inst))
}

// --- Python-stream delegation target for Buffered*/TextIOWrapper ----------

/// What a `Buffered*`/`TextIOWrapper` wraps: either WeavePy's native
/// in-memory/OS file (fast path) or an arbitrary Python stream object we
/// drive through its `read`/`write`/`seek`/… methods.
enum RawTarget {
    Native(Rc<PyFile>),
    Py(Object),
}

fn raw_target(obj: &Object) -> Result<RawTarget, RuntimeError> {
    match resolve_raw_pyfile(obj) {
        Ok(f) => Ok(RawTarget::Native(f)),
        Err(_) => match obj {
            Object::Instance(_) => Ok(RawTarget::Py(obj.clone())),
            _ => Err(value_error("raw stream unavailable")),
        },
    }
}

/// Resolve a *buffered layer's* immediate raw stream. Unlike [`raw_target`],
/// this never reaches *through* an intermediate wrapper object: a native
/// `Object::File` is addressed directly, but any `Object::Instance` (a Python
/// `RawIOBase`, or even another `Buffered*`) keeps its own
/// `read`/`readinto`/`write` — CPython's C buffered object calls the raw it was
/// handed, honouring monkeypatched methods (`test_bad_readinto_value`/`type`).
fn bw_raw_target(obj: &Object) -> Result<RawTarget, RuntimeError> {
    match obj {
        Object::File(f) => Ok(RawTarget::Native(f.clone())),
        Object::Instance(_) => Ok(RawTarget::Py(obj.clone())),
        _ => raw_target(obj),
    }
}

/// How many bytes head a buffered wrapper's read-ahead (see [`rd_cell`]).
const RD_HEAD: usize = 8;

/// A buffered wrapper's read-ahead: the bytes its raw stream gave that no
/// read has taken yet. It lives in the instance as one `bytearray`
/// (`_rdbuf`) whose first [`RD_HEAD`] bytes hold the offset of the first
/// unread byte, so a read takes its bytes by moving that offset and a fill
/// appends, where the buffer was a `bytes` copied out whole and stored back
/// whole by every call (a `readline` from a full buffer copied it three
/// times).
fn rd_cell(inst: &crate::types::PyInstance) -> Option<Rc<RefCell<Vec<u8>>>> {
    match tw_field(inst, TwHot::ReadAhead) {
        Some(Object::ByteArray(b)) => Some(b),
        _ => None,
    }
}

/// The offset of the first unread byte of the read-ahead `v`.
#[inline]
fn rd_start(v: &[u8]) -> usize {
    match v.first_chunk::<RD_HEAD>() {
        Some(head) => (u64::from_le_bytes(*head) as usize).clamp(RD_HEAD, v.len()),
        None => v.len(),
    }
}

/// The unread bytes of the read-ahead `v`.
#[inline]
fn rd_unread(v: &[u8]) -> &[u8] {
    &v[rd_start(v)..]
}

/// Empty the read-ahead `v`.
fn rd_clear(v: &mut Vec<u8>) {
    v.clear();
    v.extend_from_slice(&(RD_HEAD as u64).to_le_bytes());
}

/// Take the first `n` unread bytes off the read-ahead `v`.
#[inline]
fn rd_take(v: &mut Vec<u8>, n: usize) {
    let at = rd_start(v) + n;
    if at >= v.len() {
        rd_clear(v);
    } else {
        v[..RD_HEAD].copy_from_slice(&(at as u64).to_le_bytes());
    }
}

/// Move the read-ahead `v`'s first unread byte by `by`, back over bytes
/// already taken or on over unread ones: `false`, with nothing moved, when
/// that leaves the buffer (or nothing in it is unread, which is when its
/// taken bytes are gone).
fn rd_move(v: &mut Vec<u8>, by: i64) -> bool {
    let at = rd_start(v);
    if at >= v.len() {
        return false;
    }
    let Some(to) = i64::try_from(at).ok().and_then(|at| at.checked_add(by)) else {
        return false;
    };
    match usize::try_from(to) {
        Ok(to) if to >= RD_HEAD && to < v.len() => {
            v[..RD_HEAD].copy_from_slice(&(to as u64).to_le_bytes());
            true
        }
        Ok(to) if to == v.len() => {
            rd_clear(v);
            true
        }
        _ => false,
    }
}

/// Append `data` to the read-ahead `v`, the taken bytes dropped first once
/// they outweigh the unread ones.
fn rd_push(v: &mut Vec<u8>, data: &[u8]) {
    if v.len() < RD_HEAD {
        rd_clear(v);
    }
    let at = rd_start(v);
    if at > RD_HEAD && at - RD_HEAD >= v.len() - at {
        v.drain(RD_HEAD..at);
        v[..RD_HEAD].copy_from_slice(&(RD_HEAD as u64).to_le_bytes());
    }
    v.extend_from_slice(data);
}

/// How many bytes of read-ahead `inst` holds.
fn rdbuf_len(inst: &crate::types::PyInstance) -> usize {
    rd_cell(inst).map_or(0, |b| rd_unread(&b.borrow()).len())
}

/// A copy of `inst`'s read-ahead.
fn rdbuf_get(inst: &crate::types::PyInstance) -> Vec<u8> {
    rd_cell(inst).map_or_else(Vec::new, |b| rd_unread(&b.borrow()).to_vec())
}

/// Replace `inst`'s read-ahead with `data`.
fn rdbuf_set(inst: &crate::types::PyInstance, data: &[u8]) {
    match rd_cell(inst) {
        Some(b) => {
            let mut v = b.borrow_mut();
            rd_clear(&mut v);
            v.extend_from_slice(data);
        }
        None => {
            let mut v = Vec::with_capacity(RD_HEAD + data.len());
            rd_clear(&mut v);
            v.extend_from_slice(data);
            tw_put(inst, TwHot::ReadAhead, Object::new_bytearray(v));
        }
    }
}

/// `inst`'s read-ahead, taken whole.
fn rdbuf_take_all(inst: &crate::types::PyInstance) -> Vec<u8> {
    match rd_cell(inst) {
        Some(b) => {
            let mut v = b.borrow_mut();
            let out = rd_unread(&v).to_vec();
            rd_clear(&mut v);
            out
        }
        None => Vec::new(),
    }
}

/// The configured buffer size (`DEFAULT_BUFFER_SIZE` when not stored), used by
/// the faithful `_pyio`-style buffered read/write algorithms.
fn bw_buffer_size(inst: &crate::types::PyInstance) -> usize {
    match tw_field(inst, TwHot::BufSize) {
        Some(Object::Int(n)) if n > 0 => n as usize,
        _ => BW_CHUNK,
    }
}

/// Pending write-buffer bytes for `BufferedWriter`/`BufferedRandom`.
/// (They live in the instance as one `bytearray`, `_wrbuf`, that a write
/// appends to in place: as a `bytes` copied out and stored back, each small
/// write copied everything pending several times.)
fn wr_cell(inst: &crate::types::PyInstance) -> Option<Rc<RefCell<Vec<u8>>>> {
    match tw_field(inst, TwHot::WriteBuf) {
        Some(Object::ByteArray(b)) => Some(b),
        _ => None,
    }
}

/// How many bytes `inst` holds for its raw stream.
fn wrbuf_len(inst: &crate::types::PyInstance) -> usize {
    wr_cell(inst).map_or(0, |b| b.borrow().len())
}

/// A copy of `inst`'s pending bytes.
fn wrbuf_get(inst: &crate::types::PyInstance) -> Vec<u8> {
    wr_cell(inst).map_or_else(Vec::new, |b| b.borrow().clone())
}

/// Replace `inst`'s pending bytes with `data`.
fn wrbuf_set(inst: &crate::types::PyInstance, data: &[u8]) {
    match wr_cell(inst) {
        Some(b) => {
            let mut v = b.borrow_mut();
            v.clear();
            v.extend_from_slice(data);
        }
        None => tw_put(inst, TwHot::WriteBuf, Object::new_bytearray(data.to_vec())),
    }
}

/// One read from the underlying raw stream.
///
/// Returns `Ok(None)` to signal "would block / no data available yet" (a raw
/// `read()` returning `None`), mirroring CPython's `nodata_val` handling.
/// `n == None` means "read all currently available" (`raw.read()` with no
/// argument); `Some(k)` requests at most `k` bytes.
fn raw_read(target: &RawTarget, n: Option<usize>) -> Result<Option<Vec<u8>>, RuntimeError> {
    match target {
        RawTarget::Native(raw) => Ok(Some(raw.read_bytes(n)?)),
        RawTarget::Py(raw) => {
            let res = match n {
                None => py_call(raw, "read", &[])?,
                Some(k) => py_call(raw, "read", &[Object::Int(k as i64)])?,
            };
            if matches!(res, Object::None) {
                Ok(None)
            } else {
                let bytes = res.as_bytes_view().unwrap_or_default();
                // A raw stream that returns more than requested is misbehaving
                // (`test_misbehaved_io`): CPython raises OSError.
                if let Some(req) = n {
                    if bytes.len() > req {
                        return Err(crate::error::os_error(format!(
                            "raw read() returned invalid length {} (should have been between 0 and {})",
                            bytes.len(),
                            req
                        )));
                    }
                }
                Ok(Some(bytes))
            }
        }
    }
}

/// How long a raw read's buffer a thread keeps for the next one (see
/// [`py_raw_readinto`]).
const RD_SCRATCH_KEEP: usize = 1 << 18;

thread_local! {
    /// Buffers past reads from Python raw streams filled (see
    /// [`py_raw_readinto`]): one for each level of streams over streams.
    static RD_SCRATCH: crate::gil::ReleaseUnderGil<RefCell<Vec<Rc<RefCell<Vec<u8>>>>>> =
        const { crate::gil::ReleaseUnderGil::new(RefCell::new(Vec::new())) };
}

/// How many of them a thread keeps.
const RD_SCRATCH_LEVELS: usize = 3;

/// One `readinto` of up to `to_read` bytes from a Python raw stream `raw`,
/// returning the bytes read, or `None` for "would block". The `bytearray`
/// the raw fills is kept by the thread and handed out again (with what the
/// last read left in it, as CPython's buffer holds) once nothing else
/// holds it, where each reader zero-filled one of the whole buffer size of
/// its own, 128 KiB for a file of a few bytes.
fn py_raw_readinto(raw: &Object, to_read: usize) -> Result<Option<Vec<u8>>, RuntimeError> {
    let free = |b: &Rc<RefCell<Vec<u8>>>| Rc::strong_count(b) == 1 && Rc::weak_count(b) == 0;
    let kept = RD_SCRATCH.try_with(|k| {
        let mut k = k.borrow_mut();
        k.iter().position(free).map(|i| k.swap_remove(i))
    });
    let buf = match kept.ok().flatten() {
        Some(b) => {
            // (A longer one is cut, a shorter one zero-filled past what it
            // has held.)
            b.borrow_mut().resize(to_read, 0);
            b
        }
        None => Rc::new(RefCell::new(vec![0u8; to_read])),
    };
    let r = raw_readinto_buf(raw, &buf, to_read);
    // (One the raw kept, or a failed read's traceback still names, is free
    // once that lets go; with no room, one still held goes.)
    if to_read <= RD_SCRATCH_KEEP {
        let gone = RD_SCRATCH.try_with(|k| {
            let mut k = k.borrow_mut();
            if k.len() < RD_SCRATCH_LEVELS {
                k.push(buf);
                return None;
            }
            let i = k.iter().position(|b| !free(b))?;
            Some(std::mem::replace(&mut k[i], buf))
        });
        drop(gone);
    }
    r
}

/// [`py_raw_readinto`]'s read into `buf`, of `to_read` bytes.
fn raw_readinto_buf(
    raw: &Object,
    buf: &Rc<RefCell<Vec<u8>>>,
    to_read: usize,
) -> Result<Option<Vec<u8>>, RuntimeError> {
    let res = {
        let buf = Object::ByteArray(buf.clone());
        py_call(raw, "readinto", std::slice::from_ref(&buf))?
    };
    if matches!(res, Object::None) {
        return Ok(None);
    }
    // CPython's `_bufferedreader_raw_read` coerces the result via
    // `__index__`; a non-integer return (`test_bad_readinto_type`)
    // surfaces as `OSError` chained (`__cause__`) from the `TypeError`.
    let n = match crate::builtins::coerce_index_i64(&res) {
        Ok(v) => v,
        Err(te) => {
            return Err(chain_cause(
                crate::error::os_error("raw readinto() failed"),
                te,
            ));
        }
    };
    // A negative or over-long count (`test_bad_readinto_value`,
    // `test_misbehaved_io_read`) is `OSError` with no `__cause__`.
    if n < 0 || n as usize > to_read {
        return Err(crate::error::os_error(format!(
            "raw readinto() returned invalid length {n} (should have been between 0 and {to_read})"
        )));
    }
    let b = buf.borrow();
    // (A raw that resized the buffer gave what is left of it.)
    Ok(Some(b[..(n as usize).min(b.len())].to_vec()))
}

/// Chain `cause` as the explicit `__cause__` of `primary` (CPython's
/// `_PyErr_FormatFromCause`). Used when a misbehaving raw `readinto` return
/// value cannot be coerced to an integer.
fn chain_cause(primary: RuntimeError, cause: RuntimeError) -> RuntimeError {
    match (primary, cause) {
        (RuntimeError::PyException(mut p), RuntimeError::PyException(c)) => {
            if let Object::Instance(inst) = &p.instance {
                inst.slot_set("__cause__", c.instance.clone());
                // Explicit cause suppresses implicit `__context__` rendering.
                inst.slot_set("__suppress_context__", Object::Bool(true));
            }
            p.cause = Some(Box::new(c));
            RuntimeError::PyException(p)
        }
        (p, _) => p,
    }
}

/// One `readinto`-based refill of up to `to_read` bytes, returning the bytes
/// actually read (`None` ⇒ the raw read would block). CPython's C buffered
/// reader *always* refills via `raw.readinto` (never `raw.read`), so misbehaving
/// raw streams are caught here (`test_misbehaved_io_read`, `test_bad_readinto_*`).
fn bw_fill_raw(target: &RawTarget, to_read: usize) -> Result<Option<Vec<u8>>, RuntimeError> {
    if to_read == 0 {
        return Ok(Some(Vec::new()));
    }
    match target {
        RawTarget::Native(raw) => {
            let mut data = raw.read_bytes(Some(to_read))?;
            data.truncate(to_read);
            Ok(Some(data))
        }
        RawTarget::Py(raw) => py_raw_readinto(raw, to_read),
    }
}

/// One write to the underlying raw stream, returning the count written or
/// `None` for "would block".
fn raw_write(target: &RawTarget, data: &[u8]) -> Result<Option<usize>, RuntimeError> {
    match target {
        RawTarget::Native(raw) => Ok(Some(raw.write_bytes(data)?)),
        RawTarget::Py(raw) => {
            let res = py_call(raw, "write", &[Object::new_bytes(data)])?;
            if matches!(res, Object::None) {
                return Ok(None);
            }
            // `_bufferedwriter_raw_write`: a non-integer return is `OSError`
            // chained from the `TypeError`; a count outside `[0, len]`
            // (a misbehaving raw doubling its byte count, `test_misbehaved_io`)
            // is a bare `OSError`.
            let n = match crate::builtins::coerce_index_i64(&res) {
                Ok(v) => v,
                Err(te) => {
                    return Err(chain_cause(
                        crate::error::os_error("raw write() failed"),
                        te,
                    ));
                }
            };
            if n < 0 || n as usize > data.len() {
                return Err(crate::error::os_error(format!(
                    "raw write() returned invalid length {} (should have been between 0 and {})",
                    n,
                    data.len()
                )));
            }
            Ok(Some(n as usize))
        }
    }
}

/// For a BOM-prefixing encoding (`utf-16`, `utf-32`, `utf-8-sig` with no
/// explicit byte order), return the **continuation** encoding to use after the
/// first write — the BOM-less variant. CPython's incremental encoders emit the
/// BOM exactly once at the start of the stream, then switch to the native
/// byte-order codec; we reproduce that with a `_start_of_stream` flag plus this
/// mapping. Returns `None` for encodings that never write a BOM (their writes
/// are stateless).
fn bom_continuation(encoding: &str) -> Option<&'static str> {
    match encoding_key_for(encoding).as_str() {
        // WeavePy encodes byte-order-less utf-16/utf-32 as little-endian
        // (matching its x86_64/aarch64 targets), so the continuation is the
        // little-endian codec.
        "utf16" => Some("utf-16-le"),
        "utf32" => Some("utf-32-le"),
        "utf8sig" => Some("utf-8"),
        _ => None,
    }
}

/// Normalise an encoding name to the compact key `bom_continuation` matches on
/// (lower-case, `-`/`_`/spaces removed), mirroring `codecs_mod::encoding_key`.
fn encoding_key_for(encoding: &str) -> String {
    encoding
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | ' '))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Read the underlying buffer's current byte offset, if it is seekable. Used at
/// construction to decide whether a BOM-prefixing encoder is genuinely at the
/// start of the stream (CPython's `encoding_start_of_stream` init logic): a
/// `TextIOWrapper` opened in append mode, or over a non-empty seekable buffer
/// already positioned past byte 0, must *not* re-emit the BOM.
fn tw_buffer_tell(inst: &crate::types::PyInstance) -> Option<i64> {
    match tw_buffer_target(inst).ok()? {
        RawTarget::Native(file) => file.seek(0, 1).ok().map(|p| p as i64),
        RawTarget::Py(buffer) => {
            let seekable = py_call(&buffer, "seekable", &[])
                .map(|r| r.is_truthy())
                .unwrap_or(false);
            if !seekable {
                return None;
            }
            match py_call(&buffer, "tell", &[]) {
                Ok(Object::Int(n)) => Some(n),
                _ => None,
            }
        }
    }
}

fn tw_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    {
        // Room for the fields set below and by a first read, so the dict doesn't grow
        // twice on the way.
        let mut d = inst.dict_cell().borrow_mut();
        if d.is_empty() {
            d.reserve(24);
        }
    }
    // CPython clears `self->ok` at the top of `__init__` and only sets it once
    // initialisation fully succeeds. A failed re-init (`test_initialization`:
    // `__init__(..., newline='xyzzy')`) therefore leaves the object
    // *uninitialised*, so a subsequent `read()` raises `ValueError`.
    tw_put(&inst, TwHot::Init, Object::Bool(false));
    let positional = &args[1..];
    let kw = |name: &str| {
        kwargs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let buffer = positional
        .first()
        .cloned()
        .or_else(|| kw("buffer"))
        .ok_or_else(|| type_error("TextIOWrapper() missing required argument 'buffer'"))?;
    // encoding (positional index 1 or keyword); `None`/missing → utf-8.
    let encoding = positional.get(1).cloned().or_else(|| kw("encoding"));
    let encoding = match encoding {
        Some(Object::Str(s)) => {
            // An embedded NUL can't name a codec (`test_constructor`:
            // `encoding='utf-8\0'` → ValueError).
            if s.contains('\0') {
                return Err(value_error("embedded null character"));
            }
            resolve_locale_encoding(s.as_ref())
        }
        // `None`/missing: UTF-8 under UTF-8 mode, else the locale encoding —
        // reported under its codeset name (`_Py_GetLocaleEncoding`; "UTF-8"
        // on a UTF-8 host locale, `test_io.test_default_encoding`).
        Some(Object::None) | None => {
            if crate::vm_singletons::utf8_mode() {
                "utf-8".to_owned()
            } else {
                crate::stdlib::locale_mod::current_codeset()
            }
        }
        // A lone-surrogate encoding name can't be UTF-8-encoded for the codec
        // lookup, so CPython raises `UnicodeEncodeError` (not `TypeError`):
        // `test_constructor`: `encoding='\udcfe'`.
        Some(Object::WStr(cps)) => {
            crate::stdlib::codecs_mod::encode_codepoints(&cps, "utf-8", "strict")?;
            unreachable!("WStr always carries a lone surrogate")
        }
        // The C `TextIOWrapper` raises `TypeError` for a non-str encoding
        // (`test_constructor`: `encoding=42`).
        Some(other) => {
            return Err(type_error(format!(
                "TextIOWrapper() argument 'encoding' must be str or None, not {}",
                other.type_name_owned()
            )))
        }
    };
    // CPython resolves the codec in `TextIOWrapper.__init__`, so an unknown
    // encoding raises `LookupError` at construction (e.g.
    // `SpooledTemporaryFile(mode='w+', encoding='bad-encoding')`). A codec that
    // is not a *text* encoding (`hex`, `base64`) raises `LookupError("… is not a
    // text encoding")` (`test_non_text_encoding_codecs_are_rejected`).
    crate::stdlib::io_full::validate_text_encoding(&encoding)?;
    let errors = positional.get(2).cloned().or_else(|| kw("errors"));
    let errors = match &errors {
        Some(Object::Str(s)) => {
            if s.contains('\0') {
                return Err(value_error("embedded null character"));
            }
            // Under `-X dev` CPython's TextIOWrapper validates the handler
            // eagerly (`test_check_encoding_errors`).
            crate::stdlib::codecs_mod::check_text_errors(s.as_ref())?;
            s.to_string()
        }
        Some(Object::None) | None => "strict".to_owned(),
        // A lone-surrogate error-handler name can't be UTF-8-encoded either, so
        // the C constructor raises `UnicodeEncodeError` (`test_constructor`:
        // `errors='\udcfe'`).
        Some(Object::WStr(cps)) => {
            crate::stdlib::codecs_mod::encode_codepoints(cps, "utf-8", "strict")?;
            unreachable!("WStr always carries a lone surrogate")
        }
        Some(other) => {
            return Err(type_error(format!(
                "TextIOWrapper() argument 'errors' must be str or None, not {}",
                other.type_name_owned()
            )))
        }
    };
    let newline = positional.get(3).cloned().or_else(|| kw("newline"));
    // Validate `newline=` (CPython rejects anything other than the five legal
    // values at construction). A non-str, non-None `newline` is a `TypeError`
    // (`test_constructor`: `newline=42`).
    match &newline {
        Some(Object::Str(s)) => {
            if !matches!(s.as_ref(), "" | "\n" | "\r" | "\r\n") {
                return Err(value_error(format!(
                    "illegal newline value: {}",
                    s.as_ref()
                )));
            }
        }
        Some(Object::None) | None => {}
        // A lone-surrogate `newline` is a `str` (so not a `TypeError`) but never
        // one of the five legal values → `ValueError` (`test_constructor`:
        // `newline='\udcfe'`).
        Some(Object::WStr(_)) => {
            return Err(value_error("illegal newline value"));
        }
        Some(other) => {
            return Err(type_error(format!(
                "TextIOWrapper() argument 'newline' must be str or None, not {}",
                other.type_name_owned()
            )))
        }
    }
    let line_buffering = positional
        .get(4)
        .cloned()
        .or_else(|| kw("line_buffering"))
        .map(|v| v.is_truthy())
        .unwrap_or(false);
    let write_through = positional
        .get(5)
        .cloned()
        .or_else(|| kw("write_through"))
        .map(|v| v.is_truthy())
        .unwrap_or(false);
    tw_put(&inst, TwHot::Buffer, buffer);
    tw_put(&inst, TwHot::Encoding, Object::from_str(encoding.clone()));
    tw_set(&inst, "errors", Object::from_str(errors));
    tw_put(&inst, TwHot::Newline, newline.unwrap_or(Object::None));
    // `newlines` starts `None` and is populated as terminators are read.
    tw_set(&inst, "newlines", Object::None);
    tw_set(&inst, "_detached", Object::Bool(false));
    tw_put(&inst, TwHot::LineBuffering, Object::Bool(line_buffering));
    tw_put(&inst, TwHot::WriteThrough, Object::Bool(write_through));
    // CPython's default text-layer read chunk (`_CHUNK_SIZE`); user-settable
    // and read back by `test_io.test_internal_buffer_size`.
    tw_put(&inst, TwHot::Chunk, Object::Int(8192));
    // BOM-once bookkeeping: a fresh stream emits the BOM on the first write,
    // but an encoder constructed over a buffer already positioned past byte 0
    // (append mode, or `r+` after a prior write) must not (CPython's
    // `encoding_start_of_stream`). A *non-seekable* buffer (`tell` is
    // unavailable) never gets the BOM either — CPython only sets
    // `encoding_start_of_stream` for seekable buffers, which is why bz2/xz
    // compressed utf-16/32 files come out BOM-less (pandas GH 35681 warns
    // about exactly this).
    let start_of_stream = if bom_continuation(&encoding).is_some() {
        tw_buffer_tell(&inst).map(|p| p == 0).unwrap_or(false)
    } else {
        true
    };
    tw_put(&inst, TwHot::Start, Object::Bool(start_of_stream));
    // Fresh stream: no pending text-layer write bytes yet.
    tw_pending_set(&inst, Vec::new());
    // Initialisation fully succeeded — the object is now usable.
    tw_put(&inst, TwHot::Init, Object::Bool(true));
    Ok(Object::None)
}

/// CPython's `newline` modes for `TextIOWrapper`, controlling how line
/// endings are recognised on read and translated on write.
#[derive(Clone, Copy, PartialEq)]
enum NewlineMode {
    /// `newline=None` — universal: recognise `\r`, `\r\n`, `\n`; translate
    /// every recognised ending to `\n` on read, and `\n`→`os.linesep` on
    /// write (a no-op on Unix targets).
    Universal,
    /// `newline=''` — universal recognition on read, but **no** translation.
    Passthrough,
    /// `newline='\n'` — only `\n` is a line ending; no translation.
    Lf,
    /// `newline='\r'` — only `\r` is a line ending; `\n`→`\r` on write.
    Cr,
    /// `newline='\r\n'` — only `\r\n` is a line ending; `\n`→`\r\n` on write.
    CrLf,
}

fn tw_newline_mode(inst: &crate::types::PyInstance) -> NewlineMode {
    match tw_field(inst, TwHot::Newline) {
        Some(Object::Str(s)) => match &*s {
            "" => NewlineMode::Passthrough,
            "\n" => NewlineMode::Lf,
            "\r" => NewlineMode::Cr,
            "\r\n" => NewlineMode::CrLf,
            // An invalid `newline=` would have been rejected at construction;
            // fall back to universal so reads still make progress.
            _ => NewlineMode::Universal,
        },
        _ => NewlineMode::Universal,
    }
}

// CPython's `IncrementalNewlineDecoder` records which line terminators it has
// seen so `TextIOWrapper.newlines` can report them. The flags are OR-ed as
// terminators are decoded and mapped to `None`/str/tuple on read.
const SEEN_CR: i64 = 1;
const SEEN_LF: i64 = 2;
const SEEN_CRLF: i64 = 4;

/// Map the OR-ed `SEEN_*` bitmask to CPython's `TextIOWrapper.newlines`
/// value: `None` when nothing was seen, a single string for one terminator,
/// or a `(\r, \n, \r\n)`-ordered tuple of those present.
fn newlines_value(mask: i64) -> Object {
    let mut parts: Vec<Object> = Vec::new();
    if mask & SEEN_CR != 0 {
        parts.push(Object::from_static("\r"));
    }
    if mask & SEEN_LF != 0 {
        parts.push(Object::from_static("\n"));
    }
    if mask & SEEN_CRLF != 0 {
        parts.push(Object::from_static("\r\n"));
    }
    match parts.len() {
        0 => Object::None,
        1 => parts.into_iter().next().unwrap(),
        _ => Object::new_tuple(parts),
    }
}

/// Scan the *untranslated* source text just consumed by a read and fold the
/// terminators it contains into the wrapper's `newlines` state. Only the
/// universal-recognition modes (`newline=None` and `newline=''`) track
/// newlines, matching CPython; the explicit modes leave `newlines` `None`.
fn tw_record_newlines(inst: &crate::types::PyInstance, src: &str) {
    if src.is_empty() {
        return;
    }
    let mut mask = match tw_field(inst, TwHot::Seen) {
        Some(Object::Int(n)) => n,
        _ => 0,
    };
    let known = mask;
    let b = src.as_bytes();
    let mut i = 0;
    // (Each terminator seen is looked for no more.)
    while mask != SEEN_CR | SEEN_LF | SEEN_CRLF {
        let next = if mask & SEEN_LF != 0 {
            memchr::memchr(b'\r', &b[i..])
        } else {
            memchr::memchr2(b'\n', b'\r', &b[i..])
        };
        let Some(at) = next.map(|n| n + i) else { break };
        i = at + 1;
        mask |= match (b[at], b.get(i)) {
            (b'\r', Some(b'\n')) => {
                i += 1;
                SEEN_CRLF
            }
            (b'\r', _) => SEEN_CR,
            _ => SEEN_LF,
        };
    }
    if mask == known && mask != 0 {
        return;
    }
    tw_put(inst, TwHot::Seen, Object::Int(mask));
    tw_set(inst, "newlines", newlines_value(mask));
}

/// Translate decoded text on read under universal-newline mode (`\r\n` and
/// lone `\r` both become `\n`), stopping after `max_chars` output characters
/// if given. Returns the translated text and the number of **source bytes**
/// consumed so the caller can advance its cursor.
fn translate_universal(s: &str, max_chars: Option<usize>) -> (std::borrow::Cow<'_, str>, usize) {
    // (Text without a `\r` is its own translation.)
    let (taken, len) = take_chars(s, max_chars);
    if memchr::memchr(b'\r', taken.as_bytes()).is_none() {
        return (std::borrow::Cow::Borrowed(taken), len);
    }
    if max_chars.is_none() {
        // (What lies between two carriage returns is copied whole.)
        let mut out = String::with_capacity(len);
        let mut rest = taken;
        while let Some(at) = memchr::memchr(b'\r', rest.as_bytes()) {
            out.push_str(&rest[..at]);
            out.push('\n');
            let after = &rest[at + 1..];
            rest = after.strip_prefix('\n').unwrap_or(after);
        }
        out.push_str(rest);
        return (std::borrow::Cow::Owned(out), len);
    }
    let mut out = String::with_capacity(len);
    let mut out_count = 0usize;
    let mut consumed = 0usize;
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        match c {
            '\r' => {
                out.push('\n');
                if let Some(&(j, '\n')) = iter.peek() {
                    iter.next();
                    consumed = j + 1;
                } else {
                    consumed = i + 1;
                }
            }
            other => {
                out.push(other);
                consumed = i + other.len_utf8();
            }
        }
        out_count += 1;
        if max_chars.is_some_and(|m| out_count >= m) {
            break;
        }
    }
    (std::borrow::Cow::Owned(out), consumed)
}

/// Take up to `max_chars` characters from `s` verbatim (no newline
/// translation). Returns the slice and the number of bytes consumed.
fn take_chars(s: &str, max_chars: Option<usize>) -> (&str, usize) {
    match max_chars {
        None => (s, s.len()),
        Some(m) => {
            let end = s.char_indices().nth(m).map(|(i, _)| i).unwrap_or(s.len());
            (&s[..end], end)
        }
    }
}

/// Find the first line in `s` (including its terminator) per the given
/// newline mode. Returns the line slice and the number of bytes it spans.
/// `\r`/`\n` only ever appear as themselves in UTF-8/ASCII/Latin-1, so a
/// byte scan is safe.
fn find_line(s: &str, mode: NewlineMode) -> (&str, usize) {
    let b = s.as_bytes();
    let span = match mode {
        NewlineMode::Lf => memchr::memchr(b'\n', b).map(|k| k + 1),
        NewlineMode::Cr => memchr::memchr(b'\r', b).map(|k| k + 1),
        NewlineMode::CrLf => memchr::memmem::find(b, b"\r\n").map(|k| k + 2),
        NewlineMode::Universal | NewlineMode::Passthrough => {
            memchr::memchr2(b'\n', b'\r', b).map(|k| {
                if b[k] == b'\r' && b.get(k + 1) == Some(&b'\n') {
                    k + 2
                } else {
                    k + 1
                }
            })
        }
    };
    let end = span.unwrap_or(s.len());
    (&s[..end], end)
}

/// `True` when `s` already contains a complete logical line terminator for the
/// given newline `mode`. Used by the streaming (non-seekable) `readline` path
/// to decide whether another raw chunk must be pulled from the buffer. A
/// *trailing* lone `\r` in universal mode is deliberately treated as "not
/// ready" — it may be the front half of a `\r\n` split across two reads, and
/// CPython's incremental newline decoder holds it back until the following byte
/// (or EOF) settles whether it is a bare `\r` or the start of `\r\n`.
fn streaming_line_ready(s: &str, mode: NewlineMode) -> bool {
    let b = s.as_bytes();
    match mode {
        NewlineMode::Lf => memchr::memchr(b'\n', b).is_some(),
        NewlineMode::Cr => memchr::memchr(b'\r', b).is_some(),
        NewlineMode::CrLf => memchr::memmem::find(b, b"\r\n").is_some(),
        // (A last `\r` may be half of a `\r\n`.)
        NewlineMode::Universal | NewlineMode::Passthrough => {
            memchr::memchr2(b'\n', b'\r', b).is_some_and(|p| b[p] == b'\n' || p + 1 < b.len())
        }
    }
}

/// Length of the largest prefix of `b` that does **not** end in the middle of a
/// multi-byte UTF-8 sequence, so the prefix can be decoded now and a partial
/// tail held back for the next chunk. Only meaningful for UTF-8; single-byte
/// codecs never split a code point, and the rare UTF-16/32 split-unit case is
/// accepted as a limitation (the whole buffer is decoded for those).
fn utf8_complete_prefix_len(b: &[u8]) -> usize {
    let n = b.len();
    if n == 0 {
        return 0;
    }
    // Walk back over up to three continuation bytes (0b10xxxxxx) to the lead.
    let mut i = n;
    let mut steps = 0;
    while i > 0 && (b[i - 1] & 0xC0) == 0x80 && steps < 3 {
        i -= 1;
        steps += 1;
    }
    if i == 0 {
        // Window is all continuation bytes — no lead to anchor on; let the
        // decoder report the error rather than holding back forever.
        return n;
    }
    let lead = b[i - 1];
    let need = if lead < 0x80 {
        1
    } else if lead >> 5 == 0b110 {
        2
    } else if lead >> 4 == 0b1110 {
        3
    } else if lead >> 3 == 0b11110 {
        4
    } else {
        1 // invalid lead byte; treat as one and let the decoder report it
    };
    let have = n - (i - 1);
    if have >= need {
        n
    } else {
        i - 1
    }
}

/// Whether `encoding` is a UTF-8 variant, for which incremental decoding must
/// hold back a partial trailing sequence between chunks.
fn encoding_is_utf8(encoding: &str) -> bool {
    let e: String = encoding
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(e.as_str(), "utf8" | "utf8sig" | "u8" | "cp65001")
}

/// Materialise the underlying binary stream into a decoded character buffer
/// on first read. CPython's `TextIOWrapper` keeps an incrementally-decoded
/// snapshot buffer and serves `read`/`readline` from it; we read the whole
/// (finite) stream once and cache the decoded text plus a byte cursor. The
/// text is stored **untranslated** so newline handling can be applied per
/// the mode at serve time.
/// Drain all bytes from a Python buffer object. CPython's `TextIOWrapper`
/// fills its decode chunk via `self.buffer.read1(self._CHUNK_SIZE)` when the
/// buffer exposes `read1` (`_has_read1`), only falling back to `read()`
/// otherwise. A mock whose `read`/`read1` *requires* a size argument
/// (`test_io.MemviewBytesIO`) therefore must be driven with `read1(CHUNK_SIZE)`
/// — calling a bare `read()` would raise `TypeError`.
fn tw_read_all_from_py(
    inst: &crate::types::PyInstance,
    buffer: &Object,
) -> Result<Vec<u8>, RuntimeError> {
    let chunk = match tw_field(inst, TwHot::Chunk) {
        Some(Object::Int(n)) if n > 0 => n,
        _ => 8192,
    };
    let has_read1 = crate::vm_singletons::current_interpreter_ptr()
        .map(|ptr| {
            // SAFETY: published by the enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            interp.load_attr_public(buffer, "read1").is_ok()
        })
        .unwrap_or(false);
    // CPython's `_read_chunk` always passes the chunk size (`read1(CHUNK_SIZE)`
    // or `read(CHUNK_SIZE)`) and loops until EOF — a raw stream (`MockRawIO`)
    // returns one queued block per call, so a single `read(CHUNK_SIZE)` is *not*
    // the whole stream (`test_rawio`). Loop the sized read until it yields no
    // more bytes.
    let method = if has_read1 { "read1" } else { "read" };
    let mut out: Vec<u8> = Vec::new();
    loop {
        let part_obj = py_call(buffer, method, &[Object::Int(chunk)])?;
        // A buffer whose `read` yields a non-bytes object (e.g. wrapping a
        // `StringIO` in a `TextIOWrapper`) is a `TypeError`, not a silent
        // empty read (`test_io.test_read_nonbytes`).
        let part = match &part_obj {
            Object::None => break,
            _ => match part_obj.as_bytes_view() {
                Some(b) => b,
                None => {
                    return Err(type_error(format!(
                        "underlying read() should have returned a bytes-like object, not '{}'",
                        part_obj.type_name_owned()
                    )))
                }
            },
        };
        if part.is_empty() {
            break;
        }
        out.extend_from_slice(&part);
    }
    Ok(out)
}

fn tw_ensure_decoded(inst: &Rc<crate::types::PyInstance>) -> Result<(), RuntimeError> {
    if matches!(tw_field(inst, TwHot::DecDone), Some(Object::Bool(true))) {
        return Ok(());
    }
    // A non-seekable stream (socket/pipe) is decoded *incrementally* — the
    // snapshot is grown one raw chunk at a time by `tw_fill_chunk`, driven
    // lazily from `read`/`readline`. Once initialised, this function is a no-op
    // for those streams; the eager full-drain below would block forever on an
    // EOF that an interactive peer never sends.
    if tw_is_streaming(inst) {
        return Ok(());
    }
    // Flush any pending text-layer writes before reading back through the buffer
    // (CPython's read path runs `_writeflush` first on an r+ stream).
    tw_writeflush(inst)?;
    if !tw_buffer_seekable(inst) {
        tw_init_stream(inst);
        return Ok(());
    }
    // Record the underlying byte position the snapshot starts at, so `tell()`
    // can map a character offset back to a byte cookie (`_dec_start +
    // encoded-length-of-consumed-chars`) even though we drain the whole buffer
    // eagerly (`test_io.test_issue1395_5`).
    let (raw, start) = match tw_buffer_target(inst)? {
        RawTarget::Native(file) => {
            // A buffer that yields *text* (a `StringIO`/text stream) instead of
            // bytes is a `TypeError` — `TextIOWrapper` decodes bytes, so
            // `TextIOWrapper(StringIO('a'))` must raise rather than re-encode
            // (`test_io.test_read_nonbytes`).
            if matches!(
                file.io_kind.get(),
                crate::object::IoKind::Text | crate::object::IoKind::StringIO
            ) {
                return Err(type_error(
                    "underlying read() should have returned a bytes-like object, not 'str'",
                ));
            }
            let start = file.tell().map(|p| p as i64).unwrap_or(0);
            (file.read_bytes(None)?, start)
        }
        RawTarget::Py(buffer) => {
            let start = match py_call(&buffer, "tell", &[]) {
                Ok(Object::Int(n)) => n,
                _ => 0,
            };
            (tw_read_all_from_py(inst, &buffer)?, start)
        }
    };
    let encoding = tw_encoding(inst);
    let errors = tw_errors(inst);
    tw_check_bom(&encoding, &raw)?;
    // Decode to an `Object` so lone surrogates from `surrogateescape`/
    // `surrogatepass` survive as a `WStr` (PEP 383). The snapshot itself is
    // stored as a Rust `String` with surrogates *bridged* into the PUA window
    // so the existing char-offset slicing in `tw_read`/`tw_readline` keeps
    // working; the output is un-bridged back to a `WStr` on the way out. A
    // surrogate-free decode takes the verbatim fast path (`bridge_*` is
    // identity), so non-surrogate streams are byte-for-byte unchanged.
    // Text-model codec check happened at wrapper construction; per-read codec
    // calls must not repeat it (`test_io.test_illegal_decoder`).
    let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
    let text_obj = crate::stdlib::codecs_mod::decode_bytes_obj(&raw, &encoding, &errors)?;
    let is_wstr = matches!(text_obj, Object::WStr(_));
    let text = match text_obj {
        Object::Str(_) => text_obj,
        _ => Object::from_str(crate::builtins::bridge_str_of(&text_obj).unwrap_or_default()),
    };
    tw_put(inst, TwHot::DecBuf, text);
    tw_put(inst, TwHot::DecWstr, Object::Bool(is_wstr));
    tw_put(inst, TwHot::DecPos, Object::Int(0));
    tw_set(inst, "_dec_start", Object::Int(start));
    tw_put(inst, TwHot::DecDone, Object::Bool(true));
    Ok(())
}

/// CPython's `encodings.utf_16`/`utf_32` incremental decoders (the ones
/// `TextIOWrapper` drives) *require* a byte order mark when the encoding
/// doesn't name an endianness: a stream of two or more bytes that doesn't
/// open with the BOM raises `UnicodeError("UTF-16 stream does not start
/// with BOM")`. The one-shot `bytes.decode("utf-16")` falls back to native
/// order instead — so this check lives in the text-wrapper read path only
/// (pandas warns that bz2/xz never write the BOM and asserts the read
/// fails, GH 35681).
fn tw_check_bom(encoding: &str, raw: &[u8]) -> Result<(), RuntimeError> {
    let key = encoding_key_for(encoding);
    let (label, bom_len) = match key.as_str() {
        "utf16" => ("UTF-16", 2),
        "utf32" => ("UTF-32", 4),
        _ => return Ok(()),
    };
    if raw.len() < bom_len {
        return Ok(());
    }
    let has_bom = match bom_len {
        2 => raw[..2] == [0xFF, 0xFE] || raw[..2] == [0xFE, 0xFF],
        _ => raw[..4] == [0xFF, 0xFE, 0x00, 0x00] || raw[..4] == [0x00, 0x00, 0xFE, 0xFF],
    };
    if has_bom {
        return Ok(());
    }
    Err(RuntimeError::PyException(
        crate::error::PyException::from_builtin(
            "UnicodeError",
            format!("{label} stream does not start with BOM"),
        ),
    ))
}

/// `True` once the decode snapshot is in incremental/streaming mode (the
/// underlying buffer is non-seekable, so chunks are pulled on demand rather
/// than drained to EOF up front).
fn tw_is_streaming(inst: &crate::types::PyInstance) -> bool {
    matches!(tw_get(inst, "_dec_stream"), Some(Object::Bool(true)))
}

/// `True` once the underlying stream has reported EOF and the snapshot is
/// complete (no more chunks will arrive).
fn tw_dec_is_done(inst: &crate::types::PyInstance) -> bool {
    matches!(tw_field(inst, TwHot::DecDone), Some(Object::Bool(true)))
}

/// Is the underlying buffer seekable? Probed through the buffer object's own
/// `seekable()` so a monkeypatched/Python stream is honoured. Anything that
/// cannot answer is *assumed seekable*, preserving the historical eager-drain
/// behaviour for in-memory and file streams (only a definite `False` opts into
/// the incremental path).
fn tw_buffer_seekable(inst: &crate::types::PyInstance) -> bool {
    match tw_field(inst, TwHot::Buffer) {
        Some(buf) => match py_call(&buf, "seekable", &[]) {
            Ok(o) => o.is_truthy(),
            Err(_) => true,
        },
        None => true,
    }
}

/// Initialise an empty incremental decode snapshot for a non-seekable stream.
fn tw_init_stream(inst: &crate::types::PyInstance) {
    tw_put(inst, TwHot::DecBuf, Object::from_str(String::new()));
    tw_put(inst, TwHot::DecPos, Object::Int(0));
    tw_put(inst, TwHot::DecWstr, Object::Bool(false));
    tw_set(inst, "_dec_partial", Object::new_bytes(Vec::new()));
    tw_set(inst, "_dec_start", Object::Int(0));
    tw_put(inst, TwHot::DecDone, Object::Bool(false));
    tw_set(inst, "_dec_stream", Object::Bool(true));
}

/// Pull a single raw chunk from a non-seekable buffer (one underlying read,
/// `read1` semantics — never a drain to EOF), decode the part that forms whole
/// characters, append it to the snapshot, and hold back any partial trailing
/// multi-byte sequence for the next call. Sets `_dec_done` when the stream
/// reports EOF. This is the streaming analogue of `tw_ensure_decoded`'s eager
/// drain and is the key to `readline()` over sockets/pipes returning as soon as
/// a line is available instead of blocking for an EOF that never comes.
///
/// With `whole`, everything to the end of the stream in one read (`read()`).
fn tw_fill_chunk(inst: &Rc<crate::types::PyInstance>, whole: bool) -> Result<(), RuntimeError> {
    if tw_dec_is_done(inst) {
        return Ok(());
    }
    let chunk = (!whole).then(|| tw_chunk_size(inst));
    let raw: Vec<u8> = match tw_buffer_target(inst)? {
        RawTarget::Native(file) => {
            if matches!(
                file.io_kind.get(),
                crate::object::IoKind::Text | crate::object::IoKind::StringIO
            ) {
                return Err(type_error(
                    "underlying read() should have returned a bytes-like object, not 'str'",
                ));
            }
            // `read_bytes(Some(n))` performs exactly one backend read of up to
            // `n` bytes, so a pipe yields whatever is available without blocking
            // for the full chunk.
            file.read_bytes(chunk)?
        }
        RawTarget::Py(buffer) => {
            let has_read1 = chunk.is_some()
                && crate::vm_singletons::current_interpreter_ptr()
                    .map(|ptr| {
                        // SAFETY: published by the enclosing VM frame on this thread.
                        let interp = unsafe { &mut *ptr };
                        interp.load_attr_public(&buffer, "read1").is_ok()
                    })
                    .unwrap_or(false);
            let method = if has_read1 { "read1" } else { "read" };
            let part_obj = match chunk {
                Some(n) => py_call(&buffer, method, &[Object::Int(n as i64)])?,
                None => py_call(&buffer, method, &[])?,
            };
            match &part_obj {
                Object::None => Vec::new(),
                _ => match part_obj.as_bytes_view() {
                    Some(b) => b,
                    None => {
                        return Err(type_error(format!(
                            "underlying read() should have returned a bytes-like object, not '{}'",
                            part_obj.type_name_owned()
                        )))
                    }
                },
            }
        }
    };
    let eof = whole || raw.is_empty();
    // Prepend any held-back partial multi-byte tail from the previous chunk.
    let mut combined = match tw_get(inst, "_dec_partial") {
        Some(o) => o.as_bytes_view().unwrap_or_default(),
        None => Vec::new(),
    };
    combined.extend_from_slice(&raw);
    let encoding = tw_encoding(inst);
    let errors = tw_errors(inst);
    // At EOF everything must be decoded (a still-incomplete sequence becomes a
    // decode error under `strict`, matching CPython's final flush); otherwise
    // hold back a partial trailing UTF-8 sequence so it isn't mis-decoded.
    let safe = if eof || !encoding_is_utf8(&encoding) {
        combined.len()
    } else {
        utf8_complete_prefix_len(&combined)
    };
    // A `\r` at the chunk's end waits for what follows it, as CPython's
    // newline decoder has it wait: with a `\n` next, the two are one line's
    // end.
    let wide = encoding.get(..5).is_some_and(|e| {
        ["utf-1", "utf_1", "utf-3", "utf_3", "utf16", "utf32"]
            .iter()
            .any(|w| e.eq_ignore_ascii_case(w))
    });
    let held = !eof
        && !wide
        && combined[..safe].ends_with(b"\r")
        && matches!(
            tw_newline_mode(inst),
            NewlineMode::Universal | NewlineMode::Passthrough
        );
    let (to_decode, leftover) = combined.split_at(safe - usize::from(held));
    // Text-model check happened at construction, not per read.
    let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
    let text_obj = crate::stdlib::codecs_mod::decode_bytes_obj(to_decode, &encoding, &errors)?;
    let is_wstr = matches!(text_obj, Object::WStr(_));
    let text = crate::builtins::bridge_str_of(&text_obj).unwrap_or_default();
    if !text.is_empty() {
        // The text already read goes (a long stream's buffer would copy it
        // again for every chunk), counted in where the snapshot starts.
        let (buf, pos) = tw_dec_state(inst);
        let left = &buf[pos..];
        let mut joined = String::with_capacity(left.len() + text.len());
        joined.push_str(left);
        joined.push_str(&text);
        let start = match tw_get(inst, "_dec_start") {
            Some(Object::Int(n)) => n,
            _ => 0,
        };
        tw_put(inst, TwHot::DecBuf, Object::from_str(joined));
        tw_put(inst, TwHot::DecPos, Object::Int(0));
        tw_set(inst, "_dec_start", Object::Int(start + pos as i64));
    }
    if is_wstr {
        tw_put(inst, TwHot::DecWstr, Object::Bool(true));
    }
    tw_set(inst, "_dec_partial", Object::new_bytes(leftover));
    if eof {
        tw_put(inst, TwHot::DecDone, Object::Bool(true));
    }
    Ok(())
}

/// `True` when the active decode snapshot holds bridged lone surrogates, so
/// read output must be un-bridged back into a `WStr`.
fn tw_dec_is_wstr(inst: &crate::types::PyInstance) -> bool {
    matches!(tw_field(inst, TwHot::DecWstr), Some(Object::Bool(true)))
}

/// Canonicalise a (possibly bridged) decoded-snapshot slice to a `str`/`WStr`
/// output object, honouring whether the snapshot carries bridged surrogates.
fn tw_dec_output(inst: &crate::types::PyInstance, s: &str) -> Object {
    if tw_dec_is_wstr(inst) {
        crate::builtins::bridge_to_object(s)
    } else {
        Object::from_str(s)
    }
}

/// Drop the decoded-snapshot cache so the next read re-materialises from the
/// (newly repositioned) underlying buffer.
fn tw_reset_decoded(inst: &crate::types::PyInstance) {
    let mut d = inst.dict_cell().borrow_mut();
    for k in [
        "_dec_buf",
        "_dec_pos",
        "_dec_done",
        "_dec_start",
        "_dec_wstr",
        "_dec_partial",
        "_dec_stream",
    ] {
        d.shift_remove(&DictKey(Object::from_static(k)));
    }
}

fn tw_dec_state(inst: &crate::types::PyInstance) -> (SharedStr, usize) {
    let buf = match tw_field(inst, TwHot::DecBuf) {
        Some(Object::Str(s)) => s,
        _ => SharedStr::from(""),
    };
    let pos = match tw_field(inst, TwHot::DecPos) {
        Some(Object::Int(n)) => n.max(0) as usize,
        _ => 0,
    };
    let pos = pos.min(buf.len());
    (buf, pos)
}

/// The logical byte position of the text stream — the cookie `tell()` reports.
/// Assumes pending writes have already been flushed. With an active decode
/// snapshot the underlying buffer has been drained to EOF, so the position is
/// reconstructed as `snapshot_start + len(encode(consumed chars))` (exact for
/// stateless, non-BOM codecs); BOM codecs re-emit a BOM on re-encode, so they
/// fall back to the buffer's own offset (`test_io.test_seek_bom`). Without a
/// snapshot it is simply the buffer's current offset.
fn tw_byte_position(inst: &crate::types::PyInstance) -> Result<i64, RuntimeError> {
    if matches!(tw_field(inst, TwHot::DecDone), Some(Object::Bool(true))) {
        let encoding = tw_encoding(inst);
        if crate::stdlib::codecs_mod::bom_continuation(&encoding).is_none() {
            let (buf, pos) = tw_dec_state(inst);
            let start = match tw_get(inst, "_dec_start") {
                Some(Object::Int(n)) => n.max(0),
                _ => 0,
            };
            // (UTF-8 text is held as it was encoded.)
            if encoding_is_utf8(&encoding) && !tw_dec_is_wstr(inst) {
                return Ok(start + pos as i64);
            }
            let errors = tw_errors(inst);
            // Text-model check happened at construction, not per operation.
            let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
            // A bridged snapshot must be un-bridged before re-encoding so the
            // byte cookie reflects the *original* surrogate bytes, not the PUA
            // stand-ins.
            let consumed = if tw_dec_is_wstr(inst) {
                match crate::builtins::bridge_to_object(&buf[..pos]) {
                    Object::WStr(cps) => {
                        crate::stdlib::codecs_mod::encode_codepoints(&cps, &encoding, &errors)?
                            .len()
                    }
                    other => {
                        crate::stdlib::codecs_mod::encode_str(&other.to_str(), &encoding, &errors)?
                            .len()
                    }
                }
            } else {
                crate::stdlib::codecs_mod::encode_str(&buf[..pos], &encoding, &errors)?.len()
            };
            return Ok(start + consumed as i64);
        }
    }
    match tw_buffer_target(inst)? {
        RawTarget::Native(file) => Ok(file.seek(0, 1)? as i64),
        RawTarget::Py(buffer) => match py_call(&buffer, "tell", &[])? {
            Object::Int(n) => Ok(n),
            _ => Ok(0),
        },
    }
}

/// CPython's `_io_TextIOWrapper_write_impl` discards the decode snapshot and
/// resets the decoder when a write follows a read, so the write lands at the
/// logical position and a later `tell()` reflects the buffer's true offset.
/// WeavePy drains the buffer eagerly during a read (leaving it at EOF), so it
/// must *additionally* reposition the buffer to the logical byte cookie before
/// the write — otherwise an interleaved `read(); write()` (no seek) appends at
/// EOF and `tell()` keeps reporting the stale read cookie
/// (`test_tempfile.test_text_newline_and_encoding`'s rollover check).
fn tw_sync_for_write(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    if !matches!(tw_field(inst, TwHot::DecDone), Some(Object::Bool(true))) {
        return Ok(());
    }
    let target = tw_byte_position(inst)?;
    tw_reset_decoded(inst);
    match tw_buffer_target(inst)? {
        RawTarget::Native(file) => {
            file.seek(target as isize, 0)?;
        }
        RawTarget::Py(buffer) => {
            py_call(&buffer, "seek", &[Object::Int(target), Object::Int(0)])?;
        }
    }
    Ok(())
}

fn tw_write(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [Object::Instance(inst), Object::Str(text)] = args {
        if let Some(n) = tw_write_pending(inst, text) {
            return Ok(n);
        }
    }
    let inst = tw_self(args)?;
    // A surrogate-bearing `str` (`WStr`, RFC 0040) keeps its raw code points
    // for the encoder so `errors='replace'`/`surrogateescape` see the lone
    // surrogates; `text` then carries U+FFFD stand-ins for the newline
    // scan and the returned character count.
    let mut wcps: Option<Vec<u32>> = None;
    let text: std::borrow::Cow<'_, str> = match args.get(1) {
        Some(Object::Str(s)) => std::borrow::Cow::Borrowed(s.as_ref()),
        Some(Object::WStr(cps)) => {
            wcps = Some(cps.to_vec());
            std::borrow::Cow::Owned(
                cps.iter()
                    .map(|&c| char::from_u32(c).unwrap_or('\u{FFFD}'))
                    .collect(),
            )
        }
        // A `str` subclass instance contributes its wrapped native payload
        // (CPython's check is `isinstance`-based).
        Some(Object::Instance(inst))
            if matches!(inst.native.get(), Some(Object::Str(_) | Object::WStr(_))) =>
        {
            std::borrow::Cow::Owned(match inst.native.get() {
                Some(Object::Str(s)) => s.to_string(),
                Some(Object::WStr(cps)) => {
                    wcps = Some(cps.to_vec());
                    cps.iter()
                        .map(|&c| char::from_u32(c).unwrap_or('\u{FFFD}'))
                        .collect()
                }
                _ => unreachable!("checked above"),
            })
        }
        Some(other) => {
            return Err(type_error(format!(
                "write() argument must be str, not {}",
                other.type_name_owned()
            )))
        }
        None => return Err(type_error("write() takes exactly one argument")),
    };
    tw_require_init(&inst)?;
    tw_check_open(&inst, "write to closed file")?;
    // A write following a read drops the decode snapshot and repositions the
    // buffer to the logical byte offset (CPython resets the decoder here); this
    // keeps the write landing at the right place and `tell()` advancing.
    tw_sync_for_write(&inst)?;
    // Newline translation on write: only `\r`/`\r\n` modes rewrite `\n`.
    // `None` maps `\n`→os.linesep.
    let has_newline = text.contains('\n') || text.contains('\r');
    let translated: std::borrow::Cow<'_, str> = match tw_newline_mode(&inst) {
        NewlineMode::Cr if has_newline => std::borrow::Cow::Owned(text.replace('\n', "\r")),
        NewlineMode::CrLf if has_newline => std::borrow::Cow::Owned(text.replace('\n', "\r\n")),
        NewlineMode::Universal if cfg!(windows) && has_newline => {
            std::borrow::Cow::Owned(text.replace('\n', "\r\n"))
        }
        _ => std::borrow::Cow::Borrowed(&*text),
    };
    let encoding = tw_encoding(&inst);
    let errors = tw_errors(&inst);
    // BOM-once: the first write to a stream positioned at the start emits the
    // BOM (for `utf-16`/`utf-32`/`utf-8-sig`); subsequent writes — and any
    // write to a stream not at byte 0 — use the BOM-less continuation codec.
    let effective_encoding = match bom_continuation(&encoding) {
        Some(cont) => {
            let start = matches!(tw_field(&inst, TwHot::Start), Some(Object::Bool(true)));
            if start {
                encoding.clone()
            } else {
                cont.to_owned()
            }
        }
        None => encoding.clone(),
    };
    // Text-model codec check happened at wrapper construction; per-write
    // codec calls must not repeat it (`test_io.test_illegal_encoder`).
    let bytes = {
        let _exempt = crate::stdlib::codecs_mod::io_text_exempt_guard();
        match &wcps {
            Some(cps) => {
                let tr: Vec<u32> = match tw_newline_mode(&inst) {
                    NewlineMode::Cr => cps
                        .iter()
                        .map(|&c| {
                            if c == u32::from('\n') {
                                u32::from('\r')
                            } else {
                                c
                            }
                        })
                        .collect(),
                    NewlineMode::CrLf => cps
                        .iter()
                        .flat_map(|&c| {
                            if c == u32::from('\n') {
                                vec![u32::from('\r'), c]
                            } else {
                                vec![c]
                            }
                        })
                        .collect(),
                    _ => cps.clone(),
                };
                crate::stdlib::codecs_mod::encode_codepoints(&tr, &effective_encoding, &errors)?
            }
            None => {
                crate::stdlib::codecs_mod::encode_str(&translated, &effective_encoding, &errors)?
            }
        }
    };
    // Any successful write leaves the stream past its start.
    tw_put(&inst, TwHot::Start, Object::Bool(false));
    // CPython's C `TextIOWrapper` does not push every encoded write straight to
    // the buffer: it accumulates them in an internal `pending_bytes` buffer and
    // only flushes to `self.buffer` once the pending count reaches
    // `_CHUNK_SIZE`, on `line_buffering`/`write_through`, or an explicit
    // `flush()` (`_io_TextIOWrapper_write_impl`). `test_internal_buffer_size`
    // and `test_issue119506` pin this exactly.
    let line_buffering = matches!(
        tw_field(&inst, TwHot::LineBuffering),
        Some(Object::Bool(true))
    );
    let write_through = matches!(
        tw_field(&inst, TwHot::WriteThrough),
        Some(Object::Bool(true))
    );
    // `needflush` (a true buffer-level flush) fires for line buffering once the
    // text contains a recognised terminator.
    let needflush = line_buffering && has_newline;
    let bytes_len = bytes.len();
    let chunk = tw_chunk_size(&inst);
    let pending = tw_pending_len(&inst);
    // CPython caps a single concatenation at `chunk_size`: if appending the new
    // bytes would exceed it, flush the existing pending first and start a fresh
    // pending buffer with the new bytes (`_io_TextIOWrapper_write_impl`).
    let count = if pending == 0 {
        tw_pending_set(&inst, bytes);
        bytes_len
    } else if pending + bytes_len > chunk {
        tw_writeflush(&inst)?;
        // A reentrant `write()` invoked from inside `buffer.write()` during the
        // flush above (a buffer whose `write` calls back into the text layer)
        // repopulates `_pending`. That reentrant data is logically *earlier*
        // than the new bytes, so flush it out before installing them — otherwise
        // `tw_pending_set(bytes)` would clobber it and drop the reentrant write
        // (CPython's gh-119506 fix; `test_io.test_issue119506`).
        while tw_pending_len(&inst) != 0 {
            tw_writeflush(&inst)?;
        }
        tw_pending_set(&inst, bytes);
        bytes_len
    } else {
        match tw_field(&inst, TwHot::Pending) {
            Some(Object::ByteArray(p)) => p.borrow_mut().extend_from_slice(&bytes),
            _ => tw_pending_set(&inst, bytes),
        }
        pending + bytes_len
    };
    if count >= chunk || needflush || write_through {
        tw_writeflush(&inst)?;
    }
    if needflush {
        match tw_buffer_target(&inst)? {
            RawTarget::Native(file) => file.flush()?,
            RawTarget::Py(buffer) => {
                py_call(&buffer, "flush", &[])?;
            }
        }
    }
    // TextIOWrapper.write returns the number of characters written (the
    // length of the *original* argument, before newline translation).
    Ok(Object::Int(text.chars().count() as i64))
}

/// How many bytes of the encoded `pending_bytes` aren't yet pushed to
/// `self.buffer`.
fn tw_pending_len(inst: &crate::types::PyInstance) -> usize {
    match tw_field(inst, TwHot::Pending) {
        Some(Object::ByteArray(b)) => b.borrow().len(),
        _ => 0,
    }
}

/// The pending bytes, taken: none are left.
fn tw_pending_take(inst: &crate::types::PyInstance) -> Vec<u8> {
    match tw_field(inst, TwHot::Pending) {
        Some(Object::ByteArray(b)) => std::mem::take(&mut *b.borrow_mut()),
        _ => Vec::new(),
    }
}

/// (A `bytearray`, so that a write appends in place.)
fn tw_pending_set(inst: &crate::types::PyInstance, v: Vec<u8>) {
    tw_put(inst, TwHot::Pending, Object::new_bytearray(v));
}

/// `_CHUNK_SIZE` — the text layer's write-flush threshold and read-chunk size.
fn tw_chunk_size(inst: &crate::types::PyInstance) -> usize {
    match tw_field(inst, TwHot::Chunk) {
        Some(Object::Int(n)) if n > 0 => n as usize,
        _ => 8192,
    }
}

/// Push the buffered `pending_bytes` to `self.buffer` in a single `write`
/// (CPython's `_textiowrapper_writeflush`). The pending buffer is cleared
/// *before* the write so a reentrant `write` (a buffer whose `write` calls back
/// into the text layer) starts from an empty pending buffer.
fn tw_writeflush(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    let pending = tw_pending_take(inst);
    if pending.is_empty() {
        return Ok(());
    }
    match tw_buffer_target(inst)? {
        RawTarget::Native(file) => {
            // CPython's `TextIOWrapper` calls `self.buffer.write(bytes)`
            // virtually — a *text* buffer underneath (`TextIOWrapper(
            // StringIO())`, reachable via pandas `to_csv(StringIO(),
            // mode="wb")`) rejects the encoded bytes exactly as
            // `StringIO.write(b"…")` does. Writing into the MemText backend
            // directly would silently decode and accept them.
            if !file.binary {
                return Err(type_error("string argument expected, got 'bytes'"));
            }
            file.write_bytes(&pending)?;
        }
        RawTarget::Py(buffer) => {
            py_call(&buffer, "write", &[Object::new_bytes(pending)])?;
        }
    }
    Ok(())
}

fn tw_read(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    tw_require_init(&inst)?;
    tw_check_open(&inst, "read")?;
    tw_check_readable(&inst)?;
    // The codec/newline are locked once a read has occurred (`reconfigure`).
    tw_set(&inst, "_read_started", Object::Bool(true));
    tw_ensure_decoded(&inst)?;
    let mode = tw_newline_mode(&inst);
    // Size is measured in characters of the *translated* output; a missing,
    // `None`, or negative size means "read all".
    let size = match args.get(1) {
        Some(Object::Int(n)) if *n >= 0 => Some(*n as usize),
        _ => None,
    };
    // Non-seekable streams pull chunks on demand: for a sized read, fill until
    // enough characters are buffered (or EOF); for a full read, drain to EOF.
    if tw_is_streaming(&inst) {
        match size {
            None => {
                tw_fill_chunk(&inst, true)?;
            }
            Some(n) => loop {
                let (buf, pos) = tw_dec_state(&inst);
                if n == 0 || buf[pos..].chars().nth(n - 1).is_some() || tw_dec_is_done(&inst) {
                    break;
                }
                tw_fill_chunk(&inst, false)?;
            },
        }
    }
    let (buf, pos) = tw_dec_state(&inst);
    let remaining = &buf[pos..];
    let (out, consumed) = match mode {
        NewlineMode::Universal => translate_universal(remaining, size),
        _ => {
            let (slice, c) = take_chars(remaining, size);
            (std::borrow::Cow::Borrowed(slice), c)
        }
    };
    if matches!(mode, NewlineMode::Universal | NewlineMode::Passthrough) {
        tw_record_newlines(&inst, &remaining[..consumed]);
    }
    tw_put(&inst, TwHot::DecPos, Object::Int((pos + consumed) as i64));
    // (All of the text at once is the decoded string itself.)
    if pos == 0
        && matches!(&out, std::borrow::Cow::Borrowed(s) if s.len() == buf.len())
        && !tw_dec_is_wstr(&inst)
    {
        return Ok(Object::Str(buf.clone()));
    }
    Ok(tw_dec_output(&inst, &out))
}

fn tw_readline(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [Object::Instance(inst)] = args {
        if let Some(line) = tw_line_ready(inst) {
            return Ok(line);
        }
    }
    let inst = tw_self(args)?;
    tw_require_init(&inst)?;
    tw_check_open(&inst, "read")?;
    tw_check_readable(&inst)?;
    tw_set(&inst, "_read_started", Object::Bool(true));
    tw_ensure_decoded(&inst)?;
    let mode = tw_newline_mode(&inst);
    // `readline(size)`: a non-negative cap bounds the returned line.
    let limit = match args.get(1) {
        Some(Object::Int(n)) if *n >= 0 => Some(*n as usize),
        _ => None,
    };
    // Non-seekable streams pull chunks on demand until a full line terminator is
    // buffered, the size cap is reached, or EOF — this is what lets `readline()`
    // over a socket return the moment a line arrives rather than blocking.
    if tw_is_streaming(&inst) {
        loop {
            let (buf, pos) = tw_dec_state(&inst);
            let remaining = &buf[pos..];
            if streaming_line_ready(remaining, mode) {
                break;
            }
            if let Some(lim) = limit {
                if remaining.chars().count() >= lim {
                    break;
                }
            }
            if tw_dec_is_done(&inst) {
                break;
            }
            tw_fill_chunk(&inst, false)?;
        }
    }
    let (buf, pos) = tw_dec_state(&inst);
    let full = &buf[pos..];
    if full.is_empty() {
        return Ok(Object::from_str(String::new()));
    }
    // (A cap counts characters as they're given back, so a `\r\n` that
    // becomes a `\n` counts once.)
    let (out, consumed) = match mode {
        NewlineMode::Universal => translate_universal(find_line(full, mode).0, limit),
        _ => {
            let capped = match limit {
                Some(_) => take_chars(full, limit).0,
                None => full,
            };
            let (line, consumed) = find_line(capped, mode);
            (std::borrow::Cow::Borrowed(line), consumed)
        }
    };
    if matches!(mode, NewlineMode::Universal | NewlineMode::Passthrough) {
        tw_record_newlines(&inst, &full[..consumed]);
    }
    tw_put(&inst, TwHot::DecPos, Object::Int((pos + consumed) as i64));
    Ok(tw_dec_output(&inst, &out))
}

fn tw_flush(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    // Push any buffered text-layer `pending_bytes` to the buffer, then flush the
    // buffer itself. Flush errors propagate (CPython parity —
    // `test_flush_error_on_close`).
    tw_writeflush(&inst)?;
    match tw_buffer_target(&inst) {
        Ok(RawTarget::Native(file)) => {
            file.flush()?;
        }
        Ok(RawTarget::Py(buffer)) => {
            py_call(&buffer, "flush", &[])?;
        }
        Err(_) => {}
    }
    Ok(Object::None)
}

#[allow(dead_code)]
fn tw_flush_noop(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::None)
}

fn tw_close(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    let me = args[0].clone();
    // CPython `TextIOWrapper.close()` (`_io_TextIOWrapper_close_impl`): if the
    // buffer is already closed it's a no-op; otherwise flush the text layer
    // (`self.flush()`, virtual so a monkeypatched `flush` runs), then close the
    // buffer (`self.buffer.close()`, also virtual). If *both* raise, the close
    // error is raised with the flush error chained as its `__context__`; if only
    // the flush raised, the flush error propagates after the buffer is closed
    // (`test_close_error_on_close`/`test_flush_error_on_close`).
    let buffer = match tw_field(&inst, TwHot::Buffer) {
        Some(b) => b,
        None => return Ok(Object::None),
    };
    if py_get_attr(&buffer, "closed")
        .map(|c| c.is_truthy())
        .unwrap_or(false)
    {
        return Ok(Object::None);
    }
    let flush_err = tw_virtual_flush(&me).err();
    let close_res = py_call(&buffer, "close", &[]);
    match (close_res, flush_err) {
        (Err(close_e), Some(flush_e)) => Err(chain_context(close_e, flush_e)),
        (Err(close_e), None) => Err(close_e),
        (Ok(_), Some(flush_e)) => Err(flush_e),
        (Ok(_), None) => Ok(Object::None),
    }
}

fn tw_seek(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    // Flush pending writes, then repositioning the underlying buffer
    // invalidates the decoded snapshot.
    tw_writeflush(&inst)?;
    tw_reset_decoded(&inst);
    let offset = match args.get(1) {
        Some(Object::Int(n)) => *n,
        _ => 0,
    };
    let whence = match args.get(2) {
        Some(Object::Int(n)) => *n as i32,
        _ => 0,
    };
    let pos = match tw_buffer_target(&inst)? {
        RawTarget::Native(file) => {
            let pos = file.seek(offset as isize, whence)?;
            Object::Int(pos as i64)
        }
        RawTarget::Py(buffer) => py_call(
            &buffer,
            "seek",
            &[Object::Int(offset), Object::Int(i64::from(whence))],
        )?,
    };
    // BOM-once: seeking back to byte 0 puts a BOM-prefixing encoder at the
    // start of the stream again (so the next write re-emits the BOM); any
    // other position suppresses it (CPython's seek `encoding_start_of_stream`).
    let at_start = matches!(&pos, Object::Int(0));
    tw_put(&inst, TwHot::Start, Object::Bool(at_start));
    Ok(pos)
}

fn tw_tell(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    tw_writeflush(&inst)?;
    // With an active decoded snapshot the underlying buffer has been drained to
    // EOF, so its raw position no longer reflects the logical text position;
    // `tw_byte_position` reconstructs the cookie from the snapshot (exact for
    // stateless, non-BOM codecs) and otherwise reads the buffer's offset.
    Ok(Object::Int(tw_byte_position(&inst)?))
}

fn tw_fileno(args: &[Object]) -> Result<Object, RuntimeError> {
    // `TextIOWrapper.fileno()` forwards to the wrapped buffer (CPython
    // `textiowrapper_fileno`): a real OS file returns its descriptor; an
    // in-memory buffer raises `io.UnsupportedOperation` (OSError+ValueError).
    let inst = tw_self(args)?;
    match tw_buffer_target(&inst)? {
        RawTarget::Native(file) => match file.fileno() {
            Some(fd) => Ok(Object::Int(fd)),
            None => Err(unsupported_op("fileno")),
        },
        RawTarget::Py(buffer) => py_call(&buffer, "fileno", &[]),
    }
}

fn tw_false(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(false))
}

fn tw_readable(args: &[Object]) -> Result<Object, RuntimeError> {
    tw_capability(args, "readable")
}

fn tw_writable(args: &[Object]) -> Result<Object, RuntimeError> {
    tw_capability(args, "writable")
}

fn tw_seekable(args: &[Object]) -> Result<Object, RuntimeError> {
    tw_capability(args, "seekable")
}

fn tw_capability(args: &[Object], name: &str) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    match tw_buffer_target(&inst) {
        Ok(RawTarget::Native(_)) => Ok(Object::Bool(true)),
        Ok(RawTarget::Py(buffer)) => Ok(Object::Bool(matches!(
            py_call(&buffer, name, &[]),
            Ok(Object::Bool(true))
        ))),
        Err(_) => Ok(Object::Bool(false)),
    }
}

fn tw_detach(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    // CPython flushes the text layer before handing the buffer back.
    tw_flush(args)?;
    let buffer = tw_field(&inst, TwHot::Buffer)
        .ok_or_else(|| value_error("underlying buffer has been detached"))?;
    tw_set(&inst, "_detached", Object::Bool(true));
    inst.dict_cell()
        .borrow_mut()
        .shift_remove(&DictKey(Object::from_static("buffer")));
    Ok(buffer)
}

/// `TextIOWrapper.truncate([pos])` — flush the text layer, then truncate the
/// underlying buffer (CPython delegates to `buffer.truncate`, defaulting to the
/// current position).
fn tw_truncate(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    tw_flush(args)?;
    let pos = args.get(1).cloned();
    match tw_buffer_target(&inst)? {
        RawTarget::Native(file) => {
            let cur = file.seek(0, 1)? as i64;
            let at = match &pos {
                Some(Object::Int(n)) => *n,
                _ => cur,
            };
            file.flush()?;
            Ok(Object::Int(file.truncate(Some(at as u64))? as i64))
        }
        RawTarget::Py(buffer) => match pos {
            Some(p) if !matches!(p, Object::None) => py_call(&buffer, "truncate", &[p]),
            _ => py_call(&buffer, "truncate", &[]),
        },
    }
}

thread_local! {
    /// `Py_ReprEnter`-style reentrancy guard for `tw_repr` (separate id set from
    /// `bw_repr` is unnecessary — ids are object pointers, never colliding).
    static TW_REPR_ACTIVE: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// `<_io.TextIOWrapper name=… mode=… encoding='utf-8'>` — mirrors CPython's
/// `textiowrapper_repr`: the optional `name`/`mode` are probed via `getattr`
/// (delegating to the buffer) and silently skipped if absent; a self-
/// referential `name` re-enters and raises `RuntimeError`
/// (`test_recursive_repr`).
fn tw_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    tw_require_init(&inst)?;
    let typename = format!("_io.{}", inst.cls().name);
    let id = match &args[0] {
        Object::Instance(i) => Rc::as_ptr(i).cast::<()>() as usize,
        _ => 0,
    };
    if TW_REPR_ACTIVE.with(|s| s.borrow().contains(&id)) {
        return Err(crate::error::runtime_error(format!(
            "reentrant call inside {typename}.__repr__"
        )));
    }
    TW_REPR_ACTIVE.with(|s| s.borrow_mut().push(id));
    let render = || -> Result<String, RuntimeError> {
        let mut out = format!("<{typename}");
        // `name` delegates to the buffer (CPython's `name` getset); an
        // AttributeError (no such attribute) is swallowed, but a nested repr's
        // RuntimeError propagates. A bare descriptor object leaking back from
        // an in-memory buffer's attribute lookup is treated as "absent".
        if let Ok(name) = py_get_attr(&args[0], "name") {
            if !is_descriptor_object(&name) {
                out.push_str(&format!(" name={}", py_repr(&name)?));
            }
        }
        // `mode` is a plain (user-settable) instance attribute in CPython, not a
        // delegating property — `t.mode = 'r'` stores it and `repr` reflects it.
        if let Some(mode) = tw_get(&inst, "mode") {
            out.push_str(&format!(" mode={}", py_repr(&mode)?));
        }
        let encoding = tw_encoding(&inst);
        out.push_str(&format!(
            " encoding={}>",
            py_repr(&Object::from_str(encoding))?
        ));
        Ok(out)
    };
    let result = render();
    TW_REPR_ACTIVE.with(|s| s.borrow_mut().retain(|&x| x != id));
    Ok(Object::from_str(result?))
}

fn tw_iter(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(args[0].clone())
}

fn tw_next(args: &[Object]) -> Result<Object, RuntimeError> {
    if let Some(line) = own_readline(args) {
        let line = line?;
        return match &line {
            Object::Str(s) if s.is_empty() => Err(crate::error::stop_iteration()),
            Object::Str(_) | Object::WStr(_) => Ok(line),
            other => Err(crate::error::os_error(format!(
                "readline() should have returned an str object, not '{}'",
                other.type_name_owned()
            ))),
        };
    }
    let line = tw_readline(args)?;
    match &line {
        Object::Str(s) if s.is_empty() => Err(crate::error::stop_iteration()),
        _ => Ok(line),
    }
}

/// Whether `inst`, a stream of a subclass, has a `readline` of its own,
/// which a line of iteration comes from.
#[cold]
fn overrides_readline(inst: &crate::types::PyInstance) -> bool {
    !matches!(inst.cls().lookup("readline"), Some(Object::Builtin(_)))
}

/// The next line of a stream whose class overrides `readline`, by that
/// method, as CPython's `tp_iternext` asks for it. `None` for a stream of a
/// built-in class, or of a subclass that leaves the method alone.
fn own_readline(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [me @ Object::Instance(inst), ..] = args else {
        return None;
    };
    if inst.cls_raw().flags.is_builtin || !overrides_readline(inst) {
        return None;
    }
    Some(py_call(me, "readline", &[]))
}

fn tw_enter(args: &[Object]) -> Result<Object, RuntimeError> {
    let me = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("__enter__ requires a stream instance"))?;
    // CPython's `IOBase.__enter__` calls `self._checkClosed()`, so re-entering a
    // closed stream as a context manager raises `ValueError`
    // (`test_context_manager`). Shared by `Buffered*` and `TextIOWrapper`, both
    // of which expose a delegating `closed` property.
    if py_get_attr(&me, "closed")
        .map(|c| c.is_truthy())
        .unwrap_or(false)
    {
        return Err(value_error("I/O operation on closed file."));
    }
    Ok(me)
}

/// `TextIOWrapper.__exit__` — flush + close the wrapper (and thus the
/// underlying buffer). Essential for stacked compression streams whose
/// final bytes are only emitted on close.
fn tw_exit(args: &[Object]) -> Result<Object, RuntimeError> {
    tw_close(args)?;
    Ok(Object::Bool(false))
}

/// `Buffered*.__exit__` — flush + close the buffered wrapper.
fn bw_exit(args: &[Object]) -> Result<Object, RuntimeError> {
    bw_close(args)?;
    Ok(Object::Bool(false))
}

fn tw_reconfigure(args: &[Object]) -> Result<Object, RuntimeError> {
    tw_reconfigure_kw(args, &[])
}

/// `TextIOWrapper.reconfigure(*, encoding, errors, newline, line_buffering,
/// write_through)` — re-apply the text parameters, mirroring CPython's
/// `_io_TextIOWrapper_reconfigure_impl`:
///   * the codec/newline cannot be changed once the stream has been read from
///     (`UnsupportedOperation`);
///   * `encoding=None` keeps the current encoding (and keeps `errors` too unless
///     `errors` is given); a *new* encoding with `errors=None` resets errors to
///     `"strict"`;
///   * `line_buffering`/`write_through` accept any `__index__`-able value and
///     `None` keeps the current setting;
///   * an implicit `flush()` runs before the new settings take effect.
fn tw_reconfigure_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let inst = tw_self(args)?;
    let kwget = |name: &str| {
        kwargs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let encoding = kwget("encoding");
    let errors = kwget("errors");
    let newline = kwget("newline");
    let line_buffering = kwget("line_buffering");
    let write_through = kwget("write_through");

    // --- validate types up front (CPython validates before applying) ---
    let new_encoding: Option<String> = match &encoding {
        None | Some(Object::None) => None,
        Some(Object::Str(s)) => {
            // Unlike the constructor (explicit embedded-NUL `ValueError`),
            // CPython's `reconfigure` looks the name up as a C string, so an
            // embedded NUL truncates it: `'locale\0'` → look up `'locale'`,
            // which is not a registered codec → `LookupError`
            // (`test_reconfigure_errors`). The `'locale'` pseudo-encoding is
            // only special in the constructor path.
            match s.find('\0') {
                Some(i) => {
                    let truncated = &s[..i];
                    crate::stdlib::io_full::validate_text_encoding(truncated)?;
                    Some(truncated.to_owned())
                }
                None => Some(resolve_locale_encoding(s.as_ref())),
            }
        }
        // Lone-surrogate codec name → `UnicodeEncodeError` (not `TypeError`),
        // matching CPython (`test_reconfigure_errors`: `encoding='\udcfe'`).
        Some(Object::WStr(cps)) => {
            crate::stdlib::codecs_mod::encode_codepoints(cps, "utf-8", "strict")?;
            unreachable!("WStr always carries a lone surrogate")
        }
        Some(other) => {
            return Err(type_error(format!(
                "reconfigure() argument 'encoding' must be str or None, not {}",
                other.type_name_owned()
            )))
        }
    };
    let new_errors: Option<String> = match &errors {
        None | Some(Object::None) => None,
        Some(Object::Str(s)) => Some(s.to_string()),
        // Lone-surrogate error-handler name → `UnicodeEncodeError`
        // (`test_reconfigure_errors`: `errors='\udcfe'`).
        Some(Object::WStr(cps)) => {
            crate::stdlib::codecs_mod::encode_codepoints(cps, "utf-8", "strict")?;
            unreachable!("WStr always carries a lone surrogate")
        }
        Some(other) => {
            return Err(type_error(format!(
                "reconfigure() argument 'errors' must be str or None, not {}",
                other.type_name_owned()
            )))
        }
    };
    // `newline`: `None`(not given) vs `Some(None)`(explicit None) vs `Some(Some(s))`.
    let new_newline: Option<Option<String>> = match &newline {
        None => None,
        Some(Object::None) => Some(None),
        Some(Object::Str(s)) => {
            if !matches!(s.as_ref(), "" | "\n" | "\r" | "\r\n") {
                return Err(value_error(format!(
                    "illegal newline value: {}",
                    s.as_ref()
                )));
            }
            Some(Some(s.to_string()))
        }
        // A lone-surrogate `newline` is a `str`, never legal → `ValueError`
        // (`test_reconfigure_errors`: `newline='\udcfe'`).
        Some(Object::WStr(_)) => {
            return Err(value_error("illegal newline value"));
        }
        Some(other) => {
            return Err(type_error(format!(
                "reconfigure() argument 'newline' must be str or None, not {}",
                other.type_name_owned()
            )))
        }
    };
    // `line_buffering`/`write_through`: `None` keeps current; anything else is
    // coerced through `__index__` (so a bad `__index__` surfaces its own error,
    // and an out-of-range int raises `OverflowError`) and tested for truth.
    let new_lb: Option<bool> = match &line_buffering {
        None | Some(Object::None) => None,
        Some(v) => Some(crate::builtins::coerce_index_i64(v)? != 0),
    };
    let new_wt: Option<bool> = match &write_through {
        None | Some(Object::None) => None,
        Some(v) => Some(crate::builtins::coerce_index_i64(v)? != 0),
    };

    // Changing the codec or newline after the first read is forbidden.
    let read_started = matches!(tw_get(&inst, "_read_started"), Some(Object::Bool(true)));
    let codec_change = new_encoding.is_some() || new_newline.is_some();
    if read_started && codec_change {
        return Err(unsupported_op(
            "It is not possible to set the encoding or newline of stream after the first read",
        ));
    }

    // Implicit flush before applying (CPython flushes the text+buffer layers).
    tw_flush(args)?;

    // --- apply ---
    if let Some(enc) = new_encoding {
        crate::stdlib::io_full::validate_text_encoding(&enc)?;
        tw_put(&inst, TwHot::Encoding, Object::from_str(enc.clone()));
        // A new codec restarts BOM bookkeeping (CPython rebuilds the encoder).
        // CPython's `_textiowrapper_fix_encoder_state` only *suppresses* the
        // restart-of-stream (and hence the BOM) when the stream is seekable and
        // positioned past byte 0; a non-seekable stream keeps the encoder at the
        // start, so a `utf-8-sig`/`utf-16` reconfigure re-emits the BOM
        // (`test_io.test_reconfigure_write_non_seekable`). Resolve `seekable`
        // through the buffer object so a monkeypatched `seekable`/`seek` (the
        // test disables both) is honoured.
        let seekable = tw_field(&inst, TwHot::Buffer)
            .map(|b| {
                py_call(&b, "seekable", &[])
                    .map(|r| r.is_truthy())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let at_start = if seekable {
            tw_buffer_tell(&inst).map(|p| p == 0).unwrap_or(true)
        } else {
            true
        };
        tw_put(&inst, TwHot::Start, Object::Bool(at_start));
        // `errors` defaults to "strict" when a new encoding is set without one.
        tw_set(
            &inst,
            "errors",
            Object::from_str(new_errors.clone().unwrap_or_else(|| "strict".to_owned())),
        );
    } else if let Some(err) = &new_errors {
        // Encoding unchanged: only update `errors` if explicitly given.
        tw_set(&inst, "errors", Object::from_str(err.clone()));
    }
    if let Some(nl) = new_newline {
        tw_put(
            &inst,
            TwHot::Newline,
            nl.map_or(Object::None, Object::from_str),
        );
    }
    if let Some(lb) = new_lb {
        tw_put(&inst, TwHot::LineBuffering, Object::Bool(lb));
    }
    if let Some(wt) = new_wt {
        tw_put(&inst, TwHot::WriteThrough, Object::Bool(wt));
    }
    Ok(Object::None)
}

// ---------------------------------------------------------------------------
// Buffered{Reader,Writer,Random,RWPair} — a buffering layer over a raw binary
// stream (`io.BufferedWriter(io.BytesIO())`). WeavePy's `BytesIO` / `FileIO`
// are already fully buffered in memory / by the OS, so these wrappers store
// the raw stream on `self.raw` and delegate read / write / seek / flush
// straight through — behaviourally indistinguishable for the streams these
// consumers build, and enough to back the stdlib's stream-capture helpers
// (e.g. `TextIOWrapper(BufferedWriter(BytesIO()))`).
// ---------------------------------------------------------------------------

/// Build a functional buffered-stream type (`BufferedReader` etc.). All four
/// share one method table; the distinctions (read-only vs write-only) don't
/// matter for the in-memory streams WeavePy wraps here.
pub(crate) fn make_buffered(
    name: &'static str,
    base: Rc<crate::types::TypeObject>,
) -> Rc<crate::types::TypeObject> {
    use crate::types::{TypeFlags, TypeObject};
    let mut dict = DictData::default();
    // `file_delegating`: unbound `type(f).meth(f, …)` calls must accept
    // the native `Object::File` receiver `open()` returns.
    let mut method = |n: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>| {
        dict.insert(
            DictKey(Object::from_static(n)),
            Object::Builtin(Rc::new(BuiltinFn {
                name: n,
                binds_instance: true,
                call: Box::new(file_delegating(n, body)),
                call_kw: None,
            })),
        );
    };
    method("write", bw_write);
    method("read", bw_read);
    method("read1", bw_read1);
    method("readinto", bw_readinto);
    method("readinto1", bw_readinto1);
    method("readline", bw_readline);
    method("readlines", iobase_readlines);
    method("writelines", iobase_writelines);
    // `peek` is a reader-side method only: CPython's `BufferedWriter` genuinely
    // lacks it (`test_io.test_io_after_close` probes `hasattr(f, "peek")` on a
    // write-only buffered stream and must see `False`).
    if bw_is_reader(name) {
        method("peek", bw_peek);
    }
    method("flush", bw_flush);
    method("close", bw_close);
    method("seek", bw_seek);
    method("tell", bw_tell);
    method("truncate", bw_truncate);
    method("readable", bw_readable);
    method("writable", bw_writable);
    method("seekable", bw_seekable);
    method("isatty", bw_isatty);
    method("fileno", bw_fileno);
    method("detach", bw_detach);
    method("__iter__", tw_iter);
    method("__next__", bw_next);
    method("__enter__", tw_enter);
    method("__exit__", bw_exit);
    method("__repr__", bw_repr);
    method("__del__", bw_del);
    // `__new__` only allocates (CPython `buffered_new`); `__init__` binds the
    // raw stream. Keeping them separate means `tp.__new__(tp)` yields an
    // uninitialized object whose methods raise `ValueError` (`test_uninitialized`)
    // rather than eagerly running `__init__`.
    dict.insert(
        DictKey(Object::from_static("__new__")),
        Object::StaticMethod(crate::object::MethodWrapper::new(Object::Builtin(Rc::new(
            BuiltinFn {
                name: "Buffered.__new__",
                binds_instance: false,
                call: Box::new(bw_new),
                call_kw: Some(Box::new(|args, _kw| bw_new(args))),
            },
        )))),
    );
    // `__init__(raw, buffer_size=DEFAULT_BUFFER_SIZE)` stores the raw stream.
    dict.insert(
        DictKey(Object::from_static("__init__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__init__",
            binds_instance: true,
            call: crate::plain_args::call("__init__", |args| bw_init(args, &[])),
            call_kw: Some(crate::plain_args::call_kw("__init__", bw_init)),
        })),
    );
    let ty = TypeObject::new_with_flags(
        name,
        vec![base],
        dict,
        TypeFlags {
            is_exception: false,
            is_builtin: true,
        },
    )
    .expect("buffered type");
    install_delegating_closed(&ty, bw_closed);
    // CPython's `Buffered*` expose `.name` / `.mode` by forwarding to the
    // wrapped raw stream (`buffered_name_get`/`buffered_mode_get`), so e.g.
    // `tarfile.ExFileObject(BufferedReader).name` resolves to the underlying
    // `_FileInFile.name`, and `open('f','rb').name == 'f'`.
    install_delegating_attr(&ty, "name", "Name of the underlying stream", bw_name);
    install_delegating_attr(&ty, "mode", "Mode of the underlying stream", bw_mode);
    // `Buffered*.raw` is a *read-only* member descriptor in CPython
    // (`buffered_raw`), so `buf.raw = x` raises `AttributeError`
    // (`test_readonly_attributes`). `BufferedRWPair` has no `.raw` (it wraps a
    // reader+writer), so skip it there.
    if name != "BufferedRWPair" {
        install_delegating_attr(&ty, "raw", "The underlying raw stream", bw_raw_get);
    }
    ty
}

/// `Buffered*.raw` getter — returns the stored raw stream (or `None` once
/// detached). Installed as a read-only property so assignment raises
/// `AttributeError`, matching CPython's `buffered_raw` member descriptor.
fn bw_raw_get(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    Ok(tw_field(&inst, TwHot::Raw).unwrap_or(Object::None))
}

/// `Buffered*.name` — forwards to the wrapped raw stream's `name`, raising
/// `AttributeError` when the raw stream has none (CPython delegates the
/// attribute lookup and lets the `AttributeError` propagate).
fn bw_name(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let raw = tw_field(&inst, TwHot::Raw)
        .ok_or_else(|| crate::error::attribute_error("'name'".to_owned()))?;
    py_get_attr(&raw, "name")
}

/// `Buffered*.mode` — forwards to the wrapped raw stream's `mode`.
fn bw_mode(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let raw = tw_field(&inst, TwHot::Raw)
        .ok_or_else(|| crate::error::attribute_error("'mode'".to_owned()))?;
    py_get_attr(&raw, "mode")
}

fn bw_self(args: &[Object]) -> Result<Rc<crate::types::PyInstance>, RuntimeError> {
    match args.first() {
        Some(Object::Instance(i)) => Ok(i.clone()),
        _ => Err(type_error(
            "unbound buffered method requires a buffered-stream instance",
        )),
    }
}

/// The buffered wrapper's concrete type name, used to gate read/write semantics
/// (`BufferedReader` has no `write`, `BufferedWriter` no `read`, etc.). A user
/// *subclass* (e.g. `tarfile.ExFileObject(io.BufferedReader)`) carries its own
/// class name, so the reader/writer flavour is resolved by walking the MRO for
/// the built-in buffered base — otherwise `readable()`/`read()` on a subclass
/// instance would wrongly report write-only (`test_tarfile` extractfile path).
/// (`""` for a class with none of the four in its MRO.)
fn bw_typename(inst: &crate::types::PyInstance) -> &'static str {
    let cls = inst.cls();
    if let Some(name) = buffered_flavour(&cls.name) {
        return name;
    }
    let found = cls
        .mro
        .borrow()
        .iter()
        .find_map(|base| buffered_flavour(&base.name));
    found.unwrap_or("")
}

/// `name` as one of the four built-in buffered type names, if it is one.
fn buffered_flavour(name: &str) -> Option<&'static str> {
    match name {
        "BufferedReader" => Some("BufferedReader"),
        "BufferedWriter" => Some("BufferedWriter"),
        "BufferedRandom" => Some("BufferedRandom"),
        "BufferedRWPair" => Some("BufferedRWPair"),
        _ => None,
    }
}

fn bw_is_reader(name: &str) -> bool {
    matches!(name, "BufferedReader" | "BufferedRandom" | "BufferedRWPair")
}

fn bw_is_writer(name: &str) -> bool {
    matches!(name, "BufferedWriter" | "BufferedRandom" | "BufferedRWPair")
}

/// `CHECK_INITIALIZED`: a buffered object created via `__new__` without a
/// successful `__init__` raises `ValueError("I/O operation on uninitialized
/// object.")` on every method (`test_uninitialized`/`test_initialization`).
fn bw_check_init(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    if tw_field(inst, TwHot::Ok)
        .map(|o| o.is_truthy())
        .unwrap_or(false)
    {
        Ok(())
    } else {
        Err(value_error("I/O operation on uninitialized object."))
    }
}

/// Is the wrapped raw stream (reader side) closed?
fn bw_raw_closed(target: &RawTarget) -> bool {
    match target {
        RawTarget::Native(raw) => *raw.closed.borrow(),
        RawTarget::Py(raw) => py_closed(raw).unwrap_or(false),
    }
}

/// CHECK_INITIALIZED + resolve `self.raw`, distinguishing an uninitialized
/// object (`__new__` only) from a detached one (`detach()` removed the raw).
fn bw_target(inst: &crate::types::PyInstance) -> Result<RawTarget, RuntimeError> {
    bw_check_init(inst)?;
    let raw =
        tw_field(inst, TwHot::Raw).ok_or_else(|| value_error("raw stream has been detached"))?;
    bw_raw_target(&raw)
}

/// [`bw_check_open`] for a wrapper already checked for initialization,
/// giving the raw stream it resolved (the read methods looked the wrapper's
/// fields up three times over for the two checks and the stream).
fn bw_open_raw(inst: &crate::types::PyInstance) -> Result<RawTarget, RuntimeError> {
    let raw =
        tw_field(inst, TwHot::Raw).ok_or_else(|| value_error("raw stream has been detached"))?;
    let target = bw_raw_target(&raw)?;
    if bw_raw_closed(&target) {
        return Err(value_error("I/O operation on closed file."));
    }
    Ok(target)
}

/// CHECK_INITIALIZED + CHECK_CLOSED: the common guard for I/O methods. Mirrors
/// CPython's `Buffered*` which raise `ValueError("I/O operation on closed
/// file.")` once the wrapper (or its raw) is closed.
fn bw_check_open(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    let target = bw_target(inst)?;
    if bw_raw_closed(&target) {
        return Err(value_error("I/O operation on closed file."));
    }
    Ok(())
}

const BW_CHUNK: usize = crate::object::DEFAULT_BUFFER_SIZE;

// ---------------------------------------------------------------------------
// Per-instance buffered lock (CPython's `self->lock` / `_pyio`'s
// `_write_lock`).
//
// CPython's `Buffered*` serialise every operation on a per-stream lock so a
// `write` racing a `close` from another thread can't corrupt the buffer.
// The observable contract `test_io.test_slow_close_from_thread` pins: a
// `close()` whose slow `raw.close()` is mid-flight on one thread holds the
// lock the whole time, so a concurrent `write()` blocks on it and — once the
// close completes and the raw is shut — wakes to see the stream closed and
// raises `ValueError` (rather than scribbling into a half-closed buffer).
//
// WeavePy's buffered wrappers are generic `PyInstance`s, so the lock lives in
// a side table keyed by the instance's stable `Rc` address rather than a
// struct field. `bw_init` installs a *fresh* lock (overwriting any stale entry
// left by a since-freed instance that happened to reuse the address, so the
// table can never hand back a foreign lock), and `bw_close`/`bw_detach` evict
// it. The lock is a non-reentrant [`crate::sync::RealLock`]; `bw_close`
// mirrors `_pyio.BufferedWriter.close` by dropping it across the nested
// `self.flush()` (which re-takes it) and re-taking it only around the slow
// `raw.close()`.
fn buffered_write_locks() -> &'static std::sync::Mutex<
    std::collections::HashMap<usize, std::sync::Arc<crate::sync::RealLock>>,
> {
    static M: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, std::sync::Arc<crate::sync::RealLock>>>,
    > = std::sync::OnceLock::new();
    M.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Stable identity key for a buffered wrapper instance.
fn bw_lock_key(inst: &Rc<crate::types::PyInstance>) -> usize {
    Rc::as_ptr(inst) as usize
}

/// Install a fresh write lock for a freshly `__init__`-ed buffered wrapper,
/// discarding any stale entry an earlier (now-freed) instance left at this
/// address.
fn bw_install_write_lock(inst: &Rc<crate::types::PyInstance>) {
    let key = bw_lock_key(inst);
    buffered_write_locks()
        .lock()
        .unwrap()
        .insert(key, std::sync::Arc::new(crate::sync::RealLock::new()));
}

/// Fetch (or lazily create) the write lock backing `inst`.
fn bw_write_lock_handle(
    inst: &Rc<crate::types::PyInstance>,
) -> std::sync::Arc<crate::sync::RealLock> {
    let key = bw_lock_key(inst);
    let mut m = buffered_write_locks().lock().unwrap();
    m.entry(key)
        .or_insert_with(|| std::sync::Arc::new(crate::sync::RealLock::new()))
        .clone()
}

/// Evict a buffered wrapper's write lock once it is closed/detached.
fn bw_remove_write_lock(inst: &Rc<crate::types::PyInstance>) {
    let key = bw_lock_key(inst);
    buffered_write_locks().lock().unwrap().remove(&key);
}

/// RAII guard for the per-instance buffered write lock. Releasing on drop
/// matches `_pyio`'s `with self._write_lock:` blocks.
struct BwWriteGuard {
    lock: std::sync::Arc<crate::sync::RealLock>,
}

impl Drop for BwWriteGuard {
    fn drop(&mut self) {
        let _ = self.lock.release();
        BW_LOCKED.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}

/// Acquire the buffered write lock, dropping the GIL across a contended wait
/// so the thread currently holding it (e.g. a slow `close()`) can run to
/// completion. An uncontended/first acquire takes the lock without touching
/// the GIL (CPython's fast path).
fn bw_acquire_write_lock(inst: &Rc<crate::types::PyInstance>) -> BwWriteGuard {
    let lock = bw_write_lock_handle(inst);
    BW_LOCKED.fetch_add(1, std::sync::atomic::Ordering::Acquire);
    let me = crate::gil::current_thread_id();
    if !lock.try_acquire(me) {
        crate::gil::allow_threads_then(|| lock.acquire(me));
    }
    BwWriteGuard { lock }
}

/// Call `obj.<name>()` and return its truthiness; absent method → treat as
/// `false` for the capability probes during construction.
fn bw_raw_capable(raw: &Object, name: &str) -> bool {
    match raw_target(raw) {
        Ok(RawTarget::Native(_)) => true,
        Ok(RawTarget::Py(o)) => py_call(&o, name, &[])
            .map(|r| r.is_truthy())
            .unwrap_or(false),
        Err(_) => false,
    }
}

/// `Buffered*.__new__(cls, ...)` — allocate an *uninitialized* shell, mirroring
/// CPython's `buffered_new`/`bufferedrwpair_new`, which only allocate; the raw
/// stream and read/write buffers are bound later by `__init__`. Until then every
/// method raises `ValueError("I/O operation on uninitialized object.")`
/// (`test_uninitialized`). Extra positional/keyword arguments are ignored here
/// (they belong to `__init__`).
fn bw_new(args: &[Object]) -> Result<Object, RuntimeError> {
    let cls = match args.first() {
        Some(Object::Type(t)) => t.clone(),
        _ => return Err(type_error("Buffered.__new__(X): X is not a type object")),
    };
    let inst = Object::Instance(Rc::new(crate::types::PyInstance::new(cls)));
    crate::gc_trace::track(&inst);
    Ok(inst)
}

fn bw_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    let is_rwpair = clsname == "BufferedRWPair";
    // A failed (re)initialization leaves the object marked uninitialized, so a
    // subsequent `read`/`write` raises `ValueError` (`test_initialization`).
    tw_put(&inst, TwHot::Ok, Object::Bool(false));
    let positional = &args[1..];
    let kw = |name: &str| {
        kwargs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    };
    let raw = positional
        .first()
        .cloned()
        .or_else(|| kw("raw").or_else(|| kw("reader")))
        .ok_or_else(|| type_error("a raw stream is required"))?;

    // Resolve `buffer_size` and (for RWPair) the writer side.
    let (writer, bufsize) = if is_rwpair {
        let writer = positional
            .get(1)
            .cloned()
            .or_else(|| kw("writer"))
            .ok_or_else(|| type_error("a writer stream is required"))?;
        if positional.len() > 3 {
            return Err(type_error("BufferedRWPair() takes at most 3 arguments"));
        }
        (
            Some(writer),
            positional.get(2).cloned().or_else(|| kw("buffer_size")),
        )
    } else {
        if positional.len() > 2 {
            return Err(type_error(format!("{clsname}() takes at most 2 arguments")));
        }
        (
            None,
            positional.get(1).cloned().or_else(|| kw("buffer_size")),
        )
    };
    if let Some(ref bs) = bufsize {
        let n = crate::builtins::coerce_index_i64(bs)?;
        if n <= 0 {
            return Err(value_error("buffer size must be strictly positive"));
        }
        tw_put(&inst, TwHot::BufSize, Object::Int(n));
    } else {
        tw_put(&inst, TwHot::BufSize, Object::Int(BW_CHUNK as i64));
    }

    // Capability validation, matching CPython's `__init__` (`OSError`).
    if is_rwpair {
        if !bw_raw_capable(&raw, "readable") {
            return Err(crate::error::os_error(
                "\"reader\" argument must be readable.",
            ));
        }
        let w = writer.as_ref().unwrap();
        if !bw_raw_capable(w, "writable") {
            return Err(crate::error::os_error(
                "\"writer\" argument must be writable.",
            ));
        }
        tw_set(&inst, "_writer", writer.unwrap());
    } else {
        if bw_is_reader(clsname) && !bw_raw_capable(&raw, "readable") {
            return Err(crate::error::os_error("\"raw\" argument must be readable."));
        }
        if bw_is_writer(clsname) && !bw_raw_capable(&raw, "writable") {
            return Err(crate::error::os_error("\"raw\" argument must be writable."));
        }
    }
    tw_put(&inst, TwHot::Raw, raw);
    rdbuf_set(&inst, &[]);
    wrbuf_set(&inst, &[]);
    // Install a fresh per-instance lock (CPython's `self->lock`). Done last so
    // a re-`__init__` of a live wrapper resets the lock to a clean state.
    bw_install_write_lock(&inst);
    tw_put(&inst, TwHot::Ok, Object::Bool(true));
    Ok(Object::None)
}

fn bw_bytes_arg(arg: Option<&Object>) -> Result<Vec<u8>, RuntimeError> {
    match arg {
        // `as_bytes_view` covers bytes/bytearray/memoryview fast; fall back to
        // the PEP 688 buffer protocol (`array.array`, `mmap`, …) so a buffered
        // stream accepts any bytes-like object, like CPython's `BufferedWriter`.
        Some(o) => o
            .as_bytes_view()
            .map_or_else(|| crate::builtins::bytes_argview(o), Ok),
        None => Err(type_error("write() takes exactly one argument")),
    }
}

/// The write side of the wrapper: the `_writer` stream for `BufferedRWPair`,
/// otherwise `self.raw`.
fn bw_writer_target(inst: &crate::types::PyInstance) -> Result<RawTarget, RuntimeError> {
    bw_check_init(inst)?;
    if bw_typename(inst) == "BufferedRWPair" {
        let w =
            tw_get(inst, "_writer").ok_or_else(|| value_error("raw stream has been detached"))?;
        bw_raw_target(&w)
    } else {
        bw_target(inst)
    }
}

/// Flush the pending write buffer to the raw stream, looping over partial
/// writes (`_pyio.BufferedWriter._flush_unlocked`).
fn bw_flush_unlocked(
    inst: &crate::types::PyInstance,
    target: &RawTarget,
) -> Result<(), RuntimeError> {
    if wrbuf_len(inst) == 0 {
        return Ok(());
    }
    let mut wbuf = wrbuf_get(inst);
    while !wbuf.is_empty() {
        match raw_write(target, &wbuf)? {
            None => {
                // Raw signalled "would block" (a non-blocking `RawIOBase.write`
                // returned `None`). Persist the remainder and raise the
                // canonical `BlockingIOError(EAGAIN, …, 0)`; `bw_write` may
                // catch it and re-raise with the real `characters_written`
                // (`_pyio.BufferedWriter._flush_unlocked`).
                wrbuf_set(inst, &wbuf);
                return Err(crate::error::blocking_io_error_written(
                    eagain(),
                    "write could not complete without blocking",
                    0,
                ));
            }
            Some(n) if n > wbuf.len() => {
                wrbuf_set(inst, &wbuf);
                return Err(crate::error::os_error(
                    "write() returned incorrect number of bytes",
                ));
            }
            Some(n) => {
                wbuf.drain(..n);
            }
        }
    }
    wrbuf_set(inst, &[]);
    Ok(())
}

/// `errno.EAGAIN` for the running platform (CPython hard-codes `EAGAIN` in the
/// buffered-writer would-block path).
fn eagain() -> i32 {
    #[cfg(unix)]
    {
        libc::EAGAIN
    }
    #[cfg(not(unix))]
    {
        11
    }
}

/// True when `err` is a `BlockingIOError` instance (so `bw_write` can mirror
/// `_pyio.BufferedWriter.write`'s `except BlockingIOError` accounting).
fn is_blocking_io_error(err: &RuntimeError) -> bool {
    if let RuntimeError::PyException(pe) = err {
        if let Object::Instance(inst) = &pe.instance {
            return inst
                .cls()
                .is_subclass_of(&crate::builtin_types::builtin_types().blocking_io_error);
        }
    }
    false
}

/// Read `e.errno` / `e.strerror` off a `BlockingIOError` so the re-raised
/// exception preserves them (`raise BlockingIOError(e.errno, e.strerror, …)`).
fn blocking_errno_strerror(err: &RuntimeError) -> (i32, String) {
    if let RuntimeError::PyException(pe) = err {
        if let Object::Instance(inst) = &pe.instance {
            let errno = crate::builtin_types::exc_attr(inst, "errno")
                .as_ref()
                .and_then(Object::as_i64)
                .unwrap_or_else(|| i64::from(eagain())) as i32;
            let strerror = match crate::builtin_types::exc_attr(inst, "strerror") {
                Some(Object::Str(s)) => s.to_string(),
                _ => "write could not complete without blocking".to_owned(),
            };
            return (errno, strerror);
        }
    }
    (
        eagain(),
        "write could not complete without blocking".to_owned(),
    )
}

/// `BufferedRandom.write` first undoes any read-ahead so the raw position
/// reflects the logical cursor before switching to write mode.
fn bw_random_undo_readahead(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    let buffered = rdbuf_len(inst);
    if buffered == 0 {
        return Ok(());
    }
    if let Ok(target) = bw_target(inst) {
        match &target {
            RawTarget::Native(raw) => {
                raw.seek(-(buffered as isize), 1)?;
            }
            RawTarget::Py(raw) => {
                py_call(
                    raw,
                    "seek",
                    &[Object::Int(-(buffered as i64)), Object::Int(1)],
                )?;
            }
        }
    }
    rdbuf_set(inst, &[]);
    Ok(())
}

fn bw_write(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [Object::Instance(inst), Object::Bytes(data)] = args {
        if let Some(n) = bw_write_pending(inst, data) {
            return Ok(n);
        }
    }
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if !bw_is_writer(clsname) {
        return Err(unsupported_op("write"));
    }
    if matches!(args.get(1), Some(Object::Str(_))) {
        return Err(type_error("can't write str to binary stream"));
    }
    let data = bw_bytes_arg(args.get(1))?;
    // Serialise against a concurrent `close`/`flush` on the per-instance lock,
    // exactly like `_pyio.BufferedWriter.write`'s `with self._write_lock:`. The
    // closed-check happens *after* the lock is held so a write that loses the
    // race to a slow cross-thread `close()` blocks here, then wakes to see the
    // stream shut and raises `ValueError` (`test_slow_close_from_thread`).
    let _wlock = bw_acquire_write_lock(&inst);
    if clsname == "BufferedRandom" {
        bw_random_undo_readahead(&inst)?;
    }
    let target = if clsname == "BufferedRWPair" {
        bw_writer_target(&inst)?
    } else {
        // (Initialization was checked above.)
        let raw = tw_field(&inst, TwHot::Raw)
            .ok_or_else(|| value_error("raw stream has been detached"))?;
        bw_raw_target(&raw)?
    };
    if bw_raw_closed(&target) {
        return Err(value_error("write to closed file"));
    }
    let bufsize = bw_buffer_size(&inst);
    let mut cell = wr_cell(&inst);
    // `_pyio.BufferedWriter.write`: a pre-flush when already over the buffer
    // size may raise `BlockingIOError` with `characters_written == 0` — that
    // propagates unchanged (nothing of `b` has been accepted yet).
    if cell.as_ref().is_some_and(|b| b.borrow().len() > bufsize) {
        bw_flush_unlocked(&inst, &target)?;
        cell = wr_cell(&inst);
    }
    let pending = match cell {
        Some(b) => {
            let mut v = b.borrow_mut();
            v.extend_from_slice(&data);
            v.len()
        }
        None => {
            wrbuf_set(&inst, &data);
            data.len()
        }
    };
    let mut written = data.len() as i64;
    if pending > bufsize {
        if let Err(e) = bw_flush_unlocked(&inst, &target) {
            if is_blocking_io_error(&e) {
                // Partial non-blocking write: accept what fits in the buffer,
                // discard the overage, and report `characters_written`
                // (`_pyio.BufferedWriter.write`'s `except BlockingIOError`).
                let cur = wrbuf_get(&inst);
                if cur.len() > bufsize {
                    let overage = (cur.len() - bufsize) as i64;
                    written -= overage;
                    wrbuf_set(&inst, &cur[..bufsize]);
                    let (errno, strerror) = blocking_errno_strerror(&e);
                    return Err(crate::error::blocking_io_error_written(
                        errno, &strerror, written,
                    ));
                }
            } else {
                return Err(e);
            }
        }
    }
    Ok(Object::Int(written))
}

/// Parse a read-size argument: `None`/absent → read-all; an int (or
/// `__index__`-able) → that count; anything else (e.g. `float`) → TypeError,
/// matching CPython's `BufferedReader.read`.
fn bw_size_arg(arg: Option<&Object>) -> Result<Option<i64>, RuntimeError> {
    match arg {
        None | Some(Object::None) => Ok(None),
        Some(Object::Int(n)) => Ok(Some(*n)),
        Some(Object::Bool(b)) => Ok(Some(i64::from(*b))),
        Some(other) => crate::builtins::coerce_index_i64(other)
            .map(Some)
            .map_err(|_| {
                type_error(format!(
                    "argument should be integer or None, not '{}'",
                    other.type_name_owned()
                ))
            }),
    }
}

/// `_pyio.BufferedReader._peek_unlocked`: do at most one raw read to satisfy a
/// minimal want, never returning more than `buffer_size`. Leaves data in the
/// read buffer (`rdbuf`).
fn bw_peek_unlocked(
    inst: &crate::types::PyInstance,
    target: &RawTarget,
    n: usize,
) -> Result<Vec<u8>, RuntimeError> {
    bw_peek_fill(inst, target, n)?;
    Ok(rdbuf_get(inst))
}

/// [`bw_peek_unlocked`]'s fill, returning how many bytes are buffered: one
/// raw read when fewer than `n` (capped by the buffer size) are, or none.
fn bw_peek_fill(
    inst: &crate::types::PyInstance,
    target: &RawTarget,
    n: usize,
) -> Result<usize, RuntimeError> {
    let have = rdbuf_len(inst);
    if have != 0 && have >= n {
        return Ok(have);
    }
    let bufsize = bw_buffer_size(inst);
    let want = n.min(bufsize);
    if have < want || have == 0 {
        let to_read = bufsize.saturating_sub(have);
        if to_read > 0 {
            if let Some(current) = bw_fill_raw(target, to_read)? {
                if !current.is_empty() {
                    match rd_cell(inst) {
                        Some(b) => rd_push(&mut b.borrow_mut(), &current),
                        None => rdbuf_set(inst, &current),
                    }
                    return Ok(rdbuf_len(inst));
                }
            }
        }
    }
    Ok(have)
}

/// `_pyio.BufferedReader._read_unlocked`: return up to `n` bytes (or all, when
/// `n` is `None`), filling from the read buffer then the raw stream. Returns
/// `None` only when the very first raw read would block and nothing is buffered.
fn bw_read_unlocked(
    inst: &crate::types::PyInstance,
    target: &RawTarget,
    n: Option<usize>,
) -> Result<Option<Vec<u8>>, RuntimeError> {
    // Read-all path.
    let Some(n) = n else {
        let mut chunks = rdbuf_take_all(inst);
        let mut last_none = false;
        loop {
            match raw_read(target, None)? {
                None => {
                    last_none = true;
                    break;
                }
                Some(c) if c.is_empty() => break,
                Some(c) => chunks.extend_from_slice(&c),
            }
        }
        if chunks.is_empty() && last_none {
            return Ok(None);
        }
        return Ok(Some(chunks));
    };

    if let Some(b) = rd_cell(inst) {
        let mut v = b.borrow_mut();
        let unread = rd_unread(&v);
        if n <= unread.len() {
            let out = unread[..n].to_vec();
            rd_take(&mut v, n);
            return Ok(Some(out));
        }
    }
    let bufsize = bw_buffer_size(inst);
    let mut chunks = rdbuf_take_all(inst);
    let mut got = chunks.len();
    let wanted = bufsize.max(n);
    let mut last_none = false;
    // Where the last fill starts in `chunks`.
    let mut last_fill = 0;
    while got < n {
        match bw_fill_raw(target, wanted)? {
            None => {
                last_none = true;
                break;
            }
            Some(c) if c.is_empty() => break,
            Some(c) => {
                last_fill = got;
                got += c.len();
                chunks.extend_from_slice(&c);
            }
        }
    }
    let take = n.min(chunks.len());
    let out = chunks[..take].to_vec();
    if take < chunks.len() {
        // The last fill whole, as CPython's buffer keeps it, so that a seek
        // back over what this read takes of it needn't ask the raw stream.
        rdbuf_set(inst, &chunks[last_fill..]);
        if let Some(b) = rd_cell(inst) {
            rd_take(&mut b.borrow_mut(), take - last_fill);
        }
    } else {
        rdbuf_set(inst, &[]);
    }
    if chunks.is_empty() {
        return Ok(if last_none { None } else { Some(Vec::new()) });
    }
    Ok(Some(out))
}

/// `BufferedRandom`/`BufferedReader.read`. `BufferedRandom` flushes the write
/// buffer first (mode switch from write→read).
fn bw_read(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if !bw_is_reader(clsname) {
        return Err(unsupported_op("read"));
    }
    let size_opt = bw_size_arg(args.get(1))?;
    if let Some(n) = size_opt {
        if n < -1 {
            return Err(value_error("invalid number of bytes to read"));
        }
    }
    let target = bw_open_raw(&inst)?;
    if clsname == "BufferedRandom" {
        bw_flush_unlocked(&inst, &target)?;
    }
    let n = size_opt.filter(|n| *n >= 0).map(|n| n as usize);
    match bw_read_unlocked(&inst, &target, n)? {
        Some(v) => Ok(Object::new_bytes(v)),
        None => Ok(Object::None),
    }
}

/// `read1(size=-1)` — at most one underlying read.
fn bw_read1(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if !bw_is_reader(clsname) {
        return Err(unsupported_op("read1"));
    }
    let target = bw_open_raw(&inst)?;
    let mut size = match bw_size_arg(args.get(1))? {
        Some(n) if n >= 0 => n as usize,
        _ => bw_buffer_size(&inst),
    };
    if size == 0 {
        return Ok(Object::new_bytes(Vec::new()));
    }
    if clsname == "BufferedRandom" {
        bw_flush_unlocked(&inst, &target)?;
    }
    let buffered = bw_peek_fill(&inst, &target, 1)?;
    size = size.min(buffered);
    match bw_read_unlocked(&inst, &target, Some(size))? {
        Some(v) => Ok(Object::new_bytes(v)),
        None => Ok(Object::new_bytes(Vec::new())),
    }
}

fn bw_peek(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if !bw_is_reader(clsname) {
        return Err(unsupported_op("peek"));
    }
    let target = bw_open_raw(&inst)?;
    let n = match bw_size_arg(args.get(1))? {
        Some(n) if n >= 0 => n as usize,
        _ => 0,
    };
    if clsname == "BufferedRandom" {
        bw_flush_unlocked(&inst, &target)?;
    }
    let buf = bw_peek_unlocked(&inst, &target, n)?;
    Ok(Object::new_bytes(buf))
}

/// Resolve a writable destination buffer for `readinto`, returning the backing
/// bytearray cell, its window start, and capacity.
fn bw_writable_dst(
    arg: Option<&Object>,
) -> Result<(Rc<RefCell<Vec<u8>>>, usize, usize), RuntimeError> {
    match arg {
        Some(Object::ByteArray(dst)) => {
            let cap = dst.borrow().len();
            Ok((dst.clone(), 0, cap))
        }
        Some(Object::MemoryView(mv)) => memoryview_writable_buffer(mv),
        Some(other) => instance_writable_buffer(other).unwrap_or_else(|| {
            Err(type_error(
                "readinto() argument must be a writable bytes-like object",
            ))
        }),
        None => Err(type_error(
            "readinto() argument must be a writable bytes-like object",
        )),
    }
}

/// `read` (a `readinto` or `recv_into`, whose target is its second
/// argument) into memory that no `bytearray` holds (an `mmap`, a view of
/// one or of shared memory, an extension's array): into a `bytearray` as
/// long, copied over. `None` for any other target.
pub(crate) fn over_shared(
    args: &[Object],
    read: fn(&[Object]) -> Result<Object, RuntimeError>,
) -> Option<Result<Object, RuntimeError>> {
    let target = args.get(1)?;
    let view = match target {
        Object::MemoryView(mv) => mv.clone(),
        Object::Instance(inst)
            if crate::stdlib::mmap_mod::shared_buffer(inst).is_some()
                || crate::instance_method(target, "__buffer__").is_none() =>
        {
            match crate::builtins::b_memoryview(std::slice::from_ref(target)) {
                Ok(Object::MemoryView(mv)) => mv,
                _ => return None,
            }
        }
        _ => return None,
    };
    if !matches!(view.buffer, crate::object::MemoryViewBuffer::Shared(_))
        || view.released.get()
        || view.readonly.get()
        || !view.is_c_contiguous()
    {
        return None;
    }
    let held = Rc::new(RefCell::new(vec![0; view.len.get()]));
    let mut with: Vec<Object> = args.to_vec();
    with[1] = Object::ByteArray(held.clone());
    let r = match read(&with) {
        Ok(r) => r,
        Err(e) => return Some(Err(e)),
    };
    let n = match &r {
        Object::Tuple(t) => t.first().and_then(Object::as_i64),
        r => r.as_i64(),
    };
    if let Some(n) = n.and_then(|n| usize::try_from(n).ok()) {
        let start = view.start.get();
        view.buffer
            .with_write(|d| d[start..start + n].copy_from_slice(&held.borrow()[..n]));
    }
    Some(Ok(r))
}

/// Extract a writable byte destination (`bytearray`, writable `memoryview`,
/// or PEP 688 `__buffer__` exporter) as `(storage, start, capacity)`. Shared
/// by `readinto`-shaped consumers outside this module (`_socket.recv_into`,
/// `_ssl` reads); `what` names the operation for the error message.
pub(crate) fn writable_buffer_dst(
    arg: Option<&Object>,
    what: &str,
) -> Result<(Rc<RefCell<Vec<u8>>>, usize, usize), RuntimeError> {
    let err = || {
        Err(type_error(format!(
            "{what}() argument must be a writable bytes-like object"
        )))
    };
    match arg {
        Some(Object::ByteArray(dst)) => {
            let cap = dst.borrow().len();
            Ok((dst.clone(), 0, cap))
        }
        Some(Object::MemoryView(mv)) => memoryview_writable_buffer(mv),
        Some(other) => instance_writable_buffer(other).unwrap_or_else(err),
        None => err(),
    }
}

/// Extract the backing writable `bytearray` storage from a memoryview, erroring
/// if it is released, read-only, non-contiguous, or not bytearray-backed.
fn memoryview_writable_buffer(
    mv: &crate::object::PyMemoryView,
) -> Result<(Rc<RefCell<Vec<u8>>>, usize, usize), RuntimeError> {
    if mv.released.get() {
        return Err(value_error(
            "operation forbidden on released memoryview object",
        ));
    }
    if mv.readonly.get() || !mv.is_c_contiguous() {
        return Err(type_error(
            "readinto() argument must be a writable bytes-like object",
        ));
    }
    match &mv.buffer {
        crate::object::MemoryViewBuffer::ByteArray(b) => {
            Ok((b.clone(), mv.start.get(), mv.len.get()))
        }
        _ => Err(type_error(
            "readinto() argument must be a writable bytes-like object",
        )),
    }
}

/// PEP 688: acquire a *writable* buffer from an object exposing `__buffer__`
/// (e.g. `array.array`). Reenters the VM to call `__buffer__(PyBUF_WRITABLE)`
/// and extracts the backing `bytearray` so `readinto` writes through to it.
/// Returns `None` only when the object has no `__buffer__` at all (so the
/// caller can raise its own "not a writable bytes-like object" message).
fn instance_writable_buffer(
    arg: &Object,
) -> Option<Result<(Rc<RefCell<Vec<u8>>>, usize, usize), RuntimeError>> {
    // PyBUF_WRITABLE = 0x1.
    Some(match crate::builtins::lent_view(arg, 1)? {
        Ok(view) => memoryview_writable_buffer(&view),
        Err(e) => Err(e),
    })
}

fn bw_readinto_impl(args: &[Object], read1: bool) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if !bw_is_reader(clsname) {
        return Err(unsupported_op("readinto"));
    }
    let target = bw_open_raw(&inst)?;
    let read: fn(&[Object]) -> Result<Object, RuntimeError> = if read1 {
        |args| bw_readinto_impl(args, true)
    } else {
        |args| bw_readinto_impl(args, false)
    };
    if let Some(done) = over_shared(args, read) {
        return done;
    }
    let arg = args.get(1).cloned();
    let (dst, start, cap) = bw_writable_dst(arg.as_ref())?;
    if cap == 0 {
        return Ok(Object::Int(0));
    }
    if clsname == "BufferedRandom" {
        bw_flush_unlocked(&inst, &target)?;
    }
    let mut written = 0usize;
    while written < cap {
        // Drain the read buffer first.
        // (Copied out first: the destination may be any `bytearray`.)
        let head = rd_cell(&inst).and_then(|b| {
            let mut v = b.borrow_mut();
            let avail = rd_unread(&v).len().min(cap - written);
            (avail > 0).then(|| {
                let head = rd_unread(&v)[..avail].to_vec();
                rd_take(&mut v, avail);
                head
            })
        });
        if let Some(head) = head {
            let avail = head.len();
            dst.borrow_mut()[start + written..start + written + avail].copy_from_slice(&head);
            written += avail;
            if written == cap {
                break;
            }
        }
        let bufsize = bw_buffer_size(&inst);
        if cap - written > bufsize {
            // Read directly into the caller's buffer.
            match bw_fill_raw(&target, cap - written)? {
                None => break,
                Some(tmp) if tmp.is_empty() => break,
                Some(tmp) => {
                    let k = tmp.len();
                    dst.borrow_mut()[start + written..start + written + k].copy_from_slice(&tmp);
                    written += k;
                }
            }
        } else if !(read1 && written > 0) {
            if bw_peek_fill(&inst, &target, 1)? == 0 {
                break;
            }
        }
        if read1 && written > 0 {
            break;
        }
    }
    Ok(Object::Int(written as i64))
}

fn bw_readinto(args: &[Object]) -> Result<Object, RuntimeError> {
    bw_readinto_impl(args, false)
}

fn bw_readinto1(args: &[Object]) -> Result<Object, RuntimeError> {
    bw_readinto_impl(args, true)
}

fn bw_readline(args: &[Object]) -> Result<Object, RuntimeError> {
    if let [Object::Instance(inst)] = args {
        if let Some(line) = bw_line_ready(inst) {
            return Ok(line);
        }
    }
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if !bw_is_reader(clsname) {
        return Err(unsupported_op("readline"));
    }
    let target = bw_open_raw(&inst)?;
    let limit = match args.get(1) {
        Some(Object::Int(n)) if *n >= 0 => Some(*n as usize),
        _ => None,
    };
    if clsname == "BufferedRandom" {
        bw_flush_unlocked(&inst, &target)?;
    }
    // `_pyio.IOBase.readline`: use `peek(1)` to find the next newline, then
    // read exactly that many bytes from the buffer.
    let mut res: Vec<u8> = Vec::new();
    loop {
        if let Some(l) = limit {
            if res.len() >= l {
                break;
            }
        }
        let Some(cell) = rd_cell(&inst) else {
            break;
        };
        if rd_unread(&cell.borrow()).is_empty() {
            if bw_peek_fill(&inst, &target, 1)? == 0 {
                // Nothing buffered and the raw gave nothing: one more
                // read, as `_pyio`'s `read(1)` after an empty `peek(1)`
                // makes.
                let b = bw_read_unlocked(&inst, &target, Some(1))?.unwrap_or_default();
                if b.is_empty() {
                    break;
                }
                res.extend_from_slice(&b);
                if res.ends_with(b"\n") {
                    break;
                }
            }
            continue;
        }
        // The line's bytes straight out of the read-ahead, which stays in
        // place.
        let mut v = cell.borrow_mut();
        let unread = rd_unread(&v);
        let mut n = memchr::memchr(b'\n', unread).map_or(unread.len(), |i| i + 1);
        if let Some(l) = limit {
            n = n.min(l - res.len());
        }
        if n == 0 {
            break;
        }
        if res.is_empty() {
            res = unread[..n].to_vec();
        } else {
            res.extend_from_slice(&unread[..n]);
        }
        rd_take(&mut v, n);
        if res.ends_with(b"\n") {
            break;
        }
    }
    Ok(Object::new_bytes(res))
}

fn bw_next(args: &[Object]) -> Result<Object, RuntimeError> {
    let line = own_readline(args).unwrap_or_else(|| bw_readline(args))?;
    if obj_is_empty(&line) {
        return Err(crate::error::stop_iteration());
    }
    Ok(line)
}

/// Absolute position of the underlying raw stream.
fn bw_raw_tell(target: &RawTarget) -> Result<i64, RuntimeError> {
    let pos = match target {
        RawTarget::Native(raw) => raw.seek(0, 1)? as i64,
        RawTarget::Py(raw) => py_call(raw, "tell", &[])?.as_i64().unwrap_or(-1),
    };
    // `_buffered_raw_tell`: a raw stream reporting a negative position is
    // misbehaving (`test_misbehaved_io`).
    if pos < 0 {
        return Err(crate::error::os_error(
            "Raw stream returned invalid position -1".to_owned(),
        ));
    }
    Ok(pos)
}

/// Seek the underlying raw stream, returning the new absolute position.
fn bw_raw_seek(target: &RawTarget, offset: i64, whence: i32) -> Result<Object, RuntimeError> {
    let pos = match target {
        RawTarget::Native(raw) => raw.seek(offset as isize, whence)? as i64,
        RawTarget::Py(raw) => py_call(
            raw,
            "seek",
            &[Object::Int(offset), Object::Int(i64::from(whence))],
        )?
        .as_i64()
        .unwrap_or(-1),
    };
    // `_buffered_raw_seek`: negative result means the raw stream lied
    // (`test_misbehaved_io`).
    if pos < 0 {
        return Err(crate::error::os_error(format!(
            "Raw stream returned invalid position {pos}"
        )));
    }
    Ok(Object::Int(pos))
}

fn bw_raw_flush(target: &RawTarget) -> Result<(), RuntimeError> {
    match target {
        RawTarget::Native(raw) => raw.flush(),
        RawTarget::Py(raw) => py_call(raw, "flush", &[]).map(|_| ()),
    }
}

fn bw_flush(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_init(&inst)?;
    if bw_is_writer(clsname) {
        // `_pyio.BufferedWriter.flush`: `with self._write_lock: _flush_unlocked()`.
        // CPython's `BufferedWriter.flush` drains its own buffer into the raw via
        // `raw.write` and deliberately does *not* call `raw.flush()` — doing so
        // would surface a slow raw flush outside the close lock and break
        // `test_slow_close_from_thread`.
        let _wlock = bw_acquire_write_lock(&inst);
        let target = bw_writer_target(&inst)?;
        if bw_raw_closed(&target) {
            return Err(value_error("flush on closed file"));
        }
        bw_flush_unlocked(&inst, &target)?;
    } else {
        // Reader: delegate flush to the raw stream (`_BufferedIOMixin.flush`).
        match bw_target(&inst) {
            Ok(t) => {
                if bw_raw_closed(&t) {
                    return Err(value_error("flush on closed file"));
                }
                bw_raw_flush(&t)?;
            }
            Err(_) => {}
        }
    }
    Ok(Object::None)
}

fn bw_raw_close(target: &RawTarget) -> Result<(), RuntimeError> {
    match target {
        RawTarget::Native(raw) => {
            raw.close();
            Ok(())
        }
        RawTarget::Py(raw) => py_call(raw, "close", &[]).map(|_| ()),
    }
}

/// Chain `context` as the `__context__` of `primary` (implicit exception
/// chaining), used when a close error supersedes a flush error. The link is
/// mirrored straight onto the instance dict (not just the `PyException`) so
/// Python's `except` sees `e.__context__` even though the close error already
/// carries a traceback from the raw stream's Python `close` frame
/// (`test_close_error_on_close`).
pub(crate) fn chain_context(primary: RuntimeError, context: RuntimeError) -> RuntimeError {
    match (primary, context) {
        (RuntimeError::PyException(mut p), RuntimeError::PyException(c)) => {
            if p.context.is_none() {
                if let Object::Instance(inst) = &p.instance {
                    inst.slot_set("__context__", c.instance.clone());
                }
                p.context = Some(Box::new(c));
                p.context_settled = true;
            }
            RuntimeError::PyException(p)
        }
        (p, _) => p,
    }
}

/// `BufferedRWPair`'s writer side (`self.writer.close()`): flush the pending
/// write buffer, then close the writer raw, chaining a flush error as the
/// `__context__` of a close error.
fn bw_close_writer_side(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    let wt = bw_writer_target(inst)?;
    if bw_raw_closed(&wt) {
        return Ok(());
    }
    let flush_err = bw_flush_unlocked(inst, &wt).err();
    let close_err = bw_raw_close(&wt).err();
    match (close_err, flush_err) {
        (Some(ce), Some(fe)) => Err(chain_context(ce, fe)),
        (Some(ce), None) => Err(ce),
        (None, Some(fe)) => Err(fe),
        (None, None) => Ok(()),
    }
}

/// `BufferedRWPair`'s reader side (`self.reader.close()`): drop the read buffer
/// and close the reader raw.
fn bw_close_reader_side(inst: &crate::types::PyInstance) -> Result<(), RuntimeError> {
    let rt = bw_target(inst)?;
    rdbuf_set(inst, &[]);
    if bw_raw_closed(&rt) {
        return Ok(());
    }
    bw_raw_close(&rt)
}

fn bw_close(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    // Idempotent; an uninitialized object's close is a no-op.
    if bw_check_init(&inst).is_err() {
        return Ok(Object::None);
    }
    if bw_typename(&inst) == "BufferedRWPair" {
        // `BufferedRWPair.close`: `try: writer.close() finally: reader.close()`.
        // A reader-close error supersedes a writer-close error, taking it as its
        // `__context__` (`test_reader_writer_close_error_on_close`).
        let writer_err = bw_close_writer_side(&inst).err();
        let reader_err = bw_close_reader_side(&inst).err();
        return match (reader_err, writer_err) {
            (Some(re), Some(we)) => Err(chain_context(re, we)),
            (Some(re), None) => Err(re),
            (None, Some(we)) => Err(we),
            (None, None) => Ok(Object::None),
        };
    }
    // Quick "already closed / detached?" probe under the lock, mirroring
    // `_pyio.BufferedWriter.close`'s `with self._write_lock: if ...: return`.
    let reader = {
        let _wlock = bw_acquire_write_lock(&inst);
        match bw_target(&inst) {
            Ok(t) if !bw_raw_closed(&t) => Some(t),
            _ => None,
        }
    };
    let Some(reader) = reader else {
        bw_remove_write_lock(&inst);
        return Ok(Object::None);
    };
    // 1. `self.flush()` — run *without* the lock held so a monkeypatched or
    //    overridden flush can re-take it (CPython does the same), capturing any
    //    error to re-raise/chain after the raw is closed.
    let flush_err = py_call(&args[0], "flush", &[]).err();
    // 2. Close the underlying raw stream *while holding the lock*: a slow
    //    cross-thread `raw.close()` here is exactly what a concurrent `write()`
    //    blocks behind before waking to see the stream shut
    //    (`test_slow_close_from_thread`).
    let close_err = {
        let _wlock = bw_acquire_write_lock(&inst);
        let e = bw_raw_close(&reader).err();
        rdbuf_set(&inst, &[]);
        e
    };
    bw_remove_write_lock(&inst);
    match (close_err, flush_err) {
        (Some(ce), Some(fe)) => Err(chain_context(ce, fe)),
        (Some(ce), None) => Err(ce),
        (None, Some(fe)) => Err(fe),
        (None, None) => Ok(Object::None),
    }
}

fn bw_seek(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_open(&inst)?;
    // `offset` must be an integer (or `__index__`-able): `None`, `bytes`, a
    // tuple or a `float` are all `TypeError`, matching CPython's argument
    // clinic. `whence` defaults to SEEK_SET and must be 0/1/2.
    let offset = match args.get(1) {
        Some(o) => crate::builtins::coerce_index_i64(o)?,
        None => return Err(type_error("seek() missing required argument 'offset'")),
    };
    let whence = match args.get(2) {
        None | Some(Object::None) => 0,
        Some(o) => crate::builtins::coerce_index_i64(o)? as i32,
    };
    if !matches!(whence, 0..=2) {
        return Err(value_error(format!(
            "Invalid whence ({whence}, should be 0, 1 or 2)"
        )));
    }
    // `_io__Buffered_seek_impl`: probe the raw stream's `seekable()` up
    // front (`_PyIOBase_check_seekable(raw)`), so a non-seekable raw
    // reports "File or stream is not seekable." rather than whatever its
    // bare `seek` would raise (test_zstd test_seek_not_seekable).
    if let Ok(RawTarget::Py(raw)) = bw_target(&inst) {
        if !py_call(&raw, "seekable", &[])?.is_truthy() {
            return Err(unsupported_op("File or stream is not seekable."));
        }
    }
    // A place that the read-ahead holds is a move within it, as CPython's:
    // a raw stream that decompresses starts over to go back at all, so that
    // listing a `tar.bz2`, a seek per member, decompressed it once for each.
    let mut raw_at = None;
    if whence != 2 && rdbuf_len(&inst) > 0 {
        let at = bw_raw_tell(&bw_target(&inst)?)?;
        raw_at = Some(at);
        // (Looked up after `tell`, which can run code.)
        if let Some(ahead) = rd_cell(&inst) {
            let mut ahead = ahead.borrow_mut();
            let here = at - rd_unread(&ahead).len() as i64;
            let by = if whence == 0 {
                offset.checked_sub(here)
            } else {
                Some(offset)
            };
            if let Some(by) = by {
                if rd_move(&mut ahead, by) {
                    // (A character device's place doesn't move as it is
                    // read.)
                    return Ok(Object::Int((here + by).max(0)));
                }
            }
        }
    }
    // Flush pending writes before repositioning.
    if bw_is_writer(clsname) {
        let wt = bw_writer_target(&inst)?;
        bw_flush_unlocked(&inst, &wt)?;
        raw_at = None;
    }
    let target = bw_target(&inst)?;
    let buffered = rdbuf_len(&inst) as i64;
    rdbuf_set(&inst, &[]);
    let pos = if whence == 1 {
        let cur = match raw_at {
            Some(at) => at,
            None => bw_raw_tell(&target)?,
        };
        bw_raw_seek(&target, cur - buffered + offset, 0)?
    } else {
        bw_raw_seek(&target, offset, whence)?
    };
    Ok(pos)
}

fn bw_tell(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    bw_check_open(&inst)?;
    let target = bw_target(&inst)?;
    let cur = bw_raw_tell(&target)?;
    let rd = rdbuf_len(&inst) as i64;
    let wr = wrbuf_len(&inst) as i64;
    // Reader: subtract unconsumed read-ahead. Writer: add pending writes.
    Ok(Object::Int((cur - rd + wr).max(0)))
}

/// `BufferedWriter/Random.truncate(pos=None)` — flush the buffer, then
/// resize the underlying raw stream (default: current position). CPython
/// returns the new size and leaves the stream position unchanged.
fn bw_truncate(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let clsname = bw_typename(&inst);
    bw_check_open(&inst)?;
    // `_BufferedIOMixin.truncate` calls `_checkWritable()`; a read-only
    // `BufferedReader` therefore raises `UnsupportedOperation`
    // (`test_truncate_on_read_only`).
    if !bw_is_writer(clsname) {
        return Err(unsupported_op("truncate"));
    }
    if bw_is_writer(clsname) {
        let wt = bw_writer_target(&inst)?;
        bw_flush_unlocked(&inst, &wt)?;
    }
    let size = args.get(1).cloned();
    let target = bw_target(&inst)?;
    // Resolve the truncation position. CPython's `_BufferedIOMixin.truncate`
    // uses `self.tell()` — the *logical* position, which subtracts unconsumed
    // read-ahead — when `pos is None`, not the raw stream's physical offset.
    // After a `read()` fills the buffer, the raw is positioned past the
    // logical cursor, so truncating at the raw offset would keep too much
    // (`test_truncate_after_read_or_write`).
    let pos: i64 = match size.as_ref() {
        None | Some(Object::None) => {
            let cur = bw_raw_tell(&target)?;
            let rd = rdbuf_len(&inst) as i64;
            let wr = wrbuf_len(&inst) as i64;
            (cur - rd + wr).max(0)
        }
        Some(o) => crate::builtins::coerce_index_i64(o)?.max(0),
    };
    match target {
        RawTarget::Native(raw) => {
            raw.flush()?;
            Ok(Object::Int(raw.truncate(Some(pos as u64))? as i64))
        }
        RawTarget::Py(raw) => {
            let _ = py_call(&raw, "flush", &[]);
            let arg = Object::Int(pos);
            py_call(&raw, "truncate", std::slice::from_ref(&arg))
        }
    }
}

/// Delegate a capability query to a resolved raw target. Native files answer
/// from their open mode; Python raws are asked directly (and any exception —
/// e.g. a stream-mode `tarfile._FileInFile.seekable()` reaching an absent
/// `_Stream.seekable` — propagates, per `test_extractfile_attrs`).
fn bw_delegate_cap(target: &RawTarget, name: &str) -> Result<bool, RuntimeError> {
    match target {
        RawTarget::Native(raw) => Ok(match name {
            "readable" => raw.readable(),
            "writable" => raw.writable(),
            _ => raw.seekable(),
        }),
        RawTarget::Py(raw) => Ok(py_call(raw, name, &[])?.is_truthy()),
    }
}

/// `readable()` — `True` only for the reader flavours, delegating to the read
/// side (CPython: `BufferedReader.readable` → `raw.readable()`, while
/// `BufferedWriter` inherits `IOBase.readable() == False`).
fn bw_readable(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    if !bw_is_reader(bw_typename(&inst)) {
        return Ok(Object::Bool(false));
    }
    match bw_target(&inst) {
        Ok(t) => Ok(Object::Bool(bw_delegate_cap(&t, "readable")?)),
        Err(_) => Ok(Object::Bool(false)),
    }
}

/// `writable()` — mirror of [`bw_readable`] for the writer flavours
/// (`BufferedReader.writable() == False`, `test_truncate_on_read_only`).
fn bw_writable(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    if !bw_is_writer(bw_typename(&inst)) {
        return Ok(Object::Bool(false));
    }
    match bw_writer_target(&inst) {
        Ok(t) => Ok(Object::Bool(bw_delegate_cap(&t, "writable")?)),
        Err(_) => Ok(Object::Bool(false)),
    }
}

/// `seekable()` — `self.raw.seekable()` for the single-stream wrappers
/// (`_BufferedIOMixin.seekable`); `BufferedRWPair` does not define it and so
/// inherits `IOBase.seekable() == False`.
fn bw_seekable(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    if bw_typename(&inst) == "BufferedRWPair" {
        return Ok(Object::Bool(false));
    }
    match bw_target(&inst) {
        Ok(t) => Ok(Object::Bool(bw_delegate_cap(&t, "seekable")?)),
        Err(_) => Ok(Object::Bool(false)),
    }
}

fn bw_fileno(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    match bw_target(&inst)? {
        // A buffered wrapper over a real OS file forwards its descriptor; over
        // an in-memory `BytesIO` it raises `io.UnsupportedOperation` (an
        // `OSError`+`ValueError` subclass), like CPython — `test_io`'s
        // `test_optional_abilities` does `assertRaises(OSError, obj.fileno)`.
        RawTarget::Native(file) => match file.fileno() {
            Some(fd) => Ok(Object::Int(fd)),
            None => Err(unsupported_op("fileno")),
        },
        RawTarget::Py(raw) => py_call(&raw, "fileno", &[]),
    }
}

/// `isatty()` — delegates to the raw stream(s). `BufferedRWPair` returns
/// `reader.isatty() or writer.isatty()` (`test_isatty`).
fn bw_isatty_target(target: &RawTarget) -> Result<bool, RuntimeError> {
    match target {
        RawTarget::Native(_) => Ok(false),
        RawTarget::Py(raw) => Ok(py_call(raw, "isatty", &[])?.is_truthy()),
    }
}

fn bw_isatty(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    bw_check_open(&inst)?;
    if bw_typename(&inst) == "BufferedRWPair" {
        if bw_isatty_target(&bw_target(&inst)?)? {
            return Ok(Object::Bool(true));
        }
        return Ok(Object::Bool(bw_isatty_target(&bw_writer_target(&inst)?)?));
    }
    Ok(Object::Bool(bw_isatty_target(&bw_target(&inst)?)?))
}

fn bw_detach(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    bw_check_init(&inst)?;
    // `BufferedRWPair` has no `detach` (inherits `BufferedIOBase.detach`, which
    // raises `UnsupportedOperation`) — `test_detach`.
    if bw_typename(&inst) == "BufferedRWPair" {
        return Err(unsupported_op("detach"));
    }
    let raw =
        tw_field(&inst, TwHot::Raw).ok_or_else(|| value_error("raw stream has been detached"))?;
    // `_BufferedIOMixin.detach` flushes the pending write buffer first.
    if bw_is_writer(bw_typename(&inst)) {
        if let Ok(wt) = bw_writer_target(&inst) {
            bw_flush_unlocked(&inst, &wt)?;
        }
    }
    inst.dict_cell()
        .borrow_mut()
        .shift_remove(&DictKey(Object::from_static("raw")));
    Ok(raw)
}

thread_local! {
    /// `Py_ReprEnter`-style reentrancy guard for `bw_repr`: object ids whose
    /// `__repr__` is currently being rendered. A self-referential `name`
    /// (`test_recursive_repr`) re-enters and must raise `RuntimeError`.
    static BW_REPR_ACTIVE: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// `<_io.BufferedReader>` / `<_io.BufferedReader name='dummy'>` — mirrors
/// CPython's `buffered_repr` (the `name` is taken from the raw stream).
/// `Buffered*.__del__` — CPython's `iobase_finalize`: a stream reclaimed
/// while still open emits an unclosed-file `ResourceWarning` and is closed
/// (flushing buffered writes through to the raw layer — the
/// `test_garbage_collection` variants assert the data reached disk).
/// Errors are swallowed, as in any finalizer.
fn bw_del(args: &[Object]) -> Result<Object, RuntimeError> {
    let Ok(inst) = bw_self(args) else {
        return Ok(Object::None);
    };
    if bw_check_init(&inst).is_err() {
        return Ok(Object::None);
    }
    let open = matches!(bw_closed(args), Ok(c) if !c.is_truthy());
    if open {
        if del_raw_chain_warns(tw_field(&inst, TwHot::Raw)) {
            let repr = match bw_repr(args) {
                Ok(Object::Str(s)) => s.to_string(),
                _ => format!("<_io.{}>", inst.cls().name),
            };
            crate::vm_singletons::push_pending_resource_warning(format!("unclosed file {repr}"));
        }
        // Dispatch `close` *virtually* so a subclass override runs
        // (test_override_destructor records the override call); a close
        // error propagates and the finalizer machinery routes it through
        // `sys.unraisablehook` (test_error_through_destructor).
        py_call(&args[0], "close", &[])?;
    }
    Ok(Object::None)
}

/// `TextIOWrapper.__del__` — same contract as [`bw_del`] for the text layer.
fn tw_del(args: &[Object]) -> Result<Object, RuntimeError> {
    let Ok(inst) = tw_self(args) else {
        return Ok(Object::None);
    };
    if tw_require_init(&inst).is_err() {
        return Ok(Object::None);
    }
    let open = matches!(tw_closed(args), Ok(c) if !c.is_truthy());
    if open {
        if del_raw_chain_warns(tw_field(&inst, TwHot::Buffer)) {
            let repr = match tw_repr(args) {
                Ok(Object::Str(s)) => s.to_string(),
                _ => "<_io.TextIOWrapper>".to_owned(),
            };
            crate::vm_singletons::push_pending_resource_warning(format!("unclosed file {repr}"));
        }
        py_call(&args[0], "close", &[])?;
    }
    Ok(Object::None)
}

/// CPython's `_dealloc_warn` chain gate: a dying buffered/text wrapper only
/// emits the unclosed-file `ResourceWarning` when the delegation walks down
/// to an *open, fd-backed* `FileIO` (`fileio_dealloc_warn`; each `Buffered*`
/// layer merely forwards). Memory-backed raws (`BytesIO`) and pure-Python
/// raws (a mock stream, gzip's `_WriteBufferStream`) have no `_dealloc_warn`
/// hook, so an abandoned wrapper over them dies silently — tarfile's
/// `test_open_nonwritable_fileobj` asserts exactly that for the `GzipFile`
/// internals discarded when opening the archive fails.
fn del_raw_chain_warns(raw: Option<Object>) -> bool {
    let Some(raw) = raw else {
        return false;
    };
    match resolve_raw_pyfile(&raw) {
        Ok(f) => {
            !f.is_closed()
                && matches!(
                    &*f.backend.borrow(),
                    crate::object::FileBackend::Disk(_)
                        | crate::object::FileBackend::Stdout(_)
                        | crate::object::FileBackend::Stderr(_)
                        | crate::object::FileBackend::Stdin
                )
        }
        Err(_) => false,
    }
}

fn bw_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = bw_self(args)?;
    let typename = format!("_io.{}", inst.cls().name);
    let name_obj = if bw_check_init(&inst).is_ok() {
        tw_field(&inst, TwHot::Raw).and_then(|raw| py_get_attr(&raw, "name").ok())
    } else {
        None
    };
    let Some(n) = name_obj else {
        return Ok(Object::from_str(format!("<{typename}>")));
    };
    let id = match &args[0] {
        Object::Instance(i) => Rc::as_ptr(i).cast::<()>() as usize,
        _ => 0,
    };
    if BW_REPR_ACTIVE.with(|s| s.borrow().contains(&id)) {
        return Err(crate::error::runtime_error(format!(
            "reentrant call inside {typename}.__repr__"
        )));
    }
    BW_REPR_ACTIVE.with(|s| s.borrow_mut().push(id));
    // Fallible repr so the nested reentrant `RuntimeError` actually propagates
    // out (an infallible `Object::repr` would swallow it and the recursion guard
    // would be pointless — `test_recursive_repr`).
    let rendered = py_repr(&n);
    BW_REPR_ACTIVE.with(|s| s.borrow_mut().retain(|&x| x != id));
    Ok(Object::from_str(format!("<{typename} name={}>", rendered?)))
}

/// Fallible `repr(obj)` through the running interpreter (dispatches `__repr__`),
/// so errors raised by a nested repr propagate instead of being swallowed.
fn py_repr(obj: &Object) -> Result<String, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| value_error("no running interpreter for stream delegation"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };
    interp.repr_object(obj)
}
