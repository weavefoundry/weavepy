"""len(), indexing and slicing of strings as they are first made.

A new string is looked at once or twice by most programs (a formatted
line's first character, a joined key's length), so each check here builds
its strings fresh on every pass, by one producer, and compares what the
first look gives with a model built from code points.
"""

import io
import json
import re
import unittest

N = 60

# Text of each width, with the non-ASCII character at the start, in the
# middle and at the end of the lengths that matter to a word-at-a-time
# scan (1 to 9, around 16, 32 and 64, and around 256).
LENGTHS = list(range(0, 20)) + [31, 32, 33, 63, 64, 65, 66, 127, 128]
LENGTHS += [255, 256, 257, 300]
ODD = ["\xe9", "\u0394", "\u4e2d", "\U0001f600"]


def texts():
    out = []
    for n in LENGTHS:
        base = "".join(chr(97 + k % 26) for k in range(n))
        out.append(base)
        for odd in ODD:
            for at in {0, n // 2, max(n - 1, 0)}:
                if n:
                    out.append(base[:at] + odd + base[at + 1:])
    return out


TEXTS = texts()


def points(s):
    return [c for c in s]


class Checks(unittest.TestCase):
    def look(self, made, model):
        """`made` is fresh; `model` is the list of its characters."""
        n = len(model)
        self.assertEqual(len(made), n)
        if n:
            self.assertEqual(made[0], model[0])
            self.assertEqual(made[-1], model[-1])
            self.assertEqual(made[n // 2], model[n // 2])
        self.assertEqual(made[1:], "".join(model[1:]))
        self.assertEqual(made[:-1], "".join(model[:-1]))
        self.assertEqual(made[::2], "".join(model[::2]))
        self.assertEqual(list(made), model)
        self.assertRaises(IndexError, lambda: made[n])
        self.assertRaises(IndexError, lambda: made[-n - 1])

    def first_look_index(self, make):
        # The index is the first thing asked of each string.
        for t in TEXTS:
            if not t:
                continue
            model = points(t)
            for _ in range(3):
                self.assertEqual(make(t)[0], model[0])
                self.assertEqual(make(t)[-1], model[-1])
                self.assertEqual(len(make(t)), len(model))

    def each(self, make, model_of=None):
        for t in TEXTS:
            model = points(t if model_of is None else model_of(t))
            for _ in range(2):
                self.look(make(t), model)
        self.first_look_index_of(make, model_of)

    def first_look_index_of(self, make, model_of):
        for t in TEXTS:
            want = t if model_of is None else model_of(t)
            if not want:
                continue
            self.assertEqual(make(t)[0], want[0])
            self.assertEqual(make(t)[-1], want[-1])
            self.assertEqual(len(make(t)), len(points(want)))


class ProducerTests(Checks):
    def test_percent_format(self):
        self.each(lambda t: "%s" % (t,))
        self.each(lambda t: "%s,%d" % (t, 7), lambda t: t + ",7")
        self.each(lambda t: "<%s>" % t, lambda t: "<" + t + ">")

    def test_fstring_and_format(self):
        self.each(lambda t: f"{t}")
        self.each(lambda t: f"{t}{7}", lambda t: t + "7")
        self.each(lambda t: "{}|{}".format(t, 1), lambda t: t + "|1")
        self.each(lambda t: format(t, ""), None)

    def test_concat_join_repeat(self):
        self.each(lambda t: t + "", None)
        self.each(lambda t: "x" + t, lambda t: "x" + t)
        self.each(lambda t: t + "\xe9", lambda t: t + "\xe9")
        self.each(lambda t: "".join([t]), None)
        self.each(lambda t: "-".join((t, t)), lambda t: t + "-" + t)
        self.each(lambda t: "".join(list(t)), None)
        self.each(lambda t: t * 2, lambda t: t + t)

    def test_in_place_append(self):
        def grow(t):
            s = ""
            for c in t:
                s += c
            return s

        self.each(grow)

        def grow_pairs(t):
            s = "ab"
            s += t
            s += "cd"
            return s

        self.each(grow_pairs, lambda t: "ab" + t + "cd")

    def test_split_family(self):
        self.each(lambda t: (t + ",z").split(",")[0], None)
        self.each(lambda t: ("z," + t).rsplit(",", 1)[1], None)
        self.each(lambda t: (t + "\nz").splitlines()[0], None)
        self.each(lambda t: (t + "=z").partition("=")[0], None)
        self.each(lambda t: ("z=" + t).rpartition("=")[2], None)
        self.each(lambda t: ("  " + t + "x").split()[0] if t else "x",
                  lambda t: (t + "x") if t else "x")

    def test_case_and_padding(self):
        self.each(lambda t: t.upper().lower(), lambda t: t.upper().lower())
        self.each(lambda t: t.swapcase(), lambda t: t.swapcase())
        self.each(lambda t: t.ljust(len(t) + 2), lambda t: t + "  ")
        self.each(lambda t: t.rjust(len(t) + 2, "*"), lambda t: "**" + t)
        self.each(lambda t: t.center(len(t) + 2, "\u0394"),
                  lambda t: "\u0394" + t + "\u0394")
        self.each(lambda t: t.zfill(len(t) + 1), lambda t: "0" + t)

    def test_replace_strip_translate(self):
        self.each(lambda t: ("\x01" + t).replace("\x01", ""), None)
        self.each(lambda t: t.replace("a", "\xe9"),
                  lambda t: "".join("\xe9" if c == "a" else c for c in t))
        self.each(lambda t: ("  " + t + "x  ").strip(), lambda t: t + "x")
        self.each(lambda t: t.translate({97: 0x394}),
                  lambda t: "".join("\u0394" if c == "a" else c for c in t))
        self.each(lambda t: ("\t" + t).expandtabs(2),
                  lambda t: "  " + t.replace("\t", " "))

    def test_conversions(self):
        for i in list(range(-1100, 1100, 7)) + [10 ** 18, -(10 ** 30)]:
            digits = points(str(i))
            self.look(str(i), digits)
            self.look(repr(i), digits)
            self.look("%d" % i, digits)
            self.look(f"{i}", digits)
            self.assertEqual(str(i)[0], digits[0])
            self.assertEqual(len(hex(i)), len(points(hex(i))))
        for x in (0.5, -1.25, 1e100, float("inf")):
            self.look(str(x), points(repr(x)))
        self.each(lambda t: t.encode("utf-8").decode("utf-8"), None)
        self.each(lambda t: str(t.encode("utf-8"), "utf-8"), None)
        self.each(lambda t: repr(t)[1:-1] if "'" not in t else t,
                  lambda t: repr(t)[1:-1] if "'" not in t else t)
        self.each(lambda t: chr(ord(t[0])) if t else "", lambda t: t[:1])

    def test_library_producers(self):
        self.each(lambda t: json.loads(json.dumps(t)), None)
        self.each(lambda t: json.loads(json.dumps(t, ensure_ascii=False)),
                  None)
        self.each(lambda t: re.sub("\x01", "", "\x01" + t + "\x01"), None)
        self.each(lambda t: re.findall(r"(?s).+", t)[0] if t else "",
                  None)
        self.each(lambda t: io.StringIO(t + "\n").readline()[:-1], None)
        self.each(lambda t: io.StringIO(t).read(), None)


class FirstLookInLoops(unittest.TestCase):
    """The first look made by compiled loops over fresh strings."""

    def test_index_of_formatted_lines(self):
        def run(n):
            t = 0
            for i in range(n):
                line = "%d,%s,%d" % (i, "ab"[i % 2], i % 97)
                if line[0] == str(i)[0] and line[-1] == str(i % 97)[-1]:
                    t += len(line)
            return t

        want = sum(len("%d,%s,%d" % (i, "a", i % 97)) for i in range(3000))
        self.assertEqual(run(3000), want)

    def test_mixed_text_in_one_site(self):
        words = ["abc", "\xe9t\xe9", "", "x" * 70, "\u4e2d" * 5, "z"]

        def run(n):
            out = []
            for i in range(n):
                s = words[i % 6] + words[(i + 1) % 6]
                out.append((len(s), s[0] if s else None, s[-1:], s[1:3]))
            return out

        got = run(1200)
        for i, row in enumerate(got):
            s = words[i % 6] + words[(i + 1) % 6]
            p = points(s)
            self.assertEqual(row, (len(p), p[0] if p else None,
                                   "".join(p[-1:]), "".join(p[1:3])))

    def test_append_keeps_the_count_right(self):
        def run(n):
            s = ""
            sizes = []
            for i in range(n):
                s += "\xe9" if i % 50 == 49 else chr(97 + i % 26)
                sizes.append(len(s))
                if s[-1] not in ("\xe9", chr(97 + i % 26)):
                    return None
            return sizes, s

        sizes, s = run(700)
        self.assertEqual(sizes, list(range(1, 701)))
        self.assertEqual(len(s.encode("utf-8")), 700 + 14)

    def test_lengths_in_generator_stage(self):
        def stage(lines):
            for line in lines:
                yield len(line), line[0]

        def run(n):
            lines = ["%s%d" % ("\xe9" if i % 7 == 0 else "k", i)
                     for i in range(n)]
            return list(stage(lines))

        got = run(900)
        for i, (n, c) in enumerate(got):
            self.assertEqual(n, 1 + len(str(i)))
            self.assertEqual(c, "\xe9" if i % 7 == 0 else "k")


if __name__ == "__main__":
    unittest.main()
