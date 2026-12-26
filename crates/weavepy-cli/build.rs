//! Build helper for the `weavepy` CLI binary.
//!
//! On Linux (and other ELF targets), dlopen'd extension modules
//! such as `_numpylike.so` expect to resolve C-API symbols
//! (`PyExc_RuntimeError`, `PyLong_FromLong`, …) against the host
//! binary's dynamic symbol table. Stock Rust binaries don't export
//! their symbols by default, which would cause every binary
//! extension to fail at import time with
//! `ImportError: undefined symbol: PyExc_RuntimeError`.
//!
//! `-Wl,--export-dynamic` is what CPython itself ships with
//! (`./configure --enable-shared` adds it for the same reason).
//! It's a no-op on macOS (two-level namespaces) and unrecognised
//! by `link.exe` on Windows, hence the target-family gate.
//!
//! On Windows we additionally enlarge the binary's *main-thread* stack
//! reserve. WeavePy's evaluator is a recursive tree-walker, so Python
//! call depth maps onto native (Rust) stack depth. Windows reserves only
//! 1 MiB for the main thread by default — far below the 8 MiB Linux and
//! macOS give — so deep workloads such as `weavepy -m test` overflow the
//! stack before `sys.setrecursionlimit` can guard them. Reserving 64 MiB
//! (committed lazily, so it costs only address space) makes the depth
//! limit governed by the recursion limit uniformly across platforms.
//! A build-script link arg is used rather than `.cargo/config.toml`
//! `rustflags` because the latter is silently dropped when CI sets the
//! `RUSTFLAGS` environment variable.
//!
//! The `weavepy` binary is linked with `weavepy.order` (macOS
//! `-order_file`; on x86-64 Linux, whose default linker is lld,
//! `--symbol-ordering-file`): the functions start-up and common workloads
//! run, start-up's in first-use order (`scripts/gen-order-file.sh`), so a
//! process maps a few contiguous megabytes of code instead of touching
//! pages spread over the whole text segment. Linux maps 64 KiB around
//! each page a fault touches, so there the order takes start-up's peak
//! RSS from 22 to 14 MiB. The names embed crate hashes that change with
//! the toolchain, the profile and the dependencies, so the host targets
//! link through `scripts/link-ordered.sh` (see `.cargo/config.toml`),
//! which remaps the file onto the link's own symbols; names it can't
//! place are dropped, so a stale file costs only the layout benefit.
//! `WEAVEPY_NO_ORDER_FILE` opts out, and `WEAVEPY_ORDER_FILE` names
//! another order file (to try a layout).
//!
//! On Linux with glibc 2.36 or later the binary is linked with
//! `-z pack-relative-relocs`. The relocations that only add the load
//! address to a pointer (some 39,000 of them, nearly all of the table)
//! are then a bitmap of 12 KiB where they were records of 900 KiB, which
//! the loader reads whole at every start and which stayed in the resident
//! set. An older glibc can't apply them, so the build looks for the
//! `GLIBC_ABI_DT_RELR` version in the C library the link will use, and
//! the linker makes the binary require it.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const WINDOWS_STACK_BYTES: u64 = 64 * 1024 * 1024;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=WEAVEPY_NO_ORDER_FILE");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "linux" || target_os == "freebsd" || target_os == "android" {
        println!("cargo:rustc-link-arg-bins=-Wl,--export-dynamic");
    }
    if target_os == "linux"
        && env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "gnu")
        && env::var("TARGET").ok() == env::var("HOST").ok()
        && libc_takes_packed_relocations()
    {
        println!("cargo:rustc-link-arg-bin=weavepy=-Wl,-z,pack-relative-relocs");
    }
    println!("cargo:rerun-if-env-changed=WEAVEPY_ORDER_FILE");
    println!("cargo:rerun-if-env-changed=WEAVEPY_LINK_CC");
    let order = match env::var_os("WEAVEPY_ORDER_FILE") {
        Some(path) => PathBuf::from(path),
        None => {
            Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("weavepy.order")
        }
    };
    println!("cargo:rerun-if-changed={}", order.display());
    if order.exists() && env::var_os("WEAVEPY_NO_ORDER_FILE").is_none() {
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        if target_os == "macos" {
            println!(
                "cargo:rustc-link-arg-bin=weavepy=-Wl,-order_file,{}",
                order.display()
            );
        } else if target_os == "linux" && target_arch == "x86_64" && target_env == "gnu" {
            // (`link-ordered.py` drops both for a link that isn't through
            // lld: GNU ld has no such option.)
            println!(
                "cargo:rustc-link-arg-bin=weavepy=-Wl,--symbol-ordering-file={}",
                order.display()
            );
            println!("cargo:rustc-link-arg-bin=weavepy=-Wl,--no-warn-symbol-ordering");
        }
    }
    if target_os == "windows" {
        let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        if target_env == "gnu" {
            // GNU ld (mingw): `--stack <reserve>`.
            println!("cargo:rustc-link-arg-bins=-Wl,--stack,{WINDOWS_STACK_BYTES}");
        } else {
            // MSVC link.exe (the default on the GitHub `windows-latest`
            // runner): `/STACK:reserve`.
            println!("cargo:rustc-link-arg-bins=/STACK:{WINDOWS_STACK_BYTES}");
        }
    }
}

/// Whether the C library a link on this host resolves against applies
/// packed relative relocations: glibc defines the `GLIBC_ABI_DT_RELR`
/// version for them from 2.36 on.
fn libc_takes_packed_relocations() -> bool {
    let cc = env::var("WEAVEPY_LINK_CC").unwrap_or_else(|_| "cc".to_string());
    let Ok(out) = Command::new(cc).arg("-print-file-name=libc.so.6").output() else {
        return false;
    };
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !Path::new(&path).is_absolute() {
        return false;
    }
    let needle = b"GLIBC_ABI_DT_RELR";
    std::fs::read(&path).is_ok_and(|lib| lib.windows(needle.len()).any(|w| w == needle))
}
