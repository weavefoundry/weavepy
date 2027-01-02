//! The `hashlib` built-in module.
//!
//! Backed by the RustCrypto family: `sha2`, `sha1`, `md-5`. Each
//! hasher is exposed as a tiny dict carrying its incremental state
//! plus `update`, `digest`, `hexdigest`, `copy`, `name`,
//! `digest_size`, `block_size`.
//!
//! Coverage: `md5`, `sha1`, `sha224`, `sha256`, `sha384`, `sha512`, the
//! SHA-3 family (`sha3_224/256/384/512`), the SHAKE XOFs
//! (`shake_128/256`, with the `digest(length)`/`hexdigest(length)`
//! signature), and `blake2b`/`blake2s` (with `digest_size`/`key`/`salt`/
//! `person` and the tree parameters). `usedforsecurity=` is accepted and
//! ignored on every constructor (we don't link OpenSSL, so FIPS mode is
//! moot). `pbkdf2_hmac` takes any of them, and `scrypt` is the `scrypt`
//! crate's.

use crate::sync::Rc;
use crate::sync::RefCell;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use digest::Digest;
use md5::Md5;
use sha1::Sha1;
use sha2::Sha224;
use sha3::digest::{ExtendableOutput, XofReader};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};

use crate::error::{blocking_io_error, overflow_error, type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::types::{PyInstance, TypeObject};

/// Erased dispatch table. Each variant carries its own digest type; we
/// keep them under one enum so the hasher dict can own a single handle.
/// SHA-3/SHAKE come from `sha3`; BLAKE2 from `blake2{b,s}_simd` (which,
/// unlike RustCrypto's `blake2`, exposes the `salt`/`person`/tree
/// parameters CPython's `_blake2` surfaces). The trailing `usize` on the
/// BLAKE2 variants is the configured digest length.
/// A running `ring` digest (see [`AnyHasher::Sha256`]).
type RingHash = ring::digest::Context;

fn ring_hash(algorithm: &'static ring::digest::Algorithm) -> RingHash {
    ring::digest::Context::new(algorithm)
}

enum AnyHasher {
    Md5(Md5),
    Sha1(Sha1),
    // (SHA-256, SHA-384 and SHA-512 through `ring`, whose compression
    // functions are assembly that takes the CPU's SHA or vector
    // extensions: up to twice the portable code's speed. Its SHA-1 is
    // slower than the portable one, and it has no SHA-224.)
    Sha224(Sha224),
    Sha256(RingHash),
    Sha384(RingHash),
    Sha512(RingHash),
    Sha3_224(Sha3_224),
    Sha3_256(Sha3_256),
    Sha3_384(Sha3_384),
    Sha3_512(Sha3_512),
    Shake128(Shake128),
    Shake256(Shake256),
    Blake2b(Box<blake2b_simd::State>, usize),
    Blake2s(Box<blake2s_simd::State>, usize),
}

impl AnyHasher {
    fn update(&mut self, data: &[u8]) {
        use digest::Update;
        match self {
            Self::Md5(h) => Update::update(h, data),
            Self::Sha1(h) => Update::update(h, data),
            Self::Sha256(h) | Self::Sha384(h) | Self::Sha512(h) => h.update(data),
            Self::Sha224(h) => Update::update(h, data),
            Self::Sha3_224(h) => Update::update(h, data),
            Self::Sha3_256(h) => Update::update(h, data),
            Self::Sha3_384(h) => Update::update(h, data),
            Self::Sha3_512(h) => Update::update(h, data),
            Self::Shake128(h) => Update::update(h, data),
            Self::Shake256(h) => Update::update(h, data),
            Self::Blake2b(s, _) => {
                s.update(data);
            }
            Self::Blake2s(s, _) => {
                s.update(data);
            }
        }
    }

    fn is_xof(&self) -> bool {
        matches!(self, Self::Shake128(_) | Self::Shake256(_))
    }

    /// Produce the digest. `length` is required (and honoured) only for the
    /// SHAKE XOFs; fixed-size digests ignore it.
    fn digest(&self, length: Option<usize>) -> Vec<u8> {
        match self {
            Self::Md5(h) => h.clone().finalize().to_vec(),
            Self::Sha1(h) => h.clone().finalize().to_vec(),
            Self::Sha256(h) | Self::Sha384(h) | Self::Sha512(h) => {
                h.clone().finish().as_ref().to_vec()
            }
            Self::Sha224(h) => h.clone().finalize().to_vec(),
            Self::Sha3_224(h) => h.clone().finalize().to_vec(),
            Self::Sha3_256(h) => h.clone().finalize().to_vec(),
            Self::Sha3_384(h) => h.clone().finalize().to_vec(),
            Self::Sha3_512(h) => h.clone().finalize().to_vec(),
            Self::Shake128(h) => {
                let mut buf = vec![0u8; length.unwrap_or(0)];
                h.clone().finalize_xof().read(&mut buf);
                buf
            }
            Self::Shake256(h) => {
                let mut buf = vec![0u8; length.unwrap_or(0)];
                h.clone().finalize_xof().read(&mut buf);
                buf
            }
            Self::Blake2b(s, _) => s.clone().finalize().as_bytes().to_vec(),
            Self::Blake2s(s, _) => s.clone().finalize().as_bytes().to_vec(),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Md5(_) => "md5",
            Self::Sha1(_) => "sha1",
            Self::Sha224(_) => "sha224",
            Self::Sha256(_) => "sha256",
            Self::Sha384(_) => "sha384",
            Self::Sha512(_) => "sha512",
            Self::Sha3_224(_) => "sha3_224",
            Self::Sha3_256(_) => "sha3_256",
            Self::Sha3_384(_) => "sha3_384",
            Self::Sha3_512(_) => "sha3_512",
            Self::Shake128(_) => "shake_128",
            Self::Shake256(_) => "shake_256",
            Self::Blake2b(..) => "blake2b",
            Self::Blake2s(..) => "blake2s",
        }
    }

    fn digest_size(&self) -> i64 {
        match self {
            Self::Md5(_) => 16,
            Self::Sha1(_) => 20,
            Self::Sha224(_) | Self::Sha3_224(_) => 28,
            Self::Sha256(_) | Self::Sha3_256(_) => 32,
            Self::Sha384(_) | Self::Sha3_384(_) => 48,
            Self::Sha512(_) | Self::Sha3_512(_) => 64,
            // SHAKE digests are variable-length: CPython reports 0.
            Self::Shake128(_) | Self::Shake256(_) => 0,
            Self::Blake2b(_, n) | Self::Blake2s(_, n) => *n as i64,
        }
    }

    fn block_size(&self) -> i64 {
        match self {
            Self::Md5(_) | Self::Sha1(_) | Self::Sha224(_) | Self::Sha256(_) => 64,
            Self::Sha384(_) | Self::Sha512(_) => 128,
            // SHA-3 / SHAKE block size is the sponge rate (bytes).
            Self::Sha3_224(_) => 144,
            Self::Sha3_256(_) => 136,
            Self::Sha3_384(_) => 104,
            Self::Sha3_512(_) => 72,
            Self::Shake128(_) => 168,
            Self::Shake256(_) => 136,
            Self::Blake2b(..) => 128,
            Self::Blake2s(..) => 64,
        }
    }

    /// SHA-3/SHAKE expose `_capacity_bits`/`_rate_bits`/`_suffix` (the
    /// sponge geometry + domain-separation byte). `capacity + rate` is
    /// always 1600. Returns `None` for the non-Keccak digests.
    fn sha3_params(&self) -> Option<(i64, i64, u8)> {
        Some(match self {
            Self::Sha3_224(_) => (448, 1152, 0x06),
            Self::Sha3_256(_) => (512, 1088, 0x06),
            Self::Sha3_384(_) => (768, 832, 0x06),
            Self::Sha3_512(_) => (1024, 576, 0x06),
            Self::Shake128(_) => (256, 1344, 0x1f),
            Self::Shake256(_) => (512, 1088, 0x1f),
            _ => return None,
        })
    }

    fn clone_state(&self) -> Self {
        match self {
            Self::Md5(h) => Self::Md5(h.clone()),
            Self::Sha1(h) => Self::Sha1(h.clone()),
            Self::Sha224(h) => Self::Sha224(h.clone()),
            Self::Sha256(h) => Self::Sha256(h.clone()),
            Self::Sha384(h) => Self::Sha384(h.clone()),
            Self::Sha512(h) => Self::Sha512(h.clone()),
            Self::Sha3_224(h) => Self::Sha3_224(h.clone()),
            Self::Sha3_256(h) => Self::Sha3_256(h.clone()),
            Self::Sha3_384(h) => Self::Sha3_384(h.clone()),
            Self::Sha3_512(h) => Self::Sha3_512(h.clone()),
            Self::Shake128(h) => Self::Shake128(h.clone()),
            Self::Shake256(h) => Self::Shake256(h.clone()),
            Self::Blake2b(s, n) => Self::Blake2b(s.clone(), *n),
            Self::Blake2s(s, n) => Self::Blake2s(s.clone(), *n),
        }
    }
}

// Process-global state (mirrors the `bz2`/`lzma` streaming objects):
// hashers live in a registry keyed by an integer handle stored on the
// instance, so a hasher created on one thread can be updated from
// another under the GIL (test_hashlib.test_threaded_hashing). The table
// lets the states of dead hashers go (see `handle_table`).
type HasherReg = Mutex<super::handle_table::HandleTable<AnyHasher>>;

fn hasher_reg() -> &'static HasherReg {
    static REG: OnceLock<HasherReg> = OnceLock::new();
    REG.get_or_init(Mutex::default)
}

static HASHER_NEXT_ID: AtomicI64 = AtomicI64::new(1);

static HASHER_CLASS: Mutex<Option<Rc<TypeObject>>> = Mutex::new(None);

/// CPython's pure-Python `hashlib` exposes a `__builtin_constructor_cache`
/// dict that `new(name)` consults before its builtin table; `hmac`'s
/// string-name fallback and `test_hmac.test_with_fallback` rely on it.
/// We share one `dict` object between the module attribute and `new`.
static CTOR_CACHE: Mutex<Option<Rc<RefCell<DictData>>>> = Mutex::new(None);

fn register_hasher(owner: &Rc<PyInstance>, state: AnyHasher) -> i64 {
    let id = HASHER_NEXT_ID.fetch_add(1, Ordering::Relaxed);
    hasher_reg().lock().unwrap().insert(id, owner, state);
    id
}

/// A hasher instance's state goes with it (see `handle_table`).
fn hasher_died(inst: &PyInstance) {
    if let Some(id) = super::handle_table::handle_of(inst) {
        if let Ok(mut reg) = hasher_reg().try_lock() {
            reg.remove(id);
        }
    }
}

fn lookup_hasher(id: i64) -> Result<Rc<RefCell<AnyHasher>>, RuntimeError> {
    hasher_reg()
        .lock()
        .unwrap()
        .get(id)
        .ok_or_else(|| value_error("hashlib: stale hasher handle"))
}

fn instance_handle(args: &[Object]) -> Result<i64, RuntimeError> {
    let inst = match args.first() {
        Some(Object::Instance(i)) => i.clone(),
        _ => return Err(type_error("expected hasher instance")),
    };
    let handle_obj = super::handle_table::handle_attr(&inst)
        .ok_or_else(|| value_error("hasher missing _handle"))?;
    match handle_obj {
        Object::Int(v) => Ok(v),
        _ => Err(type_error("hasher _handle must be int")),
    }
}

fn make_hasher_instance(state: AnyHasher) -> Object {
    let cls = hasher_class();
    let inst = Rc::new(PyInstance::new(cls.clone()));
    fill_hasher_instance(&inst, state, Some(&cls));
    Object::Instance(inst)
}

/// The attributes a hasher instance carries, in the order it gets them
/// (the SHA-3 family's last three only for those).
static HASHER_KEYS: [&str; 7] = [
    "_handle",
    "name",
    "digest_size",
    "block_size",
    "_capacity_bits",
    "_rate_bits",
    "_suffix",
];

/// Bind a hasher state to an instance: register the state and store the
/// handle plus the read-only metadata attributes in the instance's
/// `__dict__`, through the split layout a plain instance's stores take
/// (so method loads on it hit their caches), else the real dictionary.
/// `fresh` is the class of an instance no one else holds yet, whose
/// attributes go down at once.
fn fill_hasher_instance(inst: &Rc<PyInstance>, state: AnyHasher, fresh: Option<&Rc<TypeObject>>) {
    let (name, digest_size, block_size) = (state.name(), state.digest_size(), state.block_size());
    let sha3 = state.sha3_params();
    let id = register_hasher(inst, state);
    let keys = super::os::static_name_keys(&HASHER_KEYS);
    let (extra, n) = match sha3 {
        Some((capacity, rate, suffix)) => (
            [
                Object::Int(capacity),
                Object::Int(rate),
                Object::new_bytes(vec![suffix]),
            ],
            7,
        ),
        None => ([Object::None, Object::None, Object::None], 4),
    };
    let [e0, e1, e2] = extra;
    let values = [
        Object::Int(id),
        Object::from_static(name),
        Object::Int(digest_size),
        Object::Int(block_size),
        e0,
        e1,
        e2,
    ];
    let [v0, v1, v2, v3, v4, v5, v6] = values;
    let mut items = [
        (&keys[0], Some(v0)),
        (&keys[1], Some(v1)),
        (&keys[2], Some(v2)),
        (&keys[3], Some(v3)),
        (&keys[4], Some(v4)),
        (&keys[5], Some(v5)),
        (&keys[6], Some(v6)),
    ];
    match fresh {
        Some(cls) => super::os::fill_fresh_attrs(inst, cls, &mut items[..n]),
        None => {
            for (key, value) in &mut items[..n] {
                if let Some(value) = value.take() {
                    super::os::entry_set(inst, key, value);
                }
            }
        }
    }
}

/// The hasher class once built, read without the lock.
static HASHER_CLASS_BUILT: OnceLock<Rc<TypeObject>> = OnceLock::new();

fn hasher_class() -> Rc<TypeObject> {
    if let Some(c) = HASHER_CLASS_BUILT.get() {
        return c.clone();
    }
    {
        let mut slot = HASHER_CLASS.lock().unwrap();
        if let Some(c) = slot.as_ref() {
            return c.clone();
        }
        let bt = crate::builtin_types::builtin_types();
        let mut dict = DictData::default();
        macro_rules! method {
            ($name:literal, $body:expr) => {
                dict.insert(
                    DictKey(Object::from_static($name)),
                    Object::Builtin(Rc::new(BuiltinFn {
                        name: $name,
                        binds_instance: true,
                        call: crate::plain_args::call($name, $body),
                        call_kw: None,
                    })),
                );
            };
        }
        method!("__repr__", hasher_repr);
        method!("update", hasher_update);
        method!("digest", hasher_digest);
        method!("hexdigest", hasher_hexdigest);
        method!("copy", hasher_copy);
        let halves: [(&str, crate::leaf_builtins::Fast); 4] = [
            ("update", hasher_update_fast),
            ("digest", hasher_digest_fast),
            ("hexdigest", hasher_hexdigest_fast),
            ("copy", hasher_copy_fast),
        ];
        for (name, fast) in halves {
            if let Some(Object::Builtin(b)) = dict.get(&DictKey(Object::from_static(name))) {
                crate::leaf_builtins::register_fast(b, fast);
            }
        }
        // Built-in (immutable) like CPython's HASH types: setting a class
        // attribute raises "cannot set … attribute of immutable type"
        // (test_hashlib.test_readonly_types).
        let cls = TypeObject::new_with_flags(
            "hashlib._Hasher",
            vec![bt.object_.clone()],
            dict,
            crate::types::TypeFlags {
                is_exception: false,
                is_builtin: true,
            },
        )
        .inspect(|cls| super::handle_table::watch_owner_class(cls, hasher_died))
        .expect("hasher class must linearise");
        *slot = Some(cls.clone());
        let _ = HASHER_CLASS_BUILT.set(cls.clone());
        cls
    }
}

fn hasher_repr(args: &[Object]) -> Result<Object, RuntimeError> {
    let id = instance_handle(args)?;
    let state = lookup_hasher(id)?;
    let name = state.borrow().name();
    // Mirror CPython's `<md5 _hashlib.HASH object @ 0x…>` shape (the
    // address is cosmetic; `test_blocksize_and_name` only asserts the
    // algorithm name appears in the repr).
    Ok(Object::from_str(format!(
        "<{name} _hashlib.HASH object @ 0x{id:012x}>"
    )))
}

fn hasher_update(args: &[Object]) -> Result<Object, RuntimeError> {
    let id = instance_handle(args)?;
    let data = args
        .get(1)
        .ok_or_else(|| type_error("update: missing data"))?;
    let state = lookup_hasher(id)?;
    data.check_simple_buffer()?;
    // (A `bytearray`'s or a live `memoryview`'s bytes hashed where they
    // are: hashing runs no code while it reads.)
    if matches!(
        data,
        Object::Bytes(_) | Object::ByteArray(_) | Object::MemoryView(_)
    ) {
        let mut hasher = state.borrow_mut();
        if data.with_bytes_view(|d| hasher.update(d)).is_some() {
            return Ok(Object::None);
        }
    }
    let bytes = bytes_of(data)?;
    state.borrow_mut().update(&bytes);
    Ok(Object::None)
}

/// SHAKE digests take a mandatory `length`; fixed-size digests take none.
/// CPython's `_sha3` caps the SHAKE output at `2**29` bytes and rejects
/// negatives, both as `ValueError` (`test_digest_length_overflow`).
fn digest_length(state: &AnyHasher, args: &[Object]) -> Result<Option<usize>, RuntimeError> {
    if !state.is_xof() {
        return Ok(None);
    }
    let arg = args
        .get(1)
        .ok_or_else(|| type_error("digest() missing required argument 'length' (pos 1)"))?;
    if !matches!(arg, Object::Int(_) | Object::Long(_) | Object::Bool(_)) {
        return Err(type_error("'length' must be an integer"));
    }
    if matches!(arg.as_i64(), Some(i) if i < 0) {
        return Err(value_error("length must be a non-negative integer"));
    }
    match arg.as_usize() {
        Some(n) if n < (1 << 29) => Ok(Some(n)),
        _ => Err(value_error("length is too large")),
    }
}

fn hasher_digest(args: &[Object]) -> Result<Object, RuntimeError> {
    let id = instance_handle(args)?;
    let state = lookup_hasher(id)?;
    let st = state.borrow();
    let length = digest_length(&st, args)?;
    Ok(Object::new_bytes(st.digest(length)))
}

fn hasher_hexdigest(args: &[Object]) -> Result<Object, RuntimeError> {
    let id = instance_handle(args)?;
    let state = lookup_hasher(id)?;
    let st = state.borrow();
    let length = digest_length(&st, args)?;
    let bytes = st.digest(length);
    Ok(Object::from_str(crate::object::hex_lower(&bytes)))
}

/// The state of a hasher instance, for a leaf half: `None` for anything
/// the full method must see (another object, a missing or stale handle).
fn hasher_state_fast(recv: &Object) -> Option<Rc<RefCell<AnyHasher>>> {
    let Object::Instance(inst) = recv else {
        return None;
    };
    let id = match super::handle_table::handle_attr(inst)? {
        Object::Int(v) => v,
        _ => return None,
    };
    lookup_hasher(id).ok()
}

/// `h.update(data)` of a `bytes`, `bytearray` or simple `memoryview`, hashed
/// where the bytes are. A leaf half: hashing runs no code.
fn hasher_update_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv, data @ (Object::Bytes(_) | Object::ByteArray(_) | Object::MemoryView(_))] = args
    else {
        return None;
    };
    data.check_simple_buffer().ok()?;
    let state = hasher_state_fast(recv)?;
    let mut hasher = state.try_borrow_mut().ok()?;
    data.with_bytes_view(|d| hasher.update(d))?;
    Some(Ok(Object::None))
}

/// `h.digest()` of a fixed-size digest. A leaf half.
fn hasher_digest_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let state = hasher_state_fast(recv)?;
    let st = state.try_borrow().ok()?;
    (!st.is_xof()).then(|| Ok(Object::new_bytes(st.digest(None))))
}

/// `h.hexdigest()` of a fixed-size digest. A leaf half.
fn hasher_hexdigest_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let state = hasher_state_fast(recv)?;
    let st = state.try_borrow().ok()?;
    (!st.is_xof()).then(|| Ok(Object::from_str(crate::object::hex_lower(&st.digest(None)))))
}

/// `h.copy()`: a new hasher instance over a copy of the state. A leaf
/// half: building the instance runs no code.
fn hasher_copy_fast(args: &[Object]) -> Option<Result<Object, RuntimeError>> {
    let [recv] = args else {
        return None;
    };
    let state = hasher_state_fast(recv)?;
    let cloned = state.try_borrow().ok()?.clone_state();
    Some(Ok(make_hasher_instance(cloned)))
}

fn hasher_copy(args: &[Object]) -> Result<Object, RuntimeError> {
    let id = instance_handle(args)?;
    let state = lookup_hasher(id)?;
    let cloned = state.borrow().clone_state();
    Ok(make_hasher_instance(cloned))
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("hashlib"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Secure hash and message digest algorithms."),
        );
        d.insert(
            DictKey(Object::from_static("algorithms_guaranteed")),
            algos_set(),
        );
        d.insert(
            DictKey(Object::from_static("algorithms_available")),
            algos_set(),
        );
        let cache = Rc::new(RefCell::new(DictData::default()));
        *CTOR_CACHE.lock().unwrap() = Some(cache.clone());
        d.insert(
            DictKey(Object::from_static("__builtin_constructor_cache")),
            Object::Dict(cache),
        );
        d.insert(DictKey(Object::from_static("new")), b_kw("new", hash_new));
        d.insert(DictKey(Object::from_static("md5")), b_kw("md5", make_md5));
        d.insert(
            DictKey(Object::from_static("sha1")),
            b_kw("sha1", make_sha1),
        );
        d.insert(
            DictKey(Object::from_static("sha224")),
            b_kw("sha224", make_sha224),
        );
        d.insert(
            DictKey(Object::from_static("sha256")),
            b_kw("sha256", make_sha256),
        );
        d.insert(
            DictKey(Object::from_static("sha384")),
            b_kw("sha384", make_sha384),
        );
        d.insert(
            DictKey(Object::from_static("sha512")),
            b_kw("sha512", make_sha512),
        );
        d.insert(
            DictKey(Object::from_static("sha3_224")),
            b_kw("sha3_224", make_sha3_224),
        );
        d.insert(
            DictKey(Object::from_static("sha3_256")),
            b_kw("sha3_256", make_sha3_256),
        );
        d.insert(
            DictKey(Object::from_static("sha3_384")),
            b_kw("sha3_384", make_sha3_384),
        );
        d.insert(
            DictKey(Object::from_static("sha3_512")),
            b_kw("sha3_512", make_sha3_512),
        );
        d.insert(
            DictKey(Object::from_static("shake_128")),
            b_kw("shake_128", make_shake_128),
        );
        d.insert(
            DictKey(Object::from_static("shake_256")),
            b_kw("shake_256", make_shake_256),
        );
        // BLAKE2 constructors are types (CPython `_blake2.blake2b`) so the
        // parameter maxima live on the class.
        d.insert(
            DictKey(Object::from_static("blake2b")),
            Object::Type(blake2b_class()),
        );
        d.insert(
            DictKey(Object::from_static("blake2s")),
            Object::Type(blake2s_class()),
        );
        d.insert(
            DictKey(Object::from_static("pbkdf2_hmac")),
            b_kw("pbkdf2_hmac", hash_pbkdf2),
        );
        d.insert(
            DictKey(Object::from_static("scrypt")),
            b_kw("scrypt", hash_scrypt),
        );
        d.insert(
            DictKey(Object::from_static("file_digest")),
            b_kw("file_digest", file_digest),
        );
        d.insert(
            DictKey(Object::from_static("__get_builtin_constructor")),
            b("__get_builtin_constructor", get_builtin_constructor_fn),
        );
    }
    Rc::new(PyModule {
        name: "hashlib".to_owned(),
        filename: None,
        dict,
    })
}

/// Shared builder for the CPython-shaped accelerator modules (`_md5`,
/// `_sha1`, `_sha2`, `_sha3`, `_blake2`): each exposes its constructors
/// so `__get_builtin_constructor` can import and memoise them.
fn accel_module(name: &'static str, ctors: &[(&'static str, Object)]) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static(name),
        );
        for (ctor_name, ctor) in ctors {
            d.insert(DictKey(Object::from_static(ctor_name)), ctor.clone());
        }
        // 3.14 (gh-133711): the HACL* modules publish `HASHLIB_GIL_MINSIZE`
        // (the buffer size above which `update()` releases the GIL) so
        // test_hmac can size its large-update probes.
        d.insert(
            DictKey(Object::from_static("_GIL_MINSIZE")),
            Object::Int(2048),
        );
    }
    Rc::new(PyModule {
        name: name.to_owned(),
        filename: None,
        dict,
    })
}

pub fn build_md5(_cache: &ModuleCache) -> Rc<PyModule> {
    accel_module("_md5", &[("md5", b_kw("md5", make_md5))])
}

pub fn build_sha1(_cache: &ModuleCache) -> Rc<PyModule> {
    accel_module("_sha1", &[("sha1", b_kw("sha1", make_sha1))])
}

pub fn build_sha2(_cache: &ModuleCache) -> Rc<PyModule> {
    accel_module(
        "_sha2",
        &[
            ("sha224", b_kw("sha224", make_sha224)),
            ("sha256", b_kw("sha256", make_sha256)),
            ("sha384", b_kw("sha384", make_sha384)),
            ("sha512", b_kw("sha512", make_sha512)),
        ],
    )
}

pub fn build_sha3(_cache: &ModuleCache) -> Rc<PyModule> {
    accel_module(
        "_sha3",
        &[
            ("sha3_224", b_kw("sha3_224", make_sha3_224)),
            ("sha3_256", b_kw("sha3_256", make_sha3_256)),
            ("sha3_384", b_kw("sha3_384", make_sha3_384)),
            ("sha3_512", b_kw("sha3_512", make_sha3_512)),
            ("shake_128", b_kw("shake_128", make_shake_128)),
            ("shake_256", b_kw("shake_256", make_shake_256)),
        ],
    )
}

pub fn build_blake2(_cache: &ModuleCache) -> Rc<PyModule> {
    accel_module(
        "_blake2",
        &[
            ("blake2b", Object::Type(blake2b_class())),
            ("blake2s", Object::Type(blake2s_class())),
        ],
    )
}

fn b(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    }))
}

/// Register a module-level constructor that tolerates the keyword
/// arguments CPython's hash constructors accept — chiefly
/// `usedforsecurity=` (a FIPS hint we don't need) and the `data`/`string`
/// digest seed.
fn b_kw(
    name: &'static str,
    body: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, move |args| body(args, &[])),
        call_kw: Some(crate::plain_args::call_kw(name, body)),
    }))
}

/// CPython's exact clinic message for the `data`/`string` conflict.
const CONFLICTING_DATA_STRING: &str = "'data' and 'string' are mutually exclusive and support \
     for 'string' keyword parameter is slated for removal in a future version.";

/// Clinic-faithful argument validation shared by every hash constructor:
/// `<ctor>(data=b'', *, usedforsecurity=True, string=None, …extras)` with
/// `data` also accepted positionally at `data_pos`. Error precedence
/// matches CPython's clinic — duplicated `data` first, then unknown
/// keywords, then the `data`/`string` conflict
/// (test_hashlib.test_clinic_signature_errors). Returns the seed object.
fn seed_arg_checked(
    fname: &str,
    data_pos: usize,
    args: &[Object],
    kwargs: &[(String, Object)],
    extra_kws: &[&str],
) -> Result<Option<Object>, RuntimeError> {
    if args.len() > data_pos + 1 {
        return Err(type_error(format!(
            "{fname}() takes at most {} positional argument{} ({} given)",
            data_pos + 1,
            if data_pos == 0 { "" } else { "s" },
            args.len()
        )));
    }
    let pos_data = args.get(data_pos);
    let kw_data = kw(kwargs, "data");
    if pos_data.is_some() && kw_data.is_some() {
        return Err(type_error(format!(
            "argument for {fname}() given by name ('data') and position ({})",
            data_pos + 1
        )));
    }
    for (k, _) in kwargs {
        let known = k == "data"
            || k == "string"
            || k == "usedforsecurity"
            || extra_kws.contains(&k.as_str());
        if !known {
            return Err(type_error(format!(
                "{fname}() got an unexpected keyword argument '{k}'"
            )));
        }
    }
    let kw_string = kw(kwargs, "string");
    if (pos_data.is_some() || kw_data.is_some()) && kw_string.is_some() {
        return Err(type_error(CONFLICTING_DATA_STRING));
    }
    // (`None` is data like any other non-buffer, refused by the hasher's
    // buffer check, as CPython refuses it.)
    Ok(pos_data.or(kw_data).or(kw_string).cloned())
}

fn algos_set() -> Object {
    Object::new_set_from(
        [
            "md5",
            "sha1",
            "sha224",
            "sha256",
            "sha384",
            "sha512",
            "sha3_224",
            "sha3_256",
            "sha3_384",
            "sha3_512",
            "shake_128",
            "shake_256",
            "blake2b",
            "blake2s",
        ]
        .iter()
        .map(|s| Object::from_static(s)),
    )
}

/// The builtin constructor table by (lowercased) algorithm name.
fn builtin_ctor_fn(
    name: &str,
) -> Option<fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>> {
    Some(match name {
        "md5" => make_md5,
        "sha1" => make_sha1,
        "sha224" => make_sha224,
        "sha256" => make_sha256,
        "sha384" => make_sha384,
        "sha512" => make_sha512,
        "sha3_224" => make_sha3_224,
        "sha3_256" => make_sha3_256,
        "sha3_384" => make_sha3_384,
        "sha3_512" => make_sha3_512,
        "shake_128" => make_shake_128,
        "shake_256" => make_shake_256,
        "blake2b" => make_blake2b,
        "blake2s" => make_blake2s,
        _ => return None,
    })
}

fn hash_new(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    // CPython: `new(name, data=b'', **kwargs)` — everything beyond `name`
    // is forwarded verbatim to the resolved constructor, which owns the
    // clinic validation (so blake2 parameters pass straight through:
    // test_case_blake2b_all_parameters).
    if args.len() > 2 {
        return Err(type_error(format!(
            "new() takes at most 2 positional arguments ({} given)",
            args.len()
        )));
    }
    if !args.is_empty() && kw(kwargs, "name").is_some() {
        return Err(type_error(
            "argument for new() given by name ('name') and position (1)",
        ));
    }
    let name = match args.first().or_else(|| kw(kwargs, "name")) {
        Some(Object::Str(s)) => s.to_string(),
        Some(_) => return Err(type_error("new() argument 'name' must be str")),
        None => return Err(type_error("new() missing required argument 'name' (pos 1)")),
    };
    let ctor_args = &args[usize::from(!args.is_empty())..];
    let fwd: Vec<(String, Object)> = kwargs
        .iter()
        .filter(|(k, _)| k != "name")
        .cloned()
        .collect();
    // A name registered in `__builtin_constructor_cache` shadows the builtin
    // table (CPython's `__get_builtin_constructor` checks the cache first).
    if let Some(ctor) = cache_lookup(&name) {
        if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: published by the enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            return interp.call_object(ctor, ctor_args, &fwd);
        }
        if let Object::Builtin(bf) = &ctor {
            return match &bf.call_kw {
                Some(f) => f(ctor_args, &fwd),
                None => (bf.call)(ctor_args),
            };
        }
    }
    match builtin_ctor_fn(&name.to_ascii_lowercase()) {
        Some(ctor) => ctor(ctor_args, &fwd),
        None => Err(value_error(format!("unsupported hash type {name}"))),
    }
}

/// Look a digest name up in the shared `__builtin_constructor_cache`.
fn cache_lookup(name: &str) -> Option<Object> {
    CTOR_CACHE
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|cache| cache.borrow().get(&crate::object::StrKey(name)).cloned())
}

fn cache_insert(key: &str, value: Object) {
    if let Some(cache) = CTOR_CACHE.lock().unwrap().as_ref() {
        cache
            .borrow_mut()
            .insert(DictKey(Object::from_str(key)), value);
    }
}

/// CPython's `hashlib.__get_builtin_constructor`: consult the shared
/// cache, then import the backing accelerator module — respecting
/// `sys.modules` poisoning (`sys.modules['_md5'] = None` must raise
/// ImportError → ValueError; test_get_builtin_constructor) — and memoise
/// its constructors under both spellings.
fn get_builtin_constructor_fn(args: &[Object]) -> Result<Object, RuntimeError> {
    let name_obj = args.first().ok_or_else(|| {
        type_error("__get_builtin_constructor() missing required argument 'name' (pos 1)")
    })?;
    if !matches!(name_obj, Object::Str(_)) {
        // CPython trips over `'unsupported hash type ' + name` when the
        // name isn't a str — a TypeError either way.
        return Err(type_error(format!(
            "can only concatenate str (not \"{}\") to str",
            name_obj.type_name_owned()
        )));
    }
    let name = name_obj.to_str();
    if let Some(c) = cache_lookup(&name) {
        return Ok(c);
    }
    type Plan = (&'static str, &'static [(&'static str, &'static str)]);
    let plan: Option<Plan> = match name.as_str() {
        "SHA1" | "sha1" => Some(("_sha1", &[("SHA1", "sha1")])),
        "MD5" | "md5" => Some(("_md5", &[("MD5", "md5")])),
        "SHA224" | "sha224" | "SHA256" | "sha256" => {
            Some(("_sha2", &[("SHA224", "sha224"), ("SHA256", "sha256")]))
        }
        "SHA384" | "sha384" | "SHA512" | "sha512" => {
            Some(("_sha2", &[("SHA384", "sha384"), ("SHA512", "sha512")]))
        }
        "SHA3_224" | "sha3_224" | "SHA3_256" | "sha3_256" | "SHA3_384" | "sha3_384"
        | "SHA3_512" | "sha3_512" | "SHAKE_128" | "shake_128" | "SHAKE_256" | "shake_256" => {
            Some((
                "_sha3",
                &[
                    ("SHA3_224", "sha3_224"),
                    ("SHA3_256", "sha3_256"),
                    ("SHA3_384", "sha3_384"),
                    ("SHA3_512", "sha3_512"),
                    ("SHAKE_128", "shake_128"),
                    ("SHAKE_256", "shake_256"),
                ],
            ))
        }
        "blake2b" | "blake2s" => {
            Some(("_blake2", &[("blake2b", "blake2b"), ("blake2s", "blake2s")]))
        }
        _ => None,
    };
    if let Some((module_name, entries)) = plan {
        if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: published by the enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            // ImportError → fall through (CPython: `except ImportError:
            // pass` — the hash is reported unsupported below).
            if let Ok(module) = interp.import_path(module_name) {
                for (upper, lower) in entries {
                    if let Ok(ctor) = interp.load_attr_public(&module, lower) {
                        cache_insert(upper, ctor.clone());
                        cache_insert(lower, ctor);
                    }
                }
            }
        }
    }
    cache_lookup(&name).ok_or_else(|| value_error(format!("unsupported hash type {name}")))
}

fn make_by_name(name: &str) -> Result<AnyHasher, RuntimeError> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "md5" => AnyHasher::Md5(Md5::new()),
        "sha1" => AnyHasher::Sha1(Sha1::new()),
        "sha224" => AnyHasher::Sha224(Sha224::new()),
        "sha256" => AnyHasher::Sha256(ring_hash(&ring::digest::SHA256)),
        "sha384" => AnyHasher::Sha384(ring_hash(&ring::digest::SHA384)),
        "sha512" => AnyHasher::Sha512(ring_hash(&ring::digest::SHA512)),
        "sha3_224" => AnyHasher::Sha3_224(Sha3_224::default()),
        "sha3_256" => AnyHasher::Sha3_256(Sha3_256::default()),
        "sha3_384" => AnyHasher::Sha3_384(Sha3_384::default()),
        "sha3_512" => AnyHasher::Sha3_512(Sha3_512::default()),
        "shake_128" => AnyHasher::Shake128(Shake128::default()),
        "shake_256" => AnyHasher::Shake256(Shake256::default()),
        "blake2b" => AnyHasher::Blake2b(Box::new(blake2b_simd::Params::new().to_state()), 64),
        "blake2s" => AnyHasher::Blake2s(Box::new(blake2s_simd::Params::new().to_state()), 32),
        other => return Err(value_error(format!("unsupported hash type: {other}"))),
    })
}

/// Parsed BLAKE2 keyword parameters (shared by `blake2b`/`blake2s`), with
/// the per-variant maxima CPython enforces (`b`: 64/16/16, `s`: 32/8/8).
struct Blake2Params {
    digest_size: usize,
    key: Vec<u8>,
    salt: Vec<u8>,
    person: Vec<u8>,
    fanout: u8,
    depth: u8,
    leaf_size: u32,
    node_offset: u64,
    node_depth: u8,
    inner_size: usize,
    last_node: bool,
    data: Option<Vec<u8>>,
}

fn kw<'a>(kwargs: &'a [(String, Object)], name: &str) -> Option<&'a Object> {
    kwargs.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn parse_blake2_params(
    args: &[Object],
    kwargs: &[(String, Object)],
    max_digest: usize,
    max_key_salt_person: (usize, usize, usize),
) -> Result<Blake2Params, RuntimeError> {
    let (max_key, max_salt, max_person) = max_key_salt_person;
    // Clinic validation (duplicated / unknown / conflicting keywords)
    // runs before any parameter range checks; it also yields the seed.
    let fname = if max_digest == 64 {
        "blake2b"
    } else {
        "blake2s"
    };
    let data = seed_arg_checked(
        fname,
        0,
        args,
        kwargs,
        &[
            "digest_size",
            "key",
            "salt",
            "person",
            "fanout",
            "depth",
            "leaf_size",
            "node_offset",
            "node_depth",
            "inner_size",
            "last_node",
        ],
    )?
    .map(|o| bytes_of(&o).map(std::borrow::Cow::into_owned))
    .transpose()?;
    // Integer parameter with clinic-style range enforcement. `hard_max`
    // distinguishes a *representation* overflow (leaf_size ≥ 2**32,
    // node_offset beyond the variant's offset width — OverflowError) from
    // a mere out-of-range value (ValueError); CPython's `_blake2` does
    // the same split (test_hashlib.check_blake2).
    let int_param =
        |name: &str, default: i64, min: i64, max: u64, hard: bool| -> Result<u64, RuntimeError> {
            let Some(o) = kw(kwargs, name) else {
                return Ok(default as u64);
            };
            let big = o
                .as_bigint()
                .ok_or_else(|| type_error(format!("'{name}' must be an integer")))?;
            use num_traits::ToPrimitive;
            if big < num_bigint::BigInt::from(min) {
                return Err(value_error(format!(
                    "{name} must be between {min} and {max}"
                )));
            }
            match big.to_u64().filter(|v| *v <= max) {
                Some(v) => Ok(v),
                None if hard => Err(overflow_error(format!("{name} is out of range"))),
                None => Err(value_error(format!(
                    "{name} must be between {min} and {max}"
                ))),
            }
        };
    let bytes_kw = |name: &str| -> Result<Vec<u8>, RuntimeError> {
        match kw(kwargs, name) {
            None => Ok(Vec::new()),
            Some(o) => bytes_of(o).map(std::borrow::Cow::into_owned),
        }
    };

    let digest_size = match kw(kwargs, "digest_size") {
        None => max_digest as i64,
        // A value that doesn't even fit i64 is certainly out of range.
        Some(o) => o.as_i64().unwrap_or(-1),
    };
    if digest_size < 1 || digest_size as usize > max_digest {
        return Err(value_error(format!(
            "digest_size for {} must be between 1 and {max_digest} bytes",
            if max_digest == 64 {
                "blake2b"
            } else {
                "blake2s"
            }
        )));
    }
    let key = bytes_kw("key")?;
    if key.len() > max_key {
        return Err(value_error(format!(
            "maximum key length is {max_key} bytes"
        )));
    }
    let salt = bytes_kw("salt")?;
    if salt.len() > max_salt {
        return Err(value_error(format!(
            "maximum salt length is {max_salt} bytes"
        )));
    }
    let person = bytes_kw("person")?;
    if person.len() > max_person {
        return Err(value_error(format!(
            "maximum person length is {max_person} bytes"
        )));
    }
    let inner_size = int_param("inner_size", 0, 0, max_digest as u64, false)?;
    // BLAKE2b carries a 64-bit node offset; BLAKE2s only 48 bits.
    let max_offset: u64 = if max_digest == 64 {
        u64::MAX
    } else {
        (1u64 << 48) - 1
    };
    Ok(Blake2Params {
        digest_size: digest_size as usize,
        key,
        salt,
        person,
        fanout: int_param("fanout", 1, 0, 255, false)? as u8,
        depth: int_param("depth", 1, 1, 255, false)? as u8,
        leaf_size: int_param("leaf_size", 0, 0, u64::from(u32::MAX), true)? as u32,
        node_offset: int_param("node_offset", 0, 0, max_offset, true)?,
        node_depth: int_param("node_depth", 0, 0, 255, false)? as u8,
        inner_size: inner_size as usize,
        last_node: kw(kwargs, "last_node")
            .map(Object::is_truthy)
            .unwrap_or(false),
        data,
    })
}

/// Build a configured BLAKE2b state from constructor arguments.
fn blake2b_state(args: &[Object], kwargs: &[(String, Object)]) -> Result<AnyHasher, RuntimeError> {
    // (No parameters, the usual call: a copy of the default state, the
    // data hashed where it is.)
    if kwargs.is_empty() && args.len() <= 1 {
        static DEFAULT: std::sync::OnceLock<blake2b_simd::State> = std::sync::OnceLock::new();
        let mut state = DEFAULT
            .get_or_init(|| blake2b_simd::Params::new().to_state())
            .clone();
        if let Some(o) = args.first() {
            state.update(&bytes_of(o)?);
        }
        return Ok(AnyHasher::Blake2b(Box::new(state), 64));
    }
    let p = parse_blake2_params(args, kwargs, 64, (64, 16, 16))?;
    let mut params = blake2b_simd::Params::new();
    params
        .hash_length(p.digest_size)
        .fanout(p.fanout)
        .max_depth(p.depth)
        .max_leaf_length(p.leaf_size)
        .node_offset(p.node_offset)
        .node_depth(p.node_depth)
        .inner_hash_length(p.inner_size)
        .last_node(p.last_node);
    if !p.key.is_empty() {
        params.key(&p.key);
    }
    if !p.salt.is_empty() {
        params.salt(&p.salt);
    }
    if !p.person.is_empty() {
        params.personal(&p.person);
    }
    let mut state = params.to_state();
    if let Some(d) = &p.data {
        state.update(d);
    }
    Ok(AnyHasher::Blake2b(Box::new(state), p.digest_size))
}

/// Build a configured BLAKE2s state from constructor arguments.
fn blake2s_state(args: &[Object], kwargs: &[(String, Object)]) -> Result<AnyHasher, RuntimeError> {
    // (No parameters, the usual call: a copy of the default state, the
    // data hashed where it is.)
    if kwargs.is_empty() && args.len() <= 1 {
        static DEFAULT: std::sync::OnceLock<blake2s_simd::State> = std::sync::OnceLock::new();
        let mut state = DEFAULT
            .get_or_init(|| blake2s_simd::Params::new().to_state())
            .clone();
        if let Some(o) = args.first() {
            state.update(&bytes_of(o)?);
        }
        return Ok(AnyHasher::Blake2s(Box::new(state), 32));
    }
    let p = parse_blake2_params(args, kwargs, 32, (32, 8, 8))?;
    let mut params = blake2s_simd::Params::new();
    params
        .hash_length(p.digest_size)
        .fanout(p.fanout)
        .max_depth(p.depth)
        .max_leaf_length(p.leaf_size)
        .node_offset(p.node_offset)
        .node_depth(p.node_depth)
        .inner_hash_length(p.inner_size)
        .last_node(p.last_node);
    if !p.key.is_empty() {
        params.key(&p.key);
    }
    if !p.salt.is_empty() {
        params.salt(&p.salt);
    }
    if !p.person.is_empty() {
        params.personal(&p.person);
    }
    let mut state = params.to_state();
    if let Some(d) = &p.data {
        state.update(d);
    }
    Ok(AnyHasher::Blake2s(Box::new(state), p.digest_size))
}

/// The BLAKE2 constructors are *types* in CPython (`_blake2.blake2b`),
/// with the parameter maxima exposed as class attributes
/// (test_blake2b/test_blake2s assert `constructor.SALT_SIZE` etc).
fn blake2_class(
    name: &'static str,
    sizes: (i64, i64, i64, i64),
    init: fn(&[Object], &[(String, Object)]) -> Result<Object, RuntimeError>,
) -> Rc<TypeObject> {
    let bt = crate::builtin_types::builtin_types();
    let (salt, person, key, digest) = sizes;
    let mut dict = DictData::default();
    macro_rules! method {
        ($name:literal, $body:expr) => {
            dict.insert(
                DictKey(Object::from_static($name)),
                Object::Builtin(Rc::new(BuiltinFn {
                    name: $name,
                    binds_instance: true,
                    call: crate::plain_args::call($name, $body),
                    call_kw: None,
                })),
            );
        };
    }
    dict.insert(
        DictKey(Object::from_static("__init__")),
        Object::Builtin(Rc::new(BuiltinFn {
            name: "__init__",
            binds_instance: true,
            call: crate::plain_args::call("__init__", move |args| init(args, &[])),
            call_kw: Some(crate::plain_args::call_kw("__init__", init)),
        })),
    );
    dict.insert(DictKey(Object::from_static("SALT_SIZE")), Object::Int(salt));
    dict.insert(
        DictKey(Object::from_static("PERSON_SIZE")),
        Object::Int(person),
    );
    dict.insert(
        DictKey(Object::from_static("MAX_KEY_SIZE")),
        Object::Int(key),
    );
    dict.insert(
        DictKey(Object::from_static("MAX_DIGEST_SIZE")),
        Object::Int(digest),
    );
    method!("__repr__", hasher_repr);
    method!("update", hasher_update);
    method!("digest", hasher_digest);
    method!("hexdigest", hasher_hexdigest);
    method!("copy", hasher_copy);
    TypeObject::new_with_flags(
        name,
        vec![bt.object_.clone()],
        dict,
        crate::types::TypeFlags {
            is_exception: false,
            is_builtin: true,
        },
    )
    .inspect(|cls| super::handle_table::watch_owner_class(cls, hasher_died))
    .expect("blake2 class must linearise")
}

fn blake2b_class() -> Rc<TypeObject> {
    static CLS: OnceLock<Rc<TypeObject>> = OnceLock::new();
    CLS.get_or_init(|| blake2_class("blake2b", (16, 16, 64, 64), blake2b_init))
        .clone()
}

fn blake2s_class() -> Rc<TypeObject> {
    static CLS: OnceLock<Rc<TypeObject>> = OnceLock::new();
    CLS.get_or_init(|| blake2_class("blake2s", (8, 8, 32, 32), blake2s_init))
        .clone()
}

fn blake2b_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    blake2_init_common(args, kwargs, blake2b_state)
}

fn blake2s_init(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    blake2_init_common(args, kwargs, blake2s_state)
}

fn blake2_init_common(
    args: &[Object],
    kwargs: &[(String, Object)],
    build: fn(&[Object], &[(String, Object)]) -> Result<AnyHasher, RuntimeError>,
) -> Result<Object, RuntimeError> {
    let Some(Object::Instance(inst)) = args.first() else {
        return Err(type_error("expected blake2 instance"));
    };
    let state = build(&args[1..], kwargs)?;
    fill_hasher_instance(inst, state, None);
    Ok(Object::None)
}

fn make_blake2b(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    Ok(make_hasher_instance(blake2b_state(args, kwargs)?))
}

fn make_blake2s(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    Ok(make_hasher_instance(blake2s_state(args, kwargs)?))
}

fn make_sha3_224(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Sha3_224(Sha3_224::default()), args, kwargs)
}

fn make_sha3_256(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Sha3_256(Sha3_256::default()), args, kwargs)
}

fn make_sha3_384(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Sha3_384(Sha3_384::default()), args, kwargs)
}

fn make_sha3_512(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Sha3_512(Sha3_512::default()), args, kwargs)
}

fn make_shake_128(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Shake128(Shake128::default()), args, kwargs)
}

fn make_shake_256(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Shake256(Shake256::default()), args, kwargs)
}

fn make_md5(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Md5(Md5::new()), args, kwargs)
}

fn make_sha1(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Sha1(Sha1::new()), args, kwargs)
}

fn make_sha224(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(AnyHasher::Sha224(Sha224::new()), args, kwargs)
}

fn make_sha256(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(
        AnyHasher::Sha256(ring_hash(&ring::digest::SHA256)),
        args,
        kwargs,
    )
}

fn make_sha384(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(
        AnyHasher::Sha384(ring_hash(&ring::digest::SHA384)),
        args,
        kwargs,
    )
}

fn make_sha512(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    seeded(
        AnyHasher::Sha512(ring_hash(&ring::digest::SHA512)),
        args,
        kwargs,
    )
}

/// A constructor's hasher, fed its seed: positional index 0, or the
/// `data=`/`string=` keyword, validated with clinic precedence.
/// `usedforsecurity=` is accepted and ignored (we never link OpenSSL, so
/// FIPS mode is moot).
fn seeded(
    mut hasher: AnyHasher,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    match seed_arg_checked(hasher.name(), 0, args, kwargs, &[])? {
        None => {}
        // (A `bytes`, `bytearray` or contiguous `memoryview` hashed where
        // it is.)
        Some(o)
            if matches!(
                o,
                Object::Bytes(_) | Object::ByteArray(_) | Object::MemoryView(_)
            ) =>
        {
            o.check_simple_buffer()?;
            if o.with_bytes_view(|d| hasher.update(d)).is_none() {
                hasher.update(&bytes_of(&o)?);
            }
        }
        Some(o) => hasher.update(&bytes_of(&o)?),
    }
    Ok(make_hasher_instance(hasher))
}

fn bytes_of(obj: &Object) -> Result<std::borrow::Cow<'_, [u8]>, RuntimeError> {
    use std::borrow::Cow;
    obj.check_simple_buffer()?;
    // Hashers consume the buffer protocol only: `bytes`, `bytearray`,
    // `memoryview` (and their subclasses). A `str` is rejected with
    // CPython's exact message — `test_hmac` asserts `update("…")` raises.
    // (A `bytes` object's bytes are hashed where they are.)
    if let Some(v) = obj.bytes_cow() {
        return Ok(v);
    }
    if let Some(v) = obj.native_value().as_ref().and_then(Object::as_bytes_view) {
        return Ok(Cow::Owned(v));
    }
    // Buffer-protocol fallback for objects that expose memory but aren't
    // bytes/bytearray/memoryview themselves (`array.array`, `mmap`, …):
    // snapshot `memoryview(obj)` through the running interpreter. `str`
    // never qualifies (CPython demands an explicit encode), so it is
    // rejected before the protocol is consulted.
    let is_str =
        matches!(obj, Object::Str(_)) || matches!(obj.native_value(), Some(Object::Str(_)));
    if !is_str {
        if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
            // SAFETY: published by the enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            let mv_ctor = interp
                .builtins_dict()
                .borrow()
                .get(&DictKey(Object::from_static("memoryview")))
                .cloned();
            if let Some(mv_ctor) = mv_ctor {
                if let Ok(mv) = interp.call_object(mv_ctor, &[obj.clone()], &[]) {
                    if let Some(v) = mv.as_bytes_view() {
                        return Ok(Cow::Owned(v));
                    }
                }
            }
        }
    }
    Err(type_error(if is_str {
        "Strings must be encoded before hashing"
    } else {
        "object supporting the buffer API required"
    }))
}

/// `hashlib.file_digest(fileobj, digest, /, *, _bufsize=2**18)` — port of
/// CPython's helper. `digest` is a name (→ `new(name)`) or a zero-arg
/// constructor. Uses the `getbuffer()` fast path when available, otherwise
/// a `readinto()` loop. Needs the running interpreter to drive the file
/// object's Python-level methods.
fn file_digest(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let ptr = crate::vm_singletons::current_interpreter_ptr()
        .ok_or_else(|| type_error("file_digest() requires a running interpreter"))?;
    // SAFETY: published by the enclosing VM frame on this thread.
    let interp = unsafe { &mut *ptr };

    let fileobj = args
        .first()
        .cloned()
        .ok_or_else(|| type_error("file_digest() missing required argument 'fileobj' (pos 1)"))?;
    let digest = args
        .get(1)
        .cloned()
        .ok_or_else(|| type_error("file_digest() missing required argument 'digest' (pos 2)"))?;

    let digestobj = match &digest {
        Object::Str(name) => make_hasher_instance(make_by_name(name)?),
        callable => interp.call_object(callable.clone(), &[], &[])?,
    };
    let update = interp.load_attr_public(&digestobj, "update")?;

    // BytesIO fast path: a single `update(getbuffer())`.
    if let Ok(getbuffer) = interp.load_attr_public(&fileobj, "getbuffer") {
        let buffer = interp.call_object(getbuffer, &[], &[])?;
        interp.call_object(update, &[buffer], &[])?;
        return Ok(digestobj);
    }

    // Only readable binary files implement `readinto()`. Text files lack
    // it; write-only files report `readable() == False`. CPython rejects
    // both (and `None`) with `ValueError` before reading.
    let readinto = interp.load_attr_public(&fileobj, "readinto").ok();
    let readable = match interp.load_attr_public(&fileobj, "readable") {
        Ok(r) => interp
            .call_object(r, &[], &[])
            .map(|v| v.is_truthy())
            .unwrap_or(false),
        Err(_) => false,
    };
    let Some(readinto) = readinto.filter(|_| readable) else {
        return Err(value_error("'fileobj' is not a readable binary file"));
    };

    let bufsize = kwargs
        .iter()
        .find(|(k, _)| k == "_bufsize")
        .and_then(|(_, v)| v.as_usize())
        .filter(|n| *n > 0)
        .unwrap_or(1 << 18);
    let buf = Object::new_bytearray(vec![0u8; bufsize]);
    loop {
        let size = interp.call_object(readinto.clone(), &[buf.clone()], &[])?;
        // `readinto()` returning `None` signals a non-blocking stream with
        // no data ready — CPython raises `BlockingIOError`.
        if matches!(size, Object::None) {
            return Err(blocking_io_error(
                "'fileobj.readinto()' returned None, file is in non-blocking mode",
            ));
        }
        let n = match size.as_usize() {
            Some(0) | None => break,
            Some(n) => n,
        };
        let chunk = {
            let all = buf.as_bytes_view().unwrap_or_default();
            Object::new_bytes(&all[..n.min(all.len())])
        };
        interp.call_object(update.clone(), &[chunk], &[])?;
    }
    Ok(digestobj)
}

/// The arguments `names` of a key derivation function called `func`, the
/// first `positional` of which may come by position and `required` of which
/// must come, matched as CPython's clinic code matches them.
fn kdf_args<const N: usize>(
    func: &str,
    names: [&str; N],
    positional: usize,
    required: usize,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<[Option<Object>; N], RuntimeError> {
    if args.len() > positional {
        return Err(type_error(if positional == 1 {
            format!(
                "{func}() takes exactly 1 positional argument ({} given)",
                args.len()
            )
        } else {
            format!(
                "{func}() takes at most {N} arguments ({} given)",
                args.len() + kwargs.len()
            )
        }));
    }
    let mut out: [Option<Object>; N] = std::array::from_fn(|i| args.get(i).cloned());
    for (k, v) in kwargs {
        let Some(i) = names.iter().position(|n| n == k) else {
            return Err(type_error(format!(
                "{func}() got an unexpected keyword argument '{k}'"
            )));
        };
        if i < args.len() {
            return Err(type_error(format!(
                "argument for {func}() given by name ('{k}') and position ({})",
                i + 1
            )));
        }
        out[i] = Some(v.clone());
    }
    match out[..required].iter().position(Option::is_none) {
        Some(i) => Err(type_error(format!(
            "{func}() missing required argument '{}' (pos {})",
            names[i],
            i + 1
        ))),
        None => Ok(out),
    }
}

/// The bytes of a bytes-like argument, or the clinic's error for another.
fn kdf_bytes(value: &Object) -> Result<Vec<u8>, RuntimeError> {
    match value {
        Object::Str(_) | Object::WStr(_) | Object::None | Object::Int(_) => {
            Err(type_error(format!(
                "a bytes-like object is required, not '{}'",
                value.type_name_owned()
            )))
        }
        _ => bytes_of(value).map(std::borrow::Cow::into_owned),
    }
}

/// An integer argument as a C `long`.
fn kdf_long(value: &Object) -> Result<i64, RuntimeError> {
    let n = crate::stdlib::math::index_bigint(value)?;
    i64::try_from(n).map_err(|_| overflow_error("Python int too large to convert to C long"))
}

/// `pbkdf2_hmac(hash_name, password, salt, iterations, dklen=None)`.
fn hash_pbkdf2(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    use ::hmac::{Hmac, Mac};
    let names = ["hash_name", "password", "salt", "iterations", "dklen"];
    let [name, password, salt, iterations, dklen] =
        kdf_args("pbkdf2_hmac", names, 5, 4, args, kwargs)?.map(|a| a.unwrap_or(Object::None));
    let Object::Str(name) = &name else {
        return Err(type_error(format!(
            "pbkdf2_hmac() argument 'hash_name' must be str, not {}",
            name.type_name_owned()
        )));
    };
    let (password, salt) = (kdf_bytes(&password)?, kdf_bytes(&salt)?);
    let iterations = kdf_long(&iterations)?;
    let hasher = make_by_name(name)?;
    if iterations < 1 {
        return Err(value_error("iteration value must be greater than 0."));
    }
    if iterations > i64::from(i32::MAX) {
        return Err(overflow_error("iteration value is too great."));
    }
    let dklen = match &dklen {
        Object::None => hasher.digest_size(),
        given => kdf_long(given)?,
    };
    if dklen < 1 {
        return Err(value_error("key length must be greater than 0."));
    }
    if dklen > i64::from(i32::MAX) {
        return Err(overflow_error("key length is too great."));
    }
    let mut out = vec![0u8; dklen as usize];

    // The key is hashed once, and each round starts from copies of its two
    // states: a round is two compressions.
    macro_rules! rounds {
        ($digest:ty) => {{
            let keyed = <Hmac<$digest> as Mac>::new_from_slice(&password)
                .expect("HMAC accepts any key length");
            derive_blocks(&mut out, &salt, iterations, |parts| {
                let mut mac = keyed.clone();
                for part in parts {
                    mac.update(part);
                }
                mac.finalize().into_bytes()
            });
        }};
    }
    crate::gil::allow_threads_then(|| {
        use ring::pbkdf2 as kdf;
        let algorithm = match &hasher {
            AnyHasher::Sha256(_) => kdf::PBKDF2_HMAC_SHA256,
            AnyHasher::Sha384(_) => kdf::PBKDF2_HMAC_SHA384,
            AnyHasher::Sha512(_) => kdf::PBKDF2_HMAC_SHA512,
            AnyHasher::Sha1(_) => return rounds!(Sha1),
            AnyHasher::Md5(_) => return rounds!(Md5),
            AnyHasher::Sha224(_) => return rounds!(Sha224),
            _ => {
                let block = hasher.block_size() as usize;
                let mut key = password.clone();
                if key.len() > block {
                    let mut h = hasher.clone_state();
                    h.update(&key);
                    key = h.digest(None);
                }
                key.resize(block, 0);
                let padded = |pad: u8| {
                    let mut h = hasher.clone_state();
                    h.update(&key.iter().map(|b| b ^ pad).collect::<Vec<u8>>());
                    h
                };
                let (inner, outer) = (padded(0x36), padded(0x5c));
                return derive_blocks(&mut out, &salt, iterations, |parts| {
                    let (mut i, mut o) = (inner.clone_state(), outer.clone_state());
                    for part in parts {
                        i.update(part);
                    }
                    o.update(&i.digest(None));
                    o.digest(None)
                });
            }
        };
        let rounds = std::num::NonZeroU32::new(iterations as u32).expect("at least one");
        kdf::derive(algorithm, rounds, &salt, &password, &mut out);
    });
    Ok(Object::new_bytes(out))
}

/// PBKDF2 (RFC 8018, section 5.2) into `out`, with `prf` the keyed function
/// of the parts one after another.
fn derive_blocks<T: AsRef<[u8]> + AsMut<[u8]> + Clone>(
    out: &mut [u8],
    salt: &[u8],
    iterations: i64,
    prf: impl Fn(&[&[u8]]) -> T,
) {
    let size = prf(&[]).as_ref().len();
    if size == 0 {
        return;
    }
    for (i, chunk) in out.chunks_mut(size).enumerate() {
        let mut u = prf(&[salt, &(i as u32 + 1).to_be_bytes()]);
        let mut t = u.clone();
        for _ in 1..iterations {
            u = prf(&[u.as_ref()]);
            for (acc, byte) in t.as_mut().iter_mut().zip(u.as_ref()) {
                *acc ^= *byte;
            }
        }
        chunk.copy_from_slice(&t.as_ref()[..chunk.len()]);
    }
}

/// `scrypt(password, *, salt, n, r, p, maxmem=0, dklen=64)`.
fn hash_scrypt(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let names = ["password", "salt", "n", "r", "p", "maxmem", "dklen"];
    let [password, salt, n, r, p, maxmem, dklen] = kdf_args("scrypt", names, 1, 5, args, kwargs)?;
    let word = |o: Option<Object>| -> Result<u64, RuntimeError> {
        let value = crate::stdlib::math::index_bigint(&o.expect("required"))?;
        if value.sign() == num_bigint::Sign::Minus {
            return Err(value_error("Cannot convert negative int"));
        }
        u64::try_from(value).map_err(|_| overflow_error("Python int too large for C unsigned long"))
    };
    let bytes = |o: Option<Object>| kdf_bytes(&o.expect("required"));
    let (password, salt) = (bytes(password)?, bytes(salt)?);
    let (n, r, p) = (word(n)?, word(r)?, word(p)?);
    let maxmem = maxmem.map_or(Ok(0), |v| kdf_long(&v))?;
    let dklen = dklen.map_or(Ok(64), |v| kdf_long(&v))?;
    if n < 2 || !n.is_power_of_two() {
        return Err(value_error("n must be a power of 2."));
    }
    if !(0..=i64::from(i32::MAX)).contains(&maxmem) {
        return Err(value_error(format!(
            "maxmem must be positive and smaller than {}",
            i32::MAX
        )));
    }
    if !(1..=i64::from(i32::MAX)).contains(&dklen) {
        return Err(value_error(format!(
            "dklen must be greater than 0 and smaller than {}",
            i32::MAX
        )));
    }
    if r == 0 || p == 0 {
        return Err(value_error(
            "Invalid parameter combination for n, r, p, maxmem.",
        ));
    }
    let params = u32::try_from(r)
        .ok()
        .zip(u32::try_from(p).ok())
        .and_then(|(r, p)| scrypt::Params::new(n.trailing_zeros() as u8, r, p, 32).ok());
    // (OpenSSL's count of the memory used, and its limit of 32 MiB unless
    // the caller has one.)
    let limit = if maxmem == 0 { 32 << 20 } else { maxmem } as f64;
    // (So that no product of two of them overflows.)
    let (n, r, p) = (n as f64, r as f64, p as f64);
    let fits = 128.0 * r * p + 128.0 * r * (n + 2.0) <= limit;
    let Some(params) = params.filter(|_| fits) else {
        return Err(value_error(
            "[digital envelope routines] memory limit exceeded",
        ));
    };
    let mut out = vec![0u8; dklen as usize];
    crate::gil::allow_threads_then(|| scrypt::scrypt(&password, &salt, &params, &mut out))
        .map_err(|e| value_error(e.to_string()))?;
    Ok(Object::new_bytes(out))
}
