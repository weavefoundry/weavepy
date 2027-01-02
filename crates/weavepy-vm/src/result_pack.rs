//! Keyed results kept across processes beside the frozen code (a regular
//! expression's compiled program, see `_sre._cache_get`): what a compiler
//! written in Python made from its input, which a later process takes
//! instead of compiling again.
//!
//! All of a kind's results are in one file,
//! `<cache_dir>/weavepy/<kind>-<CACHE_TAG>-<tag>.pack`, where `tag` names
//! the compiler's own version (its sources' hashes). A program that
//! compiles a thousand patterns as it starts (a lexer's file name
//! patterns) opens it once, and maps it, where a file for each result
//! took a tenth of its run to open and read them.
//!
//! The file is a header ([`HEAD`] bytes: the magic, the format's version,
//! how many results it holds, and where the next goes), an index of
//! [`SLOTS`] slots that is probed linearly (each a key's 32-bit hash and
//! its record's place in units of 8 bytes, 0 for a free slot), and the
//! records: a checksum, the key's and the value's lengths, the key, and
//! the value. One process at a time writes (it holds a lock on the file);
//! any may read meanwhile, so a reader takes nothing on trust: a record
//! whose checksum, lengths, or key don't fit is a miss. Records are only
//! ever added, until the file holds [`MAX_RESULTS`] of them or
//! [`MAX_BYTES`]: then the newer half moves to the front and the older
//! goes. The file never shrinks, as another process may have it mapped.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

const MAGIC: [u8; 4] = *b"WPYK";
const VERSION: u32 = 1;
const HEAD: usize = 16;
/// Twice [`MAX_RESULTS`]: a probe ends within a few slots.
const SLOTS: usize = 2 * MAX_RESULTS as usize;
const MAX_RESULTS: u32 = 8192;
/// Where the records start.
const DATA: usize = HEAD + SLOTS * 8;
/// The most bytes the file takes.
const MAX_BYTES: usize = 16 << 20;
/// A record's header: its checksum and its two lengths.
const RECORD_HEAD: usize = 12;
/// The longest record kept.
const MAX_RECORD: usize = 1 << 20;

/// The most results one process stores: a program that builds its patterns
/// from its input (a pattern for each word it escapes) would otherwise
/// spend its time writing ones never seen again, and push out the others'.
const PUTS_PER_PROCESS: u32 = 2048;

/// FNV-1a over `bytes` (a stable hash: the file outlives the process), in
/// 32 bits, never 0.
fn key_hash(bytes: &[u8]) -> u32 {
    let h = bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h: u64, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    (((h >> 32) ^ h) as u32).max(1)
}

/// The checksum of a record of `klen` and `vlen` bytes, `body` both.
fn checksum(klen: u32, vlen: u32, body: &[u8]) -> u32 {
    const MIX: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut h = (u64::from(klen) << 32 | u64::from(vlen)).wrapping_mul(MIX);
    let (words, rest) = body.as_chunks::<8>();
    for w in words {
        h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(MIX);
        h ^= h >> 29;
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(MIX);
    }
    (h ^ (h >> 32)) as u32
}

/// The little-endian word at `at`.
fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let w = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(w.try_into().ok()?))
}

/// The slot at `i` as (hash, place).
fn slot(bytes: &[u8], i: usize) -> Option<(u32, u32)> {
    let at = HEAD + i * 8;
    Some((word(bytes, at)?, word(bytes, at + 4)?))
}

/// Where the record of the slot `place` starts.
fn start_of(place: u32) -> usize {
    DATA + (place as usize - 1) * 8
}

/// The `place` of a record that starts at `at` (a multiple of 8).
fn place_of(at: usize) -> u32 {
    ((at - DATA) / 8 + 1) as u32
}

/// The bytes a record of a key and a value of these lengths takes.
fn record_size(klen: usize, vlen: usize) -> usize {
    (RECORD_HEAD + klen + vlen).next_multiple_of(8)
}

/// What a lookup found.
enum Found {
    Value(Vec<u8>),
    Nothing,
    /// The record lies past the bytes given: the file has grown since.
    Beyond,
}

/// The value of `key` in a file whose bytes are `bytes`.
fn find(bytes: &[u8], key: &[u8]) -> Found {
    let hash = key_hash(key);
    for n in 0..SLOTS {
        let Some((h, place)) = slot(bytes, (hash as usize + n) % SLOTS) else {
            return Found::Beyond;
        };
        if place == 0 {
            return Found::Nothing;
        }
        if h == hash {
            let at = start_of(place);
            let Some(vlen) = word(bytes, at + 8) else {
                return Found::Beyond;
            };
            let end = at + RECORD_HEAD + key.len() + vlen as usize;
            if end > bytes.len() && vlen as usize <= MAX_RECORD {
                return Found::Beyond;
            }
            return record(bytes, at)
                .filter(|(k, _)| *k == key)
                .map_or(Found::Nothing, |(_, v)| Found::Value(v));
        }
    }
    Found::Nothing
}

/// The key and the value of the record at `at`, if it's whole. They are
/// copied before they're checked, as another process may be writing there.
fn record(bytes: &[u8], at: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let (sum, klen, vlen) = (word(bytes, at)?, word(bytes, at + 4)?, word(bytes, at + 8)?);
    if klen as usize > MAX_RECORD || vlen as usize > MAX_RECORD {
        return None;
    }
    let from = at + RECORD_HEAD;
    let mut key = bytes
        .get(from..from + klen as usize + vlen as usize)?
        .to_vec();
    if checksum(klen, vlen, &key) != sum {
        return None;
    }
    let value = key.split_off(klen as usize);
    Some((key, value))
}

/// Whether `bytes` start as a pack of this format.
fn is_pack(bytes: &[u8]) -> bool {
    bytes.len() >= DATA && bytes[..4] == MAGIC && word(bytes, 4) == Some(VERSION)
}

/// A mapping of the file at `path`, if that's a pack.
fn open(path: &Path) -> Option<memmap2::Mmap> {
    let file = File::open(path).ok()?;
    // SAFETY: other processes write to the file while it's mapped, which
    // `record` allows for, and none ever shortens it. The mapping outlives
    // the handle: no descriptor stays open for the program to close, or to
    // find in its way.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    is_pack(&map).then_some(map)
}

/// A file of results, as one process reads it.
struct Pack {
    path: PathBuf,
    map: Option<memmap2::Mmap>,
}

impl Pack {
    fn new(path: PathBuf) -> Self {
        let map = open(&path);
        Self { path, map }
    }

    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        for again in [false, true] {
            match find(self.map.as_deref()?, key) {
                Found::Value(v) => return Some(v),
                Found::Nothing => return None,
                Found::Beyond if again => return None,
                Found::Beyond => self.map = open(&self.path),
            }
        }
        None
    }
}

/// Read into `buf` from `at`.
fn read_at(file: &mut File, buf: &mut [u8], at: usize) -> io::Result<()> {
    use io::{Read, Seek};
    file.seek(io::SeekFrom::Start(at as u64))?;
    file.read_exact(buf)
}

/// Write `buf` at `at`.
fn write_at(file: &mut File, buf: &[u8], at: usize) -> io::Result<()> {
    use io::{Seek, Write};
    file.seek(io::SeekFrom::Start(at as u64))?;
    file.write_all(buf)
}

fn header(count: u32, end: usize) -> [u8; HEAD] {
    let mut head = [0; HEAD];
    head[..4].copy_from_slice(&MAGIC);
    head[4..8].copy_from_slice(&VERSION.to_le_bytes());
    head[8..12].copy_from_slice(&count.to_le_bytes());
    head[12..].copy_from_slice(&(end as u32).to_le_bytes());
    head
}

/// Put `hash`'s slot in `index` (the slots' bytes) to `place`; whether the
/// slot was free, and its number.
fn take_slot(index: &mut [u8], hash: u32, place: u32) -> Option<(bool, usize)> {
    for n in 0..SLOTS {
        let i = (hash as usize + n) % SLOTS;
        let (h, at) = (word(index, i * 8)?, word(index, i * 8 + 4)?);
        if at == 0 || h == hash {
            index[i * 8..i * 8 + 4].copy_from_slice(&hash.to_le_bytes());
            index[i * 8 + 4..i * 8 + 8].copy_from_slice(&place.to_le_bytes());
            return Some((at == 0, i));
        }
    }
    None
}

/// Store `value` for `key` in the file at `path`, whose limits are
/// `max_results` and `max_bytes` (smaller ones in tests).
fn store(
    path: &Path,
    key: &[u8],
    value: &[u8],
    max_results: u32,
    max_bytes: usize,
) -> io::Result<()> {
    let size = record_size(key.len(), value.len());
    if key.len() > MAX_RECORD || value.len() > MAX_RECORD || DATA + size > max_bytes {
        return Ok(());
    }
    let open = || {
        File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
    };
    let mut file = match open() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            open()?
        }
        opened => opened?,
    };
    // (Another process is writing: a later one will store this result. A
    // file system without locks does without: readers check every record.)
    if matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)) {
        return Ok(());
    }
    let mut top = vec![0; DATA];
    let whole = read_at(&mut file, &mut top, 0).is_ok() && is_pack(&top);
    let (mut count, mut end) = (0, DATA);
    if whole {
        count = word(&top, 8).unwrap_or(0);
        end = (word(&top, 12).unwrap_or(0) as usize)
            .max(DATA)
            .next_multiple_of(8);
    } else {
        top.fill(0);
    }
    let full = count >= max_results || end + size > max_bytes;
    if full {
        keep_newer_half(&mut file, &mut top, &mut count, &mut end, size, max_bytes)?;
    }
    let mut bytes = Vec::with_capacity(size);
    let (klen, vlen) = (key.len() as u32, value.len() as u32);
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(&klen.to_le_bytes());
    bytes.extend_from_slice(&vlen.to_le_bytes());
    bytes.extend_from_slice(key);
    bytes.extend_from_slice(value);
    let sum = checksum(klen, vlen, &bytes[RECORD_HEAD..]);
    bytes[..4].copy_from_slice(&sum.to_le_bytes());
    bytes.resize(size, 0);
    write_at(&mut file, &bytes, end)?;
    let Some((new, i)) = take_slot(&mut top[HEAD..], key_hash(key), place_of(end)) else {
        return Ok(());
    };
    let head = header(count + u32::from(new), end + size);
    if whole && !full {
        // (The index last: a record it names is there.)
        write_at(&mut file, &head, 0)?;
        let at = HEAD + i * 8;
        return write_at(&mut file, &top[at..at + 8], at);
    }
    top[..HEAD].copy_from_slice(&head);
    write_at(&mut file, &top, 0)
}

/// Move the newer half of the file's records to its front, and forget the
/// older, in `top` (the header and the index) as in the file.
fn keep_newer_half(
    file: &mut File,
    top: &mut [u8],
    count: &mut u32,
    end: &mut usize,
    room: usize,
    max_bytes: usize,
) -> io::Result<()> {
    let mut old = vec![0; *end];
    // (A file shorter than its header says has lost its last records.)
    let len = file.metadata()?.len() as usize;
    let held = len.min(*end);
    read_at(file, &mut old[..held], 0)?;
    let mut records: Vec<(u32, u32)> = (0..SLOTS)
        .filter_map(|i| slot(&old, i))
        .filter(|&(_, place)| place != 0)
        .collect();
    records.sort_unstable_by_key(|&(_, place)| std::cmp::Reverse(place));
    records.truncate(records.len() / 2);
    // (No reader finds a record while they move.)
    top.fill(0);
    write_at(file, &vec![0; SLOTS * 8], HEAD)?;
    let mut data: Vec<u8> = Vec::new();
    (*count, *end) = (0, DATA);
    for (hash, place) in records {
        let at = start_of(place);
        let Some((k, v)) = record(&old, at) else {
            continue;
        };
        let size = record_size(k.len(), v.len());
        if DATA + data.len() + size > max_bytes / 2 || DATA + data.len() + size + room > max_bytes {
            break;
        }
        if take_slot(&mut top[HEAD..], hash, place_of(DATA + data.len())).is_some() {
            let from = data.len();
            data.extend_from_slice(&old[at..at + RECORD_HEAD]);
            data.extend_from_slice(&k);
            data.extend_from_slice(&v);
            data.resize(from + size, 0);
            *count += 1;
        }
    }
    *end += data.len();
    write_at(file, &data, DATA)
}

/// The pack of each kind and compiler version the process has asked for.
static PACKS: Mutex<Vec<(&'static str, u64, Pack)>> = Mutex::new(Vec::new());

/// The value stored for `key` among `kind`'s results of the compiler
/// version `tag`, if any.
pub(crate) fn get(kind: &'static str, tag: u64, key: &[u8]) -> Option<Vec<u8>> {
    // (Another thread has it, perhaps one that a fork left behind: a miss.)
    let mut packs = PACKS.try_lock().ok()?;
    let i = match packs.iter().position(|p| p.0 == kind && p.1 == tag) {
        Some(i) => i,
        None => {
            let path = crate::frozen_code_cache::beside(&file_name(kind, tag))?;
            packs.push((kind, tag, Pack::new(path)));
            packs.len() - 1
        }
    };
    packs[i].2.get(key)
}

fn file_name(kind: &str, tag: u64) -> String {
    format!("{kind}-{}-{tag:016x}.pack", crate::pycache::CACHE_TAG)
}

/// Store `value` for `key` among `kind`'s results of the compiler version
/// `tag` (best effort). Whether the process's next result would be taken:
/// `false` once it has stored its share or when there is no cache
/// directory, so a caller can stop preparing values nothing keeps.
pub(crate) fn put(kind: &'static str, tag: u64, key: &[u8], value: &[u8]) -> bool {
    static PUTS: AtomicU32 = AtomicU32::new(0);
    let puts = PUTS.fetch_add(1, Ordering::Relaxed);
    if puts >= PUTS_PER_PROCESS {
        // (Keep the count from wrapping round.)
        PUTS.store(PUTS_PER_PROCESS, Ordering::Relaxed);
        return false;
    }
    let name = file_name(kind, tag);
    let Some(path) = crate::frozen_code_cache::beside(&name) else {
        return false;
    };
    let _ = store(&path, key, value, MAX_RESULTS, MAX_BYTES);
    if puts == 0 {
        prune_shards(&path.with_extension(""));
    }
    puts + 1 < PUTS_PER_PROCESS
}

/// Remove a few of the directories in `dir`, where earlier builds kept
/// each result in a file of its own, and `dir` itself once it's empty.
fn prune_shards(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten().take(8) {
        let path = entry.path();
        if std::fs::remove_dir_all(&path).is_err() {
            let _ = std::fs::remove_file(&path);
        }
    }
    let _ = std::fs::remove_dir(dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of this test's own, removed when the guard drops.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("weavepy-result-pack-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Scratch(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("deep").join("re.pack")
        }

        fn put(&self, key: &[u8], value: &[u8]) {
            self.put_within(key, value, MAX_RESULTS, MAX_BYTES);
        }

        /// [`store`], again until it's done: it's skipped while the file is
        /// locked, which a process that another test starts just then, with
        /// the file open, does for a moment.
        fn put_within(&self, key: &[u8], value: &[u8], results: u32, bytes: usize) {
            for _ in 0..1000 {
                store(&self.file(), key, value, results, bytes).expect("store");
                if self.get(key).as_deref() == Some(value) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("never stored");
        }

        fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
            Pack::new(self.file()).get(key)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn results_round_trip() {
        let s = Scratch::new("round-trip");
        assert_eq!(s.get(b"pattern"), None);
        s.put(b"pattern", b"program");
        s.put(b"", b"");
        s.put(b"long", &[7; 5000]);
        assert_eq!(s.get(b"pattern").as_deref(), Some(&b"program"[..]));
        assert_eq!(s.get(b"").as_deref(), Some(&b""[..]));
        assert_eq!(s.get(b"long"), Some(vec![7; 5000]));
        assert_eq!(s.get(b"other"), None);
        // Storing again replaces.
        s.put(b"pattern", b"another");
        assert_eq!(s.get(b"pattern").as_deref(), Some(&b"another"[..]));
    }

    #[test]
    fn a_reader_finds_what_was_stored_since_it_opened() {
        let s = Scratch::new("grows");
        s.put(b"a", b"1");
        let mut pack = Pack::new(s.file());
        assert!(pack.get(b"a").is_some());
        s.put(b"b", &vec![9; 100_000]);
        assert_eq!(pack.get(b"b"), Some(vec![9; 100_000]));
        assert_eq!(pack.get(b"a").as_deref(), Some(&b"1"[..]));
    }

    #[test]
    fn damage_is_a_miss() {
        let s = Scratch::new("damage");
        s.put(b"pattern", b"program");
        s.put(b"second", b"kept");
        let mut bytes = std::fs::read(s.file()).expect("read");
        bytes[DATA + RECORD_HEAD + 8] ^= 1;
        std::fs::write(s.file(), &bytes).expect("write");
        assert_eq!(s.get(b"pattern"), None);
        assert_eq!(s.get(b"second").as_deref(), Some(&b"kept"[..]));
        // A wild slot, a file cut short, and one that is no pack at all.
        let i = key_hash(b"second") as usize % SLOTS;
        bytes[HEAD + i * 8 + 4..HEAD + i * 8 + 8].fill(0xff);
        std::fs::write(s.file(), &bytes).expect("write");
        assert_eq!(s.get(b"second"), None);
        std::fs::write(s.file(), &bytes[..DATA]).expect("write");
        assert_eq!(s.get(b"pattern"), None);
        std::fs::write(s.file(), b"junk").expect("write");
        assert_eq!(s.get(b"pattern"), None);
        // It's made afresh by the next result stored.
        s.put(b"pattern", b"program");
        assert_eq!(s.get(b"pattern").as_deref(), Some(&b"program"[..]));
    }

    #[test]
    fn a_full_file_keeps_its_newer_half() {
        let s = Scratch::new("full");
        let key = |i: u32| format!("key {i}").into_bytes();
        for i in 0..=100 {
            s.put_within(&key(i), &key(i), 100, MAX_BYTES);
        }
        for i in 0..=100 {
            assert_eq!(s.get(&key(i)), (i >= 50).then(|| key(i)), "{i}");
        }
        // By its size as well.
        let size = std::fs::metadata(s.file()).expect("size").len() as usize;
        let max = size + 3 * 10_000;
        for i in 200..230 {
            s.put_within(&key(i), &[1; 10_000], MAX_RESULTS, max);
        }
        let now = std::fs::metadata(s.file()).expect("size").len() as usize;
        assert!(now <= max, "{now} > {max}");
    }

    #[test]
    fn writers_at_once_leave_whole_records() {
        let s = Scratch::new("writers");
        s.put(b"first", b"0");
        std::thread::scope(|scope| {
            for t in 0..4u32 {
                let file = s.file();
                scope.spawn(move || {
                    for i in 0..50u32 {
                        let k = format!("{t} {i}").into_bytes();
                        store(&file, &k, &k.repeat(20), 64, MAX_BYTES).expect("store");
                    }
                });
            }
        });
        for t in 0..4u32 {
            for i in 0..50u32 {
                let k = format!("{t} {i}").into_bytes();
                assert!(s.get(&k).is_none_or(|v| v == k.repeat(20)));
            }
        }
        s.put(b"last", b"1");
        assert_eq!(s.get(b"last").as_deref(), Some(&b"1"[..]));
    }

    #[test]
    fn the_earlier_layouts_directories_are_removed_a_few_at_a_time() {
        let s = Scratch::new("shards");
        for i in 0..20 {
            let shard = s.0.join(format!("{i:02x}"));
            std::fs::create_dir_all(&shard).expect("shard");
            std::fs::write(shard.join("old"), b"old").expect("write");
        }
        let left = || std::fs::read_dir(&s.0).map_or(0, Iterator::count);
        for expected in [12, 4, 0] {
            prune_shards(&s.0);
            assert_eq!(left(), expected);
        }
        assert!(!s.0.exists());
    }
}
