//! The `errno` built-in module.
//!
//! Mirrors CPython's `errno` constants for the POSIX (and Windows-
//! compatible) error numbers user code reaches for. The numeric
//! values are taken from `libc` on the host platform, falling back to
//! the canonical POSIX numbers on platforms where `libc` is not
//! linked. We do not depend on the `libc` crate; the values below are
//! the POSIX-blessed numbers that match Linux and macOS.
//!
//! The module exposes both the constants and an `errorcode` dict that
//! maps the integer value back to the symbolic name — exactly the
//! shape `traceback` / `OSError(errno, ...)` formatters expect.

use crate::sync::Rc;
use crate::sync::RefCell;

use crate::import::ModuleCache;
use crate::object::{DictData, DictKey, Object, PyModule};

/// Windows' own numbers: the C runtime's, but for the errors of sockets,
/// for which CPython has Winsock's under both of their names. The last name of
/// a number is the one in `errorcode`.
#[cfg(windows)]
const WINDOWS: [(&str, i64); 136] = [
    ("EPERM", 1),
    ("ENOENT", 2),
    ("ESRCH", 3),
    ("EINTR", 4),
    ("EIO", 5),
    ("ENXIO", 6),
    ("E2BIG", 7),
    ("ENOEXEC", 8),
    ("EBADF", 9),
    ("ECHILD", 10),
    ("EAGAIN", 11),
    ("ENOMEM", 12),
    ("EACCES", 13),
    ("EFAULT", 14),
    ("EBUSY", 16),
    ("EEXIST", 17),
    ("EXDEV", 18),
    ("ENODEV", 19),
    ("ENOTDIR", 20),
    ("EISDIR", 21),
    ("EINVAL", 22),
    ("ENFILE", 23),
    ("EMFILE", 24),
    ("ENOTTY", 25),
    ("EFBIG", 27),
    ("ENOSPC", 28),
    ("ESPIPE", 29),
    ("EROFS", 30),
    ("EMLINK", 31),
    ("EPIPE", 32),
    ("EDOM", 33),
    ("ERANGE", 34),
    ("EDEADLOCK", 36),
    ("EDEADLK", 36),
    ("ENAMETOOLONG", 38),
    ("ENOLCK", 39),
    ("ENOSYS", 40),
    ("ENOTEMPTY", 41),
    ("EILSEQ", 42),
    ("EBADMSG", 104),
    ("ECANCELED", 105),
    ("EIDRM", 111),
    ("ENODATA", 120),
    ("ENOLINK", 121),
    ("ENOMSG", 122),
    ("ENOSR", 124),
    ("ENOSTR", 125),
    ("ENOTRECOVERABLE", 127),
    ("ENOTSUP", 129),
    ("EOVERFLOW", 132),
    ("EOWNERDEAD", 133),
    ("EPROTO", 134),
    ("ETIME", 137),
    ("ETXTBSY", 139),
    ("EWOULDBLOCK", 10035),
    ("EINPROGRESS", 10036),
    ("EALREADY", 10037),
    ("ENOTSOCK", 10038),
    ("EDESTADDRREQ", 10039),
    ("EMSGSIZE", 10040),
    ("EPROTOTYPE", 10041),
    ("ENOPROTOOPT", 10042),
    ("EPROTONOSUPPORT", 10043),
    ("ESOCKTNOSUPPORT", 10044),
    ("EOPNOTSUPP", 10045),
    ("EPFNOSUPPORT", 10046),
    ("EAFNOSUPPORT", 10047),
    ("EADDRINUSE", 10048),
    ("EADDRNOTAVAIL", 10049),
    ("ENETDOWN", 10050),
    ("ENETUNREACH", 10051),
    ("ENETRESET", 10052),
    ("ECONNABORTED", 10053),
    ("ECONNRESET", 10054),
    ("ENOBUFS", 10055),
    ("EISCONN", 10056),
    ("ENOTCONN", 10057),
    ("ESHUTDOWN", 10058),
    ("ETOOMANYREFS", 10059),
    ("ETIMEDOUT", 10060),
    ("ECONNREFUSED", 10061),
    ("ELOOP", 10062),
    ("EHOSTDOWN", 10064),
    ("EHOSTUNREACH", 10065),
    ("EUSERS", 10068),
    ("EDQUOT", 10069),
    ("ESTALE", 10070),
    ("EREMOTE", 10071),
    ("WSABASEERR", 10000),
    ("WSAEINTR", 10004),
    ("WSAEBADF", 10009),
    ("WSAEACCES", 10013),
    ("WSAEFAULT", 10014),
    ("WSAEINVAL", 10022),
    ("WSAEMFILE", 10024),
    ("WSAEWOULDBLOCK", 10035),
    ("WSAEINPROGRESS", 10036),
    ("WSAEALREADY", 10037),
    ("WSAENOTSOCK", 10038),
    ("WSAEDESTADDRREQ", 10039),
    ("WSAEMSGSIZE", 10040),
    ("WSAEPROTOTYPE", 10041),
    ("WSAENOPROTOOPT", 10042),
    ("WSAEPROTONOSUPPORT", 10043),
    ("WSAESOCKTNOSUPPORT", 10044),
    ("WSAEOPNOTSUPP", 10045),
    ("WSAEPFNOSUPPORT", 10046),
    ("WSAEAFNOSUPPORT", 10047),
    ("WSAEADDRINUSE", 10048),
    ("WSAEADDRNOTAVAIL", 10049),
    ("WSAENETDOWN", 10050),
    ("WSAENETUNREACH", 10051),
    ("WSAENETRESET", 10052),
    ("WSAECONNABORTED", 10053),
    ("WSAECONNRESET", 10054),
    ("WSAENOBUFS", 10055),
    ("WSAEISCONN", 10056),
    ("WSAENOTCONN", 10057),
    ("WSAESHUTDOWN", 10058),
    ("WSAETOOMANYREFS", 10059),
    ("WSAETIMEDOUT", 10060),
    ("WSAECONNREFUSED", 10061),
    ("WSAELOOP", 10062),
    ("WSAENAMETOOLONG", 10063),
    ("WSAEHOSTDOWN", 10064),
    ("WSAEHOSTUNREACH", 10065),
    ("WSAENOTEMPTY", 10066),
    ("WSAEPROCLIM", 10067),
    ("WSAEUSERS", 10068),
    ("WSAEDQUOT", 10069),
    ("WSAESTALE", 10070),
    ("WSAEREMOTE", 10071),
    ("WSASYSNOTREADY", 10091),
    ("WSAVERNOTSUPPORTED", 10092),
    ("WSANOTINITIALISED", 10093),
    ("WSAEDISCON", 10101),
];

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    let mut errorcode = DictData::default();
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("errno"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Standard errno system symbols."),
        );

        // On unix the numeric value comes from the host `libc` so it
        // matches what real syscalls return (e.g. `EINPROGRESS` is 115
        // on Linux but 36 on macOS) and round-trips against
        // `OSError.errno`. On other platforms we fall back to the
        // canonical Linux numbers. `errorcode` maps value → name; when
        // two names share a value (`EAGAIN`/`EWOULDBLOCK`), the last
        // insertion wins, matching how CPython overwrites the slot.
        #[cfg(unix)]
        macro_rules! e {
            ($name:literal, $libc:ident, $_fallback:literal) => {
                let v = i64::from(libc::$libc);
                d.insert(DictKey(Object::from_static($name)), Object::Int(v));
                errorcode.insert(DictKey(Object::Int(v)), Object::from_static($name));
            };
        }
        #[cfg(windows)]
        for (name, v) in WINDOWS {
            d.insert(DictKey(Object::from_static(name)), Object::Int(v));
            errorcode.insert(DictKey(Object::Int(v)), Object::from_static(name));
        }
        #[cfg(not(any(unix, windows)))]
        macro_rules! e {
            ($name:literal, $libc:ident, $fallback:literal) => {
                d.insert(DictKey(Object::from_static($name)), Object::Int($fallback));
                errorcode.insert(DictKey(Object::Int($fallback)), Object::from_static($name));
            };
        }

        #[cfg(not(windows))]
        {
            e!("EPERM", EPERM, 1);
            e!("ENOENT", ENOENT, 2);
            e!("ESRCH", ESRCH, 3);
            e!("EINTR", EINTR, 4);
            e!("EIO", EIO, 5);
            e!("ENXIO", ENXIO, 6);
            e!("E2BIG", E2BIG, 7);
            e!("ENOEXEC", ENOEXEC, 8);
            e!("EBADF", EBADF, 9);
            e!("ECHILD", ECHILD, 10);
            e!("EAGAIN", EAGAIN, 11);
            e!("EWOULDBLOCK", EWOULDBLOCK, 11);
            e!("ENOMEM", ENOMEM, 12);
            e!("EACCES", EACCES, 13);
            e!("EFAULT", EFAULT, 14);
            e!("ENOTBLK", ENOTBLK, 15);
            e!("EBUSY", EBUSY, 16);
            e!("EEXIST", EEXIST, 17);
            e!("EXDEV", EXDEV, 18);
            e!("ENODEV", ENODEV, 19);
            e!("ENOTDIR", ENOTDIR, 20);
            e!("EISDIR", EISDIR, 21);
            e!("EINVAL", EINVAL, 22);
            e!("ENFILE", ENFILE, 23);
            e!("EMFILE", EMFILE, 24);
            e!("ENOTTY", ENOTTY, 25);
            e!("ETXTBSY", ETXTBSY, 26);
            e!("EFBIG", EFBIG, 27);
            e!("ENOSPC", ENOSPC, 28);
            e!("ESPIPE", ESPIPE, 29);
            e!("EROFS", EROFS, 30);
            e!("EMLINK", EMLINK, 31);
            e!("EPIPE", EPIPE, 32);
            e!("EDOM", EDOM, 33);
            e!("ERANGE", ERANGE, 34);
            e!("EDEADLK", EDEADLK, 35);
            e!("ENAMETOOLONG", ENAMETOOLONG, 36);
            e!("ENOLCK", ENOLCK, 37);
            e!("ENOSYS", ENOSYS, 38);
            e!("ENOTEMPTY", ENOTEMPTY, 39);
            e!("ELOOP", ELOOP, 40);
            e!("ENOMSG", ENOMSG, 42);
            e!("EIDRM", EIDRM, 43);

            e!("EPROTO", EPROTO, 71);
            e!("EOVERFLOW", EOVERFLOW, 75);
            e!("ENOTSOCK", ENOTSOCK, 88);
            e!("EDESTADDRREQ", EDESTADDRREQ, 89);
            e!("EMSGSIZE", EMSGSIZE, 90);
            e!("EPROTOTYPE", EPROTOTYPE, 91);
            e!("ENOPROTOOPT", ENOPROTOOPT, 92);
            e!("EPROTONOSUPPORT", EPROTONOSUPPORT, 93);
            e!("ESOCKTNOSUPPORT", ESOCKTNOSUPPORT, 94);
            e!("EOPNOTSUPP", EOPNOTSUPP, 95);
            e!("ENOTSUP", ENOTSUP, 95);
            e!("EPFNOSUPPORT", EPFNOSUPPORT, 96);
            e!("EAFNOSUPPORT", EAFNOSUPPORT, 97);
            e!("EADDRINUSE", EADDRINUSE, 98);
            e!("EADDRNOTAVAIL", EADDRNOTAVAIL, 99);
            e!("ENETDOWN", ENETDOWN, 100);
            e!("ENETUNREACH", ENETUNREACH, 101);
            e!("ENETRESET", ENETRESET, 102);
            e!("ECONNABORTED", ECONNABORTED, 103);
            e!("ECONNRESET", ECONNRESET, 104);
            e!("ENOBUFS", ENOBUFS, 105);
            e!("EISCONN", EISCONN, 106);
            e!("ENOTCONN", ENOTCONN, 107);
            e!("ESHUTDOWN", ESHUTDOWN, 108);
            e!("ETOOMANYREFS", ETOOMANYREFS, 109);
            e!("ETIMEDOUT", ETIMEDOUT, 110);
            e!("ECONNREFUSED", ECONNREFUSED, 111);
            e!("EHOSTDOWN", EHOSTDOWN, 112);
            e!("EHOSTUNREACH", EHOSTUNREACH, 113);
            e!("EALREADY", EALREADY, 114);
            e!("EINPROGRESS", EINPROGRESS, 115);
            e!("ESTALE", ESTALE, 116);
            e!("EDQUOT", EDQUOT, 122);
            e!("ECANCELED", ECANCELED, 125);
        }

        d.insert(
            DictKey(Object::from_static("errorcode")),
            crate::gc_trace::built(Object::Dict(Rc::new(RefCell::new(errorcode)))),
        );
    }
    Rc::new(PyModule {
        name: "errno".to_owned(),
        filename: None,
        dict,
    })
}
