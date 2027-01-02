#![allow(
    clippy::cast_lossless,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::borrow_as_ptr,
    clippy::struct_field_names
)]

//! The `resource` built-in module.
//!
//! Resource usage queries and limits — the POSIX subset of CPython's
//! `resource` module. `getrusage()` is exposed as a NamedTuple-shaped
//! object (we model it as a tuple plus a type marker for ``isinstance``
//! checks); `getrlimit()` / `setrlimit()` use raw libc.

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::error::{os_error, overflow_error, type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};

/// Coerce a Python object to a C `int` resource id, matching CPython's
/// `getrlimit`/`setrlimit` argument parsing: an out-of-range int raises
/// `OverflowError` (`Object::Long` never fits, since it auto-demotes to
/// `Int` when it does), a non-int raises `TypeError`.
fn resource_id(obj: &Object) -> Result<i32, RuntimeError> {
    match obj {
        Object::Int(n) => i32::try_from(*n)
            .map_err(|_| overflow_error("Python int too large to convert to C int")),
        Object::Bool(b) => Ok(i32::from(*b)),
        Object::Long(_) => Err(overflow_error("Python int too large to convert to C int")),
        _ => Err(type_error("an integer is required")),
    }
}

/// Coerce a Python object to an `rlim_t`, mirroring CPython 3.13's
/// `py2rlim` (`Modules/resource.c`): the value is written into an
/// unsigned 8-byte buffer. A negative int is only accepted when its
/// two's-complement low 64 bits equal `RLIM_INFINITY` *and* it fits in
/// 8 signed bytes (so `-1` maps to infinity on Linux but is a
/// `ValueError` on macOS, where `RLIM_INFINITY` is `2**63-1`); any
/// other negative raises `ValueError` and a value needing more than 8
/// bytes raises `OverflowError` (test_resource test_fsize_negative /
/// test_fsize_not_too_big).
fn rlim_from_obj(obj: &Object) -> Result<u64, RuntimeError> {
    let (neg, fits_8_bytes, low64): (bool, bool, u64) = match obj {
        Object::Int(n) => (*n < 0, true, *n as u64),
        Object::Bool(b) => (false, true, u64::from(*b)),
        Object::Long(big) => {
            use num_bigint::BigInt;
            use num_traits::{Signed, ToPrimitive};
            let neg = big.is_negative();
            let fits = if neg {
                big.to_i64().is_some()
            } else {
                big.to_u64().is_some()
            };
            let modulus = BigInt::from(1u8) << 64u32;
            let mut low = (&**big) % &modulus;
            if low.is_negative() {
                low += &modulus;
            }
            let low64 = low.to_u64().unwrap_or(0);
            (neg, fits, low64)
        }
        other => {
            return Err(type_error(format!(
                "'{}' object cannot be interpreted as an integer",
                other.type_name_owned()
            )))
        }
    };
    let infinity = rlim_infinity() as u64;
    if neg && (low64 != infinity || !fits_8_bytes) {
        return Err(value_error("Cannot convert negative int"));
    }
    if !fits_8_bytes {
        return Err(overflow_error(
            "Python int too large to convert to C rlim_t",
        ));
    }
    Ok(low64)
}

/// CPython's `rlim2py`: a limit as an `int`, "no limit" as the module's
/// `RLIM_INFINITY`.
fn rlim_to_obj(limit: u64) -> Object {
    if limit == rlim_infinity() as u64 {
        return Object::Int(rlim_infinity());
    }
    i64::try_from(limit).map_or_else(
        |_| Object::int_from_bigint(num_bigint::BigInt::from(limit)),
        Object::Int,
    )
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("resource"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Resource usage information and limits."),
        );

        // Sentinel for "no limit" (RLIM_INFINITY).
        d.insert(
            DictKey(Object::from_static("RLIM_INFINITY")),
            Object::Int(rlim_infinity()),
        );

        // RLIMIT_* constants.
        for (name, value) in RLIMIT_CONSTANTS {
            d.insert(DictKey(Object::from_static(name)), Object::Int(*value));
        }
        // RUSAGE_* constants.
        for (name, value) in RUSAGE_CONSTANTS {
            d.insert(DictKey(Object::from_static(name)), Object::Int(*value));
        }

        d.insert(
            DictKey(Object::from_static("getrlimit")),
            builtin("getrlimit", resource_getrlimit),
        );
        d.insert(
            DictKey(Object::from_static("setrlimit")),
            builtin("setrlimit", resource_setrlimit),
        );
        d.insert(
            DictKey(Object::from_static("getrusage")),
            builtin("getrusage", resource_getrusage),
        );
        d.insert(
            DictKey(Object::from_static("getpagesize")),
            builtin("getpagesize", resource_getpagesize),
        );
        d.insert(
            DictKey(Object::from_static("struct_rusage")),
            Object::Type(struct_rusage_type()),
        );
    }
    Rc::new(PyModule {
        name: "resource".to_owned(),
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

fn resource_getrlimit(args: &[Object]) -> Result<Object, RuntimeError> {
    if args.len() != 1 {
        return Err(type_error(format!(
            "getrlimit() takes exactly 1 argument ({} given)",
            args.len()
        )));
    }
    let which = resource_id(&args[0])?;
    let mut rlim = RawRlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let ret = unsafe { libc_getrlimit(which, &mut rlim) };
    if ret != 0 {
        return Err(os_error(format!(
            "getrlimit({which}) failed: errno={}",
            last_os_error_code()
        )));
    }
    Ok(Object::new_tuple_array([
        rlim_to_obj(rlim.rlim_cur),
        rlim_to_obj(rlim.rlim_max),
    ]))
}

fn resource_setrlimit(args: &[Object]) -> Result<Object, RuntimeError> {
    if args.len() != 2 {
        return Err(type_error(format!(
            "setrlimit() takes exactly 2 arguments ({} given)",
            args.len()
        )));
    }
    let which = resource_id(&args[0])?;
    // CPython converts via `PySequence_Tuple`, so *any* iterable —
    // including an old-style `__len__`/`__getitem__` sequence — is
    // accepted (test_resource test_setrusage_refcount); a wrong length
    // is a ValueError ("expected a tuple of 2 integers"). Element
    // type/overflow errors come from `rlim_from_obj`.
    let items: Vec<Object> = match &args[1] {
        Object::Tuple(t) => t.iter().cloned().collect(),
        Object::List(l) => l.borrow().clone(),
        other => {
            let ptr = crate::vm_singletons::current_interpreter_ptr().ok_or_else(|| {
                type_error("setrlimit() argument 2 must be a sequence of 2 integers")
            })?;
            // SAFETY: published by the enclosing VM frame on this thread.
            let interp = unsafe { &mut *ptr };
            let iter = interp.iter_object(other.clone()).map_err(|_| {
                type_error("setrlimit() argument 2 must be a sequence of 2 integers")
            })?;
            let mut collected = Vec::new();
            while let Some(item) = interp.iter_next_object(iter.clone())? {
                collected.push(item);
            }
            collected
        }
    };
    if items.len() != 2 {
        return Err(value_error("expected a tuple of 2 integers"));
    }
    let rlim = RawRlimit {
        rlim_cur: rlim_from_obj(&items[0])?,
        rlim_max: rlim_from_obj(&items[1])?,
    };
    let ret = unsafe { libc_setrlimit(which, &rlim) };
    if ret != 0 {
        // CPython maps the two common setrlimit errnos to ValueError so a
        // negative/oversized limit (EINVAL) or an attempt to raise a hard
        // limit without privilege (EPERM) is catchable as ValueError
        // (test_resource.test_fsize_negative / test_setrlimit).
        let e = last_os_error_code();
        return Err(match e {
            libc::EINVAL => value_error("current limit exceeds maximum limit"),
            libc::EPERM => value_error("not allowed to raise maximum limit"),
            _ => os_error(format!("setrlimit({which}) failed: errno={e}")),
        });
    }
    Ok(Object::None)
}

fn resource_getrusage(args: &[Object]) -> Result<Object, RuntimeError> {
    // Clinic signature: exactly one positional int (test_getrusage
    // asserts TypeError for zero and two arguments).
    if args.len() != 1 {
        return Err(type_error(format!(
            "getrusage() takes exactly 1 argument ({} given)",
            args.len()
        )));
    }
    let who = resource_id(&args[0])?;
    let mut ru = RawRusage::default();
    let ret = unsafe { libc_getrusage(who, &mut ru) };
    if ret != 0 {
        let e = last_os_error_code();
        if e == libc::EINVAL {
            return Err(value_error("invalid who parameter"));
        }
        return Err(os_error(format!("getrusage({who}) failed: errno={e}")));
    }
    let utime = ru.ru_utime_sec as f64 + (ru.ru_utime_usec as f64) / 1.0e6;
    let stime = ru.ru_stime_sec as f64 + (ru.ru_stime_usec as f64) / 1.0e6;
    // CPython returns a `struct_rusage` struct sequence, not a bare tuple —
    // Pillow's leak-test helper reads `.ru_maxrss` by name (RFC 0075 WS9).
    Ok(rusage_object(vec![
        Object::Float(utime),
        Object::Float(stime),
        Object::Int(ru.ru_maxrss as i64),
        Object::Int(ru.ru_ixrss as i64),
        Object::Int(ru.ru_idrss as i64),
        Object::Int(ru.ru_isrss as i64),
        Object::Int(ru.ru_minflt as i64),
        Object::Int(ru.ru_majflt as i64),
        Object::Int(ru.ru_nswap as i64),
        Object::Int(ru.ru_inblock as i64),
        Object::Int(ru.ru_oublock as i64),
        Object::Int(ru.ru_msgsnd as i64),
        Object::Int(ru.ru_msgrcv as i64),
        Object::Int(ru.ru_nsignals as i64),
        Object::Int(ru.ru_nvcsw as i64),
        Object::Int(ru.ru_nivcsw as i64),
    ]))
}

/// A `resource.struct_rusage` of `values`, which `os.wait3` and `os.wait4`
/// return too.
pub(crate) fn rusage_object(values: Vec<Object>) -> Object {
    super::os::struct_seq_instance(struct_rusage_type(), &RUSAGE_FIELDS, values)
}

/// `resource.struct_rusage` field names (CPython's `struct_rusage` docs
/// order, `Modules/resource.c`).
const RUSAGE_FIELDS: [&str; 16] = [
    "ru_utime",
    "ru_stime",
    "ru_maxrss",
    "ru_ixrss",
    "ru_idrss",
    "ru_isrss",
    "ru_minflt",
    "ru_majflt",
    "ru_nswap",
    "ru_inblock",
    "ru_oublock",
    "ru_msgsnd",
    "ru_msgrcv",
    "ru_nsignals",
    "ru_nvcsw",
    "ru_nivcsw",
];

fn struct_rusage_type() -> Rc<crate::types::TypeObject> {
    super::os::struct_seq_type("struct_rusage", "resource", &RUSAGE_FIELDS)
}

fn resource_getpagesize(_args: &[Object]) -> Result<Object, RuntimeError> {
    let pg = unsafe { libc_getpagesize() };
    Ok(Object::Int(pg as i64))
}

fn last_os_error_code() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

// ---------------------------------------------------------------------
// Raw C bindings. We declare them inline to keep dependencies light.
// ---------------------------------------------------------------------

#[repr(C)]
#[allow(non_camel_case_types)]
struct RawRlimit {
    rlim_cur: u64,
    rlim_max: u64,
}

#[repr(C)]
#[derive(Default)]
#[allow(non_camel_case_types)]
struct RawRusage {
    ru_utime_sec: i64,
    ru_utime_usec: i64,
    ru_stime_sec: i64,
    ru_stime_usec: i64,
    ru_maxrss: i64,
    ru_ixrss: i64,
    ru_idrss: i64,
    ru_isrss: i64,
    ru_minflt: i64,
    ru_majflt: i64,
    ru_nswap: i64,
    ru_inblock: i64,
    ru_oublock: i64,
    ru_msgsnd: i64,
    ru_msgrcv: i64,
    ru_nsignals: i64,
    ru_nvcsw: i64,
    ru_nivcsw: i64,
}

#[cfg(unix)]
unsafe fn libc_getrlimit(which: i32, rlim: *mut RawRlimit) -> i32 {
    unsafe {
        extern "C" {
            fn getrlimit(which: i32, rlim: *mut RawRlimit) -> i32;
        }
        getrlimit(which, rlim)
    }
}

#[cfg(not(unix))]
unsafe fn libc_getrlimit(_which: i32, _rlim: *mut RawRlimit) -> i32 {
    -1
}

#[cfg(unix)]
unsafe fn libc_setrlimit(which: i32, rlim: *const RawRlimit) -> i32 {
    unsafe {
        extern "C" {
            fn setrlimit(which: i32, rlim: *const RawRlimit) -> i32;
        }
        setrlimit(which, rlim)
    }
}

#[cfg(not(unix))]
unsafe fn libc_setrlimit(_which: i32, _rlim: *const RawRlimit) -> i32 {
    -1
}

#[cfg(unix)]
unsafe fn libc_getrusage(who: i32, ru: *mut RawRusage) -> i32 {
    unsafe {
        extern "C" {
            fn getrusage(who: i32, ru: *mut RawRusage) -> i32;
        }
        getrusage(who, ru)
    }
}

#[cfg(not(unix))]
unsafe fn libc_getrusage(_who: i32, _ru: *mut RawRusage) -> i32 {
    -1
}

#[cfg(unix)]
unsafe fn libc_getpagesize() -> i32 {
    unsafe {
        extern "C" {
            fn getpagesize() -> i32;
        }
        getpagesize()
    }
}

#[cfg(not(unix))]
unsafe fn libc_getpagesize() -> i32 {
    4096
}

// (Linux's is every bit set, which Python shows as -1.)
#[cfg(all(target_pointer_width = "64", target_os = "linux"))]
fn rlim_infinity() -> i64 {
    -1
}

#[cfg(all(target_pointer_width = "64", not(target_os = "linux")))]
fn rlim_infinity() -> i64 {
    i64::MAX
}

#[cfg(not(target_pointer_width = "64"))]
fn rlim_infinity() -> i64 {
    i32::MAX as i64
}

#[cfg(target_os = "macos")]
const RLIMIT_CONSTANTS: &[(&str, i64)] = &[
    ("RLIMIT_CPU", 0),
    ("RLIMIT_FSIZE", 1),
    ("RLIMIT_DATA", 2),
    ("RLIMIT_STACK", 3),
    ("RLIMIT_CORE", 4),
    ("RLIMIT_RSS", 5),
    ("RLIMIT_MEMLOCK", 6),
    ("RLIMIT_NPROC", 7),
    ("RLIMIT_NOFILE", 8),
    ("RLIMIT_AS", 5),
];

#[cfg(not(target_os = "macos"))]
const RLIMIT_CONSTANTS: &[(&str, i64)] = &[
    ("RLIMIT_CPU", 0),
    ("RLIMIT_FSIZE", 1),
    ("RLIMIT_DATA", 2),
    ("RLIMIT_STACK", 3),
    ("RLIMIT_CORE", 4),
    ("RLIMIT_RSS", 5),
    ("RLIMIT_NPROC", 6),
    ("RLIMIT_NOFILE", 7),
    ("RLIMIT_MEMLOCK", 8),
    ("RLIMIT_AS", 9),
    ("RLIMIT_LOCKS", 10),
    ("RLIMIT_SIGPENDING", 11),
    ("RLIMIT_MSGQUEUE", 12),
    ("RLIMIT_NICE", 13),
    ("RLIMIT_RTPRIO", 14),
    ("RLIMIT_RTTIME", 15),
];

const RUSAGE_CONSTANTS: &[(&str, i64)] = &[
    ("RUSAGE_SELF", 0),
    ("RUSAGE_CHILDREN", -1),
    #[cfg(not(target_os = "macos"))]
    ("RUSAGE_THREAD", 1),
];
