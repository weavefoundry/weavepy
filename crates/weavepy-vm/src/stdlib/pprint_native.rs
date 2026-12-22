//! `pprint.pformat` for a tree of plain values (exact lists, tuples,
//! dicts, sets, strings, bytes, numbers, `None`), in two native passes: the
//! one-line text of the whole tree with each node's extent in it, then the
//! layout `PrettyPrinter._format` gives it, whose every width question asks
//! for the length of one of those extents. (The Python code formats a node
//! again at every level above it.) Anything else, a cycle, a key order that
//! isn't plain text's or integers', is `None`, and Python's to print.

use crate::error::RuntimeError;
use crate::object::Object;

/// How deep the tree goes before Python takes over.
const DEPTH: usize = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    List,
    Tuple,
    Dict,
    Set,
    Frozenset,
    Str,
    Bytes,
    Other,
}

struct Node {
    kind: Kind,
    /// Its text's place, in [`Tree::text`].
    from: usize,
    to: usize,
    /// The text's length in characters.
    chars: i64,
    /// Its items (a dict's keys and values in turn), in [`Tree::kids`].
    kids: (usize, usize),
    obj: Object,
}

struct Tree {
    sort_dicts: bool,
    text: String,
    nodes: Vec<Node>,
    kids: Vec<usize>,
    /// The containers being entered, by address.
    open: Vec<usize>,
}

/// Put `items` in the order `sorted(items, key=_safe_key)` gives them:
/// `None` unless they are all strings, or all integers.
fn sort_plain<T>(items: &mut [T], key: impl Fn(&T) -> &Object) -> Option<()> {
    if items.len() < 2 {
        return Some(());
    }
    if items.iter().all(|i| matches!(key(i), Object::Str(_))) {
        items.sort_by(|a, b| match (key(a), key(b)) {
            // (UTF-8 orders as the code points do.)
            (Object::Str(a), Object::Str(b)) => a.as_bytes().cmp(b.as_bytes()),
            _ => std::cmp::Ordering::Equal,
        });
        return Some(());
    }
    if items.iter().all(|i| matches!(key(i), Object::Int(_))) {
        items.sort_by_key(|i| match key(i) {
            Object::Int(n) => *n,
            _ => 0,
        });
        return Some(());
    }
    None
}

impl Tree {
    /// Append `x`'s one-line text, and its nodes: its own index.
    fn add(&mut self, x: &Object) -> Option<usize> {
        let from = self.text.len();
        let mut kids: Vec<usize> = Vec::new();
        let kind = match x {
            Object::None | Object::Bool(_) | Object::Float(_) | Object::Complex(_) => {
                self.text.push_str(&x.repr());
                Kind::Other
            }
            Object::Int(n) => {
                self.text.push_str(itoa::Buffer::new().format(*n));
                Kind::Other
            }
            Object::Str(_) => {
                self.text.push_str(&x.repr());
                Kind::Str
            }
            Object::Bytes(_) => {
                self.text.push_str(&x.repr());
                Kind::Bytes
            }
            Object::List(_) | Object::Tuple(_) => {
                let items: Vec<Object> = match x {
                    Object::List(l) => l.try_borrow().ok()?.clone(),
                    Object::Tuple(t) => t.to_vec(),
                    _ => return None,
                };
                let (open, close) = match x {
                    Object::List(_) => ('[', "]"),
                    _ if items.len() == 1 => ('(', ",)"),
                    _ => ('(', ")"),
                };
                self.enter(x)?;
                self.text.push(open);
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        self.text.push_str(", ");
                    }
                    kids.push(self.add(item)?);
                }
                self.text.push_str(close);
                self.open.pop();
                match x {
                    Object::List(_) => Kind::List,
                    _ => Kind::Tuple,
                }
            }
            Object::Dict(d) => {
                let mut items: Vec<(Object, Object)> = d
                    .try_borrow()
                    .ok()?
                    .iter()
                    .map(|(k, v)| (k.0.clone(), v.clone()))
                    .collect();
                if self.sort_dicts {
                    sort_plain(&mut items, |(k, _)| k)?;
                }
                self.enter(x)?;
                self.text.push('{');
                for (i, (k, v)) in items.iter().enumerate() {
                    if i > 0 {
                        self.text.push_str(", ");
                    }
                    kids.push(self.add(k)?);
                    self.text.push_str(": ");
                    kids.push(self.add(v)?);
                }
                self.text.push('}');
                self.open.pop();
                Kind::Dict
            }
            Object::Set(s) => {
                let items: Vec<Object> = s.try_borrow().ok()?.iter().map(|k| k.0.clone()).collect();
                kids = self.add_set(items)?;
                return self.close_set(x, Kind::Set, kids);
            }
            Object::FrozenSet(s) => {
                let items: Vec<Object> = s.iter().map(|k| k.0.clone()).collect();
                kids = self.add_set(items)?;
                return self.close_set(x, Kind::Frozenset, kids);
            }
            _ => return None,
        };
        Some(self.push(x, kind, from, &kids))
    }

    /// A set's items, sorted, each with a text of its own before the set's
    /// (whose one-line text keeps the set's order).
    fn add_set(&mut self, mut items: Vec<Object>) -> Option<Vec<usize>> {
        // (Their texts would land inside an enclosing node's.)
        if !self.open.is_empty() {
            return None;
        }
        sort_plain(&mut items, |i| i)?;
        if !matches!(
            items.first(),
            None | Some(Object::Str(_) | Object::Int(_) | Object::Float(_))
        ) {
            return None;
        }
        items.iter().map(|i| self.add(i)).collect()
    }

    fn close_set(&mut self, x: &Object, kind: Kind, kids: Vec<usize>) -> Option<usize> {
        let from = self.text.len();
        self.text.push_str(&x.repr());
        Some(self.push(x, kind, from, &kids))
    }

    fn enter(&mut self, x: &Object) -> Option<()> {
        let at = x.strong_word()? as usize;
        if self.open.len() >= DEPTH || self.open.contains(&at) {
            return None;
        }
        self.open.push(at);
        Some(())
    }

    fn push(&mut self, x: &Object, kind: Kind, from: usize, kids: &[usize]) -> usize {
        let to = self.text.len();
        let at = self.kids.len();
        self.kids.extend_from_slice(kids);
        self.nodes.push(Node {
            kind,
            from,
            to,
            chars: chars(&self.text[from..to]),
            kids: (at, self.kids.len()),
            obj: x.clone(),
        });
        self.nodes.len() - 1
    }
}

fn chars(text: &str) -> i64 {
    if text.is_ascii() {
        text.len() as i64
    } else {
        text.chars().count() as i64
    }
}

struct Layout<'a> {
    tree: &'a Tree,
    out: String,
    per_level: i64,
    width: i64,
    compact: bool,
}

impl Layout<'_> {
    fn spaces(&mut self, n: i64) {
        for _ in 0..n.max(0) {
            self.out.push(' ');
        }
    }

    fn line(&mut self, indent: i64) {
        self.out.push_str(",\n");
        self.spaces(indent);
    }

    fn rep(&mut self, n: usize) {
        let n = &self.tree.nodes[n];
        self.out.push_str(&self.tree.text[n.from..n.to]);
    }

    /// `PrettyPrinter._format`.
    fn format(&mut self, n: usize, mut indent: i64, mut allowance: i64, level: u32) -> Option<()> {
        let tree = self.tree;
        let node = &tree.nodes[n];
        if node.chars <= self.width - indent - allowance || node.kind == Kind::Other {
            self.rep(n);
            return Some(());
        }
        let level = level + 1;
        let kids = &tree.kids[node.kids.0..node.kids.1];
        match node.kind {
            Kind::Dict => {
                self.out.push('{');
                self.spaces(self.per_level - 1);
                indent += self.per_level;
                allowance += 1;
                let last = kids.len() / 2;
                for (i, kv) in kids.as_chunks::<2>().0.iter().enumerate() {
                    self.rep(kv[0]);
                    self.out.push_str(": ");
                    let last = i + 1 == last;
                    self.format(
                        kv[1],
                        indent + tree.nodes[kv[0]].chars + 2,
                        if last { allowance } else { 1 },
                        level,
                    )?;
                    if !last {
                        self.line(indent);
                    }
                }
                self.out.push('}');
            }
            Kind::List => {
                self.out.push('[');
                self.items(kids, indent, allowance + 1, level)?;
                self.out.push(']');
            }
            Kind::Tuple => {
                self.out.push('(');
                let end = if kids.len() == 1 { ",)" } else { ")" };
                self.items(kids, indent, allowance + end.len() as i64, level)?;
                self.out.push_str(end);
            }
            Kind::Set | Kind::Frozenset => {
                if kids.is_empty() {
                    self.rep(n);
                    return Some(());
                }
                let end = if node.kind == Kind::Set {
                    self.out.push('{');
                    "}"
                } else {
                    self.out.push_str("frozenset({");
                    indent += "frozenset".len() as i64 + 1;
                    "})"
                };
                self.items(kids, indent, allowance + end.len() as i64, level)?;
                self.out.push_str(end);
            }
            Kind::Str => self.text(&node.obj, indent, allowance, level)?,
            Kind::Bytes => self.bytes(&node.obj, indent, allowance, level)?,
            Kind::Other => {}
        }
        Some(())
    }

    /// `PrettyPrinter._format_items`.
    fn items(&mut self, kids: &[usize], indent: i64, allowance: i64, level: u32) -> Option<()> {
        let indent = indent + self.per_level;
        self.spaces(self.per_level - 1);
        // (What to write before the next item: nothing, a comma and a
        // space, or a new line.)
        #[derive(PartialEq)]
        enum Delim {
            None,
            Comma,
            Line,
        }
        let mut delim = Delim::None;
        let mut max_width = self.width - indent + 1;
        let mut width = max_width;
        for (i, &kid) in kids.iter().enumerate() {
            let last = i + 1 == kids.len();
            if last {
                max_width -= allowance;
                width -= allowance;
            }
            let mut fits = false;
            if self.compact {
                let w = self.tree.nodes[kid].chars + 2;
                if width < w {
                    width = max_width;
                    if delim != Delim::None {
                        delim = Delim::Line;
                    }
                }
                if width >= w {
                    width -= w;
                    fits = true;
                }
            }
            match delim {
                Delim::None => {}
                Delim::Comma => self.out.push_str(", "),
                Delim::Line => self.line(indent),
            }
            if fits {
                delim = Delim::Comma;
                self.rep(kid);
            } else {
                delim = Delim::Line;
                self.format(kid, indent, if last { allowance } else { 1 }, level)?;
            }
        }
        Some(())
    }

    /// `PrettyPrinter._pprint_str`, of ASCII text.
    fn text(
        &mut self,
        obj: &Object,
        mut indent: i64,
        mut allowance: i64,
        level: u32,
    ) -> Option<()> {
        let Object::Str(s) = obj else {
            return None;
        };
        if !s.is_ascii() {
            return None;
        }
        if s.is_empty() {
            self.out.push_str("''");
            return Some(());
        }
        if level == 1 {
            indent += 1;
            allowance += 1;
        }
        let quoted = |t: &str| Object::from_str(t).repr();
        let mut max_width1 = self.width - indent;
        let max_width = max_width1;
        let lines = lines(s);
        let mut chunks: Vec<String> = Vec::new();
        let mut rep = String::new();
        for (i, line) in lines.iter().enumerate() {
            let last_line = i + 1 == lines.len();
            rep = quoted(line);
            if last_line {
                max_width1 -= allowance;
            }
            if rep.len() as i64 <= max_width1 {
                chunks.push(rep.clone());
                continue;
            }
            let mut max_width2 = max_width;
            let mut from = 0;
            let mut to = 0;
            while to < line.len() {
                let end = word_end(line, to);
                if end == line.len() && last_line {
                    max_width2 -= allowance;
                }
                if to > from && quoted(&line[from..end]).len() as i64 > max_width2 {
                    chunks.push(quoted(&line[from..to]));
                    from = to;
                }
                to = end;
            }
            if to > from {
                chunks.push(quoted(&line[from..to]));
            }
        }
        if chunks.len() == 1 {
            self.out.push_str(&rep);
            return Some(());
        }
        self.chunks(&chunks, indent, level == 1);
        Some(())
    }

    /// `PrettyPrinter._pprint_bytes`.
    fn bytes(
        &mut self,
        obj: &Object,
        mut indent: i64,
        mut allowance: i64,
        level: u32,
    ) -> Option<()> {
        let Object::Bytes(b) = obj else {
            return None;
        };
        if b.len() <= 4 {
            self.out.push_str(&obj.repr());
            return Some(());
        }
        if level == 1 {
            indent += 1;
            allowance += 1;
        }
        let quoted = |t: &[u8]| Object::new_bytes(t).repr();
        let mut width = self.width - indent;
        let last = b.len() / 4 * 4;
        let mut chunks = Vec::new();
        let mut from = 0;
        for i in (0..b.len()).step_by(4) {
            if i == last {
                width -= allowance;
            }
            let end = (i + 4).min(b.len());
            if i > from && quoted(&b[from..end]).len() as i64 > width {
                chunks.push(quoted(&b[from..i]));
                from = i;
            }
        }
        chunks.push(quoted(&b[from..]));
        self.chunks(&chunks, indent, level == 1);
        Some(())
    }

    fn chunks(&mut self, chunks: &[String], indent: i64, parens: bool) {
        if parens {
            self.out.push('(');
        }
        for (i, rep) in chunks.iter().enumerate() {
            if i > 0 {
                self.out.push('\n');
                self.spaces(indent);
            }
            self.out.push_str(rep);
        }
        if parens {
            self.out.push(')');
        }
    }
}

/// `s.splitlines(True)` of ASCII text.
fn lines(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut out, mut from, mut i) = (Vec::new(), 0, 0);
    while i < b.len() {
        let end = matches!(b[i], b'\n' | b'\r' | 0x0b | 0x0c | 0x1c..=0x1e);
        i += 1 + usize::from(b[i] == b'\r' && b.get(i + 1) == Some(&b'\n'));
        if end {
            out.push(&s[from..i]);
            from = i;
        }
    }
    if from < b.len() {
        out.push(&s[from..]);
    }
    out
}

/// The end of the `\S*\s*` match at `at` in ASCII text.
fn word_end(line: &str, at: usize) -> usize {
    let space = |c: u8| matches!(c, b'\t'..=b'\r' | 0x1c..=0x1f | b' ');
    let b = line.as_bytes();
    let mut i = at;
    while b.get(i).is_some_and(|&c| !space(c)) {
        i += 1;
    }
    while b.get(i).is_some_and(|&c| space(c)) {
        i += 1;
    }
    i
}

/// `_pformat_plain(object, indent_per_level, width, compact, sort_dicts,
/// dispatch, plain_dispatch)`: the text, or `None`. `dispatch` is
/// `PrettyPrinter._dispatch`, which must still answer as `plain_dispatch`
/// (its copy made when the module was imported) does.
pub(crate) fn pformat_plain(args: &[Object]) -> Result<Object, RuntimeError> {
    Ok(pformat(args).map_or(Object::None, Object::from_str))
}

fn pformat(args: &[Object]) -> Option<String> {
    let [obj, Object::Int(per_level), Object::Int(width), Object::Bool(compact), sort, Object::Dict(now), Object::Dict(then)] =
        args
    else {
        return None;
    };
    let sort_dicts = match sort {
        Object::Bool(b) => *b,
        _ => return None,
    };
    if crate::trace::any_observers_active()
        || !(0..=1000).contains(per_level)
        || !(-100_000..=1_000_000_000).contains(width)
    {
        return None;
    }
    {
        let (now, then) = (now.try_borrow().ok()?, then.try_borrow().ok()?);
        let same = now.len() >= then.len()
            && now
                .iter()
                .zip(then.iter())
                .all(|((k, v), (k2, v2))| k.0.is_same(&k2.0) && v.is_same(v2));
        if !same {
            return None;
        }
    }
    let mut tree = Tree {
        sort_dicts,
        text: String::new(),
        nodes: Vec::new(),
        kids: Vec::new(),
        open: Vec::new(),
    };
    let root = tree.add(obj)?;
    let mut layout = Layout {
        out: String::with_capacity(tree.text.len() + tree.text.len() / 4),
        tree: &tree,
        per_level: *per_level,
        width: *width,
        compact: *compact,
    };
    layout.format(root, 0, 0, 0)?;
    Some(layout.out)
}
