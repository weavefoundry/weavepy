//! Runtime error type.
//!
//! Every dispatch loop failure surfaces as a [`RuntimeError`]. The
//! [`PyException`] variant now wraps a Python instance object — so
//! `except SomeClass as e:` can bind `e` to the actual instance and
//! the exception carries its own `args`, `__cause__`, traceback, etc.

use std::fmt;

use thiserror::Error;

use crate::object::Object;

/// A traceback frame captured as the exception unwinds: the frame's code
/// object (shared, so a raise copies no strings) and its line.
#[derive(Debug, Clone)]
pub struct TracebackEntry {
    pub code: crate::sync::Rc<weavepy_compiler::CodeObject>,
    pub lineno: u32,
}

impl TracebackEntry {
    pub fn filename(&self) -> &str {
        &self.code.filename
    }

    pub fn funcname(&self) -> &str {
        &self.code.name
    }
}

impl PartialEq for TracebackEntry {
    fn eq(&self, other: &Self) -> bool {
        self.lineno == other.lineno
            && self.filename() == other.filename()
            && self.funcname() == other.funcname()
    }
}

/// A Python-visible exception. The wrapped [`Object`] is always an
/// `Object::Instance` whose class's MRO contains `BaseException`.
#[derive(Debug, Clone)]
pub struct PyException {
    pub instance: Object,
    /// Whether the exception has unwound through a frame (which added
    /// that frame's entry to the instance's `__traceback__` chain): a
    /// fresh Rust-raised error has not. The entries themselves live only
    /// in the chain (see [`Self::traceback_entries`]).
    pub traced: bool,
    /// Implicit chaining context (`raise X` inside `except Y:` records
    /// `Y` as `__context__`). Stored separately from `instance.__dict__`
    /// so re-raises through pure Rust paths keep the link intact.
    pub context: Option<Box<PyException>>,
    /// Explicit chaining via `raise X from Y`.
    pub cause: Option<Box<PyException>>,
    /// One-shot marker set by a bare `raise` / `RERAISE`: the *next*
    /// frame-level unwind must not add a traceback entry (CPython
    /// re-raises preserve the original traceback — the re-raise
    /// location is not recorded).
    pub suppress_tb_once: bool,
    /// True once implicit-context chaining has been decided for this
    /// exception (CPython chains exactly once, in `_PyErr_SetObject` at
    /// the raise site). Propagation through Rust boundaries must not
    /// re-chain — user code may have set `__context__ = None` since.
    pub context_settled: bool,
}

impl PyException {
    pub fn new(instance: Object) -> Self {
        Self {
            instance,
            traced: false,
            context: None,
            cause: None,
            suppress_tb_once: false,
            context_settled: false,
        }
    }

    /// Convenience constructor used by Rust-side error helpers — looks
    /// up the named built-in exception class and constructs an
    /// instance carrying `message` as `args[0]`.
    pub fn from_builtin(kind: &str, message: impl Into<String>) -> Self {
        let instance = crate::builtin_types::make_exception(kind, message);
        Self::new(instance)
    }

    /// The class name of the wrapped instance.
    pub fn type_name(&self) -> String {
        match &self.instance {
            Object::Instance(inst) => inst.cls().name.clone(),
            _ => "BaseException".to_owned(),
        }
    }

    /// The exception's first arg, rendered as a string. Used by the
    /// CLI formatter and the `RuntimeError` Display impl.
    pub fn message(&self) -> String {
        crate::builtin_types::exception_message(&self.instance).unwrap_or_default()
    }

    /// The instance's `__traceback__` chain as entries, outermost frame
    /// first ("most recent call last").
    pub fn traceback_entries(&self) -> Vec<TracebackEntry> {
        let mut entries = Vec::new();
        let Object::Instance(inst) = &self.instance else {
            return entries;
        };
        let mut cur = match inst.slot_get("__traceback__") {
            Some(Object::Traceback(tb)) => Some(tb),
            _ => None,
        };
        while let Some(node) = cur {
            entries.push(TracebackEntry {
                code: node.code(),
                lineno: node.lineno,
            });
            cur = node.next.borrow().clone();
        }
        entries
    }

    /// PEP 678: append a string note to the wrapped instance's
    /// `__notes__` list (created on first use). Mirrors
    /// `BaseException.add_note`, but callable from Rust-side machinery
    /// that needs to annotate an exception before re-raising it — e.g.
    /// CPython's `type.__new__` decorates a `__set_name__` failure with
    /// "Error calling __set_name__ on '…' instance '…' in '…'".
    pub fn add_note(&self, note: impl Into<String>) {
        use crate::object::DictKey;
        if let Object::Instance(inst) = &self.instance {
            let key = DictKey(Object::from_static("__notes__"));
            let mut dict = inst.dict_cell().borrow_mut();
            let mut notes = match dict.get(&key) {
                Some(Object::List(l)) => l.borrow().clone(),
                _ => Vec::new(),
            };
            notes.push(Object::from_str(note.into()));
            dict.insert(
                key,
                Object::List(crate::sync::Rc::new(crate::sync::GilCell::new(notes))),
            );
        }
    }

    /// `true` when this exception is a `KeyboardInterrupt` (or a
    /// subclass). The CLI uses it to reproduce CPython's `exit_sigint()`:
    /// an unhandled `KeyboardInterrupt` at the top level re-raises
    /// `SIGINT` under `SIG_DFL` so the process dies *by the signal*
    /// (`returncode == -SIGINT`), not with a plain code 1
    /// (`test_signal.PosixTests.test_keyboard_interrupt_exit_code`).
    pub fn is_keyboard_interrupt(&self) -> bool {
        let Object::Instance(inst) = &self.instance else {
            return false;
        };
        inst.cls()
            .is_subclass_of(&crate::builtin_types::builtin_types().keyboard_interrupt)
    }

    /// When this exception is a `SystemExit` (or a subclass), return
    /// its exit `code`: the explicit `.code` attribute, falling back to
    /// the single `args` element (`()` → `None`, `(x,)` → `x`,
    /// `(a, b, …)` → the tuple). Returns `None` for any other
    /// exception. Used by the CLI to terminate like CPython — honouring
    /// the code and suppressing the traceback — so `weavepy -m unittest`
    /// / `-m test` and bare `sys.exit()` behave as a drop-in would.
    pub fn system_exit_code(&self) -> Option<Object> {
        let Object::Instance(inst) = &self.instance else {
            return None;
        };
        if !inst
            .cls()
            .is_subclass_of(&crate::builtin_types::builtin_types().system_exit)
        {
            return None;
        }
        // `code`/`args` live in the exception slot table; a user
        // subclass assigning `self.code = …` without the descriptor
        // (plain instance attribute) lands in the dict — honour both.
        let code = inst.slot_get("code").or_else(|| {
            inst.dict_cell()
                .borrow()
                .get(&crate::object::StrKey("code"))
                .cloned()
        });
        if let Some(code) = code {
            return Some(code);
        }
        if let Some(Object::Tuple(args)) = inst.slot_get("args") {
            return Some(match args.len() {
                0 => Object::None,
                1 => args[0].clone(),
                _ => Object::Tuple(args),
            });
        }
        Some(Object::None)
    }
}

impl PartialEq for PyException {
    fn eq(&self, other: &Self) -> bool {
        // Identity for trapped equality use-cases; deep equality of
        // exception instances isn't a meaningful operation.
        self.type_name() == other.type_name() && self.message() == other.message()
    }
}

impl Eq for PyException {}

impl fmt::Display for PyException {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = self.message();
        if msg.is_empty() {
            write!(f, "{}", self.type_name())
        } else {
            write!(f, "{}: {}", self.type_name(), msg)
        }
    }
}

/// Top-level VM error.
#[derive(Debug, Clone, Error)]
pub enum RuntimeError {
    #[error("{0}")]
    PyException(PyException),
    #[error("internal error: {0}")]
    Internal(String),
}

impl PartialEq for RuntimeError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (RuntimeError::PyException(a), RuntimeError::PyException(b)) => a == b,
            (RuntimeError::Internal(a), RuntimeError::Internal(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for RuntimeError {}

/// Set an attribute in a wrapped exception instance's `__dict__` unless
/// already present. Used by raise sites that enrich exceptions with
/// structured fields the way CPython's C raisers do (`AttributeError.name`
/// / `.obj`, `NameError.name`, `ImportError.name_from`, …).
pub fn set_exception_attr(err: &RuntimeError, key: &'static str, value: Object) {
    if let RuntimeError::PyException(pe) = err {
        if let Object::Instance(inst) = &pe.instance {
            if inst.slot_get(key).is_none() {
                inst.slot_set(key, value);
            }
        }
    }
}

pub fn type_error(message: impl Into<String>) -> RuntimeError {
    let message = message.into();
    if let Some(needle) = crate::hot_gates::env_flags::te_bt() {
        if message.contains(needle) {
            eprintln!(
                "[TE_BT] TypeError({message})\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
    }
    of_class(|bt| &bt.type_error, message)
}

pub fn value_error(message: impl Into<String>) -> RuntimeError {
    of_class(|bt| &bt.value_error, message)
}

pub fn name_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("NameError", message))
}

pub fn attribute_error(message: impl Into<String>) -> RuntimeError {
    // `name` and `obj` are laid out unset, so the attribute load the
    // error propagates through stores them in place (see
    // `attr_error_context_laid_out`).
    let message: String = message.into();
    let arg = (!message.is_empty()).then(|| Object::from_str(message));
    let instance = crate::builtin_types::exception_from_parts_with(
        crate::builtin_types::builtin_types()
            .attribute_error
            .clone(),
        arg,
        [("name", Object::Unbound), ("obj", Object::Unbound)],
    );
    RuntimeError::PyException(PyException::new(instance))
}

/// `AttributeError` carrying the structured `.name`/`.obj` fields
/// CPython's C raise sites populate (PEP 3134-adjacent; used by
/// suggestion machinery and asserted on by `test_exceptions`).
pub fn attribute_error_named(obj: &Object, name: &str) -> RuntimeError {
    attribute_error_named_obj(obj, name, None)
}

/// [`attribute_error_named`] whose `name` field is `name_obj` when given
/// (see [`attribute_error_parts`]).
pub(crate) fn attribute_error_named_obj(
    obj: &Object,
    name: &str,
    name_obj: Option<&Object>,
) -> RuntimeError {
    attribute_error_named_memo(obj, name, name_obj, None)
}

/// [`attribute_error_named_obj`] with a message memo (see
/// [`attribute_error_parts_memo`]).
pub(crate) fn attribute_error_named_memo(
    obj: &Object,
    name: &str,
    name_obj: Option<&Object>,
    memo: Option<&std::cell::RefCell<Option<(u64, crate::shared_value::SharedStr)>>>,
) -> RuntimeError {
    // Built in one step (message, `args` and both fields): a failing
    // lookup under `getattr(o, n, default)` or `except AttributeError`
    // is a hot path.
    // (An instance's class name is borrowed, not copied.)
    // A message kept for the receiver's class at its present version
    // (which renaming the class moves) and the same name: reused.
    let ver = match obj {
        Object::Instance(inst) => inst.cls_raw().attr_version.get(),
        _ => 0,
    };
    if ver != 0 {
        let kept = memo.and_then(|m| {
            let m = m.try_borrow().ok()?;
            let (v, s) = m.as_ref()?;
            let b = s.as_bytes();
            (*v == ver
                && b.len() > name.len() + 1
                && b[b.len() - 1 - name.len()..b.len() - 1] == *name.as_bytes())
            .then(|| s.clone())
        });
        if let Some(message) = kept {
            return attribute_error_message(obj, name, name_obj, message);
        }
    }
    let message = attribute_error_text(obj, name);
    if ver != 0 {
        if let Some(Ok(mut m)) = memo.map(|m| m.try_borrow_mut()) {
            *m = Some((ver, message.clone()));
        }
    }
    attribute_error_message(obj, name, name_obj, message)
}

/// The message of the [`attribute_error_named`] for `obj` and `name`.
pub fn attribute_error_text(obj: &Object, name: &str) -> crate::shared_value::SharedStr {
    let cls = match obj {
        Object::Instance(inst) => Some(inst.cls()),
        _ => None,
    };
    // (A class renamed by `C.__name__ = ...` keeps the new name in its
    // dict, which `type`'s getset reads first, as the message does.)
    // (The dict's key summary rules the name out without a probe.)
    static NAME_HASH: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let renamed = cls.as_ref().and_then(|c| {
        let hash = *NAME_HASH.get_or_init(|| crate::object::py_str_hash("__name__"));
        let d = c.dict.try_borrow().ok()?;
        if !d.may_hold_str_hash(hash) {
            return None;
        }
        let key = crate::object::StrKeyHashed {
            s: "__name__",
            hash,
        };
        match d.get(&key) {
            Some(Object::Str(s)) => Some(s.clone()),
            _ => None,
        }
    });
    let owned;
    let type_name: &str = match (&cls, &renamed) {
        (Some(c), Some(r)) if c.c_tp_name.get().is_none() => r,
        (Some(c), None) if c.c_tp_name.get().is_none() => &c.name,
        _ => {
            owned = obj.type_name_owned();
            &owned
        }
    };
    crate::shared_value::SharedStr::concat(&["'", type_name, NO_ATTRIBUTE, name, "'"])
}

/// [`attribute_error_named`] whose message names the type `type_name`
/// (a `__slots__` member's error names the class by its qualified name,
/// as CPython's `member_get` does).
pub fn attribute_error_typed(obj: &Object, name: &str, type_name: &str) -> RuntimeError {
    attribute_error_parts(obj, name, None, type_name)
}

/// [`attribute_error_typed`] whose `name` field is `name_obj` when given
/// (the code's interned name, shared rather than copied).
pub(crate) fn attribute_error_parts(
    obj: &Object,
    name: &str,
    name_obj: Option<&Object>,
    type_name: &str,
) -> RuntimeError {
    attribute_error_parts_memo(obj, name, name_obj, type_name, None)
}

/// The middle of an [`attribute_error_parts`] message.
const NO_ATTRIBUTE: &str = "' object has no attribute '";

/// Whether `m` is the [`attribute_error_parts`] message for `type_name`
/// and `name`, byte for byte.
fn attribute_message_is(m: &str, type_name: &str, name: &str) -> bool {
    let (b, t, n) = (m.as_bytes(), type_name.len(), name.len());
    b.len() == t + n + NO_ATTRIBUTE.len() + 2
        && b[0] == b'\''
        && b[b.len() - 1] == b'\''
        && b[1..=t] == *type_name.as_bytes()
        && b[1 + t..1 + t + NO_ATTRIBUTE.len()] == *NO_ATTRIBUTE.as_bytes()
        && b[b.len() - 1 - n..b.len() - 1] == *name.as_bytes()
}

/// [`attribute_error_parts`] whose message is `memo`'s when that reads
/// the same, and is kept there otherwise (a site that misses one name on
/// one class formats the message once).
pub(crate) fn attribute_error_parts_memo(
    obj: &Object,
    name: &str,
    name_obj: Option<&Object>,
    type_name: &str,
    memo: Option<&std::cell::RefCell<Option<(u64, crate::shared_value::SharedStr)>>>,
) -> RuntimeError {
    let kept = memo.and_then(|m| {
        m.try_borrow()
            .ok()?
            .as_ref()
            .filter(|(_, s)| attribute_message_is(s, type_name, name))
            .map(|(_, s)| s.clone())
    });
    let message = kept.unwrap_or_else(|| {
        let message =
            crate::shared_value::SharedStr::concat(&["'", type_name, NO_ATTRIBUTE, name, "'"]);
        if let Some(Ok(mut m)) = memo.map(|m| m.try_borrow_mut()) {
            *m = Some((0, message.clone()));
        }
        message
    });
    attribute_error_message(obj, name, name_obj, message)
}

/// The `AttributeError` for `name` missing on `obj`, with `message`.
fn attribute_error_message(
    obj: &Object,
    name: &str,
    name_obj: Option<&Object>,
    message: crate::shared_value::SharedStr,
) -> RuntimeError {
    let name_obj = match name_obj {
        Some(n @ Object::Str(s)) if &**s == name => n.clone(),
        _ => Object::from_str(name),
    };
    let instance = crate::builtin_types::exception_from_parts_with(
        crate::builtin_types::builtin_types()
            .attribute_error
            .clone(),
        Some(Object::Str(message)),
        [("name", name_obj), ("obj", obj.clone())],
    );
    RuntimeError::PyException(PyException::new(instance))
}

pub fn key_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("KeyError", message))
}

/// A `KeyError` whose `args[0]` is the missing key *object* (so
/// `e.args[0] is key`), matching CPython's `set.remove`/`dict[…]` —
/// `str(e)` still renders `repr(key)`.
pub fn key_error_object(key: crate::object::Object) -> RuntimeError {
    RuntimeError::PyException(PyException::new(
        crate::builtin_types::make_exception_with_object("KeyError", key),
    ))
}

pub fn index_error(message: impl Into<String>) -> RuntimeError {
    of_class(|bt| &bt.index_error, message)
}

pub fn zero_division_error(message: impl Into<String>) -> RuntimeError {
    of_class(|bt| &bt.zero_division_error, message)
}

/// `LookupError` — CPython raises this (not `ValueError`) for unknown
/// codec names and error handlers (`codecs.lookup`, `bytes(s, encoding=…)`).
pub fn lookup_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("LookupError", message))
}

/// `BufferError` — raised when a length-changing operation hits a
/// `bytearray` with live buffer exports (`memoryview`, or a search
/// method's internal export held across re-entrant argument coercion).
pub fn buffer_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("BufferError", message))
}

pub fn memory_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("MemoryError", message))
}

pub fn overflow_error(message: impl Into<String>) -> RuntimeError {
    of_class(|bt| &bt.overflow_error, message)
}

/// `UnicodeEncodeError` carrying the canonical `(encoding, object, start,
/// end, reason)` payload. Surfaced by the strict-mode codec when a
/// character can't be encoded, so `str.encode()` failures are catchable as
/// `UnicodeEncodeError` (not just `ValueError`).
pub fn unicode_encode_error(
    encoding: &str,
    object: &str,
    start: usize,
    end: usize,
    reason: &str,
) -> RuntimeError {
    RuntimeError::PyException(PyException::new(
        crate::builtin_types::make_unicode_encode_error(encoding, object, start, end, reason),
    ))
}

/// [`unicode_encode_error`] with the failing text as an [`Object`], so a
/// surrogate-carrying `WStr` reaches the exception intact (see
/// [`crate::builtin_types::make_unicode_encode_error_obj`]).
pub fn unicode_encode_error_obj(
    encoding: &str,
    object: Object,
    start: usize,
    end: usize,
    reason: &str,
) -> RuntimeError {
    RuntimeError::PyException(PyException::new(
        crate::builtin_types::make_unicode_encode_error_obj(encoding, object, start, end, reason),
    ))
}

/// `UnicodeDecodeError` carrying the canonical `(encoding, object, start,
/// end, reason)` payload — the strict-mode decode counterpart of
/// [`unicode_encode_error`], so `bytes.decode()` failures are catchable
/// as `UnicodeDecodeError` (not just `ValueError`).
pub fn unicode_decode_error(
    encoding: &str,
    object: &[u8],
    start: usize,
    end: usize,
    reason: &str,
) -> RuntimeError {
    RuntimeError::PyException(PyException::new(
        crate::builtin_types::make_unicode_decode_error(encoding, object, start, end, reason),
    ))
}

/// `RecursionError` — raised when the per-thread Python call depth /
/// native-recursion guard (RFC 0037 WS1) is exceeded. CPython raises
/// this from `Py_EnterRecursiveCall`, including on the C-level recursion
/// inside `do_richcompare`/`repr` of reflexive containers.
pub fn recursion_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("RecursionError", message))
}

pub fn stop_iteration() -> RuntimeError {
    of_class(|bt| &bt.stop_iteration, "")
}

/// An exception of the built-in class `class` picks, with `message` (none
/// for an empty one): the common kinds' constructors, with no lookup of
/// the class by name.
#[inline]
fn of_class(
    class: impl FnOnce(
        &crate::builtin_types::BuiltinTypes,
    ) -> &crate::sync::Rc<crate::types::TypeObject>,
    message: impl Into<String>,
) -> RuntimeError {
    let class = class(crate::builtin_types::builtin_types()).clone();
    RuntimeError::PyException(PyException::new(
        crate::builtin_types::make_exception_with_class(class, message),
    ))
}

/// `StopAsyncIteration` (PEP 525) — raised by async iterators to
/// signal the end of iteration. Distinct from `StopIteration` so
/// `async for` doesn't accidentally swallow a synchronous
/// `StopIteration` that bubbled through user code.
pub fn stop_async_iteration() -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("StopAsyncIteration", ""))
}

/// `StopIteration(value)` — used by generators to surface the value
/// of a `return` statement. The wrapped value is exposed as `.value`
/// on the exception instance.
pub fn stop_iteration_with(value: Object) -> RuntimeError {
    // `value` is the return value; a bare `return` (value None) raises
    // `StopIteration()` with *empty* args, so `str(e)` renders bare and
    // `e.args` is `()` — CPython's `gen_return` only packs non-None
    // return values. (The family's construction sets `.value` from the
    // argument, `None` without one.)
    let arg = (!matches!(value, Object::None)).then_some(value);
    RuntimeError::PyException(PyException::new(
        crate::builtin_types::exception_from_parts(
            crate::builtin_types::builtin_types().stop_iteration.clone(),
            arg,
        ),
    ))
}

pub fn not_implemented_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("NotImplementedError", message))
}

pub fn runtime_error(message: impl Into<String>) -> RuntimeError {
    of_class(|bt| &bt.runtime_error, message)
}

pub fn assertion_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("AssertionError", message))
}

pub fn unbound_local_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("UnboundLocalError", message))
}

pub fn import_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("ImportError", message))
}

/// A bare `SyntaxError` carrying only a message — no source location.
/// Used for compiler-phase failures (e.g. `'return' outside function`)
/// that don't track a byte offset, so `str(e)` is just the message.
pub fn syntax_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("SyntaxError", message))
}

/// A `SyntaxError` with CPython's full location payload. Sets `.msg`,
/// `.filename`, `.lineno`, `.offset`, and `.text` on the instance and
/// shapes `args` as `(msg, (filename, lineno, offset, text))`, exactly as
/// CPython's parser does — so `str(e)` renders
/// `"<msg> (<basename>, line <lineno>)"` and the attributes are
/// inspectable (`e.lineno`, `e.offset`, …).
pub fn syntax_error_located(
    message: impl Into<String>,
    filename: Option<&str>,
    lineno: Option<u32>,
    offset: Option<u32>,
    text: Option<&str>,
) -> RuntimeError {
    syntax_error_located_as("SyntaxError", message, filename, lineno, offset, text)
}

/// [`syntax_error_located`] with an explicit exception class —
/// `IndentationError` / `TabError` share SyntaxError's location payload.
pub fn syntax_error_located_as(
    class: &'static str,
    message: impl Into<String>,
    filename: Option<&str>,
    lineno: Option<u32>,
    offset: Option<u32>,
    text: Option<&str>,
) -> RuntimeError {
    let message = message.into();
    let pe = PyException::from_builtin(class, message.clone());
    if let Object::Instance(inst) = &pe.instance {
        let msg_obj = Object::from_str(message);
        let file_obj = filename.map_or(Object::None, Object::from_str);
        let line_obj = lineno.map_or(Object::None, |n| Object::Int(i64::from(n)));
        let off_obj = offset.map_or(Object::None, |n| Object::Int(i64::from(n)));
        let text_obj = text.map_or(Object::None, Object::from_str);
        let detail = Object::new_tuple_array([
            file_obj.clone(),
            line_obj.clone(),
            off_obj.clone(),
            text_obj.clone(),
        ]);
        inst.slot_set("msg", msg_obj.clone());
        inst.slot_set("filename", file_obj);
        inst.slot_set("lineno", line_obj);
        inst.slot_set("offset", off_obj);
        inst.slot_set("text", text_obj);
        inst.slot_set("args", Object::new_tuple_array([msg_obj, detail]));
    }
    RuntimeError::PyException(pe)
}

pub fn module_not_found_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("ModuleNotFoundError", message))
}

pub fn os_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("OSError", message))
}

/// Build an `OSError` with a populated `errno`/`strerror` (and the matching
/// `(errno, strerror)` `args`), so callers that branch on `exc.errno`
/// — e.g. `asyncore`'s `_DISCONNECTED` check, `socket`/`ssl` cleanup paths
/// — classify it correctly. Mirrors CPython's `OSError(errno, strerror)`.
pub fn os_error_with_errno(errno: i32, strerror: impl Into<String>) -> RuntimeError {
    oserror_subclass_with_errno("OSError", errno, strerror)
}

/// Like [`os_error_with_errno`] but for a specific `OSError` subclass
/// (`ConnectionResetError`, `ConnectionAbortedError`, …) — CPython picks the
/// subclass from the errno in `oserror_new`, so a native error that carries
/// ECONNRESET must both be a `ConnectionResetError` *and* expose the errno.
pub fn oserror_subclass_with_errno(
    class: &'static str,
    errno: i32,
    strerror: impl Into<String>,
) -> RuntimeError {
    use crate::object::Object;
    let strerror = strerror.into();
    let pe = PyException::from_builtin(class, strerror.clone());
    if let Object::Instance(inst) = &pe.instance {
        inst.slot_set("errno", Object::Int(i64::from(errno)));
        inst.slot_set("strerror", Object::from_str(strerror.clone()));
        inst.slot_set(
            "args",
            Object::new_tuple_array([Object::Int(i64::from(errno)), Object::from_str(strerror)]),
        );
    }
    RuntimeError::PyException(pe)
}

pub fn blocking_io_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("BlockingIOError", message))
}

/// Construct the three-arg `BlockingIOError(errno, strerror, characters_written)`
/// form whose third positional sets `.characters_written` (and leaves
/// `.filename` unset), matching CPython's `oserror_init` special case. This is
/// what `_io.BufferedWriter` raises on a partial non-blocking flush
/// (`test_io.test_write_non_blocking`).
pub fn blocking_io_error_written(
    errno: i32,
    strerror: &str,
    characters_written: i64,
) -> RuntimeError {
    use crate::object::Object;
    let pe = PyException::from_builtin("BlockingIOError", strerror.to_owned());
    if let Object::Instance(inst) = &pe.instance {
        inst.slot_set("errno", Object::Int(i64::from(errno)));
        inst.slot_set("strerror", Object::from_str(strerror));
        inst.slot_set("characters_written", Object::Int(characters_written));
        inst.slot_set(
            "args",
            Object::new_tuple_array([
                Object::Int(i64::from(errno)),
                Object::from_str(strerror),
                Object::Int(characters_written),
            ]),
        );
    }
    RuntimeError::PyException(pe)
}

pub fn broken_pipe_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("BrokenPipeError", message))
}

pub fn connection_aborted_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("ConnectionAbortedError", message))
}

pub fn connection_refused_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("ConnectionRefusedError", message))
}

pub fn connection_reset_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("ConnectionResetError", message))
}

pub fn file_exists_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("FileExistsError", message))
}

pub fn file_not_found_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("FileNotFoundError", message))
}

pub fn interrupted_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("InterruptedError", message))
}

pub fn is_a_directory_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("IsADirectoryError", message))
}

pub fn not_a_directory_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("NotADirectoryError", message))
}

pub fn permission_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("PermissionError", message))
}

pub fn timeout_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("TimeoutError", message))
}

pub fn child_process_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::PyException(PyException::from_builtin("ChildProcessError", message))
}

/// Translate a `std::io::Error` into the most specific
/// CPython-style exception we can. Falls back to a generic
/// `OSError` for unrecognised kinds.
pub fn io_error_to_py(err: &std::io::Error) -> RuntimeError {
    io_error_to_py_named(err, None)
}

/// As [`io_error_to_py`], but attaches the offending path so the exception
/// reads like CPython's: `[Errno 2] No such file or directory: 'name'`, with
/// `.errno` / `.strerror` / `.filename` populated to match.
pub fn io_error_to_py_named(err: &std::io::Error, filename: Option<&str>) -> RuntimeError {
    io_error_to_py_named2(err, filename, None)
}

/// Build a CPython-shaped `OSError` (subclassed per PEP 3151 by
/// errno) directly from its parts. This is the shared constructor for
/// paths where `std::io::Error` can't carry the truth: the Windows
/// CRT errno domain, and Win32 failures where `.winerror` must be
/// preserved alongside the errmap-translated errno (RFC 0063).
pub fn os_error_from_parts(
    errno: i32,
    strerror: String,
    filename: Option<&str>,
    filename2: Option<&str>,
    winerror: Option<i64>,
) -> RuntimeError {
    // Mirror `OSError.__str__`: the Windows form renders the original
    // Win32 code (`[WinError 5] Access is denied: 'path'`); the POSIX
    // form renders the errno.
    let suffix = match (filename, filename2) {
        (Some(f), Some(f2)) => format!(": '{f}' -> '{f2}'"),
        (Some(f), None) => format!(": '{f}'"),
        (None, _) => String::new(),
    };
    let message = match winerror {
        Some(w) => format!("[WinError {w}] {strerror}{suffix}"),
        None => format!("[Errno {errno}] {strerror}{suffix}"),
    };
    let mut runtime = oserror_for_errno(errno, message);
    if let RuntimeError::PyException(ref mut exc) = runtime {
        if let crate::object::Object::Instance(inst) = &exc.instance {
            use crate::object::Object;
            inst.slot_set("errno", Object::Int(i64::from(errno)));
            inst.slot_set(
                "args",
                Object::new_tuple_array([
                    Object::Int(i64::from(errno)),
                    Object::from_str(strerror.clone()),
                ]),
            );
            inst.slot_set("strerror", Object::from_str(strerror));
            if let Some(w) = winerror {
                inst.slot_set("winerror", Object::Int(w));
            }
            if let Some(f) = filename {
                inst.slot_set("filename", Object::from_str(f));
            }
            if let Some(f2) = filename2 {
                inst.slot_set("filename2", Object::from_str(f2));
            }
        }
    }
    runtime
}

/// The PEP 3151 `OSError`-subclass choice for an errno, using the
/// CPython-truthful cross-platform constants (`py_errno`) — on
/// Windows the socket family compares against the `WSAE*` values,
/// exactly like `Objects/exceptions.c` after its `WSAE` redefines.
fn oserror_for_errno(n: i32, message: String) -> RuntimeError {
    use crate::py_errno as e;
    if n == e::EISDIR {
        is_a_directory_error(message)
    } else if n == e::ENOTDIR {
        not_a_directory_error(message)
    } else if n == e::EAGAIN || n == e::EWOULDBLOCK || n == e::EINPROGRESS || n == e::EALREADY {
        blocking_io_error(message)
    } else if n == e::EINTR {
        interrupted_error(message)
    } else if n == e::ECONNREFUSED {
        connection_refused_error(message)
    } else if n == e::ECONNRESET {
        connection_reset_error(message)
    } else if n == e::ECONNABORTED {
        connection_aborted_error(message)
    } else if n == e::EPIPE || crate::is_eshutdown(n) {
        broken_pipe_error(message)
    } else if n == e::ECHILD {
        child_process_error(message)
    } else if n == e::EEXIST {
        file_exists_error(message)
    } else if n == e::ENOENT {
        file_not_found_error(message)
    } else if n == e::EACCES || n == eperm_value() {
        permission_error(message)
    } else if n == e::ETIMEDOUT {
        timeout_error(message)
    } else {
        os_error(message)
    }
}

#[cfg(unix)]
fn eperm_value() -> i32 {
    libc::EPERM
}

#[cfg(windows)]
fn eperm_value() -> i32 {
    1 // CRT EPERM
}

/// As [`io_error_to_py_named`], but for two-path syscalls (`rename`, `link`,
/// `symlink`, `replace`): populates `.filename` *and* `.filename2` and renders
/// `[Errno N] strerror: 'src' -> 'dst'`, matching CPython's `OSError.__str__`.
pub fn io_error_to_py_named2(
    err: &std::io::Error,
    filename: Option<&str>,
    filename2: Option<&str>,
) -> RuntimeError {
    use std::io::ErrorKind::{
        AlreadyExists, BrokenPipe, ConnectionAborted, ConnectionRefused, ConnectionReset,
        Interrupted, NotFound, PermissionDenied, TimedOut, WouldBlock,
    };
    // On Windows, `raw_os_error` is a *Win32* code (`GetLastError`
    // domain): translate through CPython's errmap, preserve the
    // original on `.winerror`, and take strerror from
    // `FormatMessageW` — the CPython-on-Windows shape (RFC 0063).
    #[cfg(windows)]
    if let Some(w) = err.raw_os_error() {
        use crate::stdlib::nt_support;
        return os_error_from_parts(
            nt_support::winerror_to_errno(w),
            nt_support::format_message(w),
            filename,
            filename2,
            Some(i64::from(w)),
        );
    }
    let errno = err.raw_os_error();
    #[cfg(not(windows))]
    if let Some(rt) = errno.and_then(|n| {
        os_error_quick(
            n,
            filename.map(Object::from_str),
            filename2.map(Object::from_str),
        )
    }) {
        return rt;
    }
    // CPython's `strerror` is the bare OS message; Rust appends a
    // " (os error N)" decoration we strip so the text matches CPython.
    let raw = err.to_string();
    let strerror = match raw.find(" (os error ") {
        Some(i) => raw[..i].to_string(),
        None => raw,
    };
    // Mirror `OSError.__str__`: "[Errno N] strerror: 'filename'[ -> 'filename2']".
    let suffix = match (filename, filename2) {
        (Some(f), Some(f2)) => format!(": '{f}' -> '{f2}'"),
        (Some(f), None) => format!(": '{f}'"),
        (None, _) => String::new(),
    };
    let message = match errno {
        Some(n) => format!("[Errno {n}] {strerror}{suffix}"),
        None => format!("{strerror}{suffix}"),
    };
    // Dispatch on the raw `errno` first (via `libc`, so the numbers are
    // correct per-platform): `std::io::ErrorKind` collapses or omits
    // several errnos that map to distinct CPython `OSError` subclasses
    // under PEP 3151. Most important here: `EINPROGRESS`/`EALREADY` have
    // no `ErrorKind` variant but must become `BlockingIOError`, which is
    // what asyncio's non-blocking `sock_connect` catches.
    let mut runtime = match errno {
        Some(n) if n == libc::EISDIR => is_a_directory_error(message),
        Some(n) if n == libc::ENOTDIR => not_a_directory_error(message),
        Some(n)
            if n == libc::EAGAIN
                || n == libc::EWOULDBLOCK
                || n == libc::EINPROGRESS
                || n == libc::EALREADY =>
        {
            blocking_io_error(message)
        }
        Some(n) if n == libc::EINTR => interrupted_error(message),
        Some(n) if n == libc::ECONNREFUSED => connection_refused_error(message),
        Some(n) if n == libc::ECONNRESET => connection_reset_error(message),
        Some(n) if n == libc::ECONNABORTED => connection_aborted_error(message),
        Some(n) if n == libc::EPIPE || crate::is_eshutdown(n) => broken_pipe_error(message),
        Some(n) if n == libc::ECHILD => child_process_error(message),
        Some(n) if n == libc::ESRCH => {
            RuntimeError::PyException(PyException::from_builtin("ProcessLookupError", message))
        }
        Some(n) if n == libc::EEXIST => file_exists_error(message),
        Some(n) if n == libc::ENOENT => file_not_found_error(message),
        Some(n) if n == libc::EACCES || n == libc::EPERM => permission_error(message),
        Some(n) if n == libc::ETIMEDOUT => timeout_error(message),
        _ => match err.kind() {
            NotFound => file_not_found_error(message),
            PermissionDenied => permission_error(message),
            ConnectionRefused => connection_refused_error(message),
            ConnectionReset => connection_reset_error(message),
            ConnectionAborted => connection_aborted_error(message),
            BrokenPipe => broken_pipe_error(message),
            TimedOut => timeout_error(message),
            WouldBlock => blocking_io_error(message),
            Interrupted => interrupted_error(message),
            AlreadyExists => file_exists_error(message),
            _ => os_error(message),
        },
    };
    if let RuntimeError::PyException(ref mut exc) = runtime {
        if let crate::object::Object::Instance(inst) = &exc.instance {
            use crate::object::Object;
            if let Some(errno) = errno {
                inst.slot_set("errno", Object::Int(i64::from(errno)));
                // CPython: a syscall `OSError` carries `args == (errno,
                // strerror)`, so `e.args[0]` is the integer errno (not
                // the formatted message). The `[Errno N] …` rendering is
                // reconstructed by `OSError.__str__` from these fields.
                inst.slot_set(
                    "args",
                    Object::new_tuple_array([
                        Object::Int(i64::from(errno)),
                        Object::from_str(strerror.clone()),
                    ]),
                );
            }
            inst.slot_set("strerror", Object::from_str(strerror));
            if let Some(f) = filename {
                inst.slot_set("filename", Object::from_str(f));
            }
            if let Some(f2) = filename2 {
                inst.slot_set("filename2", Object::from_str(f2));
            }
        }
    }
    runtime
}

/// Bumped when `locale.setlocale` changes the process locale, so the
/// per-thread `strerror` texts below are looked up again in the new
/// language.
#[cfg(not(windows))]
static STRERROR_GENERATION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Forget the cached `strerror` texts (the locale changed).
#[cfg(unix)]
pub(crate) fn forget_strerror_texts() {
    STRERROR_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// The bare OS message for `errno` as a `str`, as CPython's `strerror`
/// gives it: Rust's " (os error N)" decoration stripped. The text is
/// kept per thread until the locale changes, so a raise that fails the
/// same way again (a `stat` miss in a loop) neither formats nor
/// translates it again.
#[cfg(not(windows))]
fn strerror_text(errno: i32) -> Object {
    use std::cell::RefCell;
    thread_local! {
        static TEXTS: crate::gil::ReleaseUnderGil<RefCell<(u32, Vec<Option<Object>>)>> =
            const { crate::gil::ReleaseUnderGil::new(RefCell::new((0, Vec::new()))) };
    }
    let generation = STRERROR_GENERATION.load(std::sync::atomic::Ordering::Relaxed);
    let slot = usize::try_from(errno).ok().filter(|&i| i < 256);
    let cached = TEXTS.with(|t| {
        let mut t = t.borrow_mut();
        if t.0 != generation {
            t.0 = generation;
            t.1.clear();
        }
        slot.and_then(|i| t.1.get(i).cloned().flatten())
    });
    if let Some(text) = cached {
        return text;
    }
    let raw = std::io::Error::from_raw_os_error(errno).to_string();
    let text = Object::from_str(match raw.find(" (os error ") {
        Some(i) => &raw[..i],
        None => &raw,
    });
    if let Some(i) = slot {
        TEXTS.with(|t| {
            let mut t = t.borrow_mut();
            if t.0 == generation {
                if t.1.len() <= i {
                    t.1.resize(i + 1, None);
                }
                t.1[i] = Some(text.clone());
            }
        });
    }
    text
}

/// The `OSError` of a failed syscall, of the subclass its errno names
/// (PEP 3151, as the general path maps them), built with all of its
/// fields in one step: `args == (errno, strerror)`, then `errno`,
/// `strerror` and the filenames, the order the general path stores them
/// in. `None` for a second filename without a first, which takes the
/// general path.
#[cfg(not(windows))]
fn os_error_quick(
    errno: i32,
    filename: Option<Object>,
    filename2: Option<Object>,
) -> Option<RuntimeError> {
    use crate::sync::Rc;
    use crate::types::{PyInstance, SlotStorage};
    let bt = crate::builtin_types::builtin_types();
    let class = if errno == libc::ENOENT {
        bt.file_not_found_error.clone()
    } else if errno == libc::ENOTDIR {
        bt.not_a_directory_error.clone()
    } else if errno == libc::EISDIR {
        bt.is_a_directory_error.clone()
    } else if errno == libc::EEXIST {
        bt.file_exists_error.clone()
    } else if errno == libc::EACCES || errno == libc::EPERM {
        bt.permission_error.clone()
    } else if errno == libc::EAGAIN
        || errno == libc::EWOULDBLOCK
        || errno == libc::EINPROGRESS
        || errno == libc::EALREADY
    {
        bt.blocking_io_error.clone()
    } else if errno == libc::EINTR {
        bt.interrupted_error.clone()
    } else if errno == libc::ECONNREFUSED {
        bt.connection_refused_error.clone()
    } else if errno == libc::ECONNRESET {
        bt.connection_reset_error.clone()
    } else if errno == libc::ECONNABORTED {
        bt.connection_aborted_error.clone()
    } else if errno == libc::EPIPE || crate::is_eshutdown(errno) {
        bt.broken_pipe_error.clone()
    } else if errno == libc::ECHILD {
        bt.child_process_error.clone()
    } else if errno == libc::ESRCH {
        bt.process_lookup_error.clone()
    } else if errno == libc::ETIMEDOUT {
        bt.timeout_error.clone()
    } else {
        // (Every other errno: the general path's `OSError` too.)
        bt.os_error.clone()
    };
    let strerror = strerror_text(errno);
    let code = Object::Int(i64::from(errno));
    let args = Object::new_tuple_array([code.clone(), strerror.clone()]);
    let slots = match (filename, filename2) {
        (None, None) => SlotStorage::exception(args, [("errno", code), ("strerror", strerror)]),
        (Some(f), None) => SlotStorage::exception(
            args,
            [("errno", code), ("strerror", strerror), ("filename", f)],
        ),
        (Some(f), Some(f2)) => SlotStorage::exception(
            args,
            [
                ("errno", code),
                ("strerror", strerror),
                ("filename", f),
                ("filename2", f2),
            ],
        ),
        (None, Some(_)) => return None,
    };
    let instance = Object::Instance(Rc::new(PyInstance::with_slots(class, slots)));
    Some(RuntimeError::PyException(PyException::new(instance)))
}

/// Overwrite an already-built `OSError`'s `.filename` (and optionally
/// `.filename2`) attribute with a specific object, *preserving its identity*.
/// CPython's `path_error`/`path_error2` stash the exact `PyObject*` path
/// argument, so `err.filename is path` holds even for a `str` subclass or a
/// `bytes` path (`test_os.test_oserror_filename`). Cloning an `Rc`-backed
/// [`Object`] keeps the same allocation, so the `is` check passes.
fn set_oserror_filename_obj(rt: &mut RuntimeError, filename: Object, filename2: Option<Object>) {
    use crate::object::Object;
    if let RuntimeError::PyException(exc) = rt {
        if let Object::Instance(inst) = &exc.instance {
            inst.slot_set("filename", filename);
            if let Some(f2) = filename2 {
                inst.slot_set("filename2", f2);
            }
        }
    }
}

/// Like [`io_error_to_py_named`], but keeps the *identity* of the original
/// path argument as `.filename`. `display` is the textual form used only for
/// the `[Errno N] strerror: 'name'` message (unchanged from the string path).
pub fn io_error_to_py_path(err: &std::io::Error, path: &Object, display: &str) -> RuntimeError {
    #[cfg(not(windows))]
    if let Some(rt) = err
        .raw_os_error()
        .and_then(|n| os_error_quick(n, Some(path.clone()), None))
    {
        return rt;
    }
    let mut rt = io_error_to_py_named2(err, Some(display), None);
    set_oserror_filename_obj(&mut rt, path.clone(), None);
    rt
}

/// Two-path variant ([`io_error_to_py_named2`]) that preserves the identity of
/// the first path argument as `.filename` (the only one CPython's
/// `test_oserror_filename` checks for `rename`/`replace`/`link`). `.filename2`
/// keeps its textual form.
pub fn io_error_to_py_path2(
    err: &std::io::Error,
    path: &Object,
    display: &str,
    display2: &str,
) -> RuntimeError {
    let mut rt = io_error_to_py_named2(err, Some(display), Some(display2));
    set_oserror_filename_obj(&mut rt, path.clone(), None);
    rt
}
