"""list(starmap(...)) and list(map(...)) drains over plain cursors.

A leaf builtin over a list's or tuple's cursor is drained item by item
in place; these check that every way out of the drain (a non-tuple item,
a raising call, a callback that declines, an adapter stepped partway)
leaves the adapter and its source as CPython does.
"""

import itertools
import operator
import unittest


class StarmapDrainTest(unittest.TestCase):
    def test_pairs(self):
        pairs = [(1, 2), (3, 4), (5, 6)]
        for _ in range(300):
            self.assertEqual(list(itertools.starmap(operator.add, pairs)), [3, 7, 11])
            self.assertEqual(
                list(itertools.starmap(operator.mul, tuple(pairs))), [2, 12, 30]
            )

    def test_heap_items(self):
        pairs = [("ab", "cd"), ("x" * 50, "y"), ((1, 2), (3,))]
        for _ in range(300):
            self.assertEqual(
                list(itertools.starmap(operator.add, pairs)),
                ["abcd", "x" * 50 + "y", (1, 2, 3)],
            )

    def test_non_tuple_item(self):
        pairs = [(1, 2), [3, 4], (5, 6)]
        for _ in range(300):
            self.assertEqual(list(itertools.starmap(operator.add, pairs)), [3, 7, 11])

    def test_raise_consumes_item(self):
        pairs = [(1, 2), (1, "a"), (5, 6)]
        for _ in range(300):
            it = iter(pairs)
            sm = itertools.starmap(operator.add, it)
            with self.assertRaises(TypeError):
                list(sm)
            self.assertEqual(list(it), [(5, 6)])
            self.assertEqual(list(sm), [])

    def test_partly_stepped(self):
        pairs = [(1, 2), (3, 4), (5, 6)]
        for _ in range(300):
            sm = itertools.starmap(max, pairs)
            self.assertEqual(next(sm), 2)
            self.assertEqual(list(sm), [4, 6])
            self.assertEqual(list(sm), [])

    def test_exhausted_cursor_stays_exhausted(self):
        for _ in range(300):
            pairs = [(1, 2)]
            sm = itertools.starmap(operator.add, pairs)
            self.assertEqual(list(sm), [3])
            pairs.append((3, 4))
            self.assertEqual(list(sm), [])

    def test_wrong_arity(self):
        for _ in range(300):
            with self.assertRaises(TypeError):
                list(itertools.starmap(operator.add, [(1, 2), (1, 2, 3)]))

    def test_empty(self):
        for _ in range(300):
            self.assertEqual(list(itertools.starmap(operator.add, [])), [])

    def test_finalizer_runs_once(self):
        deaths = []

        class D:
            def __del__(self):
                deaths.append(1)

        for _ in range(50):
            d = D()
            out = list(itertools.starmap(operator.is_, [(d, d), (d, None)]))
            self.assertEqual(out, [True, False])
            del d
        self.assertEqual(len(deaths), 50)


class MapDrainTest(unittest.TestCase):
    def test_map_leaf(self):
        xs = [-1, 2, -3]
        for _ in range(300):
            self.assertEqual(list(map(abs, xs)), [1, 2, 3])
            self.assertEqual(list(map(abs, tuple(xs))), [1, 2, 3])
            self.assertEqual(tuple(map(str, xs)), ("-1", "2", "-3"))

    def test_map_exhausted_stays_exhausted(self):
        for _ in range(300):
            xs = [1]
            m = map(abs, xs)
            self.assertEqual(list(m), [1])
            xs.append(2)
            self.assertEqual(list(m), [])

    def test_map_raise(self):
        for _ in range(300):
            it = iter([1, "a", 2])
            m = map(abs, it)
            with self.assertRaises(TypeError):
                list(m)
            self.assertEqual(list(it), [2])

    def test_list_subclass_source(self):
        class L(list):
            pass

        for _ in range(300):
            self.assertEqual(list(map(abs, L([-1, -2]))), [1, 2])
            self.assertEqual(
                list(itertools.starmap(operator.add, L([(1, 2)]))), [3]
            )


class BoolOfTemporaryTest(unittest.TestCase):
    def test_plain(self):
        class O:
            pass

        for _ in range(300):
            self.assertIs(bool(O()), True)

    def test_dunders(self):
        class F:
            def __bool__(self):
                return False

        class Z:
            def __len__(self):
                return 0

        class N:
            def __len__(self):
                return 3

        for _ in range(300):
            self.assertIs(bool(F()), False)
            self.assertIs(bool(Z()), False)
            self.assertIs(bool(N()), True)

    def test_finalizer_before_next_statement(self):
        log = []

        class D:
            def __del__(self):
                log.append("del")

        for _ in range(300):
            r = bool(D())
            log.append("after")
            self.assertIs(r, True)
        self.assertEqual(log, ["del", "after"] * 300)

    def test_raising_bool(self):
        class E:
            def __bool__(self):
                raise ValueError("no")

        for _ in range(300):
            with self.assertRaises(ValueError):
                bool(E())

    def test_bad_bool_result(self):
        class B:
            def __bool__(self):
                return 1

        for _ in range(300):
            with self.assertRaises(TypeError):
                bool(B())


class IsinstanceInLeafTest(unittest.TestCase):
    def test_eq_with_isinstance(self):
        class K:
            def __init__(self, v):
                self.v = v

            def __eq__(self, o):
                return isinstance(o, K) and self.v == o.v

            __hash__ = None

        class Sub(K):
            pass

        ks = [K(i) for i in range(10)]
        for _ in range(300):
            self.assertEqual(ks.index(K(7)), 7)
            self.assertEqual(ks.count(K(3)), 1)
            self.assertIn(Sub(4), ks)
            self.assertNotIn(5, ks)
            self.assertNotIn("x", ks)

    def test_metaclass_instancecheck(self):
        class M(type):
            def __instancecheck__(cls, inst):
                return False

        class C(metaclass=M):
            def __init__(self, v):
                self.v = v

            def same(self, o):
                return isinstance(o, C)

        a, b = C(1), C(2)
        for _ in range(300):
            self.assertIs(a.same(b), True)
            self.assertIs(isinstance(b, C), True)
            self.assertIs(a.same(1), False)

    def test_class_reassigned(self):
        class A:
            def check(self, o):
                return isinstance(o, A)

        class B:
            pass

        a = A()
        for i in range(300):
            o = A()
            if i % 3 == 0:
                o.__class__ = B
            self.assertIs(a.check(o), i % 3 != 0)


class MatchSubscriptTest(unittest.TestCase):
    def test_groups(self):
        import re

        p = re.compile(r"(\d+)-(?P<b>\d+)")
        m = p.search("x 12-34 y")
        for _ in range(300):
            self.assertEqual(m[0], "12-34")
            self.assertEqual(m[1], "12")
            self.assertEqual(m[2], "34")
            self.assertEqual(m["b"], "34")
            with self.assertRaises(IndexError):
                m[3]
            with self.assertRaises(IndexError):
                m["c"]

    def test_optional_group(self):
        import re

        m = re.match(r"(a)?(b)", "b")
        for _ in range(300):
            self.assertIsNone(m[1])
            self.assertEqual(m[2], "b")

    def test_bytes(self):
        import re

        m = re.match(rb"(\w+) (\w+)", b"ab cd")
        for _ in range(300):
            self.assertEqual(m[2], b"cd")


if __name__ == "__main__":
    unittest.main()
