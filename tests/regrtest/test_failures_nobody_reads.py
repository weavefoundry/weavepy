"""Failing built-in calls under clauses that can and can't see the error."""
import sys
import unittest
import weakref

BIG = sys.maxsize
TEXTS = ["12", "x", "-7", "3.5", "", "0x1f", "42", "nope", " 8 ", "1_0", "_1",
         "1__0", "1-2", "+", "-", "inf", "nan", "-inf", "infinit", "1e3", "e3",
         "\u0663", "\xe9", "9" * 30, "1.", ".", " ", "\t5\n", "5 5", "\x00", "+4"]


def ints(texts):
    out = []
    for s in texts:
        try:
            v = int(s)
        except ValueError:
            v = None
        out.append(v)
    return out


def floats(texts):
    out = []
    for s in texts:
        try:
            v = float(s)
        except ValueError:
            v = None
        out.append(v if v == v else "nan")
    return out


def int_messages(texts):
    out = []
    for s in texts:
        try:
            out.append(int(s))
        except ValueError as e:
            out.append((type(e).__name__, str(e), e.args))
    return out


def float_messages(texts):
    out = []
    for s in texts:
        try:
            v = float(s)
            out.append(v if v == v else "nan")
        except ValueError as e:
            out.append((type(e).__name__, str(e), e.args))
    return out


class Failures(unittest.TestCase):
    def test_numbers(self):
        want_i, want_f = ints(TEXTS), floats(TEXTS)
        self.assertEqual(want_i[:9], [12, None, -7, None, None, None, 42, None, 8])
        self.assertEqual(want_i[9:14], [10, None, None, None, None])
        self.assertEqual(want_f[:9], [12.0, None, -7.0, 3.5, None, None, 42.0, None, 8.0])
        self.assertEqual(want_f[15:21], [float("inf"), "nan", float("-inf"), None, 1000.0, None])
        self.assertEqual(want_i[21:24], [3, None, int("9" * 30)])
        for _ in range(60):
            self.assertEqual(ints(TEXTS), want_i)
            self.assertEqual(floats(TEXTS), want_f)

    def test_messages(self):
        for _ in range(60):
            got = int_messages(TEXTS)
            self.assertEqual(got[1], ("ValueError", "invalid literal for int() with base 10: 'x'",
                                      ("invalid literal for int() with base 10: 'x'",)))
            self.assertEqual(got[4][1], "invalid literal for int() with base 10: ''")
            got = float_messages(TEXTS)
            self.assertEqual(got[7][1], "could not convert string to float: 'nope'")
            self.assertEqual(got[4][1], "could not convert string to float: ''")

    def test_other_clauses_see_the_error(self):
        def wrong_class(s):
            try:
                try:
                    int(s)
                except TypeError:
                    return "type"
            except ValueError:
                return "value"

        def context(s):
            try:
                int(s)
            except ValueError:
                return sys.exc_info()[0], sys.exception().args

        def reraised(s):
            try:
                float(s)
            except ValueError:
                raise

        for _ in range(500):
            self.assertEqual(wrong_class("a"), "value")
            self.assertEqual(context("a")[0], ValueError)
            self.assertIn("'a'", context("a")[1][0])
        for _ in range(100):
            with self.assertRaisesRegex(ValueError, "could not convert"):
                reraised("a")
            with self.assertRaisesRegex(ValueError, "invalid literal"):
                int("q")

    def test_list_methods(self):
        def pops(xs, n):
            missed = 0
            got = []
            for _ in range(n):
                try:
                    got.append(xs.pop())
                except IndexError:
                    missed += 1
            return got, missed

        def removes(xs, vs):
            missed = 0
            for v in vs:
                try:
                    xs.remove(v)
                except ValueError:
                    missed += 1
            return missed

        for _ in range(60):
            self.assertEqual(pops([1, 2, 3], 9), ([3, 2, 1], 6))
            xs = [1, "a", 2.5, None]
            self.assertEqual(removes(xs, ["b", 1, 1, 2.5, None, None, "a", 7]), 4)
            self.assertEqual(xs, [])
        for _ in range(300):
            try:
                [].pop()
            except IndexError as e:
                self.assertEqual(e.args, ("pop from empty list",))
            try:
                [1].remove(2)
            except ValueError as e:
                self.assertEqual(e.args, ("list.remove(x): x not in list",))

    def test_items_compared_with_their_own_code(self):
        log = []

        class Eq:
            def __eq__(self, other):
                log.append(other)
                return other == 3

        def remove(xs, v):
            try:
                xs.remove(v)
            except ValueError:
                return False
            return True

        for _ in range(200):
            del log[:]
            self.assertFalse(remove([1, 2, Eq()], 5))
            self.assertEqual(log, [5])
            self.assertTrue(remove([1, 2, Eq()], 3))

    def test_the_receiver_is_let_go(self):
        class Items(list):
            pass

        def drain(n):
            missed = 0
            for _ in range(n):
                xs = Items()
                ref = weakref.ref(xs)
                try:
                    xs.pop()
                except IndexError:
                    missed += 1
                del xs
                if ref() is not None:
                    return -1
            return missed

        self.assertEqual(drain(500), 500)

    def test_counting_bodies(self):
        def count(n, start, by_minus):
            c = start
            for _ in range(n):
                try:
                    int("a")
                except ValueError:
                    if by_minus:
                        pass
                    c += 1
            return c

        def down(n, start):
            c = start
            for _ in range(n):
                try:
                    int("a")
                except ValueError:
                    c -= 3
            return c

        self.assertEqual(count(400, 0, False), 400)
        self.assertEqual(count(400, 0.5, False), 400.5)
        self.assertEqual(count(400, True, False), 401)
        self.assertEqual(count(400, BIG - 200, False), BIG + 200)
        self.assertEqual(down(400, 0), -1200)
        self.assertEqual(down(400, -BIG + 600), -BIG - 600)
        self.assertEqual(count(3, 2 ** 80, False), 2 ** 80 + 3)

    def test_counting_an_unbound_name(self):
        def f(bound):
            if bound:
                c = 0
            for _ in range(5):
                try:
                    int("a")
                except ValueError:
                    c += 1
            return c

        for _ in range(200):
            self.assertEqual(f(True), 5)
        with self.assertRaises(UnboundLocalError) as cm:
            f(False)
        self.assertIsInstance(cm.exception.__context__, ValueError)

    def test_the_value_a_body_replaces(self):
        seen = []

        class Dies:
            def __del__(self):
                seen.append(type(sys.exception()))

        def f():
            x = Dies()
            try:
                int("a")
            except ValueError:
                x = None
            return x

        def g(keep):
            x = keep
            try:
                float("a")
            except ValueError:
                x = 5
            return x

        for _ in range(300):
            self.assertIsNone(f())
        self.assertEqual(len(seen), 300)
        self.assertEqual(set(seen), {ValueError})
        keep = [1]
        before = sys.getrefcount(keep)
        for _ in range(300):
            self.assertEqual(g(keep), 5)
        self.assertEqual(sys.getrefcount(keep), before)

    def test_a_bound_name_is_unbound_after(self):
        def f(n):
            c = 0
            for _ in range(n):
                try:
                    int("a")
                except ValueError as e:
                    c += 1
            try:
                return c, e
            except UnboundLocalError:
                return c, "unbound"

        def g(n):
            for _ in range(n):
                e = 4
                try:
                    [].pop()
                except IndexError as e:
                    pass
            return "e" in locals()

        for _ in range(60):
            self.assertEqual(f(10), (10, "unbound"))
            self.assertFalse(g(10))

    def test_operands_under_the_call(self):
        def f(s, box):
            # What the call's line had stacked is let go of.
            try:
                return [box, 1, int(s)]
            except ValueError:
                pass
            return None

        box = object()
        before = sys.getrefcount(box)
        for _ in range(400):
            self.assertIsNone(f("a", box))
        self.assertEqual(sys.getrefcount(box), before)
        self.assertEqual(f("3", box), [box, 1, 3])

    def test_callees_and_generators(self):
        def parse(s):
            return int(s)

        def safe(s):
            try:
                return parse(s)
            except ValueError:
                return -1

        def gen(texts):
            for s in texts:
                try:
                    yield float(s)
                except ValueError:
                    pass

        for _ in range(100):
            self.assertEqual([safe(s) for s in ("1", "b", "3")], [1, -1, 3])
            self.assertEqual(list(gen(["1", "b", "", "2.5"])), [1.0, 2.5])

    def test_traced(self):
        events = []

        def tracer(frame, event, arg):
            if event == "exception":
                events.append(arg[0])
            return tracer

        def f():
            try:
                int("a")
            except ValueError:
                pass
            try:
                [].pop()
            except IndexError:
                pass

        for _ in range(500):
            f()
        old = sys.gettrace()
        sys.settrace(tracer)
        try:
            f()
        finally:
            sys.settrace(old)
        self.assertEqual(events, [ValueError, IndexError])


if __name__ == "__main__":
    unittest.main()
