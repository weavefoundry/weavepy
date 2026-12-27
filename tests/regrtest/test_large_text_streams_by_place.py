"""`StringIO` by place, long texts cut before they're formatted, lines of
compressed files as text, and searches that change what they search.
"""

import bz2
import gzip
import io
import lzma
import random
import unittest

ALPHABET = "ab\n\u00e9\u20ac\U0001f600"


class StringIOPlaces(unittest.TestCase):
    def test_against_a_list(self):
        rng = random.Random(5)
        for size in (0, 10, 5000):
            text = "".join(rng.choices(ALPHABET, k=size))
            f = io.StringIO(text, newline="")
            model, at = list(text), 0
            for _ in range(600):
                what = rng.randrange(7)
                if what == 0:
                    at = rng.randrange(len(model) + 20)
                    self.assertEqual(f.seek(at), at)
                elif what == 1:
                    at = len(model)
                    self.assertEqual(f.seek(0, 2), at)
                elif what in (2, 3):
                    new = "".join(rng.choices(ALPHABET, k=rng.randrange(6)))
                    self.assertEqual(f.write(new), len(new))
                    if new:
                        if at > len(model):
                            model += "\0" * (at - len(model))
                        model[at:at + len(new)] = new
                        at += len(new)
                elif what == 4:
                    n = rng.randrange(9)
                    self.assertEqual(f.read(n), "".join(model[at:at + n]))
                    at += len(model[at:at + n])
                elif what == 5:
                    rest = "".join(model[at:])
                    end = rest.find("\n") + 1 or len(rest)
                    self.assertEqual(f.readline(), rest[:end])
                    at += end
                elif rng.random() < 0.2:
                    size = rng.randrange(len(model) + 5)
                    self.assertEqual(f.truncate(size), size)
                    del model[size:]
                self.assertEqual(f.tell(), at)
            self.assertEqual(f.getvalue(), "".join(model))

    def test_append_at_the_end(self):
        f = io.StringIO()
        for i in range(3000):
            self.assertEqual(f.seek(0, io.SEEK_END), 3 * i)
            f.write("\u00e9%02d" % (i % 100))
        self.assertEqual(len(f.getvalue()), 9000)


class LongTexts(unittest.TestCase):
    def test_cut_by_precision(self):
        for text in ("x" * 50000, "\u00e9" * 50000, "a\U0001f600" * 20000):
            for n in (0, 1, 3, 40):
                self.assertEqual("%.*s" % (n, text), text[:n])
                self.assertEqual("%-9.*s|" % (n, text), text[:n].ljust(9) + "|")
                self.assertEqual(format(text, ".%d" % n), text[:n])
                self.assertEqual("{:>9.{}}".format(text, n), text[:n].rjust(9))

    def test_tests_at_a_place(self):
        text = "\u00e9ab" * 9000
        for i in (0, 1, 2, 13500, 26997, 26999, 27000, 27005):
            for s in ("\u00e9a", "ab", ""):
                self.assertIs(text.startswith(s, i), text[i:].startswith(s) and i <= 27000)
                self.assertIs(text.endswith(s, 0, i), text[:i].endswith(s))

    def test_strip_runs(self):
        for left in ("", " ", " \t\n" * 5000, "\u2003 " * 3000):
            for right in ("", "\n", "  " * 7000):
                for mid in ("", "x", "\u00e9 y", "x y\u00e9"):
                    s = left + mid + right
                    self.assertEqual(s.strip(), mid)
                    self.assertEqual(s.lstrip(), mid + right if mid else "")
                    self.assertEqual(s.rstrip(), left + mid if mid else "")
        self.assertEqual(("xy" * 9000 + "z" + "yx" * 9000).strip("xy"), "z")


class CompressedLines(unittest.TestCase):
    def test_lines(self):
        lines = ["line %d \u00e9\u20ac\n" % i for i in range(4000)] + ["\n", "last"]
        raw = "".join(lines).encode()
        for m in (gzip, bz2, lzma):
            data = m.compress(raw)
            with m.open(io.BytesIO(data), "rt", encoding="utf-8") as f:
                self.assertEqual(list(f), lines)
                self.assertEqual(f.readline(), "")
            with m.open(io.BytesIO(data), "rt", encoding="utf-8") as f:
                self.assertEqual(f.readline(), lines[0])
                self.assertEqual(next(f), lines[1])
                self.assertEqual(f.read(4), lines[2][:4])
                self.assertEqual(f.readline(), lines[2][4:])
                self.assertEqual(sum(1 for _ in f), len(lines) - 3)
            with self.assertRaises(ValueError):
                f.readline()
            with self.assertRaises(ValueError):
                next(iter(f))
            with m.open(io.BytesIO(data[:-20]), "rt", encoding="utf-8") as f:
                with self.assertRaises((EOFError, OSError, lzma.LZMAError)):
                    for _ in f:
                        pass


class Searches(unittest.TestCase):
    def test_equality_that_changes_the_list(self):
        class Eats:
            def __init__(self, xs, at):
                self.xs, self.at, self.seen = xs, at, 0

            def __eq__(self, other):
                self.seen += 1
                if self.seen == self.at:
                    self.xs.clear()
                return False

        for find in (list.index, list.remove, list.__contains__, list.count):
            xs = [object() for _ in range(500)]
            e = Eats(xs, 5)
            try:
                self.assertFalse(find(xs, e))
            except ValueError:
                pass
            self.assertEqual(e.seen, 5)
            self.assertEqual(xs, [])
        xs = [object() for _ in range(500)]
        e = Eats(xs, 5)
        self.assertFalse(e in xs)
        self.assertEqual(e.seen, 5)

    def test_equality_that_grows_the_list(self):
        class Grows:
            def __init__(self, xs):
                self.xs = xs

            def __eq__(self, other):
                if len(self.xs) < 50:
                    self.xs.append(self if len(self.xs) == 49 else 0)
                return False

        xs = [1]
        self.assertEqual(xs.index(Grows(xs)), 49)


if __name__ == "__main__":
    unittest.main()
