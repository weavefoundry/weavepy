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
// Layout: `<cache_dir>/weavepy/<kind>-<CACHE_TAG>-<tag>/<hh>/<key hash>`,
// where `tag` names the compiler's own version (its sources' hashes) and
// `hh` is the top byte of the key's hash: 256 shards, each holding at most
// `RESULT_SHARD_ENTRIES` results. A result holds the magic `WPYR`, the
// key's and the value's lengths, the key itself (a hash collision is a
// miss) and the value.

const RESULT_MAGIC: &[u8; 4] = b"WPYR";

/// FNV-1a over `bytes` (a stable hash: artifacts outlive the process).
fn stable_hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Where `kind`'s results of the compiler version `tag` are kept.
fn result_dir(kind: &str, tag: u64) -> Option<PathBuf> {
    Some(
        disk_dir()?
            .parent()?
            .join(format!("{kind}-{}-{tag:016x}", crate::pycache::CACHE_TAG)),
    )
}

/// The file for `key` under `dir`: in the shard its hash's top byte names.
fn result_path(dir: &std::path::Path, key: &[u8]) -> PathBuf {
    let hash = stable_hash(key);
    dir.join(format!("{:02x}", hash >> 56))
        .join(format!("{hash:016x}"))
}

/// The value stored for `key` among `kind`'s results of the compiler
/// version `tag`, if any (a damaged or colliding artifact is a miss).
pub fn result_get(kind: &str, tag: u64, key: &[u8]) -> Option<Vec<u8>> {
    result_get_in(&result_dir(kind, tag)?, key)
}

/// How long a result that is read keeps its modification time: a hit on
/// an older one stamps it with the present, so that the results a shard
/// drops first (see [`make_room`]) are the ones nothing has asked for
/// lately, at one small write a day for each result in use.
const RESULT_REFRESH: std::time::Duration = std::time::Duration::from_hours(24);

fn result_get_in(dir: &std::path::Path, key: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(result_path(dir, key)).ok()?;
    let meta = file.metadata().ok();
    let mut bytes = Vec::with_capacity(meta.as_ref().map_or(0, |m| m.len() as usize) + 1);
    file.read_to_end(&mut bytes).ok()?;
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
    let stale = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > RESULT_REFRESH);
    if stale {
        // (Best effort: a handle opened for reading can't set times on
        // every system, and such a result is then dropped by its age.)
        let _ = file.set_modified(std::time::SystemTime::now());
    }
    Some(bytes[12 + klen..].to_vec())
}

/// The most results one process stores: a program that builds its patterns
/// from its input (a pattern per word it escapes) would otherwise spend its
/// time writing ones never seen again.
const RESULT_PUTS_PER_PROCESS: u32 = 256;

/// The most results a shard holds (so a kind's directory takes at most 256
/// times as many, 4,096): storing one more drops the shard's oldest.
///
/// (An earlier layout kept every result in one directory and stopped
/// storing at 4,096, after counting the directory's entries in every
/// process that had a result to store. A machine that had once seen that
/// many patterns, a test suite's or a fuzzer's, never kept another, so
/// every later process compiled each of its newer patterns again, at ten
/// times what CPython's compile costs, after reading a directory of four
/// thousand names.)
const RESULT_SHARD_ENTRIES: usize = 16;

/// The most files of the earlier layout one process removes (see
/// [`prune_flat_results`]).
const RESULT_PRUNE_PER_PROCESS: usize = 32;

/// Store `value` for `key` among `kind`'s results of the compiler version
/// `tag` (best effort: a failed write leaves nothing behind). Whether the
/// process's next result would be taken: `false` once it has stored its
/// share or when there is no cache directory, so a caller can stop
/// preparing values nothing keeps.
pub fn result_put(kind: &str, tag: u64, key: &[u8], value: &[u8]) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    static PUTS: AtomicU32 = AtomicU32::new(0);
    let puts = PUTS.fetch_add(1, Ordering::Relaxed);
    if puts >= RESULT_PUTS_PER_PROCESS {
        // (Keep the count from wrapping round.)
        PUTS.store(RESULT_PUTS_PER_PROCESS, Ordering::Relaxed);
        return false;
    }
    let Some(dir) = result_dir(kind, tag) else {
        return false;
    };
    result_put_in(&dir, key, value);
    if puts == 0 {
        prune_flat_results(&dir, RESULT_PRUNE_PER_PROCESS);
    }
    puts + 1 < RESULT_PUTS_PER_PROCESS
}

fn result_put_in(dir: &std::path::Path, key: &[u8], value: &[u8]) {
    let (Ok(klen), Ok(vlen)) = (u32::try_from(key.len()), u32::try_from(value.len())) else {
        return;
    };
    let path = result_path(dir, key);
    let Some(shard) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(shard).is_err() {
        return;
    }
    make_room(shard, &path);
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

/// Before a result is written at `path`, drop the oldest results of its
/// shard until the new one fits within [`RESULT_SHARD_ENTRIES`]. (Oldest
/// by modification time, which a read renews once a day: see
/// [`RESULT_REFRESH`].)
fn make_room(shard: &std::path::Path, path: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(shard) else {
        return;
    };
    let mut held: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .map(|e| e.path())
        // (Writing over a result adds none.)
        .filter(|p| p != path)
        .map(|p| {
            let at = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (at, p)
        })
        .collect();
    if held.len() < RESULT_SHARD_ENTRIES {
        return;
    }
    held.sort();
    let over = held.len() + 1 - RESULT_SHARD_ENTRIES;
    for (_, old) in held.into_iter().take(over) {
        let _ = std::fs::remove_file(old);
    }
}

/// Remove up to `limit` results the earlier layout left in `dir` itself
/// (files named by a key's hash, beside the shards), which nothing reads
/// any more. A few at a time, as a directory of thousands takes a while
/// to empty and this runs in a program that has just compiled a pattern.
fn prune_flat_results(dir: &std::path::Path, limit: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let flat = entries.flatten().filter(|e| {
        e.file_name().to_str().is_some_and(|n| {
            let hash = n.split('.').next().unwrap_or("");
            hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        }) && e.file_type().is_ok_and(|t| t.is_file())
    });
    for entry in flat.take(limit) {
        let _ = std::fs::remove_file(entry.path());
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

    /// A directory of this test's own, removed when the guard drops.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "weavepy-result-cache-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch directory");
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `count` distinct keys whose results share a shard.
    fn keys_of_one_shard(count: usize) -> Vec<Vec<u8>> {
        let shard = stable_hash(b"k0") >> 56;
        (0u32..)
            .map(|i| format!("k{i}").into_bytes())
            .filter(|k| stable_hash(k) >> 56 == shard)
            .take(count)
            .collect()
    }

    #[test]
    fn results_round_trip() {
        let scratch = Scratch::new("round-trip");
        assert_eq!(result_get_in(&scratch.0, b"pattern"), None);
        result_put_in(&scratch.0, b"pattern", b"program");
        assert_eq!(
            result_get_in(&scratch.0, b"pattern").as_deref(),
            Some(&b"program"[..])
        );
        // Writing over a result replaces it.
        result_put_in(&scratch.0, b"pattern", b"another");
        assert_eq!(
            result_get_in(&scratch.0, b"pattern").as_deref(),
            Some(&b"another"[..])
        );
        // A file that isn't a result for the key is a miss.
        let damaged = result_path(&scratch.0, b"damaged");
        std::fs::create_dir_all(damaged.parent().expect("shard")).expect("shard");
        std::fs::write(damaged, b"WPYR").expect("write");
        assert_eq!(result_get_in(&scratch.0, b"damaged"), None);
    }

    #[test]
    fn a_full_shard_drops_its_oldest_result() {
        let scratch = Scratch::new("full-shard");
        let keys = keys_of_one_shard(RESULT_SHARD_ENTRIES + 3);
        let hour = std::time::Duration::from_hours(1);
        let now = std::time::SystemTime::now();
        for (i, key) in keys.iter().take(RESULT_SHARD_ENTRIES).enumerate() {
            result_put_in(&scratch.0, key, b"v");
            // The first is the newest, the last the oldest.
            let file = std::fs::File::options()
                .write(true)
                .open(result_path(&scratch.0, key))
                .expect("open");
            file.set_modified(now - hour * (i as u32 + 1))
                .expect("set time");
        }
        // The shard is full: each further result takes the oldest's place.
        for (n, key) in keys.iter().skip(RESULT_SHARD_ENTRIES).enumerate() {
            result_put_in(&scratch.0, key, b"new");
            assert_eq!(result_get_in(&scratch.0, key).as_deref(), Some(&b"new"[..]));
            let oldest = &keys[RESULT_SHARD_ENTRIES - 1 - n];
            assert_eq!(result_get_in(&scratch.0, oldest), None, "{n}");
        }
        // The newest of the first ones are all still there.
        for key in keys.iter().take(RESULT_SHARD_ENTRIES - 3) {
            assert!(result_get_in(&scratch.0, key).is_some());
        }
        let shard = result_path(&scratch.0, &keys[0]);
        let held = std::fs::read_dir(shard.parent().expect("shard"))
            .expect("read")
            .count();
        assert_eq!(held, RESULT_SHARD_ENTRIES);
    }

    #[test]
    fn a_read_renews_an_old_result() {
        let scratch = Scratch::new("renew");
        result_put_in(&scratch.0, b"pattern", b"program");
        let path = result_path(&scratch.0, b"pattern");
        let old = std::time::SystemTime::now() - RESULT_REFRESH * 3;
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(old)
            .expect("set time");
        assert!(result_get_in(&scratch.0, b"pattern").is_some());
        let age = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("time")
            .elapsed()
            .unwrap_or_default();
        // (Where a handle opened for reading can't set times the result
        // keeps its age, and is dropped by it.)
        if cfg!(unix) {
            assert!(age < RESULT_REFRESH, "{age:?}");
        }
    }

    #[test]
    fn the_earlier_layouts_results_are_removed_a_few_at_a_time() {
        let scratch = Scratch::new("flat");
        for i in 0..10u64 {
            std::fs::write(scratch.0.join(format!("{i:016x}")), b"old").expect("write");
        }
        std::fs::write(scratch.0.join("00000000000000ff.tmp.1"), b"old").expect("write");
        result_put_in(&scratch.0, b"pattern", b"program");
        let files = |dir: &std::path::Path| {
            std::fs::read_dir(dir)
                .expect("read")
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .count()
        };
        assert_eq!(files(&scratch.0), 11);
        prune_flat_results(&scratch.0, 4);
        assert_eq!(files(&scratch.0), 7);
        prune_flat_results(&scratch.0, 32);
        assert_eq!(files(&scratch.0), 0);
        // The shards and their results stay.
        assert!(result_get_in(&scratch.0, b"pattern").is_some());
    }
}
