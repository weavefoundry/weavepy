"""A match that can't begin where it's asked for.

Most calls of a pattern's match() in a lexer fail at the first character, so
they're answered from the characters at the position alone. The answers must
be those of the matcher, whatever the pattern starts with, and wherever the
position is. The digests are CPython 3.14's.
"""

import hashlib
import re
import unittest

STARTS = [
    r"a", r"[ab]", r"[^ab]", r"\d+", r"\D", r"\w", r"\W", r"\s", r"\S", r".",
    r"", r"a?", r"a*", r"a+", r"a??", r"a*?b", r"(a)", r"(a)?", r"(a|b)c?",
    r"(?:ab|ba)", r"(?:|a)b", r"(?:a|)", r"(?>a|ab)", r"(?=a)", r"(?=a)\w",
    r"(?!a)", r"(?!a)\w", r"(?<=a)", r"(?<=a)b", r"(?<!a)b", r"(?<!a)",
    r"(?<=ab).", r"(?<!\w)a", r"(?<=\s)\w", r"(?<=\n)a", r"(?<=[^a])b",
    r"(?<=^)a", r"(?<!^)a", r"(?<=\b)a", r"^", r"^a", r"\A", r"\Aa", r"\Z",
    r"a\Z", r"$", r"$\n", r"\b", r"\ba", r"\B", r"\Bb", r"^\s*\w", r"(^)a",
    r"(^a|b)", r"^(?<!a)b", r"(?:^|a)b", r"(?i:a)", r"(?i:k)", r"(?i:s)b",
    r"(?s:.)", r"\n", r"\n^a", r"(\w)\1", r"(?:a{0})b", r"a{2}", r"a{0,1}b",
    r"[\w-]+", r"(?=\w)(?!b)", r"(?:(?:a|b)*b)?a", r"\xe9", r"[\xe0-\xff]",
    r"\u4e2d", r"[^\x00-\x7f]", r"(a)?(?(1)b|a)",
]
FLAGS = [0, re.M, re.I, re.S, re.A, re.I | re.A, re.M | re.I]
SUBJECTS = [
    "", "a", "b", "ab", "ba", "aab", "\n", "a\nb", "\na", "a\n", " a1", "1a",
    "K\u212a", "s\u017fb", "\xe9a", "\xc9", "\u4e2da", "a\u4e2d", "-a_",
]


def places(text):
    n = len(text)
    for pos in (-1, *range(n + 2)):
        yield (text, pos)
        for end in range(max(pos, 0), n + 2):
            yield (text, pos, end)
    yield (text,)


def answers(pattern, texts):
    # (Held methods, methods called at once, and results only tested.)
    match, fullmatch = pattern.match, pattern.fullmatch
    for text in texts:
        for args in places(text):
            m, f = match(*args), fullmatch(*args)
            yield m and (m.span(), m.groups())
            yield f and (f.span(), f.groups())
        for pos in range(len(text) + 1):
            m = pattern.match(text, pos)
            f = pattern.fullmatch(text, pos)
            yield m is None, f is None
            if match(text, pos):
                yield "match"
            if not fullmatch(text, pos):
                yield "no fullmatch"
        m = match(text)
        yield m and m.span()


def digest(patterns):
    h = hashlib.sha256()
    for pattern, texts in patterns:
        h.update(repr(list(answers(pattern, texts))).encode())
    return h.hexdigest()[:16]


class StartGate(unittest.TestCase):
    def test_str(self):
        got = digest(
            (re.compile(p, f), SUBJECTS) for p in STARTS for f in FLAGS)
        self.assertEqual(got, "d9b34bbe8cdd8774")

    def test_bytes(self):
        texts = [s.encode("latin-1") for s in SUBJECTS
                 if all(c < "\u0100" for c in s)]
        got = digest(
            (re.compile(p.encode("latin-1"), f), texts)
            for p in STARTS if "u4e2d" not in p
            for f in FLAGS)
        self.assertEqual(got, "9214de3f75becf5e")

    def test_other_subjects(self):
        class Text(str):
            pass

        digits = re.compile(r"\d")
        raw = re.compile(rb"\d")
        for i in range(400):
            self.assertIsNone(digits.match(Text("a1")))
            self.assertEqual(digits.match(Text("a1"), 1).span(), (1, 2))
            self.assertIsNone(raw.match(bytearray(b"a1"), 0))
            self.assertIsNone(raw.match(memoryview(b"a1"), 0))
            self.assertIsNone(digits.match("a1", False))
            self.assertIsNotNone(digits.match("a1", True))

    def test_errors_still_raised(self):
        digits = re.compile(r"\d")
        raw = re.compile(rb"\d")

        def ask(pattern, *args):
            return pattern.match(*args)

        for i in range(300):
            self.assertIsNone(ask(digits, "abc", 1))
            self.assertIsNone(ask(raw, b"abc", 1))
        for i in range(300):
            with self.assertRaises(TypeError):
                ask(digits, b"abc", 1)
            with self.assertRaises(TypeError):
                ask(raw, "abc", 1)
            with self.assertRaises(TypeError):
                ask(digits, "abc", "1")
            with self.assertRaises(TypeError):
                ask(digits, None)

    def test_a_lexer(self):
        rules = [(re.compile(p, re.M).match, kind) for p, kind in [
            (r"[ \t]+", "space"), (r"^#.*$", "comment"), (r"\n", "line"),
            (r"(?:if|else|while)\b", "word"), (r"[a-z_]\w*", "name"),
            (r"\d+\.\d+", "float"), (r"\d+", "int"),
            (r'"(?:[^"\\]|\\.)*"', "text"), (r"[-+*/=<>():]", "sign"),
        ]]
        source = '# note\nif x1 >= 3.5: # no\n  y = "a\\"b" + iffy(12)\n'
        for round in range(60):
            pos, out = 0, []
            while pos < len(source):
                for match, kind in rules:
                    m = match(source, pos)
                    if m:
                        out.append((kind, m.group()))
                        pos = m.end()
                        break
                else:
                    out.append(("other", source[pos]))
                    pos += 1
        kinds = [k for k, _ in out if k != "space"]
        self.assertEqual(kinds, [
            "comment", "line", "word", "name", "sign", "sign", "float",
            "sign", "other", "name", "line", "name", "sign", "text", "sign",
            "name", "sign", "int", "sign", "line"])


class RepeatsInRepeats(unittest.TestCase):
    """The end of a repeat inside another's body goes on with the other's
    own repetitions, not with a repeat of its own."""

    def test_limits_of_the_outer_repeat(self):
        for source in (r"(?:(?:|x)*b)?b", r"(?:(?:|b*x)*b)?b",
                       r"(?:(?:|x){0,2}b)?b", r"(?:(?>|b*x)*b)?b"):
            pattern = re.compile(source)
            spans = [pattern.fullmatch("b" * n) is not None for n in range(6)]
            self.assertEqual(
                spans, [False, True, True, False, False, False], source)
            self.assertEqual(pattern.match("bbbb").span(), (0, 2), source)
        pattern = re.compile(r"(?:(?:|x)*b){0,2}b")
        self.assertEqual(
            [n for n in range(7) if pattern.fullmatch("b" * n)], [1, 2, 3])


if __name__ == "__main__":
    unittest.main()
