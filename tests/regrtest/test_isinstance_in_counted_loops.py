"""isinstance() in counted loops long enough for the second tier.

A compiled loop answers isinstance() off its operands when no Python code
decides the answer. These loops check exact classes, subclasses, builtin
values, tuples of classes, a metaclass __instancecheck__, a __class__
property, ABCs, a rebound name and a check that raises.
"""

import abc
import unittest

N = 3000


class A:
    pass


class B(A):
    pass


class Meta(type):
    def __instancecheck__(cls, obj):
        return obj == 7


class Seven(metaclass=Meta):
    pass


class Pretender:
    @property
    def __class__(self):
        return A


class Base(abc.ABC):
    pass


class Registered:
    pass


Base.register(Registered)


def count_ints(n):
    c = 0
    for i in range(n):
        if isinstance(i, int):
            c += 1
    return c


def count_subclass(n, objs):
    c = 0
    for i in range(n):
        if isinstance(objs[i % 3], A):
            c += 1
    return c


def count_tuple(n):
    t = (str, float)
    c = 0
    for i in range(n):
        c += isinstance(i, t)
        c += isinstance(i * 0.5, t)
    return c


def count_meta(n):
    c = 0
    for i in range(n):
        c += isinstance(i % 10, Seven)
    return c


def count_abc(n, objs):
    c = 0
    for i in range(n):
        c += isinstance(objs[i % 2], Base)
    return c


class TestIsinstanceInCountedLoops(unittest.TestCase):
    def test_ints(self):
        self.assertEqual(count_ints(N), N)

    def test_subclasses_and_class_property(self):
        objs = [A(), B(), Pretender()]
        self.assertEqual(count_subclass(N, objs), N)
        objs = [object(), B(), 5]
        self.assertEqual(count_subclass(N, objs), N // 3)

    def test_tuples(self):
        self.assertEqual(count_tuple(N), N)

    def test_metaclass_hook(self):
        self.assertEqual(count_meta(N), N // 10)

    def test_abc_registration(self):
        self.assertEqual(count_abc(N, [Registered(), 1]), N // 2)

    def test_bad_spec_raises(self):
        def run(n, spec):
            c = 0
            for i in range(n):
                if i == n - 1:
                    spec = 5
                c += isinstance(i, spec)
            return c

        with self.assertRaises(TypeError):
            run(N, int)

    def test_rebound_name(self):
        global isinstance
        try:
            isinstance = lambda obj, spec: False
            self.assertEqual(count_ints(10), 0)
        finally:
            del isinstance
        self.assertEqual(count_ints(N), N)


if __name__ == "__main__":
    unittest.main()
