//! The buffer of an `io.StringIO`: UTF-8 text addressed in code points.

/// Text that knows how many code points start in a run at its front, so that
/// `seek`, `tell`, and `truncate`, whose places are code points, don't count
/// the whole buffer each time (`f.seek(0, 2)` before every write made a log
/// quadratic).
#[derive(Debug, Default)]
pub struct TextBuf {
    text: String,
    /// A place in the text, a byte offset at a code point's start (or the
    /// end), and the code points before it.
    known: (usize, usize),
    /// The last place asked about, in the same form.
    last: (usize, usize),
}

impl std::ops::Deref for TextBuf {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<String> for TextBuf {
    fn from(text: String) -> Self {
        Self {
            text,
            known: (0, 0),
            last: (0, 0),
        }
    }
}

impl TextBuf {
    /// The text's length in code points.
    pub fn count(&mut self) -> usize {
        let (at, chars) = self.known;
        if at < self.text.len() {
            let n = chars + self.text[at..].chars().count();
            self.known = (self.text.len(), n);
        }
        self.known.1
    }

    /// The code points before byte `b`, a place that [`Self::byte_of_char`]
    /// or a read or write left. Past the end, each byte counts as one: the
    /// gap is filled with `'\0'`s by the next write.
    pub fn char_of_byte(&mut self, b: usize) -> usize {
        let (len, count) = (self.text.len(), self.count());
        if b >= len {
            return count + (b - len);
        }
        if count == len {
            return b;
        }
        let (at, chars) = self.last;
        let n = if at <= b {
            chars + self.text[at..b].chars().count()
        } else {
            self.text[..b].chars().count()
        };
        self.last = (b, n);
        n
    }

    /// The byte offset of code point `n`: [`Self::char_of_byte`]'s inverse.
    pub fn byte_of_char(&mut self, n: usize) -> usize {
        let (len, count) = (self.text.len(), self.count());
        if n >= count {
            return len + (n - count);
        }
        if count == len {
            return n;
        }
        // (From the nearest place known: the start, the last asked about, or
        // the end.)
        let near = [(0, 0), self.last, (len, count)]
            .into_iter()
            .min_by_key(|&(_, c)| c.abs_diff(n))
            .unwrap_or((0, 0));
        let b = crate::object::str_walk(self.text.as_bytes(), near.1, near.0, n);
        self.last = (b, n);
        b
    }

    /// Add `s` at the end.
    pub fn push_str(&mut self, s: &str) {
        self.text.push_str(s);
    }

    /// Put `s`, of `n` code points, over the `n` from byte `at` on (or as
    /// many as there are).
    pub fn overwrite(&mut self, at: usize, s: &str, n: usize) {
        let tail = &self.text[at..];
        let end = tail.char_indices().nth(n).map(|(i, _)| i);
        if self.known.0 > at {
            match end {
                // As many go as come: the count stands, its place moves.
                Some(end) if self.known.0 >= at + end => {
                    self.known.0 = self.known.0 + s.len() - end;
                }
                _ => {
                    let before = self.char_of_byte(at);
                    self.known = (at, before);
                }
            }
        }
        if self.last.0 > at {
            self.last = (0, 0);
        }
        let end = end.map_or(self.text.len(), |end| at + end);
        self.text.replace_range(at..end, s);
    }

    /// Drop what is past byte `at`.
    pub fn truncate(&mut self, at: usize) {
        if self.known.0 > at {
            let before = self.char_of_byte(at);
            self.known = (at, before);
        }
        if self.last.0 > at {
            self.last = (0, 0);
        }
        self.text.truncate(at);
    }

    /// Drop it all.
    pub fn clear(&mut self) {
        self.text.clear();
        self.known = (0, 0);
        self.last = (0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::TextBuf;

    /// Against a plain vector of characters, over operations picked by a
    /// small generator.
    #[test]
    fn places_agree_with_a_plain_text() {
        let pieces = [
            "a",
            "\u{e9}",
            "xyz",
            "\u{1f600}q",
            "\u{20ac}\u{20ac}\u{20ac}\u{20ac}\u{20ac}\u{20ac}\u{20ac}\u{20ac}\u{20ac}",
        ];
        let mut seed = 7usize;
        let mut pick = |n: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7fff_ffff;
            (seed >> 8) % n
        };
        for _ in 0..200 {
            let mut buf = TextBuf::default();
            let mut want: Vec<char> = Vec::new();
            for _ in 0..60 {
                let s = pieces[pick(pieces.len())];
                let n = s.chars().count();
                match pick(5) {
                    0 | 1 => {
                        buf.push_str(s);
                        want.extend(s.chars());
                    }
                    2 => {
                        let c = pick(want.len() + 1);
                        let at = buf.byte_of_char(c);
                        buf.overwrite(at, s, n);
                        let end = (c + n).min(want.len());
                        want.splice(c..end, s.chars());
                    }
                    3 => {
                        let c = want.len() - pick(want.len().min(3) + 1);
                        let at = buf.byte_of_char(c);
                        buf.truncate(at);
                        want.truncate(c);
                    }
                    _ => {
                        let c = pick(want.len() + 3);
                        let at = buf.byte_of_char(c);
                        assert_eq!(buf.char_of_byte(at), c);
                    }
                }
                assert_eq!(buf.count(), want.len());
                assert_eq!(buf.chars().collect::<Vec<_>>(), want);
            }
        }
    }
}
