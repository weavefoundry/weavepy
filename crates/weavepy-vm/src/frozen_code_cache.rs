//! RFC 0021 — process-global cache of compiled frozen-stdlib
//! [`weavepy_compiler::CodeObject`]s.
//!
//! ## Why
//!
//! Every `Interpreter::new()` ships with the same set of frozen
//! Python modules — `collections`, `functools`, `argparse`, etc.
//! Without this cache, each interpreter re-parses + re-compiles
//! all of them on first import, paying ~25K LOC of compilation
//! cost per VM. With this cache, the *first* interpreter in a
//! process eats the cost; subsequent interpreters reuse the
//! [`CodeObject`] directly.
//!
//! Tests, the REPL, the bench harness, and any host that builds
//! up an [`crate::Interpreter`] more than once all benefit.
//!
//! ## Caveats
//!
//! - The cache holds *only* compiled code, not running modules.
//!   Each interpreter still executes the module body to populate
//!   its own `sys.modules`, build its own `__dict__`, and run any
//!   side-effects.
//! - The cached code is per-source. Frozen modules carry
//!   `&'static str` source so the cache key is the module name;
//!   if the source ever varied at runtime (it doesn't) we'd hash
//!   the source instead.
//! - Inline caches inside the [`CodeObject`] are *not* shared
//!   across interpreters. Each copy of the cached code starts
//!   with a fresh, empty cache table because the type fingerprints
//!   one interpreter recorded would be invalid in another (the
//!   `Rc::as_ptr` addresses change).
//! - The cache keeps each module in the compact `native_code` form
//!   the disk layer uses, not as a [`CodeObject`]: a resident copy of
//!   every compiled module would double the memory its code takes in
//!   the (usual) single-interpreter process, which never reads it.
//!
//! ## Threading
//!
//! Today WeavePy is single-threaded, so a `RefCell` is enough.
//! The free-threaded build (RFC 0010 candidate) will replace this
//! with a `Mutex` or a shard'd cache.

use crate::sync::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use weavepy_compiler::CodeObject;

thread_local! {
    /// Each module's code in `native_code` form, with the filename it
    /// was compiled under.
    static CACHE: RefCell<HashMap<&'static str, (Box<str>, Box<[u8]>)>> =
        RefCell::new(HashMap::new());
}

/// Look up a previously-compiled frozen module by its static
/// name. Returns a fresh copy of the cached [`CodeObject`] —
/// callers want their own copy because the inline-cache
/// side-table needs to start fresh per-interpreter.
pub fn get(name: &str) -> Option<CodeObject> {
    CACHE.with(|c| {
        let map = c.borrow();
        let (filename, bytes) = map.get(name)?;
        weavepy_compiler::native_code::decode(bytes, filename)
    })
}

/// Install a freshly-compiled frozen module into the cache.
/// Keyed on the module's `&'static` name (which the frozen
/// loader carries through; we don't allocate a new `String`).
/// A code object the native form doesn't carry just isn't cached.
pub fn insert(name: &str, code: &CodeObject) {
    if CACHE.with(|c| c.borrow().contains_key(name)) {
        return;
    }
    let Some(bytes) = weavepy_compiler::native_code::encode(code) else {
        return;
    };
    // Look up the static name from the registered frozen sources
    // — the borrow-checker doesn't let us hash on a `&str`-into-
    // `&'static str` upgrade directly. We use `Box::leak` of the
    // owned `String` for new entries, which is a one-time-only
    // cost per module name and irrelevant against the compile
    // savings.
    let static_name: &'static str = Box::leak(name.to_owned().into_boxed_str());
    CACHE.with(|c| {
        c.borrow_mut().insert(
            static_name,
            ((*code.filename).into(), bytes.into_boxed_slice()),
        );
    });
}

// ---------------------------------------------------------------------
// On-disk layer (RFC 0059 WS5a).
//
// The in-memory cache above only helps the *second* interpreter in a
// process; a fresh `weavepy -c pass` still re-parses + re-compiles the
// whole `site` import chain (~13ms of a ~46ms startup). This layer
// persists the marshalled `CodeObject`s in a per-user cache directory
// so warm process starts skip parse + compile entirely.
//
// Artifact layout: `<cache_dir>/weavepy/frozen-<CACHE_TAG>-n<VERSION>/<name>`
// with a 20-byte header — magic `WPYN`, payload length, source
// length, and a 64-bit source hash — followed by the code in
// `weavepy_compiler::native_code` form, which loads without the CPython
// bytecode transcoding a `marshal` payload needs. The `CACHE_TAG` and
// native-format `VERSION` in the directory name invalidate on bytecode or
// layout revisions (and keep binaries of different formats from
// rewriting each other's artifacts); the length + hash pair invalidates
// when the embedded source itself changes (a rebuilt binary with edited
// stdlib). A truncated or mismatched artifact is treated as a miss. Function
// bodies decode on first run, so a damaged one is found too late for that: the
// run fails, and the cache is discarded so the next one recompiles.

/// Header magic for frozen-cache artifacts (distinct from `.pyc`'s
/// CPython magic: these files are WeavePy-internal).
const FROZEN_MAGIC: &[u8; 4] = b"WPYN";
const FROZEN_HEADER_LEN: usize = 20;

/// The per-user frozen-cache directory, resolved once. `None` disables
/// the disk layer (no resolvable cache dir, or `WEAVEPY_FROZEN_CACHE=0`).
/// `WEAVEPY_FROZEN_CACHE=<dir>` redirects it (useful for tests and
/// sandboxed environments).
fn disk_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let base = match std::env::var_os("WEAVEPY_FROZEN_CACHE") {
            Some(v) if v == "0" || v.is_empty() => return None,
            Some(v) => PathBuf::from(v),
            None => {
                #[cfg(target_os = "macos")]
                let base = std::env::var_os("HOME")
                    .map(|h| PathBuf::from(h).join("Library").join("Caches"))?;
                #[cfg(all(unix, not(target_os = "macos")))]
                let base = std::env::var_os("XDG_CACHE_HOME")
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache"))
                    })?;
                #[cfg(not(unix))]
                let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
                base
            }
        };
        Some(base.join("weavepy").join(format!(
            "frozen-{}-n{}",
            crate::pycache::CACHE_TAG,
            weavepy_compiler::native_code::VERSION
        )))
    })
    .as_ref()
}

/// The artifact path for a frozen module's source: its name and the
/// source's hash, so two builds whose frozen sources differ (a developer's
/// branches, a benchmark's merge-base build run between the PR's) keep an
/// artifact each instead of compiling and replacing the other's at every
/// start. Frozen names are dotted identifiers (`os.path`), safe as single
/// filename components.
fn disk_path(name: &str, source: &str) -> Option<PathBuf> {
    let hash = crate::stdlib::frozen_source_hash(name, source);
    Some(disk_dir()?.join(format!("{name}.{hash:016x}")))
}

/// After a write of `keep`, remove `name`'s artifacts for other sources
/// (and its unhashed one, an earlier layout's) that no start has replaced
/// for a day, so the directory doesn't grow with every source change. (A
/// fresher one may belong to a build still in use.)
fn prune_stale(name: &str, keep: &std::path::Path) {
    let Some(dir) = keep.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let day = std::time::Duration::from_hours(24);
    for entry in entries.flatten() {
        let file = entry.file_name();
        let Some(file) = file.to_str() else {
            continue;
        };
        // (An unhashed name is an earlier layout's artifact.)
        let Some(rest) = file.strip_prefix(name) else {
            continue;
        };
        let hashed = rest
            .strip_prefix('.')
            .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()));
        if !(rest.is_empty() || hashed) {
            continue;
        }
        let path = entry.path();
        if path == keep {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > day);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Try the on-disk cache for a frozen module. On a healthy hit the
/// code is stamped with `filename` (the process's materialized-tree
/// path may differ from the writer's), installed into the in-memory
/// cache, and returned. Any mismatch or decode failure is a miss.
pub fn get_disk(name: &str, source: &str, filename: &str) -> Option<CodeObject> {
    use std::io::Read;
    use weavepy_compiler::native_code;
    let mut file = std::fs::File::open(disk_path(name, source)?).ok()?;
    let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
    let mut head = [0u8; FROZEN_HEADER_LEN];
    file.read_exact(&mut head).ok()?;
    if &head[0..4] != FROZEN_MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(head[8..12].try_into().ok()?);
    let hash = u64::from_le_bytes(head[12..20].try_into().ok()?);
    // An embedded module's hash comes from the build: computing it here
    // would page in the whole source text the cached code stands for.
    if len as usize != source.len() || hash != crate::stdlib::frozen_source_hash(name, source) {
        return None;
    }
    // The reserved word holds the payload's length: only a complete artifact
    // of this format may be decoded lazily.
    let payload_len = u32::from_le_bytes(head[4..8].try_into().ok()?) as usize;
    if size.checked_sub(FROZEN_HEADER_LEN)? != payload_len {
        return None;
    }
    // Not mirrored into the in-memory cache: a later interpreter reads the
    // same artifact again, and a resident clone of every loaded module's
    // code would double its footprint in the (usual) single-interpreter
    // process.
    //
    // The file is mapped rather than read: most of what it holds (the bodies
    // of functions that never run, column spans, wire marks) is never read,
    // and pages never touched take no memory.
    //
    // SAFETY: the cache's writers replace an artifact by renaming a new
    // file over it, never by changing it in place, so the mapped bytes
    // keep the contents just validated (a replaced or removed file keeps
    // them while mapped).
    let map = unsafe { memmap2::MmapOptions::new().map(&file) }.ok()?;
    weavepy_compiler::set_corrupt_code_hook(discard_disk_cache);
    native_code::decode_lazily(
        weavepy_compiler::TableBuffer::new(Payload::new(map)),
        filename,
    )
}

/// An artifact's mapping, read as the payload after its header.
struct Payload {
    map: memmap2::Mmap,
    /// Tells this artifact's views apart (see [`view`]).
    #[cfg(target_os = "macos")]
    id: u64,
}

impl Payload {
    fn new(map: memmap2::Mmap) -> Self {
        #[cfg(target_os = "macos")]
        {
            static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            Payload {
                map,
                id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            }
        }
        #[cfg(not(target_os = "macos"))]
        Payload { map }
    }
}

impl weavepy_compiler::CodeBytes for Payload {
    fn bytes(&self) -> &[u8] {
        &self.map[FROZEN_HEADER_LEN..]
    }

    /// Reading part of a mapped file leaves its pages in the resident set,
    /// and over a run most of the file's pages hold something that gets read
    /// (a page holds several functions, and a module's identifiers are all
    /// in one place). What's read is copied out, so the pages can go.
    fn read(&self, read: &mut dyn FnMut(&[u8])) {
        #[cfg(target_os = "macos")]
        if view::read(self, read) {
            return;
        }
        read(weavepy_compiler::CodeBytes::bytes(self));
        // (Every [`LINUX_READS_PER_DROP`]th read: a run reads most bodies in
        // bursts from one module, and dropping the pages after each read
        // faults them back in for the next.)
        #[cfg(target_os = "linux")]
        {
            use std::sync::atomic::{AtomicU32, Ordering};
            static READS: AtomicU32 = AtomicU32::new(0);
            if READS.fetch_add(1, Ordering::Relaxed) % LINUX_READS_PER_DROP
                == LINUX_READS_PER_DROP - 1
            {
                // SAFETY: a read-only file mapping: dropping its page table
                // entries loses nothing, and the next read faults the pages
                // back in.
                unsafe {
                    libc::madvise(
                        self.map.as_ptr().cast_mut().cast(),
                        self.map.len(),
                        libc::MADV_DONTNEED,
                    );
                }
            }
        }
    }
}

/// The body reads between drops of a mapping's pages on Linux (see
/// `Payload::read`).
#[cfg(target_os = "linux")]
const LINUX_READS_PER_DROP: u32 = 64;

#[cfg(target_os = "macos")]
impl Drop for Payload {
    fn drop(&mut self) {
        view::close(self.id);
    }
}

/// `madvise` doesn't take a file's clean pages out of the resident set on
/// macOS, so reads go through a second mapping of the same pages, and
/// removing that does. Making one takes two system calls, and a run reads
/// most bodies in bursts from one module (its class bodies as it's imported),
/// so the last one stays open for the next read, up to [`MAX_READS`] of them.
#[cfg(target_os = "macos")]
mod view {
    #![allow(deprecated)] // (`libc::mach_task_self`)

    use super::{Payload, FROZEN_HEADER_LEN};
    use std::sync::{Mutex, PoisonError};

    /// The reads a view serves before its pages are let go.
    const MAX_READS: u32 = 64;

    struct Open {
        id: u64,
        address: u64,
        size: u64,
        reads: u32,
    }

    /// One at a time, since a read that decodes a body may not need another
    /// (nested bodies stay encoded), and only under the GIL in practice.
    static OPEN: Mutex<Option<Open>> = Mutex::new(None);

    extern "C" {
        fn mach_vm_remap(
            target_task: libc::mach_port_t,
            target_address: *mut u64,
            size: u64,
            mask: u64,
            flags: libc::c_int,
            src_task: libc::mach_port_t,
            src_address: u64,
            copy: libc::c_int,
            cur_protection: *mut libc::c_int,
            max_protection: *mut libc::c_int,
            inheritance: libc::c_uint,
        ) -> libc::c_int;
        fn mach_vm_deallocate(
            target_task: libc::mach_port_t,
            address: u64,
            size: u64,
        ) -> libc::c_int;
    }
    const VM_FLAGS_ANYWHERE: libc::c_int = 1;
    // (A forked child keeps the open view, as it does the rest of the state.)
    const VM_INHERIT_COPY: libc::c_uint = 1;

    fn remove(open: &Open) {
        // SAFETY: the view is ours, and the lock is held by the caller, so no
        // read is using it.
        unsafe { mach_vm_deallocate(libc::mach_task_self(), open.address, open.size) };
    }

    /// Run `read` on a view of `payload`; `false` if it couldn't have one.
    pub(super) fn read(payload: &Payload, read: &mut dyn FnMut(&[u8])) -> bool {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(current) = open.as_mut() {
            if current.id == payload.id && current.reads < MAX_READS {
                current.reads += 1;
            } else {
                remove(current);
                *open = None;
            }
        }
        if open.is_none() {
            let (mut address, mut current, mut max) = (0u64, 0, 0);
            let size = payload.map.len() as u64;
            // SAFETY: the source range is a live mapping; the view is ours.
            let mapped = unsafe {
                mach_vm_remap(
                    libc::mach_task_self(),
                    &raw mut address,
                    size,
                    0,
                    VM_FLAGS_ANYWHERE,
                    libc::mach_task_self(),
                    payload.map.as_ptr() as u64,
                    0,
                    &raw mut current,
                    &raw mut max,
                    VM_INHERIT_COPY,
                )
            } == 0;
            if !mapped {
                return false;
            }
            *open = Some(Open {
                id: payload.id,
                address,
                size,
                reads: 1,
            });
        }
        let current = open.as_ref().expect("opened above");
        // SAFETY: the view maps `size` readable bytes while the lock is held
        // (only `remove`, under it, unmaps it). Nothing reads a nested code
        // object's body during this read, so the lock isn't taken again.
        let bytes = unsafe {
            std::slice::from_raw_parts(current.address as *const u8, current.size as usize)
        };
        read(&bytes[FROZEN_HEADER_LEN..]);
        true
    }

    /// Remove the view of the artifact `id`, if it's the open one.
    pub(super) fn close(id: u64) {
        let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        if open.as_ref().is_some_and(|current| current.id == id) {
            if let Some(current) = open.take() {
                remove(&current);
            }
        }
    }
}

/// Persist a freshly-compiled frozen module to the disk cache.
/// Best-effort: any I/O or marshal failure is silently ignored (a
/// read-only cache dir must not fail the import).
/// Remove the disk layer's artifacts, for a function body that turned out
/// damaged (a process that has one mapped keeps its bytes); the next start
/// compiles and writes them again.
fn discard_disk_cache() {
    if let Some(dir) = disk_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

pub fn write_disk(name: &str, source: &str, code: &CodeObject) {
    let Some(path) = disk_path(name, source) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // A code object the native form doesn't carry just isn't cached.
    let Some(payload) = weavepy_compiler::native_code::encode(code) else {
        return;
    };
    let mut bytes = Vec::with_capacity(FROZEN_HEADER_LEN + payload.len());
    bytes.extend_from_slice(FROZEN_MAGIC);
    bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&(source.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&crate::stdlib::frozen_source_hash(name, source).to_le_bytes());
    bytes.extend_from_slice(&payload);
    // Atomic-ish: temp + rename so concurrent starts never observe a
    // half-written artifact.
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_ok() {
        if std::fs::rename(&tmp, &path).is_ok() {
            prune_stale(name, &path);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Number of frozen modules currently cached. Used by tests.
#[allow(dead_code)]
pub fn len() -> usize {
    CACHE.with(|c| c.borrow().len())
}

/// Drop every cached entry. Used by tests that want a clean
/// baseline; production paths leave the cache to grow.
#[allow(dead_code)]
pub fn clear() {
    CACHE.with(|c| c.borrow_mut().clear());
}

// ---------------------------------------------------------------------
// Keyed results beside the frozen code (a regular expression's compiled
// program, see `_sre._cache_get`): what a pure-Python compiler made from
// its input, kept so a later process takes it instead of compiling again.
//
// Layout: `<cache_dir>/weavepy/<kind>-<CACHE_TAG>-<tag>/<key hash>`, where
// `tag` names the compiler's own version (its sources' hashes), holding the
// magic `WPYR`, the key's and the value's lengths, the key itself (a hash
// collision is a miss) and the value.

const RESULT_MAGIC: &[u8; 4] = b"WPYR";

/// FNV-1a over `bytes` (a stable hash: artifacts outlive the process).
fn stable_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn result_path(kind: &str, tag: u64, key: &[u8]) -> Option<PathBuf> {
    let dir = disk_dir()?
        .parent()?
        .join(format!("{kind}-{}-{tag:016x}", crate::pycache::CACHE_TAG));
    Some(dir.join(format!("{:016x}", stable_hash(key))))
}

/// The value stored for `key` among `kind`'s results of the compiler
/// version `tag`, if any (a damaged or colliding artifact is a miss).
pub fn result_get(kind: &str, tag: u64, key: &[u8]) -> Option<Vec<u8>> {
    let bytes = std::fs::read(result_path(kind, tag, key)?).ok()?;
    let word = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    if bytes.get(0..4)? != RESULT_MAGIC {
        return None;
    }
    let (klen, vlen) = (word(4)?, word(8)?);
    if bytes.len() != 12 + klen + vlen || &bytes[12..12 + klen] != key {
        return None;
    }
    Some(bytes[12 + klen..].to_vec())
}

/// The most results one process stores, and the most a kind's directory
/// takes: a program that builds its patterns from its input (a pattern per
/// word it escapes) would otherwise fill the disk with ones never seen
/// again.
const RESULT_PUTS_PER_PROCESS: u32 = 256;
const RESULT_DIR_ENTRIES: usize = 4096;

/// Store `value` for `key` among `kind`'s results of the compiler version
/// `tag` (best effort: a failed write leaves nothing behind).
pub fn result_put(kind: &str, tag: u64, key: &[u8], value: &[u8]) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static PUTS: AtomicU32 = AtomicU32::new(0);
    static FULL: OnceLock<bool> = OnceLock::new();
    if PUTS.fetch_add(1, Ordering::Relaxed) >= RESULT_PUTS_PER_PROCESS {
        return;
    }
    let Some(path) = result_path(kind, tag, key) else {
        return;
    };
    // (Counted once a process: the cap is approximate across processes.)
    let full = *FULL.get_or_init(|| {
        path.parent()
            .and_then(|d| std::fs::read_dir(d).ok())
            .is_some_and(|d| d.count() >= RESULT_DIR_ENTRIES)
    });
    if full {
        return;
    }
    let (Ok(klen), Ok(vlen)) = (u32::try_from(key.len()), u32::try_from(value.len())) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut bytes = Vec::with_capacity(12 + key.len() + value.len());
    bytes.extend_from_slice(RESULT_MAGIC);
    bytes.extend_from_slice(&klen.to_le_bytes());
    bytes.extend_from_slice(&vlen.to_le_bytes());
    bytes.extend_from_slice(key);
    bytes.extend_from_slice(value);
    // As `write_disk`: a reader never sees a partial artifact.
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    if std::fs::write(&tmp, &bytes).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_returns_fresh_copies() {
        clear();
        let mut code = CodeObject::default();
        code.name = "foo".into();
        insert("foo", &code);
        let got = get("foo").expect("hit");
        assert_eq!(got.name, "foo");
        assert!(get("missing").is_none());
    }

    #[test]
    fn cache_clears_inline_caches_on_clone() {
        use weavepy_compiler::{CacheTable, InlineCache};
        clear();
        let mut code = CodeObject::default();
        code.name = "warmed".into();
        code.caches = CacheTable::with_len(2);
        code.caches.set(0, InlineCache::BinOpAddInt);
        insert("warmed", &code);
        let got = get("warmed").expect("hit");
        // The cloned code's cache must start empty so this
        // interpreter's specializer gets to record fresh
        // fingerprints.
        assert_eq!(got.caches.get(0), InlineCache::Empty);
    }
}
