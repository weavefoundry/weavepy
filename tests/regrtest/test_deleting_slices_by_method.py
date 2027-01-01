"""`list.__delitem__` with slices, and slices deleted from subclasses of
`list`; csv fields at the size limit."""

import csv
import random
import unittest


class Plain(list):
    pass


class DeletedSlices(unittest.TestCase):
    def test_as_a_rebuilt_list(self):
        r = random.Random(7)
        bounds = [None, *range(-12, 13), 10 ** 20, -10 ** 20]
        steps = [None, 1, 2, 3, 7, -1, -2, -5, 10 ** 20, -10 ** 20]
        for _ in range(1500):
            n = r.randrange(11)
            s = slice(r.choice(bounds), r.choice(bounds), r.choice(steps))
            gone = set(range(n)[s])
            want = [str(i) for i in range(n) if i not in gone]
            for cls in (list, Plain):
                items = cls(map(str, range(n)))
                items.__delitem__(s)
                self.assertEqual(items, want, (cls, n, s))
                items = cls(map(str, range(n)))
                del items[s]
                self.assertEqual(items, want, (cls, n, s))

    def test_many_items(self):
        # (One at a time, this took seconds.)
        items = Plain(range(300000))
        del items[::2]
        self.assertEqual(len(items), 150000)
        items.__delitem__(slice(None, None, 3))
        self.assertEqual(items[:4], [3, 5, 9, 11])
        self.assertEqual(len(items), 100000)

    def test_finalizers_find_the_list_done(self):
        seen = []

        class Item:
            def __init__(self, i):
                self.i = i

            def __del__(self):
                seen.append((self.i, [x.i for x in items]))

        for cls in (list, Plain):
            items = cls(Item(i) for i in range(6))
            items.__delitem__(slice(None, None, 2))
            self.assertEqual(
                sorted(seen), [(i, [1, 3, 5]) for i in (0, 2, 4)])
            seen.clear()
            items.clear()
            seen.clear()

    def test_zero_step(self):
        for cls in (list, Plain):
            items = cls("abc")
            self.assertRaises(
                ValueError, items.__delitem__, slice(None, None, 0))
            self.assertEqual(items, list("abc"))


class Index:
    def __init__(self, n):
        self.n = n

    def __index__(self):
        return self.n


class OddBounds(unittest.TestCase):
    """Bounds that are big, bools, or objects with `__index__`, taken by the
    methods as by the operators."""

    slices = [
        (slice(Index(1), 10 ** 30), slice(1, 6)),
        (slice(-10 ** 30, None, Index(2)), slice(0, 6, 2)),
        (slice(True, Index(4)), slice(1, 4)),
        (slice(None, None, -10 ** 30), slice(5, 6)),
    ]

    def test_reads(self):
        text = "abcdef"
        kinds = [list(text), tuple(text), text, "\xe9bcdef", text.encode(),
                 bytearray(text.encode()), memoryview(text.encode())]
        for base in (list, tuple, str):
            kinds.append(type("Sub", (base,), {})(text))
        kinds.append(type("Sub", (bytearray,), {})(text.encode()))
        for x in kinds:
            for odd, plain in self.slices:
                self.assertEqual(x.__getitem__(odd), x[plain], type(x))
                self.assertEqual(x[odd], x[plain], type(x))

    def test_stores_and_deletes(self):
        for make in (lambda: list("abcdef"), lambda: Plain("abcdef"),
                     lambda: bytearray(b"abcdef")):
            for odd, plain in self.slices:
                x, y = make(), make()
                x.__delitem__(odd)
                del y[plain]
                self.assertEqual(x, y)
                x, y = make(), make()
                new = y[plain][::-1]
                x.__setitem__(odd, new)
                y[plain] = new
                self.assertEqual(x, y)

    def test_out_of_range(self):
        for name in "__delitem__", "__setitem__":
            args = (9,) if name == "__delitem__" else (9, 0)
            with self.assertRaisesRegex(
                    IndexError, "list assignment index out of range"):
                getattr([1, 2], name)(*args)
        with self.assertRaisesRegex(IndexError, "list index out of range"):
            [1, 2].__getitem__(9)

    def test_slices_of_ranges(self):
        # (The stop is the one named, not the first item past the end.)
        self.assertEqual(repr(range(9)[::2]), "range(0, 9, 2)")
        self.assertEqual(repr(range(9)[5:2]), "range(5, 2)")
        self.assertEqual(repr(range(0, 20, 3)[1:-1:2]), "range(3, 18, 6)")
        self.assertEqual(repr(range(9)[::-4]), "range(8, -1, -4)")
        big = 10 ** 30
        self.assertEqual(
            repr(range(9)[::-big]), f"range(8, -1, -{big})")
        self.assertEqual(
            repr(range(big)[big - 5::2]), f"range({big - 5}, {big}, 2)")
        for r in range(9), range(3, 40, 7), range(10, -10, -3):
            for s in (slice(a, b, c) for a in (None, 0, 2, -3, 50)
                      for b in (None, 0, 4, -2, -50) for c in (1, 3, -2)):
                self.assertEqual(list(r[s]), list(r)[s], (r, s))


class FieldLimit(unittest.TestCase):
    def setUp(self):
        self.addCleanup(csv.field_size_limit, csv.field_size_limit())

    def test_at_the_limit_and_past_it(self):
        for limit in (1, 5, 3000):
            csv.field_size_limit(limit)
            for make in ("{}", "a,{}", '"{}"', "{},b", 'a,"{}",b'):
                for char in "x", "\xe9":
                    row = next(csv.reader([make.format(char * limit)]))
                    self.assertIn(char * limit, row)
                    reader = csv.reader(
                        [make.format(char * (limit + 1)), "next"])
                    self.assertRaisesRegex(
                        csv.Error,
                        rf"field larger than field limit \({limit}\)",
                        next, reader)
                    self.assertEqual(reader.line_num, 1)

    def test_a_long_field_past_it(self):
        # (Character by character, this took seconds.)
        csv.field_size_limit(200000)
        for _ in range(3):
            self.assertRaises(
                csv.Error, next, csv.reader(["y" * 200001]))


class Names(unittest.TestCase):
    def test_any_string_names_a_function(self):
        def f():
            pass
        for name in "plain", "caf\xe9", "x\udbff":
            f.__name__ = name
            f.__qualname__ = "q" + name
            self.assertEqual((f.__name__, f.__qualname__), (name, "q" + name))
        for bad in 1, None, b"x":
            with self.assertRaises(TypeError):
                f.__name__ = bad


if __name__ == "__main__":
    unittest.main()
