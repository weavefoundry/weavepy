//! Runtime type objects.
//!
//! Every Python value at runtime has a `type` — for built-in values
//! that mapping is computed from the [`Object`] enum tag; for
//! user-defined classes it lives directly on the instance.
//!
//! `TypeObject` itself is a Python object — `type(x)` returns one —
//! so the `Object::Type` variant carries an `Rc<TypeObject>`. The MRO
//! is C3 linearised at class-creation time and cached on the type.

use crate::sync::Cell;
use crate::sync::Rc;
use crate::sync::RefCell;
use crate::sync::Weak;

use crate::error::{type_error, RuntimeError};
use crate::object::{DictData, DictKey, Object};
use crate::shared_value::SharedSlice;

/// The C-API bridge's metaclass-drift probe (RFC 0076 WS5): given a
/// readied stock type's own `PyTypeObject*` and its VM bridge, adopt any
/// raw `Py_SET_TYPE` re-seat of the struct's `ob_type` into the bridge's
/// metaclass slot. See [`TypeObject::c_ext_ptr`].
static METACLASS_DRIFT_HOOK: std::sync::OnceLock<fn(usize, &TypeObject)> =
    std::sync::OnceLock::new();

/// What the C-API bridge does when a special method is stored on a class or
/// deleted from it: see [`TypeObject::special_method_changed`].
static CLASS_SLOTS_HOOK: std::sync::OnceLock<fn(&Rc<TypeObject>, &str)> =
    std::sync::OnceLock::new();

/// Process-wide allocator for [`AttrVersion`] values. Starts at 1 so a
/// zeroed [`type_cache`] entry can never match a live type.
static NEXT_TYPE_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A type's attribute-resolution version, WeavePy's `tp_version_tag`.
///
/// Values are *globally unique across all types and their lifetimes*
/// (drawn from [`NEXT_TYPE_VERSION`]) rather than a per-type counter, so
/// `(version)` alone identifies one resolution state of one type: a class
/// freed and another allocated at the same address can never alias a
/// cached entry (RFC 0077 WS4, [`type_cache`]). Reads are relaxed atomic
/// loads — the previous `Cell<u32>` paid a `GilCell` lock round-trip on
/// every inline-cache guard.
/// Dunders whose resolution [`TypeObject::dunder`] memoises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dunder {
    Eq,
    Hash,
    GetAttr,
    GetAttribute,
    GetItem,
    SetItem,
    Missing,
    Iter,
    Call,
    Set,
    Delete,
    Class,
    Ne,
    DelAttr,
}

impl Dunder {
    pub const COUNT: usize = 14;

    pub const fn name(self) -> &'static str {
        match self {
            Self::Eq => "__eq__",
            Self::Hash => "__hash__",
            Self::GetAttr => "__getattr__",
            Self::GetAttribute => "__getattribute__",
            Self::GetItem => "__getitem__",
            Self::SetItem => "__setitem__",
            Self::Missing => "__missing__",
            Self::Iter => "__iter__",
            Self::Call => "__call__",
            Self::Set => "__set__",
            Self::Delete => "__delete__",
            Self::Class => "__class__",
            Self::Ne => "__ne__",
            Self::DelAttr => "__delattr__",
        }
    }
}

/// How a type resolves one dunder, as a set of flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DunderInfo(u8);

impl DunderInfo {
    const VALID: u8 = 1;
    const PRESENT: u8 = 1 << 1;
    const NONE: u8 = 1 << 2;
    const FUNCTION: u8 = 1 << 3;
    const BUILTIN_OWNER: u8 = 1 << 4;
    const OBJECT_OWNER: u8 = 1 << 5;
    const TYPE_OWNER: u8 = 1 << 6;
    const DICT_OWNER: u8 = 1 << 7;

    fn resolve(dunder: Dunder, found: Option<(Object, Rc<TypeObject>)>) -> Self {
        let Some((value, owner)) = found else {
            return Self(Self::VALID);
        };
        let mut bits = Self::VALID | Self::PRESENT;
        match value {
            Object::None => bits |= Self::NONE,
            Object::Function(_) | Object::BoundMethod(_) => bits |= Self::FUNCTION,
            _ => {}
        }
        if owner.flags.is_builtin {
            bits |= Self::BUILTIN_OWNER;
        }
        let bt = crate::builtin_types::builtin_types();
        // `__hash__ = object.__hash__`, by which a class with an `__eq__` of
        // its own keeps hashing by identity (SQLAlchemy's columns), is
        // `object`'s as if inherited; still no builtin's definition, for
        // those who ask what an `int`'s or a `tuple`'s subclass keeps.
        let same = |v: &Object| match (v, &value) {
            (Object::Builtin(a), Object::Builtin(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        let objects_hash = matches!(dunder, Dunder::Hash)
            && !owner.flags.is_builtin
            && (bt.object_.lookup(dunder.name()).as_ref()).is_some_and(same);
        if Rc::ptr_eq(&owner, &bt.object_) || objects_hash {
            bits |= Self::OBJECT_OWNER;
        } else if Rc::ptr_eq(&owner, &bt.type_) {
            bits |= Self::TYPE_OWNER;
        } else if Rc::ptr_eq(&owner, &bt.dict_) {
            bits |= Self::DICT_OWNER;
        }
        Self(bits)
    }

    /// The defining class is `dict`.
    pub fn dict_owner(self) -> bool {
        self.0 & Self::DICT_OWNER != 0
    }

    /// The MRO defines the dunder (possibly as `None`).
    pub fn present(self) -> bool {
        self.0 & Self::PRESENT != 0
    }

    /// The dunder is set to `None` (the unhashable marker for `__hash__`).
    pub fn is_none(self) -> bool {
        self.0 & Self::NONE != 0
    }

    /// The dunder is a Python function or bound method.
    pub fn is_function(self) -> bool {
        self.0 & Self::FUNCTION != 0
    }

    /// The defining class is a built-in type.
    pub fn builtin_owner(self) -> bool {
        self.0 & Self::BUILTIN_OWNER != 0
    }

    /// The defining class is `object` (or one that names `object`'s own
    /// `__hash__` its `__hash__`).
    pub fn object_owner(self) -> bool {
        self.0 & Self::OBJECT_OWNER != 0
    }

    /// The defining class is `type`.
    pub fn type_owner(self) -> bool {
        self.0 & Self::TYPE_OWNER != 0
    }

    /// A non-`None` definition supplied by a class written in Python.
    pub fn user_defined(self) -> bool {
        self.present() && !self.is_none() && !self.builtin_owner()
    }
}

/// The questions [`TypeObject::memo_verdict`] memoizes per class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Verdict {
    /// An instance attribute `name` that no class-level source supplies
    /// (see `attr_certainly_missing`).
    AttrMissing = 1,
    /// The class reduces as `copyreg._reduce_newobj` would for a plain
    /// instance (see `Interpreter::reduce_newobj_plain`); `name` unused.
    PlainNewobj = 2,
    /// A builtin class's own dict has no class method `name` (see
    /// `Interpreter::leaf_load_type_attr`).
    NoNativeClassMethod = 3,
    /// No builtin base on the class's MRO supplies a slot wrapper or a
    /// type-dict entry `name` (see `builtin_slot_wrapper`).
    NoSlotWrapper = 4,
    /// An instance store of `name` is a plain instance-dict store: default
    /// attribute access and setting, and no class attribute in the way
    /// but a function or a plain value (see `Interpreter::leaf_store_attr`).
    PlainStore = 5,
    /// A builtin class answered `name` with `AttributeError` (recorded
    /// after the lookup, for `hasattr`; asyncio's `isfuture` asks
    /// `hasattr(type(coro), '_asyncio_future_blocking')` for every
    /// coroutine it is handed). See [`TypeObject::verdict_record`].
    TypeAttrMissing = 6,
    /// A value of the builtin class (one whose attributes all come from
    /// the class, see `builtin_value_class`) answered `name` with
    /// `AttributeError`: enum asks `hasattr(value, '__get__')` of every
    /// member value. On the function type, a function storing nothing
    /// under `name` did (`inspect` asks `getattr(func, '__signature__',
    /// None)`). Recorded like [`Self::TypeAttrMissing`].
    ValueAttrMissing = 7,
    /// The class's instances finalize through the native asyncio `__del__`
    /// `name` names (`"Future"` or `"Task"`): a Python subclass of the
    /// native class that doesn't override it (see
    /// `stdlib::asyncio_mod::finalizer_is_noop`).
    NativeFinalizer = 8,
    /// The class is a Python subclass of the native asyncio `Future` that
    /// keeps its attribute access and the native methods a task step
    /// awaits through (see `stdlib::asyncio_mod::behaves_native`); `name`
    /// unused.
    NativeFutureLike = 9,
    /// The class's `__lt__`, `__le__`, `__gt__` and `__ge__` are `int`'s
    /// (see `object::int_order_value`); `name` unused.
    IntOrder = 10,
    /// `name` is a `__slots__` member without a default that the default
    /// lookup finds first, under `object`'s own `__getattribute__` (see
    /// `slot_member_unset`).
    SlotMember = 11,
    /// The class is `re.Pattern` and still answers `__hash__` with its
    /// native method (see `stdlib::sre_objects::native_hash`); `name`
    /// unused.
    NativePatternHash = 12,
    /// The class answers `str(x)` of its instances with their `str`
    /// payload: no `__str__` that dispatch reaches (see
    /// `Interpreter::str_payload_class`); `name` unused.
    StrPayload = 13,
    /// An instance store of `name` is a `__slots__` member's store: the
    /// default `__setattr__`, and a writable member without a default
    /// that the lookup finds first (see `Interpreter::leaf_slot_store`).
    SlotStore = 14,
    /// The class, an `int`, `float` or `str` subclass, answers `str(x)` of
    /// its instances with their payload's text: its `__str__` is the
    /// base's own method stored in a Python class (an `IntEnum`'s or
    /// `StrEnum`'s), or a number's `__str__` and `__repr__` both come from
    /// the base (see `Interpreter::num_str_payload_class`); `name` unused.
    NumStrPayload = 15,
    /// The class's `__format__` is its payload type's own, which formats
    /// the payload (an empty spec is `str(x)`); `name` unused.
    FormatPayload = 16,
    /// The class answers `str(x)` with `enum`'s own `Enum.__str__` under
    /// the default attribute access (see `Interpreter::enum_str`); `name`
    /// unused.
    EnumStr = 17,
    /// The class's `__format__` is `enum`'s own `Enum.__format__`; `name`
    /// unused.
    EnumFormat = 18,
    /// The class hashes with `enum`'s own `Enum.__hash__` under the default
    /// attribute access (see `Interpreter::enum_hash`); `name` unused.
    EnumHash = 19,
    /// The class (`enum.property`) keeps `enum`'s own `property.__get__`
    /// (see `Interpreter::enum_property_value`); `name` unused.
    EnumPropertyGet = 20,
    /// The class reads `_name_` and `_value_` of its instances from their
    /// dicts under the default attribute access; `name` unused.
    EnumFields = 21,
    /// The class (`array.array`) keeps its module's own `__new__` and
    /// `__init__` (see `stdlib::struct_mod::array_pure_new`); `name`
    /// unused.
    ArrayPlainNew = 22,
    /// The class reads `self._core` from the instance dict: the default
    /// attribute access, and no `_core` on the class (see
    /// `stdlib::itertools_mod::core_next_fast`); `name` unused.
    CoreInDict = 23,
    /// The class (`weakref.KeyedRef`) keeps its module's own `__new__`
    /// and `__init__` (see `stdlib::weakref_real::keyedref_pure_new`);
    /// `name` unused.
    KeyedRefPlainNew = 24,
    /// The class (a `defaultdict` or a subclass) keeps the native
    /// `__missing__` (see `stdlib::collections_native::dd_missing_pure`);
    /// `name` unused.
    DefaultDictMissing = 25,
    /// The class, a `dict` subclass, keeps `dict`'s own `__iter__`,
    /// `keys` and `__getitem__`: its instances read as their payloads do
    /// (see `Interpreter::plain_dict_payload`); `name` unused.
    DictPayloadPlain = 26,
    /// The class, a `list` or `tuple` subclass, keeps its base's
    /// `__add__`, `__mul__` and `__rmul__` and defines no `__radd__`: its
    /// instances concatenate and repeat as their payloads do (see
    /// `Interpreter::plain_seq_payload`); `name` unused.
    SeqArithPlain = 27,
    /// As `PlainNewobj`, for a class with `__slots__` on its MRO (and no
    /// `__dict__` attribute of its own making): the default reduction's
    /// state is its instance dictionary and its slots' values (see
    /// `Interpreter::reduce_newobj_plain`); `name` unused.
    SlottedNewobj = 28,
    // (29 was the sequence subclasses' comparison verdict, now a word on
    // the class: `TypeObject::seq_cmp_plain`.)
    /// The class, an `int` or `float` subclass, keeps its base's
    /// conversion method `name` (`__int__` or `__float__`): `int(x)` and
    /// `float(x)` of its instances convert their payloads (see
    /// `Interpreter::leaf_type_call`).
    NumConvPlain = 30,
    /// The class's plain instances are always true: a Python class under
    /// the default attribute access with neither `__bool__` nor `__len__`
    /// (see `instance_always_true`); `name` unused.
    AlwaysTrue = 31,
    /// `name` empty: the exception class's `str()` is
    /// `BaseException.__str__` and its `format()` `object.__format__`
    /// (see `Interpreter::exc_str_leaf`). `name` `"k"`: the class is a
    /// `KeyError`, whose lone argument that method shows by its `repr`.
    ExcBaseStr = 32,
    /// The class's instances read `x.__dict__` as their own managed dict:
    /// no `__getattr__`, and the default `__dict__` member (see
    /// `Interpreter::managed_dict_attr`); `name` unused.
    ManagedDict = 33,
    /// The class's instances iterate as their `_core` does: `__iter__` is
    /// the native `_iter_self`, `__next__` the native `_core_next` over a
    /// `_core` read from the instance dict, with no `__len__` or
    /// `__length_hint__` (see `stdlib::itertools_mod::drains_as_core`);
    /// `name` unused.
    CoreDrains = 34,
    /// An instance of the class that itself holds nothing under the
    /// dunder `name` answered it with `AttributeError`, under the default
    /// attribute access and with no class attribute of that name: nothing
    /// a builtin base supplies stands in for it either (an exception
    /// class, whose bases answer some dunders natively, asked
    /// `hasattr(e, "__iter__")`). Recorded like
    /// [`Self::TypeAttrMissing`]; see `probed_miss_class`.
    ProbedMissing = 35,
    /// An instance of the class answers `hasattr(x, name)` with `True`:
    /// the default attribute access, and a function or builtin method the
    /// class's MRO supplies under `name`, whose binding can't fail
    /// (recorded after a full read found it; see
    /// `Interpreter::do_hasattr_call`).
    MethodPresent = 36,
    /// The class, a `set`, `frozenset` or `dict` subclass, keeps its
    /// base's `__iter__` and its methods for the operator whose forward
    /// method is `name` (and the reflected one): its instances combine
    /// under it as their payloads do (see
    /// `Interpreter::plain_set_payload`).
    SetOpPlain = 37,
    /// The metaclass takes `__dict__` from `type`: `inspect`'s static
    /// lookup reads its classes' dictionaries (see
    /// `stdlib::collections_native::static_attr`); `name` unused.
    TypeDictPlain = 38,
    /// `copy` copies the class's instances with nothing of the program's
    /// called (see `stdlib::copy_native`); `name` unused.
    PlainCopy = 39,
    /// The class's instances are an enumeration's members, their own
    /// copies (see `stdlib::copy_native`); `name` unused.
    EnumCopy = 40,
    /// A C extension shapes the class's instances: one of the classes it
    /// comes from is an extension's (see [`TypeObject::shaped_by_c`]);
    /// `name` unused.
    ShapedByC = 41,
    /// `copyreg._reduce_newobj` of the class's instances is a call of the
    /// class's own `__getnewargs__` and `__getstate__`, those it has, and
    /// nothing else (see `Interpreter::reduce_newobj_hooked`); `name`
    /// unused.
    HookedNewobj = 42,
    /// `copy` copies the class's instances around the value of the built-in
    /// class it's built on, with nothing of the program's called (see
    /// `stdlib::copy_native`); `name` unused.
    ValueCopy = 43,
    /// C makes the instances of the class, one made from a spec, with its own
    /// `tp_new` and `tp_init` (see [`TypeObject::built_by_c`]); `name` unused.
    BuiltByC = 44,
    /// The class, over `list`, keeps `list`'s `__delitem__` (see
    /// `Interpreter::plain_list_part`); `name` unused.
    ListDelPlain = 45,
    /// The class, over a built-in container or `str`, keeps the `__iter__`
    /// and `__len__` of that (see `seqiter::plain_payload`); `name` unused.
    IterPlain = 46,
    /// The class, over a built-in value or container, keeps the `__bool__`
    /// and `__len__` of that: its instances are true as their payloads are
    /// (see `instance_truth`); `name` unused.
    PayloadTruth = 47,
    /// The class, over `tuple`, keeps `tuple`'s `__getitem__` (see
    /// `part_value`); `name` unused.
    TupleIndexPlain = 48,
    /// `functools.update_wrapper` of an instance reads and writes its
    /// attributes with no code of the class's: the default `__setattr__`
    /// and `__getattribute__`, and nothing under the names it stores that
    /// could be a data descriptor (see
    /// `stdlib::functools_mod::update_wrapper_plain`); `name` unused.
    PlainWrapper = 49,
    /// Instances of the class match sequence patterns, or mapping ones (see
    /// [`TypeObject::collection_flags`]); `name` unused.
    MatchesSequence = 50,
    MatchesMapping = 51,
    /// `reversed` of an instance of the class, over a built-in sequence or
    /// dict, goes by what its base has for it (see
    /// `seqiter::instance_reversed`); `name` unused.
    ReversePlain = 52,
    /// Iterating an instance gives the items of the list in its `data` (a
    /// `UserList`, see `Interpreter::user_list_data`).
    UserListItems = 53,
    /// The class's `__iter__` is a generator function or a pure leaf (see
    /// `Interpreter::user_iter`).
    QuietIter = 54,
    /// The class iterates by running Python code (see
    /// `Interpreter::steps_in_python`).
    StepsInPython = 55,
    /// Whether instances have none of the methods that `bytes(x)` asks
    /// before it goes through what `x` holds (see `seqiter::builtin_ctor_arms`).
    BytesPlain = 56,
}

pub struct AttrVersion(std::sync::atomic::AtomicU64);

/// [`TypeObject::name_quick`]'s memo: the class's and its metaclass's
/// stamps, the strings `__qualname__` and `__module__` read as, and
/// whether `__mro__` reads the class's links.
#[derive(Default)]
struct QuickNames {
    ver: u64,
    meta: u64,
    qualname: Option<Object>,
    module: Option<Object>,
    mro: bool,
}

pub(crate) const QUICK_QUALNAME: u8 = 1;
pub(crate) const QUICK_MODULE: u8 = 2;
pub(crate) const QUICK_MRO: u8 = 3;

/// Which of [`TypeObject::name_quick`]'s names `name` is (`0`: none).
pub(crate) fn quick_name_kind(name: &str) -> u8 {
    match name {
        "__qualname__" => QUICK_QUALNAME,
        "__module__" => QUICK_MODULE,
        "__mro__" => QUICK_MRO,
        _ => 0,
    }
}

/// A class's attribute version ([`TypeObject::attr_version`]): an
/// [`AttrVersion`] that also knows whether anything may have remembered
/// one of the class's plain data values under the version it has now.
///
/// A read says what it's for. [`Self::get`], the default, is a read that
/// may stamp anything, a value included, and marks the version *seen*.
/// [`Self::peek`] is a read for a comparison alone, whose result is kept
/// nowhere. [`Self::stamp`] is a read for a memo that holds only what
/// [`TypeObject::bind_version`] could key: functions, descriptors, dunder
/// entries, the kind of a plain value, an instance's layout, never a
/// plain value itself. Neither of the two marks it.
///
/// A store that replaces one plain data value with another of its kind
/// ([`TypeObject::bump_attr_version_inert`]) leaves an unseen version
/// where it is: everything stamped with it still holds. So a class whose
/// counter is bumped per instance keeps its sites' memos, as long as
/// none of them remembers the counter.
#[repr(C)]
pub struct SeenVersion {
    /// The version (first: compiled code reads it at the field's offset).
    ver: std::sync::atomic::AtomicU64,
    seen: std::sync::atomic::AtomicBool,
}

/// How many times some class's version went from unseen to seen, a class
/// was made, or a class joined another's subclasses: while it stands, a
/// class that found no seen version among its subclasses' has none (see
/// [`TypeObject::bump_attr_version_inert`]).
static SEEN_CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
fn note_seen_change() {
    SEEN_CHANGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

impl SeenVersion {
    /// A never-before-used version.
    pub fn fresh() -> Self {
        note_seen_change();
        Self {
            ver: std::sync::atomic::AtomicU64::new(next_type_version()),
            seen: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The version, for any use: it's marked seen.
    #[inline]
    #[cfg_attr(all(feature = "seen-trace", unix), track_caller)]
    pub fn get(&self) -> u64 {
        use std::sync::atomic::Ordering::Relaxed;
        #[cfg(all(feature = "seen-trace", unix))]
        seen_trace::note(std::panic::Location::caller());
        if !self.seen.load(Relaxed) {
            self.seen.store(true, Relaxed);
            note_seen_change();
        }
        self.ver.load(Relaxed)
    }

    /// The version, for a comparison alone: what it returns compares
    /// with a version and goes nowhere else unless the caller says what
    /// for (see [`Peeked`]).
    #[inline]
    pub fn peek(&self) -> Peeked {
        Peeked(self.ver.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// The version, to stamp a memo that holds no plain data value of
    /// the class's (see the type's docs).
    #[inline]
    pub fn stamp(&self) -> u64 {
        self.ver.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether [`Self::get`] read the version since it last moved.
    #[inline]
    pub fn seen(&self) -> bool {
        self.seen.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Move to a fresh, never-before-used version, which nothing has
    /// seen.
    #[inline]
    pub fn bump(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.ver.store(next_type_version(), Relaxed);
        self.seen.store(false, Relaxed);
    }
}

/// A class's attribute version read without marking it seen
/// ([`SeenVersion::peek`]). It compares with versions; to hand it on,
/// the caller names the use: [`Self::key`] for a lookup that only
/// compares it, [`Self::quiet`] to stamp a memo that holds no plain data
/// value of the class's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Peeked(u64);

impl Peeked {
    /// The version, for a lookup that compares it with the versions it
    /// holds and keeps it nowhere.
    #[inline]
    pub fn key(self) -> u64 {
        self.0
    }

    /// The version, to stamp a memo that holds no plain data value of
    /// the class's (as [`SeenVersion::stamp`]).
    #[inline]
    pub fn quiet(self) -> u64 {
        self.0
    }
}

impl PartialEq<u64> for Peeked {
    #[inline]
    fn eq(&self, other: &u64) -> bool {
        self.0 == *other
    }
}

impl PartialEq<Peeked> for u64 {
    #[inline]
    fn eq(&self, other: &Peeked) -> bool {
        *self == other.0
    }
}

/// Whether any class is [`TypeObject::c_method_descr`].
static EXT_METHODS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// See [`EXT_METHODS`].
#[inline]
pub fn ext_methods_exist() -> bool {
    EXT_METHODS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Note that `cls` is [`TypeObject::c_method_descr`].
pub fn note_ext_methods(cls: &TypeObject) {
    cls.c_method_descr.set(1);
    EXT_METHODS.store(true, std::sync::atomic::Ordering::Relaxed);
}

impl std::fmt::Debug for SeenVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.peek().key())
    }
}

/// A diagnostic build's count of [`SeenVersion::get`] calls by caller,
/// printed at exit when `WEAVEPY_SEEN_TRACE` is set: which reads keep a
/// class's version seen.
#[cfg(all(feature = "seen-trace", unix))]
pub mod seen_trace {
    use std::collections::HashMap;
    use std::panic::Location;
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    use std::sync::Mutex;

    static ON: AtomicU8 = AtomicU8::new(0);
    static COUNTS: Mutex<Option<HashMap<(&'static str, u32), u64>>> = Mutex::new(None);

    extern "C" fn dump() {
        let Ok(guard) = COUNTS.lock() else { return };
        let Some(map) = guard.as_ref() else { return };
        let mut rows: Vec<_> = map.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1));
        for ((file, line), n) in rows.iter().take(60) {
            eprintln!("seen {n:>10}  {file}:{line}");
        }
    }

    pub fn note(at: &'static Location<'static>) {
        let on = match ON.load(Relaxed) {
            0 => {
                let on = if std::env::var_os("WEAVEPY_SEEN_TRACE").is_some() {
                    2
                } else {
                    1
                };
                ON.store(on, Relaxed);
                if on == 2 {
                    // SAFETY: a plain exit hook.
                    unsafe { libc::atexit(dump) };
                }
                on
            }
            on => on,
        };
        if on == 2 {
            if let Ok(mut guard) = COUNTS.lock() {
                *guard
                    .get_or_insert_with(HashMap::new)
                    .entry((at.file(), at.line()))
                    .or_insert(0) += 1;
            }
        }
    }
}

impl AttrVersion {
    /// A never-before-used version.
    pub fn fresh() -> Self {
        Self(std::sync::atomic::AtomicU64::new(next_type_version()))
    }

    #[inline]
    pub fn get(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Move to a fresh, never-before-used version.
    #[inline]
    pub fn bump(&self) {
        self.0
            .store(next_type_version(), std::sync::atomic::Ordering::Relaxed);
    }
}

impl std::fmt::Debug for AttrVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.get())
    }
}

fn next_type_version() -> u64 {
    allocate_type_version(&NEXT_TYPE_VERSION).expect("type version space exhausted")
}

/// Never publish zero or reuse a token, including at counter exhaustion.
fn allocate_type_version(counter: &std::sync::atomic::AtomicU64) -> Option<u64> {
    use std::sync::atomic::Ordering::Relaxed;
    let mut value = counter.load(Relaxed);
    loop {
        let next = if value == 0 {
            None
        } else {
            value.checked_add(1)
        }?;
        match counter.compare_exchange_weak(value, next, Relaxed, Relaxed) {
            Ok(previous) => return Some(previous),
            Err(current) => value = current,
        }
    }
}

#[cfg(test)]
mod attr_version_tests {
    use super::{allocate_type_version, AttrVersion};
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    #[test]
    fn exhausted_tokens_never_wrap_or_reuse_zero() {
        let counter = AtomicU64::new(u64::MAX - 1);
        assert_eq!(allocate_type_version(&counter), Some(u64::MAX - 1));
        assert_eq!(allocate_type_version(&counter), None);
        assert_eq!(allocate_type_version(&counter), None);
        assert_eq!(counter.load(Relaxed), u64::MAX);
        let zero = AtomicU64::new(0);
        assert_eq!(allocate_type_version(&zero), None);
        assert_eq!(zero.load(Relaxed), 0);
    }

    #[test]
    fn concurrent_classes_and_mutations_have_distinct_tokens() {
        let values = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let mut values = Vec::new();
                        for _ in 0..256 {
                            let version = AttrVersion::fresh();
                            values.push(version.get());
                            version.bump();
                            values.push(version.get());
                        }
                        values
                    })
                })
                .collect();
            threads
                .into_iter()
                .flat_map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        let count = values.len();
        let mut unique = values;
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), count);
        assert!(unique.iter().all(|&value| value != 0));
    }
}

/// RFC 0077 WS4: the per-thread type attribute cache, WeavePy's analogue
/// of CPython's `_PyType_Lookup` method cache.
///
/// Keyed by `(type address, attr_version, name)`, an entry records
/// *where* the MRO walk found `name` — the owning class's MRO index and
/// the key's slot in that class dict — or that the walk found nothing.
/// It deliberately stores no `Object`: a cached value would pin class
/// attributes past their `del`, visible to weakref tests, and a cached
/// owner `Rc` would pin the class itself. On a hit the value is re-read
/// through `mro[idx].dict.get_index(slot)`, so the cost is two `GilCell`
/// borrows and a key compare instead of one siphash plus one probe per
/// MRO level; negative hits (the common `__getattr__`/`__set_name__`-style
/// probes) return without touching any dict.
///
/// Validity rests on the same invariant the LOAD_ATTR inline caches
/// already depend on: every class-dict mutation or `__bases__` reshaping
/// that can change resolution goes through [`TypeObject::bump_attr_version`]
/// (for the type and its transitive subclasses). Versions are globally
/// unique ([`AttrVersion`]), so a freed-and-reallocated type cannot alias
/// a stale entry; positive hits additionally confirm the key at the
/// recorded slot spells `name`, falling back to the walk otherwise. The
/// name hash selects a cache slot, but every hit also compares the exact
/// spelling. In particular, a negative hit must not hide a different name
/// whose hash and length happen to collide.
pub(crate) mod type_cache {
    use std::cell::Cell;
    use std::rc::Rc;

    /// Entries per thread (CPython's `MCACHE_SIZE_EXP` is 12 too). The
    /// table is allocated on first use and freed when the thread exits.
    /// Names are owned by this thread's entries and released when those
    /// entries are replaced.
    const SIZE: usize = 1 << 12;
    const MASK: usize = SIZE - 1;
    /// `mro_idx` value recording "the walk found nothing".
    const ABSENT: u32 = u32::MAX;

    #[derive(Clone)]
    struct Entry {
        name: Option<Rc<str>>,
        ver: u64,
        mro_idx: u32,
        dict_idx: u32,
    }

    thread_local! {
        /// This thread's table (`SIZE` entries), or null before the first
        /// fill. A plain pointer in a constant-initialized cell with no
        /// destructor, so a probe is one thread-local load: no lazy
        /// registration, no borrow flag. Nothing a probe or a fill does
        /// runs code (an evicted name is only freed), so the entries are
        /// never reached re-entrantly.
        static TABLE: Cell<*mut Entry> = const { Cell::new(std::ptr::null_mut()) };
        /// This thread's memo of names' Python hashes (`HASHES` entries,
        /// see [`py_hash_of`]), or null before its first use; as `TABLE`.
        static HASH_MEMO: Cell<*mut NameHash> = const { Cell::new(std::ptr::null_mut()) };
        /// Frees the table when the thread exits (touched once, by the
        /// first fill, which registers it).
        static OWNER: TableOwner = const { TableOwner };
    }

    /// The owner of a thread's [`TABLE`] (see there).
    struct TableOwner;

    impl Drop for TableOwner {
        fn drop(&mut self) {
            // (`TABLE` and `HASH_MEMO` have no destructor, so they are
            // still readable here.)
            let table = TABLE.with(|t| t.replace(std::ptr::null_mut()));
            if !table.is_null() && !park(&TABLES, table as usize) {
                // SAFETY: allocated by `alloc_table` as a boxed slice of
                // `SIZE` entries, and no longer reachable through `TABLE`.
                drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(table, SIZE)) });
            }
            let memo = HASH_MEMO.with(|t| t.replace(std::ptr::null_mut()));
            if !memo.is_null() && !park(&MEMOS, memo as usize) {
                // SAFETY: as above, `HASHES` entries from `alloc_memo`.
                drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(memo, HASHES)) });
            }
        }
    }

    /// Tables (and name-hash memos) of threads that have exited, for the
    /// next threads to start with instead of zeroing and later dropping
    /// their own (a thread's start and join paid both). An entry stays
    /// valid on any thread: it names its class by the class's version,
    /// which is unique for the process, and its name is its own. Each
    /// pointer is one exited thread's, owned by the pool until taken.
    static TABLES: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    static MEMOS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

    /// How many of each the pool keeps.
    const POOLED: usize = 4;

    /// Give an exited thread's table to the pool: `false` when it is full.
    fn park(pool: &std::sync::Mutex<Vec<usize>>, p: usize) -> bool {
        let Ok(mut v) = pool.lock() else {
            return false;
        };
        if v.len() >= POOLED {
            return false;
        }
        v.push(p);
        true
    }

    /// A table an exited thread left in the pool, if any.
    fn unpark(pool: &std::sync::Mutex<Vec<usize>>) -> Option<usize> {
        pool.lock().ok()?.pop()
    }

    /// Entries of a thread's name-hash memo.
    const HASHES: usize = 1 << 9;

    /// A name and its Python hash (see [`py_hash_of`]).
    #[derive(Clone)]
    struct NameHash {
        name: Option<Rc<str>>,
        hash: i64,
    }

    /// This thread's name-hash memo, allocated on first use.
    #[cold]
    #[inline(never)]
    fn alloc_memo() -> *mut NameHash {
        let memo = match unpark(&MEMOS) {
            Some(p) => p as *mut NameHash,
            None => zeroed_slice::<NameHash>(HASHES),
        };
        HASH_MEMO.with(|t| t.set(memo));
        let _ = OWNER.try_with(|_| ());
        memo
    }

    /// `py_str_hash(name)`, memoised per thread by the name's slot hash
    /// `name_hash` ([`name_hash`]): an MRO walk probes every class dict it
    /// passes with the name's Python hash, and a class that is changing
    /// (a class body, an enum's members being set) walks again after every
    /// change, each time rehashing the same few names.
    #[inline]
    pub(crate) fn py_hash_of(name: &str, name_hash: u64) -> i64 {
        let mut memo = HASH_MEMO.with(Cell::get);
        if memo.is_null() {
            memo = alloc_memo();
        }
        // SAFETY: a live memo of `HASHES` entries, indexed below it; no
        // other reference to the entry is live (nothing here runs code).
        let e = unsafe { &mut *memo.add((name_hash >> 7) as usize & (HASHES - 1)) };
        if e.name.as_deref().is_some_and(|n| name_eq(n, name)) {
            return e.hash;
        }
        let hash = crate::object::py_str_hash(name);
        e.name = Some(Rc::from(name));
        e.hash = hash;
        hash
    }

    /// `n` empty entries (each a `None` name and zeros, which is all-zero
    /// bytes) as a leaked boxed slice: zeroed memory comes from the
    /// allocator's fresh pages without a store per entry, which a short
    /// thread would otherwise pay for its whole table.
    fn zeroed_slice<T>(n: usize) -> *mut T {
        let layout = std::alloc::Layout::array::<T>(n).expect("small table");
        // SAFETY: a nonzero layout; an all-zero `T` here is a `None` name
        // (`Option<Rc<str>>`'s null niche) and zero integers, a valid value,
        // and the boxed slice `Box::from_raw` rebuilds uses this layout.
        unsafe {
            let p = std::alloc::alloc_zeroed(layout).cast::<T>();
            if p.is_null() {
                std::alloc::handle_alloc_error(layout);
            }
            p
        }
    }

    /// This thread's table, allocated on first use.
    #[cold]
    #[inline(never)]
    fn alloc_table() -> *mut Entry {
        let table = match unpark(&TABLES) {
            Some(p) => p as *mut Entry,
            None => zeroed_slice::<Entry>(SIZE),
        };
        TABLE.with(|t| t.set(table));
        // (Registers the owner's destructor; a thread already past its
        // destructors keeps the table until the process exits.)
        let _ = OWNER.try_with(|_| ());
        table
    }

    /// Where an MRO walk for a name landed.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(crate) enum Hit {
        /// The name resolves at `mro[mro_idx].dict[dict_idx]`.
        At { mro_idx: u32, dict_idx: u32 },
        /// The whole MRO was walked and the name is absent.
        Absent,
    }

    /// A slot hash for `name` from its length and at most its first and
    /// last eight bytes: constant time for any name (entries still
    /// compare the whole name), and attribute names differ there.
    #[inline]
    pub(crate) fn name_hash(name: &str) -> u64 {
        let b = name.as_bytes();
        let n = b.len();
        let (head, tail) = if n >= 8 {
            (
                u64::from_le_bytes(b[..8].try_into().expect("8 bytes")),
                u64::from_le_bytes(b[n - 8..].try_into().expect("8 bytes")),
            )
        } else {
            (short_word(b), 0)
        };
        let x = (head ^ tail.rotate_left(29) ^ (n as u64)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x ^ (x >> 29)
    }

    /// The bytes of a name shorter than eight bytes as one word, from two
    /// overlapping loads that together cover it (so two names of the same
    /// length are equal exactly when their words are).
    #[inline(always)]
    fn short_word(b: &[u8]) -> u64 {
        let n = b.len();
        if n >= 4 {
            let lo = u32::from_le_bytes(b[..4].try_into().expect("4 bytes"));
            let hi = u32::from_le_bytes(b[n - 4..].try_into().expect("4 bytes"));
            u64::from(lo) | u64::from(hi) << 32
        } else if n >= 2 {
            let lo = u16::from_le_bytes(b[..2].try_into().expect("2 bytes"));
            let hi = u16::from_le_bytes(b[n - 2..].try_into().expect("2 bytes"));
            u64::from(lo) | u64::from(hi) << 16
        } else {
            b.first().map_or(0, |&c| u64::from(c))
        }
    }

    /// `a == b` for attribute names, in line up to 32 bytes (identifiers
    /// and dunders, `__subclasscheck__` and `__init_subclass__` among
    /// them, with overlapping word loads).
    #[inline]
    pub(crate) fn name_eq(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        let n = a.len();
        if n != b.len() {
            return false;
        }
        if n > 32 {
            return a == b;
        }
        let w = |s: &[u8], at: usize| u64::from_le_bytes(s[at..at + 8].try_into().expect("8"));
        if n > 16 {
            return w(a, 0) == w(b, 0)
                && w(a, 8) == w(b, 8)
                && w(a, n - 16) == w(b, n - 16)
                && w(a, n - 8) == w(b, n - 8);
        }
        if n >= 8 {
            return w(a, 0) == w(b, 0) && w(a, n - 8) == w(b, n - 8);
        }
        short_word(a) == short_word(b)
    }

    #[inline]
    fn slot(ty: usize, ver: u64, name_hash: u64) -> usize {
        // Mix the type identity in so the same dunder on many classes
        // does not pile into one slot; the version keeps a class's
        // entries moving after each mutation so stale slots recycle.
        // (The product's high bits: type objects lie a power of two apart,
        // so the low ones are the same for all of them.)
        let ty = (ty as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        ((name_hash ^ ty ^ ver) as usize) & MASK
    }

    /// An entry's other place. A fill moves what the first place held there,
    /// so two keys that meet in a slot both stay: in a table with one place
    /// a key, each lookup of one evicted the other, and a program with such
    /// a pair in its hot loop (one in ten or so, by where its classes
    /// happened to lie) walked the bases for both every time.
    #[inline]
    fn other(slot: usize) -> usize {
        slot ^ 1
    }

    /// Probe the cache. `ver` is the type's *current* version.
    #[inline]
    pub(crate) fn probe(ty: usize, ver: u64, name: &str, name_hash: u64) -> Option<Hit> {
        let table = TABLE.with(Cell::get);
        if table.is_null() {
            return None;
        }
        let at = slot(ty, ver, name_hash);
        // SAFETY: a live table of `SIZE` entries (see `TABLE`), indexed
        // below `SIZE`.
        let mut e = unsafe { &*table.add(at) };
        if e.ver != ver || !e.name.as_deref().is_some_and(|n| name_eq(n, name)) {
            // SAFETY: as above.
            e = unsafe { &*table.add(other(at)) };
            if e.ver != ver || !e.name.as_deref().is_some_and(|n| name_eq(n, name)) {
                return None;
            }
        }
        Some(if e.mro_idx == ABSENT {
            Hit::Absent
        } else {
            Hit::At {
                mro_idx: e.mro_idx,
                dict_idx: e.dict_idx,
            }
        })
    }

    /// Record the outcome of a full walk.
    #[inline]
    pub(crate) fn fill(ty: usize, ver: u64, name: &str, name_hash: u64, hit: Hit) {
        let mut table = TABLE.with(Cell::get);
        if table.is_null() {
            table = alloc_table();
        }
        let (mro_idx, dict_idx) = match hit {
            Hit::At { mro_idx, dict_idx } => (mro_idx, dict_idx),
            Hit::Absent => (ABSENT, 0),
        };
        let at = slot(ty, ver, name_hash);
        // SAFETY: as in `probe`; no other reference to the entries is live.
        let (entry, second) = unsafe { (&mut *table.add(at), &mut *table.add(other(at))) };
        let same_name = entry.name.as_deref() == Some(name);
        if entry.name.is_some() && !(same_name && entry.ver == ver) {
            std::mem::swap(entry, second);
        }
        if entry.name.as_deref() != Some(name) {
            entry.name = Some(Rc::from(name));
        }
        entry.ver = ver;
        entry.mro_idx = mro_idx;
        entry.dict_idx = dict_idx;
    }

    #[cfg(test)]
    mod tests {
        use super::{fill, probe, Hit};

        #[test]
        fn colliding_slots_require_the_current_class_token() {
            let first_type = 0x100;
            let second_type = 0x200;
            let first_version = 41;
            let second_version = 42;
            let first_hash = 17;
            let mix = |ty: usize| (ty as u64 >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
            let second_hash =
                first_hash ^ mix(first_type) ^ first_version ^ mix(second_type) ^ second_version;
            assert_eq!(
                super::slot(first_type, first_version, first_hash),
                super::slot(second_type, second_version, second_hash)
            );
            fill(first_type, first_version, "value", first_hash, Hit::Absent);
            assert_eq!(
                probe(second_type, second_version, "value", second_hash),
                None
            );
            let hit = Hit::At {
                mro_idx: 0,
                dict_idx: 0,
            };
            fill(second_type, second_version, "value", second_hash, hit);
            assert_eq!(
                probe(second_type, second_version, "value", second_hash),
                Some(hit)
            );
            // (Both stay, until a third key meets them.)
            assert_eq!(
                probe(first_type, first_version, "value", first_hash),
                Some(Hit::Absent)
            );
            fill(second_type, second_version, "third", second_hash, hit);
            assert_eq!(probe(first_type, first_version, "value", first_hash), None);
            assert_eq!(
                probe(second_type, second_version, "value", second_hash),
                Some(hit)
            );
        }

        #[test]
        fn unique_version_cache_entries_fit_in_thirty_two_bytes() {
            assert!(std::mem::size_of::<super::Entry>() <= 32);
        }

        #[test]
        fn colliding_names_do_not_share_positive_or_negative_hits() {
            let collision = 17;
            fill(123, 4, "missing", collision, Hit::Absent);
            assert_eq!(probe(123, 4, "missing", collision), Some(Hit::Absent));
            assert_eq!(probe(123, 4, "present", collision), None);
            let hit = Hit::At {
                mro_idx: 2,
                dict_idx: 3,
            };
            fill(123, 4, "present", collision, hit);
            assert_eq!(probe(123, 4, "present", collision), Some(hit));
            assert_eq!(probe(123, 4, "missing", collision), Some(Hit::Absent));
            assert_eq!(probe(123, 4, "absent", collision), None);
            assert_eq!(probe(123, 5, "present", collision), None);
        }
    }
}

/// A Python class.
///
/// The dict stores methods and class attributes — the same dict you
/// see as `cls.__dict__`. The MRO is precomputed at construction
/// time so attribute lookups are linear in the depth of inheritance.
/// How a class resolves one attribute name for the leaf burst's
/// instance-attribute paths, keyed by the *interned* name (see
/// [`AttrKey`]) and the class's attribute version. A small two-choice
/// cache per class: polymorphic sites (one receiver class per iteration)
/// find every class's answer here with no site cache at all. Storage is
/// allocated on the first fill, [`LEAF_ATTRS_SMALL`] entries at first and
/// [`LEAF_ATTRS_LARGE`] once two names compete for a full slot pair (most
/// classes answer only a few names); unused classes occupy only one
/// pointer.
///
/// With the GIL, entries are replaced where they lie. Where threads run
/// without it, a table never changes once it's the class's: a fill
/// publishes a changed copy, and the one before it lives on until no
/// thread can be reading it (see [`drop_old_tables`]). Either way, a
/// reference [`LeafAttrCache::get`] returns must not be held across a
/// [`LeafAttrCache::set`] or a safe point.
pub struct LeafAttrCache(std::sync::atomic::AtomicUsize);

/// The tables that [`LeafAttrCache::set_shared`] replaced.
static OLD_TABLES: parking_lot::Mutex<Vec<usize>> = parking_lot::Mutex::new(Vec::new());

/// How many old tables wait at most: classes that have to do with more
/// fills than that before the threads next stand still go without.
const MOST_OLD_TABLES: usize = 1024;

/// Free the replaced tables. No other thread runs Python code: the world
/// is stopped, or there is no other thread.
pub(crate) fn drop_old_tables() {
    let tables = std::mem::take(&mut *OLD_TABLES.lock());
    for t in tables {
        // SAFETY: no class has the table any longer, and no thread is
        // between two safe points, where one could be reading it.
        unsafe { LeafAttrCache::free_table(t) };
    }
}

/// At a safe point: [`drop_old_tables`], if there is no room for more.
pub(crate) fn drop_many_old_tables() {
    if OLD_TABLES.lock().len() >= MOST_OLD_TABLES {
        if let Some(_world) = crate::world::stop(crate::world::A_WHILE) {
            drop_old_tables();
        }
    }
}

/// [`LeafAttrCache`] fills (its misses) in the process, for the
/// `WEAVEPY_VM_STATS` report: a count that moves with nothing but the
/// program, since placement doesn't depend on layout (see [`AttrKey`]).
pub(crate) static LEAF_ATTR_FILLS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// The entries a class's first [`LeafAttrCache`] fill allocates.
const LEAF_ATTRS_SMALL: usize = 8;
/// The entries a [`LeafAttrCache`] grows to.
const LEAF_ATTRS_LARGE: usize = 32;
/// The tag bit of a [`LeafAttrCache`]'s table address that marks a
/// table of [`LEAF_ATTRS_SMALL`] entries (entries are word-aligned).
const LEAF_ATTRS_SMALL_TAG: usize = 1;

#[derive(Clone, Debug)]
pub struct LeafAttrEntry {
    /// The key's identity (see [`AttrKey`]); `0` = empty.
    pub name: usize,
    /// The key's placement hash (see [`AttrKey`]).
    pub hash: u32,
    pub ver: u64,
    pub kind: LeafAttrKind,
}

/// A [`LeafAttrCache`] key: the identity an entry is found by (an
/// interned name's address, or a small number naming one of the VM's own
/// keys, which no address is) and the hash that places it (the name's
/// `str` hash, or a fixed mix of the number). Placement never depends on
/// where the build put a static or the heap put a name, so which keys
/// share a slot doesn't move with unrelated code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttrKey {
    id: usize,
    hash: u32,
}

impl AttrKey {
    /// The key for the interned attribute name `name`.
    #[inline]
    pub fn name(name: &crate::shared_value::SharedStr) -> Self {
        let h = crate::shared_value::SharedStr::hash_cached(name) as u64;
        Self {
            id: crate::shared_value::SharedStr::as_ptr(name).cast::<u8>() as usize,
            hash: (h ^ (h >> 32)) as u32,
        }
    }

    /// The key for what a store to the attribute `name` calls.
    #[cfg(feature = "jit")]
    #[inline]
    pub(crate) fn store(name: &crate::shared_value::SharedStr) -> Self {
        let Self { id, hash } = Self::name(name);
        // (No name is at an odd address.)
        Self {
            id: id | 1,
            hash: hash ^ 0x5bd1_e995,
        }
    }

    /// The VM's own key `id` (one of [`vm_key`]'s).
    #[inline]
    pub const fn vm(id: u32) -> Self {
        Self {
            id: id as usize,
            hash: ((id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32) as u32,
        }
    }
}

/// The VM's own [`LeafAttrCache`] keys: answers a class caches under a key
/// no interned name has (a special method's function, whether a reflected
/// method is absent). Each is a small number (no address is one) and
/// distinct; the per-operator ones take a block each.
pub(crate) mod vm_key {
    pub(crate) const LEN: u32 = 1;
    pub(crate) const LEN_FAST: u32 = 2;
    pub(crate) const CALL_NATIVE: u32 = 3;
    pub(crate) const CALL: u32 = 4;
    pub(crate) const NATIVE_GETITEM: u32 = 5;
    pub(crate) const SETATTR: u32 = 6;
    pub(crate) const DELATTR: u32 = 7;
    pub(crate) const STR_FN: u32 = 8;
    pub(crate) const REPR_FN: u32 = 9;
    pub(crate) const LEN_FN: u32 = 10;
    pub(crate) const HASH: u32 = 11;
    pub(crate) const GETITEM: u32 = 12;
    pub(crate) const GETITEM_FN: u32 = 13;
    pub(crate) const SETITEM: u32 = 14;
    pub(crate) const NATIVE_SETITEM: u32 = 15;
    pub(crate) const CONTAINS: u32 = 16;
    pub(crate) const ITER: u32 = 17;
    pub(crate) const AWAIT: u32 = 18;
    pub(crate) const ABC_HOOK: u32 = 19;
    pub(crate) const ABC_CLASS: u32 = 20;
    pub(crate) const CHAINMAP_MAPS: u32 = 21;
    pub(crate) const NATIVE_GETITEM_ANY: u32 = 22;
    pub(crate) const EQ_FN: u32 = 23;
    pub(crate) const LT_FN: u32 = 24;
    pub(crate) const NEXT_FN: u32 = 25;
    pub(crate) const FORMAT_LACKS: u32 = 26;
    pub(crate) const ITER_FN: u32 = 27;
    pub(crate) const FLOAT_FN: u32 = 28;
    pub(crate) const INT_FN: u32 = 29;
    pub(crate) const SETITEM_LEAF: u32 = 30;
    pub(crate) const INSTANCECHECK_FN: u32 = 31;
    /// Per comparison (eight).
    pub(crate) const CMP: u32 = 32;
    /// Per binary operator (sixteen each): its method, and whether the
    /// in-place method is absent. (64 to 79 held whether the reflected
    /// method was absent, which nothing asks any more.)
    pub(crate) const BINOP: u32 = 48;
    pub(crate) const IBINOP: u32 = 80;
    /// Whether `__len__` / `__contains__` is a built-in base's own over the
    /// instance's native payload.
    pub(crate) const NATIVE_LEN: u32 = 96;
    pub(crate) const NATIVE_CONTAINS: u32 = 97;
    pub(crate) const SUBCLASSCHECK_FN: u32 = 98;
    /// Whether a metaclass's `__subclasscheck__` / `__instancecheck__`
    /// is `type`'s own.
    pub(crate) const TYPE_SUBCLASSCHECK: u32 = 99;
    pub(crate) const TYPE_INSTANCECHECK: u32 = 100;
    /// A class's native `__next__` that runs no Python code.
    pub(crate) const NEXT_NATIVE: u32 = 101;
    /// Whether nothing on the MRO supplies `__str__`.
    pub(crate) const STR_ABSENT: u32 = 102;
    /// A class's Python `__anext__`, for compiled `async for` loops' direct
    /// awaits.
    pub(crate) const ANEXT_FN: u32 = 103;
    /// Per comparison (eight): whether the class's method for it is
    /// `object`'s own.
    pub(crate) const CMP_OBJECT: u32 = 104;
    /// The native `__len__` / `__next__` a class resolves (any owner), for
    /// the leaf calls of an instance's dunder.
    pub(crate) const LEAF_LEN: u32 = 112;
    pub(crate) const LEAF_NEXT: u32 = 113;
    /// The leaf half of the native `__getitem__` a plain Python class
    /// resolves (the `array` class's), for compiled subscripts.
    pub(crate) const GETITEM_LEAF: u32 = 114;
    /// Likewise its `__add__` (an `array`'s concatenation).
    pub(crate) const ADD_LEAF: u32 = 115;
    /// A class's own Python `__setattr__`, for the inline stores.
    pub(crate) const SETATTR_FN: u32 = 116;
    /// Its native `__setattr__` (a `threading.local`'s hook).
    pub(crate) const SETATTR_NATIVE: u32 = 117;
    /// The leaf half of a class's native `__call__` (an `itemgetter`'s),
    /// for callbacks that call its instances (`map`, a sort's key).
    pub(crate) const CALL_LEAF: u32 = 118;
    /// A logger class's `isEnabledFor`, for the native log methods.
    pub(crate) const LOG_ENABLED_FOR: u32 = 119;
    /// Its native `__str__` that runs no Python code of its own (an
    /// exception's), called with the instance, no bound method built.
    pub(crate) const STR_NATIVE: u32 = 120;
    /// Its native `__repr__` likewise (an exception's, `object`'s).
    pub(crate) const REPR_NATIVE: u32 = 121;
    /// A class's Python `__aiter__`, for compiled `async for` loops.
    pub(crate) const AITER_FN: u32 = 122;
    /// A class's Python `__del__`, for the finalizer's direct call.
    pub(crate) const DEL_FN: u32 = 123;
    /// The leaf half of a native `__getitem__` a Python class holds for
    /// instances that carry a payload (a `decimal` signal mapping's).
    pub(crate) const GETITEM_OWN_LEAF: u32 = 124;
    /// A class's native `__contains__` (a weak table's), for its
    /// registered fast half in membership tests.
    pub(crate) const CONTAINS_NATIVE: u32 = 125;
    /// Per binary operator (sixteen), then per comparison (eight):
    /// whether an `int` or `float` subclass takes the operator's methods
    /// (forward and reflected, and no in-place one) from its built-in
    /// base unchanged.
    pub(crate) const NUM_BINOP: u32 = 128;
    pub(crate) const NUM_CMP: u32 = 144;
    /// Whether nothing on the MRO supplies `__length_hint__` / `__len__`
    /// (a container built from an instance probes both).
    pub(crate) const LENGTH_HINT_ABSENT: u32 = 152;
    pub(crate) const LEN_ABSENT: u32 = 153;
    /// A class's Python `__getattr__` hook, for the frameless hook calls.
    pub(crate) const GETATTR_FN: u32 = 154;
    /// Its Python `__format__`, for frameless `format(obj, spec)` calls.
    pub(crate) const FORMAT_FN: u32 = 155;
    /// Its Python `__bool__`, for compiled truth tests' direct calls.
    pub(crate) const BOOL_FN: u32 = 156;
    /// Its Python `__delitem__`, for compiled deletions' direct calls.
    pub(crate) const DELITEM_FN: u32 = 157;
    /// A data descriptor's Python `__set__`, for compiled stores' direct
    /// calls.
    pub(crate) const SET_FN: u32 = 158;
    /// A descriptor's Python `__get__`, for `getattr`'s calls of one.
    pub(crate) const GET_FN: u32 = 159;
    /// A class's Python in-place operator methods (`__iadd__`, …), one per
    /// `BinOpKind` from here, for compiled augmented assignments' direct
    /// calls (`IBINOP`'s keys cache whether the class lacks one).
    pub(crate) const IBINOP_FN: u32 = 160;
    /// A class's Python unary operator methods (`__pos__`, `__neg__`, and
    /// at `+ 3` `__invert__`), by `UnaryKind`, for compiled unary
    /// operators' direct calls.
    pub(crate) const UNARY_FN: u32 = 176;
    /// A class's Python `__abs__`, for compiled `abs(obj)`'s direct call
    /// (past `UNARY_FN`'s three).
    pub(crate) const ABS_FN: u32 = 180;
    /// A class's Python reflected binary methods (`__radd__`, ...), by
    /// `BinOpKind` from here (sixteen), for compiled `n <op> obj` of a
    /// plain number (apart from `RBINOP`'s absence verdicts).
    pub(crate) const RBINOP_FN: u32 = 184;
    /// A class's Python `__index__` (past `RBINOP_FN`'s sixteen), for an
    /// instance used as an index (`xs[obj]`, `range(obj)`).
    pub(crate) const INDEX_FN: u32 = 200;
    /// A class's Python `__round__`, for `round(obj)`.
    pub(crate) const ROUND_FN: u32 = 201;
    /// The leaf halves of a natively served class's `__pos__`, `__neg__`,
    /// `__abs__`, `__round__` and `__divmod__` (a `Decimal`'s, a
    /// `timedelta`'s), in that order from here, for the operators and
    /// builtins that call them.
    pub(crate) const NATIVE_NUM_LEAF: u32 = 202;
    /// The leaf half of a class's built-in `__delitem__` (an
    /// `OrderedDict`'s), as [`SETITEM_LEAF`] caches `__setitem__`'s.
    pub(crate) const DELITEM_LEAF: u32 = 208;
    /// Whether nothing on the MRO supplies `__next__` (`iter(obj)`'s
    /// result check).
    pub(crate) const NEXT_ABSENT: u32 = 209;
    /// Whether nothing on the MRO supplies `__repr__` (`str(obj)`'s and
    /// `repr(obj)`'s default text, see `Interpreter::default_object_text`).
    pub(crate) const REPR_ABSENT: u32 = 210;
    /// Whether nothing on the MRO supplies `__contains__` (`x in obj`
    /// then iterates `obj`).
    pub(crate) const CONTAINS_ABSENT: u32 = 211;
    /// Set when the class's `__iter__` has a wrapper's shape (`return
    /// iter(self.name)`, see `Interpreter::wrapped_sequence`); the answer
    /// "no" is in `TypeObject::wrap_no`.
    pub(crate) const WRAP_ITER: u32 = 212;
    /// `list`'s own `__iadd__`, under a `list` subclass that keeps it.
    pub(crate) const LIST_IADD: u32 = 213;
    /// Likewise the leaf halves of `__mul__`, `__rmul__` and `__iadd__`.
    pub(crate) const MUL_LEAF: u32 = 214;
    pub(crate) const RMUL_LEAF: u32 = 215;
    pub(crate) const IADD_LEAF: u32 = 216;
    /// The native special methods an extension type's class resolves (its
    /// C slots' shims), for `Interpreter::ext_slot`: per binary operator
    /// (sixteen each) the forward, reflected and in-place method, per
    /// comparison (eight), then one each.
    pub(crate) const EXT_BINOP: u32 = 224;
    pub(crate) const EXT_RBINOP: u32 = 240;
    pub(crate) const EXT_IBINOP: u32 = 256;
    pub(crate) const EXT_CMP: u32 = 272;
    pub(crate) const EXT_UNARY: u32 = 280;
    pub(crate) const EXT_GETITEM: u32 = 284;
    pub(crate) const EXT_SETITEM: u32 = 285;
    pub(crate) const EXT_NEXT: u32 = 286;
    pub(crate) const EXT_BOOL: u32 = 287;
    pub(crate) const EXT_NO_BOOL: u32 = 288;
    pub(crate) const EXT_FLOAT: u32 = 289;
    /// Per `ExtOne`, from here.
    pub(crate) const EXT_ONE: u32 = 290;
    pub(crate) const EXT_INT: u32 = 298;
    pub(crate) const EXT_STR: u32 = 299;
    pub(crate) const EXT_CALL: u32 = 300;
    /// The item at an index of an extension type's sequence (see
    /// `Interpreter::ext_item_direct`).
    pub(crate) const EXT_ITEM: u32 = 301;
    /// An extension type's own attribute read.
    pub(crate) const EXT_GETATTR: u32 = 302;
    /// An extension type's own attribute store.
    pub(crate) const EXT_SETATTR: u32 = 303;
    /// Those that only C asks for: see [`super::CSlot`].
    pub(crate) const EXT_CONTAINS: u32 = 304;
    pub(crate) const EXT_LEN: u32 = 305;
    pub(crate) const EXT_ITER: u32 = 306;
    pub(crate) const EXT_HASH: u32 = 307;
    pub(crate) const EXT_REPR: u32 = 308;
    pub(crate) const EXT_INDEX: u32 = 309;
    pub(crate) const EXT_ABS: u32 = 310;
}

/// A special method that C code asks an object for, by the C slot of its
/// type: see `Interpreter::c_slot_is`.
#[derive(Clone, Copy, Debug)]
pub enum CSlot {
    GetItem,
    SetItem,
    Contains,
    Len,
    Iter,
    Hash,
    Bool,
    Str,
    Repr,
    Float,
    Int,
    Index,
    Abs,
    /// `-`, `+`, or `~`.
    Unary(weavepy_compiler::UnaryKind),
    /// A binary operator's, whose left operand the object is.
    Binary(weavepy_compiler::BinOpKind),
}

impl CSlot {
    #[inline(always)]
    pub(crate) fn key(self) -> u32 {
        match self {
            Self::GetItem => vm_key::EXT_GETITEM,
            Self::SetItem => vm_key::EXT_SETITEM,
            Self::Contains => vm_key::EXT_CONTAINS,
            Self::Len => vm_key::EXT_LEN,
            Self::Iter => vm_key::EXT_ITER,
            Self::Hash => vm_key::EXT_HASH,
            Self::Bool => vm_key::EXT_BOOL,
            Self::Str => vm_key::EXT_STR,
            Self::Repr => vm_key::EXT_REPR,
            Self::Float => vm_key::EXT_FLOAT,
            Self::Int => vm_key::EXT_INT,
            Self::Index => vm_key::EXT_INDEX,
            Self::Abs => vm_key::EXT_ABS,
            Self::Unary(op) => vm_key::EXT_UNARY + op as u32,
            Self::Binary(op) => vm_key::EXT_BINOP + op as u32,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::GetItem => "__getitem__",
            Self::SetItem => "__setitem__",
            Self::Contains => "__contains__",
            Self::Len => "__len__",
            Self::Iter => "__iter__",
            Self::Hash => "__hash__",
            Self::Bool => "__bool__",
            Self::Str => "__str__",
            Self::Repr => "__repr__",
            Self::Float => "__float__",
            Self::Int => "__int__",
            Self::Index => "__index__",
            Self::Abs => "__abs__",
            Self::Unary(op) => match op {
                weavepy_compiler::UnaryKind::Pos => "__pos__",
                weavepy_compiler::UnaryKind::Neg => "__neg__",
                weavepy_compiler::UnaryKind::Not => "__bool__",
                weavepy_compiler::UnaryKind::Invert => "__invert__",
            },
            Self::Binary(op) => crate::binop_dunders(op).0,
        }
    }
}

/// A builtin type's pure constructor (see [`TypeObject::pure_new`]).
pub type PureNew = fn(&Rc<TypeObject>, &[Object]) -> Option<Object>;

/// The cached answer (see [`LeafAttrCache`]).
#[derive(Clone, Debug)]
pub enum LeafAttrKind {
    /// Not on the class MRO: instances resolve it from their own dict.
    InstanceOnly,
    /// A plain function on the MRO (a non-data descriptor: the instance
    /// dict still wins when it has the name).
    Method(crate::sync::Weak<crate::object::PyFunction>),
    /// A static method's function: read through a class or an instance,
    /// it is the function itself, never bound.
    StaticFn(crate::sync::Weak<crate::object::PyFunction>),
    /// A class method's function: read through the class, it binds the
    /// class.
    ClassFn(crate::sync::Weak<crate::object::PyFunction>),
    /// A native method on the MRO that binds the instance as its first
    /// argument (a non-data descriptor: the instance dict still wins).
    BuiltinMethod(crate::sync::Rc<crate::object::BuiltinFn>),
    /// A plain scalar/string class value (instance dict still wins).
    Value(Object),
    /// A plain (non-descriptor) instance stored on the class, held
    /// weakly: the cache must not add an edge the collector cannot see.
    /// With its own class's attribute version when it was found to have
    /// no `__get__`: the entry stands while that does (adding one moves
    /// it, and reassigning the instance's `__class__` gives it another).
    ValueInstance(crate::sync::Weak<PyInstance>, u64),
    /// A class stored on the class, likewise held weakly.
    ValueType(crate::sync::Weak<TypeObject>),
    /// A dict stored on the class (`Enum._member_map_`), likewise.
    ValueDict(crate::sync::Weak<crate::sync::RefCell<crate::object::DictData>>),
    /// A list stored on the class (`Enum._member_names_`), likewise.
    ValueList(crate::sync::Weak<crate::sync::RefCell<Vec<Object>>>),
    /// A module stored on the class (`PurePath.parser`), likewise.
    ValueModule(crate::sync::Weak<crate::object::PyModule>),
    /// A tuple, `bytes`, big int, frozenset or set stored on the class (an
    /// AST node class's `_fields`): a value no access binds, named by the
    /// MRO class and dict entry that hold it at this version rather than
    /// by a reference, and read from there at each hit.
    ValueAt { mro_idx: u32, dict_idx: u32 },
    /// A `property` on the MRO (a data descriptor: it wins over the
    /// instance dict); its getter is read at access time.
    Property(crate::sync::Weak<crate::object::PyProperty>),
    /// A named tuple field: a `_tuplegetter` (a data descriptor) on the
    /// MRO, reading this index of the instance's tuple (the descriptor's
    /// index is fixed for its life).
    TupleField(u32),
    /// An instance of a Python descriptor class (a plain-function
    /// `__get__`) on the MRO, whose read calls its `__get__`: a data
    /// descriptor (`__set__` or `__delete__` too, `data`) wins over the
    /// instance dict, any other yields to the instance's own entry. Valid
    /// while its class's attribute version is `dver`; both held weakly.
    DataDescr {
        descr: crate::sync::Weak<PyInstance>,
        get: crate::sync::Weak<crate::object::PyFunction>,
        dver: u64,
        data: bool,
    },
    /// A built-in base's own special method with a registered leaf half
    /// (see `leaf_builtins::register_fast`): the half, which runs no Python
    /// code.
    LeafFast(crate::leaf_builtins::Fast),
    /// A special method of an extension's type that its C slot answers for.
    ExtSlot(ExtDirect),
    /// An extension's function object on the MRO that a call may pass the
    /// instance (see [`TypeObject::c_method_descr`]; a non-data descriptor:
    /// the instance dict still wins), by the place of its entry.
    ExtMethod { mro_idx: u32, dict_idx: u32 },
    /// Anything else: the full path decides.
    Other,
}

impl LeafAttrCache {
    pub fn new() -> Self {
        Self(std::sync::atomic::AtomicUsize::new(0))
    }

    /// The class's table, tagged, or `0`. (What's read of it is reached
    /// through the address, so a relaxed load sees it as published.)
    #[inline(always)]
    fn tagged(&self) -> usize {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn put(&self, t: usize) -> usize {
        self.0.swap(t, std::sync::atomic::Ordering::Release)
    }

    /// The table, if one was allocated.
    #[cfg(test)]
    fn table(&self) -> Option<&[LeafAttrEntry]> {
        let t = self.tagged();
        if t == 0 {
            return None;
        }
        let len = if t & LEAF_ATTRS_SMALL_TAG != 0 {
            LEAF_ATTRS_SMALL
        } else {
            LEAF_ATTRS_LARGE
        };
        // SAFETY: a nonzero address (tag removed) is a live table of `len`
        // entries; GIL-serialized, and no `&mut` escapes `set`.
        Some(unsafe {
            std::slice::from_raw_parts((t & !LEAF_ATTRS_SMALL_TAG) as *const LeafAttrEntry, len)
        })
    }

    /// The table for writing, allocated (small) on first use.
    #[allow(clippy::mut_from_ref)]
    fn table_mut(&self) -> &mut [LeafAttrEntry] {
        if self.tagged() == 0 {
            let t: Box<[LeafAttrEntry; LEAF_ATTRS_SMALL]> =
                Box::new(std::array::from_fn(|_| LeafAttrEntry::EMPTY));
            self.put(Box::into_raw(t) as usize | LEAF_ATTRS_SMALL_TAG);
        }
        let t = self.tagged();
        let len = if t & LEAF_ATTRS_SMALL_TAG != 0 {
            LEAF_ATTRS_SMALL
        } else {
            LEAF_ATTRS_LARGE
        };
        // SAFETY: as `table`; the exclusive reference lives only for the
        // caller's update.
        unsafe {
            std::slice::from_raw_parts_mut((t & !LEAF_ATTRS_SMALL_TAG) as *mut LeafAttrEntry, len)
        }
    }

    /// Release the table, leaving none.
    fn free(&self) {
        // SAFETY: no longer the class's, and no one is reading it.
        unsafe { Self::free_table(self.put(0)) };
    }

    /// Free the tagged table `t`, if it's one.
    ///
    /// # Safety
    ///
    /// Nothing else has the table or reads it.
    unsafe fn free_table(t: usize) {
        if t == 0 {
            return;
        }
        let p = t & !LEAF_ATTRS_SMALL_TAG;
        // SAFETY: the table was allocated as this boxed array (see
        // `table_mut` and `grow`) and is no longer reachable.
        unsafe {
            if t & LEAF_ATTRS_SMALL_TAG != 0 {
                drop(Box::from_raw(p as *mut [LeafAttrEntry; LEAF_ATTRS_SMALL]));
            } else {
                drop(Box::from_raw(p as *mut [LeafAttrEntry; LEAF_ATTRS_LARGE]));
            }
        }
    }

    /// Move a small table's entries into a large one.
    #[cold]
    fn grow(&self) {
        let mut large: Box<[LeafAttrEntry; LEAF_ATTRS_LARGE]> =
            Box::new(std::array::from_fn(|_| LeafAttrEntry::EMPTY));
        for e in self.table_mut() {
            let e = std::mem::replace(e, LeafAttrEntry::EMPTY);
            if e.name == 0 {
                continue;
            }
            let (i, j) = (Self::index(e.hash), Self::alt(e.hash));
            let k = if large[i].name == 0 { i } else { j };
            if large[k].name == 0 {
                large[k] = e;
            }
        }
        self.free();
        self.put(Box::into_raw(large) as usize);
    }

    /// The first slot a key with placement hash `hash` may live in.
    #[inline]
    fn index(hash: u32) -> usize {
        hash as usize & 31
    }

    /// The second slot a key may live in (two-choice placement: two keys
    /// sharing their first slot, used alternately, would otherwise evict
    /// each other on every lookup).
    #[inline]
    fn alt(hash: u32) -> usize {
        Self::index(hash) ^ (1 + ((hash as usize >> 5) & 15))
    }

    /// The cached kind for `key` under `ver`, if present.
    #[inline]
    pub fn get(&self, key: AttrKey, ver: u64) -> Option<&LeafAttrKind> {
        let t = self.tagged();
        if t == 0 {
            return None;
        }
        // (Both table lengths are powers of two.)
        let mask = if t & LEAF_ATTRS_SMALL_TAG != 0 {
            LEAF_ATTRS_SMALL - 1
        } else {
            LEAF_ATTRS_LARGE - 1
        };
        let base = (t & !LEAF_ATTRS_SMALL_TAG) as *const LeafAttrEntry;
        // SAFETY: a nonzero address (tag removed) is a live table of
        // `mask + 1` entries, indexed below within the mask; GIL-serialized,
        // and no `&mut` escapes `set`.
        let e = unsafe { &*base.add(Self::index(key.hash) & mask) };
        if e.name == key.id && e.ver == ver {
            return Some(&e.kind);
        }
        // SAFETY: as above.
        let e = unsafe { &*base.add(Self::alt(key.hash) & mask) };
        (e.name == key.id && e.ver == ver).then_some(&e.kind)
    }

    #[inline]
    pub fn set(&self, key: AttrKey, ver: u64, kind: LeafAttrKind) {
        // (A heuristic count, for the `WEAVEPY_VM_STATS` report: a plain
        // load and store, not a read-modify-write.)
        use std::sync::atomic::Ordering::Relaxed;
        LEAF_ATTR_FILLS.store(LEAF_ATTR_FILLS.load(Relaxed).wrapping_add(1), Relaxed);
        if crate::gil::free_threading_enabled() {
            self.set_shared(key, ver, kind);
            return;
        }
        // The first slot unless it holds another key that is still
        // current; then the second, unless that one is too (evict the
        // first, or grow a small table instead).
        let busy = |e: &LeafAttrEntry| e.name != 0 && e.name != key.id && e.ver == ver;
        let mut t = self.table_mut();
        let mut mask = t.len() - 1;
        let (i, j) = (Self::index(key.hash), Self::alt(key.hash));
        if t.len() == LEAF_ATTRS_SMALL && busy(&t[i & mask]) && busy(&t[j & mask]) {
            self.grow();
            t = self.table_mut();
            mask = t.len() - 1;
        }
        let (i, j) = (i & mask, j & mask);
        let k = if !busy(&t[i]) || busy(&t[j]) { i } else { j };
        t[k] = LeafAttrEntry {
            name: key.id,
            hash: key.hash,
            ver,
            kind,
        };
    }

    /// [`Self::set`] beside threads that may be reading the table: a copy
    /// with the entry in it takes its place.
    #[cold]
    #[inline(never)]
    fn set_shared(&self, key: AttrKey, ver: u64, kind: LeafAttrKind) {
        // (One fill at a time.)
        let mut old = OLD_TABLES.lock();
        if old.len() >= MOST_OLD_TABLES {
            crate::hot_gates::set(crate::hot_gates::GC_DUE);
            return;
        }
        let t = self.tagged();
        let now: &[LeafAttrEntry] = if t == 0 {
            &[]
        } else {
            let len = if t & LEAF_ATTRS_SMALL_TAG != 0 {
                LEAF_ATTRS_SMALL
            } else {
                LEAF_ATTRS_LARGE
            };
            // SAFETY: a live table of `len` entries, which nothing writes
            // and only a fill, of which this is the one, replaces.
            unsafe {
                std::slice::from_raw_parts((t & !LEAF_ATTRS_SMALL_TAG) as *const LeafAttrEntry, len)
            }
        };
        let busy = |e: &LeafAttrEntry| e.name != 0 && e.name != key.id && e.ver == ver;
        let (i, j) = (Self::index(key.hash), Self::alt(key.hash));
        let full = |t: &[LeafAttrEntry]| busy(&t[i & (t.len() - 1)]) && busy(&t[j & (t.len() - 1)]);
        let len = match now.len() {
            0 => LEAF_ATTRS_SMALL,
            LEAF_ATTRS_SMALL if full(now) => LEAF_ATTRS_LARGE,
            n => n,
        };
        let mut next = vec![LeafAttrEntry::EMPTY; len];
        if len == now.len() {
            next.clone_from_slice(now);
        } else {
            for e in now.iter().filter(|e| e.name != 0) {
                let (i, j) = (Self::index(e.hash), Self::alt(e.hash));
                let k = if next[i & (len - 1)].name == 0 { i } else { j } & (len - 1);
                if next[k].name == 0 {
                    next[k] = e.clone();
                }
            }
        }
        // (A table that would have to let go of a current entry stays: two
        // names that took turns would copy it at every look.)
        if full(&next) {
            return;
        }
        let (i, j) = (i & (len - 1), j & (len - 1));
        let k = if busy(&next[i]) { j } else { i };
        next[k] = LeafAttrEntry {
            name: key.id,
            hash: key.hash,
            ver,
            kind,
        };
        let tag = if len == LEAF_ATTRS_SMALL {
            LEAF_ATTRS_SMALL_TAG
        } else {
            0
        };
        let at = Box::into_raw(next.into_boxed_slice()).cast::<LeafAttrEntry>();
        let was = self.put(at as usize | tag);
        if was != 0 {
            old.push(was);
        }
    }
}

impl LeafAttrEntry {
    const EMPTY: LeafAttrEntry = LeafAttrEntry {
        name: 0,
        hash: 0,
        ver: 0,
        kind: LeafAttrKind::Other,
    };
}

impl Drop for LeafAttrCache {
    fn drop(&mut self) {
        self.free();
    }
}

impl Default for LeafAttrCache {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for LeafAttrCache {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for LeafAttrCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LeafAttrCache")
    }
}

#[cfg(test)]
mod leaf_attr_cache_tests {
    use super::{AttrKey, LeafAttrCache, LeafAttrKind, LEAF_ATTRS_LARGE, LEAF_ATTRS_SMALL};
    use crate::object::Object;
    use crate::shared_value::SharedStr;

    /// A VM key numbered `n` (any number serves as a key here).
    fn key(n: u32) -> AttrKey {
        AttrKey::vm(n)
    }

    fn index(k: AttrKey) -> usize {
        LeafAttrCache::index(k.hash)
    }

    fn alt(k: AttrKey) -> usize {
        LeafAttrCache::alt(k.hash)
    }

    #[test]
    fn small_table_grows_when_names_compete_and_keeps_values() {
        let cache = LeafAttrCache::new();
        let text = SharedStr::from("moved value");
        let first = key(16);
        cache.set(first, 1, LeafAttrKind::Value(Object::Str(text.clone())));
        assert_eq!(cache.table().map(<[_]>::len), Some(LEAF_ATTRS_SMALL));
        // Two keys sharing `first`'s slot pair in the small table, but
        // neither of its slot in the large one.
        let small = |k: AttrKey| (index(k) % LEAF_ATTRS_SMALL, alt(k) % LEAF_ATTRS_SMALL);
        let home = index(first);
        let rivals: Vec<AttrKey> = (17..1_000_000)
            .map(key)
            .filter(|&k| small(k) == small(first) && index(k) != home && alt(k) != home)
            .take(2)
            .collect();
        cache.set(rivals[0], 1, LeafAttrKind::InstanceOnly);
        assert_eq!(cache.table().map(<[_]>::len), Some(LEAF_ATTRS_SMALL));
        cache.set(rivals[1], 1, LeafAttrKind::InstanceOnly);
        assert_eq!(cache.table().map(<[_]>::len), Some(LEAF_ATTRS_LARGE));
        assert!(matches!(
            cache.get(first, 1),
            Some(LeafAttrKind::Value(Object::Str(value))) if SharedStr::ptr_eq(value, &text)
        ));
        assert!(matches!(
            cache.get(rivals[1], 1),
            Some(LeafAttrKind::InstanceOnly)
        ));
        assert_eq!(SharedStr::strong_count(&text), 2);
        drop(cache);
        assert_eq!(SharedStr::strong_count(&text), 1);
    }

    #[test]
    fn cold_cache_and_its_clone_do_not_allocate_entries() {
        let cache = LeafAttrCache::new();
        assert_eq!(std::mem::size_of_val(&cache), std::mem::size_of::<usize>());
        assert!(cache.get(key(16), 1).is_none());
        assert!(cache.table().is_none());
        cache.set(key(16), 1, LeafAttrKind::InstanceOnly);
        let other = cache.clone();
        assert!(other.get(key(16), 1).is_none());
        assert!(other.table().is_none());
    }

    #[test]
    fn warm_cache_preserves_versions_collisions_and_value_ownership() {
        let cache = LeafAttrCache::new();
        let name = key(16);
        let collision = (17..100_000)
            .map(key)
            .find(|&other| index(other) == index(name))
            .unwrap();
        let text = SharedStr::from("cached value");
        cache.set(name, 1, LeafAttrKind::Value(Object::Str(text.clone())));
        cache.set(collision, 1, LeafAttrKind::InstanceOnly);
        assert!(
            matches!(cache.get(name, 1), Some(LeafAttrKind::Value(Object::Str(value))) if SharedStr::ptr_eq(value, &text))
        );
        assert!(matches!(
            cache.get(collision, 1),
            Some(LeafAttrKind::InstanceOnly)
        ));
        assert!(cache.get(name, 2).is_none());
        assert_eq!(SharedStr::strong_count(&text), 2);
        cache.set(name, 2, LeafAttrKind::Other);
        assert_eq!(SharedStr::strong_count(&text), 1);
        assert!(cache.get(name, 1).is_none());
        assert!(matches!(cache.get(name, 2), Some(LeafAttrKind::Other)));
        cache.set(name, 2, LeafAttrKind::Value(Object::Str(text.clone())));
        drop(cache);
        assert_eq!(SharedStr::strong_count(&text), 1);
    }

    #[test]
    fn a_name_is_placed_by_its_hash_not_its_address() {
        // Two distinct objects with the same text: the same placement,
        // different identities.
        let (a, b) = (SharedStr::from("placed"), SharedStr::from("placed"));
        let (ka, kb) = (AttrKey::name(&a), AttrKey::name(&b));
        assert_eq!(ka.hash, kb.hash);
        assert_ne!(ka, kb);
        let cache = LeafAttrCache::new();
        cache.set(ka, 1, LeafAttrKind::InstanceOnly);
        assert!(cache.get(kb, 1).is_none());
        assert!(matches!(cache.get(ka, 1), Some(LeafAttrKind::InstanceOnly)));
    }
}

pub struct TypeObject {
    pub name: String,
    /// PEP 3155 `__qualname__`. CPython's `type_new` *pops* the
    /// compiler-stored `__qualname__` out of the class namespace into
    /// `tp_qualname` (it is not visible in `cls.__dict__`); mirrored
    /// here. `None` falls back to `name` (dynamic `type(...)` classes).
    pub qualname: RefCell<Option<String>>,
    /// Direct bases. Mutable because CPython supports `cls.__bases__ = …`
    /// assignment (with layout/MRO validation and subclass re-resolution).
    pub bases: RefCell<Vec<Rc<TypeObject>>>,
    pub mro: RefCell<Vec<Rc<TypeObject>>>,
    pub dict: Rc<RefCell<DictData>>,
    pub flags: TypeFlags,
    /// The class's *class* — i.e. its metaclass. Defaults to `type`
    /// (set by the constructor builders). User-defined classes pick
    /// up a custom metaclass either via the `metaclass=` keyword or
    /// by inheriting the highest-priority metaclass of their bases.
    /// Wrapped in a `RefCell` so the [`crate::builtin_types`] startup
    /// path can self-reference (`type.__class__ is type`) by patching
    /// the slot after construction.
    pub metaclass: RefCell<Option<Rc<TypeObject>>>,
    /// Explicit `__slots__` declarations, in declaration order.
    /// Empty when the class does not use slots. Used at class
    /// creation to install [`crate::object::SlotDescriptor`]s, and at
    /// attribute-set time to enforce slot-only access on classes
    /// whose entire MRO declares slots.
    pub slot_names: RefCell<Vec<String>>,
    /// `True` when the class body *declared* `__slots__` (even an empty
    /// one). Distinguishes `__slots__ = []` (no `__weakref__` support
    /// contributed) from a plain class (which contributes both
    /// `__dict__` and `__weakref__`), mirroring CPython's tp_weaklistoffset
    /// computation.
    pub declares_slots: Cell<bool>,
    /// `True` for slot-using classes whose MRO carries `__slots__`
    /// every step of the way (so the instance has no implicit
    /// `__dict__`). Set when the user neither omits `__slots__` from
    /// any base nor lists `"__dict__"` in slots.
    pub forbids_dict: bool,
    /// Direct subclasses of this type, tracked as *weak* references so
    /// the parent→child edge doesn't form an uncollectable `Rc` cycle
    /// with the strong child→parent `bases` edge. Mirrors CPython's
    /// `tp_subclasses`; surfaced by `type.__subclasses__()` and used by
    /// the ABC virtual-subclass machinery.
    pub subclasses: RefCell<Vec<Weak<TypeObject>>>,
    /// Cached classification of this type's `__getattribute__` slot, so the
    /// hot attribute path can skip an MRO walk: `0` = not yet computed,
    /// `1` = default (`object.__getattribute__`), `2` = a user override.
    /// Invalidated (reset to `0`) for the type and its subclasses whenever
    /// `__getattribute__` is assigned to / deleted from a type's dict.
    pub getattribute_kind: Cell<u8>,
    /// Cached classification of this type's `__setattr__` slot, same
    /// protocol as [`Self::getattribute_kind`]: `0` = not yet computed,
    /// `1` = default (`object.__setattr__`), `2` = a user override.
    /// Consulted on every instance attribute store — the default routes
    /// straight to the generic setter instead of a full builtin call
    /// dispatch. Invalidated alongside `getattribute_kind` (same walk)
    /// and on `__setattr__` assignment / deletion / MRO changes.
    pub setattr_kind: Cell<u8>,
    /// Cached MRO-membership answers for the hot "is this a subclass of
    /// `super` / of `type`?" questions (RFC 0077 WS4), as a bitset:
    /// `1` = super answer known, `2` = is a `super` subclass, `4` = type
    /// answer known, `8` = is a `type` subclass. The generic instance
    /// attribute load consults the first to skip the three super-proxy
    /// dict probes (`__self_class__`/`__self__`/`__thisclass__`, each a
    /// siphash) on ordinary instances; `instantiate` consults the second
    /// on every constructor call. Reset by [`Self::bump_attr_version`],
    /// which every MRO reshaping runs.
    pub mro_kind: std::sync::atomic::AtomicU8,
    /// Attribute-resolution version, WeavePy's analogue of CPython's
    /// `tp_version_tag`: bumped (for the type and every transitive
    /// subclass) whenever the class dict or MRO changes in a way that can
    /// alter attribute resolution — a class attribute set/delete or a
    /// `__bases__` reshaping. LOAD_ATTR/STORE_ATTR inline caches embed
    /// the value observed at specialisation time and deopt on mismatch,
    /// so installing e.g. a `property` over a name that instances carry
    /// in `__dict__` is seen by already-specialised call sites. Also keys
    /// the per-thread [`type_cache`] (RFC 0077 WS4).
    pub attr_version: SeenVersion,
    /// How many times (it stops at 255) a store that replaced one plain
    /// data value with another had to move [`Self::attr_version`],
    /// something having seen it: see [`Self::plain_values_move`].
    pub value_moves: std::sync::atomic::AtomicU8,
    /// The version [`Self::attr_version`] last moved from (`0` before
    /// its first move): a dead one, which a site that still holds it
    /// need not keep beside the class's new one.
    pub last_version: std::sync::atomic::AtomicU64,
    /// The count of seen changes (see `SEEN_CHANGES`) at which no live
    /// subclass's version was seen (`0`, never checked).
    subclasses_unseen_at: std::sync::atomic::AtomicU64,
    /// The version of where the class's names resolve: it moves with
    /// [`Self::attr_version`] except when a store only replaces the value
    /// of an entry the class already has
    /// ([`Self::bump_attr_version_values`]), which changes no name's place
    /// on the MRO. The MRO lookup cache, which holds places and not
    /// values, is keyed by it.
    pub shape_version: AttrVersion,
    /// The version of what the class's names bind: it moves with
    /// [`Self::attr_version`] except when a store replaces one plain data
    /// value (a number, a string, an exact container) under a plain name
    /// with another of the same kind
    /// ([`Self::bump_attr_version_inert`]). No access binds such a value
    /// or asks it for `__get__`, so what remembers only functions,
    /// descriptors, dunder entries, the kind of a plain value or an
    /// instance's layout (never such a value itself) may be keyed by it:
    /// the verdict memos ([`Self::memo_verdict`]) are.
    pub bind_version: AttrVersion,
    /// Whether instances of the class (a list, tuple, `str` or `bytes`
    /// subclass) compare as their payloads do, for
    /// `Interpreter::plain_cmp_payload`: [`Self::bind_version`] shifted
    /// left one, the verdict in the low bit; `0` before the first
    /// question. (One word read at each comparison of two named tuples,
    /// where the verdict memo's probe cost some sixty instructions.)
    pub seq_cmp_plain: Cell<u64>,
    /// The attribute version under which the class was found not to be
    /// a sequence wrapper (see `Interpreter::wrapped_sequence`); `0`
    /// before the first question. (One word read for each instance handed
    /// to a builtin, where the verdict memo's probe cost some fifty
    /// instructions.)
    pub wrap_no: Cell<u64>,
    /// The leaf burst's per-class attribute-kind cache (see
    /// [`LeafAttrCache`]).
    pub leaf_attrs: LeafAttrCache,
    /// The C slots behind an extension type's special methods.
    pub(crate) ext_table: ExtTable,
    /// [`Self::display_names`]'s memo: the version, dict stamp and C
    /// `tp_name` it was computed under, the qualified name, and whether
    /// the module is `__main__`.
    display_name_memo: RefCell<Option<(u64, u64, usize, String, bool)>>,
    /// The interned `str` objects `cls.__name__` and `cls.__qualname__`
    /// read as (see [`Self::interned_names`]), the second with the text
    /// it was made from.
    name_objs: RefCell<(Option<Object>, Option<Object>)>,
    /// The tuples `cls.__mro__` and `cls.__bases__` read as (see
    /// [`Self::links_tuple`]). The collector visits and clears them with
    /// the class's other links.
    pub(crate) link_tuples: RefCell<(Option<Object>, Option<Object>)>,
    /// The most attributes an instance's `__dict__` was seen to hold
    /// (capped): new instances' dicts are presized to it, so `__init__`'s
    /// stores do not regrow them.
    pub inst_dict_hint: std::sync::atomic::AtomicU32,
    /// The attribute names this class's split instance dictionaries share
    /// (see [`crate::inst_dict`]), created at the first split store.
    pub shared_keys: crate::sync::LazyArc<crate::inst_dict::SharedKeys>,
    /// Non-zero for an exact class whose hot methods have native
    /// implementations (see `stdlib::datetime_native`): its instances
    /// are never cycle-collector tracked (like CPython's C types without
    /// `Py_TPFLAGS_HAVE_GC`), and the leaf guards key on the value.
    pub native_kind: Cell<u8>,
    /// A weak proxy's class (`weakref.proxy`): a read or a store of an
    /// attribute is its referent's.
    pub weak_proxy: Cell<bool>,
    /// Whether the class was made in a function, by its qualified name, or
    /// by a call of `type`: one that may be garbage while the program runs,
    /// so that its instances' references to it matter to the collector (see
    /// `gc_trace::element_is_inert`).
    pub may_die: bool,
    /// Non-zero for an exact `itertools` class whose calls build the
    /// native adapter directly (see `stdlib::itertools_mod::native_new`):
    /// the adapter's kind. A subclass has its own (zero) value.
    pub lazy_ctor: Cell<u8>,
    /// The class version at which the frame JIT's constructor path found
    /// its calls to run a framed `__init__` that compiled code enters
    /// directly (see `frame_jit::records::ctor_enter`); `0` (no version)
    /// until then.
    pub framed_ctor: Cell<u64>,
    /// The class version at which its calls last ran no Python code: an
    /// exception's, or a built-in's subclass's around a payload (see
    /// `Interpreter::core_init_on_frame` and `ctor_enter`); `0` (no
    /// version) until then.
    pub plain_ctor: Cell<u64>,
    /// The class version at which the frame JIT's constructor path built
    /// an instance store-only (see `frame_jit::records::ctor_enter`); `0`
    /// (no version) until then.
    pub store_ctor: Cell<u64>,
    /// The class's dead instances, kept for the next ones, and how a call
    /// fills one.
    pub(crate) park: crate::park::ClassPark,
    /// The class version at which `cls.__name__` was found to read the
    /// class's own name ([`Self::interned_names`]): its metaclass plain
    /// `type` and no string under the name in its dictionary (see
    /// [`Self::own_name_quick`]); `0` (no version) until then. (A rename
    /// adds that entry, which moves the version whoever has seen it.)
    pub plain_name: Cell<u64>,
    /// What `cls.__qualname__`, `cls.__module__` and `cls.__mro__` were
    /// found to read through `type`'s own access (see
    /// [`Self::name_quick`]).
    quick_names: RefCell<QuickNames>,
    /// For an exact builtin type whose call, for some arguments, runs no
    /// Python code and has no effect beyond building the object
    /// (`io.BytesIO()`, `threading.Lock()`, `object()`): that call, or
    /// `None` for arguments it leaves to the full constructor (see
    /// `seqiter::builtin_ctor_pure`). A subclass has its own (empty) one.
    pub pure_new: Cell<Option<PureNew>>,
    /// The names of [`Self::pure_new`]'s positional parameters, in order,
    /// for a class whose calls may name them as keywords
    /// (`deque(xs, maxlen=5)`): such a call is that constructor's with the
    /// keyword values in place (see `Interpreter::core_pure_new_kw`).
    pub pure_new_kw: Cell<Option<&'static &'static [&'static str]>>,
    /// Non-zero for an exact `_collections` class the interpreter serves
    /// natively: `_tuplegetter`, whose instances the attribute paths read
    /// as tuple items (`stdlib::collections_native::DESCR_TUPLEGETTER`),
    /// or `OrderedDict` (`stdlib::collections_odict::KIND_ODICT`).
    pub collections_kind: Cell<u8>,
    /// Native-implementation state for such a class (see
    /// `stdlib::datetime_native`), set once.
    pub native_ext: std::sync::OnceLock<Rc<dyn std::any::Any + Send + Sync>>,
    /// A builtin that makes a whole instance, `f(cls, *args, **kwargs)`
    /// for the class's `__new__` and `__init__` at once, and the version
    /// of the class that it stands for (`0`, none).
    pub native_ctor: std::sync::OnceLock<Rc<crate::object::BuiltinFn>>,
    pub native_ctor_ver: Cell<u64>,
    /// An `abc.ABCMeta` class's registry and caches (see
    /// [`crate::stdlib::abc_mod`]).
    pub abc_state: std::sync::OnceLock<Box<crate::stdlib::abc_mod::AbcState>>,
    /// The shared names a `__slots__` class's instances lay their member
    /// slots out over (see [`TypeObject::fresh_slots`]), decided at the
    /// first instance: `None` for a class that doesn't qualify.
    pub slot_layout: std::sync::OnceLock<Option<SharedSlice<DictKey>>>,
    /// [`Self::slot_layout`]'s word (see [`SharedSlice::word`]) once it is
    /// decided and present, `0` otherwise: compiled code compares an
    /// instance's laid-out slots' names against it in line.
    pub slot_layout_word: std::sync::atomic::AtomicUsize,
    /// Cached "do instances of this type carry a `__del__` finalizer
    /// anywhere in their MRO?" answer, so [`crate::object::PyInstance`]'s
    /// `Drop` safety net can skip an MRO walk on the hot per-instance drop
    /// path: `0` = not yet computed, `1` = no finalizer, `2` = has one.
    /// Invalidated (reset to `0`) for the type and its subclasses whenever
    /// `__del__` is assigned to / deleted from a type's dict or the MRO is
    /// recomputed (`__bases__` assignment).
    pub has_del: Cell<u8>,
    /// Memoised resolution of the dunders in [`Dunder`], one slot each,
    /// packed as `attr_version << 8 | DunderInfo` (see [`Self::dunder`]).
    pub dunder_memo: [Cell<u64>; Dunder::COUNT],
    /// Memoised instantiation plan (`type(…)` call protocol resolution:
    /// `__new__`/`__init__`/native-payload classification), stamped with
    /// the [`Self::attr_version`] observed when it was built. Rebuilt
    /// lazily whenever the version moved on. See
    /// `Interpreter::instance_plan`.
    pub instance_plan: RefCell<Option<(u64, Rc<InstancePlan>)>>,
    /// The C `tp_name` of the extension type this class bridges, when it
    /// differs from the bare [`Self::name`] (`"numpy.ndarray"` vs
    /// `"ndarray"`). CPython's `tp_name`-based error text (the
    /// "unsupported operand type(s)" family) prints this full dotted
    /// string while `__name__` stays bare; set by the C-API bridge when a
    /// stock extension type is readied. The `&'static` is a leaked copy —
    /// bridged types are immortal.
    pub c_tp_name: crate::sync::RefCell<Option<&'static str>>,
    /// The bridged C type carries a real `tp_as_sequence->sq_item` (RFC
    /// 0047, wave 5). Set by the C-API bridge when an extension type is
    /// readied/spec-built. `PyObject_GetIter`'s legacy fallback keys on
    /// exactly this (`PySequence_Check`): a C type with `sq_item` but no
    /// `tp_iter` is iterable through `PySeqIter` (numpy's
    /// `_array_converter`), while a mapping whose `__getitem__` shim comes
    /// from `mp_subscript` (numpy's parametric dtypes) is not. The VM's
    /// `make_iter` consults this to replicate that distinction, which the
    /// synthesised `__getitem__` dunder alone cannot express.
    pub c_sq_item: Cell<bool>,
    /// WeavePy analogue of `Py_TPFLAGS_IMMUTABLETYPE` for *frozen-stdlib*
    /// classes standing in for CPython's static C types (decimal's
    /// `Decimal`/`Context`, typing's `TypeAliasType`, …): attribute
    /// set/delete on the class raises TypeError, exactly like
    /// `flags.is_builtin` types, while `type(cls)` stays plain `type`.
    /// Opted into with a `__weave_immutable_type__ = True` class-body
    /// marker (stripped from the namespace at class creation). A visible
    /// metaclass emulation is not equivalent: Cython's `cdef type x =
    /// Decimal` compiles to `PyType_CheckExact`, which demands
    /// `Py_TYPE(Decimal) == &PyType_Type` (pandas `_libs.missing`).
    pub immutable: Cell<bool>,
    /// Set alongside [`Self::immutable`] when a *heap* type was frozen at
    /// runtime (`PyType_Freeze`, RFC 0077 WS12) rather than standing in
    /// for a static C type: the immutability errors then print the bare
    /// `tp_name` (`'MyType'`) CPython prints for heap types instead of
    /// the dotted static-type spelling.
    pub frozen_heap_type: Cell<bool>,
    /// The extension's own static `PyTypeObject*` when this class bridges
    /// a *readied stock* C type, else 0 (RFC 0076 WS5). A C extension may
    /// re-seat such a type's metaclass with a raw `Py_SET_TYPE(&MyType,
    /// meta)` field write that no C-API call announces (torch's
    /// `_set_generator_metaclass`); [`Self::metaclass_or_type`] hands this
    /// pointer to the bridge-installed [`install_metaclass_drift_hook`]
    /// so the drift is adopted the moment Python asks for the class of
    /// the class.
    pub c_ext_ptr: Cell<usize>,
    /// Whether C made this class from a `PyType_Spec`.
    pub from_c_spec: Cell<bool>,
    /// Whether a call of this extension's class's instances that another
    /// class holds may pass the object they're read through first, where a
    /// read would bind it (`Py_TPFLAGS_METHOD_DESCRIPTOR`, which Cython's
    /// functions have): 1, or 2 once a read was seen to make a plain bound
    /// method, as every later one then does.
    pub c_method_descr: Cell<u8>,
    /// The `PyTypeObject*` the C bridge resolved this class to, else 0.
    /// The bridge fills it in; a class's C type never changes.
    pub c_type_ptr: Cell<usize>,
    /// Memoised exception-family membership for this type's MRO (see
    /// `Interpreter::build_exception_instance`), packed as
    /// `attr_version << 10 | flags << 1 | 1`; `0` = not yet computed.
    /// Every exception construction asked the MRO for nine names. Last
    /// field: the hot ones above keep their offsets.
    pub exc_families: Cell<u64>,
    /// The class's slot in the cycle collector's registry, or
    /// [`crate::gc_trace::NO_SLOT`] while it isn't registered (as
    /// [`PyInstance::gc_slot`]: every instance's traversal visits its
    /// class, so finding the class's entry must not cost a hash probe).
    pub gc_slot: crate::gc_trace::GcSlot,
}

/// A dying TypeObject clears the weak references watching it.
impl Drop for TypeObject {
    fn drop(&mut self) {
        crate::weakref_registry::on_death(std::ptr::from_ref(self) as usize as u64);
    }
}

/// Per-class resolution of the `type.__call__` protocol, cached on the
/// class ([`TypeObject::instance_plan`]) and invalidated by
/// [`TypeObject::attr_version`]. Everything here is a pure function of
/// the class dict / MRO — the *per-call* work (allocating the instance,
/// running `__init__`) stays in `Interpreter::instantiate`.
#[derive(Debug)]
pub struct InstancePlan {
    /// `Some(message)` when the class still carries unimplemented
    /// abstract methods: instantiation fails with exactly this TypeError.
    pub abstract_error: Option<String>,
    /// The resolved user `__new__` (already unwrapped from its
    /// static/classmethod wrapper, pre-bound for the classmethod form).
    /// `None` when the default allocator (`object.__new__`) applies.
    pub user_new: Option<Object>,
    /// The MRO resolution of `__new__` was `object.__new__` itself.
    pub is_object_new: bool,
    /// Native payload classification for built-in value subclasses
    /// (`class C(int)`, `class D(dict)`, …) and descriptor wrappers.
    pub native: NativeKind,
    /// The raw `__init__` MRO hit (may be a `Property` or any object; the
    /// call-time match handles the shapes).
    pub init_fn: Option<Object>,
    /// That `__init__` is `object.__init__` (so the default-arity rules
    /// apply and the call can be skipped when `__new__` is overridden).
    pub init_from_object: bool,
    /// Instances descend from `BaseException`: seed `.args` at allocation.
    pub seeds_exception_args: bool,
    /// An exception class that keeps `BaseException`'s allocator and
    /// `__init__` (no override anywhere in its MRO): a call is the
    /// allocation and that `__init__`'s stores (see
    /// `builtin_types::exc_init`).
    pub exc_native_init: bool,
    /// The MRO beyond the class itself is just `object` — the strict
    /// "takes no arguments" arity check applies when no `__init__` exists.
    pub only_object_init: bool,
    /// The plain-construction shape (`Interpreter::instantiate_plain_lean`)
    /// holds for this class as far as the class-level facts go, and
    /// `__init__` is this plain function with this code object (the
    /// per-call check re-verifies the code identity and its lean
    /// eligibility, which can change under the class).
    pub lean_init: Option<(
        Rc<crate::object::PyFunction>,
        Rc<weavepy_compiler::CodeObject>,
    )>,
    /// `user_new` is a named tuple class's generated `__new__` (see
    /// `stdlib::collections_native::namedtuple_new_shape`), `__init__` is
    /// `object`'s, and nothing else intercepts construction: the code
    /// object the function had when it was registered (its address) and
    /// its field count. A call with exactly that many positional arguments builds
    /// the tuple directly while the function still runs that code.
    pub tuple_new: Option<(usize, usize)>,
    /// `C()` with no arguments is the allocation alone: the default
    /// `__new__` and `object.__init__`, no native payload, not abstract,
    /// and not a module or generic-alias subclass (whose allocators
    /// differ).
    pub bare_alloc: bool,
    /// The built-in whose own allocator and `__init__` make this subclass's
    /// instances, its payload then a plain function of the arguments (see
    /// `Interpreter::plain_payload`).
    pub payload: PayloadKind,
    /// `object.__new__(cls)` (just the class) is a plain allocation: no
    /// native payload or abstract methods, not an exception, built-in,
    /// `type`, module or generic-alias class (see
    /// `builtin_types::object_new`).
    pub object_new_plain: bool,
    /// Whether construction is the stores of a store-only `__init__` (see
    /// `Interpreter::core_store_init`): `0` not yet proven, `1` proven
    /// for this class version, `2` never.
    pub store_init: std::sync::atomic::AtomicU8,
    /// A store-only `__init__`'s laid-out member positions, in store
    /// order, once its stores proved them for this class version (see
    /// `Interpreter::core_store_init`).
    pub slot_members: std::sync::OnceLock<Box<[u8]>>,
    /// `user_new` is a Python `__new__` that only allocates (see
    /// [`TrivialNew`]).
    pub trivial_new: Option<Box<TrivialNew>>,
    /// The C functions that a call of the class runs, once that was asked;
    /// `None` if it takes more than those.
    pub ext_ctor: std::sync::OnceLock<Option<ExtCtor>>,
}

/// What calling an extension's class, or one that derives from it and leaves
/// construction to it, comes to: its C type, and what `tp_new` and `tp_init`
/// run (see [`InstancePlan::ext_ctor`]).
#[derive(Debug)]
pub struct ExtCtor {
    /// The class's `PyTypeObject`.
    pub ty: usize,
    pub new: usize,
    /// Zero if the class has `object`'s, or a Python one.
    pub init: usize,
    /// Whether the class's `__init__` is a Python function, which the VM calls
    /// once the object is made.
    pub python_init: bool,
    /// What `ty` had for its `tp_new`, its type, and its type's `tp_call`
    /// when this was found. (C may write in all three.)
    pub seen: [usize; 3],
    /// The attribute version of the class's metaclass; zero if that's `type`.
    pub meta_ver: u64,
}

/// What a class's metaclass is, for [`ExtCtorFns::find`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaKind {
    /// `type`.
    Type,
    /// One that has `type`'s `__call__`, as far as the VM knows.
    Python,
    /// Another one of an extension's, whose `tp_call` says.
    Foreign,
}

/// The C-API layer's part of [`InstancePlan::ext_ctor`].
#[derive(Clone, Copy, Debug)]
pub struct ExtCtorFns {
    /// Look for the functions behind the class's `__new__` and its `__init__`,
    /// if that isn't `object`'s. (The version is for the VM to fill in.)
    pub find: fn(
        &Rc<TypeObject>,
        &Rc<crate::object::BuiltinFn>,
        Option<&Rc<crate::object::BuiltinFn>>,
        MetaKind,
    ) -> Option<ExtCtor>,
    /// Call them with the arguments, which end with the values of the
    /// keywords that the tuple names, if there is one. `None`, with nothing
    /// done, if the type isn't as it was.
    #[allow(clippy::type_complexity)]
    pub call: fn(
        &ExtCtor,
        &[Object],
        Option<&Object>,
    ) -> Option<Result<ExtBuilt, crate::error::RuntimeError>>,
}

static EXT_CTOR: std::sync::OnceLock<ExtCtorFns> = std::sync::OnceLock::new();

/// Register the C-API layer's part. Idempotent.
pub fn register_ext_ctor(fns: ExtCtorFns) {
    let _ = EXT_CTOR.set(fns);
}

#[cfg(feature = "jit")]
pub(crate) fn ext_ctor() -> Option<&'static ExtCtorFns> {
    EXT_CTOR.get()
}

/// How many reads a trivial `__new__`'s remembered reassignment
/// rechecks (see [`TrivialNew::swap_memo`]).
pub const SWAP_READS: usize = 6;

/// A Python `__new__` whose whole body is `return object.__new__(cls)`,
/// after an optional `if cls is X: cls = Y` (`pathlib`'s paths), of a
/// class with a Python `__init__` (see [`InstancePlan::trivial_new`]).
/// While `object` (and `X`) still resolve as when it was matched, `X`
/// isn't the class called and the call binds, the call goes by
/// [`Self::plan`], the class's plan with `object.__new__` in its place
/// (`Interpreter::call_plan`): the function would return a fresh instance
/// of the class, which its `__init__` then initializes.
#[derive(Debug)]
pub struct TrivialNew {
    /// The code object the shape was read from (its address).
    pub code: usize,
    /// `object`'s index in the code's names.
    pub object_name: u32,
    /// `X`'s, for the `if cls is X: cls = Y` form.
    pub swap: Option<u32>,
    /// Where that form's reassignment starts and where it ends (the
    /// `object.__new__` line), see `Interpreter::trivial_new_retarget`.
    pub swap_body: (u32, u32),
    /// The reassignment's last pick (`Interpreter::trivial_new_retarget`):
    /// the function's globals and builtins stamps and the global-value
    /// epoch it was made at, the verdict (`0` none yet, `1` no pick, `2`
    /// a pick), the class picked (its address), and how many values the
    /// reading read (`u64::MAX`: one it can't recheck) and where:
    /// [`SWAP_READS`] entries of the dict (`0` the globals, `1` the
    /// builtins, else a module dict's address), that dict's stamp (a
    /// module's), the position and the value's identity.
    pub swap_memo: [std::sync::atomic::AtomicU64; 6 + 4 * SWAP_READS],
    /// The positional parameter count (`cls` included) a call has to
    /// match; `None` for `(cls, *args)` (with or without `**kwargs`).
    pub fixed: Option<u32>,
    /// The class's plan as though `__new__` were `object.__new__`.
    pub plan: Rc<InstancePlan>,
    /// The function's globals and builtins stamps at which its names
    /// were last looked up (`0`s: never), then where `object` and `X`
    /// were found (see `Interpreter::trivial_new_locate`).
    pub memo: [std::sync::atomic::AtomicU64; 4],
}

/// See [`InstancePlan::payload`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadKind {
    /// Another base, or a constructor of the class's own.
    No,
    List,
    Tuple,
    Dict,
    Set,
    FrozenSet,
    Str,
    Int,
    Float,
    Bytes,
    ByteArray,
}

/// How a fresh instance's `native` payload is provisioned (see
/// [`InstancePlan::native`]).
#[derive(Debug, Clone)]
pub enum NativeKind {
    /// Plain Python instance — no native payload.
    Plain,
    /// Subclass of `property` — wrap a fresh property built from args.
    Property,
    /// Subclass of `classmethod`.
    ClassMethod,
    /// Subclass of `staticmethod`.
    StaticMethod,
    /// Subclass of a built-in value/container type: seed from the base's
    /// constructor (`mutable` bases with a user `__init__` get an empty
    /// payload instead — the `__init__` owns the filling).
    Value { base: Rc<TypeObject>, mutable: bool },
}

impl std::fmt::Debug for TypeObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<class '{}'>", self.name)
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct TypeFlags {
    /// `True` for types whose MRO contains `BaseException`.
    pub is_exception: bool,
    /// `True` for the small set of types created by the interpreter
    /// itself at startup (vs user-defined `class` statements).
    pub is_builtin: bool,
}

impl TypeObject {
    /// Construct a built-in type that inherits from `bases`. The MRO
    /// is computed via C3 linearisation.
    pub fn new_builtin(name: &str, bases: Vec<Rc<TypeObject>>) -> Result<Rc<Self>, RuntimeError> {
        Self::new_with_flags(
            name,
            bases,
            DictData::default(),
            TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
    }

    /// Construct a built-in exception type. Convenience wrapper.
    pub fn new_exception(name: &str, base: Rc<TypeObject>) -> Result<Rc<Self>, RuntimeError> {
        Self::new_with_flags(
            name,
            vec![base],
            DictData::default(),
            TypeFlags {
                is_exception: true,
                is_builtin: true,
            },
        )
    }

    /// Is this built-in type one whose instances "own" a distinct memory
    /// layout (CPython: `tp_basicsize`/`tp_itemsize` extended past the
    /// base)? Determines the `solid_base` used for multiple-inheritance
    /// layout-conflict checks. Plain exceptions all share
    /// `BaseException`'s layout; the listed ones add fields.
    fn owns_layout(&self) -> bool {
        if !self.flags.is_builtin || self.name == "object" {
            return false;
        }
        if self.flags.is_exception {
            return matches!(
                self.name.as_str(),
                "BaseException"
                    | "OSError"
                    | "SyntaxError"
                    | "SystemExit"
                    | "StopIteration"
                    | "ImportError"
                    | "NameError"
                    | "AttributeError"
                    | "UnicodeDecodeError"
                    | "UnicodeEncodeError"
                    | "UnicodeTranslateError"
                    | "BaseExceptionGroup"
            );
        }
        true
    }

    /// CPython's `solid_base`: the most-derived class on the MRO whose
    /// instance layout this type shares. `None` means plain `object`.
    pub fn solid_base(&self) -> Option<Rc<TypeObject>> {
        self.mro.borrow().iter().find(|t| t.owns_layout()).cloned()
    }

    /// Recompute this type's C3 linearisation from its *current* bases
    /// (used by `type.mro()` and `__bases__` assignment).
    pub fn recompute_c3(ty: &Rc<TypeObject>) -> Result<Vec<Rc<TypeObject>>, RuntimeError> {
        let bases = ty.bases.borrow().clone();
        compute_c3(ty, &bases, &ty.name)
    }

    /// CPython `type_new` base validation (`best_base`): every base must
    /// be subclassable, and the solid bases of all bases must form a
    /// single inheritance chain (no instance lay-out conflict).
    pub fn validate_bases(name: &str, bases: &[Rc<TypeObject>]) -> Result<(), RuntimeError> {
        let _ = name;
        for b in bases {
            if b.flags.is_builtin
                && matches!(
                    b.name.as_str(),
                    "bool"
                        | "NoneType"
                        | "NotImplementedType"
                        | "ellipsis"
                        | "range"
                        | "slice"
                        | "lock"
                        | "memoryview"
                        | "function"
                        | "builtin_function_or_method"
                        | "method"
                        | "generator"
                        | "coroutine"
                        | "async_generator"
                        | "frame"
                        | "traceback"
                        | "code"
                        | "cell"
                        | "mappingproxy"
                        | "ProxyType"
                        | "CallableProxyType"
                        | "member_descriptor"
                        | "method_descriptor"
                        | "getset_descriptor"
                        | "wrapper_descriptor"
                        | "method-wrapper"
                        | "Union"
                )
            {
                // `tp_name` spelling: `typing.Union` is the one heap-less
                // builtin here whose C name carries its module
                // (test_typing.UnionTests.test_cannot_subclass).
                let shown = if b.name.as_str() == "Union" {
                    "typing.Union"
                } else {
                    b.name.as_str()
                };
                return Err(type_error(format!(
                    "type '{shown}' is not an acceptable base type"
                )));
            }
            // A user class whose MRO is still unset is mid-creation (its
            // custom metaclass `mro()` is running); CPython refuses to
            // extend such an incomplete type (`best_base` error path).
            if !b.flags.is_builtin && b.mro.borrow().is_empty() {
                return Err(type_error(format!(
                    "Cannot extend an incomplete type '{}'",
                    b.name
                )));
            }
        }
        let mut winner: Option<Rc<TypeObject>> = None;
        for b in bases {
            let Some(sb) = b.solid_base() else { continue };
            match &winner {
                None => winner = Some(sb),
                Some(w) => {
                    if w.is_subclass_of(&sb) {
                        // current winner already extends sb — keep it
                    } else if sb.is_subclass_of(w) {
                        winner = Some(sb);
                    } else {
                        return Err(type_error("multiple bases have instance lay-out conflict"));
                    }
                }
            }
        }
        Ok(())
    }

    /// `type_new`-only base validation: a foreign C type advertises
    /// subclassability through `Py_TPFLAGS_BASETYPE`, and CPython's
    /// `best_base` refuses a base without it — but only on the *Python*
    /// class-statement / `type()` path. `PyType_Ready` never checks the
    /// flag: static C types legally extend non-BASETYPE bases (numpy's
    /// `PyCharacterArrType` extends the abstract `flexible` scalar whose
    /// Python subclassing must still raise — test_gh_23737, RFC 0076 WS1).
    pub fn validate_python_bases(bases: &[Rc<TypeObject>]) -> Result<(), RuntimeError> {
        for b in bases {
            let fl = match b.c_ext_ptr.get() {
                0 if b.from_c_spec.get() => crate::descr_registry::ext_type_c_flags(b),
                0 => None,
                ext => Some(crate::foreign::type_flags(ext)),
            };
            #[cfg(target_os = "linux")]
            if crate::stdlib::select_mod::is_epoll_class(b) {
                return Err(type_error(
                    "type 'select.epoll' is not an acceptable base type",
                ));
            }
            if crate::stdlib::itertools_mod::is_exact_tee(b) {
                return Err(type_error(
                    "type 'itertools._tee' is not an acceptable base type",
                ));
            }
            const BASETYPE: u64 = 1 << 10;
            if fl.is_some_and(|fl| fl != 0 && fl & BASETYPE == 0) {
                return Err(type_error(format!(
                    "type '{}' is not an acceptable base type",
                    b.error_tp_name()
                )));
            }
        }
        Ok(())
    }

    /// Construct a user-defined class from a class statement.
    pub fn new_user(
        name: &str,
        bases: Vec<Rc<TypeObject>>,
        mut dict: DictData,
    ) -> Result<Rc<Self>, RuntimeError> {
        Self::validate_bases(name, &bases)?;
        let is_exception = bases.iter().any(|b| b.flags.is_exception);
        // CPython `type_new`: a class that defines `__eq__` without
        // defining `__hash__` is unhashable (`__hash__` is set to None
        // in the new class's dict).
        if dict.contains_key(&DictKey(Object::from_static("__eq__")))
            && !dict.contains_key(&DictKey(Object::from_static("__hash__")))
        {
            dict.insert(DictKey(Object::from_static("__hash__")), Object::None);
        }
        Self::new_with_flags(
            name,
            bases,
            dict,
            TypeFlags {
                is_exception,
                is_builtin: false,
            },
        )
    }

    pub fn new_with_flags(
        name: &str,
        bases: Vec<Rc<TypeObject>>,
        mut dict: DictData,
        flags: TypeFlags,
    ) -> Result<Rc<Self>, RuntimeError> {
        // CPython `type_new`: a *string* `__qualname__` in the class
        // namespace is removed and stored on the type itself.
        //
        // A getset/member *descriptor* named `__qualname__` is different:
        // it describes the type's *instances* (Cython's
        // `cython_function_or_method`, the generator/coroutine getsets, a
        // `__slots__ = ["__qualname__"]` member) and must stay in the dict
        // — the type's own qualname then falls back to its name, exactly as
        // CPython does (those descriptors arrive via `tp_getset`/
        // `tp_members`, never the `type_new` namespace). The C-API spec/
        // ready bridge merges harvested descriptors into this same dict, so
        // we recognise that case here rather than choking on it.
        let qualname = match dict.get(&DictKey(Object::from_static("__qualname__"))) {
            Some(Object::Str(_)) => {
                match dict.shift_remove(&DictKey(Object::from_static("__qualname__"))) {
                    Some(Object::Str(s)) => Some(s.to_string()),
                    _ => None,
                }
            }
            Some(v) if is_instance_descriptor(v) => None,
            Some(other) => {
                return Err(type_error(format!(
                    "type __qualname__ must be a str, not {}",
                    other.type_name_owned()
                )))
            }
            None => None,
        };
        // Class dicts are the domain of `TypeObject::lookup`'s
        // allocation-free fast pass; note any non-`str` namespace key so
        // the Python-`__eq__` fallback probe knows it can be needed.
        for k in dict.keys() {
            crate::object::note_class_dict_key(k);
        }
        let may_die =
            !flags.is_builtin && qualname.as_deref().is_none_or(|q| q.contains("<locals>"));
        let ty = Rc::new(TypeObject {
            name: name.to_owned(),
            gc_slot: crate::gc_trace::GcSlot::new(),
            qualname: RefCell::new(qualname),
            may_die,
            bases: RefCell::new(bases.clone()),
            mro: RefCell::new(Vec::new()),
            dict: Rc::new(RefCell::new(dict)),
            flags,
            metaclass: RefCell::new(None),
            wrap_no: Cell::new(0),
            leaf_attrs: LeafAttrCache::new(),
            ext_table: ExtTable::default(),
            display_name_memo: RefCell::new(None),
            name_objs: RefCell::new((None, None)),
            link_tuples: RefCell::new((None, None)),
            inst_dict_hint: std::sync::atomic::AtomicU32::new(0),
            shared_keys: crate::sync::LazyArc::new(),
            native_kind: Cell::new(0),
            weak_proxy: Cell::new(false),
            lazy_ctor: Cell::new(0),
            framed_ctor: Cell::new(0),
            plain_ctor: Cell::new(0),
            store_ctor: Cell::new(0),
            park: crate::park::ClassPark::default(),
            plain_name: Cell::new(0),
            quick_names: RefCell::new(QuickNames::default()),
            pure_new: Cell::new(None),
            pure_new_kw: Cell::new(None),
            collections_kind: Cell::new(0),
            native_ext: std::sync::OnceLock::new(),
            native_ctor: std::sync::OnceLock::new(),
            native_ctor_ver: Cell::new(0),
            abc_state: std::sync::OnceLock::new(),
            slot_layout: std::sync::OnceLock::new(),
            slot_layout_word: std::sync::atomic::AtomicUsize::new(0),
            slot_names: RefCell::new(Vec::new()),
            declares_slots: Cell::new(false),
            forbids_dict: false,
            subclasses: RefCell::new(Vec::new()),
            getattribute_kind: Cell::new(0),
            setattr_kind: Cell::new(0),
            mro_kind: std::sync::atomic::AtomicU8::new(0),
            attr_version: SeenVersion::fresh(),
            value_moves: std::sync::atomic::AtomicU8::new(0),
            last_version: std::sync::atomic::AtomicU64::new(0),
            subclasses_unseen_at: std::sync::atomic::AtomicU64::new(0),
            shape_version: AttrVersion::fresh(),
            bind_version: AttrVersion::fresh(),
            seq_cmp_plain: Cell::new(0),
            has_del: Cell::new(0),
            dunder_memo: Default::default(),
            instance_plan: RefCell::new(None),
            c_tp_name: crate::sync::RefCell::new(None),
            c_sq_item: Cell::new(false),
            immutable: Cell::new(false),
            frozen_heap_type: Cell::new(false),
            c_ext_ptr: Cell::new(0),
            from_c_spec: Cell::new(false),
            c_method_descr: Cell::new(0),
            c_type_ptr: Cell::new(0),
            exc_families: Cell::new(0),
        });
        let mro = compute_c3(&ty, &bases, name)?;
        *ty.mro.borrow_mut() = mro;
        // Register the new class as a (weak) direct subclass of each of
        // its bases so `base.__subclasses__()` reports it.
        for base in &bases {
            base.add_subclass(&ty);
        }
        // RFC 0024: user classes join the cycle collector. Every class
        // is born in a self-cycle (its own `mro` holds an `Rc` to
        // itself), so without tracking, `del SomeClass` could never
        // free it — and weakrefs to it (or to methods in its dict)
        // would never clear. Built-ins are immortal; skip them.
        if !ty.flags.is_builtin {
            crate::gc_trace::track(&Object::Type(ty.clone()));
        }
        Ok(ty)
    }

    /// Does this type have a CPython "managed `__dict__`" — i.e. do its
    /// instances carry an attribute dict? True for user-defined classes
    /// whose MRO doesn't declare slots-without-dict the whole way down.
    pub fn has_managed_dict(&self) -> bool {
        !self.flags.is_builtin && !self.forbids_dict
    }

    /// Does this type inherit from a *variable-sized* built-in
    /// (`tp_itemsize != 0` in CPython: `int`, `tuple`, `str`, `bytes`,
    /// `type`)? Such types get a managed dict but no inline values.
    pub fn has_var_sized_base(&self) -> bool {
        self.mro.borrow().iter().any(|t| {
            t.flags.is_builtin
                && matches!(t.name.as_str(), "int" | "tuple" | "str" | "bytes" | "type")
        })
    }

    /// The first built-in class in the MRO other than `object` — the
    /// moral equivalent of CPython's `solid_base`, which determines
    /// instance memory layout for `__class__` assignment checks.
    /// `None` for plain `object`-rooted classes.
    pub fn solid_base_name(&self) -> Option<String> {
        self.mro
            .borrow()
            .iter()
            .find(|t| t.flags.is_builtin && t.name != "object")
            .map(|t| t.name.clone())
    }

    /// Does this type install its own `__dict__` slot (CPython's
    /// `tp_dictoffset` added at this level)? Used by the `__class__`
    /// assignment layout check (`same_slots_added`).
    pub fn adds_own_dict(&self) -> bool {
        self.dict
            .borrow()
            .contains_key(&DictKey(Object::from_static("__dict__")))
    }

    /// Does this type install its own `__weakref__` slot (CPython's
    /// `tp_weaklistoffset` added at this level)?
    pub fn adds_own_weakref(&self) -> bool {
        self.dict
            .borrow()
            .contains_key(&DictKey(Object::from_static("__weakref__")))
    }

    /// Slot storage for a new instance: its member slots unset, laid out
    /// over names shared by every instance, when the class's MRO is plain
    /// Python classes (over `object`) declaring `__slots__`; empty
    /// storage otherwise. Laid out, an instance's stores fill the slots
    /// in place, with no per-instance names and no growth.
    #[inline]
    pub fn fresh_slots(&self) -> SlotStorage {
        match self.slot_layout_init() {
            Some(layout) => SlotStorage::unset_over(layout.clone()),
            None => SlotStorage::default(),
        }
    }

    /// Make `slots` this class's [`Self::fresh_slots`], leaving storage
    /// that is already the empty default alone, and reusing a retired
    /// instance's unset laid-out values (see [`SlotStorage::retire`]).
    #[inline]
    pub(crate) fn reset_slots(&self, slots: &mut SlotStorage) {
        match self.slot_layout_init() {
            Some(layout) => {
                if !slots.reuse_unset_over(layout) {
                    *slots = SlotStorage::unset_over(layout.clone());
                }
            }
            None if slots.is_empty_default() => {}
            // A retired exception's storage stays for an exception class's
            // instance, whose construction fills `args` in place.
            None if self.flags.is_exception && slots.is_unset_exception() => {}
            None => *slots = SlotStorage::default(),
        }
    }

    /// [`Self::slot_layout`], decided now if it isn't yet.
    #[inline]
    /// The class's member layout (see [`Self::fresh_slots`]), if it has one.
    pub(crate) fn own_slot_layout(&self) -> Option<&SharedSlice<DictKey>> {
        self.slot_layout_init()
    }

    fn slot_layout_init(&self) -> Option<&SharedSlice<DictKey>> {
        self.slot_layout
            .get_or_init(|| {
                let layout = self.member_slot_layout();
                if let Some(layout) = &layout {
                    self.slot_layout_word.store(
                        SharedSlice::word(layout),
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                layout
            })
            .as_ref()
    }

    /// Whether the class is one whose native method bodies read its slots
    /// by the position its `__init__` sets them in (`contextvars.Context`,
    /// asyncio's handles and futures): those keep the per-key form their
    /// fast paths expect. (`collections.deque` declares its slots in the
    /// order its `__init__` sets them, so its layout serves both.)
    fn slots_served_natively(&self) -> bool {
        let dict = self.dict.borrow();
        let Some(Object::Str(m)) = dict.get(&DictKey(Object::from_static("__module__"))) else {
            return false;
        };
        let m: &str = m;
        m == "contextvars" || m == "asyncio" || m.starts_with("asyncio.")
    }

    /// [`Self::fresh_slots`]'s layout: the member slots the MRO declares,
    /// base classes first, each name once. (A class that declares no
    /// `__slots__` of its own lays out the members it inherits, beside its
    /// instances' `__dict__`, unless a base's are served natively.)
    fn member_slot_layout(&self) -> Option<SharedSlice<DictKey>> {
        const MAX: usize = 128;
        if self.flags.is_exception || self.slots_served_natively() {
            return None;
        }
        if !self.declares_slots.get()
            && self
                .mro
                .borrow()
                .iter()
                .any(|t| t.declares_slots.get() && t.slots_served_natively())
        {
            return None;
        }
        let mut names: Vec<String> = Vec::new();
        for t in self.mro.borrow().iter().rev() {
            if t.flags.is_builtin {
                // (A value type's payload lives apart from the slots, and
                // nothing native adds slots of its own to its subclasses'
                // instances, as `OrderedDict`'s order does to a dict's:
                // `configparser`'s `_Line(str)` reads its members compiled.)
                if matches!(
                    t.name.as_str(),
                    "object"
                        | "str"
                        | "int"
                        | "float"
                        | "complex"
                        | "bytes"
                        | "tuple"
                        // (A `weakref.ref` subclass's instance keeps the
                        // reference's own state in its hidden dict:
                        // `KeyedRef.key`, `WeakMethod`'s members.)
                        | "ReferenceType"
                ) {
                    continue;
                }
                return None;
            }
            if t.flags.is_exception || t.native_kind.get() != 0 {
                return None;
            }
            for name in t.slot_names.borrow().iter() {
                if name == "__dict__" || name == "__weakref__" {
                    continue;
                }
                if !names.contains(name) {
                    if names.len() == MAX {
                        return None;
                    }
                    names.push(name.clone());
                }
            }
        }
        (!names.is_empty())
            .then(|| SharedSlice::from(names.iter().map(|n| slot_key(n)).collect::<Vec<_>>()))
    }

    /// This type's own `__slots__` member names, sorted, excluding the
    /// pseudo-slots `__dict__`/`__weakref__` (which are accounted for
    /// separately, exactly like CPython's `ht_slots`).
    pub fn member_slots_sorted(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .slot_names
            .borrow()
            .iter()
            .filter(|s| s.as_str() != "__dict__" && s.as_str() != "__weakref__")
            .cloned()
            .collect();
        v.sort();
        v
    }

    /// Does this type change the instance C-struct relative to its base
    /// (CPython: `!compatible_with_tp_base`)? A built-in value type owns
    /// its layout; a heap type changes it by adding member slots, a
    /// `__dict__`, or a `__weakref__`.
    pub fn changes_layout(&self) -> bool {
        if self.flags.is_builtin {
            return self.name != "object";
        }
        !self.member_slots_sorted().is_empty() || self.adds_own_dict() || self.adds_own_weakref()
    }

    /// CPython `best_base`: the base contributing the instance layout —
    /// the one whose solid base is the most derived. Ties resolve to the
    /// first base (matching `type_new`'s left-to-right scan).
    pub fn best_base(&self) -> Option<Rc<TypeObject>> {
        let bases = self.bases.borrow();
        let mut best: Option<Rc<TypeObject>> = None;
        for b in bases.iter() {
            if b.name == "object" && bases.len() > 1 {
                // `object` only wins when it is the sole base.
                if best.is_none() {
                    best = Some(b.clone());
                }
                continue;
            }
            match &best {
                None => best = Some(b.clone()),
                Some(cur) => {
                    if b.is_subclass_of(cur) {
                        best = Some(b.clone());
                    }
                }
            }
        }
        best
    }

    /// CPython `compatible_for_assignment`'s `newbase`/`oldbase` walk:
    /// climb the `best_base` chain past every level that doesn't change
    /// the struct, returning the most-derived type that *does*.
    pub fn layout_struct_base(this: &Rc<Self>) -> Rc<TypeObject> {
        let mut cur = this.clone();
        while !cur.changes_layout() {
            match cur.best_base() {
                Some(b) => cur = b,
                None => break,
            }
        }
        cur
    }

    /// CPython `type.__flags__` (`tp_flags`), computed from this type's
    /// observable properties. Covers the documented/queried bits:
    /// inline-values + managed-dict (`test_class`), heap/base/ready/gc,
    /// abstractness, and the `*_SUBCLASS` fast-classification bits.
    pub fn flags_bits(&self) -> i64 {
        const INLINE_VALUES: i64 = 1 << 2;
        const MANAGED_WEAKREF: i64 = 1 << 3;
        const MANAGED_DICT: i64 = 1 << 4;
        const IMMUTABLETYPE: i64 = 1 << 8;
        const HEAPTYPE: i64 = 1 << 9;
        const BASETYPE: i64 = 1 << 10;
        const READY: i64 = 1 << 12;
        const HAVE_GC: i64 = 1 << 14;
        const HAVE_VECTORCALL: i64 = 1 << 11;
        const METHOD_DESCRIPTOR: i64 = 1 << 17;
        const IS_ABSTRACT: i64 = 1 << 20;
        const LONG_SUBCLASS: i64 = 1 << 24;
        const LIST_SUBCLASS: i64 = 1 << 25;
        const TUPLE_SUBCLASS: i64 = 1 << 26;
        const BYTES_SUBCLASS: i64 = 1 << 27;
        const UNICODE_SUBCLASS: i64 = 1 << 28;
        const DICT_SUBCLASS: i64 = 1 << 29;
        const BASE_EXC_SUBCLASS: i64 = 1 << 30;
        const TYPE_SUBCLASS: i64 = 1 << 31;

        let mut bits = READY;
        // Frozen-stdlib stand-ins for CPython static C types (see
        // [`TypeObject::immutable`]) report the immutability bit exactly
        // as their CPython counterparts do.
        if self.immutable.get() {
            bits |= IMMUTABLETYPE;
        }
        if self.flags.is_builtin {
            bits |= IMMUTABLETYPE;
            // Built-ins that refuse subclassing.
            let is_final = matches!(
                self.name.as_str(),
                "bool"
                    | "NoneType"
                    | "NotImplementedType"
                    | "ellipsis"
                    | "range"
                    | "slice"
                    | "memoryview"
                    | "generator"
                    | "coroutine"
                    | "async_generator"
                    | "function"
                    | "builtin_function_or_method"
                    | "method_wrapper"
                    | "mappingproxy"
            );
            if !is_final {
                bits |= BASETYPE;
            }
            if matches!(
                self.name.as_str(),
                "list" | "dict" | "set" | "frozenset" | "tuple" | "type"
            ) || self.flags.is_exception
            {
                bits |= HAVE_GC;
            }
            // gh-89653: the `_io` classes were converted to *immutable heap
            // types* (`PyType_FromModuleAndSpec`) in CPython 3.11+, so they
            // report `HEAPTYPE` in addition to `IMMUTABLETYPE`. This is
            // observable: `copyreg._reduce_ex` walks `__mro__` until a
            // non-heap base, so without `HEAPTYPE` an `_io` subclass with
            // `__getstate__`/`__setstate__` cannot pickle at protocols 0/1
            // (`test_io.test_pickling_subclass`).
            if matches!(
                self.name.as_str(),
                "FileIO"
                    | "BytesIO"
                    | "StringIO"
                    | "BufferedReader"
                    | "BufferedWriter"
                    | "BufferedRandom"
                    | "BufferedRWPair"
                    | "TextIOWrapper"
                    | "IncrementalNewlineDecoder"
                    | "IOBase"
                    | "RawIOBase"
                    | "BufferedIOBase"
                    | "TextIOBase"
            ) {
                bits |= HEAPTYPE;
            }
        } else {
            bits |= HEAPTYPE | BASETYPE | HAVE_GC | MANAGED_WEAKREF;
            if self.has_managed_dict() {
                bits |= MANAGED_DICT;
                if !self.has_var_sized_base() {
                    bits |= INLINE_VALUES;
                }
            }
        }
        // `Py_TPFLAGS_METHOD_DESCRIPTOR` (PEP 590): types whose instances
        // behave like unbound methods under vectorcall. Matches CPython's
        // static-type set; heap types never inherit the bit.
        if self.flags.is_builtin
            && matches!(
                self.name.as_str(),
                "function" | "method_descriptor" | "wrapper_descriptor"
            )
        {
            bits |= METHOD_DESCRIPTOR | HAVE_VECTORCALL;
        }
        // `functools.lru_cache`'s C wrapper type is a *static* method
        // descriptor in CPython; WeavePy builds it as a heap type
        // (`functools_mod::lru_type`), so match it by name.
        if self.name == "_lru_cache_wrapper" {
            bits |= METHOD_DESCRIPTOR | HAVE_VECTORCALL;
        }
        // RFC 0060 — the `_testcapi` vectorcall fixtures answer these two
        // bits from their registries (gated so ordinary programs skip it).
        if crate::stdlib::testcapi_call::fixtures_active() {
            if crate::stdlib::testcapi_call::type_is_method_descriptor(self) {
                bits |= METHOD_DESCRIPTOR;
            }
            if crate::stdlib::testcapi_call::type_has_vectorcall(self) {
                bits |= HAVE_VECTORCALL;
            }
        }
        match self
            .dict
            .borrow()
            .get(&DictKey(Object::from_static("__abstractmethods__")))
        {
            Some(Object::Set(s)) if !s.borrow().is_empty() => bits |= IS_ABSTRACT,
            Some(Object::FrozenSet(s)) if !s.is_empty() => bits |= IS_ABSTRACT,
            _ => {}
        }
        for t in self.mro.borrow().iter() {
            if t.flags.is_builtin {
                match t.name.as_str() {
                    "int" => bits |= LONG_SUBCLASS,
                    "list" => bits |= LIST_SUBCLASS,
                    "tuple" => bits |= TUPLE_SUBCLASS,
                    "bytes" => bits |= BYTES_SUBCLASS,
                    "str" => bits |= UNICODE_SUBCLASS,
                    "dict" => bits |= DICT_SUBCLASS,
                    "type" => bits |= TYPE_SUBCLASS,
                    _ => {}
                }
            }
        }
        bits |= self.collection_flags();
        if self.flags.is_exception {
            bits |= BASE_EXC_SUBCLASS;
        }
        bits
    }

    /// PEP 634 collection flag for this type: `Py_TPFLAGS_SEQUENCE`
    /// (1 << 5) or `Py_TPFLAGS_MAPPING` (1 << 6), driving `MATCH_SEQUENCE`
    /// / `MATCH_MAPPING`. CPython inherits these bits from the dominant
    /// base, so the *first* flag-bearing entry along the MRO wins —
    /// `class M1(UserDict, Sequence)` is MAPPING only, and
    /// `class Both(Sequence, Mapping)` is SEQUENCE only
    /// (test_patma.TestInheritance). Sources of the flag, per MRO entry:
    /// the flag-carrying C builtins (list/tuple/range/memoryview are
    /// sequences; dict/mappingproxy are mappings; str/bytes/bytearray are
    /// deliberately excluded by the PEP), and `_abc_collection_flags` —
    /// where ABCMeta stows a class's `__abc_tpflags__` declaration and
    /// where `ABC.register()` stamps virtual registrations.
    pub fn collection_flags(&self) -> i64 {
        const SEQUENCE: i64 = 1 << 5;
        const MAPPING: i64 = 1 << 6;
        let mro: Vec<Rc<TypeObject>> = self.mro.borrow().clone();
        for t in mro.iter() {
            if t.flags.is_builtin {
                match t.name.as_str() {
                    "list" | "tuple" | "range" | "memoryview" => return SEQUENCE,
                    "dict" | "mappingproxy" => return MAPPING,
                    _ => {}
                }
            }
            if let Some(v) = t
                .dict
                .borrow()
                .get(&DictKey(Object::from_static("_abc_collection_flags")))
                .and_then(Object::as_i64)
            {
                if v & (SEQUENCE | MAPPING) != 0 {
                    return v & (SEQUENCE | MAPPING);
                }
            }
            // A bridged extension type declares the bit straight in its C
            // `tp_flags` — numpy 2.x stamps `Py_TPFLAGS_SEQUENCE` on
            // `ndarray`, so `match arr: case [a, b, c]` matches, memmap
            // included (RFC 0075 WS8, test_memmap TestPatternMatching).
            if let Some(c_flags) = crate::descr_registry::ext_type_c_flags(t) {
                let v = c_flags as i64 & (SEQUENCE | MAPPING);
                if v != 0 {
                    return v;
                }
            }
        }
        0
    }

    /// Whether an instance of this class matches sequence patterns, or with
    /// `mapping` mapping ones (see [`Self::collection_flags`]), remembered
    /// until the class or a base of it changes. (An extension's type may
    /// set its C flag at any time: looked up each time.)
    pub(crate) fn matches_collection(&self, mapping: bool) -> bool {
        let family = if mapping {
            Verdict::MatchesMapping
        } else {
            Verdict::MatchesSequence
        };
        if let Some(known) = self.verdict_cached(family, "") {
            return known;
        }
        let flags = self.collection_flags();
        let (sequence, maps) = (flags & (1 << 5) != 0, flags & (1 << 6) != 0);
        if self
            .mro
            .borrow()
            .iter()
            .all(|t| crate::descr_registry::ext_type_c_flags(t).is_none())
        {
            self.verdict_record(Verdict::MatchesSequence, "", sequence);
            self.verdict_record(Verdict::MatchesMapping, "", maps);
        }
        if mapping {
            maps
        } else {
            sequence
        }
    }

    /// Reset the cached `__getattribute__` / `__setattr__` classifications
    /// for this type and every (transitive) subclass. Called when either
    /// dunder is assigned to or deleted from a type's dict, since that can
    /// change the resolved slot for the type *and* anything inheriting from
    /// it. Class hierarchies are acyclic, so the recursion terminates.
    pub fn invalidate_getattribute_cache(&self) {
        // Iterative walk with a visited set: reentrant `__bases__`
        // assignment can leave a *cycle* through the subclass registry
        // (gh-92112), which naive recursion would loop on forever.
        self.getattribute_kind.set(0);
        self.setattr_kind.set(0);
        self.each_subclass(|t| {
            t.getattribute_kind.set(0);
            t.setattr_kind.set(0);
        });
    }

    /// Advance [`Self::attr_version`] for this type and every transitive
    /// subclass. Call after any class-dict mutation or MRO reshaping that
    /// can change what an attribute name resolves to; specialised
    /// LOAD_ATTR/STORE_ATTR sites guard on the version and deopt.
    /// `cls.__name__` (`qualified` false) or `cls.__qualname__` as the
    /// class's own string, the interned object `Object::interned_str`
    /// makes, remembered on the class: reading a class's name doesn't take
    /// the intern table's lock each time. (A class dict entry for the name,
    /// which a read finds first, is the caller's.)
    #[inline]
    pub(crate) fn own_name_stands(&self) -> bool {
        let stamp = self.plain_name.get();
        stamp != 0 && stamp == self.attr_version.peek() && !crate::capi_watchers::types_active()
    }

    /// `cls.__name__` of a class found to read its own name at its
    /// current version ([`Self::plain_name`]): the interned string, with
    /// no lookup. A site that reads the names of several classes
    /// (`type(node).__name__` in a visitor's dispatch, a logger's or a
    /// repr's) has no one class to memoize.
    #[inline]
    pub(crate) fn own_name_quick(&self) -> Option<Object> {
        if !self.own_name_stands() {
            return None;
        }
        match &self.name_objs.try_borrow().ok()?.0 {
            Some(Object::Str(s)) => Some(Object::Str(s.clone())),
            _ => None,
        }
    }

    /// Note that `cls.__name__` reads the class's own name at its current
    /// version (the caller found its metaclass plain and no entry for the
    /// name in its dictionary).
    #[inline]
    pub(crate) fn note_own_name(&self) {
        self.plain_name.set(self.attr_version.stamp());
    }

    /// The stamp of the class's metaclass (`0` without one): what a read
    /// of the class's own attribute asks first.
    #[inline]
    pub(crate) fn meta_stamp(&self) -> u64 {
        // SAFETY: GIL-serialized raw read; the reference ends with the
        // read.
        unsafe { (*self.metaclass.as_ptr()).as_ref() }.map_or(0, |m| m.attr_version.stamp())
    }

    /// `cls.__qualname__`, `cls.__module__` or `cls.__mro__` (a
    /// [`quick_name_kind`]) of a class found to read it through `type`'s
    /// own access at its and its metaclass's current versions, with no
    /// lookup: a site that reads it off many classes (`type(x).__module__`
    /// in a serializer's or a logger's dispatch) has no one class to
    /// memoize. (Any store of a dunder name moves the class's version,
    /// seen or not, and the links tuple is checked against the links at
    /// each read.)
    #[inline]
    pub(crate) fn name_quick(&self, kind: u8) -> Option<Object> {
        let q = self.quick_names.try_borrow().ok()?;
        if q.ver == 0
            || q.ver != self.attr_version.stamp()
            || q.meta != self.meta_stamp()
            || crate::capi_watchers::types_active()
        {
            return None;
        }
        match kind {
            QUICK_QUALNAME => q.qualname.clone(),
            QUICK_MODULE => q.module.clone(),
            QUICK_MRO if q.mro => self.links_tuple(false),
            _ => None,
        }
    }

    /// Note what the read [`Self::name_quick`] answers gave at the class's
    /// current version (the caller found the metaclass to leave the name
    /// to `type`).
    pub(crate) fn note_name_quick(&self, kind: u8, value: &Object) {
        let (ver, meta) = (self.attr_version.stamp(), self.meta_stamp());
        if ver == 0 {
            return;
        }
        let Ok(mut q) = self.quick_names.try_borrow_mut() else {
            return;
        };
        if q.ver != ver || q.meta != meta {
            *q = QuickNames {
                ver,
                meta,
                ..QuickNames::default()
            };
        }
        match (kind, value) {
            (QUICK_QUALNAME, Object::Str(_)) => q.qualname = Some(value.clone()),
            (QUICK_MODULE, Object::Str(_)) => q.module = Some(value.clone()),
            (QUICK_MRO, Object::Tuple(_)) => q.mro = true,
            _ => {}
        }
    }

    pub(crate) fn interned_names(&self, qualified: bool) -> Object {
        // (The name itself never changes: its memo, once made, stands.)
        if !qualified {
            if let Ok(memo) = self.name_objs.try_borrow() {
                if let Some(Object::Str(s)) = &memo.0 {
                    return Object::Str(s.clone());
                }
            }
        }
        let qual = if qualified {
            self.qualname.borrow().clone()
        } else {
            None
        };
        let text: &str = qual.as_deref().unwrap_or(&self.name);
        if let Ok(memo) = self.name_objs.try_borrow() {
            let slot = if qualified { &memo.1 } else { &memo.0 };
            if let Some(Object::Str(s)) = slot {
                if &**s == text {
                    return Object::Str(s.clone());
                }
            }
        }
        let obj = Object::interned_str(text);
        if let Ok(mut memo) = self.name_objs.try_borrow_mut() {
            let slot = if qualified { &mut memo.1 } else { &mut memo.0 };
            *slot = Some(obj.clone());
        }
        obj
    }

    /// `cls.__mro__` (`bases` false) or `cls.__bases__` as one tuple
    /// for as long as the links stay what they are, as CPython's
    /// `tp_mro` and `tp_bases` are (`C.__mro__ is C.__mro__`): the tuple
    /// made at the first read, while its items are still the class's
    /// links, else a new one. `None` for an empty MRO (a class mid-
    /// creation, which the full path answers).
    pub(crate) fn links_tuple(&self, bases: bool) -> Option<Object> {
        let current = if bases {
            self.bases.try_borrow().ok()?
        } else {
            self.mro.try_borrow().ok()?
        };
        if !bases && current.is_empty() {
            return None;
        }
        if let Ok(memo) = self.link_tuples.try_borrow() {
            if let Some(Object::Tuple(t)) = if bases { &memo.1 } else { &memo.0 } {
                if t.len() == current.len()
                    && t.iter()
                        .zip(current.iter())
                        .all(|(o, c)| matches!(o, Object::Type(x) if Rc::ptr_eq(x, c)))
                {
                    return Some(Object::Tuple(t.clone()));
                }
            }
        }
        let tuple = Object::new_tuple(current.iter().map(|b| Object::Type(b.clone())).collect());
        drop(current);
        crate::gc_trace::track_built(&tuple);
        if let Ok(mut memo) = self.link_tuples.try_borrow_mut() {
            *(if bases { &mut memo.1 } else { &mut memo.0 }) = Some(tuple.clone());
        }
        Some(tuple)
    }

    pub fn bump_attr_version(&self) {
        self.bump_versions(true, true);
    }

    /// [`Self::bump_attr_version`] for a store that replaced the value of
    /// an entry the class's dictionary already had, in place: what the
    /// names resolve to changed, where they resolve didn't
    /// ([`Self::shape_version`] stands).
    pub fn bump_attr_version_values(&self) {
        self.bump_versions(false, true);
    }

    /// [`Self::bump_attr_version_values`] when the value replaced and the
    /// one that took its place are both plain data
    /// ([`Self::bind_version`] stands too).
    ///
    /// A version nothing has seen ([`SeenVersion::seen`]) stays where it
    /// is, the class's and each subclass's judged on its own: no memo
    /// stamped with it holds a plain value, so none can tell.
    pub fn bump_attr_version_inert(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        let move_on = |t: &TypeObject| {
            if t.attr_version.seen() {
                let was = t.attr_version.peek().key();
                t.attr_version.bump();
                t.last_version.store(was, Relaxed);
                t.carry_bound(was);
                t.mro_kind.store(0, Relaxed);
                let n = t.value_moves.load(Relaxed);
                t.value_moves.store(n.saturating_add(1), Relaxed);
            }
        };
        move_on(self);
        // (A leaf class, the common case, has nothing to walk; nor has a
        // class none of whose subclasses' versions anything has seen,
        // which stays so until some version is seen or some class gains
        // a subclass.)
        let changes = SEEN_CHANGES.load(Relaxed);
        if self.subclasses_unseen_at.load(Relaxed) == changes {
            return;
        }
        if !self.subclass_seen(0) {
            self.subclasses_unseen_at.store(changes, Relaxed);
            return;
        }
        self.each_subclass(|t| {
            move_on(t);
        });
        // (Each seen one moved, and moving marks nothing.)
        self.subclasses_unseen_at.store(changes, Relaxed);
    }

    /// After a bump that left [`Self::bind_version`] standing: what the
    /// class itself remembers under the version it had, `was`, and that
    /// reads only dunder entries (the construction plan: `__new__`,
    /// `__init__`, `__abstractmethods__`) is carried to the new one.
    fn carry_bound(&self, was: u64) {
        if let Ok(mut plan) = self.instance_plan.try_borrow_mut() {
            if let Some((v, _)) = plan.as_mut() {
                if *v == was {
                    *v = self.attr_version.stamp();
                }
            }
        }
    }

    /// Whether anything has seen the version of a live subclass of the
    /// class's (to any depth; `true` past a depth no hierarchy of plain
    /// classes has, or while the list is being changed).
    fn subclass_seen(&self, depth: u32) -> bool {
        let Ok(subs) = self.subclasses.try_borrow() else {
            return true;
        };
        subs.iter().any(|w| {
            w.upgrade()
                .is_some_and(|t| depth > 16 || t.attr_version.seen() || t.subclass_seen(depth + 1))
        })
    }

    /// Whether the class's plain data values keep being replaced (a
    /// counter bumped per instance, a flag flipped per call): the stores
    /// have moved a seen version more than once. What would remember
    /// such a value under the class's version remembers the entry's
    /// place instead, and reads it at each hit, or nothing at all, so
    /// that the version goes unseen and the next such store leaves it
    /// (and every memo under it) standing.
    #[inline]
    pub fn plain_values_move(&self) -> bool {
        self.value_moves.load(std::sync::atomic::Ordering::Relaxed) >= 2
    }

    fn bump_versions(&self, shape: bool, bind: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let was = self.attr_version.peek().key();
        self.attr_version.bump();
        self.last_version.store(was, Relaxed);
        if !bind {
            self.carry_bound(was);
        }
        if shape {
            self.shape_version.bump();
        }
        if bind {
            self.bind_version.bump();
        }
        self.mro_kind.store(0, Relaxed);
        // (A leaf class, the common case, has nothing to walk.)
        if self
            .subclasses
            .try_borrow()
            .is_ok_and(|subs| subs.iter().all(|w| w.strong_count() == 0))
        {
            return;
        }
        self.each_subclass(|t| {
            let was = t.attr_version.peek().key();
            t.attr_version.bump();
            t.last_version.store(was, Relaxed);
            if shape {
                t.shape_version.bump();
            }
            if bind {
                t.bind_version.bump();
            } else {
                t.carry_bound(was);
            }
            t.mro_kind.store(0, Relaxed);
        });
    }

    /// Cached MRO-membership probe behind [`Self::mro_kind`]: `known` and
    /// `yes` are the bit pair for one question.
    #[inline]
    fn mro_kind_probe(&self, known: u8, yes: u8, target: &TypeObject) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let bits = self.mro_kind.load(Relaxed);
        if bits & known != 0 {
            return bits & yes != 0;
        }
        let is = self.is_subclass_of(target);
        // Other bits may have been filled concurrently; keep them.
        self.mro_kind
            .fetch_or(known | if is { yes } else { 0 }, Relaxed);
        is
    }

    /// Is this `super` itself or a user subclass of it, i.e. can its
    /// instances be super proxies carrying `__self_class__`? Cached in
    /// [`Self::mro_kind`].
    #[inline]
    pub fn is_super_proxy_type(&self) -> bool {
        self.mro_kind_probe(1, 2, &crate::builtin_types::builtin_types().super_)
    }

    /// Is this `type` itself or a metaclass (a subclass of `type`)?
    /// Cached in [`Self::mro_kind`].
    #[inline]
    pub fn is_type_subclass(&self) -> bool {
        self.mro_kind_probe(4, 8, &crate::builtin_types::builtin_types().type_)
    }

    /// Classify this type's resolved `__setattr__`: `true` when it is the
    /// stock `object.__setattr__` default (so an instance attribute store
    /// may run the generic setter directly), `false` when any class in the
    /// MRO overrides it. Cached in [`Self::setattr_kind`].
    pub fn setattr_is_default(&self) -> bool {
        match self.setattr_kind.get() {
            1 => return true,
            2 => return false,
            _ => {}
        }
        let default = match self.lookup_with_owner("__setattr__") {
            // The stock default: `object`'s own builtin. Owner identity —
            // not value shape — so a user class *shadowing* the name with
            // a copied builtin still dispatches through the full path.
            Some((Object::Builtin(_), owner)) => {
                Rc::ptr_eq(&owner, &crate::builtin_types::builtin_types().object_)
            }
            None => true,
            Some(_) => false,
        };
        self.setattr_kind.set(if default { 1 } else { 2 });
        default
    }

    /// [`Self::setattr_is_default`] already answered `false` for this
    /// type: one load, for a store that only wants to skip its plain
    /// lanes.
    #[inline(always)]
    pub(crate) fn setattr_known_overridden(&self) -> bool {
        self.setattr_kind.get() == 2
    }

    /// Do instances of this type carry a `__del__` finalizer anywhere in
    /// their MRO? Cached (see [`TypeObject::has_del`]) so the per-instance
    /// `Drop` safety net pays an MRO walk at most once per type, then a
    /// single `Cell` read. The result only changes when `__del__` is
    /// assigned to / deleted from a class in the MRO, or the MRO itself is
    /// reshaped — both of which reset the cache via
    /// [`Self::invalidate_finalizer_cache`].
    ///
    /// **Drop-safe.** This is called from [`crate::object::PyInstance`]'s
    /// `Drop`, which can fire at *any* moment — including while this very
    /// type's `dict`/`mro` is mutably borrowed (a class attribute that is an
    /// instance of its own class, evicted mid-`__setattr__`). It therefore
    /// probes with `try_borrow` and never re-enters Python (the `__del__`
    /// key is an interned `str`, so dict lookup is pure), falling back to a
    /// conservative `true` on any borrow conflict: a spurious resurrection
    /// is harmless because `Vm::invoke_finalizer` simply no-ops when the
    /// instance turns out to have no `__del__`.
    #[inline]
    pub fn instances_need_finalize(&self) -> bool {
        match self.has_del.get() {
            1 => false,
            2 => true,
            _ => self.instances_need_finalize_slow(),
        }
    }

    /// [`Self::instances_need_finalize`] with no cached verdict: the MRO
    /// walk, which caches one.
    #[cold]
    #[inline(never)]
    fn instances_need_finalize_slow(&self) -> bool {
        let Ok(mro) = self.mro.try_borrow() else {
            return true;
        };
        let key = DictKey(Object::from_static("__del__"));
        for ty in mro.iter() {
            match ty.dict.try_borrow() {
                Ok(d) => {
                    if d.get(&key).is_some() {
                        self.has_del.set(2);
                        return true;
                    }
                }
                // The type is mid-mutation; don't risk a panic, and don't
                // poison the cache — assume finalizable for this one drop.
                Err(_) => return true,
            }
        }
        self.has_del.set(1);
        false
    }

    /// Reset the cached `__del__` classification for this type and every
    /// (transitive) subclass. Called when `__del__` is assigned to / deleted
    /// from a type's dict, or when the MRO is recomputed — either can change
    /// which `__del__` (if any) an instance resolves. Mirrors
    /// [`Self::invalidate_getattribute_cache`]'s acyclic-with-visited walk.
    pub fn invalidate_finalizer_cache(&self) {
        self.has_del.set(0);
        self.each_subclass(|t| {
            t.has_del.set(0);
        });
    }

    /// Register `sub` as a direct subclass. A dead entry still holds its
    /// class's memory, so they are dropped whenever the list fills, with
    /// room left for as many again (`object` gets every class).
    pub fn add_subclass(&self, sub: &Rc<TypeObject>) {
        let mut subs = self.subclasses.borrow_mut();
        if subs.len() == subs.capacity() {
            subs.retain(|w| w.strong_count() > 0);
            let room = subs.len().max(4);
            subs.reserve(room);
        }
        subs.push(Rc::downgrade(sub));
        note_seen_change();
    }

    /// Call `f` with each class below this one, to any depth, once. What
    /// was visited is kept (a class with several bases is reached by each,
    /// and a reentrant `__bases__` assignment can leave a cycle through
    /// the subclass lists, gh-92112), in a set once there are many: a list
    /// searched for each class took time by the square of their number,
    /// 9 milliseconds for each new attribute of a class with 3,000 below.
    fn each_subclass(&self, mut f: impl FnMut(&Rc<TypeObject>)) {
        const FEW: usize = 16;
        let mut few: Vec<*const TypeObject> = vec![std::ptr::from_ref::<TypeObject>(self)];
        let mut many: std::collections::HashSet<
            *const TypeObject,
            std::hash::BuildHasherDefault<crate::fasthash::ObjectIdHasher>,
        > = std::collections::HashSet::default();
        let mut queue: Vec<Rc<TypeObject>> = self.subclasses();
        while let Some(t) = queue.pop() {
            let ptr = Rc::as_ptr(&t);
            if few.len() < FEW {
                if few.contains(&ptr) {
                    continue;
                }
                few.push(ptr);
            } else {
                if many.is_empty() {
                    many.extend(few.iter().copied());
                }
                if !many.insert(ptr) {
                    continue;
                }
            }
            f(&t);
            queue.extend(t.subclasses());
        }
    }

    /// Live direct subclasses, in registration order. Dead weak refs
    /// (subclasses that have been dropped) are pruned as a side effect.
    pub fn subclasses(&self) -> Vec<Rc<TypeObject>> {
        let mut subs = self.subclasses.borrow_mut();
        subs.retain(|w| w.strong_count() > 0);
        subs.iter().filter_map(Weak::upgrade).collect()
    }

    /// Internal: install a metaclass on this type. Used at startup
    /// to wire `type.__class__ is type` for the built-in `type`
    /// itself, and by [`crate::Vm::build_class`] when honouring the
    /// `metaclass=` keyword.
    pub fn set_metaclass(&self, meta: Rc<TypeObject>) {
        let old = self.metaclass.replace(Some(meta));
        if crate::gil::free_threading_enabled() {
            // (Another thread may have read it just now: see
            // [`Self::metaclass_word`].)
            std::mem::forget(old);
        }
        // (What was proved of calling the class held for the last one.)
        // SAFETY: a read under the GIL; nothing runs while it lives.
        if unsafe { self.instance_plan.peek() }.is_none_or(Option::is_some) {
            self.bump_attr_version();
        }
    }

    /// Install the C-API bridge's metaclass-drift probe (RFC 0076 WS5,
    /// see [`TypeObject::c_ext_ptr`]). Idempotent.
    pub fn install_metaclass_drift_hook(f: fn(usize, &TypeObject)) {
        let _ = METACLASS_DRIFT_HOOK.set(f);
    }

    /// Install the C-API bridge's [`Self::special_method_changed`].
    pub fn install_class_slots_hook(f: fn(&Rc<TypeObject>, &str)) {
        let _ = CLASS_SLOTS_HOOK.set(f);
    }

    /// `name` was stored on `cls` or deleted from it: if it's a special
    /// method, the C structs of the class and its subclasses follow.
    pub(crate) fn special_method_changed(cls: &Rc<Self>, name: &str) {
        if name.starts_with("__") && name.ends_with("__") {
            if let Some(h) = CLASS_SLOTS_HOOK.get() {
                h(cls, name);
            }
        }
    }

    /// The metaclass slot, falling back to `type` for any type that
    /// hasn't had one installed yet.
    pub fn metaclass_or_type(&self) -> Rc<TypeObject> {
        // A readied stock C type first re-checks its struct's live
        // `ob_type` for a raw `Py_SET_TYPE` metaclass re-seat (RFC 0076
        // WS5, see [`Self::c_ext_ptr`]); the hook installs any drift into
        // `self.metaclass` before the read below.
        let ext = self.c_ext_ptr.get();
        if ext != 0 {
            if let Some(h) = METACLASS_DRIFT_HOOK.get() {
                h(ext, self);
            }
        }
        let word = self.metaclass_word();
        if word.is_null() {
            return Rc::clone_shared(&crate::builtin_types::builtin_types().type_);
        }
        // SAFETY: an `Rc`'s one word, whose allocation stays (see
        // `metaclass_word`); the handle it is read through isn't dropped.
        let held = std::mem::ManuallyDrop::new(unsafe {
            std::mem::transmute::<*mut (), Rc<TypeObject>>(word)
        });
        Rc::clone_shared(&held)
    }

    /// The metaclass slot's one word, null for none. Every call of a class
    /// asks, and threads without the GIL would wait for each other at the
    /// cell's lock: the one writer, [`Self::set_metaclass`], stores a word,
    /// and what it replaces is never freed then.
    #[inline(always)]
    fn metaclass_word(&self) -> *mut () {
        const _: () = assert!(size_of::<Option<Rc<TypeObject>>>() == size_of::<usize>());
        // SAFETY: the cell's value is such a word, read whole.
        unsafe { std::sync::atomic::AtomicPtr::from_ptr(self.metaclass.as_ptr().cast()) }
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether [`Self::metaclass_or_type`] is `type` itself, without
    /// cloning the metaclass handle.
    #[inline]
    pub fn metaclass_is_type(&self) -> bool {
        if self.c_ext_ptr.get() != 0 {
            self.metaclass_drift();
        }
        let word = self.metaclass_word();
        let ty = &raw const crate::builtin_types::builtin_types().type_;
        // SAFETY: an `Rc` is one word (see `metaclass_word`).
        word.is_null() || word == unsafe { *ty.cast::<*mut ()>() }
    }

    /// [`Self::metaclass_is_type`]'s re-check of a readied C type's live
    /// metaclass (see [`Self::metaclass_or_type`]), out of line: the
    /// common class has no C struct, and the test then saves no register.
    #[cold]
    #[inline(never)]
    fn metaclass_drift(&self) {
        if let Some(h) = METACLASS_DRIFT_HOOK.get() {
            h(self.c_ext_ptr.get(), self);
        }
    }

    /// `True` when `self` is a subclass of `other` (including itself).
    pub fn is_subclass_of(&self, other: &TypeObject) -> bool {
        let other_ptr = std::ptr::from_ref::<TypeObject>(other);
        let found =
            |mro: &[Rc<TypeObject>]| mro.iter().any(|t| std::ptr::eq(Rc::as_ptr(t), other_ptr));
        // (As `metaclass_is_type`: a guard-free view when one is free.)
        // SAFETY: the view ends before anything else runs.
        if let Some(mro) = unsafe { self.mro.peek() } {
            return found(mro);
        }
        found(&self.mro.borrow())
    }

    /// Look up `name` in this type's MRO.
    pub fn lookup(&self, name: &str) -> Option<Object> {
        // Fast pass: allocation-free `StrKey` probes, walking the MRO
        // under its borrow. Holding the borrow across the probes is
        // safe while every class-dict key in the process is a plain
        // `str` — the comparisons are then pure native code and can
        // never re-enter Python to reassign `__bases__` mid-walk.
        if !crate::object::exotic_str_keys_possible() {
            return self.lookup_cached(name).map(|(v, _)| v);
        }
        let key = DictKey(Object::from_str(name));
        // Snapshot the MRO before walking it (CPython `_PyType_Lookup`
        // holds a strong reference for the same reason): a dict probe
        // can re-enter Python (`__eq__` on a non-string class-dict key)
        // and reassign `__bases__` mid-lookup. The in-flight lookup
        // must keep resolving against the *old* linearisation.
        let mro: Vec<Rc<TypeObject>> = self.mro.borrow().clone();
        for ty in mro.iter() {
            if let Some(v) = ty.dict.borrow().get(&key).cloned() {
                if ty.flags.is_builtin && crate::descr_registry::is_surface_only(&v) {
                    continue;
                }
                return Some(v);
            }
        }
        None
    }

    /// Like [`Self::lookup`], but also report the MRO entry that owns
    /// the attribute. Lets callers distinguish a dunder *supplied by a
    /// user class* from one inherited off a built-in (e.g. `object`'s
    /// identity `__hash__`).
    /// How this type resolves `dunder`, memoised until the type or a base
    /// changes. Hot paths that only need to know whether a dunder is
    /// overridden, and by whom, use this instead of an MRO lookup by name.
    #[inline]
    pub fn dunder(&self, dunder: Dunder) -> DunderInfo {
        let version = self.attr_version.peek();
        let slot = &self.dunder_memo[dunder as usize];
        let memo = slot.get();
        if memo & u64::from(DunderInfo::VALID) != 0 && memo >> 8 == version {
            return DunderInfo(memo as u8);
        }
        let info = DunderInfo::resolve(dunder, self.lookup_with_owner(dunder.name()));
        // (A dunder's resolution: no plain value.)
        slot.set(version.quiet() << 8 | u64::from(info.0));
        info
    }

    /// Mark a new class as a weak proxy's (see [`Self::weak_proxy`]).
    pub(crate) fn mark_weak_proxy(this: Rc<Self>) -> Rc<Self> {
        this.weak_proxy.set(true);
        this
    }

    /// Whether `inst.__class__` on an instance of this type is
    /// `object`'s descriptor answering the real class: neither
    /// `__class__` nor `__getattribute__` is overridden anywhere in the
    /// MRO. An `isinstance` miss then needs no `__class__` read.
    #[inline]
    pub fn class_attr_is_plain(&self) -> bool {
        self.dunder(Dunder::Class).object_owner()
            && self.dunder(Dunder::GetAttribute).object_owner()
    }

    /// Whether an extension's class is among the classes this one comes
    /// from, or it is an exception's, whose fields C reads.
    pub fn shaped_by_c(&self) -> bool {
        self.memo_verdict(Verdict::ShapedByC, "", || {
            self.flags.is_exception
                || self
                    .mro
                    .borrow()
                    .iter()
                    .any(|t| !t.flags.is_builtin && (t.c_ext_ptr.get() != 0 || t.from_c_spec.get()))
        })
    }

    /// Whether `x.__class__` of an instance (with no native body) of this
    /// class is just the class: [`Self::class_attr_is_plain`], of a class
    /// that isn't builtin (a builtin's instances, weak proxies among them,
    /// may answer otherwise), or of `super` itself, whose `super_getattro`
    /// serves `__class__` as the proxy's own class.
    pub fn class_read_is_plain(&self) -> bool {
        (!self.flags.is_builtin
            || std::ptr::eq(
                self,
                Rc::as_ptr(&crate::builtin_types::builtin_types().super_),
            ))
            && self.class_attr_is_plain()
    }

    pub fn lookup_with_owner(&self, name: &str) -> Option<(Object, Rc<TypeObject>)> {
        // Fast pass — see `lookup` for the gate rationale.
        if !crate::object::exotic_str_keys_possible() {
            let (v, idx) = self.lookup_cached(name)?;
            let owner = self.mro.borrow().get(idx)?.clone();
            return Some((v, owner));
        }
        let key = DictKey(Object::from_str(name));
        // Snapshot for reentrancy — see `lookup`.
        let mro: Vec<Rc<TypeObject>> = self.mro.borrow().clone();
        for ty in mro.iter() {
            if let Some(v) = ty.dict.borrow().get(&key).cloned() {
                if ty.flags.is_builtin && crate::descr_registry::is_surface_only(&v) {
                    continue;
                }
                return Some((v, ty.clone()));
            }
        }
        None
    }

    /// `compute()`, whether C makes the class's instances with the type's own
    /// slots alone: asked again only once the class or a base has changed.
    pub fn built_by_c(&self, compute: impl FnOnce() -> bool) -> bool {
        self.memo_verdict(Verdict::BuiltByC, "", compute)
    }

    /// A per-class yes/no verdict about `name`, memoized in the type
    /// cache until the class or a base changes: `compute` runs only on
    /// a miss, and must be a pure function of the class's attributes
    /// (it runs no Python code). Each [`Verdict`] family's entries live
    /// under the class's version with the family in its top byte, which
    /// no real version has (the dunder memo already keeps versions below
    /// 2**56), so they never answer an attribute lookup or another
    /// family's question.
    #[inline]
    pub(crate) fn memo_verdict(
        &self,
        family: Verdict,
        name: &str,
        compute: impl FnOnce() -> bool,
    ) -> bool {
        let ty = std::ptr::from_ref::<TypeObject>(self) as usize;
        let ver = self.bind_version.get() | (family as u64) << 56;
        // (The slot ignores the version's top byte: a family moves its
        // entries off the ones the attribute lookups use.)
        let h = type_cache::name_hash(name) ^ (family as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        match type_cache::probe(ty, ver, name, h) {
            Some(type_cache::Hit::Absent) => true,
            Some(type_cache::Hit::At { .. }) => false,
            None => {
                let verdict = compute();
                let hit = if verdict {
                    type_cache::Hit::Absent
                } else {
                    type_cache::Hit::At {
                        mro_idx: 0,
                        dict_idx: 0,
                    }
                };
                type_cache::fill(ty, ver, name, h, hit);
                verdict
            }
        }
    }

    /// The verdict [`Self::verdict_record`] recorded for `name` under the
    /// class's current version, if any.
    #[inline]
    pub(crate) fn verdict_cached(&self, family: Verdict, name: &str) -> Option<bool> {
        let ty = std::ptr::from_ref::<TypeObject>(self) as usize;
        let ver = self.bind_version.get() | (family as u64) << 56;
        let h = type_cache::name_hash(name) ^ (family as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        match type_cache::probe(ty, ver, name, h)? {
            type_cache::Hit::Absent => Some(true),
            type_cache::Hit::At { .. } => Some(false),
        }
    }

    /// Record a verdict observed (rather than computed, as
    /// [`Self::memo_verdict`] does) for `name` under the class's current
    /// version; the cache may forget it.
    pub(crate) fn verdict_record(&self, family: Verdict, name: &str, verdict: bool) {
        let ty = std::ptr::from_ref::<TypeObject>(self) as usize;
        let ver = self.bind_version.get() | (family as u64) << 56;
        let h = type_cache::name_hash(name) ^ (family as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let hit = if verdict {
            type_cache::Hit::Absent
        } else {
            type_cache::Hit::At {
                mro_idx: 0,
                dict_idx: 0,
            }
        };
        type_cache::fill(ty, ver, name, h, hit);
    }

    /// The plain-`str`-keys MRO walk behind [`Self::lookup`] and
    /// [`Self::lookup_with_owner`], fronted by the per-thread
    /// [`type_cache`]. Returns the value and the MRO index of its owner.
    #[inline]
    fn lookup_cached(&self, name: &str) -> Option<(Object, usize)> {
        let ty = std::ptr::from_ref::<TypeObject>(self) as usize;
        // (The cache holds each name's place, read again at every hit: a
        // value replaced in place leaves it standing.)
        let ver = self.shape_version.get();
        let h = type_cache::name_hash(name);
        match type_cache::probe(ty, ver, name, h) {
            Some(type_cache::Hit::Absent) => return None,
            Some(type_cache::Hit::At { mro_idx, dict_idx }) => {
                // (Guard-free views when they are free: nothing below runs
                // code before the value is cloned.)
                // SAFETY: both views end before anything else runs.
                if let Some(owner) =
                    unsafe { self.mro.peek() }.and_then(|m| m.get(mro_idx as usize))
                {
                    if let Some(d) = unsafe { owner.dict.peek() } {
                        if let Some((k, v)) = d.get_index(dict_idx as usize) {
                            if matches!(&k.0, Object::Str(s) if type_cache::name_eq(s, name)) {
                                return Some((v.clone(), mro_idx as usize));
                            }
                        }
                    }
                }
                let mro = self.mro.borrow();
                if let Some(owner) = mro.get(mro_idx as usize) {
                    let d = owner.dict.borrow();
                    if let Some((k, v)) = d.get_index(dict_idx as usize) {
                        if matches!(&k.0, Object::Str(s) if type_cache::name_eq(s, name)) {
                            return Some((v.clone(), mro_idx as usize));
                        }
                    }
                }
                // The slot moved under an unbumped mutation: fall through
                // to the walk, which refreshes the entry.
            }
            None => {}
        }
        // (Hashed once for the whole walk, through the memo.)
        let key = crate::object::StrKeyHashed {
            s: name,
            hash: type_cache::py_hash_of(name, h),
        };
        // The MRO's dictionaries probed through guard-free views where
        // they are free: nothing in the walk runs code (an exact-`str`
        // probe, a clone), and every view ends before the fill.
        // SAFETY: as above; the view ends with the walk.
        let found = match unsafe { self.mro.peek() } {
            Some(mro) => mro_walk(mro, &key),
            None => mro_walk(&self.mro.borrow(), &key),
        };
        if let Some((i, dict_idx, v)) = found {
            type_cache::fill(
                ty,
                ver,
                name,
                h,
                type_cache::Hit::At {
                    mro_idx: i as u32,
                    dict_idx: dict_idx as u32,
                },
            );
            return Some((v, i));
        }
        type_cache::fill(ty, ver, name, h, type_cache::Hit::Absent);
        None
    }

    pub fn class_name(&self) -> &str {
        &self.name
    }

    /// CPython `type_repr` name: `__module__.__qualname__`, with the
    /// module prefix omitted for `builtins` (so `<class 'int'>` but
    /// `<class 'collections.abc.Iterable'>` / `<class '__main__.Foo'>`).
    /// The `tp_name` CPython prints in "immutable type" errors: the
    /// dotted static-type spelling for built-ins and the frozen-stdlib
    /// stand-ins, the bare class name for a heap type frozen at runtime.
    pub fn immutable_type_display_name(&self) -> String {
        if self.frozen_heap_type.get() {
            self.name.clone()
        } else {
            self.qualified_display_name()
        }
    }

    /// `f` of [`Self::fully_qualified_name`], borrowed from the memo when
    /// it stands (no copy).
    pub fn with_fully_qualified_name<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        let ver = self.attr_version.get();
        let stamp = self.dict.try_borrow().map_or(0, |d| d.mutation_stamp());
        let tp_name = self.c_tp_name.get().map_or(0, |n| n.as_ptr() as usize);
        if let Ok(memo) = self.display_name_memo.try_borrow() {
            if let Some((v, s, t, name, main)) = &*memo {
                if *v == ver && *s == stamp && *t == tp_name && stamp != 0 {
                    let name = match name.strip_prefix("__main__.") {
                        Some(rest) if *main => rest,
                        _ => name,
                    };
                    return f(name);
                }
            }
        }
        f(&self.fully_qualified_name())
    }

    /// CPython's `_PyType_GetFullyQualifiedName(type, '.')` (the `%T`
    /// format): [`Self::qualified_display_name`], but without a
    /// `__main__` prefix either.
    pub fn fully_qualified_name(&self) -> String {
        let (full, main) = self.display_names();
        match full.strip_prefix("__main__.") {
            Some(rest) if main => rest.to_owned(),
            _ => full,
        }
    }

    /// `module.qualname` as CPython's `type_repr` prints it (no module for
    /// `builtins`).
    pub fn qualified_display_name(&self) -> String {
        self.display_names().0
    }

    /// [`Self::qualified_display_name`], and whether the module is
    /// `__main__`, memoized while the class's version, its dict's key
    /// layout and its C `tp_name` stand (a `__qualname__` assignment
    /// clears the memo).
    fn display_names(&self) -> (String, bool) {
        let ver = self.attr_version.get();
        let stamp = self.dict.try_borrow().map_or(0, |d| d.mutation_stamp());
        let tp_name = self.c_tp_name.get().map_or(0, |n| n.as_ptr() as usize);
        if let Ok(memo) = self.display_name_memo.try_borrow() {
            if let Some((v, s, t, name, main)) = &*memo {
                if *v == ver && *s == stamp && *t == tp_name && stamp != 0 {
                    return (name.clone(), *main);
                }
            }
        }
        let names = self.compute_display_names();
        if let Ok(mut memo) = self.display_name_memo.try_borrow_mut() {
            *memo = Some((ver, stamp, tp_name, names.0.clone(), names.1));
        }
        names
    }

    /// Forget [`Self::display_names`]'s memo (the class's qualified name
    /// changed under an unchanged version).
    pub(crate) fn forget_display_names(&self) {
        if let Ok(mut memo) = self.display_name_memo.try_borrow_mut() {
            *memo = None;
        }
    }

    fn compute_display_names(&self) -> (String, bool) {
        let dict = self.dict.borrow();
        // Only honour *string* entries — some built-in types carry a
        // `__qualname__`/`__module__` *property descriptor* (for their
        // instances) in the dict, which must not leak into the class
        // repr (`type(gen)` printing `<class '<property object>'>`).
        let as_str = |name: &'static str| match dict.get(&crate::object::StrKey(name)) {
            Some(Object::Str(s)) => Some(s.as_ref().to_owned()),
            _ => None,
        };
        // A *static* extension type carries no `__module__` dict entry
        // (CPython leaves it out so pickle's `whichmodule` scan works; RFC
        // 0075 WS8) — its module is the dotted prefix of the C `tp_name`,
        // exactly how CPython's `type_repr` → `type_module` derives it
        // (`<class 'numpy.timedelta64'>`, not `<class 'timedelta64'>`).
        let module = as_str("__module__").or_else(|| {
            let full = self.c_tp_name.get()?;
            let (m, _) = full.rsplit_once('.')?;
            Some(m.to_owned())
        });
        let qual = as_str("__qualname__")
            .or_else(|| self.qualname.borrow().clone())
            .unwrap_or_else(|| self.name.clone());
        let main = module.as_deref() == Some("__main__");
        let full = match module.as_deref() {
            None | Some("builtins") | Some("") => qual,
            Some(m) => {
                let mut s = String::with_capacity(m.len() + 1 + qual.len());
                s.push_str(m);
                s.push('.');
                s.push_str(&qual);
                s
            }
        };
        (full, main)
    }

    /// The name CPython's `tp_name`-based error text prints: the full
    /// dotted C `tp_name` for a bridged/static-emulating type
    /// (`'numpy.ndarray'`, `'re.Pattern'`), the bare `__name__` otherwise.
    pub fn error_tp_name(&self) -> String {
        match self.c_tp_name.get() {
            Some(full) => full.to_owned(),
            None => self.name.clone(),
        }
    }
}

/// Is `obj` a descriptor that describes a type's *instances* (rather than
/// being a plain class attribute)? Used by [`TypeObject::new_with_flags`]
/// to tell a getset/member `__qualname__` (which must stay in the dict)
/// from a class-body `__qualname__` string/value.
fn is_instance_descriptor(obj: &Object) -> bool {
    match obj {
        Object::Property(_) | Object::SlotDescriptor(_) => true,
        Object::Instance(inst) => {
            inst.cls().lookup("__get__").is_some()
                || inst.cls().lookup("__set__").is_some()
                || inst.cls().lookup("__delete__").is_some()
        }
        _ => false,
    }
}

fn compute_c3(
    self_ty: &Rc<TypeObject>,
    bases: &[Rc<TypeObject>],
    name: &str,
) -> Result<Vec<Rc<TypeObject>>, RuntimeError> {
    // One base (most classes, and `email`'s header classes made per
    // header): the class, then the base's MRO, which the merge below
    // would give one head at a time.
    if let [base] = bases {
        let mro = base.mro.borrow();
        let mut merged = Vec::with_capacity(mro.len() + 1);
        merged.push(self_ty.clone());
        merged.extend(mro.iter().cloned());
        return Ok(merged);
    }
    let mut lists: Vec<Vec<Rc<TypeObject>>> =
        bases.iter().map(|b| b.mro.borrow().clone()).collect();
    lists.push(bases.to_vec());
    let mut merged: Vec<Rc<TypeObject>> =
        Vec::with_capacity(1 + lists.iter().map(Vec::len).sum::<usize>());
    merged.push(self_ty.clone());
    loop {
        lists.retain(|l| !l.is_empty());
        if lists.is_empty() {
            break;
        }
        let mut chosen: Option<Rc<TypeObject>> = None;
        for list in &lists {
            let head = &list[0];
            let head_in_other_tails = lists
                .iter()
                .any(|other| other.iter().skip(1).any(|t| Rc::ptr_eq(t, head)));
            if !head_in_other_tails {
                chosen = Some(head.clone());
                break;
            }
        }
        let Some(c) = chosen else {
            // CPython `set_mro_error`: list each unmerged list's *head*
            // by `__name__`, in first-appearance order, deduplicated.
            let _ = name;
            let mut seen: Vec<String> = Vec::new();
            for list in &lists {
                if let Some(t) = list.first() {
                    if !seen.iter().any(|n| n == &t.name) {
                        seen.push(t.name.clone());
                    }
                }
            }
            return Err(type_error(format!(
                "Cannot create a consistent method resolution order (MRO) for bases {}",
                seen.join(", ")
            )));
        };
        merged.push(c.clone());
        for list in &mut lists {
            if let Some(h) = list.first() {
                if Rc::ptr_eq(h, &c) {
                    list.remove(0);
                }
            }
        }
    }
    Ok(merged)
}

/// The stable, layout-faithful C "inline body" a C-extension instance
/// owns once it has crossed into an extension that reads its fields at
/// fixed offsets (RFC 0045, wave 3). `0` means no body. `Send + Sync`
/// because the underlying [`Cell`] is.
///
/// Only a flag lives in the instance: the pointer itself sits in a
/// process-wide table keyed by the cell's address (which is stable while
/// the instance lives), since every instance would otherwise carry a word
/// that pure-Python code never uses. The flag answers the common "has no
/// body" question without a lookup, and says which kind of body it is: a C
/// struct, whose fields and slots an extension reads and writes, or the
/// identity box of an ordinary object that C was only ever given a pointer
/// to, which changes nothing about the object ([`Self::is_struct`]).
///
/// **Excluded from the structural clone of [`PyInstance`].** A cloned
/// instance is a *distinct* object that owns no body — most importantly
/// the wave-2 finalizer-resurrection net (`PyInstance::drop`) shallow-
/// copies a dying instance, and duplicating the raw body pointer there
/// would double-free it. `Clone` therefore yields the empty state; the
/// freshly-cloned instance lazily mints its own body if it ever crosses
/// into C again.
#[derive(Debug, Default)]
pub struct CBody(Cell<u8>);

/// The body pointers of the instances whose [`CBody`] flag is set, by the
/// flag's address.
static C_BODIES: crate::ptrmap::PtrMap = crate::ptrmap::PtrMap::new();

/// (Two instances' flags are never closer than the map's keys may be: an
/// instance's allocation also holds its two counts.)
const _: () = assert!(
    std::mem::size_of::<PyInstance>() + 2 * std::mem::size_of::<usize>()
        >= crate::ptrmap::KEY_SPACING
);

impl CBody {
    /// The body pointer (`0` when the instance has no faithful body).
    #[inline]
    pub fn get(&self) -> usize {
        if self.0.get() != 0 {
            C_BODIES.get(std::ptr::from_ref(self) as usize)
        } else {
            0
        }
    }

    /// Whether the instance has a body of either kind, which its death has
    /// to see to.
    #[inline]
    pub fn is_set(&self) -> bool {
        self.0.get() != 0
    }

    /// Whether the instance has a C struct for a body: the extension's type
    /// may have a say in anything that is done with it. (The flag's lowest
    /// bit, which compiled code tests.)
    #[inline]
    pub fn is_struct(&self) -> bool {
        self.0.get() & Self::STRUCT != 0
    }

    const STRUCT: u8 = 1;
    const BOX: u8 = 2;

    /// Record the body pointer this instance now owns (`0` forgets it).
    pub fn set(&self, p: usize) {
        self.record(p, Self::STRUCT);
    }

    /// Record the identity box this instance now owns.
    pub fn set_box(&self, p: usize) {
        self.record(p, Self::BOX);
    }

    #[inline(never)]
    fn record(&self, p: usize, kind: u8) {
        let key = std::ptr::from_ref(self) as usize;
        if p == 0 {
            if self.is_set() {
                C_BODIES.set(key, 0);
                self.0.set(0);
            }
        } else {
            C_BODIES.set(key, p);
            self.0.set(kind);
        }
    }
}

impl Clone for CBody {
    fn clone(&self) -> Self {
        CBody(Cell::new(0))
    }
}

/// Process-global hook that frees a C-extension instance's faithful
/// inline body. Registered once by `weavepy-capi` at interpreter init
/// (the same additive-hook pattern wave 2 used for
/// `register_traverse`/`register_clear`); inert in a pure-VM build, so a
/// run with no C extension loaded is byte-for-byte unchanged.
static INSTANCE_BODY_FREE: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

/// Register the faithful-instance-body free hook (RFC 0045, wave 3).
/// Idempotent — a second registration is ignored.
pub fn register_instance_body_free(f: fn(usize)) {
    let _ = INSTANCE_BODY_FREE.set(f);
}

/// What asks the C-API layer to keep an instance whose last reference in
/// the VM is going: `Err` gives the instance back, `Ok` says a C extension
/// holds references to its body, which the instance now belongs to.
type BodyKeep = fn(usize, Rc<PyInstance>) -> Result<(), Rc<PyInstance>>;
static INSTANCE_BODY_KEEP: std::sync::OnceLock<BodyKeep> = std::sync::OnceLock::new();

/// Register the hook [`keep_for_c`] calls. Idempotent.
pub fn register_instance_body_keep(f: BodyKeep) {
    let _ = INSTANCE_BODY_KEEP.set(f);
}

/// What an extension type's constructor made: an instance whose C
/// `tp_init` ran too, or what its `tp_new` returned when that is for the
/// general path to initialise.
#[derive(Debug)]
pub enum ExtBuilt {
    Done(Object),
    Made(Object),
}

/// The keywords of a call: names with their values, or the tuple of the
/// names and the values.
#[derive(Clone, Copy, Debug)]
pub enum ExtKw<'a> {
    Pairs(&'a [(String, Object)]),
    Named(&'a Object, &'a [Object]),
}

/// Calls `cls` through the C slots behind its `__new__` and (unless it's
/// `object`'s) its `__init__`, with one argument tuple for both, as
/// CPython's `type_call` does. `None` if either isn't a C slot.
type ExtConstruct = fn(
    &Rc<TypeObject>,
    &Rc<crate::object::BuiltinFn>,
    Option<&Rc<crate::object::BuiltinFn>>,
    &[Object],
    ExtKw<'_>,
) -> Option<Result<ExtBuilt, crate::error::RuntimeError>>;
static EXT_CONSTRUCT: std::sync::OnceLock<ExtConstruct> = std::sync::OnceLock::new();

/// Register the C-API layer's constructor. Idempotent.
pub fn register_ext_construct(f: ExtConstruct) {
    let _ = EXT_CONSTRUCT.set(f);
}

/// The C struct sizes that a class tells of itself: `__basicsize__`,
/// `__itemsize__`, `__dictoffset__`, and `__weakrefoffset__`.
#[derive(Clone, Copy, Debug)]
pub struct StructSizes {
    pub basic: i64,
    pub item: i64,
    pub dict: i64,
    pub weak: i64,
}

/// The sizes of a class that an extension defines.
type ExtSizes = fn(&Rc<TypeObject>) -> Option<StructSizes>;
static EXT_SIZES: std::sync::OnceLock<ExtSizes> = std::sync::OnceLock::new();

/// Register the C-API layer's [`ExtSizes`]. Idempotent.
pub fn register_ext_sizes(f: ExtSizes) {
    let _ = EXT_SIZES.set(f);
}

/// CPython 3.14's sizes of the built-in class `name`.
fn builtin_sizes(name: &str) -> Option<StructSizes> {
    let (basic, item, dict, weak) = match name {
        "object" => (16, 0, 0, 0),
        "type" => (936, 40, 264, 368),
        "int" | "bool" => (24, 4, 0, 0),
        "float" => (24, 0, 0, 0),
        "complex" => (32, 0, 0, 0),
        "tuple" => (32, 8, 0, 0),
        "str" => (64, 0, 0, 0),
        "bytes" => (33, 1, 0, 0),
        "bytearray" => (56, 0, 0, 0),
        "list" | "slice" | "super" => (40, 0, 0, 0),
        "dict" | "range" => (48, 0, 0, 0),
        "set" | "frozenset" => (200, 0, 0, 192),
        "property" => (64, 0, 0, 0),
        "staticmethod" | "classmethod" => (32, 0, 24, 0),
        "memoryview" => (144, 8, 0, 136),
        "BaseException" => (72, 0, 16, 0),
        "OSError" => (112, 0, 16, 0),
        _ => return None,
    };
    Some(StructSizes {
        basic,
        item,
        dict,
        weak,
    })
}

/// What the instances of `t` would take in CPython.
pub fn struct_sizes(t: &Rc<TypeObject>) -> StructSizes {
    if t.from_c_spec.get() || t.c_ext_ptr.get() != 0 {
        if let Some(sizes) = EXT_SIZES.get().and_then(|f| f(t)) {
            return sizes;
        }
    }
    if t.flags.is_builtin {
        if let Some(sizes) = builtin_sizes(&t.name) {
            return sizes;
        }
    }
    // (The base with the largest struct is the one that the class extends.)
    let mut sizes = StructSizes {
        basic: 16,
        item: 0,
        dict: 0,
        weak: 0,
    };
    for base in t.bases.borrow().iter() {
        let of = struct_sizes(base);
        if of.basic > sizes.basic {
            sizes = StructSizes {
                dict: if of.dict == 0 { sizes.dict } else { of.dict },
                weak: if of.weak == 0 { sizes.weak } else { of.weak },
                ..of
            };
        } else {
            sizes.dict = if sizes.dict == 0 { of.dict } else { sizes.dict };
            sizes.weak = if sizes.weak == 0 { of.weak } else { sizes.weak };
        }
    }
    if t.flags.is_builtin {
        sizes.basic = sizes.basic.max(32);
        return sizes;
    }
    let slots = t.slot_names.borrow();
    let named = slots
        .iter()
        .filter(|n| *n != "__dict__" && *n != "__weakref__")
        .count();
    sizes.basic += 8 * named as i64;
    if sizes.dict == 0 && t.has_managed_dict() {
        sizes.dict = -1;
    }
    if sizes.weak == 0 && sizes.item == 0 && t.adds_own_weakref() {
        sizes.weak = -32;
    }
    sizes
}

/// Whether a `__new__` is an extension's own `tp_new`.
type ExtNew = fn(&Rc<crate::object::BuiltinFn>) -> bool;
static EXT_NEW: std::sync::OnceLock<ExtNew> = std::sync::OnceLock::new();

/// Register the C-API layer's [`ExtNew`]. Idempotent.
pub fn register_ext_new(f: ExtNew) {
    let _ = EXT_NEW.set(f);
}

/// See [`ExtNew`].
pub(crate) fn is_ext_new(b: &Rc<crate::object::BuiltinFn>) -> bool {
    EXT_NEW.get().is_some_and(|f| f(b))
}

/// The base that the instances of `cls` get their layout from (CPython's
/// `tp_base`): the one whose built-in layout is the most derived.
fn layout_base(cls: &TypeObject) -> Option<Rc<TypeObject>> {
    let bases = cls.bases.borrow();
    let mut best = bases.iter().find(|b| b.name != "object")?.clone();
    for b in bases.iter() {
        match (b.solid_base(), best.solid_base()) {
            (Some(x), Some(y)) if x.is_subclass_of(&y) && !Rc::ptr_eq(&x, &y) => best = b.clone(),
            (Some(_), None) => best = b.clone(),
            _ => {}
        }
    }
    Some(best)
}

/// The built-in type that makes the instances of `cls`, a class made in Python
/// over it and an extension's type, where the class's `__new__` is the
/// extension type's and its own objects have no struct of their own: `type`
/// goes by `tp_new`, which a class inherits from the base with its layout
/// (`class C(Mixin, int)`).
pub(crate) fn made_by_layout(cls: &Rc<TypeObject>) -> Option<Rc<TypeObject>> {
    if cls.flags.is_builtin || cls.solid_base().is_none() {
        return None;
    }
    let (Object::Builtin(new), owner) = cls.lookup_with_owner("__new__")? else {
        return None;
    };
    if !is_ext_new(&new) || struct_sizes(&owner).basic > 16 {
        return None;
    }
    let mut at = cls.clone();
    while !at.flags.is_builtin {
        if at
            .dict
            .borrow()
            .contains_key(&crate::object::StrKey("__new__"))
        {
            return None;
        }
        at = layout_base(&at)?;
    }
    Some(at)
}

/// The class whose `__new__` has to be called for an instance of `cls` rather
/// than that of `of`, an extension's type: `of`'s would make an object
/// without the value that `cls` has from a built-in type (`tp_new_wrapper`).
pub fn new_is_unsafe(of: &Rc<TypeObject>, cls: &Rc<TypeObject>) -> Option<Rc<TypeObject>> {
    if cls.flags.is_builtin || cls.solid_base().is_none() || struct_sizes(of).basic > 16 {
        return None;
    }
    let (mut at, mut named) = (cls.clone(), cls.clone());
    while !at.flags.is_builtin {
        let own = at
            .dict
            .borrow()
            .get(&crate::object::StrKey("__new__"))
            .cloned();
        let base = layout_base(&at)?;
        match own {
            None => {}
            Some(Object::Builtin(b)) if is_ext_new(&b) => return None,
            Some(_) => named = base.clone(),
        }
        at = base;
    }
    (!of.is_subclass_of(&at)).then_some(named)
}

pub(crate) fn ext_construct() -> Option<ExtConstruct> {
    EXT_CONSTRUCT.get().copied()
}

/// Steps an extension type's iterator through the C slot behind its class's
/// `__next__`: `Ok(None)` is an end it had nothing to say about, which takes
/// no `StopIteration` to tell. `None` if that isn't a C slot.
type ExtNext = fn(
    &Rc<crate::object::BuiltinFn>,
    &Object,
) -> Option<Result<Option<Object>, crate::error::RuntimeError>>;
static EXT_NEXT: std::sync::OnceLock<ExtNext> = std::sync::OnceLock::new();

/// Register the C-API layer's step. Idempotent.
pub fn register_ext_next(f: ExtNext) {
    let _ = EXT_NEXT.set(f);
}

pub(crate) fn ext_next() -> Option<ExtNext> {
    EXT_NEXT.get().copied()
}

/// The C slot that steps over an extension type's instance as a sequence
/// (`sq_item`), to call on it and an index: `Unbound` past the last item (an
/// `IndexError` or a `StopIteration` of the slot's). `None` for a type
/// without one, or whose `__getitem__` might be another's by now (never a
/// static type's), unless the caller says that it isn't.
type ExtItem = fn(&Object, bool) -> Option<ExtDirect>;
static EXT_DIRECT: std::sync::OnceLock<ExtDirectOf> = std::sync::OnceLock::new();

/// How the C-API layer calls a C slot on its operands, in the order that C
/// takes them; and whether each reference among them is the call's own, so
/// that a list with no other is one that nothing else can see.
pub type ExtRun = fn(usize, &[Object], bool) -> Result<Object, crate::error::RuntimeError>;

/// A C slot behind a special method of an extension's type, for the VM to
/// call without going through the method.
#[derive(Clone, Copy, Debug)]
pub struct ExtDirect {
    pub run: ExtRun,
    pub slot: usize,
}

impl ExtDirect {
    #[inline(always)]
    pub(crate) fn call(self, args: &[Object]) -> Result<Object, crate::error::RuntimeError> {
        (self.run)(self.slot, args, false)
    }

    /// [`Self::call`] on operands that the caller owns, and releases once
    /// the call is over.
    #[inline(always)]
    pub(crate) fn call_own(self, args: &[Object]) -> Result<Object, crate::error::RuntimeError> {
        (self.run)(self.slot, args, true)
    }
}

/// The [`ExtDirect`] behind a special method found in the class of an
/// instance, the second argument, when it's the C-API layer's own for a slot
/// and may be called on the instances of that class; and whether the method
/// is a reflected operator's, whose instance is C's second operand.
pub type ExtDirectOf = fn(&Rc<crate::object::BuiltinFn>, &Object) -> Option<(ExtDirect, bool)>;

/// How the C-API layer calls an extension's function or callable object, the
/// first operand, whose [`ExtDirect::slot`] is the second, with keywords:
/// the positional arguments and then the keywords' values, and the tuple of
/// the names. All are the call's own, as [`ExtDirect::call_own`]'s are.
pub type ExtCallKw =
    fn(&Object, usize, &[Object], &Object) -> Result<Object, crate::error::RuntimeError>;
static EXT_CALL_KW: std::sync::OnceLock<ExtCallKw> = std::sync::OnceLock::new();

/// Register the C-API layer's [`ExtCallKw`]. Idempotent.
pub fn register_ext_call_kw(f: ExtCallKw) {
    let _ = EXT_CALL_KW.set(f);
}

#[cfg(feature = "jit")]
pub(crate) fn ext_call_kw() -> Option<ExtCallKw> {
    EXT_CALL_KW.get().copied()
}

/// Note that instances of the extension type `ty`, which is just being made,
/// have no `__dict__`, unless one of its bases gives them one.
pub fn forbid_dict(ty: &Rc<TypeObject>) {
    let gives = |b: &Rc<TypeObject>| {
        if b.flags.is_builtin {
            b.mro.borrow().iter().any(|t| {
                t.flags.is_exception || matches!(t.name.as_str(), "module" | "type" | "function")
            })
        } else {
            !b.forbids_dict
        }
    };
    if !ty.bases.borrow().iter().any(gives) {
        // SAFETY: nothing has seen the class yet, under the GIL.
        unsafe { (*Rc::as_ptr(ty).cast_mut()).forbids_dict = true };
    }
}

/// The keys of [`vm_key`]'s `EXT_` block, from its first.
const EXT_KEYS: usize = (vm_key::EXT_ABS - vm_key::EXT_BINOP + 1) as usize;

/// The C slots found behind an extension type's special methods, by their
/// `vm_key`, for the version of the class they were found in.
#[derive(Default)]
pub(crate) struct ExtTable(std::cell::Cell<Option<std::ptr::NonNull<ExtSlots>>>);

struct ExtSlots {
    ver: u64,
    slots: [Option<ExtDirect>; EXT_KEYS],
}

impl ExtTable {
    #[inline(always)]
    pub(crate) fn get(&self, ver: Peeked, key: u32) -> Option<ExtDirect> {
        // SAFETY: allocated by `note` and freed with the class; under the
        // GIL, and `note` leaves no reference behind.
        let t = unsafe { self.0.get()?.as_ref() };
        if ver != t.ver {
            return None;
        }
        t.slots[(key - vm_key::EXT_BINOP) as usize]
    }

    #[cold]
    pub(crate) fn note(&self, ver: u64, key: u32, slot: ExtDirect) {
        // (Threads that run at once would read it half written.)
        if crate::sync::cells_unguarded() {
            return;
        }
        let empty = || ExtSlots {
            ver,
            slots: [None; EXT_KEYS],
        };
        let mut t = self.0.get().unwrap_or_else(|| {
            let t = std::ptr::NonNull::from(Box::leak(Box::new(empty())));
            self.0.set(Some(t));
            t
        });
        // SAFETY: as `get`.
        let t = unsafe { t.as_mut() };
        if t.ver != ver {
            *t = empty();
        }
        t.slots[(key - vm_key::EXT_BINOP) as usize] = Some(slot);
    }
}

// SAFETY: written under the GIL alone, and not at all once threads run
// without it (see `note`), when what's there is only read.
unsafe impl Send for ExtTable {}
unsafe impl Sync for ExtTable {}

impl Drop for ExtTable {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: `note` made it, and nothing else frees it.
            drop(unsafe { Box::from_raw(t.as_ptr()) });
        }
    }
}

/// Register the C-API layer's [`ExtDirectOf`]. Idempotent.
pub fn register_ext_direct(f: ExtDirectOf) {
    let _ = EXT_DIRECT.set(f);
}

pub(crate) fn ext_direct() -> Option<ExtDirectOf> {
    EXT_DIRECT.get().copied()
}

static EXT_ITEM: std::sync::OnceLock<ExtItem> = std::sync::OnceLock::new();

/// Register the C-API layer's item slot. Idempotent.
pub fn register_ext_item(f: ExtItem) {
    let _ = EXT_ITEM.set(f);
}

pub(crate) fn ext_item() -> Option<ExtItem> {
    EXT_ITEM.get().copied()
}

/// The last reference to `inst`, which has a C body, is going: a reference
/// an extension took with the inlined `Py_INCREF`, to a pointer it was lent,
/// is one the VM never saw, and keeps the instance alive as it does in
/// CPython.
#[cold]
pub(crate) fn keep_for_c(inst: Rc<PyInstance>) -> Result<(), Rc<PyInstance>> {
    match INSTANCE_BODY_KEEP.get() {
        Some(keep) => keep(inst.c_body.get(), inst),
        None => Err(inst),
    }
}

/// Slot values stored separately from an instance's `__dict__`.
///
/// One tagged word, so that every instance (most have no slots) pays a
/// single word for the field:
///
/// - the address of [`EMPTY_SLOTS`]: no slots;
/// - a [`FixedHead`] block (tag `0`): the values of a layout shared
///   across instances (one owner for the names instead of a key per slot
///   per instance), in the same allocation as the layout's owner, an
///   unset slot holding `Unbound`;
/// - a boxed [`SlotData`] (tag [`TAG_KEYED`]): slots stored per key;
/// - a boxed packed value (tag [`TAG_PACKED`], see [`SlotData`]'s
///   former packed form, [`crate::stdlib::datetime_native::PackedSlots`]).
///
/// Every form's word is a readable address (the empty form's is a static
/// zero word), which compiled code relies on: it reads the first word of
/// the block before it has checked the tag, and a laid-out block's first
/// word is its layout's address, which no other form's word can match.
#[cfg(target_pointer_width = "64")]
pub struct SlotStorage {
    word: usize,
}

/// The tag bits of a [`SlotStorage`] word.
#[cfg(target_pointer_width = "64")]
const TAG_MASK: usize = 7;
/// A [`SlotStorage`] word's tag for a boxed [`SlotData`].
#[cfg(target_pointer_width = "64")]
const TAG_KEYED: usize = 1;
/// A [`SlotStorage`] word's tag for a boxed packed value.
#[cfg(target_pointer_width = "64")]
const TAG_PACKED: usize = 2;

/// The empty [`SlotStorage`]'s target: one zero word, which reads as no
/// layout.
#[cfg(target_pointer_width = "64")]
#[repr(C, align(8))]
struct EmptySlots(usize);

#[cfg(target_pointer_width = "64")]
static EMPTY_SLOTS: EmptySlots = EmptySlots(0);

/// The header of a laid-out [`SlotStorage`] block: the layout, followed
/// in the same allocation by one value per name.
#[cfg(target_pointer_width = "64")]
#[repr(C)]
struct FixedHead {
    layout: SharedSlice<DictKey>,
}

/// The `__slots__` layout a native caller found led by its names (see
/// [`SlotStorage::leading_memo`]): later calls compare the layout's word
/// instead of the names. The first such layout is kept for good, and
/// alive, so its word can't come back as another layout's (the classes
/// these callers serve have one layout, a subclass's aside).
#[derive(Debug, Default)]
pub struct LayoutMemo {
    word: std::sync::atomic::AtomicUsize,
}

impl LayoutMemo {
    pub const fn new() -> Self {
        LayoutMemo {
            word: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    #[inline(always)]
    fn word(&self) -> usize {
        self.word.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether a layout is remembered (it then stays for good).
    #[inline(always)]
    pub(crate) fn is_set(&self) -> bool {
        self.word() != 0
    }

    /// Remember `layout` if none is remembered yet and it leads with
    /// `names` (interned, as a layout's keys are).
    #[cold]
    #[inline(never)]
    fn note(&self, layout: &SharedSlice<DictKey>, names: &[&crate::shared_value::SharedStr]) {
        if self.word() != 0 {
            return;
        }
        let leads = layout.len() >= names.len()
            && layout.iter().zip(names).all(|(key, name)| {
                matches!(&key.0, Object::Str(s)
                    if crate::shared_value::SharedStr::ptr_eq(s, name))
            });
        let word = SharedSlice::word(layout);
        if leads
            && self
                .word
                .compare_exchange(
                    0,
                    word,
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                )
                .is_ok()
        {
            // Held for good (see above).
            std::mem::forget(layout.clone());
        }
    }
}

/// Where a laid-out block's values start.
#[cfg(target_pointer_width = "64")]
pub(crate) const SLOT_VALUES_AT: usize = std::mem::size_of::<FixedHead>();

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<SlotStorage>() == 8);
    assert!(SLOT_VALUES_AT == 8);
    assert!(std::mem::align_of::<Object>() <= 8);
    assert!(std::mem::align_of::<SlotData>() >= 8);
    assert!(std::mem::align_of::<crate::stdlib::datetime_native::PackedSlots>() >= 8);
};

/// Slots stored per key (a [`SlotStorage`]'s boxed form).
#[cfg(target_pointer_width = "64")]
#[derive(Debug, Clone)]
enum SlotData {
    Single {
        key: DictKey,
        value: Object,
    },
    Small(Vec<(DictKey, Object)>),
    /// Boxed, for instances with more than sixteen slots: inline it would
    /// enlarge every keyed form (a `DictData` is 72 bytes).
    Many(Box<DictData>),
}

/// A [`SlotStorage`]'s form, borrowed.
#[cfg(target_pointer_width = "64")]
enum SlotsRef<'a> {
    Empty,
    Fixed(&'a SharedSlice<DictKey>, &'a [Object]),
    Keyed(&'a SlotData),
    /// A natively built `datetime` or `decimal` value's fields, packed
    /// into words (see [`crate::stdlib::datetime_native::PackedSlots`]).
    /// Readers that need `&Object`s get a lazily built copy; any write
    /// first converts to the laid-out form.
    Packed(&'a crate::stdlib::datetime_native::PackedSlots),
}

/// A [`SlotStorage`]'s form, borrowed mutably.
#[cfg(target_pointer_width = "64")]
enum SlotsMut<'a> {
    Empty,
    Fixed(&'a mut SharedSlice<DictKey>, &'a mut [Object]),
    Keyed(&'a mut SlotData),
    /// (Read through [`SlotStorage::as_packed_mut`].)
    Packed,
}

// SAFETY: the storage owns its block exclusively, as the enum it replaces
// owned its fields; shared access is read-only.
#[cfg(target_pointer_width = "64")]
unsafe impl Send for SlotStorage {}
// SAFETY: as above.
#[cfg(target_pointer_width = "64")]
unsafe impl Sync for SlotStorage {}

#[cfg(target_pointer_width = "64")]
impl SlotStorage {
    #[inline(always)]
    fn empty_word() -> usize {
        std::ptr::from_ref(&EMPTY_SLOTS) as usize
    }

    /// The allocation layout of a laid-out block of `n` values.
    #[inline]
    fn fixed_alloc(n: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(SLOT_VALUES_AT + n * std::mem::size_of::<Object>(), 8)
            .expect("a slot block's size")
    }

    /// A laid-out block over `layout` whose values `fill(i)` makes.
    #[inline]
    fn fixed_with(layout: SharedSlice<DictKey>, mut fill: impl FnMut(usize) -> Object) -> Self {
        let n = layout.len();
        // SAFETY: every value is written.
        unsafe {
            Self::fixed_with_raw(layout, |values| {
                for i in 0..n {
                    values.add(i).write(fill(i));
                }
            })
        }
    }

    /// A laid-out block over `layout` whose values `write` initializes.
    ///
    /// # Safety
    ///
    /// `write` must initialize all `layout.len()` values at its pointer.
    #[inline]
    #[allow(clippy::cast_ptr_alignment)]
    unsafe fn fixed_with_raw(
        layout: SharedSlice<DictKey>,
        write: impl FnOnce(*mut Object),
    ) -> Self {
        let n = layout.len();
        // SAFETY: a nonzero size (the header); the caller writes the
        // values before the word is published.
        unsafe {
            let p = std::alloc::alloc(Self::fixed_alloc(n));
            if p.is_null() {
                std::alloc::handle_alloc_error(Self::fixed_alloc(n));
            }
            p.cast::<FixedHead>().write(FixedHead { layout });
            write(p.add(SLOT_VALUES_AT).cast::<Object>());
            Self { word: p as usize }
        }
    }

    /// A laid-out block holding `values` under `layout` (one per name).
    #[inline]
    fn fixed(layout: SharedSlice<DictKey>, values: impl IntoIterator<Item = Object>) -> Self {
        let mut values = values.into_iter();
        Self::fixed_with(layout, |_| values.next().expect("one value per name"))
    }

    #[inline]
    fn keyed(data: SlotData) -> Self {
        Self {
            word: Box::into_raw(Box::new(data)) as usize | TAG_KEYED,
        }
    }

    #[inline(always)]
    fn view(&self) -> SlotsRef<'_> {
        let w = self.word;
        // SAFETY: the word is one of the forms the type docs list, owned
        // by `self` and borrowed for its lifetime.
        unsafe {
            match w & TAG_MASK {
                0 if w == Self::empty_word() => SlotsRef::Empty,
                0 => {
                    let head = &*(w as *const FixedHead);
                    let values = std::slice::from_raw_parts(
                        (w + SLOT_VALUES_AT) as *const Object,
                        head.layout.len(),
                    );
                    SlotsRef::Fixed(&head.layout, values)
                }
                TAG_KEYED => SlotsRef::Keyed(&*((w & !TAG_MASK) as *const SlotData)),
                _ => SlotsRef::Packed(
                    &*((w & !TAG_MASK) as *const crate::stdlib::datetime_native::PackedSlots),
                ),
            }
        }
    }

    #[inline(always)]
    fn view_mut(&mut self) -> SlotsMut<'_> {
        let w = self.word;
        // SAFETY: as `view`, borrowed exclusively.
        unsafe {
            match w & TAG_MASK {
                0 if w == Self::empty_word() => SlotsMut::Empty,
                0 => {
                    let head = &mut *(w as *mut FixedHead);
                    let values = std::slice::from_raw_parts_mut(
                        (w + SLOT_VALUES_AT) as *mut Object,
                        head.layout.len(),
                    );
                    SlotsMut::Fixed(&mut head.layout, values)
                }
                TAG_KEYED => SlotsMut::Keyed(&mut *((w & !TAG_MASK) as *mut SlotData)),
                _ => SlotsMut::Packed,
            }
        }
    }

    /// The form's name, for tests.
    #[cfg(test)]
    fn form(&self) -> &'static str {
        match self.view() {
            SlotsRef::Empty => "empty",
            SlotsRef::Fixed(..) => "fixed",
            SlotsRef::Keyed(SlotData::Single { .. }) => "single",
            SlotsRef::Keyed(SlotData::Small(_)) => "small",
            SlotsRef::Keyed(SlotData::Many(_)) => "many",
            SlotsRef::Packed(_) => "packed",
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl Drop for SlotStorage {
    fn drop(&mut self) {
        let w = std::mem::replace(&mut self.word, Self::empty_word());
        // SAFETY: the storage owned the form its word names.
        unsafe {
            match w & TAG_MASK {
                0 if w == Self::empty_word() => {}
                0 => {
                    let p = w as *mut FixedHead;
                    let n = (&*p).layout.len();
                    std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(
                        (w + SLOT_VALUES_AT) as *mut Object,
                        n,
                    ));
                    std::ptr::drop_in_place(p);
                    std::alloc::dealloc(p.cast(), Self::fixed_alloc(n));
                }
                TAG_KEYED => drop(Box::from_raw((w & !TAG_MASK) as *mut SlotData)),
                _ => drop(Box::from_raw(
                    (w & !TAG_MASK) as *mut crate::stdlib::datetime_native::PackedSlots,
                )),
            }
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl Clone for SlotStorage {
    fn clone(&self) -> Self {
        match self.view() {
            SlotsRef::Empty => Self::default(),
            SlotsRef::Fixed(layout, values) => Self::fixed(layout.clone(), values.iter().cloned()),
            SlotsRef::Keyed(data) => Self::keyed(data.clone()),
            SlotsRef::Packed(p) => Self::from_packed(p.clone()),
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl std::fmt::Debug for SlotStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Is `key` the slot name `name`? (Interned names usually share the
/// probe's storage, settled without reading either length.)
#[inline(always)]
fn key_named(key: &DictKey, name: &crate::shared_value::SharedStr) -> bool {
    matches!(&key.0, Object::Str(stored)
        if crate::shared_value::SharedStr::ptr_eq(stored, name)
            || slot_name_eq(stored.as_ref(), name.as_ref()))
}

#[cfg(target_pointer_width = "64")]
/// `stored == name` for a slot name, without the call into `memcmp`.
/// Slot names are short (`_data`, `_head`, `x`) and almost always differ
/// in the first byte or the length, so the libc call — a PLT stub, a
/// dispatch on size and a return — costs more than the comparison it
/// performs. `collections.deque` reads three slots per operation, which
/// put `memcmp` at 8% of `deque_ops`.
#[inline(always)]
fn slot_name_eq(stored: &str, name: &str) -> bool {
    let (a, b) = (stored.as_bytes(), name.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let n = a.len();
    // (Two overlapping words cover every length from one word to two.)
    let word = |s: &[u8], at: usize| u64::from_ne_bytes(s[at..at + 8].try_into().unwrap());
    let half = |s: &[u8], at: usize| u32::from_ne_bytes(s[at..at + 4].try_into().unwrap());
    match n {
        // Past a couple of words the library routine's vector loop wins.
        17.. => a == b,
        8..=16 => word(a, 0) == word(b, 0) && word(a, n - 8) == word(b, n - 8),
        4..=7 => half(a, 0) == half(b, 0) && half(a, n - 4) == half(b, n - 4),
        _ => {
            let mut i = 0;
            while i < n {
                if a[i] != b[i] {
                    return false;
                }
                i += 1;
            }
            true
        }
    }
}

/// The slot names every raise populates (`args`, `__traceback__`, the
/// chaining links) and the commonest family fields, in [`common_slot_keys`]
/// order. `__traceback__` through `__suppress_context__` are [`ExcTail`]'s.
/// (`default_factory` is every `defaultdict`'s, set as it's built.)
const COMMON_SLOT_NAMES: [&str; 11] = [
    "args",
    "__traceback__",
    "__context__",
    "__cause__",
    "__suppress_context__",
    "message",
    "value",
    "msg",
    "name",
    "obj",
    "default_factory",
];

/// [`COMMON_SLOT_NAMES`], interned once.
fn common_slot_keys() -> &'static [Object; 11] {
    static KEYS: std::sync::OnceLock<[Object; 11]> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| COMMON_SLOT_NAMES.map(crate::stdlib::sys::intern_name))
}

/// A `BaseException` pseudo-slot, laid out at the end of every exception
/// instance's slots (see [`SlotStorage::exception`]).
#[derive(Clone, Copy)]
pub(crate) enum ExcTail {
    Traceback = 0,
    Context = 1,
    Cause = 2,
    SuppressContext = 3,
}

impl ExcTail {
    /// The pseudo-slot named `name`, if one is.
    pub(crate) fn of_name(name: &str) -> Option<Self> {
        Some(match name {
            "__traceback__" => Self::Traceback,
            "__context__" => Self::Context,
            "__cause__" => Self::Cause,
            "__suppress_context__" => Self::SuppressContext,
            _ => return None,
        })
    }

    /// The slot's name.
    pub(crate) fn name(self) -> &'static str {
        COMMON_SLOT_NAMES[1 + self as usize]
    }
}

/// The key for a newly populated slot `name`. The slots every raise
/// populates (`args`, `__traceback__`, the chaining links) share one
/// interned key each instead of allocating a string per exception.
pub(crate) fn slot_key(name: &str) -> DictKey {
    // (By length first: one comparison settles each common name.)
    let common = match name.len() {
        3 if name == "msg" => Some(7),
        3 if name == "obj" => Some(9),
        4 if name == "args" => Some(0),
        4 if name == "name" => Some(8),
        5 if name == "value" => Some(6),
        7 if name == "message" => Some(5),
        9 if name == "__cause__" => Some(3),
        11 if name == "__context__" => Some(2),
        13 if name == "__traceback__" => Some(1),
        15 if name == "default_factory" => Some(10),
        20 if name == "__suppress_context__" => Some(4),
        _ => None,
    };
    if let Some(i) = common {
        debug_assert_eq!(COMMON_SLOT_NAMES[i], name);
        return DictKey(common_slot_keys()[i].clone());
    }
    // Interned, as instance-dict keys are: a guard holding the interned
    // name settles a slot's key by identity, and no instance allocates
    // its own copy of the name.
    DictKey(crate::stdlib::sys::intern_name(name))
}

/// How many [`ExcTail`] pseudo-slots end an exception layout.
#[cfg(target_pointer_width = "64")]
const EXC_TAIL_LEN: usize = 4;

/// An `AttributeError`'s layout (`args`, `name`, `obj`, then the tail):
/// [`SlotStorage::laid_out_pair_mut`] knows its two fields' places.
#[cfg(target_pointer_width = "64")]
static EXC_NAME_OBJ_LAYOUT: std::sync::OnceLock<SharedSlice<DictKey>> = std::sync::OnceLock::new();

/// A plain exception's layout (`args`, then the tail), which a retired
/// exception's storage keeps for the next one (see
/// [`SlotStorage::unset_exception_args_mut`]).
#[cfg(target_pointer_width = "64")]
static EXC_PLAIN_LAYOUT: std::sync::OnceLock<SharedSlice<DictKey>> = std::sync::OnceLock::new();

/// The shared slot layout of an exception instance whose families' own
/// fields are `extra`: `args`, `extra`, then the [`ExcTail`] pseudo-slots,
/// which raising and chaining populate. `None` for a shape without one
/// (its slots are stored per key).
#[cfg(target_pointer_width = "64")]
fn exception_layout(extra: &[&'static str]) -> Option<SharedSlice<DictKey>> {
    type Layout = std::sync::OnceLock<SharedSlice<DictKey>>;
    static VALUE: Layout = Layout::new();
    static MSG: Layout = Layout::new();
    static NAME: Layout = Layout::new();
    static OS: Layout = Layout::new();
    static OS_FILE: Layout = Layout::new();
    static OS_FILES: Layout = Layout::new();
    let cell = match extra {
        [] => &EXC_PLAIN_LAYOUT,
        ["value"] => &VALUE,
        ["msg"] => &MSG,
        ["name", "obj"] => &EXC_NAME_OBJ_LAYOUT,
        ["name"] => &NAME,
        ["errno", "strerror"] => &OS,
        ["errno", "strerror", "filename"] => &OS_FILE,
        ["errno", "strerror", "filename", "filename2"] => &OS_FILES,
        _ => return None,
    };
    Some(
        cell.get_or_init(|| {
            std::iter::once("args")
                .chain(extra.iter().copied())
                .chain(COMMON_SLOT_NAMES[1..=EXC_TAIL_LEN].iter().copied())
                .map(slot_key)
                .collect::<Vec<_>>()
                .into()
        })
        .clone(),
    )
}

impl SlotStorage {
    /// The slots of a new exception instance: `args`, then its families'
    /// own fields `extra` (`StopIteration.value`, `AttributeError`'s
    /// `name` and `obj`), with the `BaseException` pseudo-slots laid out
    /// unset after them, so a raise stores its traceback and chaining
    /// links in place.
    pub(crate) fn exception<const N: usize>(
        args: Object,
        extra: [(&'static str, Object); N],
    ) -> Self {
        let names: [&'static str; N] = std::array::from_fn(|i| extra[i].0);
        #[cfg(target_pointer_width = "64")]
        if let Some(layout) = exception_layout(&names) {
            // Written in place: `args`, the fields, then the unset tail.
            let mut args = Some(args);
            let mut extra = extra.into_iter().map(|(_, v)| v);
            return Self::fixed_with(layout, |i| match i {
                0 => args.take().expect("`args` once"),
                i if i <= N => extra.next().expect("one value per field"),
                _ => Object::Unbound,
            });
        }
        let _ = names;
        let mut entries = Vec::with_capacity(N + 2);
        entries.push((slot_key("args"), args));
        entries.extend(extra.into_iter().map(|(k, v)| (slot_key(k), v)));
        Self::from_entries(entries)
    }

    /// Storage holding exactly `entries` (distinct `str` keys, in slot
    /// order), built in one step.
    pub fn from_entries(entries: Vec<(DictKey, Object)>) -> Self {
        Self::keyed(match entries.len() {
            0 => return Self::default(),
            1..=16 => SlotData::Small(entries),
            n => {
                let mut table =
                    DictData::with_capacity_and_hasher(n, crate::fasthash::FxBuildHasher);
                table.extend(entries);
                SlotData::Many(Box::new(table))
            }
        })
    }
}

#[cfg(target_pointer_width = "64")]
impl SlotStorage {
    /// Storage holding `values` under the shared slot names `layout`
    /// (distinct `str` keys, in slot order; one value per name).
    pub fn from_layout(layout: SharedSlice<DictKey>, values: Vec<Object>) -> Self {
        if layout.len() != values.len() {
            return Self::from_entries(layout.iter().cloned().zip(values).collect());
        }
        let mut values = std::mem::ManuallyDrop::new(values);
        // SAFETY: the values move into the block (one per name), and the
        // vector, emptied, frees only its buffer.
        unsafe {
            let src = values.as_ptr();
            let n = values.len();
            values.set_len(0);
            let out =
                Self::fixed_with_raw(layout, |dst| std::ptr::copy_nonoverlapping(src, dst, n));
            std::mem::ManuallyDrop::drop(&mut values);
            out
        }
    }

    /// [`Self::from_layout`] of exactly `N` values, written in place.
    #[inline]
    pub fn from_layout_array<const N: usize>(
        layout: SharedSlice<DictKey>,
        values: [Object; N],
    ) -> Self {
        if layout.len() != N {
            return Self::from_layout(layout, values.into());
        }
        let values = std::mem::ManuallyDrop::new(values);
        // SAFETY: the `N` values move into the block (one per name).
        unsafe {
            Self::fixed_with_raw(layout, |dst| {
                std::ptr::copy_nonoverlapping(values.as_ptr(), dst, N);
            })
        }
    }

    /// The first slot of storage laid out over the layout whose
    /// [`SharedSlice::word`] is `word` (not `0`, at least one name), read
    /// with no more than compiled code's own test.
    #[inline(always)]
    pub(crate) fn first_for_layout(&self, word: usize) -> Option<&Object> {
        let w = self.word;
        // SAFETY: as `values_for_layout`.
        unsafe {
            (w & TAG_MASK == 0 && (w as *const usize).read() == word)
                .then(|| &*((w + SLOT_VALUES_AT) as *const Object))
        }
    }

    /// Access native fields only when the shared layout is the same
    /// allocation. Equal user-defined slot names aren't sufficient.
    #[inline(always)]
    pub(crate) fn values_for_layout(&self, expected: &SharedSlice<DictKey>) -> Option<&[Object]> {
        let w = self.word;
        if w & TAG_MASK == 0 {
            // (Compiled code's test: the block's first word is the
            // layout's, which the empty form's zero word never is.)
            // SAFETY: every form's word is a readable address (see the
            // type docs); a match makes it a block laid out over
            // `expected`, which holds one value per name.
            unsafe {
                if (w as *const usize).read() == SharedSlice::word(expected) {
                    return Some(std::slice::from_raw_parts(
                        (w + SLOT_VALUES_AT) as *const Object,
                        expected.len(),
                    ));
                }
            }
            return None;
        }
        match self.as_packed() {
            Some(p) if SharedSlice::ptr_eq(p.layout(), expected) => Some(p.values()),
            _ => None,
        }
    }

    pub(crate) fn values_for_layout_mut(
        &mut self,
        expected: &SharedSlice<DictKey>,
    ) -> Option<&mut [Object]> {
        self.unpack();
        let w = self.word;
        // SAFETY: as `values_for_layout`, borrowed exclusively.
        unsafe {
            (w & TAG_MASK == 0 && (w as *const usize).read() == SharedSlice::word(expected)).then(
                || {
                    std::slice::from_raw_parts_mut(
                        (w + SLOT_VALUES_AT) as *mut Object,
                        expected.len(),
                    )
                },
            )
        }
    }

    /// Storage for an instance whose member slots, all unset, are laid
    /// out over `layout` (see [`TypeObject::fresh_slots`]). An unset slot
    /// holds `Unbound`, which every reader takes as absent.
    pub(crate) fn unset_over(layout: SharedSlice<DictKey>) -> Self {
        Self::fixed_with(layout, |_| Object::Unbound)
    }

    /// Whether this is the empty [`Default`] storage, which a reset to the
    /// default would only rebuild (through the enum's drop glue).
    #[inline(always)]
    pub(crate) fn is_empty_default(&self) -> bool {
        self.word == Self::empty_word()
    }

    /// A retired plain exception's storage (laid out as
    /// [`Self::exception`] lays a new one out, with nothing set): its
    /// `args` value, for a new exception to take in place of fresh
    /// storage. `None` for any other storage.
    #[inline]
    pub(crate) fn unset_exception_args_mut(&mut self) -> Option<&mut Object> {
        let SlotsMut::Fixed(layout, values) = self.view_mut() else {
            return None;
        };
        let plain = EXC_PLAIN_LAYOUT.get()?;
        if !SharedSlice::ptr_eq(layout, plain) {
            return None;
        }
        values.first_mut().filter(|v| matches!(v, Object::Unbound))
    }

    /// Whether this is a retired plain exception's storage (see
    /// [`Self::unset_exception_args_mut`]).
    #[inline]
    pub(crate) fn is_unset_exception(&self) -> bool {
        let SlotsRef::Fixed(layout, values) = self.view() else {
            return false;
        };
        EXC_PLAIN_LAYOUT
            .get()
            .is_some_and(|plain| SharedSlice::ptr_eq(layout, plain))
            && matches!(values.first(), Some(Object::Unbound))
    }

    /// Where the values lie and how many there are, when they are laid out
    /// over the layout whose [`SharedSlice::word`] is `layout`.
    #[inline(always)]
    pub(crate) fn parts_over(&self, layout: usize) -> Option<(*mut Object, usize)> {
        let w = self.word;
        // SAFETY: an untagged word names a laid-out block or the empty one
        // (whose head no layout's word matches); both are live.
        unsafe {
            (w & TAG_MASK == 0 && (w as *const usize).read() == layout).then(|| {
                (
                    (w + SLOT_VALUES_AT) as *mut Object,
                    (&*(w as *const FixedHead)).layout.len(),
                )
            })
        }
    }

    /// Where the values of a laid-out block lie.
    #[inline(always)]
    pub(crate) fn values_place(&self) -> *mut Object {
        (self.word + SLOT_VALUES_AT) as *mut Object
    }

    /// Empty the storage of a retiring instance whose values are all
    /// atomic (releasing them runs no code): laid-out values are unset in
    /// place, keeping their allocation for the next tenant (see
    /// [`Self::reuse_unset_over`]); any other form becomes the default.
    pub(crate) fn retire(&mut self) {
        if let SlotsMut::Fixed(_, values) = self.view_mut() {
            for v in values.iter_mut() {
                *v = Object::Unbound;
            }
        } else if !self.is_empty_default() {
            *self = Self::default();
        }
    }

    /// Lay a retired storage (see [`Self::retire`]) out over `layout`, all
    /// unset, reusing its values' allocation: `false` when it has none of
    /// that size (the caller builds fresh storage).
    #[inline]
    pub(crate) fn reuse_unset_over(&mut self, layout: &SharedSlice<DictKey>) -> bool {
        let SlotsMut::Fixed(own, values) = self.view_mut() else {
            return false;
        };
        if values.len() != layout.len() {
            return false;
        }
        if !SharedSlice::ptr_eq(own, layout) {
            *own = layout.clone();
        }
        debug_assert!(values.iter().all(|v| matches!(v, Object::Unbound)));
        true
    }

    /// Storage holding a natively packed value (see [`SlotsRef::Packed`]).
    pub(crate) fn from_packed(packed: crate::stdlib::datetime_native::PackedSlots) -> Self {
        Self {
            word: Box::into_raw(Box::new(packed)) as usize | TAG_PACKED,
        }
    }

    /// The packed value, while the storage still holds one.
    #[inline]
    pub(crate) fn as_packed(&self) -> Option<&crate::stdlib::datetime_native::PackedSlots> {
        let w = self.word;
        // SAFETY: the tag names a boxed packed value, owned by `self`.
        (w & TAG_MASK == TAG_PACKED).then(|| unsafe {
            &*((w & !TAG_MASK) as *const crate::stdlib::datetime_native::PackedSlots)
        })
    }

    /// [`Self::as_packed`], mutably.
    #[inline]
    pub(crate) fn as_packed_mut(
        &mut self,
    ) -> Option<&mut crate::stdlib::datetime_native::PackedSlots> {
        let w = self.word;
        // SAFETY: as `as_packed`, borrowed exclusively.
        (w & TAG_MASK == TAG_PACKED).then(|| unsafe {
            &mut *((w & !TAG_MASK) as *mut crate::stdlib::datetime_native::PackedSlots)
        })
    }

    /// Turn a packed storage into the laid-out form (before a slot is
    /// written).
    #[inline]
    fn unpack(&mut self) {
        if self.word & TAG_MASK == TAG_PACKED {
            self.unpack_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn unpack_slow(&mut self) {
        let w = std::mem::replace(&mut self.word, Self::empty_word());
        debug_assert_eq!(w & TAG_MASK, TAG_PACKED);
        // SAFETY: the word was a boxed packed value, now taken over.
        let p = unsafe {
            *Box::from_raw((w & !TAG_MASK) as *mut crate::stdlib::datetime_native::PackedSlots)
        };
        let layout = p.layout().clone();
        *self = Self::fixed(layout, p.into_values().into_vec());
    }

    /// Turn a laid-out storage into the per-key form (before a key is
    /// added or removed).
    fn unfix(&mut self) {
        self.unpack();
        if let SlotsMut::Fixed(layout, values) = self.view_mut() {
            let entries: Vec<(DictKey, Object)> = layout
                .iter()
                .cloned()
                .zip(
                    values
                        .iter_mut()
                        .map(|v| std::mem::replace(v, Object::Unbound)),
                )
                .filter(|(_, value)| !matches!(value, Object::Unbound))
                .collect();
            *self = Self::from_entries(entries);
        }
    }
}

#[cfg(not(target_pointer_width = "64"))]
impl SlotStorage {
    pub(crate) fn values_for_layout(&self, _expected: &SharedSlice<DictKey>) -> Option<&[Object]> {
        None
    }

    /// The first slot of storage laid out over the layout `word` names
    /// (the 64-bit variant's; none here).
    #[inline(always)]
    pub(crate) fn first_for_layout(&self, _word: usize) -> Option<&Object> {
        None
    }

    pub(crate) fn values_for_layout_mut(
        &mut self,
        _expected: &SharedSlice<DictKey>,
    ) -> Option<&mut [Object]> {
        None
    }

    /// Storage holding `values` under `layout` (see the 64-bit variant).
    pub fn from_layout(layout: SharedSlice<DictKey>, values: Vec<Object>) -> Self {
        Self::from_entries(layout.iter().cloned().zip(values).collect())
    }

    /// Empty storage (the 64-bit variant lays the slots out).
    pub(crate) fn unset_over(_layout: SharedSlice<DictKey>) -> Self {
        Self::default()
    }

    /// Never skipped here (see the 64-bit variant).
    #[inline(always)]
    pub(crate) fn is_empty_default(&self) -> bool {
        false
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub(crate) fn unset_exception_args_mut(&mut self) -> Option<&mut Object> {
        None
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub(crate) fn is_unset_exception(&self) -> bool {
        false
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub(crate) fn parts_over(&self, _layout: usize) -> Option<(*mut Object, usize)> {
        None
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub(crate) fn values_place(&self) -> *mut Object {
        std::ptr::null_mut()
    }

    /// Empty a retiring instance's storage (see the 64-bit variant).
    pub(crate) fn retire(&mut self) {
        *self = Self::default();
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub(crate) fn reuse_unset_over(&mut self, _layout: &SharedSlice<DictKey>) -> bool {
        false
    }

    /// [`Self::index_of`] (never laid out here; see the 64-bit variant).
    pub fn store_position(&self, name: &str) -> Option<u32> {
        self.index_of(name)
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub fn laid_out_mut(&mut self, _idx: usize, _name: &str) -> Option<&mut Object> {
        None
    }

    /// Storage holding a packed value's slots (stored per key here).
    pub(crate) fn from_packed(packed: crate::stdlib::datetime_native::PackedSlots) -> Self {
        let layout = packed.layout().clone();
        Self::from_layout(layout, packed.into_values().into_vec())
    }

    #[inline]
    pub(crate) fn as_packed(&self) -> Option<&crate::stdlib::datetime_native::PackedSlots> {
        None
    }

    #[inline]
    pub(crate) fn as_packed_mut(
        &mut self,
    ) -> Option<&mut crate::stdlib::datetime_native::PackedSlots> {
        None
    }
}

#[cfg(not(target_pointer_width = "64"))]
impl SlotStorage {
    /// Storage holding exactly `entries` (see the 64-bit variant).
    pub fn from_entries(entries: Vec<(DictKey, Object)>) -> Self {
        let mut table =
            DictData::with_capacity_and_hasher(entries.len(), crate::fasthash::FxBuildHasher);
        table.extend(entries);
        Self(table)
    }
}

#[cfg(target_pointer_width = "64")]
impl Default for SlotStorage {
    #[inline]
    fn default() -> Self {
        Self {
            word: Self::empty_word(),
        }
    }
}

#[cfg(target_pointer_width = "64")]
impl SlotStorage {
    /// The current ordered position of a populated slot. Positions can
    /// change after deletion or differ between instances of the same class.
    pub fn index_of(&self, name: &str) -> Option<u32> {
        let named = |key: &DictKey| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name));
        match self.view() {
            SlotsRef::Empty => None,
            SlotsRef::Keyed(SlotData::Single { key, .. }) => named(key).then_some(0),
            SlotsRef::Keyed(SlotData::Small(entries)) => entries
                .iter()
                .position(|(key, _)| named(key))
                .map(|index| index as u32),
            SlotsRef::Keyed(SlotData::Many(table)) => table
                .get_index_of(&crate::object::StrKey(name))
                .and_then(|index| u32::try_from(index).ok()),
            SlotsRef::Fixed(layout, values) => layout
                .iter()
                .position(named)
                .filter(|&i| !matches!(values[i], Object::Unbound))
                .map(|index| index as u32),
            SlotsRef::Packed(p) => p.layout().iter().position(named).map(|index| index as u32),
        }
    }

    /// [`Self::get_index`] with the common layout of a few `__slots__`
    /// members read in line (a cached member load's hot path).
    #[inline(always)]
    pub fn get_index_hot(&self, index: usize) -> Option<(&DictKey, &Object)> {
        if let SlotsRef::Keyed(SlotData::Small(entries)) = self.view() {
            return entries.get(index).map(|(key, value)| (key, value));
        }
        self.get_index(index)
    }

    /// Read an ordered entry. Callers caching an index must also validate
    /// its key; the class identity alone does not determine slot order.
    #[inline]
    pub fn get_index(&self, index: usize) -> Option<(&DictKey, &Object)> {
        match self.view() {
            SlotsRef::Keyed(SlotData::Single { key, value }) if index == 0 => Some((key, value)),
            SlotsRef::Keyed(SlotData::Small(entries)) => {
                entries.get(index).map(|(key, value)| (key, value))
            }
            SlotsRef::Keyed(SlotData::Many(table)) => table.get_index(index),
            SlotsRef::Fixed(layout, values) => layout
                .get(index)
                .zip(values.get(index))
                .filter(|(_, value)| !matches!(value, Object::Unbound)),
            SlotsRef::Packed(p) => p.layout().get(index).zip(p.values().get(index)),
            _ => None,
        }
    }

    #[inline]
    pub fn get_index_mut(&mut self, index: usize) -> Option<(&DictKey, &mut Object)> {
        self.unpack();
        match self.view_mut() {
            SlotsMut::Keyed(SlotData::Single { key, value }) if index == 0 => Some((&*key, value)),
            SlotsMut::Keyed(SlotData::Small(entries)) => {
                entries.get_mut(index).map(|(key, value)| (&*key, value))
            }
            SlotsMut::Keyed(SlotData::Many(table)) => table.get_index_mut(index),
            SlotsMut::Fixed(layout, values) => layout
                .get(index)
                .zip(values.get_mut(index))
                .filter(|(_, value)| !matches!(value, Object::Unbound)),
            _ => None,
        }
    }

    pub fn get(&self, name: &str) -> Option<&Object> {
        let named = |key: &DictKey| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name));
        match self.view() {
            SlotsRef::Keyed(SlotData::Single { key, value }) if named(key) => Some(value),
            SlotsRef::Keyed(SlotData::Small(entries)) => entries
                .iter()
                .find_map(|(key, value)| named(key).then_some(value)),
            SlotsRef::Keyed(SlotData::Many(table)) => table.get(&crate::object::StrKey(name)),
            SlotsRef::Fixed(layout, values) => layout
                .iter()
                .position(named)
                .and_then(|i| values.get(i))
                .filter(|value| !matches!(value, Object::Unbound)),
            SlotsRef::Packed(p) => p
                .layout()
                .iter()
                .position(named)
                .and_then(|i| p.values().get(i)),
            _ => None,
        }
    }

    /// `get(name)` with a position hint: one key compare when the slot
    /// sits at `idx` (the usual layout for a class whose `__init__`
    /// assigns its slots in a fixed order), the name scan otherwise.
    #[inline(always)]
    pub fn get_hinted(&self, idx: usize, name: &str) -> Option<&Object> {
        if let Some((DictKey(Object::Str(stored)), value)) = self.get_index(idx) {
            // Interned names usually share the probe's storage.
            if std::ptr::eq(stored.as_ptr(), name.as_ptr()) || slot_name_eq(stored.as_ref(), name) {
                return Some(value);
            }
        }
        self.get(name)
    }

    /// Where a store of slot `name` lands: its laid-out position (see
    /// [`Self::unset_over`]), set or not, else its populated position.
    pub fn store_position(&self, name: &str) -> Option<u32> {
        if let SlotsRef::Fixed(layout, _) = self.view() {
            if let Some(i) = layout.iter().position(
                |key| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name)),
            ) {
                return Some(i as u32);
            }
        }
        self.index_of(name)
    }

    /// The slot laid out for `name` at position `idx`, set or not (a
    /// store fills it): `None` unless the storage is laid out (see
    /// [`Self::unset_over`]) with `name` there.
    #[inline]
    pub fn laid_out_mut(&mut self, idx: usize, name: &str) -> Option<&mut Object> {
        let SlotsMut::Fixed(layout, values) = self.view_mut() else {
            return None;
        };
        match &layout.get(idx)?.0 {
            Object::Str(stored)
                if std::ptr::eq(stored.as_ptr(), name.as_ptr())
                    || slot_name_eq(stored.as_ref(), name) =>
            {
                values.get_mut(idx)
            }
            _ => None,
        }
    }

    /// `get_mut(name)` with a position hint (see [`Self::get_hinted`]).
    #[inline]
    pub fn get_hinted_mut(&mut self, idx: usize, name: &str) -> Option<&mut Object> {
        // One lookup at the hint. (The pointer ends the borrow, so the
        // name scan below can take its own.)
        let hit = match self.get_index_mut(idx) {
            Some((DictKey(Object::Str(stored)), value))
                if std::ptr::eq(stored.as_ptr(), name.as_ptr())
                    || slot_name_eq(stored.as_ref(), name) =>
            {
                Some(std::ptr::from_mut(value))
            }
            _ => None,
        };
        match hit {
            // SAFETY: the value lives in `self`, borrowed mutably for the
            // returned lifetime; no other reference to it exists.
            Some(value) => Some(unsafe { &mut *value }),
            None => self.get_mut(name),
        }
    }

    /// The values of the first `N` slots when they are named `names`, in
    /// order (the layout of an instance whose `__init__` assigns them in
    /// that order): one pass for a native method that reads several
    /// slots. `None` when the store is laid out otherwise.
    #[inline]
    pub fn leading<const N: usize>(
        &self,
        names: [&crate::shared_value::SharedStr; N],
    ) -> Option<[&Object; N]> {
        match self.view() {
            SlotsRef::Keyed(SlotData::Small(entries)) => {
                let entries = entries.get(..N)?;
                if !entries
                    .iter()
                    .zip(names)
                    .all(|((key, _), name)| key_named(key, name))
                {
                    return None;
                }
                Some(std::array::from_fn(|i| &entries[i].1))
            }
            SlotsRef::Fixed(layout, values) => {
                let (keys, values) = (layout.get(..N)?, values.get(..N)?);
                if !keys
                    .iter()
                    .zip(names)
                    .all(|(key, name)| key_named(key, name))
                {
                    return None;
                }
                if values.iter().any(|v| matches!(v, Object::Unbound)) {
                    return None;
                }
                Some(std::array::from_fn(|i| &values[i]))
            }
            SlotsRef::Packed(p) => {
                let (keys, values) = (p.layout().get(..N)?, p.values().get(..N)?);
                if !keys
                    .iter()
                    .zip(names)
                    .all(|(key, name)| key_named(key, name))
                {
                    return None;
                }
                Some(std::array::from_fn(|i| &values[i]))
            }
            _ => None,
        }
    }

    /// Whether the first `N` keys of a small store are the given
    /// interned names themselves (pointer identity, as attribute stores
    /// intern them).
    #[inline(always)]
    fn leads_with_interned<const N: usize>(
        &self,
        names: &[&crate::shared_value::SharedStr; N],
    ) -> bool {
        let SlotsRef::Keyed(SlotData::Small(entries)) = self.view() else {
            return false;
        };
        if entries.len() < N {
            return false;
        }
        let mut same = true;
        for (i, name) in names.iter().enumerate() {
            same &= matches!(&entries[i].0 .0, Object::Str(s)
                if crate::shared_value::SharedStr::ptr_eq(s, name));
        }
        same
    }

    /// [`Self::leading`] for its common shapes, inlined: a small store, or
    /// a `__slots__` layout, whose first `N` keys are the given interned
    /// names themselves (a layout's are interned, see [`slot_key`]). Any
    /// other shape takes the full comparison.
    #[inline(always)]
    pub fn leading_interned<const N: usize>(
        &self,
        names: [&crate::shared_value::SharedStr; N],
    ) -> Option<[&Object; N]> {
        if let SlotsRef::Fixed(layout, values) = self.view() {
            if let (Some(keys), Some(values)) = (layout.get(..N), values.get(..N)) {
                let mut same = true;
                for (key, name) in keys.iter().zip(names) {
                    same &= matches!(&key.0, Object::Str(s)
                        if crate::shared_value::SharedStr::ptr_eq(s, name));
                }
                if same && !values.iter().any(|v| matches!(v, Object::Unbound)) {
                    return Some(std::array::from_fn(|i| &values[i]));
                }
            }
            return self.leading(names);
        }
        if !self.leads_with_interned(&names) {
            return self.leading(names);
        }
        let SlotsRef::Keyed(SlotData::Small(entries)) = self.view() else {
            return None;
        };
        let base = entries.as_ptr();
        // SAFETY: the store holds at least `N` entries (checked above).
        Some(std::array::from_fn(|i| unsafe { &(*base.add(i)).1 }))
    }

    /// [`Self::leading_interned`] for a caller that remembers in `memo`
    /// the `__slots__` layout it found led by `names`: a store with
    /// that layout skips the names' comparison (a deque's methods and
    /// iterators run it at every call).
    #[inline(always)]
    pub fn leading_memo<const N: usize>(
        &self,
        memo: &LayoutMemo,
        names: [&crate::shared_value::SharedStr; N],
    ) -> Option<[&Object; N]> {
        if let SlotsRef::Fixed(layout, values) = self.view() {
            if SharedSlice::word(layout) == memo.word() {
                // (The memo's layout leads with `names`.)
                let values = values.get(..N)?;
                if values.iter().any(|v| matches!(v, Object::Unbound)) {
                    return None;
                }
                return Some(std::array::from_fn(|i| &values[i]));
            }
            memo.note(layout, &names);
        }
        self.leading_interned(names)
    }

    /// [`Self::leading_memo`]'s hit alone: the leading `N` values when the
    /// store's layout is the one `memo` remembers, which a caller can try
    /// before it has the names at hand. `None` otherwise (the caller then
    /// asks [`Self::leading_memo`] with them).
    #[inline(always)]
    pub fn leading_memo_hit<const N: usize>(&self, memo: &LayoutMemo) -> Option<[&Object; N]> {
        let SlotsRef::Fixed(layout, values) = self.view() else {
            return None;
        };
        if SharedSlice::word(layout) != memo.word() {
            return None;
        }
        let values = values.get(..N)?;
        if values.iter().any(|v| matches!(v, Object::Unbound)) {
            return None;
        }
        Some(std::array::from_fn(|i| &values[i]))
    }

    /// [`Self::leading_memo_hit`] without its test for unset values (the
    /// caller matches each value it reads).
    #[inline(always)]
    pub fn leading_memo_raw<const N: usize>(&self, memo: &LayoutMemo) -> Option<&[Object; N]> {
        let SlotsRef::Fixed(layout, values) = self.view() else {
            return None;
        };
        if SharedSlice::word(layout) != memo.word() {
            return None;
        }
        values.first_chunk()
    }

    /// [`Self::leading_memo_raw`], mutably.
    #[inline(always)]
    pub fn leading_memo_raw_mut<const N: usize>(
        &mut self,
        memo: &LayoutMemo,
    ) -> Option<&mut [Object; N]> {
        let SlotsMut::Fixed(layout, values) = self.view_mut() else {
            return None;
        };
        if SharedSlice::word(layout) != memo.word() {
            return None;
        }
        values.first_chunk_mut()
    }

    /// The first `N` values, mutably, when the store is laid out with
    /// `layout` itself (a native type's own instances, built over the
    /// layout it keeps): no name comparison. `None` for any other store,
    /// or one with an unset value among them.
    #[inline(always)]
    pub fn own_layout_mut<const N: usize>(
        &mut self,
        layout: &SharedSlice<DictKey>,
    ) -> Option<[&mut Object; N]> {
        let SlotsMut::Fixed(have, values) = self.view_mut() else {
            return None;
        };
        if SharedSlice::word(have) != SharedSlice::word(layout) {
            return None;
        }
        let values = values.get_mut(..N)?;
        if values.iter().any(|v| matches!(v, Object::Unbound)) {
            return None;
        }
        let base = values.as_mut_ptr();
        // SAFETY: `N` distinct in-range values, borrowed from `self` for
        // the result's lifetime.
        Some(std::array::from_fn(|i| unsafe { &mut *base.add(i) }))
    }
    /// [`Self::leading_memo_hit`], mutably.
    #[inline(always)]
    pub fn leading_memo_hit_mut<const N: usize>(
        &mut self,
        memo: &LayoutMemo,
    ) -> Option<[&mut Object; N]> {
        let SlotsMut::Fixed(layout, values) = self.view_mut() else {
            return None;
        };
        if SharedSlice::word(layout) != memo.word() {
            return None;
        }
        let values = values.get_mut(..N)?;
        if values.iter().any(|v| matches!(v, Object::Unbound)) {
            return None;
        }
        let base = values.as_mut_ptr();
        // SAFETY: `N` distinct in-range values, borrowed from `self` for
        // the result's lifetime.
        Some(std::array::from_fn(|i| unsafe { &mut *base.add(i) }))
    }

    /// [`Self::leading_memo`], mutably.
    #[inline(always)]
    pub fn leading_memo_mut<const N: usize>(
        &mut self,
        memo: &LayoutMemo,
        names: [&crate::shared_value::SharedStr; N],
    ) -> Option<[&mut Object; N]> {
        if let SlotsMut::Fixed(layout, values) = self.view_mut() {
            if SharedSlice::word(layout) == memo.word() {
                // (The memo's layout leads with `names`.)
                let values = values.get_mut(..N)?;
                if values.iter().any(|v| matches!(v, Object::Unbound)) {
                    return None;
                }
                let base = values.as_mut_ptr();
                // SAFETY: `N` distinct in-range values, borrowed from
                // `self` for the result's lifetime.
                return Some(std::array::from_fn(|i| unsafe { &mut *base.add(i) }));
            }
            memo.note(layout, &names);
        }
        self.leading_interned_mut(names)
    }

    /// [`Self::leading_interned`], mutably.
    #[inline(always)]
    pub fn leading_interned_mut<const N: usize>(
        &mut self,
        names: [&crate::shared_value::SharedStr; N],
    ) -> Option<[&mut Object; N]> {
        // A `__slots__` layout led by the names themselves (a deque's).
        if let SlotsMut::Fixed(layout, values) = self.view_mut() {
            if let (Some(keys), Some(values)) = (layout.get(..N), values.get_mut(..N)) {
                let mut same = true;
                for (key, name) in keys.iter().zip(names) {
                    same &= matches!(&key.0, Object::Str(s)
                        if crate::shared_value::SharedStr::ptr_eq(s, name));
                }
                if same && !values.iter().any(|v| matches!(v, Object::Unbound)) {
                    let base = values.as_mut_ptr();
                    // SAFETY: `N` distinct in-range values, borrowed from
                    // `self` for the result's lifetime.
                    return Some(std::array::from_fn(|i| unsafe { &mut *base.add(i) }));
                }
            }
            return self.leading_mut(names);
        }
        if !self.leads_with_interned(&names) {
            return self.leading_mut(names);
        }
        let SlotsMut::Keyed(SlotData::Small(entries)) = self.view_mut() else {
            return None;
        };
        let base = entries.as_mut_ptr();
        // SAFETY: the store holds at least `N` entries (checked above),
        // and each index yields a distinct entry.
        Some(std::array::from_fn(|i| unsafe { &mut (*base.add(i)).1 }))
    }

    /// [`Self::leading`], mutably.
    #[inline]
    pub fn leading_mut<const N: usize>(
        &mut self,
        names: [&crate::shared_value::SharedStr; N],
    ) -> Option<[&mut Object; N]> {
        self.unpack();
        let values: &mut [Object] = match self.view_mut() {
            SlotsMut::Keyed(SlotData::Small(entries)) => {
                let entries = entries.get_mut(..N)?;
                if !entries
                    .iter()
                    .zip(names)
                    .all(|((key, _), name)| key_named(key, name))
                {
                    return None;
                }
                let mut values = entries.iter_mut().map(|(_, value)| value);
                return Some(std::array::from_fn(|_| values.next().expect("N entries")));
            }
            SlotsMut::Fixed(layout, values) => {
                let keys = layout.get(..N)?;
                if !keys
                    .iter()
                    .zip(names)
                    .all(|(key, name)| key_named(key, name))
                {
                    return None;
                }
                let values = values.get_mut(..N)?;
                if values.iter().any(|v| matches!(v, Object::Unbound)) {
                    return None;
                }
                values
            }
            _ => return None,
        };
        let mut values = values.iter_mut();
        Some(std::array::from_fn(|_| values.next().expect("N values")))
    }

    /// Mutable access to a populated slot's value, by name.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut Object> {
        self.unpack();
        let named = |key: &DictKey| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name));
        match self.view_mut() {
            SlotsMut::Keyed(SlotData::Single { key, value }) if named(key) => Some(value),
            SlotsMut::Keyed(SlotData::Small(entries)) => entries
                .iter_mut()
                .find_map(|(key, value)| named(key).then_some(value)),
            SlotsMut::Keyed(SlotData::Many(table)) => table.get_mut(&crate::object::StrKey(name)),
            SlotsMut::Fixed(layout, values) => layout
                .iter()
                .position(named)
                .and_then(|i| values.get_mut(i))
                .filter(|value| !matches!(value, Object::Unbound)),
            _ => None,
        }
    }

    /// The place of the exception pseudo-slot `which` (holding `Unbound`
    /// while unset) in storage laid out over an exception layout (see
    /// [`Self::exception`]): one identity compare of the laid-out key.
    /// `None` for any other storage.
    #[inline]
    pub(crate) fn exc_tail_mut(&mut self, which: ExcTail) -> Option<&mut Object> {
        let SlotsMut::Fixed(layout, values) = self.view_mut() else {
            return None;
        };
        let i = layout.len().checked_sub(EXC_TAIL_LEN)? + which as usize;
        match (&layout[i].0, &common_slot_keys()[1 + which as usize]) {
            (Object::Str(laid), Object::Str(key))
                if crate::shared_value::SharedStr::ptr_eq(laid, key) =>
            {
                values.get_mut(i)
            }
            _ => None,
        }
    }

    /// [`Self::get`] of the exception pseudo-slot `which`: by its laid-out
    /// place (see [`Self::exc_tail_mut`]) when the storage has an
    /// exception layout, without comparing names.
    #[inline]
    pub(crate) fn exc_tail_get(&self, which: ExcTail) -> Option<&Object> {
        if let SlotsRef::Fixed(layout, values) = self.view() {
            if let Some(i) = layout.len().checked_sub(EXC_TAIL_LEN) {
                let i = i + which as usize;
                if let (Object::Str(laid), Object::Str(key)) =
                    (&layout[i].0, &common_slot_keys()[1 + which as usize])
                {
                    if crate::shared_value::SharedStr::ptr_eq(laid, key) {
                        return values.get(i).filter(|v| !matches!(v, Object::Unbound));
                    }
                }
            }
        }
        self.get(which.name())
    }

    /// [`Self::get`] of an exception's `args`: the first laid-out place
    /// when the storage has an exception layout (see [`Self::exception`]),
    /// without comparing names.
    #[inline]
    pub(crate) fn exc_args_get(&self) -> Option<&Object> {
        if let SlotsRef::Fixed(layout, values) = self.view() {
            if let (Some(DictKey(Object::Str(laid))), Object::Str(key)) =
                (layout.first(), &common_slot_keys()[0])
            {
                if crate::shared_value::SharedStr::ptr_eq(laid, key) {
                    return values.first().filter(|v| !matches!(v, Object::Unbound));
                }
            }
        }
        self.get("args")
    }

    /// [`Self::place_mut`] of the exception pseudo-slot `which`, by
    /// [`Self::exc_tail_mut`] when the storage has an exception layout.
    #[inline]
    pub(crate) fn exc_tail_place(&mut self, which: ExcTail) -> Option<&mut Object> {
        if self.exc_tail_mut(which).is_some() {
            return self.exc_tail_mut(which);
        }
        self.place_mut(which.name())
    }

    /// Where slot `name` lives: its laid-out place (holding `Unbound`
    /// while unset), else its populated slot. `None` when a store must
    /// add the slot.
    pub fn place_mut(&mut self, name: &str) -> Option<&mut Object> {
        self.unpack();
        let laid_out = match self.view() {
            SlotsRef::Fixed(layout, _) => Some(layout.iter().position(
                |key| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name)),
            )?),
            _ => None,
        };
        match laid_out {
            Some(i) => match self.view_mut() {
                SlotsMut::Fixed(_, values) => values.get_mut(i),
                _ => None,
            },
            None => self.get_mut(name),
        }
    }

    /// The laid-out places (holding `Unbound` while unset) of the two
    /// distinct slots `a` and `b`, when the storage's fixed layout holds
    /// both (an `AttributeError`'s `name` and `obj`). `None` otherwise.
    pub(crate) fn laid_out_pair_mut(
        &mut self,
        a: &str,
        b: &str,
    ) -> Option<(&mut Object, &mut Object)> {
        let SlotsMut::Fixed(layout, values) = self.view_mut() else {
            return None;
        };
        // (An `AttributeError`'s own layout: both places are fixed.)
        if a == "name"
            && b == "obj"
            && values.len() > 2
            && EXC_NAME_OBJ_LAYOUT
                .get()
                .is_some_and(|shared| SharedSlice::ptr_eq(layout, shared))
        {
            let (head, tail) = values.split_at_mut(2);
            return Some((&mut head[1], &mut tail[0]));
        }
        let pos = |name: &str| {
            layout.iter().position(
                |key| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name)),
            )
        };
        let (i, j) = (pos(a)?, pos(b)?);
        if i == j || values.len() != layout.len() {
            return None;
        }
        let (lo, hi) = (i.min(j), i.max(j));
        let (head, tail) = values.split_at_mut(hi);
        let (first, second) = (&mut head[lo], &mut tail[0]);
        Some(if i < j {
            (first, second)
        } else {
            (second, first)
        })
    }

    pub fn insert(&mut self, name: &str, value: Object) -> Option<Object> {
        self.insert_with_key(name, value, || slot_key(name))
    }

    /// Reuse an existing name allocation when populating a new slot.
    /// Updating a populated slot keeps its original key allocation.
    pub fn insert_shared(
        &mut self,
        name: &crate::shared_value::SharedStr,
        value: Object,
    ) -> Option<Object> {
        self.insert_with_key(name, value, || DictKey(Object::Str(name.clone())))
    }

    fn insert_with_key(
        &mut self,
        name: &str,
        value: Object,
        make_key: impl FnOnce() -> DictKey,
    ) -> Option<Object> {
        let named = |key: &DictKey| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name));
        self.unpack();
        if let SlotsMut::Fixed(layout, values) = self.view_mut() {
            // A laid-out name fills its slot, set or not.
            if let Some(i) = layout.iter().position(named) {
                let old = std::mem::replace(&mut values[i], value);
                return (!matches!(old, Object::Unbound)).then_some(old);
            }
            self.unfix();
        }
        match self.view_mut() {
            SlotsMut::Empty => {
                *self = Self::keyed(SlotData::Single {
                    key: make_key(),
                    value,
                });
                return None;
            }
            SlotsMut::Keyed(SlotData::Single { key, value: slot }) if named(key) => {
                return Some(std::mem::replace(slot, value));
            }
            SlotsMut::Keyed(SlotData::Small(entries)) => {
                if let Some((_, slot)) = entries.iter_mut().find(|(key, _)| named(key)) {
                    return Some(std::mem::replace(slot, value));
                }
                if entries.len() < 16 {
                    entries.push((make_key(), value));
                    return None;
                }
            }
            SlotsMut::Keyed(SlotData::Many(table)) => {
                // Updating a populated slot keeps its existing key allocation.
                if let Some(slot) = table.get_mut(&crate::object::StrKey(name)) {
                    return Some(std::mem::replace(slot, value));
                }
                table.insert(make_key(), value);
                return None;
            }
            _ => {}
        }
        let SlotsMut::Keyed(data) = self.view_mut() else {
            unreachable!("only populated single or small slots need promotion");
        };
        *data = match std::mem::replace(data, SlotData::Small(Vec::new())) {
            SlotData::Single {
                key,
                value: previous,
            } => SlotData::Small(vec![(key, previous), (make_key(), value)]),
            SlotData::Small(entries) => {
                let mut table = DictData::with_capacity_and_hasher(
                    entries.len() + 1,
                    crate::fasthash::FxBuildHasher,
                );
                for (key, previous) in entries {
                    table.insert(key, previous);
                }
                table.insert(make_key(), value);
                SlotData::Many(Box::new(table))
            }
            SlotData::Many(_) => {
                unreachable!("only populated single or small slots need promotion")
            }
        };
        None
    }

    pub fn remove(&mut self, name: &str) -> Option<Object> {
        let named = |key: &DictKey| matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), name));
        self.unpack();
        if let SlotsMut::Fixed(layout, values) = self.view_mut() {
            // A laid-out slot is unset in place.
            if let Some(i) = layout.iter().position(named) {
                let old = std::mem::replace(&mut values[i], Object::Unbound);
                return (!matches!(old, Object::Unbound)).then_some(old);
            }
        }
        self.unfix();
        match self.view_mut() {
            SlotsMut::Keyed(SlotData::Single { key, value }) if named(key) => {
                let old = std::mem::replace(value, Object::None);
                *self = Self::default();
                Some(old)
            }
            SlotsMut::Keyed(SlotData::Small(entries)) => entries
                .iter()
                .position(|(key, _)| named(key))
                .map(|index| entries.remove(index).1),
            SlotsMut::Keyed(SlotData::Many(table)) => {
                table.shift_remove(&crate::object::StrKey(name))
            }
            _ => None,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = (&DictKey, &Object)> {
        let (single, small, many, fixed) = match self.view() {
            SlotsRef::Empty => (None, None, None, None),
            SlotsRef::Keyed(SlotData::Single { key, value }) => {
                (Some((key, value)), None, None, None)
            }
            SlotsRef::Keyed(SlotData::Small(entries)) => (None, Some(entries), None, None),
            SlotsRef::Keyed(SlotData::Many(table)) => (None, None, Some(&**table), None),
            SlotsRef::Fixed(layout, values) => (None, None, None, Some((layout, values))),
            SlotsRef::Packed(p) => (None, None, None, Some((p.layout(), p.values()))),
        };
        single
            .into_iter()
            .chain(small.into_iter().flatten().map(|(key, value)| (key, value)))
            .chain(many.into_iter().flat_map(|table| table.iter()))
            .chain(
                fixed
                    .into_iter()
                    .flat_map(|(layout, values)| layout.iter().zip(values.iter())),
            )
            // (An unset laid-out slot.)
            .filter(|(_, value)| !matches!(value, Object::Unbound))
    }

    /// Call `f` on each populated slot, as [`Self::iter`] yields them, by
    /// a direct walk of the representation (the collector's traversal).
    #[inline]
    pub(crate) fn for_each_entry(&self, mut f: impl FnMut(&DictKey, &Object)) {
        let mut each = |k: &DictKey, v: &Object| {
            if !matches!(v, Object::Unbound) {
                f(k, v);
            }
        };
        match self.view() {
            SlotsRef::Empty => {}
            SlotsRef::Keyed(SlotData::Single { key, value }) => each(key, value),
            SlotsRef::Keyed(SlotData::Small(entries)) => {
                for (k, v) in entries {
                    each(k, v);
                }
            }
            SlotsRef::Keyed(SlotData::Many(table)) => {
                for (k, v) in table.iter() {
                    each(k, v);
                }
            }
            SlotsRef::Fixed(layout, values) => {
                for (k, v) in layout.iter().zip(values.iter()) {
                    each(k, v);
                }
            }
            SlotsRef::Packed(p) => {
                for (k, v) in p.layout().iter().zip(p.values().iter()) {
                    each(k, v);
                }
            }
        }
    }

    /// The slot values by representation, for the cycle collector's walk,
    /// which needs no names (strings, which can't take part in a cycle)
    /// and passes over an unset slot's [`Object::Unbound`] itself.
    #[inline]
    pub(crate) fn values_view(&self) -> SlotValues<'_> {
        match self.view() {
            SlotsRef::Empty => SlotValues::Values(&[]),
            SlotsRef::Keyed(SlotData::Single { value, .. }) => {
                SlotValues::Values(std::slice::from_ref(value))
            }
            SlotsRef::Keyed(SlotData::Small(entries)) => SlotValues::Pairs(entries),
            SlotsRef::Keyed(SlotData::Many(table)) => SlotValues::Table(table),
            SlotsRef::Fixed(_, values) => SlotValues::Values(values),
            SlotsRef::Packed(p) => SlotValues::Values(p.values()),
        }
    }
}

/// [`SlotStorage::values_view`]: a run of values, a run of name-value
/// pairs, or a table.
pub(crate) enum SlotValues<'a> {
    Values(&'a [Object]),
    Pairs(&'a [(DictKey, Object)]),
    Table(&'a DictData),
}

/// Slot storage for targets where an inline object pair would enlarge
/// every instance. An empty table allocates no backing storage.
#[cfg(not(target_pointer_width = "64"))]
#[derive(Debug, Clone, Default)]
pub struct SlotStorage(DictData);

#[cfg(not(target_pointer_width = "64"))]
impl SlotStorage {
    pub fn index_of(&self, name: &str) -> Option<u32> {
        self.0
            .get_index_of(&crate::object::StrKey(name))
            .and_then(|index| u32::try_from(index).ok())
    }

    #[inline]
    pub fn get_index(&self, index: usize) -> Option<(&DictKey, &Object)> {
        self.0.get_index(index)
    }

    #[inline]
    pub fn get_index_hot(&self, index: usize) -> Option<(&DictKey, &Object)> {
        self.0.get_index(index)
    }

    #[inline]
    pub fn get_index_mut(&mut self, index: usize) -> Option<(&DictKey, &mut Object)> {
        self.0.get_index_mut(index)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Object> {
        self.0.get_mut(&crate::object::StrKey(name))
    }

    pub fn get(&self, name: &str) -> Option<&Object> {
        self.0.get(&crate::object::StrKey(name))
    }

    /// The populated slot `name` (nothing is laid out here; see the
    /// 64-bit variant).
    pub fn place_mut(&mut self, name: &str) -> Option<&mut Object> {
        self.get_mut(name)
    }

    /// Never laid out here (see the 64-bit variant).
    pub(crate) fn laid_out_pair_mut(
        &mut self,
        _a: &str,
        _b: &str,
    ) -> Option<(&mut Object, &mut Object)> {
        None
    }

    /// Never laid out here (see the 64-bit variant).
    #[inline]
    pub(crate) fn exc_tail_mut(&mut self, _which: ExcTail) -> Option<&mut Object> {
        None
    }

    /// The populated pseudo-slot `which` (see the 64-bit variant).
    #[inline]
    pub(crate) fn exc_tail_place(&mut self, which: ExcTail) -> Option<&mut Object> {
        self.get_mut(which.name())
    }

    /// The populated pseudo-slot `which` (see the 64-bit variant).
    #[inline]
    pub(crate) fn exc_tail_get(&self, which: ExcTail) -> Option<&Object> {
        self.get(which.name())
    }

    /// The populated `args` (see the 64-bit variant).
    #[inline]
    pub(crate) fn exc_args_get(&self) -> Option<&Object> {
        self.get("args")
    }

    pub fn insert(&mut self, name: &str, value: Object) -> Option<Object> {
        self.insert_with_key(name, value, || slot_key(name))
    }

    /// Share the name allocation only for a newly populated slot.
    pub fn insert_shared(
        &mut self,
        name: &crate::shared_value::SharedStr,
        value: Object,
    ) -> Option<Object> {
        self.insert_with_key(name, value, || DictKey(Object::Str(name.clone())))
    }

    fn insert_with_key(
        &mut self,
        name: &str,
        value: Object,
        make_key: impl FnOnce() -> DictKey,
    ) -> Option<Object> {
        if let Some(slot) = self.0.get_mut(&crate::object::StrKey(name)) {
            return Some(std::mem::replace(slot, value));
        }
        self.0.insert(make_key(), value)
    }

    pub fn remove(&mut self, name: &str) -> Option<Object> {
        self.0.shift_remove(&crate::object::StrKey(name))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&DictKey, &Object)> {
        self.0.iter()
    }

    /// Call `f` on each populated slot.
    #[inline]
    pub(crate) fn for_each_entry(&self, mut f: impl FnMut(&DictKey, &Object)) {
        for (k, v) in self.0.iter() {
            f(k, v);
        }
    }

    /// The slot values, for the cycle collector's walk (see the 64-bit
    /// variant).
    #[inline]
    pub(crate) fn values_view(&self) -> SlotValues<'_> {
        SlotValues::Table(&self.0)
    }
}

/// An instance of a user-defined class.
///
/// `dict` mirrors CPython's `__dict__` — attribute writes land here
/// directly without descriptor checks (the slice doesn't have data
/// descriptors yet; see RFC 0010).
#[derive(Debug, Clone)]
pub struct PyInstance {
    /// The instance's type. Interior-mutable because Python permits
    /// `obj.__class__ = OtherClass` for layout-compatible heap types;
    /// read through [`PyInstance::cls`].
    pub class: RefCell<Rc<TypeObject>>,
    /// Instance attributes, allocated on the first write or exported handle.
    /// Reads through `get()` preserve the absence of an unused dictionary.
    pub dict: crate::inst_dict::InstDict,
    /// For instances of a subclass of an immutable built-in
    /// (`int`, `str`, `float`, `bytes`, `tuple`, …) this holds the
    /// underlying primitive value the instance *is* — the moral
    /// equivalent of CPython storing the C-level value in the object
    /// struct. Unset for ordinary objects. Set once — normally at
    /// construction (the wrapped builtins are themselves immutable), or
    /// on the first C-boundary crossing for a faithful C-built subtype
    /// body (numpy's `str_`/`bytes_`, whose value is stamped into the
    /// inline body by the extension's `tp_new` chain after allocation).
    /// Unwrapped by the numeric / comparison / hashing / conversion
    /// fast paths so e.g. `class C(int)` instances behave like real ints.
    pub native: crate::sync::OnceBox<Object>,
    /// Mirrors CPython 3.13's "inline values" state observable through
    /// `_testinternalcapi.has_inline_values`: starts `true` for ordinary
    /// instances (native fixed weakrefs start `false`) and is
    /// permanently cleared when the instance's `__dict__` is deleted or
    /// replaced wholesale (`del obj.__dict__` / `obj.__dict__ = d`).
    /// The capacity-overflow half of the state (too many attributes)
    /// is computed at query time from the dict size.
    pub inline_values: Cell<bool>,
    /// `__slots__` storage. CPython lays slot values out as C struct
    /// members *outside* the instance `__dict__`; we mirror that
    /// separation with a side table so `vars(obj)` never exposes slot
    /// values and `object.__getstate__` can report them separately.
    /// Empty and single-slot storage stays inline; two to eight slots
    /// use an ordered vector, and larger instances use an ordered table.
    pub slots: RefCell<SlotStorage>,
    /// Memoised Python `__hash__` result, populated lazily *only* for
    /// instances that wrap an **immutable** builtin value (an `int`/`str`/
    /// `tuple`/… subclass). Such an instance's value can't change, so its
    /// `__hash__` is genuinely constant and may be cached — which is what
    /// lets CPython's hash-table reuse (`set(dict)`, `dict.fromkeys(set)`,
    /// …) observe exactly one `__hash__` call per element
    /// (`test_set`/`test_dict` `test_do_not_rehash_dict_keys`). A plain
    /// `object` subclass with a side-effecting or conditionally-raising
    /// `__hash__` (test_dict's `BadHash`) wraps no native value and is
    /// never cached here, so it is re-invoked on every probe like CPython.
    pub hash_cache: crate::sync::CachedHash,
    /// One-shot "has `__del__` already run for this instance?" guard,
    /// mirroring [`crate::object::PyGenerator::finalize_ran`] and CPython's
    /// `_PyGC_FINALIZED` bit. Set by `Vm::invoke_finalizer` the moment the
    /// finalizer is dispatched; read by [`PyInstance`]'s `Drop` to decide
    /// whether the dying instance still needs its `__del__` resurrected onto
    /// the pending-finalizer queue.
    pub finalize_ran: Cell<bool>,
    /// Cycle-collector tracking is still deferred: the collector has
    /// never seen this instance, and it holds only atomic values (see
    /// [`crate::gc_trace::track_deferred_owner`]).
    ///
    /// The state lives here rather than in the `__dict__` so that an
    /// instance which never grows one can stay deferred — an attribute
    /// read or a method call must not conjure a dictionary. While a
    /// `__dict__` does exist it carries the owner record as well, so a
    /// mutation reached through the dict alone (`vars(obj)['x'] = y`)
    /// still starts tracking; the two are set and cleared together.
    pub deferred: Cell<bool>,
    /// The instance's slot in the cycle collector's registry, or
    /// [`crate::gc_trace::NO_SLOT`] while it isn't registered. The
    /// registry keeps no id index for instances: this field is how a
    /// collection finds an instance's entry, and how the instance's
    /// `Drop` removes it.
    pub gc_slot: crate::gc_trace::GcSlot,
    /// The stable C "inline body" this instance owns once it has crossed
    /// into a C extension that reads its fields at fixed `tp_basicsize`
    /// offsets (RFC 0045, wave 3). `0` for the overwhelmingly common case
    /// (pure-Python instances, and C instances that store state in
    /// `__dict__`). Freed exactly once, in [`PyInstance`]'s `Drop`, via
    /// the [`register_instance_body_free`] hook.
    pub c_body: CBody,
}

/// Per-thread freelist of retired deferred-tracking instances (see
/// [`PyInstance::try_recycle`]). Room for a second-tier activation's
/// whole table of call results (its soft limit, 512 pins, and a polling
/// stride past it), which a pressure exit releases at once: at 128 the
/// rest of each batch was freed and the next constructions allocated
/// afresh.
const INSTANCE_POOL_CAP: usize = 1024;

thread_local! {
    static INSTANCE_POOL: crate::gil::ReleaseUnderGil<std::cell::RefCell<Vec<Rc<PyInstance>>>> = const { crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new(Vec::new())) };
}

impl PyInstance {
    pub fn new(class: Rc<TypeObject>) -> Self {
        let slots = class.fresh_slots();
        Self::with_slots(class, slots)
    }

    /// An instance of `class` whose slot storage is `slots` (an exception's
    /// laid-out pseudo-slots, see [`SlotStorage::exception`]).
    pub(crate) fn with_slots(class: Rc<TypeObject>, slots: SlotStorage) -> Self {
        Self {
            class: RefCell::new(class),
            dict: crate::inst_dict::InstDict::new(),
            native: crate::sync::OnceBox::new(),
            inline_values: Cell::new(true),
            slots: RefCell::new(slots),
            hash_cache: crate::sync::CachedHash::new(None),
            finalize_ran: Cell::new(false),
            deferred: Cell::new(false),
            c_body: CBody::default(),
            gc_slot: crate::gc_trace::GcSlot::new(),
        }
    }

    /// Build an instance that wraps a primitive `native` value
    /// (subclass of `int`/`str`/…).
    pub fn with_native(class: Rc<TypeObject>, native: Object) -> Self {
        // (The collector knows a container's contents as the instance's.)
        if matches!(native, Object::List(_) | Object::Dict(_) | Object::Set(_)) {
            crate::gc_trace::untrack(&native);
        }
        let slots = class.fresh_slots();
        Self {
            class: RefCell::new(class),
            dict: crate::inst_dict::InstDict::new(),
            native: crate::sync::OnceBox::from(native),
            inline_values: Cell::new(true),
            slots: RefCell::new(slots),
            hash_cache: crate::sync::CachedHash::new(None),
            finalize_ran: Cell::new(false),
            deferred: Cell::new(false),
            c_body: CBody::default(),
            gc_slot: crate::gc_trace::GcSlot::new(),
        }
    }

    /// A plain instance whose cycle-collector tracking is deferred until
    /// it could hold a non-atomic value (see
    /// [`crate::gc_trace::track_deferred_owner`]).
    ///
    /// No `__dict__` is published: an instance that only ever reads class
    /// attributes or calls methods keeps CPython's cold-instance shape,
    /// and [`Self::dict_shared`] installs the owner record if and when a
    /// dictionary is actually needed.
    pub fn new_deferred(class: Rc<TypeObject>) -> Rc<Self> {
        let hint = class
            .inst_dict_hint
            .load(std::sync::atomic::Ordering::Relaxed) as usize;
        if let Some(mut inst) = INSTANCE_POOL.with(|p| p.borrow_mut().pop()) {
            // Recycled: every field was reset by `try_recycle`; only the
            // class changes. A pooled instance keeps whatever dict it
            // was retired with, already cleared and carrying the record.
            if let Some(m) = Rc::get_mut(&mut inst) {
                class.reset_slots(m.slots.get_mut());
                *m.class.get_mut() = class;
                m.deferred.set(true);
                if hint > 0 {
                    if let Some(dict) = m.dict.published() {
                        if let Ok(mut d) = dict.try_borrow_mut() {
                            if d.capacity() < hint {
                                d.map_mut_atomic_store().reserve(hint);
                            }
                        }
                    }
                }
                return inst;
            }
        }
        let inst = Rc::new(Self::new(class));
        inst.deferred.set(true);
        inst
    }

    /// [`Self::new_deferred`] of a built-in's subclass, around the payload
    /// `native`, an atomic value.
    pub(crate) fn new_deferred_native(class: Rc<TypeObject>, native: Object) -> Rc<Self> {
        let inst = Self::new_deferred(class);
        let set = inst.native.set(native);
        debug_assert!(set.is_ok(), "a pooled instance has no payload");
        inst
    }

    /// The instance `__dict__`, created on demand.
    ///
    /// A dictionary born while tracking is still deferred carries the
    /// owner record, so a mutation that reaches it without going through
    /// the instance — `vars(obj)['x'] = y`, or a handle kept from
    /// `obj.__dict__` — still starts tracking through the write barrier
    /// on [`crate::object::DictData`]'s `DerefMut`.
    pub fn dict_shared(&self) -> Rc<RefCell<DictData>> {
        self.dict_cell();
        self.dict.share()
    }

    /// The instance `__dict__` cell, created on demand and carrying the
    /// owner record while tracking is deferred.
    ///
    /// Every path in the core VM that may materialise a *user* instance's
    /// dictionary goes through here rather than through `LazyArc`'s
    /// `Deref`, which would publish one with no record and leave the
    /// write barrier unable to find the owner. (The stdlib's
    /// native-backed objects are never deferred, so a record-free
    /// dictionary is the right answer for them.)
    #[inline]
    #[track_caller]
    pub fn dict_cell(&self) -> &RefCell<DictData> {
        self.dict.get_or_init(|| {
            // Class ownership and its allocation hint matter only when the
            // dictionary is first published. Existing dictionaries need only
            // LazyArc's acquiring pointer load, even for deferred instances.
            let data = if self.deferred.get() {
                let owner = std::ptr::from_ref(self) as usize;
                let hint = self
                    .cls()
                    .inst_dict_hint
                    .load(std::sync::atomic::Ordering::Relaxed) as usize;
                DictData::deferred_for_capacity(owner, hint)
            } else {
                DictData::default()
            };
            Rc::new(RefCell::new(data))
        })
    }

    /// Retire a dying deferred-tracking instance into the per-thread
    /// pool for `new_deferred` (CPython's per-type freelist), or drop it.
    /// The caller established that `obj` is its only reference, the
    /// instance is still deferred and owns no C body.
    pub fn try_recycle(inst: Rc<Self>) {
        if let Err(inst) = Self::recycle(inst) {
            // (A plain drop: the caller found no finalizer owed.)
            crate::rc::drop_arc(Rc::into_arc(inst));
        }
    }

    /// [`Self::try_recycle`], handing back an instance it doesn't pool
    /// (whose state may be partly reset: it is dying) for the caller to
    /// free without its last-release hook, which may be what called this.
    pub(crate) fn recycle(mut inst: Rc<Self>) -> Result<(), Rc<Self>> {
        // SAFETY: the caller holds the only reference.
        if unsafe { &*inst.class.as_ptr() }.native_kind.get() != 0 {
            return crate::stdlib::datetime_native::recycle(inst);
        }
        // A full pool (the program discards more instances than it makes
        // through the pool) takes nothing: skip the reset.
        let room = INSTANCE_POOL
            .try_with(|p| p.try_borrow().is_ok_and(|p| p.len() < INSTANCE_POOL_CAP))
            .unwrap_or(false);
        if !room {
            return Err(inst);
        }
        let Some(m) = Rc::get_mut(&mut inst) else {
            return Err(inst);
        };
        let owner = std::ptr::from_ref(&*m) as usize;
        // (A payload goes with the instance's other values, below, unless it
        // may hold more: that one dies as usual.)
        if m.native.get().is_some_and(|n| !n.is_gc_atomic())
            || m.finalize_ran.get()
            || m.c_body.get() != 0
        {
            return Err(inst);
        }
        if !m.deferred.get() {
            // A tracked instance (see `dies_young_and_plainly`) leaves its
            // young set and runs the death hooks `Drop` would; its values
            // may be containers, whose release queues any finalizer it
            // reaches rather than running it. One that grew a `__dict__`
            // dies as usual: its tenant would start with a published dict,
            // which every attribute store then goes through. (Checked
            // before the hooks run, which `Drop` would run again.)
            let slot = m.gc_slot.get();
            if !m.gc_slot.is_young() || m.dict.published().is_some() {
                return Err(inst);
            }
            // (Leaving clears the slot.)
            crate::gc_trace::forget_instance(m, slot);
            let cls_addr = Rc::as_ptr(m.class.get_mut()) as usize;
            crate::stdlib::handle_table::on_instance_death(m, cls_addr);
            crate::weakref_registry::on_death(owner as u64);
        }
        // Clearing the split values (atomic ones, for a deferred instance)
        // runs no code. The allocation stays for the next tenant.
        m.dict.split_mut().reset();
        drop(m.native.take());
        // An instance that never grew a `__dict__` is the common case
        // now and needs no reset; one that did keeps it for the next
        // tenant, cleared and carrying a fresh owner record.
        if let Some(dict) = m.dict.published() {
            // The dict must be private too: `vars(obj)` / `obj.__dict__`
            // hand out the same `Arc`, and a holder must keep seeing the
            // dead instance's attributes, not the next tenant's.
            if m.dict.strong_count() != 1 {
                return Err(inst);
            }
            // Reset in place: values are atomic, so clearing runs no code
            // that could observe the instance.
            let Ok(mut d) = dict.try_borrow_mut() else {
                return Err(inst);
            };
            if d.capacity() > 32 {
                drop(d);
                return Err(inst);
            }
            d.map_mut_atomic_store().clear();
            d.reset_deferred_owner(owner);
        }
        m.slots.get_mut().retire();
        m.inline_values.set(true);
        m.deferred.set(true);
        m.hash_cache = crate::sync::CachedHash::new(None);
        // A pooled instance must not keep its class alive (a transient
        // class is collected as soon as its last instance dies).
        *m.class.get_mut() = crate::builtin_types::builtin_types().object_.clone();
        let mut inst = Some(inst);
        // (A thread whose locals are being torn down pools nothing.)
        let _ = INSTANCE_POOL.try_with(|p| {
            if let Ok(mut p) = p.try_borrow_mut() {
                if p.len() < INSTANCE_POOL_CAP {
                    p.extend(inst.take());
                }
            }
        });
        match inst {
            None => Ok(()),
            Some(inst) => Err(inst),
        }
    }

    /// Whether tracking is still deferred (the `__dict__` carries the
    /// owner record).
    #[inline]
    pub fn is_gc_deferred(&self) -> bool {
        self.deferred.get()
    }

    /// Whether the last reference to this instance may simply be
    /// dropped (or the instance recycled): tracking is still deferred,
    /// so it holds only atomic values and has no weakref or collector
    /// handle; it owns no C body; and its class gained no `__del__`
    /// since it was born.
    #[inline]
    pub fn dies_by_plain_drop(&self) -> bool {
        if self.c_body.get() != 0 {
            return false;
        }
        // (A guard-free view when one is free; it ends before anything
        // else runs.)
        // SAFETY: as above.
        if let Some(cls) = unsafe { self.class.peek() } {
            return self.class_lets_die_plainly(cls);
        }
        let Ok(cls) = self.class.try_borrow() else {
            return false;
        };
        self.class_lets_die_plainly(&cls)
    }

    /// Whether a dying instance that was tracked may still go back to the
    /// pool (see [`Self::recycle`]): it's in the young set, not the
    /// collector's registry, owns no C body and no published `__dict__`,
    /// and its plain Python class owes no finalizer. (The caller checks
    /// there's no weak reference.)
    #[inline]
    pub fn dies_young_and_plainly(&self) -> bool {
        if self.c_body.get() != 0 || !self.gc_slot.is_young() || self.dict.published().is_some() {
            return false;
        }
        // SAFETY: as in `dies_by_plain_drop`.
        unsafe { self.class.peek() }
            .is_some_and(|cls| cls.native_kind.get() == 0 && !cls.instances_need_finalize())
    }

    /// [`Self::dies_by_plain_drop`]'s verdict for the class `cls`.
    fn class_lets_die_plainly(&self, cls: &TypeObject) -> bool {
        if cls.native_kind.get() != 0 {
            // Never tracked; see `stdlib::datetime_native::plain_drop_ok`.
            return !cls.instances_need_finalize()
                && crate::stdlib::datetime_native::plain_drop_ok(self);
        }
        self.is_gc_deferred() && !cls.instances_need_finalize()
    }

    /// Drop the deferred-tracking record without tracking (the instance
    /// is being tracked by other means, or is dying).
    #[inline]
    pub(crate) fn clear_deferred_tracking(&self) {
        self.deferred.set(false);
        if let Some(d) = self.dict.published() {
            match d.try_borrow() {
                Ok(d) => {
                    d.take_deferred_owner();
                }
                // A live mutable borrow: the mutator has already taken
                // the record through `DerefMut`; nothing else sets it.
                Err(_) => {}
            }
        }
    }

    /// Leave a new instance to be tracked when it first holds a value that
    /// could close a cycle.
    pub fn defer_tracking(&self) {
        self.deferred.set(true);
    }

    /// Track a deferred instance now (no-op otherwise).
    pub fn ensure_gc_tracked(&self) {
        if !self.deferred.get() {
            return;
        }
        // Retire the dict's copy of the record so the write barrier does
        // not track a second time, then track from the instance itself —
        // which works whether or not a `__dict__` was ever created.
        if let Some(d) = self.dict.published() {
            if let Ok(d) = d.try_borrow() {
                d.take_deferred_owner();
            }
        }
        self.deferred.set(false);
        crate::gc_trace::track_cleared_instance(self);
    }

    /// Whether the instance's `__dict__` is its own dict payload (a dict
    /// subclass after `self.__dict__ = self`): one dict, which the
    /// instance holds twice.
    #[inline]
    pub(crate) fn dict_is_own_payload(&self) -> bool {
        matches!(
            (self.native.get(), self.dict.published()),
            (Some(Object::Dict(p)), Some(d)) if std::ptr::eq(Rc::as_ptr(p), d)
        )
    }

    /// Make `dict` itself the instance's `__dict__` (`obj.__dict__ = d`),
    /// for an instance the collector already tracks: the dictionary it
    /// replaces is kept until the instance dies ([`retire_instance_dict`]),
    /// emptied first when nothing else holds it, as CPython frees it.
    /// `false`, having changed nothing, when the instance's split values
    /// are borrowed.
    pub(crate) fn adopt_dict(&self, dict: Rc<RefCell<DictData>>) -> bool {
        // SAFETY: the replaced dictionary is retired below, which keeps it
        // until the instance dies.
        let Ok((old, values)) = (unsafe { self.dict.adopt(dict) }) else {
            return false;
        };
        let mut spilled = None;
        if let Some(old) = old {
            // (Its deferred-tracking record named this instance.)
            // SAFETY: only the atomic record is touched (as `drop` reads
            // it past a borrow).
            unsafe { (*old.as_ptr()).take_deferred_owner() };
            if Rc::strong_count(&old) == 1 {
                if let Ok(mut d) = old.try_borrow_mut() {
                    spilled = Some(std::mem::take(&mut *d));
                }
            }
            retire_instance_dict(self, old);
        }
        // (Released last: a finalizer they run sees the new dictionary.)
        drop(values);
        drop(spilled);
        true
    }

    /// A value is about to be stored outside the `__dict__` (a slot):
    /// track a deferred instance unless the value is atomic.
    #[inline]
    pub fn note_slot_store(&self, value: &Object) {
        if !value.is_gc_atomic() {
            self.ensure_gc_tracked();
        }
    }

    /// The instance's current class (honours `__class__` assignment).
    #[inline]
    pub fn cls(&self) -> Rc<TypeObject> {
        self.class.borrow().clone()
    }

    /// `f` of the instance's current class, which is lent for that.
    #[inline]
    pub fn with_cls<R>(&self, f: impl FnOnce(&Rc<TypeObject>) -> R) -> R {
        f(&self.class.borrow())
    }

    /// [`Self::cls`] without the cell's borrow bookkeeping, under
    /// [`Self::cls_raw`]'s conditions.
    #[inline]
    pub(crate) fn cls_shared(&self) -> Rc<TypeObject> {
        debug_assert!(!crate::gil::free_threading_enabled());
        // SAFETY: as `cls_raw`: no writer can run during the read.
        unsafe { (*self.class.as_ptr()).clone() }
    }

    /// The class, read without the cell's borrow bookkeeping: for the
    /// leaf burst, which runs under the GIL (it is off in free-threaded
    /// mode) with no Python code in flight — `__class__` assignment, the
    /// cell's only writer, is a plain store between bytecodes. The
    /// reference must not outlive the current instruction.
    #[inline]
    pub(crate) fn cls_raw(&self) -> &TypeObject {
        debug_assert!(!crate::gil::free_threading_enabled());
        // SAFETY: see above — no writer can run while the burst reads.
        unsafe { &*self.class.as_ptr() }
    }

    /// How this instance's class resolves `dunder` (see
    /// [`TypeObject::dunder`]).
    #[inline]
    pub fn class_dunder(&self, dunder: Dunder) -> DunderInfo {
        if crate::gil::free_threading_enabled() {
            self.cls().dunder(dunder)
        } else {
            self.cls_raw().dunder(dunder)
        }
    }

    /// The member slot at position `i` of the class's slot layout (see
    /// [`TypeObject::fresh_slots`]), while this instance's slots are laid
    /// out over its own class's layout and that slot is set: the name
    /// there is fixed for as long as the class lives, so a caller that
    /// proved it once needs no name check again.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`].
    #[inline(always)]
    pub(crate) unsafe fn laid_out_slot(&self, i: usize) -> Option<&Object> {
        let layout = self.cls_raw().slot_layout.get()?.as_ref()?;
        // SAFETY: forwarded contract.
        let v = unsafe { self.slots.peek() }?
            .values_for_layout(layout)?
            .get(i)?;
        (!matches!(v, Object::Unbound)).then_some(v)
    }

    /// [`Self::laid_out_slot`] for a caller that has tested
    /// `sync::cells_unguarded` itself, at a position recorded for the
    /// class as it is, in the form compiled code reads: an instance whose
    /// slots are stored another way answers `None`.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_guarded`]; `i` is a position in the
    /// class's slot layout.
    #[inline(always)]
    pub(crate) unsafe fn laid_out_slot_guarded(&self, i: usize) -> Option<&Object> {
        let layout = self.cls_raw().slot_layout.get()?.as_ref()?;
        // SAFETY: forwarded contract: the storage holds a value per name.
        unsafe {
            let first = self
                .slots
                .peek_guarded()?
                .first_for_layout(SharedSlice::word(layout))?;
            let v = &*std::ptr::from_ref(first).add(i);
            (!matches!(v, Object::Unbound)).then_some(v)
        }
    }

    /// [`Self::laid_out_slot`], set or not: what a store to the member
    /// would replace.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek`].
    #[inline(always)]
    pub(crate) unsafe fn laid_out_slot_any(&self, i: usize) -> Option<&Object> {
        let layout = self.cls_raw().slot_layout.get()?.as_ref()?;
        // SAFETY: forwarded contract.
        unsafe { self.slots.peek() }?
            .values_for_layout(layout)?
            .get(i)
    }

    /// [`Self::laid_out_slot`] for a store of a value of atomicity
    /// `atomic`, set or not (a store fills an unset member): the write
    /// barrier runs first (a non-atomic value starts tracking a deferred
    /// instance), then the member's place.
    ///
    /// # Safety
    ///
    /// As [`crate::sync::GilCell::peek_mut`].
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub(crate) unsafe fn laid_out_slot_mut(&self, i: usize, atomic: bool) -> Option<&mut Object> {
        let layout = self.cls_raw().slot_layout.get()?.as_ref()?;
        if !atomic && self.deferred.get() {
            self.ensure_gc_tracked();
        }
        // SAFETY: forwarded contract.
        unsafe { self.slots.peek_mut() }?
            .values_for_layout_mut(layout)?
            .get_mut(i)
    }

    /// Where [`Self::laid_out_slot`] finds member slot `name` on this
    /// instance: its position in the class's slot layout, when the
    /// instance's slots are laid out over it (set or not), and the
    /// layout's word (see [`SharedSlice::word`]), which names it for as
    /// long as the class lives.
    pub(crate) fn laid_out_position(&self, name: &str) -> Option<(u32, usize)> {
        let cls = self.cls();
        let layout = cls.slot_layout.get()?.as_ref()?;
        let slots = self.slots.try_borrow().ok()?;
        slots.values_for_layout(layout)?;
        let i = layout
            .iter()
            .position(|k| matches!(&k.0, Object::Str(s) if s.as_ref() == name))?;
        Some((u32::try_from(i).ok()?, SharedSlice::word(layout)))
    }

    /// Re-point the instance at a new class (`obj.__class__ = C`).
    pub fn set_cls(&self, class: Rc<TypeObject>) {
        let was = self.class.replace(class);
        // (Another thread may be reading it: see `cls_free`.)
        if crate::sync::threads_started() {
            std::mem::forget(was);
        }
    }

    /// The instance's class, read without its lock while other threads run:
    /// a class that [`Self::set_cls`] replaces then is never freed.
    #[inline(always)]
    pub(crate) fn cls_free(&self) -> &TypeObject {
        use std::sync::atomic::{AtomicPtr, Ordering::Acquire};
        const _: () = assert!(size_of::<Rc<TypeObject>>() == size_of::<usize>());
        // SAFETY: the cell holds one word, the class's reference, which
        // points at a live class for as long as the instance lives (see
        // above); and `Rc::as_ptr` of a reference that is only looked at.
        unsafe {
            let word = AtomicPtr::<()>::from_ptr(self.class.as_ptr().cast()).load(Acquire);
            let held =
                std::mem::ManuallyDrop::new(std::mem::transmute::<*mut (), Rc<TypeObject>>(word));
            &*Rc::as_ptr(&held)
        }
    }

    /// Read slot `name` from the side table (a `__slots__` member).
    /// Keys in the side table are always plain `Str` (only `slot_set`
    /// writes it), so the allocation-free probe is authoritative.
    pub fn slot_get(&self, name: &str) -> Option<Object> {
        self.slots.borrow().get(name).cloned()
    }

    /// [`Self::slot_get`] of an exception pseudo-slot (see
    /// `SlotStorage::exc_tail_get`).
    pub(crate) fn exc_tail_get(&self, which: ExcTail) -> Option<Object> {
        self.slots.borrow().exc_tail_get(which).cloned()
    }

    /// An exception's `__traceback__`, `__context__` and `__cause__`, read
    /// in place for `f`: `None` where its slots are borrowed.
    pub(crate) fn exc_links<R>(
        &self,
        f: impl FnOnce(Option<&Object>, Option<&Object>, Option<&Object>) -> R,
    ) -> Option<R> {
        let s = self.slots.try_borrow().ok()?;
        // (One look at the layout for the three: each `exc_tail_get`
        // checks its own laid-out key.)
        if let SlotsRef::Fixed(layout, values) = s.view() {
            if let Some(i) = layout.len().checked_sub(EXC_TAIL_LEN) {
                let keys = common_slot_keys();
                let laid = |k: usize| {
                    matches!(
                        (&layout[i + k].0, &keys[1 + k]),
                        (Object::Str(laid), Object::Str(key))
                            if crate::shared_value::SharedStr::ptr_eq(laid, key)
                    )
                };
                if laid(0) && laid(1) && laid(2) {
                    let at = |k: usize| values.get(i + k).filter(|v| !matches!(v, Object::Unbound));
                    return Some(f(at(0), at(1), at(2)));
                }
            }
        }
        Some(f(
            s.exc_tail_get(ExcTail::Traceback),
            s.exc_tail_get(ExcTail::Context),
            s.exc_tail_get(ExcTail::Cause),
        ))
    }

    /// The message (`None` without one) of an exception that has only that, and
    /// at most a traceback and an `AttributeError`'s `name` and `obj`, which it
    /// loses: an instance to raise again as if it were new. `None`, with
    /// nothing done, for any other.
    pub fn exception_renewed(&self) -> Option<Object> {
        if self.dict.has_any() {
            return None;
        }
        let about = std::ptr::eq(
            self.cls_raw(),
            Rc::as_ptr(&crate::builtin_types::builtin_types().attribute_error),
        );
        let mut slots = self.slots.try_borrow_mut().ok()?;
        for (k, v) in slots.iter() {
            // (Most are unset.)
            if matches!(v, Object::Unbound) {
                continue;
            }
            let Object::Str(k) = &k.0 else {
                return None;
            };
            let known = match (&**k, v) {
                ("args" | "__traceback__", _) => true,
                // (A `StopIteration()` has a `value` of `None`.)
                ("value", Object::None) => true,
                ("name" | "obj", _) => about,
                _ => false,
            };
            if !known {
                return None;
            }
        }
        let text = match slots.exc_args_get() {
            Some(Object::Tuple(args)) => match &args[..] {
                [text @ Object::Str(_)] => text.clone(),
                [] => Object::None,
                _ => return None,
            },
            _ => return None,
        };
        let of = if about {
            let (name, obj) = slots.laid_out_pair_mut("name", "obj")?;
            Some([name, obj].map(|v| std::mem::replace(v, Object::Unbound)))
        } else {
            None
        };
        let old = slots
            .exc_tail_mut(ExcTail::Traceback)
            .map(|tb| std::mem::replace(tb, Object::Unbound));
        drop(slots);
        drop((old, of));
        Some(text)
    }

    /// Have an exception that [`Self::exception_renewed`] vouched for say
    /// `text`: `false`, with nothing done, if it has no place for that.
    pub fn exception_reworded(&self, text: Object) -> bool {
        let Ok(mut slots) = self.slots.try_borrow_mut() else {
            return false;
        };
        if slots.exc_args_get().is_none() {
            return false;
        }
        let old = slots.insert("args", Object::new_tuple(vec![text]));
        drop(slots);
        drop(old);
        true
    }

    /// [`Self::slot_get`] of an exception's `args` (see
    /// `SlotStorage::exc_args_get`).
    pub(crate) fn exc_args_get(&self) -> Option<Object> {
        // SAFETY: the view ends with the clone, before anything runs.
        if let Some(slots) = unsafe { self.slots.peek() } {
            return slots.exc_args_get().cloned();
        }
        self.slots.borrow().exc_args_get().cloned()
    }

    /// Write slot `name` into the side table.
    pub fn slot_set(&self, name: &str, value: Object) {
        self.note_slot_store(&value);
        self.slots.borrow_mut().insert(name, value);
    }

    /// [`Self::slot_set`] of an exception pseudo-slot: in its laid-out
    /// place when the instance has one (see `SlotStorage::exc_tail_mut`).
    /// Returns the displaced value (`Unbound` if unset), dropped by the
    /// caller once the slots are released.
    pub(crate) fn exc_tail_set(&self, which: ExcTail, value: Object) -> Object {
        self.note_slot_store(&value);
        let mut slots = self.slots.borrow_mut();
        if let Some(place) = slots.exc_tail_mut(which) {
            return std::mem::replace(place, value);
        }
        slots.insert(which.name(), value).unwrap_or(Object::Unbound)
    }

    /// Delete slot `name` from the side table; `false` when unset.
    pub fn slot_del(&self, name: &str) -> bool {
        self.slots.borrow_mut().remove(name).is_some()
    }

    /// Snapshot of the populated slot values (for `__getstate__`,
    /// `copy`, and GC tracing).
    pub fn slots_snapshot(&self) -> Vec<(String, Object)> {
        self.slots
            .borrow()
            .iter()
            .filter_map(|(k, v)| match &k.0 {
                Object::Str(name) => Some((name.to_string(), v.clone())),
                _ => None,
            })
            .collect()
    }
}

/// How many live instances have a replaced `__dict__` kept for them (see
/// [`retire_instance_dict`]): zero in nearly every process, so a dying
/// instance pays one load.
static RETIRED_DICT_OWNERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The dictionaries `obj.__dict__ = d` replaced, by their instance's
/// address, as raw owners (`Rc::into_raw`).
fn retired_dicts() -> &'static std::sync::Mutex<std::collections::HashMap<usize, Vec<usize>>> {
    static TABLE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, Vec<usize>>>,
    > = std::sync::OnceLock::new();
    TABLE.get_or_init(Default::default)
}

/// Keep `old`, the dictionary `inst.__dict__ = d` replaced, until `inst`
/// dies: Rust frames below the assignment may hold references into it
/// that were taken through the instance (see
/// `LazyArc::replace`), and they end with the instance at the latest.
pub(crate) fn retire_instance_dict(inst: &PyInstance, old: Rc<RefCell<DictData>>) {
    let addr = std::ptr::from_ref(inst) as usize;
    let raw = Rc::into_raw(old) as usize;
    let Ok(mut table) = retired_dicts().lock() else {
        // (A poisoned table: the dictionary is simply never released.)
        return;
    };
    let entry = table.entry(addr).or_default();
    if entry.is_empty() {
        RETIRED_DICT_OWNERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    entry.push(raw);
}

/// Release the dictionaries kept for the dying instance at `addr`.
#[cold]
fn release_retired_dicts(addr: usize) {
    let taken = match retired_dicts().lock() {
        Ok(mut table) => table.remove(&addr),
        Err(_) => None,
    };
    let Some(taken) = taken else {
        return;
    };
    RETIRED_DICT_OWNERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    for raw in taken {
        // SAFETY: each entry is one owner `retire_instance_dict` leaked,
        // released exactly once (the entry left the table above).
        drop(unsafe { Rc::from_raw(raw as *const RefCell<DictData>) });
    }
}

impl Drop for PyInstance {
    /// An instance dies when its last reference goes, as in CPython, and
    /// the weak references watching it clear.
    fn drop(&mut self) {
        // Dictionaries an assignment to `__dict__` replaced, kept until
        // now.
        if RETIRED_DICT_OWNERS.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            release_retired_dicts(std::ptr::from_ref(self) as usize);
        }
        // A deferred-tracking record names this instance; the dict may
        // outlive it (`d = obj.__dict__`), so retire the record first.
        if let Some(d) = self.dict.published() {
            match d.try_borrow() {
                Ok(d) => {
                    d.take_deferred_owner();
                }
                Err(_) => {
                    // SAFETY: only the atomic record is touched; a mutable
                    // borrow elsewhere already took it through `DerefMut`,
                    // so this store is a no-op that races with nothing.
                    unsafe { (*d.as_ptr()).take_deferred_owner() };
                }
            }
        }
        // RFC 0045 (wave 3): release the faithful C inline body this
        // instance owns, if it ever crossed into a C extension that reads
        // its fields at fixed `tp_basicsize` offsets. Runs before the
        // finalizer net (and its early returns) so the body is freed
        // exactly once regardless of `__del__` state. Inert (one `Cell`
        // read) for every instance that never grew a body — i.e. all
        // pure-Python instances and all dict-backed C instances.
        let body = self.c_body.get();
        if body != 0 {
            self.c_body.set(0);
            if let Some(free) = INSTANCE_BODY_FREE.get() {
                free(body);
            }
        }
        // A finalizer, if the class has one, already ran: `rc::Rc`'s `Drop`
        // queued this instance for it at its last release.
        // A native state this instance owns goes with it. (The class
        // read needs no borrow: nothing else holds a dying instance.)
        let cls_addr = Rc::as_ptr(self.class.get_mut()) as usize;
        crate::stdlib::handle_table::on_instance_death(self, cls_addr);
        let id = std::ptr::from_ref(self) as usize as u64;
        crate::weakref_registry::on_death(id);
        // A collector registry entry's weak handle would keep this
        // allocation until its generation is next collected.
        let slot = self.gc_slot.get();
        if slot != crate::gc_trace::NO_SLOT {
            crate::gc_trace::forget_instance(self, slot);
        }
    }
}

#[cfg(all(test, target_pointer_width = "64"))]
mod slot_storage_tests {
    use super::*;
    use crate::shared_value::SharedStr;

    #[test]
    fn shared_layout_keeps_slot_storage_compact() {
        assert_eq!(std::mem::size_of::<SlotStorage>(), 8);
        // With the `Arc`'s two counts the instance fits the 96-byte class.
        assert_eq!(std::mem::size_of::<PyInstance>(), 80);
    }

    #[test]
    fn native_layout_access_requires_identity_and_preserves_independent_values() {
        let make_layout = || -> SharedSlice<DictKey> {
            vec![
                DictKey(Object::from_static("__weakref_get__")),
                DictKey(Object::from_static("__callback__")),
            ]
            .into()
        };
        let native = make_layout();
        let equal_names = make_layout();
        let mut slots =
            SlotStorage::from_layout(native.clone(), vec![Object::Int(3), Object::Int(5)]);
        assert!(slots.values_for_layout(&equal_names).is_none());
        assert!(slots.values_for_layout_mut(&equal_names).is_none());
        let other = slots.clone();
        slots.values_for_layout_mut(&native).unwrap()[1] = Object::None;
        assert_eq!(
            other.values_for_layout(&native).unwrap()[1].as_i64(),
            Some(5)
        );
        assert!(matches!(
            slots.values_for_layout(&native).unwrap()[1],
            Object::None
        ));
        slots.insert("extra", Object::Int(7));
        assert!(slots.values_for_layout(&native).is_none());
        assert_eq!(slots.get("__weakref_get__").unwrap().as_i64(), Some(3));
    }

    #[test]
    fn fixed_layout_shares_keys_and_owns_independent_values() {
        // Exercise both conversions: a small vector and an ordered table.
        for len in [4, 24] {
            let names: Vec<SharedStr> = (0..len)
                .map(|i| SharedStr::from(format!("slot_α{i}")))
                .collect();
            let layout: SharedSlice<DictKey> = names
                .iter()
                .map(|name| DictKey(Object::Str(name.clone())))
                .collect::<Vec<_>>()
                .into();
            let weak_layout = SharedSlice::downgrade(&layout);
            let value = SharedStr::from("owned slot value");
            let weak_value = SharedStr::downgrade(&value);
            let mut first = SlotStorage::from_layout(
                layout.clone(),
                (0..len).map(|_| Object::Str(value.clone())).collect(),
            );
            let mut second = first.clone();
            assert_eq!(SharedSlice::strong_count(&layout), 3);
            assert_eq!(SharedStr::strong_count(&value), 1 + 2 * len);
            assert!(names.iter().all(|name| SharedStr::strong_count(name) == 2));
            drop(value);
            drop(layout);

            *first.get_hinted_mut(1, &names[1]).unwrap() = Object::Int(11);
            // An incorrect hint must still find the named value.
            *first.get_hinted_mut(0, &names[2]).unwrap() = Object::Int(22);
            assert_eq!(
                first.get_hinted(0, &names[1]).and_then(Object::as_i64),
                Some(11)
            );
            assert!(matches!(second.get(&names[1]), Some(Object::Str(_))));
            assert_eq!(weak_value.strong_count(), 2 * len - 2);
            assert_eq!(first.form(), "fixed");
            assert!(first.get_index(len).is_none());
            assert!(first.get_index_mut(usize::MAX).is_none());

            first.insert("extra", Object::Int(33));
            assert_eq!(weak_layout.strong_count(), 1);
            assert_eq!(first.index_of("extra"), Some(len as u32));
            assert!(second.get("extra").is_none());
            assert_eq!(first.form() == "small", len == 4);
            assert_eq!(first.form() == "many", len == 24);
            // Removing a laid-out slot unsets it in place: the layout
            // stays shared, and the slot reads as absent.
            assert!(second.remove(&names[0]).is_some());
            assert!(second.remove(&names[0]).is_none());
            assert!(second.get(&names[0]).is_none());
            assert!(second.index_of(&names[0]).is_none());
            assert_eq!(second.form(), "fixed");
            assert_eq!(weak_layout.strong_count(), 1);
            assert_eq!(weak_value.strong_count(), 2 * len - 3);
            for (index, (key, _)) in first.iter().take(len).enumerate() {
                let Object::Str(stored) = &key.0 else {
                    panic!("string key")
                };
                assert!(SharedStr::ptr_eq(stored, &names[index]));
            }
            for (index, (key, _)) in second.iter().enumerate() {
                let Object::Str(stored) = &key.0 else {
                    panic!("string key")
                };
                assert!(SharedStr::ptr_eq(stored, &names[index + 1]));
            }
            drop(first);
            assert_eq!(weak_value.strong_count(), len - 1);
            assert!(matches!(second.get(&names[1]), Some(Object::Str(_))));
            drop(second);
            assert!(weak_layout.upgrade().is_none());
            assert!(weak_value.upgrade().is_none());
            assert!(names.iter().all(|name| SharedStr::strong_count(name) == 1));
        }
    }

    #[test]
    fn unset_layout_slots_read_as_absent_until_stored() {
        let layout: SharedSlice<DictKey> = ["a", "b", "c"]
            .into_iter()
            .map(|name| DictKey(Object::Str(SharedStr::from(name))))
            .collect::<Vec<_>>()
            .into();
        let mut slots = SlotStorage::unset_over(layout);
        assert!(slots.get("a").is_none());
        assert!(slots.get_index(0).is_none());
        assert!(slots.get_mut("b").is_none());
        assert!(slots.index_of("c").is_none());
        assert_eq!(slots.store_position("c"), Some(2));
        assert_eq!(slots.iter().count(), 0);
        // A store fills its laid-out slot in place.
        assert!(slots.insert("b", Object::Int(2)).is_none());
        *slots.laid_out_mut(2, "c").unwrap() = Object::Int(3);
        assert_eq!(slots.form(), "fixed");
        assert_eq!(slots.get("b").and_then(Object::as_i64), Some(2));
        assert_eq!(slots.index_of("c"), Some(2));
        let set: Vec<i64> = slots.iter().filter_map(|(_, v)| v.as_i64()).collect();
        assert_eq!(set, [2, 3]);
        assert!(slots.leading([&SharedStr::from("a")]).is_none());
        // A name off the layout moves the set slots to the per-key form.
        slots.insert("d", Object::Int(4));
        assert_ne!(slots.form(), "fixed");
        assert!(slots.get("a").is_none());
        assert_eq!(slots.iter().count(), 3);
    }

    #[test]
    fn fixed_layout_length_mismatches_preserve_zip_behavior() {
        let layout: SharedSlice<DictKey> = ["a", "b"]
            .into_iter()
            .map(|name| DictKey(Object::Str(SharedStr::from(name))))
            .collect::<Vec<_>>()
            .into();
        for count in [0, 1, 2, 3] {
            let slots =
                SlotStorage::from_layout(layout.clone(), (0..count).map(Object::Int).collect());
            assert_eq!(slots.iter().count(), count.min(2) as usize);
            assert_eq!(slots.form() == "fixed", count == 2);
            for (index, (key, value)) in slots.iter().enumerate() {
                assert!(key.0.is_same(&layout[index].0));
                assert_eq!(value.as_i64(), Some(index as i64));
            }
        }
    }

    #[test]
    fn shared_slot_names_survive_promotion_and_release_with_their_owners() {
        let names: Vec<crate::shared_value::SharedStr> = (0..16)
            .map(|i| crate::shared_value::SharedStr::from(format!("slot{i}")))
            .collect();
        let mut first = SlotStorage::default();
        let mut second = SlotStorage::default();
        for (i, name) in names.iter().enumerate() {
            first.insert_shared(name, Object::Int(i as i64));
            second.insert_shared(name, Object::None);
            assert_eq!(crate::shared_value::SharedStr::strong_count(name), 3);
            for slots in [&first, &second] {
                let (key, _) = slots.get_index(i).unwrap();
                let Object::Str(stored) = &key.0 else {
                    panic!("slot key must be a string");
                };
                assert!(crate::shared_value::SharedStr::ptr_eq(stored, name));
            }
        }
        let replacement: crate::shared_value::SharedStr =
            crate::shared_value::SharedStr::from("slot5");
        assert_eq!(
            first
                .insert_shared(&replacement, Object::Int(100))
                .and_then(|v| v.as_i64()),
            Some(5)
        );
        assert_eq!(
            crate::shared_value::SharedStr::strong_count(&replacement),
            1
        );
        assert_eq!(crate::shared_value::SharedStr::strong_count(&names[5]), 3);
        first.remove("slot5");
        first.insert_shared(&replacement, Object::Int(200));
        assert_eq!(first.index_of("slot5"), Some(15));
        assert_eq!(crate::shared_value::SharedStr::strong_count(&names[5]), 2);
        assert_eq!(
            crate::shared_value::SharedStr::strong_count(&replacement),
            2
        );
        let cloned = first.clone();
        assert_eq!(
            crate::shared_value::SharedStr::strong_count(&replacement),
            3
        );
        drop(first);
        assert_eq!(cloned.get("slot5").and_then(Object::as_i64), Some(200));
        drop(cloned);
        drop(second);
        assert!(names
            .iter()
            .all(|name| crate::shared_value::SharedStr::strong_count(name) == 1));
        assert_eq!(
            crate::shared_value::SharedStr::strong_count(&replacement),
            1
        );
    }

    #[test]
    fn existing_slots_do_not_request_a_replacement_key() {
        let mut slots = SlotStorage::default();
        for i in 0..16 {
            let name = format!("slot{i}");
            slots.insert(&name, Object::Int(i));
            assert_eq!(
                slots
                    .insert_with_key(&name, Object::None, || {
                        panic!("updating a populated slot must not construct a key")
                    })
                    .and_then(|v| v.as_i64()),
                Some(i)
            );
        }
    }

    #[test]
    fn inline_slot_storage_does_not_enlarge_instances() {
        assert!(
            std::mem::size_of::<RefCell<SlotStorage>>()
                <= std::mem::size_of::<RefCell<Option<DictData>>>()
        );
    }

    #[test]
    fn single_slot_replaces_deletes_and_reuses_inline_storage() {
        let mut slots = SlotStorage::default();
        assert_eq!(slots.iter().count(), 0);
        assert!(slots.get("value").is_none());
        assert!(slots.insert("value", Object::Int(1)).is_none());
        assert_eq!(slots.get("value").and_then(Object::as_i64), Some(1));
        assert_eq!(
            slots
                .insert("value", Object::Int(2))
                .and_then(|v| v.as_i64()),
            Some(1)
        );
        assert_eq!(slots.form(), "single");
        assert!(slots.remove("missing").is_none());
        assert_eq!(slots.remove("value").and_then(|v| v.as_i64()), Some(2));
        assert_eq!(slots.iter().count(), 0);
        assert!(slots.insert("α", Object::None).is_none());
        assert!(matches!(slots.get("α"), Some(Object::None)));
        assert_eq!(slots.iter().count(), 1);
        assert_eq!(slots.form(), "single");
    }

    #[test]
    fn seventeenth_slot_promotes_without_replacing_existing_keys() {
        let mut slots = SlotStorage::default();
        let mut keys = Vec::new();
        for i in 0..24 {
            let name = format!("slot{i}");
            assert!(slots.insert(&name, Object::Int(i)).is_none());
            keys.push(slots.iter().last().unwrap().0 .0.clone());
            match i {
                0 => assert_eq!(slots.form(), "single"),
                1..=15 => assert_eq!(slots.form(), "small"),
                _ => assert_eq!(slots.form(), "many"),
            }
            for (index, (key, value)) in slots.iter().enumerate() {
                assert!(key.0.is_same(&keys[index]));
                assert_eq!(value.as_i64(), Some(index as i64));
            }
        }
        let mut cloned = slots.clone();
        for i in (0..24).rev() {
            let name = format!("slot{i}");
            assert_eq!(slots.remove(&name).and_then(|v| v.as_i64()), Some(i));
            assert!(slots.get(&name).is_none());
            assert_eq!(cloned.get(&name).and_then(Object::as_i64), Some(i));
        }
        assert_eq!(slots.iter().count(), 0);
        cloned.insert("slot0", Object::None);
        assert!(matches!(cloned.get("slot0"), Some(Object::None)));
    }

    #[test]
    fn small_vector_preserves_order_after_removal() {
        let mut slots = SlotStorage::default();
        for name in [
            "one", "two", "three", "four", "five", "six", "seven", "eight",
        ] {
            slots.insert(name, Object::None);
        }
        assert_eq!(slots.form(), "small");
        assert_eq!(slots.iter().count(), 8);
        assert!(slots.remove("two").is_some());
        slots.insert("α", Object::Int(9));
        assert_eq!(slots.form(), "small");
        assert_eq!(slots.iter().count(), 8);
        assert!(
            matches!(&slots.iter().last().unwrap().0 .0, Object::Str(name) if name.as_ref() == "α")
        );
        let mut cloned = slots.clone();
        cloned.insert("α", Object::Int(10));
        assert_eq!(slots.get("α").and_then(Object::as_i64), Some(9));
        assert_eq!(cloned.get("α").and_then(Object::as_i64), Some(10));
    }

    #[test]
    fn ordered_slot_indices_track_promotions_and_removals() {
        let mut slots = SlotStorage::default();
        assert!(slots.get_index(0).is_none());
        assert!(slots.get_index_mut(usize::MAX).is_none());
        for i in 0..16 {
            let name = format!("slot{i}");
            slots.insert(&name, Object::Int(i));
            assert_eq!(slots.index_of(&name), Some(i as u32));
            assert_eq!(slots.get_index(i as usize).unwrap().1.as_i64(), Some(i));
        }
        for i in (0..16).step_by(2) {
            slots.remove(&format!("slot{i}"));
        }
        for index in 0..8 {
            let name = format!("slot{}", 2 * index + 1);
            assert_eq!(slots.index_of(&name), Some(index));
            let (key, value) = slots.get_index_mut(index as usize).unwrap();
            assert!(matches!(&key.0, Object::Str(stored) if slot_name_eq(stored.as_ref(), &name)));
            *value = Object::Int(100 + i64::from(index));
            assert_eq!(
                slots.get(&name).and_then(Object::as_i64),
                Some(100 + i64::from(index))
            );
        }
        assert!(slots.index_of("slot0").is_none());
        slots.insert("slot0", Object::Int(900));
        assert_eq!(slots.index_of("slot0"), Some(8));
        assert!(slots.get_index(9).is_none());
    }

    #[test]
    fn promotion_preserves_keys_order_and_independent_clones() {
        let mut slots = SlotStorage::default();
        slots.insert("first", Object::Int(1));
        let original_key = slots.iter().next().unwrap().0 .0.clone();
        slots.insert("second", Object::Int(2));
        assert_eq!(slots.form(), "small");
        assert!(slots.iter().next().unwrap().0 .0.is_same(&original_key));
        let names = |slots: &SlotStorage| {
            slots
                .iter()
                .map(|(key, _)| match &key.0 {
                    Object::Str(name) => name.to_string(),
                    _ => panic!("slot key must be a string"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&slots), ["first", "second"]);
        slots.insert("first", Object::Int(3));
        assert_eq!(names(&slots), ["first", "second"]);
        slots.remove("first");
        slots.insert("first", Object::Int(4));
        assert_eq!(names(&slots), ["second", "first"]);
        let mut cloned = slots.clone();
        cloned.insert("first", Object::Int(5));
        assert_eq!(slots.get("first").and_then(Object::as_i64), Some(4));
        assert_eq!(cloned.get("first").and_then(Object::as_i64), Some(5));
    }
}

/// [`TypeObject::lookup_cached`]'s walk of a type-cache miss: the first of
/// `mro`'s dictionaries that holds `key`, its MRO position and dictionary
/// index with the value. Each dictionary is read through a guard-free view
/// where one is free (the probe compares exact `str` keys and runs no
/// code).
#[inline(always)]
fn mro_walk(
    mro: &[Rc<TypeObject>],
    key: &crate::object::StrKeyHashed<'_>,
) -> Option<(usize, usize, Object)> {
    #[inline(always)]
    fn entry(
        d: &DictData,
        owner: &TypeObject,
        key: &crate::object::StrKeyHashed<'_>,
    ) -> Option<(usize, Object)> {
        let (dict_idx, _, v) = d.get_full(key)?;
        // Introspection-only entries (RFC 0056 WS4) are invisible to
        // dispatch — keep walking as if absent. Only in *builtin* dicts,
        // where the docs surface pass installed them: a user class that
        // aliases one (`__str__ = object.__str__`) means it, per CPython.
        if owner.flags.is_builtin && crate::descr_registry::is_surface_only(v) {
            return None;
        }
        Some((dict_idx, v.clone()))
    }
    for (i, owner) in mro.iter().enumerate() {
        // SAFETY: a read that runs no code, ended before the next.
        let hit = match unsafe { owner.dict.peek() } {
            Some(d) => entry(d, owner, key),
            None => entry(&owner.dict.borrow(), owner, key),
        };
        if let Some((dict_idx, v)) = hit {
            return Some((i, dict_idx, v));
        }
    }
    None
}
