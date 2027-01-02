//! `os.statvfs` and `os.fstatvfs`, a file system's sizes and limits, which
//! `multiprocessing`'s shared memory and `shutil.disk_usage` ask for; and
//! `os.chown`, `os.fchown`, and `os.lchown`, a file's owner, which `tarfile`
//! sets when root unpacks an archive; and Linux's `os.copy_file_range`, with
//! which `shutil` copies files (some file systems then share their blocks).

use crate::error::{
    io_error_to_py, io_error_to_py_path, overflow_error, type_error, value_error, RuntimeError,
};
use crate::object::{DictData, DictKey, Object};
use crate::stdlib::os::{
    builtin_kw, dir_fd_arg, path_to_string, struct_seq_instance_keyed, struct_seq_type_layout,
};
use crate::sync::Rc;
use crate::types::TypeObject;

/// The result's fields; the last is reached by its name alone.
const FIELDS: [&str; 11] = [
    "f_bsize",
    "f_frsize",
    "f_blocks",
    "f_bfree",
    "f_bavail",
    "f_files",
    "f_ffree",
    "f_favail",
    "f_flag",
    "f_namemax",
    "f_fsid",
];

fn result_type() -> Rc<TypeObject> {
    let slots = FIELDS.iter().map(|f| Some(*f)).collect();
    struct_seq_type_layout("statvfs_result", "os", slots, FIELDS.len() - 1)
}

pub(super) fn install(d: &mut DictData) {
    let mut add = |name: &'static str, value: Object| {
        d.insert(DictKey(Object::from_static(name)), value);
    };
    add("statvfs", builtin_kw("statvfs", statvfs));
    add("fstatvfs", builtin_kw("fstatvfs", fstatvfs));
    add("statvfs_result", Object::Type(result_type()));
    add("chown", builtin_kw("chown", chown));
    add("fchown", builtin_kw("fchown", fchown));
    add("lchown", builtin_kw("lchown", lchown));
    add("ST_RDONLY", Object::Int(libc::ST_RDONLY as i64));
    add("ST_NOSUID", Object::Int(libc::ST_NOSUID as i64));
    #[cfg(target_os = "linux")]
    add(
        "copy_file_range",
        builtin_kw("copy_file_range", copy_file_range),
    );
    #[cfg(target_os = "linux")]
    for (name, flag) in [
        ("ST_NODEV", libc::ST_NODEV),
        ("ST_NOEXEC", libc::ST_NOEXEC),
        ("ST_SYNCHRONOUS", libc::ST_SYNCHRONOUS),
        ("ST_MANDLOCK", libc::ST_MANDLOCK),
        ("ST_WRITE", libc::ST_WRITE),
        ("ST_APPEND", libc::ST_APPEND),
        ("ST_NOATIME", libc::ST_NOATIME),
        ("ST_NODIRATIME", libc::ST_NODIRATIME),
        ("ST_RELATIME", libc::ST_RELATIME),
    ] {
        add(name, Object::Int(flag as i64));
    }
}

/// `os.copy_file_range(src, dst, count, offset_src=None, offset_dst=None)`.
#[cfg(target_os = "linux")]
fn copy_file_range(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    const NAMES: [&str; 5] = ["src", "dst", "count", "offset_src", "offset_dst"];
    if args.len() + kwargs.len() > NAMES.len() {
        return Err(type_error(format!(
            "copy_file_range() takes at most 5 arguments ({} given)",
            args.len() + kwargs.len()
        )));
    }
    let mut bound: [Option<&Object>; 5] = std::array::from_fn(|i| args.get(i));
    for (key, value) in kwargs {
        let Some(at) = NAMES.iter().position(|name| name == key) else {
            return Err(type_error(format!(
                "copy_file_range() got an unexpected keyword argument '{key}'"
            )));
        };
        if bound[at].replace(value).is_some() {
            return Err(type_error(format!(
                "argument for copy_file_range() given by name ('{key}') and position ({})",
                at + 1
            )));
        }
    }
    let whole = |at: usize| match bound[at] {
        None => Err(type_error(format!(
            "copy_file_range() missing required argument '{}' (pos {})",
            NAMES[at],
            at + 1
        ))),
        Some(value) => crate::builtins::coerce_index_i64(value),
    };
    let descriptor = |at: usize| {
        libc::c_int::try_from(whole(at)?)
            .map_err(|_| overflow_error("Python int too large to convert to C int"))
    };
    let offset = |at: usize| match bound[at] {
        None | Some(Object::None) => Ok(None),
        Some(_) => whole(at).map(Some),
    };
    let (src, dst) = (descriptor(0)?, descriptor(1)?);
    let count = usize::try_from(whole(2)?)
        .map_err(|_| value_error("negative value for 'count' not allowed"))?;
    let (from, to) = (offset(3)?, offset(4)?);
    let at = |offset: &mut Option<i64>| {
        offset
            .as_mut()
            .map_or(std::ptr::null_mut(), std::ptr::from_mut)
    };
    loop {
        // (The system writes the places that it got to; a call that a signal
        // broke off starts again from the first ones.)
        let (mut from, mut to) = (from, to);
        let (from, to) = (at(&mut from), at(&mut to));
        let (from, to) = (from as usize, to as usize);
        let copied = crate::gil::allow_threads_then(|| {
            // SAFETY: descriptors and places in this frame.
            let n = unsafe {
                libc::copy_file_range(
                    src,
                    from as *mut libc::off64_t,
                    dst,
                    to as *mut libc::off64_t,
                    count,
                    0,
                )
            };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n)
            }
        });
        match copied {
            Ok(n) => return Ok(Object::Int(n as i64)),
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => {
                crate::stdlib::os::service_pending_signals()?;
            }
            Err(e) => return Err(io_error_to_py(&e)),
        }
    }
}

/// The one argument of `func`, by position or as `name`.
fn argument(
    func: &str,
    name: &str,
    args: &[Object],
    kwargs: &[(String, Object)],
) -> Result<Object, RuntimeError> {
    match (args, kwargs) {
        ([arg], []) => Ok(arg.clone()),
        ([], [(k, arg)]) if k == name => Ok(arg.clone()),
        ([], []) => Err(type_error(format!(
            "{func}() missing required argument '{name}' (pos 1)"
        ))),
        ([], [(k, _)]) => Err(type_error(format!(
            "{func}() got an unexpected keyword argument '{k}'"
        ))),
        _ => Err(type_error(format!(
            "{func}() takes at most 1 argument ({} given)",
            args.len() + kwargs.len()
        ))),
    }
}

/// `fill` run without the GIL (a network's file system may take its time),
/// again after a signal.
fn asked(
    mut fill: impl FnMut(*mut libc::statvfs) -> libc::c_int,
) -> Result<libc::statvfs, std::io::Error> {
    // SAFETY: plain data, all zeros a valid value.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    loop {
        let filled = crate::gil::allow_threads_then(|| {
            if fill(&raw mut st) == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
        match filled {
            Ok(()) => return Ok(st),
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => {}
            Err(e) => return Err(e),
        }
    }
}

// (The C types differ from system to system.)
#[allow(clippy::unnecessary_cast, clippy::cast_lossless)]
fn result(st: &libc::statvfs) -> Object {
    let values: [u64; 11] = [
        st.f_bsize as u64,
        st.f_frsize as u64,
        st.f_blocks as u64,
        st.f_bfree as u64,
        st.f_bavail as u64,
        st.f_files as u64,
        st.f_ffree as u64,
        st.f_favail as u64,
        st.f_flag as u64,
        st.f_namemax as u64,
        st.f_fsid as u64,
    ];
    let mut values: Vec<Object> = values
        .iter()
        .map(|&v| Object::int_from_bigint(num_bigint::BigInt::from(v)))
        .collect();
    let id = values.pop().into_iter().collect::<Vec<_>>();
    let keys: Vec<DictKey> = FIELDS
        .iter()
        .map(|f| DictKey(crate::stdlib::sys::intern_name(f)))
        .collect();
    struct_seq_instance_keyed(result_type(), &keys, values, &id)
}

fn descriptor(fd: i64) -> Result<libc::c_int, RuntimeError> {
    libc::c_int::try_from(fd).map_err(|_| {
        overflow_error(if fd < 0 {
            "fd is less than minimum"
        } else {
            "fd is greater than maximum"
        })
    })
}

fn of_descriptor(fd: i64) -> Result<Object, RuntimeError> {
    let fd = descriptor(fd)?;
    // SAFETY: `asked` hands over a writable result.
    asked(|st| unsafe { libc::fstatvfs(fd, st) })
        .map(|st| result(&st))
        .map_err(|e| io_error_to_py(&e))
}

/// `os.statvfs(path)`: a path or a descriptor.
fn statvfs(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let path = argument("statvfs", "path", args, kwargs)?;
    match &path {
        Object::Int(fd) => return of_descriptor(*fd),
        Object::Bool(fd) => return of_descriptor(i64::from(*fd)),
        _ => {}
    }
    let (shown, c_path) = c_path_of(&path, "statvfs")?;
    // SAFETY: as above; `c_path` outlives the call.
    asked(|st| unsafe { libc::statvfs(c_path.as_ptr(), st) })
        .map(|st| result(&st))
        .map_err(|e| io_error_to_py_path(&e, &path, &shown))
}

/// `os.fstatvfs(fd)`.
fn fstatvfs(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    match argument("fstatvfs", "fd", args, kwargs)? {
        Object::Int(fd) => of_descriptor(fd),
        Object::Bool(fd) => of_descriptor(i64::from(fd)),
        other => Err(type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            other.type_name_owned()
        ))),
    }
}

/// `path` as text for messages and as the system takes it.
fn c_path_of(path: &Object, func: &str) -> Result<(String, std::ffi::CString), RuntimeError> {
    if matches!(
        path,
        Object::None | Object::Float(_) | Object::List(_) | Object::Tuple(_) | Object::Dict(_)
    ) {
        let kinds = if func == "lchown" {
            "string, bytes or os.PathLike"
        } else {
            "string, bytes, os.PathLike or integer"
        };
        return Err(type_error(format!(
            "{func}: path should be {kinds}, not {}",
            path.type_name_owned()
        )));
    }
    let null = || value_error(format!("{func}: embedded null character in path"));
    if matches!(path, Object::Str(s) if s.as_bytes().contains(&0)) {
        return Err(null());
    }
    let shown = path_to_string(path, func)?;
    let c_path = std::ffi::CString::new(shown.as_bytes()).map_err(|_| null())?;
    Ok((shown, c_path))
}

/// The arguments of `func(first, uid, gid)`, whose first is called `first`.
fn owner_arguments(
    func: &str,
    first: &str,
    args: &[Object],
    kwargs: &[(String, Object)],
    keyword_only: &[&str],
) -> Result<(Object, libc::uid_t, libc::gid_t), RuntimeError> {
    let names = [first, "uid", "gid"];
    if args.len() > 3 {
        return Err(type_error(format!(
            "{func}() takes at most 3 positional arguments ({} given)",
            args.len()
        )));
    }
    let mut found = [args.first(), args.get(1), args.get(2)];
    for (k, v) in kwargs {
        if let Some(i) = names.iter().position(|n| n == k) {
            if found[i].is_some() {
                return Err(type_error(format!(
                    "argument for {func}() given by name ('{k}') and position ({})",
                    i + 1
                )));
            }
            found[i] = Some(v);
        } else if !keyword_only.contains(&k.as_str()) {
            return Err(type_error(format!(
                "{func}() got an unexpected keyword argument '{k}'"
            )));
        }
    }
    let of = |i: usize| {
        found[i].ok_or_else(|| {
            type_error(format!(
                "{func}() missing required argument '{}' (pos {})",
                names[i],
                i + 1
            ))
        })
    };
    let first = of(0)?.clone();
    Ok((first, id_of(of(1)?, "uid")?, id_of(of(2)?, "gid")?))
}

/// A user's or group's number, -1 for "leave it".
fn id_of(obj: &Object, name: &str) -> Result<u32, RuntimeError> {
    if matches!(obj, Object::Str(_) | Object::Float(_) | Object::None) {
        return Err(type_error(format!(
            "{name} should be integer, not {}",
            obj.type_name_owned()
        )));
    }
    let n = crate::stdlib::math::index_bigint(obj)?;
    if n == num_bigint::BigInt::from(-1) {
        return Ok(u32::MAX);
    }
    match u32::try_from(&n) {
        Ok(id) => Ok(id),
        _ if n < num_bigint::BigInt::from(0) => {
            Err(overflow_error(format!("{name} is less than minimum")))
        }
        _ => Err(overflow_error(format!("{name} is greater than maximum"))),
    }
}

/// A `chown` call without the GIL, again after a signal.
fn change(mut call: impl FnMut() -> libc::c_int) -> Result<(), std::io::Error> {
    loop {
        let done = crate::gil::allow_threads_then(|| {
            if call() == 0 {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
        match done {
            Err(e) if e.raw_os_error() == Some(libc::EINTR) => {}
            done => return done,
        }
    }
}

/// `os.chown(path, uid, gid, *, dir_fd=None, follow_symlinks=True)`.
fn chown(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let only = ["dir_fd", "follow_symlinks"];
    let (path, uid, gid) = owner_arguments("chown", "path", args, kwargs, &only)?;
    let dir_fd = dir_fd_arg(kwargs)?;
    let follow = kwargs
        .iter()
        .find(|(k, _)| k == "follow_symlinks")
        .is_none_or(|(_, v)| v.is_truthy());
    if let Some(fd) = match &path {
        Object::Int(fd) => Some(*fd),
        Object::Bool(fd) => Some(i64::from(*fd)),
        _ => None,
    } {
        if dir_fd.is_some() {
            return Err(value_error("chown: can't specify both dir_fd and fd"));
        }
        if !follow {
            return Err(value_error(
                "chown: cannot use fd and follow_symlinks together",
            ));
        }
        return owner_of_descriptor("chown", fd, uid, gid);
    }
    change_path("chown", &path, dir_fd, uid, gid, follow)
}

/// `os.lchown(path, uid, gid)`: a link's own owner.
fn lchown(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let (path, uid, gid) = owner_arguments("lchown", "path", args, kwargs, &[])?;
    change_path("lchown", &path, None, uid, gid, false)
}

fn change_path(
    func: &str,
    path: &Object,
    dir_fd: Option<libc::c_int>,
    uid: libc::uid_t,
    gid: libc::gid_t,
    follow: bool,
) -> Result<Object, RuntimeError> {
    let (shown, c_path) = c_path_of(path, func)?;
    audit_chown(path, uid, gid, dir_fd.unwrap_or(-1))?;
    let flags = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    let at = dir_fd.unwrap_or(libc::AT_FDCWD);
    // SAFETY: `c_path` outlives the call.
    change(|| unsafe { libc::fchownat(at, c_path.as_ptr(), uid, gid, flags) })
        .map_err(|e| io_error_to_py_path(&e, path, &shown))?;
    Ok(Object::None)
}

fn owner_of_descriptor(
    func: &str,
    fd: i64,
    uid: libc::uid_t,
    gid: libc::gid_t,
) -> Result<Object, RuntimeError> {
    let n = descriptor(fd)?;
    audit_chown(&Object::Int(fd), uid, gid, -1)?;
    // SAFETY: takes no pointers.
    change(|| unsafe { libc::fchown(n, uid, gid) }).map_err(|e| match func {
        "chown" => io_error_to_py_path(&e, &Object::Int(fd), &fd.to_string()),
        _ => io_error_to_py(&e),
    })?;
    Ok(Object::None)
}

fn audit_chown(path: &Object, uid: u32, gid: u32, dir_fd: i32) -> Result<(), RuntimeError> {
    let id = |n: u32| Object::Int(if n == u32::MAX { -1 } else { i64::from(n) });
    crate::stdlib::sys::audit_event(
        "os.chown",
        &[
            path.clone(),
            id(uid),
            id(gid),
            Object::Int(i64::from(dir_fd)),
        ],
    )
}

/// `os.fchown(fd, uid, gid)`.
fn fchown(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
    let (fd, uid, gid) = owner_arguments("fchown", "fd", args, kwargs, &[])?;
    match fd {
        Object::Int(fd) => owner_of_descriptor("fchown", fd, uid, gid),
        Object::Bool(fd) => owner_of_descriptor("fchown", i64::from(fd), uid, gid),
        other => Err(type_error(format!(
            "'{}' object cannot be interpreted as an integer",
            other.type_name_owned()
        ))),
    }
}
