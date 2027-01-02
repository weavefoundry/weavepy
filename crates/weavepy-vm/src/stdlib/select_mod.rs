//! The `select` built-in module (RFC 0039 WS6; Windows arm RFC 0063 WS4).
//!
//! Faithful, `libc`-backed I/O multiplexing primitives:
//!
//!   * `select.select(rlist, wlist, xlist, timeout=None)` — over `poll(2)`
//!     on POSIX and Winsock `select()` on Windows, returning the *original*
//!     objects that are ready (CPython maps the ready descriptors back to
//!     the passed-in file objects).
//!   * `select.poll()` — a real `poll(2)` object
//!     (`register`/`modify`/`unregister`/`poll`) — POSIX only, so
//!     `hasattr(select, 'poll')` stays truthful on NT.
//!   * `select.kqueue()` / `select.kevent(...)` + the `KQ_*` constants
//!     on macOS/BSD — over `kqueue(2)`/`kevent(2)`.
//!
//! All blocking calls drop the GIL (so other threads run) and stay
//! responsive to signals: WeavePy can't rely on the kernel delivering a
//! process-directed signal (`signal.alarm`) to the OS thread the VM is
//! blocked on, so the main thread waits in short slices and runs any
//! tripped Python signal handler between them — a handler that raises
//! abandons the wait with that exception, matching CPython interrupting
//! `select`/`poll`/`kevent` (`test_selectors.test_select_interrupt_*`).
//!
//! The frozen `selectors` module (a verbatim CPython port) layers
//! `SelectSelector` / `PollSelector` / `KqueueSelector` /
//! `DefaultSelector` on top of these, which is what asyncio drives.

use crate::sync::Rc;
use crate::sync::RefCell;

#[cfg(not(windows))]
use crate::error::os_error;
#[cfg(any(unix, windows))]
use crate::error::type_error;
use crate::error::RuntimeError;
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};

#[cfg(any(unix, windows))]
use std::time::{Duration, Instant};

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    // (`select()` can be a program's first call of Winsock.)
    #[cfg(windows)]
    crate::stdlib::socket_mod::start_winsock();
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("select"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("Wait for I/O completion on file descriptors."),
        );

        // `poll` event flags — the host's real `poll(2)` values, so the
        // masks we hand `selectors` round-trip through `libc::poll`.
        // What a pipe takes in one piece (`subprocess` writes a child's
        // input in pieces of this size).
        #[cfg(unix)]
        d.insert(
            DictKey(Object::from_static("PIPE_BUF")),
            Object::Int(libc::PIPE_BUF as i64),
        );
        for (name, val) in poll_constants() {
            d.insert(DictKey(Object::from_str(name)), Object::Int(val));
        }

        d.insert(
            DictKey(Object::from_static("select")),
            b("select", select_select),
        );

        // CPython exposes `select.poll` as a *factory* whose result type
        // is not directly instantiable
        // (`test_select.test_disallow_instantiation`).
        #[cfg(unix)]
        {
            d.insert(
                DictKey(Object::from_static("poll")),
                b("poll", poll_factory),
            );
        }

        // kqueue / kevent + KQ_* on macOS/BSD (no-op elsewhere).
        kqueue_impl::install(&mut d);

        #[cfg(target_os = "linux")]
        epoll_impl::install(&mut d);

        // CPython 3.3+ aliases the module's `error` to OSError.
        d.insert(
            DictKey(Object::from_static("error")),
            Object::Type(crate::builtin_types::builtin_types().os_error.clone()),
        );
    }
    Rc::new(PyModule {
        name: "select".to_owned(),
        filename: None,
        dict,
    })
}

fn b(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    }))
}

#[cfg(unix)]
fn method(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: true,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    }))
}

#[cfg(unix)]
fn poll_constants() -> Vec<(&'static str, i64)> {
    vec![
        ("POLLIN", i64::from(libc::POLLIN)),
        ("POLLPRI", i64::from(libc::POLLPRI)),
        ("POLLOUT", i64::from(libc::POLLOUT)),
        ("POLLERR", i64::from(libc::POLLERR)),
        ("POLLHUP", i64::from(libc::POLLHUP)),
        ("POLLNVAL", i64::from(libc::POLLNVAL)),
        ("POLLRDNORM", i64::from(libc::POLLRDNORM)),
        ("POLLRDBAND", i64::from(libc::POLLRDBAND)),
        ("POLLWRNORM", i64::from(libc::POLLWRNORM)),
        ("POLLWRBAND", i64::from(libc::POLLWRBAND)),
    ]
}

#[cfg(not(unix))]
fn poll_constants() -> Vec<(&'static str, i64)> {
    vec![
        ("POLLIN", 0x001),
        ("POLLPRI", 0x002),
        ("POLLOUT", 0x004),
        ("POLLERR", 0x008),
        ("POLLHUP", 0x010),
        ("POLLNVAL", 0x020),
    ]
}

// ---------------------------------------------------------------------------
// Signal-aware blocking
// ---------------------------------------------------------------------------

/// Run any pending OS-signal handlers on the main thread, propagating a
/// handler that raises. No-op (and cheap) when nothing is tripped.
#[cfg(any(unix, windows))]
fn service_pending_signals() -> Result<(), RuntimeError> {
    if !crate::stdlib::signal_mod::signals_pending() {
        return Ok(());
    }
    if let Some(ptr) = crate::vm_singletons::current_interpreter_ptr() {
        // SAFETY: published by the active builtin call on this (main)
        // thread; the interpreter outlives this call.
        let interp = unsafe { &mut *ptr };
        interp.run_pending_signals_public()?;
    }
    Ok(())
}

/// Slice length for the main thread's signal-interruptible wait,
/// matching `_thread`'s interruptible lock acquire. WeavePy can't rely
/// on the kernel delivering a process-directed signal (`signal.alarm`)
/// to the OS thread the VM happens to be blocked on, so — rather than
/// CPython's pure `EINTR` loop — the main thread waits in short slices
/// and re-checks tripped signals between them. Short enough that a
/// handler runs promptly; long enough that idle wakeup cost is small.
#[cfg(any(unix, windows))]
const SIGNAL_POLL_SLICE: Duration = Duration::from_millis(20);

/// Whether a multiplexer failure is the interrupted-syscall case the
/// retry loop must absorb (PEP 475). POSIX reports `EINTR`; Winsock's
/// equivalent is `WSAEINTR` (only reachable via the obsolete
/// `WSACancelBlockingCall`, but CPython's `select` still loops on it).
#[cfg(unix)]
fn is_eintr(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(libc::EINTR)
}

#[cfg(windows)]
fn is_eintr(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(windows_sys::Win32::Networking::WinSock::WSAEINTR)
}

/// Drive a blocking multiplexing syscall to readiness with the GIL
/// released. `poll_once(slice)` performs exactly one syscall waiting up
/// to `slice` (`None` = block forever) and returns the number of ready
/// events (0 = the slice elapsed with nothing ready); it must touch no
/// Python objects (the GIL is dropped around it). Returns the ready
/// count of the terminating syscall (0 on overall timeout).
///
/// On the main thread we slice the wait at [`SIGNAL_POLL_SLICE`] and run
/// any tripped signal handlers between slices (and after `EINTR`); a
/// handler that raises abandons the wait with that exception. Off the
/// main thread (no Python signal handlers run there) we block for the
/// whole remaining time in one call. A zero `timeout` still performs one
/// non-blocking syscall.
#[cfg(any(unix, windows))]
fn blocking_retry(
    timeout: Option<Duration>,
    mut poll_once: impl FnMut(Option<Duration>) -> std::io::Result<usize>,
) -> Result<usize, RuntimeError> {
    let on_main = crate::gil::is_main_thread();
    // A zero timeout's one non-blocking pass (an event loop's every turn
    // with callbacks ready), while no thread waits for the GIL: the call
    // can't block, and releasing the GIL would hand it to nobody. Its
    // outcome is the loop's below for a zero timeout: an error raised
    // (never a second pass, which would find a kqueue's changes already
    // applied), and `EINTR` no events once the signals have run.
    if timeout.is_some_and(|t| t.is_zero()) && crate::gil::handoff_idle() {
        return match poll_once(Some(Duration::ZERO)) {
            Ok(n) => {
                if n == 0 && on_main {
                    service_pending_signals()?;
                }
                Ok(n)
            }
            Err(e) if is_eintr(&e) => {
                if on_main {
                    service_pending_signals()?;
                }
                Ok(0)
            }
            Err(e) => Err(poll_error(&e)),
        };
    }
    // `None` = wait forever (also the graceful degradation for an absurd
    // timeout that overflows `Instant`).
    let deadline = timeout.and_then(|t| Instant::now().checked_add(t));
    loop {
        let remaining = deadline.map(|dl| dl.saturating_duration_since(Instant::now()));
        let slice = match (on_main, remaining) {
            // Deadline reached (or a zero timeout): one non-blocking pass.
            (_, Some(r)) if r.is_zero() => Some(Duration::ZERO),
            (true, Some(r)) => Some(r.min(SIGNAL_POLL_SLICE)),
            (true, None) => Some(SIGNAL_POLL_SLICE),
            (false, r) => r,
        };
        let res = crate::gil::allow_threads_then(|| poll_once(slice));
        match res {
            Ok(n) if n > 0 => return Ok(n),
            Ok(_) => {
                if on_main {
                    service_pending_signals()?;
                }
                if remaining.is_some_and(|r| r.is_zero())
                    || deadline.is_some_and(|dl| Instant::now() >= dl)
                {
                    return Ok(0);
                }
            }
            Err(e) if is_eintr(&e) => {
                if on_main {
                    service_pending_signals()?;
                }
                if deadline.is_some_and(|dl| Instant::now() >= dl) {
                    return Ok(0);
                }
            }
            Err(e) => return Err(poll_error(&e)),
        }
    }
}

/// The Python error of a failed selector call.
#[cfg(any(unix, windows))]
fn poll_error(e: &std::io::Error) -> RuntimeError {
    // On Windows the raw code is a `WSAGetLastError()` value: route it
    // through the WS1 error bridge so `.winerror`/`.errno`/`.strerror`
    // carry the CPython shape (the Winsock 10000-range passes through
    // `winerror_to_errno` untranslated).
    #[cfg(windows)]
    {
        crate::stdlib::nt_support::win32_error_to_py(e.raw_os_error().unwrap_or(0), None)
    }
    #[cfg(not(windows))]
    {
        crate::error::io_error_to_py(e)
    }
}

/// Convert a remaining `Duration` (or `None` = forever) to a `poll(2)`
/// millisecond timeout, rounding up so we wait *at least* the requested
/// span (sub-millisecond rounds to 1ms, never 0).
#[cfg(unix)]
fn timeout_to_poll_ms(remaining: Option<Duration>) -> libc::c_int {
    match remaining {
        None => -1,
        Some(d) => {
            if d.is_zero() {
                0
            } else {
                let ms = d.as_millis().max(1);
                ms.min(libc::c_int::MAX as u128) as libc::c_int
            }
        }
    }
}

// ---------------------------------------------------------------------------
// File-descriptor extraction
// ---------------------------------------------------------------------------

/// Resolve a file descriptor from an int (or bool), or — for any other
/// object — its `fileno()` method (CPython's `PyObject_AsFileDescriptor`,
/// which returns a C `int` on Windows too — a `SOCKET` is a kernel handle
/// and kernel handle values fit in 32 bits).
#[cfg(any(unix, windows))]
fn fd_of(obj: &Object) -> Result<i32, RuntimeError> {
    const NO_FILENO: &str = "argument must be an int, or have a fileno() method.";
    let fd = match obj {
        Object::Int(n) => *n,
        Object::Bool(b) => i64::from(*b),
        _ => {
            let ptr = crate::vm_singletons::current_interpreter_ptr()
                .ok_or_else(|| type_error(NO_FILENO))?;
            // SAFETY: published by the active builtin call on this thread.
            let interp = unsafe { &mut *ptr };
            let fileno = interp
                .load_attr_public(obj, "fileno")
                .map_err(|_| type_error(NO_FILENO))?;
            match interp.call_object(fileno, &[], &[])? {
                Object::Int(n) => n,
                Object::Bool(b) => i64::from(b),
                _ => return Err(type_error("fileno() returned a non-integer")),
            }
        }
    };
    if fd < 0 {
        return Err(crate::error::value_error(format!(
            "file descriptor cannot be a negative integer ({fd})"
        )));
    }
    Ok(fd as i32)
}

/// Collect `(fd, original_object)` pairs from a `select` argument. Lists
/// are walked by *index*, re-reading length and releasing the borrow
/// around each `fileno()` call, so a `fileno()` that mutates the list
/// is observed exactly like CPython (`test_select.test_select_mutated`).
#[cfg(any(unix, windows))]
fn collect_fd_objects(arg: Option<&Object>) -> Result<Vec<(i32, Object)>, RuntimeError> {
    match arg {
        None | Some(Object::None) => Ok(Vec::new()),
        Some(Object::List(l)) => {
            let mut out = Vec::new();
            let mut i = 0usize;
            loop {
                let item = {
                    let b = l.borrow();
                    if i >= b.len() {
                        break;
                    }
                    b[i].clone()
                };
                out.push((fd_of(&item)?, item));
                i += 1;
            }
            Ok(out)
        }
        Some(other) => {
            let ptr = crate::vm_singletons::current_interpreter_ptr()
                .ok_or_else(|| type_error("arguments 1-3 must be sequences"))?;
            let interp = unsafe { &mut *ptr };
            let globals = interp.builtins_dict();
            let items = interp
                .collect_iterable(other, &globals)
                .map_err(|_| type_error("arguments 1-3 must be sequences"))?;
            items.into_iter().map(|o| Ok((fd_of(&o)?, o))).collect()
        }
    }
}

/// `select.select` timeout is in *seconds* (float/int) or `None`.
/// CPython rejects negative timeouts with `ValueError`.
#[cfg(any(unix, windows))]
fn parse_secs(arg: Option<&Object>) -> Result<Option<Duration>, RuntimeError> {
    match arg {
        None | Some(Object::None) => Ok(None),
        Some(Object::Int(n)) => {
            if *n < 0 {
                return Err(crate::error::value_error("timeout must be non-negative"));
            }
            Ok(Some(Duration::from_secs_f64(*n as f64)))
        }
        Some(Object::Bool(b)) => Ok(Some(Duration::from_secs_f64(f64::from(*b)))),
        Some(Object::Float(f)) => {
            if *f < 0.0 {
                return Err(crate::error::value_error("timeout must be non-negative"));
            }
            Ok(Some(Duration::from_secs_f64(*f)))
        }
        Some(_) => Err(type_error("timeout must be a float or None")),
    }
}

#[cfg(unix)]
fn ebadf_error() -> RuntimeError {
    crate::error::io_error_to_py(&std::io::Error::from_raw_os_error(libc::EBADF))
}

// ---------------------------------------------------------------------------
// select.select
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn select_select(args: &[Object]) -> Result<Object, RuntimeError> {
    let rlist = collect_fd_objects(args.first())?;
    let wlist = collect_fd_objects(args.get(1))?;
    let xlist = collect_fd_objects(args.get(2))?;
    let timeout = parse_secs(args.get(3))?;

    // One pollfd per distinct fd, OR-ing the requested interests.
    let mut order: Vec<i32> = Vec::new();
    let mut pollfds: Vec<libc::pollfd> = Vec::new();
    let mut want = |fd: i32, ev: libc::c_short| {
        if let Some(pos) = order.iter().position(|f| *f == fd) {
            pollfds[pos].events |= ev;
        } else {
            order.push(fd);
            pollfds.push(libc::pollfd {
                fd,
                events: ev,
                revents: 0,
            });
        }
    };
    for (fd, _) in &rlist {
        want(*fd, libc::POLLIN);
    }
    for (fd, _) in &wlist {
        want(*fd, libc::POLLOUT);
    }
    for (fd, _) in &xlist {
        want(*fd, libc::POLLPRI);
    }

    blocking_retry(timeout, |slice| {
        for p in pollfds.iter_mut() {
            p.revents = 0;
        }
        let ms = timeout_to_poll_ms(slice);
        let n = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, ms) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    })?;

    // `select(2)` fails the whole call on a bad descriptor; `poll(2)`
    // reports it per-fd as POLLNVAL, so surface it as EBADF
    // (`test_select.test_errno`).
    if pollfds.iter().any(|p| p.revents & libc::POLLNVAL != 0) {
        return Err(ebadf_error());
    }

    let revents_of =
        |fd: i32| -> libc::c_short { pollfds.iter().find(|p| p.fd == fd).map_or(0, |p| p.revents) };
    // A hung-up/errored fd reads and writes as ready (CPython's
    // `select(2)` reports it in both sets); preserve input order and the
    // original objects.
    let ready = |list: &[(i32, Object)], mask: libc::c_short| -> Vec<Object> {
        list.iter()
            .filter(|(fd, _)| revents_of(*fd) & mask != 0)
            .map(|(_, o)| o.clone())
            .collect()
    };
    let rmask = libc::POLLIN | libc::POLLHUP | libc::POLLERR;
    let wmask = libc::POLLOUT | libc::POLLHUP | libc::POLLERR;
    let xmask = libc::POLLPRI;
    Ok(Object::new_tuple_array([
        Object::new_list(ready(&rlist, rmask)),
        Object::new_list(ready(&wlist, wmask)),
        Object::new_list(ready(&xlist, xmask)),
    ]))
}

/// Winsock `select()` arm (RFC 0063 WS4), mirroring CPython's
/// `selectmodule.c` on Windows: only SOCKETs are accepted — there is no
/// up-front validity check possible (no `fcntl`), so a non-socket value
/// surfaces as the kernel's `WSAENOTSOCK` from `select()` itself.
#[cfg(windows)]
fn select_select(args: &[Object]) -> Result<Object, RuntimeError> {
    use windows_sys::Win32::Networking::WinSock as ws;

    // CPython redefines FD_SETSIZE to 512 *before* including <winsock2.h>
    // (selectmodule.c: `#define FD_SETSIZE 512`), growing fd_set's embedded
    // array — on Winsock, fd_set is a count + array of SOCKETs, and the
    // first argument of select() is ignored, so a bigger array Just Works.
    // windows-sys bakes the default 64-slot layout into its FD_SET struct,
    // so we replicate the trick: a layout-identical repr(C) struct with a
    // 512-slot array, passed to select() as *mut FD_SET.
    const PY_FD_SETSIZE: usize = 512;
    #[repr(C)]
    struct FdSet {
        fd_count: u32,
        fd_array: [ws::SOCKET; PY_FD_SETSIZE],
    }
    impl FdSet {
        fn new() -> Self {
            FdSet {
                fd_count: 0,
                fd_array: [0; PY_FD_SETSIZE],
            }
        }
        /// Winsock's FD_SET macro semantics: skip a SOCKET already in the
        /// set. Capacity was validated against the *list* lengths up
        /// front (like CPython's seq2set), so this never overflows.
        fn add(&mut self, s: ws::SOCKET) {
            let n = self.fd_count as usize;
            if !self.fd_array[..n].contains(&s) {
                self.fd_array[n] = s;
                self.fd_count += 1;
            }
        }
        fn contains(&self, s: ws::SOCKET) -> bool {
            self.fd_array[..self.fd_count as usize].contains(&s)
        }
        /// CPython passes NULL for an empty set (`imax ? &ifdset : NULL`).
        fn as_arg(&mut self) -> *mut ws::FD_SET {
            if self.fd_count == 0 {
                std::ptr::null_mut()
            } else {
                std::ptr::from_mut(self).cast()
            }
        }
    }

    let rlist = collect_fd_objects(args.first())?;
    let wlist = collect_fd_objects(args.get(1))?;
    let xlist = collect_fd_objects(args.get(2))?;
    let timeout = parse_secs(args.get(3))?;

    // CPython's seq2set bounds each *list* (pre-dedup) at FD_SETSIZE.
    for list in [&rlist, &wlist, &xlist] {
        if list.len() > PY_FD_SETSIZE {
            return Err(crate::error::value_error(
                "too many file descriptors in select()",
            ));
        }
    }

    if rlist.is_empty() && wlist.is_empty() && xlist.is_empty() {
        // Winsock select() rejects three empty sets with WSAEINVAL, so
        // CPython substitutes a plain Sleep(timeout) — and with a NULL
        // timeout returns immediately with n = 0 (select_select_impl's
        // `#ifdef MS_WINDOWS` arm). The sleep goes through blocking_retry
        // so the main thread stays signal-responsive.
        if let Some(t) = timeout {
            blocking_retry(Some(t), |slice| {
                if let Some(s) = slice {
                    std::thread::sleep(s);
                }
                Ok(0)
            })?;
        }
        return Ok(Object::new_tuple_array([
            Object::new_list(Vec::new()),
            Object::new_list(Vec::new()),
            Object::new_list(Vec::new()),
        ]));
    }

    // Sign-extending a bogus negative "fd" is fine: it can't name a real
    // SOCKET, so select() reports it as WSAENOTSOCK, exactly like CPython.
    let socks = |list: &[(i32, Object)]| -> Vec<ws::SOCKET> {
        list.iter().map(|(fd, _)| *fd as ws::SOCKET).collect()
    };
    let (rfds, wfds, xfds) = (socks(&rlist), socks(&wlist), socks(&xlist));

    let mut rset = FdSet::new();
    let mut wset = FdSet::new();
    let mut xset = FdSet::new();

    blocking_retry(timeout, |slice| {
        // select() consumes the sets in place; rebuild them per attempt.
        rset = FdSet::new();
        wset = FdSet::new();
        xset = FdSet::new();
        for &s in &rfds {
            rset.add(s);
        }
        for &s in &wfds {
            wset.add(s);
        }
        for &s in &xfds {
            xset.add(s);
        }
        let tv = slice.map(dur_to_timeval);
        let tvp = tv.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
        // SAFETY: the sets are layout-identical to fd_set (see FdSet), the
        // pointers outlive the call, and nfds is ignored on Windows.
        let n = unsafe { ws::select(0, rset.as_arg(), wset.as_arg(), xset.as_arg(), tvp) };
        if n == ws::SOCKET_ERROR {
            Err(std::io::Error::from_raw_os_error(unsafe {
                ws::WSAGetLastError()
            }))
        } else {
            Ok(n as usize)
        }
    })?;

    // Map ready SOCKETs back to the *original* objects, preserving input
    // order (CPython's set2list). On an overall timeout select() left the
    // sets empty, so all three sublists come back empty.
    let ready = |list: &[(i32, Object)], set: &FdSet| -> Vec<Object> {
        list.iter()
            .filter(|(fd, _)| set.contains(*fd as ws::SOCKET))
            .map(|(_, o)| o.clone())
            .collect()
    };
    Ok(Object::new_tuple_array([
        Object::new_list(ready(&rlist, &rset)),
        Object::new_list(ready(&wlist, &wset)),
        Object::new_list(ready(&xlist, &xset)),
    ]))
}

/// Convert a wait slice to a Winsock `TIMEVAL`, rounding up so we wait
/// *at least* the requested span (mirrors `timeout_to_poll_ms`).
#[cfg(windows)]
fn dur_to_timeval(d: Duration) -> windows_sys::Win32::Networking::WinSock::TIMEVAL {
    let mut us = d.as_micros();
    if u128::from(d.subsec_nanos()) % 1_000 != 0 {
        us += 1;
    }
    let us = us.min(i32::MAX as u128 * 1_000_000);
    windows_sys::Win32::Networking::WinSock::TIMEVAL {
        tv_sec: (us / 1_000_000) as i32,
        tv_usec: (us % 1_000_000) as i32,
    }
}

#[cfg(not(any(unix, windows)))]
fn select_select(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(os_error("select.select is unavailable on this platform"))
}

// ---------------------------------------------------------------------------
// select.poll()
// ---------------------------------------------------------------------------

#[cfg(unix)]
struct PollReg {
    /// fd → poll event mask, in registration order.
    fds: Vec<(i32, libc::c_short)>,
    /// CPython forbids a concurrent `poll()` on the same object
    /// (`test_poll.test_threaded_poll`); set across the blocking call.
    polling: bool,
}

/// Process-global poll registrations (shared across threads — a poll
/// object created on one thread is polled from another in
/// `test_poll.test_threaded_poll`), keyed by an opaque handle stored on
/// the instance.
#[cfg(unix)]
/// The poll objects' registrations by handle. (Hashed with the fast
/// hasher: an event loop's every turn looks its handle up twice, and
/// SipHash cost more than the rest of the lookup.)
fn poll_registry() -> &'static std::sync::Mutex<crate::fasthash::FxHashMap<i64, PollReg>> {
    static R: std::sync::OnceLock<std::sync::Mutex<crate::fasthash::FxHashMap<i64, PollReg>>> =
        std::sync::OnceLock::new();
    R.get_or_init(|| std::sync::Mutex::new(crate::fasthash::FxHashMap::default()))
}

#[cfg(unix)]
static NEXT_POLL_HANDLE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1);

#[cfg(unix)]
thread_local! {
    static POLL_CLASS: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<crate::types::TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
}

#[cfg(unix)]
fn poll_type() -> Rc<crate::types::TypeObject> {
    POLL_CLASS.with(|slot| {
        if let Some(c) = slot.borrow().as_ref() {
            return c.clone();
        }
        let bt = crate::builtin_types::builtin_types();
        let mut dict = DictData::default();
        for (name, m) in [
            ("register", method("register", poll_register)),
            ("modify", method("modify", poll_modify)),
            ("unregister", method("unregister", poll_unregister)),
            ("poll", method("poll", poll_poll)),
            ("__del__", method("__del__", poll_del)),
        ] {
            dict.insert(DictKey(Object::from_static(name)), m);
        }
        // Not directly instantiable: only `select.poll()` (the factory)
        // builds one (`test_select.test_disallow_instantiation`).
        dict.insert(
            DictKey(Object::from_static("__new__")),
            b("__new__", poll_new_disallowed),
        );
        // CPython's tp_name is "select.poll": __module__ 'select',
        // __name__ 'poll'. `test.support.check_disallow_instantiation`
        // recomposes the qualname from those two.
        dict.insert(
            DictKey(Object::from_static("__module__")),
            Object::from_static("select"),
        );
        let cls = crate::types::TypeObject::new_user("poll", vec![bt.object_.clone()], dict)
            .expect("poll class must linearise");
        *slot.borrow_mut() = Some(cls.clone());
        cls
    })
}

#[cfg(unix)]
fn poll_new_disallowed(_args: &[Object]) -> Result<Object, RuntimeError> {
    Err(type_error("cannot create 'select.poll' instances"))
}

#[cfg(unix)]
fn poll_factory(_args: &[Object]) -> Result<Object, RuntimeError> {
    let inst = Rc::new(crate::types::PyInstance::new(poll_type()));
    let handle = NEXT_POLL_HANDLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    poll_registry().lock().unwrap().insert(
        handle,
        PollReg {
            fds: Vec::new(),
            polling: false,
        },
    );
    // (The handle sits in a hidden slot laid out alone, as an asyncio
    // future's does: the instance dict stays empty and split, so a
    // `p.poll` load hits its site's cache, and `handle_of` reads the slot
    // without comparing names.)
    *inst.slots.borrow_mut() =
        crate::types::SlotStorage::from_layout_array(poll_layout().clone(), [Object::Int(handle)]);
    Ok(Object::Instance(inst))
}

/// The hidden slot holding a poll object's registry handle.
#[cfg(unix)]
const POLL_HANDLE_KEY: &str = "__wp_poll__";

/// The slot layout of a poll object: its handle alone.
#[cfg(unix)]
fn poll_layout() -> &'static crate::shared_value::SharedSlice<DictKey> {
    static LAYOUT: std::sync::OnceLock<crate::shared_value::SharedSlice<DictKey>> =
        std::sync::OnceLock::new();
    LAYOUT.get_or_init(|| vec![DictKey(crate::stdlib::sys::intern_name(POLL_HANDLE_KEY))].into())
}

/// The registry handle in a poll object's hidden slot (`None` for any
/// other instance of a class named `poll`).
#[cfg(unix)]
fn handle_in(i: &crate::types::PyInstance) -> Option<i64> {
    let read = |slots: &crate::types::SlotStorage| match slots
        .values_for_layout(poll_layout())
        .and_then(|values| values.first())
    {
        Some(Object::Int(h)) => Some(*h),
        _ => None,
    };
    // SAFETY: a read of one slot that runs no code.
    match unsafe { i.slots.peek() } {
        Some(slots) => read(slots),
        None => i.slots.try_borrow().ok().and_then(|slots| read(&slots)),
    }
}

#[cfg(unix)]
fn poll_handle(args: &[Object]) -> Result<i64, RuntimeError> {
    match args.first() {
        Some(Object::Instance(i)) if i.cls_raw().name == "poll" => {
            handle_in(i).ok_or_else(|| os_error("poll object is closed"))
        }
        _ => Err(type_error("descriptor requires a 'select.poll' object")),
    }
}

/// Whether the dying `inst` is a poll object, its registration then
/// dropped: the VM's release skips its `__del__`, which does only that,
/// where queuing it cost every `select.poll()` a finalizer's run (and an
/// event loop's every creation).
#[cfg(unix)]
pub(crate) fn poll_released(inst: &crate::types::PyInstance) -> bool {
    // (Borrowed, not read raw: a release may run free-threaded.)
    if !inst.class.try_borrow().is_ok_and(|cls| cls.name == "poll") {
        return false;
    }
    match handle_in(inst) {
        Some(h) => {
            poll_registry().lock().unwrap().remove(&h);
            true
        }
        None => false,
    }
}

#[cfg(unix)]
fn poll_default_mask() -> libc::c_short {
    libc::POLLIN | libc::POLLPRI | libc::POLLOUT
}

/// Parse a poll event mask: negative → `ValueError`, larger than a
/// C `unsigned short` → `OverflowError` (`test_poll.test_poll3`).
#[cfg(unix)]
fn parse_eventmask(arg: Option<&Object>) -> Result<libc::c_short, RuntimeError> {
    match arg {
        None | Some(Object::None) => Ok(poll_default_mask()),
        Some(Object::Int(n)) => {
            if *n < 0 {
                Err(crate::error::value_error("negative event mask"))
            } else if *n > i64::from(u16::MAX) {
                Err(crate::error::overflow_error(
                    "event mask value out of range",
                ))
            } else {
                Ok(*n as u16 as libc::c_short)
            }
        }
        Some(Object::Bool(b)) => Ok(libc::c_short::from(*b)),
        Some(Object::Long(_)) => Err(crate::error::overflow_error(
            "event mask value out of range",
        )),
        Some(_) => Err(type_error("integer argument expected, got non-integer")),
    }
}

#[cfg(unix)]
fn poll_register(args: &[Object]) -> Result<Object, RuntimeError> {
    let handle = poll_handle(args)?;
    let fd = fd_of(
        args.get(1)
            .ok_or_else(|| type_error("register() requires a file descriptor"))?,
    )?;
    let mask = parse_eventmask(args.get(2))?;
    let mut reg = poll_registry().lock().unwrap();
    let st = reg
        .get_mut(&handle)
        .ok_or_else(|| os_error("poll object is closed"))?;
    st.fds.retain(|(f, _)| *f != fd);
    st.fds.push((fd, mask));
    Ok(Object::None)
}

#[cfg(unix)]
fn poll_modify(args: &[Object]) -> Result<Object, RuntimeError> {
    let handle = poll_handle(args)?;
    let fd = fd_of(
        args.get(1)
            .ok_or_else(|| type_error("modify() requires a file descriptor"))?,
    )?;
    let mask = parse_eventmask(args.get(2))?;
    let mut reg = poll_registry().lock().unwrap();
    let st = reg
        .get_mut(&handle)
        .ok_or_else(|| os_error("poll object is closed"))?;
    match st.fds.iter_mut().find(|(f, _)| *f == fd) {
        Some(entry) => {
            entry.1 = mask;
            Ok(Object::None)
        }
        // CPython surfaces the underlying `poll`'s ENOENT.
        None => Err(crate::error::io_error_to_py(
            &std::io::Error::from_raw_os_error(libc::ENOENT),
        )),
    }
}

#[cfg(unix)]
fn poll_unregister(args: &[Object]) -> Result<Object, RuntimeError> {
    let handle = poll_handle(args)?;
    let fd = fd_of(
        args.get(1)
            .ok_or_else(|| type_error("unregister() requires a file descriptor"))?,
    )?;
    let mut reg = poll_registry().lock().unwrap();
    let st = reg
        .get_mut(&handle)
        .ok_or_else(|| os_error("poll object is closed"))?;
    let before = st.fds.len();
    st.fds.retain(|(f, _)| *f != fd);
    if st.fds.len() == before {
        return Err(crate::error::key_error(fd.to_string()));
    }
    Ok(Object::None)
}

/// `poll.poll(timeout=None)` — timeout is *milliseconds* (CPython). A
/// negative or `None` timeout blocks forever; a value larger than a
/// C `int` raises `OverflowError` (`test_poll.test_poll3`).
#[cfg(unix)]
fn poll_timeout(arg: Option<&Object>) -> Result<Option<Duration>, RuntimeError> {
    match arg {
        None | Some(Object::None) => Ok(None),
        Some(Object::Int(ms)) => {
            if *ms < 0 {
                Ok(None)
            } else if *ms > i64::from(libc::c_int::MAX) {
                Err(crate::error::overflow_error("timeout is too large"))
            } else {
                Ok(Some(Duration::from_millis(*ms as u64)))
            }
        }
        Some(Object::Bool(b)) => Ok(Some(Duration::from_millis(u64::from(*b)))),
        Some(Object::Float(ms)) => {
            if *ms < 0.0 {
                Ok(None)
            } else if *ms > f64::from(libc::c_int::MAX) {
                Err(crate::error::overflow_error("timeout is too large"))
            } else {
                Ok(Some(Duration::from_millis(*ms as u64)))
            }
        }
        Some(Object::Long(_)) => Err(crate::error::overflow_error("timeout is too large")),
        Some(_) => Err(type_error("timeout must be an integer or None")),
    }
}

#[cfg(unix)]
fn poll_poll(args: &[Object]) -> Result<Object, RuntimeError> {
    let handle = poll_handle(args)?;
    let timeout = poll_timeout(args.get(1))?;
    let out: Vec<Object> = poll_ready(handle, timeout)?
        .into_iter()
        .map(|(fd, revents)| {
            Object::new_tuple_array([Object::Int(i64::from(fd)), Object::Int(i64::from(revents))])
        })
        .collect();
    Ok(Object::new_list(out))
}

/// What an event loop's poll of `poller` reports, as `(fd, read, write)`,
/// each flag whether the selector counts the event as one: a poll object
/// (`select.poll()`) waited on for `timeout` (`None` forever), whole
/// milliseconds rounded up. `None` for anything else.
#[cfg(unix)]
#[allow(clippy::type_complexity)]
pub(crate) fn poll_events(
    poller: &Object,
    timeout: Option<f64>,
    masks: (i64, i64),
) -> Option<Result<Vec<(i64, bool, bool)>, RuntimeError>> {
    let Object::Instance(i) = poller else {
        return None;
    };
    if i.cls_raw().name != "poll" {
        return None;
    }
    let handle = handle_in(i)?;
    let timeout = timeout.map(|t| {
        if t <= 0.0 {
            Duration::ZERO
        } else {
            // (The caller bounds it.)
            Duration::from_millis((t * 1e3).ceil() as u64)
        }
    });
    Some(poll_ready(handle, timeout).map(|found| {
        found
            .into_iter()
            .map(|(fd, revents)| {
                let ev = i64::from(revents);
                (i64::from(fd), ev & !masks.1 != 0, ev & !masks.0 != 0)
            })
            .collect()
    }))
}

/// `poll(2)` over the registrations of the poll object with `handle`: the
/// descriptors with events, and those.
#[cfg(unix)]
fn poll_ready(
    handle: i64,
    timeout: Option<Duration>,
) -> Result<Vec<(i32, libc::c_short)>, RuntimeError> {
    // Snapshot the registrations and claim the poll under the lock; an
    // in-flight poll keeps its own snapshot, so a concurrent
    // register/unregister from another thread doesn't disturb it.
    let mut pollfds: Vec<libc::pollfd> = {
        let mut reg = poll_registry().lock().unwrap();
        let st = reg
            .get_mut(&handle)
            .ok_or_else(|| os_error("poll object is closed"))?;
        if st.polling {
            return Err(crate::error::runtime_error("concurrent poll() invocation"));
        }
        st.polling = true;
        st.fds
            .iter()
            .map(|(fd, mask)| libc::pollfd {
                fd: *fd,
                events: *mask,
                revents: 0,
            })
            .collect()
    };

    let result = blocking_retry(timeout, |slice| {
        for p in pollfds.iter_mut() {
            p.revents = 0;
        }
        let ms = timeout_to_poll_ms(slice);
        let n = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, ms) };
        if n < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    });

    if let Some(st) = poll_registry().lock().unwrap().get_mut(&handle) {
        st.polling = false;
    }
    result?;

    Ok(pollfds
        .iter()
        .filter(|p| p.revents != 0)
        .map(|p| (p.fd, p.revents))
        .collect())
}

#[cfg(unix)]
fn poll_del(args: &[Object]) -> Result<Object, RuntimeError> {
    if let Ok(handle) = poll_handle(args) {
        poll_registry().lock().unwrap().remove(&handle);
    }
    Ok(Object::None)
}

// ---------------------------------------------------------------------------
// kqueue / kevent (macOS / BSD)
// ---------------------------------------------------------------------------

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
mod kqueue_impl {
    use super::{blocking_retry, fd_of, method};
    use crate::error::{os_error, type_error, RuntimeError};
    use crate::object::{DictData, DictKey, Object};
    use crate::sync::Rc;
    use crate::types::{PyInstance, TypeObject};
    use std::time::Duration;

    fn dur_to_timespec(d: Duration) -> libc::timespec {
        libc::timespec {
            tv_sec: d.as_secs().min(i64::MAX as u64) as libc::time_t,
            tv_nsec: libc::c_long::from(d.subsec_nanos()),
        }
    }

    thread_local! {
        static KQUEUE_CLASS: crate::gil::ReleaseUnderGil<crate::sync::RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(crate::sync::RefCell::new(None)) };
        static KEVENT_CLASS: crate::gil::ReleaseUnderGil<crate::sync::RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(crate::sync::RefCell::new(None)) };
    }

    pub(super) fn install(d: &mut DictData) {
        d.insert(
            DictKey(Object::from_static("kqueue")),
            Object::Type(kqueue_class()),
        );
        d.insert(
            DictKey(Object::from_static("kevent")),
            Object::Type(kevent_class()),
        );
        for (name, val) in kq_constants() {
            d.insert(DictKey(Object::from_str(name)), Object::Int(val));
        }
    }

    fn kq_constants() -> Vec<(&'static str, i64)> {
        vec![
            ("KQ_FILTER_READ", i64::from(libc::EVFILT_READ)),
            ("KQ_FILTER_WRITE", i64::from(libc::EVFILT_WRITE)),
            ("KQ_FILTER_AIO", i64::from(libc::EVFILT_AIO)),
            ("KQ_FILTER_VNODE", i64::from(libc::EVFILT_VNODE)),
            ("KQ_FILTER_PROC", i64::from(libc::EVFILT_PROC)),
            ("KQ_FILTER_SIGNAL", i64::from(libc::EVFILT_SIGNAL)),
            ("KQ_FILTER_TIMER", i64::from(libc::EVFILT_TIMER)),
            ("KQ_EV_ADD", i64::from(libc::EV_ADD)),
            ("KQ_EV_DELETE", i64::from(libc::EV_DELETE)),
            ("KQ_EV_ENABLE", i64::from(libc::EV_ENABLE)),
            ("KQ_EV_DISABLE", i64::from(libc::EV_DISABLE)),
            ("KQ_EV_ONESHOT", i64::from(libc::EV_ONESHOT)),
            ("KQ_EV_CLEAR", i64::from(libc::EV_CLEAR)),
            ("KQ_EV_EOF", i64::from(libc::EV_EOF)),
            ("KQ_EV_ERROR", i64::from(libc::EV_ERROR)),
            ("KQ_NOTE_DELETE", i64::from(libc::NOTE_DELETE)),
            ("KQ_NOTE_WRITE", i64::from(libc::NOTE_WRITE)),
            ("KQ_NOTE_EXTEND", i64::from(libc::NOTE_EXTEND)),
            ("KQ_NOTE_ATTRIB", i64::from(libc::NOTE_ATTRIB)),
            ("KQ_NOTE_LINK", i64::from(libc::NOTE_LINK)),
            ("KQ_NOTE_RENAME", i64::from(libc::NOTE_RENAME)),
            ("KQ_NOTE_REVOKE", i64::from(libc::NOTE_REVOKE)),
        ]
    }

    // ---- kevent value object ----

    fn kevent_class() -> Rc<TypeObject> {
        KEVENT_CLASS.with(|slot| {
            if let Some(c) = slot.borrow().as_ref() {
                return c.clone();
            }
            let bt = crate::builtin_types::builtin_types();
            let mut dict = DictData::default();
            for (name, m) in [
                ("__init__", method("__init__", kevent_init)),
                ("__repr__", method("__repr__", kevent_repr)),
                ("__eq__", method("__eq__", kevent_eq)),
                ("__ne__", method("__ne__", kevent_ne)),
                ("__lt__", method("__lt__", kevent_lt)),
                ("__le__", method("__le__", kevent_le)),
                ("__gt__", method("__gt__", kevent_gt)),
                ("__ge__", method("__ge__", kevent_ge)),
            ] {
                dict.insert(DictKey(Object::from_static(name)), m);
            }
            let cls = TypeObject::new_user("kevent", vec![bt.object_.clone()], dict)
                .expect("kevent class must linearise");
            *slot.borrow_mut() = Some(cls.clone());
            cls
        })
    }

    fn set_field(inst: &Rc<PyInstance>, name: &'static str, v: i64) {
        inst.dict_cell()
            .borrow_mut()
            .insert(DictKey(Object::from_static(name)), Object::Int(v));
    }

    fn get_field(inst: &PyInstance, name: &str) -> i64 {
        match inst.dict_cell().borrow().get(&crate::object::StrKey(name)) {
            Some(Object::Int(n)) => *n,
            Some(Object::Bool(b)) => i64::from(*b),
            _ => 0,
        }
    }

    fn kevent_init(args: &[Object]) -> Result<Object, RuntimeError> {
        let inst = match args.first() {
            Some(Object::Instance(i)) => i.clone(),
            _ => return Err(type_error("kevent.__init__ requires self")),
        };
        // (An int is any filter's: a process id, a timer's number.)
        let ident = match args.get(1) {
            None => return Err(type_error("kevent: ident required")),
            Some(Object::Int(n)) => *n,
            Some(obj) => i64::from(fd_of(obj)?),
        };
        let int_arg = |idx: usize, default: i64| -> Result<i64, RuntimeError> {
            match args.get(idx) {
                None | Some(Object::None) => Ok(default),
                Some(Object::Int(n)) => Ok(*n),
                Some(Object::Bool(b)) => Ok(i64::from(*b)),
                Some(_) => Err(type_error("kevent: integer field required")),
            }
        };
        set_field(&inst, "ident", ident);
        set_field(&inst, "filter", int_arg(2, i64::from(libc::EVFILT_READ))?);
        set_field(&inst, "flags", int_arg(3, i64::from(libc::EV_ADD))?);
        set_field(&inst, "fflags", int_arg(4, 0)?);
        set_field(&inst, "data", int_arg(5, 0)?);
        set_field(&inst, "udata", int_arg(6, 0)?);
        Ok(Object::None)
    }

    fn kevent_repr(args: &[Object]) -> Result<Object, RuntimeError> {
        let inst = match args.first() {
            Some(Object::Instance(i)) => i,
            _ => return Err(type_error("kevent.__repr__ requires self")),
        };
        Ok(Object::from_str(format!(
            "select.kevent(ident={}, filter={}, flags={}, fflags={}, data={}, udata={})",
            get_field(inst, "ident"),
            get_field(inst, "filter"),
            get_field(inst, "flags"),
            get_field(inst, "fflags"),
            get_field(inst, "data"),
            get_field(inst, "udata"),
        )))
    }

    /// The 6-tuple CPython compares kevents by.
    fn kevent_key(inst: &PyInstance) -> [i64; 6] {
        [
            get_field(inst, "ident"),
            get_field(inst, "filter"),
            get_field(inst, "flags"),
            get_field(inst, "fflags"),
            get_field(inst, "data"),
            get_field(inst, "udata"),
        ]
    }

    /// Run `op` on the two kevents' comparison keys, or return
    /// `NotImplemented` (so Python raises `TypeError` for an ordering
    /// against a non-kevent — `test_kqueue.test_create_event`).
    fn kevent_cmp(
        args: &[Object],
        op: impl Fn(&[i64; 6], &[i64; 6]) -> bool,
    ) -> Result<Object, RuntimeError> {
        match (args.first(), args.get(1)) {
            (Some(Object::Instance(a)), Some(Object::Instance(b)))
                if a.cls().name == "kevent" && b.cls().name == "kevent" =>
            {
                Ok(Object::Bool(op(&kevent_key(a), &kevent_key(b))))
            }
            _ => Ok(crate::vm_singletons::not_implemented()),
        }
    }

    fn kevent_eq(args: &[Object]) -> Result<Object, RuntimeError> {
        kevent_cmp(args, |a, b| a == b)
    }
    fn kevent_ne(args: &[Object]) -> Result<Object, RuntimeError> {
        kevent_cmp(args, |a, b| a != b)
    }
    fn kevent_lt(args: &[Object]) -> Result<Object, RuntimeError> {
        kevent_cmp(args, |a, b| a < b)
    }
    fn kevent_le(args: &[Object]) -> Result<Object, RuntimeError> {
        kevent_cmp(args, |a, b| a <= b)
    }
    fn kevent_gt(args: &[Object]) -> Result<Object, RuntimeError> {
        kevent_cmp(args, |a, b| a > b)
    }
    fn kevent_ge(args: &[Object]) -> Result<Object, RuntimeError> {
        kevent_cmp(args, |a, b| a >= b)
    }

    fn make_kevent(ev: &libc::kevent) -> Object {
        let inst = Rc::new(PyInstance::new(kevent_class()));
        set_field(&inst, "ident", ev.ident as i64);
        set_field(&inst, "filter", i64::from(ev.filter));
        set_field(&inst, "flags", i64::from(ev.flags));
        set_field(&inst, "fflags", i64::from(ev.fflags));
        set_field(&inst, "data", ev.data as i64);
        set_field(&inst, "udata", ev.udata as usize as i64);
        Object::Instance(inst)
    }

    fn kevent_to_native(obj: &Object) -> Result<libc::kevent, RuntimeError> {
        let inst = match obj {
            Object::Instance(i) if i.cls().name == "kevent" => i,
            _ => return Err(type_error("changelist must contain select.kevent objects")),
        };
        Ok(libc::kevent {
            ident: get_field(inst, "ident") as libc::uintptr_t,
            filter: get_field(inst, "filter") as i16,
            flags: get_field(inst, "flags") as u16,
            fflags: get_field(inst, "fflags") as u32,
            data: get_field(inst, "data") as libc::intptr_t,
            udata: get_field(inst, "udata") as usize as *mut libc::c_void,
        })
    }

    // ---- kqueue object ----
    //
    // State (the control fd and a closed flag) lives in the instance
    // dict — shared (Arc) across threads and read directly as the
    // `kq.closed` attribute (`test_kqueue.test_close`).

    fn kqueue_class() -> Rc<TypeObject> {
        KQUEUE_CLASS.with(|slot| {
            if let Some(c) = slot.borrow().as_ref() {
                return c.clone();
            }
            let bt = crate::builtin_types::builtin_types();
            let mut dict = DictData::default();
            for (name, m) in [
                ("__init__", method("__init__", kqueue_init)),
                ("__enter__", method("__enter__", kqueue_enter)),
                ("__exit__", method("__exit__", kqueue_exit)),
                ("control", method("control", kqueue_control)),
                ("fileno", method("fileno", kqueue_fileno)),
                ("close", method("close", kqueue_close)),
            ] {
                dict.insert(DictKey(Object::from_static(name)), m);
            }
            dict.insert(
                DictKey(Object::from_static("fromfd")),
                super::b("fromfd", kqueue_fromfd),
            );
            let cls = TypeObject::new_user("kqueue", vec![bt.object_.clone()], dict)
                .expect("kqueue class must linearise");
            *slot.borrow_mut() = Some(cls.clone());
            cls
        })
    }

    /// Live `select.kqueue` objects, tracked weakly so the after-fork
    /// child hook can close them (gh-110395: a kqueue descriptor is *not*
    /// inherited across `fork(2)` — the child's copy is stale and must be
    /// closed, matching CPython's `kqueue_queue_traverse`/at-fork sweep).
    /// `Rc` is `Arc` here (the RFC 0025 shared heap), so a process-global
    /// registry of `Weak<PyInstance>` is sound.
    static LIVE_KQUEUES: std::sync::Mutex<Vec<crate::sync::Weak<PyInstance>>> =
        std::sync::Mutex::new(Vec::new());

    fn store_kqueue(inst: &Rc<PyInstance>, fd: libc::c_int) {
        let mut d = inst.dict_cell().borrow_mut();
        d.insert(
            DictKey(Object::from_static("_fd")),
            Object::Int(i64::from(fd)),
        );
        d.insert(DictKey(Object::from_static("closed")), Object::Bool(false));
        drop(d);
        // Register for the after-fork-in-child close sweep. Prune any
        // already-dead weak handles while we hold the lock so the registry
        // can't grow without bound across many short-lived kqueues.
        if let Ok(mut reg) = LIVE_KQUEUES.lock() {
            reg.retain(|w| w.strong_count() > 0);
            reg.push(Rc::downgrade(inst));
        }
    }

    /// After-fork (child): close every live kqueue object. A kqueue fd is
    /// not inherited across `fork(2)`, so the child's inherited copy is
    /// invalid; CPython closes them in `PyOS_AfterFork_Child` so the child
    /// observes `kq.closed == True` and `kq.fileno()` raising. We mirror
    /// that here (`test_kqueue.test_fork`).
    pub(super) fn close_all_in_child() {
        let drained: Vec<crate::sync::Weak<PyInstance>> = match LIVE_KQUEUES.lock() {
            Ok(mut reg) => reg.drain(..).collect(),
            // A poisoned lock can't happen across `fork` (single thread in
            // the child), but recover defensively rather than panic.
            Err(poison) => poison.into_inner().drain(..).collect(),
        };
        for weak in drained {
            let Some(inst) = weak.upgrade() else { continue };
            let mut d = inst.dict_cell().borrow_mut();
            let already_closed = matches!(
                d.get(&DictKey(Object::from_static("closed"))),
                Some(Object::Bool(true))
            );
            if already_closed {
                continue;
            }
            if let Some(Object::Int(fd)) = d.get(&DictKey(Object::from_static("_fd"))) {
                let fd = *fd as libc::c_int;
                // SAFETY: `close(2)` on a (possibly already-invalid) fd is
                // safe; an EBADF here is benign.
                unsafe {
                    libc::close(fd);
                }
            }
            d.insert(DictKey(Object::from_static("closed")), Object::Bool(true));
        }
    }

    /// Return `(self, fd, closed)` for a kqueue method receiver.
    fn kqueue_state(args: &[Object]) -> Result<(Rc<PyInstance>, libc::c_int, bool), RuntimeError> {
        match args.first() {
            Some(Object::Instance(i)) if i.cls().name == "kqueue" => {
                let d = i.dict_cell().borrow();
                let fd = match d.get(&DictKey(Object::from_static("_fd"))) {
                    Some(Object::Int(f)) => *f as libc::c_int,
                    _ => return Err(os_error("kqueue object is uninitialised")),
                };
                let closed = matches!(
                    d.get(&DictKey(Object::from_static("closed"))),
                    Some(Object::Bool(true))
                );
                Ok((i.clone(), fd, closed))
            }
            _ => Err(type_error("descriptor requires a 'select.kqueue' object")),
        }
    }

    fn kqueue_init(args: &[Object]) -> Result<Object, RuntimeError> {
        let inst = match args.first() {
            Some(Object::Instance(i)) => i.clone(),
            _ => return Err(type_error("kqueue.__init__ requires self")),
        };
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(crate::error::io_error_to_py(
                &std::io::Error::last_os_error(),
            ));
        }
        crate::stdlib::os_process::close_on_exec(fd);
        store_kqueue(&inst, fd);
        Ok(Object::None)
    }

    /// `select.kqueue.fromfd(fd)` — wrap an existing control fd.
    fn kqueue_fromfd(args: &[Object]) -> Result<Object, RuntimeError> {
        let fd = fd_of(
            args.first()
                .ok_or_else(|| type_error("fromfd() requires an fd"))?,
        )?;
        let inst = Rc::new(PyInstance::new(kqueue_class()));
        store_kqueue(&inst, fd);
        Ok(Object::Instance(inst))
    }

    fn kqueue_enter(args: &[Object]) -> Result<Object, RuntimeError> {
        let (inst, _fd, closed) = kqueue_state(args)?;
        if closed {
            return Err(crate::error::value_error(
                "I/O operation on closed kqueue object",
            ));
        }
        Ok(Object::Instance(inst))
    }

    fn kqueue_exit(args: &[Object]) -> Result<Object, RuntimeError> {
        kqueue_close(args)?;
        Ok(Object::Bool(false))
    }

    fn kqueue_fileno(args: &[Object]) -> Result<Object, RuntimeError> {
        let (_inst, fd, closed) = kqueue_state(args)?;
        if closed {
            return Err(crate::error::value_error(
                "I/O operation on closed kqueue object",
            ));
        }
        Ok(Object::Int(i64::from(fd)))
    }

    fn kqueue_close(args: &[Object]) -> Result<Object, RuntimeError> {
        let (inst, fd, closed) = kqueue_state(args)?;
        if !closed {
            unsafe {
                libc::close(fd);
            }
            inst.dict_cell()
                .borrow_mut()
                .insert(DictKey(Object::from_static("closed")), Object::Bool(true));
        }
        Ok(Object::None)
    }

    /// What an event loop's poll of the kqueue `queue` reports, as
    /// `(ident, read, write)`: up to `max` events, waited for `timeout`
    /// seconds (`None` forever). `None` for anything else, or a closed one.
    #[allow(clippy::type_complexity)]
    pub(crate) fn kqueue_events(
        queue: &Object,
        max: usize,
        timeout: Option<f64>,
    ) -> Option<Result<Vec<(i64, bool, bool)>, RuntimeError>> {
        let Object::Instance(i) = queue else {
            return None;
        };
        if i.cls_raw().name != "kqueue" {
            return None;
        }
        let (_, kq, closed) = kqueue_state(std::slice::from_ref(queue)).ok()?;
        if closed || max == 0 {
            return None;
        }
        // (The caller bounds it.)
        let timeout = timeout.map(|t| Duration::from_secs_f64(t.max(0.0)));
        // SAFETY: (each) plain data, all zeros a valid value.
        let mut events: Vec<libc::kevent> =
            (0..max).map(|_| unsafe { std::mem::zeroed() }).collect();
        let n = blocking_retry(timeout, |slice| {
            let ts = slice.map(dur_to_timespec);
            let tsp = ts.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            // SAFETY: the list has room for `max` events.
            let r = unsafe {
                libc::kevent(
                    kq,
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    max as libc::c_int,
                    tsp,
                )
            };
            if r < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(r as usize)
            }
        });
        Some(n.map(|n| {
            events
                .iter()
                .take(n)
                .map(|e| {
                    let filter = e.filter;
                    (
                        e.ident as i64,
                        filter == libc::EVFILT_READ,
                        filter == libc::EVFILT_WRITE,
                    )
                })
                .collect()
        }))
    }

    /// `kqueue.control(changelist, max_events, timeout=None)`.
    fn kqueue_control(args: &[Object]) -> Result<Object, RuntimeError> {
        let (_inst, kq, closed) = kqueue_state(args)?;
        if closed {
            return Err(crate::error::value_error(
                "I/O operation on closed kqueue object",
            ));
        }

        // changelist: None or *any* iterable of kevent
        // (`test_kqueue.test_issue30058`).
        let changes: Vec<libc::kevent> = match args.get(1) {
            None | Some(Object::None) => Vec::new(),
            Some(other) => {
                let ptr = crate::vm_singletons::current_interpreter_ptr()
                    .ok_or_else(|| type_error("changelist must be an iterable or None"))?;
                let interp = unsafe { &mut *ptr };
                let globals = interp.builtins_dict();
                let items = interp
                    .collect_iterable(other, &globals)
                    .map_err(|_| type_error("changelist must be an iterable or None"))?;
                items
                    .iter()
                    .map(kevent_to_native)
                    .collect::<Result<_, _>>()?
            }
        };

        let max_events = match args.get(2) {
            None | Some(Object::None) => 0,
            Some(Object::Int(n)) if *n < 0 => {
                return Err(crate::error::value_error(
                    "Length of eventlist must be 0 or positive",
                ))
            }
            Some(Object::Int(n)) => *n as usize,
            Some(Object::Bool(b)) => usize::from(*b),
            Some(_) => return Err(type_error("max_events must be an integer")),
        };

        // With no eventlist, `kevent` only applies the changelist and
        // returns immediately regardless of timeout — model that as a
        // single non-blocking pass (a blocking slice loop would spin).
        let timeout = if max_events == 0 {
            Some(Duration::ZERO)
        } else {
            super::parse_secs(args.get(3))?
        };

        let mut events: Vec<libc::kevent> = (0..max_events)
            .map(|_| unsafe { std::mem::zeroed() })
            .collect();
        let mut changes_opt = Some(changes);

        let n = blocking_retry(timeout, |slice| {
            let (cptr, clen) = match &changes_opt {
                Some(c) if !c.is_empty() => (c.as_ptr(), c.len() as libc::c_int),
                _ => (std::ptr::null(), 0),
            };
            // `None` slice (off-main, block forever) → NULL timespec.
            let ts = slice.map(dur_to_timespec);
            let tsp = ts.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            let r = unsafe {
                libc::kevent(
                    kq,
                    cptr,
                    clen,
                    events.as_mut_ptr(),
                    max_events as libc::c_int,
                    tsp,
                )
            };
            // The changelist is applied on the first syscall; never
            // re-apply it on a subsequent slice / retry.
            changes_opt = None;
            if r < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(r as usize)
            }
        })?;

        let out: Vec<Object> = events.iter().take(n).map(make_kevent).collect();
        Ok(Object::new_list(out))
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
mod kqueue_impl {
    use crate::object::DictData;
    pub(super) fn install(_d: &mut DictData) {}
    pub(super) fn close_all_in_child() {}
    #[cfg(unix)]
    #[allow(clippy::type_complexity)]
    pub(crate) fn kqueue_events(
        _queue: &crate::object::Object,
        _max: usize,
        _timeout: Option<f64>,
    ) -> Option<Result<Vec<(i64, bool, bool)>, crate::error::RuntimeError>> {
        None
    }
}

#[cfg(unix)]
pub(crate) use kqueue_impl::kqueue_events;

/// Close every live `select.kqueue` in the current process — the
/// after-`fork(2)`-in-child hook. A kqueue control descriptor is not
/// inherited across `fork`, so the child's inherited copy is invalid;
/// CPython closes them in `PyOS_AfterFork_Child` (gh-110395) so the child
/// observes `kq.closed`. A no-op on platforms without kqueue.
pub fn close_kqueues_after_fork_in_child() {
    kqueue_impl::close_all_in_child();
}

// ---------------------------------------------------------------------------
// epoll (Linux)
// ---------------------------------------------------------------------------

/// `select.epoll`: a set of descriptors that the kernel keeps, so that a
/// wait costs what the ready ones do, where `poll(2)` looks at every one
/// that is registered on every call.
#[cfg(target_os = "linux")]
mod epoll_impl {
    use super::{blocking_retry, fd_of, method};
    use crate::error::RuntimeError;
    use crate::error::{io_error_to_py, os_error, overflow_error, type_error, value_error};
    use crate::object::{DictData, DictKey, MethodWrapper, Object, PyProperty};
    use crate::stdlib::os::builtin_kw;
    use crate::stdlib::thread_real::{held, keeper, lock_layout, lock_method_kw};
    use crate::sync::{Rc, RefCell};
    use crate::types::{PyInstance, TypeObject};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    /// The most events that one `poll` reports unless asked (CPython's
    /// `FD_SETSIZE - 1`).
    const DEFAULT_EVENTS: usize = 1023;

    /// An epoll object's descriptor, -1 once closed. The object owns it: it
    /// closes when the object goes.
    struct Epoll(AtomicI32);

    impl Epoll {
        fn close(&self) -> std::io::Result<()> {
            let fd = self.0.swap(-1, Ordering::AcqRel);
            // SAFETY: this object's own descriptor, given up just now.
            if fd >= 0 && unsafe { libc::close(fd) } < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for Epoll {
        fn drop(&mut self) {
            let _ = self.close();
        }
    }

    const OUT_OF_RANGE: &str = "timestamp out of range for C PyTime_t";

    static EPOLL_KEEPER: &str = "select.epoll state";

    thread_local! {
        static EPOLL_CLASS: crate::gil::ReleaseUnderGil<RefCell<Option<Rc<TypeObject>>>> = const { crate::gil::ReleaseUnderGil::new(RefCell::new(None)) };
    }

    pub(super) fn install(d: &mut DictData) {
        d.insert(
            DictKey(Object::from_static("epoll")),
            Object::Type(epoll_class()),
        );
        for (name, value) in [
            ("EPOLLIN", libc::EPOLLIN),
            ("EPOLLOUT", libc::EPOLLOUT),
            ("EPOLLPRI", libc::EPOLLPRI),
            ("EPOLLERR", libc::EPOLLERR),
            ("EPOLLHUP", libc::EPOLLHUP),
            ("EPOLLRDHUP", libc::EPOLLRDHUP),
            ("EPOLLET", libc::EPOLLET),
            ("EPOLLONESHOT", libc::EPOLLONESHOT),
            ("EPOLLEXCLUSIVE", libc::EPOLLEXCLUSIVE),
            ("EPOLLRDNORM", libc::EPOLLRDNORM),
            ("EPOLLRDBAND", libc::EPOLLRDBAND),
            ("EPOLLWRNORM", libc::EPOLLWRNORM),
            ("EPOLLWRBAND", libc::EPOLLWRBAND),
            ("EPOLLMSG", libc::EPOLLMSG),
            ("EPOLLWAKEUP", libc::EPOLLWAKEUP),
            ("EPOLL_CLOEXEC", libc::EPOLL_CLOEXEC),
        ] {
            // (`EPOLLET` is the top bit of an unsigned mask.)
            d.insert(
                DictKey(Object::from_static(name)),
                Object::Int(i64::from(value as u32)),
            );
        }
    }

    /// Whether `cls` is `select.epoll`, which Python classes can't extend.
    pub(crate) fn is_epoll_class(cls: &Rc<TypeObject>) -> bool {
        cls.name == "epoll" && Rc::ptr_eq(cls, &epoll_class())
    }

    fn epoll_class() -> Rc<TypeObject> {
        EPOLL_CLASS.with(|slot| {
            if let Some(c) = slot.borrow().as_ref() {
                return c.clone();
            }
            let bt = crate::builtin_types::builtin_types();
            let mut dict = DictData::default();
            for (name, m) in [
                ("__new__", builtin_kw("__new__", epoll_new)),
                ("__module__", Object::from_static("select")),
                (
                    "__doc__",
                    Object::from_static(
                        "select.epoll(sizehint=-1, flags=0)\n\nAn object that waits \
                         for events on many file descriptors.",
                    ),
                ),
                ("__enter__", method("__enter__", epoll_enter)),
                ("__exit__", method("__exit__", epoll_exit)),
                ("close", method("close", epoll_close)),
                ("fileno", method("fileno", epoll_fileno)),
                ("register", lock_method_kw("register", epoll_register)),
                ("modify", lock_method_kw("modify", epoll_modify)),
                ("unregister", lock_method_kw("unregister", epoll_unregister)),
                ("poll", lock_method_kw("poll", epoll_poll)),
                (
                    "closed",
                    Object::Property(Rc::new(PyProperty::new(
                        method("closed", epoll_closed),
                        Object::None,
                        Object::None,
                        Object::from_static("True if the epoll handler is closed"),
                    ))),
                ),
                (
                    "fromfd",
                    Object::ClassMethod(MethodWrapper::new(super::b("fromfd", epoll_fromfd))),
                ),
            ] {
                dict.insert(DictKey(Object::from_static(name)), m);
            }
            let cls = TypeObject::new_user("epoll", vec![bt.object_.clone()], dict)
                .expect("epoll class must linearise");
            *slot.borrow_mut() = Some(cls.clone());
            cls
        })
    }

    /// The arguments of a call of `func` by its parameters' names.
    fn named<const N: usize>(
        func: &str,
        names: [&str; N],
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Result<[Option<Object>; N], RuntimeError> {
        if args.len() + kwargs.len() > N {
            return Err(type_error(format!(
                "{func}() takes at most {N} argument{} ({} given)",
                if N == 1 { "" } else { "s" },
                args.len() + kwargs.len()
            )));
        }
        let mut out = [const { None }; N];
        for (slot, arg) in out.iter_mut().zip(args) {
            *slot = Some(arg.clone());
        }
        for (name, value) in kwargs {
            let Some(i) = names.iter().position(|n| n == name) else {
                return Err(type_error(format!(
                    "{func}() got an unexpected keyword argument '{name}'"
                )));
            };
            if out[i].is_some() {
                return Err(type_error(format!(
                    "argument for {func}() given by name ('{name}') and position ({})",
                    i + 1
                )));
            }
            out[i] = Some(value.clone());
        }
        Ok(out)
    }

    fn missing(func: &str, name: &str, at: usize) -> RuntimeError {
        type_error(format!(
            "{func}() missing required argument '{name}' (pos {at})"
        ))
    }

    /// `obj`'s value by `__index__`; `None` past 64 bits.
    fn index_i64(obj: &Object) -> Result<Option<i64>, RuntimeError> {
        Ok(i64::try_from(crate::stdlib::math::index_bigint(obj)?).ok())
    }

    /// `obj` as a C `int`.
    fn int_of(obj: &Object) -> Result<i32, RuntimeError> {
        match index_i64(obj)? {
            Some(n) => i32::try_from(n)
                .map_err(|_| overflow_error("Python int too large to convert to C int")),
            None => Err(overflow_error("Python int too large to convert to C int")),
        }
    }

    /// The event mask in `arg`: its low 32 bits.
    fn mask_of(arg: Option<&Object>) -> Result<u32, RuntimeError> {
        match arg {
            None => Ok((libc::EPOLLIN | libc::EPOLLOUT | libc::EPOLLPRI) as u32),
            Some(Object::Int(n)) => Ok(*n as u32),
            Some(obj) => match index_i64(obj)? {
                Some(n) => Ok(n as u32),
                None => Err(overflow_error("event mask value out of range")),
            },
        }
    }

    fn make(cls: Rc<TypeObject>, fd: i32) -> Object {
        let kept = keeper(EPOLL_KEEPER, Arc::new(Epoll(AtomicI32::new(fd))));
        let inst = PyInstance::new(cls);
        *inst.slots.borrow_mut() =
            crate::types::SlotStorage::from_layout(lock_layout().clone(), vec![kept]);
        Object::Instance(Rc::new(inst))
    }

    fn class_arg(args: &[Object]) -> Result<Rc<TypeObject>, RuntimeError> {
        match args.first() {
            Some(Object::Type(cls)) => Ok(cls.clone()),
            _ => Err(type_error("epoll.__new__(X): X is not a type object")),
        }
    }

    /// `select.epoll(sizehint=-1, flags=0)`.
    fn epoll_new(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        let cls = class_arg(args)?;
        let [sizehint, flags] = named("epoll", ["sizehint", "flags"], &args[1..], kwargs)?;
        let sizehint = sizehint.as_ref().map_or(Ok(-1), int_of)?;
        let flags = flags.as_ref().map_or(Ok(0), int_of)?;
        if sizehint != -1 && sizehint <= 0 {
            return Err(value_error("negative sizehint"));
        }
        if flags & !libc::EPOLL_CLOEXEC != 0 {
            return Err(os_error("invalid flags"));
        }
        // SAFETY: takes no pointers.
        let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if fd < 0 {
            return Err(io_error_to_py(&std::io::Error::last_os_error()));
        }
        Ok(make(cls, fd))
    }

    /// `epoll.fromfd(fd)`: an object for a descriptor made elsewhere.
    fn epoll_fromfd(args: &[Object]) -> Result<Object, RuntimeError> {
        let cls = class_arg(args)?;
        match args {
            [_, fd] => Ok(make(cls, int_of(fd)?)),
            _ => Err(type_error(format!(
                "epoll.fromfd() takes exactly one argument ({} given)",
                args.len() - 1
            ))),
        }
    }

    fn epoll_of<'a>(args: &'a [Object], method: &str) -> Result<&'a Epoll, RuntimeError> {
        args.first()
            .and_then(|o| held(o, EPOLL_KEEPER))
            .ok_or_else(|| match args.first() {
                Some(obj) => type_error(format!(
                    "descriptor '{method}' for 'select.epoll' objects doesn't apply to a '{}' object",
                    crate::builtins::class_of(obj).name
                )),
                None => type_error(format!("unbound method epoll.{method}() needs an argument")),
            })
    }

    /// The open descriptor of the epoll object that `method` was called on.
    fn open_fd(args: &[Object], method: &str) -> Result<i32, RuntimeError> {
        match epoll_of(args, method)?.0.load(Ordering::Acquire) {
            fd if fd < 0 => Err(value_error("I/O operation on closed epoll object")),
            fd => Ok(fd),
        }
    }

    fn epoll_enter(args: &[Object]) -> Result<Object, RuntimeError> {
        open_fd(args, "__enter__")?;
        Ok(args[0].clone())
    }

    fn epoll_exit(args: &[Object]) -> Result<Object, RuntimeError> {
        epoll_of(args, "__exit__")?;
        // (Through `close`, which a subclass may define.)
        let interp = crate::vm_singletons::current_interpreter_ptr()
            .ok_or_else(|| os_error("no running interpreter"))?;
        // SAFETY: published by the active builtin call on this thread.
        let interp = unsafe { &mut *interp };
        let close = interp.load_attr_public(&args[0], "close")?;
        interp.call_object(close, &[], &[])
    }

    fn epoll_close(args: &[Object]) -> Result<Object, RuntimeError> {
        epoll_of(args, "close")?
            .close()
            .map_err(|e| io_error_to_py(&e))?;
        Ok(Object::None)
    }

    fn epoll_closed(args: &[Object]) -> Result<Object, RuntimeError> {
        let fd = epoll_of(args, "closed")?.0.load(Ordering::Acquire);
        Ok(Object::Bool(fd < 0))
    }

    fn epoll_fileno(args: &[Object]) -> Result<Object, RuntimeError> {
        Ok(Object::Int(i64::from(open_fd(args, "fileno")?)))
    }

    fn control(epfd: i32, op: i32, fd: i32, events: u32) -> Result<Object, RuntimeError> {
        let mut event = libc::epoll_event {
            events,
            u64: fd as u64,
        };
        // SAFETY: `event` lives across the call.
        if unsafe { libc::epoll_ctl(epfd, op, fd, &raw mut event) } < 0 {
            return Err(io_error_to_py(&std::io::Error::last_os_error()));
        }
        Ok(Object::None)
    }

    /// `register(fd, eventmask=EPOLLIN | EPOLLPRI | EPOLLOUT)`.
    fn epoll_register(
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Result<Object, RuntimeError> {
        epoll_of(args, "register")?;
        let [fd, mask] = named("register", ["fd", "eventmask"], &args[1..], kwargs)?;
        let fd = fd_of(fd.as_ref().ok_or_else(|| missing("register", "fd", 1))?)?;
        let mask = mask_of(mask.as_ref())?;
        control(open_fd(args, "register")?, libc::EPOLL_CTL_ADD, fd, mask)
    }

    /// `modify(fd, eventmask)`.
    fn epoll_modify(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        epoll_of(args, "modify")?;
        let [fd, mask] = named("modify", ["fd", "eventmask"], &args[1..], kwargs)?;
        let fd = fd_of(fd.as_ref().ok_or_else(|| missing("modify", "fd", 1))?)?;
        let mask = mask_of(Some(
            mask.as_ref()
                .ok_or_else(|| missing("modify", "eventmask", 2))?,
        ))?;
        control(open_fd(args, "modify")?, libc::EPOLL_CTL_MOD, fd, mask)
    }

    /// `unregister(fd)`.
    fn epoll_unregister(
        args: &[Object],
        kwargs: &[(String, Object)],
    ) -> Result<Object, RuntimeError> {
        epoll_of(args, "unregister")?;
        let [fd] = named("unregister", ["fd"], &args[1..], kwargs)?;
        let fd = fd_of(fd.as_ref().ok_or_else(|| missing("unregister", "fd", 1))?)?;
        control(open_fd(args, "unregister")?, libc::EPOLL_CTL_DEL, fd, 0)
    }

    /// A wait for `seconds`, in whole milliseconds rounded up; forever for a
    /// negative one.
    fn wait_for(seconds: f64) -> Result<Option<Duration>, RuntimeError> {
        if seconds.is_nan() {
            return Err(value_error("Invalid value NaN (not a number)"));
        }
        if seconds < 0.0 {
            return Ok(None);
        }
        if seconds > i64::MAX as f64 / 1e9 {
            return Err(overflow_error(OUT_OF_RANGE));
        }
        let ms = (seconds * 1e3).ceil();
        if ms > f64::from(i32::MAX) {
            return Err(overflow_error("timeout is too large"));
        }
        Ok(Some(Duration::from_millis(ms as u64)))
    }

    /// `epoll_wait(2)`: up to `max` events.
    fn wait(
        epfd: i32,
        max: usize,
        timeout: Option<Duration>,
    ) -> Result<Vec<libc::epoll_event>, RuntimeError> {
        let mut events: Vec<libc::epoll_event> = Vec::with_capacity(max);
        let n = blocking_retry(timeout, |slice| {
            // SAFETY: the list has room for `max` events.
            let n = unsafe {
                libc::epoll_wait(
                    epfd,
                    events.as_mut_ptr(),
                    max as libc::c_int,
                    super::timeout_to_poll_ms(slice),
                )
            };
            if n < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        })?;
        // SAFETY: the kernel filled the first `n`.
        unsafe { events.set_len(n.min(max)) };
        Ok(events)
    }

    /// `poll(timeout=None, maxevents=-1)`: the timeout in seconds.
    fn epoll_poll(args: &[Object], kwargs: &[(String, Object)]) -> Result<Object, RuntimeError> {
        let epfd = open_fd(args, "poll")?;
        let [timeout, max] = named("poll", ["timeout", "maxevents"], &args[1..], kwargs)?;
        let timeout = match &timeout {
            None | Some(Object::None) => None,
            Some(Object::Float(t)) => wait_for(*t)?,
            Some(other) => match index_i64(other) {
                Ok(Some(t)) => wait_for(t as f64)?,
                Ok(None) => return Err(overflow_error(OUT_OF_RANGE)),
                Err(_) => return Err(type_error("timeout must be an integer or None")),
            },
        };
        let max = match max.as_ref().map_or(Ok(-1), int_of)? {
            -1 => DEFAULT_EVENTS,
            n if n < 1 => {
                return Err(value_error(format!(
                    "maxevents must be greater than 0, got {n}"
                )))
            }
            n => n as usize,
        };
        let found = wait(epfd, max, timeout)?;
        Ok(Object::new_list(
            found
                .iter()
                .map(|e| {
                    let (fd, events) = (e.u64 as i32, e.events);
                    Object::new_tuple_array([
                        Object::Int(i64::from(fd)),
                        Object::Int(i64::from(events)),
                    ])
                })
                .collect(),
        ))
    }

    /// What an event loop's poll of the epoll object `poller` reports, as
    /// `(fd, read, write)` (see `poll_events`): up to `max` events. `None`
    /// for anything else, or a closed one.
    #[allow(clippy::type_complexity)]
    pub(crate) fn epoll_events(
        poller: &Object,
        max: usize,
        timeout: Option<f64>,
    ) -> Option<Result<Vec<(i64, bool, bool)>, RuntimeError>> {
        let epfd = held::<Epoll>(poller, EPOLL_KEEPER)?
            .0
            .load(Ordering::Acquire);
        if epfd < 0 || max == 0 {
            return None;
        }
        // (The caller bounds it.)
        let timeout = timeout.map(|t| Duration::from_millis((t.max(0.0) * 1e3).ceil() as u64));
        Some(wait(epfd, max, timeout).map(|found| {
            found
                .iter()
                .map(|e| {
                    let (fd, events) = (e.u64 as i32, e.events);
                    (
                        i64::from(fd),
                        events & !(libc::EPOLLOUT as u32) != 0,
                        events & !(libc::EPOLLIN as u32) != 0,
                    )
                })
                .collect()
        }))
    }
}

#[cfg(target_os = "linux")]
pub(crate) use epoll_impl::{epoll_events, is_epoll_class};

/// (No epoll here.)
#[cfg(all(unix, not(target_os = "linux")))]
#[allow(clippy::type_complexity)]
pub(crate) fn epoll_events(
    _poller: &Object,
    _max: usize,
    _timeout: Option<f64>,
) -> Option<Result<Vec<(i64, bool, bool)>, RuntimeError>> {
    None
}
