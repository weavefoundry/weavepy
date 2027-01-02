//! `marshal` — internal byte serialisation for Python objects (RFC 0019).
//!
//! Implements the version-5 marshal format used by CPython 3.14 for
//! `.pyc` files (version 5 adds `TYPE_SLICE`; versions 0..=4 are still
//! written on request). The on-disk format is *not* compatible with
//! CPython's because the embedded code objects use WeavePy's own
//! bytecode, but the surface and the value-encoding map line up so
//! `marshal.dumps(...)` followed by `marshal.loads(...)` round-trips
//! Python values cleanly.
//!
//! RFC 0060 brought the surface to CPython parity:
//! * `version` argument (versions ≥ 3 share repeated objects through
//!   `FLAG_REF`/`TYPE_REF`, which also makes recursive containers
//!   marshallable);
//! * `allow_code=` keyword on all four entry points;
//! * interned strings round-trip their identity;
//! * buffer-protocol inputs (memoryview, array) dump as bytes;
//! * `load(f)` reads incrementally through `readinto`/`read`, leaving
//!   the file position exactly past the value.
//!
//! Surface:
//! * `dump(value, file[, version])` / `dumps(value[, version])`.
//! * `load(file)` / `loads(bytes)`.
//! * `version` — the protocol version; 5 (RFC 0077 WS9).

use std::borrow::Cow;

use crate::fasthash::{FxHashMap, FxHashSet};
use crate::sync::Rc;
use crate::sync::RefCell;

use num_bigint::{BigInt, Sign};

use weavepy_compiler::{cpython_code, CacheTable, CodeObject, Constant};

use crate::error::{type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{
    BuiltinFn, DictData, DictKey, FileBackend, Object, PyComplex, PyFile, PyModule,
};

// CPython `co_flags` bits we round-trip (Include/cpython/code.h). Only the
// bits whose meaning WeavePy tracks on its own `CodeObject` are consumed on
// read; the rest are informational (e.g. `dis`/`inspect` flag display).
const CO_OPTIMIZED: u32 = 0x0001;
const CO_VARARGS: u32 = 0x0004;
const CO_VARKEYWORDS: u32 = 0x0008;
const CO_NESTED: u32 = 0x0010;
const CO_GENERATOR: u32 = 0x0020;
const CO_COROUTINE: u32 = 0x0080;
const CO_ITERABLE_COROUTINE: u32 = 0x0100;
const CO_ASYNC_GENERATOR: u32 = 0x0200;
// CPython 3.14: `co_consts[0]` is the docstring / function-like scope
// defined directly in a class body.
const CO_HAS_DOCSTRING: u32 = 0x0400_0000;
const CO_METHOD: u32 = 0x0800_0000;

const TYPE_NULL: u8 = b'0';
const TYPE_NONE: u8 = b'N';
const TYPE_FALSE: u8 = b'F';
const TYPE_TRUE: u8 = b'T';
const TYPE_STOPITER: u8 = b'S';
const TYPE_ELLIPSIS: u8 = b'.';
const TYPE_INT: u8 = b'i';
#[allow(dead_code)]
const TYPE_INT64: u8 = b'I'; // legacy
const TYPE_FLOAT: u8 = b'f';
const TYPE_BINARY_FLOAT: u8 = b'g';
#[allow(dead_code)]
const TYPE_COMPLEX: u8 = b'x';
const TYPE_BINARY_COMPLEX: u8 = b'y';
const TYPE_LONG: u8 = b'l';
const TYPE_STRING: u8 = b's';
const TYPE_INTERNED: u8 = b't';
const TYPE_REF: u8 = b'r';
const TYPE_TUPLE: u8 = b'(';
const TYPE_LIST: u8 = b'[';
const TYPE_DICT: u8 = b'{';
const TYPE_CODE: u8 = b'c';
const TYPE_UNICODE: u8 = b'u';
#[allow(dead_code)]
const TYPE_UNKNOWN: u8 = b'?';
const TYPE_SET: u8 = b'<';
const TYPE_FROZENSET: u8 = b'>';
const TYPE_ASCII: u8 = b'a';
const TYPE_ASCII_INTERNED: u8 = b'A';
const TYPE_SMALL_TUPLE: u8 = b')';
const TYPE_SHORT_ASCII: u8 = b'z';
const TYPE_SHORT_ASCII_INTERNED: u8 = b'Z';
/// CPython 3.14 (marshal version 5): a `slice` constant, three nested
/// values `start`, `stop`, `step`. Needed because 3.14's compiler folds
/// `a[1:2]` into a slice constant in `co_consts`.
const TYPE_SLICE: u8 = b':';

const FLAG_REF: u8 = 0x80;

/// The version WeavePy writes by default (CPython 3.14's `Py_MARSHAL_VERSION`).
const MARSHAL_VERSION: i64 = 5;

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("marshal"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Read and write WeavePy values in binary format."),
        );
        d.insert(
            DictKey(Object::from_static("version")),
            Object::Int(MARSHAL_VERSION),
        );
        register(&mut d, "dumps", dumps_kw);
        register(&mut d, "loads", loads_kw);
        register(&mut d, "dump", dump_kw);
        register(&mut d, "load", load_kw);
    }
    Rc::new(PyModule {
        name: "marshal".to_owned(),
        filename: None,
        dict,
    })
}

fn register(
    d: &mut DictData,
    name: &'static str,
    body: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) {
    let bf = BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, move |args| body(args, &[])),
        call_kw: Some(crate::plain_args::call_kw(name, body)),
    };
    d.insert(
        DictKey(Object::from_static(name)),
        Object::Builtin(Rc::new(bf)),
    );
}

// ---------- public API ----------

/// The `allow_code=` keyword shared by all four entry points; any other
/// keyword raises `TypeError` like CPython's argument clinic.
fn allow_code_kw(kwargs: &[(String, Object)], who: &str) -> Result<bool, RuntimeError> {
    let mut allow = true;
    for (k, v) in kwargs {
        if k == "allow_code" {
            allow = v.is_truthy();
        } else {
            return Err(type_error(format!(
                "{who}() got an unexpected keyword argument '{k}'"
            )));
        }
    }
    Ok(allow)
}

/// The optional positional `version` argument of `dump`/`dumps`.
fn version_arg(arg: Option<&Object>) -> Result<i64, RuntimeError> {
    match arg {
        None | Some(Object::None) => Ok(MARSHAL_VERSION),
        Some(Object::Int(v)) => Ok(*v),
        Some(Object::Bool(b)) => Ok(i64::from(*b)),
        Some(other) => Err(type_error(format!(
            "marshal version must be int, not {}",
            other.type_name_owned()
        ))),
    }
}

fn dumps_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let value = args
        .first()
        .ok_or_else(|| type_error("dumps requires a value"))?;
    let version = version_arg(args.get(1))?;
    crate::stdlib::sys::audit_event("marshal.dumps", &[value.clone(), Object::Int(version)])?;
    let allow_code = allow_code_kw(kwargs, "dumps")?;
    let mut writer = MarshalWriter::new(version, allow_code);
    writer.write_value(value)?;
    Ok(Object::new_bytes(writer.into_bytes()))
}

fn loads_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let bytes = args
        .first()
        .and_then(|o| o.as_bytes_view())
        .ok_or_else(|| type_error("loads requires bytes-like"))?;
    crate::stdlib::sys::audit_event(
        "marshal.loads",
        std::slice::from_ref(args.first().expect("checked above")),
    )?;
    let allow_code = allow_code_kw(kwargs, "loads")?;
    // (A module from a `.pyc` WeavePy wrote: see `pycache`.)
    if allow_code && bytes.first().is_some_and(|b| b & !FLAG_REF == TYPE_CODE) {
        if let Some(code) = crate::pycache::from_native_tail(&bytes, None) {
            return Ok(Object::Code(Rc::new(code)));
        }
    }
    let mut reader = MarshalReader::from_bytes(&bytes, allow_code);
    reader.read_value()
}

fn dump_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    if args.len() < 2 {
        return Err(type_error("dump() requires (value, file)"));
    }
    let version = version_arg(args.get(2))?;
    crate::stdlib::sys::audit_event("marshal.dumps", &[args[0].clone(), Object::Int(version)])?;
    let allow_code = allow_code_kw(kwargs, "dump")?;
    let mut writer = MarshalWriter::new(version, allow_code);
    writer.write_value(&args[0])?;
    let data = writer.into_bytes();
    match &args[1] {
        Object::File(f) => {
            f.write_bytes(&data)?;
            Ok(Object::None)
        }
        // Any file-like object: route through its `write` method (the
        // usual case is an `io.BytesIO`, test_no_allow_code).
        other => {
            let ptr = crate::vm_singletons::current_interpreter_ptr()
                .ok_or_else(|| type_error("dump() expected a file-like object"))?;
            let vm = unsafe { &mut *ptr };
            let write = vm
                .load_attr_public(other, "write")
                .map_err(|_| type_error("marshal.dump() 2nd arg must have a write() method"))?;
            vm.call_object(write, &[Object::new_bytes(data)], &[])?;
            Ok(Object::None)
        }
    }
}

fn load_kw(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let f = args
        .first()
        .ok_or_else(|| type_error("load() requires a file"))?;
    crate::stdlib::sys::audit_event("marshal.load", &[])?;
    let allow_code = allow_code_kw(kwargs, "load")?;
    if let Object::File(file) = f {
        // (A read of the descriptor for each of the value's items was most
        // of what loading a module's code from a file took.)
        let is_code = |b: &[u8]| b.first().is_some_and(|b| b & !FLAG_REF == TYPE_CODE);
        let loaded = file.parse_ahead(is_code, |bytes, ended| {
            let mut reader = MarshalReader::from_bytes(bytes, allow_code);
            let value = reader.read_value();
            if reader.ran_out {
                // (A value cut short has taken the stream to its end.)
                return ended.then_some((bytes.len(), value));
            }
            let used = match &reader.src {
                MarshalSrc::Bytes { pos, .. } => *pos,
                _ => 0,
            };
            Some((used, value))
        });
        if let Some(value) = loaded {
            return value?;
        }
    }
    let mut reader = MarshalReader::from_file(f.clone(), allow_code)?;
    reader.read_value()
}

/// Args-only entry kept for internal callers (`pycache`, frozen-code
/// cache). Writes the default version-5 form.
pub fn b_dumps(args: &[Object]) -> Result<Object, RuntimeError> {
    dumps_kw(args, &[])
}

/// Args-only entry kept for internal callers.
pub fn b_loads(args: &[Object]) -> Result<Object, RuntimeError> {
    loads_kw(args, &[])
}

// ---------- writer ----------

/// CPython `Python/marshal.c` `MAX_MARSHAL_STACK_DEPTH` (non-Windows):
/// both directions recurse natively per nesting level, so an unbounded
/// depth overflows the Rust stack and aborts. The guard converts a
/// deeply nested value into the `ValueError` CPython raises
/// (test_marshal `test_recursion_limit` / `test_loads_recursion`).
const MAX_MARSHAL_STACK_DEPTH: usize = 2000;

/// The writer's maps from an object's identity: its allocation's address
/// or a scalar's fixed id, neither of them a caller's to choose, so the
/// address hasher does (the default one's SipHash was most of what
/// `dumps` of a list of small ints took).
type IdMap = std::collections::HashMap<
    u64,
    u32,
    std::hash::BuildHasherDefault<crate::fasthash::ObjectIdHasher>,
>;
type IdSet =
    std::collections::HashSet<u64, std::hash::BuildHasherDefault<crate::fasthash::ObjectIdHasher>>;

struct MarshalWriter {
    buf: Vec<u8>,
    depth: usize,
    version: i64,
    allow_code: bool,
    /// version ≥ 3: identity (`id()`) of every object already written,
    /// mapped to its index in the reader's reference vector. A repeat
    /// occurrence is written as `TYPE_REF idx` — this is what makes
    /// recursive containers marshallable and preserves aliasing
    /// (test_marshal.InstancingTestCase).
    refs: IdMap,
    /// Identities of the code and slice objects whose bodies are still
    /// being written. CPython 3.14 (`w_ref`/`w_complete`) tags these two
    /// kinds as incomplete until their children are out: the reader
    /// builds them only after their parts, so a back-reference from
    /// inside would land on an unfilled slot — `dumps` raises "cannot
    /// marshal recursion slice objects" instead.
    in_progress: IdSet,
    /// Strong clones of every ref-registered object. Identity is the
    /// allocation address, so a registered temporary (e.g. the tuples
    /// `write_code` synthesizes) must stay alive for the whole dump or
    /// a later allocation could reuse its address and produce a bogus
    /// `TYPE_REF`.
    keepalive: Vec<Object>,
    /// The machine ints and floats written of late and the slots they have:
    /// a place each, by a hash of the value, that the next one there takes.
    /// (A value whose place was taken is written out again, which reads
    /// back the same.)
    scalars: Vec<(u64, u32)>,
    /// Set while a code object is the root of the dump: the CPython
    /// reference-flag model (see [`CodePlan`]) replaces identity-based
    /// sharing so the bytes match `marshal.dumps(compile(...))`.
    plan: Option<CodePlan>,
    /// Number of reference slots handed out so far (the reader's
    /// `refs` vector length) — the index the next `FLAG_REF` gets.
    next_ref: u32,
    /// Strings written while this is set are ones CPython interns in
    /// place (`co_names`, `co_localsplusnames`, `co_filename`,
    /// `co_name`, `co_qualname`).
    force_interned: bool,
    /// Whether a one-byte `bytes` is CPython's cached singleton (true
    /// for constants, false for the freshly built tables).
    bytes_singletons: bool,
    /// The next value written has a CPython reference count above one
    /// for reasons outside the constant-merge model (a set element held
    /// by marshal's own sort pair).
    force_flag_next: bool,
    /// The next value written is a fresh, unmerged object (an
    /// `__annotate__` code object's rebuilt `co_localsplusnames`).
    force_unshared_next: bool,
}

/// Whether `value` is of a kind that `marshal` writes often, and has one
/// owner.
#[inline]
fn held_once(value: &Object) -> bool {
    use crate::shared_value::{SharedStr, ThinArc};
    1 == match value {
        Object::Str(s) => SharedStr::strong_count(s),
        Object::Tuple(t) => ThinArc::strong_count(t),
        Object::Bytes(b) => ThinArc::strong_count(b),
        Object::List(l) => Rc::strong_count(l),
        Object::Dict(d) => Rc::strong_count(d),
        Object::Long(n) => Rc::strong_count(n),
        _ => return false,
    }
}

impl MarshalWriter {
    fn new(version: i64, allow_code: bool) -> Self {
        Self {
            buf: Vec::new(),
            depth: 0,
            version,
            allow_code,
            refs: IdMap::default(),
            in_progress: IdSet::default(),
            keepalive: Vec::new(),
            scalars: Vec::new(),
            plan: None,
            next_ref: 0,
            force_interned: false,
            bytes_singletons: true,
            force_flag_next: false,
            force_unshared_next: false,
        }
    }

    /// Whether a string in a constant role is interned on the CPython
    /// side (see [`StringRules::const_is_interned`]).
    fn interned_constant(&self, bytes: &[u8]) -> bool {
        match &self.plan {
            Some(p) => p.strings.const_is_interned(bytes),
            None => cpython_interns_constant(bytes),
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    fn write_byte(&mut self, b: u8) {
        self.buf.push(b);
    }

    fn write_int(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_value(&mut self, value: &Object) -> Result<(), RuntimeError> {
        if self.depth == 0 && self.version >= 3 && self.plan.is_none() {
            if let Object::Code(co) = value {
                self.plan = Some(CodePlan::for_code(co));
            }
        }
        // CPython `w_object`: depth-guard every value, containers included.
        self.depth += 1;
        if self.depth > MAX_MARSHAL_STACK_DEPTH {
            self.depth -= 1;
            return Err(value_error("object too deeply nested to marshal"));
        }
        let r = self.write_dispatch(value);
        self.depth -= 1;
        r
    }

    /// Make room for the identities of a container's `n` items, which
    /// are about to be written: growing the map a doubling at a time
    /// re-placed every identity in it at each.
    fn expect_refs(&mut self, items: &[Object]) {
        if self.version >= 3 && self.plan.is_none() {
            let heap = |x: &&Object| {
                !matches!(
                    x,
                    Object::Int(_) | Object::Float(_) | Object::Bool(_) | Object::None
                ) && !held_once(x)
            };
            // (Judged by the first few, not to read all of them twice.)
            let few = items.len().min(32);
            let n = items[..few].iter().filter(heap).count() * items.len() / few.max(1);
            let n = n.min(1 << 16);
            self.refs.reserve(n);
            self.keepalive.reserve(n);
        }
    }

    fn write_dispatch(&mut self, value: &Object) -> Result<(), RuntimeError> {
        // Singletons sit outside the ref machinery (CPython `w_object`).
        // A one-shot flag/unshared request still belongs to *this*
        // value (a `True` set element consumes its forced flag) and
        // must not leak onto the value written next.
        let singleton: Option<u8> = match value {
            Object::None => Some(TYPE_NONE),
            Object::Bool(b) => Some(if *b { TYPE_TRUE } else { TYPE_FALSE }),
            // The `StopIteration` *type* has its own wire code (CPython
            // uses it for the StopIteration ⇄ generator protocol;
            // test_marshal.ExceptionTestCase).
            Object::Type(t)
                if Rc::ptr_eq(t, &crate::builtin_types::builtin_types().stop_iteration) =>
            {
                Some(TYPE_STOPITER)
            }
            // `Ellipsis` (the value of `...`) is a singleton instance of
            // the registry `ellipsis` type.
            Object::Instance(inst)
                if Rc::ptr_eq(
                    &inst.cls(),
                    &crate::builtin_types::builtin_types().ellipsis_,
                ) =>
            {
                Some(TYPE_ELLIPSIS)
            }
            _ => None,
        };
        if let Some(code) = singleton {
            self.force_flag_next = false;
            self.force_unshared_next = false;
            self.write_byte(code);
            return Ok(());
        }
        if self.plan.is_some() {
            return self.write_planned(value);
        }
        if self.version >= 3 {
            if let Object::Int(_) | Object::Float(_) = value {
                return self.write_scalar(value);
            }
            // A value that its container alone holds is met once: no slot
            // for it (as CPython, whose `w_ref` leaves out an object with
            // one reference).
            if held_once(value) {
                return self.write_body(value, 0);
            }
        }
        let mut flag = 0u8;
        let deferred = matches!(value, Object::Code(_) | Object::Slice(_));
        let mut id = 0u64;
        if self.version >= 3 {
            id = crate::weakref_registry::id_of(value);
            if let Some(&idx) = self.refs.get(&id) {
                if self.in_progress.contains(&id) {
                    return Err(value_error(format!(
                        "cannot marshal recursion {} objects",
                        value.type_name_owned()
                    )));
                }
                self.write_byte(TYPE_REF);
                self.write_int(idx as i32);
                return Ok(());
            }
            // Register *before* the children are written so a recursive
            // container resolves to itself (CPython `w_ref`).
            let idx = self.next_ref;
            self.next_ref += 1;
            self.refs.insert(id, idx);
            if deferred {
                self.in_progress.insert(id);
            }
            self.keepalive.push(value.clone());
            flag = FLAG_REF;
        }
        let r = self.write_body(value, flag);
        if deferred && self.version >= 3 {
            // `w_complete`
            self.in_progress.remove(&id);
        }
        r
    }

    /// An int of a machine word or a float, with a slot: a reference to it
    /// if it was written a short time ago.
    fn write_scalar(&mut self, value: &Object) -> Result<(), RuntimeError> {
        const PLACES: usize = 256;
        const NONE: u32 = u32::MAX;
        let id = crate::weakref_registry::id_of(value);
        if self.scalars.is_empty() {
            self.scalars.resize(PLACES, (0, NONE));
        }
        let place = (id.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize;
        let (have, slot) = self.scalars[place];
        if have == id && slot != NONE {
            self.write_byte(TYPE_REF);
            self.write_int(slot as i32);
            return Ok(());
        }
        self.scalars[place] = (id, self.next_ref);
        self.next_ref += 1;
        self.write_body(value, FLAG_REF)
    }

    /// `w_ref` under the CPython reference-count model of a freshly
    /// compiled code object (see [`CodePlan`]): a value gets `FLAG_REF`
    /// when CPython's copy would have a reference count other than one
    /// — interned strings, cached singletons (small ints, `()`, `b''`,
    /// one-byte `bytes`), and constants the compiler merged into one
    /// object because they occur more than once. A flagged value that
    /// was already written comes out as `TYPE_REF`.
    fn write_planned(&mut self, value: &Object) -> Result<(), RuntimeError> {
        let forced = std::mem::take(&mut self.force_flag_next);
        let unshared = std::mem::take(&mut self.force_unshared_next);
        let key = Key::of_ctx(
            value,
            self.force_interned,
            self.plan.as_ref().map(|p| &*p.strings),
        );
        let shared = !unshared
            && key
                .as_ref()
                .is_some_and(|k| self.plan.as_ref().is_some_and(|p| p.shared.contains(k)));
        let flagged = forced
            || match value {
                Object::Str(s) => {
                    self.force_interned || shared || self.interned_constant(s.as_bytes())
                }
                Object::WStr(_) => shared,
                Object::Int(i) => shared || (-5..=256).contains(i),
                Object::Bytes(b) => {
                    b.is_empty() || (b.len() == 1 && self.bytes_singletons) || shared
                }
                Object::Tuple(t) => t.is_empty() || shared,
                Object::FrozenSet(fs) => {
                    shared && !self.plan.as_ref().is_some_and(|p| p.frozenset_rebuilt(fs))
                }
                Object::Long(_) | Object::Float(_) | Object::Complex(_) | Object::Slice(_) => {
                    shared
                }
                // Nested code objects are held only by their `co_consts`
                // tuple (and the root by the caller's local).
                Object::Code(_) => false,
                // Anything else (a `code.replace(co_consts=([],))` oddity):
                // written unshared.
                _ => false,
            };
        let mut flag = 0u8;
        if flagged {
            if let Some(k) = key {
                if let Some(&idx) = self.plan.as_ref().and_then(|p| p.refs.get(&k)) {
                    self.write_byte(TYPE_REF);
                    self.write_int(idx as i32);
                    return Ok(());
                }
                let idx = self.next_ref;
                self.next_ref += 1;
                if let Some(p) = self.plan.as_mut() {
                    p.refs.insert(k, idx);
                }
                flag = FLAG_REF;
            }
        }
        self.write_body(value, flag)
    }

    /// Set elements. CPython (bpo-37596) serialises them in the order of
    /// `sorted(v, key=marshal.dumps)` — each element's standalone dump,
    /// taken while marshal holds an extra reference to it, so every
    /// element is flagged both in its sort key and in the real stream.
    /// Without a code plan the runtime's own iteration order is kept.
    fn write_set_items(&mut self, items: Vec<Object>) -> Result<(), RuntimeError> {
        if self.plan.is_none() {
            for item in &items {
                self.write_value(item)?;
            }
            return Ok(());
        }
        let mut pairs: Vec<(Vec<u8>, Object)> = Vec::with_capacity(items.len());
        for item in items {
            let mut sub = MarshalWriter::new(self.version, self.allow_code);
            sub.plan = self.plan.as_ref().map(|p| CodePlan {
                shared: Rc::clone(&p.shared),
                refs: FxHashMap::default(),
                strings: Rc::clone(&p.strings),
                consts: Rc::clone(&p.consts),
            });
            sub.force_flag_next = true;
            sub.write_value(&item)?;
            pairs.push((sub.into_bytes(), item));
        }
        pairs.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, item) in pairs {
            self.force_flag_next = true;
            self.write_value(&item)?;
        }
        Ok(())
    }

    /// Write a string CPython interns in place (`co_names`, `co_filename`,
    /// `co_name`, `co_qualname`, `co_localsplusnames`).
    fn write_interned_str(&mut self, value: &Object) -> Result<(), RuntimeError> {
        let prev = std::mem::replace(&mut self.force_interned, true);
        let r = self.write_value(value);
        self.force_interned = prev;
        r
    }

    /// Write one of a code object's freshly built byte tables (never a
    /// cached one-byte singleton).
    fn write_table_bytes(&mut self, value: &Object) -> Result<(), RuntimeError> {
        let prev = std::mem::replace(&mut self.bytes_singletons, false);
        let r = self.write_value(value);
        self.bytes_singletons = prev;
        r
    }

    /// `co_localspluskinds` is built outside the constant cache
    /// (`PyBytes_FromStringAndSize(NULL, n)`): a fresh object unless it
    /// is the empty-bytes singleton.
    fn write_kinds_bytes(&mut self, kinds: &[u8]) -> Result<(), RuntimeError> {
        if self.plan.is_none() || kinds.is_empty() {
            return self.write_table_bytes(&Object::new_bytes(kinds));
        }
        self.write_byte(TYPE_STRING);
        self.write_int(kinds.len() as i32);
        self.buf.extend_from_slice(kinds);
        Ok(())
    }

    /// `co_code` is a fresh `bytes` CPython caches on the code object
    /// (`_PyCode_GetCode`): always flagged, never a reference to (or
    /// from) anything else.
    fn write_co_code(&mut self, co_code: &[u8]) {
        if self.version >= 3 {
            self.next_ref += 1;
            self.write_byte(TYPE_STRING | FLAG_REF);
        } else {
            self.write_byte(TYPE_STRING);
        }
        self.write_int(co_code.len() as i32);
        self.buf.extend_from_slice(co_code);
    }

    fn write_body(&mut self, value: &Object, flag: u8) -> Result<(), RuntimeError> {
        match value {
            Object::Int(i) => {
                if let Ok(small) = i32::try_from(*i) {
                    self.write_byte(TYPE_INT | flag);
                    self.write_int(small);
                } else {
                    self.write_long_object(&BigInt::from(*i), flag)?;
                }
            }
            Object::Long(b) => self.write_long_object(b, flag)?,
            Object::Float(f) => {
                self.write_byte(TYPE_BINARY_FLOAT | flag);
                // Canonical NaN bits on the wire — never WeavePy's identity
                // tag (see `untag_nan`).
                self.buf
                    .extend_from_slice(&crate::object::untag_nan(*f).to_le_bytes());
            }
            Object::Complex(c) => {
                self.write_byte(TYPE_BINARY_COMPLEX | flag);
                self.buf
                    .extend_from_slice(&crate::object::untag_nan(c.real).to_le_bytes());
                self.buf
                    .extend_from_slice(&crate::object::untag_nan(c.imag).to_le_bytes());
            }
            Object::Str(s) => {
                // `sys.intern`ed strings keep their pooled identity across
                // the round-trip via the `*_INTERNED` codes — version ≥ 3
                // only, like CPython (testNoIntern dumps with version 2
                // and expects a fresh instance back).
                let bytes = s.as_bytes();
                let interned = self.version >= 3
                    && if self.plan.is_some() {
                        self.force_interned || self.interned_constant(bytes)
                    } else {
                        crate::stdlib::sys::str_is_interned(value)
                    };
                if bytes.is_ascii() && bytes.len() <= 255 {
                    self.write_byte(
                        if interned {
                            TYPE_SHORT_ASCII_INTERNED
                        } else {
                            TYPE_SHORT_ASCII
                        } | flag,
                    );
                    self.buf.push(bytes.len() as u8);
                    self.buf.extend_from_slice(bytes);
                } else if bytes.is_ascii() {
                    self.write_byte(
                        if interned {
                            TYPE_ASCII_INTERNED
                        } else {
                            TYPE_ASCII
                        } | flag,
                    );
                    self.write_int(bytes.len() as i32);
                    self.buf.extend_from_slice(bytes);
                } else {
                    self.write_byte(
                        if interned {
                            TYPE_INTERNED
                        } else {
                            TYPE_UNICODE
                        } | flag,
                    );
                    self.write_int(bytes.len() as i32);
                    self.buf.extend_from_slice(bytes);
                }
            }
            Object::WStr(cps) => {
                // A str carrying lone surrogates. CPython marshals unicode
                // through a surrogatepass UTF-8 encode, so the WTF-8 bytes
                // round-trip via `TYPE_UNICODE` (RFC 0033 parity).
                let bytes =
                    crate::stdlib::codecs_mod::encode_codepoints(cps, "utf-8", "surrogatepass")?;
                self.write_byte(TYPE_UNICODE | flag);
                self.write_int(bytes.len() as i32);
                self.buf.extend_from_slice(&bytes);
            }
            Object::Bytes(data) => {
                self.write_byte(TYPE_STRING | flag);
                self.write_int(data.len() as i32);
                self.buf.extend_from_slice(data);
            }
            Object::ByteArray(data) => {
                let bytes = data.borrow();
                self.write_byte(TYPE_STRING | flag);
                self.write_int(bytes.len() as i32);
                self.buf.extend_from_slice(&bytes);
            }
            // Buffer-protocol values (memoryview, array.array, …) dump as
            // plain bytes, exactly like CPython's `w_object` buffer branch
            // (test_marshal.BufferTestCase).
            Object::MemoryView(mv) => {
                let bytes = mv.to_bytes();
                self.write_byte(TYPE_STRING | flag);
                self.write_int(bytes.len() as i32);
                self.buf.extend_from_slice(&bytes);
            }
            Object::Tuple(items) => {
                if items.len() < 256 {
                    self.write_byte(TYPE_SMALL_TUPLE | flag);
                    self.buf.push(items.len() as u8);
                } else {
                    self.write_byte(TYPE_TUPLE | flag);
                    self.write_int(items.len() as i32);
                }
                self.expect_refs(items);
                for item in items.iter() {
                    self.write_value(item)?;
                }
            }
            Object::List(items) => {
                let items = items.borrow();
                self.write_byte(TYPE_LIST | flag);
                self.write_int(items.len() as i32);
                self.expect_refs(&items);
                for item in items.iter() {
                    self.write_value(item)?;
                }
            }
            Object::Dict(d) => {
                self.write_byte(TYPE_DICT | flag);
                let d = d.borrow();
                for (k, v) in d.iter() {
                    self.write_value(&k.0)?;
                    self.write_value(v)?;
                }
                self.write_byte(TYPE_NULL);
            }
            Object::Set(s) => {
                let items: Vec<Object> = s.borrow().iter().map(|k| k.0.clone()).collect();
                self.write_byte(TYPE_SET | flag);
                self.write_int(items.len() as i32);
                self.write_set_items(items)?;
            }
            Object::FrozenSet(s) => {
                let items: Vec<Object> = s.iter().map(|k| k.0.clone()).collect();
                self.write_byte(TYPE_FROZENSET | flag);
                self.write_int(items.len() as i32);
                self.write_set_items(items)?;
            }
            Object::Code(co) => {
                if !self.allow_code {
                    return Err(value_error("unmarshallable object"));
                }
                self.write_code(co, flag)?;
            }
            // Slices are only representable from version 5 (CPython 3.14);
            // older versions reject them like any other unknown object.
            Object::Slice(s) if self.version >= 5 => {
                self.write_byte(TYPE_SLICE | flag);
                // `const_cache_insert` only recurses into tuples and
                // frozensets: a folded slice's bounds are never merged
                // with other constants (only the immortal small-int
                // singletons are shared with them).
                for bound in [&s.start, &s.stop, &s.step] {
                    self.force_unshared_next = self.plan.is_some();
                    let r = self.write_value(bound);
                    self.force_unshared_next = false;
                    r?;
                }
            }
            other => {
                // Last resort: an instance exporting the buffer protocol
                // (PEP 688 `__buffer__`, e.g. `array.array`) dumps as bytes.
                if let Some(bytes) = instance_buffer_bytes(other) {
                    self.write_byte(TYPE_STRING | flag);
                    self.write_int(bytes.len() as i32);
                    self.buf.extend_from_slice(&bytes);
                    return Ok(());
                }
                // CPython's exact wording (test_unmarshallable matches it).
                let _ = other;
                return Err(value_error("unmarshallable object"));
            }
        }
        Ok(())
    }

    fn write_short(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// `TYPE_LONG` — CPython's exact bigint wire form: a signed count of
    /// 15-bit digits (`PyLong_MARSHAL_SHIFT`) followed by each digit as a
    /// little-endian `short`, least-significant first. Byte-compatible
    /// with CPython 3.13's `marshal` (RFC 0033).
    fn write_long_object(&mut self, b: &BigInt, flag: u8) -> Result<(), RuntimeError> {
        self.write_byte(TYPE_LONG | flag);
        let (signed_count, digits15) = bigint_to_15bit(b);
        self.write_int(signed_count);
        for d in digits15 {
            self.write_short(d);
        }
        Ok(())
    }

    /// `TYPE_CODE` — serialise a code object in CPython 3.13's exact field
    /// order (`Python/marshal.c`). The bytecode itself is WeavePy's, but
    /// re-expressed through the CPython codec so the container, the
    /// location/exception tables, and `co_localsplus*` all match what
    /// CPython would write (RFC 0033).
    fn write_code(&mut self, co: &CodeObject, flag: u8) -> Result<(), RuntimeError> {
        // A pool slot holding a value with no constant representation
        // (`code.replace(co_consts=(frozenset({int}),))`) marks the code
        // object unmarshallable, like CPython's `w_object` failing on
        // the underlying value (gh-106287).
        fn has_unmarshallable(consts: &[weavepy_compiler::Constant]) -> bool {
            use weavepy_compiler::Constant;
            consts.iter().any(|c| match c {
                Constant::Unmarshallable => true,
                Constant::Tuple(xs) | Constant::FrozenSet(xs) => has_unmarshallable(xs),
                Constant::Code(inner) => has_unmarshallable(&inner.constants),
                _ => false,
            })
        }
        if has_unmarshallable(&co.constants) {
            return Err(value_error("unmarshallable object"));
        }
        let cp = co.to_cpython();
        self.write_code_fields(co, &cp, flag)
    }

    fn write_code_fields(
        &mut self,
        co: &CodeObject,
        cp: &cpython_code::CpythonCode,
        flag: u8,
    ) -> Result<(), RuntimeError> {
        self.write_byte(TYPE_CODE | flag);
        self.write_int(co.arg_count as i32);
        self.write_int(co.posonly_count as i32);
        self.write_int(co.kwonly_count as i32);
        self.write_int(cp.stacksize as i32);
        self.write_int(code_flags(co) as i32);
        if self.plan.is_some() {
            self.write_co_code(&cp.co_code);
        } else {
            self.write_value(&Object::new_bytes(cp.co_code.clone()))?;
        }
        let made = self
            .plan
            .as_ref()
            .and_then(|p| p.consts.get(&(std::ptr::from_ref(co) as usize)).cloned());
        self.write_value(&made.unwrap_or_else(|| consts_tuple(co)))?;
        self.write_interned_str(&strs_to_tuple(&co.names))?;
        // `codegen_leave_annotations_scope` rebuilds an `__annotate__`
        // code object's `co_localsplusnames` (`.format` -> `format`) as a
        // fresh tuple outside the constant cache.
        self.force_unshared_next = CodePlan::is_annotate(co);
        self.write_interned_str(&strs_to_tuple(&cp.localsplusnames))?;
        self.write_kinds_bytes(&cp.localspluskinds)?;
        self.write_interned_str(&Object::from_str(&*co.filename))?;
        self.write_interned_str(&Object::from_str(co.name.clone()))?;
        // PEP 3155 qualified name, computed at compile time from lexical
        // nesting (`outer.<locals>.inner`, `C.method`). Round-trips so an
        // unmarshalled function/class keeps a faithful `__qualname__`.
        self.write_interned_str(&Object::from_str(co.qualname.clone()))?;
        self.write_int(cp.firstlineno as i32);
        self.write_table_bytes(&Object::new_bytes(cp.co_linetable.clone()))?;
        self.write_table_bytes(&Object::new_bytes(cp.co_exceptiontable.clone()))?;
        Ok(())
    }
}

/// CPython's `intern_string_constants` rule: a string constant is
/// interned in place when it is ASCII and every character is a name
/// character (`Py_ISALNUM` or `_`). Separately, every one-character
/// latin-1 string is a statically interned singleton.
fn cpython_interns_constant(bytes: &[u8]) -> bool {
    if let Ok(s) = std::str::from_utf8(bytes) {
        let mut chars = s.chars();
        match (chars.next(), chars.next()) {
            (None, _) => return true,
            (Some(c), None) if (c as u32) < 256 => return true,
            _ => {}
        }
    }
    bytes.is_ascii()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// `_PyCode_ConstantKey`: the identity under which the compiler merges
/// equal constants into one object (`1` and `1.0` and `True` stay
/// distinct, `0.0` and `-0.0` stay distinct, frozensets compare as
/// sets). Code objects are unique.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum ConstKey {
    None,
    Bool(bool),
    Ellipsis,
    /// A string CPython does not intern: distinct from any equal
    /// interned string (a `co_names` entry, or a name-character
    /// constant), which is one shared object per value.
    Str(Vec<u8>),
    Interned(Vec<u8>),
    Int(i64),
    Long(String),
    Float(u64),
    Complex(u64, u64),
    Bytes(Vec<u8>),
    Tuple(Vec<Key>),
    FrozenSet(Vec<Key>),
    Slice(Key, Key, Key),
    Code(usize),
}

/// A [`ConstKey`] with its hash, taken once: a container's key holds its
/// elements' keys, and each is looked up, counted and kept several times.
#[derive(Clone, Debug)]
struct Key(std::rc::Rc<(u64, ConstKey)>);

impl Key {
    fn new(key: ConstKey) -> Self {
        let hash = std::hash::BuildHasher::hash_one(&crate::fasthash::FxBuildHasher, &key);
        Self(std::rc::Rc::new((hash, key)))
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

impl Eq for Key {}

impl std::hash::Hash for Key {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u64(self.0 .0);
    }
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Key {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0 .1.cmp(&other.0 .1)
    }
}

impl Key {
    fn of(value: &Object) -> Option<Key> {
        Self::of_ctx(value, false, None)
    }

    /// `interned`: the value sits in an interned-in-place role
    /// (`co_names`, `co_localsplusnames`, `co_filename`, `co_name`,
    /// `co_qualname`), so its strings are interned whatever their
    /// characters. `rules`: the compilation's string facts, deciding
    /// which constant strings CPython ends up interning.
    fn of_ctx(value: &Object, interned: bool, rules: Option<&StringRules>) -> Option<Key> {
        Some(Key::new(match value {
            Object::None => ConstKey::None,
            Object::Bool(b) => ConstKey::Bool(*b),
            Object::Str(s) => {
                let bytes = s.as_bytes();
                if interned
                    || rules.map_or_else(
                        || cpython_interns_constant(bytes),
                        |r| r.const_is_interned(bytes),
                    )
                {
                    ConstKey::Interned(bytes.to_vec())
                } else {
                    ConstKey::Str(bytes.to_vec())
                }
            }
            Object::WStr(cps) => ConstKey::Str(
                crate::stdlib::codecs_mod::encode_codepoints(cps, "utf-8", "surrogatepass").ok()?,
            ),
            Object::Int(i) => ConstKey::Int(*i),
            Object::Long(b) => ConstKey::Long(b.to_string()),
            // A NaN never compares equal to another, so CPython's
            // const-merging never shares one: every NaN constant is its
            // own object (and its own marshal entry).
            Object::Float(f) if f.is_nan() => return None,
            Object::Complex(c) if c.real.is_nan() || c.imag.is_nan() => return None,
            Object::Float(f) => ConstKey::Float(f.to_bits()),
            Object::Complex(c) => ConstKey::Complex(c.real.to_bits(), c.imag.to_bits()),
            Object::Bytes(b) => ConstKey::Bytes(b.to_vec()),
            Object::Tuple(items) => ConstKey::Tuple(
                items
                    .iter()
                    .map(|x| Key::of_ctx(x, interned, rules))
                    .collect::<Option<_>>()?,
            ),
            Object::FrozenSet(s) => {
                let mut keys = s
                    .iter()
                    .map(|k| Key::of_ctx(&k.0, interned, rules))
                    .collect::<Option<Vec<_>>>()?;
                keys.sort();
                ConstKey::FrozenSet(keys)
            }
            Object::Slice(s) => {
                ConstKey::Slice(Key::of(&s.start)?, Key::of(&s.stop)?, Key::of(&s.step)?)
            }
            Object::Code(c) => ConstKey::Code(Rc::as_ptr(c) as usize),
            Object::Instance(inst)
                if Rc::ptr_eq(
                    &inst.cls(),
                    &crate::builtin_types::builtin_types().ellipsis_,
                ) =>
            {
                ConstKey::Ellipsis
            }
            _ => return None,
        }))
    }

    /// The immediate constituents the compiler's `merge_consts_recursive`
    /// descends into (tuple and frozenset elements).
    fn children(&self) -> &[Key] {
        match &self.0 .1 {
            ConstKey::Tuple(xs) | ConstKey::FrozenSet(xs) => xs,
            _ => &[],
        }
    }
}

/// The sharing structure CPython's compiler gives a code object tree:
/// every constant, `co_consts`/`co_names`/`co_localsplusnames` tuple, and
/// line/exception table is merged through one per-compilation cache
/// (`_PyCompile_ConstCacheMergeOne`), so an equal value occurring in
/// two places is one object — with a reference count above one, which
/// is what `w_ref` keys `FLAG_REF` on. `shared` holds the keys that
/// occur more than once; `refs` the slot each flagged value was written
/// at.
struct CodePlan {
    shared: Rc<FxHashSet<Key>>,
    refs: FxHashMap<Key, u32>,
    strings: Rc<StringRules>,
    /// Each code object's `co_consts` as values, by its address (the tree
    /// is held by the dump's root): made once for the three walks.
    consts: Rc<FxHashMap<usize, Object>>,
}

/// A code object's `co_consts` tuple.
fn consts_tuple(co: &CodeObject) -> Object {
    Object::new_tuple(
        co.constants
            .iter()
            .cloned()
            .map(crate::constant_to_object_public)
            .collect(),
    )
}

/// Which strings of a compilation CPython ends up interning, and which
/// have an interned twin — the facts `FLAG_REF` placement depends on.
///
/// A string constant's fate is set by the *first* object registered for
/// its value in the compiler's constant cache (registration follows
/// codegen order: a unit's constants in order, nested code compiled at
/// the point it appears, then the unit's `co_names` and
/// `co_localsplusnames` at assembly). Later occurrences are merged into
/// that object. If it is an interned object — a name, a class-body
/// `__qualname__` (interned in place by `init_code` when no twin exists),
/// a class name pushed for `__build_class__` — every occurrence is
/// interned; if it is a plain literal, the constants stay plain and only
/// the name slots are swapped for the interned twin afterwards.
struct StringRules {
    /// Every identifier of the tree (parser-interned before any code
    /// object existed).
    identifiers: FxHashSet<String>,
    /// Non-name-character string values whose canonical object is
    /// interned.
    interned_consts: FxHashSet<String>,
}

impl StringRules {
    /// `intern_string_constants` interns name-character strings; latin-1
    /// characters are singletons; the rest follows the canonical object.
    fn const_is_interned(&self, bytes: &[u8]) -> bool {
        cpython_interns_constant(bytes)
            || std::str::from_utf8(bytes).is_ok_and(|s| self.interned_consts.contains(s))
    }

    /// Whether interning `s` (a name-character string of two or more
    /// characters) would *replace* it with an existing twin: an
    /// identifier of this tree or of the interpreter's startup set.
    fn has_interned_twin(&self, s: &str) -> bool {
        s.chars().nth(1).is_some()
            && cpython_interns_constant(s.as_bytes())
            && (self.identifiers.contains(s) || startup_interned(s))
    }
}

/// Identifiers CPython 3.14 interns while starting up (`_Py_ID` table,
/// `builtins`/`sys`/core type attribute names, the frozen modules).
static STARTUP_INTERNED: &str = include_str!("cpython314_startup_interned.txt");

fn startup_interned(name: &str) -> bool {
    static NAMES: std::sync::OnceLock<FxHashSet<&'static str>> = std::sync::OnceLock::new();
    NAMES
        .get_or_init(|| {
            STARTUP_INTERNED
                .lines()
                .filter(|l| !l.starts_with('#'))
                .collect()
        })
        .contains(name)
}

impl CodePlan {
    fn for_code(co: &Rc<CodeObject>) -> Self {
        let mut scan = Scan::default();
        scan.unit(co);
        let consts = std::mem::take(&mut scan.consts);
        let strings = StringRules {
            identifiers: scan.identifiers,
            interned_consts: scan
                .canonical
                .into_iter()
                .filter_map(|(v, interned)| interned.then_some(v))
                .collect(),
        };
        let mut counts: FxHashMap<Key, u32> = FxHashMap::default();
        Self::count_code(co, &strings, &consts, &mut counts);
        Self {
            shared: Rc::new(
                counts
                    .into_iter()
                    .filter_map(|(k, n)| (n > 1).then_some(k))
                    .collect(),
            ),
            refs: FxHashMap::default(),
            strings: Rc::new(strings),
            consts: Rc::new(consts),
        }
    }

    /// `intern_string_constants` rebuilds a frozenset constant as a fresh
    /// object whenever interning one of its string elements *replaces*
    /// it with an already-interned twin. Such a frozenset is never
    /// shared, even when the compiler merged equal ones.
    fn frozenset_rebuilt(&self, fs: &crate::object::FrozenSetObj) -> bool {
        fs.iter().any(|k| match &k.0 {
            Object::Str(s) => self.strings.has_interned_twin(s),
            _ => false,
        })
    }

    /// A compiler-generated `__annotate__` code object (PEP 649): its
    /// `co_localsplusnames` is rebuilt after assembly and never enters
    /// the constant cache. (A user's `def __annotate__(format)` is an
    /// ordinary function whose tuple is cached like any other.)
    fn is_annotate(co: &CodeObject) -> bool {
        co.annotate_scope
    }

    /// `merge_consts_recursive`: a container already in the cache is
    /// replaced wholesale, so its elements are only merged (counted) the
    /// first time the container is seen.
    fn count(key: Key, counts: &mut FxHashMap<Key, u32>) {
        let n = counts.entry(key.clone()).or_insert(0);
        *n += 1;
        if *n == 1 {
            for child in key.children() {
                Self::count(child.clone(), counts);
            }
        }
    }

    fn count_code(
        co: &Rc<CodeObject>,
        strings: &StringRules,
        made: &FxHashMap<usize, Object>,
        counts: &mut FxHashMap<Key, u32>,
    ) {
        let cp = co.to_cpython();
        let consts = made
            .get(&(Rc::as_ptr(co) as usize))
            .cloned()
            .unwrap_or_else(|| consts_tuple(co));
        if let Some(k) = Key::of_ctx(&consts, false, Some(strings)) {
            Self::count(k, counts);
        }
        if let Some(k) = Key::of_ctx(&strs_to_tuple(&co.names), true, None) {
            Self::count(k, counts);
        }
        if !Self::is_annotate(co) {
            if let Some(k) = Key::of_ctx(&strs_to_tuple(&cp.localsplusnames), true, None) {
                Self::count(k, counts);
            }
        }
        Self::count(Key::new(ConstKey::Bytes(cp.co_linetable.clone())), counts);
        Self::count(
            Key::new(ConstKey::Bytes(cp.co_exceptiontable.clone())),
            counts,
        );
        let Object::Tuple(consts) = &consts else {
            return;
        };
        for c in consts.iter() {
            if let Object::Code(inner) = c {
                Self::count_code(inner, strings, made, counts);
            }
        }
    }
}

/// The registration-order walk behind [`StringRules`].
#[derive(Default)]
struct Scan {
    identifiers: FxHashSet<String>,
    /// Value -> whether the first object registered for it is interned.
    /// Only non-name-character strings are tracked (the others are
    /// interned regardless).
    canonical: FxHashMap<String, bool>,
    /// `co_qualname` of every code object created so far (units finish,
    /// and `init_code` interns their qualname, in post-order).
    qualnames_done: FxHashSet<String>,
    /// See [`CodePlan::consts`].
    consts: FxHashMap<usize, Object>,
}

impl Scan {
    fn register(&mut self, value: &str, interned: bool) {
        if cpython_interns_constant(value.as_bytes()) {
            return;
        }
        self.canonical.entry(value.to_owned()).or_insert(interned);
    }

    fn unit(&mut self, co: &Rc<CodeObject>) {
        let cp = co.to_cpython();
        let made = consts_tuple(co);
        self.consts.insert(Rc::as_ptr(co) as usize, made.clone());
        let Object::Tuple(consts) = &made else {
            return;
        };
        // Class names pushed for `__build_class__` are the parser's
        // (interned) identifier objects.
        let class_names: Vec<&str> = consts
            .iter()
            .filter_map(|c| match c {
                Object::Code(b) if b.is_class_body => Some(b.name.as_str()),
                _ => None,
            })
            .collect();
        for c in consts.iter() {
            match c {
                Object::Str(s) => {
                    let text: &str = s;
                    // A class body's `__qualname__` constant is the very
                    // object `init_code` interns as `co_qualname`: interned
                    // in place when no twin exists, but left a plain object
                    // (the slot swapped for the twin) when an earlier code
                    // object of the same qualname already interned it.
                    let is_own_qualname = co.is_class_body && text == co.qualname;
                    let interned = (is_own_qualname
                        && !startup_interned(text)
                        && !self.qualnames_done.contains(text))
                        || class_names.contains(&text)
                        || co.const_identifiers().iter().any(|n| n == text);
                    self.register(text, interned);
                }
                Object::Code(inner) => self.unit(inner),
                other => self.literals(other, co.const_identifiers()),
            }
        }
        self.identifiers
            .extend(co.const_identifiers().iter().cloned());
        // Names never pass through the compiler's constant cache, so an
        // equal string *constant* keeps its own object: the canonical
        // constant is not decided here, only the identifier set.
        for name in co
            .names
            .iter()
            .map(|n| n.as_str())
            .chain(cp.localsplusnames.iter().map(String::as_str))
        {
            self.identifiers.insert(name.to_owned());
        }
        self.identifiers.insert(co.name.to_string());
        self.qualnames_done.insert(co.qualname.to_string());
    }

    /// Strings nested in tuple/frozenset constants: plain literals,
    /// except the parser-interned identifiers of a keyword-names tuple.
    fn literals(&mut self, value: &Object, identifiers: &[String]) {
        match value {
            Object::Str(s) => {
                let text: &str = s;
                self.register(text, identifiers.iter().any(|n| n == text));
            }
            Object::Tuple(items) => items.iter().for_each(|x| self.literals(x, identifiers)),
            Object::FrozenSet(fs) => fs.iter().for_each(|k| self.literals(&k.0, identifiers)),
            _ => {}
        }
    }
}

/// Buffer-protocol bytes of an arbitrary instance (PEP 688 `__buffer__`),
/// through the live interpreter. `None` when the value has no buffer or
/// no interpreter is active on this thread.
fn instance_buffer_bytes(value: &Object) -> Option<Vec<u8>> {
    if !matches!(value, Object::Instance(_)) {
        return None;
    }
    let ptr = crate::vm_singletons::current_interpreter_ptr()?;
    let vm = unsafe { &mut *ptr };
    let globals = vm.builtins_dict();
    match vm.memoryview_from_object_and_flags(value, 0x011C, &globals) {
        Ok(Some(mv)) => mv.as_bytes_view(),
        _ => None,
    }
}

/// CPython `co_flags` for a WeavePy code object (`CodeObject::co_flags`).
fn code_flags(co: &CodeObject) -> u32 {
    co.co_flags()
}

/// Pack a `BigInt` into CPython's marshal digit form: a signed count of
/// 15-bit little-endian digits (sign carried by the count; `0` for zero).
fn bigint_to_15bit(b: &BigInt) -> (i32, Vec<u16>) {
    let (sign, u32_digits) = b.to_u32_digits();
    let mut out: Vec<u16> = Vec::new();
    let mut acc: u64 = 0;
    let mut nbits: u32 = 0;
    for d in u32_digits {
        acc |= u64::from(d) << nbits;
        nbits += 32;
        while nbits >= 15 {
            out.push((acc & 0x7FFF) as u16);
            acc >>= 15;
            nbits -= 15;
        }
    }
    if acc != 0 {
        out.push((acc & 0x7FFF) as u16);
    }
    while matches!(out.last(), Some(0)) {
        out.pop();
    }
    let count = out.len() as i32;
    let signed = match sign {
        Sign::Minus => -count,
        _ => count,
    };
    (signed, out)
}

/// Build a `marshal` tuple of interned-string objects.
fn strs_to_tuple<S: AsRef<str>>(items: &[S]) -> Object {
    Object::new_tuple(items.iter().map(|s| Object::from_str(s.as_ref())).collect())
}

// ---------- reader ----------

/// Byte source for the reader: an in-memory buffer (`loads`, `.pyc`
/// bodies) or a file-like object read incrementally through the
/// interpreter (`load`), which leaves the stream position exactly past
/// the value (test_multiple_dumps_and_loads).
enum MarshalSrc<'a> {
    Bytes {
        bytes: &'a [u8],
        pos: usize,
    },
    NativeFile {
        file: Rc<PyFile>,
    },
    File {
        file: Object,
        readinto: Option<Object>,
    },
}

struct MarshalReader<'a> {
    src: MarshalSrc<'a>,
    depth: usize,
    allow_code: bool,
    /// Objects registered by `FLAG_REF` in stream order; `None` marks a
    /// reserved slot whose object is still being built (a `TYPE_REF`
    /// into one is bad data).
    refs: Vec<Option<Object>>,
    /// Whether an in-memory source ended before the value did.
    ran_out: bool,
}

impl<'a> MarshalReader<'a> {
    fn from_bytes(bytes: &'a [u8], allow_code: bool) -> Self {
        Self {
            src: MarshalSrc::Bytes { bytes, pos: 0 },
            depth: 0,
            allow_code,
            refs: Vec::new(),
            ran_out: false,
        }
    }

    fn from_file(f: Object, allow_code: bool) -> Result<Self, RuntimeError> {
        let src = match &f {
            Object::File(file) => MarshalSrc::NativeFile { file: file.clone() },
            other => {
                // Prefer `readinto` — CPython's `r_string` does, and
                // test_bad_reader instruments it to lie about the count.
                let readinto = crate::vm_singletons::current_interpreter_ptr().and_then(|ptr| {
                    let vm = unsafe { &mut *ptr };
                    vm.load_attr_public(other, "readinto").ok()
                });
                MarshalSrc::File {
                    file: f.clone(),
                    readinto,
                }
            }
        };
        Ok(Self {
            src,
            depth: 0,
            allow_code,
            refs: Vec::new(),
            ran_out: false,
        })
    }

    /// CPython `marshal.c:r_string` raises EOFError("marshal data too
    /// short") — not ValueError — whenever a fixed-width read runs off
    /// the end of the buffer (test_importlib SourceLoaderBadBytecode
    /// `_test_bad_marshal` counts on the EOFError).
    fn truncated_error() -> RuntimeError {
        RuntimeError::PyException(crate::error::PyException::from_builtin(
            "EOFError",
            "marshal data too short",
        ))
    }

    /// Read exactly `n` bytes from the source. A stream that hands back
    /// *more* than requested is corrupt (CPython raises ValueError,
    /// test_bad_reader); one that hands back fewer is truncated.
    ///
    /// (An in-memory source lends the bytes: most reads are of one byte or
    /// four, and a copy of each on the heap was most of what `loads` took.)
    #[inline]
    fn take(&mut self, n: usize) -> Result<Cow<'a, [u8]>, RuntimeError> {
        if let MarshalSrc::Bytes { bytes, pos } = &mut self.src {
            let bytes: &'a [u8] = bytes;
            let end = pos.checked_add(n);
            let Some(out) = end.and_then(|end| bytes.get(*pos..end)) else {
                self.ran_out = true;
                return Err(Self::truncated_error());
            };
            *pos += n;
            return Ok(Cow::Borrowed(out));
        }
        self.take_from_file(n).map(Cow::Owned)
    }

    fn take_from_file(&mut self, n: usize) -> Result<Vec<u8>, RuntimeError> {
        match &mut self.src {
            MarshalSrc::Bytes { .. } => Err(Self::truncated_error()),
            MarshalSrc::NativeFile { file } => {
                let data = file.read_bytes(Some(n))?;
                if data.len() < n {
                    return Err(Self::truncated_error());
                }
                Ok(data)
            }
            MarshalSrc::File { file, readinto } => {
                let ptr = crate::vm_singletons::current_interpreter_ptr()
                    .ok_or_else(|| type_error("marshal.load() requires an active interpreter"))?;
                let vm = unsafe { &mut *ptr };
                if let Some(ri) = readinto.clone() {
                    let ba = Rc::new(RefCell::new(vec![0u8; n]));
                    let got = vm.call_object(ri, &[Object::ByteArray(ba.clone())], &[])?;
                    let m = match got {
                        Object::Int(m) if m >= 0 => m as usize,
                        Object::None => 0,
                        _ => return Err(value_error("readinto() returned an invalid length")),
                    };
                    if m > n {
                        return Err(value_error("read() returned too much data"));
                    }
                    if m < n {
                        return Err(Self::truncated_error());
                    }
                    return Ok(ba.borrow().clone());
                }
                let read = vm
                    .load_attr_public(file, "read")
                    .map_err(|_| type_error("marshal.load() arg must have a read() method"))?;
                let data = vm.call_object(read, &[Object::Int(n as i64)], &[])?;
                let bytes = data
                    .as_bytes_view()
                    .ok_or_else(|| type_error("read() returned non-bytes"))?;
                if bytes.len() > n {
                    return Err(value_error("read() returned too much data"));
                }
                if bytes.len() < n {
                    return Err(Self::truncated_error());
                }
                Ok(bytes)
            }
        }
    }

    fn read_byte(&mut self) -> Result<u8, RuntimeError> {
        match self.take(1) {
            Ok(b) => Ok(b[0]),
            // EOF at an object boundary is EOFError with CPython's
            // boundary message (test_exceptions.testRaising). A read that
            // failed (a closed file's) says why.
            Err(RuntimeError::PyException(e)) if e.type_name() != "EOFError" => {
                Err(RuntimeError::PyException(e))
            }
            Err(_) => Err(RuntimeError::PyException(
                crate::error::PyException::from_builtin(
                    "EOFError",
                    "EOF read where object expected",
                ),
            )),
        }
    }

    fn read_int(&mut self) -> Result<i32, RuntimeError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_long(&mut self) -> Result<i64, RuntimeError> {
        let b = self.take(8)?;
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&b);
        Ok(i64::from_le_bytes(buf))
    }

    fn read_short(&mut self) -> Result<u16, RuntimeError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_n_bytes(&mut self, n: usize) -> Result<Cow<'a, [u8]>, RuntimeError> {
        self.take(n)
    }

    fn read_value(&mut self) -> Result<Object, RuntimeError> {
        self.read_value_opt()?
            .ok_or_else(|| value_error("bad marshal data (NULL object in marshal data)"))
    }

    /// Register `o` in the reference vector when its tag carried
    /// `FLAG_REF`.
    fn note_ref(&mut self, flag: bool, o: &Object) {
        if flag {
            self.refs.push(Some(o.clone()));
        }
    }

    /// Reserve a reference slot (containers register *before* their
    /// children so recursion resolves; tuples fill the slot after).
    fn reserve_ref(&mut self, flag: bool) -> Option<usize> {
        if flag {
            self.refs.push(None);
            Some(self.refs.len() - 1)
        } else {
            None
        }
    }

    fn fill_ref(&mut self, idx: Option<usize>, o: &Object) {
        if let Some(i) = idx {
            self.refs[i] = Some(o.clone());
        }
    }

    /// Read one value; `Ok(None)` is the `TYPE_NULL` sentinel that
    /// terminates dict bodies.
    fn read_value_opt(&mut self) -> Result<Option<Object>, RuntimeError> {
        // CPython `r_object`: depth-guard so malicious/deep input raises
        // instead of overflowing the native stack (test_loads_recursion).
        self.depth += 1;
        if self.depth > MAX_MARSHAL_STACK_DEPTH {
            self.depth -= 1;
            return Err(value_error("recursion limit exceeded"));
        }
        let r = self.read_value_inner();
        self.depth -= 1;
        r
    }

    fn read_value_inner(&mut self) -> Result<Option<Object>, RuntimeError> {
        let raw = self.read_byte()?;
        let flag = raw & FLAG_REF != 0;
        let tag = raw & !FLAG_REF;
        let obj = match tag {
            TYPE_NULL => return Ok(None),
            TYPE_NONE => Object::None,
            TYPE_TRUE => Object::Bool(true),
            TYPE_FALSE => Object::Bool(false),
            TYPE_ELLIPSIS => crate::vm_singletons::ellipsis(),
            TYPE_STOPITER => {
                Object::Type(crate::builtin_types::builtin_types().stop_iteration.clone())
            }
            TYPE_REF => {
                let idx = self.read_int()?;
                let resolved = usize::try_from(idx)
                    .ok()
                    .and_then(|i| self.refs.get(i).cloned())
                    .flatten();
                return match resolved {
                    Some(o) => Ok(Some(o)),
                    None => Err(value_error("bad marshal data (invalid reference)")),
                };
            }
            TYPE_INT => {
                let v = self.read_int()?;
                Object::Int(i64::from(v))
            }
            TYPE_INT64 => {
                let v = self.read_long()?;
                Object::Int(v)
            }
            TYPE_FLOAT => {
                let len = self.read_byte()? as usize;
                let bytes = self.read_n_bytes(len)?;
                let s =
                    std::str::from_utf8(&bytes).map_err(|_| value_error("bad marshal float"))?;
                crate::object::fresh_float(s.parse().unwrap_or(0.0))
            }
            TYPE_BINARY_FLOAT => {
                let bytes = self.read_n_bytes(8)?;
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&bytes);
                // Fresh identity for a canonical NaN; exotic payloads kept
                // verbatim (see `tag_unpacked_nan`).
                Object::Float(crate::object::tag_unpacked_nan(f64::from_le_bytes(buf)))
            }
            TYPE_BINARY_COMPLEX => {
                let real = self.read_n_bytes(8)?;
                let imag = self.read_n_bytes(8)?;
                let mut rb = [0u8; 8];
                rb.copy_from_slice(&real);
                let mut ib = [0u8; 8];
                ib.copy_from_slice(&imag);
                Object::Complex(Rc::new(PyComplex::new(
                    f64::from_le_bytes(rb),
                    f64::from_le_bytes(ib),
                )))
            }
            TYPE_LONG => {
                // Signed count of 15-bit little-endian digits (CPython
                // marshal). Reassemble as a `BigInt`, then auto-demote.
                let signed_count = self.read_int()?;
                let count = signed_count.unsigned_abs() as usize;
                let mut value = BigInt::from(0);
                let mut last_digit = 0u16;
                for i in 0..count {
                    let digit = self.read_short()?;
                    // 15-bit digits: anything larger is corrupt, and a
                    // zero top digit is an unnormalized long — both are
                    // ValueError in CPython (test_invalid_longs).
                    if digit > 0x7FFF {
                        return Err(value_error("bad marshal data (digit out of range in long)"));
                    }
                    last_digit = digit;
                    value += BigInt::from(digit) << (15 * i);
                }
                if count > 0 && last_digit == 0 {
                    return Err(value_error("bad marshal data (unnormalized long data)"));
                }
                if signed_count < 0 {
                    value = -value;
                }
                Object::int_from_bigint(value)
            }
            TYPE_CODE => {
                if !self.allow_code {
                    return Err(value_error(
                        "code objects are disallowed in restricted mode",
                    ));
                }
                let idx = self.reserve_ref(flag);
                let code = self.read_code()?;
                self.fill_ref(idx, &code);
                return Ok(Some(code));
            }
            TYPE_STRING => {
                let len = self.read_int()? as usize;
                let bytes = self.read_n_bytes(len)?;
                Object::new_bytes(bytes)
            }
            TYPE_UNICODE | TYPE_INTERNED | TYPE_ASCII | TYPE_ASCII_INTERNED => {
                let len = self.read_int()? as usize;
                let bytes = self.read_n_bytes(len)?;
                // CPython reads unicode with surrogatepass, so WTF-8 bytes
                // carrying lone surrogates rebuild an `Object::WStr`; pure
                // UTF-8 folds back to `Object::Str`.
                let s = match std::str::from_utf8(&bytes) {
                    Ok(text) => Object::Str(crate::shared_value::SharedStr::from(text)),
                    Err(_) => crate::stdlib::codecs_mod::decode_bytes_obj(
                        &bytes,
                        "utf-8",
                        "surrogatepass",
                    )
                    .map_err(|_| value_error("bad marshal string"))?,
                };
                if matches!(tag, TYPE_INTERNED | TYPE_ASCII_INTERNED) {
                    intern_loaded(s)
                } else {
                    s
                }
            }
            TYPE_SHORT_ASCII | TYPE_SHORT_ASCII_INTERNED => {
                let len = self.read_byte()? as usize;
                let bytes = self.read_n_bytes(len)?;
                let s = std::str::from_utf8(&bytes)
                    .map_err(|_| value_error("bad marshal short ascii"))?;
                if tag == TYPE_SHORT_ASCII_INTERNED {
                    crate::stdlib::sys::intern_name(s)
                } else {
                    Object::Str(crate::shared_value::SharedStr::from(s))
                }
            }
            TYPE_TUPLE | TYPE_SMALL_TUPLE => {
                let len = if tag == TYPE_TUPLE {
                    self.read_int()? as usize
                } else {
                    self.read_byte()? as usize
                };
                let idx = self.reserve_ref(flag);
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.read_value()?);
                }
                let t = Object::new_tuple(items);
                self.fill_ref(idx, &t);
                return Ok(Some(t));
            }
            TYPE_SLICE => {
                let idx = self.reserve_ref(flag);
                let start = self.read_value()?;
                let stop = self.read_value()?;
                let step = self.read_value()?;
                let s = Object::Slice(Rc::new(crate::object::PySlice { start, stop, step }));
                self.fill_ref(idx, &s);
                return Ok(Some(s));
            }
            TYPE_LIST => {
                let len = self.read_int()? as usize;
                let list = Object::new_list(Vec::new());
                // Registered before the elements so a recursive list
                // resolves to itself (CPython `r_ref` for containers).
                self.note_ref(flag, &list);
                if let Object::List(l) = &list {
                    for _ in 0..len {
                        let item = self.read_value()?;
                        l.borrow_mut().push(item);
                    }
                }
                return Ok(Some(list));
            }
            TYPE_DICT => {
                let dict = Object::new_dict();
                self.note_ref(flag, &dict);
                if let Object::Dict(d) = &dict {
                    loop {
                        let Some(k) = self.read_value_opt()? else {
                            break;
                        };
                        let v = self.read_value()?;
                        d.borrow_mut().insert(DictKey(k), v);
                    }
                }
                return Ok(Some(dict));
            }
            TYPE_SET => {
                let len = self.read_int()? as usize;
                let set = Object::new_set_from(Vec::new());
                self.note_ref(flag, &set);
                if let Object::Set(s) = &set {
                    for _ in 0..len {
                        let item = self.read_value()?;
                        s.borrow_mut().insert(DictKey(item));
                    }
                }
                return Ok(Some(set));
            }
            TYPE_FROZENSET => {
                let len = self.read_int()? as usize;
                let idx = self.reserve_ref(flag);
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(self.read_value()?);
                }
                let fs = Object::new_frozenset_from(items);
                self.fill_ref(idx, &fs);
                return Ok(Some(fs));
            }
            other => return Err(value_error(format!("marshal: unknown type tag {other:?}"))),
        };
        self.note_ref(flag, &obj);
        Ok(Some(obj))
    }

    /// Read a `TYPE_CODE` body (the tag has already been consumed) and
    /// rebuild an executable WeavePy [`CodeObject`] by inverting the
    /// CPython codec (RFC 0033).
    fn read_code(&mut self) -> Result<Object, RuntimeError> {
        let arg_count = self.read_int()? as u32;
        let posonly_count = self.read_int()? as u32;
        let kwonly_count = self.read_int()? as u32;
        let stacksize = self.read_int()?;
        let flags = self.read_int()? as u32;
        let co_code = self.read_value()?;
        let consts = self.read_value()?;
        let names = self.read_value()?;
        let localsplusnames = self.read_value()?;
        let localspluskinds = self.read_value()?;
        let filename = self.read_value()?;
        let name = self.read_value()?;
        let qualname = self.read_value()?;
        let firstlineno = self.read_int()? as u32;
        let linetable = self.read_value()?;
        let exceptiontable = self.read_value()?;

        let code_bytes = bytes_of(&co_code, "co_code")?;
        let line_bytes = bytes_of(&linetable, "co_linetable")?;
        let exc_bytes = bytes_of(&exceptiontable, "co_exceptiontable")?;
        let lpn = tuple_of_strings(&localsplusnames, "co_localsplusnames")?;
        let lpk = bytes_of(&localspluskinds, "co_localspluskinds")?;

        let constants = tuple_to_constants(&consts)?;
        let decoded = cpython_code::decode_full(
            &code_bytes,
            &line_bytes,
            &exc_bytes,
            &lpn,
            &lpk,
            firstlineno,
            &constants,
        )
        .ok_or_else(|| value_error("marshal: code object uses an unsupported opcode"))?;

        let co_name = string_of(&name, "co_name")?;
        // Fall back to the bare name when the producer didn't record a
        // qualname (e.g. older marshal payloads); CPython always writes one.
        let co_qualname = string_of(&qualname, "co_qualname").unwrap_or_else(|_| co_name.clone());
        // Invert `code_flags`: only function scopes carry CO_OPTIMIZED,
        // so an unoptimized non-module body is a class body. Without
        // this a `.pyc` round-trip promoted class-body code to
        // CO_OPTIMIZED|CO_NEWLOCALS on `co_flags`
        // (test_capi.test_eval_code_ex test_custom_locals).
        let is_class_body = flags & CO_OPTIMIZED == 0 && co_name != "<module>";
        let mut co = CodeObject {
            name: co_name.into(),
            qualname: co_qualname.into(),
            filename: string_of(&filename, "co_filename")?.into(),
            body: weavepy_compiler::CodeBody {
                caches: CacheTable::with_len(decoded.instructions.len()),
                instructions: decoded.instructions.into(),
                constants,
                names: tuple_of_strings(&names, "co_names")?
                    .iter()
                    .map(weavepy_compiler::Name::from)
                    .collect(),
                varnames: decoded
                    .varnames
                    .iter()
                    .map(weavepy_compiler::Name::from)
                    .collect(),
                freevars: decoded
                    .freevars
                    .iter()
                    .map(weavepy_compiler::Name::from)
                    .collect(),
                cellvars: decoded
                    .cellvars
                    .iter()
                    .map(weavepy_compiler::Name::from)
                    .collect(),
                exception_table: decoded.exception_table,
                linetable: decoded.linetable.into(),
                // PEP-657 columns recovered from long-form location entries
                // (RFC 0056 WS4): traceback caret underlines survive the
                // `.pyc` round-trip.
                coltable: decoded.coltable.into(),
                cp_cache: cpython_code::CpCache::default(),
                wire: None,
                wire_marks: decoded.wire_marks.into(),
                rare: weavepy_compiler::CodeRare::default(),
            }
            .into(),
            vm_ext: weavepy_compiler::VmExt::default(),
            jit_hint: weavepy_compiler::JitHint::default(),
            arg_count,
            posonly_count,
            kwonly_count,
            has_varargs: flags & CO_VARARGS != 0,
            has_varkeywords: flags & CO_VARKEYWORDS != 0,
            is_class_body,
            is_generator: flags & CO_GENERATOR != 0,
            is_coroutine: flags & CO_COROUTINE != 0,
            is_async_generator: flags & CO_ASYNC_GENERATOR != 0,
            is_iterable_coroutine: flags & CO_ITERABLE_COROUTINE != 0,
            has_docstring: flags & CO_HAS_DOCSTRING != 0,
            is_method: flags & CO_METHOD != 0,
            is_nested: flags & CO_NESTED != 0,
            future_flags: flags & weavepy_compiler::flags::PYCF_MASK,
            stacksize: u32::try_from(stacksize).ok(),
            annotate_scope: false,
        };
        co.rare.set(weavepy_compiler::RareFields {
            no_interrupt_jumps: decoded.no_interrupt_jumps,
            hidden_locals: decoded.hidden_locals,
            const_identifiers: Vec::new(),
        });
        Ok(Object::Code(Rc::new(co)))
    }
}

/// Intern a loaded string when it decoded to a plain `str`; `WStr`
/// (lone-surrogate) payloads pass through untouched.
fn intern_loaded(s: Object) -> Object {
    match &s {
        Object::Str(_) => crate::stdlib::sys::intern_name(&s.to_str()),
        _ => s,
    }
}

/// Extract a byte buffer from a marshalled value, or a descriptive error.
fn bytes_of(o: &Object, field: &str) -> Result<Vec<u8>, RuntimeError> {
    o.as_bytes_view()
        .ok_or_else(|| value_error(format!("marshal: code object field '{field}' is not bytes")))
}

/// Extract a `str` from a marshalled value.
fn string_of(o: &Object, field: &str) -> Result<String, RuntimeError> {
    match o {
        Object::Str(s) => Ok(s.to_string()),
        _ => Err(value_error(format!(
            "marshal: code object field '{field}' is not a str"
        ))),
    }
}

/// Extract a tuple of `str` from a marshalled value.
fn tuple_of_strings(o: &Object, field: &str) -> Result<Vec<String>, RuntimeError> {
    match o {
        Object::Tuple(items) => {
            let mut strings = Vec::with_capacity(items.len());
            for item in items.iter() {
                strings.push(string_of(item, field)?);
            }
            Ok(strings)
        }
        _ => Err(value_error(format!(
            "marshal: code object field '{field}' is not a tuple"
        ))),
    }
}

/// Fold a marshalled `co_consts` tuple back into compile-time constants.
fn tuple_to_constants(o: &Object) -> Result<Vec<Constant>, RuntimeError> {
    match o {
        Object::Tuple(items) => Ok(items.iter().map(crate::object_to_constant_public).collect()),
        _ => Err(value_error("marshal: code object co_consts is not a tuple")),
    }
}

/// Helper used by the import machinery (RFC 0019 `__pycache__`).
pub fn dump_to_pyfile(value: &Object, file: &PyFile) -> Result<(), RuntimeError> {
    let mut w = MarshalWriter::new(MARSHAL_VERSION, true);
    w.write_value(value)?;
    file.write_bytes(&w.into_bytes())?;
    Ok(())
}

pub fn load_from_bytes(bytes: &[u8]) -> Result<Object, RuntimeError> {
    let mut r = MarshalReader::from_bytes(bytes, true);
    r.read_value()
}

#[allow(dead_code)]
fn discard_file(_: FileBackend) {}
