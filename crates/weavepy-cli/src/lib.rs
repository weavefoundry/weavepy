//! The `weavepy` command-line interpreter driver.
//!
//! Argv-compatible with `python(1)` 3.14: every flag in the CPython
//! manpage is parsed and honoured (those we can't yet act on are
//! accepted and forwarded onto `sys.flags` / `sys._xoptions` so user
//! code that introspects them sees realistic values). Modes:
//!
//! ```text
//! weavepy [flags] [-c command | -m module | script | -] [args ...]
//! weavepy [flags]                                     -- interactive REPL
//! ```
//!
//! Environment variables (`PYTHON*`) are read after the flag table is
//! parsed and folded in unless `-E` / `-I` says otherwise.
//!
//! Since RFC 0064 this is a *library*: [`cli_main`] is the whole CLI,
//! returning the process exit code. It has two consumers — the
//! `weavepy` bin target (`src/main.rs`), which calls it directly on
//! POSIX (the fully-static binary, unchanged), and `weavepy-pylib`,
//! the `python314` cdylib, which exports it as `weavepy_main` /
//! `Py_Main` / `Py_BytesMain` so the Windows exe can be a thin shim
//! over `python314.dll` (the same split CPython ships on NT).

mod regrtest_cmd;
mod repl;

use std::{
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use clap::{ArgAction, Parser};
use tracing_subscriber::EnvFilter;

use weavepy::{InterpreterFlags, RunOptions};

#[cfg_attr(weavepy_memcheck, allow(dead_code))]
mod alloc;
mod memory;
mod text_trim;

/// The process allocator. The interpreter allocates and frees small blocks
/// constantly; mimalloc serves them from per-thread free lists, several
/// times faster than the system allocator on macOS.
#[cfg(not(any(all(feature = "alloc-profile", target_os = "macos"), weavepy_memcheck)))]
#[global_allocator]
static GLOBAL_ALLOC: alloc::Mimalloc = alloc::Mimalloc;

#[cfg(all(feature = "alloc-profile", target_os = "macos"))]
mod alloc_profile;

/// The allocation-site profiler's allocator (see [`alloc_profile`]).
#[cfg(all(feature = "alloc-profile", target_os = "macos"))]
#[global_allocator]
static GLOBAL_ALLOC: alloc_profile::Profiled = alloc_profile::Profiled;

/// The allocator set-up an executable runs before its first allocation
/// (see `alloc::configure`): the bin targets list it among their
/// initializers. (The profiling allocator forwards to mimalloc, so it
/// applies there too.)
pub use alloc::configure as configure_allocator;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Opt-in in-process PC sampler (`WEAVEPY_PCPROF=<file>`): a `SIGPROF`
/// handler records the interrupted program counter every 100µs,
/// and the samples (slide-adjusted to link-time addresses, one hex
/// address per line) are written to `<file>` when the program finishes.
/// A development aid for instruction-level profiling of the dispatch
/// loops, which the system sampler only resolves to whole functions.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod pcprof {
    use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

    /// Words per sample: the pc, the link register, then return
    /// addresses from the frame-pointer chain (zero-padded).
    const W: usize = 10;
    const CAP: usize = 1 << 20;
    static BUF: AtomicPtr<u64> = AtomicPtr::new(std::ptr::null_mut());
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    static STACK_LO: AtomicUsize = AtomicUsize::new(0);
    static STACK_HI: AtomicUsize = AtomicUsize::new(0);
    static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    extern "C" {
        fn _dyld_get_image_vmaddr_slide(image_index: u32) -> isize;
    }

    // The kernel hands the handler an 8-byte-aligned `ucontext_t`, and
    // every offset walked below is ABI-fixed, so each reinterpretation is
    // aligned by construction (see the SAFETY note inside).
    #[allow(clippy::cast_ptr_alignment)]
    extern "C" fn on_prof(_sig: libc::c_int, _info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
        let buf = BUF.load(Ordering::Relaxed);
        if buf.is_null() || ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` is the kernel's `ucontext_t`; on arm64 macOS its
        // `uc_mcontext` pointer sits at offset 48, and in the machine
        // context the thread state follows the 16-byte exception state:
        // x0-x28, then fp (x29), lr, sp and pc.
        let (pc, lr, mut fp) = unsafe {
            let mctx = *(ctx as *const u8).add(48).cast::<*const u8>();
            if mctx.is_null() {
                return;
            }
            let ss = mctx.add(16).cast::<u64>();
            (*ss.add(32), *ss.add(30), *ss.add(29) as usize)
        };
        let i = NEXT.fetch_add(1, Ordering::Relaxed);
        if i >= CAP {
            return;
        }
        // SAFETY: `i < CAP`; the slot is this sample's alone.
        let slot = unsafe { buf.add(i * W) };
        unsafe {
            *slot = pc;
            *slot.add(1) = lr;
        }
        // Walk the frame-pointer chain within the VM thread's stack.
        let (lo, hi) = (
            STACK_LO.load(Ordering::Relaxed),
            STACK_HI.load(Ordering::Relaxed),
        );
        let mut k = 2;
        while k < W && fp >= lo && fp + 16 <= hi && fp % 8 == 0 {
            // SAFETY: `fp` lies inside the sampled thread's stack.
            let (next, ret) = unsafe { (*(fp as *const usize), *((fp + 8) as *const u64)) };
            unsafe { *slot.add(k) = ret };
            k += 1;
            if next <= fp {
                break;
            }
            fp = next;
        }
    }

    pub(crate) fn start() {
        if std::env::var_os("WEAVEPY_PCPROF").is_none() {
            return;
        }
        let buf: &'static mut [u64] = Box::leak(vec![0u64; CAP * W].into_boxed_slice());
        BUF.store(buf.as_mut_ptr(), Ordering::Relaxed);
        // SAFETY: plain pthread/libc queries and signal/timer setup; the
        // handler only touches atomics, the leaked buffer, and the
        // sampled thread's own stack.
        unsafe {
            let me = libc::pthread_self();
            let hi = libc::pthread_get_stackaddr_np(me) as usize;
            let size = libc::pthread_get_stacksize_np(me);
            STACK_HI.store(hi, Ordering::Relaxed);
            STACK_LO.store(hi - size, Ordering::Relaxed);
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_prof as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&raw mut sa.sa_mask);
            libc::sigaction(libc::SIGPROF, &raw const sa, std::ptr::null_mut());
        }
        // `ITIMER_PROF` fires at the scheduler tick (~100 Hz) however
        // short the interval asked for, so a helper thread signals the VM
        // thread itself: wall-clock paced (a benchmark is CPU-bound, so
        // this is CPU time in practice), every `WEAVEPY_PCPROF_US`
        // microseconds (default 100).
        let us: u64 = std::env::var("WEAVEPY_PCPROF_US")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        // SAFETY: plain pthread query.
        let target = unsafe { libc::pthread_self() } as usize;
        let _ = std::thread::Builder::new()
            .name("pcprof".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_micros(us));
                if STOP.load(Ordering::Relaxed) {
                    break;
                }
                // SAFETY: the VM thread outlives the sampler (the main
                // thread stops it in `finish` before exiting).
                unsafe { libc::pthread_kill(target as libc::pthread_t, libc::SIGPROF) };
            });
    }

    pub(crate) fn finish() {
        let Some(path) = std::env::var_os("WEAVEPY_PCPROF") else {
            return;
        };
        // Stop sampling before reading the buffer: a signal still in
        // flight only appends past the snapshot below.
        STOP.store(true, Ordering::Relaxed);
        let buf = BUF.load(Ordering::Relaxed);
        if buf.is_null() {
            return;
        }
        let n = NEXT.load(Ordering::Relaxed).min(CAP);
        // SAFETY: the main executable is image 0.
        let slide = unsafe { _dyld_get_image_vmaddr_slide(0) } as u64;
        let main_base = {
            // SAFETY: `dladdr` on one of this image's own functions.
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            unsafe { libc::dladdr(finish as *const libc::c_void, &raw mut info) };
            info.dli_fbase as usize
        };
        // Addresses outside the executable (system libraries) are named
        // in-process, while their images are still mapped; the rest are
        // written slide-adjusted, for `nm`/`atos` on the binary.
        let mut names: std::collections::HashMap<u64, String> = std::collections::HashMap::new();
        let mut out = String::with_capacity(n * 40);
        for i in 0..n {
            for k in 0..W {
                // SAFETY: `i < n <= CAP`, `k < W`.
                let a = unsafe { *buf.add(i * W + k) };
                if a == 0 {
                    break;
                }
                if k > 0 {
                    out.push(' ');
                }
                let name = names.entry(a).or_insert_with(|| {
                    // SAFETY: `dladdr` only reads the loader's tables.
                    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
                    let ok =
                        unsafe { libc::dladdr(a as usize as *const libc::c_void, &raw mut info) };
                    if ok != 0 && info.dli_fbase as usize == main_base {
                        return String::new();
                    }
                    if ok != 0 && !info.dli_sname.is_null() {
                        // SAFETY: a NUL-terminated loader string.
                        let s = unsafe { std::ffi::CStr::from_ptr(info.dli_sname) };
                        return format!("@{}", s.to_string_lossy());
                    }
                    "@?".to_owned()
                });
                if name.is_empty() {
                    out.push_str(&format!("{:x}", a.wrapping_sub(slide)));
                } else {
                    out.push_str(name);
                }
            }
            out.push('\n');
        }
        let _ = std::fs::write(path, out);
    }
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
mod pcprof {
    pub(crate) fn start() {}
    pub(crate) fn finish() {}
}

/// Recognised subcommands. We thread them through manually instead of
/// using `clap`'s `#[command(subcommand)]` because the bare `weavepy`
/// CLI already overloads the positional `script` slot. Detecting these
/// up front in `main()` keeps the unsugar trivial.
const SUBCOMMANDS: &[&str] = &["regrtest"];

/// Run a `weavepy --multiprocessing-fork <kwds...>` child. The vendored
/// `multiprocessing.popen_spawn_posix`/`popen_forkserver` re-exec us with
/// CPython's frozen command line: `argv == [exe, "--multiprocessing-fork",
/// "tracker_fd=N", "pipe_handle=M", …]`. We must therefore preserve the real
/// argv (so `spawn.is_forking(sys.argv)` holds and the `name=value` kwds are
/// parseable) and hand off to `multiprocessing._run_spawn_child()`, which
/// mirrors CPython's `spawn.spawn_main` POSIX body and *returns* the child's
/// exit code (rather than `sys.exit`-ing, so the Rust bridge controls the
/// process status).
fn run_multiprocessing_child(raw: &[String]) -> i32 {
    // `_run_spawn_child` runs the worker target via `spawn._main` and returns
    // its exit code; `_multiprocessing._exit(code)` then `std::process::exit`s
    // directly, so the `Ok(())` arm is only reached on a clean fall-through.
    // CPython's `spawn_main` ends in `sys.exit(exitcode)`, whose interpreter
    // finalization runs `atexit` handlers (the worker may register its own,
    // e.g. gh-83856 / `test_atexit`, plus `multiprocessing.util._exit_function`).
    // Our `_multiprocessing._exit` is a hard `std::process::exit` that bypasses
    // the CLI's normal shutdown drain, so run the exit funcs explicitly first.
    let snippet = "import multiprocessing, _multiprocessing, atexit as _atexit\n\
                   _mp_code = multiprocessing._run_spawn_child()\n\
                   _atexit._run_exitfuncs()\n\
                   _multiprocessing._exit(int(_mp_code) if _mp_code is not None else 0)\n";
    // The parent's `spawn.get_command_line()` emits
    // `[exe, <interp opts...>, "--multiprocessing-fork", "name=value", ...]`,
    // mirroring CPython so the child inherits `-O`/`-S`/`-E`/`-I`/`-X dev`/…
    // (`test_multiprocessing.TestFlags.test_flags`). Split at the
    // `--multiprocessing-fork` marker: everything before it is interpreter
    // flags we must apply to the child; the marker plus the `name=value` kwds
    // become `sys.argv[1:]` so `spawn.is_forking(sys.argv)` still holds.
    let exe = raw.first().cloned().unwrap_or_else(|| "weavepy".to_owned());
    let fork_idx = raw
        .iter()
        .position(|a| a == "--multiprocessing-fork")
        .unwrap_or(usize::from(!raw.is_empty()));
    let opt_args = if fork_idx > 1 {
        &raw[1..fork_idx]
    } else {
        &[][..]
    };
    let tail = if fork_idx < raw.len() {
        &raw[fork_idx..]
    } else {
        &[][..]
    };
    let flags = child_flags_from_opts(&exe, opt_args);
    let mut argv = vec![exe];
    argv.extend(tail.iter().cloned());
    let opts = RunOptions::new("<multiprocessing-fork>")
        .with_argv(argv)
        .with_flags(flags);
    match weavepy::run_source_with_options(snippet, &opts) {
        Ok(()) => 0,
        Err(err) => {
            let mut stderr = io::stderr().lock();
            let _ = writeln!(stderr, "{}", err.format(snippet, "<multiprocessing-fork>"));
            1
        }
    }
}

/// Build the child interpreter flags for a `--multiprocessing-fork` re-exec by
/// re-parsing the interpreter-flag opts the parent placed before the marker
/// (`-O`/`-S`/`-E`/`-I`/`-X dev`/…) through the same clap table + env overrides
/// the normal launch path uses. Falls back to defaults if the opts don't parse
/// (they always should — they come from `_args_from_interpreter_flags()`).
fn child_flags_from_opts(exe: &str, opt_args: &[String]) -> InterpreterFlags {
    let parse_argv: Vec<String> = std::iter::once(exe.to_owned())
        .chain(opt_args.iter().cloned())
        .collect();
    match Cli::try_parse_from(&parse_argv) {
        Ok(cli) => {
            let env = if cli.isolated || cli.ignore_env {
                EnvOverrides::ignored()
            } else {
                EnvOverrides::from_env()
            };
            build_flags(&cli, &env)
        }
        Err(_) => InterpreterFlags::default(),
    }
}

/// CPython 3.14's `python(1)` flag set.
///
/// Defaults match invoking `python` with no flags. Most of the
/// surface is "accept and propagate" — `sys.flags`, `sys._xoptions`,
/// `sys.warnoptions` reflect the user's choice even when the flag's
/// behaviour is partial.
#[derive(Debug, Parser, Clone, Default)]
#[command(
    name = "weavepy",
    bin_name = "weavepy",
    version = VERSION,
    about = "WeavePy: a high-performance, CPython-compatible Python interpreter written in Rust.",
    disable_version_flag = true,
    disable_help_flag = true,
    trailing_var_arg = true,
    allow_hyphen_values = true,
)]
struct Cli {
    /// Print the version and exit (`python -V` / `--version`).
    #[arg(short = 'V', long = "version", action = ArgAction::SetTrue, overrides_with = "version")]
    version: bool,

    /// Print this help and exit.
    #[arg(short = 'h', long = "help", action = ArgAction::SetTrue, overrides_with = "help")]
    help: bool,

    /// Print the help-env summary (which `PYTHON*` vars are honoured) and exit.
    #[arg(long = "help-env", action = ArgAction::SetTrue, overrides_with = "help_env")]
    help_env: bool,

    /// Print the help-xoptions summary and exit.
    #[arg(long = "help-xoptions", action = ArgAction::SetTrue, overrides_with = "help_xoptions")]
    help_xoptions: bool,

    /// Optimisation level. `-O` once, `-OO` twice.
    #[arg(short = 'O', action = ArgAction::Count)]
    optimize: u8,

    /// `bytes`/`str` comparison warnings. `-b` once warns, `-bb` errors.
    #[arg(short = 'b', action = ArgAction::Count)]
    bytes_warning: u8,

    /// Don't write `.pyc` files.
    #[arg(short = 'B', action = ArgAction::SetTrue, overrides_with = "no_bytecode_write")]
    no_bytecode_write: bool,

    /// Parser debug output (`sys.flags.debug`; counted like CPython's
    /// `-d`, otherwise a no-op stub).
    #[arg(short = 'd', action = ArgAction::Count)]
    parser_debug: u8,

    /// `-R`: turn on hash randomization (the default; overrides a
    /// `PYTHONHASHSEED` fixed seed, like CPython).
    #[arg(short = 'R', action = ArgAction::SetTrue, overrides_with = "hash_randomization")]
    hash_randomization: bool,

    /// Ignore all `PYTHON*` environment variables.
    #[arg(short = 'E', action = ArgAction::SetTrue, overrides_with = "ignore_env")]
    ignore_env: bool,

    /// Drop into the REPL after running the script / module / command.
    #[arg(short = 'i', action = ArgAction::SetTrue, overrides_with = "inspect_after")]
    inspect_after: bool,

    /// Isolated mode: implies `-E -s` and sets `sys.flags.isolated`.
    #[arg(short = 'I', action = ArgAction::SetTrue, overrides_with = "isolated")]
    isolated: bool,

    /// Don't run `site.main()` on interpreter startup.
    #[arg(short = 'S', action = ArgAction::SetTrue, overrides_with = "no_site")]
    no_site: bool,

    /// Don't add the user site-packages to `sys.path`.
    #[arg(short = 's', action = ArgAction::SetTrue, overrides_with = "no_user_site")]
    no_user_site: bool,

    /// Suppress the REPL banner.
    #[arg(short = 'q', action = ArgAction::SetTrue, overrides_with = "quiet")]
    quiet: bool,

    /// Don't prepend the script dir / cwd to `sys.path`.
    #[arg(short = 'P', action = ArgAction::SetTrue, overrides_with = "safe_path")]
    safe_path: bool,

    /// Force stdout/stderr unbuffered.
    #[arg(short = 'u', action = ArgAction::SetTrue, overrides_with = "unbuffered")]
    unbuffered: bool,

    /// Verbose imports.
    #[arg(short = 'v', action = ArgAction::Count)]
    verbose: u8,

    /// Skip the first source line (shebang trick).
    #[arg(short = 'x', action = ArgAction::SetTrue, overrides_with = "skip_first_line")]
    skip_first_line: bool,

    /// `-X key[=value]`. Forwarded to `sys._xoptions`.
    #[arg(short = 'X', action = ArgAction::Append, value_name = "OPT")]
    xoptions: Vec<String>,

    /// `-W filter` warning control. Forwarded to `sys.warnoptions`.
    #[arg(short = 'W', action = ArgAction::Append, value_name = "FILTER")]
    warnings: Vec<String>,

    /// `--check-hash-based-pycs MODE`. Accepted, ignored (we always
    /// use mtime-mode cache invalidation).
    #[arg(long = "check-hash-based-pycs", value_name = "MODE")]
    check_hash_pycs: Option<String>,

    /// Execute `<command>` as `__main__`. Mirrors `python -c`.
    #[arg(short = 'c', value_name = "SOURCE")]
    command: Option<String>,

    /// Run library module `<MODULE>` as `__main__`. Mirrors `python -m`.
    #[arg(short = 'm', value_name = "MODULE")]
    module: Option<String>,

    /// Script path (`script.py`) or `-` for stdin. Optional.
    script: Option<PathBuf>,

    /// Trailing arguments → `sys.argv[1:]`.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

const DIAGNOSTIC_SENTINEL: &str = "exited with diagnostic";

const HELP_BODY: &str = "\
usage: weavepy [option] ... [-c cmd | -m mod | file | -] [arg] ...
Options (and corresponding environment variables):
-b     : issue warnings about converting bytes/bytearray to str (-bb: error)
-B     : don't write .pyc files on import; also PYTHONDONTWRITEBYTECODE=x
-c cmd : program passed in as string (terminates option list)
-d     : turn on parser debugging output (for experts only)
-E     : ignore PYTHON* environment variables (such as PYTHONPATH)
-h     : print this help message and exit (also --help)
-i     : inspect interactively after running script; (also PYTHONINSPECT=x)
-I     : isolate Python from the user's environment (implies -E and -s)
-m mod : run library module as a script (terminates option list)
-O     : remove assert and __debug__-dependent statements; also PYTHONOPTIMIZE=x
-OO    : do -O changes and also discard docstrings
-P     : don't prepend a potentially unsafe path to sys.path
-q     : don't print version and copyright messages on interactive startup
-R     : turn on hash randomization; also PYTHONHASHSEED=random (default)
-s     : don't add user site directory to sys.path; also PYTHONNOUSERSITE
-S     : don't imply 'import site' on initialization
-u     : force the stdout and stderr streams to be unbuffered
-v     : verbose (trace import statements); also PYTHONVERBOSE=x
-V     : print the Python version number and exit (also --version)
-W arg : warning control; arg is action:message:category:module:lineno
-x     : skip first line of source, allowing use of non-Unix shebang
-X opt : set implementation-specific option
file   : program read from script file
-      : program read from stdin (default; interactive mode if a tty)
arg ...: arguments passed to program in sys.argv[1:]
";

const HELP_ENV: &str = "\
Environment variables:
PYTHONHOME            : alternate <prefix> directory (or <prefix>:<exec_prefix>).
                        The default module search path uses <prefix>/python{X.Y}.
PYTHONPATH            : ':'-separated list of directories prefixed to sys.path.
PYTHONSTARTUP         : file executed on interactive startup (no default).
PYTHONOPTIMIZE        : same as -O option.
PYTHONDEBUG           : same as -d option.
PYTHONINSPECT         : same as -i option.
PYTHONUNBUFFERED      : same as -u option.
PYTHONVERBOSE         : same as -v option.
PYTHONNOUSERSITE      : same as -s option.
PYTHONHASHSEED        : if set to 'random', randomize hash; integer in [0, 4294967295] for repeatable.
PYTHONIOENCODING      : Encoding[:errors] used for stdin/stdout/stderr.
PYTHONDONTWRITEBYTECODE: don't write .pyc files (same as -B).
PYTHONWARNINGS        : warning control; comma-separated -W filters.
PYTHONBREAKPOINT      : override sys.breakpointhook (default 'pdb.set_trace').
PYTHONUTF8            : force the interpreter into UTF-8 mode.
PYTHONNODEBUGRANGES   : disable PEP 657 column-precise tracebacks (no-op today).
PYTHONSAFEPATH        : same as -P option.
";

const HELP_XOPTIONS: &str = "\
The following implementation-specific options are available:
-X faulthandler        : dump the Python traceback on fatal signals.
-X dev                 : enable runtime checks helpful for development.
-X utf8                : enable UTF-8 mode for the interpreter.
-X tracemalloc[=N]     : start tracing Python memory allocations, keeping N frames.
-X importtime          : show how long each import takes.
-X showrefcount        : output the total reference count (no-op today).
-X frozen_modules=on|off : whether frozen modules should be used.
-X no_debug_ranges     : disable PEP 657 ranges (no-op today).
-X pycache_prefix=PATH : redirect __pycache__ to PATH.
-X int_max_str_digits  : set sys.int_info.str_digits_check_threshold.
-X thread_inherit_context=[0|1] : threads inherit the caller's context (3.14).
-X context_aware_warnings=[0|1] : warnings.catch_warnings uses a context variable (3.14).
-X lang=3.13           : pin the 3.13 grammar (no t-strings, PEP 758 off).
";

// Opt-in native crash diagnostics (`WEAVEPY_SEGV_BT`): macOS-only, because
// the raw `siginfo_t`/`ucontext_t` byte offsets below are the Darwin layouts.
#[cfg(target_os = "macos")]
extern "C" {
    fn signal(signum: i32, handler: usize) -> usize;
    fn sigaction(signum: i32, act: *const SigActionC, old: *mut SigActionC) -> i32;
    fn backtrace(array: *mut *mut std::ffi::c_void, size: i32) -> i32;
    fn backtrace_symbols_fd(array: *const *mut std::ffi::c_void, size: i32, fd: i32);
}

/// `struct sigaction` (macOS/BSD layout): an 8-byte handler pointer union,
/// a 4-byte `sigset_t` mask, and a 4-byte flags word.
#[cfg(target_os = "macos")]
#[repr(C)]
struct SigActionC {
    sa_sigaction: usize,
    sa_mask: u32,
    sa_flags: i32,
}

/// `SA_SIGINFO` — deliver the 3-argument handler so we can read `si_addr`.
#[cfg(target_os = "macos")]
const SA_SIGINFO: i32 = 0x0040;
/// Byte offset of `si_addr` within macOS `siginfo_t`
/// (`si_signo,si_errno,si_code,si_pid,si_uid,si_status` = 24 bytes precede it).
#[cfg(target_os = "macos")]
const SIGINFO_SI_ADDR_OFFSET: usize = 24;

/// Byte offset of the `mcontext_t` pointer within macOS `ucontext_t`
/// (`uc_onstack,uc_sigmask,uc_stack,uc_link,uc_mcsize` precede it).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const UCONTEXT_MCONTEXT_OFFSET: usize = 48;
/// Byte offset of `__ss` (the ARM thread state) within macOS `mcontext64`
/// — it follows the 16-byte `__es` (ARM exception state).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const MCONTEXT_SS_OFFSET: usize = 16;
/// Byte offset of `tp_name` (a `const char *`) within `PyTypeObject`.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const PYTYPEOBJECT_TP_NAME_OFFSET: usize = 0x18;

/// Read the C string at `p` (best-effort, capped) for signal-handler
/// diagnostics. Returns a lossy `String`; bails on an obviously-bad pointer
/// so we don't double-fault while already handling a crash.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
unsafe fn read_c_str_lossy(p: *const u8, cap: usize) -> String {
    if (p as usize) < 0x1000 {
        return String::from("<bad ptr>");
    }
    let mut bytes = Vec::new();
    for i in 0..cap {
        let b = unsafe { p.add(i).read() };
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(target_os = "macos")]
extern "C" fn weavepy_segv_backtrace(sig: i32, info: *const u8, ctx: *mut std::ffi::c_void) {
    // `ctx` (the interrupted-thread register file) is only decoded on arm64,
    // where the `mcontext64` layout below applies.
    #[cfg(not(target_arch = "aarch64"))]
    let _ = ctx;
    // The faulting memory address (`si_addr`) is the single most useful clue
    // for a native crash in a dlopen'd extension: a small value (`0x0`, `0x8`,
    // …) is a NULL-based field deref, a huge value a wild pointer. Printing it
    // turns an opaque `PyArray_*` frame into an actionable diagnosis.
    if !info.is_null() {
        let si_addr = unsafe {
            info.add(SIGINFO_SI_ADDR_OFFSET)
                .cast::<usize>()
                .read_unaligned()
        };
        eprintln!("\n=== WEAVEPY signal {sig} faulting address = 0x{si_addr:x} ===");
    }
    // Faulting register file (arm64): `pc` pinpoints the exact instruction and
    // `x0` is usually the receiver of a `Py_TYPE(x)->tp_field` chain. When the
    // crash is a NULL `tp_mro`/`tp_dict`/… deref, `x0` is still the live type
    // pointer, so decoding `x0->tp_name` names the offending type directly.
    #[cfg(target_arch = "aarch64")]
    if !ctx.is_null() {
        unsafe {
            let mctx = ctx
                .cast::<u8>()
                .add(UCONTEXT_MCONTEXT_OFFSET)
                .cast::<*const u8>()
                .read_unaligned();
            if !mctx.is_null() {
                let ss = mctx.add(MCONTEXT_SS_OFFSET);
                let x = |n: usize| ss.add(n * 8).cast::<u64>().read_unaligned();
                let pc = ss.add(256).cast::<u64>().read_unaligned();
                eprintln!(
                    "=== registers: pc=0x{pc:x} x0=0x{:x} x1=0x{:x} x8=0x{:x} x19=0x{:x} x20=0x{:x} ===",
                    x(0), x(1), x(8), x(19), x(20)
                );
                // Heuristic: for a `tp_*` NULL-field crash the type pointer is
                // in x0 (and often mirrored in x19/x20). Decode each as a
                // candidate `PyTypeObject*` and print its `tp_name`.
                for (reg, val) in [("x0", x(0)), ("x19", x(19)), ("x20", x(20))] {
                    let name_pp = (val as usize + PYTYPEOBJECT_TP_NAME_OFFSET) as *const *const u8;
                    if (val as usize) > 0x1000 {
                        let name = read_c_str_lossy(name_pp.read(), 64);
                        eprintln!("===   {reg} as PyTypeObject* -> tp_name = {name:?} ===");
                    }
                }
            }
        }
    }
    // Native (dladdr-based) backtrace first: it resolves frames inside a
    // dlopen'd `.so` (e.g. a Cython extension's static helpers) to their
    // real `module + symbol + offset`, which Rust's `std::backtrace`
    // mis-attributes to the nearest exported libsystem symbol.
    let mut frames: [*mut std::ffi::c_void; 96] = [std::ptr::null_mut(); 96];
    let n = unsafe { backtrace(frames.as_mut_ptr(), 96) };
    eprintln!("=== WEAVEPY signal {sig} native backtrace ===");
    unsafe { backtrace_symbols_fd(frames.as_ptr(), n, 2) };
    eprintln!("=== end native backtrace ===");
    let bt = std::backtrace::Backtrace::force_capture();
    eprintln!("=== WEAVEPY signal {sig} rust backtrace ===\n{bt}\n=== end backtrace ===");
    unsafe {
        signal(sig, 0);
    }
    std::process::abort();
}

/// Run the WeavePy CLI against this process's real argv and
/// environment, returning the exit code. This is the entire `weavepy`
/// binary: the bin target's `main` (POSIX) and the `python314` DLL's
/// `weavepy_main` export (Windows) are both one-line calls into here.
pub fn cli_main() -> i32 {
    #[cfg(target_os = "macos")]
    if std::env::var_os("WEAVEPY_SEGV_BT").is_some() {
        // `SA_SIGINFO` so the handler receives `siginfo_t` and can report the
        // faulting address; `signal()` alone would only pass the signal number.
        let act = SigActionC {
            sa_sigaction: weavepy_segv_backtrace as *const () as usize,
            sa_mask: 0,
            sa_flags: SA_SIGINFO,
        };
        unsafe {
            sigaction(11, &raw const act, std::ptr::null_mut()); // SIGSEGV
            sigaction(10, &raw const act, std::ptr::null_mut()); // SIGBUS
        }
    }
    // Undo Rust's pre-`main` `sanitize_standard_fds` (which re-opens any closed
    // std fd onto `/dev/null`) so an inherited-closed stdin/stdout/stderr stays
    // closed, matching CPython (`test_posix.test_close_file`). Must run before
    // any descriptor work.
    weavepy::vm::proc_init::restore_initial_std_fds();
    memory::install();
    run_on_large_stack(main_dispatch)
}

/// [`cli_main`] with an explicit argv (element 0 is the program name),
/// for the `Py_Main` / `Py_BytesMain` embedding entry points exported
/// by `weavepy-pylib`. The override replaces what `os_args_bridged()`
/// would have read from the process for the duration of the run;
/// undecodable bytes should already be PEP 383-bridged by the caller
/// (`weavepy::vm::os_str_bridged`-style) before they get here.
pub fn cli_main_with_args(args: Vec<String>) -> i32 {
    *ARGV_OVERRIDE.lock().expect("argv override lock") = Some(args);
    cli_main()
}

/// Explicit-argv override for [`cli_main_with_args`]. A process-global
/// (not a thread-local) because `run_on_large_stack` moves execution
/// onto the dedicated `weavepy-main` thread.
static ARGV_OVERRIDE: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);

/// The CLI's argv: the [`ARGV_OVERRIDE`] if an embedding entry point
/// installed one, else the process argv through the PEP 383 bridge.
/// The override is read non-destructively — `main_dispatch` and
/// `real_main` both consult argv, and they must agree.
fn bridged_args() -> Vec<String> {
    if let Some(args) = ARGV_OVERRIDE.lock().expect("argv override lock").as_ref() {
        return args.clone();
    }
    weavepy::vm::os_args_bridged()
}

/// WeavePy evaluates Python by recursive descent, so Python call depth
/// maps onto native (Rust) stack depth (see `crates/weavepy-vm/src/
/// recursion.rs`). Run the whole interpreter on a thread with a large
/// stack reserve so that `sys.setrecursionlimit` — enforced by the VM's
/// recursion guard (RFC 0037) — is what bounds recursion, rather than
/// the fixed OS main-thread stack (8 MiB on Linux/macOS). This makes the
/// behaviour uniform across platforms *and* build profiles: debug builds
/// have much larger per-activation stack frames than release, so without
/// this a default `setrecursionlimit(1000)` would overflow the native
/// stack in debug before the guard could fire. The reserve is committed
/// lazily by the OS, so it costs address space, not memory.
fn run_on_large_stack(entry: fn() -> i32) -> i32 {
    const STACK_BYTES: usize = 1024 * 1024 * 1024; // 1 GiB reserve

    // The interpreter runs on the spawned `weavepy-main` thread, not the
    // process's initial OS thread (which only parks in `join()` below).
    // Block the asynchronous, process-directed signals (SIGINT, SIGALRM,
    // …) on this initial thread *before* spawning so a signal racing in
    // during startup can't be stolen by the soon-to-be-parked thread —
    // where it would merely trip the pending flag while the VM thread's
    // blocking syscall never gets EINTR (CPython's test_io SignalsTest
    // would then hang forever). The VM thread re-enables them for itself
    // first thing, making it the sole, deterministic delivery target.
    weavepy::vm::stdlib::signal_mod::block_async_signals_current_thread();

    let vm_entry = move || -> i32 {
        // Opt-in (`WEAVEPY_CRASH_BT`): register the native crash handler +
        // per-thread sigaltstack on the VM thread itself so a stack-overflow
        // SIGSEGV can be caught and reported (no-op stub on Windows).
        if std::env::var_os("WEAVEPY_CRASH_BT").is_some() {
            extern "C" {
                fn weavepy_install_crash_handler();
            }
            unsafe { weavepy_install_crash_handler() };
        }
        weavepy::vm::stdlib::signal_mod::unblock_async_signals_current_thread();
        // Arm SIGINT -> KeyboardInterrupt at startup (CPython does this during
        // interpreter init), so even scripts that never `import signal` raise
        // KeyboardInterrupt on ^C instead of being killed by the kernel default.
        weavepy::vm::stdlib::signal_mod::install_startup_dispositions();
        // Snapshot the OS-thread count *now* — on the VM thread, before any
        // user code can spawn `threading` workers or raw pthreads — so that a
        // later `os.fork()` can tell "single-threaded" (no warning) from
        // "multi-threaded" (CPython's fork `DeprecationWarning`). WeavePy runs
        // the interpreter off the parked process-initial thread, so the
        // quiescent process already has >1 OS thread; this baseline is what the
        // fork-warning check measures additional threads against.
        weavepy::vm::stdlib::os_process::capture_thread_baseline();
        pcprof::start();
        #[cfg(all(feature = "alloc-profile", target_os = "macos"))]
        alloc_profile::start();
        let code = entry();
        pcprof::finish();
        #[cfg(all(feature = "alloc-profile", target_os = "macos"))]
        alloc_profile::finish();
        code
    };

    match std::thread::Builder::new()
        .name("weavepy-main".to_owned())
        .stack_size(STACK_BYTES)
        .spawn(vm_entry)
    {
        // (`Py_Main` after `Py_Initialize`: this thread holds the GIL, which
        // the program needs.)
        Ok(handle) => weavepy::vm::gil::allow_threads_then(|| handle.join()).unwrap_or(1),
        // Extremely unlikely, but if the OS refuses the thread, fall back
        // to running on the current thread — restore signal delivery here
        // first since we blocked it above.
        Err(_) => {
            weavepy::vm::stdlib::signal_mod::unblock_async_signals_current_thread();
            weavepy::vm::stdlib::signal_mod::install_startup_dispositions();
            weavepy::vm::stdlib::os_process::capture_thread_baseline();
            entry()
        }
    }
}

fn main_dispatch() -> i32 {
    init_tracing();

    // `env::args()` panics on non-UTF-8 argv (bpo-35883's exact repro);
    // decode PEP 383-style instead, carrying undecodable bytes in the
    // PUA bridge window that `Interpreter::set_argv` maps back to
    // lone surrogates (RFC 0050).
    let raw: Vec<String> = bridged_args();

    // Multiprocessing spawn-child entry point. The parent passes
    // `--multiprocessing-fork` and an optional payload fd via
    // `WEAVEPY_MP_PAYLOAD_FD`; we hand off to
    // `multiprocessing._run_spawn_child()` which reads the pickled
    // task off the inherited fd and runs it.
    if raw.iter().any(|a| a == "--multiprocessing-fork") {
        return run_multiprocessing_child(&raw);
    }

    // Bare subcommand dispatch (e.g. `weavepy regrtest ...`) — must
    // run before clap, which would try to interpret the subcommand as
    // a positional `script` and trip on unknown flags after it.
    if raw.len() >= 2 && SUBCOMMANDS.contains(&raw[1].as_str()) {
        let sub = raw[1].clone();
        let rest: Vec<String> = std::iter::once(format!("weavepy {sub}"))
            .chain(raw.into_iter().skip(2))
            .collect();
        return match sub.as_str() {
            "regrtest" => match regrtest_cmd::run(rest) {
                Ok(code) => code,
                Err(err) => {
                    let mut stderr = io::stderr().lock();
                    let _ = writeln!(stderr, "weavepy regrtest: {err:#}");
                    1
                }
            },
            _ => unreachable!(),
        };
    }

    match real_main() {
        Ok(code) => code,
        Err(err) => {
            if err.to_string() != DIAGNOSTIC_SENTINEL {
                let mut stderr = io::stderr().lock();
                let _ = writeln!(stderr, "weavepy: {err:#}");
            }
            1
        }
    }
}

/// Split argv at the first `-c CMD` / `-m MODULE` / `script` / `-` / `--`
/// boundary so flags meant for the child program don't get re-parsed by
/// clap. Returns `(weavepy_args, mode, child_args)`.
///
/// `mode` is one of:
/// - `Some(("c", "<cmd>"))` — `-c CMD` was found.
/// - `Some(("m", "<mod>"))` — `-m MOD` was found.
/// - `Some(("s", "<path>"))` — a positional script was found.
/// - `Some(("-", ""))`     — `-` (stdin) was found.
/// - `None`                — interactive mode (no boundary).
fn split_argv(raw: Vec<String>) -> (Vec<String>, Option<(&'static str, String)>, Vec<String>) {
    let mut wp: Vec<String> = Vec::with_capacity(raw.len());
    let mut iter = raw.into_iter();
    if let Some(prog) = iter.next() {
        wp.push(prog);
    }
    while let Some(arg) = iter.next() {
        if arg == "--" {
            return (wp, None, iter.collect());
        }
        if arg == "-c" {
            let Some(cmd) = iter.next() else {
                argument_expected_error('c');
            };
            let rest: Vec<String> = iter.collect();
            return (wp, Some(("c", cmd)), rest);
        }
        if arg == "-m" {
            let Some(m) = iter.next() else {
                argument_expected_error('m');
            };
            let rest: Vec<String> = iter.collect();
            return (wp, Some(("m", m)), rest);
        }
        if arg.starts_with("-c") && arg.len() > 2 {
            let cmd = arg[2..].to_owned();
            let rest: Vec<String> = iter.collect();
            return (wp, Some(("c", cmd)), rest);
        }
        if arg.starts_with("-m") && arg.len() > 2 {
            let m = arg[2..].to_owned();
            let rest: Vec<String> = iter.collect();
            return (wp, Some(("m", m)), rest);
        }
        // Attached `-Xkey[=value]` / `-Wfilter` (CPython's own spelling —
        // `test_subprocess.test_encoding_warning` spawns `-Xwarn_default_encoding`):
        // normalise to the separate `-X key` form clap parses, so the option
        // reaches `sys._xoptions` / `sys.warnoptions`.
        if let Some(rest) = arg.strip_prefix("-X").filter(|r| !r.is_empty()) {
            wp.push("-X".to_owned());
            wp.push(rest.to_owned());
            continue;
        }
        if let Some(rest) = arg.strip_prefix("-W").filter(|r| !r.is_empty()) {
            wp.push("-W".to_owned());
            wp.push(rest.to_owned());
            continue;
        }
        // Clustered single-letter options where `-c`/`-m` follows some boolean
        // flags, e.g. `-uc CMD` == `-u -c CMD` and `-uIcCMD` == `-u -I -c CMD`
        // (CPython accepts this; `test_subprocess` spawns children as `-uc`).
        // The `c`/`m` consumes the rest of the cluster as its value, else the
        // next argv element.
        if arg.starts_with('-') && !arg.starts_with("--") && arg.len() > 2 {
            let body: Vec<char> = arg[1..].chars().collect();
            if let Some(pos) = body.iter().position(|&c| c == 'c' || c == 'm') {
                const BOOL_SHORT: &[char] = &[
                    'O', 'b', 'B', 'd', 'E', 'i', 'I', 'R', 'S', 's', 'q', 'P', 'u', 'v', 'x',
                ];
                if body[..pos].iter().all(|c| BOOL_SHORT.contains(c)) {
                    for &c in &body[..pos] {
                        wp.push(format!("-{c}"));
                    }
                    let kind = if body[pos] == 'c' { "c" } else { "m" };
                    let after: String = body[pos + 1..].iter().collect();
                    let value = if after.is_empty() {
                        iter.next()
                            .unwrap_or_else(|| argument_expected_error(body[pos]))
                    } else {
                        after
                    };
                    let rest: Vec<String> = iter.collect();
                    return (wp, Some((kind, value)), rest);
                }
            }
        }
        if arg == "-" {
            let rest: Vec<String> = iter.collect();
            return (wp, Some(("-", String::new())), rest);
        }
        // Value-taking flags: consume the following arg too, so it
        // isn't mistaken for the positional script (`-X opt script.py`).
        if arg == "-X" || arg == "-W" || arg == "--check-hash-based-pycs" {
            wp.push(arg);
            if let Some(value) = iter.next() {
                wp.push(value);
            }
            continue;
        }
        if !arg.starts_with('-') {
            // Positional script.
            let rest: Vec<String> = iter.collect();
            return (wp, Some(("s", arg)), rest);
        }
        wp.push(arg);
    }
    (wp, None, Vec::new())
}

fn real_main() -> Result<i32> {
    let raw: Vec<String> = bridged_args();
    let (wp_argv, mode, child_argv) = split_argv(raw);
    // Re-parse the WeavePy-only slice with clap.
    let mut cli = Cli::parse_from(wp_argv);
    // Stuff `mode` back into the parsed Cli so the rest of real_main
    // sees a consistent view.
    match &mode {
        // 3.14 (gh-103998): the command is dedented like
        // `textwrap.dedent` before it is compiled.
        Some(("c", cmd)) => cli.command = Some(dedent_command(&decode_command_arg(cmd))),
        Some(("m", m)) => cli.module = Some(m.clone()),
        // A script path may carry PEP 383-escaped bytes (PUA-bridged by
        // `os_args_bridged`); recover the OS-level bytes so the file
        // actually opens (RFC 0050).
        Some(("s", path)) => cli.script = Some(bridged_arg_to_pathbuf(path)),
        Some(("-", _)) => cli.script = Some(PathBuf::from("-")),
        _ => {}
    }
    cli.args = child_argv;

    if cli.help {
        print!("{HELP_BODY}");
        return Ok(0);
    }
    if cli.help_env {
        print!("{HELP_ENV}");
        return Ok(0);
    }
    if cli.help_xoptions {
        print!("{HELP_XOPTIONS}");
        return Ok(0);
    }
    if cli.version {
        // PyPy-style: lead with the CPython version the interpreter
        // implements (tooling — pyenv, tox, CI matrices, weavepy-dist's
        // `version` leg — parses `python -V` for `Python X.Y.Z`), then
        // identify the implementation.
        let (maj, min, mic) = weavepy_vm::stdlib::sys::PY_VERSION;
        println!("Python {maj}.{min}.{mic} (WeavePy {VERSION})");
        return Ok(0);
    }

    let env = if cli.isolated || cli.ignore_env {
        EnvOverrides::ignored()
    } else {
        EnvOverrides::from_env()
    };

    let mut flags = build_flags(&cli, &env);

    // `PYTHONMALLOCSTATS`: allocator report on stderr at exit.
    if !(cli.isolated || cli.ignore_env)
        && env::var_os("PYTHONMALLOCSTATS").is_some_and(|v| !v.is_empty())
    {
        weavepy::vm::malloc_stats::install_exit_report();
    }

    // getpath honours `PYTHONHOME` unconditionally: a home without a
    // stdlib leaves `import encodings` nothing to find, and CPython dies
    // in `init_fs_encoding` after dumping the path configuration
    // (gh-151253; test_cmd_line.test_dump_path_config). WeavePy's tree
    // resolver would otherwise fall through to its cache and silently
    // ignore the misconfiguration.
    if !(cli.isolated || cli.ignore_env) {
        if let Some(home) = env::var_os("PYTHONHOME").filter(|h| !h.is_empty()) {
            let home = home.to_string_lossy().into_owned();
            let sep = if cfg!(windows) { ';' } else { ':' };
            let prefix = home.split_once(sep).map_or(home.as_str(), |(p, _)| p);
            if !prefix.is_empty()
                && !weavepy::vm::stdlib_tree::is_home_prefix(Path::new(prefix))
                && env::var_os("WEAVEPYHOME").is_none()
            {
                dump_path_config_and_die(&cli, &env, &home, prefix);
            }
        }
    }

    // Compose pythonpath from env (when honoured) plus -X variants.
    let mut extra_path: Vec<PathBuf> = env
        .pythonpath
        .iter()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();

    // `WEAVEPY_CPYTHON_LIB` points at an external stdlib `Lib` directory
    // (the vendored CPython tree). Like a real interpreter that finds its
    // stdlib relative to the executable, this is part of the *default*
    // module search path: it is honoured even under `-I`/`-E` (it is not a
    // `PYTHON*` variable, so isolation does not strip it) so child
    // interpreters spawned via `sys.executable` — e.g. `assert_python_ok`,
    // `multiprocessing` spawn, `subprocess` re-execs — can still import the
    // stdlib and the `test` package. Unset in normal use, so this is a
    // no-op outside the conformance harness.
    if let Some(lib) = env::var_os("WEAVEPY_CPYTHON_LIB") {
        for part in env::split_paths(&lib) {
            if !part.as_os_str().is_empty() {
                flags.library_paths.push(part);
            }
        }
    }

    // getpath's `._pth` layout override (RFC 0062 WS5): a `<exe>._pth`
    // file next to the binary pins `sys.path` to exactly its entries
    // and locks the interpreter down (no PYTHONPATH, no script-dir
    // prepend, no site unless the file says `import site`) — CPython's
    // embeddable-distribution mechanism, honoured on every platform.
    if let Some((entries, import_site)) = read_pth_file() {
        flags.pth_paths = Some(entries);
        if !import_site {
            flags.no_site = true;
        }
        flags.safe_path = true;
        flags.no_user_site = true;
        extra_path.clear();
        flags.library_paths.clear();
    }

    if let Some(source) = cli.command.clone() {
        let mut argv = vec!["-c".to_owned()];
        argv.extend(cli.args.iter().cloned());
        // CPython's `-c` puts the *empty string* at `sys.path[0]` (an
        // '' entry means "current directory, resolved at import time"),
        // not a materialized cwd path —
        // `test_cmd_line_script.test_issue8202_dash_c_file_ignored`.
        let opts = RunOptions::new("<string>")
            .with_argv(argv)
            .with_extra_path(extra_path.drain(..))
            .with_script_dir("")
            .with_flags(flags.clone());
        // `-i` is handled inside `run_source_with_options`, which drops
        // into a namespace-sharing REPL after the program body.
        run_source_with_options(&source, &opts)?;
        return Ok(0);
    }

    if let Some(module) = cli.module.clone() {
        let extra = cli.args.clone();
        run_module(&module, extra, &flags, &extra_path)?;
        return Ok(0);
    }

    let script = cli.script.clone();
    let trailing = cli.args.clone();
    match script.as_deref() {
        Some(path) if path.as_os_str() == "-" => {
            run_stdin(trailing.clone(), &flags, &extra_path)?;
            Ok(0)
        }
        Some(path) => {
            run_path(path, trailing.clone(), &flags, &extra_path)?;
            Ok(0)
        }
        None => {
            // No script. CPython enters the REPL only when stdin is a
            // tty (or `-i` forces it); a piped stdin is read to EOF and
            // run as a program named `<stdin>` (`pymain_run_stdin` —
            // no banner, no `>>>` prompts, plain tracebacks).
            let stdin_is_tty = std::io::IsTerminal::is_terminal(&io::stdin());
            if stdin_is_tty || flags.inspect {
                flags.inspect = true;
                run_repl(flags, env.startup.as_deref(), trailing)?;
            } else {
                run_stdin(trailing, &flags, &extra_path)?;
            }
            Ok(0)
        }
    }
}

/// CPython's `pymain_err_print` for an option missing its argument:
/// diagnostics + usage line on stderr, exit status 2.
fn argument_expected_error(opt: char) -> ! {
    eprintln!("Argument expected for the -{opt} option");
    eprintln!("usage: weavepy [option] ... [-c cmd | -m mod | file | -] [arg] ...");
    eprintln!("Try `weavepy -h' for more information.");
    weavepy::vm::vm_singletons::exit_process(2);
}

/// A startup configuration error CPython reports through
/// `Py_ExitStatusException`: `Fatal Python error: <where>: <msg>`, exit 1.
fn config_fatal_error(whence: &str, msg: &str) -> ! {
    eprintln!("Fatal Python error: {whence}: {msg}");
    weavepy::vm::vm_singletons::exit_process(1);
}

/// The value of the last `-X name[=value]` occurrence: `None` when the
/// option wasn't given, `Some(None)` for the bare form, `Some(Some(v))`
/// for `-X name=v`.
fn xoption_value<'a>(xoptions: &'a [String], name: &str) -> Option<Option<&'a str>> {
    xoptions.iter().rev().find_map(|x| {
        if x == name {
            Some(None)
        } else {
            x.strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('='))
                .map(Some)
        }
    })
}

/// Parse + validate the PEP 0467 digit cap (`0` or `>= 640`), exiting
/// with CPython's `config_init_int_max_str_digits` fatal error otherwise.
fn parse_int_max_str_digits(value: &str, source: &str) -> i64 {
    match value.parse::<i64>() {
        Ok(n) if n == 0 || n >= 640 => n,
        _ => config_fatal_error(
            "config_init_int_max_str_digits",
            &format!("{source}: invalid limit; must be >= 640 or 0 for unlimited."),
        ),
    }
}

/// Locate and parse the `._pth` file governing this executable
/// (CPython getpath: `<exe>._pth`, plus the `<stem>._pth` spelling on
/// Windows). Returns the absolutized `sys.path` entries and whether an
/// `import site` line re-enables site processing. Comment lines start
/// with `#`; other `import` lines are recognised but only `site` has
/// an effect (matching getpath, which special-cases exactly that).
fn read_pth_file() -> Option<(Vec<String>, bool)> {
    let exe = std::env::current_exe().ok()?;
    let mut with_suffix = exe.as_os_str().to_owned();
    with_suffix.push("._pth");
    let mut candidates = vec![PathBuf::from(with_suffix)];
    if cfg!(windows) {
        candidates.push(exe.with_extension("_pth"));
    }
    let pth = candidates.into_iter().find(|p| p.is_file())?;
    let contents = std::fs::read_to_string(&pth).ok()?;
    let exe_dir = exe.parent()?;
    let mut entries = Vec::new();
    let mut import_site = false;
    for line in contents.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("import ") {
            if rest.split(',').any(|m| m.trim() == "site") {
                import_site = true;
            }
            continue;
        }
        entries.push(
            lexical_abspath(&exe_dir.join(line))
                .to_string_lossy()
                .into_owned(),
        );
    }
    Some((entries, import_site))
}

/// `os.path.abspath` without touching the filesystem: make absolute
/// against the cwd, then collapse `.` and `..` components lexically
/// (symlinks are *not* resolved — the ._pth expectations are computed
/// with `abspath`, which is purely lexical too).
fn lexical_abspath(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        env::current_dir().map_or_else(|_| p.to_path_buf(), |cwd| cwd.join(p))
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            // The joined input is always absolute, so a failed pop can
            // only mean we're at the root — where `/..` collapses to
            // `/`, exactly like `os.path.normpath`.
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Compose the runtime [`InterpreterFlags`] from the CLI table and
/// the environment overrides. `-I` is the trump card.
fn build_flags(cli: &Cli, env: &EnvOverrides) -> InterpreterFlags {
    let isolated = cli.isolated;
    let ignore_env = cli.ignore_env || isolated;
    // Pin the per-process str/bytes hash salt before the interpreter
    // hashes anything (PEP 456 / `PYTHONHASHSEED`). `-R` re-enables
    // randomization, which is also the default when the var is unset.
    if !cli.hash_randomization {
        if let Some(seed) = env.hash_seed {
            weavepy::vm::object::set_hash_seed(seed);
        }
    }
    // `-X importtime` / `PYTHONPROFILEIMPORTTIME` (RFC 0077 WS7): per-load
    // timing lines on stderr, printed by the import walk itself.
    // 3.14 (`config_init_import_time`): the value is 1 (default) or 2
    // (also report cached hits); anything else is a fatal config error.
    // The env var is read first so `-X importtime` can override it.
    {
        let mut level: u8 = 0;
        if let Some(env) = std::env::var_os("PYTHONPROFILEIMPORTTIME").filter(|v| !v.is_empty()) {
            let env = env.to_string_lossy();
            level = match env.trim().parse::<i64>() {
                Ok(n) if (0..=2).contains(&n) => n as u8,
                Ok(_) => config_fatal_error(
                    "config_init_import_time",
                    "PYTHONPROFILEIMPORTTIME: numeric values other than 1 and 2 are reserved for future use.",
                ),
                Err(_) => 1,
            };
        }
        if let Some(x) = xoption_value(&cli.xoptions, "importtime") {
            level = match x {
                None | Some("") => 1,
                Some(v) => match v.parse::<i64>() {
                    Ok(n) if (0..=2).contains(&n) => n as u8,
                    Ok(_) => config_fatal_error(
                        "config_init_import_time",
                        "-X importtime: values other than 1 and 2 are reserved for future use.",
                    ),
                    Err(_) => 1,
                },
            };
        }
        weavepy::vm::import_time::set_level(level);
    }
    // `-X pycache_prefix[=PATH]` beats `PYTHONPYCACHEPREFIX` even when
    // given bare / with an empty value (which unsets the env prefix).
    let pycache_prefix = match xoption_value(&cli.xoptions, "pycache_prefix") {
        Some(v) => v.filter(|p| !p.is_empty()).map(str::to_owned),
        None => env.pycache_prefix.clone(),
    };
    let int_max_str_digits = match xoption_value(&cli.xoptions, "int_max_str_digits") {
        Some(Some(v)) => Some(parse_int_max_str_digits(v, "-X int_max_str_digits")),
        Some(None) => config_fatal_error(
            "config_init_int_max_str_digits",
            "-X int_max_str_digits: invalid limit; must be >= 640 or 0 for unlimited.",
        ),
        None => env
            .int_max_str_digits
            .as_deref()
            .map(|v| parse_int_max_str_digits(v, "PYTHONINTMAXSTRDIGITS")),
    };
    // `-X cpu_count=N|default` / `PYTHON_CPU_COUNT` (gh-109595).
    let cpu_count_raw = match xoption_value(&cli.xoptions, "cpu_count") {
        Some(Some(v)) => Some(v.to_owned()),
        Some(None) => config_fatal_error(
            "config_init_cpu_count",
            "-X cpu_count=n option: n is missing or invalid",
        ),
        None => env.cpu_count.clone(),
    };
    let cpu_count = cpu_count_raw.and_then(|raw| {
        if raw == "default" {
            None
        } else {
            match raw.parse::<i64>() {
                Ok(n) if n >= 1 => Some(n),
                _ => config_fatal_error(
                    "config_init_cpu_count",
                    "-X cpu_count=n option: n is missing or invalid",
                ),
            }
        }
    });
    // `-X gil` / `PYTHON_GIL` (PEP 703 / RFC 0076 WS11): "0" starts
    // the experimental free-threaded mode, "1" keeps the GIL. The
    // xoption beats the env var; `PYTHON_GIL=0` from the environment
    // additionally *forces* the mode (a non-declaring extension import
    // warns but does not re-enable the GIL).
    let gil_from_xoption = xoption_value(&cli.xoptions, "gil").is_some();
    let gil_raw = match xoption_value(&cli.xoptions, "gil") {
        Some(v) => v.map(str::to_owned),
        None => env.gil.clone(),
    };
    let gil = match gil_raw.as_deref() {
        None => None,
        Some("0") => Some(0u8),
        Some("1") => Some(1u8),
        Some(_) => config_fatal_error(
            "config_read_gil",
            "PYTHON_GIL / -X gil must be \"0\" or \"1\"",
        ),
    };
    let gil_forced_by_env = gil == Some(0) && !gil_from_xoption;
    // `-X tracemalloc[=NFRAME]` beats `PYTHONTRACEMALLOC` (CPython
    // `config_init_tracemalloc`): a parse failure or negative value is a
    // startup fatal error; `0` means disabled; a value beyond
    // `_tracemalloc`'s MAX_NFRAME fails at init with the module's own
    // ValueError text (`test_tracemalloc.TestCommandLine`).
    let tracemalloc_nframe = match xoption_value(&cli.xoptions, "tracemalloc") {
        Some(Some(v)) => match v.parse::<i64>() {
            Ok(n) if n >= 0 => Some(n),
            _ => config_fatal_error(
                "config_init_tracemalloc",
                "-X tracemalloc=NFRAME: invalid number of frames",
            ),
        },
        // Bare `-X tracemalloc` behaves as `-X tracemalloc=1`.
        Some(None) => Some(1),
        None => env.tracemalloc.as_deref().map(|v| match v.parse::<i64>() {
            Ok(n) if n >= 0 => n,
            _ => config_fatal_error(
                "config_init_tracemalloc",
                "PYTHONTRACEMALLOC: invalid number of frames",
            ),
        }),
    };
    let tracemalloc = match tracemalloc_nframe {
        None | Some(0) => 0u32,
        Some(n) if n > 65535 => {
            // CPython surfaces `_PyTraceMalloc_Start`'s ValueError during
            // interpreter init.
            eprintln!("ValueError: the number of frames must be in range [1; 65535]");
            weavepy::vm::vm_singletons::exit_process(1);
        }
        Some(n) => n as u32,
    };
    let mut xoptions = cli.xoptions.clone();
    // `PYTHONDEVMODE` behaves like `-X dev` for `sys.flags.dev_mode`
    // (though CPython does *not* mirror it into `sys._xoptions`; the
    // duplicate key is harmless for our flag computation).
    if env.dev_mode && xoption_value(&xoptions, "dev").is_none() {
        xoptions.push("dev".to_owned());
    }
    InterpreterFlags {
        optimize: cli.optimize.max(env.optimize),
        dont_write_bytecode: cli.no_bytecode_write || env.dont_write_bytecode,
        inspect: cli.inspect_after || env.inspect,
        verbose: cli.verbose.max(env.verbose),
        no_site: cli.no_site,
        no_user_site: cli.no_user_site || env.no_user_site || isolated,
        ignore_environment: ignore_env,
        isolated,
        quiet: cli.quiet,
        unbuffered: cli.unbuffered || env.unbuffered,
        skip_first_line: cli.skip_first_line,
        bytes_warning: cli.bytes_warning,
        safe_path: cli.safe_path || env.safe_path || isolated,
        debug: cli.parser_debug.max(env.debug),
        xoptions,
        warning_filters: {
            let mut v = env.warning_filters.clone();
            v.extend(cli.warnings.iter().cloned());
            // `config_init_warnoptions`: `-b` / `-bb` append a BytesWarning
            // filter after the `-W` options so it takes precedence
            // (test_regrtest.test_add_python_opts checks
            // `['error', 'error::BytesWarning']` for `-W error -bb`).
            match cli.bytes_warning {
                0 => {}
                1 => v.push("default::BytesWarning".to_owned()),
                _ => v.push("error::BytesWarning".to_owned()),
            }
            v
        },
        // `-R` re-enables randomization, trumping a fixed seed from
        // `PYTHONHASHSEED`.
        hash_seed: if cli.hash_randomization {
            None
        } else {
            env.hash_seed
        },
        // Filled in by the `._pth` probe in `main` (RFC 0062 WS5).
        pth_paths: None,
        library_paths: Vec::new(),
        io_encoding: env.io_encoding.clone(),
        io_errors: env.io_errors.clone(),
        utf8_mode: env.utf8_mode,
        pycache_prefix,
        int_max_str_digits,
        cpu_count,
        tracemalloc,
        // `-X faulthandler` beats `PYTHONFAULTHANDLER` only in the sense
        // that either one turns it on (CPython `config_init_faulthandler`;
        // there is no "off" spelling).
        faulthandler: env.faulthandler || xoption_value(&cli.xoptions, "faulthandler").is_some(),
        gil,
        gil_forced_by_env,
    }
}

/// Subset of `PYTHON*` environment overrides we honour. Materialised
/// once per CLI invocation so each call site reads from a consistent
/// snapshot (env vars don't mutate mid-run).
#[derive(Debug, Default, Clone)]
struct EnvOverrides {
    pythonpath: Vec<String>,
    startup: Option<PathBuf>,
    optimize: u8,
    dont_write_bytecode: bool,
    inspect: bool,
    unbuffered: bool,
    verbose: u8,
    debug: u8,
    dev_mode: bool,
    no_user_site: bool,
    safe_path: bool,
    /// `PYTHONPYCACHEPREFIX` (PEP 552), losing to `-X pycache_prefix`.
    pycache_prefix: Option<String>,
    /// `PYTHONINTMAXSTRDIGITS`, raw (validated during flag composition
    /// so `-X int_max_str_digits` precedence applies first).
    int_max_str_digits: Option<String>,
    /// `PYTHON_CPU_COUNT`, raw (`"default"` or an integer ≥ 1).
    cpu_count: Option<String>,
    /// `PYTHON_GIL`, raw (`"0"` / `"1"`).
    gil: Option<String>,
    /// `PYTHONTRACEMALLOC`, raw (validated during flag composition so
    /// `-X tracemalloc` precedence applies first).
    tracemalloc: Option<String>,
    /// `PYTHONFAULTHANDLER` — any non-empty value enables the
    /// fatal-signal traceback dumper at startup.
    faulthandler: bool,
    warning_filters: Vec<String>,
    hash_seed: Option<u32>,
    /// `PYTHONIOENCODING=encoding[:errors]`, split into its halves. Either
    /// part may be empty (`:errors` sets only the handler).
    io_encoding: Option<String>,
    io_errors: Option<String>,
    /// `PYTHONUTF8=0|1` (PEP 540). `None` when unset/empty; an invalid
    /// value is a startup fatal error (CPython `config_init_utf8_mode`).
    utf8_mode: Option<u8>,
}

impl EnvOverrides {
    fn from_env() -> Self {
        let mut o = Self::default();
        if let Ok(p) = env::var("PYTHONPATH") {
            o.pythonpath = p
                .split(if cfg!(windows) { ';' } else { ':' })
                .map(str::to_owned)
                .collect();
        }
        if let Ok(p) = env::var("PYTHONSTARTUP") {
            if !p.is_empty() {
                o.startup = Some(PathBuf::from(p));
            }
        }
        // CPython treats a `PYTHON*` variable set to the empty string as
        // unset (`config_get_env` / `_Py_GetEnv`); the int-valued ones
        // (`PYTHONOPTIMIZE`/`PYTHONVERBOSE`/`PYTHONDEBUG`) parse as an
        // integer with any non-numeric value meaning 1
        // (`test_cmd_line.test_sys_flags_set`).
        let nonempty = |name: &str| env::var(name).ok().filter(|v| !v.is_empty());
        let env_int = |name: &str| nonempty(name).map(|v| v.parse::<u8>().unwrap_or(1));
        if let Some(n) = env_int("PYTHONOPTIMIZE") {
            o.optimize = n;
        }
        o.dont_write_bytecode = nonempty("PYTHONDONTWRITEBYTECODE").is_some();
        o.inspect = nonempty("PYTHONINSPECT").is_some();
        o.unbuffered = nonempty("PYTHONUNBUFFERED").is_some();
        o.verbose = env_int("PYTHONVERBOSE").unwrap_or(0);
        // Unlike OPTIMIZE/VERBOSE, `PYTHONDEBUG` is a plain boolean env
        // in CPython (`config_get_env`, not the int-parsing variant):
        // any non-empty value — including "2" — means 1.
        o.debug = u8::from(nonempty("PYTHONDEBUG").is_some());
        o.dev_mode = nonempty("PYTHONDEVMODE").is_some();
        o.no_user_site = nonempty("PYTHONNOUSERSITE").is_some();
        o.safe_path = nonempty("PYTHONSAFEPATH").is_some();
        o.pycache_prefix = nonempty("PYTHONPYCACHEPREFIX");
        o.int_max_str_digits = nonempty("PYTHONINTMAXSTRDIGITS");
        o.cpu_count = nonempty("PYTHON_CPU_COUNT");
        o.gil = nonempty("PYTHON_GIL");
        o.tracemalloc = nonempty("PYTHONTRACEMALLOC");
        o.faulthandler = nonempty("PYTHONFAULTHANDLER").is_some();
        if let Ok(w) = env::var("PYTHONWARNINGS") {
            o.warning_filters = w.split(',').map(str::to_owned).collect();
        }
        if let Ok(seed) = env::var("PYTHONHASHSEED") {
            if seed == "0" {
                o.hash_seed = Some(0);
            } else if let Ok(n) = seed.parse::<u32>() {
                o.hash_seed = Some(n);
            }
        }
        // `PYTHONIOENCODING=encoding[:errors]` (CPython): the first `:`
        // splits the codec from the error handler; either side may be
        // empty (`utf-8`, `:strict`, `ascii:backslashreplace`).
        if let Ok(spec) = env::var("PYTHONIOENCODING") {
            let (enc, errs) = match spec.split_once(':') {
                Some((e, h)) => (e, Some(h)),
                None => (spec.as_str(), None),
            };
            if !enc.is_empty() {
                o.io_encoding = Some(enc.to_owned());
            }
            if let Some(h) = errs {
                if !h.is_empty() {
                    o.io_errors = Some(h.to_owned());
                }
            }
        }
        // `PYTHONUTF8` (PEP 540): "1" enables UTF-8 mode, "0" disables it,
        // empty means unset; anything else is a startup fatal error
        // (CPython's `config_init_utf8_mode`).
        if let Ok(v) = env::var("PYTHONUTF8") {
            match v.as_str() {
                "" => {}
                "1" => o.utf8_mode = Some(1),
                "0" => o.utf8_mode = Some(0),
                other => {
                    eprintln!(
                        "Fatal Python error: init_utf8_mode: invalid PYTHONUTF8 environment \
                         variable value '{other}'"
                    );
                    weavepy::vm::vm_singletons::exit_process(1);
                }
            }
        }
        o
    }

    fn ignored() -> Self {
        Self::default()
    }
}

/// Materialise the `-c` command text from its (possibly PUA-bridged)
/// argv transport, the way CPython's `pymain_run_command` receives it:
/// - clean text (the overwhelmingly common case) passes through;
/// - undecodable bytes under the `C`/`POSIX` locale decode to their
///   byte values (macOS/BSD `_Py_char2wchar` fallback — `test_cmd_line.
///   test_undecodable_code` expects `ascii("\xff")` to print `'\xff'`);
/// - otherwise the command cannot be represented and startup fails with
///   CPython's "Unable to decode the command from the command line".
fn decode_command_arg(cmd: &str) -> String {
    use weavepy::vm::object::Object;
    match weavepy::vm::argv_str_to_object(cmd) {
        Object::WStr(cps) => {
            let c_locale = ["LC_ALL", "LC_CTYPE", "LANG"]
                .iter()
                .find_map(|v| env::var(v).ok().filter(|s| !s.is_empty()))
                .is_none_or(|loc| loc == "C" || loc == "POSIX");
            if c_locale {
                cps.iter()
                    .map(|&cp| match cp {
                        0xDC80..=0xDCFF => char::from_u32(cp - 0xDC00).unwrap_or('\u{FFFD}'),
                        other => char::from_u32(other).unwrap_or('\u{FFFD}'),
                    })
                    .collect()
            } else {
                eprintln!("Unable to decode the command from the command line:");
                weavepy::vm::vm_singletons::exit_process(1);
            }
        }
        Object::Str(s) => s.to_string(),
        _ => cmd.to_owned(),
    }
}

/// `_Py_DumpPathConfig` followed by the `init_fs_encoding` fatal error
/// CPython emits when `PYTHONHOME` names a directory with no stdlib.
fn dump_path_config_and_die(cli: &Cli, env: &EnvOverrides, home: &str, prefix: &str) -> ! {
    use std::fmt::Write as _;
    let (maj, min, _) = weavepy_vm::stdlib::sys::PY_VERSION;
    let quoted = |s: &str| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"));
    let program = env::args_os()
        .next()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stdlib = format!("{prefix}/lib/python{maj}.{min}");
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Could not find platform independent libraries <prefix>"
    );
    let _ = writeln!(out, "Python path configuration:");
    let _ = writeln!(out, "  PYTHONHOME = {}", quoted(home));
    let _ = writeln!(
        out,
        "  PYTHONPATH = {}",
        if env.pythonpath.is_empty() {
            "(not set)".to_owned()
        } else {
            quoted(&env.pythonpath.join(if cfg!(windows) { ";" } else { ":" }))
        }
    );
    let _ = writeln!(out, "  program name = {}", quoted(&program));
    let _ = writeln!(out, "  isolated = {}", u8::from(cli.isolated));
    let _ = writeln!(
        out,
        "  environment = {}",
        u8::from(!(cli.isolated || cli.ignore_env))
    );
    let _ = writeln!(
        out,
        "  user site = {}",
        u8::from(!(cli.no_user_site || cli.isolated))
    );
    let _ = writeln!(
        out,
        "  safe_path = {}",
        u8::from(cli.safe_path || cli.isolated)
    );
    let _ = writeln!(out, "  import site = {}", u8::from(!cli.no_site));
    let _ = writeln!(out, "  is in build tree = 0");
    let _ = writeln!(out, "  stdlib dir = {}", quoted(&stdlib));
    let _ = writeln!(out, "  sys.path[0] = (not set)");
    let exe = weavepy::vm::stdlib_tree::program_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let _ = writeln!(out, "  sys._base_executable = {}", quoted(&exe));
    let _ = writeln!(out, "  sys.base_prefix = {}", quoted(prefix));
    let _ = writeln!(out, "  sys.base_exec_prefix = {}", quoted(prefix));
    let _ = writeln!(out, "  sys.platlibdir = 'lib'");
    let _ = writeln!(out, "  sys.executable = {}", quoted(&exe));
    let _ = writeln!(out, "  sys.prefix = {}", quoted(prefix));
    let _ = writeln!(out, "  sys.exec_prefix = {}", quoted(prefix));
    let _ = writeln!(out, "  sys.path = [");
    for p in &env.pythonpath {
        let _ = writeln!(out, "    {},", quoted(p));
    }
    let _ = writeln!(out, "    {},", quoted(&format!("{stdlib}/lib-dynload")));
    let _ = writeln!(out, "    {},", quoted(&stdlib));
    let _ = writeln!(out, "  ]");
    let _ = writeln!(
        out,
        "Fatal Python error: init_fs_encoding: failed to get the Python codec of the filesystem encoding"
    );
    let _ = writeln!(out, "Python runtime state: core initialized");
    let _ = writeln!(out, "ModuleNotFoundError: No module named 'encodings'");
    let _ = writeln!(out);
    let _ = writeln!(out, "Current thread 0x{:016x} (most recent call first):", 0);
    let _ = writeln!(out, "  <no Python frame>");
    eprint!("{out}");
    weavepy::vm::vm_singletons::exit_process(1);
}

/// `_PyUnicode_Dedent`: strip the longest common leading whitespace
/// (spaces and tabs only) from every line; whitespace-only lines collapse
/// to a bare newline. Matches `textwrap.dedent`, which is what CPython's
/// `pymain_run_command` applies to `-c` text since 3.14.
fn dedent_command(src: &str) -> String {
    let mut common: Option<&str> = None;
    for line in src.split('\n') {
        let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
        if indent_len == line.len() {
            // Whitespace-only lines never contribute.
            continue;
        }
        let indent = &line[..indent_len];
        common = Some(match common {
            None => indent,
            Some(prev) => {
                let shared = prev
                    .bytes()
                    .zip(indent.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &prev[..shared]
            }
        });
        if common.is_some_and(str::is_empty) {
            return src.to_owned();
        }
    }
    let Some(common) = common.filter(|c| !c.is_empty()) else {
        return src.to_owned();
    };
    let n = common.len();
    let mut out = String::with_capacity(src.len());
    let mut lines = src.split('\n').peekable();
    while let Some(line) = lines.next() {
        let is_last = lines.peek().is_none();
        let all_ws = line.bytes().all(|b| b == b' ' || b == b'\t');
        if all_ws && !is_last {
            // Whitespace-only interior lines become bare newlines.
        } else if all_ws {
            // A trailing whitespace-only fragment (after the final '\n')
            // keeps whatever survives the dedent, like textwrap.dedent.
            out.push_str(line.get(n..).unwrap_or(""));
        } else {
            out.push_str(&line[n..]);
        }
        if !is_last {
            out.push('\n');
        }
    }
    out
}

/// Rebuild a filesystem path from a (possibly PUA-bridged) argv string,
/// recovering the original OS bytes for PEP 383-escaped names.
fn bridged_arg_to_pathbuf(arg: &str) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(
            weavepy::vm::bridged_arg_bytes(arg),
        ))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(arg)
    }
}

/// Escape a string into a Python single-quoted string literal.
fn quote_py_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn run_module(
    name: &str,
    args: Vec<String>,
    flags: &InterpreterFlags,
    extra_path: &[PathBuf],
) -> Result<()> {
    // Every `-m` goes through CPython's own entry point,
    // `runpy._run_module_as_main`: it imports parent packages (so the
    // target's relative imports resolve), redirects a package to its
    // `__main__` submodule, executes the target *in* the current
    // `__main__` namespace (so `-i -m timeit` leaves `Timer` visible to
    // the inspect REPL — `test_cmd_line.test_run_module_bug1764407`),
    // and reports a missing module the way CPython does
    // (`sys.exit("<exe>: Error while finding module specification …")`).
    //
    // `sys.argv[0]` starts as the literal `'-m'` — CPython's config
    // leaves the placeholder in place so code run *during the search*
    // (a parent package's `__init__`) sees it
    // (`test_cmd_line_script.test_issue8202`); `_run_module_as_main`
    // then swaps in the located file path before the target runs.
    let mut argv = vec!["-m".to_owned()];
    argv.extend(args.iter().cloned());
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut bootstrap = String::from("import runpy, sys\n");
    bootstrap.push_str(&format!(
        "runpy._run_module_as_main({})\n",
        quote_py_string(name)
    ));
    let opts = RunOptions::new(format!("<runpy:{name}>"))
        .with_argv(argv)
        .with_extra_path(extra_path.to_vec())
        .with_script_dir(cwd)
        .with_flags(flags.clone());
    run_source_with_options(&bootstrap, &opts)
}

/// Decode a script file's bytes per PEP 263 (BOM + coding cookie,
/// default strict UTF-8). On failure, print CPython's tokenizer-style
/// `SyntaxError` to stderr and exit 1 — like `python bad.py` does.
fn decode_script_source(bytes: &[u8], filename: &str) -> String {
    match weavepy::vm::decode_source_bytes(bytes, filename) {
        Ok(s) => s,
        Err(err) => {
            let msg = match &err {
                weavepy::vm::RuntimeError::PyException(pe) => pe.message(),
                other => other.to_string(),
            };
            // A NUL in the source: CPython reports the line the byte sits
            // on and echoes that line *truncated at the NUL*, with no
            // caret (`test_cmd_line_script.test_syntaxerror_null_bytes`).
            if let Some(pos) = bytes.iter().position(|&b| b == 0) {
                let line_no = bytes[..pos].iter().filter(|&&b| b == b'\n').count() + 1;
                let line_start = bytes[..pos]
                    .iter()
                    .rposition(|&b| b == b'\n')
                    .map_or(0, |i| i + 1);
                let line_text = String::from_utf8_lossy(&bytes[line_start..pos]);
                eprintln!("  File \"{filename}\", line {line_no}");
                let trimmed = line_text.trim_start();
                if !trimmed.is_empty() {
                    eprintln!("    {trimmed}");
                }
                eprintln!("SyntaxError: {msg}");
                weavepy::vm::vm_singletons::exit_process(1);
            }
            eprint!("{}", format_decode_syntax_error(&err, filename, &msg));
            weavepy::vm::vm_singletons::exit_process(1);
        }
    }
}

/// Render a source-decoding `SyntaxError` the way `traceback` prints
/// one (`_format_syntax_error`): the `File "…", line N` header when
/// there's a line number, the offending line with a caret range when
/// there's text, then `SyntaxError: <msg>`.
fn format_decode_syntax_error(
    err: &weavepy::vm::RuntimeError,
    filename: &str,
    msg: &str,
) -> String {
    use std::fmt::Write as _;
    use weavepy::vm::object::Object;
    let mut out = String::new();
    let inst = match err {
        weavepy::vm::RuntimeError::PyException(pe) => match &pe.instance {
            Object::Instance(inst) => Some(inst.clone()),
            _ => None,
        },
        _ => None,
    };
    let attr = |name: &str| -> Option<Object> {
        inst.as_ref()
            .and_then(|i| i.slot_get(name))
            .filter(|o| !matches!(o, Object::None))
    };
    let int = |name: &str| attr(name).and_then(|o| o.as_i64());
    match int("lineno") {
        Some(lineno) => {
            let _ = writeln!(out, "  File \"{filename}\", line {lineno}");
        }
        None => {
            let _ = writeln!(out, "  File \"{filename}\", line 1");
        }
    }
    if let Some(Object::Str(text)) = attr("text") {
        let rtext = text.to_string();
        let rtext = rtext.trim_end_matches('\n');
        let ltext = rtext.trim_start_matches([' ', '\n', '\x0c']);
        let spaces = rtext.chars().count() - ltext.chars().count();
        let _ = writeln!(out, "    {ltext}");
        if let Some(offset) = int("offset") {
            let len = rtext.chars().count() as i64;
            let mut end_offset = match int("end_offset") {
                Some(e) if e != 0 && int("end_lineno") == int("lineno") => e,
                Some(_) if int("end_lineno") != int("lineno") => len + 1,
                _ => offset,
            };
            let mut offset = offset;
            if offset > len {
                offset = len + 1;
            }
            if end_offset > len {
                end_offset = len + 1;
            }
            if offset >= end_offset || end_offset < 0 {
                end_offset = offset + 1;
            }
            let colno = offset - 1 - spaces as i64;
            let end_colno = end_offset - 1 - spaces as i64;
            if colno >= 0 {
                let caretspace: String = ltext
                    .chars()
                    .take(colno as usize)
                    .map(|c| if c.is_whitespace() { c } else { ' ' })
                    .collect();
                let _ = writeln!(
                    out,
                    "    {caretspace}{}",
                    "^".repeat((end_colno - colno).max(0) as usize)
                );
            }
        }
    }
    let _ = writeln!(out, "SyntaxError: {msg}");
    out
}

fn run_path(
    path: &Path,
    extra: Vec<String>,
    flags: &InterpreterFlags,
    extra_path: &[PathBuf],
) -> Result<()> {
    // A directory or zipfile argument is executed as a module: CPython's
    // `pymain_run_module` adds the path itself to `sys.path[0]` and runs
    // `runpy._run_module_as_main("__main__")`, so `<dir>/__main__.py` (or the
    // zip's top-level `__main__`) becomes the program. (`python <dir>` /
    // `python app.zip`.)
    if path.is_dir() {
        return run_main_module_from_path(path, extra, flags, extra_path);
    }
    // CPython's `pymain_run_file`: an unopenable script prints
    // `<program>: can't open file '<abspath>': [Errno N] <strerror>`
    // (no traceback) and exits with status 2.
    //
    // The file is read exactly *once* and every content sniff (zip
    // magic, pyc magic) works off those bytes: a `/dev/fd/N` script
    // shares its seek offset with every other descriptor on the same
    // open file description, so a probe that consumed 4 magic bytes
    // would shear them off the program itself (GH-87235,
    // `test_cmd_line_script.test_script_as_dev_fd`).
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            // `python app.zip/pkg/sub`: CPython asks the path hooks first
            // (`pymain_get_importer`), and `zipimporter` accepts a
            // directory *inside* an archive, so the program is the
            // zip's `pkg/sub/__main__` with `sys.path[0]` set to the
            // full path (test_argparse.TestProgName.test_directory_in_zipfile).
            if zip_ancestor(path).is_some() {
                return run_main_module_from_path(path, extra, flags, extra_path);
            }
            let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
            let program = env::args().next().unwrap_or_else(|| "weavepy".to_owned());
            let errno = e.raw_os_error().unwrap_or(2);
            eprintln!(
                "{program}: can't open file '{}': [Errno {errno}] {}",
                abs.display(),
                errno_message(errno)
            );
            weavepy::vm::vm_singletons::exit_process(2);
        }
    };
    // `python app.zip`: the zip's top-level `__main__` becomes the program.
    if is_zip_bytes(&bytes) {
        return run_main_module_from_path(path, extra, flags, extra_path);
    }
    // A compiled-bytecode file (`.pyc`) given directly: CPython's
    // `pymain_run_file` detects the magic and runs the unmarshalled code
    // object as `__main__` (rather than trying to decode it as source).
    if is_pyc_bytes(&bytes) {
        return run_pyc_as_main(path, extra, flags, extra_path);
    }
    // CPython absolutizes the script path for `__main__.__file__` /
    // `co_filename` (getpath's `abspath(program_full_path)`), while
    // `sys.argv[0]` keeps the exact text the user typed
    // (`test_cmd_line_script.test_script_abspath`).
    let filename = std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string();
    let source = decode_script_source(&bytes, &filename);
    let mut argv = vec![path.display().to_string()];
    argv.extend(extra);
    let script_dir = Path::new(&filename)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let opts = RunOptions::new(filename.clone())
        .with_argv(argv)
        .with_extra_path(extra_path.to_vec())
        .with_script_dir(script_dir)
        .with_flags(flags.clone());
    run_source_with_options(&source, &opts)
}

/// The OS `strerror` text for an errno, without the " (os error N)"
/// suffix `std::io::Error`'s Display appends.
fn errno_message(errno: i32) -> String {
    let s = io::Error::from_raw_os_error(errno).to_string();
    match s.find(" (os error ") {
        Some(i) => s[..i].to_owned(),
        None => s,
    }
}

/// Whether `bytes` begins with the bytecode magic (`pycache::MAGIC`, the
/// same value `importlib.util.MAGIC_NUMBER` reports) + the 16-byte `.pyc`
/// header CPython writes (4 magic, 4 bit-field, 8 mtime/size or hash).
fn is_pyc_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && &bytes[..4] == weavepy::vm::pycache::MAGIC
}

/// Whether `bytes` begins with a zip signature (local-file/empty/spanned).
/// `python app.zip` runs the zip's top-level `__main__` via `zipimport`.
fn is_zip_bytes(bytes: &[u8]) -> bool {
    matches!(
        bytes.get(..4),
        Some([b'P', b'K', 0x03, 0x04] | [b'P', b'K', 0x05, 0x06] | [b'P', b'K', 0x07, 0x08])
    )
}

/// The nearest existing ancestor of `path` that is a zip archive, for a
/// `archive.zip/dir/inside` program path (the shape `zipimporter`'s
/// path hook resolves). `None` when no ancestor is a regular zip file.
fn zip_ancestor(path: &Path) -> Option<PathBuf> {
    let mut cur = path.parent();
    while let Some(p) = cur {
        if p.as_os_str().is_empty() {
            return None;
        }
        if p.is_file() {
            let mut magic = [0u8; 4];
            let ok = fs::File::open(p)
                .and_then(|mut f| io::Read::read_exact(&mut f, &mut magic))
                .is_ok();
            return (ok && is_zip_bytes(&magic)).then(|| p.to_path_buf());
        }
        if p.exists() {
            return None;
        }
        cur = p.parent();
    }
    None
}

/// Run a directory or zipfile's top-level `__main__` as the program, with
/// `path` prepended to `sys.path` (CPython's directory/zipapp launch).
fn run_main_module_from_path(
    path: &Path,
    extra: Vec<String>,
    flags: &InterpreterFlags,
    extra_path: &[PathBuf],
) -> Result<()> {
    let path_str = path.display().to_string();
    let mut argv = vec![path_str.clone()];
    argv.extend(extra);
    // `alter_argv=False`: keep `sys.argv[0]` as the dir/zip path (CPython does
    // not rewrite it to the located `__main__` for directory/zip execution).
    let bootstrap =
        String::from("import runpy\nrunpy._run_module_as_main('__main__', alter_argv=False)\n");
    let opts = RunOptions::new(path_str)
        .with_argv(argv)
        .with_extra_path(extra_path.to_vec())
        .with_script_dir_always(path.to_path_buf())
        .with_flags(flags.clone());
    run_source_with_options(&bootstrap, &opts)
}

/// Run a `.pyc` file's marshalled code object as `__main__`, mirroring
/// CPython's `run_pyc_file`: `__main__.__file__` is the `.pyc` path and
/// `__spec__` stays `None` (a directly-run file is not an importable module),
/// so `multiprocessing` spawn reconstructs the child via `init_main_from_path`.
fn run_pyc_as_main(
    path: &Path,
    extra: Vec<String>,
    flags: &InterpreterFlags,
    extra_path: &[PathBuf],
) -> Result<()> {
    let path_str = path.display().to_string();
    let mut argv = vec![path_str.clone()];
    argv.extend(extra);
    let script_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let quoted = quote_py_string(&path_str);
    let mut bootstrap = String::from("import sys, marshal\n");
    bootstrap.push_str(&format!("with open({quoted}, 'rb') as _f:\n"));
    bootstrap.push_str("    _data = _f.read()\n");
    bootstrap.push_str("_code = marshal.loads(_data[16:])\n");
    bootstrap.push_str("_g = sys.modules['__main__'].__dict__\n");
    bootstrap.push_str(&format!("_g['__file__'] = {quoted}\n"));
    bootstrap.push_str("_g['__cached__'] = None\n");
    bootstrap.push_str("_g['__spec__'] = None\n");
    // CPython's `pymain_run_file` on a `.pyc` installs a
    // `SourcelessFileLoader` as `__main__.__loader__`
    // (`test_cmd_line_script.test_script_compiled`).
    bootstrap.push_str("import importlib.machinery as _m\n");
    bootstrap.push_str(&format!(
        "_g['__loader__'] = _m.SourcelessFileLoader('__main__', {quoted})\n"
    ));
    bootstrap.push_str("del _m\n");
    bootstrap.push_str("del sys, marshal, _f, _data\n");
    bootstrap.push_str("exec(_code, _g)\n");
    // The bootstrap gets a synthetic co_filename (the `<runpy:…>`
    // convention `-m` uses): its frame sits under the pyc's own frames in
    // a traceback, and it must not leak the on-disk pyc path — compileall's
    // `--strip`/`--prepend` embed a *rewritten* path in the pyc, and
    // `test_compileall.test_strip_only` asserts the build dir never
    // appears in the traceback of a pyc run directly.
    let opts = RunOptions::new("<runpy:pyc>")
        .with_argv(argv)
        .with_extra_path(extra_path.to_vec())
        .with_script_dir(script_dir)
        .with_flags(flags.clone());
    run_source_with_options(&bootstrap, &opts)
}

fn run_stdin(extra: Vec<String>, flags: &InterpreterFlags, extra_path: &[PathBuf]) -> Result<()> {
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .context("failed to read stdin")?;
    let mut argv = vec!["-".to_owned()];
    argv.extend(extra);
    // Like `-c`: stdin programs get `''` (cwd at import time) as
    // `sys.path[0]`, matching CPython's `pymain_run_stdin`.
    let opts = RunOptions::new("<stdin>")
        .with_argv(argv)
        .with_extra_path(extra_path.to_vec())
        .with_script_dir("")
        .with_flags(flags.clone());
    run_source_with_options(&buf, &opts)
}

fn run_source_with_options(source: &str, opts: &RunOptions) -> Result<()> {
    // CLI runs print uncaught exceptions CPython-style, through the
    // interpreter's `sys.excepthook` / `traceback` machinery (source
    // lines, carets, exception chains) while it is still alive.
    let opts = opts.clone().with_print_uncaught(true);
    // `-i` / `PYTHONINSPECT`: keep the interpreter alive and drop into
    // a REPL that shares the program's `__main__` namespace (CPython's
    // `pymain_repl`). An uncaught `SystemExit` is *ignored* — CPython's
    // `_Py_HandleSystemExit` says "Don't exit if -i flag was given"
    // (so `-i -m timeit`, whose main ends in `sys.exit(...)`, still
    // reaches the prompt); any other exception is printed first and
    // the prompt appears anyway.
    if opts.flags.inspect {
        let (interpreter, result) = weavepy::run_source_keep_interpreter(source, &opts);
        if let Err(err) = result {
            if err.system_exit_code().is_none() && !err.already_printed() {
                let mut stderr = io::stderr().lock();
                let diag = err.format(source, &opts.filename);
                let _ = stderr.write_all(diag.as_bytes());
            }
        }
        // No banner in inspect mode (CPython goes straight to `>>>`).
        let repl = repl::Repl::new(interpreter, true, opts.flags.ignore_environment)?;
        return repl.run_inspect();
    }
    // (The GIL, through the handling of the run's result: an exception
    // it returns is an object, read and released below beside whatever
    // threads the program left running.)
    let _gil = weavepy::vm::gil::hold_gil();
    match weavepy::run_source_with_options(source, &opts) {
        Ok(()) => Ok(()),
        Err(err) => {
            // A `SystemExit` reaching the top level terminates the
            // process with its code and prints no traceback — exactly
            // like CPython. This is what makes `weavepy -m unittest`,
            // `-m test`, and bare `sys.exit()` behave as a drop-in.
            if let Some(code) = err.system_exit_code() {
                exit_with_system_exit(code);
            }
            if !err.already_printed() {
                let mut stderr = io::stderr().lock();
                let diag = err.format(source, &opts.filename);
                let _ = stderr.write_all(diag.as_bytes());
            }
            // bpo-1054041: an unhandled KeyboardInterrupt must terminate
            // the process *via* SIGINT (so a shell sees death-by-signal,
            // returncode == -SIGINT), after the traceback is printed.
            // This is CPython's `exit_sigint()` in Modules/main.c.
            if err.is_keyboard_interrupt() {
                exit_via_sigint();
            }
            anyhow::bail!(DIAGNOSTIC_SENTINEL);
        }
    }
}

/// Terminate the process the way CPython does when `SystemExit` reaches
/// the top level: `None` → 0, a bool/int → that code (masked to 8
/// bits), anything else → print `str(code)` to stderr and exit 1.
/// Never prints a traceback.
fn exit_with_system_exit(code: weavepy::vm::object::Object) -> ! {
    use weavepy::vm::object::Object;
    let _ = weavepy::vm::vm_singletons::flush_host_stdout();
    let status: i32 = match code {
        Object::None => 0,
        Object::Bool(b) => i32::from(b),
        Object::Int(n) => (n & 0xFF) as i32,
        // A bignum payload: CPython's `PyLong_AsLong` overflows and
        // `_Py_HandleSystemExit` exits -1 (observed as 255/0xffffffff —
        // gh-125842; test_sys.test_exit runs `sys.exit(2**128)`).
        Object::Long(ref b) => i64::try_from(b.as_ref().clone())
            .map(|n| (n & 0xFF) as i32)
            .unwrap_or(255),
        // A bare `raise SystemExit` (and `sys.exit()`) carries no
        // message; WeavePy models the empty payload as an empty string,
        // which means "no error" → exit 0, not a printed message.
        Object::Str(s) if s.is_empty() => 0,
        // An *int subclass* payload exits with its integer value —
        // `sys.exit(pytest.ExitCode.OK)` is an `enum.IntEnum`, and
        // CPython's `_Py_HandleSystemExit` does `PyLong_Check(value)`
        // which is subclass-inclusive (RFC 0055 WS5).
        Object::Instance(ref inst)
            if matches!(
                inst.native.get(),
                Some(Object::Int(_) | Object::Long(_) | Object::Bool(_))
            ) =>
        {
            (code.as_i64().unwrap_or(1) & 0xFF) as i32
        }
        // `sys.exit(SomeException('msg'))`: CPython prints `str(code)`.
        // The interpreter is already torn down, so mirror
        // `BaseException.__str__` from the args tuple directly
        // (`test_cmd_line_script.test_issue20500_exit_with_exception_value`).
        Object::Instance(inst) => {
            // `args` is a real slot on exceptions (RFC 0057); older
            // plain instances may still carry it in the dict.
            let args = inst.slot_get("args").or_else(|| {
                inst.dict_cell()
                    .borrow()
                    .get(&weavepy::vm::object::DictKey(Object::from_static("args")))
                    .cloned()
            });
            let text_obj = match args {
                Some(Object::Tuple(args)) => match args.len() {
                    0 => Object::from_static(""),
                    1 => args[0].clone(),
                    _ => Object::Tuple(args),
                },
                _ => Object::Instance(inst),
            };
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(&exit_message_bytes(&text_obj));
            let _ = writeln!(stderr);
            1
        }
        other => {
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(&exit_message_bytes(&other));
            let _ = writeln!(stderr);
            1
        }
    };
    let _ = io::stderr().flush();
    weavepy::vm::vm_singletons::exit_process(status);
}

/// Encode a `SystemExit` message the way CPython writes it to stderr:
/// the stream's encoding (`PYTHONIOENCODING` name, default UTF-8) with
/// the `backslashreplace` error handler — a lone surrogate prints as
/// `\udcff`, and un-encodable characters under a narrow encoding print
/// escaped rather than mangled (test_sys test_exit).
fn exit_message_bytes(obj: &weavepy::vm::object::Object) -> Vec<u8> {
    use weavepy::vm::object::Object;
    let encoding = std::env::var("PYTHONIOENCODING")
        .ok()
        .and_then(|v| v.split(':').next().map(str::to_ascii_lowercase))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "utf-8".to_owned());
    let latin1 = matches!(
        encoding.as_str(),
        "latin-1" | "latin1" | "latin" | "iso-8859-1" | "iso8859-1" | "8859" | "cp819"
    );
    let cps: Vec<u32> = match obj {
        Object::WStr(w) => w.to_vec(),
        other => other.to_str().chars().map(|c| c as u32).collect(),
    };
    let mut out = Vec::new();
    for cp in cps {
        if latin1 {
            if cp <= 0xFF {
                out.push(cp as u8);
            } else {
                let _ = write!(out, "\\u{cp:04x}");
            }
        } else if let Some(c) = char::from_u32(cp) {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        } else {
            // A lone surrogate survives only in the WStr representation.
            let _ = write!(out, "\\u{cp:04x}");
        }
    }
    out
}

/// Terminate via `SIGINT` under the default disposition, the way
/// CPython's `exit_sigint()` does when a `KeyboardInterrupt` goes
/// unhandled: reset `SIGINT` to `SIG_DFL` and `kill(getpid(), SIGINT)`
/// so the process dies *by the signal* (`returncode == -SIGINT`), which
/// is what shells and `subprocess` inspect. Falls back to exit code 130
/// (128 + SIGINT) if, impossibly, the signal doesn't terminate us.
#[cfg(unix)]
fn exit_via_sigint() -> ! {
    let _ = weavepy::vm::vm_singletons::flush_host_stdout();
    let _ = io::stderr().flush();
    // Reset SIGINT to SIG_DFL, unblock it on this thread, and raise it
    // process-wide so we die *by the signal* (returncode == -SIGINT).
    weavepy::vm::stdlib::signal_mod::die_via_sigint();
    // Unreachable in practice; the signal terminates us above.
    weavepy::vm::vm_singletons::exit_process(130);
}

#[cfg(not(unix))]
fn exit_via_sigint() -> ! {
    let _ = weavepy::vm::vm_singletons::flush_host_stdout();
    let _ = io::stderr().flush();
    weavepy::vm::vm_singletons::exit_process(0xC0_00_01_3A_u32 as i32);
}

fn run_repl(flags: InterpreterFlags, startup: Option<&Path>, argv: Vec<String>) -> Result<()> {
    let mut interpreter = weavepy::vm::Interpreter::default();
    interpreter.apply_run_options(&flags);
    if !argv.is_empty() {
        let mut a = vec![String::new()];
        a.extend(argv);
        interpreter.set_argv(a);
    } else {
        interpreter.set_argv(vec![String::new()]);
    }
    interpreter.prepend_path(env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    if !flags.no_site {
        let _ = interpreter.run_site();
    }
    interpreter.note_startup_finished();
    let repl = repl::Repl::new(interpreter, flags.quiet, flags.ignore_environment)?;
    repl.run(startup)
}

fn init_tracing() {
    // Nothing in the interpreter logs through `tracing`, only a few
    // dependencies: without `WEAVEPY_LOG`, a run needn't parse a filter,
    // build a registry, or page in the code that does.
    if std::env::var_os("WEAVEPY_LOG").is_none() {
        return;
    }
    let filter = EnvFilter::try_from_env("WEAVEPY_LOG").unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .try_init();
}
