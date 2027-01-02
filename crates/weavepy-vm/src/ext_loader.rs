//! Process-global hook for the C-extension loader (RFC 0022).
//!
//! The VM doesn't depend on `weavepy-capi` directly — that would
//! create a dependency cycle (the C-API depends on the VM for the
//! `Object` type, builtin types, etc.). Instead, the binary that
//! pulls both crates together registers a closure here at startup;
//! [`Interpreter::load_one`](crate::Interpreter) calls it during
//! the import walk.
//!
//! The callback returns:
//!
//! - `Ok(Some(module))` — the module was successfully loaded as a
//!   C extension; the loader caches it in `sys.modules`.
//! - `Ok(None)` — no extension exists for this name; the caller
//!   falls back to the source loader.
//! - `Err(err)` — the extension exists but failed to load; the
//!   caller propagates the error (so the user sees the reason
//!   rather than a misleading `ModuleNotFoundError`).
//!
//! The hook fires *before* the filesystem source loader, which
//! mirrors CPython's order: extensions take precedence over
//! same-name `.py` files because their search paths overlap.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::error::RuntimeError;
use crate::object::Object;

/// Signature of a registered loader hook.
///
/// `interp` is the running interpreter; `full_name` is the
/// fully-qualified module name (e.g. `numpy.core._multiarray_umath`).
pub type ExtensionLoader =
    fn(interp: &mut crate::Interpreter, full_name: &str) -> Result<Option<Object>, RuntimeError>;

static REGISTRY: Mutex<Option<ExtensionLoader>> = Mutex::new(None);

/// Install a loader. Replaces any previously-registered hook.
/// Idempotent under repeated registration of the same callback.
pub fn install_extension_loader(loader: ExtensionLoader) {
    *REGISTRY.lock().unwrap() = Some(loader);
}

/// The C-API layer's one-time initialisation (static type bridges,
/// singleton and exception mirrors), registered by the layer and run on
/// demand: extension loading runs it itself, and native code that could
/// call into the C API through another door (`ctypes`) asks first — so a
/// process that never touches the C API never pays for it at startup.
static CAPI_INIT: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Register the C-API layer's initialiser (see [`ensure_capi_ready`]).
pub fn install_capi_init(init: fn()) {
    let _ = CAPI_INIT.set(init);
}

/// Make the C-API layer ready before running native code that may call
/// into it (a no-op without one, and after the first call).
pub fn ensure_capi_ready() {
    note_capi_used();
    if let Some(init) = CAPI_INIT.get() {
        init();
    }
}

/// Whether native code that may hold C-API thread state (a loaded
/// extension module, `ctypes`) ever ran: an OS thread then doesn't go on
/// to run another Python thread (see `thread_real`'s worker pool), since
/// that state (`PyThreadState`, its dict, TSS values) is per thread.
static CAPI_USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Note that C-API code ran (see [`capi_used`]).
pub fn note_capi_used() {
    CAPI_USED.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether C-API code ever ran in this process.
pub fn capi_used() -> bool {
    CAPI_USED.load(std::sync::atomic::Ordering::Acquire)
}

/// Remove the loader hook (if any). Used by tests that need to
/// isolate from extension side effects.
pub fn clear_extension_loader() {
    *REGISTRY.lock().unwrap() = None;
}

/// Read the currently-installed loader.
pub fn current_extension_loader() -> Option<ExtensionLoader> {
    *REGISTRY.lock().unwrap()
}

// ---------------------------------------------------------------------
// RFC 0029: explicit-path side-channel.
//
// When `_imp._load_dynamic(name, path)` is invoked from
// Python-level code, the explicit path is the source of truth —
// the loader's normal `sys.path` walk would re-discover it but
// in some cases (e.g. when the file is outside `sys.path`) we
// need to stash it. The side-channel below lets the C-API loader
// read the explicit path back when it dispatches by name.
// ---------------------------------------------------------------------

static EXPLICIT_PATHS: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);

/// Stash an explicit path for `name`. The C-API loader's
/// next-by-name lookup will see it and use it before falling
/// back to `sys.path` traversal.
pub fn stash_explicit_path(name: &str, path: PathBuf) {
    let mut guard = EXPLICIT_PATHS.lock().unwrap();
    guard
        .get_or_insert_with(HashMap::new)
        .insert(name.to_owned(), path);
}

/// Consume the stashed path for `name`, if any.
pub fn take_explicit_path(name: &str) -> Option<PathBuf> {
    let mut guard = EXPLICIT_PATHS.lock().unwrap();
    guard.as_mut().and_then(|m| m.remove(name))
}

/// Peek at the stashed path for `name` without consuming it.
pub fn peek_explicit_path(name: &str) -> Option<PathBuf> {
    let guard = EXPLICIT_PATHS.lock().unwrap();
    guard.as_ref().and_then(|m| m.get(name).cloned())
}
