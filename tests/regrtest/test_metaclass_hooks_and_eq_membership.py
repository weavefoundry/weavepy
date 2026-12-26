"""Metaclass __instancecheck__/__subclasscheck__ hooks (plain functions,
abc's own, replaced mid-loop) and `x in list/tuple` over items with a
Python __eq__ (raising, mutating the list, answering a non-bool), in
loops long enough for every tier."""

import abc
import unittest

N = 3000


class Meta(type):
    calls = 0

    def __instancecheck__(cls, obj):
        Meta.calls += 1
        return obj == "yes"

    def __subclasscheck__(cls, sub):
        Meta.calls += 1
        return sub is int


class K(metaclass=Meta):
    pass


class Base(abc.ABC):
    pass


Base.register(int)


class Eq:
    def __init__(self, v):
        self.v = v

    def __eq__(self, other):
        return other == self.v

    __hash__ = object.__hash__


class Boom(Exception):
    pass


class Raises:
    def __eq__(self, other):
        if other == 7:
            raise Boom
        return False

    __hash__ = object.__hash__


class Truthy:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        return self.v


class OddEq:
    def __eq__(self, other):
        return Truthy(other == 3)

    __hash__ = object.__hash__


class MetaclassHooksAndEqMembership(unittest.TestCase):
    def test_user_hooks(self):
        Meta.calls = 0
        hits = 0
        for i in range(N):
            hits += isinstance("yes" if i % 2 else i, K)
            hits += issubclass(int if i % 3 else str, K)
        self.assertEqual(
            hits, sum(i % 2 for i in range(N)) + sum(i % 3 != 0 for i in range(N))
        )
        self.assertEqual(Meta.calls, 2 * N)

    def test_exact_class_skips_the_hook(self):
        Meta.calls = 0
        k = K()
        for _ in range(N):
            self.assertTrue(isinstance(k, K))
        self.assertEqual(Meta.calls, 0)

    def test_hook_replaced_mid_loop(self):
        class M(type):
            def __instancecheck__(cls, obj):
                return True

        class C(metaclass=M):
            pass

        out = []
        for i in range(N):
            if i == N // 2:
                M.__instancecheck__ = lambda cls, obj: False
            out.append(isinstance(i, C))
        self.assertEqual(out, [True] * (N // 2) + [False] * (N - N // 2))
        del M.__instancecheck__
        self.assertFalse(isinstance(1, C))

    def test_hook_that_raises(self):
        class M(type):
            def __instancecheck__(cls, obj):
                raise Boom

            def __subclasscheck__(cls, sub):
                raise Boom

        class C(metaclass=M):
            pass

        for _ in range(N // 10):
            with self.assertRaises(Boom):
                isinstance(1, C)
            with self.assertRaises(Boom):
                issubclass(int, C)

    def test_abc_registration(self):
        for i in range(N):
            self.assertTrue(isinstance(i, Base))
            self.assertFalse(isinstance("s", Base))
            self.assertTrue(issubclass(int, Base))

    def test_membership_with_python_eq(self):
        items = [Eq(3), Eq(5)]
        t = tuple(items)
        n = 0
        for i in range(N):
            n += (i % 7) in items
            n += (i % 7) not in t
        self.assertEqual(n, sum(i % 7 in (3, 5) for i in range(N)) + sum(
            i % 7 not in (3, 5) for i in range(N)))

    def test_eq_that_raises(self):
        items = [Raises()]
        for i in range(N):
            if i % 10 == 7:
                with self.assertRaises(Boom):
                    7 in items
            else:
                self.assertFalse(i in items)

    def test_eq_answers_non_bool(self):
        items = (OddEq(),)
        n = 0
        for i in range(N):
            n += (i % 5) in items
        self.assertEqual(n, N // 5)

    def test_eq_mutates_the_list(self):
        lst = []

        class Grow:
            def __eq__(self, other):
                if len(lst) < 50:
                    lst.append(Grow())
                return False

            __hash__ = object.__hash__

        lst.append(Grow())
        for i in range(N // 10):
            self.assertFalse(i in lst)
        self.assertEqual(len(lst), 50)

    def test_temporaries_released(self):
        died = []

        class D(Eq):
            def __del__(self):
                died.append(self.v)

        for i in range(N):
            self.assertTrue(i in [D(i)])
        self.assertEqual(len(died), N)

    def test_in_a_generator(self):
        items = [Eq(1), Eq(2)]

        def gen():
            for i in range(N):
                yield i % 4 in items

        self.assertEqual(sum(gen()), N // 2)


if __name__ == "__main__":
    unittest.main()
