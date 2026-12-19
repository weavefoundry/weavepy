"""Builtin calls in long loops (isinstance, divmod, round, hash), the
results of starmap() over list and tuple rows, and Latin-1 decoding.

The loops are long enough for compiled code, the loop tier included, to
run them.
"""

import itertools
import operator
import unittest

N = 5000


class Meta(type):
    def __instancecheck__(cls, obj):
        return obj == 3


class Hooked(metaclass=Meta):
    pass


class Adds:
    def __init__(self, v):
        self.v = v

    def __add__(self, other):
        return ("added", self.v, other)


class LoopBuiltins(unittest.TestCase):
    def test_isinstance_loop(self):
        xs = list(range(N)) + ["s", 1.5, None]
        r = [isinstance(x, int) for x in xs]
        self.assertEqual(r.count(True), N)
        self.assertEqual(r[-3:], [False, False, False])
        r2 = [isinstance(x, (str, float)) for x in xs]
        self.assertEqual(r2.count(True), 2)

    def test_isinstance_hook_in_loop(self):
        r = [isinstance(x, Hooked) for x in range(N)]
        self.assertEqual(r.count(True), 1)
        self.assertTrue(r[3])

    def test_isinstance_bad_second_argument_raises(self):
        xs = list(range(N))
        with self.assertRaises(TypeError):
            [isinstance(x, 5) for x in xs]

    def test_divmod_loop(self):
        r = [divmod(i, 7) for i in range(N)]
        self.assertEqual(r[100], (14, 2))
        self.assertEqual(r[-1], divmod(N - 1, 7))
        f = [divmod(i * 0.5, 2) for i in range(N)]
        self.assertEqual(f[9], (2.0, 0.5))

    def test_divmod_zero_raises_midway(self):
        ds = [3] * N + [0]
        out = []
        with self.assertRaises(ZeroDivisionError):
            for i, d in enumerate(ds):
                out.append(divmod(i, d))
        self.assertEqual(len(out), N)

    def test_round_loop(self):
        fl = [i * 0.25 for i in range(N)]
        r = [round(f, 1) for f in fl]
        self.assertEqual(r[1], 0.2)
        self.assertEqual(r[3], 0.8)
        self.assertEqual([round(i) for i in range(N)][-1], N - 1)
        with self.assertRaises(TypeError):
            [round(f, "x") for f in fl]

    def test_hash_loop(self):
        ts = [(i, str(i)) for i in range(N)]
        hs = [hash(t) for t in ts]
        self.assertEqual(hs, [hash((i, str(i))) for i in range(N)])


class RoundDigits(unittest.TestCase):
    """round(x, n) against the decimal rounding of x's exact value."""

    def reference(self, x, n):
        from decimal import Decimal, ROUND_HALF_EVEN, localcontext
        with localcontext(prec=800):
            q = Decimal(x).quantize(Decimal(1).scaleb(-n), rounding=ROUND_HALF_EVEN)
        r = float(q)
        return r if r != 0 else (-0.0 if str(q).startswith("-") else 0.0)

    def test_against_decimal(self):
        values = [0.5, 1.5, 2.5, 0.125, 0.375, 2.675, 1.005, 0.285, -0.04, 0.04,
                  -0.0, 0.0, 123456.789, -98765.4321, 1e15 / 3, 5e-324, 1e-20]
        seed = 12345
        for i in range(3000):
            seed = (seed * 1103515245 + 12345) % (1 << 31)
            num = seed % 2000001 - 1000000
            den = (2, 4, 8, 10, 20, 100, 1000, 3, 7, 1024)[seed % 10]
            values.append(num / den)
        for x in values:
            for n in (1, 2, 3, 5, 8, 12, 15, 17, 22):
                r = round(x, n)
                ref = self.reference(x, n)
                self.assertEqual(r, ref, (x, n))
                self.assertEqual(str(r), str(ref), (x, n))

    def test_signed_zero(self):
        self.assertEqual(str(round(-0.04, 1)), "-0.0")
        self.assertEqual(str(round(0.04, 1)), "0.0")
        self.assertEqual(str(round(-0.0, 3)), "-0.0")


class StarmapRows(unittest.TestCase):
    def test_list_rows(self):
        rows = [[i, i] for i in range(N)]
        self.assertEqual(list(itertools.starmap(operator.add, rows)), [2 * i for i in range(N)])

    def test_tuple_rows(self):
        rows = [(i, 3) for i in range(N)]
        self.assertEqual(list(itertools.starmap(pow, rows))[:4], [0, 1, 8, 27])

    def test_rows_that_need_python_midway(self):
        rows = [[i, 1] for i in range(10)] + [[Adds(7), 2]] + [[i, 1] for i in range(5)]
        got = list(itertools.starmap(operator.add, rows))
        self.assertEqual(got[:10], list(range(1, 11)))
        self.assertEqual(got[10], ("added", 7, 2))
        self.assertEqual(got[11:], list(range(1, 6)))

    def test_partly_consumed(self):
        rows = [[i, i] for i in range(20)]
        it = itertools.starmap(operator.mul, rows)
        self.assertEqual([next(it), next(it), next(it)], [0, 1, 4])
        self.assertEqual(list(it), [i * i for i in range(3, 20)])
        self.assertEqual(list(it), [])

    def test_error_midway(self):
        rows = [[i, 1] for i in range(5)] + [[1, "x"]] + [[1, 1]]
        it = itertools.starmap(operator.add, rows)
        with self.assertRaises(TypeError):
            list(it)
        self.assertEqual(list(it), [2])

    def test_row_list_mutated_by_callback(self):
        rows = [[1, 2], [3, 4]]
        seen = []

        def f(a, b):
            seen.append((a, b))
            rows[0].append(9)
            return a + b

        self.assertEqual(list(itertools.starmap(f, rows)), [3, 7])
        self.assertEqual(seen, [(1, 2), (3, 4)])
        self.assertEqual(rows[0], [1, 2, 9, 9])


class Latin1(unittest.TestCase):
    def test_all_bytes(self):
        data = bytes(range(256))
        text = data.decode("latin-1")
        self.assertEqual(len(text), 256)
        self.assertEqual([ord(c) for c in text], list(range(256)))
        self.assertEqual(text.encode("latin-1"), data)

    def test_lengths_and_tails(self):
        for n in range(0, 40):
            for fill in (0x41, 0xE9, None):
                data = bytes((fill if fill is not None else (i * 37) % 256) for i in range(n))
                text = data.decode("latin-1")
                self.assertEqual(len(text), n)
                self.assertEqual(text.encode("latin-1"), data)
                self.assertEqual(text, "".join(map(chr, data)))

    def test_mostly_ascii(self):
        data = b"caf\xe9 au lait, " * 50
        text = data.decode("latin-1")
        self.assertEqual(text.count("\xe9"), 50)
        self.assertEqual(len(text), len(data))
        self.assertEqual(text, data.decode("iso-8859-1"))

    def test_codecs_paths(self):
        import codecs
        data = bytes(range(128, 256)) + b"abc"
        self.assertEqual(codecs.latin_1_decode(data)[0], data.decode("latin-1"))
        self.assertEqual(codecs.decode(data, "latin-1"), data.decode("latin-1"))
        self.assertEqual(str(bytearray(data), "latin-1"), data.decode("latin-1"))


if __name__ == "__main__":
    unittest.main()
