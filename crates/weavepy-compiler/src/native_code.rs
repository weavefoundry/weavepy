//! A compact, WeavePy-internal serialization of [`CodeObject`]s.
//!
//! The private frozen-stdlib cache stores compiled modules in this form
//! rather than as CPython `marshal` data: reading it back is a straight
//! copy of each field, with no CPython bytecode to parse and transcode.
//! It isn't an interchange format. Its layout is free to change with any
//! release, so a reader must check the version byte and treat any
//! mismatch or malformed input as a cache miss.
//!
//! Filenames aren't stored: every code object in a cached module shares
//! the module's filename, which the reader supplies. Code refers to its
//! identifiers by number, in a section of the module's distinct identifiers.
//!
//! The layout: the version byte, the offsets of the table section and the
//! identifier section as four little-endian bytes each, the module's code
//! object, then those two sections. A code object is its header (what a
//! function made from it needs), its body's length, and its body, which holds
//! its nested code objects; a reader skips a body until something reads it
//! (see `LazyBody`). The identifier section is the identifier count, the end
//! of each identifier's text (all four little-endian bytes), and the text. The
//! table section holds every code object's line, column and wire-mark tables,
//! which a body refers to by offset and length; those decode when something
//! reads them.

use std::sync::Arc;

use crate::bytecode::{CacheTable, Instruction, OpCode};
use crate::{CodeObject, ColSpan, Constant, ExcHandler, Name};

/// The layout revision; bump it whenever the encoding changes.
pub const VERSION: u8 = 8;

/// Encode `code` (and its nested code objects). `None` for a code object
/// the format doesn't carry: one with raw CPython wire overrides, or with
/// a constant that has no fixed value.
pub fn encode(code: &CodeObject) -> Option<Vec<u8>> {
    let mut w = Writer::new(Vec::with_capacity(4096));
    w.byte(VERSION);
    // The sections' offsets, filled in below.
    w.0.extend_from_slice(&[0; 8]);
    w.code(code)?;
    let names_at = u32::try_from(w.0.len()).ok()?;
    w.0[5..9].copy_from_slice(&names_at.to_le_bytes());
    w.name_section()?;
    let tables_at = u32::try_from(w.0.len()).ok()?;
    w.0[1..5].copy_from_slice(&tables_at.to_le_bytes());
    let tables = std::mem::take(&mut w.2);
    w.0.extend_from_slice(&tables);
    Some(w.0)
}

/// The length of what precedes the module's code object.
const PREAMBLE: usize = 9;

/// The most instructions a code object's position tables may describe:
/// a run-length encoded table could otherwise ask for any length.
const MAX_TABLE_LEN: u64 = 1 << 24;

/// Decode a column-span block [`encode`] wrote (see `ColTable`): the
/// span count, then a record per run of equal spans. A record is
/// `run - 1` shifted left past a flag bit; with the flag clear the span
/// is the unknown default, and with it set three numbers follow: the end
/// line's delta from the previous known span's, the column plus one, and
/// the end column's delta from the column.
pub(crate) fn decode_coltable(bytes: &[u8]) -> Option<Vec<ColSpan>> {
    let mut r = Reader { bytes, pos: 0 };
    let n = r.table_len()?;
    let mut spans = Vec::with_capacity(n);
    let mut end_lineno = 0i64;
    while spans.len() < n {
        let tag = r.uint()?;
        let span = if tag & 1 == 0 {
            ColSpan::default()
        } else {
            end_lineno = end_lineno.checked_add(r.int()?)?;
            let col = i64::try_from(r.uint()?).ok()? - 1;
            let end_col = col.checked_add(r.int()?)?;
            ColSpan {
                end_lineno: u32::try_from(end_lineno).ok()?,
                col: i32::try_from(col).ok()?,
                end_col: i32::try_from(end_col).ok()?,
            }
        };
        let run = usize::try_from(tag >> 1).ok()?.checked_add(1)?;
        if run > n - spans.len() {
            return None;
        }
        spans.extend(std::iter::repeat_n(span, run));
    }
    (r.pos == bytes.len()).then_some(spans)
}

/// Decode a line-number block [`encode`] wrote (see `LineTable`).
pub(crate) fn decode_linetable(bytes: &[u8]) -> Option<Vec<u32>> {
    let mut r = Reader { bytes, pos: 0 };
    let mut lines = Vec::new();
    r.line_runs(|line, run| lines.extend(std::iter::repeat_n(line, run)))?;
    (r.pos == bytes.len()).then_some(lines)
}

/// Decode a wire-mark block [`encode`] wrote (see `WireMarks`): the mark
/// count, then the marks two to a byte, the first in the low half.
pub(crate) fn decode_wire_marks(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut r = Reader { bytes, pos: 0 };
    let n = r.table_len()?;
    let packed = r.bytes.get(r.pos..r.pos.checked_add(n.div_ceil(2))?)?;
    let marks: Vec<u8> = packed
        .iter()
        .flat_map(|&b| [b & 0x0f, b >> 4])
        .take(n)
        .collect();
    (r.pos + packed.len() == bytes.len()).then_some(marks)
}

/// Decode what [`encode`] wrote, stamping `filename` on every code
/// object. `None` for input it didn't write (or a different version's).
///
/// This reads every body to check it, keeping none (a body decodes again
/// when read). [`decode_lazily`] takes the input on trust instead.
pub fn decode(bytes: &[u8], filename: &str) -> Option<CodeObject> {
    let decoded = decode_lazily(crate::TableBuffer::new(Box::<[u8]>::from(bytes)), filename)?;
    check_nested(&decoded)?;
    Some(decoded)
}

/// Check every nested body of `code`, whose own body is decoded.
fn check_nested(code: &CodeObject) -> Option<()> {
    fn check_constant(k: &Constant) -> Option<()> {
        match k {
            Constant::Code(c) => {
                c.body.try_decode(&c.filename).then_some(())?;
                check_nested(c)
            }
            Constant::Tuple(items) | Constant::FrozenSet(items) => {
                items.iter().try_for_each(check_constant)
            }
            Constant::Slice(parts) => {
                check_constant(&parts.0)?;
                check_constant(&parts.1)?;
                check_constant(&parts.2)
            }
            _ => Some(()),
        }
    }
    code.constants.iter().try_for_each(check_constant)
}

/// Decode what [`encode`] wrote from `buffer`, which the code objects keep:
/// the module's own body now, as it's about to run, and each nested one when
/// something first reads it. `None` for input it didn't write, as far as this
/// reads it. A later body that doesn't decode is a fatal error (see
/// `CodeObject::decode_body`), so `buffer` must hold a whole artifact of this
/// version, unchanged since it was written.
pub fn decode_lazily(buffer: crate::TableBuffer, filename: &str) -> Option<CodeObject> {
    let buffer = Arc::new(buffer);
    let mut decoded = None;
    buffer.read(&mut |bytes| decoded = decode_root(&buffer, bytes, filename));
    decoded
}

fn decode_root(
    buffer: &Arc<crate::TableBuffer>,
    bytes: &[u8],
    filename: &str,
) -> Option<CodeObject> {
    let module = Module::new(buffer, bytes, Arc::from(filename))?;
    let mut r = Reader {
        bytes,
        pos: PREAMBLE,
    };
    let root = r.code(&module, 0)?;
    if r.pos != module.names_at {
        return None;
    }
    let body = match &root.body.source {
        Some((_, at)) => {
            let mut r = Reader {
                bytes,
                pos: *at as usize,
            };
            r.body(&module)?
        }
        None => return None,
    };
    Some(CodeObject {
        body: body.into(),
        ..root
    })
}

/// Decode the body at `at` of the module `buffer` holds (see `LazyBody`).
pub(crate) fn decode_body(
    buffer: &Arc<crate::TableBuffer>,
    at: u32,
    filename: &Arc<str>,
) -> Option<crate::CodeBody> {
    let mut decoded = None;
    buffer.read(&mut |bytes| {
        decoded = Module::new(buffer, bytes, filename.clone()).and_then(|module| {
            let mut r = Reader {
                bytes,
                pos: at as usize,
            };
            r.body(&module)
        });
    });
    decoded
}

/// What the code objects of one module share.
struct Module<'a> {
    filename: Arc<str>,
    buffer: &'a Arc<crate::TableBuffer>,
    /// The bytes being read (`buffer`'s, perhaps through a view of them).
    bytes: &'a [u8],
    /// Where the sections start, and the input's whole length.
    names_at: usize,
    tables_at: usize,
    len: usize,
    /// The identifiers' text, checked as UTF-8 once per buffer.
    names_text: Option<&'a str>,
}

impl<'a> Module<'a> {
    fn new(
        buffer: &'a Arc<crate::TableBuffer>,
        bytes: &'a [u8],
        filename: Arc<str>,
    ) -> Option<Self> {
        if bytes.first() != Some(&VERSION) {
            return None;
        }
        let tables_at = u32::from_le_bytes(bytes.get(1..5)?.try_into().ok()?) as usize;
        let names_at = u32::from_le_bytes(bytes.get(5..9)?.try_into().ok()?) as usize;
        if !(PREAMBLE <= names_at && names_at <= tables_at && tables_at <= bytes.len()) {
            return None;
        }
        // The identifiers' text: the ends table's length, then the text.
        // (Anything amiss leaves each identifier to its own check.)
        let raw = bytes
            .get(names_at..names_at + 4)
            .and_then(|c| c.try_into().ok())
            .map(|c: [u8; 4]| u32::from_le_bytes(c) as usize)
            .and_then(|count| (names_at + 4).checked_add(count.checked_mul(4)?))
            .and_then(|text| bytes.get(text..tables_at));
        let names_text = raw.and_then(|raw| match buffer.names_utf8() {
            1 => {
                // SAFETY: checked as UTF-8 when the buffer was first read
                // (the same bytes: a view of a buffer shows its contents).
                Some(unsafe { std::str::from_utf8_unchecked(raw) })
            }
            2 => None,
            _ => {
                let s = std::str::from_utf8(raw).ok();
                buffer.set_names_utf8(s.is_some());
                s
            }
        });
        Some(Module {
            filename,
            buffer,
            bytes,
            names_at,
            tables_at,
            len: bytes.len(),
            names_text,
        })
    }

    /// The table of `len` bytes at `start` in the table section.
    fn table(&self, start: usize, len: usize) -> Option<crate::Encoded> {
        let begin = start.checked_add(self.tables_at)?;
        let end = begin.checked_add(len).filter(|&end| end <= self.len)?;
        Some(crate::Encoded::new(
            self.buffer.clone(),
            u32::try_from(begin).ok()?,
            u32::try_from(end).ok()?,
        ))
    }

    /// How many identifiers the module has (see the module docs).
    fn identifier_count(&self) -> Option<usize> {
        let b = self
            .bytes
            .get(self.names_at..self.names_at.checked_add(4)?)?;
        Some(u32::from_le_bytes(b.try_into().ok()?) as usize)
    }

    /// The text of the identifier numbered `i` (see the module docs).
    fn identifier(&self, i: usize) -> Option<&'a str> {
        let bytes = self.bytes;
        let word = |at: usize| -> Option<usize> {
            let b = bytes.get(at..at.checked_add(4)?)?;
            Some(u32::from_le_bytes(b.try_into().ok()?) as usize)
        };
        let count = word(self.names_at)?;
        if i >= count {
            return None;
        }
        let ends = self.names_at + 4;
        let text = ends.checked_add(count.checked_mul(4)?)?;
        let start = if i == 0 { 0 } else { word(ends + (i - 1) * 4)? };
        let end = word(ends + i * 4)?;
        let range = text.checked_add(start)?..text.checked_add(end)?;
        if range.end > self.tables_at {
            return None;
        }
        // (A slice of the checked text at char boundaries is UTF-8.)
        match self.names_text {
            Some(names) => names.get(start..end),
            None => std::str::from_utf8(bytes.get(range)?).ok(),
        }
    }
}

/// The output, the identifiers written so far in order, with the number of
/// each (see [`Writer::names`]), and the table section (see the module docs).
struct Writer(
    Vec<u8>,
    std::collections::HashMap<String, u32>,
    Vec<u8>,
    Vec<String>,
);

impl Writer {
    fn new(out: Vec<u8>) -> Self {
        Writer(
            out,
            std::collections::HashMap::new(),
            Vec::new(),
            Vec::new(),
        )
    }

    /// Move a table into the table section, recording where it went.
    fn table(&mut self, table: Vec<u8>) {
        self.uint(self.2.len() as u64);
        self.uint(table.len() as u64);
        self.2.extend_from_slice(&table);
    }

    /// Write the identifier section (see the module docs).
    fn name_section(&mut self) -> Option<()> {
        let names = std::mem::take(&mut self.3);
        self.0
            .extend_from_slice(&u32::try_from(names.len()).ok()?.to_le_bytes());
        let mut end = 0usize;
        for name in &names {
            end += name.len();
            self.0
                .extend_from_slice(&u32::try_from(end).ok()?.to_le_bytes());
        }
        for name in &names {
            self.0.extend_from_slice(name.as_bytes());
        }
        Some(())
    }

    fn byte(&mut self, b: u8) {
        self.0.push(b);
    }

    fn uint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push((v as u8) | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }

    fn int(&mut self, v: i64) {
        self.uint(((v << 1) ^ (v >> 63)) as u64);
    }

    fn bytes(&mut self, b: &[u8]) {
        self.uint(b.len() as u64);
        self.0.extend_from_slice(b);
    }

    fn strs(&mut self, v: &[String]) {
        self.uint(v.len() as u64);
        for s in v {
            self.bytes(s.as_bytes());
        }
    }

    /// An identifier: its number plus one when the module wrote it
    /// before, else a zero and its text (which gives it the next number).
    fn name(&mut self, s: &Name) {
        let i = match self.1.get(s.as_str()) {
            Some(&i) => i,
            None => {
                let i = self.3.len() as u32;
                self.1.insert(s.as_str().to_owned(), i);
                self.3.push(s.as_str().to_owned());
                i
            }
        };
        self.uint(u64::from(i));
    }

    /// A name table: its length, then its identifiers (see [`Self::name`]).
    fn names(&mut self, v: &[Name]) {
        self.uint(v.len() as u64);
        for s in v {
            self.name(s);
        }
    }

    fn u32s(&mut self, v: &[u32]) {
        self.uint(v.len() as u64);
        for &x in v {
            self.uint(u64::from(x));
        }
    }

    /// Line numbers as runs: the count, then for each run of equal lines
    /// its line's delta from the previous run's line and its length.
    fn line_runs(&mut self, lines: &[u32]) {
        self.uint(lines.len() as u64);
        let mut prev = 0i64;
        for run in lines.chunk_by(|a, b| a == b) {
            self.int(i64::from(run[0]) - prev);
            self.uint(run.len() as u64);
            prev = i64::from(run[0]);
        }
    }

    /// Column spans as runs (see [`decode_coltable`]); `None` for a
    /// column below `-1`, which the format has no room for.
    fn col_runs(&mut self, spans: &[ColSpan]) -> Option<()> {
        self.uint(spans.len() as u64);
        let mut end_lineno = 0i64;
        for run in spans.chunk_by(|a, b| a == b) {
            let repeat = (run.len() as u64 - 1) << 1;
            let s = run[0];
            if s == ColSpan::default() {
                self.uint(repeat);
                continue;
            }
            self.uint(repeat | 1);
            self.int(i64::from(s.end_lineno) - end_lineno);
            end_lineno = i64::from(s.end_lineno);
            self.uint(u64::try_from(i64::from(s.col) + 1).ok()?);
            self.int(i64::from(s.end_col) - i64::from(s.col));
        }
        Some(())
    }

    /// Wire marks two to a byte (see [`decode_wire_marks`]); `None` for a
    /// mark that needs more than four bits.
    fn wire_marks(&mut self, marks: &[u8]) -> Option<()> {
        self.uint(marks.len() as u64);
        for pair in marks.chunks(2) {
            let (lo, hi) = (pair[0], pair.get(1).copied().unwrap_or(0));
            if lo > 0x0f || hi > 0x0f {
                return None;
            }
            self.byte(lo | hi << 4);
        }
        Some(())
    }

    fn code(&mut self, c: &CodeObject) -> Option<()> {
        if c.wire.is_some() {
            return None;
        }
        self.name(&c.name);
        self.name(&c.qualname);
        self.uint(u64::from(c.arg_count));
        self.uint(u64::from(c.posonly_count));
        self.uint(u64::from(c.kwonly_count));
        let flags = [
            c.has_varargs,
            c.has_varkeywords,
            c.is_class_body,
            c.is_generator,
            c.is_coroutine,
            c.is_async_generator,
            c.is_iterable_coroutine,
            c.has_docstring,
            c.is_method,
            c.is_nested,
            c.annotate_scope,
        ];
        let bits = flags
            .iter()
            .enumerate()
            .fold(0u64, |acc, (i, &f)| acc | (u64::from(f) << i));
        self.uint(bits);
        self.uint(u64::from(c.future_flags));
        self.uint(c.stacksize.map_or(0, |s| u64::from(s) + 1));
        // The body, with its length first (the reader's way past it).
        let outer = std::mem::take(&mut self.0);
        let written = self.body(c);
        let body = std::mem::replace(&mut self.0, outer);
        written?;
        self.uint(body.len() as u64);
        self.0.extend_from_slice(&body);
        Some(())
    }

    fn body(&mut self, c: &CodeObject) -> Option<()> {
        self.uint(c.instructions.plain().len() as u64);
        for ins in c.instructions.plain() {
            self.byte(ins.op as u8);
            self.uint(u64::from(ins.arg));
        }
        self.uint(c.constants.len() as u64);
        for k in &c.constants {
            self.constant(k)?;
        }
        self.names(&c.names);
        self.names(&c.varnames);
        self.names(&c.freevars);
        self.names(&c.cellvars);
        self.uint(c.exception_table.len() as u64);
        for h in &c.exception_table {
            self.uint(u64::from(h.start));
            self.uint(u64::from(h.end));
            self.uint(u64::from(h.handler));
            self.uint(u64::from(h.depth));
            self.byte(u8::from(h.push_lasti));
        }
        // Line numbers in runs: a statement's instructions share a line.
        let mut lines = Writer::new(Vec::new());
        lines.line_runs(&c.linetable);
        self.table(lines.0);
        let mut cols = Writer::new(Vec::new());
        cols.col_runs(&c.coltable)?;
        self.table(cols.0);
        self.u32s(c.no_interrupt_jumps());
        // (No table at all for code without marks.)
        let mut marks = Writer::new(Vec::new());
        if !c.wire_marks.is_empty() {
            marks.wire_marks(&c.wire_marks)?;
        }
        self.table(marks.0);
        self.strs(c.hidden_locals());
        self.strs(c.const_identifiers());
        Some(())
    }

    fn constant(&mut self, k: &Constant) -> Option<()> {
        match k {
            Constant::None => self.byte(0),
            Constant::Bool(b) => self.byte(1 + u8::from(*b)),
            Constant::Int(i) => {
                self.byte(3);
                self.int(*i);
            }
            Constant::BigInt(b) => {
                self.byte(4);
                self.bytes(&b.to_signed_bytes_le());
            }
            Constant::Float(x) => {
                self.byte(5);
                self.0.extend_from_slice(&x.to_bits().to_le_bytes());
            }
            Constant::Complex(re, im) => {
                self.byte(6);
                self.0.extend_from_slice(&re.to_bits().to_le_bytes());
                self.0.extend_from_slice(&im.to_bits().to_le_bytes());
            }
            Constant::Str(s) => {
                self.byte(7);
                self.bytes(s.as_bytes());
            }
            Constant::WStr(cps) => {
                self.byte(8);
                self.u32s(cps);
            }
            Constant::Bytes(b) => {
                self.byte(9);
                self.bytes(b);
            }
            Constant::Tuple(items) | Constant::FrozenSet(items) => {
                self.byte(if matches!(k, Constant::Tuple(_)) {
                    10
                } else {
                    11
                });
                self.uint(items.len() as u64);
                for it in items {
                    self.constant(it)?;
                }
            }
            Constant::Code(c) => {
                self.byte(12);
                self.code(c)?;
            }
            Constant::Ellipsis => self.byte(13),
            Constant::Slice(parts) => {
                self.byte(14);
                self.constant(&parts.0)?;
                self.constant(&parts.1)?;
                self.constant(&parts.2)?;
            }
            Constant::Unmarshallable => return None,
        }
        Some(())
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

/// Nested code objects deeper than this are taken as corrupt input.
const MAX_NESTING: u32 = 200;

impl Reader<'_> {
    #[inline(always)]
    fn byte(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    #[inline(always)]
    fn uint(&mut self) -> Option<u64> {
        // Most values (opcodes' arguments, line numbers, lengths) fit
        // in one byte.
        let b = self.byte()?;
        if b < 0x80 {
            return Some(u64::from(b));
        }
        self.uint_long(b)
    }

    #[inline(never)]
    fn uint_long(&mut self, first: u8) -> Option<u64> {
        let mut v = u64::from(first & 0x7f);
        let mut shift = 7;
        loop {
            let b = self.byte()?;
            if shift >= 64 {
                return None;
            }
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(v);
            }
            shift += 7;
        }
    }

    #[inline(always)]
    fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.uint()?).ok()
    }

    #[inline(always)]
    fn int(&mut self) -> Option<i64> {
        let v = self.uint()?;
        Some(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    /// A length prefix, bounded by what's left of the input (every
    /// element takes at least one byte).
    #[inline(always)]
    fn len(&mut self) -> Option<usize> {
        let n = usize::try_from(self.uint()?).ok()?;
        (n <= self.bytes.len() - self.pos).then_some(n)
    }

    #[inline(always)]
    fn raw(&mut self) -> Option<&[u8]> {
        let n = self.len()?;
        let s = &self.bytes[self.pos..self.pos + n];
        self.pos += n;
        Some(s)
    }

    fn string(&mut self) -> Option<String> {
        Some(std::str::from_utf8(self.raw()?).ok()?.to_owned())
    }

    fn strs(&mut self) -> Option<Vec<String>> {
        let n = self.len()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(self.string()?);
        }
        Some(v)
    }

    /// An identifier [`Writer::name`] wrote.
    fn name(&mut self, module: &Module) -> Option<Name> {
        let i = usize::try_from(self.uint()?).ok()?;
        module
            .buffer
            .name(i, module.identifier_count()?, || module.identifier(i))
    }

    /// A name table [`Writer::names`] wrote.
    fn names(&mut self, module: &Module) -> Option<Vec<Name>> {
        let n = self.len()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(self.name(module)?);
        }
        Some(v)
    }

    fn u32s(&mut self) -> Option<Vec<u32>> {
        let n = self.len()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(self.u32()?);
        }
        Some(v)
    }

    /// A position table's length (bounded: see [`MAX_TABLE_LEN`]).
    fn table_len(&mut self) -> Option<usize> {
        let n = self.uint()?;
        (n <= MAX_TABLE_LEN).then(|| n as usize)
    }

    /// Read a line-number block (see [`Writer::line_runs`]), passing each
    /// run's line and length to `run`.
    fn line_runs(&mut self, mut run: impl FnMut(u32, usize)) -> Option<()> {
        let n = self.table_len()?;
        let (mut seen, mut line) = (0usize, 0i64);
        while seen < n {
            line = line.checked_add(self.int()?)?;
            let len = usize::try_from(self.uint()?).ok()?;
            if len == 0 || len > n - seen {
                return None;
            }
            run(u32::try_from(line).ok()?, len);
            seen += len;
        }
        Some(())
    }

    /// A table of the module's table section (see the module docs), left
    /// encoded.
    fn table(&mut self, module: &Module) -> Option<crate::Encoded> {
        let start = usize::try_from(self.uint()?).ok()?;
        let len = usize::try_from(self.uint()?).ok()?;
        module.table(start, len)
    }

    fn f64(&mut self) -> Option<f64> {
        let b = self.bytes.get(self.pos..self.pos + 8)?;
        self.pos += 8;
        Some(f64::from_bits(u64::from_le_bytes(b.try_into().ok()?)))
    }

    /// A code object's header; its body stays encoded.
    fn code(&mut self, module: &Module, depth: u32) -> Option<CodeObject> {
        if depth > MAX_NESTING {
            return None;
        }
        let name_at = usize::try_from(self.uint()?).ok()?;
        let name = Name::new(module.identifier(name_at)?);
        // (A qualified name other than a plain name is seldom shared.)
        let qualname_at = usize::try_from(self.uint()?).ok()?;
        let qualname = if qualname_at == name_at {
            name.clone()
        } else {
            Name::unpooled(module.identifier(qualname_at)?)
        };
        let arg_count = self.u32()?;
        let posonly_count = self.u32()?;
        let kwonly_count = self.u32()?;
        let bits = self.uint()?;
        let flag = |i: u32| bits & (1 << i) != 0;
        let future_flags = self.u32()?;
        let stacksize = self.u32()?.checked_sub(1);
        let body_len = self.len()?;
        let at = u32::try_from(self.pos).ok()?;
        self.pos += body_len;
        Some(CodeObject {
            name,
            qualname,
            filename: module.filename.clone(),
            arg_count,
            posonly_count,
            kwonly_count,
            has_varargs: flag(0),
            has_varkeywords: flag(1),
            is_class_body: flag(2),
            is_generator: flag(3),
            is_coroutine: flag(4),
            is_async_generator: flag(5),
            is_iterable_coroutine: flag(6),
            has_docstring: flag(7),
            is_method: flag(8),
            is_nested: flag(9),
            annotate_scope: flag(10),
            future_flags,
            stacksize,
            body: crate::LazyBody::encoded(module.buffer.clone(), at),
            ..CodeObject::default()
        })
    }

    /// A code object's body.
    fn body(&mut self, module: &Module) -> Option<crate::CodeBody> {
        let n = self.len()?;
        let mut instructions = Vec::with_capacity(n);
        // (Nearly every argument takes one byte: those instructions are read
        // two bytes at a time.)
        while instructions.len() < n {
            let pairs = self.bytes[self.pos..].as_chunks::<2>().0;
            let before = instructions.len();
            instructions.extend(pairs.iter().take(n - before).map_while(|pair| {
                match (OpCode::from_u8(pair[0]), pair[1]) {
                    (Some(op), arg @ 0..0x80) => Some(Instruction::new(op, u32::from(arg))),
                    _ => None,
                }
            }));
            self.pos += 2 * (instructions.len() - before);
            if instructions.len() < n {
                let op = OpCode::from_u8(self.byte()?)?;
                instructions.push(Instruction::new(op, self.u32()?));
            }
        }
        let n = self.len()?;
        let mut constants = Vec::with_capacity(n);
        for _ in 0..n {
            constants.push(self.constant(module, 0)?);
        }
        let names = self.names(module)?;
        let varnames = self.names(module)?;
        let freevars = self.names(module)?;
        let cellvars = self.names(module)?;
        let n = self.len()?;
        let mut exception_table = Vec::with_capacity(n);
        for _ in 0..n {
            exception_table.push(ExcHandler {
                start: self.u32()?,
                end: self.u32()?,
                handler: self.u32()?,
                depth: self.u32()?,
                push_lasti: self.byte()? != 0,
            });
        }
        let linetable = crate::LineTable::encoded(self.table(module)?);
        let coltable = crate::ColTable::encoded(self.table(module)?);
        let no_interrupt_jumps = self.u32s()?;
        let marks = self.table(module)?;
        let wire_marks = if marks.is_empty() {
            crate::WireMarks::default()
        } else {
            crate::WireMarks::encoded(marks)
        };
        let mut rare = crate::CodeRare::default();
        rare.set(crate::RareFields {
            no_interrupt_jumps,
            hidden_locals: self.strs()?,
            const_identifiers: self.strs()?,
        });
        Some(crate::CodeBody {
            caches: CacheTable::with_len(instructions.len()),
            instructions: instructions.into(),
            constants,
            names,
            varnames,
            freevars,
            cellvars,
            exception_table,
            linetable,
            coltable,
            wire_marks,
            rare,
            ..crate::CodeBody::default()
        })
    }

    fn constant(&mut self, module: &Module, depth: u32) -> Option<Constant> {
        Some(match self.byte()? {
            0 => Constant::None,
            1 => Constant::Bool(false),
            2 => Constant::Bool(true),
            3 => Constant::Int(self.int()?),
            4 => Constant::BigInt(num_bigint::BigInt::from_signed_bytes_le(self.raw()?)),
            5 => Constant::Float(self.f64()?),
            6 => Constant::Complex(self.f64()?, self.f64()?),
            7 => Constant::Str(self.string()?),
            8 => Constant::WStr(self.u32s()?),
            9 => Constant::Bytes(self.raw()?.to_vec()),
            tag @ (10 | 11) => {
                let n = self.len()?;
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(self.constant(module, depth)?);
                }
                if tag == 10 {
                    Constant::Tuple(items)
                } else {
                    Constant::FrozenSet(items)
                }
            }
            12 => Constant::Code(Arc::new(self.code(module, depth + 1)?)),
            13 => Constant::Ellipsis,
            14 => Constant::Slice(Box::new((
                self.constant(module, depth)?,
                self.constant(module, depth)?,
                self.constant(module, depth)?,
            ))),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_constants_and_metadata() {
        let inner = CodeObject {
            name: "f".into(),
            qualname: "C.f".into(),
            filename: "m.py".into(),
            arg_count: 1,
            is_generator: true,
            is_nested: true,
            stacksize: Some(3),
            body: crate::CodeBody {
                instructions: vec![
                    Instruction::new(OpCode::Resume, 0),
                    Instruction::new(OpCode::LoadConst, 300),
                    Instruction::new(OpCode::ReturnValue, 0),
                ]
                .into(),
                constants: vec![Constant::Int(-5)],
                varnames: vec!["x".into()],
                linetable: vec![1, 2, 2].into(),
                coltable: vec![ColSpan::default(); 3].into(),
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        let mut code = CodeObject {
            name: "<module>".into(),
            qualname: "<module>".into(),
            filename: "m.py".into(),
            future_flags: 0x100,
            body: crate::CodeBody {
                instructions: vec![Instruction::new(OpCode::Nop, 0)].into(),
                constants: vec![
                    Constant::None,
                    Constant::Bool(true),
                    Constant::Int(i64::MIN),
                    Constant::BigInt(num_bigint::BigInt::from(-1) << 100),
                    Constant::Float(-0.0),
                    Constant::Complex(1.5, f64::INFINITY),
                    Constant::Str("héllo".to_owned()),
                    Constant::WStr(vec![0x61, 0xd800]),
                    Constant::Bytes(vec![0, 255]),
                    Constant::Tuple(vec![Constant::Ellipsis, Constant::Str(String::new())]),
                    Constant::FrozenSet(vec![Constant::Int(1)]),
                    Constant::Slice(Box::new((
                        Constant::Int(1),
                        Constant::None,
                        Constant::Int(-1),
                    ))),
                    Constant::Code(Arc::new(inner)),
                ],
                names: vec!["print".into()],
                exception_table: vec![ExcHandler {
                    start: 0,
                    end: 1,
                    handler: 1,
                    depth: 2,
                    push_lasti: true,
                }],
                wire_marks: vec![0, 3].into(),
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        code.rare.set(crate::RareFields {
            no_interrupt_jumps: vec![7],
            hidden_locals: vec!["h".to_owned()],
            const_identifiers: vec!["k".to_owned()],
        });
        let bytes = encode(&code).expect("encodable");
        let back = decode(&bytes, "m.py").expect("decodable");
        assert_eq!(back, code);
        // Every code object shares the module's filename.
        let Some(Constant::Code(inner)) = back.constants.last() else {
            panic!("nested code object expected");
        };
        assert!(Arc::ptr_eq(&back.filename, &inner.filename));
        assert_eq!(*inner.linetable, [1, 2, 2]);
    }

    #[test]
    fn encoded_tables_clone_and_mutate_independently() {
        let code = CodeObject {
            body: crate::CodeBody {
                instructions: vec![Instruction::new(OpCode::Nop, 0); 3].into(),
                linetable: vec![1, 2, 2].into(),
                coltable: vec![ColSpan::default(); 3].into(),
                wire_marks: vec![0, 3, 0].into(),
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        let back = decode(&encode(&code).expect("encodable"), "m.py").expect("decodable");
        // A clone of a table still encoded shares the encoding.
        let copy = back.clone();
        assert_eq!(*copy.linetable, [1, 2, 2]);
        assert_eq!(*back.linetable, [1, 2, 2]);
        // Mutating a table decodes it first, and leaves the others alone.
        let mut owned = back.clone();
        owned.linetable.push(3);
        owned.coltable.pop();
        assert_eq!(*owned.linetable, [1, 2, 2, 3]);
        assert_eq!(owned.coltable.len(), 2);
        assert_eq!(*back.linetable, [1, 2, 2]);
        assert_eq!(back.coltable.len(), 3);
        assert_eq!(&*copy.wire_marks, &[0, 3, 0]);
        // A clone of a decoded table copies it.
        let again = owned.clone();
        drop(owned);
        assert_eq!(*again.linetable, [1, 2, 2, 3]);
        // A default table reads as empty.
        assert!(CodeObject::default().linetable.is_empty());
    }

    #[test]
    fn round_trips_position_runs() {
        let span = |end_lineno, col, end_col| ColSpan {
            end_lineno,
            col,
            end_col,
        };
        let lines = vec![3, 3, 4, 4, 4, 0, 9, 2, 2];
        let cols = vec![
            span(3, 4, 9),
            span(3, 4, 9),
            ColSpan::default(),
            span(5, 200, 3),
            span(4, 0, 0),
            ColSpan::default(),
            ColSpan::default(),
            span(2, -1, -1),
            span(9, 7, 7),
        ];
        let marks = vec![0, 3, 8, 0, 0, 1, 15, 0, 2];
        let code = CodeObject {
            body: crate::CodeBody {
                instructions: vec![Instruction::new(OpCode::Nop, 0); lines.len()].into(),
                linetable: lines.clone().into(),
                coltable: cols.clone().into(),
                wire_marks: marks.clone().into(),
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        let back = decode(&encode(&code).expect("encodable"), "m.py").expect("decodable");
        assert_eq!(*back.linetable, lines);
        assert_eq!(*back.coltable, cols);
        assert_eq!(*back.wire_marks, marks);
        // A mark wider than four bits has no encoding.
        let wide = CodeObject {
            body: crate::CodeBody {
                wire_marks: vec![16].into(),
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        assert!(encode(&wide).is_none());
    }

    #[test]
    fn nested_bodies_decode_when_first_read() {
        let inner = CodeObject {
            name: "f".into(),
            qualname: "f".into(),
            arg_count: 2,
            body: crate::CodeBody {
                instructions: vec![Instruction::new(OpCode::Nop, 0)].into(),
                varnames: vec!["a".into(), "b".into()],
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        let code = CodeObject {
            name: "<module>".into(),
            body: crate::CodeBody {
                constants: vec![Constant::Code(Arc::new(inner.clone()))],
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        let bytes = encode(&code).expect("encodable");
        let buffer = crate::TableBuffer::new(bytes.into_boxed_slice());
        let root = decode_lazily(buffer, "m.py").expect("decodable");
        assert!(root.body_decoded());
        let Some(Constant::Code(nested)) = root.constants.first() else {
            panic!("nested code object expected");
        };
        // A function needs only the header.
        assert_eq!(nested.name, "f");
        assert!(Arc::ptr_eq(&root.filename, &nested.filename));
        assert_eq!(nested.arg_count, 2);
        assert!(!nested.body_decoded());
        // A clone decodes on its own.
        let clone = (**nested).clone();
        assert!(!clone.body_decoded());
        assert_eq!(clone.varnames.len(), 2);
        assert!(clone.body_decoded() && !nested.body_decoded());
        // The first read of a body field decodes the body.
        assert_eq!(nested.instructions.len(), 1);
        assert!(nested.body_decoded());
        assert_eq!(nested.varnames, inner.varnames);
    }

    #[test]
    fn rejects_truncated_or_foreign_input() {
        let code = CodeObject {
            name: "<module>".into(),
            body: crate::CodeBody {
                instructions: vec![Instruction::new(OpCode::Nop, 0)].into(),
                constants: vec![Constant::Str("x".repeat(40))],
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        };
        let bytes = encode(&code).expect("encodable");
        for cut in 0..bytes.len() {
            assert!(decode(&bytes[..cut], "").is_none());
        }
        let mut other = bytes.clone();
        other[0] = VERSION + 1;
        assert!(decode(&other, "").is_none());
        assert!(encode(&CodeObject {
            body: crate::CodeBody {
                constants: vec![Constant::Unmarshallable],
                ..Default::default()
            }
            .into(),
            ..CodeObject::default()
        })
        .is_none());
    }
}
