"""Built-in calls, `enumerate`/`zip` loops, and list, buffer, complex and
wide-int arithmetic in hot loops: each loop's answers against ones worked
out by code that runs once."""

import array
import math
import unittest

ROUNDS = 400

INTS = [0, 1, -1, 2, 7, -7, 255, 256, 1000, 2**31, -(2**31), 2**53,
        2**53 + 1, 2**62, -(2**62), 2**63 - 1, -(2**63) + 1]
FLOATS = [0.0, -0.0, 0.5, -0.5, 1.5, 2.5, -2.5, 3.5, 0.49999999999999994,
          1e10, -1e10, 4503599627370495.5, 4503599627370496.0,
          -4503599627370497.0, 9007199254740993.0, 9.1e18, -9.1e18, 1e-320]
ODD_FLOATS = [float("inf"), float("-inf"), float("nan"), 9.3e18, 1e300,
              -1e300, 9223372036854775807.0]


def show(value):
    """A value and its type, telling -0.0 from 0.0 and nan from itself."""
    return type(value).__name__ + ":" + repr(value)


def once(expr, **names):
    try:
        return show(eval(expr, {"math": math, **names}))
    except Exception as e:
        return type(e).__name__ + ":" + str(e)


def hot(expr, params, rows, pre=()):
    """`expr` over `rows`, in a loop compiled for `pre`'s kind of values
    first."""
    names = ", ".join(params)
    comma = "," if len(params) == 1 else ""
    src = (
        "def f(rows, out):\n"
        "    k = 0\n"
        "    n = len(rows)\n"
        "    while k < n:\n"
        f"        {names}{comma} = rows[k]\n"
        "        k += 1\n"
        f"        r = {expr}\n"
        "        out.append(r)\n"
    )
    space = {"math": math}
    exec(src, space)
    f = space["f"]
    for _ in range(3):
        f(list(pre) * ROUNDS, [])
    got = []
    for row in rows:
        out = []
        try:
            f([row], out)
            got.append(show(out[0]))
        except Exception as e:
            got.append(type(e).__name__ + ":" + str(e))
    return got


class PureBuiltins(unittest.TestCase):
    def check(self, expr, params, rows, pre):
        want = [once(expr, **dict(zip(params, row))) for row in rows]
        self.assertEqual(hot(expr, params, rows, pre), want, expr)

    def test_one_int(self):
        rows = [(v,) for v in INTS + [2**63, -(2**63), 2**64, True, False]]
        pre = [(v,) for v in INTS[:9]]
        for expr in ("abs(x)", "int(x)", "float(x)", "round(x)",
                     "math.floor(x)", "math.ceil(x)", "abs(x) + int(x)",
                     "math.fabs(x)", "min(x, 5)", "max(x, 5)",
                     "max(0, min(x, 255))", "min(x, 3, 9)", "max(x, 3, 9, 1)"):
            with self.subTest(expr):
                self.check(expr, ["x"], rows, pre)

    def test_one_float(self):
        rows = [(v,) for v in FLOATS + ODD_FLOATS + [3, 2**70, True]]
        pre = [(v,) for v in FLOATS[2:9]]
        for expr in ("abs(x)", "int(x)", "float(x)", "round(x)",
                     "math.floor(x)", "math.ceil(x)", "min(x, 5.0)",
                     "max(x, 5.0)", "max(0.0, min(x, 1.0))", "min(0.0, x)",
                     "max(0.0, x)", "max(x, 0.0)", "min(x, 0.0)"):
            with self.subTest(expr):
                self.check(expr, ["x"], rows, pre)

    def test_hot_loop_lanes(self):
        # The operands on typed lanes: a counted loop over typed locals.
        def ints(n, a, b):
            out = []
            for i in range(n):
                x = i * a - b
                out.append(abs(x))
                out.append(min(x, i))
                out.append(max(x, i, 3))
                out.append(int(x))
                out.append(round(x))
                out.append(float(x))
            return out

        def floats(n, a, b):
            out = []
            for i in range(n):
                x = i * a - b
                out.append(abs(x))
                out.append(min(x, 1.0))
                out.append(max(x, 1.0, 0.25))
                out.append(int(x))
                out.append(round(x))
                out.append(math.floor(x))
                out.append(math.ceil(x))
                out.append(float(x))
            return out

        for _ in range(2):
            got = ints(3000, 3, 500)
            want = []
            for i in range(3000):
                x = i * 3 - 500
                want += [x if x >= 0 else -x, x if x < i else i,
                         sorted([x, i, 3])[-1], x, x, x / 1]
            self.assertEqual(list(map(show, got)), list(map(show, want)))
            got = floats(3000, 0.5, 700.0)
            self.assertEqual(len(got), 24000)
            for i in range(0, 3000, 7):
                x = i * 0.5 - 700.0
                want = [once(e, x=x) for e in (
                    "abs(x)", "min(x, 1.0)", "max(x, 1.0, 0.25)", "int(x)",
                    "round(x)", "math.floor(x)", "math.ceil(x)", "float(x)")]
                self.assertEqual(list(map(show, got[i * 8:i * 8 + 8])), want)

    def test_round_ties(self):
        def f(n):
            out = []
            for i in range(-n, n):
                out.append(round(i * 0.5))
            return out
        self.assertEqual(f(2000), [round(i * 0.5) for i in range(-2000, 2000)])
        self.assertEqual(f(3), [-2, -1, 0, 0, 0, 1])

    def test_floats_out_of_range(self):
        def f(x, n):
            t = 0
            for i in range(n):
                t = int(x)
            return t
        for _ in range(3):
            self.assertEqual(f(2.75, 5000), 2)
        self.assertEqual(f(1e30, 10), int(1e30))
        self.assertEqual(f(-9.3e18, 10), -9300000000000000000)
        self.assertRaises(ValueError, f, float("nan"), 3)
        self.assertRaises(OverflowError, f, float("inf"), 3)

    def test_math_domain(self):
        def f(x, n):
            t = 0.0
            for i in range(n):
                t = math.exp(x) + math.log(x) + math.tan(x) + math.atan(x)
            return t

        def g(x, n):
            t = 0.0
            for i in range(n):
                t = math.exp(x)
            return t
        for _ in range(3):
            self.assertEqual(
                f(0.5, 5000),
                math.exp(0.5) + math.log(0.5) + math.tan(0.5) + math.atan(0.5))
            self.assertEqual(g(0.0, 5000), 1.0)
        self.assertRaises(ValueError, f, 0.0, 3)
        self.assertRaises(ValueError, f, -1.0, 3)
        self.assertRaises(OverflowError, g, 1000.0, 3)
        self.assertEqual(g(float("-inf"), 3), 0.0)
        self.assertEqual(g(float("inf"), 3), float("inf"))
        self.assertTrue(math.isnan(g(float("nan"), 3)))

    def test_ord_and_chr(self):
        def f(s, n):
            t = 0
            m = len(s)
            for i in range(n):
                t += ord(s[i % m]) ^ i
            return t

        def g(n):
            t = 0
            for i in range(n):
                c = chr(97 + (i % 26))
                if c == "c":
                    t += ord(c)
            return t

        def want(s, n):
            table = [once("ord(c)", c=c) for c in s]
            codes = [int(v.split(":")[1]) for v in table]
            return sum(codes[i % len(s)] ^ i for i in range(n))
        for s in ("abc", "a\xe9\u20ac\U0001f600z", "x"):
            for _ in range(3):
                self.assertEqual(f(s, 3000), want(s, 3000))
        self.assertEqual(g(5200), 200 * 99)

        def bad(s, n):
            for i in range(n):
                ord(s)
        bad("a", 5000)
        bad("a", 5000)
        with self.assertRaisesRegex(TypeError, "ord"):
            bad("ab", 3)

        def bad_chr(k, n):
            for i in range(n):
                c = chr(k)
            return c
        self.assertEqual(bad_chr(65, 5000), "A")
        self.assertEqual(bad_chr(0x1F600, 5000), "\U0001f600")
        self.assertRaises(ValueError, bad_chr, -1, 3)
        self.assertRaises(ValueError, bad_chr, 0x110000, 3)
        self.assertEqual(len(bad_chr(0xD800, 3)), 1)

    def test_shadowed(self):
        src = (
            "def f(n):\n"
            "    t = 0\n"
            "    for i in range(n):\n"
            "        t += abs(i) + min(i, 3)\n"
            "    return t\n"
        )
        space = {}
        exec(src, space)
        f = space["f"]
        want = sum(range(4000)) + sum(min(i, 3) for i in range(4000))
        for _ in range(3):
            self.assertEqual(f(4000), want)
        space["abs"] = lambda v: 1000
        self.assertEqual(f(4), 4000 + 0 + 1 + 2 + 3)
        space["min"] = lambda a, b: -1
        self.assertEqual(f(4), 4000 - 4)
        del space["abs"], space["min"]
        self.assertEqual(f(4000), want)

    def test_as_values(self):
        def f(xs, n):
            t = 0
            for i in range(n):
                if isinstance(xs[i & 3], int):
                    t += int(xs[i & 3])
                t += sum(map(abs, xs[:1]))
            return t
        self.assertEqual(f([-1, 2.0, 3, "x"], 4000), 4000 // 4 * 2 + 4000)


class AdapterLoops(unittest.TestCase):
    def test_enumerate(self):
        def f(xs, start):
            t = 0
            for i, x in enumerate(xs):
                t += i * x
            for j, x in enumerate(xs, 5):
                t += j * x
            return t, i, j, x
        for xs in ([1] * 500, [2.5] * 500, [1, 2.5] * 200, [True, 3] * 9):
            want = 0
            for i in range(len(xs)):
                want += i * xs[i]
            for i in range(len(xs)):
                want += (i + 5) * xs[i]
            for _ in range(8):
                self.assertEqual(
                    f(xs, 0), (want, len(xs) - 1, len(xs) + 4, xs[-1]))

    def test_zip(self):
        def f(a, b, c):
            t = 0
            for x, y in zip(a, b):
                t += x * y
            for x, y, z in zip(a, b, c):
                t += x * y - z
            return t
        a = [i % 7 for i in range(600)]
        b = [i * 0.5 for i in range(590)]
        c = list(range(580))

        def want(a, b, c):
            t = 0
            for i in range(min(len(a), len(b))):
                t += a[i] * b[i]
            for i in range(min(len(a), len(b), len(c))):
                t += a[i] * b[i] - c[i]
            return t
        for _ in range(8):
            for p, q, r in ((a, b, c), (b, a, c), (c, b, a), (a, a, a),
                            (a, [], c), ([], a, c)):
                self.assertEqual(f(p, q, r), want(p, q, r))
        self.assertEqual(f((1, 2), [3, 4], "ab"[:0]), 11)
        self.assertRaises(TypeError, f, [1], [2], ["z"])

    def test_leaving_and_resuming(self):
        def f(xs, ys, stop):
            seen = []
            for i, x in enumerate(xs):
                if x == stop:
                    break
                if x % 3 == 0:
                    continue
                for a, b in zip(xs, ys):
                    if a > 2:
                        seen.append(str(a + b))
                        break
            else:
                seen.append("all")
            return i, len(seen), seen[-1]
        xs = list(range(300))
        ys = [v * 2 for v in xs]
        for _ in range(5):
            self.assertEqual(f(xs, ys, -1), (299, 201, "all"))
            self.assertEqual(f(xs, ys, 100), (100, 66, "9"))

    def test_lists_changed_in_the_loop(self):
        def grow(xs, limit):
            t = 0
            for i, x in enumerate(xs):
                if i < limit:
                    xs.append(i)
                t += x
            return t, i

        def shrink(xs, ys):
            t = 0
            for x, y in zip(xs, ys):
                t += x * y
                ys.pop()
            return t

        def rebind(xs, ys):
            t = 0
            for x, y in zip(xs, ys):
                t += x - y
                xs = ys
                ys = [0]
            return t
        for _ in range(6):
            xs = [1] * 300
            self.assertEqual(grow(xs, 200), (300 + sum(range(200)), 499))
            self.assertEqual(shrink([2] * 300, [3] * 300), 150 * 6)
            self.assertEqual(rebind([4] * 300, [1] * 300), 900)

    def test_an_element_of_another_kind(self):
        def f(xs, ys):
            t = 0.0
            for i, x in enumerate(xs):
                t += x * i
            for x, y in zip(xs, ys):
                t += x * y
            return t
        xs = [0.5] * 400
        ys = [2.0] * 400
        base = f(xs, ys)
        for _ in range(6):
            self.assertEqual(f(xs, ys), base)
        for odd in (3, True, -4):
            zs = xs[:]
            zs[200] = odd
            want = base + (odd - 0.5) * 200 + (odd - 0.5) * 2.0
            self.assertEqual(f(zs, ys), want)
            self.assertEqual(f(ys, zs) - f(ys, xs), (odd - 0.5) * 2.0)
        zs[300] = None
        self.assertRaises(TypeError, f, zs, ys)
        self.assertRaises(TypeError, f, ys, zs)

    def test_generators(self):
        def g(xs, ys):
            for i, x in enumerate(xs, 1):
                for a, b in zip(xs, ys):
                    if a == x:
                        yield i, a * b
        xs = list(range(60))
        ys = list(range(60, 120))
        want = [(v + 1, v * (v + 60)) for v in range(60)]
        for _ in range(12):
            self.assertEqual(list(g(xs, ys)), want)
        it = g(xs, ys)
        for w in want[:7]:
            self.assertEqual(next(it), w)
        xs[10] = 1000
        self.assertEqual(next(it), want[7])
        del xs[20:]
        self.assertEqual([v[0] for v in it], [9, 10, 11, 12, 13, 14, 15, 16,
                                              17, 18, 19, 20])

    def test_other_sources_and_names(self):
        def f(it, other):
            out = []
            for i, x in enumerate(it):
                out.append((i, x))
            for x, y in zip(it, other):
                out.append((x, y))
            return out
        hot = [1, 2, 3] * 200
        for _ in range(6):
            f(hot, hot)
        for a, b in (("abc", (1, 2)), ({1: 2}, [5]), (range(3), "xyz"),
                     ([[1], [2]], [[3], [4]]), ([], [])):
            want = [(i, x) for i, x in zip(range(9), a)]
            want += [(x, y) for x, y in zip(a, b)]
            self.assertEqual(f(a, b), want)

    def test_slices_and_calls_as_arguments(self):
        def f(xs, n):
            t = 0
            for _ in range(n):
                for a, b in zip(xs, xs[1:]):
                    t += b - a
                for i, a in enumerate(sorted(xs)):
                    t += i * a
            return t
        xs = [(v * 37) % 101 for v in range(101)]
        want = xs[-1] - xs[0] + sum(v * v for v in range(101))
        self.assertEqual(f(xs, 60), want * 60)


class ListHeaders(unittest.TestCase):
    """Compiled code keeps a list's items and length between accesses."""

    def test_aliases(self):
        def f(a, b, n):
            t = 0
            for i in range(n):
                a[i % 4] += 1
                t += b[i % 4] + len(b)
                a.append(i)
                t += len(b) + b[-1]
            return t
        for _ in range(3):
            a = [0, 0, 0, 0]
            got = f(a, a, 1000)
            t = 0
            b = [0, 0, 0, 0]
            for i in range(1000):
                k = i % 4
                b[k] = b[k] + 1
                t += b[k] + b.__len__()
                b += [i]
                t += b.__len__() + i
            self.assertEqual(got, t)
            self.assertEqual(a, b)
            self.assertEqual(f([0] * 4, [9] * 4, 1000),
                             1000 * (9 + 4 + 4 + 9))

    def test_changed_by_calls(self):
        def cut(xs):
            del xs[2:]

        def f(xs, n, g):
            t = 0
            for i in range(n):
                t += xs[1] + len(xs)
                if i == n - 2:
                    g(xs)
            return t + len(xs)
        for _ in range(4):
            self.assertEqual(f([5] * 50, 2000, cut), 2000 * 5 + 1999 * 50 + 4)
        self.assertRaises(IndexError, f, [5] * 50, 2000, list.clear)
        with self.assertRaises(IndexError):
            f([5] * 50, 3, lambda xs: xs.__delitem__(slice(1, None)))

    def test_rebound(self):
        def f(a, b, n):
            t = 0
            for i in range(n):
                t += a[i % 3]
                a, b = b, a
                t += a[0] * 2
            return t
        for _ in range(3):
            a, b = [1, 2, 3], [10, 20, 30]
            t = 0
            x, y = a, b
            for i in range(3000):
                t += x.__getitem__(i % 3)
                x, y = y, x
                t += x.__getitem__(0) * 2
            self.assertEqual(f(a, b, 3000), t)

    def test_old_value_after_a_store(self):
        def f(a, b, n):
            t = 0
            for i in range(n):
                t += a[(a := b)[0]]
                t += a[1]
                a = [3, 4, 5]
            return t
        for _ in range(3):
            self.assertEqual(f([7, 8, 9], [2, 1, 0], 3000),
                             9 + 1 + 2999 * (5 + 1))

    def test_indexes(self):
        def get(xs, i, n):
            for _ in range(n):
                v = xs[i]
            return v

        def put(xs, i, v, n):
            for _ in range(n):
                xs[i] = v
            return xs
        xs = [1, 2, 3, 4]
        for _ in range(3):
            get(xs, 1, 5000)
            put(xs, 1, 2, 5000)
        for i in (-4, -1, 0, 3):
            self.assertEqual(get(xs, i, 5), [1, 2, 3, 4][i])
        for i in (-5, 4, 2**62, -(2**62), 2**70):
            self.assertRaises(IndexError, get, xs, i, 5)
            self.assertRaises(IndexError, put, xs, i, 0, 5)
        self.assertEqual(put([1, 2.5, None, "a"], 2, 7, 5), [1, 2.5, 7, "a"])
        self.assertEqual(put([1, 2.5, None, "a"], -1, 7, 5), [1, 2.5, None, 7])

    def test_a_finalizer_in_the_store(self):
        log = []

        class Loud:
            def __init__(self, xs):
                self.xs = xs

            def __del__(self):
                log.append(len(self.xs))
                del self.xs[3:]

        def f(xs, n):
            t = 0
            for i in range(n):
                t += xs[0]
                xs[1] = i
                t += len(xs)
            return t
        for _ in range(3):
            self.assertEqual(f([1] * 9, 2000), 2000 * 10)
        xs = [1] * 9
        xs[1] = Loud(xs)
        self.assertEqual(f(xs, 4), 4 + 3 * 4)
        self.assertEqual(log, [9])


class Buffers(unittest.TestCase):
    def test_bytes_and_bytearray(self):
        def f(s, d, n):
            t = 0
            m = len(s)
            for i in range(n):
                v = s[i % m]
                d[-1 - i % m] = v ^ 1
                t += v + d[0]
            return t
        s = bytes(range(250))
        for src in (s, bytearray(s)):
            d = bytearray(250)
            e = [0] * 250
            t = 0
            for i in range(3000):
                e[249 - i % 250] = (i % 250) ^ 1
                t += i % 250 + e[0]
            self.assertEqual(f(src, d, 3000), t)
            self.assertEqual(list(d), e)

        def put(d, i, v, n):
            for _ in range(n):
                d[i] = v
            return d
        put(bytearray(4), 1, 5, 5000)
        self.assertEqual(put(bytearray(4), 3, 255, 3), b"\0\0\0\xff")
        self.assertEqual(put(bytearray(4), True, True, 3), b"\0\1\0\0")
        for i, v, e in ((4, 1, IndexError), (-5, 1, IndexError),
                        (0, 256, ValueError), (0, -1, ValueError),
                        (0, 2**70, ValueError), (0, 1.0, TypeError)):
            self.assertRaises(e, put, bytearray(4), i, v, 3)
        d = bytearray(4)
        with memoryview(d):
            self.assertEqual(put(d, 2, 9, 3), b"\0\0\x09\0")

    def test_arrays(self):
        def put(a, i, v, n):
            for _ in range(n):
                a[i] = v
            return a[i]
        for code, good, bad in (
            ("b", (-128, 127), (128, -129)), ("B", (0, 255), (256, -1)),
            ("h", (-32768, 32767), (32768,)), ("H", (0, 65535), (65536, -1)),
            ("i", (-(2**31), 2**31 - 1), (2**31,)),
            ("I", (0, 2**32 - 1), (2**32, -1)),
            ("q", (-(2**63), 2**63 - 1), (2**63,)),
            ("Q", (0, 2**64 - 1), (2**64, -1)),
        ):
            a = array.array(code, [0] * 4)
            put(a, 1, 1, 3000)
            for v in good:
                self.assertEqual(put(a, 2, v, 3), v)
                self.assertEqual(put(a, -4, v, 3), v)
            for v in bad:
                self.assertRaises(OverflowError, put, a, 0, v, 3)
            self.assertRaises(TypeError, put, a, 0, 1.5, 3)
            self.assertRaises(IndexError, put, a, 4, 1, 3)
        for code in "fd":
            a = array.array(code, [0.0] * 4)
            put(a, 1, 1.5, 3000)
            self.assertEqual(show(put(a, 0, 3, 3)), "float:3.0")
            self.assertEqual(show(put(a, 0, -0.0, 3)), "float:-0.0")
            self.assertRaises(TypeError, put, a, 0, "x", 3)

    def test_array_subclass(self):
        class Loud(array.array):
            def __setitem__(self, i, v):
                super().__setitem__(i, v + 1)

        def put(a, n):
            for i in range(n):
                a[i & 3] = i & 7
            return list(a)
        self.assertEqual(put(array.array("i", [0] * 4), 4000), [4, 5, 6, 7])
        self.assertEqual(put(Loud("i", [0] * 4), 4000), [5, 6, 7, 8])


class DirectItems(unittest.TestCase):
    """Loops over the items of buffers and tuples held in locals, globals and
    attributes."""

    KINDS = [("b", -128, 127), ("B", 0, 255), ("h", -(2**15), 2**15 - 1),
             ("H", 0, 2**16 - 1), ("i", -(2**31), 2**31 - 1),
             ("I", 0, 2**32 - 1), ("q", -(2**63), 2**63 - 1),
             ("Q", 0, 2**64 - 1)]

    def test_reads(self):
        def f(s, n):
            t = 0
            m = len(s)
            for i in range(n):
                t += s[i % m] + s[-1 - i % m] + len(s)
            return t

        def want(items, n):
            m = len(items)
            return sum(items[i % m] + items[-1 - i % m] + m
                       for i in range(n))
        sources = [bytes(range(256)), bytearray(b"abc\xff"),
                   memoryview(b"wxyz\x80"), memoryview(bytearray(9))[2:7],
                   (1, 2, 3), (1.5, -0.0, 2.0), (2**62, -(2**62)),
                   (1, 2.5, True, 3), [4, 5, 6], "abc"[:0] or [7]]
        for code, low, high in self.KINDS:
            sources.append(array.array(code, [low, high, 0, 1, high // 3]))
        sources.append(array.array("d", [1.5, -2.5, 1024.0]))
        sources.append(array.array("f", [1.5, -2.5]))
        for first in sources[::3]:
            g = type(f)(f.__code__.replace(), f.__globals__)
            for _ in range(3):
                self.assertEqual(g(first, 2000), want(list(first), 2000))
            for s in sources:
                self.assertEqual(show(g(s, 60)), show(want(list(s), 60)))

    def test_writes(self):
        def f(s, v, w, n):
            for i in range(n):
                s[i & 3] = v
                s[-1] = w
                s[i & 1] += 1
            return s
        for code, low, high in self.KINDS:
            a = array.array(code, [0] * 5)
            for _ in range(3):
                f(a, 3, 5, 2000)
            f(a, low, high - 1, 4)
            self.assertEqual(list(a), [low + 2, low + 2, low, low, high - 1])
            f(a, high - 3, True, 4)
            self.assertEqual(
                list(a), [high - 1, high - 1, high - 3, high - 3, 1])
            for bad in (low - 1, high + 1, 2**80):
                self.assertRaises(OverflowError, f, a, bad, 0, 2)
                self.assertRaises(OverflowError, f, a, 0, bad, 2)
            self.assertRaises(TypeError, f, a, 1.5, 0, 2)
            self.assertRaises(TypeError, f, a, 0, None, 2)
        d = array.array("d", [0.0] * 5)
        for _ in range(3):
            f(d, 0.5, 2.5, 2000)
        self.assertEqual(list(d), [2.5, 2.5, 0.5, 0.5, 2.5])
        self.assertEqual(show(list(f(d, 7, True, 4))),
                         "list:[9.0, 9.0, 7.0, 7.0, 1.0]")
        self.assertRaises(TypeError, f, d, "x", 0, 2)

    def test_index_errors(self):
        def get(s, i, n):
            for _ in range(n):
                v = s[i]
            return v

        def put(s, i, n):
            for _ in range(n):
                s[i] = 1
        for make in (lambda: b"abcd", lambda: bytearray(4),
                     lambda: array.array("i", [0] * 4), lambda: (1, 2, 3, 4),
                     lambda: memoryview(bytearray(4))):
            g = type(get)(get.__code__.replace(), get.__globals__)
            for _ in range(3):
                g(make(), 1, 3000)
            self.assertEqual(g(make(), -4, 3), g(make(), 0, 3))
            for i in (4, -5, 2**62, -(2**63), 2**64):
                self.assertRaises(IndexError, g, make(), i, 3)
            self.assertRaises(TypeError, g, make(), 1.0, 3)
        for make in (lambda: bytearray(4), lambda: array.array("i", [0] * 4),
                     lambda: memoryview(bytearray(4))):
            g = type(put)(put.__code__.replace(), put.__globals__)
            for _ in range(3):
                g(make(), 1, 3000)
            for i in (4, -5, 2**62, -(2**63), 2**64):
                self.assertRaises(IndexError, g, make(), i, 3)
            self.assertRaises(TypeError, g, b"abcd", 1, 3)
            self.assertRaises(TypeError, g, (1, 2, 3), 1, 3)
            self.assertRaises(TypeError, g, memoryview(b"abcd"), 1, 3)

    def test_resized_in_the_loop(self):
        def f(s, n):
            t = 0
            for i in range(n):
                t += s[-1] + len(s)
                if not i & 63:
                    s.append(i & 7)
                if i & 255 == 200:
                    del s[1:]
            return t

        def want(n):
            t, items = 0, [5]
            for i in range(n):
                t += items.__getitem__(-1) + items.__len__()
                if i % 64 == 0:
                    items = items + [i % 8]
                if i % 256 == 200:
                    items = items[:1]
            return t
        for make in (lambda: bytearray([5]), lambda: array.array("h", [5])):
            for _ in range(3):
                self.assertEqual(f(make(), 3000), want(3000))

    def test_grown_past_its_storage(self):
        def f(s, n):
            t = 0
            for i in range(n):
                s.append(i & 127)
                t += s[i >> 1]
                s[i] = 1
                t += s[i]
            return t
        for make in (bytearray, lambda: array.array("i")):
            for _ in range(3):
                got = f(make(), 4000)
                # Read half way back: overwritten long since, but for the
                # first item, read before.
                self.assertEqual(got, 0 + 3999 + 4000)

    def test_views(self):
        def get(s, n):
            t = 0
            for i in range(n):
                t += s[i & 3]
            return t

        def put(s, n):
            for i in range(n):
                s[i & 3] = i & 255
        base = bytearray(b"abcdefgh")
        view = memoryview(base)
        for _ in range(3):
            self.assertEqual(get(view, 4000), 1000 * (97 + 98 + 99 + 100))
        self.assertEqual(get(view[4:], 4), 101 + 102 + 103 + 104)
        self.assertEqual(get(view[::2], 4), 97 + 99 + 101 + 103)
        self.assertEqual(get(view[::-1], 4), 104 + 103 + 102 + 101)
        self.assertEqual(get(view.cast("b"), 4), 97 + 98 + 99 + 100)
        self.assertEqual(get(view.cast("H"), 4),
                         sum(memoryview(base).cast("H")))
        self.assertRaises(TypeError, get, view.cast("c"), 4)
        for _ in range(3):
            put(view, 4000)
        self.assertEqual(bytes(base), bytes([156, 157, 158, 159]) + b"efgh")
        self.assertRaises(TypeError, put, view.toreadonly(), 4)
        view.release()
        self.assertRaises(ValueError, get, view, 4)
        self.assertRaises(ValueError, put, view, 4)

    def test_released_in_the_loop(self):
        def f(s, n, stop):
            t = 0
            for i in range(n):
                t += s[1]
                if i == stop:
                    s.release()
            return t
        for _ in range(3):
            self.assertEqual(f(memoryview(b"abc"), 3000, 2999), 3000 * 98)
        self.assertRaises(ValueError, f, memoryview(b"abc"), 3000, 2000)

    def test_globals(self):
        src = (
            "def crc(data, crc=0xFFFFFFFF):\n"
            "    for b in data:\n"
            "        crc = (crc >> 8) ^ TABLE[(crc ^ b) & 0xFF]\n"
            "    return crc ^ 0xFFFFFFFF\n"
            "def mark(n):\n"
            "    for i in range(n):\n"
            "        SEEN[i & 7] = TABLE[i & 255] & 127\n"
            "    return list(SEEN)\n"
        )
        table = []
        for i in range(256):
            for _ in range(8):
                i = (i >> 1) ^ (0xEDB88320 if i & 1 else 0)
            table.append(i)
        data = bytes(range(256)) * 8
        import zlib
        want = zlib.crc32(data)
        for make in (list, tuple, lambda t: array.array("I", t)):
            for seen in (lambda: bytearray(8), lambda: [0] * 8):
                space = {"TABLE": make(table), "SEEN": seen()}
                exec(src, space)
                for _ in range(4):
                    self.assertEqual(space["crc"](data), want)
                    self.assertEqual(space["mark"](2048),
                                     [v & 127 for v in table[-8:]])
                space["TABLE"] = make([0] * 256)
                self.assertEqual(space["crc"](data, 5), 0xFFFFFFFF)
                self.assertEqual(space["mark"](64), [0] * 8)

    def test_attributes(self):
        class Tape:
            def __init__(self, cells):
                self.cells = cells
                self.at = 0

            def run(self, n):
                t = 0
                for i in range(n):
                    self.cells[self.at] = i & 63
                    self.at = (self.at + 1) % len(self.cells)
                    t += self.cells[self.at] + i
                return t

        def want(n, m):
            t, cells, at = 0, {k: 0 for k in range(m)}, 0
            for i in range(n):
                cells[at] = i % 64
                at = (at + 1) % m
                t += cells[at] + i
            return t
        for make in (bytearray, lambda m: array.array("i", [0] * m),
                     lambda m: [0] * m):
            for m in (16, 5):
                for _ in range(2):
                    self.assertEqual(Tape(make(m)).run(3000), want(3000, m))

    def test_tuples_of_changing_kinds(self):
        def f(rows, n):
            t = 0
            for _ in range(n):
                for row in rows:
                    t += row[0] * row[1]
            return t
        rows = [(1, 2), (1.5, 2), (2, 0.5), (True, 3)]
        self.assertEqual(f(rows, 1000), (2 + 3.0 + 1.0 + 3) * 1000)

        def g(t, n):
            r = 0
            for i in range(n):
                r += t[i & 3]
            return r
        for _ in range(3):
            self.assertEqual(g((1, 2, 3, 4), 4000), 10000)
        self.assertEqual(g((1, 2, 3, 4.5), 4), 10.5)
        self.assertEqual(g((1, 2, True, 2**70), 4), 4 + 2**70)
        self.assertRaises(TypeError, g, (1, 2, 3, None), 4)

    def test_a_sieve(self):
        def sieve(n):
            flags = bytearray(b"\x01") * (n + 1)
            flags[0] = flags[1] = 0
            i = 2
            while i * i <= n:
                if flags[i]:
                    for j in range(i * i, n + 1, i):
                        flags[j] = 0
                i += 1
            count = 0
            for i in range(n + 1):
                if flags[i]:
                    count += 1
            return count
        for _ in range(3):
            self.assertEqual(sieve(20000), 2262)

    def test_subclasses(self):
        class Shifted(bytearray):
            def __getitem__(self, i):
                return super().__getitem__(i) + 1000

        class Pair(tuple):
            def __getitem__(self, i):
                return 7

        def f(s, n):
            t = 0
            for i in range(n):
                t += s[i & 1]
            return t
        for _ in range(3):
            self.assertEqual(f(bytearray(b"ab"), 2000), 1000 * (97 + 98))
        self.assertEqual(f(Shifted(b"ab"), 2), 2000 + 97 + 98)
        self.assertEqual(f(Pair((1, 2)), 4), 28)

    def test_mixing_indexes(self):
        def f(data, table, n):
            t = 0
            m = len(data)
            for i in range(n):
                t += table[data[i % m]] ^ data[table[i & 3]]
            return t
        data = bytes([3, 1, 2, 0, 5])
        table = array.array("i", [4, 3, 2, 1, 0, 9])
        want = sum([1, 3, 2, 4, 9][i % 5] ^ [5, 0, 2, 1][i % 4]
                   for i in range(4000))
        for _ in range(3):
            self.assertEqual(f(data, table, 4000), want)


class WideNumbers(unittest.TestCase):
    def test_wide_ints(self):
        values = [0, 1, -1, 3, -3, 2**31, 2**63 - 1, 2**63, -(2**63), 2**64,
                  2**64 - 1, -(2**64), 2**90 + 7, -(2**90) - 7, 2**126,
                  2**127 - 1, 2**127, -(2**127), 2**128, 2**130 + 5]
        rows = [(a, b) for a in values for b in values]
        pre = [(2**64 + 5, 2**65 + 3), (2**70, 12345), (17, 2**66)]
        for op in ("+", "-", "*", "//", "%", "&", "|", "^"):
            expr = f"a {op} b"
            want = [once(expr, a=a, b=b) for a, b in rows]
            self.assertEqual(hot(expr, ["a", "b"], rows, pre), want, op)
        shifts = [(a, b) for a in values
                  for b in (0, 1, 7, 31, 63, 64, 65, 127, 128, 200)]
        pre = [(2**64 + 5, 3), (2**70, 31)]
        for op in ("<<", ">>"):
            expr = f"a {op} b"
            want = [once(expr, a=a, b=b) for a, b in shifts]
            self.assertEqual(hot(expr, ["a", "b"], shifts, pre), want, op)
        want = [once("a >> b", a=a, b=b)
                for a in values for b in (-1, 2**64, 2**70)]
        rows = [(a, b) for a in values for b in (-1, 2**64, 2**70)]
        self.assertEqual(hot("a >> b", ["a", "b"], rows, pre), want)

    def test_operands_keep_their_values(self):
        def f(n):
            x = 2**64 + 1
            keep = []
            for i in range(n):
                y = x
                x = x * 3 % (2**89 - 1)
                z = x + 0
                x = x ^ 5
                keep.append((y, z, x))
            return keep
        got = f(2000)
        x = 2**64 + 1
        for row in got:
            y = x
            z = pow(x * 3, 1, 2**89 - 1)
            x = z ^ 5
            self.assertEqual(row, (y, z, x))

    def test_a_mixing_function(self):
        def f(n):
            h = 0xCBF29CE484222325
            for i in range(n):
                h = ((h ^ (i & 255)) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
                h ^= h >> 33
            return h
        want = 0xCBF29CE484222325
        for i in range(5000):
            want = pow((want ^ (i & 255)) * 0x100000001B3, 1, 2**64)
            want ^= want // 2**33
        self.assertEqual(f(5000), want)

    def test_complex(self):
        inf, nan = float("inf"), float("nan")
        values = [0j, 1 + 0j, -0.0 + 0j, 1j, -1 - 2j, 0.5 + 0.25j,
                  complex(inf, 1), complex(nan, 0), complex(-0.0, -0.0),
                  2, -3, 0.5, -0.0, True, 2**70]
        rows = [(a, b) for a in values for b in values]
        pre = [(1 + 2j, 3 - 1j), (0.5j, 1 + 0j)]
        for expr in ("a + b", "a - b", "a * b", "a * b + a", "a * a - b"):
            want = [once(expr, a=a, b=b) for a, b in rows]
            self.assertEqual(hot(expr, ["a", "b"], rows, pre), want, expr)

    def test_complex_values_are_kept(self):
        def f(c, n):
            z = 0j
            out = []
            for i in range(n):
                w = z
                z = z * z + c
                out.append((w, z))
            return out
        got = f(0.25 + 0.1j, 2000)
        for (_, z), (w, _) in zip(got, got[1:]):
            self.assertEqual(z, w)
        self.assertEqual(got[0], (0j, 0.25 + 0.1j))


if __name__ == "__main__":
    unittest.main()
