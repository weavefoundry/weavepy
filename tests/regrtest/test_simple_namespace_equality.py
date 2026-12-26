"""types.SimpleNamespace equality compares the namespaces' dicts, as
CPython's `namespace_richcompare` does: values through their own
`__eq__`, identity first, key order ignored; unions and generic aliases
keep their own rules. In loops long enough for every tier."""

import types
import unittest

N = 3000
NS = types.SimpleNamespace


class AlwaysEqual:
    def __eq__(self, other):
        return True

    __hash__ = object.__hash__


class NeverEqual:
    def __eq__(self, other):
        return False

    __hash__ = object.__hash__


class Raises:
    def __eq__(self, other):
        raise RuntimeError("compared")

    __hash__ = object.__hash__


class NamespaceEquality(unittest.TestCase):
    def test_plain_values(self):
        a, b = NS(a=1, b="x", c=(1, 2)), NS(c=(1, 2), b="x", a=1)
        for _ in range(N):
            self.assertTrue(a == b)
            self.assertFalse(a != b)
            self.assertTrue(a == a)
        self.assertNotEqual(NS(a=1), NS(a=2))
        self.assertNotEqual(NS(a=1), NS(a=1, b=2))
        self.assertEqual(NS(a=1.0), NS(a=1))
        self.assertEqual(NS(), NS())

    def test_values_with_their_own_eq(self):
        for _ in range(N):
            self.assertTrue(NS(v=AlwaysEqual()) == NS(v=AlwaysEqual()))
            self.assertFalse(NS(v=AlwaysEqual()) != NS(v=AlwaysEqual()))
            x = NeverEqual()
            # (Identity first, as dict equality checks.)
            self.assertTrue(NS(v=x) == NS(v=x))
            self.assertFalse(NS(v=NeverEqual()) == NS(v=NeverEqual()))

    def test_comparison_error_propagates(self):
        with self.assertRaises(RuntimeError):
            NS(v=Raises()) == NS(v=Raises())
        r = Raises()
        self.assertTrue(NS(v=r) == NS(v=r))

    def test_nan(self):
        n = float("nan")
        self.assertTrue(NS(a=n) == NS(a=n))
        self.assertFalse(NS(a=float("nan")) == NS(a=float("nan")))

    def test_nested(self):
        for _ in range(N // 10):
            self.assertEqual(NS(a=NS(b=[1, {"c": 2}])), NS(a=NS(b=[1, {"c": 2}])))
            self.assertNotEqual(NS(a=NS(b=[1])), NS(a=NS(b=[2])))
            self.assertEqual(NS(a=[AlwaysEqual()]), NS(a=[object()]))

    def test_other_types(self):
        self.assertNotEqual(NS(a=1), {"a": 1})
        self.assertFalse(NS(a=1) == object())
        with self.assertRaises(TypeError):
            NS(a=1) < NS(a=2)

    def test_mutated_between_compares(self):
        a, b = NS(a=1), NS(a=1)
        for i in range(N):
            b.a = i % 2
            self.assertEqual(a == b, i % 2 == 1)

    def test_subclass(self):
        class S(NS):
            pass

        for _ in range(N // 10):
            self.assertEqual(S(a=1), NS(a=1))
            self.assertEqual(NS(a=1), S(a=1))
            self.assertNotEqual(S(a=1), S(a=2))

    def test_unions_and_aliases_keep_their_rules(self):
        for _ in range(N // 10):
            self.assertEqual(int | str, str | int)
            self.assertNotEqual(int | str, int | bytes)
            self.assertEqual(list[int], list[int])
            self.assertNotEqual(list[int], list[str])
            self.assertEqual(dict[str, int | None], dict[str, None | int])

    def test_in_containers(self):
        items = [NS(k=i) for i in range(20)]
        for _ in range(N // 10):
            self.assertIn(NS(k=7), items)
            self.assertEqual(items.index(NS(k=11)), 11)
            self.assertEqual(items.count(NS(k=3)), 1)


if __name__ == "__main__":
    unittest.main()
