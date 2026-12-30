//! The native `_sre` module: WeavePy's faithful port of CPython's
//! secret-labs regular-expression engine (RFC 0035).
//!
//! This is a direct, line-for-line translation of the backtracking
//! matcher in CPython 3.13's `Modules/_sre/sre_lib.h` (the `SRE(match)`
//! / `SRE(count)` / `SRE(charset)` / `SRE(search)` templated
//! functions). It consumes the exact same compiled int-code emitted by
//! the frozen Python `re._compiler`, so behaviour — including
//! lookaround, backreferences, atomic groups, possessive quantifiers,
//! conditional groups and the precise greedy/lazy backtracking order —
//! matches CPython.
//!
//! The public Python surface (`Pattern` / `Match` objects, `sub`,
//! `split`, `finditer`, …) lives in the frozen `re` package; this
//! module only exposes the primitive matching core plus the
//! case-folding helpers the compiler needs.
//!
//! Strings are matched over code-point arrays, so every position
//! returned (group spans, `pos`, `endpos`) is a Python code-point
//! index, exactly like CPython. Byte patterns are matched over the raw
//! byte values (each byte widened to a `u32`).

use crate::error::{runtime_error, type_error, value_error, RuntimeError};
use crate::import::ModuleCache;
use crate::object::{BuiltinFn, DictData, DictKey, Object, PyModule};
use crate::shared_value::{SharedStr, ThinArc};
use crate::sync::Rc;
use crate::sync::RefCell;

// ---------------------------------------------------------------------------
// Constants (mirrors re/_constants.py and sre_constants.h)
// ---------------------------------------------------------------------------

pub const MAGIC: i64 = 20_230_612;
pub const CODESIZE: i64 = 4;
/// `SRE_MAXREPEAT` — the "unlimited" sentinel for `{m,}` style repeats.
const MAXREPEAT: u32 = 4_294_967_295;
const MAXREPEAT_I64: i64 = 4_294_967_295;
/// `SRE_MAXGROUPS`.
const MAXGROUPS: i64 = 2_147_483_647 / 2;

// Opcodes — indices into re/_constants.py OPCODES (after trimming
// MIN_REPEAT / MAX_REPEAT, which never reach the compiled code).
const OP_FAILURE: u32 = 0;
const OP_SUCCESS: u32 = 1;
const OP_ANY: u32 = 2;
const OP_ANY_ALL: u32 = 3;
const OP_ASSERT: u32 = 4;
const OP_ASSERT_NOT: u32 = 5;
const OP_AT: u32 = 6;
const OP_BRANCH: u32 = 7;
const OP_CATEGORY: u32 = 8;
const OP_CHARSET: u32 = 9;
const OP_BIGCHARSET: u32 = 10;
const OP_GROUPREF: u32 = 11;
const OP_GROUPREF_EXISTS: u32 = 12;
const OP_IN: u32 = 13;
const OP_INFO: u32 = 14;
const OP_JUMP: u32 = 15;
const OP_LITERAL: u32 = 16;
const OP_MARK: u32 = 17;
const OP_MAX_UNTIL: u32 = 18;
const OP_MIN_UNTIL: u32 = 19;
const OP_NOT_LITERAL: u32 = 20;
const OP_NEGATE: u32 = 21;
const OP_RANGE: u32 = 22;
const OP_REPEAT: u32 = 23;
const OP_REPEAT_ONE: u32 = 24;
#[allow(dead_code)] // appears only in parser output, never in compiled code
const OP_SUBPATTERN: u32 = 25;
const OP_MIN_REPEAT_ONE: u32 = 26;
const OP_ATOMIC_GROUP: u32 = 27;
const OP_POSSESSIVE_REPEAT: u32 = 28;
const OP_POSSESSIVE_REPEAT_ONE: u32 = 29;
const OP_GROUPREF_IGNORE: u32 = 30;
const OP_IN_IGNORE: u32 = 31;
const OP_LITERAL_IGNORE: u32 = 32;
const OP_NOT_LITERAL_IGNORE: u32 = 33;
const OP_GROUPREF_LOC_IGNORE: u32 = 34;
const OP_IN_LOC_IGNORE: u32 = 35;
const OP_LITERAL_LOC_IGNORE: u32 = 36;
const OP_NOT_LITERAL_LOC_IGNORE: u32 = 37;
const OP_GROUPREF_UNI_IGNORE: u32 = 38;
const OP_IN_UNI_IGNORE: u32 = 39;
const OP_LITERAL_UNI_IGNORE: u32 = 40;
const OP_NOT_LITERAL_UNI_IGNORE: u32 = 41;
const OP_RANGE_UNI_IGNORE: u32 = 42;

// INFO block flags.
const SRE_INFO_PREFIX: u32 = 1;
const SRE_INFO_LITERAL: u32 = 2;
const SRE_INFO_CHARSET: u32 = 4;

// AT codes.
const AT_BEGINNING: u32 = 0;
const AT_BEGINNING_LINE: u32 = 1;
const AT_BEGINNING_STRING: u32 = 2;
const AT_BOUNDARY: u32 = 3;
const AT_NON_BOUNDARY: u32 = 4;
const AT_END: u32 = 5;
const AT_END_LINE: u32 = 6;
const AT_END_STRING: u32 = 7;
const AT_LOC_BOUNDARY: u32 = 8;
const AT_LOC_NON_BOUNDARY: u32 = 9;
const AT_UNI_BOUNDARY: u32 = 10;
const AT_UNI_NON_BOUNDARY: u32 = 11;

// Category codes.
const CAT_DIGIT: u32 = 0;
const CAT_NOT_DIGIT: u32 = 1;
const CAT_SPACE: u32 = 2;
const CAT_NOT_SPACE: u32 = 3;
const CAT_WORD: u32 = 4;
const CAT_NOT_WORD: u32 = 5;
const CAT_LINEBREAK: u32 = 6;
const CAT_NOT_LINEBREAK: u32 = 7;
const CAT_LOC_WORD: u32 = 8;
const CAT_LOC_NOT_WORD: u32 = 9;
const CAT_UNI_DIGIT: u32 = 10;
const CAT_UNI_NOT_DIGIT: u32 = 11;
const CAT_UNI_SPACE: u32 = 12;
const CAT_UNI_NOT_SPACE: u32 = 13;
const CAT_UNI_WORD: u32 = 14;
const CAT_UNI_NOT_WORD: u32 = 15;
const CAT_UNI_LINEBREAK: u32 = 16;
const CAT_UNI_NOT_LINEBREAK: u32 = 17;

/// Guards against unbounded native recursion on pathological patterns
/// (CPython uses a heap-allocated context stack; we recurse on the
/// Rust stack, growing it in segments via `stacker`, and bail out
/// with an error rather than crash). CPython has no comparable limit,
/// so this must comfortably clear the linear-depth cases its suite
/// exercises — `(x)*` over 50k characters, `(a|b)*?c` over 20k
/// (test_re test_stack_overflow / test_bug_418626); the bound only
/// exists to stop runaway exponential blowups eating all memory.
const MAX_DEPTH: u32 = 200_000;

// ---------------------------------------------------------------------------
// Compiled-pattern registry
// ---------------------------------------------------------------------------

pub(crate) struct CompiledCode {
    /// What a match at a position needs there, where that is known: worked
    /// out at the first one asked for.
    start: std::sync::OnceLock<Option<StartGate>>,
    pub(crate) code: Vec<u32>,
    pub(crate) groups: usize,
    /// Per code position, the index in `tables` of the Latin-1 membership
    /// table of the character set starting there ([`NO_TABLE`] for none).
    table_of: Vec<u32>,
    tables: Vec<[u64; 4]>,
    /// Per table, its bytes when there are at most three.
    few: Vec<Few>,
    /// The pattern's literal prefix (its `INFO` block's, two bytes or
    /// more), ready to be found in a byte subject (see
    /// [`prefix_finder`]).
    prefix_finder: Option<memchr::memmem::Finder<'static>>,
    /// Per code position, the index in `quick_ranges` of the tests of the
    /// assertion body starting there when it is one character test or an
    /// alternation of such tests ([`NO_TABLE`] for none; see
    /// [`quick_asserts`]).
    quick_of: Vec<u32>,
    /// Each quick assertion body's slice of `quick_tests`.
    quick_ranges: Vec<(u32, u32)>,
    quick_tests: Vec<QuickTest>,
    /// Each quick assertion body's Latin-1 verdicts (see
    /// [`quick_tables`]).
    quick_tables: Vec<QuickTable>,
    /// Per code position, the index in `alt_ranges` of the requirements
    /// of the `BRANCH` alternative whose body starts there ([`NO_TABLE`]
    /// for none; see [`alternative_reqs`]).
    alt_of: Vec<u32>,
    /// Each alternative's slice of `alt_reqs`.
    alt_ranges: Vec<(u32, u32)>,
    alt_reqs: Vec<Req>,
    /// Each alternative's conditions as tables, when they allow (see
    /// [`AltGate`]).
    alt_gates: Vec<Option<AltGate>>,
    /// Per code position, the index in `branch_gate_ranges` of the gates
    /// of the `BRANCH` there, one an alternative, when every alternative
    /// has one ([`NO_TABLE`] for none; see [`branch_gates`]).
    branch_gates: Vec<u32>,
    branch_gate_ranges: Vec<(u32, u32)>,
    branch_gate_list: Vec<AltGate>,
    /// Per code position, the index in `branch_tables` of the Latin-1
    /// characters some alternative of the `BRANCH` there might start with
    /// ([`NO_TABLE`] for none; see [`branch_tables`]).
    branch_of: Vec<u32>,
    branch_tables: Vec<[u64; 4]>,
    branch_few: Vec<Few>,
    /// Per code position, whether the `BRANCH` there has a requirement at
    /// the start of every alternative, so that it needs one of them (see
    /// [`Matcher::branch_first`]), worked out once rather than at each
    /// repeat's start.
    branch_needs: Vec<bool>,
    /// Per code position, the index in `lazy_halts` of the Latin-1
    /// characters that end the plain steps of the `MIN_REPEAT_ONE` there
    /// ([`NO_TABLE`] for none; see [`lazy_halts`]).
    lazy_of: Vec<u32>,
    lazy_halts: Vec<[u64; 4]>,
    lazy_few: Vec<Few>,
    /// Per code position, whether a `REPEAT` whose skip word is there has
    /// a `MARK` in its body (see [`Matcher::repeat_body_has_mark`]), worked
    /// out once rather than at each repeat's start.
    marked_repeat: Vec<bool>,
    /// Per code position, for a `REPEAT` whose skip word is there and whose
    /// `MAX_UNTIL` body is one single-character test after any zero-width
    /// lookarounds at the current position with quick bodies
    /// (`(?:(?!=|:)\S)*`), that test's position ([`NO_TABLE`] for none):
    /// the iterative driver steps such a body a character at a time
    /// without matching it whole (see [`Matcher::max_until_iterative`]).
    single_test: Vec<u32>,
    /// Whether the pattern was a `str` (`Some(true)`) or a bytes-like
    /// object (`Some(false)`); `None` for a pattern compiled from a parsed
    /// tree (`re.Scanner`), which, like CPython's, accepts either subject.
    pub(crate) is_str: Option<bool>,
    /// The start-position prefilter of the pattern's searches.
    pre: Prefilter,
    /// For a pattern that is a literal, any text and a literal at the end
    /// of the string (`(?s:.*\.py)\Z` and `(?s:test.*\.py)\Z`, what
    /// `fnmatch` makes of `*.py` and `test*.py`), the two literals: a
    /// match is then the subject starting with one and ending with the
    /// other (see [`dotall_shape`]).
    shape: Option<DotallShape>,
}

impl CompiledCode {
    /// Whether no match can begin at `pos`, where `subject` has a character,
    /// for the characters there and before it (see [`StartGate`]).
    #[inline(always)]
    pub(crate) fn refuses<C: SreChar>(&self, subject: &[C], pos: usize) -> bool {
        match self.start.get() {
            Some(gate) => gate.as_ref().is_some_and(|g| g.refuses(subject, pos)),
            None => self.make_gate().is_some_and(|g| g.refuses(subject, pos)),
        }
    }

    #[cold]
    #[inline(never)]
    fn make_gate(&self) -> Option<&StartGate> {
        let make = || {
            start_gate(
                &self.code,
                &self.table_of,
                &self.tables,
                &self.quick_of,
                &self.quick_tables,
            )
        };
        self.start.get_or_init(make).as_ref()
    }
}

/// See [`CompiledCode::shape`].
struct DotallShape {
    prefix: Box<[u32]>,
    suffix: Box<[u32]>,
}

/// The literals of a pattern whose code is exactly a literal, a greedy
/// repeat of any character, zero or more times, a literal and the end of
/// the string, with no group and at least one literal character:
/// `(?s:A.*B)\Z`, which `fnmatch.translate` makes of `A*B`. Its match
/// at a position is the rest of the subject, when that starts with `A`,
/// ends with `B` and holds both: the backtracking walk the matcher takes
/// for it (the repeat runs to the end, then gives back one character at
/// a time until `B` fits) finds that answer or none.
fn dotall_shape(code: &[u32], groups: usize) -> Option<DotallShape> {
    if groups != 0 || code.first() != Some(&OP_INFO) {
        return None;
    }
    let literals = |k: &mut usize| -> Option<Box<[u32]>> {
        let mut lit = Vec::new();
        while code.get(*k) == Some(&OP_LITERAL) {
            lit.push(*code.get(*k + 1)?);
            *k += 2;
        }
        Some(lit.into_boxed_slice())
    };
    let mut k = 1 + *code.get(1)? as usize;
    let prefix = literals(&mut k)?;
    // `REPEAT_ONE skip 0 MAXREPEAT ANY_ALL SUCCESS`.
    if code.get(k..k + 6)? != [OP_REPEAT_ONE, 5, 0, MAXREPEAT, OP_ANY_ALL, OP_SUCCESS] {
        return None;
    }
    k += 6;
    let suffix = literals(&mut k)?;
    (prefix.len() + suffix.len() != 0 && code.get(k..)? == [OP_AT, AT_END_STRING, OP_SUCCESS])
        .then_some(DotallShape { prefix, suffix })
}

/// Process-global compiled-pattern registry.
///
/// RFC 0039 (WS1): worker threads share the parent's compiled
/// patterns, so the registry must be process-wide rather than
/// thread-local — otherwise a pattern compiled on the main thread
/// yields `_sre.exec: invalid pattern handle` the moment a worker
/// thread tries to `exec` it (e.g. `threading`/`logging` module-level
/// regexes used from a `Thread.run`). Handles are indices that only
/// ever grow, so they stay valid across threads; `CompiledCode` is
/// immutable after compilation, so sharing it is race-free. Entries are
/// never removed, so each one is leaked once and shared by reference.
fn registry() -> &'static parking_lot::Mutex<Vec<&'static CompiledCode>> {
    static REGISTRY: std::sync::OnceLock<parking_lot::Mutex<Vec<&'static CompiledCode>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| parking_lot::Mutex::new(Vec::new()))
}

/// Lock-free handle lookup: chunks of entries, allocated on demand and
/// never freed, published with release stores (registration is
/// serialized by the registry lock).
const CHUNK_BITS: usize = 10;
const CHUNK: usize = 1 << CHUNK_BITS;
const CHUNKS: usize = 4096;

type Chunk = [std::sync::atomic::AtomicPtr<CompiledCode>; CHUNK];

static LOOKUP: [std::sync::atomic::AtomicPtr<Chunk>; CHUNKS] =
    [const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; CHUNKS];

fn publish(idx: usize, cc: &'static CompiledCode) {
    use std::sync::atomic::{AtomicPtr, Ordering};
    let Some(slot) = LOOKUP.get(idx >> CHUNK_BITS) else {
        return;
    };
    let mut chunk = slot.load(Ordering::Acquire);
    if chunk.is_null() {
        let fresh: Box<Chunk> = Box::new([const { AtomicPtr::new(std::ptr::null_mut()) }; CHUNK]);
        chunk = Box::into_raw(fresh);
        slot.store(chunk, Ordering::Release);
    }
    // SAFETY: chunks are never freed.
    let chunk = unsafe { &*chunk };
    chunk[idx & (CHUNK - 1)].store(std::ptr::from_ref(cc).cast_mut(), Ordering::Release);
}

/// A substring searcher for the literal prefix in `code`'s `INFO` block,
/// when it is two bytes or more: a search of a byte subject asks it for
/// the next place the whole prefix stands, where the scan for the
/// prefix's first character stopped at each of that character's
/// occurrences to compare the rest (`re.sub("ag", "X", dna)` stopped at
/// every `a`). A prefix with a character past Latin-1 can't stand in a
/// byte subject, and keeps the scan.
fn prefix_finder(code: &[u32]) -> Option<memchr::memmem::Finder<'static>> {
    if code.first() != Some(&OP_INFO) || code.get(2)? & SRE_INFO_PREFIX == 0 {
        return None;
    }
    let len = *code.get(5)? as usize;
    if len < 2 {
        return None;
    }
    let bytes = code
        .get(7..7 + len)?
        .iter()
        .map(|&c| u8::try_from(c).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some(memchr::memmem::Finder::new(&bytes).into_owned())
}

/// Register compiled code; the handle indexes the registry.
pub(crate) fn register_code(code: Vec<u32>, groups: usize, is_str: Option<bool>) -> i64 {
    let (table_of, tables) = set_tables(&code);
    let (quick_of, quick_ranges, quick_tests) = quick_asserts(&code);
    let quick_tables = quick_tables(&code, &table_of, &tables, &quick_ranges, &quick_tests);
    let (alt_of, alt_ranges, alt_reqs) = alternative_reqs(&code, &quick_of);
    let branch_needs = branch_needs(&code, &alt_of, &alt_ranges, &alt_reqs);
    let alt_gates = alt_gates(
        &code,
        &table_of,
        &tables,
        &quick_tables,
        &quick_of,
        &alt_ranges,
        &alt_reqs,
    );
    let (branch_gates, branch_gate_ranges, branch_gate_list) =
        branch_gates(&code, &table_of, &tables, &alt_of, &alt_gates);
    let (branch_of, branch_tables) = branch_tables(&code, &alt_of, &alt_ranges, &alt_reqs);
    let (lazy_of, lazy_halts) = lazy_halts(&code, &table_of, &tables);
    let lazy_few = few_of(&lazy_halts);
    let marked_repeat = marked_repeats(&code);
    let single_test = single_char_bodies(&code, &quick_of);
    let pre = Prefilter::new(&code);
    let few = few_of(&tables);
    let branch_few = few_of(&branch_tables);
    let prefix_finder = prefix_finder(&code);
    let shape = dotall_shape(&code, groups);
    let cc: &'static CompiledCode = Box::leak(Box::new(CompiledCode {
        start: std::sync::OnceLock::new(),
        code,
        groups,
        table_of,
        tables,
        few,
        prefix_finder,
        quick_of,
        quick_ranges,
        quick_tests,
        quick_tables,
        alt_of,
        alt_ranges,
        alt_reqs,
        alt_gates,
        branch_gates,
        branch_gate_ranges,
        branch_gate_list,
        branch_of,
        branch_tables,
        branch_few,
        branch_needs,
        lazy_of,
        lazy_halts,
        lazy_few,
        marked_repeat,
        single_test,
        is_str,
        pre,
        shape,
    }));
    let mut reg = registry().lock();
    reg.push(cc);
    let idx = reg.len() - 1;
    publish(idx, cc);
    idx as i64
}

/// [`CompiledCode::marked_repeat`]: for each word after a `REPEAT` opcode's
/// value (a real repeat's skip word, or a data word that happens to equal
/// the opcode, whose entry nothing reads), whether the body it skips over
/// holds a `MARK`.
fn marked_repeats(code: &[u32]) -> Vec<bool> {
    let mut out = vec![false; code.len()];
    for at in 1..code.len() {
        if code[at - 1] != OP_REPEAT {
            continue;
        }
        let skip = code[at] as usize;
        let start = at + 3;
        let end = (at + skip).min(code.len());
        out[at] = start <= end && code_range_has_mark(code, start, end);
    }
    out
}

/// [`CompiledCode::single_test`]: for each word after a `REPEAT` opcode's
/// value whose repeat is greedy (`MAX_UNTIL`), the position of its body's
/// one consuming op when the body is that op after lookarounds at the
/// current position (`back` 0) with quick bodies (see [`quick_asserts`]):
/// a `LITERAL`, `NOT_LITERAL` or their case-folding forms, `ANY`,
/// `ANY_ALL` or `IN`, which [`Matcher::count`] tests one character of.
fn single_char_bodies(code: &[u32], quick_of: &[u32]) -> Vec<u32> {
    let mut out = vec![NO_TABLE; code.len()];
    for at in 1..code.len() {
        if code[at - 1] != OP_REPEAT {
            continue;
        }
        let until = at + code[at] as usize;
        if code.get(until) != Some(&OP_MAX_UNTIL) {
            continue;
        }
        let mut pos = at + 3;
        // The lookarounds first.
        while pos < until && matches!(code[pos], OP_ASSERT | OP_ASSERT_NOT) {
            let (Some(&skip), Some(&back)) = (code.get(pos + 1), code.get(pos + 2)) else {
                break;
            };
            if back != 0 || quick_of.get(pos + 3).is_none_or(|&q| q == NO_TABLE) {
                break;
            }
            pos += 1 + skip as usize;
        }
        if pos >= until {
            continue;
        }
        let next = match code[pos] {
            OP_ANY | OP_ANY_ALL => pos + 1,
            OP_LITERAL
            | OP_NOT_LITERAL
            | OP_LITERAL_IGNORE
            | OP_NOT_LITERAL_IGNORE
            | OP_LITERAL_UNI_IGNORE
            | OP_NOT_LITERAL_UNI_IGNORE
            | OP_LITERAL_LOC_IGNORE
            | OP_NOT_LITERAL_LOC_IGNORE => pos + 2,
            OP_IN => match code.get(pos + 1) {
                Some(&skip) => pos + 1 + skip as usize,
                None => continue,
            },
            _ => continue,
        };
        if next == until {
            out[at] = pos as u32;
        }
    }
    out
}

/// One test of a quick assertion body (see [`quick_asserts`]).
#[derive(Clone, Copy)]
enum QuickTest {
    /// The character at the position meets this requirement.
    Char(TailFirst),
    /// The position is this `AT` position.
    At(u32),
}

/// The assertion bodies in `code` that test one character (a literal or
/// a set, possibly case-folded) or a position (`AT`), or an alternation
/// of such tests, as lists the matcher evaluates in place instead of
/// entering itself (such a body sets no marks): textwrap's word splitter
/// asserts this way at every character (`(?=\s|\Z)`,
/// `(?<=[\w!"'&.,?])`). As for [`set_tables`], every word equal to an
/// assertion opcode is tried; the matcher only consults real bodies.
fn quick_asserts(code: &[u32]) -> (Vec<u32>, Vec<(u32, u32)>, Vec<QuickTest>) {
    // One test at `op`, and the op after it.
    let one = |op: usize| -> Option<(QuickTest, usize)> {
        match *code.get(op)? {
            OP_AT => Some((QuickTest::At(*code.get(op + 1)?), op + 2)),
            OP_LITERAL | OP_LITERAL_IGNORE | OP_LITERAL_UNI_IGNORE => {
                code.get(op + 1)?;
                Some((QuickTest::Char(Matcher::<u8>::item_first(code, op)), op + 2))
            }
            OP_IN | OP_IN_IGNORE | OP_IN_UNI_IGNORE => {
                let skip = *code.get(op + 1)? as usize;
                if skip < 2 || code.get(op + 1 + skip - 1) != Some(&OP_FAILURE) {
                    return None;
                }
                Some((
                    QuickTest::Char(Matcher::<u8>::item_first(code, op)),
                    op + 1 + skip,
                ))
            }
            _ => None,
        }
    };
    let body_tests = |body: usize| -> Option<Vec<QuickTest>> {
        if *code.get(body)? != OP_BRANCH {
            let (t, next) = one(body)?;
            return (*code.get(next)? == OP_SUCCESS).then(|| vec![t]);
        }
        // `<BRANCH> (<skip> <test> <JUMP> <to tail>)* <0>`, the tail the
        // body's end.
        let mut tests = Vec::new();
        let mut alt = body + 1;
        let mut tail = None;
        while *code.get(alt)? != 0 {
            let (t, next) = one(alt + 1)?;
            if *code.get(next)? != OP_JUMP {
                return None;
            }
            let to = next + 1 + *code.get(next + 1)? as usize;
            if tail.is_some_and(|t| t != to) {
                return None;
            }
            tail = Some(to);
            tests.push(t);
            alt += *code.get(alt)? as usize;
        }
        (*code.get(tail?)? == OP_SUCCESS).then_some(tests)
    };
    let mut quick_of = vec![NO_TABLE; code.len()];
    let mut ranges = Vec::new();
    let mut tests = Vec::new();
    for (i, &op) in code.iter().enumerate() {
        // <ASSERT|ASSERT_NOT> <skip> <back> <body...>
        if !matches!(op, OP_ASSERT | OP_ASSERT_NOT) {
            continue;
        }
        let body = i + 3;
        if body >= code.len() || quick_of[body] != NO_TABLE {
            continue;
        }
        if let Some(list) = body_tests(body) {
            quick_of[body] = ranges.len() as u32;
            ranges.push((tests.len() as u32, (tests.len() + list.len()) as u32));
            tests.extend(list);
        }
    }
    (quick_of, ranges, tests)
}

/// A quick assertion body's verdict for the Latin-1 character at the
/// position, worked out once: whether one of its character tests holds
/// for it (`chars`), and whether it has an `AT` test, which a character
/// none of them takes leaves to decide. `exact` is false when a test
/// didn't evaluate cleanly, and the matcher then tries each test.
#[derive(Clone, Copy)]
struct QuickTable {
    chars: [u64; 4],
    has_at: bool,
    /// Whether every `AT` test is `\Z` (`AT_END_STRING`), which no
    /// position before the end passes.
    end_only: bool,
    exact: bool,
}

/// [`QuickTable`]s of the bodies `ranges` slices out of `tests`, the
/// character sets' Latin-1 tables (`table_of`, `tables`) at hand.
fn quick_tables(
    code: &[u32],
    table_of: &[u32],
    tables: &[[u64; 4]],
    ranges: &[(u32, u32)],
    tests: &[QuickTest],
) -> Vec<QuickTable> {
    ranges
        .iter()
        .map(|&(from, to)| {
            let mut q = QuickTable {
                chars: [0; 4],
                has_at: false,
                end_only: true,
                exact: true,
            };
            for t in &tests[from as usize..to as usize] {
                match *t {
                    QuickTest::At(code) => {
                        q.has_at = true;
                        q.end_only &= code == AT_END_STRING;
                    }
                    QuickTest::Char(first) => match first_table(code, table_of, tables, first) {
                        Some(t) => {
                            for (w, b) in q.chars.iter_mut().zip(t) {
                                *w |= b;
                            }
                        }
                        None => q.exact = false,
                    },
                }
            }
            q
        })
        .collect()
}

/// The Latin-1 characters that pass the character test `first`, as
/// `Matcher::simple_can_start` tests one (the character sets' tables,
/// `table_of` and `tables`, at hand); `None` for a test that doesn't
/// evaluate cleanly, or none.
fn first_table(
    code: &[u32],
    table_of: &[u32],
    tables: &[[u64; 4]],
    first: TailFirst,
) -> Option<[u64; 4]> {
    // Whether the set at `set` holds `ch`, through its table when it has
    // one.
    let in_set = |set: usize, ch: u32| -> Option<bool> {
        match table_of.get(set) {
            Some(&t) if t != NO_TABLE && ch < 256 => {
                Some(tables[t as usize][(ch >> 6) as usize] & (1 << (ch & 63)) != 0)
            }
            _ => charset_checked(code, set, ch),
        }
    };
    let mut t = [0u64; 4];
    for ch in 0..256u32 {
        let hit = match first {
            TailFirst::Literal(c) => ch == c,
            TailFirst::LiteralIgnore(c) => lower_ascii(ch) == c,
            TailFirst::LiteralUniIgnore(c) => lower_unicode(ch) == c,
            TailFirst::Set(set) => in_set(set, ch)?,
            TailFirst::SetIgnore(set) => in_set(set, lower_ascii(ch))?,
            TailFirst::SetUniIgnore(set) => in_set(set, lower_unicode(ch))?,
            TailFirst::Any | TailFirst::Branch(_) => return None,
        };
        if hit {
            t[(ch >> 6) as usize] |= 1 << (ch & 63);
        }
    }
    Some(t)
}

/// [`CompiledCode::lazy_halts`]: for each word of `code` equal to
/// `MIN_REPEAT_ONE` (data as well as ops: the matcher consults real ones
/// only), the Latin-1 characters at which a lazy repeat may stop: those
/// its tail could start with, and those its item doesn't match. At any
/// other, trying the tail fails and the repeat takes one more item, so
/// the matcher goes straight to the first of them (`".*?"`,
/// `.*?(?:\r\n|\n|$)`), where it tried the tail at every character.
fn lazy_halts(code: &[u32], table_of: &[u32], tables: &[[u64; 4]]) -> (Vec<u32>, Vec<[u64; 4]>) {
    let mut of = Vec::new();
    let mut halts: Vec<[u64; 4]> = Vec::new();
    for (op, _) in code
        .iter()
        .enumerate()
        .filter(|(_, &word)| word == OP_MIN_REPEAT_ONE)
    {
        // <MIN_REPEAT_ONE> <skip> <min> <max> <item> <SUCCESS> <tail>
        let halt = || -> Option<[u64; 4]> {
            let tail = (op + 1).checked_add(*code.get(op + 1)? as usize)?;
            let item = item_table(code, table_of, tables, op + 4)?;
            let mut halt = may_start(code, table_of, tables, tail, 0)?;
            for (h, i) in halt.iter_mut().zip(item) {
                *h |= !i;
            }
            // (Characters that all halt it leave nothing to pass over.)
            (halt != [u64::MAX; 4]).then_some(halt)
        };
        if let Some(halt) = halt() {
            if of.is_empty() {
                of = vec![NO_TABLE; code.len()];
            }
            of[op] = halts.len() as u32;
            halts.push(halt);
        }
    }
    (of, halts)
}

/// The Latin-1 characters the single-character op at `op` matches; `None`
/// for one the locale decides, or anything else.
fn item_table(code: &[u32], table_of: &[u32], tables: &[[u64; 4]], op: usize) -> Option<[u64; 4]> {
    let but = |ch: u32| {
        let mut t = [u64::MAX; 4];
        if ch < 256 {
            t[(ch >> 6) as usize] &= !(1 << (ch & 63));
        }
        t
    };
    match *code.get(op)? {
        OP_ANY => Some(but(u32::from(b'\n'))),
        OP_ANY_ALL => Some([u64::MAX; 4]),
        OP_NOT_LITERAL => Some(but(*code.get(op + 1)?)),
        _ => {
            code.get(op + 2)?;
            first_table(code, table_of, tables, Matcher::<u8>::item_first(code, op))
        }
    }
}

/// The Latin-1 characters the pattern from `pos` on could match at, with a
/// character there: all it might, and perhaps more. `None` where that is
/// any (a pattern that can match nothing, a backreference).
fn may_start(
    code: &[u32],
    table_of: &[u32],
    tables: &[[u64; 4]],
    mut pos: usize,
    depth: u32,
) -> Option<[u64; 4]> {
    if depth > 8 {
        return None;
    }
    let word = |i: usize| code.get(i).map(|&w| w as usize);
    let more = |at: usize| may_start(code, table_of, tables, at, depth + 1);
    let or = |a: [u64; 4], b: [u64; 4]| std::array::from_fn(|i| a[i] | b[i]);
    // (Every turn moves on in the code.)
    loop {
        match *code.get(pos)? {
            OP_MARK => pos += 2,
            OP_AT => match *code.get(pos + 1)? {
                // The end, or before the newline there.
                AT_END | AT_END_LINE => {
                    let mut t = [0; 4];
                    t[0] = 1 << b'\n';
                    return Some(t);
                }
                AT_END_STRING => return Some([0; 4]),
                _ => pos += 2,
            },
            // (What they test counts as met.)
            OP_ASSERT | OP_ASSERT_NOT => pos += 1 + word(pos + 1)?.max(1),
            OP_JUMP => pos += 1 + word(pos + 1)?.max(1),
            OP_BRANCH => {
                let mut alt = pos + 1;
                let mut t = [0; 4];
                loop {
                    let skip = word(alt)?;
                    if skip == 0 {
                        return Some(t);
                    }
                    t = or(t, more(alt + 1)?);
                    alt += skip;
                }
            }
            OP_REPEAT_ONE | OP_MIN_REPEAT_ONE | OP_POSSESSIVE_REPEAT_ONE => {
                let item = item_table(code, table_of, tables, pos + 4)?;
                if word(pos + 2)? >= 1 {
                    return Some(item);
                }
                return Some(or(item, more(pos + 1 + word(pos + 1)?)?));
            }
            OP_REPEAT => {
                let body = more(pos + 4)?;
                if word(pos + 2)? >= 1 {
                    return Some(body);
                }
                // (Past the `UNTIL` its skip lands on.)
                return Some(or(body, more(pos + 2 + word(pos + 1)?)?));
            }
            OP_ATOMIC_GROUP => pos += 2,
            _ => return item_table(code, table_of, tables, pos),
        }
    }
}

/// A `BRANCH` alternative's conditions (see [`alternative_reqs`]) as two
/// Latin-1 tables, when each is a test of the character at the position
/// or of the one before it (a one-character lookbehind) that a quick
/// table settles, the end of the string standing for a `\Z`: the
/// characters the one at the position may be (`here`, any when `!tests_here`)
/// and the one before it (`prev`, any when `!tests_prev`), and the
/// verdicts with no character there (`at_end`, `at_beginning`).
#[derive(Clone, Copy)]
struct AltGate {
    here: [u64; 4],
    prev: [u64; 4],
    tests_here: bool,
    tests_prev: bool,
    at_end: bool,
    at_beginning: bool,
}

/// The [`AltGate`] of each alternative `ranges` slices out of `reqs`
/// (`None` for one whose conditions aren't all of that kind).
fn alt_gates(
    code: &[u32],
    table_of: &[u32],
    tables: &[[u64; 4]],
    quick_tables: &[QuickTable],
    quick_of: &[u32],
    ranges: &[(u32, u32)],
    reqs: &[Req],
) -> Vec<Option<AltGate>> {
    let gate = |list: &[Req]| -> Option<AltGate> {
        let mut g = AltGate {
            here: [u64::MAX; 4],
            prev: [u64::MAX; 4],
            tests_here: false,
            tests_prev: false,
            at_end: true,
            at_beginning: true,
        };
        let and = |dst: &mut [u64; 4], src: [u64; 4], negate: bool| {
            for (d, s) in dst.iter_mut().zip(src) {
                *d &= if negate { !s } else { s };
            }
        };
        for &r in list {
            match r {
                Req::Char(first) => {
                    and(
                        &mut g.here,
                        first_table(code, table_of, tables, first)?,
                        false,
                    );
                    g.tests_here = true;
                    // (No character there to test.)
                    g.at_end = false;
                }
                Req::Assert { body, back, negate } => {
                    let q = quick_tables.get(*quick_of.get(body as usize)? as usize)?;
                    if !q.exact || !q.end_only {
                        return None;
                    }
                    match back {
                        // Before the end only its character tests can
                        // pass; at the end only its `\Z`.
                        0 => {
                            and(&mut g.here, q.chars, negate);
                            g.tests_here = true;
                            g.at_end &= q.has_at != negate;
                        }
                        // The character before the position is never at
                        // the end; with none, the assertion fails.
                        1 => {
                            and(&mut g.prev, q.chars, negate);
                            g.tests_prev = true;
                            g.at_beginning &= negate;
                        }
                        _ => return None,
                    }
                }
                Req::Branch(_) => return None,
            }
        }
        Some(g)
    };
    ranges
        .iter()
        .map(|&(from, to)| gate(&reqs[from as usize..to as usize]))
        .collect()
}

/// [`CompiledCode::branch_gates`]: for each word of `code` equal to
/// `BRANCH` (data as well as ops: the matcher consults real ones only)
/// whose alternatives each have an [`AltGate`], those gates in order, as
/// `Matcher::branch_can_start` tries the alternatives. An alternative
/// with no conditions of its own takes the gate of the character its
/// first op needs, or one that always holds.
fn branch_gates(
    code: &[u32],
    table_of: &[u32],
    tables: &[[u64; 4]],
    alt_of: &[u32],
    alt_gates: &[Option<AltGate>],
) -> (Vec<u32>, Vec<(u32, u32)>, Vec<AltGate>) {
    let open = AltGate {
        here: [u64::MAX; 4],
        prev: [u64::MAX; 4],
        tests_here: false,
        tests_prev: false,
        at_end: true,
        at_beginning: true,
    };
    let gates_of = |op: usize| -> Option<Vec<AltGate>> {
        let mut out = Vec::new();
        let mut alt = op + 1;
        while *code.get(alt)? != 0 {
            let gate = match alt_of.get(alt + 1) {
                Some(&at) if at != NO_TABLE => (*alt_gates.get(at as usize)?)?,
                _ => match Matcher::<u8>::simple_first_or_none(code, alt + 1)? {
                    TailFirst::Any => open,
                    first => AltGate {
                        here: first_table(code, table_of, tables, first)?,
                        tests_here: true,
                        at_end: false,
                        ..open
                    },
                },
            };
            out.push(gate);
            alt += *code.get(alt)? as usize;
        }
        Some(out)
    };
    let mut of = vec![NO_TABLE; code.len()];
    let mut ranges = Vec::new();
    let mut list = Vec::new();
    for (op, &word) in code.iter().enumerate() {
        if word != OP_BRANCH {
            continue;
        }
        if let Some(gates) = gates_of(op) {
            of[op] = ranges.len() as u32;
            ranges.push((list.len() as u32, (list.len() + gates.len()) as u32));
            list.extend(gates);
        }
    }
    (of, ranges, list)
}

/// [`CompiledCode::branch_needs`]: for each word of `code` equal to
/// `BRANCH` (data as well as ops: the matcher consults real ones only),
/// whether each of its alternatives has a requirement other than a
/// nested `BRANCH` at its start, as [`Matcher::branch_first`] judges.
fn branch_needs(
    code: &[u32],
    alt_of: &[u32],
    alt_ranges: &[(u32, u32)],
    alt_reqs: &[Req],
) -> Vec<bool> {
    let needs = |op: usize| -> Option<bool> {
        let mut alt = op + 1;
        while *code.get(alt)? != 0 {
            let reqs = match alt_of.get(alt + 1) {
                Some(&at) if at != NO_TABLE => {
                    let (from, to) = *alt_ranges.get(at as usize)?;
                    alt_reqs.get(from as usize..to as usize)
                }
                _ => None,
            };
            let has_req = match reqs {
                Some(reqs) => reqs.iter().any(|r| !matches!(r, Req::Branch(_))),
                None => {
                    code.get(alt + 1)?;
                    !matches!(
                        Matcher::<u8>::simple_first_or_none(code, alt + 1)?,
                        TailFirst::Any
                    )
                }
            };
            if !has_req {
                return Some(false);
            }
            alt += *code.get(alt)? as usize;
        }
        Some(true)
    };
    (0..code.len())
        .map(|op| code[op] == OP_BRANCH && needs(op) == Some(true))
        .collect()
}

const NO_TABLE: u32 = u32::MAX;

/// One condition a `BRANCH` alternative needs at the position it would
/// start at (see [`alternative_reqs`]).
#[derive(Clone, Copy)]
enum Req {
    /// The character there meets this requirement.
    Char(TailFirst),
    /// The quick assertion whose body starts at `body` holds `back`
    /// characters before the position (or, `negate`d, an `ASSERT_NOT`
    /// one doesn't).
    Assert { body: u32, back: u32, negate: bool },
    /// Some alternative of the nested `BRANCH` at this code position can
    /// start there.
    Branch(u32),
}

/// For each `BRANCH` in `code` (every word equal to it, as for
/// [`alternative_reqs`]), a table of the Latin-1 characters at which some
/// alternative might start: one whose character requirements all accept
/// it, a requirement the table can't judge (an assertion, a nested
/// branch) counting as met. [`Matcher::branch_can_start`] rejects a
/// position whose character's bit is clear without walking the
/// alternatives, where `\b(?:fox|dog|cat)\b` walked all three at every
/// position of a search; a set bit still takes the walk.
fn branch_tables(
    code: &[u32],
    alt_of: &[u32],
    ranges: &[(u32, u32)],
    reqs: &[Req],
) -> (Vec<u32>, Vec<[u64; 4]>) {
    // Whether `first` might accept `ch` (yes where it can't tell).
    let accepts = |first: TailFirst, ch: u32| -> bool {
        let set = |set: usize, c: u32| charset_checked(code, set, c).unwrap_or(true);
        match first {
            TailFirst::Literal(c) => ch == c,
            TailFirst::LiteralIgnore(c) => lower_ascii(ch) == c,
            TailFirst::LiteralUniIgnore(c) => lower_unicode(ch) == c,
            TailFirst::Set(at) => set(at, ch),
            TailFirst::SetIgnore(at) => set(at, lower_ascii(ch)),
            TailFirst::SetUniIgnore(at) => set(at, lower_unicode(ch)),
            TailFirst::Any | TailFirst::Branch(_) => true,
        }
    };
    let mut branch_of = vec![NO_TABLE; code.len()];
    let mut tables = Vec::new();
    for (i, &op) in code.iter().enumerate() {
        if op != OP_BRANCH {
            continue;
        }
        // Each alternative's character requirements, or none for one
        // that has no list (so the table can't narrow anything).
        let mut alts: Vec<Vec<TailFirst>> = Vec::new();
        let mut alt = i + 1;
        let mut open = false;
        // (Bounded: real code has a skip that moves forward.)
        for _ in 0..64 {
            let Some(&skip) = code.get(alt) else {
                open = true;
                break;
            };
            if skip == 0 {
                break;
            }
            let body = alt + 1;
            match alt_of.get(body).copied() {
                Some(at) if at != NO_TABLE => {
                    let (from, to) = ranges[at as usize];
                    alts.push(
                        reqs[from as usize..to as usize]
                            .iter()
                            .filter_map(|r| match *r {
                                Req::Char(first) => Some(first),
                                _ => None,
                            })
                            .collect(),
                    );
                }
                _ => {
                    open = true;
                    break;
                }
            }
            alt += skip as usize;
        }
        if open || alts.is_empty() || alts.iter().any(Vec::is_empty) {
            continue;
        }
        let mut t = [0u64; 4];
        for ch in 0..256u32 {
            if alts.iter().any(|a| a.iter().all(|&f| accepts(f, ch))) {
                t[(ch >> 6) as usize] |= 1 << (ch & 63);
            }
        }
        if t != [u64::MAX; 4] {
            branch_of[i] = tables.len() as u32;
            tables.push(t);
        }
    }
    (branch_of, tables)
}

/// [`Matcher::simple_first`] over possibly malformed code: `None` when
/// the walk leaves it.
fn simple_first_checked(code: &[u32], mut op: usize) -> Option<TailFirst> {
    while *code.get(op)? == OP_MARK {
        op += 2;
    }
    let item = match *code.get(op)? {
        OP_REPEAT_ONE | OP_MIN_REPEAT_ONE | OP_POSSESSIVE_REPEAT_ONE if *code.get(op + 2)? >= 1 => {
            op + 4
        }
        _ => op,
    };
    code.get(item + 1)?;
    Some(Matcher::<u8>::item_first(code, item))
}

/// The conditions each `BRANCH` alternative in `code` needs at the
/// position it would start at, so the matcher skips an alternative that
/// can't match there without entering it: the first character its first
/// consuming op needs, after any number of zero-width assertions, each of
/// which adds its own condition (a quick one's test, or the first
/// character a lookahead's body needs). textwrap's word splitter tries
/// three such alternatives after every character of a word, and all
/// three usually fail on their first assertion or character. As for
/// [`set_tables`], every word equal to `BRANCH` is tried; the matcher
/// only consults real alternatives.
fn alternative_reqs(code: &[u32], quick_of: &[u32]) -> (Vec<u32>, Vec<(u32, u32)>, Vec<Req>) {
    // The conditions of the alternative whose body starts at `op`.
    let reqs_at = |mut op: usize| -> Option<Vec<Req>> {
        let mut reqs = Vec::new();
        // (Bounded: an assertion's skip always moves forward, and real
        // code chains only a few assertions.)
        for _ in 0..8 {
            while *code.get(op)? == OP_MARK {
                op += 2;
            }
            match *code.get(op)? {
                kind @ (OP_ASSERT | OP_ASSERT_NOT) => {
                    let skip = *code.get(op + 1)? as usize;
                    let back = *code.get(op + 2)?;
                    let body = op + 3;
                    if skip < 2 {
                        return None;
                    }
                    if quick_of.get(body).is_some_and(|&q| q != NO_TABLE) {
                        reqs.push(Req::Assert {
                            body: body as u32,
                            back,
                            negate: kind == OP_ASSERT_NOT,
                        });
                    } else if kind == OP_ASSERT && back == 0 {
                        let first = simple_first_checked(code, body)?;
                        if !matches!(first, TailFirst::Any) {
                            reqs.push(Req::Char(first));
                        }
                    }
                    op += 1 + skip;
                }
                OP_BRANCH => {
                    reqs.push(Req::Branch(op as u32));
                    break;
                }
                _ => {
                    let first = simple_first_checked(code, op)?;
                    if !matches!(first, TailFirst::Any) {
                        reqs.push(Req::Char(first));
                    }
                    break;
                }
            }
        }
        Some(reqs)
    };
    let mut alt_of = vec![NO_TABLE; code.len()];
    let mut ranges = Vec::new();
    let mut reqs = Vec::new();
    for (i, &op) in code.iter().enumerate() {
        // <BRANCH> (<skip> <alternative>)* <0>
        if op != OP_BRANCH {
            continue;
        }
        let mut alt = i + 1;
        while let Some(&skip) = code.get(alt) {
            if skip == 0 {
                break;
            }
            let body = alt + 1;
            if body < code.len() && alt_of[body] == NO_TABLE {
                if let Some(list) = reqs_at(body) {
                    alt_of[body] = ranges.len() as u32;
                    ranges.push((reqs.len() as u32, (reqs.len() + list.len()) as u32));
                    reqs.extend(list);
                }
            }
            alt += skip as usize;
        }
    }
    (alt_of, ranges, reqs)
}

/// What the characters around a position must be for a match to begin
/// there, as Latin-1 tables: the one at it, when there is one, and the one
/// before it. Both may take in characters no match begins at; a match never
/// begins at one they leave out. Most calls of `match` in a lexer, which
/// tries one pattern after another, end here (see [`start_gate`]).
struct StartGate {
    here: [u64; 4],
    prev: [u64; 4],
    /// Whether a match can begin at the subject's start.
    at_beginning: bool,
}

impl StartGate {
    /// Whether no match begins at `pos`, where `subject` has a character.
    #[inline(always)]
    fn refuses<C: SreChar>(&self, subject: &[C], pos: usize) -> bool {
        let out = |t: &[u64; 4], c: C| {
            let c = cu(c);
            c < 256 && t[(c >> 6) as usize] & (1 << (c & 63)) == 0
        };
        out(&self.here, subject[pos])
            || match pos.checked_sub(1) {
                Some(before) => out(&self.prev, subject[before]),
                None => !self.at_beginning,
            }
    }
}

/// The [`StartGate`] of `code`, unless any character would pass it: what the
/// pattern may start with (see [`may_start`]), and the tests ahead of that
/// which look at the character before (`^`, `(?<!\w)`).
fn start_gate(
    code: &[u32],
    table_of: &[u32],
    tables: &[[u64; 4]],
    quick_of: &[u32],
    quick_tables: &[QuickTable],
) -> Option<StartGate> {
    let any = [u64::MAX; 4];
    let body = match code.first()? {
        &OP_INFO => 1 + *code.get(1)? as usize,
        _ => 0,
    };
    let mut g = StartGate {
        here: may_start(code, table_of, tables, body, 0).unwrap_or(any),
        prev: any,
        at_beginning: true,
    };
    let mut pos = body;
    loop {
        // What the test here leaves of `prev`.
        let mut only = any;
        match code.get(pos) {
            Some(&OP_MARK) => pos += 2,
            Some(&OP_AT) => {
                match code.get(pos + 1) {
                    Some(&(AT_BEGINNING | AT_BEGINNING_STRING)) => only = [0; 4],
                    Some(&AT_BEGINNING_LINE) => only = [1 << b'\n', 0, 0, 0],
                    _ => {}
                }
                pos += 2;
            }
            Some(&kind @ (OP_ASSERT | OP_ASSERT_NOT)) => {
                let (Some(&skip), Some(&back)) = (code.get(pos + 1), code.get(pos + 2)) else {
                    break;
                };
                let q = quick_of
                    .get(pos + 3)
                    .and_then(|&q| quick_tables.get(q as usize));
                // (As in `alt_gates`: with no character before, it fails.)
                if let (1, Some(q)) = (back, q.filter(|q| q.exact && q.end_only)) {
                    let negate = kind == OP_ASSERT_NOT;
                    only = q.chars.map(|c| if negate { !c } else { c });
                    g.at_beginning &= negate;
                }
                pos += 1 + (skip as usize).max(1);
            }
            _ => break,
        }
        for (p, o) in g.prev.iter_mut().zip(only) {
            *p &= o;
        }
    }
    (g.here != any || g.prev != any || !g.at_beginning).then_some(g)
}

/// The bytes of a membership table that holds at most three, which a
/// search over a byte subject finds with `memchr`.
#[derive(Clone, Copy)]
enum Few {
    Many,
    One(u8),
    Two(u8, u8),
    Three(u8, u8, u8),
}

fn few_of(tables: &[[u64; 4]]) -> Vec<Few> {
    tables
        .iter()
        .map(|t| {
            let mut found = [0u8; 3];
            let mut n = 0;
            for ch in 0..=255u8 {
                if t[usize::from(ch >> 6)] & (1 << (ch & 63)) != 0 {
                    if n == 3 {
                        return Few::Many;
                    }
                    found[n] = ch;
                    n += 1;
                }
            }
            match n {
                1 => Few::One(found[0]),
                2 => Few::Two(found[0], found[1]),
                3 => Few::Three(found[0], found[1], found[2]),
                _ => Few::Many,
            }
        })
        .collect()
}

/// How a search over a byte subject finds the next position its first
/// requirement allows: by `memchr` for up to three bytes, or by a
/// membership table.
#[derive(Clone, Copy)]
enum Scan<'a> {
    Few(Few),
    Table(&'a [u64; 4]),
}

impl Scan<'_> {
    /// For the table at `t` of `tables`.
    fn of<'a>(tables: &'a [[u64; 4]], few: &[Few], t: u32) -> Option<Scan<'a>> {
        let table = tables.get(t as usize)?;
        Some(match few.get(t as usize) {
            Some(&f @ (Few::One(_) | Few::Two(..) | Few::Three(..))) => Scan::Few(f),
            _ => Scan::Table(table),
        })
    }

    /// Where the first byte of `hay` it accepts is.
    #[inline]
    fn find(&self, hay: &[u8]) -> Option<usize> {
        match *self {
            Scan::Few(Few::One(a)) => memchr::memchr(a, hay),
            Scan::Few(Few::Two(a, b)) => memchr::memchr2(a, b, hay),
            Scan::Few(Few::Three(a, b, c)) => memchr::memchr3(a, b, c, hay),
            Scan::Few(Few::Many) => None,
            Scan::Table(bits) => hay
                .iter()
                .position(|&b| bits[usize::from(b >> 6)] & (1 << (b & 63)) != 0),
        }
    }

    /// The shift that turns the positions it passes over into steps of
    /// a search's account: eight positions a step (a `memchr` scan's are
    /// free).
    #[inline]
    fn unit(&self) -> u32 {
        match self {
            Scan::Few(_) => usize::BITS - 1,
            Scan::Table(_) => 3,
        }
    }
}

/// Membership tables over the first 256 code points for the character
/// sets in `code`, so the matcher tests a Latin-1 character with one bit
/// lookup instead of walking the set. A table is built for every position
/// that follows an `IN`-family opcode word (and for the `INFO` block's
/// charset): the opcode value can also occur as data, but a table built
/// at a position that is not a set start is never consulted, since the
/// matcher only asks about real set starts. A position whose set does not
/// evaluate cleanly gets no table and keeps the full walk.
fn set_tables(code: &[u32]) -> (Vec<u32>, Vec<[u64; 4]>) {
    let mut table_of = vec![NO_TABLE; code.len()];
    let mut tables = Vec::new();
    let mut starts: Vec<usize> = Vec::new();
    if code.first() == Some(&OP_INFO) && code.get(2).is_some_and(|f| f & SRE_INFO_CHARSET != 0) {
        starts.push(5);
    }
    for (i, &op) in code.iter().enumerate() {
        // <IN> <skip> <set> ... <FAILURE>, the skip landing past FAILURE.
        if matches!(op, OP_IN | OP_IN_IGNORE | OP_IN_UNI_IGNORE)
            && code
                .get(i + 1)
                .is_some_and(|&skip| skip >= 2 && code.get(i + skip as usize) == Some(&OP_FAILURE))
        {
            starts.push(i + 2);
        }
    }
    for set in starts {
        if set >= code.len() || table_of[set] != NO_TABLE {
            continue;
        }
        let quick = set_table_quick(code, set);
        debug_assert!(quick.is_none() || quick == set_table_slow(code, set));
        if let Some(t) = quick.or_else(|| set_table_slow(code, set)) {
            table_of[set] = tables.len() as u32;
            tables.push(t);
        }
    }
    (table_of, tables)
}

/// The table of [`set_tables`] for the set at `set`, by asking
/// [`charset_checked`] about each of the 256 code points: `None` when the
/// set does not evaluate cleanly for one of them.
fn set_table_slow(code: &[u32], set: usize) -> Option<[u64; 4]> {
    let mut t = [0u64; 4];
    for ch in 0..256u32 {
        if charset_checked(code, set, ch)? {
            t[(ch >> 6) as usize] |= 1 << (ch & 63);
        }
    }
    Some(t)
}

/// The same table from one walk of the set, for the sets that are a union
/// of literals, ranges, bitmaps and categories, negated as a whole or not
/// (nearly all of them: `[a-f]`, `\d`, `[^\s,]`). Asking about each code
/// point walked such a set 256 times, some thirty thousand instructions a
/// set, which was a tenth of what compiling a short pattern took and most
/// of what taking one from the disk cache did. `None` for any other set
/// (one a locale decides, one with a case-folding range or a big bitmap,
/// one that isn't well formed), which [`set_table_slow`] answers.
fn set_table_quick(code: &[u32], mut set: usize) -> Option<[u64; 4]> {
    let at = |i: usize| code.get(i).copied();
    let mut t = [0u64; 4];
    let mut negate = false;
    // (As many items as `charset_checked` walks.)
    for item in 0..256 {
        let op = at(set)?;
        set += 1;
        match op {
            OP_FAILURE => {
                if negate {
                    for word in &mut t {
                        *word = !*word;
                    }
                }
                return Some(t);
            }
            OP_NEGATE if item == 0 => negate = true,
            OP_LITERAL => {
                let ch = at(set)?;
                if ch < 256 {
                    t[(ch >> 6) as usize] |= 1 << (ch & 63);
                }
                set += 1;
            }
            OP_RANGE => {
                let (lo, hi) = (at(set)?, at(set + 1)?);
                for ch in lo..=hi.min(255) {
                    t[(ch >> 6) as usize] |= 1 << (ch & 63);
                }
                set += 2;
            }
            OP_CHARSET => {
                for k in 0..8 {
                    t[k / 2] |= u64::from(at(set + k)?) << (32 * (k % 2));
                }
                set += 8;
            }
            OP_CATEGORY => {
                for (word, member) in t.iter_mut().zip(category_table(at(set)?)?) {
                    *word |= member;
                }
                set += 1;
            }
            _ => return None,
        }
    }
    None
}

/// The first 256 code points' membership in the category `chcode`, worked
/// out once a process: `None` for a category the locale decides (it can
/// change between two compiles) and for one that isn't a category.
fn category_table(chcode: u32) -> Option<&'static [u64; 4]> {
    static TABLES: [std::sync::OnceLock<[u64; 4]>; 18] = [const { std::sync::OnceLock::new() }; 18];
    if matches!(chcode, CAT_LOC_WORD | CAT_LOC_NOT_WORD) {
        return None;
    }
    Some(TABLES.get(chcode as usize)?.get_or_init(|| {
        let mut t = [0u64; 4];
        for ch in 0..256u32 {
            if category(chcode, ch) {
                t[(ch >> 6) as usize] |= 1 << (ch & 63);
            }
        }
        t
    }))
}

/// `SRE(charset)` over possibly malformed code: `None` when the walk
/// leaves the code or meets an opcode a set cannot hold.
fn charset_checked(code: &[u32], mut set: usize, ch: u32) -> Option<bool> {
    let at = |i: usize| code.get(i).copied();
    let mut ok = true;
    // Real sets are short (the compiler folds long ones into bitmaps).
    for _ in 0..256 {
        let op = at(set)?;
        set += 1;
        match op {
            OP_FAILURE => return Some(!ok),
            OP_LITERAL => {
                if ch == at(set)? {
                    return Some(ok);
                }
                set += 1;
            }
            OP_CATEGORY => {
                if category(at(set)?, ch) {
                    return Some(ok);
                }
                set += 1;
            }
            OP_CHARSET => {
                let word = at(set + (ch / 32) as usize)?;
                at(set + 7)?;
                if ch < 256 && word & (1u32 << (ch & 31)) != 0 {
                    return Some(ok);
                }
                set += 8;
            }
            OP_RANGE => {
                if at(set)? <= ch && ch <= at(set + 1)? {
                    return Some(ok);
                }
                set += 2;
            }
            OP_RANGE_UNI_IGNORE => {
                let (lo, hi) = (at(set)?, at(set + 1)?);
                if lo <= ch && ch <= hi {
                    return Some(ok);
                }
                let uch = upper_unicode(ch);
                if lo <= uch && uch <= hi {
                    return Some(ok);
                }
                set += 2;
            }
            OP_NEGATE => ok = !ok,
            OP_BIGCHARSET => {
                let count = at(set)? as usize;
                set += 1;
                let byte_index = (ch >> 8) as usize;
                let word = at(set + byte_index / 4)?;
                let block = ((word >> ((byte_index % 4) * 8)) & 0xff) as usize;
                set += 64;
                let bit = block * 256 + (ch as usize & 255);
                if at(set + bit / 32)? & (1u32 << (bit & 31)) != 0 {
                    return Some(ok);
                }
                set += count * 8;
            }
            _ => return None,
        }
    }
    None
}

/// The compiled code behind `handle`.
#[inline]
pub(crate) fn compiled(handle: i64) -> Option<&'static CompiledCode> {
    use std::sync::atomic::Ordering;
    let idx = usize::try_from(handle).ok()?;
    if let Some(slot) = LOOKUP.get(idx >> CHUNK_BITS) {
        let chunk = slot.load(Ordering::Acquire);
        if !chunk.is_null() {
            // SAFETY: chunks are never freed.
            let cc = unsafe { &*chunk }[idx & (CHUNK - 1)].load(Ordering::Acquire);
            if !cc.is_null() {
                // SAFETY: registered entries are leaked, never freed.
                return Some(unsafe { &*cc });
            }
        }
    }
    // Beyond the lookup table's reach.
    registry().lock().get(idx).copied()
}

// ---------------------------------------------------------------------------
// Case-folding helpers
// ---------------------------------------------------------------------------

#[inline]
fn lower_ascii(ch: u32) -> u32 {
    if (u32::from(b'A')..=u32::from(b'Z')).contains(&ch) {
        ch + 32
    } else {
        ch
    }
}

#[inline]
fn upper_ascii(ch: u32) -> u32 {
    if (u32::from(b'a')..=u32::from(b'z')).contains(&ch) {
        ch - 32
    } else {
        ch
    }
}

fn lower_unicode(ch: u32) -> u32 {
    match char::from_u32(ch) {
        Some(c) => c.to_lowercase().next().map_or(ch, |c| c as u32),
        None => ch,
    }
}

fn upper_unicode(ch: u32) -> u32 {
    match char::from_u32(ch) {
        Some(c) => c.to_uppercase().next().map_or(ch, |c| c as u32),
        None => ch,
    }
}

// We approximate locale case folding with ASCII (CPython's behaviour is
// locale-dependent and LOCALE tests are largely skipped).
#[inline]
fn lower_locale(ch: u32) -> u32 {
    lower_ascii(ch)
}
#[inline]
fn upper_locale(ch: u32) -> u32 {
    upper_ascii(ch)
}

#[inline]
fn char_loc_ignore(pat: u32, ch: u32) -> bool {
    ch == pat || lower_locale(ch) == pat || upper_locale(ch) == pat
}

fn unicode_iscased(ch: u32) -> bool {
    let lo = lower_unicode(ch);
    let up = upper_unicode(ch);
    ch != lo || ch != up
}

fn ascii_iscased(ch: u32) -> bool {
    (u32::from(b'a')..=u32::from(b'z')).contains(&ch)
        || (u32::from(b'A')..=u32::from(b'Z')).contains(&ch)
}

// ---------------------------------------------------------------------------
// Character classification (mirrors the SRE_IS_* / SRE_UNI_IS_* macros)
// ---------------------------------------------------------------------------

#[inline]
fn is_linebreak(ch: u32) -> bool {
    ch == u32::from(b'\n')
}

#[inline]
fn ascii_digit(ch: u32) -> bool {
    ch < 128 && (u32::from(b'0')..=u32::from(b'9')).contains(&ch)
}

#[inline]
fn ascii_space(ch: u32) -> bool {
    // ' ', \t, \n, \r, \v, \f
    ch < 128 && matches!(ch, 0x20 | 0x09 | 0x0a | 0x0b | 0x0c | 0x0d)
}

#[inline]
fn ascii_word(ch: u32) -> bool {
    ch < 128
        && (ascii_digit(ch)
            || (u32::from(b'a')..=u32::from(b'z')).contains(&ch)
            || (u32::from(b'A')..=u32::from(b'Z')).contains(&ch)
            || ch == u32::from(b'_'))
}

#[inline]
fn loc_word(ch: u32) -> bool {
    // Latin-1 alphanumeric or underscore.
    if ch == u32::from(b'_') {
        return true;
    }
    match char::from_u32(ch) {
        Some(c) => ch < 256 && (c.is_alphanumeric()),
        None => false,
    }
}

#[inline]
fn uni_digit(ch: u32) -> bool {
    if ch < 128 {
        return ascii_digit(ch);
    }
    match char::from_u32(ch) {
        // Py_UNICODE_ISDECIMAL — decimal digits: ASCII `0`-`9` plus the
        // Unicode Decimal_Number (Nd) category for non-ASCII scripts.
        Some(c) => c.is_ascii_digit() || nd_digit(c),
        None => false,
    }
}

/// Best-effort Unicode decimal-digit (general category Nd) test for the
/// common non-ASCII blocks, so `\d` matches like CPython without a full
/// Unicode database.
fn nd_digit(c: char) -> bool {
    let v = c as u32;
    matches!(v,
        0x0660..=0x0669 // Arabic-Indic
        | 0x06F0..=0x06F9 // Extended Arabic-Indic
        | 0x07C0..=0x07C9 // NKo
        | 0x0966..=0x096F // Devanagari
        | 0x09E6..=0x09EF // Bengali
        | 0x0A66..=0x0A6F // Gurmukhi
        | 0x0AE6..=0x0AEF // Gujarati
        | 0x0B66..=0x0B6F // Oriya
        | 0x0BE6..=0x0BEF // Tamil
        | 0x0C66..=0x0C6F // Telugu
        | 0x0CE6..=0x0CEF // Kannada
        | 0x0D66..=0x0D6F // Malayalam
        | 0x0E50..=0x0E59 // Thai
        | 0x0ED0..=0x0ED9 // Lao
        | 0x0F20..=0x0F29 // Tibetan
        | 0xFF10..=0xFF19 // Fullwidth
    )
}

#[inline]
fn uni_space(ch: u32) -> bool {
    if ch < 128 {
        // `char::is_whitespace` over ASCII.
        return matches!(ch, 0x09..=0x0d | 0x20);
    }
    match char::from_u32(ch) {
        Some(c) => c.is_whitespace(),
        None => false,
    }
}

#[inline]
fn uni_word(ch: u32) -> bool {
    if ch < 128 {
        return ascii_word(ch);
    }
    match char::from_u32(ch) {
        Some(c) => c.is_alphanumeric(),
        None => false,
    }
}

fn uni_linebreak(ch: u32) -> bool {
    matches!(
        ch,
        0x0a | 0x0b | 0x0c | 0x0d | 0x1c | 0x1d | 0x1e | 0x85 | 0x2028 | 0x2029
    )
}

#[inline]
fn category(chcode: u32, ch: u32) -> bool {
    match chcode {
        CAT_DIGIT => ascii_digit(ch),
        CAT_NOT_DIGIT => !ascii_digit(ch),
        CAT_SPACE => ascii_space(ch),
        CAT_NOT_SPACE => !ascii_space(ch),
        CAT_WORD => ascii_word(ch),
        CAT_NOT_WORD => !ascii_word(ch),
        CAT_LINEBREAK => is_linebreak(ch),
        CAT_NOT_LINEBREAK => !is_linebreak(ch),
        CAT_LOC_WORD => loc_word(ch),
        CAT_LOC_NOT_WORD => !loc_word(ch),
        CAT_UNI_DIGIT => uni_digit(ch),
        CAT_UNI_NOT_DIGIT => !uni_digit(ch),
        CAT_UNI_SPACE => uni_space(ch),
        CAT_UNI_NOT_SPACE => !uni_space(ch),
        CAT_UNI_WORD => uni_word(ch),
        CAT_UNI_NOT_WORD => !uni_word(ch),
        CAT_UNI_LINEBREAK => uni_linebreak(ch),
        CAT_UNI_NOT_LINEBREAK => !uni_linebreak(ch),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// The matcher
// ---------------------------------------------------------------------------

/// A subject code unit: a byte (`bytes`, or an ASCII `str` matched over
/// its UTF-8 bytes in place) or a code point.
pub(crate) trait SreChar: Copy + Into<u32> {
    /// Where the first unit equal to `c` is in `hay`.
    #[inline]
    fn find(hay: &[Self], c: u32) -> Option<usize> {
        hay.iter().position(|&u| u.into() == c)
    }
    /// `hay` as bytes, for a byte subject.
    #[inline]
    fn narrow(_hay: &[Self]) -> Option<&[u8]> {
        None
    }
}
impl SreChar for u8 {
    #[inline]
    fn narrow(hay: &[Self]) -> Option<&[u8]> {
        Some(hay)
    }
    /// (Bytes: `memchr`'s word-at-a-time scan.)
    #[inline]
    fn find(hay: &[Self], c: u32) -> Option<usize> {
        memchr::memchr(u8::try_from(c).ok()?, hay)
    }
}
impl SreChar for u32 {}

#[inline(always)]
fn cu<C: SreChar>(c: C) -> u32 {
    c.into()
}

/// The length of `s`'s prefix whose units all satisfy `pred`.
#[inline(always)]
fn scan<C: SreChar>(s: &[C], pred: impl Fn(u32) -> bool) -> usize {
    s.iter().position(|&c| !pred(cu(c))).unwrap_or(s.len())
}

/// What a tail's first consuming op requires of the character it starts
/// at, after any `MARK`s (which consume nothing): a `REPEAT_ONE` or
/// `MIN_REPEAT_ONE` skips the positions whose character cannot start the
/// tail instead of trying the tail there.
#[derive(Clone, Copy)]
enum TailFirst {
    Any,
    Literal(u32),
    /// A literal compared after ASCII (`LITERAL_IGNORE`) or Unicode
    /// (`LITERAL_UNI_IGNORE`) lowercasing.
    LiteralIgnore(u32),
    LiteralUniIgnore(u32),
    /// A set (`IN`), by its code position, and its lowercasing forms.
    Set(usize),
    SetIgnore(usize),
    SetUniIgnore(usize),
    /// A `BRANCH` (by its code position) whose every alternative has a
    /// requirement: any one of them.
    Branch(usize),
}

/// Saved capture state (CPython's `LASTMARK_SAVE`, plus `MARK_PUSH` of
/// the marks themselves while a `REPEAT` is active).
#[derive(Clone)]
struct MarkSnapshot {
    marks: Option<SnapMarks>,
    lastmark: isize,
    lastindex: isize,
}

/// A copy of the marks a snapshot inside a repeat keeps: a pattern's few
/// marks in place, as CPython pushes them on its data stack, where each
/// repetition of a capturing group allocated a vector for them.
#[derive(Clone)]
enum SnapMarks {
    Inline(u8, [isize; 8]),
    Heap(Vec<isize>),
}

impl SnapMarks {
    #[inline]
    fn of(marks: &[isize]) -> Self {
        if marks.len() <= 8 {
            let mut buf = [0isize; 8];
            buf[..marks.len()].copy_from_slice(marks);
            SnapMarks::Inline(marks.len() as u8, buf)
        } else {
            SnapMarks::Heap(marks.to_vec())
        }
    }

    #[inline]
    fn as_slice(&self) -> &[isize] {
        match self {
            SnapMarks::Inline(n, buf) => &buf[..*n as usize],
            SnapMarks::Heap(v) => v,
        }
    }
}

struct RepeatCtx {
    count: isize,
    /// Index in `code` of the REPEAT op's first argument (skip slot).
    pattern: usize,
    last_ptr: isize,
    prev: Option<usize>,
    /// Whether [`Matcher::max_until_recursive`] is driving this repeat (the
    /// iterative driver bailed because the greedy maximum needs
    /// backtracking, or its body captures): the body's flow-back to its
    /// `MAX_UNTIL` is then the next recursive step, not a fresh repeat. (Kept
    /// here, not for the innermost repeat alone: the tail of a repeat inside
    /// this one's body runs on into this one's `MAX_UNTIL`.)
    recursing: bool,
}

/// The matcher's capture marks: inline for up to 16 groups.
// (The inline variant's size is the point: no allocation per match.)
#[allow(clippy::large_enum_variant)]
enum MarkBuf {
    Inline { len: usize, buf: [isize; 32] },
    Heap(Vec<isize>),
}

impl MarkBuf {
    /// `n` marks, all unset (`-1`).
    #[inline]
    fn new(n: usize) -> Self {
        if n <= 32 {
            MarkBuf::Inline {
                len: n,
                buf: [-1; 32],
            }
        } else {
            MarkBuf::Heap(vec![-1; n])
        }
    }
}

impl std::ops::Deref for MarkBuf {
    type Target = [isize];
    #[inline]
    fn deref(&self) -> &[isize] {
        match self {
            MarkBuf::Inline { len, buf } => &buf[..*len],
            MarkBuf::Heap(v) => v,
        }
    }
}

impl std::ops::DerefMut for MarkBuf {
    #[inline]
    fn deref_mut(&mut self) -> &mut [isize] {
        match self {
            MarkBuf::Inline { len, buf } => &mut buf[..*len],
            MarkBuf::Heap(v) => v,
        }
    }
}

struct Matcher<'a, C: SreChar> {
    s: &'a [C],
    code: &'a [u32],
    /// The compiled code's set tables (see [`set_tables`]).
    table_of: &'a [u32],
    tables: &'a [[u64; 4]],
    cc: &'a CompiledCode,
    beginning: usize,
    start: usize,
    end: usize,
    ptr: usize,
    marks: MarkBuf,
    lastmark: isize,
    lastindex: isize,
    must_advance: bool,
    match_all: bool,
    repeats: Vec<RepeatCtx>,
    cur_repeat: Option<usize>,
    depth: u32,
    /// Set while the *iterative* greedy `MAX_UNTIL` driver
    /// ([`Matcher::max_until_iterative`]) is scanning its repeated body: it
    /// holds that driver's `MAX_UNTIL` op position and repeat index. When
    /// `do_match` flows back to *that exact* op (one full body iteration), the
    /// op dispatch returns `Ok(true)` immediately instead of recursing —
    /// turning per-repetition recursion into a loop so adversarial inputs (e.g.
    /// `http.cookies`' `test_unquote_large`, 10^6 escapes under
    /// `"(?:[^\\"]|\\.)*"`) don't blow the recursion guard. Saved/restored
    /// across nested drivers so the innermost active body owns the signal.
    repeat_stop: Option<(usize, usize)>,
    /// What the current search has cost so far, for the prefilter's
    /// accounting: match attempts that failed, and positions stepped
    /// over one test at a time.
    tries: u32,
    steps: usize,
    /// Where the part of the search not yet put to that account began.
    scan_from: usize,
}

/// Structural scan of compiled sre code for a real `MARK` opcode in
/// `[start, end)`. Operand words are skipped by walking the opcode layout
/// (the same layouts `do_match` dispatches on), so data words that happen to
/// equal 17 — charset bitmaps, literal chars, group indices — can't
/// masquerade as a mark. Unknown opcodes conservatively report `true`, which
/// only routes the repeat to the (always-correct) recursive engine.
fn code_range_has_mark(code: &[u32], start: usize, end: usize) -> bool {
    let mut i = start;
    while i < end {
        let op = code[i];
        i += 1;
        match op {
            OP_MARK => return true,
            // No operands.
            OP_FAILURE | OP_SUCCESS | OP_ANY | OP_ANY_ALL | OP_MAX_UNTIL | OP_MIN_UNTIL
            | OP_NEGATE => {}
            // One data word (char code / position / category / group index).
            OP_LITERAL
            | OP_NOT_LITERAL
            | OP_LITERAL_IGNORE
            | OP_NOT_LITERAL_IGNORE
            | OP_LITERAL_LOC_IGNORE
            | OP_NOT_LITERAL_LOC_IGNORE
            | OP_LITERAL_UNI_IGNORE
            | OP_NOT_LITERAL_UNI_IGNORE
            | OP_AT
            | OP_CATEGORY
            | OP_GROUPREF
            | OP_GROUPREF_IGNORE
            | OP_GROUPREF_LOC_IGNORE
            | OP_GROUPREF_UNI_IGNORE => i += 1,
            // Whole block skipped via its skip word: IN blocks hold charset
            // data (the bitmap words that caused the false positives), INFO
            // holds literal-prefix data.
            OP_IN | OP_IN_IGNORE | OP_IN_LOC_IGNORE | OP_IN_UNI_IGNORE | OP_INFO => {
                let Some(&skip) = code.get(i) else {
                    return true;
                };
                i += (skip as usize).max(1);
            }
            // JUMP's operand is a forward skip within this same contiguous
            // stream; consume the operand and keep scanning linearly.
            OP_JUMP => i += 1,
            // [group][skip] then both arms inline (plain opcodes + JUMPs).
            OP_GROUPREF_EXISTS => i += 2,
            // [skip][back] then the lookaround body inline, ending at i+skip.
            OP_ASSERT | OP_ASSERT_NOT => i += 2,
            // [skip][min][max] then the body inline; the tail op sits at
            // i+skip and is scanned in stride.
            OP_REPEAT
            | OP_REPEAT_ONE
            | OP_MIN_REPEAT_ONE
            | OP_POSSESSIVE_REPEAT
            | OP_POSSESSIVE_REPEAT_ONE => i += 3,
            // [skip] then the body inline.
            OP_ATOMIC_GROUP => i += 1,
            // Each alternative is [skip][body...]; a zero skip terminates.
            // The skip words would misread as opcodes in a linear scan, so
            // walk the alternatives structurally.
            OP_BRANCH => loop {
                if i >= end {
                    break;
                }
                let skip = code[i] as usize;
                if skip == 0 {
                    i += 1;
                    break;
                }
                if code_range_has_mark(code, i + 1, (i + skip).min(end)) {
                    return true;
                }
                i += skip;
            },
            // Charset ops normally live inside (skipped) IN blocks; handle
            // them defensively in case one appears bare.
            OP_RANGE | OP_RANGE_UNI_IGNORE => i += 2,
            OP_CHARSET => i += 8,
            OP_BIGCHARSET => {
                let Some(&count) = code.get(i) else {
                    return true;
                };
                i += 1 + 64 + count as usize * 8;
            }
            _ => return true,
        }
    }
    false
}

impl<'a, C: SreChar> Matcher<'a, C> {
    /// A matcher over `s`; `marks` holds `2 * groups` entries, all `-1`.
    fn new(s: &'a [C], cc: &'a CompiledCode, marks: MarkBuf) -> Self {
        Matcher {
            s,
            code: &cc.code,
            table_of: &cc.table_of,
            tables: &cc.tables,
            cc,
            beginning: 0,
            start: 0,
            end: s.len(),
            ptr: 0,
            marks,
            lastmark: -1,
            lastindex: -1,
            must_advance: false,
            match_all: false,
            repeats: Vec::new(),
            cur_repeat: None,
            depth: 0,
            repeat_stop: None,
            tries: 0,
            steps: 0,
            scan_from: 0,
        }
    }

    fn reset_capture(&mut self) {
        for m in self.marks.iter_mut() {
            *m = -1;
        }
        self.lastmark = -1;
        self.lastindex = -1;
    }

    /// Save the capture state before a choice point. Outside any `REPEAT`
    /// only `lastmark`/`lastindex` are saved, as in CPython: a failed
    /// alternative can only have set marks above the saved `lastmark`
    /// (each group's marks appear once in the code, and nothing loops
    /// back outside a repeat), and restoring `lastmark` invalidates
    /// those. Inside a repeat the marks themselves are saved too.
    #[inline]
    fn snapshot(&self) -> MarkSnapshot {
        MarkSnapshot {
            marks: self
                .cur_repeat
                .is_some()
                .then(|| SnapMarks::of(&self.marks)),
            lastmark: self.lastmark,
            lastindex: self.lastindex,
        }
    }

    #[inline]
    fn restore(&mut self, snap: &MarkSnapshot) {
        if let Some(marks) = &snap.marks {
            self.marks.copy_from_slice(marks.as_slice());
        }
        self.lastmark = snap.lastmark;
        self.lastindex = snap.lastindex;
    }

    /// `true` if repeat `idx`'s body contains a `MARK` opcode (a capturing
    /// group) anywhere — including nested sub-patterns, since the body occupies
    /// the contiguous code range `[item, max_until_op)`. The iterative greedy
    /// driver intentionally declines capturing bodies: it can't replay the
    /// per-repetition mark snapshots the recursive engine keeps (e.g. restoring
    /// `group(1)` after a failed trailing iteration of `(x)*`), so capturing
    /// repeats stay on the recursive path and keep CPython's exact
    /// capture-backtracking semantics.
    ///
    /// The scan walks the opcode structure rather than doing a raw
    /// `contains(&17)` — operand words (charset bitmaps in particular) can
    /// equal `OP_MARK`, and such a false positive used to route long
    /// mark-free repeats (`html.parser`'s `locatetagend` over `"<a " * n`)
    /// into the recursive engine, tripping the depth guard.
    fn repeat_body_has_mark(&self, idx: usize) -> bool {
        let rpat = self.repeats[idx].pattern;
        match self.cc.marked_repeat.get(rpat) {
            Some(&marked) if rpat > 0 && self.code[rpat - 1] == OP_REPEAT => marked,
            _ => {
                let skip = self.code[rpat] as usize;
                let start = rpat + 3;
                let end = (rpat + skip).min(self.code.len());
                start <= end && code_range_has_mark(self.code, start, end)
            }
        }
    }

    /// The faithful pre-3.11 recursive `MAX_UNTIL` (CPython `_sre`'s
    /// `SRE_OP_MAX_UNTIL`): greedily match the repeated item, recursing per
    /// repetition, then fall through to the tail. Retained verbatim for the
    /// nested / capture-bearing / empty-width cases the iterative driver
    /// declines, so their backtracking semantics are byte-for-byte unchanged.
    fn max_until_recursive(
        &mut self,
        idx: usize,
        ptr: usize,
        pat: usize,
        toplevel: bool,
    ) -> Result<bool, RuntimeError> {
        let code = self.code;
        self.ptr = ptr;
        let count = self.repeats[idx].count + 1;
        let rpat = self.repeats[idx].pattern;
        let rmin = code[rpat + 1] as isize;
        let rmax = code[rpat + 2];
        let item = rpat + 3;
        if count < rmin {
            self.repeats[idx].count = count;
            self.ptr = ptr;
            // Repeated-item matches inherit `toplevel` (CPython `DO_JUMP` for
            // JUMP_MAX_UNTIL_1/_2): when the item can match empty (e.g.
            // `(a?)*`), the recursion bottoms out at the tail SUCCESS, which
            // must still see the `must_advance`/`match_all` guards.
            if self.do_match(item, toplevel)? {
                return Ok(true);
            }
            self.repeats[idx].count = count - 1;
            self.ptr = ptr;
            return Ok(false);
        }
        if (count < rmax as isize || rmax == MAXREPEAT)
            && (ptr as isize) != self.repeats[idx].last_ptr
        {
            self.repeats[idx].count = count;
            let save = self.snapshot();
            let saved_last = self.repeats[idx].last_ptr;
            self.repeats[idx].last_ptr = ptr as isize;
            self.ptr = ptr;
            if self.do_match(item, toplevel)? {
                return Ok(true);
            }
            self.repeats[idx].last_ptr = saved_last;
            self.restore(&save);
            self.repeats[idx].count = count - 1;
            self.ptr = ptr;
        }
        let prev = self.repeats[idx].prev;
        self.cur_repeat = prev;
        self.ptr = ptr;
        // Tail continuation inherits `toplevel` (CPython `DO_JUMP`) so the
        // trailing SUCCESS still honours the `must_advance`/`match_all` guards.
        let r = self.do_match(pat, toplevel)?;
        self.cur_repeat = Some(idx);
        if r {
            return Ok(true);
        }
        self.ptr = ptr;
        Ok(false)
    }

    /// Iterative greedy descent for the outermost `MAX_UNTIL`. Matches the
    /// repeated body in a loop — instead of recursing once per repetition —
    /// then makes the tail attempt **at the greediest count only**, which is
    /// byte-for-byte the recursive engine's *first* attempt. If that tail
    /// attempt fails (i.e. the match needs backtracking — body alternatives or
    /// fewer repetitions), the driver restores the entry state and hands the
    /// whole repeat to [`Matcher::max_until_recursive`], so every backtracking
    /// path keeps its exact prior semantics.
    ///
    /// Net effect: results are identical to the recursive engine in every case;
    /// the only difference is that a *successful greedy* match (the common and
    /// adversarial-stress shape — e.g. `http.cookies`' `test_unquote_large`,
    /// 10^6 escapes under `"(?:[^\\"]|\\.)*"`) no longer consumes one native
    /// stack frame per repetition, so it can't trip the recursion guard.
    fn max_until_iterative(
        &mut self,
        op_pos: usize,
        idx: usize,
        ptr0: usize,
        pat: usize,
        toplevel: bool,
    ) -> Result<bool, RuntimeError> {
        let code = self.code;
        let rmax = code[self.repeats[idx].pattern + 2];
        let rmin = code[self.repeats[idx].pattern + 1] as isize;
        let item = self.repeats[idx].pattern + 3;
        let saved_count = self.repeats[idx].count;
        let saved_last = self.repeats[idx].last_ptr;
        let init = self.snapshot();
        // Preserve any enclosing driver's signals; this repeat may be nested
        // inside another driver's body (e.g. the deep `"(?:[^\\"]|\\.)*"` sits
        // inside `http.cookies`' outer `(... )?`). Each is restored before we
        // leave so the enclosing driver keeps owning its own flow-back.
        let saved_stop = self.repeat_stop;

        // Greedy phase: match the body repeatedly, looping rather than
        // recursing. `repeat_stop` makes a body iteration that flows back to
        // *this* `MAX_UNTIL` return immediately (see the op dispatch), so each
        // `do_match(item)` advances exactly one repetition at O(1) stack depth.
        // Nested repeats inside the body engage their own drivers (they save and
        // restore these fields), keeping the whole match off the native stack.
        let mut cur = ptr0;
        let mut n: isize = 0;
        let mut empty = false;
        self.repeat_stop = Some((op_pos, idx));
        // A body of one character test after quick lookarounds at the
        // current position: each repetition takes a character, tested in
        // place (the lookarounds' quick tests, then the op's test of it),
        // as matching the body whole would take it.
        let test = self
            .cc
            .single_test
            .get(self.repeats[idx].pattern)
            .copied()
            .unwrap_or(NO_TABLE);
        if test != NO_TABLE {
            let test = test as usize;
            loop {
                if (rmax != MAXREPEAT && (n as u32) >= rmax) || cur >= self.end {
                    break;
                }
                let mut pos = item;
                let mut ok = true;
                while pos < test {
                    let negate = code[pos] == OP_ASSERT_NOT;
                    if self.quick_assert(pos + 3, cur) != Some(!negate) {
                        ok = false;
                        break;
                    }
                    pos += 1 + code[pos + 1] as usize;
                }
                if !ok {
                    break;
                }
                let ch = cu(self.s[cur]);
                let hit = match code[test] {
                    OP_IN => self.charset(test + 2, ch),
                    OP_LITERAL => ch == code[test + 1],
                    OP_NOT_LITERAL => ch != code[test + 1],
                    OP_ANY => !is_linebreak(ch),
                    OP_ANY_ALL => true,
                    _ => {
                        self.ptr = cur;
                        match self.count(test, 1) {
                            Ok(c) => c != 0,
                            Err(e) => {
                                self.repeat_stop = saved_stop;
                                return Err(e);
                            }
                        }
                    }
                };
                if !hit {
                    break;
                }
                n += 1;
                cur += 1;
            }
            self.ptr = cur;
        } else {
            loop {
                // Honour the upper bound (`{,m}`); `MAXREPEAT` means unbounded.
                if rmax != MAXREPEAT && (n as u32) >= rmax {
                    break;
                }
                self.ptr = cur;
                self.cur_repeat = Some(idx);
                let matched = match self.do_match(item, false) {
                    Ok(v) => v,
                    Err(e) => {
                        self.repeat_stop = saved_stop;
                        return Err(e);
                    }
                };
                if !matched {
                    self.ptr = cur;
                    break;
                }
                let next = self.ptr;
                if next == cur {
                    // Zero-width body: the recursive engine's `last_ptr` guard has
                    // subtle semantics here; defer the whole repeat to it.
                    empty = true;
                    break;
                }
                n += 1;
                cur = next;
            }
        }
        // Body scan finished: hand the flow-back signal back to the enclosing
        // driver (if any) so this driver's own tail — which continues into that
        // enclosing body — can reach it.
        self.repeat_stop = saved_stop;

        // Tail at the greediest count == the recursive engine's first attempt.
        // (A capturing body leaves the live marks at the final repetition's
        // state — exactly what the recursive engine holds at greedy maximum —
        // so no restore is needed before this attempt.)
        if !empty && n >= rmin {
            self.cur_repeat = self.repeats[idx].prev;
            self.ptr = cur;
            let r = self.do_match(pat, toplevel)?;
            self.cur_repeat = Some(idx);
            if r {
                return Ok(true);
            }
        }

        // Greedy maximum didn't yield a match: every remaining possibility
        // requires backtracking. Reset to the entry state and replay through
        // the recursive engine, preserving its exact semantics (and its stack
        // behaviour) for these non-greedy paths. `recursing` makes the
        // body's flow-back to this op take the recursive step (the op dispatch)
        // rather than re-engaging the iterative driver.
        self.restore(&init);
        self.repeats[idx].count = saved_count;
        self.repeats[idx].last_ptr = saved_last;
        self.cur_repeat = Some(idx);
        self.ptr = ptr0;
        self.repeats[idx].recursing = true;
        let r = self.max_until_recursive(idx, ptr0, pat, toplevel);
        self.repeats[idx].recursing = false;
        r
    }

    // (In line in the matcher's `AT` arm, which a second caller, the
    // quick assertions, would otherwise talk the compiler out of.)
    #[inline(always)]
    fn at(&self, ptr: usize, atcode: u32) -> bool {
        let s = self.s;
        match atcode {
            AT_BEGINNING | AT_BEGINNING_STRING => ptr == self.beginning,
            AT_BEGINNING_LINE => ptr == self.beginning || is_linebreak(cu(s[ptr - 1])),
            AT_END => (self.end - ptr == 1 && is_linebreak(cu(s[ptr]))) || ptr == self.end,
            AT_END_LINE => ptr == self.end || is_linebreak(cu(s[ptr])),
            AT_END_STRING => ptr == self.end,
            AT_BOUNDARY => self.word_boundary(ptr, ascii_word),
            // 3.14 (gh-124130): `\B` matches the empty string again (the
            // 3.12 gh-80300 exclusion applies only to `\b`), so it is the
            // plain complement of the boundary test.
            AT_NON_BOUNDARY => !self.word_boundary_raw(ptr, ascii_word),
            AT_LOC_BOUNDARY => self.word_boundary(ptr, loc_word),
            AT_LOC_NON_BOUNDARY => !self.word_boundary_raw(ptr, loc_word),
            AT_UNI_BOUNDARY => self.word_boundary(ptr, uni_word),
            AT_UNI_NON_BOUNDARY => !self.word_boundary_raw(ptr, uni_word),
            _ => false,
        }
    }

    #[inline]
    fn word_boundary(&self, ptr: usize, is_word: fn(u32) -> bool) -> bool {
        if self.beginning == self.end {
            return false;
        }
        self.word_boundary_raw(ptr, is_word)
    }

    /// The boundary test without `\b`'s empty-string exclusion; `\B` is
    /// its exact complement (CPython `SRE_AT_NON_BOUNDARY`).
    #[inline]
    fn word_boundary_raw(&self, ptr: usize, is_word: fn(u32) -> bool) -> bool {
        let thatp = ptr > self.beginning && is_word(cu(self.s[ptr - 1]));
        let thisp = ptr < self.end && is_word(cu(self.s[ptr]));
        thisp != thatp
    }

    /// `SRE(charset)` — is `ch` a member of the set starting at `set`?
    /// (Always in line: it is a table's bit for a Latin-1 character, and
    /// a search's scan tests it at every position.)
    #[inline(always)]
    fn charset(&self, set: usize, ch: u32) -> bool {
        if ch < 256 {
            if let Some(&t) = self.table_of.get(set) {
                if t != NO_TABLE {
                    let bits = self.tables[t as usize][(ch >> 6) as usize];
                    return bits & (1 << (ch & 63)) != 0;
                }
            }
        }
        self.charset_walk(set, ch)
    }

    /// How many of `s`'s leading characters, each passed through `fold`,
    /// are members of the set at `set`: [`Self::charset`] with its table
    /// looked up once for the run.
    #[inline]
    fn count_set(&self, set: usize, s: &[C], fold: impl Fn(u32) -> u32) -> usize {
        let table = match self.table_of.get(set) {
            Some(&t) if t != NO_TABLE => Some(&self.tables[t as usize]),
            _ => None,
        };
        let mut n = 0;
        for &c in s {
            let ch = fold(cu(c));
            let hit = match table {
                Some(bits) if ch < 256 => bits[(ch >> 6) as usize] & (1 << (ch & 63)) != 0,
                _ => self.charset_walk(set, ch),
            };
            if !hit {
                break;
            }
            n += 1;
        }
        n
    }

    /// [`Self::charset`] by walking the set.
    fn charset_walk(&self, mut set: usize, ch: u32) -> bool {
        let code = self.code;
        let mut ok = true;
        loop {
            let op = code[set];
            set += 1;
            match op {
                OP_FAILURE => return !ok,
                OP_LITERAL => {
                    if ch == code[set] {
                        return ok;
                    }
                    set += 1;
                }
                OP_CATEGORY => {
                    if category(code[set], ch) {
                        return ok;
                    }
                    set += 1;
                }
                OP_CHARSET => {
                    // <CHARSET> <bitmap: 8 words>
                    if ch < 256 && (code[set + (ch / 32) as usize] & (1u32 << (ch & 31))) != 0 {
                        return ok;
                    }
                    set += 8;
                }
                OP_RANGE => {
                    if code[set] <= ch && ch <= code[set + 1] {
                        return ok;
                    }
                    set += 2;
                }
                OP_RANGE_UNI_IGNORE => {
                    if code[set] <= ch && ch <= code[set + 1] {
                        return ok;
                    }
                    let uch = upper_unicode(ch);
                    if code[set] <= uch && uch <= code[set + 1] {
                        return ok;
                    }
                    set += 2;
                }
                OP_NEGATE => ok = !ok,
                OP_BIGCHARSET => {
                    // <BIGCHARSET> <blockcount> <256 block-indices as bytes
                    //   packed into 64 words> <blocks: blockcount * 8 words>
                    let count = code[set] as usize;
                    set += 1;
                    let block: i64 = if ch < 0x10000 {
                        // 256 indices stored as bytes, little/native order
                        // inside u32 words.
                        let byte_index = (ch >> 8) as usize;
                        let word = code[set + byte_index / 4];
                        i64::from((word >> ((byte_index % 4) * 8)) & 0xff)
                    } else {
                        -1
                    };
                    set += 64;
                    if block >= 0 {
                        let block = block as usize;
                        let bit = (block * 256 + (ch as usize & 255)) as u32;
                        if (code[set + (bit / 32) as usize] & (1u32 << (bit & 31))) != 0 {
                            return ok;
                        }
                    }
                    set += count * 8;
                }
                _ => return false,
            }
        }
    }

    fn charset_loc_ignore(&self, set: usize, ch: u32) -> bool {
        let lo = lower_locale(ch);
        if self.charset(set, lo) {
            return true;
        }
        let up = upper_locale(ch);
        up != lo && self.charset(set, up)
    }

    /// How many of the `most` characters from `ptr` a lazy repeat passes
    /// over before one that may stop it (see [`lazy_halts`]).
    #[inline]
    fn lazy_run(&self, t: u32, ptr: usize, most: usize) -> usize {
        let cc = self.cc;
        let hay = &self.s[ptr..ptr + most];
        let bits = &cc.lazy_halts[t as usize];
        let halt = |ch: u32| ch >= 256 || bits[(ch >> 6) as usize] & (1 << (ch & 63)) != 0;
        // (Most stop at once or soon; a long run is `memchr`'s.)
        let near = hay.len().min(8);
        if let Some(i) = hay[..near].iter().position(|&c| halt(cu(c))) {
            return i;
        }
        let rest = &hay[near..];
        let found = match (C::narrow(rest), Scan::of(&cc.lazy_halts, &cc.lazy_few, t)) {
            (Some(bytes), Some(scan)) => scan.find(bytes),
            _ => rest.iter().position(|&c| halt(cu(c))),
        };
        near + found.unwrap_or(rest.len())
    }

    /// The first-character requirement of the tail at `tail` (see
    /// [`TailFirst`]).
    #[inline(always)]
    fn tail_first(&self, tail: usize) -> TailFirst {
        match Self::simple_first(self.code, tail) {
            (TailFirst::Any, op) if self.code[op] == OP_BRANCH => self.branch_first(op),
            (first, _) => first,
        }
    }

    /// [`Self::simple_first`]'s requirement, reading `code` checked (for
    /// [`branch_needs`], which asks at data words too).
    fn simple_first_or_none(code: &[u32], mut tail: usize) -> Option<TailFirst> {
        loop {
            match *code.get(tail)? {
                OP_MARK => tail += 2,
                OP_AT if !matches!(*code.get(tail + 1)?, AT_BEGINNING | AT_BEGINNING_STRING) => {
                    tail += 2
                }
                _ => break,
            }
        }
        let op = match code[tail] {
            OP_REPEAT_ONE | OP_MIN_REPEAT_ONE | OP_POSSESSIVE_REPEAT_ONE
                if *code.get(tail + 2)? >= 1 =>
            {
                tail + 4
            }
            _ => tail,
        };
        code.get(op + 1)?;
        Some(Self::item_first(code, op))
    }

    /// [`Self::tail_first`] without the `BRANCH` case, with the position
    /// of the op it looked at (past any `MARK`s, and any zero-width `AT`
    /// but a start anchor: `\b(?:fox|dog)` still needs an `f` or a `d`
    /// where it starts, while a search for `^a` keeps its one attempt).
    #[inline(always)]
    fn simple_first(code: &[u32], mut tail: usize) -> (TailFirst, usize) {
        loop {
            match code[tail] {
                OP_MARK => tail += 2,
                OP_AT if !matches!(code[tail + 1], AT_BEGINNING | AT_BEGINNING_STRING) => tail += 2,
                _ => break,
            }
        }
        let first = match code[tail] {
            // A single-character repeat of at least one item starts with
            // that item: <op> <skip> <min> <max> <item>.
            OP_REPEAT_ONE | OP_MIN_REPEAT_ONE | OP_POSSESSIVE_REPEAT_ONE if code[tail + 2] >= 1 => {
                Self::item_first(code, tail + 4)
            }
            _ => Self::item_first(code, tail),
        };
        (first, tail)
    }

    /// [`Self::tail_first`] of the `BRANCH` at `op`:
    /// `<BRANCH> (<skip> <alternative>)* <0>` (as [`branch_needs`] worked
    /// it out when the pattern compiled).
    #[inline(always)]
    fn branch_first(&self, op: usize) -> TailFirst {
        let first = if self.cc.branch_needs.get(op) == Some(&true) {
            TailFirst::Branch(op)
        } else {
            TailFirst::Any
        };
        debug_assert!(
            matches!(
                (first, self.branch_first_walk(op)),
                (TailFirst::Any, TailFirst::Any) | (TailFirst::Branch(_), TailFirst::Branch(_))
            ),
            "branch_needs disagrees at {op}"
        );
        first
    }

    /// [`Self::branch_first`] by walking the alternatives.
    fn branch_first_walk(&self, op: usize) -> TailFirst {
        let code = self.code;
        let mut alt = op + 1;
        while code[alt] != 0 {
            // (A nested branch counts as no requirement.)
            let has_req = match self.alt_reqs(alt + 1) {
                Some(reqs) => reqs.iter().any(|r| !matches!(r, Req::Branch(_))),
                None => !matches!(Self::simple_first(code, alt + 1).0, TailFirst::Any),
            };
            if !has_req {
                return TailFirst::Any;
            }
            alt += code[alt] as usize;
        }
        TailFirst::Branch(op)
    }

    /// Whether some alternative of the `BRANCH` at `op` can start at `pos`.
    #[inline(never)]
    fn branch_can_start(&self, op: usize, pos: usize) -> bool {
        // (A Latin-1 character no alternative can start with, rejected by
        // its bit.)
        if pos < self.end {
            let ch = cu(self.s[pos]);
            if ch < 256 {
                let cc = self.cc;
                if let Some(&t) = cc.branch_of.get(op) {
                    if t != NO_TABLE
                        && cc.branch_tables[t as usize][(ch >> 6) as usize] & (1 << (ch & 63)) == 0
                    {
                        return false;
                    }
                }
            }
        }
        // Its alternatives' gates, while each settles.
        let cc = self.cc;
        if let Some(&g) = cc.branch_gates.get(op) {
            if g != NO_TABLE {
                let (from, to) = cc.branch_gate_ranges[g as usize];
                let mut verdict = Some(false);
                for gate in &cc.branch_gate_list[from as usize..to as usize] {
                    match self.gate_holds(gate, pos) {
                        Some(false) => {}
                        v => {
                            verdict = v;
                            break;
                        }
                    }
                }
                if let Some(v) = verdict {
                    debug_assert_eq!(v, self.branch_can_start_walk(op, pos), "branch {op}");
                    return v;
                }
            }
        }
        self.branch_can_start_walk(op, pos)
    }

    /// [`Self::branch_can_start`] past its table, by each alternative's
    /// conditions.
    fn branch_can_start_walk(&self, op: usize, pos: usize) -> bool {
        let code = self.code;
        let mut alt = op + 1;
        while code[alt] != 0 {
            let can = match self.alt_reqs_at(alt + 1) {
                Some(at) => self.alt_holds(at, pos),
                None => self.simple_can_start(Self::simple_first(code, alt + 1).0, pos),
            };
            if can {
                return true;
            }
            alt += code[alt] as usize;
        }
        false
    }

    /// Whether the alternative whose body starts at `body` can start at
    /// `pos` (kept out of line: the `BRANCH` arm is in the matcher's hot
    /// loop).
    #[inline(never)]
    fn alternative_can_start(&self, body: usize, pos: usize) -> bool {
        match self.alt_reqs_at(body) {
            Some(at) => self.alt_holds(at, pos),
            None => self.can_start(self.tail_first(body), pos),
        }
    }

    /// The index in `alt_ranges` of the conditions of the alternative
    /// whose body starts at `body` (see [`alternative_reqs`]).
    #[inline(always)]
    fn alt_reqs_at(&self, body: usize) -> Option<usize> {
        let at = *self.cc.alt_of.get(body)?;
        (at != NO_TABLE).then_some(at as usize)
    }

    /// Whether the conditions at `at` in `alt_ranges` hold at `pos`: by
    /// their [`AltGate`] for Latin-1 characters, else one by one.
    #[inline(always)]
    fn alt_holds(&self, at: usize, pos: usize) -> bool {
        let cc = self.cc;
        if let Some(g) = &cc.alt_gates[at] {
            if let Some(v) = self.gate_holds(g, pos) {
                debug_assert_eq!(v, self.alt_holds_walk(at, pos), "alt gate {at} at {pos}");
                return v;
            }
        }
        self.alt_holds_walk(at, pos)
    }

    /// [`Self::alt_holds`] by testing each condition.
    fn alt_holds_walk(&self, at: usize, pos: usize) -> bool {
        let cc = self.cc;
        let (from, to) = cc.alt_ranges[at];
        cc.alt_reqs[from as usize..to as usize]
            .iter()
            .all(|&r| self.req_holds(r, pos))
    }

    /// `g`'s verdict at `pos`; `None` for a character past Latin-1.
    #[inline(always)]
    fn gate_holds(&self, g: &AltGate, pos: usize) -> Option<bool> {
        let bit = |t: &[u64; 4], ch: u32| t[(ch >> 6) as usize] & (1 << (ch & 63)) != 0;
        if g.tests_here {
            if pos < self.end {
                let ch = cu(self.s[pos]);
                if ch >= 256 {
                    return None;
                }
                if !bit(&g.here, ch) {
                    return Some(false);
                }
            } else if !g.at_end {
                return Some(false);
            }
        }
        if g.tests_prev {
            if pos > self.beginning {
                let ch = cu(self.s[pos - 1]);
                if ch >= 256 {
                    return None;
                }
                if !bit(&g.prev, ch) {
                    return Some(false);
                }
            } else if !g.at_beginning {
                return Some(false);
            }
        }
        Some(true)
    }

    /// The conditions of the alternative whose body starts at `body` (see
    /// [`alternative_reqs`]).
    #[inline(always)]
    fn alt_reqs(&self, body: usize) -> Option<&'a [Req]> {
        let cc = self.cc;
        let at = *cc.alt_of.get(body)?;
        if at == NO_TABLE {
            return None;
        }
        let (from, to) = cc.alt_ranges[at as usize];
        Some(&cc.alt_reqs[from as usize..to as usize])
    }

    /// Whether the condition `r` holds at `pos`.
    #[inline]
    fn req_holds(&self, r: Req, pos: usize) -> bool {
        match r {
            Req::Char(first) => self.simple_can_start(first, pos),
            Req::Assert { body, back, negate } => {
                // (As the `ASSERT` and `ASSERT_NOT` arms test it.)
                let back = back as usize;
                if pos - self.beginning < back {
                    return negate;
                }
                self.quick_assert(body as usize, pos - back) != Some(negate)
            }
            Req::Branch(op) => self.branch_can_start(op as usize, pos),
        }
    }

    /// The verdict at `pos` of the assertion body at `body` when it is a
    /// quick one (see [`quick_asserts`]); `None` for any other body.
    #[inline]
    fn quick_assert(&self, body: usize, pos: usize) -> Option<bool> {
        let cc = self.cc;
        let at = *cc.quick_of.get(body)?;
        if at == NO_TABLE {
            return None;
        }
        let (from, to) = cc.quick_ranges[at as usize];
        // A Latin-1 character: the body's table, then its `AT` tests if
        // the character passes none of its others.
        let q = &cc.quick_tables[at as usize];
        if q.exact && pos < self.end {
            let ch = cu(self.s[pos]);
            if ch < 256 {
                if q.chars[(ch >> 6) as usize] & (1 << (ch & 63)) != 0 {
                    return Some(true);
                }
                return Some(
                    q.has_at
                        && !q.end_only
                        && cc.quick_tests[from as usize..to as usize]
                            .iter()
                            .any(|t| matches!(*t, QuickTest::At(code) if self.at(pos, code))),
                );
            }
        }
        Some(
            cc.quick_tests[from as usize..to as usize]
                .iter()
                .any(|t| match *t {
                    QuickTest::Char(first) => self.simple_can_start(first, pos),
                    QuickTest::At(code) => self.at(pos, code),
                }),
        )
    }

    /// The requirement of the single-character op at `op`.
    #[inline(always)]
    fn item_first(code: &[u32], op: usize) -> TailFirst {
        match code[op] {
            OP_LITERAL => TailFirst::Literal(code[op + 1]),
            OP_LITERAL_IGNORE => TailFirst::LiteralIgnore(code[op + 1]),
            OP_LITERAL_UNI_IGNORE => TailFirst::LiteralUniIgnore(code[op + 1]),
            OP_IN => TailFirst::Set(op + 2),
            OP_IN_IGNORE => TailFirst::SetIgnore(op + 2),
            OP_IN_UNI_IGNORE => TailFirst::SetUniIgnore(op + 2),
            _ => TailFirst::Any,
        }
    }

    /// The scan of a byte subject for the positions `first` allows (for
    /// an alternation, those its table allows, each still to be judged
    /// by [`Self::can_start`]), when one byte test tells.
    fn scan_for(&self, first: TailFirst) -> Option<Scan<'a>> {
        let cc = self.cc;
        match first {
            TailFirst::Literal(c) => Some(Scan::Few(Few::One(u8::try_from(c).ok()?))),
            TailFirst::Set(set) => {
                let t = *cc.table_of.get(set)?;
                Scan::of(&cc.tables, &cc.few, t)
            }
            TailFirst::Branch(op) => {
                let t = *cc.branch_of.get(op)?;
                Scan::of(&cc.branch_tables, &cc.branch_few, t)
            }
            _ => None,
        }
    }

    /// Whether the character at `pos` can start a tail requiring `first`.
    #[inline(always)]
    fn can_start(&self, first: TailFirst, pos: usize) -> bool {
        if let TailFirst::Branch(op) = first {
            return self.branch_can_start(op, pos);
        }
        self.simple_can_start(first, pos)
    }

    /// [`Self::can_start`] for a requirement other than a `BRANCH`.
    #[inline(always)]
    fn simple_can_start(&self, first: TailFirst, pos: usize) -> bool {
        if matches!(first, TailFirst::Any) {
            return true;
        }
        if pos >= self.end {
            return false;
        }
        let ch = cu(self.s[pos]);
        match first {
            TailFirst::Any => true,
            TailFirst::Literal(c) => ch == c,
            TailFirst::LiteralIgnore(c) => lower_ascii(ch) == c,
            TailFirst::LiteralUniIgnore(c) => lower_unicode(ch) == c,
            TailFirst::Set(set) => self.charset(set, ch),
            TailFirst::SetIgnore(set) => self.charset(set, lower_ascii(ch)),
            TailFirst::SetUniIgnore(set) => self.charset(set, lower_unicode(ch)),
            TailFirst::Branch(_) => true,
        }
    }

    /// `SRE(count)` — count repeated single-character matches of the
    /// item at `pat`, starting at `self.ptr`, up to `maxcount`.
    fn count(&mut self, pat: usize, maxcount: u32) -> Result<usize, RuntimeError> {
        let code = self.code;
        let ptr = self.ptr;
        let mut end = self.end;
        if maxcount != MAXREPEAT && (maxcount as usize) < end - ptr {
            end = ptr + maxcount as usize;
        }
        let s = self.s;
        let op = code[pat];
        let counted = match op {
            OP_IN => {
                let set = pat + 2;
                match (code[set], code.get(set + 2).copied()) {
                    // A lone category (`\w+`, `\d*`, `\s+`): one loop per
                    // class, with no set walk per character.
                    (OP_CATEGORY, Some(OP_FAILURE)) => {
                        let s = &s[ptr..end];
                        match code[set + 1] {
                            CAT_UNI_WORD => scan(s, uni_word),
                            CAT_WORD => scan(s, ascii_word),
                            CAT_UNI_DIGIT => scan(s, uni_digit),
                            CAT_DIGIT => scan(s, ascii_digit),
                            CAT_UNI_SPACE => scan(s, uni_space),
                            CAT_SPACE => scan(s, ascii_space),
                            CAT_UNI_NOT_WORD => scan(s, |c| !uni_word(c)),
                            CAT_UNI_NOT_DIGIT => scan(s, |c| !uni_digit(c)),
                            CAT_UNI_NOT_SPACE => scan(s, |c| !uni_space(c)),
                            cat => scan(s, |c| category(cat, c)),
                        }
                    }
                    _ => self.count_set(set, &s[ptr..end], |c| c),
                }
            }
            // (Case-folded as the match arms fold the character; the
            // general case below would match the item once a character.)
            OP_IN_IGNORE => self.count_set(pat + 2, &s[ptr..end], lower_ascii),
            OP_IN_UNI_IGNORE => self.count_set(pat + 2, &s[ptr..end], lower_unicode),
            OP_ANY => {
                let mut p = ptr;
                while p < end && !is_linebreak(cu(s[p])) {
                    p += 1;
                }
                p - ptr
            }
            OP_ANY_ALL => end - ptr,
            OP_LITERAL => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && cu(s[p]) == chr {
                    p += 1;
                }
                p - ptr
            }
            OP_NOT_LITERAL => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && cu(s[p]) != chr {
                    p += 1;
                }
                p - ptr
            }
            OP_LITERAL_IGNORE => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && lower_ascii(cu(s[p])) == chr {
                    p += 1;
                }
                p - ptr
            }
            OP_LITERAL_UNI_IGNORE => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && lower_unicode(cu(s[p])) == chr {
                    p += 1;
                }
                p - ptr
            }
            OP_LITERAL_LOC_IGNORE => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && char_loc_ignore(chr, cu(s[p])) {
                    p += 1;
                }
                p - ptr
            }
            OP_NOT_LITERAL_IGNORE => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && lower_ascii(cu(s[p])) != chr {
                    p += 1;
                }
                p - ptr
            }
            OP_NOT_LITERAL_UNI_IGNORE => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && lower_unicode(cu(s[p])) != chr {
                    p += 1;
                }
                p - ptr
            }
            OP_NOT_LITERAL_LOC_IGNORE => {
                let chr = code[pat + 1];
                let mut p = ptr;
                while p < end && !char_loc_ignore(chr, cu(s[p])) {
                    p += 1;
                }
                p - ptr
            }
            _ => {
                // General case: repeatedly match the subpattern.
                self.ptr = ptr;
                while self.ptr < end {
                    let matched = self.do_match(pat, false)?;
                    if !matched {
                        break;
                    }
                }
                let n = self.ptr - ptr;
                self.ptr = ptr;
                return Ok(n);
            }
        };
        self.ptr = ptr;
        Ok(counted)
    }

    /// `SRE(match)` — try to match the pattern at `pat` against the
    /// string starting at `self.ptr`. Returns whether it matched; on
    /// success `self.ptr` holds the end position.
    fn do_match(&mut self, pat: usize, toplevel: bool) -> Result<bool, RuntimeError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return Err(runtime_error(
                "internal: regular expression recursion limit exceeded",
            ));
        }
        // Segmented stack growth: linear-depth backtracking (one native
        // frame per repetition) must not overflow the OS stack before
        // reaching MAX_DEPTH. Checking at every eighth level is enough:
        // eight frames stay far inside the 128 KiB red zone. (The first
        // check is at the eighth level, so a shallow match, the usual
        // case, never asks for the stack pointer.)
        let r = if self.depth.is_multiple_of(8) {
            stacker::maybe_grow(128 * 1024, 4 * 1024 * 1024, || {
                self.do_match_inner(pat, toplevel)
            })
        } else {
            self.do_match_inner(pat, toplevel)
        };
        self.depth -= 1;
        r
    }

    fn do_match_inner(&mut self, mut pat: usize, toplevel: bool) -> Result<bool, RuntimeError> {
        let code = self.code;
        let mut ptr = self.ptr;
        let end = self.end;

        // Optimization info block at the head of the (sub)pattern.
        if code[pat] == OP_INFO {
            let min = code[pat + 3] as usize;
            if min != 0 && end - ptr < min {
                return Ok(false);
            }
            pat += code[pat + 1] as usize + 1;
        }

        loop {
            let op = code[pat];
            pat += 1;
            match op {
                OP_MARK => {
                    let i = code[pat] as usize;
                    let ii = i as isize;
                    if i & 1 != 0 {
                        self.lastindex = (i / 2 + 1) as isize;
                    }
                    if ii > self.lastmark {
                        let mut j = self.lastmark + 1;
                        while j < ii {
                            self.marks[j as usize] = -1;
                            j += 1;
                        }
                        self.lastmark = ii;
                    }
                    self.marks[i] = ptr as isize;
                    pat += 1;
                }
                OP_LITERAL => {
                    if ptr >= end || cu(self.s[ptr]) != code[pat] {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_NOT_LITERAL => {
                    if ptr >= end || cu(self.s[ptr]) == code[pat] {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_SUCCESS => {
                    if toplevel
                        && ((self.match_all && ptr != self.end)
                            || (self.must_advance && ptr == self.start))
                    {
                        return Ok(false);
                    }
                    self.ptr = ptr;
                    return Ok(true);
                }
                OP_AT => {
                    if !self.at(ptr, code[pat]) {
                        return Ok(false);
                    }
                    pat += 1;
                }
                OP_CATEGORY => {
                    if ptr >= end || !category(code[pat], cu(self.s[ptr])) {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_ANY => {
                    if ptr >= end || is_linebreak(cu(self.s[ptr])) {
                        return Ok(false);
                    }
                    ptr += 1;
                }
                OP_ANY_ALL => {
                    if ptr >= end {
                        return Ok(false);
                    }
                    ptr += 1;
                }
                OP_IN => {
                    if ptr >= end || !self.charset(pat + 1, cu(self.s[ptr])) {
                        return Ok(false);
                    }
                    pat += code[pat] as usize;
                    ptr += 1;
                }
                OP_LITERAL_IGNORE => {
                    if ptr >= end || lower_ascii(cu(self.s[ptr])) != code[pat] {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_LITERAL_UNI_IGNORE => {
                    if ptr >= end || lower_unicode(cu(self.s[ptr])) != code[pat] {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_LITERAL_LOC_IGNORE => {
                    if ptr >= end || !char_loc_ignore(code[pat], cu(self.s[ptr])) {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_NOT_LITERAL_IGNORE => {
                    if ptr >= end || lower_ascii(cu(self.s[ptr])) == code[pat] {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_NOT_LITERAL_UNI_IGNORE => {
                    if ptr >= end || lower_unicode(cu(self.s[ptr])) == code[pat] {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_NOT_LITERAL_LOC_IGNORE => {
                    if ptr >= end || char_loc_ignore(code[pat], cu(self.s[ptr])) {
                        return Ok(false);
                    }
                    pat += 1;
                    ptr += 1;
                }
                OP_IN_IGNORE => {
                    if ptr >= end || !self.charset(pat + 1, lower_ascii(cu(self.s[ptr]))) {
                        return Ok(false);
                    }
                    pat += code[pat] as usize;
                    ptr += 1;
                }
                OP_IN_UNI_IGNORE => {
                    if ptr >= end || !self.charset(pat + 1, lower_unicode(cu(self.s[ptr]))) {
                        return Ok(false);
                    }
                    pat += code[pat] as usize;
                    ptr += 1;
                }
                OP_IN_LOC_IGNORE => {
                    if ptr >= end || !self.charset_loc_ignore(pat + 1, cu(self.s[ptr])) {
                        return Ok(false);
                    }
                    pat += code[pat] as usize;
                    ptr += 1;
                }
                OP_JUMP | OP_INFO => {
                    pat += code[pat] as usize;
                }
                OP_BRANCH => {
                    let save = self.snapshot();
                    while code[pat] != 0 {
                        // Fast skip when the branch can't possibly match:
                        // its first consuming op rejects the character.
                        if !self.alternative_can_start(pat + 1, ptr) {
                            pat += code[pat] as usize;
                            continue;
                        }
                        self.ptr = ptr;
                        // Each alternative flows through its trailing JUMP to
                        // the BRANCH tail and on to the final SUCCESS, so it
                        // inherits `toplevel` (CPython `DO_JUMP`) — otherwise
                        // the `must_advance`/`match_all` guards are skipped for
                        // top-level alternations (e.g. `fullmatch('a|ab','ab')`).
                        if self.do_match(pat + 1, toplevel)? {
                            return Ok(true);
                        }
                        self.restore(&save);
                        pat += code[pat] as usize;
                    }
                    return Ok(false);
                }
                OP_REPEAT_ONE => {
                    let skip = code[pat] as usize;
                    let pmin = code[pat + 1] as usize;
                    let pmax = code[pat + 2];
                    if pmin > end - ptr {
                        return Ok(false);
                    }
                    self.ptr = ptr;
                    let cnt0 = self.count(pat + 3, pmax)?;
                    let mut cnt = cnt0 as isize;
                    if (cnt as usize) < pmin {
                        return Ok(false);
                    }
                    let tail = pat + skip;
                    let after = ptr + cnt as usize;
                    if code[tail] == OP_SUCCESS
                        && after == self.end
                        && !(toplevel && self.must_advance && after == self.start)
                    {
                        self.ptr = after;
                        return Ok(true);
                    }
                    let save = self.snapshot();
                    let orig = ptr;
                    let pmin_i = pmin as isize;
                    let first = self.tail_first(tail);
                    if !matches!(first, TailFirst::Any) {
                        loop {
                            while cnt >= pmin_i && !self.can_start(first, orig + cnt as usize) {
                                cnt -= 1;
                            }
                            if cnt < pmin_i {
                                break;
                            }
                            let pos = orig + cnt as usize;
                            self.ptr = pos;
                            // The tail is the continuation of *this* match,
                            // so it inherits `toplevel` (CPython `DO_JUMP`)
                            // — otherwise the trailing SUCCESS would skip the
                            // empty-match / `must_advance` guard and the
                            // scanner could loop on a zero-width match.
                            if self.do_match(tail, toplevel)? {
                                return Ok(true);
                            }
                            self.restore(&save);
                            cnt -= 1;
                        }
                    } else {
                        while cnt >= pmin_i {
                            let pos = orig + cnt as usize;
                            self.ptr = pos;
                            if self.do_match(tail, toplevel)? {
                                return Ok(true);
                            }
                            self.restore(&save);
                            cnt -= 1;
                        }
                    }
                    return Ok(false);
                }
                OP_MIN_REPEAT_ONE => {
                    let skip = code[pat] as usize;
                    let pmin = code[pat + 1] as usize;
                    let pmax = code[pat + 2];
                    if pmin > end - ptr {
                        return Ok(false);
                    }
                    self.ptr = ptr;
                    let mut cnt: isize = 0;
                    if pmin != 0 {
                        let r = self.count(pat + 3, code[pat + 1])?;
                        if r < pmin {
                            return Ok(false);
                        }
                        cnt = r as isize;
                        ptr += cnt as usize;
                    }
                    let tail = pat + skip;
                    if code[tail] == OP_SUCCESS
                        && !(toplevel
                            && ((self.match_all && ptr != self.end)
                                || (self.must_advance && ptr == self.start)))
                    {
                        self.ptr = ptr;
                        return Ok(true);
                    }
                    let save = self.snapshot();
                    let first = self.tail_first(tail);
                    // (See `lazy_halts`; the op is the word before.)
                    let halts = self.cc.lazy_of.get(pat - 1).copied();
                    let mut skip_run = !matches!(first, TailFirst::Any);
                    loop {
                        if !(pmax == MAXREPEAT || (cnt as u32) <= pmax) {
                            break;
                        }
                        // (Where the tail's first character tells, one test
                        // settles the first position.)
                        let here = std::mem::replace(&mut skip_run, false);
                        if let Some(t) = halts {
                            if t != NO_TABLE && !here {
                                let most = if pmax == MAXREPEAT {
                                    end - ptr
                                } else {
                                    (end - ptr).min(pmax as usize + 1 - cnt as usize)
                                };
                                let n = self.lazy_run(t, ptr, most);
                                ptr += n;
                                cnt += n as isize;
                                if !(pmax == MAXREPEAT || (cnt as u32) <= pmax) {
                                    break;
                                }
                            }
                        }
                        self.ptr = ptr;
                        if self.can_start(first, ptr) {
                            if self.do_match(tail, toplevel)? {
                                return Ok(true);
                            }
                            self.restore(&save);
                        }
                        self.ptr = ptr;
                        let r = self.count(pat + 3, 1)?;
                        if r == 0 {
                            break;
                        }
                        ptr += 1;
                        cnt += 1;
                    }
                    return Ok(false);
                }
                OP_POSSESSIVE_REPEAT_ONE => {
                    let skip = code[pat] as usize;
                    let pmin = code[pat + 1] as usize;
                    let pmax = code[pat + 2];
                    if ptr + pmin > end {
                        return Ok(false);
                    }
                    self.ptr = ptr;
                    let cnt = self.count(pat + 3, pmax)?;
                    ptr += cnt;
                    if cnt < pmin {
                        return Ok(false);
                    }
                    pat += skip;
                    if code[pat] == OP_SUCCESS
                        && ptr == self.end
                        && !(toplevel && self.must_advance && ptr == self.start)
                    {
                        self.ptr = ptr;
                        return Ok(true);
                    }
                    // Evaluate the tail in this same frame.
                }
                OP_REPEAT => {
                    let skip = code[pat] as usize;
                    let rep = RepeatCtx {
                        count: -1,
                        pattern: pat,
                        last_ptr: -1,
                        prev: self.cur_repeat,
                        recursing: false,
                    };
                    let idx = self.repeats.len();
                    self.repeats.push(rep);
                    self.cur_repeat = Some(idx);
                    self.ptr = ptr;
                    // The MAX_UNTIL/MIN_UNTIL operator (reached via `pat+skip`)
                    // ultimately continues to the pattern tail and SUCCESS, so
                    // it inherits `toplevel` (CPython `DO_JUMP`). Forcing it to
                    // `false` would skip the `must_advance` guard and let the
                    // scanner loop forever on a zero-width repeat such as
                    // `(a)*` over an empty match.
                    let r = self.do_match(pat + skip, toplevel);
                    self.cur_repeat = self.repeats[idx].prev;
                    self.repeats.truncate(idx);
                    return r;
                }
                OP_MAX_UNTIL => {
                    let op_pos = pat - 1;
                    let idx = self
                        .cur_repeat
                        .ok_or_else(|| runtime_error("internal: MAX_UNTIL without REPEAT"))?;
                    // (1) The active iterative driver's body just completed one
                    // iteration (flowed back to its own op): report it without
                    // recursing.
                    if self.repeat_stop == Some((op_pos, idx)) {
                        self.ptr = ptr;
                        return Ok(true);
                    }
                    // (2) This op is being driven by the recursive fallback
                    // (its iterative driver bailed): run the per-repetition
                    // recursive step so backtracking semantics are unchanged.
                    if self.repeats[idx].recursing {
                        return self.max_until_recursive(idx, ptr, pat, toplevel);
                    }
                    // (3) Fresh repeat. A capturing body needs the recursive
                    // engine's per-repetition mark snapshots, so route it there
                    // (via `recursing`, exactly as the iterative bail does).
                    if self.repeat_body_has_mark(idx) {
                        self.repeats[idx].recursing = true;
                        let r = self.max_until_recursive(idx, ptr, pat, toplevel);
                        self.repeats[idx].recursing = false;
                        return r;
                    }
                    // Non-capturing body: drive it iteratively so recursion
                    // depth no longer scales with the repetition count.
                    return self.max_until_iterative(op_pos, idx, ptr, pat, toplevel);
                }
                OP_MIN_UNTIL => {
                    let idx = self
                        .cur_repeat
                        .ok_or_else(|| runtime_error("internal: MIN_UNTIL without REPEAT"))?;
                    self.ptr = ptr;
                    let count = self.repeats[idx].count + 1;
                    let rpat = self.repeats[idx].pattern;
                    let rmin = code[rpat + 1] as isize;
                    let rmax = code[rpat + 2];
                    let item = rpat + 3;
                    if count < rmin {
                        self.repeats[idx].count = count;
                        self.ptr = ptr;
                        // Inherit `toplevel` (CPython `DO_JUMP` JUMP_MIN_UNTIL_1).
                        if self.do_match(item, toplevel)? {
                            return Ok(true);
                        }
                        self.repeats[idx].count = count - 1;
                        self.ptr = ptr;
                        return Ok(false);
                    }
                    let prev = self.repeats[idx].prev;
                    let save = self.snapshot();
                    self.cur_repeat = prev;
                    self.ptr = ptr;
                    let r = self.do_match(pat, toplevel)?;
                    self.cur_repeat = Some(idx);
                    if r {
                        return Ok(true);
                    }
                    self.restore(&save);
                    self.ptr = ptr;
                    if (count >= rmax as isize && rmax != MAXREPEAT)
                        || (ptr as isize) == self.repeats[idx].last_ptr
                    {
                        return Ok(false);
                    }
                    self.repeats[idx].count = count;
                    let saved_last = self.repeats[idx].last_ptr;
                    self.repeats[idx].last_ptr = ptr as isize;
                    self.ptr = ptr;
                    // Inherit `toplevel` (CPython `DO_JUMP` JUMP_MIN_UNTIL_3).
                    if self.do_match(item, toplevel)? {
                        return Ok(true);
                    }
                    self.repeats[idx].last_ptr = saved_last;
                    self.repeats[idx].count = count - 1;
                    self.ptr = ptr;
                    return Ok(false);
                }
                OP_POSSESSIVE_REPEAT => {
                    let skip = code[pat] as usize;
                    let pmin = code[pat + 1] as usize;
                    let pmax = code[pat + 2];
                    self.ptr = ptr;
                    let rep = RepeatCtx {
                        count: -1,
                        pattern: usize::MAX,
                        last_ptr: -1,
                        prev: self.cur_repeat,
                        recursing: false,
                    };
                    let idx = self.repeats.len();
                    self.repeats.push(rep);
                    self.cur_repeat = Some(idx);
                    let body = pat + 3;
                    let mut cnt: usize = 0;
                    let mut failed = false;
                    while cnt < pmin {
                        if self.do_match(body, false)? {
                            cnt += 1;
                        } else {
                            failed = true;
                            break;
                        }
                    }
                    if failed {
                        self.ptr = ptr;
                        self.cur_repeat = self.repeats[idx].prev;
                        self.repeats.truncate(idx);
                        return Ok(false);
                    }
                    let mut prev_ptr: Option<usize> = None;
                    loop {
                        let can_more = (pmax == MAXREPEAT || (cnt as u32) < pmax)
                            && Some(self.ptr) != prev_ptr;
                        if !can_more {
                            break;
                        }
                        let save = self.snapshot();
                        prev_ptr = Some(self.ptr);
                        if self.do_match(body, false)? {
                            cnt += 1;
                        } else {
                            self.restore(&save);
                            self.ptr = prev_ptr.unwrap();
                            break;
                        }
                    }
                    self.cur_repeat = self.repeats[idx].prev;
                    self.repeats.truncate(idx);
                    pat += skip + 1;
                    ptr = self.ptr;
                    continue;
                }
                OP_ATOMIC_GROUP => {
                    let skip = code[pat] as usize;
                    self.ptr = ptr;
                    if self.do_match(pat + 1, false)? {
                        pat += skip;
                        ptr = self.ptr;
                    } else {
                        self.ptr = ptr;
                        return Ok(false);
                    }
                }
                OP_GROUPREF => {
                    if !self.groupref_match(pat, GroupRefKind::Exact, end, ptr, &mut ptr) {
                        return Ok(false);
                    }
                    pat += 1;
                }
                OP_GROUPREF_IGNORE => {
                    if !self.groupref_match(pat, GroupRefKind::Ascii, end, ptr, &mut ptr) {
                        return Ok(false);
                    }
                    pat += 1;
                }
                OP_GROUPREF_UNI_IGNORE => {
                    if !self.groupref_match(pat, GroupRefKind::Unicode, end, ptr, &mut ptr) {
                        return Ok(false);
                    }
                    pat += 1;
                }
                OP_GROUPREF_LOC_IGNORE => {
                    if !self.groupref_match(pat, GroupRefKind::Locale, end, ptr, &mut ptr) {
                        return Ok(false);
                    }
                    pat += 1;
                }
                OP_GROUPREF_EXISTS => {
                    let g = code[pat] as usize;
                    let skip = code[pat + 1] as usize;
                    let groupref = (g * 2) as isize;
                    let set = if groupref >= self.lastmark {
                        false
                    } else {
                        let p = self.marks[groupref as usize];
                        let e = self.marks[groupref as usize + 1];
                        !(p < 0 || e < 0 || e < p)
                    };
                    if set {
                        pat += 2;
                    } else {
                        pat += skip;
                    }
                }
                OP_ASSERT => {
                    let skip = code[pat] as usize;
                    let back = code[pat + 1] as usize;
                    if ptr - self.beginning < back {
                        return Ok(false);
                    }
                    let matched = match self.quick_assert(pat + 2, ptr - back) {
                        Some(matched) => matched,
                        None => {
                            self.ptr = ptr - back;
                            self.do_match(pat + 2, false)?
                        }
                    };
                    if !matched {
                        return Ok(false);
                    }
                    pat += skip;
                }
                OP_ASSERT_NOT => {
                    let skip = code[pat] as usize;
                    let back = code[pat + 1] as usize;
                    if ptr - self.beginning >= back {
                        let matched = match self.quick_assert(pat + 2, ptr - back) {
                            Some(matched) => matched,
                            None => {
                                self.ptr = ptr - back;
                                let save = self.snapshot();
                                let matched = self.do_match(pat + 2, false)?;
                                self.restore(&save);
                                matched
                            }
                        };
                        if matched {
                            return Ok(false);
                        }
                    }
                    pat += skip;
                }
                OP_FAILURE => return Ok(false),
                _ => {
                    return Err(value_error(format!(
                        "internal: unsupported sre opcode {op}"
                    )));
                }
            }
        }
    }

    fn groupref_match(
        &self,
        pat: usize,
        kind: GroupRefKind,
        end: usize,
        start_ptr: usize,
        ptr_out: &mut usize,
    ) -> bool {
        let g = self.code[pat] as usize;
        let groupref = (g * 2) as isize;
        if groupref >= self.lastmark {
            return false;
        }
        let p0 = self.marks[groupref as usize];
        let e0 = self.marks[groupref as usize + 1];
        if p0 < 0 || e0 < 0 || e0 < p0 {
            return false;
        }
        let mut p = p0 as usize;
        let e = e0 as usize;
        let mut ptr = start_ptr;
        while p < e {
            if ptr >= end {
                return false;
            }
            let a = cu(self.s[ptr]);
            let b = cu(self.s[p]);
            let eq = match kind {
                GroupRefKind::Exact => a == b,
                GroupRefKind::Ascii => lower_ascii(a) == lower_ascii(b),
                GroupRefKind::Unicode => lower_unicode(a) == lower_unicode(b),
                GroupRefKind::Locale => lower_locale(a) == lower_locale(b),
            };
            if !eq {
                return false;
            }
            p += 1;
            ptr += 1;
        }
        *ptr_out = ptr;
        true
    }

    /// A search: through the pattern's prefilter once its searches have
    /// earned one (see [`Prefilter`]), and otherwise the plain scan,
    /// whose cost is put to the pattern's account while it is counting.
    fn search(&mut self) -> Result<Option<usize>, RuntimeError> {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(hay) = C::narrow(self.s) {
            let cc = self.cc;
            let from = self.start;
            match cc.pre.state.load(Relaxed) {
                PRE_OFF => {}
                PRE_REST if !cc.pre.rest_over(self.end.saturating_sub(from)) => {}
                PRE_COUNTING | PRE_REST => return self.search_counted(),
                _ => {
                    return match cc.pre.ready(cc) {
                        Some(automaton) => self.search_ready(automaton, hay, from, true),
                        None => self.search_counted(),
                    }
                }
            }
        }
        self.search_plain::<false>()
    }

    /// A plain search that keeps count of what it spends (its failed
    /// attempts and scan steps), for the pattern's account.
    #[inline(never)]
    fn search_counted(&mut self) -> Result<Option<usize>, RuntimeError> {
        let cc = self.cc;
        self.scan_from = self.start;
        let found = self.search_plain::<true>()?;
        // (A search that found its match where it started counts too:
        // the automaton would have cost it a call.)
        if cc.pre.counting() {
            let span = found.unwrap_or(self.end).saturating_sub(self.scan_from);
            cc.pre.note_plain(cc, self.tries, self.steps, span);
        }
        self.tries = 0;
        self.steps = 0;
        Ok(found)
    }

    /// The rest of a search, from `from`, with candidate positions taken
    /// from the pattern's automaton: the matcher runs at each start the
    /// automaton allows, so what is found is what [`Self::search_plain`]
    /// finds. `top`: `from` is where the search itself started.
    fn search_ready(
        &mut self,
        automaton: &regex_automata::meta::Regex,
        hay: &[u8],
        from: usize,
        top: bool,
    ) -> Result<Option<usize>, RuntimeError> {
        let code = self.code;
        let end = self.end;
        let pre = &self.cc.pre;
        if from > end || end > hay.len() {
            return Ok(None);
        }
        let pat = if code[0] == OP_INFO {
            1 + code[1] as usize
        } else {
            0
        };
        let hay = &hay[..end];
        let mut ptr = from;
        let mut refused = 0u32;
        loop {
            let input = regex_automata::Input::new(hay).span(ptr..end);
            let Some(m) = automaton.search(&input) else {
                pre.note_ready(end - from, refused, false);
                return Ok(None);
            };
            let at = m.start();
            let first = top && at == from;
            if !first {
                self.must_advance = false;
            }
            self.start = at;
            self.ptr = at;
            if self.do_match(pat, first)? {
                pre.note_ready(at - from, refused, true);
                return Ok(Some(at));
            }
            refused += 1;
            self.must_advance = false;
            self.reset_capture();
            if at >= end {
                pre.note_ready(end - from, refused, false);
                return Ok(None);
            }
            ptr = at + 1;
        }
    }

    /// Called by a plain search each time it has spent
    /// [`PRE_HANDOFF_TRIES`] failed attempts or [`PRE_HANDOFF_STEPS`]
    /// steps, with the next position it would try: puts that work to the
    /// pattern's account and, when the automaton is ready after it,
    /// finishes the search through it (`Some`: the search's answer).
    #[cold]
    #[inline(never)]
    fn search_handoff(&mut self, next: usize) -> Result<Option<Option<usize>>, RuntimeError> {
        let cc = self.cc;
        let (tries, steps) = (self.tries, self.steps);
        self.tries = 0;
        self.steps = 0;
        let Some(hay) = C::narrow(self.s) else {
            return Ok(None);
        };
        if !cc.pre.counting() {
            return Ok(None);
        }
        cc.pre
            .note_plain(cc, tries, steps, next.saturating_sub(self.scan_from));
        self.scan_from = next;
        match cc.pre.ready(cc) {
            Some(automaton) => {
                self.must_advance = false;
                self.search_ready(automaton, hay, next, false).map(Some)
            }
            None => Ok(None),
        }
    }

    /// `SRE(search)` — scan for the leftmost match at or after
    /// `self.start`. Returns the start position of the match on success.
    ///
    /// Like CPython's, it uses the pattern's `INFO` block: a literal
    /// prefix is found with its overlap table (and is the whole match
    /// for a literal pattern), a leading character set skips the
    /// positions that cannot start a match, and the minimum width stops
    /// the scan early. `COUNT`: the search keeps count of what it spends
    /// and stops to account for itself (see [`Self::search_handoff`]).
    #[inline(always)]
    fn search_plain<const COUNT: bool>(&mut self) -> Result<Option<usize>, RuntimeError> {
        let code = self.code;
        let mut ptr = self.start;
        let mut end = self.end;
        if ptr > end {
            return Ok(None);
        }
        let mut pat = 0usize;
        let mut flags = 0u32;
        let mut prefix_len = 0usize;
        let mut prefix_skip = 0usize;
        let mut charset = None;
        if code[0] == OP_INFO {
            // <INFO> <1=skip> <2=flags> <3=min> <4=max> <5=prefix info>
            flags = code[2];
            let min = code[3] as usize;
            if min != 0 && end - ptr < min {
                return Ok(None);
            }
            if min > 1 {
                // Leave at least one character, so the literal search
                // works.
                end -= min - 1;
                if end <= ptr {
                    end = ptr;
                }
            }
            if flags & SRE_INFO_PREFIX != 0 {
                // <length> <skip> <prefix data> <overlap data>
                prefix_len = code[5] as usize;
                prefix_skip = code[6] as usize;
            } else if flags & SRE_INFO_CHARSET != 0 {
                charset = Some(5);
            }
            pat = 1 + code[1] as usize;
        }

        if prefix_len == 1 {
            // The pattern starts with a literal character.
            let c = code[7];
            let end = self.end;
            self.must_advance = false;
            while ptr < end {
                match C::find(&self.s[ptr..end], c) {
                    Some(k) => ptr += k,
                    None => return Ok(None),
                }
                self.start = ptr;
                self.ptr = ptr + prefix_skip;
                if flags & SRE_INFO_LITERAL != 0 {
                    return Ok(Some(ptr));
                }
                if self.do_match(pat + 2 * prefix_skip, false)? {
                    return Ok(Some(ptr));
                }
                self.tries += u32::from(COUNT);
                ptr += 1;
                self.reset_capture();
                if COUNT && self.tries >= PRE_HANDOFF_TRIES {
                    if let Some(found) = self.search_handoff(ptr)? {
                        return Ok(found);
                    }
                }
            }
            return Ok(None);
        }

        if prefix_len > 1 {
            // The pattern starts with a known prefix: use the overlap
            // table to skip forward as fast as possible.
            let prefix = &code[7..7 + prefix_len];
            let overlap = &code[7 + prefix_len - 1..];
            let end = self.end;
            if prefix_len > end - ptr {
                return Ok(None);
            }
            // Over a byte subject, the prefix's searcher finds each
            // place the whole prefix stands.
            if let (Some(hay), Some(finder)) = (C::narrow(self.s), &self.cc.prefix_finder) {
                self.must_advance = false;
                loop {
                    let Some(k) = finder.find(&hay[ptr..end]) else {
                        return Ok(None);
                    };
                    let start = ptr + k;
                    self.start = start;
                    self.ptr = start + prefix_skip;
                    if flags & SRE_INFO_LITERAL != 0 {
                        return Ok(Some(start));
                    }
                    if self.do_match(pat + 2 * prefix_skip, false)? {
                        return Ok(Some(start));
                    }
                    self.tries += u32::from(COUNT);
                    ptr = start + 1;
                    self.reset_capture();
                    if COUNT && self.tries >= PRE_HANDOFF_TRIES {
                        if let Some(found) = self.search_handoff(ptr)? {
                            return Ok(found);
                        }
                    }
                }
            }
            while ptr < end {
                // (Past the next unit equal to the prefix's first.)
                match C::find(&self.s[ptr..end], prefix[0]) {
                    Some(k) => ptr += k + 1,
                    None => return Ok(None),
                }
                if ptr >= end {
                    return Ok(None);
                }
                let mut i = 1usize;
                self.must_advance = false;
                loop {
                    if cu(self.s[ptr]) == prefix[i] {
                        i += 1;
                        if i != prefix_len {
                            ptr += 1;
                            if ptr >= end {
                                return Ok(None);
                            }
                            continue;
                        }
                        // A potential match.
                        let start = ptr - (prefix_len - 1);
                        self.start = start;
                        // (`prefix_skip` may be the whole prefix.)
                        self.ptr = ptr + 1 + prefix_skip - prefix_len;
                        if flags & SRE_INFO_LITERAL != 0 {
                            return Ok(Some(start));
                        }
                        if self.do_match(pat + 2 * prefix_skip, false)? {
                            return Ok(Some(start));
                        }
                        // Close, but no match: try again.
                        self.tries += u32::from(COUNT);
                        ptr += 1;
                        if ptr >= end {
                            return Ok(None);
                        }
                        self.reset_capture();
                        if COUNT && self.tries >= PRE_HANDOFF_TRIES {
                            if let Some(found) = self.search_handoff(start + 1)? {
                                return Ok(found);
                            }
                        }
                    }
                    i = overlap[i] as usize;
                    if i == 0 {
                        break;
                    }
                }
            }
            return Ok(None);
        }

        if let Some(set) = charset {
            // The pattern starts with a character from a known set. The
            // next few positions are tested one by one (a pattern whose
            // matches are dense finds one there); past `near`, a scan
            // of a byte subject finds the next candidate.
            let end = self.end;
            self.must_advance = false;
            let mut scan: Option<Option<(&[u8], Scan<'a>)>> = None;
            let near = ptr.saturating_add(PRE_NEAR).min(end);
            loop {
                let before = ptr;
                while ptr < near && !self.charset(set, cu(self.s[ptr])) {
                    ptr += 1;
                }
                // (A set test is a quarter of a step.)
                let mut steps = (ptr - before) >> 2;
                if ptr >= near && ptr < end {
                    let far = ptr;
                    let scan = scan.get_or_insert_with(|| {
                        let hay = C::narrow(self.s)?;
                        let t = *self.table_of.get(set)?;
                        Some((hay, Scan::of(&self.cc.tables, &self.cc.few, t)?))
                    });
                    match scan {
                        Some((hay, scan)) => {
                            ptr = scan.find(&hay[ptr..end]).map_or(end, |k| ptr + k);
                            steps += (ptr - far) >> scan.unit();
                        }
                        None => {
                            while ptr < end && !self.charset(set, cu(self.s[ptr])) {
                                ptr += 1;
                            }
                            steps += (ptr - far) >> 2;
                        }
                    }
                }
                if COUNT {
                    self.steps += steps;
                }
                if ptr >= end {
                    return Ok(None);
                }
                self.start = ptr;
                self.ptr = ptr;
                if self.do_match(pat, false)? {
                    return Ok(Some(ptr));
                }
                self.tries += u32::from(COUNT);
                ptr += 1;
                self.reset_capture();
                if COUNT && self.tries >= PRE_HANDOFF_TRIES {
                    if let Some(found) = self.search_handoff(ptr)? {
                        return Ok(found);
                    }
                }
            }
        }

        // The general case. When the pattern's first consuming op
        // requires a known character, the positions without one are
        // skipped (a match attempt there would fail at that op).
        let first = self.tail_first(pat);
        if !matches!(first, TailFirst::Any) {
            let start = ptr;
            // Candidate positions end before `limit`. The next few are
            // tested one by one, as above; past `near`, a scan of a byte
            // subject finds the next one.
            let limit = (end + 1).min(self.end);
            let near = ptr.saturating_add(PRE_NEAR);
            let mut scan: Option<Option<(&[u8], Scan<'a>)>> = None;
            // (The steps since `seg` aren't in `self.steps` yet; at
            // `check` the search stops to account for itself. A walk of
            // an alternation's requirements is a step, a test of one
            // character or set a quarter of one, and a scan's as it
            // says.)
            let mut unit = if matches!(first, TailFirst::Branch(_)) {
                0
            } else {
                2
            };
            let mut seg = ptr;
            let mut check = ptr.saturating_add(PRE_HANDOFF_STEPS);
            loop {
                let mut scanned = false;
                if ptr >= near {
                    if scan.is_none() {
                        let found =
                            C::narrow(self.s).and_then(|hay| Some((hay, self.scan_for(first)?)));
                        if let Some((_, found)) = &found {
                            if COUNT {
                                self.steps += (ptr - seg) >> unit;
                            }
                            seg = ptr;
                            unit = found.unit();
                        }
                        scan = Some(found);
                    }
                    if let Some(Some((hay, scan))) = &scan {
                        let next = if ptr < limit {
                            scan.find(&hay[ptr..limit])
                        } else {
                            None
                        };
                        let Some(k) = next else {
                            if COUNT {
                                self.steps += (limit.max(seg) - seg) >> unit;
                            }
                            return Ok(None);
                        };
                        ptr += k;
                        scanned = true;
                    }
                }
                if self.can_start(first, ptr) {
                    self.start = ptr;
                    self.ptr = ptr;
                    if self.do_match(pat, ptr == start)? {
                        if COUNT {
                            self.steps += (ptr - seg) >> unit;
                        }
                        return Ok(Some(ptr));
                    }
                    self.tries += u32::from(COUNT);
                    if COUNT && self.tries >= PRE_HANDOFF_TRIES {
                        check = 0;
                    }
                    self.reset_capture();
                } else if COUNT && scanned {
                    // (An alternation's walk refused what its table
                    // allowed.)
                    self.steps += 1;
                }
                self.must_advance = false;
                if ptr >= end {
                    if COUNT {
                        self.steps += (ptr - seg) >> unit;
                    }
                    return Ok(None);
                }
                ptr += 1;
                if COUNT && ptr >= check {
                    self.steps += (ptr - seg) >> unit;
                    seg = ptr;
                    check = ptr.saturating_add(PRE_HANDOFF_STEPS);
                    if let Some(found) = self.search_handoff(ptr)? {
                        return Ok(found);
                    }
                }
            }
        }
        self.start = ptr;
        self.ptr = ptr;
        let mut matched = self.do_match(pat, true)?;
        self.must_advance = false;
        if !matched
            && code[pat] == OP_AT
            && (code[pat + 1] == AT_BEGINNING || code[pat + 1] == AT_BEGINNING_STRING)
        {
            return Ok(None);
        }
        while !matched && ptr < end {
            self.tries += u32::from(COUNT);
            ptr += 1;
            self.reset_capture();
            if COUNT && self.tries >= PRE_HANDOFF_TRIES {
                if let Some(found) = self.search_handoff(ptr)? {
                    return Ok(found);
                }
            }
            self.start = ptr;
            self.ptr = ptr;
            matched = self.do_match(pat, false)?;
        }
        Ok(matched.then_some(ptr))
    }
}

// ---------------------------------------------------------------------------
// Search prefilter
// ---------------------------------------------------------------------------

/// The start-position prefilter of one compiled pattern (see
/// [`Matcher::search`]).
///
/// A search tries the backtracking matcher at each position its first
/// requirement allows, so a pattern such as `agggtaaa|tttaccct` over
/// text full of `a`s and `t`s enters the matcher at half the positions
/// and fails a few characters in. Once a pattern has spent enough work
/// that way, its code is translated to an automaton that accepts every
/// string the pattern can match (and maybe more: a lookaround counts as
/// met, a backreference as any text), and a search over a byte subject
/// asks the automaton where the next candidate starts. The matcher then
/// runs there as before, so the match, its end and its groups are
/// exactly the backtracking matcher's; the automaton only rules
/// positions out.
pub(crate) struct Prefilter {
    /// [`PRE_COUNTING`], [`PRE_READY`], [`PRE_OFF`] or [`PRE_REST`].
    state: std::sync::atomic::AtomicU8,
    /// While resting: the searches left before counting starts again.
    rest: std::sync::atomic::AtomicU32,
    /// While counting: the estimated cost of the accounted searches as
    /// they ran, how many they were and the positions they covered.
    spent: std::sync::atomic::AtomicU64,
    plain_calls: std::sync::atomic::AtomicU64,
    span: std::sync::atomic::AtomicU64,
    /// What the automaton costs a position it scans, once the pattern
    /// has been translated (0 before: [`PRE_FAST_SCAN_COST`] is assumed).
    scan_cost: std::sync::atomic::AtomicU8,
    /// While ready: searches and positions skipped in the current
    /// window, and candidates the matcher refused or took overall.
    calls: std::sync::atomic::AtomicU32,
    skipped: std::sync::atomic::AtomicU32,
    refused: std::sync::atomic::AtomicU32,
    taken: std::sync::atomic::AtomicU32,
    automaton: std::sync::OnceLock<Option<regex_automata::meta::Regex>>,
}

const PRE_COUNTING: u8 = 0;
const PRE_READY: u8 = 1;
const PRE_OFF: u8 = 2;
/// (Under `WEAVEPY_SRE_PREFILTER=always`: ready at the first search.)
const PRE_EAGER: u8 = 3;
/// Counting found nothing to gain: searches run uncounted for a while.
const PRE_REST: u8 = 4;

/// Estimated instructions of one failed match attempt and of one step
/// of a plain search (a walk of an alternation's requirements; a
/// single test is a fraction of one), and of one call of the automaton
/// and one position it scans, with a literal scan for its prefix and
/// without one.
const PRE_TRY_COST: u64 = 100;
const PRE_STEP_COST: u64 = 32;
const PRE_CALL_COST: u64 = 400;
const PRE_FAST_SCAN_COST: u8 = 2;
const PRE_DFA_SCAN_COST: u8 = 10;
/// The work a pattern's searches must have spent, at one and a half
/// times what the automaton would have, before the automaton is built
/// (a build costs about as much).
const PRE_BUILD_AFTER: u64 = 1_500_000;
/// Searches in a window of the ready state; one whose searches skipped
/// fewer than [`PRE_WINDOW_SKIP`] positions each on average sends the
/// pattern to rest (its matches are dense, so the automaton's call
/// costs more than it saves).
const PRE_WINDOW: u32 = 1024;
const PRE_WINDOW_SKIP: u32 = 8;
/// The accounted searches after which a pattern that hasn't earned
/// anything rests (a search that keeps count costs a dense pattern some
/// seventy instructions more than one that doesn't), the searches a
/// rest lasts, and the span from which a search is counted even then
/// (a scan that long can earn the automaton by itself).
const PRE_REST_CALLS: u64 = 2048;
const PRE_REST_FOR: u32 = 1 << 16;
const PRE_LONG_SPAN: usize = 4096;
/// The positions from a search's start that are tested one by one
/// before a scan is set up for the rest.
const PRE_NEAR: usize = 8;
/// The failed attempts and the steps after which a plain search stops
/// to account for itself (see [`Matcher::search_handoff`]), so that one
/// long scan can earn the automaton and finish through it.
const PRE_HANDOFF_TRIES: u32 = 2048;
const PRE_HANDOFF_STEPS: usize = 16384;
/// The largest repeat count translated as written (a larger minimum
/// declines the pattern; a larger maximum becomes unbounded).
const PRE_MAX_COUNT: u32 = 64;
/// The most code words a translation walks.
const PRE_MAX_NODES: usize = 4096;

/// `WEAVEPY_SRE_PREFILTER`: `0` keeps every search on the plain scan,
/// `always` builds each pattern's automaton at its first search of a
/// byte subject and never gives it up (to test the translation against
/// the matcher over a whole test suite), and `trace` reports each
/// change of a pattern's state.
fn prefilter_mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("WEAVEPY_SRE_PREFILTER").as_deref() {
        Ok("0") => PRE_MODE_NEVER,
        Ok("always") => PRE_MODE_ALWAYS,
        Ok("trace") => PRE_MODE_TRACE,
        _ => PRE_MODE_EARNED,
    })
}

const PRE_MODE_EARNED: u8 = 0;
const PRE_MODE_NEVER: u8 = 1;
const PRE_MODE_ALWAYS: u8 = 2;
const PRE_MODE_TRACE: u8 = 3;

impl Prefilter {
    fn new(code: &[u32]) -> Self {
        use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8};
        let mode = prefilter_mode();
        // A pattern anchored at the start of the string answers a search
        // after one attempt.
        let pat = if code.first() == Some(&OP_INFO) {
            1 + code.get(1).copied().unwrap_or(0) as usize
        } else {
            0
        };
        let anchored = code.get(pat) == Some(&OP_AT)
            && matches!(
                code.get(pat + 1),
                Some(&(AT_BEGINNING | AT_BEGINNING_STRING))
            );
        let state = match mode {
            PRE_MODE_NEVER => PRE_OFF,
            PRE_MODE_ALWAYS => PRE_EAGER,
            _ if anchored => PRE_OFF,
            _ => PRE_COUNTING,
        };
        Prefilter {
            state: AtomicU8::new(state),
            rest: AtomicU32::new(0),
            spent: AtomicU64::new(0),
            plain_calls: AtomicU64::new(0),
            span: AtomicU64::new(0),
            scan_cost: AtomicU8::new(0),
            calls: AtomicU32::new(0),
            skipped: AtomicU32::new(0),
            refused: AtomicU32::new(0),
            taken: AtomicU32::new(0),
            automaton: std::sync::OnceLock::new(),
        }
    }

    /// Whether `spent` is one and a half times what the automaton would
    /// have cost `calls` searches over `span` positions.
    #[inline]
    fn earned(&self, spent: u64, calls: u64, span: u64) -> bool {
        let cost = match self.scan_cost.load(std::sync::atomic::Ordering::Relaxed) {
            0 => PRE_FAST_SCAN_COST,
            cost => cost,
        };
        let priced = calls * PRE_CALL_COST + span * u64::from(cost);
        2 * spent >= 3 * priced
    }

    /// Account one plain search (`tries` failed attempts, `steps` steps,
    /// `span` positions covered), and build the automaton when the
    /// pattern has earned it.
    #[inline]
    fn note_plain(&self, cc: &CompiledCode, tries: u32, steps: usize, span: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let spent = self.spent.load(Relaxed)
            + u64::from(tries) * PRE_TRY_COST
            + steps as u64 * PRE_STEP_COST;
        let calls = self.plain_calls.load(Relaxed) + 1;
        let span = self.span.load(Relaxed) + span as u64;
        self.spent.store(spent, Relaxed);
        self.plain_calls.store(calls, Relaxed);
        self.span.store(span, Relaxed);
        if spent >= PRE_BUILD_AFTER && self.earned(spent, calls, span) {
            self.arm(cc, spent, calls, span);
        } else if calls >= PRE_REST_CALLS && !self.earned(spent, calls, span) {
            self.demote(PRE_REST, calls as u32, 0);
        }
    }

    /// One more search of a resting pattern, over `span` positions:
    /// whether it is to be counted (a long one, or the rest is over).
    #[inline]
    fn rest_over(&self, span: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if span >= PRE_LONG_SPAN {
            return true;
        }
        let left = self.rest.load(Relaxed);
        self.rest.store(left.wrapping_sub(1), Relaxed);
        left <= 1 && self.wake()
    }

    #[cold]
    #[inline(never)]
    fn wake(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let _ = self
            .state
            .compare_exchange(PRE_REST, PRE_COUNTING, Relaxed, Relaxed);
        true
    }

    /// The pattern's searches have earned the automaton at the price
    /// assumed so far: translate the code, settle the price, and build
    /// the automaton if the searches have earned it at that price too.
    #[cold]
    #[inline(never)]
    fn arm(&self, cc: &CompiledCode, spent: u64, calls: u64, span: u64) {
        use std::sync::atomic::Ordering::Relaxed;
        let trace = prefilter_mode() == PRE_MODE_TRACE;
        let mut ready = self.automaton.get().is_some_and(Option::is_some);
        if self.automaton.get().is_none() {
            let Some(hir) = prefilter_expression(cc) else {
                if trace {
                    eprintln!("sre prefilter: {} words declined", cc.code.len());
                }
                self.state.store(PRE_OFF, Relaxed);
                return;
            };
            if self.scan_cost.load(Relaxed) == 0 {
                use regex_automata::util::prefilter::Prefilter as Literals;
                let fast =
                    Literals::from_hir_prefix(regex_automata::MatchKind::LeftmostFirst, &hir)
                        .is_some_and(|p| p.is_fast());
                let cost = if fast {
                    PRE_FAST_SCAN_COST
                } else {
                    PRE_DFA_SCAN_COST
                };
                self.scan_cost.store(cost, Relaxed);
                if !self.earned(spent, calls, span) && prefilter_mode() != PRE_MODE_ALWAYS {
                    if trace {
                        eprintln!(
                            "sre prefilter: {} words wait at scan cost {cost}, spent {spent} \
                             calls {calls} span {span}",
                            cc.code.len()
                        );
                    }
                    return;
                }
            }
            ready = self
                .automaton
                .get_or_init(|| prefilter_automaton(&hir))
                .is_some();
        }
        if trace {
            eprintln!(
                "sre prefilter: {} words {}, spent {spent} calls {calls} span {span}",
                cc.code.len(),
                if ready { "ready" } else { "not built" },
            );
        }
        self.spent.store(0, Relaxed);
        self.plain_calls.store(0, Relaxed);
        self.span.store(0, Relaxed);
        self.calls.store(0, Relaxed);
        self.skipped.store(0, Relaxed);
        self.state
            .store(if ready { PRE_READY } else { PRE_OFF }, Relaxed);
    }

    /// Whether plain searches are being put to the pattern's account (a
    /// resting pattern's long ones are).
    #[inline]
    fn counting(&self) -> bool {
        matches!(
            self.state.load(std::sync::atomic::Ordering::Relaxed),
            PRE_COUNTING | PRE_REST
        )
    }

    /// The automaton, while searches go through it.
    #[inline]
    fn ready(&self, cc: &CompiledCode) -> Option<&regex_automata::meta::Regex> {
        match self.state.load(std::sync::atomic::Ordering::Relaxed) {
            PRE_READY => self.automaton.get()?.as_ref(),
            PRE_EAGER => self.arm_now(cc),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    fn arm_now(&self, cc: &CompiledCode) -> Option<&regex_automata::meta::Regex> {
        self.arm(cc, u64::MAX / 8, 0, 0);
        if self.state.load(std::sync::atomic::Ordering::Relaxed) != PRE_READY {
            return None;
        }
        self.automaton.get()?.as_ref()
    }

    /// Account one search through the automaton that skipped `skipped`
    /// positions and had `refused` candidates the matcher turned down.
    #[inline]
    fn note_ready(&self, skipped: usize, refused: u32, found: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        let calls = self.calls.load(Relaxed) + 1;
        let skip = self
            .skipped
            .load(Relaxed)
            .saturating_add(skipped.min(1 << 20) as u32);
        if refused != 0 || found {
            let bad = self.refused.load(Relaxed).saturating_add(refused);
            let good = self.taken.load(Relaxed).saturating_add(u32::from(found));
            self.refused.store(bad, Relaxed);
            self.taken.store(good, Relaxed);
            // An automaton far looser than the pattern only adds its
            // scans to the matcher's.
            if bad > 256 && bad / 4 > good {
                self.demote(PRE_OFF, bad, good);
                return;
            }
        }
        if calls >= PRE_WINDOW {
            if skip < calls * PRE_WINDOW_SKIP {
                self.demote(PRE_REST, calls, skip);
            }
            self.calls.store(0, Relaxed);
            self.skipped.store(0, Relaxed);
        } else {
            self.calls.store(calls, Relaxed);
            self.skipped.store(skip, Relaxed);
        }
    }

    /// Leave the current state for `state`, off or a rest (unless every
    /// search is to go through the automaton).
    #[cold]
    #[inline(never)]
    fn demote(&self, state: u8, a: u32, b: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        let mode = prefilter_mode();
        if mode == PRE_MODE_ALWAYS {
            return;
        }
        if mode == PRE_MODE_TRACE {
            if state == PRE_OFF {
                eprintln!("sre prefilter: off, refused {a} taken {b}");
            } else {
                eprintln!("sre prefilter: resting, {a} calls skipped {b}");
            }
        }
        if state == PRE_REST {
            self.spent.store(0, Relaxed);
            self.span.store(0, Relaxed);
            self.plain_calls.store(0, Relaxed);
            self.rest.store(PRE_REST_FOR, Relaxed);
        }
        self.state.store(state, Relaxed);
    }
}

/// The expression [`PreTranslator`] gives for `cc`'s code, or `None` for
/// code it declines and for a pattern that can match the empty string
/// (every position is a candidate).
#[cold]
fn prefilter_expression(cc: &CompiledCode) -> Option<regex_syntax::hir::Hir> {
    let code = &cc.code[..];
    let pat = if code.first() == Some(&OP_INFO) {
        1 + *code.get(1)? as usize
    } else {
        0
    };
    let stop = code.len().checked_sub(1)?;
    if code[stop] != OP_SUCCESS || pat > stop {
        return None;
    }
    let mut tr = PreTranslator {
        code,
        is_str: cc.is_str == Some(true),
        nodes: 0,
    };
    let hir = tr.seq(pat, stop)?;
    if hir.properties().minimum_len().is_none_or(|n| n == 0) {
        return None;
    }
    Some(hir)
}

/// The automaton for `hir` over bytes, or `None` for one that would be
/// too large.
#[cold]
fn prefilter_automaton(hir: &regex_syntax::hir::Hir) -> Option<regex_automata::meta::Regex> {
    use regex_automata::meta;
    let config = meta::Config::new()
        .utf8_empty(false)
        .which_captures(regex_automata::nfa::thompson::WhichCaptures::Implicit)
        .nfa_size_limit(Some(1 << 19))
        .hybrid_cache_capacity(1 << 20)
        // (Only where a match starts is asked: the lazy automaton and
        // its fallback answer that, and the engines that resolve groups
        // or trade a long build for a faster scan aren't built.)
        .onepass(false)
        .backtrack(false)
        .dfa(false);
    meta::Builder::new()
        .configure(config)
        .build_from_hir(hir)
        .ok()
}

/// Translates compiled code to a `regex-syntax` expression over bytes
/// whose language holds every string the code can match from a given
/// position of a byte subject. Each single-character test becomes the
/// class of the 256 byte values the matcher's own test accepts, so the
/// case-folding and category rules are the matcher's; greedy, lazy and
/// possessive repeats are one repeat (they differ in which match is
/// found, not in whether one starts here); a lookaround is dropped and a
/// backreference is any text, which only widen the language. Locale
/// tests and conditional groups decline.
struct PreTranslator<'a> {
    code: &'a [u32],
    /// A `str` pattern: its byte subjects are ASCII text, where the
    /// Unicode word test is the ASCII one.
    is_str: bool,
    nodes: usize,
}

impl PreTranslator<'_> {
    fn class(pred: impl Fn(u32) -> Option<bool>) -> Option<regex_syntax::hir::Hir> {
        use regex_syntax::hir::{Class, ClassBytes, ClassBytesRange, Hir};
        let mut ranges = Vec::new();
        let mut open: Option<u8> = None;
        for ch in 0..=255u8 {
            let on = pred(u32::from(ch))?;
            match (on, open) {
                (true, None) => open = Some(ch),
                (false, Some(lo)) => {
                    ranges.push(ClassBytesRange::new(lo, ch - 1));
                    open = None;
                }
                _ => {}
            }
        }
        if let Some(lo) = open {
            ranges.push(ClassBytesRange::new(lo, 255));
        }
        Some(Hir::class(Class::Bytes(ClassBytes::new(ranges))))
    }

    fn repeat(sub: regex_syntax::hir::Hir, min: u32, max: u32) -> Option<regex_syntax::hir::Hir> {
        use regex_syntax::hir::{Hir, Repetition};
        if min > PRE_MAX_COUNT {
            return None;
        }
        let max = (max != MAXREPEAT && max <= PRE_MAX_COUNT).then_some(max);
        Some(Hir::repetition(Repetition {
            min,
            max,
            greedy: true,
            sub: Box::new(sub),
        }))
    }

    /// The expression for the ops in `[pos, limit)`, which must end
    /// exactly at `limit`.
    fn seq(&mut self, mut pos: usize, limit: usize) -> Option<regex_syntax::hir::Hir> {
        use regex_syntax::hir::{Hir, Look};
        let code = self.code;
        let mut parts = Vec::new();
        while pos < limit {
            self.nodes += 1;
            if self.nodes > PRE_MAX_NODES {
                return None;
            }
            let op = *code.get(pos)?;
            let arg = code.get(pos + 1).copied();
            match op {
                OP_MARK => pos += 2,
                OP_LITERAL => {
                    let c = arg?;
                    parts.push(Self::class(|ch| Some(ch == c))?);
                    pos += 2;
                }
                OP_NOT_LITERAL => {
                    let c = arg?;
                    parts.push(Self::class(|ch| Some(ch != c))?);
                    pos += 2;
                }
                OP_LITERAL_IGNORE => {
                    let c = arg?;
                    parts.push(Self::class(|ch| Some(lower_ascii(ch) == c))?);
                    pos += 2;
                }
                OP_NOT_LITERAL_IGNORE => {
                    let c = arg?;
                    parts.push(Self::class(|ch| Some(lower_ascii(ch) != c))?);
                    pos += 2;
                }
                OP_LITERAL_UNI_IGNORE => {
                    let c = arg?;
                    parts.push(Self::class(|ch| Some(lower_unicode(ch) == c))?);
                    pos += 2;
                }
                OP_NOT_LITERAL_UNI_IGNORE => {
                    let c = arg?;
                    parts.push(Self::class(|ch| Some(lower_unicode(ch) != c))?);
                    pos += 2;
                }
                OP_ANY => {
                    parts.push(Self::class(|ch| Some(!is_linebreak(ch)))?);
                    pos += 1;
                }
                OP_ANY_ALL => {
                    parts.push(Self::class(|_| Some(true))?);
                    pos += 1;
                }
                OP_CATEGORY => {
                    let c = arg?;
                    if matches!(c, CAT_LOC_WORD | CAT_LOC_NOT_WORD) {
                        return None;
                    }
                    parts.push(Self::class(|ch| Some(category(c, ch)))?);
                    pos += 2;
                }
                OP_IN | OP_IN_IGNORE | OP_IN_UNI_IGNORE => {
                    let skip = arg? as usize;
                    let set = pos + 2;
                    let fold: fn(u32) -> u32 = match op {
                        OP_IN => |ch| ch,
                        OP_IN_IGNORE => lower_ascii,
                        _ => lower_unicode,
                    };
                    parts.push(Self::class(|ch| charset_checked(code, set, fold(ch)))?);
                    pos += 1 + skip;
                }
                OP_AT => {
                    let look = match arg? {
                        AT_BEGINNING | AT_BEGINNING_STRING => Some(Look::Start),
                        AT_BEGINNING_LINE => Some(Look::StartLF),
                        // (`$` without MULTILINE: the end, or before a
                        // final line break; before any line break here.)
                        AT_END | AT_END_LINE => Some(Look::EndLF),
                        AT_END_STRING => Some(Look::End),
                        AT_BOUNDARY => Some(Look::WordAscii),
                        AT_NON_BOUNDARY => Some(Look::WordAsciiNegate),
                        AT_UNI_BOUNDARY if self.is_str => Some(Look::WordAscii),
                        AT_UNI_NON_BOUNDARY if self.is_str => Some(Look::WordAsciiNegate),
                        _ => None,
                    };
                    if let Some(look) = look {
                        parts.push(Hir::look(look));
                    }
                    pos += 2;
                }
                OP_BRANCH => {
                    // <BRANCH> (<skip> alternative <JUMP> <skip>)* <0>
                    let mut alts = Vec::new();
                    let mut alt = pos + 1;
                    loop {
                        let skip = *code.get(alt)? as usize;
                        if skip == 0 {
                            break;
                        }
                        let jump = (alt + skip).checked_sub(2)?;
                        if jump <= alt || *code.get(jump)? != OP_JUMP {
                            return None;
                        }
                        alts.push(self.seq(alt + 1, jump)?);
                        alt += skip;
                    }
                    parts.push(Hir::alternation(alts));
                    pos = alt + 1;
                }
                OP_REPEAT_ONE | OP_MIN_REPEAT_ONE | OP_POSSESSIVE_REPEAT_ONE => {
                    // <op> <skip> <min> <max> item <SUCCESS> tail
                    let stop = pos + arg? as usize;
                    if *code.get(stop)? != OP_SUCCESS {
                        return None;
                    }
                    let (min, max) = (*code.get(pos + 2)?, *code.get(pos + 3)?);
                    let sub = self.seq(pos + 4, stop)?;
                    parts.push(Self::repeat(sub, min, max)?);
                    pos = stop + 1;
                }
                OP_REPEAT | OP_POSSESSIVE_REPEAT => {
                    // <op> <skip> <min> <max> body <until> tail
                    let until = pos + 1 + arg? as usize;
                    let ends = *code.get(until)?;
                    let closes = if op == OP_REPEAT {
                        matches!(ends, OP_MAX_UNTIL | OP_MIN_UNTIL)
                    } else {
                        ends == OP_SUCCESS
                    };
                    if !closes {
                        return None;
                    }
                    let (min, max) = (*code.get(pos + 2)?, *code.get(pos + 3)?);
                    let sub = self.seq(pos + 4, until)?;
                    parts.push(Self::repeat(sub, min, max)?);
                    pos = until + 1;
                }
                OP_ATOMIC_GROUP => {
                    // <ATOMIC_GROUP> <skip> body <SUCCESS> tail
                    let stop = pos + arg? as usize;
                    if *code.get(stop)? != OP_SUCCESS {
                        return None;
                    }
                    parts.push(self.seq(pos + 2, stop)?);
                    pos = stop + 1;
                }
                OP_ASSERT | OP_ASSERT_NOT => {
                    // <op> <skip> <back> body <SUCCESS> tail
                    let skip = arg? as usize;
                    if skip < 2 {
                        return None;
                    }
                    pos += 1 + skip;
                }
                OP_GROUPREF | OP_GROUPREF_IGNORE | OP_GROUPREF_UNI_IGNORE => {
                    arg?;
                    let any = Self::class(|_| Some(true))?;
                    parts.push(Self::repeat(any, 0, MAXREPEAT)?);
                    pos += 2;
                }
                _ => return None,
            }
        }
        (pos == limit).then(|| Hir::concat(parts))
    }
}

#[derive(Clone, Copy)]
enum GroupRefKind {
    Exact,
    Ascii,
    Unicode,
    Locale,
}

// ---------------------------------------------------------------------------
// Module functions
// ---------------------------------------------------------------------------

fn arg_i64(args: &[Object], i: usize, name: &str) -> Result<i64, RuntimeError> {
    args.get(i)
        .and_then(|o| o.as_i64())
        .ok_or_else(|| type_error(format!("_sre: expected int for {name}")))
}

/// Read a Python sequence of small ints into a `Vec<u32>`.
fn codeseq_to_vec(obj: &Object) -> Result<Vec<u32>, RuntimeError> {
    let collect = |items: &[Object]| -> Result<Vec<u32>, RuntimeError> {
        let mut out = Vec::with_capacity(items.len());
        for it in items {
            let v = it
                .as_i64()
                .ok_or_else(|| type_error("_sre.compile: code must be a sequence of ints"))?;
            if !(0..=i64::from(u32::MAX)).contains(&v) {
                return Err(value_error("_sre.compile: code value out of range"));
            }
            out.push(v as u32);
        }
        Ok(out)
    };
    match obj {
        Object::List(l) => collect(&l.borrow()),
        Object::Tuple(t) => collect(t),
        _ => Err(type_error("_sre.compile: code must be a list or tuple")),
    }
}

/// Decode the subject into code points (str) or byte values (bytes).
fn subject_to_vec(obj: &Object) -> Result<Vec<u32>, RuntimeError> {
    match obj {
        Object::Str(s) => Ok(s.chars().map(|c| c as u32).collect()),
        // A `str` carrying lone surrogates is already a code-point vector;
        // matching over it lets `re` operate on `surrogateescape` data and
        // `chr(0xD800)` strings instead of raising `TypeError`.
        Object::WStr(s) => Ok(s.to_vec()),
        Object::Bytes(b) => Ok(b.iter().map(|&x| u32::from(x)).collect()),
        Object::ByteArray(b) => Ok(b.borrow().iter().map(|&x| u32::from(x)).collect()),
        // CPython's `_sre` accepts any buffer-protocol subject; h11 and
        // urllib3 match patterns against `memoryview` windows.
        Object::MemoryView(mv) => Ok(mv.to_bytes().into_iter().map(u32::from).collect()),
        // A buffer-protocol exporter: `re.search(b'…', mmap.mmap(…))` scans
        // the mapping directly in CPython (`test_mmap.test_basic`).
        Object::Instance(inst) if inst.cls().mro.borrow().iter().any(|t| t.name == "mmap") => {
            match crate::stdlib::mmap_mod::shared_buffer(inst) {
                Some(buf) => {
                    // SAFETY: the region pointer is stable while `buf` (an
                    // `Arc` to the mapping) is held; GIL-serialised access.
                    let bytes =
                        unsafe { std::slice::from_raw_parts(buf.data_ptr(), buf.byte_len()) };
                    Ok(bytes.iter().map(|&x| u32::from(x)).collect())
                }
                None => Err(value_error("mmap closed or invalid")),
            }
        }
        // `str`/`bytes` subclass instances (e.g. email's `ValueTerminal(str)`):
        // CPython's `_sre` accepts any `PyUnicode`/buffer, subclasses
        // included. Unwrap the native payload the subclass instance carries.
        other => {
            if let Some(native) = other.native_value() {
                if matches!(
                    native,
                    Object::Str(_)
                        | Object::WStr(_)
                        | Object::Bytes(_)
                        | Object::ByteArray(_)
                        | Object::MemoryView(_)
                ) {
                    return subject_to_vec(&native);
                }
            }
            // Any other buffer-protocol exporter (`array.array` —
            // test_re test_empty_array): CPython's `_sre` takes the
            // C-contiguous byte view.
            if let Some(bytes) = other.as_bytes_view() {
                return Ok(bytes.into_iter().map(u32::from).collect());
            }
            Err(type_error("expected string or bytes-like object"))
        }
    }
}

thread_local! {
    /// One-entry decode cache for [`sre_exec`]. Regex-driven scanners
    /// (`json`'s pure-Python decoder, `re.finditer`, tokenizers) repeatedly
    /// call `match`/`search` on the *same* large subject at advancing
    /// positions. Decoding the whole subject to code points on every call is
    /// O(n), so a full scan degrades to O(n²) — the cause of `test_json`'s
    /// deep-recursion cases taking minutes. Keying on the subject's heap
    /// identity (and holding the source object so its pointer can't be
    /// reused) makes repeated matches on one immutable subject O(1) after the
    /// first decode.
    static SUBJECT_CACHE: crate::gil::ReleaseUnderGil<std::cell::RefCell<Option<(usize, Object, Rc<Vec<u32>>)>>> = const { crate::gil::ReleaseUnderGil::new(std::cell::RefCell::new(None)) };
}

/// Stable heap-identity key for an immutable subject. Returns `None` for
/// subjects that must never be cached because their contents can change
/// behind the same pointer (mutable `bytearray`).
fn subject_cache_key(obj: &Object) -> Option<usize> {
    match obj {
        Object::Str(s) => Some(SharedStr::as_ptr(s).cast::<u8>() as usize),
        Object::WStr(s) => Some(ThinArc::as_ptr(s).cast::<u8>() as usize),
        Object::Bytes(b) => Some(ThinArc::as_ptr(b).cast::<u8>() as usize),
        _ => None,
    }
}

/// Decode the subject into code points, reusing the thread-local cache when
/// the same immutable subject is matched repeatedly.
pub(crate) fn decode_subject_cached(obj: &Object) -> Result<Rc<Vec<u32>>, RuntimeError> {
    let Some(key) = subject_cache_key(obj) else {
        return Ok(Rc::new(subject_to_vec(obj)?));
    };
    let cached = SUBJECT_CACHE.with(|c| match &*c.borrow() {
        Some((k, _, v)) if *k == key => Some(v.clone()),
        _ => None,
    });
    if let Some(v) = cached {
        return Ok(v);
    }
    let v = Rc::new(subject_to_vec(obj)?);
    // Hold a clone of the source object so `key` (its heap pointer) stays
    // valid — a freed allocation could otherwise be reused by a different
    // string and alias this entry.
    SUBJECT_CACHE.with(|c| *c.borrow_mut() = Some((key, obj.clone(), v.clone())));
    Ok(v)
}

/// `_sre.compile(code, groups)` → an integer handle into the registry.
fn sre_compile(args: &[Object]) -> Result<Object, RuntimeError> {
    let code = codeseq_to_vec(
        args.first()
            .ok_or_else(|| type_error("_sre.compile: code"))?,
    )?;
    let groups = arg_i64(args, 1, "groups")?.max(0) as usize;
    Ok(Object::Int(register_code(code, groups, None)))
}

/// `_sre.compile_code(pattern, code, groups)`: [`sre_compile`] for a
/// pattern whose source (`str`, bytes-like, or `None`) fixes the subject
/// type it accepts.
pub(crate) fn compile_code(
    pattern: &Object,
    code: &Object,
    groups: &Object,
) -> Result<i64, RuntimeError> {
    let code = codeseq_to_vec(code)?;
    let groups = groups
        .as_i64()
        .ok_or_else(|| type_error("_sre: expected int for groups"))?
        .max(0) as usize;
    let is_str = match pattern {
        Object::None => None,
        Object::Str(_) | Object::WStr(_) => Some(true),
        other => Some(matches!(
            other.native_value(),
            Some(Object::Str(_) | Object::WStr(_))
        )),
    };
    Ok(register_code(code, groups, is_str))
}

/// A successful match: its span, and the capture state its group spans
/// are read from.
pub(crate) struct Found<'m> {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// The last matched group (`-1` for none).
    pub(crate) lastindex: isize,
    groups: usize,
    marks: &'m [isize],
    lastmark: isize,
}

impl Found<'_> {
    /// The number of capturing groups.
    #[inline]
    pub(crate) fn groups(&self) -> usize {
        self.groups
    }

    /// Group `g`'s span (group 0 is the match), `(-1, -1)` for a group
    /// that did not take part, normalized the way CPython's
    /// `pattern_new_match` does.
    #[inline]
    pub(crate) fn span(&self, g: usize) -> (i64, i64) {
        if g == 0 {
            return (self.start as i64, self.end as i64);
        }
        let j = 2 * (g - 1);
        if (j + 1) as isize <= self.lastmark && self.marks[j] >= 0 && self.marks[j + 1] >= 0 {
            (self.marks[j] as i64, self.marks[j + 1] as i64)
        } else {
            (-1, -1)
        }
    }

    /// Every group's span, flat (`span(g)` at `2 * g`), into `flat`: its
    /// `2 * (groups + 1)` entries, which the caller filled with `-1`.
    #[inline]
    pub(crate) fn spans_into(&self, flat: &mut [i64]) {
        let (whole, rest) = flat.split_at_mut(2);
        whole[0] = self.start as i64;
        whole[1] = self.end as i64;
        let (outs, pairs) = (rest.as_chunks_mut::<2>().0, self.marks.as_chunks::<2>().0);
        for (g, (out, pair)) in outs.iter_mut().zip(pairs).enumerate() {
            if (2 * g + 1) as isize <= self.lastmark && pair[0] >= 0 && pair[1] >= 0 {
                *out = [pair[0] as i64, pair[1] as i64];
            }
        }
    }

    /// Entry `i` of the flat list of spans (`span(i / 2)`'s start or end).
    #[inline]
    pub(crate) fn mark(&self, i: usize) -> i64 {
        let (a, b) = self.span(i / 2);
        if i.is_multiple_of(2) {
            a
        } else {
            b
        }
    }
}

/// One `SRE(match)` / `SRE(search)` over `subject[pos..endpos]`.
///
/// `mode` 0 searches, 1 matches at `pos`, 2 must match all of
/// `[pos, endpos)`. On a match the result is `f` applied to it.
pub(crate) fn exec_found<C: SreChar, R>(
    cc: &CompiledCode,
    subject: &[C],
    pos: usize,
    endpos: usize,
    mode: i64,
    must_advance: bool,
    f: impl FnOnce(&Found<'_>) -> R,
) -> Result<Option<R>, RuntimeError> {
    if pos > endpos {
        return Ok(None);
    }
    // (Checked in debug builds against the matcher itself.)
    let refused = mode != 0 && pos < endpos && cc.refuses(subject, pos);
    if refused && !cfg!(debug_assertions) {
        return Ok(None);
    }
    // `(?s:A.*B)\Z` (see `dotall_shape`): the rest of the subject, if it
    // starts with `A` and ends with `B`. A search with an `A` may start
    // further on: the matcher's. (Never empty, so a match that must
    // advance does.)
    if let Some(sh) = cc
        .shape
        .as_ref()
        .filter(|sh| mode != 0 || sh.prefix.is_empty())
    {
        let same = |at: usize, lit: &[u32]| {
            subject[at..at + lit.len()]
                .iter()
                .zip(lit)
                .all(|(&c, &l)| c.into() == l)
        };
        let (np, ns) = (sh.prefix.len(), sh.suffix.len());
        let hit = endpos - pos >= np + ns && same(pos, &sh.prefix) && same(endpos - ns, &sh.suffix);
        return Ok(hit.then(|| {
            f(&Found {
                start: pos,
                end: endpos,
                lastindex: -1,
                groups: 0,
                marks: &[],
                lastmark: -1,
            })
        }));
    }
    let mut m = Matcher::new(subject, cc, MarkBuf::new(cc.groups * 2));
    m.end = endpos;
    m.start = pos;
    m.ptr = pos;
    m.must_advance = must_advance;
    let (mstart, ok) = match mode {
        // 1 = match (anchored at pos)
        1 => {
            let r = m.do_match(0, true)?;
            (pos, r)
        }
        // 2 = fullmatch (anchored + must reach endpos)
        2 => {
            m.match_all = true;
            let r = m.do_match(0, true)?;
            (pos, r)
        }
        // 0 = search
        _ => match m.search()? {
            Some(s) => (s, true),
            None => (0, false),
        },
    };
    if !ok {
        return Ok(None);
    }
    debug_assert!(!refused, "a match at {pos}, which the start gate refuses");
    Ok(Some(f(&Found {
        start: mstart,
        end: m.ptr,
        lastindex: m.lastindex,
        groups: cc.groups,
        marks: &m.marks,
        lastmark: m.lastmark,
    })))
}

/// `_sre.exec(handle, string, pos, endpos, mode, must_advance)`.
///
/// Returns `None` on no match, otherwise a tuple
/// `(start, end, lastindex, marks)` where `marks` is a tuple of
/// `2 * groups` code-point indices (`-1` for an unset group).
fn sre_exec(args: &[Object]) -> Result<Object, RuntimeError> {
    let handle = arg_i64(args, 0, "handle")?;
    let cc = compiled(handle).ok_or_else(|| value_error("_sre.exec: invalid pattern handle"))?;
    let subject =
        decode_subject_cached(args.get(1).ok_or_else(|| type_error("_sre.exec: string"))?)?;
    let slen = subject.len() as i64;
    let pos = arg_i64(args, 2, "pos")?.clamp(0, slen) as usize;
    let endpos = arg_i64(args, 3, "endpos")?.clamp(0, slen) as usize;
    let mode = arg_i64(args, 4, "mode")?;
    let must_advance = args
        .get(5)
        .map(|o| o.as_i64().unwrap_or(0) != 0)
        .unwrap_or(false);
    let found = exec_found(cc, &subject[..], pos, endpos, mode, must_advance, |f| {
        Object::new_tuple_array([
            Object::Int(f.start as i64),
            Object::Int(f.end as i64),
            Object::Int(f.lastindex as i64),
            Object::new_tuple(
                (2..2 + 2 * f.groups())
                    .map(|i| Object::Int(f.mark(i)))
                    .collect(),
            ),
        ])
    })?;
    Ok(found.unwrap_or(Object::None))
}

fn sre_ascii_tolower(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Int(i64::from(lower_ascii(
        arg_i64(args, 0, "ch")? as u32
    ))))
}
fn sre_ascii_iscased(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(ascii_iscased(arg_i64(args, 0, "ch")? as u32)))
}
fn sre_unicode_tolower(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Int(i64::from(lower_unicode(
        arg_i64(args, 0, "ch")? as u32,
    ))))
}
fn sre_unicode_iscased(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Bool(
        unicode_iscased(arg_i64(args, 0, "ch")? as u32),
    ))
}
fn sre_getcodesize(_args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(Object::Int(CODESIZE))
}
/// `_sre.getlower(ch, flags)`.
fn sre_getlower(args: &[Object]) -> Result<Object, RuntimeError> {
    let ch = arg_i64(args, 0, "ch")? as u32;
    let flags = arg_i64(args, 1, "flags").unwrap_or(0);
    // SRE_FLAG_LOCALE = 4, SRE_FLAG_UNICODE = 32
    let lowered = if flags & 4 != 0 {
        lower_locale(ch)
    } else if flags & 32 != 0 {
        lower_unicode(ch)
    } else {
        lower_ascii(ch)
    };
    Ok(Object::Int(i64::from(lowered)))
}

/// The version of the regular-expression compiler whose programs
/// `_sre._cache_get` keeps: its Python sources' hashes and this engine's
/// program format.
fn compiler_tag() -> u64 {
    static TAG: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TAG.get_or_init(|| {
        let mut h = (MAGIC as u64) ^ ((CODESIZE as u64) << 32);
        for name in ["re._parser", "re._compiler", "re._constants", "re._casefix"] {
            let src =
                super::frozen_lookup(name).map_or(0, |m| super::frozen_source_hash(name, m.source));
            h = (h ^ src).wrapping_mul(0x0100_0000_01b3).rotate_left(17);
        }
        h
    })
}

/// `_sre._cache_get(key)`: the bytes `_cache_put` stored for the bytes
/// `key` (a pattern's compile, as `re._compiler` keys it), or `None`.
fn sre_cache_get(args: &[Object]) -> Result<Object, RuntimeError> {
    let Some(Object::Bytes(key)) = args.first() else {
        return Ok(Object::None);
    };
    Ok(
        crate::frozen_code_cache::result_get("re", compiler_tag(), key)
            .map_or(Object::None, Object::new_bytes),
    )
}

/// `_sre._cache_put(key, value)`: keep the bytes `value` for `key`, for
/// later processes' `_cache_get`. `False` once this process's results
/// are no longer kept, so the compiler stops serializing them.
fn sre_cache_put(args: &[Object]) -> Result<Object, RuntimeError> {
    let keeps = match args {
        [Object::Bytes(key), Object::Bytes(value)] => {
            crate::frozen_code_cache::result_put("re", compiler_tag(), key, value)
        }
        _ => true,
    };
    Ok(Object::Bool(keeps))
}

fn b(name: &'static str, body: fn(&[Object]) -> Result<Object, RuntimeError>) -> Object {
    Object::Builtin(Rc::new(BuiltinFn {
        name,
        binds_instance: false,
        call: crate::plain_args::call(name, body),
        call_kw: None,
    }))
}

pub fn build(_cache: &ModuleCache) -> Rc<PyModule> {
    let dict = Rc::new(RefCell::new(DictData::default()));
    {
        let mut d = dict.borrow_mut();
        d.insert(
            DictKey(Object::from_static("__name__")),
            Object::from_static("_sre"),
        );
        d.insert(
            DictKey(Object::from_static("__doc__")),
            Object::from_static("WeavePy native SRE regular-expression core (RFC 0035)."),
        );
        d.insert(DictKey(Object::from_static("MAGIC")), Object::Int(MAGIC));
        d.insert(
            DictKey(Object::from_static("CODESIZE")),
            Object::Int(CODESIZE),
        );
        d.insert(
            DictKey(Object::from_static("MAXREPEAT")),
            Object::Int(MAXREPEAT_I64),
        );
        d.insert(
            DictKey(Object::from_static("MAXGROUPS")),
            Object::Int(MAXGROUPS),
        );
        d.insert(
            DictKey(Object::from_static("compile")),
            b("compile", sre_compile),
        );
        d.insert(DictKey(Object::from_static("exec")), b("exec", sre_exec));
        for (name, f) in [
            (
                "install",
                super::sre_objects::install as fn(&[Object]) -> Result<Object, RuntimeError>,
            ),
            ("make_pattern", super::sre_objects::make_pattern),
            ("exec_match", super::sre_objects::exec_match),
            ("clear_templates", super::sre_objects::clear_templates),
            ("_cache_get", sre_cache_get),
            ("_cache_put", sre_cache_put),
        ] {
            let builtin = b(name, f);
            // (`Pattern._exec`'s match, once a search: over a `str` or
            // `bytes` subject it runs no Python code, and compiled code
            // calls it in place.)
            if name == "exec_match" {
                if let Object::Builtin(bf) = &builtin {
                    crate::leaf_builtins::register_fast(bf, |args| {
                        matches!(args.get(1), Some(Object::Str(_) | Object::Bytes(_)))
                            .then(|| super::sre_objects::exec_match(args))
                    });
                }
            }
            d.insert(DictKey(Object::from_static(name)), builtin);
        }
        d.insert(
            DictKey(Object::from_static("compile_cached")),
            super::sre_objects::compile_cached_builtin(),
        );
        d.insert(
            DictKey(Object::from_static("ascii_tolower")),
            b("ascii_tolower", sre_ascii_tolower),
        );
        d.insert(
            DictKey(Object::from_static("ascii_iscased")),
            b("ascii_iscased", sre_ascii_iscased),
        );
        d.insert(
            DictKey(Object::from_static("unicode_tolower")),
            b("unicode_tolower", sre_unicode_tolower),
        );
        d.insert(
            DictKey(Object::from_static("unicode_iscased")),
            b("unicode_iscased", sre_unicode_iscased),
        );
        d.insert(
            DictKey(Object::from_static("getcodesize")),
            b("getcodesize", sre_getcodesize),
        );
        d.insert(
            DictKey(Object::from_static("getlower")),
            b("getlower", sre_getlower),
        );
    }
    Rc::new(PyModule {
        name: "_sre".to_owned(),
        filename: None,
        dict,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream of small numbers that is the same in every run.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: u32) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 33) % u64::from(sides)) as u32
        }
    }

    #[test]
    fn a_set_walked_once_gives_the_table_of_256_questions() {
        let sets: [&[u32]; 9] = [
            &[OP_LITERAL, 97, OP_FAILURE],
            &[OP_RANGE, 97, 102, OP_FAILURE],
            &[
                OP_NEGATE,
                OP_CATEGORY,
                CAT_SPACE,
                OP_LITERAL,
                44,
                OP_FAILURE,
            ],
            &[OP_CATEGORY, CAT_UNI_WORD, OP_RANGE, 250, 300, OP_FAILURE],
            &[
                OP_CHARSET,
                1,
                2,
                0x8000_0000,
                4,
                5,
                6,
                7,
                0xffff_0000,
                OP_FAILURE,
            ],
            // A range that holds nothing, and literals past the table.
            &[
                OP_RANGE, 102, 97, OP_LITERAL, 256, OP_LITERAL, 0x1_0000, OP_FAILURE,
            ],
            &[OP_NEGATE, OP_FAILURE],
            &[OP_FAILURE],
            &[
                OP_CATEGORY,
                CAT_NOT_LINEBREAK,
                OP_CATEGORY,
                CAT_UNI_NOT_DIGIT,
                OP_FAILURE,
            ],
        ];
        for set in sets {
            let quick = set_table_quick(set, 0);
            assert!(quick.is_some(), "{set:?}");
            assert_eq!(quick, set_table_slow(set, 0), "{set:?}");
        }
        // Sets it leaves to the walk for each code point: a NEGATE that
        // isn't first, a locale's category, a case-folding range, a set
        // with no end.
        let left: [&[u32]; 4] = [
            &[OP_LITERAL, 97, OP_NEGATE, OP_LITERAL, 98, OP_FAILURE],
            &[OP_CATEGORY, CAT_LOC_WORD, OP_FAILURE],
            &[OP_RANGE_UNI_IGNORE, 97, 102, OP_FAILURE],
            &[OP_LITERAL, 97],
        ];
        for set in left {
            assert_eq!(set_table_quick(set, 0), None, "{set:?}");
        }
        // Made-up sets, well formed or cut short, at an offset.
        let mut dice = Dice(0x5eed);
        for _ in 0..4_000 {
            let mut code = vec![OP_IN, 0];
            if dice.roll(3) == 0 {
                code.push(OP_NEGATE);
            }
            for _ in 0..dice.roll(6) {
                match dice.roll(5) {
                    0 => code.extend([OP_LITERAL, dice.roll(300)]),
                    1 => code.extend([OP_RANGE, dice.roll(300), dice.roll(300)]),
                    2 => code.extend([OP_CATEGORY, dice.roll(20)]),
                    3 => {
                        code.push(OP_CHARSET);
                        for _ in 0..8 {
                            code.push(dice.roll(u32::MAX));
                        }
                    }
                    _ => code.push(dice.roll(44)),
                }
            }
            if dice.roll(8) != 0 {
                code.push(OP_FAILURE);
            }
            if let Some(quick) = set_table_quick(&code, 2) {
                assert_eq!(Some(quick), set_table_slow(&code, 2), "{code:?}");
            }
        }
    }
}
